import { dragSpectrum } from "./spectrum";
import { expect, type Page, test } from "@playwright/test";
import {
  buildSeed,
  installMockBackend,
  type MockSeed,
  mockCalls,
  setMockFlag,
} from "./mock-backend";

const rowOf = (page: Page, key: string) =>
  page.locator(`[data-session-row-key="${key}"] > div`).first();
const titleBar = (page: Page) => page.locator("header[data-tauri-drag-region]");
const tabOf = (page: Page, title: string) =>
  titleBar(page).getByRole("button", { name: title, exact: true });

async function openApp(page: Page, seed: MockSeed = buildSeed()) {
  await installMockBackend(page, seed);
  await page.goto("/");
  await expect(rowOf(page, "claude::claude-0")).toBeVisible();
}

async function openSession(page: Page, key: string, marker: string) {
  await rowOf(page, key).click();
  await expect(page.getByText(marker, { exact: true })).toBeVisible();
}

function messageScroller(page: Page) {
  return page.evaluateHandle(
    () => document.querySelector('[data-index="0"]')?.closest(".overflow-y-auto") ?? null
  );
}

test("isolated profile marks the workspace and skips automatic updates", async ({ page }) => {
  const seed = buildSeed();
  seed.snapshot.isolated = true;
  await openApp(page, seed);
  await expect(titleBar(page).getByText("DEV · Test data")).toBeVisible();
  expect(await mockCalls(page, "check_update")).toHaveLength(0);
  await page.goto("/settings");
  await expect(page.getByText(/Only synthetic Codex sessions/)).toBeVisible();
  await expect(page.getByText("~/.codex", { exact: false })).not.toBeVisible();
  expect(await mockCalls(page, "check_update")).toHaveLength(0);
});

test("saved edit survives switching tabs", async ({ page }) => {
  await openApp(page);
  await openSession(page, "claude::claude-1", "Question for Claude task 1");

  await page.getByText("Question for Claude task 1", { exact: true }).dblclick();
  await page.locator("textarea").fill("Edited question");
  await page.getByRole("button", { name: "Save Changes" }).click();
  await expect(page.getByText("Edited question", { exact: true })).toBeVisible();

  const edits = await mockCalls(page, "session_edit_message");
  expect(edits).toHaveLength(1);
  expect(edits[0].args).toMatchObject({
    platform: "claude",
    sessionKey: "claude-1",
    content: "Edited question",
    expectedContent: "Question for Claude task 1",
  });

  await openSession(page, "claude::claude-2", "Question for Claude task 2");
  await tabOf(page, "Claude task 1").click();
  await expect(page.getByText("Edited question", { exact: true })).toBeVisible();
  await expect(page.getByText("Question for Claude task 1", { exact: true })).toHaveCount(0);
});

test("unsaved draft is kept when switching tabs", async ({ page }) => {
  await openApp(page);
  await openSession(page, "claude::claude-1", "Question for Claude task 1");

  await page.getByText("Question for Claude task 1", { exact: true }).dblclick();
  await page.locator("textarea").fill("Draft text not saved");
  await openSession(page, "claude::claude-2", "Question for Claude task 2");

  await expect(titleBar(page).locator('[title^="Unsaved edit draft"]')).toHaveCount(1);
  await tabOf(page, "Claude task 1").click();
  await expect(page.locator("textarea")).toHaveValue("Draft text not saved");
  expect(await mockCalls(page, "session_edit_message")).toHaveLength(0);
});

test("save failure stays visible inside the editor", async ({ page }) => {
  await openApp(page);
  await openSession(page, "claude::claude-1", "Question for Claude task 1");
  await setMockFlag(page, "failNextEdit", true);

  await page.getByText("Question for Claude task 1", { exact: true }).dblclick();
  await page.locator("textarea").fill("Will fail");
  await page.getByRole("button", { name: "Save Changes" }).click();

  await expect(page.getByRole("alert")).toContainText("changed on disk");
  await expect(page.locator("textarea")).toHaveValue("Will fail");
});

test("Ctrl+W and Ctrl+B are ignored while typing", async ({ page }) => {
  await openApp(page);
  await openSession(page, "claude::claude-1", "Question for Claude task 1");
  await page.getByText("Question for Claude task 1", { exact: true }).dblclick();
  await page.locator("textarea").fill("typing");

  await page.locator("textarea").press("Control+w");
  await page.locator("textarea").press("Control+b");

  await expect(tabOf(page, "Claude task 1")).toBeVisible();
  await expect(rowOf(page, "claude::claude-1")).toBeVisible();
  await expect(page.locator("textarea")).toHaveValue("typing");
});

test("expanded thinking and tool call survive virtual scrolling", async ({ page }) => {
  await openApp(page);
  const first = page.locator('[data-index="0"]');
  await expect(first).toContainText("Thinking");

  await first.getByRole("button", { name: "Thinking" }).click();
  await expect(page.getByText("Deep thinking text about the plan")).toBeVisible();
  await page.locator('[data-index="1"]').getByText("app.ts").click();
  await expect(page.getByText("+ const newValue = 2;")).toBeVisible();

  const scroller = await messageScroller(page);
  await scroller.evaluate((el) => {
    if (el) (el as HTMLElement).scrollTop = (el as HTMLElement).scrollHeight;
  });
  await expect(first).toHaveCount(0);
  await scroller.evaluate((el) => {
    if (el) (el as HTMLElement).scrollTop = 0;
  });

  await expect(page.getByText("Deep thinking text about the plan")).toBeVisible();
  await expect(page.getByText("+ const newValue = 2;")).toBeVisible();
});

