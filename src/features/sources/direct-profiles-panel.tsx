import { RecoveryNotice } from "./write-recovery";
import {
  HardDrive,
  KeyRound,
  Pencil,
  Plus,
  RefreshCw,
  Server,
  Trash2,
} from "lucide-react";
import { type FormEvent, useState } from "react";
import {
  ConfirmDialog,
  useConfirmDialog,
} from "@/components/ui/confirm-dialog";
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import type { MessageKey } from "@/features/desktop/i18n";
import { useDesktop } from "@/features/desktop/provider";
import { validateDirect } from "./direct-validation";
import { HostTrustDialog } from "./host-trust-dialog";
import { LiveProfile } from "./live-profile";
import { DirectPreview, StaticImportDialog } from "./static-import-dialog";
import type {
  DirectInput,
  DirectProfile,
  useDirectProfiles,
} from "./use-direct-profiles";

type Registry = ReturnType<typeof useDirectProfiles>;
const field =
  "h-9 min-w-0 w-full rounded-md border border-[var(--line-strong)] bg-[var(--bg-void)] px-3 text-sm text-[var(--text-hi)] outline-none focus:border-[var(--cyan-fg)]";
const labelStyle = "grid min-w-0 gap-1.5 text-[var(--text-mid)]";
const defaults: DirectInput = {
  label: "",
  host: "",
  port: 22,
  user: "",
  codexHome: null,
  authentication: "agent",
  cache: "strict",
};

