mod doctor;
mod extra_cmds;
mod files;
mod local;
mod microfilm;
mod private_search;
mod server;

mod onair;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use lss_core::answer::{AnswerOptions, SimilarOptions, answer_query, find_similar};
use lss_core::cache;
use lss_core::config::Config;
use lss_core::crawl::{
    CrawlOptions, ScrapeOptions, crawl_site, map_site, scrape_batch, scrape_url,
};
use lss_core::debrid;
use lss_core::download::{self, DownloadOptions};
use lss_core::error::{LssError, Result};
use lss_core::extract::{ExtractOptions, extract_structured};
use lss_core::http::{build_client_with_privacy, resolve_transport};
use lss_core::ingest::{self, IngestOptions};
use lss_core::liquid::{self, DecisionQuestion, DecisionRequest};
use lss_core::media;
use lss_core::proxy::ProxyPool;
use lss_core::reddit;
use lss_core::research::{ResearchOptions, deep_research};
use lss_core::scanner::{self, CustomSigDb};
use lss_core::search::custom_sources::{self, CustomSourceSpec};
use lss_core::search::{SearchOptions, archives, knowledge, meta_search};
use lss_core::security::{UNTRUSTED_DATA_NOTICE, wrap_untrusted_content};
use lss_core::x;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "lss",
    version,
    about = "Magnus searches public sources, archives, media and local files"
)]
struct Cli {
    /// Path to config.toml (defaults to ~/.config/local-studio-search/config.toml)
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    /// Emit machine-readable JSON output
    #[arg(long, global = true)]
    json: bool,

    /// Fail-closed private mode across search/scrape/crawl/archive/research:
    /// requires Tor SOCKS5h or a verified proxy, disables disk cache, strips tracking params, and sends DNT/Sec-GPC
    #[arg(long = "private", global = true)]
    private_mode: bool,

