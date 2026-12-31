use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tailcable_net::{AsyncMeshStream, MeshTransport, PeerIdentity};
use tailcable_proto::{
    read_data_handshake, write_data_handshake, DataStreamHandshake, FastPathKind,
};
use tokio::net::{TcpListener, TcpSocket};
use tokio::sync::{watch, Mutex};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::lease::PortStickyLeaseManager;
use crate::{DaemonError, Result};

/// Target socket send/receive buffer size (256 KiB) for high-throughput USB/IP Bulk transfers.
pub const LOOPBACK_SOCKET_BUF_BYTES: u32 = 256 * 1024;

/// Default maximum idle age before a pre-warmed stream is discarded and re-dialed.
pub const DEFAULT_PREWARM_MAX_IDLE: Duration = Duration::from_secs(60);

/// Default host-side timeout waiting for a [`DataStreamHandshake`] on an accepted `:32400` stream.
pub const DEFAULT_DATA_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(120);

/// Authenticated session context passed to [`DataSessionHandler`] once a `:32400` stream
/// passes WhoIs and one-time `session_token` validation.
#[derive(Debug, Clone)]
pub struct DataSessionContext {
    pub peer: PeerIdentity,
    pub lease_id: String,
    pub slot_id: String,
    pub busid: String,
    pub fast_path: Option<FastPathKind>,
}

/// Pluggable host-side Data Plane session handler (wired to `tailcable-usbip` in Wave 2).
#[async_trait]
pub trait DataSessionHandler: Send + Sync {
    /// Handles a raw authenticated stream positioned at the very first byte after
    /// [`DataStreamHandshake`] (e.g. raw USB/IP v1.1.1 bytes).
    async fn handle_session(
        &self,
        stream: Box<dyn AsyncMeshStream>,
        ctx: DataSessionContext,
    ) -> Result<()>;
}

/// Running handle to a started [`DataPlaneServer`].
pub struct DataPlaneServerHandle {
    local_port: u16,
    shutdown_tx: watch::Sender<bool>,
    accept_task: JoinHandle<()>,
}

impl DataPlaneServerHandle {
    /// Returns the Tailnet port bound by the Data Plane server.
    pub const fn local_port(&self) -> u16 {
        self.local_port
    }

    /// Gracefully stops the Data Plane server accept loop.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.accept_task.await;
    }
}

/// Host-side USB/IP Data Plane listener (`:32400`) enforcing Tailnet WhoIs + single-use
/// peer-bound `session_token` authentication before handing raw streams to [`DataSessionHandler`].
pub struct DataPlaneServer;

impl DataPlaneServer {
    /// Binds `port` on `transport` and spawns the Data Plane accept loop.
    pub async fn start(
        transport: Arc<dyn MeshTransport>,
        leases: Arc<PortStickyLeaseManager>,
        handler: Arc<dyn DataSessionHandler>,
        port: u16,
        handshake_timeout: Duration,
    ) -> Result<DataPlaneServerHandle> {
        let listener = transport.listen(port).await?;
        let local_port = listener.local_port();
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, remote_addr)) => {
                                let conn_transport = Arc::clone(&transport);
                                let conn_leases = Arc::clone(&leases);
                                let conn_handler = Arc::clone(&handler);
                                tokio::spawn(async move {
                                    handle_data_connection(
                                        conn_transport,
                                        conn_leases,
                                        conn_handler,
                                        stream,
                                        remote_addr,
                                        handshake_timeout,
                                    )
                                    .await;
                                });
                            }
                            Err(err) => {
                                if *shutdown_rx.borrow() {
                                    break;
                                }
                                warn!(error = %err, "data plane accept failed");
                            }
                        }
                    }
                }
            }
        });

        Ok(DataPlaneServerHandle {
            local_port,
            shutdown_tx,
            accept_task,
        })
    }
}

