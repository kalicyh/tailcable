import React, { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { createDefaultBridge, isValidExternalUrl, type TailCableBridge } from "./bridge";
import { classifyDoctorReports, normalizeHostOs } from "./format";
import { localizeDaemonError, translate, type I18nKey } from "./i18n";
import type {
  ActiveDrawer,
  DoctorFixAction,
  DoctorFixPreview,
  DoctorReport,
  FixExitEvent,
  FixLogEvent,
  HostInfo,
  HostOs,
  LanDiscoveredPeer,
  LanPairingCode,
  LocalAttachmentInfo,
  LocalUsbDeviceInfo,
  Locale,
  MeshPeer,
  NodeStartConfig,
  OutgoingLanPairInfo,
  PairedLanPeer,
  PendingLanPairRequest,
  SharedSlotInfo,
  StatusPayload,
  ThemePreference,
  ToastMessage,
  ToastTone,
  TransportMode,
} from "./types";

const STORAGE_KEY = "tailcable.desktop.prefs.v1";

interface PersistedPreferences {
  locale: Locale;
  theme: ThemePreference;
  autoStart: boolean;
  transportMode: TransportMode;
  hostname: string;
  controlMode: "tailscale" | "headscale";
  controlUrl: string;
  ephemeral: boolean;
  noVhci: boolean;
  controlPort: string;
  dataPort: string;
  cliPath: string;
  ipcEndpoint: string;
}

export const DEFAULT_PREFS: PersistedPreferences = {
  locale: "zh-CN",
  theme: "dark",
  autoStart: true,
  transportMode: "hybrid",
  hostname: "",
  controlMode: "tailscale",
  controlUrl: "",
  ephemeral: false,
  noVhci: false,
  controlPort: "32410",
  dataPort: "32400",
  cliPath: "",
  ipcEndpoint: "",
};

function setIfJsonChanged<T>(
  setter: React.Dispatch<React.SetStateAction<T>>,
  next: NoInfer<T>,
): void {
  setter((prev) => {
    try {
      if (JSON.stringify(prev) === JSON.stringify(next)) {
        return prev;
      }
    } catch {
      // Fall through to replace when non-serializable.
    }
    return next;
  });
}

function loadPreferences(): PersistedPreferences {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return { ...DEFAULT_PREFS };
    const parsed = JSON.parse(raw) as Partial<PersistedPreferences>;
    return {
      locale: parsed.locale === "en-US" ? "en-US" : "zh-CN",
      theme:
        parsed.theme === "light" || parsed.theme === "system" || parsed.theme === "dark"
          ? parsed.theme
          : "dark",
      autoStart: typeof parsed.autoStart === "boolean" ? parsed.autoStart : true,
      transportMode:
        parsed.transportMode === "lan" ||
        parsed.transportMode === "tailscale" ||
        parsed.transportMode === "hybrid"
          ? parsed.transportMode
          : "hybrid",
      hostname: typeof parsed.hostname === "string" ? parsed.hostname : "",
      controlMode: parsed.controlMode === "headscale" ? "headscale" : "tailscale",
      controlUrl: typeof parsed.controlUrl === "string" ? parsed.controlUrl : "",
      ephemeral: Boolean(parsed.ephemeral),
      noVhci: Boolean(parsed.noVhci),
      controlPort:
        typeof parsed.controlPort === "string" && parsed.controlPort.trim()
          ? parsed.controlPort
          : "32410",
      dataPort:
        typeof parsed.dataPort === "string" && parsed.dataPort.trim()
          ? parsed.dataPort
          : "32400",
      cliPath: typeof parsed.cliPath === "string" ? parsed.cliPath : "",
      ipcEndpoint: typeof parsed.ipcEndpoint === "string" ? parsed.ipcEndpoint : "",
    };
  } catch {
    return { ...DEFAULT_PREFS };
  }
}

function savePreferences(prefs: PersistedPreferences): void {
  try {
    // AuthKey is intentionally NOT part of PersistedPreferences and is NEVER written to disk.
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(prefs));
  } catch {
    // Ignore storage quota errors.
  }
}

export interface TailCableContextValue {
  // Preferences & UI chrome
  locale: Locale;
  setLocale: (locale: Locale) => void;
  theme: ThemePreference;
  resolvedTheme: "dark" | "light";
  setTheme: (theme: ThemePreference) => void;
  t: (key: I18nKey, vars?: Record<string, string | number>) => string;
  activeDrawer: ActiveDrawer;
  setActiveDrawer: (drawer: ActiveDrawer) => void;
  toasts: ToastMessage[];
  pushToast: (tone: ToastTone, text: string) => void;

  // Host & CLI info
  hostInfo: HostInfo;
  hostOs: HostOs;
  resolvedBinary: string | null;

  // Node & Network settings
  autoStart: boolean;
  setAutoStart: (enabled: boolean) => void;
  config: NodeStartConfig;
  updateConfig: <K extends keyof NodeStartConfig>(key: K, value: NodeStartConfig[K]) => void;
  configDirtyWhileRunning: boolean;
  resetPreferences: () => void;

  // Live Daemon & Mesh state
  status: StatusPayload | null;
  daemonOnline: boolean;
  daemonRunning: boolean;
  startingNode: boolean;
  loginUrl: string | null;
  peers: MeshPeer[];
  selectedPeerHostname: string | null;
  setSelectedPeerHostname: (hostname: string | null) => void;
  selectedPeer: MeshPeer | null;

  // Devices & Slots
  localDevices: LocalUsbDeviceInfo[];
  sharedSlots: SharedSlotInfo[];
  attachments: LocalAttachmentInfo[];
  remoteSlots: SharedSlotInfo[];
  loadingRemoteSlots: boolean;
  remoteError: string | null;
  busyAction: string | null;
  refreshing: boolean;
  lastError: string | null;

