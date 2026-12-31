import { useWriting } from "./write-state";
import {
  ArrowRight,
  Cable,
  CircleAlert,
  LoaderCircle,
  LockKeyhole,
  Plug,
  RefreshCw,
  Server,
  Unplug,
} from "lucide-react";
import { useState } from "react";
import { useNavigate } from "react-router";
import { useDesktop } from "@/features/desktop/provider";
import { cn } from "@/lib/utils";
import type { Mode } from "./remote-lab";

function useTransport() {
  const { remote } = useDesktop();
  const { connection } = remote;
  const [standard, setStandard] = useState(false);
  const { target } = remote;
  const supportsHelper = remote.state.helper === true;
  const [execute, setExecute] = useState(false);
  const [modes, setModes] = useState<Record<string, Mode>>({});
  const key = `ssh-lab-mode-${target.id}`;
  const saved = localStorage.getItem(key);
  const savedMode =
    modes[key] ?? (saved === "helper" || saved === "sftp" ? saved : "auto");
  const mode = target.previewRevision ? "sftp" : savedMode;
  const blocked = mode === "helper" && !(supportsHelper && execute);
  function start(op: "test" | "connect") {
    connection.start(
      op,
      target.previewRevision ? false : standard,
      mode,
      supportsHelper && mode !== "sftp" && execute
    );
    setExecute(false);
    setStandard(false);
  }
  function setMode(next: Mode) {
    localStorage.setItem(key, next);
    setModes({ ...modes, [key]: next });
    setExecute(false);
  }
  return {
    standard,
    setStandard,
    target,
    supportsHelper,
    execute,
    setExecute,
    mode,
    blocked,
    start,
    setMode,
  };
}

function TransportStatus({ busy }: { busy: boolean }) {
  const { remote, t } = useDesktop();
  const { phase } = remote.state;
  const ready = phase === "ready";
  if (remote.target.id.startsWith("ssh-live-") && !busy) {
    return null;
  }
  return (
    <span
      className={cn(
        "inline-flex items-center gap-1.5",
        ready ? "text-[var(--emerald-fg)]" : "text-[var(--text-mid)]"
      )}
      role="status"
    >
      {busy ? (
        <LoaderCircle className="size-3 animate-spin" />
      ) : (
        <span className="size-1.5 rounded-full bg-current" />
      )}
      {t(`remote.phase.${phase}`)}
    </span>
  );
}

