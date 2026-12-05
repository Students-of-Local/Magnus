use regex::Regex;
use reqwest::Client;
use serde_json::Value;
use std::sync::OnceLock;

use crate::config::{DebridConfig, NetworkConfig};
use crate::error::{LssError, Result};
use crate::http::build_client;
use crate::types::DebridResolution;

/// Resolve a file-hoster URL or magnet link via a user-configured Debrid provider
/// (Real-Debrid, TorBox, AllDebrid, or Premiumize). Bring-your-own-key only.
pub async fn resolve_link(
    input: &str,
    provider_override: Option<&str>,
    cfg: &DebridConfig,
    net: &NetworkConfig,
) -> Result<DebridResolution> {
    let provider = choose_provider(provider_override, cfg)?;
    let client = build_client(net, None)?;

    match provider {
        "real-debrid" => {
            let key =
                cfg.real_debrid_key
                    .as_deref()
                    .ok_or_else(|| LssError::MissingCredential {
                        provider: "real-debrid".to_string(),
                        env_var: "LSS_REAL_DEBRID_KEY".to_string(),
                    })?;
            resolve_real_debrid(&client, key, input).await
        }
        "torbox" => {
            let key = cfg
                .torbox_key
                .as_deref()
                .ok_or_else(|| LssError::MissingCredential {
                    provider: "torbox".to_string(),
                    env_var: "LSS_TORBOX_KEY".to_string(),
                })?;
            resolve_torbox(&client, key, input).await
        }
        "alldebrid" => {
            let key = cfg
                .alldebrid_key
                .as_deref()
                .ok_or_else(|| LssError::MissingCredential {
                    provider: "alldebrid".to_string(),
                    env_var: "LSS_ALLDEBRID_KEY".to_string(),
                })?;
            resolve_alldebrid(&client, key, input).await
        }
        "premiumize" => {
            let key = cfg
                .premiumize_key
                .as_deref()
                .ok_or_else(|| LssError::MissingCredential {
                    provider: "premiumize".to_string(),
                    env_var: "LSS_PREMIUMIZE_KEY".to_string(),
                })?;
            resolve_premiumize(&client, key, input).await
        }
        other => Err(LssError::InvalidArgument {
            field: "provider".to_string(),
            message: format!(
                "unsupported debrid provider '{other}'; expected one of: real-debrid, torbox, alldebrid, premiumize"
            ),
        }),
    }
}

/// Check whether a torrent infohash is already cached on the configured debrid provider.
pub async fn check_cached(
    hash_or_magnet: &str,
    provider_override: Option<&str>,
    cfg: &DebridConfig,
    net: &NetworkConfig,
) -> Result<Value> {
    let hash = extract_info_hash(hash_or_magnet).ok_or_else(|| LssError::InvalidArgument {
        field: "hash".to_string(),
        message: "expected a 40-char hex infohash or magnet:?xt=urn:btih:... URI".to_string(),
    })?;
    let provider = choose_provider(provider_override, cfg)?;
    let client = build_client(net, None)?;

    match provider {
        "torbox" => {
            let key = cfg
                .torbox_key
                .as_deref()
                .ok_or_else(|| LssError::MissingCredential {
                    provider: "torbox".to_string(),
                    env_var: "LSS_TORBOX_KEY".to_string(),
                })?;
            let resp = client
                .get(format!(
                    "https://api.torbox.app/v1/api/torrents/checkcached?hash={hash}&format=object"
                ))
                .bearer_auth(key)
                .send()
                .await
                .map_err(|e| LssError::Upstream {
                    provider: "torbox".to_string(),
                    message: e.to_string(),
                })?;
            let val: Value = resp.json().await.map_err(|e| LssError::Parse {
                source_name: "torbox".to_string(),
                message: e.to_string(),
            })?;
            Ok(serde_json::json!({
                "provider": "torbox",
                "info_hash": hash,
                "cached": val.get("data").is_some_and(|d| !d.is_null() && d.as_object().is_some_and(|o| !o.is_empty())),
                "raw": val
            }))
        }
        "premiumize" => {
            let key = cfg
                .premiumize_key
                .as_deref()
                .ok_or_else(|| LssError::MissingCredential {
                    provider: "premiumize".to_string(),
                    env_var: "LSS_PREMIUMIZE_KEY".to_string(),
                })?;
            let resp = client
                .post("https://www.premiumize.me/api/cache/check")
                .bearer_auth(key)
                .form(&[("items[]", hash.as_str())])
                .send()
                .await
                .map_err(|e| LssError::Upstream {
                    provider: "premiumize".to_string(),
                    message: e.to_string(),
                })?;
            let val: Value = resp.json().await.map_err(|e| LssError::Parse {
                source_name: "premiumize".to_string(),
                message: e.to_string(),
            })?;
            let cached = val
                .pointer("/response/0")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Ok(serde_json::json!({
                "provider": "premiumize",
                "info_hash": hash,
                "cached": cached,
                "raw": val
            }))
        }
        other => Ok(serde_json::json!({
            "provider": other,
            "info_hash": hash,
            "cached": null,
            "note": format!("provider '{other}' requires resolving the magnet directly via `lss debrid resolve`")
        })),
    }
}

