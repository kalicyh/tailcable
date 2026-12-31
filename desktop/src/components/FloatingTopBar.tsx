import {
  ExternalLink,
  LayoutGrid,
  Maximize2,
  Minimize2,
  Minus,
  Plus,
  Power,
  RefreshCw,
  SlidersHorizontal,
  Wifi,
  X,
} from "lucide-react";
import { describeTunnelLink } from "../lib/format";
import { useTailCable } from "../lib/store";
import tailcableMark from "../assets/tailcable-mark.png";

export function FloatingTopBar() {
  const {
    t,
    hostOs,
    daemonOnline,
    daemonRunning,
    startingNode,
    status,
    config,
    loginUrl,
    peers,
    lanDiscoveredPeers,
    pendingOutboundHost,
    requestLanPair,
    selectedPeerHostname,
    setSelectedPeerHostname,
    activeDrawer,
    setActiveDrawer,
    refreshing,
    refreshAll,
    refreshDoctor,
    startNode,
    stopNode,
    openLoginUrl,
    windowMaximized,
    minimizeWindow,
    toggleMaximizeWindow,
    closeWindow,
    doctorSummary,
    busyAction,
  } = useTailCable();

  const selfIp = status?.mesh.self_node?.tailnet_ips?.[0] ?? null;
  const needsLogin = Boolean(
    loginUrl && !daemonOnline && config.transportMode !== "lan",
  );
  const unpairedNearby = lanDiscoveredPeers.filter((p) => !p.paired);
  const hasAnyTopPeers = peers.length > 0 || unpairedNearby.length > 0;

  const hasMissingRequiredDriver =
    doctorSummary.hostStatus === "fail" ||
    doctorSummary.hostStatus === "warn" ||
    doctorSummary.clientStatus === "fail" ||
    doctorSummary.clientStatus === "warn";

  const handleStatusCapsuleClick = () => {
    if (needsLogin && loginUrl) {
      void openLoginUrl(loginUrl);
      return;
    }
    if (daemonRunning) {
      void stopNode();
    } else if (!startingNode) {
      void startNode();
    }
  };

  const handleHeaderDoubleClick = (e: React.MouseEvent<HTMLElement>) => {
    if (hostOs !== "windows") return;
    if (
      e.target instanceof Element &&
      e.target.closest("button, a, input, select, textarea")
    ) {
      return;
    }
    void toggleMaximizeWindow();
  };

  return (
    <header
      data-testid="floating-topbar"
      data-tauri-drag-region
      onDoubleClick={handleHeaderDoubleClick}
      className={`relative z-20 flex h-[56px] shrink-0 items-center justify-between pr-4 ${
        hostOs === "macos" ? "pl-[84px]" : "pl-4"
      }`}
    >
      {/* Left: Brand emblem + live Node status capsule */}
      <div className="flex items-center gap-2.5">
        <div
          data-tauri-drag-region
          className="flex items-center gap-2 pr-1 text-[13.5px] font-semibold tracking-tight text-[var(--ink-primary)]"
        >
          <img
            src={tailcableMark}
            alt="TailCable"
            draggable={false}
            data-tauri-drag-region
            className="h-[24px] w-[24px] shrink-0 drop-shadow-[0_2px_6px_rgba(0,0,0,0.4)]"
          />
          <span data-tauri-drag-region>TailCable</span>
        </div>

        <button
          type="button"
          data-testid="node-status-capsule"
          disabled={startingNode || busyAction === "stop"}
          onClick={handleStatusCapsuleClick}
          title={
            needsLogin
              ? t("topbar.openLogin")
              : daemonRunning
                ? t("topbar.stopNode")
                : t("topbar.startNode")
          }
          className="glass-pill group flex cursor-pointer items-center gap-2 rounded-full px-3 py-1.5 text-[12px] font-medium transition-all duration-150 disabled:cursor-wait disabled:opacity-70"
        >
          {startingNode ? (
            <>
              <span className="h-2 w-2 animate-pulse rounded-full bg-sky-400 shadow-[0_0_8px_rgba(56,189,248,0.9)]" />
              <span className="text-[var(--ink-primary)]">{t("topbar.starting")}</span>
            </>
          ) : daemonOnline ? (
            <>
              <span className="h-2 w-2 rounded-full bg-emerald-400 shadow-[0_0_8px_rgba(52,211,153,0.9)]" />
              <span className="text-[var(--ink-primary)]">
                {t("topbar.online")}
                {selfIp ? ` · ${selfIp}` : ""}
              </span>
              <Power className="ml-0.5 h-3 w-3 text-[var(--ink-muted)] transition-colors group-hover:text-rose-400" />
            </>
          ) : needsLogin ? (
            <>
              <span className="h-2 w-2 animate-pulse rounded-full bg-amber-400 shadow-[0_0_8px_rgba(251,191,36,0.9)]" />
              <span className="text-amber-300 dark:text-amber-300">
                {t("topbar.needsLogin")} · {t("topbar.openLogin")}
              </span>
              <ExternalLink className="h-3 w-3 text-amber-300" />
            </>
          ) : (
            <>
              <span className="h-2 w-2 rounded-full bg-slate-400/70" />
              <span className="text-[var(--ink-secondary)]">
                {t("topbar.offline")} · {t("topbar.startNode")}
              </span>
            </>
          )}
        </button>
      </div>

      {/* Center: Floating peer switcher + 1-click nearby LAN discovery pills */}
      <div
        data-tauri-drag-region
        className="flex min-w-0 flex-1 items-center justify-center gap-2 px-3"
      >
        {hasAnyTopPeers ? (
          <div
            data-testid="peer-pill-bar"
            className="glass-pill flex max-w-full items-center gap-1 overflow-x-auto rounded-full p-1"
          >
            {peers.map((peer) => {
              const active = peer.hostname === selectedPeerHostname;
              const link = describeTunnelLink(peer.link_path, peer.rtt_ms);
              return (
                <button
                  key={peer.node_id || peer.hostname}
                  type="button"
                  data-testid={`peer-pill-${peer.hostname}`}
                  onClick={() =>
                    setSelectedPeerHostname(
                      active && !peer.online ? null : peer.hostname,
                    )
                  }
                  className={`flex shrink-0 cursor-pointer items-center gap-1.5 rounded-full px-3 py-1 text-[12px] font-medium transition-all duration-150 ${
                    active
                      ? peer.online
                        ? "bg-sky-500/20 text-[var(--ink-primary)] ring-1 ring-sky-400/45 shadow-[0_0_16px_-4px_rgba(56,189,248,0.5)]"
                        : "bg-white/10 text-[var(--ink-secondary)] ring-1 ring-white/20"
                      : peer.online
                        ? "text-[var(--ink-secondary)] hover:bg-white/5 hover:text-[var(--ink-primary)]"
                        : "text-[var(--ink-muted)] opacity-75 hover:bg-white/5 hover:opacity-100"
                  }`}
                >
                  <span
                    className={`h-1.5 w-1.5 rounded-full ${
                      !peer.online
                        ? "bg-slate-400/45"
                        : link.kind === "derp"
                          ? "bg-amber-400 shadow-[0_0_6px_rgba(251,191,36,0.85)]"
                          : "bg-emerald-400 shadow-[0_0_6px_rgba(52,211,153,0.9)]"
                    }`}
                  />
                  <span className="max-w-[140px] truncate">{peer.hostname}</span>
                  {peer.online ? (
                    link.rttText && (
                      <span className="text-[10.5px] font-normal text-[var(--ink-muted)]">
                        {link.rttText}
                      </span>
                    )
                  ) : (
                    <span className="rounded-full bg-white/[0.06] px-1.5 py-[0.5px] text-[10px] font-normal text-[var(--ink-muted)]">
                      {t("topbar.peerOfflineTag")}
                    </span>
                  )}
                </button>
              );
            })}

            {/* Nearby unpaired LAN computers: 1-click AirDrop-style pair directly from top bar! */}
            {unpairedNearby.map((lanPeer) => {
              const target = `${lanPeer.lan_ip}:${lanPeer.pair_port}`;
              const waiting = pendingOutboundHost === lanPeer.hostname;
              return (
                <button
                  key={`nearby-${lanPeer.node_id}`}
                  type="button"
                  data-testid={`topbar-lan-pair-${lanPeer.node_id}`}
                  disabled={waiting}
                  onClick={() => void requestLanPair(target, lanPeer.hostname)}
                  className="flex shrink-0 cursor-pointer items-center gap-1.5 rounded-full bg-sky-500/14 px-2.5 py-1 text-[11.5px] font-medium text-sky-200 ring-1 ring-sky-400/30 transition-all hover:bg-sky-500/24 disabled:opacity-60"
                >
                  <Wifi className="h-3 w-3 text-sky-300" />
                  <span className="max-w-[120px] truncate">{lanPeer.hostname}</span>
                  <span className="rounded-full bg-sky-400/25 px-1.5 py-0.5 text-[10px] text-sky-100">
                    {waiting ? "..." : t("lan.connectPair")}
                  </span>
                </button>
              );
            })}

            <button
              type="button"
              data-testid="open-lan-pair-btn"
              title={t("lan.pairButton")}
              onClick={() => setActiveDrawer(activeDrawer === "lan-pair" ? null : "lan-pair")}
              className="flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-full text-[var(--ink-muted)] transition-colors hover:bg-white/10 hover:text-[var(--ink-primary)]"
            >
              <Plus className="h-3.5 w-3.5" />
            </button>
          </div>
        ) : (
          <button
            type="button"
            data-testid="open-lan-pair-btn"
            onClick={() => setActiveDrawer(activeDrawer === "lan-pair" ? null : "lan-pair")}
            className="glass-pill flex cursor-pointer items-center gap-1.5 rounded-full px-3.5 py-1 text-[11.5px] font-medium text-[var(--ink-secondary)] transition-colors hover:text-[var(--ink-primary)]"
          >
            <Plus className="h-3.5 w-3.5 text-sky-300" />
            <span>{t("lan.pairButton")}</span>
          </button>
        )}
      </div>

      {/* Right: Minimal floating glass icon buttons */}
      <div className="flex items-center gap-2">
        <button
          type="button"
          data-testid="topbar-refresh-btn"
          aria-label={t("topbar.refresh")}
          title={t("topbar.refresh")}
          onClick={() => void Promise.all([refreshAll(), refreshDoctor()])}
          className="glass-pill flex h-8 w-8 cursor-pointer items-center justify-center rounded-full text-[var(--ink-secondary)] transition-colors hover:text-[var(--ink-primary)]"
        >
          <RefreshCw
            data-testid="topbar-refresh-icon"
            className={`h-3.5 w-3.5 ${refreshing ? "animate-spin text-sky-400" : ""}`}
          />
        </button>

        <button
          type="button"
          data-testid="open-doctor-btn"
          aria-label={t("topbar.doctor")}
          title={t("topbar.doctor")}
          onClick={() => {
            if (activeDrawer === "doctor") {
              setActiveDrawer(null);
            } else {
              setActiveDrawer("doctor");
              void refreshDoctor();
            }
          }}
          className={`glass-pill flex h-8 cursor-pointer items-center gap-1.5 rounded-full px-3 text-[12px] font-medium transition-all ${
            activeDrawer === "doctor"
              ? "ring-1 ring-sky-400/55 text-[var(--ink-primary)]"
              : "text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]"
          }`}
        >
          <LayoutGrid className="h-3.5 w-3.5" />
          <span className="hidden sm:inline">{t("topbar.doctor")}</span>
          {hasMissingRequiredDriver && (
            <span
              data-testid="matrix-driver-alert-dot"
              aria-hidden="true"
              className="h-1.5 w-1.5 rounded-full bg-amber-400 shadow-[0_0_6px_rgba(251,191,36,0.9)]"
            />
          )}
        </button>

        <button
          type="button"
          data-testid="open-settings-btn"
          aria-label={t("topbar.settings")}
          title={t("topbar.settings")}
          onClick={() => setActiveDrawer(activeDrawer === "settings" ? null : "settings")}
          className={`glass-pill flex h-8 w-8 cursor-pointer items-center justify-center rounded-full transition-all ${
            activeDrawer === "settings"
              ? "ring-1 ring-sky-400/55 text-[var(--ink-primary)]"
              : "text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]"
          }`}
        >
          <SlidersHorizontal className="h-3.5 w-3.5" />
        </button>

        {hostOs === "windows" && (
          <>
            <span
              aria-hidden="true"
              className="mx-0.5 h-4 w-px bg-[var(--glass-border)]"
            />
            <div className="flex items-center gap-1">
              <button
                type="button"
                data-testid="win-btn-minimize"
                aria-label={t("topbar.winMinimize")}
                title={t("topbar.winMinimize")}
                onClick={() => void minimizeWindow()}
                className="flex h-7 w-7 cursor-pointer items-center justify-center rounded-full text-[var(--ink-secondary)] transition-colors hover:bg-white/10 hover:text-[var(--ink-primary)]"
              >
                <Minus className="h-3.5 w-3.5" />
              </button>
              <button
                type="button"
                data-testid="win-btn-maximize"
                aria-label={
                  windowMaximized ? t("topbar.winRestore") : t("topbar.winMaximize")
                }
                title={
                  windowMaximized ? t("topbar.winRestore") : t("topbar.winMaximize")
                }
                onClick={() => void toggleMaximizeWindow()}
                className="flex h-7 w-7 cursor-pointer items-center justify-center rounded-full text-[var(--ink-secondary)] transition-colors hover:bg-white/10 hover:text-[var(--ink-primary)]"
              >
                {windowMaximized ? (
                  <Minimize2 className="h-3.5 w-3.5" />
                ) : (
                  <Maximize2 className="h-3.5 w-3.5" />
                )}
              </button>
              <button
                type="button"
                data-testid="win-btn-close"
                aria-label={t("topbar.winClose")}
                title={t("topbar.winClose")}
                onClick={() => void closeWindow()}
                className="flex h-7 w-7 cursor-pointer items-center justify-center rounded-full text-[var(--ink-secondary)] transition-colors hover:bg-rose-500/85 hover:text-white"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
          </>
        )}
      </div>
    </header>
  );
}
