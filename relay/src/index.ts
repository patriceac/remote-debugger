import { DurableObject } from "cloudflare:workers";
import { pairingRequest, readBody, type PairingInput } from "./pairing";
export { PairingRoom } from "./pairing";

type RelayEnv = Env & {
  ACCESS_KEY?: string; PROTECTED_ACCESS_KEY?: string; CONTROLLER_PUBLIC_KEY?: string;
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
  fingerprint?: string;
  mobile?: boolean;
  automaticWan?: boolean;
  scope?: string;
  id?: string;
};
const unavailable = () => new Response("Session unavailable", { status: 404 });
const validId = (s: string) => /^[A-F0-9]{16}$/.test(s);
const validKey = (s: string) => /^[a-fA-F0-9]{64}$/.test(s);
type Device = { fingerprint: string; name: string; platform: "android" | "windows" };
type RosterChange = { remove: string } | { add: Device } | { observed: Device[] };
type MobileGrant = { key: string; expires: number };
const grantLifetime = 90 * 86400;
const validFingerprint = (value: unknown): value is string => typeof value === "string" && /^[A-F0-9]{64}$/.test(value);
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
function parseRoster(body: Record<string, unknown>): RosterChange | null {
  if (!body || typeof body !== "object" || Array.isArray(body)) return null;
  if (body.controllerFingerprint !== undefined && !validFingerprint(body.controllerFingerprint)) return null;
  const keys = Object.keys(body).filter(field => field !== "controllerFingerprint");
  if (!keys.length) return { observed: [] };
  if (keys.length !== 1) return null;
  const field = keys[0], value = body[field];
  if (field === "remove") return validFingerprint(value) ? { remove: value } : null;
  if (field === "add") {
    if (!value || typeof value !== "object" || !("fingerprint" in value) || !("name" in value) || !("platform" in value)) return null;
    const item = device(value.fingerprint, value.name, value.platform);
    return item && { add: item };
  }
  if ((field !== "observed" && field !== "known") || !Array.isArray(value) || value.length > 128) return null;
  const observed: Device[] = [];
  for (const row of value) {
    const item = device(row?.fingerprint, row?.name, row?.platform);
    if (!item) return null;
    // Older controllers send their complete local history. Treat it as a read.
    if (field === "observed") observed.push(item);
  }
  return { observed };
}
const hex = (bytes: ArrayBuffer) => Array.from(new Uint8Array(bytes), b => b.toString(16).padStart(2, "0")).join("");
const hash = async (value: string) => hex(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(value)));
const equalSecret = (left: string, right?: string) => !!right && left.length === right.length &&
  crypto.subtle.timingSafeEqual(new TextEncoder().encode(left), new TextEncoder().encode(right));

const bytes = (value: string) => Uint8Array.from(atob(value), c => c.charCodeAt(0));
const text = (value: string) => new TextEncoder().encode(value);
const controllerKey = (publicKey: string) =>
  crypto.subtle.importKey("spki", bytes(publicKey), { name: "ECDSA", namedCurve: "P-256" }, false, ["verify"]);
const verifyController = (key: CryptoKey, signature: string, message: string) =>
  crypto.subtle.verify({ name: "ECDSA", hash: "SHA-256" }, key, bytes(signature), text(message));

async function delegatedKey(header: string, authority: CryptoKey, relayBinding: string, approvedKeySha256: string) {
  if (header.length > 1024 || !validKey(approvedKeySha256)) return null;
  const { publicKey, expiresUnix, relayBinding: binding, signature } = JSON.parse(new TextDecoder().decode(bytes(header)));
  const now = Math.floor(Date.now() / 1000);
  if (typeof publicKey !== "string" || publicKey.length !== 124 ||
    !Number.isSafeInteger(expiresUnix) || expiresUnix <= now || expiresUnix > now + grantLifetime + 300 ||
    binding !== relayBinding || typeof signature !== "string" || signature.length !== 88) return null;
  if (hex(await crypto.subtle.digest("SHA-256", bytes(publicKey))) !== approvedKeySha256.toLowerCase()) return null;
  const message = `RemoteDebugger.MobileController.v2|${publicKey}|${expiresUnix}|${binding}`;
  if (!await verifyController(authority, signature, message)) return null;
  return { key: await controllerKey(publicKey), grant: { key: approvedKeySha256.toUpperCase(), expires: Number(expiresUnix) } };
}

