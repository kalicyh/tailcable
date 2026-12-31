import React from "react";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "../App";
import type { TailCableBridge } from "../lib/bridge";
import { getMacOsHostRestrictionHint, localizeDaemonError } from "../lib/i18n";
import type {
  AttachSlotRequest,
  DoctorFixAction,
  DoctorFixPreview,
  DoctorReport,
  FixExitEvent,
  FixLogEvent,
  LanDiscoverPayload,
  LanPairingCode,
  LocalAttachmentInfo,
  LocalUsbDeviceInfo,
  MeshPeer,
  PairedLanPeer,
  PendingLanPairRequest,
  SharedSlotInfo,
  SharePortRequest,
  StatusPayload,
} from "../lib/types";

const LOCAL_ESP32: LocalUsbDeviceInfo = {
  busid: "00-1",
  slot: {
    bus_id: "00",
    port_chain: [1],
    companion_ports: [{ bus_id: "00", port_chain: [2] }],
  },
  device: {
    vid: 0x303a,
    pid: 0x1001,
    manufacturer: "Espressif",
    product: "USB JTAG/serial debug unit",
    serial: "EC:D6:1B:36:EC:20",
    speed: "full",
    device_class: 239,
    device_subclass: 2,
    device_protocol: 1,
    inferred_mode: "jtag_swd",
  },
  shared: false,
};

const REMOTE_PIXEL_SLOT: SharedSlotInfo = {
  slot_id: "1-2.3",
  share_mode: {
    mode: "port_sticky",
    bus_id: "1",
    port_chain: [2, 3],
    companion_ports: [{ bus_id: "2", port_chain: [3] }],
  },
  policy: {
    allow_peers: ["macbook-air-m4"],
    allow_tags: [],
    exclusive: true,
  },
  state: "available",
  busid: "1-2.3",
  current_device: {
    vid: 0x18d1,
    pid: 0x4ee7,
    manufacturer: "Google",
    product: "Pixel 9 Pro",
    serial: "41221FDKD00123",
    speed: "super",
    device_class: 0,
    device_subclass: 0,
    device_protocol: 0,
    inferred_mode: "adb",
  },
};

const MACOS_ROLE_SPLIT_DOCTOR: DoctorReport[] = [
  {
    name: "macos.host.iokit_usb",
    role: "host_share",
    optional: false,
    status: "ok",
    summary:
      "IOKit USB access ready (1 device(s) visible) — sharing local phones and dev-boards to Windows/Linux works natively with zero extra drivers or VM",
  },
  {
    name: "macos.client.fastpath",
    role: "client_receive",
    optional: false,
    status: "ok",
    summary: "Native zero-VM UART serial PTY (/tmp/tailcable-tty-*) & ADB TCP forwarding ready",
  },
  {
    name: "macos.client.microvm_runtime",
    role: "client_receive",
    optional: true,
    status: "warn",
    summary:
      "No Linux Micro-VM runtime detected (`vfkit`, `orbctl`, or `limactl`). Optional: only needed when flashing remote Fastboot/DFU/EDL devices directly from macOS.",
    remediation:
      "Install vfkit (recommended lightweight Apple Virtualization.framework runner): `brew install vfkit` (or fallback: `brew install lima` / `brew install --cask orbstack`).",
  },
  {
    name: "macos.client.microvm_image",
    role: "client_receive",
    optional: true,
    status: "warn",
    summary:
      "vfkit Micro-VM kernel/initramfs not built yet in /Users/demo/.local/share/tailcable/vm",
    remediation:
      "Run `./scripts/build-macos-microvm.sh` to build the minimal Linux kernel (CONFIG_USBIP_VHCI_HCD=y) and Alpine initramfs.",
  },
];

interface MockBridgeOptions {
  hostOs?: string;
  status?: StatusPayload | null;
  localDevices?: LocalUsbDeviceInfo[];
  remoteSlots?: SharedSlotInfo[];
  doctor?: DoctorReport[];
  lanDiscover?: LanDiscoverPayload;
  pendingPairs?: PendingLanPairRequest[];
  fixPreviews?: Partial<Record<DoctorFixAction, DoctorFixPreview>>;
}

function createMockBridge(opts: MockBridgeOptions = {}) {
  let currentStatus: StatusPayload | null = opts.status ?? null;
  const localDevices = opts.localDevices ?? [LOCAL_ESP32];
  const remoteSlots = opts.remoteSlots ?? [];
  const doctor = opts.doctor ?? MACOS_ROLE_SPLIT_DOCTOR;
  const lanDiscoverData: LanDiscoverPayload = opts.lanDiscover ?? {
    peers: [],
    local_ips: ["192.168.1.10"],
    pair_port: 32412,
    pending_requests: opts.pendingPairs ?? [],
  };

  const sharePort = vi.fn(async (req: SharePortRequest): Promise<SharedSlotInfo> => {
    const slot: SharedSlotInfo = {
      slot_id: req.port,
      share_mode: { mode: "port_sticky", bus_id: "00", port_chain: [1] },
      policy: {
        allow_peers: req.allowPeers,
        allow_tags: req.allowTags,
        exclusive: req.exclusive,
      },
      state: "available",
      current_device: LOCAL_ESP32.device,
    };
    if (currentStatus) {
      currentStatus = {
        ...currentStatus,
        shared_slots: [...currentStatus.shared_slots, slot],
      };
    }
    return slot;
  });

  const unshare = vi.fn(async (slotId: string) => {
    if (currentStatus) {
      currentStatus = {
        ...currentStatus,
        shared_slots: currentStatus.shared_slots.filter((s) => s.slot_id !== slotId),
      };
    }
  });

  const attach = vi.fn(async (req: AttachSlotRequest): Promise<LocalAttachmentInfo> => {
    const att: LocalAttachmentInfo = {
      attachment_id: `${req.peer}/${req.slotId}`,
      peer_addr: req.peer,
      slot_id: req.slotId,
      lease_id: "lease-1",
      sticky: req.sticky,
      state: "attached",
    };
    if (currentStatus) {
      currentStatus = {
        ...currentStatus,
        attachments: [...currentStatus.attachments, att],
      };
    }
    return att;
  });

  const detach = vi.fn(async (attachmentId: string) => {
    if (currentStatus) {
      currentStatus = {
        ...currentStatus,
        attachments: currentStatus.attachments.filter((a) => a.attachment_id !== attachmentId),
      };
    }
  });

  const openExternalUrl = vi.fn(async () => undefined);
  const openStorageMount = vi.fn(async () => undefined);
  const minimizeWindow = vi.fn(async () => undefined);
  let maximizedState = false;
  const toggleMaximizeWindow = vi.fn(async () => {
    maximizedState = !maximizedState;
  });
  const closeWindow = vi.fn(async () => undefined);
  const isWindowMaximized = vi.fn(async () => maximizedState);
  const setBridgeConfig = vi.fn(
    async () => "/Applications/TailCable.app/Contents/Resources/bin/tailcable",
  );
  const lanRequestPair = vi.fn(
    async (target: string): Promise<PairedLanPeer> => ({
      node_id: "lan-win11",
      hostname: "Win11-PC",
      os: "windows",
      last_ip: target.split(":")[0] || "192.168.1.42",
      control_port: 32410,
      data_port: 32400,
    }),
  );
  const lanApprovePair = vi.fn(async () => undefined);
  const lanRejectPair = vi.fn(async () => undefined);
  const lanGenerateCode = vi.fn(
    async (): Promise<LanPairingCode> => ({
      code: "482917",
      expires_at_unix_ms: Date.now() + 300_000,
      lan_ips: ["192.168.1.10"],
      pair_port: 32412,
    }),
  );
  const lanPairWithCode = vi.fn(
    async (_target: string, _code: string): Promise<PairedLanPeer> => ({
      node_id: "lan-linux",
      hostname: "linux-box",
      os: "linux",
      last_ip: "192.168.1.55",
      control_port: 32410,
      data_port: 32400,
    }),
  );
  const lanUnpair = vi.fn(async () => undefined);

  let capturedHandlers: Parameters<TailCableBridge["subscribeDaemonEvents"]>[0] | null = null;
  let capturedFixHandlers: Parameters<NonNullable<TailCableBridge["subscribeFixEvents"]>>[0] | null =
    null;
  const spawnDaemon = vi.fn(async () => ({ pid: 4242, binary: "/usr/local/bin/tailcable" }));
  const defaultFixPreviews: Record<DoctorFixAction, DoctorFixPreview> = {
    macos_install_vfkit: {
      action: "macos_install_vfkit",
      available: true,
      unavailableReason: null,
      commandDisplay: "/opt/homebrew/bin/brew install vfkit",
      program: "/opt/homebrew/bin/brew",
      args: ["install", "vfkit"],
      targetDir: null,
      requiresNote: null,
    },
    macos_build_microvm: {
      action: "macos_build_microvm",
      available: true,
      unavailableReason: null,
      commandDisplay:
        "/bin/bash /Applications/TailCable.app/Contents/Resources/scripts/build-macos-microvm.sh",
      program: "/bin/bash",
      args: ["/Applications/TailCable.app/Contents/Resources/scripts/build-macos-microvm.sh"],
      targetDir: "/Users/demo/.local/share/tailcable/vm",
      requiresNote: "docker_or_podman",
    },
    windows_install_usbipd: {
      action: "windows_install_usbipd",
      available: true,
      unavailableReason: null,
      commandDisplay:
        "winget install --exact --id dorssel.usbipd-win --accept-package-agreements --accept-source-agreements",
      program: "winget",
      args: [
        "install",
        "--exact",
        "--id",
        "dorssel.usbipd-win",
        "--accept-package-agreements",
        "--accept-source-agreements",
      ],
      targetDir: null,
      requiresNote: null,
    },
    linux_load_vhci: {
      action: "linux_load_vhci",
      available: true,
      unavailableReason: null,
      commandDisplay: "/usr/bin/pkexec modprobe vhci-hcd",
      program: "/usr/bin/pkexec",
      args: ["modprobe", "vhci-hcd"],
      targetDir: null,
      requiresNote: null,
    },
  };
  const previewDoctorFix = vi.fn(async (action: DoctorFixAction): Promise<DoctorFixPreview> => {
    return opts.fixPreviews?.[action] ?? defaultFixPreviews[action];
  });
  const runDoctorFix = vi.fn(async (action: DoctorFixAction) => ({
    action,
    pid: 9001,
    commandDisplay: (opts.fixPreviews?.[action] ?? defaultFixPreviews[action]).commandDisplay,
  }));
  const cancelDoctorFix = vi.fn(async () => undefined);
  const doctorFn = vi.fn(async () => doctor);

  const bridge: TailCableBridge = {
    getHostInfo: vi.fn(async () => ({
      os: opts.hostOs ?? "macos",
      arch: opts.hostOs === "windows" ? "x86_64" : "aarch64",
      hostname: opts.hostOs === "windows" ? "Win11-Host" : "MacBook Air M4",
      resolved_binary: "/Applications/TailCable.app/Contents/Resources/bin/tailcable",
    })),
    setBridgeConfig,
    setWindowTheme: vi.fn(async () => undefined),
    doctor: doctorFn,
    listLocal: vi.fn(async () => localDevices),
    status: vi.fn(async () => currentStatus),
    peers: vi.fn(async () => currentStatus?.mesh.peers ?? []),
    remoteList: vi.fn(async () => remoteSlots),
    sharePort,
    unshare,
    attach,
    detach,
    down: vi.fn(async () => {
      currentStatus = null;
    }),
    spawnDaemon,
    openExternalUrl,
    openStorageMount,
    minimizeWindow,
    toggleMaximizeWindow,
    closeWindow,
    isWindowMaximized,
    subscribeDaemonEvents: vi.fn(async (handlers) => {
      capturedHandlers = handlers;
      return () => undefined;
    }),
    lanDiscover: vi.fn(async () => lanDiscoverData),
    lanPendingPairs: vi.fn(async () => ({
      requests: lanDiscoverData.pending_requests ?? opts.pendingPairs ?? [],
      outgoing: null,
    })),
    lanRequestPair,
    lanApprovePair,
    lanRejectPair,
    lanGenerateCode,
    lanPairWithCode,
    lanUnpair,
    previewDoctorFix,
    runDoctorFix,
    cancelDoctorFix,
    subscribeFixEvents: vi.fn(async (handlers) => {
      capturedFixHandlers = handlers;
      return () => undefined;
    }),
  };

  return {
    bridge,
    doctorFn,
    sharePort,
    unshare,
    attach,
    detach,
    openExternalUrl,
    openStorageMount,
    minimizeWindow,
    toggleMaximizeWindow,
    closeWindow,
    isWindowMaximized,
    setBridgeConfig,
    lanRequestPair,
    lanApprovePair,
    lanRejectPair,
    lanGenerateCode,
    lanPairWithCode,
    lanUnpair,
    previewDoctorFix,
    runDoctorFix,
    cancelDoctorFix,
    spawnDaemon,
    emitDaemonExit: (code: number | null, error?: string | null) => {
      capturedHandlers?.onExit(code, error);
    },
    emitFixLog: (event: FixLogEvent) => {
      capturedFixHandlers?.onLog(event);
    },
    emitFixExit: (event: FixExitEvent) => {
      capturedFixHandlers?.onExit(event);
    },
  };
}

