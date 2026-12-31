use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::net::{TcpListener, TcpSocket};

use crate::{
    AsyncMeshStream, LinkPath, LinkQuality, MeshConfig, MeshListener, MeshNodeInfo, MeshPeer,
    MeshStatus, MeshTransport, NetError, PeerIdentity, Result,
};

#[derive(Debug, Clone)]
struct MockNodeEntry {
    identity: PeerIdentity,
    dns_name: Option<String>,
    online: bool,
    listeners: HashMap<u16, SocketAddr>,
}

#[derive(Debug, Default)]
struct MockHubState {
    next_ip_counter: u32,
    nodes: HashMap<String, MockNodeEntry>,
    /// Directed `(Some(from_node_id), target_ip)` or global `(None, target_ip)` link quality overrides.
    link_qualities: HashMap<(Option<String>, IpAddr), LinkQuality>,
    /// Pre-connect map from ephemeral loopback `local_addr` -> dialing peer's `PeerIdentity`.
    /// Inserted BEFORE `TcpSocket::connect()` so `accept()` never races with `dial()`.
    pending_conns: HashMap<SocketAddr, PeerIdentity>,
    /// Accepted connections indexed by synthetic Tailnet remote `SocketAddr` -> `PeerIdentity`.
    accepted_conns: HashMap<SocketAddr, PeerIdentity>,
}

/// Shared in-memory coordination hub backing one or more [`LocalMockTransport`] nodes
/// in the same process over real loopback TCP sockets.
#[derive(Debug, Default)]
pub struct MockMeshHub {
    state: Mutex<MockHubState>,
}

impl MockMeshHub {
    /// Creates a new empty `MockMeshHub`.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Configures the simulated [`LinkQuality`] reported when any node pings `target_ip`
    /// or lists peers.
    pub fn set_link_quality(&self, target_ip: IpAddr, quality: LinkQuality) {
        let mut guard = self.lock_state();
        guard.link_qualities.insert((None, target_ip), quality);
    }

    /// Configures the simulated [`LinkQuality`] reported when `from_node_id` pings `target_ip`.
    pub fn set_directed_link_quality(
        &self,
        from_node_id: impl Into<String>,
        target_ip: IpAddr,
        quality: LinkQuality,
    ) {
        let mut guard = self.lock_state();
        guard
            .link_qualities
            .insert((Some(from_node_id.into()), target_ip), quality);
    }

    /// Clears a previously configured global [`LinkQuality`] override for `target_ip`.
    pub fn clear_link_quality(&self, target_ip: IpAddr) {
        let mut guard = self.lock_state();
        guard.link_qualities.remove(&(None, target_ip));
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, MockHubState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn allocate_next_ip(state: &mut MockHubState) -> IpAddr {
        loop {
            state.next_ip_counter = state.next_ip_counter.saturating_add(1);
            let n = state.next_ip_counter;
            let third = ((n >> 8) & 0xff) as u8;
            let fourth = (n & 0xff) as u8;
            if fourth == 0 || fourth == 255 {
                continue;
            }
            let candidate = IpAddr::V4(Ipv4Addr::new(100, 64, third, fourth));
            let in_use = state
                .nodes
                .values()
                .any(|entry| entry.identity.tailnet_ip == candidate);
            if !in_use {
                return candidate;
            }
        }
    }

    fn resolve_quality(state: &MockHubState, from_node_id: &str, target_ip: IpAddr) -> LinkQuality {
        if let Some(q) = state
            .link_qualities
            .get(&(Some(from_node_id.to_string()), target_ip))
        {
            return q.clone();
        }
        if let Some(q) = state.link_qualities.get(&(None, target_ip)) {
            return q.clone();
        }
        LinkQuality {
            path: LinkPath::Direct(SocketAddr::new(target_ip, 41641)),
            rtt_ms: 0.5,
        }
    }

    fn find_node_by_addr<'a>(
        state: &'a MockHubState,
        peer_addr: &str,
    ) -> Option<&'a MockNodeEntry> {
        let trimmed = peer_addr.trim();
        let trimmed_no_dot = trimmed.trim_end_matches('.');

        if let Ok(ip) = trimmed.parse::<IpAddr>() {
            if let Some(entry) = state
                .nodes
                .values()
                .find(|entry| entry.identity.tailnet_ip == ip)
            {
                return Some(entry);
            }
        }

