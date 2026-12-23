import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream, lstatSync } from "node:fs";
import { lstat, mkdtemp, readFile, readdir, rm } from "node:fs/promises";
import { basename, isAbsolute, join } from "node:path";
import { z } from "zod";
import { UNTRUSTED_DATA_NOTICE } from "./types.js";

const id = z.string().regex(/^[a-zA-Z0-9_]{1,48}$/);
const file = z.string().refine(path => isAbsolute(path) && lstatSync(path).isFile());
const library = z.record(id, z.union([
  z.object({ kind: z.literal("scan"), path: file,
    lang: z.string().max(64).regex(/^[a-zA-Z0-9_]+(?:\+[a-zA-Z0-9_]+)*$/).optional() }).strict(),
  z.object({ kind: z.enum(["video", "audio"]), path: file, index: file }).strict(),
]));
const position = z.number().int().min(0).max(1000);
const time = z.number().int().min(0).max(Number.MAX_SAFE_INTEGER);
const digest = z.string().regex(/^[0-9a-f]{64}$/);
const exportFields = {
  resource: id.describe("Approved export ID"),
  format: z.enum(["ocr", "image", "table", "clip"], { errorMap: () => ({ message: "Unknown format" }) }),
  page: z.number().int().min(1).max(1_000_000).optional(),
  pages: z.number().int().min(1).max(6).optional(),
  box: z.tuple([position, position, position, position]).optional().describe("Left, top, right, bottom in thousandths of a page"),
  start_ms: time.optional(), end_ms: time.optional(),
};
export const exportRequest = z.object(exportFields).strict();
export type ExportRequest = z.infer<typeof exportRequest>;

export function exportConfig(binary: string, env: NodeJS.ProcessEnv) {
  // lstat follows a trailing slash. join collapses ".." before resolving symlink ancestors.
  const dir = env.LSS_EXPORT_DIR?.replace(/\/+$/, ""), raw = env.LSS_EXPORT_LIBRARY;
  if (dir?.split("/").some(part => part === "." || part === "..")) return;
  if (!process.getuid || !dir || !isAbsolute(dir) || !raw || raw.length > 65536) return;
  try {
    const root = lstatSync(dir);
    if (!root.isDirectory() || root.uid !== process.getuid() || root.mode & 0o077) return;
    file.parse(binary);
    const records = library.parse(JSON.parse(raw));
    if (Object.keys(records).length) return { dir, records };
  } catch { /* Invalid configuration grants nothing. */ }
}

function run(binary: string, env: NodeJS.ProcessEnv, args: string[], timeout: number) {
  const childEnv: NodeJS.ProcessEnv = {};
  for (const key of ["PATH", "LANG", "HOME", "TMPDIR", "LSS_LOCAL_PYTHON", "LSS_MEDIA_PYTHON"]) {
    if (env[key]) childEnv[key] = env[key];
  }
  return new Promise<unknown>((resolve, reject) => {
    const child = spawn(binary, ["--json", "local", ...args], {
      detached: true, env: childEnv, stdio: ["ignore", "pipe", "ignore"],
    });
    let failed = false;
    const stop = () => {
      failed = true;
      // Local media decoders can outlive the interpreter. Signal its isolated Unix group.
      try { if (child.pid) process.kill(-child.pid, "SIGKILL"); } catch { /* Already gone. */ }
    };
    const timer = setTimeout(stop, Math.max(1, Math.min(timeout, 310000)));
    let bytes = 0;
    const chunks: Buffer[] = [];
    child.stdout.on("data", (part: Buffer) => {
      bytes += part.length;
      if (bytes > 4096) stop();
      else chunks.push(part);
    });
    child.stdout.on("error", stop);
    child.on("error", () => { failed = true; });
    child.on("exit", code => { if (code !== 0) stop(); });
    child.on("close", code => {
      clearTimeout(timer);
      if (failed || code !== 0) return reject();
      try { resolve(JSON.parse(Buffer.concat(chunks).toString("utf8"))); } catch { reject(); }
    });
  });
}