async function authorizeController(request: Request, env: RelayEnv, credential: string, scope: string, fingerprint?: string): Promise<number> {
  const time = request.headers.get("X-Controller-Time") ?? "";
  const nonce = request.headers.get("X-Controller-Nonce") ?? "";
  const proof = request.headers.get("X-Controller-Proof") ?? "";
  if (!/^\d{10,12}$/.test(time) || Math.abs(Date.now() - Number(time) * 1000) > 60000 || !validKey(nonce) || proof.length > 256) return 403;
  try {
    const url = new URL(request.url);
    const target = (await hash(credential.toUpperCase())).toUpperCase();
    const binary = (await hash(time + "\n" + url.pathname + url.search)).toUpperCase();
    const authority = await controllerKey(env.CONTROLLER_PUBLIC_KEY ?? controllerPublicKey);
    const delegation = request.headers.get("X-Controller-Delegation");
    const mobile = delegation == null ? null : await delegatedKey(delegation, authority, target, env.MOBILE_CONTROLLER_KEY_SHA256 ?? "");
    if (delegation !== null && !mobile) return 403;
    const message = `RemoteDebugger.UpdateAdmin.v1|${nonce.toUpperCase()}|${target}|support.relay|${binary}`;
    if (!await verifyController(mobile?.key ?? authority, proof, message)) return 403;
    return env.DIRECTORY.getByName(scope === "legacy" ? "private-clients" : `private-clients-${scope}`)
      .consumeControllerNonce(nonce.toUpperCase(), Number(time) * 1000 + 60000, fingerprint, scope === "legacy" ? undefined : mobile?.grant);
  } catch { return 403; }
}

