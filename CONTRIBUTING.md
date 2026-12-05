# Contributing

1. Keep pull requests focused on one concern and under roughly 400 changed lines.
2. Add or update deterministic tests for every behavioral change (use local mock HTTP servers in `crates/lss-core/tests/` or `packages/mcp/test/` rather than relying on flaky live endpoints).
3. Run `./check.sh` locally and confirm every Rust and TypeScript check passes with zero warnings before opening a pull request.
