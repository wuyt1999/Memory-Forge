import { messagePosition } from "@/features/desktop/write-safety";
import { describeSaveError } from "@/features/desktop/api";
import { useDesktop } from "@/features/desktop/provider";
import type { SessionStatus } from "@/features/desktop/types";

let serial = 0;
interface Target {
  id: string;
  text: string;
}
interface Write {
  batch?: boolean;
  inline?: boolean;
  key: string;
  run: () => Promise<unknown>;
  targets: Target[];
}
function readback(
  partial: string,
  actual: Map<string, string> | undefined,
  targets: Target[]
) {
  if (partial) {
    return "partial";
  }
  if (!actual) {
    return "unread";
  }
  return targets.every((target) => actual.get(messagePosition(target.id)) === target.text)
    ? "verified"
    : "mismatch";
}

// The provider rejects results from retired source generations. Within a
// generation the reducer also checks the active session and operation.
export function useCodexWrite() {
  const { api, dispatch, t } = useDesktop();
  return async ({ key, targets, run, inline, batch }: Write) => {
    const id = ++serial;
    dispatch({
      type: "setSessionStatus",
      payload: {
        tone: "success",
        message: t("write.pending"),
        check: { id, key, result: "pending" },
      },
    });
    let partial = "";
    try {
      const outcome = await run();
      if (batch) {
        const { erased, total, error } = outcome as {
          erased: number;
          total: number;
          error?: string;
        };
        if (error || erased !== total) {
          partial = t("hud.batchErasePartial", {
            erased,
            total,
            error: error ?? "",
          });
        }
      }
    } catch (error) {
      const message = describeSaveError(t("session.saveFailed"), error);
      dispatch({
        type: "finishCodexWrite",
        id,
        status: { tone: "error", message },
      });
      return;
    }
    const [read, history] = await Promise.allSettled([
      api.getSessionDetail("codex", key),
      api.getEditLog("codex", key),
    ]);
    const detail = read.status === "fulfilled" ? read.value : undefined;
    const actual =
      detail &&
      new Map(detail.blocks.map((b) => [messagePosition(b.editTarget || b.id), b.content]));
    const result = readback(partial, actual, targets);
    const ids = new Set(targets.map((target) => messagePosition(target.id)));
    const compacted = detail?.blocks.some(
      (block) =>
        ids.has(messagePosition(block.editTarget || block.id)) &&
        block.sourceMeta?.beforeCompaction === true
    );
    dispatch({
      type: "finishCodexWrite",
      id,
      detail,
      logs: history.status === "fulfilled" ? history.value : undefined,
      clearDraft: inline ? targets[0].id : undefined,
      status: {
        tone: result === "verified" ? "success" : "error",
        message: partial,
        check: {
          id,
          key,
          result,
          compacted,
          logFailed: history.status === "rejected",
        },
      },
    });
  };
}

type Outcome = Exclude<NonNullable<SessionStatus["check"]>["result"], "pending">;

export function CodexWriteWarning({
  result,
  note,
  dismiss,
}: {
  result: Outcome;
  note?: string;
  dismiss: () => void;
}) {
  const { t } = useDesktop();
  if (result === "verified" && !note) {
    return null;
  }
  return (
    <div className="flex shrink-0 items-center gap-2 border-[var(--line-hair)] border-b px-3 py-2 text-xs">
      <p className="flex-1 text-[var(--amber-fg)]" role="alert">
        {result !== "verified" && t(`write.${result}`)} {note}
      </p>
      <button aria-label={t("write.dismiss")} className="hud-btn" onClick={dismiss} type="button">
        ×
      </button>
    </div>
  );
}
