import { useEffect, useRef, useState } from "react";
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
import { packedCodex } from "@/features/desktop/write-safety";
import { remoteError, turnLimit } from "@/features/sources/remote-lab";
import type { RemoteActions } from "@/features/sources/remote-message-actions";
import { useWriteProbe } from "@/features/sources/remote-write-probe";

import { ReleaseProgress } from "@/features/sources/write-recovery";
import { useLocalWriteProbe } from "./local-write-probe";

export interface TurnPlan {
  digest: string;
  packed?: boolean;
  turns: {
    time: string;
    prompt: string;
    hashes: string[];
    count: number;
    blocked: boolean;
    compacted?: boolean;
    fallback?: boolean;
    opaque?: boolean;
    damaged?: boolean;
    reason?: "near" | "damage" | "tool" | "summary" | null;
    replay?: number;
    load?: number;
    summaries?: number;
    window?: number;
  }[];
}

// Matching only suggests checkboxes. The backend binds the user's final
// selection to turn boundaries in the exact revision shown in this dialog.
async function suggest(plan: TurnPlan, blocks: TimelineBlock[]) {
  const matches = new Map<string, number>();
  for (const [i, turn] of plan.turns.entries()) {
    for (const h of turn.hashes) {
      matches.set(h, matches.has(h) ? -1 : i);
    }
  }
  const result = new Set<number>();
  const messages = blocks.filter(
    (b) => ["user", "assistant"].includes(b.role) && b.content.trim()
  );
  if (!crypto.subtle || messages.length > 256) {
    return result;
  }
  for (const b of messages) {
    const data = new TextEncoder().encode(`${b.role}\n${b.content}`);
    const hash = await crypto.subtle.digest("SHA-256", data);
    const hex = Array.from(new Uint8Array(hash), (n) =>
      n.toString(16).padStart(2, "0")
    ).join("");
    const i = matches.get(hex);
    if (i === undefined || i < 0 || plan.turns[i].blocked) {
      return new Set<number>();
    }
    result.add(i);
  }
  return result;
}

const badRow = /^InvalidRecordingAt\(([1-9]\d{0,9})\)$/;

function turnError(t: ReturnType<typeof useDesktop>["t"], error: unknown) {
  const row = badRow.exec(
    error instanceof Error ? error.message : String(error)
  );
  if (row) {
    return t("remote.invalidLine", { line: row[1] });
  }
  const limit = turnLimit(error);
  return limit ? t(limit.key, { count: limit.count }) : t(remoteError(error));
}

function useTurnWrite(
  detail: SessionDetail,
  plan: TurnPlan | undefined,
  busy: boolean,
  error: string,
  controls: RemoteActions | null
) {
  const ssh = Boolean(detail.remoteView);
  const key = detail.sessionKey;
  const canRelease = ssh && !detail.remoteView?.packed;
  const local = useLocalWriteProbe(plan?.digest ?? "", busy, ssh || !plan);
  const probe = useWriteProbe(
    ssh ? plan : undefined,
    key,
    busy || !!error,
    true,
    canRelease
  );
  const release = canRelease && probe.occupied;
  const archiving = release || Boolean(local.token);
  const enabled = ssh
    ? controls && !controls.disabled && (probe.free || release)
    : !local.blocked;
  let notice = ssh ? probe.notice : local.notice;
  if (busy || error) {
    notice = busy && ssh ? <ReleaseProgress /> : null;
  }
  return { notice, enabled, release, archiving, token: local.token };
}

