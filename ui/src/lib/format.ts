import type {
  BadgeTone,
  DoctorReport,
  InferredDeviceMode,
  LinkPath,
  Locale,
  PhysicalSlotId,
  PortAddress,
  ShareMode,
  SlotState,
  UsbDeviceSummary,
  UsbSpeed,
} from "./types";

export function formatPortAddress(addr: PortAddress): string {
  if (!addr.port_chain || addr.port_chain.length === 0) {
    return addr.bus_id;
  }
  return `${addr.bus_id}-${addr.port_chain.join(".")}`;
}

export function formatSlotId(slot: PhysicalSlotId): string {
  return formatPortAddress({
    bus_id: slot.bus_id,
    port_chain: slot.port_chain,
  });
}

export function formatCompanions(slot: PhysicalSlotId): string[] {
  return (slot.companion_ports ?? []).map(formatPortAddress);
}

export function formatVidPid(vid: number, pid: number): string {
  const v = (vid & 0xffff).toString(16).padStart(4, "0");
  const p = (pid & 0xffff).toString(16).padStart(4, "0");
  return `${v}:${p}`;
}

export function formatDeviceName(device: UsbDeviceSummary, locale: Locale = "zh-CN"): string {
  const m = device.manufacturer?.trim();
  const p = device.product?.trim();
  if (m && p) {
    return p.toLowerCase().startsWith(m.toLowerCase()) ? p : `${m} ${p}`;
  }
  if (p) return p;
  if (m) return m;
  const fallbackPrefix = locale === "zh-CN" ? "USB 设备" : "USB Device";
  return `${fallbackPrefix} (${formatVidPid(device.vid, device.pid)})`;
}

export function formatSpeed(speed: UsbSpeed): { short: string; label: string; isSuper: boolean } {
  switch (speed) {
    case "super_plus":
      return { short: "USB 3.2", label: "SuperSpeed+ (10 Gbps)", isSuper: true };
    case "super":
      return { short: "USB 3.0", label: "SuperSpeed (5 Gbps)", isSuper: true };
    case "high":
      return { short: "USB 2.0", label: "High-Speed (480 Mbps)", isSuper: false };
    case "full":
      return { short: "USB 1.1", label: "Full-Speed (12 Mbps)", isSuper: false };
    case "low":
      return { short: "USB 1.0", label: "Low-Speed (1.5 Mbps)", isSuper: false };
    case "wireless":
      return { short: "Wireless", label: "Wireless USB", isSuper: false };
    default:
      return { short: "USB", label: "USB", isSuper: false };
  }
}

export interface ModeMeta {
  label: string;
  shortLabel: string;
  tone: BadgeTone;
  category: "flashing" | "debug" | "storage" | "other";
}

export function getModeMeta(mode: InferredDeviceMode, locale: Locale = "zh-CN"): ModeMeta {
  const zh = locale === "zh-CN";
  switch (mode) {
    case "adb":
      return { label: "ADB", shortLabel: "ADB", tone: "info", category: "flashing" };
    case "fastboot":
      return { label: "Fastboot", shortLabel: "Fastboot", tone: "info", category: "flashing" };
    case "qualcomm_edl":
      return { label: "EDL 9008", shortLabel: "EDL 9008", tone: "warning", category: "flashing" };
    case "mtk_brom":
      return { label: "MTK BROM", shortLabel: "MTK BROM", tone: "warning", category: "flashing" };
    case "dfu":
      return { label: "DFU", shortLabel: "DFU", tone: "warning", category: "flashing" };
    case "cdc_serial":
      return {
        label: zh ? "串口 CDC" : "CDC-Serial",
        shortLabel: zh ? "串口" : "Serial",
        tone: "success",
        category: "debug",
      };
    case "jtag_swd":
      return { label: "JTAG / SWD", shortLabel: "JTAG", tone: "success", category: "debug" };
    case "uf2_mass_storage":
      return {
        label: zh ? "UF2 引导" : "UF2 Boot",
        shortLabel: "UF2",
        tone: "info",
        category: "flashing",
      };
    case "mass_storage":
      return {
        label: zh ? "大容量存储" : "Mass Storage",
        shortLabel: zh ? "存储" : "Storage",
        tone: "neutral",
        category: "storage",
      };
    default:
      return { label: "USB", shortLabel: "USB", tone: "neutral", category: "other" };
  }
}

export function getSlotStateMeta(
  state: SlotState,
  locale: Locale = "zh-CN",
): {
  label: string;
  tone: BadgeTone;
  dot: boolean;
} {
  const zh = locale === "zh-CN";
  switch (state) {
    case "attached":
      return { label: zh ? "已挂载" : "Attached", tone: "success", dot: true };
    case "reenumerating":
      return {
        label: zh ? "切换模式重连中..." : "Re-enumerating...",
        tone: "warning",
        dot: true,
      };
    case "waiting_device":
      return { label: zh ? "等待设备接入" : "Waiting Device", tone: "info", dot: true };
    default:
      return { label: zh ? "可挂载" : "Available", tone: "neutral", dot: false };
  }
}

export interface LinkPathSummary {
  kind: "direct" | "derp" | "unknown";
  label: string;
  detail: string;
  tone: BadgeTone;
  region?: string;
}

