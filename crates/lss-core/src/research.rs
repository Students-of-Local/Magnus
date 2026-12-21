use futures::stream::{self, StreamExt};
use std::time::Instant;

use crate::config::Config;
use crate::crawl::{ScrapeOptions, scrape_url};
use crate::error::Result;
use crate::liquid;
use crate::proxy::ProxyPool;
use crate::search::{SearchOptions, fuse_rrf_for_query, meta_search};
use crate::security::UNTRUSTED_DATA_NOTICE;
use crate::types::{
    CrawlAttempt, CrawlOutcome, ResearchCoverage, ResearchDossier, ScrapeResult, SearchHit,
    SearchResponse,
};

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

fn automatic_pivots(query: &str, opts: &ResearchOptions) -> Vec<(String, Vec<String>)> {
    if crate::search::preserve_source_order(&opts.sources)
        || crate::search::frontier::selected(&opts.sources)
        || crate::search::youtube::selected(&opts.sources)
        || crate::search::archives::dated(&opts.sources)
        || crate::search::law_lookup(&opts.sources)
        || !opts.auto_research
    {
        return Vec::new();
    }
    generate_hidden_gem_pivots(query)
}

#[test]
fn frontier_suppresses_all_generated_queries() {
    let mut opts = ResearchOptions::default();
    assert!(!automatic_pivots("test", &opts).is_empty());
    for source in [
        "builtin:recent",
        "builtin:places",
        "builtin:news",
        "x",
        "TWITTER",
    ] {
        opts.sources = vec![source.into()];
        assert!(automatic_pivots("test", &opts).is_empty());
        assert!(!rank_research("test", vec![vec![]], &opts).1);
    }
    opts.sources = vec!["builtin:wiki:en:ja".into()];
    assert!(automatic_pivots("test", &opts).is_empty());
    opts.sources = vec!["reddit:rust".into()];
    assert!(automatic_pivots("test", &opts).is_empty());
    opts.sources = vec!["builtin:wayback".into()];
    assert!(automatic_pivots("test", &opts).is_empty());
    assert!(!rank_research("test", vec![vec![]], &opts).1);
    opts.sources = vec!["builtin:youtube".into()];
    assert!(automatic_pivots("test", &opts).is_empty());
    opts.sources = vec!["builtin:frontier".into()];
    assert!(automatic_pivots("test", &opts).is_empty());
    opts.sources.push("all".into());
    assert!(automatic_pivots("test", &opts).is_empty());
}

fn rank_research(
    query: &str,
    mut lists: Vec<Vec<SearchHit>>,
    opts: &ResearchOptions,
) -> (Vec<SearchHit>, bool) {
    let fixed = crate::search::preserve_source_order(&opts.sources)
        || crate::search::archives::dated(&opts.sources);
    let hits = if fixed || crate::search::frontier::selected(&opts.sources) {
        lists.remove(0)
    } else {
        fuse_rrf_for_query(query, lists, opts.hidden_gems)
    };
    (hits, !fixed && opts.rerank_with_liquid)
}