    /// Route requests over Tor SOCKS5h (127.0.0.1:9050/9150, DNS-leak-safe, enables .onion, implies --private)
    #[arg(long = "tor", global = true)]
    use_tor: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Collect JSON, JSONL, CSV or TSV from stdin into a private JSONL dataset. See docs/datasets.md.
    #[command(disable_help_flag = true)]
    Collect {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Check a suspect link offline. Pipe JSON with url and optional expected_host, title and snippet.
    CheckSource,
    /// Read one query from a pipe. Use only the configured loopback SOCKS5h listener.
    PrivateSearch(private_search::Args),
    /// Offline tools in isolated Python 3.11+. See docs/local.md for optional packages.
    #[command(after_help = "Examples:
  lss local book --db books.db find detail.jpg
  lss local capture scan.pdf pages --ocr --pages 4
  lss local events index video launch.mp4 scenes.idx
  lss local events find scenes.idx 'engine nozzles firing'
  lss local events extract scenes.idx launch.mp4 11000 16500 clip.mp4
  lss local motion launch.mp4 11000 16500
  lss local inspect csv log.csv temperature
  lss local math diff 'sin(x**2)'

Choose a trusted Python executable with LSS_LOCAL_PYTHON. Use LSS_MEDIA_PYTHON for events and math.
Use lss local events models to see the offline model files and their checksums.")]
    Local {
        #[arg(value_enum)]
        tool: local::Tool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Rank file names under a trusted local directory. JSON output, no content reads
    Files {
        root: PathBuf,
        #[arg(required_unless_present = "batch", conflicts_with = "batch")]
        query: Option<String>,
        /// Read 1 to 16 queries as a JSON array from stdin and return ordered reports in one walk
        #[arg(long)]
        batch: bool,
        #[arg(long, short, default_value_t = 10)]
        limit: usize,
    },
    /// Universal parallel search across web, SearXNG, WikiLeaks, Archive.org, arXiv, Reddit, Bluesky, HN, GitHub, Amazon, X, and media
    Search {
        query: String,
        /// Comma-separated sources or presets such as builtin:frontier, builtin:docs, builtin:news, web, social, archives, books, papers, video, assets, broll, images, sfx, gems, commerce, all, ddg, searxng, wikipedia, hn, reddit, bluesky, bsky, github, wikileaks, archive, archive_video, archive_audio, wikimedia, wikimedia_video, wikimedia_audio, openverse, openverse_audio, wayback, arxiv, documentcloud, courtlistener, amazon, x, media
        #[arg(long, short, default_value = "web")]
        sources: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
        #[arg(long)]
        time_range: Option<String>,
        #[arg(long)]
        proxy: bool,
        /// Rerank and triage results with local Liquid AI d1-Omni-2B (/v1/systemone)
        #[arg(long)]
        rerank: bool,
        /// Boost primary sources, archives, papers, and non-SEO long-tail hidden gems
        #[arg(long)]
        hidden_gems: bool,
        /// Per-source timeout budget in ms (default 3000; prevents slow upstreams from stalling fan-out)
        #[arg(long, default_value_t = 3000)]
        timeout_ms: u64,
        /// Bypass local disk+memory response cache
        #[arg(long)]
        no_cache: bool,
        /// Restrict results to comma-separated domains (also supports site: in query)
        #[arg(long)]
        include_domains: Option<String>,
        /// Exclude comma-separated domains (also supports -site: in query)
        #[arg(long)]
        exclude_domains: Option<String>,
        /// Filter results by file extension (e.g. pdf, epub; also supports filetype: in query)
        #[arg(long)]
        filetype: Option<String>,
        /// Fetch top hits in parallel and attach query-focused BM25 passage highlights
        #[arg(long)]
        highlights: bool,
    },

    /// Search the web and compare cited passages. Unverified snippets are labeled separately
    Answer {
        query: String,
        #[arg(long, short, default_value = "web")]
        sources: String,
        #[arg(long, default_value_t = 5)]
        max_sources: usize,
        #[arg(long, default_value_t = 6)]
        max_passages: usize,
        #[arg(long)]
        include_domains: Option<String>,
        #[arg(long)]
        exclude_domains: Option<String>,
        #[arg(long)]
        proxy: bool,
    },

    /// Find pages related to a seed URL, excluding its domain by default
    Similar {
        url: String,
        #[arg(long, short, default_value = "gems")]
        sources: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
        /// Allow results from the same domain as the seed URL
        #[arg(long)]
        include_same_domain: bool,
        #[arg(long)]
        proxy: bool,
    },

    /// Fetch a URL and extract JSON fields with their sources
    Extract {
        url: String,
        /// Comma-separated field names (e.g. title,author,date,price,license,summary,"rate limits")
        #[arg(long, short, default_value = "title,summary,author,date")]
        fields: String,
        #[arg(long)]
        browser: bool,
        #[arg(long)]
        proxy: bool,
    },

    /// Multi-wave autonomous deep research (wide sweep + hidden-gem pivots + Liquid d1 triage + parallel crawl)
    Research {
        query: String,
        #[arg(long, short, default_value = "gems")]
        sources: String,
        #[arg(long, short, default_value_t = 15)]
        limit: usize,
        #[arg(long, default_value_t = 4)]
        crawl_top: usize,
        /// Disable wave-2 automatic hidden-gem pivot queries
        #[arg(long)]
        no_auto: bool,
        /// Disable Liquid d1 reranking even if llama-server is running
        #[arg(long)]
        no_rerank: bool,
        #[arg(long)]
        proxy: bool,
        #[arg(long)]
        browser: bool,
    },

    /// Read one or more web pages as Markdown with links and structured metadata
    Scrape {
        /// One or more URLs (multiple URLs are scraped concurrently over the shared HTTP/2 pool)
        #[arg(required = true)]
        urls: Vec<String>,
        #[arg(long)]
        browser: bool,
        #[arg(long)]
        no_archive: bool,
        #[arg(long)]
        proxy: bool,
        #[arg(long, default_value_t = 32000)]
        max_chars: usize,
        #[arg(long, default_value_t = 8)]
        concurrency: usize,
        /// Include raw HTML body in JSON output (`raw_html`) alongside extracted Markdown
        #[arg(long)]
        raw_html: bool,
    },

    /// Bounded concurrent site crawler
    Crawl {
        url: String,
        #[arg(long, default_value_t = 2)]
        depth: usize,
        #[arg(long, default_value_t = 15)]
        max_pages: usize,
        #[arg(long)]
        include: Option<String>,
        #[arg(long)]
        exclude: Option<String>,
        #[arg(long)]
        proxy: bool,
    },

    /// Fast site URL discovery via sitemap.xml and root link graph
    Map {
        url: String,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },

    /// X recent search via official API. Individual post lookups can use third parties
    X {
        #[command(subcommand)]
        action: XAction,
    },

    /// Reddit search, subreddit listing, and thread reader (OAuth BYOK, old.reddit.com RSS, Arctic Shift, host-filtered web)
    Reddit {
        #[command(subcommand)]
        action: RedditAction,
    },

    /// Video and audio search, inspection, download, and ffmpeg clip extraction (yt-dlp)
    Media {
        #[command(subcommand)]
        action: MediaAction,
    },

    /// Direct primary-archive search (WikiLeaks, Internet Archive, Wayback CDX, arXiv, DocumentCloud, CourtListener)
    Archive {
        #[command(subcommand)]
        action: ArchiveAction,
    },

    /// Liquid AI d1-Omni-2B / d1-2B single-forward-pass decision model over text, images, audio, or video (/v1/systemone)
    Decide {
        /// Text or JSON state (optional when passing --image or --file)
        #[arg(long)]
        state: Option<String>,
        /// Image file paths to attach (jpg/png/webp)
        #[arg(long = "image")]
        images: Vec<PathBuf>,
        /// Audio or video file paths to attach (wav/mp3/mp4/webm)
        #[arg(long = "file")]
        files: Vec<PathBuf>,
        /// Yes/no (noul) question formatted as name=instructions (repeatable)
        #[arg(long = "noul")]
        nouls: Vec<String>,
        /// Full JSON questions object (overrides --noul for choice/score/spoken questions)
        #[arg(long)]
        questions_json: Option<String>,
    },

    /// Proxy pool & opt-in free proxy harvester/verifier
    Proxy {
        #[command(subcommand)]
        action: ProxyAction,
    },

    /// Optional BYOK Debrid link & magnet resolver (Real-Debrid, TorBox, AllDebrid, Premiumize)
    Debrid {
        #[command(subcommand)]
        action: DebridAction,
    },

    /// Save a page as Markdown or download a file. Use --direct for a public connection.
    Save {
        /// Public HTTP(S) URL, or - for one piped URL
        url: String,
        /// Existing destination directory
        #[arg(short = 'o', long, default_value = ".")]
        out_dir: PathBuf,
        /// Optional filename without extension. Defaults to a name based on saved bytes.
        #[arg(long)]
        name: Option<String>,
        /// Keep HTML source in .html.txt instead of extracting text
        #[arg(long)]
        original: bool,
        /// Allow a direct connection. Private mode always takes priority.
        #[arg(long)]
        direct: bool,
    },
    /// Privacy-first downloader: routes through Debrid (if configured) -> Tor SOCKS5h -> verified proxy, failing closed unless --direct
    Download {
        url_or_magnet: String,
        #[arg(long, default_value = ".")]
        out_dir: PathBuf,
        #[arg(long)]
        filename: Option<String>,
        /// Force Tor SOCKS5h routing (127.0.0.1:9050 / 9150)
        #[arg(long)]
        force_tor: bool,
        /// Allow direct unproxied download when no Debrid/Tor/proxy is available
        #[arg(long)]
        direct: bool,
        /// Use yt-dlp for video/audio platforms (YouTube, Twitch, Rumble, Odysee, etc.)
        #[arg(long)]
        media: bool,
        #[arg(long)]
        audio_only: bool,
        #[arg(long)]
        provider: Option<String>,
    },

    /// Turn any unstructured file or URL (PDF, EPUB, DOCX, PPTX, ODT, CSV/TSV, XML/RSS, JSON/JSONL, HTML, logs, cables) into scanned, entity-extracted, BM25-ranked agent-ready Markdown and chunks
    Ingest {
        /// Local file path or HTTP/HTTPS URL
        target: String,
        /// Optional query to BM25-rank and return the top relevant chunks
        #[arg(long, short)]
        query: Option<String>,
        /// Target token size per chunk (default 400)
        #[arg(long, default_value_t = 400)]
        chunk_tokens: usize,
        /// Maximum chunks returned (default 12)
        #[arg(long, default_value_t = 12)]
        top_chunks: usize,
        /// Maximum characters in top-level markdown preview (default 24000)
        #[arg(long, default_value_t = 24000)]
        max_chars: usize,
        #[arg(long)]
        proxy: bool,
    },

    /// Ultrafast Rust ClamAV (.cvd/.cld/.hdb/.hsb/.mdb/.ndb/.ldb) + YARA-X + recursive unpacker + PE/ELF/Mach-O + AI prompt-injection scanner
    Scan {
        /// File or directory path to scan (omit when using --text)
        path: Option<PathBuf>,
        /// Scan raw text directly (e.g. scraped page or prompt payload)
        #[arg(long)]
        text: Option<String>,
        /// ClamAV signature file or directory (.cvd, .cld, .hdb, .hsb, .mdb, .ndb, .ldb, .fp)
        #[arg(long)]
        sigs: Option<PathBuf>,
        /// Auto-load system ClamAV databases (/opt/homebrew/var/lib/clamav or /var/lib/clamav)
        #[arg(long)]
        clamav_system: bool,
        /// Additional YARA-X rule file(s) or directory(ies) (.yar / .yara)
        #[arg(long = "yara")]
        yara_rules: Vec<PathBuf>,
        /// Disable embedded YARA-X ruleset (use only explicit --yara rules if given)
        #[arg(long)]
        no_builtin_yara: bool,
        /// Disable recursive container unpacking (ZIP/DOCX/XLSX/JAR/GZIP/TAR/OLE2/PDF streams)
        #[arg(long)]
        no_unpack: bool,
        /// Maximum recursive container unpack depth (default 5)
        #[arg(long, default_value_t = 5)]
        max_depth: usize,
        /// Exit with status code 2 if any threat or prompt-injection finding is detected
        #[arg(long)]
        fail_on_threat: bool,
        /// Skip SHA-256 hashing for maximum multi-GB/s pure SIMD pattern and heuristic throughput
        #[arg(long)]
        no_hash: bool,
    },

    /// Read images or scanned PDFs with the configured OCR service or local Tesseract
    Ocr {
        /// Local image/PDF path or remote HTTP/HTTPS URL
        target: String,
        /// OCR mode: transcribe (default), grounding (0..1000 bboxes + chart tables), table, formula
        #[arg(long, default_value = "transcribe")]
        mode: String,
        /// Max PDF pages to rasterize and OCR (default 8)
        #[arg(long, default_value_t = 8)]
        max_pages: usize,
        /// Optional JSON schema string for structured OCR extraction (GLM-OCR)
        #[arg(long)]
        json_schema: Option<String>,
        #[arg(long)]
        proxy: bool,
    },

    /// Ingest any file or URL and upsert chunks into Qdrant (native BM25 IDF sparse + optional dense vectors)
    Index {
        /// Local file path or remote HTTP/HTTPS URL
        target: String,
        #[arg(long)]
        collection: Option<String>,
        #[arg(long, default_value_t = 400)]
        chunk_tokens: usize,
        #[arg(long)]
        proxy: bool,
    },

    /// Query persistent Qdrant document memory with hybrid dense + BM25 RRF fusion
    Recall {
        query: String,
        #[arg(long)]
        collection: Option<String>,
        #[arg(long)]
        source_filter: Option<String>,
        #[arg(long, short, default_value_t = 8)]
        limit: usize,
    },

    /// Add, list, test, or remove custom search engines, OPDS/HTML catalogs, or JSON/RSS APIs without recompiling
    Source {
        #[command(subcommand)]
        action: SourceAction,
    },

    /// Manage local response cache (e.g. `lss cache clear` for zero-trace cleanup)
    Cache {
        #[command(subcommand)]
        action: CacheAction,
    },

    /// Start lightweight local HTTP JSON server (loopback only by default; requires LSS_SERVER_TOKEN for LAN bind)
    Serve {
        #[arg(long, default_value = "127.0.0.1:8787")]
        bind: SocketAddr,
    },

    /// Initialize 0600 config.toml and print one-command agent MCP setup snippets
    Setup {
        /// Overwrite existing config.toml
        #[arg(long)]
        force: bool,
        /// Print ready-to-paste generic MCP JSON (`mcpServers`) configuration block
        #[arg(long)]
        mcp: bool,
    },

    /// Check installed binaries, Liquid d1-Omni-2B server, proxies, debrid, and optional integrations
    Doctor,
}

#[derive(Subcommand)]
enum SourceAction {
    /// Register or update a custom search source or catalog (saved to 0600 sources.json)
    Add {
        /// Short source name (used with `--sources <name>`)
        name: String,
        /// URL template with `{query}` (e.g. "https://catalog.example.org/search?q={query}") or base URL
        #[arg(long)]
        url: String,
        /// Parser mode: auto (default), html, json, opds, rss, or feed (fixed public RSS or Atom URL)
        #[arg(long, default_value = "auto")]
        kind: String,
        /// Category label (catalog, web, commerce, paper, forum)
        #[arg(long, default_value = "catalog")]
        category: String,
        /// Optional comma-separated presets to join automatically (e.g. books,gems)
        #[arg(long)]
        preset: Option<String>,
        /// Optional custom header (`Name: Value`, repeatable)
        #[arg(long)]
        header: Vec<String>,
        /// Optional CSS selector (HTML) or JSON array path (JSON) for result items
        #[arg(long)]
        item_selector: Option<String>,
        /// Optional CSS selector (HTML) or JSON field name for item title
        #[arg(long)]
        title_selector: Option<String>,
        /// Optional CSS selector (HTML) or JSON field name for item URL
        #[arg(long)]
        link_selector: Option<String>,
        /// Optional CSS selector (HTML) or JSON field name for item snippet
        #[arg(long)]
        snippet_selector: Option<String>,
        /// Render page via the 5-tier browser escalation stack before parsing
        #[arg(long)]
        browser: bool,
    },
    /// List registered custom sources (with header values redacted)
    List,
    /// Remove a custom source by name
    Remove { name: String },
    /// Live-test a registered custom source against a sample query
    Test {
        name: String,
        #[arg(long, default_value = "rust")]
        query: String,
        #[arg(long, default_value_t = 5)]
        limit: usize,
        #[arg(long)]
        proxy: bool,
    },
}

#[derive(Subcommand)]
enum CacheAction {
    /// Purge all in-memory and on-disk cached responses
    Clear,
}

fn pipe_error() -> LssError {
    LssError::Config("expected one token from a private pipe, see lss x search --help".into())
}

#[cfg(unix)]
fn pipe_token(input: &impl std::os::fd::AsFd) -> Result<String> {
    use std::io::Read;
    use std::os::unix::fs::FileTypeExt;
    let file = std::fs::File::from(
        input
            .as_fd()
            .try_clone_to_owned()
            .map_err(|_| pipe_error())?,
    );
    if !file
        .metadata()
        .map_err(|_| pipe_error())?
        .file_type()
        .is_fifo()
    {
        return Err(pipe_error());
    }
    let mut buf = Vec::with_capacity(4099);
    file.take(4099)
        .read_to_end(&mut buf)
        .map_err(|_| pipe_error())?;
    if buf.last() == Some(&b'\n') {
        buf.pop();
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
    }
    if !(1..=4096).contains(&buf.len()) || !buf.iter().all(u8::is_ascii_graphic) {
        return Err(pipe_error());
    }
    String::from_utf8(buf).map_err(|_| pipe_error())
}

fn select_x_access(
    cfg: &mut Config,
    requested: bool,
    read: impl FnOnce() -> Result<String>,
) -> Result<()> {
    if requested {
        cfg.x.api_bearer_token = Some(read()?);
    }
    Ok(())
}

fn require_x_route(required: bool, proxy: Option<&str>) -> Result<()> {
    if required && proxy.is_none_or(str::is_empty) {
        return Err(LssError::Config(
            "X search requires a configured proxy for this request".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod x_access_tests {
    use super::*;

    #[test]
    fn explicit_pipe_overrides_only_on_success() {
        let mut cfg = Config::default();
        cfg.x.api_bearer_token = Some("configured".into());
        select_x_access(&mut cfg, false, || panic!()).unwrap();
        assert_eq!(cfg.x.api_bearer_token.as_deref(), Some("configured"));
        assert!(select_x_access(&mut cfg, true, || Err(pipe_error())).is_err());
        select_x_access(&mut cfg, true, || Ok("replacement".into())).unwrap();
        assert_eq!(cfg.x.api_bearer_token.as_deref(), Some("replacement"));
        for args in [
            ["lss", "x", "search", "topic", "--token-stdin"],
            ["lss", "x", "search", "topic", "--require-proxy"],
        ] {
            assert!(Cli::try_parse_from(args).is_ok());
        }
        assert!(Cli::try_parse_from(["lss", "x", "post", "1", "--token-stdin"]).is_err());
        assert!(require_x_route(true, None).is_err());
        assert!(require_x_route(true, Some("socks5h://127.0.0.1:9050")).is_ok());
        assert!(require_x_route(false, None).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn bounded_input_requires_a_pipe_and_one_line() {
        use std::io::{Write, pipe};
        assert!(pipe_token(&std::fs::File::open("Cargo.toml").unwrap()).is_err());
        assert!(pipe_token(&std::fs::File::open("/dev/null").unwrap()).is_err());
        let read = |data: String| {
            let (rx, mut tx) = pipe().unwrap();
            let writer = std::thread::spawn(move || tx.write_all(data.as_bytes()));
            let result = pipe_token(&rx);
            writer.join().unwrap().unwrap();
            result
        };
        for end in ["", "\n", "\r\n"] {
            assert_eq!(
                read(format!("{}{end}", "z".repeat(4096))).unwrap().len(),
                4096
            );
            assert!(read(format!("{}{end}", "z".repeat(4097))).is_err());
        }
        for invalid in ["", "\n", "mock value", "mock\r", "mock\nsecond", "mock\0"] {
            assert!(
                !read(invalid.into())
                    .unwrap_err()
                    .to_string()
                    .contains("mock")
            );
        }
        let (rx, mut tx) = pipe().unwrap();
        let writer = std::thread::spawn(move || {
            tx.write_all(&[b'z'; 4099]).unwrap();
            tx
        });
        assert!(pipe_token(&rx).is_err());
        drop(writer.join().unwrap());
    }
}

#[derive(Subcommand)]
enum XAction {
    /// Search the last seven days with official API access (X_BEARER_TOKEN, usage may be billed)
    Search {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
        /// Unix only. Read one authorized token from a pipe, never a terminal or file
        #[arg(long)]
        token_stdin: bool,
        /// Require a configured proxy or private transport. Never retry direct
        #[arg(long)]
        require_proxy: bool,
        /// Prefer latest/chronological ordering where supported (official API v2 recency sort)
        #[arg(long)]
        latest: bool,
        /// Max pagination pages for official API v2 search (1..=10)
        #[arg(long, default_value_t = 1)]
        max_pages: usize,
    },
    /// Fetch a single post by URL or numeric ID (API v2 BYOK -> FxTwitter/Syndication/oEmbed -> Wayback)
    #[command(visible_alias = "tweet")]
    Post {
        /// Post URL or numeric ID
        target: String,
    },
    /// Walk upward through parent replies to reconstruct a thread oldest-first
    Thread {
        /// Leaf post URL or numeric ID
        target: String,
        /// Maximum parent hops (1..=50)
        #[arg(long, default_value_t = 20)]
        max_depth: usize,
    },
    /// Extract an X Article (title, preview, full text, cover and inline media) from a post URL or ID
    Article {
        /// Post URL or numeric ID containing an X Article
        target: String,
    },
}

#[derive(Subcommand)]
enum RedditAction {
    /// Search Reddit posts (OAuth BYOK -> old.reddit.com RSS -> Arctic Shift -> host-filtered web)
    Search {
        query: String,
        /// Optional subreddit filter (e.g. rust or r/rust)
        #[arg(long, short = 'r')]
        subreddit: Option<String>,
        /// Sort order: relevance (default), new, top, comments, hot
        #[arg(long, default_value = "relevance")]
        sort: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    /// List posts from a subreddit via official RSS / Arctic Shift / OAuth
    Sub {
        /// Subreddit name (e.g. rust or r/rust)
        subreddit: String,
        /// Sort order: hot (default), new, top, rising
        #[arg(long, default_value = "hot")]
        sort: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    /// Read a Reddit post and its comments by URL or post ID
    Thread {
        /// Reddit thread URL, redd.it link, or post ID
        target: String,
        #[arg(long, short, default_value_t = 30)]
        limit: usize,
    },
}

#[derive(Subcommand)]
enum MediaAction {
    /// Search currently live Twitch channels. Direct public request with explicit authorization.
    Live {
        query: String,
        /// Read a client ID and access token on separate lines from a pipe.
        #[arg(long, required = true)]
        twitch_stdin: bool,
        #[arg(long, short, default_value_t = 5, value_parser = clap::value_parser!(u8).range(1..=20))]
        limit: u8,
    },
    /// Find local images, video and audio by name or caption. Return edit points in ms.
    Find {
        /// Match a reference still against photos or video frames, or an excerpt against audio.
        #[arg(long)]
        like: bool,
        /// First video frame, zero-based. Use --like with a still, or --d1 with one video.
        #[arg(long, conflicts_with = "start_ms")]
        start_frame: Option<u32>,
        /// First millisecond to compare (from the first decoded audio sample).
        #[arg(long, requires = "like")]
        start_ms: Option<u32>,
        /// Ask a compatible local d1-Omni server to score decoded samples.
        #[arg(long, conflicts_with_all = ["like", "start_ms"])]
        d1: bool,
        query: String,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        #[arg(long, short, default_value_t = 8)]
        limit: usize,
    },
    Search {
        query: String,
        /// Platform: ytsearch (default), scsearch, ytsearchdate, rumble, twitch, odysee, podcasts
        #[arg(long, default_value = "ytsearch")]
        platform: String,
        #[arg(long, short, default_value_t = 8)]
        limit: usize,
        #[arg(long)]
        proxy: bool,
    },
    Info {
        url: String,
        #[arg(long)]
        proxy: bool,
    },
    Transcript {
        url: String,
        #[arg(long, default_value = "en")]
        lang: String,
        /// Optional phrase or keywords to filter timestamped cues for clip edit points.
        #[arg(long, allow_hyphen_values = true)]
        query: Option<String>,
        #[arg(long)]
        proxy: bool,
    },
    Download {
        url: String,
        #[arg(long, default_value = ".")]
        out_dir: PathBuf,
        #[arg(long)]
        filename: Option<String>,
        #[arg(long)]
        audio_only: bool,
        /// Optional clip start timestamp in milliseconds (requires --end-ms).
        #[arg(long)]
        start_ms: Option<u64>,
        /// Optional clip end timestamp in milliseconds (requires --start-ms, must exceed --start-ms).
        #[arg(long)]
        end_ms: Option<u64>,
        #[arg(long)]
        proxy: bool,
    },
}

#[derive(Subcommand)]
enum ArchiveAction {
    /// Find 1920 US census index reels by state and Soundex code, e.g. PA T615.
    Soundex { state: String, code: String },
    /// Pick the next frame in a sorted scan range offline, using zero-based positions.
    Frame(microfilm::Frame),
    Wikileaks {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    Loc {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    Openalex {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    Pmc {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    Gutenberg {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    Librivox {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    Openlibrary {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    Doab {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    /// Search user-configured OPDS/OpenSearch/HTML catalog URLs (`--url` or `LSS_CATALOG_URLS`)
    Catalog {
        query: String,
        #[arg(long)]
        url: Vec<String>,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    Wayback {
        url: String,
        #[arg(long, short, default_value_t = 15)]
        limit: usize,
    },
    Ia {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    Arxiv {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    Docs {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
    Court {
        query: String,
        #[arg(long, short, default_value_t = 12)]
        limit: usize,
    },
}

#[derive(Subcommand)]
enum ProxyAction {
    /// Offline route counts and provider capabilities, without endpoint addresses
    Routes,
    List,
    Refresh {
        #[arg(long, default_value_t = 120)]
        max_candidates: usize,
    },
    Tor {
        /// Verify exit IP through check.torproject.org over Tor SOCKS5h
        #[arg(long)]
        verify: bool,
    },
}

#[derive(Subcommand)]
enum DebridAction {
    Providers,
    Check {
        hash_or_magnet: String,
        #[arg(long)]
        provider: Option<String>,
    },
    Resolve {
        url_or_magnet: String,
        #[arg(long)]
        provider: Option<String>,
    },
}

fn research_summary(c: &lss_core::types::ResearchCoverage) -> String {
    use lss_core::types::CrawlOutcome::*;
    let mut text = format!(
        "\nFollow-up searches failed {}/{}\n",
        c.pivots_failed, c.pivots_attempted
    );
    for attempt in &c.crawls {
        let detail = match attempt.result {
            Failed => "fetch failed".to_string(),
            HttpError { page } => format!("page {page}, non-2xx response"),
            Empty { page } => format!("page {page}, no text"),
            Extracted { page } => format!("page {page}, text extracted"),
        };
        text.push_str(&format!("Hit {} -> {detail}\n", attempt.rank));
    }
    text
}

fn research_body(dossier: &lss_core::types::ResearchDossier) -> String {
    let mut body = format!(
        "# Research Dossier: {}\n\n## Ranked Sources ({})\n",
        dossier.query,
        dossier.hits.len()
    );
    for (i, h) in dossier.hits.iter().enumerate() {
        body.push_str(&format!(
            "{}. [{}]({}) ({})\n   {}\n",
            i + 1,
            h.title,
            h.url,
            h.source,
            h.snippet
        ));
    }
    if let Some(coverage) = &dossier.coverage {
        body.push_str(&research_summary(coverage));
    }
    body.push_str(&format!(
        "\n## Crawled Pages ({})\n",
        dossier.crawled_pages.len()
    ));
    for p in &dossier.crawled_pages {
        body.push_str(&format!(
            "\n### {} ({})\n{}\n",
            p.title,
            p.final_url,
            p.markdown.chars().take(2500).collect::<String>()
        ));
    }
    body
}

#[test]
fn plain_research_reports_missing_evidence() {
    let dossier = serde_json::from_value(json!({
        "safety_notice":"","query":"topic","elapsed_ms":0,"hits":[],"reranked_with_liquid":false,
        "sources_queried":[],"crawled_pages":[],"diagnostics":[],
        "coverage":{"pivots_attempted":3,"pivots_failed":1,"crawls":[
            {"rank":1,"outcome":"failed"},{"rank":2,"page":1,"outcome":"extracted"},
            {"rank":3,"page":2,"outcome":"empty"},{"rank":4,"page":3,"outcome":"http_error"}
        ]}
    }))
    .unwrap();
    let summary = research_body(&dossier);
    assert!(summary.contains("failed 1/3") && summary.contains("Hit 1 -> fetch failed"));
    assert!(summary.contains("Hit 2 -> page 1, text extracted"));
    assert!(summary.contains("Hit 3 -> page 2, no text"));
    assert!(summary.contains("Hit 4 -> page 3, non-2xx response"));
    assert!(summary.contains("## Crawled Pages") && !summary.contains("Primary Extracts"));
}

fn is_command(name: &str, mut args: impl Iterator<Item = std::ffi::OsString>) -> bool {
    while let Some(arg) = args.next() {
        if arg == "--config" {
            args.next();
        } else if !arg.as_encoded_bytes().starts_with(b"-") {
            return arg == name;
        }
    }
    false
}

#[test]
fn files_requires_exactly_one_query_source() {
    for args in ["files . --batch", "files . word", "files . -- --batch"] {
        assert!(Cli::try_parse_from(["lss"].into_iter().chain(args.split_whitespace())).is_ok());
    }
    for args in ["files .", "files . word --batch", "files . --batch word"] {
        assert!(Cli::try_parse_from(["lss"].into_iter().chain(args.split_whitespace())).is_err());
    }
}

#[test]
fn only_file_command_redacts_parse_errors() {
    for (args, expected) in [
        ("--config files search files --bad", false),
        ("files --limit /private", true),
        ("--json --config foo files --bad", true),
        ("search files --bad", false),
    ] {
        assert_eq!(
            is_command("files", args.split_whitespace().map(Into::into)),
            expected
        );
    }
}

/// Start the shared CLI with the name of the compiled binary.
pub fn start(name: &'static str) {
    // Windows defaults to a 1 MiB main thread stack; run the CLI + Tokio runtime
    // with an 8 MiB stack so deep async command graphs never overflow on Windows.
    const STACK_BYTES: usize = 8 * 1024 * 1024;
    let code = std::thread::Builder::new()
        .name("lss-main".to_string())
        .stack_size(STACK_BYTES)
        .spawn(move || {
            let parsed = Cli::command()
                .name(name)
                .try_get_matches()
                .and_then(|mut matches| Cli::from_arg_matches_mut(&mut matches));
            let cli = match parsed {
                Ok(cli) => cli,
                Err(e)
                    if e.use_stderr()
                        && is_command("check-source", std::env::args_os().skip(1)) =>
                {
                    return finish(
                        Err(LssError::Config("Pipe JSON to lss check-source.".into())),
                        true,
                    );
                }
                Err(e) if e.use_stderr() && is_command("save", std::env::args_os().skip(1)) => {
                    return finish(Err(LssError::Config("Check lss save --help.".into())), true);
                }
                Err(e) if e.use_stderr() && is_command("files", std::env::args_os().skip(1)) => {
                    return finish(
                        Err(LssError::Config(
                            "invalid arguments, see lss files --help".into(),
                        )),
                        true,
                    );
                }
                Err(e)
                    if e.use_stderr()
                        && ["local", "collect"]
                            .iter()
                            .any(|name| is_command(name, std::env::args_os().skip(1))) =>
                {
                    return local::error();
                }
                Err(e)
                    if e.use_stderr()
                        && is_command("private-search", std::env::args_os().skip(1)) =>
                {
                    return finish(Err(private_search::invalid()), true);
                }
                Err(e) => e.exit(),
            };
            if let Commands::CheckSource = cli.command {
                let result = lss_core::search::source_check::inspect(std::io::stdin().lock())
                    .ok_or_else(|| {
                        LssError::Config(
                            "Invalid check-source input. Supply one JSON object up to 32768 bytes."
                                .into(),
                        )
                    });
                return finish(result.map(|v| println!("{v}")), true);
            }
            if let Commands::Collect { args } = &cli.command {
                return local::run(&local::Tool::Dataset, args);
            }
            if let Commands::Local { tool, args } = &cli.command {
                return local::run(tool, args);
            }
            if let Commands::Archive {
                action: ArchiveAction::Frame(frame),
            } = &cli.command
            {
                return finish(frame.next().map(|v| println!("{v}")), true);
            }
            let json_mode = cli.json;
            if let Commands::Files {
                root, query, limit, ..
            } = &cli.command
            {
                let result = match query {
                    Some(q) => files::search(root, q, *limit).map(|r| json!(r)),
                    None => files::batch(root, std::io::stdin().lock(), *limit).map(|r| json!(r)),
                };
                return finish(result.map(|r| println!("{r}")), true);
            }
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_stack_size(STACK_BYTES)
                .build()
                .expect("failed to initialize Tokio runtime");
            if let Commands::PrivateSearch(args) = cli.command {
                return finish(rt.block_on(private_search::run(args)), true);
            }
            finish(rt.block_on(Box::pin(run(cli))), json_mode)
        })
        .expect("failed to spawn lss main thread")
        .join()
        .expect("lss main thread panicked");
    if code != 0 {
        std::process::exit(code);
    }
}

fn finish(result: Result<()>, json_mode: bool) -> i32 {
    if let Err(err) = result {
        if json_mode {
            println!(
                "{}",
                json!({
                    "ok": false,
                    "code": err.code(),
                    "error": err.to_string()
                })
            );
        } else {
            eprintln!("error [{}]: {err}", err.code());
        }
        return 1;
    }
    0
}

fn command_config(cli: &Cli) -> Result<Config> {
    Config::load(cli.config.as_deref()).map_err(|error| {
        if matches!(cli.command, Commands::Save { .. }) {
            return LssError::Config("Check the save configuration.".into());
        }
        if matches!(
            cli.command,
            Commands::Proxy {
                action: ProxyAction::Routes
            }
        ) {
            LssError::Config("route configuration unavailable".into())
        } else {
            error
        }
    })
}

#[test]
fn route_config_errors_omit_paths_and_input() {
    use std::io::Write;
    let path = std::env::temp_dir().join(format!("private-marker-{}.toml", std::process::id()));
    let mut file = std::fs::File::create_new(&path).unwrap();
    file.write_all(b"private-marker = [").unwrap();
    drop(file);
    let mut cli = Cli::try_parse_from(["lss", "proxy", "routes", "--json"]).unwrap();
    cli.config = Some(path.clone());
    let result = command_config(&cli);
    std::fs::remove_file(path).unwrap();
    let error = result.unwrap_err().to_string();
    assert!(!error.contains("private-marker"));
    assert!(error.contains("route configuration unavailable"));
}

async fn run(cli: Cli) -> Result<()> {
    let mut cfg = command_config(&cli)?;
    if cli.private_mode || cli.use_tor {
        cfg.network.private_mode = true;
    }
    let global_private = cli.private_mode || cfg.network.private_mode;
    let global_tor = cli.use_tor;
    let proxies = ProxyPool::new(cfg.proxy.clone(), cfg.network.clone());
    if !matches!(
        cli.command,
        Commands::Proxy {
            action: ProxyAction::Routes
        }
    ) {
        let _ = proxies.load_cache().await;
    }

    match cli.command {
        Commands::CheckSource
        | Commands::Files { .. }
        | Commands::Collect { .. }
        | Commands::Local { .. }
        | Commands::PrivateSearch(_) => {
            unreachable!()
        }
        Commands::Search {
            query,
            sources,
            limit,
            time_range,
            proxy,
            rerank,
            hidden_gems,
            timeout_ms,
            no_cache,
            include_domains,
            exclude_domains,
            filetype,
            highlights,
        } => {
            let src_list: Vec<String> = sources
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            let inc_doms = parse_csv_opt(include_domains);
            let exc_doms = parse_csv_opt(exclude_domains);
            let opts = SearchOptions {
                sources: src_list,
                limit,
                time_range,
                use_proxy: proxy,
                rerank_with_liquid: rerank,
                hidden_gems,
                source_timeout_ms: timeout_ms,
                no_cache: no_cache || global_private || global_tor,
                private_mode: global_private,
                use_tor: global_tor,
                include_domains: inc_doms,
                exclude_domains: exc_doms,
                filetype,
                with_highlights: highlights,
            };
            let res = meta_search(&query, &cfg, Some(&proxies), &opts).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                let mut body = String::new();
                for (i, h) in res.hits.iter().enumerate() {
                    body.push_str(&format!(
                        "{}. [{}]({}) [{} | score {:.3}]\n   Source check: {}\n   {}\n\n",
                        i + 1,
                        h.title,
                        h.url,
                        h.source,
                        h.score,
                        h.meta["source_check"],
                        h.snippet
                    ));
                }
                println!(
                    "Found {} hits in {}ms (Liquid d1 rerank: {})\n\n{}",
                    res.total_hits,
                    res.elapsed_ms,
                    res.reranked_with_liquid,
                    wrap_untrusted_content("search_results", &body)
                );
            }
        }

        Commands::Answer {
            query,
            sources,
            max_sources,
            max_passages,
            include_domains,
            exclude_domains,
            proxy,
        } => {
            let opts = AnswerOptions {
                sources: parse_csv(&sources),
                max_sources,
                max_passages,
                include_domains: parse_csv_opt(include_domains),
                exclude_domains: parse_csv_opt(exclude_domains),
                use_proxy: proxy,
                private_mode: global_private,
                use_tor: global_tor,
                hidden_gems: true,
            };
            let brief = answer_query(&query, &cfg, Some(&proxies), &opts).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&brief).unwrap());
            } else {
                println!(
                    "Evidence brief ready in {}ms ({} excerpts, {} successful page reads)\n\n{}",
                    brief.elapsed_ms,
                    brief.citations.len(),
                    brief.pages_fetched,
                    wrap_untrusted_content("answer_brief", &brief.summary_markdown)
                );
            }
        }

        Commands::Similar {
            url,
            sources,
            limit,
            include_same_domain,
            proxy,
        } => {
            let opts = SimilarOptions {
                sources: parse_csv(&sources),
                limit,
                include_same_domain,
                use_proxy: proxy,
                private_mode: global_private,
                use_tor: global_tor,
            };
            let res = find_similar(&url, &cfg, Some(&proxies), &opts).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                let mut body = format!("Derived query: {}\n\n", res.derived_query);
                for (i, h) in res.hits.iter().enumerate() {
                    body.push_str(&format!(
                        "{}. [{}]({}) [{} | score {:.3}]\n   {}\n\n",
                        i + 1,
                        h.title,
                        h.url,
                        h.source,
                        h.score,
                        h.snippet
                    ));
                }
                println!(
                    "Found {} similar pages in {}ms\n\n{}",
                    res.hits.len(),
                    res.elapsed_ms,
                    wrap_untrusted_content("similar_pages", &body)
                );
            }
        }

        Commands::Extract {
            url,
            fields,
            browser,
            proxy,
        } => {
            let opts = ExtractOptions {
                fields: parse_csv(&fields),
                use_browser: browser,
                use_proxy: proxy,
                private_mode: global_private,
                use_tor: global_tor,
            };
            let res = extract_structured(&url, &cfg, Some(&proxies), &opts).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                println!(
                    "Extracted {} fields in {}ms\n\n{}",
                    res.data.len(),
                    res.elapsed_ms,
                    wrap_untrusted_content(
                        &res.final_url,
                        &serde_json::to_string_pretty(&res.data).unwrap_or_default()
                    )
                );
            }
        }

        Commands::Research {
            query,
            sources,
            limit,
            crawl_top,
            no_auto,
            no_rerank,
            proxy,
            browser,
        } => {
            let src_list: Vec<String> = sources
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            let opts = ResearchOptions {
                sources: src_list,
                limit,
                crawl_top,
                auto_research: !no_auto,
                hidden_gems: true,
                rerank_with_liquid: !no_rerank,
                use_proxy: proxy,
                private_mode: global_private,
                use_tor: global_tor,
                use_browser: browser,
                max_markdown_chars: 16_000,
            };
            let dossier = deep_research(&query, &cfg, Some(&proxies), &opts).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&dossier).unwrap());
            } else {
                let body = research_body(&dossier);
                println!(
                    "Research complete in {}ms (Liquid d1: {})\n\n{}",
                    dossier.elapsed_ms,
                    dossier.reranked_with_liquid,
                    wrap_untrusted_content("research_dossier", &body)
                );
            }
        }

        Commands::Scrape {
            urls,
            browser,
            no_archive,
            proxy,
            max_chars,
            concurrency,
            raw_html,
        } => {
            let opts = ScrapeOptions {
                use_browser: browser,
                fallback_archive: !(no_archive || global_private || global_tor),
                use_proxy: proxy,
                private_mode: global_private,
                use_tor: global_tor,
                max_markdown_chars: max_chars,
                include_raw_html: raw_html,
            };
            if urls.len() == 1 {
                let res = scrape_url(&urls[0], &cfg, Some(&proxies), &opts).await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&res).unwrap());
                } else {
                    let header = format!(
                        "# {}\nURL: {}\nTier: {} | HTTP {} | {}ms\n",
                        res.title, res.final_url, res.fetch_tier, res.status, res.elapsed_ms
                    );
                    let mut content = format!("{header}\n{}", res.markdown);
                    if let Some(prod) = &res.product {
                        content.push_str(&format!(
                            "\n\nProduct Metadata: {}",
                            serde_json::to_string(prod).unwrap_or_default()
                        ));
                    }
                    if !res.injection_warnings.is_empty() {
                        eprintln!(
                            "warning: prompt-injection signals detected: {:?}",
                            res.injection_warnings
                        );
                    }
                    println!("{}", wrap_untrusted_content(&res.final_url, &content));
                }
            } else {
                let started = std::time::Instant::now();
                let batch = scrape_batch(&urls, concurrency, &cfg, Some(&proxies), &opts).await;
                let mut pages = Vec::new();
                let mut errors = Vec::new();
                for item in batch {
                    match item {
                        Ok(p) => pages.push(p),
                        Err(e) => errors.push(e),
                    }
                }
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "safety_notice": UNTRUSTED_DATA_NOTICE,
                            "requested": urls.len(),
                            "succeeded": pages.len(),
                            "failed": errors.len(),
                            "elapsed_ms": started.elapsed().as_millis() as u64,
                            "pages": pages,
                            "errors": errors
                        }))
                        .unwrap()
                    );
                } else {
                    println!(
                        "Batch scraped {}/{} pages in {}ms\n{}",
                        pages.len(),
                        urls.len(),
                        started.elapsed().as_millis(),
                        UNTRUSTED_DATA_NOTICE
                    );
                    for p in &pages {
                        println!(
                            "- {} ({} chars, {}ms)",
                            p.final_url,
                            p.markdown.len(),
                            p.elapsed_ms
                        );
                    }
                }
            }
        }

        Commands::Crawl {
            url,
            depth,
            max_pages,
            include,
            exclude,
            proxy,
        } => {
            let opts = CrawlOptions {
                max_depth: depth,
                max_pages,
                include_prefix: include,
                exclude_prefix: exclude,
                scrape: ScrapeOptions {
                    use_proxy: proxy,
                    private_mode: global_private,
                    use_tor: global_tor,
                    ..ScrapeOptions::default()
                },
                ..CrawlOptions::default()
            };
            let res = crawl_site(&url, &cfg, Some(&proxies), &opts).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                println!(
                    "Crawled {} pages ({} failed) in {}ms\n{}",
                    res.pages_crawled, res.pages_failed, res.elapsed_ms, UNTRUSTED_DATA_NOTICE
                );
                for p in &res.pages {
                    println!("- {} ({} chars)", p.final_url, p.markdown.len());
                }
            }
        }

        Commands::Map { url, limit } => {
            let res = map_site(&url, &cfg, limit).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                println!(
                    "Discovered {} URLs ({} from sitemap.xml) in {}ms:",
                    res.total_urls, res.sitemap_urls_found, res.elapsed_ms
                );
                for u in &res.urls {
                    println!("{u}");
                }
            }
        }

        Commands::X { action } => {
            let required = matches!(
                action,
                XAction::Search {
                    require_proxy: true,
                    ..
                }
            );
            let piped = matches!(
                action,
                XAction::Search {
                    token_stdin: true,
                    ..
                }
            );
            // An explicitly protected request never borrows a public proxy
            // discovered by the shared pool.
            let configured = ProxyPool::new(cfg.proxy.clone(), cfg.network.clone());
            let transport = resolve_transport(
                global_private,
                global_tor,
                required,
                None,
                &cfg,
                Some(if required || piped {
                    &configured
                } else {
                    &proxies
                }),
            )
            .await?;
            require_x_route(required, transport.proxy_url.as_deref())?;
            select_x_access(&mut cfg, piped, || {
                #[cfg(unix)]
                {
                    pipe_token(&std::io::stdin())
                }
                #[cfg(not(unix))]
                {
                    Err(pipe_error())
                }
            })?;
            let client = build_client_with_privacy(
                &cfg.network,
                transport.proxy_url.as_deref(),
                transport.private_mode,
            )?;
            match action {
                XAction::Search {
                    query,
                    limit,
                    latest,
                    max_pages,
                    ..
                } => {
                    let opts = x::XSearchOptions {
                        limit,
                        latest,
                        max_pages,
                    };
                    let res = x::search_x_with_client(&client, &query, &opts, &cfg, Some(&proxies))
                        .await?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&res).unwrap());
                    } else {
                        let mut body = String::new();
                        for p in &res.posts {
                            body.push_str(&format!(
                                "@{} ({}) [likes:{} reposts:{}]\n{}\n\n",
                                p.author_handle, p.url, p.likes, p.reposts, p.text
                            ));
                        }
                        println!(
                            "X search ({} posts via {} in {}ms)\n\n{}",
                            res.posts.len(),
                            res.mode,
                            res.elapsed_ms,
                            wrap_untrusted_content("x_posts", &body)
                        );
                    }
                }
                XAction::Post { target } => {
                    let post = x::fetch_post_with_client(&client, &target, &cfg).await?;
                    if cli.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "safety_notice": UNTRUSTED_DATA_NOTICE,
                                "post": post
                            }))
                            .unwrap()
                        );
                    } else {
                        let mut body = format!(
                            "@{} ({}) [{} | likes:{} reposts:{}]\n{}",
                            post.author_handle,
                            post.url,
                            post.mode,
                            post.likes,
                            post.reposts,
                            post.text
                        );
                        if let Some(art) = &post.article {
                            body.push_str(&format!(
                                "\n\nArticle: {}",
                                art.title.as_deref().unwrap_or("(untitled)")
                            ));
                        }
                        println!("{}", wrap_untrusted_content(&post.url, &body));
                    }
                }
                XAction::Thread { target, max_depth } => {
                    let thread =
                        x::fetch_thread_with_client(&client, &target, max_depth, &cfg).await?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&thread).unwrap());
                    } else {
                        let mut body = String::new();
                        for (i, p) in thread.posts.iter().enumerate() {
                            body.push_str(&format!(
                                "{}. @{} ({}) [{}]\n{}\n\n",
                                i + 1,
                                p.author_handle,
                                p.url,
                                p.mode,
                                p.text
                            ));
                        }
                        if let Some(m) = &thread.missing {
                            body.push_str(&format!(
                                "[missing parent post {}: {}]\n",
                                m.id, m.reason
                            ));
                        }
                        println!(
                            "X thread ({} posts, complete: {} in {}ms)\n\n{}",
                            thread.posts.len(),
                            thread.complete,
                            thread.elapsed_ms,
                            wrap_untrusted_content("x_thread", &body)
                        );
                    }
                }
                XAction::Article { target } => {
                    let (post, article) =
                        x::fetch_article_with_client(&client, &target, &cfg).await?;
                    if cli.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "safety_notice": UNTRUSTED_DATA_NOTICE,
                                "post": post,
                                "article": article
                            }))
                            .unwrap()
                        );
                    } else {
                        let title = article.title.as_deref().unwrap_or("(untitled)");
                        let content = article
                            .plain_text
                            .as_deref()
                            .or(article.preview_text.as_deref())
                            .unwrap_or(&post.text);
                        let body = format!(
                            "# {title}\nBy @{} ({})\n\n{content}",
                            post.author_handle, post.url
                        );
                        println!("{}", wrap_untrusted_content(&post.url, &body));
                    }
                }
            }
        }

        Commands::Reddit { action } => {
            let transport = resolve_transport(
                global_private,
                global_tor,
                false,
                None,
                &cfg,
                Some(&proxies),
            )
            .await?;
            let client = build_client_with_privacy(
                &cfg.network,
                transport.proxy_url.as_deref(),
                transport.private_mode,
            )?;
            match action {
                RedditAction::Search {
                    query,
                    subreddit,
                    sort,
                    limit,
                } => {
                    let res = reddit::search_reddit_with_client(
                        &client,
                        &query,
                        subreddit.as_deref(),
                        &sort,
                        limit,
                        &cfg,
                    )
                    .await?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&res).unwrap());
                    } else {
                        let mut body = String::new();
                        for (i, p) in res.posts.iter().enumerate() {
                            body.push_str(&format!(
                                "{}. [r/{}] {} ({})\n   {}\n\n",
                                i + 1,
                                p.subreddit,
                                p.title,
                                p.url,
                                p.selftext.chars().take(280).collect::<String>()
                            ));
                        }
                        println!(
                            "Reddit search ({} posts via {} in {}ms)\n\n{}",
                            res.posts.len(),
                            res.mode,
                            res.elapsed_ms,
                            wrap_untrusted_content("reddit_posts", &body)
                        );
                    }
                }
                RedditAction::Sub {
                    subreddit,
                    sort,
                    limit,
                } => {
                    let res = reddit::fetch_subreddit_with_client(
                        &client, &subreddit, &sort, limit, &cfg,
                    )
                    .await?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&res).unwrap());
                    } else {
                        let mut body = String::new();
                        for (i, p) in res.posts.iter().enumerate() {
                            body.push_str(&format!(
                                "{}. {} ({}) [by u/{}]\n   {}\n\n",
                                i + 1,
                                p.title,
                                p.url,
                                p.author.as_deref().unwrap_or("unknown"),
                                p.selftext.chars().take(240).collect::<String>()
                            ));
                        }
                        println!(
                            "r/{} ({} posts via {} in {}ms)\n\n{}",
                            res.subreddit.as_deref().unwrap_or(&subreddit),
                            res.posts.len(),
                            res.mode,
                            res.elapsed_ms,
                            wrap_untrusted_content("reddit_sub", &body)
                        );
                    }
                }
                RedditAction::Thread { target, limit } => {
                    let res =
                        reddit::fetch_thread_with_client(&client, &target, limit, &cfg).await?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(&res).unwrap());
                    } else {
                        let mut body = format!(
                            "# [r/{}] {}\nURL: {}\nBy: u/{}\n\n{}\n\n## Comments ({})\n\n",
                            res.post.subreddit,
                            res.post.title,
                            res.post.url,
                            res.post.author.as_deref().unwrap_or("unknown"),
                            res.post.selftext,
                            res.comments.len()
                        );
                        for c in &res.comments {
                            let indent = "  ".repeat(c.depth.min(4));
                            body.push_str(&format!(
                                "{}- u/{}: {}\n",
                                indent,
                                c.author.as_deref().unwrap_or("unknown"),
                                c.body
                            ));
                        }
                        println!(
                            "Reddit thread via {} ({}ms)\n\n{}",
                            res.mode,
                            res.elapsed_ms,
                            wrap_untrusted_content(&res.url, &body)
                        );
                    }
                }
            }
        }

        Commands::Media { action } => match action {
            MediaAction::Live {
                query,
                twitch_stdin,
                limit,
            } => {
                let report =
                    onair::search(&query, limit, twitch_stdin, global_private || global_tor)
                        .await?;
                if cli.json {
                    println!(
                        "{}",
                        json!({"safety_notice":UNTRUSTED_DATA_NOTICE, "report":report})
                    );
                } else {
                    println!("{report}");
                }
            }
            MediaAction::Find {
                like,
                start_frame,
                start_ms,
                d1,
                query,
                paths,
                limit,
            } => {
                let mut coverage = None;
                let (items, warnings) = if let (true, Some(start)) = (d1, start_frame) {
                    let (items, warnings, window) =
                        media::local::video_window(&query, &paths, limit, &cfg, start).await?;
                    coverage = Some(window);
                    (items, warnings)
                } else if d1 {
                    media::local::rank(&query, &paths, limit, &cfg).await?
                } else if like {
                    let start = start_frame
                        .map(media::local::Start::Frame)
                        .or_else(|| start_ms.map(media::local::Start::Millisecond));
                    media::local::similar_from(
                        query.as_ref(),
                        &paths,
                        limit,
                        &cfg.media.ffmpeg_bin,
                        start,
                    )
                    .await?
                } else {
                    if start_frame.is_some() {
                        return Err(LssError::InvalidArgument {
                            field: "--start-frame".into(),
                            message: "requires --like or --d1".into(),
                        });
                    }
                    (media::local::find(&query, &paths, limit)?, vec![])
                };
                let mut body = json!({"safety_notice": UNTRUSTED_DATA_NOTICE, "untrusted_source": true, "items": items, "warnings":warnings});
                if let Some(window) = coverage {
                    body["video_window"] = json!(window);
                }
                if cli.json {
                    println!("{body}");
                } else {
                    println!(
                        "{}",
                        wrap_untrusted_content("media_find", &body.to_string())
                    );
                }
            }
            MediaAction::Search {
                query,
                platform,
                limit,
                proxy,
            } => {
                let transport = resolve_transport(
                    global_private,
                    global_tor,
                    proxy,
                    None,
                    &cfg,
                    Some(&proxies),
                )
                .await?;
                let chosen_proxy = transport.proxy_url;
                if matches!(
                    platform.as_str(),
                    "rumble" | "twitch" | "odysee" | "podcasts"
                ) {
                    let client = build_client_with_privacy(
                        &cfg.network,
                        chosen_proxy.as_deref(),
                        transport.private_mode,
                    )?;
                    let hits = match platform.as_str() {
                        "rumble" => media::search_rumble(&client, &query, limit).await?,
                        "twitch" => media::search_twitch(&client, &query, limit).await?,
                        "odysee" => media::search_odysee(&client, &query, limit).await?,
                        _ => media::search_podcasts(&client, &query, limit).await?,
                    };
                    if cli.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "safety_notice": UNTRUSTED_DATA_NOTICE,
                                "items": hits
                            }))
                            .unwrap()
                        );
                    } else {
                        let mut body = String::new();
                        for (i, h) in hits.iter().enumerate() {
                            body.push_str(&format!(
                                "{}. {} ({}) [{}]\n",
                                i + 1,
                                h.title,
                                h.url,
                                h.source
                            ));
                        }
                        println!("{}", wrap_untrusted_content("media_search", &body));
                    }
                } else {
                    let items = media::search_media_platform(
                        &query,
                        &platform,
                        limit,
                        chosen_proxy.as_deref(),
                        &cfg.media,
                    )
                    .await?;
                    if cli.json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "safety_notice": UNTRUSTED_DATA_NOTICE,
                                "items": items
                            }))
                            .unwrap()
                        );
                    } else {
                        let mut body = String::new();
                        for (i, m) in items.iter().enumerate() {
                            body.push_str(&format!(
                                "{}. {} ({}) [{}]\n",
                                i + 1,
                                m.title,
                                m.url,
                                m.extractor
                            ));
                        }
                        println!("{}", wrap_untrusted_content("media_search", &body));
                    }
                }
            }
            MediaAction::Info { url, proxy } => {
                let transport = resolve_transport(
                    global_private,
                    global_tor,
                    proxy,
                    None,
                    &cfg,
                    Some(&proxies),
                )
                .await?;
                let item =
                    media::inspect_media(&url, transport.proxy_url.as_deref(), &cfg.media).await?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "safety_notice": UNTRUSTED_DATA_NOTICE,
                        "item": item
                    }))
                    .unwrap()
                );
            }
            MediaAction::Transcript {
                url,
                lang,
                query,
                proxy,
            } => {
                media::validate_media_url(&url)?;
                let transport = resolve_transport(
                    global_private,
                    global_tor,
                    proxy,
                    None,
                    &cfg,
                    Some(&proxies),
                )
                .await?;
                let tr = media::fetch_transcript_with_query(
                    &url,
                    &lang,
                    query.as_deref(),
                    transport.proxy_url.as_deref(),
                    &cfg.media,
                )
                .await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&tr).unwrap());
                } else if query.is_some() {
                    let body = if tr.cues.is_empty() {
                        "No matching transcript cues.".to_string()
                    } else {
                        tr.cues
                            .iter()
                            .map(|c| format!("[{}..{}] {}", c.start_ms, c.end_ms, c.text))
                            .collect::<Vec<_>>()
                            .join("\n")
                    };
                    println!("{}", wrap_untrusted_content(&tr.url, &body));
                } else {
                    println!("{}", wrap_untrusted_content(&tr.url, &tr.text));
                }
            }
            MediaAction::Download {
                url,
                out_dir,
                filename,
                audio_only,
                start_ms,
                end_ms,
                proxy,
            } => {
                // Fail fast on malformed URL or clip bounds before resolving transport or touching disk.
                media::validate_media_url(&url)?;
                media::download_section_arg(start_ms, end_ms)?;
                let transport = resolve_transport(
                    global_private,
                    global_tor,
                    proxy,
                    None,
                    &cfg,
                    Some(&proxies),
                )
                .await?;
                let saved = media::download_media_clipped(
                    &url,
                    &out_dir,
                    filename.as_deref(),
                    audio_only,
                    transport.proxy_url.as_deref(),
                    start_ms,
                    end_ms,
                    &cfg.media,
                )
                .await?;
                if cli.json {
                    println!("{}", json!({ "ok": true, "path": saved }));
                } else {
                    println!("Saved media to {}", saved.display());
                }
            }
        },

        Commands::Archive { action } => {
            let series = match &action {
                ArchiveAction::Soundex { state, code } => {
                    Some(microfilm::Series::new(state, code)?)
                }
                _ => None,
            };
            let transport = resolve_transport(
                global_private,
                global_tor,
                false,
                None,
                &cfg,
                Some(&proxies),
            )
            .await?;
            if let Some(series) = series {
                let report = series.search(&cfg.network, &transport).await?;
                if cli.json {
                    println!("{report}");
                } else {
                    println!(
                        "{}",
                        wrap_untrusted_content("census_catalog", &format!("{report:#}"))
                    );
                }
                return Ok(());
            }
            let client = build_client_with_privacy(
                &cfg.network,
                transport.proxy_url.as_deref(),
                transport.private_mode,
            )?;
            let hits = match action {
                ArchiveAction::Frame(_) | ArchiveAction::Soundex { .. } => unreachable!(),
                ArchiveAction::Wikileaks { query, limit } => {
                    archives::search_wikileaks(&client, &query, limit).await?
                }
                ArchiveAction::Loc { query, limit } => {
                    knowledge::search_loc(&client, &query, limit).await?
                }
                ArchiveAction::Openalex { query, limit } => {
                    knowledge::search_openalex(&client, &query, limit, false).await?
                }
                ArchiveAction::Pmc { query, limit } => {
                    knowledge::search_europepmc(&client, &query, limit).await?
                }
                ArchiveAction::Gutenberg { query, limit } => {
                    knowledge::search_gutenberg(&client, &query, limit).await?
                }
                ArchiveAction::Librivox { query, limit } => {
                    knowledge::search_librivox(&client, &query, limit).await?
                }
                ArchiveAction::Openlibrary { query, limit } => {
                    knowledge::search_openlibrary(&client, &query, limit).await?
                }
                ArchiveAction::Doab { query, limit } => {
                    knowledge::search_doab(&client, &query, limit).await?
                }
                ArchiveAction::Catalog { query, url, limit } => {
                    let targets = if url.is_empty() {
                        cfg.search.custom_catalog_urls.clone()
                    } else {
                        url
                    };
                    knowledge::search_custom_catalogs(&client, &targets, &query, limit).await?
                }
                ArchiveAction::Wayback { url, limit } => {
                    archives::search_wayback_cdx(&client, &url, limit).await?
                }
                ArchiveAction::Ia { query, limit } => {
                    archives::search_internet_archive(&client, &query, limit).await?
                }
                ArchiveAction::Arxiv { query, limit } => {
                    archives::search_arxiv(&client, &query, limit).await?
                }
                ArchiveAction::Docs { query, limit } => {
                    archives::search_documentcloud(&client, &query, limit).await?
                }
                ArchiveAction::Court { query, limit } => {
                    archives::search_courtlistener(&client, &query, limit).await?
                }
            };
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "safety_notice": UNTRUSTED_DATA_NOTICE,
                        "total_hits": hits.len(),
                        "hits": hits
                    }))
                    .unwrap()
                );
            } else {
                let mut body = String::new();
                for (i, h) in hits.iter().enumerate() {
                    body.push_str(&format!(
                        "{}. [{}]({}) [{}]\n   {}\n\n",
                        i + 1,
                        h.title,
                        h.url,
                        h.source,
                        h.snippet
                    ));
                }
                println!("{}", wrap_untrusted_content("archive_results", &body));
            }
        }

        Commands::Decide {
            state,
            images,
            files,
            nouls,
            questions_json,
        } => {
            let mut img_uris = Vec::new();
            for p in &images {
                let (uri, _) =
                    liquid::encode_media_file_data_uri(p, cfg.liquid.max_media_bytes).await?;
                img_uris.push(uri);
            }
            let mut file_uris = Vec::new();
            for p in &files {
                let (uri, is_img) =
                    liquid::encode_media_file_data_uri(p, cfg.liquid.max_media_bytes).await?;
                if is_img {
                    img_uris.push(uri);
                } else {
                    file_uris.push(uri);
                }
            }

            let questions: BTreeMap<String, DecisionQuestion> = if let Some(raw_q) = questions_json
            {
                serde_json::from_str(&raw_q).map_err(|e| LssError::InvalidArgument {
                    field: "questions_json".to_string(),
                    message: e.to_string(),
                })?
            } else {
                let mut map = BTreeMap::new();
                for spec in nouls {
                    let (name, instr) =
                        spec.split_once('=')
                            .ok_or_else(|| LssError::InvalidArgument {
                                field: "noul".to_string(),
                                message: format!("expected 'name=question text', got '{spec}'"),
                            })?;
                    map.insert(
                        name.trim().to_string(),
                        DecisionQuestion::noul(instr.trim()),
                    );
                }
                if map.is_empty() {
                    return Err(LssError::InvalidArgument {
                        field: "questions".to_string(),
                        message: "provide at least one --noul name=question or --questions-json"
                            .to_string(),
                    });
                }
                map
            };

            let state_val = match state {
                Some(s) => serde_json::from_str::<Value>(&s).unwrap_or(Value::String(s)),
                None => Value::Null,
            };

            let req = DecisionRequest {
                state: state_val,
                images: img_uris,
                files: file_uris,
                questions,
            };
            let res = liquid::decide(&req, &cfg.liquid).await?;
            println!("{}", serde_json::to_string_pretty(&res).unwrap());
        }

        Commands::Proxy { action } => match action {
            ProxyAction::Routes => {
                println!("{}", ProxyPool::routes(cfg.proxy, cfg.network).await);
            }
            ProxyAction::List => {
                let list = proxies.list().await;
                println!("{}", serde_json::to_string_pretty(&list).unwrap());
            }
            ProxyAction::Refresh { max_candidates } => {
                let report = proxies.refresh_free_proxies(max_candidates).await?;
                println!("{}", serde_json::to_string_pretty(&report).unwrap());
            }
            ProxyAction::Tor { verify } => {
                let status = download::probe_tor_status(&cfg.proxy.tor_socks_url, verify).await;
                println!("{}", serde_json::to_string_pretty(&status).unwrap());
            }
        },

        Commands::Save {
            mut url,
            out_dir,
            name,
            original,
            direct,
        } => {
            use std::io::{IsTerminal, Read};
            if url == "-" {
                let stdin = std::io::stdin();
                let invalid =
                    || LssError::Config("Pipe one public URL of at most 4096 bytes.".into());
                if stdin.is_terminal() {
                    return Err(invalid());
                }
                url.clear();
                stdin
                    .lock()
                    .take(4099)
                    .read_to_string(&mut url)
                    .map_err(|_| invalid())?;
                if url.ends_with('\n') {
                    url.pop();
                    if url.ends_with('\r') {
                        url.pop();
                    }
                }
            }
            let receipt =
                download::save::save(&url, &out_dir, name.as_deref(), original, direct, &cfg)
                    .await?;
            if cli.json {
                println!("{receipt}");
            } else {
                println!(
                    "Saved {} ({} bytes, {} warnings)\nSHA-256 {}",
                    out_dir
                        .join(receipt["filename"].as_str().unwrap())
                        .display(),
                    receipt["bytes"],
                    receipt["warnings"],
                    receipt["sha256"].as_str().unwrap()
                );
            }
        }
        Commands::Download {
            url_or_magnet,
            out_dir,
            filename,
            force_tor,
            direct,
            media: use_ytdlp,
            audio_only,
            provider,
        } => {
            let opts = DownloadOptions {
                out_dir,
                filename,
                require_privacy: !direct,
                force_tor: force_tor || global_tor,
                use_ytdlp,
                audio_only,
                debrid_provider: provider,
                ..DownloadOptions::default()
            };
            let res =
                download::download_secure(&url_or_magnet, &opts, &cfg, Some(&proxies)).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                println!(
                    "Downloaded {} bytes via {:?} to {} ({}ms, scan: {})",
                    res.bytes_written,
                    res.route,
                    res.saved_path,
                    res.elapsed_ms,
                    res.scan
                        .as_ref()
                        .map(|s| if s.clean { "CLEAN" } else { "WARNINGS" })
                        .unwrap_or("skipped")
                );
            }
        }

        Commands::Ingest {
            target,
            query,
            chunk_tokens,
            top_chunks,
            max_chars,
            proxy,
        } => {
            let opts = IngestOptions {
                query,
                chunk_tokens,
                top_chunks,
                max_markdown_chars: max_chars,
                private_mode: global_private,
                use_tor: global_tor,
                use_proxy: proxy,
            };
            let res = ingest::ingest_target(&target, &cfg, Some(&proxies), &opts).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res).unwrap());
            } else {
                let mut body = format!(
                    "# {} ({})\nChars: {} (~{} tokens) | Chunks: {}/{} | Scan: {} | {}ms\n\n",
                    res.title,
                    res.format,
                    res.total_chars,
                    res.approx_total_tokens,
                    res.chunks.len(),
                    res.total_chunks,
                    if res.scan.clean { "CLEAN" } else { "WARNINGS" },
                    res.elapsed_ms
                );
                if let Some(manual) = res.metadata.get("manual") {
                    body.push_str("Check the edition and trim. Contents links are unverified.\n");
                    if let Some(leads) = manual["leads"].as_array() {
                        for lead in leads {
                            body.push_str(&format!("- {} {}\n", lead["label"], lead["url"]));
                        }
                    }
                    if manual["at_limit"] == true {
                        body.push_str("Partial results. Try a narrower topic or section.\n");
                    }
                }
                if res.query_ranked {
                    for c in &res.chunks {
                        body.push_str(&format!(
                            "## Chunk {} (score {:.3}{})\n{}\n\n",
                            c.index,
                            c.score,
                            c.heading
                                .as_deref()
                                .map(|h| format!(" | {h}"))
                                .unwrap_or_default(),
                            c.text
                        ));
                    }
                } else {
                    body.push_str(&res.markdown);
                }
                println!("{}", wrap_untrusted_content(&res.source, &body));
            }
        }

        Commands::Scan {
            path,
            text,
            sigs,
            clamav_system,
            yara_rules,
            no_builtin_yara,
            no_unpack,
            max_depth,
            fail_on_threat,
            no_hash,
        } => {
            let custom_db = match sigs.as_deref() {
                Some(p) => Some(CustomSigDb::load_clamav_file(p)?),
                None if clamav_system => match CustomSigDb::load_system_clamav() {
                    Some(res) => Some(res?),
                    None => {
                        return Err(LssError::Io {
                            path: "/opt/homebrew/var/lib/clamav".to_string(),
                            message: "no system ClamAV database directory found".to_string(),
                        });
                    }
                },
                None => None,
            };
            let yara_engine = if !yara_rules.is_empty() {
                let refs: Vec<&std::path::Path> = yara_rules.iter().map(|p| p.as_path()).collect();
                Some(scanner::YaraEngine::from_paths(&refs, !no_builtin_yara)?)
            } else {
                None
            };
            let limits = scanner::UnpackLimits {
                max_depth,
                ..Default::default()
            };
            let opts = scanner::ScanOptions {
                custom_db: custom_db.as_ref(),
                yara_engine: yara_engine.as_ref(),
                use_builtin_yara: !no_builtin_yara && !no_hash,
                compute_sha256: !no_hash,
                unpack_containers: !no_unpack && !no_hash,
                inspect_binaries: !no_hash,
                unpack_limits: limits,
            };
            if let Some(raw_text) = text {
                let report = scanner::scan_bytes_advanced(raw_text.as_bytes(), "<text>", &opts);
                let infected = !report.clean;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&report).unwrap());
                } else {
                    println!(
                        "{} | {} bytes | {:.1} MB/s | {} finding(s)",
                        if report.clean { "CLEAN" } else { "THREAT" },
                        report.bytes_scanned,
                        report.throughput_mb_s,
                        report.findings.len()
                    );
                    for f in &report.findings {
                        let loc = f
                            .container_path
                            .as_deref()
                            .map(|c| format!(" [{c}]"))
                            .unwrap_or_default();
                        println!("  [{:?}] {}{}: {}", f.severity, f.rule, loc, f.detail);
                    }
                }
                if fail_on_threat && infected {
                    std::process::exit(2);
                }
            } else if let Some(target_path) = path {
                let batch = scanner::scan_path_advanced(&target_path, &opts)?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&batch).unwrap());
                } else {
                    println!(
                        "Scanned {} file(s) ({} bytes) in {}ms ({:.1} MB/s) | infected: {}",
                        batch.files_scanned,
                        batch.total_bytes,
                        batch.elapsed_ms,
                        batch.throughput_mb_s,
                        batch.infected_files
                    );
                    for r in &batch.reports {
                        if !r.clean {
                            println!("  [THREAT] {} ({})", r.target, r.detected_magic);
                            for f in &r.findings {
                                let loc = f
                                    .container_path
                                    .as_deref()
                                    .map(|c| format!(" [{c}]"))
                                    .unwrap_or_default();
                                println!(
                                    "    - [{:?}] {}{}: {}",
                                    f.severity, f.rule, loc, f.detail
                                );
                            }
                        }
                    }
                }
                if fail_on_threat && batch.infected_files > 0 {
                    std::process::exit(2);
                }
            } else {
                return Err(LssError::InvalidArgument {
                    field: "path".to_string(),
                    message: "provide a file/directory path or --text to scan".to_string(),
                });
            }
        }

        Commands::Debrid { action } => match action {
            DebridAction::Providers => {
                let configured = cfg.debrid.configured_providers();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "supported": ["real-debrid", "torbox", "alldebrid", "premiumize"],
                        "configured": configured
                    }))
                    .unwrap()
                );
            }
            DebridAction::Check {
                hash_or_magnet,
                provider,
            } => {
                let res = debrid::check_cached(
                    &hash_or_magnet,
                    provider.as_deref(),
                    &cfg.debrid,
                    &cfg.network,
                )
                .await?;
                println!("{}", serde_json::to_string_pretty(&res).unwrap());
            }
            DebridAction::Resolve {
                url_or_magnet,
                provider,
            } => {
                let res = debrid::resolve_link(
                    &url_or_magnet,
                    provider.as_deref(),
                    &cfg.debrid,
                    &cfg.network,
                )
                .await?;
                println!("{}", serde_json::to_string_pretty(&res).unwrap());
            }
        },

        Commands::Ocr {
            target,
            mode,
            max_pages,
            json_schema,
            proxy,
        } => {
            extra_cmds::run_ocr_cmd(
                &target,
                &mode,
                max_pages,
                json_schema,
                proxy,
                global_private,
                global_tor,
                cli.json,
                &cfg,
                &proxies,
            )
            .await?;
        }

        Commands::Index {
            target,
            collection,
            chunk_tokens,
            proxy,
        } => {
            extra_cmds::run_index_cmd(
                &target,
                collection,
                chunk_tokens,
                proxy,
                global_private,
                global_tor,
                cli.json,
                &cfg,
                &proxies,
            )
            .await?;
        }

        Commands::Recall {
            query,
            collection,
            source_filter,
            limit,
        } => {
            extra_cmds::run_recall_cmd(&query, collection, source_filter, limit, cli.json, &cfg)
                .await?;
        }

        Commands::Source { action } => match action {
            SourceAction::Add {
                name,
                url,
                kind,
                category,
                preset,
                header,
                item_selector,
                title_selector,
                link_selector,
                snippet_selector,
                browser,
            } => {
                let mut headers = BTreeMap::new();
                for h in header {
                    if let Some((k, v)) = h.split_once(':') {
                        headers.insert(k.trim().to_string(), v.trim().to_string());
                    }
                }
                let spec = CustomSourceSpec {
                    name,
                    url_template: url,
                    kind: kind.to_ascii_lowercase(),
                    category: category.to_ascii_lowercase(),
                    presets: parse_csv_opt(preset),
                    headers,
                    item_selector,
                    title_selector,
                    link_selector,
                    snippet_selector,
                    use_browser: browser,
                    enabled: true,
                };
                let (saved, path) = custom_sources::upsert_custom_source(spec)?;
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "ok": true,
                            "source": saved.redacted(),
                            "registry_path": path
                        }))
                        .unwrap()
                    );
                } else {
                    println!(
                        "Registered custom source '{}' -> {} (saved to {})",
                        saved.name,
                        saved.url_template,
                        path.display()
                    );
                    println!(
                        "Test it now: lss source test {} --query \"example\" --json",
                        saved.name
                    );
                }
            }
            SourceAction::List => {
                let list: Vec<CustomSourceSpec> = custom_sources::load_custom_sources()
                    .into_iter()
                    .map(|s| s.redacted())
                    .collect();
                let path = custom_sources::sources_registry_path().ok();
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "registry_path": path,
                            "count": list.len(),
                            "sources": list
                        }))
                        .unwrap()
                    );
                } else if list.is_empty() {
                    println!(
                        "No custom sources registered yet. Add one with:\n  lss source add <name> --url \"https://example.org/search?q={{query}}\" --preset books"
                    );
                } else {
                    for s in &list {
                        println!(
                            "- {} [{} | presets: {:?} | browser: {}] -> {}",
                            s.name, s.kind, s.presets, s.use_browser, s.url_template
                        );
                    }
                }
            }
            SourceAction::Remove { name } => {
                let removed = custom_sources::remove_custom_source(&name)?;
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "ok": true,
                            "name": name,
                            "removed": removed
                        }))
                        .unwrap()
                    );
                } else if removed {
                    println!("Removed custom source '{name}'.");
                } else {
                    println!("Custom source '{name}' was not found.");
                }
            }
            SourceAction::Test {
                name,
                query,
                limit,
                proxy,
            } => {
                let spec = custom_sources::get_custom_source(&name).ok_or_else(|| {
                    LssError::InvalidArgument {
                        field: "name".to_string(),
                        message: format!(
                            "custom source '{name}' not found (run `lss source list`)"
                        ),
                    }
                })?;
                let transport = resolve_transport(
                    global_private,
                    global_tor,
                    proxy,
                    None,
                    &cfg,
                    Some(&proxies),
                )
                .await?;
                let client = build_client_with_privacy(
                    &cfg.network,
                    transport.proxy_url.as_deref(),
                    transport.private_mode,
                )?;
                let started = std::time::Instant::now();
                let hits = custom_sources::query_custom_source(
                    &client,
                    &spec,
                    &query,
                    limit,
                    &cfg,
                    transport.proxy_url.as_deref(),
                    transport.via_tor,
                    transport.private_mode,
                )
                .await?;
                let elapsed_ms = started.elapsed().as_millis() as u64;
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "safety_notice": UNTRUSTED_DATA_NOTICE,
                            "source": spec.name,
                            "query": query,
                            "elapsed_ms": elapsed_ms,
                            "total_hits": hits.len(),
                            "hits": hits
                        }))
                        .unwrap()
                    );
                } else {
                    println!(
                        "Custom source '{}' returned {} hit(s) in {}ms",
                        spec.name,
                        hits.len(),
                        elapsed_ms
                    );
                    for (i, h) in hits.iter().enumerate() {
                        println!("{}. {} -> {}", i + 1, h.title, h.url);
                    }
                }
            }
        },

        Commands::Cache { action } => match action {
            CacheAction::Clear => {
                let (files, bytes) = cache::clear_cache();
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "ok": true,
                            "removed_files": files,
                            "removed_bytes": bytes
                        }))
                        .unwrap()
                    );
                } else {
                    println!("Cleared cache: removed {files} file(s) ({bytes} bytes).");
                }
            }
        },

        Commands::Serve { bind } => {
            server::run_server(bind, cfg).await?;
        }

        Commands::Setup { force, mcp } => {
            let path = Config::default_config_path().ok_or_else(|| {
                LssError::Config(
                    "could not determine config directory (HOME/XDG_CONFIG_HOME/APPDATA/USERPROFILE)"
                        .into(),
                )
            })?;
            let wrote = if !path.exists() || force {
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .map_err(|e| LssError::Io {
                            path: parent.display().to_string(),
                            message: e.to_string(),
                        })?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = std::fs::set_permissions(
                            parent,
                            std::fs::Permissions::from_mode(0o700),
                        );
                    }
                }
                tokio::fs::write(&path, Config::sample_toml())
                    .await
                    .map_err(|e| LssError::Io {
                        path: path.display().to_string(),
                        message: e.to_string(),
                    })?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                }
                true
            } else {
                false
            };

            let bin_path = std::env::current_exe()
                .ok()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "lss".to_string());
            let mcp_snippet = json!({
                "mcpServers": {
                    "local-studio-search": {
                        "command": "local-studio-search-mcp",
                        "env": {
                            "LSS_BIN": bin_path
                        }
                    }
                }
            });

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "config_path": path,
                        "config_written": wrote,
                        "lss_binary": bin_path,
                        "liquid_command": "llama-server -hf LiquidAI/d1-Omni-2B-GGUF:Q8_0 -b 8192 -ub 8192",
                        "mcp_command": "local-studio-search-mcp",
                        "mcp_json": mcp_snippet
                    }))
                    .unwrap()
                );
            } else if mcp {
                println!("{}", serde_json::to_string_pretty(&mcp_snippet).unwrap());
            } else {
                println!(
                    "Config: {} ({})",
                    path.display(),
                    if wrote {
                        "written with 0600 permissions"
                    } else {
                        "already exists; pass --force to overwrite"
                    }
                );
                println!("Binary: {bin_path}");
                println!("\nStart local Liquid d1-Omni-2B multimodal decision server (optional):");
                println!("  llama-server -hf LiquidAI/d1-Omni-2B-GGUF:Q8_0 -b 8192 -ub 8192");
                println!("\nAdd MCP server to Claude Code / Codex / Cursor / Antigravity:");
                println!(
                    "  claude mcp add --scope user local-studio-search -- local-studio-search-mcp"
                );
                println!("\nOr print raw MCP JSON config:");
                println!("  lss setup --mcp");
            }
        }

        Commands::Doctor => {
            let report = doctor::run_doctor(&cfg).await;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&report).unwrap());
            } else {
                println!("Magnus v{}", report.version);
                for c in &report.checks {
                    let badge = if c.ok { "OK  " } else { "INFO" };
                    println!("[{badge}] {:20} {}", c.name, c.detail);
                    if let Some(h) = &c.hint {
                        println!("       -> {h}");
                    }
                }
            }
        }
    }

    Ok(())
}

fn parse_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn parse_csv_opt(raw: Option<String>) -> Vec<String> {
    raw.map(|s| parse_csv(&s)).unwrap_or_default()
}
