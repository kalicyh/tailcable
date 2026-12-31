import { useEffect, useState } from "react";
import {
  AlertTriangle,
  ArrowLeft,
  ArrowRight,
  Check,
  Copy,
  FolderOpen,
  HardDrive,
  Unlink,
  X,
  Zap,
} from "lucide-react";
import {
  formatCompanions,
  formatDeviceName,
  formatSlotId,
  formatSpeed,
  formatVidPid,
  getModeBadge,
  inferDeviceKind,
} from "../lib/format";
import { getMacOsHostNotice } from "../lib/i18n";
import { useTailCable } from "../lib/store";
import type {
  LocalAttachmentInfo,
  LocalUsbDeviceInfo,
  MeshPeer,
  SharedSlotInfo,
} from "../lib/types";
import { DeviceSilhouetteSvg } from "./HardwareArt";

export type InspectedNode =
  | {
      origin: "local_idle";
      device: LocalUsbDeviceInfo;
    }
  | {
      origin: "local_shared";
      device?: LocalUsbDeviceInfo;
      slot: SharedSlotInfo;
    }
  | {
      origin: "remote_available";
      peer: MeshPeer;
      slot: SharedSlotInfo;
    }
  | {
      origin: "remote_attached";
      peer?: MeshPeer;
      attachment: LocalAttachmentInfo;
      slot?: SharedSlotInfo;
    };

interface DevicePopoverProps {
  item: InspectedNode;
  onClose: () => void;
}

