import type {
  DoctorReport,
  LocalAttachmentInfo,
  LocalUsbDeviceInfo,
  MeshPeer,
  MeshStatus,
  SharedSlotInfo,
} from "./types";

export interface DemoDataset {
  mesh: MeshStatus;
  localDevices: LocalUsbDeviceInfo[];
  sharedSlots: SharedSlotInfo[];
  attachments: LocalAttachmentInfo[];
  remoteSlotsByPeer: Record<string, SharedSlotInfo[]>;
  doctorReports: DoctorReport[];
}

export function createDemoDataset(osName: string): DemoDataset {
  const peers: MeshPeer[] = [
    {
      node_id: "node-lab-linux-a",
      hostname: "lab-linux-a",
      dns_name: "lab-linux-a.tailcable.ts.net",
      tailnet_ips: ["100.64.12.8"],
      online: true,
      link_path: { direct: "192.168.10.42:41641" },
      tags: ["tag:lab-host", "tag:flash-rack"],
      rtt_ms: 4.2,
    },
    {
      node_id: "node-bench-win-b",
      hostname: "bench-win-b",
      dns_name: "bench-win-b.tailcable.ts.net",
      tailnet_ips: ["100.64.18.21"],
      online: true,
      link_path: { derp_relay: { region: "tok" } },
      tags: ["tag:windows-bench"],
      rtt_ms: 48.6,
    },
    {
      node_id: "node-factory-ci-02",
      hostname: "factory-ci-02",
      dns_name: "factory-ci-02.tailcable.ts.net",
      tailnet_ips: ["100.64.31.14"],
      online: false,
      link_path: null,
      tags: ["tag:ci"],
      rtt_ms: null,
    },
  ];

  const pixelDevice: LocalUsbDeviceInfo = {
    busid: "1-2.3",
    slot: {
      bus_id: "1",
      port_chain: [2, 3],
      companion_ports: [{ bus_id: "2", port_chain: [2, 3] }],
    },
    device: {
      vid: 0x18d1,
      pid: 0x4ee7,
      manufacturer: "Google",
      product: "Pixel 9 Pro",
      serial: "48291FDAQ00219",
      speed: "super",
      device_class: 0,
      device_subclass: 0,
      device_protocol: 0,
      inferred_mode: "adb",
    },
    shared: true,
  };

  const espDevice: LocalUsbDeviceInfo = {
    busid: "1-4.1",
    slot: {
      bus_id: "1",
      port_chain: [4, 1],
      companion_ports: [],
    },
    device: {
      vid: 0x303a,
      pid: 0x1001,
      manufacturer: "Espressif",
      product: "ESP32-S3 USB JTAG/Serial",
      serial: "DC:54:75:C8:11:02",
      speed: "full",
      device_class: 2,
      device_subclass: 0,
      device_protocol: 0,
      inferred_mode: "cdc_serial",
    },
    shared: false,
  };

  const stlinkDevice: LocalUsbDeviceInfo = {
    busid: "1-4.2",
    slot: {
      bus_id: "1",
      port_chain: [4, 2],
      companion_ports: [],
    },
    device: {
      vid: 0x0483,
      pid: 0x374e,
      manufacturer: "STMicroelectronics",
      product: "ST-LINK/V3SET",
      serial: "002A003B47415005",
      speed: "high",
      device_class: 0,
      device_subclass: 0,
      device_protocol: 0,
      inferred_mode: "jtag_swd",
    },
    shared: false,
  };

  const sharedSlots: SharedSlotInfo[] = [
    {
      slot_id: "1-2.3",
      share_mode: {
        mode: "port_sticky",
        bus_id: "1",
        port_chain: [2, 3],
        companion_ports: [{ bus_id: "2", port_chain: [2, 3] }],
      },
      policy: {
        allow_peers: ["lab-linux-a", "bench-win-b"],
        allow_tags: ["tag:flasher"],
        exclusive: true,
      },
      state: "attached",
      busid: "1-2.3",
      current_device: pixelDevice.device,
      active_lease_holder: "lab-linux-a",
    },
  ];

  const remoteSlotsByPeer: Record<string, SharedSlotInfo[]> = {
    "lab-linux-a": [
      {
        slot_id: "1-1.2",
        share_mode: {
          mode: "port_sticky",
          bus_id: "1",
          port_chain: [1, 2],
          companion_ports: [{ bus_id: "2", port_chain: [1, 2] }],
        },
        policy: { allow_peers: [], allow_tags: ["tag:flasher"], exclusive: true },
        state: "attached",
        busid: "1-1.2",
        current_device: {
          vid: 0x18d1,
          pid: 0x4ee0,
          manufacturer: "Google",
          product: "Pixel 8a Bootloader",
          serial: "3B141FDH200811",
          speed: "high",
          device_class: 0xff,
          device_subclass: 0x42,
          device_protocol: 0x03,
          inferred_mode: "fastboot",
        },
        active_lease_holder: "workstation-local",
      },
      {
        slot_id: "1-3.1",
        share_mode: {
          mode: "port_sticky",
          bus_id: "1",
          port_chain: [3, 1],
          companion_ports: [],
        },
        policy: { allow_peers: [], allow_tags: [], exclusive: true },
        state: "available",
        busid: "1-3.1",
        current_device: {
          vid: 0x05c6,
          pid: 0x9008,
          manufacturer: "Qualcomm",
          product: "QHSUSB_BULK QDLoader 9008",
          serial: null,
          speed: "high",
          device_class: 0xff,
          device_subclass: 0xff,
          device_protocol: 0xff,
          inferred_mode: "qualcomm_edl",
        },
        active_lease_holder: null,
      },
      {
        slot_id: "1-3.4",
        share_mode: {
          mode: "port_sticky",
          bus_id: "1",
          port_chain: [3, 4],
          companion_ports: [],
        },
        policy: { allow_peers: [], allow_tags: [], exclusive: true },
        state: "available",
        busid: "1-3.4",
        current_device: {
          vid: 0x0483,
          pid: 0xdf11,
          manufacturer: "STMicroelectronics",
          product: "STM32 Bootloader (DFU)",
          serial: "347A366E3133",
          speed: "full",
          device_class: 0xfe,
          device_subclass: 0x01,
          device_protocol: 0x02,
          inferred_mode: "dfu",
        },
        active_lease_holder: null,
      },
    ],
    "bench-win-b": [
      {
        slot_id: "1-5.1",
        share_mode: {
          mode: "port_sticky",
          bus_id: "1",
          port_chain: [5, 1],
          companion_ports: [{ bus_id: "2", port_chain: [5, 1] }],
        },
        policy: { allow_peers: [], allow_tags: [], exclusive: true },
        state: "reenumerating",
        busid: "1-5.1",
        current_device: {
          vid: 0x05c6,
          pid: 0x9008,
          manufacturer: "Qualcomm",
          product: "Snapdragon 8 Gen 3 EDL",
          serial: null,
          speed: "high",
          device_class: 0xff,
          device_subclass: 0xff,
          device_protocol: 0xff,
          inferred_mode: "qualcomm_edl",
        },
        active_lease_holder: "workstation-local",
      },
      {
        slot_id: "1-5.2",
        share_mode: {
          mode: "port_sticky",
          bus_id: "1",
          port_chain: [5, 2],
          companion_ports: [],
        },
        policy: { allow_peers: [], allow_tags: [], exclusive: true },
        state: "available",
        busid: "1-5.2",
        current_device: {
          vid: 0x10c4,
          pid: 0xea60,
          manufacturer: "Silicon Labs",
          product: "CP2102N UART Bridge",
          serial: "01C9A821",
          speed: "full",
          device_class: 0x02,
          device_subclass: 0,
          device_protocol: 0,
          inferred_mode: "cdc_serial",
        },
        active_lease_holder: null,
      },
    ],
  };

  const attachments: LocalAttachmentInfo[] = [
    {
      attachment_id: "lab-linux-a/1-1.2",
      peer_addr: "lab-linux-a",
      slot_id: "1-1.2",
      lease_id: "lease-8a42f1c",
      sticky: true,
      busid: "1-1.2",
      local_bridge_addr: "127.0.0.1:49210",
      state: "attached",
      link_warning: null,
    },
    {
      attachment_id: "bench-win-b/1-5.1",
      peer_addr: "bench-win-b",
      slot_id: "1-5.1",
      lease_id: "lease-7e19b04",
      sticky: true,
      busid: "1-5.1",
      local_bridge_addr: "127.0.0.1:49214",
      state: "reenumerating",
      link_warning:
        "Peer bench-win-b is routed via DERP relay (region: tok, ~49 ms). High-speed EDL/Fastboot flashing may stall; verify direct UDP connectivity first.",
    },
  ];

  const doctorReports: DoctorReport[] =
    osName === "windows"
      ? [
          {
            name: "windows.usbip_win2",
            status: "ok",
            summary: "Signed usbip-win2 virtual USB VHCI driver installed and ready for Client B flashing.",
          },
          {
            name: "windows.usbipd_win",
            status: "warn",
            summary: "usbipd-win not detected (optional; needed on Host A for non-WinUSB vendor drivers).",
            remediation: "Install usbipd-win: `winget install --exact dorssel.usbipd-win`",
          },
          {
            name: "windows.winusb",
            status: "ok",
            summary: "Windows PnP & WinUSB enumeration accessible (3 local USB devices detected).",
          },
        ]
      : osName === "linux"
        ? [
            {
              name: "linux.sysfs_usb",
              status: "ok",
              summary: "Linux sysfs USB topology & USB2/USB3 companion port pairing available.",
            },
            {
              name: "linux.vhci_hcd",
              status: "warn",
              summary: "Kernel module `vhci_hcd` is not currently loaded.",
              remediation: "Load the virtual USB host controller: `sudo modprobe vhci-hcd`",
            },
            {
              name: "linux.udev_permissions",
              status: "ok",
              summary: "Current user can read USB descriptors and open adb/fastboot endpoints.",
            },
          ]
        : [
            {
              name: "macos.iokit_usb",
              status: "ok",
              summary: "IOKit USB enumeration accessible (3 devices visible; Host A sharing & zero-VM UART/ADB fast-path ready).",
            },
            {
              name: "macos.microvm_runtime",
              status: "warn",
              summary: "No Linux Micro-VM runtime detected (`vfkit`, `orbctl`, or `limactl`). Zero-VM UART/ADB fast-path works natively; full Fastboot/DFU/EDL client mode needs a Micro-VM.",
              remediation: "Install lightweight Apple Virtualization runner: `brew install vfkit`",
            },
            {
              name: "macos.microvm_image",
              status: "warn",
              summary: "Micro-VM Linux kernel (CONFIG_USBIP_VHCI_HCD=y) & Alpine initramfs not built yet.",
              remediation: "Build the minimal Micro-VM image: `./scripts/build-macos-microvm.sh`",
            },
          ];

  return {
    mesh: {
      backend_state: "Running",
      running: true,
      self_node: {
        node_id: "node-local-demo",
        hostname: "workstation-local",
        tailnet_ips: ["100.64.10.4"],
        dns_name: "workstation-local.tailcable.ts.net",
        auth_url: null,
        online: true,
      },
      auth_url: null,
      peers,
    },
    localDevices: [pixelDevice, espDevice, stlinkDevice],
    sharedSlots,
    attachments,
    remoteSlotsByPeer,
    doctorReports,
  };
}
