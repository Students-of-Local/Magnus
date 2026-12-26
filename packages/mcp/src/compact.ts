import { randomUUID } from "node:crypto";
import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { navigation } from "./navigation.js";
import { z } from "zod";
import type { LssClient } from "./client.js";
import { UNTRUSTED_DATA_NOTICE, wrapUntrustedPayload } from "./types.js";

function result(data: object, isError = false) {
  // Escape delimiters inside JSON strings without changing decoded evidence.
  const body = JSON.stringify({ safety_notice: UNTRUSTED_DATA_NOTICE, ...data })
    .replace(/\[(?=(BEGIN|END) UNTRUSTED EXTERNAL DATA)/gi, "\\u005b");
  return { isError, content: [{ type: "text" as const, text: wrapUntrustedPayload("public", body) }] };
}

function fits(value: ReturnType<typeof result>) {
  return Buffer.byteLength(JSON.stringify(value)) <= 8192;
}

function failure(error: string) {
  return result({ error }, true);
}

const short = (s: string, length: number) => Array.from(s.slice(0, length * 2)).slice(0, length).join("");

const sourceCheck = z.object({
  role: z.enum(["research_index", "preprint_server", "community_platform", "agency_host", "unknown"]),
  action: z.enum(["stop", "verify_independently", "check_claim"]),
  signals: z.array(z.enum(["invalid_url", "unsupported_scheme", "user_info", "international_name",
    "ambiguous_url", "host_mismatch", "disguised_host", "plain_http", "unusual_port", "ip_address",
    "gift_card_request", "advance_fee", "secret_request", "agent_manipulation", "text_truncated", "url_only"])).max(16),
}).strict();

const readUrl = z.string().max(2048).url().regex(/^https?:\/\//i);

// Restrict agent discovery to review pages from the requested publisher.
const catalogs = {
  standards: /^https:\/\/(?:www\.mmpds\.org\/mmpds-\d{4}-released\/|www\.rfc-editor\.org\/info\/rfc[1-9]\d{0,4}\/|standards\.nasa\.gov\/standard\/NASA\/NASA-[A-Z0-9_-]+)$/,
  skills: /^https:\/\/github\.com\/openai\/skills\/blob\/[a-f0-9]{40}\/skills\/\.curated\/[A-Za-z0-9][\w.-]{0,99}\/SKILL\.md$/,
  tools: /^https:\/\/github\.com\/modelcontextprotocol\/servers\/blob\/[a-f0-9]{40}\/src\/[A-Za-z0-9][\w.-]{0,99}\/README\.md$/,
  workflows: /^https:\/\/github\.com\/actions\/starter-workflows\/blob\/[a-f0-9]{40}\/(?:automation|ci|code-scanning|deployments|pages)\/[A-Za-z0-9][\w.-]{0,99}\.yml$/,
};

function priceRequest(query: string) {
  const [, key, month] = /^(.+?)(?: (\d{4}-(?:0[1-9]|1[0-2])))?$/.exec(query.toLowerCase()) ?? [];
  const base = "US city average, not seasonally adjusted";
  const entry = [
    ["eggs", "APU0000708111", "USD/dozen"],
    ["milk", "APU0000709112", "USD/gallon"],
    ["bread", "APU0000702111", "USD/lb"],
    ["gasoline|gas", "APU000074714", "USD/gallon"],
    ["cpi|cpi-u|consumer price index", "CUUR0000SA0", "index (1982-84=100)"],
    ["unemployment|unemployment rate", "LNS14000000", "percent", "US, seasonally adjusted"],
  ].find(([keys]) => key && keys?.split("|").includes(key));
  return entry && { id: entry[1], unit: entry[2], basis: entry[3] ?? base, month };
}

function standardMatches(query: string, url: string) {
  const q = query.trim();
  const rfc = /^rfc\s*([1-9]\d{0,4})$/i.exec(q);
  if (rfc) return url === "https://www.rfc-editor.org/info/rfc" + rfc[1] + "/";
  if (/^nasa(?:[ -]|$)/i.test(q)) return url.startsWith("https://standards.nasa.gov/");
  return /mmpds|^mil-hdbk-5j?$/i.test(q) && url.startsWith("https://www.mmpds.org/");
}

const opportunities = {
  us_help: /^https:\/\/www\.usa\.gov\/(?:es\/)?(?=[a-z0-9-]{1,200}$)[a-z0-9]+(?:-[a-z0-9]+)*$/,
  grants: /^https:\/\/simpler\.grants\.gov\/opportunity\/[\da-fA-F]{8}(?:-[\da-fA-F]{4}){3}-[\da-fA-F]{12}$/,
  scholarships: /^https:\/\/scholarshipamerica\.org\/scholarship\/[a-zA-Z0-9][a-zA-Z0-9-]{0,199}\/$/,
  jobs: /^https:\/\/cityjobs\.nyc\.gov\/job\/\d{1,10}$/,
  courses: /^https:\/\/ocw\.mit\.edu\/courses\/[a-zA-Z0-9][a-zA-Z0-9-]{0,199}\/$/,
};
function jobBoard(query: string, url: string) {
  const match = /^https:\/\/jobs\.ashbyhq\.com\/([a-zA-Z0-9][a-zA-Z0-9-]{0,159})\/[\da-fA-F]{8}(?:-[\da-fA-F]{4}){3}-[\da-fA-F]{12}$/.exec(url);
  return match && match[1] === query.split("|")[0]?.trim();
}

const sources = {
  law: [], licenses: ["builtin:licenses"],
  us_help: ["builtin:us_help"],
  grants: ["builtin:grants"], scholarships: ["builtin:scholarships"], jobs: ["builtin:jobs"], courses: ["builtin:courses"],
  standards: ["builtin:standards"], skills: ["builtin:skills"], tools: ["builtin:tools"], workflows: ["builtin:workflows"],
  music: ["builtin:music"], radio: ["builtin:radio"],
  hf_models: ["builtin:hf:models"], hf_datasets: ["builtin:hf:datasets"], hf_spaces: ["builtin:hf:spaces"],
  docs: ["builtin:docs"], nist: ["builtin:nist"],
  suppliers: ["builtin:suppliers"],
  goodreads: ["builtin:goodreads"],
  prs: ["builtin:prs"], tests: ["builtin:tests"],
  github: ["github"],
  social: ["bluesky", "hn"], reddit: ["reddit"],
  papers: ["arxiv", "openalex", "pmc"],
  public_domain: ["builtin:public_domain"], clips: ["archive_video", "wikimedia_video"],
  images: ["wikimedia", "openverse"],
  video: ["builtin:youtube"],
  recent: ["builtin:recent"], news: ["builtin:news"],
  audio: ["archive_audio", "wikimedia_audio", "openverse_audio"],
  archives: ["archive", "loc", "documentcloud"],
  uk_records: ["builtin:uk-records"],
  scans: ["builtin:scans"],
  prices: ["builtin:prices"],
};
const sampleLimit = 160000;

function passages(markdown: string, find: string, url: string, warnings: number) {
  // Literal terms only. Match whitespace runs across rendered line breaks.
  const escaped = find.split(/\s+/u).map(word => word.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  const pattern = new RegExp(escaped.join("\\s+"), "giu");
  const matches = [];
  const info = { url, warnings, atLimit: Array.from(markdown).length >= sampleLimit };
  for (const match of markdown.matchAll(pattern)) {
    const start = match.index!;
    const end = start + match[0].length;
    const prefix = Array.from(markdown.slice(Math.max(0, start - 162), start)).slice(-80).join("");
    const suffix = short(markdown.slice(end), 160);
    const quote = short(match[0], 300);
    const item = { start, end, prefix, quote, suffix, clipped: quote.length < end - start };
    if (matches.length === 5 || !fits(result({ ...info, matches: [...matches, item], more: false }))) {
      return matches.length ? result({ ...info, matches, more: true }) : failure("Match metadata too large.");
    }
    matches.push(item);
  }
  const reply = result({ ...info, matches, more: false });
  return fits(reply) ? reply : failure("Page metadata too large.");
}

async function manual(client: LssClient, url: string, topic: string) {
  try {
    const valid = (s: string) => {
      const u = new URL(s);
      return s.startsWith("https://") && !u.username && !u.password && !s.includes("\\")
        && /^\??[A-Za-z0-9]{0,12}$/.test(u.search);
    };
    if (!valid(url)) return failure("Use a public HTTPS manual link without credentials or query values.");
    const page = await client.ingest({ target: url, query: "manual: " + topic, chunkTokens: 300, topChunks: 4, maxChars: 500 });
    const info = z.object({ at_limit: z.boolean(), check_edition: z.literal(true),
      leads: z.array(z.object({ label: z.string().min(1).max(360), url: z.string().max(1536) })).max(5)
    }).parse(page.metadata?.manual);
    const dir = new URL(".", page.source);
    if (!valid(page.source) || dir.origin !== new URL(url).origin || !Array.isArray(page.chunks)
        || page.chunks.length > 4 || info.leads.some(l => !valid(l.url) || l.url.includes("%")
          || l.url.includes("..") || /[?=&@]/.test(new URL(l.url).hash) || !new URL(l.url).href.startsWith(dir.href)))
      return failure("Unexpected manual location or content. Check the original.");
    const data = { url: page.source, title: short(page.title, 240), warnings: page.scan.findings.length,
      checkEdition: true, atLimit: info.at_limit, leads: [] as typeof info.leads, passages: [] as object[] };
    for (const [i, link] of info.leads.entries()) {
      if (fits(result({ ...data, leads: [...data.leads, link] }))) data.leads.push(link);
      else { data.atLimit = true; break; }
      if (i === 2 && page.chunks.length) { data.atLimit ||= info.leads.length > 3; break; }
    }
    for (const c of page.chunks) {
      if (!Number.isSafeInteger(c.index) || c.index < 0 || !Number.isFinite(c.score) || c.score <= 0 || !c.text.trim())
        return failure("Invalid manual passage.");
      const item = { index: c.index, heading: c.heading && short(c.heading, 180), text: c.text };
      if (!fits(result({ ...data, passages: [...data.passages, item] }))) { data.atLimit = true; break; }
      data.passages.push(item);
    }
    const out = result(data);
    return fits(out) && (data.leads.length || data.passages.length || (!info.leads.length && !page.chunks.length))
      ? out : failure("Manual result too large or incomplete. Try a section URL.");
  } catch (err) {
    if (err instanceof Error && err.message.includes("Manual still loading"))
      return failure("Manual still loading. Try a public text version.");
    return failure("Manual lookup failed. Check the URL and installed CLI version.");
  }
}

async function captions(client: LssClient, url: string, language: string, find: string) {
  if (!/^https:\/\/www\.youtube\.com\/watch\?v=[A-Za-z0-9_-]{11}$/.test(url))
    return failure("Use a canonical YouTube watch URL for captions.");
  try {
    const transcript = await client.mediaTranscript(url, language, find);
    const cues = transcript.cues;
    if (!Array.isArray(cues) || cues.some(c => !Number.isSafeInteger(c.start_ms) || c.start_ms < 0
        || !Number.isSafeInteger(c.end_ms) || c.end_ms <= c.start_ms || c.end_ms > 3_600_000_000
        || typeof c.text !== "string" || !c.text.trim()))
      return failure("Invalid caption data. Check the transcript.");
    const matches = [];
    for (const cue of cues.slice(0, 5)) {
      const { start_ms, end_ms, text } = cue;
      const entry = { start_ms, end_ms, text, play: url + "&t=" + Math.floor(start_ms / 1000) + "s" };
      if (!fits(result({ url, language, matches: [...matches, entry], more: false }))) break;
      matches.push(entry);
    }
    if (cues.length && !matches.length) return failure("Caption too large. Narrow the query.");
    return result({ url, language, matches, more: matches.length < cues.length });
  } catch {
    return failure("Caption lookup failed. Check the language, captions and local yt-dlp.");
  }
}

// Match the code directory in law_sites.rs. A US section is served by GovInfo.
const jurisdictions: Record<string, [string, string]> = {
  al: ["Alabama", "alison.legislature.state.al.us"],
  ak: ["Alaska", "www.akleg.gov"],
  az: ["Arizona", "www.azleg.gov"],
  ar: ["Arkansas", "www.arkleg.state.ar.us"],
  ca: ["California", "leginfo.legislature.ca.gov"],
  co: ["Colorado", "leg.colorado.gov"],
  ct: ["Connecticut", "www.cga.ct.gov"],
  de: ["Delaware", "delcode.delaware.gov"],
  dc: ["District of Columbia", "code.dccouncil.gov"],
  fl: ["Florida", "www.leg.state.fl.us"],
  ga: ["Georgia", "law.georgia.gov"],
  hi: ["Hawaii", "www.capitol.hawaii.gov"],
  id: ["Idaho", "legislature.idaho.gov"],
  il: ["Illinois", "www.ilga.gov"],
  in: ["Indiana", "iga.in.gov"],
  ia: ["Iowa", "www.legis.iowa.gov"],
  ks: ["Kansas", "www.kslegislature.gov"],
  ky: ["Kentucky", "apps.legislature.ky.gov"],
  la: ["Louisiana", "legis.la.gov"],
  me: ["Maine", "legislature.maine.gov"],
  md: ["Maryland", "mgaleg.maryland.gov"],
  ma: ["Massachusetts", "malegislature.gov"],
  mi: ["Michigan", "www.legislature.mi.gov"],
  mn: ["Minnesota", "www.revisor.mn.gov"],
  ms: ["Mississippi", "www.sos.ms.gov"],
  mo: ["Missouri", "revisor.mo.gov"],
  mt: ["Montana", "www.legmt.gov"],
  ne: ["Nebraska", "nebraskalegislature.gov"],
  nv: ["Nevada", "www.leg.state.nv.us"],
  nh: ["New Hampshire", "www.gencourt.state.nh.us"],
  nj: ["New Jersey", "lis.njleg.state.nj.us"],
  nm: ["New Mexico", "nmonesource.com"],
  ny: ["New York", "www.nysenate.gov"],
  nc: ["North Carolina", "www.ncleg.gov"],
  nd: ["North Dakota", "ndlegis.gov"],
  oh: ["Ohio", "codes.ohio.gov"],
  ok: ["Oklahoma", "www.oklegislature.gov"],
  or: ["Oregon", "www.oregonlegislature.gov"],
  pa: ["Pennsylvania", "www.palegis.us"],
  ri: ["Rhode Island", "webserver.rilegislature.gov"],
  sc: ["South Carolina", "www.scstatehouse.gov"],
  sd: ["South Dakota", "sdlegislature.gov"],
  tn: ["Tennessee", "wapp.capitol.tn.gov"],
  tx: ["Texas", "statutes.capitol.texas.gov"],
  ut: ["Utah", "le.utah.gov"],
  vt: ["Vermont", "legislature.vermont.gov"],
  va: ["Virginia", "law.lis.virginia.gov"],
  wa: ["Washington", "app.leg.wa.gov"],
  wv: ["West Virginia", "code.wvlegislature.gov"],
  wi: ["Wisconsin", "docs.legis.wisconsin.gov"],
  wy: ["Wyoming", "www.wyoleg.gov"],
  us: ["United States", "uscode.house.gov"],
};

async function legal(client: LssClient, kind: "law" | "licenses", query: string) {
  let source = "builtin:licenses";
  if (kind === "law") {
    const parts = /^([a-zA-Z]{2})\s+([^\s-].*)$/u.exec(query);
    const code = parts?.[1]?.toLowerCase();
    if (!code || !parts?.[2]?.trim() ||
      !Object.hasOwn(jurisdictions, code))
      return failure("Use a US state, DC or US code followed by a citation, directory or topic.");
    query = parts[2].trim();
    source = "law:" + code;
  }
  const res = await client.search({ query, sources: [source], noCache: true, limit: 5, timeoutMs: 10000 });
  const hits = [];
  for (const h of res.hits.slice(0, 5)) {
    if (h.source !== source || !readUrl.safeParse(h.url).success) continue;
    let evidence;
    if (kind === "law") {
      const jurisdiction = h.meta?.jurisdiction;
      const code = source.slice(4), site = jurisdictions[code], url = new URL(h.url);
      if (!site || jurisdiction !== site[0] || url.protocol !== "https:" || url.username || url.password || url.port ||
        (url.hostname !== site[1] && !(code === "us" && url.hostname === "www.govinfo.gov" && url.pathname.startsWith("/link/uscode/"))) ||
        h.meta?.verified_in_force !== false
        || !["legal_locator","legal_lead"].includes(h.category)) continue;
      evidence = { jurisdiction, category: h.category, verified_in_force: false };
    } else {
      const { license_id, list_version, deprecated } = h.meta ?? {};
      if (typeof license_id !== "string" || !/^[A-Za-z0-9][A-Za-z0-9.+-]{0,99}$/.test(license_id)
        || h.url !== "https://spdx.org/licenses/" + license_id + ".html"
        || typeof list_version !== "string" || typeof deprecated !== "boolean") continue;
      evidence = { license_id, list_version, deprecated };
    }
    const lead = { title: short(h.title, 200), source, url: h.url, snippet: short(h.snippet, 240),
      source_check: sourceCheck.safeParse(h.meta?.source_check).data, ...evidence };
    if (fits(result({ hits: [...hits, lead], omitted: res.hits.length }))) hits.push(lead);
  }
  if (!res.diagnostics.some(d => d.source === source && d.ok) || (!hits.length && res.hits.length))
    return failure("Could not verify the requested source. Check the original record.");
  return result({ hits, omitted: res.hits.length - hits.length });
}

function redditRequest(query: string) {
  const scope = /^r\/([a-z0-9_]{2,21})\s+(.+)$/i.exec(query);
  const words = (scope?.[2] ?? query).trim();
  if (/(?:^|[^\p{L}\p{N}_])r\s*[\\/]|--(?:private|tor)\b|\b(?:private|reddit)\s*:|[\[({<]\s*private\b/iu.test(words.normalize("NFKC").replace(/\p{Cf}/gu, "")) || words.startsWith("-") ||
      !(scope && words === "*") && !/[\p{L}\p{N}]/u.test(words)) return;
  const sub = scope?.[1]?.toLowerCase();
  return { words, sub, source: sub ? "reddit:" + sub : "reddit" };
}

function redditRoute(url: string, source: string, meta: Record<string, unknown> | undefined,
                     request: NonNullable<ReturnType<typeof redditRequest>>) {
  const thread = /^https:\/\/(?:(?:www|old|new|np)\.)?reddit\.com\/r\/([a-z0-9_]{2,21})\/comments\/[a-z0-9]{2,12}(?:\/([^\s?#\\]*))?$/i.exec(url);
  if (!thread) return;
  // Decode each segment once. Encoded separators and traversal must stay invalid.
  try {
    for (const part of (thread[2] ?? "").split("/")) {
      if (!/^[\p{L}\p{M}\p{N}\p{So}_-]*$/u.test(decodeURIComponent(part))) return;
    }
  } catch { return; }
  const sub = thread[1]!.toLowerCase();
  if (request.sub && sub !== request.sub) return;
  if (source === "reddit:" + sub && meta?.archive === "Arctic Shift") {
    if (request.sub) return "archive_sample";
    if (sub === request.words.replace(/\s+/gu, "").toLowerCase()) return "related_community";
  }
  if (!request.sub && source === "reddit" && typeof meta?.reddit_mode === "string" &&
      ["reddit_rss", "reddit_oauth", "web_index"].includes(meta.reddit_mode)) return meta.reddit_mode;
}

function siteTitle(text: string) {
  return text.replace(/[_\s]+/gu, " ").trim().toLowerCase();
}

export function compactTools(server: McpServer, client: LssClient) {
  server.tool("search", "law: US 17 USC 107. licenses: SPDX ID/name. Verify leads.",
    { query: z.string().trim().min(1).max(512).regex(/^[^-]/),
      siteLanguage: z.string().regex(/^[a-z]{2}$/).optional().describe("Wikidata (ja)"),
      fast: z.boolean().optional().describe("Broad 1.2s/source or unfiltered video"),
      kind: z.enum(Object.keys(sources) as [keyof typeof sources, ...(keyof typeof sources)[]]).optional()
        .describe("reddit: [r/name] topic. prs/tests: owner/repo or PR owner/repo#7. jobs: NYC or Ashby slug | terms. uk_records: 1200-1299 York. nist: name/CAS triple/boil/fusion/critical. video: topic | creator=X | min=60. public_domain: image/video/audio or verify ID. scans: lang phrase. docs: Python/NumPy/SciPy/pandas. hf_*: repo or arxiv:ID."),
      editions: z.string().regex(/^[a-z]{2}:[a-z]{2}$/).optional().describe("en:ja") },
    async ({ query, editions, kind, fast, siteLanguage }) => {
      if (siteLanguage && (fast || kind || editions)) return failure("Use siteLanguage alone with a public name.");
      if (fast && ((kind && kind !== "video") || editions)) return failure("Use fast with broad or video search.");
      if (kind && editions) return failure("Choose kind or editions, not both.");
      try {
        if (kind === "law" || kind === "licenses") return await legal(client, kind, query);
        const reddit = kind === "reddit" ? redditRequest(query) : undefined;
        if (kind === "reddit" && !reddit) return failure("Use a public topic or r/name followed by words or *.");
        const selected = reddit ? [reddit.source] : fast && kind === "video" ? ["builtin:youtube-fast"] : siteLanguage ? [`builtin:sites:${siteLanguage}`] : kind ? sources[kind] : [editions ? `builtin:wiki:${editions}` : "builtin:frontier"];
        const selector = kind === "tests" || kind === "prs" ? query.split(/\s/)[0] : undefined;
        const [repo, thread, ...extra] = selector?.split("#") ?? [];
        if (repo !== undefined) {
          const terms = query.slice(selector!.length + 1).trim();
          if (thread !== undefined && (kind !== "prs" || extra.length || !/^[1-9]\d{0,9}$/.test(thread)
              || Number(thread) > 4294967295 || terms.split(/\s+/).length > 16 || /[\u0000-\u001f\u007f]/.test(terms)))
            return failure("Use owner/repo#42 and up to 16 terms.");
          if (!/^[a-zA-Z0-9][a-zA-Z0-9-]{0,38}\/[\w.-]{1,100}$/.test(repo) || /-\/|\/\.{1,2}$/.test(repo)
              || Buffer.byteLength(terms) > 200 || /[\uFEFF]/.test(query)
              || (thread === undefined && terms && !terms.split(/\s+/).every(s => /^[\p{L}\p{N}_.-]+$/u.test(s) && /[\p{L}\p{N}]/u.test(s)
                  && !/^(?:-|(?:AND|OR|NOT)$)/i.test(s)))) return failure("Use owner/repo with optional plain words.");
        }
        const price = kind === "prices" ? priceRequest(query) : undefined;
        if (kind === "prices" && !price)
          return failure("Choose eggs, milk, bread, gasoline, CPI or unemployment, optionally followed by YYYY-MM.");
        const opportunity = kind && Object.hasOwn(opportunities, kind) ? opportunities[kind as keyof typeof opportunities] : undefined;
        const catalog = kind && Object.hasOwn(catalogs, kind) ? catalogs[kind as keyof typeof catalogs] : undefined;
        const res = await client.search({
          query: reddit?.words ?? query, sources: selected, noCache: !!reddit || kind === "public_domain" || thread !== undefined, limit: kind === "archives" ? 12 : 5,
          timeoutMs: fast && !kind ? 1200 : repo || catalog || kind === "goodreads" ? 10000 : undefined,
          ...(kind === "suppliers" && query.startsWith("fees ") ? { limit: 12 } : {}),
        });
        if (thread && (res.diagnostics.length !== 1 || res.diagnostics[0]?.source !== selected[0] || !res.diagnostics[0]?.ok))
          return failure("Incomplete PR discussion. Check public access, size and rate limits.");
        if (thread) {
          const id = query.slice(selector!.length).trim();
          if (/^[1-9]\d*$/.test(id)) {
            const own = (url: string) => Number(["discussion_r", "discussion-diff-", "issuecomment-", "pullrequestreview-"]
              .some(prefix => url === "https://github.com/" + repo + "/pull/" + thread + "#" + prefix + id));
            res.hits.sort((a,b) => own(b.url) - own(a.url));
          }
        }
        // Archive catalog descriptions can contain long, unrelated lists of terms.
        // Promote complete title phrases while preserving ties in original order.
        if (kind === "archives") {
          const normalize = (s: string) => s.toLowerCase().replace(/\s+/gu, " ").trim();
          const phrase = normalize(query);
          const matches = (title: string) => Number(normalize(title).includes(phrase));
          res.hits.sort((a, b) => matches(b.title) - matches(a.title));
        }
        const seenMonths = new Set<string>();
        if (price) {
          const period = (h: typeof res.hits[number]) => typeof h.meta?.period === "string" ? h.meta.period : "";
          if (res.hits.length > 12) return failure("Too many price observations.");
          res.hits.sort((a, b) => period(b).localeCompare(period(a)));
        }
        if (reddit && (res.diagnostics.length !== 1 || res.diagnostics[0]?.source !== reddit.source ||
            typeof res.diagnostics[0]?.ok !== "boolean")) return failure("Missing Reddit coverage report.");
        const failed = res.diagnostics.filter(d => !d.ok).map(d => d.source);
        const hits = [];
        for (const h of res.hits.slice(0, 12)) {
          if (!price && hits.length === 5) break;
          if (!readUrl.safeParse(h.url).success) continue;
          const listedSite = siteLanguage || (selected[0] === "builtin:frontier" &&
            h.source.split("+").find(s => /^builtin:sites:(en|ja|es|fr|it)$/.test(s))?.slice(-2));
          if (listedSite && (typeof h.meta?.record_url !== "string" || typeof h.meta.partial !== "boolean" ||
            !/^https:\/\/www\.wikidata\.org\/wiki\/Q[1-9]\d*#P856$/.test(h.meta.record_url))) continue;
          const nameRecord = listedSite ? h.meta?.name_record_url : undefined;
          if (listedSite && ["es", "fr", "it"].includes(listedSite) && nameRecord === undefined) {
            // Ordinary partial titles can only remove words from one end.
            const full = siteTitle(query), title = siteTitle(h.title);
            if (h.meta?.partial ? !(full.startsWith(title + " ") || full.endsWith(" " + title)) : title !== full)
              continue;
          }
          if (nameRecord !== undefined) {
            const item = String(h.meta?.record_url).split("#")[0];
            if (h.meta?.partial !== false ||
              (nameRecord !== item + "#P1448" && nameRecord !== item + "#P1705")) continue;
          }
          const route = reddit && redditRoute(h.url, h.source, h.meta, reddit);
          if (reddit && !route) continue;
          const audio = kind === "radio" || kind === "music";
          if (audio) {
            if (kind === "radio") {
              const checked = z.string().datetime().safeParse(h.meta?.checked_at).data;
              const age = checked ? Date.now() - Date.parse(checked) : NaN;
              if (!Number.isFinite(age) || age < 0 || age > 7 * 86400000) continue;
            }
            const prefix = kind === "music" ? "https://musicbrainz.org/recording/" : "https://www.radio-browser.info/history/";
            if (h.published_at != null || h.source !== selected[0] || !h.url.startsWith(prefix) ||
              !/^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/.test(h.url.slice(prefix.length)) ||
              [h.title, h.snippet, h.author].some(v => v != null && (typeof v !== "string" ||
                /[:][\/\\]|[\/\\]{2}|www\.|\S+@\S+|[?&][^\s=]+\s*=|bearer\s|(?:cookie|auth(?:orization)?|pass(?:word|wd)?|api[_-]?key|token|secret|signature|session(?:[_-]?(?:id|key|token))?|sid|credential|access[_-]?(?:token|key))\s*[:=]|(?:^|[\s,;])[a-z][a-z0-9_-]{1,63}=[^\s,;]+/i.test(v)))) continue;
          }
          const blob = h.meta?.blob_sha;
          if (repo) {
            const prefix = "https://github.com/" + repo + "/";
            if (h.source !== selected[0] || !h.url.startsWith(prefix)) continue;
            const suffix = h.url.slice(prefix.length);
            if (kind === "tests") {
              if (typeof blob !== "string" || !/^[a-f0-9]{40}$/.test(blob) || !/^blob\/[a-f0-9]{40}\/[^?#\\\s]+$/.test(suffix)
                  || new URL(h.url).href !== h.url || /%2f|%5c/i.test(suffix)
                  || /[\u0000-\u001f\u007f\\]/.test(h.title) || h.title.split("/").some(s => !s || s === "." || s === "..")) continue;
              try { if (decodeURIComponent(suffix.slice(46)) !== h.title) continue; } catch { continue; }
            } else if (thread) {
              const [path, anchor, ...rest] = suffix.split("#");
              const parent = h.meta?.reply_to;
              if (path !== "pull/" + thread || h.meta?.number !== Number(thread) || rest.length ||
                  !/^(?:issuecomment-|pullrequestreview-|discussion_r|discussion-diff-)[1-9]\d*$/.test(anchor ?? "") ||
                  (parent !== undefined && (typeof parent !== "number" || !Number.isSafeInteger(parent) ||
                    parent < 1 || !anchor?.startsWith("discussion")))) continue;
            } else if (!/^pull\/[1-9]\d*$/.test(suffix) || suffix !== "pull/" + h.meta?.number ||
              !Number.isSafeInteger(h.meta?.number) || !z.enum(["open", "merged", "closed"]).safeParse(h.meta?.state).success) continue;
          }
          if (catalog && (h.source !== selected[0] || !catalog.test(h.url) ||
            (kind === "standards" && !standardMatches(query, h.url)) ||
            (kind !== "standards" && (typeof blob !== "string" || !/^[a-f0-9]{40}$/.test(blob))))) continue;
          if (opportunity && (h.source !== selected[0] || !(kind === "jobs" && query.includes("|")
            ? jobBoard(query, h.url) : opportunity.test(h.url)))) continue;
          if (kind === "jobs" && /^\d+$/.test(query) && h.url !== "https://cityjobs.nyc.gov/job/" + query) continue;
          const nist = kind === "nist";
          if (nist && (h.source !== "builtin:nist" ||
              !/^https:\/\/webbook\.nist\.gov\/cgi\/cbook\.cgi\?ID=C[1-9]\d{4,9}&Mask=4(?:#Thermo-Phase)?$/.test(h.url))) continue;
          const book = kind === "goodreads";
          const scope = h.meta?.scope;
          const goodreads_url = h.meta?.goodreads_url;
          if (book && (h.source !== "builtin:goodreads" || typeof goodreads_url !== "string" ||
            !/^https:\/\/www\.goodreads\.com\/book\/show\/[1-9]\d{0,17}$/.test(goodreads_url) ||
            !(scope === "work" && /^https:\/\/openlibrary\.org\/works\/OL[1-9]\d{0,17}W$/.test(h.url) ||
              scope === "edition" && /^https:\/\/openlibrary\.org\/books\/OL[1-9]\d{0,17}M$/.test(h.url)))) continue;
          const rights = kind === "public_domain";
          if (rights) {
            const id = /^https:\/\/archive\.org\/details\/([A-Za-z0-9][\w.-]{0,99})$/.exec(h.url)?.[1];
            const [mode = "", requested, ...extra] = query.split(/\s+/);
            const medium = mode === "video" ? "movies" : mode;
            const deed = h.meta?.license === "CC0 1.0" ? "zero" : h.meta?.license === "Public Domain Mark 1.0" ? "mark" : undefined;
            if (!id || h.source !== selected[0] || (mode === "verify"
              ? extra.length > 0 || id !== requested || h.meta?.rights_source !== "item_metadata"
              : !["movies", "audio", "image"].includes(medium) || h.meta?.media_type !== medium || h.meta?.rights_source !== "search_index" || !deed)
              || (deed ? h.meta?.license_url !== "https://creativecommons.org/publicdomain/" + deed + "/1.0/"
                : h.meta?.license !== "Unknown or other license" || h.meta?.license_url !== undefined)) continue;
          }
          const details = rights ? {
            license: h.meta?.license, license_url: h.meta?.license_url, rights_source: h.meta?.rights_source,
            media_type: z.string().max(64).safeParse(h.meta?.media_type).data,
            rights: z.string().max(560).safeParse(h.meta?.rights).data, runtime: z.string().max(560).safeParse(h.meta?.runtime).data,
          } : kind === "tests" ? { path: h.title, blob_sha: blob } : thread ? { number: Number(thread), reply_to: h.meta?.reply_to } : kind === "prs" ? { state: h.meta?.state, number: h.meta?.number } : kind === "us_help" ? {} : opportunity ? {
            amount: z.string().max(120).safeParse(h.meta?.amount).data,
            deadline: z.string().regex(/^(?:unknown|\d{4}-\d{2}-\d{2})$/).safeParse(h.meta?.deadline).data,
            preferred_skills: z.string().max(360).safeParse(h.meta?.preferred_skills).data,
            qualifications: z.string().max(600).safeParse(h.meta?.qualifications).data,
          } : catalog ? (kind === "standards" ? {} : { blob_sha: blob }) : kind === "music" ? {
            duration_ms: Number.isSafeInteger(h.meta?.duration_ms) ? h.meta?.duration_ms : undefined,
          } : kind === "radio" ? {
            country: z.string().regex(/^[A-Z]{2}$/).safeParse(h.meta?.country).data,
            codec: z.string().regex(/^[A-Za-z0-9+]{1,16}$/).safeParse(h.meta?.codec).data,
            checked_at: z.string().datetime().safeParse(h.meta?.checked_at).data,
          } : book ? { scope, goodreads_url } : kind === "suppliers" ? {} : kind ? Object.fromEntries(
            [...(nist ? ["matching_rows"] : []), "stars", "language", "doi", "oa_pdf_url", "asset_url", "license", "duration_secs", "channel_id",
              ...(kind === "news" ? ["publisher"] : kind === "recent" ? ["journal", "pmid", "first_indexed", "publication_types"] : []),
              ...(kind === "uk_records" ? ["reference", "repository", "covering_dates", "date_match"] : [])]
              .flatMap<[string, string | number]>(key => {
                const value = h.meta?.[key];
                if (typeof value === "number") return [[key, value]];
                if (typeof value !== "string" || value.length > 1024) return [];
                if (key.endsWith("_url") && !readUrl.safeParse(value).success) return [];
                return [[key, value]];
              }),
          ) : {};
          if (price) {
            const data = z.object({
              series_id: z.string(), period: z.string().regex(/^\d{4}-(0[1-9]|1[0-2])$/),
              value: z.string().regex(/^\d+(?:\.\d+)?$/).max(24),
              unit: z.string(), basis: z.string(), footnotes: z.array(z.string().max(240)).max(10),
              data_url: z.string(),
            }).safeParse(h.meta);
            if (h.source !== selected[0] || !data.success) continue;
            const {series_id, period, data_url, unit, basis} = data.data;
            const [year, month] = period.split("-");
            if (series_id !== price.id || unit !== price.unit || basis !== price.basis ||
                (price.month && price.month !== period) || period > new Date().toISOString().slice(0,7) ||
                data_url !== "https://api.bls.gov/publicAPI/v1/timeseries/data/" + series_id ||
                h.url !== data_url + `#:~:text=%22year%22%3A%22${year}%22%2C%22period%22%3A%22M${month}%22`) continue;
            if (seenMonths.has(period)) return failure("Duplicate price observations. Check the source.");
            seenMonths.add(period);
            if (hits.length === 5) continue;
            Object.assign(details, data.data);
          }
          const hub = kind?.startsWith("hf_");
          const papers = hub && Array.isArray(h.meta?.papers) ? h.meta.papers.filter((v: unknown) =>
            typeof v === "string" && /^https:\/\/arxiv\.org\/abs\/[0-9]{2}(?:0[1-9]|1[0-2])\.[0-9]{4,5}$/.test(v)).slice(0, 3) : [];
          const paper = h.source.split("+").includes("arxiv") &&
            /^https:\/\/arxiv\.org\/(abs|pdf)\/((?:[0-9]{2}(?:0[1-9]|1[0-2])\.[0-9]{4,5}|[A-Za-z][A-Za-z.\-]{0,48}\/[0-9]{2}(?:0[1-9]|1[0-2])[0-9]{3})(?:v[1-9][0-9]{0,8})?)$/.exec(h.url);
          const related = paper && paper[1] === "abs" && h.meta?.pdf_url === "https://arxiv.org/pdf/" + paper[2]
            ? { pdf_url: h.meta.pdf_url }
            : paper && paper[1] === "pdf" && h.meta?.abstract_url === "https://arxiv.org/abs/" + paper[2]
              ? { abstract_url: h.meta.abstract_url } : {};
          if (kind === "suppliers") {
            const handle = h.meta?.handle;
            if (h.source !== selected[0] || typeof handle !== "string" || handle.length > 100
                || /^(?:search|categories|collections|partners|login|signup|admin|accounts?|checkout|cart|install|auth|api|reviews|developers|help)$/.test(handle)
                || !/^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(handle) || h.url !== "https://apps.shopify.com/" + handle) continue;
            if (query.startsWith("fees ")) {
              const plan = z.object({ advertised_price:z.string().min(1).max(280),
                plan_terms:z.string().min(1).max(2400), pricing_notes:z.string().max(1000) }).safeParse(h.meta);
              if (!plan.success || query.slice(5) !== handle || h.category !== "advertised_plan") continue;
              Object.assign(details,plan.data);
            } else if (h.category !== "supplier_lead") continue;
            Object.assign(details, {handle});
          }
          const lead = { title: thread || catalog || nist || editions || listedSite || hub || kind === "docs" || kind === "scans" || kind === "suppliers" ? h.title : short(h.title, 120),
            source_check: sourceCheck.safeParse(h.meta?.source_check).data,
            originTitle: editions ? h.meta?.origin_title : undefined,
            origin: editions ? h.meta?.origin_url : undefined, url: h.url, source: h.source,
            ...(listedSite ? { record: h.meta?.record_url, partial: h.meta?.partial, nameRecord,
              listedUrl: readUrl.safeParse(h.meta?.listed_url).data } : {}),
            ...(hub ? { papers, access: h.meta?.access === "ungated" || h.meta?.access === "gated" ? h.meta.access : "unknown" } : {}),
            ...(route ? { route } : {}), ...details, ...related, author: kind && h.author ? short(h.author, 100) : undefined,
            date: h.published_at, snippet: nist || catalog || kind === "suppliers" ? h.snippet : short(h.snippet, 240) };
          if (fits(result({ hits: [...hits, lead], failed, omitted: res.hits.length }))) hits.push(lead);
        }
        const reply = result({ hits, failed, omitted: res.hits.length - hits.length },
          !hits.length && (!res.diagnostics.some(d => d.ok) || res.hits.length > 0));
        return fits(reply) ? reply : failure("Source report too large. Narrow the query.");
      } catch {
        return failure("Search failed. Check the LSS build and connection.");
      }
    });

  let snapshot: { url: string; id: string; final: string; text: string[]; warnings: number } | undefined;
  let index: (ReturnType<typeof navigation> & { url: string; id: string }) | undefined;
  server.tool("read", "Public URL. manual: car topic. find: text or captions. links: words or *. cursor: next.",
    { url: readUrl, cursor: z.string().max(60).optional(),
      links: z.string().trim().min(1).refine(s => Array.from(s).length <= 120).optional(),
      find: z.string().trim().min(1).max(240).optional(), manual: z.string().trim().min(1).max(240).optional(),
      captions: z.string().regex(/^[a-z]{2,3}(-[A-Za-z]{2,4})?$/).optional().describe("en") },
    async ({ url, cursor, links, find, manual: topic, captions: language }) => {
      if (topic) return cursor !== undefined || links || find || language ? failure("Use manual alone with the URL.") : manual(client, url, topic);
      if (links && (find || language || cursor !== undefined)) return failure("Use links alone with the URL.");
      if (cursor !== undefined && (find || language)) return failure("Use cursor alone with the URL.");
      if (language) {
        if (!find || !/[\p{L}\p{N}]/u.test(find)) return failure("Provide words to find in captions.");
        return captions(client, url, language, find);
      }
      try {
        if (links || cursor?.startsWith("l:")) {
          let offset = 0;
          if (links) {
            const page = await client.scrape({ url, maxChars: 32000, fallbackArchive: false });
            if (!(page.status >= 200 && page.status < 300) || page.js_heavy_detected)
              return failure("No usable link list. Try another page.");
            index = { ...navigation(page, links), url, id: "l:" + randomUUID() };
          } else {
            offset = Number(cursor!.split(":")[2]);
            if (!index || index.url !== url || !Number.isInteger(offset) || offset < 1
                || offset >= index.rows.length || cursor !== index.id + ":" + offset)
              return failure("Expired or invalid cursor. Search links again.");
          }
          const { id, rows, skipped, omitted, atLimit, warnings } = index;
          const chunk = rows.slice(offset, offset + 10);
          do {
            const end = offset + chunk.length;
            const next = end < rows.length ? id + ":" + end : null;
            const reply = result({ links: chunk, skipped, omitted, atLimit, warnings, next });
            if (fits(reply)) return reply;
            chunk.pop();
          } while (chunk.length);
          return failure("Link metadata too large.");
        }
        let start = 0;
        if (cursor === undefined) {
          const page = await client.scrape({ url, maxChars: find ? sampleLimit : 32000, fallbackArchive: false });
          if (page.js_heavy_detected)
            return failure("Page still loading. Try a public text version or a configured renderer.");
          if (page.status < 200 || page.status >= 300 || !page.markdown.trim())
            return failure("No readable page. Try another lead.");
          if (find) {
            const sample = Array.from(page.markdown).slice(0, sampleLimit).join("");
            return passages(sample, find, page.final_url, page.injection_warnings?.length ?? 0);
          }
          snapshot = { url, id: randomUUID(), final: page.final_url,
            text: Array.from(page.markdown).slice(0, 32000), warnings: page.injection_warnings?.length ?? 0 };
        } else {
          const [id, offset] = cursor.split(":");
          start = Number(offset);
          if (!snapshot || snapshot.url !== url || snapshot.id !== id || !Number.isInteger(start)
              || start < 1 || start >= snapshot.text.length || cursor !== id + ":" + start)
            return failure("Expired or invalid cursor. Read the URL again.");
        }
        const { text, id, final, warnings } = snapshot;
        // Halve until the encoded result fits, including URL, JSON escapes and fences.
        for (let n = Math.min(4000, text.length - start); n > 0; n = Math.floor(n / 2)) {
          const end = start + n;
          const reply = result({ url: final, warnings, markdown: text.slice(start, end).join(""),
            next: end < text.length ? id + ":" + end : null, atLimit: text.length === 32000 });
          if (fits(reply)) return reply;
        }
        return failure("Page metadata too large. Try another lead.");
      } catch {
        return failure("Read failed. Check the public URL or try another lead.");
      }
    });
  return server;
}
