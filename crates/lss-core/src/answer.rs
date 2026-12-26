#[cfg(test)]
thread_local! { pub(crate) static INDEX_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
mod evidence;
mod passages;
use passages::rank_passages_bm25;
pub(crate) use passages::{HIGHLIGHT_CHARS, Passages};
mod title;
mod window;
use evidence::CandidatePassage;
pub use evidence::{Comparison, Difference, EvidenceCheck, Origin};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use title::RequestedTitle;
use url::Url;

use crate::config::Config;
use crate::crawl::{ScrapeOptions, scrape_url};
use crate::error::Result;
use crate::proxy::ProxyPool;
use crate::scanner::scan_bytes_with_options;
use crate::search::{SearchOptions, meta_search};
use crate::security::{UNTRUSTED_DATA_NOTICE, sanitize_external_text};
use crate::types::SearchHit;

/// A sanitized excerpt from a fetched page, recovered archive or search snippet.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CitedPassage {
    pub citation_id: usize,
    #[serde(default)]
    pub origin: Origin,
    pub title: String,
    pub url: String,
    pub source: String,
    pub bm25_score: f64,
    pub passage: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub injection_warnings: Vec<String>,
}

/// Ranked passages and their sources.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerBrief {
    pub safety_notice: String,
    pub query: String,
    pub summary_markdown: String,
    pub citations: Vec<CitedPassage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_check: Option<EvidenceCheck>,
    pub sources_searched: usize,
    pub pages_fetched: usize,
    pub private_mode: bool,
    pub transport: String,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct AnswerOptions {
    pub sources: Vec<String>,
    pub max_sources: usize,
    pub max_passages: usize,
    pub include_domains: Vec<String>,
    pub exclude_domains: Vec<String>,
    pub use_proxy: bool,
    pub private_mode: bool,
    pub use_tor: bool,
    pub hidden_gems: bool,
}

impl Default for AnswerOptions {
    fn default() -> Self {
        Self {
            sources: vec!["web".to_string()],
            max_sources: 5,
            max_passages: 6,
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
            use_proxy: false,
            private_mode: false,
            use_tor: false,
            hidden_gems: true,
        }
    }
}

/// Rank candidate search hits by distinct query-term coverage before scraping so single-word
/// accidental matches (e.g. an astrophysics paper matching only "export") never crowd out
/// multi-term on-topic documentation or articles.
fn select_answer_urls(query: &str, hits: &[SearchHit], max_sources: usize) -> Vec<String> {
    let q_terms: HashSet<String> = {
        let base = tokenize_terms(query);
        if base.is_empty() {
            short_query_terms(query).into_iter().collect()
        } else {
            base.into_iter().collect()
        }
    };

    let title = RequestedTitle::new(query);
    let mut ranked: Vec<_> = hits
        .iter()
        .enumerate()
        .map(|(orig_idx, hit)| {
            let text = format!("{} {} {}", hit.title, hit.snippet, hit.url).to_lowercase();
            let covered = q_terms
                .iter()
                .filter(|term| text.contains(term.as_str()))
                .count();
            let exact = title
                .as_ref()
                .is_some_and(|t| t.matches(&hit.title, &hit.url));
            (covered, exact, hit.score, orig_idx, hit)
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.3.cmp(&b.3))
    });

    let max_covered = ranked.first().map(|r| r.0).unwrap_or(0);
    let min_covered = if q_terms.len() >= 2 && max_covered >= 2 {
        2
    } else {
        0
    };

    // Use advertised titles only for admission. Restore the original ranking
    // before reading so stale metadata cannot break a tie between passages.
    let mut candidates = ranked.clone();
    candidates.sort_by_key(|(coverage, exact, ..)| std::cmp::Reverse((*coverage, *exact)));
    let mut selected = HashSet::new();
    for (covered, _, _, _, hit) in candidates {
        if selected.len() >= max_sources || covered < min_covered {
            break;
        }
        selected.insert(&hit.url);
    }
    ranked
        .into_iter()
        .map(|(_, _, _, _, hit)| &hit.url)
        .filter(|url| selected.remove(*url))
        .cloned()
        .collect()
}

