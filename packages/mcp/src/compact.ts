import { randomUUID } from "node:crypto";
import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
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

const readUrl = z.string().max(2048).url().regex(/^https?:\/\//i);

export function compactTools(server: McpServer, client: LssClient) {
  server.tool("search", "Find public leads across six indexes or linked Wikipedia editions. Check failed sources. Use read to verify.",
    { query: z.string().trim().min(1).max(512).regex(/^[^-]/),
      editions: z.string().regex(/^[a-z]{2}:[a-z]{2}$/).optional().describe("Only linked topics, e.g. en:ja for English to Japanese") },
    async ({ query, editions }) => {
      try {
        const res = await client.search({ query, sources: [editions ? `builtin:wiki:${editions}` : "builtin:frontier"], limit: 5 });
        const failed = res.diagnostics.filter(d => !d.ok).map(d => d.source);
        const hits = [];
        for (const h of res.hits.slice(0, 5)) {
          if (!readUrl.safeParse(h.url).success) continue;
          const lead = { title: editions ? h.title : short(h.title, 120),
            originTitle: editions ? h.meta?.origin_title : undefined,
            origin: editions ? h.meta?.origin_url : undefined, url: h.url, source: h.source,
            date: h.published_at, snippet: short(h.snippet, 240) };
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
  server.tool("read", "Read a public URL. For more, repeat the same URL with next as cursor. One saved page.",
    { url: readUrl, cursor: z.string().max(60).optional() },
    async ({ url, cursor }) => {
      try {
        let start = 0;
        if (cursor === undefined) {
          const page = await client.scrape({ url, maxChars: 32000, fallbackArchive: false });
          if (page.status < 200 || page.status >= 300 || !page.markdown.trim())
            return failure("No readable page. Try another lead.");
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