export function RemotePanel() {
  const { remote, selectSource, source, t } = useDesktop();
  const { connection, state } = remote;
  const { phase, ticket } = state;
  const navigate = useNavigate();
  const options = useTransport();
  const { target, setStandard, setExecute, mode, blocked, start, setMode } =
    options;
  const preview = Boolean(target.previewRevision);
  const generic = target.id.startsWith("ssh-live-");
  const locationLabel =
    preview && !target.distro
      ? t("direct.unverified")
      : `WSL · ${target.distro}`;
  const ready = phase === "ready";
  const opening = phase === "connecting" || phase === "testing";
  const busy = useWriting(target.id) || opening || phase === "checking" || phase === "disconnecting";
  const available = phase === "disconnected";
  return (
    <section
      aria-label={t(remote.panelTitle)}
      className="hud-panel border-[var(--cyan-line)] p-4 text-xs"
      id="ssh-lab-panel"
    >
      <header className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2.5">
          <span className="grid size-7 place-items-center rounded border border-[var(--cyan-line)] bg-[var(--cyan-dim)] text-[var(--cyan-fg)]">
            <Server className="size-4" />
          </span>
          <h2 className="font-bold text-[var(--text-hi)]">
            {t(remote.panelTitle)}
          </h2>
          {!generic && (
            <span className="hud-mono inline-flex items-center gap-1 rounded border border-[var(--cyan-line)] bg-[var(--cyan-dim)] px-1.5 py-0.5 text-[10px] text-[var(--cyan-fg)]">
              <LockKeyhole className="size-3" />
              {t("sources.readOnly")}
            </span>
          )}
        </div>
        <div className="flex items-center gap-2">
          <TransportStatus busy={busy} />
          <button
            aria-label={t("remote.check")}
            className="hud-btn"
            disabled={busy}
            onClick={() => connection.status()}
            title={t("remote.check")}
            type="button"
          >
            <RefreshCw className="size-3.5" />
          </button>
        </div>
      </header>
      {!generic && phase !== "disabled" && (
        <div className="mt-3 grid gap-3 sm:grid-cols-2">
          <label className="grid gap-1 text-[var(--text-mid)]">
            {t("remote.target")}
            <select
              className="hud-btn bg-[var(--bg-void)]"
              disabled={!available}
              onChange={(e) => {
                setExecute(false);
                setStandard(false);
                remote.choose(e.target.value);
              }}
              value={target.id}
            >
              {preview && <option value={target.id}>{target.label}</option>}
              {remote.labTargets.map((item) => (
                <option key={item.id} value={item.id}>
                  {item.distro}
                </option>
              ))}
            </select>
          </label>
          <label className="grid gap-1 text-[var(--text-mid)]">
            {t("remote.mode")}
            <select
              className="hud-btn bg-[var(--bg-void)]"
              disabled={!available || preview}
              onChange={(e) => {
                setMode(e.target.value as Mode);
              }}
              value={mode}
            >
              <option value="auto">{t("remote.auto")}</option>
              <option value="helper">{t("remote.onlyHelper")}</option>
              <option value="sftp">{t("remote.onlySftp")}</option>
            </select>
          </label>
        </div>
      )}
      <div className="mt-3 flex flex-wrap items-center justify-between gap-3 rounded-md border border-[var(--line-hair)] bg-[var(--bg-void)]/50 p-3">
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-2">
            <strong className="hud-mono text-[var(--text-hi)] text-sm">
              {target.label}
            </strong>
            <span className="text-[var(--text-low)]">
              {target.id.startsWith("ssh-live-")
                ? t("live.connection")
                : locationLabel}
            </span>
            {source.id === target.id && (
              <span className="text-[var(--cyan-fg)]">{t("ssh.active")}</span>
            )}
          </div>
          <p className="hud-mono mt-1 break-all text-[11px] text-[var(--text-mid)]">
            {target.home}
          </p>
        </div>
        <div className="flex flex-wrap gap-1.5">
          {ready || opening ? (
            <button
              className="hud-btn"
              disabled={!ticket || (busy && ready)}
              onClick={() => connection.disconnect()}
              type="button"
            >
              <Unplug className="size-3.5" />
              {t(opening ? "session.cancel" : "ssh.disconnect")}
            </button>
          ) : (
            !generic && (
              <button
                className="hud-btn"
                disabled={!available || blocked}
                onClick={() => start("test")}
                type="button"
              >
                <Cable className="size-3.5" />
                {t("ssh.test")}
              </button>
            )
          )}
          {ready ? (
            <button
              className="hud-btn hud-btn-emerald"
              onClick={() => {
                selectSource(target.id);
                navigate("/");
              }}
              type="button"
            >
              {t("ssh.browse")}
              <ArrowRight className="size-3.5" />
            </button>
          ) : (
            <button
              className="hud-btn"
              disabled={!available || blocked}
              onClick={() => start("connect")}
              type="button"
            >
              <Plug className="size-3.5" />
              {t("ssh.connect")}
            </button>
          )}
        </div>
      </div>
      <TransportNotes options={options} />
    </section>
  );
}

function RehearsalInfo() {
  const { remote, t } = useDesktop();
  const generic = remote.target.id.startsWith("ssh-live-");
  const info = remote.state.rehearsal;
  if (!info) {
    return null;
  }
  const authLabel = info.synthetic ? "direct.fileAuth" : "direct.labKey";
  const fingerprintLabel = info.synthetic
    ? "direct.fingerprint"
    : "direct.liveFingerprint";
  const keys = {
    memory: "direct.memory",
    strict: "remote.strict",
    probe: "direct.probe",
    unavailable: "direct.noCache",
  } as const;
  return (
    <div className="mt-2 grid gap-1 break-all text-[var(--text-mid)]">
      <span>
        {info.credential === "agent"
          ? "SSH Agent"
          : t(generic ? "direct.key" : authLabel)}{" "}
        · {t(keys[info.cacheMode])}
      </span>
      <span>
        {t(generic ? "live.host" : fingerprintLabel)} ·{" "}
        <code>{info.fingerprint}</code>
      </span>
    </div>
  );
}

