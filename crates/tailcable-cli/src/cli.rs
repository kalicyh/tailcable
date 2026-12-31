//! CLI argument definitions (`clap` derive) and input parsers for `tailcable`.

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use tailcable_daemon::{IpcEndpoint, TailCableConfig};
use tailcable_proto::{PhysicalSlotId, PortAddress};

/// TailCable — cross-platform USB-over-Tailscale for remote mobile flashing
/// (ADB / Fastboot / Qualcomm EDL / MTK BROM / DFU) and embedded debugging
/// (ESP32 / STM32 / RP2040 / JTAG / SWD / UART).
#[derive(Debug, Parser)]
#[command(name = "tailcable", version, about, propagate_version = true)]
pub struct Cli {
    /// Path to `tailcable.toml` configuration file.
    #[arg(long, global = true, value_name = "PATH", env = "TAILCABLE_CONFIG")]
    pub config: Option<PathBuf>,

    /// Override local daemon IPC socket path or loopback `host:port`.
    #[arg(long, global = true, value_name = "ENDPOINT", env = "TAILCABLE_IPC")]
    pub ipc: Option<String>,

    /// Emit machine-readable JSON output for read/query commands.
    #[arg(long, global = true)]
    pub json: bool,

    /// Enable verbose debug logging.
    #[arg(short, long, global = true)]
    pub verbose: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Start the embedded Tailscale/Headscale node, Control/Data planes, hotplug watcher, and local IPC.
    #[command(visible_alias = "daemon")]
    Up(UpArgs),

    /// Gracefully stop a running local TailCable daemon via IPC.
    Down,

    /// Show local node Tailnet state, P2P/DERP link health, shared slots, and remote attachments.
    Status,

    /// List online/offline Tailnet peers, tags, and Direct P2P vs DERP Relay paths.
    Peers,

    /// List local physical USB devices with PhysicalSlotId, USB2/USB3 companions, and inferred mode.
    List,

    /// Share a local physical USB port (sticky across mode switches) or device VID:PID.
    Share(ShareArgs),

    /// Stop sharing a previously exported USB slot.
    Unshare(UnshareArgs),

    /// Inspect resources exported by remote Tailnet peers.
    Remote(RemoteArgs),

    /// Attach a remote peer's shared USB slot (`<peer>/<slot_id>`) with sticky auto-reattach.
    Attach(AttachArgs),

    /// Detach an active remote USB attachment.
    Detach(DetachArgs),

    /// Discover nearby LAN computers and manage 1-click or 6-digit PIN LAN pairing.
    Lan(LanArgs),

    /// Manage the macOS lightweight Linux Micro-VM (`vfkit` / `orbctl` / `limactl`).
    Vm(VmArgs),

    /// Execute a flashing or debugging command inside the macOS Micro-VM with current dir mounted.
    Exec(ExecArgs),

    /// Start a zero-VM native protocol fast-path on macOS (UART PTY or ADB TCP forwarder).
    Fastpath(FastpathArgs),

    /// Run OS-specific environment & driver diagnostics (`vhci_hcd`, `usbip-win2`, `vfkit`, IOKit).
    Doctor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TransportModeArg {
    /// Local Gigabit LAN auto-discovery & pairing only (zero Tailscale login required).
    Lan,
    /// Embedded Tailscale / Headscale mesh only.
    Tailscale,
    /// Runs LAN immediately alongside Tailscale (prefers LAN direct for paired peers).
    Hybrid,
}

impl From<TransportModeArg> for tailcable_daemon::TransportMode {
    fn from(value: TransportModeArg) -> Self {
        match value {
            TransportModeArg::Lan => Self::Lan,
            TransportModeArg::Tailscale => Self::Tailscale,
            TransportModeArg::Hybrid => Self::Hybrid,
        }
    }
}

#[derive(Debug, Args, Clone)]
pub struct UpArgs {
    /// Node hostname advertised on the LAN / Tailnet (e.g. `lab-host-a`).
    #[arg(long)]
    pub hostname: Option<String>,

    /// Persistent directory for node keys, paired LAN peers, and local daemon state.
    #[arg(long)]
    pub state_dir: Option<PathBuf>,

    /// Network transport mode (`lan`, `tailscale`, or `hybrid`; default: `hybrid`).
    #[arg(long, value_enum)]
    pub mode: Option<TransportModeArg>,

    /// Tailscale or Headscale pre-authentication key (`tskey-...`).
    #[arg(long, env = "TS_AUTHKEY", hide_env_values = true)]
    pub auth_key: Option<String>,

    /// Custom coordination server URL for self-hosted Headscale (e.g. `https://hs.example.com`).
    #[arg(long)]
    pub control_url: Option<String>,

    /// Register as an ephemeral Tailnet node removed automatically when offline.
    #[arg(long)]
    pub ephemeral: bool,

