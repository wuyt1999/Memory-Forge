import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useRef, useState } from "react";
import type { MessageKey } from "@/features/desktop/i18n";

export interface DirectInput {
  authentication: "agent" | "keyFile";
  cache: "strict" | "memory";
  codexHome: string | null;
  host: string;
  identitiesOnly?: boolean;
  identityFile?: string;
  importedFrom?: string;
  label: string;
  port: number;
  serverAliveCountMax?: number;
  serverAliveInterval?: number;
  user: string;
}
export interface DirectProfile extends DirectInput {
  id: string;
  revision: number;
  savedTrust?: boolean;
}

type Change =
  | { op: "list" }
  | { op: "create"; input: DirectInput }
  | { op: "update"; id: string; revision: number; input: DirectInput }
  | { op: "delete"; id: string; revision: number };

const errors = new Map<string, MessageKey>([
  ["SSH_DIRECT_INVALID", "direct.invalid"],
  ["SSH_DIRECT_STORAGE", "direct.storage"],
  ["SSH_DIRECT_CONFLICT", "ssh.conflict"],
  ["SSH_DIRECT_LIMIT", "ssh.limit"],
  ["SSH_DIRECT_DUPLICATE", "direct.duplicate"],
]);

export function useDirectProfiles(enabled = true) {
  const [rows, setRows] = useState<DirectProfile[]>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<MessageKey | null>(null);
  const pending = useRef(false);
  const apply = useCallback(async (request: Change) => {
    if (pending.current) {
      return false;
    }
    pending.current = true;
    setBusy(true);
    setError(null);
    try {
      const result = await invoke<DirectProfile[]>("ssh_direct_profiles", {
        request,
      });
      if (!Array.isArray(result)) {
        throw new Error("SSH_DIRECT_STORAGE");
      }
      setRows(result);
      return true;
    } catch (reason) {
      const code = reason instanceof Error ? reason.message : String(reason);
      setError(errors.get(code) ?? "direct.storage");
      return false;
    } finally {
      pending.current = false;
      setBusy(false);
    }
  }, []);
  useEffect(() => {
    if (enabled) {
      apply({ op: "list" });
    }
  }, [apply, enabled]);
  function markTrust(id: string, revision: number, savedTrust: boolean) {
    setRows((old) =>
      old?.map((row) =>
        row.id === id && row.revision === revision
          ? { ...row, savedTrust }
          : row
      )
    );
  }
  return { rows, busy, error, apply, markTrust, clear: () => setError(null) };
}
