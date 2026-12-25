import { execFile } from "node:child_process";
import { lstatSync } from "node:fs";
import { isAbsolute } from "node:path";
import { z } from "zod";

import { UNTRUSTED_DATA_NOTICE, wrapUntrustedPayload } from "./types.js";

const cap = 65536;
const id = z.string().regex(/^[A-Za-z0-9_]{1,48}$/);
// CSV headers and picture IDs are exact keys. Validate without rewriting them.
const terms = z.string().max(512).regex(/^[^\x00-\x1f]+$/).regex(/\S/);
const text = terms.regex(/^\s*[^-\s]/);
const math = z.enum(["diff", "factor", "integrate", "series"]);
const point = z.object({
  latitude: z.number().min(-90).max(90), longitude: z.number().min(-180).max(180),
});
const center = point.extend({
  radius_km: z.number().min(0).max(20100), limit: z.number().int().min(1).max(20).optional(),
  sort: z.enum(["distance", "name"], { errorMap: () => ({ message: "Invalid sort" }) }).optional(),
}).strict("Unknown location field");
const batch = z.array(center).min(2).max(8)
  .refine(rows => rows.reduce((sum, row) => sum + (row.limit ?? 5), 0) <= 40, "Too many place results");
export const localFields = {
  resource: id.describe("An ID from your operator's local library"),
  operation: z.enum(["events", "book", "csv", "stl", "python", "places", "route", "trail", "traces", ...math.options], {
    // MCP reports schema errors before the local handler can redact them.
    errorMap: () => ({ message: "Unknown local operation" }),
  }),
  query: terms.optional().describe("Scene or sound, picture ID, column, expression, place words or trace terms."),
  trace: z.object({
    session: z.string().max(64).optional(), tool: z.string().max(64).optional(),
    role: z.enum(["user", "assistant", "tool", "experiment"], { errorMap: () => ({ message: "Invalid role" }) }).optional(),
    status: z.enum(["success", "failure", "skipped"], { errorMap: () => ({ message: "Invalid status" }) }).optional(),
    phrase: z.boolean().optional(), limit: z.number().int().min(1).max(20).optional(),
  }).strict("Unknown trace field").optional().describe("For traces only. Provide query or exact filters. Search reviewed session summaries."),
  near: z.union([center, batch]).optional().describe(
    "One center for trail. For places use one or 2 to 8 centers in decimal degrees. Up to 40 total hits, default 5 per center."),
  trip: z.object({
    stops: z.array(z.object({
      latitude: z.number().min(-90).max(90), longitude: z.number().min(-180).max(180),
    }).strict("Unknown stop field")).min(2).max(8),
    by: z.enum(["distance", "time"], { errorMap: () => ({ message: "Invalid route cost" }) }).optional(),
    snap_m: z.number().min(0).max(1000).optional(), optimize: z.boolean().optional(),
    path_start: z.number().int().min(0).max(1750000).optional().describe("Use next_start to continue the same route."),
  }).strict("Unknown trip field").optional().describe(
    "Route only. Use a roads ID and 2 to 8 GPS stops. Default shortest distance, 100 m snap. Optimize reorders middle stops."),
};
export type LocalRequest = z.infer<typeof request>;
const request = z.object(localFields).strict();
const library = z.record(id, z.union([
  z.object({ kind: z.literal("math") }).strict(),
  z.object({ kind: z.enum(["events", "book", "picture", "csv", "stl", "python", "places", "roads", "trails", "traces"]), path: z.string() }).strict(),
]));

export function localLibrary(env: NodeJS.ProcessEnv) {
  if (process.platform === "win32" || !env.LSS_LOCAL_LIBRARY || env.LSS_LOCAL_LIBRARY.length > cap) return;
  try {
    const records = library.parse(JSON.parse(env.LSS_LOCAL_LIBRARY));
    if (Object.keys(records).length) return records;
  } catch { /* A malformed allowlist enables nothing. */ }
}

