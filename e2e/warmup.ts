import { chromium, type FullConfig } from "@playwright/test";
import { installMockBackend } from "./mock-backend";

// Load the Vite module graph once, outside the first functional test.
// The warm-up has its own disposable context and only talks to local Vite.
export default async function warmup(config: FullConfig) {
  const { baseURL, channel } = config.projects[0].use;
  const browser = await chromium.launch({ channel });
  try {
    const page = await browser.newPage({ baseURL });
    await installMockBackend(page);
    await page.goto("/settings", { timeout: 90_000 });
    await page.locator("#root > *").first().waitFor({ state: "attached" });
  } finally {
    await browser.close();
  }
}