export function DevicePopover({ item, onClose }: DevicePopoverProps) {
  const {
    t,
    locale,
    hostOs,
    daemonRunning,
    peers,
    selectedPeer,
    busyAction,
    shareLocalToPeer,
    unshareSlot,
    attachSlot,
    detachAttachment,
    openStorageMount,
    copyText,
  } = useTailCable();

  const [copiedAdb, setCopiedAdb] = useState(false);
  const [copiedStorageField, setCopiedStorageField] = useState<"path" | "url" | null>(null);

  const onlinePeers = peers.filter((p) => p.online);
  const [chosenPeerName, setChosenPeerName] = useState<string>(
    selectedPeer?.online ? selectedPeer.hostname : (onlinePeers[0]?.hostname ?? ""),
  );

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const targetPeerObj =
    onlinePeers.find((p) => p.hostname === chosenPeerName) ??
    (selectedPeer?.online ? selectedPeer : onlinePeers[0] ?? null);

  const usbDevice =
    item.origin === "local_idle"
      ? item.device.device
      : item.origin === "local_shared"
        ? (item.device?.device ?? item.slot.current_device ?? null)
        : item.origin === "remote_available"
          ? (item.slot.current_device ?? null)
          : (item.slot?.current_device ?? null);

  const slotId =
    item.origin === "local_idle"
      ? formatSlotId(item.device.slot)
      : item.origin === "local_shared"
        ? item.slot.slot_id
        : item.origin === "remote_available"
          ? item.slot.slot_id
          : item.attachment.slot_id;

  const companions =
    item.origin === "local_idle"
      ? formatCompanions(item.device.slot)
      : item.origin === "local_shared" && item.device
        ? formatCompanions(item.device.slot)
        : item.origin === "remote_available" && item.slot.share_mode.mode === "port_sticky"
          ? formatCompanions(item.slot.share_mode)
          : [];

  const title = usbDevice ? formatDeviceName(usbDevice, locale) : slotId;
  const modeMeta = usbDevice ? getModeBadge(usbDevice.inferred_mode, locale) : null;
  const speedMeta = usbDevice ? formatSpeed(usbDevice.speed) : null;

  const isStorageNfsFastpath =
    item.origin === "remote_attached" && item.attachment.fast_path === "storage_nfs";
  const isStorageWebdavFastpath =
    item.origin === "remote_attached" && item.attachment.fast_path === "storage";
  const isStorageFastpath = isStorageNfsFastpath || isStorageWebdavFastpath;
  const kind = isStorageFastpath && !usbDevice ? "storage" : inferDeviceKind(usbDevice);

  const storageMountPath = isStorageFastpath ? (item.attachment.mount_path ?? null) : null;
  const storageWebdavUrl = isStorageFastpath ? (item.attachment.webdav_url ?? null) : null;
  const storageVolumeName = isStorageFastpath ? (item.attachment.volume_name ?? null) : null;
  const storageOpenTarget =
    storageMountPath ?? (storageWebdavUrl && !isStorageNfsFastpath ? storageWebdavUrl : null);
  const showStorageUrlRow = Boolean(
    storageWebdavUrl && !(isStorageNfsFastpath && storageMountPath),
  );
  const storageProtocolLabel = isStorageNfsFastpath
    ? t("popover.storageProtocolNfs")
    : t("popover.storageProtocolWebdav");

  const accent: "idle" | "emerald" | "sky" | "amber" =
    item.origin === "local_shared"
      ? "emerald"
      : item.origin === "remote_attached"
        ? item.attachment.state === "reenumerating"
          ? "amber"
          : isStorageFastpath
            ? "emerald"
            : "sky"
        : "idle";

  const adbBridgeAddr =
    item.origin === "remote_attached" &&
    !isStorageFastpath &&
    item.attachment.local_bridge_addr &&
    (item.attachment.fast_path === "adb" || usbDevice?.inferred_mode === "adb" || !usbDevice)
      ? item.attachment.local_bridge_addr
      : null;

  const macOsHostNotice =
    item.origin === "local_idle" || item.origin === "local_shared"
      ? getMacOsHostNotice(hostOs, usbDevice, locale)
      : null;

  const handleCopyAdbConnect = async () => {
    if (!adbBridgeAddr) return;
    await copyText(`adb connect ${adbBridgeAddr}`);
    setCopiedAdb(true);
    window.setTimeout(() => setCopiedAdb(false), 1800);
  };

  const handleCopyStorageField = async (kindField: "path" | "url", value: string) => {
    await copyText(value);
    setCopiedStorageField(kindField);
    window.setTimeout(() => {
      setCopiedStorageField((cur) => (cur === kindField ? null : cur));
    }, 1800);
  };

  const handleShare = async () => {
    const ok = await shareLocalToPeer(slotId, targetPeerObj);
    if (ok) onClose();
  };

  const handleUnshare = async () => {
    const ok = await unshareSlot(slotId);
    if (ok) onClose();
  };

  const handleAttach = async () => {
    if (item.origin !== "remote_available") return;
    const ok = await attachSlot(item.peer.hostname, item.slot.slot_id, true);
    if (ok) onClose();
  };

  const handleDetach = async () => {
    if (item.origin !== "remote_attached") return;
    const ok = await detachAttachment(item.attachment.attachment_id);
    if (ok) onClose();
  };

  return (
    <div
      className="fixed inset-0 z-40 flex items-end justify-center p-6 sm:items-center"
      onClick={onClose}
    >
      <div
        data-testid="device-popover"
        role="dialog"
        aria-label={title}
        onClick={(e) => e.stopPropagation()}
        className="glass-panel animate-popover-in w-full max-w-[380px] rounded-2xl p-5"
      >
        <div className="flex items-start justify-between gap-3">
          <div className="flex items-center gap-3">
            <div className="flex h-12 w-12 shrink-0 items-center justify-center rounded-2xl bg-white/[0.06] ring-1 ring-white/10">
              <DeviceSilhouetteSvg kind={kind} accent={accent} className="h-10 w-10" />
            </div>
            <div className="min-w-0">
              <h3 className="truncate text-[14.5px] font-semibold text-[var(--ink-primary)]">
                {title}
              </h3>
              <div className="mt-1 flex flex-wrap items-center gap-1.5">
                {modeMeta && (
                  <span className="rounded-full bg-sky-500/18 px-2 py-0.5 text-[10.5px] font-medium text-sky-300 ring-1 ring-sky-400/30">
                    {modeMeta.label}
                  </span>
                )}
                {item.origin === "local_shared" && (
                  <span className="rounded-full bg-emerald-500/18 px-2 py-0.5 text-[10.5px] font-medium text-emerald-300 ring-1 ring-emerald-400/30">
                    {t("canvas.badgeFromLocal")}
                  </span>
                )}
                {item.origin === "remote_attached" && (
                  <span
                    data-testid={
                      isStorageFastpath
                        ? "popover-storage-fastpath-pill"
                        : adbBridgeAddr
                          ? "popover-adb-fastpath-pill"
                          : undefined
                    }
                    className={`rounded-full px-2 py-0.5 text-[10.5px] font-medium ring-1 ${
                      isStorageFastpath || adbBridgeAddr
                        ? "bg-emerald-500/18 text-emerald-300 ring-emerald-400/35"
                        : "bg-sky-500/18 text-sky-300 ring-sky-400/30"
                    }`}
                  >
                    {isStorageFastpath
                      ? isStorageNfsFastpath
                        ? storageVolumeName
                          ? t("popover.storageNfsPill", { volume: storageVolumeName })
                          : t("popover.storageProtocolNfs")
                        : storageVolumeName
                          ? t("popover.storageFastpathPill", { volume: storageVolumeName })
                          : t("popover.storageWebdavFallbackPill")
                      : adbBridgeAddr
                        ? t("popover.adbFastpathPill", { addr: adbBridgeAddr })
                        : t("canvas.badgeAttachedLocal")}
                  </span>
                )}
              </div>
            </div>
          </div>
          <button
            type="button"
            aria-label={t("popover.close")}
            onClick={onClose}
            className="flex h-7 w-7 cursor-pointer items-center justify-center rounded-full text-[var(--ink-muted)] transition-colors hover:bg-white/10 hover:text-[var(--ink-primary)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Technical specs grid */}
        <div className="mt-4 grid grid-cols-2 gap-2.5 rounded-xl bg-white/[0.035] p-3 text-[12px] ring-1 ring-[var(--glass-border)]">
          <div className="min-w-0">
            <div className="text-[10.5px] text-[var(--ink-muted)]">{t("popover.physicalSlot")}</div>
            <div
              data-testid="popover-slot-value"
              title={slotId}
              className="mt-0.5 truncate font-mono text-[var(--ink-primary)] select-text"
            >
              {slotId}
            </div>
          </div>
          {usbDevice && (
            <div className="min-w-0">
              <div className="text-[10.5px] text-[var(--ink-muted)]">{t("popover.vidPid")}</div>
              <div className="mt-0.5 truncate font-mono text-[var(--ink-primary)] select-text">
                {formatVidPid(usbDevice.vid, usbDevice.pid)}
              </div>
            </div>
          )}
          {speedMeta && (
            <div className="min-w-0">
              <div className="text-[10.5px] text-[var(--ink-muted)]">{t("popover.speed")}</div>
              <div className="mt-0.5 truncate text-[var(--ink-secondary)]" title={speedMeta.label}>
                {speedMeta.label}
              </div>
            </div>
          )}
          {companions.length > 0 && (
            <div className="min-w-0">
              <div className="text-[10.5px] text-[var(--ink-muted)]">{t("popover.companions")}</div>
              <div
                data-testid="popover-companions-value"
                title={companions.join(", ")}
                className="mt-0.5 truncate font-mono text-emerald-300 select-text"
              >
                {companions.join(", ")}
              </div>
            </div>
          )}
          {usbDevice?.serial && (
            <div className="col-span-2 min-w-0">
              <div className="text-[10.5px] text-[var(--ink-muted)]">{t("popover.serial")}</div>
              <div className="mt-0.5 truncate font-mono text-[11.5px] text-[var(--ink-secondary)] select-text">
                {usbDevice.serial}
              </div>
            </div>
          )}
          {item.origin === "local_shared" && item.slot.policy.allow_peers && item.slot.policy.allow_peers.length > 0 && (
            <div className="col-span-2">
              <div className="text-[10.5px] text-[var(--ink-muted)]">{t("popover.authorizedPeers")}</div>
              <div className="mt-0.5 text-emerald-300">
                {item.slot.policy.allow_peers.join(", ")}
              </div>
            </div>
          )}
          {item.origin === "local_shared" && item.slot.active_lease_holder && (
            <div className="col-span-2">
              <div className="text-[10.5px] text-[var(--ink-muted)]">{t("popover.leasedBy")}</div>
              <div className="mt-0.5 text-sky-300">{item.slot.active_lease_holder}</div>
            </div>
          )}
        </div>

        {/* Zero-VM Native ADB Fast-Path 1-click connect banner */}
        {adbBridgeAddr && (
          <div className="mt-3 flex items-center justify-between gap-2 rounded-xl bg-emerald-500/12 px-3 py-2.5 ring-1 ring-emerald-400/30">
            <div className="flex min-w-0 items-center gap-2">
              <Zap className="h-3.5 w-3.5 shrink-0 text-emerald-300" />
              <code className="truncate font-mono text-[11.5px] text-emerald-200 select-text">
                adb connect {adbBridgeAddr}
              </code>
            </div>
            <button
              type="button"
              data-testid="popover-copy-adb-cmd"
              onClick={() => void handleCopyAdbConnect()}
              className="flex shrink-0 cursor-pointer items-center gap-1 rounded-full bg-emerald-500/22 px-2.5 py-1 text-[11px] font-medium text-emerald-200 ring-1 ring-emerald-400/35 transition-colors hover:bg-emerald-500/32"
            >
              {copiedAdb ? (
                <>
                  <Check className="h-3 w-3 text-emerald-300" />
                  <span>{t("doctor.copied")}</span>
                </>
              ) : (
                <>
                  <Copy className="h-3 w-3" />
                  <span>{t("popover.adbCopyConnect", { addr: adbBridgeAddr })}</span>
                </>
              )}
            </button>
          </div>
        )}

        {/* Storage File-Level Fast-Path panel with 1-click Open in Finder/Explorer & copy buttons */}
        {isStorageFastpath && (storageMountPath || showStorageUrlRow) && (
          <div
            data-testid="popover-storage-fastpath-panel"
            className="mt-3 space-y-2.5 rounded-xl bg-emerald-500/11 p-3 ring-1 ring-emerald-400/30"
          >
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 text-[10.5px] text-emerald-300/90">
                <HardDrive className="h-3 w-3 shrink-0" />
                <span>
                  {storageMountPath ? t("popover.storageMountPath") : t("popover.storageWebdavUrl")}
                </span>
              </div>
              <span
                data-testid="popover-storage-protocol-badge"
                className="shrink-0 rounded-full bg-emerald-500/18 px-2 py-[1px] text-[10px] font-medium text-emerald-200 ring-1 ring-emerald-400/30"
              >
                {storageProtocolLabel}
              </span>
            </div>
            {storageMountPath && (
              <div className="truncate font-mono text-[11.5px] text-emerald-100 select-text">
                {storageMountPath}
              </div>
            )}
            {showStorageUrlRow && storageWebdavUrl && (
              <div>
                {storageMountPath && (
                  <div className="text-[10.5px] text-[var(--ink-muted)]">
                    {t("popover.storageWebdavUrl")}
                  </div>
                )}
                <div className="mt-0.5 truncate font-mono text-[11px] text-[var(--ink-secondary)] select-text">
                  {storageWebdavUrl}
                </div>
              </div>
            )}
            <div className="flex flex-wrap items-center gap-2 pt-0.5">
              {storageOpenTarget && (
                <button
                  type="button"
                  data-testid="popover-open-storage-btn"
                  onClick={() => void openStorageMount(storageOpenTarget)}
                  className="flex cursor-pointer items-center gap-1.5 rounded-full bg-emerald-500/90 px-3 py-1.5 text-[11.5px] font-semibold text-slate-950 transition-colors hover:bg-emerald-400"
                >
                  <FolderOpen className="h-3.5 w-3.5" />
                  <span>
                    {hostOs === "macos"
                      ? t("popover.storageOpenFinder")
                      : t("popover.storageOpenExplorer")}
                  </span>
                </button>
              )}
              {storageMountPath && (
                <button
                  type="button"
                  data-testid="popover-copy-storage-path-btn"
                  onClick={() => void handleCopyStorageField("path", storageMountPath)}
                  className="flex cursor-pointer items-center gap-1 rounded-full bg-white/10 px-2.5 py-1.5 text-[11px] font-medium text-emerald-100 ring-1 ring-emerald-400/25 transition-colors hover:bg-white/18"
                >
                  {copiedStorageField === "path" ? (
                    <>
                      <Check className="h-3 w-3 text-emerald-300" />
                      <span>{t("doctor.copied")}</span>
                    </>
                  ) : (
                    <>
                      <Copy className="h-3 w-3" />
                      <span>{t("popover.storageCopyPath")}</span>
                    </>
                  )}
                </button>
              )}
              {showStorageUrlRow && storageWebdavUrl && (
                <button
                  type="button"
                  data-testid="popover-copy-storage-url-btn"
                  onClick={() => void handleCopyStorageField("url", storageWebdavUrl)}
                  className="flex cursor-pointer items-center gap-1 rounded-full bg-white/[0.08] px-2.5 py-1.5 text-[11px] font-medium text-[var(--ink-secondary)] ring-1 ring-white/12 transition-colors hover:bg-white/15 hover:text-[var(--ink-primary)]"
                >
                  {copiedStorageField === "url" ? (
                    <>
                      <Check className="h-3 w-3 text-emerald-300" />
                      <span>{t("doctor.copied")}</span>
                    </>
                  ) : (
                    <>
                      <Copy className="h-3 w-3" />
                      <span>{t("popover.storageCopyUrl")}</span>
                    </>
                  )}
                </button>
              )}
            </div>
          </div>
        )}

        {/* Calm macOS Host A notice: sky/emerald info for Mass Storage Fast-Path, amber warning for pure HID (never blocks Share) */}
        {macOsHostNotice && (
          <div
            data-testid="popover-macos-host-hint"
            data-tone={macOsHostNotice.tone}
            className={`mt-3 flex items-start gap-2 rounded-xl p-2.5 text-[11.5px] leading-relaxed ring-1 ${
              macOsHostNotice.tone === "info"
                ? "bg-emerald-500/11 text-emerald-200 ring-emerald-400/28"
                : "bg-amber-500/12 text-amber-200 ring-amber-400/28"
            }`}
          >
            {macOsHostNotice.tone === "info" ? (
              <Zap className="mt-0.5 h-3.5 w-3.5 shrink-0 text-emerald-300" />
            ) : (
              <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
            )}
            <span>{macOsHostNotice.text}</span>
          </div>
        )}

        {/* DERP pre-flash warning if attached over relay */}
        {item.origin === "remote_attached" && item.attachment.link_warning && (
          <div className="mt-3 flex items-start gap-2 rounded-xl bg-amber-500/14 p-2.5 text-[11.5px] text-amber-200 ring-1 ring-amber-400/30">
            <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-amber-400" />
            <span>{t("popover.derpWarn")}</span>
          </div>
        )}

        {/* Primary 1-click actions */}
        <div className="mt-4 space-y-2.5">
          {item.origin === "local_idle" && (
            <>
              {onlinePeers.length > 1 && (
                <div className="flex items-center justify-between gap-2 text-[12px]">
                  <span className="text-[var(--ink-muted)]">{t("popover.shareSelectPeer")}</span>
                  <select
                    value={targetPeerObj?.hostname ?? ""}
                    onChange={(e) => setChosenPeerName(e.target.value)}
                    className="glass-input rounded-lg px-2.5 py-1 text-[12px]"
                  >
                    {onlinePeers.map((p) => (
                      <option key={p.hostname} value={p.hostname}>
                        {p.hostname}
                      </option>
                    ))}
                  </select>
                </div>
              )}

              {daemonRunning && targetPeerObj ? (
                <button
                  type="button"
                  data-testid="popover-share-btn"
                  disabled={Boolean(busyAction)}
                  onClick={() => void handleShare()}
                  className="flex w-full cursor-pointer items-center justify-center gap-2 rounded-xl bg-emerald-500/85 px-4 py-2.5 text-[13px] font-medium text-slate-950 transition-all hover:bg-emerald-400 disabled:opacity-60"
                >
                  <span>{t("popover.shareTo", { peer: targetPeerObj.hostname })}</span>
                  <ArrowRight className="h-4 w-4" />
                </button>
              ) : (
                <div className="rounded-xl bg-white/[0.04] px-3 py-2.5 text-[11.5px] text-[var(--ink-muted)] ring-1 ring-[var(--glass-border)]">
                  {!daemonRunning ? t("popover.startFirstHint") : t("popover.noOnlinePeerHint")}
                </div>
              )}
            </>
          )}

          {item.origin === "local_shared" && (
            <button
              type="button"
              data-testid="popover-unshare-btn"
              disabled={Boolean(busyAction)}
              onClick={() => void handleUnshare()}
              className="flex w-full cursor-pointer items-center justify-center gap-2 rounded-xl bg-white/10 px-4 py-2.5 text-[13px] font-medium text-[var(--ink-primary)] ring-1 ring-white/15 transition-all hover:bg-rose-500/20 hover:text-rose-200 hover:ring-rose-400/40 disabled:opacity-60"
            >
              <Unlink className="h-4 w-4" />
              <span>{t("popover.unshare")}</span>
            </button>
          )}

          {item.origin === "remote_available" && (
            <button
              type="button"
              data-testid="popover-attach-btn"
              disabled={Boolean(busyAction)}
              onClick={() => void handleAttach()}
              className="flex w-full cursor-pointer items-center justify-center gap-2 rounded-xl bg-sky-400/90 px-4 py-2.5 text-[13px] font-medium text-slate-950 transition-all hover:bg-sky-300 disabled:opacity-60"
            >
              <ArrowLeft className="h-4 w-4" />
              <span>{t("popover.attachSticky")}</span>
            </button>
          )}

          {item.origin === "remote_attached" && (
            <button
              type="button"
              data-testid="popover-detach-btn"
              disabled={Boolean(busyAction)}
              onClick={() => void handleDetach()}
              className="flex w-full cursor-pointer items-center justify-center gap-2 rounded-xl bg-white/10 px-4 py-2.5 text-[13px] font-medium text-[var(--ink-primary)] ring-1 ring-white/15 transition-all hover:bg-rose-500/20 hover:text-rose-200 hover:ring-rose-400/40 disabled:opacity-60"
            >
              <Unlink className="h-4 w-4" />
              <span>{t("popover.detach")}</span>
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
