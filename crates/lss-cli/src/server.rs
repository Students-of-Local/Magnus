use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use lss_core::answer::{AnswerOptions, SimilarOptions, answer_query, find_similar};
use lss_core::config::Config;
use lss_core::crawl::{CrawlOptions, ScrapeOptions, crawl_site, map_site, scrape_url};
use lss_core::debrid;
use lss_core::error::LssError;
use lss_core::extract::{ExtractOptions, extract_structured};
use lss_core::liquid::{self, DecisionRequest};
use lss_core::media;
use lss_core::proxy::ProxyPool;
use lss_core::reddit;
use lss_core::research::{ResearchOptions, deep_research};
use lss_core::search::{SearchOptions, meta_search};
use lss_core::security::constant_time_eq;
use lss_core::x;
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    proxies: ProxyPool,
    auth_token: Option<Arc<String>>,
}

pub async fn run_server(bind: SocketAddr, cfg: Config) -> lss_core::error::Result<()> {
    let auth_token = std::env::var("LSS_SERVER_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(Arc::new);

    let allow_unauth_lan = std::env::var("LSS_ALLOW_UNAUTHENTICATED_LAN")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));

    if !bind.ip().is_loopback() && auth_token.is_none() && !allow_unauth_lan {
        return Err(LssError::Config(format!(
            "refusing to bind unauthenticated server on non-loopback address {bind}: set LSS_SERVER_TOKEN (recommended) or bind to 127.0.0.1"
        )));
    }

    let proxies = ProxyPool::new(cfg.proxy.clone(), cfg.network.clone());
    let _ = proxies.load_cache().await;
    let state = AppState {
        cfg: Arc::new(cfg),
        proxies,
        auth_token,
    };

    let api_routes = Router::new()
        .route("/v1/search", post(api_search))
        .route("/v1/answer", post(api_answer))
        .route("/v1/similar", post(api_similar))
        .route("/v1/extract", post(api_extract))
        .route("/v1/research", post(api_research))
        .route("/v1/scrape", post(api_scrape))
        .route("/v1/crawl", post(api_crawl))
        .route("/v1/map", post(api_map))
        .route("/v1/x/search", post(api_x_search))
        .route("/v1/x/post", post(api_x_post))
        .route("/v1/x/thread", post(api_x_thread))
        .route("/v1/x/article", post(api_x_article))
        .route("/v1/reddit/search", post(api_reddit_search))
        .route("/v1/reddit/sub", post(api_reddit_sub))
        .route("/v1/reddit/thread", post(api_reddit_thread))
        .route("/v1/media/search", post(api_media_search))
        .route("/v1/media/transcript", post(api_media_transcript))
        .route("/v1/decide", post(api_decide))
        .route("/v1/ingest", post(api_ingest))
        .route("/v1/ocr", post(api_ocr))
        .route("/v1/index", post(api_index))
        .route("/v1/recall", post(api_recall))
        .route("/v1/scan", post(api_scan))
        .route("/v1/debrid/resolve", post(api_debrid_resolve))
        .route("/v1/sources", get(api_sources_list).post(api_sources_add))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_bearer_auth,
        ));

    let app = Router::new()
        .route("/health", get(health))
        .merge(api_routes)
        .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
        .layer(middleware::from_fn(security_headers))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .map_err(|e| LssError::Io {
            path: bind.to_string(),
            message: e.to_string(),
        })?;
    eprintln!("local-studio-search HTTP server listening on http://{bind}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .map_err(|e| LssError::Upstream {
            provider: "server".to_string(),
            message: e.to_string(),
        })
}

async fn require_bearer_auth(State(st): State<AppState>, req: Request, next: Next) -> Response {
    if let Some(expected) = st.auth_token.as_deref() {
        let provided = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .map(str::trim);
        let authorized =
            provided.is_some_and(|tok| constant_time_eq(tok.as_bytes(), expected.as_bytes()));
        if !authorized {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "error": "missing or invalid Authorization: Bearer token",
                    "code": "unauthorized"
                })),
            )
                .into_response();
        }
    }
    next.run(req).await
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut resp = next.run(req).await;
    let headers = resp.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, max-age=0"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}