export function TurnDialog({
  detail,
  blocks,
  controls,
  close,
}: {
  detail: SessionDetail;
  blocks: TimelineBlock[];
  controls: RemoteActions | null;
  close: () => void;
}) {
  const { api, remote, t, dispatch } = useDesktop();
  const [plan, setPlan] = useState<TurnPlan>();
  const [chosen, setChosen] = useState(new Set<number>());
  const [consent, setConsent] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const pending = useRef(false);
  const detached = useRef(false);
  const list = useRef<HTMLDivElement>(null);
  const key = detail.sessionKey;
  const ssh = Boolean(detail.remoteView);
  const ticket = remote.state.ticket;
  const connection = remote.connection;
  const check = useTurnWrite(detail, plan, busy, error, controls);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    setPlan(undefined);
    setConsent("");
    setError("");
    setChosen(new Set());
    const read = async () => {
      if (ssh && !ticket) {
        throw new Error("Closed");
      }
      const data =
        ssh && ticket
          ? await connection.read<TurnPlan>(
              { op: "turnPlan", key },
              ticket,
              signal
            )
          : await api.turnPlan(key);
      if (
        !ssh &&
        data.packed !== undefined &&
        data.packed !== Boolean(packedCodex(detail))
      ) {
        throw new Error(t("turns.converted"));
      }
      const selected = await suggest(data, blocks);
      if (!signal.aborted) {
        setChosen(selected);
        setPlan(data);
      }
    };
    read().catch((e) => {
      if (!signal.aborted) {
        setError(ssh ? turnError(t, e) : String(e));
      }
    });
    return () => controller.abort();
  }, [api, blocks, connection, detail, key, ssh, t, ticket]);
  useEffect(() => {
    if (plan) {
      const target =
        list.current?.querySelector("input:checked") ??
        list.current?.querySelector("input:enabled");
      target?.scrollIntoView({ block: "center" });
    }
  }, [plan]);
  const rows = plan?.turns ?? [];
  const valid =
    chosen.size > 0 && chosen.size <= 64 && chosen.size < rows.length;
  const ids = [...chosen].sort((a, b) => a - b);
  const first = rows[ids[0]];
  const affected = first?.compacted && !first.blocked;
  const replay =
    (first?.replay ?? 0) -
    ids.reduce((sum, i) => sum + (rows[i]?.load ?? 0), 0);
  const windowSize = first?.window ?? 0;
  // Mirror the backend's eligibility check. It always re-reads the selected
  // revision and recomputes this decision before any archive or model call.
  function mode(row: TurnPlan["turns"][number] | undefined, size: number, tail: boolean) {
    if (!row?.compacted || row.blocked) return "direct";
    if (tail && row.fallback) return "fallback";
    const window = row.window ?? 0;
    if (!window || size < 0 || size > Math.min(window * 48, 16 * 1024 ** 2)) return "limit";
    if (size * 100 <= window * 65) return "direct";
    return row.opaque ? "native" : "compact";
  }
  const action = mode(first, replay, valid && ids[0] + ids.length === rows.length);
  const individual = rows.map((r, i) =>
    mode(r, (r.replay ?? 0) - (r.load ?? 0), i === rows.length - 1)
  );
  const limited = individual.filter((m) => m === "limit" || m === "native").length;
  const native = individual.includes("native");
  const segmented = replay > windowSize * 3;
  const recompact = action === "compact";
  const binding = JSON.stringify([key, ticket, plan?.digest, ids]);
  const permitted = !recompact || consent === binding;
  const ready =
    valid && action !== "limit" && action !== "native" && permitted && !error && !busy && check.enabled;
  const label = recompact
    ? check.archiving
      ? "turns.releaseCompress"
      : "turns.compress"
    : check.archiving
      ? "turns.release"
      : "turns.confirm";
  const reloadLocal = async () => {
    const [updated, logs] = await Promise.allSettled([
      api.getSessionDetail("codex", key),
      api.getEditLog("codex", key),
    ]);
    if (updated.status === "fulfilled") {
      dispatch({ type: "setSessionDetail", payload: updated.value });
    }
    if (logs.status === "fulfilled") {
      dispatch({ type: "setEditLog", payload: logs.value });
    }
    if (updated.status === "rejected" || logs.status === "rejected") {
      throw new Error(t("turns.refresh"));
    }
  };
  const submit = async () => {
    if (!(ready && plan) || pending.current) {
      return;
    }
    pending.current = true;
    setBusy(true);
    try {
      if (ssh) {
        if (!controls) {
          throw new Error("Closed");
        }
        await controls.deleteTurns(plan.digest, ids, check.release, recompact);
      } else {
        await api.deleteTurns(key, plan.digest, ids, check.token, recompact);
        await reloadLocal();
      }
      if (!detached.current) {
        close();
      }
    } catch (e) {
      setError(ssh ? turnError(t, e) : String(e));
    } finally {
      setConsent("");
      setBusy(false);
    }
  };
  const finish = () => {
    if (busy && !ssh) {
      return;
    }
    detached.current = true;
    close();
  };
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
          <DialogTitle>{t("turns.title")}</DialogTitle>
        </DialogHeader>
        <DialogBody className="min-h-0 space-y-3 px-5 py-4 text-xs">
          <p className="truncate font-semibold">
            {ssh ? remote.target.label : api.source.label} · {detail.title}
          </p>
          <DialogDescription className="text-[var(--text-mid)]">
            {t("turns.hint")}
          </DialogDescription>
          {error && (
            <p className="text-[var(--crimson-fg)]" role="alert">
              {error}
            </p>
          )}
          {!(plan || error) && <p role="status">{t("turns.loading")}</p>}
          {plan && (
            <>
              {check.notice}
              {blocks.length > 0 && !chosen.size && <p>{t("turns.manual")}</p>}
              <p>
                {t(native ? "turns.individualMixed" : limited ? "turns.individual" : "turns.selectable", {
                  total: rows.length,
                  count: rows.filter((r) => !r.blocked).length - limited,
                  large: limited,
                })}
              </p>
              {native && action !== "fallback" && (
                <p className="text-[var(--amber-fg)]">{t("turns.nativeHint")}</p>
              )}
              {rows.some((r) => r.compacted) && (
                <p className="text-[var(--amber-fg)]">{t("turns.barrier")}</p>
              )}
              <div
                className="max-h-[38vh] overflow-y-auto rounded border border-[var(--line-hair)]"
                ref={list}
              >
                {rows.map((row, i) => (
                  <label
                    className={
                      chosen.has(i)
                        ? "flex items-start gap-3 bg-[var(--bg-void)] p-3 text-[var(--crimson-fg)]"
                        : "flex items-start gap-3 p-3 hover:bg-[var(--bg-void)] has-[:disabled]:opacity-50"
                    }
                    key={plan.digest + String(i)}
                  >
                    <input
                      checked={chosen.has(i)}
                      className="mt-1"
                      disabled={row.blocked || busy || Boolean(error)}
                      onChange={() => {
                        setConsent("");
                        setChosen((prev) => {
                          const next = new Set(prev);
                          if (next.has(i)) {
                            next.delete(i);
                          } else {
                            next.add(i);
                          }
                          return next;
                        });
                      }}
                      type="checkbox"
                    />
                    <span className="min-w-0">
                      <span className="mb-1 block text-[var(--text-mid)]">
                        #{i + 1} ·{" "}
                        {row.time && new Date(row.time).toLocaleString()} ·{" "}
                        {t("turns.events", { count: row.count })}
                        {row.blocked
                          ? " · " + t(
                              row.damaged || row.reason === "near" ? "turns.damaged"
                              : row.reason === "damage" ? "turns.damageRange"
                              : row.reason === "tool" ? "turns.unpaired"
                              : row.reason === "summary" ? "turns.unknown"
                              : "turns.compacted"
                            )
                          : row.compacted && ` · ${t(individual[i] === "native" ? "turns.nativeLabel" : individual[i] === "limit" ? "turns.overBudget" : "turns.covered")}`}
                      </span>
                      <span className="line-clamp-3 break-words">
                        {row.prompt || t("turns.empty")}
                      </span>
                    </span>
                  </label>
                ))}
              </div>
              <p>{t("turns.count", { count: chosen.size })}</p>
              {affected && valid && (
                <div
                  className="space-y-1 rounded border border-[var(--line-hair)] p-3"
                  role="status"
                >
                  <p>{t("turns.review", { count: first.summaries ?? 0 })}</p>
                  {action !== "fallback" && (
                    <p className="text-[var(--text-mid)]">
                      {t("turns.budget", { size: Math.ceil(replay / 1024) })}
                    </p>
                  )}
                  {recompact ? (
                    <>
                      <p className="text-[var(--amber-fg)]">
                        {t("turns.paid")}
                        {segmented && " " + t("turns.segmented")}
                      </p>
                      <label className="flex items-center gap-2 py-1 font-semibold">
                        <input
                          type="checkbox"
                          checked={permitted}
                          disabled={busy || !!error}
                          onChange={(e) =>
                            setConsent(e.target.checked ? binding : "")
                          }
                        />
                        {t("turns.permission")}
                      </label>
                    </>
                  ) : (
                    <p
                      className={
                        action === "limit" || action === "native"
                          ? "text-[var(--crimson-fg)]"
                          : "text-[var(--cyan)]"
                      }
                    >
                      {t(action === "fallback" ? "turns.fallback"
                        : action === "native" ? "turns.nativeBlock"
                        : action === "limit" ? "turns.tooLarge"
                        : "turns.replay")}
                    </p>
                  )}
                </div>
              )}
            </>
          )}
        </DialogBody>
        <DialogFooter>
          <button
            className="hud-btn"
            disabled={busy && !ssh}
            onClick={finish}
            type="button"
          >
            {t(busy && ssh ? "remote.background" : "trust.close")}
          </button>
          <button
            className="hud-btn hud-btn-danger"
            disabled={!ready}
            key={check.archiving ? "archive" : "direct"}
            onClick={submit}
            type="button"
          >
            {t(busy ? "write.pending" : label)}
          </button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