        state.nodes.values().find(|entry| {
            entry.identity.hostname.eq_ignore_ascii_case(trimmed_no_dot)
                || entry.identity.node_id == trimmed
                || entry
                    .dns_name
                    .as_deref()
                    .map(|dns| dns.trim_end_matches('.'))
                    .is_some_and(|dns| dns.eq_ignore_ascii_case(trimmed_no_dot))
        })
    }
}

#[derive(Debug, Default, Clone)]
struct IdentityOverrides {
    node_id: Option<String>,
    user_login: Option<String>,
    tags: Vec<String>,
    tailnet_ip: Option<IpAddr>,
    auth_url: Option<String>,
}

#[derive(Debug, Clone)]
struct StartedNodeState {
    identity: PeerIdentity,
    dns_name: Option<String>,
    auth_url: Option<String>,
}

/// Deterministic loopback TCP [`MeshTransport`] implementation backed by [`MockMeshHub`].
///
/// Multiple `LocalMockTransport` instances sharing the same `Arc<MockMeshHub>` can discover
/// one another via `peers()`, check simulated P2P/DERP paths via `ping()`, establish real
/// loopback TCP streams (`TCP_NODELAY`) via `listen()` / `dial()`, and verify peer identities
/// via `whois()`.
#[derive(Debug)]
pub struct LocalMockTransport {
    hub: Arc<MockMeshHub>,
    overrides: IdentityOverrides,
    local: Mutex<Option<StartedNodeState>>,
}

impl LocalMockTransport {
    /// Creates a new `LocalMockTransport` attached to `hub`.
    pub fn new(hub: Arc<MockMeshHub>) -> Self {
        Self {
            hub,
            overrides: IdentityOverrides::default(),
            local: Mutex::new(None),
        }
    }

    /// Creates a `LocalMockTransport` pre-configured with a specific [`PeerIdentity`].
    pub fn with_identity(hub: Arc<MockMeshHub>, identity: PeerIdentity) -> Self {
        Self {
            hub,
            overrides: IdentityOverrides {
                node_id: Some(identity.node_id),
                user_login: Some(identity.user_login),
                tags: identity.tags,
                tailnet_ip: Some(identity.tailnet_ip),
                auth_url: None,
            },
            local: Mutex::new(None),
        }
    }

    /// Overrides the generated `node_id`.
    pub fn with_node_id(mut self, node_id: impl Into<String>) -> Self {
        self.overrides.node_id = Some(node_id.into());
        self
    }

    /// Overrides the `user_login` reported by `whois()`.
    pub fn with_user_login(mut self, user_login: impl Into<String>) -> Self {
        self.overrides.user_login = Some(user_login.into());
        self
    }

    /// Configures ACL tags reported in `peers()` and `whois()`.
    pub fn with_tags<I, S>(mut self, tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.overrides.tags = tags.into_iter().map(Into::into).collect();
        self
    }

    /// Overrides the assigned Tailnet IP address.
    pub fn with_tailnet_ip(mut self, ip: IpAddr) -> Self {
        self.overrides.tailnet_ip = Some(ip);
        self
    }

    /// Simulates a node awaiting interactive login at `auth_url`.
    pub fn with_auth_url(mut self, auth_url: impl Into<String>) -> Self {
        self.overrides.auth_url = Some(auth_url.into());
        self
    }

    fn current_state(&self) -> Result<StartedNodeState> {
        let guard = self
            .local
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clone().ok_or(NetError::NotStarted)
    }

    fn build_peers_list(hub_state: &MockHubState, self_node_id: &str) -> Vec<MeshPeer> {
        let mut peers: Vec<MeshPeer> = hub_state
            .nodes
            .values()
            .filter(|entry| entry.identity.node_id != self_node_id)
            .map(|entry| {
                let quality = MockMeshHub::resolve_quality(
                    hub_state,
                    self_node_id,
                    entry.identity.tailnet_ip,
                );
                MeshPeer {
                    node_id: entry.identity.node_id.clone(),
                    hostname: entry.identity.hostname.clone(),
                    dns_name: entry.dns_name.clone(),
                    tailnet_ips: vec![entry.identity.tailnet_ip],
                    online: entry.online,
                    link_path: if entry.online {
                        Some(quality.path)
                    } else {
                        None
                    },
                    tags: entry.identity.tags.clone(),
                }
            })
            .collect();
        peers.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        peers
    }
}