async fn health() -> Json<Value> {
    Json(
        json!({ "ok": true, "service": "local-studio-search", "version": env!("CARGO_PKG_VERSION") }),
    )
}

fn err_resp(e: LssError) -> (StatusCode, Json<Value>) {
    let status = match e {
        LssError::InvalidUrl { .. } | LssError::InvalidArgument { .. } => StatusCode::BAD_REQUEST,
        LssError::SsrfBlocked { .. } | LssError::ChallengeBlocked { .. } => StatusCode::FORBIDDEN,
        LssError::MissingCredential { .. } => StatusCode::UNAUTHORIZED,
        LssError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::BAD_GATEWAY,
    };
    (
        status,
        Json(json!({ "error": e.to_string(), "code": e.code() })),
    )
}

#[derive(Deserialize)]
struct SearchBody {
    query: String,
    #[serde(default)]
    sources: Vec<String>,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default)]
    time_range: Option<String>,
    #[serde(default)]
    use_proxy: bool,
    #[serde(default)]
    rerank: bool,
    #[serde(default)]
    hidden_gems: bool,
    #[serde(default = "default_source_timeout")]
    source_timeout_ms: u64,
    #[serde(default)]
    no_cache: bool,
    #[serde(default)]
    private_mode: bool,
    #[serde(default)]
    use_tor: bool,
    #[serde(default)]
    include_domains: Vec<String>,
    #[serde(default)]
    exclude_domains: Vec<String>,
    #[serde(default)]
    filetype: Option<String>,
    #[serde(default)]
    with_highlights: bool,
}

fn default_limit() -> usize {
    12
}
fn default_source_timeout() -> u64 {
    3000
}

async fn api_search(
    State(st): State<AppState>,
    Json(body): Json<SearchBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let opts = SearchOptions {
        sources: if body.sources.is_empty() {
            st.cfg.search.default_sources.clone()
        } else {
            body.sources
        },
        limit: body.limit,
        time_range: body.time_range,
        use_proxy: body.use_proxy,
        rerank_with_liquid: body.rerank,
        hidden_gems: body.hidden_gems,
        source_timeout_ms: body.source_timeout_ms,
        no_cache: body.no_cache,
        private_mode: body.private_mode,
        use_tor: body.use_tor,
        include_domains: body.include_domains,
        exclude_domains: body.exclude_domains,
        filetype: body.filetype,
        with_highlights: body.with_highlights,
    };
    meta_search(&body.query, &st.cfg, Some(&st.proxies), &opts)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct AnswerBody {
    query: String,
    #[serde(default)]
    sources: Vec<String>,
    #[serde(default = "default_max_sources")]
    max_sources: usize,
    #[serde(default = "default_max_passages")]
    max_passages: usize,
    #[serde(default)]
    include_domains: Vec<String>,
    #[serde(default)]
    exclude_domains: Vec<String>,
    #[serde(default)]
    use_proxy: bool,
    #[serde(default)]
    private_mode: bool,
    #[serde(default)]
    use_tor: bool,
}
fn default_max_sources() -> usize {
    5
}
fn default_max_passages() -> usize {
    6
}

async fn api_answer(
    State(st): State<AppState>,
    Json(body): Json<AnswerBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let opts = AnswerOptions {
        sources: if body.sources.is_empty() {
            vec!["gems".to_string()]
        } else {
            body.sources
        },
        max_sources: body.max_sources,
        max_passages: body.max_passages,
        include_domains: body.include_domains,
        exclude_domains: body.exclude_domains,
        use_proxy: body.use_proxy,
        private_mode: body.private_mode,
        use_tor: body.use_tor,
        hidden_gems: true,
    };
    answer_query(&body.query, &st.cfg, Some(&st.proxies), &opts)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct SimilarBody {
    url: String,
    #[serde(default)]
    sources: Vec<String>,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default)]
    include_same_domain: bool,
    #[serde(default)]
    use_proxy: bool,
    #[serde(default)]
    private_mode: bool,
    #[serde(default)]
    use_tor: bool,
}

