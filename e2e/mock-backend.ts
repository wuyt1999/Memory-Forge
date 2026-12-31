import type { Page } from "@playwright/test";

const NOW = Date.UTC(2026, 10, 22, 8, 0, 0);

type MockSession = {
  empty?: boolean;
  sourceLabel?: string;
  platform: string;
  sessionKey: string;
  sessionId: string;
  displayTitle: string;
  aliasTitle: string;
  preview: string;
  updatedAt: string;
  cwd: string;
  editable: boolean;
  favorite: boolean;
};

type MockBlock = {
  id: string;
  role: "user" | "assistant" | "thinking";
  content: string;
  editable: boolean;
  editTarget: string;
  sourceMeta: Record<string, unknown>;
  createdAt: string;
  toolCalls?: unknown[];
};

type MockDetail = {
  platform: string;
  sessionKey: string;
  sessionId: string;
  title: string;
  aliasTitle: string;
  cwd: string;
  commands: Record<string, string>;
  blocks: MockBlock[];
};

export type MockSeed = {
  replayBytes?: number;
  localProbe?: { state: string; token?: string; reason?: string };
  codexMetadata?: Record<string, unknown>;
  sourceSeeds?: Record<string, MockSeed>;
  offline?: boolean;
  editDelayMs?: number;
  snapshot: Record<string, unknown>;
  sessions: Record<string, MockSession[]>;
  details: Record<string, MockDetail>;
  dashboard: Record<string, unknown>;
  prompts: unknown[];
  detailDelayMs: Record<string, number>;
};

export type MockCall = { cmd: string; args: Record<string, unknown> };

function session(
  platform: string,
  key: string,
  order: number,
  cwd: string,
  title: string
): MockSession {
  return {
    platform,
    sessionKey: key,
    sessionId: key,
    displayTitle: title,
    aliasTitle: "",
    preview: title,
    updatedAt: String(Math.round(NOW - order * 60_000)),
    cwd,
    editable: true,
    favorite: false,
  };
}

function block(
  sessionKey: string,
  index: number,
  role: MockBlock["role"],
  content: string,
  extra: Partial<MockBlock> = {}
): MockBlock {
  return {
    id: `${sessionKey}-b${index}`,
    role,
    content,
    editable: true,
    editTarget: `${sessionKey}::${index}`,
    sourceMeta: {},
    createdAt: String(NOW - (10_000 - index) * 1000),
    ...extra,
  };
}

function detailFor(s: MockSession, blocks: MockBlock[]): MockDetail {
  return {
    platform: s.platform,
    sessionKey: s.sessionKey,
    sessionId: s.sessionId,
    title: s.displayTitle,
    aliasTitle: "",
    cwd: s.cwd,
    commands: { resume: `${s.platform} --resume ${s.sessionKey}` },
    blocks,
  };
}

function smallBlocks(s: MockSession): MockBlock[] {
  return [
    block(s.sessionKey, 0, "user", `Question for ${s.displayTitle}`),
    block(s.sessionKey, 1, "assistant", `Answer for ${s.displayTitle}`),
    block(s.sessionKey, 2, "user", `Follow-up for ${s.displayTitle}`),
  ];
}

function longBlocks(s: MockSession, count: number): MockBlock[] {
  const blocks: MockBlock[] = [
    block(s.sessionKey, 0, "thinking", "Deep thinking text about the plan"),
    block(s.sessionKey, 1, "assistant", "", {
      toolCalls: [
        {
          id: "tc-1",
          name: "Edit",
          kind: "edit",
          status: "completed",
          input: JSON.stringify({
            file_path: "src/app.ts",
            old_string: "const oldValue = 1;",
            new_string: "const newValue = 2;",
          }),
          output: "ok",
          sourceMeta: {},
        },
      ],
    }),
  ];
  for (let i = 2; i < count; i++) {
    blocks.push(
      block(
        s.sessionKey,
        i,
        i % 2 === 0 ? "user" : "assistant",
        `Message number ${i} in ${s.displayTitle}. `.repeat(4)
      )
    );
  }
  return blocks;
}

