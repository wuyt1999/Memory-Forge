import type { TimelineBlock } from "../desktop/types";

export function blockDate(block: TimelineBlock) {
  const raw = [
    block.createdAt,
    block.sourceMeta?.createdAt,
    block.sourceMeta?.timestamp,
  ].find(
    (value): value is string | number =>
      typeof value === "number" || (typeof value === "string" && !!value.trim())
  );
  if (raw === undefined) {
    return null;
  }
  const num = Number(raw);
  let d: Date;
  if (Number.isFinite(num) && num > 0) {
    if (num > 10 ** 17) {
      d = new Date(num / 1_000_000);
    } else if (num > 10 ** 15) {
      d = new Date(num / 1000);
    } else if (num > 10 ** 12) {
      d = new Date(num);
    } else {
      d = new Date(num * 1000);
    }
  } else {
    d = new Date(raw);
  }
  return Number.isFinite(d.getTime()) ? d : null;
}

export function BlockTime({ block }: { block: TimelineBlock }) {
  const date = blockDate(block);
  if (!date) {
    return null;
  }
  const two = (n: number) => String(n).padStart(2, "0");
  const day = [
    date.getFullYear(),
    two(date.getMonth() + 1),
    two(date.getDate()),
  ].join("-");
  const clock = [date.getHours(), date.getMinutes(), date.getSeconds()]
    .map(two)
    .join(":");
  return (
    <time
      className="px-3 text-[11px] text-[var(--text-low)] tabular-nums"
      dateTime={date.toISOString()}
    >
      {day} {clock}
    </time>
  );
}

interface ReplyHeader {
  key: string;
  open: boolean;
}

function matchesReply(
  reply: TimelineBlock[],
  editingId: string | undefined,
  needle: string
) {
  return reply.some(
    (b) =>
      (editingId && editingId === (b.editTarget || b.id)) ||
      (needle && b.content.toLowerCase().includes(needle))
  );
}

// Keep each visible block independently measurable. Hidden rail targets point to the reply toggle.
export function projectReplies(
  blocks: TimelineBlock[],
  group: boolean,
  expanded: Set<string>,
  needle: string,
  editingId: string | undefined,
  prepend: boolean,
  foldByDefault = true
) {
  const filteredBlocks: TimelineBlock[] = [];
  const blockIndexById = new Map<string, number>();
  const headers = new Map<string, ReplyHeader>();
  function appendRange(i: number, end: number, open: boolean) {
    const start = filteredBlocks.length;
    for (let j = i; j < end; j++) {
      blockIndexById.set(blocks[j].id, open ? filteredBlocks.length : start);
      if (open || j === i) {
        filteredBlocks.push(blocks[j]);
      }
    }
  }
  for (let i = 0; i < blocks.length; ) {
    const first = blocks[i];
    let end = i + 1;
    let open = true;
    if (group && first.role !== "user") {
      while (end < blocks.length && blocks[end].role !== "user") {
        end++;
      }
      const reply = blocks.slice(i, end);
      const pinned = matchesReply(reply, editingId, needle);
      if (!pinned) {
        const key = `reply::${(prepend ? blocks[end - 1] : first).id}`;
        open = expanded.has(key) === foldByDefault;
        headers.set(first.id, { key, open });
      }
    }
    appendRange(i, end, open);
    i = end;
  }
  return { filteredBlocks, blockIndexById, headers };
}
