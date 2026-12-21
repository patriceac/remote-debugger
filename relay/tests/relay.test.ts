import { SELF } from "cloudflare:test";
import { evictDurableObject, runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it } from "vitest";
import relay from "../src/index";

const key = "a".repeat(64), owner = "b".repeat(64);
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
  return { Authorization: `Bearer ${credential}`, "X-Controller-Time": time, "X-Controller-Nonce": nonce, "X-Controller-Proof": btoa(String.fromCharCode(...signature)) };
}
async function authorizedFetch(url: string, options: RequestInit = {}) {
  const headers = new Headers(options.headers);
  const credential = headers.get("Authorization")?.slice(7);
  if (credential && (url.includes("/v1/clients") || url.endsWith("/connect")))
    for (const [name, value] of Object.entries(await signedHeaders(url, credential))) headers.set(name, value);
  return SELF.fetch(url, { ...options, headers });
}
const sockets: WebSocket[] = [];
const id = () => crypto.randomUUID().replaceAll("-", "").slice(0, 16).toUpperCase();
const receive = (ws: WebSocket) => new Promise<string | ArrayBuffer>((resolve, reject) => {
  ws.addEventListener("message", e => resolve(e.data as string | ArrayBuffer), { once: true });
  ws.addEventListener("close", () => reject(new Error("closed")), { once: true });
});
const alarmAt = (room: string) => runInDurableObject(env.SESSIONS.getByName(room), (_, state) => state.storage.getAlarm());
async function connect(room: string, action: string, ownerKey?: string, name?: string, automaticWan = false) {
  const headers: Record<string, string> = { Authorization: `Bearer ${key}`, Upgrade: "websocket" };
  if (ownerKey) headers["X-Session-Key"] = ownerKey;
  if (action === "connect") headers["CF-Connecting-IP"] = "203.0.113.47";
  if (automaticWan) headers["X-Automatic-WAN"] = "1";
  if (name) headers["X-Computer-Name"] = encodeURIComponent(name);
  const response = await authorizedFetch(`https://relay/v1/sessions/${room}/${action}`, { headers });
  expect(response.status).toBe(101);
  const ws = response.webSocket!; ws.binaryType = "arraybuffer"; ws.accept(); sockets.push(ws); return ws;
}
afterEach(() => { for (const ws of sockets.splice(0)) ws.close(); });

const protectedKey = "d".repeat(64);
const secret = () => id().repeat(4);
const access = (body: object, bearer = protectedKey) => SELF.fetch("https://relay/v1/access", {
  method: "POST", headers: { Authorization: "Bearer " + bearer }, body: JSON.stringify(body)
});
const accept = (response: Response) => {
  expect(response.status).toBe(101);
  const socket = response.webSocket!; socket.accept(); sockets.push(socket); return socket;
};
const protectedSocket = async (room: string, action: string, fingerprint = "", name = "PC") => {
  const url = "https://relay/v1/sessions/" + room + "/" + action;
  return authorizedFetch(url, { headers: { Authorization: "Bearer " + protectedKey, Upgrade: "websocket",
    "X-Session-Key": owner, "X-Computer-Name": encodeURIComponent(name), "X-Computer-Fingerprint": fingerprint } });
};
async function roster(change: object = {}) {
  const body = JSON.stringify(change), url = "https://relay/v1/roster?sha256=" + await digest(body);
  return SELF.fetch(url, { method: "POST", headers: await signedHeaders(url, protectedKey), body });
}
async function devices(change: object = {}) {
  return (await (await roster(change)).json<{ devices: { fingerprint: string; name: string; platform: string }[] }>()).devices;
}
async function pair(action: string, data: object, sign = false, changeBody?: string) {
  const body = JSON.stringify(data);
  const url = "https://relay/v1/pair/" + action + (sign ? "?sha256=" + await digest(body) : "");
  return SELF.fetch(url, { method: "POST", headers: sign ? await signedHeaders(url, protectedKey) : {},
    body: changeBody ?? body });
}
async function receiver() {
  const publicKey = async () => {
    const keys = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, true, ["sign", "verify"]);
    return toBase64(await crypto.subtle.exportKey("spki", keys.publicKey));
  };
  return { secret: secret(), name: "P10P Yolande", publicKey: await publicKey(), encryptionKey: await publicKey() };
}
async function approveReceiver(fingerprint: string) {
  const phone = { ...await receiver(), fingerprint }, host = { secret: secret(), name: "PC" };
  const { code } = await (await pair("start", phone)).json<{ code: string }>();
  expect((await pair("claim", { ...host, code }, true)).status).toBe(200);
  const { challenge } = await (await pair("status", phone)).json<{ challenge: string }>();
  const envelope = { format: "RemoteDebugger.MobileEnrollment.v1", ephemeralKey: phone.publicKey,
    nonce: btoa("n".repeat(12)), ciphertext: btoa("c".repeat(32)), signature: btoa("s".repeat(64)) };
  expect((await pair("approve", { secret: host.secret, challenge, envelope }, true)).status).toBe(200);
}

