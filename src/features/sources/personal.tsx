import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { AppLogo } from "@/components/logo";
import {
  Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle,
} from "@/components/ui/dialog";
import { useDesktop } from "@/features/desktop/provider";
import type { PersonalStatus } from "@/features/desktop/types";

function useText() {
  const { snapshot } = useDesktop();
  return (zh: string, en: string) => snapshot?.settings.locale === "en" ? en : zh;
}

export function LocalAccess({ access, close }: {
  access: PersonalStatus;
  close?: () => void;
}) {
  const { refresh, localDrafts } = useDesktop();
  const text = useText();
  const [home, setHome] = useState(access.home ?? access.suggested);
  const [write, setWrite] = useState(access.writable);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const locked = busy || localDrafts;
  async function save(path: string | null) {
    setBusy(true);
    setError(false);
    try {
      await invoke("personal_access", { home: path, writable: Boolean(path && write) });
      await refresh();
      close?.();
    } catch (reason) {
      setError(!String(reason).includes("LOCAL_CANCELLED"));
    } finally {
      setBusy(false);
    }
  }
  return (
    <section className="hud-panel grid gap-3 p-4 text-xs">
      <h2 className="font-bold text-[var(--text-hi)]">{text("本机 Codex 记录", "Local Codex records")}</h2>
      <p className="text-[var(--text-mid)] leading-5">
        {text("授权后，每次启动都会读取所选目录。修改会写回 Codex 原始文件，个人版另存索引和备份。关闭访问不会清除已有索引和备份。", "This folder will reopen on startup. Edits change the original Codex files. Private indexes and backups remain after access is disabled.")}
      </p>
      {access.home && !access.available && (
        <p role="alert">{text("原目录不可用，已停止读取。请重新选择目录。", "Folder unavailable. Reading stopped. Select a folder again.")}</p>
      )}
      <label className="grid gap-1.5">
        {text("Codex 根目录（包含 sessions）", "Codex folder containing sessions")}
        <input
          className="hud-input w-full"
          disabled={locked}
          onChange={(event) => {
            setHome(event.target.value);
            setWrite(false);
          }}
          value={home}
        />
      </label>
      <label className="flex items-center gap-2">
        <input checked={write} disabled={locked} onChange={(e) => setWrite(e.target.checked)} type="checkbox" />
        {text("允许修改本机记录，写入前自动备份", "Allow local edits with automatic backups")}
      </label>
      {localDrafts && <p role="alert">{text("请先保存或取消本机草稿。", "Save or discard local drafts first.")}</p>}
      {error && <p role="alert">{text("无法启用。请检查目录、权限及链接。", "Check the folder, permissions and links.")}</p>}
      <div className="flex flex-wrap justify-end gap-2">
        <button className="hud-btn" disabled={locked} onClick={() => save(null)} type="button">
          {text("仅使用 SSH", "SSH only")}
        </button>
        <button className="hud-btn hud-btn-emerald" disabled={locked || !home.trim()} onClick={() => save(home.trim())} type="button">
          {write ? text("授权读取和修改", "Allow reading and editing") : text("授权只读访问", "Allow read-only access")}
        </button>
      </div>
    </section>
  );
}

export function PersonalWelcome() {
  const { snapshot } = useDesktop();
  const [dismissed, setDismissed] = useState(false);
  const text = useText();
  if (!snapshot?.personal || snapshot.personal.configured || dismissed) {
    return null;
  }
  return (
    <Dialog onOpenChange={() => setDismissed(true)} open>
      <DialogContent className="max-w-[560px] bg-[var(--bg-panel)] text-[var(--text-hi)]">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2"><AppLogo />Memory Forge</DialogTitle>
          <DialogDescription>{text("选择本机访问权限，或直接使用 SSH。稍后可在设置中调整。", "Choose local access or use SSH only. You can change this in Settings.")}</DialogDescription>
        </DialogHeader>
        <DialogBody className="p-4"><LocalAccess access={snapshot.personal} /></DialogBody>
      </DialogContent>
    </Dialog>
  );
}
