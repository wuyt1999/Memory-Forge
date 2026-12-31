import { dragSpectrum } from "./spectrum";
import { expect, type Page, test } from "@playwright/test";
import { buildSeed, installMockBackend, mockCalls } from "./mock-backend";

const lab = (page: Page) =>
  page.getByRole("region", { name: "SSH lab server" });
const button = (page: Page, name: string) =>
  lab(page).getByRole("button", { name, exact: true });
const selector = (page: Page) =>
  page.getByRole("combobox", { name: "Data source" });
const first = (page: Page) =>
  page
    .getByRole("complementary")
    .getByRole("button", { name: "Remote first", exact: true });
type Scenario =
  | "normal"
  | "indexing"
  | "indexLost"
  | "cached"
  | "inactive"
  | "auth"
  | "stall"
  | "lost"
  | "staleSnapshot"
  | "stale"
  | "latePoll"
  | "slow"
  | "expired"
  | "packed"
  | "held"
  | "turnLimit"
  | "nativeTail"
  | "oversized"
  | "covered"
  | "replies"
  | "windows"
  | "changed";

async function prepare(page: Page, scenario: Scenario = "normal") {
  const seed = buildSeed();
  seed.snapshot.isolated = true;
  seed.snapshot.sshLab = true;
  seed.snapshot.sources = [
    { id: "local", kind: "local", label: "", canEdit: true, localTools: false },
    {
      id: "mock-a",
      kind: "mock",
      label: "A",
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
  await page.goto("/settings");
  await expect(lab(page).getByText("Disabled", { exact: true })).toBeVisible();
  // This process-local replacement exists only in the Playwright page. No
  // runtime flag, URL parameter or saved profile can enable the real backend.
  await page.evaluate((scenario) => {
    interface Request {
      action: {
        page?: number;
        reverse?: boolean;
        release?: boolean;
        additional?: [string, string][];
        op: string;
        text?: string;
        offset?: number;
        key?: string;
        execute?: boolean;
        mode?: string;
      };
      generation?: string;
      previewRevision?: number;
      snapshotId?: string;
      sourceId: string;
      version: number;
    }
    const win = window as unknown as {
      __TAURI_INTERNALS__: {
        invoke: (cmd: string, args: { request: Request; progress?: { onmessage: (stage: string) => void } }) => Promise<unknown>;
      };
      remoteCalls: Request[];
      releaseLate?: () => void;
      finishHandshake?: () => void;
    };
    win.remoteCalls = [];
    const delayed = () =>
      new Promise<void>((resolve) => {
        win.releaseLate = resolve;
      });
    const original = win.__TAURI_INTERNALS__.invoke;
    let generation: string | null = null;
    let phase = "disconnected";
    let count = 0;
    let revision = 0;
    let change = true;
    let steps = 0;
    let missingProject = true;
    let digest = "a".repeat(64);
    let previous = "c".repeat(64);
    let savedMessage: string | undefined;
    let writes = 0;
    let probes = 0;
    let clearRejected = false;
    let checks = 0;
    win.__TAURI_INTERNALS__.invoke = async (cmd, args) => {
      if (cmd !== "ssh_lab_remote") {
        return original(cmd, args);
      }
      const req = args.request;
      win.remoteCalls.push(req);
      if (
        req.version !== 1 ||
        !(
          ["ssh-lab-a", "ssh-lab-b"].includes(req.sourceId) ||
          ([
            "ssh-preview-demo-1",
            "ssh-direct-demo-1",
            "ssh-plan-demo-1",
            "ssh-live-demo-1",
            "ssh-live-demo-2",
          ].includes(req.sourceId) &&
            req.previewRevision === 1)
        ) ||
        (req.generation && req.generation !== generation)
      ) {
        throw new Error("stale");
      }
      const reply = (data: unknown = null, error: string | null = null) => ({
        version: 1,
        snapshotId: revision ? `snapshot-${revision}` : null,
        capabilities: {
          helper: req.sourceId === "ssh-lab-b",
          canBrowse: true,
          canEdit: false,
          canSearch: false,
        },
        sourceId: req.sourceId,
        generation,
        phase,
        data,
        error,
      });
      const { op, offset, key } = req.action;
      if (op === "status") {
        if (phase === "connecting" && scenario === "latePoll") {
          const late = reply();
          win.finishHandshake?.();
          await delayed();
          return late;
        }
        if (phase === "ready" && scenario === "expired") {
          phase = "idleExpired";
          generation = null;
        }
        return reply();
      }
      const sample = req.previewRevision
        ? {
            synthetic: !(
              req.sourceId.startsWith("ssh-direct-") ||
              req.sourceId.startsWith("ssh-live-")
            ),
            credential: req.sourceId.startsWith("ssh-direct-")
              ? "keyFile"
              : "agent",
            fingerprint: `SHA256:${"A".repeat(43)}`,
          }
        : undefined;
      if (op === "test") {
        return reply(sample ? { ...sample, cacheMode: "probe" } : null);
      }
      if (op === "connect") {
        count += 1;
        if (scenario === "inactive" && count === 1) {
          return reply(null, "LabInactive");
        }
        if (scenario === "auth" && count === 1) {
          return { ...reply(null, "Authentication"), phase: "failed" };
        }
        generation = `connection-${count}`;
        phase = "connecting";
        if (scenario === "latePoll") {
          await new Promise<void>((resolve) => {
            win.finishHandshake = resolve;
          });
        }
        if (scenario === "stall" && count === 1) {
          const late = { ...reply(), phase: "ready" };
          await delayed();
          return late;
        }
        phase = "ready";
        return reply({
          ...(sample ? { ...sample, cacheMode: "strict" } : {}),
          transport: req.action.execute ? "helper" : "sftp",
          fallback:
            req.sourceId === "ssh-lab-b" &&
            !req.action.execute &&
            !req.action.mode
              ? "consent"
              : null,
        });
      }
      if (!generation || req.generation !== generation) {
        throw new Error("missing generation");
      }
      if (op === "disconnect") {
        generation = null;
        phase = "disconnected";
        return reply();
      }
      if (op === "refresh") {
        revision++;
        return reply({ total: 3, skippedDirectories: 2 });
      }
      if (req.snapshotId !== `snapshot-${revision}`) {
        throw new Error("stale inventory");
      }
      const session = (id: string, title: string, cwd: string) => ({
        platform: "codex",
        sessionId: id,
        sessionKey: id.repeat(64),
        displayTitle: title,
        aliasTitle: req.sourceId.startsWith("ssh-live-") ? title : "",
        updatedAt: "1700000000000",
        cwd,
        preview: title,
        editable: false,
      });
      const indexing = scenario === "indexing" || scenario === "indexLost";
      if (op === "indexStep" && indexing) {
        steps++;
        const progress = reply({
          mode: "strict",
          scheduled: 3,
          pending: 2 - steps,
        });
        if (steps === 1) {
          await delayed();
          if (scenario === "indexLost") {
            phase = "lost";
            generation = null;
            return reply(null, "Timeout");
          }
        }
        return progress;
      }
      if (op === "probe") {
        probes += 1;
        if ((["packed", "held"].includes(scenario) && probes === 1) || clearRejected || probes === 4 || (checks === 2 && writes === 0)) {
          return reply({ status: "occupied" });
        }
        if (probes === 5) {
          return reply({ status: "recent", seconds: 1 });
        }
        return reply({ status: "free" });
      }
      if (op === "turnPlan") {
        if (scenario === "turnLimit") {
          return reply(null, "TurnBytes(1073741825)");
        }
        if (scenario === "nativeTail") {
          return reply({ digest, backups: [], turns: [
            { prompt: "Earlier", time: "", count: 8, hashes: [], blocked: false },
            { prompt: "Covered question", time: "", count: 140, hashes: [], blocked: false, compacted: true,
              fallback: true, opaque: true, replay: 2076067, load: 237776, window: 256000, summaries: 1 },
            { prompt: "Last question", time: "", count: 15, hashes: [], blocked: false, load: 19323 },
          ] });
        }
        if (scenario === "oversized") {
          return reply({ digest, backups: [], turns: [
            { prompt: "Long", hashes: [], count: 4, blocked: false, compacted: true, replay: 481000, window: 10000, load: 100, summaries: 1 },
            { prompt: "Other", hashes: [], count: 5, blocked: false, load: 2000 },
            { prompt: "Keep", hashes: [], count: 2, blocked: false },
          ] });
        }
        return reply({ digest, backups: [], turns: [
          { prompt: "Earlier", time: "", hashes: [], count: 4, blocked: scenario !== "covered",
            compacted: true, reason: scenario === "covered" ? null : "tool", replay: 9500, window: 10000, load: 100, summaries: 2 },
          { prompt: "", time: "", hashes: [], count: 7, blocked: false },
        ] });
      }
      if (op === "deleteTurns") {
        if (req.action.release) {
          args.progress?.onmessage("archive");
          await delayed();
          args.progress?.onmessage("unarchive");
          await delayed();
        }
        previous = digest;
        digest = "d".repeat(64);
        return reply({ digest, backups: [previous], revision: { before: previous, modified: 1237 } });
      }
      if (op === "inspect") {
        return reply({ digest, backups: [previous], backupTimes: [1_730_000_000_000] });
      }
      if (op === "edit" || op === "restore") {
        if (op === "restore" && scenario === "packed") {
          previous = digest;
          digest = "a".repeat(64);
          savedMessage = undefined;
          return reply({ digest, backups: [previous], revision: { before: previous, modified: 1235 } });
        }
        if (scenario === "packed" && op === "edit" && req.action.text) {
          previous = digest;
          digest = "b".repeat(64);
          savedMessage = req.action.text;
          return reply({ digest, backups: [previous], revision: { before: previous, modified: 1234 } });
        }
        if (req.action.additional?.length && req.action.clear) {
          if (scenario === "held") {
            args.progress?.onmessage("verify");
            await delayed();
            return reply(null, "HelperFailed");
          }
          previous = digest;
          digest = "b".repeat(64);
          savedMessage = "";
          return reply({ digest, backups: [previous], revision: {before:previous, modified: 1234} });
        }
        if (++checks === 1) {
          return reply(null, "ProjectionConflict");
        }
        if (checks === 2) {
          return reply(null, "DirectoryMode");
        }
        if (req.action.clear && !clearRejected) {
          clearRejected = true;
          return reply(null, "InvalidRecordingAt(2545)");
        }
        if (req.action.release) {
          args.progress?.onmessage("backup");
          await delayed();
        }
        writes += 1;
        previous = digest;
        digest = (op === "restore" || writes === 4 ? "a" : "b").repeat(64);
        if (writes === 3) {
          return reply(null, "HelperFailed");
        }
        savedMessage = op === "edit" ? req.action.text : undefined;
        return reply({ digest, backups: [previous], revision: {before:previous, modified: 1234}, compacted: op === "edit" });
      }
      if (op === "project") {
        if (req.sourceId === "ssh-live-demo-2" && missingProject) {
          missingProject = false;
          return reply(null, "InvalidRecording");
        }
        return reply({ cwd: "/项目/Beta" });
      }
      if (op === "page") {
        const cached =
          scenario === "cached" ? { mode: "standard", reused: 1 } : null;
        return reply({
          cache:
            indexing && count === 1
              ? { mode: "strict", scheduled: 3, pending: 2 }
              : cached,
          windowed: scenario === "windows" || scenario === "packed",
          total: req.sourceId === "ssh-live-demo-1" ? 4 : 3,
          nextOffset: offset === 0 ? 2 : null,
          items:
            offset === 0
              ? [
                  {
                    ...session("a", "Remote first", req.sourceId.startsWith("ssh-live-") ? "" : "/项目/Alpha"),
                    sourceLabel: scenario === "packed" ? "Zstd" : "",
                  },
                ]
              : [
                  {
                    ...session("b", "Remote last", "/项目/alpha"),
                    sourceLabel: req.sourceId === "ssh-live-demo-2" ? "Zstd" : "",
                  },
                  ...(req.sourceId === "ssh-live-demo-1" ? [{
                    ...session("c", "019f5a65-18c9-7bfc-aefa-000000000000", ""),
                    aliasTitle: "", sourceLabel: "Zstd", preview: "",
                  }] : []),
                ],
          unavailable:
            offset === 0 ? [{ key: "e".repeat(64), error: "Denied" }] : [],
        });
      }
      if (op === "detail" || op === "window") {
        if (scenario === "lost") {
          phase = "lost";
          generation = null;
          return reply(null, "Closed");
        }
        if (scenario === "changed" && change) {
          change = false;
          return reply(null, "Changed");
        }
        const data = {
          ...session("a", "Remote first", "/项目/Alpha"),
          title: "Remote first",
          sessionKey: key,
          commands: { resume: "invalid" },
          blocks: [
            {
              id: "sample",
              role: "user",
              content: savedMessage ?? `Remote message ${generation}`,
              editable: true,
              editTarget: "bad",
              sourceMeta: {},
            },
          ],
        };
        if (op === "window") {
          const part = req.action.page ?? 0;
          const index = req.action.reverse ? 2 - part : part;
          data.blocks =
            index === 1
              ? []
              : Array.from({ length: 24 }, (_, n) => ({
                  ...data.blocks[0],
                  id: String(index * 24 + n),
                  content: scenario === "packed" && savedMessage === "" && index === 2 && n >= 21
                    ? "" : savedMessage && index === 2 && n === 21 ? savedMessage : "Record #".concat(String(index * 24 + n)),
                }));
          return reply({ detail: data, more: part < 2 });
        }
        if (scenario === "replies" || req.sourceId.startsWith("ssh-live-")) {
          data.blocks[0].sourceMeta = { createdAt: "2026-01-01T00:00:00Z" };
          for (const id of ["first", "last"]) {
            data.blocks.push({
              ...data.blocks[0],
              id,
              role: "assistant",
              content: "Remote reply " + id,
              sourceMeta: { createdAt: "2026-01-01T00:00:10Z" },
            });
          }
        }
        const result = reply(data);
        if (scenario === "staleSnapshot" && revision === 1) {
          result.snapshotId = "previous";
        }
        if (scenario === "stale") {
          result.generation = "other";
        }
        if (scenario === "slow" && count === 1) {
          await delayed();
        }
        return result;
      }
      throw new Error("Unexpected operation");
    };
  }, scenario);
  await button(page, "Refresh connection status").click();
  await expect(button(page, "Connect")).toBeEnabled();
}
test("background work yields to detail and can pause and resume", async ({
  page,
}) => {
  await prepare(page, "indexing");
  await browse(page);
  const ops = async () =>
    (await calls(page))
      .map((c) => c.action.op)
      .filter((op) => ["indexStep", "detail", "page"].includes(op));
  await expect.poll(ops).toEqual(["page", "indexStep"]);
  await first(page).click();
  await page.getByRole("button", { name: "Pause indexing" }).click();
  await releaseLate(page);
  await expect(page.getByText("Index progress 2/3")).toBeVisible();
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toBeVisible();
  expect(await ops()).toEqual(["page", "indexStep", "detail"]);
  await page.getByRole("button", { name: "Resume indexing" }).click();
  await expect(page.getByText("Index progress 3/3")).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Pause indexing" })
  ).toHaveCount(0);
  expect(await ops()).toEqual(["page", "indexStep", "detail", "indexStep"]);
});

test("a queued detail runs before the next automatic index step", async ({
  page,
}) => {
  await prepare(page, "indexing");
  await browse(page);
  await expect
    .poll(async () =>
      (await calls(page)).some((c) => c.action.op === "indexStep")
    )
    .toBe(true);
  await first(page).click();
  await expect(page.getByText("Reading remote session…")).toBeVisible();
  await releaseLate(page);
  await expect(page.getByText("Index progress 3/3")).toBeVisible();
  expect(
    (await calls(page))
      .map((c) => c.action.op)
      .filter((op) => ["detail", "indexStep"].includes(op))
  ).toEqual(["indexStep", "detail", "indexStep"]);
});

test("lost index transport revokes a queued detail without replay", async ({
  page,
}) => {
  await prepare(page, "indexLost");
  await browse(page);
  await expect
    .poll(async () =>
      (await calls(page)).some((c) => c.action.op === "indexStep")
    )
    .toBe(true);
  await first(page).click();
  await expect(page.getByText("Reading remote session…")).toBeVisible();
  await releaseLate(page);
  await expect(selector(page)).toHaveValue("local");
  await selector(page).selectOption("manage-servers");
  await browse(page);
  expect(
    (await calls(page)).filter((c) => c.action.op === "detail")
  ).toHaveLength(0);
  await first(page).click();
  await expect(
    page.getByText("Remote message connection-2", { exact: true })
  ).toBeVisible();
});

test("disconnect bypasses a blocked index and discards late progress", async ({
  page,
}) => {
  await prepare(page, "indexing");
  await browse(page);
  await expect
    .poll(async () =>
      (await calls(page)).some((c) => c.action.op === "indexStep")
    )
    .toBe(true);
  await page.getByRole("button", { name: "Disconnect", exact: true }).click();
  await selector(page).selectOption("manage-servers");
  await browse(page);
  await releaseLate(page);
  await expect(selector(page)).toHaveValue("ssh-lab-a");
  await expect(page.getByText("Index progress")).toHaveCount(0);
  await first(page).click();
  await expect(
    page.getByText("Remote message connection-2", { exact: true })
  ).toBeVisible();
  expect(
    (await calls(page)).filter((c) => c.action.op === "indexStep")
  ).toHaveLength(1);
});

async function releaseLate(page: Page) {
  await page.evaluate(async () => {
    (window as unknown as { releaseLate: () => void }).releaseLate();
    await new Promise<void>((done) =>
      requestAnimationFrame(() => requestAnimationFrame(() => done()))
    );
  });
}

function calls(page: Page) {
  return page.evaluate(
    () =>
      (
        window as unknown as {
          remoteCalls: {
            sourceId: string;
            action: { op: string; offset?: number };
            generation?: string;
          }[];
        }
      ).remoteCalls
  );
}
async function browse(page: Page) {
  await button(page, "Connect").click();
  await button(page, "Browse sessions").click();
  await expect(selector(page)).toHaveValue("ssh-lab-a");
  await expect(first(page)).toBeVisible();
}

test("dedicated lab checks access without browsing and recovers from authentication failure", async ({
  page,
}) => {
  await prepare(page, "auth");
  await button(page, "Test connection").click();
  await expect(lab(page)).toContainText("Test connection closed");
  await expect(selector(page).locator('option[value="ssh-lab-a"]')).toHaveCount(
    0
  );
  await button(page, "Connect").click();
  await expect(lab(page).getByRole("alert")).toContainText(
    "authentication failed"
  );
  await button(page, "Connect").click();
  await expect(button(page, "Browse sessions")).toBeEnabled();
  expect((await calls(page)).map((r) => r.action.op)).toEqual([
    "status",
    "test",
    "connect",
    "connect",
  ]);
  await button(page, "Refresh connection status").click();
  await expect(lab(page).getByText("Connected", { exact: true })).toBeVisible();
  await button(page, "Disconnect").click();
  await expect(button(page, "Connect")).toBeEnabled();
});

test("standard previews require an explicit choice per connection", async ({
  page,
}) => {
  await prepare(page, "cached");
  const optIn = lab(page).getByRole("checkbox");
  await expect(optIn).not.toBeChecked();
  await optIn.check();
  await browse(page);
  await expect(
    page.getByText("Standard mode · Summaries reused: 1")
  ).toBeVisible();
  expect(
    (await calls(page)).find((c) => c.action.op === "connect")?.action
  ).toEqual({ op: "connect", standard: true });
  await page
    .getByRole("button", { name: "Disconnect", exact: true })
    .first()
    .click();
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  await expect(optIn).not.toBeChecked();
});

test("a stopped WSL fixture explains how to start and allows retry", async ({
  page,
}) => {
  await prepare(page, "inactive");
  await button(page, "Connect").click();
  await expect(lab(page).getByRole("alert")).toContainText(
    "npm run ssh-lab:start"
  );
  await expect(selector(page).locator('option[value="ssh-lab-a"]')).toHaveCount(
    0
  );
  await browse(page);
});

test("a cancelled handshake cannot replace the next connection", async ({
  page,
}) => {
  await prepare(page, "stall");
  await button(page, "Connect").click();
  await button(page, "Cancel").click();
  await browse(page);
  await releaseLate(page);
  await first(page).click();
  await expect(
    page.getByText("Remote message connection-2", { exact: true })
  ).toBeVisible();
  await expect
    .poll(
      async () =>
        (await calls(page)).find((c) => c.action.op === "detail")?.generation
    )
    .toBe("connection-2");
});

test("server cursor survives unreadable files and the workspace remains read-only", async ({
  page,
}) => {
  await prepare(page);
  await browse(page);
  await expect(page.getByText("Inaccessible folders skipped: 2")).toBeVisible();
  await expect(page.getByText("Skipped 1 unavailable sessions.")).toBeVisible();
  await expect(page.getByText("1 · Permission denied")).toBeVisible();
  await page.getByRole("button", { name: "Load more" }).click();
  await expect(page.getByText("/项目/Alpha", { exact: true })).toBeVisible();
  await expect(page.getByText("/项目/alpha", { exact: true })).toBeVisible();
  await expect(page.getByText("Remote last", { exact: true })).toBeVisible();
  expect(
    (await calls(page))
      .filter((c) => c.action.op === "page")
      .map((c) => c.action.offset)
  ).toEqual([0, 2]);
  await first(page).click();
  const content = page.getByText("Remote message connection-1", {
    exact: true,
  });
  await content.dblclick();
  await expect(page.locator("textarea")).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Archive", exact: true })
  ).toHaveCount(0);
  await expect(selector(page)).toHaveAttribute(
    "title",
    "SSH · MF-Lab-A · Connected · Read-only"
  );
  await page.getByRole("button", { name: "Disconnect", exact: true }).click();
  await expect(selector(page)).toHaveValue("local");
  await expect(content).toHaveCount(0);
  expect(
    (await mockCalls(page)).filter((c) => c.args.sourceId === "ssh-lab-a")
  ).toHaveLength(0);
});

