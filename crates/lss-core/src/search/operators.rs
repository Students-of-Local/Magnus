use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use url::Url;

use crate::types::SearchHit;

/// Parsed search operators extracted from a user query plus explicit CLI/API filters.
/// Supports SearXNG/Google-style `site:domain.com`, `-site:domain.com`, `filetype:pdf`, `ext:epub`, `intitle:word`, `intitle:"exact phrase"`.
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
        let mut titles = Vec::new();
        let mut words = raw.split_whitespace();

        while let Some(token) = words.next() {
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
            } else if lower.starts_with("intitle:") {
                let value = title_value(&token["intitle:".len()..], &mut words);
                if !value.is_empty() {
                    titles.push(value);
                }
            } else {
                clean_parts.push(token);
            }
        }

        // Preserve the existing query for mixed single-word filters. Supply whole
        // phrases to structured APIs instead of leaking everything after word one.
        let mut clean_query = clean_parts.join(" ");
        for title in &titles {
            if clean_parts.is_empty() || title.contains(' ') {
                if !clean_query.is_empty() {
                    clean_query.push(' ');
                }
                clean_query.push_str(title);
            }
        }
        if clean_query.is_empty() {
            clean_query = raw.trim().to_string();
        }
        let intitle_terms = titles.into_iter().map(|t| t.to_lowercase()).collect();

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
        if !self.include_domains.is_empty() || !self.exclude_domains.is_empty() {
            let url = Url::parse(&hit.url).ok();
            let host = url
                .as_ref()
                .and_then(Url::host_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if (!self.include_domains.is_empty()
                && !self
                    .include_domains
                    .iter()
                    .any(|d| domain_matches(&host, d)))
                || self
                    .exclude_domains
                    .iter()
                    .any(|d| domain_matches(&host, d))
            {
                return false;
            }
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
            let mut title_lower = hit.title.to_lowercase();
            if self.intitle_terms.iter().any(|t| t.contains(' ')) {
                // Match the whitespace folding performed by split_whitespace in parse.
                title_lower = title_lower.split_whitespace().collect::<Vec<_>>().join(" ");
            }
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

/// Commit lookahead only at a closing quote, so a malformed phrase cannot
/// consume later site exclusions or other filters.
fn title_value(term: &str, words: &mut std::str::SplitWhitespace<'_>) -> String {
    let Some(quote @ ('"' | '\'')) = term.chars().next() else {
        return term.trim_matches(['"', '\'']).to_owned();
    };
    let first = &term[1..];
    if let Some(single) = first.strip_suffix(quote) {
        return single.to_owned();
    }
    let mut phrase = first.to_owned();
    let mut rest = words.clone();
    for word in rest.by_ref() {
        // A new quoted value marks a malformed phrase. A closing quote
        // after punctuation or literal operator text still belongs to us.
        let opens_quote = |s: &str| s.len() > 1 && s.starts_with(quote);
        if opens_quote(word)
            || word.split_once(':').is_some_and(|(name, value)| {
                opens_quote(value)
                    && matches!(
                        name.to_ascii_lowercase().as_str(),
                        "site" | "-site" | "filetype" | "ext" | "intitle"
                    )
            })
        {
            break;
        }
        if !phrase.is_empty() {
            phrase.push(' ');
        }
        if let Some(last) = word.strip_suffix(quote) {
            phrase.push_str(last);
            *words = rest;
            return phrase.trim_end().to_owned();
        }
        phrase.push_str(word);
    }
    first.to_owned()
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
    fn quoted_titles_require_the_whole_phrase_and_preserve_neighboring_filters() {
        let pq = ParsedQuery::parse(
            r#"survey INTITLE:"Machine Learning" site:example.org intitle:'case study' filetype:pdf"#,
            &[],
            &[],
            None,
        );
        assert_eq!(pq.intitle_terms, ["machine learning", "case study"]);
        assert_eq!(pq.clean_query, "survey Machine Learning case study");
        for (title, expected) in [
            ("A Machine Learning case study", true),
            ("Case study of MACHINE LEARNING", true),
            ("Machine translation case study", false),
            ("Learning machine case study", false),
            ("Machine learning case law", false),
            ("Machine assisted learning case study", false),
        ] {
            assert_eq!(
                pq.matches_hit(&sample_hit("https://example.org/paper.pdf", title)),
                expected,
                "{title}"
            );
        }
        for wrong_url in [
            "https://example.org/paper.html",
            "https://other.org/paper.pdf",
        ] {
            assert!(!pq.matches_hit(&sample_hit(wrong_url, "Machine Learning case study")));
        }
    }

    #[test]
    fn title_only_queries_send_searchable_text_to_structured_sources() {
        for (input, expected) in [
            (r#"intitle:"New York" -site:example.org"#, "New York"),
            ("intitle:Rust site:example.org", "Rust"),
            ("intitle:Rust intitle:Guide", "Rust Guide"),
            ("hello intitle:Rust", "hello"),
            ("site:example.org", "site:example.org"),
            (
                r#"ordinary "quoted text" here"#,
                r#"ordinary "quoted text" here"#,
            ),
        ] {
            assert_eq!(
                ParsedQuery::parse(input, &[], &[], None).clean_query,
                expected
            );
        }
    }

    #[test]
    fn quoted_titles_support_apostrophes_and_unicode() {
        let q = ParsedQuery::parse(
            r#"intitle:'École  d’art' intitle:"Children's Books""#,
            &[],
            &[],
            None,
        );
        assert_eq!(q.clean_query, "École d’art Children's Books");
        assert!(q.matches_hit(&sample_hit(
            "https://example.org",
            "Children's books and ÉCOLE d’art"
        )));
        assert!(!q.matches_hit(&sample_hit(
            "https://example.org",
            "Children's music at École d’art"
        )));
    }

    #[test]
    fn quoted_titles_normalize_whitespace_on_both_sides() {
        let q = ParsedQuery::parse(r#"intitle:"New  York""#, &[], &[], None);
        for title in [
            "New  York",
            "New\tYork",
            "New\u{a0}York",
            "A New York guide",
        ] {
            assert!(q.matches_hit(&sample_hit("https://example.org", title)));
        }
        assert!(!q.matches_hit(&sample_hit("https://example.org", "New in York")));
    }

    #[test]
    fn quoted_titles_can_contain_literal_operator_text() {
        let q = ParsedQuery::parse(
            r#"intitle:"Using intitle:Rust effectively""#,
            &[],
            &[],
            None,
        );
        assert_eq!(q.clean_query, "Using intitle:Rust effectively");
        assert_eq!(q.intitle_terms, ["using intitle:rust effectively"]);
        assert!(!q.matches_hit(&sample_hit("https://example.org", "Using Rust")));
    }

    #[test]
    fn domain_filters_still_apply_alone_and_before_title_matching() {
        for (query, expected) in [
            ("intitle:paper", true),
            ("intitle:paper -site:example.org", false),
            ("intitle:paper site:example.org", true),
            ("site:other.org", false),
            ("-site:other.org", true),
        ] {
            let q = ParsedQuery::parse(query, &[], &[], None);
            assert_eq!(
                q.matches_hit(&sample_hit("https://Sub.Example.org/file", "Paper")),
                expected
            );
        }
    }

    #[test]
    fn punctuation_before_a_closing_quote_is_literal() {
        let q = ParsedQuery::parse(r#"intitle:"Chapter One:""#, &[], &[], None);
        assert_eq!(q.intitle_terms, ["chapter one:"]);
        assert_eq!(q.clean_query, "Chapter One:");
        assert!(!q.matches_hit(&sample_hit("https://example.org", "Chapter Two")));
    }

    #[test]
    fn unclosed_title_quotes_do_not_swallow_other_filters() {
        let q = ParsedQuery::parse(
            r#"intitle:"open words -site:example.org "exact phrase""#,
            &[],
            &[],
            None,
        );
        assert_eq!(q.intitle_terms, ["open"]);
        assert_eq!(q.clean_query, r#"words "exact phrase""#);
        assert_eq!(q.exclude_domains, ["example.org"]);
        let q = ParsedQuery::parse(r#"intitle:"open words -site:example.org"#, &[], &[], None);
        assert_eq!(q.intitle_terms, ["open"]);
        assert_eq!(q.clean_query, "words");
        assert_eq!(q.exclude_domains, ["example.org"]);
        let q = ParsedQuery::parse(r#"intitle:"open words -site:"example.org""#, &[], &[], None);
        assert_eq!(q.intitle_terms, ["open"]);
        assert_eq!(q.clean_query, "words");
        assert_eq!(q.exclude_domains, ["example.org"]);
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
