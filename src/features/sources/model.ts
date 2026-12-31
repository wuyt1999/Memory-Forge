export interface SessionSource {
  canBrowse?: boolean;
  canEdit: boolean;
  canManageMetadata?: boolean;
  id: string;
  kind: "local" | "mock" | "ssh";
  label: string;
  localTools: boolean;
}

export interface LabSource extends SessionSource {
  distro: string;
  home: string;
  inactiveError: string;
  previewRevision?: number;
}

const readOnlyLab = {
  kind: "ssh",
  canBrowse: true,
  canEdit: false,
  canManageMetadata: false,
  localTools: false,
} as const;

export const LAB_SOURCES: readonly LabSource[] = [
  {
    ...readOnlyLab,
    id: "ssh-lab-a",
    label: "MF-Lab-A",
    distro: "MemoryForge-Lab-A",
    home: "/home/mf-test/.codex",
    inactiveError: "LabInactive",
  },
  {
    ...readOnlyLab,
    id: "ssh-lab-b",
    label: "MF-Lab-B",
    distro: "MemoryForge-Lab-B",
    home: "/home/mf-helper/.codex",
    inactiveError: "LabBInactive",
  },
];
export function isLab(id?: string | null) {
  return (
    id?.startsWith("ssh-live-") ||
    id?.startsWith("ssh-direct-") ||
    id?.startsWith("ssh-plan-") ||
    id?.startsWith("ssh-preview-") ||
    LAB_SOURCES.some((source) => source.id === id)
  );
}

// Keep "local" bound to existing Dev fixtures and their saved tabs.
export const DEV_LOCAL = "dev-local";

export function localProbeSource(id: string, snapshot?: Pick<import("../desktop/types").DesktopSnapshot, "personal" | "devLocal"> | null) {
  return id === DEV_LOCAL || (id === "local" && !!snapshot?.personal && !snapshot.devLocal);
}

export const LOCAL_SOURCE: SessionSource = {
  id: "local",
  kind: "local",
  label: "",
  canEdit: true,
  localTools: true,
};

export function detailKey(
  sourceId: string,
  platform: string,
  sessionKey: string
) {
  return JSON.stringify([sourceId, platform, sessionKey]);
}

const readCommands = new Set([
  "dashboard_summary",
  "session_list",
  "session_detail",
  "session_edit_log",
]);

const metadataCommands = new Set([
  "session_set_alias",
  "session_toggle_flag",
  "session_batch_set_flag",
]);

const mutations = new Set([
  "session_edit_message",
  "session_restore_message",
  "session_erase_messages",
  "session_turn_plan",
  "session_delete_turns",
  "session_delete_edit_log",
  "session_clear_edit_logs",
]);

// P1 snapshots may omit these capabilities for local and simulated sources.
// SSH permissions must always be explicit.
export function canBrowse(source: SessionSource) {
  return source.canBrowse ?? source.kind !== "ssh";
}

export function permits(source: SessionSource, command: string) {
  // The dedicated SSH Lab uses ssh_lab_remote exclusively.
  if (isLab(source.id) || !canBrowse(source)) {
    return false;
  }
  if (command === "session_local_probe") {
    return (source.id === DEV_LOCAL || source.id === "local") && source.canEdit;
  }
  if (command === "codex_export_copy") {
    return source.kind === "local";
  }
  if (metadataCommands.has(command)) {
    return source.canManageMetadata ?? source.kind !== "ssh";
  }
  if (readCommands.has(command)) {
    return true;
  }
  if (mutations.has(command)) {
    return source.canEdit;
  }
  return source.kind === "local" && source.localTools;
}

export function sourceCapabilities(snapshot?: {
  isolated?: boolean;
  sshLab?: boolean;
  liveSsh?: boolean;
  simulations?: boolean;
} | null) {
  return {
    live: snapshot?.liveSsh ?? Boolean(snapshot?.isolated && snapshot.sshLab),
    simulations: snapshot?.simulations ?? Boolean(snapshot?.isolated),
  };
}