export default {
  async fetch(request: Request, env: RelayEnv): Promise<Response> {
    const url = new URL(request.url);
    if (request.method === "GET" && url.pathname === "/health")
      return Response.json({ ok: true, protocol: env.PROTOCOL, securityMigration: 1, mobileController: 2 });
    const authorization = request.headers.get("Authorization") ?? "";
    const credential = authorization.startsWith("Bearer ") ? authorization.slice(7) : "";
    if (url.pathname === "/install" || url.pathname.startsWith("/v1/pair/")) {
      if (!env.PROTECTED_ACCESS_KEY || !validKey(env.PROTECTED_ACCESS_KEY)) return unavailable();
      const scope = await hash(env.PROTECTED_ACCESS_KEY);
      return pairingRequest(request, env, scope, {
        hash, controllerKey,
        authorize: async () => validKey(credential) && equalSecret(credential, env.PROTECTED_ACCESS_KEY)
          && (await authorizeController(request, env, credential, scope)) === 204
      });
    }
    if (url.pathname === "/v1/access") {
      const reply = (status: number) => new Response(null, { status, headers: { "Cache-Control": "no-store" } });
      if (request.method !== "POST") return reply(405);
      if (!validKey(credential)) return reply(401);
      if (!equalSecret(credential, env.PROTECTED_ACCESS_KEY)) return reply(equalSecret(credential, env.ACCESS_KEY) ? 403 : 401);
      const raw = await readBody(request, 256);
      if (raw === null) return reply(413);
      let body;
      try { body = JSON.parse(raw); } catch { return reply(400); }
      if (url.search || !validFingerprint(body?.fingerprint) || (body.mobile !== undefined && typeof body.mobile !== "boolean") ||
          Object.keys(body).some(k => k !== "fingerprint" && k !== "mobile")) return reply(400);
      const directory = env.DIRECTORY.getByName("private-clients-" + await hash(credential));
      return reply(await directory.access(body.fingerprint, body.mobile === true));
    }
    if (!validKey(credential)) return new Response("Unauthorized", { status: 401 });
    const scope = equalSecret(credential, env.PROTECTED_ACCESS_KEY) ? await hash(credential)
      : equalSecret(credential, env.ACCESS_KEY) ? "legacy" : null;
    if (!scope)
      return new Response("Unauthorized", { status: 401 });
    if (url.pathname === "/v1/roster") {
      const headers = { "Cache-Control": "no-store" };
      if (request.method !== "POST") return new Response(null, { status: 405, headers });
      if (scope === "legacy") return new Response(null, { status: 403, headers });
      const raw = await readBody(request, 128 * 1024);
      if (raw === null) return new Response(null, { status: 413, headers });
      if (url.search !== "?sha256=" + (await hash(raw)).toUpperCase()) return new Response(null, { status: 403, headers });
      let body;
      try { body = JSON.parse(raw); } catch { return new Response(null, { status: 400, headers }); }
      const change = parseRoster(body);
      if (!change) return new Response(null, { status: 400, headers });
      const status = await authorizeController(request, env, credential, scope, body.controllerFingerprint);
      if (status !== 204) return new Response(null, { status, headers });
      const devices = await env.DIRECTORY.getByName("private-clients-" + scope).roster(scope, change, request.headers.has("X-Controller-Delegation"));
      if (!devices) return new Response(null, { status: 403, headers });
      return Response.json({ devices }, { headers });
    }
    if (url.pathname === "/v1/android/latest.json" || url.pathname === "/v1/android/latest.apk") {
      const headers = new Headers({ "Cache-Control": "no-store" });
      if (scope === "legacy") return new Response(null, { status: 403, headers });
      if (request.method !== "GET") return new Response(null, { status: 405, headers });
      const apk = url.pathname.endsWith(".apk");
      const asset = await env.ANDROID_RELEASE.fetch(new Request(new URL(apk ? "/latest.apk" : "/latest.json", url), { redirect: "manual" }));
      if (asset.status !== 200) return new Response(null, { status: 404, headers });
      headers.set("Content-Type", apk ? "application/vnd.android.package-archive" : "application/json");
      return new Response(asset.body, { headers });
    }
    const controllerRequest = url.pathname === "/v1/clients" || /^\/v1\/sessions\/[A-F0-9]{16}\/connect$/.test(url.pathname);
    if (controllerRequest && (request.method !== "GET" || await authorizeController(request, env, credential, scope) !== 204))
      return new Response("Controller authorization required", { status: 403 });
    if (request.method === "GET" && url.pathname === "/v1/clients")
      return Response.json(await env.DIRECTORY.getByName(scope === "legacy" ? "private-clients" : `private-clients-${scope}`).list(scope), {
        headers: { "Cache-Control": "no-store" }
      });
    if (request.method !== "GET" || request.headers.get("Upgrade")?.toLowerCase() !== "websocket")
      return new Response("WebSocket required", { status: 426 });
    const parts = url.pathname.split("/");
    if (parts.length < 5 || parts[1] !== "v1" || parts[2] !== "sessions" || !validId(parts[3]))
      return unavailable();
    const action = parts.slice(4).join("/");
    if (action !== "agent" && action !== "connect" && !/^channels\/[a-f0-9]{32}$/.test(action))
      return unavailable();
    // Overwrite any caller-supplied scope. Old installers cannot discover or
    // open channels to a protected registration, even if they know its ID.
    const forwarded = new Request(request);
    forwarded.headers.delete("X-Controller-Delegation");
    forwarded.headers.set("X-Access-Scope", scope);
    forwarded.headers.set("X-Controller-Verified", controllerRequest ? "true" : "false");
    forwarded.headers.set("X-Verified-Mobile", controllerRequest && request.headers.has("X-Controller-Delegation") ? "true" : "false");
    return env.SESSIONS.getByName(parts[3]).fetch(forwarded);
  }
} satisfies ExportedHandler<RelayEnv>;