test("spectrum follows one reading row and locates grouped cells after virtual scrolling", async ({ page }) => {
  await openApp(page);
  const track = page.getByTestId("dna-track");
  const cells = track.getByRole("button");
  const current = track.locator('[aria-current="location"]');
  const row = page.locator("[data-index][data-spectrum-current]");
  await expect(cells).toHaveCount(60);
  await expect(current).toHaveCount(1);
  await expect(row).toHaveAttribute("data-index", "0");
  await cells.nth(45).click();
  await expect(row).toHaveAttribute("data-index", "180");
  await expect(row).toBeInViewport();
  await expect(cells.nth(45)).toHaveAttribute("data-spectrum-current", "180");
  await page.locator('[data-index="181"]').hover();
  await expect(current).toHaveAttribute("data-spectrum-current", "181");
  await expect(row).toHaveAttribute("data-index", "181");
  await expect(page.getByTestId("spectrum-position")).toHaveText("#182");
  await page.mouse.wheel(0, 350);
  await expect(row).not.toHaveAttribute("data-index", "181");
  await expect(current).toHaveCount(1);
  await track.hover();
  const viewport = page.locator(".overflow-y-auto").filter({ has: row }).last();
  await viewport.evaluate(el => { el.scrollTop = el.scrollHeight; });
  await expect(row).toHaveAttribute("data-index", "239");
  await expect(cells.last()).toHaveAttribute("data-spectrum-current", "239");
  await viewport.evaluate(el => { el.scrollTop = 0; });
  await expect(row).toHaveAttribute("data-index", "0");
  await expect(cells.first()).toHaveAttribute("data-spectrum-current", "0");
  await expect(page.locator("[data-range-action]")).toHaveCount(0);
});

test("spectrum opens the exact folded reply through role filters and preserves range marks", async ({ page }) => {
  const seed = buildSeed();
  const blocks = seed.details["codex::codex-0"].blocks;
  blocks.splice(2, 0, { ...blocks[1], id: "reply-part-2", editTarget: "codex-0::3", content: "Second reply part" });
  await openApp(page, seed);
  await openSession(page, "codex::codex-0", "Question for Codex job 0");
  const cells = page.getByTestId("dna-track").getByRole("button");
  const current = page.locator("[data-index][data-spectrum-current]");
  const followUp = page.getByText("Follow-up for Codex job 0", { exact: true });
  await followUp.hover();
  await expect(cells.nth(3)).toHaveAttribute("aria-current", "location");
  await page.getByRole("button", { name: "User", exact: true }).click();
  await cells.nth(2).click();
  await expect(current).toContainText("Second reply part");
  await expect(cells.nth(2)).toHaveAttribute("aria-current", "location");
  await expect(page.locator("[data-range-action]")).toHaveCount(0);
  await dragSpectrum(page, 1, 3);
  await followUp.hover();
  await expect(current).toContainText("Follow-up");
  await expect(page.locator("[data-range-action]")).toHaveCount(3);
  await expect(cells.nth(3)).toHaveAttribute("aria-current", "location");
  expect(await mockCalls(page, "session_erase_messages")).toHaveLength(0);
});

test("spectrum reveals folded replies and cancel restores filters without writing", async ({ page }) => {
  await openApp(page);
  await openSession(page, "codex::codex-0", "Question for Codex job 0");
  const reply = page.getByText("Answer for Codex job 0", { exact: true });
  await expect(reply).toHaveCount(0);
  await dragSpectrum(page, 1, 0);
  const marked = page.locator('[data-range-action="erase"]');
  await expect(marked).toHaveCount(2);
  await expect(marked.first()).toContainText("#1 · User");
  await expect(marked.last()).toContainText("#2 · Assistant");
  await expect(reply).toBeVisible();
  await expect(page.getByText("Will erase 2 of 2")).toBeVisible();
  await page.getByRole("button", { name: "Selected only" }).click();
  await expect(page.getByText("Follow-up for Codex job 0")).toHaveCount(0);
  await page.getByRole("button", { name: "Show context" }).click();
  await expect(page.getByText("Follow-up for Codex job 0")).toBeVisible();
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(reply).toHaveCount(0);
  await expect(marked).toHaveCount(0);
  await page.getByRole("button", { name: "User", exact: true }).click();
  await dragSpectrum(page, 0, 1);
  await expect(reply).toBeVisible();
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(page.getByRole("button", { name: "Show GPT reply" })).toHaveCount(0);
  expect(await mockCalls(page, "session_erase_messages")).toHaveLength(0);
});

test("spectrum excludes non-editable and empty messages from the submitted list", async ({ page }) => {
  const seed = buildSeed();
  const blocks = seed.details["claude::claude-1"].blocks;
  blocks[1].editable = false;
  blocks[2].content = " ";
  await openApp(page, seed);
  await openSession(page, "claude::claude-1", "Question for Claude task 1");
  await dragSpectrum(page, 1, 2);
  const erase = page.getByRole("button", { name: "Erase Selected" });
  await expect(erase).toBeDisabled();
  await dragSpectrum(page, 0, 2);
  await expect(page.getByText("Will erase 1 of 3")).toBeVisible();
  await expect(page.locator('[data-range-action="skip"]')).toHaveCount(2);
  await erase.click();
  await page.getByRole("button", { name: "Confirm" }).click();
  await expect(page.locator("[data-range-action]")).toHaveCount(0);
  const erases = await mockCalls(page, "session_erase_messages");
  expect(erases[0].args.targets).toEqual([
    { editTarget: "claude-1::0", expectedContent: "Question for Claude task 1" },
  ]);
});

