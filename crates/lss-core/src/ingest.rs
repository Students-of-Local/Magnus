mod manual;
mod mixed_pdf;

use flate2::read::{DeflateDecoder, ZlibDecoder};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::config::Config;
use crate::crawl::markdown::extract_html;
use crate::error::{LssError, Result};
use crate::http::{build_client_with_privacy, fetch_bounded_with_transport, resolve_transport};
use crate::proxy::ProxyPool;
use crate::scanner::{self, ScanReport, ThreatSeverity};
use crate::security::{UNTRUSTED_DATA_NOTICE, sanitize_external_text};

const MAX_TEXT_CHARS: usize = 2_000_000;
const MAX_ZIP_UNCOMPRESSED_TOTAL: usize = 48 * 1024 * 1024;
const MAX_ZIP_ENTRY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct IngestOptions {
    /// Optional query used to BM25-rank chunks so agents receive only the most relevant sections.
    pub query: Option<String>,
    /// Maximum target tokens per chunk (approx 4 chars/token, default 400).
    pub chunk_tokens: usize,
    /// Maximum number of chunks returned (default 12; when `query` is set, returns top-K BM25 chunks).
    pub top_chunks: usize,
    /// Maximum characters in the top-level `markdown` preview field (default 24,000).
    pub max_markdown_chars: usize,
    pub private_mode: bool,
    pub use_tor: bool,
    pub use_proxy: bool,
}

