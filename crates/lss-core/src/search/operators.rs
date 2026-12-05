use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use url::Url;

use crate::types::SearchHit;

/// Parsed search operators extracted from a user query plus explicit CLI/API filters.
/// Supports SearXNG/Google-style `site:domain.com`, `-site:domain.com`, `filetype:pdf`, `ext:epub`, `intitle:word`.
#[derive(Debug, Clone, Default)]
pub struct ParsedQuery {
    /// Query stripped of operator directives for APIs that do not parse Google syntax (OpenAlex, Wikipedia, HN, etc.).
    pub clean_query: String,
    pub include_domains: Vec<String>,
    pub exclude_domains: Vec<String>,
    pub filetype: Option<String>,
    pub intitle_terms: Vec<String>,
}

impl ParsedQuery {
    pub fn parse(
        raw: &str,
        extra_include: &[String],
        extra_exclude: &[String],
        extra_filetype: Option<&str>,
    ) -> Self {
        let mut clean_parts = Vec::new();
        let mut include_domains: Vec<String> = extra_include
            .iter()
            .map(|d| normalize_domain(d))
            .filter(|d| !d.is_empty())
            .collect();
        let mut exclude_domains: Vec<String> = extra_exclude
            .iter()
            .map(|d| normalize_domain(d))
            .filter(|d| !d.is_empty())
            .collect();
        let mut filetype = extra_filetype
            .map(|f| f.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|f| !f.is_empty());
        let mut intitle_terms = Vec::new();

        for token in raw.split_whitespace() {
            let lower = token.to_ascii_lowercase();
            if let Some(dom) = lower.strip_prefix("site:") {
                let d = normalize_domain(dom);
                if !d.is_empty() && !include_domains.contains(&d) {
                    include_domains.push(d);
                }
            } else if let Some(dom) = lower.strip_prefix("-site:") {
                let d = normalize_domain(dom);
                if !d.is_empty() && !exclude_domains.contains(&d) {
                    exclude_domains.push(d);
                }
            } else if let Some(ft) = lower
                .strip_prefix("filetype:")
                .or_else(|| lower.strip_prefix("ext:"))
            {
                let f = ft.trim_matches(['.', '"', '\'']).to_string();
                if !f.is_empty() {
                    filetype = Some(f);
                }
            } else if let Some(term) = lower.strip_prefix("intitle:") {
                let t = term.trim_matches(['"', '\'']).to_string();
                if !t.is_empty() {
                    intitle_terms.push(t);
                }
            } else {
                clean_parts.push(token);
            }
        }

        let clean_query = if clean_parts.is_empty() {
            raw.trim().to_string()
        } else {
            clean_parts.join(" ")
        };

        Self {
            clean_query,
            include_domains,
            exclude_domains,
            filetype,
            intitle_terms,
        }
    }

    pub fn has_filters(&self) -> bool {
        !self.include_domains.is_empty()
            || !self.exclude_domains.is_empty()
            || self.filetype.is_some()
            || !self.intitle_terms.is_empty()
    }