    /// Disable client-side virtual USB (VHCI) driver attachment (host-only or testing mode).
    #[arg(long)]
    pub no_vhci: bool,

    /// Override Control Plane RPC TCP port (default: 32410).
    #[arg(long)]
    pub control_port: Option<u16>,

    /// Override USB/IP Data Plane TCP port (default: 32400).
    #[arg(long)]
    pub data_port: Option<u16>,

    /// Override UDP port for LAN multicast/broadcast discovery (`0` disables discovery; default: 32411).
    #[arg(long)]
    pub lan_discovery_port: Option<u16>,

    /// Override TCP port for LAN 1-click & 6-digit PIN pairing (default: 32412).
    #[arg(long)]
    pub lan_pair_port: Option<u16>,
}

#[derive(Debug, Args, Clone)]
#[command(group(
    ArgGroup::new("share_target")
        .required(true)
        .args(["port", "device"]),
))]
pub struct ShareArgs {
    /// Physical USB port to bind sticky (e.g. `1-2.3`, `01-1.2`, or `bus1:2.3`).
    #[arg(long, value_name = "BUS:CHAIN")]
    pub port: Option<String>,

    /// Match a USB device by `VID:PID` (e.g. `18d1:4ee7`).
    #[arg(long, value_name = "VID:PID")]
    pub device: Option<String>,

    /// Optional USB serial number filter (only valid with `--device`).
    #[arg(long, requires = "device")]
    pub serial: Option<String>,

    /// Optional custom logical slot identifier (defaults to canonical port ID or `dev-<vid>-<pid>`).
    #[arg(long)]
    pub slot_id: Option<String>,

    /// Comma-separated Tailnet peer hostnames/logins/node IDs allowed to lease this slot.
    #[arg(long, value_delimiter = ',', value_name = "PEERS")]
    pub allow: Vec<String>,

    /// Comma-separated Tailscale ACL tags allowed to lease this slot (e.g. `tag:flasher`).
    #[arg(long = "allow-tag", value_delimiter = ',', value_name = "TAGS")]
    pub allow_tags: Vec<String>,

    /// Allow multiple clients concurrently (disables default exclusive slot lease).
    #[arg(long)]
    pub non_exclusive: bool,
}

#[derive(Debug, Args, Clone)]
pub struct UnshareArgs {
    /// Slot identifier previously returned by `tailcable share` or shown in `tailcable status`.
    pub slot_id: String,
}

#[derive(Debug, Args, Clone)]
pub struct RemoteArgs {
    #[command(subcommand)]
    pub command: RemoteCommands,
}

#[derive(Debug, Subcommand, Clone)]
pub enum RemoteCommands {
    /// List shared USB slots exported by a remote Tailnet peer.
    List {
        /// Remote peer hostname, DNS name, or Tailnet IP (e.g. `lab-host-a`).
        peer: String,
        /// Optional remote Control Plane port override (default: 32410).
        #[arg(long)]
        port: Option<u16>,
    },
}

#[derive(Debug, Args, Clone)]
pub struct AttachArgs {
    /// Target remote slot in `<peer>/<slot_id>` format (e.g. `lab-host-a/1-2.3`).
    pub target: String,

    /// Keep lease alive and automatically re-attach across USB mode switches (default: enabled).
    #[arg(long, conflicts_with = "no_sticky")]
    pub sticky: bool,

    /// Disable automatic sticky re-attachment on device disconnect/re-enumeration.
    #[arg(long)]
    pub no_sticky: bool,

    /// Optional remote Control Plane port override (default: 32410).
    #[arg(long)]
    pub control_port: Option<u16>,
}

impl AttachArgs {
    /// Returns whether sticky re-enumeration re-attachment is enabled (`true` by default).
    pub fn sticky_enabled(&self) -> bool {
        !self.no_sticky
    }
}

#[derive(Debug, Args, Clone)]
pub struct DetachArgs {
    /// Active attachment identifier (e.g. `lab-host-a/1-2.3`).
    pub attachment_id: String,
}

#[derive(Debug, Args, Clone)]
pub struct LanArgs {
    #[command(subcommand)]
    pub command: LanCommands,
}

#[derive(Debug, Subcommand, Clone)]
pub enum LanCommands {
    /// List nearby discovered LAN computers, paired LAN peers, local LAN IPs, and pending requests.
    Discover,

    /// List pending incoming 1-click pairing requests and any active outgoing confirmation code.
    Pending,

    /// Request 1-click LAN pairing with a nearby computer (zero PIN typing; awaits remote approval).
    Request {
        /// Remote hostname, node ID, IP, or `ip:port` (e.g. `Win11-PC` or `192.168.1.42`).
        target: String,
    },

    /// Approve an incoming 1-click LAN pairing request by `request_id`.
    Approve {
        /// Pending request identifier returned by `tailcable lan pending` or `tailcable lan discover`.
        request_id: String,
    },