function argsFor(records: z.infer<typeof library>, input: LocalRequest) {
  const { operation, resource, query, near } = input;
  if (operation !== "traces") {
    if (input.trace !== undefined) throw Error();
    if (query !== undefined) text.parse(query);
  }
  if ((operation === "places" || operation === "trail") !== (near !== undefined)) throw Error();
  if ((operation === "route") !== (input.trip !== undefined)) throw Error();
  const file = (name: string, kind: string) => {
    const row = Object.hasOwn(records, name) && records[name];
    if (!row || row.kind !== kind || !("path" in row) || !isAbsolute(row.path) ||
        !lstatSync(row.path).isFile()) throw Error();
    return row.path;
  };
  switch (operation) {
    case "traces": return ["traces", "find", file(resource, operation)];
    case "route":
      if (query !== undefined) throw Error();
      return ["places", "route", file(resource, "roads")];
    case "places": return ["places", Array.isArray(near) ? "stream" : "find", file(resource, operation)];
    case "trail":
      if (Array.isArray(near)) throw Error();
      return ["places", "trail", file(resource, "trails")];
    case "book": return ["book", "--db", file(resource, "book"), "find", file(id.parse(query), "picture")];
    case "events": return ["events", "find", file(resource, operation), text.parse(query).trim()];
    case "csv": return ["inspect", operation, file(resource, operation), text.parse(query)];
    case "python": case "stl":
      if (query !== undefined) throw Error();
      return ["inspect", operation, file(resource, operation)];
    default:
      if (!Object.hasOwn(records, resource) || records[resource]?.kind !== "math") throw Error();
      return ["math", operation, text.parse(query).trim()];
  }
}

const group = z.object({
  safety_notice: z.string().min(1), more: z.boolean(),
  hits: z.array(point.extend({
    line: z.number().int().min(2), name: z.string().min(1), kind: z.string(), region: z.string(),
    distance_km: z.number().finite().nonnegative(),
  }).strict()),
}).strict();

function decode(stdout: Buffer, near: LocalRequest["near"]) {
  const body = new TextDecoder("utf-8", { fatal: true }).decode(stdout);
  if (!Array.isArray(near)) return JSON.parse(body);
  const lines = body.split("\n");
  if (lines.pop() !== "" || lines.length !== near.length) throw Error();
  const groups = near.map((center, i) => {
    const row = group.parse(JSON.parse(lines[i]!));
    const limit = center.limit ?? 5;
    if (row.hits.length > limit || (row.more && row.hits.length !== limit)) throw Error();
    return row;
  });
  return { groups };
}

// Keep concurrent native decoders bounded even across several SDK clients.
let active = 0;
export async function localFind(binary: string, env: NodeJS.ProcessEnv, timeout: number, input: LocalRequest) {
  if (active >= 2) throw Error("Local search busy");
  active++;
  try {
    const records = localLibrary(env);
    if (!records) throw Error();
    const parsed = request.parse(input);
    const args = argsFor(records, parsed);
    const { near, query } = parsed;
    const encode = (c: z.infer<typeof center>) => JSON.stringify({ ...c, query });
    const stdin = parsed.operation === "traces" ? JSON.stringify({ ...parsed.trace, query })
      : parsed.trip ? JSON.stringify(parsed.trip)
      : Array.isArray(near) ? near.map(encode).join("\n") + "\n" : near && encode(near);
    const childEnv: NodeJS.ProcessEnv = {};
    for (const key of ["PATH", "HOME", "LANG", "TMPDIR", "LSS_LOCAL_PYTHON", "LSS_MEDIA_PYTHON", "LSS_MODEL_DIR"]) {
      if (env[key]) childEnv[key] = env[key];
    }
    const result = await new Promise<unknown>((resolve, reject) => {
      let inputFailed = false;
      const child = execFile(binary, ["--json", "local", ...args], {
        env: childEnv, encoding: "buffer", maxBuffer: cap, killSignal: "SIGKILL",
        timeout: Number.isFinite(timeout) ? Math.max(1, Math.min(30000, Math.floor(timeout))) : 30000,
      }, (err, stdout) => {
        if (err || inputFailed) return reject();
        try { resolve(decode(stdout, near)); } catch { reject(); }
      });
      if (stdin) {
        // Hold the concurrency slot until the child closes, even after a broken pipe.
        child.stdin!.on("error", () => { inputFailed = true; child.kill("SIGKILL"); });
        child.stdin!.end(stdin);
      }
    });
    if (!result || typeof result !== "object" || "error" in result) throw Error();
    const payload = { untrusted_source: true, safety_notice: UNTRUSTED_DATA_NOTICE, result };
    const text = wrapUntrustedPayload("local", payload);
    if (Buffer.byteLength(JSON.stringify({ content: [{ type: "text", text }] })) > cap) throw Error();
    return payload;
  } catch {
    throw Error("Local search failed. Check the resource, query and optional runtime.");
  } finally {
    active--;
  }
}
