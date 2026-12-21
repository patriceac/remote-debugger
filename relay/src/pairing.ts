import { DurableObject } from "cloudflare:workers";
import { installPage, receiverApk } from "./install";

const noStore = { "Cache-Control": "no-store" };
const error = (status: number) => Response.json({ ok: false }, { status, headers: noStore });
const isSecret = (s: unknown): s is string => typeof s === "string" && /^[A-F0-9]{64}$/.test(s);
const randomSecret = () => Array.from(crypto.getRandomValues(new Uint8Array(32)),
  byte => byte.toString(16).padStart(2, "0")).join("").toUpperCase();
const validName = (s: unknown): s is string => typeof s === "string" && s.trim().length > 0 && s.length <= 64 &&
  !/[\p{Cc}\p{Cs}\p{Zl}\p{Zp}\u202a-\u202e\u2066-\u2069]/u.test(s);
const isObject = (o: unknown): o is Record<string, unknown> => !!o && typeof o === "object" && !Array.isArray(o);
type Auth = {
  authorize(raw: string, start?: string): Promise<number>;
  actor(): string;
  hash(s: string): Promise<string>;
  controllerKey(spki: string): Promise<CryptoKey>;
};

export async function readBody(request: Request, limit: number): Promise<string | null> {
  if (!request.body || Number(request.headers.get("Content-Length")) > limit) return null;
  const data = new Uint8Array(limit);
  let length = 0;
  try {
    for await (const chunk of request.body) {
      if (length + chunk.length > limit) return null;
      data.set(chunk, length);
      length += chunk.length;
    }
    return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(data.subarray(0, length));
  } catch { return null; }
}

async function validKey(key: unknown, auth: Auth): Promise<boolean> {
  if (typeof key !== "string" || key.length !== 124 || !/^MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE[A-Za-z0-9+/]+==$/.test(key)) return false;
  try { await auth.controllerKey(key); return btoa(atob(key)) === key; }
  catch { return false; }
}

async function validEnvelope(envelope: unknown, auth: Auth, delegation: string | null): Promise<boolean> {
  if (!isObject(envelope) || new TextEncoder().encode(JSON.stringify(envelope)).length > 8192 ||
      envelope.format !== "RemoteDebugger.MobileEnrollment.v1" ||
      !await validKey(envelope.ephemeralKey, auth) ||
      typeof envelope.nonce !== "string" || !/^[A-Za-z0-9+/]{16}$/.test(envelope.nonce) ||
      typeof envelope.signature !== "string" || !/^[A-Za-z0-9+/]{86}==$/.test(envelope.signature) ||
      typeof envelope.ciphertext !== "string" || envelope.ciphertext.length % 4 !== 0 ||
      !/^[A-Za-z0-9+/]{22,}={0,2}$/.test(envelope.ciphertext)) return false;
  // The issuer must match the controller proof. The phone checks the encrypted
  // role against the approval and accepts only receiver grants from a phone.
  if (!delegation) return envelope.mobile === undefined;
  const mobile = envelope.mobile;
  const approved = JSON.parse(new TextDecoder().decode(Uint8Array.from(atob(delegation), c => c.charCodeAt(0))));
  return isObject(mobile) && mobile.publicKey === approved.publicKey && mobile.signature === approved.signature &&
    mobile.expiresUnix === approved.expiresUnix && mobile.relayBinding === approved.relayBinding;
}

export type PairingInput = { issuer: string; secret: string; name: string; publicKey: string; encryptionKey: string; fingerprint: string | null;
  code: string; challenge: string; token: string; envelope: string; controllerPairing: boolean; controllerExpiresUnix: number; existing?: string[] };
export type PairingResult = number | { state?: string; name?: string | null; code?: string; expiresUnix?: number; ok?: boolean;
  approvedFingerprint?: string | null; controllerPairing?: boolean; controller?: boolean;
  publicKey?: string; encryptionKey?: string; challenge?: string | null; envelope?: Record<string, string | Record<string, string | number>> };
const signed = new Set(["invite", "claim", "poll", "approve", "installer"]);
const open = new Set(["start", "scan", "status", "cancel"]);

