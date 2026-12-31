import type {
  DeviceKind,
  DoctorReport,
  DoctorRole,
  HostOs,
  InferredDeviceMode,
  LinkPath,
  Locale,
  MeshPeer,
  PhysicalSlotId,
  PortAddress,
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

export function formatCompactDeviceName(device: UsbDeviceSummary, locale: Locale = "zh-CN"): string {
  const full = formatDeviceName(device, locale);
  if (full.length <= 24) return full;
  // Prefer crisp product name if manufacturer+product is long
  const p = device.product?.trim();
  if (p && p.length <= 24) return p;
  return `${full.slice(0, 22)}…`;
}

export function formatSpeed(speed: UsbSpeed): { short: string; label: string } {
  switch (speed) {
    case "super_plus":
      return { short: "USB 3.2", label: "USB 3.2 (10 Gbps)" };
    case "super":
      return { short: "USB 3.0", label: "USB 3.0 (5 Gbps)" };
    case "high":
      return { short: "USB 2.0", label: "USB 2.0 (480 Mbps)" };
    case "full":
      return { short: "USB 1.1", label: "Full-Speed (12 Mbps)" };
    case "low":
      return { short: "USB 1.0", label: "Low-Speed (1.5 Mbps)" };
    case "wireless":
      return { short: "Wireless", label: "Wireless USB" };
    default:
      return { short: "USB", label: "USB" };
  }
}

export interface ModeBadgeInfo {
  label: string;
  shortLabel: string;
  accent: "sky" | "emerald" | "amber" | "violet" | "slate";
}

export function getModeBadge(mode: InferredDeviceMode, locale: Locale = "zh-CN"): ModeBadgeInfo {
  const zh = locale === "zh-CN";
  switch (mode) {
    case "adb":
      return { label: "ADB", shortLabel: "ADB", accent: "sky" };
    case "fastboot":
      return { label: "Fastboot", shortLabel: "Fastboot", accent: "violet" };
    case "qualcomm_edl":
      return { label: "EDL 9008", shortLabel: "EDL 9008", accent: "amber" };
    case "mtk_brom":
      return { label: "MTK BROM", shortLabel: "BROM", accent: "amber" };
    case "dfu":
      return { label: "DFU", shortLabel: "DFU", accent: "amber" };
    case "cdc_serial":
      return { label: zh ? "串口 CDC" : "Serial", shortLabel: zh ? "串口" : "UART", accent: "emerald" };
    case "jtag_swd":
      return { label: "JTAG / SWD", shortLabel: "JTAG", accent: "emerald" };
    case "uf2_mass_storage":
      return { label: zh ? "UF2 引导" : "UF2 Boot", shortLabel: "UF2", accent: "sky" };
    case "mass_storage":
      return { label: zh ? "存储设备" : "Storage", shortLabel: zh ? "U盘" : "Drive", accent: "slate" };
    default:
      return { label: "USB", shortLabel: "USB", accent: "slate" };
  }
}

/**
 * Infers the best minimalist hardware silhouette icon for the spatial tree
 * from VID/PID, manufacturer/product text, and inferred protocol mode.
 */
export function inferDeviceKind(device: UsbDeviceSummary | null | undefined): DeviceKind {
  if (!device) return "usb";
  const text = `${device.manufacturer ?? ""} ${device.product ?? ""}`.toLowerCase();
  const vid = device.vid & 0xffff;

  if (text.includes("ipad")) return "ipad";
  if (text.includes("iphone") || (vid === 0x05ac && (text.includes("mobile") || device.inferred_mode === "dfu"))) {
    return "iphone";
  }

  // Android / flashing phones
  if (
    device.inferred_mode === "adb" ||
    device.inferred_mode === "fastboot" ||
    device.inferred_mode === "qualcomm_edl" ||
    device.inferred_mode === "mtk_brom" ||
    text.includes("pixel") ||
    text.includes("android") ||
    text.includes("xiaomi") ||
    text.includes("redmi") ||
    text.includes("samsung") ||
    text.includes("oneplus") ||
    text.includes("huawei") ||
    text.includes("oppo") ||
    text.includes("vivo") ||
    vid === 0x18d1 || // Google
    vid === 0x2717 || // Xiaomi
    vid === 0x04e8 || // Samsung
    vid === 0x2a70 // OnePlus
  ) {
    return "android";
  }

  // Embedded dev boards / MCUs (Espressif, STM32, RP2040, Arduino, Nordic)
  if (
    device.inferred_mode === "uf2_mass_storage" ||
    vid === 0x303a || // Espressif ESP32-S3/C3/C6
    vid === 0x2e8a || // Raspberry Pi RP2040/RP2350
    vid === 0x2341 || // Arduino
    vid === 0x1915 || // Nordic
    text.includes("esp32") ||
    text.includes("espressif") ||
    text.includes("stm32") ||
    text.includes("rp2040") ||
    text.includes("pico") ||
    text.includes("arduino") ||
    text.includes("dev") ||
    text.includes("board")
  ) {
    return "board";
  }

  // JTAG / SWD / UART debuggers & USB-serial bridges
  if (
    device.inferred_mode === "jtag_swd" ||
    device.inferred_mode === "cdc_serial" ||
    vid === 0x0403 || // FTDI
    vid === 0x10c4 || // CP210x
    vid === 0x1a86 || // CH340/CH341
    vid === 0x1366 || // SEGGER J-Link
    vid === 0x0483 || // ST-Link
    text.includes("jtag") ||
    text.includes("swd") ||
    text.includes("serial") ||
    text.includes("uart") ||
    text.includes("st-link") ||
    text.includes("dap")
  ) {
    return "debugger";
  }

  if (device.inferred_mode === "mass_storage") {
    return "storage";
  }

  return "usb";
}

export function normalizeHostOs(os: string | undefined | null): HostOs {
  const lower = (os ?? "").toLowerCase();
  if (lower.includes("mac") || lower.includes("darwin")) return "macos";
  if (lower.includes("win")) return "windows";
  return "linux";
}

/**
 * Infers remote peer OS silhouette from hostname or Tailscale tags so Windows
 * flashing rigs display a sleek Windows PC and Macs display a MacBook Air.
 */
export function inferPeerOs(peer: MeshPeer | null | undefined): HostOs {
  if (!peer) return "linux";
  const hay = `${peer.hostname} ${peer.dns_name ?? ""} ${(peer.tags ?? []).join(" ")}`.toLowerCase();
  if (hay.includes("mac") || hay.includes("mbp") || hay.includes("mba") || hay.includes("imac") || hay.includes("osx")) {
    return "macos";
  }
  if (hay.includes("win") || hay.includes("pc") || hay.includes("desktop") || hay.includes("surface") || hay.includes("rog")) {
    return "windows";
  }
  return "linux";
}

export interface LinkTunnelSummary {
  kind: "lan_direct" | "direct" | "derp" | "pending";
  region?: string;
  endpoint?: string;
  rttText?: string;
}

export function describeTunnelLink(
  path: LinkPath | null | undefined,
  rttMs?: number | null,
): LinkTunnelSummary {
  const rttText =
    typeof rttMs === "number" && Number.isFinite(rttMs)
      ? `${rttMs < 10 ? rttMs.toFixed(1) : Math.round(rttMs)} ms`
      : undefined;

  if (!path) {
    return { kind: "pending", rttText };
  }
  if ("lan_direct" in path) {
    return { kind: "lan_direct", endpoint: path.lan_direct, rttText };
  }
  if ("direct" in path) {
    return { kind: "direct", endpoint: path.direct, rttText };
  }
  return { kind: "derp", region: path.derp_relay.region, rttText };
}

export function extractRemediationCommand(remediation: string | null | undefined): string | null {
  if (!remediation) return null;
  const trimmed = remediation.trim();
  if (!trimmed) return null;
  const regex = /`([^`]+)`/g;
  let match: RegExpExecArray | null;
  while ((match = regex.exec(trimmed)) !== null) {
    const candidate = match[1].trim();
    if (candidate.includes(" ") || candidate.startsWith("./") || candidate.startsWith("http")) {
      return candidate;
    }
  }
  return trimmed;
}

export interface ClassifiedDoctorReport extends DoctorReport {
  effectiveRole: DoctorRole;
  effectiveOptional: boolean;
}

/**
 * Classifies both new role-tagged `DoctorReport` items (`#106`) and legacy CLI
 * items cleanly into Host Share vs Client Receive, synthesizing macOS native
 * UART/ADB fast-path visibility if running against an older binary.
 */
