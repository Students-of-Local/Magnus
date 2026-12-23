use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{ACCEPT, ACCEPT_LANGUAGE, HeaderMap, HeaderValue, RETRY_AFTER, USER_AGENT};
use reqwest::{Client, Proxy, redirect};
use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::config::{Config, NetworkConfig};
use crate::download::detect_local_tor;
use crate::error::{LssError, Result};
use crate::proxy::ProxyPool;
use crate::security::{
    is_private_or_reserved_ip, redact_url_credentials, strip_tracking_params,
    validate_remote_url_with_transport, validate_url_syntax,
};

/// Uniform privacy-neutral browser User-Agent used in `--private` / `--tor` mode
/// so callers do not leak host OS or custom tool fingerprints.
pub(crate) const PRIVATE_MODE_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; rv:128.0) Gecko/20100101 Firefox/128.0";

/// Socket-time DNS resolver enforcing SSRF and `.onion` DNS-leak boundaries on every connect
/// and every redirect hop, eliminating DNS-rebinding TOCTOU windows while preserving HTTP/2 pooling.
pub(crate) struct SafePublicResolver;

impl Resolve for SafePublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let lower = host.to_ascii_lowercase();
            if lower.ends_with(".onion") {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "blocked local DNS lookup for .onion host; use --tor (socks5h://)",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let iter = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
            let mut safe: Vec<SocketAddr> = Vec::new();
            for addr in iter {
                if is_private_or_reserved_ip(addr.ip()) {
                    return Err(Box::new(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "SSRF blocked at connect time: '{host}' resolved to private/reserved IP {}",
                            addr.ip()
                        ),
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
                safe.push(addr);
            }
            if safe.is_empty() {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("DNS lookup returned zero public addresses for '{host}'"),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: Addrs = Box::new(safe.into_iter());
            Ok(addrs)
        })
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedTransport {
    pub label: String,
    pub proxy_url: Option<String>,
    pub via_tor: bool,
    pub private_mode: bool,
}

/// Unified fail-closed privacy transport selector for search, scrape, crawl, archive, X, and media.
/// - `force_tor`: requires Tor SOCKS5h (`socks5h://127.0.0.1:9050` or `9150`); fails closed if absent.
/// - `private_mode`: prefers Tor SOCKS5h -> verified ProxyPool proxy; fails closed (never leaks real IP).
/// - `use_proxy`: uses a verified proxy if available (falls back to direct if none).
pub async fn resolve_transport(
    private_mode: bool,
    force_tor: bool,
    use_proxy: bool,
    sticky_key: Option<&str>,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
) -> Result<ResolvedTransport> {
    let effective_private = private_mode || force_tor || cfg.network.private_mode;

    if force_tor {
        let tor = detect_local_tor(&cfg.proxy.tor_socks_url)
            .await
            .ok_or_else(|| LssError::ToolMissing {
                tool: "tor".to_string(),
                hint: format!(
                    "Tor SOCKS5h proxy is not listening at {} (or 127.0.0.1:9150). Start Tor (`sudo systemctl start tor` or `brew services start tor`) to search/scrape over Tor without leaking your IP",
                    cfg.proxy.tor_socks_url
                ),
            })?;
        return Ok(ResolvedTransport {
            label: "tor_socks5h".to_string(),
            proxy_url: Some(tor),
            via_tor: true,
            private_mode: true,
        });
    }

    if effective_private {
        if let Some(tor) = detect_local_tor(&cfg.proxy.tor_socks_url).await {
            return Ok(ResolvedTransport {
                label: "tor_socks5h".to_string(),
                proxy_url: Some(tor),
                via_tor: true,
                private_mode: true,
            });
        }
        if let Some(pool) = proxy_pool
            && let Some(proxy) = pool.pick(sticky_key).await
        {
            return Ok(ResolvedTransport {
                label: "verified_proxy".to_string(),
                proxy_url: Some(proxy),
                via_tor: false,
                private_mode: true,
            });
        }
        return Err(LssError::Config(
            "private mode refused to leak your direct IP: neither Tor (127.0.0.1:9050/9150) nor a verified proxy is available. Start Tor (`sudo systemctl start tor`), run `lss proxy refresh`, or set LSS_PROXIES"
                .to_string(),
        ));
    }

    if use_proxy
        && let Some(pool) = proxy_pool
        && let Some(proxy) = pool.pick(sticky_key).await
    {
        return Ok(ResolvedTransport {
            label: "proxy".to_string(),
            proxy_url: Some(proxy),
            via_tor: false,
            private_mode: false,
        });
    }

    Ok(ResolvedTransport {
        label: "direct".to_string(),
        proxy_url: None,
        via_tor: false,
        private_mode: false,
    })
}

// Scope only automatic page reads. Capture the policy when building a client
// so that redirects observe it even if the transport changes tasks.
tokio::task_local! { pub(crate) static AUTOMATIC_READ: (); }

fn platform_page(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|s| {
        let host = s.trim_end_matches('.');
        ["x.com", "twitter.com", "goodreads.com"]
            .iter()
            .any(|domain| {
                host == *domain
                    || host
                        .strip_suffix(domain)
                        .is_some_and(|prefix| prefix.ends_with('.'))
            })
    })
}

fn may_read(raw: &str) -> bool {
    reqwest::Url::parse(raw).is_ok_and(|url| !platform_page(&url))
}

pub(crate) fn read_targets<'a>(urls: impl Iterator<Item = &'a String>) -> Vec<(usize, String)> {
    urls.enumerate()
        .filter(|(_, url)| may_read(url))
        .map(|(i, u)| (i + 1, u.clone()))
        .collect()
}

