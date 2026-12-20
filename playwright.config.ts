import { defineConfig } from "@playwright/test";

const PORT = Number(process.env.MF_E2E_PORT ?? 1431);
if (!Number.isInteger(PORT) || PORT < 1024 || PORT > 65_535) {
  throw new Error("MF_E2E_PORT must be an integer from 1024 to 65535");
}
const channel = process.env.E2E_BROWSER_CHANNEL || "msedge";

export default defineConfig({
  testDir: "./e2e",
  globalSetup: "./e2e/warmup.ts",
  fullyParallel: false,
  workers: 1,
  timeout: 30_000,
  expect: { timeout: 5000 },
  reporter: [["list"]],
  use: {
    baseURL: `http://localhost:${PORT}`,
    channel: channel === "chromium" ? undefined : channel,
    viewport: { width: 1280, height: 820 },
    trace: "retain-on-failure",
  },
  webServer: {
    command: `npx vite --port ${PORT} --strictPort`,
    // Probe the SPA entry used by the first lab case before its timeout starts.
    url: `http://localhost:${PORT}/settings`,
    reuseExistingServer: false,
    timeout: 60_000,
  },
});
