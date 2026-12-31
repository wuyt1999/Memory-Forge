import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { useNavigate } from "react-router";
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
import { liveId, remoteError } from "./remote-lab";
import type { DirectProfile } from "./use-direct-profiles";

const fingerprint = /^SHA256:[A-Za-z0-9+/]{43}$/;
interface Fingerprints {
  host: string;
  user: string;
}
const epochPattern = /^[1-9]\d{0,18}$/;
const key = /^ssh-ed25519 [A-Za-z0-9+/]{68}(?: [^\r\n]*)?$/;
interface Candidates {
  host: string;
  users: string[];
}

function candidates(value: {
  host: string;
  users?: string[];
  user?: string;
}): Candidates {
  const users = value.users ?? [value.user ?? ""];
  if (
    !(fingerprint.test(value.host) && Array.isArray(users) && users.length) ||
    users.some((id) => !fingerprint.test(id) || id === value.host)
  ) {
    throw new Error("SSH_TRUST_INVALID");
  }
  return { host: value.host, users };
}

async function matchKeys(row: DirectProfile) {
  const result = await invoke<Candidates & { user?: string }>("ssh_live_trust", {
    id: row.id,
    revision: row.revision,
    control: { op: "discover" },
  });
  return candidates(result);
}

async function trustEpoch(row: DirectProfile, control: Record<string, unknown>) {
  const { epoch } = await invoke<{ epoch: string | null }>("ssh_live_trust", {
    id: row.id,
    revision: row.revision,
    control,
  });
  if (epoch !== null && (typeof epoch !== "string" || !epochPattern.test(epoch))) {
    throw new Error("SSH_TRUST_INVALID");
  }
  return epoch;
}

function KeySelection({
  list,
  selected,
  choose,
}: {
  list: Candidates;
  selected: string;
  choose: (value: string) => void;
}) {
  const { t } = useDesktop();
  return (
    <>
      {list.users.length > 1 && (
        <fieldset className="grid gap-2">
          <legend>{t("live.chooseAgent")}</legend>
          {list.users.map((id) => (
            <label className="flex gap-2 break-all font-mono text-xs" key={id}>
              <input
                type="radio"
                checked={selected === id}
                onChange={() => choose(id)}
                name="agent-key"
              />
              {id}
            </label>
          ))}
        </fieldset>
      )}
      {selected && <FingerprintPair host={list.host} user={selected} />}
      <p>{t("personal.bound")}</p>
    </>
  );
}

function FingerprintPair({ host, user }: Fingerprints) {
  const { t } = useDesktop();
  return (
    <div className="grid gap-1 rounded border border-[var(--line-hair)] p-3">
      {t("personal.host")}
      <code className="break-all text-[var(--cyan-fg)] text-xs">{host}</code>
      {t("personal.user")}
      <code className="break-all text-[var(--cyan-fg)] text-xs">{user}</code>
    </div>
  );
}

function ConnectionButtons({
  row,
  locked,
  connect,
  onVerify,
  onSettings,
}: {
  row: DirectProfile;
  locked: boolean;
  connect: () => void;
  onVerify: () => void;
  onSettings: () => void;
}) {
  const { remote, t } = useDesktop();
  const disabled = locked || remote.state.phase !== "disconnected";
  const ready = remote.state.phase === "ready";
  const current =
    ready &&
    remote.target.id === liveId(row) &&
    remote.target.previewRevision === row.revision;
  const needsDisconnect = ready && !row.savedTrust;
  return (
    <>
      <button
        className="hud-btn hud-btn-emerald"
        disabled={locked || needsDisconnect || (disabled && !ready)}
        onClick={() => {
          if (row.savedTrust) {
            connect();
          } else {
            onVerify();
          }
        }}
        title={needsDisconnect ? t("live.switchHint") : undefined}
        type="button"
      >
        {t(current ? "ssh.browse" : "ssh.connect")}
      </button>
      <button
        className="hud-btn"
        disabled={disabled}
        onClick={() => onSettings()}
        type="button"
      >
        {t("live.title")}
      </button>
    </>
  );
}

