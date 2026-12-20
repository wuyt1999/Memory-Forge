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
import type { MessageKey } from "@/features/desktop/i18n";
import { useDesktop } from "@/features/desktop/provider";
import type { DirectProfile } from "./use-direct-profiles";

interface Match {
  count: number;
  fingerprint: string;
}
const maxBytes = 1024 * 1024;
const fingerprintPattern = /^SHA256:[A-Za-z0-9+/]{43}$/;
const messages = new Map<string, MessageKey>([
  ["SSH_PLAN_MISMATCH", "plan.mismatch"],
  ["SSH_PLAN_KEY", "plan.key"],
  ["SSH_PLAN_POLICY", "plan.policy"],
  ["SSH_BUSY", "remote.busy"],
  ["SSH_TRUST_UNKNOWN", "trust.unknown"],
  ["SSH_TRUST_CONFLICT", "trust.conflict"],
  ["SSH_TRUST_REVOKED", "trust.revoked"],
  ["SSH_TRUST_UNSUPPORTED", "trust.unsupported"],
  ["SSH_TRUST_INVALID", "trust.invalid"],
  ["SSH_TRUST_LIMIT", "trust.limit"],
  ["SSH_DIRECT_CONFLICT", "ssh.conflict"],
  ["SSH_DIRECT_STORAGE", "direct.storage"],
]);

function example(row: DirectProfile, changed: boolean) {
  const name = row.port === 22 ? row.host : `[${row.host}]:${row.port}`;
  const alternate = row.port === 22 ? `[${row.host}]:2222` : row.host;
  const a =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcH";
  const b =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI";
  const record = `${name} ${changed ? b : a}`;
  return [`${alternate} ${b}`, record, record].join("\n");
}

async function read(file: File) {
  if (file.size > maxBytes) {
    throw new Error("SSH_TRUST_LIMIT");
  }
  return new TextDecoder("utf-8", { fatal: true }).decode(
    await file.arrayBuffer()
  );
}

export function HostTrustDialog({
  row,
  close,
}: {
  row: DirectProfile;
  close: () => void;
}) {
  const { t, remote } = useDesktop();
  const [material, setMaterial] = useState("");
  const [busy, setBusy] = useState(false);
  const [match, setMatch] = useState<Match>();
  const [baseline, setBaseline] = useState<string>();
  const [problem, setProblem] = useState<MessageKey>();
  const changed = baseline && match && baseline !== match.fingerprint;
  const endpoint = row.host.includes(":")
    ? `[${row.host}]:${row.port}`
    : `${row.host}:${row.port}`;
  async function inspect(source: File | boolean) {
    setBusy(true);
    setMatch(undefined);
    setMaterial("");
    setProblem(undefined);
    try {
      const document =
        typeof source === "boolean" ? example(row, source) : await read(source);
      const result = await invoke<Match>("ssh_inspect_host", {
        request: { id: row.id, revision: row.revision, document },
      });
      if (
        !(
          fingerprintPattern.test(result.fingerprint) &&
          Number.isSafeInteger(result.count)
        ) ||
        result.count < 1
      ) {
        throw new Error("SSH_TRUST_INVALID");
      }
      setMaterial(document);
      setMatch(result);
    } catch (error) {
      const code = error instanceof Error ? error.message : String(error);
      setProblem(messages.get(code) ?? "trust.invalid");
    } finally {
      setBusy(false);
    }
  }
  async function prepare() {
    if (!match || busy || changed) {
      return;
    }
    setBusy(true);
    setProblem(undefined);
    try {
      const checked = await invoke<Match>("ssh_prepare_offline", {
        request: { id: row.id, revision: row.revision, document: material },
      });
      if (checked.fingerprint !== match.fingerprint) {
        throw new Error("SSH_PLAN_MISMATCH");
      }
      remote.planned(
        row.id,
        row.revision,
        `${t("plan.title")} · ${row.user}@${endpoint}`,
        row.codexHome
      );
      close();
      window.requestAnimationFrame(() =>
        document
          .getElementById("ssh-lab-panel")
          ?.scrollIntoView({ block: "center" })
      );
    } catch (error) {
      setProblem(
        messages.get(error instanceof Error ? error.message : String(error)) ??
          "trust.invalid"
      );
    } finally {
      setBusy(false);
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
      <DialogContent className="max-w-[540px] rounded-lg border-[var(--line-strong)] bg-[var(--bg-panel)] text-[var(--text-hi)]">
        <DialogHeader>
          <DialogTitle>{t("trust.title")}</DialogTitle>
        </DialogHeader>
        <DialogBody className="space-y-4 px-5 py-4 text-xs">
          <DialogDescription className="text-[var(--text-mid)] leading-5">
            {t("trust.scope")}
          </DialogDescription>
          <code className="block break-all text-[var(--cyan-fg)]">
            {endpoint}
          </code>
          <fieldset className="grid gap-3" disabled={busy}>
            <div className="flex flex-wrap gap-2">
              <button
                className="hud-btn"
                onClick={() => inspect(false)}
                type="button"
              >
                {t("trust.sample")}
              </button>
              <button
                className="hud-btn"
                onClick={() => inspect(true)}
                type="button"
              >
                {t("trust.replace")}
              </button>
            </div>
            <label className="grid gap-2">
              {t("trust.file")}
              <input
                onChange={(e) => {
                  const file = e.target.files?.[0];
                  e.target.value = "";
                  if (file) {
                    inspect(file);
                  }
                }}
                type="file"
              />
            </label>
          </fieldset>
          {baseline && (
            <p className="break-all">
              {t("trust.baseline")} · <code>{baseline}</code>
            </p>
          )}
          {busy && <p role="status">{t("loading")}</p>}
          {problem && (
            <p className="text-[var(--crimson-fg)]" role="alert">
              {t(problem)}
            </p>
          )}
          {match && (
            <div className="grid gap-2 break-all rounded-md border border-[var(--line-hair)] p-3">
              <strong>
                Ed25519 · {t("trust.records")} {match.count}
              </strong>
              <code>{match.fingerprint}</code>
              {changed && (
                <p className="text-[var(--crimson-fg)]" role="alert">
                  {t("trust.changed")}
                </p>
              )}
              {baseline === match.fingerprint && (
                <p role="status">{t("trust.same")}</p>
              )}
              {!baseline && (
                <button
                  className="hud-btn"
                  onClick={() => setBaseline(match.fingerprint)}
                  type="button"
                >
                  {t("trust.use")}
                </button>
              )}
            </div>
          )}
          <p className="text-[var(--text-mid)] leading-5">{t("trust.note")}</p>
          {match && (
            <p className="break-all text-[var(--text-mid)] leading-5">
              {t("plan.scope")}
            </p>
          )}
        </DialogBody>
        <DialogFooter>
          {match && (
            <button
              className="hud-btn hud-btn-emerald"
              disabled={
                busy ||
                Boolean(changed) ||
                remote.state.phase !== "disconnected"
              }
              onClick={prepare}
              type="button"
            >
              {t("plan.prepare")}
            </button>
          )}
          <button
            className="hud-btn"
            disabled={busy}
            onClick={close}
            type="button"
          >
            {t("trust.close")}
          </button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