export async function pairingRequest(request: Request, env: Env, scope: string, auth: Auth): Promise<Response> {
  const url = new URL(request.url);
  const download = url.pathname === "/install";
  const action = download ? "download" : url.pathname.slice("/v1/pair/".length);
  if (!download && !signed.has(action) && !open.has(action)) return error(404);
  if (download && request.method === "GET") return installPage(request);
  if (request.method !== "POST") return error(405);
  const raw = await readBody(request, download ? 80 : action === "approve" ? 8800 : 2048);
  if (raw === null) return error(413);
  if (signed.has(action)) {
    if (url.search !== "?sha256=" + (await auth.hash(raw)).toUpperCase()) return error(403);
    const status = await auth.authorize(raw);
    if (status !== 204) return error(status);
  } else if (url.search) return error(400);
  const data = parse(raw, download);
  if (!data) return error(400);
  if (action !== "installer" && !download && !isSecret(data.secret)) return error(400);
  if (["start", "invite", "claim"].includes(action) && !validName(data.name)) return error(400);
  if (action === "start") {
    if (data.publicKey === data.encryptionKey || !isSecret(data.fingerprint) ||
        !await validKey(data.publicKey, auth) || !await validKey(data.encryptionKey, auth)) return error(400);
    const status = await auth.authorize(raw, data.fingerprint);
    if (status !== 204) return error(status);
  }
  if (action === "claim" && (typeof data.code !== "string" || !/^\d{6}$/.test(data.code))) return error(400);
  if ((action === "scan" || download) && !isSecret(data.token)) return error(400);
  const delegated = request.headers.has("X-Controller-Delegation");
  if (action === "approve") {
    if (delegated && data.controller === true) return error(403);
    if ((data.controller !== undefined && typeof data.controller !== "boolean") ||
        (data.controller ? !Number.isSafeInteger(data.controllerExpiresUnix) || Number(data.controllerExpiresUnix) <= 0 : !!data.controllerExpiresUnix) ||
        !isSecret(data.challenge) || !await validEnvelope(data.envelope, auth, request.headers.get("X-Controller-Delegation"))) return error(400);
  }

  const ticket = action === "invite" || action === "installer" ? randomSecret() : "";
  const token = ticket || (action === "scan" || download ? String(data.token) : "");
  const input: PairingInput = {
    issuer: signed.has(action) ? auth.actor() : "",
    secret: isSecret(data.secret) ? await auth.hash(data.secret) : "",
    token: token ? await auth.hash((download || action === "installer" ? "install:" : "invite:") + token) : "",
    name: validName(data.name) ? data.name.trim() : "",
    fingerprint: action === "start" && isSecret(data.fingerprint) ? data.fingerprint : null,
    publicKey: action === "start" ? String(data.publicKey) : "", encryptionKey: action === "start" ? String(data.encryptionKey) : "",
    code: action === "claim" ? String(data.code) : "", challenge: action === "approve" ? String(data.challenge) : "",
    envelope: action === "approve" ? JSON.stringify(data.envelope) : "",
    controllerPairing: action === "start" && data.controllerPairing === true,
    controllerExpiresUnix: action === "approve" && data.controller === true ? Number(data.controllerExpiresUnix) : 0
  };
  const ip = await auth.hash(request.headers.get("CF-Connecting-IP") ?? "local");
  const result = input.issuer && action !== "poll"
    ? await env.DIRECTORY.getByName("private-clients-" + scope).signedPair(scope, action, input, ip, delegated)
    : await env.PAIRING.getByName(scope).run(action, input, ip);
  if (typeof result === "number") return download ? installPage(request, result) : error(result);
  if (download) return receiverApk(request, env.ANDROID_RELEASE);
  return Response.json(ticket ? { token: ticket, ...result } : result, { headers: noStore });
}

function parse(raw: string, download: boolean): Record<string, unknown> | null {
  if (download) return { token: new URLSearchParams(raw).get("token") };
  try { const data = JSON.parse(raw); return isObject(data) ? data : null; }
  catch { return null; }
}

type Phone = { receiver: string; phone: string; publicKey: string; encryptionKey: string; device: string; issuer: string; supportsController: number; grantsControl: number;
  controller: string | null; host: string | null; challenge: string | null; envelope: string | null; expires: number };
