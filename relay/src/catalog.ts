import { Buffer } from "node:buffer";
import { createHash } from "node:crypto";
import { isFingerprint } from "./device";

const MiB = 1024 * 1024;
const now = () => Math.floor(Date.now() / 1000);
const label = (s: unknown) => typeof s === "string" && s.length > 0 && s.length <= 160 && s === s.trim() &&
  !/[|\p{Cc}\p{Cs}\p{Cf}\p{Zl}\p{Zp}]/u.test(s);
export const validSignature = (s: unknown): s is string => typeof s === "string" && /^[a-zA-Z0-9+/]{85}[AQgw]==$/.test(s);
export const appVersion = (s: unknown) => typeof s === "string" && /^[a-zA-Z0-9][a-zA-Z0-9._+-]{0,47}$/.test(s);
export const appId = (sha256: string) => "app-" + sha256.toLowerCase();
export const uploadPath = /^jobs\/catalog\/([A-F0-9]{64})\/(0|[1-9][0-9]{0,2})$/;

type Entry = {
  id: string; name: string; version: string; kind: string; source: string; wingetId: string; publisher: string;
  publisherSha256: string; sha256: string; size: number; signature: string;
};
type RecordRow = { body: string; actor: string; ready: number };
export type CatalogCommand = { op: "list" } | { op: "start"; entry: Entry } |
  { op: "part"; id: string; part: number; data: ArrayBuffer } | { op: "commit" | "remove"; id: string };

function message(e: Entry) {
  return ["RemoteDebugger.Catalog.v1", e.id, e.name, e.version, e.kind, e.source, e.wingetId,
    e.publisher, e.publisherSha256, e.sha256, e.size].join("|");
}

export async function catalogCommand(key: string, body: Record<string, unknown>, verify: (s: string, m: string) => Promise<boolean>):
    Promise<CatalogCommand | number> {
  if (key === "jobs/catalog") return { op: "list" };
  const n = Object.keys(body).length;
  if (key === "jobs/catalog/start") {
    const e = body as Entry;
    if (n !== 11 || !isFingerprint(e.sha256) || e.id !== appId(e.sha256) || !isFingerprint(e.publisherSha256) ||
        !label(e.name) || !label(e.publisher) || !appVersion(e.version) || !validSignature(e.signature) ||
        !["inno", "msi", "msix", "nsis"].includes(e.kind) || !Number.isSafeInteger(e.size) || e.size < 1 || e.size > 512 * MiB ||
        !(e.source === "file" && e.wingetId === "" || e.source === "winget" && typeof e.wingetId === "string" &&
          /^[a-zA-Z0-9][a-zA-Z0-9._+-]{0,127}$/.test(e.wingetId))) return 400;
    return await verify(e.signature, message(e)) ? { op: "start", entry: e } : 403;
  }
  const part = uploadPath.exec(key);
  if (part) {
    if (n !== 1 || typeof body.data !== "string" || !body.data || body.data.length > 4 * Math.ceil(MiB / 3)) return 400;
    const bytes = Buffer.from(body.data, "base64");
    if (bytes.length > MiB || bytes.toString("base64") !== body.data) return 400;
    return { op: "part", id: appId(part[1]), part: Number(part[2]), data: new Uint8Array(bytes).buffer };
  }
  if (n !== 1 || typeof body.id !== "string" || !/^app-[a-f0-9]{64}$/.test(body.id)) return 400;
  if (key === "jobs/catalog/commit") return { op: "commit", id: body.id };
  return key === "jobs/catalog/remove" ? { op: "remove", id: body.id } : 404;
}

export class SoftwareCatalog {
  constructor(private readonly sql: SqlStorage) {}

  initialize() {
    this.sql.exec("CREATE TABLE IF NOT EXISTS software_catalog (id TEXT PRIMARY KEY, actor TEXT, body TEXT, size INTEGER, ready INTEGER, touched INTEGER) WITHOUT ROWID");
    this.sql.exec("CREATE TABLE IF NOT EXISTS software_parts (id TEXT REFERENCES software_catalog(id) ON DELETE CASCADE, part INTEGER, data BLOB, PRIMARY KEY(id,part)) WITHOUT ROWID");
  }

