//! Auditable observations about the selected text. No knowledge of which account is true.
use super::{CitedPassage, sanitize_external_text, visible_prose};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    sync::LazyLock,
};
use url::Url;

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    #[default]
    Unknown,
    Page,
    Archive,
    SearchSnippet,
}

impl Origin {
    pub(super) fn from_read(page: &crate::types::ScrapeResult) -> Self {
        if page.used_archive_fallback {
            Self::Archive
        } else {
            Self::Page
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Difference {
    Number,
    Negation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Comparison {
    pub citations: [usize; 2],
    pub difference: Difference,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceCheck {
    pub failed_searches: usize,
    pub failed_reads: usize,
    pub cited_page_hosts: usize,
    pub snippet_only: bool,
    pub comparisons: Vec<Comparison>,
    pub comparisons_truncated: bool,
}

pub(super) struct CandidatePassage {
    pub origin: Origin,
    pub title: String,
    pub url: String,
    pub source: String,
    pub text: String,
    pub warnings: Vec<String>,
}

pub(super) fn rank(query: &str, docs: &[&str]) -> Vec<(usize, f64)> {
    // Copies share corpus statistics. Keep each candidate available for host selection.
    let mut unique = Vec::new();
    let mut copies = HashMap::new();
    for (i, &text) in docs.iter().enumerate() {
        copies
            .entry(text)
            .or_insert_with(|| {
                unique.push(text);
                Vec::new()
            })
            .push(i);
    }
    let mut scores = vec![0.0; docs.len()];
    for (group, score) in super::rank_passages_bm25(query, &unique) {
        for &i in &copies[unique[group]] {
            scores[i] = score;
        }
    }
    let mut ranked: Vec<_> = scores
        .into_iter()
        .enumerate()
        .filter(|(_, s)| *s > 0.0)
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    ranked
}

pub(super) fn excerpt(text: &str) -> String {
    let clean = sanitize_external_text(text, 20_000);
    if clean.chars().nth(700).is_none() {
        return clean;
    }
    let plain = super::inline_links(&clean, 0);
    let size = plain.chars().count();
    if size <= 700 {
        return super::inline_links(&clean, 700 - size).into_owned();
    }
    let end = plain.char_indices().nth(699).unwrap().0;
    let boundary = plain[..end].rfind(char::is_whitespace).unwrap_or(end);
    format!("{}…", &plain[..boundary])
}

// Preserve rank within each pass. A repeated excerpt cannot use up a host's first slot.
pub(super) fn select(
    pool: &[CandidatePassage],
    ranked: &[(usize, f64)],
    limit: usize,
) -> Vec<(usize, f64, String)> {
    let mut chosen = vec![];
    let mut counts = HashMap::new();
    let mut seen = HashSet::new();
    let mut hosts = HashSet::new();
    for (snippet, first) in [(false, true), (false, false), (true, true), (true, false)] {
        for &(idx, score) in ranked {
            let c = &pool[idx];
            if (c.origin == Origin::SearchSnippet) != snippet {
                continue;
            }
            let count = counts.entry(c.url.as_str()).or_insert(0);
            if *count >= 2 {
                continue;
            }
            let key = (snippet, host(&c.url));
            if first && hosts.contains(&key) {
                continue;
            }
            let passage = excerpt(&c.text);
            let text = visible_prose(&passage);
            if text.is_empty() || !seen.insert(text) {
                continue;
            }
            hosts.insert(key);
            *count += 1;
            chosen.push((idx, score, passage));
            if chosen.len() == limit {
                return chosen;
            }
        }
    }
    chosen
}

fn host(raw: &str) -> Option<String> {
    let u = Url::parse(raw).ok()?;
    let host = u.host_str()?.trim_end_matches('.');
    Some(host.strip_prefix("www.").unwrap_or(host).to_owned())
}

fn tokens(text: &str) -> Vec<&str> {
    static PARTS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[+−-]?[0-9]+(?:[.,][0-9]+)*|[\p{L}\p{M}_]+|[^\s]").unwrap());
    PARTS.find_iter(text).map(|m| m.as_str()).collect()
}

fn difference(a: &[&str], b: &[&str]) -> Option<Difference> {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let i = short.iter().zip(long).position(|(x, y)| x != y)?;
    if !short
        .iter()
        .any(|word| word.chars().any(char::is_alphabetic))
    {
        return None;
    }
    if a.len() == b.len() {
        let number = |s: &str| s.as_bytes().last().is_some_and(u8::is_ascii_digit);
        return (number(a[i]) && number(b[i]) && a[i + 1..] == b[i + 1..])
            .then_some(Difference::Number);
    }
    (i > 0
        && long[i].eq_ignore_ascii_case("not")
        && matches!(
            short[i - 1].to_ascii_lowercase().as_str(),
            "is" | "are"
                | "was"
                | "were"
                | "do"
                | "does"
                | "did"
                | "can"
                | "will"
                | "shall"
                | "could"
                | "would"
                | "should"
                | "must"
                | "might"
                | "may"
                | "has"
                | "have"
                | "had"
        )
        && short[i..] == long[i + 1..])
        .then_some(Difference::Negation)
}

pub(super) fn check(
    rows: &[CitedPassage],
    failed_searches: usize,
    failed_reads: usize,
) -> EvidenceCheck {
    let pages = rows
        .iter()
        .filter(|c| matches!(c.origin, Origin::Page | Origin::Archive));
    let mut check = EvidenceCheck {
        failed_searches,
        failed_reads,
        cited_page_hosts: pages
            .filter_map(|c| host(&c.url))
            .collect::<HashSet<_>>()
            .len(),
        snippet_only: !rows.is_empty() && rows.iter().all(|c| c.origin == Origin::SearchSnippet),
        comparisons: vec![],
        comparisons_truncated: false,
    };
    let visible: Vec<_> = rows.iter().map(|c| visible_prose(&c.passage)).collect();
    let text: Vec<_> = visible.iter().map(|s| tokens(s)).collect();
    for (i, a) in rows.iter().enumerate() {
        for (j, b) in rows.iter().enumerate().skip(i + 1) {
            if !a.passage.ends_with('…')
                && !b.passage.ends_with('…')
                && let Some(difference) = difference(&text[i], &text[j])
            {
                if check.comparisons.len() == 8 {
                    check.comparisons_truncated = true;
                    return check;
                }
                check.comparisons.push(Comparison {
                    citations: [a.citation_id, b.citation_id],
                    difference,
                });
            }
        }
    }
    check
}

pub(super) fn render(query: &str, rows: &[CitedPassage], review: &EvidenceCheck) -> String {
    // Keep external line breaks from introducing new headings or source rows.
    let inline = |text: &str| text.replace(['\n', '\r'], " ");
    let mut md = format!("# Evidence for {}\n\n", inline(query));
    if review.failed_searches > 0 {
        let _ = writeln!(md, "Failed search sources ({})", review.failed_searches);
    }
    if review.failed_reads > 0 {
        let _ = writeln!(md, "Unavailable pages ({})", review.failed_reads);
    }
    if rows.is_empty() {
        md.push_str("No verifiable evidence passages were extracted for this query.\n");
        return md;
    }
    if review.snippet_only {
        md.push_str(
            "Only search snippets matched. Read the original documents before relying on them.\n",
        );
    } else if review.cited_page_hosts <= 1 {
        md.push_str("Check another publisher for independent evidence.\n");
    }
    for pair in &review.comparisons {
        let [a, b] = pair.citations;
        let reason = match pair.difference {
            Difference::Number => "number",
            Difference::Negation => "negation",
        };
        let _ = writeln!(
            md,
            "Compare [{a}] and [{b}]. A {reason} differs in otherwise similar text."
        );
    }
    if review.comparisons_truncated {
        md.push_str("More differences were found.\n");
    }
    md.push_str("Check the originals, dates, units and context. Repeated claims can share a source.\n\n## Passages\n\n");
    for c in rows {
        let label = match c.origin {
            Origin::Page => "fetched page",
            Origin::Archive => "archive recovery",
            Origin::SearchSnippet => "unverified search snippet",
            Origin::Unknown => "unknown origin",
        };
        let warn = if c.injection_warnings.is_empty() {
            ""
        } else {
            " (content warning)"
        };
        let _ = writeln!(
            md,
            "- **[{}]** {label}{warn}. {}",
            c.citation_id,
            inline(&c.passage)
        );
    }
    md.push_str("\n## Sources\n\n");
    for c in rows {
        let title = if c.title == c.url { "" } else { &c.title };
        let _ = writeln!(
            md,
            "[{}] {} {}",
            c.citation_id,
            inline(&c.url),
            inline(title)
        );
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefer_a_new_host_without_rewarding_copies() {
        let pool = [
            ("unread", "rumor"),
            ("a", "first account"),
            ("www.a", "followup"),
            ("b", "**first**   [account](https://b.example/copy/1)"),
            ("b", "another report"),
            ("b", "second report"),
            ("b", "third report"),
        ]
        .map(|(site, text)| CandidatePassage {
            origin: if site == "unread" {
                Origin::SearchSnippet
            } else {
                Origin::Page
            },
            url: format!("https://{site}.example/"),
            text: text.into(),
            title: String::new(),
            source: String::new(),
            warnings: vec![],
        });
        let ranked: Vec<_> = (0..pool.len()).map(|i| (i, 10.0 - i as f64)).collect();
        let ids: Vec<_> = select(&pool, &ranked, 6).iter().map(|p| p.0).collect();
        assert_eq!(ids, [1, 4, 2, 5, 0]);
        let mut clipped = pool;
        clipped[1].text = format!("{} 322.34 cm", "x".repeat(696));
        assert_eq!(
            select(&clipped, &ranked, 1)[0].2,
            format!("{}…", "x".repeat(696))
        );
    }

    #[test]
    fn a_copy_cannot_change_the_first_result_or_its_score() {
        let docs = ["Reservoir report", "Bridge report", "Reservoir report"];
        let orig = rank("reservoir bridge", &docs[..2]);
        let copies = rank("reservoir bridge", &docs);
        assert_eq!(orig[0], copies[0]);
        assert_eq!(orig[1], *copies.iter().find(|pair| pair.0 == 1).unwrap());
    }

    #[test]
    fn one_slot_retains_the_reading_past_a_long_link() {
        let pool = [CandidatePassage {
            origin: Origin::Page,
            title: String::new(),
            source: String::new(),
            warnings: vec![],
            url: "https://a.example/".into(),
            text: format!(
                "The [reservoir](https://example.org/{}) rose 3.20 cm in [April](/reports).",
                "x".repeat(720)
            ),
        }];
        let chosen = select(&pool, &[(0, 1.0)], 1);
        assert_eq!(
            chosen[0].2,
            "The reservoir rose 3.20 cm in [April](/reports)."
        );
    }

    #[test]
    fn modal_negations_are_symmetric() {
        for verb in ["must", "should", "may", "could", "would", "might", "shall"] {
            let a = format!("The gate {verb} remain closed.");
            let b = format!("The gate {verb} not remain closed.");
            assert_eq!(
                difference(&tokens(&a), &tokens(&b)),
                Some(Difference::Negation)
            );
            assert_eq!(
                difference(&tokens(&b), &tokens(&a)),
                Some(Difference::Negation)
            );
        }
    }

    #[test]
    fn compare_only_matching_context_and_keep_decimals_in_long_paragraphs() {
        let reading = "The western station measured a deviation of −3.20 cm in April. ";
        let parts = super::super::split_evidence_passages(&reading.repeat(15));
        assert_eq!(parts.join(" "), reading.repeat(15).trim());
        let compare = |a, b| difference(&tokens(a), &tokens(b));
        assert_eq!(
            compare("Rise −3.20 cm", "Rise +3.20 cm"),
            Some(Difference::Number)
        );
        assert_eq!(compare("Rise 3.2 cm", "Rise 3.2 m"), None);
        assert_eq!(compare("Rise 3.2 cm", "Fall 3.0 cm"), None);
        assert_eq!(compare("Water is not rising", "Water is falling"), None);
    }

    #[test]
    fn legacy_and_archived_evidence_and_comparison_limits() {
        let mut legacy: super::super::AnswerBrief = serde_json::from_value(serde_json::json!({
            "query":"rise", "summary_markdown":"", "safety_notice":"untrusted", "elapsed_ms":1,
            "sources_searched":1, "pages_fetched":0, "private_mode":false, "transport":"direct",
            "citations":[{"citation_id":1, "title":"Survey", "source":"index",
                "url":"https://a.example", "bm25_score":1.0, "passage":"Rise 1 cm"}]
        }))
        .unwrap();
        assert!(legacy.evidence_check.is_none());
        let mut row = legacy.citations.pop().unwrap();
        assert_eq!(row.origin, Origin::Unknown);
        let mut page: crate::types::ScrapeResult = serde_json::from_value(serde_json::json!({
            "url":"https://a.example", "final_url":"https://b.example", "status":200, "title":"Survey",
            "markdown":"Rise 1 cm", "content_type":"text/plain", "links":[], "media":[], "fetch_tier":"http",
            "safety_notice":"untrusted","untrusted_source":true, "elapsed_ms":0, "js_heavy_detected":false,
            "used_browser_fallback":false, "used_archive_fallback":false
        })).unwrap();
        assert_eq!(Origin::from_read(&page), Origin::Page);
        page.used_archive_fallback = true;
        row.origin = Origin::from_read(&page);
        assert_eq!(serde_json::to_value(row.origin).unwrap(), "archive");
        row.injection_warnings.push("screened".into());
        let rows: Vec<_> = [
            "A 1", "A 2", "A 3", "A 4", "B 1", "B 2", "C 1", "C 2", "D 1", "D 2",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, text)| CitedPassage {
            citation_id: i + 1,
            passage: text.into(),
            ..row.clone()
        })
        .collect();
        let exact = check(&rows[..8], 1, 0);
        assert_eq!(exact.comparisons[7].citations, [7, 8]);
        assert!(!exact.comparisons_truncated);
        let report = check(&rows, 1, 0);
        assert_eq!(report.comparisons.len(), 8);
        assert!(report.comparisons_truncated);
        let md = render("rise", &rows, &report);
        assert!(md.contains("archive recovery (content warning)"));
        assert!(md.contains("Failed search sources (1)"));
        let clipped = rows
            .into_iter()
            .take(2)
            .map(|mut r| {
                r.passage.push('…');
                r
            })
            .collect::<Vec<_>>();
        assert!(check(&clipped, 0, 0).comparisons.is_empty());
    }
}
