import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { z } from "zod";

import { LssClient, type LssClientOptions } from "./client.js";
import { UNTRUSTED_DATA_NOTICE, wrapUntrustedPayload } from "./types.js";

/**
 * Lean, composable 9-tool MCP server for Local Studio Search.
 * Every external-data tool wraps its output with an explicit anti-prompt-injection
 * UNTRUSTED EXTERNAL DATA boundary so agents treat scraped prose strictly as data.
 */
export function createSearchMcpServer(options: LssClientOptions = {}): McpServer {
  const client = new LssClient(options);

  const server = new McpServer({
    name: "local-studio-search",
    version: "0.1.0",
  });

  server.tool(
    "search",
    "Parallel meta-search across web (DuckDuckGo, SearXNG, Brave), community (Hacker News, Reddit, GitHub), primary archives (WikiLeaks, Internet Archive, Wayback, arXiv, DocumentCloud, CourtListener), Amazon products, X, and media. Supports hidden-gem boosting and Liquid d1-Omni-2B reranking.",
    {
      query: z.string().min(1).describe("Search query string"),
      sources: z
        .array(z.string())
        .optional()
        .describe(
          "Source list or presets: web, archives, gems, commerce, all, ddg, searxng, brave, wikipedia, hn, reddit, github, wikileaks, archive, wayback, arxiv, documentcloud, courtlistener, amazon, x, media",
        ),
      limit: z.number().int().min(1).max(30).optional().describe("Max fused hits (default 12)"),
      timeRange: z.string().optional().describe("Optional SearXNG time range: day, week, month, year"),
      useProxy: z.boolean().optional().describe("Route search through verified proxy pool"),
      rerank: z.boolean().optional().describe("Rerank top hits using local Liquid d1-Omni-2B (/v1/systemone)"),
      hiddenGems: z
        .boolean()
        .optional()
        .describe("Boost primary sources, archives, papers, repos, and dampen SEO content farms"),
    },
    async (args) => {
      const res = await client.search(args);
      return {
        content: [{ type: "text", text: wrapUntrustedPayload(`search:${args.query}`, res) }],
      };
    },
  );

  server.tool(
    "research",
    "Autonomous multi-wave deep research: wide cross-surface sweep + automatic hidden-gem pivot queries (PDFs, WikiLeaks, Archive.org, arXiv, HN, GitHub) + Liquid d1-Omni-2B triage + parallel clean Markdown crawl of top sources.",
    {
      query: z.string().min(1).describe("Research question or topic"),
      sources: z.array(z.string()).optional().describe("Initial source preset (default: ['gems'])"),
      limit: z.number().int().min(1).max(30).optional().describe("Max ranked hits (default 15)"),
      crawlTop: z.number().int().min(0).max(10).optional().describe("Top pages to crawl into clean Markdown (default 4)"),
      autoResearch: z.boolean().optional().describe("Run wave-2 hidden-gem pivot queries (default true)"),
      rerank: z.boolean().optional().describe("Rerank with local Liquid d1-Omni-2B when available (default true)"),
      useProxy: z.boolean().optional().describe("Route fetches through proxy pool"),
      useBrowser: z.boolean().optional().describe("Use Browserless / Local Studio Use escalation for crawled pages"),
    },
    async (args) => {
      const res = await client.research(args);
      return {
        content: [{ type: "text", text: wrapUntrustedPayload(`research:${args.query}`, res) }],
      };
    },
  );

  server.tool(
    "scrape",
    "Firecrawl-class URL scraper returning clean Markdown, links, media embeds, JSON-LD, and structured Amazon/e-commerce product fields. Automatically strips hidden prompt-injection DOM traps and recovers unreachable pages via Browserless/Local Studio Use or Wayback Machine.",
    {
      url: z.string().url().describe("Target HTTP/HTTPS URL"),
      useBrowser: z.boolean().optional().describe("Force Browserless CDP or Local Studio Use escalation"),
      fallbackArchive: z.boolean().optional().describe("Recover unreachable/403/404 pages via Wayback Machine (default true)"),
      useProxy: z.boolean().optional().describe("Fetch via proxy pool"),
      maxChars: z.number().int().min(500).max(120000).optional().describe("Max Markdown characters (default 32000)"),
    },
    async (args) => {
      const res = await client.scrape(args);
      return {
        content: [{ type: "text", text: wrapUntrustedPayload(args.url, res) }],
      };
    },
  );

  server.tool(
    "crawl",
    "Bounded concurrent site crawler or fast sitemap URL mapper (Firecrawl-style).",
    {
      url: z.string().url().describe("Starting HTTP/HTTPS URL"),
      mode: z.enum(["crawl", "map"]).optional().describe("'crawl' fetches Markdown pages; 'map' discovers URLs fast via sitemap + links"),
      depth: z.number().int().min(0).max(5).optional().describe("Max crawl link depth (default 2)"),
      maxPages: z.number().int().min(1).max(100).optional().describe("Max pages or URLs (default 15)"),
      include: z.string().optional().describe("Optional URL path prefix to include"),
      exclude: z.string().optional().describe("Optional URL path prefix to exclude"),
      useProxy: z.boolean().optional().describe("Route crawl through proxy pool"),
    },
    async (args) => {
      if (args.mode === "map") {
        const mapped = await client.map(args.url, args.maxPages ?? 100);
        return {
          content: [{ type: "text", text: wrapUntrustedPayload(`map:${args.url}`, mapped) }],
        };
      }
      const crawled = await client.crawl(args);
      return {
        content: [{ type: "text", text: wrapUntrustedPayload(`crawl:${args.url}`, crawled) }],
      };
    },
  );

  server.tool(
    "x_search",
    "Scweet-inspired X/Twitter search or single-tweet lookup. Uses authenticated GraphQL cookie+proxy rotation when configured, or falls back seamlessly to zero-login syndication, Nitter RSS, and web index.",
    {
      queryOrTweet: z.string().min(1).describe("Search query, tweet URL, or numeric tweet ID"),
      mode: z.enum(["search", "tweet"]).optional().describe("'search' queries posts; 'tweet' fetches a single post via zero-login syndication"),
      limit: z.number().int().min(1).max(40).optional().describe("Max posts for search (default 12)"),
    },
    async (args) => {
      if (args.mode === "tweet") {
        const post = await client.xTweet(args.queryOrTweet);
        return {
          content: [{ type: "text", text: wrapUntrustedPayload(`x_tweet:${args.queryOrTweet}`, post) }],
        };
      }
      const res = await client.xSearch(args.queryOrTweet, args.limit ?? 12);
      return {
        content: [{ type: "text", text: wrapUntrustedPayload(`x_search:${args.queryOrTweet}`, res) }],
      };
    },
  );

  server.tool(
    "media_find",
    "Search or inspect videos, audio, podcasts, and streams across 1000+ platforms via yt-dlp (YouTube, SoundCloud, Rumble, Odysee, X, Vimeo, Internet Archive).",
    {
      queryOrUrl: z.string().min(1).describe("Search query or direct media URL"),
      mode: z.enum(["search", "info"]).optional().describe("'search' finds videos/audio; 'info' inspects formats & subtitles of a URL"),
      platform: z.string().optional().describe("Search prefix: ytsearch (default), scsearch, ytsearchdate"),
      limit: z.number().int().min(1).max(25).optional().describe("Max search results (default 8)"),
    },
    async (args) => {
      if (args.mode === "info") {
        const info = await client.mediaInfo(args.queryOrUrl);
        return {
          content: [{ type: "text", text: wrapUntrustedPayload(`media_info:${args.queryOrUrl}`, info) }],
        };
      }
      const res = await client.mediaSearch(args.queryOrUrl, args.platform ?? "ytsearch", args.limit ?? 8);
      return {
        content: [{ type: "text", text: wrapUntrustedPayload(`media_search:${args.queryOrUrl}`, res) }],
      };
    },
  );

  server.tool(
    "decide",
    "Run Liquid AI d1-Omni-2B / d1-2B single-forward-pass multimodal decision model (/v1/systemone) over text, JSON, images, audio, or video files for calibrated noul/choice/score classification.",
    {
      state: z.union([z.string(), z.record(z.unknown())]).optional().describe("Text or JSON state (optional if media files are the whole state)"),
      images: z.array(z.string()).optional().describe("Local image file paths (.jpg, .png, .webp)"),
      files: z.array(z.string()).optional().describe("Local audio or video file paths (.wav, .mp3, .mp4, .webm)"),
      questions: z
        .record(z.unknown())
        .describe("Map of question name -> { type: 'noul'|'choice'|'score', instructions, criteria? }"),
    },
    async (args) => {
      const res = await client.decide(args);
      return {
        content: [
          {
            type: "text",
            text: JSON.stringify({ safety_notice: UNTRUSTED_DATA_NOTICE, decision: res }, null, 2),
          },
        ],
      };
    },
  );

  server.tool(
    "debrid_resolve",
    "Resolve a file-hoster URL or magnet link via user-configured BYOK Debrid provider (Real-Debrid, TorBox, AllDebrid, Premiumize).",
    {
      input: z.string().min(1).describe("Hoster URL or magnet:?xt=urn:btih:... URI"),
      provider: z
        .enum(["real-debrid", "torbox", "alldebrid", "premiumize"])
        .optional()
        .describe("Optional provider override"),
    },
    async (args) => {
      const res = await client.debridResolve(args.input, args.provider);
      return {
        content: [{ type: "text", text: JSON.stringify(res, null, 2) }],
      };
    },
  );

  server.tool(
    "doctor",
    "Check local availability of yt-dlp, ffmpeg, Liquid d1-Omni-2B llama-server, SearXNG, Browserless/Local Studio Use, proxy pool, X accounts, and Debrid keys.",
    {},
    async () => {
      const report = await client.doctor();
      return {
        content: [{ type: "text", text: JSON.stringify(report, null, 2) }],
      };
    },
  );

  return server;
}

export async function runStdioMcpServer(options: LssClientOptions = {}): Promise<void> {
  const server = createSearchMcpServer(options);
  const transport = new StdioServerTransport();
  await server.connect(transport);
}