// Preserve result positions for highlight joins and answer snippet fallback.
pub(crate) async fn read_results(
    urls: &[String],
    concurrency: usize,
    cfg: &Config,
    pool: Option<&ProxyPool>,
    opts: &crate::crawl::ScrapeOptions,
) -> Vec<std::result::Result<crate::types::ScrapeResult, String>> {
    let (ranks, targets): (Vec<_>, Vec<_>) = read_targets(urls.iter()).into_iter().unzip();
    let fetched = AUTOMATIC_READ
        .scope(
            (),
            crate::crawl::scrape_batch(&targets, concurrency, cfg, pool, opts),
        )
        .await;
    let mut results = vec![Err("No automatic page read".into()); urls.len()];
    for (rank, result) in ranks.into_iter().zip(fetched) {
        results[rank - 1] = result;
    }
    results
}

fn blocked_redirect(previous: &[reqwest::Url], next: &reqwest::Url, automatic: bool) -> bool {
    previous.iter().any(|u| u.host_str() == Some("api.x.com")) || (automatic && platform_page(next))
}

fn client_pool() -> &'static Mutex<HashMap<String, Client>> {
    static POOL: OnceLock<Mutex<HashMap<String, Client>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Build or reuse a tuned, connection-pooled Rustls HTTP/2 client with optional HTTP/SOCKS5 proxy.
/// Reusing clients avoids re-allocating TLS root stores and preserves keep-alive HTTP/2 pools.
pub fn build_client(net: &NetworkConfig, proxy_url: Option<&str>) -> Result<Client> {
    build_client_with_privacy(net, proxy_url, net.private_mode)
}

pub fn build_client_with_privacy(
    net: &NetworkConfig,
    proxy_url: Option<&str>,
    private_mode: bool,
) -> Result<Client> {
    let via_tor = proxy_url.is_some_and(|p| p.starts_with("socks5h://"));
    let automatic = AUTOMATIC_READ.try_with(|_| ()).is_ok();
    let pool_key = format!(
        "{automatic}|{}|{}|{}|{}|{}|{}|{}",
        net.timeout_secs,
        net.max_redirects,
        net.allow_private_urls,
        net.user_agent,
        proxy_url.unwrap_or(""),
        if private_mode { "priv" } else { "std" },
        if via_tor { "tor" } else { "notor" }
    );
    if let Ok(guard) = client_pool().lock()
        && let Some(existing) = guard.get(&pool_key)
    {
        return Ok(existing.clone());
    }

    let mut headers = HeaderMap::new();
    headers.insert(
        ACCEPT,
        HeaderValue::from_static(
            "text/markdown, text/html;q=0.95, application/json;q=0.9, */*;q=0.8",
        ),
    );
    if private_mode {
        headers.insert("dnt", HeaderValue::from_static("1"));
        headers.insert("sec-gpc", HeaderValue::from_static("1"));
        headers.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.5"));
        headers.insert(USER_AGENT, HeaderValue::from_static(PRIVATE_MODE_UA));
    } else if let Ok(ua) = HeaderValue::from_str(&net.user_agent) {
        headers.insert(USER_AGENT, ua);
    }

    let max_redirects = net.max_redirects;
    let allow_private = net.allow_private_urls;
    let redirect_policy = redirect::Policy::custom(move |attempt| {
        if blocked_redirect(attempt.previous(), attempt.url(), automatic) {
            return attempt.error("redirect not permitted for this request");
        }
        if attempt.previous().len() >= max_redirects {
            return attempt.error("too many redirects");
        }
        let next_url = attempt.url().as_str();
        if let Err(err) = validate_url_syntax(next_url, allow_private) {
            return attempt.error(format!("redirect blocked: {err}"));
        }
        if let Some(host) = attempt.url().host_str()
            && host.to_ascii_lowercase().ends_with(".onion")
            && !via_tor
        {
            return attempt.error("redirect to .onion blocked without --tor (socks5h://)");
        }
        attempt.follow()
    });

    let mut builder = Client::builder()
        .default_headers(headers)
        .timeout(Duration::from_secs(net.timeout_secs.max(1)))
        .connect_timeout(Duration::from_secs(net.timeout_secs.clamp(1, 10)))
        .pool_max_idle_per_host(32)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .redirect(redirect_policy)
        .gzip(true)
        .brotli(true)
        .deflate(true);

    // Attach connect-time SSRF/DNS-rebinding guard for all non-private clients.
    if !allow_private {
        builder = builder.dns_resolver(Arc::new(SafePublicResolver));
    }

    if let Some(raw_proxy) = proxy_url {
        let proxy = Proxy::all(raw_proxy).map_err(|e| {
            LssError::Config(format!(
                "invalid proxy URL '{}': {e}",
                redact_url_credentials(raw_proxy)
            ))
        })?;
        builder = builder.proxy(proxy);
    }

    let client = builder
        .build()
        .map_err(|e| LssError::Config(format!("failed to initialize HTTP client: {e}")))?;

    if let Ok(mut guard) = client_pool().lock() {
        if guard.len() >= 16 {
            guard.clear();
        }
        guard.insert(pool_key, client.clone());
    }
    Ok(client)
}

