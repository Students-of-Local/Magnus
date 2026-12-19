use lss_core::config::Config;
use lss_core::liquid;
use lss_core::proxy::ProxyPool;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckItem {
    pub name: String,
    pub ok: bool,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub version: String,
    pub config_path: Option<String>,
    pub checks: Vec<CheckItem>,
}

pub async fn run_doctor(cfg: &Config) -> DoctorReport {
    let mut checks = Vec::new();

    // 1. yt-dlp
    let (yt_ok, yt_detail) = probe_binary(&cfg.media.ytdlp_bin, &["--version"]).await;
    checks.push(CheckItem {
        name: "yt-dlp".to_string(),
        ok: yt_ok,
        detail: yt_detail,
        hint: (!yt_ok).then(|| "Install yt-dlp (`pipx install yt-dlp` or `brew install yt-dlp`) for video/audio search & download".to_string()),
    });

    // 2. ffmpeg
    let (ff_ok, ff_detail) = probe_binary(&cfg.media.ffmpeg_bin, &["-version"]).await;
    checks.push(CheckItem {
        name: "ffmpeg".to_string(),
        ok: ff_ok,
        detail: ff_detail,
        hint: (!ff_ok).then(|| {
            "Install ffmpeg for Liquid d1-Omni-2B video frame & audio clip inspection".to_string()
        }),
    });

    // 3. PDF & OCR ingestion tools (pdftotext, tesseract)
    let (pdf_ok, pdf_detail) = probe_binary("pdftotext", &["-v"]).await;
    checks.push(CheckItem {
        name: "pdftotext".to_string(),
        ok: pdf_ok,
        detail: if pdf_ok {
            pdf_detail
        } else {
            "not found (pure-Rust FlateDecode PDF fallback active)".to_string()
        },
        hint: (!pdf_ok).then(|| {
            "Optional: install poppler-utils for full CID/layout PDF extraction".to_string()
        }),
    });

    let (ocr_ok, ocr_detail) = probe_binary("tesseract", &["--version"]).await;
    checks.push(CheckItem {
        name: "tesseract_ocr".to_string(),
        ok: ocr_ok,
        detail: ocr_detail,
        hint: (!ocr_ok).then(|| {
            "Optional: install tesseract + pdftoppm for local CPU image/scanned-PDF OCR".to_string()
        }),
    });

    let vlm_ocr_ok = lss_core::ocr::check_vlm_health(&cfg.ocr).await;
    checks.push(CheckItem {
        name: "vlm_ocr".to_string(),
        ok: vlm_ocr_ok,
        detail: if let Some(u) = cfg.ocr.base_url.as_deref() {
            if vlm_ocr_ok {
                format!("reachable at {u} ({})", cfg.ocr.model)
            } else {
                format!("configured at {u} ({}) but not reachable", cfg.ocr.model)
            }
        } else {
            "not configured (using tesseract CPU fallback)".to_string()
        },
        hint: (!vlm_ocr_ok).then(|| {
            "Optional SOTA OCR: serve lightonai/LightOnOCR-3-4B (vLLM) or ggml-org/GLM-OCR-GGUF (llama-server) and set LSS_OCR_URL + LSS_OCR_MODEL".to_string()
        }),
    });

    let qdrant_ok = lss_core::vector::check_qdrant_health(&cfg.qdrant).await;
    checks.push(CheckItem {
        name: "qdrant".to_string(),
        ok: qdrant_ok,
        detail: if let Some(u) = cfg.qdrant.url.as_deref() {
            if qdrant_ok {
                format!("reachable at {u} (collection: {})", cfg.qdrant.collection)
            } else {
                format!("configured at {u} but not reachable")
            }
        } else {
            "not configured (in-memory Okapi BM25 active; Qdrant optional for persistent hybrid memory)".to_string()
        },
        hint: (!qdrant_ok).then(|| {
            "Optional: run Qdrant (`docker run -p 6333:6333 qdrant/qdrant`) and set LSS_QDRANT_URL=http://127.0.0.1:6333".to_string()
        }),
    });

    // 4. Liquid AI d1-Omni-2B (/v1/systemone)
    let liquid_ok = liquid::check_health(&cfg.liquid).await;
    checks.push(CheckItem {
        name: "liquid_d1".to_string(),
        ok: liquid_ok,
        detail: if liquid_ok {
            format!(
                "reachable at {} ({})",
                cfg.liquid.base_url, cfg.liquid.model
            )
        } else {
            format!("not reachable at {}", cfg.liquid.base_url)
        },
        hint: (!liquid_ok).then(|| {
            format!(
                "Start local Liquid decision model: llama-server -hf {} -b 8192 -ub 8192",
                cfg.liquid.model
            )
        }),
    });

    // 4. SearXNG
    checks.push(CheckItem {
        name: "searxng".to_string(),
        ok: !cfg.search.searxng_urls.is_empty(),
        detail: if cfg.search.searxng_urls.is_empty() {
            "not configured (using zero-key DuckDuckGo + Wikipedia + HN + Reddit + GitHub + Archives)".to_string()
        } else {
            format!("{} instance(s) configured", cfg.search.searxng_urls.len())
        },
        hint: cfg.search.searxng_urls.is_empty().then(|| {
            "Optional: set LSS_SEARXNG_URLS=http://127.0.0.1:8888 to include self-hosted SearXNG".to_string()
        }),
    });

    // 5. 5-tier Browserless / Local Studio Use / Headless Chromium escalation
    let detected_browser = lss_core::crawl::browser::detect_available_browser(&cfg.browser);
    checks.push(CheckItem {
        name: "browser_escalation".to_string(),
        ok: detected_browser.is_some(),
        detail: if let Some(b) = &detected_browser {
            format!("{} ready ({})", b.kind, b.target)
        } else {
            "not detected (pure Rust HTTP + Wayback recovery active)".to_string()
        },
        hint: detected_browser.is_none().then(|| {
            "Optional: set LSS_BROWSERLESS_URL, LSS_CHROME_BIN, or install lsc or Chromium for pages that require JavaScript".to_string()
        }),
    });

    // 6. Proxy Pool
    let pool = ProxyPool::new(cfg.proxy.clone(), cfg.network.clone());
    let _ = pool.load_cache().await;
    let proxies = pool.list().await;
    checks.push(CheckItem {
        name: "proxies".to_string(),
        ok: !proxies.is_empty(),
        detail: format!(
            "{} proxy(ies) loaded (free harvesting: {})",
            proxies.len(),
            if cfg.proxy.enable_free_proxies { "enabled" } else { "opt-in" }
        ),
        hint: proxies.is_empty().then(|| {
            "Optional: run `lss proxy refresh` to harvest & verify free proxies or set LSS_PROXIES".to_string()
        }),
    });

    // 7. Social / Forum connectors (TOS-safe, zero cookie scraping)
    checks.push(CheckItem {
        name: "x_lookup".to_string(),
        ok: true,
        detail: if cfg.x.api_bearer_token.is_some() {
            format!(
                "official X API v2 BYOK + {} public embed API(s) + {} RSS mirror(s) + Wayback",
                cfg.x.embed_api_bases.len(),
                cfg.x.nitter_instances.len()
            )
        } else {
            format!(
                "zero-login public mode ({} embed API(s), syndication, oEmbed, {} RSS mirror(s), Wayback)",
                cfg.x.embed_api_bases.len(),
                cfg.x.nitter_instances.len()
            )
        },
        hint: cfg.x.api_bearer_token.is_none().then(|| {
            "Optional: set X_BEARER_TOKEN for official X API v2 search & post lookup".to_string()
        }),
    });

    checks.push(CheckItem {
        name: "reddit_lookup".to_string(),
        ok: true,
        detail: if cfg.reddit.access_token.is_some() {
            "official Reddit OAuth BYOK + old.reddit.com RSS + Arctic Shift".to_string()
        } else {
            "zero-ban public mode (old.reddit.com Atom/RSS + Arctic Shift + host-filtered web)"
                .to_string()
        },
        hint: cfg.reddit.access_token.is_none().then(|| {
            "Optional: set REDDIT_ACCESS_TOKEN for official oauth.reddit.com access".to_string()
        }),
    });

    checks.push(CheckItem {
        name: "bluesky_lookup".to_string(),
        ok: true,
        detail: "ready (open zero-auth AppView API at api.bsky.app / public.api.bsky.app)"
            .to_string(),
        hint: None,
    });

    // 8. Tor SOCKS5 privacy proxy
    let tor = lss_core::download::probe_tor_status(&cfg.proxy.tor_socks_url, false).await;
    checks.push(CheckItem {
        name: "tor_socks5".to_string(),
        ok: tor.reachable,
        detail: if tor.reachable {
            format!("listening at {} (DNS-safe socks5h routing ready)", tor.socks_url)
        } else {
            format!("not listening at {} (or 127.0.0.1:9150)", tor.socks_url)
        },
        hint: (!tor.reachable).then(|| {
            "Optional for Tor downloads without Debrid: install/start Tor (`sudo systemctl start tor` or `brew services start tor`)".to_string()
        }),
    });

    // 9. Debrid Providers
    let debrid_list = cfg.debrid.configured_providers();
    checks.push(CheckItem {
        name: "debrid".to_string(),
        ok: !debrid_list.is_empty(),
        detail: if debrid_list.is_empty() {
            "no BYOK debrid providers configured".to_string()
        } else {
            format!("configured: {}", debrid_list.join(", "))
        },
        hint: debrid_list.is_empty().then(|| {
            "Optional: set LSS_REAL_DEBRID_KEY, LSS_TORBOX_KEY, LSS_ALLDEBRID_KEY, or LSS_PREMIUMIZE_KEY".to_string()
        }),
    });

    DoctorReport {
        version: env!("CARGO_PKG_VERSION").to_string(),
        config_path: Config::default_config_path().map(|p| p.display().to_string()),
        checks,
    }
}

async fn probe_binary(bin: &str, args: &[&str]) -> (bool, String) {
    match Command::new(bin).args(args).output().await {
        Ok(out) if out.status.success() => {
            let stdout_str = String::from_utf8_lossy(&out.stdout);
            let stderr_str = String::from_utf8_lossy(&out.stderr);
            let raw = if stdout_str.trim().is_empty() {
                stderr_str.as_ref()
            } else {
                stdout_str.as_ref()
            };
            let first = raw.lines().next().unwrap_or("installed").trim().to_string();
            (true, first)
        }
        Ok(out) => (false, format!("exited with status {}", out.status)),
        Err(_) => (false, format!("'{bin}' not found on PATH")),
    }
}
