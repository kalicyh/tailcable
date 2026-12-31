/**
 * Wire types mirroring `tailcable-cli --json` outputs and Tauri v2 backend commands.
 */

export type Locale = "zh-CN" | "en-US";
export type ThemePreference = "dark" | "light" | "system";
export type HostOs = "macos" | "windows" | "linux";
export type TransportMode = "lan" | "hybrid" | "tailscale";
export type FastPathKind = "serial" | "adb" | "storage" | "storage_nfs";

export type UsbSpeed =
  | "unknown"
  | "low"
  | "full"
  | "high"
  | "wireless"
  | "super"
  | "super_plus";

export type InferredDeviceMode =
  | "adb"
  | "fastboot"
  | "qualcomm_edl"
  | "mtk_brom"
  | "dfu"
  | "cdc_serial"
  | "uf2_mass_storage"
  | "jtag_swd"
  | "mass_storage"
  | "unknown";

export type SlotState =
  | "available"
  | "attached"
  | "reenumerating"
  | "waiting_device";

export interface PortAddress {
  bus_id: string;
  port_chain: number[];
}

export interface PhysicalSlotId {
  bus_id: string;
  port_chain: number[];
  companion_ports?: PortAddress[];
}

export interface UsbInterfaceSummary {
  interface_number: number;
  class: number;
  subclass: number;
  protocol: number;
  interface_name?: string | null;
}

export interface UsbDeviceSummary {
  vid: number;
  pid: number;
  manufacturer?: string | null;
  product?: string | null;
  serial?: string | null;
  speed: UsbSpeed;
  device_class: number;
  device_subclass: number;
  device_protocol: number;
  interfaces?: UsbInterfaceSummary[];
  inferred_mode: InferredDeviceMode;
}

export interface LocalUsbDeviceInfo {
  busid: string;
  slot: PhysicalSlotId;
  device: UsbDeviceSummary;
  shared: boolean;
}

export interface AccessPolicy {
  allow_peers?: string[];
  allow_tags?: string[];
  exclusive: boolean;
}

export type ShareMode =
  | ({ mode: "port_sticky" } & PhysicalSlotId)
  | {
      mode: "device_match";
      vid: number;
      pid: number;
      serial?: string | null;
    };

export interface SharedSlotInfo {
  slot_id: string;
  share_mode: ShareMode;
  policy: AccessPolicy;
  state: SlotState;
  busid?: string | null;
  current_device?: UsbDeviceSummary | null;
  active_lease_holder?: string | null;
  host_os?: string | null;
  preferred_fast_path?: FastPathKind | null;
  storage_volume_name?: string | null;
}

export interface LocalAttachmentInfo {
  attachment_id: string;
  peer_addr: string;
  slot_id: string;
  lease_id: string;
  sticky: boolean;
  busid?: string | null;
  local_bridge_addr?: string | null;
  state: SlotState;
  link_warning?: string | null;
  fast_path?: FastPathKind | null;
  mount_path?: string | null;
  volume_name?: string | null;
  webdav_url?: string | null;
}

export type LinkPath =
  | { lan_direct: string }
  | { direct: string }
  | { derp_relay: { region: string } };

export interface MeshNodeInfo {
  node_id: string;
  hostname: string;
  tailnet_ips: string[];
  dns_name?: string | null;
  auth_url?: string | null;
  online: boolean;
}

export interface MeshPeer {
  node_id: string;
  hostname: string;
  dns_name?: string | null;
  tailnet_ips: string[];
  online: boolean;
  link_path?: LinkPath | null;
  tags?: string[];
  rtt_ms?: number | null;
}

export interface MeshStatus {
  backend_state: string;
  running: boolean;
  self_node?: MeshNodeInfo | null;
  auth_url?: string | null;
  peers: MeshPeer[];
}

export interface StatusPayload {
  mesh: MeshStatus;
  shared_slots: SharedSlotInfo[];
  attachments: LocalAttachmentInfo[];
}

