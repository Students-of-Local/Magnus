#!/usr/bin/env node
import { accessSync, closeSync, constants, fstatSync, lstatSync, openSync, readSync } from "node:fs";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { resolveLssBinary } from "./client.js";
import { runStdioMcpServer } from "./mcp.js";

const serverUrl = process.env.LSS_SERVER_URL;
const binaryPath = process.env.LSS_BIN;
const configPath = process.env.LSS_CONFIG;

// Only recognize the release layout relative to this script. A host can print
// the configuration from an unrelated, untrusted working directory.
function bundledBinary(): string | undefined {
  const script = fileURLToPath(import.meta.url);
  if (process.platform !== "linux" || !script.endsWith("/packages/mcp/dist/cli.js")) return;
  const root = resolve(dirname(script), "../../..");
  const binary = join(root, "lss");
  const guide = join(root, "QUICKSTART.md");
  const marker = 'LSS_BIN="$PWD/lss" node packages/mcp/dist/cli.js --compact --print-config';
  try {
    if (!lstatSync(binary).isFile()) return;
    accessSync(binary, constants.X_OK);
    const fd = openSync(guide, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    try {
      const info = fstatSync(fd);
      if (!info.isFile() || info.size > 64 * 1024) return;
      const buf = Buffer.alloc(info.size);
      if (readSync(fd, buf) !== buf.length) return;
      if (buf.toString("utf8").split(/\r?\n/).includes(marker)) return binary;
    } finally {
      closeSync(fd);
    }
  } catch {
    // Standalone SDK installs and source checkouts need no release guide.
  }
}

function configBinary(): string {
  if (binaryPath) {
    // Preserve bare command names for hosts with their own PATH.
    if (process.platform === "win32") {
      // Keep drive-qualified and UNC paths verbatim, including Git Bash slashes.
      // A single leading separator still needs the current drive.
      if (/^(?:[a-z]:[\\/]|[\\/]{2})/i.test(binaryPath)) return binaryPath;
      return /[\\/]|^[a-z]:/i.test(binaryPath) ? resolve(binaryPath) : binaryPath;
    }
    if (!binaryPath.includes("/") || isAbsolute(binaryPath)) return binaryPath;
    // Lexical normalization can erase a required directory or cross a symlink.
    const cwd = process.cwd();
    return (cwd === "/" ? cwd : cwd + "/") + binaryPath.replace(/^\.\//, "");
  }
  const selected = resolveLssBinary();
  return selected === "lss" ? bundledBinary() ?? selected : selected;
}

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
  const env = { LSS_BIN: configBinary(), ...(privateSearch && port ? { LSS_PRIVATE_TOR_PORT: port } : {}) };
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
