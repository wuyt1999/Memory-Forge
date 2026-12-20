import { expect, type Page, test } from "@playwright/test";
import { buildSeed, installMockBackend, mockCalls } from "./mock-backend";

async function start(page: Page, configured: boolean, locale = "en") {
  const seed = buildSeed();
  Object.assign(seed.snapshot, {
    isolated: true,
    liveSsh: true,
    simulations: false,
    version: "1.0.0",
    personal: {
      configured, suggested: "X:/fixture", available: false, writable: false,
      home: configured ? "X:/missing" : null,
    },
    sources: [{ id: "local", kind: "local", label: "", canEdit: false, localTools: false }],
  });
  Object.assign(seed.snapshot.settings as object, {
    locale, visiblePlatforms: ["codex"], navigationItems: ["codex"],
  });
  await installMockBackend(page, seed);
  await page.goto(configured ? "/settings" : "/");
}

test("personal first run allows SSH only, then explicit local read and write", async ({ page }) => {
  await start(page, false);
  const welcome = page.getByRole("dialog");
  await expect(welcome).toBeVisible();
  await expect(welcome.getByRole("checkbox")).not.toBeChecked();
  expect(await mockCalls(page, "personal_access")).toHaveLength(0);
  await welcome.getByRole("button", { name: "SSH only" }).click();
  await expect(welcome).toHaveCount(0);
  await page.getByRole("link", { name: "Settings · SSH" }).click();
  const access = page.locator("#local-access");
  const save = access.getByRole("button", { name: "Allow read-only access" });
  await save.click();
  await expect(page.getByRole("link", { name: "Settings · Codex" })).toBeVisible();
  await access.getByRole("checkbox").check();
  await access.getByRole("textbox").fill("X:/other");
  await expect(access.getByRole("checkbox")).not.toBeChecked();
  await access.getByRole("checkbox").check();
  await access.getByRole("button", { name: "Allow reading and editing" }).click();
  await expect.poll(async () => (await mockCalls(page, "personal_access")).map((call) => call.args)).toEqual([
    { home: null, writable: false },
    { home: "X:/fixture", writable: false },
    { home: "X:/other", writable: true },
  ]);
});

test("personal missing folder keeps SSH available and does not offer Dev import", async ({ page }) => {
  await start(page, true);
  await expect(page.locator("#local-access").getByRole("alert")).toContainText("Folder unavailable");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  expect(await mockCalls(page, "personal_dev_profiles")).toHaveLength(0);
  await expect(page.getByRole("button", { name: "Import from Dev" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Import SSH config" })).toBeVisible();
  expect(await mockCalls(page, "ssh_lab_remote")).toHaveLength(0);
  expect(await mockCalls(page, "ssh_live_trust")).toHaveLength(0);
  await page.goto("/about");
  await expect(page.getByRole("heading", { name: "Memory Forge · v1.0.0" })).toBeVisible();
  await expect(page.getByText("Unofficial enhanced edition", { exact: true })).toBeVisible();
  await expect(page.getByText("Maintained independently by Yutian.", { exact: false })).toContainText("VoidCraft");
  await expect(page.getByRole("button", { name: "Upstream GitHub" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Check for Updates" })).toBeDisabled();
  expect(await mockCalls(page, "check_update")).toHaveLength(0);
});

test("Chinese About identifies the fork without renaming Memory Forge", async ({ page }) => {
  await page.setViewportSize({ width: 720, height: 620 });
  await start(page, true, "zh-CN");
  await page.goto("/about");
  await expect(page.getByRole("heading", { name: "记忆锻造 · v1.0.0" })).toBeVisible();
  const card = page.locator("section").filter({ has: page.getByRole("heading", { level: 1 }) });
  await expect(card.getByText("Memory Forge", { exact: true })).toBeVisible();
  await expect(card.getByText("非官方增强版", { exact: true })).toBeVisible();
  await expect(card).toContainText("由 Yutian 独立维护，基于 VoidCraft 的 Memory Forge");
  await expect(card.getByRole("button", { name: "原项目 GitHub" })).toBeVisible();
  // The decorative reticle extends one pixel beyond the panel. Check actual content.
  const fits = await card.evaluate((node) => {
    const bounds = node.getBoundingClientRect();
    return Array.from(node.querySelectorAll("h1, span, p, button")).every((item) => {
      const rect = item.getBoundingClientRect();
      return rect.left >= bounds.left && rect.right <= bounds.right && rect.right <= window.innerWidth;
    });
  });
  expect(fits).toBe(true);
  expect(await mockCalls(page, "check_update")).toHaveLength(0);
});
