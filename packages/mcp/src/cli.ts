#!/usr/bin/env node
import { runStdioMcpServer } from "./mcp.js";

const serverUrl = process.env.LSS_SERVER_URL;
const binaryPath = process.env.LSS_BIN;
const configPath = process.env.LSS_CONFIG;

runStdioMcpServer({ serverUrl, binaryPath, configPath }).catch((err) => {
  process.stderr.write(`local-studio-search-mcp fatal: ${err instanceof Error ? err.message : String(err)}\n`);
  process.exit(1);
});
