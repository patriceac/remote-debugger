import { isFingerprint } from "./device";

type Target = { fingerprint: string; issuer: string; gated: number; signed: number; retired: number };
type Link = {
  role: "agent" | "controller" | "stream"; fingerprint: string; session: string;
  generation: string; channel: string; created: number; owner?: string; source?: string; until?: number;
  window?: number; bytes?: number;
};
const link = (socket: WebSocket): Link => socket.deserializeAttachment();
const deny = () => new Response(null, { status: 403, headers: { "Cache-Control": "no-store" } });
const open = (socket: WebSocket) => socket.readyState === WebSocket.OPEN;
const maxAge = 30 * 60 * 1000;

// These sockets belong only to the scoped directory. They never enter a
// SupportSession or the live device list. The legacy registration is a hint,
// not identity proof. The Windows updater pins the inner TLS certificate.
export class WindowsMigration {
  constructor(private ctx: DurableObjectState, private member: (fp: string) => boolean) {
    this.sql.exec("CREATE TABLE IF NOT EXISTS windows_upgrade (fingerprint TEXT PRIMARY KEY, issuer TEXT, gated INTEGER, signed INTEGER DEFAULT 0, retired INTEGER DEFAULT 0)");
  }
  private get sql() { return this.ctx.storage.sql; }
  private sockets(tag: string) { return this.ctx.getWebSockets(tag).filter(open); }
  private target(fp: string) {
    const row = this.sql.exec<Target>("SELECT * FROM windows_upgrade WHERE fingerprint=? AND signed=0 AND retired=0", fp).toArray()[0];
    return row && this.member(fp) && this.member(row.issuer) ? row : null;
  }
  private agent(fp: string) {
    const socket = this.sockets("target:" + fp).find(ws => link(ws).role === "agent");
    if (socket) {
      const born = link(socket).created;
      const seen = this.ctx.getWebSocketAutoResponseTimestamp(socket)?.getTime() ?? born;
      if (Date.now() - seen < 60000 && Date.now() - born < maxAge) return socket;
      this.close(socket);
    }
    return null;
  }

  admin(actor: string, raw: string) {
    if (!this.member(actor)) return 403;
    const rows = this.sql.exec<Target>("SELECT * FROM windows_upgrade").toArray();
    if (rows.some(row => row.issuer !== actor)) return 403;
    if (!raw) return rows.filter(r => !r.retired).map(r => {
      const socket = !r.signed && this.agent(r.fingerprint);
      return { fingerprint: r.fingerprint, accessGate: !!r.gated, signed: !!r.signed, sessionId: socket ? link(socket).session : null };
    });
    let body;
    try { body = JSON.parse(raw); } catch { return 400; }
    if (body?.action === "arm") {
      if (rows.length) return 409;
      const targets: { fingerprint: string; accessGate: boolean }[] = body.targets;
      if (Object.keys(body).length !== 2 || !Array.isArray(targets) || targets.length !== 4 ||
          targets.some(t => !isFingerprint(t?.fingerprint) || t.fingerprint === actor || typeof t.accessGate !== "boolean" ||
              Object.keys(t).length !== 2 || !this.member(t.fingerprint)) ||
          new Set(targets.map(t => t.fingerprint)).size !== 4 || targets.filter(t => t.accessGate).length !== 1) return 400;
      this.ctx.storage.transactionSync(() => {
        for (const t of targets) this.sql.exec("INSERT INTO windows_upgrade (fingerprint,issuer,gated) VALUES (?,?,?)", t.fingerprint, actor, Number(t.accessGate));
      });
      return 204;
    }
    if (!isFingerprint(body?.fingerprint)) return 400;
    const fp = body.fingerprint;
    if (body.action === "complete" && Object.keys(body).length === 2) {
      if (!rows.some(r => r.fingerprint === fp && r.signed)) return 409;
      this.retire(fp, false);
      return 204;
    }
    if (body.action !== "authorize" || Object.keys(body).length !== 3 || typeof body.sessionId !== "string") return 400;
    const agent = this.agent(fp);
    if (!agent || !this.target(fp)?.gated || link(agent).session !== body.sessionId || !this.paired(link(agent))) return 409;
    agent.serializeAttachment({ ...link(agent), until: Date.now() + 15000 });
    return 204;
  }

  // Only a committed registration closes the upgrade route. Neither a trial
  // nor a rollback can reopen a closed route or restore a removed member.
  retire(fp: string, signed: boolean) {
    const rows = this.sql.exec<{ fingerprint: string }>(signed
      ? "UPDATE windows_upgrade SET signed=1 WHERE fingerprint=? AND signed=0 AND retired=0 RETURNING fingerprint"
      : "UPDATE windows_upgrade SET retired=1 WHERE (fingerprint=?1 OR issuer=?1) AND retired=0 RETURNING fingerprint", fp).toArray();
    for (const row of rows) for (const socket of this.sockets("target:" + row.fingerprint)) this.close(socket);
  }

