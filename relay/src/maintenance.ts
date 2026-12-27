import { timingSafeEqual } from "node:crypto";
import { deviceProof, isFingerprint } from "./device";
import { readBody } from "./pairing";
import { SoftwareCatalog, appId, appVersion, catalogCommand, uploadPath, validSignature, type CatalogCommand } from "./catalog";

export const releaseVersion = (s: unknown) => typeof s === "string" && /^(?:0|[1-9]\d{0,4})(?:\.(?:0|[1-9]\d{0,4})){2}$/.test(s);
const validId = (s: unknown): s is string => typeof s === "string" && /^[a-f0-9]{32}$/.test(s);
const now = () => Math.floor(Date.now() / 1000);
const bytes = (s: string) => new TextEncoder().encode(s);
const headers = { "Cache-Control": "no-store" };
const reply = (status: number) => new Response(null, { status, headers });

type Order = {
  id: string; actor: string; target: string; operation: "repair" | "rollback" | "install"; packageId: string;
  version: string; sha256: string; account: string; issued: number; expires: number; signature: string;
};
type Report = { id: string; state: string; detail: string };
type Presence = { account: string; accountName: string };
export type AdminAction = { action: "catalog"; request: CatalogCommand } | { action: "submit"; order: Order } | { action: "cancel"; id: string } | { action: "status" | "latest" | "software" };
export type UpdaterAction = { action: "poll" } | { action: "report"; report: Report } | { action: "presence"; presence: Presence };
type Auth = {
  authorize(raw: string): Promise<number>; actor(): string;
  verify(signature: string, message: string): Promise<boolean>;
};

function validOrder(order: Order) {
  const { id, actor, target, operation, packageId, version, sha256, account, issued, expires, signature } = order;
  return Object.keys(order).length === 11 && validId(id) && isFingerprint(actor) && isFingerprint(target) &&
    isFingerprint(sha256) && validSignature(signature) &&
    Number.isSafeInteger(issued) && issued <= now() + 120 && Number.isSafeInteger(expires) &&
    expires > Math.max(issued, now()) && expires <= issued + 7 * 86400 &&
    (operation === "install" ? isFingerprint(account) && (packageId === "solitaire-collection" ?
        releaseVersion(version) : packageId === appId(sha256) && appVersion(version)) :
      (operation === "repair" || operation === "rollback") && packageId === "remote-debugger" && releaseVersion(version) && account === "-");
}