// The live directory holds temporary routing IDs. The separate roster stores
// only device identities and display metadata, never routes or credentials.
export class ClientDirectory extends DurableObject<RelayEnv> {
  private revision = 0;
  private rosterReady = false;
  private recovered = false;
  private cache?: { scope: string; expires: number; clients: { id: string; name: string; fingerprint?: string }[] };
  constructor(ctx: DurableObjectState, env: RelayEnv) {
    super(ctx, env);
    ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS clients (id TEXT PRIMARY KEY, registered INTEGER NOT NULL, generation TEXT NOT NULL DEFAULT '')");
    ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS controller_nonces (nonce TEXT PRIMARY KEY, expires INTEGER NOT NULL)");
    if (!ctx.storage.sql.exec<{ name: string }>("PRAGMA table_info(clients)").toArray().some(column => column.name === "generation"))
      ctx.storage.sql.exec("ALTER TABLE clients ADD COLUMN generation TEXT NOT NULL DEFAULT ''");
  }

  consumeControllerNonce(nonce: string, expires: number, fingerprint?: string, mobile?: MobileGrant): number {
    const now = Date.now();
    if (!validKey(nonce) || expires <= now || expires > now + 120000) return 403;
    this.ctx.storage.sql.exec("DELETE FROM controller_nonces WHERE expires <= ?", now);
    if (!this.ctx.storage.sql.exec("INSERT OR IGNORE INTO controller_nonces VALUES (?, ?)", nonce, expires).rowsWritten) return 403;
    if (!mobile) return fingerprint && this.removed(fingerprint) ? 410 : 204;

    // A verified, body-bound roster proof is the only way to link this key to a receiver.
    if (fingerprint) this.history.exec("INSERT OR IGNORE INTO mobile_controllers VALUES (?, ?, 0)", mobile.key, fingerprint);
    const saved = this.mobileController(mobile.key);
    if (!saved || (fingerprint && saved.fingerprint !== fingerprint)) return 403;
    // The v2 issuer always signs an expiry 90 days after issuance. Only a
    // newer admin grant presented with the original binding can lift a ban.
    if (mobile.expires < saved.expires || mobile.expires <= saved.cutoff || (!fingerprint && saved.expires <= saved.cutoff))
      return this.removed(saved.fingerprint) ? 410 : 403;
    if (mobile.expires > saved.expires) {
      this.history.exec("UPDATE mobile_controllers SET expires=? WHERE keyid=?", mobile.expires, mobile.key);
      if (fingerprint && saved.cutoff) this.history.exec("DELETE FROM roster_removed WHERE fingerprint=?", fingerprint);
    }
    return 204;
  }

  private get history() {
    if (!this.rosterReady) {
      this.ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS roster (fingerprint TEXT PRIMARY KEY, name TEXT, platform TEXT, seen INTEGER)");
      this.ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS roster_removed (fingerprint TEXT PRIMARY KEY) WITHOUT ROWID");
      this.ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS mobile_controllers (keyid TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, expires INTEGER NOT NULL)");
      // Retain a cutoff for a removed phone even before its first signed binding.
      this.ctx.storage.sql.exec("CREATE TABLE IF NOT EXISTS mobile_cutoffs (fingerprint TEXT PRIMARY KEY, expires INTEGER NOT NULL)");
      this.ctx.storage.sql.exec("INSERT OR IGNORE INTO mobile_cutoffs SELECT fingerprint, ? FROM roster_removed",
        Math.floor(Date.now() / 1000) + grantLifetime);
      this.rosterReady = true;
    }
    return this.ctx.storage.sql;
  }