export type DoctorStatus = "ok" | "warn" | "fail";
export type DoctorRole = "host_share" | "client_receive" | "common";

export interface DoctorReport {
  name: string;
  status: DoctorStatus;
  summary: string;
  remediation?: string | null;
  /** Emitted by updated CLI (`#106`); older binaries omit this and are classified gracefully. */
  role?: DoctorRole;
  /** True for optional advanced capabilities (e.g. macOS full-protocol Micro-VM). */
  optional?: boolean;
}

export type DoctorFixAction =
  | "macos_install_vfkit"
  | "macos_build_microvm"
  | "windows_install_usbipd"
  | "linux_load_vhci";

export interface DoctorFixPreview {
  action: DoctorFixAction;
  available: boolean;
  unavailableReason?: string | null;
  commandDisplay: string;
  program: string;
  args: string[];
  targetDir?: string | null;
  requiresNote?: string | null;
}

export interface DoctorFixStarted {
  action: DoctorFixAction;
  pid?: number | null;
  commandDisplay: string;
}

export interface FixLogEvent {
  action: DoctorFixAction;
  stream: "stdout" | "stderr";
  line: string;
}

export interface FixExitEvent {
  action: DoctorFixAction;
  success: boolean;
  exitCode?: number | null;
  error?: string | null;
}

export interface HostInfo {
  os: string;
  arch: string;
  hostname: string;
  resolved_binary?: string | null;
}

export interface UpStartedInfo {
  status: "running" | "needs_login" | "starting" | "auth_required";
  online?: boolean;
  hostname?: string;
  tailnet_ips?: string[];
  auth_url?: string | null;
  control_port?: number;
  data_port?: number;
  ipc?: string;
}

export interface NodeStartConfig {
  transportMode: TransportMode;
  hostname: string;
  controlMode: "tailscale" | "headscale";
  controlUrl: string;
  authKey: string;
  ephemeral: boolean;
  noVhci: boolean;
  controlPort: string;
  dataPort: string;
  cliPath: string;
  ipcEndpoint: string;
}

export interface LanDiscoveredPeer {
  node_id: string;
  hostname: string;
  os: string;
  lan_ip: string;
  control_port: number;
  data_port: number;
  pair_port: number;
  paired: boolean;
  last_seen_ms?: number;
}

export interface PairedLanPeer {
  node_id: string;
  hostname: string;
  os: string;
  last_ip: string;
  control_port: number;
  data_port: number;
  paired_at_unix_ms?: number;
}

export interface LanPairingCode {
  code: string;
  expires_at_unix_ms: number;
  lan_ips: string[];
  pair_port: number;
}

export interface PendingLanPairRequest {
  request_id: string;
  node_id?: string;
  hostname: string;
  os: string;
  remote_ip: string;
  confirm_code: string;
  expires_at_unix_ms: number;
}

export interface OutgoingLanPairInfo {
  target: string;
  remote_hostname?: string | null;
  confirm_code: string;
  expires_at_unix_ms: number;
}

export interface LanPendingPayload {
  requests: PendingLanPairRequest[];
  outgoing?: OutgoingLanPairInfo | null;
}

export interface LanDiscoverPayload {
  peers: LanDiscoveredPeer[];
  local_ips: string[];
  pair_port: number;
  pending_requests?: PendingLanPairRequest[];
  paired_peers?: PairedLanPeer[];
}

export interface SharePortRequest {
  port: string;
  slotId?: string;
  allowPeers: string[];
  allowTags: string[];
  exclusive: boolean;
}

export interface AttachSlotRequest {
  peer: string;
  slotId: string;
  sticky: boolean;
}

export type DeviceKind =
  | "iphone"
  | "ipad"
  | "android"
  | "board"
  | "debugger"
  | "storage"
  | "usb";

export type ToastTone = "info" | "success" | "warning" | "danger";

export interface ToastMessage {
  id: number;
  tone: ToastTone;
  text: string;
}

export type ActiveDrawer = "doctor" | "settings" | "lan-pair" | null;