export async function maintenanceRequest(request: Request, key: string, directory: DurableObjectStub<import("./index").ClientDirectory>,
    assets: Fetcher, auth: Auth): Promise<Response> {
  const url = new URL(request.url);
  if (url.protocol !== "https:") return reply(403);
  const chunk = /^jobs\/package\/([a-f0-9]{32})\/((?:0|[1-9][0-9]{0,2})\.bin|manifest\.json)$/.exec(key);
  const index = chunk && chunk[2] !== "manifest.json" ? parseInt(chunk[2], 10) : null;
  const upload = uploadPath.exec(key);
  if ((index !== null && index >= 512) || (upload && Number(upload[2]) >= 512)) return reply(404);
  const post = !!upload || ["jobs", "jobs/cancel", "jobs/report", "jobs/presence",
    "jobs/catalog/start", "jobs/catalog/commit", "jobs/catalog/remove"].includes(key);
  if (!post && !chunk && !["jobs/status", "jobs/poll", "jobs/latest.json", "jobs/software.json", "jobs/catalog"].includes(key)) return reply(404);
  if (request.method !== (post ? "POST" : "GET")) return reply(405);
  const file = async (path: string, mime: string) => {
    const asset = await assets.fetch(new Request(new URL(path, url), { redirect: "manual" }));
    return asset.status === 200 && asset.body ? new Response(asset.body, { headers: { ...headers, "Content-Type": mime } }) : reply(404);
  };
  if (chunk) {
    // The non-elevated worker receives only the short-lived order, never the machine credential.
    const signature = request.headers.get("X-Software-Order");
    if (!validSignature(signature)) return reply(401);
    const data = await directory.softwarePackage(chunk[1], signature, index);
    if (data === null) return reply(403);
    if (typeof data === "number") return reply(data);
    if (typeof data === "string")
      return file("/software/" + data + "/" + chunk[2], index === null ? "application/json" : "application/octet-stream");
    if (data instanceof ArrayBuffer) return new Response(data, { headers: { ...headers, "Content-Type": "application/octet-stream" } });
    return Response.json(data, { headers });
  }
  // Avoid allocating an upload buffer for obviously unauthenticated traffic.
  if (upload && !request.headers.has("X-Device-Signature")) return reply(401);
  if (upload && !request.headers.has("X-Controller-Proof")) return reply(403);
  const raw = post ? await readBody(request, upload ? 2 * 1024 * 1024 : key === "jobs/catalog/start" ? 8192 : 2048) : "";
  if (raw === null) return reply(413);
  let body;
  try { body = post ? JSON.parse(raw) : {}; } catch { return reply(400); }
  if (!body || typeof body !== "object" || Array.isArray(body)) return reply(400);
  const count = Object.keys(body).length;
  if (key === "jobs/poll" || key === "jobs/report" || key === "jobs/presence") {
    const proof = await deviceProof(request, raw);
    if (!proof) return reply(401);
    let command: UpdaterAction = { action: "poll" };
    if (key === "jobs/report") {
      if (count !== 3 || !validId(body.id) || typeof body.detail !== "string" || !/^[a-zA-Z0-9._-]{0,64}$/.test(body.detail) ||
          !["waiting", "downloading", "installing", "pendingActivation", "installed", "failed", "rolledBack"].includes(body.state)) return reply(400);
      command = { action: "report", report: body };
    } else if (key === "jobs/presence") {
      const { account, accountName } = body;
      if (count !== 2 || !(account === "" && accountName === "" || isFingerprint(account) &&
          typeof accountName === "string" && accountName.trim() && accountName.length <= 128 &&
          !/[\p{Cc}\p{Cs}\p{Zl}\p{Zp}\u202a-\u202e\u2066-\u2069]/u.test(accountName))) return reply(400);
      command = { action: "presence", presence: body };
    }
    const result = await directory.updaterJobs(proof, command);
    return typeof result === "number" ? reply(result) : Response.json(result, { headers });
  }

  const status = await auth.authorize(raw);
  if (status !== 204) return reply(status);
  let command: AdminAction;
  if (key === "jobs/catalog" || key.startsWith("jobs/catalog/")) {
    const task = await catalogCommand(key, body, auth.verify);
    if (typeof task === "number") return reply(task);
    command = { action: "catalog", request: task };
  } else if (key === "jobs") {
    if (!validOrder(body)) return reply(400);
    const { id, actor, target, operation, packageId, version, sha256, account, issued, expires, signature } = body;
    const message = ["RemoteDebugger.Maintenance.v1", id, actor, target, operation, packageId, version, sha256, account, issued, expires].join("|");
    if (actor !== auth.actor() || !await auth.verify(signature, message)) return reply(403);
    command = { action: "submit", order: body };
  } else if (key === "jobs/cancel") {
    if (count !== 1 || !validId(body.id)) return reply(400);
    command = { action: "cancel", id: body.id };
  } else command = { action: key === "jobs/status" ? "status" : key === "jobs/software.json" ? "software" : "latest" };
  const result = await directory.adminJobs(auth.actor(), command);
  if (typeof result !== "number") return Response.json(result, { headers });
  if (result === 204 && command.action === "software") return file("/software/latest.json", "application/json");
  return result === 204 && command.action === "latest" ? file("/windows/latest.json", "application/json") : reply(result);
}

const active = "('queued','waiting','downloading','installing','pendingActivation')";
const utc = () => new Date().toISOString();
type Job = { body: string; state: string; detail: string; updatedUtc: string };
const unpack = ({ body, ...row }: Job) => ({ order: JSON.parse(body) as Order, ...row });

// All checks and writes for one command run synchronously in the existing private directory.
export class WindowsJobs {
  private readonly catalog: SoftwareCatalog;
  constructor(private readonly sql: SqlStorage) { this.catalog = new SoftwareCatalog(sql); }

