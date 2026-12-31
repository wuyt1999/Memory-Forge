import { useWriting } from "./write-state";
import { ChevronDown, Monitor, Server } from "lucide-react";
import { useNavigate } from "react-router";
import { useDesktop } from "@/features/desktop/provider";
import { canBrowse, DEV_LOCAL, type SessionSource, sourceCapabilities } from "./model";
import { liveId } from "./remote-lab";

function connectedLabel(
  item: Pick<SessionSource, "id" | "label">,
  prefix: string,
  t: ReturnType<typeof useDesktop>["t"]
) {
  const label = [prefix, item.label, t("ssh.connected")];
  if (!item.id.startsWith("ssh-live-")) {
    label.push(t("sources.readOnly"));
  }
  return label.join(" · ");
}

export function SourceSelector() {
  const { selectSource, snapshot, source, t, remote } = useDesktop();
  const navigate = useNavigate();
  const writing = useWriting(remote.target.id);
  const { live, simulations } = sourceCapabilities(snapshot);
  const sources = snapshot?.sources;
  if (!sources || (sources.length < 2 && !live)) {
    return null;
  }
  const local = sources.find((item) => item.id === (snapshot?.devLocal ? DEV_LOCAL : "local"));
  const samples = sources.filter((item) => item !== local);
  const saved = remote.registry.rows?.filter((row) => row.savedTrust) ?? [];
  const connected = remote.state.phase === "ready";
  const busy =
    writing || remote.switching ||
    ["disconnecting", "testing", "connecting"].includes(remote.state.phase);
  async function choose(id: string) {
    if (id === DEV_LOCAL && !snapshot?.devLocal?.available) {
      navigate("/settings#local-access");
      return;
    }
    if (id === "manage-servers") {
      navigate("/settings#servers");
      return;
    }
    const row = saved.find((r) => liveId(r) === id);
    if (row) {
      const ok = await remote.connectSaved(row);
      navigate(ok ? "/" : "/settings#ssh-lab-panel");
      return;
    }
    selectSource(id);
    if (id === remote.target.id || id === DEV_LOCAL || id === "local") {
      navigate("/");
    }
  }
  const Icon = source.kind === "local" ? Monitor : Server;
  return (
    <label className="relative mr-1 inline-flex h-7 shrink-0 items-center rounded-md border border-[var(--line-strong)] bg-[var(--bg-elevated)] text-[var(--text-hi)]">
      {source.kind === "ssh" && (
        <span className="absolute -top-0.5 -left-0.5 size-2 rounded-full bg-[var(--emerald-fg)]" />
      )}
      <Icon
        aria-hidden
        className="pointer-events-none absolute left-2 size-3.5 text-[var(--cyan-fg)]"
      />
      <select
        aria-label={t("sources.label")}
        className="h-full max-w-40 cursor-pointer appearance-none rounded-md bg-transparent pr-6 pl-7 font-medium text-xs outline-none focus-visible:ring-1 focus-visible:ring-[var(--cyan-fg)]"
        disabled={busy}
        onChange={(event) => choose(event.target.value)}
        title={
          source.kind === "ssh"
            ? connectedLabel(source, source.id === remote.target.id ? "SSH" : t("ssh.demo"), t)
            : t("sources.label")
        }
        value={remote.switching ? "switching" : source.id}
      >
        {local && (
          <option className="bg-[var(--bg-panel)] text-[var(--text-hi)]" value={local.id}>
            {t("sources.local")}
          </option>
        )}
        {remote.switching && (
          <option value="switching">{t("direct.switching")}</option>
        )}
        {live &&
          saved.map((row) => (
            <option
              className="bg-[var(--bg-panel)] text-[var(--text-hi)]"
              disabled={
                remote.state.phase === "checking" ||
                remote.state.phase === "unknown"
              }
              key={row.id}
              value={liveId(row)}
            >
              SSH · {row.label}
              {connected && remote.target.id === liveId(row)
                ? ` · ${t("ssh.connected")}`
                : ""}
            </option>
          ))}
        {live &&
          connected &&
          !saved.some((row) => liveId(row) === remote.target.id) && (
            <option
              className="bg-[var(--bg-panel)] text-[var(--text-hi)]"
              value={remote.target.id}
            >
              {connectedLabel(remote.target, "SSH", t)}
            </option>
          )}
        {snapshot?.sshProfilesUnavailable && (
          <option disabled value="">
            {t("sources.profilesUnavailable")}
          </option>
        )}
        {(live || simulations) && (
          <option value="manage-servers">{t("ssh.manage")}…</option>
        )}
        {samples.map((item) => (
          <SampleOption item={item} key={item.id} />
        ))}
      </select>
      <ChevronDown
        aria-hidden
        className="pointer-events-none absolute right-1.5 size-3 text-[var(--text-mid)]"
      />
    </label>
  );
}

function SampleOption({ item }: { item: SessionSource }) {
  const { snapshot, t } = useDesktop();
  return (
    <option
      className="bg-[var(--bg-panel)] text-[var(--text-hi)]"
      disabled={!canBrowse(item)}
      value={item.id}
    >
      {item.kind === "local" && t("sources.localSample")}
      {item.kind === "mock" && t("sources.mock", { name: item.label })}
      {item.kind === "ssh" &&
        `${canBrowse(item) || snapshot?.sshLab ? t("ssh.demo") : "SSH"} · ${item.label}`}
      {!canBrowse(item) && ` · ${t("sources.offline")}`}
      {item.kind === "ssh" &&
        canBrowse(item) &&
        ` · ${t("ssh.connected")} · ${t("sources.readOnly")}`}
      {item.kind !== "ssh" &&
        canBrowse(item) &&
        !item.canEdit &&
        ` · ${t("sources.readOnly")}`}
    </option>
  );
}
