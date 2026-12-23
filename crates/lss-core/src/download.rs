pub mod save;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use crate::config::Config;
use crate::debrid;
use crate::error::{LssError, Result};
use crate::http::build_client;
use crate::media;
use crate::proxy::ProxyPool;
use crate::scanner::{self, ScanReport, ThreatSeverity};
use crate::security::{redact_url_credentials, safe_child_path, validate_remote_url};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadRoute {
    Debrid,
    Tor,
    Proxy,
    Direct,
}

#[derive(Debug, Clone)]
pub struct DownloadOptions {
    pub out_dir: PathBuf,
    pub filename: Option<String>,
    /// Require privacy routing (Debrid -> Tor -> Verified Proxy). Fail closed instead of leaking real IP.
    pub require_privacy: bool,
    /// Force Tor SOCKS5h even if Debrid is configured.
    pub force_tor: bool,
    /// Use yt-dlp for video/audio platforms (YouTube, Twitch, Rumble, Odysee, etc.).
    pub use_ytdlp: bool,
    pub audio_only: bool,
    pub debrid_provider: Option<String>,
    pub max_bytes: u64,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            out_dir: PathBuf::from("."),
            filename: None,
            require_privacy: true,
            force_tor: false,
            use_ytdlp: false,
            audio_only: false,
            debrid_provider: None,
            max_bytes: 512 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadResult {
    pub route: DownloadRoute,
    pub proxy_used: Option<String>,
    pub resolved_url: String,
    pub saved_path: String,
    pub bytes_written: u64,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan: Option<ScanReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorStatus {
    pub reachable: bool,
    pub socks_url: String,
    pub verified_tor_exit: Option<bool>,
    pub exit_ip: Option<String>,
}

/// Fast TCP probe to check if a local Tor SOCKS5 port (9050 or 9150) is listening.
pub async fn detect_local_tor(preferred_socks_url: &str) -> Option<String> {
    let mut candidates = vec![preferred_socks_url.to_string()];
    for default_url in ["socks5h://127.0.0.1:9050", "socks5h://127.0.0.1:9150"] {
        if !candidates.iter().any(|c| c == default_url) {
            candidates.push(default_url.to_string());
        }
    }
    for cand in candidates {
        if let Some(addr) = parse_socks_socket_addr(&cand)
            && tokio::time::timeout(Duration::from_millis(350), TcpStream::connect(addr))
                .await
                .is_ok_and(|r| r.is_ok())
        {
            return Some(cand);
        }
    }
    None
}

/// Check local Tor availability and optionally verify exit status against check.torproject.org.
pub async fn probe_tor_status(preferred_socks_url: &str, verify_exit: bool) -> TorStatus {
    let Some(socks_url) = detect_local_tor(preferred_socks_url).await else {
        return TorStatus {
            reachable: false,
            socks_url: preferred_socks_url.to_string(),
            verified_tor_exit: None,
            exit_ip: None,
        };
    };

    if !verify_exit {
        return TorStatus {
            reachable: true,
            socks_url,
            verified_tor_exit: None,
            exit_ip: None,
        };
    }

    let net = crate::config::NetworkConfig {
        timeout_secs: 10,
        ..Default::default()
    };
    let Ok(client) = build_client(&net, Some(&socks_url)) else {
        return TorStatus {
            reachable: true,
            socks_url,
            verified_tor_exit: Some(false),
            exit_ip: None,
        };
    };

    match client
        .get("https://check.torproject.org/api/ip")
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => {
            let val: serde_json::Value = r.json().await.unwrap_or_default();
            TorStatus {
                reachable: true,
                socks_url,
                verified_tor_exit: val.get("IsTor").and_then(|v| v.as_bool()),
                exit_ip: val.get("IP").and_then(|v| v.as_str()).map(String::from),
            }
        }
        _ => TorStatus {
            reachable: true,
            socks_url,
            verified_tor_exit: None,
            exit_ip: None,
        },
    }
}

/// Privacy-first download router:
/// 1. If a Debrid provider is configured (and `--tor` is not forced) and the target is a magnet
///    or hoster URL -> resolve via Debrid first (server-side, fast, zero swarm IP exposure).
/// 2. Otherwise route over Tor SOCKS5h (`socks5h://` prevents DNS leaks!) if running.
/// 3. Otherwise route over a verified proxy from `ProxyPool`.
/// 4. If `require_privacy` is true and none of Debrid/Tor/Proxy is available -> FAIL CLOSED
///    (never silently leak the user's real IP; only downloads direct when explicitly passed `--direct`).
pub async fn download_secure(
    target: &str,
    opts: &DownloadOptions,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
) -> Result<DownloadResult> {
    let started = Instant::now();
    let is_magnet = target.trim().starts_with("magnet:");
    let has_debrid = !cfg.debrid.configured_providers().is_empty();

    // 1. Debrid route when configured and not forcing Tor.
    if has_debrid && !opts.force_tor && (is_magnet || opts.debrid_provider.is_some()) {
        let resolved = debrid::resolve_link(
            target,
            opts.debrid_provider.as_deref(),
            &cfg.debrid,
            &cfg.network,
        )
        .await?;
        let dl_url = resolved
            .download_urls
            .first()
            .cloned()
            .ok_or_else(|| LssError::Upstream {
                provider: resolved.provider.clone(),
                message: format!(
                    "debrid resolved status '{}' with 0 ready download URLs yet; retry once cached",
                    resolved.status
                ),
            })?;
        let fname = opts
            .filename
            .clone()
            .or(resolved.filename)
            .unwrap_or_else(|| infer_filename_from_url(&dl_url));
        let (saved, bytes) =
            stream_http_to_disk(&dl_url, &opts.out_dir, &fname, None, opts.max_bytes, cfg).await?;
        let scan = scan_and_enforce_downloaded_file(&saved).await?;
        return Ok(DownloadResult {
            route: DownloadRoute::Debrid,
            proxy_used: None,
            resolved_url: dl_url,
            saved_path: saved.display().to_string(),
            bytes_written: bytes,
            elapsed_ms: started.elapsed().as_millis() as u64,
            scan: Some(scan),
        });
    }

    if is_magnet {
        return Err(LssError::MissingCredential {
            provider:
                "debrid (required for magnet links to avoid exposing your IP to BitTorrent swarms)"
                    .to_string(),
            env_var:
                "LSS_REAL_DEBRID_KEY, LSS_TORBOX_KEY, LSS_ALLDEBRID_KEY, or LSS_PREMIUMIZE_KEY"
                    .to_string(),
        });
    }

    // 2. Choose privacy transport: Tor SOCKS5h -> ProxyPool -> fail-closed (unless direct).
    let (route, chosen_proxy) = select_privacy_transport(opts, cfg, proxy_pool).await?;

    // 3. yt-dlp video/audio route if requested or recognized media platform.
    if opts.use_ytdlp || looks_like_streaming_media_url(target) {
        let saved = media::download_media_with_proxy(
            target,
            &opts.out_dir,
            opts.filename.as_deref(),
            opts.audio_only,
            chosen_proxy.as_deref(),
            &cfg.media,
        )
        .await?;
        let size = tokio::fs::metadata(&saved)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        let scan = scan_and_enforce_downloaded_file(&saved).await?;
        return Ok(DownloadResult {
            route,
            proxy_used: chosen_proxy.as_deref().map(redact_url_credentials),
            resolved_url: target.to_string(),
            saved_path: saved.display().to_string(),
            bytes_written: size,
            elapsed_ms: started.elapsed().as_millis() as u64,
            scan: Some(scan),
        });
    }

    // 4. Direct HTTP/HTTPS file stream over selected transport (EPUB, PDF, MP3 ZIP, archive).
    let fname = opts
        .filename
        .clone()
        .unwrap_or_else(|| infer_filename_from_url(target));
    let (saved, bytes) = stream_http_to_disk(
        target,
        &opts.out_dir,
        &fname,
        chosen_proxy.as_deref(),
        opts.max_bytes,
        cfg,
    )
    .await?;
    let scan = scan_and_enforce_downloaded_file(&saved).await?;

    Ok(DownloadResult {
        route,
        proxy_used: chosen_proxy.as_deref().map(redact_url_credentials),
        resolved_url: target.to_string(),
        saved_path: saved.display().to_string(),
        bytes_written: bytes,
        elapsed_ms: started.elapsed().as_millis() as u64,
        scan: Some(scan),
    })
}

/// Automatically scan every downloaded file with the ultrafast Rust AV/prompt-injection engine.
/// Deletes and fails closed if any Critical malware/virus/zip-bomb/masquerade threat is found.
async fn scan_and_enforce_downloaded_file(path: &Path) -> Result<ScanReport> {
    let bytes = tokio::fs::read(path).await.map_err(|e| LssError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    })?;
    let report = scanner::scan_bytes(&bytes, &path.display().to_string(), None);
    let critical: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.severity == ThreatSeverity::Critical)
        .map(|f| format!("{} ({})", f.rule, f.detail))
        .collect();
    if !critical.is_empty() {
        let _ = tokio::fs::remove_file(path).await;
        return Err(LssError::SsrfBlocked {
            host: path.display().to_string(),
            reason: format!(
                "quarantined and deleted downloaded file due to Critical threat detection: {}",
                critical.join("; ")
            ),
        });
    }
    Ok(report)
}