async fn api_similar(
    State(st): State<AppState>,
    Json(body): Json<SimilarBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let opts = SimilarOptions {
        sources: if body.sources.is_empty() {
            vec!["gems".to_string()]
        } else {
            body.sources
        },
        limit: body.limit,
        include_same_domain: body.include_same_domain,
        use_proxy: body.use_proxy,
        private_mode: body.private_mode,
        use_tor: body.use_tor,
    };
    find_similar(&body.url, &st.cfg, Some(&st.proxies), &opts)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct ExtractBody {
    url: String,
    #[serde(default)]
    fields: Vec<String>,
    #[serde(default)]
    use_browser: bool,
    #[serde(default)]
    use_proxy: bool,
    #[serde(default)]
    private_mode: bool,
    #[serde(default)]
    use_tor: bool,
}

async fn api_extract(
    State(st): State<AppState>,
    Json(body): Json<ExtractBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let opts = ExtractOptions {
        fields: if body.fields.is_empty() {
            ExtractOptions::default().fields
        } else {
            body.fields
        },
        use_browser: body.use_browser,
        use_proxy: body.use_proxy,
        private_mode: body.private_mode,
        use_tor: body.use_tor,
    };
    extract_structured(&body.url, &st.cfg, Some(&st.proxies), &opts)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct ResearchBody {
    query: String,
    #[serde(default)]
    sources: Vec<String>,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default = "default_crawl_top")]
    crawl_top: usize,
    #[serde(default = "default_true")]
    auto_research: bool,
    #[serde(default = "default_true")]
    hidden_gems: bool,
    #[serde(default = "default_true")]
    rerank: bool,
    #[serde(default)]
    use_proxy: bool,
    #[serde(default)]
    private_mode: bool,
    #[serde(default)]
    use_tor: bool,
    #[serde(default)]
    use_browser: bool,
}

fn default_crawl_top() -> usize {
    4
}
fn default_true() -> bool {
    true
}