  // Environment Doctor
  doctorReports: DoctorReport[];
  doctorSummary: ReturnType<typeof classifyDoctorReports>;
  loadingDoctor: boolean;
  activeFixAction: DoctorFixAction | null;
  fixLogs: FixLogEvent[];
  lastFixExit: FixExitEvent | null;
  previewDoctorFix: (action: DoctorFixAction) => Promise<DoctorFixPreview | null>;
  runDoctorFix: (action: DoctorFixAction) => Promise<boolean>;
  cancelDoctorFix: () => Promise<void>;
  clearFixSession: () => void;

  // LAN Auto-Discovery & 1-Click / PIN Pairing
  lanDiscoveredPeers: LanDiscoveredPeer[];
  pairedLanPeers: PairedLanPeer[];
  lanLocalIps: string[];
  lanPairPort: number;
  pendingLanRequests: PendingLanPairRequest[];
  outgoingLanPair: OutgoingLanPairInfo | null;
  lanPairingCode: LanPairingCode | null;
  pendingOutboundHost: string | null;

  // Actions
  refreshAll: (opts?: { silent?: boolean }) => Promise<void>;
  refreshDoctor: () => Promise<void>;
  refreshRemoteSlots: (
    peerHostname?: string | null,
    opts?: { silent?: boolean },
  ) => Promise<void>;
  refreshLanDiscover: () => Promise<void>;
  requestLanPair: (target: string, displayName: string) => Promise<boolean>;
  approveLanPair: (requestId: string, hostname: string) => Promise<boolean>;
  rejectLanPair: (requestId: string, hostname: string) => Promise<boolean>;
  generateLanCode: () => Promise<void>;
  pairLanWithCode: (target: string, code: string) => Promise<boolean>;
  unpairLanPeer: (nodeId: string, hostname: string) => Promise<boolean>;
  startNode: (
    overrideMode?: TransportMode,
    opts?: { silentToast?: boolean },
  ) => Promise<void>;
  stopNode: () => Promise<void>;
  restartNode: () => Promise<void>;
  shareLocalToPeer: (slotId: string, peer: MeshPeer | null) => Promise<boolean>;
  unshareSlot: (slotId: string) => Promise<boolean>;
  attachSlot: (peerHostname: string, slotId: string, sticky?: boolean) => Promise<boolean>;
  detachAttachment: (attachmentId: string) => Promise<boolean>;
  openLoginUrl: (url?: string | null) => Promise<void>;
  openStorageMount: (pathOrUrl: string) => Promise<void>;
  windowMaximized: boolean;
  minimizeWindow: () => Promise<void>;
  toggleMaximizeWindow: () => Promise<void>;
  closeWindow: () => Promise<void>;
  copyText: (text: string) => Promise<void>;
}

const TailCableContext = createContext<TailCableContextValue | null>(null);

export interface TailCableProviderProps {
  bridge?: TailCableBridge;
  pollIntervalMs?: number;
  autoStart?: boolean;
  children: React.ReactNode;
}

