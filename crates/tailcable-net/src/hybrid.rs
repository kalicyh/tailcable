//! Hybrid LAN + Tailscale [`MeshTransport`] router.
//!
//! Starts [`LanTransport`] immediately for sub-millisecond Gigabit LAN sharing (completing
//! startup in milliseconds even if Tailscale is slow, offline, or awaiting interactive login),
//! boots Tailscale asynchronously in the background, dynamically attaches Tailscale listeners
//! once ready, merges discovered/paired peers preferring [`LinkPath::LanDirect`], and dials
//! paired LAN peers directly over LAN with transparent Tailscale fallback.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::lan::LanTransport;
use crate::{
    AsyncMeshStream, LinkQuality, MeshConfig, MeshListener, MeshNodeInfo, MeshPeer, MeshStatus,
    MeshTransport, NetError, PeerIdentity, Result,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransportOrigin {
    Lan,
    Tailscale,
}

const MAX_WHOIS_ROUTE_ENTRIES: usize = 4096;

/// Composite [`MeshTransport`] combining an always-ready [`LanTransport`] with an optional
/// Tailscale/Headscale [`MeshTransport`] started asynchronously in the background.
pub struct HybridTransport {
    lan: Arc<LanTransport>,
    tailscale: Option<Arc<dyn MeshTransport>>,
    whois_routes: Arc<Mutex<HashMap<SocketAddr, TransportOrigin>>>,
    ts_auth_url: Arc<Mutex<Option<String>>>,
    ts_ready_tx: watch::Sender<bool>,
    _ts_ready_rx: watch::Receiver<bool>,
    ts_start_task: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for HybridTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HybridTransport")
            .field("lan", &self.lan)
            .field("has_tailscale", &self.tailscale.is_some())
            .finish()
    }
}

impl Drop for HybridTransport {
    fn drop(&mut self) {
        if let Some(task) = self
            .ts_start_task
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            task.abort();
        }
    }
}

impl HybridTransport {
    /// Creates a `HybridTransport` combining `lan` with an optional `tailscale` transport.
    pub fn new(lan: Arc<LanTransport>, tailscale: Option<Arc<dyn MeshTransport>>) -> Self {
        let (ts_ready_tx, ts_ready_rx) = watch::channel(false);
        Self {
            lan,
            tailscale,
            whois_routes: Arc::new(Mutex::new(HashMap::new())),
            ts_auth_url: Arc::new(Mutex::new(None)),
            ts_ready_tx,
            _ts_ready_rx: ts_ready_rx,
            ts_start_task: Mutex::new(None),
        }
    }

    /// Returns the underlying [`LanTransport`].
    pub fn lan(&self) -> &Arc<LanTransport> {
        &self.lan
    }

    /// Returns the optional underlying Tailscale [`MeshTransport`].
    pub fn tailscale(&self) -> Option<&Arc<dyn MeshTransport>> {
        self.tailscale.as_ref()
    }

    /// Subscribes to Tailscale background startup readiness notifications.
    pub fn subscribe_tailscale_ready(&self) -> watch::Receiver<bool> {
        self.ts_ready_tx.subscribe()
    }

