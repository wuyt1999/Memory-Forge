import { History } from "lucide-react";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useDesktop } from "@/features/desktop/provider";
import type { SessionDetail, TimelineBlock } from "@/features/desktop/types";
import { type RemoteChange, remoteError } from "./remote-lab";
import {
  eligibleMessage,
  type RemoteActions,
  withinLimit,
} from "./remote-message-actions";
import { beginWrite, ReleaseProgress } from "./write-recovery";
import { useWriteProbe } from "./remote-write-probe";

export interface LastWrite {
  after?: string;
  before?: string;
  scope: string;
}

interface Receipt {
  backups: string[];
  backupTimes?: number[];
  digest: string;
  revision?: { before: string; modified: number };
}
function validateProof(change: RemoteChange, result: Receipt) {
  const before = change.digest ?? result.revision?.before;
  if (
    !(before && result.backups.includes(before) && result.digest) ||
    result.digest === before ||
    (change.op === "restore" && result.digest !== change.backup)
  ) {
    throw new Error("HelperFailed");
  }
}

function compareVersion(last: LastWrite, current: Receipt) {
  if (!last.before) {
    return "write.unknown";
  }
  if (current.digest === last.before) {
    return "write.old";
  }
  if (!last.after || current.digest !== last.after) {
    return "write.changed";
  }
  return current.backups.includes(last.before) ? undefined : "write.backups";
}

function uncertainWrite(code: unknown) {
  return ![
    "WritePending",
    "WriteStorage",
    "SessionOwner",
    "DirectoryMode",
    "FileMode",
    "FileLinks",
    "SessionRoot",
    "ProjectionConflict",
    "ReleaseBusy",
    "ReleaseRelated",
    "ReleaseStopped",
    "ReleaseUnavailable",
    "SessionMetadata",
    "BackupMode",
    "SessionPath",
    "Active",
    "Denied",
    "Ambiguous",
    "Changed",
    "InvalidRecording",
    "Limit",
  ].includes(String(code));
}

async function verifiedWrite(
  source: string,
  thread: string,
  change: RemoteChange,
  submit: () => Promise<Receipt>
) {
  const finish = beginWrite(source, thread, change);
  let confirmed = false;
  try {
    const result = await submit();
    validateProof(change, result);
    confirmed = true;
    return result;
  } catch (error) {
    confirmed = !writeFailure(error).uncertain;
    throw error;
  } finally {
    finish(confirmed);
  }
}

interface Draft {
  block: TimelineBlock;
  blocked?: boolean;
  content: { current: string };
  error?: string;
}

function errorCode(err: unknown) {
  return err instanceof Error ? err.message : err;
}

function writeFailure(err: unknown) {
  const code = errorCode(err);
  const uncertain = code !== "SSH_CANCELLED" && uncertainWrite(code);
  return {
    uncertain,
    blocked:
      uncertain ||
      code === "ReleaseStopped" ||
      code === "Changed" ||
      code === "SSH_STALE_SNAPSHOT",
  };
}

