//! Authenticated Gigabit LAN transport with UDP auto-discovery and X25519 + HMAC-SHA256
//! 6-digit PIN pairing (zero Tailscale login required).

use std::collections::HashMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use socket2::{Domain, Protocol, Socket, Type};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot, watch, Semaphore};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use x25519_dalek::{PublicKey, StaticSecret};

use crate::{
    AsyncMeshStream, LinkPath, LinkQuality, MeshConfig, MeshListener, MeshNodeInfo, MeshPeer,
    MeshStatus, MeshTransport, NetError, PeerIdentity, Result,
};

/// Default UDP port for LAN multicast/broadcast discovery beacons.
pub const DEFAULT_LAN_DISCOVERY_PORT: u16 = 32411;

/// Default TCP port for 6-digit PIN LAN pairing handshakes.
pub const DEFAULT_LAN_PAIR_PORT: u16 = 32412;

/// IPv4 site-local multicast group for LAN discovery beacons (`239.255.32.41`).
pub const LAN_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 32, 41);

/// Validity duration of a generated 6-digit pairing PIN (5 minutes).
pub const LAN_PAIRING_CODE_TTL: Duration = Duration::from_secs(300);

/// Maximum consecutive failed PIN attempts before a pairing code is locked out.
pub const LAN_PAIRING_MAX_ATTEMPTS: u32 = 5;

/// Stale timeout after which an unseen discovered LAN peer is pruned (5 seconds).
pub const LAN_DISCOVERY_STALE_TTL: Duration = Duration::from_secs(5);

/// Maximum time a 1-click pairing confirmation request waits for the remote user to approve (60s).
pub const LAN_CONFIRM_PAIR_TIMEOUT: Duration = Duration::from_secs(60);

/// Default interval between background TCP liveness probes for paired LAN peers (2 seconds).
pub const DEFAULT_LAN_LIVENESS_PROBE_INTERVAL: Duration = Duration::from_secs(2);

/// Default TCP connect timeout per background LAN peer liveness probe (1.5 seconds).
pub const DEFAULT_LAN_LIVENESS_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

const LAN_LIVENESS_MAX_CONSECUTIVE_TIMEOUTS: u32 = 2;

const LAN_DISCOVERY_INTERVAL: Duration = Duration::from_millis(1500);
const LAN_BEACON_MAGIC: &str = "tailcable-lan-v1";
const PAIR_PROTOCOL_VERSION: u16 = 1;
const AUTH_PROTOCOL_VERSION: u16 = 1;
const MAX_PAIR_FRAME_LEN: usize = 8 * 1024;
const MAX_AUTH_FRAME_LEN: usize = 1024;
const PAIR_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const AUTH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const LAN_DIAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const PING_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CONCURRENT_PAIR_HANDSHAKES: usize = 16;
const MAX_PENDING_CONFIRM_REQUESTS: usize = 16;
const MAX_CONCURRENT_AUTH_HANDSHAKES: usize = 64;
const MAX_CONCURRENT_LIVENESS_PROBES: usize = 16;
const MAX_DISCOVERED_PEERS: usize = 256;
const MAX_BEACON_NODE_ID_LEN: usize = 128;
const MAX_BEACON_HOSTNAME_LEN: usize = 128;
const MAX_BEACON_OS_LEN: usize = 64;
const MAX_WHOIS_ENTRIES: usize = 4096;

type HmacSha256 = Hmac<Sha256>;

/// Configuration controlling [`LanTransport`] binding, discovery, and pairing ports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanConfig {
    /// Local interface IP to bind TCP listeners on (`0.0.0.0` in production; `127.0.0.1` in tests).
    pub bind_ip: IpAddr,
    /// Control Plane TCP port advertised in discovery beacons and pairing metadata.
    pub control_port: u16,
    /// Data Plane TCP port advertised in discovery beacons and pairing metadata.
    pub data_port: u16,
    /// UDP port for multicast + broadcast LAN discovery (`0` disables discovery).
    pub discovery_port: u16,
    /// TCP port for 6-digit PIN pairing (`0` binds an ephemeral OS port).
    pub pair_port: u16,
    /// Whether to run UDP multicast/broadcast discovery beacons.
    pub enable_discovery: bool,
}

impl Default for LanConfig {
    fn default() -> Self {
        Self {
            bind_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            control_port: 32410,
            data_port: 32400,
            discovery_port: DEFAULT_LAN_DISCOVERY_PORT,
            pair_port: DEFAULT_LAN_PAIR_PORT,
            enable_discovery: true,
        }
    }
}

/// A nearby TailCable host discovered on the local Wi-Fi/Ethernet network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanDiscoveredPeer {
    pub node_id: String,
    pub hostname: String,
    pub os: String,
    pub lan_ip: IpAddr,
    pub control_port: u16,
    pub data_port: u16,
    pub pair_port: u16,
    pub paired: bool,
    pub last_seen_ms: u64,
}

/// Active 6-digit LAN pairing code generated on this host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanPairingCode {
    pub code: String,
    pub expires_at_unix_ms: u64,
    pub lan_ips: Vec<IpAddr>,
    pub pair_port: u16,
}

/// Public summary of a paired LAN peer (never exposes `shared_secret_hex`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedLanPeer {
    pub node_id: String,
    pub hostname: String,
    pub os: String,
    pub last_ip: IpAddr,
    pub control_port: u16,
    pub data_port: u16,
    pub paired_at_unix_ms: u64,
}

/// Incoming 1-click LAN pairing request waiting for local user approval or rejection
/// (AirDrop-style confirmation card with optional visual 6-digit SAS `confirm_code`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingLanPairRequest {
    pub request_id: String,
    pub node_id: String,
    pub hostname: String,
    pub os: String,
    pub remote_ip: IpAddr,
    /// Visual 6-digit SAS code derived from the X25519 transcript (same on both computers;
    /// displayed for optional visual verification, NOT typed).
    pub confirm_code: String,
    pub expires_at_unix_ms: u64,
}

/// Status of an active outgoing 1-click LAN pairing request initiated by this host,
/// exposing the derived 6-digit visual SAS `confirm_code` while awaiting remote approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingLanPairInfo {
    pub target: SocketAddr,
    pub remote_hostname: String,
    pub confirm_code: String,
    pub expires_at_unix_ms: u64,
}

