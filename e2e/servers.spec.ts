import { expect, type Locator, type Page, test } from "@playwright/test";
import {
  buildSeed,
  installMockBackend,
  mockCalls,
  setMockFlag,
} from "./mock-backend";

const button = (scope: Page | Locator, name: string) =>
  scope.getByRole("button", { name, exact: true });
const row = (page: Page, name = "Garden") =>
  page.getByRole("article", { name, exact: true });
const selector = (page: Page) =>
  page.getByRole("combobox", { name: "Data source" });
const editor = (page: Page) => page.getByRole("dialog");
const scenario = (profile: Locator) =>
  profile.getByRole("combobox", { name: "Simulation scenario" });

async function open(page: Page, locale = "en", sshLab = false) {
  const seed = buildSeed();
  seed.snapshot.isolated = true;
  seed.snapshot.sshLab = sshLab;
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
    locale,
    visiblePlatforms: ["codex"],
    navigationItems: ["codex"],
  });
  await installMockBackend(page, seed);
  await page.goto("/settings");
}

async function add(page: Page, name = "Garden", alias = "lab-a") {
  await button(page, "Add server").or(button(page, "Add simulated server")).click();
  await editor(page).getByLabel("Display name").fill(name);
  await editor(page).getByLabel("SSH alias").fill(alias);
  await button(editor(page), "Save profile").click();
  await expect(row(page, name)).toBeVisible();
}

test("offline profile editor validates input, reports duplicate profiles and confirms deletion", async ({
  page,
}) => {
  await open(page);
  await expect(page.getByText("Offline simulation")).toBeVisible();
  await expect(button(page, "Add SSH server")).toHaveCount(0);
  await expect(button(page, "Import SSH config")).toHaveCount(0);
  expect(await mockCalls(page, "ssh_direct_profiles")).toHaveLength(0);
  await button(page, "Add server").click();
  const dialog = editor(page);
  await dialog.getByLabel("Display name").fill("Garden");
  await dialog.getByLabel("SSH alias").fill("-invalid");
  await button(dialog, "Save profile").click();
  await expect(dialog.getByRole("alert")).toContainText("letter or digit");
  await dialog.getByLabel("SSH alias").fill("lab-a");
  await dialog.getByLabel("Codex directory").fill("/tmp/../invalid");
  await button(dialog, "Save profile").click();
  await expect(dialog.getByRole("alert")).toContainText("absolute Linux path");
  expect(await mockCalls(page, "ssh_profile_create")).toHaveLength(0);
  await dialog.getByLabel("Codex directory").fill("/data/开发/.codex");
  await button(dialog, "Save profile").click();
  await expect(row(page)).toContainText("/data/开发/.codex");
  await button(page, "Add server").click();
  await dialog.getByLabel("Display name").fill("Garden");
  await dialog.getByLabel("SSH alias").fill("lab-b");
  await button(dialog, "Save profile").click();
  await expect(dialog.getByRole("alert")).toContainText("already in use");
  await button(dialog, "Cancel").click();
  await button(row(page), "Delete").click();
  await button(dialog, "Cancel").click();
  expect(await mockCalls(page, "ssh_profile_delete")).toHaveLength(0);
  await button(row(page), "Delete").click();
  await button(dialog, "Delete").click();
  await expect(page.getByText("No servers yet")).toBeVisible();
  await expect(
    selector(page).locator('option[value="ssh-demo-1"]')
  ).toHaveCount(0);
});

test("simulated authentication, timeout, retry, interruption and disconnect are distinct", async ({
  page,
}) => {
  await open(page);
  await add(page);
  const card = row(page);
  await button(card, "Test connection").click();
  await expect(card.getByRole("status")).toContainText("Simulation passed");
  await expect(
    selector(page).locator('option[value="ssh-demo-1"]')
  ).toBeDisabled();
  await scenario(card).selectOption("authentication");
  await button(card, "Connect").click();
  await expect(card.getByRole("alert")).toContainText("authentication failure");
  await scenario(card).selectOption("timeout");
  await button(card, "Retry").click();
  await expect(card.getByRole("alert")).toContainText("timeout");
  await scenario(card).selectOption("success");
  await button(card, "Retry").click();
  await expect(card.getByRole("status")).toContainText("Simulating connection");
  await expect(button(card, "Browse sessions")).toBeEnabled();
  await scenario(card).selectOption("interrupted");
  await button(card, "Simulate network loss").click();
  await expect(card.getByRole("alert")).toContainText("connection lost");
  await expect(button(card, "Connect")).toBeVisible();
  await scenario(card).selectOption("success");
  await button(card, "Retry").click();
  await button(card, "Disconnect").click();
  await expect(button(card, "Connect")).toBeVisible();
  const calls = (await mockCalls(page)).filter((c) => c.cmd.startsWith("ssh_"));
  expect(
    calls.every((c) =>
      ["ssh_profile_list", "ssh_profile_create", "ssh_lab_control"].includes(
        c.cmd
      )
    )
  ).toBe(true);
});