export function RemoteIntegrity({
  editSlot,
  register,
  last,
  remember,
  ready,
  refresh,
  reload,
}: {
  reload: () => void;
  register: (actions: RemoteActions | null) => void;
  editSlot: HTMLDivElement | null;
  last: LastWrite | null;
  remember: (value: LastWrite) => void;
  ready: boolean;
  refresh: () => void;
}) {
  const {
    remote,
    dispatch,
    state: { sessionDetail, selectedSessionKey, sessions },
    t,
  } = useDesktop();
  const [busy, setBusy] = useState(false);
  const [receipt, setReceipt] = useState<Receipt | null>(null);
  const [error, setError] = useState("");
  const pending = useRef<AbortController | null>(null);
  useEffect(() => () => pending.current?.abort(), []);
  const ticket = remote.state.ticket;
  const [selection, setSelection] = useState<TimelineBlock>();
  const key = selectedSessionKey;
  const available =
    remote.target.id.startsWith("ssh-live-") &&
    ticket &&
    sessionDetail &&
    key &&
    key === sessionDetail.sessionKey &&
    sessions.find((r) => r.sessionKey === key)?.sourceLabel !== "Zstd";
  const [draft, setDraft] = useState<Draft | null>(null);
  const probe = useWriteProbe(draft?.content, key, busy);
  const threadId = sessionDetail?.sessionId;
  const disabled = !ready || busy || Boolean(receipt) || Boolean(draft);
  const scope = JSON.stringify([
    remote.target.id,
    ticket,
    key,
    sessionDetail?.sessionId,
  ]);
  const connection = remote.connection;
  const inspect = useCallback(
    async (selected?: TimelineBlock) => {
      if (!(ticket && key) || disabled || pending.current) {
        return;
      }
      const controller = new AbortController();
      pending.current = controller;
      setBusy(true);
      setError("");
      setSelection(selected);
      try {
        const data = await connection.read<Receipt>(
          { op: "inspect", key },
          ticket,
          controller.signal
        );
        if (!controller.signal.aborted) {
          setReceipt(data);
        }
      } catch (e) {
        if (!controller.signal.aborted) {
          setError(t(remoteError(e)));
        }
      } finally {
        pending.current = null;
        setBusy(false);
      }
    },
    [connection, key, ticket, disabled, t]
  );
  const editor = useMemo(() => {
    if (!(draft && ticket && key)) {
      return;
    }
    const { block, content } = draft;
    const cancelEdit = () => {
      if (pending.current) {
        return;
      }
      setDraft(null);
      if (draft.blocked) {
        refresh();
      }
    };
    const failed = (err: unknown) => {
      if (remoteError(err) === "remote.active") {
        probe.retry();
        setDraft({ ...draft, error: undefined });
        return;
      }
      const { uncertain, blocked } = writeFailure(err);
      if (uncertain) {
        remember({ scope });
      }
      const key = remoteError(err);
      const error =
        uncertain &&
        key !== "remote.ProjectionPending" &&
        key !== "remote.ReleasePending"
          ? t("write.unknown")
          : t(key);
      const recovery =
        uncertain && (probe.occupied || key === "remote.ReleasePending")
          ? t("remote.releaseRecovery", { id: threadId ?? "" })
          : "";
      setDraft({
        ...draft,
        blocked,
        error: blocked
          ? `${error} ${recovery} ${t("remote.verifyAgain")}`
          : error,
      });
    };
    const writable = ready && (probe.free || probe.occupied);
    const commitEdit = async (value: string) => {
      if (
        !writable ||
        draft.blocked ||
        pending.current ||
        !value.trim() ||
        value === block.content ||
        !withinLimit(value)
      ) {
        return;
      }
      const controller = new AbortController();
      const { signal } = controller;
      pending.current = controller;
      content.current = value;
      setBusy(true);
      try {
        const change: RemoteChange = {
          op: "edit",
          ...(probe.occupied ? { release: true } : {}),
          key,
          role: block.role,
          old: block.content,
          text: value,
        };
        const result = await verifiedWrite(connection.target.id, threadId ?? "", change,
          () => connection.read<Receipt>(change, ticket, signal));
        signal.throwIfAborted();
        remember({
          scope,
          before: result.revision?.before,
          after: result.digest,
        });
        if (result.revision) {
          dispatch({
            type: "updateSession",
            payload: {
              sessionKey: key,
              updates: {
                updatedAt: `${result.revision.modified}000000000`,
                contentMatches: undefined,
                totalContentMatches: undefined,
              },
            },
          });
        }
        setDraft(null);
        connection.resumeMessage = { ticket, key, id: block.id };
        reload();
      } catch (err) {
        if (!signal.aborted) {
          failed(err);
        }
      } finally {
        pending.current = null;
        setBusy(false);
      }
    };
    return {
      block,
      draft: content,
      saving: busy,
      writing: true,
      blocked: !!draft.blocked || !writable,
      release: probe.occupied,
      notice: draft.blocked ? undefined : probe.notice,
      waiting: busy && probe.occupied ? <ReleaseProgress /> : undefined,
      error: draft.error || "",
      syncDraft: (_id: string, value: string) => {
        content.current = value;
      },
      cancelEdit,
      commitEdit,
    };
  }, [
    draft,
    threadId,
    probe,
    dispatch,
    ticket,
    key,
    ready,
    connection,
    scope,
    remember,
    refresh,
    busy,
    reload,
    t,
  ]);
  useLayoutEffect(() => {
    if (!(available && sessionDetail)) {
      return;
    }
    register({
      editor,
      disabled,
      select(block, clear) {
        const index = sessionDetail.blocks
          .filter(eligibleMessage)
          .findIndex(
            (row) =>
              row.id === block.id &&
              row.role === block.role &&
              row.content === block.content
          );
        if (disabled || index < 0) {
          return;
        }
        if (clear) {
          inspect(block);
        } else {
          setError("");
          setDraft({ block, content: { current: block.content } });
        }
      },
    });
    return () => register(null);
  }, [available, sessionDetail, register, disabled, inspect, editor]);
  if (!(available && ticket && sessionDetail)) {
    return null;
  }
  return (
    <div className="mt-2">
      {editSlot &&
        createPortal(
          <button
            className="hud-btn text-[var(--cyan-fg)]"
            disabled={disabled}
            onClick={() => inspect()}
            title={t("remote.editRecords")}
            type="button"
          >
            <History aria-hidden="true" className="size-3" />
            {t("remote.editRecords")}
          </button>,
          editSlot
        )}
      {error &&
        (editSlot ? (
          createPortal(
            <div
              className="absolute top-11 right-2 z-30 max-w-sm rounded bg-[var(--bg-panel)] p-2 text-[var(--crimson-fg)] text-xs"
              role="alert"
            >
              {error}
              <button
                className="hud-btn"
                onClick={() => setError("")}
                type="button"
              >
                {t("trust.close")}
              </button>
            </div>,
            editSlot
          )
        ) : (
          <p role="alert">{error}</p>
        ))}
      {receipt && (
        <ChangeDialog
          close={() => setReceipt(null)}
          comparison={
            last?.scope === scope ? compareVersion(last, receipt) : undefined
          }
          detail={sessionDetail}
          receipt={receipt}
          record={(after) => remember({ scope, before: receipt.digest, after })}
          refresh={refresh}
          reload={reload}
          selection={selection}
          ticket={ticket}
        />
      )}
    </div>
  );
}

