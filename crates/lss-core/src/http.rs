use reqwest::header::{ACCEPT, HeaderMap, HeaderValue, USER_AGENT};
use reqwest::{Client, Proxy, redirect};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::config::NetworkConfig;
use crate::error::{LssError, Result};
use crate::security::{redact_url_credentials, validate_remote_url};

fn client_pool() -> &'static Mutex<HashMap<String, Client>> {
    static POOL: OnceLock<Mutex<HashMap<String, Client>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Build or reuse a tuned, connection-pooled Rustls HTTP/2 client with optional HTTP/SOCKS5 proxy.
/// Reusing clients avoids re-allocating TLS root stores and preserves keep-alive HTTP/2 pools.
pub fn build_client(net: &NetworkConfig, proxy_url: Option<&str>) -> Result<Client> {
    let pool_key = format!(
        "{}|{}|{}|{}",
        net.timeout_secs,
        net.max_redirects,
        net.user_agent,
        proxy_url.unwrap_or("")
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
    let validated = validate_remote_url(raw_url, net.allow_private_urls).await?;

    let mut req = client.get(validated.clone());
    if let Some(h) = extra_headers {
        req = req.headers(h);
    }

    let mut resp = req.send().await.map_err(|e| LssError::Upstream {
        provider: validated.host_str().unwrap_or("http").to_string(),
        message: format!("request failed: {e}"),
    })?;

    // Re-check final redirect target against SSRF boundaries.
    let final_url = resp.url().to_string();
    if final_url != validated.as_str() {
        validate_remote_url(&final_url, net.allow_private_urls).await?;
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
        provider: validated.host_str().unwrap_or("http").to_string(),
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