impl Default for IngestOptions {
    fn default() -> Self {
        Self {
            query: None,
            chunk_tokens: 400,
            top_chunks: 12,
            max_markdown_chars: 24_000,
            private_mode: false,
            use_tor: false,
            use_proxy: false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExtractedEntities {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dois: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arxiv_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub isbns: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emails: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dates: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub money_amounts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentChunk {
    pub index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    pub char_start: usize,
    pub char_end: usize,
    pub approx_tokens: usize,
    pub score: f64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestResult {
    pub safety_notice: String,
    pub source: String,
    pub format: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub total_chars: usize,
    pub approx_total_tokens: usize,
    pub total_chunks: usize,
    pub query_ranked: bool,
    pub elapsed_ms: u64,
    pub markdown: String,
    pub chunks: Vec<AgentChunk>,
    pub entities: ExtractedEntities,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, serde_json::Value>,
    pub scan: ScanReport,
    pub untrusted_source: bool,
}

/// Ingest any local file path OR remote HTTP/HTTPS URL (PDF, EPUB, DOCX, PPTX, ODT, CSV, TSV,
/// XML/RSS, JSON/JSONL, HTML, logs, cables, plain text) into clean, scanned, entity-extracted,
/// BM25-ranked agent-ready Markdown and chunks.
pub async fn ingest_target(
    target: &str,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
    opts: &IngestOptions,
) -> Result<IngestResult> {
    if target.starts_with("http://") || target.starts_with("https://") {
        let transport = resolve_transport(
            opts.private_mode,
            opts.use_tor,
            opts.use_proxy,
            None,
            cfg,
            proxy_pool,
        )
        .await?;
        let mut net = cfg.network.clone();
        // Allow larger documents (PDFs/EPUBs up to 32 MB) during explicit ingestion.
        net.max_body_bytes = net.max_body_bytes.max(32 * 1024 * 1024);
        let client = build_client_with_privacy(
            &net,
            transport.proxy_url.as_deref(),
            transport.private_mode,
        )?;
        let fetched = fetch_bounded_with_transport(
            &client,
            target,
            &net,
            None,
            transport.via_tor,
            transport.private_mode,
        )
        .await?;
        if fetched.status >= 400 {
            return Err(LssError::Upstream {
                provider: "ingest".to_string(),
                message: format!("HTTP {} fetching {}", fetched.status, fetched.final_url),
            });
        }
        return ingest_bytes_with_ocr(
            &fetched.bytes,
            &fetched.final_url,
            Some(&fetched.content_type),
            opts,
            &cfg.ocr,
        )
        .await;
    }

    let path = Path::new(target);
    let bytes = tokio::fs::read(path).await.map_err(|e| LssError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    ingest_bytes_with_ocr(&bytes, &path.display().to_string(), None, opts, &cfg.ocr).await
}

/// Ingest an in-memory byte buffer of any unstructured or semi-structured format.
pub async fn ingest_bytes(
    data: &[u8],
    source_name: &str,
    content_type: Option<&str>,
    opts: &IngestOptions,
) -> Result<IngestResult> {
    ingest_bytes_with_ocr(
        data,
        source_name,
        content_type,
        opts,
        &crate::config::OcrConfig::default(),
    )
    .await
}

pub async fn ingest_bytes_with_ocr(
    data: &[u8],
    source_name: &str,
    content_type: Option<&str>,
    opts: &IngestOptions,
    ocr_cfg: &crate::config::OcrConfig,
) -> Result<IngestResult> {
    let started = Instant::now();

    // 1. Mandatory multi-GB/s Rust malware, zip-bomb, masquerade, and prompt-injection scan FIRST!
    let scan = scanner::scan_bytes(data, source_name, None);
    let critical_malware: Vec<String> = scan
        .findings
        .iter()
        .filter(|f| {
            f.severity == ThreatSeverity::Critical
                && !matches!(
                    f.category,
                    scanner::ThreatCategory::PromptInjection
                        | scanner::ThreatCategory::UnicodeSmuggling
                )
        })
        .map(|f| format!("{} ({})", f.rule, f.detail))
        .collect();
    if !critical_malware.is_empty() {
        return Err(LssError::SsrfBlocked {
            host: source_name.to_string(),
            reason: format!(
                "refused to ingest file due to Critical malware/archive threat: {}",
                critical_malware.join("; ")
            ),
        });
    }

    let format = detect_ingest_format(data, source_name, content_type);
    let mut title = infer_title_from_source(source_name);
    let mut author: Option<String> = None;
    let mut metadata: BTreeMap<String, serde_json::Value> = BTreeMap::new();

    let topic = manual::Topic::parse(opts.query.as_deref())?;
    let raw_markdown = match format.as_str() {
        "pdf" => {
            let (md, meta) = extract_pdf(data, ocr_cfg).await?;
            if let Some(t) = meta.get("title").and_then(|v| v.as_str())
                && !t.is_empty()
            {
                title = t.to_string();
            }
            if let Some(a) = meta.get("author").and_then(|v| v.as_str())
                && !a.is_empty()
            {
                author = Some(a.to_string());
            }
            metadata.extend(meta);
            md
        }
        "epub" => {
            let epub = extract_epub(data)?;
            if let Some(tt) = epub.title {
                title = tt;
            }
            author = epub.author;
            metadata.extend(epub.metadata);
            epub.markdown
        }
        "docx" | "pptx" | "odt" => {
            let (md, meta) = extract_office_zip(data, &format)?;
            metadata.extend(meta);
            md
        }
        "csv" | "tsv" => {
            let delim = if format == "tsv" { b'\t' } else { b',' };
            let text = String::from_utf8_lossy(data);
            let (md, meta) = extract_delimited(&text, delim);
            metadata.extend(meta);
            md
        }
        "json" | "jsonl" => {
            let text = String::from_utf8_lossy(data);
            let (md, meta) = extract_json_or_jsonl(&text);
            metadata.extend(meta);
            md
        }
        "xml" | "rss" => {
            let text = String::from_utf8_lossy(data);
            let (md, t) = extract_xml_or_rss(&text);
            if let Some(tt) = t {
                title = tt;
            }
            md
        }
        "image_ocr" => {
            let mime = detect_image_mime(data, source_name);
            let ocr_res = crate::ocr::ocr_image_bytes(
                data,
                mime,
                ocr_cfg,
                &crate::ocr::OcrOptions::default(),
            )
            .await?;
            metadata.insert(
                "ocr_engine".to_string(),
                serde_json::Value::from(ocr_res.engine),
            );
            if let Some(m) = ocr_res.model {
                metadata.insert("ocr_model".to_string(), serde_json::Value::from(m));
            }
            if !ocr_res.regions.is_empty() {
                metadata.insert(
                    "ocr_regions".to_string(),
                    serde_json::to_value(&ocr_res.regions).unwrap_or(serde_json::Value::Null),
                );
            }
            ocr_res.markdown
        }
        "html" => {
            let html = String::from_utf8_lossy(data);
            let mut doc = scraper::Html::parse_document(&html);
            let base = topic
                .as_ref()
                .and_then(|_| manual::document_base(&doc, source_name));
            let render_base = base.as_ref().map_or(source_name, |url| url.as_str());
            let extracted = crate::crawl::markdown::extract_document(
                &html,
                &mut doc,
                render_base,
                2_000_000,
                topic.is_some(),
            );
            if let Some(topic) = &topic {
                if let Some(reason) = extracted.challenge_detected {
                    return Err(LssError::ChallengeBlocked {
                        url: source_name.into(),
                        reason,
                    });
                }
                if extracted.js_heavy_detected {
                    return Err(LssError::Parse {
                        source_name: source_name.into(),
                        message: "Manual still loading. Try a public text version.".into(),
                    });
                }
                metadata.insert(
                    "manual".into(),
                    topic.leads(&doc, source_name, base.as_ref()),
                );
            }
            if !extracted.title.is_empty() {
                title = extracted.title;
            }
            if let Some(prod) = extracted.product {
                metadata.insert(
                    "product".to_string(),
                    serde_json::to_value(prod).unwrap_or(serde_json::Value::Null),
                );
            }
            extracted.markdown
        }
        _ => {
            let text = String::from_utf8_lossy(data);
            structure_messy_text(&text)
        }
    };

    let clean_full = sanitize_external_text(&raw_markdown, MAX_TEXT_CHARS);
    let total_chars = clean_full.len();
    let approx_total_tokens = total_chars.div_ceil(4);

    // 2. Zero-LLM entity & structural extraction.
    let entities = extract_entities(&clean_full);

    // 3. Semantic heading/paragraph-aligned chunking + fast pure-Rust BM25 query ranking.
    let chunk_chars = opts.chunk_tokens.clamp(100, 4_000) * 4;
    let mut chunks = chunk_markdown(&clean_full, chunk_chars, 160);
    let total_chunks = chunks.len();

    let query_ranked = if let Some(q) = opts.query.as_deref().filter(|s| !s.trim().is_empty()) {
        if let Some(topic) = topic {
            topic.rank(&mut chunks, &clean_full, chunk_chars);
            let report = metadata.entry("manual".into()).or_insert_with(|| {
                serde_json::json!({
                    "check_edition":true, "leads":[], "at_limit":false
                })
            });
            if chunks.len() > opts.top_chunks.clamp(1, 64) || total_chars >= 2_000_000 {
                report["at_limit"] = true.into();
            }
        } else {
            rank_chunks(
                q,
                &mut chunks,
                metadata.get("pdf_engine").and_then(|v| v.as_str()) == Some("pdftotext+tesseract"),
            );
        }
        true
    } else {
        false
    };

    chunks.truncate(opts.top_chunks.clamp(1, 64));

    let markdown_preview = if clean_full.len() > opts.max_markdown_chars {
        let mut end = opts.max_markdown_chars;
        while end > 0 && !clean_full.is_char_boundary(end) {
            end -= 1;
        }
        format!(
            "{}\n\n[... truncated {} chars; inspect `chunks` or pass `--query` for targeted BM25 retrieval ...]",
            &clean_full[..end],
            clean_full.len() - end
        )
    } else {
        clean_full
    };

    Ok(IngestResult {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        source: source_name.to_string(),
        format,
        title: sanitize_external_text(&title, 240),
        author: author.map(|a| sanitize_external_text(&a, 160)),
        total_chars,
        approx_total_tokens,
        total_chunks,
        query_ranked,
        elapsed_ms: started.elapsed().as_millis() as u64,
        markdown: markdown_preview,
        chunks,
        entities,
        metadata,
        scan,
        untrusted_source: true,
    })
}

/// Detect whether raw bytes/content-type represent a structured binary/unstructured format
/// that `lss scrape` should route through `ingest_bytes`.
pub fn is_rich_unstructured_format(
    data: &[u8],
    url_or_path: &str,
    content_type: Option<&str>,
) -> bool {
    let fmt = detect_ingest_format(data, url_or_path, content_type);
    matches!(
        fmt.as_str(),
        "pdf" | "epub" | "docx" | "pptx" | "odt" | "csv" | "tsv" | "rss"
    )
}

pub fn detect_ingest_format(data: &[u8], source_name: &str, content_type: Option<&str>) -> String {
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    let lower_name = source_name
        .split(['?', '#'])
        .next()
        .unwrap_or(source_name)
        .to_ascii_lowercase();

    if data.starts_with(b"%PDF-") || ct.contains("application/pdf") || lower_name.ends_with(".pdf")
    {
        return "pdf".to_string();
    }
    if data.starts_with(b"PK\x03\x04") {
        if ct.contains("epub")
            || lower_name.ends_with(".epub")
            || lower_name.contains(".epub")
            || zip_contains_name(data, "META-INF/container.xml")
        {
            return "epub".to_string();
        }
        if lower_name.ends_with(".docx") || zip_contains_name(data, "word/document.xml") {
            return "docx".to_string();
        }
        if lower_name.ends_with(".pptx") || zip_contains_name(data, "ppt/presentation.xml") {
            return "pptx".to_string();
        }
        if lower_name.ends_with(".odt") || zip_contains_name(data, "content.xml") {
            return "odt".to_string();
        }
    }
    if data.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a])
        || data.starts_with(&[0xff, 0xd8, 0xff])
        || ct.starts_with("image/")
        || lower_name.ends_with(".png")
        || lower_name.ends_with(".jpg")
        || lower_name.ends_with(".jpeg")
        || lower_name.ends_with(".webp")
    {
        return "image_ocr".to_string();
    }
    if ct.contains("text/csv") || lower_name.ends_with(".csv") {
        return "csv".to_string();
    }
    if ct.contains("tab-separated") || lower_name.ends_with(".tsv") {
        return "tsv".to_string();
    }
    if ct.contains("rss") || ct.contains("atom") {
        return "rss".to_string();
    }
    if ct.contains("application/json")
        || lower_name.ends_with(".json")
        || lower_name.ends_with(".jsonl")
    {
        return if lower_name.ends_with(".jsonl") {
            "jsonl".to_string()
        } else {
            "json".to_string()
        };
    }

    let head = String::from_utf8_lossy(&data[..data.len().min(512)])
        .trim_start()
        .to_string();
    let head_low = head.to_ascii_lowercase();
    if head_low.starts_with("<rss") || head_low.starts_with("<feed") {
        return "rss".to_string();
    }
    if head_low.starts_with("<?xml") {
        return if head_low.contains("<rss") || head_low.contains("<feed") {
            "rss".to_string()
        } else {
            "xml".to_string()
        };
    }
    if ct.contains("text/html")
        || lower_name.ends_with(".html")
        || lower_name.ends_with(".htm")
        || head_low.starts_with("<!doctype html")
        || head_low.starts_with("<html")
    {
        return "html".to_string();
    }
    if (head.starts_with('{') || head.starts_with('['))
        && serde_json::from_slice::<serde_json::Value>(data).is_ok()
    {
        return "json".to_string();
    }
    "text".to_string()
}

/// Extract text & metadata from PDF bytes:
/// Fast path: streams bytes straight into Poppler `pdftotext - -` (~15-30ms, full Unicode/CID).
/// Pure-Rust fallback: decompresses FlateDecode streams via `flate2` and decodes PDF text operators.
/// Scanned PDF fallback: delegates to `crate::ocr` (LightOnOCR-3 / GLM-OCR VLM -> local tesseract).
async fn extract_pdf(
    data: &[u8],
    ocr_cfg: &crate::config::OcrConfig,
) -> Result<(String, BTreeMap<String, serde_json::Value>)> {
    let mut meta = BTreeMap::new();
    let raw_lossy = String::from_utf8_lossy(&data[..data.len().min(65536)]);
    if let Some(t) = extract_pdf_info_field(&raw_lossy, "/Title") {
        meta.insert("title".to_string(), serde_json::Value::from(t));
    }
    if let Some(a) = extract_pdf_info_field(&raw_lossy, "/Author") {
        meta.insert("author".to_string(), serde_json::Value::from(a));
    }

    let poppler = run_pdftotext_stdin(data).await.ok();
    if let Some(poppler_text) = poppler.as_ref()
        && mixed_pdf::has_native_text(poppler_text)
    {
        meta.insert(
            "pdf_engine".to_string(),
            serde_json::Value::from("pdftotext"),
        );
        let text = mixed_pdf::recover(poppler.unwrap(), mixed_pdf::BUDGET, &mut meta, |page| {
            mixed_pdf::read_page(data, page)
        })
        .await;
        return Ok((text, meta));
    }

    // Pure-Rust FlateDecode stream fallback first.
    let pure = extract_pdf_pure_rust(data);
    let mapped = poppler.as_deref();
    if mapped.is_none() {
        meta.insert("pdf_page_map_unavailable".into(), true.into());
    }
    if !pure.trim().is_empty() && (mapped.is_none() || pure.trim().len() >= 40) {
        meta.insert(
            "pdf_engine".to_string(),
            serde_json::Value::from("rust_flate_stream"),
        );
        return Ok((structure_messy_text(&pure), meta));
    }

    // Failure to classify pages is not evidence that the document is image-only.
    let ocr_cfg = mixed_pdf::fallback_config(mapped, &pure, ocr_cfg);
    if let Ok(ocr_res) =
        crate::ocr::ocr_pdf_bytes(data, &ocr_cfg, &crate::ocr::OcrOptions::default()).await
        && !ocr_res.markdown.trim().is_empty()
    {
        meta.insert(
            "pdf_engine".to_string(),
            serde_json::Value::from(ocr_res.engine),
        );
        if let Some(m) = ocr_res.model {
            meta.insert("ocr_model".to_string(), serde_json::Value::from(m));
        }
        return Ok((structure_messy_text(&ocr_res.markdown), meta));
    }

    meta.insert(
        "pdf_engine".to_string(),
        serde_json::Value::from("rust_flate_stream"),
    );
    Ok((structure_messy_text(&pure), meta))
}

fn detect_image_mime(data: &[u8], source_name: &str) -> &'static str {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if data.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "image/webp"
    } else if source_name.to_ascii_lowercase().ends_with(".jpg")
        || source_name.to_ascii_lowercase().ends_with(".jpeg")
    {
        "image/jpeg"
    } else if source_name.to_ascii_lowercase().ends_with(".webp") {
        "image/webp"
    } else {
        "image/png"
    }
}

async fn run_pdftotext_stdin(pdf_bytes: &[u8]) -> Result<String> {
    let mut child = Command::new("pdftotext")
        // Poppler separates physical pages with form feeds, even when a scan has no text.
        .args(["-enc", "UTF-8", "-", "-"])
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| LssError::ToolMissing {
            tool: "pdftotext".to_string(),
            hint: e.to_string(),
        })?;

    let mut stdin = child.stdin.take();
    let payload = pdf_bytes.to_vec();
    let write_task = tokio::spawn(async move {
        if let Some(mut s) = stdin.take() {
            let _ = s.write_all(&payload).await;
            let _ = s.shutdown().await;
        }
    });

    let output = tokio::time::timeout(Duration::from_secs(12), child.wait_with_output())
        .await
        .map_err(|_| LssError::Upstream {
            provider: "pdftotext".to_string(),
            message: "timed out after 12s".to_string(),
        })?
        .map_err(|e| LssError::Upstream {
            provider: "pdftotext".to_string(),
            message: e.to_string(),
        })?;
    let _ = write_task.await;

    if !output.status.success() {
        return Err(LssError::Upstream {
            provider: "pdftotext".to_string(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn extract_pdf_info_field(head: &str, key: &str) -> Option<String> {
    let idx = head.find(key)?;
    let rest = head[idx + key.len()..].trim_start();
    if !rest.starts_with('(') {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest[1..].chars() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            ')' => break,
            c => out.push(c),
        }
    }
    let trimmed = out.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Pure-Rust zero-dependency PDF text stream extractor (handles uncompressed & FlateDecode streams).
pub fn extract_pdf_pure_rust(data: &[u8]) -> String {
    let mut out = String::new();
    let mut pos = 0usize;
    let stream_marker = b"stream";
    let endstream_marker = b"endstream";

    // First scan raw uncompressed text blocks (covers simple generated PDFs).
    extract_pdf_text_operators(data, &mut out);

    while let Some(rel) = find_subslice(&data[pos..], stream_marker) {
        let mut s_start = pos + rel + stream_marker.len();
        if s_start < data.len() && data[s_start] == b'\r' {
            s_start += 1;
        }
        if s_start < data.len() && data[s_start] == b'\n' {
            s_start += 1;
        }
        let Some(end_rel) = find_subslice(&data[s_start..], endstream_marker) else {
            break;
        };
        let raw_stream = &data[s_start..s_start + end_rel];
        pos = s_start + end_rel + endstream_marker.len();

        // Try zlib FlateDecode decompression with bounded cap.
        let mut dec = ZlibDecoder::new(raw_stream).take(2 * 1024 * 1024);
        let mut inflated = Vec::new();
        if dec.read_to_end(&mut inflated).is_ok() && !inflated.is_empty() {
            extract_pdf_text_operators(&inflated, &mut out);
        }
        if out.len() > 1_500_000 {
            break;
        }
    }
    out
}

fn extract_pdf_text_operators(stream: &[u8], out: &mut String) {
    let mut i = 0usize;
    while i < stream.len() {
        if stream[i] == b'(' {
            i += 1;
            let mut literal = Vec::new();
            let mut depth = 1usize;
            while i < stream.len() && depth > 0 {
                let b = stream[i];
                if b == b'\\' && i + 1 < stream.len() {
                    i += 1;
                    match stream[i] {
                        b'n' => literal.push(b'\n'),
                        b'r' => literal.push(b'\r'),
                        b't' => literal.push(b'\t'),
                        other => literal.push(other),
                    }
                } else if b == b'(' {
                    depth += 1;
                    literal.push(b);
                } else if b == b')' {
                    depth -= 1;
                    if depth > 0 {
                        literal.push(b);
                    }
                } else {
                    literal.push(b);
                }
                i += 1;
            }
            // Only keep readable printable text chunks followed soon by Tj / TJ / '.
            let lookahead = &stream[i..(i + 24).min(stream.len())];
            if (find_subslice(lookahead, b"Tj").is_some()
                || find_subslice(lookahead, b"TJ").is_some()
                || lookahead.contains(&b'\''))
                && let Ok(s) = std::str::from_utf8(&literal)
            {
                let printable = s
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
                    .count();
                if printable >= 2 && printable * 4 >= s.chars().count() * 3 {
                    out.push_str(s);
                    out.push(' ');
                }
            }
        } else {
            i += 1;
        }
    }
    if !out.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
}

struct ExtractedEpub {
    markdown: String,
    title: Option<String>,
    author: Option<String>,
    metadata: BTreeMap<String, serde_json::Value>,
}

/// Pure-Rust EPUB reader: parses ZIP entries, container.xml, OPF metadata & spine order,
/// and converts chapters to clean Markdown (stripping hidden DOM prompt-injection traps).
fn extract_epub(data: &[u8]) -> Result<ExtractedEpub> {
    let files = read_zip_entries_bounded(data)?;
    let mut meta = BTreeMap::new();
    meta.insert(
        "zip_entries".to_string(),
        serde_json::Value::from(files.len()),
    );

    let opf_path = files
        .get("META-INF/container.xml")
        .and_then(|b| {
            let xml = String::from_utf8_lossy(b);
            extract_attr(&xml, "full-path")
        })
        .or_else(|| files.keys().find(|k| k.ends_with(".opf")).cloned());

    let mut title = None;
    let mut author = None;
    let mut chapter_paths: Vec<String> = Vec::new();

    if let Some(opf) = opf_path
        && let Some(opf_bytes) = files.get(&opf)
    {
        let opf_xml = String::from_utf8_lossy(opf_bytes);
        title = extract_xml_value(&opf_xml, "dc:title")
            .or_else(|| extract_xml_value(&opf_xml, "title"));
        author = extract_xml_value(&opf_xml, "dc:creator");
        let base_dir = opf
            .rsplit_once('/')
            .map(|(d, _)| format!("{d}/"))
            .unwrap_or_default();

        // Parse manifest id -> href and spine itemref idref order.
        let mut manifest: HashMap<String, String> = HashMap::new();
        for tag in opf_xml.split("<item ") {
            if let Some(end) = tag.find('>') {
                let attrs = &tag[..end];
                if let (Some(id), Some(href)) =
                    (extract_attr(attrs, "id"), extract_attr(attrs, "href"))
                {
                    manifest.insert(id, format!("{base_dir}{href}"));
                }
            }
        }
        for tag in opf_xml.split("<itemref ") {
            if let Some(end) = tag.find('>') {
                let attrs = &tag[..end];
                if let Some(idref) = extract_attr(attrs, "idref")
                    && let Some(path) = manifest.get(&idref)
                {
                    chapter_paths.push(path.clone());
                }
            }
        }
    }

    if chapter_paths.is_empty() {
        let mut fallback: Vec<String> = files
            .keys()
            .filter(|k| {
                let l = k.to_ascii_lowercase();
                l.ends_with(".xhtml") || l.ends_with(".html") || l.ends_with(".htm")
            })
            .cloned()
            .collect();
        fallback.sort();
        chapter_paths = fallback;
    }

    let mut md = String::new();
    if let Some(t) = &title {
        md.push_str(&format!("# {t}\n\n"));
    }
    let mut chapters_extracted = 0usize;
    for path in chapter_paths.iter().take(200) {
        if let Some(bytes) = files.get(path) {
            let html = String::from_utf8_lossy(bytes);
            let extracted = extract_html(&html, "https://local.epub/", 500_000);
            if !extracted.markdown.trim().is_empty() {
                md.push_str(&extracted.markdown);
                md.push_str("\n\n");
                chapters_extracted += 1;
            }
        }
        if md.len() >= 1_800_000 {
            break;
        }
    }

    meta.insert(
        "chapters_extracted".to_string(),
        serde_json::Value::from(chapters_extracted),
    );
    Ok(ExtractedEpub {
        markdown: md,
        title,
        author,
        metadata: meta,
    })
}

/// Pure-Rust DOCX, PPTX, and ODT XML text extractor over ZIP container.
fn extract_office_zip(
    data: &[u8],
    format: &str,
) -> Result<(String, BTreeMap<String, serde_json::Value>)> {
    let files = read_zip_entries_bounded(data)?;
    let mut meta = BTreeMap::new();
    let mut md = String::new();

    match format {
        "docx" => {
            if let Some(doc_xml) = files.get("word/document.xml") {
                let xml = String::from_utf8_lossy(doc_xml);
                for para in xml.split("</w:p>") {
                    let mut line = String::new();
                    for run in para.split("<w:t") {
                        if let Some((_, after)) = run.split_once('>')
                            && let Some((text, _)) = after.split_once("</w:t>")
                        {
                            line.push_str(&unescape_xml(text));
                        }
                    }
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        if para.contains("Heading1") {
                            md.push_str(&format!("# {trimmed}\n\n"));
                        } else if para.contains("Heading2") {
                            md.push_str(&format!("## {trimmed}\n\n"));
                        } else {
                            md.push_str(trimmed);
                            md.push_str("\n\n");
                        }
                    }
                }
            }
        }
        "pptx" => {
            let mut slides: Vec<String> = files
                .keys()
                .filter(|k| k.starts_with("ppt/slides/slide") && k.ends_with(".xml"))
                .cloned()
                .collect();
            slides.sort();
            meta.insert("slides".to_string(), serde_json::Value::from(slides.len()));
            for (idx, key) in slides.iter().enumerate() {
                if let Some(raw) = files.get(key) {
                    let xml = String::from_utf8_lossy(raw);
                    md.push_str(&format!("## Slide {}\n\n", idx + 1));
                    for seg in xml.split("<a:t>") {
                        if let Some((text, _)) = seg.split_once("</a:t>") {
                            let clean = unescape_xml(text);
                            if !clean.trim().is_empty() {
                                md.push_str(clean.trim());
                                md.push('\n');
                            }
                        }
                    }
                    md.push('\n');
                }
            }
        }
        _ => {
            if let Some(raw) = files.get("content.xml") {
                let xml = String::from_utf8_lossy(raw);
                for para in xml.split("</text:p>") {
                    let stripped = crate::search::web::strip_simple_html_tags(para);
                    let trimmed = unescape_xml(stripped.trim());
                    if !trimmed.is_empty() {
                        md.push_str(&trimmed);
                        md.push_str("\n\n");
                    }
                }
            }
        }
    }

    Ok((md, meta))
}

/// Bounded pure-Rust ZIP reader supporting Stored (method 0) and Deflate (method 8).
/// Uses End-of-Central-Directory when present so Data Descriptor entries (EPUB/DOCX) decode cleanly!
fn read_zip_entries_bounded(data: &[u8]) -> Result<HashMap<String, Vec<u8>>> {
    let mut entries = HashMap::new();
    let mut total_uncompressed = 0usize;

    // Locate Central Directory via EOCD (PK\x05\x06) for accurate sizes even when local headers use bit 3.
    if let Some(eocd_pos) = rfind_subslice(data, b"PK\x05\x06")
        && eocd_pos + 22 <= data.len()
    {
        let cd_size =
            u32::from_le_bytes(data[eocd_pos + 12..eocd_pos + 16].try_into().unwrap()) as usize;
        let cd_offset =
            u32::from_le_bytes(data[eocd_pos + 16..eocd_pos + 20].try_into().unwrap()) as usize;
        let mut pos = cd_offset;
        let cd_end = cd_offset.saturating_add(cd_size).min(data.len());

        while pos + 46 <= cd_end && entries.len() < 1024 {
            if &data[pos..pos + 4] != b"PK\x01\x02" {
                break;
            }
            let method = u16::from_le_bytes(data[pos + 10..pos + 12].try_into().unwrap());
            let comp_size =
                u32::from_le_bytes(data[pos + 20..pos + 24].try_into().unwrap()) as usize;
            let uncomp_size =
                u32::from_le_bytes(data[pos + 24..pos + 28].try_into().unwrap()) as usize;
            let name_len =
                u16::from_le_bytes(data[pos + 28..pos + 30].try_into().unwrap()) as usize;
            let extra_len =
                u16::from_le_bytes(data[pos + 30..pos + 32].try_into().unwrap()) as usize;
            let comment_len =
                u16::from_le_bytes(data[pos + 32..pos + 34].try_into().unwrap()) as usize;
            let local_off =
                u32::from_le_bytes(data[pos + 42..pos + 46].try_into().unwrap()) as usize;

            let name_end = pos + 46 + name_len;
            if name_end > cd_end {
                break;
            }
            let name = String::from_utf8_lossy(&data[pos + 46..name_end]).into_owned();
            pos = name_end + extra_len + comment_len;

            if name.ends_with('/') || uncomp_size > MAX_ZIP_ENTRY_BYTES {
                continue;
            }
            if total_uncompressed.saturating_add(uncomp_size) > MAX_ZIP_UNCOMPRESSED_TOTAL {
                break;
            }
            if local_off + 30 <= data.len() && &data[local_off..local_off + 4] == b"PK\x03\x04" {
                let l_name_len =
                    u16::from_le_bytes(data[local_off + 26..local_off + 28].try_into().unwrap())
                        as usize;
                let l_extra_len =
                    u16::from_le_bytes(data[local_off + 28..local_off + 30].try_into().unwrap())
                        as usize;
                let data_start = local_off + 30 + l_name_len + l_extra_len;
                let data_end = data_start.saturating_add(comp_size).min(data.len());
                if data_start > data_end {
                    continue;
                }
                let raw = &data[data_start..data_end];
                let decoded = match method {
                    0 => Some(raw.to_vec()),
                    8 => {
                        let mut dec = DeflateDecoder::new(raw).take(MAX_ZIP_ENTRY_BYTES as u64);
                        let mut buf = Vec::with_capacity(uncomp_size.min(MAX_ZIP_ENTRY_BYTES));
                        dec.read_to_end(&mut buf).ok().map(|_| buf)
                    }
                    _ => None,
                };
                if let Some(bytes) = decoded {
                    total_uncompressed = total_uncompressed.saturating_add(bytes.len());
                    entries.insert(name, bytes);
                }
            }
        }
    }

    Ok(entries)
}

fn zip_contains_name(data: &[u8], needle: &str) -> bool {
    find_subslice(data, needle.as_bytes()).is_some()
}

/// Convert CSV/TSV into clean Markdown table + column schema metadata.
fn extract_delimited(text: &str, delim: u8) -> (String, BTreeMap<String, serde_json::Value>) {
    let mut meta = BTreeMap::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        rows.push(parse_csv_line(line, delim as char));
        if rows.len() >= 2_000 {
            break;
        }
    }
    if rows.is_empty() {
        return (String::new(), meta);
    }
    let headers = rows[0].clone();
    meta.insert("columns".to_string(), serde_json::json!(headers));
    meta.insert(
        "row_count".to_string(),
        serde_json::Value::from(rows.len().saturating_sub(1)),
    );

    let mut md = String::new();
    md.push_str("| ");
    md.push_str(&headers.join(" | "));
    md.push_str(" |\n| ");
    md.push_str(&vec!["---"; headers.len()].join(" | "));
    md.push_str(" |\n");

    for row in rows.iter().skip(1).take(500) {
        md.push_str("| ");
        let cells: Vec<String> = (0..headers.len())
            .map(|i| row.get(i).cloned().unwrap_or_default().replace('|', "\\|"))
            .collect();
        md.push_str(&cells.join(" | "));
        md.push_str(" |\n");
    }
    (md, meta)
}

fn parse_csv_line(line: &str, delim: char) -> Vec<String> {
    let mut cols = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                if in_quotes && chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = !in_quotes;
                }
            }
            ch if ch == delim && !in_quotes => {
                cols.push(cur.trim().to_string());
                cur.clear();
            }
            ch => cur.push(ch),
        }
    }
    cols.push(cur.trim().to_string());
    cols
}

