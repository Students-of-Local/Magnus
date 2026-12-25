import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import {
  chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync,
  renameSync, rmSync, symlinkSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const doc = name => readFileSync(path.join(root, name), "utf8");
const readme = doc("README.md");
const skill = doc("skills/local-studio-search/SKILL.md");
const sdk = doc("packages/mcp/README.md");
const cli = process.env.LSS_BIN;
const expected = { kind: "law", query: "US 17 USC 107" };

// Only this known local lookup can run. Never evaluate Markdown or follow a URL.
function example(text) {
  const matches = [...text.matchAll(/`(\{[^`\n]*"US 17 USC 107"[^`\n]*\})`/g)];
  assert.equal(matches.length, 1, "Expected one compact offline example");
  const args = JSON.parse(matches[0][1]);
  assert.deepEqual(args, expected);
  return args;
}

function preflight(guides) {
  for (const text of guides) {
    assert.doesNotMatch(text, /\bmcp\s+add\b[^\n]*\blocal-studio-search-mcp\b/i, "Stale global registration");
  }
  return guides.map(example)[0];
}
const guides = [readme, skill, sdk];
const request = preflight(guides);
test("all three guides reject stale registration and extra fields before launch", () => {
  for (const guide of guides) {
    const replace = updated => guides.map(text => text === guide ? updated : text);
    assert.throws(() => preflight(replace(guide + "\nhost mcp add search -- local-studio-search-mcp")), /Stale global/);
    assert.throws(() => preflight(replace(guide.replace('"US 17 USC 107"', '"US 17 USC 107","extra":true'))));
  }
});

test("the skill has front matter and the task index points to existing sections", () => {
  assert.match(skill, /^---\r?\nname: local-studio-search\r?\ndescription: [\s\S]+?\r?\n---\r?\n/);
  const index = readme.split("## Choose a starting point")[0];
  assert.ok(index.includes("## Jump to a task"));
  for (const [, file, anchor] of index.matchAll(/\]\(([^)#]*)(?:#([^)]+))?\)/g)) {
    if (/^https?:/.test(file)) continue;
    const text = file ? doc(file) : readme;
    if (!anchor) continue;
    const ids = [...text.matchAll(/^#{2,3} (.+)$/gm)].map(([, heading]) =>
      heading.toLowerCase().replace(/[^a-z0-9 -]/g, "").replaceAll(" ", "-"));
    assert.ok(ids.includes(anchor), "Missing section " + anchor);
  }
});

test("the documented compact request reaches the built CLI from another directory", async t => {
  assert.ok(cli && path.isAbsolute(cli), "Run ./check.sh or set LSS_BIN to the built CLI");
  const cwd = mkdtempSync(path.join(tmpdir(), "agent docs "));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const env = { ...process.env, HOME: cwd, USERPROFILE: cwd, XDG_CONFIG_HOME: cwd, XDG_CACHE_HOME: cwd };
  for (const key of Object.keys(env)) if (key.startsWith("LSS_")) delete env[key];
  env.LSS_BIN = cli;
  assert.ok(readme.includes("./lss files ./docs events --limit 3 --json"));
  assert.ok(readme.includes('./lss search --sources law:us --no-cache --json "17 USC 107"'));
  const files = JSON.parse(execFileSync(cli, ["files", "./docs", "events", "--limit", "3", "--json"],
    { cwd: root, env, encoding: "utf8", timeout: 10000 }));
  assert.ok(files.paths.includes("local-events.md"));
  const direct = JSON.parse(execFileSync(cli, ["search", "--sources", "law:us", "--no-cache", "--json", "17 USC 107"],
    { cwd, env, encoding: "utf8", timeout: 10000 }));
  assert.equal(direct.hits[0].source, "law:us");
  assert.equal(direct.hits[0].url, "https://www.govinfo.gov/link/uscode/17/107");
  const script = path.join(root, "packages/mcp/dist/cli.js");
  const config = JSON.parse(execFileSync(process.execPath, [script, "--compact", "--print-config"],
    { cwd, env, encoding: "utf8", timeout: 10000 }));
  const entry = config.mcpServers["local-studio-search"];
  assert.deepEqual(entry.env, { LSS_BIN: cli });
  await checkCitation(entry, cwd);
});

async function checkCitation(entry, folder) {
  const cwd = path.join(folder, "client");
  mkdirSync(cwd);
  const client = new Client({ name: "first-search", version: "1" });
  try {
    await client.connect(new StdioClientTransport({ ...entry, cwd, env: { ...entry.env, HOME: cwd,
      USERPROFILE: cwd, XDG_CONFIG_HOME: cwd, XDG_CACHE_HOME: cwd } }));
    const reply = await client.callTool({ name: "search", arguments: request });
    assert.ok(!reply.isError);
    const text = reply.content[0].text;
    assert.match(text, /^\[BEGIN UNTRUSTED EXTERNAL DATA/);
    const { hits } = JSON.parse(text.slice(text.indexOf("\n") + 1, text.lastIndexOf("\n")));
    assert.equal(hits[0].source, "law:us");
    assert.equal(hits[0].url, "https://www.govinfo.gov/link/uscode/17/107");
    assert.equal(hits[0].verified_in_force, false);
  } finally {
    await client.close();
  }
}

function printEntry(script, cwd, overrides, flags = []) {
  const env = { ...process.env };
  for (const key of Object.keys(env)) if (key.startsWith("LSS_")) delete env[key];
  const raw = execFileSync(process.execPath, [script, ...flags, "--print-config"], {
    cwd, env: { ...env, ...overrides }, encoding: "utf8", timeout: 10000
  });
  return JSON.parse(raw).mcpServers["local-studio-search"];
}

test("printed paths keep the selected executable when the agent changes directories", async t => {
  const folder = realpathSync(mkdtempSync(path.join(tmpdir(), "agent tools ")));
  t.after(() => rmSync(folder, { recursive: true, force: true }));
  const script = path.join(root, "packages/mcp/dist/cli.js");
  const file = process.platform === "win32" ? "ms.exe" : "ms";
  copyFileSync(cli, path.join(folder, file));
  const input = { LSS_BIN: "." + path.sep + file, LSS_CONFIG: "do-not-copy" };
  const binary = path.join(folder, file);
  const entry = printEntry(script, folder, input, ["--compact"]);
  assert.deepEqual(entry.env, { LSS_BIN: binary });
  assert.deepEqual(printEntry(script, folder, {
    ...input, LSS_PRIVATE_TOR_PORT: "9150"
  }, ["--private-search"]).env, { LSS_BIN: binary, LSS_PRIVATE_TOR_PORT: "9150" });
  assert.deepEqual(printEntry(script, folder, { LSS_BIN: "ms" }).env, { LSS_BIN: "ms" });
  if (process.platform === "win32") {
    for (const absolute of [binary.replaceAll("\\", "/"), "//server.invalid/share/ms.exe"]) {
      assert.deepEqual(printEntry(script, folder, { LSS_BIN: absolute }).env, { LSS_BIN: absolute });
    }
  } else {
    for (const suffix of ["/", "/."]) {
      const invalid = printEntry(script, folder, { LSS_BIN: "./ms" + suffix }).env.LSS_BIN;
      assert.equal(invalid, binary + suffix);
    }
  }
  await checkCitation(entry, folder);
});

test("Linux bundle detection stays within the distribution", {
  skip: process.platform !== "linux"
}, t => {
  const folder = realpathSync(mkdtempSync(path.join(tmpdir(), "agent bundle ")));
  t.after(() => rmSync(folder, { recursive: true, force: true }));
  const pkg = path.join(folder, "packages/mcp");
  const script = path.join(pkg, "dist/cli.js");
  const guide = path.join(folder, "QUICKSTART.md");
  const marker = 'LSS_BIN="$PWD/lss" node packages/mcp/dist/cli.js --compact --print-config';
  const binary = path.join(folder, "lss");
  const printed = (env = {}) => printEntry(script, root, env).env.LSS_BIN;
  cpSync(path.join(root, "packages/mcp/dist"), path.join(pkg, "dist"), { recursive: true });
  copyFileSync(path.join(root, "packages/mcp/package.json"), path.join(pkg, "package.json"));
  symlinkSync(path.join(root, "packages/mcp/node_modules"), path.join(pkg, "node_modules"), "dir");
  writeFileSync(binary, '#!/bin/sh\n: > "$0.ran"\nexit 1\n', { mode: 0o700 });
  writeFileSync(guide, "Unrelated guide");
  assert.equal(printed(), "lss");
  const other = path.join(folder, "other.md");
  writeFileSync(other, "preface\n".repeat(1200) + marker + "\n");
  rmSync(guide);
  symlinkSync(other, guide);
  assert.equal(printed(), "lss");
  rmSync(guide);
  renameSync(other, guide);
  assert.equal(printed(), binary);
  const unrelated = path.join(folder, "packages/other");
  renameSync(pkg, unrelated);
  assert.equal(printEntry(path.join(unrelated, "dist/cli.js"), folder, {}).env.LSS_BIN, "lss");
  renameSync(unrelated, pkg);
  assert.equal(printed({ LSS_BIN: "lss" }), "lss");
  assert.equal(printed({ LSS_BIN: cli }), cli);
  assert.equal(existsSync(binary + ".ran"), false);
  chmodSync(binary, 0o600);
  assert.equal(printed(), "lss");
  rmSync(binary);
  symlinkSync(cli, binary);
  assert.equal(printed(), "lss");
});