/// Loopback TCP listener returned by [`LocalMockTransport::listen`].
#[derive(Debug)]
pub struct MockMeshListener {
    hub: Arc<MockMeshHub>,
    node_id: String,
    logical_port: u16,
    inner: TcpListener,
}

impl Drop for MockMeshListener {
    fn drop(&mut self) {
        let mut hub_state = self.hub.lock_state();
        if let Some(node) = hub_state.nodes.get_mut(&self.node_id) {
            node.listeners.remove(&self.logical_port);
        }
    }
}

#[async_trait]
impl MeshListener for MockMeshListener {
    async fn accept(&self) -> Result<(Box<dyn AsyncMeshStream>, SocketAddr)> {
        let (stream, peer_os_addr) = self.inner.accept().await?;
        stream.set_nodelay(true)?;

        let remote_addr = {
            let mut hub_state = self.hub.lock_state();
            if let Some(identity) = hub_state.pending_conns.remove(&peer_os_addr) {
                let tailnet_remote = SocketAddr::new(identity.tailnet_ip, peer_os_addr.port());
                hub_state.accepted_conns.insert(tailnet_remote, identity);
                tailnet_remote
            } else {
                peer_os_addr
            }
        };

        Ok((Box::new(stream), remote_addr))
    }

    fn local_port(&self) -> u16 {
        self.logical_port
    }
}

#[async_trait]
impl MeshTransport for LocalMockTransport {
    async fn start(&self, cfg: MeshConfig) -> Result<MeshNodeInfo> {
        let hostname = cfg.hostname.trim();
        if hostname.is_empty() {
            return Err(NetError::InvalidConfig(
                "hostname must not be empty".to_string(),
            ));
        }

        let mut local_guard = self
            .local
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if local_guard.is_some() {
            return Err(NetError::AlreadyStarted);
        }

        let mut hub_state = self.hub.lock_state();
        let tailnet_ip = match self.overrides.tailnet_ip {
            Some(ip) => ip,
            None => MockMeshHub::allocate_next_ip(&mut hub_state),
        };
        let node_id = match &self.overrides.node_id {
            Some(id) => id.clone(),
            None => format!("mock-node-{}", hub_state.nodes.len() + 1),
        };
        if hub_state.nodes.contains_key(&node_id) {
            return Err(NetError::InvalidConfig(format!(
                "mock node_id '{node_id}' is already registered in hub"
            )));
        }

        let user_login = self
            .overrides
            .user_login
            .clone()
            .unwrap_or_else(|| "mock-user@tailcable.local".to_string());
        let dns_name = Some(format!("{hostname}.mock.ts.net."));
        let online = self.overrides.auth_url.is_none();

        let identity = PeerIdentity {
            node_id: node_id.clone(),
            hostname: hostname.to_string(),
            user_login,
            tags: self.overrides.tags.clone(),
            tailnet_ip,
        };

        hub_state.nodes.insert(
            node_id.clone(),
            MockNodeEntry {
                identity: identity.clone(),
                dns_name: dns_name.clone(),
                online,
                listeners: HashMap::new(),
            },
        );

        let started = StartedNodeState {
            identity: identity.clone(),
            dns_name: dns_name.clone(),
            auth_url: self.overrides.auth_url.clone(),
        };
        *local_guard = Some(started);

        Ok(MeshNodeInfo {
            node_id,
            hostname: identity.hostname,
            tailnet_ips: vec![tailnet_ip],
            dns_name,
            auth_url: self.overrides.auth_url.clone(),
            online,
        })
    }

    async fn status(&self) -> Result<MeshStatus> {
        let local_opt = {
            let guard = self
                .local
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.clone()
        };

        let Some(local) = local_opt else {
            return Ok(MeshStatus {
                backend_state: "Stopped".to_string(),
                running: false,
                self_node: None,
                auth_url: None,
                peers: Vec::new(),
            });
        };

        let hub_state = self.hub.lock_state();
        let peers = Self::build_peers_list(&hub_state, &local.identity.node_id);
        let online = local.auth_url.is_none();
        let backend_state = if online {
            "Running".to_string()
        } else {
            "NeedsLogin".to_string()
        };

        Ok(MeshStatus {
            backend_state,
            running: online,
            self_node: Some(MeshNodeInfo {
                node_id: local.identity.node_id,
                hostname: local.identity.hostname,
                tailnet_ips: vec![local.identity.tailnet_ip],
                dns_name: local.dns_name,
                auth_url: local.auth_url.clone(),
                online,
            }),
            auth_url: local.auth_url,
            peers,
        })
    }

