# Local Studio Search (`lss`)

Local Studio Search is a single-binary Rust search, crawl, archive, media, and multimodal decision engine paired with a thin TypeScript MCP server and SDK. Agents call `lss` directly or over stdio MCP to search the open web, primary archives (WikiLeaks, Internet Archive, Wayback Machine, arXiv, DocumentCloud, CourtListener), Amazon product listings, X/Twitter, and 1,000+ video/audio platforms, then triage text, images, audio, and video locally with Liquid AI's `d1-Omni-2B` decision model.

The stripped release binary is 9.0 MB (`lto = "fat"`), starts in milliseconds with zero runtime dependencies (no Docker, Redis, or Python stack), and needs zero API keys out of the box.

## Why use `lss` over Exa, Firecrawl, or SearXNG?

| Capability | Exa | Firecrawl | SearXNG | Local Studio Search (`lss`) |
| --- | --- | --- | --- | --- |
| Local, zero-cost, single binary | Cloud API (paid) | Cloud/Docker stack | Python + Valkey/Redis | Single Rust binary (8.7 MB) |
| Search + operators + domain filters | Yes | Limited | Yes | 28 sources, `site:`/`-site:`/`filetype:`/`intitle:`, adaptive circuit breaker |
| Cited answer + highlights + find-similar | Paid API | No | No | `lss answer`, `--highlights`, `lss similar` (100% local Okapi BM25) |
| Clean Markdown + `llms.txt` map + `/extract` | Basic | Paid/Docker | No | Readability pruning, `/llms.txt`+`robots.txt` map, zero-LLM `lss extract` |
| Unstructured PDF/EPUB/OCR/DOCX/CSV/RSS | No | Partial | No | Built-in `lss ingest` (64 ms EPUB, 78 ms PDF, `tesseract` OCR) |
| Security & zero-leak privacy | Cloud logged | Cloud logged | Self-hosted | Socket-time SSRF + DNS-rebinding guard, `--private`/`--tor`, SIMD AV + prompt-injection scanner |

## Quick start (60 seconds for agents)

```bash
git clone https://github.com/Students-of-Local/local-studio-search
cd local-studio-search

# 1. Build the single Rust binary and TypeScript MCP server
cargo build --release --bin lss
(cd packages/mcp && npm install && npm run build)

# 2. Write 0600 starter config and print ready-to-paste MCP config
./target/release/lss setup --mcp
./target/release/lss doctor
```

Register the 18-tool stdio MCP server in Claude Code, Codex, Cursor, or Antigravity:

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

`lss search` fans out in parallel across configured engines with per-source deadline budgets (`--timeout-ms`, default 3000 ms), an adaptive per-engine circuit breaker, bounded owner-only (`0600`) disk+memory TTL caching (`--no-cache`, `LSS_NO_CACHE=1`, or `lss cache clear`), Reciprocal Rank Fusion plus lexical query-token coverage scoring, query operator support (`site:`, `-site:`, `filetype:`, `intitle:`, `--include-domains`, `--exclude-domains`), live BM25 passage `--highlights`, and `--hidden-gems`.

`lss answer` runs an Exa `/answer` equivalent 100% locally: parallel search + parallel top-source fetch + corpus-wide Okapi BM25 evidence extraction with `[1]..[N]` exact quotes and SIMD prompt-injection screening. `lss similar` discovers conceptually similar pages while excluding the seed domain by default.

`lss research` runs a multi-wave autonomous research loop: a wide sweep across web, community, and primary archives, followed by orthogonal Wave-2 pivot queries (PDFs, arXiv, WikiLeaks, DocumentCloud, Hacker News, GitHub), optional Liquid `d1-Omni-2B` reranking, and parallel Markdown crawling of the top sources.

```bash
# Grounded citation-backed brief (Exa /answer equivalent, $0 local)
lss answer "transformer attention scaling laws" --sources arxiv,hn,wikipedia --json

# Find similar pages to any seed URL (Exa /findSimilar equivalent, $0 local)
lss similar "https://arxiv.org/abs/1706.03762" --json

# Search with operators, domain filters, and live BM25 passage highlights
lss search "rust async site:github.com -site:medium.com" --sources gems --highlights --json

# Dynamically add ANY custom catalog, niche search engine, RSS feed, or JSON API (zero recompile)
lss source add mylib --url "https://catalog.example.org/search?q={query}" --preset books,gems
lss source test mylib --query "linear algebra" --json
lss search "linear algebra" --sources mylib --json

# Deep multi-wave research dossier (JSON)
lss research "LFM3 d1-Omni-2B architecture" --crawl-top 4 --json
```