export function buildSeed(overrides: Partial<MockSeed> = {}): MockSeed {
  const claude = Array.from({ length: 8 }, (_, i) =>
    session("claude", `claude-${i}`, i, "F:/work/alpha", `Claude task ${i}`)
  );
  const codex = Array.from({ length: 70 }, (_, i) =>
    session("codex", `codex-${i}`, i + 0.5, "F:/work/beta", `Codex job ${i}`)
  );
  const details: Record<string, MockDetail> = {};
  for (const s of [...claude, ...codex]) {
    details[`${s.platform}::${s.sessionKey}`] = detailFor(s, smallBlocks(s));
  }
  details["claude::claude-0"] = detailFor(claude[0], longBlocks(claude[0], 240));

  const settings = {
    theme: "chrono",
    locale: "en",
    closeToTrayOnClose: true,
    launchOnStartup: false,
    reduceMotion: true,
    foldCodexReplies: true,
    hideEmptySessions: true,
    hideUntitledRemote: true,
    claudeHome: null,
    codexHome: null,
    codexProjectRoot: null,
    cursorHome: null,
    opencodePath: null,
    kiroHome: null,
    kiroIdeHome: null,
    geminiHome: null,
    grokHome: null,
    piHome: null,
    zcodeHome: null,
    workbuddyHome: null,
    cindyHome: null,
    cindyGlobalHome: null,
    zedHome: null,
    dshHome: null,
    qoderCnHome: null,
    qwenHome: null,
    clineHome: null,
    antigravityHome: null,
    codebuddyHome: null,
    devinHome: null,
    preferredTerminal: null,
    visiblePlatforms: ["claude", "codex", "pi"],
    navigationItems: ["claude", "codex", "pi"],
  };

  return {
    snapshot: {
      appName: "Memory Forge",
      version: "3.9.0-e2e",
      runtime: "tauri",
      configDir: "C:/mock/config",
      configFile: "C:/mock/config/settings.json",
      dataDir: "C:/mock/data",
      dbPath: "C:/mock/data/memory-forge.db",
      trayAvailable: true,
      autostartSupported: false,
      backupWritePlatforms: ["claude"],
      settings,
    },
    sessions: { claude, codex, pi: [] },
    details,
    dashboard: {
      platforms: [
        { platform: "claude", count: claude.length, items: claude },
        { platform: "codex", count: codex.length, items: codex.slice(0, 20) },
        { platform: "pi", count: 0, items: [] },
      ],
      trend: [],
      recentSessions: [...claude.slice(0, 3), ...codex.slice(0, 3)],
    },
    prompts: [
      {
        id: 1,
        name: "Review checklist",
        content: "Review the diff carefully.",
        tags: "review",
        useCount: 2,
        createdAt: new Date(NOW).toISOString(),
        updatedAt: new Date(NOW).toISOString(),
      },
    ],
    detailDelayMs: {},
    ...overrides,
  };
}

