import { useEffect, useState, useSyncExternalStore } from "react";
import { useDesktop } from "@/features/desktop/provider";
import type { RemoteChange } from "./remote-lab";

const changed = "mf-write-state";
const running = new Set<string>();
const safeId = /^[a-f0-9-]{1,64}$/i;
const unavailable = "storage-unavailable";
const keyFor = (source: string) => `mf-write-v1:${source}`;

function current(source: string) {
  try {
    return localStorage.getItem(keyFor(source));
  } catch {
    return unavailable;
  }
}

function subscribe(notify: () => void) {
  window.addEventListener(changed, notify);
  window.addEventListener("storage", notify);
  return () => {
    window.removeEventListener(changed, notify);
    window.removeEventListener("storage", notify);
  };
}

function clear(source: string, value: string) {
  if (current(source) === value) {
    localStorage.removeItem(keyFor(source));
    window.dispatchEvent(new Event(changed));
  }
}

// One unresolved operation per saved profile. Never persist the request,
// message, credentials, remote file path or a replayable operation.
export function beginWrite(source: string, thread: string, change: RemoteChange) {
  if (running.has(source) || current(source) !== null) {
    throw new Error("WritePending");
  }
  const id = safeId.test(thread) ? thread : change.key;
  if (!safeId.test(id)) {
    throw new Error("WriteStorage");
  }
  const release = change.op === "edit" && change.release;
  const value = JSON.stringify({ id, release: Boolean(release), at: Date.now() });
  try {
    localStorage.setItem(keyFor(source), value);
  } catch {
    throw new Error("WriteStorage");
  }
  running.add(source);
  return (confirmed: boolean) => {
    running.delete(source);
    if (confirmed) {
      clear(source, value);
    }
    window.dispatchEvent(new Event(changed));
  };
}

function summary(value: string) {
  try {
    const { id, release, at } = JSON.parse(value);
    if (typeof id === "string" && safeId.test(id) && Number.isSafeInteger(at)) {
      return { id, release: release === true, time: new Date(at).toLocaleString() };
    }
  } catch {
    // A damaged marker must never enable an automatic retry.
  }
  return { id: "?", release: true, time: "" };
}

export function RecoveryNotice({ source }: { source: string }) {
  const { t } = useDesktop();
  const value = useSyncExternalStore(subscribe, () =>
    running.has(source) ? null : current(source)
  );
  const [failed, setFailed] = useState(false);
  if (value === null || !source.startsWith("ssh-live-")) {
    return null;
  }
  if (value === unavailable || failed) {
    return <p role="alert">{t("remote.WriteStorage")}</p>;
  }
  const entry = summary(value);
  return (
    <div className="my-2 grid gap-1 break-all rounded border border-[var(--line-strong)] p-2 text-[var(--forge-fg)] text-xs" role="alert">
      <strong>{t("remote.WritePending")}</strong>
      <span>{entry.time} · {entry.id}</span>
      {entry.release && <span>{t("remote.checkArchive")}</span>}
      <span>{t("remote.checkReceipt")}</span>
      <button
        className="hud-btn"
        onClick={() => {
          try {
            clear(source, value);
          } catch {
            setFailed(true);
          }
        }}
        type="button"
      >
        {t("remote.acknowledge")}
      </button>
    </div>
  );
}

export function ReleaseProgress() {
  const { t } = useDesktop();
  const [start] = useState(() => performance.now());
  const [elapsed, setElapsed] = useState(0);
  useEffect(() => {
    const timer = window.setInterval(() => {
      setElapsed(Math.floor((performance.now() - start) / 1000));
    }, 1000);
    return () => window.clearInterval(timer);
  }, [start]);
  return (
    <span role="status">
      {t("remote.releaseWait")}{" "}
      {elapsed < 60
        ? t("remote.releaseEstimate", { count: 60 - elapsed })
        : t("remote.releaseReceipt", { count: elapsed })}
    </span>
  );
}