/// Build a brief from web search results.
/// 1. Parallel multi-engine search with operator & domain filtering.
/// 2. Parallel scrape/auto-ingest of top unique sources.
/// 3. Corpus-wide Okapi BM25 passage extraction + SIMD prompt-injection screening.
/// 4. Number the cited passages and link each to its source.
pub async fn answer_query(
    query: &str,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
    opts: &AnswerOptions,
) -> Result<AnswerBrief> {
    let started = Instant::now();
    let search_opts = SearchOptions {
        sources: opts.sources.clone(),
        limit: opts.max_sources.clamp(2, 12) * 2,
        include_domains: opts.include_domains.clone(),
        exclude_domains: opts.exclude_domains.clone(),
        use_proxy: opts.use_proxy,
        private_mode: opts.private_mode,
        use_tor: opts.use_tor,
        hidden_gems: opts.hidden_gems,
        ..Default::default()
    };
    let search = meta_search(query, cfg, proxy_pool, &search_opts).await?;

    let mut meta_by_url: HashMap<String, &SearchHit> = HashMap::new();
    for hit in &search.hits {
        meta_by_url.entry(hit.url.clone()).or_insert(hit);
    }
    let urls = select_answer_urls(query, &search.hits, opts.max_sources.clamp(1, 10));

    let scrape_opts = ScrapeOptions {
        use_proxy: opts.use_proxy,
        private_mode: opts.private_mode,
        use_tor: opts.use_tor,
        fallback_archive: true,
        max_markdown_chars: window::PAGE_CHARS + 1,
        ..Default::default()
    };
    let fetched = crate::http::read_results(&urls, 5, cfg, proxy_pool, &scrape_opts).await;

    let mut pool = Vec::new();
    let mut pages_fetched = 0usize;
    let mut capped_pages = 0;

    for (idx, res) in fetched.into_iter().enumerate() {
        let Some(orig_url) = urls.get(idx) else {
            continue;
        };
        let hit_source = meta_by_url
            .get(orig_url)
            .map(|h| h.source.clone())
            .unwrap_or_else(|| "web".to_string());

        if let Ok(page) = res
            && (200..300).contains(&page.status)
        {
            pages_fetched += 1;
            let (markdown, capped) =
                window::bounded(&page.markdown, window::PAGE_CHARS, window::gap);
            capped_pages += usize::from(capped);
            let paragraphs = window::select(query, markdown);
            for p in paragraphs {
                pool.push(CandidatePassage {
                    origin: Origin::from_read(&page),
                    title: page.title.clone(),
                    url: page.final_url.clone(),
                    source: hit_source.clone(),
                    text: p,
                    warnings: page.injection_warnings.clone(),
                });
            }
        } else if let Some(hit) = meta_by_url.get(orig_url)
            && !hit.snippet.trim().is_empty()
        {
            pool.push(CandidatePassage {
                origin: Origin::SearchSnippet,
                title: hit.title.clone(),
                url: hit.url.clone(),
                source: hit.source.clone(),
                text: hit.snippet.clone(),
                warnings: Vec::new(),
            });
        }
    }

    let visible: Vec<_> = pool
        .iter()
        .map(|c| visible_prose(&sanitize_external_text(&c.text, 20_000)))
        .collect();
    let mut scored_indices = evidence::rank(
        query,
        &visible.iter().map(AsRef::as_ref).collect::<Vec<_>>(),
    );
    if let Some(title) = RequestedTitle::new(query) {
        title.prefer(&pool, &mut scored_indices);
    }
    let mut citations = Vec::new();
    let limit = opts.max_passages.clamp(1, 16);
    for (idx, score, passage) in evidence::select(&pool, &scored_indices, limit, query) {
        let cand = &pool[idx];
        // Fast SIMD prompt-injection check on every selected passage.
        let mut warnings = cand.warnings.clone();
        let rendered = visible_prose(&passage);
        let mut inputs = HashSet::new();
        for text in [&cand.text, &passage, &rendered] {
            if !inputs.insert(text) {
                continue;
            }
            for f in scan_bytes_with_options(text.as_bytes(), "passage.txt", None, false).findings {
                let label = format!("{}: {}", f.rule, f.detail);
                if !warnings.contains(&label) {
                    warnings.push(label);
                }
            }
        }
        citations.push(CitedPassage {
            citation_id: citations.len() + 1,
            origin: cand.origin,
            title: sanitize_external_text(&cand.title, 200),
            url: cand.url.clone(),
            source: cand.source.clone(),
            bm25_score: (score * 1000.0).round() / 1000.0,
            passage,
            injection_warnings: warnings,
        });
    }
    let mut check = evidence::check(
        &citations,
        search.diagnostics.iter().filter(|d| !d.ok).count(),
        urls.len() - pages_fetched,
    );
    check.capped_pages = capped_pages;
    let md = evidence::render(query, &citations, &check);

    Ok(AnswerBrief {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        query: query.to_string(),
        summary_markdown: md,
        evidence_check: Some(check),
        citations,
        sources_searched: search.diagnostics.len(),
        pages_fetched,
        private_mode: search.private_mode,
        transport: search.transport,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimilarResponse {
    pub safety_notice: String,
    pub seed_url: String,
    pub seed_title: String,
    pub derived_query: String,
    pub private_mode: bool,
    pub transport: String,
    pub elapsed_ms: u64,
    pub hits: Vec<SearchHit>,
}

#[derive(Debug, Clone)]
pub struct SimilarOptions {
    pub sources: Vec<String>,
    pub limit: usize,
    pub include_same_domain: bool,
    pub use_proxy: bool,
    pub private_mode: bool,
    pub use_tor: bool,
}

impl Default for SimilarOptions {
    fn default() -> Self {
        Self {
            sources: vec!["gems".to_string()],
            limit: 12,
            include_same_domain: false,
            use_proxy: false,
            private_mode: false,
            use_tor: false,
        }
    }
}

/// Find pages related to a seed URL.
/// Scrapes the seed URL, builds a distinctive high-signal concept query from title + body terms,
/// excludes the seed's own domain (by default), and ranks similar pages across multi-engine search.
pub async fn find_similar(
    seed_url: &str,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
    opts: &SimilarOptions,
) -> Result<SimilarResponse> {
    let started = Instant::now();
    let page = scrape_url(
        seed_url,
        cfg,
        proxy_pool,
        &ScrapeOptions {
            use_proxy: opts.use_proxy,
            private_mode: opts.private_mode,
            use_tor: opts.use_tor,
            max_markdown_chars: 16_000,
            ..Default::default()
        },
    )
    .await?;

    let derived_query = build_similarity_query(&page.title, &page.markdown);
    let mut exclude_domains = Vec::new();
    if !opts.include_same_domain
        && let Ok(parsed) = Url::parse(&page.final_url)
        && let Some(host) = parsed.host_str()
    {
        exclude_domains.push(host.to_ascii_lowercase());
    }

    let search = meta_search(
        &derived_query,
        cfg,
        proxy_pool,
        &SearchOptions {
            sources: opts.sources.clone(),
            limit: opts.limit.clamp(1, 25),
            exclude_domains,
            hidden_gems: true,
            use_proxy: opts.use_proxy,
            private_mode: opts.private_mode,
            use_tor: opts.use_tor,
            ..Default::default()
        },
    )
    .await?;

    // Re-score candidate hits by Jaccard/overlap against the seed page's top vocabulary.
    let seed_vocab: HashSet<String> = tokenize_terms(&format!("{} {}", page.title, page.markdown))
        .into_iter()
        .collect();
    let mut hits: Vec<SearchHit> = search
        .hits
        .into_iter()
        .filter(|h| h.url != page.final_url && h.url != seed_url)
        .map(|mut h| {
            let cand_terms = tokenize_terms(&format!("{} {}", h.title, h.snippet));
            let overlap = cand_terms
                .iter()
                .filter(|t| seed_vocab.contains(*t))
                .count();
            let sim = if cand_terms.is_empty() {
                0.0
            } else {
                (overlap as f64) / (cand_terms.len() as f64).sqrt()
            };
            h.score = (h.score * (1.0 + sim * 0.6) * 10_000.0).round() / 10_000.0;
            h
        })
        .collect();

    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    hits.truncate(opts.limit.clamp(1, 25));

    Ok(SimilarResponse {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        seed_url: page.final_url,
        seed_title: page.title,
        derived_query,
        private_mode: search.private_mode,
        transport: search.transport,
        elapsed_ms: started.elapsed().as_millis() as u64,
        hits,
    })
}

/// Rank passages from Markdown or plain text using BM25.
pub fn extract_bm25_highlights(query: &str, markdown: &str, max_highlights: usize) -> Vec<String> {
    Passages::new(markdown).highlights(query, max_highlights)
}

// Short readings can be the whole report. Require a subject before the
// number and a unit or explanatory text after it. Skip markup and links.
fn is_short_reading(text: &str) -> bool {
    if !text.starts_with(char::is_alphabetic)
        || text.contains(['[', ']', '<', '>', '#', '@'])
        || text.split_whitespace().any(|word| {
            // A label and value like "Depth:32" also parse as a URL.
            word.to_ascii_lowercase().starts_with("www.")
                || Url::parse(word).is_ok_and(|url| {
                    !url.path().is_empty()
                        && (url.has_host()
                            || !url.path().starts_with(char::is_numeric)
                            || matches!(url.scheme(), "tel" | "sms" | "mailto"))
                })
        })
    {
        return false;
    }
    // A station number can come before a measurement. In a range the
    // second endpoint carries the unit, just like a standalone reading.
    text.match_indices(char::is_numeric).any(|(i, _)| {
        text[..i].ends_with(|c: char| c.is_whitespace() || matches!(c, ':' | '=' | '+' | '-'))
            && has_reading_unit(&text[i..])
    })
}

fn has_reading_unit(number_and_unit: &str) -> bool {
    let suffix =
        number_and_unit.trim_start_matches(|c: char| c.is_numeric() || matches!(c, '.' | ','));
    let Some(unit) = suffix.split_whitespace().next() else {
        return false;
    };
    // Unseparated suffixes can be ordinals or room numbers. Only accept
    // familiar unit symbols in that position.
    if !suffix.starts_with(char::is_whitespace) {
        return matches!(
            unit.trim_end_matches(['.', '。']),
            "%" | "°C" | "°F" | "cm" | "mm" | "m" | "km" | "m/s" | "kg"
        );
    }
    !unit.eq_ignore_ascii_case("of")
        && unit.starts_with(|c: char| c.is_alphabetic() || matches!(c, '°' | '%'))
}

// Use link labels for matching. Preserve the original links in cited passages and scans.
fn visible_prose(text: &str) -> String {
    static STYLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\*\*[^*]+\*\*|__[^_]+__|\*[^*]+\*|_[^_]+_").unwrap()
    });
    let plain = inline_links(text, 0);
    let mut words = String::new();
    let mut end = 0;
    for m in STYLE.find_iter(&plain) {
        let raw = m.as_str();
        let n = if raw.starts_with("**") || raw.starts_with("__") {
            2
        } else {
            1
        };
        let inner = &raw[n..raw.len() - n];
        if inner.trim() != inner
            || plain[..m.start()].ends_with(char::is_alphanumeric)
            || plain[m.end()..].starts_with(char::is_alphanumeric)
        {
            continue;
        }
        words.push_str(&plain[end..m.start()]);
        words.push_str(inner);
        end = m.end();
    }
    words.push_str(&plain[end..]);
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

// A destination costs extra characters. Preserve it only if the entire visible text still fits.
fn inline_links(text: &str, spare: usize) -> Cow<'_, str> {
    render_links(text, spare, false)
}

fn render_links(mut text: &str, mut spare: usize, markers: bool) -> Cow<'_, str> {
    if !text.contains("](") {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    while let Some((label, dest)) = text.split_once("](") {
        let Some((prefix, name)) = label.rsplit_once('[') else {
            out.push_str(label);
            out.push_str("](");
            text = dest;
            continue;
        };
        out.push_str(prefix);
        let link = &text[prefix.len()..];
        // Balance parentheses in links and drop an unfinished destination at the excerpt limit.
        let mut depth = 1usize;
        text = "";
        let mut quoted = None;
        let first = dest.len() - dest.trim_start().len();
        let mut chars = dest.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '\\' if markers => {
                    chars.next();
                }
                _ if quoted == Some(c) => quoted = None,
                _ if quoted.is_some() => {}
                '<' if markers && i == first => quoted = Some('>'),
                '"' | '\'' if markers && depth == 1 && dest[..i].ends_with(char::is_whitespace) => {
                    quoted = Some(c)
                }
                '(' => depth += 1,
                ')' if depth == 1 => {
                    depth = 0;
                    text = &dest[i + 1..];
                    break;
                }
                ')' => depth -= 1,
                _ => {}
            }
        }
        let raw = &link[..link.len() - text.len()];
        let cost = raw.chars().count() - name.chars().count();
        if markers {
            if depth != 0 {
                // Whitespace in an unfinished title is not a visible boundary.
                // The label and adjoining prefix can still join the next word.
                out.truncate(out.rfind(char::is_whitespace).unwrap_or(0));
                break;
            }
            // Retain link density for the boilerplate check after sentence splitting.
            out.push('[');
            out.push_str(name);
            out.push_str("](/)");
        } else if cost <= spare && depth == 0 {
            out.push_str(raw);
            spare -= cost;
        } else {
            out.push_str(name);
        }
    }
    out.push_str(text);
    Cow::Owned(out)
}

