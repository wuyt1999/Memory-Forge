import type { DesktopSnapshot, SessionDetail } from "@/features/desktop/types";

export function hasBackupWrite(
  snapshot: DesktopSnapshot | null,
  platform: string | null | undefined
): boolean {
  return Boolean(
    platform && snapshot?.backupWritePlatforms?.includes(platform)
  );
}

const ARCHIVE_DIR = /(?:^|[\\/])archived_sessions[\\/]/;

export function nativeCodexArchive(
  platform?: string | null,
  key?: string | null
) {
  return platform === "codex" && ARCHIVE_DIR.test(key ?? "");
}

export function packedCodex(detail?: SessionDetail | null) {
  return detail?.platform === "codex" &&
    (detail.sessionKey.endsWith(".jsonl.zst") || detail.blocks[0]?.sourceMeta?.compressed === true);
}

const packedVersion = /::zst:[0-9a-f]{64}::/;

export function messagePosition(target: string) {
  return target.replace(packedVersion, "::zst::");
}

export function readOnlyCodex(platform?: string | null, key?: string | null, detail?: SessionDetail | null) {
  return (
    platform === "codex" &&
    (nativeCodexArchive(platform, key) ||
      (Boolean(packedCodex(detail) || key?.endsWith(".jsonl.zst")) &&
        !detail?.blocks.some((block) => block.editable && packedVersion.test(block.editTarget))))
  );
}
