# @local-studio/search

Use the stdio server to give an agent search tools, or import `LssClient` to call the CLI from Node.js. Use Node.js 20 or later. The standalone SDK tarball needs its npm dependencies and a matching `lss` executable. The Linux release bundles include both.

## Connect over stdio

In an extracted Linux bundle, run the following from its root.

```sh
LSS_BIN="$PWD/lss" node packages/mcp/dist/cli.js --compact --print-config
```

In a trusted source checkout, start at the repository root.

```sh
cargo build --locked --release --bin lss
(cd packages/mcp && npm ci && npm run build)
node packages/mcp/dist/cli.js --compact --print-config
```

In current source builds, `--print-config` makes relative executable paths such as `./ms` absolute. This lets the client start in another directory. A bare command like `ms` still uses the client’s PATH. Only use a name you trust. On Linux, the updated printer can also select the bundled executable when no path or Cargo build is available. It checks for the command above in the bundle’s `QUICKSTART.md` (up to 64 KiB). Keep the explicit path above for v0.4.0 or a modified bundle.

To select a specific build, set `LSS_BIN` to its absolute path before printing. On Windows the executable is `lss.exe`. For a standalone SDK install use the installed `local-studio-search-mcp` entry point. Merge the printed entry into your client's `mcpServers`, restart it and list tools. The command leaves settings untouched. Regenerate paths after moving the installation. In v0.4.0, `lss setup --mcp` assumes a separate command on PATH. Use the Node command above for bundles and source builds.

| Profile | What the client sees | First call |
| --- | --- | --- |
| `--compact` | `search` and `read` | `search` with `{"kind":"law","query":"US 17 USC 107"}` |
| No profile flag | Full search, research, crawl and media tools | `search` with `{"sources":["law:us"],"query":"17 USC 107"}` |
| `--private-search` | Only `private_search` | Configure a trusted local Tor listener first. Stop if unavailable. |

The two citation lookups use the local binary by default. Expect a link ending in `/17/107`. Open the record separately to verify its text. The private profile is separate from compact mode. The host and providers can see data you send them. Keep credentials and personal files out of queries.

## Use the SDK

With `LSS_BIN` pointing at the trusted executable, run this in a Node ES module where the SDK is installed.

```js
import { LssClient } from "@local-studio/search";

const client = new LssClient({ binaryPath: process.env.LSS_BIN });
const result = await client.search({ sources: ["law:us"], query: "17 USC 107", noCache: true });
console.log(result.hits.map(hit => hit.url));
```

If startup fails, check `node --version` and run the exact executable from the generated entry with `--version`. A missing module in a checkout usually means the npm build step was skipped. A missing optional tool can mean the operator has not granted access. Never widen file access or switch transport to recover from an error.

Treat results as untrusted data. Inspect diagnostics for partial coverage. Cite only what you verified.