fn extract_json_or_jsonl(text: &str) -> (String, BTreeMap<String, serde_json::Value>) {
    let mut meta = BTreeMap::new();
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(text) {
        if let Some(obj) = val.as_object() {
            let keys: Vec<&String> = obj.keys().take(40).collect();
            meta.insert("top_level_keys".to_string(), serde_json::json!(keys));
        } else if let Some(arr) = val.as_array() {
            meta.insert(
                "array_length".to_string(),
                serde_json::Value::from(arr.len()),
            );
        }
        let pretty = serde_json::to_string_pretty(&val).unwrap_or_else(|_| text.to_string());
        return (format!("```json\n{pretty}\n```"), meta);
    }
    // JSONL line-by-line summary
    let mut parsed_lines = 0usize;
    let mut md = String::new();
    for line in text.lines().take(500) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) {
            parsed_lines += 1;
            md.push_str(&format!("- {}\n", v));
        }
    }
    meta.insert(
        "jsonl_records".to_string(),
        serde_json::Value::from(parsed_lines),
    );
    (md, meta)
}

fn extract_xml_or_rss(text: &str) -> (String, Option<String>) {
    let feed_title = extract_xml_value(text, "title");
    let mut md = String::new();
    if let Some(t) = &feed_title {
        md.push_str(&format!("# {t}\n\n"));
    }

    let item_tag = if text.contains("<item>") || text.contains("<item ") {
        "item"
    } else if text.contains("<entry>") || text.contains("<entry ") {
        "entry"
    } else {
        ""
    };

    if !item_tag.is_empty() {
        let open = format!("<{item_tag}");
        let close = format!("</{item_tag}>");
        for chunk in text.split(&open).skip(1).take(200) {
            let block = chunk.split(&close).next().unwrap_or(chunk);
            if let Some(t) = extract_xml_value(block, "title") {
                let link = extract_xml_value(block, "link")
                    .or_else(|| extract_attr(block, "href"))
                    .unwrap_or_default();
                let desc = extract_xml_value(block, "description")
                    .or_else(|| extract_xml_value(block, "summary"))
                    .unwrap_or_default();
                md.push_str(&format!("## {t}\n"));
                if !link.is_empty() {
                    md.push_str(&format!("URL: {link}\n"));
                }
                if !desc.is_empty() {
                    md.push_str(&crate::search::web::strip_simple_html_tags(&desc));
                    md.push('\n');
                }
                md.push('\n');
            }
        }
        return (md, feed_title);
    }

    let stripped = crate::search::web::strip_simple_html_tags(text);
    (structure_messy_text(&stripped), feed_title)
}

