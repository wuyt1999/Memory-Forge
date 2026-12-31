import { dragSpectrum } from "./spectrum";
import { expect, type Page, test } from "@playwright/test";
import {
  buildSeed,
  installMockBackend,
  type MockSeed,
  mockCalls,
} from "./mock-backend";

function host(name: string, overrides: Partial<MockSeed> = {}) {
  const seed = buildSeed(overrides);
  seed.sessions = { codex: seed.sessions.codex };
  for (const [index, row] of seed.sessions.codex.entries()) {
    row.cwd = index === 1 ? "/tenant-2/team/demo" : "/tenant-1/team/demo";
    row.displayTitle = `${name} task ${index}`;
    const detail = seed.details[`codex::${row.sessionKey}`];
    detail.cwd = row.cwd;
    detail.title = row.displayTitle;
    detail.blocks[0].content = `${name} question ${index}`;
  }
  seed.dashboard = {
    platforms: [
      { platform: "codex", count: 70, items: seed.sessions.codex.slice(0, 5) },
    ],
    recentSessions: seed.sessions.codex.slice(0, 5),
    trend: [],
  };
  return seed;
}

async function start(page: Page, overrides: Partial<MockSeed> = {}) {
  const seed = host("Local");
  seed.sourceSeeds = {
    "mock-a": host("Alpha", overrides),
    "mock-b": host("Beta"),
  };
  seed.snapshot.isolated = true;
  seed.snapshot.sources = [
    { id: "local", kind: "local", label: "", canEdit: true, localTools: false },
    {
      id: "mock-a",
      kind: "mock",
      label: "A",
      canEdit: true,
      localTools: false,
    },
    {
      id: "mock-b",
      kind: "mock",
      label: "B",
      canEdit: false,
      localTools: false,
    },
    {
      id: "ssh-fixture",
      kind: "ssh",
      label: "Research",
      canBrowse: false,
      canManageMetadata: false,
      canEdit: false,
      localTools: false,
    },
  ];
  Object.assign(seed.snapshot.settings as object, {
    visiblePlatforms: ["codex"],
    navigationItems: ["codex"],
  });
  await installMockBackend(page, seed);
  await page.goto("/");
  await expect(
    page.getByText("Local question 0", { exact: true })
  ).toBeVisible();
}

const switchTo = (page: Page, id: string) =>
  page.getByRole("combobox", { name: "Data source" }).selectOption(id);
const row = (page: Page, index = 0) =>
  page.locator(`[data-session-row-key="codex::codex-${index}"] > div`).first();
const question = (page: Page, name: string) =>
  page.getByText(`${name} question 0`, { exact: true });

test("disconnected SSH profiles cannot trigger session requests", async ({
  page,
}) => {
  await start(page);
  const selector = page.getByRole("combobox", { name: "Data source" });
  await expect(
    selector.getByRole("option", { name: "SSH · Research · Disconnected" })
  ).toBeDisabled();
  // A synthetic change event bypasses the native disabled option.
  await selector.evaluate((element) => {
    (element as HTMLSelectElement).value = "ssh-fixture";
    element.dispatchEvent(new Event("change", { bubbles: true }));
  });
  await expect(selector).toHaveValue("local");
  await expect(question(page, "Local")).toBeVisible();
  await switchTo(page, "mock-a");
  await expect(row(page)).toContainText("Alpha task 0");
  for (const command of [
    "dashboard_summary",
    "session_list",
    "session_detail",
  ]) {
    expect(
      (await mockCalls(page, command)).some(
        (call) => call.args.sourceId === "ssh-fixture"
      )
    ).toBe(false);
  }
});

