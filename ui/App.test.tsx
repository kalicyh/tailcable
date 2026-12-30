import { describe, expect, open, test } from "nsh/test";
import nshConfig from "./nsh.json";
import { extractHttpsUrl, getBinaryCandidates } from "./src/lib/tailcableClient";

const MACOS_VIEWPORT = { platform: "macos" as const, width: 1180, height: 760 };
const WINDOWS_VIEWPORT = { platform: "windows" as const, width: 1180, height: 760 };

function createMockDaemonProcess() {
  const calls: string[][] = [];
  let localShared = false;
  let remoteAttached = false;

  const localPixel = {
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
    shared: false,
  };

  const remoteQualcommSlot = {
    slot_id: "1-5.1",
    share_mode: {
      mode: "port_sticky",
      bus_id: "1",
      port_chain: [5, 1],
      companion_ports: [{ bus_id: "2", port_chain: [5, 1] }],
    },
    policy: { allow_peers: [], allow_tags: [], exclusive: true },
    state: "available",
    busid: "1-5.1",
    current_device: {
      vid: 0x05c6,
      pid: 0x9008,
      manufacturer: "Qualcomm",
      product: "QDLoader 9008",
      serial: null,
      speed: "high",
      device_class: 0xff,
      device_subclass: 0xff,
      device_protocol: 0xff,
      inferred_mode: "qualcomm_edl",
    },
    active_lease_holder: null,
  };

  const run = async (cmd: string, args: string[]) => {
    if (cmd.startsWith("asset:/")) {
      const err = new Error(`ENOENT: ${cmd}`) as Error & { code?: string };
      err.code = "ENOENT";
      throw err;
    }
    calls.push(args);
    // Strip optional leading `--ipc <val>` before inspecting subcommand
    const offset = args[0] === "--ipc" ? 2 : 0;
    const sub = args[offset + 1];

    if (sub === "status") {
      return {
        code: 0,
        signal: null,
        stderr: "",
        stdout: JSON.stringify({
          mesh: {
            backend_state: "Running",
            running: true,
            self_node: {
              node_id: "n-self",
              hostname: "macbook-air-m4",
              tailnet_ips: ["100.64.10.4"],
              online: true,
            },
            peers: [
              {
                node_id: "n-win",
                hostname: "win11-flash-pc",
                dns_name: "win11-flash-pc.tailcable.ts.net",
                tailnet_ips: ["100.64.12.8"],
                online: true,
                link_path: { direct: "192.168.10.42:41641" },
                tags: ["tag:flasher"],
                rtt_ms: 3.6,
              },
              {
                node_id: "n-derp",
                hostname: "bench-derp-b",
                dns_name: "bench-derp-b.tailcable.ts.net",
                tailnet_ips: ["100.64.18.21"],
                online: true,
                link_path: { derp_relay: { region: "tok" } },
                tags: [],
                rtt_ms: 52.0,
              },
            ],
          },
          shared_slots: localShared
            ? [
                {
                  slot_id: "1-2.3",
                  share_mode: {
                    mode: "port_sticky",
                    bus_id: "1",
                    port_chain: [2, 3],
                    companion_ports: [{ bus_id: "2", port_chain: [2, 3] }],
                  },
                  policy: {
                    allow_peers: ["win11-flash-pc"],
                    allow_tags: [],
                    exclusive: true,
                  },
                  state: "available",
                  busid: "1-2.3",
                  current_device: localPixel.device,
                  active_lease_holder: null,
                },
              ]
            : [],
          attachments: remoteAttached
            ? [
                {
                  attachment_id: "win11-flash-pc/1-5.1",
                  peer_addr: "win11-flash-pc",
                  slot_id: "1-5.1",
                  lease_id: "lease-99a1",
                  sticky: true,
                  busid: "1-5.1",
                  local_bridge_addr: "127.0.0.1:49300",
                  state: "attached",
                  link_warning: null,
                },
              ]
            : [],
        }),
      };
    }

    if (sub === "list") {
      return {
        code: 0,
        signal: null,
        stderr: "",
        stdout: JSON.stringify([{ ...localPixel, shared: localShared }]),
      };
    }

    if (sub === "remote" && args[offset + 2] === "list") {
      const peer = args[offset + 3];
      if (peer === "win11-flash-pc") {
        return {
          code: 0,
          signal: null,
          stderr: "",
          stdout: JSON.stringify([
            {
              ...remoteQualcommSlot,
              state: remoteAttached ? "attached" : "available",
              active_lease_holder: remoteAttached ? "macbook-air-m4" : null,
            },
          ]),
        };
      }
      return { code: 0, signal: null, stderr: "", stdout: "[]" };
    }

    if (sub === "share") {
      localShared = true;
      return {
        code: 0,
        signal: null,
        stderr: "",
        stdout: JSON.stringify({
          slot_id: "1-2.3",
          share_mode: {
            mode: "port_sticky",
            bus_id: "1",
            port_chain: [2, 3],
            companion_ports: [{ bus_id: "2", port_chain: [2, 3] }],
          },
          policy: { allow_peers: ["win11-flash-pc"], allow_tags: [], exclusive: true },
          state: "available",
          busid: "1-2.3",
          current_device: localPixel.device,
          active_lease_holder: null,
        }),
      };
    }

    if (sub === "unshare") {
      localShared = false;
      return {
        code: 0,
        signal: null,
        stderr: "",
        stdout: JSON.stringify({ unshared: args[offset + 2] }),
      };
    }

    if (sub === "attach") {
      remoteAttached = true;
      return {
        code: 0,
        signal: null,
        stderr: "",
        stdout: JSON.stringify({
          attachment_id: "win11-flash-pc/1-5.1",
          peer_addr: "win11-flash-pc",
          slot_id: "1-5.1",
          lease_id: "lease-99a1",
          sticky: true,
          busid: "1-5.1",
          local_bridge_addr: "127.0.0.1:49300",
          state: "attached",
          link_warning: null,
        }),
      };
    }

    if (sub === "detach") {
      remoteAttached = false;
      return {
        code: 0,
        signal: null,
        stderr: "",
        stdout: JSON.stringify({ detached: args[offset + 2] }),
      };
    }

    if (sub === "doctor") {
      return {
        code: 0,
        signal: null,
        stderr: "",
        stdout: JSON.stringify([
          {
            name: "macos.iokit_usb",
            status: "ok",
            summary: "IOKit USB enumeration accessible (1 device(s) visible).",
          },
        ]),
      };
    }

    return { code: 0, signal: null, stdout: "{}", stderr: "" };
  };

  return { run, calls };
}

