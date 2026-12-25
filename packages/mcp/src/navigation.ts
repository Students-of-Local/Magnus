import { isIP } from "node:net";
import type { ScrapeResult } from "./types.js";

type Link = { url: string; label?: string };
const selector = /^(?:page|id|year|section|doc|bill|volume|part|chapter)=[A-Za-z0-9_-]{1,24}$/;
const sensitive = /(?:^|[^a-z0-9])(?:token|password|passwd|secret|api[_-]?key|auth|oauth|reset|session|signed|invite|access[_-]?token|signature)(?:$|[^a-z0-9])/i;
const opaque = /(?:^|[/.])[A-Za-z0-9_-]{32,}(?=$|[/.])/;
const unsafe = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\\<>"]/u;

// Discovery only. The engine still performs address checks when opening a URL.
function fields(raw: string) {
  if (!/^https?:\/\/[^/?#@]+(?:[/?#]|$)/i.test(raw) || /[\s@]/.test(raw) || unsafe.test(raw)
      || /%(?:2f|3f|23|25|40|26|3d|3b|3a)/i.test(raw)) return;
  try {
    const u = new URL(raw);
    const host = u.hostname.replace(/\.$/, "");
    if (isIP(host) || host.includes(":") || !host.includes(".") || host.includes("..")
        || /(?:^|\.)(?:localhost|local|internal|lan|home|home\.arpa|onion|invalid|test|private|corp)$/i.test(host)
        || !/^[a-z0-9.-]+$/i.test(host) || u.username || u.password) return;
    const decoded = decodeURIComponent(raw);
    const path = decodeURIComponent(u.pathname);
    const anchor = decodeURIComponent(u.hash);
    if (unsafe.test(decoded) || /\/\.{1,2}(?:\/|$|\?|#)/.test(decoded)
        || sensitive.test(path) || sensitive.test(anchor) || sensitive.test(u.search)
        || opaque.test(path) || opaque.test(anchor.slice(1))) return;
    if (u.hash && !/^#[\p{L}\p{N}_.:-]{1,80}$/u.test(decodeURIComponent(u.hash))) return;
    const keys = new Set<string>();
    if (u.search) for (const pair of u.search.slice(1).split("&")) {
      const key = pair.split("=")[0]!;
      if (!selector.test(pair) || keys.has(key)) return;
      keys.add(key);
    }
    const folded = normalize(path);
    return { base: folded.split("/").at(-1)!, text: host + " " + folded };
  } catch { return; }
}

function normalize(s: string) {
  return s.normalize("NFC").toLowerCase().replace(/ς/g, "σ").replace(/ß/g, "ss").replace(/\s+/gu, " ").trim();
}

function labelText(s: string) {
  const text = s.slice(0, 512).replace(/<[^>]*>|[\p{Cf}\p{Cc}]/gu, " ").replace(/\s+/gu, " ").trim();
  let end = 0, bytes = 0;
  for (const c of text) {
    bytes += Buffer.byteLength(c);
    if (bytes > 160) break;
    end += c.length;
  }
  return text.slice(0, end);
}

export function navigation(page: ScrapeResult, query: string) {
  const links = page.links ?? [], media = page.media ?? [];
  const byUrl = new Map<string, { base: string; text: string; labels: Set<string> }>();
  let skipped = 0, omitted = 0;
  function add(url: string, alt?: string) {
    if (typeof url !== "string") { skipped++; return; }
    if (url.length > 1536 || Buffer.byteLength(url) > 1536) { omitted++; return; }
    let row = byUrl.get(url);
    if (!row) {
      const f = fields(url);
      if (!f) { skipped++; return; }
      row = { ...f, labels: new Set<string>() };
      byUrl.set(url, row);
    }
    if (alt) row.labels.add(labelText(alt));
  }
  for (const url of links.slice(0, 250)) add(url);
  for (const item of media.slice(0, 100)) add(item.url, item.alt);
  // Markdown supplies labels only. It never expands the target list.
  const markdown = Array.from((page.markdown ?? "").slice(0, 64000)).slice(0, 32000).join("");
  const prose = markdown.replace(/^(?: {0,3})(\x60{3,}|~{3,})[^\n]*\n[\s\S]*?(?:^ {0,3}\1[ \t]*$|(?![\s\S]))/gm, "\n")
    .replace(/(\x60+)([^\n]*?)\1/g, (_span, _marks, code: string) => code.replace(/\[/g, " "));
  for (const m of prose.matchAll(/\[([^[\]\n]{1,512})\]\((?=https?:\/\/)/gi)) {
    const start = m.index! + m[0].length;
    let depth = 1;
    for (let pos = start; pos < Math.min(start + 1537, prose.length); pos++) {
      const c = prose[pos]!;
      if (/\s/.test(c)) {
        if (depth !== 1 || !/^[ \t]+(?:"[^"\n]*"|'[^'\n]*'|\([^()\n]*\))[ \t]*\)/.test(prose.slice(pos, pos + 520))) break;
      } else {
        if (c === "(") depth++;
        if (c !== ")" || --depth) continue;
      }
      const label = m[1]!.replace(/(\*{1,2}|\x60{1,2}|~~)(\S(?:.*?\S)?)\1/g, "$2")
        .replace(/(?<![\p{L}\p{N}])(_{1,2})(\S(?:.*?\S)?)\1(?![\p{L}\p{N}])/gu, "$2")
        .replace(/\\([^\w\s])/g, "$1");
      byUrl.get(prose.slice(start, pos))?.labels.add(labelText(label));
      break;
    }
  }

  const q = normalize(query);
  const terms = q === "*" ? [] : q.split(" ");
  const results: Link[][] = [[], [], []];
  for (const [url, { base, text, labels }] of byUrl) {
    const parts = Array.from(labels).filter(Boolean);
    const hay = text + " " + normalize(parts.join(" "));
    if (!terms.every(t => hay.includes(t))) continue;
    const rank = q === "*" ? 2 : base === q ? 0 : terms.every(t => base.includes(t)) ? 1 : 2;
    const label = parts.find(p => terms.some(t => normalize(p).includes(t))) ?? parts[0];
    results[rank]!.push({ url, label });
  }
  return { rows: results.flat(), skipped, omitted, atLimit: links.length >= 250 || media.length >= 100
    || markdown.length >= 32000, warnings: page.injection_warnings?.length ?? 0 };
}
