import { execFile } from "node:child_process";
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { z } from "zod";
import { wrapUntrustedPayload } from "./types.js";

const cap = 65536;
const fields = {
  query: z.string().min(1).max(1024).refine(q => Buffer.byteLength(q) <= 1024 && Buffer.from(q).toString() === q && !/[\x00-\x1f\x7f]/.test(q)),
  source: z.enum(["web", "arxiv", "github", "github_issues", "hf_models", "hf_datasets", "hf_spaces", "forum", "records", "onion", "news", "places", "weather", "alerts", "ip"], { errorMap: () => ({ message: "Choose a listed private source" }) }).optional(),
  limit: z.number().int().min(1).max(10).optional(),
};
const request = z.object(fields).strict("Unknown private search option");
const result = z.object({
  route: z.literal("loopback_socks5h"), provider: z.string(),
  updated_at: z.string().optional(),
  hits: z.array(z.object({
    title: z.string(), url: z.string(), snippet: z.string(), published_at: z.string().optional(),
    effective_at: z.string().optional(), expires_at: z.string().optional(),
  })).max(10),
});
let active = 0;

export async function privateLookup(binary: string, input: z.infer<typeof request>, timeout = 25000) {
  if (active >= 2) throw Error("Private search busy");
  active++;
  try {
    const { query, source = "web", limit = 5 } = request.parse(input);
    const env: NodeJS.ProcessEnv = {};
    for (const key of ["PATH", "SystemRoot", "LSS_PRIVATE_TOR_PORT"]) {
      if (process.env[key] !== undefined) env[key] = process.env[key];
    }
    const args = ["private-search", "--source", source, "--limit", String(limit)];
    const response = await new Promise<unknown>((resolve, reject) => {
      const child = execFile(binary, args, { env, timeout, maxBuffer: cap, killSignal: "SIGKILL" },
        (error, stdout) => {
          if (error) return reject();
          try { resolve(JSON.parse(stdout)); } catch { reject(); }
        });
      child.stdin!.on("error", () => child.kill("SIGKILL"));
      child.stdin!.end(query);
    });
    const data = result.parse(response);
    if (data.provider !== (source === "web" || source === "records" ? "duckduckgo" : source) || data.hits.length > limit) throw Error();
    if (source === "alerts" && (!data.updated_at || data.hits.some(h => !h.effective_at || !h.expires_at))) throw Error();
    const text = wrapUntrustedPayload("private_search", data);
    if (Buffer.byteLength(JSON.stringify({ content: [{ type: "text", text }] })) > cap) throw Error();
    return text;
  } catch {
    throw Error("Private search failed. Check the local Tor listener and provider. No direct fallback.");
  } finally {
    active--;
  }
}

export async function runPrivateSearch(binary: string) {
  const server = new McpServer({name: "local-studio-search-private", version: "1.0.0"});
  server.registerTool("private_search", {
    inputSchema: request,
    description: [
      "One request via a trusted local Tor listener. Only onion (public directory) and news (UN) match locally.",
      "Other providers see the query. Default web. Never send secrets. records quotes public text on the web.",
      "forum searches Hacker News. ip looks up a public IP network. weather (noncommercial only) and alerts (US)",
      "send explicit latitude,longitude, up to four decimals. Check official warnings separately.",
      "Never automatically open links or fall back to ordinary search.",
    ].join(" "),
  }, async input => ({ content: [{ type: "text", text: await privateLookup(binary, input) }] }));
  await server.connect(new StdioServerTransport());
}
