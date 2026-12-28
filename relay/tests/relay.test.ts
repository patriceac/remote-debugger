import { Buffer } from "node:buffer";
import { SELF } from "cloudflare:test";
import { evictDurableObject, runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import relay from "../src/index";
import { digest as sha256 } from "../src/device";
import { pc, phone, receiver, outsider, seed } from "./device-fixtures";

const key = "d".repeat(64), owner = "b".repeat(64);
const fixturePrivateKey = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg6MIKQCb9hd+6mwrTH6xla5DJkkCUn/dWn2VfBTxwQIyhRANCAATX0gmmV4xFew1daC+Co6KDNU443W146jewsX4zt8+cvaRsBZductNpiUvi+Klznv4SUzfSQHZuDzhehgNZZzZn";
const fixturePhonePrivateKey = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg5YEyNhPm/1dno5I/8S5kHS/5pyIBqGYrWDo/Gz4/2aOhRANCAAQxuzyBxn/+efRCdCTjEo9zQjXKf8eH4AMxaL1Q4/9KQ54b/h8JVBuMFy2x22FHAOqDLKwyuG4+GRkd3gSRj1ma";
const toBase64 = (bytes: ArrayBuffer) => btoa(String.fromCharCode(...new Uint8Array(bytes)));
const authority = () => crypto.subtle.importKey("pkcs8", Uint8Array.from(atob(fixturePrivateKey), c => c.charCodeAt(0)), { name: "ECDSA", namedCurve: "P-256" }, false, ["sign"]);
const digest = async (s: string) => Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(s))), b => b.toString(16).padStart(2, "0")).join("").toUpperCase();
async function signedHeaders(url: string, credential = key, time = Math.floor(Date.now() / 1000).toString(), sender?: CryptoKey) {
  const nonce = crypto.randomUUID().replaceAll("-", "").repeat(2).toUpperCase();
  const path = new URL(url).pathname + new URL(url).search;
  const message = `RemoteDebugger.UpdateAdmin.v1|${nonce}|${await digest(credential.toUpperCase())}|support.relay|${await digest(time + "\n" + path)}`;
  const signer = sender ?? await authority();
  const signature = new Uint8Array(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, signer, new TextEncoder().encode(message)));
  return { "X-Controller-Time": time, "X-Controller-Nonce": nonce, "X-Controller-Proof": btoa(String.fromCharCode(...signature)) };
}
const sockets: WebSocket[] = [];
const id = () => crypto.randomUUID().replaceAll("-", "").slice(0, 16).toUpperCase();
const receive = (ws: WebSocket) => new Promise<string | ArrayBuffer>((resolve, reject) => {
  ws.addEventListener("message", e => resolve(e.data as string | ArrayBuffer), { once: true });
  ws.addEventListener("close", () => reject(new Error("closed")), { once: true });
});
const alarmAt = (room: string) => runInDurableObject(env.SESSIONS.getByName(room), (_, state) => state.storage.getAlarm());

type Identity = typeof pc;
const secret = () => id().repeat(4);
const scope = (await digest(key)).toLowerCase();
const directory = env.DIRECTORY.getByName("private-clients-" + scope);

beforeEach(async () => {
  await runInDurableObject(directory, (_, state) => {
    const sql = state.storage.sql;
    sql.exec("DROP TABLE IF EXISTS software_parts; DROP TABLE IF EXISTS software_catalog; DROP TABLE IF EXISTS windows_presence; DROP TABLE IF EXISTS windows_jobs; DROP TABLE IF EXISTS windows_upgrade; DROP TABLE IF EXISTS windows_updaters; DROP TABLE IF EXISTS members; DROP TABLE IF EXISTS roster; DROP TABLE IF EXISTS roster_removed; " +
      "DROP TABLE IF EXISTS mobile_selection; DROP TABLE IF EXISTS mobile_controllers; DROP TABLE IF EXISTS mobile_cutoffs; DROP TABLE IF EXISTS device_grants; DROP TABLE IF EXISTS migration_pending");
    sql.exec("CREATE TABLE roster (fingerprint TEXT PRIMARY KEY, name TEXT, platform TEXT, seen INTEGER)");
    for (const row of seed) sql.exec("INSERT INTO roster VALUES (?,?,?,0)", row.fingerprint, row.name, row.platform);
  });
  await evictDurableObject(directory);
});
afterEach(() => { for (const ws of sockets.splice(0)) ws.close(); });

