//! Embedded mesh transport abstraction (`MeshTransport`), authenticated LAN
//! pairing transport (`LanTransport`), hybrid LAN+Tailscale router
//! (`HybridTransport`), and deterministic loopback mock (`LocalMockTransport`).

pub mod hybrid;
pub mod lan;
pub mod mock;

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite};

pub use hybrid::HybridTransport;
pub use lan::{
    LanConfig, LanDiscoveredPeer, LanPairingCode, LanTransport, OutgoingLanPairInfo, PairedLanPeer,
    PendingLanPairRequest, DEFAULT_LAN_DISCOVERY_PORT, DEFAULT_LAN_PAIR_PORT,
    LAN_CONFIRM_PAIR_TIMEOUT, LAN_DISCOVERY_STALE_TTL, LAN_MULTICAST_ADDR, LAN_PAIRING_CODE_TTL,
    LAN_PAIRING_MAX_ATTEMPTS,
};
pub use mock::{LocalMockTransport, MockMeshHub, MockMeshListener};

/// Result alias for `tailcable-net` operations.
pub type Result<T> = std::result::Result<T, NetError>;

/// Errors returned by [`MeshTransport`] and [`MeshListener`] implementations.
#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("mesh transport is not started")]
    NotStarted,

    #[error("mesh transport is already started")]
    AlreadyStarted,

    #[error("invalid mesh configuration: {0}")]
    InvalidConfig(String),

    #[error("interactive authentication required: {auth_url}")]
    AuthRequired { auth_url: String },

    #[error("peer not found: {0}")]
    PeerNotFound(String),

    #[error("port {0} is already bound")]
    PortInUse(u16),

    #[error("connection refused to {addr}:{port}")]
    ConnectionRefused { addr: String, port: u16 },

    #[error("operation timed out: {0}")]
    Timeout(String),

    #[error("authentication failed: {0}")]
    AuthFailed(String),

    #[error("pairing rejected: {0}")]
    PairingFailed(String),

    #[error("mesh backend error: {0}")]
    Backend(String),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// Startup configuration for an embedded TailCable mesh node (official Tailscale or Headscale).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshConfig {
    /// Hostname advertised on the Tailnet (e.g. `"lab-host-a"`).
    pub hostname: String,
    /// Persistent directory storing node keys and Tailnet state.
    pub state_dir: PathBuf,
    /// Optional reusable or one-off Tailscale/Headscale auth key (`tskey-...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_key: Option<String>,
    /// Optional custom coordination server URL (e.g. Headscale `https://hs.example.com`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_url: Option<String>,
    /// When `true`, registers as an ephemeral node removed automatically when offline.
    #[serde(default)]
    pub ephemeral: bool,
}

impl MeshConfig {
    /// Creates a `MeshConfig` with required `hostname` and `state_dir`.
    pub fn new(hostname: impl Into<String>, state_dir: impl Into<PathBuf>) -> Self {
        Self {
            hostname: hostname.into(),
            state_dir: state_dir.into(),
            auth_key: None,
            control_url: None,
            ephemeral: false,
        }
    }

    pub fn with_auth_key(mut self, auth_key: impl Into<String>) -> Self {
        self.auth_key = Some(auth_key.into());
        self
    }

    pub fn with_control_url(mut self, control_url: impl Into<String>) -> Self {
        self.control_url = Some(control_url.into());
        self
    }

    pub fn with_ephemeral(mut self, ephemeral: bool) -> Self {
        self.ephemeral = ephemeral;
        self
    }
}

/// Identity and addresses of the local embedded mesh node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshNodeInfo {
    pub node_id: String,
    pub hostname: String,
    pub tailnet_ips: Vec<IpAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    pub online: bool,
}

/// Snapshot of the embedded mesh node's current status and discovered peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshStatus {
    pub backend_state: String,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_node: Option<MeshNodeInfo>,
    /// Present when interactive browser/QR login is required to join the Tailnet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    #[serde(default)]
    pub peers: Vec<MeshPeer>,
}

