import {
  batch,
  Clipboard,
  computed,
  openUrl,
  platform,
  setColorScheme,
  signal,
  Storage,
} from "nsh";
import { createDemoDataset, type DemoDataset } from "./demoData";
import { formatSlotId } from "./format";
import {
  ProcessTailCableBridge,
  type DaemonProcessHandle,
  type TailCableBridge,
} from "./tailcableClient";
import type {
  AttachSlotRequest,
  DoctorReport,
  LocalAttachmentInfo,
  LocalUsbDeviceInfo,
  MeshPeer,
  MeshStatus,
  NavTab,
  NodeStartConfig,
  SharedSlotInfo,
  SharePortRequest,
  ThemePreference,
} from "./types";

const STORAGE_CONFIG_KEY = "tailcable.ui.config.v1";
const STORAGE_THEME_KEY = "tailcable.ui.theme.v1";

export interface ToastNotice {
  id: number;
  tone: "info" | "success" | "warning" | "danger";
  message: string;
}

export interface LogEntry {
  id: number;
  time: string;
  stream: "stdout" | "stderr" | "ui";
  text: string;
}

export type NodeDisplayState = "online" | "needs_login" | "starting" | "offline";

export interface CreateStoreOptions {
  bridge?: TailCableBridge;
  initialDemoMode?: boolean;
  autoRefresh?: boolean;
  pollIntervalMs?: number;
}