test("two simulated servers browse isolated read-only data and revoke the active binding", async ({
  page,
}) => {
  await open(page);
  await add(page);
  await add(page, "Library", "lab-b");
  await button(row(page), "Connect").click();
  await button(row(page, "Library"), "Connect").click();
  await expect(button(row(page, "Library"), "Browse sessions")).toBeVisible();
  await button(row(page), "Browse sessions").click();
  await expect(selector(page)).toHaveValue("ssh-demo-1");
  await expect(selector(page)).toHaveAttribute(
    "title",
    "Demo · Garden · Connected · Read-only"
  );
  await expect(page.getByText("Loading simulated sessions…")).toBeVisible();
  const first = page
    .locator('[data-session-row-key="codex::codex-0"] > div')
    .first();
  await first.click();
  await expect(page.getByText("Reading simulated session…")).toBeVisible();
  const message = page.getByText("Simulation ssh-demo-1", { exact: true });
  await message.dblclick();
  await expect(page.locator("textarea")).toHaveCount(0);
  await selector(page).selectOption("ssh-demo-2");
  await first.click();
  await expect(
    page.getByText("Simulation ssh-demo-2", { exact: true })
  ).toBeVisible();
  await expect(message).toHaveCount(0);
  await selector(page).selectOption("manage-servers");
  await button(row(page, "Library"), "Edit").click();
  await editor(page).getByLabel("Display name").fill("Books");
  await button(editor(page), "Save profile").click();
  await expect(row(page, "Books")).toContainText("Active source");
  await button(row(page, "Books"), "Edit").click();
  await editor(page).getByLabel("SSH alias").fill("lab-c");
  await expect(editor(page)).toContainText("new source ID");
  await button(editor(page), "Save profile").click();
  await expect(selector(page)).toHaveValue("local");
  await expect(row(page, "Books")).toContainText("Disconnected");
  await expect(
    selector(page).locator('option[value="ssh-demo-2"]')
  ).toHaveCount(0);
  await expect(button(row(page), "Browse sessions")).toBeEnabled();
  expect(await mockCalls(page, "session_edit_message")).toHaveLength(0);
});

test("a failed detail read can be retried and disconnect clears the active workspace", async ({
  page,
}) => {
  await open(page);
  await add(page);
  await button(row(page), "Connect").click();
  await button(row(page), "Browse sessions").click();
  await setMockFlag(page, "failNextRead", true, "ssh-demo-1");
  await page
    .locator('[data-session-row-key="codex::codex-0"] > div')
    .first()
    .click();
  await expect(
    page.getByText("Simulated session failed to load")
  ).toBeVisible();
  await button(page, "Retry").click();
  await expect(
    page.getByText("Simulation ssh-demo-1", { exact: true })
  ).toBeVisible();
  await expect(page.getByText("Simulated session failed to load")).toHaveCount(
    0
  );
  await selector(page).selectOption("manage-servers");
  await button(row(page), "Disconnect").click();
  await expect(selector(page)).toHaveValue("local");
  await expect(
    selector(page).locator('option[value="ssh-demo-1"]')
  ).toBeDisabled();
  await button(row(page), "Connect").click();
  await button(row(page), "Browse sessions").click();
  await expect(
    page.locator('[data-session-row-key="codex::codex-0"]').first()
  ).toBeVisible();
  await expect(
    page.getByText("Simulation ssh-demo-1", { exact: true })
  ).toHaveCount(0);
  await selector(page).selectOption("manage-servers");
  await button(row(page), "Delete").click();
  await button(editor(page), "Delete").click();
  await expect(selector(page)).toHaveValue("local");
  await expect(page.getByText("No servers yet")).toBeVisible();
});

