use chrono::{DateTime, Utc};
use futures::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

use crate::config::{NetworkConfig, ProxyConfig};
use crate::error::{LssError, Result};
use crate::http::build_client;
use crate::security::redact_url_credentials;

/// Explicit state machine for proxy liveness and automatic quarantine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyState {
    Unverified,
    Healthy,
    Degraded,
    Quarantined,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyEntry {
    pub url: String,
    pub source: String,
    pub state: ProxyState,
    pub latency_ms: Option<u64>,
    pub successes: u32,
    pub failures: u32,
    pub last_checked: Option<DateTime<Utc>>,
}

impl ProxyEntry {
    pub fn new(url: String, source: &str) -> Self {
        Self {
            url,
            source: source.to_string(),
            state: ProxyState::Unverified,
            latency_ms: None,
            successes: 0,
            failures: 0,
            last_checked: None,
        }
    }

    /// Pure state transition on request/check outcome.
    pub fn record_outcome(&mut self, ok: bool, latency_ms: Option<u64>) {
        self.last_checked = Some(Utc::now());
        if ok {
            self.successes = self.successes.saturating_add(1);
            self.failures = 0;
            self.latency_ms = latency_ms;
            self.state = ProxyState::Healthy;
        } else {
            self.failures = self.failures.saturating_add(1);
            self.state = match self.failures {
                1 => ProxyState::Degraded,
                _ => ProxyState::Quarantined,
            };
        }
    }

