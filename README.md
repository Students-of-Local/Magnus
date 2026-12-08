<p align="center">
  <img src="docs/brand/mark.svg" width="84" alt="Local Studio mark: a cobalt disc cut by a cloud with three inner leaves">
</p>

<h1 align="center">Local Studio Search (<code>lss</code>)</h1>

<p align="center">
  Single-binary Rust search, crawl, social, archive, media, and multimodal decision engine for Linux, macOS, and Windows, paired with a thin TypeScript MCP server and SDK.
</p>

Local Studio Search gives AI agents fast, local access to the open web, primary archives (WikiLeaks, Internet Archive, Wayback Machine, arXiv, DocumentCloud, CourtListener), ban-free social and forum sources (X, Reddit, Bluesky, Hacker News), Amazon product listings, and 1,000+ video/audio platforms, plus local multimodal triage with Liquid AI's `d1-Omni-2B` decision model.

It compiles to one native binary (`lto = "fat"`, stripped) with zero runtime dependencies (no Docker, Redis, or Python stack) and works out of the box with zero API keys.

## Why `lss` instead of cloud search stacks

| Capability | Exa | Firecrawl | SearXNG | Local Studio Search (`lss`) |
| --- | --- | --- | --- | --- |
| Local, zero-cost, single binary | Cloud API (paid) | Cloud/Docker stack | Python + Valkey/Redis | Single native Rust binary (Linux, macOS, Windows) |
| Search + operators + domain filters | Yes | Limited | Yes | 29 built-in sources, `site:`/`-site:`/`filetype:`/`intitle:`, adaptive circuit breaker |
| Social & forums (zero-ban) | Limited | No | Partial | Public X (API v2 BYOK + FxTwitter/Syndication/oEmbed/Nitter/Wayback), Reddit (OAuth + `old.reddit.com` RSS + Arctic Shift), Bluesky AppView |
| Cited answer + highlights + find-similar | Paid API | No | No | `lss answer`, `--highlights`, `lss similar` (100% local Okapi BM25) |
| Clean Markdown + `--raw-html` + `/extract` | Basic | Paid/Docker | No | Readability pruning, `--raw-html`, `/llms.txt` + `robots.txt` map, zero-LLM `lss extract` |
| Unstructured PDF/EPUB/OCR/DOCX/CSV/RSS | No | Partial | No | Built-in `lss ingest`, `LightOnOCR-3-4B` / `GLM-OCR` VLM OCR, `tesseract` fallback |
| Security & privacy | Cloud logged | Cloud logged | Self-hosted | Socket-time SSRF + DNS-rebinding guard, polite per-host rate limiter, `--private`/`--tor`, SIMD AV + prompt-injection scanner |

## Quick start

```bash
git clone https://github.com/Students-of-Local/local-studio-search
cd local-studio-search

# 1. Build the Rust binary and TypeScript MCP server
cargo build --release --bin lss
(cd packages/mcp && npm install && npm run build)

# 2. Write starter config.toml and print ready-to-paste MCP config
./target/release/lss setup --mcp
./target/release/lss doctor
```

Register the 19-tool stdio MCP server in Claude Code, Codex, Cursor, or Antigravity:

```bash
claude mcp add --scope user local-studio-search -- node /path/to/local-studio-search/packages/mcp/dist/cli.js
```

Or link the CLI globally:

```bash
(cd packages/mcp && npm link)
claude mcp add --scope user local-studio-search -- local-studio-search-mcp
```

## Core capabilities

### 1. Parallel multi-source search and auto-research

`lss search` fans out concurrently across engines with per-source deadline budgets (`--timeout-ms`, default 3000 ms), a polite per-host rate limiter with `Retry-After` backoff (0 ms overhead on the first request to a host), an adaptive circuit breaker, bounded owner-only disk+memory TTL caching (`--no-cache`, `LSS_NO_CACHE=1`, or `lss cache clear`), Reciprocal Rank Fusion plus lexical query-token coverage scoring, query operators (`site:`, `-site:`, `filetype:`, `intitle:`, `--include-domains`, `--exclude-domains`), live BM25 passage `--highlights`, and `--hidden-gems`.