describe("phone setup", () => {
  it("binds controller approval to one matching code, challenge and exact signed body", async () => {
    const phone = { ...await receiver(), fingerprint: secret() }, host = { secret: secret(), name: "PC" };
    const row = { name: phone.name, fingerprint: phone.fingerprint, platform: "android" };
    const old = { ...phone, secret: secret() };
    const previous = await (await pair("start", old)).json<{ code: string }>();
    await pair("claim", { ...host, code: previous.code }, true);
    await roster({ remove: phone.fingerprint });
    expect((await pair("status", old)).status).toBe(404);
    expect((await access({ fingerprint: phone.fingerprint })).status).toBe(410);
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
    expect((await pair("approve", { ...approve, envelope: { ...envelope, ciphertext: "A".repeat(7900) } }, true)).status).toBe(400);
    expect((await pair("approve", { ...approve, challenge: secret() }, true)).status).toBe(409);
    expect(await devices({ observed: [row] })).not.toContainEqual(row);
    expect(await (await pair("approve", approve, true)).json()).toEqual({ ok: true });
    expect(await devices()).toContainEqual(row);
    expect((await access({ fingerprint: phone.fingerprint })).status).toBe(204);
    expect((await pair("approve", approve, true)).status).toBe(409);
    await pair("cancel", host);
    expect(await (await pair("status", phone)).json()).toEqual({ state: "approved", envelope });
    await pair("cancel", phone);
    expect((await pair("status", phone)).status).toBe(404);
  });

  it("allows only one receiver to scan an invitation and invalidates both sides on cancellation", async () => {
    const a = await receiver(), b = await receiver(), host = { secret: secret(), name: "Patrice" };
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
      { ...env, PROTECTED_ACCESS_KEY: protectedKey, ANDROID_RELEASE: assets });
    const download = await redeem();
    expect(download.headers.get("Content-Type")).toBe("application/vnd.android.package-archive");
    expect(new TextDecoder().decode(await download.arrayBuffer())).toBe("/receiver.apk");
    expect((await redeem()).status).toBe(410);
    expect((await SELF.fetch("https://relay/receiver.apk")).status).toBe(401);
  });
});

