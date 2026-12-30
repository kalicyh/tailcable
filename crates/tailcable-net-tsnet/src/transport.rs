//! [`tailcable_net::MeshTransport`] implementation backed by embedded Go `tsnet`.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use tailcable_net::{
    AsyncMeshStream, LinkPath, LinkQuality, MeshConfig, MeshListener, MeshNodeInfo, MeshPeer,
    MeshStatus, MeshTransport, NetError, PeerIdentity, Result as NetResult,
};
use tokio::sync::Mutex;

use crate::bridge_proto::BridgeProtoError;
use crate::dto::{DetectedLinkPath, RawPeerStatus, RawPingResult, RawTsnetStatus, RawWhoIs};
use crate::ffi::{TsnetFfiError, TsnetNewParams, UpOutcome};
use crate::tsnet_server::{TsnetBridgeListener, TsnetError, TsnetServer};

struct ActiveNode {
    hostname: String,
    server: Arc<TsnetServer>,
}

/// Production [`MeshTransport`] backed by statically-linked official Go `tailscale.com/tsnet`.
///
/// Features:
/// - Zero external `tailscaled` daemon or Go runtime dependency at runtime.
/// - Supports official Tailscale, self-hosted Headscale (`control_url`), AuthKeys, and
///   interactive login (`auth_url`).
/// - Secret-authenticated loopback TCP bridges (`TCP_NODELAY`) preserving exact Tailnet
///   `remote_addr` for [`MeshTransport::whois`] across macOS, Linux, and Windows.
/// - Automatic RAII cleanup on `Drop`.
pub struct TsnetTransport {
    lifecycle: Mutex<()>,
    active: RwLock<Option<ActiveNode>>,
    up_timeout: Duration,
    dial_timeout: Duration,
}

impl Default for TsnetTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for TsnetTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let active_hostname = self
            .active
            .read()
            .ok()
            .and_then(|g| g.as_ref().map(|n| n.hostname.clone()));
        f.debug_struct("TsnetTransport")
            .field("active_hostname", &active_hostname)
            .field("up_timeout", &self.up_timeout)
            .field("dial_timeout", &self.dial_timeout)
            .finish()
    }
}

impl TsnetTransport {
    /// Creates an idle `TsnetTransport` ready to be started via [`MeshTransport::start`].
    pub fn new() -> Self {
        Self {
            lifecycle: Mutex::new(()),
            active: RwLock::new(None),
            up_timeout: Duration::from_secs(30),
            dial_timeout: Duration::from_secs(15),
        }
    }

    /// Configures the timeout used while waiting for `tsnet` to reach `Running` or emit an `AuthURL`.
    pub fn with_up_timeout(mut self, timeout: Duration) -> Self {
        self.up_timeout = timeout;
        self
    }

    /// Configures the timeout used for outbound Tailnet dials.
    pub fn with_dial_timeout(mut self, timeout: Duration) -> Self {
        self.dial_timeout = timeout;
        self
    }

    fn current_node(&self) -> NetResult<(String, Arc<TsnetServer>)> {
        let guard = self
            .active
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let node = guard.as_ref().ok_or(NetError::NotStarted)?;
        Ok((node.hostname.clone(), Arc::clone(&node.server)))
    }
}

struct TsnetMeshListener {
    inner: TsnetBridgeListener,
}

#[async_trait]
impl MeshListener for TsnetMeshListener {
    async fn accept(&self) -> NetResult<(Box<dyn AsyncMeshStream>, SocketAddr)> {
        let (stream, remote_addr) = self.inner.accept().await.map_err(map_tsnet_error)?;
        Ok((Box::new(stream), remote_addr))
    }

    fn local_port(&self) -> u16 {
        self.inner.port()
    }
}

