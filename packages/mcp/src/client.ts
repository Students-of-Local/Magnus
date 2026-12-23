import { exportConfig, localExport, type ExportRequest } from "./export.js";
import { localFind, type LocalRequest } from "./local.js";
import { spawn } from "node:child_process";
import { existsSync, statSync, lstatSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import type {
  BatchScanReport,
  CrawlResponse,
  DebridResolution,
  DecisionResponse,
  DoctorReport,
  DownloadResult,
  IngestResult,
  MapResponse,
  MediaItem,
  LocalMediaResult,
  MediaTranscript,
  RedditSearchResponse,
  RedditThreadResponse,
  ResearchDossier,
  ScanReport,
  ScrapeResult,
  SearchResponse,
  XArticle,
  XPost,
  XSearchResponse,
  XThreadResponse,
} from "./types.js";

export interface LssClientOptions {
  /** Path to the compiled Rust `lss` binary. Auto-discovered if omitted. */
  binaryPath?: string;
  /** Optional base URL of a running `lss serve` daemon (skips process spawn). */
  serverUrl?: string;
  /** Optional explicit config.toml path passed to `lss --config`. */
  configPath?: string;
  /** Default command timeout in milliseconds. */
  timeoutMs?: number;
  /** Extra environment variables forwarded to the Rust engine. */
  env?: NodeJS.ProcessEnv;
}

export class LssClientError extends Error {
  readonly code: string;
  constructor(code: string, message: string) {
    super(message);
    this.name = "LssClientError";
    this.code = code;
  }
}

export function resolveLssBinary(explicit?: string): string {
  if (explicit) return explicit;
  if (process.env.LSS_BIN) return process.env.LSS_BIN;

  // Pick the most recently built Cargo binary across release and debug targets.
  const here = path.dirname(fileURLToPath(import.meta.url));
  const candidates = [
    path.resolve(here, "../../../target/release/lss"),
    path.resolve(here, "../../../target/debug/lss"),
    path.resolve(here, "../../../target/release/lss.exe"),
    path.resolve(here, "../../../target/debug/lss.exe"),
  ].filter((p) => existsSync(p));
  if (candidates.length > 0) {
    candidates.sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs);
    return candidates[0]!;
  }
  return "lss";
}

/**
 * Ultralightweight typed SDK calling the compiled Rust `lss` binary over `--json`
 * (or talking to `lss serve` over loopback HTTP when `serverUrl` is set).
 */
export class LssClient {
  private readonly binary: string;
  private readonly serverUrl?: string;
  private readonly configPath?: string;
  private readonly timeoutMs: number;
  private readonly env?: NodeJS.ProcessEnv;

  private readonly exportBinary: string;

  get exportEnabled() { return !!exportConfig(this.exportBinary, { ...process.env, ...this.env }); }

  localExport(input: ExportRequest) {
    return localExport(this.exportBinary, { ...process.env, ...this.env }, this.timeoutMs, input);
  }

  /** Read only explicitly configured local inputs, even when a daemon is configured. */
  localFind(input: LocalRequest) {
    return localFind(this.binary, { ...process.env, ...this.env }, this.timeoutMs, input);
  }

  constructor(options: LssClientOptions = {}) {
    this.binary = resolveLssBinary(options.binaryPath);
    this.exportBinary = options.binaryPath ?? process.env.LSS_BIN ?? "";
    this.serverUrl = options.serverUrl?.replace(/\/+$/, "");
    this.configPath = options.configPath;
    this.timeoutMs = options.timeoutMs ?? 90_000;
    this.env = options.env;
  }

  private saveDirectory() {
    const dir = { ...process.env, ...this.env }.LSS_SAVE_DIR;
    if (!dir || !path.isAbsolute(dir)) return;
    try { if (lstatSync(dir).isDirectory()) return dir; } catch { /* deny missing roots */ }
  }

  get saveEnabled() { return !!this.saveDirectory(); }

