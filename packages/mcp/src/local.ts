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
  operation: z.enum(["events", "book", "csv", "stl", "python", ...math.options], {
    // MCP reports schema errors before the local handler can redact them.
    errorMap: () => ({ message: "Unknown local operation" }),
  }),
  query: text.optional().describe("Scene or sound, picture ID, column name or expression. Omit for STL and Python."),
};
export type LocalRequest = z.infer<typeof request>;
const request = z.object(localFields).strict();
const library = z.record(id, z.union([
  z.object({ kind: z.literal("math") }).strict(),
  z.object({ kind: z.enum(["events", "book", "picture", "csv", "stl", "python"]), path: z.string() }).strict(),
]));

export function localLibrary(env: NodeJS.ProcessEnv) {
  if (process.platform === "win32" || !env.LSS_LOCAL_LIBRARY || env.LSS_LOCAL_LIBRARY.length > cap) return;
  try {
    const records = library.parse(JSON.parse(env.LSS_LOCAL_LIBRARY));
    if (Object.keys(records).length) return records;
  } catch { /* A malformed allowlist enables nothing. */ }
}

function argsFor(records: z.infer<typeof library>, input: LocalRequest) {
  const { operation, resource, query } = request.parse(input);
  const file = (name: string, kind: string) => {
    const row = Object.hasOwn(records, name) && records[name];
    if (!row || row.kind !== kind || !("path" in row) || !isAbsolute(row.path) ||
        !lstatSync(row.path).isFile()) throw Error();
    return row.path;
  };
  switch (operation) {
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
    const args = argsFor(records, input);
    const childEnv: NodeJS.ProcessEnv = {};
    for (const key of ["PATH", "HOME", "LANG", "TMPDIR", "LSS_LOCAL_PYTHON", "LSS_MEDIA_PYTHON", "LSS_MODEL_DIR"]) {
      if (env[key]) childEnv[key] = env[key];
    }
    const result = await new Promise<unknown>((resolve, reject) => {
      execFile(binary, ["--json", "local", ...args], {
        env: childEnv, encoding: "buffer", maxBuffer: cap, killSignal: "SIGKILL",
        timeout: Number.isFinite(timeout) ? Math.max(1, Math.min(30000, Math.floor(timeout))) : 30000,
      }, (err, stdout) => {
        if (err) return reject();
        try { resolve(JSON.parse(stdout.toString("utf8"))); } catch { reject(); }
      });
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
