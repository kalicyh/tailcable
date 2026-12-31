import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import type {
  AttachSlotRequest,
  DoctorFixAction,
  DoctorFixPreview,
  DoctorFixStarted,
  DoctorReport,
  FixExitEvent,
  FixLogEvent,
  HostInfo,
  LanDiscoverPayload,
  LanPairingCode,
  LanPendingPayload,
  LocalAttachmentInfo,
  LocalUsbDeviceInfo,
  MeshPeer,
  NodeStartConfig,
  PairedLanPeer,
  SharedSlotInfo,
  SharePortRequest,
  StatusPayload,
  ThemePreference,
  UpStartedInfo,
} from "./types";

export interface DaemonLogPayload {
  stream: "stdout" | "stderr";
  line: string;
}

export interface DaemonEventHandlers {
  onLog: (payload: DaemonLogPayload) => void;
  onStartup: (info: UpStartedInfo) => void;
  onExit: (code: number | null, error?: string | null) => void;
}

export interface FixEventHandlers {
  onLog: (event: FixLogEvent) => void;
  onExit: (event: FixExitEvent) => void;
}

export interface TailCableBridge {
  getHostInfo(): Promise<HostInfo>;
  setBridgeConfig(customCliPath: string, ipcEndpoint: string): Promise<string | null>;
  setWindowTheme(theme: ThemePreference): Promise<void>;
  doctor(): Promise<DoctorReport[]>;
  listLocal(): Promise<LocalUsbDeviceInfo[]>;
  status(): Promise<StatusPayload | null>;
  peers(): Promise<MeshPeer[]>;
  remoteList(peer: string): Promise<SharedSlotInfo[]>;
  sharePort(req: SharePortRequest): Promise<SharedSlotInfo>;
  unshare(slotId: string): Promise<void>;
  attach(req: AttachSlotRequest): Promise<LocalAttachmentInfo>;
  detach(attachmentId: string): Promise<void>;
  down(): Promise<void>;
  spawnDaemon(cfg: NodeStartConfig): Promise<{ pid?: number | null; binary: string }>;
  openExternalUrl(url: string): Promise<void>;
  openStorageMount?(pathOrUrl: string): Promise<void>;
  minimizeWindow?(): Promise<void>;
  toggleMaximizeWindow?(): Promise<void>;
  closeWindow?(): Promise<void>;
  isWindowMaximized?(): Promise<boolean>;
  subscribeDaemonEvents(handlers: DaemonEventHandlers): Promise<() => void>;
  // LAN auto-discovery & 1-click / 6-digit PIN pairing
  lanDiscover?(): Promise<LanDiscoverPayload>;
  lanPendingPairs?(): Promise<LanPendingPayload>;
  lanRequestPair?(target: string): Promise<PairedLanPeer>;
  lanApprovePair?(requestId: string): Promise<PairedLanPeer | void>;
  lanRejectPair?(requestId: string): Promise<void>;
  lanGenerateCode?(): Promise<LanPairingCode>;
  lanPairWithCode?(target: string, code: string): Promise<PairedLanPeer>;
  lanUnpair?(nodeId: string): Promise<void>;
  // Allowlisted Doctor Assisted Fix runner
  previewDoctorFix?(action: DoctorFixAction): Promise<DoctorFixPreview>;
  runDoctorFix?(action: DoctorFixAction): Promise<DoctorFixStarted>;
  cancelDoctorFix?(): Promise<void>;
  subscribeFixEvents?(handlers: FixEventHandlers): Promise<() => void>;
}

export function isValidExternalUrl(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed || /\s/.test(trimmed)) return false;
  return /^https?:\/\/[^/\s]+/i.test(trimmed);
}

export class TauriTailCableBridge implements TailCableBridge {
  async getHostInfo(): Promise<HostInfo> {
    return invoke<HostInfo>("get_host_info");
  }

  async setBridgeConfig(customCliPath: string, ipcEndpoint: string): Promise<string | null> {
    return invoke<string | null>("set_bridge_config", {
      config: {
        customCliPath: customCliPath.trim() || null,
        ipcEndpoint: ipcEndpoint.trim() || null,
      },
    });
  }

  async setWindowTheme(theme: ThemePreference): Promise<void> {
    try {
      await invoke("set_window_theme", { theme });
    } catch {
      // Non-fatal in pure browser preview.
    }
  }

  async doctor(): Promise<DoctorReport[]> {
    return invoke<DoctorReport[]>("tailcable_doctor");
  }

  async listLocal(): Promise<LocalUsbDeviceInfo[]> {
    return invoke<LocalUsbDeviceInfo[]>("tailcable_list_local");
  }

  async status(): Promise<StatusPayload | null> {
    return invoke<StatusPayload | null>("tailcable_status");
  }

  async peers(): Promise<MeshPeer[]> {
    return invoke<MeshPeer[]>("tailcable_peers");
  }

  async remoteList(peer: string): Promise<SharedSlotInfo[]> {
    return invoke<SharedSlotInfo[]>("tailcable_remote_list", { peer });
  }

  async sharePort(req: SharePortRequest): Promise<SharedSlotInfo> {
    return invoke<SharedSlotInfo>("tailcable_share_port", {
      req: {
        port: req.port,
        slotId: req.slotId ?? null,
        allowPeers: req.allowPeers,
        allowTags: req.allowTags,
        exclusive: req.exclusive,
      },
    });
  }