fn default_stored_pair_port() -> u16 {
    DEFAULT_LAN_PAIR_PORT
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredLanPeer {
    node_id: String,
    hostname: String,
    os: String,
    last_ip: IpAddr,
    control_port: u16,
    data_port: u16,
    #[serde(default = "default_stored_pair_port")]
    pair_port: u16,
    shared_secret_hex: String,
    paired_at_unix_ms: u64,
}

impl StoredLanPeer {
    fn to_public(&self) -> PairedLanPeer {
        PairedLanPeer {
            node_id: self.node_id.clone(),
            hostname: self.hostname.clone(),
            os: self.os.clone(),
            last_ip: self.last_ip,
            control_port: self.control_port,
            data_port: self.data_port,
            paired_at_unix_ms: self.paired_at_unix_ms,
        }
    }

    fn secret_bytes(&self) -> Result<[u8; 32]> {
        decode_hex_32(&self.shared_secret_hex)
            .ok_or_else(|| NetError::Backend("corrupted stored LAN shared_secret_hex".to_string()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredLanIdentity {
    node_id: String,
}

#[derive(Debug, Clone)]
struct ActivePairingCode {
    code: String,
    expires_at: Instant,
    failed_attempts: u32,
}

#[derive(Debug, Clone)]
struct DiscoveredEntry {
    node_id: String,
    hostname: String,
    os: String,
    lan_ip: IpAddr,
    control_port: u16,
    data_port: u16,
    pair_port: u16,
    last_seen: Instant,
    last_seen_ms: u64,
}

#[derive(Debug, Clone)]
struct LocalNodeIdentity {
    node_id: String,
    hostname: String,
    os: String,
    state_dir: PathBuf,
}

struct PendingConfirmEntry {
    info: PendingLanPairRequest,
    expires_at: Instant,
    decision_tx: oneshot::Sender<(bool, Option<oneshot::Sender<Result<PairedLanPeer>>>)>,
}

impl std::fmt::Debug for PendingConfirmEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingConfirmEntry")
            .field("info", &self.info)
            .finish()
    }
}

#[derive(Debug, Clone)]
struct ProbeState {
    reachable: bool,
    last_checked: Instant,
    last_ok: Option<Instant>,
    rtt_ms: Option<f32>,
    consecutive_timeouts: u32,
}

#[derive(Debug, Default)]
struct LanSharedState {
    local: Option<LocalNodeIdentity>,
    paired: HashMap<String, StoredLanPeer>,
    discovered: HashMap<String, DiscoveredEntry>,
    probe_reachable: HashMap<String, ProbeState>,
    active_code: Option<ActivePairingCode>,
    pending_confirms: HashMap<String, PendingConfirmEntry>,
    active_outgoing: Option<OutgoingLanPairInfo>,
    whois: HashMap<SocketAddr, PeerIdentity>,
}

impl LanSharedState {
    fn prune_stale_discovered(&mut self, now: Instant) {
        self.discovered.retain(|_, entry| {
            now.saturating_duration_since(entry.last_seen) <= LAN_DISCOVERY_STALE_TTL
        });
    }

    fn prune_expired_pending_confirms(&mut self, now: Instant) {
        self.pending_confirms
            .retain(|_, entry| now <= entry.expires_at);
    }

    fn mark_peer_reachable(&mut self, node_id: &str, rtt_ms: Option<f32>, now: Instant) {
        let resolved_rtt =
            rtt_ms.or_else(|| self.probe_reachable.get(node_id).and_then(|s| s.rtt_ms));
        self.probe_reachable.insert(
            node_id.to_string(),
            ProbeState {
                reachable: true,
                last_checked: now,
                last_ok: Some(now),
                rtt_ms: resolved_rtt,
                consecutive_timeouts: 0,
            },
        );
    }

    fn mark_peer_unreachable(&mut self, node_id: &str, now: Instant) {
        let prev_ok = self.probe_reachable.get(node_id).and_then(|s| s.last_ok);
        self.probe_reachable.insert(
            node_id.to_string(),
            ProbeState {
                reachable: false,
                last_checked: now,
                last_ok: prev_ok,
                rtt_ms: None,
                consecutive_timeouts: 0,
            },
        );
    }

    fn is_peer_online_locked(&self, node_id: &str) -> bool {
        self.discovered.contains_key(node_id)
            || self
                .probe_reachable
                .get(node_id)
                .is_some_and(|p| p.reachable)
    }

    fn ingest_beacon(
        &mut self,
        beacon: LanBeacon,
        src_ip: IpAddr,
        local_node_id: &str,
        now: Instant,
    ) -> bool {
        let node_id = beacon.node_id.trim();
        let hostname = beacon.hostname.trim();
        let os = beacon.os.trim();
        if beacon.magic != LAN_BEACON_MAGIC
            || node_id.is_empty()
            || node_id.len() > MAX_BEACON_NODE_ID_LEN
            || node_id == local_node_id
            || hostname.is_empty()
            || hostname.len() > MAX_BEACON_HOSTNAME_LEN
            || os.is_empty()
            || os.len() > MAX_BEACON_OS_LEN
            || (!beacon.goodbye && beacon.pair_port == 0)
        {
            return false;
        }

        if beacon.goodbye {
            self.discovered.remove(node_id);
            if self.paired.contains_key(node_id) {
                self.mark_peer_unreachable(node_id, now);
            }
            return true;
        }

        self.prune_stale_discovered(now);
        if !self.discovered.contains_key(node_id) && self.discovered.len() >= MAX_DISCOVERED_PEERS {
            return false;
        }

        self.discovered.insert(
            node_id.to_string(),
            DiscoveredEntry {
                node_id: node_id.to_string(),
                hostname: hostname.to_string(),
                os: os.to_string(),
                lan_ip: src_ip,
                control_port: beacon.control_port,
                data_port: beacon.data_port,
                pair_port: beacon.pair_port,
                last_seen: now,
                last_seen_ms: unix_ms_now(),
            },
        );
        if self.paired.contains_key(node_id) {
            self.mark_peer_reachable(node_id, None, now);
        }
        true
    }

    fn persist_paired_locked(&self) -> Result<()> {
        let Some(local) = &self.local else {
            return Ok(());
        };
        let path = local.state_dir.join("lan_peers.json");
        let mut list: Vec<&StoredLanPeer> = self.paired.values().collect();
        list.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        let json = serde_json::to_vec_pretty(&list)
            .map_err(|err| NetError::Backend(format!("serialize lan_peers.json: {err}")))?;
        write_atomic_secret_file(&path, &json)?;
        Ok(())
    }

    fn find_paired_by_query(&self, peer_addr: &str) -> Option<(&StoredLanPeer, IpAddr)> {
        let trimmed = peer_addr.trim();
        let trimmed_no_dot = trimmed.trim_end_matches('.');
        let trimmed_no_local = trimmed_no_dot
            .strip_suffix(".local")
            .unwrap_or(trimmed_no_dot);

        // 1. Exact node_id match
        if let Some(peer) = self.paired.get(trimmed) {
            let ip = self
                .discovered
                .get(&peer.node_id)
                .map(|d| d.lan_ip)
                .unwrap_or(peer.last_ip);
            return Some((peer, ip));
        }

        // 2. IP address match (checking both discovered LAN IP and stored last_ip)
        if let Ok(ip) = trimmed.parse::<IpAddr>() {
            if let Some(peer) = self.paired.values().find(|p| {
                p.last_ip == ip
                    || self
                        .discovered
                        .get(&p.node_id)
                        .is_some_and(|d| d.lan_ip == ip)
            }) {
                return Some((peer, ip));
            }
        }

        // 3. Hostname match (case-insensitive, allowing optional `.local` suffix)
        self.paired
            .values()
            .find(|p| {
                p.hostname.eq_ignore_ascii_case(trimmed_no_dot)
                    || p.hostname.eq_ignore_ascii_case(trimmed_no_local)
            })
            .map(|peer| {
                let ip = self
                    .discovered
                    .get(&peer.node_id)
                    .map(|d| d.lan_ip)
                    .unwrap_or(peer.last_ip);
                (peer, ip)
            })
    }
}

struct BackgroundTasks {
    shutdown_tx: watch::Sender<bool>,
    handles: Vec<JoinHandle<()>>,
}

impl BackgroundTasks {
    async fn shutdown(mut self) {
        self.shutdown_tx.send_replace(true);
        let handles = std::mem::take(&mut self.handles);
        let deadline = Instant::now() + Duration::from_millis(100);
        for mut handle in handles {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() || tokio::time::timeout(rem, &mut handle).await.is_err() {
                handle.abort();
                // Wait briefly for the aborted task to drop any SO_REUSEPORT UDP/TCP sockets
                // before `send_lan_goodbye_beacon` fires.
                let _ = tokio::time::timeout(Duration::from_millis(25), &mut handle).await;
            }
        }
    }
}

impl Drop for BackgroundTasks {
    fn drop(&mut self) {
        self.shutdown_tx.send_replace(true);
        for handle in &self.handles {
            handle.abort();
        }
    }
}

/// Authenticated Gigabit LAN [`MeshTransport`] with UDP auto-discovery and
/// X25519 + HMAC-SHA256 6-digit PIN pairing.
pub struct LanTransport {
    config: LanConfig,
    liveness_probe_interval: Duration,
    liveness_probe_timeout: Duration,
    enable_liveness_probe: bool,
    state: Arc<Mutex<LanSharedState>>,
    bound_pair_port: Arc<AtomicU16>,
    tasks: Mutex<Option<BackgroundTasks>>,
}

impl std::fmt::Debug for LanTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LanTransport")
            .field("config", &self.config)
            .field("liveness_probe_interval", &self.liveness_probe_interval)
            .field("liveness_probe_timeout", &self.liveness_probe_timeout)
            .field("enable_liveness_probe", &self.enable_liveness_probe)
            .field("bound_pair_port", &self.pair_port())
            .finish()
    }
}

impl LanTransport {
    /// Creates a new `LanTransport` with explicit [`LanConfig`].
    pub fn new(config: LanConfig) -> Self {
        Self {
            config,
            liveness_probe_interval: DEFAULT_LAN_LIVENESS_PROBE_INTERVAL,
            liveness_probe_timeout: DEFAULT_LAN_LIVENESS_PROBE_TIMEOUT,
            enable_liveness_probe: true,
            state: Arc::new(Mutex::new(LanSharedState::default())),
            bound_pair_port: Arc::new(AtomicU16::new(0)),
            tasks: Mutex::new(None),
        }
    }

    /// Creates a new `LanTransport` with default LAN ports (`32411` UDP discovery, `32412` TCP pairing).
    pub fn with_defaults() -> Self {
        Self::new(LanConfig::default())
    }

    /// Configures the interval between background paired-peer liveness probes.
    pub fn with_liveness_probe_interval(mut self, interval: Duration) -> Self {
        self.liveness_probe_interval = interval;
        self
    }

    /// Configures the TCP connect timeout for each paired-peer liveness probe.
    pub fn with_liveness_probe_timeout(mut self, timeout: Duration) -> Self {
        self.liveness_probe_timeout = timeout;
        self
    }

    /// Enables or disables the background paired-peer liveness probe task.
    pub fn with_liveness_probe(mut self, enabled: bool) -> Self {
        self.enable_liveness_probe = enabled;
        self
    }

    /// Runs a single liveness probe pass across all paired LAN peers immediately.
    pub async fn probe_paired_peers_now(&self) {
        probe_paired_peers_once(&self.state, self.liveness_probe_timeout).await;
    }

    /// Returns the most recently measured liveness probe RTT (ms) for `node_id`, if reachable.
    pub fn peer_probe_rtt_ms(&self, node_id: &str) -> Option<f32> {
        let guard = lock_unpoison(&self.state);
        guard
            .probe_reachable
            .get(node_id)
            .filter(|p| p.reachable)
            .and_then(|p| p.rtt_ms)
    }

    /// Returns the last timestamp when `node_id` passed a liveness check, if ever observed online.
    pub fn peer_last_ok(&self, node_id: &str) -> Option<Instant> {
        let guard = lock_unpoison(&self.state);
        guard.probe_reachable.get(node_id).and_then(|p| p.last_ok)
    }

    fn advertised_pair_port(&self) -> u16 {
        match self.pair_port() {
            0 => {
                if self.config.pair_port != 0 {
                    self.config.pair_port
                } else {
                    DEFAULT_LAN_PAIR_PORT
                }
            }
            port => port,
        }
    }

    /// Returns the LAN configuration.
    pub const fn config(&self) -> &LanConfig {
        &self.config
    }

    /// Returns the actual TCP port bound by the 6-digit PIN pairing service (`0` if not started).
    pub fn pair_port(&self) -> u16 {
        self.bound_pair_port.load(Ordering::Acquire)
    }

    /// Returns this node's persistent LAN `node_id` once started.
    pub fn node_id(&self) -> Option<String> {
        let guard = lock_unpoison(&self.state);
        guard.local.as_ref().map(|l| l.node_id.clone())
    }

    /// Returns local IPv4 LAN addresses usable by peers on the same Wi-Fi/Ethernet network.
    pub fn local_lan_ips(&self) -> Vec<IpAddr> {
        detect_local_lan_ips(self.config.bind_ip)
    }

    /// Returns currently discovered nearby LAN peers (pruning stale beacons older than 10s).
    pub fn discovered_peers(&self) -> Vec<LanDiscoveredPeer> {
        let mut guard = lock_unpoison(&self.state);
        guard.prune_stale_discovered(Instant::now());
        let mut peers: Vec<LanDiscoveredPeer> = guard
            .discovered
            .values()
            .map(|entry| LanDiscoveredPeer {
                node_id: entry.node_id.clone(),
                hostname: entry.hostname.clone(),
                os: entry.os.clone(),
                lan_ip: entry.lan_ip,
                control_port: entry.control_port,
                data_port: entry.data_port,
                pair_port: entry.pair_port,
                paired: guard.paired.contains_key(&entry.node_id),
                last_seen_ms: entry.last_seen_ms,
            })
            .collect();
        peers.sort_by(|a, b| a.hostname.cmp(&b.hostname).then(a.node_id.cmp(&b.node_id)));
        peers
    }

    /// Lists all persistently paired LAN peers from `lan_peers.json` (secrets omitted).
    pub fn list_paired(&self) -> Vec<PairedLanPeer> {
        let guard = lock_unpoison(&self.state);
        let mut list: Vec<PairedLanPeer> = guard
            .paired
            .values()
            .map(StoredLanPeer::to_public)
            .collect();
        list.sort_by(|a, b| a.hostname.cmp(&b.hostname).then(a.node_id.cmp(&b.node_id)));
        list
    }

    /// Returns `true` if `peer_addr` (node_id, hostname, or IP) matches a paired LAN peer.
    pub fn has_paired_peer(&self, peer_addr: &str) -> bool {
        let guard = lock_unpoison(&self.state);
        guard.find_paired_by_query(peer_addr).is_some()
    }

    /// Returns `true` if `peer_addr` matches a paired LAN peer currently known to be reachable
    /// (via fresh UDP discovery beacon or positive TCP liveness probe).
    pub fn is_paired_peer_online(&self, peer_addr: &str) -> bool {
        let mut guard = lock_unpoison(&self.state);
        guard.prune_stale_discovered(Instant::now());
        let Some((peer, _)) = guard.find_paired_by_query(peer_addr) else {
            return false;
        };
        guard.is_peer_online_locked(&peer.node_id)
    }

    /// Returns `true` if `ip` matches a paired LAN peer's known IP.
    pub fn has_paired_ip(&self, ip: IpAddr) -> bool {
        let guard = lock_unpoison(&self.state);
        guard.paired.values().any(|p| {
            p.last_ip == ip
                || guard
                    .discovered
                    .get(&p.node_id)
                    .is_some_and(|d| d.lan_ip == ip)
        })
    }

    /// Generates a fresh CSPRNG 6-digit pairing PIN valid for 5 minutes (max 5 failed attempts).
    pub fn generate_pairing_code(&self) -> Result<LanPairingCode> {
        let pair_port = self.pair_port();
        let code = generate_6_digit_code()?;
        let now = Instant::now();
        let expires_at_unix_ms =
            unix_ms_now().saturating_add(LAN_PAIRING_CODE_TTL.as_millis() as u64);

        {
            let mut guard = lock_unpoison(&self.state);
            if guard.local.is_none() {
                return Err(NetError::NotStarted);
            }
            guard.active_code = Some(ActivePairingCode {
                code: code.clone(),
                expires_at: now + LAN_PAIRING_CODE_TTL,
                failed_attempts: 0,
            });
        }

        Ok(LanPairingCode {
            code,
            expires_at_unix_ms,
            lan_ips: self.local_lan_ips(),
            pair_port,
        })
    }

    /// Resolves a user-supplied pairing target (`"192.168.1.42:32412"`, `"192.168.1.42"`,
    /// discovered hostname, or discovered `node_id`) into a concrete [`SocketAddr`].
    pub fn resolve_pair_target(&self, target: &str) -> Result<SocketAddr> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Err(NetError::InvalidConfig(
                "LAN pair target must not be empty".to_string(),
            ));
        }

        if let Ok(addr) = trimmed.parse::<SocketAddr>() {
            return Ok(addr);
        }

        let mut guard = lock_unpoison(&self.state);
        guard.prune_stale_discovered(Instant::now());

        if let Ok(ip) = trimmed.parse::<IpAddr>() {
            let port = guard
                .discovered
                .values()
                .find(|d| d.lan_ip == ip)
                .map(|d| d.pair_port)
                .unwrap_or(DEFAULT_LAN_PAIR_PORT);
            return Ok(SocketAddr::new(ip, port));
        }

        let stripped = trimmed
            .trim_end_matches('.')
            .strip_suffix(".local")
            .unwrap_or(trimmed.trim_end_matches('.'));
        if let Some(found) = guard.discovered.values().find(|d| {
            d.node_id == trimmed
                || d.hostname.eq_ignore_ascii_case(trimmed)
                || d.hostname.eq_ignore_ascii_case(stripped)
        }) {
            return Ok(SocketAddr::new(found.lan_ip, found.pair_port));
        }

        Err(NetError::PeerNotFound(format!(
            "LAN peer '{target}' not found in discovery cache; pass explicit <ip>:<port>"
        )))
    }

    /// Lists all currently pending incoming 1-click LAN pairing requests awaiting user confirmation.
    pub fn pending_pair_requests(&self) -> Vec<PendingLanPairRequest> {
        let mut guard = lock_unpoison(&self.state);
        guard.prune_expired_pending_confirms(Instant::now());
        let mut list: Vec<PendingLanPairRequest> = guard
            .pending_confirms
            .values()
            .map(|entry| entry.info.clone())
            .collect();
        list.sort_by(|a, b| {
            a.expires_at_unix_ms
                .cmp(&b.expires_at_unix_ms)
                .then(a.request_id.cmp(&b.request_id))
        });
        list
    }

    /// Returns the currently in-flight outgoing 1-click pairing request (including its visual
    /// 6-digit SAS `confirm_code`), if any.
    pub fn active_outgoing_pair(&self) -> Option<OutgoingLanPairInfo> {
        let guard = lock_unpoison(&self.state);
        guard.active_outgoing.clone()
    }

    /// Initiates a **1-click confirmation** LAN pairing request to `target_addr` (zero PIN typing!).
    ///
    /// Performs an ephemeral X25519 key exchange deriving both a persistent 256-bit `shared_secret`
    /// and a 6-digit visual SAS `confirm_code` (visible via [`Self::active_outgoing_pair`]), then
    /// waits up to [`LAN_CONFIRM_PAIR_TIMEOUT`] (60s) for the remote user to approve or reject.
    pub async fn request_pair(&self, target_addr: SocketAddr) -> Result<PairedLanPeer> {
        self.request_pair_with_timeout(target_addr, LAN_CONFIRM_PAIR_TIMEOUT)
            .await
    }

    /// Timeout-configurable variant of [`Self::request_pair`] (useful for deterministic tests).
    pub async fn request_pair_with_timeout(
        &self,
        target_addr: SocketAddr,
        confirm_timeout: Duration,
    ) -> Result<PairedLanPeer> {
        let local = {
            let guard = lock_unpoison(&self.state);
            guard.local.clone().ok_or(NetError::NotStarted)?
        };

        let mut stream =
            tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, TcpStream::connect(target_addr))
                .await
                .map_err(|_| {
                    NetError::Timeout(format!(
                        "timed out connecting to pair service {target_addr}"
                    ))
                })??;
        let _ = stream.set_nodelay(true);

        let sk_bytes: [u8; 32] = random_bytes()?;
        let sk = StaticSecret::from(sk_bytes);
        let pk_c = *PublicKey::from(&sk).as_bytes();
        let nonce_c: [u8; 32] = random_bytes()?;

        // 1. Send ClientHello in 1-Click Confirm mode
        let hello = PairClientHello {
            version: PAIR_PROTOCOL_VERSION,
            mode: PairRequestMode::Confirm,
            node_id: local.node_id.clone(),
            hostname: local.hostname.clone(),
            os: local.os.clone(),
            control_port: self.config.control_port,
            data_port: self.config.data_port,
            pair_port: self.advertised_pair_port(),
            eph_pub_hex: encode_hex(&pk_c),
            nonce_hex: encode_hex(&nonce_c),
        };
        tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, write_pair_msg(&mut stream, &hello))
            .await
            .map_err(|_| NetError::Timeout("pairing hello write timed out".to_string()))??;

        // 2. Receive ServerChallenge
        let challenge: PairServerChallenge =
            tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, read_pair_msg(&mut stream))
                .await
                .map_err(|_| NetError::Timeout("pairing challenge read timed out".to_string()))??;

        let challenge = match challenge {
            PairServerChallenge::Challenge(c) => c,
            PairServerChallenge::Error { reason } => return Err(NetError::PairingFailed(reason)),
        };

        if challenge.version != PAIR_PROTOCOL_VERSION {
            return Err(NetError::PairingFailed(format!(
                "unsupported pairing protocol version {}",
                challenge.version
            )));
        }
        if challenge.node_id.trim().is_empty() || challenge.node_id == local.node_id {
            return Err(NetError::PairingFailed(
                "invalid remote peer node_id in pairing challenge".to_string(),
            ));
        }

        let pk_s = decode_hex_32(&challenge.eph_pub_hex).ok_or_else(|| {
            NetError::PairingFailed("invalid server X25519 public key".to_string())
        })?;
        let nonce_s = decode_hex_32(&challenge.nonce_hex)
            .ok_or_else(|| NetError::PairingFailed("invalid server nonce".to_string()))?;

        let dh = x25519_shared_secret(sk, pk_s)?;
        let transcript = build_pair_transcript(
            &pk_c,
            &pk_s,
            &nonce_c,
            &nonce_s,
            &local.node_id,
            &challenge.node_id,
        );
        let confirm_code = derive_sas_code(&dh, &transcript);
        let confirm_key = derive_confirm_key(&dh, &transcript);
        let client_mac = hmac_sha256(&confirm_key, &[b"client-confirm", &transcript]);
        let expected_server_mac = hmac_sha256(&confirm_key, &[b"server-confirm", &transcript]);

        // Publish outgoing visual SAS confirmation code so local UI can display it while awaiting approval.
        {
            let mut guard = lock_unpoison(&self.state);
            guard.active_outgoing = Some(OutgoingLanPairInfo {
                target: target_addr,
                remote_hostname: challenge.hostname.clone(),
                confirm_code: confirm_code.clone(),
                expires_at_unix_ms: unix_ms_now()
                    .saturating_add(confirm_timeout.as_millis() as u64),
            });
        }
        struct ClearOutgoingGuard<'a> {
            state: &'a Arc<Mutex<LanSharedState>>,
            code: String,
        }
        impl Drop for ClearOutgoingGuard<'_> {
            fn drop(&mut self) {
                let mut guard = lock_unpoison(self.state);
                if guard
                    .active_outgoing
                    .as_ref()
                    .is_some_and(|o| o.confirm_code == self.code)
                {
                    guard.active_outgoing = None;
                }
            }
        }
        let _clear_guard = ClearOutgoingGuard {
            state: &self.state,
            code: confirm_code,
        };

        // 3. Send ClientProof binding the X25519 transcript
        let proof = PairClientProof {
            mac_hex: encode_hex(&client_mac),
        };
        tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, write_pair_msg(&mut stream, &proof))
            .await
            .map_err(|_| {
                NetError::Timeout("pairing confirm proof write timed out".to_string())
            })??;

        // 4. Wait for remote user to click Approve or Reject
        let wait_limit = confirm_timeout + Duration::from_secs(5);
        let confirm: PairServerConfirm =
            tokio::time::timeout(wait_limit, read_pair_msg(&mut stream))
                .await
                .map_err(|_| {
                    NetError::Timeout(
                        "timed out waiting for remote computer to confirm pairing".to_string(),
                    )
                })??;

        match confirm {
            PairServerConfirm::Rejected { reason, .. } => Err(NetError::PairingFailed(reason)),
            PairServerConfirm::Accepted { mac_hex } => {
                let server_mac = decode_hex_32(&mac_hex).ok_or_else(|| {
                    NetError::PairingFailed("invalid server confirmation MAC".to_string())
                })?;
                if !constant_time_eq_32(&server_mac, &expected_server_mac) {
                    return Err(NetError::PairingFailed(
                        "server mutual authentication proof failed".to_string(),
                    ));
                }

                let shared_secret = derive_confirm_shared_secret(&dh, &transcript);
                let stored = StoredLanPeer {
                    node_id: challenge.node_id,
                    hostname: challenge.hostname,
                    os: challenge.os,
                    last_ip: target_addr.ip(),
                    control_port: challenge.control_port,
                    data_port: challenge.data_port,
                    pair_port: target_addr.port(),
                    shared_secret_hex: encode_hex(&shared_secret),
                    paired_at_unix_ms: unix_ms_now(),
                };
                let public_peer = stored.to_public();

                {
                    let mut guard = lock_unpoison(&self.state);
                    let peer_id = stored.node_id.clone();
                    guard.paired.insert(peer_id.clone(), stored);
                    guard.mark_peer_reachable(&peer_id, None, Instant::now());
                    guard.persist_paired_locked()?;
                }

                info!(
                    peer = %public_peer.hostname,
                    node_id = %public_peer.node_id,
                    ip = %public_peer.last_ip,
                    "1-click LAN pairing succeeded"
                );
                Ok(public_peer)
            }
        }
    }

    /// Approves a pending incoming 1-click LAN pairing request by `request_id`,
    /// persists the paired peer to `lan_peers.json`, and sends the signed ACK to the initiator.
    pub async fn approve_pair(&self, request_id: &str) -> Result<PairedLanPeer> {
        let entry = {
            let mut guard = lock_unpoison(&self.state);
            if guard.local.is_none() {
                return Err(NetError::NotStarted);
            }
            guard.prune_expired_pending_confirms(Instant::now());
            guard.pending_confirms.remove(request_id)
        };

        let Some(pending) = entry else {
            return Err(NetError::PairingFailed(format!(
                "pending pairing request '{request_id}' not found or expired"
            )));
        };

        let (done_tx, done_rx) = oneshot::channel();
        if pending.decision_tx.send((true, Some(done_tx))).is_err() {
            return Err(NetError::PairingFailed(
                "pairing initiator disconnected before approval".to_string(),
            ));
        }

        tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, done_rx)
            .await
            .map_err(|_| NetError::Timeout("timed out finalizing approved pairing".to_string()))?
            .map_err(|_| {
                NetError::PairingFailed("pairing handler closed before completion".to_string())
            })?
    }

    /// Rejects a pending incoming 1-click LAN pairing request by `request_id`.
    pub fn reject_pair(&self, request_id: &str) -> Result<bool> {
        let entry = {
            let mut guard = lock_unpoison(&self.state);
            if guard.local.is_none() {
                return Err(NetError::NotStarted);
            }
            guard.prune_expired_pending_confirms(Instant::now());
            guard.pending_confirms.remove(request_id)
        };

        if let Some(pending) = entry {
            let _ = pending.decision_tx.send((false, None));
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Pairs with a remote LAN host listening on `target_addr` using its 6-digit `code`
    /// (headless CLI / server fallback).
    ///
    /// Performs an ephemeral X25519 key exchange authenticated by mutual HMAC-SHA256
    /// proofs so neither the PIN nor the derived 256-bit persistent shared secret ever
    /// crosses the wire in plaintext.
    pub async fn pair_with_peer(
        &self,
        target_addr: SocketAddr,
        code: &str,
    ) -> Result<PairedLanPeer> {
        let normalized_pin = normalize_pin(code)?;
        let local = {
            let guard = lock_unpoison(&self.state);
            guard.local.clone().ok_or(NetError::NotStarted)?
        };

        let mut stream =
            tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, TcpStream::connect(target_addr))
                .await
                .map_err(|_| {
                    NetError::Timeout(format!(
                        "timed out connecting to pair service {target_addr}"
                    ))
                })??;
        let _ = stream.set_nodelay(true);

        let sk_bytes: [u8; 32] = random_bytes()?;
        let sk = StaticSecret::from(sk_bytes);
        let pk_c = *PublicKey::from(&sk).as_bytes();
        let nonce_c: [u8; 32] = random_bytes()?;

        // 1. Send ClientHello
        let hello = PairClientHello {
            version: PAIR_PROTOCOL_VERSION,
            mode: PairRequestMode::Pin,
            node_id: local.node_id.clone(),
            hostname: local.hostname.clone(),
            os: local.os.clone(),
            control_port: self.config.control_port,
            data_port: self.config.data_port,
            pair_port: self.advertised_pair_port(),
            eph_pub_hex: encode_hex(&pk_c),
            nonce_hex: encode_hex(&nonce_c),
        };
        tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, write_pair_msg(&mut stream, &hello))
            .await
            .map_err(|_| NetError::Timeout("pairing hello write timed out".to_string()))??;

        // 2. Read ServerChallenge (or immediate error if server has no active code / locked out)
        let challenge: PairServerChallenge =
            tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, read_pair_msg(&mut stream))
                .await
                .map_err(|_| NetError::Timeout("pairing challenge read timed out".to_string()))??;

        let challenge = match challenge {
            PairServerChallenge::Challenge(c) => c,
            PairServerChallenge::Error { reason } => return Err(NetError::PairingFailed(reason)),
        };

        if challenge.version != PAIR_PROTOCOL_VERSION {
            return Err(NetError::PairingFailed(format!(
                "unsupported pairing protocol version {}",
                challenge.version
            )));
        }
        if challenge.node_id.trim().is_empty() || challenge.node_id == local.node_id {
            return Err(NetError::PairingFailed(
                "invalid remote peer node_id in pairing challenge".to_string(),
            ));
        }

        let pk_s = decode_hex_32(&challenge.eph_pub_hex).ok_or_else(|| {
            NetError::PairingFailed("invalid server X25519 public key".to_string())
        })?;
        let nonce_s = decode_hex_32(&challenge.nonce_hex)
            .ok_or_else(|| NetError::PairingFailed("invalid server nonce".to_string()))?;

        let dh = x25519_shared_secret(sk, pk_s)?;
        let transcript = build_pair_transcript(
            &pk_c,
            &pk_s,
            &nonce_c,
            &nonce_s,
            &local.node_id,
            &challenge.node_id,
        );
        let pin_key = derive_pin_key(&dh, &normalized_pin);
        let client_mac = hmac_sha256(&pin_key, &[b"client-proof", &transcript]);
        let expected_server_mac = hmac_sha256(&pin_key, &[b"server-proof", &transcript]);

        // 3. Send ClientProof proving knowledge of the 6-digit PIN first
        let proof = PairClientProof {
            mac_hex: encode_hex(&client_mac),
        };
        tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, write_pair_msg(&mut stream, &proof))
            .await
            .map_err(|_| NetError::Timeout("pairing proof write timed out".to_string()))??;

        // 4. Read ServerConfirm & verify server proof in constant time
        let confirm: PairServerConfirm =
            tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, read_pair_msg(&mut stream))
                .await
                .map_err(|_| NetError::Timeout("pairing confirm read timed out".to_string()))??;

        match confirm {
            PairServerConfirm::Rejected {
                reason,
                attempts_remaining,
            } => Err(NetError::PairingFailed(format!(
                "{reason} (attempts remaining: {attempts_remaining})"
            ))),
            PairServerConfirm::Accepted { mac_hex } => {
                let server_mac = decode_hex_32(&mac_hex).ok_or_else(|| {
                    NetError::PairingFailed("invalid server confirmation MAC".to_string())
                })?;
                if !constant_time_eq_32(&server_mac, &expected_server_mac) {
                    return Err(NetError::PairingFailed(
                        "server mutual authentication proof failed".to_string(),
                    ));
                }

                let shared_secret = derive_shared_secret(&dh, &transcript, &normalized_pin);
                let stored = StoredLanPeer {
                    node_id: challenge.node_id,
                    hostname: challenge.hostname,
                    os: challenge.os,
                    last_ip: target_addr.ip(),
                    control_port: challenge.control_port,
                    data_port: challenge.data_port,
                    pair_port: target_addr.port(),
                    shared_secret_hex: encode_hex(&shared_secret),
                    paired_at_unix_ms: unix_ms_now(),
                };
                let public_peer = stored.to_public();

                {
                    let mut guard = lock_unpoison(&self.state);
                    let peer_id = stored.node_id.clone();
                    guard.paired.insert(peer_id.clone(), stored);
                    guard.mark_peer_reachable(&peer_id, None, Instant::now());
                    guard.persist_paired_locked()?;
                }

                info!(
                    peer = %public_peer.hostname,
                    node_id = %public_peer.node_id,
                    ip = %public_peer.last_ip,
                    "LAN pairing succeeded"
                );
                Ok(public_peer)
            }
        }
    }

    /// Removes `node_id` from `lan_peers.json` and revokes any cached WhoIs sessions.
    pub fn unpair(&self, node_id: &str) -> Result<bool> {
        let mut guard = lock_unpoison(&self.state);
        if guard.local.is_none() {
            return Err(NetError::NotStarted);
        }
        let removed = guard.paired.remove(node_id).is_some();
        if removed {
            guard.probe_reachable.remove(node_id);
            guard.whois.retain(|_, id| id.node_id != node_id);
            guard.persist_paired_locked()?;
        }
        Ok(removed)
    }

    /// Injects a synthetic discovered peer (helper for deterministic unit tests without UDP multicast).
    #[cfg(test)]
    pub(crate) fn record_discovered_for_test(&self, peer: LanDiscoveredPeer) {
        let mut guard = lock_unpoison(&self.state);
        guard.discovered.insert(
            peer.node_id.clone(),
            DiscoveredEntry {
                node_id: peer.node_id,
                hostname: peer.hostname,
                os: peer.os,
                lan_ip: peer.lan_ip,
                control_port: peer.control_port,
                data_port: peer.data_port,
                pair_port: peer.pair_port,
                last_seen: Instant::now(),
                last_seen_ms: peer.last_seen_ms,
            },
        );
    }

    fn build_mesh_peers(&self, guard: &mut LanSharedState) -> Vec<MeshPeer> {
        guard.prune_stale_discovered(Instant::now());
        let mut peers: Vec<MeshPeer> = guard
            .paired
            .values()
            .map(|paired| {
                let discovered = guard.discovered.get(&paired.node_id);
                let ip = discovered.map(|d| d.lan_ip).unwrap_or(paired.last_ip);
                let control_port = discovered
                    .map(|d| d.control_port)
                    .unwrap_or(paired.control_port);
                let online = guard.is_peer_online_locked(&paired.node_id);
                let link_path = if online {
                    Some(LinkPath::LanDirect(SocketAddr::new(ip, control_port)))
                } else {
                    None
                };
                MeshPeer {
                    node_id: paired.node_id.clone(),
                    hostname: paired.hostname.clone(),
                    dns_name: Some(format!("{}.local", paired.hostname)),
                    tailnet_ips: vec![ip],
                    online,
                    link_path,
                    tags: vec!["lan:paired".to_string()],
                }
            })
            .collect();
        peers.sort_by(|a, b| a.hostname.cmp(&b.hostname).then(a.node_id.cmp(&b.node_id)));
        peers
    }
}

