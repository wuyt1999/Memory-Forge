import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { useDesktop } from "@/features/desktop/provider";
import {
  maxConfigBytes,
  type Problem,
  parseStaticConfig,
  sampleConfig,
} from "./static-ssh";
import type { DirectInput, useDirectProfiles } from "./use-direct-profiles";

function flagText(value: boolean) {
  return value ? "yes" : "no";
}

function SshOptions({ input }: { input: DirectInput }) {
  const { t } = useDesktop();
  const rows = (
    [
      ["IdentitiesOnly", input.identitiesOnly],
      ["ServerAliveInterval", input.serverAliveInterval],
      ["ServerAliveCountMax", input.serverAliveCountMax],
    ] as const
  ).filter(([, value]) => value !== undefined);
  if (!rows.length) {
    return null;
  }
  return (
    <div className="grid gap-1">
      {rows.map(([name, value]) => (
        <code key={name}>
          {name} {typeof value === "boolean" ? flagText(value) : value}
        </code>
      ))}
      <span>{t("direct.snapshotPolicy")}</span>
    </div>
  );
}

export function DirectPreview({ input }: { input: DirectInput }) {
  const { t } = useDesktop();
  const host = input.host.includes(":")
    ? `[${input.host}]`
    : input.host.toLowerCase();
  return (
    <section
      aria-label={t("direct.preview")}
      className="grid gap-1 break-all rounded-md border border-[var(--line-hair)] p-3 text-[var(--text-mid)] text-xs"
    >
      <strong>
        {t("direct.preview")} · {t("direct.unverified")}
      </strong>
      {input.importedFrom && (
        <span>
          {t("direct.snapshot")} · {input.importedFrom}
        </span>
      )}
      <code className="text-[var(--cyan-fg)]">
        {input.user}@{host}:{input.port}
      </code>
      <span>
        {input.codexHome ?? t("direct.defaultHome")} ·{" "}
        {input.authentication === "agent" ? "SSH Agent" : t("direct.key")} ·{" "}
        {t(input.cache === "strict" ? "direct.strict" : "direct.memory")}
      </span>
      <SshOptions input={input} />
      <span>{t("direct.noTrust")}</span>
    </section>
  );
}