  initialize() {
    this.catalog.initialize();
    this.sql.exec("CREATE TABLE IF NOT EXISTS windows_jobs (id TEXT PRIMARY KEY, actor TEXT, target TEXT, account TEXT, expires INTEGER, " +
      "body TEXT, state TEXT, detail TEXT, updatedUtc TEXT) WITHOUT ROWID");
    this.sql.exec("CREATE INDEX IF NOT EXISTS windows_jobs_target ON windows_jobs(target,state)");
    this.sql.exec("CREATE TABLE IF NOT EXISTS windows_presence (target TEXT PRIMARY KEY, account TEXT, accountName TEXT, active INTEGER, seenUtc TEXT) WITHOUT ROWID");
  }

  // Invalidate queued authorizations on removal or updater rotation, even if the old key is later re-enrolled.
  revoke(target: string, actor = "") {
    if (actor) this.catalog.revoke(actor);
    this.sql.exec("DELETE FROM windows_presence WHERE target=?", target);
    this.sql.exec("UPDATE windows_jobs SET state='revoked',updatedUtc=? WHERE state IN " + active + " AND (target=? OR actor=?)", utc(), target, actor);
  }

  admin(actor: string, cmd: AdminAction) {
    if (cmd.action === "catalog") {
      const task = cmd.request;
      if (task.op === "remove" && this.sql.exec("SELECT 1 FROM windows_jobs WHERE expires>? AND state IN " + active +
          " AND json_extract(body,'$.packageId')=? LIMIT 1", now(), task.id).toArray().length) return 409;
      return this.catalog.run(actor, task);
    }
    if (cmd.action === "status") {
      this.sql.exec("UPDATE windows_jobs SET state='expired',updatedUtc=? WHERE expires<=? AND state IN " + active, utc(), now());
      const jobs = this.sql.exec<Job>("SELECT body,state,detail,updatedUtc FROM windows_jobs ORDER BY state IN " + active +
        " DESC,updatedUtc DESC LIMIT 384").toArray().map(unpack);
      const devices = this.sql.exec<{ target: string; active: number; account: string; accountName: string; seenUtc: string | null;
        fingerprint: string; updaterVersion: string | null; version: string | null; sha256: string | null }>(
        "SELECT u.updater target,u.fingerprint,u.updaterVersion,u.version,u.sha256,p.active,coalesce(p.account,'') account," +
        "coalesce(p.accountName,'') accountName,p.seenUtc FROM windows_updaters u LEFT JOIN windows_presence p ON p.target=u.updater ORDER BY u.updater")
        .toArray().map(row => ({ ...row, active: !!row.active }));
      return { jobs, devices };
    }
    if (cmd.action === "cancel") {
      return this.sql.exec("UPDATE windows_jobs SET state='cancelled',updatedUtc=? WHERE id=? AND actor=? AND expires>? AND state IN ('queued','waiting')",
        utc(), cmd.id, actor, now()).rowsWritten ? 204 : 409;
    }
    if (cmd.action !== "submit") return 204;
    const o = cmd.order;
    if (o.actor !== actor || o.expires <= now() || !this.sql.exec("SELECT 1 FROM windows_updaters u JOIN members m USING(fingerprint) " +
      "WHERE u.updater=? AND m.platform='windows'", o.target).toArray().length) return 403;
    if (o.packageId.startsWith("app-") && !this.catalog.lookup(o.packageId, o.version, o.sha256)) return 409;
    // Keep consumed IDs past their entire signed lifetime. An expired order cannot be resubmitted.
    this.sql.exec("DELETE FROM windows_jobs WHERE expires<?", now() - 7 * 86400);
    const current = this.sql.exec<Job>("SELECT body,state,detail,updatedUtc FROM windows_jobs WHERE target=? AND expires>? AND (account='-')=(?='-') AND state IN " + active,
      o.target, now(), o.account).toArray().map(unpack);
    if (current.some(j => j.state !== "pendingActivation" || j.order.account === o.account &&
        j.order.packageId === o.packageId && compareVersion(j.order.version, o.version) >= 0)) return 409;
    return this.sql.exec("INSERT OR IGNORE INTO windows_jobs VALUES (?,?,?,?,?,?,'queued','',?)",
      o.id, actor, o.target, o.account, o.expires, JSON.stringify(o), utc()).rowsWritten ? 204 : 409;
  }