  /** Save a public resource locally, even with a remote search daemon configured. */
  async save(input: { url: string; name?: string; original?: boolean }) {
    const dir = this.saveDirectory();
    if (!dir) throw new LssClientError("save_disabled", "Set LSS_SAVE_DIR to an existing absolute directory.");
    if (typeof input.url !== "string" || !/^https?:\/\//i.test(input.url) ||
        Buffer.byteLength(input.url) > 4096 || /[\x00-\x20\x7f]/.test(input.url) ||
        (input.name !== undefined && (typeof input.name !== "string" || !/^[a-z0-9][a-z0-9_-]{0,63}$/i.test(input.name))))
      throw new LssClientError("invalid_argument", "Check the public URL and short file name.");
    const args = ["save", "-", "--out-dir", dir];
    if (input.name) args.push("--name", input.name);
    if (input.original === true) args.push("--original");
    if ({ ...process.env, ...this.env }.LSS_SAVE_DIRECT === "1") args.push("--direct");
    try {
      return await this.execJson<{ filename: string; format: string; source: string; bytes: number;
        sha256: string; private: boolean; warnings: number; safety_notice: string }>(args, input.url);
    } catch (e) {
      if (e instanceof LssClientError && e.code === "invalid_argument") throw e;
      throw new LssClientError("save_failed", "Save failed. Check your directory, network route and CLI version.");
    }
  }