test("spectrum reveals all rows of grouped cells in a long virtual list", async ({ page }) => {
  await openApp(page);
  await rowOf(page, "claude::claude-0").click();
  const cells = page.locator('[data-testid="dna-track"] > button');
  await expect(cells).toHaveCount(60);
  await dragSpectrum(page, 46, 45);
  await expect(page.getByText("Selected #181 ~ #188")).toBeVisible();
  const marked = page.locator("[data-range-action]");
  await expect(marked.first()).toContainText("#181 ·");
  await expect(marked.first()).toBeInViewport();
  await page.getByRole("button", { name: "Selected only" }).click();
  await expect(marked).toHaveCount(8);
  await expect(marked.last()).toContainText("#188 ·");
  await openSession(page, "claude::claude-1", "Question for Claude task 1");
  await expect(marked).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Show context" })).toHaveCount(0);
});

test("batch erase sends one backend command and reports the count", async ({ page }) => {
  await openApp(page);
  await openSession(page, "claude::claude-1", "Question for Claude task 1");

  await expect(page.locator('[data-testid="dna-track"] > button')).toHaveCount(3);
  await dragSpectrum(page, 0, 2);
  await page.getByRole("button", { name: "Erase Selected" }).click();
  await page.getByRole("button", { name: "Confirm" }).click();
  await expect(page.getByText("Cleared noise from 3 messages")).toBeVisible();

  const erases = await mockCalls(page, "session_erase_messages");
  expect(erases).toHaveLength(1);
  expect(erases[0].args.targets).toEqual([
    { editTarget: "claude-1::0", expectedContent: "Question for Claude task 1" },
    { editTarget: "claude-1::1", expectedContent: "Answer for Claude task 1" },
    { editTarget: "claude-1::2", expectedContent: "Follow-up for Claude task 1" },
  ]);
  expect(await mockCalls(page, "session_edit_message")).toHaveLength(0);
});

test("rapid session switching settles on the last click", async ({ page }) => {
  const seed = buildSeed({
    detailDelayMs: { "claude::claude-1": 700, "claude::claude-2": 350 },
  });
  await openApp(page, seed);

  await rowOf(page, "claude::claude-1").click();
  await rowOf(page, "claude::claude-2").click();
  await rowOf(page, "claude::claude-3").click();

  await expect(page.getByText("Question for Claude task 3", { exact: true })).toBeVisible();
  await page.waitForTimeout(1000);
  await expect(page.getByText("Question for Claude task 3", { exact: true })).toBeVisible();
  await expect(page.getByText("Question for Claude task 1", { exact: true })).toHaveCount(0);
  await expect(page.getByText("Question for Claude task 2", { exact: true })).toHaveCount(0);
});

test("tabs still load details after collapsing the sidebar", async ({ page }) => {
  await openApp(page);
  await openSession(page, "claude::claude-1", "Question for Claude task 1");
  await openSession(page, "claude::claude-2", "Question for Claude task 2");

  await page.keyboard.press("Control+b");
  await expect(rowOf(page, "claude::claude-1")).toBeHidden();
  await tabOf(page, "Claude task 1").click();
  await expect(page.getByText("Question for Claude task 1", { exact: true })).toBeVisible();
});

test("overview project filter is visible and clearable", async ({ page }) => {
  await openApp(page);
  await titleBar(page).getByRole("button", { name: "Overview" }).click();
  await page.getByRole("button", { name: "work/beta (20)", exact: true }).click();

  const clear = page.getByRole("button", { name: "Clear project filter" }).first();
  await expect(clear).toBeVisible();
  await expect(page.locator('[data-session-row-key^="claude::"]')).toHaveCount(0);
  await expect(page.locator('[data-session-row-key^="codex::"]').first()).toBeVisible();

  await clear.click();
  await expect(rowOf(page, "claude::claude-0")).toBeVisible();
});

test("ALL mode loads the remaining sessions of each platform", async ({ page }) => {
  await openApp(page);
  const codexRows = page.locator('[data-session-row-key^="codex::"]');
  await expect(codexRows).toHaveCount(40);

  await page.getByRole("button", { name: "Load more (30 remaining)" }).click();
  await expect(codexRows).toHaveCount(70);
  await expect(page.getByRole("button", { name: /Load more/ })).toHaveCount(0);
});

test("reopening the app restores the last active tab", async ({ page }) => {
  await openApp(page);
  await openSession(page, "claude::claude-3", "Question for Claude task 3");

  await page.reload();
  await expect(page.getByText("Question for Claude task 3", { exact: true })).toBeVisible();
  await expect(tabOf(page, "Claude task 3")).toBeVisible();
});

test("Codex saves refresh the text without a reload report", async ({ page }) => {
  await openApp(page);
  await openSession(page, "codex::codex-0", "Question for Codex job 0");
  await page.getByText("Question for Codex job 0", { exact: true }).dblclick();
  await page.locator("textarea").fill("Edited Codex question");
  await page.getByRole("button", { name: "Save Changes" }).click();
  await expect(page.getByText("Edited Codex question", { exact: true })).toBeVisible();
  const report = page.getByText("Read back and matched", { exact: true });
  await expect(page.getByText("Codex reload unconfirmed")).toHaveCount(0);
  await expect(report).toHaveCount(0);
});

test("Codex hides reload details even for a compacted message", async ({ page }) => {
  const seed = buildSeed();
  seed.details["codex::codex-0"].blocks[0].sourceMeta = { beforeCompaction: true };
  await openApp(page, seed);
  await openSession(page, "codex::codex-0", "Question for Codex job 0");
  await page.getByText("Question for Codex job 0", { exact: true }).dblclick();
  await page.locator("textarea").fill("Corrected");
  await page.getByRole("button", { name: "Save Changes" }).click();
  await expect(page.getByText("Corrected", {exact:true})).toBeVisible();
  await expect(page.getByText("Context was compacted after this message.")).toHaveCount(0);
});

