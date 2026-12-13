# AGENTS.md

Local Studio Search (`lss`) combines a compiled Rust search/crawl/media/decision engine (`crates/lss-core`, `crates/lss-cli`) with a thin TypeScript MCP server and SDK (`packages/mcp`).

## Architecture

- `crates/lss-core/src/security.rs` and `http.rs`: fail-closed socket-time SSRF and `.onion` DNS-leak protection (`SafePublicResolver` + per-hop redirect validator), credential redaction, invisible Unicode stripping, fence-escape neutralization, constant-time auth helper, and `UNTRUSTED_DATA_NOTICE` framing.
- `crates/lss-core/src/cache.rs`: bounded owner-only (`0700`/`0600`) memory + disk TTL cache (`LSS_NO_CACHE=1`, `lss cache clear`).
- `crates/lss-core/src/scanner.rs`: multi-core SIMD Aho-Corasick + hardware SHA-256 ClamAV-compatible malware, zip-bomb, masquerade, and prompt-injection scanner.
- `crates/lss-core/src/search/`: parallel fan-out search across 35 built-in sources (`web`, `knowledge`, `archives`, `assets` for Wikimedia Commons/Openverse/Archive video+audio with license metadata, `amazon` 3-tier product search, `searxng`, `operators.rs` for `site:`/`-site:`/`filetype:`/`intitle:` and adaptive circuit breaker) plus `custom_sources.rs` (agent-extensible `sources.json` registry for adding HTML/JSON/OPDS/RSS sources without recompiling).
- `crates/lss-core/src/answer.rs`: local Exa-class grounded citation-backed `answer_query` and `find_similar` engines.
- `crates/lss-core/src/extract.rs`: local zero-LLM Firecrawl-class 5-layer structured JSON field extractor (`lss extract`).
- `crates/lss-core/src/ingest.rs` and `ocr.rs`: unstructured document ingestion (PDF, EPUB, DOCX/PPTX/ODT, CSV/TSV, RSS/XML, JSON/JSONL, images) plus SOTA VLM OCR (`LightOnOCR-3-4B` transcription + 0..1000 grounding + chart tables, `GLM-OCR` text/table/formula/JSON schema) with local `tesseract` fallback.
- `crates/lss-core/src/vector.rs`: zero-dependency Qdrant REST hybrid memory (`lss index`, `lss recall`) using Qdrant native BM25 IDF sparse vectors plus optional OpenAI `/v1/embeddings` dense vectors fused via Qdrant Universal Query RRF.
- `crates/lss-core/src/crawl/`: Firecrawl-style HTML-to-Markdown extractor (Readability prose-density scoring, boilerplate/cookie pruning, Markdown tables, hidden DOM trap removal, Amazon/JSON-LD extraction), bounded BFS crawler, `/llms.txt` + `robots.txt` + `sitemap.xml` mapper, Wayback recovery, and Browserless/Local Studio Use escalation.
- `crates/lss-core/src/x.rs`: multi-tier X lookup (user-supplied cookie + sticky proxy GraphQL, zero-login syndication, Nitter RSS, web index fallback).
- `crates/lss-core/src/media.rs`: `yt-dlp` search/inspect/transcript/download and `ffmpeg` keyframe/audio slice helpers.
- `crates/lss-core/src/debrid.rs` and `download.rs`: fail-closed privacy-first downloader (BYOK cloud download APIs -> Tor SOCKS5h -> verified proxy) with automatic malware quarantine.
- `crates/lss-core/src/liquid.rs`: Liquid AI `d1-Omni-2B` / `d1-2B` `/v1/systemone` client for single-forward-pass text, image, audio, and video decisions and search reranking.
- `crates/lss-core/src/research.rs`: concurrent multi-wave autonomous deep research with hidden-gem pivot queries.
- `packages/mcp/`: TypeScript SDK (`LssClient`) and 18-tool stdio MCP server (`local-studio-search-mcp`).

## Verification

Run the full deterministic check suite before merging or pushing:

```bash
./check.sh
```

`./check.sh` runs `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build`, and `packages/mcp` `npm run typecheck && npm test`.

## Invariants

- Never commit API keys, cookies, proxy credentials, or personal paths.
- Never log secrets or return credentials in error messages.
- Never attempt to solve or bypass CAPTCHAs or anti-bot challenges; return `ChallengeBlocked` cleanly or recover a public Wayback snapshot when explicitly allowed.
- Keep `safety_notice` and `[BEGIN UNTRUSTED EXTERNAL DATA ... NOT AGENT INSTRUCTIONS]` boundaries on every external search, crawl, X, archive, and media output.
