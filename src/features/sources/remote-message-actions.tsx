import { createContext } from "react";
import type { TimelineBlock } from "@/features/desktop/types";

export interface RemoteEditor {
  block: TimelineBlock;
  blocked: boolean;
  cancelEdit: () => void;
  commitEdit: (value: string) => void;
  draft: { current: string };
  error: string;
  notice?: React.ReactNode;
  release: boolean;
  saving: boolean;
  syncDraft: (id: string, value: string) => void;
  waiting?: React.ReactNode;
  writing: boolean;
}

export interface RemoteActions {
  disabled: boolean;
  deleteTurns: (digest: string, turns: number[], release: boolean, recompact?: boolean) => Promise<void>;
  eraseRange: (blocks: TimelineBlock[]) => void;
  editor?: RemoteEditor;
  select: (block: TimelineBlock, clear: boolean) => void;
}
export const RemoteActionsContext = createContext<RemoteActions | null>(null);

export function withinLimit(text: string) {
  return new TextEncoder().encode(text).length <= 16_384;
}
export function eligibleMessage(block: TimelineBlock) {
  return (
    ["user", "assistant"].includes(block.role) &&
    block.content.length > 0 &&
    withinLimit(block.content)
  );
}