test("switching only loads summaries and isolates project groups and pagination", async ({
  page,
}) => {
  await start(page);
  await switchTo(page, "mock-a");
  await expect(row(page)).toContainText("Alpha task 0");
  await expect(page.getByText("Select a session to view")).toBeVisible();
  await page.getByRole("button", { name: "/tenant-1/team/demo" }).click();
  await expect(row(page)).toHaveCount(0);
  await expect(row(page, 1)).toBeVisible();
  await page.getByRole("button", { name: "/tenant-1/team/demo" }).click();
  await page.getByRole("button", { name: "Load more" }).click();
  await expect(row(page, 69)).toContainText("Alpha task 69");
  expect(
    (await mockCalls(page, "session_detail")).every(
      (c) => c.args.sourceId === "local"
    )
  ).toBe(true);
  await switchTo(page, "mock-b");
  await expect(row(page)).toContainText("Beta task 0");
  await expect(row(page, 69)).toHaveCount(0);
});

test("matching IDs keep drafts and tabs separate and read-only blocks cannot be edited", async ({
  page,
}) => {
  await start(page);
  await question(page, "Local").dblclick();
  await page.locator("textarea").fill("local-only");
  await switchTo(page, "mock-a");
  await row(page).click();
  await question(page, "Alpha").dblclick();
  await page.locator("textarea").fill("alpha-only");
  await switchTo(page, "mock-b");
  await row(page).click();
  await question(page, "Beta").dblclick();
  await expect(page.locator("textarea")).toHaveCount(0);
  await expect(page.getByTitle("Import raw session JSONL")).toBeDisabled();
  const terminals = page.getByTitle("Toggle Terminal Panel");
  await expect(terminals).toHaveCount(2);
  await expect(terminals.first()).toBeDisabled();
  await expect(terminals.last()).toBeDisabled();
  await switchTo(page, "mock-a");
  await expect(page.locator("textarea")).toHaveValue("alpha-only");
  await page.getByRole("button", { name: "Save Changes" }).click();
  await expect(page.getByText("alpha-only", { exact: true })).toBeVisible();
  await switchTo(page, "local");
  await expect(page.locator("textarea")).toHaveValue("local-only");
  await switchTo(page, "mock-b");
  await expect(question(page, "Beta")).toBeVisible();
  const edits = await mockCalls(page, "session_edit_message");
  expect(edits.map((c) => c.args.sourceId)).toEqual(["mock-a"]);
  await page.reload();
  await expect(question(page, "Local")).toBeVisible();
  expect(
    await page.evaluate(() => localStorage.getItem("memory-forge.open-tabs"))
  ).not.toContain("Alpha");
});

test("a late detail response never replaces another host with the same session key", async ({
  page,
}) => {
  await start(page, { detailDelayMs: { "codex::codex-0": 900 } });
  await switchTo(page, "mock-a");
  await row(page).click();
  await expect
    .poll(async () =>
      (await mockCalls(page, "session_detail")).some(
        (c) => c.args.sourceId === "mock-a"
      )
    )
    .toBe(true);
  await switchTo(page, "mock-b");
  await row(page).click();
  await expect(question(page, "Beta")).toBeVisible();
  await page.waitForTimeout(1000);
  await expect(question(page, "Beta")).toBeVisible();
  await expect(question(page, "Alpha")).toHaveCount(0);
});

test("search filters and results stay within one source and failure can be retried", async ({
  page,
}) => {
  await start(page, { offline: true });
  await switchTo(page, "mock-a");
  await expect(page.getByRole("alert")).toContainText(
    "Unable to load this source"
  );
  await page.evaluate(() => {
    const mock = (
      window as unknown as {
        __mock: { hosts: Map<string, { store: MockSeed }> };
      }
    ).__mock;
    const host = mock.hosts.get("mock-a");
    if (host) {
      host.store.offline = false;
    }
  });
  await page.getByRole("button", { name: "Retry", exact: true }).click();
  await expect(row(page)).toContainText("Alpha task 0");
  const search = page.getByPlaceholder("Search sessions...");
  await search.fill("Alpha task 12");
  await expect(row(page)).toHaveCount(0);
  await expect(row(page, 12)).toBeVisible();
  await switchTo(page, "mock-b");
  await expect(search).toHaveValue("");
  await expect(row(page)).toContainText("Beta task 0");
  await switchTo(page, "mock-a");
  await expect(search).toHaveValue("Alpha task 12");
  await expect(row(page, 12)).toContainText("Alpha task 12");
});

