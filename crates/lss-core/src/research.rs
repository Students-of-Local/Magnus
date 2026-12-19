use futures::stream::{self, StreamExt};
use std::time::Instant;

use crate::config::Config;
use crate::crawl::{ScrapeOptions, scrape_url};
use crate::error::Result;
use crate::liquid;
use crate::proxy::ProxyPool;
use crate::search::{SearchOptions, fuse_rrf_for_query, meta_search};
use crate::security::{
    UNTRUSTED_DATA_NOTICE, sanitize_external_text, validate_url_syntax, wrap_untrusted_content,
};
use crate::types::{ResearchDossier, SearchHit};

#[derive(Debug, Clone)]
pub struct ResearchOptions {
    pub sources: Vec<String>,
    pub limit: usize,
    pub crawl_top: usize,
    pub auto_research: bool,
    pub hidden_gems: bool,
    pub rerank_with_liquid: bool,
    pub use_proxy: bool,
    pub private_mode: bool,
    pub use_tor: bool,
    pub use_browser: bool,
    pub max_markdown_chars: usize,
}

impl Default for ResearchOptions {
    fn default() -> Self {
        Self {
            sources: vec!["gems".to_string()],
            limit: 15,
            crawl_top: 4,
            auto_research: true,
            hidden_gems: true,
            rerank_with_liquid: true,
            use_proxy: false,
            private_mode: false,
            use_tor: false,
            use_browser: false,
            max_markdown_chars: 16_000,
        }
    }
}

