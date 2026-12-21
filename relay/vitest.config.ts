import { defineConfig } from "vitest/config";
import { cloudflareTest } from "@cloudflare/vitest-pool-workers";
import { createHash } from "node:crypto";
import { seed } from "./tests/device-fixtures.ts";

const hash = (value: string) => createHash("sha256").update(value).digest("hex");

export default defineConfig({
  plugins: [cloudflareTest({
    wrangler: { configPath: "./wrangler.jsonc" },
    miniflare: { bindings: {
      CONTROLLER_PUBLIC_KEY: "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE19IJpleMRXsNXWgvgqOigzVOON1teOo3sLF+M7fPnL2kbAWXbnLTaYlL4vipc57+ElM30kB2bg84XoYDWWc2Zw==",
      MOBILE_CONTROLLER_KEY_SHA256: "996A863B4C9A84CB8901D6959D621B63FFBE64D7E6B6CA58DB3084B51B9F5EA5",
      RD_DIRECTORY_ID: hash("d".repeat(64)),
      RD_GROUP_ID: hash("D".repeat(64)).toUpperCase(),
      RD_ROSTER_SHA256: hash(seed.map(r => r.fingerprint).sort().join(",")).toUpperCase()
    } }
  })],
  test: { testTimeout: 15000 }
});