export function describeLinkPath(
  path: LinkPath | null | undefined,
  rttMs?: number | null,
  locale: Locale = "zh-CN",
): LinkPathSummary {
  const zh = locale === "zh-CN";
  const rttSuffix =
    typeof rttMs === "number" && Number.isFinite(rttMs)
      ? ` · ${rttMs < 10 ? rttMs.toFixed(1) : Math.round(rttMs)} ms`
      : "";

  if (!path) {
    return {
      kind: "unknown",
      label: zh ? "路径探测中" : "Path Pending",
      detail: zh ? "等待对端建链" : "Awaiting peer traffic",
      tone: "neutral",
    };
  }
  if ("direct" in path) {
    return {
      kind: "direct",
      label: `${zh ? "直连 P2P" : "Direct P2P"}${rttSuffix}`,
      detail: path.direct,
      tone: "success",
    };
  }
  const region = path.derp_relay.region;
  return {
    kind: "derp",
    label: `${zh ? "中继 DERP" : "DERP"} (${region})${rttSuffix}`,
    detail: zh ? `经由 ${region} 中继转发` : `Relayed via ${region}`,
    tone: "warning",
    region,
  };
}

export function describeShareMode(
  mode: ShareMode,
  locale: Locale = "zh-CN",
): {
  badge: string;
  detail: string;
  companions: string[];
} {
  const zh = locale === "zh-CN";
  if (mode.mode === "port_sticky") {
    const primary = formatSlotId(mode);
    const companions = formatCompanions(mode);
    return {
      badge: zh ? "物理口锁定" : "Port-Sticky",
      detail: zh ? `物理口 ${primary}` : `Slot ${primary}`,
      companions,
    };
  }
  const vp = formatVidPid(mode.vid, mode.pid);
  return {
    badge: zh ? "VID:PID 匹配" : "VID:PID Match",
    detail: mode.serial ? `${vp} (sn:${mode.serial})` : vp,
    companions: [],
  };
}

/**
 * Extracts the most actionable shell command from a `DoctorReport.remediation`
 * string (preferring backtick-quoted commands like `brew install vfkit` or
 * `winget install dorssel.usbipd-win`), falling back to the full remediation.
 */
export function extractRemediationCommand(remediation: string | null | undefined): string | null {
  if (!remediation) return null;
  const trimmed = remediation.trim();
  if (!trimmed) return null;

  const matches: string[] = [];
  const regex = /`([^`]+)`/g;
  let m: RegExpExecArray | null;
  while ((m = regex.exec(trimmed)) !== null) {
    const candidate = m[1].trim();
    if (candidate.includes(" ") || candidate.startsWith("./") || candidate.startsWith("http")) {
      matches.push(candidate);
    }
  }
  if (matches.length > 0) {
    return matches[0];
  }
  return trimmed;
}

export function formatDoctorTitle(report: DoctorReport, locale: Locale = "zh-CN"): string {
  const zhMap: Record<string, string> = {
    "macos.iokit_usb": "macOS IOKit USB 拓扑枚举",
    "macos.microvm_runtime": "macOS 微型虚拟机运行时（vfkit / Lima / OrbStack）",
    "macos.microvm_image": "macOS 微型虚拟机 Linux 内核与 Initramfs",
    "windows.usbip_win2": "Windows 刷机端虚拟 USB 驱动（usbip-win2）",
    "windows.usbipd_win": "Windows 共享端 USB 捕获助手（usbipd-win）",
    "windows.winusb": "Windows WinUSB 与设备访问",
    "linux.sysfs_usb": "Linux sysfs USB 拓扑识别",
    "linux.vhci_hcd": "Linux 内核虚拟 USB 驱动（vhci_hcd）",
    "linux.udev_permissions": "Linux USB 设备权限（udev）",
  };
  const enMap: Record<string, string> = {
    "macos.iokit_usb": "macOS IOKit USB Enumeration",
    "macos.microvm_runtime": "macOS Micro-VM Runtime (vfkit / Lima / OrbStack)",
    "macos.microvm_image": "macOS Micro-VM Linux Kernel & Initramfs",
    "windows.usbip_win2": "Windows Client Virtual USB Driver (usbip-win2)",
    "windows.usbipd_win": "Windows Host USB Capture Helper (usbipd-win)",
    "windows.winusb": "Windows WinUSB / Device Access",
    "linux.sysfs_usb": "Linux sysfs USB Topology",
    "linux.vhci_hcd": "Linux Kernel Virtual USB Driver (vhci_hcd)",
    "linux.udev_permissions": "Linux USB Device Permissions (udev)",
  };
  const map = locale === "zh-CN" ? zhMap : enMap;
  if (map[report.name]) return map[report.name];
  return report.name
    .replace(/[._-]+/g, " ")
    .replace(/\b\w/g, (ch) => ch.toUpperCase());
}

export function formatTimestamp(ts: number | null, neverLabel = "从未"): string {
  if (!ts) return neverLabel;
  const d = new Date(ts);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const ss = String(d.getSeconds()).padStart(2, "0");
  return `${hh}:${mm}:${ss}`;
}

export function formatOsLabel(osName: string): string {
  switch (osName) {
    case "macos":
      return "macOS";
    case "windows":
      return "Windows";
    case "linux":
      return "Linux";
    default:
      return osName;
  }
}
