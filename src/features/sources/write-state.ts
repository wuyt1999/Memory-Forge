import { useSyncExternalStore } from "react";
import type { RemoteChange } from "./remote-lab";

const changed = "mf-write-state";
const stages = [
  "checking",
  "backup",
  "archive",
  "unarchive",
  "recheck",
  "prepare",
  "database",
  "write",
  "verify",
] as const;
type Phase = (typeof stages)[number] | "queued" | "done" | "failed";
interface Job {
  phase: Phase;
  problem?: string;
  title: string;
  token: symbol;
}
const jobs = new Map<string, Job>();

export function isWriting(source: string) {
  const job = jobs.get(source);
  return !!job && job.phase !== "done" && job.phase !== "failed";
}

export function useWriting(source: string) {
  return useSyncExternalStore(subscribe, () => isWriting(source));
}

export function useJob(source: string) {
  return useSyncExternalStore(subscribe, () => jobs.get(source));
}

export function dismiss(source: string) {
  if (!isWriting(source)) {
    jobs.delete(source);
    notifyChange();
  }
}
export const safeId = /^[a-f0-9-]{1,64}$/i;
export const unavailable = "storage-unavailable";
const keyFor = (source: string) => `mf-write-v1:${source}`;

export function current(source: string) {
  try {
    return localStorage.getItem(keyFor(source));
  } catch {
    return unavailable;
  }
}

export function subscribe(notify: () => void) {
  window.addEventListener(changed, notify);
  window.addEventListener("storage", notify);
  return () => {
    window.removeEventListener(changed, notify);
    window.removeEventListener("storage", notify);
  };
}

export function clear(source: string, value: string) {
  if (current(source) === value) {
    localStorage.removeItem(keyFor(source));
    window.dispatchEvent(new Event(changed));
  }
}

// One unresolved operation per saved profile. Never persist the request,
// message, credentials, remote file path or a replayable operation.
export function beginWrite(
  source: string,
  thread: string,
  change: RemoteChange,
  title: string
) {
  if (isWriting(source) || current(source) !== null) {
    throw new Error("WritePending");
  }
  const id = safeId.test(thread) ? thread : change.key;
  if (!safeId.test(id)) {
    throw new Error("WriteStorage");
  }
  const release =
    (change.op === "edit" || change.op === "deleteTurns") && change.release;
  const value = JSON.stringify({
    id,
    release: Boolean(release),
    at: Date.now(),
  });
  try {
    localStorage.setItem(keyFor(source), value);
  } catch {
    throw new Error("WriteStorage");
  }
  // The title and progress live only in memory. Late events cannot
  // overwrite a receipt or a subsequent job on the same connection.
  const token = Symbol("remote write");
  jobs.set(source, { token, phase: "queued", title });
  notifyChange();
  const active = () => jobs.get(source)?.token === token && isWriting(source);
  return {
    progress(name: string) {
      const phase = stages.find((stage) => stage === name);
      if (phase && active()) {
        jobs.set(source, { token, phase, title });
        notifyChange();
      }
    },
    finish(confirmed: boolean, problem?: string) {
      if (!active()) {
        return;
      }
      jobs.set(source, {
        token,
        phase: problem ? "failed" : "done",
        title,
        problem,
      });
      if (confirmed) {
        try {
          clear(source, value);
        } catch {
          // Keep the durable marker for explicit review if storage failed.
        }
      }
      notifyChange();
    },
  };
}

function notifyChange() {
  window.dispatchEvent(new Event(changed));
}