const MAX_PACED_HOSTS: usize = 512;
const MAX_RETRY_AFTER_CAP: Duration = Duration::from_secs(60);

/// Lightweight in-memory per-host rate limiter and `Retry-After` backoff guard
/// so LSS never bursts or triggers IP bans on public endpoints.
#[derive(Default)]
pub struct HostRateLimiter {
    next_allowed: Mutex<HashMap<String, Instant>>,
}

impl HostRateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wait politely until the next slot for `host` opens, advancing the host schedule
    /// by `min_interval`. Fails fast with `LssError::RateLimited` if an active backoff
    /// exceeds `max_wait`.
    pub async fn acquire(
        &self,
        host: &str,
        min_interval: Duration,
        max_wait: Duration,
    ) -> Result<()> {
        let key = host.trim().to_ascii_lowercase();
        if key.is_empty() || key == "localhost" || key == "127.0.0.1" || key == "::1" {
            return Ok(());
        }

        let wait = {
            let mut guard = self
                .next_allowed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let now = Instant::now();
            if guard.len() >= MAX_PACED_HOSTS {
                guard.retain(|_, &mut next| next > now);
                if guard.len() >= MAX_PACED_HOSTS {
                    guard.clear();
                }
            }
            let next = guard.get(&key).copied().unwrap_or(now);
            if next > now {
                let needed = next.saturating_duration_since(now);
                if needed > max_wait {
                    return Err(LssError::RateLimited {
                        provider: key,
                        reason: format!(
                            "host in Retry-After cooldown ({}ms remaining, cap {}ms)",
                            needed.as_millis(),
                            max_wait.as_millis()
                        ),
                    });
                }
                guard.insert(key, next + min_interval);
                needed
            } else {
                guard.insert(key, now + min_interval);
                Duration::ZERO
            }
        };

        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        Ok(())
    }

    /// Record a server-requested cooldown (`Retry-After`) for `host`.
    pub fn record_retry_after(&self, host: &str, delay: Duration) {
        let key = host.trim().to_ascii_lowercase();
        if key.is_empty() {
            return;
        }
        let capped = delay.min(MAX_RETRY_AFTER_CAP);
        let until = Instant::now() + capped;
        let mut guard = self
            .next_allowed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.entry(key).or_insert(until);
        if until > *entry {
            *entry = until;
        }
    }
}

fn global_rate_limiter() -> &'static HostRateLimiter {
    static LIMITER: OnceLock<HostRateLimiter> = OnceLock::new();
    LIMITER.get_or_init(HostRateLimiter::new)
}

/// Parse an HTTP `Retry-After` header value (delta-seconds or RFC 2822 HTTP-date).
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER_CAP));
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(trimmed) {
        let now = chrono::Utc::now();
        let target = dt.with_timezone(&chrono::Utc);
        let diff = (target - now).num_seconds();
        if diff <= 0 {
            return Some(Duration::ZERO);
        }
        return Some(Duration::from_secs(diff as u64).min(MAX_RETRY_AFTER_CAP));
    }
    None
}