  updater(target: string, cmd: UpdaterAction) {
    if (cmd.action === "presence") {
      const { account, accountName } = cmd.presence;
      this.sql.exec("INSERT INTO windows_presence VALUES (?,?,?,?,?) ON CONFLICT(target) DO UPDATE SET " +
        "account=iif(excluded.active,excluded.account,account),accountName=iif(excluded.active,excluded.accountName,accountName)," +
        "active=excluded.active,seenUtc=excluded.seenUtc", target, account, accountName, +!!account, utc());
      return 204;
    }
    const account = this.sql.exec<{ account: string }>("SELECT account FROM windows_presence WHERE target=? AND active=1", target).toArray()[0]?.account ?? "";
    if (cmd.action === "poll") {
      const rows = this.sql.exec<{ body: string; account: string; state: string }>("SELECT body,account,state FROM windows_jobs WHERE target=? AND expires>? AND " +
        "account IN ('-',?) AND state IN " + active + " ORDER BY state='pendingActivation',account", target, now(), account).toArray();
      // A newer package takes precedence over checking first launch of the previous release.
      return { jobs: rows.filter((r,i) => rows.findIndex(x => x.account === r.account) === i).map(r => ({ ...JSON.parse(r.body) as Order, state: r.state })) };
    }
    const { id, state, detail } = cmd.report;
    const row = this.sql.exec<Job>("SELECT body,state,detail,updatedUtc FROM windows_jobs WHERE target=? AND id=? AND expires>?", target, id, now()).toArray()[0];
    if (!row) return 403;
    const order = unpack(row).order;
    if ((row.state === "pendingActivation" && !["pendingActivation","installed","failed"].includes(state)) ||
        (state === "pendingActivation" && order.packageId !== "solitaire-collection") ||
        (state === "rolledBack" && order.operation === "install")) return 409;
    if (order.operation === "install" && ["downloading","installing"].includes(state) && order.account !== account) return 403;
    if (row.state === state && row.detail === detail) return 204;
    if (!this.sql.exec("UPDATE windows_jobs SET state=?,detail=?,updatedUtc=? WHERE id=? AND state IN " + active,
        state, detail, utc(), id).rowsWritten) return 409;
    if (order.packageId === "solitaire-collection" && (state === "installed" || state === "pendingActivation"))
      this.sql.exec("UPDATE windows_jobs SET state='superseded',updatedUtc=? WHERE id<>? AND target=? AND account=? " +
        "AND state='pendingActivation' AND json_extract(body,'$.packageId')=?", utc(), id, target, order.account, order.packageId);
    return 204;
  }

  package(id: string, signature: string, index: number | null) {
    const row = this.sql.exec<{ body: string }>("SELECT body FROM windows_jobs j JOIN windows_presence p USING(target,account) " +
      "JOIN windows_updaters u ON u.updater=j.target WHERE j.id=? AND (j.state IN ('downloading','installing') OR (j.state='pendingActivation' AND ?)) " +
      "AND j.expires>? AND p.active=1", id, +(index === null), now()).toArray()[0];
    if (!row) return null;
    const order: Order = JSON.parse(row.body);
    if (order.operation !== "install" || !timingSafeEqual(bytes(signature), bytes(order.signature))) return null;
    if (order.packageId === "solitaire-collection") return index !== null && index > 31 ? 404 : order.sha256;
    const entry = this.catalog.lookup(order.packageId, order.version, order.sha256);
    if (!entry || index === null) return entry;
    return this.catalog.part(entry.id, index) ?? 404;
  }
}

function compareVersion(a: string, b: string) {
  const x = a.split(".").map(Number), y = b.split(".").map(Number);
  return x[0] - y[0] || x[1] - y[1] || x[2] - y[2];
}
