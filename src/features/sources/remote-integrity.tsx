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
import { type RemoteChange, remoteError, turnLimit } from "./remote-lab";
import {
  eligibleMessage,
  type RemoteActions,
  withinLimit,
} from "./remote-message-actions";
import { ReleaseProgress } from "./write-recovery";
import { beginWrite, useWriting } from "./write-state";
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

const invalidRowPattern = /^InvalidRecordingAt\(([1-9]\d{0,9})\)$/;

function invalidLine(code: unknown) {
  if (typeof code !== "string") {
    return undefined;
  }
  return invalidRowPattern.exec(code)?.[1];
}

function uncertainWrite(code: unknown) {
  if (invalidLine(code) || turnLimit(code)) {
    return false;
  }
  return ![
    "WritePending",
    "WriteStorage",
    "TurnBoundary",
    "ReplayLimit",
    "RecompactFailed",
    "ReplayOpaque",
    "ReplaySegment",
    "ReplayEnvironment",
    "ReplayTimeout",
    "ReplayRequest",
    "ReplaySummary",
    "ReplayNativeResult",
    "TurnSchema",
    "TurnRealtime",
    "TurnCoordinates",
    "ZstdLimit",
    "ZstdUnavailable",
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
  title: string,
  t: ReturnType<typeof useDesktop>["t"],
  submit: (signal: AbortSignal, progress: (name: string) => void) => Promise<Receipt>
) {
  const job = beginWrite(source, thread, change, title);
  try {
    // View cleanup cancels view updates only. A submitted write belongs
    // to the connection until we receive a verified receipt or an error.
    const result = await submit(new AbortController().signal, job.progress);
    validateProof(change, result);
    job.finish(true);
    return result;
  } catch (error) {
    const { uncertain } = writeFailure(error);
    job.finish(!uncertain, writeMessage(t, error, uncertain));
    throw error;
  }
}

interface Draft {
  digest?: string;
  recheck?: boolean;
  block: TimelineBlock;
  blocked?: boolean;
  content: { current: string };
  error?: string;
}

function errorCode(err: unknown) {
  return err instanceof Error ? err.message : err;
}

function writeMessage(
  t: ReturnType<typeof useDesktop>["t"],
  err: unknown,
  uncertain = false
) {
  const limit = turnLimit(err);
  if (limit) {
    return t(limit.key, { count: limit.count });
  }
  const line = invalidLine(errorCode(err));
  if (line) {
    return t("remote.invalidLine", { line });
  }
  const key = remoteError(err);
  if (uncertain && key !== "remote.ProjectionPending" && key !== "remote.ReleasePending") {
    return t("write.unknown");
  }
  return t(key);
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
    state: { sessionDetail, selectedSessionKey },
    t,
  } = useDesktop();
  const [busy, setBusy] = useState(false);
  const [receipt, setReceipt] = useState<Receipt | null>(null);
  const [error, setError] = useState("");
  const pending = useRef<AbortController | null>(null);
  useEffect(() => () => pending.current?.abort(), []);
  const ticket = remote.state.ticket;
  const [selection, setSelection] = useState<TimelineBlock[]>();
  const key = selectedSessionKey;
  const available =
    remote.target.id.startsWith("ssh-live-") &&
    ticket &&
    sessionDetail &&
    key &&
    key === sessionDetail.sessionKey;
  const packed = Boolean(sessionDetail?.remoteView?.packed);
  const [draft, setDraft] = useState<Draft | null>(null);
  const probe = useWriteProbe(draft?.content, key, busy, true, !packed);
  const threadId = sessionDetail?.sessionId;
  const title = sessionDetail?.title ?? "";
  const writing = useWriting(remote.target.id);
  const disabled = !ready || writing || busy || Boolean(receipt) || Boolean(draft);
  const scope = JSON.stringify([
    remote.target.id,
    ticket,
    key,
    sessionDetail?.sessionId,
  ]);
  const connection = remote.connection;
  const inspect = useCallback(
    async (selected?: TimelineBlock[], replacement?: TimelineBlock) => {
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
          if (replacement) {
            setDraft({ block: replacement, content: { current: replacement.content }, digest: data.digest });
          } else {
            setReceipt(data);
          }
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
        setDraft({ ...draft, recheck: true, error: undefined });
        return;
      }
      const { uncertain, blocked } = writeFailure(err);
      if (uncertain) {
        remember({ scope });
      }
      const key = remoteError(err);
      const error = writeMessage(t, err, uncertain);
      const recovery =
        uncertain && (probe.occupied || key === "remote.ReleasePending")
          ? t("remote.releaseRecovery", { id: threadId ?? "" })
          : "";
      setDraft({
        ...draft,
        recheck: true,
        blocked,
        error: blocked
          ? `${error} ${recovery} ${t("remote.verifyAgain")}`
          : error,
      });
    };
    const release = !packed && probe.occupied;
    const writable = ready && (!packed || !!draft.digest) && (probe.free || release);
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
        // Each attempted write consumes the worker's inspection. A manual
        // retry must bind the same version, never silently accept a new one.
        if (draft.recheck && draft.digest) {
          const again = await connection.read<Receipt>({ op: "inspect", key }, ticket, signal);
          signal.throwIfAborted();
          if (again.digest !== draft.digest) throw new Error("Changed");
        }
        const change: RemoteChange = {
          op: "edit",
          ...(release ? { release: true } : {}),
          ...(draft.digest ? { digest: draft.digest } : {}),
          key,
          role: block.role,
          old: block.content,
          text: value,
        };
        const result = await verifiedWrite(connection.target.id, threadId ?? "", change, title, t,
          (signal, progress) => connection.read<Receipt>(change, ticket, signal, progress));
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
      release,
      notice: draft.blocked ? undefined : probe.notice,
      waiting: busy ? <ReleaseProgress /> : undefined,
      error: draft.error || "",
      syncDraft: (_id: string, value: string) => {
        content.current = value;
      },
      cancelEdit,
      commitEdit,
    };
  }, [
    draft,
    packed,
    threadId,
    title,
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
      async deleteTurns(digest, turns, release, recompact = false) {
        if (disabled || !key || pending.current || (release && packed)) { throw new Error("WritePending"); }
        const change: RemoteChange = { op: "deleteTurns", key, digest, turns, ...(recompact ? { recompact } : {}), ...(release ? { release: true } : {}) };
        const controller = new AbortController();
        pending.current = controller;
        setBusy(true);
        try {
          const result = await verifiedWrite(remote.target.id, sessionDetail.sessionId, change, sessionDetail.title, t,
            (signal, progress) => connection.read<Receipt>(change, ticket, signal, progress));
          if (!controller.signal.aborted) {
            remember({ scope, before: digest, after: result.digest });
            reload();
          }
        } catch (e) {
          if (writeFailure(e).uncertain) { remember({ scope, before: digest }); }
          throw e;
        } finally {
          pending.current = null;
          setBusy(false);
        }
      },
      eraseRange(blocks) {
        if (!(blocks.length && blocks.every((b) =>
          sessionDetail.blocks.includes(b) && eligibleMessage(b) && b.content.trim()
        ))) {
          return;
        }
        return inspect(blocks);
      },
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
          inspect([block]);
        } else if (packed) {
          return inspect(undefined, block);
        } else {
          setError("");
          setDraft({ block, content: { current: block.content } });
        }
      },
    });
    return () => register(null);
  }, [available, sessionDetail, register, disabled, inspect, editor, packed, key, ticket, remote.target.id, connection, remember, scope, reload, t]);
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
          packed={packed}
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