  private removed(fingerprint: string) {
    return this.history.exec("SELECT 1 FROM roster_removed WHERE fingerprint=?", fingerprint.toUpperCase()).toArray().length > 0;
  }

  private mobileController(key: string) {
    return this.history.exec<{ fingerprint: string; expires: number; cutoff: number }>(
      "SELECT c.fingerprint,c.expires,coalesce(r.expires,0) cutoff FROM mobile_controllers c LEFT JOIN mobile_cutoffs r USING (fingerprint) WHERE keyid=?", key).toArray()[0];
  }

  private mobileActive() {
    const grant = this.mobileController(this.env.MOBILE_CONTROLLER_KEY_SHA256?.toUpperCase() ?? "");
    return !!grant && grant.expires > Math.max(grant.cutoff, Math.floor(Date.now() / 1000));
  }

  access(fingerprint: string, mobile = false, session?: { id: string; generation: string }): number {
    if (!validKey(fingerprint) || this.removed(fingerprint)) return 410;
    if (session && !this.history.exec("SELECT 1 FROM clients WHERE id=? AND generation=?", session.id, session.generation).toArray().length) return 410;
    return mobile && !this.mobileActive() ? 403 : 204;
  }

  private remember(item: Device, seen: number) {
    if (this.removed(item.fingerprint)) return 0;
    return this.history.exec("INSERT INTO roster VALUES (?, ?, ?, ?) ON CONFLICT(fingerprint) DO UPDATE SET " +
      "name=excluded.name, platform=excluded.platform, seen=excluded.seen WHERE excluded.seen > roster.seen",
      item.fingerprint, item.name, item.platform, seen).rowsWritten;
  }

  private trimRoster() {
    this.history.exec("DELETE FROM roster WHERE rowid IN (SELECT rowid FROM roster ORDER BY seen DESC, rowid LIMIT -1 OFFSET 128)");
  }

  // Serialize approvals with removal. A challenge issued before removal cannot
  // arrive late and clear its marker, even if both requests race across objects.
  approvePhone(scope: string, input: PairingInput, ip: string, delegated: boolean): Promise<number> {
    return this.ctx.blockConcurrencyWhile(async () => {
      if (delegated && !this.mobileActive()) return 403;
      const result = await this.env.PAIRING.getByName(scope).run("approve", input, ip);
      if (typeof result === "number") return result;
      const item = device(result.approvedFingerprint, result.name, "android");
      if (item) {
        this.history.exec("DELETE FROM roster_removed WHERE fingerprint=?", item.fingerprint);
        if (this.history.exec("INSERT OR IGNORE INTO roster VALUES (?, ?, ?, ?)",
          item.fingerprint, item.name, item.platform, Date.now()).rowsWritten) this.trimRoster();
        this.cache = undefined; this.revision++;
      }
      return 200;
    });
  }

  async roster(scope: string, change: RosterChange, delegated = false): Promise<Device[] | null> {
    if (!this.recovered && !("remove" in change)) await this.list(scope);
    if (delegated && !this.mobileActive()) return null;
    const sql = this.history;
    if ("remove" in change) {
      const mobile = await this.ctx.blockConcurrencyWhile(async () => {
        await this.env.PAIRING.getByName(scope).revoke(change.remove);
        return this.ctx.storage.transactionSync(() => {
          sql.exec("DELETE FROM roster WHERE fingerprint=?", change.remove);
          sql.exec("INSERT OR IGNORE INTO roster_removed VALUES (?)", change.remove);
          this.cache = undefined; this.revision++;
          const grants = sql.exec<{ keyid: string; expires: number }>("SELECT keyid, expires FROM mobile_controllers WHERE fingerprint=?", change.remove).toArray();
          sql.exec("INSERT INTO mobile_cutoffs VALUES (?,?) ON CONFLICT(fingerprint) DO UPDATE SET expires=max(expires,excluded.expires)",
            change.remove, Math.max(Math.floor(Date.now() / 1000) + grantLifetime, ...grants.map(g => g.expires)));
          return grants.some(g => g.keyid === this.env.MOBILE_CONTROLLER_KEY_SHA256?.toUpperCase());
        });
      });
      const sessions = sql.exec<{ id: string }>("SELECT id FROM clients").toArray();
      await Promise.all(sessions.map(({ id }) => this.env.SESSIONS.getByName(id).revoke(scope, change.remove, mobile)));
    }
    return this.ctx.storage.transactionSync(() => {
      if ("add" in change) {
        this.remember(change.add, Date.now());
        this.trimRoster();
      } else if ("observed" in change) {
        let updated = 0;
        // A delayed LAN observation can fill a gap, never rename a registered peer.
        for (const item of change.observed) updated += this.remember(item, 0);
        if (updated) this.trimRoster();
      }
      return sql.exec<Device>("SELECT fingerprint, name, platform FROM roster ORDER BY seen DESC, rowid").toArray();
    });
  }

