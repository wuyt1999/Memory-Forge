import { useCallback, useEffect, useState } from "react";
import type { MessageKey } from "@/features/desktop/i18n";
import { useDesktop } from "@/features/desktop/provider";
import type { SessionDetail, TimelineBlock } from "@/features/desktop/types";
import { remoteError } from "./remote-lab";

type Edge = "earliest" | "latest";
const preference = "ssh-lab-reading-edge";
interface Batch {
  detail: SessionDetail;
  more: boolean;
}
type ReadBatch = (page: number) => Promise<Batch>;

// Standard Zstd frames cannot seek backwards. Keep a bounded suffix of
// projected messages and replay only when the reader reaches an evicted range.
async function* packedTail(read: ReadBatch, progress: (n: number) => void) {
  let end = Number.POSITIVE_INFINITY;
  while (end > 0) {
    const suffix: SessionDetail[] = [];
    const weights: number[] = [];
    let weight = 0;
    let dropped = 0;
    for (let page = 0; page < end; page++) {
      const { detail, more } = await read(page);
      progress(page + 1);
      const size = JSON.stringify(detail.blocks).length;
      suffix.push(detail);
      weights.push(size);
      weight += size;
      while (weight > 8 * 1024 * 1024 && suffix.length > 1) {
        weight -= weights.shift() ?? 0;
        suffix.shift();
        dropped++;
      }
      if (!more) {
        break;
      }
    }
    end = dropped;
    while (suffix.length) {
      const detail = suffix.pop();
      if (detail) {
        yield { detail, more: suffix.length > 0 || end > 0 };
      }
    }
  }
}
async function* sequential(read: ReadBatch) {
  for (let page = 0; ; page++) {
    const batch = await read(page);
    yield batch;
    if (!batch.more) {
      return;
    }
  }
}
async function* visibleBatches(source: AsyncGenerator<Batch>, latest: boolean) {
  for await (const { detail, more } of source) {
    const blocks = detail.blocks;
    if (!(blocks.length || more)) {
      yield { detail, more };
      return;
    }
    for (let offset = 0; offset < blocks.length; offset += 40) {
      const end = latest
        ? blocks.length - offset
        : Math.min(offset + 40, blocks.length);
      const start = latest ? Math.max(0, end - 40) : offset;
      yield {
        detail: { ...detail, blocks: blocks.slice(start, end) },
        more: more || offset + 40 < blocks.length,
      };
    }
  }
}

// At most three extra visible batches. Resume IDs are scroll hints only.
async function nearby(
  first: Batch,
  pages: AsyncGenerator<Batch>,
  id: string | undefined,
  latest: boolean,
  signal: AbortSignal
) {
  if (!id) {
    return first;
  }
  let result = first;
  for (let n = 0; n < 3 && result.more; n++) {
    const prior = result.detail.blocks;
    if (prior.some((b) => b.id === id)) {
      break;
    }
    const next = await pages.next();
    signal.throwIfAborted();
    if (next.done) {
      break;
    }
    const added = next.value.detail.blocks;
    result = {
      ...next.value,
      detail: {
        ...next.value.detail,
        blocks: latest ? [...added, ...prior] : [...prior, ...added],
      },
    };
  }
  return result;
}