/// Authenticated LAN TCP listener returned by [`LanTransport::listen`].
pub struct LanMeshListener {
    local_port: u16,
    rx: tokio::sync::Mutex<mpsc::Receiver<(TcpStream, SocketAddr)>>,
    task: JoinHandle<()>,
}

impl Drop for LanMeshListener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[async_trait]
impl MeshListener for LanMeshListener {
    async fn accept(&self) -> Result<(Box<dyn AsyncMeshStream>, SocketAddr)> {
        let mut rx = self.rx.lock().await;
        let (stream, remote_addr) = rx.recv().await.ok_or_else(|| {
            NetError::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "LAN listener closed",
            ))
        })?;
        Ok((Box::new(stream), remote_addr))
    }

    fn local_port(&self) -> u16 {
        self.local_port
    }
}

#[async_trait]
impl MeshTransport for LanTransport {
    async fn start(&self, cfg: MeshConfig) -> Result<MeshNodeInfo> {
        let hostname = cfg.hostname.trim();
        if hostname.is_empty() {
            return Err(NetError::InvalidConfig(
                "hostname must not be empty".to_string(),
            ));
        }

        {
            let guard = lock_unpoison(&self.state);
            if guard.local.is_some() {
                return Err(NetError::AlreadyStarted);
            }
        }

        fs::create_dir_all(&cfg.state_dir)?;
        let node_id = load_or_create_node_id(&cfg.state_dir)?;
        let paired_peers = load_paired_peers(&cfg.state_dir)?;

        // Bind pairing TCP listener before marking node started so pair_port() is immediately valid.
        let pair_listener =
            TcpListener::bind(SocketAddr::new(self.config.bind_ip, self.config.pair_port)).await?;
        let actual_pair_port = pair_listener.local_addr()?.port();
        self.bound_pair_port
            .store(actual_pair_port, Ordering::Release);

        let local_identity = LocalNodeIdentity {
            node_id: node_id.clone(),
            hostname: hostname.to_string(),
            os: std::env::consts::OS.to_string(),
            state_dir: cfg.state_dir.clone(),
        };

        {
            let mut guard = lock_unpoison(&self.state);
            if guard.local.is_some() {
                return Err(NetError::AlreadyStarted);
            }
            guard.local = Some(local_identity.clone());
            guard.paired = paired_peers;
        }

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut handles = Vec::new();

        // Spawn LAN pairing TCP service
        let pair_state = Arc::clone(&self.state);
        let pair_cfg = self.config.clone();
        let pair_shutdown = shutdown_rx.clone();
        handles.push(tokio::spawn(async move {
            run_pair_server(pair_listener, pair_state, pair_cfg, pair_shutdown).await;
        }));

        // Bind UDP multicast/broadcast discovery socket BEFORE spawning so the kernel UDP
        // receive buffer is active immediately when `start()` returns (best-effort in sandboxes).
        if self.config.enable_discovery && self.config.discovery_port > 0 {
            match create_discovery_socket(self.config.discovery_port) {
                Ok(disc_socket) => {
                    let disc_state = Arc::clone(&self.state);
                    let disc_cfg = self.config.clone();
                    let disc_local = local_identity.clone();
                    let disc_shutdown = shutdown_rx.clone();
                    handles.push(tokio::spawn(async move {
                        run_discovery_loop(
                            disc_socket,
                            disc_state,
                            disc_local,
                            disc_cfg,
                            actual_pair_port,
                            disc_shutdown,
                        )
                        .await;
                    }));
                }
                Err(err) => {
                    debug!(
                        port = self.config.discovery_port,
                        error = %err,
                        "LAN UDP discovery socket unavailable; continuing without auto-discovery"
                    );
                }
            }
        }

        // Spawn lightweight background liveness prober for persisted paired peers
        // (runs an immediate initial probe on startup, then every `liveness_probe_interval`).
        if self.enable_liveness_probe {
            let probe_state = Arc::clone(&self.state);
            let probe_interval = self.liveness_probe_interval;
            let probe_timeout = self.liveness_probe_timeout;
            let probe_shutdown = shutdown_rx;
            handles.push(tokio::spawn(async move {
                run_liveness_probe_loop(probe_state, probe_interval, probe_timeout, probe_shutdown)
                    .await;
            }));
        }

        {
            let mut task_guard = lock_unpoison(&self.tasks);
            *task_guard = Some(BackgroundTasks {
                shutdown_tx,
                handles,
            });
        }

        let lan_ips = self.local_lan_ips();
        Ok(MeshNodeInfo {
            node_id,
            hostname: hostname.to_string(),
            tailnet_ips: lan_ips,
            dns_name: Some(format!("{hostname}.local")),
            auth_url: None,
            online: true,
        })
    }

    async fn status(&self) -> Result<MeshStatus> {
        let mut guard = lock_unpoison(&self.state);
        let Some(local) = guard.local.clone() else {
            return Ok(MeshStatus {
                backend_state: "Stopped".to_string(),
                running: false,
                self_node: None,
                auth_url: None,
                peers: Vec::new(),
            });
        };

        let peers = self.build_mesh_peers(&mut guard);
        let lan_ips = self.local_lan_ips();

        Ok(MeshStatus {
            backend_state: "Running".to_string(),
            running: true,
            self_node: Some(MeshNodeInfo {
                node_id: local.node_id,
                hostname: local.hostname.clone(),
                tailnet_ips: lan_ips,
                dns_name: Some(format!("{}.local", local.hostname)),
                auth_url: None,
                online: true,
            }),
            auth_url: None,
            peers,
        })
    }

    async fn peers(&self) -> Result<Vec<MeshPeer>> {
        let mut guard = lock_unpoison(&self.state);
        if guard.local.is_none() {
            return Err(NetError::NotStarted);
        }
        Ok(self.build_mesh_peers(&mut guard))
    }

    async fn ping(&self, target_ip: IpAddr) -> Result<LinkQuality> {
        let target = {
            let mut guard = lock_unpoison(&self.state);
            let local = guard.local.clone().ok_or(NetError::NotStarted)?;
            guard.prune_stale_discovered(Instant::now());
            let found = guard.paired.values().find(|p| {
                p.last_ip == target_ip
                    || guard
                        .discovered
                        .get(&p.node_id)
                        .is_some_and(|d| d.lan_ip == target_ip)
            });
            let Some(peer) = found else {
                return Err(NetError::PeerNotFound(target_ip.to_string()));
            };
            let secret = peer.secret_bytes()?;
            let disc = guard.discovered.get(&peer.node_id);
            PeerProbeTarget {
                local,
                node_id: peer.node_id.clone(),
                secret,
                ip: target_ip,
                fallback_ip: None,
                control_port: disc.map(|d| d.control_port).unwrap_or(peer.control_port),
                pair_port: disc.map(|d| d.pair_port).unwrap_or(peer.pair_port),
            }
        };

        if let ProbeOutcome::Reachable { port, rtt_ms, .. } =
            authenticated_probe_peer(&target, PING_PROBE_TIMEOUT).await
        {
            let mut guard = lock_unpoison(&self.state);
            if guard.paired.contains_key(&target.node_id) {
                guard.mark_peer_reachable(&target.node_id, Some(rtt_ms), Instant::now());
            }
            return Ok(LinkQuality {
                path: LinkPath::LanDirect(SocketAddr::new(target_ip, port)),
                rtt_ms,
            });
        }

        {
            let mut guard = lock_unpoison(&self.state);
            if guard.paired.contains_key(&target.node_id) {
                guard.mark_peer_unreachable(&target.node_id, Instant::now());
                guard.discovered.remove(&target.node_id);
            }
        }

        Err(NetError::ConnectionRefused {
            addr: target_ip.to_string(),
            port: target.control_port,
        })
    }

    async fn listen(&self, port: u16) -> Result<Box<dyn MeshListener>> {
        {
            let guard = lock_unpoison(&self.state);
            if guard.local.is_none() {
                return Err(NetError::NotStarted);
            }
        }

        let listener = TcpListener::bind(SocketAddr::new(self.config.bind_ip, port))
            .await
            .map_err(|err| {
                if err.kind() == std::io::ErrorKind::AddrInUse {
                    NetError::PortInUse(port)
                } else {
                    NetError::Io(err)
                }
            })?;
        let local_port = listener.local_addr()?.port();
        let (tx, rx) = mpsc::channel::<(TcpStream, SocketAddr)>(64);
        let state = Arc::clone(&self.state);
        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_AUTH_HANDSHAKES));

        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, remote_addr)) = listener.accept().await else {
                    break;
                };
                let Ok(permit) = Arc::clone(&sem).acquire_owned().await else {
                    break;
                };
                let state = Arc::clone(&state);
                let tx = tx.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    match authenticate_inbound_stream(stream, remote_addr, &state).await {
                        Ok(authed_stream) => {
                            let _ = tx.send((authed_stream, remote_addr)).await;
                        }
                        Err(err) => {
                            debug!(%remote_addr, error = %err, "rejected unauthenticated LAN connection");
                        }
                    }
                });
            }
        });

        Ok(Box::new(LanMeshListener {
            local_port,
            rx: tokio::sync::Mutex::new(rx),
            task,
        }))
    }

    async fn dial(&self, peer_addr: &str, port: u16) -> Result<Box<dyn AsyncMeshStream>> {
        let (local, peer, target_ip) = {
            let mut guard = lock_unpoison(&self.state);
            let local = guard.local.clone().ok_or(NetError::NotStarted)?;
            guard.prune_stale_discovered(Instant::now());
            let Some((peer, ip)) = guard.find_paired_by_query(peer_addr) else {
                return Err(NetError::PeerNotFound(peer_addr.to_string()));
            };
            (local, peer.clone(), ip)
        };

        let secret = peer.secret_bytes()?;
        let dial_res =
            match dial_and_authenticate_lan(&local, &peer, &secret, target_ip, port).await {
                Ok(stream) => Ok(stream),
                Err(primary_err) if target_ip != peer.last_ip => {
                    debug!(
                        peer = %peer.hostname,
                        discovered_ip = %target_ip,
                        fallback_ip = %peer.last_ip,
                        error = %primary_err,
                        "LAN dial via discovered IP failed; retrying persisted last_ip"
                    );
                    dial_and_authenticate_lan(&local, &peer, &secret, peer.last_ip, port).await
                }
                Err(err) => Err(err),
            };

        match dial_res {
            Ok(stream) => {
                let mut guard = lock_unpoison(&self.state);
                if guard.paired.contains_key(&peer.node_id) {
                    guard.mark_peer_reachable(&peer.node_id, None, Instant::now());
                }
                Ok(Box::new(stream))
            }
            Err(err) => {
                if matches!(
                    err,
                    NetError::ConnectionRefused { .. } | NetError::Timeout(_) | NetError::Io(_)
                ) {
                    let mut guard = lock_unpoison(&self.state);
                    if guard.paired.contains_key(&peer.node_id) {
                        guard.mark_peer_unreachable(&peer.node_id, Instant::now());
                        guard.discovered.remove(&peer.node_id);
                    }
                }
                Err(err)
            }
        }
    }

    async fn whois(&self, remote_addr: SocketAddr) -> Result<PeerIdentity> {
        let guard = lock_unpoison(&self.state);
        if guard.local.is_none() {
            return Err(NetError::NotStarted);
        }
        guard
            .whois
            .get(&remote_addr)
            .cloned()
            .ok_or_else(|| NetError::PeerNotFound(remote_addr.to_string()))
    }

    async fn shutdown(&self) -> Result<()> {
        // Snapshot identity & peer IPs before tearing down background tasks.
        let goodbye_ctx = if self.config.enable_discovery && self.config.discovery_port > 0 {
            let guard = lock_unpoison(&self.state);
            guard.local.clone().map(|local| {
                let mut peer_ips: Vec<Ipv4Addr> = Vec::new();
                for peer in guard.paired.values() {
                    if let IpAddr::V4(v4) = peer.last_ip {
                        if !peer_ips.contains(&v4) {
                            peer_ips.push(v4);
                        }
                    }
                }
                for disc in guard.discovered.values() {
                    if let IpAddr::V4(v4) = disc.lan_ip {
                        if !peer_ips.contains(&v4) {
                            peer_ips.push(v4);
                        }
                    }
                }
                (local, peer_ips)
            })
        } else {
            None
        };
        let pair_port = self.bound_pair_port.load(Ordering::Acquire);

        // Stop and join background discovery/pairing/probe tasks FIRST so all local sockets
        // close cleanly and no trailing normal heartbeat beacon can race after our goodbye packet.
        let bg = {
            let mut guard = lock_unpoison(&self.tasks);
            guard.take()
        };
        if let Some(tasks) = bg {
            tasks.shutdown().await;
        }

        // Best-effort rapid UDP goodbye beacon (< 5ms) so LAN peers immediately mark this node
        // offline instead of waiting for TCP liveness probes or discovery TTL expiry.
        if let Some((local, peer_ips)) = goodbye_ctx {
            let _ = tokio::time::timeout(
                Duration::from_millis(50),
                send_lan_goodbye_beacon(&local, &self.config, pair_port, &peer_ips),
            )
            .await;
        }

        self.bound_pair_port.store(0, Ordering::Release);
        {
            let mut guard = lock_unpoison(&self.state);
            guard.local = None;
            guard.active_code = None;
            guard.pending_confirms.clear();
            guard.active_outgoing = None;
            guard.discovered.clear();
            guard.probe_reachable.clear();
            guard.whois.clear();
        }
        Ok(())
    }
}

// ============================================================================
// Pairing Server (X25519 + HMAC-SHA256 6-Digit PIN)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PairRequestMode {
    /// 1-click user confirmation on the receiving host (primary zero-typing flow).
    Confirm,
    /// Headless 6-digit PIN verification fallback.
    #[default]
    Pin,
    /// Zero-side-effect HMAC-authenticated liveness probe for already-paired peers.
    Ping,
}

#[derive(Debug, Serialize, Deserialize)]
struct PairClientHello {
    version: u16,
    #[serde(default)]
    mode: PairRequestMode,
    node_id: String,
    hostname: String,
    os: String,
    control_port: u16,
    data_port: u16,
    #[serde(default = "default_stored_pair_port")]
    pair_port: u16,
    eph_pub_hex: String,
    nonce_hex: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct PairServerChallengeBody {
    version: u16,
    node_id: String,
    hostname: String,
    os: String,
    control_port: u16,
    data_port: u16,
    eph_pub_hex: String,
    nonce_hex: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PairServerChallenge {
    Challenge(PairServerChallengeBody),
    Error { reason: String },
}

#[derive(Debug, Serialize, Deserialize)]
struct PairClientProof {
    mac_hex: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum PairServerConfirm {
    Accepted {
        mac_hex: String,
    },
    Rejected {
        reason: String,
        attempts_remaining: u32,
    },
}

async fn run_pair_server(
    listener: TcpListener,
    state: Arc<Mutex<LanSharedState>>,
    cfg: LanConfig,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_PAIR_HANDSHAKES));

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, remote_addr)) => {
                        let Ok(permit) = Arc::clone(&sem).acquire_owned().await else {
                            break;
                        };
                        let state = Arc::clone(&state);
                        let cfg = cfg.clone();
                        let conn_shutdown = shutdown_rx.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            if let Err(err) =
                                handle_pair_connection(stream, remote_addr, &state, &cfg, conn_shutdown)
                                    .await
                            {
                                debug!(%remote_addr, error = %err, "LAN pairing connection failed");
                            }
                        });
                    }
                    Err(err) => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                        warn!(error = %err, "LAN pair listener accept failed");
                    }
                }
            }
        }
    }
}

