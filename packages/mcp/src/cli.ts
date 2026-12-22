#!/usr/bin/env node
import { resolve } from "node:path";
import { resolveLssBinary } from "./client.js";
import { runStdioMcpServer } from "./mcp.js";

const serverUrl = process.env.LSS_SERVER_URL;
const binaryPath = process.env.LSS_BIN;
const configPath = process.env.LSS_CONFIG;

const compact = process.argv.includes("--compact");
const flags = process.argv.slice(2);
const privateSearch = flags.includes("--private-search");
const port = process.env.LSS_PRIVATE_TOR_PORT;
if (flags.some(f => !["--print-config", "--compact", "--private-search"].includes(f)) ||
    (privateSearch && (compact || (port !== undefined && (!/^[0-9]{1,5}$/.test(port) || !Number(port) || Number(port) > 65535))))) {
  process.stderr.write("Choose the default, --compact or --private-search profile and check the private port.\n");
  process.exit(1);
}
if (flags.includes("--print-config")) {
  const args = [resolve(process.argv[1]!)];
  if (compact) args.push("--compact");
  if (privateSearch) args.push("--private-search");
  const env = { LSS_BIN: resolveLssBinary(binaryPath), ...(privateSearch && port ? { LSS_PRIVATE_TOR_PORT: port } : {}) };
  const entry = { command: process.execPath, args, env };
  console.log(JSON.stringify({ mcpServers: { "local-studio-search": entry } }, null, 2));
} else if (privateSearch) {
  import("./private.js").then(m => m.runPrivateSearch(resolveLssBinary(binaryPath))).catch(() => {
    process.stderr.write("Private search server failed.\n");
    process.exit(1);
  });
} else runStdioMcpServer({ serverUrl, binaryPath, configPath, compact }).catch((err) => {
  process.stderr.write(`local-studio-search-mcp fatal: ${err instanceof Error ? err.message : String(err)}\n`);
  process.exit(1);
});