test("Chinese settings label the simulation clearly at narrow widths", async ({
  page,
}) => {
  await page.setViewportSize({ width: 800, height: 740 });
  await open(page, "zh-CN");
  await button(page, "添加服务器").click();
  await editor(page).getByLabel("显示名称").fill("开发服务器 A");
  await editor(page).getByLabel("SSH 别名").fill("lab-a");
  await button(editor(page), "保存配置").click();
  const card = row(page, "开发服务器 A");
  await button(card, "连接").click();
  await expect(button(card, "浏览会话")).toBeVisible();
  await expect(page.getByText("离线模拟")).toBeVisible();
  expect(await card.evaluate((e) => e.scrollWidth <= e.clientWidth)).toBe(true);
});

test("Unified Dev identifies the offline profile and keeps all operations simulated", async ({
  page,
}) => {
  await open(page, "en", true);
  await expect(
    page.getByRole("banner").getByText("SSH · Offline")
  ).toBeVisible();
  await expect(
    page.getByText("Real SSH connections are disabled.", { exact: false })
  ).toBeVisible();
  const dedicated = page.getByRole("region", { name: "SSH lab server" });
  await expect(button(dedicated, "Connect")).toBeDisabled();
  await expect(button(dedicated, "Test connection")).toBeDisabled();
  await expect(page.getByText("DEV · Test data")).toHaveCount(0);
  await add(page);
  await button(row(page), "Connect").click();
  await button(row(page), "Browse sessions").click();
  await expect(selector(page)).toHaveValue("ssh-demo-1");
  await expect(
    page.getByRole("banner").getByText("SSH · Offline")
  ).toBeVisible();
  const calls = await mockCalls(page);
  expect(calls.some((c) => c.cmd === "ssh_lab_control")).toBe(true);
  for (const call of calls.filter((c) => c.cmd === "ssh_direct_profiles")) {
    expect(call.args.request).toEqual({ op: "list" });
  }
  const controls = calls.filter((c) => c.cmd === "ssh_lab_remote");
  expect(controls.length).toBeGreaterThan(0);
  for (const entry of controls) {
    expect(entry.args.request).toEqual({
      version: 1,
      sourceId: "ssh-lab-a",
      action: { op: "status" },
    });
  }
  expect(
    calls.filter(
      (c) =>
        c.cmd === "check_update" ||
        (c.cmd.startsWith("ssh_") &&
          !c.cmd.startsWith("ssh_profile_") &&
          c.cmd !== "ssh_lab_control" &&
          c.cmd !== "ssh_lab_remote" &&
          c.cmd !== "ssh_direct_profiles")
    )
  ).toHaveLength(0);
});