async fn handle_data_connection(
    transport: Arc<dyn MeshTransport>,
    leases: Arc<PortStickyLeaseManager>,
    handler: Arc<dyn DataSessionHandler>,
    mut stream: Box<dyn AsyncMeshStream>,
    remote_addr: SocketAddr,
    handshake_timeout: Duration,
) {
    let peer = match transport.whois(remote_addr).await {
        Ok(id) => id,
        Err(err) => {
            warn!(%remote_addr, error = %err, "rejecting data connection: whois failed");
            return;
        }
    };

    let handshake = match tokio::time::timeout(handshake_timeout, read_data_handshake(&mut stream))
        .await
    {
        Ok(Ok(hs)) => hs,
        Ok(Err(err)) => {
            debug!(peer = %peer.hostname, error = %err, "data stream closed before valid handshake");
            return;
        }
        Err(_) => {
            debug!(peer = %peer.hostname, "pre-warmed data stream timed out awaiting handshake");
            return;
        }
    };

    let consumed = match leases.consume_session_token_for(
        &handshake.session_token,
        &handshake.busid,
        handshake.fast_path,
        &peer,
    ) {
        Ok(consumed) => consumed,
        Err(err) => {
            warn!(
                peer = %peer.hostname,
                busid = %handshake.busid,
                fast_path = ?handshake.fast_path,
                error = %err,
                "rejecting data stream: session token validation failed"
            );
            return;
        }
    };

    let ctx = DataSessionContext {
        peer,
        lease_id: consumed.lease_id,
        slot_id: consumed.slot_id,
        busid: consumed.busid,
        fast_path: consumed.fast_path,
    };

    if let Err(err) = handler.handle_session(stream, ctx).await {
        warn!(error = %err, "data session handler returned error");
    }
}

struct PrewarmedEntry {
    stream: Box<dyn AsyncMeshStream>,
    created_at: Instant,
}

/// Client-side pool of pre-dialed outbound mesh streams to a remote Host's `:32400` Data Plane
/// to minimize re-attach latency during ADB -> Fastboot re-enumeration.
pub struct PrewarmedStreamPool {
    transport: Arc<dyn MeshTransport>,
    peer_addr: String,
    data_port: u16,
    target_size: usize,
    max_idle_age: Duration,
    entries: Mutex<VecDeque<PrewarmedEntry>>,
}

impl PrewarmedStreamPool {
    /// Creates a new `PrewarmedStreamPool` targeting `peer_addr:data_port`.
    pub fn new(
        transport: Arc<dyn MeshTransport>,
        peer_addr: impl Into<String>,
        data_port: u16,
        target_size: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            transport,
            peer_addr: peer_addr.into(),
            data_port,
            target_size,
            max_idle_age: DEFAULT_PREWARM_MAX_IDLE,
            entries: Mutex::new(VecDeque::with_capacity(target_size)),
        })
    }

    /// Configures maximum idle lifetime for pooled streams before automatic eviction.
    pub fn with_max_idle_age(self: Arc<Self>, max_idle_age: Duration) -> Arc<Self> {
        Arc::new(Self {
            transport: Arc::clone(&self.transport),
            peer_addr: self.peer_addr.clone(),
            data_port: self.data_port,
            target_size: self.target_size,
            max_idle_age,
            entries: Mutex::new(VecDeque::with_capacity(self.target_size)),
        })
    }

    /// Returns the number of currently cached streams in the pool.
    pub async fn len(&self) -> usize {
        self.entries.lock().await.len()
    }

    /// Returns `true` if no pre-warmed streams are currently cached.
    pub async fn is_empty(&self) -> bool {
        self.entries.lock().await.is_empty()
    }

    /// Proactively dials outbound streams until `target_size` is reached.
    pub async fn warm_up(&self) -> Result<usize> {
        let mut added = 0usize;
        loop {
            let current = {
                let mut guard = self.entries.lock().await;
                self.prune_stale_locked(&mut guard);
                guard.len()
            };
            if current >= self.target_size {
                break;
            }
            let stream = self.transport.dial(&self.peer_addr, self.data_port).await?;
            let mut guard = self.entries.lock().await;
            if guard.len() < self.target_size {
                guard.push_back(PrewarmedEntry {
                    stream,
                    created_at: Instant::now(),
                });
                added += 1;
            } else {
                break;
            }
        }
        Ok(added)
    }

    /// Acquires a pre-warmed stream (scheduling background refill) or dials a fresh one.
    /// Returns `(stream, was_prewarmed)`.
    pub async fn acquire(self: &Arc<Self>) -> Result<(Box<dyn AsyncMeshStream>, bool)> {
        let cached = {
            let mut guard = self.entries.lock().await;
            self.prune_stale_locked(&mut guard);
            guard.pop_front().map(|entry| entry.stream)
        };

        if let Some(stream) = cached {
            if self.target_size > 0 {
                let refill_pool = Arc::clone(self);
                tokio::spawn(async move {
                    if let Err(err) = refill_pool.warm_up().await {
                        debug!(error = %err, "background prewarm refill failed");
                    }
                });
            }
            return Ok((stream, true));
        }

        let stream = self.transport.dial(&self.peer_addr, self.data_port).await?;
        Ok((stream, false))
    }

    /// Immediately dials a brand-new stream bypassing the pool.
    pub async fn dial_fresh(&self) -> Result<Box<dyn AsyncMeshStream>> {
        Ok(self.transport.dial(&self.peer_addr, self.data_port).await?)
    }

    fn prune_stale_locked(&self, queue: &mut VecDeque<PrewarmedEntry>) {
        let now = Instant::now();
        while let Some(front) = queue.front() {
            if now.saturating_duration_since(front.created_at) >= self.max_idle_age {
                queue.pop_front();
            } else {
                break;
            }
        }
    }
}