  private paired(agent: Link) {
    return this.sockets("target:" + agent.fingerprint).some(ws => {
      const state = link(ws);
      return state.role === "controller" && state.generation === agent.generation && this.sockets("channel:" + state.channel).length === 2;
    });
  }

  // 0.9.4 requests a desktop lease before its administrator challenge. The
  // issuer arms this only after verifying the receiver's certificate over TLS.
  access(fp: string, source: string) {
    const agent = this.target(fp)?.gated && this.agent(fp);
    if (!agent || !source) return false;
    const state = link(agent);
    if (state.source !== source || (state.until ?? 0) <= Date.now() || !this.paired(state)) return false;
    agent.serializeAttachment({ ...state, until: 0 });
    return true;
  }

  socket(request: Request) {
    const [, session, action, channel] = new URL(request.url).pathname.split("/");
    const header = (name: string) => request.headers.get(name) ?? "";
    const now = Date.now();
    const source = header("source"), owner = header("owner");
    const agent = this.sockets("session:" + session).find(ws => link(ws).role === "agent");
    const fp = action === "channels" && agent ? link(agent).fingerprint : header("target");
    const selected = this.target(fp);
    if (!selected) return deny();

    const accept = (state: Link) => {
      const [client, server] = Object.values(new WebSocketPair());
      this.ctx.acceptWebSocket(server, ["session:" + session, "target:" + fp, "channel:" + state.channel]);
      server.serializeAttachment(state);
      return { server, response: new Response(null, { status: 101, webSocket: client }) };
    };
    if (action === "agent") {
      if (!owner || !source || agent || this.agent(fp)) return deny();
      const { server, response } = accept({ role: "agent", session, fingerprint: fp, source, owner,
        generation: crypto.randomUUID(), channel: "", created: now });
      server.send(JSON.stringify({ type: "registered", publicIp: "" }));
      this.ctx.waitUntil(this.schedule());
      return response;
    }
    if (!agent || this.agent(fp) !== agent) return deny();
    const registration = link(agent);
    const base = { session, fingerprint: fp, created: now, generation: registration.generation };
    if (action === "upgrade") {
      if (header("issuer") !== selected.issuer || this.sockets("target:" + fp).filter(ws => link(ws).role === "controller").length >= 12) return deny();
      const id = crypto.randomUUID().replaceAll("-", "");
      const { response } = accept({ ...base, role: "controller", channel: id });
      agent.send(JSON.stringify({ type: "open", channel: id }));
      return response;
    }
    if (action !== "channels" || !channel || registration.source !== source || registration.owner !== owner) return deny();
    const peers = this.sockets("channel:" + channel);
    if (peers.length !== 1) return deny();
    const peer = link(peers[0]);
    if (peer.role !== "controller" || peer.generation !== registration.generation || now - peer.created > 30000) return deny();
    const { response } = accept({ ...base, role: "stream", channel });
    peers[0].send("ready");
    return response;
  }

  message(socket: WebSocket, data: string | ArrayBuffer) {
    const state = link(socket), now = Date.now();
    if (state.role === "agent" || typeof data === "string" || data.byteLength > 65536 || now - state.created > maxAge) {
      this.close(socket); return;
    }
    if (now - (state.window ?? 0) >= 1000) { state.window = now; state.bytes = 0; }
    state.bytes = (state.bytes ?? 0) + data.byteLength;
    if (state.bytes > 16 * 1024 * 1024) { this.close(socket); return; }
    socket.serializeAttachment(state);
    const peer = this.sockets("channel:" + state.channel).find(ws => ws !== socket);
    if (!peer || link(peer).generation !== state.generation) { this.close(socket); return; }
    try { peer.send(data); } catch { this.close(socket); }
  }

  close(socket: WebSocket) {
    const state = link(socket);
    const tag = state.role === "agent" ? "target:" + state.fingerprint : "channel:" + state.channel;
    for (const ws of this.sockets(tag)) if (link(ws).generation === state.generation) {
      try { ws.close(1000, "Upgrade channel closed"); } catch { /* Already closed. */ }
    }
    if (state.role !== "agent") {
      const agent = this.sockets("target:" + state.fingerprint).find(ws => link(ws).role === "agent");
      if (agent && link(agent).until && !this.paired(link(agent))) agent.serializeAttachment({ ...link(agent), until: 0 });
    }
  }

  private async schedule() {
    if (await this.ctx.storage.getAlarm() === null) await this.ctx.storage.setAlarm(Date.now() + 30000);
  }

  async alarm() {
    for (const socket of this.ctx.getWebSockets().filter(open)) {
      const state = link(socket);
      if (state.role === "agent") this.agent(state.fingerprint);
      else if (Date.now() - state.created > maxAge ||
          (Date.now() - state.created > 30000 && this.sockets("channel:" + state.channel).length !== 2)) this.close(socket);
    }
    if (this.ctx.getWebSockets().some(open)) await this.ctx.storage.setAlarm(Date.now() + 30000);
  }
}
