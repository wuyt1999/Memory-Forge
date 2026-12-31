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

interface Toggle {
  key: string;
  open: boolean;
}

interface ProcessToggle extends Toggle {
  progress: number;
  thinking: number;
  tools: number;
}

interface ReplyHeader {
  process?: ProcessToggle;
  reply?: Toggle;
}

function isAnswer(b: TimelineBlock) {
  return (
    b.role === "assistant" &&
    b.content.trim().length > 0 &&
    b.sourceMeta?.phase !== "commentary"
  );
}

// A legacy message can have several editable output_text parts. Keep the
// entire last such message visible when there is no explicit final phase.
function answers(group: TimelineBlock[]) {
  const result = new Set(
    group.filter((b) => isAnswer(b) && b.sourceMeta?.phase === "final_answer")
  );
  if (!result.size) {
    let i = group.length - 1;
    while (i >= 0 && !isAnswer(group[i])) {
      i--;
    }
    while (i >= 0 && isAnswer(group[i])) {
      result.add(group[i]);
      if (!group[i].sourceMeta?.continuesMessage) {
        break;
      }
      i--;
    }
  }
  return result;
}

function isPinned(
  block: TimelineBlock,
  editingId: string | undefined,
  needle: string,
  selection?: ReadonlyMap<string, unknown>
) {
  return Boolean(
    (editingId && (editingId === block.editTarget || editingId === block.id)) ||
      (needle && block.content.toLowerCase().includes(needle)) ||
      selection?.has(block.id)
  );
}

function processToggle(
  group: TimelineBlock[],
  finals: Set<TimelineBlock>,
  key: string,
  open: boolean
) {
  let progress = 0;
  let thinking = 0;
  let tools = 0;
  for (const b of group) {
    tools += b.toolCalls?.length ?? 0;
    if (b.role === "thinking") {
      thinking++;
    } else if (!finals.has(b) && b.content.trim()) {
      progress++;
    }
  }
  return { key, open, progress, thinking, tools };
}

function hiddenBy(header: ReplyHeader, step: boolean) {
  if (header.reply?.open === false) {
    return header.reply.key;
  }
  if (step && header.process?.open === false) {
    return header.process.key;
  }
}

function replyEnd(blocks: TimelineBlock[], start: number) {
  let end = start + 1;
  while (
    end < blocks.length &&
    blocks[end].role !== "user" &&
    !blocks[end].sourceMeta?.startsTurn &&
    !blocks[end - 1].sourceMeta?.endsTurn
  ) {
    end++;
  }
  return end;
}

// Project only the visible rows. Identity, order, edit targets and the full
// spectrum always refer to the original blocks, including nested tool calls.
export function projectReplies(
  blocks: TimelineBlock[],
  group: boolean,
  expanded: Set<string>,
  needle: string,
  editingId: string | undefined,
  prepend: boolean,
  foldByDefault = false,
  selection?: ReadonlyMap<string, unknown>
) {
  const filteredBlocks: TimelineBlock[] = [];
  const blockIndexById = new Map<string, number>();
  const headers = new Map<string, ReplyHeader>();
  const hidden = new Map<string, string>();
  const hiddenTools = new Set<string>();
  const activity = new Set<string>();
  function append(b: TimelineBlock) {
    blockIndexById.set(b.id, filteredBlocks.length);
    filteredBlocks.push(b);
  }
  function controls(reply: TimelineBlock[], finals: Set<TimelineBlock>) {
    const anchor = reply[prepend ? reply.length - 1 : 0].id;
    const pinned = reply.filter((b) =>
      isPinned(b, editingId, needle, selection)
    );
    const key = `reply::${anchor}`;
    const header: ReplyHeader = {};
    if (finals.size && !pinned.length) {
      header.reply = { key, open: expanded.has(key) === foldByDefault };
      if (!header.reply.open) {
        return header;
      }
    }
    const processKey = `process::${anchor}`;
    if (pinned.some((b) => !finals.has(b) || selection?.has(b.id))) {
      return header;
    }
    const process = processToggle(
      reply,
      finals,
      processKey,
      expanded.has(processKey)
    );
    if (process.tools || reply.length > finals.size) {
      header.process = process;
    }
    return header;
  }
  function project(reply: TimelineBlock[]) {
    const first = reply[0];
    const index = filteredBlocks.length;
    const finals = answers(reply);
    const header = controls(reply, finals);
    headers.set(first.id, header);
    for (const b of reply) {
      const step = !finals.has(b);
      if (step) {
        activity.add(b.id);
      }
      if (header.process?.open === false && b.toolCalls?.length) {
        hiddenTools.add(b.id);
      }
      const reveal = hiddenBy(header, step);
      if (reveal) {
        hidden.set(b.id, reveal);
        blockIndexById.set(b.id, index);
        if (b === first) {
          filteredBlocks.push(b);
        }
      } else {
        append(b);
      }
    }
  }
  for (let i = 0; i < blocks.length; ) {
    if (!group || blocks[i].role === "user") {
      append(blocks[i++]);
      continue;
    }
    const end = replyEnd(blocks, i);
    project(blocks.slice(i, end));
    i = end;
  }
  return {
    filteredBlocks,
    blockIndexById,
    headers,
    hidden,
    hiddenTools,
    activity,
  };
}
