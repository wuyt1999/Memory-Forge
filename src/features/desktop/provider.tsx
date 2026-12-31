import { isWriting } from "@/features/sources/write-state";
import {
  createContext,
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
} from "react";
import { useRemoteLab } from "@/features/sources/remote-lab";
import { useServerProfiles } from "@/features/sources/use-server-profiles";
import { canBrowse, DEV_LOCAL, isLab, LOCAL_SOURCE, sourceCapabilities, type SessionSource } from "@/features/sources/model";
import { DesktopApi, loadDesktopSnapshot, updateDesktopSettings } from "@/features/desktop/api";
import { getThemeSpec, resolveHudTheme } from "@/features/desktop/catalog";
import { type MessageKey, translate } from "@/features/desktop/i18n";
import type {
  AppAction,
  AppState,
  DesktopSettingsPatch,
  DesktopSnapshot,
  EditingBlock,
  LocaleId,
  OpenSessionTab,
  Session,
  ThemeId,
} from "@/features/desktop/types";

const OPEN_TABS_STORAGE_KEY = "memory-forge.open-tabs";
const MAX_OPEN_TABS = 12;

export function sessionTabKey(platform: string, sessionKey: string): string {
  return `${platform}::${sessionKey}`;
}

function orderPinnedFirst(tabs: OpenSessionTab[]): OpenSessionTab[] {
  const pinned = tabs.filter((t) => t.pinned);
  const rest = tabs.filter((t) => !t.pinned);
  return [...pinned, ...rest];
}

function capTabs(
  tabs: OpenSessionTab[],
  protectedKeys: Set<string>
): OpenSessionTab[] {
  const next = [...tabs];
  while (next.length > MAX_OPEN_TABS) {
    const evictIdx = next.findIndex(
      (t) =>
        !(t.pinned || protectedKeys.has(sessionTabKey(t.platform, t.sessionKey)))
    );
    if (evictIdx < 0) break;
    next.splice(evictIdx, 1);
  }
  return next;
}

// Lab sample IDs and SSH handles are opaque. Only normalize absolute local paths.
const absolutePath = /^(?:[A-Za-z]:[\\/]|\/)/;
function restoredKey(platform: string, key: string) {
  return platform === "codex" && absolutePath.test(key) && key.endsWith(".jsonl.zst")
    ? key.slice(0, -4)
    : key;
}

