import type { Virtualizer } from "@tanstack/react-virtual";
import {
  type RefObject,
  useCallback,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { TimelineBlock } from "@/features/desktop/types";

interface Position {
  blocks: TimelineBlock[];
  id: string;
}
interface Options {
  blocks: TimelineBlock[];
  hidden: Map<string, string>;
  indices: Map<string, number>;
  list: Virtualizer<HTMLDivElement, Element>;
  rows: TimelineBlock[];
  toggle: (key: string) => void;
  viewport: RefObject<HTMLDivElement | null>;
}

// The virtualizer includes overscan. Locate the reading position in actual
// scroll coordinates, then map the visible row back to the original spectrum.
function readingOffset(el: HTMLDivElement, pointerY: number | null) {
  const { scrollTop, clientHeight, scrollHeight } = el;
  if (pointerY !== null) {
    const y = pointerY - el.getBoundingClientRect().top;
    if (y >= 0 && y < clientHeight) {
      return scrollTop + y;
    }
  }
  if (scrollTop <= 1) {
    return 0;
  }
  if (scrollTop + clientHeight >= scrollHeight - 1) {
    return scrollHeight;
  }
  return scrollTop + clientHeight / 3;
}

export function useSpectrumFocus({
  blocks,
  rows,
  list,
  viewport,
  indices,
  hidden,
  toggle,
}: Options) {
  const original = useMemo(
    () => new Map(blocks.map((b, i) => [b.id, i])),
    [blocks]
  );
  const [current, setCurrent] = useState<Position>();
  const [jump, setJump] = useState<Position>();
  const pinned = useRef<Position | null>(null);
  const pointer = useRef<number | null>(null);
  const choose = useCallback(
    (id: string) => {
      setCurrent((prev) =>
        prev?.blocks === blocks && prev.id === id ? prev : { blocks, id }
      );
    },
    [blocks]
  );

  // A click may have to remove a role filter and unfold a multi-row reply.
  // Wait for its own virtual index before scrolling, never jump to a sibling.
  useLayoutEffect(() => {
    if (!jump || jump.blocks !== blocks) {
      return;
    }
    const index = indices.get(jump.id);
    const row = index === undefined ? undefined : rows[index];
    if (!row || index === undefined) {
      setJump(undefined);
      return;
    }
    const reveal = hidden.get(jump.id);
    if (reveal) {
      toggle(reveal);
      return;
    }
    setJump(undefined);
    pointer.current = null;
    pinned.current = jump;
    choose(row.id);
    list.scrollToIndex(index, { align: "center" });
  }, [blocks, choose, hidden, indices, jump, list, rows, toggle]);

  useLayoutEffect(() => {
    const el = viewport.current;
    if (!(el && rows.length)) {
      return;
    }
    let frame = 0;
    const release = () => {
      pinned.current = null;
    };
    const sync = () => {
      frame = 0;
      const pin = pinned.current;
      if (pin?.blocks === blocks) {
        const i = indices.get(pin.id);
        const target = list.getVirtualItems().find((item) => item.index === i);
        if (
          target &&
          rows[target.index]?.id === pin.id &&
          target.start < el.scrollTop + el.clientHeight &&
          target.end > el.scrollTop
        ) {
          return;
        }
      }
      release();
      const item = list.getVirtualItemForOffset(
        readingOffset(el, pointer.current)
      );
      const row = item && rows[item.index];
      if (row) {
        choose(row.id);
      }
    };
    const schedule = () => {
      if (!frame) {
        frame = requestAnimationFrame(sync);
      }
    };
    const move = (event: PointerEvent) => {
      pointer.current = event.clientY;
      release();
      schedule();
    };
    const leave = () => {
      pointer.current = null;
    };
    const resize = new ResizeObserver(schedule);
    resize.observe(el);
    el.addEventListener("scroll", schedule);
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerdown", move);
    el.addEventListener("pointerleave", leave);
    el.addEventListener("wheel", release, { passive: true });
    el.addEventListener("keydown", release);
    schedule();
    return () => {
      cancelAnimationFrame(frame);
      resize.disconnect();
      el.removeEventListener("scroll", schedule);
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerdown", move);
      el.removeEventListener("pointerleave", leave);
      el.removeEventListener("wheel", release);
      el.removeEventListener("keydown", release);
    };
  }, [blocks, choose, indices, list, rows, viewport]);

  const id = current?.blocks === blocks ? current.id : undefined;
  return {
    id,
    index: id === undefined ? undefined : original.get(id),
    locate: (target: string) => setJump({ blocks, id: target }),
  };
}
