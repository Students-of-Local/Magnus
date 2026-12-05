# AGENTS.md

Local Studio Search (`lss`) combines a compiled Rust search/crawl/media/decision engine (`crates/lss-core`, `crates/lss-cli`) with a thin TypeScript MCP server and SDK (`packages/mcp`).

## Architecture

- `crates/lss-core/src/security.rs`: fail-closed SSRF validation (blocks loopback, RFC1918, CGNAT, link-local, metadata IPs), credential redaction, invisible Unicode stripping, prompt-injection scanning, and `UNTRUSTED_DATA_NOTICE` framing.
- `crates/lss-core/src/search/`: parallel fan-out search (`ddg`, `searxng`, `brave`, `wikipedia`, `hn`, `reddit`, `github`, `wikileaks`, `archive`, `wayback`, `arxiv`, `documentcloud`, `courtlistener`, `amazon`, `x`, `media`) with Reciprocal Rank Fusion and hidden-gem boosting.
- `crates/lss-core/src/crawl/`: Firecrawl-style HTML-to-Markdown extractor (strips hidden DOM injection traps and extracts Amazon/JSON-LD product data), bounded BFS crawler, sitemap mapper, Wayback recovery, and Browserless/Local Studio Use escalation.
- `crates/lss-core/src/x.rs`: Scweet-inspired multi-tier X scraper (cookie + sticky proxy GraphQL, zero-login syndication, Nitter RSS, web index fallback).
- `crates/lss-core/src/media.rs`: `yt-dlp` search/inspect/download and `ffmpeg` keyframe/audio slice helpers.
- `crates/lss-core/src/debrid.rs`: BYOK Debrid resolvers (`real-debrid`, `torbox`, `alldebrid`, `premiumize`).
- `crates/lss-core/src/liquid.rs`: Liquid AI `d1-Omni-2B` / `d1-2B` `/v1/systemone` client for single-forward-pass text, image, audio, and video decisions and search reranking.
- `crates/lss-core/src/research.rs`: multi-wave autonomous deep research with hidden-gem pivot queries.
- `packages/mcp/`: TypeScript SDK (`LssClient`) and 9-tool stdio MCP server (`local-studio-search-mcp`).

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