function DirectEditor({
  profile,
  registry,
  close,
}: {
  profile: DirectProfile | null;
  registry: Registry;
  close: () => void;
}) {
  const { t } = useDesktop();
  const [input, setInput] = useState<DirectInput>(() =>
    profile
      ? {
          importedFrom: profile.importedFrom,
          identityFile: profile.identityFile,
          identitiesOnly: profile.identitiesOnly,
          serverAliveInterval: profile.serverAliveInterval,
          serverAliveCountMax: profile.serverAliveCountMax,
          label: profile.label,
          host: profile.host,
          port: profile.port,
          user: profile.user,
          codexHome: profile.codexHome,
          authentication: profile.authentication,
          cache: profile.cache,
        }
      : defaults
  );
  const [port, setPort] = useState(String(input.port));
  const [issue, setIssue] = useState<MessageKey | null>(null);
  const rebind =
    profile &&
    (input.host.trim().toLowerCase() !== profile.host ||
      Number(port) !== profile.port ||
      input.user.trim() !== profile.user ||
      (input.codexHome?.trim() || null) !== profile.codexHome);
  const problem = issue ?? registry.error;
  const value = {
    ...input,
    label: input.label.trim(),
    host: input.host.trim(),
    port: Number(port),
    user: input.user.trim(),
    codexHome: input.codexHome?.trim() || null,
  };
  const invalid = validateDirect(value, port);
  async function save(event: FormEvent) {
    event.preventDefault();
    setIssue(invalid);
    if (invalid) {
      return;
    }
    const ok = await registry.apply(
      profile
        ? {
            op: "update",
            id: profile.id,
            revision: profile.revision,
            input: value,
          }
        : { op: "create", input: value }
    );
    if (ok) {
      close();
    }
  }
  return (
    <Dialog
      onOpenChange={(open) => {
        if (!(open || registry.busy)) {
          close();
        }
      }}
      open
    >
      <DialogContent className="max-w-[530px] rounded-lg border-[var(--line-strong)] bg-[var(--bg-panel)] text-[var(--text-hi)]">
        <DialogHeader className="border-[var(--line-hair)]">
          <DialogTitle className="flex items-center gap-2 text-sm">
            <Server className="size-4 text-[var(--cyan-fg)]" />
            {t(profile ? "direct.edit" : "direct.add")}
          </DialogTitle>
        </DialogHeader>
        <form
          autoComplete="off"
          className="flex min-h-0 flex-col"
          noValidate
          onSubmit={save}
        >
          <DialogBody className="space-y-4 px-5 py-4 text-xs">
            <DialogDescription className="text-[var(--text-mid)] leading-5">
              {t("direct.help")}
            </DialogDescription>
            <fieldset className="grid min-w-0 gap-3" disabled={registry.busy}>
              <label className={labelStyle}>
                {t("ssh.label")}
                <input
                  className={field}
                  onChange={(e) =>
                    setInput({ ...input, label: e.target.value })
                  }
                  placeholder={t("direct.example")}
                  value={input.label}
                />
              </label>
              <div className="grid grid-cols-[minmax(0,1fr)_6rem] gap-3">
                <label className={labelStyle}>
                  {t("direct.host")}
                  <input
                    autoCapitalize="none"
                    className={field}
                    onChange={(e) =>
                      setInput({ ...input, host: e.target.value })
                    }
                    placeholder="host.example.org"
                    spellCheck={false}
                    value={input.host}
                  />
                </label>
                <label className={labelStyle}>
                  {t("direct.port")}
                  <input
                    className={field}
                    inputMode="numeric"
                    onChange={(e) => setPort(e.target.value)}
                    value={port}
                  />
                </label>
              </div>
              <label className={labelStyle}>
                {t("direct.user")}
                <input
                  autoCapitalize="none"
                  className={field}
                  onChange={(e) => setInput({ ...input, user: e.target.value })}
                  spellCheck={false}
                  value={input.user}
                />
              </label>
              <label className={labelStyle}>
                {t("ssh.home")}
                <input
                  autoCapitalize="none"
                  className={field}
                  onChange={(e) =>
                    setInput({ ...input, codexHome: e.target.value })
                  }
                  placeholder={t("direct.defaultHome")}
                  spellCheck={false}
                  value={input.codexHome ?? ""}
                />
              </label>
              <div className="grid gap-3 sm:grid-cols-2">
                <label className={labelStyle}>
                  {t("direct.auth")}
                  <select
                    className={field}
                    onChange={(e) =>
                      setInput({
                        ...input,
                        identityFile: undefined,
                        authentication:
                          e.target.value === "agent" ? "agent" : "keyFile",
                      })
                    }
                    value={input.authentication}
                  >
                    <option value="agent">SSH Agent</option>
                    <option value="keyFile">{t("direct.key")}</option>
                  </select>
                </label>
              </div>
              {input.authentication === "keyFile" && (
                <label className={labelStyle}>
                  {t("direct.reference")}
                  <input
                    className={field}
                    onChange={(e) =>
                      setInput({
                        ...input,
                        identityFile: e.target.value || undefined,
                      })
                    }
                    placeholder="~/.ssh/id_ed25519"
                    spellCheck={false}
                    value={input.identityFile ?? ""}
                  />
                  <span>{t("direct.referenceHelp")}</span>
                </label>
              )}
            </fieldset>
            {!invalid && <DirectPreview input={value} />}
            <details>
              <summary className="cursor-pointer">{t("direct.advanced")}</summary>
                <label className={labelStyle}>
                  {t("direct.cache")}
                  <select
                    className={field}
                    onChange={(e) =>
                      setInput({
                        ...input,
                        cache:
                          e.target.value === "memory" ? "memory" : "strict",
                      })
                    }
                    value={input.cache}
                  >
                    <option value="strict">{t("direct.strict")}</option>
                    <option value="memory">{t("direct.memory")}</option>
                  </select>
                </label>
            <p className="text-[var(--text-low)] leading-5">
              {t(
                input.cache === "memory"
                  ? "direct.memoryHelp"
                  : "direct.strictHelp"
              )}
            </p>
            </details>
            {rebind && (
              <p className="text-[var(--forge-fg)]">{t("direct.rebind")}</p>
            )}
            {problem && (
              <p className="text-[var(--crimson-fg)]" role="alert">
                {t(problem)}
              </p>
            )}
          </DialogBody>
          <DialogFooter className="flex justify-end gap-2 border-[var(--line-hair)]">
            <button
              className="hud-btn"
              disabled={registry.busy}
              onClick={close}
              type="button"
            >
              {t("session.cancel")}
            </button>
            <button
              className="hud-btn hud-btn-emerald"
              disabled={registry.busy}
              type="submit"
            >
              {t(registry.busy ? "loading" : "ssh.save")}
            </button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

function eligible(row: DirectProfile) {
  return (
    row.host === "127.0.0.1" &&
    row.port === 22_222 &&
    row.user === "mf-test" &&
    row.authentication === "keyFile" &&
    !row.identityFile &&
    (!row.codexHome || row.codexHome === "/home/mf-test/.codex")
  );
}

function ProfileRow({
  row,
  edit,
  remove,
  busy,
}: {
  row: DirectProfile;
  edit: () => void;
  remove: () => void;
  busy: boolean;
}) {
  const { t, remote } = useDesktop();
  const managed = remote.simulations && eligible(row);
  const [checking, setChecking] = useState(false);
  const selected =
    remote.target.id === row.id ||
    remote.target.id === row.id.replace("ssh-direct-", "ssh-live-") ||
    remote.target.id === row.id.replace("ssh-direct-", "ssh-plan-") ||
    remote.target.id === row.id.replace("ssh-direct-", "ssh-preview-");
  const locked = selected && remote.state.phase !== "disconnected";
  const host = row.host.includes(":") ? `[${row.host}]` : row.host;
  return (
    <article
      aria-label={row.label}
      className="flex flex-wrap items-center justify-between gap-3 rounded-md border border-[var(--line-hair)] bg-[var(--bg-void)]/50 p-3"
    >
      <div className="grid min-w-0 gap-1.5">
        <div className="flex flex-wrap items-center gap-2">
          <strong className="break-all text-[var(--text-hi)] text-sm">
            {row.label}
          </strong>
          {row.importedFrom && (
            <span className="break-all text-[var(--text-low)]">
              {t("direct.snapshot")} · {row.importedFrom}
            </span>
          )}
          <span className="rounded border border-[var(--line-strong)] px-1.5 py-0.5 text-[10px] text-[var(--forge-fg)]">
            {t(row.savedTrust ? "direct.savedTrust" : "direct.unverified")}
          </span>
        </div>
        <RecoveryNotice source={row.id.replace("ssh-direct-", "ssh-live-")} />
        <div className="hud-mono break-all text-[var(--text-mid)]">
          {row.user}@{host}:{row.port}
        </div>
        <div className="flex flex-wrap items-center gap-1.5 text-[var(--text-low)]">
          <HardDrive className="size-3" />
          <span className="break-all">
            {row.codexHome ?? t("direct.defaultHome")}
          </span>
          <KeyRound className="ml-1 size-3" />
          {row.authentication === "agent"
            ? "SSH Agent"
            : t(managed ? "direct.labKey" : "direct.key")}
        </div>
      </div>
      <div className="flex flex-wrap gap-1.5">
        <LiveProfile
          disabled={busy || remote.switching}
          key={`live-${row.revision}`}
          managed={managed}
          row={row}
        />
        {remote.simulations && (
          <button
            className="hud-btn"
            disabled={busy}
            onClick={() => setChecking(true)}
            type="button"
          >
            {t("trust.title")}
          </button>
        )}
        {remote.simulations && checking && (
          <HostTrustDialog
            close={() => setChecking(false)}
            key={row.revision}
            row={row}
          />
        )}
        {remote.simulations && (
          <button
            className="hud-btn"
            disabled={busy || remote.state.phase !== "disconnected"}
            onClick={() => {
              remote.preview(
                row.id,
                `${t("direct.rehearse")} · ${row.label}`,
                row.revision
              );
              document
                .getElementById("ssh-lab-panel")
                ?.scrollIntoView({ block: "center" });
            }}
            type="button"
          >
            {t("direct.rehearse")}
          </button>
        )}
        {managed && (
          <button
            className="hud-btn hud-btn-emerald"
            disabled={busy || remote.state.phase !== "disconnected"}
            onClick={() => {
              remote.managed(row.id, row.revision);
              document
                .getElementById("ssh-lab-panel")
                ?.scrollIntoView({ block: "center" });
            }}
            type="button"
          >
            {t("direct.managed")}
          </button>
        )}
        <button
          className="hud-btn"
          disabled={busy || locked || remote.switching}
          onClick={edit}
          type="button"
        >
          <Pencil className="size-3" />
          {t("ssh.edit")}
        </button>
        <button
          className="hud-btn"
          disabled={busy || locked || remote.switching}
          onClick={remove}
          type="button"
        >
          <Trash2 className="size-3" />
          {t("ssh.remove")}
        </button>
      </div>
    </article>
  );
}

export function DirectProfilesPanel() {
  const { t, remote } = useDesktop();
  const registry = remote.registry;
  const [importing, setImporting] = useState(false);
  const { confirm, dialogProps } = useConfirmDialog();
  const [editing, setEditing] = useState<DirectProfile | null | undefined>();
  function edit(profile: DirectProfile | null) {
    registry.clear();
    setEditing(profile);
  }
  async function remove(profile: DirectProfile) {
    if (
      await confirm({
        title: t("ssh.removeTitle"),
        description: t("direct.remove", { name: profile.label }),
        variant: "danger",
      })
    ) {
      await registry.apply({
        op: "delete",
        id: profile.id,
        revision: profile.revision,
      });
    }
  }
  return (
    <section aria-label={t("direct.title")} className="hud-panel p-4 text-xs">
      <header className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="flex items-center gap-2 font-bold text-[var(--text-hi)]">
          <Server className="size-4 text-[var(--cyan-fg)]" />
          {t("direct.title")}
        </h2>
        <div className="flex flex-wrap gap-1.5">
          <button
            className="hud-btn"
            disabled={registry.busy || !registry.rows}
            onClick={() => {
              registry.clear();
              setImporting(true);
            }}
            type="button"
          >
            {t("direct.import")}
          </button>
          <button
            aria-label={t("ssh.refresh")}
            className="hud-btn"
            disabled={registry.busy}
            onClick={() => registry.apply({ op: "list" })}
            title={t("ssh.refresh")}
            type="button"
          >
            <RefreshCw className="size-3.5" />
          </button>
          <button
            className="hud-btn"
            disabled={registry.busy || !registry.rows}
            onClick={() => edit(null)}
            type="button"
          >
            <Plus className="size-3.5" />
            {t("direct.add")}
          </button>
        </div>
      </header>
      <p className="mt-2 text-[var(--text-mid)] leading-5">
        {t(remote.simulations ? "direct.hint" : "direct.connectionHint")}
      </p>
      {registry.error && !importing && editing === undefined && (
        <p className="mt-2 text-[var(--crimson-fg)]" role="alert">
          {t(registry.error)}
        </p>
      )}
      {registry.rows?.length === 0 && (
        <p className="mt-2 text-[var(--text-low)]">{t("direct.empty")}</p>
      )}
      <div className="grid gap-2">
        {registry.rows?.map((row) => (
          <ProfileRow
            busy={registry.busy}
            edit={() => edit(row)}
            key={row.id}
            remove={() => remove(row)}
            row={row}
          />
        ))}
      </div>
      {importing && (
        <StaticImportDialog
          close={() => {
            registry.clear();
            setImporting(false);
          }}
          registry={registry}
        />
      )}
      {editing !== undefined && (
        <DirectEditor
          close={() => {
            registry.clear();
            setEditing(undefined);
          }}
          profile={editing}
          registry={registry}
        />
      )}
      <ConfirmDialog {...dialogProps} confirmLabel={t("ssh.remove")} />
    </section>
  );
}
