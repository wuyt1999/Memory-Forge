import { useWriting } from "./write-state";
import { RecoveryNotice, WriteStatus } from "./write-recovery";
import {
  ChevronDown,
  Folder,
  LoaderCircle,
  RefreshCw,
  Unplug,
} from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import type { MessageKey } from "@/features/desktop/i18n";
import { useDesktop } from "@/features/desktop/provider";
import type { Session, SessionDetail } from "@/features/desktop/types";
import { cn } from "@/lib/utils";
import { ProjectDiscovery } from "./project-discovery";
import { type LastWrite, RemoteIntegrity } from "./remote-integrity";
import type { RemoteActions } from "./remote-message-actions";
import { remoteError } from "./remote-lab";
import { TimelineControls, useTimeline } from "./remote-timeline";

interface WindowReply {
  detail: SessionDetail;
  more: boolean;
}
interface Page {
  cache?: {
    mode: "strict" | "standard" | "direct";
    reused?: number;
    scheduled?: number;
    pending?: number;
    skipped?: number;
  } | null;
  items: Session[];
  nextOffset: number | null;
  total: number;
  unavailable: { key: string; error: string }[];
  windowed?: boolean;
}
const keyPattern = /^[a-f0-9]{64}$/;
const pageSize = 30;

function validate(page: Page, offset: number) {
  if (
    !Number.isSafeInteger(page.total) ||
    page.total < 0 ||
    !Array.isArray(page.items) ||
    !Array.isArray(page.unavailable) ||
    page.items.some(
      (row) => row.platform !== "codex" || !keyPattern.test(row.sessionKey)
    ) ||
    (page.nextOffset !== null &&
      (!Number.isSafeInteger(page.nextOffset) ||
        page.nextOffset <= offset ||
        page.nextOffset > page.total))
  ) {
    throw new Error("Invalid SSH page");
  }
}

function SessionCount({ live, shown, total }: { live: boolean; shown: number; total: number }) {
  const { t } = useDesktop();
  return (
    <p className="mt-1 text-[var(--text-mid)]">
      {!live && <>{t("sources.readOnly")} · </>}
      {t("remote.count", { shown, total })}
    </p>
  );
}

function IndexProblem({ issue }: { issue: MessageKey | null }) {
  const { t } = useDesktop();
  return issue ? <p role="alert">{t(issue)}</p> : null;
}

function CacheProgress({
  cache,
  paused,
  issue,
  toggle,
}: {
  cache: Page["cache"];
  paused: boolean;
  issue: MessageKey | null;
  toggle: () => void;
}) {
  const { t } = useDesktop();
  const scheduled = cache?.scheduled ?? 0;
  const pending = cache?.pending ?? 0;
  return (
    <>
      {cache && (
        <p className="mt-1 text-[var(--text-mid)]" role="status">
          {cache.mode === "standard"
            ? t("remote.standard", { count: cache.reused ?? 0 })
            : t(cache.mode === "strict" ? "remote.strict" : "remote.direct")}
        </p>
      )}
      {scheduled > 0 && (
        <div className="mt-2 flex flex-wrap items-center justify-between gap-1">
          <span className="text-[var(--text-mid)]">
            {t("remote.index", {
              done: scheduled - pending,
              total: scheduled,
            })}
            {!!cache?.skipped &&
              t("remote.indexSkipped", { count: cache.skipped })}
          </span>
          {pending > 0 && (
            <button className="hud-btn" onClick={toggle} type="button">
              {t(paused ? "remote.resumeIndex" : "remote.pauseIndex")}
            </button>
          )}
          {issue && pending > 0 && <p role="alert">{t(issue)}</p>}
        </div>
      )}
    </>
  );
}

function metadataMatch(row: Session, needle: string) {
  return (
    !needle ||
    [
      row.displayTitle,
      row.aliasTitle,
      row.sessionId,
      row.cwd,
      row.preview,
    ].some((value) => value?.toLowerCase().includes(needle))
  );
}
// Live SSH sets aliasTitle only for an indexed Codex title. displayTitle
// falls back to a UUID or a rollout filename when the index has no match.
function hasTitle(row: Session) {
  const title = row.aliasTitle?.trim();
  return Boolean(title && title !== row.sessionId);
}