describe("private encrypted transport relay", () => {
  it("only discloses a private access status for a valid protected fingerprint", async () => {
    const fingerprint = "A".repeat(64);
    for (const [body, bearer, status] of [
      [{ fingerprint }, protectedKey, 204], [{ fingerprint }, key, 403], [{ fingerprint }, owner, 401],
      [{ fingerprint: fingerprint.toLowerCase() }, protectedKey, 400], [{ fingerprint, mobile: 1 }, protectedKey, 400],
      [{ fingerprint, other: 1 }, protectedKey, 400], [{ fingerprint, mobile: true }, protectedKey, 403]
    ] as const) {
      const response = await access(body, bearer);
      expect(response.status).toBe(status);
      expect(response.headers.get("Cache-Control")).toBe("no-store");
      expect(await response.text()).toBe("");
    }
    expect((await protectedSocket(id(), "agent")).status).toBe(400);
    expect((await roster({ controllerFingerprint: "bad" })).status).toBe(400);
    // An existing 0.9.3 marker has neither a time nor a mobile binding.
    const directory = env.DIRECTORY.getByName("private-clients-" + (await digest(protectedKey)).toLowerCase());
    await runInDurableObject(directory, (_, state) => {
      state.storage.sql.exec("INSERT INTO roster_removed VALUES (?)", fingerprint);
    });
    await evictDurableObject(directory);
    expect((await access({ fingerprint, mobile: true })).status).toBe(410);
    expect((await roster({ controllerFingerprint: fingerprint })).status).toBe(410);
    expect((await protectedSocket(id(), "agent", fingerprint)).status).toBe(410);
  });

  it("restricts the roster to signed, non-replayed protected controller snapshots", async () => {
    const body = '{"known":[]}', url = "https://relay/v1/roster?sha256=" + await digest(body);
    const headers = await signedHeaders(url, protectedKey);
    const post = (h: HeadersInit, raw = body) => SELF.fetch(url, { method: "POST", headers: h, body: raw });
    expect((await post({ Authorization: headers.Authorization })).status).toBe(403);
    expect((await post(await signedHeaders(url, key))).status).toBe(403);
    expect((await post(headers, body + " ")).status).toBe(403);
    const response = await post(headers);
    expect(response.status).toBe(200);
    expect(response.headers.get("Cache-Control")).toBe("no-store");
    expect((await post(headers)).status).toBe(403);
    const stale = { name: "PC", fingerprint: secret(), platform: "windows" };
    expect(await devices({ known: [stale] })).not.toContainEqual(stale);
    expect((await roster({ observed: [{ ...stale, fingerprint: "invalid" }] })).status).toBe(400);
    expect((await roster({ observed: Array(129).fill(stale) })).status).toBe(400);
    expect((await roster({ remove: stale.fingerprint, add: stale })).status).toBe(400);
    expect((await roster({ remove: "bad" })).status).toBe(400);
  });

  it("recovers existing registrations and retains the latest name after disconnect without saving routes", async () => {
    const fingerprint = secret(), saved = { fingerprint, name: "Yolande", platform: "android" };
    const pc = { fingerprint: secret(), name: "PC", platform: "windows" };
    const directory = env.DIRECTORY.getByName("private-clients-" + (await digest(protectedKey)).toLowerCase());
    const register = async (name: string, room = id()) => {
      const socket = accept(await protectedSocket(room, "agent", fingerprint.toLowerCase(), name + " (Android)"));
      await receive(socket);
      return socket;
    };
    const first = await register(saved.name);
    // Simulate deployment with an existing live registration and no history table.
    await runInDurableObject(directory, (_, state) => { state.storage.sql.exec("DROP TABLE roster"); });
    await evictDurableObject(directory);
    expect(await devices({ observed: [pc, pc] })).toEqual([saved, pc]);
    first.close();
    const last = await register("P10P Yolande");
    last.close();
    const list = async () => (await authorizedFetch("https://relay/v1/clients", { headers: { Authorization: "Bearer " + protectedKey } })).json();
    await expect.poll(list).toEqual([]);
    await evictDurableObject(directory);
    const renamed = { ...saved, name: "P10P Yolande" };
    expect(await devices({ observed: [saved] })).toEqual([renamed, pc]);

    // Prime the live cache, then delete while connected. Registration, rollout
    // recovery and stale observations must all respect the same removal marker.
    const room = id(), active = await register(renamed.name, room);
    const open = receive(active), control = accept(await protectedSocket(room, "connect"));
    const channel = "channels/" + JSON.parse(await open as string).channel;
    const ready = receive(control), stream = accept(await protectedSocket(room, channel));
    expect(await ready).toBe("ready");
    await evictDurableObject(env.SESSIONS.getByName(room));
    expect(await list()).toHaveLength(1);
    expect(await devices({ remove: fingerprint })).toEqual([pc]);
    expect(await list()).toEqual([]);
    await expect.poll(() => [active, control, stream].every(s => s.readyState !== WebSocket.OPEN)).toBe(true);
    expect((await protectedSocket(room, "connect")).status).toBe(404);
    expect((await protectedSocket(room, channel)).status).toBe(404);
    expect((await protectedSocket(id(), "agent", fingerprint.toLowerCase())).status).toBe(410);
    await evictDurableObject(directory);
    expect(await list()).toEqual([]);
    expect(await devices({ known: [saved] })).toEqual([pc]);
    expect(await devices({ observed: [renamed] })).toEqual([pc]);
    expect(await devices({ remove: pc.fingerprint })).toEqual([]);
    expect(await devices()).toEqual([]);
    expect(await devices({ add: renamed })).toEqual([]);
    expect(await devices({ add: pc })).toEqual([]);
    expect((await protectedSocket(room, "agent", fingerprint)).status).toBe(410);
    expect(await list()).toEqual([]);
  });

  it("serves only the two Android release files to protected devices", async () => {
    const protectedKey = "d".repeat(64), headers = { Authorization: `Bearer ${protectedKey}` };
    const assets = { async fetch(request: Request) {
      expect(request.headers.has("Authorization")).toBe(false);
      expect(request.redirect).toBe("manual");
      return new Response(request.url);
    } } as Fetcher;
    for (const name of ["latest.json", "latest.apk"]) {
      const url = "https://relay/v1/android/" + name;
      expect((await SELF.fetch(url)).status).toBe(401);
      expect((await SELF.fetch(url, { headers: { Authorization: `Bearer ${key}` } })).status).toBe(403);
      expect((await SELF.fetch(url, { method: "PUT", headers })).status).toBe(405);
      expect((await SELF.fetch("https://relay/" + name)).status).toBe(401);
      const response = await relay.fetch(new Request(url, { headers }),
        { ...env, PROTECTED_ACCESS_KEY: protectedKey, ANDROID_RELEASE: assets });
      expect(response.headers.get("Cache-Control")).toBe("no-store");
      expect(new Uint8Array(await response.arrayBuffer())).toEqual(new TextEncoder().encode("https://relay/" + name));
    }
    expect((await SELF.fetch("https://relay/v1/android/other.apk", { headers })).status).toBe(426);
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
      const headers = { ...await signedHeaders(url, undefined, undefined, sender), "X-Controller-Delegation": delegation };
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

    const pc = { name: "PC", fingerprint: secret(), platform: "windows" };
    const controllerFingerprint = secret(), binding = { controllerFingerprint };
    const renewed = now + 90 * 86400 + 60;
    const phoneHeaders = async (endpoint: string, expiry: number) => ({
      ...await signedHeaders(endpoint, protectedKey, undefined, senderKey),
      "X-Controller-Delegation": await delegate(expiry, await digest(protectedKey.toUpperCase()))
    });
    const fromPhone = async (change: object, expiry = renewed) => {
      const body = JSON.stringify(change), endpoint = "https://relay/v1/roster?sha256=" + await digest(body);
      return SELF.fetch(endpoint, { method: "POST", headers: await phoneHeaders(endpoint, expiry), body });
    };
    // A previous removal can predate the first 0.9.4 controller binding.
    expect((await fromPhone({})).status).toBe(403);
    await roster({ remove: controllerFingerprint });
    await approveReceiver(controllerFingerprint);
    expect((await fromPhone(binding, now + 600)).status).toBe(403);
    const windows = await (await roster({ observed: [pc] })).json<{ devices: object[] }>();
    expect(windows.devices).toContainEqual(pc);
    expect(await (await fromPhone(binding)).json()).toEqual(windows);
    expect((await fromPhone({ controllerFingerprint: secret() })).status).toBe(403);
    const remaining = await (await fromPhone({ remove: pc.fingerprint })).json<{ devices: object[] }>();
    expect(remaining.devices).not.toContainEqual(pc);
    expect(await devices({ observed: [pc] })).toEqual(remaining.devices);
    expect(await (await fromPhone({ add: pc })).json()).toEqual(remaining);

    const room = id(), fingerprint = secret(), agent = accept(await protectedSocket(room, "agent", fingerprint));
    await receive(agent);
    const endpoint = "https://relay/v1/sessions/" + room + "/connect";
    const connectMobile = async () => SELF.fetch(endpoint, { headers: {
      ...await phoneHeaders(endpoint, renewed), Upgrade: "websocket", "X-Verified-Mobile": "false" } });
    const open = receive(agent), control = accept(await connectMobile());
    const channel = "channels/" + JSON.parse(await open as string).channel;
    const ready = receive(control), stream = accept(await protectedSocket(room, channel));
    await ready;
    const pending = receive(agent), waiting = accept(await connectMobile());
    const pendingChannel = "channels/" + JSON.parse(await pending as string).channel;
    const pcOpen = receive(agent), rootController = accept(await protectedSocket(room, "connect")); await pcOpen;
    expect((await access({ fingerprint, mobile: true })).status).toBe(204);
    await devices({ remove: controllerFingerprint });
    await expect.poll(() => [control, stream, waiting].every(s => s.readyState !== WebSocket.OPEN)).toBe(true);
    expect(rootController.readyState).toBe(WebSocket.OPEN);
    expect(agent.readyState).toBe(WebSocket.OPEN);
    expect((await protectedSocket(room, pendingChannel)).status).toBe(404);
    expect((await connectMobile()).status).toBe(403);
    expect((await access({ fingerprint, mobile: true })).status).toBe(403);
    expect((await access({ fingerprint })).status).toBe(204);
    expect((await fromPhone(binding)).status).toBe(410);
    await approveReceiver(controllerFingerprint);
    expect((await fromPhone({})).status).toBe(403);
    expect((await fromPhone(binding)).status).toBe(403);
    expect((await access({ fingerprint, mobile: true })).status).toBe(403);
    await roster({ remove: controllerFingerprint });
    expect((await fromPhone(binding, renewed + 60)).status).toBe(200);
    expect((await access({ fingerprint: controllerFingerprint, mobile: true })).status).toBe(204);
    expect((await fromPhone(binding)).status).toBe(403);
  });

  it("requires controller proof and rejects replay, expired, and differently bound requests", async () => {
    const url = "https://relay/v1/clients";
    expect((await SELF.fetch(url, { headers: { Authorization: `Bearer ${key}` } })).status).toBe(403);
    expect((await SELF.fetch(`https://relay/v1/sessions/${id()}/connect`, { headers: { Authorization: `Bearer ${key}`, Upgrade: "websocket", "X-Controller-Verified": "true" } })).status).toBe(403);
    const headers = await signedHeaders(url);
    expect((await SELF.fetch(url, { headers })).status).toBe(200);
    await evictDurableObject(env.DIRECTORY.getByName("private-clients"));
    expect((await SELF.fetch(url, { headers })).status).toBe(403);
    expect((await SELF.fetch(url, { headers: await signedHeaders(url, key, Math.floor(Date.now() / 1000 - 120).toString()) })).status).toBe(403);
    expect((await SELF.fetch(url, { headers: await signedHeaders(url + "?different=1") })).status).toBe(403);
    const crossScope = await signedHeaders(url);
    crossScope.Authorization = `Bearer ${"d".repeat(64)}`;
    expect((await SELF.fetch(url, { headers: crossScope })).status).toBe(403);
    const wrong = await signedHeaders(url); wrong["X-Controller-Proof"] = btoa("x".repeat(64));
    expect((await SELF.fetch(url, { headers: wrong })).status).toBe(403);
  });

  it("publishes a stable fingerprint and cleans ownership after the last disconnect", async () => {
    const room = id(), fingerprint = "e".repeat(64);
    const headers = { Authorization: `Bearer ${key}`, Upgrade: "websocket", "X-Session-Key": owner, "X-Computer-Name": "PC", "X-Computer-Fingerprint": fingerprint };
    expect((await authorizedFetch(`https://relay/v1/sessions/${room}/agent`, { headers: { ...headers, "X-Computer-Fingerprint": "invalid" } })).status).toBe(400);
    const response = await authorizedFetch(`https://relay/v1/sessions/${room}/agent`, { headers });
    const agent = response.webSocket!; agent.accept(); sockets.push(agent); await receive(agent);
    const list = await authorizedFetch("https://relay/v1/clients", { headers: { Authorization: `Bearer ${key}` } });
    expect(await list.json()).toContainEqual({ id: room, name: "PC", fingerprint });
    agent.close();
    await expect.poll(() => alarmAt(room)).not.toBeNull();
    await runDurableObjectAlarm(env.SESSIONS.getByName(room));
    expect(await runInDurableObject(env.SESSIONS.getByName(room), (_, state) => state.storage.get("owner"))).toBeUndefined();
  });
  it("isolates migrated computers from every legacy directory and channel request", async () => {
    const room = id(), fingerprint = secret();
    const response = await authorizedFetch(`https://relay/v1/sessions/${room}/agent`, {
      headers: { Authorization: `Bearer ${"d".repeat(64)}`, Upgrade: "websocket", "X-Session-Key": owner, "X-Computer-Name": "Protected PC", "X-Computer-Fingerprint": fingerprint }
    });
    expect(response.status).toBe(101);
    const agent = response.webSocket!; agent.accept(); sockets.push(agent); await receive(agent);
    const oldList = await authorizedFetch("https://relay/v1/clients", { headers: { Authorization: `Bearer ${key}` } });
    expect(await oldList.json()).not.toContainEqual({ id: room, name: "Protected PC" });
    const newList = await authorizedFetch("https://relay/v1/clients", { headers: { Authorization: `Bearer ${"d".repeat(64)}` } });
    expect(await newList.json()).toContainEqual({ id: room, name: "Protected PC", fingerprint });
    for (const action of ["connect", "agent", `channels/${"e".repeat(32)}`]) {
      expect((await authorizedFetch(`https://relay/v1/sessions/${room}/${action}`, {
        headers: { Authorization: `Bearer ${key}`, Upgrade: "websocket", "X-Session-Key": owner, "X-Access-Scope": "forged" }
      })).status).toBe(404);
    }
  });
  it("privately discovers live computers by name and removes disconnected clients", async () => {
    expect((await authorizedFetch("https://relay/v1/clients")).status).toBe(401);
    expect((await authorizedFetch("https://relay/v1/clients", { headers: { Authorization: `Bearer ${owner}` } })).status).toBe(401);
    const room = id(), agent = await connect(room, "agent", owner, "PC-Étude"); await receive(agent);
    const list = async () => {
      const response = await authorizedFetch("https://relay/v1/clients", { headers: { Authorization: `Bearer ${key}` } });
      expect(response.headers.get("Cache-Control")).toBe("no-store");
      return await response.json() as { id: string; name: string }[];
    };
    expect(await list()).toContainEqual({ id: room, name: "PC-Étude" });
    const impostor = await authorizedFetch(`https://relay/v1/sessions/${room}/agent`, {
      headers: { Upgrade: "websocket", Authorization: `Bearer ${key}`, "X-Session-Key": "c".repeat(64), "X-Computer-Name": "Fake" }
    });
    expect(impostor.status).toBe(404);
    expect(await list()).toContainEqual({ id: room, name: "PC-Étude" });
    const replacement = await connect(room, "agent", owner, "PC-Renamed"); await receive(replacement);
    expect((await list()).filter(client => client.id === room)).toEqual([{ id: room, name: "PC-Renamed" }]);
    replacement.close();
    await expect.poll(async () => (await list()).some(client => client.id === room)).toBe(false);
  });

  it("reuses the short-lived directory cache until registration invalidates it", async () => {
    const room = id(), agent = await connect(room, "agent", owner, "PC-Cached"); await receive(agent);
    const list = async () => {
      const response = await authorizedFetch("https://relay/v1/clients", { headers: { Authorization: `Bearer ${key}` } });
      expect(response.headers.get("Cache-Control")).toBe("no-store");
      return await response.json() as { id: string; name: string }[];
    };
    expect(await list()).toContainEqual({ id: room, name: "PC-Cached" });
    await runInDurableObject(env.DIRECTORY.getByName("private-clients"), (_, state) => {
      state.storage.sql.exec("DELETE FROM clients WHERE id = ?", room);
    });
    expect(await list()).toContainEqual({ id: room, name: "PC-Cached" });

    const replacement = await connect(room, "agent", owner, "PC-Invalidated"); await receive(replacement);
    await expect.poll(async () => (await list()).filter(client => client.id === room)).toEqual([{ id: room, name: "PC-Invalidated" }]);
    replacement.close();
    await expect.poll(async () => (await list()).some(client => client.id === room)).toBe(false);
  });

  it("migrates an old directory schema and prunes an ended session after a cold start", async () => {
    const directory = env.DIRECTORY.getByName(`migration-${id()}`), room = id();
    await runInDurableObject(directory, (_, state) => {
      state.storage.sql.exec("ALTER TABLE clients DROP COLUMN generation");
      state.storage.sql.exec("INSERT INTO clients (id, registered) VALUES (?, ?)", room, Date.now());
    });
    await evictDurableObject(directory);

    const columns = await runInDurableObject(directory, (_, state) =>
      state.storage.sql.exec<{ name: string }>("PRAGMA table_info(clients)").toArray());
    expect(columns.some(column => column.name === "generation")).toBe(true);
    expect(await runInDurableObject(directory, directoryObject => directoryObject.list("legacy"))).toEqual([]);
    expect(await runInDurableObject(directory, (_, state) =>
      state.storage.sql.exec<{ id: string }>("SELECT id FROM clients").toArray())).toEqual([]);
  });

  it("rejects missing hosting credentials and unknown sessions", async () => {
    expect((await authorizedFetch("https://relay/v1/sessions/1111111111111111/agent", { headers: { Upgrade: "websocket" } })).status).toBe(401);
    expect((await authorizedFetch(`https://relay/v1/sessions/${id()}/connect`, { headers: { Upgrade: "websocket", Authorization: `Bearer ${key}` } })).status).toBe(404);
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

  it("prevents another agent from replacing the invitation owner", async () => {
    const room = id(), agent = await connect(room, "agent", owner); await receive(agent);
    const response = await authorizedFetch(`https://relay/v1/sessions/${room}/agent`, {
      headers: { Upgrade: "websocket", Authorization: `Bearer ${key}`, "X-Session-Key": "c".repeat(64) }
    });
    expect(response.status).toBe(404);
  });

  it("does not let a stale disconnect close a replacement registration", async () => {
    const room = id(), first = await connect(room, "agent", owner, "PC-Old"); await receive(first);
    const second = await connect(room, "agent", owner, "PC-New"); await receive(second);
    const open = receive(second), controller = await connect(room, "connect");
    expect(JSON.parse(await open as string).type).toBe("open");
    expect(controller.readyState).toBe(WebSocket.OPEN);
    const list = await authorizedFetch("https://relay/v1/clients", { headers: { Authorization: `Bearer ${key}` } });
    expect(await list.json()).toContainEqual({ id: room, name: "PC-New" });
  });
});