    async fn peers(&self) -> Result<Vec<MeshPeer>> {
        let local = self.current_state()?;
        let hub_state = self.hub.lock_state();
        Ok(Self::build_peers_list(&hub_state, &local.identity.node_id))
    }

    async fn ping(&self, target_ip: IpAddr) -> Result<LinkQuality> {
        let local = self.current_state()?;
        let hub_state = self.hub.lock_state();

        let target_exists = hub_state
            .nodes
            .values()
            .any(|entry| entry.online && entry.identity.tailnet_ip == target_ip);
        if !target_exists {
            return Err(NetError::PeerNotFound(target_ip.to_string()));
        }

        Ok(MockMeshHub::resolve_quality(
            &hub_state,
            &local.identity.node_id,
            target_ip,
        ))
    }

    async fn listen(&self, port: u16) -> Result<Box<dyn MeshListener>> {
        let local = self.current_state()?;
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
        let os_addr = listener.local_addr()?;
        let logical_port = if port == 0 { os_addr.port() } else { port };

        {
            let mut hub_state = self.hub.lock_state();
            let node = hub_state
                .nodes
                .get_mut(&local.identity.node_id)
                .ok_or(NetError::NotStarted)?;
            if node.listeners.contains_key(&logical_port) {
                return Err(NetError::PortInUse(logical_port));
            }
            node.listeners.insert(logical_port, os_addr);
        }

        Ok(Box::new(MockMeshListener {
            hub: Arc::clone(&self.hub),
            node_id: local.identity.node_id,
            logical_port,
            inner: listener,
        }))
    }

    async fn dial(&self, peer_addr: &str, port: u16) -> Result<Box<dyn AsyncMeshStream>> {
        let local = self.current_state()?;
        let target_os_addr = {
            let hub_state = self.hub.lock_state();
            let target = MockMeshHub::find_node_by_addr(&hub_state, peer_addr)
                .filter(|entry| entry.online)
                .ok_or_else(|| NetError::PeerNotFound(peer_addr.to_string()))?;

            target
                .listeners
                .get(&port)
                .copied()
                .ok_or_else(|| NetError::ConnectionRefused {
                    addr: peer_addr.to_string(),
                    port,
                })?
        };

        // Bind an ephemeral loopback socket first and register its local SocketAddr in the hub
        // BEFORE initiating TCP connect so MockMeshListener::accept() always observes the
        // dialing peer's identity deterministically with zero race window.
        let socket = TcpSocket::new_v4()?;
        socket.bind(SocketAddr::from(([127, 0, 0, 1], 0)))?;
        let client_os_addr = socket.local_addr()?;

        {
            let mut hub_state = self.hub.lock_state();
            hub_state
                .pending_conns
                .insert(client_os_addr, local.identity.clone());
        }

        let stream = match socket.connect(target_os_addr).await {
            Ok(stream) => stream,
            Err(err) => {
                let mut hub_state = self.hub.lock_state();
                hub_state.pending_conns.remove(&client_os_addr);
                return Err(NetError::Io(err));
            }
        };
        stream.set_nodelay(true)?;
        Ok(Box::new(stream))
    }

    async fn whois(&self, remote_addr: SocketAddr) -> Result<PeerIdentity> {
        let _local = self.current_state()?;
        let hub_state = self.hub.lock_state();

        if let Some(identity) = hub_state.accepted_conns.get(&remote_addr) {
            return Ok(identity.clone());
        }
        if let Some(identity) = hub_state.pending_conns.get(&remote_addr) {
            return Ok(identity.clone());
        }
        if let Some(entry) = hub_state
            .nodes
            .values()
            .find(|entry| entry.identity.tailnet_ip == remote_addr.ip())
        {
            return Ok(entry.identity.clone());
        }

        Err(NetError::PeerNotFound(remote_addr.to_string()))
    }

