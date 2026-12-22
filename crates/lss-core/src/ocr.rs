use base64::Engine;
use futures::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::config::{NetworkConfig, OcrConfig};
use crate::error::{LssError, Result};
use crate::http::build_client;
use crate::scanner::scan_bytes_with_options;
use crate::security::{UNTRUSTED_DATA_NOTICE, sanitize_external_text};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrMode {
    /// Clean page-to-Markdown transcription (LightOnOCR-3 empty prompt / GLM-OCR `Text Recognition:`).
    Transcribe,
    /// Grounded layout regions with normalized 0..1000 bounding boxes + chart tables + image descriptions (`LightOnOCR-3`).
    Grounding,
    /// Table-focused extraction (`GLM-OCR` `Table Recognition:` / `LightOnOCR-3` grounding).
    Table,
    /// Formula/LaTeX math extraction (`GLM-OCR` `Formula Recognition:` / `LightOnOCR-3` grounding).
    Formula,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcrModelFamily {
    LightOnOcr3,
    GlmOcr,
    GenericVlm,
}

impl OcrModelFamily {
    pub fn detect(model_name: &str) -> Self {
        let lower = model_name.to_ascii_lowercase();
        if lower.contains("lightonocr") || lower.contains("lighton-ocr") {
            Self::LightOnOcr3
        } else if lower.contains("glm-ocr") || lower.contains("glm_ocr") || lower.contains("glmocr")
        {
            Self::GlmOcr
        } else {
            Self::GenericVlm
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::LightOnOcr3 => "vlm_lightonocr3",
            Self::GlmOcr => "vlm_glm_ocr",
            Self::GenericVlm => "vlm_openai_ocr",
        }
    }
}

/// A grounded layout block emitted by LightOnOCR-3 (`![label](x1,y1,x2,y2)`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrRegion {
    pub page: usize,
    pub label: String,
    /// Normalized 0..1000 `[x1, y1, x2, y2]` page coordinates.
    pub bbox: [u16; 4],
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrResult {
    pub safety_notice: String,
    pub engine: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub mode: OcrMode,
    pub pages_processed: usize,
    pub markdown: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<OcrRegion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub injection_warnings: Vec<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct OcrOptions {
    pub mode: OcrMode,
    pub max_pages: usize,
    pub concurrency: usize,
    /// Optional JSON schema string for structured OCR extraction (supported natively by GLM-OCR).
    pub json_schema: Option<String>,
}

impl Default for OcrOptions {
    fn default() -> Self {
        Self {
            mode: OcrMode::Transcribe,
            max_pages: 8,
            concurrency: 3,
            json_schema: None,
        }
    }
}

/// Probe whether a configured OpenAI-compatible VLM OCR server (`LightOnOCR-3` / `GLM-OCR` / vLLM / llama-server) is reachable.
pub async fn check_vlm_health(cfg: &OcrConfig) -> bool {
    let Some(base) = cfg.base_url.as_deref().filter(|s| !s.trim().is_empty()) else {
        return false;
    };
    let net = NetworkConfig {
        allow_private_urls: true,
        timeout_secs: 3,
        ..Default::default()
    };
    let Ok(client) = build_client(&net, None) else {
        return false;
    };
    let base = base.trim_end_matches('/');
    for suffix in ["/health", "/v1/models"] {
        let mut req = client
            .get(format!("{base}{suffix}"))
            .timeout(Duration::from_secs(2));
        if let Some(key) = cfg.api_key.as_deref().filter(|s| !s.is_empty()) {
            req = req.bearer_auth(key);
        }
        if let Ok(resp) = req.send().await
            && resp.status().is_success()
        {
            return true;
        }
    }
    false
}

/// OCR raw image bytes (PNG/JPG/WEBP) using the best available engine:
/// 1. Configured OpenAI-compatible VLM OCR server (`LightOnOCR-3-4B` / `GLM-OCR` / vLLM / llama-server)
/// 2. Local `tesseract` CPU fallback
pub async fn ocr_image_bytes(
    image_bytes: &[u8],
    mime_type: &str,
    ocr_cfg: &OcrConfig,
    opts: &OcrOptions,
) -> Result<OcrResult> {
    let started = Instant::now();
    if let Some(base) = ocr_cfg.base_url.as_deref().filter(|s| !s.trim().is_empty())
        && let Ok((raw, family)) =
            call_vlm_ocr_page(image_bytes, mime_type, base, ocr_cfg, opts).await
    {
        return Ok(finalize_ocr_result(
            family.label(),
            Some(ocr_cfg.model.clone()),
            opts.mode,
            vec![raw],
            started,
        ));
    }

    let text = run_tesseract_stdin(image_bytes).await?;
    Ok(finalize_ocr_result(
        "tesseract",
        None,
        opts.mode,
        vec![text],
        started,
    ))
}

/// Render a scanned or complex PDF into high-res PNGs (`pdftoppm -png -r 200 -scale-to 2048`,
/// matching LightOnOCR-3's official 2048px longest-edge geometry guidance) and OCR pages concurrently.
pub async fn ocr_pdf_bytes(
    pdf_bytes: &[u8],
    ocr_cfg: &OcrConfig,
    opts: &OcrOptions,
) -> Result<OcrResult> {
    let started = Instant::now();
    let max_pages = opts.max_pages.clamp(1, 40);
    let page_pngs = rasterize_pdf_pages(pdf_bytes, max_pages).await?;
    if page_pngs.is_empty() {
        return Err(LssError::Parse {
            source_name: "pdf_ocr".to_string(),
            message: "pdftoppm produced zero PNG pages from PDF".to_string(),
        });
    }

    // Tier 1: Concurrent VLM OCR fan-out if LSS_OCR_URL is configured and reachable.
    if let Some(base) = ocr_cfg.base_url.as_deref().filter(|s| !s.trim().is_empty()) {
        let family = OcrModelFamily::detect(&ocr_cfg.model);
        let concurrency = opts.concurrency.clamp(1, 6);
        let results: Vec<(usize, Result<String>)> =
            stream::iter(page_pngs.clone().into_iter().enumerate())
                .map(|(idx, png)| {
                    let base_str = base.to_string();
                    let cfg_c = ocr_cfg.clone();
                    let opts_c = opts.clone();
                    async move {
                        let res = call_vlm_ocr_page(&png, "image/png", &base_str, &cfg_c, &opts_c)
                            .await
                            .map(|(txt, _)| txt);
                        (idx, res)
                    }
                })
                .buffer_unordered(concurrency)
                .collect()
                .await;

        let mut ordered: Vec<(usize, String)> = results
            .into_iter()
            .filter_map(|(idx, r)| r.ok().map(|t| (idx, t)))
            .collect();
        if !ordered.is_empty() {
            ordered.sort_by_key(|(idx, _)| *idx);
            let pages: Vec<String> = ordered.into_iter().map(|(_, t)| t).collect();
            return Ok(finalize_ocr_result(
                family.label(),
                Some(ocr_cfg.model.clone()),
                opts.mode,
                pages,
                started,
            ));
        }
    }

    // Tier 2: Local `tesseract` CPU fallback across rendered pages.
    let mut pages = Vec::new();
    for png in &page_pngs {
        if let Ok(txt) = run_tesseract_stdin(png).await
            && !txt.trim().is_empty()
        {
            pages.push(txt);
        }
    }
    Ok(finalize_ocr_result(
        "pdftoppm_tesseract_ocr",
        None,
        opts.mode,
        pages,
        started,
    ))
}

/// Build the exact OpenAI `/v1/chat/completions` JSON payload for LightOnOCR-3, GLM-OCR, or generic VLMs.
pub fn build_vlm_ocr_payload(
    image_b64: &str,
    mime_type: &str,
    model: &str,
    opts: &OcrOptions,
) -> Value {
    let family = OcrModelFamily::detect(model);
    let data_uri = format!("data:{mime_type};base64,{image_b64}");

    let mut content = vec![json!({
        "type": "image_url",
        "image_url": { "url": data_uri }
    })];

    let prompt: Option<String> = if let Some(schema) = opts.json_schema.as_deref() {
        Some(match family {
            OcrModelFamily::GlmOcr => format!("请按下列JSON格式输出图中信息:\n{schema}"),
            _ => format!(
                "Extract the requested fields strictly as JSON matching this schema:\n{schema}"
            ),
        })
    } else {
        match family {
            // LightOnOCR-3 official spec: empty prompt ("") for transcription, exact "grounding" for layout boxes + chart tables.
            OcrModelFamily::LightOnOcr3 => match opts.mode {
                OcrMode::Transcribe => None,
                OcrMode::Grounding | OcrMode::Table | OcrMode::Formula => {
                    Some("grounding".to_string())
                }
            },
            // GLM-OCR official spec: exact task prefix prompts.
            OcrModelFamily::GlmOcr => Some(
                match opts.mode {
                    OcrMode::Transcribe | OcrMode::Grounding => "Text Recognition:",
                    OcrMode::Table => "Table Recognition:",
                    OcrMode::Formula => "Formula Recognition:",
                }
                .to_string(),
            ),
            OcrModelFamily::GenericVlm => Some(
                match opts.mode {
                    OcrMode::Transcribe | OcrMode::Grounding => {
                        "Transcribe all text, tables, and formulas from this document page into clean Markdown."
                    }
                    OcrMode::Table => {
                        "Extract all tables from this image into clean Markdown tables."
                    }
                    OcrMode::Formula => {
                        "Extract all mathematical formulas from this image in LaTeX."
                    }
                }
                .to_string(),
            ),
        }
    };

    if let Some(p) = prompt {
        content.push(json!({ "type": "text", "text": p }));
    }

    json!({
        "model": model,
        "messages": [{ "role": "user", "content": content }],
        "max_tokens": 4096,
        "temperature": 0.2,
        "top_p": 0.9
    })
}

async fn call_vlm_ocr_page(
    image_bytes: &[u8],
    mime_type: &str,
    base_url: &str,
    cfg: &OcrConfig,
    opts: &OcrOptions,
) -> Result<(String, OcrModelFamily)> {
    let net = NetworkConfig {
        allow_private_urls: true,
        timeout_secs: cfg.timeout_secs.max(15),
        ..Default::default()
    };
    let client = build_client(&net, None)?;

    let b64 = base64::engine::general_purpose::STANDARD.encode(image_bytes);
    let payload = build_vlm_ocr_payload(&b64, mime_type, &cfg.model, opts);
    let family = OcrModelFamily::detect(&cfg.model);

    let endpoint = if base_url.ends_with("/chat/completions") {
        base_url.to_string()
    } else {
        format!("{}/v1/chat/completions", base_url.trim_end_matches('/'))
    };

    let mut req = client
        .post(&endpoint)
        .json(&payload)
        .timeout(Duration::from_secs(cfg.timeout_secs.max(15)));
    if let Some(key) = cfg.api_key.as_deref().filter(|s| !s.is_empty()) {
        req = req.bearer_auth(key);
    }

    let resp = req.send().await.map_err(|e| LssError::Upstream {
        provider: family.label().to_string(),
        message: format!("OCR VLM request failed: {e}"),
    })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: family.label().to_string(),
            message: format!("OCR VLM returned HTTP {}", resp.status()),
        });
    }

    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: family.label().to_string(),
        message: e.to_string(),
    })?;
    let text = val
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();

    if text.is_empty() {
        return Err(LssError::Parse {
            source_name: family.label().to_string(),
            message: "OCR VLM returned empty content".to_string(),
        });
    }
    Ok((text, family))
}