/// Politely pace requests to a specific host using the process-wide limiter.
pub async fn pace_host(host: &str, min_interval: Duration, max_wait: Duration) -> Result<()> {
    global_rate_limiter()
        .acquire(host, min_interval, max_wait)
        .await
}

/// Politely pace requests for a URL's host.
pub async fn pace_url(url_str: &str, min_interval: Duration, max_wait: Duration) -> Result<()> {
    if let Ok(u) = url::Url::parse(url_str)
        && let Some(host) = u.host_str()
    {
        pace_host(host, min_interval, max_wait).await?;
    }
    Ok(())
}

/// Record a `Retry-After` delay from HTTP response headers for `host`.
pub fn note_retry_after_headers(host: &str, headers: &HeaderMap) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?;
    let delay = parse_retry_after(raw)?;
    global_rate_limiter().record_retry_after(host, delay);
    Some(delay)
}

/// Record a `Retry-After` delay directly for `host`.
pub fn note_retry_after(host: &str, delay: Duration) {
    global_rate_limiter().record_retry_after(host, delay);
}

#[derive(Debug, Clone)]
pub struct FetchedBody {
    pub final_url: String,
    pub status: u16,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

/// Fetch a URL safely with fail-closed SSRF validation, bounded body size, and clear error reporting.
pub async fn fetch_bounded(
    client: &Client,
    raw_url: &str,
    net: &NetworkConfig,
    extra_headers: Option<HeaderMap>,
) -> Result<FetchedBody> {
    fetch_bounded_with_transport(client, raw_url, net, extra_headers, false, net.private_mode).await
}

pub async fn fetch_bounded_with_transport(
    client: &Client,
    raw_url: &str,
    net: &NetworkConfig,
    extra_headers: Option<HeaderMap>,
    via_tor: bool,
    private_mode: bool,
) -> Result<FetchedBody> {
    let validated =
        validate_remote_url_with_transport(raw_url, net.allow_private_urls, via_tor).await?;
    let target = if private_mode {
        strip_tracking_params(&validated)
    } else {
        validated
    };

    if let Some(host) = target.host_str() {
        pace_host(host, Duration::from_millis(100), Duration::from_secs(5)).await?;
    }

    let mut req = client.get(target.clone());
    if let Some(mut h) = extra_headers {
        if private_mode {
            // Strip fingerprint-bearing client hints & cross-site referers in private mode.
            h.remove("referer");
            h.remove("sec-ch-ua");
            h.remove("sec-ch-ua-mobile");
            h.remove("sec-ch-ua-platform");
            h.insert("dnt", HeaderValue::from_static("1"));
            h.insert("sec-gpc", HeaderValue::from_static("1"));
            h.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.5"));
        }
        req = req.headers(h);
    }

    let mut resp = req.send().await.map_err(|e| LssError::Upstream {
        provider: target.host_str().unwrap_or("http").to_string(),
        message: format!("request failed: {e}"),
    })?;

    // Re-check final redirect target against SSRF boundaries.
    let final_url = resp.url().to_string();
    if final_url != target.as_str() {
        validate_remote_url_with_transport(&final_url, net.allow_private_urls, via_tor).await?;
    }

    let status = resp.status().as_u16();
    if matches!(status, 429 | 503)
        && let Some(host) = resp.url().host_str().or_else(|| target.host_str())
        && note_retry_after_headers(host, resp.headers()).is_none()
        && status == 429
    {
        note_retry_after(host, Duration::from_secs(2));
    }
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();

    if let Some(len) = resp.content_length()
        && len as usize > net.max_body_bytes
    {
        return Err(LssError::BudgetExceeded {
            resource: "response_body_bytes".to_string(),
            limit: net.max_body_bytes,
        });
    }

    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| LssError::Upstream {
        provider: target.host_str().unwrap_or("http").to_string(),
        message: format!("stream read failed: {e}"),
    })? {
        if buf.len().saturating_add(chunk.len()) > net.max_body_bytes {
            buf.extend_from_slice(&chunk[..net.max_body_bytes.saturating_sub(buf.len())]);
            break;
        }
        buf.extend_from_slice(&chunk);
    }