function visibleSessions(sessions: Session[], live: boolean, hide = true) {
  const hideUntitled = live && hide;
  return { listed: hideUntitled ? sessions.filter(hasTitle) : sessions, hideUntitled };
}

function groupSessions(
  sessions: Session[],
  matches: Set<string> | null,
  needle: string
) {
  const groups = new Map<string, Session[]>();
  for (const row of sessions) {
    if (matches ? !matches.has(row.sessionKey) : !metadataMatch(row, needle)) {
      continue;
    }
    const items = groups.get(row.cwd) ?? [];
    items.push(row);
    groups.set(row.cwd, items);
  }
  return groups;
}

function RemoteToolbar({ listBusy, refresh }: { listBusy: boolean; refresh: () => void }) {
  const { remote, t } = useDesktop();
  const writing = useWriting(remote.target.id);
  return (
    <div className="flex items-center justify-between gap-1">
      <span className="hud-mono text-[var(--cyan-fg)]">
        SSH · {remote.target.label}
      </span>
      <div className="flex gap-1">
        <button
          aria-label={t("session.refresh")}
          className="hud-btn"
          disabled={writing || listBusy}
          onClick={refresh}
          title={t("session.refresh")}
          type="button"
        >
          <RefreshCw className="size-3.5" />
        </button>
        <button
          aria-label={t("ssh.disconnect")}
          className="hud-btn"
          disabled={writing}
          onClick={() => remote.connection.disconnect()}
          title={t("ssh.disconnect")}
          type="button"
        >
          <Unplug className="size-3.5" />
        </button>
      </div>
    </div>
  );
}