test("Chinese SSH badge stays visible in a narrow window", async ({
  page,
}) => {
  await page.setViewportSize({ width: 720, height: 620 });
  await open(page, "zh-CN", true);
  const banner = page.getByRole("banner");
  await expect(banner.getByText("SSH · 离线")).toBeVisible();
  await expect(
    page.getByText("不读取个人 SSH 配置", { exact: false })
  ).toBeVisible();
  expect(await banner.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(
    true
  );
});

test("release settings never expose or query the lab", async ({ page }) => {
  await installMockBackend(page, buildSeed());
  await page.goto("/settings");
  await expect(
    page.getByRole("heading", { name: "Settings" }).first()
  ).toBeVisible();
  await expect(button(page, "Add server")).toHaveCount(0);
  await expect(button(page, "Import SSH config")).toHaveCount(0);
  expect(
    (await mockCalls(page)).filter((c) => c.cmd.startsWith("ssh_"))
  ).toHaveLength(0);
});

test("manual profiles stay unverified and separate from simulated and connected sources", async ({
  page,
}) => {
  await open(page, "en", true);
  const panel = page.getByRole("region", { name: "SSH server management" });
  const dialog = editor(page);
  const save = button(dialog, "Save profile");
  await button(panel, "Add SSH server").click();
  await expect(
    dialog.locator('input[type="password"],input[type="file"]')
  ).toHaveCount(0);
  await expect(dialog.getByLabel("Authentication preference")).toHaveValue(
    "agent"
  );
  await dialog.getByText("Advanced settings").click();
  await expect(dialog.getByLabel("Cache preference")).toHaveValue("strict");
  await dialog.getByLabel("Display name").fill("Orchard");
  await dialog.getByLabel("Login user").fill("tester");
  const host = dialog.getByLabel("Hostname or IP address");
  await host.fill("demo.invalid:22");
  await save.click();
  await expect(dialog.getByRole("alert")).toContainText("hostname");
  await host.fill("2001:db8::1");
  await dialog.getByLabel("Port").fill("65536");
  await save.click();
  await expect(dialog.getByRole("alert")).toContainText("65535");
  await dialog.getByLabel("Port").fill("2222");
  await dialog.getByLabel("Codex directory").fill("/data/../x");
  await save.click();
  await expect(dialog.getByRole("alert")).toContainText("absolute Linux path");
  for (const call of await mockCalls(page, "ssh_direct_profiles")) {
    expect(call.args.request).toEqual({ op: "list" });
  }
  await dialog.getByLabel("Codex directory").fill("/data/demo");
  await dialog.getByLabel("Cache preference").selectOption("memory");
  await expect(
    dialog.getByRole("region", { name: "Direct preview" })
  ).toContainText("tester@[2001:db8::1]:2222");
  await save.click();
  const card = row(page, "Orchard");
  await expect(card).toContainText("Unverified");
  await expect(card).not.toContainText("Memory only");
  await expect(button(card, "Connect")).toBeDisabled();
  await expect(button(panel, "Test connection")).toHaveCount(0);
  await button(card, "Edit").click();
  await dialog.getByLabel("Authentication preference").selectOption("keyFile");
  await save.click();
  await expect(card).toContainText("Key file");
  await button(panel, "Refresh profiles").click();
  await expect(
    selector(page).locator('option[value^="ssh-direct-"]')
  ).toHaveCount(0);
  await button(card, "Delete").click();
  await button(dialog, "Cancel").click();
  await expect(card).toBeVisible();
  await button(card, "Delete").click();
  await button(dialog, "Delete").click();
  await expect(panel).toContainText("No SSH servers yet.");
  const calls = await mockCalls(page);
  expect(
    calls
      .filter((c) => c.cmd === "ssh_direct_profiles")
      .slice(-4)
      .map((c) => c.args.request)
  ).toEqual([
    expect.objectContaining({ op: "create" }),
    expect.objectContaining({ op: "update", revision: 1 }),
    { op: "list" },
    expect.objectContaining({ op: "delete", revision: 2 }),
  ]);
  for (const c of calls.filter((c) => c.cmd === "ssh_lab_remote")) {
    expect(c.args.request).toMatchObject({ action: { op: "status" } });
  }
});

test("真实配置重复时保留表单并显示中文错误", async ({ page }) => {
  await open(page, "zh-CN", true);
  const dialog = editor(page);
  async function submit(host: string) {
    await button(page, "添加服务器").click();
    await dialog.getByLabel("显示名称").fill("果园");
    await dialog.getByLabel("主机名或 IP 地址").fill(host);
    await dialog.getByLabel("登录用户名").fill("demo");
    await button(dialog, "保存配置").click();
  }
  await submit("first.invalid");
  await expect(row(page, "果园")).toContainText("未验证");
  await expect(button(row(page, "果园"), "连接")).toBeVisible();
  await expect(button(row(page, "果园"), "连接设置")).toBeVisible();
  await expect(button(row(page, "果园"), "验证主机指纹")).toBeVisible();
  await submit("second.invalid");
  await expect(dialog.getByRole("alert")).toContainText("已存在");
  await expect(dialog.getByLabel("主机名或 IP 地址")).toHaveValue(
    "second.invalid"
  );
  await button(dialog, "取消").click();
  await expect(row(page, "果园")).toContainText("first.invalid");
});

test("import previews only the selected alias and sends a restricted snapshot", async ({
  page,
}) => {
  await open(page, "en", true);
  const dialog = editor(page);
  await button(page, "Import SSH config").click();
  await button(dialog, "Load example").click();
  const save = button(dialog, "Save snapshot");
  await expect(save).toBeDisabled();
  await dialog.getByRole("combobox").selectOption("demo-b");
  await expect(dialog).toContainText("developer@[2001:db8::20]:22");
  await expect(dialog).toContainText("Key file");
  await expect(dialog).not.toContainText("demo_ed25519");
  await save.click();
  const card = row(page, "demo-b");
  await expect(card).toContainText("Snapshot from");
  await expect(card).toContainText("Unverified");
  const calls = await mockCalls(page, "ssh_direct_profiles");
  expect(
    calls
      .filter((c) => (c.args.request as { op: string }).op !== "list")
      .map((c) => c.args.request)
  ).toEqual([
    {
      op: "create",
      input: {
        label: "demo-b",
        importedFrom: "demo-b",
        host: "2001:db8::20",
        user: "developer",
        port: 22,
        authentication: "keyFile",
        cache: "strict",
        codexHome: null,
      },
    },
  ]);
  await button(card, "Edit").click();
  await expect(dialog).toContainText("Snapshot from");
  await button(dialog, "Cancel").click();
  await expect(
    selector(page).locator('option[value^="ssh-direct-"]')
  ).toHaveCount(0);
});

test("更换合成文件后阻止代理降级并清除旧候选", async ({ page }) => {
  await open(page, "zh-CN", true);
  await button(page, "导入 SSH 配置").click();
  const dialog = editor(page);
  const file = dialog.locator('input[type="file"]');
  const choose = async (text: string) =>
    await file.setInputFiles({
      name: "synthetic.config",
      mimeType: "text/plain",
      buffer: Buffer.from(text),
    });
  const sample = "Host first\n HostName example.invalid\n User demo\n";
  await choose(sample);
  await dialog.getByRole("combobox").selectOption("first");
  await expect(dialog).toContainText("demo@example.invalid:22");
  await choose(`${sample}Host second\n ProxyCommand DO_NOT_DISPLAY`);
  await expect(dialog.getByRole("alert")).toContainText("行号 5");
  await expect(dialog.getByRole("alert")).toContainText("代理");
  await expect(dialog).not.toContainText("DO_NOT_DISPLAY");
  await expect(dialog.getByRole("combobox")).toHaveValue("");
  await expect(dialog.getByRole("option", { name: "second" })).toHaveCount(0);
  await expect(dialog.getByRole("option", { name: "first" })).toHaveCount(1);
  await expect(button(dialog, "保存配置快照")).toBeDisabled();
  await button(dialog, "取消").click();
  for (const call of await mockCalls(page, "ssh_direct_profiles")) {
    expect(call.args.request).toEqual({ op: "list" });
  }
});

test("key path consent is per alias and the stored reference can be edited and cleared", async ({
  page,
}) => {
  await open(page, "en", true);
  await button(page, "Import SSH config").click();
  const dialog = editor(page);
  const text = [
    "Host demo",
    "HostName alpha.invalid",
    "User test",
    "IdentityFile C:\\Lab\\.ssh\\demo_key",
    "IdentitiesOnly yes",
    "ServerAliveInterval 30",
    "ServerAliveCountMax 3",
    "Host alternate",
    "HostName beta.invalid",
    "User dev",
    "IdentityFile ~/.ssh/other_key",
    "Host blocked",
    "ProxyCommand SECRET_CMD",
  ].join("\n");
  await dialog.locator("input[type=file]").setInputFiles({
    name: "synthetic.config",
    mimeType: "text/plain",
    buffer: Buffer.from(text),
  });
  await expect(dialog.getByRole("alert")).toContainText("blocked");
  await expect(dialog).not.toContainText("SECRET_CMD");
  const select = dialog.getByRole("combobox");
  await select.selectOption("alternate");
  const keep = dialog.getByRole("checkbox");
  await keep.check();
  await select.selectOption("demo");
  await expect(keep).not.toBeChecked();
  await expect(dialog).toContainText("ServerAliveInterval 30");
  await keep.check();
  await expect(dialog).toContainText("C:/Lab/.ssh/demo_key");
  await button(dialog, "Save snapshot").click();
  const card = row(page, "demo");
  const field = dialog.getByLabel("Key file path");
  await button(card, "Edit").click();
  await expect(field).toHaveValue("C:/Lab/.ssh/demo_key");
  await field.fill("~/.ssh/../bad");
  await button(dialog, "Save profile").click();
  await expect(dialog.getByRole("alert")).toContainText("literal path");
  await field.fill("~/.ssh/updated");
  await button(dialog, "Save profile").click();
  await button(card, "Edit").click();
  await expect(field).toHaveValue("~/.ssh/updated");
  await field.fill("");
  await button(dialog, "Save profile").click();
  await button(card, "Edit").click();
  await expect(field).toHaveValue("");
  await expect(dialog).toContainText("IdentitiesOnly yes");
  const calls = JSON.stringify(await mockCalls(page, "ssh_direct_profiles"));
  expect(calls).not.toContain("other_key");
  expect(calls).not.toContain("SECRET_CMD");
});

test("offline host comparison is explicit, scoped to the profile and never grants trust", async ({
  page,
}) => {
  await open(page, "en", true);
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
    host.handlers.ssh_inspect_host = (args) => {
      const { document } = (args as { request: { document: string } }).request;
      if (document.startsWith("@revoked")) {
        throw new Error("SSH_TRUST_REVOKED");
      }
      const fingerprint = document.includes("IAcHBwcH")
        ? "SHA256:gNSIRW+2Iyiuvsdp/bgjy38bvWHw6wQm3tuoXrl3WjQ"
        : "SHA256:GJ8X8ywwW/rSXwQ8sBu/2RYiz0+a2xNJMmsUwslS+RA";
      return { count: 2, fingerprint };
    };
  });
  const dialog = editor(page);
  await button(page, "Import SSH config").click();
  await button(dialog, "Load example").click();
  await dialog.getByRole("combobox").selectOption("demo-a");
  await button(dialog, "Save snapshot").click();
  const card = row(page, "demo-a");
  await button(card, "Verify host fingerprint").click();
  await expect(dialog).toContainText("alpha.invalid:2222");
  expect(await mockCalls(page, "ssh_inspect_host")).toHaveLength(0);
  await button(dialog, "Load two-port sample").click();
  await expect(dialog).toContainText("Identical records 2");
  await button(dialog, "Use for comparison").click();
  await button(dialog, "Simulate key change").click();
  await expect(dialog.getByRole("alert")).toContainText("Host key changed");
  await expect(dialog).toContainText("SHA256:gNSIR");
  await expect(dialog).toContainText("SHA256:GJ8X");
  await dialog.locator("input[type=file]").setInputFiles({
    name: "hosts.demo",
    mimeType: "text/plain",
    buffer: Buffer.from("@revoked synthetic"),
  });
  await expect(dialog.getByRole("alert")).toContainText("revocation");
  await expect(dialog).not.toContainText("SHA256:GJ8X");
  await button(dialog, "Close comparison").click();
  await expect(card).toContainText("Unverified");
  await button(card, "Verify host fingerprint").click();
  await expect(dialog).not.toContainText("SHA256:");
  const inspected = await mockCalls(page, "ssh_inspect_host");
  expect(inspected).toHaveLength(3);
  expect(inspected[0].args.request).toEqual({
    id: "ssh-direct-demo-1",
    revision: 1,
    document: expect.stringContaining("[alpha.invalid]:2222 ssh-ed25519"),
  });
  for (const c of await mockCalls(page, "ssh_lab_remote")) {
    expect(c.args.request).toMatchObject({ action: { op: "status" } });
  }
});