export function LiveProfile({
  row,
  disabled: locked,
  managed,
}: {
  managed: boolean;
  row: DirectProfile;
  disabled: boolean;
}) {
  const { remote, t } = useDesktop();
  const navigate = useNavigate();
  const [intent, setIntent] = useState<"connect" | "settings">();
  const connecting = intent === "connect";
  const disabled = locked || remote.state.phase !== "disconnected";
  const [busy, setBusy] = useState(false);
  const [local, setLocal] = useState<Fingerprints>();
  const [epoch, setEpoch] = useState<string | null>();
  const [issue, setIssue] = useState<MessageKey>();
  const [fixture, setFixture] = useState<{ host: string; public: string }>();
  const [choices, setChoices] = useState<Candidates>();
  const address = row.host.includes(":") ? `[${row.host}]` : row.host;
  const endpoint = `${row.user}@${address}:${row.port}`;
  async function connect(profile: DirectProfile) {
    setIntent(undefined);
    const ok = await remote.connectSaved(profile);
    if (ok) {
      navigate("/");
    } else {
      window.requestAnimationFrame(() =>
        document
          .getElementById("ssh-lab-panel")
          ?.scrollIntoView({ block: "center" })
      );
    }
  }
  function show(mode: "connect" | "settings") {
    setIntent(mode);
    setEpoch(undefined);
    manage("inspect");
  }
  async function firstConnection() {
    if (managed) {
      show("connect");
      return;
    }
    setBusy(true);
    setEpoch(undefined);
    setIssue(undefined);
    try {
      // Only an explicit Connect may bind an unambiguous known_hosts match.
      // confirmLocal rechecks both keys and refuses to replace an existing pin.
      const existing = await trustEpoch(row, { op: "inspect" });
      if (existing === null) {
        setEpoch(null);
        const list = await matchKeys(row);
        if (list.users.length !== 1) {
          setChoices(list);
          setIntent("connect");
          return;
        }
        const saved = await trustEpoch(row, {
          op: "confirmLocal",
          host: list.host,
          user: list.users[0],
        });
        if (!saved) {
          throw new Error("SSH_TRUST_INVALID");
        }
      }
      remote.registry.markTrust(row.id, row.revision, true);
      await connect({ ...row, savedTrust: true });
    } catch (error) {
      setIssue(String(error) === "SSH_AUTH" ? "live.noAgent" : remoteError(error));
      setIntent("connect");
    } finally {
      setBusy(false);
    }
  }
  async function discover() {
    setIssue(undefined);
    setBusy(true);
    setLocal(undefined);
    setChoices(undefined);
    try {
      const list = await matchKeys(row);
      setChoices(list);
      if (list.users.length === 1) {
        setLocal({ host: list.host, user: list.users[0] });
      }
    } catch (error) {
      setIssue(
        String(error) === "SSH_AUTH" ? "live.noAgent" : remoteError(error)
      );
    } finally {
      setBusy(false);
    }
  }
  async function loadFixture() {
    setBusy(true);
    setIssue(undefined);
    try {
      const material = await invoke<{ host: string; public: string }>(
        "ssh_live_trust",
        {
          id: row.id,
          revision: row.revision,
          control: { op: "labKeys" },
        }
      );
      if (!(key.test(material.host) && key.test(material.public))) {
        throw new Error("SSH_TRUST_INVALID");
      }
      setFixture(material);
    } catch (error) {
      setIssue(remoteError(error));
    } finally {
      setBusy(false);
    }
  }
  async function manage(op: "inspect" | "confirm" | "revoke") {
    setBusy(true);
    setIssue(undefined);
    try {
      let control: Record<string, unknown> =
        op === "revoke" ? { op, epoch } : { op };
      if (op === "confirm") {
        if (local) {
          control = { op: "confirmLocal", ...local };
        } else if (managed && fixture) {
          control = { op, ...fixture };
        } else {
          throw new Error("SSH_TRUST_INVALID");
        }
      }
      const next = await trustEpoch(row, control);
      setLocal(undefined);
      remote.registry.markTrust(row.id, row.revision, next !== null);
      setEpoch(next);
      if (op === "confirm" && next && intent === "connect") {
        await connect({ ...row, savedTrust: true });
      }
      setChoices(undefined);
      setFixture(undefined);
    } catch (e) {
      setIssue(remoteError(e));
    } finally {
      setBusy(false);
    }
  }
  function select() {
    if (intent === "connect") {
      connect({ ...row, savedTrust: true });
      return;
    }
    remote.live(row.id, row.revision, endpoint, row.codexHome);
    close();
    window.requestAnimationFrame(() =>
      document
        .getElementById("ssh-lab-panel")
        ?.scrollIntoView({ block: "center" })
    );
  }
  function close() {
    if (busy) {
      return;
    }
    setIntent(undefined);
    setLocal(undefined);
    setChoices(undefined);
    setFixture(undefined);
  }
  return (
    <>
      <ConnectionButtons
        connect={() => connect(row)}
        locked={locked || busy}
        onSettings={() => show("settings")}
        onVerify={firstConnection}
        row={row}
      />
      {intent && (
        <Dialog
          onOpenChange={(value) => {
            if (!value) {
              close();
            }
          }}
          open
        >
          <DialogContent className="max-w-[570px] rounded-lg border-[var(--line-strong)] bg-[var(--bg-panel)] text-[var(--text-hi)]">
            <DialogHeader>
              <DialogTitle>
                {t(connecting ? "live.verifyConnect" : "live.title")}
              </DialogTitle>
              <DialogDescription className="break-all font-mono text-[var(--cyan-fg)]">
                {endpoint}
              </DialogDescription>
            </DialogHeader>
            <DialogBody className="grid gap-3 text-sm">
              <p className="break-all">
                {managed
                  ? t("direct.labKey")
                  : (row.identityFile ?? "SSH Agent")}{" "}
                · {row.codexHome ?? "~/.codex"}
              </p>
              {epoch === null &&
                (managed ? (
                  <button
                    className="hud-btn"
                    disabled={busy || disabled}
                    type="button"
                    onClick={loadFixture}
                  >
                    {t("live.labKeys")}
                  </button>
                ) : (
                  <>
                    <p>
                      {t(
                        row.authentication === "agent"
                          ? "live.agentScope"
                          : "personal.scope"
                      )}
                    </p>
                    <button
                      className="hud-btn"
                      disabled={busy || disabled}
                      type="button"
                      onClick={discover}
                    >
                      {t("personal.load")}
                    </button>
                    {choices && (
                      <KeySelection
                        list={choices}
                        selected={local?.user ?? ""}
                        choose={(user) => {
                          if (!busy) {
                            setLocal({ host: choices.host, user });
                          }
                        }}
                      />
                    )}
                  </>
                ))}
              {epoch && <p>{t("live.stored")}</p>}
              {busy && <p role="status">…</p>}
              {issue && (
                <p className="text-[var(--forge-fg)]" role="alert">
                  {t(issue)}
                </p>
              )}
            </DialogBody>
            <TrustActions
              busy={busy}
              canConfirm={Boolean(local || fixture)}
              close={close}
              confirm={() => manage("confirm")}
              connecting={connecting}
              disabled={disabled}
              epoch={epoch}
              revoke={() => manage("revoke")}
              select={select}
            />
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}

function TrustActions({
  busy,
  canConfirm,
  close,
  confirm,
  connecting,
  disabled,
  epoch,
  revoke,
  select,
}: {
  busy: boolean;
  canConfirm: boolean;
  close: () => void;
  confirm: () => void;
  connecting: boolean;
  disabled: boolean;
  epoch: string | null | undefined;
  revoke: () => void;
  select: () => void;
}) {
  const { t } = useDesktop();
  return (
    <DialogFooter>
      <button className="hud-btn" disabled={busy} onClick={close} type="button">
        {t("live.close")}
      </button>
      {epoch === null && (
        <button
          className="hud-btn hud-btn-emerald"
          disabled={busy || disabled || !canConfirm}
          onClick={confirm}
          type="button"
        >
          {t(connecting ? "live.verifyConnect" : "live.approve")}
        </button>
      )}
      {epoch && (
        <>
          <details>
            <summary className="hud-btn cursor-pointer">
              {t("direct.advanced")}
            </summary>
            <button
              className="hud-btn"
              disabled={busy || disabled}
              onClick={revoke}
              type="button"
            >
              {t("live.revoke")}
            </button>
          </details>
          <button
            className="hud-btn hud-btn-emerald"
            disabled={busy || disabled}
            onClick={select}
            type="button"
          >
            {t(connecting ? "ssh.connect" : "live.select")}
          </button>
        </>
      )}
    </DialogFooter>
  );
}