    async fn shutdown(&self) -> Result<()> {
        let prev = {
            let mut guard = self
                .local
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take()
        };

        if let Some(local) = prev {
            let mut hub_state = self.hub.lock_state();
            if let Some(node) = hub_state.nodes.get_mut(&local.identity.node_id) {
                node.online = false;
                node.listeners.clear();
            }
            hub_state
                .accepted_conns
                .retain(|_, id| id.node_id != local.identity.node_id);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[tokio::test]
    async fn two_mock_nodes_discover_dial_transfer_ping_and_whois() {
        let hub = MockMeshHub::new();

        let node_a = LocalMockTransport::new(Arc::clone(&hub))
            .with_node_id("node-host-a")
            .with_user_login("lab@example.com")
            .with_tags(["tag:usb-host"]);

        let node_b = LocalMockTransport::new(Arc::clone(&hub))
            .with_node_id("node-client-b")
            .with_user_login("dev@example.com")
            .with_tags(["tag:flasher", "tag:macos"]);

        // Status before start reports stopped cleanly
        let pre_status = node_a.status().await.expect("status before start");
        assert!(!pre_status.running);
        assert_eq!(pre_status.backend_state, "Stopped");

        let info_a = node_a
            .start(MeshConfig::new("lab-host-a", "/tmp/tailcable-a"))
            .await
            .expect("start A");
        let info_b = node_b
            .start(MeshConfig::new("dev-macbook", "/tmp/tailcable-b"))
            .await
            .expect("start B");

        assert!(info_a.online);
        assert!(info_b.online);
        assert_ne!(info_a.tailnet_ips[0], info_b.tailnet_ips[0]);

        // Peer discovery in both directions
        let peers_seen_by_b = node_b.peers().await.expect("peers B");
        assert_eq!(peers_seen_by_b.len(), 1);
        assert_eq!(peers_seen_by_b[0].hostname, "lab-host-a");
        assert_eq!(peers_seen_by_b[0].tags, vec!["tag:usb-host"]);
        assert!(peers_seen_by_b[0]
            .link_path
            .as_ref()
            .is_some_and(LinkPath::is_direct));

        // Ping default Direct P2P, then simulated DERP relay override
        let direct_ping = node_b
            .ping(info_a.tailnet_ips[0])
            .await
            .expect("direct ping");
        assert!(direct_ping.is_direct());
        assert!(direct_ping.rtt_ms < 5.0);

        hub.set_link_quality(
            info_a.tailnet_ips[0],
            LinkQuality {
                path: LinkPath::DerpRelay {
                    region: "tok".to_string(),
                },
                rtt_ms: 48.5,
            },
        );
        let derp_ping = node_b.ping(info_a.tailnet_ips[0]).await.expect("derp ping");
        assert!(!derp_ping.is_direct());
        assert_eq!(derp_ping.path.derp_region(), Some("tok"));
        assert!((derp_ping.rtt_ms - 48.5).abs() < f32::EPSILON);

        // Node A listens on virtual Tailnet port 32410; Node B dials by hostname
        let listener = node_a.listen(32410).await.expect("listen A");
        assert_eq!(listener.local_port(), 32410);

        // Duplicate listen on same port fails with PortInUse
        assert!(matches!(
            node_a.listen(32410).await,
            Err(NetError::PortInUse(32410))
        ));

        let accept_task = tokio::spawn(async move {
            let (mut stream, remote_addr) = listener.accept().await.expect("accept");
            let mut buf = [0u8; 16];
            let n = stream.read(&mut buf).await.expect("server read");
            stream
                .write_all(&buf[..n])
                .await
                .expect("server echo write");
            stream.flush().await.expect("server flush");
            (remote_addr, buf[..n].to_vec())
        });

        let mut client_stream = node_b
            .dial("lab-host-a", 32410)
            .await
            .expect("dial by hostname");
        client_stream
            .write_all(b"tailcable-ping")
            .await
            .expect("client write");
        client_stream.flush().await.expect("client flush");

        let mut reply = [0u8; 14];
        client_stream
            .read_exact(&mut reply)
            .await
            .expect("client read echo");
        assert_eq!(&reply, b"tailcable-ping");

        let (remote_addr, received) = accept_task.await.expect("accept task");
        assert_eq!(received, b"tailcable-ping");
        assert_eq!(remote_addr.ip(), info_b.tailnet_ips[0]);

        // WhoIs resolves exact peer identity including user_login, hostname, tags, and Tailnet IP
        let whois = node_a.whois(remote_addr).await.expect("whois");
        assert_eq!(whois.node_id, "node-client-b");
        assert_eq!(whois.hostname, "dev-macbook");
        assert_eq!(whois.user_login, "dev@example.com");
        assert_eq!(whois.tags, vec!["tag:flasher", "tag:macos"]);
        assert_eq!(whois.tailnet_ip, info_b.tailnet_ips[0]);

        // Dialing by Tailnet IP after dropping previous listener is refused cleanly
        assert!(matches!(
            node_b.dial(&info_a.tailnet_ips[0].to_string(), 32410).await,
            Err(NetError::ConnectionRefused { port: 32410, .. })
        ));

        // Re-listen on 32410 succeeds after old listener was dropped
        let listener2 = node_a.listen(32410).await.expect("re-listen A");
        let accept_ip = tokio::spawn(async move { listener2.accept().await });
        let _stream_by_ip = node_b
            .dial(&info_a.tailnet_ips[0].to_string(), 32410)
            .await
            .expect("dial by tailnet ip");
        let (_srv_stream, remote_addr2) = accept_ip.await.expect("join").expect("accept2");
        assert_eq!(remote_addr2.ip(), info_b.tailnet_ips[0]);

        // Shutdown takes node A offline
        node_a.shutdown().await.expect("shutdown A");
        assert!(matches!(
            node_b.dial("lab-host-a", 32410).await,
            Err(NetError::PeerNotFound(_))
        ));
        assert!(matches!(
            node_b.ping(info_a.tailnet_ips[0]).await,
            Err(NetError::PeerNotFound(_))
        ));
    }

    #[tokio::test]
    async fn mock_transport_supports_custom_identity_and_interactive_auth_url() {
        let hub = MockMeshHub::new();
        let custom_ip = IpAddr::V4(Ipv4Addr::new(100, 100, 1, 42));
        let custom_identity = PeerIdentity {
            node_id: "custom-1".to_string(),
            hostname: "ignored-in-cfg".to_string(),
            user_login: "ops@corp.example".to_string(),
            tags: vec!["tag:ci".to_string()],
            tailnet_ip: custom_ip,
        };

        let node = LocalMockTransport::with_identity(Arc::clone(&hub), custom_identity)
            .with_auth_url("https://login.tailscale.com/a/mock-token");

        let info = node
            .start(
                MeshConfig::new("ci-runner", "/tmp/ci-state")
                    .with_control_url("https://hs.corp.example")
                    .with_ephemeral(true),
            )
            .await
            .expect("start");

        assert!(!info.online);
        assert_eq!(info.tailnet_ips, vec![custom_ip]);
        assert_eq!(
            info.auth_url.as_deref(),
            Some("https://login.tailscale.com/a/mock-token")
        );

        let status = node.status().await.expect("status");
        assert_eq!(status.backend_state, "NeedsLogin");
        assert!(!status.running);
        assert_eq!(
            status.auth_url.as_deref(),
            Some("https://login.tailscale.com/a/mock-token")
        );

        // Double start returns AlreadyStarted
        assert!(matches!(
            node.start(MeshConfig::new("ci-runner", "/tmp/ci-state"))
                .await,
            Err(NetError::AlreadyStarted)
        ));

        // Direct whois fallback lookup by Tailnet IP works
        let whois = node
            .whois(SocketAddr::new(custom_ip, 55555))
            .await
            .expect("whois by ip");
        assert_eq!(whois.user_login, "ops@corp.example");
        assert_eq!(whois.tags, vec!["tag:ci"]);
    }

    #[tokio::test]
    async fn mock_transport_validates_lifecycle_and_directed_link_quality() {
        let hub = MockMeshHub::new();
        let node_a = LocalMockTransport::new(Arc::clone(&hub)).with_node_id("a");
        let node_b = LocalMockTransport::new(Arc::clone(&hub)).with_node_id("b");
        let node_c = LocalMockTransport::new(Arc::clone(&hub)).with_node_id("c");

        // Operations before start fail with NotStarted
        assert!(matches!(node_a.peers().await, Err(NetError::NotStarted)));
        assert!(matches!(
            node_a.listen(32400).await,
            Err(NetError::NotStarted)
        ));
        assert!(matches!(
            node_a.dial("b", 32400).await,
            Err(NetError::NotStarted)
        ));

        // Blank hostname rejected
        assert!(matches!(
            node_a.start(MeshConfig::new("   ", "/tmp/a")).await,
            Err(NetError::InvalidConfig(_))
        ));

        let info_a = node_a
            .start(MeshConfig::new("node-a", "/tmp/a"))
            .await
            .expect("start a");
        let _info_b = node_b
            .start(MeshConfig::new("node-b", "/tmp/b"))
            .await
            .expect("start b");
        let _info_c = node_c
            .start(MeshConfig::new("node-c", "/tmp/c"))
            .await
            .expect("start c");

        // Directed link quality overrides only for b -> a while c -> a remains Direct
        hub.set_directed_link_quality(
            "b",
            info_a.tailnet_ips[0],
            LinkQuality {
                path: LinkPath::DerpRelay {
                    region: "sin".to_string(),
                },
                rtt_ms: 85.0,
            },
        );

        let q_ba = node_b.ping(info_a.tailnet_ips[0]).await.expect("b->a");
        let q_ca = node_c.ping(info_a.tailnet_ips[0]).await.expect("c->a");
        assert_eq!(q_ba.path.derp_region(), Some("sin"));
        assert!(q_ca.is_direct());

        // Dialing by DNS name (with or without trailing dot) works
        let listener = node_a.listen(0).await.expect("ephemeral listen");
        let bound_port = listener.local_port();
        assert_ne!(bound_port, 0);

        let accept = tokio::spawn(async move { listener.accept().await });
        let mut s = node_b
            .dial("node-a.mock.ts.net", bound_port)
            .await
            .expect("dial by dns");
        s.write_all(b"ok").await.expect("write");
        let (mut srv, remote) = accept.await.expect("join").expect("accept");
        let mut buf = [0u8; 2];
        srv.read_exact(&mut buf).await.expect("read");
        assert_eq!(&buf, b"ok");
        assert_eq!(
            node_a.whois(remote).await.expect("whois").hostname,
            "node-b"
        );

        // Shutdown is idempotent
        node_a.shutdown().await.expect("shutdown 1");
        node_a.shutdown().await.expect("shutdown 2");
    }

    #[test]
    fn mesh_status_and_link_path_json_round_trip() {
        let status = MeshStatus {
            backend_state: "Running".into(),
            running: true,
            self_node: Some(MeshNodeInfo {
                node_id: "n1".into(),
                hostname: "lab-host-a".into(),
                tailnet_ips: vec![IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))],
                dns_name: Some("lab-host-a.ts.net.".into()),
                auth_url: None,
                online: true,
            }),
            auth_url: None,
            peers: vec![
                MeshPeer {
                    node_id: "n2".into(),
                    hostname: "dev-macbook".into(),
                    dns_name: None,
                    tailnet_ips: vec![IpAddr::V4(Ipv4Addr::new(100, 64, 0, 2))],
                    online: true,
                    link_path: Some(LinkPath::Direct(SocketAddr::from((
                        [198, 51, 100, 9],
                        41641,
                    )))),
                    tags: vec!["tag:flasher".into()],
                },
                MeshPeer {
                    node_id: "n3".into(),
                    hostname: "win-flasher".into(),
                    dns_name: None,
                    tailnet_ips: vec![IpAddr::V4(Ipv4Addr::new(100, 64, 0, 3))],
                    online: true,
                    link_path: Some(LinkPath::DerpRelay {
                        region: "tok".into(),
                    }),
                    tags: vec![],
                },
                MeshPeer {
                    node_id: "n4".into(),
                    hostname: "lan-bench".into(),
                    dns_name: Some("lan-bench.local".into()),
                    tailnet_ips: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42))],
                    online: true,
                    link_path: Some(LinkPath::LanDirect(SocketAddr::from((
                        [192, 168, 1, 42],
                        32410,
                    )))),
                    tags: vec!["lan:paired".into()],
                },
            ],
        };

        let json = serde_json::to_string(&status).expect("serialize MeshStatus");
        let parsed: MeshStatus = serde_json::from_str(&json).expect("deserialize MeshStatus");
        assert_eq!(parsed, status);
    }
}