  register(id: string, generation = "", item: Device | null = null): boolean {
    if (item && this.removed(item.fingerprint)) return false;
    this.cache = undefined; this.revision++;
    const now = Date.now();
    this.ctx.storage.sql.exec("INSERT OR REPLACE INTO clients VALUES (?, ?, ?)", id, now, generation);
    const retired = this.ctx.storage.sql.exec<{ id: string; generation: string }>(
      "DELETE FROM clients WHERE id NOT IN (SELECT id FROM clients ORDER BY registered DESC, rowid DESC LIMIT 32) RETURNING id, generation").toArray();
    // Never leave a protected session connected beyond the reach of revocation.
    if (item) for (const old of retired) this.ctx.waitUntil(this.env.SESSIONS.getByName(old.id).retire(old.generation));
    if (item && this.remember(item, now)) this.trimRoster();
    return true;
  }

  unregister(id: string, generation: string): void {
    this.ctx.storage.sql.exec("DELETE FROM clients WHERE id = ? AND generation = ?", id, generation);
    this.cache = undefined; this.revision++;
  }

  async list(scope: string): Promise<{ id: string; name: string; fingerprint?: string }[]> {
    if (this.cache?.scope === scope && Date.now() < this.cache.expires) return this.cache.clients;
    const revision = this.revision;
    const rows = this.ctx.storage.sql.exec<{ id: string; generation: string; registered: number }>("SELECT id, generation, registered FROM clients").toArray();
    const clients = await Promise.all(rows.map(async ({ id, generation }) => {
      const peer = await this.env.SESSIONS.getByName(id).presence(scope);
      if (peer === null) this.ctx.storage.sql.exec("DELETE FROM clients WHERE id = ? AND generation = ?", id, generation);
      return peer ? { id, ...peer } : null;
    }));
    // Recover sockets already connected at rollout. New registrations save immediately.
    if (!this.recovered && scope !== "legacy" && revision === this.revision) {
      let updated = 0;
      clients.forEach((peer, i) => {
        const item = peer && liveDevice(peer.name, peer.fingerprint);
        if (item) updated += this.remember(item, rows[i].registered);
      });
      if (updated) this.trimRoster();
      this.recovered = true;
    }
    const result = clients.filter((client): client is { id: string; name: string; fingerprint?: string } =>
      client !== null && (scope === "legacy" || (!!client.fingerprint && !this.removed(client.fingerprint))));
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
    // Hibernating sockets can predate the enforcement of 0.9.3 removals.
    for (const socket of ctx.getWebSockets("agent")) {
      const state = socket.deserializeAttachment() as SocketState;
      if (!state.scope || state.scope === "legacy") continue;
      ctx.blockConcurrencyWhile(async () => {
        const directory = env.DIRECTORY.getByName("private-clients-" + state.scope);
        const controls = ctx.getWebSockets("controller");
        const status = !state.fingerprint || !state.id ? 410 : await directory.access(state.fingerprint,
          controls.some(control => control.deserializeAttachment()?.mobile === true), { id: state.id, generation: state.generation });
        if (status === 410) this.closePair(socket, "Access revoked");
        else for (const control of controls) {
          const controller = control.deserializeAttachment() as SocketState;
          if (controller.mobile === undefined || (controller.mobile && status !== 204))
            this.closePair(control, "Controller authorization required");
        }
      });
    }
  }