Supported sources (35 total): `ddg` (with automatic zero-key `bing_rss` fallback), `bing`, `marginalia` (independent non-commercial hidden-gem index), `searxng`, `brave`, `exa` (`LSS_EXA_API_KEY`), `tavily` (`LSS_TAVILY_API_KEY`), `wikipedia`, `hn`, `reddit`, `github`, `loc` (Library of Congress), `wikileaks`, `archive` (Internet Archive), `archive_video` (Internet Archive movies/B-roll), `archive_audio` (Internet Archive audio/speeches), `wikimedia` / `wikimedia_video` / `wikimedia_audio` (Wikimedia Commons CC0/CC-BY/PD media with license + creator metadata), `openverse` / `openverse_audio` (zero-key Creative Commons images & audio), `wayback` (Wayback Machine CDX), `arxiv`, `openalex`, `pmc` (Europe PMC / PubMed), `gutenberg` (EPUB/public domain), `librivox` (public-domain audiobooks), `openlibrary`, `doab` (open textbooks), `catalog` (user-configured OPDS/OpenSearch/HTML catalog URLs via `LSS_CATALOG_URLS`), `documentcloud`, `courtlistener`, `amazon`, `x`, `media` (`yt-dlp`), `rumble`, `twitch`, `odysee`, and `podcasts`.

Presets for `--sources`: `web`, `archives`, `books`, `papers`, `video`, `assets` (`wikimedia,openverse,archive_video,archive_audio`), `broll` (`archive_video,wikimedia_video,media`), `images` (`wikimedia,openverse`), `sfx` (`openverse_audio,archive_audio,wikimedia_audio`), `gems`, `commerce`, and `all`.

### 2. Firecrawl-class scraping, structured extraction, SOTA VLM OCR, and Qdrant hybrid memory

`lss scrape`, `lss extract`, `lss crawl`, `lss map`, `lss ingest`, and `lss ocr` convert HTML (with Readability prose-density scoring, cookie/newsletter/sidebar pruning, and Markdown pipe tables), PDFs (Poppler/Rust text layer plus high-DPI `pdftoppm -scale-to 2048` + SOTA VLM OCR for scanned pages), standalone document images (PNG/JPG/WEBP), EPUBs, DOCX/PPTX/ODT office files, CSV/TSV tables, RSS/Atom/XML feeds, JSON/JSONL, and messy unstructured text into clean Markdown, headings, extracted entities, structured Amazon/JSON-LD fields, typed JSON schemas (`lss extract`), and BM25 query-ranked token-budgeted agent chunks. `lss map` probes `/llms.txt`, `/sitemap.xml`, `/robots.txt` Sitemaps, and root links concurrently.

- **SOTA VLM OCR (`lss ocr` & auto-OCR in `lss ingest`):** Point `LSS_OCR_URL` at any local OpenAI-compatible VLM server (vLLM, `llama-server`, SGLang, or Ollama) running **`lightonai/LightOnOCR-3-4B`** (Apache 2.0; empty-prompt transcription or `--mode grounding` for 0..1000 layout boxes, image descriptions, and chart-to-table Markdown) or **`zai-org/GLM-OCR`** / **`ggml-org/GLM-OCR-GGUF`** (0.9B, MIT, 94.62 OmniDocBench V1.5; `Text`/`Table`/`Formula` recognition and JSON schema extraction). Automatically falls back to local `tesseract` when no VLM server is running.
- **Optional Qdrant hybrid memory (`lss index` / `lss recall`):** Zero-dependency REST client over Qdrant (`LSS_QDRANT_URL=http://127.0.0.1:6333`, no heavy gRPC crates). Upserts malware-scanned, chunked documents with Qdrant's native IDF sparse BM25 vectors plus optional dense embeddings (`LSS_EMBED_URL`), queried via Qdrant's Universal Query API with native RRF fusion.

```bash
# Zero-LLM Firecrawl /extract equivalent with per-field provenance
lss extract "https://arxiv.org/abs/1706.03762" --fields "title,author,date,summary" --json

# SOTA document OCR (LightOnOCR-3-4B grounding / GLM-OCR table or formula / local tesseract)
LSS_OCR_URL=http://127.0.0.1:8000 LSS_OCR_MODEL=lightonai/LightOnOCR-3-4B \
  lss ocr ./scan.pdf --mode grounding --max-pages 8 --json

# Persistent Qdrant hybrid dense+BM25 document memory
LSS_QDRANT_URL=http://127.0.0.1:6333 lss index "https://arxiv.org/pdf/1706.03762" --json
LSS_QDRANT_URL=http://127.0.0.1:6333 lss recall "multi-head scaled dot-product attention" --json
```

