import { useEffect, useState } from "react";
import { ChevronRight, Eye, EyeOff, RefreshCw, RotateCcw, Unlink, X } from "lucide-react";
import { useTailCable } from "../lib/store";
import type { Locale, ThemePreference, TransportMode } from "../lib/types";
import { SwitchPill } from "./SwitchPill";

export function SettingsDrawer() {
  const {
    t,
    locale,
    setLocale,
    theme,
    setTheme,
    activeDrawer,
    setActiveDrawer,
    autoStart,
    setAutoStart,
    config,
    updateConfig,
    configDirtyWhileRunning,
    restartNode,
    resetPreferences,
    resolvedBinary,
    busyAction,
    peers,
    pairedLanPeers: storedLanPeers,
    unpairLanPeer,
  } = useTailCable();

  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [showAuthKey, setShowAuthKey] = useState(false);

  useEffect(() => {
    if (activeDrawer !== "settings") return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setActiveDrawer(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [activeDrawer, setActiveDrawer]);

  if (activeDrawer !== "settings") return null;

  const modeOptions: { value: TransportMode; label: string }[] = [
    { value: "lan", label: t("settings.modeLan") },
    { value: "hybrid", label: t("settings.modeHybrid") },
    { value: "tailscale", label: t("settings.modeTailscale") },
  ];

  const modeHint =
    config.transportMode === "lan"
      ? t("settings.modeLanHint")
      : config.transportMode === "tailscale"
        ? t("settings.modeTailscaleHint")
        : t("settings.modeHybridHint");

  const themeOptions: { value: ThemePreference; label: string }[] = [
    { value: "system", label: t("settings.themeAutoShort") },
    { value: "light", label: t("settings.themeLightShort") },
    { value: "dark", label: t("settings.themeDarkShort") },
  ];

  const localeOptions: { value: Locale; label: string }[] = [
    { value: "zh-CN", label: t("settings.langZhShort") },
    { value: "en-US", label: t("settings.langEnShort") },
  ];

  const pairedLanList = (() => {
    const map = new Map<string, { node_id: string; hostname: string; ip: string }>();
    for (const p of storedLanPeers) {
      map.set(p.node_id, { node_id: p.node_id, hostname: p.hostname, ip: p.last_ip });
    }
    for (const p of peers) {
      if (p.tags?.includes("lan:paired") || (p.link_path && "lan_direct" in p.link_path)) {
        if (!map.has(p.node_id)) {
          map.set(p.node_id, {
            node_id: p.node_id,
            hostname: p.hostname,
            ip: p.tailnet_ips[0] ?? p.node_id,
          });
        }
      }
    }
    return Array.from(map.values());
  })();

  return (
    <div
      className="fixed inset-0 z-40 flex items-center justify-center bg-[var(--drawer-backdrop)] p-6 backdrop-blur-[6px] sm:p-8"
      onClick={() => setActiveDrawer(null)}
    >
      <div
        data-testid="settings-drawer"
        role="dialog"
        aria-label={t("settings.title")}
        onClick={(e) => e.stopPropagation()}
        className="glass-modal animate-modal-in flex max-h-[calc(100vh-72px)] w-full max-w-[492px] flex-col overflow-hidden rounded-[24px]"
      >
        {/* Pinned Header */}
        <div className="shrink-0 flex items-center justify-between px-6 pb-3 pt-5">
          <div>
            <h2 className="text-[16px] font-semibold tracking-tight text-[var(--ink-primary)]">
              {t("settings.title")}
            </h2>
            <p className="mt-0.5 text-[12px] text-[var(--ink-muted)]">{t("settings.subtitle")}</p>
          </div>
          <button
            type="button"
            aria-label={t("popover.close")}
            onClick={() => setActiveDrawer(null)}
            className="flex h-8 w-8 cursor-pointer items-center justify-center rounded-full text-[var(--ink-muted)] transition-colors hover:bg-white/10 hover:text-[var(--ink-primary)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Scrollable Body */}
        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-6 pb-6 pt-1">
          {configDirtyWhileRunning && (
            <div className="flex items-center justify-between gap-3 rounded-2xl bg-amber-500/14 px-3.5 py-2.5 text-[12px] text-amber-200 ring-1 ring-amber-400/30">
              <span>{t("settings.restartBanner")}</span>
              <button
                type="button"
                disabled={busyAction === "restart"}
                onClick={() => void restartNode()}
                className="flex shrink-0 cursor-pointer items-center gap-1.5 rounded-full bg-amber-400 px-3 py-1 text-[11.5px] font-semibold text-slate-950 hover:bg-amber-300"
              >
                <RefreshCw
                  className={`h-3 w-3 ${busyAction === "restart" ? "animate-spin" : ""}`}
                />
                <span>{t("settings.restartNow")}</span>
              </button>
            </div>
          )}

          {/* 1. Connection Mode */}
          <div className="space-y-2">
            <div className="text-[12.5px] font-medium text-[var(--ink-primary)]">
              {t("settings.transportMode")}
            </div>
            <div className="grid grid-cols-3 gap-1 rounded-2xl bg-black/20 p-1 ring-1 ring-[var(--glass-border)]">
              {modeOptions.map((opt) => (
                <button
                  key={opt.value}
                  type="button"
                  data-testid={`transport-mode-${opt.value}`}
                  onClick={() => updateConfig("transportMode", opt.value)}
                  className={`cursor-pointer rounded-xl py-1.5 text-[12px] font-medium transition-all ${
                    config.transportMode === opt.value
                      ? "bg-sky-500/25 text-[var(--ink-primary)] ring-1 ring-sky-400/45 shadow-sm"
                      : "text-[var(--ink-muted)] hover:text-[var(--ink-primary)]"
                  }`}
                >
                  {opt.label}
                </button>
              ))}
            </div>
            <p className="text-[11.5px] text-[var(--ink-muted)]">{modeHint}</p>
          </div>

          {/* 2. Hostname */}
          <div className="space-y-1.5">
            <label
              htmlFor="setting-hostname"
              className="block text-[12.5px] font-medium text-[var(--ink-primary)]"
            >
              {t("settings.hostname")}
            </label>
            <input
              id="setting-hostname"
              type="text"
              value={config.hostname}
              onChange={(e) => updateConfig("hostname", e.target.value)}
              placeholder={t("settings.hostnamePlaceholder")}
              className="glass-input w-full rounded-xl px-3.5 py-2 text-[12.5px]"
            />
          </div>

          {/* 3. Appearance & Language (single compact row with two segmented pills) */}
          <div className="space-y-2">
            <div className="text-[12.5px] font-medium text-[var(--ink-primary)]">
              {t("settings.appearanceAndLang")}
            </div>
            <div className="flex flex-wrap items-center justify-between gap-2.5">
              <div className="flex rounded-xl bg-black/20 p-0.5 ring-1 ring-[var(--glass-border)]">
                {themeOptions.map((opt) => (
                  <button
                    key={opt.value}
                    type="button"
                    data-testid={`theme-${opt.value}`}
                    onClick={() => setTheme(opt.value)}
                    className={`cursor-pointer rounded-lg px-3 py-1 text-[11.5px] font-medium transition-all ${
                      theme === opt.value
                        ? "bg-white/[0.14] text-[var(--ink-primary)] ring-1 ring-white/15"
                        : "text-[var(--ink-muted)] hover:text-[var(--ink-primary)]"
                    }`}
                  >
                    {opt.label}
                  </button>
                ))}
              </div>

              <div className="flex rounded-xl bg-black/20 p-0.5 ring-1 ring-[var(--glass-border)]">
                {localeOptions.map((opt) => (
                  <button
                    key={opt.value}
                    type="button"
                    data-testid={`locale-${opt.value}`}
                    onClick={() => setLocale(opt.value)}
                    className={`cursor-pointer rounded-lg px-3 py-1 text-[11.5px] font-medium transition-all ${
                      locale === opt.value
                        ? "bg-white/[0.14] text-[var(--ink-primary)] ring-1 ring-white/15"
                        : "text-[var(--ink-muted)] hover:text-[var(--ink-primary)]"
                    }`}
                  >
                    {opt.label}
                  </button>
                ))}
              </div>
            </div>
          </div>

          {/* 4. Paired LAN Devices (only shown when paired LAN peers exist) */}
          {pairedLanList.length > 0 && (
            <div className="space-y-1.5 border-t border-[var(--glass-border)] pt-3.5">
              <div className="text-[12px] font-medium text-[var(--ink-secondary)]">
                {t("settings.pairedLanTitle")}
              </div>
              <div className="divide-y divide-[var(--glass-border)]">
                {pairedLanList.map((peer) => (
                  <div
                    key={peer.node_id}
                    data-testid={`paired-lan-row-${peer.node_id}`}
                    className="flex items-center justify-between gap-2 py-2"
                  >
                    <div className="min-w-0">
                      <div className="truncate text-[12.5px] font-medium text-[var(--ink-primary)]">
                        {peer.hostname}
                      </div>
                      <div className="font-mono text-[11px] text-[var(--ink-muted)]">
                        {peer.ip}
                      </div>
                    </div>
                    <button
                      type="button"
                      data-testid={`unpair-lan-${peer.node_id}`}
                      onClick={() => void unpairLanPeer(peer.node_id, peer.hostname)}
                      className="flex shrink-0 cursor-pointer items-center gap-1 rounded-full bg-white/[0.08] px-2.5 py-1 text-[11px] font-medium text-[var(--ink-secondary)] transition-colors hover:bg-rose-500/20 hover:text-rose-200"
                    >
                      <Unlink className="h-3 w-3" />
                      <span>{t("settings.unpair")}</span>
                    </button>
                  </div>
                ))}
              </div>
            </div>
          )}

          {/* 5. Collapsible Advanced Settings Disclosure (default collapsed!) */}
          <div className="border-t border-[var(--glass-border)] pt-3">
            <button
              type="button"
              data-testid="toggle-advanced-settings"
              aria-expanded={advancedOpen}
              onClick={() => setAdvancedOpen((v) => !v)}
              className="flex w-full cursor-pointer items-center justify-between py-1 text-[12.5px] font-medium text-[var(--ink-secondary)] transition-colors hover:text-[var(--ink-primary)]"
            >
              <span className="flex items-center gap-1.5">
                <ChevronRight
                  className={`h-3.5 w-3.5 transition-transform duration-150 ${
                    advancedOpen ? "rotate-90 text-sky-400" : ""
                  }`}
                />
                <span>{t("settings.advancedToggle")}</span>
              </span>
              <span className="text-[11px] text-[var(--ink-muted)]">
                Headscale · AuthKey · CLI
              </span>
            </button>

            {advancedOpen && (
              <div
                data-testid="advanced-settings-panel"
                className="mt-3 space-y-4 divide-y divide-[var(--glass-border)]"
              >
                {/* Control Server + AuthKey */}
                <div className="space-y-3 pt-1">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[12px] font-medium text-[var(--ink-primary)]">
                      {t("settings.controlServer")}
                    </span>
                    <div className="flex rounded-xl bg-black/20 p-0.5 ring-1 ring-[var(--glass-border)]">
                      {(["tailscale", "headscale"] as const).map((mode) => (
                        <button
                          key={mode}
                          type="button"
                          data-testid={`control-mode-${mode}`}
                          onClick={() => updateConfig("controlMode", mode)}
                          className={`cursor-pointer rounded-lg px-2.5 py-1 text-[11px] font-medium transition-all ${
                            config.controlMode === mode
                              ? "bg-sky-500/25 text-[var(--ink-primary)] ring-1 ring-sky-400/45"
                              : "text-[var(--ink-muted)] hover:text-[var(--ink-primary)]"
                          }`}
                        >
                          {mode === "tailscale"
                            ? t("settings.tailscaleOfficial")
                            : t("settings.headscaleCustom")}
                        </button>
                      ))}
                    </div>
                  </div>

                  {config.controlMode === "headscale" && (
                    <div className="space-y-1">
                      <label
                        htmlFor="setting-control-url"
                        className="block text-[11.5px] text-[var(--ink-muted)]"
                      >
                        {t("settings.controlUrl")}
                      </label>
                      <input
                        id="setting-control-url"
                        type="url"
                        value={config.controlUrl}
                        onChange={(e) => updateConfig("controlUrl", e.target.value)}
                        placeholder={t("settings.controlUrlPlaceholder")}
                        className="glass-input w-full rounded-xl px-3 py-1.5 font-mono text-[12px]"
                      />
                    </div>
                  )}

                  <div className="space-y-1">
                    <label
                      htmlFor="setting-auth-key"
                      className="block text-[11.5px] text-[var(--ink-muted)]"
                    >
                      {t("settings.authKey")}
                    </label>
                    <div className="relative">
                      <input
                        id="setting-auth-key"
                        type={showAuthKey ? "text" : "password"}
                        autoComplete="off"
                        value={config.authKey}
                        onChange={(e) => updateConfig("authKey", e.target.value)}
                        placeholder={t("settings.authKeyPlaceholder")}
                        className="glass-input w-full rounded-xl py-1.5 pl-3 pr-9 font-mono text-[12px]"
                      />
                      <button
                        type="button"
                        aria-label="toggle auth key visibility"
                        onClick={() => setShowAuthKey((v) => !v)}
                        className="absolute right-2.5 top-1/2 -translate-y-1/2 cursor-pointer text-[var(--ink-muted)] hover:text-[var(--ink-primary)]"
                      >
                        {showAuthKey ? (
                          <EyeOff className="h-3.5 w-3.5" />
                        ) : (
                          <Eye className="h-3.5 w-3.5" />
                        )}
                      </button>
                    </div>
                    <p className="text-[11px] text-[var(--ink-muted)]">
                      {t("settings.authKeyHint")}
                    </p>
                  </div>
                </div>

                {/* Ports + Custom Pill Toggles */}
                <div className="space-y-3 pt-3.5">
                  <div className="grid grid-cols-2 gap-3">
                    <div className="space-y-1">
                      <label
                        htmlFor="setting-control-port"
                        className="block text-[11.5px] text-[var(--ink-muted)]"
                      >
                        {t("settings.controlPort")}
                      </label>
                      <input
                        id="setting-control-port"
                        type="text"
                        inputMode="numeric"
                        value={config.controlPort}
                        onChange={(e) => updateConfig("controlPort", e.target.value)}
                        className="glass-input w-full rounded-xl px-3 py-1.5 font-mono text-[12px]"
                      />
                    </div>
                    <div className="space-y-1">
                      <label
                        htmlFor="setting-data-port"
                        className="block text-[11.5px] text-[var(--ink-muted)]"
                      >
                        {t("settings.dataPort")}
                      </label>
                      <input
                        id="setting-data-port"
                        type="text"
                        inputMode="numeric"
                        value={config.dataPort}
                        onChange={(e) => updateConfig("dataPort", e.target.value)}
                        className="glass-input w-full rounded-xl px-3 py-1.5 font-mono text-[12px]"
                      />
                    </div>
                  </div>

                  <div className="flex items-center justify-between gap-3">
                    <div>
                      <div className="text-[12px] font-medium text-[var(--ink-primary)]">
                        {t("settings.autoStart")}
                      </div>
                      <div className="text-[11px] text-[var(--ink-muted)]">
                        {t("settings.autoStartHint")}
                      </div>
                    </div>
                    <SwitchPill
                      id="setting-auto-start"
                      checked={autoStart}
                      onChange={setAutoStart}
                      ariaLabel={t("settings.autoStart")}
                    />
                  </div>

                  <div className="flex items-center justify-between gap-3">
                    <div>
                      <div className="text-[12px] font-medium text-[var(--ink-primary)]">
                        {t("settings.ephemeral")}
                      </div>
                      <div className="text-[11px] text-[var(--ink-muted)]">
                        {t("settings.ephemeralHint")}
                      </div>
                    </div>
                    <SwitchPill
                      id="setting-ephemeral"
                      checked={config.ephemeral}
                      onChange={(next) => updateConfig("ephemeral", next)}
                      ariaLabel={t("settings.ephemeral")}
                    />
                  </div>

                  <div className="flex items-center justify-between gap-3">
                    <div>
                      <div className="text-[12px] font-medium text-[var(--ink-primary)]">
                        {t("settings.noVhci")}
                      </div>
                      <div className="text-[11px] text-[var(--ink-muted)]">
                        {t("settings.noVhciHint")}
                      </div>
                    </div>
                    <SwitchPill
                      id="setting-no-vhci"
                      checked={config.noVhci}
                      onChange={(next) => updateConfig("noVhci", next)}
                      ariaLabel={t("settings.noVhci")}
                    />
                  </div>
                </div>

                {/* CLI Path + IPC + Reset Defaults */}
                <div className="space-y-3 pt-3.5">
                  <div className="space-y-1">
                    <label
                      htmlFor="setting-cli-path"
                      className="block text-[11.5px] text-[var(--ink-muted)]"
                    >
                      {t("settings.cliPath")}
                    </label>
                    <input
                      id="setting-cli-path"
                      type="text"
                      value={config.cliPath}
                      onChange={(e) => updateConfig("cliPath", e.target.value)}
                      placeholder={t("settings.cliPathPlaceholder")}
                      className="glass-input w-full rounded-xl px-3 py-1.5 font-mono text-[12px]"
                    />
                    <div className="flex items-center gap-1.5 pt-0.5 text-[10.5px] text-[var(--ink-muted)]">
                      <span>{t("settings.resolvedBinary")}:</span>
                      <span className="truncate font-mono text-[var(--ink-secondary)] select-text">
                        {resolvedBinary ?? t("settings.notResolved")}
                      </span>
                    </div>
                  </div>

                  <div className="space-y-1">
                    <label
                      htmlFor="setting-ipc"
                      className="block text-[11.5px] text-[var(--ink-muted)]"
                    >
                      {t("settings.ipcEndpoint")}
                    </label>
                    <input
                      id="setting-ipc"
                      type="text"
                      value={config.ipcEndpoint}
                      onChange={(e) => updateConfig("ipcEndpoint", e.target.value)}
                      placeholder={t("settings.ipcPlaceholder")}
                      className="glass-input w-full rounded-xl px-3 py-1.5 font-mono text-[12px]"
                    />
                  </div>

                  <button
                    type="button"
                    data-testid="reset-defaults-btn"
                    onClick={resetPreferences}
                    className="glass-pill flex w-full cursor-pointer items-center justify-center gap-1.5 rounded-xl py-2 text-[12px] font-medium text-[var(--ink-secondary)] hover:text-[var(--ink-primary)]"
                  >
                    <RotateCcw className="h-3.5 w-3.5" />
                    <span>{t("settings.resetDefaults")}</span>
                  </button>
                </div>
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
