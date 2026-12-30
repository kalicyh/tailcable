import type {
  BadgeTone,
  DoctorReport,
  InferredDeviceMode,
  LinkPath,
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

export function formatDeviceName(device: UsbDeviceSummary): string {
  const m = device.manufacturer?.trim();
  const p = device.product?.trim();
  if (m && p) {
    return p.toLowerCase().startsWith(m.toLowerCase()) ? p : `${m} ${p}`;
  }
  if (p) return p;
  if (m) return m;
  return `USB Device (${formatVidPid(device.vid, device.pid)})`;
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
      return { short: "USB", label: "Unknown speed", isSuper: false };
  }
}

export interface ModeMeta {
  label: string;
  shortLabel: string;
  tone: BadgeTone;
  category: "flashing" | "debug" | "storage" | "other";
}

export function getModeMeta(mode: InferredDeviceMode): ModeMeta {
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
      return { label: "CDC-Serial", shortLabel: "Serial", tone: "success", category: "debug" };
    case "jtag_swd":
      return { label: "JTAG / SWD", shortLabel: "JTAG", tone: "success", category: "debug" };
    case "uf2_mass_storage":
      return { label: "UF2 Boot", shortLabel: "UF2", tone: "info", category: "flashing" };
    case "mass_storage":
      return { label: "Mass Storage", shortLabel: "Storage", tone: "neutral", category: "storage" };
    default:
      return { label: "USB", shortLabel: "USB", tone: "neutral", category: "other" };
  }
}

export function getSlotStateMeta(state: SlotState): {
  label: string;
  tone: BadgeTone;
  dot: boolean;
} {
  switch (state) {
    case "attached":
      return { label: "Attached", tone: "success", dot: true };
    case "reenumerating":
      return { label: "Re-enumerating...", tone: "warning", dot: true };
    case "waiting_device":
      return { label: "Waiting Device", tone: "info", dot: true };
    default:
      return { label: "Available", tone: "neutral", dot: false };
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
): LinkPathSummary {
  const rttSuffix =
    typeof rttMs === "number" && Number.isFinite(rttMs)
      ? ` · ${rttMs < 10 ? rttMs.toFixed(1) : Math.round(rttMs)} ms`
      : "";

  if (!path) {
    return {
      kind: "unknown",
      label: "Path Pending",
      detail: "Awaiting peer traffic",
      tone: "neutral",
    };
  }
  if ("direct" in path) {
    return {
      kind: "direct",
      label: `Direct P2P${rttSuffix}`,
      detail: path.direct,
      tone: "success",
    };
  }
  const region = path.derp_relay.region;
  return {
    kind: "derp",
    label: `DERP (${region})${rttSuffix}`,
    detail: `Relayed via ${region}`,
    tone: "warning",
    region,
  };
}

export function describeShareMode(mode: ShareMode): {
  badge: string;
  detail: string;
  companions: string[];
} {
  if (mode.mode === "port_sticky") {
    const primary = formatSlotId(mode);
    const companions = formatCompanions(mode);
    return {
      badge: "Port-Sticky",
      detail: `Slot ${primary}`,
      companions,
    };
  }
  const vp = formatVidPid(mode.vid, mode.pid);
  return {
    badge: "VID:PID Match",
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

export function formatDoctorTitle(report: DoctorReport): string {
  const map: Record<string, string> = {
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
  if (map[report.name]) return map[report.name];
  return report.name
    .replace(/[._-]+/g, " ")
    .replace(/\b\w/g, (ch) => ch.toUpperCase());
}

export function formatTimestamp(ts: number | null): string {
  if (!ts) return "Never";
  const d = new Date(ts);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  const ss = String(d.getSeconds()).padStart(2, "0");
  return `${hh}:${mm}:${ss}`;
}