test("Codex readback failure preserves the successful save and clears on selection", async ({ page }) => {
  await openApp(page);
  await openSession(page, "codex::codex-0", "Question for Codex job 0");
  await page.getByText("Question for Codex job 0", { exact: true }).dblclick();
  await page.locator("textarea").fill("Saved once");
  await setMockFlag(page, "failNextRead", true);
  await page.getByRole("button", { name: "Save Changes" }).click();
  const report = page.getByText("Saved. Readback failed. Refresh to verify.");
  await expect(report).toBeVisible();
  await openSession(page, "claude::claude-1", "Question for Claude task 1");
  await expect(report).toHaveCount(0);
  expect(await mockCalls(page, "session_edit_message")).toHaveLength(1);
});

test("Codex execution details preserve final parts and independent editing", async ({
  page,
}) => {
  const seed = buildSeed();
  Object.assign(seed.snapshot.settings as object, { foldCodexReplies: false });
  const blocks = seed.details["codex::codex-0"].blocks;
  const progress = {
    ...blocks[1],
    id: "p",
    editTarget: "progress",
    content: "Inspecting build output",
    sourceMeta: { phase: "commentary" },
  };
  const thinking = {
    ...progress,
    id: "thought",
    role: "thinking" as const,
    editable: false,
    editTarget: "",
    content: "Synthetic reasoning",
    sourceMeta: {},
  };
  const final = {
    ...blocks[1],
    sourceMeta: { phase: "final_answer" },
    toolCalls: [
      {
        id: "tc-1",
        name: "Edit",
        kind: "edit",
        status: "completed",
        input: JSON.stringify({
          file_path: "src/fixture.ts",
          old_string: "before",
          new_string: "after",
        }),
        output: "ok",
        sourceMeta: {},
      },
    ],
  };
  const continuation = {
    ...final,
    id: "end",
    editTarget: "second-part",
    content: "Last paragraph",
    toolCalls: [],
    sourceMeta: { phase: "final_answer", continuesMessage: true },
  };
  blocks.splice(1, 1, progress, thinking, final, continuation);
  await openApp(page, seed);
  await openSession(page, "codex::codex-0", blocks[0].content);
  const details = page.getByRole("button", { name: /Execution details/ });
  await expect(details).toHaveAttribute("aria-expanded", "false");
  await expect(details).toContainText("Progress: 1 · Reasoning: 1 · Tools: 1");
  const step = page.getByText(progress.content, { exact: true });
  const tool = page.getByText("fixture.ts", { exact: true });
  await expect(step).toHaveCount(0);
  await expect(tool).toHaveCount(0);
  await expect(page.getByText(final.content, { exact: true })).toBeVisible();
  await expect(
    page.getByText(continuation.content, { exact: true })
  ).toBeVisible();
  await details.click();
  await expect(step).toBeVisible();
  await page
    .locator("[data-index]")
    .getByRole("button", { name: "Thinking", exact: true })
    .click();
  await expect(page.getByText(thinking.content, { exact: true })).toBeVisible();
  await tool.click();
  await expect(page.getByText("+ after", { exact: true })).toBeVisible();
  await details.click();
  await expect(tool).toHaveCount(0);
  const search = page
    .getByPlaceholder("Search sessions...", { exact: true })
    .last();
  await search.fill("Inspecting build");
  await expect(page.locator("[data-index] mark")).toBeVisible();
  await search.fill("");
  await expect(step).toHaveCount(0);
  await details.click();
  await step.dblclick();
  await expect(page.locator("textarea")).toHaveValue(progress.content);
  await page.locator("textarea").fill("Updated progress");
  await page.getByRole("button", { name: "Save Changes" }).click();
  await expect(
    page.getByText("Updated progress", { exact: true })
  ).toBeVisible();
  await expect(
    page.getByText(continuation.content, { exact: true })
  ).toBeVisible();
  expect(await mockCalls(page, "session_edit_message")).toMatchObject([
    {
      args: {
        messageId: "progress",
        expectedContent: progress.content,
        content: "Updated progress",
      },
    },
  ]);
});

test("Codex execution details handle legacy parts and interrupted turns", async ({
  page,
}) => {
  const seed = buildSeed();
  Object.assign(seed.snapshot.settings as object, { foldCodexReplies: false });
  const blocks = seed.details["codex::codex-0"].blocks;
  const template = blocks[1];
  blocks.splice(
    1,
    1,
    {
      ...template,
      id: "interrupted",
      content: "Work in progress",
      sourceMeta: { phase: "commentary", endsTurn: true },
    },
    {
      ...template,
      id: "mid",
      content: "Checking output",
      sourceMeta: { startsTurn: true },
    },
    template,
    {
      ...template,
      id: "more",
      content: "More results",
      sourceMeta: { continuesMessage: true },
    }
  );
  await openApp(page, seed);
  await openSession(page, "codex::codex-0", blocks[0].content);
  const details = page.getByRole("button", { name: /Execution details/ });
  await expect(details).toHaveCount(2);
  await expect(page.getByText("Work in progress", { exact: true })).toHaveCount(
    0
  );
  await expect(page.getByText("Checking output", { exact: true })).toHaveCount(
    0
  );
  await expect(page.getByText(template.content, { exact: true })).toBeVisible();
  await expect(page.getByText("More results", { exact: true })).toBeVisible();
  await details.first().click();
  await expect(
    page.getByText("Work in progress", { exact: true })
  ).toBeVisible();
  await expect(page.getByText("Checking output", { exact: true })).toHaveCount(
    0
  );
});