export function StaticImportDialog({
  registry,
  close,
}: {
  registry: ReturnType<typeof useDirectProfiles>;
  close: () => void;
}) {
  const { remote, t } = useDesktop();
  const [profiles, setProfiles] = useState<DirectInput[]>([]);
  const [selection, setSelection] = useState("");
  const [issue, setIssue] = useState<Problem>();
  const [problems, setProblems] = useState<Problem[]>([]);
  const [keep, setKeep] = useState(false);
  const [reading, setReading] = useState(false);
  const selected = profiles.find((p) => p.label === selection);
  const busy = registry.busy || reading;
  function reset() {
    setProfiles([]);
    setProblems([]);
    setKeep(false);
    setSelection("");
    setIssue(undefined);
    registry.clear();
  }
  function parse(text: string) {
    const result = parseStaticConfig(text);
    if ("issue" in result) {
      setIssue(result);
    } else {
      setProfiles(result.profiles);
      setProblems(result.problems ?? []);
    }
  }
  async function personal() {
    reset();
    setReading(true);
    try {
      parse(await invoke<string>("ssh_personal_config"));
    } catch (error) {
      const code = error instanceof Error ? error.message : String(error);
      const messages: Record<string, Problem["issue"]> = {
        SSH_CANCELLED: "live.cancelled",
        SSH_CONFIG_FILE: "personal.fileError",
        SSH_CONFIG_DYNAMIC: "direct.dynamic",
        SSH_CONFIG_INVALID: "direct.syntax",
        SSH_CONFIG_LIMIT: "direct.tooLarge",
      };
      setIssue({ line: 0, issue: messages[code] ?? "personal.importError" });
    } finally {
      setReading(false);
    }
  }
  async function read(file: File) {
    reset();
    if (file.size > maxConfigBytes) {
      setIssue({ line: 0, issue: "direct.tooLarge" });
      return;
    }
    setReading(true);
    try {
      const text = new TextDecoder("utf-8", { fatal: true }).decode(
        await file.arrayBuffer()
      );
      parse(text);
    } catch {
      setIssue({ line: 0, issue: "direct.readFailed" });
    } finally {
      setReading(false);
    }
  }
  async function save() {
    if (!selected) {
      return;
    }
    const input = { ...selected };
    if (!keep) {
      input.identityFile = undefined;
    }
    if (await registry.apply({ op: "create", input })) {
      close();
    }
  }
  return (
    <Dialog
      onOpenChange={(open) => {
        if (!(open || busy)) {
          close();
        }
      }}
      open
    >
      <DialogContent className="max-w-[530px] rounded-lg border-[var(--line-strong)] bg-[var(--bg-panel)] text-[var(--text-hi)]">
        <DialogHeader>
          <DialogTitle>{t("direct.import")}</DialogTitle>
        </DialogHeader>
        <DialogBody className="space-y-4 px-5 py-4 text-xs">
          <DialogDescription className="text-[var(--text-mid)] leading-5">
            {t("direct.scope")}
          </DialogDescription>
          <fieldset className="grid gap-3" disabled={busy}>
            <button
              className="hud-btn hud-btn-emerald"
              onClick={personal}
              type="button"
            >
              {t("personal.import")}
            </button>
            {remote.simulations && (
              <button
                className="hud-btn"
                onClick={() => {
                  reset();
                  parse(sampleConfig);
                }}
                type="button"
              >
                {t("direct.sample")}
              </button>
            )}
            <label className="grid gap-2">
              {t("direct.file")}
              <input
                className="w-full text-xs"
                onChange={(event) => {
                  const file = event.target.files?.[0];
                  event.target.value = "";
                  if (file) {
                    read(file);
                  }
                }}
                type="file"
              />
            </label>
            {profiles.length > 0 && (
              <label className="grid gap-2">
                {t("direct.choose")}
                <select
                  className="h-9 rounded-md bg-[var(--bg-void)] px-2"
                  onChange={(event) => {
                    registry.clear();
                    setKeep(false);
                    setSelection(event.target.value);
                  }}
                  value={selection}
                >
                  <option value="">{t("direct.choose")}</option>
                  {profiles.map((p) => (
                    <option key={p.label} value={p.label}>
                      {p.label}
                    </option>
                  ))}
                </select>
              </label>
            )}
          </fieldset>
          {issue && (
            <p className="text-[var(--crimson-fg)]" role="alert">
              {issue.line > 0 && (
                <span>
                  {t("direct.line")} {issue.line} ·{" "}
                </span>
              )}
              {t(issue.issue)}
            </p>
          )}
          {problems.length > 0 && (
            <ul
              className="grid gap-1 break-all text-[var(--crimson-fg)]"
              role="alert"
            >
              {problems.map((p) => (
                <li key={p.alias}>
                  {p.alias} · {t("direct.line")} {p.line} · {t(p.issue)}
                </li>
              ))}
            </ul>
          )}
          {selected && <DirectPreview input={selected} />}
          {selected?.identityFile && (
            <div className="grid gap-2">
              <label className="flex items-center gap-2">
                <input
                  checked={keep}
                  disabled={busy}
                  onChange={(e) => setKeep(e.target.checked)}
                  type="checkbox"
                />
                {t("direct.keep")}
              </label>
              {keep && (
                <code className="break-all">{selected.identityFile}</code>
              )}
              <span>{t("direct.referenceHelp")}</span>
            </div>
          )}
          <p className="text-[var(--text-low)] leading-5">
            {t("direct.copyHelp")}
          </p>
          {registry.error && <p role="alert">{t(registry.error)}</p>}
        </DialogBody>
        <DialogFooter className="flex justify-end gap-2">
          <button
            className="hud-btn"
            disabled={busy}
            onClick={close}
            type="button"
          >
            {t("session.cancel")}
          </button>
          <button
            className="hud-btn hud-btn-emerald"
            disabled={!selected || busy}
            onClick={save}
            type="button"
          >
            {t("direct.saveCopy")}
          </button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