test("personal import and automatic matching stay opt-in and bind only the selected profile", async ({
  page,
}) => {
  await open(page, "en", true);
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
    host.handlers.ssh_lab_remote = () => ({
      version: 1,
      sourceId: "ssh-lab-a",
      generation: null,
      phase: "disconnected",
      error: null,
      data: null,
    });
    let attempts = 0;
    host.handlers.ssh_personal_config = () => {
      attempts++;
      if (attempts === 1) {
        throw new Error("SSH_INTERNAL");
      }
      return [
        "Host work",
        " HostName example.invalid",
        " Port 2202",
        " User dev",
        " IdentityFile ~/.ssh/example",
        " IdentitiesOnly yes",
        "Host other",
        " HostName other.invalid",
        " User another",
        " IdentityFile ~/.ssh/other",
      ].join("\n");
    };
    let revoked = true;
    host.handlers.ssh_live_trust = (args) => {
      const { control } = args as { control: { op: string } };
      if (control.op === "inspect") {
        return { epoch: null };
      }
      if (control.op === "discover") {
        if (revoked) {
          revoked = false;
          throw new Error("SSH_TRUST_REVOKED");
        }
        return {
          host: `SHA256:${"A".repeat(43)}`,
          user: `SHA256:${"B".repeat(43)}`,
        };
      }
      if (control.op === "confirmLocal") {
        return { epoch: "123" };
      }
      throw new Error("Unexpected action");
    };
  });
  await button(page, "Refresh connection status").click();
  await expect(button(page, "Connect").first()).toBeEnabled();
  const dialog = editor(page);
  await button(page, "Import SSH config").click();
  expect(await mockCalls(page, "ssh_personal_config")).toHaveLength(0);
  await button(dialog, "Import from local ~/.ssh/config").click();
  await expect(dialog).toContainText(
    "Import failed. Restart the latest Memory Forge Dev"
  );
  await button(dialog, "Import from local ~/.ssh/config").click();
  await dialog.getByRole("combobox").selectOption("work");
  await expect(dialog).toContainText("dev@example.invalid:2202");
  await expect(dialog.getByRole("checkbox")).not.toBeChecked();
  await dialog.getByRole("checkbox").check();
  await button(dialog, "Save snapshot").click();
  expect(
    JSON.stringify(await mockCalls(page, "ssh_direct_profiles"))
  ).not.toContain("other.invalid");
  await button(row(page, "work"), "Connection settings").click();
  const match = button(dialog, "Match local public keys");
  await match.click();
  await expect(dialog.getByRole("alert")).toContainText("revocation");
  await expect(button(dialog, "Verify and save trust")).toBeDisabled();
  await match.click();
  await expect(dialog).toContainText(`SHA256:${"A".repeat(43)}`);
  await expect(dialog).toContainText(`SHA256:${"B".repeat(43)}`);
  await expect(dialog.getByRole("textbox")).toHaveCount(0);
  await button(dialog, "Verify and save trust").click();
  await expect(button(dialog, "Select connection target")).toBeVisible();
  const calls = JSON.stringify(await mockCalls(page, "ssh_live_trust"));
  expect(calls).toContain("confirmLocal");
  expect(calls).not.toContain("~/.ssh");
  for (const c of await mockCalls(page, "ssh_lab_remote")) {
    expect(JSON.stringify(c)).toContain("status");
  }
});