`lss answer` runs an Exa `/answer` equivalent locally: parallel search, parallel top-source fetch, corpus-wide Okapi BM25 evidence extraction with `[1]..[N]` exact quotes, and SIMD prompt-injection screening. `lss similar` finds conceptually similar pages while excluding the seed domain by default.

`lss research` runs a multi-wave autonomous research loop: a wide sweep across web, community, and primary archives, followed by orthogonal Wave-2 pivot queries, optional Liquid `d1-Omni-2B` reranking, and parallel Markdown crawling of the top sources.

```bash
# Grounded citation-backed brief ($0 local)
lss answer "transformer attention scaling laws" --sources arxiv,hn,wikipedia --json

# Find similar pages to any seed URL ($0 local)
lss similar "https://arxiv.org/abs/1706.03762" --json

# Search with operators, domain filters, and live BM25 passage highlights
lss search "rust async site:github.com -site:medium.com" --sources gems --highlights --json

# Social and forum sweep (Reddit RSS/Arctic Shift + Bluesky AppView + HN + X)
lss search "local inference benchmarks" --sources social --json

# Dynamically add any custom catalog, search engine, RSS feed, or JSON API without recompiling
lss source add mylib --url "https://catalog.example.org/search?q={query}" --preset books,gems
lss source test mylib --query "linear algebra" --json
lss search "linear algebra" --sources mylib --json

# Deep multi-wave research dossier (JSON)
lss research "LFM3 d1-Omni-2B architecture" --crawl-top 4 --json
```

Supported sources (29 built-in): `ddg` (races DuckDuckGo HTML and Bing RSS), `bing`, `marginalia`, `searxng`, `brave`, `exa` (`LSS_EXA_API_KEY`), `tavily` (`LSS_TAVILY_API_KEY`), `wikipedia`, `hn`, `reddit`, `bluesky` (`bsky`), `github`, `loc` (Library of Congress), `wikileaks`, `archive` (Internet Archive), `wayback` (Wayback Machine CDX), `arxiv`, `openalex`, `pmc` (Europe PMC / PubMed), `gutenberg`, `librivox`, `openlibrary`, `doab`, `catalog` (`LSS_CATALOG_URLS`), `documentcloud`, `courtlistener`, `amazon`, `x`, `media` (`yt-dlp`), `rumble`, `twitch`, `odysee`, and `podcasts`.

Presets for `--sources`: `web`, `social`, `archives`, `books`, `papers`, `video`, `gems`, `commerce`, and `all`.

### 2. Zero-ban social and forum engine (X, Reddit, Bluesky)

Every social connector avoids cookie hijacking and ban-prone internal scraping endpoints, and applies polite per-host pacing plus `Retry-After` cooldowns:

- **X (`lss x search`, `lss x post`, `lss x thread`, `lss x article`):**
  - Tier 1 (Official BYOK): Official X API v2 (`/2/tweets/search/recent` and `/2/tweets/{id}`) when `X_BEARER_TOKEN` is set.
  - Tier 2 (Public zero-auth embed APIs): Races FxTwitter/VxTwitter JSON API and X Syndication (`cdn.syndication.twimg.com`) concurrently, with public oEmbed (`publish.twitter.com/oembed`) fallback for single posts, cycle-safe parent thread walking (`lss x thread`), and NoteTweet / X Article / media / quoted post extraction (`lss x article`).
  - Tier 3 (Public RSS mirrors): Races configured Nitter/RSS mirrors concurrently with tight timeouts.
  - Tier 4 (Zero-key index + Wayback): Strict host-filtered `site:x.com OR site:twitter.com` web search (rewriting `from:` cleanly and dropping non-X hosts) plus Wayback CDX recovery when posts are unavailable.