function loadInitialTabs(): OpenSessionTab[] {
  try {
    const raw = localStorage.getItem(OPEN_TABS_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const valid = parsed.filter(
      (x): x is OpenSessionTab =>
        Boolean(x && typeof x.platform === "string" && typeof x.sessionKey === "string")
    );
    const tabs = new Map<string, OpenSessionTab>();
    for (const tab of orderPinnedFirst(valid)) {
      const sessionKey = restoredKey(tab.platform, tab.sessionKey);
      const id = sessionTabKey(tab.platform, sessionKey);
      if (!tabs.has(id)) {
        tabs.set(id, { ...tab, sessionKey });
      }
    }
    return capTabs([...tabs.values()], new Set());
  } catch {
    return [];
  }
}

function saveTabsToStorage(tabs: OpenSessionTab[]) {
  try {
    localStorage.setItem(OPEN_TABS_STORAGE_KEY, JSON.stringify(orderPinnedFirst(tabs)));
  } catch {}
}

const ACTIVE_TAB_STORAGE_KEY = "memory-forge.active-tab";
const THEME_CACHE_KEY = "memory-forge.theme";

function loadCachedTheme(): string | null {
  try {
    return localStorage.getItem(THEME_CACHE_KEY);
  } catch {
    return null;
  }
}

const cachedTheme = loadCachedTheme();

function loadInitialSelection(tabs: OpenSessionTab[]) {
  try {
    const saved = localStorage.getItem(ACTIVE_TAB_STORAGE_KEY);
    const tab = tabs.find((t) =>
      sessionTabKey(t.platform, t.sessionKey) === saved ||
      (t.platform === "codex" && saved === sessionTabKey(t.platform, `${t.sessionKey}.zst`))
    );
    if (tab) {
      return { selectedSessionPlatform: tab.platform, selectedSessionKey: tab.sessionKey };
    }
  } catch {}
  return { selectedSessionPlatform: null, selectedSessionKey: null };
}

const initialTabs = loadInitialTabs();

const initialAppState: AppState = {
  currentPlatform: "all",
  ...loadInitialSelection(initialTabs),
  workspaceFilter: "all",
  sessions: [],
  sessionDetail: null,
  dashboard: null,
  roleFilter: "all",
  searchQuery: "",
  editingBlock: null,
  editDrafts: {},
  editLog: [],
  showEditLog: false,
  sessionStatus: null,
  mobileSidebarOpen: false,
  showArchived: false,
  ptyBayOpen: false,
  ptyBayMaximized: false,
  commandPaletteOpen: false,
  railCollapsed: false,
  railHoverPeek: false,
  locateRequestNonce: 0,
  openSessionTabs: initialTabs,
};

function updateSessionTree(
  sessions: Session[],
  sessionKey: string,
  updates: Partial<Session>
): Session[] {
  return sessions.map((session) => {
    const updated =
      session.sessionKey === sessionKey ? { ...session, ...updates } : session;
    const children = updated.agentGroup?.children;
    if (!children?.length) return updated;
    return {
      ...updated,
      agentGroup: {
        ...updated.agentGroup,
        children: updateSessionTree(children, sessionKey, updates),
      },
    };
  });
}

export function isDirtyEdit(edit: EditingBlock | null): edit is EditingBlock {
  return Boolean(edit && edit.content !== edit.originalContent);
}

function activeTabKey(state: AppState): string | null {
  const platform = state.selectedSessionPlatform ?? state.sessionDetail?.platform;
  return platform && state.selectedSessionKey
    ? sessionTabKey(platform, state.selectedSessionKey)
    : null;
}

function protectedTabKeys(state: AppState, ...extra: Array<string | null>) {
  const keys = new Set(Object.keys(state.editDrafts));
  for (const key of [activeTabKey(state), ...extra]) {
    if (key) keys.add(key);
  }
  return keys;
}

function switchSelection(
  state: AppState,
  platform: string | null,
  sessionKey: string | null
): Pick<
  AppState,
  "selectedSessionPlatform" | "selectedSessionKey" | "editingBlock" | "editDrafts"
> {
  const fromKey = activeTabKey(state);
  const toKey = platform && sessionKey ? sessionTabKey(platform, sessionKey) : null;
  if (fromKey === toKey) {
    return {
      selectedSessionPlatform: platform,
      selectedSessionKey: sessionKey,
      editingBlock: state.editingBlock,
      editDrafts: state.editDrafts,
    };
  }
  const editDrafts = { ...state.editDrafts };
  const current = state.editingBlock;
  if (isDirtyEdit(current)) {
    const draftKey =
      current.platform && current.sessionKey
        ? sessionTabKey(current.platform, current.sessionKey)
        : fromKey;
    if (draftKey) editDrafts[draftKey] = current;
  }
  const restored = toKey ? (editDrafts[toKey] ?? null) : null;
  if (toKey) delete editDrafts[toKey];
  return {
    selectedSessionPlatform: platform,
    selectedSessionKey: sessionKey,
    editingBlock: restored,
    editDrafts,
  };
}

function appReducer(state: AppState, action: AppAction): AppState {
  switch (action.type) {
    case "setCurrentPlatform": {
      if (state.currentPlatform === action.payload) return state;
      return {
        ...state,
        currentPlatform: action.payload,
        sessionStatus: null,
      };
    }
    case "setSelectedSessionPlatform":
      return { ...state, selectedSessionPlatform: action.payload };
    case "setWorkspaceFilter":
      return { ...state, workspaceFilter: action.payload };
    case "setSessions":
      return { ...state, sessions: action.payload };
    case "updateSession":
      return {
        ...state,
        sessions: updateSessionTree(
          state.sessions,
          action.payload.sessionKey,
          action.payload.updates
        ),
      };
    case "setSelectedSessionKey":
      return {
        ...state,
        ...switchSelection(
          state,
          action.payload ? state.selectedSessionPlatform : null,
          action.payload
        ),
        sessionStatus: null,
      };
    case "selectSession": {
      const { platform, sessionKey } = action.payload;
      const key = sessionTabKey(platform, sessionKey);
      const switched = switchSelection(state, platform, sessionKey);
      const exists = state.openSessionTabs.some(
        (t) => sessionTabKey(t.platform, t.sessionKey) === key
      );
      let nextTabs = state.openSessionTabs;
      if (!exists) {
        const found = state.sessions.find(
          (s) => s.platform === platform && s.sessionKey === sessionKey
        );
        const fallbackTitle =
          found?.aliasTitle || found?.displayTitle || sessionKey.slice(0, 8);
        nextTabs = capTabs(
          [...state.openSessionTabs, { platform, sessionKey, title: fallbackTitle }],
          new Set([key, ...Object.keys(switched.editDrafts)])
        );
      }
      return {
        ...state,
        ...switched,
        sessionStatus: null,
        railHoverPeek: false,
        openSessionTabs: nextTabs,
      };
    }
    case "setSessionDetail": {
      const detail = action.payload;
      if (!detail) return { ...state, sessionDetail: null };
      if (detail.sessionKey !== state.selectedSessionKey ||
          detail.platform !== state.selectedSessionPlatform) {
        return state;
      }
      // A save may have completed while this source was inactive. Retire
      // the draft only when a fresh detail confirms its exact target and text.
      const draft = state.editingBlock;
      const savedWhileAway = !state.sessionDetail && isDirtyEdit(draft) &&
        draft.platform === detail.platform && draft.sessionKey === detail.sessionKey &&
        detail.blocks.some((block) =>
          (block.editTarget || block.id) === draft.id && block.content === draft.content
        );
      const editingBlock = savedWhileAway ? null : draft;
      const bestTitle = detail.aliasTitle || detail.title || detail.sessionId;
      const idx = state.openSessionTabs.findIndex(
        (t) =>
          t.platform === detail.platform && t.sessionKey === detail.sessionKey
      );
      if (idx < 0) {
        return { ...state, editingBlock, sessionDetail: detail };
      }
      const nextTabs = state.openSessionTabs.map((t, i) =>
        i === idx ? { ...t, title: bestTitle, cwd: detail.cwd } : t
      );
      return { ...state, editingBlock, sessionDetail: detail, openSessionTabs: nextTabs };
    }
    case "setDashboard":
      return { ...state, dashboard: action.payload };
    case "setRoleFilter":
      return { ...state, roleFilter: action.payload };
    case "setSearchQuery":
      return { ...state, searchQuery: action.payload };
    case "setEditingBlock":
      return { ...state, editingBlock: action.payload };
    case "clearEditingBlock": {
      const current = state.editingBlock;
      if (
        !current ||
        current.id !== action.payload.id ||
        (action.payload.sessionKey &&
          current.sessionKey &&
          current.sessionKey !== action.payload.sessionKey)
      ) {
        return state;
      }
      return { ...state, editingBlock: null };
    }
    case "setEditLog":
      return { ...state, editLog: action.payload };
    case "setShowEditLog":
      return { ...state, showEditLog: action.payload };
    case "finishCodexWrite": {
      const check = state.sessionStatus?.check;
      if (!check || check.id !== action.id || check.key !== state.selectedSessionKey ||
          state.selectedSessionPlatform !== "codex") {
        return state;
      }
      const next = action.detail
        ? appReducer(state, { type: "setSessionDetail", payload: action.detail })
        : state;
      return {
        ...next,
        sessionStatus: action.status,
        editLog: action.logs ?? (action.status.check ? [] : next.editLog),
        editingBlock: action.clearDraft && next.editingBlock?.id === action.clearDraft
          ? null : next.editingBlock,
      };
    }
    case "setSessionStatus":
      return { ...state, sessionStatus: action.payload };
    case "setMobileSidebarOpen":
      return { ...state, mobileSidebarOpen: action.payload };
    case "setShowArchived":
      return {
        ...state,
        ...switchSelection(state, null, null),
        showArchived: action.payload,
        sessionDetail: null,
      };
    case "setPtyBayOpen":
      return {
        ...state,
        ptyBayOpen: action.payload,
        ptyBayMaximized: action.payload ? state.ptyBayMaximized : false,
      };
    case "setPtyBayMaximized":
      return {
        ...state,
        ptyBayOpen: action.payload ? true : state.ptyBayOpen,
        ptyBayMaximized: action.payload,
      };
    case "setCommandPaletteOpen":
      return { ...state, commandPaletteOpen: action.payload };
    case "setRailCollapsed":
      return {
        ...state,
        railCollapsed: action.payload,
        railHoverPeek: false,
      };
    case "setRailHoverPeek":
      return {
        ...state,
        railHoverPeek: state.railCollapsed ? action.payload : false,
      };
    case "requestLocateSession":
      return {
        ...state,
        railCollapsed: false,
        railHoverPeek: false,
        locateRequestNonce: state.locateRequestNonce + 1,
      };
    case "upsertSessionTab": {
      const exists = state.openSessionTabs.some(
        (t) =>
          t.platform === action.payload.platform &&
          t.sessionKey === action.payload.sessionKey
      );
      const nextTabs = exists
        ? state.openSessionTabs.map((t) =>
            t.platform === action.payload.platform &&
            t.sessionKey === action.payload.sessionKey
              ? { ...t, title: action.payload.title }
              : t
          )
        : capTabs(
            [...state.openSessionTabs, action.payload],
            protectedTabKeys(
              state,
              sessionTabKey(action.payload.platform, action.payload.sessionKey)
            )
          );
      return { ...state, openSessionTabs: nextTabs };
    }
    case "togglePinSessionTab": {
      const nextTabs = orderPinnedFirst(
        state.openSessionTabs.map((t) =>
          t.platform === action.payload.platform &&
          t.sessionKey === action.payload.sessionKey
            ? { ...t, pinned: !t.pinned }
            : t
        )
      );
      return { ...state, openSessionTabs: nextTabs };
    }
    case "closeSessionTab": {
      const idx = state.openSessionTabs.findIndex(
        (t) =>
          t.platform === action.payload.platform &&
          t.sessionKey === action.payload.sessionKey
      );
      const nextTabs = state.openSessionTabs.filter(
        (t) =>
          !(
            t.platform === action.payload.platform &&
            t.sessionKey === action.payload.sessionKey
          )
      );
      const wasActive =
        state.selectedSessionPlatform === action.payload.platform &&
        state.selectedSessionKey === action.payload.sessionKey;
      if (!wasActive) return { ...state, openSessionTabs: nextTabs };
      const fallback = nextTabs[Math.min(idx, nextTabs.length - 1)] ?? null;
      return {
        ...state,
        ...switchSelection(
          state,
          fallback?.platform ?? null,
          fallback?.sessionKey ?? null
        ),
        openSessionTabs: nextTabs,
        sessionStatus: null,
        sessionDetail: fallback ? state.sessionDetail : null,
      };
    }
    case "closeOtherSessionTabs": {
      const nextTabs = state.openSessionTabs.filter(
        (t) =>
          t.pinned ||
          (t.platform === action.payload.platform &&
            t.sessionKey === action.payload.sessionKey)
      );
      return {
        ...state,
        ...switchSelection(
          state,
          action.payload.platform,
          action.payload.sessionKey
        ),
        openSessionTabs: nextTabs,
      };
    }
    case "closeRightSessionTabs": {
      const pivot = state.openSessionTabs.findIndex(
        (t) =>
          t.platform === action.payload.platform &&
          t.sessionKey === action.payload.sessionKey
      );
      if (pivot < 0) return state;
      const nextTabs = state.openSessionTabs.filter(
        (t, idx) => idx <= pivot || t.pinned
      );
      const activeStillOpen = nextTabs.some(
        (t) =>
          t.platform === state.selectedSessionPlatform &&
          t.sessionKey === state.selectedSessionKey
      );
      return activeStillOpen
        ? { ...state, openSessionTabs: nextTabs }
        : {
            ...state,
            ...switchSelection(
              state,
              action.payload.platform,
              action.payload.sessionKey
            ),
            openSessionTabs: nextTabs,
          };
    }
    default:
      return state;
  }
}

// Everything inside one reducer (including tabs, drafts, filters and selections)
// belongs to exactly one source. Never keep message snapshots in inactive workspaces.
interface Workspaces {
  active: string;
  fallback: string;
  generation: number;
  state: AppState;
  saved: Map<string, AppState>;
}

type WorkspaceAction =
  | { resetLocal: string }
  | { revokeLab: true }
  | { available: Set<string> }
  | { switchTo: string }
  | { generation: number; action: AppAction };

function revokeWorkspaces(current: Workspaces, invalid: (id: string) => boolean): Workspaces {
  const next = invalid(current.active)
    ? workspaceReducer(current, { switchTo: current.fallback })
    : current;
  const saved = new Map(next.saved);
  for (const id of saved.keys()) {
    if (invalid(id)) {
      saved.delete(id);
    }
  }
  return { ...next, saved };
}

function workspaceReducer(current: Workspaces, event: WorkspaceAction): Workspaces {
  if ("resetLocal" in event) {
    const saved = new Map(current.saved);
    saved.delete(event.resetLocal);
    if (current.active !== event.resetLocal) {
      return { ...current, saved };
    }
    return {
      ...current,
      generation: current.generation + 1,
      saved,
      state: { ...initialAppState, openSessionTabs: [], selectedSessionKey: null, selectedSessionPlatform: null },
    };
  }
  if ("revokeLab" in event) {
    return revokeWorkspaces(current, isLab);
  }
  if ("available" in event) {
    const fallback = event.available.has(DEV_LOCAL) ? DEV_LOCAL : LOCAL_SOURCE.id;
    return revokeWorkspaces({ ...current, fallback }, (id) =>
      (id.startsWith("ssh-") || id === DEV_LOCAL) && !event.available.has(id)
    );
  }
  if ("switchTo" in event) {
    if (event.switchTo === current.active) {
      return current;
    }
    const saved = new Map(current.saved);
    saved.set(current.active, {
      ...current.state,
      commandPaletteOpen: false,
      dashboard: null,
      editLog: [],
      sessions: [],
      sessionDetail: null,
      sessionStatus: null,
      showEditLog: false,
      railHoverPeek: false,
    });
    const state = saved.get(event.switchTo) ?? {
      ...initialAppState,
      openSessionTabs: [],
      selectedSessionKey: null,
      selectedSessionPlatform: null,
    };
    saved.delete(event.switchTo);
    return { active: event.switchTo, fallback: current.fallback, generation: current.generation + 1, saved, state };
  }
  // Also reject A's first response after A -> B -> A.
  if (current.generation !== event.generation) {
    return current;
  }
  const state = appReducer(current.state, event.action);
  return state === current.state ? current : { ...current, state };
}

type DesktopContextValue = {
  remote: ReturnType<typeof useRemoteLab>;
  servers: ReturnType<typeof useServerProfiles>;
  localDrafts: boolean;
  api: DesktopApi;
  source: SessionSource;
  selectSource: (id: string) => void;
  snapshot: DesktopSnapshot | null;
  resolvedTheme: "chrono" | "braun";
  loading: boolean;
  saving: boolean;
  notice: string | null;
  error: string | null;
  settings: DesktopSnapshot["settings"] | null;
  state: AppState;
  dispatch: React.Dispatch<AppAction>;
  t: (key: MessageKey, params?: Record<string, string | number>) => string;
  refresh: () => Promise<void>;
  updateSettings: (patch: DesktopSettingsPatch) => Promise<void>;
  setTheme: (theme: ThemeId) => Promise<void>;
  toggleTheme: () => Promise<void>;
  setLocale: (locale: LocaleId) => Promise<void>;
  setCloseToTrayOnClose: (enabled: boolean) => Promise<void>;
  setLaunchOnStartup: (enabled: boolean) => Promise<void>;
  setReduceMotion: (enabled: boolean) => Promise<void>;
  setHideEmptySessions: (enabled: boolean) => Promise<void>;
};

const GLOBAL_DESKTOP_CTX_KEY = "__MEMORY_FORGE_DESKTOP_CTX__";
const globalStore = globalThis as unknown as Record<
  string,
  React.Context<DesktopContextValue | null> | undefined
>;
const DesktopContext =
  globalStore[GLOBAL_DESKTOP_CTX_KEY] ??
  (globalStore[GLOBAL_DESKTOP_CTX_KEY] =
    createContext<DesktopContextValue | null>(null));

export function DesktopProvider({ children }: { children: ReactNode }) {
  const [snapshot, setSnapshot] = useState<DesktopSnapshot | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [workspace, send] = useReducer(workspaceReducer, {
    active: LOCAL_SOURCE.id,
    fallback: LOCAL_SOURCE.id,
    generation: 0,
    state: initialAppState,
    saved: new Map<string, AppState>(),
  });
  const { active, state, generation } = workspace;
  const accessId = snapshot?.devLocal ? DEV_LOCAL : LOCAL_SOURCE.id;
  const local = active === accessId ? state : workspace.saved.get(accessId);
  const localDrafts = Boolean(local && (isDirtyEdit(local.editingBlock) || Object.values(local.editDrafts).some(isDirtyEdit)));
  const revokeLab = useCallback(() => send({ revokeLab: true }), []);
  const browseLive = useCallback((id: string) => send({ switchTo: id }), []);
  const { live, simulations } = sourceCapabilities(snapshot);
  const remote = useRemoteLab(live, simulations, revokeLab, browseLive);
  const source = useMemo(() => {
    if (remote.target.id === active) {
      return remote.target;
    }
    const selected = snapshot?.sources?.find((item) => item.id === active);
    if (selected) {
      return selected;
    }
    // A removed source must never silently become local.
    if (active !== LOCAL_SOURCE.id) {
      throw new Error("Unknown session source");
    }
    return snapshot?.isolated ? { ...LOCAL_SOURCE, localTools: false } : LOCAL_SOURCE;
  }, [active, remote.target, snapshot?.isolated, snapshot?.sources]);
  const api = useMemo(() => new DesktopApi(source), [source]);
  const dispatch = useCallback((action: AppAction) => {
    send({ generation, action });
  }, [generation]);
  const selectSource = useCallback((id: string) => {
    if (isWriting(remote.connection.target.id)) {
      return;
    }
    if (isLab(id)
      ? id === remote.connection.target.id && live && remote.connection.snapshot().phase === "ready"
      : snapshot?.sources?.some((item) => item.id === id && canBrowse(item))) {
      // Inline editors debounce changes. Flush via their blur handler before
      // taking the workspace snapshot, including keyboard/programmatic switches.
      if (document.activeElement instanceof HTMLTextAreaElement) {
        document.activeElement.blur();
      }
      const current = remote.connection;
      if (
        current.target.id.startsWith("ssh-live-") &&
        current.target.id !== id &&
        current.snapshot().phase === "ready"
      ) {
        void current.disconnect();
      }
      send({ switchTo: id });
    }
  }, [snapshot?.sources, live, remote.connection]);

  useEffect(() => {
    if (active === LOCAL_SOURCE.id) {
      saveTabsToStorage(state.openSessionTabs);
    }
  }, [active, state.openSessionTabs]);

  useEffect(() => {
    if (active !== LOCAL_SOURCE.id) {
      return;
    }
    try {
      if (state.selectedSessionPlatform && state.selectedSessionKey) {
        localStorage.setItem(
          ACTIVE_TAB_STORAGE_KEY,
          sessionTabKey(state.selectedSessionPlatform, state.selectedSessionKey)
        );
      } else {
        localStorage.removeItem(ACTIVE_TAB_STORAGE_KEY);
      }
    } catch {}
  }, [active, state.selectedSessionPlatform, state.selectedSessionKey]);
  const noticeTimerRef = useRef<number | null>(null);

  const locale = snapshot?.settings.locale ?? "zh-CN";
  const resolvedTheme = resolveHudTheme(snapshot?.settings.theme ?? cachedTheme);
  const snapshotReady = Boolean(snapshot);

  useEffect(() => {
    if (!snapshotReady) return;
    try {
      localStorage.setItem(THEME_CACHE_KEY, resolvedTheme);
    } catch {}
  }, [resolvedTheme, snapshotReady]);

  const t = useMemo(
    () => (key: MessageKey, params?: Record<string, string | number>) => {
      let msg = translate(locale, key);
      if (params) {
        for (const [k, v] of Object.entries(params)) {
          msg = msg.replace(`{${k}}`, String(v));
        }
      }
      return msg;
    },
    [locale]
  );

  const settings = snapshot?.settings ?? null;

  useEffect(() => {
    return () => {
      if (noticeTimerRef.current) window.clearTimeout(noticeTimerRef.current);
    };
  }, []);

  useEffect(() => {
    if (typeof document === "undefined") return;
    document.documentElement.dataset.theme = resolvedTheme;
    document.documentElement.dataset.reduceMotion = String(
      snapshot?.settings.reduceMotion ?? false
    );
    document.documentElement.lang = locale;
    document.documentElement.style.colorScheme = getThemeSpec(resolvedTheme).mode;
  }, [locale, resolvedTheme, snapshot?.settings.reduceMotion]);

  const setTimedNotice = useCallback((value: string | null) => {
    setNotice(value);
    if (noticeTimerRef.current) window.clearTimeout(noticeTimerRef.current);
    if (!value) return;
    noticeTimerRef.current = window.setTimeout(() => setNotice(null), 2200);
  }, []);

  const previousSource = useRef(active);
  useEffect(() => {
    if (isLab(previousSource.current) && active === LOCAL_SOURCE.id && remote.state.phase !== "ready") {
      setTimedNotice(t(remote.state.problem ?? "remote.returned"));
    }
    previousSource.current = active;
  }, [active, remote.state.phase, remote.state.problem, t, setTimedNotice]);

  const catalogRequest = useRef(0);
  const activeRef = useRef(active);
  activeRef.current = active;
  const reconcile = (next: DesktopSnapshot) => {
    const available = new Set((next.sources ?? []).filter(canBrowse).map((s) => s.id));
    // The simulation catalog cannot revoke a separate live connection.
    if (sourceCapabilities(next).live && remote.connection.snapshot().phase === "ready") {
      available.add(remote.connection.target.id);
    }
    if (activeRef.current.startsWith("ssh-") && !available.has(activeRef.current)) {
      setTimedNotice(t("ssh.localReturn"));
    }
    send({ available });
  };
  const servers = useServerProfiles(simulations, async () => {
    const serial = ++catalogRequest.current;
    const next = await loadDesktopSnapshot();
    if (serial !== catalogRequest.current) {
      return;
    }
    reconcile(next);
    setSnapshot((current) => current && {
      ...current,
      sources: next.sources,
      sshProfilesUnavailable: next.sshProfilesUnavailable,
    });
  });

  const refresh = async () => {
    setLoading(true);
    setError(null);
    try {
      const serial = ++catalogRequest.current;
      const next = await loadDesktopSnapshot();
      if (serial === catalogRequest.current) {
        if (next.personal && JSON.stringify(next.personal) !== JSON.stringify(snapshot?.personal)) {
          send({ resetLocal: LOCAL_SOURCE.id });
        }
        if (next.devLocal && JSON.stringify(next.devLocal) !== JSON.stringify(snapshot?.devLocal)) {
          send({ resetLocal: DEV_LOCAL });
        }
        reconcile(next);
        if (!snapshot && next.devLocal?.available &&
            next.sources?.some((item) => item.id === DEV_LOCAL && canBrowse(item))) {
          send({ switchTo: DEV_LOCAL });
        }
        setSnapshot(next);
      }
    } catch (refreshError) {
      const message =
        refreshError instanceof Error ? refreshError.message : "Unknown error";
      setError(message);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void refresh();
  }, []);

  const updateSettings = async (patch: DesktopSettingsPatch) => {
    const appearanceOnly = Object.keys(patch).every(
      (key) => key === "theme" || key === "locale"
    );
    const previous = snapshot;
    if (appearanceOnly && previous) {
      setSnapshot({
        ...previous,
        settings: {
          ...previous.settings,
          ...(patch.theme ? { theme: patch.theme } : {}),
          ...(patch.locale ? { locale: patch.locale } : {}),
        },
      });
    }
    setSaving(true);
    setError(null);
    try {
      const next = await updateDesktopSettings(patch);
      setSnapshot((current) => current ? { ...next, sources: current.sources,
        sshProfilesUnavailable: current.sshProfilesUnavailable } : next);
      if (!appearanceOnly) {
        setTimedNotice(translate(next.settings.locale, "saveSuccess"));
      }
    } catch (saveError) {
      const message =
        saveError instanceof Error ? saveError.message : "Unknown save error";
      if (appearanceOnly && previous) {
        setSnapshot((current) => current && { ...current, settings: previous.settings });
      }
      setError(message);
      setTimedNotice(null);
    } finally {
      setSaving(false);
    }
  };

  const value = useMemo<DesktopContextValue>(
    () => ({
      api,
      source,
      selectSource,
      remote,
      servers,
      localDrafts,
      snapshot,
      resolvedTheme,
      loading,
      saving,
      notice,
      error,
      settings,
      state,
      dispatch,
      t,
      refresh,
      updateSettings,
      setTheme: async (theme) => updateSettings({ theme }),
      toggleTheme: async () =>
        updateSettings({ theme: resolvedTheme === "chrono" ? "braun" : "chrono" }),
      setLocale: async (nextLocale) => updateSettings({ locale: nextLocale }),
      setCloseToTrayOnClose: async (enabled) =>
        updateSettings({ closeToTrayOnClose: enabled }),
      setLaunchOnStartup: async (enabled) =>
        updateSettings({ launchOnStartup: enabled }),
      setReduceMotion: async (enabled) =>
        updateSettings({ reduceMotion: enabled }),
      setHideEmptySessions: async (enabled) =>
        updateSettings({ hideEmptySessions: enabled }),
    }),
    [api, source, selectSource, remote, servers, localDrafts, dispatch, snapshot, resolvedTheme, loading, saving, notice, error, settings, state, t]
  );

  return (
    <DesktopContext.Provider key={active} value={value}>{children}</DesktopContext.Provider>
  );
}

export function useDesktop() {
  const context = useContext(DesktopContext);
  if (!context) {
    throw new Error("useDesktop must be used inside DesktopProvider");
  }
  return context;
}