/// Parse LightOnOCR-3 grounded blocks (`![label](x1,y1,x2,y2)\n...`) into typed regions
/// and render clean agent-ready Markdown (converting embedded chart/table HTML into GFM pipe tables).
pub fn parse_lighton_grounded_blocks(raw: &str, page_num: usize) -> (String, Vec<OcrRegion>) {
    let mut regions = Vec::new();
    let mut clean_blocks = Vec::new();

    let mut current_header: Option<(String, [u16; 4])> = None;
    let mut current_lines: Vec<String> = Vec::new();

    let flush = |hdr: Option<(String, [u16; 4])>,
                 lines: &mut Vec<String>,
                 regions: &mut Vec<OcrRegion>,
                 clean: &mut Vec<String>| {
        let body = lines.join("\n").trim().to_string();
        lines.clear();
        if body.is_empty() {
            return;
        }
        let converted = if body.contains("<table") {
            html_table_to_markdown(&body)
        } else {
            body
        };
        if let Some((label, bbox)) = hdr {
            regions.push(OcrRegion {
                page: page_num,
                label,
                bbox,
                content: converted.clone(),
            });
        }
        clean.push(converted);
    };

    for line in raw.lines() {
        if let Some((label, bbox)) = parse_bbox_header(line.trim()) {
            flush(
                current_header.take(),
                &mut current_lines,
                &mut regions,
                &mut clean_blocks,
            );
            current_header = Some((label, bbox));
        } else {
            current_lines.push(line.to_string());
        }
    }
    flush(
        current_header.take(),
        &mut current_lines,
        &mut regions,
        &mut clean_blocks,
    );

    (clean_blocks.join("\n\n"), regions)
}