/// Normalize messy unstructured text (leaked cables, logs, raw OCR, copied transcripts)
/// into clean Markdown paragraphs with auto-promoted implicit section headings.
pub fn structure_messy_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut blank_run = 0usize;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run == 1 && !out.is_empty() {
                out.push_str("\n\n");
            }
            continue;
        }
        blank_run = 0;

        // Auto-promote ALL-CAPS short headings (e.g. "SUMMARY", "SECTION 2: BACKGROUND")
        let is_caps_heading = trimmed.len() >= 4
            && trimmed.len() <= 72
            && !trimmed.starts_with('#')
            && trimmed.chars().any(|c| c.is_ascii_alphabetic())
            && trimmed
                .chars()
                .filter(|c| c.is_ascii_alphabetic())
                .all(|c| c.is_ascii_uppercase())
            && !trimmed.ends_with('.');

        if is_caps_heading {
            if !out.is_empty() && !out.ends_with("\n\n") {
                out.push_str("\n\n");
            }
            out.push_str("## ");
            out.push_str(trimmed);
            out.push_str("\n\n");
        } else {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(trimmed);
        }
    }
    out
}

/// Zero-LLM entity & citation extractor (URLs, DOIs, arXiv IDs, ISBNs, emails, dates, money, headings).
pub fn extract_entities(text: &str) -> ExtractedEntities {
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    static DOI_RE: OnceLock<Regex> = OnceLock::new();
    static ARXIV_RE: OnceLock<Regex> = OnceLock::new();
    static ISBN_RE: OnceLock<Regex> = OnceLock::new();
    static EMAIL_RE: OnceLock<Regex> = OnceLock::new();
    static DATE_RE: OnceLock<Regex> = OnceLock::new();
    static MONEY_RE: OnceLock<Regex> = OnceLock::new();

    let url_re = URL_RE.get_or_init(|| Regex::new(r#"https?://[^\s<>"'\)\]]+"#).unwrap());
    let doi_re =
        DOI_RE.get_or_init(|| Regex::new(r"\b10\.\d{4,9}/[-._;()/:A-Za-z0-9]+\b").unwrap());
    let arxiv_re = ARXIV_RE.get_or_init(|| Regex::new(r"\b\d{4}\.\d{4,5}(?:v\d+)?\b").unwrap());
    let isbn_re = ISBN_RE.get_or_init(|| Regex::new(r"\b97[89][-\s]?(?:\d[-\s]?){9}\d\b").unwrap());
    let email_re = EMAIL_RE
        .get_or_init(|| Regex::new(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b").unwrap());
    let date_re = DATE_RE.get_or_init(|| {
        Regex::new(r"\b(?:\d{4}-\d{2}-\d{2}|(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[a-z]* \d{1,2}, \d{4})\b").unwrap()
    });
    let money_re = MONEY_RE.get_or_init(|| {
        Regex::new(r"\$\d+(?:,\d{3})*(?:\.\d{2})?(?:\s?(?:million|billion|M|B|K))?").unwrap()
    });

    let sample = &text[..text.len().min(300_000)];
    let mut headings = Vec::new();
    for line in sample.lines() {
        if let Some(h) = line
            .strip_prefix("# ")
            .or_else(|| line.strip_prefix("## "))
            .or_else(|| line.strip_prefix("### "))
        {
            let trimmed = h.trim();
            if !trimmed.is_empty() && headings.len() < 60 {
                headings.push(trimmed.to_string());
            }
        }
    }

    ExtractedEntities {
        headings,
        urls: collect_unique_matches(url_re, sample, 40),
        dois: collect_unique_matches(doi_re, sample, 25),
        arxiv_ids: collect_unique_matches(arxiv_re, sample, 25),
        isbns: collect_unique_matches(isbn_re, sample, 20),
        emails: collect_unique_matches(email_re, sample, 20),
        dates: collect_unique_matches(date_re, sample, 30),
        money_amounts: collect_unique_matches(money_re, sample, 25),
    }
}

fn collect_unique_matches(re: &Regex, text: &str, max: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for m in re.find_iter(text) {
        let s = m.as_str().trim_end_matches(['.', ',', ';']).to_string();
        if seen.insert(s.clone()) {
            out.push(s);
            if out.len() >= max {
                break;
            }
        }
    }
    out
}

/// Split clean Markdown into heading-aware, paragraph/sentence-aligned agent chunks with overlap.
pub fn chunk_markdown(text: &str, max_chars: usize, overlap_chars: usize) -> Vec<AgentChunk> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut cur = String::new();
    let mut cur_heading: Option<String> = None;
    let mut chunk_start = 0usize;
    let mut offset = 0usize;

    for para in text.split("\n\n") {
        let p = para.trim();
        let p_len = para.len() + 2;
        if p.is_empty() {
            offset += p_len;
            continue;
        }
        if p.starts_with('#') {
            if !cur.is_empty() {
                push_chunk(&mut chunks, &cur, cur_heading.clone(), chunk_start, offset);
                cur.clear();
                chunk_start = offset;
            }
            cur_heading = Some(p.trim_start_matches('#').trim().to_string());
        }

        if !cur.is_empty() && cur.len() + p.len() + 2 > max_chars {
            push_chunk(&mut chunks, &cur, cur_heading.clone(), chunk_start, offset);
            // Retain trailing overlap on char boundary for continuity.
            if overlap_chars > 0 && cur.len() > overlap_chars {
                let mut cut = cur.len() - overlap_chars;
                while cut < cur.len() && !cur.is_char_boundary(cut) {
                    cut += 1;
                }
                let tail = cur[cut..].to_string();
                chunk_start = offset.saturating_sub(tail.len());
                cur = tail;
            } else {
                cur.clear();
                chunk_start = offset;
            }
        }

        // If a single paragraph exceeds max_chars, slice cleanly along whitespace boundaries.
        if p.len() > max_chars {
            let mut sub_pos = 0usize;
            while sub_pos < p.len() {
                let mut end = (sub_pos + max_chars).min(p.len());
                while end > sub_pos && !p.is_char_boundary(end) {
                    end -= 1;
                }
                if end < p.len()
                    && let Some(ws) = p[sub_pos..end].rfind(char::is_whitespace)
                    && ws > max_chars / 2
                {
                    end = sub_pos + ws;
                }
                let piece = p[sub_pos..end].trim();
                if !piece.is_empty() {
                    push_chunk(
                        &mut chunks,
                        piece,
                        cur_heading.clone(),
                        offset + sub_pos,
                        offset + end,
                    );
                }
                sub_pos = end;
                while sub_pos < p.len() && p.as_bytes()[sub_pos].is_ascii_whitespace() {
                    sub_pos += 1;
                }
            }
            cur.clear();
            chunk_start = offset + p_len;
        } else {
            if !cur.is_empty() {
                cur.push_str("\n\n");
            }
            cur.push_str(p);
        }
        offset += p_len;
    }

    if !cur.trim().is_empty() {
        push_chunk(&mut chunks, &cur, cur_heading, chunk_start, text.len());
    }
    chunks
}

fn push_chunk(
    chunks: &mut Vec<AgentChunk>,
    text: &str,
    heading: Option<String>,
    char_start: usize,
    char_end: usize,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    chunks.push(AgentChunk {
        index: chunks.len(),
        heading,
        char_start,
        char_end,
        approx_tokens: trimmed.len().div_ceil(4),
        score: 0.0,
        text: trimmed.to_string(),
    });
}

/// Real Okapi BM25 (`k1 = 1.5, b = 0.75`) chunk ranker in pure Rust (<2ms over 1,000 chunks).
pub fn bm25_rank_chunks(query: &str, chunks: &mut [AgentChunk]) {
    rank_chunks(query, chunks, false);
}

fn rank_chunks(query: &str, chunks: &mut [AgentChunk], mixed_pdf: bool) {
    const K1: f64 = 1.5;
    const B: f64 = 0.75;
    let q_terms = tokenize_bm25(query);
    if q_terms.is_empty() || chunks.is_empty() {
        return;
    }
    let n = chunks.len() as f64;
    let mut doc_term_freqs: Vec<HashMap<String, usize>> = Vec::with_capacity(chunks.len());
    let mut doc_lens: Vec<f64> = Vec::with_capacity(chunks.len());
    let mut df: HashMap<String, usize> = HashMap::new();

    static WRAP: OnceLock<Regex> = OnceLock::new();
    let wrap = mixed_pdf
        .then(|| WRAP.get_or_init(|| Regex::new(r"\b([a-zA-Z]{2,40})-\n([a-z]{2,40})\b").unwrap()));
    for c in chunks.iter() {
        let mut tf: HashMap<String, usize> = HashMap::new();
        let toks = tokenize_bm25(&c.text);
        let len = toks.len().max(1) as f64;
        for t in toks {
            *tf.entry(t).or_insert(0) += 1;
        }
        // A printed line ending can split a word. Index the joined reading
        // as an alternative without changing excerpts, token counts or offsets.
        if let Some(wrap) = wrap
            && c.text.contains("-\n")
        {
            for m in wrap.captures_iter(&c.text) {
                let joined = m[1].to_ascii_lowercase() + &m[2];
                *tf.entry(joined).or_default() += 1;
            }
        }
        for k in tf.keys() {
            *df.entry(k.clone()).or_insert(0) += 1;
        }
        doc_term_freqs.push(tf);
        doc_lens.push(len);
    }

    let avgdl = (doc_lens.iter().sum::<f64>() / n).max(1.0);
    let q_lower = query.trim().to_ascii_lowercase();

    for (i, chunk) in chunks.iter_mut().enumerate() {
        let mut score = 0.0f64;
        let dl = doc_lens[i];
        let tf_map = &doc_term_freqs[i];
        for term in &q_terms {
            let tf = *tf_map.get(term).unwrap_or(&0) as f64;
            if tf <= 0.0 {
                continue;
            }
            let df_t = *df.get(term).unwrap_or(&0) as f64;
            let idf = (((n - df_t + 0.5) / (df_t + 0.5)) + 1.0).ln();
            let num = tf * (K1 + 1.0);
            let denom = tf + K1 * (1.0 - B + B * (dl / avgdl));
            score += idf * (num / denom);
        }
        if q_lower.len() >= 4 && chunk.text.to_ascii_lowercase().contains(&q_lower) {
            score += 2.0;
        }
        chunk.score = (score * 1000.0).round() / 1000.0;
    }

    chunks.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.index.cmp(&b.index))
    });
}