fn is_toc_or_boilerplate_passage(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    // Reject PDF Table of Contents dot-leader lines like ". . . . . . . 2.8.2" or "........ 14"
    let dot_runs = trimmed.matches(". . .").count() + trimmed.matches("....").count();
    let dot_count = trimmed.bytes().filter(|&b| b == b'.').count();
    if dot_runs >= 2 || (trimmed.len() >= 40 && dot_count * 5 > trimmed.len()) {
        return true;
    }
    // Reject pure markdown link/navigation bars (e.g. GitHub "[Branches](...)[Tags](...)" or arXiv author link lists)
    let link_markers = trimmed.matches("](http").count() + trimmed.matches("](/").count();
    if link_markers >= 1 {
        let visible: String = visible_prose(trimmed)
            .chars()
            .filter(|c| !matches!(c, '[' | ']' | '*' | '_'))
            .collect();
        if visible
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .len()
            < 40
        {
            return true;
        }
        if link_markers >= 3 && visible.len() < link_markers * 40 {
            return true;
        }
    }
    // Reject bare title stubs with no prose body
    if trimmed.starts_with("# Title:") && !trimmed.contains(". ") {
        return true;
    }
    // Reject file-tree/navigation pipe tables (e.g. GitHub repo directory listings)
    if trimmed.bytes().filter(|&b| b == b'|').count() >= 6 {
        return true;
    }
    false
}

