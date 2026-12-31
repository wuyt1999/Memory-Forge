import { useCallback, useEffect, useMemo, useState } from "react";
import { useDesktop } from "@/features/desktop/provider";
import { remoteError } from "./remote-lab";

type Result =
  | { status: "free" | "occupied" }
  | { status: "recent"; seconds: number }
  | { status: "error"; message: string };

// Scope to one editor instance. Rechecking never retries the user's write.
export function useWriteProbe(
  owner: object | undefined,
  key?: string | null,
  editorBusy = false,
  editing = false,
  canRelease = true
) {
  const { remote, t } = useDesktop();
  const {
    connection,
    state: { ticket },
  } = remote;
  const [attempt, setAttempt] = useState(0);
  const retry = useCallback(() => setAttempt((n) => n + 1), []);
  const [reply, setReply] = useState<{
    owner: object;
    attempt: number;
    result: Result;
  }>();
  useEffect(() => {
    if (editorBusy || !(owner && key && ticket)) {
      return;
    }
    const controller = new AbortController();
    const { signal } = controller;
    let timer: number | undefined;
    const check = async (remaining: number) => {
      if (signal.aborted) {
        return;
      }
      const result = await connection
        .read<Result>({ op: "probe", key, editing }, ticket, signal)
        .catch(
          (error: unknown): Result => ({
            status: "error",
            message: String(error instanceof Error ? error.message : error),
          })
        );
      if (signal.aborted) {
        return;
      }
      setReply({ owner, attempt, result });
      if (
        remaining > 0 &&
        (result.status === "recent" || result.status === "occupied")
      ) {
        const seconds = result.status === "recent" ? result.seconds : 15;
        timer = window.setTimeout(() => check(remaining - 1), seconds * 1000);
      }
    };
    check(2);
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [owner, key, ticket, connection, attempt, editorBusy, editing]);
  const result =
    reply && reply.owner === owner && reply.attempt === attempt
      ? reply.result
      : undefined;
  return useMemo(() => {
    const free = result?.status === "free";
    function describe() {
      switch (result?.status) {
        case "recent":
          return t("remote.recent", { count: result.seconds });
        case "error":
          return t(remoteError(result.message));
        case "free":
          return null;
        case "occupied":
          return t(editing && canRelease ? "remote.releaseNotice" : "remote.occupied");
        default:
          return t("remote.probing");
      }
    }
    return {
      free,
      occupied: result?.status === "occupied",
      retry,
      notice: free ? null : (
        <div className="mt-2 flex flex-wrap items-center gap-2 text-[var(--text-mid)] text-xs">
          <span role="status">{describe()}</span>
          {result && (
            <button className="hud-btn" onClick={retry} type="button">
              {t("remote.recheck")}
            </button>
          )}
        </div>
      ),
    };
  }, [result, retry, t, editing, canRelease]);
}