  retire(generation: string) {
    for (const agent of this.ctx.getWebSockets("agent"))
      if (agent.deserializeAttachment()?.generation === generation) this.closePair(agent, "Registration expired");
  }

  revoke(scope: string, fingerprint: string, mobile: boolean) {
    for (const agent of this.ctx.getWebSockets("agent")) {
      const state = agent.deserializeAttachment() as SocketState;
      if (state.scope !== scope) continue;
      if (state.fingerprint?.toUpperCase() === fingerprint) this.closePair(agent, "Access revoked");
      else if (mobile) for (const control of this.ctx.getWebSockets("controller"))
        if (control.deserializeAttachment()?.mobile !== false) this.closePair(control, "Controller authorization revoked");
    }
  }

  async fetch(request: Request): Promise<Response> {
    const action = new URL(request.url).pathname.split("/").slice(4).join("/");
    const scope = request.headers.get("X-Access-Scope");
    if (!scope) return unavailable();
    if (action === "agent") {
      let name = "";
      try { name = decodeURIComponent(request.headers.get("X-Computer-Name") ?? "").trim(); }
      catch { return new Response("Invalid computer name", { status: 400 }); }
      if (name.length > 128 || /[\x00-\x1f\x7f]/.test(name)) return new Response("Invalid computer name", { status: 400 });
      const fingerprint = request.headers.get("X-Computer-Fingerprint") ?? "";
      if (fingerprint && !validKey(fingerprint)) return new Response("Invalid computer identity", { status: 400 });
      const item = scope === "legacy" ? null : liveDevice(name, fingerprint);
      if (scope !== "legacy" && !item) return new Response("Missing computer identity", { status: 400 });
      const key = request.headers.get("X-Session-Key") ?? "";
      if (!validKey(key)) return unavailable();
      const owner = await hash(key);
      const id = new URL(request.url).pathname.split("/")[3], generation = crypto.randomUUID();
      const accepted = await this.ctx.blockConcurrencyWhile(async () => {
        const existing = await this.ctx.storage.get<string>("owner");
        const existingScope = await this.ctx.storage.get<string>("scope") ?? "legacy";
        if (existing && (existing !== owner || existingScope !== scope)) return 404;
        if (name && !await this.env.DIRECTORY.getByName(scope === "legacy" ? "private-clients" : `private-clients-${scope}`)
          .register(id, generation, item)) return 410;
        if (!existing) await this.ctx.storage.put({ owner, scope });
        return 101;
      });
      if (accepted !== 101) return new Response(null, { status: accepted });
      for (const socket of this.ctx.getWebSockets()) this.close(socket, "Agent reconnected");
      const [client, server] = Object.values(new WebSocketPair());
      this.accept(server, "agent", "", generation, scope, { name, fingerprint: fingerprint || undefined, id, automaticWan: request.headers.get("X-Automatic-WAN") === "1" });
      server.send(JSON.stringify({ type: "registered", publicIp: request.headers.get("CF-Connecting-IP") ?? "" }));
      return new Response(null, { status: 101, webSocket: client });
    }
    if ((await this.ctx.storage.get<string>("scope") ?? "legacy") !== scope) return unavailable();
    const agents = this.ctx.getWebSockets("agent").filter(s => s.readyState === WebSocket.OPEN);
    if (agents.length !== 1) return unavailable();
    const agent = agents[0].deserializeAttachment() as SocketState;
    const allowed = async (mobile: boolean) => scope === "legacy" || (!!agent.fingerprint && !!agent.id &&
      await this.env.DIRECTORY.getByName("private-clients-" + scope).access(agent.fingerprint, mobile, { id: agent.id, generation: agent.generation }) === 204 &&
      agents[0].readyState === WebSocket.OPEN);
    if (action === "connect") {
      if (request.headers.get("X-Controller-Verified") !== "true") return new Response("Controller authorization required", { status: 403 });
      if (this.ctx.getWebSockets("controller").length >= 12)
        return new Response("Session busy", { status: 429 });
      const mobile = request.headers.get("X-Verified-Mobile") === "true";
      if (!await allowed(mobile)) return unavailable();
      const channel = crypto.randomUUID().replaceAll("-", "");
      const [client, server] = Object.values(new WebSocketPair());
      this.accept(server, "controller", channel, agent.generation, scope, { mobile });
      // Only an opted-in host needs the verified channel's source. Never save it to the directory.
      const controllerIp = agent.automaticWan ? request.headers.get("CF-Connecting-IP") ?? "" : undefined;
      agents[0].send(JSON.stringify({ type: "open", channel, controllerIp }));
      await this.scheduleCleanup();
      return new Response(null, { status: 101, webSocket: client });
    }
    if (action.startsWith("channels/")) {
      const key = request.headers.get("X-Session-Key") ?? "";
      if (!validKey(key) || await hash(key) !== await this.ctx.storage.get<string>("owner")) return unavailable();
      const channel = action.slice("channels/".length);
      const pending = this.ctx.getWebSockets(`channel:${channel}`);
      if (pending.length !== 1 || pending[0].deserializeAttachment()?.role !== "controller") return unavailable();
      const controller = pending[0].deserializeAttachment() as SocketState;
      if (controller.generation !== agent.generation || (scope !== "legacy" && controller.mobile === undefined) ||
          !await allowed(controller.mobile === true) || pending[0].readyState !== WebSocket.OPEN) return unavailable();
      const [client, server] = Object.values(new WebSocketPair());
      this.accept(server, "stream", channel, controller.generation, scope, { mobile: controller.mobile });
      pending[0].send("ready");
      return new Response(null, { status: 101, webSocket: client });
    }
    return unavailable();
  }

