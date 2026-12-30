import { describe, expect, open, test } from "nsh/test";
import nshConfig from "./nsh.json";
import { extractHttpsUrl, getBinaryCandidates } from "./src/lib/tailcableClient";

const MACOS_VIEWPORT = { platform: "macos" as const, width: 1140, height: 760 };
const WINDOWS_VIEWPORT = { platform: "windows" as const, width: 1140, height: 760 };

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

    const winCandidates = getBinaryCandidates("", "windows", "");
    expect(winCandidates).toEqual([
      { command: "asset:/@tailcable/tailcable.exe", explicit: false },
      { command: "tailcable.exe", explicit: false },
      { command: "tailcable", explicit: false },
    ]);

    const macCandidates = getBinaryCandidates("", "macos", "");
    expect(macCandidates).toEqual([
      { command: "asset:/@tailcable/tailcable", explicit: false },
      { command: "tailcable", explicit: false },
    ]);

    const customCandidates = getBinaryCandidates("C:\\Tools\\tailcable.exe", "windows", "");
    expect(customCandidates[0]).toEqual({
      command: "C:\\Tools\\tailcable.exe",
      explicit: true,
    });

    // Trailing punctuation is stripped from stderr login URLs
    expect(
      extractHttpsUrl("Open login URL (https://login.tailscale.com/a/abc123)."),
    ).toBe("https://login.tailscale.com/a/abc123");
    expect(extractHttpsUrl("javascript:alert(1)")).toBe(null);
  });

  test("renders overview shell and switches between Tailscale and Headscale control server", async () => {
    const app = await open("./App.tsx", MACOS_VIEWPORT);
    expect(app.texts()).toContain("TailCable");
    expect(app.texts()).toContain("Node Overview");
    expect(app.texts()).toContain("Tailscale Official");

    await app.press("id:control-headscale-btn");
    await app.waitFor("text:Headscale Control URL");
    await app.type("id:input-control-url", "https://hs.example.com");
    expect(app.texts()).toContain("https://hs.example.com");

    // Theme switching works cleanly across Light / Dark / Auto
    await app.press("id:theme-dark");
    await app.press("id:theme-light");
    await app.press("id:theme-system");
  });

  test("enables Demo Preview and exercises Local USB Port-Sticky share, filters & unshare flow", async () => {
    const app = await open("./App.tsx", MACOS_VIEWPORT);

    await app.press("id:demo-mode-switch");
    await app.waitFor("text:Interactive Demo Preview Active");
    expect(app.texts()).toContain("workstation-local");
    expect(app.texts()).toContain("100.64.10.4");

    // Navigate to Local USB (Host A)
    await app.press("id:nav-local");
    await app.waitFor("text:Local USB Devices");
    expect(app.texts()).toContain("Google Pixel 9 Pro");
    expect(app.texts()).toContain("ADB");
    expect(app.texts()).toContain("Slot 1-2.3");
    expect(app.texts()).toContain("USB2/3 Companion 2-2.3");
    expect(app.texts()).toContain("Espressif ESP32-S3 USB JTAG/Serial");

    // Exercise category filter pills
    await app.press("id:filter-debug");
    expect(app.texts()).toContain("Espressif ESP32-S3 USB JTAG/Serial");
    expect(app.texts()).toContain("STMicroelectronics ST-LINK/V3SET");
    await app.press("id:filter-all");

    // Open Share Port modal for ESP32-S3 (Slot 1-4.1) and share it
    await app.press("id:share-btn-1-4.1");
    await app.waitFor("text:Share Physical USB Port (Port-Sticky)");
    await app.press("id:confirm-share-btn");
    await app.waitFor("text:Port 1-4.1 is now shared (Port-Sticky).");

    // Unshare Slot 1-4.1
    await app.press("id:unshare-btn-1-4.1");
    await app.waitFor("text:Stopped sharing slot 1-4.1.");
  });

  test("shows Remote Peers with Direct P2P vs DERP pre-flash warning and sticky attach/detach", async () => {
    const app = await open("./App.tsx", WINDOWS_VIEWPORT);
    await app.press("id:demo-mode-switch");
    await app.waitFor("text:Interactive Demo Preview Active");

    // Navigate to Remote USB (Client B)
    await app.press("id:nav-remote");
    await app.waitFor("text:Remote Peers & USB");
    expect(app.texts()).toContain("lab-linux-a");
    expect(app.texts()).toContain("Direct P2P · 4.2 ms");
    expect(app.texts()).toContain("bench-win-b");
    expect(app.texts()).toContain("DERP (tok) · 49 ms");
    expect(app.texts()).toContain("Re-enumerating...");

    // Switch to DERP-relayed peer and confirm prominent amber pre-flash warning
    await app.press("id:peer-item-bench-win-b");
    await app.waitFor("text:Pre-Flash Warning: Relayed via DERP (Not Direct P2P)");

    // Attach slot 1-5.2 and then detach it
    await app.press("id:attach-btn-1-5.2");
    await app.waitFor("text:Attached bench-win-b/1-5.2 (Auto-Reattach).");
    await app.press("id:detach-btn-1-5.2");
    await app.waitFor("text:Detached bench-win-b/1-5.2.");
  });

  test("displays Environment Doctor checks and copies remediation commands", async () => {
    const app = await open("./App.tsx", WINDOWS_VIEWPORT);
    await app.press("id:demo-mode-switch");
    await app.waitFor("text:Interactive Demo Preview Active");

    await app.press("id:nav-doctor");
    await app.waitFor("text:Environment Doctor");
    expect(app.texts()).toContain("System & Driver Readiness");
    expect(app.texts()).toContain("Windows Client Virtual USB Driver (usbip-win2)");
    expect(app.texts()).toContain("usbip-win2 (Signed VHCI Driver)");
    expect(app.texts()).toContain("vhci_hcd (Kernel Virtual USB)");

    await app.press("id:copy-ref-usbip-win2");
    await app.waitFor("text:Copied!");
    expect(app.clipboard()).toBe("winget install --exact vadimgrn.usbip-win2");
  });

  test("parses live CLI JSON payloads (NeedsLogin URL, DERP peer, doctor exit=1) and probes asset:/@tailcable", async () => {
    const triedCommands: string[] = [];
    const calls: string[][] = [];
    const app = await open("./App.tsx", {
      ...WINDOWS_VIEWPORT,
      modules: {
        process: {
          run: async (cmd: string, args: string[]) => {
            triedCommands.push(cmd);
            // Simulate asset:/@tailcable/tailcable.exe unavailable in dev/test, falling back cleanly
            if (cmd.startsWith("asset:/")) {
              const err = new Error(`ENOENT: ${cmd}`) as Error & { code?: string };
              err.code = "ENOENT";
              throw err;
            }
            calls.push(args);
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
              return {
                code: 0,
                signal: null,
                stderr: "",
                stdout: JSON.stringify([
                  {
                    busid: "1-3.2",
                    slot: {
                      bus_id: "1",
                      port_chain: [3, 2],
                      companion_ports: [{ bus_id: "2", port_chain: [3, 2] }],
                    },
                    device: {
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
                    shared: false,
                  },
                ]),
              };
            }
            if (sub === "doctor") {
              // Simulate doctor returning exit code 1 with a failing check!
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

    // Interactive login banner renders and opens the exact URL
    await app.waitFor("text:Tailnet Interactive Login Required");
    await app.press("id:open-login-url-btn");
    expect(app.openedUrls()).toEqual(["https://login.tailscale.com/a/test-node-123"]);

    // Local USB parsed real Qualcomm EDL 9008 device & companion port
    await app.press("id:nav-local");
    await app.waitFor("text:Qualcomm QDLoader 9008");
    expect(app.texts()).toContain("EDL 9008");
    expect(app.texts()).toContain("VID:PID 05c6:9008");
    expect(app.texts()).toContain("USB2/3 Companion 2-3.2");

    // Doctor parsed exit code 1 JSON report and extracted copyable winget command
    await app.press("id:nav-doctor");
    await app.waitFor("text:usbip-win2 VHCI driver is not installed.");
    await app.press("id:copy-fix-windows.usbip_win2");
    expect(app.clipboard()).toBe("winget install --exact vadimgrn.usbip-win2");

    expect(triedCommands.some((c) => c.startsWith("asset:/@tailcable/"))).toBe(true);
    expect(calls.some((c) => c.includes("doctor"))).toBe(true);
    expect(calls.some((c) => c.includes("list"))).toBe(true);
    expect(calls.some((c) => c.includes("status"))).toBe(true);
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

    await app.waitFor("text:Tailnet Interactive Login Required");
    await app.press("id:open-login-url-btn");
    await app.waitFor("text:Refused to open non-HTTP(S) login URL.");
    expect(app.openedUrls()).toEqual([]);
  });
});
