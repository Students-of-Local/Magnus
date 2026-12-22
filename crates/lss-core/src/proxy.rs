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

// Keep eligibility and rows under one lock. Rebuild only when membership
// changes, never on the per-request read path.
struct Entries {
    rows: Vec<ProxyEntry>,
    usable: Vec<usize>,
}

fn eligible(entry: &ProxyEntry) -> bool {
    matches!(entry.state, ProxyState::Healthy | ProxyState::Degraded)
}

impl Entries {
    fn new(rows: Vec<ProxyEntry>) -> Self {
        let mut entries = Self {
            rows,
            usable: Vec::new(),
        };
        entries.reindex();
        entries
    }

    fn reindex(&mut self) {
        self.usable.clear();
        self.usable.extend(
            self.rows
                .iter()
                .enumerate()
                .filter_map(|(i, row)| eligible(row).then_some(i)),
        );
    }
}

/// Thread-safe proxy pool supporting round-robin and sticky-key selection.
#[derive(Clone)]
pub struct ProxyPool {
    entries: Arc<RwLock<Entries>>,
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
            entries: Arc::new(RwLock::new(Entries::new(entries))),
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
        Ok(self.merge_cache(false).await?.unwrap_or(0))
    }

    async fn merge_cache(&self, inventory: bool) -> Result<Option<usize>> {
        let path = self.cache_file();
        let data = match tokio::fs::read_to_string(&path).await {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            result => result.map_err(|e| LssError::Io {
                path: path.display().to_string(),
                message: e.to_string(),
            })?,
        };
        let cached: Vec<ProxyEntry> = serde_json::from_str(&data).map_err(|e| LssError::Parse {
            source_name: "proxy_cache".to_string(),
            message: e.to_string(),
        })?;

        let mut guard = self.entries.write().await;
        let mut seen: std::collections::HashMap<_, _> = guard
            .rows
            .iter()
            .enumerate()
            .map(|(i, p)| (p.url.clone(), i))
            .collect();
        let configured = guard.rows.len();
        for entry in cached {
            if entry.state == ProxyState::Quarantined {
                continue;
            }
            if let Some(&index) = seen.get(&entry.url) {
                // Copy only historical timing into this disposable report pool.
                // Static configuration still controls both membership and state.
                if inventory
                    && index < configured
                    && eligible(&entry)
                    && entry.latency_ms.is_some_and(|t| t > 0)
                {
                    guard.rows[index]
                        .latency_ms
                        .get_or_insert(entry.latency_ms.unwrap());
                }
                continue;
            }
            seen.insert(entry.url.clone(), guard.rows.len());
            guard.rows.push(entry);
        }
        guard.reindex();
        Ok(Some(guard.rows.len() - configured))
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
        let json = serde_json::to_string_pretty(&guard.rows).map_err(|e| LssError::Parse {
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
            *guard = Entries::new(healthy_entries.clone());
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
        let usable = &guard.usable;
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
        Some(guard.rows[usable[idx]].url.clone())
    }

    pub async fn report(&self, proxy_url: &str, ok: bool, latency_ms: Option<u64>) {
        let mut guard = self.entries.write().await;
        if let Some(entry) = guard.rows.iter_mut().find(|e| e.url == proxy_url) {
            let was = eligible(entry);
            entry.record_outcome(ok, latency_ms);
            if was != eligible(entry) {
                guard.reindex();
            }
        }
    }

    /// Offline counts for a fresh pool. Never expose provider-controlled labels
    /// or endpoint strings, even on a malformed cache.
    pub async fn routes(cfg: ProxyConfig, net: NetworkConfig) -> serde_json::Value {
        let private = net.private_mode;
        let pool = Self::new(cfg, net);
        let configured = pool.entries.read().await.rows.len();
        let status = match pool.merge_cache(true).await {
            Ok(None) => "missing",
            Ok(Some(_)) => "loaded",
            Err(_) => "unavailable",
        };
        let entries = pool.entries.read().await;
        let mut timings: Vec<_> = entries
            .usable
            .iter()
            .filter_map(|&i| entries.rows[i].latency_ms.filter(|&v| v > 0))
            .collect();
        timings.sort_unstable();
        let n = timings.len();
        let median = (n > 0).then(|| (timings[(n - 1) / 2] as f64 + timings[n / 2] as f64) / 2.);
        let degraded = entries
            .rows
            .iter()
            .filter(|e| e.state == ProxyState::Degraded)
            .count();
        serde_json::json!({
            "offline":true, "private_requested":private, "cache":status,
            "configured":configured, "cached_eligible":entries.usable.len()-configured,
            "healthy":entries.usable.len()-degraded, "degraded":degraded,
            "historical_latency_ms":{"samples":n,"min":timings.first(),"median":median},
            "verified_now":false, "system_vpn_or_tunnel":"unknown", "tor":"unprobed",
            "web":{"proxy":"optional","private":"required_route_or_error","proxy_only_may_fall_back_direct":true},
            "x_keyword":{"access":"official_authorization_required","private":"required_route_or_error"},
            "youtube_metadata":{"direct_only":true,"proxy_or_private":"unsupported"}
        })
    }

    pub async fn list(&self) -> Vec<ProxySummary> {
        let guard = self.entries.read().await;
        guard
            .rows
            .iter()
            .map(ProxyEntry::redacted_summary)
            .collect()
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

    #[tokio::test]
    async fn inventory_counts_by_origin_without_returning_cache_text() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("private-path");
        let mut cfg = ProxyConfig {
            cache_path: Some(path.clone()),
            ..Default::default()
        };
        let blank = ProxyPool::routes(cfg.clone(), NetworkConfig::default()).await;
        assert_eq!(blank["cache"], "missing");
        assert!(blank["historical_latency_ms"]["median"].is_null());
        cfg.static_proxies = vec![
            "private-host:8001".into(),
            "private-host:8001".into(),
            "invalid".into(),
        ];
        std::fs::write(&path, b"private-fragment").unwrap();
        let bad = ProxyPool::routes(cfg.clone(), NetworkConfig::default()).await;
        assert_eq!(bad["cache"], "unavailable");
        assert!(!bad.to_string().contains("private-"));
        let mut rows = Vec::new();
        for (i, (state, latency)) in [
            (ProxyState::Healthy, Some(7)),
            (ProxyState::Degraded, Some(10)),
            (ProxyState::Unverified, Some(9)),
            (ProxyState::Quarantined, Some(50)),
            (ProxyState::Healthy, Some(0)),
        ]
        .into_iter()
        .enumerate()
        {
            let mut e = ProxyEntry::new(format!("http://private-{i}:8001"), "static");
            e.state = state;
            e.latency_ms = latency;
            rows.push(e);
        }
        std::fs::write(&path, serde_json::to_vec(&rows).unwrap()).unwrap();
        let r = ProxyPool::routes(cfg.clone(), NetworkConfig::default()).await;
        assert_eq!(r["configured"], 1);
        assert_eq!(r["cached_eligible"], 3);
        assert_eq!(r["degraded"], 1);
        assert_eq!(r["healthy"], 3);
        assert_eq!(
            r["historical_latency_ms"],
            serde_json::json!({"samples":2,"min":7,"median":8.5})
        );
        let mut observed = ProxyEntry::new("http://private-host:8001".into(), "not-static");
        observed.record_outcome(true, Some(25));
        std::fs::write(
            &path,
            serde_json::to_vec(&[observed.clone(), observed]).unwrap(),
        )
        .unwrap();
        let duplicate = ProxyPool::routes(cfg, NetworkConfig::default()).await;
        assert_eq!(duplicate["cached_eligible"], 0);
        assert_eq!(
            duplicate["historical_latency_ms"],
            serde_json::json!({"samples":1,"min":25,"median":25.0})
        );
        assert_eq!(r["web"]["proxy_only_may_fall_back_direct"], true);
        assert_eq!(r["web"]["private"], "required_route_or_error");
        assert_eq!(r["youtube_metadata"]["direct_only"], true);
        assert_eq!(r["x_keyword"]["access"], "official_authorization_required");
        assert!(r.to_string().len() < 1024 && !r.to_string().contains("private-"));
    }

    #[tokio::test]
    async fn indexed_choices_match_filtered_order_after_state_changes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("pool");
        let pending = ProxyEntry::new("http://not-ready:8001".into(), "cached");
        std::fs::write(&path, serde_json::to_vec(&[pending]).unwrap()).unwrap();
        let cfg = ProxyConfig {
            cache_path: Some(path),
            static_proxies: (1..=10).map(|n| format!("http://route-{n}:8001")).collect(),
            ..Default::default()
        };
        let pool = ProxyPool::new(cfg, NetworkConfig::default());
        assert_eq!(pool.load_cache().await.unwrap(), 1);
        let mut cursor = 0;
        for ok in [false, false, true] {
            for i in 1..=10 {
                pool.report(&format!("http://route-{i}:8001"), ok, None)
                    .await;
                let choices: Vec<_> = pool
                    .entries
                    .read()
                    .await
                    .rows
                    .iter()
                    .filter(|e| matches!(e.state, ProxyState::Healthy | ProxyState::Degraded))
                    .map(|e| e.url.clone())
                    .collect();
                for key in [None, Some("first"), Some("second"), None] {
                    let expected = if choices.is_empty() {
                        None
                    } else {
                        let index = if let Some(k) = key {
                            let mut h = std::collections::hash_map::DefaultHasher::new();
                            k.hash(&mut h);
                            h.finish() as usize
                        } else {
                            cursor += 1;
                            cursor - 1
                        };
                        Some(choices[index % choices.len()].clone())
                    };
                    assert_eq!(pool.pick(key).await, expected);
                }
            }
        }
    }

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