pub async fn select_privacy_transport(
    opts: &DownloadOptions,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
) -> Result<(DownloadRoute, Option<String>)> {
    if opts.force_tor {
        let tor = detect_local_tor(&cfg.proxy.tor_socks_url)
            .await
            .ok_or_else(|| LssError::ToolMissing {
                tool: "tor".to_string(),
                hint: format!(
                    "Tor SOCKS5 proxy is not listening at {} (or 127.0.0.1:9150). Start Tor (`sudo systemctl start tor` or `brew services start tor`) or configure a Debrid key",
                    cfg.proxy.tor_socks_url
                ),
            })?;
        return Ok((DownloadRoute::Tor, Some(tor)));
    }

    if let Some(tor) = detect_local_tor(&cfg.proxy.tor_socks_url).await {
        return Ok((DownloadRoute::Tor, Some(tor)));
    }

    if let Some(pool) = proxy_pool
        && let Some(proxy) = pool.pick(None).await
    {
        return Ok((DownloadRoute::Proxy, Some(proxy)));
    }

    if opts.require_privacy {
        return Err(LssError::Config(
            "privacy download refused to leak your direct IP: neither Debrid, Tor (127.0.0.1:9050), nor a verified proxy is available. Start Tor (`sudo systemctl start tor`), run `lss proxy refresh`, configure a Debrid key, or pass `--direct` to opt out"
                .to_string(),
        ));
    }

    Ok((DownloadRoute::Direct, None))
}