test("Codex replies start expanded when requested and can still fold individually", async ({page}) => {
  const seed = buildSeed();
  Object.assign(seed.snapshot.settings as object, {foldCodexReplies:false});
  await openApp(page, seed);
  await openSession(page, "codex::codex-0", "Question for Codex job 0");
  const reply = page.getByText("Answer for Codex job 0", {exact:true});
  await expect(reply).toBeVisible();
  await page.getByRole("button", {name:"Hide GPT reply"}).first().click();
  await expect(reply).toHaveCount(0);
  await page.getByRole("button", {name:"Show GPT reply"}).first().click();
  await expect(reply).toBeVisible();
});

test("Codex timestamps only user messages, folds replies and reveals search and edit targets", async ({ page }) => {
  const seed = buildSeed();
  const blocks = seed.details["codex::codex-0"].blocks;
  const stamp = "2026-01-01T00:00:00.000Z";
  blocks[0].createdAt = stamp;
  blocks[1].createdAt = "";
  blocks[1].sourceMeta = { createdAt: "2026-01-01T00:00:10Z" };
  blocks[2].createdAt = "invalid";
  await openApp(page, seed);
  await openSession(page, "codex::codex-0", "Question for Codex job 0");
  const reply = page.getByText("Answer for Codex job 0", { exact: true });
  const toggle = page.getByRole("button", { name: /Show GPT reply/ });
  await expect(reply).toHaveCount(0);
  await expect(toggle.locator("time")).toHaveCount(0);
  const local = await page.evaluate((iso) => new Date(iso).toTimeString().slice(0, 8), stamp);
  await expect(page.locator('time[datetime="' + stamp + '"]')).toContainText(local);
  await expect(page.locator("[data-index] time")).toHaveCount(1);
  await toggle.click();
  await expect(reply).toBeVisible();
  await expect(page.locator("[data-index] time")).toHaveCount(1);
  await page.getByRole("button", { name: "Hide GPT reply" }).click();
  await expect(reply).toHaveCount(0);
  const search = page.getByPlaceholder("Search sessions...", { exact: true }).last();
  await search.fill("Answer for");
  await expect(page.locator("[data-index] mark")).toBeVisible();
  await search.fill("");
  await toggle.click();
  await reply.dblclick();
  await expect(page.locator("textarea")).toHaveValue("Answer for Codex job 0");
});

test("Codex groups multiple roots by ID and clearing a personal alias restores the native title", async ({page}) => {
  const seed = buildSeed();
  const [first, second, third] = seed.sessions.codex;
  first.cwd = "C:/demo/root";
  second.cwd = "D:/work/tree";
  third.cwd = "C:/other";
  first.aliasTitle = "Personal title";
  seed.details["codex::codex-0"].aliasTitle = first.aliasTitle;
  const project = {projectId:"one",projectName:"Sky lab",projectSource:"explicit"};
  seed.codexMetadata = {
    "codex-0": {...project, title:"Native title", titleSource:"index"},
    "codex-1": project,
    "codex-2": {...project, projectId:"two"},
  };
  await openApp(page,seed);
  const folder = page.getByRole("button", {name:"Sky lab · C:/demo/root"});
  await expect(folder).toHaveAttribute("title", "C:/demo/root\nD:/work/tree");
  await expect(page.getByRole("button", {name:"Sky lab · C:/other"})).toBeVisible();
  await folder.click();
  await expect(rowOf(page,"codex::codex-1")).toHaveCount(0);
  await folder.click();
  await openSession(page,"codex::codex-0","Question for Codex job 0");
  await page.locator('button[title*="ID: codex-0"]').first().click();
  const alias = page.locator('input[value="Personal title"]');
  await alias.fill("");
  await page.keyboard.press("Enter");
  await expect(rowOf(page,"codex::codex-0")).toContainText("Native title");
});

test("local Codex Zstd stays read-only across selection and reply expansion", async ({page}) => {
  const seed = buildSeed();
  const key = "sessions/demo.jsonl.zst";
  const item = seed.sessions.codex[0];
  Object.assign(item, {sessionKey:key, sourceLabel:"Zstd", editable:false});
  const detail = seed.details["codex::codex-0"];
  detail.sessionKey = key;
  detail.commands = {};
  for (const block of detail.blocks) {
    block.editable = false;
    block.editTarget = "";
  }
  seed.details[`codex::${key}`] = detail;
  await openApp(page, seed);
  const row = rowOf(page, `codex::${key}`);
  await expect(row).toContainText("Zstd");
  await row.click();
  await expect(page.getByText("Zstd · Read-only", {exact:true})).toBeVisible();
  await expect(page.locator("footer")).toContainText("Read-only");
  await page.getByText("Question for Codex job 0", {exact:true}).dblclick();
  await page.getByRole("button", {name:"Show GPT reply"}).click();
  await page.getByText("Answer for Codex job 0", {exact:true}).dblclick();
  await expect(page.locator("textarea")).toHaveCount(0);
  await openSession(page, "codex::codex-1", "Question for Codex job 1");
  await page.getByText("Question for Codex job 1", {exact:true}).dblclick();
  await expect(page.locator("textarea")).toBeVisible();
  expect(await mockCalls(page, "session_edit_message")).toHaveLength(0);
});