/// Byte transfer statistics reported when a [`LoopbackBridge`] finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BridgeStats {
    pub local_to_remote_bytes: u64,
    pub remote_to_local_bytes: u64,
}

/// Network binding and peer-IP acceptance scope for [`LoopbackBridge`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BridgeBindScope {
    /// Binds `127.0.0.1:0` and accepts loopback peers only (`127.0.0.0/8`, `::1`).
    #[default]
    LoopbackOnly,
    /// Binds `0.0.0.0:0` and accepts ONLY loopback peers or Apple `Virtualization.framework`
    /// `vmnet` NAT guests (`192.168.64.0/24`, including IPv4-mapped IPv6 `::ffff:192.168.64.x`).
    /// Any other LAN/external IP is dropped immediately without leaking USB/IP data.
    LoopbackAndVmnet,
}

/// Returns `true` if `ip` is permitted to connect to a [`LoopbackBridge`] with `scope`.
pub fn is_allowed_bridge_peer(ip: IpAddr, scope: BridgeBindScope) -> bool {
    let normalized = match ip {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    };

    if normalized.is_loopback() {
        return true;
    }

    match scope {
        BridgeBindScope::LoopbackOnly => false,
        BridgeBindScope::LoopbackAndVmnet => match normalized {
            IpAddr::V4(v4) => {
                let [a, b, c, _] = v4.octets();
                a == 192 && b == 168 && c == 64
            }
            IpAddr::V6(_) => false,
        },
    }
}

/// Handle to an active client-side local TCP bridge forwarding raw USB/IP bytes between a
/// local VHCI driver (or macOS `vfkit` Micro-VM on `vmnet`) and a remote TailCable Data Plane stream.
pub struct LoopbackBridgeHandle {
    local_addr: SocketAddr,
    bound_addr: SocketAddr,
    scope: BridgeBindScope,
    shutdown_tx: watch::Sender<bool>,
    task: JoinHandle<Result<BridgeStats>>,
}

impl LoopbackBridgeHandle {
    /// Returns the connectable local `127.0.0.1:<port>` address (with the exact bound port
    /// also reachable on `192.168.64.1:<port>` when [`BridgeBindScope::LoopbackAndVmnet`] is active).
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the underlying OS socket bind address (`127.0.0.1:<port>` or `0.0.0.0:<port>`).
    pub const fn bound_addr(&self) -> SocketAddr {
        self.bound_addr
    }

    /// Returns the active [`BridgeBindScope`] enforced on incoming connections.
    pub const fn bind_scope(&self) -> BridgeBindScope {
        self.scope
    }

    /// Waits for the bidirectional bridge to complete and returns byte counts.
    pub async fn wait(self) -> Result<BridgeStats> {
        self.task
            .await
            .map_err(|err| DaemonError::TaskJoin(err.to_string()))?
    }

    /// Requests graceful bridge shutdown and waits for cleanup.
    pub async fn shutdown(self) -> Result<BridgeStats> {
        let _ = self.shutdown_tx.send(true);
        self.wait().await
    }
}

/// Client-side Loopback TCP Bridge (`127.0.0.1:0` or `0.0.0.0:0` filtered to loopback + `vmnet`,
/// with `TCP_NODELAY` and tuned socket buffers).
pub struct LoopbackBridge;

impl LoopbackBridge {
    /// Acquires a stream from `pool`, sends [`DataStreamHandshake`] (retrying once with a
    /// fresh dial if a pre-warmed stream had closed), and binds a local `127.0.0.1:0` bridge.
    pub async fn start_with_pool(
        pool: &Arc<PrewarmedStreamPool>,
        handshake: DataStreamHandshake,
    ) -> Result<LoopbackBridgeHandle> {
        Self::start_with_pool_scoped(pool, handshake, BridgeBindScope::LoopbackOnly).await
    }