async fn handle_pair_connection(
    mut stream: TcpStream,
    remote_addr: SocketAddr,
    state: &Arc<Mutex<LanSharedState>>,
    cfg: &LanConfig,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let _ = stream.set_nodelay(true);

    let hello: PairClientHello =
        tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, read_pair_msg(&mut stream))
            .await
            .map_err(|_| NetError::Timeout("pair hello read timed out".to_string()))??;

    if hello.version != PAIR_PROTOCOL_VERSION {
        let _ = write_pair_msg(
            &mut stream,
            &PairServerChallenge::Error {
                reason: format!("unsupported pairing version {}", hello.version),
            },
        )
        .await;
        return Ok(());
    }

    // Authenticated zero-side-effect liveness ping for already-paired peers (fallback when
    // control_port is not bound yet; immune to TUN-proxy fake SYN-ACKs & DHCP IP reuse).
    if hello.mode == PairRequestMode::Ping {
        let Some(nonce_c) = decode_hex_32(&hello.nonce_hex) else {
            return Ok(());
        };
        let (local_node_id, local_hostname, local_os, secret) = {
            let guard = lock_unpoison(state);
            let Some(local) = &guard.local else {
                return Err(NetError::NotStarted);
            };
            if hello.node_id == local.node_id {
                return Ok(());
            }
            let Some(paired) = guard.paired.get(&hello.node_id) else {
                return Ok(());
            };
            (
                local.node_id.clone(),
                local.hostname.clone(),
                local.os.clone(),
                paired.secret_bytes()?,
            )
        };
        let nonce_s: [u8; 32] = random_bytes()?;
        let server_mac = compute_auth_mac(
            &secret,
            b"tailcable-lan-ping-v1:server",
            &local_node_id,
            &hello.node_id,
            &nonce_c,
            &nonce_s,
        );
        let reply = PairServerChallenge::Challenge(PairServerChallengeBody {
            version: PAIR_PROTOCOL_VERSION,
            node_id: local_node_id,
            hostname: local_hostname,
            os: local_os,
            control_port: cfg.control_port,
            data_port: cfg.data_port,
            eph_pub_hex: encode_hex(&server_mac),
            nonce_hex: encode_hex(&nonce_s),
        });
        let _ =
            tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, write_pair_msg(&mut stream, &reply)).await;
        return Ok(());
    }

    let (local, precondition) = {
        let mut guard = lock_unpoison(state);
        let Some(local) = guard.local.clone() else {
            return Err(NetError::NotStarted);
        };
        let now = Instant::now();
        let check = match hello.mode {
            PairRequestMode::Ping => unreachable!("handled above"),
            PairRequestMode::Pin => match &guard.active_code {
                None => {
                    Err("no active pairing code on host; generate a 6-digit code first".to_string())
                }
                Some(active) if now > active.expires_at => {
                    guard.active_code = None;
                    Err("pairing code expired; generate a new 6-digit code".to_string())
                }
                Some(active) if active.failed_attempts >= LAN_PAIRING_MAX_ATTEMPTS => {
                    guard.active_code = None;
                    Err("pairing code locked out after too many failed attempts".to_string())
                }
                Some(_) => Ok(()),
            },
            PairRequestMode::Confirm => {
                guard.prune_expired_pending_confirms(now);
                if guard.pending_confirms.len() >= MAX_PENDING_CONFIRM_REQUESTS {
                    Err("too many pending pairing requests on host; try again shortly".to_string())
                } else {
                    Ok(())
                }
            }
        };
        (local, check)
    };

    if let Err(reason) = precondition {
        let _ = write_pair_msg(&mut stream, &PairServerChallenge::Error { reason }).await;
        return Ok(());
    }

    if hello.node_id.trim().is_empty()
        || hello.hostname.trim().is_empty()
        || hello.node_id == local.node_id
    {
        let _ = write_pair_msg(
            &mut stream,
            &PairServerChallenge::Error {
                reason: "invalid client identity".to_string(),
            },
        )
        .await;
        return Ok(());
    }

    let Some(pk_c) = decode_hex_32(&hello.eph_pub_hex) else {
        let _ = write_pair_msg(
            &mut stream,
            &PairServerChallenge::Error {
                reason: "invalid client X25519 public key".to_string(),
            },
        )
        .await;
        return Ok(());
    };
    let Some(nonce_c) = decode_hex_32(&hello.nonce_hex) else {
        let _ = write_pair_msg(
            &mut stream,
            &PairServerChallenge::Error {
                reason: "invalid client nonce".to_string(),
            },
        )
        .await;
        return Ok(());
    };

    let sk_bytes: [u8; 32] = random_bytes()?;
    let sk_s = StaticSecret::from(sk_bytes);
    let pk_s = *PublicKey::from(&sk_s).as_bytes();
    let nonce_s: [u8; 32] = random_bytes()?;
    let dh = x25519_shared_secret(sk_s, pk_c)?;

    // Send challenge WITHOUT any PIN-dependent MAC so attackers cannot offline-brute-force the PIN.
    let challenge = PairServerChallenge::Challenge(PairServerChallengeBody {
        version: PAIR_PROTOCOL_VERSION,
        node_id: local.node_id.clone(),
        hostname: local.hostname.clone(),
        os: local.os.clone(),
        control_port: cfg.control_port,
        data_port: cfg.data_port,
        eph_pub_hex: encode_hex(&pk_s),
        nonce_hex: encode_hex(&nonce_s),
    });
    tokio::time::timeout(
        PAIR_HANDSHAKE_TIMEOUT,
        write_pair_msg(&mut stream, &challenge),
    )
    .await
    .map_err(|_| NetError::Timeout("pair challenge write timed out".to_string()))??;

    // Receive client proof binding the X25519 transcript (and PIN when in Pin mode).
    let proof: PairClientProof =
        tokio::time::timeout(PAIR_HANDSHAKE_TIMEOUT, read_pair_msg(&mut stream))
            .await
            .map_err(|_| NetError::Timeout("pair proof read timed out".to_string()))??;

    let got_client_mac = decode_hex_32(&proof.mac_hex)
        .ok_or_else(|| NetError::PairingFailed("invalid client MAC format".to_string()))?;

    let transcript = build_pair_transcript(
        &pk_c,
        &pk_s,
        &nonce_c,
        &nonce_s,
        &hello.node_id,
        &local.node_id,
    );

    if hello.mode == PairRequestMode::Confirm {
        let confirm_key = derive_confirm_key(&dh, &transcript);
        let expected_client_mac = hmac_sha256(&confirm_key, &[b"client-confirm", &transcript]);
        if !constant_time_eq_32(&got_client_mac, &expected_client_mac) {
            let _ = write_pair_msg(
                &mut stream,
                &PairServerConfirm::Rejected {
                    reason: "client X25519 transcript proof failed".to_string(),
                    attempts_remaining: 0,
                },
            )
            .await;
            return Ok(());
        }

        let confirm_code = derive_sas_code(&dh, &transcript);
        let request_id = format!("pair-{}", encode_hex(&random_bytes::<8>()?));
        let now = Instant::now();
        let expires_at = now + LAN_CONFIRM_PAIR_TIMEOUT;
        let expires_at_unix_ms =
            unix_ms_now().saturating_add(LAN_CONFIRM_PAIR_TIMEOUT.as_millis() as u64);
        let (decision_tx, decision_rx) = oneshot::channel();

        let queued = {
            let mut guard = lock_unpoison(state);
            guard.prune_expired_pending_confirms(now);
            // Deduplicate by initiator node_id so double-clicks replace any prior pending request
            // cleanly instead of stacking duplicate popups or exhausting the pending cap.
            guard
                .pending_confirms
                .retain(|_, existing| existing.info.node_id != hello.node_id);
            if guard.pending_confirms.len() >= MAX_PENDING_CONFIRM_REQUESTS {
                false
            } else {
                guard.pending_confirms.insert(
                    request_id.clone(),
                    PendingConfirmEntry {
                        info: PendingLanPairRequest {
                            request_id: request_id.clone(),
                            node_id: hello.node_id.clone(),
                            hostname: hello.hostname.clone(),
                            os: hello.os.clone(),
                            remote_ip: remote_addr.ip(),
                            confirm_code,
                            expires_at_unix_ms,
                        },
                        expires_at,
                        decision_tx,
                    },
                );
                true
            }
        };

        if !queued {
            let _ = write_pair_msg(
                &mut stream,
                &PairServerConfirm::Rejected {
                    reason: "too many pending pairing requests on host; try again shortly"
                        .to_string(),
                    attempts_remaining: 0,
                },
            )
            .await;
            return Ok(());
        }

        // Wait for local user approval/rejection, timeout, shutdown, or initiator disconnect.
        let mut disconnect_buf = [0u8; 1];
        let decision = tokio::select! {
            _ = shutdown_rx.changed() => None,
            _ = stream.read(&mut disconnect_buf) => None,
            res = tokio::time::timeout(LAN_CONFIRM_PAIR_TIMEOUT, decision_rx) => {
                match res {
                    Ok(Ok(d)) => Some(d),
                    _ => None,
                }
            }
        };

        // Always clean up pending entry if still present.
        {
            let mut guard = lock_unpoison(state);
            guard.pending_confirms.remove(&request_id);
        }

        let outcome = match decision {
            Some((true, done_tx)) => {
                let server_mac = hmac_sha256(&confirm_key, &[b"server-confirm", &transcript]);
                let shared_secret = derive_confirm_shared_secret(&dh, &transcript);
                let stored = StoredLanPeer {
                    node_id: hello.node_id.clone(),
                    hostname: hello.hostname.clone(),
                    os: hello.os.clone(),
                    last_ip: remote_addr.ip(),
                    control_port: hello.control_port,
                    data_port: hello.data_port,
                    pair_port: hello.pair_port,
                    shared_secret_hex: encode_hex(&shared_secret),
                    paired_at_unix_ms: unix_ms_now(),
                };
                let public_peer = stored.to_public();
                let persist_res = {
                    let mut guard = lock_unpoison(state);
                    let peer_id = stored.node_id.clone();
                    guard.paired.insert(peer_id.clone(), stored);
                    guard.mark_peer_reachable(&peer_id, None, Instant::now());
                    guard.persist_paired_locked()
                };

                match persist_res {
                    Ok(()) => {
                        info!(
                            peer = %public_peer.hostname,
                            node_id = %public_peer.node_id,
                            ip = %public_peer.last_ip,
                            "approved 1-click LAN pairing"
                        );
                        let confirm_msg = PairServerConfirm::Accepted {
                            mac_hex: encode_hex(&server_mac),
                        };
                        let send_res = tokio::time::timeout(
                            PAIR_HANDSHAKE_TIMEOUT,
                            write_pair_msg(&mut stream, &confirm_msg),
                        )
                        .await;
                        if let Some(ch) = done_tx {
                            match send_res {
                                Ok(Ok(())) => {
                                    let _ = ch.send(Ok(public_peer));
                                }
                                Ok(Err(err)) => {
                                    let _ = ch.send(Err(err));
                                }
                                Err(_) => {
                                    let _ = ch.send(Err(NetError::Timeout(
                                        "timed out sending pairing approval ACK".to_string(),
                                    )));
                                }
                            }
                        }
                        return Ok(());
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        if let Some(ch) = done_tx {
                            let _ = ch.send(Err(err));
                        }
                        PairServerConfirm::Rejected {
                            reason: format!("host failed to persist pairing: {msg}"),
                            attempts_remaining: 0,
                        }
                    }
                }
            }
            Some((false, _)) => PairServerConfirm::Rejected {
                reason: "pairing request rejected by user".to_string(),
                attempts_remaining: 0,
            },
            None => PairServerConfirm::Rejected {
                reason: "pairing request timed out waiting for confirmation".to_string(),
                attempts_remaining: 0,
            },
        };

        let _ = tokio::time::timeout(
            PAIR_HANDSHAKE_TIMEOUT,
            write_pair_msg(&mut stream, &outcome),
        )
        .await;
        return Ok(());
    }

    let outcome = {
        let mut guard = lock_unpoison(state);
        let now = Instant::now();
        match guard.active_code.as_mut() {
            None => PairServerConfirm::Rejected {
                reason: "pairing code is no longer active".to_string(),
                attempts_remaining: 0,
            },
            Some(active) if now > active.expires_at => {
                guard.active_code = None;
                PairServerConfirm::Rejected {
                    reason: "pairing code expired".to_string(),
                    attempts_remaining: 0,
                }
            }
            Some(active) if active.failed_attempts >= LAN_PAIRING_MAX_ATTEMPTS => {
                guard.active_code = None;
                PairServerConfirm::Rejected {
                    reason: "pairing code locked out".to_string(),
                    attempts_remaining: 0,
                }
            }
            Some(active) => {
                let pin_key = derive_pin_key(&dh, &active.code);
                let expected_client_mac = hmac_sha256(&pin_key, &[b"client-proof", &transcript]);
                if constant_time_eq_32(&got_client_mac, &expected_client_mac) {
                    let server_mac = hmac_sha256(&pin_key, &[b"server-proof", &transcript]);
                    let shared_secret = derive_shared_secret(&dh, &transcript, &active.code);
                    let stored = StoredLanPeer {
                        node_id: hello.node_id.clone(),
                        hostname: hello.hostname.clone(),
                        os: hello.os.clone(),
                        last_ip: remote_addr.ip(),
                        control_port: hello.control_port,
                        data_port: hello.data_port,
                        pair_port: hello.pair_port,
                        shared_secret_hex: encode_hex(&shared_secret),
                        paired_at_unix_ms: unix_ms_now(),
                    };
                    let peer_id = stored.node_id.clone();
                    guard.paired.insert(peer_id.clone(), stored);
                    guard.mark_peer_reachable(&peer_id, None, Instant::now());
                    // One-time successful pairing consumes the active PIN.
                    guard.active_code = None;
                    if let Err(err) = guard.persist_paired_locked() {
                        warn!(error = %err, "failed to persist lan_peers.json after pairing");
                    }
                    info!(
                        peer = %hello.hostname,
                        node_id = %hello.node_id,
                        ip = %remote_addr.ip(),
                        "accepted LAN pairing"
                    );
                    PairServerConfirm::Accepted {
                        mac_hex: encode_hex(&server_mac),
                    }
                } else {
                    active.failed_attempts = active.failed_attempts.saturating_add(1);
                    let remaining = LAN_PAIRING_MAX_ATTEMPTS.saturating_sub(active.failed_attempts);
                    if remaining == 0 {
                        guard.active_code = None;
                    }
                    PairServerConfirm::Rejected {
                        reason: if remaining == 0 {
                            "invalid pairing code; code locked out after 5 failed attempts"
                                .to_string()
                        } else {
                            "invalid pairing code".to_string()
                        },
                        attempts_remaining: remaining,
                    }
                }
            }
        }
    };

    let _ = tokio::time::timeout(
        PAIR_HANDSHAKE_TIMEOUT,
        write_pair_msg(&mut stream, &outcome),
    )
    .await;
    Ok(())
}

// ============================================================================
// Authenticated LAN Connection Prelude
// ============================================================================

#[derive(Debug, Serialize, Deserialize)]
struct LanAuthClientHello {
    v: u16,
    node_id: String,
    nonce_hex: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct LanAuthServerChallenge {
    v: u16,
    node_id: String,
    nonce_hex: String,
    mac_hex: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct LanAuthClientFinish {
    mac_hex: String,
}

async fn dial_and_authenticate_lan(
    local: &LocalNodeIdentity,
    peer: &StoredLanPeer,
    secret: &[u8; 32],
    target_ip: IpAddr,
    port: u16,
) -> Result<TcpStream> {
    let target_sock = SocketAddr::new(target_ip, port);
    let mut stream =
        tokio::time::timeout(LAN_DIAL_CONNECT_TIMEOUT, TcpStream::connect(target_sock))
            .await
            .map_err(|_| {
                NetError::Timeout(format!(
                    "LAN TCP connect to {target_sock} timed out after {}s",
                    LAN_DIAL_CONNECT_TIMEOUT.as_secs()
                ))
            })?
            .map_err(|err| {
                if err.kind() == std::io::ErrorKind::ConnectionRefused {
                    NetError::ConnectionRefused {
                        addr: target_ip.to_string(),
                        port,
                    }
                } else {
                    NetError::Io(err)
                }
            })?;
    stream.set_nodelay(true)?;

    let nonce_c: [u8; 32] = random_bytes()?;
    let hello = LanAuthClientHello {
        v: AUTH_PROTOCOL_VERSION,
        node_id: local.node_id.clone(),
        nonce_hex: encode_hex(&nonce_c),
    };

    tokio::time::timeout(AUTH_HANDSHAKE_TIMEOUT, write_auth_msg(&mut stream, &hello))
        .await
        .map_err(|_| NetError::Timeout("LAN auth hello write timed out".to_string()))??;

    let challenge: LanAuthServerChallenge =
        tokio::time::timeout(AUTH_HANDSHAKE_TIMEOUT, read_auth_msg(&mut stream))
            .await
            .map_err(|_| NetError::Timeout("LAN auth challenge read timed out".to_string()))??;

    if challenge.v != AUTH_PROTOCOL_VERSION {
        return Err(NetError::AuthFailed(format!(
            "unsupported LAN auth version {}",
            challenge.v
        )));
    }
    if challenge.node_id != peer.node_id {
        return Err(NetError::AuthFailed(format!(
            "remote LAN peer node_id mismatch: expected '{}', got '{}'",
            peer.node_id, challenge.node_id
        )));
    }
    let nonce_s = decode_hex_32(&challenge.nonce_hex)
        .ok_or_else(|| NetError::AuthFailed("invalid server auth nonce".to_string()))?;
    let got_server_mac = decode_hex_32(&challenge.mac_hex)
        .ok_or_else(|| NetError::AuthFailed("invalid server auth MAC".to_string()))?;

    let expected_server_mac = compute_auth_mac(
        secret,
        b"tailcable-lan-auth-v1:server",
        &challenge.node_id,
        &local.node_id,
        &nonce_c,
        &nonce_s,
    );
    if !constant_time_eq_32(&got_server_mac, &expected_server_mac) {
        return Err(NetError::AuthFailed(
            "remote LAN peer failed mutual HMAC verification".to_string(),
        ));
    }

    let client_mac = compute_auth_mac(
        secret,
        b"tailcable-lan-auth-v1:client",
        &local.node_id,
        &challenge.node_id,
        &nonce_c,
        &nonce_s,
    );
    let finish = LanAuthClientFinish {
        mac_hex: encode_hex(&client_mac),
    };
    tokio::time::timeout(AUTH_HANDSHAKE_TIMEOUT, write_auth_msg(&mut stream, &finish))
        .await
        .map_err(|_| NetError::Timeout("LAN auth finish write timed out".to_string()))??;

    Ok(stream)
}

async fn authenticate_inbound_stream(
    mut stream: TcpStream,
    remote_addr: SocketAddr,
    state: &Arc<Mutex<LanSharedState>>,
) -> Result<TcpStream> {
    stream.set_nodelay(true)?;

    let hello: LanAuthClientHello =
        tokio::time::timeout(AUTH_HANDSHAKE_TIMEOUT, read_auth_msg(&mut stream))
            .await
            .map_err(|_| NetError::Timeout("inbound LAN auth hello timed out".to_string()))??;

    if hello.v != AUTH_PROTOCOL_VERSION {
        return Err(NetError::AuthFailed(format!(
            "unsupported LAN auth version {}",
            hello.v
        )));
    }
    let nonce_c = decode_hex_32(&hello.nonce_hex)
        .ok_or_else(|| NetError::AuthFailed("invalid client auth nonce".to_string()))?;

    let (local_node_id, paired_peer) = {
        let guard = lock_unpoison(state);
        let Some(local) = &guard.local else {
            return Err(NetError::NotStarted);
        };
        let Some(peer) = guard.paired.get(&hello.node_id) else {
            return Err(NetError::AuthFailed(format!(
                "peer '{}' is not paired on LAN",
                hello.node_id
            )));
        };
        (local.node_id.clone(), peer.clone())
    };

    let secret = paired_peer.secret_bytes()?;
    let nonce_s: [u8; 32] = random_bytes()?;

    let server_mac = compute_auth_mac(
        &secret,
        b"tailcable-lan-auth-v1:server",
        &local_node_id,
        &paired_peer.node_id,
        &nonce_c,
        &nonce_s,
    );
    let challenge = LanAuthServerChallenge {
        v: AUTH_PROTOCOL_VERSION,
        node_id: local_node_id.clone(),
        nonce_hex: encode_hex(&nonce_s),
        mac_hex: encode_hex(&server_mac),
    };
    tokio::time::timeout(
        AUTH_HANDSHAKE_TIMEOUT,
        write_auth_msg(&mut stream, &challenge),
    )
    .await
    .map_err(|_| NetError::Timeout("inbound LAN auth challenge write timed out".to_string()))??;

    let finish: LanAuthClientFinish =
        tokio::time::timeout(AUTH_HANDSHAKE_TIMEOUT, read_auth_msg(&mut stream))
            .await
            .map_err(|_| {
                NetError::Timeout("inbound LAN auth finish read timed out".to_string())
            })??;

    let got_client_mac = decode_hex_32(&finish.mac_hex)
        .ok_or_else(|| NetError::AuthFailed("invalid client finish MAC".to_string()))?;
    let expected_client_mac = compute_auth_mac(
        &secret,
        b"tailcable-lan-auth-v1:client",
        &paired_peer.node_id,
        &local_node_id,
        &nonce_c,
        &nonce_s,
    );
    if !constant_time_eq_32(&got_client_mac, &expected_client_mac) {
        return Err(NetError::AuthFailed(format!(
            "peer '{}' failed HMAC verification",
            paired_peer.node_id
        )));
    }

    // Re-verify peer was not unpaired concurrently during handshake and record WhoIs identity.
    {
        let mut guard = lock_unpoison(state);
        if !guard.paired.contains_key(&paired_peer.node_id) {
            return Err(NetError::AuthFailed(
                "peer unpaired during auth".to_string(),
            ));
        }
        if let Some(entry) = guard.paired.get_mut(&paired_peer.node_id) {
            entry.last_ip = remote_addr.ip();
        }
        guard.mark_peer_reachable(&paired_peer.node_id, None, Instant::now());
        if guard.whois.len() >= MAX_WHOIS_ENTRIES {
            guard.whois.clear();
        }
        guard.whois.insert(
            remote_addr,
            PeerIdentity {
                node_id: paired_peer.node_id,
                hostname: paired_peer.hostname,
                user_login: "lan".to_string(),
                tags: vec!["lan:paired".to_string()],
                tailnet_ip: remote_addr.ip(),
            },
        );
    }

    Ok(stream)
}

// ============================================================================
// Paired-Peer Liveness Prober (UDP Beacon + Authenticated TCP Fallback)
// ============================================================================

struct PeerProbeTarget {
    local: LocalNodeIdentity,
    node_id: String,
    secret: [u8; 32],
    ip: IpAddr,
    fallback_ip: Option<IpAddr>,
    control_port: u16,
    pair_port: u16,
}

enum PortProbeOutcome {
    Reachable {
        port: u16,
        rtt_ms: f32,
    },
    /// Explicit OS TCP RST (`ErrorKind::ConnectionRefused`) proving no daemon is listening.
    Refused,
    FailedFast,
    TimedOut,
}

enum ProbeOutcome {
    Reachable {
        ip: IpAddr,
        port: u16,
        rtt_ms: f32,
    },
    /// Every configured port explicitly returned `ErrorKind::ConnectionRefused` (TCP RST).
    Refused,
    /// Timeout, proxy EOF, or authentication failure.
    Unreachable,
}

async fn run_liveness_probe_loop(
    state: Arc<Mutex<LanSharedState>>,
    probe_interval: Duration,
    probe_timeout: Duration,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let interval_dur = probe_interval.max(Duration::from_millis(25));
    let mut interval = tokio::time::interval(interval_dur);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = interval.tick() => {
                // `tokio::time::interval` fires immediately on the first tick, providing an
                // immediate startup probe before waiting `probe_interval` for subsequent cycles.
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    _ = probe_paired_peers_once(&state, probe_timeout) => {}
                }
            }
        }
    }
}