    pub fn redacted_summary(&self) -> ProxySummary {
        ProxySummary {
            url: redact_url_credentials(&self.url),
            source: self.source.clone(),
            state: self.state,
            latency_ms: self.latency_ms,
            successes: self.successes,
            failures: self.failures,
            last_checked: self.last_checked,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxySummary {
    pub url: String,
    pub source: String,
    pub state: ProxyState,
    pub latency_ms: Option<u64>,
    pub successes: u32,
    pub failures: u32,
    pub last_checked: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyRefreshReport {
    pub harvested: usize,
    pub checked: usize,
    pub healthy: usize,
    pub quarantined: usize,
    pub elapsed_ms: u64,
    pub proxies: Vec<ProxySummary>,
}

/// Thread-safe proxy pool supporting round-robin and sticky-key selection (for X/Scweet accounts).
#[derive(Clone)]
pub struct ProxyPool {
    entries: Arc<RwLock<Vec<ProxyEntry>>>,
    cursor: Arc<AtomicUsize>,
    cfg: ProxyConfig,
    net: NetworkConfig,
}

impl ProxyPool {
    pub fn new(cfg: ProxyConfig, net: NetworkConfig) -> Self {
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        for raw in &cfg.static_proxies {
            if let Some(norm) = normalize_proxy_line(raw)
                && seen.insert(norm.clone())
            {
                let mut entry = ProxyEntry::new(norm, "static");
                entry.state = ProxyState::Healthy;
                entries.push(entry);
            }
        }
        Self {
            entries: Arc::new(RwLock::new(entries)),
            cursor: Arc::new(AtomicUsize::new(0)),
            cfg,
            net,
        }
    }

    pub fn cache_file(&self) -> PathBuf {
        self.cfg
            .cache_path
            .clone()
            .unwrap_or_else(|| crate::config::Config::default_cache_dir().join("proxies.json"))
    }

    /// Load cached verified proxies if present, merging with static proxies.
    pub async fn load_cache(&self) -> Result<usize> {
        let path = self.cache_file();
        if !path.exists() {
            return Ok(0);
        }
        let data = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| LssError::Io {
                path: path.display().to_string(),
                message: e.to_string(),
            })?;
        let cached: Vec<ProxyEntry> = serde_json::from_str(&data).map_err(|e| LssError::Parse {
            source_name: "proxy_cache".to_string(),
            message: e.to_string(),
        })?;

        let mut guard = self.entries.write().await;
        let mut seen: HashSet<String> = guard.iter().map(|p| p.url.clone()).collect();
        let mut added = 0usize;
        for entry in cached {
            if entry.state != ProxyState::Quarantined && seen.insert(entry.url.clone()) {
                guard.push(entry);
                added += 1;
            }
        }
        Ok(added)
    }

    pub async fn save_cache(&self) -> Result<()> {
        let path = self.cache_file();
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| LssError::Io {
                    path: parent.display().to_string(),
                    message: e.to_string(),
                })?;
        }
        let guard = self.entries.read().await;
        let json = serde_json::to_string_pretty(&*guard).map_err(|e| LssError::Parse {
            source_name: "proxy_cache".to_string(),
            message: e.to_string(),
        })?;
        tokio::fs::write(&path, json)
            .await
            .map_err(|e| LssError::Io {
                path: path.display().to_string(),
                message: e.to_string(),
            })
    }

    /// Harvest candidate proxies from configured free public sources, test in parallel, and cache healthy ones.
    pub async fn refresh_free_proxies(&self, max_candidates: usize) -> Result<ProxyRefreshReport> {
        let started = Instant::now();
        let client = build_client(&self.net, None)?;
        let mut candidates: Vec<ProxyEntry> = Vec::new();
        let mut seen = HashSet::new();

        // Keep static proxies first.
        for raw in &self.cfg.static_proxies {
            if let Some(norm) = normalize_proxy_line(raw)
                && seen.insert(norm.clone())
            {
                candidates.push(ProxyEntry::new(norm, "static"));
            }
        }

        // Fetch open free proxy lists concurrently.
        let sources = self.cfg.free_proxy_sources.clone();
        let fetches = stream::iter(sources)
            .map(|url| {
                let c = client.clone();
                async move {
                    let resp = c.get(&url).timeout(Duration::from_secs(10)).send().await;
                    match resp {
                        Ok(r) if r.status().is_success() => r.text().await.ok().map(|t| (url, t)),
                        _ => None,
                    }
                }
            })
            .buffer_unordered(4)
            .collect::<Vec<_>>()
            .await;

        for item in fetches.into_iter().flatten() {
            let (source_url, body) = item;
            for line in parse_proxy_list(&body) {
                if candidates.len() >= max_candidates {
                    break;
                }
                if seen.insert(line.clone()) {
                    candidates.push(ProxyEntry::new(line, &source_url));
                }
            }
        }

        let harvested = candidates.len();
        let check_url = self.cfg.check_url.clone();
        let timeout = Duration::from_millis(self.cfg.check_timeout_ms.max(500));
        let concurrency = self.cfg.check_concurrency.clamp(1, 64);

        let checked_entries: Vec<ProxyEntry> = stream::iter(candidates)
            .map(|mut entry| {
                let check_url = check_url.clone();
                let mut net = self.net.clone();
                net.timeout_secs = timeout.as_secs().max(2);
                async move {
                    let t0 = Instant::now();
                    let ok = match build_client(&net, Some(&entry.url)) {
                        Ok(pc) => matches!(
                            pc.get(&check_url).timeout(timeout).send().await,
                            Ok(r) if r.status().is_success()
                        ),
                        Err(_) => false,
                    };
                    entry.record_outcome(ok, ok.then(|| t0.elapsed().as_millis() as u64));
                    entry
                }
            })
            .buffer_unordered(concurrency)
            .collect()
            .await;

        let mut healthy_entries: Vec<ProxyEntry> = checked_entries
            .iter()
            .filter(|e| e.state == ProxyState::Healthy)
            .cloned()
            .collect();
        healthy_entries.sort_by_key(|e| e.latency_ms.unwrap_or(u64::MAX));

        let quarantined = checked_entries
            .iter()
            .filter(|e| e.state != ProxyState::Healthy)
            .count();

        {
            let mut guard = self.entries.write().await;
            *guard = healthy_entries.clone();
        }
        let _ = self.save_cache().await;

        Ok(ProxyRefreshReport {
            harvested,
            checked: checked_entries.len(),
            healthy: healthy_entries.len(),
            quarantined,
            elapsed_ms: started.elapsed().as_millis() as u64,
            proxies: healthy_entries
                .iter()
                .map(ProxyEntry::redacted_summary)
                .collect(),
        })
    }

    /// Pick next healthy proxy (round-robin), or sticky proxy for a given key (e.g. X account label).
    pub async fn pick(&self, sticky_key: Option<&str>) -> Option<String> {
        let guard = self.entries.read().await;
        let usable: Vec<&ProxyEntry> = guard
            .iter()
            .filter(|e| matches!(e.state, ProxyState::Healthy | ProxyState::Degraded))
            .collect();
        if usable.is_empty() {
            return None;
        }
        let idx = if let Some(key) = sticky_key {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            key.hash(&mut hasher);
            (hasher.finish() as usize) % usable.len()
        } else {
            self.cursor.fetch_add(1, Ordering::Relaxed) % usable.len()
        };
        Some(usable[idx].url.clone())
    }

    pub async fn report(&self, proxy_url: &str, ok: bool, latency_ms: Option<u64>) {
        let mut guard = self.entries.write().await;
        if let Some(entry) = guard.iter_mut().find(|e| e.url == proxy_url) {
            entry.record_outcome(ok, latency_ms);
        }
    }

    pub async fn list(&self) -> Vec<ProxySummary> {
        let guard = self.entries.read().await;
        guard.iter().map(ProxyEntry::redacted_summary).collect()
    }
}

/// Normalize a raw proxy string (supports `host:port`, `http://...`, `https://...`, `socks5://...`).
pub fn normalize_proxy_line(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let parsed = url::Url::parse(&candidate).ok()?;
    match parsed.scheme() {
        "http" | "https" | "socks5" | "socks5h" => {}
        _ => return None,
    }
    parsed.host_str()?;
    parsed.port()?;
    Some(candidate)
}

/// Parse newline-delimited `ip:port` or URL lists from public free proxy feeds.
pub fn parse_proxy_list(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in body.lines() {
        // Take first whitespace-separated token in case feed has trailing metadata.
        let token = line.split_whitespace().next().unwrap_or("");
        if let Some(norm) = normalize_proxy_line(token)
            && seen.insert(norm.clone())
        {
            out.push(norm);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_state_machine_transitions() {
        let mut p = ProxyEntry::new("http://1.2.3.4:8080".into(), "free");
        assert_eq!(p.state, ProxyState::Unverified);
        p.record_outcome(true, Some(120));
        assert_eq!(p.state, ProxyState::Healthy);
        p.record_outcome(false, None);
        assert_eq!(p.state, ProxyState::Degraded);
        p.record_outcome(false, None);
        assert_eq!(p.state, ProxyState::Quarantined);
        p.record_outcome(true, Some(90));
        assert_eq!(p.state, ProxyState::Healthy);
        assert_eq!(p.failures, 0);
    }

    #[test]
    fn parses_mixed_proxy_lists() {
        let raw = "# comment\n198.51.100.1:8080\nsocks5://198.51.100.2:1080\nnot-a-proxy\n198.51.100.1:8080\n";
        let list = parse_proxy_list(raw);
        assert_eq!(
            list,
            vec![
                "http://198.51.100.1:8080".to_string(),
                "socks5://198.51.100.2:1080".to_string(),
            ]
        );
    }
}
