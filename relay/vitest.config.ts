import { defineConfig } from "vitest/config";
import { cloudflareTest } from "@cloudflare/vitest-pool-workers";

export default defineConfig({
  plugins: [cloudflareTest({
    wrangler: { configPath: "./wrangler.jsonc" },
    miniflare: { bindings: {
      CONTROLLER_PUBLIC_KEY: "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE19IJpleMRXsNXWgvgqOigzVOON1teOo3sLF+M7fPnL2kbAWXbnLTaYlL4vipc57+ElM30kB2bg84XoYDWWc2Zw==",
      MOBILE_CONTROLLER_KEY_SHA256: "996A863B4C9A84CB8901D6959D621B63FFBE64D7E6B6CA58DB3084B51B9F5EA5",
      ACCESS_KEY: "a".repeat(64), PROTECTED_ACCESS_KEY: "d".repeat(64)
    } }
  })],
  test: { testTimeout: 15000 }
});