#[async_trait]
impl MeshTransport for TsnetTransport {
    async fn start(&self, cfg: MeshConfig) -> NetResult<MeshNodeInfo> {
        let _lifecycle_guard = self.lifecycle.lock().await;

        {
            let active = self
                .active
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if active.is_some() {
                return Err(NetError::AlreadyStarted);
            }
        }

        let hostname = cfg.hostname.trim().to_string();
        if hostname.is_empty() {
            return Err(NetError::InvalidConfig(
                "hostname must not be empty".to_string(),
            ));
        }

        let state_dir_str = cfg
            .state_dir
            .to_str()
            .ok_or_else(|| NetError::InvalidConfig("state_dir must be valid UTF-8".to_string()))?;
        let state_dir = if state_dir_str.trim().is_empty() {
            None
        } else {
            Some(state_dir_str.to_string())
        };

        let params = TsnetNewParams {
            hostname: hostname.clone(),
            state_dir,
            auth_key: cfg.auth_key.clone(),
            control_url: cfg.control_url.clone(),
            ephemeral: cfg.ephemeral,
        };

        let server = Arc::new(TsnetServer::create(params).await.map_err(map_tsnet_error)?);

        match server.up(Some(self.up_timeout)).await {
            Ok(UpOutcome::Running) => {
                let raw_status = server.status().await.map_err(map_tsnet_error)?;
                let mesh_status = raw_status_to_mesh_status(&raw_status, &hostname);
                let node_info = mesh_status.self_node.unwrap_or(MeshNodeInfo {
                    node_id: String::new(),
                    hostname: hostname.clone(),
                    tailnet_ips: parse_ip_list(&raw_status.tailscale_ips),
                    dns_name: None,
                    auth_url: None,
                    online: true,
                });

                let mut active = self
                    .active
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *active = Some(ActiveNode { hostname, server });
                Ok(node_info)
            }
            Ok(UpOutcome::NeedsLogin { auth_url }) => {
                // Keep the server active so the user can complete interactive login
                // while polling `status()`.
                let raw_status = server.status().await.ok();
                let mut node_info = raw_status
                    .as_ref()
                    .and_then(|s| raw_status_to_mesh_status(s, &hostname).self_node)
                    .unwrap_or(MeshNodeInfo {
                        node_id: String::new(),
                        hostname: hostname.clone(),
                        tailnet_ips: Vec::new(),
                        dns_name: None,
                        auth_url: None,
                        online: false,
                    });
                node_info.online = false;
                if !auth_url.is_empty() {
                    node_info.auth_url = Some(auth_url);
                }

                let mut active = self
                    .active
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *active = Some(ActiveNode { hostname, server });
                Ok(node_info)
            }
            Err(err) => {
                let _ = server.shutdown().await;
                Err(map_tsnet_error(err))
            }
        }
    }

    async fn status(&self) -> NetResult<MeshStatus> {
        let active_opt = {
            let guard = self
                .active
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .as_ref()
                .map(|n| (n.hostname.clone(), Arc::clone(&n.server)))
        };

        let Some((hostname, server)) = active_opt else {
            return Ok(MeshStatus {
                backend_state: "Stopped".to_string(),
                running: false,
                self_node: None,
                auth_url: None,
                peers: Vec::new(),
            });
        };

        let raw = server.status().await.map_err(map_tsnet_error)?;
        Ok(raw_status_to_mesh_status(&raw, &hostname))
    }

    async fn peers(&self) -> NetResult<Vec<MeshPeer>> {
        let (hostname, server) = self.current_node()?;
        let raw = server.status().await.map_err(map_tsnet_error)?;
        Ok(raw_status_to_mesh_status(&raw, &hostname).peers)
    }

    async fn ping(&self, target_ip: IpAddr) -> NetResult<LinkQuality> {
        let (_hostname, server) = self.current_node()?;
        let raw = server.ping(target_ip).await.map_err(map_tsnet_error)?;
        Ok(raw_ping_to_link_quality(&raw))
    }

    async fn listen(&self, port: u16) -> NetResult<Box<dyn MeshListener>> {
        let (_hostname, server) = self.current_node()?;
        let listener = server.listen(port).await.map_err(|err| match &err {
            TsnetError::Ffi(TsnetFfiError::GoError(msg))
                if msg.contains("listener already open") =>
            {
                NetError::PortInUse(port)
            }
            _ => map_tsnet_error(err),
        })?;
        Ok(Box::new(TsnetMeshListener { inner: listener }))
    }

    async fn dial(&self, peer_addr: &str, port: u16) -> NetResult<Box<dyn AsyncMeshStream>> {
        let (_hostname, server) = self.current_node()?;
        let stream = server
            .dial(peer_addr, port, Some(self.dial_timeout))
            .await
            .map_err(|err| match &err {
                TsnetError::Ffi(TsnetFfiError::GoError(msg))
                    if msg.contains("connection refused") =>
                {
                    NetError::ConnectionRefused {
                        addr: peer_addr.to_string(),
                        port,
                    }
                }
                _ => map_tsnet_error(err),
            })?;
        Ok(Box::new(stream))
    }

    async fn whois(&self, remote_addr: SocketAddr) -> NetResult<PeerIdentity> {
        let (_hostname, server) = self.current_node()?;
        let raw = server.whois(remote_addr).await.map_err(map_tsnet_error)?;
        raw_whois_to_peer_identity(&raw, remote_addr)
    }