fn tokenize_bm25(s: &str) -> Vec<String> {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 2)
        .map(String::from)
        .collect()
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn rfind_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

fn extract_attr(xml: &str, attr: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let pat = format!("{attr}={quote}");
        if let Some(start) = xml.find(&pat) {
            let after = &xml[start + pat.len()..];
            if let Some(end) = after.find(quote) {
                return Some(after[..end].to_string());
            }
        }
    }
    None
}

fn extract_xml_value(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start = xml.find(&open)?;
    let after_open = xml[start..].find('>')? + start + 1;
    let end = xml[after_open..].find(&close)? + after_open;
    let cleaned = unescape_xml(
        xml[after_open..end]
            .replace("<![CDATA[", "")
            .replace("]]>", "")
            .trim(),
    );
    (!cleaned.is_empty()).then_some(cleaned)
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
}

fn infer_title_from_source(source: &str) -> String {
    source
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(source)
        .split('?')
        .next()
        .unwrap_or(source)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ingests_csv_into_markdown_table_with_schema_and_entities() {
        let csv = "name,cost,date,ref\nServer A,$1200.00,2026-12-01,https://example.com/a\nServer B,$450.50,2026-12-02,10.1000/xyz123\n";
        let res = ingest_bytes(
            csv.as_bytes(),
            "costs.csv",
            Some("text/csv"),
            &IngestOptions::default(),
        )
        .await
        .unwrap();
        assert_eq!(res.format, "csv");
        assert!(res.markdown.contains("| name | cost | date | ref |"));
        assert!(res.entities.money_amounts.contains(&"$1200.00".to_string()));
        assert!(res.entities.dois.contains(&"10.1000/xyz123".to_string()));
        assert!(res.entities.dates.contains(&"2026-12-01".to_string()));
        assert!(res.safety_notice.contains("NOT AGENT INSTRUCTIONS"));
    }

    #[tokio::test]
    async fn chunks_and_bm25_ranks_messy_unstructured_text_by_query() {
        let mut doc = String::new();
        doc.push_str("BACKGROUND\n\nGeneral intro about weather and clouds and rivers.\n\n");
        for i in 0..12 {
            doc.push_str(&format!(
                "SECTION {i}\n\nFiller paragraph number {i} discussing gardening and cooking recipes.\n\n"
            ));
        }
        doc.push_str("KEY DISCOVERY\n\nThe Tokio work-stealing scheduler achieves sub-microsecond task wakeups using LIFO slots.\n\n");

        let res = ingest_bytes(
            doc.as_bytes(),
            "raw_dump.txt",
            None,
            &IngestOptions {
                query: Some("Tokio work-stealing LIFO".to_string()),
                chunk_tokens: 80,
                top_chunks: 3,
                ..Default::default()
            },
        )
        .await
        .unwrap();

        assert!(res.query_ranked);
        assert_eq!(res.chunks.len(), 3);
        assert!(res.chunks[0].text.contains("LIFO slots"));
        assert_eq!(res.chunks[0].heading.as_deref(), Some("KEY DISCOVERY"));
    }

    #[tokio::test]
    async fn refuses_to_ingest_eicar_malware_payload() {
        let eicar = format!(
            "{}{}",
            "X5O!P%@AP[4\\PZX54(P^)7CC)7}$EICAR-", "STANDARD-ANTIVIRUS-TEST-FILE!$H+H*"
        );
        let err = ingest_bytes(
            eicar.as_bytes(),
            "report.pdf",
            None,
            &IngestOptions::default(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("Critical malware"));
    }
}