function submitLabel(clear: boolean, release: boolean) {
  if (release) {
    return "remote.releaseClear";
  }
  return clear ? "remote.clear" : "remote.revert";
}

function ClearPreview({ selection, detail }: { selection: TimelineBlock[]; detail: SessionDetail }) {
  const { t } = useDesktop();
  const batch = selection.length > 1;
  const preview = selection.map((b) => batch
    ? `#${detail.blocks.indexOf(b) + 1} · ${b.role}\n${b.content}`
    : b.content);
  return (
    <>
      <p className="text-[var(--crimson-fg)]">
        {batch ? t("remote.batchWarning", { count: selection.length }) : t("remote.warning")}
      </p>
      <pre className="max-h-52 overflow-auto whitespace-pre-wrap">{preview.join("\n\n")}</pre>
    </>
  );
}

function CloseLabel({ busy }: { busy: boolean }) {
  const { t } = useDesktop();
  return t(busy ? "remote.background" : "trust.close");
}

function ChangeDialog({
  packed,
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
  packed: boolean;
  selection?: TimelineBlock[];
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
  const clear = Boolean(selection);
  const [backup, setBackup] = useState("");
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState("");
  const probe = useWriteProbe(receipt, detail.sessionKey, busy || !!problem, clear, !packed);
  const release = clear && !packed && probe.occupied;
  const [uncertain, setUncertain] = useState(false);
  const pending = useRef<AbortController | null>(null);
  useEffect(() => () => pending.current?.abort(), []);
  const block = selection?.[0];
  const valid = clear
    ? !!block && selection?.every((item) => detail.blocks.includes(item))
    : receipt.backups.includes(backup);
  const hidden = useRef(false);
  const [open, setOpen] = useState(true);
  const finish = () => {
    if (busy) {
      hidden.current = true;
      setOpen(false);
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
          ...(selection && selection.length > 1
            ? { additional: selection.slice(1).map((b): [string, string] => [b.role, b.content]) }
            : {}),
          ...(release ? { release: true } : {}),
        }
      : { ...shared, op: "restore", backup };
  }
  const canSubmit = (probe.free || release) && valid && !busy && !problem;
  function showFailure(e: unknown) {
    if (writeFailure(e).uncertain) {
      record();
      setUncertain(true);
    }
    if (hidden.current) {
      close();
      refresh();
    } else {
      setProblem(writeMessage(t, e));
    }
  }
  async function submit() {
    if (!canSubmit || pending.current) {
      return;
    }
    const change = buildChange();
    setBusy(true);
    pending.current = new AbortController();
    try {
      const result = await verifiedWrite(remote.target.id, detail.sessionId, change, detail.title, t,
        (signal, progress) => remote.connection.read<Receipt>(change, ticket, signal, progress));
      if (pending.current.signal.aborted) {
        return;
      }
      record(result.digest);
      close();
      reload();
    } catch (e) {
      if (pending.current.signal.aborted) {
        return;
      }
      showFailure(e);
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
      open={open}
    >
      <DialogContent className="max-w-[680px] rounded-lg border-[var(--line-strong)] bg-[var(--bg-panel)] text-[var(--text-hi)]">
        <DialogHeader>
          <DialogTitle>{t("remote.manage")}</DialogTitle>
        </DialogHeader>
        <DialogBody className="space-y-3 px-5 py-4 text-xs">
          <DialogDescription className="text-[var(--text-mid)]">
            {t(packed ? "remote.packedNotice" : "remote.precaution")}
          </DialogDescription>
          <p className="truncate">
            {remote.target.label} · {detail.title}
          </p>
          {!(busy || problem) && probe.notice}
          {busy && <ReleaseProgress />}
          {comparison && !problem && <p role="alert">{t(comparison)}</p>}
          <fieldset
            className="grid min-w-0 gap-3"
            disabled={busy || Boolean(problem)}
          >
            {clear ? (
              <ClearPreview selection={selection ?? []} detail={detail} />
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
              {problem} {uncertain && t("remote.verifyAgain")}
            </p>
          )}
          {uncertain && <p role="alert">{t("write.unknown")}</p>}
        </DialogBody>
        <DialogFooter>
          <button
            className="hud-btn"
            onClick={finish}
            type="button"
          >
            <CloseLabel busy={busy} />
          </button>
          <button
            className="hud-btn text-[var(--cyan-fg)]"
            disabled={!canSubmit}
            key={release ? "archive" : "direct"}
            onClick={submit}
            type="button"
          >
            {t(submitLabel(clear, release))}
          </button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