export function useTimeline(ready: boolean, windowed: boolean) {
  const {
    remote: {
      connection,
      state: { ticket },
    },
    dispatch,
    state: { selectedSessionKey: key, sessions },
  } = useDesktop();
  const [preferred, setPreferred] = useState<Edge>(() =>
    localStorage.getItem(preference) === "earliest" ? "earliest" : "latest"
  );
  const [jump, setJump] = useState({ key: "", edge: preferred, generation: 0 });
  const [reading, setReading] = useState(false);
  const [detailIssue, setIssue] = useState<MessageKey | null>(null);
  const [progress, setProgress] = useState(0);
  const packed =
    sessions.find((item) => item.sessionKey === key)?.sourceLabel === "Zstd";
  const edge = jump.key === key ? jump.edge : preferred;
  const generation = jump.generation;
  const reload = useCallback(() => {
    if (key) {
      setJump((prev) => ({ key, edge, generation: prev.generation + 1 }));
    }
  }, [key, edge]);
  useEffect(() => {
    if (jump.key && jump.key !== key) {
      setJump((prev) => ({ ...prev, key: "" }));
    }
  }, [key, jump.key]);
  useEffect(() => {
    setIssue(null);
    setProgress(0);
    setReading(false);
    dispatch({ type: "setSessionDetail", payload: null });
    if (!(key && ticket && ready)) {
      return;
    }
    const abort = new AbortController();
    const signal = abort.signal;
    const latest = edge === "latest";
    const read: ReadBatch = async (page) => {
      const result = windowed
        ? await connection.read<Batch>(
            {
              op: "window",
              key,
              page,
              search: false,
              reverse: latest && !packed,
            },
            ticket,
            signal
          )
        : {
            detail: await connection.read<SessionDetail>(
              { op: "detail", key },
              ticket,
              signal
            ),
            more: false,
          };
      signal.throwIfAborted();
      if (
        result.detail.sessionKey !== key ||
        result.detail.platform !== "codex" ||
        typeof result.more !== "boolean"
      ) {
        throw new Error("Invalid SSH detail");
      }
      return result;
    };
    const pages = visibleBatches(
      latest && packed && windowed
        ? packedTail(read, setProgress)
        : sequential(read),
      latest
    );
    let blocks: TimelineBlock[] = [];
    let busy = false;
    function publish({ detail, more }: Batch) {
      const added = detail.blocks.map((block) => ({
        ...block,
        editable: false,
        editTarget: "",
      }));
      blocks = latest ? [...added, ...blocks] : [...blocks, ...added];
      dispatch({
        type: "setSessionDetail",
        payload: {
          ...detail,
          commands: {},
          blocks,
          remoteView: { edge, more, generation, packed },
        },
      });
      if (!more) {
        connection.extendTimeline = undefined;
      }
    }
    const resume = connection.resumeMessage;
    let anchor =
      resume && resume.ticket === ticket && resume.key === key
        ? resume.id
        : undefined;
    async function extend(requested: string) {
      if (busy || signal.aborted || requested !== key) {
        return;
      }
      busy = true;
      setReading(true);
      try {
        const batch = await pages.next();
        if (signal.aborted || batch.done) {
          return;
        }
        const visible = await nearby(
          batch.value,
          pages,
          anchor,
          latest,
          signal
        );
        anchor = undefined;
        signal.throwIfAborted();
        publish(visible);
      } catch (error) {
        if (!signal.aborted) {
          connection.extendTimeline = undefined;
          setIssue(remoteError(error));
        }
      } finally {
        busy = false;
        if (!signal.aborted) {
          setReading(false);
          setProgress(0);
        }
      }
    }
    connection.extendTimeline = extend;
    extend(key);
    return () => {
      abort.abort();
      if (connection.extendTimeline === extend) {
        connection.extendTimeline = undefined;
      }
    };
  }, [
    connection,
    ticket,
    key,
    ready,
    windowed,
    packed,
    edge,
    generation,
    dispatch,
  ]);
  return {
    reload,
    preferred,
    reading,
    detailIssue,
    progress,
    generation,
    enabled: ready && !!key,
    choose(value: Edge) {
      localStorage.setItem(preference, value);
      setPreferred(value);
      if (key) {
        setJump({ key, edge: value, generation: generation + 1 });
      }
    },
    go(value: Edge) {
      if (key && !connection.jumpTimeline?.(key, value)) {
        setJump({ key, edge: value, generation: generation + 1 });
      }
    },
  };
}

export function TimelineControls({
  timeline,
  failed,
}: {
  timeline: ReturnType<typeof useTimeline>;
  failed: number;
}) {
  const {
    t,
    state: { sessionDetail },
  } = useDesktop();
  const view = sessionDetail?.remoteView;
  return (
    <>
      <div className="mt-2 grid gap-1">
        <label className="flex items-center justify-between gap-1 text-[var(--text-mid)]">
          {t("remote.start")}
          <select
            className="hud-btn bg-[var(--bg-void)]"
            onChange={(e) =>
              timeline.choose(
                e.target.value === "earliest" ? "earliest" : "latest"
              )
            }
            value={timeline.preferred}
          >
            <option value="latest">{t("remote.latest")}</option>
            <option value="earliest">{t("remote.earliest")}</option>
          </select>
        </label>
        {timeline.enabled && (
          <div className="flex flex-wrap gap-1">
            <button
              className="hud-btn"
              onClick={() => timeline.go("earliest")}
              type="button"
            >
              {t("remote.jumpStart")}
            </button>
            <button
              className="hud-btn"
              onClick={() => timeline.go("latest")}
              type="button"
            >
              {t("remote.jumpEnd")}
            </button>
          </div>
        )}
        {timeline.progress > 0 && (
          <span role="status">
            {t("remote.locating", { count: timeline.progress })}
          </span>
        )}
        {view && sessionDetail && (
          <span className="text-[var(--text-mid)]">
            {t("remote.loaded", { count: sessionDetail.blocks.length })} ·{" "}
            {t(edgeHint(view))}
          </span>
        )}
      </div>
      {failed > 0 && (
        <p role="status">{t("remote.failedSearch", { count: failed })}</p>
      )}
    </>
  );
}
function edgeHint(view: NonNullable<SessionDetail["remoteView"]>): MessageKey {
  if (!view.more) {
    return "remote.complete";
  }
  return view.edge === "latest" ? "remote.older" : "remote.newer";
}