async function deviceHeaders(identity: Identity, url: string, body = "", session = "", time = String(Math.floor(Date.now() / 1000))) {
  const nonce = secret(), path = new URL(url).pathname + new URL(url).search;
  const message = ["RD.Device.1", body ? "POST" : "GET", path, await digest(body), time, nonce, session].join("\n");
  const alg = identity.rsa ? { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" } : { name: "ECDSA", namedCurve: "P-256", hash: "SHA-256" };
  const signer = await crypto.subtle.importKey("pkcs8", Uint8Array.from(atob(identity.privateKey), c => c.charCodeAt(0)), alg, false, ["sign"]);
  const signature = await crypto.subtle.sign(alg, signer, new TextEncoder().encode(message));
  return { "X-Device-Time": time, "X-Device-Nonce": nonce, "X-Device-Certificate": identity.certificate, "X-Device-Signature": toBase64(signature) };
}

async function post(path: string, data: object, actor: Identity, role = false) {
  const body = JSON.stringify(data), url = "https://relay/v1/" + path;
  const headers = { ...await deviceHeaders(actor, url, body), ...role && await signedHeaders(url) };
  return SELF.fetch(url, { method: "POST", headers, body });
}
const access = (identity: Identity, data: object = { fingerprint: identity.fingerprint }, role = false) => post("access", data, identity, role);
const grant = (target: Identity, controller = pc) => post("grant", { fingerprint: target.fingerprint }, controller, true);
const acceptGrant = (ticket: string, identity = receiver, mobile = false) => post("accept", { ticket, mobile }, identity);
const roster = async (change: object = {}, actor = pc) => post("roster?sha256=" + await digest(JSON.stringify(change)), change, actor, true);
async function devices(change: object = {}) {
  const result = await roster(change);
  expect(result.status).toBe(200);
  return (await result.json<{ devices: typeof seed }>()).devices;
}
const list = async () => {
  const url = "https://relay/v1/clients";
  return (await SELF.fetch(url, { headers: { ...await deviceHeaders(pc, url), ...await signedHeaders(url) } })).json();
};
const accept = (response: Response) => {
  expect(response.status).toBe(101);
  const socket = response.webSocket!; socket.binaryType = "arraybuffer"; socket.accept(); sockets.push(socket); return socket;
};
async function socketRequest(room: string, action: string, actor = action === "connect" ? pc : receiver,
    name = "PC", session = action === "connect" ? "" : owner, extra: Record<string, string> = {}) {
  const url = "https://relay/v1/sessions/" + room + "/" + action;
  const response = await SELF.fetch(url, { headers: {
    ...await deviceHeaders(actor, url, "", session), ...action === "connect" && await signedHeaders(url),
    Upgrade: "websocket", "X-Session-Key": session, "X-Computer-Name": encodeURIComponent(name),
    "X-Computer-Fingerprint": actor.fingerprint, "CF-Connecting-IP": "203.0.113.47", ...extra
  } });
  if (!response.webSocket) await response.arrayBuffer();
  return response;
}
async function connect(room: string, action: string, session?: string, name = "PC", automaticWan = false) {
  return accept(await socketRequest(room, action, undefined, name, session, { "X-Automatic-WAN": automaticWan ? "1" : "0" }));
}
async function pair(action: string, data: object, sign = false, changeBody?: string) {
  const body = JSON.stringify(data), url = "https://relay/v1/pair/" + action + (sign ? "?sha256=" + await digest(body) : "");
  const headers = sign ? { ...await signedHeaders(url), ...await deviceHeaders(pc, url, body) }
    : action === "start" ? await deviceHeaders(outsider, url, body) : {};
  return SELF.fetch(url, { method: "POST", headers, body: changeBody ?? body });
}
async function newPhone() {
  const publicKey = async () => {
    const keys = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]);
    return toBase64(await crypto.subtle.exportKey("spki", keys.publicKey));
  };
  return { fingerprint: outsider.fingerprint, secret: secret(), name: "P10P Yolande", publicKey: await publicKey(), encryptionKey: await publicKey() };
}
describe("phone setup", () => {
  it("binds controller approval to one matching code, challenge and exact signed body", async () => {
    const phone = await newPhone(), host = { secret: secret(), name: "PC" };
    const row = { name: phone.name, fingerprint: phone.fingerprint, platform: "android" };
    const old = { ...phone, secret: secret() };
    const previous = await (await pair("start", old)).json<{ code: string }>();
    await pair("claim", { ...host, code: previous.code }, true);
    await roster({ remove: phone.fingerprint });
    expect((await pair("status", old)).status).toBe(404);
    expect((await access(outsider)).status).toBe(410);
    expect((await pair("start", { ...phone, fingerprint: "bad" })).status).toBe(400);
    expect((await pair("start", { ...phone, publicKey: phone.encryptionKey })).status).toBe(400);
    expect((await pair("start", { ...phone, name: "P10P\nYolande" })).status).toBe(400);
    const { code } = await (await pair("start", phone)).json<{ code: string }>();
    expect(code).toMatch(/^\d{6}$/);
    const claim = { ...host, code };
    expect((await pair("claim", claim)).status).toBe(403);
    expect((await pair("claim", claim, true, JSON.stringify({ ...claim, name: "other" }))).status).toBe(403);
    expect((await pair("claim", claim, true)).status).toBe(200);
    expect((await pair("claim", { ...claim, secret: secret() }, true)).status).toBe(409);
    const state = await (await pair("status", { secret: phone.secret })).json<{ challenge: string }>();
    expect(state).toMatchObject({ state: "matched", name: host.name, challenge: expect.stringMatching(/^[A-F0-9]{64}$/) });
    expect(state).not.toHaveProperty("fingerprint");
    expect(await (await pair("poll", host, true)).json()).toEqual({ ...state, name: phone.name });
    const envelope = { format: "RemoteDebugger.MobileEnrollment.v1", ephemeralKey: phone.publicKey,
      nonce: btoa("n".repeat(12)), ciphertext: btoa("c".repeat(32)), signature: btoa("s".repeat(64)) };
    const approve = { secret: host.secret, challenge: state.challenge, envelope };
    expect((await pair("approve", { ...approve, controller: true, controllerExpiresUnix: Math.floor(Date.now() / 1000) + 600 }, true)).status).toBe(409);
    expect((await pair("approve", { ...approve, envelope: { ...envelope, ciphertext: "A".repeat(7900) } }, true)).status).toBe(400);
    expect((await pair("approve", { ...approve, challenge: secret() }, true)).status).toBe(409);
    expect(await devices({ observed: [row] })).not.toContainEqual(row);
    expect(await (await pair("approve", approve, true)).json()).toEqual({ ok: true });
    expect(await devices()).toContainEqual(row);
    expect((await access(outsider)).status).toBe(204);
    expect((await pair("approve", approve, true)).status).toBe(409);
    await pair("cancel", host);
    expect(await (await pair("status", phone)).json()).toEqual({ state: "approved", envelope });
    await pair("cancel", phone);
    expect((await pair("status", phone)).status).toBe(404);
  });

  it("lets Windows replace and renew only the matched controller while preserving receiver access", async () => {
    const signing = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]);
    const spki = await crypto.subtle.exportKey("spki", signing.publicKey);
    const publicKey = toBase64(spki), controllerKeySha256 = sha256(new Uint8Array(spki));
    const relayBinding = await digest(key.toUpperCase()), expires = Math.floor(Date.now() / 1000) + 3600;
    const self = { fingerprint: outsider.fingerprint, mobile: true, controllerKeySha256 };
    const fromMobile = async (path: string, data: object, expiresUnix = expires, actor = outsider) => {
      const body = JSON.stringify(data), url = "https://relay/v1/" + path + (path.includes("pair/") ? "?sha256=" + await digest(body) : "");
      const signature = toBase64(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, await authority(),
        new TextEncoder().encode(`RemoteDebugger.MobileController.v2|${publicKey}|${expiresUnix}|${relayBinding}`)));
      return SELF.fetch(url, { method: "POST", body, headers: {
        ...await deviceHeaders(actor, url, body), ...await signedHeaders(url, key, undefined, signing.privateKey),
        "X-Controller-Delegation": btoa(JSON.stringify({ publicKey, expiresUnix, relayBinding, signature }))
      } });
    };
    const select = async (controllerExpiresUnix: number) => {
      const target = { ...await newPhone(), controllerPairing: true, publicKey }, host = { name: "PC", secret: secret() };
      const { code } = await (await pair("start", target)).json<{ code: string }>();
      expect(await (await pair("claim", { ...host, code }, true)).json()).toEqual({ ok: true });
      const match = await (await pair("poll", host, true)).json<{ challenge: string }>();
      expect(match).toMatchObject({ controllerPairing: true, publicKey });
      const envelope = { format: "RemoteDebugger.MobileEnrollment.v1", ephemeralKey: target.encryptionKey,
        nonce: btoa("n".repeat(12)), ciphertext: btoa("c".repeat(32)), signature: btoa("s".repeat(64)) };
      const approval = { secret: host.secret, challenge: match.challenge, controller: true, controllerExpiresUnix, envelope };
      if (controllerExpiresUnix !== expires) expect((await fromMobile("pair/approve", approval)).status).toBe(403);
      expect(await (await pair("approve", approval, true)).json()).toEqual({ ok: true, controller: true });
      expect(await (await pair("status", target)).json()).toEqual({ state: "approved", controller: true, envelope });
    };
    const old = { key: (env as Env & { MOBILE_CONTROLLER_KEY_SHA256: string }).MOBILE_CONTROLLER_KEY_SHA256, expires };
    const bootstrap = () => directory.consumeControllerNonce(secret(), Date.now() + 60000, phone.fingerprint, old);
    await access(phone);
    expect(await bootstrap()).toBe(204);
    await select(expires);
    expect(await bootstrap()).toBe(403);
    expect((await access(phone)).status).toBe(204);
    expect((await fromMobile("access", self, expires, phone)).status).toBe(403);
    expect((await fromMobile("access", self)).status).toBe(204);
    const issue = async () => (await fromMobile("grant", { fingerprint: receiver.fingerprint })).json<{ ticket: string }>();
    const redeem = (ticket: string, key: string) => post("accept", { ticket, mobile: true, controllerKeySha256: key }, receiver);
    expect((await redeem((await issue()).ticket, old.key)).status).toBe(403);
    expect(await (await redeem((await issue()).ticket, controllerKeySha256)).json()).toEqual({ controllerFingerprint: outsider.fingerprint });
    const { ticket } = await issue();
    await select(expires + 60);
    await evictDurableObject(directory);
    expect((await fromMobile("access", self)).status).toBe(403);
    expect((await fromMobile("access", self, expires + 60)).status).toBe(204);
    expect((await redeem(ticket, controllerKeySha256)).status).toBe(403);
    await devices({ remove: outsider.fingerprint });
    await devices({ controllerFingerprint: pc.fingerprint, approve: { name: "Phone", platform: "android", fingerprint: outsider.fingerprint } });
    expect((await fromMobile("access", self, expires + 60)).status).toBe(403);
    expect(await bootstrap()).toBe(403);
  });

  it("allows only one receiver to scan an invitation and invalidates both sides on cancellation", async () => {
    const a = await newPhone(), b = await newPhone(), host = { secret: secret(), name: "Patrice" };
    await pair("start", a);
    await pair("start", b);
    const { token } = await (await pair("invite", host, true)).json<{ token: string }>();
    const scans = await Promise.all([a, b].map(({ secret }) => pair("scan", { token, secret })));
    expect(scans.map(x => x.status).sort()).toEqual([200, 409]);
    await pair("cancel", host);
    expect((await pair("poll", host, true)).status).toBe(404);
    expect((await pair("status", scans[0].ok ? a : b)).status).toBe(404);
  });

  it("keeps install previews inert and exchanges each token only once for the clean APK", async () => {
    const { token } = await (await pair("installer", {}, true)).json<{ token: string }>();
    expect(token).toMatch(/^[A-F0-9]{64}$/);
    const url = "https://relay/install";
    const landing = await SELF.fetch(url);
    expect(landing.headers.get("Cache-Control")).toBe("no-store");
    expect(await landing.text()).toContain("Download APK");
    const assets = { fetch: async (req: Request) => new Response(new URL(req.url).pathname) } as Fetcher;
    const redeem = () => relay.fetch(new Request(url, { method: "POST", body: new URLSearchParams({ token }) }),
      { ...env, ANDROID_RELEASE: assets });
    const download = await redeem();
    expect(download.headers.get("Content-Type")).toBe("application/vnd.android.package-archive");
    expect(new TextDecoder().decode(await download.arrayBuffer())).toBe("/receiver.apk");
    expect((await redeem()).status).toBe(410);
    expect((await SELF.fetch("https://relay/receiver.apk")).status).toBe(401);
  });
});

