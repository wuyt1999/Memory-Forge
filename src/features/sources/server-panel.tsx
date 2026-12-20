import {
  ArrowRight,
  Cable,
  CircleAlert,
  FlaskConical,
  LoaderCircle,
  Pencil,
  Plug,
  PlugZap,
  Plus,
  RefreshCw,
  Server,
  Trash2,
  Unplug,
} from "lucide-react";
import { useEffect, useState } from "react";
import { useLocation, useNavigate } from "react-router";
import {
  ConfirmDialog,
  useConfirmDialog,
} from "@/components/ui/confirm-dialog";
import type { MessageKey } from "@/features/desktop/i18n";
import { useDesktop } from "@/features/desktop/provider";
import { ProfileDialog } from "./profile-dialog";
import type { Profile, Scenario } from "./use-server-profiles";

function ServerRow({
  profile,
  edit,
  remove,
}: {
  profile: Profile;
  edit: () => void;
  remove: () => void;
}) {
  const { servers, source, selectSource, snapshot, t } = useDesktop();
  const navigate = useNavigate();
  const [scenario, setScenario] = useState<Scenario>("success");
  const status = servers.feedback[profile.id];
  const connected = snapshot?.sources?.some(
    (item) => item.id === profile.id && item.canBrowse
  );
  const active = source.id === profile.id;
  const disabled = servers.saving || status?.pending;
  const connect = () => servers.simulate(profile, "connect", scenario);
  const test = () => servers.simulate(profile, "test", scenario);
  const error = status?.failed;
  const address = profile.codexHome || t("ssh.defaultHome");

  return (
    <article
      aria-label={profile.label}
      className="rounded-md border border-[var(--line-hair)] bg-[var(--bg-void)]/50 p-3"
    >
      <div className="flex items-start justify-between gap-3">
        <div className="flex min-w-0 gap-2.5">
          <div className="relative grid size-8 shrink-0 place-items-center rounded-md border border-[var(--line-hair)] bg-[var(--bg-elevated)]">
            <Server className="size-4 text-[var(--text-mid)]" />
            <span
              className={
                connected
                  ? "absolute -right-0.5 -bottom-0.5 size-2 rounded-full bg-[var(--emerald-fg)]"
                  : "absolute -right-0.5 -bottom-0.5 size-2 rounded-full bg-[var(--text-low)]"
              }
            />
          </div>
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <h3 className="break-all font-semibold text-[var(--text-hi)] text-sm">
                {profile.label}
              </h3>
              <span
                className={
                  connected
                    ? "text-[var(--emerald-fg)]"
                    : "text-[var(--text-low)]"
                }
              >
                {t(connected ? "ssh.connected" : "sources.offline")}
              </span>
              {active && (
                <span className="text-[var(--cyan-fg)]">{t("ssh.active")}</span>
              )}
            </div>
            <p className="hud-mono mt-1 break-all text-[11px] text-[var(--text-mid)]">
              {profile.sshAlias}{" "}
              <span className="text-[var(--text-low)]">·</span> {address}
            </p>
          </div>
        </div>
        <div className="flex shrink-0 gap-1">
          <button
            aria-label={t("ssh.edit")}
            className="hud-btn"
            disabled={disabled}
            onClick={edit}
            title={t("ssh.edit")}
            type="button"
          >
            <Pencil className="size-3.5" />
          </button>
          <button
            aria-label={t("ssh.remove")}
            className="hud-btn hover:text-[var(--crimson-fg)]"
            disabled={disabled}
            onClick={remove}
            title={t("ssh.remove")}
            type="button"
          >
            <Trash2 className="size-3.5" />
          </button>
        </div>
      </div>
      <div className="mt-3 flex flex-wrap items-center justify-between gap-2 border-[var(--line-hair)] border-t pt-2.5">
        <label className="inline-flex items-center gap-2 text-[var(--text-low)]">
          {t("ssh.scenario")}
          <select
            className="hud-btn max-w-44"
            disabled={disabled}
            onChange={(e) => setScenario(e.target.value as Scenario)}
            value={scenario}
          >
            <option value="success">{t("ssh.success")}</option>
            <option value="authentication">{t("ssh.authentication")}</option>
            <option value="timeout">{t("ssh.timeoutOption")}</option>
            <option value="interrupted">{t("ssh.interrupted")}</option>
          </select>
        </label>
        <div className="flex flex-wrap gap-1.5">
          <button
            className="hud-btn"
            disabled={disabled}
            onClick={test}
            type="button"
          >
            <Cable className="size-3.5" />
            {t("ssh.test")}
          </button>
          {connected ? (
            <>
              <button
                className="hud-btn"
                disabled={disabled}
                onClick={() =>
                  servers.simulate(profile, "disconnect", "success")
                }
                type="button"
              >
                <Unplug className="size-3.5" />
                {t("ssh.disconnect")}
              </button>
              {scenario === "interrupted" && (
                <button
                  className="hud-btn hud-btn-danger"
                  disabled={disabled}
                  onClick={connect}
                  type="button"
                >
                  {t("ssh.drop")}
                </button>
              )}
              <button
                className="hud-btn hud-btn-emerald"
                disabled={disabled}
                onClick={() => {
                  selectSource(profile.id);
                  navigate("/");
                }}
                type="button"
              >
                {t("ssh.browse")}
                <ArrowRight className="size-3.5" />
              </button>
            </>
          ) : (
            <button
              className="hud-btn hud-btn-emerald"
              disabled={disabled}
              onClick={connect}
              type="button"
            >
              <Plug className="size-3.5" />
              {t("ssh.connect")}
            </button>
          )}
        </div>
      </div>
      {status && (
        <div className="mt-2 flex flex-wrap items-center gap-2">
          {status.pending && (
            <LoaderCircle className="size-3.5 animate-spin text-[var(--cyan-fg)]" />
          )}
          {error && (
            <CircleAlert className="size-3.5 text-[var(--crimson-fg)]" />
          )}
          <span
            className={
              error ? "text-[var(--crimson-fg)]" : "text-[var(--cyan-fg)]"
            }
            role={error ? "alert" : "status"}
          >
            {t(status.message)}
          </span>
          {status.retry && (
            <button
              className="hud-btn"
              disabled={disabled}
              onClick={() => {
                if (status.retry) {
                  servers.simulate(profile, status.retry, scenario);
                }
              }}
              type="button"
            >
              <RefreshCw className="size-3" />
              {t("sources.retry")}
            </button>
          )}
        </div>
      )}
    </article>
  );
}