export function TailCableProvider({
  bridge: injectedBridge,
  pollIntervalMs = 1500,
  autoStart: autoStartProp,
  children,
}: TailCableProviderProps) {
  const bridgeRef = useRef<TailCableBridge>(injectedBridge ?? createDefaultBridge());
  const bridge = bridgeRef.current;

  const initialPrefs = useMemo(() => loadPreferences(), []);
  const [locale, setLocaleState] = useState<Locale>(initialPrefs.locale);
  const localeRef = useRef<Locale>(initialPrefs.locale);
  localeRef.current = locale;
  const [theme, setThemeState] = useState<ThemePreference>(initialPrefs.theme);
  const [autoStartState, setAutoStartState] = useState<boolean>(initialPrefs.autoStart);
  const autoStartTriggeredRef = useRef(false);
  const [systemDark, setSystemDark] = useState<boolean>(() => {
    if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
      return window.matchMedia("(prefers-color-scheme: dark)").matches;
    }
    return true;
  });

  const [config, setConfig] = useState<NodeStartConfig>({
    transportMode: initialPrefs.transportMode,
    hostname: initialPrefs.hostname,
    controlMode: initialPrefs.controlMode,
    controlUrl: initialPrefs.controlUrl,
    authKey: "", // Memory-only; never persisted
    ephemeral: initialPrefs.ephemeral,
    noVhci: initialPrefs.noVhci,
    controlPort: initialPrefs.controlPort,
    dataPort: initialPrefs.dataPort,
    cliPath: initialPrefs.cliPath,
    ipcEndpoint: initialPrefs.ipcEndpoint,
  });

  const [activeDrawer, setActiveDrawer] = useState<ActiveDrawer>(null);
  const [toasts, setToasts] = useState<ToastMessage[]>([]);
  const toastCounter = useRef(1);
  const activeToastsRef = useRef<ToastMessage[]>([]);
  const toastTimersRef = useRef<Map<number, number>>(new Map());

  const [hostInfo, setHostInfo] = useState<HostInfo>({
    os: "macos",
    arch: "aarch64",
    hostname: "MacBook",
    resolved_binary: null,
  });
  const [resolvedBinary, setResolvedBinary] = useState<string | null>(null);

  const [status, setStatus] = useState<StatusPayload | null>(null);
  const [startingNode, setStartingNode] = useState(false);
  const [startupAuthUrl, setStartupAuthUrl] = useState<string | null>(null);
  const [configDirtyWhileRunning, setConfigDirtyWhileRunning] = useState(false);

  const [localDevices, setLocalDevices] = useState<LocalUsbDeviceInfo[]>([]);
  const [selectedPeerHostname, setSelectedPeerHostname] = useState<string | null>(null);
  const [remoteSlots, setRemoteSlots] = useState<SharedSlotInfo[]>([]);
  const [loadingRemoteSlots, setLoadingRemoteSlots] = useState(false);
  const [remoteError, setRemoteError] = useState<string | null>(null);
  const [doctorReports, setDoctorReports] = useState<DoctorReport[]>([]);
  const [loadingDoctor, setLoadingDoctor] = useState(false);
  const [activeFixAction, setActiveFixAction] = useState<DoctorFixAction | null>(null);
  const [fixLogs, setFixLogs] = useState<FixLogEvent[]>([]);
  const [lastFixExit, setLastFixExit] = useState<FixExitEvent | null>(null);
  const [lanDiscoveredPeers, setLanDiscoveredPeers] = useState<LanDiscoveredPeer[]>([]);
  const [pairedLanPeers, setPairedLanPeers] = useState<PairedLanPeer[]>([]);
  const [lanLocalIps, setLanLocalIps] = useState<string[]>([]);
  const [lanPairPort, setLanPairPort] = useState<number>(32412);
  const [pendingLanRequests, setPendingLanRequests] = useState<PendingLanPairRequest[]>([]);
  const [outgoingLanPair, setOutgoingLanPair] = useState<OutgoingLanPairInfo | null>(null);
  const [lanPairingCode, setLanPairingCode] = useState<LanPairingCode | null>(null);
  const [pendingOutboundHost, setPendingOutboundHost] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [lastError, setLastError] = useState<string | null>(null);
  const [windowMaximized, setWindowMaximized] = useState(false);

  const t = useCallback(
    (key: I18nKey, vars?: Record<string, string | number>) => translate(locale, key, vars),
    [locale],
  );

  const pushToast = useCallback((tone: ToastTone, text: string) => {
    const existing = activeToastsRef.current.find(
      (item) => item.tone === tone && item.text === text,
    );
    if (existing) {
      const prevTimer = toastTimersRef.current.get(existing.id);
      if (prevTimer !== undefined) {
        window.clearTimeout(prevTimer);
      }
      const refreshed = window.setTimeout(() => {
        toastTimersRef.current.delete(existing.id);
        activeToastsRef.current = activeToastsRef.current.filter(
          (item) => item.id !== existing.id,
        );
        setToasts((prev) => prev.filter((item) => item.id !== existing.id));
      }, 4200);
      toastTimersRef.current.set(existing.id, refreshed);
      return;
    }

    const id = toastCounter.current++;
    const nextList = [...activeToastsRef.current.slice(-2), { id, tone, text }];
    const keptIds = new Set(nextList.map((item) => item.id));
    for (const [tid, handle] of toastTimersRef.current.entries()) {
      if (!keptIds.has(tid)) {
        window.clearTimeout(handle);
        toastTimersRef.current.delete(tid);
      }
    }
    activeToastsRef.current = nextList;
    setToasts(nextList);

    const timer = window.setTimeout(() => {
      toastTimersRef.current.delete(id);
      activeToastsRef.current = activeToastsRef.current.filter((item) => item.id !== id);
      setToasts((prev) => prev.filter((item) => item.id !== id));
    }, 4200);
    toastTimersRef.current.set(id, timer);
  }, []);

  useEffect(() => {
    const timers = toastTimersRef.current;
    return () => {
      for (const handle of timers.values()) {
        window.clearTimeout(handle);
      }
      timers.clear();
      activeToastsRef.current = [];
    };
  }, []);

  const persistCurrent = useCallback(
    (
      nextLocale: Locale,
      nextTheme: ThemePreference,
      nextCfg: NodeStartConfig,
      nextAutoStart: boolean = autoStartState,
    ) => {
      savePreferences({
        locale: nextLocale,
        theme: nextTheme,
        autoStart: nextAutoStart,
        transportMode: nextCfg.transportMode,
        hostname: nextCfg.hostname,
        controlMode: nextCfg.controlMode,
        controlUrl: nextCfg.controlUrl,
        ephemeral: nextCfg.ephemeral,
        noVhci: nextCfg.noVhci,
        controlPort: nextCfg.controlPort,
        dataPort: nextCfg.dataPort,
        cliPath: nextCfg.cliPath,
        ipcEndpoint: nextCfg.ipcEndpoint,
      });
    },
    [autoStartState],
  );

  const resolvedTheme: "dark" | "light" =
    theme === "system" ? (systemDark ? "dark" : "light") : theme;

  // Apply root class & native window vibrancy/theme whenever theme changes
  useEffect(() => {
    const root = document.documentElement;
    if (resolvedTheme === "light") {
      root.classList.add("light");
      root.classList.remove("dark");
    } else {
      root.classList.add("dark");
      root.classList.remove("light");
    }
    void bridge.setWindowTheme(theme);
  }, [bridge, resolvedTheme, theme]);

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const listener = (e: MediaQueryListEvent) => setSystemDark(e.matches);
    mq.addEventListener("change", listener);
    return () => mq.removeEventListener("change", listener);
  }, []);

  const setLocale = useCallback(
    (next: Locale) => {
      setLocaleState(next);
      persistCurrent(next, theme, config);
    },
    [config, persistCurrent, theme],
  );

  const setTheme = useCallback(
    (next: ThemePreference) => {
      setThemeState(next);
      persistCurrent(locale, next, config);
    },
    [config, locale, persistCurrent],
  );

  const setAutoStart = useCallback(
    (next: boolean) => {
      setAutoStartState(next);
      persistCurrent(locale, theme, config, next);
    },
    [config, locale, persistCurrent, theme],
  );

  const daemonRunning = Boolean(status?.mesh.running);
  const daemonOnline = Boolean(status?.mesh.running && status?.mesh.self_node?.online);
  const loginUrl = status?.mesh.auth_url ?? status?.mesh.self_node?.auth_url ?? startupAuthUrl;

  const updateConfig = useCallback(
    <K extends keyof NodeStartConfig>(key: K, value: NodeStartConfig[K]) => {
      setConfig((prev) => {
        const next = { ...prev, [key]: value };
        persistCurrent(locale, theme, next);
        if (key === "cliPath" || key === "ipcEndpoint") {
          void bridge.setBridgeConfig(next.cliPath, next.ipcEndpoint).then((bin) => {
            if (bin) setResolvedBinary(bin);
          });
        }
        return next;
      });
      if (
        daemonRunning &&
        key !== "cliPath" &&
        key !== "ipcEndpoint"
      ) {
        setConfigDirtyWhileRunning(true);
      }
    },
    [bridge, daemonRunning, locale, persistCurrent, theme],
  );

  const resetPreferences = useCallback(() => {
    const nextCfg: NodeStartConfig = {
      ...DEFAULT_PREFS,
      authKey: "",
    };
    setLocaleState(DEFAULT_PREFS.locale);
    setThemeState(DEFAULT_PREFS.theme);
    setAutoStartState(DEFAULT_PREFS.autoStart);
    setConfig(nextCfg);
    savePreferences({ ...DEFAULT_PREFS });
    void bridge.setBridgeConfig("", "");
    if (daemonRunning) setConfigDirtyWhileRunning(true);
    pushToast("info", translate(DEFAULT_PREFS.locale, "toast.resetDone"));
  }, [bridge, daemonRunning, pushToast]);

  const peers = useMemo(() => {
    const list = status?.mesh.peers ?? [];
    return [...list].sort((a, b) => {
      if (a.online !== b.online) return a.online ? -1 : 1;
      return a.hostname.localeCompare(b.hostname);
    });
  }, [status]);

  // Auto-select ONLY an online peer by default; never force-select a dead offline peer
  // into the active Dual-Host canvas unless the user explicitly clicks it in the top bar.
  useEffect(() => {
    if (peers.length === 0) {
      if (selectedPeerHostname !== null) setSelectedPeerHostname(null);
      return;
    }
    const existing = selectedPeerHostname
      ? peers.find((p) => p.hostname === selectedPeerHostname)
      : undefined;
    if (!existing) {
      const firstOnline = peers.find((p) => p.online) ?? null;
      const next = firstOnline ? firstOnline.hostname : null;
      if (next !== selectedPeerHostname) {
        setSelectedPeerHostname(next);
      }
    }
  }, [peers, selectedPeerHostname]);

  const selectedPeer = useMemo(
    () => peers.find((p) => p.hostname === selectedPeerHostname) ?? null,
    [peers, selectedPeerHostname],
  );
  const selectedPeerOnline = Boolean(selectedPeer?.online);

  // Refs keep background polling decoupled from volatile array references so steady-state
  // polls never re-trigger peer-switch effects or flash loading indicators.
  const peersRef = useRef<MeshPeer[]>(peers);
  peersRef.current = peers;
  const selectedPeerHostnameRef = useRef<string | null>(selectedPeerHostname);
  selectedPeerHostnameRef.current = selectedPeerHostname;
  const daemonRunningRef = useRef<boolean>(daemonRunning);
  daemonRunningRef.current = daemonRunning;
  const loadedRemotePeerRef = useRef<string | null>(null);

  const refreshRemoteSlots = useCallback(
    async (peerOverride?: string | null, opts?: { silent?: boolean }) => {
      const target =
        peerOverride !== undefined ? peerOverride : selectedPeerHostnameRef.current;
      const peerObj = peersRef.current.find((p) => p.hostname === target);
      if (!target || !daemonRunningRef.current || (peerObj && !peerObj.online)) {
        loadedRemotePeerRef.current = null;
        setIfJsonChanged(setRemoteSlots, []);
        setRemoteError(null);
        setLoadingRemoteSlots(false);
        return;
      }
      const isInitialPeerLoad = loadedRemotePeerRef.current !== target;
      const showSpinner = !opts?.silent && isInitialPeerLoad;
      if (showSpinner) {
        setLoadingRemoteSlots(true);
      }
      try {
        const list = await bridge.remoteList(target);
        // Guard against stale response if user already switched peers while request was in flight
        if (selectedPeerHostnameRef.current !== target && peerOverride === undefined) {
          return;
        }
        loadedRemotePeerRef.current = target;
        setIfJsonChanged(setRemoteSlots, list);
        setRemoteError(null);
      } catch (err) {
        if (isInitialPeerLoad) {
          setIfJsonChanged(setRemoteSlots, []);
        }
        setRemoteError(err instanceof Error ? err.message : String(err));
      } finally {
        if (showSpinner) {
          setLoadingRemoteSlots(false);
        }
      }
    },
    [bridge],
  );

  const refreshDoctor = useCallback(async () => {
    setLoadingDoctor(true);
    try {
      const reports = await bridge.doctor();
      setIfJsonChanged(setDoctorReports, reports);
    } catch (err) {
      setLastError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoadingDoctor(false);
    }
  }, [bridge]);

  const previewDoctorFix = useCallback(
    async (action: DoctorFixAction): Promise<DoctorFixPreview | null> => {
      if (!bridge.previewDoctorFix) return null;
      try {
        return await bridge.previewDoctorFix(action);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
        return null;
      }
    },
    [bridge, locale, pushToast],
  );

  const runDoctorFix = useCallback(
    async (action: DoctorFixAction): Promise<boolean> => {
      if (!bridge.runDoctorFix) return false;
      setFixLogs([]);
      setLastFixExit(null);
      setActiveFixAction(action);
      try {
        await bridge.runDoctorFix(action);
        return true;
      } catch (err) {
        setActiveFixAction(null);
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
        return false;
      }
    },
    [bridge, locale, pushToast],
  );

  const cancelDoctorFix = useCallback(async () => {
    if (!bridge.cancelDoctorFix) return;
    try {
      await bridge.cancelDoctorFix();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      pushToast("danger", localizeDaemonError(msg, locale));
    }
  }, [bridge, locale, pushToast]);

  const clearFixSession = useCallback(() => {
    setFixLogs([]);
    setLastFixExit(null);
  }, []);

  const refreshLanDiscover = useCallback(async () => {
    if (!bridge.lanDiscover) return;
    try {
      const data = await bridge.lanDiscover();
      setIfJsonChanged(setLanDiscoveredPeers, Array.isArray(data.peers) ? data.peers : []);
      setIfJsonChanged(setPairedLanPeers, Array.isArray(data.paired_peers) ? data.paired_peers : []);
      setIfJsonChanged(setLanLocalIps, Array.isArray(data.local_ips) ? data.local_ips : []);
      if (typeof data.pair_port === "number" && data.pair_port > 0) {
        setLanPairPort(data.pair_port);
      }
      if (Array.isArray(data.pending_requests)) {
        setIfJsonChanged(setPendingLanRequests, data.pending_requests);
      }
      if (bridge.lanPendingPairs) {
        const pending = await bridge.lanPendingPairs().catch(() => null);
        if (pending) {
          if (Array.isArray(pending.requests)) {
            setIfJsonChanged(setPendingLanRequests, pending.requests);
          }
          setIfJsonChanged(setOutgoingLanPair, pending.outgoing ?? null);
        }
      }
    } catch {
      if (bridge.lanPendingPairs) {
        const pending = await bridge.lanPendingPairs().catch(() => null);
        if (pending) {
          if (Array.isArray(pending.requests)) {
            setIfJsonChanged(setPendingLanRequests, pending.requests);
          }
          setIfJsonChanged(setOutgoingLanPair, pending.outgoing ?? null);
        }
      }
    }
  }, [bridge]);

  const refreshAll = useCallback(
    async (opts?: { silent?: boolean }) => {
      const silent = Boolean(opts?.silent);
      if (!silent) {
        setRefreshing(true);
      }
      try {
        const [statusRes, listRes] = await Promise.allSettled([
          bridge.status(),
          bridge.listLocal(),
        ]);

        let isRunningNow = false;
        let freshPeers: MeshPeer[] = peersRef.current;
        if (statusRes.status === "fulfilled") {
          setIfJsonChanged(setStatus, statusRes.value);
          isRunningNow = Boolean(statusRes.value?.mesh.running);
          daemonRunningRef.current = isRunningNow;
          freshPeers = statusRes.value?.mesh.peers ?? [];
          if (statusRes.value?.mesh.self_node?.online) {
            if (!statusRes.value.mesh.auth_url) {
              setStartupAuthUrl(null);
            }
            setStartingNode(false);
          } else if (statusRes.value?.mesh.auth_url) {
            setStartingNode(false);
          }
          setLastError(null);
        } else {
          setLastError(
            statusRes.reason instanceof Error
              ? statusRes.reason.message
              : String(statusRes.reason),
          );
        }

        if (listRes.status === "fulfilled") {
          setIfJsonChanged(setLocalDevices, listRes.value);
        }

        if (isRunningNow) {
          const activePeerName = selectedPeerHostnameRef.current;
          const activePeerOnline = Boolean(
            activePeerName && freshPeers.find((p) => p.hostname === activePeerName)?.online,
          );
          await Promise.all([
            refreshLanDiscover(),
            activePeerOnline && loadedRemotePeerRef.current === activePeerName
              ? refreshRemoteSlots(activePeerName, { silent: true })
              : Promise.resolve(),
          ]);
        } else {
          loadedRemotePeerRef.current = null;
          setIfJsonChanged(setLanDiscoveredPeers, []);
          setIfJsonChanged(setPairedLanPeers, []);
          setIfJsonChanged(setPendingLanRequests, []);
          setIfJsonChanged(setOutgoingLanPair, null);
        }

        if (!silent) {
          const info = await bridge.getHostInfo().catch(() => null);
          if (info) {
            setIfJsonChanged(setHostInfo, info);
            if (info.resolved_binary) setResolvedBinary(info.resolved_binary);
          }
        }
      } finally {
        if (!silent) {
          setRefreshing(false);
        }
      }
    },
    [bridge, refreshLanDiscover, refreshRemoteSlots],
  );

  const startNode = useCallback(
    async (overrideMode?: TransportMode, opts?: { silentToast?: boolean }) => {
      autoStartTriggeredRef.current = true;
      const effectiveCfg: NodeStartConfig = overrideMode
        ? { ...config, transportMode: overrideMode }
        : config;
      if (overrideMode && overrideMode !== config.transportMode) {
        setConfig(effectiveCfg);
        persistCurrent(locale, theme, effectiveCfg);
      }
      setStartingNode(true);
      setStartupAuthUrl(null);
      setConfigDirtyWhileRunning(false);
      try {
        const res = await bridge.spawnDaemon(effectiveCfg);
        if (res.binary) setResolvedBinary(res.binary);
        if (!opts?.silentToast) {
          pushToast("info", t("toast.nodeStarted"));
        }
        // Fast staggered refresh so sub-second LAN/Hybrid startup snaps online immediately
        window.setTimeout(() => void refreshAll({ silent: true }), 300);
        window.setTimeout(() => void refreshAll({ silent: true }), 900);
        window.setTimeout(() => void refreshAll({ silent: true }), 2200);
      } catch (err) {
        setStartingNode(false);
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
      }
    },
    [bridge, config, locale, persistCurrent, pushToast, refreshAll, t, theme],
  );

  // Initial boot: subscribe daemon/fix events first, apply saved CLI/IPC config,
  // inspect initial status/USB/doctor, and quietly auto-start local node when enabled.
  useEffect(() => {
    let active = true;
    let unsub: (() => void) | null = null;
    let unsubFix: (() => void) | null = null;

    const boot = async () => {
      const daemonUnsub = await bridge.subscribeDaemonEvents({
        onLog: () => {
          // Logs handled quietly; startup/auth info arrives via onStartup.
        },
        onStartup: (startup) => {
          if (!active) return;
          if (startup.auth_url) {
            setStartupAuthUrl(startup.auth_url);
            setStartingNode(false);
          }
          if (startup.online || startup.status === "running") {
            setStartingNode(false);
            void refreshAll({ silent: true });
          }
        },
        onExit: (code, error) => {
          if (!active) return;
          setStartingNode(false);
          setStartupAuthUrl(null);
          if (error || (code !== null && code !== 0)) {
            const rawReason = error || `exit code ${code ?? "unknown"}`;
            const reason = localizeDaemonError(rawReason, localeRef.current);
            setLastError(reason);
            pushToast("danger", translate(localeRef.current, "toast.nodeStartFailed", { reason }));
          }
          void refreshAll({ silent: true });
        },
      });
      if (!active) {
        daemonUnsub();
        return;
      }
      unsub = daemonUnsub;

      if (bridge.subscribeFixEvents) {
        const fixUnsub = await bridge.subscribeFixEvents({
          onLog: (evt) => {
            if (!active) return;
            setFixLogs((prev) => [...prev.slice(-199), evt]);
          },
          onExit: (evt) => {
            if (!active) return;
            setActiveFixAction(null);
            setLastFixExit(evt);
            if (evt.success) {
              pushToast("success", translate(localeRef.current, "doctor.fixToastSuccess"));
              void refreshDoctor();
            } else if (evt.error === "cancelled") {
              pushToast("info", translate(localeRef.current, "doctor.fixToastCancelled"));
            } else {
              const reason = localizeDaemonError(
                evt.error || `exit ${evt.exitCode ?? "unknown"}`,
                localeRef.current,
              );
              pushToast(
                "danger",
                translate(localeRef.current, "doctor.fixToastFailed", { reason }),
              );
            }
          },
        });
        if (!active) {
          fixUnsub();
          return;
        }
        unsubFix = fixUnsub;
      }

      try {
        const bin = await bridge.setBridgeConfig(initialPrefs.cliPath, initialPrefs.ipcEndpoint);
        if (active && bin) setResolvedBinary(bin);
      } catch {
        // Ignore on boot.
      }

      const info = await bridge.getHostInfo().catch(() => null);
      if (active && info) {
        setHostInfo(info);
        if (info.resolved_binary) setResolvedBinary(info.resolved_binary);
      }

      await Promise.allSettled([refreshAll({ silent: true }), refreshDoctor()]);

      const effectiveAutoStart =
        autoStartProp !== undefined ? autoStartProp : initialPrefs.autoStart;
      if (
        active &&
        !daemonRunningRef.current &&
        effectiveAutoStart &&
        !autoStartTriggeredRef.current
      ) {
        autoStartTriggeredRef.current = true;
        await startNode(undefined, { silentToast: true });
      }
    };

    void boot();

    return () => {
      active = false;
      if (unsub) unsub();
      if (unsubFix) unsubFix();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // Periodic background polling for live hotplug & peer status (strictly silent!)
  useEffect(() => {
    if (pollIntervalMs <= 0) return;
    const timer = window.setInterval(() => {
      void refreshAll({ silent: true });
    }, pollIntervalMs);
    return () => window.clearInterval(timer);
  }, [pollIntervalMs, refreshAll]);

  // Poll outgoing visual SAS confirm_code while waiting for remote 1-click approval
  useEffect(() => {
    if (!pendingOutboundHost || !bridge.lanPendingPairs) return;
    let active = true;
    const poll = async () => {
      try {
        const pending = await bridge.lanPendingPairs!();
        if (active) setOutgoingLanPair(pending.outgoing ?? null);
      } catch {
        // Ignore transient poll errors.
      }
    };
    void poll();
    const timer = window.setInterval(() => void poll(), 900);
    return () => {
      active = false;
      window.clearInterval(timer);
    };
  }, [bridge, pendingOutboundHost]);

  // Fetch remote peer's exported slots ONLY when selected peer / online / daemon actually changes
  useEffect(() => {
    if (!selectedPeerHostname || !daemonRunning || !selectedPeerOnline) {
      loadedRemotePeerRef.current = null;
      setIfJsonChanged(setRemoteSlots, []);
      setRemoteError(null);
      setLoadingRemoteSlots(false);
      return;
    }
    void refreshRemoteSlots(selectedPeerHostname, {
      silent: loadedRemotePeerRef.current === selectedPeerHostname,
    });
  }, [selectedPeerHostname, daemonRunning, selectedPeerOnline, refreshRemoteSlots]);

  const stopNode = useCallback(async () => {
    autoStartTriggeredRef.current = true;
    setBusyAction("stop");
    try {
      await bridge.down();
      daemonRunningRef.current = false;
      setStartupAuthUrl(null);
      setStartingNode(false);
      setConfigDirtyWhileRunning(false);
      setStatus(null);
      setRemoteSlots([]);
      pushToast("info", t("toast.nodeStopped"));
      await refreshAll();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      pushToast("danger", localizeDaemonError(msg, locale));
    } finally {
      setBusyAction(null);
    }
  }, [bridge, locale, pushToast, refreshAll, t]);

  const restartNode = useCallback(async () => {
    setBusyAction("restart");
    try {
      await bridge.down().catch(() => undefined);
      setConfigDirtyWhileRunning(false);
      pushToast("info", t("toast.nodeRestarted"));
      await startNode();
    } finally {
      setBusyAction(null);
    }
  }, [bridge, pushToast, startNode, t]);

  const requestLanPair = useCallback(
    async (target: string, displayName: string): Promise<boolean> => {
      if (!daemonRunning) {
        pushToast("warning", t("toast.lanStartFirst"));
        return false;
      }
      if (!bridge.lanRequestPair) return false;
      setBusyAction(`lan-request:${target}`);
      setPendingOutboundHost(displayName);
      try {
        const paired = await bridge.lanRequestPair(target);
        pushToast("success", t("toast.lanPaired", { host: paired.hostname || displayName }));
        await refreshAll();
        if (paired.hostname) setSelectedPeerHostname(paired.hostname);
        return true;
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
        return false;
      } finally {
        setPendingOutboundHost(null);
        setOutgoingLanPair(null);
        setBusyAction(null);
      }
    },
    [bridge, daemonRunning, locale, pushToast, refreshAll, t],
  );

  const approveLanPair = useCallback(
    async (requestId: string, hostname: string): Promise<boolean> => {
      if (!bridge.lanApprovePair) return false;
      setBusyAction(`lan-approve:${requestId}`);
      try {
        await bridge.lanApprovePair(requestId);
        setPendingLanRequests((prev) => prev.filter((r) => r.request_id !== requestId));
        pushToast("success", t("toast.lanApproved", { host: hostname }));
        await refreshAll();
        return true;
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
        return false;
      } finally {
        setBusyAction(null);
      }
    },
    [bridge, locale, pushToast, refreshAll, t],
  );

  const rejectLanPair = useCallback(
    async (requestId: string, hostname: string): Promise<boolean> => {
      if (!bridge.lanRejectPair) return false;
      setBusyAction(`lan-reject:${requestId}`);
      try {
        await bridge.lanRejectPair(requestId);
        setPendingLanRequests((prev) => prev.filter((r) => r.request_id !== requestId));
        pushToast("info", t("toast.lanRejected", { host: hostname }));
        return true;
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
        return false;
      } finally {
        setBusyAction(null);
      }
    },
    [bridge, locale, pushToast, t],
  );

  const generateLanCode = useCallback(async () => {
    if (!daemonRunning) {
      pushToast("warning", t("toast.lanStartFirst"));
      return;
    }
    if (!bridge.lanGenerateCode) return;
    setBusyAction("lan-code");
    try {
      const code = await bridge.lanGenerateCode();
      setLanPairingCode(code);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      pushToast("danger", localizeDaemonError(msg, locale));
    } finally {
      setBusyAction(null);
    }
  }, [bridge, daemonRunning, locale, pushToast, t]);

  const pairLanWithCode = useCallback(
    async (target: string, code: string): Promise<boolean> => {
      if (!daemonRunning) {
        pushToast("warning", t("toast.lanStartFirst"));
        return false;
      }
      if (!bridge.lanPairWithCode) return false;
      setBusyAction("lan-pair-code");
      try {
        const paired = await bridge.lanPairWithCode(target, code);
        pushToast("success", t("toast.lanPaired", { host: paired.hostname || target }));
        await refreshAll();
        if (paired.hostname) setSelectedPeerHostname(paired.hostname);
        return true;
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
        return false;
      } finally {
        setBusyAction(null);
      }
    },
    [bridge, daemonRunning, locale, pushToast, refreshAll, t],
  );

  const unpairLanPeer = useCallback(
    async (nodeId: string, hostname: string): Promise<boolean> => {
      if (!bridge.lanUnpair) return false;
      setBusyAction(`lan-unpair:${nodeId}`);
      try {
        await bridge.lanUnpair(nodeId);
        pushToast("info", t("toast.lanUnpaired", { host: hostname }));
        await refreshAll();
        return true;
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
        return false;
      } finally {
        setBusyAction(null);
      }
    },
    [bridge, locale, pushToast, refreshAll, t],
  );

  /**
   * Least-privilege share guard: NEVER falls back to wildcard `allowPeers: []`.
   */
  const shareLocalToPeer = useCallback(
    async (slotId: string, peer: MeshPeer | null): Promise<boolean> => {
      if (!daemonRunning) {
        pushToast("warning", t("toast.needOnlineToShare"));
        return false;
      }
      if (!peer) {
        pushToast("warning", t("toast.needPeerToShare"));
        return false;
      }
      if (!peer.online) {
        pushToast("warning", t("toast.peerOffline", { peer: peer.hostname }));
        return false;
      }

      setBusyAction(`share:${slotId}`);
      try {
        await bridge.sharePort({
          port: slotId,
          allowPeers: [peer.hostname],
          allowTags: [],
          exclusive: true,
        });
        pushToast("success", t("toast.shared", { slot: slotId, peer: peer.hostname }));
        await refreshAll();
        return true;
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
        return false;
      } finally {
        setBusyAction(null);
      }
    },
    [bridge, daemonRunning, locale, pushToast, refreshAll, t],
  );

  const unshareSlot = useCallback(
    async (slotId: string): Promise<boolean> => {
      setBusyAction(`unshare:${slotId}`);
      try {
        await bridge.unshare(slotId);
        pushToast("info", t("toast.unshared", { slot: slotId }));
        await refreshAll();
        return true;
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
        return false;
      } finally {
        setBusyAction(null);
      }
    },
    [bridge, locale, pushToast, refreshAll, t],
  );

  const attachSlot = useCallback(
    async (peerHostname: string, slotId: string, sticky = true): Promise<boolean> => {
      setBusyAction(`attach:${peerHostname}/${slotId}`);
      try {
        await bridge.attach({ peer: peerHostname, slotId, sticky });
        pushToast("success", t("toast.attached", { peer: peerHostname }));
        await Promise.all([refreshAll(), refreshRemoteSlots(peerHostname)]);
        return true;
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
        return false;
      } finally {
        setBusyAction(null);
      }
    },
    [bridge, locale, pushToast, refreshAll, refreshRemoteSlots, t],
  );

  const detachAttachment = useCallback(
    async (attachmentId: string): Promise<boolean> => {
      setBusyAction(`detach:${attachmentId}`);
      try {
        await bridge.detach(attachmentId);
        pushToast("info", t("toast.detached", { id: attachmentId }));
        await Promise.all([refreshAll(), refreshRemoteSlots()]);
        return true;
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
        return false;
      } finally {
        setBusyAction(null);
      }
    },
    [bridge, locale, pushToast, refreshAll, refreshRemoteSlots, t],
  );

  const openLoginUrl = useCallback(
    async (overrideUrl?: string | null) => {
      const target = (overrideUrl ?? loginUrl ?? "").trim();
      if (!target || !isValidExternalUrl(target)) {
        pushToast("warning", t("toast.invalidUrl"));
        return;
      }
      try {
        await bridge.openExternalUrl(target);
      } catch (err) {
        pushToast("danger", err instanceof Error ? err.message : String(err));
      }
    },
    [bridge, loginUrl, pushToast, t],
  );

  const openStorageMount = useCallback(
    async (pathOrUrl: string) => {
      const target = pathOrUrl.trim();
      if (!target || !bridge.openStorageMount) return;
      try {
        await bridge.openStorageMount(target);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        pushToast("danger", localizeDaemonError(msg, locale));
      }
    },
    [bridge, locale, pushToast],
  );

  // Track maximized state on frameless Windows window so Maximize/Restore icon stays accurate
  useEffect(() => {
    if (!bridge.isWindowMaximized) return;
    let active = true;
    const syncMaximized = async () => {
      try {
        const maxed = await bridge.isWindowMaximized!();
        if (active) setWindowMaximized(Boolean(maxed));
      } catch {
        // Ignore outside Tauri runtime.
      }
    };
    void syncMaximized();
    const onResize = () => void syncMaximized();
    window.addEventListener("resize", onResize);
    return () => {
      active = false;
      window.removeEventListener("resize", onResize);
    };
  }, [bridge]);

  const minimizeWindow = useCallback(async () => {
    await bridge.minimizeWindow?.();
  }, [bridge]);

  const toggleMaximizeWindow = useCallback(async () => {
    await bridge.toggleMaximizeWindow?.();
    if (bridge.isWindowMaximized) {
      try {
        setWindowMaximized(Boolean(await bridge.isWindowMaximized()));
      } catch {
        // Ignore outside Tauri runtime.
      }
    }
  }, [bridge]);

  const closeWindow = useCallback(async () => {
    await bridge.closeWindow?.();
  }, [bridge]);

  const copyText = useCallback(
    async (text: string) => {
      try {
        if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
          await navigator.clipboard.writeText(text);
        } else {
          const area = document.createElement("textarea");
          area.value = text;
          area.style.position = "fixed";
          area.style.opacity = "0";
          document.body.appendChild(area);
          area.select();
          document.execCommand("copy");
          document.body.removeChild(area);
        }
        pushToast("success", t("toast.copied"));
      } catch {
        pushToast("danger", t("toast.copyFailed"));
      }
    },
    [pushToast, t],
  );

  const hostOs: HostOs = normalizeHostOs(hostInfo.os);
  const doctorSummary = useMemo(
    () => classifyDoctorReports(doctorReports, hostOs),
    [doctorReports, hostOs],
  );

  const value: TailCableContextValue = {
    locale,
    setLocale,
    theme,
    resolvedTheme,
    setTheme,
    t,
    activeDrawer,
    setActiveDrawer,
    toasts,
    pushToast,
    hostInfo,
    hostOs,
    resolvedBinary,
    autoStart: autoStartState,
    setAutoStart,
    config,
    updateConfig,
    configDirtyWhileRunning,
    resetPreferences,
    status,
    daemonOnline,
    daemonRunning,
    startingNode,
    loginUrl,
    peers,
    selectedPeerHostname,
    setSelectedPeerHostname,
    selectedPeer,
    localDevices,
    sharedSlots: status?.shared_slots ?? [],
    attachments: status?.attachments ?? [],
    remoteSlots,
    loadingRemoteSlots,
    remoteError,
    busyAction,
    refreshing,
    lastError,
    doctorReports,
    doctorSummary,
    loadingDoctor,
    activeFixAction,
    fixLogs,
    lastFixExit,
    previewDoctorFix,
    runDoctorFix,
    cancelDoctorFix,
    clearFixSession,
    lanDiscoveredPeers,
    pairedLanPeers,
    lanLocalIps,
    lanPairPort,
    pendingLanRequests,
    outgoingLanPair,
    lanPairingCode,
    pendingOutboundHost,
    refreshAll,
    refreshDoctor,
    refreshRemoteSlots,
    refreshLanDiscover,
    requestLanPair,
    approveLanPair,
    rejectLanPair,
    generateLanCode,
    pairLanWithCode,
    unpairLanPeer,
    startNode,
    stopNode,
    restartNode,
    shareLocalToPeer,
    unshareSlot,
    attachSlot,
    detachAttachment,
    openLoginUrl,
    openStorageMount,
    windowMaximized,
    minimizeWindow,
    toggleMaximizeWindow,
    closeWindow,
    copyText,
  };

  return <TailCableContext.Provider value={value}>{children}</TailCableContext.Provider>;
}

export function useTailCable(): TailCableContextValue {
  const ctx = useContext(TailCableContext);
  if (!ctx) {
    throw new Error("useTailCable must be used inside <TailCableProvider>");
  }
  return ctx;
}