    Ok(FetchedBody {
        final_url,
        status,
        content_type,
        bytes: buf,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_reads_and_redirects_respect_platform_boundaries() {
        let api = reqwest::Url::parse("https://api.x.com/2/tweets/search/recent").unwrap();
        let other = reqwest::Url::parse("https://example.org/page").unwrap();
        assert!(blocked_redirect(&[api], &other, false));
        for raw in [
            "https://x.com/post",
            "https://MOBILE.Twitter.Com./a",
            "https://www.goodreads.com/book/show/1",
        ] {
            let dest = reqwest::Url::parse(raw).unwrap();
            assert!(!may_read(raw));
            assert!(blocked_redirect(std::slice::from_ref(&other), &dest, true));
            assert!(!blocked_redirect(
                std::slice::from_ref(&other),
                &dest,
                false
            ));
        }
        assert!(may_read("https://notx.com/"));
        assert!(may_read("https://goodreads.com.example.org/"));
    }

    #[tokio::test]
    async fn automatic_and_explicit_clients_never_share_redirect_policy() {
        // All requests end at the loopback proxy, including the redirect target.
        use axum::{Router, response::Redirect, routing::get};
        for automatic_first in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let proxy = format!("http://{}", listener.local_addr().unwrap());
            let app = Router::new()
                .route(
                    "/start",
                    get(|| async { Redirect::temporary("http://www.goodreads.com/end") }),
                )
                .route("/end", get(|| async { "followed" }));
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            for automatic in [automatic_first, !automatic_first] {
                let request = async {
                    build_client(&NetworkConfig::default(), Some(&proxy))
                        .unwrap()
                        .get("http://example.org/start")
                        .send()
                        .await
                };
                if automatic {
                    assert!(
                        AUTOMATIC_READ
                            .scope((), request)
                            .await
                            .unwrap_err()
                            .is_redirect()
                    );
                } else {
                    assert_eq!(request.await.unwrap().text().await.unwrap(), "followed");
                }
            }
            server.abort();
        }
    }

    #[tokio::test]
    async fn interleaved_page_reads_keep_original_ranks_and_positions() {
        use axum::{Router, routing::get};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/page",
            get(|| async { "A locally served test paragraph for a search result." }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let urls = [
            "https://x.com/a".into(),
            format!("{local}/page"),
            "https://goodreads.com/x".into(),
            "http://127.0.0.1:0/failed".into(),
        ];
        assert_eq!(
            read_targets(urls.iter()),
            vec![(2, urls[1].clone()), (4, urls[3].clone())]
        );
        let mut cfg = Config::default();
        cfg.network.allow_private_urls = true;
        let opts = crate::crawl::ScrapeOptions {
            fallback_archive: false,
            ..Default::default()
        };
        let results = read_results(&urls, 2, &cfg, None, &opts).await;
        assert_eq!(results.len(), 4);
        assert_eq!(results[1].as_ref().unwrap().final_url, urls[1]);
        assert_eq!(results[0].as_ref().unwrap_err(), "No automatic page read");
        assert_eq!(results[2].as_ref().unwrap_err(), "No automatic page read");
        assert_ne!(results[3].as_ref().unwrap_err(), "No automatic page read");
        server.abort();
    }

    #[test]
    fn parses_retry_after_seconds_and_http_date() {
        assert_eq!(parse_retry_after("5"), Some(Duration::from_secs(5)));
        assert_eq!(parse_retry_after(" 999 "), Some(MAX_RETRY_AFTER_CAP));
        assert_eq!(parse_retry_after("not-a-date"), None);
        assert_eq!(parse_retry_after(""), None);

        let future = (chrono::Utc::now() + chrono::Duration::seconds(15)).to_rfc2822();
        let parsed = parse_retry_after(&future).expect("RFC 2822 date should parse");
        assert!(parsed.as_secs() >= 10 && parsed.as_secs() <= 20);

        let past = (chrono::Utc::now() - chrono::Duration::seconds(30)).to_rfc2822();
        assert_eq!(parse_retry_after(&past), Some(Duration::ZERO));
    }

    #[tokio::test]
    async fn host_rate_limiter_paces_and_honors_retry_after_cap() {
        let limiter = HostRateLimiter::new();
        let t0 = Instant::now();
        limiter
            .acquire(
                "example.org",
                Duration::from_millis(40),
                Duration::from_secs(1),
            )
            .await
            .unwrap();
        limiter
            .acquire(
                "example.org",
                Duration::from_millis(40),
                Duration::from_secs(1),
            )
            .await
            .unwrap();
        assert!(
            t0.elapsed() >= Duration::from_millis(30),
            "second request to same host should wait for pacing slot"
        );

        // Recording a long Retry-After causes acquire with smaller max_wait to fail fast.
        limiter.record_retry_after("rate-limited.example", Duration::from_secs(10));
        let err = limiter
            .acquire(
                "rate-limited.example",
                Duration::from_millis(20),
                Duration::from_millis(50),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code(), "rate_limited");
    }
}