export function ServerPanel() {
  const { servers, t, snapshot } = useDesktop();
  const { profiles, error, list } = servers;
  const { confirm, dialogProps } = useConfirmDialog();
  const [editing, setEditing] = useState<Profile | null | undefined>();
  const [failure, setFailure] = useState<MessageKey | null>(null);
  const location = useLocation();
  useEffect(() => {
    list();
  }, [list]);
  useEffect(() => {
    if (location.hash === "#servers") {
      document.getElementById("servers")?.scrollIntoView({ block: "start" });
    }
  }, [location]);

  async function remove(profile: Profile) {
    if (
      await confirm({
        title: t("ssh.removeTitle"),
        description: t("ssh.removeBody", { name: profile.label }),
        variant: "danger",
      })
    ) {
      setFailure(await servers.change(profile, null));
    }
  }
  const problem = error ?? failure;
  return (
    <section className="hud-panel p-4 text-xs">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex min-w-0 flex-1 items-start gap-2.5">
          <div className="grid size-7 shrink-0 place-items-center rounded border border-[var(--cyan-line)] bg-[var(--cyan-dim)] text-[var(--cyan-fg)]">
            <PlugZap className="size-4" />
          </div>
          <div>
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="font-bold text-[var(--text-hi)]">
                {t(snapshot?.sshLab ? "remote.simulation" : "ssh.title")}
              </h2>
              <span className="inline-flex items-center gap-1 rounded border border-[var(--forge-line)] bg-[var(--forge-dim)] px-1.5 py-0.5 font-medium text-[10px] text-[var(--forge-fg)]">
                <FlaskConical className="size-3" />
                {t("ssh.lab")}
              </span>
            </div>
            <p className="mt-1 text-[11px] text-[var(--text-mid)] leading-4">
              {t(snapshot?.sshLab ? "remote.simulationHint" : "ssh.intro")}
            </p>
          </div>
        </div>
        <div className="flex gap-1.5">
          <button
            aria-label={t("ssh.refresh")}
            className="hud-btn"
            disabled={servers.saving}
            onClick={() => {
              setFailure(null);
              servers.refresh();
            }}
            title={t("ssh.refresh")}
            type="button"
          >
            <RefreshCw className="size-3.5" />
          </button>
          <button
            className="hud-btn hud-btn-forge"
            disabled={servers.saving || !profiles || !!error}
            onClick={() => setEditing(null)}
            type="button"
          >
            <Plus className="size-3.5" />
            {t(snapshot?.sshLab ? "ssh.addSimulation" : "ssh.add")}
          </button>
        </div>
      </div>
      {problem && (
        <p className="mt-3 text-[var(--crimson-fg)]" role="alert">
          {t(problem)}
        </p>
      )}
      {!(profiles || error) && (
        <p className="mt-3 text-[var(--text-low)]" role="status">
          {t("loading")}
        </p>
      )}
      {profiles?.length === 0 && !error && (
        <div className="mt-3 flex items-center gap-3 rounded-md border border-[var(--line-strong)] border-dashed px-4 py-4 text-[var(--text-low)]">
          <Server className="size-5 shrink-0" />
          <div>
            <p className="font-medium text-[var(--text-hi)]">
              {t("ssh.empty")}
            </p>
            <p className="mt-1 text-[11px]">{t("ssh.emptyInfo")}</p>
          </div>
        </div>
      )}
      {profiles && profiles.length > 0 && (
        <div className="mt-3 grid gap-2">
          {profiles.map((profile) => (
            <ServerRow
              edit={() => setEditing(profile)}
              key={profile.id}
              profile={profile}
              remove={() => remove(profile)}
            />
          ))}
        </div>
      )}
      {editing !== undefined && (
        <ProfileDialog
          onClose={() => setEditing(undefined)}
          profile={editing}
        />
      )}
      <ConfirmDialog {...dialogProps} confirmLabel={t("ssh.remove")} />
    </section>
  );
}