/// Transport mode controlling whether TailCable operates over local LAN pairing,
/// embedded Tailscale/Headscale, or both concurrently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportMode {
    /// Local-area network discovery & 6-digit PIN pairing only (zero Tailscale login required).
    Lan,
    /// Embedded Tailscale / Headscale mesh only.
    Tailscale,
    /// Runs LAN transport immediately alongside Tailscale (prefers LAN direct for paired peers).
    #[default]
    Hybrid,
}

/// Active transport path between two Tailnet or LAN peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkPath {
    /// Direct encrypted peer-to-peer WireGuard path over Tailnet.
    Direct(SocketAddr),
    /// Direct Gigabit LAN path over authenticated local TCP (no Tailscale login required).
    LanDirect(SocketAddr),
    /// Relayed through a DERP server region (higher latency; may warrant flashing warning).
    DerpRelay { region: String },
}

impl LinkPath {
    pub const fn is_direct(&self) -> bool {
        matches!(self, Self::Direct(_) | Self::LanDirect(_))
    }

    pub const fn is_lan_direct(&self) -> bool {
        matches!(self, Self::LanDirect(_))
    }

    pub fn derp_region(&self) -> Option<&str> {
        match self {
            Self::DerpRelay { region } => Some(region.as_str()),
            Self::Direct(_) | Self::LanDirect(_) => None,
        }
    }
}

/// Measured path type and round-trip latency from a Tailnet ping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkQuality {
    pub path: LinkPath,
    pub rtt_ms: f32,
}

impl LinkQuality {
    pub const fn is_direct(&self) -> bool {
        self.path.is_direct()
    }
}

/// Summary of another node discovered in the Tailnet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshPeer {
    pub node_id: String,
    pub hostname: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_name: Option<String>,
    pub tailnet_ips: Vec<IpAddr>,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_path: Option<LinkPath>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Authenticated Tailnet identity of an inbound peer returned by `whois`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerIdentity {
    pub node_id: String,
    pub hostname: String,
    pub user_login: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub tailnet_ip: IpAddr,
}

/// Bidirectional asynchronous byte stream transported over the Tailnet mesh.
pub trait AsyncMeshStream: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T> AsyncMeshStream for T where T: AsyncRead + AsyncWrite + Unpin + Send {}

/// Listener accepting inbound mesh streams on a bound Tailnet port.
#[async_trait]
pub trait MeshListener: Send + Sync {
    /// Accepts the next inbound connection and returns the stream paired with
    /// the peer's Tailnet remote socket address (suitable for [`MeshTransport::whois`]).
    async fn accept(&self) -> Result<(Box<dyn AsyncMeshStream>, SocketAddr)>;

    /// Returns the Tailnet TCP port bound by this listener.
    fn local_port(&self) -> u16;
}

/// Pluggable asynchronous mesh network transport (implemented by embedded `tsnet`
/// and by [`LocalMockTransport`] for offline tests).
#[async_trait]
pub trait MeshTransport: Send + Sync {
    /// Starts the embedded mesh node and joins the configured Tailnet.
    async fn start(&self, cfg: MeshConfig) -> Result<MeshNodeInfo>;

    /// Returns the current node state, optional interactive `auth_url`, and peer list.
    async fn status(&self) -> Result<MeshStatus>;

    /// Lists all other nodes visible in the Tailnet.
    async fn peers(&self) -> Result<Vec<MeshPeer>>;

    /// Actively pings a peer's Tailnet IP to determine P2P direct vs DERP relay path and RTT.
    async fn ping(&self, target_ip: IpAddr) -> Result<LinkQuality>;

    /// Binds a TCP listener on `port` within the Tailnet.
    async fn listen(&self, port: u16) -> Result<Box<dyn MeshListener>>;

    /// Dials `peer_addr:port` (where `peer_addr` may be a Tailnet IP, hostname, DNS name, or node ID).
    async fn dial(&self, peer_addr: &str, port: u16) -> Result<Box<dyn AsyncMeshStream>>;

    /// Resolves the authenticated [`PeerIdentity`] for an inbound connection's `remote_addr`.
    async fn whois(&self, remote_addr: SocketAddr) -> Result<PeerIdentity>;

    /// Shuts down the embedded mesh node and releases its resources.
    async fn shutdown(&self) -> Result<()>;
}
