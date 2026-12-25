pub mod browser;
pub mod markdown;

use futures::stream::{self, StreamExt};
use reqwest::header::{HeaderMap, HeaderValue};
use std::collections::HashSet;
use std::time::Instant;
use url::Url;

use crate::config::Config;
use crate::error::{LssError, Result};
use crate::http::{
    build_client, build_client_with_privacy, fetch_bounded, fetch_bounded_with_transport,
    resolve_transport,
};
use crate::proxy::ProxyPool;
use crate::security::{
    UNTRUSTED_DATA_NOTICE, detect_prompt_injection_signals, sanitize_external_text,
    validate_remote_url, validate_remote_url_with_transport,
};
use crate::types::{CrawlResponse, MapResponse, ScrapeResult};

#[derive(Debug, Clone)]
pub struct ScrapeOptions {
    pub use_browser: bool,
    pub fallback_archive: bool,
    pub use_proxy: bool,
    pub private_mode: bool,
    pub use_tor: bool,
    pub max_markdown_chars: usize,
    pub include_raw_html: bool,
}

impl Default for ScrapeOptions {
    fn default() -> Self {
        Self {
            use_browser: false,
            fallback_archive: true,
            use_proxy: false,
            private_mode: false,
            use_tor: false,
            max_markdown_chars: 32_000,
            include_raw_html: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CrawlOptions {
    pub max_depth: usize,
    pub max_pages: usize,
    pub concurrency: usize,
    pub same_host_only: bool,
    pub include_prefix: Option<String>,
    pub exclude_prefix: Option<String>,
    pub scrape: ScrapeOptions,
}

impl Default for CrawlOptions {
    fn default() -> Self {
        Self {
            max_depth: 2,
            max_pages: 20,
            concurrency: 6,
            same_host_only: true,
            include_prefix: None,
            exclude_prefix: None,
            scrape: ScrapeOptions::default(),
        }
    }
}

/// Realistic Chrome navigation headers so strict sites (such as Amazon or e-commerce pages)
/// serve normal HTML over lightweight Rust HTTP without launching a browser.
fn browser_profile_headers() -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        "accept-language",
        HeaderValue::from_static("en-US,en;q=0.9"),
    );
    h.insert(
        "sec-ch-ua",
        HeaderValue::from_static("\"Chromium\";v=\"134\", \"Not:A-Brand\";v=\"24\""),
    );
    h.insert("sec-ch-ua-mobile", HeaderValue::from_static("?0"));
    h.insert("sec-ch-ua-platform", HeaderValue::from_static("\"Linux\""));
    h.insert("sec-fetch-dest", HeaderValue::from_static("document"));
    h.insert("sec-fetch-mode", HeaderValue::from_static("navigate"));
    h.insert("sec-fetch-site", HeaderValue::from_static("none"));
    h.insert("sec-fetch-user", HeaderValue::from_static("?1"));
    h.insert("upgrade-insecure-requests", HeaderValue::from_static("1"));
    h
}

/// Fetch one page with optional rendering and archive recovery.
/// Tier 1: Direct ultralightweight Rust HTTP with realistic headers + optional rotating proxy.
/// Tier 2: Optional Browserless CDP / Local Studio Use escalation for JS-only SPAs.
/// Tier 3: Optional Wayback Machine latest-snapshot recovery for previously unreachable or blocked pages.
pub async fn scrape_url(
    url: &str,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
    opts: &ScrapeOptions,
) -> Result<ScrapeResult> {
    let started = Instant::now();
    let transport = resolve_transport(
        opts.private_mode,
        opts.use_tor,
        opts.use_proxy,
        None,
        cfg,
        proxy_pool,
    )
    .await?;
    let validated =
        validate_remote_url_with_transport(url, cfg.network.allow_private_urls, transport.via_tor)
            .await?;

    let chosen_proxy = transport.proxy_url.clone();
    let client = build_client_with_privacy(
        &cfg.network,
        chosen_proxy.as_deref(),
        transport.private_mode,
    )?;

    // Optional direct browser mode when requested.
    if opts.use_browser
        && let Some((html, tier)) = browser::fetch_via_browser_escalation_with_transport(
            validated.as_str(),
            &cfg.browser,
            &cfg.network,
            chosen_proxy.as_deref(),
            transport.private_mode,
        )
        .await?
    {
        return build_scrape_result(
            validated.as_str(),
            validated.as_str(),
            200,
            "text/html",
            &html,
            &tier,
            true,
            false,
            opts.max_markdown_chars,
            opts.include_raw_html,
            started,
        );
    }

    let fetch_res = fetch_bounded_with_transport(
        &client,
        validated.as_str(),
        &cfg.network,
        Some(browser_profile_headers()),
        transport.via_tor,
        transport.private_mode,
    )
    .await;

    let fetched = match fetch_res {
        Ok(body) => {
            if let Some(p) = chosen_proxy.as_deref()
                && let Some(pool) = proxy_pool
            {
                pool.report(
                    p,
                    body.status < 500,
                    Some(started.elapsed().as_millis() as u64),
                )
                .await;
            }
            body
        }
        Err(err) => {
            if let Some(p) = chosen_proxy.as_deref()
                && let Some(pool) = proxy_pool
            {
                pool.report(p, false, None).await;
            }
            // Try Wayback Machine snapshot recovery if enabled and direct fetch failed.
            if opts.fallback_archive
                && let Ok(Some(archived)) = try_wayback_recovery(
                    validated.as_str(),
                    &client,
                    &transport,
                    cfg,
                    opts.max_markdown_chars,
                    opts.include_raw_html,
                    started,
                )
                .await
            {
                return Ok(archived);
            }
            return Err(err);
        }
    };

    // Automatically structure remote PDFs, EPUBs, DOCX/PPTX/ODT, CSV/TSV, and RSS feeds via `ingest`.
    if fetched.status < 400
        && crate::ingest::is_rich_unstructured_format(
            &fetched.bytes,
            &fetched.final_url,
            Some(&fetched.content_type),
        )
    {
        let ingested = crate::ingest::ingest_bytes_with_ocr(
            &fetched.bytes,
            &fetched.final_url,
            Some(&fetched.content_type),
            &crate::ingest::IngestOptions {
                max_markdown_chars: opts.max_markdown_chars,
                ..Default::default()
            },
            &cfg.ocr,
        )
        .await?;
        let warnings: Vec<String> = ingested
            .scan
            .findings
            .iter()
            .map(|f| format!("{}: {}", f.rule, f.detail))
            .collect();
        return Ok(ScrapeResult {
            safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
            url: validated.to_string(),
            final_url: fetched.final_url,
            status: fetched.status,
            content_type: fetched.content_type,
            title: ingested.title,
            description: ingested.author,
            markdown: ingested.markdown,
            links: ingested.entities.urls,
            media: Vec::new(),
            json_ld: Vec::new(),
            product: None,
            fetch_tier: format!("rust_ingest_{}", ingested.format),
            used_browser_fallback: false,
            used_archive_fallback: false,
            js_heavy_detected: false,
            injection_warnings: warnings,
            elapsed_ms: started.elapsed().as_millis() as u64,
            untrusted_source: true,
            raw_html: None,
        });
    }

    let text = String::from_utf8_lossy(&fetched.bytes).into_owned();
    let is_markdown_or_plain = fetched.content_type.contains("text/markdown")
        || fetched.content_type.contains("text/plain")
        || fetched.content_type.contains("application/json");

    if is_markdown_or_plain && fetched.status < 400 {
        let warnings = detect_prompt_injection_signals(&text);
        return Ok(ScrapeResult {
            safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
            url: validated.to_string(),
            final_url: fetched.final_url,
            status: fetched.status,
            content_type: fetched.content_type,
            title: validated.to_string(),
            description: None,
            markdown: sanitize_external_text(&text, opts.max_markdown_chars),
            links: Vec::new(),
            media: Vec::new(),
            json_ld: Vec::new(),
            product: None,
            fetch_tier: "rust_http_direct".to_string(),
            used_browser_fallback: false,
            used_archive_fallback: false,
            js_heavy_detected: false,
            injection_warnings: warnings,
            elapsed_ms: started.elapsed().as_millis() as u64,
            untrusted_source: true,
            raw_html: opts.include_raw_html.then_some(text),
        });
    }

    let extracted = markdown::extract_html(&text, &fetched.final_url, opts.max_markdown_chars);

    // If a CAPTCHA / anti-bot gate was encountered, NEVER bypass it.
    // Either recover an archived public snapshot (if enabled) or fail closed with ChallengeBlocked.
    if let Some(challenge_kind) = extracted.challenge_detected.as_deref() {
        if opts.fallback_archive
            && let Ok(Some(archived)) = try_wayback_recovery(
                validated.as_str(),
                &client,
                &transport,
                cfg,
                opts.max_markdown_chars,
                opts.include_raw_html,
                started,
            )
            .await
        {
            return Ok(archived);
        }
        return Err(LssError::ChallengeBlocked {
            url: fetched.final_url,
            reason: format!("detected {challenge_kind} (HTTP {})", fetched.status),
        });
    }

    // If HTTP 403/429/503 or JS-only empty shell, escalate cleanly.
    if (fetched.status == 403 || fetched.status == 503 || extracted.js_heavy_detected)
        && let Ok(Some((html, tier))) = browser::fetch_via_browser_escalation_with_transport(
            &fetched.final_url,
            &cfg.browser,
            &cfg.network,
            chosen_proxy.as_deref(),
            transport.private_mode,
        )
        .await
    {
        return build_scrape_result(
            validated.as_str(),
            &fetched.final_url,
            200,
            "text/html",
            &html,
            &tier,
            true,
            false,
            opts.max_markdown_chars,
            opts.include_raw_html,
            started,
        );
    }

    if (fetched.status == 403
        || fetched.status == 404
        || fetched.status == 410
        || fetched.status == 503)
        && opts.fallback_archive
        && let Ok(Some(archived)) = try_wayback_recovery(
            validated.as_str(),
            &client,
            &transport,
            cfg,
            opts.max_markdown_chars,
            opts.include_raw_html,
            started,
        )
        .await
    {
        return Ok(archived);
    }

    Ok(ScrapeResult {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        url: validated.to_string(),
        final_url: fetched.final_url,
        status: fetched.status,
        content_type: fetched.content_type,
        title: extracted.title,
        description: extracted.description,
        markdown: extracted.markdown,
        links: extracted.links,
        media: extracted.media,
        json_ld: extracted.json_ld,
        product: extracted.product,
        fetch_tier: if transport.via_tor {
            "rust_http_tor_socks5h".to_string()
        } else if chosen_proxy.is_some() {
            "rust_http_proxy".to_string()
        } else {
            "rust_http_direct".to_string()
        },
        used_browser_fallback: false,
        used_archive_fallback: false,
        js_heavy_detected: extracted.js_heavy_detected,
        injection_warnings: extracted.injection_warnings,
        elapsed_ms: started.elapsed().as_millis() as u64,
        untrusted_source: true,
        raw_html: opts.include_raw_html.then_some(text),
    })
}

#[allow(clippy::too_many_arguments)]
fn build_scrape_result(
    url: &str,
    final_url: &str,
    status: u16,
    content_type: &str,
    html: &str,
    tier: &str,
    used_browser: bool,
    used_archive: bool,
    max_chars: usize,
    include_raw_html: bool,
    started: Instant,
) -> Result<ScrapeResult> {
    let extracted = markdown::extract_html(html, final_url, max_chars);
    if let Some(kind) = extracted.challenge_detected {
        return Err(LssError::ChallengeBlocked {
            url: final_url.into(),
            reason: format!("detected {kind}"),
        });
    }
    Ok(ScrapeResult {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        url: url.to_string(),
        final_url: final_url.to_string(),
        status,
        content_type: content_type.to_string(),
        title: extracted.title,
        description: extracted.description,
        markdown: extracted.markdown,
        links: extracted.links,
        media: extracted.media,
        json_ld: extracted.json_ld,
        product: extracted.product,
        fetch_tier: tier.to_string(),
        used_browser_fallback: used_browser,
        used_archive_fallback: used_archive,
        js_heavy_detected: extracted.js_heavy_detected,
        injection_warnings: extracted.injection_warnings,
        elapsed_ms: started.elapsed().as_millis() as u64,
        untrusted_source: true,
        raw_html: include_raw_html.then(|| html.to_string()),
    })
}

/// Recover previously unreachable, deleted, or blocked pages via Internet Archive Wayback Machine CDX.
/// Routes through the active privacy transport (`client`) and never queries Wayback for `.onion` or private hosts.
async fn try_wayback_recovery(
    target_url: &str,
    client: &reqwest::Client,
    transport: &crate::http::ResolvedTransport,
    cfg: &Config,
    max_chars: usize,
    include_raw_html: bool,
    started: Instant,
) -> Result<Option<ScrapeResult>> {
    // Do not query Wayback for private/local test hosts or .onion hidden services.
    if target_url.to_ascii_lowercase().contains(".onion")
        || validate_remote_url(target_url, false).await.is_err()
    {
        return Ok(None);
    }
    let cdx = format!(
        "https://web.archive.org/cdx/search/cdx?url={}&output=json&limit=1&filter=statuscode:200&fastLatest=true",
        urlencoding_component(target_url)
    );
    let resp = match client.get(&cdx).send().await {
        Ok(r) if r.status().is_success() => r,
        _ => return Ok(None),
    };
    let rows: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    let Some(arr) = rows.as_array() else {
        return Ok(None);
    };
    if arr.len() < 2 {
        return Ok(None);
    }
    let timestamp = arr[1].get(1).and_then(|v| v.as_str()).unwrap_or("");
    let original = arr[1].get(2).and_then(|v| v.as_str()).unwrap_or(target_url);
    if timestamp.is_empty() {
        return Ok(None);
    }

    let snapshot_url = format!("https://web.archive.org/web/{timestamp}id_/{original}");
    let fetched = fetch_bounded_with_transport(
        client,
        &snapshot_url,
        &cfg.network,
        None,
        transport.via_tor,
        transport.private_mode,
    )
    .await?;
    if fetched.status >= 400 {
        return Ok(None);
    }
    let html = String::from_utf8_lossy(&fetched.bytes).into_owned();
    Ok(Some(build_scrape_result(
        target_url,
        &snapshot_url,
        fetched.status,
        &fetched.content_type,
        &html,
        "wayback_archive_recovery",
        false,
        true,
        max_chars,
        include_raw_html,
        started,
    )?))
}

/// Return one result per input URL in request order, including failures.
pub async fn scrape_batch(
    urls: &[String],
    concurrency: usize,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
    opts: &ScrapeOptions,
) -> Vec<std::result::Result<ScrapeResult, String>> {
    let limit = concurrency.clamp(1, 24);
    // Refill slots on completion, even when the first URL is slow. Search
    // highlights and answer snippets join these results to hits by index.
    let mut pages = stream::iter(0..urls.len())
        .map(|index| async move {
            let u = &urls[index];
            let result = scrape_url(u, cfg, proxy_pool, opts)
                .await
                .map_err(|e| format!("{u}: {e}"));
            (index, result)
        })
        .buffer_unordered(limit)
        .collect::<Vec<_>>()
        .await;
    pages.sort_unstable_by_key(|(index, _)| *index);
    pages.into_iter().map(|(_, result)| result).collect()
}

/// Crawl a site breadth first within the requested limits.
pub async fn crawl_site(
    start_url: &str,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
    opts: &CrawlOptions,
) -> Result<CrawlResponse> {
    let started = Instant::now();
    let root = validate_remote_url(start_url, cfg.network.allow_private_urls).await?;
    let root_host = root.host_str().unwrap_or_default().to_ascii_lowercase();
    let max_pages = opts.max_pages.clamp(1, 200);
    let concurrency = opts.concurrency.clamp(1, 16);

    // Reserve distinct targets before fetching, including those that fail.
    let mut visited = HashSet::from([normalize_crawl_url(&root)]);
    let mut level = vec![root.to_string()];
    let mut pages = Vec::new();
    let mut errors = Vec::new();

    // Refill slots across all siblings, then admit children in discovery
    // order so response times never decide which links fit the page budget.
    for depth in 0..=opts.max_depth {
        if level.is_empty() {
            break;
        }
        let results = scrape_batch(&level, concurrency, cfg, proxy_pool, &opts.scrape).await;
        level.clear();
        for res in results {
            match res {
                Ok(page) => {
                    if depth < opts.max_depth {
                        for link in &page.links {
                            if visited.len() >= max_pages {
                                break;
                            }
                            if let Ok(parsed) = Url::parse(link) {
                                if opts.same_host_only
                                    && parsed.host_str().unwrap_or_default().to_ascii_lowercase()
                                        != root_host
                                {
                                    continue;
                                }
                                if let Some(inc) = opts.include_prefix.as_deref()
                                    && !parsed.path().starts_with(inc)
                                {
                                    continue;
                                }
                                if let Some(exc) = opts.exclude_prefix.as_deref()
                                    && parsed.path().starts_with(exc)
                                {
                                    continue;
                                }
                                let norm = normalize_crawl_url(&parsed);
                                if visited.insert(norm) {
                                    level.push(parsed.to_string());
                                }
                            }
                        }
                    }
                    pages.push(page);
                }
                Err(e) => errors.push(e),
            }
        }
    }

    Ok(CrawlResponse {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        start_url: root.to_string(),
        pages_crawled: pages.len(),
        pages_failed: errors.len(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        pages,
        errors,
    })
}

/// Discover URLs from `/sitemap.xml`, sitemaps listed in `/robots.txt`,
/// `/llms.txt` (AI agent index), and root page links concurrently.
pub async fn map_site(start_url: &str, cfg: &Config, limit: usize) -> Result<MapResponse> {
    let started = Instant::now();
    let root = validate_remote_url(start_url, cfg.network.allow_private_urls).await?;
    let client = build_client(&cfg.network, None)?;

    let mut urls = Vec::new();
    let mut seen = HashSet::new();
    let mut sitemap_urls_found = 0usize;

    // 1. Concurrently probe /sitemap.xml, /robots.txt (for Sitemap: directives), and /llms.txt.
    let sitemap_target = root.join("/sitemap.xml").ok();
    let robots_target = root.join("/robots.txt").ok();
    let llms_target = root.join("/llms.txt").ok();

    let (sm_res, robots_res, llms_res) = tokio::join!(
        async {
            if let Some(u) = sitemap_target {
                fetch_bounded(&client, u.as_str(), &cfg.network, None)
                    .await
                    .ok()
            } else {
                None
            }
        },
        async {
            if let Some(u) = robots_target {
                fetch_bounded(&client, u.as_str(), &cfg.network, None)
                    .await
                    .ok()
            } else {
                None
            }
        },
        async {
            if let Some(u) = llms_target {
                fetch_bounded(&client, u.as_str(), &cfg.network, None)
                    .await
                    .ok()
            } else {
                None
            }
        },
    );

    // Extract URLs from /llms.txt first (highest-signal agent-curated doc URLs).
    if let Some(fetched) = llms_res
        && fetched.status < 400
    {
        let body = String::from_utf8_lossy(&fetched.bytes);
        for u in extract_markdown_urls(&body) {
            if seen.insert(u.clone()) {
                urls.push(u);
                if urls.len() >= limit {
                    break;
                }
            }
        }
    }

    // Extract URLs from /sitemap.xml.
    if urls.len() < limit
        && let Some(fetched) = sm_res
        && fetched.status < 400
    {
        let body = String::from_utf8_lossy(&fetched.bytes);
        for loc in extract_sitemap_locs(&body) {
            if seen.insert(loc.clone()) {
                urls.push(loc);
                sitemap_urls_found += 1;
                if urls.len() >= limit {
                    break;
                }
            }
        }
    }

    // Follow any extra `Sitemap:` entries declared in /robots.txt if we still need URLs.
    if urls.len() < limit
        && let Some(fetched) = robots_res
        && fetched.status < 400
    {
        let body = String::from_utf8_lossy(&fetched.bytes);
        for line in body.lines().take(60) {
            let trimmed = line.trim();
            if let Some(sm_url) = trimmed
                .strip_prefix("Sitemap:")
                .or_else(|| trimmed.strip_prefix("sitemap:"))
                .map(str::trim)
                && !sm_url.ends_with("/sitemap.xml")
                && let Ok(sm_fetch) = fetch_bounded(&client, sm_url, &cfg.network, None).await
                && sm_fetch.status < 400
            {
                let sm_body = String::from_utf8_lossy(&sm_fetch.bytes);
                for loc in extract_sitemap_locs(&sm_body) {
                    if seen.insert(loc.clone()) {
                        urls.push(loc);
                        sitemap_urls_found += 1;
                        if urls.len() >= limit {
                            break;
                        }
                    }
                }
            }
            if urls.len() >= limit {
                break;
            }
        }
    }

    // 2. Also scrape root page links to catch non-sitemap URLs.
    if urls.len() < limit
        && let Ok(page) = scrape_url(root.as_str(), cfg, None, &ScrapeOptions::default()).await
    {
        let root_host = root.host_str().unwrap_or_default().to_ascii_lowercase();
        for link in page.links {
            if urls.len() >= limit {
                break;
            }
            if let Ok(parsed) = Url::parse(&link)
                && parsed.host_str().unwrap_or_default().to_ascii_lowercase() == root_host
                && seen.insert(link.clone())
            {
                urls.push(link);
            }
        }
    }

    Ok(MapResponse {
        start_url: root.to_string(),
        total_urls: urls.len(),
        sitemap_urls_found,
        elapsed_ms: started.elapsed().as_millis() as u64,
        urls,
    })
}

fn extract_markdown_urls(md: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = md;
    while let Some(idx) = rest.find("http") {
        let cand = &rest[idx..];
        let end = cand
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\''))
            .unwrap_or(cand.len());
        let u = cand[..end].trim_end_matches(['.', ',', ';']);
        if u.starts_with("http://") || u.starts_with("https://") {
            out.push(u.to_string());
        }
        rest = &cand[end.max(4)..];
    }
    out
}

