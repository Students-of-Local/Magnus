use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use lss_core::config::Config;
use lss_core::crawl::{CrawlOptions, ScrapeOptions, crawl_site, map_site, scrape_url};
use lss_core::debrid;
use lss_core::error::LssError;
use lss_core::liquid::{self, DecisionRequest};
use lss_core::media;
use lss_core::proxy::ProxyPool;
use lss_core::research::{ResearchOptions, deep_research};
use lss_core::search::{SearchOptions, meta_search};
use lss_core::x;
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;

#[derive(Clone)]
struct AppState {
    cfg: Arc<Config>,
    proxies: ProxyPool,
}

pub async fn run_server(bind: SocketAddr, cfg: Config) -> lss_core::error::Result<()> {
    let proxies = ProxyPool::new(cfg.proxy.clone(), cfg.network.clone());
    let _ = proxies.load_cache().await;
    let state = AppState {
        cfg: Arc::new(cfg),
        proxies,
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/v1/search", post(api_search))
        .route("/v1/research", post(api_research))
        .route("/v1/scrape", post(api_scrape))
        .route("/v1/crawl", post(api_crawl))
        .route("/v1/map", post(api_map))
        .route("/v1/x/search", post(api_x_search))
        .route("/v1/media/search", post(api_media_search))
        .route("/v1/media/transcript", post(api_media_transcript))
        .route("/v1/decide", post(api_decide))
        .route("/v1/ingest", post(api_ingest))
        .route("/v1/scan", post(api_scan))
        .route("/v1/debrid/resolve", post(api_debrid_resolve))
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
    };
    meta_search(&body.query, &st.cfg, Some(&st.proxies), &opts)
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
}

async fn api_x_search(
    State(st): State<AppState>,
    Json(body): Json<XSearchBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    x::search_x(&body.query, body.limit, &st.cfg, Some(&st.proxies))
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
}

fn default_lang() -> String {
    "en".to_string()
}

async fn api_media_transcript(
    State(st): State<AppState>,
    Json(body): Json<TranscriptBody>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    media::fetch_transcript(&body.url, &body.lang, None, &st.cfg.media)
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