    /// Deterministically enforce domain, filetype, and intitle constraints post-RRF
    /// so every single engine honors them uniformly.
    pub fn matches_hit(&self, hit: &SearchHit) -> bool {
        let host = Url::parse(&hit.url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
            .unwrap_or_default();

        if !self.include_domains.is_empty()
            && !self
                .include_domains
                .iter()
                .any(|d| domain_matches(&host, d))
        {
            return false;
        }

        if self
            .exclude_domains
            .iter()
            .any(|d| domain_matches(&host, d))
        {
            return false;
        }

        if let Some(ft) = self.filetype.as_deref() {
            let url_lower = hit.url.to_ascii_lowercase();
            let title_lower = hit.title.to_ascii_lowercase();
            let dot_ext = format!(".{ft}");
            let path_ext = format!("/{ft}/");
            let meta_has_ft = hit
                .meta
                .values()
                .filter_map(|v| v.as_str())
                .any(|s| s.to_ascii_lowercase().contains(&dot_ext));
            if !url_lower.contains(&dot_ext)
                && !url_lower.contains(&path_ext)
                && !title_lower.contains(&format!("[{ft}]"))
                && !meta_has_ft
            {
                return false;
            }
        }

        if !self.intitle_terms.is_empty() {
            let title_lower = hit.title.to_ascii_lowercase();
            if !self
                .intitle_terms
                .iter()
                .all(|t| title_lower.contains(t.as_str()))
            {
                return false;
            }
        }

        true
    }
}

fn normalize_domain(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_matches(['"', '\''])
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.");
    trimmed.split('/').next().unwrap_or("").to_ascii_lowercase()
}

fn domain_matches(host: &str, filter: &str) -> bool {
    let h = host.trim_start_matches("www.");
    h == filter || h.ends_with(&format!(".{filter}"))
}

/// Adaptive per-engine circuit breaker (inspired by SearXNG engine suspension, zero external infra).
/// If an upstream source fails 3 consecutive times, temporarily suspends it for 60 seconds so
/// throttled/down engines never add tail latency to fan-out searches.
#[derive(Debug, Clone)]
struct CircuitEntry {
    consecutive_failures: u32,
    suspended_until: Option<Instant>,
}

fn circuit_table() -> &'static Mutex<HashMap<String, CircuitEntry>> {
    static TABLE: OnceLock<Mutex<HashMap<String, CircuitEntry>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn is_engine_suspended(engine: &str) -> bool {
    if let Ok(mut guard) = circuit_table().lock()
        && let Some(entry) = guard.get_mut(engine)
        && let Some(until) = entry.suspended_until
    {
        if Instant::now() < until {
            return true;
        }
        // Cooldown expired: allow a half-open probe.
        entry.suspended_until = None;
        entry.consecutive_failures = 1;
    }
    false
}

pub fn record_engine_outcome(engine: &str, ok: bool) {
    if let Ok(mut guard) = circuit_table().lock() {
        let entry = guard
            .entry(engine.to_string())
            .or_insert_with(|| CircuitEntry {
                consecutive_failures: 0,
                suspended_until: None,
            });
        if ok {
            entry.consecutive_failures = 0;
            entry.suspended_until = None;
        } else {
            entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
            if entry.consecutive_failures >= 3 {
                entry.suspended_until = Some(Instant::now() + Duration::from_secs(60));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn sample_hit(url: &str, title: &str) -> SearchHit {
        SearchHit {
            title: title.to_string(),
            url: url.to_string(),
            snippet: String::new(),
            source: "test".to_string(),
            category: "web".to_string(),
            published_at: None,
            author: None,
            score: 1.0,
            decisions: BTreeMap::new(),
            meta: BTreeMap::new(),
        }
    }

    #[test]
    fn parses_operators_and_enforces_domain_filetype_intitle_filters() {
        let pq = ParsedQuery::parse(
            "transformer attention site:arxiv.org -site:medium.com filetype:pdf intitle:attention",
            &[],
            &[],
            None,
        );
        assert_eq!(pq.clean_query, "transformer attention");
        assert_eq!(pq.include_domains, vec!["arxiv.org"]);
        assert_eq!(pq.exclude_domains, vec!["medium.com"]);
        assert_eq!(pq.filetype.as_deref(), Some("pdf"));
        assert_eq!(pq.intitle_terms, vec!["attention"]);

        assert!(pq.matches_hit(&sample_hit(
            "https://arxiv.org/pdf/1706.03762.pdf",
            "Attention Is All You Need"
        )));
        assert!(!pq.matches_hit(&sample_hit(
            "https://medium.com/post.pdf",
            "Attention Is All You Need"
        )));
        assert!(!pq.matches_hit(&sample_hit(
            "https://arxiv.org/abs/1706.03762",
            "Attention Is All You Need"
        )));
    }

    #[test]
    fn circuit_breaker_suspends_after_three_failures_and_resets_on_success() {
        let eng = "unit_test_flaky_engine";
        assert!(!is_engine_suspended(eng));
        record_engine_outcome(eng, false);
        record_engine_outcome(eng, false);
        assert!(!is_engine_suspended(eng));
        record_engine_outcome(eng, false);
        assert!(is_engine_suspended(eng));
        record_engine_outcome(eng, true);
        assert!(!is_engine_suspended(eng));
    }
}
