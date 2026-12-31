import { useState, useSyncExternalStore } from "react";
import { useDesktop } from "@/features/desktop/provider";
import {
  clear,
  current,
  dismiss,
  isWriting,
  safeId,
  subscribe,
  unavailable,
  useJob,
} from "./write-state";

function summary(value: string) {
  try {
    const { id, release, at } = JSON.parse(value);
    if (typeof id === "string" && safeId.test(id) && Number.isSafeInteger(at)) {
      return {
        id,
        release: release === true,
        time: new Date(at).toLocaleString(),
      };
    }
  } catch {
    // A damaged marker must never enable an automatic retry.
  }
  return { id: "?", release: true, time: "" };
}

export function RecoveryNotice({ source }: { source: string }) {
  const { t } = useDesktop();
  const value = useSyncExternalStore(subscribe, () =>
    isWriting(source) ? null : current(source)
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
    <div
      className="my-2 grid gap-1 break-all rounded border border-[var(--line-strong)] p-2 text-[var(--forge-fg)] text-xs"
      role="alert"
    >
      <strong>{t("remote.WritePending")}</strong>
      <span>
        {entry.time} · {entry.id}
      </span>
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

function Reason({ message }: { message: string }) {
  const { t } = useDesktop();
  const [expanded, setExpanded] = useState(false);
  return (
    <div>
      <button
        aria-expanded={expanded}
        onClick={() => setExpanded(!expanded)}
        type="button"
      >
        {t("remote.reason")}
      </button>
      {expanded && <p>{message}</p>}
    </div>
  );
}

export function WriteStatus({ source }: { source: string }) {
  const { t } = useDesktop();
  const job = useJob(source);
  if (!job) {
    return null;
  }
  const running = isWriting(source);
  return (
    <div
      className="my-2 grid gap-1 rounded border border-[var(--line-strong)] p-2 text-xs"
      role="status"
    >
      <strong className="truncate" title={job.title}>
        {job.title}
      </strong>
      <span
        className={
          job.problem ? "text-[var(--crimson-fg)]" : "text-[var(--cyan-fg)]"
        }
      >
        {t(`remote.stage.${job.phase}`)}
      </span>
      {job.problem && <Reason key={job.problem} message={job.problem} />}
      {!running && (
        <button
          className="hud-btn"
          onClick={() => dismiss(source)}
          type="button"
        >
          {t("remote.dismiss")}
        </button>
      )}
    </div>
  );
}

export function ReleaseProgress() {
  const { remote, t } = useDesktop();
  const job = useJob(remote.target.id);
  return (
    <span role="status">
      {job && t(`remote.stage.${job.phase}`)} {t("remote.releaseWait")}
    </span>
  );
}