  async presence(scope: string): Promise<{ name: string; fingerprint?: string } | null | undefined> {
    const socket = this.ctx.getWebSockets("agent").find(s => s.readyState === WebSocket.OPEN);
    if (!socket) return null;
    if ((await this.ctx.storage.get<string>("scope") ?? "legacy") !== scope) return undefined;
    const state = socket.deserializeAttachment() as SocketState;
    const lastSeen = this.ctx.getWebSocketAutoResponseTimestamp(socket)?.getTime() ?? state.created;
    return Date.now() - lastSeen < 60000 && state.name
      ? { name: state.name, ...(state.fingerprint ? { fingerprint: state.fingerprint } : {}) } : undefined;
  }

  private accept(socket: WebSocket, role: SocketState["role"], channel: string, generation: string, scope: string,
    details: Pick<SocketState, "name" | "fingerprint" | "id" | "automaticWan" | "mobile">): void {
    this.ctx.acceptWebSocket(socket, [role, `channel:${channel}`]);
    socket.serializeAttachment({ role, channel, created: Date.now(), window: Date.now(), bytes: 0, generation, scope, ...details } satisfies SocketState);
  }

  webSocketMessage(socket: WebSocket, message: string | ArrayBuffer): void {
    const state = socket.deserializeAttachment() as SocketState;
    if ((state.scope ?? "legacy") === "legacy" && !this.env.ACCESS_KEY) { this.closePair(socket, "Access retired"); return; }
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
    if (state.role === "agent" && state.id) {
      const scope = state.scope ?? "legacy";
      this.ctx.waitUntil(this.env.DIRECTORY.getByName(scope === "legacy" ? "private-clients" : `private-clients-${scope}`).unregister(state.id, state.generation));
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