for (const scenario of ["lost", "stale"] as const) {
  test(`a ${scenario} response revokes remote tabs and hides session content`, async ({
    page,
  }) => {
    await prepare(page, scenario);
    await browse(page);
    await first(page).click();
    await expect(selector(page)).toHaveValue("local");
    await expect(
      page.getByText("Remote message connection-1", { exact: true })
    ).toHaveCount(0);
    await expect(
      selector(page).locator('option[value="ssh-lab-a"]')
    ).toHaveCount(0);
  });
}

test("a changed recording is retried through a new inventory", async ({
  page,
}) => {
  await prepare(page, "changed");
  await browse(page);
  await first(page).click();
  await expect(
    page.getByText("Session changed or missing", { exact: false })
  ).toBeVisible();
  await page
    .getByRole("complementary")
    .getByRole("alert")
    .getByRole("button")
    .click();
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toBeVisible();
  expect(
    (await calls(page)).filter((c) => c.action.op === "refresh")
  ).toHaveLength(2);
});

test("a detail from a different listing is discarded until refresh", async ({
  page,
}) => {
  await prepare(page, "staleSnapshot");
  await browse(page);
  await first(page).click();
  const panel = page.getByRole("complementary");
  await expect(panel.getByRole("alert")).toContainText(
    "Session changed or missing"
  );
  const message = page.getByText("Remote message connection-1", {
    exact: true,
  });
  await expect(message).toHaveCount(0);
  await panel.getByRole("alert").getByRole("button").click();
  await expect(message).toBeVisible();
  await expect(selector(page)).toHaveValue("ssh-lab-a");
});

