use reqwest::header::{ACCEPT, HeaderMap, HeaderValue, USER_AGENT};
use reqwest::{Client, Proxy, redirect};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::config::{Config, NetworkConfig};
use crate::download::detect_local_tor;
use crate::error::{LssError, Result};
use crate::proxy::ProxyPool;
use crate::security::{
    redact_url_credentials, strip_tracking_params, validate_remote_url_with_transport,
};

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
    let pool_key = format!(
        "{}|{}|{}|{}|{}",
        net.timeout_secs,
        net.max_redirects,
        net.user_agent,
        proxy_url.unwrap_or(""),
        if private_mode { "priv" } else { "std" }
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
    }
    if let Ok(ua) = HeaderValue::from_str(&net.user_agent) {
        headers.insert(USER_AGENT, ua);
    }

    let mut builder = Client::builder()
        .default_headers(headers)
        .timeout(Duration::from_secs(net.timeout_secs.max(1)))
        .connect_timeout(Duration::from_secs(net.timeout_secs.clamp(1, 10)))
        .pool_max_idle_per_host(32)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .redirect(redirect::Policy::limited(net.max_redirects))
        .gzip(true)
        .brotli(true)
        .deflate(true);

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

    let mut req = client.get(target.clone());
    if let Some(mut h) = extra_headers {
        if private_mode {
            h.remove("referer");
            h.insert("dnt", HeaderValue::from_static("1"));
            h.insert("sec-gpc", HeaderValue::from_static("1"));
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