    fn merge_peers(lan_peers: Vec<MeshPeer>, ts_peers: Vec<MeshPeer>) -> Vec<MeshPeer> {
        let mut merged: Vec<MeshPeer> = Vec::with_capacity(lan_peers.len() + ts_peers.len());
        let mut idx_by_id: HashMap<String, usize> = HashMap::new();
        let mut idx_by_host: HashMap<String, usize> = HashMap::new();

        for lan_peer in lan_peers {
            let idx = merged.len();
            idx_by_id.insert(lan_peer.node_id.clone(), idx);
            idx_by_host.insert(lan_peer.hostname.to_ascii_lowercase(), idx);
            merged.push(lan_peer);
        }

        for ts_peer in ts_peers {
            let host_key = ts_peer.hostname.to_ascii_lowercase();
            let existing_idx = idx_by_id
                .get(&ts_peer.node_id)
                .copied()
                .or_else(|| idx_by_host.get(&host_key).copied());

            if let Some(idx) = existing_idx {
                let existing = &mut merged[idx];
                if !existing.online && ts_peer.online {
                    // An unreachable LAN entry must never mask an online Tailscale peer or
                    // override Tailscale's active link_path.
                    let mut chosen = ts_peer;
                    for ip in &existing.tailnet_ips {
                        if !chosen.tailnet_ips.contains(ip) {
                            chosen.tailnet_ips.push(*ip);
                        }
                    }
                    for tag in &existing.tags {
                        if !chosen.tags.contains(tag) {
                            chosen.tags.push(tag.clone());
                        }
                    }
                    *existing = chosen;
                    idx_by_id.insert(existing.node_id.clone(), idx);
                    idx_by_host.insert(existing.hostname.to_ascii_lowercase(), idx);
                } else if existing.online {
                    // Online LAN peer keeps priority (LanDirect); enrich with Tailscale IPs/tags.
                    for ip in ts_peer.tailnet_ips {
                        if !existing.tailnet_ips.contains(&ip) {
                            existing.tailnet_ips.push(ip);
                        }
                    }
                    for tag in ts_peer.tags {
                        if !existing.tags.contains(&tag) {
                            existing.tags.push(tag);
                        }
                    }
                } else {
                    // Both LAN and Tailscale are offline: preserve online == false & link_path == None.
                    existing.link_path = None;
                    for ip in ts_peer.tailnet_ips {
                        if !existing.tailnet_ips.contains(&ip) {
                            existing.tailnet_ips.push(ip);
                        }
                    }
                    for tag in ts_peer.tags {
                        if !existing.tags.contains(&tag) {
                            existing.tags.push(tag);
                        }
                    }
                }
            } else {
                let idx = merged.len();
                idx_by_id.insert(ts_peer.node_id.clone(), idx);
                idx_by_host.insert(host_key, idx);
                merged.push(ts_peer);
            }
        }

        merged.sort_by(|a, b| a.hostname.cmp(&b.hostname).then(a.node_id.cmp(&b.node_id)));
        merged
    }
}

struct HybridMeshListener {
    local_port: u16,
    rx: tokio::sync::Mutex<mpsc::Receiver<(Box<dyn AsyncMeshStream>, SocketAddr)>>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for HybridMeshListener {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

#[async_trait]
impl MeshListener for HybridMeshListener {
    async fn accept(&self) -> Result<(Box<dyn AsyncMeshStream>, SocketAddr)> {
        let mut rx = self.rx.lock().await;
        rx.recv().await.ok_or_else(|| {
            NetError::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "hybrid listener closed",
            ))
        })
    }

    fn local_port(&self) -> u16 {
        self.local_port
    }
}

#[async_trait]
impl MeshTransport for HybridTransport {
    async fn start(&self, cfg: MeshConfig) -> Result<MeshNodeInfo> {
        // Start LAN transport immediately so local pairing, Gigabit sharing, and IPC come online
        // in milliseconds regardless of Tailscale network reachability or login state.
        let lan_info = self.lan.start(cfg.clone()).await?;

        {
            let mut auth_guard = self
                .ts_auth_url
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *auth_guard = None;
        }
        self.ts_ready_tx.send_replace(false);

        if let Some(ts) = self.tailscale.as_ref().map(Arc::clone) {
            let ts_auth_url = Arc::clone(&self.ts_auth_url);
            let ts_ready_tx = self.ts_ready_tx.clone();
            let task = tokio::spawn(async move {
                match ts.start(cfg).await {
                    Ok(ts_info) => {
                        if let Some(url) = ts_info.auth_url {
                            let mut guard = ts_auth_url
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            *guard = Some(url);
                        }
                        ts_ready_tx.send_replace(true);
                    }
                    Err(NetError::AuthRequired { auth_url }) => {
                        {
                            let mut guard = ts_auth_url
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            *guard = Some(auth_url);
                        }
                        ts_ready_tx.send_replace(true);
                    }
                    Err(err) => {
                        warn!(
                            error = %err,
                            "Tailscale background startup failed in hybrid mode; LAN transport remains active"
                        );
                    }
                }
            });

            let mut task_guard = self
                .ts_start_task
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(prev) = task_guard.replace(task) {
                prev.abort();
            }
        }

        Ok(lan_info)
    }

