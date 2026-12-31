import { useEffect, useState } from "react";
import type { LocalWriteProbe } from "@/features/desktop/api";
import { useDesktop } from "@/features/desktop/provider";
import { localProbeSource } from "@/features/sources/model";

export function useLocalWriteProbe(
  target: string,
  saving: boolean,
  remote?: boolean
) {
  const { api, state, t, snapshot } = useDesktop();
  const detail = state.sessionDetail;
  const key =
    !remote &&
    localProbeSource(api.source.id, snapshot) &&
    api.source.canEdit &&
    detail?.platform === "codex"
      ? detail.sessionKey
      : undefined;
  const [round, setRound] = useState(0);
  const [result, setResult] = useState<{
    key: string;
    target: string;
    round: number;
    probe: LocalWriteProbe;
  }>();

  useEffect(() => {
    if (!key) {
      return;
    }
    let active = true;
    const finish = (probe: LocalWriteProbe) => {
      if (active) {
        setResult({ key, target, round, probe });
      }
    };
    api.probeLocalWrite(key).then(finish, () => finish({ state: "blocked" }));
    return () => {
      active = false;
    };
  }, [api, key, target, round]);

  if (!key) {
    return {};
  }
  const probe =
    result?.key === key && result.target === target && result.round === round
      ? result.probe
      : undefined;
  const token =
    probe?.state === "release" ? (probe.token ?? undefined) : undefined;
  const blocked = probe?.state !== "free" && !token;
  let message = "";
  if (!probe) {
    message = t("local.checking");
  } else if (token) {
    message = t("local.releaseNotice");
  } else if (blocked) {
    message = probe.reason || t("local.unknown");
  }
  return {
    blocked,
    token,
    notice: (
      <div className="mt-2 flex items-center gap-2 text-[var(--amber-fg)] text-xs">
        <span role="status">{message}</span>
        {probe && (
          <button
            className="hud-btn ml-auto shrink-0"
            disabled={saving}
            onClick={() => setRound((n) => n + 1)}
            type="button"
          >
            {t("local.recheck")}
          </button>
        )}
      </div>
    ),
  };
}
