import { Copy, ExternalLink } from "lucide-react";
import { DoctorDrawer } from "./components/DoctorDrawer";
import { FloatingTopBar } from "./components/FloatingTopBar";
import { LanIncomingCard } from "./components/LanIncomingCard";
import { LanPairModal } from "./components/LanPairModal";
import { SettingsDrawer } from "./components/SettingsDrawer";
import { SpatialCanvas } from "./components/SpatialCanvas";
import { TailCableProvider, useTailCable } from "./lib/store";
import type { TailCableBridge } from "./lib/bridge";

function TailCableShell() {
  const { t, hostOs, config, loginUrl, openLoginUrl, copyText, toasts } = useTailCable();

  return (
    <div
      data-testid="tailcable-shell"
      className={`spatial-atmosphere relative flex h-screen w-screen flex-col overflow-hidden text-[var(--ink-primary)] ${
        hostOs === "windows" ? "ring-1 ring-inset ring-[var(--glass-border)]" : ""
      }`}
    >
      {/* Subtle precision spatial dot-grid layer */}
      <div className="spatial-dot-grid pointer-events-none absolute inset-0 z-0" />

      {/* Whisper-quiet macOS overlay top bar (NO sidebar!) */}
      <FloatingTopBar />

      {/* Apple AirDrop-style incoming LAN pairing confirmation card */}
      <LanIncomingCard />

      {/* Interactive Tailscale / Headscale browser auth banner when auth_url is present (incl. hybrid mode!) */}
      {loginUrl && config.transportMode !== "lan" && (
        <div
          data-testid="auth-url-banner"
          className="relative z-20 mx-auto mt-1 flex max-w-[780px] items-center gap-3 rounded-full bg-amber-500/16 px-4 py-1.5 text-[12px] text-amber-200 ring-1 ring-amber-400/40 backdrop-blur-xl"
        >
          <span className="truncate">{t("auth.bannerTitle")}</span>
          <button
            type="button"
            data-testid="open-login-url-btn"
            onClick={() => void openLoginUrl(loginUrl)}
            className="flex shrink-0 cursor-pointer items-center gap-1 rounded-full bg-amber-400 px-3 py-1 text-[11.5px] font-semibold text-slate-950 hover:bg-amber-300"
          >
            <span>{t("auth.bannerAction")}</span>
            <ExternalLink className="h-3 w-3" />
          </button>
          <button
            type="button"
            onClick={() => void copyText(loginUrl)}
            className="flex shrink-0 cursor-pointer items-center gap-1 rounded-full bg-white/10 px-2.5 py-1 text-[11.5px] text-amber-100 hover:bg-white/20"
          >
            <Copy className="h-3 w-3" />
            <span>{t("auth.bannerCopy")}</span>
          </button>
        </div>
      )}

      {/* Centerpiece: Spatial Hardware Tree & Bidirectional Drag-and-Drop Stage */}
      <SpatialCanvas />

      {/* Frosted Liquid Glass floating modals */}
      <DoctorDrawer />
      <SettingsDrawer />
      <LanPairModal />

      {/* Minimal floating glass toasts */}
      {toasts.length > 0 && (
        <div
          aria-live="polite"
          className="pointer-events-none fixed bottom-5 left-1/2 z-50 flex -translate-x-1/2 flex-col items-center gap-2"
        >
          {toasts.map((toast) => {
            const toneClass =
              toast.tone === "success"
                ? "bg-emerald-950/85 text-emerald-200 ring-emerald-400/45"
                : toast.tone === "warning"
                  ? "bg-amber-950/85 text-amber-200 ring-amber-400/45"
                  : toast.tone === "danger"
                    ? "bg-rose-950/85 text-rose-200 ring-rose-400/45"
                    : "bg-slate-950/85 text-sky-100 ring-sky-400/35";
            return (
              <div
                key={toast.id}
                data-testid="floating-toast"
                className={`animate-popover-in rounded-full px-4 py-2 text-[12.5px] font-medium shadow-2xl ring-1 backdrop-blur-2xl ${toneClass}`}
              >
                {toast.text}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

export interface AppProps {
  bridge?: TailCableBridge;
  pollIntervalMs?: number;
  autoStart?: boolean;
}

export function App({ bridge, pollIntervalMs, autoStart }: AppProps) {
  return (
    <TailCableProvider bridge={bridge} pollIntervalMs={pollIntervalMs} autoStart={autoStart}>
      <TailCableShell />
    </TailCableProvider>
  );
}

export default App;