async fn stream_http_to_disk(
    raw_url: &str,
    out_dir: &Path,
    filename: &str,
    proxy_url: Option<&str>,
    max_bytes: u64,
    cfg: &Config,
) -> Result<(PathBuf, u64)> {
    let validated = validate_remote_url(raw_url, cfg.network.allow_private_urls).await?;
    tokio::fs::create_dir_all(out_dir)
        .await
        .map_err(|e| LssError::Io {
            path: out_dir.display().to_string(),
            message: e.to_string(),
        })?;
    let dest = safe_child_path(out_dir, filename)?;

    let mut dl_net = cfg.network.clone();
    dl_net.timeout_secs = dl_net.timeout_secs.max(120);
    let client = build_client(&dl_net, proxy_url)?;

    let mut resp = client
        .get(validated.clone())
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "download".to_string(),
            message: e.to_string(),
        })?;

    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "download".to_string(),
            message: format!("HTTP {} fetching {}", resp.status(), validated),
        });
    }

    let mut file = tokio::fs::File::create(&dest)
        .await
        .map_err(|e| LssError::Io {
            path: dest.display().to_string(),
            message: e.to_string(),
        })?;

    let mut written = 0u64;
    while let Some(chunk) = resp.chunk().await.map_err(|e| LssError::Upstream {
        provider: "download".to_string(),
        message: e.to_string(),
    })? {
        written = written.saturating_add(chunk.len() as u64);
        if written > max_bytes {
            let _ = tokio::fs::remove_file(&dest).await;
            return Err(LssError::BudgetExceeded {
                resource: "download_bytes".to_string(),
                limit: max_bytes as usize,
            });
        }
        file.write_all(&chunk).await.map_err(|e| LssError::Io {
            path: dest.display().to_string(),
            message: e.to_string(),
        })?;
    }
    file.flush().await.map_err(|e| LssError::Io {
        path: dest.display().to_string(),
        message: e.to_string(),
    })?;

    Ok((dest, written))
}

fn parse_socks_socket_addr(socks_url: &str) -> Option<SocketAddr> {
    let parsed = url::Url::parse(socks_url).ok()?;
    let host = parsed.host_str()?;
    let port = parsed.port()?;
    format!("{host}:{port}").parse().ok()
}

fn infer_filename_from_url(raw: &str) -> String {
    let fallback = "download.bin".to_string();
    let Ok(u) = url::Url::parse(raw) else {
        return fallback;
    };
    u.path_segments()
        .and_then(|mut segs| segs.next_back())
        .filter(|s| !s.is_empty() && !s.contains(".."))
        .map(|s| {
            s.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect()
        })
        .filter(|s: &String| !s.is_empty())
        .unwrap_or(fallback)
}

fn looks_like_streaming_media_url(raw: &str) -> bool {
    let low = raw.to_ascii_lowercase();
    [
        "youtube.com/watch",
        "youtu.be/",
        "twitch.tv/",
        "rumble.com/",
        "odysee.com/",
        "vimeo.com/",
        "soundcloud.com/",
        "bitchute.com/",
        "tiktok.com/",
    ]
    .iter()
    .any(|pat| low.contains(pat))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refuses_direct_download_when_require_privacy_and_no_tor_proxy_debrid() {
        let mut cfg = Config::default();
        cfg.proxy.tor_socks_url = "socks5h://127.0.0.1:1".to_string();
        let opts = DownloadOptions {
            require_privacy: true,
            ..Default::default()
        };
        let err = select_privacy_transport(&opts, &cfg, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("refused to leak your direct IP"));
    }

    #[tokio::test]
    async fn selects_proxy_when_pool_has_verified_proxy_and_no_tor() {
        let mut cfg = Config::default();
        cfg.proxy.tor_socks_url = "socks5h://127.0.0.1:1".to_string();
        cfg.proxy.static_proxies = vec!["http://198.51.100.10:8080".to_string()];
        let pool = ProxyPool::new(cfg.proxy.clone(), cfg.network.clone());
        let opts = DownloadOptions {
            require_privacy: true,
            ..Default::default()
        };
        let (route, proxy) = select_privacy_transport(&opts, &cfg, Some(&pool))
            .await
            .unwrap();
        assert_eq!(route, DownloadRoute::Proxy);
        assert_eq!(proxy.as_deref(), Some("http://198.51.100.10:8080"));
    }
}
