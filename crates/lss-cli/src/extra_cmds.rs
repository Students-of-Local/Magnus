use lss_core::config::Config;
use lss_core::error::{LssError, Result};
use lss_core::http::{build_client_with_privacy, fetch_bounded_with_transport, resolve_transport};
use lss_core::ingest::IngestOptions;
use lss_core::ocr::{self, OcrMode, OcrOptions};
use lss_core::proxy::ProxyPool;
use lss_core::security::wrap_untrusted_content;
use lss_core::vector;
use std::path::Path;

#[allow(clippy::too_many_arguments)]
pub async fn run_ocr_cmd(
    target: &str,
    mode_str: &str,
    max_pages: usize,
    json_schema: Option<String>,
    use_proxy: bool,
    global_private: bool,
    global_tor: bool,
    emit_json: bool,
    cfg: &Config,
    proxies: &ProxyPool,
) -> Result<()> {
    let mode = match mode_str.trim().to_ascii_lowercase().as_str() {
        "grounding" | "layout" | "bbox" => OcrMode::Grounding,
        "table" | "tables" => OcrMode::Table,
        "formula" | "math" => OcrMode::Formula,
        _ => OcrMode::Transcribe,
    };

    let (bytes, source_name) = if target.starts_with("http://") || target.starts_with("https://") {
        let transport = resolve_transport(
            global_private,
            global_tor,
            use_proxy,
            None,
            cfg,
            Some(proxies),
        )
        .await?;
        let client = build_client_with_privacy(
            &cfg.network,
            transport.proxy_url.as_deref(),
            transport.private_mode,
        )?;
        let mut net = cfg.network.clone();
        net.max_body_bytes = net.max_body_bytes.max(32 * 1024 * 1024);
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
                provider: "ocr".to_string(),
                message: format!("HTTP {} fetching {}", fetched.status, fetched.final_url),
            });
        }
        (fetched.bytes, fetched.final_url)
    } else {
        let p = Path::new(target);
        let data = tokio::fs::read(p).await.map_err(|e| LssError::Io {
            path: p.display().to_string(),
            message: e.to_string(),
        })?;
        (data, p.display().to_string())
    };

    let opts = OcrOptions {
        mode,
        max_pages,
        json_schema,
        ..Default::default()
    };

    let res = if bytes.starts_with(b"%PDF-") || source_name.to_ascii_lowercase().ends_with(".pdf") {
        ocr::ocr_pdf_bytes(&bytes, &cfg.ocr, &opts).await?
    } else {
        let mime = if bytes.starts_with(b"\xff\xd8\xff") {
            "image/jpeg"
        } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            "image/webp"
        } else {
            "image/png"
        };
        ocr::ocr_image_bytes(&bytes, mime, &cfg.ocr, &opts).await?
    };

    if emit_json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap());
    } else {
        println!(
            "OCR complete via {} ({} page(s), {} region(s), {}ms)\n\n{}",
            res.engine,
            res.pages_processed,
            res.regions.len(),
            res.elapsed_ms,
            wrap_untrusted_content(&source_name, &res.markdown)
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn run_index_cmd(
    target: &str,
    collection: Option<String>,
    chunk_tokens: usize,
    use_proxy: bool,
    global_private: bool,
    global_tor: bool,
    emit_json: bool,
    cfg: &Config,
    proxies: &ProxyPool,
) -> Result<()> {
    let opts = IngestOptions {
        chunk_tokens,
        private_mode: global_private,
        use_tor: global_tor,
        use_proxy,
        ..Default::default()
    };
    let res =
        vector::index_target_into_qdrant(target, collection.as_deref(), cfg, Some(proxies), &opts)
            .await?;
    if emit_json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap());
    } else {
        println!(
            "Indexed '{}' ({}) into Qdrant collection '{}': {} point(s) (hybrid_dense={}) in {}ms",
            res.title,
            res.format,
            res.collection,
            res.points_upserted,
            res.hybrid_dense,
            res.elapsed_ms
        );
    }
    Ok(())
}

pub async fn run_recall_cmd(
    query: &str,
    collection: Option<String>,
    source_filter: Option<String>,
    limit: usize,
    emit_json: bool,
    cfg: &Config,
) -> Result<()> {
    let res = vector::recall_from_qdrant(
        query,
        collection.as_deref(),
        source_filter.as_deref(),
        limit,
        cfg,
    )
    .await?;
    if emit_json {
        println!("{}", serde_json::to_string_pretty(&res).unwrap());
    } else {
        let mut body = String::new();
        for (i, h) in res.hits.iter().enumerate() {
            body.push_str(&format!(
                "{}. [{}] ({} | score {:.3})\n   {}\n\n",
                i + 1,
                h.title,
                h.source,
                h.score,
                h.text
            ));
        }
        println!(
            "Recalled {} hit(s) from Qdrant '{}' (hybrid_dense={}) in {}ms\n\n{}",
            res.total_hits,
            res.collection,
            res.hybrid_dense,
            res.elapsed_ms,
            wrap_untrusted_content("qdrant_recall", &body)
        );
    }
    Ok(())
}
