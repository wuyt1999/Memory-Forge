import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { useNavigate } from "react-router";
import { useDesktop } from "@/features/desktop/provider";
import type { PersonalStatus } from "@/features/desktop/types";
import { DEV_LOCAL } from "./model";

function useText() {
  const { snapshot } = useDesktop();
  return (zh: string, en: string) => snapshot?.settings.locale === "en" ? en : zh;
}

export function LocalAccess({ access }: {
  access: PersonalStatus;
}) {
  const { refresh, localDrafts, selectSource, snapshot } = useDesktop();
  const navigate = useNavigate();
  const dev = Boolean(snapshot?.devLocal);
  const text = useText();
  const [home, setHome] = useState(access.home ?? access.suggested);
  const [write, setWrite] = useState(access.home ? access.writable : true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const locked = busy || localDrafts;
  async function save(path: string | null) {
    setBusy(true);
    setError(false);
    try {
      await invoke("personal_access", { home: path, writable: Boolean(path && write) });
      await refresh();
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
        {text(
          "默认使用本机 .codex 目录。保存修改会写回原文件，写入前自动备份。关闭本机访问后仍可使用 SSH，已有备份会保留。",
          "Uses the local .codex folder by default. Changes are backed up before writing to the original files. Disabling local access keeps backups and SSH available."
        )}
      </p>
      {access.home && !access.available && (
        <p role="alert">{text("原目录不可用，已停止读取。请重新选择目录。", "Folder unavailable. Reading stopped. Select a folder again.")}</p>
      )}
      <label className="grid gap-1.5">
        {text("Codex 根目录（包含 sessions）", "Codex folder containing sessions")}
        <input
          className="hud-input w-full"
          disabled={locked}
          onChange={(event) => setHome(event.target.value)}
          value={home}
        />
      </label>
      <label className="flex items-center gap-2">
        <input checked={!write} disabled={locked} onChange={(e) => setWrite(!e.target.checked)} type="checkbox" />
        {text("只读模式", "Read-only mode")}
      </label>
      {localDrafts && <p role="alert">{text("请先保存或取消本机草稿。", "Save or discard local drafts first.")}</p>}
      {error && <p role="alert">{text("无法启用。请检查目录、权限及链接。", "Check the folder, permissions and links.")}</p>}
      <div className="flex flex-wrap justify-end gap-2">
        {dev && access.available && home.trim() === access.home && write === access.writable && (
          <button className="hud-btn mr-auto" disabled={busy} onClick={() => {
            selectSource(DEV_LOCAL);
            navigate("/");
          }} type="button">
            {text("打开本机对话", "Open local chats")}
          </button>
        )}
        <button className="hud-btn" disabled={locked || (access.configured && !access.home)} onClick={() => save(null)} type="button">
          {dev ? text("关闭本机访问", "Disable local access") : text("仅使用 SSH", "SSH only")}
        </button>
        <button className="hud-btn hud-btn-emerald" disabled={locked || !home.trim()} onClick={() => save(home.trim())} type="button">
          {text("保存本机设置", "Save local settings")}
        </button>
      </div>
    </section>
  );
}
