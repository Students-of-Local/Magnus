# Contributing

## Start from a clean checkout

Use stable Rust with rustfmt and Clippy, Node.js 20 or later with npm, and Python 3.11 or later for the offline tools. Run the commands from the repository root in a Bash shell. On Windows use Git Bash.

```sh
(cd packages/mcp && npm ci)
cargo build --locked --bin lss
./target/debug/lss files ./docs events --limit 3 --json
```

The last command searches local filenames. Expect `local-events.md`. Use `lss.exe` on Windows. No provider credentials, private library or model download are needed for this example.

## Choose a focused check

| Change | Command |
| --- | --- |
| Source handling or ranking | `cargo test -p lss-core search::` |
| Local HTTP fixtures | `cargo test -p lss-core --test integration` |
| SDK or tools | `(cd packages/mcp && npm run typecheck && npm test)` |
| Record lookup or forecast comparison | `python3 -I scripts/test_records.py` and `python3 -I scripts/test_forecasts.py` |

Rebuild after a Rust edit. If you have multiple builds, point `LSS_BIN` at the intended executable using an absolute path. Optional media tests can skip without local fixtures. Report skips separately from passes.

## Before opening a pull request

1. Keep pull requests focused on one concern and under roughly 400 changed lines.
2. Add or update deterministic tests for every behavioral change (use local mock HTTP servers in `crates/lss-core/tests/` or `packages/mcp/test/` rather than relying on flaky live endpoints).
3. Run `./check.sh` locally and confirm every Rust and TypeScript check passes with zero warnings before opening a pull request.

Describe the user-visible change, the test that would catch a regression, the command you ran and any untested platforms. Keep private paths, queries, credentials and personal data out of reports. Follow [private disclosure instructions](SECURITY.md) for security issues.

## When cutting a release

Match workspace, CLI, SDK, lockfile and regular MCP versions. Check `npm pack --dry-run` from `packages/mcp` after building. Confirm the package contains its README and compiled entry points. Test the extracted CLI and generated configuration from a different directory with an empty home. Verify checksums before extraction and compare the public downloads with the artifacts from the merged commit.