- Tier 1: Direct Rust HTTP/2 (`rustls`) with browser-consistent navigation headers and optional rotating proxy. Remote PDFs, EPUBs, DOCX, CSVs, and RSS feeds automatically route through the unstructured ingestion engine (`rust_ingest_*`).
- Tier 2: Automatic 5-tier browser escalation for JS-only SPAs and e-commerce pages: Browserless v2 (`LSS_BROWSERLESS_URL`, blocking images/fonts/media for speed) -> Local Studio Use (`local-studio-browser`) -> auto-detected local headless Chromium/Chrome/Brave (`--headless=new --dump-dom` in an isolated ephemeral profile deleted on exit, respecting `--proxy`/`--tor`) -> generic renderer (`LSS_RENDERER_URL`, e.g. Lightpanda).
- Tier 3: Automatic Wayback Machine CDX snapshot recovery for unreachable, 403, or deleted pages (`--no-archive` disables it).
- Anti-bot challenge pages fail closed with `challenge_blocked`; `lss` does not attempt to bypass CAPTCHAs.
- Measured live: ingesting, scanning, chunking (1,146 chunks), and BM25-ranking the full 1.23 MB Project Gutenberg EPUB of *Moby Dick* finishes in **90 ms**; ingesting and BM25-ranking the arXiv PDF `1706.03762` finishes in **122 ms**.

```bash
lss scrape "https://www.amazon.com/dp/B088NRLMPV" --json
# Auto-ingests remote PDFs/EPUBs directly or query-ranks chunks for agents
lss ingest "https://arxiv.org/pdf/1706.03762" --query "multi-head attention" --top-chunks 4 --json
lss ingest "https://www.gutenberg.org/ebooks/2701.epub3.images" --query "Call me Ishmael" --top-chunks 3 --json
# Parallel batch scrape over shared HTTP/2 connection pool
lss scrape "https://example.com" "https://arxiv.org/abs/1706.03762" --json
lss crawl "https://docs.rs/tokio" --depth 2 --max-pages 15 --include "/tokio" --json
lss map "https://example.org" --limit 100 --json
```

### 3. Liquid AI `d1-Omni-2B` multimodal decision engine

`lss decide` and `--rerank` speak Liquid AI's `/v1/systemone` endpoint directly over local `llama-server` (`llama.cpp` b11960 / v0.8.0+) or a compatible remote endpoint. `d1-Omni-2B` evaluates `noul`, `choice`, and `score` questions over text, JSON, images, audio clips, and video files in a single forward pass without token generation.

Start the local model server:

```bash
llama-server -hf LiquidAI/d1-Omni-2B-GGUF:Q8_0 -b 8192 -ub 8192
```

Run multimodal triage or search reranking:

```bash
lss decide --image photo.jpg --noul match="Does this image match the queried product?"
lss decide --file clip.mp4 --noul relevant="Does this video show the reported incident?"
lss search "edge decision models" --sources gems --hidden-gems --rerank --json
```

### Find an edit in local media

```bash
lss media find "ocean spray" surf.jpg take.mov sound.wav --json
```

Pass the same terms as `queryOrUrl` and files as `paths` to MCP `media_find` (local mode), or call
`client.mediaFind(query, paths, limit)`. Paths always stay local. Supply 1 to 64 regular files,
up to 512 query bytes and a limit of 1 to 25 (default 8). All words must match in one filename
stem, photo caption (`surf.jpg.txt`) or cue. The first 1,024 characters of each are searched.
For audio and video, append `.vtt` or `.srt` to the filename or use `take.vtt` or `take.srt`
if the stem is unique among inputs. Use UTF-8 sidecars up to 512 KiB. Links are skipped.

Timed hits come first, then whole assets, in input order. Use `path` with inclusive `start_ms`
and exclusive `end_ms` in the editor. These are caption times from `source`. Check `evidence`
before cutting. Whole assets omit times. Search writes no files.