test("switching during a save keeps follow-up reads on the originating source", async ({
  page,
}) => {
  await start(page, { editDelayMs: 750 });
  await switchTo(page, "mock-a");
  await row(page).click();
  await question(page, "Alpha").dblclick();
  await page.locator("textarea").fill("Saved while away");
  await page.getByRole("button", { name: "Save Changes" }).click();
  await switchTo(page, "mock-b");
  await row(page).click();
  await expect(question(page, "Beta")).toBeVisible();
  await expect
    .poll(
      async () =>
        (await mockCalls(page, "session_detail")).filter(
          (c) => c.args.sourceId === "mock-a"
        ).length
    )
    .toBe(2);
  await expect(question(page, "Beta")).toBeVisible();
  await expect(page.locator("textarea")).toHaveCount(0);
  await switchTo(page, "mock-a");
  await expect(
    page.getByText("Saved while away", { exact: true })
  ).toBeVisible();
  await expect(page.locator("textarea")).toHaveCount(0);
});

test("returning to the same source ignores its old response and keeps the newer snapshot", async ({
  page,
}) => {
  const key = "codex::codex-0";
  await start(page, { detailDelayMs: { [key]: 1000 } });
  await switchTo(page, "mock-a");
  await row(page).click();
  await expect
    .poll(async () =>
      (await mockCalls(page, "session_detail")).some(
        (c) => c.args.sourceId === "mock-a"
      )
    )
    .toBe(true);
  await switchTo(page, "mock-b");
  await page.evaluate((key) => {
    const mock = (
      window as unknown as {
        __mock: { hosts: Map<string, { store: MockSeed }> };
      }
    ).__mock;
    const store = mock.hosts.get("mock-a")?.store;
    if (!store) {
      throw new Error("Missing mock A");
    }
    store.detailDelayMs[key] = 0;
    store.details[key].blocks[0].content = "Latest revision";
  }, key);
  await switchTo(page, "mock-a");
  await expect(
    page.getByText("Latest revision", { exact: true })
  ).toBeVisible();
  await page.waitForTimeout(1100);
  await expect(
    page.getByText("Latest revision", { exact: true })
  ).toBeVisible();
  await expect(question(page, "Alpha")).toHaveCount(0);
});

async function startDev(page: Page, available: boolean, locale: string) {
  const seed = host("Sample");
  seed.sourceSeeds = { "dev-local": host("Device") };
  Object.assign(seed.snapshot, {
    isolated: true,
    sshLab: true,
    liveSsh: true,
    simulations: true,
    devLocal: {
      configured: available,
      suggested: "X:/device",
      home: available ? "X:/device" : null,
      available,
      writable: available,
    },
    sources: [
      { id: "dev-local", kind: "local", label: "", canBrowse: available, canEdit: available, localTools: false },
      { id: "local", kind: "local", label: "", canEdit: true, localTools: false },
      { id: "mock-a", kind: "mock", label: "A", canEdit: true, localTools: false },
      { id: "mock-b", kind: "mock", label: "B", canEdit: false, localTools: false },
    ],
  });
  Object.assign(seed.snapshot.settings as object, { locale, visiblePlatforms: ["codex"], navigationItems: ["codex"] });
  await installMockBackend(page, seed);
  await page.goto("/");
  await expect(question(page, available ? "Device" : "Sample")).toBeVisible();
}

