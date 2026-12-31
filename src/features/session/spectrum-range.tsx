import { eligibleMessage } from "@/features/sources/remote-message-actions";
import type { MessageKey } from "@/features/desktop/i18n";
import type { TimelineBlock } from "@/features/desktop/types";
import { cn } from "@/lib/utils";

interface Cell {
  endIndex: number;
  startIndex: number;
  tokens: number;
}
interface Mark {
  action: "erase" | "skip" | "selected";
  number: number;
}

// Spectrum coordinates always refer to the original blocks, even when the
// viewport is filtered, grouped or virtualized. Preview and erase share targets.
export function spectrumRange(
  blocks: TimelineBlock[],
  cells: Cell[],
  anchor: number | null,
  focus: number | null,
  writable: boolean,
  remote = false
) {
  if (anchor === null || focus === null || anchor === focus) {
    return null;
  }
  const lo = Math.min(anchor, focus);
  const hi = Math.max(anchor, focus);
  if (!(cells[lo] && cells[hi])) {
    return null;
  }
  const start = cells[lo].startIndex;
  const end = cells[hi].endIndex;
  const selected = blocks.slice(start, end + 1);
  const targets: TimelineBlock[] = [];
  const marks = new Map<string, Mark>();
  for (const [offset, block] of selected.entries()) {
    let action: Mark["action"] = "selected";
    if (writable) {
      const erase = (remote ? eligibleMessage(block) : block.editable !== false)
        && block.content.trim().length > 0;
      action = erase ? "erase" : "skip";
      if (erase) {
        targets.push(block);
      }
    }
    marks.set(block.id, { number: start + offset + 1, action });
  }
  const tokens = cells
    .slice(lo, hi + 1)
    .reduce((sum, cell) => sum + cell.tokens, 0);
  return { lo, hi, start, end, selected, targets, marks, tokens };
}

const labels = {
  erase: "hud.rangeWillErase",
  skip: "hud.rangeSkipped",
  selected: "hud.rangeMarked",
} as const;

export function RangeLabel({
  mark,
  role,
  t,
}: {
  mark: Mark;
  role: TimelineBlock["role"];
  t: (key: MessageKey) => string;
}) {
  return (
    <div
      className={cn(
        "hud-mono flex items-center gap-2 px-3 pt-1.5 font-semibold text-[11px]",
        mark.action === "erase" && "text-[var(--crimson-fg)]",
        mark.action === "skip" && "text-[var(--text-mid)]",
        mark.action === "selected" && "text-[var(--cyan-fg)]"
      )}
    >
      <span>
        #{mark.number} · {t(`session.filter.${role}`)}
      </span>
      <span>{t(labels[mark.action])}</span>
    </div>
  );
}

export function rangeBlocker(
  targets: TimelineBlock[],
  remote: boolean,
  codex: boolean
): MessageKey | undefined {
  if (!targets.length) {
    return "range.none";
  }
  if ((remote || codex) && targets.length > 64) {
    return "range.limit";
  }
  if (remote) {
    const pairs = targets.map((b) => [b.role, b.content]);
    if (new Set(pairs.map((pair) => JSON.stringify(pair))).size !== pairs.length) {
      return "remote.ambiguous";
    }
    if (new TextEncoder().encode(JSON.stringify(pairs)).length > 192 * 1024) {
      return "range.limit";
    }
  }
}