let busy = false;
export async function localExport(binary: string, env: NodeJS.ProcessEnv, timeout: number, input: ExportRequest) {
  if (busy) throw Error("Local export busy");
  busy = true;
  let folder: string | undefined;
  try {
    const config = exportConfig(binary, env);
    const { resource, format, page, pages, box, start_ms, end_ms } = exportRequest.parse(input);
    if (!config || !Object.hasOwn(config.records, resource)) throw Error();
    const row = config.records[resource]!;
    if ((await readdir(config.dir)).filter(n => n.startsWith("export-")).length >= 32) throw Error();
    folder = await mkdtemp(join(config.dir, "export-"));
    const root = folder;
    const files = [];
    let total = 0;
    const verify = async (name: string, expected?: string) => {
      const path = join(root, name);
      const info = await lstat(path);
      total += info.size;
      if (!info.isFile() || total > 512 * 1024 * 1024) throw Error();
      const hash = createHash("sha256");
      for await (const data of createReadStream(path)) hash.update(data);
      const sha256 = hash.digest("hex");
      if (expected !== undefined && expected !== sha256) throw Error();
      return { filename: basename(root) + "/" + name, bytes: info.size, sha256 };
    };
    let source_sha256: string;
    let details;
    if (format === "clip") {
      if (row.kind === "scan" || page || pages || box || start_ms === undefined || end_ms === undefined ||
          end_ms <= start_ms || end_ms - start_ms > 120000) throw Error();
      const name = row.kind === "audio" ? "clip.wav" : "clip.mp4";
      const data = await run(binary, env, ["events", "extract", row.index, row.path,
        String(start_ms), String(end_ms), join(root, name)], timeout);
      const clip = z.object({ source_sha256: digest, clip_sha256: digest, start_ms: z.literal(start_ms),
        end_ms: z.literal(end_ms), sound: z.literal(row.kind === "audio") }).parse(data);
      source_sha256 = clip.source_sha256;
      files.push(await verify(name, clip.clip_sha256));
      details = { start_ms, end_ms, sound: clip.sound };
    } else {
      const first = page ?? 1, count = pages ?? 1;
      if (row.kind !== "scan" || start_ms !== undefined || end_ms !== undefined ||
          (format === "table" && count !== 1) || (box && (box[0] >= box[2] || box[1] >= box[3]))) throw Error();
      const dest = join(root, "pages");
      const data = await run(binary, env, ["capture", row.path, dest, "--page", String(first), "--pages", String(count),
        ...(box ? ["--box", ...box.map(String)] : []), ...(format === "image" ? [] : ["--" + format, "--lang", row.lang ?? "eng"])], timeout);
      const result = z.object({ pages: z.literal(count), empty_ocr_pages: z.array(z.number().int()).max(count),
        empty_table_ocr: z.boolean(), cells: z.number().int().min(0).max(150).nullable() }).parse(data);
      const proof = join(dest, "provenance.json");
      const info = await lstat(proof);
      if (!(await lstat(dest)).isDirectory() || !info.isFile() || info.size > 65536) throw Error();
      const manifest = z.object({ source_sha256: digest, outputs: z.record(digest) }).parse(JSON.parse(await readFile(proof, "utf8")));
      source_sha256 = manifest.source_sha256;
      const names = format === "ocr" ? ["searchable.pdf", "reading.txt", "transcript.txt"]
        : format === "table" ? ["cells.csv", "cells.json"] : [];
      for (let i = first; i < first + count; i++) {
        for (const ext of format === "ocr" ? ["png", "tsv", "txt", "pdf"] : ["png"]) names.push("page-" + i + "." + ext);
      }
      for (const name of names) files.push(await verify("pages/" + name, digest.parse(manifest.outputs[name])));
      files.push(await verify("pages/provenance.json"));
      details = { page: first, box_1000: box, ...result };
    }
    if (!files[0]?.bytes) throw Error();
    return { untrusted_source: true, safety_notice: UNTRUSTED_DATA_NOTICE, source_sha256,
      filename: files[0].filename, files, ...details };
  } catch {
    if (folder) await rm(folder, { recursive: true, force: true }).catch(() => undefined);
    throw Error("Local export failed. Check the approved input, range, runtime and output capacity.");
  } finally {
    busy = false;
  }
}