fn split_evidence_passages(markdown: &str) -> Vec<String> {
    split_passages(markdown, false)
}

fn split_passages(markdown: &str, highlights: bool) -> Vec<String> {
    const READING_LIMIT: usize = 60;
    let mut readings = Vec::new();
    let mut out = Vec::new();
    for block in markdown.split("\n\n") {
        let cleaned = block
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("!["))
            .collect::<Vec<_>>()
            .join(" ");
        // Strip destinations before assessing boilerplate or splitting sentences.
        let cleaned = if highlights && cleaned.contains("](") {
            render_links(&cleaned, 0, true).into_owned()
        } else {
            cleaned
        };
        if is_toc_or_boilerplate_passage(&cleaned) {
            continue;
        }
        if cleaned.len() < 45 {
            // Check the original lines before a Setext heading flattens to prose.
            let heading = block.lines().skip(1).map(str::trim).any(|line| {
                !line.is_empty()
                    && (line.bytes().all(|b| b == b'=') || line.bytes().all(|b| b == b'-'))
            });
            if out.is_empty()
                && readings.len() < READING_LIMIT
                && !heading
                && is_short_reading(&cleaned)
            {
                readings.push(cleaned);
            }
            continue;
        }
        if cleaned.len() <= 550 {
            out.push(cleaned);
        } else {
            // Slice long paragraphs cleanly on sentence boundaries.
            let mut cur = String::new();
            let mut remaining = cleaned.len();
            for sentence in cleaned.split_inclusive(['.', '!', '?']) {
                // Leave a short last sentence attached to its preceding context.
                remaining -= sentence.len();
                // Only split on a real gap. A period may be part of a decimal or identifier.
                if sentence.starts_with(char::is_whitespace)
                    && remaining + sentence.trim_start().len() >= 45
                    && cur.len() + sentence.len() > 500
                    && cur.len() >= 80
                {
                    let trimmed = cur.trim();
                    if !is_toc_or_boilerplate_passage(trimmed) {
                        out.push(trimmed.to_string());
                    }
                    cur.clear();
                }
                cur.push_str(sentence);
            }
            let trimmed = cur.trim();
            if trimmed.len() >= 45 && !is_toc_or_boilerplate_passage(trimmed) {
                out.push(trimmed.to_string());
            }
        }
    }
    if out.is_empty() { readings } else { out }
}