test("an idle session is revoked on status refresh", async ({ page }) => {
  await prepare(page, "expired");
  await browse(page);
  await selector(page).selectOption("manage-servers");
  await button(page, "Refresh connection status").click();
  await expect(selector(page)).toHaveValue("local");
  await expect(lab(page)).toContainText("Connection closed after inactivity");
});

test("disconnecting during a read clears selection before reconnecting", async ({
  page,
}) => {
  await prepare(page, "slow");
  await browse(page);
  await first(page).click();
  await expect(page.getByText("Reading remote session…")).toBeVisible();
  await page.getByRole("button", { name: "Disconnect", exact: true }).click();
  await expect(selector(page)).toHaveValue("local");
  await selector(page).selectOption("manage-servers");
  await browse(page);
  await releaseLate(page);
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toHaveCount(0);
  await first(page).click();
  await expect(
    page.getByText("Remote message connection-2", { exact: true })
  ).toBeVisible();
});

test("a late handshake status cannot revert a ready connection", async ({
  page,
}) => {
  await prepare(page, "latePoll");
  await browse(page);
  await releaseLate(page);
  await expect(selector(page)).toHaveValue("ssh-lab-a");
  await first(page).click();
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toBeVisible();
});

test("a simulated profile with the same label cannot replace the fixed source", async ({
  page,
}) => {
  await prepare(page);
  await button(page, "Connect").click();
  await page.getByRole("button", { name: "Add simulated server" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Display name").fill("MF-Lab-A");
  await dialog.getByLabel("SSH alias").fill("lab-a");
  await dialog.getByRole("button", { name: "Save profile" }).click();
  const card = page.getByRole("article", { name: "MF-Lab-A" });
  await card.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(
    card.getByRole("button", { name: "Browse sessions" })
  ).toBeEnabled();
  await expect(
    selector(page).locator('option[value="ssh-demo-1"]')
  ).toContainText("Demo · MF-Lab-A");
  await expect(
    selector(page).locator('option[value="ssh-lab-a"]')
  ).toContainText("SSH · MF-Lab-A");
  expect(
    (await calls(page)).filter((c) => c.action.op === "connect")
  ).toHaveLength(1);
  await button(page, "Browse sessions").click();
  await first(page).click();
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toBeVisible();
  await selector(page).selectOption("ssh-demo-1");
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toHaveCount(0);
  await selector(page).selectOption("ssh-lab-a");
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toBeVisible();
});

test("transport choices are per lab and automatic mode explains SFTP", async ({
  page,
}) => {
  await prepare(page);
  const target = lab(page).getByRole("combobox", { name: "Lab environment" });
  const mode = lab(page).getByRole("combobox", { name: "Transport mode" });
  const consent = lab(page).getByRole("checkbox", {
    name: "Allow the installed",
  });
  await mode.selectOption("helper");
  await expect(button(page, "Connect")).toBeDisabled();
  await expect(consent).toHaveCount(0);
  await target.selectOption("ssh-lab-b");
  await expect(mode).toHaveValue("auto");
  await button(page, "Connect").click();
  await expect(lab(page)).toContainText("Active transport · SFTP");
  await expect(target).toBeDisabled();
  await button(page, "Disconnect").click();
  await mode.selectOption("sftp");
  await expect(consent).toHaveCount(0);
  await target.selectOption("ssh-lab-a");
  await expect(mode).toHaveValue("helper");
  await target.selectOption("ssh-lab-b");
  await expect(mode).toHaveValue("sftp");
});

test("Helper permission is consumed by a test and Lab-B browsing stays isolated", async ({
  page,
}) => {
  await prepare(page);
  const target = lab(page).getByRole("combobox", { name: "Lab environment" });
  const mode = lab(page).getByRole("combobox", { name: "Transport mode" });
  const consent = lab(page).getByRole("checkbox", {
    name: "Allow the installed",
  });
  await target.selectOption("ssh-lab-b");
  await mode.selectOption("helper");
  await expect(button(page, "Connect")).toBeDisabled();
  await consent.check();
  await button(page, "Test connection").click();
  await expect(consent).not.toBeChecked();
  await expect(button(page, "Connect")).toBeDisabled();
  await consent.check();
  await button(page, "Connect").click();
  await expect(lab(page)).toContainText("Active transport · Helper");
  await button(page, "Browse sessions").click();
  await expect(selector(page)).toHaveValue("ssh-lab-b");
  await expect(first(page)).toBeVisible();
  await first(page).click();
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toBeVisible();
  await page
    .getByRole("button", { name: "Disconnect", exact: true })
    .first()
    .click();
  await expect(selector(page)).toHaveValue("local");
  expect(
    (await calls(page))
      .filter((c) => c.action.op === "connect")
      .map((c) => c.action)
  ).toEqual([{ op: "connect", mode: "helper", execute: true }]);
});

test("saved profile rehearses a scoped read-only connection without enabling a live endpoint", async ({
  page,
}) => {
  await prepare(page);
  await page.getByRole("button", { name: "Import SSH config" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Load example" }).click();
  await dialog.getByRole("combobox").selectOption("demo-a");
  await dialog.getByRole("button", { name: "Save snapshot" }).click();
  const card = page.getByRole("article", { name: "demo-a" });
  await card.getByRole("button", { name: "Offline rehearsal" }).click();
  await expect(lab(page)).toContainText("Built-in sample only");
  await card.getByRole("button", { name: "Edit" }).click();
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(lab(page)).toContainText("Built-in sample only");
  await expect(lab(page).getByRole("checkbox")).toHaveCount(0);
  await button(page, "Test connection").click();
  await expect(lab(page)).toContainText("Local rehearsal passed");
  await expect(lab(page)).toContainText("Probe without cache");
  await expect(lab(page)).toContainText("Synthetic fingerprint");
  await expect(card).toContainText("Unverified");
  await button(page, "Connect").click();
  await expect(card.getByRole("button", { name: "Edit" })).toBeDisabled();
  await expect(lab(page)).toContainText("Strict mode");
  await expect(lab(page)).not.toContainText("Probe without cache");
  await button(page, "Browse sessions").click();
  await expect(selector(page)).toHaveValue("ssh-preview-demo-1");
  await first(page).click();
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toBeVisible();
  await page.getByRole("button", { name: "Disconnect", exact: true }).click();
  await expect(selector(page)).toHaveValue("local");
  const requests = await calls(page);
  expect(
    requests
      .filter((r) => ["test", "connect"].includes(r.action.op))
      .map((r) => r.action)
  ).toEqual([
    { op: "test", mode: "sftp" },
    { op: "connect", mode: "sftp" },
  ]);
});

test("reloading an offline target only requests status for its saved revision", async ({
  page,
}) => {
  await prepare(page);
  await page.evaluate(() =>
    sessionStorage.setItem("ssh-lab-target", "ssh-preview-demo-1:4")
  );
  await page.reload();
  await expect(lab(page)).toContainText("Built-in sample only");
  await expect
    .poll(async () => (await mockCalls(page, "ssh_lab_remote")).length)
    .toBeGreaterThan(0);
  for (const call of await mockCalls(page, "ssh_lab_remote")) {
    expect(call.args.request).toMatchObject({
      sourceId: "ssh-preview-demo-1",
      previewRevision: 4,
      action: { op: "status" },
    });
  }
});

test("managed Lab-A requires explicit selection and routes through the saved profile", async ({
  page,
}) => {
  await prepare(page);
  await page.getByRole("button", { name: "Add SSH server" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Display name").fill("Dedicated");
  await dialog.getByLabel("Hostname or IP address").fill("127.0.0.1");
  await dialog.getByLabel("Login user").fill("mf-test");
  await dialog.getByLabel("Port").fill("22222");
  await dialog.getByLabel("Authentication preference").selectOption("keyFile");
  await dialog.getByRole("button", { name: "Save profile" }).click();
  await page.evaluate(() => {
    const mock = (
      window as unknown as {
        __mock: {
          hosts: Map<
            string,
            { handlers: Record<string, (args: unknown) => unknown> }
          >;
        };
      }
    ).__mock;
    const host = mock.hosts.get("local");
    if (!host) {
      throw new Error("Missing mock");
    }
    host.handlers.ssh_live_trust = (args) => {
      const { control } = args as { control: { op: string } };
      if (control.op === "inspect") {
        return { epoch: null };
      }
      if (control.op === "labKeys") {
        return {
          host: "ssh-ed25519 AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
          public:
            "ssh-ed25519 BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
        };
      }
      throw new Error("SSH_CANCELLED");
    };
  });
  await page.getByRole("button", { name: "Connection settings", exact: true }).click();
  await dialog
    .getByRole("button", { name: "Load public keys from active Lab-A" })
    .click();
  await dialog.getByRole("button", { name: "Verify and save trust" }).click();
  await expect(dialog.getByRole("alert")).toContainText("cancelled");
  await dialog
    .getByRole("button", { name: "Close", exact: true })
    .first()
    .click();
  expect((await calls(page)).every((c) => c.action.op === "status")).toBe(true);
  await page.getByRole("button", { name: "Select live Lab-A" }).click();
  await expect(lab(page)).toContainText("Real SSH to MemoryForge-Lab-A");
  expect((await calls(page)).every((c) => c.action.op === "status")).toBe(true);
  await button(page, "Test connection").click();
  await expect(lab(page)).toContainText("Lab-A host fingerprint");
  await button(page, "Connect").click();
  await button(page, "Browse sessions").click();
  await expect(selector(page)).toHaveValue("ssh-direct-demo-1");
  await first(page).click();
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toBeVisible();
  await page.getByRole("button", { name: "Disconnect", exact: true }).click();
  await expect(selector(page)).toHaveValue("local");
});

test("prepared profile checks the sample key before a separate offline SFTP connection", async ({
  page,
}) => {
  const duplicateKeys: string[] = [];
  page.on("console", (entry) => {
    if (entry.text().includes("two children with the same key")) {
      duplicateKeys.push(entry.text());
    }
  });
  await prepare(page);
  await page.evaluate(() => {
    const mock = (
      window as unknown as {
        __mock: {
          hosts: Map<
            string,
            { handlers: Record<string, (args: unknown) => unknown> }
          >;
        };
      }
    ).__mock;
    const host = mock.hosts.get("local");
    if (!host) {
      throw new Error("Missing local mock");
    }
    for (const op of ["ssh_inspect_host", "ssh_prepare_offline"]) {
      host.handlers[op] = (args) => {
        const { document } = (args as { request: { document: string } })
          .request;
        const ok = document.includes("IAcHBwcH");
        if (op === "ssh_prepare_offline" && !ok) {
          throw new Error("SSH_PLAN_MISMATCH");
        }
        return {
          count: 2,
          fingerprint: ok
            ? "SHA256:gNSIRW+2Iyiuvsdp/bgjy38bvWHw6wQm3tuoXrl3WjQ"
            : "SHA256:GJ8X8ywwW/rSXwQ8sBu/2RYiz0+a2xNJMmsUwslS+RA",
        };
      };
    }
  });
  const dialog = page.getByRole("dialog");
  const click = async (name: string) => {
    await dialog.getByRole("button", { name, exact: true }).click();
  };
  await page.getByRole("button", { name: "Import SSH config" }).click();
  await click("Load example");
  await dialog.getByRole("combobox").selectOption("demo-a");
  await click("Save snapshot");
  await page.getByRole("button", { name: "Verify host fingerprint" }).click();
  await click("Simulate key change");
  await click("Prepare offline connection");
  await expect(dialog.getByRole("alert")).toContainText("does not match");
  await click("Load two-port sample");
  await click("Prepare offline connection");
  await expect(lab(page)).toContainText("tester@alpha.invalid:2222");
  expect((await calls(page)).every((c) => c.action.op === "status")).toBe(true);
  await button(page, "Test connection").click();
  await expect(lab(page)).toContainText("Local rehearsal passed");
  await button(page, "Connect").click();
  await button(page, "Browse sessions").click();
  expect(duplicateKeys).toEqual([]);
  await expect(selector(page)).toHaveValue("ssh-plan-demo-1");
  await first(page).click();
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toBeVisible();
  await page.getByRole("button", { name: "Disconnect", exact: true }).click();
  await expect(selector(page)).toHaveValue("local");
});

async function setupTrust(
  page: Page,
  match: "multi" | "single" | "changed" = "multi",
  scenario: Scenario = "normal"
) {
  await prepare(page, scenario);
  await page.evaluate((mode) => {
    const mock = (
      window as unknown as {
        __mock: {
          hosts: Map<
            string,
            { handlers: Record<string, (args: unknown) => unknown> }
          >;
        };
      }
    ).__mock;
    const host = mock.hosts.get("local");
    if (!host) {
      throw new Error("Missing local mock");
    }
    let epoch: string | null = null;
    host.handlers.ssh_live_trust = (args) => {
      const { control } = args as { control: { op: string; epoch?: string } };
      if (control.op === "discover") {
        if (mode !== "multi") {
          return { host: `SHA256:${"A".repeat(43)}`, user: `SHA256:${"B".repeat(43)}` };
        }
        return { host: `SHA256:${"A".repeat(43)}`, users: [`SHA256:${"B".repeat(43)}`, `SHA256:${"C".repeat(43)}`] };
      }
      if (control.op === "confirmLocal") {
        if (mode === "changed") {
          throw new Error("SSH_TRUST_CONFLICT");
        }
        epoch = "1234567890123456789";
      }
      if (control.op === "revoke" && control.epoch === epoch) {
        epoch = null;
      }
      return { epoch };
    };
  }, match);
  const dialog = page.getByRole("dialog");
  const click = async (name: string) => {
    await dialog.getByRole("button", { name, exact: true }).click();
  };
  await page.getByRole("button", { name: "Import SSH config" }).click();
  await click("Load example");
  await dialog.getByRole("combobox").selectOption("demo-a");
  await click("Save snapshot");
  const live = page.getByRole("button", { name: "Connection settings", exact: true });
  return { dialog, click, live };
}

test("display preferences reveal untitled SSH sessions without list controls", async ({page}) => {
  const {dialog, click} = await setupTrust(page);
  const hide = page.getByRole("switch", {name:"Hide untitled remote sessions"});
  await expect(hide).toBeChecked();
  await hide.click();
  await expect(hide).not.toBeChecked();
  await expect(page.getByRole("switch", {name:"Collapse GPT replies by default"})).toBeChecked();
  await page.getByRole("region", { name: "SSH server management" })
    .getByRole("button", {name:"Connect", exact:true}).click();
  await expect(dialog.getByRole("radio")).toHaveCount(2);
  await dialog.getByRole("radio").first().check();
  await click("Verify and connect");
  await expect(page.getByRole("button", { name: "Zstd · 019f5a65" })).toBeVisible();
  await expect(page.getByLabel("Show untitled sessions (1)")).toHaveCount(0);
});

test("first connection verifies trust before browsing and cancellation stays offline", async ({ page }) => {
  const { dialog, click } = await setupTrust(page);
  const panel = page.getByRole("region", { name: "SSH server management" });
  const connect = panel.getByRole("button", { name: "Connect", exact: true });
  await connect.click();
  await expect(dialog.getByRole("button", { name: "Verify and connect" })).toBeDisabled();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await connect.click();
  await expect(dialog.getByRole("textbox")).toHaveCount(0);
  await expect(dialog.getByRole("radio")).toHaveCount(2);
  await expect(dialog.getByRole("button", { name: "Verify and connect" })).toBeDisabled();
  await dialog.getByRole("radio").last().check();
  expect((await calls(page)).every((c) => c.action.op === "status")).toBe(true);
  await click("Verify and connect");
  await expect(first(page)).toBeVisible();
  expect((await calls(page)).filter((c) => c.action.op === "connect")).toHaveLength(1);
});

test("Connect verifies a single local key pair without an extra prompt", async ({ page }) => {
  const { dialog } = await setupTrust(page, "single");
  const panel = page.getByRole("region", { name: "SSH server management" });
  expect((await calls(page)).every((c) => c.action.op === "status")).toBe(true);
  await panel.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(first(page)).toBeVisible();
  await expect(dialog).toHaveCount(0);
  expect((await calls(page)).filter((c) => c.action.op === "connect")).toHaveLength(1);
});

test("SSH native tail reuses a checkpoint without token consent and rejects a partial selection", async ({ page }) => {
  await setupTrust(page, "single", "nativeTail");
  await page.getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Connect", exact: true }).click();
  await first(page).click();
  await page.getByRole("button", { name: "Manage turns" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("checkbox", { name: /Covered question/ }).check();
  const submit = dialog.getByRole("button", { name: "Back up and delete turns" });
  await expect(submit).toBeDisabled();
  await expect(dialog).toContainText("Native encrypted summaries cannot be transferred safely");
  await dialog.getByRole("checkbox", { name: /Last question/ }).check();
  await expect(dialog).toContainText("Reuse the last summary");
  await expect(dialog.getByRole("checkbox", { name: /Allow token use/ })).toHaveCount(0);
  await submit.click();
  await expect(dialog).toHaveCount(0);
  const writes = (await calls(page)).filter(c => c.action.op === "deleteTurns");
  expect(writes).toHaveLength(1);
  expect(writes[0].action.turns).toEqual([1, 2]);
  expect(writes[0].action.recompact).toBeUndefined();
});

test("SSH oversized turns become eligible only when the retained context fits", async ({ page }) => {
  await setupTrust(page, "single", "oversized");
  await page.getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Connect", exact: true }).click();
  await first(page).click();
  await page.getByRole("button", { name: "Manage turns" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("2 of 3 turns can be deleted individually");
  await dialog.getByRole("checkbox", { name: /Exceeds replay limit alone/ }).check();
  await expect(dialog).toContainText("Beyond the segmented replay limit");
  await dialog.getByRole("checkbox", { name: /Other/ }).check();
  await expect(dialog.getByRole("checkbox", { name: /Allow token use/ })).toBeVisible();
  expect((await calls(page)).filter(c => c.action.op === "deleteTurns")).toHaveLength(0);
});

test("SSH whole turns submit token consent only on explicit confirmation", async ({ page }) => {
  await setupTrust(page, "single", "covered");
  await page.getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Connect", exact: true }).click();
  await first(page).click();
  await page.getByRole("button", { name: "Manage turns" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("checkbox").first().check();
  const submit = dialog.getByRole("button", { name: "Confirm compaction, backup and deletion" });
  await expect(submit).toBeDisabled();
  await dialog.getByRole("checkbox", { name: /Allow token use/ }).check();
  expect((await calls(page)).filter(c => c.action.op === "deleteTurns")).toHaveLength(0);
  await submit.click();
  await expect(dialog).toHaveCount(0);
  const writes = (await calls(page)).filter(c => c.action.op === "deleteTurns");
  expect(writes).toHaveLength(1);
  expect(writes[0].action).toMatchObject({ digest: "a".repeat(64), turns: [0], recompact: true });
});

test("SSH whole turns only offer temporary archive for a held plain recording", async ({ page }) => {
  await setupTrust(page, "single", "held");
  await page.getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Connect", exact: true }).click();
  await first(page).click();
  await page.getByRole("button", { name: "Manage turns" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("1 of 2 turns selectable");
  await expect(dialog).toContainText("Unmatched tool calls or results in replay range");
  await expect(dialog.getByRole("checkbox").first()).toBeDisabled();
  await dialog.getByText("Empty prompt").click();
  const remove = dialog.getByRole("button", { name: "Temporarily archive, back up and delete turns" });
  await expect(remove).toBeEnabled();
  const writes = async () => (await calls(page)).filter(c => c.action.op === "deleteTurns");
  expect(await writes()).toHaveLength(0);
  await remove.click();
  await expect(dialog).toContainText("Archiving temporarily");
  await dialog.getByRole("button", { name: "Run in background" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(selector(page)).toBeDisabled();
  await releaseLate(page);
  await expect(page.getByText("Restoring conversation", { exact: true })).toBeVisible();
  await expect(page.getByText("Write and backup confirmed")).toHaveCount(0);
  await releaseLate(page);
  await expect(page.getByText("Write and backup confirmed")).toBeVisible();
  await expect(selector(page)).toBeEnabled();
  expect((await writes()).map(c => c.action)).toEqual([
    expect.objectContaining({ release: true, digest: "a".repeat(64), turns: [1] }),
  ]);
});

test("SSH whole turns explain file limits without enabling deletion", async ({ page }) => {
  await setupTrust(page, "single", "turnLimit");
  await page.getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Connect", exact: true }).click();
  await first(page).click();
  await page.getByRole("button", { name: "Manage turns" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("1073741825 bytes");
  await expect(dialog).toContainText("1 GiB");
  await expect(dialog.getByRole("button", { name: "Back up and delete turns" })).toBeDisabled();
  expect((await calls(page)).filter(c => c.action.op === "deleteTurns")).toHaveLength(0);
});

test("SSH whole turns never archive an occupied Zstd file", async ({ page }) => {
  await setupTrust(page, "single", "packed");
  await page.getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Connect", exact: true }).click();
  await page.getByRole("button", { name: "Zstd · Remote first" }).click();
  await page.getByRole("button", { name: "Manage turns" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByText("Empty prompt").click();
  await expect(dialog).toContainText("File in use.");
  await expect(dialog.getByRole("button", { name: "Back up and delete turns" })).toBeDisabled();
  await expect(dialog.getByText("Temporarily archive", { exact: false })).toHaveCount(0);
});

test("SSH whole turns show empty prompts, bind the digest and never write on cancel", async ({ page }) => {
  await setupTrust(page, "single");
  await page.getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Connect", exact: true }).click();
  await first(page).click();
  const manage = page.getByRole("button", { name: "Manage turns" });
  await manage.click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("checkbox").first()).toBeDisabled();
  await page.keyboard.press("Escape");
  expect((await calls(page)).filter(c => c.action.op === "deleteTurns")).toHaveLength(0);
  await manage.click();
  await dialog.getByText("Empty prompt").click();
  await dialog.getByRole("button", { name: "Back up and delete turns" }).click();
  await expect(dialog).toHaveCount(0);
  const writes = (await calls(page)).filter(c => c.action.op === "deleteTurns");
  expect(writes).toHaveLength(1);
  expect(writes[0].action).toMatchObject({ digest: "a".repeat(64), turns: [1] });
});

test("SSH spectrum highlights a folded reply and follows the message under the pointer", async ({ page }) => {
  await setupTrust(page, "single");
  await page.getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Connect", exact: true }).click();
  await first(page).click();
  const cells = page.getByTestId("dna-track").getByRole("button");
  await cells.nth(2).click();
  const current = page.locator("[data-index][data-spectrum-current]");
  await expect(current).toContainText("Remote reply last");
  await expect(cells.nth(2)).toHaveAttribute("aria-current", "location");
  await page.getByText("Remote message connection-1", { exact: true }).hover();
  await expect(cells.first()).toHaveAttribute("aria-current", "location");
  await expect(current).toContainText("Remote message connection-1");
  expect((await calls(page)).filter(c => ["edit", "deleteTurns"].includes(c.action.op))).toHaveLength(0);
});

test("SSH range clear in background keeps an unresolved write blocked after missing receipt", async ({ page }) => {
  await setupTrust(page, "single", "held");
  await page.getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Connect", exact: true }).click();
  await first(page).click();
  await dragSpectrum(page, 0, 2);
  await page.getByRole("button", { name: "Erase Selected" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Temporarily archive, back up and clear" }).click();
  await expect(dialog).toContainText("Verifying written data");
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(page.getByText("Verifying written data")).toBeVisible();
  await expect(page.getByText("Write and backup confirmed")).toHaveCount(0);
  await releaseLate(page);
  await expect(page.getByRole("button", { name: "Reviewed, resume writes" })).toBeVisible();
  expect((await calls(page)).filter(c => c.action.op === "edit")).toHaveLength(1);
});

test("SSH range clear verifies one batch, cancellation never writes", async ({ page }) => {
  await setupTrust(page, "single");
  const panel = page.getByRole("region", { name: "SSH server management" });
  await panel.getByRole("button", { name: "Connect", exact: true }).click();
  await first(page).click();
  await expect(page.getByText("Remote message connection-1", { exact: true })).toBeVisible();
  await dragSpectrum(page, 0, 2);
  const erase = page.getByRole("button", { name: "Erase Selected" });
  await page.getByRole("button", { name: "Export Range" }).click();
  await expect.poll(async () => (await mockCalls(page, "session_export_selection")).length).toBe(1);
  const exported = (await mockCalls(page, "session_export_selection"))[0].args;
  expect(exported.content).toContain("Remote reply last");
  await erase.click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Clear these 3 messages");
  await expect(dialog).toContainText("Remote reply last");
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  const edits = async () => (await calls(page)).filter((c) => c.action.op === "edit");
  expect(await edits()).toHaveLength(0);
  await erase.click();
  await dialog.getByRole("button", { name: "Back up and clear" }).click();
  await expect(dialog).toHaveCount(0);
  const writes = await edits();
  expect(writes).toHaveLength(1);
  expect(writes[0].action).toMatchObject({
    digest: "a".repeat(64), clear: true, text: "", old: "Remote message connection-1",
    additional: [["assistant", "Remote reply first"], ["assistant", "Remote reply last"]],
  });
});

test("a changed key during matching blocks the first connection", async ({ page }) => {
  const { dialog } = await setupTrust(page, "changed");
  const panel = page.getByRole("region", { name: "SSH server management" });
  await panel.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(dialog.getByRole("button", { name: "Match local public keys" })).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Verify and connect" })).toBeDisabled();
  expect((await calls(page)).every((c) => c.action.op === "status")).toBe(true);
});

test("Live SSH manages trust, searches pages and verifies edit and restore actions", async ({
  page,
}) => {
  const { dialog, click, live } = await setupTrust(page);
  await live.click();
  await click("Match local public keys");
  await dialog.getByRole("radio").first().check();
  await click("Verify and save trust");
  await click("Select connection target");
  await expect(lab(page)).toContainText("tester@alpha.invalid:2222");
  expect((await calls(page)).every((c) => c.action.op === "status")).toBe(true);
  await expect(lab(page).getByRole("button", { name: "Test connection" })).toHaveCount(0);
  await button(page, "Connect").click();
  await button(page, "Browse sessions").click();
  await expect(selector(page)).toHaveValue("ssh-live-demo-1");
  await expect(first(page)).toBeVisible();
  await expect(page.getByRole("button", { name: "Pause project discovery" })).toHaveCount(0);
  await expect(page.getByText("Beta", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Remote last", exact: true })).toBeVisible();
  expect((await calls(page)).filter((c) => c.action.op === "project")).toHaveLength(1);
  expect((await calls(page)).filter((c) => ["window", "detail"].includes(c.action.op))).toHaveLength(0);
  const untitled = page.getByLabel("Show untitled sessions (1)");
  const hidden = page.getByRole("button", { name: "Zstd · 019f5a65" });
  await expect(untitled).toHaveCount(0);
  await expect(hidden).toHaveCount(0);
  await expect(page.getByText("Unidentified project")).toHaveCount(0);
  const box = page.getByRole("searchbox", {
    name: "Search title, project or session ID",
  });
  await box.fill("last");
  await page.getByRole("button", { name: "Search all sessions" }).click();
  await expect(
    page.getByRole("button", { name: "Remote last", exact: true })
  ).toBeVisible();
  expect(
    (await calls(page)).filter((c) => c.action.op === "detail")
  ).toHaveLength(0);
  await box.fill("message connection-1");
  await page.getByLabel("Include message text (reads each session)").check();
  await page.getByRole("button", { name: "Search all sessions" }).click();
  await expect(first(page)).toBeVisible();
  expect((await calls(page)).filter((c) => c.action.op === "detail")).toHaveLength(2);
  await first(page).click();
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toBeVisible();
  await expect(page.getByText("Alpha", { exact: true }).first()).toBeVisible();
  const verify = page.getByRole("button", {
    name: "Verify and manage backups · Python 3",
  });
  await expect(verify).toHaveCount(0);
  const headerEdit = page.locator("header").getByRole("button", { name: "Restore backup", exact: true });
  const pencil = page.getByRole("button", { name: "Edit this message", exact: true }).first();
  const trash = page.getByRole("button", { name: "Clear this message", exact: true }).first();
  await expect(page.getByRole("button", {name: "Copy session ID"})).toBeVisible();
  await headerEdit.click();
  expect((await calls(page)).filter((c) => c.action.op === "inspect")).toHaveLength(1);
  const manage = page.getByRole("dialog", {
    name: "Remote messages and backups",
  });
  await expect(manage).toBeVisible();
  await expect(manage.getByRole("textbox")).toHaveCount(0);
  await expect(manage.getByText("SHA-256 ·", {exact:false})).not.toBeVisible();
  await manage.getByRole("button", { name: "Close", exact: true }).last().click();
  const editor = page.locator("textarea");
  await page.getByRole("button", { name: "Show GPT reply" }).first().click();
  await page.getByText("Remote reply last", {exact:true}).dblclick();
  await expect(editor).toHaveValue("Remote reply last");
  await page.getByRole("button", {name:"Cancel",exact:true}).click();
  await pencil.click();
  await expect(editor).toHaveValue("Remote message connection-1");
  await expect(manage).toHaveCount(0);
  await editor.press("Escape");
  await expect(editor).toHaveCount(0);
  expect((await calls(page)).filter((c) => c.action.op === "inspect")).toHaveLength(1);
  await page.getByText("Remote message connection-1", {exact:true}).dblclick();
  const save = page.getByRole("button", { name: "Save Changes" });
  const release = page.getByRole("button", { name: "Temporarily archive and save" });
  await expect(release).toBeDisabled();
  await editor.fill("retained while occupied");
  await expect(page.getByText("File in use.", { exact: false })).toBeVisible();
  await expect(release).toBeEnabled();
  await editor.press("Control+s");
  await page.getByRole("button", { name: "Check availability again" }).click();
  await expect(page.getByText("Recent change. Retry", { exact: false })).toBeVisible();
  await expect(save).toBeEnabled();
  await expect(editor).toHaveValue("retained while occupied");
  expect((await calls(page)).filter((c) => c.action.op === "edit")).toHaveLength(0);
  await editor.fill("长".repeat(6000));
  await expect(save).toBeDisabled();
  await editor.fill("changed synthetic text");
  await save.click();
  await expect(
    page.getByText("Codex database busy, unsupported or inconsistent.")
  ).toBeVisible();
  await expect(editor).toHaveValue("changed synthetic text");
  await save.click();
  await expect(page.getByText("The session directory is writable by the group")).toBeVisible();
  await expect(editor).toHaveValue("changed synthetic text");
  await expect(release).toBeEnabled();
  const latestProbe = async () =>
    (await calls(page)).filter((c) => c.action.op === "probe").at(-1)?.action;
  expect(await latestProbe()).toMatchObject({ editing: true });
  expect(await latestProbe()).not.toHaveProperty("lastEdit");
  const saveStart = (await calls(page)).length;
  await release.click();
  await expect(page.getByText("Wait for server confirmation.", { exact: false })).toBeVisible();
  await editor.press("Control+s");
  await releaseLate(page);

  await expect(page.getByText("changed synthetic text", {exact:true})).toBeVisible();
  await expect(page.getByText("Remote file and backup verified")).toHaveCount(0);
  await expect(page.getByText("Context was compacted after this message.")).toHaveCount(0);
  await expect(editor).toHaveCount(0);
  await expect(manage).toHaveCount(0);
  const writes = (await calls(page)).filter((c) => c.action.op === "edit");
  expect(writes).toHaveLength(3);
  const saveOps = (await calls(page)).slice(saveStart).map(call=>call.action.op);
  expect(saveOps.filter(op=>["connect","disconnect","refresh","refreshTitles","page","inspect","edit"].includes(op))).toEqual(["edit"]);
  expect(saveOps.some(op=>op==="detail" || op==="window")).toBe(true);
  expect(writes[0].action).not.toHaveProperty("release");
  expect(writes[1].action).not.toHaveProperty("release");
  expect(writes[2].action).toHaveProperty("release", true);
  expect(writes[2].action).not.toHaveProperty("digest");
  expect(writes[2].action).toMatchObject({
    role: "user",
    old: "Remote message connection-1",
    text: "changed synthetic text",
  });
  await headerEdit.click();
  await expect(manage).toBeVisible();
  await expect(manage).not.toContainText("Matches the last write.");
  await expect(manage.locator("option").last()).toContainText("Backup 1 · ");
  await expect(manage).not.toContainText("a".repeat(16));
  await manage.getByRole("combobox").first().selectOption("a".repeat(64));
  await manage.getByRole("button", { name: "Back up and restore" }).click();
  expect(await latestProbe()).toMatchObject({ editing: false });
  await expect(manage).toHaveCount(0);
  expect(
    (await calls(page)).filter((c) => c.action.op === "restore")
  ).toHaveLength(1);
  await first(page).click();
  await pencil.click();
  await editor.fill("lost response");
  await expect(save).toBeEnabled();
  await editor.press("Control+s");
  await expect(page.getByText("Write outcome unknown.")).toBeVisible();
  await expect(save).toBeDisabled();
  await editor.press("Control+s");
  await editor.press("Escape");
  await first(page).click();
  await headerEdit.click();
  await expect(manage.getByText("Write outcome unknown.")).toBeVisible();
  expect((await calls(page)).filter((c) => c.action.op === "edit")).toHaveLength(4);
  await manage.getByRole("button", { name: "Close", exact: true }).last().click();
  const acknowledge = page.getByRole("button", { name: "Reviewed, resume writes" });
  await expect(acknowledge).toBeVisible();
  const marker = await page.evaluate(() => localStorage.getItem("mf-write-v1:ssh-live-demo-1"));
  expect(Object.keys(JSON.parse(marker ?? "{}")).sort()).toEqual(["at", "id", "release"]);
  await trash.click();
  await manage.getByRole("button", { name: "Back up and clear" }).click();
  await expect(manage.getByText("Previous write needs review.", { exact: false })).toBeVisible();
  expect((await calls(page)).filter((c) => c.action.op === "edit")).toHaveLength(4);
  await manage.getByRole("button", { name: "Close", exact: true }).last().click();
  await acknowledge.click();
  await first(page).click();
  await expect(acknowledge).toHaveCount(0);
  await trash.click();
  await expect(manage.getByText("Clear this message text only.")).toBeVisible();
  expect((await calls(page)).filter((c) => c.action.op === "edit")).toHaveLength(4);
  await manage.getByRole("button", { name: "Back up and clear" }).click();
  await expect(manage.getByText("Invalid record on line 2545. No messages were changed.")).toBeVisible();
  const lastEdit = async () => (await calls(page)).filter((c) => c.action.op === "edit").at(-1)?.action;
  expect(await latestProbe()).toMatchObject({ editing: true });
  expect(await lastEdit()).not.toHaveProperty("lastEdit");
  expect(await lastEdit()).not.toHaveProperty("release");
  const closeReview = manage.getByRole("button", { name: "Close", exact: true }).last();
  await closeReview.click();
  await first(page).click();
  await headerEdit.click();
  await expect(manage.getByText("File in use.", { exact: false })).toBeVisible();
  await manage.getByRole("combobox").first().selectOption("a".repeat(64));
  await expect(manage.getByRole("button", { name: "Back up and restore" })).toBeDisabled();
  await closeReview.click();
  await trash.click();
  await expect(manage.getByText("Close this Codex session first.", { exact: false })).toHaveCount(0);
  const releaseClear = manage.getByRole("button", { name: "Temporarily archive, back up and clear" });
  await releaseClear.click();
  await expect(manage.getByText("Wait for server confirmation.", { exact: false })).toBeVisible();
  await expect(releaseClear).toBeDisabled();
  expect(await lastEdit()).toMatchObject({
    clear: true, release: true, digest: "b".repeat(64), text: "", old: "Remote message connection-1",
  });
  await manage.getByRole("button", { name: "Close", exact: true }).click();
  await expect(manage).toHaveCount(0);
  await expect(page.getByText("Backing up recording", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Disconnect", exact: true })).toBeDisabled();
  await expect(headerEdit).toBeDisabled();
  await releaseLate(page);
  await expect(page.getByText("Write and backup confirmed")).toBeVisible();
  await expect.poll(() => page.evaluate(() => localStorage.getItem("mf-write-v1:ssh-live-demo-1"))).toBeNull();
  await page.getByRole("button", { name: "Disconnect", exact: true }).click();
  await expect(selector(page)).toHaveValue("local");
  await page
    .getByRole("button", { name: "Settings", exact: true })
    .first()
    .click();
  await live.click();
  await dialog.getByText("Advanced settings").click();
  await click("Revoke trust");
  await expect(dialog.getByRole("button", { name: "Match local public keys" })).toBeVisible();
  await expect(
    selector(page).locator('option[value="ssh-live-demo-1"]')
  ).toHaveCount(0);
});

test("remote Codex timestamps only the user above grouped replies", async ({ page }) => {
  await prepare(page, "replies");
  await browse(page);
  await first(page).click();
  const timeline = page.locator("[data-remote-timeline]").first();
  const toggle = timeline.getByRole("button", { name: /Show GPT reply/ });
  await expect(toggle).toBeVisible();
  await expect(timeline.locator("time")).toHaveAttribute("datetime", "2026-01-01T00:00:00.000Z");
  await expect(timeline.getByText(/Remote reply/)).toHaveCount(0);
  await toggle.click();
  await expect(timeline.getByText("Remote reply first")).toHaveCount(0);
  await expect(timeline.getByText("Remote reply last")).toBeVisible();
  await timeline.getByRole("button", {name:/Execution details/}).click();
  await expect(timeline.getByText("Remote reply first")).toBeVisible();
  await expect(timeline.getByText("Remote reply last")).toBeVisible();
  await expect(timeline.locator("time")).toHaveCount(1);
});

test("SSH spectrum opens both layers for a progress edit", async ({ page }) => {
  await setupTrust(page, "single");
  await page
    .getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Connect", exact: true })
    .click();
  await first(page).click();
  const step = page.getByText("Remote reply first", { exact: true });
  await expect(step).toHaveCount(0);
  await page.getByTestId("dna-track").getByRole("button").nth(1).click();
  await expect(
    page.locator("[data-index][data-spectrum-current]")
  ).toContainText("Remote reply first");
  await step.dblclick();
  await expect(page.locator("textarea")).toHaveValue("Remote reply first");
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(
    page.getByText("Remote reply last", { exact: true })
  ).toBeVisible();
  expect(
    (await calls(page)).filter((c) => c.action.op === "edit")
  ).toHaveLength(0);
});

test("remote timeline opens at tail, preserves position on prepend and supports both edges", async ({
  page,
}) => {
  await prepare(page, "windows");
  await browse(page);
  await first(page).click();
  const message = (n: number) =>
    page.getByText("Record #".concat(String(n)), { exact: true }).first();
  await expect(message(71)).toBeInViewport();
  const scroll = page.locator("[data-remote-timeline]").first();
  await scroll.evaluate((el) => {
    el.scrollTop = 0;
  });
  await expect(page.getByText("48 loaded · All loaded")).toBeVisible();
  await expect(message(48)).toBeInViewport();
  await scroll.evaluate((el) => {
    el.scrollTop = 0;
  });
  await expect(message(0)).toBeInViewport();
  const requests = (await calls(page)).filter(
    (c) => c.action.op === "window"
  ).length;
  await page.getByRole("button", { name: "Jump to latest" }).click();
  await expect(message(71)).toBeInViewport();
  await page.getByRole("button", { name: "Jump to first" }).click();
  await expect(message(0)).toBeInViewport();
  expect(
    (await calls(page)).filter((c) => c.action.op === "window")
  ).toHaveLength(requests);
  await page
    .getByRole("combobox", { name: "Open at", exact: true })
    .selectOption("earliest");
  await expect(
    page.getByText("24 loaded · Scroll down for more")
  ).toBeVisible();
  await expect(message(0)).toBeInViewport();
  await scroll.evaluate((el) => {
    el.scrollTop = el.scrollHeight;
  });
  await expect(page.getByText("48 loaded · All loaded")).toBeVisible();
  await scroll.evaluate((el) => {
    el.scrollTop = el.scrollHeight;
  });
  await expect(message(71)).toBeInViewport();
  expect(
    await page.evaluate(() => localStorage.getItem("ssh-lab-reading-edge"))
  ).toBe("earliest");
});

test("live SSH Zstd single edit binds inspected digest and refuses archive", async ({ page }) => {
  await setupTrust(page, "single", "packed");
  await page.getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Connect", exact: true }).click();
  await page.getByRole("button", { name: "Zstd · Remote first" }).click();
  await page.getByText("Record #69", { exact: true }).first().dblclick();
  await page.locator("textarea").fill("single replacement");
  const save = page.getByRole("button", { name: "Save Changes" });
  await expect(save).toBeDisabled();
  await expect(page.getByRole("button", { name: "Temporarily archive and save" })).toHaveCount(0);
  await page.getByRole("button", { name: "Check availability again" }).click();
  await save.click();
  await expect(page.getByText("single replacement", { exact: true }).first()).toBeVisible();
  const edits = (await calls(page)).filter(c => c.action.op === "edit");
  expect(edits).toHaveLength(1);
  expect(edits[0].action).toMatchObject({ digest: "a".repeat(64), old: "Record #69", text: "single replacement" });
  expect(edits[0].action.release).toBeFalsy();
});

test("live SSH Zstd verifies, clears a range and restores it without archive", async ({ page }) => {
  await setupTrust(page, "single", "packed");
  await page.getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Connect", exact: true }).click();
  await page.getByRole("button", { name: "Zstd · Remote first" }).click();
  const question = page.getByText("Record #69", { exact: true }).first();
  await expect(question).toBeVisible();
  await expect(page.getByRole("button", { name: "Edit this message", exact: true }).first()).toBeAttached();
  await expect(page.getByText("Zstd · Verify before writing")).toBeVisible();
  await dragSpectrum(page, 21, 23);
  const erase = page.getByRole("button", { name: "Erase Selected" });
  await erase.click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("Zstd sessions");
  await expect(dialog).toContainText("File in use.");
  await expect(dialog.getByRole("button", { name: "Back up and clear" })).toBeDisabled();
  await expect(dialog.getByText("Temporarily archive", { exact: false })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await erase.click();
  await expect(dialog).toContainText("Record #71");
  await dialog.getByRole("button", { name: "Back up and clear" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByText("Record #68", { exact: true }).first()).toBeVisible();
  await expect(question).toHaveCount(0);
  const edits = (await calls(page)).filter((c) => c.action.op === "edit");
  expect(edits).toHaveLength(1);
  expect(edits[0].action).toMatchObject({
    digest: "a".repeat(64), clear: true, text: "", old: "Record #69",
    additional: [["user", "Record #70"], ["user", "Record #71"]],
  });
  expect(edits[0].action).not.toHaveProperty("release");
  await page.locator("header").getByRole("button", { name: "Restore backup", exact: true }).click();
  await dialog.getByRole("combobox").selectOption("a".repeat(64));
  await dialog.getByRole("button", { name: "Back up and restore" }).click();
  await expect(question).toBeVisible();
  const restored = (await calls(page)).filter((c) => c.action.op === "restore");
  expect(restored).toHaveLength(1);
  expect(restored[0].action).toMatchObject({ digest: "b".repeat(64), backup: "a".repeat(64) });
});

test("compressed timeline locates the last message by streaming forward", async ({
  page,
}) => {
  await prepare(page, "packed");
  await button(page, "Connect").click();
  await button(page, "Browse sessions").click();
  await page.getByRole("button", { name: "Zstd · Remote first" }).click();
  await expect(
    page.getByText("Record #71", { exact: true }).first()
  ).toBeInViewport();
  const reads = (await calls(page)).filter((c) => c.action.op === "window");
  expect(reads.map((c) => c.action)).toMatchObject(
    [0, 1, 2].map((n) => ({ page: n, reverse: false }))
  );
  await page
    .locator("[data-remote-timeline]")
    .first()
    .evaluate((el) => {
      el.scrollTop = 0;
    });
  await expect(page.getByText("48 loaded · All loaded")).toBeVisible();
});

test("trusted SSH shortcuts disconnect before switching hosts and survive returning local", async ({
  page,
}) => {
  await prepare(page);
  await page.evaluate(() => {
    const mock = (
      window as unknown as {
        __mock: {
          hosts: Map<string, { handlers: Record<string, () => unknown> }>;
        };
      }
    ).__mock;
    const local = mock.hosts.get("local");
    if (!local) {
      throw new Error("missing mock");
    }
    local.handlers.ssh_direct_profiles = () =>
      [1, 2, 3].map((n) => ({
        id: "ssh-direct-demo-".concat(String(n)),
        revision: 1,
        savedTrust: n !== 3,
        label: "Office ".concat(String(n)),
        host: "example.invalid",
        port: 22,
        user: "tester",
        codexHome: null,
        authentication: "agent",
        cache: "strict",
      }));
  });
  await page
    .getByRole("region", { name: "SSH server management" })
    .getByRole("button", { name: "Refresh profiles", exact: true })
    .click();
  const menu = selector(page);
  await expect(menu.locator('option[value="ssh-live-demo-1"]')).toHaveCount(1);
  await expect(menu.locator('option[value="ssh-live-demo-3"]')).toHaveCount(0);
  await expect(menu.locator("option")).toHaveText([
    "Local", "SSH · Office 1", "SSH · Office 2", "Manage remote servers…", "Mock server A",
  ]);
  expect((await calls(page)).every((c) => c.action.op === "status")).toBe(true);
  const card = page.getByRole("article", { name: "Office 1" });
  await expect(card.getByText("Verified", { exact: true })).toBeVisible();
  await card.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(menu).toHaveValue("ssh-live-demo-1");
  await expect(first(page)).toBeVisible();
  await first(page).click();
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toBeVisible();
  await menu.selectOption("ssh-live-demo-2");
  await expect(menu).toHaveValue("ssh-live-demo-2");
  await expect(
    page.getByText("Remote message connection-1", { exact: true })
  ).toHaveCount(0);
  await expect(first(page)).toBeVisible();
  const retry = page.getByRole("button", { name: "Retry unidentified projects" });
  await expect(retry).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Zstd · Remote last" })).toBeVisible();
  await expect.poll(async () => (await calls(page)).filter((c) =>
    c.sourceId === "ssh-live-demo-2" && c.action.op === "project"
  ).length).toBe(1);
  await page.getByRole("button", {name:"Refresh", exact:true}).first().click();
  await expect(page.getByText("Beta", { exact: true })).toBeVisible();
  await expect(retry).toHaveCount(0);
  await menu.selectOption("local");
  await expect(menu).toHaveValue("local");
  await expect(menu).toBeEnabled();
  await expect(menu.locator('option[value="ssh-live-demo-2"]')).toHaveCount(1);
  const controls = (await calls(page)).filter((c) =>
    ["connect", "disconnect"].includes(c.action.op)
  );
  expect(controls.map((c) => [c.sourceId, c.action.op])).toEqual([
    ["ssh-live-demo-1", "connect"],
    ["ssh-live-demo-1", "disconnect"],
    ["ssh-live-demo-2", "connect"],
    ["ssh-live-demo-2", "disconnect"],
  ]);
  await menu.selectOption("ssh-live-demo-1");
  await expect(menu).toHaveValue("ssh-live-demo-1");
  await expect(first(page)).toBeVisible();
  await menu.selectOption("mock-a");
  await expect(menu).toHaveValue("mock-a");
  await expect(menu).toBeEnabled();
  expect(
    (await calls(page)).filter((c) => c.action.op === "disconnect")
  ).toHaveLength(3);
});

test("interrupted archive survives restart without replaying a write", async ({ page }) => {
  await prepare(page);
  await page.evaluate(() => {
    localStorage.setItem("mf-write-v1:ssh-live-demo-1", JSON.stringify({
      id: "019f5a65-18c9-7bfc-aefa-000000000000", release: true, at: Date.now(),
    }));
  });
  await page.reload();
  await page.getByRole("button", { name: "Import SSH config" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Load example" }).click();
  await dialog.getByRole("combobox").selectOption("demo-a");
  await dialog.getByRole("button", { name: "Save snapshot" }).click();
  await expect(page.getByText("If missing, check the Codex archive.", { exact: false })).toBeVisible();
  await page.getByRole("button", { name: "Reviewed, resume writes" }).click();
  expect(await page.evaluate(() => localStorage.getItem("mf-write-v1:ssh-live-demo-1"))).toBeNull();
  for (const call of await mockCalls(page, "ssh_lab_remote")) {
    expect(call.args.request).toMatchObject({ action: { op: "status" } });
  }
});