  revoke(actor: string) {
    this.sql.exec("DELETE FROM software_catalog WHERE ready=0 AND actor=?", actor);
  }

  lookup(id: string, version: string, hash: string): Entry | null {
    const row = this.sql.exec<{ body: string }>("SELECT body FROM software_catalog WHERE id=? AND ready=1", id).toArray()[0];
    if (!row) return null;
    const entry: Entry = JSON.parse(row.body);
    return entry.sha256 === hash && entry.version === version ? entry : null;
  }

  part(id: string, index: number) {
    return this.sql.exec<{ data: ArrayBuffer }>("SELECT data FROM software_parts WHERE id=? AND part=?", id, index).toArray()[0]?.data;
  }

  run(actor: string, cmd: CatalogCommand) {
    this.sql.exec("DELETE FROM software_catalog WHERE ready=0 AND touched<=?", now() - 86400);
    if (cmd.op === "list") return this.sql.exec<{ body: string }>("SELECT body FROM software_catalog WHERE ready=1 ORDER BY touched DESC,id")
      .toArray().map(row => JSON.parse(row.body) as Entry);
    const id = cmd.op === "start" ? cmd.entry.id : cmd.id;
    if (cmd.op === "remove") {
      this.sql.exec("DELETE FROM software_catalog WHERE id=?", id);
      return 204;
    }
    const row = this.sql.exec<RecordRow>("SELECT actor,body,ready FROM software_catalog WHERE id=?", id).toArray()[0];
    if (row && !row.ready && row.actor !== actor) return 403;
    if (cmd.op === "start") {
      const e = cmd.entry;
      // A retry can carry a fresh valid signature over precisely the same catalog metadata.
      if (row) return message(JSON.parse(row.body)) === message(e) ? 204 : 409;
      const used = this.sql.exec<{ n: number; bytes: number }>("SELECT count(*) n,coalesce(sum(size),0) bytes FROM software_catalog").one();
      // Reserve the entire upload up front, leaving space for the directory and support jobs.
      if (used.n >= 128 || used.bytes + e.size > 768 * MiB || this.sql.databaseSize > 900_000_000) return 507;
      this.sql.exec("INSERT INTO software_catalog VALUES (?,?,?,?,0,?)", id, actor, JSON.stringify(e), e.size, now());
      return 204;
    }
    if (!row) return 404;
    const e: Entry = JSON.parse(row.body);
    if (cmd.op === "part") {
      if (cmd.data.byteLength !== Math.min(MiB, e.size - cmd.part * MiB)) return 400;
      if (row.ready) return this.sql.exec("SELECT 1 FROM software_parts WHERE id=? AND part=? AND data=?", id, cmd.part, cmd.data).toArray().length ? 204 : 409;
      this.sql.exec("INSERT OR REPLACE INTO software_parts VALUES (?,?,?)", id, cmd.part, cmd.data);
      this.sql.exec("UPDATE software_catalog SET touched=? WHERE id=?", now(), id);
      return 204;
    }
    if (row.ready) return 204;
    // Iterate in primary-key order. Never materialize the whole installer inside the Worker.
    const hash = createHash("sha256");
    let size = 0;
    for (const piece of this.sql.exec<{ part: number; data: ArrayBuffer }>("SELECT part,data FROM software_parts WHERE id=? ORDER BY part", id)) {
      if (piece.part * MiB !== size) return 409;
      hash.update(new Uint8Array(piece.data));
      size += piece.data.byteLength;
    }
    if (size !== e.size) return 409;
    if (hash.digest("hex").toUpperCase() !== e.sha256) return 422;
    this.sql.exec("UPDATE software_catalog SET ready=1,touched=? WHERE id=?", now(), id);
    return 204;
  }
}