fn extract_sitemap_locs(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<loc>") {
        let after = &rest[start + 5..];
        let Some(end) = after.find("</loc>") else {
            break;
        };
        let loc = after[..end].trim();
        if loc.starts_with("http://") || loc.starts_with("https://") {
            out.push(loc.to_string());
        }
        rest = &after[end + 6..];
    }
    out
}

fn normalize_crawl_url(u: &Url) -> String {
    let mut cloned = u.clone();
    cloned.set_fragment(None);
    cloned.to_string()
}

pub fn urlencoding_component(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        response::{Html, Redirect},
        routing::get,
    };

    #[test]
    fn rendered_gates_never_become_articles() {
        let page = |html: &str| {
            build_scrape_result(
                "https://example.org",
                "https://example.org",
                200,
                "text/html",
                html,
                "local_studio_use",
                true,
                false,
                4096,
                false,
                Instant::now(),
            )
        };
        assert!(matches!(
            page("<title>Just a moment...</title>"),
            Err(LssError::ChallengeBlocked { .. })
        ));
        let gate = build_scrape_result(
            "https://example.org",
            "https://example.org",
            200,
            "text/html",
            "<main>Enter the characters you see below</main>",
            "lsu",
            true,
            false,
            5,
            false,
            Instant::now(),
        );
        assert!(matches!(gate, Err(LssError::ChallengeBlocked { .. })));
        let article =
            page("<main id=app><h1>Ledger</h1><p>Folio Seven</p><p hidden>discard me</p></main>")
                .unwrap();
        assert!(
            article.markdown.contains("Folio Seven") && !article.markdown.contains("discard me")
        );
        assert!(!article.js_heavy_detected);
    }

    #[tokio::test]
    async fn crawl_refills_sibling_slots_before_advancing_depth() {
        use axum::extract::Path;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;
        use tokio::sync::Notify;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let root = format!("http://{addr}/");
        let port = addr.port();
        let slow_started = Arc::new(Notify::new());
        let release_slow = Arc::new(Notify::new());
        let events = Arc::new(Mutex::new(Vec::new()));
        let log = events.clone();
        let app = Router::new()
            .route(
                "/",
                get(move || async move {
                    Html(format!(
                        r#"<a href="/outside">outside</a>
                        <a href="/docs/skip">excluded</a>
                        <a href="http://localhost:{port}/docs/off">other host</a>
                        <a href="/docs/slow">slow</a>
                        <a href="/docs/fast">fast</a>
                        <a href="/docs/fast#again">duplicate</a>
                        <a href="/docs/third">third</a>"#
                    ))
                }),
            )
            .route(
                "/docs/{name}",
                get(move |Path(name): Path<String>| async move {
                    let record = |event| log.lock().unwrap().push(event);
                    Html(match name.as_str() {
                        "slow" => {
                            record("slow started");
                            slow_started.notify_one();
                            release_slow.notified().await;
                            record("slow finished");
                            r#"<a href="/docs/one">one</a>"#
                        }
                        "fast" => {
                            record("fast started");
                            slow_started.notified().await;
                            record("fast finished");
                            r#"<a href="/docs/two">two</a>"#
                        }
                        "third" => {
                            record("third started");
                            record("third finished");
                            release_slow.notify_one();
                            "third"
                        }
                        _ => {
                            record("child");
                            r#"<a href="/docs/too-deep">another level</a>"#
                        }
                    })
                }),
            );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut cfg = Config::default();
        cfg.network.allow_private_urls = true;
        let mut opts = CrawlOptions {
            concurrency: 2,
            max_depth: 2,
            include_prefix: Some("/docs/".into()),
            exclude_prefix: Some("/docs/skip".into()),
            ..Default::default()
        };
        opts.scrape.fallback_archive = false;

        // One spare slot tests admission order. Extra room tests the depth bound.
        for max_pages in [5, 10] {
            opts.max_pages = max_pages;
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                crawl_site(&root, &cfg, None, &opts),
            )
            .await
            .expect("the third sibling must run while the first is waiting")
            .unwrap();
            assert!(result.errors.is_empty(), "{:?}", result.errors);
            let paths: Vec<_> = result
                .pages
                .iter()
                .map(|page| page.url.strip_prefix(&root).unwrap())
                .collect();
            let expected = [
                "",
                "docs/slow",
                "docs/fast",
                "docs/third",
                "docs/one",
                "docs/two",
            ];
            assert_eq!(paths, &expected[..max_pages.min(expected.len())]);

            let mut trace = std::mem::take(&mut *events.lock().unwrap());
            // Either sibling can arrive first. Exactly two must overlap.
            trace[..2].sort_unstable();
            assert_eq!(
                &trace[..6],
                [
                    "fast started",
                    "slow started",
                    "fast finished",
                    "third started",
                    "third finished",
                    "slow finished",
                ]
            );
            assert_eq!(&trace[6..], vec!["child"; paths.len() - 4]);
        }
        task.abort();
    }

    #[tokio::test]
    async fn failed_targets_consume_the_crawl_budget() {
        let app = Router::new()
            .route(
                "/",
                get(|| async {
                    Html(
                        (0..12)
                            .map(|n| format!(r#"<a href="/bad/{n}">link</a>"#))
                            .collect::<String>(),
                    )
                }),
            )
            .route(
                "/bad/{id}",
                get(|| async { Redirect::temporary("/bad/loop") }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}/", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut cfg = Config::default();
        cfg.network.allow_private_urls = true;
        cfg.network.max_redirects = 0;
        let mut opts = CrawlOptions {
            max_pages: 3,
            ..Default::default()
        };
        opts.scrape.fallback_archive = false;
        let result = crawl_site(&root, &cfg, None, &opts).await.unwrap();
        task.abort();
        assert_eq!(result.pages_crawled, 1);
        assert_eq!(result.pages_failed, 2);
        assert_eq!(result.errors.len(), 2);
        for (index, error) in result.errors.iter().enumerate() {
            assert!(
                error.starts_with(&format!("{root}bad/{index}: ")),
                "{error}"
            );
        }
    }
}
