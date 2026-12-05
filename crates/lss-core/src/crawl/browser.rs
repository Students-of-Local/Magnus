use serde_json::json;
use std::time::Duration;
use tokio::process::Command;

use crate::config::{BrowserConfig, NetworkConfig};
use crate::error::{LssError, Result};
use crate::http::build_client;

/// Escalate JS-rendered pages to an optional Browserless endpoint or Local Studio Use CLI.
/// Never attempts to solve CAPTCHAs or anti-bot challenges.
pub async fn fetch_via_browser_escalation(
    url: &str,
    browser_cfg: &BrowserConfig,
    net: &NetworkConfig,
) -> Result<Option<(String, String)>> {
    if let Some(base) = browser_cfg
        .browserless_url
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        let html =
            fetch_via_browserless(url, base, browser_cfg.browserless_token.as_deref(), net).await?;
        return Ok(Some((html, "browserless_cdp".to_string())));
    }

    if let Some(bin) = browser_cfg
        .local_studio_browser_bin
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        let text = fetch_via_local_studio_use(url, bin, net.timeout_secs).await?;
        return Ok(Some((text, "local_studio_use".to_string())));
    }

    Ok(None)
}

async fn fetch_via_browserless(
    target_url: &str,
    browserless_base: &str,
    token: Option<&str>,
    net: &NetworkConfig,
) -> Result<String> {
    let mut local_net = net.clone();
    local_net.allow_private_urls = true;
    let client = build_client(&local_net, None)?;

    let mut endpoint = format!("{}/content", browserless_base.trim_end_matches('/'));
    if let Some(tok) = token.filter(|s| !s.is_empty()) {
        endpoint.push_str(&format!("?token={tok}"));
    }

    let payload = json!({
        "url": target_url,
        "gotoOptions": {
            "waitUntil": "networkidle2",
            "timeout": (net.timeout_secs.max(10) * 1000)
        }
    });

    let resp = client
        .post(&endpoint)
        .json(&payload)
        .timeout(Duration::from_secs(net.timeout_secs.max(15) + 5))
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "browserless".to_string(),
            message: format!("failed to call Browserless /content: {e}"),
        })?;

    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "browserless".to_string(),
            message: format!("Browserless returned HTTP {}", resp.status()),
        });
    }

    resp.text().await.map_err(|e| LssError::Upstream {
        provider: "browserless".to_string(),
        message: format!("failed to read Browserless response: {e}"),
    })
}

async fn fetch_via_local_studio_use(
    target_url: &str,
    bin: &str,
    timeout_secs: u64,
) -> Result<String> {
    let child = Command::new(bin)
        .args(["read", target_url])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| LssError::ToolMissing {
            tool: bin.to_string(),
            hint: format!("could not launch Local Studio Use CLI ({e}); install Students-of-Local/local-studio-use"),
        })?;

    let output = tokio::time::timeout(
        Duration::from_secs(timeout_secs.max(15)),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| LssError::Upstream {
        provider: "local-studio-use".to_string(),
        message: "timed out waiting for local-studio-browser read".to_string(),
    })?
    .map_err(|e| LssError::Upstream {
        provider: "local-studio-use".to_string(),
        message: e.to_string(),
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(LssError::Upstream {
            provider: "local-studio-use".to_string(),
            message: format!(
                "local-studio-browser exited {}: {}",
                output.status,
                stderr.trim()
            ),
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