To locate a close copy of a still, run `lss media find --like still.png shot.mov other.jpg --json`.
MCP takes `like: true` with the reference path in `queryOrUrl`. This requires ffmpeg with
`fd` input and `-stats_mux_pre`. It compares 16 by 16 RGB grids and returns the closest match
per file when similarity (one minus normalized RMS error) reaches 0.94. Similar shots can tie.
Search checks the first image or up to 1,800 frames of the first video stream within a shared
12 seconds. Check `warnings` for incomplete coverage. Use zero-based `frame` on that stream
for the cut. `pts_us` is its presentation time in microseconds relative to the file start.
Run `python3 scripts/check-frames.py` after `./check.sh` for the decoded CLI and MCP fixture.

Use `lss media find --like excerpt.wav take.wav other.flac --json` to locate an excerpt of
0.25 to 5 seconds in audio files. Search compares the first 60 seconds of each first audio stream
at 48 kHz stereo under the same 12 second budget. It correlates the whole excerpt at each offset
and between adjacent samples. Scores of 0.95 or higher qualify. Positive gain changes can match.
Repeated sounds may have multiple valid offsets. Speed changes, edits and compression can hide a match.
Times are rounded to milliseconds from the first decoded sample. Run `python3 scripts/check-audio.py`
to check CLI and MCP against the original samples.

To continue past a limit, move the search window on the original file.

```sh
lss media find --like still.png shot.mov --start-frame 1800 --json
lss media find --like excerpt.wav take.wav --start-ms 55000 --json
```

With MCP `media_find`, set `like: true` and supply either `startFrame` for video or
`startMs` for audio. Both start at zero and accept integers through 2147483647.
For video advance by 1,800 frames. For audio advance by 55,000 ms so an excerpt
crossing a minute boundary fits entirely inside one window. Each result still uses
the original file timeline. The decoder counts through earlier material without
keeping it in memory. Very late windows can exceed the shared 12 second budget.
A decode warning can also mean the start is past the end. Check the file duration
before retrying. A partial search cannot rule out a match elsewhere.

For optional content decisions use `lss media find --d1 "breaking waves" a.jpg b.mov c.wav --json`
or MCP `d1: true`. Point `LSS_LIQUID_URL` at a trusted local HTTP server on a numeric loopback
address. Its `/v1/models` must list one d1-Omni-2B model with decisions output and the relevant
image or audio input. Search sends the query and decoded JPEG or WAV samples only to that origin.
Use the d1-Omni-2B name or its GGUF ID or filename (Q8_0, BF16 or F16). No keys, redirects
or proxies are used. If scoring fails or skips files, text matches keep their slots.

The first eight files share eight decisions and 15 seconds after the probe. Search takes up to
three frames at the start, scene changes or two-second gaps, or up to three audio windows of
at most two seconds each near the start. Video frame 1 stays local to the decoder, and
single-frame videos are skipped. Scores of 0.70 or higher rank before text hits.
Check `d1_probability` and `warnings`. Times locate samples and can miss the rest of an event.
`python3 scripts/check-omni.py` uses a loopback test double after `./check.sh`.

### 4. X/Twitter (Scweet-style), media (`yt-dlp`), books/archives, Tor/proxies, and BYOK Debrid

- **X / Twitter (`lss x search`, `lss x tweet`):** Rotates configured `auth_token` + `ct0` cookie accounts paired with sticky proxies over X GraphQL (`SearchTimeline`), and falls back with zero login to X syndication (`cdn.syndication.twimg.com`), Nitter RSS, and indexed search.
- **Video, livestreams, transcripts, and audio (`lss media search|info|transcript|download`):** Wraps `yt-dlp` and `ffmpeg` across 1,000+ platforms with direct search for YouTube, SoundCloud, Rumble, Twitch, Odysee, and podcasts; extracts chapters, subtitles, tags, clean deduplicated text transcripts (`lss media transcript`), and keyframes/audio slices for `d1-Omni-2B`, with `--tor` and `--proxy` support.
- **Libraries, research papers, open textbooks, EPUBs, and audiobooks (`lss archive ...`):** Direct commands for Library of Congress (`loc`), OpenAlex (`openalex`), Europe PMC (`pmc`), arXiv (`arxiv`), Project Gutenberg EPUBs (`gutenberg`), LibriVox audiobooks (`librivox`), Open Library (`openlibrary`), DOAB open textbooks (`doab`), custom OPDS/OpenSearch/HTML catalogs (`catalog --url ...` / `LSS_CATALOG_URLS`), WikiLeaks (`wikileaks`), Internet Archive (`ia`), Wayback CDX (`wayback`), DocumentCloud (`docs`), and CourtListener (`court`).
- **Privacy-first downloads (`lss download`):** Routes authorized downloads through configured BYOK cloud download APIs (`real-debrid`, `torbox`, `alldebrid`, `premiumize`), otherwise Tor SOCKS5h (`socks5h://127.0.0.1:9050` or `9150`, preventing DNS leaks), otherwise a verified proxy from the proxy pool (`lss proxy refresh`). Fails closed instead of exposing your direct IP unless `--direct` is passed explicitly. Users are responsible for complying with applicable law and site terms for any configured endpoints. Check Tor reachability anytime with `lss proxy tor --verify` or `lss doctor`.