fn unspaced(q: &str) -> bool {
    q.chars().any(|c| matches!(c, '\u{0e00}'..='\u{0eff}' | '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}'))
}

fn build_similarity_query(title: &str, markdown: &str) -> String {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for t in tokenize_terms(title) {
        *counts.entry(t).or_insert(0) += 5;
    }
    for t in tokenize_terms(markdown).into_iter().take(400) {
        if t.len() >= 4 {
            *counts.entry(t).or_insert(0) += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked
        .into_iter()
        .take(7)
        .map(|(w, _)| w)
        .collect::<Vec<_>>()
        .join(" ")
}

fn short_query_terms(text: &str) -> Vec<String> {
    const COMMON: &[&str] = &[
        "a", "i", "is", "an", "as", "at", "be", "by", "do", "he", "if", "in", "it", "of", "on",
        "or", "to", "we",
    ];
    text.split(|c: char| !c.is_alphanumeric() && !matches!(c, '+' | '#'))
        .filter_map(|term| {
            // Keep language names distinct, but drop apostrophe fragments and
            // common pronouns. Uppercase IT and US can be the entire query.
            let lower = term.to_lowercase();
            if !term.chars().any(char::is_alphanumeric)
                || (term.len() == 1 && term.as_bytes()[0].is_ascii_lowercase())
                || is_stopword(&lower)
                || (COMMON.contains(&lower.as_str()) && !term.chars().all(char::is_uppercase))
            {
                return None;
            }
            Some(if COMMON.contains(&lower.as_str()) {
                term.to_owned()
            } else {
                lower
            })
        })
        .collect()
}

fn tokenize_terms(text: &str) -> Vec<String> {
    ascii_terms(&text.to_ascii_lowercase())
        .map(String::from)
        .collect()
}

fn ascii_terms(lowercase: &str) -> impl Iterator<Item = &str> {
    lowercase
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 3 && !is_stopword(t))
}

fn is_stopword(t: &str) -> bool {
    matches!(
        t,
        "the"
            | "and"
            | "for"
            | "with"
            | "that"
            | "this"
            | "from"
            | "have"
            | "are"
            | "was"
            | "were"
            | "been"
            | "will"
            | "your"
            | "about"
            | "into"
            | "more"
            | "than"
            | "also"
            | "can"
            | "not"
            | "but"
            | "all"
            | "any"
            | "has"
            | "had"
            | "their"
            | "there"
            | "which"
            | "when"
            | "what"
            | "where"
            | "how"
            | "why"
            | "who"
            | "http"
            | "https"
            | "www"
            | "com"
            | "org"
            | "html"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_targets_are_separate_from_the_claim() {
        assert_eq!(
            visible_prose("Re[ser](/a)voir rose 3[2](/b) [c](/c)m"),
            "Reservoir rose 32 cm"
        );
        assert_eq!(
            visible_prose("A [river](https://a/(b)) [level](/c) rose 3.2 cm."),
            "A river level rose 3.2 cm."
        );
        assert_eq!(
            visible_prose("Depth [3.2](https://a/b(1)/truncated"),
            "Depth 3.2"
        );
    }

    #[test]
    fn highlights_search_the_returned_text_including_late_and_long_passages() {
        let early = "Refer to the installation manual for information about the locking ring.";
        let late = "The actuator clearance measurement is 42 microns with the locking pin seated.";
        let manual = format!("{}{late}\n\n{late}", format!("{early}\n\n").repeat(200));
        assert_eq!(extract_bm25_highlights("actuator", &manual, 5), [late]);
        let ocr = format!("{} {late}", "assembly ".repeat(240));
        let hits = extract_bm25_highlights("actuator", &ocr, 1);
        assert!(hits[0].contains("42 microns") && hits[0].chars().count() <= 420);
    }

    #[test]
    fn highlights_ignore_hidden_destinations_and_cut_words() {
        let linked = "Mount the [actuator](https://example.org/hiddenword) using the lower bracket before testing.";
        assert!(extract_bm25_highlights("hiddenword", linked, 1).is_empty());
        assert_eq!(
            extract_bm25_highlights("actuator", linked, 1),
            ["Mount the actuator using the lower bracket before testing."]
        );
        let cap = 131_072;
        let clipped = format!("{}silverfish", "x ".repeat((cap - 6) / 2));
        assert!(extract_bm25_highlights("silver", &clipped, 1).is_empty());
        assert!(extract_bm25_highlights("silverfish", &clipped, 1).is_empty());
        let hidden = format!(
            "{}Read the [full specifications](https://example.org/hiddenword/{}) before installing.",
            "x ".repeat((cap - 80) / 2),
            "x".repeat(500)
        );
        assert!(extract_bm25_highlights("hiddenword", &hidden, 1).is_empty());
    }

    #[test]
    fn highlights_do_not_manufacture_a_word_at_a_link_boundary() {
        for (end, next) in [
            ("silver", "[fish](/a)"),
            ("[silver](/a)", "fish"),
            (r#"[silver](/a "long "#, r#"title")fish"#),
            ("sil[ver](/a \"some title", "\")fish"),
        ] {
            let n = HIGHLIGHT_CHARS - end.len();
            let text = format!("{}{}{end}{next}", " ".repeat(n % 2), "x ".repeat(n / 2));
            assert_eq!(text.find(next), Some(HIGHLIGHT_CHARS));
            assert!(extract_bm25_highlights("silver", &text, 1).is_empty());
        }
    }

    #[test]
    fn highlights_skip_navigation_and_opaque_link_contents() {
        for dest in [
            r#"/docs "Part ) hiddenword""#,
            "/a 'Part ) hiddenword'",
            r"/a\)/hiddenword",
            "<https://example.org/a)/hiddenword>",
            "https://example.org/........",
        ] {
            let text =
                format!("Mount the [actuator]({dest}) using the lower bracket before testing.");
            assert!(
                extract_bm25_highlights("hiddenword", &text, 1).is_empty(),
                "{dest}"
            );
            assert_eq!(
                extract_bm25_highlights("actuator", &text, 1),
                ["Mount the actuator using the lower bracket before testing."]
            );
        }
        let nav = format!(
            "{}End. [Navigation overview](/a) [Actuator specifications](/b) [Installation instructions](/c)",
            "intro ".repeat(81)
        );
        assert!(extract_bm25_highlights("actuator", &nav, 1).is_empty());
    }

    #[test]
    fn long_identifiers_keep_late_words_and_equal_scores_keep_source_order() {
        for (word, n) in [("assembly-", 60), ("part-", 90), ("assembly.", 60)] {
            let text = format!("{}actuator", word.repeat(n));
            let suffix = &text[text.len() - 9..];
            assert!(
                extract_bm25_highlights("actuator", &text, 1)
                    .first()
                    .is_some_and(|t| t.ends_with(suffix))
            );
        }
        let decimals = "12.345 ".repeat(150);
        let hits = extract_bm25_highlights("345", &decimals, 5);
        assert!(!hits.is_empty());
        for hit in hits {
            assert!(!hit.starts_with("….345") && !hit.ends_with("12…"));
        }
        let a = "The actuator clearance was measured at the north station.";
        let b = "The actuator clearance was measured at the south station.";
        assert_eq!(
            extract_bm25_highlights("actuator", &format!("{a}\n\n{b}"), 2),
            [a, b]
        );
    }

    #[test]
    fn bm25_highlights_surface_exact_relevant_passage() {
        let md = "Welcome to our company homepage with navigation links and general boilerplate.\n\n\
            Rust zero-copy SIMD Aho-Corasick scanning reaches over 6 GB/s throughput when chunked across CPU cores with 128-byte overlap windows.\n\n\
            Contact us for enterprise pricing or follow our social accounts for weekly newsletters.";
        let hl = extract_bm25_highlights("SIMD Aho-Corasick throughput", md, 1);
        assert_eq!(hl.len(), 1);
        assert!(hl[0].contains("Aho-Corasick"));
    }

    #[test]
    fn similarity_query_extracts_top_concepts() {
        let q = build_similarity_query(
            "Tokio Async Runtime Internals",
            "Tokio schedules async Rust futures using work-stealing queues and epoll reactors for Tokio tasks.",
        );
        assert!(q.contains("tokio"));
        assert!(q.contains("async"));
    }

    #[test]
    fn rejects_toc_dot_leaders_and_link_soup_and_prefers_multiterm_coverage() {
        let md = ". . . . . . . . . 2.8.2 Protocol Buffers . . . . . . . . 2.9 D-Bus Coexistence . . . 3\n\n\
            Authors:[R.D. Oudmaijer](https://arxiv.org/a),[J. Palacios](https://arxiv.org/b),[C. Eiroa](https://arxiv.org/c)[View PDF](https://arxiv.org/pdf)\n\n\
            The EXPORT astronomy collaboration collected optical photometry and polarimetry export data for Vega-type stars.\n\n\
            Hyprland exposes hyprland_toplevel_export_manager_v1 so clients capture a single toplevel window buffer off-screen over Wayland.";
        let hl = extract_bm25_highlights("Hyprland toplevel export protocol", md, 2);
        assert!(!hl.is_empty());
        assert!(
            hl[0].contains("hyprland_toplevel_export_manager_v1"),
            "got: {:?}",
            hl
        );
        assert!(hl.iter().all(|p| !p.contains(". . . .")));
    }

    #[test]
    fn select_answer_urls_prefers_distinct_query_term_coverage() {
        let hits = vec![
            SearchHit {
                title: "EXPORT optical photometry of Vega-type stars".into(),
                url: "https://arxiv.org/abs/0110641".into(),
                snippet: "EXPORT collaboration astronomy data.".into(),
                source: "arxiv".into(),
                category: "papers".into(),
                published_at: None,
                score: 0.95,
                author: None,
                decisions: Default::default(),
                meta: Default::default(),
            },
            SearchHit {
                title: "Hyprland toplevel export protocol specification".into(),
                url: "https://wiki.hypr.land/hyprland-toplevel-export".into(),
                snippet: "Wayland protocol for capturing Hyprland toplevel windows off-screen."
                    .into(),
                source: "ddg".into(),
                category: "web".into(),
                published_at: None,
                score: 0.40,
                author: None,
                decisions: Default::default(),
                meta: Default::default(),
            },
        ];
        let urls = select_answer_urls("Hyprland toplevel export protocol", &hits, 1);
        assert_eq!(
            urls,
            vec!["https://wiki.hypr.land/hyprland-toplevel-export"]
        );
    }
}
