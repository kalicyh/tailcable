/**
 * TypeScript definitions mirroring the exact `--json` wire types emitted by
 * `tailcable-cli` (`crates/tailcable-cli`, `tailcable-daemon`, `tailcable-net`,
 * `tailcable-proto`, and `tailcable-sys`).
 */

export type Locale = "zh-CN" | "en-US";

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
}

export type LinkPath =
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
  /** Optional measured RTT in ms (populated when telemetry provides it). */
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

export interface DoctorReport {
  name: string;
  status: DoctorStatus;
  summary: string;
  remediation?: string | null;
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

export type NavTab = "topology" | "local" | "remote" | "doctor" | "settings";
export type ThemePreference = "system" | "light" | "dark";
export type BadgeTone = "neutral" | "success" | "warning" | "danger" | "info";