    /// Reject an incoming 1-click LAN pairing request by `request_id`.
    Reject {
        /// Pending request identifier returned by `tailcable lan pending` or `tailcable lan discover`.
        request_id: String,
    },

    /// Generate a 6-digit LAN pairing PIN (headless CLI / server fallback; 5-minute TTL).
    Code,

    /// Pair with a remote computer using its 6-digit LAN pairing PIN (headless fallback).
    Pair {
        /// Remote hostname, node ID, IP, or `ip:port`.
        target: String,
        /// 6-digit pairing PIN shown on the remote computer.
        #[arg(long)]
        code: String,
    },

    /// Unpair a previously paired LAN computer by `node_id`.
    Unpair {
        /// Paired LAN peer `node_id`.
        node_id: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum VmRuntimeArg {
    Vfkit,
    Orbstack,
    Lima,
}

impl From<VmRuntimeArg> for tailcable_sys::macos_vm::VmRuntime {
    fn from(value: VmRuntimeArg) -> Self {
        match value {
            VmRuntimeArg::Vfkit => Self::Vfkit,
            VmRuntimeArg::Orbstack => Self::OrbStack,
            VmRuntimeArg::Lima => Self::Lima,
        }
    }
}

#[derive(Debug, Args, Clone)]
pub struct VmArgs {
    /// Override Micro-VM runtime (`vfkit`, `orbstack`, or `lima`).
    #[arg(long, global = true)]
    pub runtime: Option<VmRuntimeArg>,

    /// Host working directory mounted into the VM at `/workspace` via `virtio-fs`.
    #[arg(long, global = true)]
    pub workdir: Option<PathBuf>,

    #[command(subcommand)]
    pub command: VmCommands,
}

#[derive(Debug, Subcommand, Clone)]
pub enum VmCommands {
    /// Boot the lightweight Linux Micro-VM (`vfkit` / `orbctl` / `limactl`).
    Up {
        /// Number of vCPUs allocated to `vfkit` (default: 2).
        #[arg(long)]
        cpus: Option<u8>,
        /// Guest RAM in MiB allocated to `vfkit` (default: 512).
        #[arg(long)]
        memory: Option<u32>,
    },
    /// Gracefully stop the running Micro-VM.
    Stop,
    /// Query current Micro-VM runtime and running state.
    Status,
}

#[derive(Debug, Args, Clone)]
pub struct ExecArgs {
    /// Host working directory mounted into `/workspace` (defaults to current directory).
    #[arg(long)]
    pub workdir: Option<PathBuf>,

    /// Override Micro-VM runtime (`vfkit`, `orbstack`, or `lima`).
    #[arg(long)]
    pub runtime: Option<VmRuntimeArg>,

    /// Command and arguments to run inside the Linux Micro-VM (after `--`).
    #[arg(required = true, last = true)]
    pub command: Vec<String>,
}

#[derive(Debug, Args, Clone)]
pub struct FastpathArgs {
    #[command(subcommand)]
    pub command: FastpathCommands,
}

#[derive(Debug, Subcommand, Clone)]
pub enum FastpathCommands {
    /// Expose a remote UART serial TCP endpoint as a raw-mode local PTY (`/tmp/tailcable-tty-<slot>`).
    Serial {
        /// Physical slot label used to derive `/tmp/tailcable-tty-<slot>`.
        #[arg(long)]
        slot: String,
        /// Remote or local bridge TCP address (`host:port`) carrying raw UART bytes.
        #[arg(long)]
        remote: SocketAddr,
        /// Optional explicit symlink path overriding `/tmp/tailcable-tty-<slot>`.
        #[arg(long)]
        symlink: Option<PathBuf>,
    },
    /// Forward local loopback TCP connections (`127.0.0.1:<port>`) to a remote ADB bridge.
    Adb {
        /// Local loopback TCP port to listen on (0 selects an ephemeral port).
        #[arg(long, default_value_t = 5555)]
        listen: u16,
        /// Remote or local bridge TCP address (`host:port`).
        #[arg(long)]
        remote: SocketAddr,
    },
}

// ============================================================================
// Pure Parsers
// ============================================================================

/// Parses a physical USB port specification into a [`PhysicalSlotId`].
///
/// Accepted formats:
/// - Canonical USB topology notation: `"1-2.3"`, `"01-1.2"`, `"pci0-1.4"`
/// - Colon-separated bus/chain notation: `"bus1:2.3"`, `"1:2.3"`, `"01:1.2"`
pub fn parse_port_spec(spec: &str) -> Result<PhysicalSlotId> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        bail!("port specification must not be empty");
    }

