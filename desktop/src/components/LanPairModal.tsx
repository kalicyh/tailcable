import { useEffect, useState } from "react";
import {
  Check,
  Copy,
  KeyRound,
  Laptop,
  Loader2,
  Radar,
  RefreshCw,
  Wifi,
  X,
} from "lucide-react";
import { useTailCable } from "../lib/store";

type PairTab = "nearby" | "manual";

function formatSpacedCode(code: string): string {
  const digits = code.replace(/\D/g, "");
  if (digits.length === 6) {
    return `${digits.slice(0, 3)} ${digits.slice(3)}`;
  }
  return code;
}

export function LanPairModal() {
  const {
    t,
    activeDrawer,
    setActiveDrawer,
    daemonRunning,
    startingNode,
    config,
    startNode,
    lanDiscoveredPeers,
    lanLocalIps,
    lanPairingCode,
    outgoingLanPair,
    pendingOutboundHost,
    refreshLanDiscover,
    requestLanPair,
    generateLanCode,
    pairLanWithCode,
    copyText,
    busyAction,
  } = useTailCable();

  const [tab, setTab] = useState<PairTab>("nearby");
  const [manualTarget, setManualTarget] = useState("");
  const [manualCode, setManualCode] = useState("");
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [copiedCode, setCopiedCode] = useState(false);

  useEffect(() => {
    if (activeDrawer !== "lan-pair") return;
    void refreshLanDiscover();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setActiveDrawer(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [activeDrawer, refreshLanDiscover, setActiveDrawer]);

  useEffect(() => {
    if (activeDrawer !== "lan-pair" || !lanPairingCode) return;
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [activeDrawer, lanPairingCode]);

  if (activeDrawer !== "lan-pair") return null;

  const unpairedNearby = lanDiscoveredPeers.filter((p) => !p.paired);
  const remainingSecs = lanPairingCode
    ? Math.max(0, Math.floor((lanPairingCode.expires_at_unix_ms - nowMs) / 1000))
    : 0;
  const cleanCodeDigits = manualCode.replace(/\D/g, "").slice(0, 6);

  const handleManualSubmit = async () => {
    const trimmed = manualTarget.trim();
    if (!trimmed) return;
    if (cleanCodeDigits.length === 6) {
      const ok = await pairLanWithCode(trimmed, cleanCodeDigits);
      if (ok) {
        setManualCode("");
        setActiveDrawer(null);
      }
    } else {
      const ok = await requestLanPair(trimmed, trimmed);
      if (ok) {
        setActiveDrawer(null);
      }
    }
  };

  const handleCopyCode = async () => {
    if (!lanPairingCode) return;
    await copyText(lanPairingCode.code);
    setCopiedCode(true);
    window.setTimeout(() => setCopiedCode(false), 1800);
  };

  return (
    <div
      className="fixed inset-0 z-40 flex items-center justify-center bg-[var(--drawer-backdrop)] p-6 backdrop-blur-[6px] sm:p-8"
      onClick={() => setActiveDrawer(null)}
    >
      <div
        data-testid="lan-pair-modal"
        role="dialog"
        aria-label={t("lan.modalTitle")}
        onClick={(e) => e.stopPropagation()}
        className="glass-modal animate-modal-in flex max-h-[calc(100vh-72px)] w-full max-w-[492px] flex-col overflow-hidden rounded-[24px]"
      >
        {/* Pinned Header */}
        <div className="shrink-0 flex items-center justify-between px-6 pb-3 pt-5">
          <div>
            <h2 className="text-[16px] font-semibold tracking-tight text-[var(--ink-primary)]">
              {t("lan.modalTitle")}
            </h2>
            <p className="mt-0.5 text-[12px] text-[var(--ink-muted)]">{t("lan.modalSubtitle")}</p>
          </div>
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              aria-label={t("topbar.refresh")}
              onClick={() => void refreshLanDiscover()}
              className="flex h-8 w-8 cursor-pointer items-center justify-center rounded-full text-[var(--ink-muted)] transition-colors hover:bg-white/10 hover:text-[var(--ink-primary)]"
            >
              <RefreshCw className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              aria-label={t("popover.close")}
              onClick={() => setActiveDrawer(null)}
              className="flex h-8 w-8 cursor-pointer items-center justify-center rounded-full text-[var(--ink-muted)] transition-colors hover:bg-white/10 hover:text-[var(--ink-primary)]"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* Pinned Segmented Tab Switch */}
        <div className="shrink-0 px-6 pb-4">
          <div className="grid grid-cols-2 gap-1 rounded-2xl bg-black/20 p-1 ring-1 ring-[var(--glass-border)]">
            <button
              type="button"
              data-testid="lan-tab-nearby"
              onClick={() => setTab("nearby")}
              className={`flex cursor-pointer items-center justify-center gap-1.5 rounded-xl py-1.5 text-[12.5px] font-medium transition-all ${
                tab === "nearby"
                  ? "bg-white/[0.12] text-[var(--ink-primary)] shadow-sm ring-1 ring-white/15"
                  : "text-[var(--ink-muted)] hover:text-[var(--ink-primary)]"
              }`}
            >
              <Radar className="h-3.5 w-3.5" />
              <span>{t("lan.tabNearby")}</span>
            </button>
            <button
              type="button"
              data-testid="lan-tab-manual"
              onClick={() => setTab("manual")}
              className={`flex cursor-pointer items-center justify-center gap-1.5 rounded-xl py-1.5 text-[12.5px] font-medium transition-all ${
                tab === "manual"
                  ? "bg-white/[0.12] text-[var(--ink-primary)] shadow-sm ring-1 ring-white/15"
                  : "text-[var(--ink-muted)] hover:text-[var(--ink-primary)]"
              }`}
            >
              <KeyRound className="h-3.5 w-3.5" />
              <span>{t("lan.tabManual")}</span>
            </button>
          </div>
        </div>

        {/* Scrollable Body */}
        <div className="min-h-0 flex-1 overflow-y-auto px-6 pb-6">
          {!daemonRunning && (
            <div className="mb-4 flex flex-wrap items-center justify-between gap-3 rounded-2xl bg-amber-500/14 px-4 py-3 text-[12px] text-amber-200 ring-1 ring-amber-400/30">
              <span>{t("toast.lanStartFirst")}</span>
              <button
                type="button"
                data-testid="lan-modal-start-node-btn"
                disabled={startingNode}
                onClick={() =>
                  void startNode(config.transportMode === "tailscale" ? "lan" : config.transportMode)
                }
                className="flex shrink-0 cursor-pointer items-center gap-1.5 rounded-full bg-amber-400 px-3 py-1.5 text-[11.5px] font-semibold text-slate-950 transition-colors hover:bg-amber-300 disabled:opacity-60"
              >
                {startingNode && <Loader2 className="h-3 w-3 animate-spin" />}
                <span>{t("lan.startLanNodeNow")}</span>
              </button>
            </div>
          )}

          {pendingOutboundHost && (
            <div
              data-testid="lan-outbound-waiting"
              className="mb-4 flex items-center justify-between gap-3 rounded-2xl bg-sky-500/15 px-4 py-3 text-[12.5px] text-sky-200 ring-1 ring-sky-400/35"
            >
              <div className="flex items-center gap-2.5">
                <Loader2 className="h-4 w-4 shrink-0 animate-spin text-sky-300" />
                <span>
                  {t("lan.waitingConfirm", {
                    host: outgoingLanPair?.remote_hostname || pendingOutboundHost,
                  })}
                </span>
              </div>
              {outgoingLanPair?.confirm_code && (
                <span className="rounded-lg bg-white/10 px-2 py-0.5 font-mono text-[12.5px] font-semibold tracking-wider text-sky-100">
                  {t("lan.waitingCode")} {formatSpacedCode(outgoingLanPair.confirm_code)}
                </span>
              )}
            </div>
          )}

          {tab === "nearby" ? (
            unpairedNearby.length > 0 ? (
              <div className="divide-y divide-[var(--glass-border)]">
                {unpairedNearby.map((peer) => {
                  const target = `${peer.lan_ip}:${peer.pair_port}`;
                  const isRequesting =
                    busyAction === `lan-request:${target}` ||
                    pendingOutboundHost === peer.hostname;
                  return (
                    <div
                      key={peer.node_id}
                      data-testid={`lan-nearby-${peer.node_id}`}
                      className="flex items-center justify-between gap-3 py-3 first:pt-1 last:pb-1"
                    >
                      <div className="flex min-w-0 items-center gap-3">
                        <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-2xl bg-white/[0.06] text-sky-300 ring-1 ring-[var(--glass-border)]">
                          <Laptop className="h-5 w-5" />
                        </div>
                        <div className="min-w-0">
                          <div className="truncate text-[13.5px] font-medium text-[var(--ink-primary)]">
                            {peer.hostname}
                          </div>
                          <div className="font-mono text-[11.5px] text-[var(--ink-muted)]">
                            {peer.lan_ip} · {peer.os}
                          </div>
                        </div>
                      </div>
                      <button
                        type="button"
                        data-testid={`lan-connect-${peer.node_id}`}
                        disabled={!daemonRunning || isRequesting}
                        onClick={() => void requestLanPair(target, peer.hostname)}
                        className="flex shrink-0 cursor-pointer items-center gap-1.5 rounded-full bg-sky-500/85 px-3.5 py-1.5 text-[12px] font-semibold text-slate-950 transition-all hover:bg-sky-400 disabled:opacity-50"
                      >
                        {isRequesting ? (
                          <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        ) : (
                          <Wifi className="h-3.5 w-3.5" />
                        )}
                        <span>{t("lan.connectPair")}</span>
                      </button>
                    </div>
                  );
                })}
              </div>
            ) : (
              <div className="flex flex-col items-center py-8 text-center">
                <div className="flex h-14 w-14 items-center justify-center rounded-full bg-sky-500/12 text-sky-300 ring-1 ring-sky-400/25">
                  <Radar className="h-6 w-6 animate-pulse" />
                </div>
                <div className="mt-3.5 text-[13.5px] font-medium text-[var(--ink-primary)]">
                  {t("lan.noNearbyTitle")}
                </div>
                <p className="mt-1.5 max-w-[340px] text-[12px] leading-relaxed text-[var(--ink-muted)]">
                  {t("lan.noNearbySub")}
                </p>
              </div>
            )
          ) : (
            <div className="space-y-5">
              {/* Manual target + optional 6-digit PIN */}
              <div className="space-y-3">
                <div className="space-y-1.5">
                  <label
                    htmlFor="lan-manual-target"
                    className="block text-[12px] font-medium text-[var(--ink-primary)]"
                  >
                    {t("lan.manualTargetLabel")}
                  </label>
                  <input
                    id="lan-manual-target"
                    type="text"
                    value={manualTarget}
                    onChange={(e) => setManualTarget(e.target.value)}
                    placeholder={t("lan.manualTargetPlaceholder")}
                    className="glass-input w-full rounded-xl px-3.5 py-2 font-mono text-[12.5px]"
                  />
                </div>

                <div className="space-y-1.5">
                  <label
                    htmlFor="lan-manual-code"
                    className="block text-[12px] font-medium text-[var(--ink-primary)]"
                  >
                    {t("lan.manualCodeLabel")}
                  </label>
                  <input
                    id="lan-manual-code"
                    type="text"
                    inputMode="numeric"
                    maxLength={7}
                    value={manualCode}
                    onChange={(e) => setManualCode(e.target.value)}
                    placeholder="482 917"
                    className="glass-input w-full rounded-xl px-3.5 py-2 text-center font-mono text-[18px] tracking-[0.35em]"
                  />
                </div>

                <button
                  type="button"
                  data-testid="lan-manual-submit"
                  disabled={!daemonRunning || !manualTarget.trim() || Boolean(busyAction)}
                  onClick={() => void handleManualSubmit()}
                  className="flex w-full cursor-pointer items-center justify-center gap-2 rounded-xl bg-sky-500/90 py-2.5 text-[13px] font-semibold text-slate-950 transition-all hover:bg-sky-400 disabled:opacity-50"
                >
                  <span>
                    {cleanCodeDigits.length === 6
                      ? t("lan.manualPairBtn")
                      : t("lan.manualRequestBtn")}
                  </span>
                </button>
              </div>

              {/* Local 6-digit PIN generator for headless peers */}
              <div className="space-y-3 border-t border-[var(--glass-border)] pt-4">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[12px] font-medium text-[var(--ink-secondary)]">
                    {t("lan.localCodeSection")}
                  </span>
                  <button
                    type="button"
                    data-testid="lan-generate-code-btn"
                    disabled={!daemonRunning || busyAction === "lan-code"}
                    onClick={() => void generateLanCode()}
                    className="glass-pill cursor-pointer rounded-full px-3 py-1 text-[11.5px] font-medium text-[var(--ink-primary)] disabled:opacity-50"
                  >
                    {lanPairingCode ? t("lan.refreshCode") : t("lan.generateCode")}
                  </button>
                </div>

                {lanPairingCode && (
                  <div
                    data-testid="lan-generated-code"
                    className="rounded-2xl bg-white/[0.045] p-4 text-center ring-1 ring-[var(--glass-border)]"
                  >
                    <div className="flex items-center justify-center gap-3">
                      <span className="font-mono text-[28px] font-semibold tracking-[0.22em] text-sky-200 select-text">
                        {formatSpacedCode(lanPairingCode.code)}
                      </span>
                      <button
                        type="button"
                        onClick={() => void handleCopyCode()}
                        className="flex h-8 w-8 cursor-pointer items-center justify-center rounded-full bg-white/10 text-[var(--ink-secondary)] hover:bg-white/20 hover:text-[var(--ink-primary)]"
                      >
                        {copiedCode ? (
                          <Check className="h-3.5 w-3.5 text-emerald-300" />
                        ) : (
                          <Copy className="h-3.5 w-3.5" />
                        )}
                      </button>
                    </div>
                    <div className="mt-1.5 text-[11.5px] text-[var(--ink-muted)]">
                      {t("lan.codeExpires", { secs: remainingSecs })}
                      {(lanPairingCode.lan_ips.length > 0 || lanLocalIps.length > 0) && (
                        <span className="ml-2 font-mono">
                          · {(lanPairingCode.lan_ips[0] ?? lanLocalIps[0])}:{lanPairingCode.pair_port}
                        </span>
                      )}
                    </div>
                  </div>
                )}
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
