import { useEffect, useRef, useState } from "react";
import {
  AlertCircle,
  Check,
  CheckCircle2,
  Copy,
  Loader2,
  Play,
  RefreshCw,
  Sparkles,
  Square,
  Terminal,
  Wrench,
  X,
} from "lucide-react";
import { extractRemediationCommand, type ClassifiedDoctorReport } from "../lib/format";
import { localizeDoctorCheck, type I18nKey } from "../lib/i18n";
import { useTailCable } from "../lib/store";
import type { DoctorFixAction, DoctorFixPreview } from "../lib/types";

type DoctorTab = "host" | "client";

function checkToFixAction(name: string): DoctorFixAction | null {
  switch (name) {
    case "macos.client.microvm_runtime":
    case "macos.microvm_runtime":
      return "macos_install_vfkit";
    case "macos.client.microvm_image":
    case "macos.microvm_image":
      return "macos_build_microvm";
    case "windows.host.usbipd_win":
    case "windows.usbipd_win":
      return "windows_install_usbipd";
    case "linux.client.vhci_hcd":
    case "linux.vhci_hcd":
      return "linux_load_vhci";
    default:
      return null;
  }
}

function fixActionLabelKey(action: DoctorFixAction): I18nKey {
  switch (action) {
    case "macos_install_vfkit":
      return "doctor.fixActionInstallVfkit";
    case "macos_build_microvm":
      return "doctor.fixActionBuildMicrovm";
    case "windows_install_usbipd":
      return "doctor.fixActionInstallUsbipd";
    case "linux_load_vhci":
      return "doctor.fixActionLoadVhci";
  }
}

function prereqReasonKey(reason: string | null | undefined): I18nKey | null {
  switch (reason) {
    case "homebrew_missing":
      return "doctor.fixPrereqHomebrew";
    case "container_engine_missing":
      return "doctor.fixPrereqContainer";
    case "script_missing":
      return "doctor.fixPrereqScript";
    case "winget_missing":
      return "doctor.fixPrereqWinget";
    case "pkexec_missing":
      return "doctor.fixPrereqPkexec";
    default:
      return null;
  }
}