- **Reddit (`lss reddit search`, `lss reddit sub`, `lss reddit thread`, and `lss search --sources reddit`):**
  - Tier 1 (Official BYOK): `oauth.reddit.com` when `REDDIT_ACCESS_TOKEN` is configured.
  - Tier 2 (Official public Atom/RSS feeds): `old.reddit.com/search.rss`, `/r/{sub}/.rss`, and `/r/{sub}/comments/{id}/.rss` with a compliant descriptive User-Agent (avoids Reddit's JSON rate-limit IP bans).
  - Tier 3 (Public archival JSON): Arctic Shift (`arctic-shift.photon-reddit.com`) for search, subreddit listings, and historical threads.
  - Tier 4 (Zero-key index): Strict `site:reddit.com` host-filtered search.
- **Bluesky (`lss search --sources bluesky` / `bsky`):**
  - Queries the open zero-auth AppView endpoint (`public.api.bsky.app/xrpc/app.bsky.feed.searchPosts`) directly.

```bash
lss x post "https://x.com/user/status/1234567890" --json
lss x thread "https://x.com/user/status/1234567890" --max-depth 20 --json
lss x article "https://x.com/user/status/1234567890" --json
lss reddit search "rust async" --subreddit rust --json
lss reddit sub rust --sort hot --limit 10 --json
lss reddit thread "https://www.reddit.com/r/rust/comments/1abcde/" --limit 30 --json
lss search "open weights" --sources bluesky --json
```

### 3. Scraping, structured extraction, VLM OCR, and Qdrant hybrid memory

`lss scrape`, `lss extract`, `lss crawl`, `lss map`, `lss ingest`, and `lss ocr` convert HTML (Readability prose-density scoring, boilerplate pruning, Markdown tables, optional `--raw-html`), PDFs, standalone document images (PNG/JPG/WEBP), EPUBs, DOCX/PPTX/ODT office files, CSV/TSV tables, RSS/Atom/XML feeds, JSON/JSONL, and raw text into clean Markdown, structured JSON (`lss extract`), and BM25 query-ranked agent chunks. `lss map` probes `/llms.txt`, `/sitemap.xml`, `/robots.txt` Sitemaps, and root links concurrently.

- **SOTA VLM OCR (`lss ocr` and auto-OCR in `lss ingest`):** Point `LSS_OCR_URL` at any OpenAI-compatible local VLM server (vLLM, `llama-server`, SGLang, or Ollama) running `lightonai/LightOnOCR-3-4B` or `zai-org/GLM-OCR` (`ggml-org/GLM-OCR-GGUF`). Falls back to local `tesseract` when no VLM server is running.
- **Optional Qdrant hybrid memory (`lss index` / `lss recall`):** Zero-dependency REST client over Qdrant (`LSS_QDRANT_URL=http://127.0.0.1:6333`) combining native BM25 IDF sparse vectors with optional dense embeddings (`LSS_EMBED_URL`) via Qdrant Universal Query RRF.
- **Browser and Wayback escalation:** Direct Rust HTTP/2 (`rustls`) -> 5-tier browser escalation (Browserless v2, Local Studio Use, headless Chromium/Chrome/Brave/Edge in an isolated ephemeral profile, custom renderer) -> Wayback Machine CDX recovery (`--no-archive` disables it). Anti-bot challenge pages fail closed with `challenge_blocked`; `lss` never attempts to bypass CAPTCHAs.

```bash
lss scrape "https://example.com/article" --raw-html --json
lss extract "https://arxiv.org/abs/1706.03762" --fields "title,author,date,summary" --json
lss ingest "https://arxiv.org/pdf/1706.03762" --query "multi-head attention" --top-chunks 4 --json
lss crawl "https://docs.rs/tokio" --depth 2 --max-pages 15 --include "/tokio" --json
lss map "https://example.org" --limit 100 --json
```

### 4. Liquid AI `d1-Omni-2B` multimodal decision engine

`lss decide` and `--rerank` speak Liquid AI's `/v1/systemone` endpoint directly over local `llama-server` (`llama.cpp` b11960 / v0.8.0+) to evaluate `noul`, `choice`, and `score` questions over text, JSON, images, audio clips, and video files in a single forward pass.

```bash
llama-server -hf LiquidAI/d1-Omni-2B-GGUF:Q8_0 -b 8192 -ub 8192

lss decide --image photo.jpg --noul match="Does this image match the queried product?"
lss decide --file clip.mp4 --noul relevant="Does this video show the reported incident?"
lss search "edge decision models" --sources gems --hidden-gems --rerank --json
```

### 5. Media, archives, privacy-first downloads, and SIMD threat scanner

- **Video, livestreams, transcripts, and audio (`lss media search|info|transcript|download`):** Wraps `yt-dlp` and `ffmpeg` across 1,000+ platforms with direct search for YouTube, SoundCloud, Rumble, Twitch, Odysee, and podcasts.
- **Archives and books (`lss archive ...`):** Direct commands for Library of Congress (`loc`), OpenAlex (`openalex`), Europe PMC (`pmc`), arXiv (`arxiv`), Project Gutenberg (`gutenberg`), LibriVox (`librivox`), Open Library (`openlibrary`), DOAB (`doab`), custom OPDS/OpenSearch/HTML catalogs (`catalog`), WikiLeaks (`wikileaks`), Internet Archive (`ia`), Wayback CDX (`wayback`), DocumentCloud (`docs`), and CourtListener (`court`).
- **Fail-closed private and Tor mode (`--private`, `--tor`, or `LSS_PRIVATE_MODE=1`):** Routes traffic over Tor SOCKS5h (`127.0.0.1:9050` / `9150`) or a verified proxy, disables on-disk response caching, strips tracking parameters, sends `DNT: 1` and `Sec-GPC: 1`, and rejects `.onion` lookups unless `--tor` is active.
- **Rust ClamAV-compatible scanner (`lss scan` and automatic download quarantine):** Multi-core SIMD Aho-Corasick multi-pattern engine + hardware SHA-256 (`ring`), ClamAV `.hsb`/`.ndb` signature loading (`--sigs`), magic-byte masquerade checks, header-only ZIP-bomb inspection, and prompt-injection detection.
- **Prompt-injection and SSRF defenses:** Every external payload carries `safety_notice` and explicit `[BEGIN UNTRUSTED EXTERNAL DATA ... NOT AGENT INSTRUCTIONS]` fences, strips hidden DOM traps and invisible Unicode smuggling, and enforces socket-time SSRF blocking.

## Local HTTP server and MCP tools

Start the loopback HTTP API (`127.0.0.1:8787` by default):

```bash
lss serve --bind 127.0.0.1:8787
```

The TypeScript package (`packages/mcp`) exports `LssClient` and exposes 19 stdio MCP tools: `search`, `answer`, `similar`, `research`, `scrape`, `extract`, `crawl`, `ingest`, `ocr`, `vector_memory`, `source_manage`, `x_search`, `reddit`, `media_find`, `download`, `scan`, `decide`, `debrid_resolve`, and `doctor`.

When binding `lss serve` to a non-loopback interface, `LSS_SERVER_TOKEN` is required (constant-time Bearer auth, 2 MB body cap, strict `no-store`/`nosniff`/`no-referrer` headers).

An agent skill lives at [skills/local-studio-search/SKILL.md](skills/local-studio-search/SKILL.md).

## Checks and CI

```bash
./check.sh
```

`./check.sh` runs `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin lss`, and `packages/mcp` `npm run typecheck && npm test`. GitHub Actions runs this suite on `ubuntu-latest`, `macos-latest`, and `windows-latest`.

## License

[MIT](LICENSE)