async fn probe_paired_peers_once(state: &Arc<Mutex<LanSharedState>>, probe_timeout: Duration) {
    let probe_started_at = Instant::now();
    let targets: Vec<PeerProbeTarget> = {
        let mut guard = lock_unpoison(state);
        let Some(local) = guard.local.clone() else {
            return;
        };
        guard.prune_stale_discovered(probe_started_at);

        let paired_snapshot: Vec<StoredLanPeer> = guard.paired.values().cloned().collect();

        let mut to_probe = Vec::new();
        for peer in paired_snapshot {
            if let Ok(secret) = peer.secret_bytes() {
                let disc = guard.discovered.get(&peer.node_id);
                let ip = disc.map(|d| d.lan_ip).unwrap_or(peer.last_ip);
                let fallback_ip = disc
                    .map(|d| d.lan_ip)
                    .filter(|&disc_ip| disc_ip != peer.last_ip)
                    .map(|_| peer.last_ip);
                let control_port = disc
                    .map(|d| d.control_port)
                    .filter(|&p| p > 0)
                    .unwrap_or(peer.control_port);
                let pair_port = disc
                    .map(|d| d.pair_port)
                    .filter(|&p| p > 0)
                    .unwrap_or(peer.pair_port);
                to_probe.push(PeerProbeTarget {
                    local: local.clone(),
                    node_id: peer.node_id,
                    secret,
                    ip,
                    fallback_ip,
                    control_port,
                    pair_port,
                });
            }
        }
        to_probe
    };

    if targets.is_empty() {
        return;
    }

    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_LIVENESS_PROBES));
    let mut set = tokio::task::JoinSet::new();

    for target in targets {
        let sem = Arc::clone(&sem);
        set.spawn(async move {
            let _permit = sem.acquire_owned().await.ok();
            let outcome = authenticated_probe_peer(&target, probe_timeout).await;
            (target.node_id, outcome)
        });
    }

    let mut results = Vec::new();
    while let Some(joined) = set.join_next().await {
        if let Ok(item) = joined {
            results.push(item);
        }
    }

    let finished_at = Instant::now();
    let mut guard = lock_unpoison(state);
    if guard.local.is_none() {
        return;
    }
    guard.prune_stale_discovered(finished_at);

    for (node_id, outcome) in results {
        if !guard.paired.contains_key(&node_id) {
            continue;
        }
        // Do not let an in-flight probe clobber a newer state update (e.g., fresh pairing,
        // successful dial, authenticated inbound connection, or goodbye beacon).
        if guard
            .probe_reachable
            .get(&node_id)
            .is_some_and(|existing| existing.last_checked > probe_started_at)
        {
            continue;
        }
        match outcome {
            ProbeOutcome::Reachable { ip, rtt_ms, .. } => {
                let is_valid_lan_or_loopback = match ip {
                    IpAddr::V4(v4) => v4.is_private() || v4.is_loopback(),
                    IpAddr::V6(v6) => v6.is_loopback(),
                };
                if is_valid_lan_or_loopback {
                    let changed = guard.paired.get_mut(&node_id).is_some_and(|peer| {
                        if peer.last_ip != ip {
                            peer.last_ip = ip;
                            true
                        } else {
                            false
                        }
                    });
                    if changed {
                        let _ = guard.persist_paired_locked();
                    }
                }
                guard.mark_peer_reachable(&node_id, Some(rtt_ms), finished_at);
            }
            ProbeOutcome::Refused => {
                // Explicit TCP RST on all ports proves no TailCable daemon is listening:
                // immediately evict any cached UDP beacon and mark offline (zero hysteresis).
                guard.discovered.remove(&node_id);
                guard.mark_peer_unreachable(&node_id, finished_at);
            }
            ProbeOutcome::Unreachable => {
                // If a fresh UDP beacon genuinely arrived AFTER this probe started, keep
                // reachable and reset consecutive timeout counter.
                let fresh_beacon_arrived = guard
                    .discovered
                    .get(&node_id)
                    .is_some_and(|d| d.last_seen > probe_started_at);
                if fresh_beacon_arrived {
                    guard.mark_peer_reachable(&node_id, None, finished_at);
                } else if let Some(prev) = guard.probe_reachable.get_mut(&node_id).filter(|p| {
                    p.reachable
                        && p.consecutive_timeouts + 1 < LAN_LIVENESS_MAX_CONSECUTIVE_TIMEOUTS
                }) {
                    // Single transient timeout on an already-online peer (e.g. Wi-Fi power-save
                    // or busy WebDAV transfer): absorb 1 miss before declaring offline.
                    prev.consecutive_timeouts += 1;
                    prev.last_checked = finished_at;
                } else {
                    guard.discovered.remove(&node_id);
                    guard.mark_peer_unreachable(&node_id, finished_at);
                }
            }
        }
    }
}

/// Probes a paired LAN peer at the application layer with HMAC-SHA256 challenge verification.
///
/// Unlike a bare `TcpStream::connect()`, requiring a valid HMAC-signed challenge from the
/// exact paired peer prevents false positives from:
/// - transparent TUN proxies (Clash/Surge/Mihomo/Sing-Box) that return immediate local SYN-ACKs
///   for unreachable IPs before closing or timing out,
/// - DHCP IP reuse on different Wi-Fi networks, and
/// - unrelated services listening on the same port.
async fn authenticated_probe_peer(
    target: &PeerProbeTarget,
    probe_timeout: Duration,
) -> ProbeOutcome {
    let primary = authenticated_probe_peer_at_ip(target, target.ip, probe_timeout).await;
    if matches!(primary, ProbeOutcome::Reachable { .. }) {
        return primary;
    }

    if let Some(fallback_ip) = target.fallback_ip {
        let secondary = authenticated_probe_peer_at_ip(target, fallback_ip, probe_timeout).await;
        if matches!(secondary, ProbeOutcome::Reachable { .. }) {
            return secondary;
        }
        return match (primary, secondary) {
            (ProbeOutcome::Refused, ProbeOutcome::Refused) => ProbeOutcome::Refused,
            _ => ProbeOutcome::Unreachable,
        };
    }

    primary
}

async fn authenticated_probe_peer_at_ip(
    target: &PeerProbeTarget,
    ip: IpAddr,
    probe_timeout: Duration,
) -> ProbeOutcome {
    let deadline = Instant::now() + probe_timeout;
    let mut attempted = 0usize;
    let mut refused = 0usize;

    if target.control_port > 0 {
        attempted += 1;
        match authenticated_probe_control_port(target, ip, probe_timeout).await {
            PortProbeOutcome::Reachable { port, rtt_ms } => {
                return ProbeOutcome::Reachable { ip, port, rtt_ms };
            }
            PortProbeOutcome::TimedOut => return ProbeOutcome::Unreachable,
            PortProbeOutcome::Refused => {
                refused += 1;
            }
            PortProbeOutcome::FailedFast => {
                // Fast non-refusal failure (e.g. proxy EOF or mismatch): fall back to pair_port.
            }
        }
    }

    if target.pair_port > 0 && target.pair_port != target.control_port {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            attempted += 1;
            match authenticated_probe_pair_port(target, ip, remaining).await {
                PortProbeOutcome::Reachable { port, rtt_ms } => {
                    return ProbeOutcome::Reachable { ip, port, rtt_ms };
                }
                PortProbeOutcome::Refused => {
                    refused += 1;
                }
                PortProbeOutcome::FailedFast | PortProbeOutcome::TimedOut => {}
            }
        }
    }

    if attempted > 0 && refused == attempted {
        ProbeOutcome::Refused
    } else {
        ProbeOutcome::Unreachable
    }
}

async fn authenticated_probe_control_port(
    target: &PeerProbeTarget,
    ip: IpAddr,
    timeout: Duration,
) -> PortProbeOutcome {
    let t0 = Instant::now();
    let deadline = t0 + timeout;
    let addr = SocketAddr::new(ip, target.control_port);

    let mut stream = match tokio::time::timeout(timeout, TcpStream::connect(addr)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::ConnectionRefused => {
            return PortProbeOutcome::Refused;
        }
        Ok(Err(_)) => return PortProbeOutcome::FailedFast,
        Err(_) => return PortProbeOutcome::TimedOut,
    };
    let _ = stream.set_nodelay(true);

    let Ok(nonce_c) = random_bytes::<32>() else {
        return PortProbeOutcome::FailedFast;
    };
    let hello = LanAuthClientHello {
        v: AUTH_PROTOCOL_VERSION,
        node_id: target.local.node_id.clone(),
        nonce_hex: encode_hex(&nonce_c),
    };

    let rem_write = deadline.saturating_duration_since(Instant::now());
    if rem_write.is_zero() {
        return PortProbeOutcome::TimedOut;
    }
    match tokio::time::timeout(rem_write, write_auth_msg(&mut stream, &hello)).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => return PortProbeOutcome::FailedFast,
        Err(_) => return PortProbeOutcome::TimedOut,
    }

    let rem_read = deadline.saturating_duration_since(Instant::now());
    if rem_read.is_zero() {
        return PortProbeOutcome::TimedOut;
    }
    let challenge: LanAuthServerChallenge =
        match tokio::time::timeout(rem_read, read_auth_msg(&mut stream)).await {
            Ok(Ok(c)) => c,
            Ok(Err(_)) => return PortProbeOutcome::FailedFast,
            Err(_) => return PortProbeOutcome::TimedOut,
        };

    if challenge.v != AUTH_PROTOCOL_VERSION || challenge.node_id != target.node_id {
        return PortProbeOutcome::FailedFast;
    }
    let Some(nonce_s) = decode_hex_32(&challenge.nonce_hex) else {
        return PortProbeOutcome::FailedFast;
    };
    let Some(got_mac) = decode_hex_32(&challenge.mac_hex) else {
        return PortProbeOutcome::FailedFast;
    };
    let expected_mac = compute_auth_mac(
        &target.secret,
        b"tailcable-lan-auth-v1:server",
        &target.node_id,
        &target.local.node_id,
        &nonce_c,
        &nonce_s,
    );
    if constant_time_eq_32(&got_mac, &expected_mac) {
        // Closing here without LanAuthClientFinish leaves ControlServer untouched.
        PortProbeOutcome::Reachable {
            port: target.control_port,
            rtt_ms: t0.elapsed().as_secs_f32() * 1000.0,
        }
    } else {
        PortProbeOutcome::FailedFast
    }
}

async fn authenticated_probe_pair_port(
    target: &PeerProbeTarget,
    ip: IpAddr,
    timeout: Duration,
) -> PortProbeOutcome {
    let t0 = Instant::now();
    let deadline = t0 + timeout;
    let addr = SocketAddr::new(ip, target.pair_port);

    let mut stream = match tokio::time::timeout(timeout, TcpStream::connect(addr)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::ConnectionRefused => {
            return PortProbeOutcome::Refused;
        }
        Ok(Err(_)) => return PortProbeOutcome::FailedFast,
        Err(_) => return PortProbeOutcome::TimedOut,
    };
    let _ = stream.set_nodelay(true);

    let Ok(nonce_c) = random_bytes::<32>() else {
        return PortProbeOutcome::FailedFast;
    };
    let hello = PairClientHello {
        version: PAIR_PROTOCOL_VERSION,
        mode: PairRequestMode::Ping,
        node_id: target.local.node_id.clone(),
        hostname: target.local.hostname.clone(),
        os: target.local.os.clone(),
        control_port: 0,
        data_port: 0,
        pair_port: 0,
        eph_pub_hex: encode_hex(&[0u8; 32]),
        nonce_hex: encode_hex(&nonce_c),
    };

    let rem_write = deadline.saturating_duration_since(Instant::now());
    if rem_write.is_zero() {
        return PortProbeOutcome::TimedOut;
    }
    match tokio::time::timeout(rem_write, write_pair_msg(&mut stream, &hello)).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => return PortProbeOutcome::FailedFast,
        Err(_) => return PortProbeOutcome::TimedOut,
    }

    let rem_read = deadline.saturating_duration_since(Instant::now());
    if rem_read.is_zero() {
        return PortProbeOutcome::TimedOut;
    }
    let reply: PairServerChallenge =
        match tokio::time::timeout(rem_read, read_pair_msg(&mut stream)).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => return PortProbeOutcome::FailedFast,
            Err(_) => return PortProbeOutcome::TimedOut,
        };

    let PairServerChallenge::Challenge(body) = reply else {
        return PortProbeOutcome::FailedFast;
    };
    if body.version != PAIR_PROTOCOL_VERSION || body.node_id != target.node_id {
        return PortProbeOutcome::FailedFast;
    }
    let Some(nonce_s) = decode_hex_32(&body.nonce_hex) else {
        return PortProbeOutcome::FailedFast;
    };
    let Some(got_mac) = decode_hex_32(&body.eph_pub_hex) else {
        return PortProbeOutcome::FailedFast;
    };
    let expected_mac = compute_auth_mac(
        &target.secret,
        b"tailcable-lan-ping-v1:server",
        &target.node_id,
        &target.local.node_id,
        &nonce_c,
        &nonce_s,
    );
    if constant_time_eq_32(&got_mac, &expected_mac) {
        PortProbeOutcome::Reachable {
            port: target.pair_port,
            rtt_ms: t0.elapsed().as_secs_f32() * 1000.0,
        }
    } else {
        PortProbeOutcome::FailedFast
    }
}

// ============================================================================
// UDP Multicast + Broadcast LAN Auto-Discovery
// ============================================================================

const fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Debug, Serialize, Deserialize)]
struct LanBeacon {
    magic: String,
    node_id: String,
    hostname: String,
    os: String,
    control_port: u16,
    data_port: u16,
    pair_port: u16,
    #[serde(default, skip_serializing_if = "is_false")]
    goodbye: bool,
}

async fn send_lan_goodbye_beacon(
    local: &LocalNodeIdentity,
    cfg: &LanConfig,
    actual_pair_port: u16,
    known_peer_ips: &[Ipv4Addr],
) {
    let beacon = LanBeacon {
        magic: LAN_BEACON_MAGIC.to_string(),
        node_id: local.node_id.clone(),
        hostname: local.hostname.clone(),
        os: local.os.clone(),
        control_port: cfg.control_port,
        data_port: cfg.data_port,
        pair_port: actual_pair_port,
        goodbye: true,
    };
    let Ok(bytes) = serde_json::to_vec(&beacon) else {
        return;
    };

    let Ok(sock) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) else {
        return;
    };
    let _ = sock.set_broadcast(true);
    let _ = sock.set_multicast_loop_v4(true);
    if sock
        .bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)).into())
        .is_err()
    {
        return;
    }
    if sock.set_nonblocking(true).is_err() {
        return;
    }
    let std_udp: std::net::UdpSocket = sock.into();
    let Ok(udp) = UdpSocket::from_std(std_udp) else {
        return;
    };

    let mcast_target = SocketAddr::from((LAN_MULTICAST_ADDR, cfg.discovery_port));
    let bcast_target = SocketAddr::from((Ipv4Addr::BROADCAST, cfg.discovery_port));
    let subnet_bcasts = detect_local_lan_broadcast_addrs();
    // Send two rapid bursts (~2ms apart, < 5ms total) to guard Wi-Fi/LAN against single UDP drop.
    for burst in 0..2 {
        let _ = udp.send_to(&bytes, mcast_target).await;
        let _ = udp.send_to(&bytes, bcast_target).await;
        for &bcast in &subnet_bcasts {
            let _ = udp
                .send_to(&bytes, SocketAddr::from((bcast, cfg.discovery_port)))
                .await;
        }
        for &peer_ip in known_peer_ips {
            let _ = udp
                .send_to(&bytes, SocketAddr::from((peer_ip, cfg.discovery_port)))
                .await;
        }
        if burst == 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}