function makePairedStatus(peerOverrides: Partial<MeshPeer> = {}): StatusPayload {
  const peer: MeshPeer = {
    node_id: "node-win",
    hostname: "win-flasher",
    tailnet_ips: ["100.64.0.22"],
    online: true,
    link_path: { direct: "192.168.1.44:41641" },
    rtt_ms: 11,
    ...peerOverrides,
  };
  return {
    mesh: {
      backend_state: "Running",
      running: true,
      self_node: {
        node_id: "node-mac",
        hostname: "MacBook Air M4",
        tailnet_ips: ["100.64.0.10"],
        online: true,
      },
      peers: [peer],
    },
    shared_slots: [],
    attachments: [],
  };
}

function simulateDragBetween(sourceEl: Element, targetEl: Element) {
  fireEvent.pointerDown(sourceEl, { button: 0, clientX: 100, clientY: 200 });
  fireEvent.pointerMove(targetEl, { clientX: 520, clientY: 220 });
  fireEvent.pointerUp(targetEl, { clientX: 520, clientY: 220 });
}

describe("TailCable Spatial Desktop UI", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("defaults to Simplified Chinese with zero Demo Preview UI and switches to English cleanly", async () => {
    const { bridge } = createMockBridge({ status: null });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    await waitFor(() => {
      expect(screen.getByText("MacBook Air M4")).toBeInTheDocument();
    });

    expect(screen.getByText("等待配对电脑")).toBeInTheDocument();
    expect(screen.getByTestId("device-node-00-1")).toBeInTheDocument();
    expect(screen.queryByText(/Demo Preview|演示模式/i)).not.toBeInTheDocument();

    // Open Liquid Glass floating Settings modal and switch to English
    fireEvent.click(screen.getByTestId("open-settings-btn"));
    const modal = screen.getByTestId("settings-drawer");
    expect(modal).toBeInTheDocument();
    // Zero native HTML checkboxes anywhere in Settings
    expect(modal.querySelectorAll('input[type="checkbox"]').length).toBe(0);

    fireEvent.click(screen.getByTestId("locale-en-US"));

    await waitFor(() => {
      expect(screen.getByText("Waiting for Paired Computer")).toBeInTheDocument();
    });
  });

  it("opens compact floating Device Popover on click with VID:PID and USB2/3 companion ports", async () => {
    const { bridge } = createMockBridge({ status: null });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    const node = await screen.findByTestId("device-node-00-1");
    fireEvent.pointerDown(node, { button: 0, clientX: 120, clientY: 200 });
    fireEvent.pointerUp(node, { clientX: 120, clientY: 200 });

    const popover = await screen.findByTestId("device-popover");
    expect(popover).toHaveTextContent("303a:1001");
    expect(popover).toHaveTextContent("00-1");
    expect(popover).toHaveTextContent("00-2");
    expect(popover).toHaveTextContent("EC:D6:1B:36:EC:20");
  });

  it("renders paired dual-host spatial trees with tunnel arc and supports bidirectional drag-and-drop", async () => {
    const { bridge, sharePort, unshare, attach, detach } = createMockBridge({
      status: makePairedStatus(),
      remoteSlots: [REMOTE_PIXEL_SLOT],
    });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    await waitFor(() => {
      expect(screen.getByTestId("host-tree-remote")).toBeInTheDocument();
      expect(screen.getByTestId("device-node-1-2.3")).toBeInTheDocument();
    });

    expect(screen.getByTestId("tunnel-health-pill")).toHaveTextContent("P2P 直连 · 11 ms");

    // 1. Drag local Espressif board Left -> Right onto win-flasher
    const localNode = screen.getByTestId("device-node-00-1");
    const remoteTree = screen.getByTestId("host-tree-remote");
    simulateDragBetween(localNode, remoteTree);

    await waitFor(() => {
      expect(sharePort).toHaveBeenCalledWith({
        port: "00-1",
        allowPeers: ["win-flasher"],
        allowTags: [],
        exclusive: true,
      });
    });

    await waitFor(() => {
      expect(screen.getByText("来自本机 · 物理口锁定")).toBeInTheDocument();
    });
    const sharedDockedNode = screen.getByTestId("device-node-00-1");
    const localTree = screen.getByTestId("host-tree-local");
    simulateDragBetween(sharedDockedNode, localTree);

    await waitFor(() => {
      expect(unshare).toHaveBeenCalledWith("00-1");
    });

    // 2. Drag remote Pixel 9 Pro Right -> Left onto MacBook Air to attach --sticky!
    const remoteNode = screen.getByTestId("device-node-1-2.3");
    simulateDragBetween(remoteNode, localTree);

    await waitFor(() => {
      expect(attach).toHaveBeenCalledWith({
        peer: "win-flasher",
        slotId: "1-2.3",
        sticky: true,
      });
    });

    await waitFor(() => {
      expect(screen.getByText("远程接入 · 防断连")).toBeInTheDocument();
    });
    const attachedNode = screen.getByTestId("device-node-1-2.3");
    simulateDragBetween(attachedNode, remoteTree);

    await waitFor(() => {
      expect(detach).toHaveBeenCalledWith("win-flasher/1-2.3");
    });
  });

  it("enforces least-privilege ACL: blocks drag-to-share when Solo or peer is offline (zero wildcard shares)", async () => {
    const onlineNoPeers: StatusPayload = {
      mesh: {
        backend_state: "Running",
        running: true,
        self_node: {
          node_id: "node-mac",
          hostname: "MacBook Air M4",
          tailnet_ips: ["100.64.0.10"],
          online: true,
        },
        peers: [],
      },
      shared_slots: [],
      attachments: [],
    };
    const mockA = createMockBridge({ status: onlineNoPeers });
    const viewA = render(<App bridge={mockA.bridge} pollIntervalMs={0} />);

    const localNodeA = await screen.findByTestId("device-node-00-1");
    const portalA = screen.getByTestId("peer-portal");
    simulateDragBetween(localNodeA, portalA);

    await waitFor(() => {
      expect(screen.getByTestId("floating-toast")).toHaveTextContent("最小权限");
    });
    expect(mockA.sharePort).not.toHaveBeenCalled();
    viewA.unmount();

    const mockB = createMockBridge({
      status: makePairedStatus({ online: false, link_path: null }),
    });
    render(<App bridge={mockB.bridge} pollIntervalMs={0} />);

    // Offline peer is not auto-selected; click its muted top-bar pill to inspect it
    const offlinePill = await screen.findByTestId("peer-pill-win-flasher");
    fireEvent.click(offlinePill);

    const localNodeB = await screen.findByTestId("device-node-00-1");
    const remoteTreeB = await screen.findByTestId("host-tree-remote");
    simulateDragBetween(localNodeB, remoteTreeB);

    await waitFor(() => {
      expect(screen.getByTestId("floating-toast")).toHaveTextContent("当前离线");
    });
    expect(mockB.sharePort).not.toHaveBeenCalled();
  });

  it("does not auto-select an offline paired LAN peer, shows muted pill + disconnected arc when clicked, and supports 1-click unpair", async () => {
    const offlineLanStatus = makePairedStatus({
      node_id: "lan-stale102",
      hostname: "Win11-Lab",
      tailnet_ips: ["192.168.9.102"],
      online: false,
      link_path: null,
      rtt_ms: null,
      tags: ["lan:paired"],
    });
    const { bridge, lanUnpair } = createMockBridge({ status: offlineLanStatus });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    // Wait for status to load: Solo peer portal remains shown (offline peer is NOT auto-selected!)
    const pill = await screen.findByTestId("peer-pill-Win11-Lab");
    expect(pill).toHaveTextContent("离线");
    expect(screen.getByTestId("peer-portal")).toBeInTheDocument();
    expect(screen.queryByTestId("host-tree-remote")).not.toBeInTheDocument();

    // Explicitly click the offline peer pill -> shows dimmed offline host + "未连接" arc + 1-click unpair
    fireEvent.click(pill);
    expect(await screen.findByTestId("host-tree-remote")).toBeInTheDocument();
    expect(screen.getByTestId("tunnel-health-pill")).toHaveTextContent("未连接");
    expect(screen.getByTestId("tunnel-health-pill")).not.toHaveTextContent("局域网直连");
    expect(screen.getByTestId("remote-peer-offline-state")).toHaveTextContent(
      "对方当前不在线或不在同一局域网",
    );

    // 1-click remove stale paired LAN device
    fireEvent.click(screen.getByTestId("offline-peer-unpair-btn"));
    await waitFor(() => {
      expect(lanUnpair).toHaveBeenCalledWith("lan-stale102");
    });
  });

  it("shows clean Support Matrix pill in top bar (zero dots when ready), opens 6-row cross-platform matrix directly, and expands runtime details on click", async () => {
    const writeText = vi.fn(async () => undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    const { bridge } = createMockBridge({ status: null });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    const topBtn = await screen.findByTestId("open-doctor-btn");
    expect(topBtn).toHaveTextContent("支持矩阵");
    // No missing required driver on macOS -> zero alert dots on the calm top bar button
    expect(screen.queryByTestId("matrix-driver-alert-dot")).not.toBeInTheDocument();

    fireEvent.click(topBtn);

    const modal = await screen.findByTestId("doctor-drawer");
    // Verify pinned header + scrollable body + viewport-clamped height
    expect(modal.className).toContain("max-h-[calc(100vh-72px)]");
    expect(screen.getByTestId("doctor-modal-header").className).toContain("shrink-0");
    expect(screen.getByTestId("doctor-modal-body").className).toContain("min-h-0");
    expect(screen.getByTestId("doctor-modal-body").className).toContain("overflow-y-auto");

    // Matrix-first view shows all 6 rows + current OS pill + 3-card interop strip directly
    expect(screen.getByTestId("support-matrix-table")).toBeInTheDocument();
    expect(screen.getByTestId("matrix-row-adb")).toHaveTextContent("零虚拟机直通");
    expect(screen.getByTestId("matrix-row-flashing")).toHaveTextContent("内置微虚拟机");
    expect(screen.getByTestId("matrix-row-boards")).toHaveTextContent("原生 PTY");
    expect(screen.getByTestId("matrix-row-storage-rw")).toHaveTextContent(
      "自动 WebDAV 文件直挂（免驱动）",
    );
    expect(screen.getByTestId("matrix-row-storage-rw")).toHaveTextContent(
      "免驱动内核 NFSv3 极速直挂",
    );
    expect(screen.getByTestId("matrix-row-storage-format")).toHaveTextContent(
      "Linux 原生 / Win 需 usbipd-win",
    );
    expect(screen.getByTestId("matrix-row-storage-format")).toHaveTextContent("SIP 内核独占");
    expect(screen.getByTestId("matrix-row-hid")).toHaveTextContent("SIP 内核独占");
    expect(screen.getByTestId("support-matrix-interop")).toHaveTextContent("Mac ↔ Win/Linux");
    expect(screen.getByTestId("matrix-current-os-pill")).toHaveTextContent("当前系统");

    // On macOS without missing required drivers, local runtime accordion defaults to COLLAPSED
    expect(screen.getByTestId("runtime-accordion")).toHaveTextContent(
      "本机运行环境已就绪（macOS · 全内置开箱即用）",
    );
    expect(screen.queryByTestId("runtime-accordion-body")).not.toBeInTheDocument();

    // Expanding runtime accordion reveals 100% localized Chinese checks + copyable real commands
    fireEvent.click(screen.getByTestId("runtime-accordion-toggle"));
    const runtimeBody = await screen.findByTestId("runtime-accordion-body");
    expect(runtimeBody).toHaveTextContent("串口 / ADB / U 盘原生快通路（零虚拟机）");
    expect(runtimeBody).toHaveTextContent("按需扩展");

    // Zero raw English backend strings AND zero broken relative ./scripts/ paths leaked in Chinese mode
    expect(modal.textContent).not.toContain("IOKit USB access ready");
    expect(modal.textContent).not.toContain("No Linux Micro-VM runtime detected");
    expect(modal.textContent).not.toContain("./scripts/build-macos-microvm.sh");

    // Copy real resolved command for vfkit (from previewDoctorFix)
    fireEvent.click(screen.getByTestId("copy-fix-macos.client.microvm_runtime"));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith("/opt/homebrew/bin/brew install vfkit");
    });

    // Copy real resolved command for microvm build (absolute bundled script, never ./scripts/...)
    fireEvent.click(screen.getByTestId("copy-fix-macos.client.microvm_image"));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith(
        "/bin/bash /Applications/TailCable.app/Contents/Resources/scripts/build-macos-microvm.sh",
      );
    });
  });

  it("auto-expands runtime accordion and shows single amber dot when a required driver is missing (e.g. Linux vhci_hcd), preserving 1-click assisted fix flow", async () => {
    const linuxMissingVhciDoctor: DoctorReport[] = [
      {
        name: "linux.host.usbfs_perms",
        role: "host_share",
        optional: false,
        status: "ok",
        summary: "usbfs ready",
      },
      {
        name: "linux.client.vhci_hcd",
        role: "client_receive",
        optional: false,
        status: "fail",
        summary: "vhci_hcd kernel module not loaded",
        remediation: "sudo modprobe vhci-hcd",
      },
    ];
    const { bridge, doctorFn, previewDoctorFix, runDoctorFix, emitFixLog, emitFixExit } =
      createMockBridge({ hostOs: "linux", status: null, doctor: linuxMissingVhciDoctor });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    // Required driver missing -> top bar displays single subtle amber alert dot
    expect(await screen.findByTestId("matrix-driver-alert-dot")).toBeInTheDocument();

    fireEvent.click(screen.getByTestId("open-doctor-btn"));

    // Runtime accordion AUTO-EXPANDS immediately when a required driver is missing
    const runtimeBody = await screen.findByTestId("runtime-accordion-body");
    expect(runtimeBody).toHaveTextContent("Linux 内核虚拟 USB 驱动（vhci_hcd）");

    // Click primary action "一键加载 vhci_hcd" -> opens inline confirmation without auto-running
    fireEvent.click(screen.getByTestId("fix-action-linux.client.vhci_hcd"));
    const confirmCard = await screen.findByTestId("doctor-fix-confirm");
    expect(previewDoctorFix).toHaveBeenCalledWith("linux_load_vhci");
    expect(confirmCard).toHaveTextContent("/usr/bin/pkexec modprobe vhci-hcd");
    expect(runDoctorFix).not.toHaveBeenCalled();

    // User clicks 确认执行 -> runs fix & streams live logs
    const doctorCallsBefore = doctorFn.mock.calls.length;
    fireEvent.click(screen.getByTestId("doctor-fix-confirm-run"));
    await waitFor(() => {
      expect(runDoctorFix).toHaveBeenCalledWith("linux_load_vhci");
    });

    act(() => {
      emitFixLog({
        action: "linux_load_vhci",
        stream: "stdout",
        line: "Loaded vhci-hcd cleanly",
      });
    });
    expect(await screen.findByTestId("doctor-fix-console")).toHaveTextContent(
      "Loaded vhci-hcd cleanly",
    );

    // Fix completes -> refreshes runtime status automatically and displays success toast
    act(() => {
      emitFixExit({
        action: "linux_load_vhci",
        success: true,
        exitCode: 0,
        error: null,
      });
    });
    await waitFor(() => {
      expect(doctorFn.mock.calls.length).toBeGreaterThan(doctorCallsBefore);
      expect(screen.getByText("环境组件配置已完成，已自动刷新运行环境状态")).toBeInTheDocument();
    });

    // Missing prerequisite test (no pkexec -> disables 确认执行 and explains clearly)
    previewDoctorFix.mockResolvedValueOnce({
      action: "linux_load_vhci",
      available: false,
      unavailableReason: "pkexec_missing",
      commandDisplay: "sudo modprobe vhci-hcd",
      program: "pkexec",
      args: ["modprobe", "vhci-hcd"],
      targetDir: null,
      requiresNote: "pkexec",
    });

    fireEvent.click(screen.getByTestId("fix-action-linux.client.vhci_hcd"));
    const prereqWarn = await screen.findByTestId("doctor-fix-prereq-warning");
    expect(prereqWarn).toHaveTextContent("pkexec");
    expect(screen.getByTestId("doctor-fix-confirm-run")).toBeDisabled();
  });

  it("keeps macOS runtime accordion collapsed and calm when all 4 bundled checks are OK", async () => {
    const allOkMacosDoctor: DoctorReport[] = [
      {
        name: "macos.host.iokit_usb",
        role: "host_share",
        optional: false,
        status: "ok",
        summary: "IOKit USB access ready (1 device(s) visible)",
      },
      {
        name: "macos.client.fastpath",
        role: "client_receive",
        optional: false,
        status: "ok",
        summary: "Native zero-VM UART & ADB ready",
      },
      {
        name: "macos.client.microvm_runtime",
        role: "client_receive",
        optional: true,
        status: "ok",
        summary: "Bundled vfkit ready",
      },
      {
        name: "macos.client.microvm_image",
        role: "client_receive",
        optional: true,
        status: "ok",
        summary: "Bundled ARM64 Linux kernel & initramfs ready",
      },
    ];
    const { bridge } = createMockBridge({ status: null, doctor: allOkMacosDoctor });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    fireEvent.click(await screen.findByTestId("open-doctor-btn"));

    expect(screen.queryByTestId("matrix-driver-alert-dot")).not.toBeInTheDocument();
    expect(await screen.findByTestId("runtime-accordion")).toHaveTextContent(
      "本机运行环境已就绪（macOS · 全内置开箱即用）",
    );
    expect(screen.queryByTestId("runtime-accordion-body")).not.toBeInTheDocument();

    // Expanding shows all 4 checks OK with zero install buttons
    fireEvent.click(screen.getByTestId("runtime-accordion-toggle"));
    expect(await screen.findByTestId("runtime-accordion-body")).toHaveTextContent(
      "内置刷机微虚拟机运行时（vfkit）",
    );
    expect(screen.queryByTestId("fix-action-macos.client.microvm_runtime")).not.toBeInTheDocument();
    expect(screen.queryByTestId("fix-action-macos.client.microvm_image")).not.toBeInTheDocument();
  });

  it("shows emerald Native ADB Fast-Path badge and 1-click adb connect copy inside DevicePopover when attached with local_bridge_addr", async () => {
    const writeText = vi.fn(async () => undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    const pairedWithAdbAttached: StatusPayload = {
      ...makePairedStatus(),
      attachments: [
        {
          attachment_id: "win-flasher/1-2.3",
          peer_addr: "win-flasher",
          slot_id: "1-2.3",
          lease_id: "lease-adb",
          sticky: true,
          local_bridge_addr: "127.0.0.1:15555",
          state: "attached",
        },
      ],
    };
    const { bridge } = createMockBridge({
      status: pairedWithAdbAttached,
      remoteSlots: [REMOTE_PIXEL_SLOT],
    });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    // Spatial canvas node displays native ADB endpoint
    expect(await screen.findByText("ADB 原生直通 · 127.0.0.1:15555")).toBeInTheDocument();

    // Click attached ADB node -> popover displays emerald pill + 1-click copy `adb connect 127.0.0.1:15555`
    const node = screen.getByTestId("device-node-1-2.3");
    fireEvent.pointerDown(node, { button: 0, clientX: 120, clientY: 200 });
    fireEvent.pointerUp(node, { clientX: 120, clientY: 200 });

    const pill = await screen.findByTestId("popover-adb-fastpath-pill");
    expect(pill).toHaveTextContent("ADB 原生直通 · 127.0.0.1:15555");

    fireEvent.click(screen.getByTestId("popover-copy-adb-cmd"));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith("adb connect 127.0.0.1:15555");
    });
  });

  it("supports AirDrop-style 1-click LAN discovery, incoming confirmation card, LAN Direct tunnel badge, and optional 6-digit PIN", async () => {
    const lanPairedStatus = makePairedStatus({
      link_path: { lan_direct: "192.168.1.44:32410" },
      rtt_ms: 0.6,
      tags: ["lan:paired"],
    });
    const { bridge, lanRequestPair, lanApprovePair, lanGenerateCode, lanPairWithCode } =
      createMockBridge({
        status: lanPairedStatus,
        lanDiscover: {
          peers: [
            {
              node_id: "lan-win11",
              hostname: "Win11-PC",
              os: "windows",
              lan_ip: "192.168.1.42",
              control_port: 32410,
              data_port: 32400,
              pair_port: 32412,
              paired: false,
            },
          ],
          local_ips: ["192.168.1.10"],
          pair_port: 32412,
          pending_requests: [
            {
              request_id: "req-99",
              hostname: "ThinkPad-Lab",
              os: "linux",
              remote_ip: "192.168.1.88",
              confirm_code: "482917",
              expires_at_unix_ms: Date.now() + 60_000,
            },
          ],
        },
      });

    render(<App bridge={bridge} pollIntervalMs={0} />);

    // Emerald LAN Direct badge (<1ms!)
    await waitFor(() => {
      expect(screen.getByTestId("tunnel-health-pill")).toHaveTextContent("局域网直连 · 0.6 ms");
    });

    // AirDrop-style incoming pairing request card slides down automatically
    const incoming = await screen.findByTestId("lan-incoming-req-99");
    expect(incoming).toHaveTextContent("ThinkPad-Lab (192.168.1.88)");
    expect(incoming).toHaveTextContent("482 917");
    fireEvent.click(screen.getByTestId("lan-approve-req-99"));
    await waitFor(() => {
      expect(lanApprovePair).toHaveBeenCalledWith("req-99");
    });

    // 1-click pair with nearby discovered LAN computer right from the top bar
    fireEvent.click(screen.getByTestId("topbar-lan-pair-lan-win11"));
    await waitFor(() => {
      expect(lanRequestPair).toHaveBeenCalledWith("192.168.1.42:32412");
    });

    // Secondary headless PIN fallback inside LAN Pair modal
    fireEvent.click(screen.getByTestId("open-lan-pair-btn"));
    fireEvent.click(screen.getByTestId("lan-tab-manual"));
    fireEvent.click(screen.getByTestId("lan-generate-code-btn"));
    expect(await screen.findByTestId("lan-generated-code")).toHaveTextContent("482 917");
    expect(lanGenerateCode).toHaveBeenCalledTimes(1);

    fireEvent.change(screen.getByLabelText("远端 IP 或 IP:端口"), {
      target: { value: "192.168.1.55" },
    });
    fireEvent.change(screen.getByLabelText("6 位配对码（无界面设备）"), {
      target: { value: "654321" },
    });
    fireEvent.click(screen.getByTestId("lan-manual-submit"));
    await waitFor(() => {
      // Passes bare IP/hostname unmodified so backend resolve_pair_target uses discovered port or :32412
      expect(lanPairWithCode).toHaveBeenCalledWith("192.168.1.55", "654321");
    });
  });

  it("shows Tailscale login banner in hybrid mode even while LAN is already online, and hides it in pure LAN mode", async () => {
    const hybridWithAuth: StatusPayload = {
      mesh: {
        backend_state: "Running",
        running: true,
        self_node: {
          node_id: "node-mac",
          hostname: "MacBook Air M4",
          tailnet_ips: ["192.168.1.10"],
          online: true,
        },
        auth_url: "https://login.tailscale.com/a/hybrid123",
        peers: [],
      },
      shared_slots: [],
      attachments: [],
    };
    const { bridge, openExternalUrl } = createMockBridge({ status: hybridWithAuth });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    // In default hybrid mode, login banner MUST be visible even though self_node.online is true (LAN active)
    const loginBtn = await screen.findByTestId("open-login-url-btn");
    fireEvent.click(loginBtn);
    await waitFor(() => {
      expect(openExternalUrl).toHaveBeenCalledWith("https://login.tailscale.com/a/hybrid123");
    });

    // Switching to pure LAN mode hides the Tailscale auth banner
    fireEvent.click(screen.getByTestId("open-settings-btn"));
    fireEvent.click(screen.getByTestId("transport-mode-lan"));
    await waitFor(() => {
      expect(screen.queryByTestId("auth-url-banner")).not.toBeInTheDocument();
    });
  });

  it("surfaces daemon crash stderr immediately in a toast and supports 1-click LAN node start inside LanPairModal", async () => {
    const { bridge, spawnDaemon, emitDaemonExit } = createMockBridge({ status: null });
    render(<App bridge={bridge} pollIntervalMs={0} autoStart={false} />);

    // Open LAN Pair modal while daemon is stopped -> click "立即启动局域网节点"
    fireEvent.click(await screen.findByTestId("open-lan-pair-btn"));
    const startLanBtn = await screen.findByTestId("lan-modal-start-node-btn");
    fireEvent.click(startLanBtn);

    await waitFor(() => {
      expect(spawnDaemon).toHaveBeenCalledWith(
        expect.objectContaining({ transportMode: "hybrid" }),
      );
    });

    // Simulate unexpected daemon exit with stderr error -> danger toast must surface it clearly
    act(() => {
      emitDaemonExit(1, "Read-only file system (os error 30)");
    });
    await waitFor(() => {
      expect(
        screen.getByText("节点启动失败：Read-only file system (os error 30)"),
      ).toBeInTheDocument();
    });
  });

  it("localizes backend Micro-VM, os error 2, and ACL attach errors into friendly Chinese messages", async () => {
    expect(
      localizeDaemonError("Micro-VM (OrbStack) is stopped; start it first", "zh-CN"),
    ).toBe(
      "当前 Mac 尚未启动 Linux 刷机微虚拟机（请在「支持矩阵 → 本机运行环境」查看状态，或将本机设备拖给 Windows / Linux 电脑使用）",
    );
    expect(
      localizeDaemonError("no Micro-VM runtime installed on host", "zh-CN"),
    ).toBe(
      "当前 Mac 未安装微虚拟机运行时（仅在 Mac 上接收远端底层 USB 刷机时需安装 vfkit；本机共享设备出去无需安装）",
    );
    expect(
      localizeDaemonError("I/O error: No such file or directory (os error 2)", "zh-CN"),
    ).toBe("找不到所需的系统辅助工具（请打开「支持矩阵 → 本机运行环境」检查对应端驱动或运行时状态）");
    expect(localizeDaemonError("attachment already active", "zh-CN")).toBe(
      "该远端设备已处于挂载状态",
    );
    expect(localizeDaemonError("RPC error: Unauthorized", "zh-CN")).toBe(
      "对方电脑未授权本机访问该端口，请先确认权限或重新配对",
    );
    expect(localizeDaemonError("RPC error: SlotBusy", "zh-CN")).toBe(
      "该设备正被其他电脑独占使用中",
    );
    expect(
      localizeDaemonError("kIOReturnExclusiveAccess: USB device busy (run adb kill-server)", "zh-CN"),
    ).toBe("共享端本机 `adb` 正在占用手机接口，请在共享端执行 `adb kill-server` 后重试");
    expect(
      localizeDaemonError("kIOReturnExclusiveAccess: ExclusiveAccess on mass storage", "zh-CN"),
    ).toBe(
      "该设备接口正被共享端 macOS 内核独占（U 盘请保持在访达已挂载状态以使用自动文件级快通路；键鼠等 HID 设备受 macOS 内核限制暂不支持共享）",
    );
    expect(
      localizeDaemonError(
        "vm:usbip failed (exit=Some(1)): connect 192.168.64.1: Connection refused",
        "zh-CN",
      ),
    ).toBe("微虚拟机连接 USB/IP 桥接失败（请确认两台电脑均为最新版 TailCable 且共享端未占用该设备）");
    expect(localizeDaemonError("Connection refused", "en-US")).toContain(
      "Micro-VM failed to connect to the USB/IP bridge",
    );
    expect(localizeDaemonError("ExclusiveAccess", "en-US")).toContain(
      "automatic file-level fast-path",
    );

    // Live UI test: failing attach twice with identical error deduplicates stacked toasts cleanly
    const { bridge, attach } = createMockBridge({
      status: makePairedStatus(),
      remoteSlots: [REMOTE_PIXEL_SLOT],
    });
    attach.mockRejectedValue(new Error("vm:usbip failed (exit=Some(1)): Connection refused"));
    render(<App bridge={bridge} pollIntervalMs={0} />);

    const remoteNode = await screen.findByTestId("device-node-1-2.3");
    const localTree = screen.getByTestId("host-tree-local");
    simulateDragBetween(remoteNode, localTree);

    await waitFor(() => {
      expect(
        screen.getAllByText(/微虚拟机连接 USB\/IP 桥接失败/),
      ).toHaveLength(1);
    });

    // Trigger exact same failure a second time while first toast is still visible -> MUST stay deduplicated (length 1)
    simulateDragBetween(remoteNode, localTree);
    await waitFor(() => {
      expect(attach).toHaveBeenCalledTimes(2);
    });
    expect(screen.getAllByTestId("floating-toast")).toHaveLength(1);
  });

  it("keeps empty remote peer view rock-steady during silent background polls without flashing loading state or spinning Refresh", async () => {
    const onlineLanStatus = makePairedStatus({
      node_id: "lan-live42",
      hostname: "Win11-Online",
      tailnet_ips: ["192.168.9.42"],
      online: true,
      link_path: { lan_direct: "192.168.9.42:32410" },
      rtt_ms: 0.7,
      tags: ["lan:paired"],
    });
    const { bridge, lanUnpair } = createMockBridge({
      status: onlineLanStatus,
      remoteSlots: [],
    });

    // Make the 2nd+ remoteList call stay pending briefly so any loading-state flash would be immediately observable!
    let remoteCallCount = 0;
    let resolvePendingPoll: ((slots: SharedSlotInfo[]) => void) | null = null;
    const remoteListMock = vi.fn(async () => {
      remoteCallCount += 1;
      if (remoteCallCount === 1) return [];
      return new Promise<SharedSlotInfo[]>((resolve) => {
        resolvePendingPoll = resolve;
      });
    });
    bridge.remoteList = remoteListMock;

    render(<App bridge={bridge} pollIntervalMs={80} />);

    // Initial load settles cleanly on the empty state
    await waitFor(() => {
      expect(screen.getByText("对方暂未共享设备")).toBeInTheDocument();
    });
    expect(screen.queryByText("正在探测远端共享设备...")).not.toBeInTheDocument();

    // Wait for at least one background poll tick to start a silent remoteList refresh
    await waitFor(() => {
      expect(remoteCallCount).toBeGreaterThanOrEqual(2);
    });

    // While the background poll is in flight, empty state MUST stay mounted, loading text MUST NOT flash, and Refresh MUST NOT spin!
    expect(screen.getByText("对方暂未共享设备")).toBeInTheDocument();
    expect(screen.queryByText("正在探测远端共享设备...")).not.toBeInTheDocument();
    expect(
      screen.getByTestId("topbar-refresh-icon").getAttribute("class") ?? "",
    ).not.toContain("animate-spin");

    if (resolvePendingPoll) {
      const finish = resolvePendingPoll as (slots: SharedSlotInfo[]) => void;
      finish([]);
    }

    // Also verify subtle online LAN peer unpair action works in 1 click
    fireEvent.click(screen.getByTestId("online-peer-unpair-btn"));
    await waitFor(() => {
      expect(lanUnpair).toHaveBeenCalledWith("lan-live42");
    });
  });

  it("collapses power-user Settings by default, uses custom SwitchPill toggles, never writes AuthKey to localStorage, and blocks unsafe URLs", async () => {
    const needsLoginUnsafe: StatusPayload = {
      mesh: {
        backend_state: "NeedsLogin",
        running: true,
        auth_url: "javascript:alert(1)",
        peers: [],
      },
      shared_slots: [],
      attachments: [],
    };
    const { bridge, openExternalUrl } = createMockBridge({ status: needsLoginUnsafe });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    const openLoginBtn = await screen.findByTestId("open-login-url-btn");
    fireEvent.click(openLoginBtn);
    await waitFor(() => {
      expect(screen.getByTestId("floating-toast")).toHaveTextContent("仅允许 http/https");
    });
    expect(openExternalUrl).not.toHaveBeenCalled();

    // Open floating Settings modal — Advanced section collapsed by default!
    fireEvent.click(screen.getByTestId("open-settings-btn"));
    expect(screen.queryByTestId("advanced-settings-panel")).not.toBeInTheDocument();

    // Select LAN Direct mode
    fireEvent.click(screen.getByTestId("transport-mode-lan"));

    // Expand Advanced Settings disclosure
    fireEvent.click(screen.getByTestId("toggle-advanced-settings"));
    const advPanel = await screen.findByTestId("advanced-settings-panel");
    expect(advPanel.querySelectorAll('input[type="checkbox"]').length).toBe(0);
    expect(advPanel.querySelectorAll('[role="switch"]').length).toBe(3);

    fireEvent.click(screen.getByTestId("control-mode-headscale"));
    fireEvent.change(screen.getByLabelText("Headscale 控制地址"), {
      target: { value: "https://hs.lab.internal" },
    });
    fireEvent.change(screen.getByLabelText("预授权密钥 (AuthKey)"), {
      target: { value: "tskey-auth-super-secret" },
    });
    fireEvent.change(screen.getByLabelText("控制面端口"), {
      target: { value: "32510" },
    });

    const rawStored = window.localStorage.getItem("tailcable.desktop.prefs.v1") ?? "";
    expect(rawStored).toContain('"transportMode":"lan"');
    expect(rawStored).toContain("https://hs.lab.internal");
    expect(rawStored).toContain("32510");
    expect(rawStored).not.toContain("tskey-auth-super-secret");

    fireEvent.click(screen.getByTestId("reset-defaults-btn"));
    const afterReset = window.localStorage.getItem("tailcable.desktop.prefs.v1") ?? "";
    expect(afterReset).toContain('"transportMode":"hybrid"');
    expect(afterReset).toContain("32410");
    expect(afterReset).not.toContain("hs.lab.internal");
  });

  it("shows calm macOS Host A kernel-exclusivity notices for Mass Storage & pure HID in DevicePopover without blocking Share, and hides them on Windows/Linux or ADB/JTAG", async () => {
    const usbDrive: LocalUsbDeviceInfo = {
      busid: "01-2",
      slot: { bus_id: "01", port_chain: [2] },
      device: {
        vid: 0x0781,
        pid: 0x5581,
        manufacturer: "SanDisk",
        product: "Ultra USB 3.0",
        serial: "DRIVE001",
        speed: "super",
        device_class: 0,
        device_subclass: 0,
        device_protocol: 0,
        interfaces: [{ interface_number: 0, class: 0x08, subclass: 6, protocol: 80 }],
        inferred_mode: "mass_storage",
      },
      shared: false,
    };

    const hidKeyboard: LocalUsbDeviceInfo = {
      busid: "01-3",
      slot: { bus_id: "01", port_chain: [3] },
      device: {
        vid: 0x046d,
        pid: 0xc52b,
        manufacturer: "Logitech",
        product: "USB Receiver",
        speed: "full",
        device_class: 0,
        device_subclass: 0,
        device_protocol: 0,
        interfaces: [{ interface_number: 0, class: 0x03, subclass: 1, protocol: 1 }],
        inferred_mode: "unknown",
      },
      shared: false,
    };

    // Pure helper checks across OSes, classes & locales
    expect(getMacOsHostRestrictionHint("macos", usbDrive.device, "zh-CN")).toContain(
      "自动启用 macOS U 盘文件级挂载快通路",
    );
    expect(getMacOsHostRestrictionHint("macos", usbDrive.device, "en-US")).toContain(
      "File-Level Fast-Path",
    );
    expect(getMacOsHostRestrictionHint("macos", hidKeyboard.device, "zh-CN")).toContain(
      "macOS 系统内核独占键鼠 HID 接口",
    );
    expect(getMacOsHostRestrictionHint("macos", hidKeyboard.device, "en-US")).toContain(
      "HID keyboard/mouse",
    );
    expect(getMacOsHostRestrictionHint("macos", LOCAL_ESP32.device, "zh-CN")).toBeNull();
    expect(
      getMacOsHostRestrictionHint("macos", REMOTE_PIXEL_SLOT.current_device, "zh-CN"),
    ).toBeNull();
    expect(getMacOsHostRestrictionHint("windows", usbDrive.device, "zh-CN")).toBeNull();
    expect(getMacOsHostRestrictionHint("linux", hidKeyboard.device, "zh-CN")).toBeNull();

    // 1. macOS host inspecting local Mass Storage & pure HID & JTAG devices
    const macMock = createMockBridge({
      hostOs: "macos",
      status: makePairedStatus(),
      localDevices: [usbDrive, hidKeyboard, LOCAL_ESP32],
    });
    const macView = render(<App bridge={macMock.bridge} pollIntervalMs={0} />);

    // Mass Storage shows positive emerald info hint (NOT amber warning) AND Share button stays enabled!
    const driveNode = await screen.findByTestId("device-node-01-2");
    fireEvent.pointerDown(driveNode, { button: 0, clientX: 100, clientY: 200 });
    fireEvent.pointerUp(driveNode, { clientX: 100, clientY: 200 });
    const storageHint = await screen.findByTestId("popover-macos-host-hint");
    expect(storageHint).toHaveTextContent("自动启用 macOS U 盘文件级挂载快通路");
    expect(storageHint).toHaveAttribute("data-tone", "info");
    expect(screen.getByTestId("popover-share-btn")).not.toBeDisabled();
    fireEvent.keyDown(window, { key: "Escape" });

    // Pure HID shows amber warning hint
    const hidNode = screen.getByTestId("device-node-01-3");
    fireEvent.pointerDown(hidNode, { button: 0, clientX: 100, clientY: 200 });
    fireEvent.pointerUp(hidNode, { clientX: 100, clientY: 200 });
    const hidHint = await screen.findByTestId("popover-macos-host-hint");
    expect(hidHint).toHaveTextContent("macOS 系统内核独占键鼠 HID 接口");
    expect(hidHint).toHaveAttribute("data-tone", "warning");
    fireEvent.keyDown(window, { key: "Escape" });

    // JTAG/ESP32 shows NO restriction hint
    const espNode = screen.getByTestId("device-node-00-1");
    fireEvent.pointerDown(espNode, { button: 0, clientX: 100, clientY: 200 });
    fireEvent.pointerUp(espNode, { clientX: 100, clientY: 200 });
    await screen.findByTestId("device-popover");
    expect(screen.queryByTestId("popover-macos-host-hint")).not.toBeInTheDocument();
    macView.unmount();

    // 2. Windows host inspecting the exact same USB drive shows NO macOS restriction hint
    const winMock = createMockBridge({
      hostOs: "windows",
      status: makePairedStatus(),
      localDevices: [usbDrive],
    });
    render(<App bridge={winMock.bridge} pollIntervalMs={0} />);

    const winDriveNode = await screen.findByTestId("device-node-01-2");
    fireEvent.pointerDown(winDriveNode, { button: 0, clientX: 100, clientY: 200 });
    fireEvent.pointerUp(winDriveNode, { clientX: 100, clientY: 200 });
    await screen.findByTestId("device-popover");
    expect(screen.queryByTestId("popover-macos-host-hint")).not.toBeInTheDocument();
  });

  it("opens Cross-Platform Support Matrix from footer shortcut in both ZH and EN with all 6 rows and interop strip", async () => {
    const { bridge } = createMockBridge({ status: null });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    // Footer shortcut opens Support Matrix modal directly
    const footerBtn = await screen.findByTestId("footer-platform-matrix-btn");
    expect(footerBtn).toHaveTextContent("查看各系统支持矩阵");
    fireEvent.click(footerBtn);

    const table = await screen.findByTestId("support-matrix-table");
    expect(table).toHaveTextContent("Android 调试");
    expect(table).toHaveTextContent("手机刷机");
    expect(table).toHaveTextContent("开发板调试");
    expect(table).toHaveTextContent("U 盘 / 移动硬盘");
    expect(screen.getByTestId("matrix-row-storage-rw")).toHaveTextContent(
      "免驱动内核 NFSv3 极速直挂",
    );
    expect(screen.getByTestId("matrix-row-storage-rw")).toHaveTextContent(
      "千兆随机读写，访达直达",
    );
    expect(table).toHaveTextContent("U 盘格式化 / 启动盘");
    expect(table).toHaveTextContent("键鼠等 HID 外设");
    expect(screen.getByTestId("support-matrix-interop")).toHaveTextContent("Win ↔ Linux");

    // Switch language to English and verify full EN Support Matrix copy
    fireEvent.keyDown(window, { key: "Escape" });
    fireEvent.click(screen.getByTestId("open-settings-btn"));
    fireEvent.click(screen.getByTestId("locale-en-US"));
    fireEvent.keyDown(window, { key: "Escape" });

    expect(screen.getByTestId("open-doctor-btn")).toHaveTextContent("Support Matrix");
    fireEvent.click(await screen.findByTestId("footer-platform-matrix-btn"));
    const enTable = await screen.findByTestId("support-matrix-table");
    expect(enTable).toHaveTextContent("Android Debug");
    expect(enTable).toHaveTextContent("File-Level Fast-Path");
    expect(screen.getByTestId("matrix-row-storage-rw")).toHaveTextContent(
      "Driver-Free Kernel NFSv3 Fast-Path",
    );
    expect(enTable).toHaveTextContent("Built-in Micro-VM");
    expect(enTable).toHaveTextContent("SIP kernel lock");
    expect(screen.getByTestId("runtime-accordion")).toHaveTextContent(
      "Local runtime ready (macOS · All built-in, zero setup)",
    );
  });

  it("renders Storage Fast-Path badges on SpatialCanvas and DevicePopover with 1-click Open in Finder and copy actions", async () => {
    const writeText = vi.fn(async () => undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    const remoteUsbDriveAvailable: SharedSlotInfo = {
      slot_id: "01-4",
      share_mode: { mode: "port_sticky", bus_id: "01", port_chain: [4] },
      policy: { allow_peers: ["macbook-air-m4"], allow_tags: [], exclusive: true },
      state: "available",
      busid: "01-4",
      host_os: "macos",
      preferred_fast_path: "storage",
      storage_volume_name: "BackupSSD",
      current_device: {
        vid: 0x0781,
        pid: 0x5581,
        manufacturer: "SanDisk",
        product: "Extreme SSD",
        speed: "super",
        device_class: 0,
        device_subclass: 0,
        device_protocol: 0,
        inferred_mode: "mass_storage",
      },
    };

    const remoteVentoySlot: SharedSlotInfo = {
      slot_id: "01-2",
      share_mode: { mode: "port_sticky", bus_id: "01", port_chain: [2] },
      policy: { allow_peers: ["macbook-air-m4"], allow_tags: [], exclusive: true },
      state: "attached",
      busid: "01-2",
      host_os: "macos",
      preferred_fast_path: "storage",
      storage_volume_name: "Ventoy",
      current_device: {
        vid: 0x346d,
        pid: 0x5678,
        manufacturer: "Generic",
        product: "USB Disk 20",
        speed: "super",
        device_class: 0,
        device_subclass: 0,
        device_protocol: 0,
        inferred_mode: "mass_storage",
      },
    };

    const pairedWithStorageAttached: StatusPayload = {
      ...makePairedStatus(),
      attachments: [
        {
          attachment_id: "win-flasher/01-2",
          peer_addr: "win-flasher",
          slot_id: "01-2",
          lease_id: "lease-storage",
          sticky: true,
          local_bridge_addr: "127.0.0.1:18555",
          fast_path: "storage",
          mount_path: "/Users/demo/TailCable/Drives/Ventoy",
          volume_name: "Ventoy",
          webdav_url: "http://127.0.0.1:18555/",
          state: "attached",
        },
      ],
    };

    const { bridge, openStorageMount } = createMockBridge({
      hostOs: "macos",
      status: pairedWithStorageAttached,
      remoteSlots: [remoteVentoySlot, remoteUsbDriveAvailable],
    });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    // SpatialCanvas shows emerald Storage Fast-Path caption for attached drive + subtle caption for remote available storage slot
    expect(await screen.findByText("U 盘直挂 · Ventoy")).toBeInTheDocument();
    expect(await screen.findByText("文件级直挂")).toBeInTheDocument();

    // Open DevicePopover for the attached Storage Fast-Path drive
    const attachedDrive = screen.getByTestId("device-node-01-2");
    fireEvent.pointerDown(attachedDrive, { button: 0, clientX: 120, clientY: 200 });
    fireEvent.pointerUp(attachedDrive, { clientX: 120, clientY: 200 });

    expect(await screen.findByTestId("popover-storage-fastpath-pill")).toHaveTextContent(
      "U 盘文件级直挂 · Ventoy",
    );
    const panel = screen.getByTestId("popover-storage-fastpath-panel");
    expect(panel).toHaveTextContent("/Users/demo/TailCable/Drives/Ventoy");
    expect(panel).toHaveTextContent("http://127.0.0.1:18555/");
    // Must NOT show ADB fast-path connect bar for Storage Fast-Path
    expect(screen.queryByTestId("popover-copy-adb-cmd")).not.toBeInTheDocument();

    // 1-click "在访达中打开" invokes openStorageMount with exact mount_path
    const openBtn = screen.getByTestId("popover-open-storage-btn");
    expect(openBtn).toHaveTextContent("在访达中打开");
    fireEvent.click(openBtn);
    await waitFor(() => {
      expect(openStorageMount).toHaveBeenCalledWith("/Users/demo/TailCable/Drives/Ventoy");
    });

    // Copy path & copy WebDAV URL buttons
    fireEvent.click(screen.getByTestId("popover-copy-storage-path-btn"));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith("/Users/demo/TailCable/Drives/Ventoy");
    });
    expect(screen.getByTestId("popover-storage-protocol-badge")).toHaveTextContent(
      "WebDAV 文件直挂",
    );
    fireEvent.click(screen.getByTestId("popover-copy-storage-url-btn"));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith("http://127.0.0.1:18555/");
    });
  });

  it("renders storage_nfs (Kernel NFSv3) emerald badge, protocol pill, clean mount path without raw nfs:// clutter, and 1-click Finder open", async () => {
    const writeText = vi.fn(async () => undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    const remoteNfsAvailable: SharedSlotInfo = {
      slot_id: "01-5",
      share_mode: { mode: "port_sticky", bus_id: "01", port_chain: [5] },
      policy: { allow_peers: ["macbook-air-m4"], allow_tags: [], exclusive: true },
      state: "available",
      busid: "01-5",
      host_os: "windows",
      preferred_fast_path: "storage_nfs",
      storage_volume_name: "Drive F",
      current_device: {
        vid: 0x0951,
        pid: 0x1666,
        manufacturer: "Kingston",
        product: "DataTraveler",
        speed: "super",
        device_class: 0,
        device_subclass: 0,
        device_protocol: 0,
        inferred_mode: "mass_storage",
      },
    };

    const remoteNfsAttachedSlot: SharedSlotInfo = {
      slot_id: "01-3",
      share_mode: { mode: "port_sticky", bus_id: "01", port_chain: [3] },
      policy: { allow_peers: ["macbook-air-m4"], allow_tags: [], exclusive: true },
      state: "attached",
      busid: "01-3",
      host_os: "windows",
      preferred_fast_path: "storage_nfs",
      storage_volume_name: "Drive E",
      current_device: {
        vid: 0x0781,
        pid: 0x5581,
        manufacturer: "SanDisk",
        product: "Ultra USB 3.0",
        speed: "super",
        device_class: 0,
        device_subclass: 0,
        device_protocol: 0,
        inferred_mode: "mass_storage",
      },
    };

    const pairedWithNfsAttached: StatusPayload = {
      ...makePairedStatus(),
      attachments: [
        {
          attachment_id: "win-flasher/01-3",
          peer_addr: "win-flasher",
          slot_id: "01-3",
          lease_id: "lease-nfs",
          sticky: true,
          local_bridge_addr: "127.0.0.1:18666",
          fast_path: "storage_nfs",
          mount_path: "/Users/demo/TailCable/Drives/Drive E",
          volume_name: "Drive E",
          webdav_url: "nfs://TailCable.localhost:18666/Drive_E",
          state: "attached",
        },
      ],
    };

    const { bridge, openStorageMount } = createMockBridge({
      hostOs: "macos",
      status: pairedWithNfsAttached,
      remoteSlots: [remoteNfsAttachedSlot, remoteNfsAvailable],
    });
    render(<App bridge={bridge} pollIntervalMs={0} />);

    // Emerald NFSv3 canvas caption + remote storage hint for storage_nfs preferred slot
    expect(await screen.findByText("Drive E · NFSv3 极速直挂")).toBeInTheDocument();
    expect(await screen.findByText("文件级直挂")).toBeInTheDocument();

    // Open DevicePopover for the attached NFSv3 drive
    const attachedDrive = screen.getByTestId("device-node-01-3");
    fireEvent.pointerDown(attachedDrive, { button: 0, clientX: 120, clientY: 200 });
    fireEvent.pointerUp(attachedDrive, { clientX: 120, clientY: 200 });

    expect(await screen.findByTestId("popover-storage-fastpath-pill")).toHaveTextContent(
      "NFSv3 极速直挂 · Drive E",
    );
    expect(screen.getByTestId("popover-storage-protocol-badge")).toHaveTextContent(
      "NFSv3 内核极速直挂",
    );
    const panel = screen.getByTestId("popover-storage-fastpath-panel");
    expect(panel).toHaveTextContent("/Users/demo/TailCable/Drives/Drive E");
    // Must hide raw nfs:// URL clutter when cleanly auto-mounted!
    expect(panel).not.toHaveTextContent("nfs://TailCable.localhost");
    expect(screen.queryByTestId("popover-copy-storage-url-btn")).not.toBeInTheDocument();
    expect(screen.queryByTestId("popover-copy-adb-cmd")).not.toBeInTheDocument();

    // 1-click "在访达中打开" invokes openStorageMount with exact mount_path
    const openBtn = screen.getByTestId("popover-open-storage-btn");
    expect(openBtn).toHaveTextContent("在访达中打开");
    fireEvent.click(openBtn);
    await waitFor(() => {
      expect(openStorageMount).toHaveBeenCalledWith("/Users/demo/TailCable/Drives/Drive E");
    });

    // Copy path copies mount_path
    fireEvent.click(screen.getByTestId("popover-copy-storage-path-btn"));
    await waitFor(() => {
      expect(writeText).toHaveBeenCalledWith("/Users/demo/TailCable/Drives/Drive E");
    });
  });

  it("auto-starts node quietly once on launch when offline, skips when already running, stays stopped after manual Stop, and respects autoStart preference toggle", async () => {
    // (a) Default boot with offline status (even under React.StrictMode) auto-invokes spawnDaemon exactly once quietly
    const offlineMock = createMockBridge({ status: null });
    const offlineView = render(
      <React.StrictMode>
        <App bridge={offlineMock.bridge} pollIntervalMs={0} />
      </React.StrictMode>,
    );

    await waitFor(() => {
      expect(offlineMock.spawnDaemon).toHaveBeenCalledTimes(1);
    });
    // Daemon event subscription MUST be registered BEFORE spawnDaemon so early events are never missed
    const subOrder = (offlineMock.bridge.subscribeDaemonEvents as ReturnType<typeof vi.fn>).mock
      .invocationCallOrder[0];
    const spawnOrder = offlineMock.spawnDaemon.mock.invocationCallOrder[0];
    expect(subOrder).toBeLessThan(spawnOrder);
    // Quiet auto-start: NO noisy "节点启动中..." toast
    expect(screen.queryByText(/节点启动中/)).not.toBeInTheDocument();
    offlineView.unmount();

    // (b) Boot when daemon is ALREADY running does NOT invoke spawnDaemon
    const runningMock = createMockBridge({ status: makePairedStatus() });
    const runningView = render(<App bridge={runningMock.bridge} pollIntervalMs={0} />);

    await waitFor(() => {
      expect(screen.getByTestId("host-tree-remote")).toBeInTheDocument();
    });
    expect(runningMock.spawnDaemon).not.toHaveBeenCalled();

    // (c) Clicking Stop Node stays stopped and NEVER triggers an auto-restart loop
    fireEvent.click(screen.getByTestId("node-status-capsule"));
    await waitFor(() => {
      expect(runningMock.bridge.down).toHaveBeenCalledTimes(1);
    });
    await waitFor(() => {
      expect(screen.getByTestId("node-status-capsule")).toHaveTextContent("未入网");
    });
    expect(runningMock.spawnDaemon).not.toHaveBeenCalled();

    // (d) Toggling autoStart OFF in Settings persists to localStorage and skips auto-start on next launch
    fireEvent.click(screen.getByTestId("open-settings-btn"));
    fireEvent.click(screen.getByTestId("toggle-advanced-settings"));
    const autoStartSwitch = await screen.findByRole("switch", {
      name: "启动软件时自动开启节点",
    });
    expect(autoStartSwitch).toHaveAttribute("aria-checked", "true");
    fireEvent.click(autoStartSwitch);
    expect(autoStartSwitch).toHaveAttribute("aria-checked", "false");
    expect(window.localStorage.getItem("tailcable.desktop.prefs.v1")).toContain(
      '"autoStart":false',
    );
    runningView.unmount();

    // Fresh mount with persisted autoStart=false MUST NOT call spawnDaemon
    const disabledMock = createMockBridge({ status: null });
    render(<App bridge={disabledMock.bridge} pollIntervalMs={0} />);
    await waitFor(() => {
      expect(disabledMock.bridge.status).toHaveBeenCalled();
    });
    // Flush microtasks to verify spawnDaemon never fires
    await new Promise((r) => setTimeout(r, 30));
    expect(disabledMock.spawnDaemon).not.toHaveBeenCalled();
  });

  it("truncates long Windows PnP slot IDs cleanly without overlapping and keeps mode badges single-line", async () => {
    const longBusId = "PCIROOT(0)#PCI(1400)#USBROOT(0)";
    const longSlotId = `${longBusId}-13.1`;
    const longCompanion = `${longBusId}-21.1`;
    const longWinDrive: LocalUsbDeviceInfo = {
      busid: longSlotId,
      slot: {
        bus_id: longBusId,
        port_chain: [13, 1],
        companion_ports: [{ bus_id: longBusId, port_chain: [21, 1] }],
      },
      device: {
        vid: 0x346d,
        pid: 0x5678,
        manufacturer: "Generic",
        product: "USB Disk 20",
        speed: "super",
        device_class: 0,
        device_subclass: 0,
        device_protocol: 0,
        inferred_mode: "mass_storage",
      },
      shared: false,
    };

    const { bridge } = createMockBridge({
      hostOs: "windows",
      status: null,
      localDevices: [longWinDrive],
    });
    render(<App bridge={bridge} pollIntervalMs={0} autoStart={false} />);

    // SpatialCanvas: mode pill stays single-line (shrink-0 whitespace-nowrap) & slot label truncates with full title
    const modePill = await screen.findByTestId(`device-mode-pill-${longSlotId}`);
    expect(modePill).toHaveTextContent("U盘");
    expect(modePill.className).toContain("shrink-0");
    expect(modePill.className).toContain("whitespace-nowrap");

    const slotLabel = screen.getByTestId(`device-slot-label-${longSlotId}`);
    expect(slotLabel).toHaveAttribute("title", longSlotId);
    expect(slotLabel.className).toContain("min-w-0");
    expect(slotLabel.className).toContain("truncate");

    // DevicePopover: 2-column grid cells have min-w-0 and slotId/companions truncate with title tooltip
    const node = screen.getByTestId(`device-node-${longSlotId}`);
    fireEvent.pointerDown(node, { button: 0, clientX: 120, clientY: 200 });
    fireEvent.pointerUp(node, { clientX: 120, clientY: 200 });

    const popoverSlot = await screen.findByTestId("popover-slot-value");
    expect(popoverSlot).toHaveAttribute("title", longSlotId);
    expect(popoverSlot.className).toContain("truncate");
    expect(popoverSlot.parentElement?.className).toContain("min-w-0");

    const popoverCompanions = screen.getByTestId("popover-companions-value");
    expect(popoverCompanions).toHaveAttribute("title", longCompanion);
    expect(popoverCompanions.className).toContain("truncate");
    expect(popoverCompanions.parentElement?.className).toContain("min-w-0");
  });

  it("renders frameless Windows caption controls with pl-4 & inset hairline border on Windows, and preserves macOS pl-[84px] without Windows buttons on macOS", async () => {
    // 1. Windows host
    const winMock = createMockBridge({ hostOs: "windows", status: null });
    const winView = render(<App bridge={winMock.bridge} pollIntervalMs={0} autoStart={false} />);

    const winHeader = await screen.findByTestId("floating-topbar");
    await waitFor(() => {
      expect(winHeader.className).toContain("pl-4");
    });
    expect(winHeader.className).not.toContain("pl-[84px]");
    expect(screen.getByTestId("tailcable-shell").className).toContain("ring-1");

    const minBtn = await screen.findByTestId("win-btn-minimize");
    const maxBtn = screen.getByTestId("win-btn-maximize");
    const closeBtn = screen.getByTestId("win-btn-close");
    expect(minBtn).not.toHaveAttribute("data-tauri-drag-region");
    expect(maxBtn).not.toHaveAttribute("data-tauri-drag-region");
    expect(closeBtn).not.toHaveAttribute("data-tauri-drag-region");

    fireEvent.click(minBtn);
    await waitFor(() => {
      expect(winMock.minimizeWindow).toHaveBeenCalledTimes(1);
    });

    fireEvent.click(maxBtn);
    await waitFor(() => {
      expect(winMock.toggleMaximizeWindow).toHaveBeenCalledTimes(1);
      expect(maxBtn).toHaveAttribute("aria-label", "还原窗口");
    });

    // Double-clicking empty header area toggles maximize on Windows
    fireEvent.doubleClick(winHeader);
    await waitFor(() => {
      expect(winMock.toggleMaximizeWindow).toHaveBeenCalledTimes(2);
    });

    fireEvent.click(closeBtn);
    await waitFor(() => {
      expect(winMock.closeWindow).toHaveBeenCalledTimes(1);
    });
    winView.unmount();

    // 2. macOS host keeps pl-[84px] traffic-light clearance and renders zero Windows caption buttons
    const macMock = createMockBridge({ hostOs: "macos", status: null });
    render(<App bridge={macMock.bridge} pollIntervalMs={0} autoStart={false} />);

    const macHeader = await screen.findByTestId("floating-topbar");
    expect(macHeader.className).toContain("pl-[84px]");
    expect(screen.queryByTestId("win-btn-minimize")).not.toBeInTheDocument();
    expect(screen.queryByTestId("win-btn-maximize")).not.toBeInTheDocument();
    expect(screen.queryByTestId("win-btn-close")).not.toBeInTheDocument();
  });
});