    if let Some((raw_bus, raw_chain)) = trimmed.split_once(':') {
        let raw_bus = raw_bus.trim();
        let bus_id = if let Some(rest) = raw_bus
            .strip_prefix("bus")
            .or_else(|| raw_bus.strip_prefix("BUS"))
            .or_else(|| raw_bus.strip_prefix("Bus"))
        {
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric()) {
                rest
            } else {
                raw_bus
            }
        } else {
            raw_bus
        };

        if bus_id.is_empty() {
            bail!("missing bus id in port specification '{spec}'");
        }
        let port_chain = parse_port_chain(raw_chain.trim())
            .with_context(|| format!("invalid port chain in '{spec}'"))?;
        return Ok(PhysicalSlotId::new(bus_id.to_string(), port_chain));
    }

    let addr = PortAddress::parse_canonical(trimmed).ok_or_else(|| {
        anyhow::anyhow!(
            "invalid port specification '{spec}': expected `<bus>-<p1[.p2...]>` (e.g. `1-2.3`) or `<bus>:<p1[.p2...]>` (e.g. `bus1:2.3`)"
        )
    })?;
    Ok(PhysicalSlotId::new(addr.bus_id, addr.port_chain))
}

fn parse_port_chain(chain: &str) -> Result<Vec<u8>> {
    if chain.is_empty() {
        bail!("port chain must not be empty");
    }
    let mut ports = Vec::new();
    for seg in chain.split('.') {
        if seg.is_empty() {
            bail!("empty segment in port chain '{chain}'");
        }
        let n: u8 = seg
            .parse()
            .with_context(|| format!("invalid port number '{seg}' (expected 0..=255)"))?;
        ports.push(n);
    }
    Ok(ports)
}

/// Parses a USB `VID:PID` pair in hex (e.g. `"18d1:4ee7"` or `"0x18d1:0x4ee7"`).
pub fn parse_vid_pid(spec: &str) -> Result<(u16, u16)> {
    let trimmed = spec.trim();
    let (vid_raw, pid_raw) = trimmed.split_once(':').ok_or_else(|| {
        anyhow::anyhow!("invalid VID:PID '{spec}': expected hex `VID:PID` (e.g. `18d1:4ee7`)")
    })?;

    let parse_hex16 = |s: &str, label: &str| -> Result<u16> {
        let stripped = s
            .trim()
            .strip_prefix("0x")
            .or_else(|| s.trim().strip_prefix("0X"))
            .unwrap_or(s.trim());
        if stripped.is_empty() || stripped.len() > 4 {
            bail!("invalid {label} '{s}' in '{spec}'");
        }
        u16::from_str_radix(stripped, 16)
            .with_context(|| format!("invalid hex {label} '{s}' in '{spec}'"))
    };

    Ok((parse_hex16(vid_raw, "VID")?, parse_hex16(pid_raw, "PID")?))
}

/// Parses a remote attach target `<peer>/<slot_id>` (e.g. `"lab-host-a/1-2.3"`).
pub fn parse_remote_target(target: &str) -> Result<(String, String)> {
    let trimmed = target.trim();
    let (peer, slot_id) = trimmed.split_once('/').ok_or_else(|| {
        anyhow::anyhow!(
            "invalid attach target '{target}': expected `<peer>/<slot_id>` (e.g. `lab-host-a/1-2.3`)"
        )
    })?;
    let peer = peer.trim();
    let slot_id = slot_id.trim();
    if peer.is_empty() || slot_id.is_empty() {
        bail!("invalid attach target '{target}': both <peer> and <slot_id> must be non-empty");
    }
    if peer.chars().any(char::is_whitespace) || slot_id.chars().any(char::is_whitespace) {
        bail!("invalid attach target '{target}': whitespace is not permitted");
    }
    Ok((peer.to_string(), slot_id.to_string()))
}

/// Resolves the local daemon [`IpcEndpoint`] from an optional `--ipc` override
/// or the active [`TailCableConfig`].
pub fn resolve_ipc_endpoint(
    ipc_override: Option<&str>,
    config: &TailCableConfig,
) -> Result<IpcEndpoint> {
    if let Some(raw) = ipc_override {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            bail!("--ipc endpoint must not be empty");
        }
        if let Ok(addr) = trimmed.parse::<SocketAddr>() {
            if !addr.ip().is_loopback() {
                bail!(
                    "refusing non-loopback TCP IPC endpoint '{addr}'; local IPC must stay on loopback"
                );
            }
            return Ok(IpcEndpoint::Tcp(addr));
        }
        #[cfg(unix)]
        {
            return Ok(IpcEndpoint::from_path(PathBuf::from(trimmed)));
        }
        #[cfg(not(unix))]
        {
            bail!(
                "invalid --ipc endpoint '{trimmed}' on Windows: expected loopback `host:port` (e.g. `127.0.0.1:32419`)"
            );
        }
    }
    Ok(IpcEndpoint::from_path(config.effective_ipc_path()))
}