test("covered turns bind token approval to one selection and never submit on cancellation", async ({ page }) => {
  const seed = buildSeed();
  seed.replayBytes = 9000;
  await openApp(page, seed);
  await openSession(page, "codex::codex-0", "Question for Codex job 0");
  const dialog = page.getByRole("dialog");
  const open = async () => {
    await dragSpectrum(page, 0, 1);
    await page.getByRole("button", { name: "Delete selected turns" }).click();
    await dialog.getByRole("checkbox").first().check();
  };
  const submit = dialog.getByRole("button", {name: "Confirm compaction, backup and deletion"});
  const allow = dialog.getByRole("checkbox", {name: /Allow token use/});
  await open();
  await expect(dialog).toContainText("Remove 2 affected summaries");
  await expect(submit).toBeDisabled();
  await allow.check();
  await expect(submit).toBeEnabled();
  await dialog.getByRole("checkbox").nth(1).uncheck();
  await expect(allow).not.toBeChecked();
  await expect(submit).toBeDisabled();
  await allow.check();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  expect(await mockCalls(page, "session_delete_turns")).toHaveLength(0);
  await open();
  await expect(allow).not.toBeChecked();
  await allow.check();
  await submit.click();
  await expect(dialog).toHaveCount(0);
  expect(await mockCalls(page, "session_delete_turns")).toMatchObject([
    {args: {recompact: true, turns:[0,1], digest: "c".repeat(64)}}
  ]);
});

