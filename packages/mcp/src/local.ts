import { execFile } from "node:child_process";
import { lstatSync } from "node:fs";
import { isAbsolute } from "node:path";
import { z } from "zod";

import { UNTRUSTED_DATA_NOTICE, wrapUntrustedPayload } from "./types.js";

const cap = 65536;
const id = z.string().regex(/^[A-Za-z0-9_]{1,48}$/);
// CSV headers and picture IDs are exact keys. Validate without rewriting them.
const text = z.string().max(512).regex(/^[^\x00-\x1f]+$/).regex(/^\s*[^-\s]/);
const math = z.enum(["diff", "factor", "integrate", "series"]);
export const localFields = {
  resource: id.describe("An ID from your operator's local library"),
  operation: z.enum(["events", "book", "csv", "stl", "python", "places", "route", ...math.options], {
    // MCP reports schema errors before the local handler can redact them.
    errorMap: () => ({ message: "Unknown local operation" }),
  }),
  query: text.optional().describe("Scene or sound, picture ID, column, expression or optional place words."),
  near: z.object({
    latitude: z.number().min(-90).max(90), longitude: z.number().min(-180).max(180),
    radius_km: z.number().min(0).max(20100), limit: z.number().int().min(1).max(20).optional(),
    sort: z.enum(["distance", "name"], { errorMap: () => ({ message: "Invalid sort" }) }).optional(),
  }).strict("Unknown location field").optional().describe("Required only for places. Decimal degrees, nearest first."),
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
  z.object({ kind: z.enum(["events", "book", "picture", "csv", "stl", "python", "places", "roads"]), path: z.string() }).strict(),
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
  if ((operation === "places") !== (near !== undefined)) throw Error();
  if ((operation === "route") !== (input.trip !== undefined)) throw Error();
  const file = (name: string, kind: string) => {
    const row = Object.hasOwn(records, name) && records[name];
    if (!row || row.kind !== kind || !("path" in row) || !isAbsolute(row.path) ||
        !lstatSync(row.path).isFile()) throw Error();
    return row.path;
  };
  switch (operation) {
    case "route":
      if (query !== undefined) throw Error();
      return ["places", "route", file(resource, "roads")];
    case "places": return ["places", "find", file(resource, operation)];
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
    const childEnv: NodeJS.ProcessEnv = {};
    for (const key of ["PATH", "HOME", "LANG", "TMPDIR", "LSS_LOCAL_PYTHON", "LSS_MEDIA_PYTHON", "LSS_MODEL_DIR"]) {
      if (env[key]) childEnv[key] = env[key];
    }
    const result = await new Promise<unknown>((resolve, reject) => {
      const child = execFile(binary, ["--json", "local", ...args], {
        env: childEnv, encoding: "buffer", maxBuffer: cap, killSignal: "SIGKILL",
        timeout: Number.isFinite(timeout) ? Math.max(1, Math.min(30000, Math.floor(timeout))) : 30000,
      }, (err, stdout) => {
        if (err) return reject();
        try { resolve(JSON.parse(stdout.toString("utf8"))); } catch { reject(); }
      });
      if (parsed.near || parsed.trip) {
        child.stdin!.on("error", reject);
        child.stdin!.end(JSON.stringify(parsed.trip ?? { ...parsed.near, query: parsed.query }));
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