export function DoctorDrawer() {
  const {
    t,
    locale,
    hostOs,
    localDevices,
    activeDrawer,
    setActiveDrawer,
    doctorSummary,
    loadingDoctor,
    refreshDoctor,
    activeFixAction,
    fixLogs,
    lastFixExit,
    previewDoctorFix,
    runDoctorFix,
    cancelDoctorFix,
    clearFixSession,
    copyText,
  } = useTailCable();

  const [tab, setTab] = useState<DoctorTab>("host");
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [pendingConfirm, setPendingConfirm] = useState<DoctorFixPreview | null>(null);
  const [loadingPreviewFor, setLoadingPreviewFor] = useState<DoctorFixAction | null>(null);
  const [cachedPreviews, setCachedPreviews] = useState<
    Partial<Record<DoctorFixAction, DoctorFixPreview>>
  >({});
  const logBoxRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (activeDrawer !== "doctor") return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (pendingConfirm) setPendingConfirm(null);
        else setActiveDrawer(null);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [activeDrawer, pendingConfirm, setActiveDrawer]);

  // Auto-scroll live fix log console to newest line
  useEffect(() => {
    if (logBoxRef.current) {
      logBoxRef.current.scrollTop = logBoxRef.current.scrollHeight;
    }
  }, [fixLogs.length]);

  // Reset confirmation panel when closing the modal
  useEffect(() => {
    if (activeDrawer !== "doctor") {
      setPendingConfirm(null);
    }
  }, [activeDrawer]);

  if (activeDrawer !== "doctor") return null;

  const { hostChecks, clientChecks, hostStatus, clientStatus } = doctorSummary;
  const zh = locale === "zh-CN";

  const handleCopyText = async (id: string, text: string) => {
    await copyText(text);
    setCopiedId(id);
    window.setTimeout(() => {
      setCopiedId((cur) => (cur === id ? null : cur));
    }, 2000);
  };

  const handleCopyRealFixCommand = async (checkName: string, action: DoctorFixAction) => {
    let preview: DoctorFixPreview | null = cachedPreviews[action] ?? null;
    if (!preview) {
      preview = await previewDoctorFix(action);
      if (preview) {
        setCachedPreviews((prev) => ({ ...prev, [action]: preview! }));
      }
    }
    if (preview && preview.commandDisplay) {
      await handleCopyText(checkName, preview.commandDisplay);
    }
  };

  const handleOpenConfirm = async (action: DoctorFixAction) => {
    setLoadingPreviewFor(action);
    try {
      const preview = await previewDoctorFix(action);
      if (preview) {
        setCachedPreviews((prev) => ({ ...prev, [action]: preview }));
        setPendingConfirm(preview);
      }
    } finally {
      setLoadingPreviewFor(null);
    }
  };

  const handleConfirmRun = async () => {
    if (!pendingConfirm || !pendingConfirm.available) return;
    const action = pendingConfirm.action;
    setPendingConfirm(null);
    await runDoctorFix(action);
  };

  // Detect visible USB count from live list or IOKit summary for a crisp single-hero macOS message
  const iokitCheck = hostChecks.find(
    (c) => c.name === "macos.host.iokit_usb" || c.name === "macos.iokit_usb",
  );
  const countFromSummary = iokitCheck?.summary.match(/(\d+)\s+device/i)?.[1];
  const visibleUsbCount =
    localDevices.length > 0
      ? localDevices.length
      : countFromSummary
        ? Number(countFromSummary)
        : 0;

  // On macOS when there is only the single IOKit Host check and it is OK, avoid repeating
  // the exact same explanation in both a hero card and a redundant list row underneath.
  const isSingleMacosHostReady =
    hostOs === "macos" && hostStatus === "ok" && hostChecks.length <= 1;

  const renderHairlineRow = (check: ClassifiedDoctorReport) => {
    const localized = localizeDoctorCheck(check, locale);
    const fixAction = checkToFixAction(check.name);
    const fallbackCmd = extractRemediationCommand(check.remediation);
    const isBrokenRelativeScript = Boolean(fallbackCmd && fallbackCmd.startsWith("./scripts/"));
    const isOk = check.status === "ok";
    const isFail = check.status === "fail";
    const isOptional = check.effectiveOptional && !isOk;

    const pillClasses = isOk
      ? "bg-emerald-500/15 text-emerald-300 ring-emerald-400/25"
      : isOptional
        ? "bg-sky-500/14 text-sky-300 ring-sky-400/25"
        : isFail
          ? "bg-rose-500/16 text-rose-300 ring-rose-400/30"
          : "bg-amber-500/16 text-amber-300 ring-amber-400/30";

    const pillLabel = isOk
      ? t("doctor.statusOk")
      : isOptional
        ? t("doctor.statusOptional")
        : isFail
          ? t("doctor.statusFail")
          : t("doctor.statusWarn");

    const StatusIcon = isOk ? CheckCircle2 : isOptional ? Sparkles : AlertCircle;
    const iconColor = isOk
      ? "text-emerald-400"
      : isOptional
        ? "text-sky-300"
        : isFail
          ? "text-rose-400"
          : "text-amber-300";

    const isConfirmOpen = Boolean(fixAction && pendingConfirm?.action === fixAction);
    const isRunningThis = Boolean(fixAction && activeFixAction === fixAction);
    const actionLogs = fixAction ? fixLogs.filter((l) => l.action === fixAction) : [];
    const actionExit = fixAction && lastFixExit?.action === fixAction ? lastFixExit : null;
    const showConsole = Boolean(
      fixAction && (isRunningThis || actionLogs.length > 0 || actionExit !== null),
    );

    const prereqKey = isConfirmOpen ? prereqReasonKey(pendingConfirm?.unavailableReason) : null;

    return (
      <div
        key={check.name}
        data-testid={`doctor-item-${check.name}`}
        className="py-3.5 first:pt-1 last:pb-1"
      >
        <div className="flex items-start gap-3">
          <StatusIcon className={`mt-0.5 h-4 w-4 shrink-0 ${iconColor}`} />
          <div className="min-w-0 flex-1">
            <div className="flex items-center justify-between gap-2">
              <span className="text-[13px] font-medium text-[var(--ink-primary)]">
                {localized.title}
              </span>
              <span
                className={`shrink-0 rounded-full px-2 py-0.5 text-[10.5px] font-medium ring-1 ${pillClasses}`}
              >
                {pillLabel}
              </span>
            </div>
            <p className="mt-1 text-[12px] leading-relaxed text-[var(--ink-secondary)]">
              {localized.summary}
            </p>

            {/* Allowlisted Assisted Fix Action Bar (never shows broken relative ./scripts/...) */}
            {!isOk && fixAction && (
              <div className="mt-2.5 flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  data-testid={`fix-action-${check.name}`}
                  disabled={
                    Boolean(activeFixAction) || loadingPreviewFor === fixAction
                  }
                  onClick={() => void handleOpenConfirm(fixAction)}
                  className="flex cursor-pointer items-center gap-1.5 rounded-full bg-sky-500/85 px-3 py-1 text-[11.5px] font-semibold text-slate-950 transition-all hover:bg-sky-400 disabled:cursor-not-allowed disabled:opacity-50"
                >
                  {loadingPreviewFor === fixAction ? (
                    <Loader2 className="h-3 w-3 animate-spin" />
                  ) : (
                    <Wrench className="h-3 w-3" />
                  )}
                  <span>{t(fixActionLabelKey(fixAction))}</span>
                </button>

                <button
                  type="button"
                  data-testid={`copy-fix-${check.name}`}
                  onClick={() => void handleCopyRealFixCommand(check.name, fixAction)}
                  className="flex cursor-pointer items-center gap-1 rounded-full bg-white/[0.08] px-2.5 py-1 text-[11px] font-medium text-[var(--ink-secondary)] ring-1 ring-[var(--glass-border)] transition-colors hover:bg-white/15 hover:text-[var(--ink-primary)]"
                >
                  {copiedId === check.name ? (
                    <>
                      <Check className="h-3 w-3 text-emerald-300" />
                      <span>{t("doctor.copied")}</span>
                    </>
                  ) : (
                    <>
                      <Copy className="h-3 w-3" />
                      <span>{t("doctor.copyRealCmd")}</span>
                    </>
                  )}
                </button>
              </div>
            )}

            {/* Non-allowlisted check remediation fallback (only when not a broken relative script) */}
            {!isOk && !fixAction && fallbackCmd && !isBrokenRelativeScript && (
              <div className="mt-2.5 flex items-center justify-between gap-2 rounded-xl bg-black/20 px-3 py-1.5 ring-1 ring-white/[0.08]">
                <code className="min-w-0 flex-1 truncate font-mono text-[11.5px] text-sky-200 select-text">
                  {fallbackCmd}
                </code>
                <button
                  type="button"
                  data-testid={`copy-fix-${check.name}`}
                  onClick={() => void handleCopyText(check.name, fallbackCmd)}
                  className="flex shrink-0 cursor-pointer items-center gap-1 rounded-full bg-white/10 px-2.5 py-1 text-[11px] font-medium text-[var(--ink-primary)] transition-colors hover:bg-white/20"
                >
                  {copiedId === check.name ? (
                    <>
                      <Check className="h-3 w-3 text-emerald-300" />
                      <span>{t("doctor.copied")}</span>
                    </>
                  ) : (
                    <>
                      <Copy className="h-3 w-3" />
                      <span>{t("doctor.copyCmd")}</span>
                    </>
                  )}
                </button>
              </div>
            )}

            {/* Explicit Confirmation Card */}
            {isConfirmOpen && pendingConfirm && (
              <div
                data-testid="doctor-fix-confirm"
                className="mt-3 space-y-2.5 rounded-2xl bg-white/[0.05] p-3.5 ring-1 ring-sky-400/30"
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[12px] font-semibold text-[var(--ink-primary)]">
                    {t("doctor.fixConfirmTitle")}
                  </span>
                </div>

                {pendingConfirm.commandDisplay && (
                  <div className="space-y-1">
                    <div className="text-[11px] text-[var(--ink-muted)]">
                      {t("doctor.fixCommandLabel")}
                    </div>
                    <div className="rounded-xl bg-black/30 px-3 py-2 font-mono text-[11px] break-all text-sky-200 ring-1 ring-white/10 select-text">
                      {pendingConfirm.commandDisplay}
                    </div>
                  </div>
                )}

                {pendingConfirm.targetDir && (
                  <div className="flex items-center gap-1.5 text-[11px] text-[var(--ink-muted)]">
                    <span>{t("doctor.fixTargetDirLabel")}:</span>
                    <span className="truncate font-mono text-[var(--ink-secondary)] select-text">
                      {pendingConfirm.targetDir}
                    </span>
                  </div>
                )}

                {!pendingConfirm.available && (
                  <div
                    data-testid="doctor-fix-prereq-warning"
                    className="flex items-start gap-2 rounded-xl bg-amber-500/14 px-3 py-2 text-[11.5px] leading-relaxed text-amber-200 ring-1 ring-amber-400/30"
                  >
                    <AlertCircle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-300" />
                    <span>
                      {prereqKey
                        ? t(prereqKey)
                        : pendingConfirm.unavailableReason || t("doctor.fixFailed")}
                    </span>
                  </div>
                )}

                <div className="flex items-center justify-end gap-2 pt-0.5">
                  <button
                    type="button"
                    data-testid="doctor-fix-cancel-confirm"
                    onClick={() => setPendingConfirm(null)}
                    className="cursor-pointer rounded-full bg-white/[0.08] px-3 py-1 text-[11.5px] font-medium text-[var(--ink-secondary)] transition-colors hover:bg-white/15 hover:text-[var(--ink-primary)]"
                  >
                    {t("doctor.fixCancel")}
                  </button>
                  <button
                    type="button"
                    data-testid="doctor-fix-confirm-run"
                    disabled={!pendingConfirm.available || Boolean(activeFixAction)}
                    onClick={() => void handleConfirmRun()}
                    className="flex cursor-pointer items-center gap-1 rounded-full bg-emerald-500/90 px-3.5 py-1 text-[11.5px] font-semibold text-slate-950 transition-all hover:bg-emerald-400 disabled:cursor-not-allowed disabled:opacity-45"
                  >
                    <Play className="h-3 w-3" />
                    <span>{t("doctor.fixConfirmRun")}</span>
                  </button>
                </div>
              </div>
            )}

            {/* Compact Live Log Console */}
            {showConsole && (
              <div
                data-testid="doctor-fix-console"
                className="mt-3 overflow-hidden rounded-2xl bg-black/35 ring-1 ring-white/12"
              >
                <div className="flex items-center justify-between border-b border-white/[0.08] px-3 py-1.5 text-[11px]">
                  <div className="flex items-center gap-1.5 text-[var(--ink-secondary)]">
                    {isRunningThis ? (
                      <>
                        <Loader2 className="h-3 w-3 animate-spin text-sky-400" />
                        <span>{t("doctor.fixRunning")}</span>
                      </>
                    ) : actionExit?.success ? (
                      <>
                        <CheckCircle2 className="h-3 w-3 text-emerald-400" />
                        <span className="text-emerald-300">{t("doctor.fixCompleted")}</span>
                      </>
                    ) : (
                      <>
                        <Terminal className="h-3 w-3 text-amber-300" />
                        <span className="text-amber-200">{t("doctor.fixFailed")}</span>
                      </>
                    )}
                  </div>
                  {isRunningThis ? (
                    <button
                      type="button"
                      data-testid="doctor-fix-stop"
                      onClick={() => void cancelDoctorFix()}
                      className="flex cursor-pointer items-center gap-1 rounded-full bg-rose-500/20 px-2 py-0.5 text-[10.5px] font-medium text-rose-200 ring-1 ring-rose-400/35 hover:bg-rose-500/30"
                    >
                      <Square className="h-2.5 w-2.5 fill-current" />
                      <span>{t("doctor.fixStop")}</span>
                    </button>
                  ) : (
                    <button
                      type="button"
                      aria-label={t("popover.close")}
                      onClick={clearFixSession}
                      className="cursor-pointer text-[var(--ink-muted)] hover:text-[var(--ink-primary)]"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  )}
                </div>
                <div
                  ref={logBoxRef}
                  className="max-h-[152px] overflow-y-auto px-3 py-2 font-mono text-[10.5px] leading-relaxed select-text"
                >
                  {actionLogs.length === 0 ? (
                    <div className="text-[var(--ink-muted)]">...</div>
                  ) : (
                    actionLogs.map((entry, idx) => (
                      <div
                        key={idx}
                        className={
                          entry.stream === "stderr"
                            ? "whitespace-pre-wrap break-all text-amber-200/90"
                            : "whitespace-pre-wrap break-all text-slate-200/90"
                        }
                      >
                        {entry.line}
                      </div>
                    ))
                  )}
                </div>
              </div>
            )}
          </div>
        </div>
      </div>
    );
  };

  const hostDot =
    hostStatus === "ok"
      ? "bg-emerald-400"
      : hostStatus === "warn"
        ? "bg-amber-400"
        : "bg-rose-400";
  const clientDot =
    clientStatus === "ok"
      ? "bg-emerald-400"
      : clientStatus === "fastpath"
        ? "bg-sky-400"
        : clientStatus === "warn"
          ? "bg-amber-400"
          : "bg-rose-400";

  return (
    <div
      className="fixed inset-0 z-40 flex items-center justify-center bg-[var(--drawer-backdrop)] p-6 backdrop-blur-[6px] sm:p-8"
      onClick={() => setActiveDrawer(null)}
    >
      <div
        data-testid="doctor-drawer"
        role="dialog"
        aria-label={t("doctor.title")}
        onClick={(e) => e.stopPropagation()}
        className="glass-modal animate-modal-in flex max-h-[calc(100vh-72px)] w-full max-w-[500px] flex-col overflow-hidden rounded-[24px]"
      >
        {/* Pinned Modal Header */}
        <div
          data-testid="doctor-modal-header"
          className="shrink-0 flex items-center justify-between px-6 pb-3 pt-5"
        >
          <div>
            <h2 className="text-[16px] font-semibold tracking-tight text-[var(--ink-primary)]">
              {t("doctor.title")}
            </h2>
            <p className="mt-0.5 text-[12px] text-[var(--ink-muted)]">{t("doctor.subtitle")}</p>
          </div>
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              aria-label={t("doctor.recheck")}
              title={t("doctor.recheck")}
              onClick={() => void refreshDoctor()}
              className="flex h-8 w-8 cursor-pointer items-center justify-center rounded-full text-[var(--ink-muted)] transition-colors hover:bg-white/10 hover:text-[var(--ink-primary)]"
            >
              <RefreshCw
                className={`h-3.5 w-3.5 ${loadingDoctor ? "animate-spin text-sky-400" : ""}`}
              />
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

        {/* Pinned Segmented Role Switch */}
        <div className="shrink-0 px-6 pb-4">
          <div className="grid grid-cols-2 gap-1 rounded-2xl bg-black/20 p-1 ring-1 ring-[var(--glass-border)]">
            <button
              type="button"
              data-testid="doctor-tab-host"
              onClick={() => setTab("host")}
              className={`flex cursor-pointer items-center justify-center gap-2 rounded-xl py-2 text-[12.5px] font-medium transition-all ${
                tab === "host"
                  ? "bg-white/[0.12] text-[var(--ink-primary)] shadow-sm ring-1 ring-white/15"
                  : "text-[var(--ink-muted)] hover:text-[var(--ink-primary)]"
              }`}
            >
              <span className={`h-1.5 w-1.5 rounded-full ${hostDot}`} />
              <span>{zh ? "本机共享（给别人用）" : "Host Share (A → B)"}</span>
            </button>
            <button
              type="button"
              data-testid="doctor-tab-client"
              onClick={() => setTab("client")}
              className={`flex cursor-pointer items-center justify-center gap-2 rounded-xl py-2 text-[12.5px] font-medium transition-all ${
                tab === "client"
                  ? "bg-white/[0.12] text-[var(--ink-primary)] shadow-sm ring-1 ring-white/15"
                  : "text-[var(--ink-muted)] hover:text-[var(--ink-primary)]"
              }`}
            >
              <span className={`h-1.5 w-1.5 rounded-full ${clientDot}`} />
              <span>{zh ? "远程接收（在本机刷机）" : "Client Receive (B ← A)"}</span>
            </button>
          </div>
        </div>

        {/* Scrollable Tab Content */}
        <div
          data-testid="doctor-modal-body"
          className="min-h-0 flex-1 overflow-y-auto px-6 pb-6"
        >
          {hostChecks.length === 0 && clientChecks.length === 0 ? (
            <div className="py-6 text-center text-[13px] text-[var(--ink-secondary)]">
              {t("doctor.noChecks")}
            </div>
          ) : tab === "host" ? (
            <section data-testid="doctor-section-host" className="space-y-4">
              {/* Single calm hero card — zero duplicate descriptions */}
              <div
                className={`rounded-2xl p-5 ring-1 ${
                  hostStatus === "ok"
                    ? "bg-emerald-500/[0.11] ring-emerald-400/25 shadow-[0_0_36px_-14px_rgba(52,211,153,0.45)]"
                    : "bg-amber-500/[0.11] ring-amber-400/25"
                }`}
              >
                <div className="flex items-start gap-3.5">
                  <div
                    className={`flex h-9 w-9 shrink-0 items-center justify-center rounded-2xl ${
                      hostStatus === "ok"
                        ? "bg-emerald-500/20 text-emerald-300"
                        : "bg-amber-500/20 text-amber-300"
                    }`}
                  >
                    {hostStatus === "ok" ? (
                      <CheckCircle2 className="h-5 w-5" />
                    ) : (
                      <AlertCircle className="h-5 w-5" />
                    )}
                  </div>
                  <div className="min-w-0">
                    <div
                      className={`text-[14.5px] font-semibold ${
                        hostStatus === "ok" ? "text-emerald-300" : "text-amber-200"
                      }`}
                    >
                      {hostStatus === "ok"
                        ? t("doctor.hostReadyHero")
                        : t("doctor.hostNeedsAttention")}
                    </div>
                    <p className="mt-1.5 text-[12.5px] leading-relaxed text-[var(--ink-secondary)]">
                      {hostStatus === "ok"
                        ? hostOs === "macos"
                          ? zh
                            ? `原生 IOKit 已识别 ${visibleUsbCount} 台本机 USB 设备，无需虚拟机或任何驱动，直接拖拽即可共享给 Windows / Linux。`
                            : `Native IOKit detected ${visibleUsbCount} local USB device(s). Drag and share straight to Windows or Linux — zero VM or extra drivers required.`
                          : t("doctor.hostGenericReadyCopy")
                        : t("doctor.hostNeedsAttentionCopy")}
                    </p>
                  </div>
                </div>
              </div>

              {/* Only render distinct per-driver rows on platforms with multiple/actionable Host checks */}
              {!isSingleMacosHostReady && hostChecks.length > 0 && (
                <div className="divide-y divide-[var(--glass-border)]">
                  {hostChecks.map(renderHairlineRow)}
                </div>
              )}
            </section>
          ) : (
            <section data-testid="doctor-section-client" className="space-y-3">
              {/* When all macOS Client Receive checks (including bundled Micro-VM) are ready, show crisp emerald out-of-the-box hero */}
              {hostOs === "macos" && clientStatus === "ok" && (
                <div
                  data-testid="doctor-client-bundled-ready"
                  className="rounded-2xl bg-emerald-500/[0.11] p-4 ring-1 ring-emerald-400/25 shadow-[0_0_32px_-14px_rgba(52,211,153,0.45)]"
                >
                  <div className="flex items-start gap-3">
                    <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-xl bg-emerald-500/20 text-emerald-300">
                      <CheckCircle2 className="h-4.5 w-4.5" />
                    </div>
                    <div className="min-w-0">
                      <div className="text-[13.5px] font-semibold text-emerald-300">
                        {t("doctor.clientBundledReadyHero")}
                      </div>
                      <p className="mt-1 text-[12px] leading-relaxed text-[var(--ink-secondary)]">
                        {t("doctor.clientBundledReadyCopy")}
                      </p>
                    </div>
                  </div>
                </div>
              )}

              {/* Clean frameless Apple-style hairline-separated rows (NO redundant fastpath banner or nested boxes) */}
              <div className="divide-y divide-[var(--glass-border)]">
                {clientChecks.map(renderHairlineRow)}
              </div>
            </section>
          )}
        </div>
      </div>
    </div>
  );
}
