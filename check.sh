#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

echo "==> Rust format check"
cargo fmt --all -- --check

echo "==> Rust clippy (-D warnings)"
cargo clippy --workspace --all-targets -- -D warnings

echo "==> Rust unit & integration tests"
cargo test --workspace

echo "==> Build lss binary"
cargo build --bin lss

LSS_BIN_PATH="$ROOT_DIR/target/debug/lss"
if [ -f "$ROOT_DIR/target/debug/lss.exe" ]; then
  LSS_BIN_PATH="$ROOT_DIR/target/debug/lss.exe"
fi

echo "==> TypeScript MCP typecheck, build & integration tests"
(cd packages/mcp && LSS_BIN="$LSS_BIN_PATH" npm run typecheck && LSS_BIN="$LSS_BIN_PATH" npm test)

if command -v python3 >/dev/null && python3 -c 'import os, sqlite3, sys
assert os.name == "posix" and sys.version_info >= (3, 11)
sqlite3.connect(":memory:").execute("CREATE VIRTUAL TABLE test USING fts5(body)")' 2>/dev/null; then
  echo "==> Offline personal search"
  python3 -B scripts/check-local.py
fi

echo "All Local Studio Search checks passed."