async fn api_research(
    State(st): State<AppState>,
    Json(body): Json<ResearchBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let opts = ResearchOptions {
        sources: if body.sources.is_empty() {
            vec!["gems".to_string()]
        } else {
            body.sources
        },
        limit: body.limit,
        crawl_top: body.crawl_top,
        auto_research: body.auto_research,
        hidden_gems: body.hidden_gems,
        rerank_with_liquid: body.rerank,
        use_proxy: body.use_proxy,
        private_mode: body.private_mode,
        use_tor: body.use_tor,
        use_browser: body.use_browser,
        max_markdown_chars: 16_000,
    };
    deep_research(&body.query, &st.cfg, Some(&st.proxies), &opts)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct ScrapeBody {
    url: String,
    #[serde(default)]
    use_browser: bool,
    #[serde(default = "default_true")]
    fallback_archive: bool,
    #[serde(default)]
    use_proxy: bool,
    #[serde(default)]
    private_mode: bool,
    #[serde(default)]
    use_tor: bool,
    #[serde(default = "default_md_chars")]
    max_markdown_chars: usize,
    #[serde(default)]
    include_raw_html: bool,
}

fn default_md_chars() -> usize {
    32_000
}

async fn api_scrape(
    State(st): State<AppState>,
    Json(body): Json<ScrapeBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let opts = ScrapeOptions {
        use_browser: body.use_browser,
        fallback_archive: body.fallback_archive,
        use_proxy: body.use_proxy,
        private_mode: body.private_mode,
        use_tor: body.use_tor,
        max_markdown_chars: body.max_markdown_chars,
        include_raw_html: body.include_raw_html,
    };
    scrape_url(&body.url, &st.cfg, Some(&st.proxies), &opts)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct CrawlBody {
    url: String,
    #[serde(default = "default_depth")]
    max_depth: usize,
    #[serde(default = "default_max_pages")]
    max_pages: usize,
    #[serde(default)]
    include_prefix: Option<String>,
    #[serde(default)]
    exclude_prefix: Option<String>,
}

fn default_depth() -> usize {
    2
}
fn default_max_pages() -> usize {
    15
}

async fn api_crawl(
    State(st): State<AppState>,
    Json(body): Json<CrawlBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let opts = CrawlOptions {
        max_depth: body.max_depth,
        max_pages: body.max_pages,
        include_prefix: body.include_prefix,
        exclude_prefix: body.exclude_prefix,
        ..CrawlOptions::default()
    };
    crawl_site(&body.url, &st.cfg, Some(&st.proxies), &opts)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct MapBody {
    url: String,
    #[serde(default = "default_map_limit")]
    limit: usize,
}

fn default_map_limit() -> usize {
    100
}

async fn api_map(
    State(st): State<AppState>,
    Json(body): Json<MapBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    map_site(&body.url, &st.cfg, body.limit)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct XSearchBody {
    query: String,
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default)]
    latest: bool,
    #[serde(default = "default_one")]
    max_pages: usize,
}

fn default_one() -> usize {
    1
}

async fn api_x_search(
    State(st): State<AppState>,
    Json(body): Json<XSearchBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let opts = x::XSearchOptions {
        limit: body.limit,
        latest: body.latest,
        max_pages: body.max_pages,
    };
    x::search_x_with_options(&body.query, &opts, &st.cfg, Some(&st.proxies))
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct XTargetBody {
    target: String,
    #[serde(default = "default_thread_depth")]
    max_depth: usize,
}

fn default_thread_depth() -> usize {
    20
}

async fn api_x_post(
    State(st): State<AppState>,
    Json(body): Json<XTargetBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    x::fetch_post(&body.target, &st.cfg)
        .await
        .map(|post| {
            Json(json!({
                "safety_notice": lss_core::security::UNTRUSTED_DATA_NOTICE,
                "post": post
            }))
        })
        .map_err(err_resp)
}

async fn api_x_thread(
    State(st): State<AppState>,
    Json(body): Json<XTargetBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    x::fetch_thread(&body.target, body.max_depth, &st.cfg)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

async fn api_x_article(
    State(st): State<AppState>,
    Json(body): Json<XTargetBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    x::fetch_article(&body.target, &st.cfg)
        .await
        .map(|(post, article)| {
            Json(json!({
                "safety_notice": lss_core::security::UNTRUSTED_DATA_NOTICE,
                "post": post,
                "article": article
            }))
        })
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct RedditSearchBody {
    query: String,
    #[serde(default)]
    subreddit: Option<String>,
    #[serde(default = "default_reddit_sort")]
    sort: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_reddit_sort() -> String {
    "relevance".to_string()
}

async fn api_reddit_search(
    State(st): State<AppState>,
    Json(body): Json<RedditSearchBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    reddit::search_reddit(
        &body.query,
        body.subreddit.as_deref(),
        &body.sort,
        body.limit,
        &st.cfg,
    )
    .await
    .map(|r| Json(json!(r)))
    .map_err(err_resp)
}

#[derive(Deserialize)]
struct RedditSubBody {
    subreddit: String,
    #[serde(default = "default_sub_sort")]
    sort: String,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_sub_sort() -> String {
    "hot".to_string()
}

async fn api_reddit_sub(
    State(st): State<AppState>,
    Json(body): Json<RedditSubBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    reddit::fetch_subreddit(&body.subreddit, &body.sort, body.limit, &st.cfg)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct RedditThreadBody {
    target: String,
    #[serde(default = "default_thread_limit")]
    limit: usize,
}

fn default_thread_limit() -> usize {
    30
}

async fn api_reddit_thread(
    State(st): State<AppState>,
    Json(body): Json<RedditThreadBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    reddit::fetch_thread(&body.target, body.limit, &st.cfg)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct MediaSearchBody {
    query: String,
    #[serde(default = "default_media_platform")]
    platform: String,
    #[serde(default = "default_media_limit")]
    limit: usize,
}

fn default_media_platform() -> String {
    "ytsearch".to_string()
}
fn default_media_limit() -> usize {
    8
}

async fn api_media_search(
    State(st): State<AppState>,
    Json(body): Json<MediaSearchBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    media::search_media_platform(&body.query, &body.platform, body.limit, None, &st.cfg.media)
        .await
        .map(|items| {
            Json(json!({
                "safety_notice": lss_core::security::UNTRUSTED_DATA_NOTICE,
                "items": items
            }))
        })
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct TranscriptBody {
    url: String,
    #[serde(default = "default_lang")]
    lang: String,
    #[serde(default)]
    query: Option<String>,
}

fn default_lang() -> String {
    "en".to_string()
}

async fn api_media_transcript(
    State(st): State<AppState>,
    Json(body): Json<TranscriptBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    media::fetch_transcript_with_query(
        &body.url,
        &body.lang,
        body.query.as_deref(),
        None,
        &st.cfg.media,
    )
    .await
    .map(|t| Json(json!(t)))
    .map_err(err_resp)
}

async fn api_decide(
    State(st): State<AppState>,
    Json(body): Json<DecisionRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    liquid::decide(&body, &st.cfg.liquid)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct IngestBody {
    target: String,
    #[serde(default)]
    query: Option<String>,
    #[serde(default = "default_chunk_tokens")]
    chunk_tokens: usize,
    #[serde(default = "default_top_chunks")]
    top_chunks: usize,
    #[serde(default = "default_md_chars")]
    max_markdown_chars: usize,
    #[serde(default)]
    private_mode: bool,
    #[serde(default)]
    use_tor: bool,
    #[serde(default)]
    use_proxy: bool,
}

fn default_chunk_tokens() -> usize {
    400
}
fn default_top_chunks() -> usize {
    12
}

async fn api_ingest(
    State(st): State<AppState>,
    Json(body): Json<IngestBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let opts = lss_core::ingest::IngestOptions {
        query: body.query,
        chunk_tokens: body.chunk_tokens,
        top_chunks: body.top_chunks,
        max_markdown_chars: body.max_markdown_chars,
        private_mode: body.private_mode,
        use_tor: body.use_tor,
        use_proxy: body.use_proxy,
    };
    lss_core::ingest::ingest_target(&body.target, &st.cfg, Some(&st.proxies), &opts)
        .await
        .map(|r| Json(json!(r)))
        .map_err(err_resp)
}

#[derive(Deserialize)]
struct ScanBody {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    path: Option<String>,
}

async fn api_scan(Json(body): Json<ScanBody>) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if let Some(t) = body.text {
        let rep = lss_core::scanner::scan_bytes(t.as_bytes(), "<api_text>", None);
        return Ok(Json(json!(rep)));
    }
    if let Some(p) = body.path {
        let rep = lss_core::scanner::scan_path(std::path::Path::new(&p), None).map_err(err_resp)?;
        return Ok(Json(json!(rep)));
    }
    Err(err_resp(LssError::InvalidArgument {
        field: "text|path".to_string(),
        message: "provide 'text' or 'path' to scan".to_string(),
    }))
}

#[derive(Deserialize)]
struct DebridBody {
    input: String,
    #[serde(default)]
    provider: Option<String>,
}

async fn api_debrid_resolve(
    State(st): State<AppState>,
    Json(body): Json<DebridBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    debrid::resolve_link(
        &body.input,
        body.provider.as_deref(),
        &st.cfg.debrid,
        &st.cfg.network,
    )
    .await
    .map(|r| Json(json!(r)))
    .map_err(err_resp)
}

async fn api_sources_list() -> Json<Value> {
    let list: Vec<_> = lss_core::search::custom_sources::load_custom_sources()
        .into_iter()
        .map(|s| s.redacted())
        .collect();
    Json(json!({ "count": list.len(), "sources": list }))
}

async fn api_sources_add(
    Json(spec): Json<lss_core::search::custom_sources::CustomSourceSpec>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (saved, path) =
        lss_core::search::custom_sources::upsert_custom_source(spec).map_err(err_resp)?;
    Ok(Json(json!({
        "ok": true,
        "source": saved.redacted(),
        "registry_path": path
    })))
}

#[derive(Deserialize)]
struct OcrBody {
    path: String,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default = "default_max_ocr_pages")]
    max_pages: usize,
    #[serde(default)]
    json_schema: Option<String>,
}
fn default_max_ocr_pages() -> usize {
    8
}

async fn api_ocr(
    State(st): State<AppState>,
    Json(body): Json<OcrBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let bytes = tokio::fs::read(&body.path).await.map_err(|e| {
        err_resp(LssError::Io {
            path: body.path.clone(),
            message: e.to_string(),
        })
    })?;
    let mode = match body.mode.as_deref().unwrap_or("transcribe") {
        "grounding" | "layout" => lss_core::ocr::OcrMode::Grounding,
        "table" => lss_core::ocr::OcrMode::Table,
        "formula" => lss_core::ocr::OcrMode::Formula,
        _ => lss_core::ocr::OcrMode::Transcribe,
    };
    let opts = lss_core::ocr::OcrOptions {
        mode,
        max_pages: body.max_pages,
        json_schema: body.json_schema,
        ..Default::default()
    };
    let res = if bytes.starts_with(b"%PDF-") {
        lss_core::ocr::ocr_pdf_bytes(&bytes, &st.cfg.ocr, &opts).await
    } else {
        lss_core::ocr::ocr_image_bytes(&bytes, "image/png", &st.cfg.ocr, &opts).await
    };
    res.map(|r| Json(json!(r))).map_err(err_resp)
}

#[derive(Deserialize)]
struct IndexBody {
    target: String,
    #[serde(default)]
    collection: Option<String>,
    #[serde(default = "default_chunk_tokens")]
    chunk_tokens: usize,
    #[serde(default)]
    private_mode: bool,
    #[serde(default)]
    use_tor: bool,
    #[serde(default)]
    use_proxy: bool,
}

async fn api_index(
    State(st): State<AppState>,
    Json(body): Json<IndexBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let opts = lss_core::ingest::IngestOptions {
        chunk_tokens: body.chunk_tokens,
        private_mode: body.private_mode,
        use_tor: body.use_tor,
        use_proxy: body.use_proxy,
        ..Default::default()
    };
    lss_core::vector::index_target_into_qdrant(
        &body.target,
        body.collection.as_deref(),
        &st.cfg,
        Some(&st.proxies),
        &opts,
    )
    .await
    .map(|r| Json(json!(r)))
    .map_err(err_resp)
}

#[derive(Deserialize)]
struct RecallBody {
    query: String,
    #[serde(default)]
    collection: Option<String>,
    #[serde(default)]
    source_filter: Option<String>,
    #[serde(default = "default_recall_limit")]
    limit: usize,
}
fn default_recall_limit() -> usize {
    8
}

async fn api_recall(
    State(st): State<AppState>,
    Json(body): Json<RecallBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    lss_core::vector::recall_from_qdrant(
        &body.query,
        body.collection.as_deref(),
        body.source_filter.as_deref(),
        body.limit,
        &st.cfg,
    )
    .await
    .map(|r| Json(json!(r)))
    .map_err(err_resp)
}