for (const size of [4000, 50000, 500000]) {
  test("covered turn replay budget " + size, async ({page}) => {
    const seed = buildSeed();
    seed.replayBytes = size;
    await openApp(page, seed);
    await openSession(page, "codex::codex-0", "Question for Codex job 0");
    await dragSpectrum(page, 0, 1);
    await page.getByRole("button", { name: "Delete selected turns" }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByRole("checkbox").first().check();
    const save = dialog.getByRole("button", {name:"Back up and delete turns"});
    if (size > 480000) {
      await expect(dialog).toContainText("Beyond the segmented");
      await expect(save).toBeDisabled();
      return;
    }
    if (size > 30000) {
      await expect(dialog).toContainText("up to 24 compaction passes");
      const submit = dialog.getByRole("button", {name: "Confirm compaction, backup and deletion"});
      await expect(submit).toBeDisabled();
      await dialog.getByRole("checkbox", {name: "Allow token use"}).check();
      await submit.click();
      await expect(dialog).toHaveCount(0);
      expect((await mockCalls(page,"session_delete_turns"))[0].args.recompact).toBe(true);
      return;
    }
    await expect(dialog).toContainText("No model call");
    await save.click();
    await expect(dialog).toHaveCount(0);
    expect((await mockCalls(page,"session_delete_turns"))[0].args.recompact).toBeUndefined();
  });
}

test("whole turns expand spectrum selection, allow empty turns and expose undo", async ({ page }) => {
  await openApp(page, buildSeed());
  await openSession(page, "codex::codex-0", "Question for Codex job 0");
  await dragSpectrum(page, 0, 1);
  await page.getByRole("button", { name: "Delete selected turns" }).click();
  const dialog = page.getByRole("dialog");
  const choices = dialog.getByRole("checkbox");
  await expect(choices.first()).toBeDisabled();
  await expect(choices.nth(1)).toBeChecked();
  await dialog.getByText("Empty prompt").click();
  await dialog.getByRole("button", { name: "Back up and delete turns" }).click();
  await expect(dialog).toHaveCount(0);
  const writes = await mockCalls(page, "session_delete_turns");
  expect(writes).toHaveLength(1);
  expect(writes[0].args).toMatchObject({ digest: "c".repeat(64), turns: [1, 2] });
  await page.getByTitle("Edit Log (1)").click();
  await expect(page.getByRole("button", { name: "Restore", exact: true })).toBeEnabled();
});

test("large Zstd keeps whole turns available without exposing inline edits", async ({ page }) => {
  const seed = buildSeed();
  const key = "C:/demo/sessions/large.jsonl";
  Object.assign(seed.sessions.codex[0], { sessionKey: key, sourceLabel: "Zstd", editable: true });
  const detail = seed.details["codex::codex-0"];
  detail.sessionKey = key;
  for (const block of detail.blocks) {
    block.editable = false;
    block.editTarget = "";
    block.sourceMeta = { compressed: true, displayLimited: true };
  }
  seed.details[`codex::${key}`] = detail;
  await openApp(page, seed);
  await openSession(page, "codex::C:/demo/sessions/large.jsonl", "Question for Codex job 0");
  await expect(page.getByText("Zstd · Turn management available")).toBeVisible();
  await expect(page.getByText("Only some messages are shown", { exact: false })).toBeVisible();
  await page.getByRole("button", { name: "Manage turns" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("checkbox")).toHaveCount(3);
  await dialog.getByText("Empty prompt").click();
  await dialog.getByRole("button", { name: "Back up and delete turns" }).click();
  await expect(dialog).toHaveCount(0);
  expect((await mockCalls(page, "session_delete_turns"))[0].args).toMatchObject({ turns: [2] });
});

for (const packed of [false, true]) test((packed ? "Zstd" : "Plain") + " selection has one batch command and a grouped undo", async ({ page }) => {
  const seed = buildSeed();
  const key = packed ? "mf-lab:observatory.jsonl.zst" : "example.jsonl";
  Object.assign(seed.sessions.codex[0], { sessionKey: key, sourceLabel: packed ? "Zstd" : "", editable: true });
  const detail = seed.details["codex::codex-0"];
  detail.sessionKey = key;
  for (const [index, block] of detail.blocks.entries()) {
    block.editTarget = packed ? `${key}::zst:${"a".repeat(64)}::${index}` : `${key}::${index}::0::text`;
    block.sourceMeta = { compressed: packed };
  }
  seed.details[`codex::${key}`] = detail;
  await openApp(page, seed);
  const question = "Question for Codex job 0";
  await openSession(page, `codex::${key}`, question);
  await expect(page.getByText("Zstd · Read-only", { exact: true })).toHaveCount(0);
  await dragSpectrum(page, 0, 1);
  await page.getByRole("button", { name: "Erase Selected" }).click();
  await page.getByRole("button", { name: "Confirm" }).click();
  await page.getByTitle("Edit Log (1)").click();
  await expect(page.getByText("Batch erase · 2 messages")).toBeVisible();
  expect(await mockCalls(page, "session_erase_messages")).toHaveLength(1);
  await page.getByRole("button", { name: "Restore", exact: true }).click();
  await expect(page.getByText("Restore the entire batch", { exact: false })).toBeVisible();
  await page.getByRole("button", { name: "Confirm" }).click();
  await expect(page.getByText(question, { exact: true })).toBeVisible();
  expect(await mockCalls(page, "session_restore_message")).toHaveLength(1);
});

test("editable local Zstd saves, refreshes its version and restores and enables range erasure", async ({ page }) => {
  const seed = buildSeed();
  const key = "mf-lab:observatory.jsonl.zst";
  Object.assign(seed.sessions.codex[0], { sessionKey: key, sourceLabel: "Zstd", editable: true });
  const detail = seed.details["codex::codex-0"];
  detail.sessionKey = key;
  for (const [index, block] of detail.blocks.entries()) {
    block.editTarget = `${key}::zst:${"a".repeat(64)}::${index}`;
    block.sourceMeta = { compressed: true };
  }
  seed.details[`codex::${key}`] = detail;
  await openApp(page, seed);
  const question = "Question for Codex job 0";
  await openSession(page, `codex::${key}`, question);
  await expect(page.getByText("Zstd · Read-only", { exact: true })).toHaveCount(0);
  await expect(page.getByTitle("Erase", { exact: true })).toHaveCount(0);
  await dragSpectrum(page, 0, 1);
  await expect(page.locator('[data-range-action="erase"]')).toHaveCount(2);
  await expect(page.getByRole("button", { name: "Erase Selected" })).toBeEnabled();
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  await page.getByText(question, { exact: true }).dblclick();
  await page.locator("textarea").fill("星空观察");
  await page.getByRole("button", { name: "Save Changes" }).click();
  await expect(page.getByText("星空观察", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Revert", exact: true }).click();
  await page.getByRole("button", { name: "Confirm" }).click();
  await expect(page.getByText(question, { exact: true })).toBeVisible();
  expect(await mockCalls(page, "session_restore_message")).toHaveLength(1);
  expect(await mockCalls(page, "session_erase_messages")).toHaveLength(0);
});

test("local compressed tab upgrades to one logical key and only exports a copy", async ({ page }) => {
  const seed = buildSeed();
  seed.snapshot.isolated = true;
  const key = "C:/demo/sessions/a.jsonl";
  Object.assign(seed.sessions.codex[0], { sessionKey: key, sourceLabel: "Zstd", editable: false });
  const detail = seed.details["codex::codex-0"];
  detail.sessionKey = key;
  for (const block of detail.blocks) {
    block.editable = false;
    block.editTarget = "";
    block.sourceMeta = { compressed: true };
  }
  seed.details[`codex::${key}`] = detail;
  await page.addInitScript((key) => {
    const tab = { platform: "codex", sessionKey: key, title: "Atlas" };
    localStorage.setItem("memory-forge.open-tabs", JSON.stringify([
      tab, { ...tab, pinned: true, sessionKey: `${key}.zst` },
    ]));
    localStorage.setItem("memory-forge.active-tab", `codex::${key}.zst`);
  }, key);
  await openApp(page, seed);
  await expect(page.getByText("Zstd · Read-only", { exact: true })).toBeVisible();
  await expect(page.locator("footer")).toContainText("Read-only");
  const tabs = await page.evaluate(() => JSON.parse(localStorage.getItem("memory-forge.open-tabs") ?? "[]"));
  expect(tabs).toMatchObject([{ sessionKey: key, pinned: true }]);
  await page.getByRole("button", { name: "Export a plain JSONL copy" }).click();
  await expect.poll(async () => (await mockCalls(page, "codex_export_copy")).length).toBe(1);
  expect(await mockCalls(page, "session_export_raw_jsonl")).toHaveLength(0);
  expect(await mockCalls(page, "session_edit_message")).toHaveLength(0);
});

test("safe-write badge follows the platform of the open session", async ({ page }) => {
  await openApp(page);
  const footer = page.locator("footer");
  await expect(footer).toContainText("Safe Write (.bak)");

  await openSession(page, "codex::codex-0", "Question for Codex job 0");
  await expect(footer).toContainText("Revertible via edit log");
});

test("theme and language switch instantly without a save toast", async ({ page }) => {
  await openApp(page);
  await page.getByTitle("Switch to Light Mode").click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "braun");

  await titleBar(page).getByRole("button", { name: "中", exact: true }).click();
  await expect(page.locator("html")).toHaveAttribute("lang", "zh-CN");
  await page.waitForTimeout(600);
  await expect(page.getByText("Settings saved")).toHaveCount(0);
  await expect(page.getByText("设置已保存")).toHaveCount(0);
});

test("English UI has no leftover Chinese text", async ({ page }) => {
  await openApp(page);
  const allowed = ["野生AI观测", "简体中文", "中文", "中"];
  const leftovers: Record<string, string[]> = {};
  for (const route of ["/", "/radar", "/prompts", "/settings", "/about"]) {
    await page.goto(route);
    await page.waitForTimeout(400);
    let text = await page.evaluate(() => document.body.innerText);
    for (const word of allowed) text = text.split(word).join(" ");
    const hits = text.match(/[\u4e00-\u9fa5][^\n]{0,20}/g) ?? [];
    if (hits.length > 0) leftovers[route] = hits;
  }
  expect(leftovers).toEqual({});
});

test("narrow window collapses the sidebar and keeps the header inside the pane", async ({ page }) => {
  await page.setViewportSize({ width: 760, height: 700 });
  await installMockBackend(page);
  await page.goto("/");
  await expect(page.locator('[data-index="0"]')).toBeVisible();

  await expect(rowOf(page, "claude::claude-0")).toBeHidden();
  const overflow = await page
    .locator('header[class*="@container"]')
    .evaluate((el) => el.scrollWidth - el.clientWidth);
  expect(overflow).toBeLessThanOrEqual(1);
});

test("context menu near the bottom edge stays inside the window", async ({ page }) => {
  await openApp(page);
  const point = await page.evaluate(() => {
    const limit = window.innerHeight - 30;
    let best: DOMRect | null = null;
    for (const el of document.querySelectorAll("[data-session-row-key] > div:first-child")) {
      const rect = el.getBoundingClientRect();
      if (rect.height > 0 && rect.bottom <= limit && (!best || rect.bottom > best.bottom)) best = rect;
    }
    return best ? { x: best.left + 40, y: best.top + best.height / 2 } : null;
  });
  if (!point) throw new Error("no session row near the bottom");

  await page.mouse.click(point.x, point.y, { button: "right" });
  const menu = page.locator("[data-context-menu]");
  await expect(menu).toBeVisible();
  const box = await menu.boundingBox();
  const viewport = page.viewportSize();
  if (!(box && viewport)) throw new Error("menu not laid out");
  expect(box.y + box.height).toBeLessThanOrEqual(viewport.height);
  expect(box.x + box.width).toBeLessThanOrEqual(viewport.width);
  expect(box.y).toBeGreaterThanOrEqual(0);
});

test("platform switcher lists platforms and switches by mouse and keyboard", async ({ page }) => {
  await openApp(page);
  const trigger = page.getByRole("button", { name: "Switch platform" });
  await expect(trigger).toContainText("All");

  await trigger.click();
  const list = page.getByRole("listbox", { name: "Switch platform" });
  await expect(list.getByRole("option")).toHaveText([/All\s*78/, /Claude\s*8/, /Codex\s*70/, /Pi/]);
  await expect(list).toContainText("No sessions yet");
  await list.getByRole("option", { name: /Codex/ }).click();
  await expect(page).toHaveURL(/\/codex$/);
  await expect(list).toHaveCount(0);
  await expect(page.locator('[data-session-row-key^="claude::"]')).toHaveCount(0);

  await trigger.focus();
  await page.keyboard.press("Enter");
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/claude$/);

  await trigger.click();
  await page.keyboard.press("Escape");
  await expect(list).toHaveCount(0);
  await expect(trigger).toBeFocused();
});

test("overflowing tabs get arrows, an all-tabs list and keyboard switching", async ({ page }) => {
  await openApp(page);
  for (let i = 1; i <= 7; i++) await rowOf(page, `claude::claude-${i}`).click();
  for (let i = 0; i <= 3; i++) await rowOf(page, `codex::codex-${i}`).click();
  await expect(page.getByText("Question for Codex job 3", { exact: true })).toBeVisible();

  const bar = titleBar(page);
  const strip = page.locator("[data-tab-key]").first().locator("xpath=..");
  const allTabs = bar.getByRole("button", { name: "All tabs" });
  await expect(allTabs).toBeVisible();
  await expect(allTabs).toContainText("12");

  const stripBox = await strip.boundingBox();
  const activeBox = await page.locator('[data-tab-key="codex::codex-3"]').boundingBox();
  if (!(stripBox && activeBox)) throw new Error("tab strip not laid out");
  expect(activeBox.x + activeBox.width).toBeLessThanOrEqual(stripBox.x + stripBox.width + 1);

  await bar.getByRole("button", { name: "Scroll tabs left" }).click();
  await expect.poll(() => strip.evaluate((el) => el.scrollLeft)).toBeLessThan(5);
  await expect(bar.getByRole("button", { name: "Scroll tabs left" })).toBeDisabled();

  await allTabs.click();
  const list = page.getByRole("listbox", { name: "All tabs" });
  await expect(list.getByRole("option")).toHaveCount(12);
  await list.getByRole("option", { name: "Codex job 2" }).click();
  await expect(page.getByText("Question for Codex job 2", { exact: true })).toBeVisible();

  await page.keyboard.press("Control+1");
  await expect(page.getByText("Deep thinking text about the plan").or(page.locator('[data-index="0"]')).first()).toBeVisible();
  await page.keyboard.press("Control+9");
  await expect(page.getByText("Question for Codex job 3", { exact: true })).toBeVisible();
  await page.keyboard.press("Control+Shift+Tab");
  await expect(page.getByText("Question for Codex job 2", { exact: true })).toBeVisible();
  await page.keyboard.press("Control+Tab");
  await expect(page.getByText("Question for Codex job 3", { exact: true })).toBeVisible();
});

test("empty sessions are hidden until the user asks to see them", async ({ page }) => {
  const seed = buildSeed();
  const template = seed.sessions.claude[0];
  for (const key of ["claude-empty-a", "claude-empty-b"]) {
    seed.sessions.claude.push({
      ...template,
      sessionKey: key,
      sessionId: key,
      displayTitle: `Stub ${key}`,
      preview: "",
      empty: true,
    });
  }
  await openApp(page, seed);

  await expect(rowOf(page, "claude::claude-empty-a")).toHaveCount(0);
  await expect(page.getByText("2 empty sessions hidden")).toBeVisible();

  await page.getByRole("button", { name: "Show", exact: true }).click();
  await expect(rowOf(page, "claude::claude-empty-a")).toBeVisible();
  await expect(rowOf(page, "claude::claude-empty-b")).toBeVisible();
  await expect(page.getByText("2 empty sessions hidden")).toHaveCount(0);

  const saves = await mockCalls(page, "app_settings_set");
  expect(saves.at(-1)?.args).toMatchObject({ patch: { hideEmptySessions: false } });
});