fn parse_bbox_header(line: &str) -> Option<(String, [u16; 4])> {
    let rest = line.strip_prefix("![")?;
    let (label, coords_part) = rest.split_once("](")?;
    let coords = coords_part.strip_suffix(')')?;
    let nums: Vec<u16> = coords
        .split(',')
        .map(|s| s.trim().parse::<u16>().ok())
        .collect::<Option<Vec<_>>>()?;
    if nums.len() != 4 || label.is_empty() {
        return None;
    }
    Some((label.to_string(), [nums[0], nums[1], nums[2], nums[3]]))
}

fn html_table_to_markdown(html: &str) -> String {
    let doc = scraper::Html::parse_fragment(html);
    let tr_sel = scraper::Selector::parse("tr").unwrap();
    let cell_sel = scraper::Selector::parse("th, td").unwrap();
    let mut rows: Vec<Vec<String>> = Vec::new();
    for tr in doc.select(&tr_sel) {
        let cells: Vec<String> = tr
            .select(&cell_sel)
            .map(|c| {
                c.text()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .replace('|', "\\|")
            })
            .collect();
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    if rows.is_empty() {
        return html.to_string();
    }
    let width = rows.iter().map(Vec::len).max().unwrap_or(1);
    let mut out = String::new();
    for (idx, mut r) in rows.into_iter().enumerate() {
        r.resize(width, String::new());
        out.push_str("| ");
        out.push_str(&r.join(" | "));
        out.push_str(" |\n");
        if idx == 0 {
            out.push_str("| ");
            out.push_str(&vec!["---"; width].join(" | "));
            out.push_str(" |\n");
        }
    }
    out.trim_end().to_string()
}

fn finalize_ocr_result(
    engine: &str,
    model: Option<String>,
    mode: OcrMode,
    raw_pages: Vec<String>,
    started: Instant,
) -> OcrResult {
    let pages_processed = raw_pages.len();
    let mut all_regions = Vec::new();
    let mut md_parts = Vec::new();

    for (idx, raw) in raw_pages.into_iter().enumerate() {
        let page_num = idx + 1;
        let (page_md, mut regions) = parse_lighton_grounded_blocks(&raw, page_num);
        all_regions.append(&mut regions);
        let body = if page_md.trim().is_empty() {
            raw.trim().to_string()
        } else {
            page_md
        };
        if pages_processed > 1 {
            md_parts.push(format!("## Page {page_num}\n\n{body}"));
        } else {
            md_parts.push(body);
        }
    }

    let combined = md_parts.join("\n\n");
    let scan = scan_bytes_with_options(combined.as_bytes(), "ocr.md", None, false);
    let injection_warnings: Vec<String> = scan
        .findings
        .into_iter()
        .map(|f| format!("{}: {}", f.rule, f.detail))
        .collect();

    OcrResult {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        engine: engine.to_string(),
        model,
        mode,
        pages_processed,
        markdown: sanitize_external_text(&combined, 120_000),
        regions: all_regions,
        injection_warnings,
        elapsed_ms: started.elapsed().as_millis() as u64,
    }
}

async fn rasterize_pdf_pages(pdf_bytes: &[u8], max_pages: usize) -> Result<Vec<Vec<u8>>> {
    let tmp_dir = std::env::temp_dir().join(format!(
        "lss-ocr-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    tokio::fs::create_dir_all(&tmp_dir)
        .await
        .map_err(|e| LssError::Io {
            path: tmp_dir.display().to_string(),
            message: e.to_string(),
        })?;

    let pdf_path = tmp_dir.join("in.pdf");
    let prefix = tmp_dir.join("page");
    tokio::fs::write(&pdf_path, pdf_bytes)
        .await
        .map_err(|e| LssError::Io {
            path: pdf_path.display().to_string(),
            message: e.to_string(),
        })?;

    let last_page = max_pages.to_string();
    let status = tokio::time::timeout(
        Duration::from_secs(20),
        Command::new("pdftoppm")
            .args([
                "-png",
                "-r",
                "200",
                "-scale-to",
                "2048",
                "-f",
                "1",
                "-l",
                &last_page,
                &pdf_path.display().to_string(),
                &prefix.display().to_string(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
    )
    .await;

    let mut page_files = Vec::new();
    if status.is_ok_and(|s| s.is_ok_and(|st| st.success()))
        && let Ok(mut rd) = tokio::fs::read_dir(&tmp_dir).await
    {
        while let Ok(Some(e)) = rd.next_entry().await {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("png") {
                page_files.push(p);
            }
        }
    }
    page_files.sort();

    let mut out = Vec::with_capacity(page_files.len());
    for p in page_files {
        if let Ok(bytes) = tokio::fs::read(&p).await {
            out.push(bytes);
        }
    }
    let _ = tokio::fs::remove_dir_all(&tmp_dir).await;
    Ok(out)
}

pub(crate) fn tesseract_command() -> Command {
    let mut cmd = Command::new("tesseract");
    cmd.args(["stdin", "stdout", "--psm", "3", "-l", "eng"])
        .kill_on_drop(true);
    cmd
}

/// Fast local CPU OCR fallback via `tesseract` over stdin/stdout.
pub async fn run_tesseract_stdin(image_bytes: &[u8]) -> Result<String> {
    let mut child = tesseract_command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| LssError::ToolMissing {
            tool: "tesseract".to_string(),
            hint: format!(
                "install tesseract or configure LSS_OCR_URL (LightOnOCR-3 / GLM-OCR): {e}"
            ),
        })?;

    let mut stdin = child.stdin.take();
    let payload = image_bytes.to_vec();
    let writer = tokio::spawn(async move {
        if let Some(mut s) = stdin.take() {
            let _ = s.write_all(&payload).await;
            let _ = s.shutdown().await;
        }
    });

    let output = tokio::time::timeout(Duration::from_secs(20), child.wait_with_output())
        .await
        .map_err(|_| LssError::Upstream {
            provider: "tesseract".to_string(),
            message: "OCR timed out after 20s".to_string(),
        })?
        .map_err(|e| LssError::Upstream {
            provider: "tesseract".to_string(),
            message: e.to_string(),
        })?;
    let _ = writer.await;

    if !output.status.success() {
        return Err(LssError::Upstream {
            provider: "tesseract".to_string(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_exact_lightonocr3_and_glm_ocr_wire_payloads() {
        let lighton_trans = build_vlm_ocr_payload(
            "AAAA",
            "image/png",
            "lightonai/LightOnOCR-3-4B",
            &OcrOptions {
                mode: OcrMode::Transcribe,
                ..Default::default()
            },
        );
        // LightOnOCR-3 transcription mode requires ONLY image_url (no text prompt).
        assert_eq!(
            lighton_trans["messages"][0]["content"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let lighton_ground = build_vlm_ocr_payload(
            "AAAA",
            "image/png",
            "lightonai/LightOnOCR-3-4B",
            &OcrOptions {
                mode: OcrMode::Grounding,
                ..Default::default()
            },
        );
        assert_eq!(
            lighton_ground["messages"][0]["content"][1]["text"],
            "grounding"
        );

        let glm_table = build_vlm_ocr_payload(
            "AAAA",
            "image/png",
            "zai-org/GLM-OCR",
            &OcrOptions {
                mode: OcrMode::Table,
                ..Default::default()
            },
        );
        assert_eq!(
            glm_table["messages"][0]["content"][1]["text"],
            "Table Recognition:"
        );
    }

    #[test]
    fn parses_lighton_grounded_regions_and_converts_chart_tables() {
        let raw = "![title](80,70,920,140)\n# Q4 Report\n\n![chart](540,285,920,545)\n<table><tr><th>Year</th><th>Revenue</th></tr><tr><td>2025</td><td>$12M</td></tr></table>";
        let (md, regions) = parse_lighton_grounded_blocks(raw, 1);
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].label, "title");
        assert_eq!(regions[0].bbox, [80, 70, 920, 140]);
        assert_eq!(regions[1].label, "chart");
        assert!(md.contains("| Year | Revenue |"));
        assert!(md.contains("| 2025 | $12M |"));
    }
}