    async fn status(&self) -> Result<MeshStatus> {
        let lan_status = self.lan.status().await?;
        let ts_status = match &self.tailscale {
            Some(ts) => ts.status().await.ok(),
            None => None,
        };

        let cached_auth_url = {
            let mut guard = self
                .ts_auth_url
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // Clear cached auth_url once Tailscale finishes signing in.
            if ts_status
                .as_ref()
                .is_some_and(|s| s.running && s.auth_url.is_none())
            {
                *guard = None;
            }
            guard.clone()
        };

        let Some(ts) = ts_status else {
            let mut status = lan_status;
            if status.auth_url.is_none() {
                status.auth_url = cached_auth_url.clone();
            }
            if let Some(self_node) = status.self_node.as_mut() {
                if self_node.auth_url.is_none() {
                    self_node.auth_url = cached_auth_url;
                }
            }
            return Ok(status);
        };

        let merged_peers = Self::merge_peers(lan_status.peers, ts.peers);
        let running = lan_status.running || ts.running;
        let auth_url = ts.auth_url.or(cached_auth_url).or(lan_status.auth_url);

        let self_node = match (ts.self_node, lan_status.self_node) {
            (Some(mut ts_node), Some(lan_node)) => {
                // Preserve non-empty LAN node_id and configured hostname while Tailscale is
                // still Stopped/NeedsLogin (when tsnet may report empty node_id or OS default name).
                if ts_node.node_id.trim().is_empty() {
                    ts_node.node_id = lan_node.node_id;
                }
                if !ts_node.online || ts_node.hostname.trim().is_empty() {
                    ts_node.hostname = lan_node.hostname;
                }
                for ip in lan_node.tailnet_ips {
                    if !ts_node.tailnet_ips.contains(&ip) {
                        ts_node.tailnet_ips.push(ip);
                    }
                }
                if ts_node.dns_name.is_none() {
                    ts_node.dns_name = lan_node.dns_name;
                }
                ts_node.online = ts_node.online || lan_node.online;
                ts_node.auth_url = auth_url.clone();
                Some(ts_node)
            }
            (Some(mut ts_node), None) => {
                ts_node.auth_url = auth_url.clone();
                Some(ts_node)
            }
            (None, Some(mut lan_node)) => {
                lan_node.auth_url = auth_url.clone();
                Some(lan_node)
            }
            (None, None) => None,
        };

        let backend_state = if ts.running {
            ts.backend_state
        } else if lan_status.running {
            "Running".to_string()
        } else {
            lan_status.backend_state
        };

        Ok(MeshStatus {
            backend_state,
            running,
            self_node,
            auth_url,
            peers: merged_peers,
        })
    }

    async fn peers(&self) -> Result<Vec<MeshPeer>> {
        let lan_peers = self.lan.peers().await?;
        let ts_peers = match &self.tailscale {
            Some(ts) => ts.peers().await.unwrap_or_default(),
            None => Vec::new(),
        };
        Ok(Self::merge_peers(lan_peers, ts_peers))
    }

    async fn ping(&self, target_ip: IpAddr) -> Result<LinkQuality> {
        if self.lan.has_paired_ip(target_ip) {
            return self.lan.ping(target_ip).await;
        }
        if let Some(ts) = &self.tailscale {
            return ts.ping(target_ip).await;
        }
        Err(NetError::PeerNotFound(target_ip.to_string()))
    }