fn choose_provider<'a>(override_name: Option<&'a str>, cfg: &'a DebridConfig) -> Result<&'a str> {
    if let Some(p) = override_name.filter(|s| !s.is_empty()) {
        return Ok(p);
    }
    if let Some(p) = cfg.default_provider.as_deref().filter(|s| !s.is_empty()) {
        return Ok(p);
    }
    let configured = cfg.configured_providers();
    configured
        .into_iter()
        .next()
        .ok_or_else(|| LssError::MissingCredential {
            provider: "debrid".to_string(),
            env_var:
                "LSS_REAL_DEBRID_KEY, LSS_TORBOX_KEY, LSS_ALLDEBRID_KEY, or LSS_PREMIUMIZE_KEY"
                    .to_string(),
        })
}

async fn resolve_real_debrid(client: &Client, key: &str, input: &str) -> Result<DebridResolution> {
    if input.starts_with("magnet:") {
        let resp = client
            .post("https://api.real-debrid.com/rest/1.0/torrents/addMagnet")
            .bearer_auth(key)
            .form(&[("magnet", input)])
            .send()
            .await
            .map_err(|e| LssError::Upstream {
                provider: "real-debrid".to_string(),
                message: e.to_string(),
            })?;
        if !resp.status().is_success() {
            return Err(LssError::Upstream {
                provider: "real-debrid".to_string(),
                message: format!("addMagnet returned HTTP {}", resp.status()),
            });
        }
        let added: Value = resp.json().await.map_err(|e| LssError::Parse {
            source_name: "real-debrid".to_string(),
            message: e.to_string(),
        })?;
        let id = added.get("id").and_then(|v| v.as_str()).unwrap_or("");
        // Select all files in the torrent so Real-Debrid resolves links.
        let _ = client
            .post(format!(
                "https://api.real-debrid.com/rest/1.0/torrents/selectFiles/{id}"
            ))
            .bearer_auth(key)
            .form(&[("files", "all")])
            .send()
            .await;

        let info_resp = client
            .get(format!(
                "https://api.real-debrid.com/rest/1.0/torrents/info/{id}"
            ))
            .bearer_auth(key)
            .send()
            .await
            .map_err(|e| LssError::Upstream {
                provider: "real-debrid".to_string(),
                message: e.to_string(),
            })?;
        let info: Value = info_resp.json().await.map_err(|e| LssError::Parse {
            source_name: "real-debrid".to_string(),
            message: e.to_string(),
        })?;
        let mut download_urls = Vec::new();
        if let Some(links) = info.get("links").and_then(|v| v.as_array()) {
            for link in links.iter().filter_map(|v| v.as_str()).take(10) {
                if let Ok(unr) = unrestrict_real_debrid_link(client, key, link).await {
                    download_urls.push(unr);
                }
            }
        }
        return Ok(DebridResolution {
            provider: "real-debrid".to_string(),
            input: input.to_string(),
            filename: info
                .get("filename")
                .and_then(|v| v.as_str())
                .map(String::from),
            filesize: info.get("bytes").and_then(|v| v.as_u64()),
            status: info
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("queued")
                .to_string(),
            download_urls,
            info_hash: extract_info_hash(input),
        });
    }

    let resp = client
        .post("https://api.real-debrid.com/rest/1.0/unrestrict/link")
        .bearer_auth(key)
        .form(&[("link", input)])
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "real-debrid".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "real-debrid".to_string(),
            message: format!("unrestrict returned HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "real-debrid".to_string(),
        message: e.to_string(),
    })?;
    let dl = val
        .get("download")
        .and_then(|v| v.as_str())
        .map(|s| vec![s.to_string()])
        .unwrap_or_default();
    Ok(DebridResolution {
        provider: "real-debrid".to_string(),
        input: input.to_string(),
        filename: val
            .get("filename")
            .and_then(|v| v.as_str())
            .map(String::from),
        filesize: val.get("filesize").and_then(|v| v.as_u64()),
        status: "ready".to_string(),
        download_urls: dl,
        info_hash: None,
    })
}

async fn unrestrict_real_debrid_link(client: &Client, key: &str, link: &str) -> Result<String> {
    let resp = client
        .post("https://api.real-debrid.com/rest/1.0/unrestrict/link")
        .bearer_auth(key)
        .form(&[("link", link)])
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "real-debrid".to_string(),
            message: e.to_string(),
        })?;
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "real-debrid".to_string(),
        message: e.to_string(),
    })?;
    val.get("download")
        .and_then(|v| v.as_str())
        .map(String::from)
        .ok_or_else(|| LssError::Parse {
            source_name: "real-debrid".to_string(),
            message: "missing download URL".to_string(),
        })
}

