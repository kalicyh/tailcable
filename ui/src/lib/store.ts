import {
  batch,
  Clipboard,
  computed,
  openUrl,
  setColorScheme,
  signal,
  Storage,
} from "nsh";
import { translate, type I18nKey } from "./i18n";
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
  Locale,
  MeshPeer,
  MeshStatus,
  NavTab,
  NodeStartConfig,
  SharedSlotInfo,
  SharePortRequest,
  ThemePreference,
} from "./types";

const STORAGE_CONFIG_KEY = "tailcable.ui.config.v2";
const STORAGE_THEME_KEY = "tailcable.ui.theme.v1";
const STORAGE_LOCALE_KEY = "tailcable.ui.locale.v1";

export const DEFAULT_NODE_CONFIG: NodeStartConfig = {
  hostname: "",
  controlMode: "tailscale",
  controlUrl: "",
  authKey: "",
  ephemeral: false,
  noVhci: false,
  controlPort: "32410",
  dataPort: "32400",
  cliPath: "",
  ipcEndpoint: "",
};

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
  autoRefresh?: boolean;
  pollIntervalMs?: number;
}

export function createAppStore(options: CreateStoreOptions = {}) {
  const bridge = options.bridge ?? new ProcessTailCableBridge();

  // Navigation & user preferences (default Chinese zh-CN, Topology home)
  const activeTab = signal<NavTab>("topology");
  const locale = signal<Locale>("zh-CN");
  const themePref = signal<ThemePreference>("system");

  // Node configuration (persisted except authKey)
  const config = signal<NodeStartConfig>({ ...DEFAULT_NODE_CONFIG });
  const configChangedWhileRunning = signal<boolean>(false);

  // Live backend state signals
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
  let nextLogId = 1;
  let nextToastId = 1;
  let toastTimer: ReturnType<typeof setTimeout> | null = null;
  let pollTimer: ReturnType<typeof setInterval> | null = null;

  function t(key: I18nKey, params?: Record<string, string | number>): string {
    return translate(locale(), key, params);
  }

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

  function persistConfig(next: NodeStartConfig) {
    const persistable = {
      hostname: next.hostname,
      controlMode: next.controlMode,
      controlUrl: next.controlUrl,
      ephemeral: next.ephemeral,
      noVhci: next.noVhci,
      controlPort: next.controlPort,
      dataPort: next.dataPort,
      cliPath: next.cliPath,
      ipcEndpoint: next.ipcEndpoint,
    };
    void Storage.setItem(STORAGE_CONFIG_KEY, JSON.stringify(persistable)).catch(() => {});
  }

  function updateConfig(patch: Partial<NodeStartConfig>) {
    config.update((prev) => {
      const next = { ...prev, ...patch };
      bridge.setCustomBinaryPath(next.cliPath);
      bridge.setIpcEndpoint(next.ipcEndpoint);
      persistConfig(next);
      return next;
    });
    const st = nodeState();
    if (st === "online" || st === "needs_login" || st === "starting") {
      configChangedWhileRunning.set(true);
    }
  }

  function setLocalePreference(next: Locale) {
    locale.set(next);
    void Storage.setItem(STORAGE_LOCALE_KEY, next).catch(() => {});
  }

  function setThemePreference(pref: ThemePreference) {
    themePref.set(pref);
    setColorScheme(pref);
    void Storage.setItem(STORAGE_THEME_KEY, pref).catch(() => {});
  }

  function resetPreferences() {
    batch(() => {
      config.set({ ...DEFAULT_NODE_CONFIG });
      bridge.setCustomBinaryPath("");
      bridge.setIpcEndpoint("");
      persistConfig(DEFAULT_NODE_CONFIG);
      setThemePreference("system");
      setLocalePreference("zh-CN");
      if (nodeState() === "online" || nodeState() === "needs_login" || nodeState() === "starting") {
        configChangedWhileRunning.set(true);
      }
    });
    showToast("info", t("toast.configReset"));
  }

  async function selectPeer(hostname: string) {
    selectedPeer.set(hostname);
    remoteError.set(null);

    if (nodeState() !== "online") {
      remoteSlots.set([]);
      return;
    }

    const peerObj = peers().find((p) => p.hostname === hostname);
    if (peerObj && !peerObj.online) {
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
        const tab = activeTab();
        if (
          nextPeer !== sel ||
          ((tab === "topology" || tab === "remote") && remoteSlots().length === 0)
        ) {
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
    busyAction.set("start");
    daemonStarting.set(true);
    pendingAuthUrl.set(null);
    lastError.set(null);
    configChangedWhileRunning.set(false);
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
            showToast("info", t("toast.loginRequired"));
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
      showToast("info", t("toast.daemonStarted", { pid: daemonHandle.pid }));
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
        configChangedWhileRunning.set(false);
        meshStatus.set(null);
        sharedSlots.set([]);
        attachments.set([]);
        peers.set([]);
        selectedPeer.set(null);
        remoteSlots.set([]);
      });
      pushLog("TailCable daemon stopped cleanly.", "ui");
      showToast("info", t("toast.daemonStopped"));
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      lastError.set(msg);
      showToast("danger", msg);
    } finally {
      busyAction.set(null);
    }
  }

  async function restartNode() {
    showToast("info", t("toast.daemonRestarted"));
    await stopNode();
    await startNode();
  }

  async function shareLocalDevice(req: SharePortRequest): Promise<boolean> {
    if (nodeState() !== "online") {
      showToast("warning", t("toast.needOnlineToShare"));
      return false;
    }

    busyAction.set(`share:${req.port}`);
    try {
      const shared = await bridge.sharePort(req);
      pushLog(
        `Shared physical port ${req.port} -> slot ${shared.slot_id}` +
          (req.allowPeers.length > 0 ? ` (allow=${req.allowPeers.join(",")})` : ""),
        "ui",
      );
      if (req.allowPeers.length === 1) {
        showToast(
          "success",
          t("toast.sharedPortToPeer", { slot: shared.slot_id, peer: req.allowPeers[0] }),
        );
      } else {
        showToast("success", t("toast.sharedPort", { slot: shared.slot_id }));
      }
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

  async function shareLocalToPeer(slotId: string, peer: MeshPeer | null): Promise<boolean> {
    if (nodeState() !== "online") {
      showToast("warning", t("toast.needOnlineToShare"));
      return false;
    }
    if (!peer) {
      showToast("warning", t("toast.needPeerToShare"));
      return false;
    }
    if (!peer.online) {
      showToast("warning", t("toast.peerOffline", { peer: peer.hostname }));
      return false;
    }
    return shareLocalDevice({
      port: slotId,
      allowPeers: [peer.hostname],
      allowTags: [],
      exclusive: true,
    });
  }

  async function unshareSlot(slotId: string) {
    busyAction.set(`unshare:${slotId}`);
    try {
      await bridge.unshare(slotId);
      pushLog(`Unshared slot ${slotId}`, "ui");
      showToast("info", t("toast.unsharedSlot", { slot: slotId }));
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
    busyAction.set(`attach:${id}`);
    try {
      const att = await bridge.attach(req);
      pushLog(`Attached remote slot ${att.attachment_id} (lease=${att.lease_id})`, "ui");
      if (att.link_warning) {
        showToast("warning", t("toast.attachedSlotDerp", { target: att.attachment_id }));
      } else {
        showToast("success", t("toast.attachedSlot", { target: att.attachment_id }));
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
    busyAction.set(`detach:${attachmentId}`);
    try {
      await bridge.detach(attachmentId);
      pushLog(`Detached ${attachmentId}`, "ui");
      showToast("info", t("toast.detachedSlot", { target: attachmentId }));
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

  async function copyText(text: string, label?: string) {
    try {
      await Clipboard.writeText(text);
      showToast("success", label ?? t("toast.copied"));
    } catch {
      showToast("warning", t("toast.clipboardFail"));
    }
  }

  async function openLoginUrl(url: string) {
    const trimmed = url.trim();
    if (!/^https?:\/\//i.test(trimmed)) {
      showToast("warning", t("toast.loginUrlBlocked"));
      return;
    }
    try {
      const res = await openUrl(trimmed);
      if (!res.opened) {
        await copyText(trimmed, t("toast.loginUrlOpenedFallback"));
      }
    } catch {
      await copyText(trimmed, t("toast.copiedLoginUrl"));
    }
  }

  async function init() {
    try {
      const [rawCfg, rawTheme, rawLocale] = await Promise.all([
        Storage.getItem(STORAGE_CONFIG_KEY),
        Storage.getItem(STORAGE_THEME_KEY),
        Storage.getItem(STORAGE_LOCALE_KEY),
      ]);
      if (rawCfg) {
        const parsed = JSON.parse(rawCfg) as Partial<NodeStartConfig>;
        config.update((prev) => {
          const next: NodeStartConfig = {
            ...prev,
            hostname: typeof parsed.hostname === "string" ? parsed.hostname : prev.hostname,
            controlMode:
              parsed.controlMode === "headscale" ? "headscale" : "tailscale",
            controlUrl: typeof parsed.controlUrl === "string" ? parsed.controlUrl : prev.controlUrl,
            ephemeral: Boolean(parsed.ephemeral),
            noVhci: Boolean(parsed.noVhci),
            controlPort:
              typeof parsed.controlPort === "string" && parsed.controlPort.trim()
                ? parsed.controlPort
                : prev.controlPort,
            dataPort:
              typeof parsed.dataPort === "string" && parsed.dataPort.trim()
                ? parsed.dataPort
                : prev.dataPort,
            cliPath: typeof parsed.cliPath === "string" ? parsed.cliPath : prev.cliPath,
            ipcEndpoint:
              typeof parsed.ipcEndpoint === "string" ? parsed.ipcEndpoint : prev.ipcEndpoint,
          };
          bridge.setCustomBinaryPath(next.cliPath);
          bridge.setIpcEndpoint(next.ipcEndpoint);
          return next;
        });
      }
      if (rawTheme === "light" || rawTheme === "dark" || rawTheme === "system") {
        themePref.set(rawTheme);
        setColorScheme(rawTheme);
      }
      if (rawLocale === "zh-CN" || rawLocale === "en-US") {
        locale.set(rawLocale);
      }
    } catch {
      // Ignore storage read issues in ephemeral/headless environments.
    }

    if (options.autoRefresh !== false) {
      await refreshAll(true);
    }

    const pollMs = options.pollIntervalMs ?? 5_000;
    if (pollMs > 0 && options.autoRefresh !== false) {
      pollTimer = setInterval(() => {
        if (!refreshing()) {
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
    locale,
    themePref,
    config,
    configChangedWhileRunning,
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
    // Translator
    t,
    // Actions
    init,
    dispose,
    updateConfig,
    setLocalePreference,
    setThemePreference,
    resetPreferences,
    refreshAll,
    runDoctor,
    startNode,
    stopNode,
    restartNode,
    shareLocalDevice,
    shareLocalToPeer,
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