    async fn listen(&self, port: u16) -> Result<Box<dyn MeshListener>> {
        let lan_listener = self.lan.listen(port).await?;
        let local_port = lan_listener.local_port();

        let (tx, rx) = mpsc::channel::<(Box<dyn AsyncMeshStream>, SocketAddr)>(128);
        let mut tasks = Vec::new();

        tasks.push(spawn_listener_forwarder(
            lan_listener,
            TransportOrigin::Lan,
            Arc::clone(&self.whois_routes),
            tx.clone(),
        ));

        if let Some(ts) = self.tailscale.as_ref().map(Arc::clone) {
            let mut ts_ready_rx = self.ts_ready_tx.subscribe();
            let whois_routes = Arc::clone(&self.whois_routes);
            tasks.push(tokio::spawn(async move {
                // Attach Tailscale listener immediately if ready, or dynamically as soon as
                // background Tailscale startup completes.
                while !*ts_ready_rx.borrow() {
                    if ts_ready_rx.changed().await.is_err() {
                        return;
                    }
                }
                match ts.listen(local_port).await {
                    Ok(ts_listener) => {
                        forward_listener_loop(
                            ts_listener,
                            TransportOrigin::Tailscale,
                            whois_routes,
                            tx,
                        )
                        .await;
                    }
                    Err(err) => {
                        debug!(
                            port = local_port,
                            error = %err,
                            "Tailscale listener skipped in hybrid mode (LAN listener active)"
                        );
                    }
                }
            }));
        }

        Ok(Box::new(HybridMeshListener {
            local_port,
            rx: tokio::sync::Mutex::new(rx),
            tasks,
        }))
    }

    async fn dial(&self, peer_addr: &str, port: u16) -> Result<Box<dyn AsyncMeshStream>> {
        if self.lan.is_paired_peer_online(peer_addr) {
            match self.lan.dial(peer_addr, port).await {
                Ok(stream) => return Ok(stream),
                Err(lan_err) => {
                    if let Some(ts) = &self.tailscale {
                        debug!(
                            peer = peer_addr,
                            error = %lan_err,
                            "LAN dial failed in hybrid mode; falling back to Tailscale"
                        );
                        return ts.dial(peer_addr, port).await;
                    }
                    return Err(lan_err);
                }
            }
        }

        if let Some(ts) = &self.tailscale {
            match ts.dial(peer_addr, port).await {
                Ok(stream) => return Ok(stream),
                Err(ts_err) => {
                    if self.lan.has_paired_peer(peer_addr) {
                        debug!(
                            peer = peer_addr,
                            error = %ts_err,
                            "Tailscale dial failed for currently-offline LAN peer; retrying LAN"
                        );
                        return self.lan.dial(peer_addr, port).await;
                    }
                    return Err(ts_err);
                }
            }
        }

        if self.lan.has_paired_peer(peer_addr) {
            return self.lan.dial(peer_addr, port).await;
        }

        Err(NetError::PeerNotFound(peer_addr.to_string()))
    }

    async fn whois(&self, remote_addr: SocketAddr) -> Result<PeerIdentity> {
        let origin = {
            let guard = self
                .whois_routes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(&remote_addr).copied()
        };

        match origin {
            Some(TransportOrigin::Lan) => self.lan.whois(remote_addr).await,
            Some(TransportOrigin::Tailscale) => match &self.tailscale {
                Some(ts) => ts.whois(remote_addr).await,
                None => Err(NetError::PeerNotFound(remote_addr.to_string())),
            },
            None => match self.lan.whois(remote_addr).await {
                Ok(id) => Ok(id),
                Err(_) => match &self.tailscale {
                    Some(ts) => ts.whois(remote_addr).await,
                    None => Err(NetError::PeerNotFound(remote_addr.to_string())),
                },
            },
        }
    }