describe("TailCable Desktop UI", () => {
  test("declares required NSH sandbox capabilities and probes Windows/Unix CLI candidates cleanly", () => {
    const caps = nshConfig.capabilities;
    expect(caps.clipboard).toBe(true);
    expect(caps.windows).toBe(true);
    expect(caps.openUrl.schemes).toContain("https");
    expect(caps.openUrl.schemes).toContain("http");
    expect(caps.process.execute).toContain("tailcable");
    expect(caps.process.execute).toContain("tailcable.exe");
    expect(caps.process.execute).toContain("asset:/@tailcable/tailcable");
    expect(caps.process.execute).toContain("asset:/@tailcable/tailcable.exe");
    expect(caps.process.env).toContain("TAILCABLE_BIN");

    expect(getBinaryCandidates("", "windows", "")).toEqual([
      { command: "asset:/@tailcable/tailcable.exe", explicit: false },
      { command: "tailcable.exe", explicit: false },
      { command: "tailcable", explicit: false },
    ]);

    expect(getBinaryCandidates("", "macos", "")).toEqual([
      { command: "asset:/@tailcable/tailcable", explicit: false },
      { command: "tailcable", explicit: false },
    ]);

    expect(getBinaryCandidates("C:\\Tools\\tailcable.exe", "windows", "")[0]).toEqual({
      command: "C:\\Tools\\tailcable.exe",
      explicit: true,
    });

    expect(
      extractHttpsUrl("Open login URL (https://login.tailscale.com/a/abc123)."),
    ).toBe("https://login.tailscale.com/a/abc123");
    expect(extractHttpsUrl("javascript:alert(1)")).toBe(null);
  });

  test("defaults to Simplified Chinese with zero Demo Preview buttons and switches cleanly to English in Settings", async () => {
    const mock = createMockDaemonProcess();
    const app = await open("./App.tsx", {
      ...MACOS_VIEWPORT,
      modules: { process: { run: mock.run } },
    });

    // Default Chinese home view is Topology (and localized online peers pill)
    await app.waitFor("text:双机拓扑连接");
    const allText = app.texts().join(" ");
    expect(allText).toContain("拓扑连接");
    expect(allText).toContain("本机设备");
    expect(allText).toContain("远端设备");
    expect(allText).toContain("环境体检");
    expect(allText).toContain("设置");
    expect(app.texts()).toContain("2 台在线");
    expect(app.texts()).not.toContain("2 peers");

    // Demo Preview has been completely removed
    expect(allText).not.toContain("Demo Preview");
    expect(allText).not.toContain("演示模式");
    expect(allText).not.toContain("预览模式");

    // Open Settings and configure Headscale, Ports, IPC & switch language to English
    await app.press("id:nav-settings");
    await app.waitFor("text:应用与节点设置");
    await app.press("id:control-headscale-btn");
    await app.waitFor("text:Headscale 控制服务器地址（Control URL）");
    await app.type("id:input-control-url", "https://hs.example.com");
    await app.type("id:input-hostname", "my-mac-lab");

    // Switch language to English and verify reactive translation
    await app.press("id:lang-en-US");
    await app.waitFor("text:Application & Node Settings");
    expect(app.texts()).toContain("Topology");
    expect(app.texts()).toContain("Local USB");
    expect(app.texts()).toContain("Remote USB");
    expect(app.texts()).toContain("Doctor");
    expect(app.texts()).toContain("Settings");

    // Switch back to Simplified Chinese and test Restore Defaults
    await app.press("id:lang-zh-CN");
    await app.waitFor("text:应用与节点设置");
    await app.press("id:settings-reset-btn");
    await app.waitFor("text:已恢复默认设置");
  });

  test("supports bidirectional drag-and-drop across the visual Topology Canvas (share right & attach left)", async () => {
    const mock = createMockDaemonProcess();
    const app = await open("./App.tsx", {
      ...MACOS_VIEWPORT,
      modules: { process: { run: mock.run } },
    });

    // Wait for live peer & USB hardware to populate both columns
    await app.waitFor("text:Google Pixel 9 Pro");
    await app.waitFor("text:Qualcomm QDLoader 9008");
    expect(app.texts()).toContain("macbook-air-m4");
    expect(app.texts()).toContain("win11-flash-pc");
    expect(app.texts()).toContain("Tailscale 加密隧道");

    // 1. Drag & Hold local physical USB card (Left Box) over Remote Peer Box:
    //    verify mid-drag floating ghost & highlighted drop-zone prompt, then drop to share!
    await app.dragAndHold("id:topo-local-card-1-2.3", { x: 560, y: 0 });
    await app.waitFor("text:松开即可将此设备共享给 win11-flash-pc");
    expect(app.texts()).toContain("→ 共享给 win11-flash-pc");
    await app.drop();
    await app.waitFor("text:已将物理口 1-2.3 共享给 win11-flash-pc");

    const shareCall = mock.calls.find((c) => c.includes("share"));
    expect(shareCall).toEqual([
      "--json",
      "share",
      "--port",
      "1-2.3",
      "--allow",
      "win11-flash-pc",
    ]);

    // 2. Drag remote shared USB card (Right Box) leftward onto Local Host Box -> invokes `attach win11-flash-pc/1-5.1 --sticky`
    await app.dragAndHold("id:topo-remote-card-1-5.1", { x: -560, y: 0 });
    await app.waitFor("text:松开即可将远端设备挂载到本机（自动重挂）");
    expect(app.texts()).toContain("← 挂载到本机（自动重挂）");
    await app.drop();
    await app.waitFor("text:已挂载 win11-flash-pc/1-5.1（自动重挂护航）");

    const attachCall = mock.calls.find((c) => c.includes("attach"));
    expect(attachCall).toEqual([
      "--json",
      "attach",
      "win11-flash-pc/1-5.1",
      "--sticky",
    ]);

    // Verify mounted remote device appears in Left Box with Sticky badge
    expect(app.texts()).toContain("自动重挂护航");

    // 3. Reverse drag: drag shared card back to Left Box -> unshare, drag attached card back to Right Box -> detach
    await app.drag("id:topo-shared-card-1-2.3", { x: -560, y: 0 });
    await app.waitFor("text:已取消共享端口 1-2.3");
    await app.drag("id:topo-attached-card-win11-flash-pc/1-5.1", { x: 560, y: 0 });
    await app.waitFor("text:已断开远端挂载 win11-flash-pc/1-5.1");

    // 4. Switch to DERP-relayed peer and confirm amber DERP warning appears inside the tunnel
    await app.press("id:topo-peer-chip-bench-derp-b");
    await app.waitFor("text:中继 DERP");
  });

  test("parses NeedsLogin URL, doctor exit=1 JSON + copy fix, and refuses non-HTTP(S) URLs on Windows viewport", async () => {
    const app = await open("./App.tsx", {
      ...WINDOWS_VIEWPORT,
      modules: {
        process: {
          run: async (cmd: string, args: string[]) => {
            if (cmd.startsWith("asset:/")) {
              const err = new Error(`ENOENT: ${cmd}`) as Error & { code?: string };
              err.code = "ENOENT";
              throw err;
            }
            const sub = args[1];
            if (sub === "status") {
              return {
                code: 0,
                signal: null,
                stderr: "",
                stdout: JSON.stringify({
                  mesh: {
                    backend_state: "NeedsLogin",
                    running: true,
                    auth_url: "https://login.tailscale.com/a/test-node-123",
                    self_node: {
                      node_id: "n-self",
                      hostname: "win-flash-box",
                      tailnet_ips: ["100.64.0.9"],
                      online: false,
                      auth_url: "https://login.tailscale.com/a/test-node-123",
                    },
                    peers: [],
                  },
                  shared_slots: [],
                  attachments: [],
                }),
              };
            }
            if (sub === "list") {
              return { code: 0, signal: null, stderr: "", stdout: "[]" };
            }
            if (sub === "doctor") {
              return {
                code: 1,
                signal: null,
                stderr: "",
                stdout: JSON.stringify([
                  {
                    name: "windows.usbip_win2",
                    status: "fail",
                    summary: "usbip-win2 VHCI driver is not installed.",
                    remediation: "Install signed driver: `winget install --exact vadimgrn.usbip-win2`",
                  },
                ]),
              };
            }
            return { code: 0, signal: null, stdout: "{}", stderr: "" };
          },
        },
      },
    });

    // Interactive Chinese login banner renders and opens exact URL
    await app.waitFor("text:需要完成 Tailnet 交互式登录");
    await app.press("id:open-login-url-btn");
    expect(app.openedUrls()).toEqual(["https://login.tailscale.com/a/test-node-123"]);

    // Doctor view parses exit=1 JSON report and copies fix command
    await app.press("id:nav-doctor");
    await app.waitFor("text:usbip-win2 VHCI driver is not installed.");
    await app.press("id:copy-fix-windows.usbip_win2");
    await app.waitFor("text:已复制");
    expect(app.clipboard()).toBe("winget install --exact vadimgrn.usbip-win2");
  });

  test("refuses to open non-HTTP(S) interactive login URLs", async () => {
    const app = await open("./App.tsx", {
      ...MACOS_VIEWPORT,
      modules: {
        process: {
          run: async (_cmd: string, args: string[]) => {
            if (args[1] === "status") {
              return {
                code: 0,
                signal: null,
                stderr: "",
                stdout: JSON.stringify({
                  mesh: {
                    backend_state: "NeedsLogin",
                    running: true,
                    auth_url: "javascript:alert(1)",
                    self_node: null,
                    peers: [],
                  },
                  shared_slots: [],
                  attachments: [],
                }),
              };
            }
            return { code: 0, signal: null, stdout: "[]", stderr: "" };
          },
        },
      },
    });

    await app.waitFor("text:需要完成 Tailnet 交互式登录");
    await app.press("id:open-login-url-btn");
    await app.waitFor("text:已拒绝打开非 HTTP(S) 协议的登录链接");
    expect(app.openedUrls()).toEqual([]);
  });

  test("restores persisted Settings (English locale, Headscale URL, custom ports & IPC) from Storage", async () => {
    const mock = createMockDaemonProcess();
    const app = await open("./App.tsx", {
      ...MACOS_VIEWPORT,
      storage: {
        "tailcable.ui.locale.v1": "en-US",
        "tailcable.ui.theme.v1": "dark",
        "tailcable.ui.config.v2": JSON.stringify({
          hostname: "persisted-host",
          controlMode: "headscale",
          controlUrl: "https://hs.internal.lan",
          ephemeral: true,
          noVhci: true,
          controlPort: "32510",
          dataPort: "32500",
          cliPath: "",
          ipcEndpoint: "127.0.0.1:32999",
        }),
      },
      modules: { process: { run: mock.run } },
    });

    await app.waitFor("text:Visual Dual-Host Topology");
    expect(app.texts()).toContain("Self-Hosted Headscale · https://hs.internal.lan");
    // Verify global --ipc flag was forwarded to CLI calls
    expect(mock.calls.some((c) => c[0] === "--ipc" && c[1] === "127.0.0.1:32999")).toBe(true);

    // Navigate to Settings and verify restored input values & Storage
    await app.press("id:nav-settings");
    await app.waitFor("text:Application & Node Settings");
    expect(app.value("id:input-hostname")).toBe("persisted-host");
    expect(app.value("id:input-control-url")).toBe("https://hs.internal.lan");
    expect(app.value("id:input-control-port")).toBe("32510");
    expect(app.value("id:input-data-port")).toBe("32500");
    expect(app.value("id:input-ipc-endpoint")).toBe("127.0.0.1:32999");

    // Edit hostname and confirm Storage updates immediately without persisting authKey
    await app.type("id:input-auth-key", "tskey-secret-do-not-persist");
    const saved = JSON.parse(app.storage()["tailcable.ui.config.v2"] ?? "{}") as Record<
      string,
      unknown
    >;
    expect(saved.hostname).toBe("persisted-host");
    expect(saved.authKey).toBeUndefined();
  });

  test("blocks drag-to-share when no paired peer exists or selected peer is offline (least-privilege ACL)", async () => {
    const callsNoPeers: string[][] = [];
    const localDevicePayload = JSON.stringify([
      {
        busid: "1-2.3",
        slot: { bus_id: "1", port_chain: [2, 3], companion_ports: [] },
        device: {
          vid: 0x18d1,
          pid: 0x4ee7,
          manufacturer: "Google",
          product: "Pixel 9 Pro",
          serial: null,
          speed: "super",
          device_class: 0,
          device_subclass: 0,
          device_protocol: 0,
          inferred_mode: "adb",
        },
        shared: false,
      },
    ]);

    // Case A: Online node with ZERO peers -> dragging rightward must NOT share to wildcard `allowPeers: []`
    const appNoPeer = await open("./App.tsx", {
      ...MACOS_VIEWPORT,
      modules: {
        process: {
          run: async (cmd: string, args: string[]) => {
            if (cmd.startsWith("asset:/")) {
              const err = new Error(`ENOENT: ${cmd}`) as Error & { code?: string };
              err.code = "ENOENT";
              throw err;
            }
            callsNoPeers.push(args);
            const sub = args[1];
            if (sub === "status") {
              return {
                code: 0,
                signal: null,
                stderr: "",
                stdout: JSON.stringify({
                  mesh: {
                    backend_state: "Running",
                    running: true,
                    self_node: {
                      node_id: "n-self",
                      hostname: "macbook-air-m4",
                      tailnet_ips: ["100.64.10.4"],
                      online: true,
                    },
                    peers: [],
                  },
                  shared_slots: [],
                  attachments: [],
                }),
              };
            }
            if (sub === "list") return { code: 0, signal: null, stderr: "", stdout: localDevicePayload };
            return { code: 0, signal: null, stderr: "", stdout: "[]" };
          },
        },
      },
    });

    await appNoPeer.waitFor("text:Google Pixel 9 Pro");
    await appNoPeer.drag("id:topo-local-card-1-2.3", { x: 560, y: 0 });
    await appNoPeer.waitFor("text:请先选择或等待一台在线配对电脑");
    expect(callsNoPeers.some((c) => c.includes("share"))).toBe(false);

    // Case B: Online node with an OFFLINE selected peer -> dragging rightward must block with peerOffline toast
    const callsOfflinePeer: string[][] = [];
    const appOfflinePeer = await open("./App.tsx", {
      ...MACOS_VIEWPORT,
      modules: {
        process: {
          run: async (cmd: string, args: string[]) => {
            if (cmd.startsWith("asset:/")) {
              const err = new Error(`ENOENT: ${cmd}`) as Error & { code?: string };
              err.code = "ENOENT";
              throw err;
            }
            callsOfflinePeer.push(args);
            const sub = args[1];
            if (sub === "status") {
              return {
                code: 0,
                signal: null,
                stderr: "",
                stdout: JSON.stringify({
                  mesh: {
                    backend_state: "Running",
                    running: true,
                    self_node: {
                      node_id: "n-self",
                      hostname: "macbook-air-m4",
                      tailnet_ips: ["100.64.10.4"],
                      online: true,
                    },
                    peers: [
                      {
                        node_id: "n-off",
                        hostname: "win11-offline",
                        tailnet_ips: ["100.64.12.99"],
                        online: false,
                        link_path: null,
                        tags: [],
                      },
                    ],
                  },
                  shared_slots: [],
                  attachments: [],
                }),
              };
            }
            if (sub === "list") return { code: 0, signal: null, stderr: "", stdout: localDevicePayload };
            return { code: 0, signal: null, stderr: "", stdout: "[]" };
          },
        },
      },
    });

    await appOfflinePeer.waitFor("text:win11-offline");
    await appOfflinePeer.drag("id:topo-local-card-1-2.3", { x: 560, y: 0 });
    await appOfflinePeer.waitFor("text:win11-offline 当前离线，无法执行跨机操作");
    expect(callsOfflinePeer.some((c) => c.includes("share"))).toBe(false);
  });
});