describe("Windows maintenance", () => {
  const path = "windows/jobs", root = "https://relay/v1/" + path;
  const assets = { ...env, ANDROID_RELEASE: { fetch: async (req: Request) => new Response(new URL(req.url).pathname) } as Fetcher };
  const submit = (body: object) => post(path, body, pc, true);
  const cancel = (id: string) => post(path + "/cancel", { id }, pc, true);
  const report = (id: string, state: string, detail = "") => post(path + "/report", { id, state, detail }, outsider);
  const presence = (account: string) => post(path + "/presence", { account, accountName: account ? "Home\\Player" : "" }, outsider);
  async function get(route: string, actor = pc, admin = true) {
    const url = root + "/" + route;
    return relay.fetch(new Request(url, { headers: { ...await deviceHeaders(actor, url), ...admin && await signedHeaders(url) } }), assets);
  }
  async function poll() { return (await (await get("poll", outsider, false)).json<{ jobs: object[] }>()).jobs; }
  async function order(changes: object = {}) {
    const issued = Math.floor(Date.now() / 1000);
    const value = { id: crypto.randomUUID().replaceAll("-", ""), actor: pc.fingerprint, target: outsider.fingerprint,
      operation: "repair", packageId: "remote-debugger", version: "0.11.0", sha256: secret(), account: "-", issued, expires: issued + 3600, ...changes };
    const message = ["RemoteDebugger.Maintenance.v1", ...Object.values(value)].join("|");
    const signature = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, await authority(), new TextEncoder().encode(message));
    return { ...value, signature: toBase64(signature) };
  }
  beforeEach(async () => { expect((await post("windows/enroll", { updater: outsider.fingerprint }, pc)).status).toBe(204); });

  const catalog = (route: string, body: object, admin = true) => post(path + "/catalog/" + route, body, pc, admin);
  const list = async () => (await get("catalog")).json<object[]>();
  async function entry(bytes: Uint8Array, changes: object = {}) {
    const sha = sha256(bytes);
    const data = { id: "app-" + sha.toLowerCase(), name: "Éditeur", version: "2.0.0-beta+4", kind: "inno", source: "file",
      wingetId: "", publisher: "Publisher", publisherSha256: secret(), sha256: sha, size: bytes.length, ...changes };
    const canonical = ["RemoteDebugger.Catalog.v1", ...Object.values(data)].join("|");
    const signature = await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, await authority(), new TextEncoder().encode(canonical));
    return { ...data, signature: toBase64(signature) };
  }

  it("authenticates every catalog mutation, hashes all chunks, and pins downloads to a live account order", async () => {
    const bytes = new Uint8Array(1024 * 1024 + 3).fill(27);
    const e = await entry(bytes, { kind: "msi", source: "winget", wingetId: "Publisher.Editor" });
    const tail = toBase64(bytes.slice(-3).buffer), first = Buffer.from(bytes.subarray(0, -3)).toString("base64");
    const part = (index: number, data: string, admin = true) => catalog(e.sha256 + "/" + index, { data }, admin);
    const commit = () => catalog("commit", { id: e.id });
    const remove = () => catalog("remove", { id: e.id });
    const account = secret(), install = { operation: "install", packageId: e.id, account, version: e.version, sha256: e.sha256 };
    const job = await order(install);
    expect((await get("catalog", pc, false)).status).toBe(403);
    expect((await get("catalog", phone)).status).toBe(403);
    expect((await catalog("start", e, false)).status).toBe(403);
    expect((await catalog("start", { ...e, publisher: "Someone else" })).status).toBe(403);
    expect((await catalog("start", { ...e, flags: "/run" })).status).toBe(400);
    expect((await catalog("start", await entry(bytes, { name: "Bad|name" }))).status).toBe(400);
    expect((await catalog("start", e)).status).toBe(204);
    expect((await catalog("start", await entry(bytes))).status).toBe(409);
    expect((await part(1, tail, false)).status).toBe(403);
    expect((await part(1, "AAA=")).status).toBe(400);
    expect((await part(1, tail)).status).toBe(204);
    expect((await commit()).status).toBe(409);
    expect((await submit(job)).status).toBe(409);
    expect(await list()).toEqual([]);
    expect((await part(1, "AAAA")).status).toBe(204);
    expect((await part(0, first)).status).toBe(204);
    expect((await commit()).status).toBe(422);
    expect((await part(1, tail)).status).toBe(204);
    expect((await commit()).status).toBe(204);
    await evictDurableObject(directory);
    expect(await list()).toEqual([e]);
    expect((await catalog("start", e)).status).toBe(204);
    expect((await part(1, tail)).status).toBe(204);
    expect((await part(1, "AAAA")).status).toBe(409);
    expect((await commit()).status).toBe(204);
    expect((await submit(await order({ ...install, operation: "repair", account: "-" }))).status).toBe(400);
    expect((await submit(await order({ ...install, version: "1.0" }))).status).toBe(409);
    expect((await presence(account)).status).toBe(204);
    const game = await order({ operation: "install", packageId: "solitaire-collection", account, version: "1.4.0" });
    expect((await submit(game)).status).toBe(204);
    expect((await report(game.id, "pendingActivation")).status).toBe(204);
    expect((await submit(job)).status).toBe(204);
    expect(await poll()).toEqual([{ ...job, state: "queued" }]);
    expect((await remove()).status).toBe(409);
    const read = (file: string, signature = job.signature) => relay.fetch(new Request(root + "/package/" + job.id + "/" + file,
      { headers: { "X-Software-Order": signature } }), assets);
    expect((await read("0.bin")).status).toBe(403);
    expect((await report(job.id, "downloading")).status).toBe(204);
    expect((await read("0.bin", game.signature)).status).toBe(403);
    expect(await (await read("manifest.json")).json()).toEqual(e);
    const copy = new Uint8Array(bytes.length);
    copy.set(new Uint8Array(await (await read("0.bin")).arrayBuffer()));
    copy.set(new Uint8Array(await (await read("1.bin")).arrayBuffer()), 1024 * 1024);
    expect(sha256(copy)).toBe(e.sha256);
    expect((await read("2.bin")).status).toBe(404);
    expect((await report(job.id, "pendingActivation")).status).toBe(409);
    expect((await report(job.id, "installed")).status).toBe(204);
    expect((await read("0.bin")).status).toBe(403);
    expect(await poll()).toEqual([{ ...game, state: "pendingActivation" }]);
    expect((await remove()).status).toBe(204);
    expect(await list()).toEqual([]);
    expect((await submit(await order(install))).status).toBe(409);
    await runInDurableObject(directory, (_, state) => {
      expect(state.storage.sql.exec("SELECT count(*) n FROM software_parts").one().n).toBe(0);
    });
  });

  it("bounds disk reservation, expires partial uploads, and removes unfinished data on controller revocation", async () => {
    const first = await entry(new Uint8Array([0]), { size: 512 * 1024 * 1024, kind: "msix" });
    const second = await entry(new Uint8Array([1]), { size: 512 * 1024 * 1024, kind: "nsis" });
    expect((await catalog("start", first)).status).toBe(204);
    expect((await catalog("start", second)).status).toBe(507);
    await runInDurableObject(directory, (_, state) => { state.storage.sql.exec("UPDATE software_catalog SET touched=0"); });
    expect((await catalog("start", second)).status).toBe(204);
    await devices({ remove: pc.fingerprint });
    await runInDurableObject(directory, (_, state) => {
      expect(state.storage.sql.exec("SELECT count(*) n FROM software_catalog").one().n).toBe(0);
    });
  });

  it("binds controller authority, device, operation and exact release to a replay-safe, cancellable order", async () => {
    const job = await order();
    expect((await post(path, job, pc)).status).toBe(403);
    const delegated = await signedHeaders(root);
    expect((await SELF.fetch(root, { method: "POST", body: JSON.stringify(job), headers: {
      ...await deviceHeaders(pc, root, JSON.stringify(job)), ...delegated, "X-Controller-Delegation": "phone"
    } })).status).toBe(403);
    expect((await get("status", phone)).status).toBe(403);
    expect((await get("latest.json", pc, false)).status).toBe(403);
    expect(await (await get("latest.json")).text()).toBe("/windows/latest.json");
    expect(await (await get("software.json")).text()).toBe("/software/latest.json");
    expect((await submit({ ...job, sha256: secret() })).status).toBe(403);
    expect((await submit(await order({ target: secret() }))).status).toBe(403);
    expect((await submit(await order({ actor: phone.fingerprint }))).status).toBe(403);
    expect((await submit(await order({ expires: job.issued - 1 }))).status).toBe(400);
    expect((await submit(await order({ issued: job.issued, expires: job.issued + 7 * 86400 + 1 }))).status).toBe(400);
    expect((await submit(await order({ packageId: "solitaire-collection" }))).status).toBe(400);
    expect((await submit({ ...job, args: "unsafe" })).status).toBe(400);
    expect((await submit(job)).status).toBe(204);
    expect((await submit(await order({ operation: "rollback" }))).status).toBe(409);
    expect((await get("poll", pc, false)).status).toBe(403);
    const once = await deviceHeaders(outsider, root + "/poll");
    expect((await SELF.fetch(root + "/poll", { headers: once })).status).toBe(200);
    expect((await SELF.fetch(root + "/poll", { headers: once })).status).toBe(403);
    expect(await poll()).toEqual([{ ...job, state: "queued" }]);
    expect((await report(job.id, "pendingActivation")).status).toBe(409);
    expect((await report(job.id, "waiting")).status).toBe(204);
    expect((await cancel(job.id)).status).toBe(204);
    await evictDurableObject(directory);
    expect((await submit(job)).status).toBe(409);
    expect((await report(job.id, "installing")).status).toBe(409);
    expect(await poll()).toEqual([]);
    expect(await (await get("status")).json()).toMatchObject({
      jobs: [{ order: job, state: "cancelled" }], devices: [{ target: outsider.fingerprint, account: "", active: false }]
    });
  });

  it("keeps software per account, serves only its authorized chunks, and verifies activation separately", async () => {
    const account = secret(), game = { operation: "install", packageId: "solitaire-collection", account, version: "1.4.0" };
    const job = await order(game), rd = await order(), id = job.id;
    const asset = (file: string, signature = job.signature) => relay.fetch(new Request(root + "/package/" + id + "/" + file,
      { headers: { "X-Software-Order": signature } }), assets);
    expect((await submit(job)).status).toBe(204);
    expect((await submit(rd)).status).toBe(204);
    expect((await presence(secret())).status).toBe(204);
    expect(await poll()).toEqual([{ ...rd, state: "queued" }]);
    expect((await report(id, "installing")).status).toBe(403);
    expect((await presence(account)).status).toBe(204);
    expect(await poll()).toContainEqual({ ...job, state: "queued" });
    expect((await asset("0.bin")).status).toBe(403);
    expect((await report(id, "downloading")).status).toBe(204);
    expect((await cancel(id)).status).toBe(409);
    expect((await asset("0.bin", rd.signature)).status).toBe(403);
    expect((await asset("32.bin")).status).toBe(404);
    expect(new TextDecoder().decode(await (await asset("0.bin")).arrayBuffer())).toBe("/software/" + job.sha256 + "/0.bin");
    expect((await presence("")).status).toBe(204);
    expect(await (await get("status")).json()).toMatchObject({ devices: [{ account, active: false }] });
    expect((await asset("0.bin")).status).toBe(403);
    expect((await presence(account)).status).toBe(204);
    expect((await report(id, "installing")).status).toBe(204);
    expect((await report(id, "pendingActivation")).status).toBe(204);
    expect((await report(id, "downloading")).status).toBe(409);
    expect((await asset("0.bin")).status).toBe(403);
    expect(await (await asset("manifest.json")).text()).toBe("/software/" + job.sha256 + "/manifest.json");
    expect((await submit(await order(game))).status).toBe(409);
    const newer = await order({ ...game, version: "1.4.1" });
    expect((await submit(newer)).status).toBe(204);
    expect(await poll()).toEqual([{ ...rd, state: "queued" }, { ...newer, state: "queued" }]);
    expect((await report(newer.id, "installed")).status).toBe(204);
    expect((await report(newer.id, "installed")).status).toBe(204);
    expect((await report(newer.id, "failed")).status).toBe(409);
    expect((await asset("manifest.json")).status).toBe(403);
    expect(await poll()).toEqual([{ ...rd, state: "queued" }]);
  });

  it("retires the old target on rotation and revokes package access when its owner is removed", async () => {
    const old = await order();
    expect((await submit(old)).status).toBe(204);
    for (const updater of [secret(), outsider.fingerprint])
      expect((await post("windows/enroll", { updater }, pc)).status).toBe(204);
    expect(await poll()).toEqual([]);
    const account = secret(), job = await order({ operation: "install", packageId: "solitaire-collection", account });
    expect((await presence(account)).status).toBe(204);
    expect((await submit(job)).status).toBe(204);
    expect((await report(job.id, "downloading")).status).toBe(204);
    await devices({ remove: pc.fingerprint });
    expect((await get("poll", outsider, false)).status).toBe(403);
    expect((await relay.fetch(new Request(root + "/package/" + job.id + "/0.bin", {
      headers: { "X-Software-Order": job.signature }
    }), assets)).status).toBe(403);
  });
});