function TransportNotes({
  options,
}: {
  options: ReturnType<typeof useTransport>;
}) {
  const { remote, t } = useDesktop();
  const { phase, passed, problem } = remote.state;
  const {
    target,
    standard,
    setStandard,
    execute,
    mode,
    setExecute,
    supportsHelper,
  } = options;
  const generic = target.id.startsWith("ssh-live-");
  const live = generic || target.id.startsWith("ssh-direct-");
  const liveHint = generic ? "live.hint" : "direct.liveHint";
  const offlineHint = target.id.startsWith("ssh-plan-")
    ? "plan.hint"
    : "direct.offlineHint";
  const preview = Boolean(target.previewRevision);
  const available = phase === "disconnected";
  return (
    <>
      <p className="mt-2 text-[var(--text-mid)] leading-5">
        {preview
          ? t(live ? liveHint : offlineHint)
          : t(phase === "disabled" ? "remote.disabled" : "remote.hint")}
      </p>
      {preview && !generic && <RehearsalInfo />}
      {!preview && (
        <RouteInfo
          available={available}
          execute={execute}
          mode={mode}
          setExecute={setExecute}
          supportsHelper={supportsHelper}
        />
      )}
      {!preview && available && (
        <label className="mt-2 flex items-center gap-2 text-[var(--text-mid)]">
          <input
            checked={standard}
            onChange={(event) => setStandard(event.target.checked)}
            type="checkbox"
          />
          {t("remote.optIn")}
        </label>
      )}
      {passed && (
        <p className="mt-1 text-[var(--emerald-fg)]">
          {t(preview && !live ? "direct.offlinePassed" : "remote.passed")}
        </p>
      )}
      {problem && (
        <p
          className="mt-1 flex items-center gap-2 text-[var(--crimson-fg)]"
          role="alert"
        >
          <CircleAlert className="size-3.5" />
          {t(problem)}
        </p>
      )}
    </>
  );
}

function RouteInfo({
  available,
  supportsHelper,
  mode,
  execute,
  setExecute,
}: {
  available: boolean;
  supportsHelper: boolean;
  mode: Mode;
  execute: boolean;
  setExecute: (value: boolean) => void;
}) {
  const {
    remote: { state },
    t,
  } = useDesktop();
  const { passed } = state;
  const ready = state.phase === "ready";
  const blocked = mode === "helper" && !(supportsHelper && execute);
  return (
    <>
      {(ready || passed) && state.transport && (
        <p className="mt-2 text-[var(--cyan-fg)]" role="status">
          {t("remote.actual")} ·{" "}
          {state.transport === "helper" ? "Helper" : "SFTP"}
          {state.fallback && (
            <span>
              {" "}
              ·{" "}
              {t(
                state.fallback === "unsupported"
                  ? "remote.unsupported"
                  : "remote.noConsent"
              )}
            </span>
          )}
        </p>
      )}
      {available && supportsHelper && mode !== "sftp" && (
        <label className="mt-2 flex items-center gap-2 text-[var(--text-mid)]">
          <input
            checked={execute}
            onChange={(e) => setExecute(e.target.checked)}
            type="checkbox"
          />
          {t("remote.runOnce")}
        </label>
      )}
      {available && mode !== "sftp" && !(supportsHelper && execute) && (
        <p className="mt-2 text-[var(--text-mid)]">
          {t(supportsHelper ? "remote.noConsent" : "remote.unsupported")}{" "}
          {t(blocked ? "remote.blocked" : "remote.useSftp")}
        </p>
      )}
    </>
  );
}