export function RemoteSessionList({ editSlot, register }: {
  editSlot: HTMLDivElement | null;
  register: (actions: RemoteActions | null) => void;
}) {
  const {
    remote,
    dispatch,
    t,
    snapshot,
    state: { selectedSessionKey, sessions, locateRequestNonce, sessionDetail },
  } = useDesktop();
  const {
    connection,
    state: { ticket },
  } = remote;
  const [query, setQuery] = useState("");
  const [body, setBody] = useState(false);
  const [matches, setMatches] = useState<Set<string> | null>(null);
  const [checked, setChecked] = useState<number | null>(null);
  const search = useRef<AbortController | null>(null);
  const live = remote.target.id.startsWith("ssh-live-");
  const { listed, hideUntitled } = visibleSessions(sessions, live, snapshot?.settings.hideUntitledRemote);
  const [titleFallback, setTitleFallback] = useState(false);
  const [lastWrite, setLastWrite] = useState<LastWrite | null>(null);
  const [revision, setRevision] = useState(0);
  const refreshAfterWrite = useCallback(() => setRevision((n) => n + 1), []);
  const [loadedRevision, setLoadedRevision] = useState(-1);
  const ready = loadedRevision === revision;
  const [listBusy, setListBusy] = useState(true);
  const [listIssue, setListIssue] = useState<MessageKey | null>(null);
  const [windowed, setWindowed] = useState(false);
  const [failed, setFailed] = useState(0);
  const timeline = useTimeline(ready, windowed);
  const { reading, detailIssue } = timeline;
  const [next, setNext] = useState<number | null>(null);
  const [total, setTotal] = useState(0);
  const [skipped, setSkipped] = useState<SkipCounts>(new Map());
  const [cache, setCache] = useState<Page["cache"]>(null);
  const [paused, setPaused] = useState(false);
  const [indexIssue, setIndexIssue] = useState<MessageKey | null>(null);
  const [skippedDirs, setSkippedDirs] = useState(0);
  const listSignal = useRef<AbortController | null>(null);
  const selected = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    if (!ticket) {
      return;
    }
    const controller = new AbortController();
    listSignal.current = controller;
    setMatches(null);
    setChecked(null);
    setQuery("");
    setBody(false);
    const { signal } = controller;
    setListBusy(true);
    setListIssue(null);
    setNext(null);
    setCache(null);
    setPaused(false);
    setIndexIssue(null);
    setSkipped(new Map());
    setSkippedDirs(0);
    setTotal(0);
    setLoadedRevision(-1);
    dispatch({ type: "setSessions", payload: [] });
    dispatch({ type: "setSessionDetail", payload: null });
    setTitleFallback(false);
    async function scan(generation: string, retry = true): Promise<void> {
      const {
        skippedDirectories,
        unreadable = 0,
        titled,
      } = await connection.read<{
        titled?: boolean;
        unreadable?: number;
        skippedDirectories: number;
      }>({ op: "refresh" }, generation, signal);
      if (
        !Number.isSafeInteger(unreadable) ||
        unreadable < 0 ||
        !Number.isSafeInteger(skippedDirectories) ||
        skippedDirectories < 0
      ) {
        throw new Error("Invalid SSH inventory");
      }
      const page = await connection.read<Page>(
        { op: "page", offset: 0, limit: pageSize },
        generation,
        signal
      );
      if (signal.aborted) {
        return;
      }
      validate(page, 0);
      if (
        retry &&
        page.unavailable.some((entry) => entry.error === "Changed")
      ) {
        return scan(generation, false);
      }
      setTitleFallback(live && titled === false);
      setWindowed(page.windowed === true);
      setCache(page.cache);
      dispatch({ type: "setSessions", payload: page.items });
      setNext(page.nextOffset);
      setTotal(page.total);
      setSkippedDirs(skippedDirectories);
      setSkipped(countSkipped(new Map(), page, unreadable));
      setLoadedRevision(revision);
    }
    scan(ticket)
      .catch((e) => {
        if (!signal.aborted) {
          setListIssue(remoteError(e));
        }
      })
      .finally(() => {
        if (!signal.aborted) {
          setListBusy(false);
        }
      });
    return () => controller.abort();
  }, [connection, ticket, dispatch, revision, live]);

  const scheduled = cache?.scheduled ?? 0;
  const pending = cache?.pending ?? 0;
  useEffect(() => {
    const signal = listSignal.current?.signal;
    if (
      !(ticket && ready && signal && pending > 0) ||
      paused ||
      listBusy ||
      reading
    ) {
      return;
    }
    // Use the inventory lifetime for in-flight replies. Pausing cancels the
    // timer but still accounts for a file already being read.
    let timer: number;
    function step(generation: string, current: AbortSignal) {
      if (current.aborted) {
        return;
      }
      const job = connection.indexIfIdle<Page["cache"]>(generation, current);
      if (!job) {
        timer = window.setTimeout(() => step(generation, current), 100);
        return;
      }
      job
        .then((progress) => {
          if (!current.aborted) {
            setCache(progress);
          }
        })
        .catch((error) => {
          if (!current.aborted) {
            setPaused(true);
            setIndexIssue(remoteError(error));
          }
        });
    }
    timer = window.setTimeout(
      () => step(ticket, signal),
      scheduled === pending ? 100 : 16
    );
    return () => window.clearTimeout(timer);
  }, [
    connection,
    ticket,
    ready,
    pending,
    scheduled,
    paused,
    listBusy,
    reading,
  ]);

  function resetSearch() {
    search.current?.abort();
    search.current = null;
    setMatches(null);
    setChecked(null);
  }

  async function scanAll() {
    const parent = listSignal.current?.signal;
    const needle = query.trim().toLowerCase();
    if (!(ticket && parent && ready && needle) || parent.aborted || listBusy) {
      return;
    }
    const controller = new AbortController();
    search.current = controller;
    const signal = AbortSignal.any([parent, controller.signal]);
    setListBusy(true);
    setListIssue(null);
    setChecked(0);
    setFailed(0);
    const found = new Set<string>();
    setMatches(new Set());
    const rows = [...sessions];
    let position = 0;
    let offset = next;
    async function matchesRow(row: Session, generation: string) {
      if (hideUntitled && !hasTitle(row)) {
        return false;
      }
      if (metadataMatch(row, needle)) {
        return true;
      }
      if (!body) {
        return false;
      }
      return await matchesBody(row, generation);
    }
    async function matchesBody(row: Session, generation: string) {
      for (let page = 0; ; page++) {
        const { detail, more } = windowed
          ? await connection.read<WindowReply>(
              { op: "window", key: row.sessionKey, page, search: true },
              generation,
              signal
            )
          : {
              detail: await connection.read<SessionDetail>(
                { op: "detail", key: row.sessionKey },
                generation,
                signal
              ),
              more: false,
            };
        signal.throwIfAborted();
        if (
          detail.platform !== "codex" ||
          detail.sessionKey !== row.sessionKey ||
          typeof more !== "boolean"
        ) {
          throw new Error("Invalid SSH detail");
        }
        if (
          detail.blocks.some((block) =>
            block.content.toLowerCase().includes(needle)
          )
        ) {
          return true;
        }
        if (!more) {
          return false;
        }
      }
    }
    async function inspectRows(generation: string) {
      for (; position < rows.length; position++) {
        const row = rows[position];
        const hit = await matchesRow(row, generation).catch(
          (error: unknown) => {
            signal.throwIfAborted();
            if (
              error instanceof Error &&
              [
                "Limit",
                "Changed",
                "NotFound",
                "Denied",
                "InvalidRecording",
                "UnsafePath",
                "UnknownSession",
              ].includes(error.message)
            ) {
              setFailed((n) => n + 1);
              return false;
            }
            throw error;
          }
        );
        signal.throwIfAborted();
        if (hit) {
          found.add(row.sessionKey);
        }
        if (body && (position + 1) % 10 === 0) {
          setChecked(position + 1);
        }
      }
    }
    async function scanPages(generation: string) {
      for (;;) {
        await inspectRows(generation);
        signal.throwIfAborted();
        setMatches(new Set(found));
        setChecked(position);
        if (offset === null) {
          break;
        }
        const page: Page = await connection.read<Page>(
          { op: "page", offset, limit: pageSize },
          generation,
          signal
        );
        signal.throwIfAborted();
        validate(page, offset);
        rows.push(...page.items);
        offset = page.nextOffset;
        setNext(offset);
        setCache(page.cache);
        setSkipped((previous) => countSkipped(previous, page));
        dispatch({ type: "setSessions", payload: [...rows] });
      }
    }
    try {
      await scanPages(ticket);
    } catch (e) {
      if (!signal.aborted) {
        resetSearch();
        setListIssue(remoteError(e));
      }
    } finally {
      if (!parent.aborted) {
        setListBusy(false);
      }
      search.current = null;
    }
  }

  async function loadNext() {
    const signal = listSignal.current?.signal;
    if (!(ticket && signal) || listBusy || next === null) {
      return;
    }
    setListBusy(true);
    setListIssue(null);
    try {
      const page = await connection.read<Page>(
        { op: "page", offset: next, limit: pageSize },
        ticket,
        signal
      );
      if (signal.aborted) {
        return;
      }
      validate(page, next);
      setCache(page.cache);
      dispatch({ type: "setSessions", payload: [...sessions, ...page.items] });
      setNext(page.nextOffset);
      setSkipped((previous) => countSkipped(previous, page));
    } catch (e) {
      if (!signal.aborted) {
        setListIssue(remoteError(e));
      }
    } finally {
      if (!signal.aborted) {
        setListBusy(false);
      }
    }
  }

  useEffect(() => {
    if (locateRequestNonce) {
      selected.current?.scrollIntoView({ block: "nearest" });
    }
  }, [locateRequestNonce]);
  useEffect(() => {
    if (!live || listBusy || !sessionDetail?.remoteView || !sessionDetail.cwd) {
      return;
    }
    const row = sessions.find(
      (item) => item.sessionKey === sessionDetail.sessionKey
    );
    if (row && row.cwd !== sessionDetail.cwd) {
      dispatch({
        type: "updateSession",
        payload: {
          sessionKey: row.sessionKey,
          updates: { cwd: sessionDetail.cwd },
        },
      });
    }
  }, [live, listBusy, sessionDetail, sessions, dispatch]);
  const needle = query.trim().toLowerCase();
  const groups = groupSessions(listed, matches, needle);
  const shown = Array.from(groups.values()).reduce(
    (n, rows) => n + rows.length,
    0
  );
  const issue = listIssue ?? detailIssue;
  return (
    <aside className="flex h-full min-h-0 flex-col border-[var(--line-hair)] border-r bg-[var(--bg-rack)] text-xs">
      <header className="border-[var(--line-hair)] border-b p-3">
        <RemoteToolbar listBusy={listBusy} refresh={refreshAfterWrite} />
        <SessionCount live={live} shown={shown} total={total} />
        <WriteStatus source={remote.target.id} />
        <RecoveryNotice source={remote.target.id} />
        <RemoteIntegrity
          editSlot={editSlot}
          key={JSON.stringify([
            ticket,
            revision,
            selectedSessionKey,
            timeline.generation,
          ])}
          last={lastWrite}
          ready={canInspect(ready, reading, listBusy)}
          refresh={refreshAfterWrite}
          register={register}
          reload={timeline.reload}
          remember={setLastWrite}
        />
        {live && ready && ticket && (
          <ProjectDiscovery
            busy={reading || listBusy}
            fallback={titleFallback}
            key={JSON.stringify([ticket, revision])}
            loadNext={loadNext}
            more={next !== null}
            pageFailed={!!listIssue}
            sessions={listed}
            ticket={ticket}
          />
        )}
        <TimelineControls
          failed={checked === null ? 0 : failed}
          timeline={timeline}
        />
        <form
          className="mt-2 grid gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            scanAll();
          }}
        >
          <input
            aria-label={t("live.query")}
            className="hud-btn w-full min-w-0 bg-[var(--bg-void)]"
            onChange={(event) => {
              resetSearch();
              setQuery(event.target.value);
            }}
            placeholder={t("live.query")}
            type="search"
            value={query}
          />
          {needle && (
            <>
              <label className="flex items-center gap-1">
                <input
                  checked={body}
                  onChange={(event) => {
                    resetSearch();
                    setBody(event.target.checked);
                  }}
                  type="checkbox"
                />
                {t("live.body")}
              </label>
              {listBusy && checked !== null ? (
                <button className="hud-btn" onClick={resetSearch} type="button">
                  {t("live.stop")}
                </button>
              ) : (
                <button
                  className="hud-btn"
                  disabled={listBusy || !ready}
                  type="submit"
                >
                  {t("live.scan")}
                </button>
              )}
              {checked !== null && (
                <span role="status">
                  {t("live.progress", { count: checked })}
                </span>
              )}
              {matches && !matches.size && !listBusy && (
                <span>{t("live.none")}</span>
              )}
            </>
          )}
        </form>
        {live ? <IndexProblem issue={indexIssue} /> : <CacheProgress
          cache={cache}
          issue={indexIssue}
          paused={paused}
          toggle={() => {
            setIndexIssue(null);
            setPaused(!paused);
          }}
        />}
      </header>
      {(listBusy || reading) && (
        <p
          className="flex items-center gap-2 p-3 text-[var(--cyan-fg)]"
          role="status"
        >
          <LoaderCircle className="size-3.5 animate-spin" />
          {t(listBusy ? "remote.list" : "remote.reading")}
        </p>
      )}
      {issue && (
        <div className="p-3 text-[var(--crimson-fg)]" role="alert">
          {t(issue)}{" "}
          <button
            className="hud-btn mt-1"
            onClick={() => setRevision((n) => n + 1)}
            type="button"
          >
            {t("session.refresh")}
          </button>
        </div>
      )}
      {skippedDirs > 0 && (
        <p className="p-3 text-[var(--forge-fg)]" role="status">
          {t("remote.skippedDirs", { count: skippedDirs })}
        </p>
      )}
      <SkippedSessions counts={skipped} />
      <div className="min-h-0 flex-1 overflow-y-auto p-2">
        {emptyInventory(ready, skippedDirs, total) && (
          <p className="p-2 text-[var(--text-low)]">{t("remote.empty")}</p>
        )}
        {Array.from(groups, ([path, items]) => (
          <section className="mb-2" key={path}>
            <h3 className="mb-1 flex items-center gap-2 px-2 py-1 text-[var(--text-mid)]">
              <Folder className="size-3.5 shrink-0" />
              <span className="truncate" title={path}>
                <strong>{projectName(path)}</strong>{" "}
                <span className="text-[var(--text-low)]">
                  {path || t("remote.noProject")}
                </span>
              </span>
            </h3>
            {items.map((row) => (
              <button
                aria-pressed={row.sessionKey === selectedSessionKey}
                className={cn(
                  "block w-full truncate rounded px-2.5 py-2 text-left",
                  row.sessionKey === selectedSessionKey
                    ? "bg-[var(--cyan-dim)] text-[var(--cyan-fg)]"
                    : "text-[var(--text-hi)] hover:bg-[var(--bg-hover)]"
                )}
                key={row.sessionKey}
                onClick={() =>
                  dispatch({
                    type: "selectSession",
                    payload: { platform: "codex", sessionKey: row.sessionKey },
                  })
                }
                ref={
                  row.sessionKey === selectedSessionKey ? selected : undefined
                }
                title={row.displayTitle}
                type="button"
              >
                {formatBadge(row)}
                {row.displayTitle || row.preview || row.sessionId}
              </button>
            ))}
          </section>
        ))}
        {next !== null && (
          <button
            className="hud-btn w-full justify-center"
            disabled={listBusy}
            onClick={() => loadNext()}
            type="button"
          >
            {t("remote.more")}
            <ChevronDown className="size-3" />
          </button>
        )}
      </div>
    </aside>
  );
}

