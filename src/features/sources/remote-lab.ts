import { isWriting } from "./write-state";
import { Channel, invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { MessageKey } from "@/features/desktop/i18n";
import { LAB_SOURCES, type LabSource } from "./model";
import { type DirectProfile, useDirectProfiles } from "./use-direct-profiles";

const VERSION = 1;
export type Mode = "auto" | "sftp" | "helper";
type Control = "connect" | "test" | "disconnect" | "status";
export type RemoteChange =
  | {
      op: "edit";
      clear?: boolean;
      additional?: [string, string][];
      release?: boolean;
      key: string;
      digest?: string;
      role: string;
      old: string;
      text: string;
    }
  | { op: "deleteTurns"; key: string; digest: string; turns: number[]; release?: boolean; recompact?: boolean }
  | { op: "restore"; key: string; digest: string; backup: string };
type Read =
  | { op: "indexStep" }
  | { op: "refresh" | "refreshTitles" }
  | { op: "page"; offset: number; limit: number }
  | {
      op: "window";
      key: string;
      page: number;
      search: boolean;
      reverse?: boolean;
    }
  | RemoteChange
  | { op: "turnPlan"; key: string }
  | { op: "inspect"; key: string }
  | { op: "probe"; key: string; editing: boolean }
  | { op: "project" | "detail"; key: string };
interface Reply<T> {
  capabilities?: {
    helper: boolean;
    canBrowse: boolean;
    canEdit: boolean;
    canSearch: boolean;
  };
  data: T;
  error: string | null;
  generation: string | null;
  phase: string;
  snapshotId?: string | null;
  sourceId: string;
  version: number;
}
interface Rehearsal {
  cacheMode: "memory" | "strict" | "probe" | "unavailable";
  credential: "agent" | "keyFile";
  fingerprint: string;
  synthetic: boolean;
}
const sampleFingerprint = /^SHA256:[A-Za-z0-9+/]{43}$/;
function syntheticSource(id: string) {
  return id.startsWith("ssh-preview-") || id.startsWith("ssh-plan-");
}
function rehearsalResult(data: unknown): Rehearsal | undefined {
  const r = data as Rehearsal | null;
  if (
    typeof r?.synthetic === "boolean" &&
    sampleFingerprint.test(r.fingerprint) &&
    ["agent", "keyFile"].includes(r.credential) &&
    ["strict", "memory", "probe", "unavailable"].includes(r.cacheMode)
  ) {
    return r;
  }
  return undefined;
}

interface State {
  fallback?: "unsupported" | "consent";
  helper?: boolean;
  passed?: boolean;
  phase:
    | "checking"
    | "disabled"
    | "unknown"
    | "disconnected"
    | "testing"
    | "connecting"
    | "disconnecting"
    | "ready";
  problem?: MessageKey;
  rehearsal?: Rehearsal;
  ticket?: string;
  transport?: "helper" | "sftp";
}

const reasons: Record<string, MessageKey> = {
  HelperUnsupported: "remote.unsupported",
  HelperConsent: "remote.consent",
  HelperFailed: "remote.helperFailed",
  HelperCache: "remote.helperCache",
  LabBInactive: "remote.inactiveB",
  Authentication: "remote.auth",
  HostKeyChanged: "remote.hostChanged",
  HostUnknown: "remote.hostUnknown",
  HostVerification: "remote.hostChanged",
  MissingSessions: "remote.directory",
  UnsafePath: "remote.directory",
  MissingClient: "remote.client",
  SftpUnavailable: "remote.sftp",
  Timeout: "remote.timeout",
  SSH_WORKER_TIMEOUT: "remote.timeout",
  Refused: "remote.refused",
  LabInactive: "remote.inactive",
  SessionOwner: "remote.SessionOwner",
  DirectoryMode: "remote.DirectoryMode",
  FileMode: "remote.FileMode",
  FileLinks: "remote.FileLinks",
  SessionRoot: "remote.SessionRoot",
  SessionAccess: "remote.SessionAccess",
  SessionPath: "remote.SessionPath",
  SessionUnsupported: "remote.SessionUnsupported",
  ZstdUnavailable: "remote.ZstdUnavailable",
  TurnBoundary: "turns.invalid",
  ReplayLimit: "turns.tooLarge",
  RecompactFailed: "turns.failed",
  ReplayOpaque: "turns.ReplayOpaque",
  ReplaySegment: "turns.ReplaySegment",
  ReplayEnvironment: "turns.ReplayEnvironment",
  ReplayTimeout: "turns.ReplayTimeout",
  ReplayRequest: "turns.ReplayRequest",
  ReplaySummary: "turns.ReplaySummary",
  ReplayNativeResult: "turns.ReplayNativeResult",
  TurnSchema: "turns.schema",
  TurnRealtime: "turns.realtime",
  TurnCoordinates: "turns.coordinates",
  ZstdLimit: "remote.ZstdLimit",
  ProjectionConflict: "remote.ProjectionConflict",
  ProjectionPending: "remote.ProjectionPending",
  SessionIO: "remote.SessionIO",
  SessionMetadata: "remote.SessionMetadata",
  BackupMode: "remote.BackupMode",
  Denied: "remote.denied",
  ReleaseUnavailable: "remote.ReleaseUnavailable",
  ReleaseBusy: "remote.ReleaseBusy",
  ReleaseRelated: "remote.ReleaseRelated",
  ReleasePending: "remote.ReleasePending",
  ReleaseStopped: "remote.ReleaseStopped",
  Active: "remote.active",
  Ambiguous: "remote.ambiguous",
  InvalidRecording: "remote.invalid",
  Changed: "remote.changed",
  NotFound: "remote.changed",
  UnknownSession: "remote.changed",
  Limit: "remote.limit",
  SSH_BUSY: "remote.busy",
  Busy: "remote.busy",
  SSH_STALE_SNAPSHOT: "remote.changed",
  SSH_UNSUPPORTED_VERSION: "remote.version",
  SSH_CANCELLED: "live.cancelled",
  SSH_PLAN_POLICY: "plan.policy",
  SSH_PLAN_KEY: "plan.key",
  SSH_FILE_POLICY: "live.files",
  SSH_AUTH: "remote.auth",
  SSH_TRUST_REVOKED: "trust.revoked",
  SSH_TRUST_UNKNOWN: "personal.missing",
  SSH_TRUST_UNSUPPORTED: "trust.unsupported",
  SSH_PUBLIC_MISSING: "personal.publicMissing",
  SSH_TRUST_LIMIT: "trust.limit",
  SSH_TRUST_INVALID: "live.invalid",
  SSH_TRUST_CONFLICT: "trust.conflict",
  SSH_PLAN_REQUIRED: "plan.required",
  SSH_STALE_CONNECTION: "remote.lost",
  SSH_NOT_CONNECTED: "remote.lost",
  SSH_WORKER_CLOSED: "remote.lost",
  WritePending: "remote.WritePending",
  WriteStorage: "remote.WriteStorage",
  SSH_LAB_DISABLED: "remote.disabled",
  Closed: "remote.lost",
};

const turnLimitPattern = /^(Turn[A-Za-z]+)\((\d{1,20})\)$/;
const turnLimits = {
  TurnBytes: "turns.TurnBytes",
  TurnRows: "turns.TurnRows",
  TurnLine: "turns.TurnLine",
  TurnCount: "turns.TurnCount",
  TurnHashes: "turns.TurnHashes",
  TurnHistory: "turns.TurnHistory",
} as const;

export function turnLimit(error: unknown) {
  const code = error instanceof Error ? error.message : error;
  if (typeof code !== "string") {
    return;
  }
  const match = turnLimitPattern.exec(code);
  if (match && Object.keys(turnLimits).includes(match[1])) {
    return { key: turnLimits[match[1] as keyof typeof turnLimits], count: match[2] };
  }
}

export function remoteError(error: unknown): MessageKey {
  const key = error instanceof Error ? error.message : error;
  if (typeof key === "string" && Object.keys(reasons).includes(key)) {
    return reasons[key];
  }
  return "remote.failure";
}

async function request<T>(
  target: LabSource,
  action:
    | Read
    | {
        op: Control;
        standard?: boolean;
        mode?: Mode;
        execute?: boolean;
      },
  generation?: string,
  snapshotId?: string,
  onProgress?: (name: string) => void
) {
  const { id: sourceId, previewRevision } = target;
  const result = await invoke<Reply<T>>("ssh_lab_remote", {
    ...(onProgress ? { progress: new Channel<string>(onProgress) } : {}),
    request: {
      version: VERSION,
      sourceId,
      ...(previewRevision ? { previewRevision } : {}),
      generation,
      snapshotId,
      action,
    },
  });
  if (!result || result.sourceId !== sourceId) {
    throw new Error("SSH_STALE_CONNECTION");
  }
  if (result.version !== VERSION) {
    throw new Error("SSH_UNSUPPORTED_VERSION");
  }
  if (result.error === "LabInactive") {
    result.error =
      LAB_SOURCES.find((item) => item.id === sourceId)?.inactiveError ??
      result.error;
  }
  return result;
}

function terminalError(error: unknown) {
  return [
    "SSH_NOT_CONNECTED",
    "SSH_STALE_CONNECTION",
    "SSH_WORKER_CLOSED",
    "SSH_WORKER_TIMEOUT",
    "SSH_UNSUPPORTED_VERSION",
  ].includes(error instanceof Error ? error.message : String(error));
}

function ticketOf(result: Reply<unknown>) {
  return typeof result.generation === "string" && result.generation
    ? result.generation
    : undefined;
}

// The controller lives above the keyed workspace. The backend owns the
// generation. A local epoch invalidates pending polls, reads and handshakes.
class Connection {
  resumeMessage?: { ticket: string; key: string; id: string };
  jumpTimeline?: (key: string, edge: "earliest" | "latest") => boolean;
  extendTimeline?: (key: string) => void;
  private state: State = { phase: "checking" };
  private readonly listeners = new Set<() => void>();
  private epoch = 0;
  private snapshotId?: string;
  private polling = false;
  private openingEpoch = -1;
  private reads = 0;
  private tail = Promise.resolve();
  private readonly revoke: () => void;

  readonly target: LabSource;
  constructor(revoke: () => void, target: LabSource) {
    this.target = target;
    this.revoke = revoke;
  }
  snapshot = () => this.state;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  skipLabTarget() {
    if (this.state.phase === "checking") {
      this.set({ phase: "disconnected" });
    }
  }

  private set(next: State) {
    const old = this.state;
    if (
      old.phase === "ready" &&
      (next.phase !== "ready" || old.ticket !== next.ticket)
    ) {
      this.snapshotId = undefined;
      this.tail = Promise.resolve();
      this.revoke();
    }
    this.state = { ...next, helper: next.helper ?? this.state.helper };
    for (const listener of this.listeners) {
      listener();
    }
  }

  private settle(result: Reply<unknown>, test = false) {
    const ticket = ticketOf(result);
    const rehearsal = rehearsalResult(result.data);
    if (rehearsal && rehearsal.synthetic !== syntheticSource(this.target.id)) {
      this.set({ phase: "unknown", problem: "remote.lost" });
      return;
    }
    const helper = result.capabilities?.helper === true;
    const route = result.data as Pick<State, "transport" | "fallback"> | null;
    const transport =
      route?.transport === "helper" || route?.transport === "sftp"
        ? route.transport
        : undefined;
    const fallback =
      route?.fallback === "consent" || route?.fallback === "unsupported"
        ? route.fallback
        : undefined;
    if (result.phase === "disabled") {
      this.set({ phase: "disabled" });
      return;
    }
    if (result.phase === "ready" && ticket && !result.error && !test) {
      if (this.state.phase !== "ready" || this.state.ticket !== ticket) {
        this.set({
          phase: "ready",
          ticket,
          transport,
          fallback,
          helper,
          rehearsal,
        });
      }
      return;
    }
    if (
      (result.phase === "connecting" || result.phase === "checkingDirectory") &&
      ticket
    ) {
      this.set({ phase: "connecting", ticket });
      return;
    }
    if (result.phase === "disconnected" && !result.error && !ticket) {
      this.set({
        phase: "disconnected",
        passed: test,
        rehearsal,
        helper,
        transport,
        fallback,
        problem: this.state.phase === "ready" ? "remote.lost" : undefined,
      });
      return;
    }
    this.set({
      phase: "disconnected",
      helper,
      problem:
        result.phase === "idleExpired"
          ? "remote.expired"
          : remoteError(result.error),
    });
  }

  async status() {
    const { phase, ticket } = this.state;
    if (this.polling || this.reads || phase === "disconnecting") {
      return;
    }
    const epoch = this.epoch;
    this.polling = true;
    try {
      const result = await request(this.target, { op: "status" }, ticket);
      // A status request begun during opening can finish after the handshake.
      if (
        epoch !== this.epoch ||
        this.state.phase !== phase ||
        this.state.ticket !== ticket
      ) {
        return;
      }
      if (
        this.openingEpoch === epoch &&
        (phase === "connecting" || phase === "testing")
      ) {
        // The original command owns its final result. Poll only to obtain
        // the cancellation token before the handshake returns.
        if (!ticket && result.phase === "connecting" && ticketOf(result)) {
          this.set({ phase, ticket: ticketOf(result) });
        }
        return;
      }
      if (ticket && result.phase === "ready" && result.generation !== ticket) {
        throw new Error("SSH_STALE_CONNECTION");
      }
      this.settle(result);
    } catch (error) {
      if (
        epoch === this.epoch &&
        this.state.phase === phase &&
        this.openingEpoch !== epoch
      ) {
        this.set({ phase: "unknown", problem: remoteError(error) });
      }
    } finally {
      this.polling = false;
    }
  }

  async start(
    op: "test" | "connect",
    standard = false,
    mode: Mode = "auto",
    execute = false
  ) {
    if (this.state.phase !== "disconnected") {
      return;
    }
    const epoch = ++this.epoch;
    this.openingEpoch = epoch;
    this.set({ phase: op === "connect" ? "connecting" : "testing" });
    try {
      const result = await request(this.target, {
        op,
        ...(op === "connect" && standard ? { standard } : {}),
        ...(mode === "auto" ? {} : { mode }),
        ...(execute ? { execute } : {}),
      });
      if (epoch === this.epoch) {
        this.settle(result, op === "test");
      }
    } catch (error) {
      if (epoch === this.epoch) {
        const problem = remoteError(error);
        this.set({
          phase: problem === "live.cancelled" ? "disconnected" : "unknown",
          problem,
        });
      }
    } finally {
      if (this.openingEpoch === epoch) {
        this.openingEpoch = -1;
      }
    }
  }

  async disconnect() {
    if (isWriting(this.target.id)) {
      return;
    }
    const { ticket } = this.state;
    if (!ticket) {
      return;
    }
    const epoch = ++this.epoch;
    this.set({ phase: "disconnecting" });
    try {
      const result = await request(this.target, { op: "disconnect" }, ticket);
      if (epoch === this.epoch) {
        this.settle(result);
      }
    } catch (error) {
      if (epoch === this.epoch) {
        this.set({ phase: "unknown", problem: remoteError(error) });
      }
    }
  }

  get idle() {
    return !(this.reads || this.polling);
  }

  // Never enqueue a backlog behind foreground work or a status probe.
  indexIfIdle<T>(ticket: string, signal: AbortSignal) {
    if (!this.idle) {
      return undefined;
    }
    return this.read<T>({ op: "indexStep" }, ticket, signal);
  }

  private acceptRead(
    result: Reply<unknown>,
    epoch: number,
    ticket: string,
    signal: AbortSignal,
    refresh: boolean,
    modifying: boolean,
    snapshot?: string
  ) {
    if (epoch !== this.epoch || this.state.ticket !== ticket) {
      throw new Error("SSH_STALE_CONNECTION");
    }
    if (result.phase !== "ready" || result.generation !== ticket) {
      ++this.epoch;
      if (modifying || result.phase === "ready") {
        this.set({ phase: "unknown", problem: modifying ? "write.unknown" : "remote.lost" });
      } else {
        this.settle(result);
      }
      throw new Error("SSH_STALE_CONNECTION");
    }
    if (result.error) {
      throw new Error(result.error);
    }
    if (signal.aborted) {
      throw new DOMException("Cancelled", "AbortError");
    }
    if (
      typeof result.snapshotId !== "string" ||
      !result.snapshotId ||
      (!refresh &&
        (result.snapshotId !== snapshot || snapshot !== this.snapshotId))
    ) {
      throw new Error("SSH_STALE_SNAPSHOT");
    }
    this.snapshotId = result.snapshotId;
  }

  // Serialize requests to the single lab reader. Disconnect bypasses the queue.
  read<T>(action: Read, ticket: string, signal: AbortSignal, onProgress?: (name: string) => void): Promise<T> {
    const epoch = this.epoch;
    const refresh = action.op === "refresh" || action.op === "refreshTitles";
    const modifying = action.op === "edit" || action.op === "deleteTurns" || action.op === "restore";
    const snapshot = refresh ? undefined : this.snapshotId;
    const valid = () =>
      !signal.aborted &&
      epoch === this.epoch &&
      this.state.phase === "ready" &&
      this.state.ticket === ticket;
    const run = async () => {
      if (!valid()) {
        throw new Error("SSH_STALE_CONNECTION");
      }
      try {
        if (refresh) {
          this.snapshotId = undefined;
        }
        if (!refresh && (!snapshot || snapshot !== this.snapshotId)) {
          throw new Error("SSH_STALE_SNAPSHOT");
        }
        const result = await request<T>(this.target, action, ticket, snapshot, onProgress);
        this.acceptRead(result, epoch, ticket, signal, refresh, modifying, snapshot);
        return result.data;
      } catch (error) {
        if (
          epoch === this.epoch &&
          this.state.ticket === ticket &&
          terminalError(error)
        ) {
          ++this.epoch;
          this.set({
            phase: "unknown",
            problem: modifying ? "write.unknown" : remoteError(error),
          });
        }
        throw error;
      }
    };
    this.reads++;
    const result = this.tail.then(run).finally(() => {
      this.reads--;
    });
    this.tail = result.then(
      () => undefined,
      () => undefined
    );
    return result;
  }
}

function rehearsal(
  id: string,
  label: string,
  previewRevision: number
): LabSource {
  return {
    id,
    label,
    previewRevision,
    kind: "ssh",
    canBrowse: true,
    canEdit: false,
    canManageMetadata: false,
    localTools: false,
    distro: id.startsWith("ssh-direct-") ? "MemoryForge-Lab-A" : "",
    home: id.startsWith("ssh-direct-")
      ? "/home/mf-test/.codex"
      : "/preview/.codex",
    inactiveError: "SSH_NOT_CONNECTED",
  };
}

function initialTarget(): LabSource {
  const saved = sessionStorage.getItem("ssh-lab-target") ?? "";
  const [id, revision] = saved.split(":");
  if (
    (id.startsWith("ssh-preview-") ||
      id.startsWith("ssh-live-") ||
      id.startsWith("ssh-plan-") ||
      id.startsWith("ssh-direct-")) &&
    Number.isSafeInteger(Number(revision)) &&
    Number(revision) > 0
  ) {
    if (id.startsWith("ssh-live-")) {
      return {
        ...rehearsal(id, `SSH · ${id.slice(-8)}`, Number(revision)),
        home: "",
      };
    }
    if (id.startsWith("ssh-plan-")) {
      return {
        ...rehearsal(id, `Offline · ${id.slice(-8)}`, Number(revision)),
        home: "",
      };
    }
    return rehearsal(
      id,
      id.startsWith("ssh-direct-")
        ? "Lab-A · 127.0.0.1:22222"
        : `Offline · ${id.slice(-8)}`,
      Number(revision)
    );
  }
  return LAB_SOURCES.find((x) => x.id === saved) ?? LAB_SOURCES[0];
}

export function liveId(row: DirectProfile) {
  return row.id.replace("ssh-direct-", "ssh-live-");
}

export function useRemoteLab(
  enabled: boolean,
  simulations: boolean,
  revoke: () => void,
  browse: (id: string) => void
) {
  const registry = useDirectProfiles(enabled);
  const [connection, setConnection] = useState(
    () => new Connection(revoke, initialTarget())
  );
  const target = connection.target;
  const switchingNow = useRef(false);
  const [switching, setSwitching] = useState(false);
  function setTarget(next: LabSource) {
    if (!(switchingNow.current || isWriting(target.id))) {
      setConnection(new Connection(revoke, next));
    }
  }
  async function connectSaved(row: DirectProfile) {
    if (
      isWriting(target.id) ||
      !enabled || !row.savedTrust ||
      switchingNow.current ||
      !row.id.startsWith("ssh-direct-")
    ) {
      return false;
    }
    const id = liveId(row);
    switchingNow.current = true;
    setSwitching(true);
    try {
      if (connection.snapshot().phase === "ready") {
        if (target.id === id && target.previewRevision === row.revision) {
          browse(id);
          return true;
        }
        await connection.disconnect();
      }
      if (connection.snapshot().phase !== "disconnected") {
        return false;
      }
      const next = new Connection(revoke, {
        ...rehearsal(id, row.label, row.revision),
        home: row.codexHome ?? "~/.codex",
      });
      sessionStorage.setItem("ssh-lab-target", `${id}:${row.revision}`);
      setConnection(next);
      await next.status();
      if (next.snapshot().phase !== "disconnected") {
        return false;
      }
      await next.start("connect", false, "sftp");
      if (next.snapshot().phase !== "ready") {
        return false;
      }
      browse(id);
      return true;
    } finally {
      switchingNow.current = false;
      setSwitching(false);
    }
  }
  const state = useSyncExternalStore(connection.subscribe, connection.snapshot);
  useEffect(() => {
    if (!enabled) {
      return;
    }
    if (!(simulations || connection.target.id.startsWith("ssh-live-"))) {
      connection.skipLabTarget();
      return;
    }
    if (state.phase === "checking") {
      connection.status();
    }
    const opening = state.phase === "connecting" || state.phase === "testing";
    if (state.phase !== "ready" && !opening) {
      return;
    }
    const timer = window.setInterval(
      () => {
        connection.status();
      },
      opening ? 250 : 5000
    );
    return () => window.clearInterval(timer);
  }, [connection, enabled, simulations, state.phase]);
  const disabled = state.phase === "disabled";
  return {
    connection,
    registry,
    simulations,
    panelVisible: enabled && (simulations || target.id.startsWith("ssh-live-")),
    panelTitle: simulations ? ("remote.title" as const) : ("live.connection" as const),
    labTargets: simulations ? LAB_SOURCES : [],
    connectSaved,
    switching,
    target,
    live(id: string, revision: number, label: string, home: string | null) {
      if (
        connection.snapshot().phase !== "disconnected" ||
        !id.startsWith("ssh-direct-")
      ) {
        return;
      }
      const next = rehearsal(
        id.replace("ssh-direct-", "ssh-live-"),
        label,
        revision
      );
      sessionStorage.setItem("ssh-lab-target", `${next.id}:${revision}`);
      setTarget({ ...next, home: home ?? "~/.codex" });
    },
    planned(id: string, revision: number, label: string, home: string | null) {
      if (
        connection.snapshot().phase !== "disconnected" ||
        !id.startsWith("ssh-direct-")
      ) {
        return;
      }
      const next = rehearsal(
        id.replace("ssh-direct-", "ssh-plan-"),
        label,
        revision
      );
      sessionStorage.setItem("ssh-lab-target", `${next.id}:${revision}`);
      setTarget({ ...next, home: home ?? "/preview/.codex" });
    },
    preview(id: string, label: string, revision: number) {
      if (
        connection.snapshot().phase !== "disconnected" ||
        !id.startsWith("ssh-direct-")
      ) {
        return;
      }
      const next = rehearsal(
        id.replace("ssh-direct-", "ssh-preview-"),
        label,
        revision
      );
      sessionStorage.setItem("ssh-lab-target", `${next.id}:${revision}`);
      setTarget(next);
    },
    managed(id: string, revision: number) {
      if (
        connection.snapshot().phase !== "disconnected" ||
        !id.startsWith("ssh-direct-")
      ) {
        return;
      }
      sessionStorage.setItem("ssh-lab-target", `${id}:${revision}`);
      setTarget(rehearsal(id, "Lab-A · mf-test@127.0.0.1:22222", revision));
    },
    choose(id: string) {
      if (connection.snapshot().phase !== "disconnected") {
        return;
      }
      const next = LAB_SOURCES.find((x) => x.id === id);
      if (!next) {
        return;
      }
      sessionStorage.setItem("ssh-lab-target", next.id);
      setTarget(next);
    },
    state,
    badge: disabled ? ("ssh.labMode" as const) : ("remote.badge" as const),
    description: disabled
      ? ("ssh.labDescription" as const)
      : ("remote.description" as const),
  };
}
