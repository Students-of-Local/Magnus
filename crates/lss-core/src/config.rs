use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

use crate::error::{LssError, Result};

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub network: NetworkConfig,
    #[serde(default)]
    pub search: SearchConfig,
    #[serde(default)]
    pub browser: BrowserConfig,
    #[serde(default)]
    pub liquid: LiquidConfig,
    #[serde(default)]
    pub proxy: ProxyConfig,
    #[serde(default)]
    pub x: XConfig,
    #[serde(default)]
    pub reddit: RedditConfig,
    #[serde(default)]
    pub debrid: DebridConfig,
    #[serde(default)]
    pub media: MediaConfig,
    #[serde(default)]
    pub ocr: OcrConfig,
    #[serde(default)]
    pub qdrant: QdrantConfig,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("network", &self.network)
            .field("search_searxng_count", &self.search.searxng_urls.len())
            .field("has_brave_key", &self.search.brave_api_key.is_some())
            .field("browserless_url", &self.browser.browserless_url)
            .field("liquid_url", &self.liquid.base_url)
            .field("liquid_model", &self.liquid.model)
            .field("proxy_count", &self.proxy.static_proxies.len())
            .field("proxy_free_enabled", &self.proxy.enable_free_proxies)
            .field("has_x_api_bearer", &self.x.api_bearer_token.is_some())
            .field(
                "has_reddit_access_token",
                &self.reddit.access_token.is_some(),
            )
            .field("debrid_configured", &self.debrid.configured_providers())
            .field("ocr_url", &self.ocr.base_url)
            .field("ocr_model", &self.ocr.model)
            .field("qdrant_url", &self.qdrant.url)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkConfig {
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_user_agent")]
    pub user_agent: String,
    #[serde(default = "default_max_redirects")]
    pub max_redirects: usize,
    #[serde(default = "default_max_body_bytes")]
    pub max_body_bytes: usize,
    #[serde(default)]
    pub allow_private_urls: bool,
    /// When true, all search/scrape/crawl/archive/X/media requests enforce Tor or verified proxy,
    /// strip tracking params, send DNT/Sec-GPC, and never write queries/pages to disk cache.
    #[serde(default)]
    pub private_mode: bool,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            timeout_secs: default_timeout_secs(),
            user_agent: default_user_agent(),
            max_redirects: default_max_redirects(),
            max_body_bytes: default_max_body_bytes(),
            allow_private_urls: false,
            private_mode: false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SearchConfig {
    #[serde(default)]
    pub searxng_urls: Vec<String>,
    #[serde(default)]
    pub brave_api_key: Option<String>,
    #[serde(default)]
    pub exa_api_key: Option<String>,
    #[serde(default)]
    pub tavily_api_key: Option<String>,
    #[serde(default)]
    pub custom_catalog_urls: Vec<String>,
    #[serde(default = "default_amazon_domain")]
    pub amazon_domain: String,
    #[serde(default = "default_search_limit")]
    pub default_limit: usize,
    #[serde(default = "default_sources")]
    pub default_sources: Vec<String>,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            searxng_urls: Vec::new(),
            brave_api_key: None,
            exa_api_key: None,
            tavily_api_key: None,
            custom_catalog_urls: Vec::new(),
            amazon_domain: default_amazon_domain(),
            default_limit: default_search_limit(),
            default_sources: default_sources(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BrowserConfig {
    /// Browserless HTTP/CDP base URL (for example http://127.0.0.1:3000)
    #[serde(default)]
    pub browserless_url: Option<String>,
    #[serde(default)]
    pub browserless_token: Option<String>,
    /// Optional local-studio-browser CLI path for Local Studio Use escalation
    #[serde(default)]
    pub local_studio_browser_bin: Option<String>,
    /// Optional headless Chromium/Chrome/Brave binary path (auto-detected if unset & auto_detect_local=true)
    #[serde(default)]
    pub chrome_bin: Option<String>,
    /// Optional generic HTTP HTML renderer URL (e.g. Lightpanda / Splash accepting `?url=...`)
    #[serde(default)]
    pub renderer_url: Option<String>,
    /// Automatically detect local headless Chromium/Chrome/Brave or local-studio-browser for JS escalation
    #[serde(default = "default_true")]
    pub auto_detect_local: bool,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            browserless_url: None,
            browserless_token: None,
            local_studio_browser_bin: None,
            chrome_bin: None,
            renderer_url: None,
            auto_detect_local: true,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct LiquidConfig {
    /// Local llama-server or Liquid API base URL (default: http://127.0.0.1:8080)
    #[serde(default = "default_liquid_url")]
    pub base_url: String,
    #[serde(default = "default_liquid_model")]
    pub model: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default = "default_liquid_timeout_secs")]
    pub timeout_secs: u64,
    /// Maximum media payload bytes sent to /v1/systemone
    #[serde(default = "default_max_media_bytes")]
    pub max_media_bytes: usize,
}

impl Default for LiquidConfig {
    fn default() -> Self {
        Self {
            base_url: default_liquid_url(),
            model: default_liquid_model(),
            api_key: None,
            timeout_secs: default_liquid_timeout_secs(),
            max_media_bytes: default_max_media_bytes(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProxyConfig {
    #[serde(default)]
    pub static_proxies: Vec<String>,
    #[serde(default)]
    pub enable_free_proxies: bool,
    #[serde(default = "default_tor_socks_url")]
    pub tor_socks_url: String,
    #[serde(default = "default_free_proxy_sources")]
    pub free_proxy_sources: Vec<String>,
    #[serde(default = "default_proxy_check_url")]
    pub check_url: String,
    #[serde(default = "default_proxy_check_timeout_ms")]
    pub check_timeout_ms: u64,
    #[serde(default = "default_proxy_check_concurrency")]
    pub check_concurrency: usize,
    #[serde(default)]
    pub cache_path: Option<PathBuf>,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            static_proxies: Vec::new(),
            enable_free_proxies: false,
            tor_socks_url: default_tor_socks_url(),
            free_proxy_sources: default_free_proxy_sources(),
            check_url: default_proxy_check_url(),
            check_timeout_ms: default_proxy_check_timeout_ms(),
            check_concurrency: default_proxy_check_concurrency(),
            cache_path: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct XConfig {
    /// Optional official X API v2 Bearer Token (BYOK; or set X_BEARER_TOKEN / LSS_X_BEARER_TOKEN).
    #[serde(default)]
    pub api_bearer_token: Option<String>,
    /// Public zero-auth embed/link-unfurl JSON APIs (FxTwitter / VxTwitter).
    #[serde(default = "default_x_embed_api_bases")]
    pub embed_api_bases: Vec<String>,
    /// Public zero-login Nitter / RSSHub RSS mirrors.
    #[serde(default = "default_nitter_instances")]
    pub nitter_instances: Vec<String>,
}

impl fmt::Debug for XConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XConfig")
            .field("has_api_bearer_token", &self.api_bearer_token.is_some())
            .field("embed_api_bases", &self.embed_api_bases)
            .field("nitter_instances", &self.nitter_instances)
            .finish()
    }
}

impl Default for XConfig {
    fn default() -> Self {
        Self {
            api_bearer_token: None,
            embed_api_bases: default_x_embed_api_bases(),
            nitter_instances: default_nitter_instances(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RedditConfig {
    /// Optional official Reddit OAuth Bearer token (BYOK; or set REDDIT_ACCESS_TOKEN / LSS_REDDIT_ACCESS_TOKEN).
    #[serde(default)]
    pub access_token: Option<String>,
    /// Public Arctic Shift archival JSON API base URL (zero-auth, zero-ban).
    #[serde(default = "default_arctic_shift_base")]
    pub arctic_shift_base: String,
    /// Compliant descriptive User-Agent required by Reddit RSS and OAuth endpoints.
    #[serde(default = "default_reddit_user_agent")]
    pub user_agent: String,
}

impl fmt::Debug for RedditConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedditConfig")
            .field("has_access_token", &self.access_token.is_some())
            .field("arctic_shift_base", &self.arctic_shift_base)
            .field("user_agent", &self.user_agent)
            .finish()
    }
}

impl Default for RedditConfig {
    fn default() -> Self {
        Self {
            access_token: None,
            arctic_shift_base: default_arctic_shift_base(),
            user_agent: default_reddit_user_agent(),
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct DebridConfig {
    #[serde(default)]
    pub default_provider: Option<String>,
    #[serde(default)]
    pub real_debrid_key: Option<String>,
    #[serde(default)]
    pub torbox_key: Option<String>,
    #[serde(default)]
    pub alldebrid_key: Option<String>,
    #[serde(default)]
    pub premiumize_key: Option<String>,
}

impl DebridConfig {
    pub fn configured_providers(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self
            .real_debrid_key
            .as_deref()
            .is_some_and(|s| !s.is_empty())
        {
            out.push("real-debrid");
        }
        if self.torbox_key.as_deref().is_some_and(|s| !s.is_empty()) {
            out.push("torbox");
        }
        if self.alldebrid_key.as_deref().is_some_and(|s| !s.is_empty()) {
            out.push("alldebrid");
        }
        if self
            .premiumize_key
            .as_deref()
            .is_some_and(|s| !s.is_empty())
        {
            out.push("premiumize");
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaConfig {
    #[serde(default = "default_ytdlp_bin")]
    pub ytdlp_bin: String,
    #[serde(default = "default_ffmpeg_bin")]
    pub ffmpeg_bin: String,
    #[serde(default = "default_media_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            ytdlp_bin: default_ytdlp_bin(),
            ffmpeg_bin: default_ffmpeg_bin(),
            timeout_secs: default_media_timeout_secs(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrConfig {
    /// Optional OpenAI-compatible VLM OCR server URL (vLLM / llama-server / SGLang / Ollama)
    /// serving LightOnOCR-3-4B, LightOnOCR-3-0.8B, or GLM-OCR.
    #[serde(default)]
    pub base_url: Option<String>,
    /// Model ID (auto-selects LightOnOCR-3 or GLM-OCR exact wire prompt rules).
    #[serde(default = "default_ocr_model")]
    pub model: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default = "default_ocr_timeout_secs")]
    pub timeout_secs: u64,
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            base_url: None,
            model: default_ocr_model(),
            api_key: None,
            timeout_secs: default_ocr_timeout_secs(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QdrantConfig {
    /// Optional Qdrant REST URL (for example http://127.0.0.1:6333) for persistent hybrid dense+BM25 recall.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default = "default_qdrant_collection")]
    pub collection: String,
    /// Optional OpenAI-compatible `/v1/embeddings` endpoint (e.g. local llama-server --embeddings).
    #[serde(default)]
    pub embed_url: Option<String>,
    #[serde(default = "default_embed_model")]
    pub embed_model: String,
    #[serde(default)]
    pub embed_api_key: Option<String>,
}

impl Default for QdrantConfig {
    fn default() -> Self {
        Self {
            url: None,
            api_key: None,
            collection: default_qdrant_collection(),
            embed_url: None,
            embed_model: default_embed_model(),
            embed_api_key: None,
        }
    }
}

fn default_ocr_model() -> String {
    "lightonai/LightOnOCR-3-4B".to_string()
}
fn default_ocr_timeout_secs() -> u64 {
    60
}
fn default_qdrant_collection() -> String {
    "lss_documents".to_string()
}
fn default_embed_model() -> String {
    "text-embedding-3-small".to_string()
}

fn default_timeout_secs() -> u64 {
    20
}
fn default_user_agent() -> String {
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36".to_string()
}
fn default_max_redirects() -> usize {
    6
}
fn default_max_body_bytes() -> usize {
    4 * 1024 * 1024
}
fn default_search_limit() -> usize {
    10
}
fn default_sources() -> Vec<String> {
    vec![
        "ddg".to_string(),
        "wikipedia".to_string(),
        "hn".to_string(),
        "archive".to_string(),
    ]
}
fn default_liquid_url() -> String {
    "http://127.0.0.1:8080".to_string()
}
fn default_liquid_model() -> String {
    "LiquidAI/d1-Omni-2B-GGUF:Q8_0".to_string()
}
fn default_liquid_timeout_secs() -> u64 {
    45
}
fn default_max_media_bytes() -> usize {
    12 * 1024 * 1024
}
fn default_amazon_domain() -> String {
    "www.amazon.com".to_string()
}
fn default_true() -> bool {
    true
}
fn default_tor_socks_url() -> String {
    "socks5h://127.0.0.1:9050".to_string()
}
fn default_free_proxy_sources() -> Vec<String> {
    vec![
        "https://api.proxyscrape.com/v2/?request=displayproxies&protocol=http&timeout=5000&country=all&ssl=all&anonymity=elite,anonymous".to_string(),
        "https://raw.githubusercontent.com/TheSpeedX/PROXY-List/master/http.txt".to_string(),
        "https://raw.githubusercontent.com/monosans/proxy-list/main/proxies/http.txt".to_string(),
    ]
}
fn default_proxy_check_url() -> String {
    "https://httpbin.org/ip".to_string()
}
fn default_proxy_check_timeout_ms() -> u64 {
    4000
}
fn default_proxy_check_concurrency() -> usize {
    24
}
fn default_x_embed_api_bases() -> Vec<String> {
    vec![
        "https://api.fxtwitter.com".to_string(),
        "https://api.vxtwitter.com".to_string(),
    ]
}
fn default_nitter_instances() -> Vec<String> {
    vec![
        "https://xcancel.com".to_string(),
        "https://nitter.poast.org".to_string(),
    ]
}
fn default_arctic_shift_base() -> String {
    "https://arctic-shift.photon-reddit.com".to_string()
}
fn default_reddit_user_agent() -> String {
    format!(
        "local-studio-search/{} (https://github.com/Students-of-Local/local-studio-search)",
        env!("CARGO_PKG_VERSION")
    )
}
fn default_ytdlp_bin() -> String {
    "yt-dlp".to_string()
}
fn default_ffmpeg_bin() -> String {
    "ffmpeg".to_string()
}
fn default_media_timeout_secs() -> u64 {
    60
}

impl Config {
    pub fn default_config_path() -> Option<PathBuf> {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".config")))
            .map(|dir| dir.join("local-studio-search").join("config.toml"))
    }

    pub fn default_cache_dir() -> PathBuf {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
            .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".cache")))
            .unwrap_or_else(std::env::temp_dir)
            .join("local-studio-search")
    }

    /// Load configuration from explicit path, LSS_CONFIG, default XDG path, then overlay env vars.
    pub fn load(explicit_path: Option<&Path>) -> Result<Self> {
        let mut cfg = Self::default();

        let path_to_read = explicit_path
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("LSS_CONFIG").map(PathBuf::from))
            .or_else(Self::default_config_path);

        if let Some(path) = path_to_read
            && path.exists()
        {
            let content = std::fs::read_to_string(&path).map_err(|e| LssError::Io {
                path: path.display().to_string(),
                message: e.to_string(),
            })?;
            cfg = toml::from_str(&content).map_err(|e| {
                LssError::Config(format!("failed to parse {}: {e}", path.display()))
            })?;
        }

        cfg.apply_env_overrides();
        Ok(cfg)
    }

    pub fn apply_env_overrides(&mut self) {
        if let Ok(v) = std::env::var("LSS_ALLOW_PRIVATE_URLS") {
            self.network.allow_private_urls = matches!(v.as_str(), "1" | "true" | "TRUE" | "yes");
        }
        if let Ok(v) = std::env::var("LSS_PRIVATE_MODE") {
            self.network.private_mode = matches!(v.as_str(), "1" | "true" | "TRUE" | "yes");
        }
        if let Ok(v) = std::env::var("LSS_SEARXNG_URLS") {
            let urls: Vec<String> = v
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            if !urls.is_empty() {
                self.search.searxng_urls = urls;
            }
        }
        if let Ok(v) = std::env::var("LSS_BRAVE_API_KEY")
            && !v.is_empty()
        {
            self.search.brave_api_key = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_EXA_API_KEY")
            && !v.is_empty()
        {
            self.search.exa_api_key = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_TAVILY_API_KEY")
            && !v.is_empty()
        {
            self.search.tavily_api_key = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_BROWSERLESS_URL")
            && !v.is_empty()
        {
            self.browser.browserless_url = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_BROWSERLESS_TOKEN")
            && !v.is_empty()
        {
            self.browser.browserless_token = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_CHROME_BIN")
            && !v.is_empty()
        {
            self.browser.chrome_bin = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_LOCAL_STUDIO_BROWSER_BIN")
            && !v.is_empty()
        {
            self.browser.local_studio_browser_bin = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_RENDERER_URL")
            && !v.is_empty()
        {
            self.browser.renderer_url = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_AMAZON_DOMAIN")
            && !v.is_empty()
        {
            self.search.amazon_domain = v;
        }
        if let Ok(v) = std::env::var("LSS_OCR_URL")
            && !v.is_empty()
        {
            self.ocr.base_url = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_OCR_MODEL")
            && !v.is_empty()
        {
            self.ocr.model = v;
        }
        if let Ok(v) = std::env::var("LSS_OCR_API_KEY")
            && !v.is_empty()
        {
            self.ocr.api_key = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_QDRANT_URL")
            && !v.is_empty()
        {
            self.qdrant.url = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_QDRANT_API_KEY")
            && !v.is_empty()
        {
            self.qdrant.api_key = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_QDRANT_COLLECTION")
            && !v.is_empty()
        {
            self.qdrant.collection = v;
        }
        if let Ok(v) = std::env::var("LSS_EMBED_URL")
            && !v.is_empty()
        {
            self.qdrant.embed_url = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_EMBED_MODEL")
            && !v.is_empty()
        {
            self.qdrant.embed_model = v;
        }
        if let Ok(v) = std::env::var("LSS_EMBED_API_KEY")
            && !v.is_empty()
        {
            self.qdrant.embed_api_key = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_LIQUID_URL")
            && !v.is_empty()
        {
            self.liquid.base_url = v;
        }
        if let Ok(v) = std::env::var("LSS_LIQUID_MODEL")
            && !v.is_empty()
        {
            self.liquid.model = v;
        }
        if let Ok(v) = std::env::var("LSS_LIQUID_API_KEY")
            && !v.is_empty()
        {
            self.liquid.api_key = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_PROXIES") {
            let list: Vec<String> = v
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            if !list.is_empty() {
                self.proxy.static_proxies.extend(list);
            }
        }
        if let Ok(v) = std::env::var("LSS_TOR_SOCKS_URL")
            && !v.is_empty()
        {
            self.proxy.tor_socks_url = v;
        }
        if let Ok(v) = std::env::var("LSS_CATALOG_URLS") {
            let list: Vec<String> = v
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            if !list.is_empty() {
                self.search.custom_catalog_urls = list;
            }
        }
        if let Ok(v) = std::env::var("LSS_FREE_PROXIES") {
            self.proxy.enable_free_proxies = matches!(v.as_str(), "1" | "true" | "TRUE" | "yes");
        }
        if let Ok(v) = std::env::var("LSS_REAL_DEBRID_KEY")
            && !v.is_empty()
        {
            self.debrid.real_debrid_key = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_TORBOX_KEY")
            && !v.is_empty()
        {
            self.debrid.torbox_key = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_ALLDEBRID_KEY")
            && !v.is_empty()
        {
            self.debrid.alldebrid_key = Some(v);
        }
        if let Ok(v) = std::env::var("LSS_PREMIUMIZE_KEY")
            && !v.is_empty()
        {
            self.debrid.premiumize_key = Some(v);
        }
        // Official X API v2 BYOK Bearer Token (zero cookie scraping)
        if let Ok(v) =
            std::env::var("X_BEARER_TOKEN").or_else(|_| std::env::var("LSS_X_BEARER_TOKEN"))
            && !v.trim().is_empty()
        {
            self.x.api_bearer_token = Some(v.trim().to_string());
        }
        if let Ok(v) = std::env::var("LSS_X_EMBED_BASES") {
            let list: Vec<String> = v
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            if !list.is_empty() {
                self.x.embed_api_bases = list;
            }
        }
        if let Ok(v) = std::env::var("LSS_X_NITTER_INSTANCES") {
            let list: Vec<String> = v
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            if !list.is_empty() {
                self.x.nitter_instances = list;
            }
        }
        // Official Reddit OAuth BYOK access token & public Arctic Shift endpoint
        if let Ok(v) = std::env::var("REDDIT_ACCESS_TOKEN")
            .or_else(|_| std::env::var("LSS_REDDIT_ACCESS_TOKEN"))
            && !v.trim().is_empty()
        {
            self.reddit.access_token = Some(v.trim().to_string());
        }
        if let Ok(v) = std::env::var("LSS_ARCTIC_SHIFT_URL")
            && !v.trim().is_empty()
        {
            self.reddit.arctic_shift_base = v.trim().to_string();
        }
    }

    pub fn sample_toml() -> &'static str {
        r#"# Local Studio Search configuration (~/.config/local-studio-search/config.toml)
# Works out of the box with zero keys. Uncomment any section to unlock extra backends.

[network]
timeout_secs = 20
max_body_bytes = 4194304
allow_private_urls = false

[search]
default_limit = 10
# Self-hosted or trusted SearXNG instances (JSON API enabled)
searxng_urls = []
# Optional Brave Search API key (or set LSS_BRAVE_API_KEY)
# brave_api_key = ""

[liquid]
# Local llama-server running LiquidAI/d1-Omni-2B-GGUF:Q8_0
# Start with: llama-server -hf LiquidAI/d1-Omni-2B-GGUF:Q8_0 -b 8192 -ub 8192
base_url = "http://127.0.0.1:8080"
model = "LiquidAI/d1-Omni-2B-GGUF:Q8_0"

[browser]
# Optional Browserless CDP endpoint for JS-heavy pages
# browserless_url = "http://127.0.0.1:3000"
# browserless_token = ""
# Optional Local Studio Use CLI binary
# local_studio_browser_bin = "local-studio-browser"

[proxy]
enable_free_proxies = false
static_proxies = []
check_timeout_ms = 4000
check_concurrency = 24

[x]
# Optional official X API v2 Bearer Token (BYOK; or set X_BEARER_TOKEN)
# api_bearer_token = ""
# Public zero-auth embed/link-unfurl endpoints for single posts, threads, and X Articles
embed_api_bases = ["https://api.fxtwitter.com", "https://api.vxtwitter.com"]
# Public zero-login RSS mirrors
nitter_instances = ["https://xcancel.com", "https://nitter.poast.org"]

[reddit]
# Optional official Reddit OAuth Bearer token (BYOK; or set REDDIT_ACCESS_TOKEN)
# access_token = ""
# Public Arctic Shift archival JSON API (zero auth, zero IP bans)
arctic_shift_base = "https://arctic-shift.photon-reddit.com"

[debrid]
# Bring your own API key (or set LSS_REAL_DEBRID_KEY / LSS_TORBOX_KEY / LSS_ALLDEBRID_KEY / LSS_PREMIUMIZE_KEY)
# default_provider = "real-debrid"
# real_debrid_key = ""
# torbox_key = ""
# alldebrid_key = ""
# premiumize_key = ""

[media]
ytdlp_bin = "yt-dlp"
ffmpeg_bin = "ffmpeg"
timeout_secs = 60
"#
    }
}