function mockBackendScript(seed: MockSeed) {
  const clone = <T,>(value: T): T => JSON.parse(JSON.stringify(value));
  function backend(data: MockSeed) {
    const store = {
      ...clone(data),
      archived: {} as Record<string, boolean>,
      favorites: {} as Record<string, boolean>,
      editLogs: {} as Record<string, Array<Record<string, unknown>>>,
      failNextEdit: false,
      failNextRead: false,
    };
    let nextLogId = 1;
    const keyOf = (platform: unknown, sessionKey: unknown) => `${platform}::${sessionKey}`;
    const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

    const findBlock = (args: Record<string, unknown>, editTarget: unknown) => {
      const detail = store.details[keyOf(args.platform, args.sessionKey)];
      const target = detail?.blocks.find((b) => b.editTarget === editTarget);
      if (!target) throw new Error(`message ${String(editTarget)} not found`);
      return target;
    };

    const pushLog = (args: Record<string, unknown>, editTarget: string, oldContent: string, newContent: string) => {
      const key = keyOf(args.platform, args.sessionKey);
      store.editLogs[key] = [
        {
          id: nextLogId++,
          editTarget,
          oldContent,
          newContent,
          createdAt: new Date().toISOString(),
        },
        ...(store.editLogs[key] ?? []),
      ];
    };

    const handlers: Record<string, (args: Record<string, unknown>) => unknown> = {
      app_bootstrap: () => clone(store.snapshot),
      app_settings_set: (args) => {
        const settings = store.snapshot.settings as Record<string, unknown>;
        store.snapshot = {
          ...store.snapshot,
          settings: { ...settings, ...(args.patch as Record<string, unknown>) },
        };
        return clone(store.snapshot);
      },
      check_update: () => ({
        hasUpdate: false,
        currentVersion: store.snapshot.version,
        latestVersion: store.snapshot.version,
        releaseUrl: "",
        releaseNotes: "",
        publishedAt: "",
      }),
      dashboard_summary: () => store.dashboard,
      list_editor_targets: () => [],
      codex_export_copy: () => null,
      session_list: async (args) => {
        if (store.offline) {
          throw new Error("Mock connection lost");
        }
        const query = typeof args.query === "string" ? args.query.toLowerCase() : "";
        const visible = (store.sessions[String(args.platform)] ?? [])
          .filter((s) => Boolean(store.archived[keyOf(s.platform, s.sessionKey)]) === Boolean(args.showArchived));
        const hide = (store.snapshot.settings as Record<string, unknown>).hideEmptySessions && !args.showArchived;
        const kept = visible.filter(s => !(hide && s.empty) || s.aliasTitle || store.favorites[keyOf(s.platform, s.sessionKey)]);
        const list = kept.filter((s) => !query || `${s.displayTitle} ${s.preview}`.toLowerCase().includes(query));
        const offset = Number(args.offset ?? 0);
        const limit = Number(args.limit ?? 60);
        return {
          codexMetadata: args.platform === "codex" ? store.codexMetadata : undefined,
          total: list.length,
          hiddenEmpty: visible.length - kept.length,
          items: list.slice(offset, offset + limit).map((s) => ({
            ...s,
            favorite: Boolean(store.favorites[keyOf(s.platform, s.sessionKey)]),
          })),
          searchIndex: { supported: false, running: false, indexed: 0, total: 0 },
        };
      },
      session_detail: async (args) => {
        if (store.failNextRead) {
          store.failNextRead = false;
          throw new Error("Simulated read failure");
        }
        const key = keyOf(args.platform, args.sessionKey);
        const delay = store.detailDelayMs[key];
        const detail = store.details[key];
        const result = detail && clone(detail);
        if (delay) {
          await wait(delay);
        }
        if (!detail) throw new Error(`session ${key} not found`);
        return result;
      },
      session_edit_log: (args) => clone(store.editLogs[keyOf(args.platform, args.sessionKey)] ?? []),
      session_local_probe: () => clone(store.localProbe ?? { state: "free" }),
      session_edit_message: async (args) => {
        if (store.editDelayMs) {
          await wait(store.editDelayMs);
        }
        if (store.failNextEdit) {
          store.failNextEdit = false;
          throw new Error("This message changed on disk after it was loaded. Reload the session and try again.");
        }
        const target = findBlock(args, args.messageId);
        const oldContent = target.content;
        target.content = String(args.content);
        if (target.sourceMeta.compressed) {
          target.editTarget = target.editTarget.replace("a".repeat(64), "b".repeat(64));
        }
        pushLog(args, target.editTarget, oldContent, target.content);
        return null;
      },
      session_export_selection: () => true,
      session_turn_plan: () => ({
        digest: "c".repeat(64),
        turns: [
          { prompt: "Earlier", hashes: [], time: "", count: 6, blocked: !data.replayBytes,
            compacted: !!data.replayBytes, replay: data.replayBytes, window: 10000, summaries: 2, load: 100 },
          { prompt: "Question for Codex job 0", time: "", count: 8, blocked: false,
            hashes: ["156298afaf19e30e7856b8fc796031dcf382fcc7101e216f2029494d2889eaf3", "45c4f7437e11a1d1cffd30f02970ffb7f30b4a9829238ef95c69893b2437d875"] },
          { prompt: "", hashes: [], time: "", count: 9, blocked: false },
        ],
      }),
      session_delete_turns: (args) => {
        pushLog(args, `${args.sessionKey}::turns:${"a".repeat(64)}`, "2 turns", "Removed");
        return null;
      },
      session_erase_messages: (args) => {
        const targets = args.targets as Array<{ editTarget: string }>;
        const packed = targets[0].editTarget.includes("::zst:");
        if (packed || targets[0].editTarget.startsWith(args.sessionKey + "::") && args.platform === "codex") {
          const blocks = targets.map((item) => findBlock(args, item.editTarget));
          const prefix = packed ? targets[0].editTarget.split("::").slice(0, 2).join("::") : String(args.sessionKey);
          const rows = blocks.map((b) => [b.editTarget.slice(prefix.length + 2), b.content]);
          const key = packed ? prefix + "::batch" : prefix + "::jsonl:" + "b".repeat(64) + "::batch";
          pushLog(args, key, JSON.stringify(rows), "");
          for (const b of blocks) {
            b.content = "";
            b.editable = false;
          }
          return { erased: targets.length, total: targets.length, error: null };
        }
        for (const item of targets) {
          const target = findBlock(args, item.editTarget);
          pushLog(args, target.editTarget, target.content, "");
          target.content = "";
        }
        return { erased: targets.length, total: targets.length, error: null };
      },
      session_restore_message: (args) => {
        const logs = store.editLogs[keyOf(args.platform, args.sessionKey)] ?? [];
        const entry = logs.find((log) => log.id === args.editLogId);
        if (!entry) throw new Error("edit log not found");
        if (entry.editTarget.endsWith("::batch")) {
          for (const [pos, text] of JSON.parse(entry.oldContent)) {
            const block = findBlock(args, entry.editTarget.replace(/::jsonl:[0-9a-f]{64}::batch$/, "::batch").slice(0, -5) + pos);
            block.content = text;
            block.editable = true;
          }
          return null;
        }
        const target = findBlock(args, entry.editTarget);
        pushLog(args, target.editTarget, target.content, String(entry.oldContent));
        target.content = String(entry.oldContent);
        return null;
      },
      session_toggle_flag: (args) => {
        const key = keyOf(args.platform, args.sessionKey);
        const bucket = args.flag === "archived" ? store.archived : store.favorites;
        bucket[key] = !bucket[key];
        return bucket[key];
      },
      session_set_alias: (args) => {
        const detail = store.details[keyOf(args.platform, args.sessionKey)];
        if (detail) detail.aliasTitle = String(args.title ?? "");
        return { platform: args.platform, sessionKey: args.sessionKey, title: args.title };
      },
      prompt_list: () => clone(store.prompts),
      launch_session_terminal: () => {
        throw new Error("no external terminal in tests");
      },
    };

    return { handlers, store };
  }

  const calls: MockCall[] = [];
  const local = backend(seed);
  if (seed.snapshot.devLocal) {
    local.handlers.personal_access = ({ home, writable }) => {
      local.store.snapshot.devLocal = {
        configured: true, suggested: "X:/device", home, writable, available: Boolean(home),
      };
      const sources = local.store.snapshot.sources as Record<string, unknown>[];
      const device = sources.find((entry) => entry.id === "dev-local");
      Object.assign(device ?? {}, { canBrowse: Boolean(home), canEdit: writable });
    };
  }
  if (seed.snapshot.personal) {
    local.handlers.personal_access = ({ home, writable }) => {
      local.store.snapshot.personal = {
        configured: true, suggested: "X:/fixture", home, writable, available: Boolean(home),
      };
    };
  }
  const hosts = new Map([["local", local]]);
  for (const [id, data] of Object.entries(seed.sourceSeeds ?? {})) {
    hosts.set(id, backend(data));
  }
  interface Profile { id: string; revision: number; label: string; sshAlias: string; codexHome: string | null }
  const profiles = new Map<string, Profile>();
  let serial = 0;
  const builtins = clone((seed.snapshot.sources ?? []) as unknown[]);
  function catalog() {
    local.store.snapshot.sources = [
      ...builtins,
      ...Array.from(profiles.values(), ({ id, label }) => ({
        id, label, kind: "ssh", localTools: false, canEdit: false,
        canBrowse: hosts.has(id), canManageMetadata: hosts.has(id),
      })),
    ];
  }
  function saveProfile(args: Record<string, unknown>) {
    const input = args.input as Pick<Profile, "label" | "sshAlias" | "codexHome">;
    const previous = profiles.get(String(args.id));
    if (args.id && previous?.revision !== args.revision) {
      return Promise.reject("SSH_PROFILE_CONFLICT");
    }
    if (Array.from(profiles.values()).some((p) => p.id !== args.id &&
      (p.label === input.label || (p.sshAlias === input.sshAlias && p.codexHome === input.codexHome)))) {
      return Promise.reject("SSH_PROFILE_DUPLICATE");
    }
    const same = previous && previous.sshAlias === input.sshAlias && previous.codexHome === input.codexHome;
    if (previous && !same) {
      hosts.delete(previous.id);
      profiles.delete(previous.id);
    }
    const next = {
      ...input,
      id: same ? previous.id : `ssh-demo-${++serial}`,
      revision: same ? previous.revision + 1 : 1,
    };
    profiles.set(next.id, next);
    catalog();
    return next;
  }
  function simulate(args: Record<string, unknown>) {
    const id = String(args.id);
    const profile = profiles.get(id);
    if (!profile || profile.revision !== args.revision) {
      return Promise.reject("SSH_PROFILE_CONFLICT");
    }
    if (args.action === "disconnect") {
      hosts.delete(id);
    } else if (args.scenario !== "success") {
      if (args.action === "connect" && args.scenario === "interrupted") {
        hosts.delete(id);
        catalog();
      }
      const code = args.scenario === "authentication" ? "AUTH" : String(args.scenario).toUpperCase();
      return Promise.reject(`SSH_LAB_${code}`);
    } else if (args.action === "connect") {
      const host = backend(seed);
      host.store.sessions.codex = host.store.sessions.codex.slice(0, 2);
      for (const session of host.store.sessions.codex) {
        session.displayTitle = `${profile.label} · ${session.sessionKey}`;
        const key = `codex::${session.sessionKey}`;
        const detail = host.store.details[key];
        detail.title = session.displayTitle;
        detail.blocks[0].content = `Simulation ${id}`;
        host.store.detailDelayMs[key] = 450;
      }
      hosts.set(id, host);
    }
    catalog();
    return null;
  }
  if (seed.snapshot.isolated) {
    local.handlers.ssh_profile_list = () => clone(Array.from(profiles.values()));
    local.handlers.ssh_profile_create = saveProfile;
    local.handlers.ssh_profile_update = saveProfile;
    local.handlers.ssh_profile_delete = (args) => {
      const id = String(args.id);
      if (profiles.get(id)?.revision !== args.revision) {
        return Promise.reject("SSH_PROFILE_CONFLICT");
      }
      profiles.delete(id);
      hosts.delete(id);
      catalog();
      return null;
    };
    local.handlers.ssh_lab_control = simulate;
    if (seed.snapshot.liveSsh ?? seed.snapshot.sshLab) {
      type Direct = import("../src/features/sources/use-direct-profiles").DirectProfile;
      const direct = new Map<string, Direct>();
      let nextDirect = 0;
      const saveDirect = (id: string, input: Omit<Direct, "id" | "revision">) => {
        const duplicate = [...direct.values()].some(
          (item) => item.id !== id && item.label === input.label
        );
        if (duplicate) {
          throw new Error("SSH_DIRECT_DUPLICATE");
        }
        const revision = (direct.get(id)?.revision ?? 0) + 1;
        direct.set(id, { ...input, id, revision });
      };
      local.handlers.ssh_direct_profiles = (args) => {
        const { op, id, revision, input } = args.request as {
          op: string;
          id: string;
          revision: number;
          input: Omit<Direct, "id" | "revision">;
        };
        if (op === "list") {
          return clone([...direct.values()]);
        }
        if (op !== "create" && direct.get(id)?.revision !== revision) {
          throw new Error("SSH_DIRECT_CONFLICT");
        }
        if (op === "delete") {
          direct.delete(id);
        } else {
          saveDirect(op === "create" ? `ssh-direct-demo-${++nextDirect}` : id, input);
        }
        return clone([...direct.values()]);
      };
      local.handlers.ssh_lab_remote = () => ({
        version: 1, sourceId: "ssh-lab-a", generation: null, phase: "disabled", error: null, data: null,
      });
    }
  }
  (window as unknown as Record<string, unknown>).__mock = { calls, store: local.store, hosts };
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
    invoke: async (cmd: string, args: Record<string, unknown> = {}) => {
      calls.push({ cmd, args: clone(args ?? {}) });
      const host = hosts.get(String(args?.sourceId ?? "local"));
      if (!host) {
        throw new Error("Unknown source");
      }
      const handler = host.handlers[cmd];
      if (cmd === "session_list" && String(args?.sourceId).startsWith("ssh-demo-")) {
        await new Promise((resolve) => setTimeout(resolve, 350));
      }
      return handler ? handler(args ?? {}) : null;
    },
    transformCallback: () => 0,
    metadata: {
      currentWindow: { label: "main" },
      currentWebview: { label: "main", windowLabel: "main" },
    },
    convertFileSrc: (path: string) => path,
  };
}

export async function installMockBackend(page: Page, seed: MockSeed = buildSeed()) {
  await page.addInitScript(mockBackendScript, seed);
}

export function mockCalls(page: Page, cmd?: string): Promise<MockCall[]> {
  return page.evaluate((name) => {
    const all = (window as unknown as { __mock: { calls: MockCall[] } }).__mock.calls;
    return name ? all.filter((call) => call.cmd === name) : all;
  }, cmd);
}

export function setMockFlag(page: Page, flag: "failNextEdit" | "failNextRead", value: boolean, sourceId = "local") {
  return page.evaluate(
    ([name, next, id]) => {
      const { hosts } = (window as unknown as {
        __mock: { hosts: Map<string, { store: Record<string, unknown> }> };
      }).__mock;
      const host = hosts.get(id);
      if (!host) {
        throw new Error("Missing mock host");
      }
      host.store[name] = next;
    },
    [flag, value, sourceId] as const
  );
}