  async unshare(slotId: string): Promise<void> {
    await invoke("tailcable_unshare", { slotId });
  }

  async attach(req: AttachSlotRequest): Promise<LocalAttachmentInfo> {
    return invoke<LocalAttachmentInfo>("tailcable_attach", { req });
  }

  async detach(attachmentId: string): Promise<void> {
    await invoke("tailcable_detach", { attachmentId });
  }

  async down(): Promise<void> {
    await invoke("tailcable_down");
  }

  async spawnDaemon(cfg: NodeStartConfig): Promise<{ pid?: number | null; binary: string }> {
    return invoke<{ pid?: number | null; binary: string }>("tailcable_spawn_daemon", {
      config: cfg,
    });
  }

  async openExternalUrl(url: string): Promise<void> {
    if (!isValidExternalUrl(url)) {
      throw new Error("Only http:// and https:// URLs are allowed");
    }
    await invoke("open_external_url", { url: url.trim() });
  }

  async openStorageMount(pathOrUrl: string): Promise<void> {
    const trimmed = pathOrUrl.trim();
    if (!trimmed) {
      throw new Error("Storage mount path or URL must not be empty");
    }
    await invoke("open_storage_mount", { pathOrUrl: trimmed });
  }

  async minimizeWindow(): Promise<void> {
    try {
      await getCurrentWindow().minimize();
    } catch {
      // Non-fatal outside Tauri runtime.
    }
  }

  async toggleMaximizeWindow(): Promise<void> {
    try {
      await getCurrentWindow().toggleMaximize();
    } catch {
      // Non-fatal outside Tauri runtime.
    }
  }

  async closeWindow(): Promise<void> {
    try {
      await getCurrentWindow().close();
    } catch {
      // Non-fatal outside Tauri runtime.
    }
  }

  async isWindowMaximized(): Promise<boolean> {
    try {
      return await getCurrentWindow().isMaximized();
    } catch {
      return false;
    }
  }

  async subscribeDaemonEvents(handlers: DaemonEventHandlers): Promise<() => void> {
    const unlisteners: UnlistenFn[] = [];
    try {
      unlisteners.push(
        await listen<DaemonLogPayload>("tailcable://daemon-log", (e) => {
          handlers.onLog(e.payload);
        }),
      );
      unlisteners.push(
        await listen<UpStartedInfo>("tailcable://daemon-startup", (e) => {
          handlers.onStartup(e.payload);
        }),
      );
      unlisteners.push(
        await listen<{ code: number | null; error?: string | null }>(
          "tailcable://daemon-exit",
          (e) => {
            handlers.onExit(e.payload.code ?? null, e.payload.error ?? null);
          },
        ),
      );
    } catch {
      // Ignore outside Tauri webview runtime (e.g. standalone Vite/test preview).
    }
    return () => {
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }

  async lanDiscover(): Promise<LanDiscoverPayload> {
    return invoke<LanDiscoverPayload>("tailcable_lan_discover");
  }

  async lanPendingPairs(): Promise<LanPendingPayload> {
    return invoke<LanPendingPayload>("tailcable_lan_pending");
  }

  async lanRequestPair(target: string): Promise<PairedLanPeer> {
    return invoke<PairedLanPeer>("tailcable_lan_request_pair", { target });
  }

  async lanApprovePair(requestId: string): Promise<PairedLanPeer> {
    return invoke<PairedLanPeer>("tailcable_lan_approve_pair", { requestId });
  }

  async lanRejectPair(requestId: string): Promise<void> {
    await invoke("tailcable_lan_reject_pair", { requestId });
  }

  async lanGenerateCode(): Promise<LanPairingCode> {
    return invoke<LanPairingCode>("tailcable_lan_generate_code");
  }

  async lanPairWithCode(target: string, code: string): Promise<PairedLanPeer> {
    return invoke<PairedLanPeer>("tailcable_lan_pair_with_code", { target, code });
  }

  async lanUnpair(nodeId: string): Promise<void> {
    await invoke("tailcable_lan_unpair", { nodeId });
  }

  async previewDoctorFix(action: DoctorFixAction): Promise<DoctorFixPreview> {
    return invoke<DoctorFixPreview>("tailcable_preview_doctor_fix", { action });
  }

  async runDoctorFix(action: DoctorFixAction): Promise<DoctorFixStarted> {
    return invoke<DoctorFixStarted>("tailcable_run_doctor_fix", { action });
  }

  async cancelDoctorFix(): Promise<void> {
    await invoke("tailcable_cancel_doctor_fix");
  }

  async subscribeFixEvents(handlers: FixEventHandlers): Promise<() => void> {
    const unlisteners: UnlistenFn[] = [];
    try {
      unlisteners.push(
        await listen<FixLogEvent>("tailcable://fix-log", (e) => {
          handlers.onLog(e.payload);
        }),
      );
      unlisteners.push(
        await listen<FixExitEvent>("tailcable://fix-exit", (e) => {
          handlers.onExit(e.payload);
        }),
      );
    } catch {
      // Ignore outside Tauri runtime.
    }
    return () => {
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }
}

export function createDefaultBridge(): TailCableBridge {
  return new TauriTailCableBridge();
}