function canInspect(ready: boolean, reading: boolean, busy: boolean) {
  return ready && !reading && !busy;
}
function emptyInventory(ready: boolean, skipped: number, total: number) {
  return ready && skipped === 0 && total === 0;
}
function formatBadge(row: Session) {
  return row.sourceLabel === "Zstd" ? "Zstd · " : "";
}
function projectName(path: string) {
  return path.split("/").filter(Boolean).pop() ?? "";
}
const reasons = new Map<string, MessageKey>([
  ["Changed", "remote.skipChanged"],
  ["Denied", "remote.skipDenied"],
  ["UnsafePath", "remote.skipUnsafe"],
  ["NotFound", "remote.skipMissing"],
  ["InvalidRecording", "remote.skipInvalid"],
  ["Limit", "remote.skipLimit"],
]);
type SkipCounts = Map<MessageKey, number>;
function countSkipped(previous: SkipCounts, page: Page, unknown = 0) {
  const counts = new Map(previous);
  if (unknown > 0) {
    counts.set("remote.skipOther", unknown);
  }
  for (const row of page.unavailable) {
    const reason = reasons.get(row.error) ?? "remote.skipOther";
    counts.set(reason, (counts.get(reason) ?? 0) + 1);
  }
  return counts;
}
function SkippedSessions({ counts }: { counts: SkipCounts }) {
  const { t } = useDesktop();
  if (!counts.size) {
    return null;
  }
  const total = Array.from(counts.values()).reduce((sum, n) => sum + n, 0);
  return (
    <div className="p-3 text-[var(--forge-fg)]" role="status">
      <p>{t("remote.skipped", { count: total })}</p>
      {Array.from(counts, ([reason, count]) => (
        <p key={reason}>{t(reason, { count })}</p>
      ))}
    </div>
  );
}