#[test]
fn editions_keep_provider_order_and_skip_liquid() {
    let opts = ResearchOptions {
        sources: vec!["builtin:wiki:en:ja".into()],
        ..Default::default()
    };
    let hits = ["東京", "Tokyo"].map(|title| {
        serde_json::from_value(serde_json::json!({
            "title":title,"url":format!("https://ja.wikipedia.org/wiki/{title}"),
            "source":"builtin:wiki:en:ja","snippet":"","category":"encyclopedia","score":0.0
        }))
        .unwrap()
    });
    let (ranked, allow) = rank_research("Tokyo", vec![hits.into()], &opts);
    assert_eq!(ranked[0].title, "東京");
    assert!(!allow);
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
        let pivots = automatic_pivots(query, opts);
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

    let mut coverage = ResearchCoverage::default();
    for res in successful_pivots(pivot_results, &mut coverage) {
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

    let (mut fused, allow_rerank) = rank_research(query, all_lists, opts);
    let mut reranked_with_liquid = false;

    if allow_rerank && !fused.is_empty() && liquid::check_health(&cfg.liquid).await {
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
    let to_crawl: Vec<_> = fused
        .iter()
        .take(opts.crawl_top.min(10))
        .enumerate()
        .filter(|(_, h)| crate::http::may_read(&h.url))
        .map(|(i, h)| (i, h.url.clone()))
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

    let results = stream::iter(to_crawl)
        .map(|(i, u)| {
            let opts = &scrape_opts;
            async move {
                (
                    i + 1,
                    crate::http::AUTOMATIC_READ
                        .scope((), scrape_url(&u, cfg, proxy_pool, opts))
                        .await,
                )
            }
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
    let crawled_pages = record_crawls(results, &mut coverage);

    Ok(ResearchDossier {
        safety_notice: UNTRUSTED_DATA_NOTICE.to_string(),
        query: query.to_string(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        sources_queried,
        reranked_with_liquid,
        hits: fused,
        coverage: Some(coverage),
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

#[test]
fn auto_research_alone_controls_generated_queries() {
    for auto_research in [false, true] {
        for hidden_gems in [false, true] {
            let mut opts = ResearchOptions {
                auto_research,
                hidden_gems,
                sources: vec!["github".into()],
                ..Default::default()
            };
            assert_eq!(!automatic_pivots("SQLite", &opts).is_empty(), auto_research);
            opts.sources = vec!["builtin:recent".into()];
            assert!(automatic_pivots("SQLite", &opts).is_empty());
        }
    }
}

fn successful_pivots(
    results: Vec<Result<SearchResponse>>,
    coverage: &mut ResearchCoverage,
) -> impl Iterator<Item = SearchResponse> {
    coverage.pivots_attempted = results.len();
    coverage.pivots_failed = results.iter().filter(|r| r.is_err()).count();
    results.into_iter().flatten()
}

fn record_crawls(
    mut results: Vec<(usize, Result<ScrapeResult>)>,
    coverage: &mut ResearchCoverage,
) -> Vec<ScrapeResult> {
    results.sort_by_key(|(rank, _)| *rank);
    let mut pages = vec![];
    for (rank, result) in results {
        let result = match result {
            Err(_) => CrawlOutcome::Failed,
            Ok(extract) => {
                let page = pages.len() + 1;
                let status = if !(200..300).contains(&extract.status) {
                    CrawlOutcome::HttpError { page }
                } else if extract.markdown.trim().is_empty() {
                    CrawlOutcome::Empty { page }
                } else {
                    CrawlOutcome::Extracted { page }
                };
                pages.push(extract);
                status
            }
        };
        coverage.crawls.push(CrawlAttempt { rank, result });
    }
    pages
}

#[test]
fn coverage_preserves_ranks_and_distinguishes_fetch_and_provider_failures() {
    use serde_json::{from_value, json, to_value};
    let page = |status: u16, markdown: &str| {
        Ok(from_value(json!({
        "safety_notice":"","url":"","final_url":"","status":status,"content_type":"","title":"",
        "markdown":markdown,"links":[],"media":[],"fetch_tier":"","used_browser_fallback":false,
        "used_archive_fallback":false,"js_heavy_detected":false,"elapsed_ms":1,"untrusted_source":true
    })).unwrap())
    };
    let old = json!({"safety_notice":"","query":"","elapsed_ms":0,"hits":[],"reranked_with_liquid":false,
        "sources_queried":[],"crawled_pages":[],"diagnostics":[{"ok":false,"source":"github","elapsed_ms":1,"hit_count":0}]});
    let mut dossier = from_value::<ResearchDossier>(old.clone()).unwrap();
    assert!(dossier.coverage.is_none());
    let mut coverage = ResearchCoverage::default();
    let mut res = old;
    res["total_hits"] = json!(0);
    let failure = || crate::error::LssError::Config("private detail".into());
    let mut pivots = successful_pivots(
        vec![Err(failure()), Ok(from_value(res).unwrap())],
        &mut coverage,
    );
    assert!(!pivots.next().unwrap().diagnostics[0].ok);
    assert!(pivots.next().is_none());
    drop(pivots);
    dossier.crawled_pages = record_crawls(
        vec![
            (4, page(200, "extract")),
            (2, Err(failure())),
            (3, page(200, "   ")),
            (1, page(404, "error")),
            (5, page(503, "")),
            (6, page(199, "early")),
            (7, page(201, "created")),
            (8, page(299, "success")),
            (9, page(300, "choices")),
        ],
        &mut coverage,
    );
    assert_eq!(dossier.crawled_pages[2].markdown, "extract");
    dossier.coverage = Some(coverage);
    let data = to_value(&dossier).unwrap();
    assert_eq!(
        data["coverage"],
        json!({"pivots_attempted":2,"pivots_failed":1,"crawls":[
            {"rank":1,"page":1,"outcome":"http_error"},{"rank":2,"outcome":"failed"},
            {"rank":3,"page":2,"outcome":"empty"},{"rank":4,"page":3,"outcome":"extracted"},
            {"rank":5,"page":4,"outcome":"http_error"},
            {"rank":6,"page":5,"outcome":"http_error"},{"rank":7,"page":6,"outcome":"extracted"},
            {"rank":8,"page":7,"outcome":"extracted"},{"rank":9,"page":8,"outcome":"http_error"}
        ]})
    );
    assert!(!data.to_string().contains("private detail"));
    assert!(from_value::<ResearchDossier>(data).is_ok());
}
