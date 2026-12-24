mod evidence;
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
            let (markdown, capped) = window::bounded(&page.markdown);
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
    let passages = split_evidence_passages(markdown);
    if passages.is_empty() {
        return Vec::new();
    }
    let refs: Vec<&str> = passages.iter().map(String::as_str).collect();
    let ranked = rank_passages_bm25(query, &refs);
    ranked
        .into_iter()
        .take(max_highlights.clamp(1, 5))
        .map(|(idx, _)| sanitize_external_text(&passages[idx], 420))
        .collect()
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
fn inline_links(mut text: &str, mut spare: usize) -> Cow<'_, str> {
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
        for (i, c) in dest.char_indices() {
            match c {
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
        if cost <= spare && depth == 0 {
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
    const LIMIT: usize = 60;
    let mut readings = Vec::new();
    let mut out = Vec::new();
    for block in markdown.split("\n\n") {
        let cleaned = block
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("!["))
            .collect::<Vec<_>>()
            .join(" ");
        if is_toc_or_boilerplate_passage(&cleaned) {
            continue;
        }
        if cleaned.len() < 45 {
            // Check the original lines before a Setext heading flattens to prose.
            let heading = block.lines().skip(1).map(str::trim).any(|line| {
                !line.is_empty()
                    && (line.bytes().all(|b| b == b'=') || line.bytes().all(|b| b == b'-'))
            });
            if out.is_empty() && readings.len() < LIMIT && !heading && is_short_reading(&cleaned) {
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
                let tail = remaining;
                remaining -= sentence.len();
                // Only split on a real gap. A period may be part of a decimal or identifier.
                if sentence.starts_with(char::is_whitespace)
                    && tail >= 45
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
        if out.len() >= LIMIT {
            break;
        }
    }
    if out.is_empty() { readings } else { out }
}

fn unspaced(q: &str) -> bool {
    q.chars().any(|c| matches!(c, '\u{0e00}'..='\u{0eff}' | '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}'))
}

fn rank_passages_bm25(query: &str, docs: &[&str]) -> Vec<(usize, f64)> {
    if docs.is_empty() {
        return Vec::new();
    }
    // Keep normal ranking unchanged. A query like "AI" or "東京" otherwise loses
    // every term, so match whole words on both sides before declining to cite.
    let mut query_terms = tokenize_terms(query);
    let tokenize = if query_terms.is_empty() {
        query_terms = short_query_terms(query);
        if query_terms.is_empty() {
            return Vec::new();
        }
        short_query_terms
    } else {
        tokenize_terms
    };
    let mut tokenized: Vec<Vec<String>> = docs.iter().map(|d| tokenize(d)).collect();
    // These scripts need not have spaces between words. Compare the original
    // passage so a combining mark does not split the match.
    for q in &query_terms {
        if unspaced(q) {
            for (terms, doc) in tokenized.iter_mut().zip(docs) {
                if !terms.contains(q) && doc.contains(q) {
                    terms.push(q.clone());
                }
            }
        }
    }
    let n = docs.len() as f64;
    let avg_dl = (tokenized.iter().map(Vec::len).sum::<usize>() as f64 / n).max(1.0);

    let mut df: HashMap<&str, usize> = HashMap::new();
    for terms in &tokenized {
        let uniq: HashSet<&str> = terms.iter().map(String::as_str).collect();
        for t in uniq {
            *df.entry(t).or_insert(0) += 1;
        }
    }

    let k1 = 1.5;
    let b = 0.75;
    let mut scored: Vec<(usize, f64)> = tokenized
        .iter()
        .enumerate()
        .map(|(idx, terms)| {
            let dl = terms.len() as f64;
            let mut tf_map: HashMap<&str, usize> = HashMap::new();
            for t in terms {
                *tf_map.entry(t.as_str()).or_insert(0) += 1;
            }
            let mut score = 0.0;
            let mut matched_distinct = HashSet::new();
            for qt in &query_terms {
                let tf = *tf_map.get(qt.as_str()).unwrap_or(&0) as f64;
                if tf > 0.0 {
                    matched_distinct.insert(qt.as_str());
                    let doc_freq = *df.get(qt.as_str()).unwrap_or(&0) as f64;
                    let idf = ((n - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0)
                        .ln()
                        .max(0.1);
                    score += idf * ((tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / avg_dl)));
                }
            }
            let total_unique = query_terms.iter().collect::<HashSet<_>>().len().max(1) as f64;
            let coverage = matched_distinct.len() as f64 / total_unique;
            // Reward passages covering multiple distinct query concepts over single-word matches.
            let boosted = score * (1.0 + 1.25 * coverage);
            (idx, boosted)
        })
        .filter(|(_, score)| *score > 0.0)
        .collect();

    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    scored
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
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 3 && !is_stopword(t))
        .map(String::from)
        .collect()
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
