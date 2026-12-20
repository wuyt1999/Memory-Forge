import { AlertTriangle, Save, Server } from "lucide-react";
import { type FormEvent, useState } from "react";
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
import type { Profile, ProfileInput } from "./use-server-profiles";

const aliasPattern = /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,254}$/;
const invalidPath = /[\\:]/;
const inputStyle =
  "h-9 w-full rounded-md border border-[var(--line-strong)] bg-[var(--bg-void)] px-3 text-[var(--text-hi)] text-sm outline-none placeholder:text-[var(--text-low)] focus:border-[var(--cyan-fg)]";
const control = (text: string) =>
  Array.from(text).some((c) => c.charCodeAt(0) < 32 || c.charCodeAt(0) === 127);

function validate({
  label,
  sshAlias,
  codexHome,
}: ProfileInput): MessageKey | null {
  if (!label || Array.from(label).length > 80 || control(label)) {
    return "ssh.invalidName";
  }
  if (!aliasPattern.test(sshAlias)) {
    return "ssh.invalidAlias";
  }
  if (codexHome) {
    const utf8 = new TextEncoder();
    const parts = codexHome.slice(1).split("/");
    if (
      !codexHome.startsWith("/") ||
      control(codexHome) ||
      invalidPath.test(codexHome) ||
      utf8.encode(codexHome).length > 4087 ||
      parts.some(
        (part) =>
          !part ||
          part === "." ||
          part === ".." ||
          utf8.encode(part).length > 255
      )
    ) {
      return "ssh.invalidHome";
    }
  }
  return null;
}

export function ProfileDialog({
  profile,
  onClose,
}: {
  profile: Profile | null;
  onClose: () => void;
}) {
  const { servers, t } = useDesktop();
  const [name, setName] = useState(profile?.label ?? "");
  const [alias, setAlias] = useState(profile?.sshAlias ?? "");
  const [directory, setDirectory] = useState(profile?.codexHome ?? "");
  const [error, setError] = useState<MessageKey | null>(null);
  const input = {
    label: name.trim(),
    sshAlias: alias.trim(),
    codexHome: directory.trim() || null,
  };
  const rebind =
    profile &&
    (profile.sshAlias !== input.sshAlias ||
      profile.codexHome !== input.codexHome);

  async function save(event: FormEvent) {
    event.preventDefault();
    if (servers.saving) {
      return;
    }
    const failure = validate(input) ?? (await servers.change(profile, input));
    if (failure) {
      setError(failure);
    } else {
      onClose();
    }
  }

  return (
    <Dialog
      onOpenChange={(open) => {
        if (!(open || servers.saving)) {
          onClose();
        }
      }}
      open
    >
      <DialogContent className="max-w-[480px] rounded-lg border-[var(--line-strong)] bg-[var(--bg-panel)] text-[var(--text-hi)]">
        <DialogHeader className="border-[var(--line-hair)]">
          <DialogTitle className="flex items-center gap-2 text-sm">
            <Server className="size-4 text-[var(--cyan-fg)]" />
            {t(profile ? "ssh.editTitle" : "ssh.add")}
          </DialogTitle>
        </DialogHeader>
        <form className="flex min-h-0 flex-col" onSubmit={save}>
          <DialogBody className="space-y-4 px-5 py-4 text-xs">
            <DialogDescription className="text-[var(--text-mid)] leading-5">
              {t("ssh.help")}
            </DialogDescription>
            <label className="grid gap-1.5">
              {t("ssh.label")}
              <input
                autoComplete="off"
                className={inputStyle}
                onChange={(e) => setName(e.target.value)}
                placeholder={t("ssh.example")}
                value={name}
              />
            </label>
            <label className="grid gap-1.5">
              {t("ssh.alias")}
              <input
                autoCapitalize="none"
                autoComplete="off"
                className={`${inputStyle} hud-mono`}
                onChange={(e) => setAlias(e.target.value)}
                placeholder="lab-a"
                spellCheck={false}
                value={alias}
              />
            </label>
            <label className="grid gap-1.5">
              <span>
                {t("ssh.home")}{" "}
                <span className="text-[var(--text-low)]">
                  · {t("ssh.optional")}
                </span>
              </span>
              <input
                autoComplete="off"
                className={`${inputStyle} hud-mono`}
                onChange={(e) => setDirectory(e.target.value)}
                placeholder="/home/dev/.codex"
                spellCheck={false}
                value={directory}
              />
            </label>
            {rebind && (
              <p className="flex gap-2 text-[var(--forge-fg)] leading-5">
                <AlertTriangle className="mt-0.5 size-4 shrink-0" />
                {t("ssh.rebind")}
              </p>
            )}
            {error && (
              <p className="text-[var(--crimson-fg)]" role="alert">
                {t(error)}
              </p>
            )}
          </DialogBody>
          <DialogFooter className="flex justify-end gap-2 border-[var(--line-hair)] bg-[var(--bg-elevated)]">
            <button
              className="hud-btn"
              disabled={servers.saving}
              onClick={onClose}
              type="button"
            >
              {t("session.cancel")}
            </button>
            <button
              className="hud-btn hud-btn-forge"
              disabled={servers.saving}
              type="submit"
            >
              <Save className="size-3.5" />
              {t(servers.saving ? "loading" : "ssh.save")}
            </button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