/// Multi-wave autonomous research engine:
/// Wave 1: Cross-surface parallel search (web, community, archives, leaks, code, papers).
/// Wave 2 (Auto-Research / Hidden-Gem Pivot): Generates orthogonal follow-up queries targeting
/// primary PDFs, archived sources, repositories, and non-SEO long-tail discussions.
/// Wave 3: Optional Liquid d1-Omni-2B single-pass triage + bounded parallel scrape of top hits.
pub async fn deep_research(
    query: &str,
    cfg: &Config,
    proxy_pool: Option<&ProxyPool>,
    opts: &ResearchOptions,
) -> Result<ResearchDossier> {
    let started = Instant::now();

    // Run Wave 1 + Wave 2 hidden-gem pivots CONCURRENTLY instead of serially (~2x faster!).
    let wave1_opts = SearchOptions {
        sources: opts.sources.clone(),
        limit: opts.limit.max(10),
        time_range: None,
        use_proxy: opts.use_proxy,
        rerank_with_liquid: false,
        hidden_gems: opts.hidden_gems,
        source_timeout_ms: 2_200,
        no_cache: opts.private_mode || opts.use_tor,
        private_mode: opts.private_mode,
        use_tor: opts.use_tor,
        ..Default::default()
    };

    let wave1_fut = meta_search(query, cfg, proxy_pool, &wave1_opts);
    let wave2_fut = async {
        let pivots = opts.pivots(query);
        stream::iter(pivots)
            .map(|(pivot_q, pivot_sources)| {
                let cfg_c = cfg.clone();
                let pool_c = proxy_pool.cloned();
                let use_proxy = opts.use_proxy;
                let private_mode = opts.private_mode;
                let use_tor = opts.use_tor;
                let hidden = opts.hidden_gems;
                async move {
                    let s_opts = SearchOptions {
                        sources: pivot_sources,
                        limit: 6,
                        time_range: None,
                        use_proxy,
                        rerank_with_liquid: false,
                        hidden_gems: hidden,
                        source_timeout_ms: 2_000,
                        no_cache: private_mode || use_tor,
                        private_mode,
                        use_tor,
                        ..Default::default()
                    };
                    meta_search(&pivot_q, &cfg_c, pool_c.as_ref(), &s_opts).await
                }
            })
            .buffer_unordered(4)
            .collect::<Vec<_>>()
            .await
    };

    let (wave1_res, pivot_results) = tokio::join!(wave1_fut, wave2_fut);
    let wave1 = wave1_res?;
    let mut all_lists: Vec<Vec<SearchHit>> = vec![wave1.hits];
    let mut diagnostics = wave1.diagnostics;
    let mut sources_queried: Vec<String> = diagnostics.iter().map(|d| d.source.clone()).collect();

    for res in pivot_results.into_iter().flatten() {
        if !res.hits.is_empty() {
            all_lists.push(res.hits);
        }
        for d in res.diagnostics {
            if !sources_queried.contains(&d.source) {
                sources_queried.push(d.source.clone());
            }
            diagnostics.push(d);
        }
    }

    let mut fused = fuse_rrf_for_query(query, all_lists, opts.hidden_gems);
    let mut reranked_with_liquid = false;

    if opts.rerank_with_liquid && !fused.is_empty() && liquid::check_health(&cfg.liquid).await {
        let top_n = fused.len().min(16);
        if liquid::rerank_hits_with_d1(query, &mut fused[..top_n], &cfg.liquid, opts.hidden_gems)
            .await
            .is_ok()
        {
            reranked_with_liquid = true;
            fused.sort_by(|a, b| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
    }

    fused.truncate(opts.limit.max(1));

    // Wave 3: Parallel crawl of top N highest-signal hits into injection-sanitized Markdown.
    let to_crawl: Vec<String> = fused
        .iter()
        .take(opts.crawl_top.min(10))
        .map(|h| h.url.clone())
        .collect();

    let scrape_opts = ScrapeOptions {
        use_browser: opts.use_browser,
        fallback_archive: !(opts.private_mode || opts.use_tor),
        use_proxy: opts.use_proxy,
        private_mode: opts.private_mode,
        use_tor: opts.use_tor,
        max_markdown_chars: opts.max_markdown_chars,
        include_raw_html: false,
    };

    let crawled_pages = stream::iter(to_crawl)
        .map(|u| {
            let cfg_c = cfg;
            let s_opts = scrape_opts.clone();
            async move { scrape_url(&u, cfg_c, proxy_pool, &s_opts).await.ok() }
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .flatten()
        .collect();

    Ok(ResearchDossier {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        query: query.to_string(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        sources_queried,
        reranked_with_liquid,
        hits: fused,
        crawled_pages,
        diagnostics,
    })
}

/// Generate orthogonal follow-up queries to unearth primary sources, papers, repos, leaks, and niche discussions.
pub fn generate_hidden_gem_pivots(query: &str) -> Vec<(String, Vec<String>)> {
    let trimmed = query.trim();
    vec![
        (
            format!("{trimmed} filetype:pdf OR site:arxiv.org OR site:archive.org"),
            vec!["ddg".to_string()],
        ),
        (
            trimmed.to_string(),
            vec![
                "wikileaks".to_string(),
                "loc".to_string(),
                "documentcloud".to_string(),
            ],
        ),
        (
            trimmed.to_string(),
            vec![
                "hn".to_string(),
                "github".to_string(),
                "arxiv".to_string(),
                "openalex".to_string(),
            ],
        ),
    ]
}

impl ResearchOptions {
    /// An explicit CLI budget. Keep requested sources, transport and privacy choices.
    pub fn lite(mut self) -> Self {
        self.limit = self.limit.clamp(1, 4);
        self.crawl_top = self.crawl_top.min(2).min(self.limit);
        self.auto_research = false;
        self.rerank_with_liquid = false;
        self.max_markdown_chars = self.max_markdown_chars.min(6000);
        self
    }

    fn pivots(&self, query: &str) -> Vec<(String, Vec<String>)> {
        if self.auto_research {
            generate_hidden_gem_pivots(query)
        } else {
            Vec::new()
        }
    }
}

// Keep link targets whole. A clipped or rewritten URL is a different citation.
fn link(raw: &str) -> Option<url::Url> {
    if raw.len() > 512 || raw.trim() != raw || sanitize_external_text(raw, 512) != raw {
        return None;
    }
    validate_url_syntax(raw, false).ok()
}

/// Compact triage only. A fetched passage is a candidate, never an endorsement.
pub fn lite_report(dossier: &ResearchDossier) -> serde_json::Value {
    use serde_json::json;
    let mut candidates = Vec::new();
    for hit in dossier.hits.iter().take(4) {
        let Some(requested) = link(&hit.url) else {
            continue;
        };
        let page = dossier.crawled_pages.iter().find(|p| {
            (200..300).contains(&p.status)
                && link(&p.url).as_ref() == Some(&requested)
                && p.injection_warnings.is_empty()
        });
        let excerpt = page.and_then(|p| {
            crate::answer::extract_bm25_highlights(&dossier.query, &p.markdown, 1)
                .pop()
                .filter(|x| x.trim() != p.markdown.trim())
                .map(|x| (p, x))
        });
        let (kind, target, title, text) = match excerpt {
            Some((p, body)) => ("passage", &p.final_url, &p.title, body),
            None => (
                "lead",
                &hit.url,
                &hit.title,
                sanitize_external_text(&hit.snippet, 160),
            ),
        };
        let Some(mut identity) = link(target) else {
            continue;
        };
        identity.set_fragment(None);
        let row = json!({
            "kind":kind,"url":target,
            "title":sanitize_external_text(title, 80),
            "source":sanitize_external_text(&hit.source, 32),
            "text":wrap_untrusted_content(kind,&text),
        });
        candidates.push((kind == "lead", identity, row));
    }
    // Prefer a fetched passage to an earlier lead for the same destination.
    candidates.sort_by_key(|entry| entry.0);
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for (_, identity, row) in candidates {
        if seen.contains(&identity) {
            continue;
        }
        // Allow room for the envelope and counters even after JSON escaping.
        rows.push(row);
        if serde_json::to_vec(&rows)
            .expect("JSON values serialize")
            .len()
            > 3500
        {
            rows.pop();
        } else {
            seen.insert(identity);
        }
    }
    json!({
        "safety_notice":UNTRUSTED_DATA_NOTICE,
        "omitted_hits":dossier.hits.len()-rows.len(),
        "failed_sources":dossier.diagnostics.iter().filter(|d| !d.ok).count(),
        "sources":rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> ResearchDossier {
        let hit = json!({"url":"https://example.org","title":"Study","source":"papers","score":1.0,
            "category":"article","snippet":"An unverified lead"});
        let page = json!({"url":"https://example.org/","final_url":"https://example.org/article",
            "status":200,"title":"Study","content_type":"text/html","links":[],"media":[],
            "fetch_tier":"http","used_browser_fallback":false,"used_archive_fallback":false,
            "js_heavy_detected":false,"injection_warnings":[],"elapsed_ms":2,"untrusted_source":true,
            "safety_notice":UNTRUSTED_DATA_NOTICE,
            "markdown": "Trial participants reported shorter travel times after a bus route was added. ".repeat(160)});
        serde_json::from_value(json!({"query":"travel times","safety_notice":UNTRUSTED_DATA_NOTICE,
            "hits":[hit],"crawled_pages":[page],"diagnostics":[],"sources_queried":[],"elapsed_ms":1,
            "reranked_with_liquid":false})).unwrap()
    }

    #[test]
    fn no_auto_prevents_pivots_even_with_hidden_ranking() {
        let normal = ResearchOptions::default();
        assert!(!normal.pivots("a query").is_empty());
        let mut small = normal.clone().lite();
        assert_eq!((small.limit, small.crawl_top), (4, 2));
        assert!(
            small.hidden_gems && !small.rerank_with_liquid && small.pivots("a query").is_empty()
        );
        small.crawl_top = 0;
        small.private_mode = true;
        small.use_tor = true;
        let private = small.lite();
        assert!(private.private_mode && private.use_tor && private.crawl_top == 0);
    }

    #[test]
    fn lead_is_never_presented_as_read_evidence() {
        let mut d = fixture();
        d.crawled_pages[0].title = "Updated title".into();
        let report = lite_report(&d);
        let src = &report["sources"][0];
        assert_eq!(src["kind"], "passage");
        assert_eq!(src["title"], "Updated title");
        assert_eq!(src["url"], "https://example.org/article");
        assert!(src["text"].as_str().unwrap().contains("travel times"));
        let full = serde_json::to_vec(&d).unwrap().len();
        let small = report.to_string().len();
        assert!(small * 4 < full);
        eprintln!("fixture bytes: {full} full, {small} lite");
        for state in ["failed", "unrelated", "unmatched", "flagged"] {
            let mut d = fixture();
            let page = &mut d.crawled_pages[0];
            match state {
                "failed" => page.status = 404,
                "unrelated" => {
                    page.markdown = "This document reports a different subject altogether.".into()
                }
                "unmatched" => page.url = "https://example.org/else".into(),
                _ => page.injection_warnings.push("warning".into()),
            }
            assert_eq!(lite_report(&d)["sources"][0]["kind"], "lead");
        }
        d.hits.clear();
        assert_eq!(lite_report(&d)["sources"], json!([]));
    }

    #[test]
    fn passage_beats_unread_duplicate_without_repeating_whole_pages() {
        let mut d = fixture();
        let mut lead = d.hits[0].clone();
        lead.url = d.crawled_pages[0].final_url.clone();
        d.hits.insert(0, lead);
        let report = lite_report(&d);
        assert_eq!(report["sources"][0]["kind"], "passage");
        assert_eq!(report["omitted_hits"], 1);
        d.crawled_pages[0].markdown =
            "Travel times for passengers fell after a new route opened in October.".into();
        let report = lite_report(&d);
        assert!(
            report["sources"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["kind"] == "lead")
        );
        assert!(!report.to_string().contains("new route"));
    }

    #[test]
    fn whole_links_distinct_destinations_and_bounded_json() {
        let mut d = fixture();
        d.hits.push(d.hits[0].clone());
        assert_eq!(lite_report(&d)["omitted_hits"], 1);
        let prefix = "https://example.org/";
        d.hits[0].url = format!("{prefix}{}", "x".repeat(512 - prefix.len()));
        d.hits[1].url = format!("{}x", d.hits[0].url);
        let r = lite_report(&d);
        assert_eq!(r["omitted_hits"], 1);
        assert_eq!(r["sources"][0]["url"], d.hits[0].url);
        d.hits = (0..20)
            .map(|i| {
                let mut h = d.hits[0].clone();
                h.url = format!("{prefix}{i}");
                h.title = "🌲".repeat(100);
                h.snippet = "東京\n\"".repeat(200);
                h
            })
            .collect();
        let r = lite_report(&d);
        assert!(r.to_string().len() <= 4096);
        let rows = r["sources"].as_array().unwrap();
        assert!(!rows.is_empty() && rows.len() <= 4);
        assert_eq!(rows[0]["title"].as_str().unwrap().chars().count(), 80);
        assert!(
            rows[0]["text"]
                .as_str()
                .unwrap()
                .contains("[BEGIN UNTRUSTED")
        );
    }
}
