import { useEffect, useEffectEvent, useState } from "react";
import { useDesktop } from "@/features/desktop/provider";

import type { Session } from "@/features/desktop/types";

interface Props {
  busy: boolean;
  fallback: boolean;
  loadNext: () => Promise<void>;
  more: boolean;
  pageFailed: boolean;
  sessions: Session[];
  ticket: string;
}

// Mounted once per inventory. A single outstanding operation leaves foreground
// reads at most one header (or one list page) to wait for.
export function ProjectDiscovery({
  busy,
  fallback,
  loadNext,
  more,
  pageFailed,
  sessions,
  ticket,
}: Props) {
  const {
    remote: { connection },
    dispatch,
    t,
  } = useDesktop();
  const [failed, setFailed] = useState<Set<string>>(() => new Set());
  const pending = sessions.find(
    (row) => !(row.cwd || failed.has(row.sessionKey))
  );
  const active = Boolean(pending || (more && !pageFailed));

  const accept = useEffectEvent((key: string, cwd: string) => {
    // A foreground scan can replace the rows. Reconsider this key after it finishes.
    if (busy || !sessions.some((row) => row.sessionKey === key && !row.cwd)) {
      return;
    }
    if (cwd) {
      dispatch({
        type: "updateSession",
        payload: { sessionKey: key, updates: { cwd } },
      });
    } else {
      setFailed((previous) => new Set(previous).add(key));
    }
  });

  const step = useEffectEvent(async (signal: AbortSignal) => {
    if (busy || !connection.idle || !active) {
      return;
    }
    if (!pending) {
      await loadNext();
      return;
    }
    const key = pending.sessionKey;
    try {
      const { cwd } = await connection.read<{ cwd: string }>(
        { op: "project", key },
        ticket,
        signal
      );
      if (!signal.aborted) {
        accept(key, typeof cwd === "string" ? cwd : "");
      }
    } catch {
      if (!signal.aborted) {
        accept(key, "");
      }
    }
  });

  useEffect(() => {
    if (!active) {
      return;
    }
    const controller = new AbortController();
    const { signal } = controller;
    let timer: number;
    async function tick() {
      await step(signal);
      if (!signal.aborted) {
        timer = window.setTimeout(tick, 70);
      }
    }
    timer = window.setTimeout(tick, 350);
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [active]);

  return fallback ? <p role="status">{t("remote.noTitles")}</p> : null;
}
