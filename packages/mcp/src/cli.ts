#!/usr/bin/env node
import { resolve } from "node:path";
import { resolveLssBinary } from "./client.js";
import { runStdioMcpServer } from "./mcp.js";

const serverUrl = process.env.LSS_SERVER_URL;
const binaryPath = process.env.LSS_BIN;
const configPath = process.env.LSS_CONFIG;

const compact = process.argv.includes("--compact");
if (process.argv.includes("--print-config")) {
  const args = [resolve(process.argv[1]!)];
  if (compact) args.push("--compact");
  const entry = { command: process.execPath, args, env: { LSS_BIN: resolveLssBinary(binaryPath) } };
  console.log(JSON.stringify({ mcpServers: { "local-studio-search": entry } }, null, 2));
} else runStdioMcpServer({ serverUrl, binaryPath, configPath, compact }).catch((err) => {
  process.stderr.write(`local-studio-search-mcp fatal: ${err instanceof Error ? err.message : String(err)}\n`);
  process.exit(1);
});
