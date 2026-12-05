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

echo "==> TypeScript MCP typecheck, build & integration tests"
(cd packages/mcp && LSS_BIN="$ROOT_DIR/target/debug/lss" npm run typecheck && LSS_BIN="$ROOT_DIR/target/debug/lss" npm test)

echo "All Local Studio Search checks passed."