test("Dev starts on the editable device, with a plain local label and samples last", async ({ page }) => {
  await startDev(page, true, "zh-CN");
  const selector = page.getByRole("combobox", { name: "数据源" });
  await expect(selector).toHaveValue("dev-local");
  await expect(selector.locator("option")).toHaveText([
    "本机", "管理远程服务器…", "本机模拟数据", "模拟服务器 A", "模拟服务器 B · 只读",
  ]);
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await selector.selectOption("local");
  await expect(question(page, "Sample")).toBeVisible();
  await page.reload();
  await expect(selector).toHaveValue("dev-local");
  await expect(question(page, "Device")).toBeVisible();
  expect(await mockCalls(page, "personal_access")).toHaveLength(0);
  expect(await mockCalls(page, "ssh_live_trust")).toHaveLength(0);
});

test("Dev respects manual read-only and disabled settings while keeping samples separate", async ({ page }) => {
  await startDev(page, false, "en");
  const selector = page.getByRole("combobox", { name: "Data source" });
  await expect(selector).toHaveValue("local");
  await expect(selector).toContainText("Local samples");
  await switchTo(page, "dev-local");
  const panel = page.locator("#local-access");
  await expect(panel.getByRole("checkbox")).not.toBeChecked();
  expect((await mockCalls(page, "session_list")).some((c) => c.args.sourceId === "dev-local")).toBe(false);
  await panel.getByRole("checkbox").check();
  await panel.getByRole("button", { name: "Save local settings" }).click();
  await panel.getByRole("button", { name: "Open local chats" }).click();
  await expect(question(page, "Device")).toBeVisible();
  await question(page, "Device").dblclick();
  await expect(page.locator("textarea")).toHaveCount(0);
  const settings = page.getByRole("button", { name: "Settings", exact: true });
  await settings.click();
  await panel.getByRole("checkbox").uncheck();
  await panel.getByRole("button", { name: "Save local settings" }).click();
  await panel.getByRole("button", { name: "Open local chats" }).click();
  await expect(question(page, "Device")).toBeVisible();
  await page.getByRole("button", { name: "Edit", exact: true }).first().click();
  await expect(page.locator("textarea")).toHaveValue("Device question 0");
  await page.locator("textarea").fill("device-only");
  await page.getByRole("button", { name: "Save Changes" }).click();
  await expect(page.getByText("device-only", { exact: true })).toBeVisible();
  await switchTo(page, "local");
  await expect(question(page, "Sample")).toBeVisible();
  await switchTo(page, "dev-local");
  await expect(page.getByText("device-only", { exact: true })).toBeVisible();
  await settings.click();
  await panel.getByRole("button", { name: "Disable local access" }).click();
  await expect(selector).toHaveValue("local");
  await expect(panel.getByRole("button", { name: "Open local chats" })).toHaveCount(0);
  expect((await mockCalls(page, "session_edit_message")).map((call) => call.args.sourceId)).toEqual(["dev-local"]);
  expect((await mockCalls(page, "personal_access")).map((call) => call.args)).toEqual([
    { home: "X:/device", writable: false },
    { home: "X:/device", writable: true },
    { home: null, writable: false },
  ]);
});

function setDeviceProbe(page: Page, probe: MockSeed["localProbe"]) {
  return page.evaluate((value) => {
    const mock = (window as unknown as { __mock: { hosts: Map<string, { store: MockSeed }> } }).__mock;
    const host = mock.hosts.get("dev-local");
    if (!host) {
      throw new Error("Missing Dev fixture");
    }
    host.store.localProbe = value;
  }, probe);
}