fn create_discovery_socket(port: u16) -> std::io::Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = sock.set_reuse_address(true);
    #[cfg(all(unix, not(target_os = "solaris"), not(target_os = "illumos")))]
    {
        let _ = sock.set_reuse_port(true);
    }
    let _ = sock.set_broadcast(true);
    sock.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    if let Err(err) = sock.join_multicast_v4(&LAN_MULTICAST_ADDR, &Ipv4Addr::UNSPECIFIED) {
        debug!(error = %err, "LAN discovery multicast join skipped (broadcast fallback active)");
    }
    let _ = sock.set_multicast_loop_v4(true);
    sock.set_nonblocking(true)?;
    let std_udp: std::net::UdpSocket = sock.into();
    UdpSocket::from_std(std_udp)
}

async fn run_discovery_loop(
    socket: UdpSocket,
    state: Arc<Mutex<LanSharedState>>,
    local: LocalNodeIdentity,
    cfg: LanConfig,
    actual_pair_port: u16,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let beacon = LanBeacon {
        magic: LAN_BEACON_MAGIC.to_string(),
        node_id: local.node_id.clone(),
        hostname: local.hostname.clone(),
        os: local.os.clone(),
        control_port: cfg.control_port,
        data_port: cfg.data_port,
        pair_port: actual_pair_port,
        goodbye: false,
    };
    let Ok(beacon_bytes) = serde_json::to_vec(&beacon) else {
        return;
    };

    let mcast_target = SocketAddr::from((LAN_MULTICAST_ADDR, cfg.discovery_port));
    let bcast_target = SocketAddr::from((Ipv4Addr::BROADCAST, cfg.discovery_port));

    let mut interval = tokio::time::interval(LAN_DISCOVERY_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut recv_buf = [0u8; 2048];

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            _ = interval.tick() => {
                let _ = socket.send_to(&beacon_bytes, mcast_target).await;
                let _ = socket.send_to(&beacon_bytes, bcast_target).await;
                for bcast in detect_local_lan_broadcast_addrs() {
                    let _ = socket
                        .send_to(&beacon_bytes, SocketAddr::from((bcast, cfg.discovery_port)))
                        .await;
                }
                let paired_v4_ips: Vec<Ipv4Addr> = {
                    let mut guard = lock_unpoison(&state);
                    guard.prune_stale_discovered(Instant::now());
                    let mut ips = Vec::new();
                    for peer in guard.paired.values() {
                        if let IpAddr::V4(v4) = peer.last_ip {
                            if !v4.is_unspecified() && !ips.contains(&v4) {
                                ips.push(v4);
                            }
                        }
                    }
                    ips
                };
                for ip in paired_v4_ips {
                    let _ = socket
                        .send_to(&beacon_bytes, SocketAddr::from((ip, cfg.discovery_port)))
                        .await;
                }
            }
            recv_res = socket.recv_from(&mut recv_buf) => {
                match recv_res {
                    Ok((len, src_addr)) => {
                        if let Ok(peer_beacon) =
                            serde_json::from_slice::<LanBeacon>(&recv_buf[..len])
                        {
                            let mut guard = lock_unpoison(&state);
                            guard.ingest_beacon(
                                peer_beacon,
                                src_addr.ip(),
                                &local.node_id,
                                Instant::now(),
                            );
                        }
                    }
                    Err(err) => {
                        debug!(error = %err, "LAN discovery recv error");
                    }
                }
            }
        }
    }
}

// ============================================================================
// Framing, Crypto, Storage & Interface Helpers
// ============================================================================

async fn write_pair_msg<T: Serialize>(stream: &mut TcpStream, msg: &T) -> Result<()> {
    let payload = serde_json::to_vec(msg)
        .map_err(|err| NetError::Backend(format!("serialize pair msg: {err}")))?;
    if payload.len() > MAX_PAIR_FRAME_LEN {
        return Err(NetError::Backend(
            "pair frame exceeds max length".to_string(),
        ));
    }
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&payload);
    stream.write_all(&frame).await?;
    stream.flush().await?;
    Ok(())
}

async fn read_pair_msg<T: for<'de> Deserialize<'de>>(stream: &mut TcpStream) -> Result<T> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_PAIR_FRAME_LEN {
        return Err(NetError::PairingFailed(format!(
            "invalid pairing frame length {len}"
        )));
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).await?;
    serde_json::from_slice(&payload)
        .map_err(|err| NetError::PairingFailed(format!("malformed pairing frame: {err}")))
}

async fn write_auth_msg<T: Serialize>(stream: &mut TcpStream, msg: &T) -> Result<()> {
    let payload = serde_json::to_vec(msg)
        .map_err(|err| NetError::Backend(format!("serialize auth msg: {err}")))?;
    if payload.len() > MAX_AUTH_FRAME_LEN {
        return Err(NetError::Backend(
            "auth frame exceeds max length".to_string(),
        ));
    }
    let mut frame = Vec::with_capacity(2 + payload.len());
    frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    frame.extend_from_slice(&payload);
    stream.write_all(&frame).await?;
    stream.flush().await?;
    Ok(())
}

async fn read_auth_msg<T: for<'de> Deserialize<'de>>(stream: &mut TcpStream) -> Result<T> {
    let mut len_buf = [0u8; 2];
    stream.read_exact(&mut len_buf).await?;
    let len = u16::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_AUTH_FRAME_LEN {
        return Err(NetError::AuthFailed(format!(
            "invalid LAN auth frame length {len}"
        )));
    }
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).await?;
    serde_json::from_slice(&payload)
        .map_err(|err| NetError::AuthFailed(format!("malformed LAN auth frame: {err}")))
}

fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac =
        HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts arbitrary key length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

fn constant_time_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    bool::from(a.ct_eq(b))
}

fn x25519_shared_secret(sk: StaticSecret, their_pub: [u8; 32]) -> Result<[u8; 32]> {
    if their_pub.iter().all(|&b| b == 0) {
        return Err(NetError::PairingFailed(
            "rejected all-zero X25519 public key".to_string(),
        ));
    }
    let shared = sk.diffie_hellman(&PublicKey::from(their_pub));
    if !shared.was_contributory() {
        return Err(NetError::PairingFailed(
            "rejected non-contributory X25519 shared secret".to_string(),
        ));
    }
    Ok(*shared.as_bytes())
}

fn build_pair_transcript(
    pk_c: &[u8; 32],
    pk_s: &[u8; 32],
    nonce_c: &[u8; 32],
    nonce_s: &[u8; 32],
    client_node_id: &str,
    server_node_id: &str,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + 128 + 8 + client_node_id.len() + server_node_id.len());
    out.extend_from_slice(b"tailcable-lan-pair-v1");
    out.extend_from_slice(pk_c);
    out.extend_from_slice(pk_s);
    out.extend_from_slice(nonce_c);
    out.extend_from_slice(nonce_s);
    out.extend_from_slice(&(client_node_id.len() as u32).to_be_bytes());
    out.extend_from_slice(client_node_id.as_bytes());
    out.extend_from_slice(&(server_node_id.len() as u32).to_be_bytes());
    out.extend_from_slice(server_node_id.as_bytes());
    out
}

fn derive_pin_key(dh: &[u8; 32], pin: &str) -> [u8; 32] {
    hmac_sha256(dh, &[b"tailcable-lan-pin-key-v1", pin.as_bytes()])
}

fn derive_shared_secret(dh: &[u8; 32], transcript: &[u8], pin: &str) -> [u8; 32] {
    hmac_sha256(
        dh,
        &[
            b"tailcable-lan-shared-secret-v1",
            transcript,
            pin.as_bytes(),
        ],
    )
}

fn derive_confirm_key(dh: &[u8; 32], transcript: &[u8]) -> [u8; 32] {
    hmac_sha256(dh, &[b"tailcable-lan-confirm-key-v1", transcript])
}

fn derive_confirm_shared_secret(dh: &[u8; 32], transcript: &[u8]) -> [u8; 32] {
    hmac_sha256(dh, &[b"tailcable-lan-confirm-secret-v1", transcript])
}

/// Derives a deterministic 6-digit visual Short Authentication String (SAS) from the
/// X25519 shared secret and full pairing transcript (identical on both computers).
fn derive_sas_code(dh: &[u8; 32], transcript: &[u8]) -> String {
    let digest = hmac_sha256(dh, &[b"tailcable-lan-sas-v1", transcript]);
    let val = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    format!("{:06}", val % 1_000_000)
}

fn compute_auth_mac(
    shared_secret: &[u8; 32],
    label: &[u8],
    signer_node_id: &str,
    peer_node_id: &str,
    nonce_c: &[u8; 32],
    nonce_s: &[u8; 32],
) -> [u8; 32] {
    hmac_sha256(
        shared_secret,
        &[
            label,
            &(signer_node_id.len() as u32).to_be_bytes(),
            signer_node_id.as_bytes(),
            &(peer_node_id.len() as u32).to_be_bytes(),
            peer_node_id.as_bytes(),
            nonce_c,
            nonce_s,
        ],
    )
}

fn normalize_pin(code: &str) -> Result<String> {
    let digits: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if digits.len() != 6 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(NetError::InvalidConfig(
            "pairing code must be exactly 6 digits".to_string(),
        ));
    }
    Ok(digits)
}

fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf)
        .map_err(|err| NetError::Backend(format!("OS CSPRNG unavailable: {err}")))?;
    Ok(buf)
}

fn generate_6_digit_code() -> Result<String> {
    // Rejection sampling avoids modulo bias across 000000..=999999.
    const LIMIT: u32 = 4_294_000_000;
    loop {
        let raw = u32::from_be_bytes(random_bytes::<4>()?);
        if raw < LIMIT {
            return Ok(format!("{:06}", raw % 1_000_000));
        }
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn lock_unpoison<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn load_or_create_node_id(state_dir: &Path) -> Result<String> {
    let path = state_dir.join("lan_identity.json");
    if path.exists() {
        let raw = fs::read_to_string(&path)?;
        if let Ok(stored) = serde_json::from_str::<StoredLanIdentity>(&raw) {
            if !stored.node_id.trim().is_empty() {
                return Ok(stored.node_id);
            }
        }
    }
    let id = format!("lan-{}", encode_hex(&random_bytes::<8>()?));
    let payload = serde_json::to_vec_pretty(&StoredLanIdentity {
        node_id: id.clone(),
    })
    .map_err(|err| NetError::Backend(format!("serialize lan_identity.json: {err}")))?;
    write_atomic_secret_file(&path, &payload)?;
    Ok(id)
}

fn load_paired_peers(state_dir: &Path) -> Result<HashMap<String, StoredLanPeer>> {
    let path = state_dir.join("lan_peers.json");
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let raw = fs::read_to_string(&path)?;
    let list: Vec<StoredLanPeer> = serde_json::from_str(&raw)
        .map_err(|err| NetError::Backend(format!("parse lan_peers.json: {err}")))?;
    let mut map = HashMap::with_capacity(list.len());
    for peer in list {
        map.insert(peer.node_id.clone(), peer);
    }
    Ok(map)
}

fn write_atomic_secret_file(path: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let suffix = encode_hex(&random_bytes::<6>()?);
    let tmp_name = format!(
        ".{}.tmp.{}.{suffix}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("lan.json"),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);

    let write_res = (|| -> std::io::Result<()> {
        use std::io::Write as _;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    if let Err(err) = replace_file_from_temp(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

fn replace_file_from_temp(tmp_path: &Path, dest_path: &Path) -> std::io::Result<()> {
    match fs::rename(tmp_path, dest_path) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied
            ) && dest_path.exists() =>
        {
            if let Ok(meta) = fs::metadata(dest_path) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(dest_path, perms);
                }
            }
            fs::remove_file(dest_path)?;
            fs::rename(tmp_path, dest_path)
        }
        Err(err) => Err(err),
    }
}

/// Filters RFC 2544 benchmark / proxy TUN fake-IP space (`198.18.0.0/15`).
#[cfg(test)]
fn is_proxy_fake_ip(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 198 && (octets[1] == 18 || octets[1] == 19)
}

/// Identifies virtual, tunnel, VPN, proxy, container, and hypervisor network interfaces
/// so physical Wi-Fi / Ethernet LAN NICs are strongly preferred over virtual adapters
/// (such as macOS `feth965`/`bridge100`/`utun*` or Windows Clash/Sing-Box/WSL/VMware NICs).
fn is_virtual_or_tunnel_interface(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if lower == "lo" || lower == "lo0" {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "utun", "tun", "tap", "wg", "feth", "bridge", "vmenet", "awdl", "llw", "anpi", "ap1",
        "docker", "br-", "veth", "virbr", "podman", "cni", "flannel", "vboxnet", "vmnet",
    ];
    if PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    const SUBSTRINGS: &[&str] = &[
        "tailscale",
        "vethernet",
        "wsl",
        "hyper-v",
        "vmware",
        "virtualbox",
        "clash",
        "mihomo",
        "sing-box",
        "singbox",
        "wintun",
        "wireguard",
        "zerotier",
        "hamachi",
        "radmin",
        "loopback",
        "nekoray",
        "surge",
        "loon",
        "v2ray",
        "utun",
        "feth",
        "vmenet",
        "bridge",
        "docker",
        "vboxnet",
        "vmnet",
    ];
    SUBSTRINGS.iter().any(|s| lower.contains(s))
}

fn lan_subnet_rank(ip: Ipv4Addr) -> u8 {
    let [a, b, c, _] = ip.octets();
    if a == 192 && b == 168 {
        // Deprioritize VirtualBox host-only (192.168.56.x) & macOS vmnet (192.168.64.x)
        // below normal home/office 192.168.x.x LAN subnets.
        if c == 56 || c == 64 {
            1
        } else {
            0
        }
    } else if a == 172 && (16..=31).contains(&b) {
        2
    } else {
        // 10.0.0.0/8
        3
    }
}

/// Strictly filters candidates to RFC 1918 private IPv4 addresses, prefers non-virtual
/// physical NICs over virtual/tunnel adapters, and ranks by subnet preference
/// (`192.168.x.x` > `172.16.0.0/12` > `10.0.0.0/8`).
fn rank_and_filter_lan_ipv4s(candidates: &[(String, Ipv4Addr)]) -> Vec<IpAddr> {
    let mut physical = Vec::new();
    let mut virtual_only = Vec::new();

    for (name, v4) in candidates {
        // Hard-reject non-RFC1918 IPv4s (eliminates 28.0.0.1, public IPs, 198.18.0.0/15,
        // 100.64.0.0/10 Tailscale CGNAT, 169.254.0.0/16 link-local, loopback, multicast).
        if !v4.is_private() {
            continue;
        }
        if is_virtual_or_tunnel_interface(name) {
            virtual_only.push(*v4);
        } else {
            physical.push(*v4);
        }
    }

    let mut chosen = if !physical.is_empty() {
        physical
    } else {
        virtual_only
    };
    chosen.sort_by_key(|ip| (lan_subnet_rank(*ip), ip.octets()));
    chosen.dedup();

    if chosen.is_empty() {
        vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]
    } else {
        chosen.into_iter().map(IpAddr::V4).collect()
    }
}

fn detect_local_lan_ips(bind_ip: IpAddr) -> Vec<IpAddr> {
    if !bind_ip.is_unspecified() {
        return vec![bind_ip];
    }

    let mut candidates = Vec::new();
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if iface.is_loopback() {
                continue;
            }
            if let IpAddr::V4(v4) = iface.ip() {
                candidates.push((iface.name, v4));
            }
        }
    }

    rank_and_filter_lan_ipv4s(&candidates)
}

