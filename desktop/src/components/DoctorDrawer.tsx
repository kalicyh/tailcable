import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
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

type CellTone = "native" | "fastpath" | "blocked";

interface MatrixCell {
  badge: string;
  sub?: string;
  tone: CellTone;
}

interface MatrixRow {
  id: string;
  scenario: string;
  sub?: string;
  winLinux: MatrixCell;
  macHost: MatrixCell;
  macClient: MatrixCell;
}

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

function buildMatrixRows(zh: boolean): MatrixRow[] {
  if (zh) {
    return [
      {
        id: "adb",
        scenario: "Android 调试",
        sub: "ADB / 投屏",
        winLinux: { badge: "原生直通", tone: "native" },
        macHost: { badge: "原生直通", sub: "免驱动", tone: "native" },
        macClient: { badge: "零虚拟机直通", sub: "自动接 adb", tone: "fastpath" },
      },
      {
        id: "flashing",
        scenario: "手机刷机",
        sub: "Fastboot / DFU / EDL / BROM",
        winLinux: { badge: "原生裸透传", sub: "防断连", tone: "native" },
        macHost: { badge: "原生裸透传", sub: "免驱动", tone: "native" },
        macClient: { badge: "内置微虚拟机", sub: "开箱即用", tone: "native" },
      },
      {
        id: "boards",
        scenario: "开发板调试",
        sub: "UART 串口 / JTAG / SWD",
        winLinux: { badge: "原生裸透传", tone: "native" },
        macHost: { badge: "原生裸透传", sub: "免驱动", tone: "native" },
        macClient: { badge: "零虚拟机直通", sub: "原生 PTY", tone: "fastpath" },
      },
      {
        id: "storage-rw",
        scenario: "U 盘 / 移动硬盘",
        sub: "文件读写",
        winLinux: {
          badge: "自动 WebDAV 文件直挂（免驱动）",
          sub: "/ 底层块设备",
          tone: "fastpath",
        },
        macHost: { badge: "自动文件级快通路", sub: "免卸载 · NFSv3 / WebDAV", tone: "fastpath" },
        macClient: {
          badge: "免驱动内核 NFSv3 极速直挂",
          sub: "千兆随机读写，访达直达",
          tone: "fastpath",
        },
      },
      {
        id: "storage-format",
        scenario: "U 盘格式化 / 启动盘",
        sub: "Rufus / dd",
        winLinux: {
          badge: "完整支持",
          sub: "Linux 原生 / Win 需 usbipd-win",
          tone: "native",
        },
        macHost: { badge: "不支持", sub: "SIP 内核独占", tone: "blocked" },
        macClient: {
          badge: "内置微虚拟机",
          sub: "限 Linux / usbipd-win 共享",
          tone: "native",
        },
      },
      {
        id: "hid",
        scenario: "键鼠等 HID 外设",
        sub: "系统独占外设",
        winLinux: { badge: "原生支持", tone: "native" },
        macHost: { badge: "不支持", sub: "SIP 内核独占", tone: "blocked" },
        macClient: { badge: "内置微虚拟机", sub: "限 Win/Linux 共享", tone: "native" },
      },
    ];
  }

  return [
    {
      id: "adb",
      scenario: "Android Debug",
      sub: "ADB / scrcpy",
      winLinux: { badge: "Native", tone: "native" },
      macHost: { badge: "Native", sub: "Zero drivers", tone: "native" },
      macClient: { badge: "Zero-VM Fast-Path", sub: "Auto adb devices", tone: "fastpath" },
    },
    {
      id: "flashing",
      scenario: "Phone Flashing",
      sub: "Fastboot / DFU / EDL / BROM",
      winLinux: { badge: "Raw USB", sub: "Sticky reconnect", tone: "native" },
      macHost: { badge: "Raw USB", sub: "Zero drivers", tone: "native" },
      macClient: { badge: "Built-in Micro-VM", sub: "Out of the box", tone: "native" },
    },
    {
      id: "boards",
      scenario: "Dev Boards",
      sub: "UART Serial / JTAG / SWD",
      winLinux: { badge: "Raw USB", tone: "native" },
      macHost: { badge: "Raw USB", sub: "Zero drivers", tone: "native" },
      macClient: { badge: "Zero-VM Fast-Path", sub: "Native PTY", tone: "fastpath" },
    },
    {
      id: "storage-rw",
      scenario: "USB Drives & SSDs",
      sub: "File Read / Write",
      winLinux: {
        badge: "Auto WebDAV Mount (Driver-Free)",
        sub: "/ Block Device",
        tone: "fastpath",
      },
      macHost: {
        badge: "File-Level Fast-Path",
        sub: "No unmount · NFSv3 / WebDAV",
        tone: "fastpath",
      },
      macClient: {
        badge: "Driver-Free Kernel NFSv3 Fast-Path",
        sub: "Gigabit random R/W straight in Finder",
        tone: "fastpath",
      },
    },
    {
      id: "storage-format",
      scenario: "Format / Boot Disk",
      sub: "Rufus / dd",
      winLinux: {
        badge: "Full Support",
        sub: "Linux native / Win usbipd-win",
        tone: "native",
      },
      macHost: { badge: "Unsupported", sub: "SIP kernel lock", tone: "blocked" },
      macClient: {
        badge: "Built-in Micro-VM",
        sub: "Linux / usbipd-win host",
        tone: "native",
      },
    },
    {
      id: "hid",
      scenario: "HID Peripherals",
      sub: "Keyboards / Mice",
      winLinux: { badge: "Native", tone: "native" },
      macHost: { badge: "Unsupported", sub: "SIP kernel lock", tone: "blocked" },
      macClient: { badge: "Built-in Micro-VM", sub: "Win/Linux host", tone: "native" },
    },
  ];
}