    async fn shutdown(&self) -> NetResult<()> {
        let _lifecycle_guard = self.lifecycle.lock().await;
        let removed = {
            let mut active = self
                .active
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            active.take()
        };
        if let Some(node) = removed {
            node.server.shutdown().await.map_err(map_tsnet_error)?;
        }
        Ok(())
    }
}

pub(crate) fn parse_ip_list(ips: &[String]) -> Vec<IpAddr> {
    ips.iter()
        .filter_map(|s| s.parse::<IpAddr>().ok())
        .collect()
}

pub(crate) fn detected_to_link_path(path: DetectedLinkPath) -> Option<LinkPath> {
    match path {
        DetectedLinkPath::Direct(addr) => Some(LinkPath::Direct(addr)),
        DetectedLinkPath::DerpRelay(region) => Some(LinkPath::DerpRelay { region }),
        DetectedLinkPath::Unknown => None,
    }
}

pub(crate) fn raw_peer_to_mesh_peer(raw: &RawPeerStatus) -> MeshPeer {
    MeshPeer {
        node_id: raw.id.clone(),
        hostname: raw.host_name.clone(),
        dns_name: (!raw.dns_name.is_empty()).then(|| raw.dns_name.clone()),
        tailnet_ips: raw.parsed_ips(),
        online: raw.online,
        link_path: detected_to_link_path(raw.detected_link_path()),
        tags: raw.tags.clone(),
    }
}

pub(crate) fn raw_status_to_mesh_status(
    raw: &RawTsnetStatus,
    fallback_hostname: &str,
) -> MeshStatus {
    let running = raw.backend_state == "Running";
    let auth_url = (!raw.auth_url.is_empty()).then(|| raw.auth_url.clone());
    let top_ips = parse_ip_list(&raw.tailscale_ips);

    let self_node = raw.self_node.as_ref().map(|self_peer| {
        let ips = if !self_peer.tailscale_ips.is_empty() {
            self_peer.parsed_ips()
        } else {
            top_ips.clone()
        };
        let hostname = if !self_peer.host_name.is_empty() {
            self_peer.host_name.clone()
        } else {
            fallback_hostname.to_string()
        };
        MeshNodeInfo {
            node_id: self_peer.id.clone(),
            hostname,
            tailnet_ips: ips,
            dns_name: (!self_peer.dns_name.is_empty()).then(|| self_peer.dns_name.clone()),
            auth_url: auth_url.clone(),
            online: running && self_peer.online,
        }
    });

    let peers = raw.peers.iter().map(raw_peer_to_mesh_peer).collect();

    MeshStatus {
        backend_state: raw.backend_state.clone(),
        running,
        self_node,
        auth_url,
        peers,
    }
}

pub(crate) fn raw_ping_to_link_quality(raw: &RawPingResult) -> LinkQuality {
    let path = detected_to_link_path(raw.detected_link_path()).unwrap_or(LinkPath::DerpRelay {
        region: "unknown".to_string(),
    });
    LinkQuality {
        path,
        rtt_ms: raw.latency_ms as f32,
    }
}

pub(crate) fn raw_whois_to_peer_identity(
    raw: &RawWhoIs,
    fallback_remote: SocketAddr,
) -> NetResult<PeerIdentity> {
    let tailnet_ip = raw
        .ip
        .parse::<IpAddr>()
        .ok()
        .or_else(|| parse_ip_list(&raw.tailscale_ips).into_iter().next())
        .unwrap_or_else(|| fallback_remote.ip());

    Ok(PeerIdentity {
        node_id: raw.node_id.clone(),
        hostname: raw.host_name.clone(),
        user_login: raw.login_name.clone(),
        tags: raw.tags.clone(),
        tailnet_ip,
    })
}

pub(crate) fn map_tsnet_error(err: TsnetError) -> NetError {
    match err {
        TsnetError::NotStarted => NetError::NotStarted,
        TsnetError::Io(io_err) => NetError::Io(io_err),
        TsnetError::Bridge(BridgeProtoError::Timeout) => {
            NetError::Timeout("loopback bridge handshake timed out".to_string())
        }
        TsnetError::Ffi(TsnetFfiError::GoError(msg)) => {
            let lower = msg.to_ascii_lowercase();
            if lower.contains("peer not found") {
                NetError::PeerNotFound(msg)
            } else if lower.contains("context deadline exceeded") || lower.contains("timed out") {
                NetError::Timeout(msg)
            } else {
                NetError::Backend(msg)
            }
        }
        other => NetError::Backend(other.to_string()),
    }
}
