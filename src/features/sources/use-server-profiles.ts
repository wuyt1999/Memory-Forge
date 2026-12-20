import { invoke } from "@tauri-apps/api/core";
import { useCallback, useRef, useState } from "react";
import type { MessageKey } from "@/features/desktop/i18n";

export interface ProfileInput {
  codexHome: string | null;
  label: string;
  sshAlias: string;
}
export type Profile = ProfileInput & { id: string; revision: number };
export type Scenario = "success" | "authentication" | "timeout" | "interrupted";
export type LabAction = "test" | "connect" | "disconnect";

interface Feedback {
  failed?: boolean;
  message: MessageKey;
  pending?: boolean;
  retry?: LabAction;
}

const messages: Record<string, MessageKey> = {
  SSH_PROFILE_INVALID: "ssh.invalid",
  SSH_PROFILE_CONFLICT: "ssh.conflict",
  SSH_PROFILE_LIMIT: "ssh.limit",
  SSH_PROFILE_DUPLICATE: "ssh.duplicate",
  SSH_LAB_AUTH: "ssh.auth",
  SSH_LAB_TIMEOUT: "ssh.timeout",
  SSH_LAB_INTERRUPTED: "ssh.lost",
};

function describe(error: unknown): MessageKey {
  if (typeof error === "string" && Object.keys(messages).includes(error)) {
    return messages[error];
  }
  return "ssh.error";
}

const wait = (ms: number) =>
  new Promise<void>((resolve) => window.setTimeout(resolve, ms));

// Lives above the keyed workspace. Switching sources must not lose an in-progress
// simulation, or let an older catalog response replace a newer profile list.
export function useServerProfiles(
  isolated: boolean,
  refreshCatalog: () => Promise<void>
) {
  const [profiles, setProfiles] = useState<Profile[] | null>(null);
  const [error, setError] = useState<MessageKey | null>(null);
  const [feedback, setFeedback] = useState<Record<string, Feedback>>({});
  const [saving, setSaving] = useState(false);
  const request = useRef(0);
  const busy = useRef(new Set<string>());
  const update = (id: string, value?: Feedback) =>
    setFeedback((prev) => {
      const next = { ...prev };
      if (value) {
        next[id] = value;
      } else {
        delete next[id];
      }
      return next;
    });

  const list = useCallback(async () => {
    if (!isolated) {
      return;
    }
    const seq = ++request.current;
    try {
      const rows = await invoke<Profile[]>("ssh_profile_list");
      if (seq === request.current) {
        setProfiles(rows);
        setError(null);
      }
    } catch (e) {
      if (seq === request.current) {
        setError(describe(e));
      }
    }
  }, [isolated]);

  const refresh = async () => {
    if (!isolated) {
      return;
    }
    try {
      await Promise.all([list(), refreshCatalog()]);
    } catch {
      setError("ssh.error");
    }
  };

  async function change(
    profile: Profile | null,
    input: ProfileInput | null
  ): Promise<MessageKey | null> {
    if (!isolated || saving || (profile && busy.current.has(profile.id))) {
      return "ssh.error";
    }
    setSaving(true);
    try {
      if (profile) {
        const { id, revision } = profile;
        if (input) {
          await invoke("ssh_profile_update", { id, revision, input });
        } else {
          await invoke("ssh_profile_delete", { id, revision });
        }
        update(id);
      } else if (input) {
        await invoke("ssh_profile_create", { input });
      }
      await refresh();
      return null;
    } catch (e) {
      const message = describe(e);
      if (message === "ssh.conflict") {
        await refresh();
      }
      return message;
    } finally {
      setSaving(false);
    }
  }

  async function progress(id: string, action: LabAction, scenario: Scenario) {
    if (action === "disconnect") {
      update(id, { message: "loading", pending: true });
      return;
    }
    update(id, {
      message: action === "test" ? "ssh.testing" : "ssh.connecting",
      pending: true,
    });
    // Visible phases for local demonstrations only. No network or credential lookup.
    await wait(400);
    if (scenario === "success") {
      update(id, { message: "ssh.verifying", pending: true });
      await wait(320);
    }
  }

  async function simulate(
    profile: Profile,
    action: LabAction,
    scenario: Scenario
  ) {
    const { id, revision } = profile;
    if (!isolated || saving || busy.current.has(id)) {
      return;
    }
    busy.current.add(id);
    let result: Feedback | undefined;
    try {
      await progress(id, action, scenario);
      await invoke("ssh_lab_control", { id, revision, action, scenario });
      result = action === "test" ? { message: "ssh.passed" } : undefined;
    } catch (e) {
      const message = describe(e);
      result = { message, failed: true, retry: action };
      if (message === "ssh.conflict") {
        await list();
      }
    } finally {
      try {
        if (action !== "test") {
          await refreshCatalog();
        }
      } catch {
        setError("ssh.error");
      }
      busy.current.delete(id);
      update(id, result);
    }
  }

  return { profiles, error, feedback, saving, list, refresh, change, simulate };
}
