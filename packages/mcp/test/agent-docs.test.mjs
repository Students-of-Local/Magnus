import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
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
});