function backupTime(ms?: number) {
  if (!ms) {
    return null;
  }
  return ` · ${new Date(ms).toLocaleString()}`;
}

function ChangeDialog({
  selection,
  comparison,
  record,
  detail,
  receipt,
  ticket,
  close,
  refresh,
  reload,
}: {
  selection?: TimelineBlock;
  comparison?: ReturnType<typeof compareVersion>;
  record: (after?: string) => void;
  detail: SessionDetail;
  receipt: Receipt;
  ticket: string;
  close: () => void;
  reload: () => void;
  refresh: () => void;
}) {
  const { remote, t } = useDesktop();
  const probe = useWriteProbe(receipt, detail.sessionKey);
  const clear = Boolean(selection);
  const [backup, setBackup] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState("");
  const [uncertain, setUncertain] = useState(false);
  const pending = useRef<AbortController | null>(null);
  useEffect(() => () => pending.current?.abort(), []);
  const block = selection;
  const valid = clear
    ? !!block && detail.blocks.includes(block)
    : receipt.backups.includes(backup);
  const finish = () => {
    if (busy) {
      return;
    }
    close();
    if (problem) {
      refresh();
    }
  };
  function buildChange(): RemoteChange {
    const shared = { key: detail.sessionKey, digest: receipt.digest };
    return block
      ? {
          ...shared,
          op: "edit",
          role: block.role,
          old: block.content,
          text: "",
          clear: true,
        }
      : { ...shared, op: "restore", backup };
  }
  const canSubmit = Boolean(probe.free && valid && !busy && !problem);
  async function submit() {
    if (!canSubmit || pending.current) {
      return;
    }
    const change = buildChange();
    setBusy(true);
    pending.current = new AbortController();
    try {
      const signal = pending.current.signal;
      const result = await verifiedWrite(remote.target.id, detail.sessionId, change,
        () => remote.connection.read<Receipt>(change, ticket, signal));
      if (pending.current.signal.aborted) {
        return;
      }
      record(result.digest);
      close();
      reload();
    } catch (e) {
      const code = errorCode(e);
      if (code === "SSH_CANCELLED" || pending.current.signal.aborted) {
        return;
      }
      if (code === "Active") {
        probe.retry();
        return;
      }
      if (uncertainWrite(code)) {
        record();
        setUncertain(true);
      }
      setProblem(t(remoteError(e)));
    } finally {
      pending.current = null;
      setBusy(false);
    }
  }
  return (
    <Dialog
      onOpenChange={(open) => {
        if (!open) {
          finish();
        }
      }}
      open
    >
      <DialogContent className="max-w-[680px] rounded-lg border-[var(--line-strong)] bg-[var(--bg-panel)] text-[var(--text-hi)]">
        <DialogHeader>
          <DialogTitle>{t("remote.manage")}</DialogTitle>
        </DialogHeader>
        <DialogBody className="space-y-3 px-5 py-4 text-xs">
          <DialogDescription className="text-[var(--text-mid)]">
            {t("remote.precaution")}
          </DialogDescription>
          <p className="truncate">
            {remote.target.label} · {detail.title}
          </p>
          {!(busy || problem) && probe.notice}
          {comparison && !problem && <p role="alert">{t(comparison)}</p>}
          <fieldset
            className="grid min-w-0 gap-3"
            disabled={busy || Boolean(problem)}
          >
            {clear ? (
              <>
                <p className="text-[var(--crimson-fg)]">
                  {t("remote.warning")}
                </p>
                <pre className="max-h-52 overflow-auto whitespace-pre-wrap">
                  {block?.content}
                </pre>
              </>
            ) : (
              <>
                <label>
                  {t("remote.operation")}
                  <select
                    className="hud-btn mt-1 w-full bg-[var(--bg-void)]"
                    onChange={(e) => setBackup(e.target.value)}
                    value={backup}
                  >
                    <option value="">{t("remote.change")}</option>
                    {receipt.backups.map((id, index) => (
                      <option key={id} value={id}>
                        {t("remote.backupNumber", { count: index + 1 })}
                        {backupTime(receipt.backupTimes?.[index])}
                      </option>
                    ))}
                  </select>
                </label>
                {backup && <p>{t("remote.replaceAll")}</p>}
                {!receipt.backups.length && <p>{t("remote.noBackups")}</p>}
              </>
            )}
          </fieldset>
          {problem && (
            <p role="alert">
              {problem} {t("remote.verifyAgain")}
            </p>
          )}
          {uncertain && <p role="alert">{t("write.unknown")}</p>}
        </DialogBody>
        <DialogFooter>
          <button
            className="hud-btn"
            disabled={busy}
            onClick={finish}
            type="button"
          >
            {t("trust.close")}
          </button>
          <button
            className="hud-btn text-[var(--cyan-fg)]"
            disabled={!canSubmit}
            onClick={submit}
            type="button"
          >
            {clear ? t("remote.clear") : t("remote.revert")}
          </button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