    /// Same as [`Self::start_with_pool`], with an explicit [`BridgeBindScope`].
    pub async fn start_with_pool_scoped(
        pool: &Arc<PrewarmedStreamPool>,
        handshake: DataStreamHandshake,
        scope: BridgeBindScope,
    ) -> Result<LoopbackBridgeHandle> {
        handshake.validate()?;
        let (mut stream, was_prewarmed) = pool.acquire().await?;

        if let Err(err) = write_data_handshake(&mut stream, &handshake).await {
            if was_prewarmed {
                debug!(error = %err, "pre-warmed stream failed handshake; retrying with fresh dial");
                let mut fresh = pool.dial_fresh().await?;
                write_data_handshake(&mut fresh, &handshake).await?;
                return Self::bind_and_spawn(fresh, scope).await;
            }
            return Err(err.into());
        }

        Self::bind_and_spawn(stream, scope).await
    }

    /// Transmits [`DataStreamHandshake`] on `mesh_stream` and binds a local `127.0.0.1:0`
    /// TCP listener that pumps bytes bidirectionally once the local VHCI driver connects.
    pub async fn start_with_stream(
        mesh_stream: Box<dyn AsyncMeshStream>,
        handshake: DataStreamHandshake,
    ) -> Result<LoopbackBridgeHandle> {
        Self::start_with_stream_scoped(mesh_stream, handshake, BridgeBindScope::LoopbackOnly).await
    }

    /// Same as [`Self::start_with_stream`], with an explicit [`BridgeBindScope`].
    pub async fn start_with_stream_scoped(
        mut mesh_stream: Box<dyn AsyncMeshStream>,
        handshake: DataStreamHandshake,
        scope: BridgeBindScope,
    ) -> Result<LoopbackBridgeHandle> {
        handshake.validate()?;
        write_data_handshake(&mut mesh_stream, &handshake).await?;
        Self::bind_and_spawn(mesh_stream, scope).await
    }

    async fn bind_and_spawn(
        mesh_stream: Box<dyn AsyncMeshStream>,
        scope: BridgeBindScope,
    ) -> Result<LoopbackBridgeHandle> {
        Self::bind_and_spawn_with_filter(mesh_stream, scope, move |ip| {
            is_allowed_bridge_peer(ip, scope)
        })
        .await
    }

    pub(crate) async fn bind_and_spawn_with_filter<F>(
        mut mesh_stream: Box<dyn AsyncMeshStream>,
        scope: BridgeBindScope,
        mut allow_peer: F,
    ) -> Result<LoopbackBridgeHandle>
    where
        F: FnMut(IpAddr) -> bool + Send + 'static,
    {
        let listener = bind_tuned_bridge_listener(scope)?;
        let bound_addr = listener.local_addr()?;
        let local_addr = SocketAddr::from(([127, 0, 0, 1], bound_addr.port()));
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let task = tokio::spawn(async move {
            let mut local_stream = loop {
                let (stream, peer_addr) = tokio::select! {
                    _ = shutdown_rx.changed() => {
                        return Ok(BridgeStats::default());
                    }
                    accepted = listener.accept() => accepted?,
                };

                if allow_peer(peer_addr.ip()) {
                    break stream;
                }

                warn!(
                    %peer_addr,
                    ?scope,
                    "rejecting unauthorized peer connecting to USB/IP bridge listener"
                );
                drop(stream);
            };

            local_stream.set_nodelay(true)?;

            let copy_res = tokio::select! {
                _ = shutdown_rx.changed() => {
                    return Ok(BridgeStats::default());
                }
                res = tokio::io::copy_bidirectional(&mut local_stream, &mut mesh_stream) => res,
            };

            let (local_to_remote_bytes, remote_to_local_bytes) = copy_res?;
            Ok(BridgeStats {
                local_to_remote_bytes,
                remote_to_local_bytes,
            })
        });

        Ok(LoopbackBridgeHandle {
            local_addr,
            bound_addr,
            scope,
            shutdown_tx,
            task,
        })
    }
}

fn bind_tuned_bridge_listener(scope: BridgeBindScope) -> Result<TcpListener> {
    let socket = TcpSocket::new_v4()?;
    if let Err(err) = socket.set_recv_buffer_size(LOOPBACK_SOCKET_BUF_BYTES) {
        debug!(error = %err, "unable to tune bridge SO_RCVBUF (continuing with OS default)");
    }
    if let Err(err) = socket.set_send_buffer_size(LOOPBACK_SOCKET_BUF_BYTES) {
        debug!(error = %err, "unable to tune bridge SO_SNDBUF (continuing with OS default)");
    }
    let bind_ip = match scope {
        BridgeBindScope::LoopbackOnly => [127, 0, 0, 1],
        BridgeBindScope::LoopbackAndVmnet => [0, 0, 0, 0],
    };
    socket.bind(SocketAddr::from((bind_ip, 0)))?;
    Ok(socket.listen(16)?)
}