test("Dev whole turns and range clear bind separate explicit release checks", async ({ page }) => {
  await startDev(page, true, "en");
  await setDeviceProbe(page, { state: "busy", reason: "Task active" });
  await page.getByRole("button", { name: "Manage turns" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByText("Empty prompt").click();
  await expect(dialog.getByText("Task active")).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Back up and delete turns" })).toBeDisabled();
  await setDeviceProbe(page, { state: "release", token: "only-turns" });
  await dialog.getByRole("button", { name: "Check again" }).click();
  expect(await mockCalls(page, "session_delete_turns")).toHaveLength(0);
  await dialog.getByRole("button", { name: "Temporarily archive, back up and delete turns" }).click();
  await expect(dialog).toHaveCount(0);
  expect((await mockCalls(page, "session_delete_turns"))[0].args).toMatchObject({
    localRelease: "only-turns", turns: [2], digest: "c".repeat(64),
  });
  await setDeviceProbe(page, { state: "release", token: "only-range" });
  await dragSpectrum(page, 0, 1);
  await page.getByRole("button", { name: "Erase Selected" }).click();
  expect(await mockCalls(page, "session_erase_messages")).toHaveLength(0);
  await page.getByRole("button", { name: "Temporarily archive and clear" }).click();
  await expect.poll(async () => (await mockCalls(page, "session_erase_messages")).map(c => c.args.localRelease)).toEqual(["only-range"]);
});

test("Dev blocks active tasks, keeps the draft and requires explicit local release", async ({ page }) => {
  await startDev(page, true, "en");
  expect(await mockCalls(page, "personal_access")).toHaveLength(0);

  await setDeviceProbe(page, { state: "busy", reason: "Task active" });
  await question(page, "Device").dblclick();
  const editor = page.locator("textarea");
  await editor.fill("edited after idle");
  await expect(page.getByText("Task active")).toBeVisible();
  await expect(page.getByRole("button", { name: "Save Changes" })).toBeDisabled();
  await editor.press("Control+s");
  await setDeviceProbe(page, { state: "blocked", reason: "Foreign holder" });
  await page.getByRole("button", { name: "Check again" }).click();
  await expect(page.getByText("Foreign holder")).toBeVisible();
  await setDeviceProbe(page, { state: "release", token: "fixture-1" });
  await page.getByRole("button", { name: "Check again" }).click();
  const save = page.getByRole("button", { name: "Temporarily archive and save" });
  await expect(save).toBeEnabled();
  await expect(editor).toHaveValue("edited after idle");
  await editor.press("Control+s");
  expect(await mockCalls(page, "session_edit_message")).toHaveLength(0);
  await save.click();
  await expect(page.getByText("edited after idle", { exact: true })).toBeVisible();
  await setDeviceProbe(page, { state: "release", token: "fixture-2" });
  await page.getByRole("button", { name: "Erase", exact: true }).first().click();
  await page.getByRole("button", { name: "Temporarily archive and clear" }).click();
  await expect.poll(async () => (await mockCalls(page, "session_edit_message")).map(({ args }) =>
    [args.sourceId, args.localRelease, args.content]
  )).toEqual([["dev-local", "fixture-1", "edited after idle"], ["dev-local", "fixture-2", ""]]);
});

test("Personal local writes bind the verified release to this conversation", async ({ page }) => {
  const seed = host("Personal", { localProbe: { state: "release", token: "only-personal" } });
  Object.assign(seed.snapshot, {
    isolated: true, liveSsh: true, simulations: false,
    personal: { configured: true, home: "X:/fixture", available: true, writable: true },
    sources: [{ id: "local", kind: "local", label: "", canBrowse: true, canEdit: true, localTools: false }],
  });
  Object.assign(seed.snapshot.settings as object, { locale: "en", visiblePlatforms: ["codex"], navigationItems: ["codex"] });
  await installMockBackend(page, seed);
  await page.goto("/");
  await question(page, "Personal").dblclick();
  await page.locator("textarea").fill("edited with personal settings");
  await page.getByRole("button", { name: "Temporarily archive and save" }).click();
  await expect.poll(async () => (await mockCalls(page, "session_edit_message")).map(c => c.args.localRelease)).toEqual(["only-personal"]);
  expect(await mockCalls(page, "session_local_probe")).not.toHaveLength(0);
});