function cellPillClass(tone: CellTone): string {
  switch (tone) {
    case "native":
      return "bg-emerald-500/14 text-emerald-300 ring-emerald-400/25";
    case "fastpath":
      return "bg-sky-500/14 text-sky-300 ring-sky-400/25";
    case "blocked":
      return "bg-rose-500/12 text-rose-300/90 ring-rose-400/22";
  }
}

export function DoctorDrawer() {
  const {
    t,
    locale,
    hostOs,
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

  const { hostChecks, clientChecks, hostStatus, clientStatus } = doctorSummary;
  const hasMissingRequiredDriver =
    hostStatus === "fail" ||
    hostStatus === "warn" ||
    clientStatus === "fail" ||
    clientStatus === "warn";

  const [runtimeExpanded, setRuntimeExpanded] = useState<boolean>(hasMissingRequiredDriver);
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [pendingConfirm, setPendingConfirm] = useState<DoctorFixPreview | null>(null);
  const [loadingPreviewFor, setLoadingPreviewFor] = useState<DoctorFixAction | null>(null);
  const [cachedPreviews, setCachedPreviews] = useState<
    Partial<Record<DoctorFixAction, DoctorFixPreview>>
  >({});
  const logBoxRef = useRef<HTMLDivElement | null>(null);

  const allChecks = useMemo(() => {
    const seen = new Set<string>();
    const combined: ClassifiedDoctorReport[] = [];
    for (const item of [...hostChecks, ...clientChecks]) {
      if (!seen.has(item.name)) {
        seen.add(item.name);
        combined.push(item);
      }
    }
    return combined;
  }, [hostChecks, clientChecks]);

  // Sync accordion default whenever modal opens or missing-driver state changes:
  // quiet collapsed bar when ready, auto-expanded when a required driver is missing.
  useEffect(() => {
    if (activeDrawer === "doctor") {
      setRuntimeExpanded(hasMissingRequiredDriver);
    } else {
      setPendingConfirm(null);
    }
  }, [activeDrawer, hasMissingRequiredDriver]);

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

  useEffect(() => {
    if (logBoxRef.current) {
      logBoxRef.current.scrollTop = logBoxRef.current.scrollHeight;
    }
  }, [fixLogs.length]);

  if (activeDrawer !== "doctor") return null;

  const zh = locale === "zh-CN";
  const rows = buildMatrixRows(zh);
  const isMacHost = hostOs === "macos";
  const isWinOrLinux = hostOs === "windows" || hostOs === "linux";
  const osLabel = hostOs === "windows" ? "Windows" : hostOs === "linux" ? "Linux" : "macOS";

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

  const renderCell = (cell: MatrixCell, highlighted: boolean) => (
    <td
      className={`px-3 py-2.5 align-top ${
        highlighted ? "bg-sky-500/[0.045]" : ""
      }`}
    >
      <div className="flex flex-col items-start gap-0.5">
        <span
          className={`inline-flex rounded-full px-2 py-0.5 text-[10.5px] font-medium ring-1 ${cellPillClass(cell.tone)}`}
        >
          {cell.badge}
        </span>
        {cell.sub && (
          <span className="pl-0.5 text-[10.5px] text-[var(--ink-muted)]">{cell.sub}</span>
        )}
      </div>
    </td>
  );

  const renderRuntimeRow = (check: ClassifiedDoctorReport) => {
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
        className="py-3 first:pt-1 last:pb-1"
      >
        <div className="flex items-start gap-2.5">
          <StatusIcon className={`mt-0.5 h-4 w-4 shrink-0 ${iconColor}`} />
          <div className="min-w-0 flex-1">
            <div className="flex items-center justify-between gap-2">
              <span className="text-[12.5px] font-medium text-[var(--ink-primary)]">
                {localized.title}
              </span>
              <span
                className={`shrink-0 rounded-full px-2 py-0.5 text-[10px] font-medium ring-1 ${pillClasses}`}
              >
                {pillLabel}
              </span>
            </div>
            <p className="mt-0.5 text-[11.5px] leading-relaxed text-[var(--ink-secondary)]">
              {localized.summary}
            </p>

            {!isOk && fixAction && (
              <div className="mt-2 flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  data-testid={`fix-action-${check.name}`}
                  disabled={Boolean(activeFixAction) || loadingPreviewFor === fixAction}
                  onClick={() => void handleOpenConfirm(fixAction)}
                  className="flex cursor-pointer items-center gap-1.5 rounded-full bg-sky-500/85 px-3 py-1 text-[11px] font-semibold text-slate-950 transition-all hover:bg-sky-400 disabled:cursor-not-allowed disabled:opacity-50"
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

            {!isOk && !fixAction && fallbackCmd && !isBrokenRelativeScript && (
              <div className="mt-2 flex items-center justify-between gap-2 rounded-xl bg-black/20 px-3 py-1.5 ring-1 ring-white/[0.08]">
                <code className="min-w-0 flex-1 truncate font-mono text-[11px] text-sky-200 select-text">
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

            {isConfirmOpen && pendingConfirm && (
              <div
                data-testid="doctor-fix-confirm"
                className="mt-2.5 space-y-2 rounded-2xl bg-white/[0.05] p-3 ring-1 ring-sky-400/30"
              >
                <div className="text-[12px] font-semibold text-[var(--ink-primary)]">
                  {t("doctor.fixConfirmTitle")}
                </div>

                {pendingConfirm.commandDisplay && (
                  <div className="space-y-1">
                    <div className="text-[10.5px] text-[var(--ink-muted)]">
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

            {showConsole && (
              <div
                data-testid="doctor-fix-console"
                className="mt-2.5 overflow-hidden rounded-2xl bg-black/35 ring-1 ring-white/12"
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
                  className="max-h-[144px] overflow-y-auto px-3 py-2 font-mono text-[10.5px] leading-relaxed select-text"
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
        className="glass-modal animate-modal-in flex max-h-[calc(100vh-72px)] w-full max-w-[680px] flex-col overflow-hidden rounded-[24px]"
      >
        {/* Pinned Header */}
        <div
          data-testid="doctor-modal-header"
          className="shrink-0 flex items-start justify-between gap-4 px-6 pb-4 pt-5"
        >
          <div className="min-w-0">
            <h2 className="text-[16px] font-semibold tracking-tight text-[var(--ink-primary)]">
              {t("doctor.title")}
            </h2>
            <p className="mt-0.5 text-[12px] leading-relaxed text-[var(--ink-muted)]">
              {t("doctor.subtitle")}
            </p>
          </div>
          <button
            type="button"
            aria-label={t("popover.close")}
            onClick={() => setActiveDrawer(null)}
            className="flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-full text-[var(--ink-muted)] transition-colors hover:bg-white/10 hover:text-[var(--ink-primary)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Scrollable Matrix + Interop + Quiet Collapsible Runtime Accordion */}
        <div
          data-testid="doctor-modal-body"
          className="min-h-0 flex-1 space-y-4 overflow-y-auto px-6 pb-6"
        >
          {/* 1. Primary Hairline Liquid Glass Support Matrix Table */}
          <div className="overflow-x-auto rounded-2xl bg-white/[0.03] ring-1 ring-[var(--glass-border)]">
            <table
              data-testid="support-matrix-table"
              className="w-full min-w-[560px] border-collapse text-left"
            >
              <thead>
                <tr className="border-b border-[var(--glass-border)] text-[11.5px]">
                  <th className="px-3.5 py-3 font-semibold text-[var(--ink-secondary)]">
                    {t("doctor.colDevice")}
                  </th>
                  <th
                    className={`px-3 py-3 font-semibold text-[var(--ink-primary)] ${
                      isWinOrLinux ? "bg-sky-500/[0.06]" : ""
                    }`}
                  >
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span>{t("doctor.colWinLinux")}</span>
                      {isWinOrLinux && (
                        <span
                          data-testid="matrix-current-os-pill"
                          className="rounded-full bg-sky-500/20 px-1.5 py-[1px] text-[9.5px] font-medium text-sky-300 ring-1 ring-sky-400/35"
                        >
                          {t("doctor.currentOsTag")}
                        </span>
                      )}
                    </div>
                    <div className="mt-0.5 text-[10.5px] font-normal text-[var(--ink-muted)]">
                      {t("doctor.colWinLinuxSub")}
                    </div>
                  </th>
                  <th
                    className={`px-3 py-3 font-semibold text-[var(--ink-primary)] ${
                      isMacHost ? "bg-sky-500/[0.06]" : ""
                    }`}
                  >
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span>{t("doctor.colMacHost")}</span>
                      {isMacHost && (
                        <span
                          data-testid="matrix-current-os-pill"
                          className="rounded-full bg-sky-500/20 px-1.5 py-[1px] text-[9.5px] font-medium text-sky-300 ring-1 ring-sky-400/35"
                        >
                          {t("doctor.currentOsTag")}
                        </span>
                      )}
                    </div>
                    <div className="mt-0.5 text-[10.5px] font-normal text-[var(--ink-muted)]">
                      {t("doctor.colMacHostSub")}
                    </div>
                  </th>
                  <th
                    className={`px-3 py-3 font-semibold text-[var(--ink-primary)] ${
                      isMacHost ? "bg-sky-500/[0.06]" : ""
                    }`}
                  >
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span>{t("doctor.colMacClient")}</span>
                    </div>
                    <div className="mt-0.5 text-[10.5px] font-normal text-[var(--ink-muted)]">
                      {t("doctor.colMacClientSub")}
                    </div>
                  </th>
                </tr>
              </thead>
              <tbody className="divide-y divide-[var(--glass-border)]">
                {rows.map((row) => (
                  <tr
                    key={row.id}
                    data-testid={`matrix-row-${row.id}`}
                    className="transition-colors hover:bg-white/[0.02]"
                  >
                    <td className="px-3.5 py-2.5 align-top">
                      <div className="text-[12px] font-medium text-[var(--ink-primary)]">
                        {row.scenario}
                      </div>
                      {row.sub && (
                        <div className="mt-0.5 text-[10.5px] text-[var(--ink-muted)]">
                          {row.sub}
                        </div>
                      )}
                    </td>
                    {renderCell(row.winLinux, isWinOrLinux)}
                    {renderCell(row.macHost, isMacHost)}
                    {renderCell(row.macClient, isMacHost)}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>

          {/* 2. Compact Cross-OS Interop Summary Strip */}
          <div
            data-testid="support-matrix-interop"
            className="grid grid-cols-1 gap-2.5 sm:grid-cols-3"
          >
            <div className="rounded-2xl bg-white/[0.035] px-3.5 py-2.5 ring-1 ring-[var(--glass-border)]">
              <div className="text-[11.5px] font-semibold text-sky-300">Mac ↔ Mac</div>
              <p className="mt-1 text-[11px] leading-relaxed text-[var(--ink-secondary)]">
                {zh
                  ? "手机与开发板免驱直连，U 盘免驱动内核 NFSv3 极速互挂，底层刷机走内置微虚拟机。"
                  : "Driverless phones & boards, driver-free kernel NFSv3 USB drives, built-in Micro-VM for raw flashing."}
              </p>
            </div>
            <div className="rounded-2xl bg-white/[0.035] px-3.5 py-2.5 ring-1 ring-[var(--glass-border)]">
              <div className="text-[11.5px] font-semibold text-emerald-300">Mac ↔ Win/Linux</div>
              <p className="mt-1 text-[11px] leading-relaxed text-[var(--ink-secondary)]">
                {zh
                  ? "全协议双向互通；Windows 与 Mac 共享的 U 盘在 macOS 走内核 NFSv3 极速直挂访达，Windows 走自动 WebDAV 挂载。"
                  : "Full two-way interop; shared USB drives mount via kernel NFSv3 straight in macOS Finder and auto-WebDAV on Windows."}
              </p>
            </div>
            <div className="rounded-2xl bg-white/[0.035] px-3.5 py-2.5 ring-1 ring-[var(--glass-border)]">
              <div className="text-[11.5px] font-semibold text-emerald-300">Win ↔ Linux</div>
              <p className="mt-1 text-[11px] leading-relaxed text-[var(--ink-secondary)]">
                {zh
                  ? "双端虚拟 USB 驱动原生裸透传，支持全类型外设、跨模式刷机与启动盘烧录。"
                  : "Native raw USB passthrough both ways — all devices, cross-mode flashing & disk imaging."}
              </p>
            </div>
          </div>

          {/* 3. Quiet Collapsible Footer Accordion — Local Runtime / Driver Status */}
          <div
            data-testid="runtime-accordion"
            className={`overflow-hidden rounded-2xl ring-1 transition-colors ${
              hasMissingRequiredDriver
                ? "bg-amber-500/[0.08] ring-amber-400/30"
                : "bg-emerald-500/[0.07] ring-emerald-400/22"
            }`}
          >
            <button
              type="button"
              data-testid="runtime-accordion-toggle"
              aria-expanded={runtimeExpanded}
              onClick={() => setRuntimeExpanded((prev) => !prev)}
              className="flex w-full cursor-pointer items-center justify-between gap-3 px-4 py-2.5 text-left transition-colors hover:bg-white/[0.03]"
            >
              <div className="flex min-w-0 items-center gap-2">
                {hasMissingRequiredDriver ? (
                  <AlertCircle className="h-4 w-4 shrink-0 text-amber-300" />
                ) : (
                  <CheckCircle2 className="h-4 w-4 shrink-0 text-emerald-400" />
                )}
                <span
                  className={`truncate text-[12px] font-medium ${
                    hasMissingRequiredDriver ? "text-amber-200" : "text-emerald-200"
                  }`}
                >
                  {hasMissingRequiredDriver
                    ? t("doctor.runtimeAttention")
                    : isMacHost
                      ? t("doctor.runtimeReadyMacos")
                      : t("doctor.runtimeReadyGeneric", { os: osLabel })}
                </span>
              </div>
              <span className="flex shrink-0 items-center gap-1 text-[11px] text-[var(--ink-muted)]">
                <span>
                  {runtimeExpanded ? t("doctor.runtimeCollapse") : t("doctor.runtimeExpand")}
                </span>
                {runtimeExpanded ? (
                  <ChevronUp className="h-3.5 w-3.5" />
                ) : (
                  <ChevronDown className="h-3.5 w-3.5" />
                )}
              </span>
            </button>

            {runtimeExpanded && (
              <div
                data-testid="runtime-accordion-body"
                className="border-t border-[var(--glass-border)] px-4 pb-3.5 pt-2.5"
              >
                <div className="mb-2 flex items-center justify-between">
                  <span className="text-[11px] font-medium text-[var(--ink-muted)]">
                    {t("doctor.runtimeSectionTitle")}
                  </span>
                  <button
                    type="button"
                    data-testid="runtime-recheck-btn"
                    aria-label={t("doctor.recheck")}
                    title={t("doctor.recheck")}
                    onClick={() => void refreshDoctor()}
                    className="flex h-6 w-6 cursor-pointer items-center justify-center rounded-full text-[var(--ink-muted)] transition-colors hover:bg-white/10 hover:text-[var(--ink-primary)]"
                  >
                    <RefreshCw
                      className={`h-3 w-3 ${loadingDoctor ? "animate-spin text-sky-400" : ""}`}
                    />
                  </button>
                </div>

                {allChecks.length === 0 ? (
                  <div className="py-3 text-center text-[12px] text-[var(--ink-secondary)]">
                    {t("doctor.noChecks")}
                  </div>
                ) : (
                  <div className="divide-y divide-[var(--glass-border)]">
                    {allChecks.map(renderRuntimeRow)}
                  </div>
                )}
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