/// Returns subnet-directed IPv4 broadcast addresses (e.g. `192.168.32.255`) for active
/// non-virtual RFC 1918 LAN interfaces so UDP discovery & goodbye packets reach the real
/// Wi-Fi/Ethernet subnet even when a TUN proxy captures the default `0.0.0.0/0` route.
fn detect_local_lan_broadcast_addrs() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return out;
    };
    for iface in ifaces {
        if iface.is_loopback() || is_virtual_or_tunnel_interface(&iface.name) {
            continue;
        }
        if let if_addrs::IfAddr::V4(v4_addr) = iface.addr {
            let ip = v4_addr.ip;
            if !ip.is_private() {
                continue;
            }
            let bcast = v4_addr.broadcast.unwrap_or_else(|| {
                let ip_u32 = u32::from(ip);
                let mask_u32 = u32::from(v4_addr.netmask);
                Ipv4Addr::from((ip_u32 & mask_u32) | !mask_u32)
            });
            if bcast.is_unspecified() || bcast.is_broadcast() || bcast.is_loopback() {
                continue;
            }
            if !out.contains(&bcast) {
                out.push(bcast);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn temp_state_dir(tag: &str) -> PathBuf {
        let suffix = encode_hex(&random_bytes::<6>().expect("csprng"));
        std::env::temp_dir().join(format!("tailcable-lan-{tag}-{suffix}"))
    }

    #[tokio::test]
    async fn lan_pairing_lockout_x25519_auth_whois_and_unpair() {
        let dir_a = temp_state_dir("node-a");
        let dir_b = temp_state_dir("node-b");

        let lan_cfg = LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: 32410,
            data_port: 32400,
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
        };

        let node_a = LanTransport::new(lan_cfg.clone());
        let node_b = LanTransport::new(lan_cfg);

        let info_a = node_a
            .start(MeshConfig::new("host-a", &dir_a))
            .await
            .expect("start A");
        let info_b = node_b
            .start(MeshConfig::new("client-b", &dir_b))
            .await
            .expect("start B");

        assert!(info_a.online);
        assert!(info_b.online);
        assert_ne!(info_a.node_id, info_b.node_id);

        let pair_addr_a = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), node_a.pair_port());

        // 1. Generate 6-digit PIN on Node A; verify wrong PINs lock out after 5 attempts!
        let code1 = node_a.generate_pairing_code().expect("gen code 1");
        assert_eq!(code1.code.len(), 6);
        let wrong_pin = if code1.code == "000000" {
            "111111"
        } else {
            "000000"
        };

        for attempt in 1..=LAN_PAIRING_MAX_ATTEMPTS {
            let err = node_b
                .pair_with_peer(pair_addr_a, wrong_pin)
                .await
                .expect_err("wrong PIN must fail");
            assert!(
                matches!(err, NetError::PairingFailed(_)),
                "attempt {attempt} expected PairingFailed, got {err:?}"
            );
        }

        // 6th attempt with the PREVIOUSLY CORRECT PIN must STILL fail because code1 is locked out!
        let locked_err = node_b
            .pair_with_peer(pair_addr_a, &code1.code)
            .await
            .expect_err("locked-out code must reject even correct PIN");
        assert!(matches!(locked_err, NetError::PairingFailed(_)));

        // 2. Generate a fresh PIN and complete X25519 + HMAC-SHA256 pairing (allowing spaced PIN input).
        let code2 = node_a.generate_pairing_code().expect("gen code 2");
        let spaced = format!("{} {}", &code2.code[..3], &code2.code[3..]);
        let paired = node_b
            .pair_with_peer(pair_addr_a, &spaced)
            .await
            .expect("valid PIN must pair cleanly");
        assert_eq!(paired.node_id, info_a.node_id);
        assert_eq!(paired.hostname, "host-a");

        // Verify lan_peers.json persisted on BOTH sides with 0o600 permissions on Unix.
        let peers_a_file = dir_a.join("lan_peers.json");
        let peers_b_file = dir_b.join("lan_peers.json");
        assert!(peers_a_file.exists());
        assert!(peers_b_file.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&peers_a_file)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        // 3. Peer discovery list & MeshTransport::peers show LinkPath::LanDirect.
        let peers_b = node_b.peers().await.expect("peers B");
        assert_eq!(peers_b.len(), 1);
        assert_eq!(peers_b[0].hostname, "host-a");
        assert!(peers_b[0]
            .link_path
            .as_ref()
            .is_some_and(LinkPath::is_lan_direct));
        assert_eq!(peers_b[0].tags, vec!["lan:paired"]);

        // 4. Node A listens on an ephemeral port; Node B dials, exchanges raw bytes, and Node A verifies whois().
        let listener = node_a.listen(0).await.expect("listen A");
        let port = listener.local_port();

        // Unauthenticated raw TCP socket must be rejected without surfacing on accept()!
        let mut rogue = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port)))
            .await
            .expect("rogue connect");
        let _ = rogue.write_all(b"\x00\x05hello").await;
        let _ = rogue.shutdown().await;

        let accept_task = tokio::spawn(async move {
            let (mut stream, remote_addr) = listener.accept().await.expect("accept B");
            let mut buf = [0u8; 12];
            stream.read_exact(&mut buf).await.expect("server read");
            stream.write_all(b"lan-ok").await.expect("server write");
            stream.flush().await.expect("flush");
            (remote_addr, buf)
        });

        let mut client_stream = node_b.dial("host-a", port).await.expect("dial A");
        client_stream
            .write_all(b"fastboot-lan")
            .await
            .expect("client write");
        client_stream.flush().await.expect("flush");
        let mut reply = [0u8; 6];
        client_stream
            .read_exact(&mut reply)
            .await
            .expect("client read");
        assert_eq!(&reply, b"lan-ok");

        let (remote_addr, received) = accept_task.await.expect("join");
        assert_eq!(&received, b"fastboot-lan");

        let whois = node_a.whois(remote_addr).await.expect("whois B");
        assert_eq!(whois.node_id, info_b.node_id);
        assert_eq!(whois.hostname, "client-b");
        assert_eq!(whois.user_login, "lan");
        assert_eq!(whois.tags, vec!["lan:paired"]);

        // 5. Unpairing Node B on Node A immediately revokes future access & whois!
        assert!(node_a.unpair(&info_b.node_id).expect("unpair B"));
        assert!(node_a.whois(remote_addr).await.is_err());

        let listener2 = node_a.listen(0).await.expect("listen2");
        let port2 = listener2.local_port();
        let mut rejected_stream = node_b.dial("host-a", port2).await;
        // Either dial fails during challenge/finish OR server drops it cleanly without accepting.
        if let Ok(ref mut s) = rejected_stream {
            let mut tmp = [0u8; 4];
            let read_res = s.read(&mut tmp).await;
            assert!(
                matches!(read_res, Ok(0) | Err(_)),
                "unpaired peer stream must be closed by host"
            );
        }

        node_b.shutdown().await.expect("shutdown B");
        node_a.shutdown().await.expect("shutdown A");
        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[tokio::test]
    async fn lan_resolve_pair_target_supports_socket_ip_and_discovered_hostname() {
        let dir = temp_state_dir("resolve");
        let lan = LanTransport::new(LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
            ..LanConfig::default()
        });
        lan.start(MeshConfig::new("macbook", &dir))
            .await
            .expect("start");

        lan.record_discovered_for_test(LanDiscoveredPeer {
            node_id: "lan-peer-1".into(),
            hostname: "win11-bench".into(),
            os: "windows".into(),
            lan_ip: IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42)),
            control_port: 32410,
            data_port: 32400,
            pair_port: 32412,
            paired: false,
            last_seen_ms: unix_ms_now(),
        });

        assert_eq!(
            lan.resolve_pair_target("192.168.1.42:32455")
                .expect("socket addr"),
            SocketAddr::from(([192, 168, 1, 42], 32455))
        );
        assert_eq!(
            lan.resolve_pair_target("192.168.1.42").expect("ip"),
            SocketAddr::from(([192, 168, 1, 42], 32412))
        );
        assert_eq!(
            lan.resolve_pair_target("WIN11-BENCH.local")
                .expect("hostname"),
            SocketAddr::from(([192, 168, 1, 42], 32412))
        );

        lan.shutdown().await.expect("shutdown");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn lan_one_click_confirm_pairing_approve_and_reject() {
        let dir_a = temp_state_dir("confirm-a");
        let dir_b = temp_state_dir("confirm-b");

        let lan_cfg = LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: 32410,
            data_port: 32400,
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
        };

        let node_a = Arc::new(LanTransport::new(lan_cfg.clone()));
        let node_b = Arc::new(LanTransport::new(lan_cfg));

        let info_a = node_a
            .start(MeshConfig::new("macbook-air", &dir_a))
            .await
            .expect("start A");
        let info_b = node_b
            .start(MeshConfig::new("win11-rig", &dir_b))
            .await
            .expect("start B");

        let pair_addr_b = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), node_b.pair_port());

        // 1. Rejection flow: A requests 1-click pairing -> B sees pending request -> B rejects -> A fails cleanly.
        let a_reject_task = {
            let a = Arc::clone(&node_a);
            tokio::spawn(async move {
                a.request_pair_with_timeout(pair_addr_b, Duration::from_secs(10))
                    .await
            })
        };

        let pending_req = loop {
            let list = node_b.pending_pair_requests();
            if let Some(req) = list.into_iter().next() {
                break req;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!(pending_req.hostname, "macbook-air");
        assert_eq!(pending_req.confirm_code.len(), 6);

        // Verify A's outgoing visual SAS code matches B's incoming confirm_code!
        if let Some(out) = node_a.active_outgoing_pair() {
            assert_eq!(out.confirm_code, pending_req.confirm_code);
        }

        assert!(node_b
            .reject_pair(&pending_req.request_id)
            .expect("reject pair"));
        let reject_res = a_reject_task.await.expect("join reject task");
        assert!(matches!(reject_res, Err(NetError::PairingFailed(_))));
        assert!(node_a.list_paired().is_empty());
        assert!(node_b.list_paired().is_empty());

        // 2. Approval flow: A requests 1-click pairing -> B approves -> BOTH persist -> A dials B & whois succeeds!
        let a_approve_task = {
            let a = Arc::clone(&node_a);
            tokio::spawn(async move {
                a.request_pair_with_timeout(pair_addr_b, Duration::from_secs(10))
                    .await
            })
        };

        let pending_req2 = loop {
            let list = node_b.pending_pair_requests();
            if let Some(req) = list.into_iter().next() {
                break req;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };

        let paired_on_b = node_b
            .approve_pair(&pending_req2.request_id)
            .await
            .expect("approve on B");
        assert_eq!(paired_on_b.node_id, info_a.node_id);
        assert_eq!(paired_on_b.hostname, "macbook-air");

        let paired_on_a = a_approve_task
            .await
            .expect("join approve task")
            .expect("A paired cleanly");
        assert_eq!(paired_on_a.node_id, info_b.node_id);
        assert_eq!(paired_on_a.hostname, "win11-rig");

        // Verify authenticated LAN dial + whois works immediately after 1-click approval!
        let listener_b = node_b.listen(0).await.expect("listen B");
        let port_b = listener_b.local_port();
        let accept_b = tokio::spawn(async move {
            let (mut s, addr) = listener_b.accept().await.expect("accept A");
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).await.expect("read");
            s.write_all(&buf).await.expect("write");
            addr
        });

        let mut s_ab = node_a.dial("win11-rig", port_b).await.expect("dial B");
        s_ab.write_all(b"ping").await.expect("write");
        let mut out = [0u8; 4];
        s_ab.read_exact(&mut out).await.expect("read");
        assert_eq!(&out, b"ping");

        let remote_addr = accept_b.await.expect("join accept");
        let whois = node_b.whois(remote_addr).await.expect("whois A");
        assert_eq!(whois.node_id, info_a.node_id);
        assert_eq!(whois.hostname, "macbook-air");
        assert_eq!(whois.tags, vec!["lan:paired"]);

        node_a.shutdown().await.expect("shutdown A");
        node_b.shutdown().await.expect("shutdown B");
        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn lan_discovery_beacon_validation_and_cap() {
        let mut state = LanSharedState::default();
        let now = Instant::now();
        let src = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));

        // Reject invalid magic, empty/overlong fields, self node_id, and zero pair_port.
        assert!(!state.ingest_beacon(
            LanBeacon {
                magic: "wrong".into(),
                node_id: "peer-1".into(),
                hostname: "h".into(),
                os: "linux".into(),
                control_port: 32410,
                data_port: 32400,
                pair_port: 32412,
                goodbye: false,
            },
            src,
            "self-node",
            now,
        ));
        assert!(!state.ingest_beacon(
            LanBeacon {
                magic: LAN_BEACON_MAGIC.into(),
                node_id: "peer-1".into(),
                hostname: "   ".into(),
                os: "linux".into(),
                control_port: 32410,
                data_port: 32400,
                pair_port: 32412,
                goodbye: false,
            },
            src,
            "self-node",
            now,
        ));
        assert!(!state.ingest_beacon(
            LanBeacon {
                magic: LAN_BEACON_MAGIC.into(),
                node_id: "peer-1".into(),
                hostname: "a".repeat(MAX_BEACON_HOSTNAME_LEN + 1),
                os: "linux".into(),
                control_port: 32410,
                data_port: 32400,
                pair_port: 32412,
                goodbye: false,
            },
            src,
            "self-node",
            now,
        ));
        assert!(!state.ingest_beacon(
            LanBeacon {
                magic: LAN_BEACON_MAGIC.into(),
                node_id: "peer-1".into(),
                hostname: "host".into(),
                os: "linux".into(),
                control_port: 32410,
                data_port: 32400,
                pair_port: 0,
                goodbye: false,
            },
            src,
            "self-node",
            now,
        ));

        // Enforce MAX_DISCOVERED_PEERS cap while still allowing updates to existing peers.
        for i in 0..(MAX_DISCOVERED_PEERS + 20) {
            let ok = state.ingest_beacon(
                LanBeacon {
                    magic: LAN_BEACON_MAGIC.into(),
                    node_id: format!("peer-{i}"),
                    hostname: format!("host-{i}"),
                    os: "macos".into(),
                    control_port: 32410,
                    data_port: 32400,
                    pair_port: 32412,
                    goodbye: false,
                },
                src,
                "self-node",
                now,
            );
            assert_eq!(ok, i < MAX_DISCOVERED_PEERS);
        }
        assert_eq!(state.discovered.len(), MAX_DISCOVERED_PEERS);
        assert!(state.ingest_beacon(
            LanBeacon {
                magic: LAN_BEACON_MAGIC.into(),
                node_id: "peer-0".into(),
                hostname: "host-0-renamed".into(),
                os: "macos".into(),
                control_port: 32410,
                data_port: 32400,
                pair_port: 32412,
                goodbye: false,
            },
            src,
            "self-node",
            now,
        ));
        assert_eq!(state.discovered["peer-0"].hostname, "host-0-renamed");

        // Verify RFC 2544 proxy fake-IP filter.
        assert!(is_proxy_fake_ip(Ipv4Addr::new(198, 18, 0, 1)));
        assert!(is_proxy_fake_ip(Ipv4Addr::new(198, 19, 255, 1)));
        assert!(!is_proxy_fake_ip(Ipv4Addr::new(192, 168, 1, 42)));
    }

    #[tokio::test]
    async fn lan_confirm_deduplicates_by_initiator_node_id() {
        let dir_a = temp_state_dir("dedup-a");
        let dir_b = temp_state_dir("dedup-b");
        let lan_cfg = LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
            ..LanConfig::default()
        };
        let node_a = Arc::new(LanTransport::new(lan_cfg.clone()));
        let node_b = Arc::new(LanTransport::new(lan_cfg));
        node_a
            .start(MeshConfig::new("dup-client", &dir_a))
            .await
            .expect("start A");
        node_b
            .start(MeshConfig::new("dup-host", &dir_b))
            .await
            .expect("start B");
        let pair_addr_b = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), node_b.pair_port());

        let t1 = {
            let a = Arc::clone(&node_a);
            tokio::spawn(async move {
                a.request_pair_with_timeout(pair_addr_b, Duration::from_secs(10))
                    .await
            })
        };
        let first_id = loop {
            if let Some(req) = node_b.pending_pair_requests().into_iter().next() {
                break req.request_id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };

        // Second concurrent confirm request from the SAME node_id replaces the first entry!
        let t2 = {
            let a = Arc::clone(&node_a);
            tokio::spawn(async move {
                a.request_pair_with_timeout(pair_addr_b, Duration::from_secs(10))
                    .await
            })
        };
        let second_id = loop {
            let list = node_b.pending_pair_requests();
            if list.len() == 1 && list[0].request_id != first_id {
                break list[0].request_id.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };

        assert_eq!(node_b.pending_pair_requests().len(), 1);
        assert!(node_b.reject_pair(&second_id).expect("reject second"));
        assert!(t1.await.expect("join t1").is_err());
        assert!(t2.await.expect("join t2").is_err());

        node_a.shutdown().await.expect("shutdown A");
        node_b.shutdown().await.expect("shutdown B");
        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[tokio::test]
    async fn lan_liveness_probe_tracks_live_shutdown_restart_and_dial_failure() {
        let dir_a = temp_state_dir("live-a");
        let dir_b = temp_state_dir("live-b");

        // Reserve an ephemeral closed port so we never collide with a real daemon on 32410.
        let closed_control_port = {
            let tmp = TcpListener::bind("127.0.0.1:0").await.expect("bind tmp");
            tmp.local_addr().expect("addr").port()
        };

        let cfg_a = LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: closed_control_port,
            data_port: 0,
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
        };
        let cfg_b = LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: 0,
            data_port: 0,
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
        };

        let node_a = LanTransport::new(cfg_a).with_liveness_probe(false);
        let node_b = LanTransport::new(cfg_b.clone())
            .with_liveness_probe_interval(Duration::from_millis(50))
            .with_liveness_probe_timeout(Duration::from_millis(250));

        let info_a = node_a
            .start(MeshConfig::new("host-live", &dir_a))
            .await
            .expect("start A");
        node_b
            .start(MeshConfig::new("client-live", &dir_b))
            .await
            .expect("start B");

        // Bind a real control listener on Node A and pair A <-> B.
        let control_listener_a = node_a
            .listen(closed_control_port)
            .await
            .expect("listen control A");
        let pin = node_a.generate_pairing_code().expect("gen pin");
        node_b
            .pair_with_peer(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), node_a.pair_port()),
                &pin.code,
            )
            .await
            .expect("pair A & B");

        // 1. Live peer reports online == true and LinkPath::LanDirect.
        node_b.probe_paired_peers_now().await;
        let peers_live = node_b.peers().await.expect("peers live");
        assert_eq!(peers_live.len(), 1);
        assert!(peers_live[0].online);
        assert!(peers_live[0]
            .link_path
            .as_ref()
            .is_some_and(LinkPath::is_lan_direct));
        assert!(node_b.peer_probe_rtt_ms(&info_a.node_id).is_some());
        assert!(node_b.peer_last_ok(&info_a.node_id).is_some());

        // 2. Shut down Node A (both control listener and pairing listener) -> background prober
        //    automatically detects host-live is unreachable and clears online + link_path!
        drop(control_listener_a);
        node_a.shutdown().await.expect("shutdown A");

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let peers = node_b.peers().await.expect("peers after shutdown");
            assert_eq!(peers.len(), 1);
            if !peers[0].online {
                assert!(
                    peers[0].link_path.is_none(),
                    "offline peer must report link_path: None, got {:?}",
                    peers[0].link_path
                );
                assert!(node_b.peer_probe_rtt_ms(&info_a.node_id).is_none());
                assert!(node_b.peer_last_ok(&info_a.node_id).is_some());
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for liveness probe to mark shut-down peer offline"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        // 3. Restart Node B from persisted lan_peers.json while Node A is STILL offline ->
        //    must NEVER falsely report online == true or LanDirect!
        node_b.shutdown().await.expect("shutdown B");
        let node_b_restarted = LanTransport::new(cfg_b)
            .with_liveness_probe_interval(Duration::from_millis(50))
            .with_liveness_probe_timeout(Duration::from_millis(250));
        node_b_restarted
            .start(MeshConfig::new("client-live", &dir_b))
            .await
            .expect("restart B");
        node_b_restarted.probe_paired_peers_now().await;
        let peers_restarted = node_b_restarted.peers().await.expect("peers restarted");
        assert_eq!(peers_restarted.len(), 1);
        assert!(!peers_restarted[0].online);
        assert!(peers_restarted[0].link_path.is_none());

        // 4. Fresh UDP discovery beacon marks paired peer reachable; a failed dial() immediately
        //    flips reachable = false and drops stale discovery!
        node_b_restarted.record_discovered_for_test(LanDiscoveredPeer {
            node_id: info_a.node_id.clone(),
            hostname: "host-live".into(),
            os: "macos".into(),
            lan_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: closed_control_port,
            data_port: 0,
            pair_port: 32412,
            paired: true,
            last_seen_ms: unix_ms_now(),
        });
        let peers_disc = node_b_restarted.peers().await.expect("peers discovered");
        assert!(peers_disc[0].online);
        assert!(peers_disc[0]
            .link_path
            .as_ref()
            .is_some_and(LinkPath::is_lan_direct));

        // Failing dial() immediately marks peer offline without waiting for probe interval / UDP TTL!
        let dial_err = node_b_restarted
            .dial("host-live", closed_control_port)
            .await;
        assert!(dial_err.is_err());
        let peers_after_dial_fail = node_b_restarted.peers().await.expect("peers dial fail");
        assert!(!peers_after_dial_fail[0].online);
        assert!(peers_after_dial_fail[0].link_path.is_none());

        node_b_restarted
            .shutdown()
            .await
            .expect("shutdown B restarted");
        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[tokio::test]
    async fn lan_liveness_probe_rejects_tun_proxy_fake_tcp_accept_and_hang() {
        let dir = temp_state_dir("proxy-trap");
        fs::create_dir_all(&dir).expect("mkdir");

        // Simulates a transparent TUN proxy (Clash/Surge/Mihomo) returning a local fake TCP
        // SYN-ACK in <1ms and then immediately closing with EOF when the real peer is dead.
        let eof_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind eof proxy");
        let eof_port = eof_listener.local_addr().expect("eof addr").port();
        let eof_task = tokio::spawn(async move {
            while let Ok((stream, _)) = eof_listener.accept().await {
                drop(stream);
            }
        });

        // Simulates a transparent TUN proxy returning a local fake TCP SYN-ACK and hanging
        // silently on blackholed subnets until timeout.
        let hang_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind hang proxy");
        let hang_port = hang_listener.local_addr().expect("hang addr").port();
        let hang_task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = hang_listener.accept().await {
                held.push(stream);
            }
        });

        let persisted = vec![
            StoredLanPeer {
                node_id: "lan-proxy-eof".into(),
                hostname: "Proxy-Eof-Mac".into(),
                os: "macos".into(),
                last_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                control_port: eof_port,
                data_port: 32400,
                pair_port: eof_port,
                shared_secret_hex: encode_hex(&[0x11u8; 32]),
                paired_at_unix_ms: unix_ms_now(),
            },
            StoredLanPeer {
                node_id: "lan-proxy-hang".into(),
                hostname: "Proxy-Hang-Mac".into(),
                os: "macos".into(),
                last_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                control_port: hang_port,
                data_port: 32400,
                pair_port: hang_port,
                shared_secret_hex: encode_hex(&[0x22u8; 32]),
                paired_at_unix_ms: unix_ms_now(),
            },
        ];
        fs::write(
            dir.join("lan_peers.json"),
            serde_json::to_vec_pretty(&persisted).expect("json"),
        )
        .expect("write peers");

        let lan = LanTransport::new(LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: 0,
            data_port: 0,
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
        })
        .with_liveness_probe(false)
        .with_liveness_probe_timeout(Duration::from_millis(150));

        lan.start(MeshConfig::new("local-mac", &dir))
            .await
            .expect("start");
        lan.probe_paired_peers_now().await;

        let peers = lan.peers().await.expect("peers");
        assert_eq!(peers.len(), 2);
        for peer in &peers {
            assert!(
                !peer.online,
                "peer {} behind fake TCP accept proxy must NOT be marked online",
                peer.hostname
            );
            assert!(
                peer.link_path.is_none(),
                "peer {} behind fake TCP accept proxy must report link_path: None",
                peer.hostname
            );
        }

        eof_task.abort();
        hang_task.abort();
        lan.shutdown().await.expect("shutdown");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lan_goodbye_beacon_immediately_evicts_discovered_and_marks_paired_peer_offline() {
        let mut state = LanSharedState::default();
        let now = Instant::now();
        let src = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 88));

        // Backward-compat: legacy beacon JSON without `goodbye` deserializes with `goodbye == false`.
        let legacy_json = r#"{"magic":"tailcable-lan-v1","node_id":"lan-win","hostname":"KALI","os":"windows","control_port":32410,"data_port":32400,"pair_port":32412}"#;
        let parsed: LanBeacon = serde_json::from_str(legacy_json).expect("legacy beacon");
        assert!(!parsed.goodbye);

        state.paired.insert(
            "lan-win".into(),
            StoredLanPeer {
                node_id: "lan-win".into(),
                hostname: "KALI".into(),
                os: "windows".into(),
                last_ip: src,
                control_port: 32410,
                data_port: 32400,
                pair_port: 32412,
                shared_secret_hex: encode_hex(&[0x42u8; 32]),
                paired_at_unix_ms: unix_ms_now(),
            },
        );

        assert!(state.ingest_beacon(parsed, src, "lan-mac", now));
        assert!(state.discovered.contains_key("lan-win"));
        assert!(state.is_peer_online_locked("lan-win"));

        // Goodbye beacon immediately evicts `discovered` and transitions paired peer offline.
        let t1 = now + Duration::from_millis(20);
        assert!(state.ingest_beacon(
            LanBeacon {
                magic: LAN_BEACON_MAGIC.into(),
                node_id: "lan-win".into(),
                hostname: "KALI".into(),
                os: "windows".into(),
                control_port: 32410,
                data_port: 32400,
                pair_port: 0,
                goodbye: true,
            },
            src,
            "lan-mac",
            t1,
        ));
        assert!(!state.discovered.contains_key("lan-win"));
        assert!(!state.is_peer_online_locked("lan-win"));
    }

    #[tokio::test]
    async fn lan_probe_refused_immediately_overrides_cached_discovered_entry() {
        let dir = temp_state_dir("probe-refused");
        fs::create_dir_all(&dir).expect("mkdir");

        // Reserve a single closed ephemeral port on loopback (`pair_port: 0` so Windows only
        // probes 1 closed port, returning WSAECONNREFUSED in ~2s well inside the 4.5s timeout;
        // macOS/Linux return ECONNREFUSED in < 1ms).
        let closed_ctrl = {
            let l1 = TcpListener::bind("127.0.0.1:0").await.expect("bind1");
            l1.local_addr().expect("a1").port()
        };

        let persisted = vec![StoredLanPeer {
            node_id: "lan-dead-win".into(),
            hostname: "KALI".into(),
            os: "windows".into(),
            last_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: closed_ctrl,
            data_port: 32400,
            pair_port: 0,
            shared_secret_hex: encode_hex(&[0x33u8; 32]),
            paired_at_unix_ms: unix_ms_now(),
        }];
        fs::write(
            dir.join("lan_peers.json"),
            serde_json::to_vec_pretty(&persisted).expect("json"),
        )
        .expect("write");

        let lan = LanTransport::new(LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: 0,
            data_port: 0,
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
        })
        .with_liveness_probe(false)
        .with_liveness_probe_timeout(Duration::from_millis(4500));

        lan.start(MeshConfig::new("mac-observer", &dir))
            .await
            .expect("start");

        // Mark peer previously reachable AND inject a fresh discovered entry (well inside
        // LAN_DISCOVERY_STALE_TTL = 5s) so ONLY real `ProbeOutcome::Refused` (not never-online
        // fallback or timeout hysteresis) can flip it offline on Probe #1.
        {
            let mut guard = lock_unpoison(&lan.state);
            guard.mark_peer_reachable("lan-dead-win", Some(1.0), Instant::now());
        }
        lan.record_discovered_for_test(LanDiscoveredPeer {
            node_id: "lan-dead-win".into(),
            hostname: "KALI".into(),
            os: "windows".into(),
            lan_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: closed_ctrl,
            data_port: 32400,
            pair_port: 0,
            paired: true,
            last_seen_ms: unix_ms_now(),
        });
        assert!(lan.peers().await.expect("peers before")[0].online);

        // Probe sees ConnectionRefused -> MUST immediately evict cached discovery
        // and flip peer offline on the 1st probe without waiting for LAN_DISCOVERY_STALE_TTL!
        lan.probe_paired_peers_now().await;
        let peers_after = lan.peers().await.expect("peers after");
        assert_eq!(peers_after.len(), 1);
        assert!(!peers_after[0].online);
        assert!(peers_after[0].link_path.is_none());
        assert!(lan.discovered_peers().is_empty());

        lan.shutdown().await.expect("shutdown");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn lan_transport_shutdown_broadcasts_goodbye_beacon_for_sub_500ms_offline() {
        let dir_a = temp_state_dir("goodbye-a");
        let dir_b = temp_state_dir("goodbye-b");

        // Reserve an ephemeral UDP discovery port shared by both nodes on this host.
        let disc_port = {
            let tmp = UdpSocket::bind("0.0.0.0:0").await.expect("bind udp");
            tmp.local_addr().expect("addr").port()
        };

        let cfg = LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: 0,
            data_port: 0,
            discovery_port: disc_port,
            pair_port: 0,
            enable_discovery: true,
        };

        // Disable background TCP liveness probing on B so ONLY the UDP goodbye beacon from
        // A's `shutdown()` can transition A offline in < 500ms!
        let node_a = LanTransport::new(cfg.clone()).with_liveness_probe(false);
        let node_b = LanTransport::new(cfg).with_liveness_probe(false);

        let info_a = node_a
            .start(MeshConfig::new("win-goodbye-host", &dir_a))
            .await
            .expect("start A");
        node_b
            .start(MeshConfig::new("mac-goodbye-client", &dir_b))
            .await
            .expect("start B");

        let pin = node_a.generate_pairing_code().expect("pin");
        node_b
            .pair_with_peer(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), node_a.pair_port()),
                &pin.code,
            )
            .await
            .expect("pair A & B");

        // Seed A in B's discovered table as well (so this test exercises BOTH `discovered`
        // eviction and `online: true -> false` deterministically even when a host TUN/VPN
        // suppresses local multicast loopback).
        node_b.record_discovered_for_test(LanDiscoveredPeer {
            node_id: info_a.node_id.clone(),
            hostname: "win-goodbye-host".into(),
            os: std::env::consts::OS.into(),
            lan_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: 0,
            data_port: 0,
            pair_port: node_a.pair_port(),
            paired: true,
            last_seen_ms: unix_ms_now(),
        });
        assert!(node_b.peers().await.expect("peers online")[0].online);
        assert_eq!(node_b.discovered_peers().len(), 1);

        // Give node B's discovery loop a brief tick to be actively awaiting `recv_from`.
        tokio::time::sleep(Duration::from_millis(20)).await;

        // Shut down A -> broadcasts UDP goodbye beacon -> B's real discovery socket receives it
        // and marks A offline in < 500ms!
        let t0 = Instant::now();
        node_a.shutdown().await.expect("shutdown A");

        let offline_deadline = t0 + Duration::from_millis(500);
        loop {
            let peers = node_b.peers().await.expect("peers after goodbye");
            if !peers[0].online && node_b.discovered_peers().is_empty() {
                break;
            }
            assert!(
                Instant::now() < offline_deadline,
                "node B did not mark node A offline within 500ms of goodbye beacon (peers={peers:?})"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "goodbye offline transition took {:?}",
            t0.elapsed()
        );

        node_b.shutdown().await.expect("shutdown B");
        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn lan_ip_ranking_filters_non_rfc1918_and_deprioritizes_virtual_adapters() {
        // 1. Hard-reject non-RFC1918 IPv4s (proxy TUN 28.0.0.1, fake-IP 198.18.0.1, Tailscale
        //    CGNAT 100.64.0.1, link-local 169.254.1.1, loopback, public IP).
        let rejected_only = vec![
            ("Clash".to_string(), Ipv4Addr::new(28, 0, 0, 1)),
            ("utun3".to_string(), Ipv4Addr::new(198, 18, 0, 1)),
            ("utun4".to_string(), Ipv4Addr::new(100, 64, 0, 1)),
            ("en0".to_string(), Ipv4Addr::new(169, 254, 1, 1)),
            ("lo0".to_string(), Ipv4Addr::new(127, 0, 0, 1)),
            ("eth0".to_string(), Ipv4Addr::new(8, 8, 8, 8)),
        ];
        assert_eq!(
            rank_and_filter_lan_ipv4s(&rejected_only),
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]
        );

        // 2. macOS real topology: `en0` (192.168.32.128) strictly outranks `feth965`
        //    (10.243.49.174), `bridge100` (192.168.64.1), and `utun5` (10.0.0.2).
        let mac_candidates = vec![
            ("feth965".to_string(), Ipv4Addr::new(10, 243, 49, 174)),
            ("bridge100".to_string(), Ipv4Addr::new(192, 168, 64, 1)),
            ("utun5".to_string(), Ipv4Addr::new(10, 0, 0, 2)),
            ("en0".to_string(), Ipv4Addr::new(192, 168, 32, 128)),
        ];
        assert_eq!(
            rank_and_filter_lan_ipv4s(&mac_candidates),
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 32, 128))]
        );

        // 3. Windows real topology: `Wi-Fi` (192.168.32.175) & `Local Area Connection` (172.20.1.5)
        //    strictly beat Clash (`28.0.0.1`), WSL vEthernet, VMware, and VirtualBox.
        assert!(!is_virtual_or_tunnel_interface("Local Area Connection"));
        assert!(!is_virtual_or_tunnel_interface("Wi-Fi"));
        assert!(is_virtual_or_tunnel_interface("feth965"));
        assert!(is_virtual_or_tunnel_interface("vEthernet (WSL)"));
        assert!(is_virtual_or_tunnel_interface("Clash"));

        let win_candidates = vec![
            ("Clash".to_string(), Ipv4Addr::new(28, 0, 0, 1)),
            ("vEthernet (WSL)".to_string(), Ipv4Addr::new(172, 25, 80, 1)),
            (
                "VMware Network Adapter VMnet8".to_string(),
                Ipv4Addr::new(192, 168, 100, 1),
            ),
            (
                "VirtualBox Host-Only Network".to_string(),
                Ipv4Addr::new(192, 168, 56, 1),
            ),
            (
                "Local Area Connection".to_string(),
                Ipv4Addr::new(172, 20, 1, 5),
            ),
            ("Wi-Fi".to_string(), Ipv4Addr::new(192, 168, 32, 175)),
            ("Ethernet 2".to_string(), Ipv4Addr::new(10, 0, 5, 22)),
            ("en5".to_string(), Ipv4Addr::new(192, 168, 64, 5)),
        ];
        assert_eq!(
            rank_and_filter_lan_ipv4s(&win_candidates),
            vec![
                IpAddr::V4(Ipv4Addr::new(192, 168, 32, 175)),
                IpAddr::V4(Ipv4Addr::new(192, 168, 64, 5)),
                IpAddr::V4(Ipv4Addr::new(172, 20, 1, 5)),
                IpAddr::V4(Ipv4Addr::new(10, 0, 5, 22)),
            ]
        );

        // 4. Fallback to virtual RFC1918 only when zero physical RFC1918 NICs exist.
        let virt_only = vec![
            ("feth965".to_string(), Ipv4Addr::new(10, 243, 49, 174)),
            ("bridge100".to_string(), Ipv4Addr::new(192, 168, 64, 1)),
        ];
        assert_eq!(
            rank_and_filter_lan_ipv4s(&virt_only),
            vec![
                IpAddr::V4(Ipv4Addr::new(192, 168, 64, 1)),
                IpAddr::V4(Ipv4Addr::new(10, 243, 49, 174)),
            ]
        );
    }

    #[tokio::test]
    async fn lan_liveness_hysteresis_absorbs_single_transient_timeout_while_refused_and_startup_remain_instant(
    ) {
        let dir = temp_state_dir("hysteresis-hang");
        let dir_refused = temp_state_dir("hysteresis-refused");
        fs::create_dir_all(&dir).expect("mkdir hang");
        fs::create_dir_all(&dir_refused).expect("mkdir refused");

        // Silent-hang TCP listener produces deterministic `ProbeOutcome::Unreachable` (timeout).
        let hang_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind hang");
        let hang_port = hang_listener.local_addr().expect("hang addr").port();
        let hang_task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = hang_listener.accept().await {
                held.push(stream);
            }
        });

        let persisted_hang = vec![
            StoredLanPeer {
                node_id: "lan-hang-startup".into(),
                hostname: "Startup-Offline".into(),
                os: "windows".into(),
                last_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                control_port: hang_port,
                data_port: 32400,
                pair_port: hang_port,
                shared_secret_hex: encode_hex(&[0x51u8; 32]),
                paired_at_unix_ms: unix_ms_now(),
            },
            StoredLanPeer {
                node_id: "lan-hang-online".into(),
                hostname: "Online-Transient".into(),
                os: "windows".into(),
                last_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                control_port: hang_port,
                data_port: 32400,
                pair_port: hang_port,
                shared_secret_hex: encode_hex(&[0x52u8; 32]),
                paired_at_unix_ms: unix_ms_now(),
            },
        ];
        fs::write(
            dir.join("lan_peers.json"),
            serde_json::to_vec_pretty(&persisted_hang).expect("write hang"),
        )
        .expect("write hang peers");

        let lan = LanTransport::new(LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: 0,
            data_port: 0,
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
        })
        .with_liveness_probe(false)
        .with_liveness_probe_timeout(Duration::from_millis(120));

        lan.start(MeshConfig::new("mac-hyst", &dir))
            .await
            .expect("start hang");

        // Mark `lan-hang-online` as already-online via beacon; leave `lan-hang-startup`
        // never-online (simulating startup probe of an offline peer).
        {
            let mut guard = lock_unpoison(&lan.state);
            let now = Instant::now();
            guard.ingest_beacon(
                LanBeacon {
                    magic: LAN_BEACON_MAGIC.into(),
                    node_id: "lan-hang-online".into(),
                    hostname: "Online-Transient".into(),
                    os: "windows".into(),
                    control_port: hang_port,
                    data_port: 32400,
                    pair_port: hang_port,
                    goodbye: false,
                },
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                "self-node",
                now,
            );
        }

        let is_online = |peers: &[MeshPeer], id: &str| {
            peers
                .iter()
                .find(|p| p.node_id == id)
                .expect("peer present")
                .online
        };

        // Probe #1 (hang transport, fast 120ms timeout):
        // - `lan-hang-startup` (never online) -> offline on 1st probe!
        // - `lan-hang-online` (was online) -> absorbs 1st transient timeout and STAYS online!
        lan.probe_paired_peers_now().await;
        let peers_1 = lan.peers().await.expect("peers 1");
        assert!(
            !is_online(&peers_1, "lan-hang-startup"),
            "startup never-online peer must be offline on 1st timeout"
        );
        assert!(
            is_online(&peers_1, "lan-hang-online"),
            "already-online peer must survive 1st transient timeout"
        );

        // Probe #2: 2nd consecutive Unreachable timeout flips `lan-hang-online` offline cleanly!
        lan.probe_paired_peers_now().await;
        let peers_2 = lan.peers().await.expect("peers 2");
        assert!(
            !is_online(&peers_2, "lan-hang-online"),
            "2nd consecutive timeout must mark peer offline"
        );
        assert!(lan.discovered_peers().is_empty());

        hang_task.abort();
        lan.shutdown().await.expect("shutdown hang");

        // Sub-step 2: Dedicated single-port Refused transport with 4.5s timeout so Windows
        // loopback SYN retransmission (~2s) deterministically yields real WSAECONNREFUSED
        // (`ProbeOutcome::Refused`, < 1ms on macOS/Linux) -> offline IMMEDIATELY on 1st probe!
        let closed_ctrl = {
            let l1 = TcpListener::bind("127.0.0.1:0").await.expect("bind1");
            l1.local_addr().expect("a1").port()
        };
        let persisted_refused = vec![StoredLanPeer {
            node_id: "lan-refused-online".into(),
            hostname: "Online-Refused".into(),
            os: "windows".into(),
            last_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: closed_ctrl,
            data_port: 32400,
            pair_port: 0,
            shared_secret_hex: encode_hex(&[0x53u8; 32]),
            paired_at_unix_ms: unix_ms_now(),
        }];
        fs::write(
            dir_refused.join("lan_peers.json"),
            serde_json::to_vec_pretty(&persisted_refused).expect("write refused"),
        )
        .expect("write refused peers");

        let lan_refused = LanTransport::new(LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: 0,
            data_port: 0,
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
        })
        .with_liveness_probe(false)
        .with_liveness_probe_timeout(Duration::from_millis(4500));

        lan_refused
            .start(MeshConfig::new("mac-hyst-refused", &dir_refused))
            .await
            .expect("start refused");
        {
            let mut guard = lock_unpoison(&lan_refused.state);
            guard.mark_peer_reachable("lan-refused-online", Some(1.0), Instant::now());
        }
        lan_refused.record_discovered_for_test(LanDiscoveredPeer {
            node_id: "lan-refused-online".into(),
            hostname: "Online-Refused".into(),
            os: "windows".into(),
            lan_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            control_port: closed_ctrl,
            data_port: 32400,
            pair_port: 0,
            paired: true,
            last_seen_ms: unix_ms_now(),
        });
        assert!(is_online(
            &lan_refused.peers().await.expect("refused before"),
            "lan-refused-online"
        ));

        lan_refused.probe_paired_peers_now().await;
        let peers_refused = lan_refused.peers().await.expect("refused after");
        assert!(
            !is_online(&peers_refused, "lan-refused-online"),
            "Refused (TCP RST) must mark peer offline on 1st probe"
        );
        assert!(lan_refused.discovered_peers().is_empty());

        lan_refused.shutdown().await.expect("shutdown refused");
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&dir_refused);
    }
}
