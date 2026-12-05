#!/usr/bin/env bash
set -euo pipefail

# End-to-end live + local benchmark and capability evaluation harness for Local Studio Search (`lss`).
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LSS="${LSS_BIN:-$ROOT_DIR/target/release/lss}"

if [ ! -x "$LSS" ]; then
  echo "Building release binary first..."
  (cd "$ROOT_DIR" && cargo build --release --bin lss)
fi

TMP_DIR="$(mktemp -d)"
CACHE_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR" "$CACHE_DIR"' EXIT
export LSS_CACHE_DIR="$CACHE_DIR"

echo "=== Local Studio Search Evaluation Harness ==="
echo "Binary: $LSS ($(du -h "$LSS" | cut -f1))"
echo ""

echo "[1/9] Doctor capability check"
"$LSS" doctor

echo ""
echo "[2/9] Cold 10-source search (streaming quorum + Marginalia hidden gems)"
"$LSS" search "rust async runtime" --sources marginalia,ddg,hn,github,arxiv,openalex,gutenberg,odysee,podcasts,wikipedia --hidden-gems --limit 6 --json \
  | jq '{elapsed_ms, cached, total_hits, returned_sources: (.diagnostics | length), top3: [.hits[0:3][] | {title, source}]}'

echo ""
echo "[3/9] Warm disk cache hit (same query)"
"$LSS" search "rust async runtime" --sources marginalia,ddg,hn,github,arxiv,openalex,gutenberg,odysee,podcasts,wikipedia --hidden-gems --limit 6 --json \
  | jq '{elapsed_ms, cached, total_hits}'

echo ""
echo "[4/9] Live Amazon + WikiLeaks + Gutenberg EPUB"
"$LSS" search "anker usb-c cable" --sources amazon --limit 2 --json | jq '{amazon_ms: .elapsed_ms, first: (.hits[0] | {title, price: .meta.price, asin: .meta.asin})}'
"$LSS" archive wikileaks "cablegate" --limit 2 --json | jq '{wikileaks_hits: .total_hits, first: .hits[0].title}'
"$LSS" archive gutenberg "moby dick" --limit 2 --json | jq '{gutenberg_hits: .total_hits, epub: .hits[0].meta.epub_url}'

echo ""
echo "[5/9] Local Exa-class grounded answer (lss answer) + Firecrawl-class extract (lss extract)"
"$LSS" answer "attention is all you need transformer architecture" --sources arxiv,wikipedia,hn --max-sources 3 --max-passages 3 --json \
  | jq '{elapsed_ms, pages_fetched, citations: (.citations | length), top_citation: (.citations[0] | {title, bm25_score, url})}'
"$LSS" extract "https://arxiv.org/abs/1706.03762" --fields "title,author,date,summary" --json \
  | jq '{elapsed_ms, data: {title: .data.title, date: .data.date}, provenance}'

echo ""
echo "[6/9] Unstructured ingestion (arXiv PDF + Gutenberg EPUB + BM25 top chunk)"
"$LSS" ingest "https://arxiv.org/pdf/1706.03762" --query "multi-head attention" --top-chunks 2 --json \
  | jq '{format, elapsed_ms, total_chunks, top_score: .chunks[0].score, pdf_engine: .metadata.pdf_engine}'
"$LSS" ingest "https://www.gutenberg.org/ebooks/2701.epub3.images" --query "Call me Ishmael" --top-chunks 2 --json \
  | jq '{format, title, elapsed_ms, total_chunks, top_score: .chunks[0].score}'

echo ""
echo "[7/9] Multi-core Rust AV + Prompt-Injection Scanner Throughput (52.8 MB)"
python3 -c "open('$TMP_DIR/corpus.txt', 'wb').write(b'Local Studio Search multi-core SIMD Aho-Corasick benchmark line for throughput testing.\n' * 600000)"
"$LSS" scan "$TMP_DIR/corpus.txt" --json | jq '{bytes: .total_bytes, elapsed_ms, end_to_end_mb_s: .throughput_mb_s, inner_mb_s: .reports[0].throughput_mb_s}'
"$LSS" scan "$TMP_DIR/corpus.txt" --no-hash --json | jq '{no_hash_elapsed_ms: .elapsed_ms, end_to_end_mb_s: .throughput_mb_s, inner_mb_s: .reports[0].throughput_mb_s}'

echo ""
echo "[8/9] Privacy fail-closed, .onion DNS-leak guard & zero-trace cache clear"
"$LSS" --private search "confidential" --json || true
"$LSS" scrape "http://duckduckgogg42xjoc72x3sjasowoarfbgcmvfimaftt6twagswzczad.onion/" --no-archive --json || true
"$LSS" cache clear --json

echo ""
echo "[9/9] One-command agent MCP setup check"
"$LSS" setup --mcp | head -n 12

echo ""
echo "Evaluation complete."
