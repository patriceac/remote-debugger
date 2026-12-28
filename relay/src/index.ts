import { deviceProof, digest, isFingerprint as validFingerprint } from "./device";
import { WindowsMigration } from "./windows-migration";
import { maintenanceRequest, releaseVersion, WindowsJobs, type AdminAction, type UpdaterAction } from "./maintenance";
import { DurableObject } from "cloudflare:workers";
import { pairingRequest, readBody, type PairingInput, type PairingResult } from "./pairing";
export { PairingRoom } from "./pairing";

type RelayEnv = Env & {
  RD_DIRECTORY_ID?: string; RD_GROUP_ID?: string; RD_ROSTER_SHA256?: string; CONTROLLER_PUBLIC_KEY?: string;
  MOBILE_CONTROLLER_KEY_SHA256?: string;
};
const controllerPublicKey = "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEsl7SJeEx4X++vk1jndocVn8NaUgENs8ubXHassqM3Ji9aibaf7etWfDRuvZpWs/JaJ2D33Q8R/omWooWhxR8HA==";
type SocketState = {
  role: "agent" | "controller" | "stream";
  channel: string;
  created: number;
  window: number;
  bytes: number;
  generation: string;
  name?: string;
  principal: string;
  mobile?: boolean;
  automaticWan?: boolean;
  trial?: boolean;
  scope?: string;
  id?: string;
};
const unavailable = () => new Response("Session unavailable", { status: 404 });
const validId = (s: string) => /^[A-F0-9]{16}$/.test(s);
const validKey = (s: string) => /^[a-fA-F0-9]{64}$/.test(s);
type Device = { fingerprint: string; name: string; platform: "android" | "windows" };
type RosterChange = { remove?: string; approve?: Device };
type MobileGrant = { key: string; expires: number };
type WindowsReport = { version: string; updaterVersion: string; state: string; sha256: string };
const grantLifetime = 90 * 86400;
function device(fingerprint: unknown, name: unknown, platform: unknown): Device | null {
  if (!validFingerprint(fingerprint) ||
      typeof name !== "string" || name.length > 128 || /[\p{Cc}\p{Cs}\p{Zl}\p{Zp}\u202a-\u202e\u2066-\u2069]/u.test(name) ||
      (platform !== "android" && platform !== "windows")) return null;
  const label = name.trim().replace(/(?: \(Android\))+$/, "").trim();
  return label ? { fingerprint, name: label, platform } : null;
}
function liveDevice(name: string, fingerprint?: string) {
  return device(fingerprint?.toUpperCase(), name, name.endsWith(" (Android)") ? "android" : "windows");
}
function parseRoster(body: Record<string, unknown>, actor: string): RosterChange | null {
  if (body.controllerFingerprint !== undefined && body.controllerFingerprint !== actor) return null;
  const keys = Object.keys(body).filter(field => field !== "controllerFingerprint");
  if (!keys.length) return {};
  if (keys.length !== 1) return null;
  if (keys[0] === "remove" && validFingerprint(body.remove)) return { remove: body.remove };
  const entry = body.approve;
  if (keys[0] === "approve" && body.controllerFingerprint === actor && entry && typeof entry === "object" &&
      "fingerprint" in entry && "name" in entry && "platform" in entry) {
    const item = device(entry.fingerprint, entry.name, entry.platform);
    return item && { approve: item };
  }
  // Old discovery snapshots are reads. They cannot change private membership.
  const snapshot = body[keys[0]];
  if ((keys[0] === "observed" || keys[0] === "known") && Array.isArray(snapshot) && snapshot.length <= 128) return {};
  return null;
}
const hex = (bytes: ArrayBuffer) => Array.from(new Uint8Array(bytes), b => b.toString(16).padStart(2, "0")).join("");
const hash = async (value: string) => hex(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(value)));
const bytes = (value: string) => Uint8Array.from(atob(value), c => c.charCodeAt(0));
const text = (value: string) => new TextEncoder().encode(value);
const controllerKey = (publicKey: string) =>
  crypto.subtle.importKey("spki", bytes(publicKey), { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
const verifyController = (key: CryptoKey, signature: string, message: string) =>
  crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, bytes(signature), text(message));

async function delegatedKey(header: string, authority: CryptoKey, relayBinding: string) {
  if (header.length > 1024) return null;
  const { publicKey, expiresUnix, relayBinding: binding, signature } = JSON.parse(new TextDecoder().decode(bytes(header)));
  const now = Math.floor(Date.now() / 1000);
  if (typeof publicKey !== "string" || publicKey.length !== 124 ||
    !Number.isSafeInteger(expiresUnix) || expiresUnix <= now || expiresUnix > now + grantLifetime + 300 ||
    binding !== relayBinding || typeof signature !== "string" || signature.length !== 88) return null;
  const message = `RemoteDebugger.MobileController.v2|${publicKey}|${expiresUnix}|${binding}`;
  if (!await verifyController(authority, signature, message)) return null;
  return { key: await controllerKey(publicKey), grant: { key: digest(bytes(publicKey)), expires: Number(expiresUnix) } };
}

async function authorizeController(request: Request, env: RelayEnv, scope: string, fingerprint: string): Promise<number> {
  const time = request.headers.get("X-Controller-Time") ?? "";
  const nonce = request.headers.get("X-Controller-Nonce") ?? "";
  const proof = request.headers.get("X-Controller-Proof") ?? "";
  if (!/^\d{10,12}$/.test(time) || Math.abs(Date.now() - Number(time) * 1000) > 60000 || !validKey(nonce) || proof.length > 256) return 403;
  try {
    const url = new URL(request.url);
    const target = env.RD_GROUP_ID!;
    const binary = (await hash(time + "\n" + url.pathname + url.search)).toUpperCase();
    const authority = await controllerKey(env.CONTROLLER_PUBLIC_KEY ?? controllerPublicKey);
    const delegation = request.headers.get("X-Controller-Delegation");
    const mobile = delegation == null ? null : await delegatedKey(delegation, authority, target);
    if (delegation !== null && !mobile) return 403;
    const message = `RemoteDebugger.UpdateAdmin.v1|${nonce.toUpperCase()}|${target}|support.relay|${binary}`;
    if (!await verifyController(mobile?.key ?? authority, proof, message)) return 403;
    return env.DIRECTORY.getByName("private-clients-" + scope)
      .consumeControllerNonce(nonce.toUpperCase(), Number(time) * 1000 + 60000, fingerprint, mobile?.grant);
  } catch { return 403; }
}

const headers = { "Cache-Control": "no-store" };
const reply = (status: number) => new Response(null, { status, headers });

async function update(url: URL, assets: Fetcher, migration: boolean) {
  const apk = url.pathname.endsWith(".apk");
  const asset = (path: string) => assets.fetch(new Request(new URL(path, url), { redirect: "manual" }));
  const base = migration ? "/migration-9005" : "/latest";
  if (migration) {
    // The old APK knows only the retired bearer. It can fetch exactly one
    // clean transition release, never later assets or private relay data.
    const manifest = await asset(base + ".json");
    if (manifest.status !== 200) return reply(404);
    const metadata = await manifest.json<{ versionCode: number; size: number; sha256: string }>();
    if (metadata.versionCode !== 9005 || !validFingerprint(metadata.sha256) ||
        !Number.isSafeInteger(metadata.size) || metadata.size <= 0 || metadata.size > 16 * 1024 * 1024) return reply(404);
    if (!apk) return Response.json(metadata, { headers });
    const file = await asset(base + ".apk");
    if (file.status !== 200) return reply(404);
    const contents = new Uint8Array(await file.arrayBuffer());
    if (contents.length !== metadata.size || digest(contents) !== metadata.sha256) return reply(404);
    return new Response(contents, { headers: { ...headers, "Content-Type": "application/vnd.android.package-archive" } });
  }
  const file = await asset(base + (apk ? ".apk" : ".json"));
  if (file.status !== 200) return reply(404);
  return new Response(file.body, { headers: { ...headers, "Content-Type": apk ? "application/vnd.android.package-archive" : "application/json" } });
}

export default {
  async fetch(request: Request, env: RelayEnv): Promise<Response> {
    const url = new URL(request.url), path = url.pathname;
    if (request.method === "GET" && path === "/health")
      return Response.json({ ok: true, protocol: env.PROTOCOL, securityMigration: 1, mobileController: 2, deviceProof: 1, controllerPairing: 1, windowsUpdateTrial: 1, windowsUpdater: 1 });
    const scope = env.RD_DIRECTORY_ID;
    if (!scope || !/^[0-9a-f]{64}$/.test(scope) || !validFingerprint(env.RD_GROUP_ID)) return reply(503);
    const directory = env.DIRECTORY.getByName("private-clients-" + scope);
    const delegated = request.headers.has("X-Controller-Delegation");
    let actor = "";
    async function authenticate(raw: string, start?: string) {
      const proof = await deviceProof(request, raw);
      if (!proof) return 401;
      if (start && start !== proof.fingerprint) return 403;
      actor = proof.fingerprint;
      return directory.authorizeDevice(actor, proof.nonce, proof.expires, !!start);
    }
    const controller = () => authorizeController(request, env, scope, actor);
    if (path.startsWith("/v1/windows/")) {
      const key = path.slice("/v1/windows/".length);
      if (url.search) return reply(400);
      if (delegated) return reply(403);
      if (key === "jobs" || key.startsWith("jobs/")) {
        return maintenanceRequest(request, key, directory, env.ANDROID_RELEASE, {
          actor: () => actor,
          authorize: async raw => {
            const status = await authenticate(raw);
            return status === 204 ? controller() : status;
          },
          verify: async (signature, message) => {
            const authority = await controllerKey(env.CONTROLLER_PUBLIC_KEY ?? controllerPublicKey);
            return verifyController(authority, signature, message);
          }
        });
      }
      const post = key === "enroll" || key === "report";
      if (request.method !== (post ? "POST" : "GET")) return reply(405);
      if (!post && key !== "status" && key !== "latest.json" && !/^[A-F0-9]{64}\/(?:[0-9]|[12][0-9]|3[01])\.bin$/.test(key))
        return reply(404);
      const raw = post ? await readBody(request, 512) : "";
      if (raw === null) return reply(413);
      let body;
      if (post) {
        try { body = JSON.parse(raw); } catch { return reply(400); }
        if (!body || typeof body !== "object" || Array.isArray(body)) return reply(400);
      }
      if (key === "enroll" || key === "status") {
        const status = await authenticate(raw);
        if (status !== 204) return reply(status);
        if (key === "enroll") {
          if (!validFingerprint(body.updater) || Object.keys(body).length !== 1) return reply(400);
          return reply(await directory.enrollUpdater(actor, body.updater));
        }
        if (await controller() !== 204) return reply(403);
        const result = await directory.updaterReports(actor);
        return typeof result === "number" ? reply(result) : Response.json(result, { headers });
      }
      // Service certificates can read release assets and report their own status only.
      const proof = await deviceProof(request, raw);
      if (!proof) return reply(401);
      if (post && (!releaseVersion(body.version) || !releaseVersion(body.updaterVersion) ||
          !validFingerprint(body.sha256) || Object.keys(body).length !== 4 ||
          !["ready", "installing", "installed", "failed", "deferred", "recovered"].includes(body.state))) return reply(400);
      const status = await directory.authorizeUpdater(proof.fingerprint, proof.nonce, proof.expires, body, key);
      if (status !== 204 || post) return reply(status);
      const file = await env.ANDROID_RELEASE.fetch(new Request(new URL("/windows/" + key, url), { redirect: "manual" }));
      if (file.status !== 200 || !file.body) return reply(404);
      return new Response(file.body, { headers: { ...headers, "Content-Type": key === "latest.json" ? "application/json" : "application/octet-stream" } });
    }
    if (path === "/install" || path.startsWith("/v1/pair/"))
      return pairingRequest(request, env, scope, {
        hash, controllerKey, actor: () => actor,
        authorize: async (raw, start) => {
          const status = await authenticate(raw, start);
          return status !== 204 || start ? status : controller();
        }
      });

    const unsigned = !Array.from(request.headers.keys()).some(h => h.startsWith("x-device-"));
    const retiredCredential = () => {
      const bearer = /^Bearer ([0-9a-fA-F]{64})$/.exec(request.headers.get("Authorization") ?? "");
      return !!bearer && digest(bearer[1]).toLowerCase() === scope;
    };
    const ota = path === "/v1/android/latest.json" || path === "/v1/android/latest.apk";
    if (ota) {
      if (request.method !== "GET") return reply(405);
      if (url.search) return reply(400);
      if (unsigned) {
        if (!retiredCredential()) return reply(401);
        if (!await directory.migrationOpen()) return reply(403);
        return update(url, env.ANDROID_RELEASE, true);
      }
    }

    // Old Windows agents cannot sign until they are upgraded. They can only
    // wait on the four isolated upgrade listeners or check a short admin lease.
    const socket = request.headers.get("Upgrade")?.toLowerCase() === "websocket";
    if (unsigned && !url.search && retiredCredential()) {
      const ip = request.headers.get("CF-Connecting-IP");
      const source = ip ? digest(scope + "\n" + ip) : "";
      const legacy = /^\/v1\/sessions\/([A-F0-9]{16})\/(agent|channels\/[a-f0-9]{32})$/.exec(path);
      if (legacy && request.method === "GET" && socket && source) {
        const owner = request.headers.get("X-Session-Key") ?? "";
        const target = request.headers.get("X-Computer-Fingerprint")?.toUpperCase() ?? "";
        if (!validKey(owner) || (legacy[2] === "agent" && !validFingerprint(target))) return reply(401);
        return directory.fetch("https://migration/" + legacy[1] + "/" + legacy[2],
          { headers: { Upgrade: "websocket", owner: digest(owner), source, target } });
      }
      if (path === "/v1/access" && request.method === "POST" && source) {
        let body;
        try { body = JSON.parse(await readBody(request, 256) ?? ""); } catch { return reply(401); }
        if (validFingerprint(body?.fingerprint) && body.mobile === false && Object.keys(body).length === 2 &&
            await directory.upgradeAccess(body.fingerprint, source)) return reply(204);
      }
      return reply(401);
    }

    const migration = path === "/v1/windows-migration";
    const post = migration ? request.method === "POST" : ["/v1/roster", "/v1/grant", "/v1/discover", "/v1/accept", "/v1/access"].includes(path);
    if (request.method !== (post ? "POST" : "GET")) return reply(405);
    const raw = post ? await readBody(request, path === "/v1/roster" ? 128 * 1024 : migration ? 2048 : 512) : "";
    if (raw === null) return reply(413);
    const status = await authenticate(raw);
    if (status !== 204) return reply(status);
    if (ota) return update(url, env.ANDROID_RELEASE, false);
    const upgrade = /^\/v1\/sessions\/([A-F0-9]{16})\/upgrade$/.exec(path);
    if (migration || upgrade) {
      if (delegated || await controller() !== 204) return reply(403);
      if (upgrade) {
        if (!socket || !/^\?fingerprint=[0-9A-F]{64}$/.test(url.search)) return reply(400);
        return directory.fetch("https://migration/" + upgrade[1] + "/upgrade",
          { headers: { Upgrade: "websocket", issuer: actor, target: url.searchParams.get("fingerprint")! } });
      }
      if (url.search || (post && !raw)) return reply(400);
      const targets = await directory.upgradeAdmin(actor, raw);
      return typeof targets === "number" ? reply(targets) : Response.json({ targets }, { headers });
    }
    if (post) {
      let body;
      try { body = JSON.parse(raw); } catch { return reply(400); }
      if (!body || typeof body !== "object" || Array.isArray(body)) return reply(400);
      if (path === "/v1/roster") {
        if (url.search !== "?sha256=" + digest(raw)) return reply(403);
        const change = parseRoster(body, actor);
        if (!change) return reply(400);
        const authorized = await controller();
        if (authorized !== 204) return reply(authorized);
        const result = await directory.roster(scope, change, actor, delegated);
        return typeof result === "number" ? reply(result) : Response.json({ devices: result }, { headers });
      }
      if (url.search) return reply(400);
      const mobileKey = body.controllerKeySha256;
      if (mobileKey !== undefined && (body.mobile !== true || !validFingerprint(mobileKey))) return reply(400);
      if (path === "/v1/accept") {
        if (!validFingerprint(body.ticket) || typeof body.mobile !== "boolean" || Object.keys(body).length !== (mobileKey ? 3 : 2)) return reply(400);
        const controllerFingerprint = await directory.acceptGrant(actor, digest(body.ticket), body.mobile, mobileKey);
        return controllerFingerprint ? Response.json({ controllerFingerprint }, { headers }) : reply(403);
      }
      if (path === "/v1/grant" || path === "/v1/discover") {
        const discover = path === "/v1/discover";
        if (discover ? Object.keys(body).length !== 0 : Object.keys(body).length !== 1 || !validFingerprint(body.fingerprint)) return reply(400);
        const authorized = await controller();
        if (authorized !== 204) return reply(authorized);
        const ticket = hex(crypto.getRandomValues(new Uint8Array(32)).buffer).toUpperCase();
        const result = await directory.grant(actor, discover ? "discovery" : body.fingerprint, delegated, digest(ticket));
        return result === 204 ? Response.json({ ticket }, { headers }) : reply(result);
      }
      if (!validFingerprint(body.fingerprint)) return reply(400);
      if (body.discovery !== undefined) {
        if (body.fingerprint !== actor || !validFingerprint(body.discovery) || typeof body.mobile !== "boolean" ||
            Object.keys(body).length !== (mobileKey ? 4 : 3)) return reply(400);
        return reply(await directory.checkDiscovery(actor, digest(body.discovery), body.mobile, mobileKey));
      }
      if ((body.mobile !== undefined && typeof body.mobile !== "boolean") ||
          (body.controllerFingerprint !== undefined && !validFingerprint(body.controllerFingerprint)) ||
          Object.keys(body).some(k => !["fingerprint", "mobile", "controllerFingerprint", "controllerKeySha256"].includes(k))) return reply(400);
      if (body.fingerprint !== actor) {
        if (body.controllerFingerprint || delegated !== (body.mobile === true) || await controller() !== 204) return reply(403);
        return reply(await directory.access(body.fingerprint, delegated, actor, undefined, mobileKey));
      }
      if (!body.mobile && !body.controllerFingerprint) return reply(204);
      if (delegated && body.mobile && !body.controllerFingerprint && await controller() !== 204) return reply(403);
      return reply(await directory.access(actor, body.mobile === true, body.controllerFingerprint, undefined, mobileKey));
    }

    const controllerRequest = path === "/v1/clients" || /^\/v1\/sessions\/[A-F0-9]{16}\/connect$/.test(path);
    if (controllerRequest && await controller() !== 204) return reply(403);
    if (path === "/v1/clients") return Response.json(await directory.list(scope), { headers });
    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") return reply(426);
    const parts = path.split("/");
    if (parts.length < 5 || parts[1] !== "v1" || parts[2] !== "sessions" || !validId(parts[3])) return unavailable();
    const action = parts.slice(4).join("/");
    if (action !== "agent" && action !== "trial-agent" && action !== "connect" && !/^channels\/[a-f0-9]{32}$/.test(action)) return unavailable();
    const forwarded = new Request(request);
    for (const name of ["Authorization", "X-Controller-Delegation", "X-Device-Certificate", "X-Device-Signature"]) forwarded.headers.delete(name);
    forwarded.headers.set("X-Access-Scope", scope);
    forwarded.headers.set("X-Verified-Device", actor);
    forwarded.headers.set("X-Controller-Verified", controllerRequest ? "true" : "false");
    forwarded.headers.set("X-Verified-Mobile", controllerRequest && delegated ? "true" : "false");
    return env.SESSIONS.getByName(parts[3]).fetch(forwarded);
  }
} satisfies ExportedHandler<RelayEnv>;

// Routing IDs are ephemeral. Only the explicitly approved certificates in
// members can take part in support, even when they have never been online.
export class ClientDirectory extends DurableObject<RelayEnv> {
  private readonly upgrades = new WindowsMigration(this.ctx, fp => this.access(fp) === 204 && this.windowsAdmin(fp, false));
  private readonly jobs = new WindowsJobs(this.ctx.storage.sql);
  private revision = 0;
  private ready = false;
  private readonly pending = new Set<string>();
  private cache?: { scope: string; expires: number; clients: { id: string; name: string; fingerprint: string }[] };
  private get sql() { return this.ctx.storage.sql; }

  constructor(ctx: DurableObjectState, env: RelayEnv) {
    super(ctx, env);
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
    this.sql.exec("CREATE TABLE IF NOT EXISTS clients (id TEXT PRIMARY KEY, registered INTEGER NOT NULL, generation TEXT NOT NULL DEFAULT '')");
    this.sql.exec("CREATE TABLE IF NOT EXISTS controller_nonces (nonce TEXT PRIMARY KEY, expires INTEGER NOT NULL)");
  }

  fetch(request: Request) { return this.upgrades.socket(request); }
  webSocketMessage(socket: WebSocket, data: string | ArrayBuffer) { this.upgrades.message(socket, data); }
  webSocketClose(socket: WebSocket) { this.upgrades.close(socket); }
  webSocketError(socket: WebSocket) { this.upgrades.close(socket); }
  alarm() { return this.upgrades.alarm(); }
  upgradeAdmin(actor: string, raw: string) { return this.upgrades.admin(actor, raw); }
  upgradeAccess(fp: string, source: string) { return this.upgrades.access(fp, source); }

  private initialize() {
    if (this.ready) return true;
    const table = (name: string) => this.sql.exec("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?", name).toArray().length > 0;
    if (!table("members")) {
      // Snapshot the pre-cutover roster exactly once. A late legacy registration
      // changes the admin-provided digest and stops promotion of the entire set.
      if (!table("roster") || !validFingerprint(this.env.RD_ROSTER_SHA256)) return false;
      const rows = this.sql.exec<Device>("SELECT fingerprint,name,platform FROM roster ORDER BY fingerprint LIMIT 129").toArray();
      if (!rows.length || rows.length > 128 || rows.some(r => !device(r.fingerprint, r.name, r.platform)) ||
          digest(rows.map(r => r.fingerprint).join(",")) !== this.env.RD_ROSTER_SHA256) return false;
      this.ctx.storage.transactionSync(() => {
        this.sql.exec("ALTER TABLE roster RENAME TO members");
        this.sql.exec("CREATE TABLE migration_pending (fingerprint TEXT PRIMARY KEY) WITHOUT ROWID");
        this.sql.exec("INSERT INTO migration_pending SELECT fingerprint FROM members WHERE platform='android'");
        this.sql.exec("DELETE FROM clients");
      });
    }
    this.sql.exec("CREATE TABLE IF NOT EXISTS roster_removed (fingerprint TEXT PRIMARY KEY) WITHOUT ROWID");
    this.sql.exec("CREATE TABLE IF NOT EXISTS mobile_controllers (keyid TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, expires INTEGER NOT NULL)");
    if (!table("mobile_selection")) {
      // Migrate the original pinned controller once. Future changes require Windows pairing.
      this.ctx.storage.transactionSync(() => {
        this.sql.exec("CREATE TABLE mobile_selection (id INTEGER PRIMARY KEY CHECK(id=1), keyid TEXT NOT NULL, expires INTEGER NOT NULL)");
        this.sql.exec("INSERT INTO mobile_selection VALUES (1,?,0)", this.env.MOBILE_CONTROLLER_KEY_SHA256?.toUpperCase() ?? "");
      });
    }
    this.sql.exec("CREATE TABLE IF NOT EXISTS mobile_cutoffs (fingerprint TEXT PRIMARY KEY, expires INTEGER NOT NULL)");
    this.sql.exec("INSERT OR IGNORE INTO mobile_cutoffs SELECT fingerprint, ? FROM roster_removed", Math.floor(Date.now() / 1000) + grantLifetime);
    this.sql.exec("CREATE TABLE IF NOT EXISTS device_grants (ticket TEXT PRIMARY KEY, controller TEXT, receiver TEXT, mobile INTEGER, expires INTEGER)");
    this.sql.exec("CREATE TABLE IF NOT EXISTS windows_updaters (fingerprint TEXT PRIMARY KEY, updater TEXT UNIQUE NOT NULL, version TEXT, updaterVersion TEXT, state TEXT, sha256 TEXT, reportedUtc TEXT) WITHOUT ROWID");
    this.sql.exec("CREATE TABLE IF NOT EXISTS windows_downloads (updater TEXT PRIMARY KEY REFERENCES windows_updaters(updater) ON DELETE CASCADE, " +
      "downloadSha256 TEXT NOT NULL, downloadedBytes INTEGER NOT NULL, progressUtc TEXT NOT NULL) WITHOUT ROWID");
    this.jobs.initialize();
    for (const row of this.sql.exec<{ fingerprint: string }>("SELECT fingerprint FROM migration_pending")) this.pending.add(row.fingerprint);
    this.ready = true;
    return true;
  }

  migrationOpen() {
    return this.initialize() && this.pending.size > 0;
  }

  private migrated(fingerprint: string) {
    if (this.pending.delete(fingerprint)) this.sql.exec("DELETE FROM migration_pending WHERE fingerprint=?", fingerprint);
  }

  private consume(nonce: string, expires: number) {
    const now = Date.now();
    if (expires <= now || expires > now + 120000) return false;
    this.sql.exec("DELETE FROM controller_nonces WHERE expires <= ?", now);
    return this.sql.exec("INSERT OR IGNORE INTO controller_nonces VALUES (?, ?)", nonce, expires).rowsWritten > 0;
  }

  authorizeDevice(actor: string, nonce: string, expires: number, enrollment: boolean) {
    if (!this.initialize()) return 503;
    const allowed = enrollment ? 204 : this.membership(actor);
    if (allowed !== 204) return allowed;
    if (!this.consume("device:" + nonce, expires)) return 403;
    this.migrated(actor);
    return 204;
  }

  consumeControllerNonce(nonce: string, expires: number, actor: string, mobile?: MobileGrant): number {
    if (!this.consume(nonce, expires)) return 403;
    const status = this.membership(actor);
    if (status !== 204 || !mobile) return status;
    const selected = this.selectedMobile();
    if (mobile.key !== selected.keyid || (selected.expires && selected.expires !== mobile.expires)) return 403;
    // Both the device and this delegated signing key proved possession. Keep
    // the binding sticky, including after receiver-only re-enrollment.
    this.sql.exec("INSERT OR IGNORE INTO mobile_controllers VALUES (?, ?, 0)", mobile.key, actor);
    const saved = this.mobileController(mobile.key);
    if (!saved || saved.fingerprint !== actor || mobile.expires < saved.expires || mobile.expires <= saved.cutoff) return 403;
    if (mobile.expires > saved.expires) this.sql.exec("UPDATE mobile_controllers SET expires=? WHERE keyid=?", mobile.expires, mobile.key);
    return 204;
  }

  private membership(fingerprint: string) {
    if (this.sql.exec("SELECT 1 FROM roster_removed WHERE fingerprint=?", fingerprint).toArray().length) return 410;
    return this.sql.exec("SELECT 1 FROM members WHERE fingerprint=?", fingerprint).toArray().length ? 204 : 403;
  }

  private mobileController(key: string) {
    return this.sql.exec<{ fingerprint: string; expires: number; cutoff: number }>(
      "SELECT c.fingerprint,c.expires,coalesce(r.expires,0) cutoff FROM mobile_controllers c LEFT JOIN mobile_cutoffs r USING (fingerprint) WHERE keyid=?", key).toArray()[0];
  }

  private selectedMobile() {
    return this.sql.exec<{ keyid: string; expires: number }>("SELECT keyid,expires FROM mobile_selection WHERE id=1").one();
  }

  private mobileActive(controller: string, mobileKey?: string) {
    const selected = this.selectedMobile();
    if (mobileKey && mobileKey !== selected.keyid) return false;
    const grant = this.mobileController(selected.keyid);
    return !!grant && grant.fingerprint === controller && grant.expires > Math.max(grant.cutoff, Math.floor(Date.now() / 1000));
  }

  access(receiver: string, mobile = false, controller?: string, session?: { id: string; generation: string }, mobileKey?: string): number {
    if (!this.initialize()) return 503;
    const status = this.membership(receiver);
    if (status !== 204) return status;
    if (session && !this.sql.exec("SELECT 1 FROM clients WHERE id=? AND generation=?", session.id, session.generation).toArray().length) return 403;
    if (controller && this.membership(controller) !== 204) return 403;
    return mobile && !this.mobileActive(controller ?? receiver, mobileKey) ? 403 : 204;
  }

  grant(controller: string, receiver: string, mobile: boolean, ticket: string) {
    const discover = receiver === "discovery";
    const status = this.access(discover ? controller : receiver, mobile, controller);
    if (status !== 204) return status;
    const now = Date.now();
    this.sql.exec("DELETE FROM device_grants WHERE expires<=?", now);
    this.sql.exec("INSERT INTO device_grants VALUES (?,?,?,?,?)", ticket, controller, receiver, Number(mobile), now + (discover ? 10000 : 60000));
    return 204;
  }

  checkDiscovery(receiver: string, ticket: string, mobile: boolean, mobileKey?: string) {
    const row = this.sql.exec<{ controller: string }>(
      "SELECT controller FROM device_grants WHERE ticket=? AND receiver='discovery' AND mobile=? AND expires>?",
      ticket, Number(mobile), Date.now()).toArray()[0];
    return row ? this.access(receiver, mobile, row.controller, undefined, mobileKey) : 403;
  }

  acceptGrant(receiver: string, ticket: string, mobile: boolean, mobileKey?: string) {
    const grant = this.sql.exec<{ controller: string }>(
      "DELETE FROM device_grants WHERE ticket=? AND receiver=? AND mobile=? AND expires>? RETURNING controller",
      ticket, receiver, Number(mobile), Date.now()).toArray()[0];
    return grant && this.access(receiver, mobile, grant.controller, undefined, mobileKey) === 204 ? grant.controller : null;
  }

  private full() {
    return this.sql.exec<{ n: number }>("SELECT count(*) n FROM members").one().n >= 128;
  }

  private approve(item: Device) {
    this.jobs.revoke(item.fingerprint);
    this.sql.exec("DELETE FROM windows_updaters WHERE updater=?", item.fingerprint);
    this.sql.exec("DELETE FROM roster_removed WHERE fingerprint=?", item.fingerprint);
    this.sql.exec("INSERT OR IGNORE INTO members VALUES (?, ?, ?, ?)", item.fingerprint, item.name, item.platform, Date.now());
    this.cache = undefined; this.revision++;
  }

  private windowsAdmin(actor: string, delegated: boolean) {
    return !delegated && this.sql.exec("SELECT 1 FROM members WHERE fingerprint=? AND platform='windows'", actor).toArray().length > 0;
  }

  enrollUpdater(actor: string, updater: string) {
    if (this.access(actor) !== 204 || !this.windowsAdmin(actor, false) || this.membership(updater) !== 403) return 403;
    const owner = this.sql.exec<{ fingerprint: string }>("SELECT fingerprint FROM windows_updaters WHERE updater=?", updater).toArray()[0];
    if (owner) return owner.fingerprint === actor ? 204 : 409;
    // Rotation invalidates the old certificate, its queued orders and its report together.
    this.retireUpdater(actor);
    this.sql.exec("INSERT OR REPLACE INTO windows_updaters (fingerprint,updater) VALUES (?,?)", actor, updater);
    return 204;
  }

  private retireUpdater(fingerprint: string) {
    for (const row of this.sql.exec<{ updater: string }>("SELECT updater FROM windows_updaters WHERE fingerprint=?", fingerprint))
      this.jobs.revoke(row.updater);
  }

  adminJobs(actor: string, command: AdminAction) {
    if (this.access(actor) !== 204 || !this.windowsAdmin(actor, false)) return 403;
    return this.jobs.admin(actor, command);
  }

  updaterJobs(proof: { fingerprint: string; nonce: string; expires: number }, command: UpdaterAction) {
    const status = this.authorizeUpdater(proof.fingerprint, proof.nonce, proof.expires);
    return status === 204 ? this.jobs.updater(proof.fingerprint, command) : status;
  }

  softwarePackage(id: string, signature: string, index: number | null) {
    return this.initialize() ? this.jobs.package(id, signature, index) : null;
  }

  authorizeUpdater(updater: string, nonce: string, expires: number, report?: WindowsReport, key?: string) {
    if (!this.initialize()) return 503;
    const row = this.sql.exec<{ fingerprint: string }>("SELECT fingerprint FROM windows_updaters WHERE updater=?", updater).toArray()[0];
    if (!row || this.membership(row.fingerprint) !== 204 || !this.windowsAdmin(row.fingerprint, false) ||
        !this.consume("device:" + nonce, expires)) return 403;
    if (report || key === "latest.json") this.sql.exec("DELETE FROM windows_downloads WHERE updater=?", updater);
    else if (key) {
      // StageAsync writes each part before requesting the next. Count only preceding, contiguous parts.
      const [sha, part] = key.split("/");
      const chunk = 16 * 1024 * 1024, offset = parseInt(part, 10) * chunk;
      const now = new Date().toISOString();
      if (offset === 0) this.sql.exec("INSERT OR REPLACE INTO windows_downloads VALUES (?,?,0,?)", updater, sha, now);
      else this.sql.exec("UPDATE windows_downloads SET downloadedBytes=?,progressUtc=? WHERE updater=? AND downloadSha256=? AND downloadedBytes=?",
        offset, now, updater, sha, offset - chunk);
    }
    if (report) this.sql.exec("UPDATE windows_updaters SET version=?,updaterVersion=?,state=?,sha256=?,reportedUtc=? WHERE updater=?",
      report.version, report.updaterVersion, report.state, report.sha256, new Date().toISOString(), updater);
    return 204;
  }

  updaterReports(actor: string) {
    if (this.access(actor) !== 204 || !this.windowsAdmin(actor, false)) return 403;
    return this.sql.exec<WindowsReport & { fingerprint: string; updater: string; reportedUtc: string;
        downloadSha256: string | null; downloadedBytes: number | null; progressUtc: string | null }>(
      "SELECT * FROM windows_updaters LEFT JOIN windows_downloads USING(updater) WHERE reportedUtc IS NOT NULL ORDER BY fingerprint")
      .toArray().map(({ downloadSha256, downloadedBytes, progressUtc, ...row }) =>
        downloadSha256 ? { ...row, downloadSha256, downloadedBytes, progressUtc } : row);
  }

  // Serialize invitation issuance and approval with issuer or receiver removal.
  async signedPair(scope: string, action: string, input: PairingInput, ip: string, delegated: boolean): Promise<PairingResult> {
    let replaced: string | undefined;
    const status = await this.ctx.blockConcurrencyWhile(async () => {
      if (this.access(input.issuer, delegated) !== 204) return 403;
      const expires = input.controllerExpiresUnix, now = Math.floor(Date.now() / 1000);
      if (expires && (!this.windowsAdmin(input.issuer, delegated) || expires <= now || expires > now + grantLifetime + 300)) return 403;
      if (action === "approve" && this.full())
        input.existing = this.sql.exec<{ fingerprint: string }>("SELECT fingerprint FROM members").toArray().map(r => r.fingerprint);
      const result = await this.env.PAIRING.getByName(scope).run(action, input, ip);
      if (action !== "approve" || typeof result === "number") return result;
      const item = device(result.approvedFingerprint, result.name, "android");
      if (!item || !result.publicKey) return 400;
      // Use the device identity and signing key from the verified match.
      const key = expires ? digest(bytes(result.publicKey)) : "";
      this.ctx.storage.transactionSync(() => {
        this.approve(item);
        const previous = this.selectedMobile();
        const prior = this.mobileController(previous.keyid);
        // A receive-only approval affects control only when re-pairing the selected phone.
        if (!expires && (delegated || prior?.fingerprint !== item.fingerprint)) return;
        if (prior && (previous.keyid !== key || prior.fingerprint !== item.fingerprint)) replaced = prior.fingerprint;
        this.sql.exec("UPDATE mobile_selection SET keyid=?,expires=? WHERE id=1", key, expires);
        this.sql.exec("DELETE FROM device_grants WHERE mobile=1");
        if (!expires) return;
        this.sql.exec("DELETE FROM mobile_cutoffs WHERE fingerprint=?", item.fingerprint);
        // Remain inactive until this device proves possession of the new grant.
        this.sql.exec("INSERT OR REPLACE INTO mobile_controllers VALUES (?,?,0)", key, item.fingerprint);
      });
      return { ok: true, controller: expires ? true : undefined };
    });
    if (replaced) await this.disconnect(scope, replaced, true);
    return status;
  }

  private async disconnect(scope: string, fingerprint: string, mobileOnly = false) {
    const sessions = this.sql.exec<{ id: string }>("SELECT id FROM clients").toArray();
    await Promise.all(sessions.map(({ id }) => this.env.SESSIONS.getByName(id).revoke(scope, fingerprint, mobileOnly)));
  }

  async roster(scope: string, change: RosterChange, actor: string, delegated: boolean): Promise<Device[] | number> {
    if (this.access(actor, delegated) !== 204) return 403;
    if (change.approve) {
      if (!this.windowsAdmin(actor, delegated)) return 403;
      if (this.full() && this.membership(change.approve.fingerprint) !== 204) return 409;
      this.approve(change.approve);
    }
    const removed = change.remove;
    if (removed) {
      await this.ctx.blockConcurrencyWhile(async () => {
        await this.env.PAIRING.getByName(scope).revoke(removed);
        this.ctx.storage.transactionSync(() => {
          this.retireUpdater(removed);
          this.jobs.revoke(removed, removed);
          this.sql.exec("DELETE FROM members WHERE fingerprint=?", removed);
          this.sql.exec("DELETE FROM windows_updaters WHERE fingerprint=? OR updater=?", removed, removed);
          this.upgrades.retire(removed, false);
          this.migrated(removed);
          this.sql.exec("INSERT OR IGNORE INTO roster_removed VALUES (?)", removed);
          this.sql.exec("DELETE FROM device_grants WHERE controller=? OR receiver=?", removed, removed);
          this.sql.exec("UPDATE mobile_selection SET keyid='',expires=0 WHERE keyid IN (SELECT keyid FROM mobile_controllers WHERE fingerprint=?)", removed);
          const grants = this.sql.exec<{ expires: number }>("SELECT expires FROM mobile_controllers WHERE fingerprint=?", removed).toArray();
          this.sql.exec("INSERT INTO mobile_cutoffs VALUES (?,?) ON CONFLICT(fingerprint) DO UPDATE SET expires=max(expires,excluded.expires)",
            removed, Math.max(Math.floor(Date.now() / 1000) + grantLifetime, ...grants.map(g => g.expires)));
          this.cache = undefined; this.revision++;
        });
      });
      await this.disconnect(scope, removed);
    }
    return this.sql.exec<Device>("SELECT fingerprint, name, platform FROM members ORDER BY seen DESC, rowid").toArray();
  }

  register(id: string, generation: string, item: Device, trial = false): number {
    const status = this.access(item.fingerprint);
    if (status !== 204) return status;
    if (trial && (item.platform !== "windows" || !this.windowsAdmin(item.fingerprint, false))) return 403;
    if (!trial) this.upgrades.retire(item.fingerprint, true);
    this.cache = undefined; this.revision++;
    const now = Date.now();
    this.sql.exec("INSERT OR REPLACE INTO clients VALUES (?, ?, ?)", id, now, generation);
    const retired = this.sql.exec<{ id: string; generation: string }>(
      "DELETE FROM clients WHERE id NOT IN (SELECT id FROM clients ORDER BY registered DESC, rowid DESC LIMIT 32) RETURNING id, generation").toArray();
    for (const old of retired) this.ctx.waitUntil(this.env.SESSIONS.getByName(old.id).retire(old.generation));
    this.sql.exec("UPDATE members SET name=?, seen=? WHERE fingerprint=?", item.name, now, item.fingerprint);
    return 204;
  }

  commitTrial(id: string, generation: string, fingerprint: string): number {
    const status = this.access(fingerprint, false, undefined, { id, generation });
    if (status === 204) this.upgrades.retire(fingerprint, true);
    return status;
  }

  unregister(id: string, generation: string): void {
    this.sql.exec("DELETE FROM clients WHERE id = ? AND generation = ?", id, generation);
    this.cache = undefined; this.revision++;
  }

  async list(scope: string): Promise<{ id: string; name: string; fingerprint: string }[]> {
    if (this.cache?.scope === scope && Date.now() < this.cache.expires) return this.cache.clients;
    const revision = this.revision;
    const rows = this.sql.exec<{ id: string; generation: string }>("SELECT id, generation FROM clients").toArray();
    const clients = await Promise.all(rows.map(async ({ id, generation }) => {
      const peer = await this.env.SESSIONS.getByName(id).presence(scope);
      if (peer === null) this.sql.exec("DELETE FROM clients WHERE id = ? AND generation = ?", id, generation);
      return peer ? { id, name: peer.name, fingerprint: peer.fingerprint } : null;
    }));
    const result = clients.filter((client): client is { id: string; name: string; fingerprint: string } =>
      client !== null && this.membership(client.fingerprint) === 204);
    if (revision === this.revision) this.cache = { scope, expires: Date.now() + 5000, clients: result };
    return result;
  }
}

// Each invitation is an independent coordination unit. WebSocket attachments
// and the owner hash survive hibernation; screen/file data is never stored.
export class SupportSession extends DurableObject<RelayEnv> {
  constructor(ctx: DurableObjectState, env: RelayEnv) {
    super(ctx, env);
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
    for (const socket of ctx.getWebSockets("agent")) {
      const state = socket.deserializeAttachment() as SocketState;
      if (!state.principal || !state.id || !state.scope || state.scope !== env.RD_DIRECTORY_ID) {
        this.closePair(socket, "Device proof required");
        continue;
      }
      const directory = env.DIRECTORY.getByName("private-clients-" + state.scope);
      const session = { id: state.id, generation: state.generation };
      ctx.blockConcurrencyWhile(async () => {
        if (await directory.access(state.principal, false, undefined, session) !== 204) this.closePair(socket, "Access revoked");
        else for (const control of ctx.getWebSockets("controller")) {
          const controller = control.deserializeAttachment() as SocketState;
          if (!controller.principal || await directory.access(state.principal, !!controller.mobile, controller.principal) !== 204)
            this.closePair(control, "Controller authorization required");
        }
      });
    }
  }

  retire(generation: string) {
    for (const agent of this.ctx.getWebSockets("agent"))
      if (agent.deserializeAttachment()?.generation === generation) this.closePair(agent, "Registration expired");
  }

  revoke(scope: string, fingerprint: string, mobileOnly = false) {
    for (const socket of this.ctx.getWebSockets()) {
      const state = socket.deserializeAttachment() as SocketState;
      if (state.scope === scope && state.principal === fingerprint && (!mobileOnly || state.role === "controller" && state.mobile))
        this.closePair(socket, "Access revoked");
    }
  }

  async fetch(request: Request): Promise<Response> {
    const action = new URL(request.url).pathname.split("/").slice(4).join("/");
    const scope = request.headers.get("X-Access-Scope");
    const principal = request.headers.get("X-Verified-Device");
    if (!scope || scope !== this.env.RD_DIRECTORY_ID || !validFingerprint(principal)) return unavailable();
    const directory = this.env.DIRECTORY.getByName("private-clients-" + scope);
    // The path is covered by the device proof. An older relay rejects this
    // distinct path instead of treating a trial as a permanent registration.
    const trial = action === "trial-agent";
    if (action === "agent" || trial) {
      let name = "";
      try { name = decodeURIComponent(request.headers.get("X-Computer-Name") ?? "").trim(); }
      catch { return reply(400); }
      if (request.headers.get("X-Computer-Fingerprint")?.toUpperCase() !== principal) return reply(403);
      const item = liveDevice(name, principal);
      if (!item) return reply(400);
      const key = request.headers.get("X-Session-Key") ?? "";
      if (!validKey(key)) return unavailable();
      const owner = await hash(key);
      const id = new URL(request.url).pathname.split("/")[3], generation = crypto.randomUUID();
      const accepted = await this.ctx.blockConcurrencyWhile(async () => {
        const previous = await this.ctx.storage.get<string>("principal");
        if (previous && (previous !== principal || await this.ctx.storage.get<string>("owner") !== owner ||
            await this.ctx.storage.get<string>("scope") !== scope)) return 404;
        const status = await directory.register(id, generation, item, trial);
        if (status !== 204) return status;
        if (!previous) await this.ctx.storage.put({ owner, scope, principal });
        return 101;
      });
      if (accepted !== 101) return reply(accepted);
      for (const socket of this.ctx.getWebSockets()) this.close(socket, "Agent reconnected");
      const [client, server] = Object.values(new WebSocketPair());
      this.accept(server, "agent", "", generation, scope, { name, principal, id, trial, automaticWan: request.headers.get("X-Automatic-WAN") === "1" });
      server.send(JSON.stringify({ type: "registered", publicIp: request.headers.get("CF-Connecting-IP") ?? "" }));
      return new Response(null, { status: 101, webSocket: client });
    }
    const agents = this.ctx.getWebSockets("agent").filter(s => s.readyState === WebSocket.OPEN);
    if (agents.length !== 1) return unavailable();
    const agent = agents[0].deserializeAttachment() as SocketState;
    if (agent.scope !== scope || !agent.principal || !agent.id) return unavailable();
    const session = { id: agent.id, generation: agent.generation };
    const allowed = async (mobile: boolean, controller: string) => !!controller &&
      await directory.access(agent.principal, mobile, controller, session) === 204 && agents[0].readyState === WebSocket.OPEN;
    if (action === "connect") {
      if (request.headers.get("X-Controller-Verified") !== "true") return reply(403);
      if (this.ctx.getWebSockets("controller").length >= 12) return reply(429);
      const mobile = request.headers.get("X-Verified-Mobile") === "true";
      if (!await allowed(mobile, principal)) return unavailable();
      const channel = crypto.randomUUID().replaceAll("-", "");
      const [client, server] = Object.values(new WebSocketPair());
      this.accept(server, "controller", channel, agent.generation, scope, { mobile, principal });
      const controllerIp = agent.automaticWan ? request.headers.get("CF-Connecting-IP") ?? "" : undefined;
      agents[0].send(JSON.stringify({ type: "open", channel, controllerIp }));
      await this.scheduleCleanup();
      return new Response(null, { status: 101, webSocket: client });
    }
    if (action.startsWith("channels/")) {
      const key = request.headers.get("X-Session-Key") ?? "";
      if (principal !== agent.principal || !validKey(key) || await hash(key) !== await this.ctx.storage.get<string>("owner")) return unavailable();
      const channel = action.slice("channels/".length);
      const pending = this.ctx.getWebSockets("channel:" + channel);
      if (pending.length !== 1 || pending[0].deserializeAttachment()?.role !== "controller") return unavailable();
      const controller = pending[0].deserializeAttachment() as SocketState;
      if (controller.generation !== agent.generation || !await allowed(!!controller.mobile, controller.principal) ||
          pending[0].readyState !== WebSocket.OPEN) return unavailable();
      const [client, server] = Object.values(new WebSocketPair());
      this.accept(server, "stream", channel, controller.generation, scope, { principal, mobile: controller.mobile });
      pending[0].send("ready");
      return new Response(null, { status: 101, webSocket: client });
    }
    return unavailable();
  }

  presence(scope: string): { name: string; fingerprint: string } | null | undefined {
    const socket = this.ctx.getWebSockets("agent").find(s => s.readyState === WebSocket.OPEN);
    if (!socket) return null;
    const state = socket.deserializeAttachment() as SocketState;
    if (state.scope !== scope || !state.principal) return null;
    const lastSeen = this.ctx.getWebSocketAutoResponseTimestamp(socket)?.getTime() ?? state.created;
    return Date.now() - lastSeen < 60000 && state.name ? { name: state.name, fingerprint: state.principal } : undefined;
  }

  private accept(socket: WebSocket, role: SocketState["role"], channel: string, generation: string, scope: string,
    details: Pick<SocketState, "name" | "principal" | "id" | "automaticWan" | "mobile" | "trial">): void {
    this.ctx.acceptWebSocket(socket, [role, `channel:${channel}`]);
    socket.serializeAttachment({ role, channel, created: Date.now(), window: Date.now(), bytes: 0, generation, scope, ...details } satisfies SocketState);
  }

  webSocketMessage(socket: WebSocket, message: string | ArrayBuffer): void | Promise<void> {
    const state = socket.deserializeAttachment() as SocketState;
    if (!state.principal || state.scope !== this.env.RD_DIRECTORY_ID) { this.closePair(socket, "Access retired"); return; }
    if (state.role === "agent" && state.trial && state.id && message === "commit-trial") {
      const directory = this.env.DIRECTORY.getByName("private-clients-" + state.scope);
      return directory.commitTrial(state.id, state.generation, state.principal).then(status => {
        if (status !== 204) this.closePair(socket, "Registration expired");
        else if (socket.readyState === WebSocket.OPEN) socket.send("trial-committed");
      });
    }
    if (state.role === "agent" || typeof message === "string" || message.byteLength > 65536) {
      this.closePair(socket, "Invalid relay frame"); return;
    }
    if (Date.now() - state.window >= 1000) { state.window = Date.now(); state.bytes = 0; }
    state.bytes += message.byteLength;
    if (state.bytes > 16 * 1024 * 1024) { this.closePair(socket, "Relay rate exceeded"); return; }
    socket.serializeAttachment(state);
    const peers = this.ctx.getWebSockets(`channel:${state.channel}`).filter(s => s !== socket && s.readyState === WebSocket.OPEN);
    if (peers.length !== 1) { this.closePair(socket, "Channel unavailable"); return; }
    try { peers[0].send(message); } catch { this.closePair(socket, "Channel closed"); }
  }

  webSocketClose(socket: WebSocket): void { this.closePair(socket, "Peer disconnected"); }
  webSocketError(socket: WebSocket): void { this.closePair(socket, "Peer disconnected"); }

  private close(socket: WebSocket, reason: string): void {
    try { socket.close(1000, reason); } catch { /* Already closed. */ }
  }

  private closePair(socket: WebSocket, reason: string): void {
    const state = socket.deserializeAttachment() as SocketState;
    const peers = state.role === "agent" ? this.ctx.getWebSockets() : this.ctx.getWebSockets(`channel:${state.channel}`);
    for (const peer of peers)
      if (peer.deserializeAttachment()?.generation === state.generation) this.close(peer, reason);
    if (state.role === "agent" && state.id && state.principal && state.scope === this.env.RD_DIRECTORY_ID) {
      this.ctx.waitUntil(this.env.DIRECTORY.getByName("private-clients-" + state.scope).unregister(state.id, state.generation));
    }
    this.ctx.waitUntil(this.scheduleCleanup());
  }

  private async scheduleCleanup(): Promise<void> {
    if (await this.ctx.storage.getAlarm() === null) await this.ctx.storage.setAlarm(Date.now() + 30000);
  }

  async alarm(): Promise<void> {
    const sockets = this.ctx.getWebSockets().filter(socket => socket.readyState === WebSocket.OPEN);
    if (!sockets.length) { await this.ctx.storage.deleteAll(); return; }
    let pendingController = false;
    for (const socket of sockets) {
      const state = socket.deserializeAttachment() as SocketState;
      if (state.role !== "controller" || this.ctx.getWebSockets(`channel:${state.channel}`).length === 2) continue;
      if (Date.now() - state.created > 30000) this.close(socket, "Connection timed out");
      else pendingController = true;
    }
    if (pendingController) await this.ctx.storage.setAlarm(Date.now() + 30000);
  }
}
