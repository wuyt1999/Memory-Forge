import { defineConfig } from "@playwright/test";
import base from "./playwright.config";
export default defineConfig(base, {
  testDir: "./lab-e2e",
  outputDir: "./test-results/lab-a",
  timeout: 90_000,
  use: { trace: "off" },
});