export function createAppStore(options: CreateStoreOptions = {}) {
  const bridge = options.bridge ?? new ProcessTailCableBridge();

  // Navigation & preferences
  const activeTab = signal<NavTab>("overview");
  const themePref = signal<ThemePreference>("system");
  const demoMode = signal<boolean>(options.initialDemoMode ?? false);

  // Node configuration (persisted except authKey)
  const config = signal<NodeStartConfig>({
    hostname: "",
    controlMode: "tailscale",
    controlUrl: "",
    authKey: "",
    ephemeral: false,
    noVhci: false,
    cliPath: "",
  });

  // Live / Demo state signals
  const meshStatus = signal<MeshStatus | null>(null);
  const localDevices = signal<LocalUsbDeviceInfo[]>([]);
  const sharedSlots = signal<SharedSlotInfo[]>([]);
  const attachments = signal<LocalAttachmentInfo[]>([]);
  const peers = signal<MeshPeer[]>([]);
  const selectedPeer = signal<string | null>(null);
  const remoteSlots = signal<SharedSlotInfo[]>([]);
  const remoteLoading = signal<boolean>(false);
  const remoteError = signal<string | null>(null);
  const doctorReports = signal<DoctorReport[]>([]);

  // Lifecycle & feedback signals
  const daemonStarting = signal<boolean>(false);
  const pendingAuthUrl = signal<string | null>(null);
  const resolvedBinary = signal<string | null>(null);
  const refreshing = signal<boolean>(false);
  const busyAction = signal<string | null>(null);
  const lastError = signal<string | null>(null);
  const lastUpdated = signal<number | null>(null);
  const toast = signal<ToastNotice | null>(null);
  const logs = signal<LogEntry[]>([]);

  let daemonHandle: DaemonProcessHandle | null = null;
  let demoData: DemoDataset = createDemoDataset(platform.os);
  let nextLogId = 1;
  let nextToastId = 1;
  let toastTimer: ReturnType<typeof setTimeout> | null = null;
  let pollTimer: ReturnType<typeof setInterval> | null = null;

  // Derived reactive views
  const authUrl = computed<string | null>(() => {
    const mesh = meshStatus();
    return mesh?.auth_url ?? mesh?.self_node?.auth_url ?? pendingAuthUrl();
  });

  const nodeState = computed<NodeDisplayState>(() => {
    const mesh = meshStatus();
    if (mesh?.self_node?.online) return "online";
    if (authUrl()) return "needs_login";
    if (daemonStarting() || (mesh && mesh.running)) return "starting";
    return "offline";
  });

  const linkHealthSummary = computed<{
    kind: "direct" | "derp" | "offline" | "idle";
    directCount: number;
    derpCount: number;
    onlinePeers: number;
    minDirectRttMs: number | null;
  }>(() => {
    if (nodeState() !== "online") {
      return {
        kind: "offline",
        directCount: 0,
        derpCount: 0,
        onlinePeers: 0,
        minDirectRttMs: null,
      };
    }
    const list = peers();
    let directCount = 0;
    let derpCount = 0;
    let onlinePeers = 0;
    let minDirectRttMs: number | null = null;

    for (const p of list) {
      if (p.online) onlinePeers += 1;
      if (p.link_path && "direct" in p.link_path) {
        directCount += 1;
        if (typeof p.rtt_ms === "number") {
          minDirectRttMs = minDirectRttMs === null ? p.rtt_ms : Math.min(minDirectRttMs, p.rtt_ms);
        }
      } else if (p.link_path && "derp_relay" in p.link_path) {
        derpCount += 1;
      }
    }

    if (directCount > 0) {
      return { kind: "direct", directCount, derpCount, onlinePeers, minDirectRttMs };
    }
    if (derpCount > 0) {
      return { kind: "derp", directCount, derpCount, onlinePeers, minDirectRttMs };
    }
    return { kind: "idle", directCount, derpCount, onlinePeers, minDirectRttMs };
  });

  const doctorIssueCount = computed<number>(() => {
    return doctorReports().filter((r) => r.status === "warn" || r.status === "fail").length;
  });

  const selectedPeerObj = computed<MeshPeer | null>(() => {
    const host = selectedPeer();
    if (!host) return null;
    return peers().find((p) => p.hostname === host) ?? null;
  });

  function pushLog(text: string, stream: "stdout" | "stderr" | "ui" = "ui") {
    const now = new Date();
    const time = [now.getHours(), now.getMinutes(), now.getSeconds()]
      .map((n) => String(n).padStart(2, "0"))
      .join(":");
    logs.update((prev) => {
      const next = [...prev, { id: nextLogId++, time, stream, text }];
      return next.length > 120 ? next.slice(next.length - 120) : next;
    });
  }

  function showToast(tone: ToastNotice["tone"], message: string) {
    if (toastTimer) clearTimeout(toastTimer);
    toast.set({ id: nextToastId++, tone, message });
    toastTimer = setTimeout(() => {
      toast.set(null);
    }, 4000);
  }

  function updateConfig(patch: Partial<NodeStartConfig>) {
    config.update((prev) => {
      const next = { ...prev, ...patch };
      bridge.setCustomBinaryPath(next.cliPath);
      const persistable = {
        hostname: next.hostname,
        controlMode: next.controlMode,
        controlUrl: next.controlUrl,
        ephemeral: next.ephemeral,
        noVhci: next.noVhci,
        cliPath: next.cliPath,
      };
      void Storage.setItem(STORAGE_CONFIG_KEY, JSON.stringify(persistable)).catch(() => {});
      return next;
    });
  }

  function setThemePreference(pref: ThemePreference) {
    themePref.set(pref);
    setColorScheme(pref);
    void Storage.setItem(STORAGE_THEME_KEY, pref).catch(() => {});
  }

  function loadDemoIntoSignals() {
    batch(() => {
      meshStatus.set(demoData.mesh);
      localDevices.set([...demoData.localDevices]);
      sharedSlots.set([...demoData.sharedSlots]);
      attachments.set([...demoData.attachments]);
      peers.set([...demoData.mesh.peers]);
      doctorReports.set([...demoData.doctorReports]);
      pendingAuthUrl.set(null);
      lastError.set(null);
      lastUpdated.set(Date.now());
      const currentSelected = selectedPeer();
      const firstOnline = demoData.mesh.peers.find((p) => p.online)?.hostname ?? null;
      const targetPeer =
        currentSelected && demoData.mesh.peers.some((p) => p.hostname === currentSelected)
          ? currentSelected
          : firstOnline;
      selectedPeer.set(targetPeer);
      remoteSlots.set(targetPeer ? [...(demoData.remoteSlotsByPeer[targetPeer] ?? [])] : []);
      remoteError.set(null);
    });
  }

  async function selectPeer(hostname: string) {
    selectedPeer.set(hostname);
    remoteError.set(null);

    if (demoMode()) {
      remoteSlots.set([...(demoData.remoteSlotsByPeer[hostname] ?? [])]);
      return;
    }

    if (nodeState() !== "online") {
      remoteSlots.set([]);
      return;
    }

    remoteLoading.set(true);
    try {
      const slots = await bridge.remoteList(hostname);
      if (selectedPeer() === hostname) {
        remoteSlots.set(slots);
      }
    } catch (err) {
      if (selectedPeer() === hostname) {
        remoteSlots.set([]);
        remoteError.set(err instanceof Error ? err.message : String(err));
      }
    } finally {
      remoteLoading.set(false);
    }
  }

  async function runDoctor() {
    if (demoMode()) {
      doctorReports.set([...demoData.doctorReports]);
      showToast("info", "Refreshed sample environment checks.");
      return;
    }
    try {
      const reports = await bridge.doctor();
      doctorReports.set(reports);
      resolvedBinary.set(bridge.getResolvedBinary());
      lastError.set(null);
    } catch (err) {
      lastError.set(err instanceof Error ? err.message : String(err));
    }
  }

  async function refreshAll(includeDoctor = false) {
    if (demoMode()) {
      loadDemoIntoSignals();
      return;
    }

    refreshing.set(true);
    try {
      const [statusRes, listRes, doctorRes] = await Promise.allSettled([
        bridge.status(),
        bridge.listLocal(),
        includeDoctor || doctorReports().length === 0
          ? bridge.doctor()
          : Promise.resolve(doctorReports()),
      ]);

      let firstError: string | null = null;

      batch(() => {
        if (statusRes.status === "fulfilled") {
          const payload = statusRes.value;
          if (payload) {
            meshStatus.set(payload.mesh);
            sharedSlots.set(payload.shared_slots);
            attachments.set(payload.attachments);
            peers.set(payload.mesh.peers ?? []);
            if (payload.mesh.self_node?.online) {
              daemonStarting.set(false);
              pendingAuthUrl.set(null);
            }
          } else {
            meshStatus.set(null);
            sharedSlots.set([]);
            attachments.set([]);
            peers.set([]);
          }
        } else {
          firstError =
            statusRes.reason instanceof Error
              ? statusRes.reason.message
              : String(statusRes.reason);
        }

        if (listRes.status === "fulfilled") {
          localDevices.set(listRes.value);
        } else if (!firstError) {
          firstError =
            listRes.reason instanceof Error ? listRes.reason.message : String(listRes.reason);
        }

        if (doctorRes.status === "fulfilled") {
          doctorReports.set(doctorRes.value);
        } else if (!firstError) {
          firstError =
            doctorRes.reason instanceof Error
              ? doctorRes.reason.message
              : String(doctorRes.reason);
        }

        resolvedBinary.set(bridge.getResolvedBinary());
        lastError.set(firstError);
        lastUpdated.set(Date.now());
      });

      const currentPeers = peers();
      const sel = selectedPeer();
      if (currentPeers.length > 0) {
        const nextPeer =
          sel && currentPeers.some((p) => p.hostname === sel)
            ? sel
            : currentPeers.find((p) => p.online)?.hostname ?? currentPeers[0].hostname;
        if (nextPeer !== sel || (activeTab() === "remote" && remoteSlots().length === 0)) {
          await selectPeer(nextPeer);
        }
      } else {
        selectedPeer.set(null);
        remoteSlots.set([]);
      }
    } finally {
      refreshing.set(false);
    }
  }

  async function startNode() {
    if (demoMode()) {
      demoData.mesh = {
        ...demoData.mesh,
        running: true,
        backend_state: "Running",
        self_node: demoData.mesh.self_node
          ? { ...demoData.mesh.self_node, online: true }
          : null,
      };
      loadDemoIntoSignals();
      pushLog("Demo TailCable node started (workstation-local · 100.64.10.4)", "ui");
      showToast("success", "TailCable node is online (Preview Mode).");
      return;
    }

    busyAction.set("start");
    daemonStarting.set(true);
    pendingAuthUrl.set(null);
    lastError.set(null);
    const cfg = config();
    pushLog(
      `Launching tailcable up (${cfg.controlMode === "headscale" && cfg.controlUrl ? cfg.controlUrl : "Tailscale"})...`,
      "ui",
    );

    try {
      daemonHandle = await bridge.spawnDaemon(cfg, {
        onLog: (line, stream) => pushLog(line, stream),
        onStartupInfo: (info) => {
          if (info.auth_url) {
            pendingAuthUrl.set(info.auth_url);
            daemonStarting.set(false);
            showToast("info", "Interactive login required — click Open Login URL.");
          }
          if (info.online || info.status === "running") {
            daemonStarting.set(false);
            void refreshAll(false);
          }
        },
        onExit: (code, sig) => {
          daemonHandle = null;
          daemonStarting.set(false);
          pushLog(
            `tailcable up exited (code=${code ?? "null"}, signal=${sig ?? "none"})`,
            code === 0 ? "ui" : "stderr",
          );
          void refreshAll(false);
        },
      });
      resolvedBinary.set(bridge.getResolvedBinary());
      showToast("info", `Daemon started (PID ${daemonHandle.pid}). Connecting to Tailnet...`);
      setTimeout(() => {
        void refreshAll(false);
      }, 1200);
    } catch (err) {
      daemonStarting.set(false);
      const msg = err instanceof Error ? err.message : String(err);
      lastError.set(msg);
      pushLog(`Failed to start daemon: ${msg}`, "stderr");
      showToast("danger", msg);
    } finally {
      busyAction.set(null);
    }
  }

  async function stopNode() {
    if (demoMode()) {
      demoData.mesh = {
        ...demoData.mesh,
        running: false,
        backend_state: "Stopped",
        self_node: demoData.mesh.self_node
          ? { ...demoData.mesh.self_node, online: false }
          : null,
      };
      loadDemoIntoSignals();
      pushLog("Demo TailCable node stopped.", "ui");
      showToast("info", "TailCable node stopped (Preview Mode).");
      return;
    }

    busyAction.set("stop");
    try {
      await bridge.down();
      if (daemonHandle) {
        daemonHandle.stop();
        daemonHandle = null;
      }
      batch(() => {
        daemonStarting.set(false);
        pendingAuthUrl.set(null);
        meshStatus.set(null);
        sharedSlots.set([]);
        attachments.set([]);
        peers.set([]);
      });
      pushLog("TailCable daemon stopped cleanly.", "ui");
      showToast("info", "TailCable node stopped.");
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      lastError.set(msg);
      showToast("danger", msg);
    } finally {
      busyAction.set(null);
    }
  }

  async function shareLocalDevice(req: SharePortRequest): Promise<boolean> {
    if (demoMode()) {
      const dev = demoData.localDevices.find((d) => formatSlotId(d.slot) === req.port);
      if (!dev) return false;
      dev.shared = true;
      const slotId = req.slotId?.trim() || req.port;
      const nextSlot: SharedSlotInfo = {
        slot_id: slotId,
        share_mode: {
          mode: "port_sticky",
          bus_id: dev.slot.bus_id,
          port_chain: [...dev.slot.port_chain],
          companion_ports: [...(dev.slot.companion_ports ?? [])],
        },
        policy: {
          allow_peers: req.allowPeers,
          allow_tags: req.allowTags,
          exclusive: req.exclusive,
        },
        state: "available",
        busid: dev.busid,
        current_device: dev.device,
        active_lease_holder: null,
      };
      demoData.sharedSlots = [
        ...demoData.sharedSlots.filter((s) => s.slot_id !== slotId),
        nextSlot,
      ];
      loadDemoIntoSignals();
      pushLog(`Shared physical port ${req.port} (slot=${slotId}) in Preview Mode`, "ui");
      showToast("success", `Port ${req.port} is now shared (Port-Sticky).`);
      return true;
    }

    busyAction.set(`share:${req.port}`);
    try {
      const shared = await bridge.sharePort(req);
      pushLog(`Shared physical port ${req.port} -> slot ${shared.slot_id}`, "ui");
      showToast("success", `Port ${shared.slot_id} shared (Port-Sticky).`);
      await refreshAll(false);
      return true;
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      showToast("danger", msg);
      return false;
    } finally {
      busyAction.set(null);
    }
  }

  async function unshareSlot(slotId: string) {
    if (demoMode()) {
      demoData.sharedSlots = demoData.sharedSlots.filter((s) => s.slot_id !== slotId);
      for (const dev of demoData.localDevices) {
        if (formatSlotId(dev.slot) === slotId || dev.busid === slotId) {
          dev.shared = false;
        }
      }
      loadDemoIntoSignals();
      pushLog(`Stopped sharing slot ${slotId} in Preview Mode`, "ui");
      showToast("info", `Stopped sharing slot ${slotId}.`);
      return;
    }

    busyAction.set(`unshare:${slotId}`);
    try {
      await bridge.unshare(slotId);
      pushLog(`Unshared slot ${slotId}`, "ui");
      showToast("info", `Stopped sharing slot ${slotId}.`);
      await refreshAll(false);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      showToast("danger", msg);
    } finally {
      busyAction.set(null);
    }
  }

  async function attachRemoteSlot(req: AttachSlotRequest) {
    const id = `${req.peer}/${req.slotId}`;
    if (demoMode()) {
      const peerObj = demoData.mesh.peers.find((p) => p.hostname === req.peer);
      const isDerp = Boolean(peerObj?.link_path && "derp_relay" in peerObj.link_path);
      const derpRegion =
        peerObj?.link_path && "derp_relay" in peerObj.link_path
          ? peerObj.link_path.derp_relay.region
          : "relay";
      const nextAtt: LocalAttachmentInfo = {
        attachment_id: id,
        peer_addr: req.peer,
        slot_id: req.slotId,
        lease_id: `lease-${Math.random().toString(16).slice(2, 9)}`,
        sticky: req.sticky,
        busid: req.slotId,
        local_bridge_addr: `127.0.0.1:${49220 + demoData.attachments.length}`,
        state: "attached",
        link_warning: isDerp
          ? `Peer ${req.peer} is routed via DERP relay (region: ${derpRegion}). Flashing via relay may stall.`
          : null,
      };
      demoData.attachments = [
        ...demoData.attachments.filter((a) => a.attachment_id !== id),
        nextAtt,
      ];
      const list = demoData.remoteSlotsByPeer[req.peer] ?? [];
      for (const s of list) {
        if (s.slot_id === req.slotId) {
          s.state = "attached";
          s.active_lease_holder = "workstation-local";
        }
      }
      loadDemoIntoSignals();
      pushLog(`Attached remote slot ${id} (sticky=${req.sticky}) in Preview Mode`, "ui");
      showToast("success", `Attached ${id}${req.sticky ? " (Auto-Reattach)" : ""}.`);
      return;
    }

    busyAction.set(`attach:${id}`);
    try {
      const att = await bridge.attach(req);
      pushLog(`Attached remote slot ${att.attachment_id} (lease=${att.lease_id})`, "ui");
      if (att.link_warning) {
        showToast("warning", `Attached ${att.attachment_id} — DERP relay warning active.`);
      } else {
        showToast("success", `Attached ${att.attachment_id} (Port-Sticky).`);
      }
      await refreshAll(false);
      if (selectedPeer()) {
        await selectPeer(selectedPeer()!);
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      showToast("danger", msg);
    } finally {
      busyAction.set(null);
    }
  }

  async function detachAttachment(attachmentId: string) {
    if (demoMode()) {
      const found = demoData.attachments.find((a) => a.attachment_id === attachmentId);
      demoData.attachments = demoData.attachments.filter((a) => a.attachment_id !== attachmentId);
      if (found) {
        const list = demoData.remoteSlotsByPeer[found.peer_addr] ?? [];
        for (const s of list) {
          if (s.slot_id === found.slot_id) {
            s.state = "available";
            s.active_lease_holder = null;
          }
        }
      }
      loadDemoIntoSignals();
      pushLog(`Detached ${attachmentId} in Preview Mode`, "ui");
      showToast("info", `Detached ${attachmentId}.`);
      return;
    }

    busyAction.set(`detach:${attachmentId}`);
    try {
      await bridge.detach(attachmentId);
      pushLog(`Detached ${attachmentId}`, "ui");
      showToast("info", `Detached ${attachmentId}.`);
      await refreshAll(false);
      if (selectedPeer()) {
        await selectPeer(selectedPeer()!);
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      showToast("danger", msg);
    } finally {
      busyAction.set(null);
    }
  }

  function setDemoMode(enabled: boolean) {
    demoMode.set(enabled);
    if (enabled) {
      demoData = createDemoDataset(platform.os);
      loadDemoIntoSignals();
      pushLog("Switched to Interactive Preview Mode (sample topology & Tailnet peers).", "ui");
    } else {
      pushLog("Switched to Live Daemon Mode.", "ui");
      void refreshAll(true);
    }
  }

  async function copyText(text: string, label = "Copied to clipboard") {
    try {
      await Clipboard.writeText(text);
      showToast("success", label);
    } catch {
      showToast("warning", "Could not access system clipboard.");
    }
  }

  async function openLoginUrl(url: string) {
    const trimmed = url.trim();
    if (!/^https?:\/\//i.test(trimmed)) {
      showToast("warning", "Refused to open non-HTTP(S) login URL.");
      return;
    }
    try {
      const res = await openUrl(trimmed);
      if (!res.opened) {
        await copyText(trimmed, "Browser did not open — login URL copied to clipboard.");
      }
    } catch {
      await copyText(trimmed, "Login URL copied to clipboard.");
    }
  }

  async function init() {
    try {
      const [rawCfg, rawTheme] = await Promise.all([
        Storage.getItem(STORAGE_CONFIG_KEY),
        Storage.getItem(STORAGE_THEME_KEY),
      ]);
      if (rawCfg) {
        const parsed = JSON.parse(rawCfg) as Partial<NodeStartConfig>;
        config.update((prev) => {
          const next = {
            ...prev,
            hostname: typeof parsed.hostname === "string" ? parsed.hostname : prev.hostname,
            controlMode:
              parsed.controlMode === "headscale" ? ("headscale" as const) : ("tailscale" as const),
            controlUrl: typeof parsed.controlUrl === "string" ? parsed.controlUrl : prev.controlUrl,
            ephemeral: Boolean(parsed.ephemeral),
            noVhci: Boolean(parsed.noVhci),
            cliPath: typeof parsed.cliPath === "string" ? parsed.cliPath : prev.cliPath,
          };
          bridge.setCustomBinaryPath(next.cliPath);
          return next;
        });
      }
      if (rawTheme === "light" || rawTheme === "dark" || rawTheme === "system") {
        themePref.set(rawTheme);
        setColorScheme(rawTheme);
      }
    } catch {
      // Ignore storage read issues in ephemeral/headless environments.
    }

    if (demoMode()) {
      loadDemoIntoSignals();
    } else if (options.autoRefresh !== false) {
      await refreshAll(true);
    }

    const pollMs = options.pollIntervalMs ?? 5_000;
    if (pollMs > 0 && options.autoRefresh !== false) {
      pollTimer = setInterval(() => {
        if (!demoMode() && !refreshing()) {
          void refreshAll(false);
        }
      }, pollMs);
    }
  }

  function dispose() {
    if (pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
    if (toastTimer) {
      clearTimeout(toastTimer);
      toastTimer = null;
    }
    if (daemonHandle) {
      daemonHandle.stop();
      daemonHandle = null;
    }
  }

  return {
    // Signals
    activeTab,
    themePref,
    demoMode,
    config,
    meshStatus,
    localDevices,
    sharedSlots,
    attachments,
    peers,
    selectedPeer,
    selectedPeerObj,
    remoteSlots,
    remoteLoading,
    remoteError,
    doctorReports,
    daemonStarting,
    authUrl,
    nodeState,
    linkHealthSummary,
    doctorIssueCount,
    resolvedBinary,
    refreshing,
    busyAction,
    lastError,
    lastUpdated,
    toast,
    logs,
    // Actions
    init,
    dispose,
    updateConfig,
    setThemePreference,
    setDemoMode,
    refreshAll,
    runDoctor,
    startNode,
    stopNode,
    shareLocalDevice,
    unshareSlot,
    selectPeer,
    attachRemoteSlot,
    detachAttachment,
    copyText,
    openLoginUrl,
    dismissToast: () => toast.set(null),
    clearLogs: () => logs.set([]),
  };
}

export type AppStore = ReturnType<typeof createAppStore>;
