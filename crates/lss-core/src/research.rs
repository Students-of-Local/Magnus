use futures::stream::{self, StreamExt};
use std::time::Instant;

use crate::config::Config;
use crate::crawl::{ScrapeOptions, scrape_url};
use crate::error::Result;
use crate::liquid;
use crate::proxy::ProxyPool;
use crate::search::{SearchOptions, fuse_rrf_for_query, meta_search};
use crate::security::UNTRUSTED_DATA_NOTICE;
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

fn automatic_pivots(query: &str, opts: &ResearchOptions) -> Vec<(String, Vec<String>)> {
    if crate::search::preserve_source_order(&opts.sources)
        || crate::search::frontier::selected(&opts.sources)
        || crate::search::youtube::selected(&opts.sources)
        || crate::search::archives::dated(&opts.sources)
        || crate::search::law_lookup(&opts.sources)
        || !(opts.auto_research || opts.hidden_gems)
    {
        return Vec::new();
    }
    generate_hidden_gem_pivots(query)
}

#[test]
fn frontier_suppresses_all_generated_queries() {
    let mut opts = ResearchOptions::default();
    assert!(!automatic_pivots("test", &opts).is_empty());
    for source in ["builtin:recent", "builtin:places", "builtin:news"] {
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