const labLabels = /Lab-A|Lab-B|SSH lab server/;

test("candidate starts with live SSH setup and ignores saved simulations", async ({ page }) => {
  const seed = buildSeed();
  Object.assign(seed.snapshot, {
    isolated: true, sshLab: false, simulations: false, liveSsh: true,
    sources: [{ id: "local", kind: "local", label: "", canEdit: true, localTools: false }],
  });
  Object.assign(seed.snapshot.settings as object, { locale: "en" });
  await page.addInitScript(() => sessionStorage.setItem("ssh-lab-target", "ssh-plan-old:2"));
  await installMockBackend(page, seed);
  await page.goto("/");
  await selector(page).selectOption("manage-servers");
  await expect(button(page, "Add SSH server")).toBeVisible();
  await expect(button(page, "Add server")).toHaveCount(0);
  await expect(page.getByText(labLabels)).toHaveCount(0);
  await button(page, "Add SSH server").click();
  await editor(page).getByLabel("Display name").fill("Garden");
  await editor(page).getByLabel("Login user").fill("tester");
  await editor(page).getByLabel("Hostname or IP address").fill("demo.invalid");
  await button(editor(page), "Save profile").click();
  await expect(button(row(page), "Connection settings")).toBeEnabled();
  await expect(button(row(page), "Offline rehearsal")).toHaveCount(0);
  await expect(button(row(page), "Verify host fingerprint")).toHaveCount(0);
  await button(page, "Import SSH config").click();
  await expect(editor(page)).toBeVisible();
  await expect(button(page, "Load example")).toHaveCount(0);
  for (const method of ["ssh_lab_remote", "ssh_profile_list", "ssh_lab_control"]) {
    expect(await mockCalls(page, method)).toHaveLength(0);
  }
});