    async fn shutdown(&self) -> Result<()> {
        if let Some(task) = self
            .ts_start_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            task.abort();
        }
        self.ts_ready_tx.send_replace(false);
        {
            let mut guard = self
                .ts_auth_url
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = None;
        }
        let lan_res = self.lan.shutdown().await;
        if let Some(ts) = &self.tailscale {
            let _ = ts.shutdown().await;
        }
        let mut guard = self
            .whois_routes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clear();
        lan_res
    }
}

fn spawn_listener_forwarder(
    listener: Box<dyn MeshListener>,
    origin: TransportOrigin,
    whois_routes: Arc<Mutex<HashMap<SocketAddr, TransportOrigin>>>,
    tx: mpsc::Sender<(Box<dyn AsyncMeshStream>, SocketAddr)>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        forward_listener_loop(listener, origin, whois_routes, tx).await;
    })
}

async fn forward_listener_loop(
    listener: Box<dyn MeshListener>,
    origin: TransportOrigin,
    whois_routes: Arc<Mutex<HashMap<SocketAddr, TransportOrigin>>>,
    tx: mpsc::Sender<(Box<dyn AsyncMeshStream>, SocketAddr)>,
) {
    while let Ok((stream, remote_addr)) = listener.accept().await {
        {
            let mut guard = whois_routes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.len() >= MAX_WHOIS_ROUTE_ENTRIES {
                guard.clear();
            }
            guard.insert(remote_addr, origin);
        }
        if tx.send((stream, remote_addr)).await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::time::{Duration, Instant};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::lan::LanConfig;
    use crate::mock::{LocalMockTransport, MockMeshHub};
    use crate::LinkPath;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let mut rnd = [0u8; 6];
        getrandom::getrandom(&mut rnd).expect("csprng");
        let suffix: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
        std::env::temp_dir().join(format!("tailcable-hybrid-{tag}-{suffix}"))
    }

    async fn wait_ts_ready(hybrid: &HybridTransport) {
        let mut rx = hybrid.subscribe_tailscale_ready();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !*rx.borrow() {
                rx.changed().await.expect("ready channel");
            }
        })
        .await
        .expect("tailscale background startup ready");
    }

    #[tokio::test]
    async fn hybrid_transport_prefers_lan_for_paired_peers_and_falls_back_to_tailscale() {
        let dir_a = temp_dir("a");
        let dir_b = temp_dir("b");
        let hub = MockMeshHub::new();

        let ts_a = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("ts-a"));
        let ts_b = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("ts-b"));
        let ts_remote =
            Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("ts-remote"));

        ts_remote
            .start(MeshConfig::new("cloud-host", temp_dir("remote")))
            .await
            .expect("start cloud host");

        let lan_cfg = LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
            ..LanConfig::default()
        };
        let lan_a = Arc::new(LanTransport::new(lan_cfg.clone()));
        let lan_b = Arc::new(LanTransport::new(lan_cfg));

        let hybrid_a = HybridTransport::new(Arc::clone(&lan_a), Some(ts_a));
        let hybrid_b = HybridTransport::new(Arc::clone(&lan_b), Some(ts_b));

        hybrid_a
            .start(MeshConfig::new("host-a", &dir_a))
            .await
            .expect("start hybrid A");
        hybrid_b
            .start(MeshConfig::new("client-b", &dir_b))
            .await
            .expect("start hybrid B");

        wait_ts_ready(&hybrid_a).await;
        wait_ts_ready(&hybrid_b).await;

        // Pair A & B on LAN
        let pin = lan_a.generate_pairing_code().expect("gen pin");
        lan_b
            .pair_with_peer(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), lan_a.pair_port()),
                &pin.code,
            )
            .await
            .expect("pair A & B");

        // Merged peers on B should show host-a as LanDirect and cloud-host as Direct (Tailscale)!
        let peers_b = hybrid_b.peers().await.expect("peers B");
        assert_eq!(peers_b.len(), 2);
        let host_a_peer = peers_b
            .iter()
            .find(|p| p.hostname == "host-a")
            .expect("host-a");
        assert!(host_a_peer
            .link_path
            .as_ref()
            .is_some_and(LinkPath::is_lan_direct));
        let cloud_peer = peers_b
            .iter()
            .find(|p| p.hostname == "cloud-host")
            .expect("cloud-host");
        assert!(cloud_peer
            .link_path
            .as_ref()
            .is_some_and(|p| p.is_direct() && !p.is_lan_direct()));

        // Dialing paired host-a goes over LAN and whois resolves user_login == "lan"
        let listener_a = hybrid_a.listen(0).await.expect("listen A");
        let port = listener_a.local_port();
        let accept_a = tokio::spawn(async move {
            let (mut s, addr) = listener_a.accept().await.expect("accept");
            let mut b = [0u8; 4];
            s.read_exact(&mut b).await.expect("read");
            s.write_all(&b).await.expect("write");
            addr
        });
        let mut s_ab = hybrid_b.dial("host-a", port).await.expect("dial host-a");
        s_ab.write_all(b"ping").await.expect("write");
        let mut out = [0u8; 4];
        s_ab.read_exact(&mut out).await.expect("read");
        assert_eq!(&out, b"ping");
        let remote_addr = accept_a.await.expect("join");
        let whois = hybrid_a.whois(remote_addr).await.expect("whois");
        assert_eq!(whois.user_login, "lan");
        assert_eq!(whois.tags, vec!["lan:paired"]);

        // Dialing non-LAN cloud-host falls back seamlessly to Tailscale!
        let cloud_listener = ts_remote.listen(32410).await.expect("listen cloud");
        let accept_c = tokio::spawn(async move {
            let (mut s, _addr) = cloud_listener.accept().await.expect("accept cloud");
            let mut b = [0u8; 2];
            s.read_exact(&mut b).await.expect("read");
            s.write_all(b"ok").await.expect("write");
        });
        let mut s_bc = hybrid_b
            .dial("cloud-host", 32410)
            .await
            .expect("dial cloud-host");
        s_bc.write_all(b"hi").await.expect("write");
        let mut out2 = [0u8; 2];
        s_bc.read_exact(&mut out2).await.expect("read");
        assert_eq!(&out2, b"ok");
        accept_c.await.expect("join cloud");

        hybrid_b.shutdown().await.expect("shutdown B");
        hybrid_a.shutdown().await.expect("shutdown A");
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    struct SlowAuthTransport {
        delay: Duration,
        auth_url: String,
    }

    #[async_trait]
    impl MeshTransport for SlowAuthTransport {
        async fn start(&self, _cfg: MeshConfig) -> Result<MeshNodeInfo> {
            tokio::time::sleep(self.delay).await;
            Err(NetError::AuthRequired {
                auth_url: self.auth_url.clone(),
            })
        }

        async fn status(&self) -> Result<MeshStatus> {
            Ok(MeshStatus {
                backend_state: "NeedsLogin".to_string(),
                running: false,
                self_node: Some(MeshNodeInfo {
                    node_id: String::new(),
                    hostname: "os-fallback-name".to_string(),
                    tailnet_ips: Vec::new(),
                    dns_name: None,
                    auth_url: None,
                    online: false,
                }),
                auth_url: None,
                peers: Vec::new(),
            })
        }

        async fn peers(&self) -> Result<Vec<MeshPeer>> {
            Ok(Vec::new())
        }

        async fn ping(&self, target_ip: IpAddr) -> Result<LinkQuality> {
            Err(NetError::PeerNotFound(target_ip.to_string()))
        }

        async fn listen(&self, _port: u16) -> Result<Box<dyn MeshListener>> {
            Err(NetError::NotStarted)
        }

        async fn dial(&self, peer_addr: &str, _port: u16) -> Result<Box<dyn AsyncMeshStream>> {
            Err(NetError::PeerNotFound(peer_addr.to_string()))
        }

        async fn whois(&self, remote_addr: SocketAddr) -> Result<PeerIdentity> {
            Err(NetError::PeerNotFound(remote_addr.to_string()))
        }

        async fn shutdown(&self) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn hybrid_transport_comes_online_immediately_without_blocking_on_slow_tailscale() {
        let dir = temp_dir("fast-start");
        let lan = Arc::new(LanTransport::new(LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
            ..LanConfig::default()
        }));
        let slow_ts = Arc::new(SlowAuthTransport {
            delay: Duration::from_millis(250),
            auth_url: "https://login.tailscale.com/a/test-hybrid-login".to_string(),
        });

        let hybrid = HybridTransport::new(lan, Some(slow_ts));

        // 1. start() returns immediately (< 200ms) while Tailscale is still starting in background!
        let started_at = Instant::now();
        let info = hybrid
            .start(MeshConfig::new("my-macbook", &dir))
            .await
            .expect("hybrid start must not block on slow tailscale");
        assert!(
            started_at.elapsed() < Duration::from_millis(200),
            "hybrid start blocked too long: {:?}",
            started_at.elapsed()
        );
        assert!(info.online);
        assert_eq!(info.hostname, "my-macbook");
        assert!(!info.node_id.is_empty());

        // 2. Once background Tailscale resolves NeedsLogin, status() surfaces auth_url while
        //    keeping LAN online, non-empty node_id, and configured hostname intact!
        wait_ts_ready(&hybrid).await;
        let status = hybrid.status().await.expect("status");
        assert!(status.running);
        assert_eq!(status.backend_state, "Running");
        assert_eq!(
            status.auth_url.as_deref(),
            Some("https://login.tailscale.com/a/test-hybrid-login")
        );
        let self_node = status.self_node.expect("self_node");
        assert!(self_node.online);
        assert_eq!(self_node.hostname, "my-macbook");
        assert!(!self_node.node_id.is_empty());

        hybrid.shutdown().await.expect("shutdown");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn hybrid_transport_falls_back_to_tailscale_when_lan_peer_is_offline() {
        let dir_a = temp_dir("fallback-a");
        let dir_b = temp_dir("fallback-b");
        let hub = MockMeshHub::new();

        let ts_a = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("ts-a"));
        let ts_b = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("ts-b"));

        let closed_control_port = {
            let tmp = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind tmp");
            tmp.local_addr().expect("addr").port()
        };

        let lan_a = Arc::new(
            LanTransport::new(LanConfig {
                bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                control_port: closed_control_port,
                data_port: 0,
                discovery_port: 0,
                pair_port: 0,
                enable_discovery: false,
            })
            .with_liveness_probe(false),
        );
        let lan_b = Arc::new(
            LanTransport::new(LanConfig {
                bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                control_port: 0,
                data_port: 0,
                discovery_port: 0,
                pair_port: 0,
                enable_discovery: false,
            })
            .with_liveness_probe_interval(Duration::from_millis(50))
            .with_liveness_probe_timeout(Duration::from_millis(250)),
        );

        let hybrid_a = HybridTransport::new(Arc::clone(&lan_a), Some(Arc::clone(&ts_a) as _));
        let hybrid_b = HybridTransport::new(Arc::clone(&lan_b), Some(Arc::clone(&ts_b) as _));

        hybrid_a
            .start(MeshConfig::new("host-a", &dir_a))
            .await
            .expect("start A");
        hybrid_b
            .start(MeshConfig::new("client-b", &dir_b))
            .await
            .expect("start B");
        wait_ts_ready(&hybrid_a).await;
        wait_ts_ready(&hybrid_b).await;

        // Pair A & B on LAN; initially host-a is online over LanDirect.
        let pin = lan_a.generate_pairing_code().expect("gen pin");
        lan_b
            .pair_with_peer(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), lan_a.pair_port()),
                &pin.code,
            )
            .await
            .expect("pair");
        let peers_lan_live = hybrid_b.peers().await.expect("peers lan live");
        let host_live = peers_lan_live
            .iter()
            .find(|p| p.hostname == "host-a")
            .expect("host-a live");
        assert!(host_live.online);
        assert!(host_live
            .link_path
            .as_ref()
            .is_some_and(LinkPath::is_lan_direct));

        // Shut down ONLY lan_a (leaving ts_a online!) and run liveness probe on lan_b.
        lan_a.shutdown().await.expect("shutdown lan_a");
        lan_b.probe_paired_peers_now().await;

        // Raw LAN layer sees host-a as offline (online == false, link_path == None).
        let raw_lan_peers = lan_b.peers().await.expect("raw lan peers");
        assert_eq!(raw_lan_peers.len(), 1);
        assert!(!raw_lan_peers[0].online);
        assert!(raw_lan_peers[0].link_path.is_none());

        // Hybrid peers() & status() must NOT shadow online Tailscale peer with dead LAN entry!
        let merged_peers = hybrid_b.peers().await.expect("merged peers");
        let host_ts = merged_peers
            .iter()
            .find(|p| p.hostname == "host-a")
            .expect("host-a via tailscale");
        assert!(
            host_ts.online,
            "hybrid peer must stay online via Tailscale when LAN is unreachable"
        );
        assert!(
            host_ts
                .link_path
                .as_ref()
                .is_some_and(|p| p.is_direct() && !p.is_lan_direct()),
            "expected Tailscale link_path, got {:?}",
            host_ts.link_path
        );

        let status_b = hybrid_b.status().await.expect("status B");
        let status_host = status_b
            .peers
            .iter()
            .find(|p| p.hostname == "host-a")
            .expect("status host-a");
        assert!(status_host.online);
        assert!(status_host
            .link_path
            .as_ref()
            .is_some_and(|p| p.is_direct() && !p.is_lan_direct()));

        // Dialing host-a from hybrid_b routes seamlessly over Tailscale without hanging on dead LAN.
        let ts_listener = ts_a.listen(32410).await.expect("ts listen");
        let accept_ts = tokio::spawn(async move {
            let (mut s, _) = ts_listener.accept().await.expect("ts accept");
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).await.expect("read");
            s.write_all(b"tsok").await.expect("write");
        });
        let mut s = hybrid_b
            .dial("host-a", 32410)
            .await
            .expect("dial via tailscale fallback");
        s.write_all(b"ping").await.expect("write");
        let mut out = [0u8; 4];
        s.read_exact(&mut out).await.expect("read");
        assert_eq!(&out, b"tsok");
        accept_ts.await.expect("join ts accept");

        // Offline LAN + offline Tailscale merges cleanly to online == false, link_path == None.
        let both_offline = HybridTransport::merge_peers(
            vec![MeshPeer {
                node_id: "lan-dead".into(),
                hostname: "dead-host".into(),
                dns_name: Some("dead-host.local".into()),
                tailnet_ips: vec![IpAddr::V4(Ipv4Addr::new(192, 168, 9, 102))],
                online: false,
                link_path: None,
                tags: vec!["lan:paired".into()],
            }],
            vec![MeshPeer {
                node_id: "ts-dead".into(),
                hostname: "dead-host".into(),
                dns_name: Some("dead-host.ts.net".into()),
                tailnet_ips: vec![IpAddr::V4(Ipv4Addr::new(100, 64, 0, 9))],
                online: false,
                link_path: Some(LinkPath::DerpRelay {
                    region: "tok".into(),
                }),
                tags: vec!["tag:lab".into()],
            }],
        );
        assert_eq!(both_offline.len(), 1);
        assert!(!both_offline[0].online);
        assert!(both_offline[0].link_path.is_none());

        hybrid_b.shutdown().await.expect("shutdown B");
        let _ = ts_a.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }
}