export function classifyDoctorReports(
  reports: DoctorReport[],
  hostOs: HostOs,
): {
  hostChecks: ClassifiedDoctorReport[];
  clientChecks: ClassifiedDoctorReport[];
  hostStatus: "ok" | "warn" | "fail";
  clientStatus: "ok" | "fastpath" | "warn" | "fail";
} {
  const hostChecks: ClassifiedDoctorReport[] = [];
  const clientChecks: ClassifiedDoctorReport[] = [];

  for (const r of reports) {
    const name = r.name.toLowerCase();
    let role: DoctorRole = r.role ?? "common";
    if (!r.role) {
      if (
        name.includes(".host.") ||
        name === "macos.iokit_usb" ||
        name.includes("usbipd") ||
        name.includes("winusb") ||
        name.includes("udev") ||
        name.includes("usbfs") ||
        name.includes("sysfs")
      ) {
        role = "host_share";
      } else if (
        name.includes(".client.") ||
        name.includes("microvm") ||
        name.includes("vhci") ||
        name.includes("usbip_win2") ||
        name.includes("fastpath")
      ) {
        role = "client_receive";
      }
    }

    const optional =
      typeof r.optional === "boolean"
        ? r.optional
        : name.includes("microvm");

    const item: ClassifiedDoctorReport = {
      ...r,
      effectiveRole: role,
      effectiveOptional: optional,
    };

    if (role === "host_share") {
      hostChecks.push(item);
    } else if (role === "client_receive") {
      clientChecks.push(item);
    } else {
      hostChecks.push(item);
      clientChecks.push(item);
    }
  }

  // When talking to an older macOS binary that only emits `macos.iokit_usb` +
  // `macos.microvm_*`, surface the native zero-VM UART/ADB fast-path check so
  // users clearly see what already works out of the box on Client Receive!
  const hasExplicitFastpath = clientChecks.some((c) => c.name === "macos.client.fastpath");
  const hasLegacyIokitOk = hostChecks.some(
    (c) => (c.name === "macos.iokit_usb" || c.name === "macos.host.iokit_usb") && c.status === "ok",
  );
  if (hostOs === "macos" && !hasExplicitFastpath && hasLegacyIokitOk) {
    clientChecks.unshift({
      name: "macos.client.fastpath",
      status: "ok",
      summary: "Native zero-VM UART serial PTY & ADB TCP forwarding ready",
      role: "client_receive",
      optional: false,
      effectiveRole: "client_receive",
      effectiveOptional: false,
    });
  }

  const hostStatus: "ok" | "warn" | "fail" = hostChecks.some((c) => c.status === "fail")
    ? "fail"
    : hostChecks.some((c) => c.status === "warn" && !c.effectiveOptional)
      ? "warn"
      : "ok";

  const requiredClientFails = clientChecks.some(
    (c) => !c.effectiveOptional && c.status === "fail",
  );
  const requiredClientWarns = clientChecks.some(
    (c) => !c.effectiveOptional && c.status === "warn",
  );
  const optionalClientPending = clientChecks.some(
    (c) => c.effectiveOptional && c.status !== "ok",
  );

  let clientStatus: "ok" | "fastpath" | "warn" | "fail" = "ok";
  if (requiredClientFails) {
    clientStatus = "fail";
  } else if (requiredClientWarns) {
    clientStatus = "warn";
  } else if (optionalClientPending) {
    clientStatus = "fastpath";
  }

  return { hostChecks, clientChecks, hostStatus, clientStatus };
}