describe("certificate-bound private relay", () => {
  it("binds a separate Windows updater to its approved PC, with private assets, reports and immediate revocation", async () => {
    const root = "https://relay/v1/windows/", sha = secret();
    const enroll = (updater = outsider.fingerprint, actor = pc) => post("windows/enroll", { updater }, actor);
    const report = { version: "0.9.13", updaterVersion: "1.0.0", state: "ready", sha256: sha };
    const request = async (path: string, signer = outsider, admin = false) => {
      const url = root + path;
      return new Request(url, { headers: { ...await deviceHeaders(signer, url), ...admin && await signedHeaders(url) } });
    };
    const feed = { ...env, ANDROID_RELEASE: { fetch: async (req: Request) =>
      new Response(new URL(req.url).pathname) } as Fetcher };
    const get = async (path: string, signer = outsider, admin = false) => relay.fetch(await request(path, signer, admin), feed);
    expect((await SELF.fetch(root + "latest.json")).status).toBe(401);
    expect((await SELF.fetch("https://relay/windows/latest.json")).status).toBe(401);
    expect((await get("latest.json")).status).toBe(403);
    expect((await enroll(pc.fingerprint)).status).toBe(403);
    expect((await enroll(outsider.fingerprint, phone)).status).toBe(403);
    expect((await enroll()).status).toBe(204);
    expect((await access(outsider)).status).toBe(403);
    expect((await get("latest.json", pc)).status).toBe(403);
    const first = await request("latest.json");
    const latest = await relay.fetch(first.clone(), feed);
    expect(latest.headers.get("Cache-Control")).toBe("no-store");
    expect(await latest.text()).toBe("/windows/latest.json");
    await evictDurableObject(directory);
    expect((await relay.fetch(first, feed)).status).toBe(403);
    const chunk = await get(sha + "/0.bin");
    expect(new TextDecoder().decode(await chunk.arrayBuffer())).toBe("/windows/" + sha + "/0.bin");
    expect((await get(sha + "/32.bin")).status).toBe(404);
    expect((await get("latest.json?extra")).status).toBe(400);
    expect((await post("windows/report", { ...report, fingerprint: pc.fingerprint }, outsider)).status).toBe(400);
    expect((await post("windows/report", report, outsider)).status).toBe(204);
    expect((await enroll()).status).toBe(204);
    expect((await get("status", pc)).status).toBe(403);
    expect((await get("status", phone, true)).status).toBe(403);
    const status = async () => (await get("status", pc, true)).json<object[]>();
    const baseline = await status();
    expect(baseline).toEqual([{
      ...report, fingerprint: pc.fingerprint, updater: outsider.fingerprint, reportedUtc: expect.any(String)
    }]);
    const next = secret();
    const progress = (downloadedBytes: number) => [{ ...baseline[0], downloadSha256: next, downloadedBytes, progressUtc: expect.any(String) }];
    expect((await get(next + "/0.bin")).status).toBe(200);
    expect((await get(next + "/2.bin")).status).toBe(200); // Skipping a part proves nothing.
    expect((await get(sha + "/1.bin")).status).toBe(200);
    expect(await status()).toEqual(progress(0));
    await evictDurableObject(directory);
    expect((await get(next + "/1.bin")).status).toBe(200);
    expect(await status()).toEqual(progress(16 * 1024 * 1024));
    expect((await get("latest.json")).status).toBe(200);
    expect(await status()).toEqual(baseline);
    expect((await get(next + "/0.bin")).status).toBe(200);
    expect((await enroll(secret())).status).toBe(204);
    await runInDurableObject(directory, (_, state) => {
      expect(state.storage.sql.exec("SELECT count(*) n FROM windows_downloads").one().n).toBe(0);
    });
    expect((await get("latest.json")).status).toBe(403);
    expect(await (await get("status", pc, true)).json()).toEqual([]);
    expect((await enroll()).status).toBe(204);
    await devices({ remove: pc.fingerprint });
    expect((await get("latest.json")).status).toBe(403);
    expect((await post("windows/report", report, outsider)).status).toBe(403);
  });

  it("promotes exactly the pinned eight-device snapshot once with no discovery auto-enrollment", async () => {
    const row = { name: "Unapproved", fingerprint: outsider.fingerprint, platform: "android" };
    await runInDurableObject(directory, (_, state) => {
      state.storage.sql.exec("INSERT INTO roster VALUES (?,?,?,0)", row.fingerprint, row.name, row.platform);
    });
    expect((await roster()).status).toBe(503);
    await runInDurableObject(directory, (_, state) => {
      state.storage.sql.exec("DELETE FROM roster WHERE fingerprint=?", outsider.fingerprint);
    });
    expect(await devices()).toEqual(seed);
    expect(await devices({ observed: [row] })).toEqual(seed);
    expect(await devices({ known: [row] })).toEqual(seed);
    expect((await roster({ add: row })).status).toBe(400);
    expect((await access(outsider)).status).toBe(403);
    expect((await socketRequest(id(), "agent", outsider)).status).toBe(403);
    expect((await roster({}, outsider)).status).toBe(403);
    expect((await roster({ controllerFingerprint: receiver.fingerprint, approve: row })).status).toBe(400);
    expect((await roster({ controllerFingerprint: phone.fingerprint, approve: row }, phone)).status).toBe(403);
    expect(await devices({ controllerFingerprint: pc.fingerprint, approve: row })).toContainEqual(row);
    await evictDurableObject(directory);
    expect((await access(outsider)).status).toBe(204);
    const windows = { name: "New PC", fingerprint: secret(), platform: "windows" };
    expect(await devices({ controllerFingerprint: pc.fingerprint, approve: windows })).toContainEqual(windows);
    expect(await devices({ remove: outsider.fingerprint })).not.toContainEqual(row);
    await evictDurableObject(directory);
    expect(await devices({ observed: [row] })).toHaveLength(9);
    expect((await access(outsider)).status).toBe(410);
  });

  it("binds RSA and EC device proofs to the method, exact target, body and session key with durable nonce checks", async () => {
    const url = "https://relay/v1/access", body = JSON.stringify({ fingerprint: receiver.fingerprint });
    const data = await deviceHeaders(receiver, url, body);
    const send = (headers: HeadersInit, raw = body, target = url) => SELF.fetch(target, { method: "POST", headers, body: raw });
    expect((await send({ Authorization: "Bearer " + key })).status).toBe(401);
    expect((await send({ ...data, "X-Device-Certificate": "not-a-certificate" })).status).toBe(401);
    expect((await send({ ...data, "X-Device-Certificate": pc.certificate })).status).toBe(401);
    expect((await send(data, body + " ")).status).toBe(401);
    expect((await send(data, body, url + "?extra")).status).toBe(401);
    expect((await send({ ...data, "X-Session-Key": owner })).status).toBe(401);
    expect((await send(await deviceHeaders(receiver, url, body, "", String(Math.floor(Date.now() / 1000) - 120)))).status).toBe(401);
    const response = await send(data);
    expect(response.status).toBe(204);
    expect(response.headers.get("Cache-Control")).toBe("no-store");
    expect(await response.text()).toBe("");
    await evictDurableObject(directory);
    expect((await send(data)).status).toBe(403);
    expect((await access(pc)).status).toBe(204);
    expect((await access(pc, { fingerprint: phone.fingerprint })).status).toBe(403);
    expect((await access(pc, { fingerprint: phone.fingerprint }, true)).status).toBe(204);
    expect((await access(pc, { fingerprint: pc.fingerprint, mobile: 1 })).status).toBe(400);
    expect((await access(pc, { fingerprint: pc.fingerprint, extra: true })).status).toBe(400);
    expect((await access(pc, { fingerprint: "invalid" })).status).toBe(400);
    expect((await socketRequest(id(), "agent", receiver, "PC", owner, { "X-Computer-Fingerprint": phone.fingerprint })).status).toBe(403);
    expect((await pair("start", { ...await newPhone(), fingerprint: pc.fingerprint })).status).toBe(403);
  });

  it("requires a separate controller role with its own fresh nonce on administrative requests", async () => {
    const url = "https://relay/v1/clients", role = await signedHeaders(url);
    const request = async (proof: Record<string, string>) => SELF.fetch(url, { headers: { ...await deviceHeaders(pc, url), ...proof } });
    expect((await SELF.fetch(url, { headers: { ...role, Authorization: "Bearer " + key } })).status).toBe(401);
    expect((await request({ "X-Controller-Verified": "true" })).status).toBe(403);
    expect((await request(role)).status).toBe(200);
    await evictDurableObject(directory);
    expect((await request(role)).status).toBe(403);
    expect((await request(await signedHeaders(url, "a".repeat(64)))).status).toBe(403);
    expect((await request(await signedHeaders(url + "?changed"))).status).toBe(403);
    expect((await request(await signedHeaders(url, key, String(Math.floor(Date.now() / 1000) - 120)))).status).toBe(403);
    expect((await post("grant", { fingerprint: receiver.fingerprint }, pc)).status).toBe(403);
    expect((await post("discover", {}, pc)).status).toBe(403);
    expect((await post("grant?unused", { fingerprint: receiver.fingerprint }, pc, true)).status).toBe(400);
  });

  it("issues one-use support tickets bound to the receiver, role and still-approved controller", async () => {
    const issue = async () => {
      const result = await grant(receiver);
      expect(result.headers.get("Cache-Control")).toBe("no-store");
      return (await result.json<{ ticket: string }>()).ticket;
    };
    const ticket = await issue();
    expect(ticket).toMatch(/^[A-F0-9]{64}$/);
    expect((await acceptGrant(ticket, phone)).status).toBe(403);
    expect((await acceptGrant(ticket, receiver, true)).status).toBe(403);
    const results = await Promise.all([acceptGrant(ticket), acceptGrant(ticket)]);
    expect(results.map(r => r.status).sort()).toEqual([200, 403]);
    expect(await results.find(r => r.ok)!.json()).toEqual({ controllerFingerprint: pc.fingerprint });
    const checkBoth = () => access(pc, { fingerprint: receiver.fingerprint, mobile: false }, true);
    expect((await checkBoth()).status).toBe(204);
    const monitor = { fingerprint: receiver.fingerprint, controllerFingerprint: pc.fingerprint };
    expect((await access(receiver, monitor)).status).toBe(204);
    const other = await issue();
    await roster({ remove: receiver.fingerprint });
    expect((await checkBoth()).status).toBe(410);
    expect((await acceptGrant(other)).status).toBe(410);
    expect((await grant(receiver)).status).toBe(410);
    await roster({ controllerFingerprint: pc.fingerprint, approve: seed[2] });
    expect((await acceptGrant(other)).status).toBe(403);
    expect((await grant(outsider)).status).toBe(403);
    const pending = await issue();
    const install = await (await pair("installer", {}, true)).json<{ token: string }>();
    const invite = await (await pair("invite", { secret: secret(), name: "PC" }, true)).json<{ token: string }>();
    const fresh = await newPhone();
    expect((await pair("start", fresh)).status).toBe(200);
    await roster({ remove: pc.fingerprint }, phone);
    expect((await checkBoth()).status).toBe(410);
    expect((await acceptGrant(pending)).status).toBe(403);
    expect((await access(receiver, monitor)).status).toBe(403);
    expect((await access(receiver)).status).toBe(204);
    expect((await access(pc)).status).toBe(410);
    expect((await pair("scan", { token: invite.token, secret: fresh.secret })).status).toBe(404);
    expect((await SELF.fetch("https://relay/install", { method: "POST", body: new URLSearchParams({ token: install.token }) })).status).toBe(410);
  });

  it("limits discovery to a short broadcast, distinct from a single-receiver grant", async () => {
    const discovery = (await (await post("discover", {}, pc, true)).json<{ ticket: string }>()).ticket;
    const discover = (r: Identity, more: object = {}) => access(r, { fingerprint: r.fingerprint, discovery, mobile: false, ...more });
    expect((await discover(receiver)).status).toBe(204);
    expect((await discover(phone)).status).toBe(204);
    expect((await discover(phone, { mobile: true })).status).toBe(403);
    expect((await discover(phone, { controllerFingerprint: pc.fingerprint })).status).toBe(400);
    expect((await acceptGrant(discovery)).status).toBe(403);
    const regular = (await (await grant(receiver)).json<{ ticket: string }>()).ticket;
    expect((await discover(receiver, { discovery: regular })).status).toBe(403);
    const lifetimes = await runInDurableObject(directory, (_, state) =>
      state.storage.sql.exec<{ expires: number }>("SELECT expires FROM device_grants ORDER BY expires").toArray().map(row => row.expires - Date.now()));
    expect(lifetimes[0]).toBeGreaterThan(0);
    expect(lifetimes[0]).toBeLessThanOrEqual(10000);
    expect(lifetimes[1]).toBeLessThanOrEqual(60000);
    await roster({ remove: pc.fingerprint }, phone);
    expect((await discover(receiver)).status).toBe(403);
  });

  it("keeps the retired bearer confined to the fixed, sanitized 9005 migration APK", async () => {
    const legacy = { Authorization: "Bearer " + key };
    let versionCode = 9005;
    const clean = "clean signed receiver only";
    const assets = { async fetch(req: Request) {
      expect(req.headers.has("Authorization")).toBe(false);
      const path = new URL(req.url).pathname;
      if (path === "/migration-9005.json") return Response.json({ versionCode, versionName: "0.9.5", size: clean.length, sha256: await digest(clean) });
      return new Response(path === "/migration-9005.apk" ? clean : path);
    } } as Fetcher;
    const get = (url: string, headers: HeadersInit) => relay.fetch(new Request(url, { headers }), { ...env, ANDROID_RELEASE: assets });
    for (const ext of ["json", "apk"]) {
      const url = "https://relay/v1/android/latest." + ext;
      expect((await get(url, {})).status).toBe(401);
      expect((await get(url, { Authorization: "Bearer " + "a".repeat(64) })).status).toBe(401);
      expect((await get(url, { ...legacy, "X-Device-Signature": "bad" })).status).toBe(401);
      const bridge = await get(url, legacy);
      expect(bridge.headers.get("Cache-Control")).toBe("no-store");
      if (ext === "apk") expect(new TextDecoder().decode(await bridge.arrayBuffer())).toBe(clean);
      else expect(await bridge.json()).toMatchObject({ versionCode: 9005 });
      expect(new TextDecoder().decode(await (await get(url, await deviceHeaders(phone, url))).arrayBuffer())).toBe("/latest." + ext);
      expect((await get(url, await deviceHeaders(outsider, url))).status).toBe(403);
      versionCode = 9006;
      expect((await get(url, legacy)).status).toBe(404);
      versionCode = 9005;
    }
    for (const path of ["/latest.apk", "/receiver.apk", "/migration-9005.apk", "/v1/clients", "/v1/sessions/" + id() + "/agent"])
      expect((await get("https://relay" + path, legacy)).status).toBe(401);
    const url = "https://relay/v1/android/latest.json";
    await evictDurableObject(directory);
    expect((await get(url, legacy)).status).toBe(200);
    await devices({ remove: receiver.fingerprint });
    await devices({ controllerFingerprint: pc.fingerprint, approve: seed[2] });
    await evictDurableObject(directory);
    expect((await get(url, legacy)).status).toBe(403);
    expect((await get(url, await deviceHeaders(phone, url))).status).toBe(200);
  });

  it("accepts only the approved phone with current authorization in the matching relay scope", async () => {
    const url = "https://relay/v1/clients";
    const senderKey = await crypto.subtle.importKey("pkcs8", Uint8Array.from(atob(fixturePhonePrivateKey), c => c.charCodeAt(0)),
      { name: "ECDSA", namedCurve: "P-256" }, true, ["sign"]);
    const { x, y } = await crypto.subtle.exportKey("jwk", senderKey);
    const phoneKey = await crypto.subtle.importKey("jwk", { kty: "EC", crv: "P-256", x, y },
      { name: "ECDSA", namedCurve: "P-256" }, true, ["verify"]);
    const publicKey = toBase64(await crypto.subtle.exportKey("spki", phoneKey));
    const relayBinding = await digest(key.toUpperCase());
    const root = await authority();
    async function delegate(expiresUnix: number, scope: string, key = publicKey, version = "v2") {
      const signature = toBase64(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, root,
        new TextEncoder().encode(`RemoteDebugger.MobileController.${version}|${key}|${expiresUnix}|${scope}`)));
      return btoa(JSON.stringify({ publicKey: key, expiresUnix, relayBinding: scope, signature }));
    }
    async function request(expiresUnix: number, scope = relayBinding, sender = senderKey, key = publicKey, version = "v2") {
      const delegation = await delegate(expiresUnix, scope, key, version);
      const headers = { ...await deviceHeaders(phone, url), ...await signedHeaders(url, undefined, undefined, sender), "X-Controller-Delegation": delegation };
      return SELF.fetch(url, { headers });
    }
    const now = Math.floor(Date.now() / 1000);
    expect((await request(now + 600)).status).toBe(200);
    expect((await request(now - 1)).status).toBe(403);
    expect((await request(now + 600, "A".repeat(64))).status).toBe(403);
    expect((await request(now + 600, relayBinding, root)).status).toBe(403);
    const otherPhone = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]);
    expect((await request(now + 600, relayBinding, otherPhone.privateKey,
      toBase64(await crypto.subtle.exportKey("spki", otherPhone.publicKey)))).status).toBe(403);
    expect((await request(now + 600, relayBinding, senderKey, publicKey, "v1")).status).toBe(403);


    const controllerFingerprint = phone.fingerprint, binding = { controllerFingerprint };
    const phoneHeaders = async (endpoint: string, body: string, actor = phone, expiry = now + 600) => ({
      ...await signedHeaders(endpoint, key, undefined, senderKey), ...await deviceHeaders(actor, endpoint, body),
      "X-Controller-Delegation": await delegate(expiry, relayBinding)
    });
    const fromPhone = async (change: object, actor = phone, expiry = now + 600) => {
      const body = JSON.stringify(change), endpoint = "https://relay/v1/roster?sha256=" + await digest(body);
      return SELF.fetch(endpoint, { method: "POST", headers: await phoneHeaders(endpoint, body, actor, expiry), body });
    };
    expect(await (await fromPhone(binding)).json()).toEqual({ devices: seed });
    expect((await fromPhone({ controllerFingerprint: receiver.fingerprint }, receiver)).status).toBe(403);
    expect((await fromPhone({ ...binding, approve: seed[0] })).status).toBe(403);
    const target = { fingerprint: receiver.fingerprint }, issue = "https://relay/v1/grant", body = JSON.stringify(target);
    const response = await SELF.fetch(issue, { method: "POST", body, headers: await phoneHeaders(issue, body) });
    const { ticket } = await response.json<{ ticket: string }>();
    expect((await acceptGrant(ticket)).status).toBe(403);
    expect(await (await acceptGrant(ticket, receiver, true)).json()).toEqual(binding);
    const monitor = { ...binding, ...target, mobile: true };
    expect((await access(receiver, monitor)).status).toBe(204);
    const room = id(), agent = await connect(room, "agent"); await receive(agent);
    const endpoint = "https://relay/v1/sessions/" + room + "/connect";
    const connectMobile = async () => SELF.fetch(endpoint, { headers: {
      ...await phoneHeaders(endpoint, ""), Upgrade: "websocket", "X-Verified-Mobile": "false" } });
    const open = receive(agent), control = accept(await connectMobile());
    const channel = "channels/" + JSON.parse(await open as string).channel;
    const ready = receive(control), stream = await connect(room, channel);
    await ready;
    const pending = receive(agent), waiting = accept(await connectMobile());
    const pendingChannel = "channels/" + JSON.parse(await pending as string).channel;
    const pcOpen = receive(agent), rootController = await connect(room, "connect"); await pcOpen;
    await devices({ remove: controllerFingerprint });
    await expect.poll(() => [control, stream, waiting].every(s => s.readyState !== WebSocket.OPEN)).toBe(true);
    expect(rootController.readyState).toBe(WebSocket.OPEN);
    expect(agent.readyState).toBe(WebSocket.OPEN);
    expect((await socketRequest(room, pendingChannel)).status).toBe(404);
    expect((await connectMobile()).status).toBe(410);
    expect((await access(receiver, monitor)).status).toBe(403);
    expect((await access(receiver)).status).toBe(204);
    expect((await fromPhone(binding)).status).toBe(410);
    await devices({ controllerFingerprint: pc.fingerprint, approve: seed[1] });
    expect((await access(phone)).status).toBe(204);
    expect((await fromPhone(binding)).status).toBe(403);
    expect((await access(receiver, monitor)).status).toBe(403);
    // A longer credential alone cannot restore the removed controller. Windows must select it again.
    expect((await fromPhone(binding, phone, now + 90 * 86400 + 60)).status).toBe(403);
    expect((await access(receiver, monitor)).status).toBe(403);
    expect((await fromPhone(binding)).status).toBe(403);
  });

  it("pins a live agent to its own certificate and closes every channel on removal after hibernation", async () => {
    const room = id(), agent = await connect(room, "agent", owner, "P10P Yolande (Android)");
    await receive(agent);
    const fingerprint = receiver.fingerprint;
    expect(await list()).toContainEqual({ id: room, name: "P10P Yolande (Android)", fingerprint });
    expect(await devices()).toContainEqual({ fingerprint, name: "P10P Yolande", platform: "android" });
    expect(await devices({ controllerFingerprint: pc.fingerprint, approve: seed[2] }))
      .toContainEqual({ fingerprint, name: "P10P Yolande", platform: "android" });
    expect((await socketRequest(room, "agent", phone)).status).toBe(404);
    expect((await socketRequest(room, "agent", receiver, "Fake", "c".repeat(64))).status).toBe(404);
    const open = receive(agent), control = await connect(room, "connect");
    const channel = "channels/" + JSON.parse(await open as string).channel;
    expect((await socketRequest(room, channel, phone)).status).toBe(404);
    const ready = receive(control), stream = await connect(room, channel);
    expect(await ready).toBe("ready");
    await evictDurableObject(env.SESSIONS.getByName(room));
    expect((await devices({ remove: fingerprint })).some(r => r.fingerprint === fingerprint)).toBe(false);
    await expect.poll(() => [agent, control, stream].every(s => s.readyState !== WebSocket.OPEN)).toBe(true);
    expect(await list()).toEqual([]);
    expect((await socketRequest(room, "connect")).status).toBe(404);
    expect((await socketRequest(room, channel)).status).toBe(410);
    expect((await socketRequest(id(), "agent")).status).toBe(410);
  });

  it("retires sockets with an old asserted fingerprint and no certificate proof on wake", async () => {
    const room = id(), agent = await connect(room, "agent"); await receive(agent);
    const session = env.SESSIONS.getByName(room);
    await runInDurableObject(session, (_, state) => {
      const socket = state.getWebSockets("agent")[0], old = socket.deserializeAttachment();
      old.fingerprint = old.principal; delete old.principal;
      socket.serializeAttachment(old);
    });
    await evictDurableObject(session);
    expect((await socketRequest(room, "connect")).status).toBe(404);
    await expect.poll(() => agent.readyState !== WebSocket.OPEN).toBe(true);
  });

  it("refreshes the live cache on replacement and retains the approved name after disconnect", async () => {
    const room = id(), first = await connect(room, "agent", owner, "PC-Old"); await receive(first);
    expect(await list()).toContainEqual({ id: room, name: "PC-Old", fingerprint: receiver.fingerprint });
    const second = await connect(room, "agent", owner, "PC-New"); await receive(second);
    const open = receive(second), controller = await connect(room, "connect");
    expect(JSON.parse(await open as string).type).toBe("open");
    expect(controller.readyState).toBe(WebSocket.OPEN);
    expect(await list()).toContainEqual({ id: room, name: "PC-New", fingerprint: receiver.fingerprint });
    second.close();
    await expect.poll(list).toEqual([]);
    expect(await devices({ observed: [seed[2]] })).toContainEqual({ ...seed[2], name: "PC-New" });
    await runDurableObjectAlarm(env.SESSIONS.getByName(room));
    expect(await runInDurableObject(env.SESSIONS.getByName(room), (_, state) => state.storage.get("owner"))).toBeUndefined();
  });

  it.each([false, true])("relays binary records and respects automatic WAN opt-in (%s)", async automaticWan => {
    const room = id(), agent = await connect(room, "agent", owner, undefined, automaticWan);
    expect(JSON.parse(await receive(agent) as string).type).toBe("registered");
    const open = receive(agent), controller = await connect(room, "connect");
    const { channel, controllerIp } = JSON.parse(await open as string);
    expect(controllerIp).toBe(automaticWan ? "203.0.113.47" : undefined);
    const ready = receive(controller), stream = await connect(room, `channels/${channel}`, owner);
    expect(await ready).toBe("ready");
    const toAgent = receive(stream); controller.send(new Uint8Array([22, 3, 3, 0, 255]));
    expect([...new Uint8Array(await toAgent as ArrayBuffer)]).toEqual([22, 3, 3, 0, 255]);
    const toController = receive(controller); stream.send(new Uint8Array([9, 8, 7]));
    expect([...new Uint8Array(await toController as ArrayBuffer)]).toEqual([9, 8, 7]);
  });

  it("does not keep an alarm running for an idle agent", async () => {
    const room = id(), agent = await connect(room, "agent", owner); await receive(agent);
    expect(await alarmAt(room)).toBeNull();

    const open = receive(agent), controller = await connect(room, "connect");
    const channel = JSON.parse(await open as string).channel;
    expect(await alarmAt(room)).not.toBeNull();
    const ready = receive(controller), stream = await connect(room, `channels/${channel}`, owner);
    expect(await ready).toBe("ready");

    expect(await runDurableObjectAlarm(env.SESSIONS.getByName(room))).toBe(true);
    expect(await alarmAt(room)).toBeNull();
    stream.close(); controller.close();
  });

});