async fn resolve_torbox(client: &Client, key: &str, input: &str) -> Result<DebridResolution> {
    let (endpoint, field_name) = if input.starts_with("magnet:") {
        (
            "https://api.torbox.app/v1/api/torrents/createtorrent",
            "magnet",
        )
    } else {
        (
            "https://api.torbox.app/v1/api/webdl/createwebdownload",
            "link",
        )
    };
    let resp = client
        .post(endpoint)
        .bearer_auth(key)
        .form(&[(field_name, input)])
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "torbox".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "torbox".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "torbox".to_string(),
        message: e.to_string(),
    })?;
    let status = val
        .get("detail")
        .and_then(|v| v.as_str())
        .unwrap_or("created")
        .to_string();
    Ok(DebridResolution {
        provider: "torbox".to_string(),
        input: input.to_string(),
        filename: val
            .pointer("/data/name")
            .and_then(|v| v.as_str())
            .map(String::from),
        filesize: None,
        status,
        download_urls: Vec::new(),
        info_hash: extract_info_hash(input),
    })
}

async fn resolve_alldebrid(client: &Client, key: &str, input: &str) -> Result<DebridResolution> {
    let (endpoint, param) = if input.starts_with("magnet:") {
        (
            "https://api.alldebrid.com/v4/magnet/upload?agent=local-studio-search",
            "magnets[]",
        )
    } else {
        (
            "https://api.alldebrid.com/v4/link/unlock?agent=local-studio-search",
            "link",
        )
    };
    let resp = client
        .post(endpoint)
        .bearer_auth(key)
        .form(&[(param, input)])
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "alldebrid".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "alldebrid".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "alldebrid".to_string(),
        message: e.to_string(),
    })?;
    let dl = val
        .pointer("/data/link")
        .and_then(|v| v.as_str())
        .map(|s| vec![s.to_string()])
        .unwrap_or_default();
    Ok(DebridResolution {
        provider: "alldebrid".to_string(),
        input: input.to_string(),
        filename: val
            .pointer("/data/filename")
            .and_then(|v| v.as_str())
            .map(String::from),
        filesize: val.pointer("/data/filesize").and_then(|v| v.as_u64()),
        status: val
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("ok")
            .to_string(),
        download_urls: dl,
        info_hash: extract_info_hash(input),
    })
}

async fn resolve_premiumize(client: &Client, key: &str, input: &str) -> Result<DebridResolution> {
    let resp = client
        .post("https://www.premiumize.me/api/transfer/directdl")
        .bearer_auth(key)
        .form(&[("src", input)])
        .send()
        .await
        .map_err(|e| LssError::Upstream {
            provider: "premiumize".to_string(),
            message: e.to_string(),
        })?;
    if !resp.status().is_success() {
        return Err(LssError::Upstream {
            provider: "premiumize".to_string(),
            message: format!("HTTP {}", resp.status()),
        });
    }
    let val: Value = resp.json().await.map_err(|e| LssError::Parse {
        source_name: "premiumize".to_string(),
        message: e.to_string(),
    })?;
    let mut urls = Vec::new();
    if let Some(loc) = val.get("location").and_then(|v| v.as_str()) {
        urls.push(loc.to_string());
    }
    if let Some(content) = val.get("content").and_then(|v| v.as_array()) {
        for item in content.iter().take(10) {
            if let Some(link) = item.get("link").and_then(|v| v.as_str()) {
                urls.push(link.to_string());
            }
        }
    }
    Ok(DebridResolution {
        provider: "premiumize".to_string(),
        input: input.to_string(),
        filename: val
            .get("filename")
            .and_then(|v| v.as_str())
            .map(String::from),
        filesize: val.get("filesize").and_then(|v| v.as_u64()),
        status: val
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("success")
            .to_string(),
        download_urls: urls,
        info_hash: extract_info_hash(input),
    })
}

pub fn extract_info_hash(input: &str) -> Option<String> {
    static HASH_RE: OnceLock<Regex> = OnceLock::new();
    let re = HASH_RE.get_or_init(|| Regex::new(r"(?i)(?:btih:|^)([a-f0-9]{40})(?:&|$)").unwrap());
    re.captures(input.trim())
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_btih_from_magnet_and_raw_hash() {
        let h = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(extract_info_hash(h).as_deref(), Some(h));
        let magnet = format!("magnet:?xt=urn:btih:{h}&dn=ArchiveRelease");
        assert_eq!(extract_info_hash(&magnet).as_deref(), Some(h));
        assert!(extract_info_hash("not-a-hash").is_none());
    }

    #[test]
    fn fails_closed_without_credentials() {
        let cfg = DebridConfig::default();
        assert!(choose_provider(None, &cfg).is_err());
    }
}