  private async execJson<T>(args: string[], input?: string): Promise<T> {
    const fullArgs = ["--json"];
    if (this.configPath) {
      fullArgs.push("--config", this.configPath);
    }
    fullArgs.push(...args);

    return new Promise<T>((resolve, reject) => {
      const child = spawn(this.binary, fullArgs, {
        stdio: [input === undefined ? "ignore" : "pipe", "pipe", "pipe"],
        env: { ...process.env, ...this.env },
      });

      child.stdin?.on("error", () => child.kill("SIGKILL"));
      child.stdin?.end(input);
      const stdoutChunks: Buffer[] = [];
      const stderrChunks: Buffer[] = [];
      let settled = false;

      const timer = setTimeout(() => {
        if (!settled) {
          settled = true;
          child.kill("SIGKILL");
          reject(
            new LssClientError(
              "timeout",
              `lss timed out after ${this.timeoutMs}ms running: ${args.join(" ")}`,
            ),
          );
        }
      }, this.timeoutMs);

      child.stdout!.on("data", (chunk: Buffer) => stdoutChunks.push(chunk));
      child.stderr!.on("data", (chunk: Buffer) => stderrChunks.push(chunk));

      child.on("error", (err) => {
        if (!settled) {
          settled = true;
          clearTimeout(timer);
          reject(
            new LssClientError(
              "spawn_error",
              `failed to spawn '${this.binary}': ${err.message}. Build with 'cargo build --release' or set LSS_BIN.`,
            ),
          );
        }
      });

      child.on("close", (code) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);

        const stdout = Buffer.concat(stdoutChunks).toString("utf8").trim();
        const stderr = Buffer.concat(stderrChunks).toString("utf8").trim();

        let parsed: Record<string, unknown> | undefined;
        if (stdout) {
          try {
            parsed = JSON.parse(stdout) as Record<string, unknown>;
          } catch {
            // handled below
          }
        }

        if (code !== 0) {
          const errCode = typeof parsed?.code === "string" ? parsed.code : "lss_exit";
          const errMsg =
            typeof parsed?.error === "string"
              ? parsed.error
              : stderr || stdout || `lss exited with code ${code}`;
          reject(new LssClientError(errCode, errMsg));
          return;
        }

        if (!parsed) {
          reject(
            new LssClientError(
              "invalid_json",
              `lss returned non-JSON stdout: ${stdout.slice(0, 300)}`,
            ),
          );
          return;
        }
        resolve(parsed as T);
      });
    });
  }

  private async postHttp<T>(endpoint: string, body: unknown): Promise<T> {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), this.timeoutMs);
    try {
      const headers: Record<string, string> = { "content-type": "application/json" };
      const token = this.env?.LSS_SERVER_TOKEN ?? process.env.LSS_SERVER_TOKEN;
      if (token && token.trim().length > 0) {
        headers.authorization = `Bearer ${token.trim()}`;
      }
      const resp = await fetch(`${this.serverUrl}${endpoint}`, {
        method: "POST",
        headers,
        body: JSON.stringify(body),
        signal: controller.signal,
      });
      const json = (await resp.json()) as Record<string, unknown>;
      if (!resp.ok) {
        throw new LssClientError(
          typeof json.code === "string" ? json.code : `http_${resp.status}`,
          typeof json.error === "string" ? json.error : `HTTP ${resp.status}`,
        );
      }
      return json as T;
    } finally {
      clearTimeout(timer);
    }
  }

  async search(params: {
    query: string;
    sources?: string[];
    limit?: number;
    timeRange?: string;
    useProxy?: boolean;
    rerank?: boolean;
    hiddenGems?: boolean;
    timeoutMs?: number;
    noCache?: boolean;
    privateMode?: boolean;
    tor?: boolean;
    includeDomains?: string[];
    excludeDomains?: string[];
    filetype?: string;
    withHighlights?: boolean;
  }): Promise<SearchResponse> {
    if (this.serverUrl) {
      return this.postHttp<SearchResponse>("/v1/search", {
        query: params.query,
        sources: params.sources ?? ["web"],
        limit: params.limit ?? 12,
        time_range: params.timeRange,
        use_proxy: params.useProxy ?? false,
        rerank: params.rerank ?? false,
        hidden_gems: params.hiddenGems ?? false,
        source_timeout_ms: params.timeoutMs ?? 3000,
        no_cache: params.noCache ?? false,
        private_mode: params.privateMode ?? false,
        use_tor: params.tor ?? false,
        include_domains: params.includeDomains ?? [],
        exclude_domains: params.excludeDomains ?? [],
        filetype: params.filetype,
        with_highlights: params.withHighlights ?? false,
      });
    }
    const args: string[] = [];
    if (params.privateMode) args.push("--private");
    if (params.tor) args.push("--tor");
    args.push("search", params.query, "--limit", String(params.limit ?? 12));
    if (params.sources?.length) args.push("--sources", params.sources.join(","));
    if (params.timeRange) args.push("--time-range", params.timeRange);
    if (params.useProxy) args.push("--proxy");
    if (params.rerank) args.push("--rerank");
    if (params.hiddenGems) args.push("--hidden-gems");
    if (params.timeoutMs) args.push("--timeout-ms", String(params.timeoutMs));
    if (params.noCache) args.push("--no-cache");
    if (params.includeDomains?.length) args.push("--include-domains", params.includeDomains.join(","));
    if (params.excludeDomains?.length) args.push("--exclude-domains", params.excludeDomains.join(","));
    if (params.filetype) args.push("--filetype", params.filetype);
    if (params.withHighlights) args.push("--highlights");
    return this.execJson<SearchResponse>(args);
  }

  async answer(params: {
    query: string;
    sources?: string[];
    maxSources?: number;
    maxPassages?: number;
    includeDomains?: string[];
    excludeDomains?: string[];
    useProxy?: boolean;
    privateMode?: boolean;
    tor?: boolean;
  }): Promise<Record<string, unknown>> {
    if (this.serverUrl) {
      return this.postHttp<Record<string, unknown>>("/v1/answer", {
        query: params.query,
        sources: params.sources ?? ["gems"],
        max_sources: params.maxSources ?? 5,
        max_passages: params.maxPassages ?? 6,
        include_domains: params.includeDomains ?? [],
        exclude_domains: params.excludeDomains ?? [],
        use_proxy: params.useProxy ?? false,
        private_mode: params.privateMode ?? false,
        use_tor: params.tor ?? false,
      });
    }
    const args: string[] = [];
    if (params.privateMode) args.push("--private");
    if (params.tor) args.push("--tor");
    args.push("answer", params.query);
    if (params.sources?.length) args.push("--sources", params.sources.join(","));
    if (params.maxSources) args.push("--max-sources", String(params.maxSources));
    if (params.maxPassages) args.push("--max-passages", String(params.maxPassages));
    if (params.includeDomains?.length) args.push("--include-domains", params.includeDomains.join(","));
    if (params.excludeDomains?.length) args.push("--exclude-domains", params.excludeDomains.join(","));
    if (params.useProxy) args.push("--proxy");
    return this.execJson<Record<string, unknown>>(args);
  }

  async similar(params: {
    url: string;
    sources?: string[];
    limit?: number;
    includeSameDomain?: boolean;
    useProxy?: boolean;
    privateMode?: boolean;
    tor?: boolean;
  }): Promise<Record<string, unknown>> {
    if (this.serverUrl) {
      return this.postHttp<Record<string, unknown>>("/v1/similar", {
        url: params.url,
        sources: params.sources ?? ["gems"],
        limit: params.limit ?? 12,
        include_same_domain: params.includeSameDomain ?? false,
        use_proxy: params.useProxy ?? false,
        private_mode: params.privateMode ?? false,
        use_tor: params.tor ?? false,
      });
    }
    const args: string[] = [];
    if (params.privateMode) args.push("--private");
    if (params.tor) args.push("--tor");
    args.push("similar", params.url, "--limit", String(params.limit ?? 12));
    if (params.sources?.length) args.push("--sources", params.sources.join(","));
    if (params.includeSameDomain) args.push("--include-same-domain");
    if (params.useProxy) args.push("--proxy");
    return this.execJson<Record<string, unknown>>(args);
  }

  async extract(params: {
    url: string;
    fields?: string[];
    useBrowser?: boolean;
    useProxy?: boolean;
    privateMode?: boolean;
    tor?: boolean;
  }): Promise<Record<string, unknown>> {
    if (this.serverUrl) {
      return this.postHttp<Record<string, unknown>>("/v1/extract", {
        url: params.url,
        fields: params.fields ?? ["title", "summary", "author", "date"],
        use_browser: params.useBrowser ?? false,
        use_proxy: params.useProxy ?? false,
        private_mode: params.privateMode ?? false,
        use_tor: params.tor ?? false,
      });
    }
    const args: string[] = [];
    if (params.privateMode) args.push("--private");
    if (params.tor) args.push("--tor");
    args.push("extract", params.url);
    if (params.fields?.length) args.push("--fields", params.fields.join(","));
    if (params.useBrowser) args.push("--browser");
    if (params.useProxy) args.push("--proxy");
    return this.execJson<Record<string, unknown>>(args);
  }

  async research(params: {
    query: string;
    sources?: string[];
    limit?: number;
    crawlTop?: number;
    autoResearch?: boolean;
    rerank?: boolean;
    useProxy?: boolean;
    useBrowser?: boolean;
  }): Promise<ResearchDossier> {
    if (this.serverUrl) {
      return this.postHttp<ResearchDossier>("/v1/research", {
        query: params.query,
        sources: params.sources ?? ["gems"],
        limit: params.limit ?? 15,
        crawl_top: params.crawlTop ?? 4,
        auto_research: params.autoResearch ?? true,
        hidden_gems: true,
        rerank: params.rerank ?? true,
        use_proxy: params.useProxy ?? false,
        use_browser: params.useBrowser ?? false,
      });
    }
    const args = [
      "research",
      params.query,
      "--limit",
      String(params.limit ?? 15),
      "--crawl-top",
      String(params.crawlTop ?? 4),
    ];
    if (params.sources?.length) args.push("--sources", params.sources.join(","));
    if (params.autoResearch === false) args.push("--no-auto");
    if (params.rerank === false) args.push("--no-rerank");
    if (params.useProxy) args.push("--proxy");
    if (params.useBrowser) args.push("--browser");
    return this.execJson<ResearchDossier>(args);
  }

  async scrape(params: {
    url: string;
    useBrowser?: boolean;
    fallbackArchive?: boolean;
    useProxy?: boolean;
    privateMode?: boolean;
    tor?: boolean;
    maxChars?: number;
    rawHtml?: boolean;
  }): Promise<ScrapeResult> {
    if (this.serverUrl) {
      return this.postHttp<ScrapeResult>("/v1/scrape", {
        url: params.url,
        use_browser: params.useBrowser ?? false,
        fallback_archive: params.fallbackArchive ?? true,
        use_proxy: params.useProxy ?? false,
        max_markdown_chars: params.maxChars ?? 32_000,
        include_raw_html: params.rawHtml ?? false,
      });
    }
    const args: string[] = [];
    if (params.privateMode) args.push("--private");
    if (params.tor) args.push("--tor");
    args.push("scrape", params.url, "--max-chars", String(params.maxChars ?? 32_000));
    if (params.useBrowser) args.push("--browser");
    if (params.fallbackArchive === false) args.push("--no-archive");
    if (params.useProxy) args.push("--proxy");
    if (params.rawHtml) args.push("--raw-html");
    return this.execJson<ScrapeResult>(args);
  }

  async crawl(params: {
    url: string;
    depth?: number;
    maxPages?: number;
    include?: string;
    exclude?: string;
    useProxy?: boolean;
  }): Promise<CrawlResponse> {
    if (this.serverUrl) {
      return this.postHttp<CrawlResponse>("/v1/crawl", {
        url: params.url,
        max_depth: params.depth ?? 2,
        max_pages: params.maxPages ?? 15,
        include_prefix: params.include,
        exclude_prefix: params.exclude,
      });
    }
    const args = [
      "crawl",
      params.url,
      "--depth",
      String(params.depth ?? 2),
      "--max-pages",
      String(params.maxPages ?? 15),
    ];
    if (params.include) args.push("--include", params.include);
    if (params.exclude) args.push("--exclude", params.exclude);
    if (params.useProxy) args.push("--proxy");
    return this.execJson<CrawlResponse>(args);
  }

  async map(url: string, limit = 100): Promise<MapResponse> {
    if (this.serverUrl) {
      return this.postHttp<MapResponse>("/v1/map", { url, limit });
    }
    return this.execJson<MapResponse>(["map", url, "--limit", String(limit)]);
  }

  async xSearch(
    query: string,
    limit = 12,
    options: { latest?: boolean; maxPages?: number } = {},
  ): Promise<XSearchResponse> {
    if (this.serverUrl) {
      return this.postHttp<XSearchResponse>("/v1/x/search", {
        query,
        limit,
        latest: options.latest ?? false,
        max_pages: options.maxPages ?? 1,
      });
    }
    const args = ["x", "search", query, "--limit", String(limit)];
    if (options.latest) args.push("--latest");
    if (options.maxPages && options.maxPages > 1) {
      args.push("--max-pages", String(options.maxPages));
    }
    return this.execJson<XSearchResponse>(args);
  }

  async xPost(target: string): Promise<{ safety_notice: string; post: XPost }> {
    if (this.serverUrl) {
      return this.postHttp<{ safety_notice: string; post: XPost }>("/v1/x/post", { target });
    }
    return this.execJson<{ safety_notice: string; post: XPost }>(["x", "post", target]);
  }

  async xTweet(target: string): Promise<{ safety_notice: string; post: XPost }> {
    return this.xPost(target);
  }

  async xThread(target: string, maxDepth = 20): Promise<XThreadResponse> {
    if (this.serverUrl) {
      return this.postHttp<XThreadResponse>("/v1/x/thread", { target, max_depth: maxDepth });
    }
    return this.execJson<XThreadResponse>([
      "x",
      "thread",
      target,
      "--max-depth",
      String(maxDepth),
    ]);
  }

  async xArticle(
    target: string,
  ): Promise<{ safety_notice: string; post: XPost; article: XArticle }> {
    if (this.serverUrl) {
      return this.postHttp<{ safety_notice: string; post: XPost; article: XArticle }>(
        "/v1/x/article",
        { target },
      );
    }
    return this.execJson<{ safety_notice: string; post: XPost; article: XArticle }>([
      "x",
      "article",
      target,
    ]);
  }

  async redditSearch(params: {
    query: string;
    subreddit?: string;
    sort?: string;
    limit?: number;
  }): Promise<RedditSearchResponse> {
    if (this.serverUrl) {
      return this.postHttp<RedditSearchResponse>("/v1/reddit/search", {
        query: params.query,
        subreddit: params.subreddit,
        sort: params.sort ?? "relevance",
        limit: params.limit ?? 12,
      });
    }
    const args = [
      "reddit",
      "search",
      params.query,
      "--sort",
      params.sort ?? "relevance",
      "--limit",
      String(params.limit ?? 12),
    ];
    if (params.subreddit) args.push("--subreddit", params.subreddit);
    return this.execJson<RedditSearchResponse>(args);
  }

  async redditSub(params: {
    subreddit: string;
    sort?: string;
    limit?: number;
  }): Promise<RedditSearchResponse> {
    if (this.serverUrl) {
      return this.postHttp<RedditSearchResponse>("/v1/reddit/sub", {
        subreddit: params.subreddit,
        sort: params.sort ?? "hot",
        limit: params.limit ?? 12,
      });
    }
    return this.execJson<RedditSearchResponse>([
      "reddit",
      "sub",
      params.subreddit,
      "--sort",
      params.sort ?? "hot",
      "--limit",
      String(params.limit ?? 12),
    ]);
  }

  async redditThread(target: string, limit = 30): Promise<RedditThreadResponse> {
    if (this.serverUrl) {
      return this.postHttp<RedditThreadResponse>("/v1/reddit/thread", { target, limit });
    }
    return this.execJson<RedditThreadResponse>([
      "reddit",
      "thread",
      target,
      "--limit",
      String(limit),
    ]);
  }

  async mediaFind(query: string, paths: string[], limit = 8, like = false, d1 = false,
    { startFrame, startMs }: { startFrame?: number; startMs?: number } = {}): Promise<LocalMediaResult> {
    const offset = [
      ...(startFrame === undefined ? [] : ["--start-frame", String(startFrame)]),
      ...(startMs === undefined ? [] : ["--start-ms", String(startMs)]),
    ];
    return this.execJson(["media", "find", ...(like ? ["--like"] : []), ...(d1 ? ["--d1"] : []), ...offset, "--limit", String(limit), "--", query, ...paths]);
  }

  async mediaSearch(
    query: string,
    platform = "ytsearch",
    limit = 8,
  ): Promise<{ safety_notice: string; items: MediaItem[] }> {
    if (this.serverUrl) {
      return this.postHttp("/v1/media/search", { query, platform, limit });
    }
    return this.execJson([
      "media",
      "search",
      query,
      "--platform",
      platform,
      "--limit",
      String(limit),
    ]);
  }

  async mediaInfo(url: string): Promise<{ safety_notice: string; item: MediaItem }> {
    return this.execJson(["media", "info", url]);
  }

  async mediaTranscript(url: string, lang = "en", query?: string): Promise<MediaTranscript> {
    if (this.serverUrl) {
      return this.postHttp<MediaTranscript>("/v1/media/transcript", {
        url,
        lang,
        ...(query ? { query } : {}),
      });
    }
    const args = ["media", "transcript", "--lang", lang];
    if (query) args.push(`--query=${query}`);
    args.push("--", url);
    return this.execJson<MediaTranscript>(args);
  }

  async download(params: {
    urlOrMagnet: string;
    outDir?: string;
    filename?: string;
    tor?: boolean;
    direct?: boolean;
    media?: boolean;
    audioOnly?: boolean;
    provider?: string;
  }): Promise<DownloadResult> {
    const args = ["download", params.urlOrMagnet];
    if (params.outDir) args.push("--out-dir", params.outDir);
    if (params.filename) args.push("--filename", params.filename);
    if (params.tor) args.push("--force-tor");
    if (params.direct) args.push("--direct");
    if (params.media) args.push("--media");
    if (params.audioOnly) args.push("--audio-only");
    if (params.provider) args.push("--provider", params.provider);
    return this.execJson<DownloadResult>(args);
  }

  async ingest(params: {
    target: string;
    query?: string;
    chunkTokens?: number;
    topChunks?: number;
    maxChars?: number;
    privateMode?: boolean;
    tor?: boolean;
    useProxy?: boolean;
  }): Promise<IngestResult> {
    if (this.serverUrl) {
      return this.postHttp<IngestResult>("/v1/ingest", {
        target: params.target,
        query: params.query,
        chunk_tokens: params.chunkTokens ?? 400,
        top_chunks: params.topChunks ?? 12,
        max_markdown_chars: params.maxChars ?? 24_000,
        private_mode: params.privateMode ?? false,
        use_tor: params.tor ?? false,
        use_proxy: params.useProxy ?? false,
      });
    }
    const args: string[] = [];
    if (params.privateMode) args.push("--private");
    if (params.tor) args.push("--tor");
    args.push(
      "ingest",
      params.target,
      "--chunk-tokens",
      String(params.chunkTokens ?? 400),
      "--top-chunks",
      String(params.topChunks ?? 12),
      "--max-chars",
      String(params.maxChars ?? 24_000),
    );
    if (params.query) args.push("--query", params.query);
    if (params.useProxy) args.push("--proxy");
    return this.execJson<IngestResult>(args);
  }

  async scan(params: {
    path?: string;
    text?: string;
    sigs?: string;
  }): Promise<ScanReport | BatchScanReport> {
    const args = ["scan"];
    if (params.path) args.push(params.path);
    if (params.text !== undefined) args.push("--text", params.text);
    if (params.sigs) args.push("--sigs", params.sigs);
    return this.execJson<ScanReport | BatchScanReport>(args);
  }

  async decide(params: {
    state?: string | Record<string, unknown>;
    images?: string[];
    files?: string[];
    questions: Record<string, unknown>;
  }): Promise<DecisionResponse> {
    const args = ["decide", "--questions-json", JSON.stringify(params.questions)];
    if (params.state !== undefined) {
      args.push(
        "--state",
        typeof params.state === "string" ? params.state : JSON.stringify(params.state),
      );
    }
    for (const img of params.images ?? []) args.push("--image", img);
    for (const f of params.files ?? []) args.push("--file", f);
    return this.execJson<DecisionResponse>(args);
  }

  async debridResolve(input: string, provider?: string): Promise<DebridResolution> {
    if (this.serverUrl) {
      return this.postHttp<DebridResolution>("/v1/debrid/resolve", { input, provider });
    }
    const args = ["debrid", "resolve", input];
    if (provider) args.push("--provider", provider);
    return this.execJson<DebridResolution>(args);
  }

  async sourceManage(params: {
    action: "add" | "list" | "remove" | "test";
    name?: string;
    url?: string;
    kind?: "auto" | "html" | "json" | "opds" | "rss" | "feed";
    category?: string;
    presets?: string[];
    itemSelector?: string;
    titleSelector?: string;
    linkSelector?: string;
    snippetSelector?: string;
    useBrowser?: boolean;
    query?: string;
    limit?: number;
  }): Promise<Record<string, unknown>> {
    if (params.action === "list") {
      return this.execJson<Record<string, unknown>>(["source", "list"]);
    }
    if (params.action === "remove") {
      return this.execJson<Record<string, unknown>>(["source", "remove", params.name ?? ""]);
    }
    if (params.action === "test") {
      const args = ["source", "test", params.name ?? ""];
      if (params.query) args.push("--query", params.query);
      if (params.limit) args.push("--limit", String(params.limit));
      return this.execJson<Record<string, unknown>>(args);
    }
    const args = ["source", "add", params.name ?? "", "--url", params.url ?? ""];
    if (params.kind) args.push("--kind", params.kind);
    if (params.category) args.push("--category", params.category);
    if (params.presets?.length) args.push("--preset", params.presets.join(","));
    if (params.itemSelector) args.push("--item-selector", params.itemSelector);
    if (params.titleSelector) args.push("--title-selector", params.titleSelector);
    if (params.linkSelector) args.push("--link-selector", params.linkSelector);
    if (params.snippetSelector) args.push("--snippet-selector", params.snippetSelector);
    if (params.useBrowser) args.push("--browser");
    return this.execJson<Record<string, unknown>>(args);
  }

  async ocr(params: {
    target: string;
    mode?: "transcribe" | "grounding" | "table" | "formula";
    maxPages?: number;
    jsonSchema?: string;
    useProxy?: boolean;
    privateMode?: boolean;
    tor?: boolean;
  }): Promise<Record<string, unknown>> {
    const args: string[] = [];
    if (params.privateMode) args.push("--private");
    if (params.tor) args.push("--tor");
    args.push("ocr", params.target);
    if (params.mode) args.push("--mode", params.mode);
    if (params.maxPages) args.push("--max-pages", String(params.maxPages));
    if (params.jsonSchema) args.push("--json-schema", params.jsonSchema);
    if (params.useProxy) args.push("--proxy");
    return this.execJson<Record<string, unknown>>(args);
  }

  async vectorIndex(params: {
    target: string;
    collection?: string;
    chunkTokens?: number;
    useProxy?: boolean;
    privateMode?: boolean;
    tor?: boolean;
  }): Promise<Record<string, unknown>> {
    const args: string[] = [];
    if (params.privateMode) args.push("--private");
    if (params.tor) args.push("--tor");
    args.push("index", params.target);
    if (params.collection) args.push("--collection", params.collection);
    if (params.chunkTokens) args.push("--chunk-tokens", String(params.chunkTokens));
    if (params.useProxy) args.push("--proxy");
    return this.execJson<Record<string, unknown>>(args);
  }

  async vectorRecall(params: {
    query: string;
    collection?: string;
    sourceFilter?: string;
    limit?: number;
  }): Promise<Record<string, unknown>> {
    const args = ["recall", params.query, "--limit", String(params.limit ?? 8)];
    if (params.collection) args.push("--collection", params.collection);
    if (params.sourceFilter) args.push("--source-filter", params.sourceFilter);
    return this.execJson<Record<string, unknown>>(args);
  }

  async doctor(): Promise<DoctorReport> {
    return this.execJson<DoctorReport>(["doctor"]);
  }
}
