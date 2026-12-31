import { Check, Laptop, Loader2, ShieldCheck, X } from "lucide-react";
import { useTailCable } from "../lib/store";

function formatSpacedCode(code: string): string {
  const digits = code.replace(/\s+/g, "");
  if (digits.length === 6) {
    return `${digits.slice(0, 3)} ${digits.slice(3)}`;
  }
  return code;
}

/**
 * Apple AirDrop / Xiaomi HyperConnect-style floating Liquid Glass card sliding
 * down cleanly when another computer on the LAN requests 1-click pairing.
 */
export function LanIncomingCard() {
  const {
    t,
    pendingLanRequests,
    outgoingLanPair,
    pendingOutboundHost,
    approveLanPair,
    rejectLanPair,
    busyAction,
  } = useTailCable();

  if (pendingLanRequests.length === 0 && !pendingOutboundHost) return null;

  return (
    <div
      data-testid="lan-incoming-stack"
      className="relative z-30 mx-auto mt-1.5 flex w-full max-w-[560px] flex-col gap-2 px-4"
    >
      {pendingOutboundHost && (
        <div
          data-testid="lan-outbound-banner"
          className="glass-modal animate-slide-down flex items-center justify-between gap-3 rounded-full px-4 py-2 text-[12.5px] text-sky-200 ring-1 ring-sky-400/35"
        >
          <div className="flex items-center gap-2.5">
            <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-sky-300" />
            <span>
              {t("lan.waitingConfirm", {
                host: outgoingLanPair?.remote_hostname || pendingOutboundHost,
              })}
            </span>
          </div>
          {outgoingLanPair?.confirm_code && (
            <span className="flex items-center gap-1.5 text-[11.5px] text-[var(--ink-secondary)]">
              <span>{t("lan.waitingCode")}</span>
              <span className="rounded-full bg-white/10 px-2 py-0.5 font-mono text-[12px] font-semibold tracking-wider text-sky-100">
                {formatSpacedCode(outgoingLanPair.confirm_code)}
              </span>
            </span>
          )}
        </div>
      )}

      {pendingLanRequests.map((req) => {
        const busy =
          busyAction === `lan-approve:${req.request_id}` ||
          busyAction === `lan-reject:${req.request_id}`;
        return (
          <div
            key={req.request_id}
            data-testid={`lan-incoming-${req.request_id}`}
            className="glass-modal animate-slide-down flex flex-wrap items-center justify-between gap-3 rounded-[20px] px-4 py-3 ring-1 ring-sky-400/35 shadow-[0_14px_40px_-10px_rgba(56,189,248,0.35)]"
          >
            <div className="flex min-w-0 items-center gap-3">
              <div className="flex h-10 w-10 shrink-0 items-center justify-center rounded-2xl bg-sky-500/18 text-sky-300 ring-1 ring-sky-400/30">
                <Laptop className="h-5 w-5" />
              </div>
              <div className="min-w-0">
                <div className="truncate text-[13px] font-semibold text-[var(--ink-primary)]">
                  {t("lan.incomingTitle", {
                    host: req.hostname,
                    ip: req.remote_ip,
                  })}
                </div>
                {req.confirm_code && (
                  <div className="mt-0.5 flex items-center gap-1.5 text-[11.5px] text-[var(--ink-secondary)]">
                    <ShieldCheck className="h-3.5 w-3.5 text-emerald-400" />
                    <span>{t("lan.incomingCodeLabel")}:</span>
                    <span className="rounded-md bg-white/10 px-1.5 py-0.5 font-mono text-[12px] font-semibold tracking-wider text-sky-200">
                      {formatSpacedCode(req.confirm_code)}
                    </span>
                  </div>
                )}
              </div>
            </div>

            <div className="flex shrink-0 items-center gap-2">
              <button
                type="button"
                data-testid={`lan-reject-${req.request_id}`}
                disabled={busy}
                onClick={() => void rejectLanPair(req.request_id, req.hostname)}
                className="flex cursor-pointer items-center gap-1 rounded-full bg-white/[0.08] px-3 py-1.5 text-[12px] font-medium text-[var(--ink-secondary)] ring-1 ring-[var(--glass-border)] transition-colors hover:bg-rose-500/20 hover:text-rose-200 disabled:opacity-50"
              >
                <X className="h-3.5 w-3.5" />
                <span>{t("lan.incomingReject")}</span>
              </button>
              <button
                type="button"
                data-testid={`lan-approve-${req.request_id}`}
                disabled={busy}
                onClick={() => void approveLanPair(req.request_id, req.hostname)}
                className="flex cursor-pointer items-center gap-1 rounded-full bg-emerald-500/90 px-3.5 py-1.5 text-[12px] font-semibold text-slate-950 transition-all hover:bg-emerald-400 disabled:opacity-50"
              >
                <Check className="h-3.5 w-3.5" />
                <span>{t("lan.incomingApprove")}</span>
              </button>
            </div>
          </div>
        );
      })}
    </div>
  );
}
