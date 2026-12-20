import type { Virtualizer } from "@tanstack/react-virtual";
import { type RefObject, useLayoutEffect, useRef } from "react";
import { useDesktop } from "@/features/desktop/provider";
import type { SessionDetail } from "@/features/desktop/types";

// Anchor prepends by block ID. Only a new view should reset the scroll position.
export function useRemoteScroll(
  detail: SessionDetail | null,
  list: Virtualizer<HTMLDivElement, Element>,
  ref: RefObject<HTMLDivElement | null>,
  indices: Map<string, number>
) {
  const {
    remote: {
      connection,
      state: { ticket },
    },
  } = useDesktop();
  const positions = useRef(indices);
  useLayoutEffect(() => {
    positions.current = indices;
  }, [indices]);
  const key = detail?.sessionKey;
  const view = detail?.remoteView;
  const edge = view?.edge;
  const generation = view?.generation;
  useLayoutEffect(() => {
    if (!(edge && key) || generation === undefined) {
      return;
    }
    const frame = requestAnimationFrame(() => {
      const resume = connection.resumeMessage;
      connection.resumeMessage = undefined;
      if (resume && resume.ticket === ticket && resume.key === key) {
        const index = positions.current.get(resume.id);
        if (index !== undefined) {
          list.scrollToIndex(index, { align: "center" });
          return;
        }
      }
      if (edge === "latest") {
        list.scrollToEnd();
      } else {
        list.scrollToOffset(0);
      }
    });
    return () => cancelAnimationFrame(frame);
  }, [edge, key, generation, list, connection, ticket]);

  const more = view?.more;
  useLayoutEffect(() => {
    if (!(key && edge)) {
      return;
    }
    connection.jumpTimeline = (target, destination) => {
      if (target !== key || (more && destination !== edge)) {
        return false;
      }
      if (destination === "latest") {
        list.scrollToEnd();
      } else {
        list.scrollToOffset(0);
      }
      return true;
    };
    return () => {
      connection.jumpTimeline = undefined;
    };
  }, [connection, key, edge, more, list]);
  const count = detail?.blocks.length;
  useLayoutEffect(() => {
    const el = ref.current;
    if (!(el && key && more && count)) {
      return;
    }
    const latest = edge === "latest";
    function check() {
      if (!(el && key && el.clientHeight)) {
        return;
      }
      const remaining = el.scrollHeight - el.clientHeight - el.scrollTop;
      if (latest ? el.scrollTop < 72 : remaining < 72) {
        connection.extendTimeline?.(key);
      }
    }
    function wheel(e: WheelEvent) {
      if (latest ? e.deltaY < 0 : e.deltaY > 0) {
        check();
      }
    }
    el.addEventListener("scroll", check);
    el.addEventListener("wheel", wheel, { passive: true });
    const frame = requestAnimationFrame(() => {
      if (el.clientHeight && el.scrollHeight <= el.clientHeight + 1) {
        check();
      }
    });
    return () => {
      cancelAnimationFrame(frame);
      el.removeEventListener("scroll", check);
      el.removeEventListener("wheel", wheel);
    };
  }, [connection, ref, key, edge, count, more]);
}