type Ticket = { owner: string | null; name: string; used: number; expires: number; issuer: string };
const nowSeconds = () => Math.floor(Date.now() / 1000);

// One private room per protected relay scope. Raw polling and invitation
// secrets never reach storage. The whole match runs in one SQLite transaction.
export class PairingRoom extends DurableObject<Env> {
  private get sql() { return this.ctx.storage.sql; }
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.sql.exec(`CREATE TABLE IF NOT EXISTS pairs (receiver TEXT PRIMARY KEY, code TEXT UNIQUE, phone TEXT,
      publicKey TEXT, encryptionKey TEXT, controller TEXT UNIQUE, host TEXT, challenge TEXT, envelope TEXT, expires INTEGER);
      CREATE TABLE IF NOT EXISTS tickets (token TEXT PRIMARY KEY, owner TEXT UNIQUE, name TEXT, used INTEGER, expires INTEGER);
      CREATE TABLE IF NOT EXISTS limits (bucket TEXT PRIMARY KEY, hits INTEGER, expires INTEGER)`);
    // Drop short-lived pre-cutover attempts with unverified receiver identities.
    if (!this.sql.exec<{ name: string }>("PRAGMA table_info(pairs)").toArray().some(column => column.name === "device")) {
      this.sql.exec("DELETE FROM pairs; DELETE FROM tickets; ALTER TABLE pairs ADD COLUMN device TEXT; " +
        "ALTER TABLE pairs ADD COLUMN issuer TEXT; ALTER TABLE tickets ADD COLUMN issuer TEXT");
    }
    if (!this.sql.exec<{ name: string }>("PRAGMA table_info(pairs)").toArray().some(column => column.name === "supportsController"))
      this.sql.exec("ALTER TABLE pairs ADD COLUMN supportsController INTEGER DEFAULT 0; ALTER TABLE pairs ADD COLUMN grantsControl INTEGER DEFAULT 0");
  }

  private purge(now: number) {
    for (const table of ["pairs", "tickets", "limits"]) this.sql.exec(`DELETE FROM ${table} WHERE expires <= ?`, now);
  }

  async alarm() {
    this.purge(nowSeconds());
    if (this.sql.exec("SELECT 1 FROM limits UNION ALL SELECT 1 FROM pairs UNION ALL SELECT 1 FROM tickets LIMIT 1").toArray().length)
      await this.ctx.storage.setAlarm(Date.now() + 60000);
  }

  private allowed(bucket: string, max: number, now: number): boolean {
    return this.sql.exec<{ hits: number }>(`INSERT INTO limits VALUES (?, 1, ?)
      ON CONFLICT(bucket) DO UPDATE SET hits = hits + 1 RETURNING hits`, bucket, now + 60).one().hits <= max;
  }

  revoke(fingerprint: string) {
    this.sql.exec("DELETE FROM pairs WHERE device=? OR issuer=?", fingerprint, fingerprint);
    this.sql.exec("DELETE FROM tickets WHERE issuer=?", fingerprint);
  }

  async run(action: string, input: PairingInput, ip: string): Promise<PairingResult> {
    if (await this.ctx.storage.getAlarm() === null) await this.ctx.storage.setAlarm(Date.now() + 60000);
    return this.ctx.storage.transactionSync(() => {
      const now = nowSeconds();
      this.purge(now);
      const max = action === "status" || action === "poll" ? 240 : action === "cancel" ? 40 : 10;
      if (!this.allowed(action, max * 10, now) || !this.allowed(action + ip, max, now)) return 429;
      return this.execute(action, input, now);
    });
  }

  private execute(action: string, input: PairingInput, now: number): PairingResult {
    const { secret, token, name, publicKey, encryptionKey, code, challenge, envelope } = input;
    const findPhone = (key: string) => this.sql.exec<Phone>("SELECT * FROM pairs WHERE receiver=? OR controller=?", key, key).toArray()[0];
    const invitation = (key: string) => this.sql.exec<Ticket>("SELECT * FROM tickets WHERE owner=?", key).toArray()[0];
    const ok = { ok: true };
    if (action === "installer") {
      this.sql.exec("INSERT INTO tickets VALUES (?, NULL, NULL, 0, ?, ?)", token, now + 900, input.issuer);
      return { expiresUnix: now + 900 };
    }
    if (action === "download")
      return this.sql.exec("DELETE FROM tickets WHERE token=? AND owner IS NULL AND used=0 RETURNING token", token).toArray().length ? ok : 410;

    const current = findPhone(secret);
    if (action === "start") {
      if (current || invitation(secret)) return 409;
      for (;;) {
        const n = crypto.getRandomValues(new Uint32Array(1))[0];
        if (n >= 4294000000) continue; // Uniform six-digit codes.
        const candidate = (n % 1000000).toString().padStart(6, "0");
        if (this.sql.exec(`INSERT OR IGNORE INTO pairs (receiver,code,phone,publicKey,encryptionKey,expires,device,supportsController)
          VALUES (?,?,?,?,?,?,?,?) RETURNING code`, secret, candidate, name, publicKey, encryptionKey, now + 300, input.fingerprint, Number(input.controllerPairing)).toArray().length)
          return { code: candidate, expiresUnix: now + 300 };
      }
    }
    if (action === "invite") {
      if (current) return 409;
      this.sql.exec("INSERT OR REPLACE INTO tickets VALUES (?,?,?,0,?,?)", token, secret, name, now + 60, input.issuer);
      return { expiresUnix: now + 60 };
    }
    if (action === "cancel") {
      this.sql.exec("DELETE FROM tickets WHERE owner=?", secret);
      this.sql.exec("DELETE FROM pairs WHERE receiver=? OR (controller=? AND envelope IS NULL)", secret, secret);
      return ok;
    }
    if (action === "claim" || action === "scan") {
      const scan = action === "scan";
      const ticket = scan ? this.sql.exec<Ticket>("SELECT * FROM tickets WHERE token=?", token).toArray()[0] : null;
      if (scan && !ticket) return 404;
      if (ticket?.used) return 409;
      const receiver = scan ? current : this.sql.exec<Phone>("SELECT * FROM pairs WHERE code=?", code).toArray()[0];
      if (!receiver || (scan && receiver.receiver !== secret)) return 404;
      if (receiver.controller || (!scan && current)) return 409;
      const controller = ticket?.owner ?? secret;
      this.sql.exec("UPDATE tickets SET owner=NULL, name=NULL, used=1 WHERE owner=?", controller);
      this.sql.exec("UPDATE pairs SET controller=?, host=?, challenge=?, expires=?, issuer=? WHERE receiver=?",
        controller, ticket?.name ?? name, randomSecret(), now + 120, ticket?.issuer ?? input.issuer, receiver.receiver);
      return ok;
    }
    if (action === "approve") {
      if (!current || current.controller !== secret || current.issuer !== input.issuer) return 404;
      if (current.envelope || current.challenge !== challenge || (input.controllerExpiresUnix && !current.supportsController) ||
          (input.existing && !input.existing.includes(current.device))) return 409;
      this.sql.exec("UPDATE pairs SET envelope=?, grantsControl=?, expires=? WHERE controller=?", envelope, Number(!!input.controllerExpiresUnix), now + 120, secret);
      return { approvedFingerprint: current.device, name: current.phone, publicKey: current.publicKey };
    }
    const poll = action === "poll";
    if (poll && invitation(secret)?.issuer === input.issuer) return { state: "waiting" };
    if (poll && current?.issuer !== input.issuer) return 404;
    if (!current || (poll ? current.controller : current.receiver) !== secret) return 404;
    if (current.envelope) return poll ? { state: "approved" } : {
      state: "approved", controller: current.grantsControl ? true : undefined, envelope: JSON.parse(current.envelope)
    };
    if (!current.controller) return { state: "waiting" };
    return { state: "matched", name: poll ? current.phone : current.host, publicKey: current.publicKey,
      encryptionKey: current.encryptionKey, challenge: current.challenge, expiresUnix: current.expires,
      controllerPairing: poll && current.supportsController ? true : undefined };
  }
}