## Private search, Tor, and ultrafast Rust malware + prompt-injection scanner

- **Fail-closed private & Tor mode (`--private`, `--tor`, or `LSS_PRIVATE_MODE=1`):** Applies across `search`, `research`, `scrape`, `crawl`, `archive`, `media`, and `download`. Routes traffic over Tor SOCKS5h (`127.0.0.1:9050` / `9150`, preventing DNS leaks and enabling `.onion` safely) or a verified proxy, disables on-disk response caching (zero search history written to disk), strips tracking query parameters (`utm_*`, `fbclid`, `gclid`, `si`, etc.), sends `DNT: 1` and `Sec-GPC: 1`, and fails closed instead of exposing your direct IP. `.onion` hosts are rejected whenever `--tor` is not active so local DNS never leaks hidden-service lookups.
- **Ultrafast Rust ClamAV-compatible scanner (`lss scan` & automatic download quarantine):** Multi-core chunked SIMD Aho-Corasick multi-pattern engine (128-byte chunk overlap, raw UTF-8 smuggling bytes with zero UTF-8 decode pass) running concurrently with hardware-accelerated SHA-256 (`ring`), ClamAV `.hsb`/`.ndb` signature loading (`--sigs`), magic-byte masquerade checks, header-only ZIP-bomb inspection, and O(1)-capped Shannon entropy. Measured at **1.91 GB/s** in-memory with full SHA-256 (**6.82 GB/s** with `--no-hash`) on a 52.8 MB file (48 ms / 29 ms end-to-end) and **2.94 GB/s** (**3.76 GB/s** with `--no-hash`) across a 16-file 256 MB directory (87 ms / 68 ms including disk I/O). Every file fetched by `lss download` is scanned automatically and deleted if a `Critical` threat is detected.
- **Prompt-injection and SSRF defenses:** Every external search, research, scrape, crawl, X, archive, and media payload carries a top-level `safety_notice` (`untrusted_source: true`), explicit `[BEGIN UNTRUSTED EXTERNAL DATA ... NOT AGENT INSTRUCTIONS]` fences in CLI text and MCP tool responses, hidden DOM removal (`display:none`, `visibility:hidden`, `opacity:0`, `font-size:0`, `hidden`), invisible Unicode smuggling removal, and DNS-checked fail-closed SSRF blocking.

```bash
# Private fail-closed search (Tor SOCKS5h or verified proxy, zero disk cache)
lss --private search "investigative topic" --sources archives --json
lss --tor scrape "http://example.onion/" --json

# Ultrafast malware, polyglot, zip-bomb, and prompt-injection scanner
lss scan ./downloads --fail-on-threat --json
lss scan ./downloads --sigs custom.hsb --json
lss scan --text "scraped page text" --json
```

## Local HTTP server and MCP tools

Start the loopback HTTP API (`127.0.0.1:8787` by default):

```bash
lss serve --bind 127.0.0.1:8787
```

The TypeScript package (`packages/mcp`) exports `LssClient` and exposes 18 stdio MCP tools: `search`, `answer`, `similar`, `research`, `scrape`, `extract`, `crawl`, `ingest`, `ocr`, `vector_memory`, `source_manage`, `x_search`, `media_find`, `download`, `scan`, `decide`, `debrid_resolve`, and `doctor`.

When binding `lss serve` to a non-loopback interface, `LSS_SERVER_TOKEN` is required (fail-closed, constant-time Bearer token auth, 2 MB body cap, strict no-store/nosniff/no-referrer headers).

An agent skill lives at [skills/local-studio-search/SKILL.md](skills/local-studio-search/SKILL.md).

## Checks and benchmarks

```bash
./check.sh
./scripts/eval.sh
```

`./check.sh` runs `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin lss`, and `packages/mcp` `npm run typecheck && npm test`.

## License

[MIT](LICENSE)
