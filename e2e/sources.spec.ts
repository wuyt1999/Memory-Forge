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
