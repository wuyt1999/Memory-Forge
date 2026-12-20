import type { DesktopSnapshot } from "@/features/desktop/types";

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

export function readOnlyCodex(platform?: string | null, key?: string | null) {
  return (
    platform === "codex" &&
    Boolean(key?.endsWith(".jsonl.zst") || nativeCodexArchive(platform, key))
  );
}
