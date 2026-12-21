import { createHash, X509Certificate } from "node:crypto";

export const digest = (value: string | Uint8Array) => createHash("sha256").update(value).digest("hex").toUpperCase();
export const isFingerprint = (s: unknown): s is string => typeof s === "string" && /^[A-F0-9]{64}$/.test(s);

// The roster pins the entire TLS certificate, including its public key. An
// arbitrary self-signed certificate can start enrollment but cannot join it.
export async function deviceProof(request: Request, raw: string) {
  const certificate = request.headers.get("X-Device-Certificate") ?? "";
  const time = request.headers.get("X-Device-Time") ?? "";
  const nonce = request.headers.get("X-Device-Nonce") ?? "";
  const signature = request.headers.get("X-Device-Signature") ?? "";
  if (!isFingerprint(nonce) || !/^\d{10,12}$/.test(time) || Math.abs(Date.now() - Number(time) * 1000) > 60000 ||
      !certificate || certificate.length > 8192 || !signature || signature.length > 1024) return null;
  try {
    const der = Uint8Array.from(atob(certificate), c => c.charCodeAt(0));
    const cert = new X509Certificate(der);
    if (btoa(String.fromCharCode(...cert.raw)) !== certificate) return null;
    const key = cert.publicKey;
    if (key.asymmetricKeyType !== "ec" && key.asymmetricKeyType !== "rsa") return null;
    const url = new URL(request.url);
    const message = ["RD.Device.1", request.method, url.pathname + url.search, digest(raw), time, nonce,
      request.headers.get("X-Session-Key") ?? ""].join("\n");
    const proof = Uint8Array.from(atob(signature), c => c.charCodeAt(0));
    const algorithm = key.asymmetricKeyType === "ec" ? { name: "ECDSA", namedCurve: "P-256", hash: "SHA-256" }
      : { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" };
    const spki = new Uint8Array(key.export({ type: "spki", format: "der" }));
    const verifier = await crypto.subtle.importKey("spki", spki, algorithm, false, ["verify"]);
    if (!await crypto.subtle.verify(algorithm, verifier, proof, new TextEncoder().encode(message))) return null;
    return { fingerprint: digest(der), nonce, expires: Number(time) * 1000 + 60000 };
  } catch { return null; }
}
