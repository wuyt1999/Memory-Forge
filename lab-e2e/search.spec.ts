import { spawn } from "node:child_process";
import { once } from "node:events";
import { createInterface } from "node:readline";
import { expect, test } from "@playwright/test";
import { buildSeed, installMockBackend } from "../e2e/mock-backend";

const messageEnd = /x{10}synthetic-end$/;

test("search the 100-session Lab-A fixture over real SFTP", async ({
  page,
}) => {
  expect(process.env.MF_SEARCH_FIXTURE).toBe("MemoryForge-Lab-A");
  const seed = buildSeed();
  seed.snapshot.isolated = true;
  seed.snapshot.sshLab = true;
  seed.snapshot.sources = [
    { id: "local", kind: "local", label: "", canEdit: true, localTools: false },
    {
      id: "mock-a",
      kind: "mock",
      label: "Isolated sample",
      canEdit: true,
      localTools: false,
    },
  ];
  Object.assign(seed.snapshot.settings as object, {
    locale: "en",
    visiblePlatforms: ["codex"],
    navigationItems: ["codex"],
  });
  await installMockBackend(page, seed);
  const child = spawn(
    "python",
    ["-B", "-u", "scripts/ssh_lab_search.py", "--bridge"],
    { stdio: ["pipe", "pipe", "inherit"] }
  );
  const exited = once(child, "exit");
  const lines = createInterface({ input: child.stdout })[
    Symbol.asyncIterator
  ]();
  const operations: string[] = [];
  let connected = false;
  try {
    await page.exposeFunction("labRead", async (action: { op: string }) => {
      const op = action.op;
      let data: unknown = null;
      if (op !== "status") {
        operations.push(op);
        child.stdin.write(`${JSON.stringify(action)}\n`);
        const line = await lines.next();
        if (line.done) {
          throw new Error("Lab-A reader stopped");
        }
        data = JSON.parse(line.value);
        connected = op !== "disconnect";
      }
      return {
        sourceId: "ssh-live-demo-1",
        version: 1,
        phase: connected ? "ready" : "disconnected",
        generation: connected ? "lab-a" : null,
        snapshotId: "sample",
        data,
        error: null,
      };
    });
    await page.addInitScript(() =>
      sessionStorage.setItem("ssh-lab-target", "ssh-live-demo-1:1")
    );
    await page.goto("/settings");
    const panel = page.getByRole("region", { name: "SSH lab server" });
    await expect(panel).toBeVisible();
    await page.evaluate(() => {
      interface Args {
        request: { action: unknown };
      }
      const w = window as unknown as {
        labRead: (v: unknown) => Promise<unknown>;
        __TAURI_INTERNALS__: {
          invoke: (name: string, args: Args) => Promise<unknown>;
        };
      };
      const original = w.__TAURI_INTERNALS__.invoke;
      w.__TAURI_INTERNALS__.invoke = (name, args) =>
        name === "ssh_lab_remote"
          ? w.labRead(args.request.action)
          : original(name, args);
    });
    const button = (name: string) =>
      panel.getByRole("button", { name, exact: true });
    await button("Refresh connection status").click();
    await button("Connect").click();
    await button("Browse sessions").click({ timeout: 20_000 });
    const search = page.getByRole("searchbox", {
      name: "Search title, project, preview or session ID",
    });
    await search.fill("Scale 0 🌱");
    const scan = page.getByRole("button", { name: "Search all sessions" });
    await expect(scan).toBeEnabled();
    await scan.click();
    const item = page.getByRole("button", { name: "Scale 0 🌱", exact: true });
    await expect(item).toBeVisible({ timeout: 20_000 });
    expect(operations.filter((op) => op === "page")).toHaveLength(4);
    expect(operations).not.toContain("detail");
    await search.fill("synthetic-end");
    await page.getByLabel("Include message text (reads each session)").check();
    await scan.click();
    await expect(
      page.getByText("Checked 100 sessions", { exact: true })
    ).toBeVisible({ timeout: 45_000 });
    await expect(item).toBeVisible();
    expect(operations).toContain("detail");
    await item.click();
    await expect(page.getByText(messageEnd)).toBeVisible();
    await page.getByRole("button", { name: "Disconnect", exact: true }).click();
    await expect(
      page.getByRole("combobox", { name: "Data source" })
    ).toHaveValue("local");
    console.log(
      "Lab-A calls",
      operations.length,
      "details",
      operations.filter((op) => op === "detail").length
    );
  } finally {
    child.stdin.end();
    expect((await exited)[0]).toBe(0);
  }
});