describe("isolated Windows upgrade", () => {
  it("preserves the rollback route across trial restarts and commits once without disconnecting the controller", async () => {
    const fingerprint = outsider.fingerprint, room = id();
    await devices({ controllerFingerprint: pc.fingerprint, approve: { name: "Desktop", fingerprint, platform: "windows" } });
    const targets = [fingerprint, ...seed.slice(3, 6).map(r => r.fingerprint)].map((fingerprint, i) => ({ fingerprint, accessGate: i === 0 }));
    expect((await post("windows-migration", { action: "arm", targets }, pc, true)).status).toBe(204);
    const signed = async () => {
      const state = await directory.upgradeAdmin(pc.fingerprint, "");
      return Array.isArray(state) && state.find(r => r.fingerprint === fingerprint)?.signed;
    };
    expect((await socketRequest(id(), "trial-agent", phone)).status).toBe(403);
    const failed = accept(await socketRequest(room, "trial-agent", outsider));
    await receive(failed);
    expect(await list()).toContainEqual({ id: room, name: "PC", fingerprint });
    failed.close();
    await expect.poll(list).toEqual([]);
    expect(await signed()).toBe(false);

    const trial = accept(await socketRequest(room, "trial-agent", outsider));
    await receive(trial);
    const open = receive(trial), controller = await connect(room, "connect");
    const ready = receive(controller), channel = "channels/" + JSON.parse(await open as string).channel;
    const stream = accept(await socketRequest(room, channel, outsider));
    await ready;
    await evictDurableObject(env.SESSIONS.getByName(room));
    expect(await signed()).toBe(false);
    for (let attempt = 0; attempt < 2; attempt++) {
      const reply = receive(trial);
      trial.send("commit-trial");
      expect(await reply).toBe("trial-committed");
      expect(await signed()).toBe(true);
    }
    const data = receive(stream);
    controller.send(new Uint8Array([42]));
    expect([...new Uint8Array(await data as ArrayBuffer)]).toEqual([42]);
    await devices({ remove: fingerprint });
    expect((await socketRequest(room, "trial-agent", outsider)).status).toBe(410);
  });

  it("only bridges the armed targets to their Windows issuer and retires each legacy path permanently", async () => {
    const room = id(), fingerprint = outsider.fingerprint, ip = "203.0.113.87";
    const targets = [fingerprint, ...seed.slice(3, 6).map(r => r.fingerprint)].map((fingerprint, i) => ({ fingerprint, accessGate: i === 0 }));
    const command = (data: object, actor = pc, role = true) => post("windows-migration", data, actor, role);
    const arm = { action: "arm", targets };
    const authorize = { action: "authorize", fingerprint, sessionId: room };
    const read = async () => {
      const url = "https://relay/v1/windows-migration";
      const result = await SELF.fetch(url, { headers: { ...await signedHeaders(url), ...await deviceHeaders(pc, url) } });
      return (await result.json<{ targets: { fingerprint: string; sessionId: string | null; signed: boolean }[] }>()).targets;
    };
    const legacy = { Authorization: "Bearer " + key, "CF-Connecting-IP": ip };
    const gate = (source = ip, mobile = false, fp = fingerprint) => SELF.fetch("https://relay/v1/access", {
      method: "POST", headers: { ...legacy, "CF-Connecting-IP": source }, body: JSON.stringify({ fingerprint: fp, mobile })
    });
    const old = async (action = "agent", fp = fingerprint, session = owner, source = ip) => {
      const result = await SELF.fetch("https://relay/v1/sessions/" + room + "/" + action, { headers: {
        ...legacy, "CF-Connecting-IP": source, Upgrade: "websocket", "X-Session-Key": session,
        ...action === "agent" && { "X-Computer-Fingerprint": fp, "X-Computer-Name": "Untrusted" }
      } });
      if (!result.webSocket) await result.arrayBuffer();
      return result;
    };
    const upgrade = async (fp = fingerprint, trusted = true) => {
      const url = "https://relay/v1/sessions/" + room + "/upgrade?fingerprint=" + fp;
      const result = await SELF.fetch(url, { headers: { Upgrade: "websocket", ...await deviceHeaders(pc, url),
        ...trusted && await signedHeaders(url) } });
      if (!result.webSocket) await result.arrayBuffer();
      return result;
    };
    expect((await old()).status).toBe(403);
    expect((await command(arm)).status).toBe(400);
    await devices({ controllerFingerprint: pc.fingerprint, approve: { name: "Offline", fingerprint, platform: "windows" } });
    expect((await command(arm, phone)).status).toBe(403);
    expect((await command(arm, pc, false)).status).toBe(403);
    expect((await command(arm)).status).toBe(204);
    expect((await command(arm)).status).toBe(409);
    expect((await command({ action: "complete", fingerprint })).status).toBe(409);
    expect((await old("agent", seed[6].fingerprint)).status).toBe(403);
    const agent = accept(await old()); await receive(agent);
    expect((await old("agent", targets[1].fingerprint)).status).toBe(403);
    expect(await list()).toEqual([]);
    expect((await devices()).find(r => r.fingerprint === fingerprint)?.name).toBe("Offline");
    expect((await socketRequest(room, "connect")).status).toBe(404);
    expect((await old("connect")).status).toBe(401);
    expect((await upgrade(fingerprint, false)).status).toBe(403);
    expect((await upgrade(targets[1].fingerprint)).status).toBe(403);
    expect((await read()).find(r => r.fingerprint === fingerprint)?.sessionId).toBe(room);
    expect((await gate()).status).toBe(401);
    expect((await command(authorize)).status).toBe(409);
    const open = receive(agent), control = accept(await upgrade());
    const channel = "channels/" + JSON.parse(await open as string).channel;
    expect((await command(authorize)).status).toBe(409);
    expect((await old(channel, fingerprint, "c".repeat(64))).status).toBe(403);
    expect((await old(channel, fingerprint, owner, "203.0.113.88")).status).toBe(403);
    const ready = receive(control), stream = accept(await old(channel));
    expect(await ready).toBe("ready");
    expect((await gate()).status).toBe(401);
    expect((await command(authorize)).status).toBe(204);
    expect((await gate(ip, true)).status).toBe(401);
    expect((await gate("203.0.113.88")).status).toBe(401);
    expect((await gate(ip, false, targets[1].fingerprint)).status).toBe(401);
    expect((await gate()).status).toBe(204);
    expect((await gate()).status).toBe(401);
    const received = receive(stream); control.send(new Uint8Array([22, 3, 3]));
    expect([...new Uint8Array(await received as ArrayBuffer)]).toEqual([22, 3, 3]);
    const next = receive(agent), parallel = accept(await upgrade());
    const parallelReady = receive(parallel), bulk = accept(await old("channels/" + JSON.parse(await next as string).channel));
    expect(await parallelReady).toBe("ready");
    expect((await command(authorize)).status).toBe(204);
    control.close();
    await expect.poll(() => stream.readyState !== WebSocket.OPEN).toBe(true);
    expect((await gate()).status).toBe(204);
    expect((await command(authorize)).status).toBe(204);
    await runInDurableObject(directory, (_, state) => {
      const host = state.getWebSockets("target:" + fingerprint).find(s => s.deserializeAttachment().role === "agent")!;
      const attachment = host.deserializeAttachment();
      expect(JSON.stringify(attachment)).not.toContain(ip);
      expect(JSON.stringify(attachment)).not.toContain(owner);
      expect(attachment.until - Date.now()).toBeLessThanOrEqual(15000);
      host.serializeAttachment({ ...attachment, until: Date.now() - 1 });
    });
    expect((await gate()).status).toBe(401);
    expect((await command(authorize)).status).toBe(204);
    await evictDurableObject(directory);
    expect((await gate()).status).toBe(204);
    const signed = accept(await socketRequest(id(), "agent", outsider)); await receive(signed);
    await expect.poll(() => [agent, parallel, bulk].every(ws => ws.readyState !== WebSocket.OPEN)).toBe(true);
    expect((await read()).find(r => r.fingerprint === fingerprint)).toMatchObject({ signed: true, sessionId: null });
    expect((await old()).status).toBe(403);
    expect((await gate()).status).toBe(401);
    expect((await command({ action: "complete", fingerprint })).status).toBe(204);
    await devices({ remove: targets[1].fingerprint });
    await evictDurableObject(directory);
    expect(await read()).toHaveLength(2);
    expect((await old("agent", targets[1].fingerprint)).status).toBe(403);
    expect((await command(arm)).status).toBe(409);
  });
});
