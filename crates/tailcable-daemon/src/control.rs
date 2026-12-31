use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tailcable_net::{LinkPath, LinkQuality, MeshTransport, PeerIdentity};
use tailcable_proto::{
    ClientCapabilities, ControlCodec, ControlError, ControlFrame, ControlRequest, ControlResponse,
    FastPathKind, HostPushEvent, LeaseInfo, LinkTelemetry, SharedSlotInfo, UsbDeviceSummary,
};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_util::codec::Framed;
use tracing::{debug, warn};

use crate::lease::PortStickyLeaseManager;
use crate::{DaemonError, Result};

/// Link telemetry paired with an optional pre-flash warning when using a DERP relay
/// or experiencing high round-trip latency.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkAssessment {
    pub telemetry: LinkTelemetry,
    pub flash_warning: Option<String>,
}

/// Converts a measured [`LinkQuality`] into Control Plane [`LinkTelemetry`] and evaluates
/// whether a pre-flash warning should be surfaced to the user.
pub fn assess_link_quality(quality: &LinkQuality, warn_rtt_ms: f32) -> LinkAssessment {
    let (direct_p2p, peer_endpoint, derp_region) = match &quality.path {
        LinkPath::Direct(addr) | LinkPath::LanDirect(addr) => (true, Some(addr.to_string()), None),
        LinkPath::DerpRelay { region } => (false, None, Some(region.clone())),
    };
    let telemetry = LinkTelemetry {
        direct_p2p,
        peer_endpoint,
        derp_region,
        rtt_ms: quality.rtt_ms,
    };
    let flash_warning = evaluate_flash_warning(&telemetry, warn_rtt_ms);
    LinkAssessment {
        telemetry,
        flash_warning,
    }
}

/// Evaluates a received [`LinkTelemetry`] sample against `warn_rtt_ms` and returns a
/// human-readable flashing warning when relayed over DERP or exceeding latency thresholds.
pub fn evaluate_flash_warning(telemetry: &LinkTelemetry, warn_rtt_ms: f32) -> Option<String> {
    if !telemetry.direct_p2p {
        let region = telemetry.derp_region.as_deref().unwrap_or("unknown");
        return Some(format!(
            "Connection is relayed via DERP region '{region}' (RTT {:.1} ms); direct P2P is recommended for high-speed flashing",
            telemetry.rtt_ms
        ));
    }
    if telemetry.rtt_ms > warn_rtt_ms {
        return Some(format!(
            "Direct P2P RTT is {:.1} ms (exceeds warning threshold {:.1} ms); flashing throughput may be degraded",
            telemetry.rtt_ms, warn_rtt_ms
        ));
    }
    None
}

/// Runtime options for [`ControlServer`].
#[derive(Debug, Clone, Copy)]
pub struct ControlServerConfig {
    pub derp_warn_rtt_ms: f32,
    pub telemetry_interval: Duration,
    pub sweep_interval: Duration,
}

impl Default for ControlServerConfig {
    fn default() -> Self {
        Self {
            derp_warn_rtt_ms: crate::config::DEFAULT_DERP_WARN_RTT_MS,
            telemetry_interval: Duration::from_secs(10),
            sweep_interval: Duration::from_secs(1),
        }
    }
}

/// Running handle to a started [`ControlServer`].
pub struct ControlServerHandle {
    local_port: u16,
    shutdown_tx: watch::Sender<bool>,
    accept_task: JoinHandle<()>,
    sweep_task: JoinHandle<()>,
}

impl ControlServerHandle {
    /// Returns the Tailnet port bound by the Control Plane server.
    pub const fn local_port(&self) -> u16 {
        self.local_port
    }

    /// Gracefully stops accepting new connections and terminates background server tasks.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.accept_task.await;
        let _ = self.sweep_task.await;
    }
}

/// Host-side Control Plane RPC & push-event server (`:32410`).
pub struct ControlServer;

impl ControlServer {
    /// Binds `port` on `transport` and spawns the Control Plane accept loop and lease sweep task.
    pub async fn start(
        transport: Arc<dyn MeshTransport>,
        leases: Arc<PortStickyLeaseManager>,
        port: u16,
        config: ControlServerConfig,
    ) -> Result<ControlServerHandle> {
        let listener = transport.listen(port).await?;
        let local_port = listener.local_port();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let sweep_leases = Arc::clone(&leases);
        let mut sweep_shutdown = shutdown_rx.clone();
        let sweep_interval = config.sweep_interval;
        let sweep_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(sweep_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = sweep_shutdown.changed() => {
                        if *sweep_shutdown.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        let _ = sweep_leases.sweep_expired();
                    }
                }
            }
        });

        let mut accept_shutdown = shutdown_rx.clone();
        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = accept_shutdown.changed() => {
                        if *accept_shutdown.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, remote_addr)) => {
                                let conn_transport = Arc::clone(&transport);
                                let conn_leases = Arc::clone(&leases);
                                let conn_shutdown = shutdown_rx.clone();
                                tokio::spawn(async move {
                                    handle_control_connection(
                                        conn_transport,
                                        conn_leases,
                                        stream,
                                        remote_addr,
                                        config,
                                        conn_shutdown,
                                    )
                                    .await;
                                });
                            }
                            Err(err) => {
                                if *accept_shutdown.borrow() {
                                    break;
                                }
                                warn!(error = %err, "control plane accept failed");
                            }
                        }
                    }
                }
            }
        });

        Ok(ControlServerHandle {
            local_port,
            shutdown_tx,
            accept_task,
            sweep_task,
        })
    }
}

async fn handle_control_connection(
    transport: Arc<dyn MeshTransport>,
    leases: Arc<PortStickyLeaseManager>,
    stream: Box<dyn tailcable_net::AsyncMeshStream>,
    remote_addr: std::net::SocketAddr,
    config: ControlServerConfig,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    // Authenticate the peer via WhoIs before processing any control frames.
    let peer: PeerIdentity = match transport.whois(remote_addr).await {
        Ok(id) => id,
        Err(err) => {
            warn!(%remote_addr, error = %err, "rejecting control connection: whois failed");
            return;
        }
    };

    // Subscribe to lease notifications before entering the loop so no events are missed.
    let mut notif_rx = leases.subscribe();
    let framed = Framed::new(stream, ControlCodec::new());
    let (mut sink, mut rx) = framed.split();

    // Push initial link telemetry snapshot (best-effort).
    if let Ok(quality) = transport.ping(peer.tailnet_ip).await {
        let assessment = assess_link_quality(&quality, config.derp_warn_rtt_ms);
        if let Some(warning) = &assessment.flash_warning {
            debug!(peer = %peer.hostname, %warning, "initial link quality warning");
        }
        if sink
            .send(ControlFrame::event(HostPushEvent::LinkTelemetry(
                assessment.telemetry,
            )))
            .await
            .is_err()
        {
            return;
        }
    }

    let mut telemetry_tick = tokio::time::interval(config.telemetry_interval);
    telemetry_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Consume the immediate first tick since we already pushed initial telemetry.
    telemetry_tick.tick().await;

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            maybe_frame = rx.next() => {
                match maybe_frame {
                    Some(Ok(ControlFrame::Request { request_id, request, .. })) => {
                        let response = dispatch_control_request(&leases, &peer, request);
                        if sink
                            .send(ControlFrame::response(request_id, response))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Some(Ok(_unexpected)) => {
                        warn!(peer = %peer.hostname, "ignoring non-request control frame from client");
                    }
                    Some(Err(err)) => {
                        warn!(peer = %peer.hostname, error = %err, "control frame decode error");
                        break;
                    }
                    None => break,
                }
            }
            notif = notif_rx.recv() => {
                match notif {
                    Ok(note) if note.target_node_id == peer.node_id => {
                        if sink.send(ControlFrame::event(note.event)).await.is_err() {
                            break;
                        }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(peer = %peer.hostname, skipped, "control event stream lagged");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = telemetry_tick.tick() => {
                if let Ok(quality) = transport.ping(peer.tailnet_ip).await {
                    let assessment = assess_link_quality(&quality, config.derp_warn_rtt_ms);
                    if sink
                        .send(ControlFrame::event(HostPushEvent::LinkTelemetry(
                            assessment.telemetry,
                        )))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    }
}

fn dispatch_control_request(
    leases: &PortStickyLeaseManager,
    peer: &PeerIdentity,
    request: ControlRequest,
) -> ControlResponse {
    match request {
        ControlRequest::ListSharedSlots => ControlResponse::SharedSlots {
            slots: leases.list_shared_slots(),
        },
        ControlRequest::AcquireLease {
            slot_id,
            client_capabilities,
        } => match leases.acquire_lease(&slot_id, peer, client_capabilities) {
            Ok(outcome) => ControlResponse::LeaseAcquired {
                lease: outcome.lease,
                busid: outcome.busid,
                device: outcome.device.map(Box::new),
                session_token: outcome.session_token,
                data_port: outcome.data_port,
                preferred_fast_path: outcome.preferred_fast_path,
                storage_volume_name: outcome.storage_volume_name,
            },
            Err(err) => ControlResponse::Error(err),
        },
        ControlRequest::ReleaseLease { lease_id } => match leases.release_lease(&lease_id, peer) {
            Ok(_) => ControlResponse::LeaseReleased { lease_id },
            Err(err) => ControlResponse::Error(err),
        },
        ControlRequest::Heartbeat { lease_id } => match leases.heartbeat(&lease_id, peer) {
            Ok(expires_at_unix_ms) => ControlResponse::HeartbeatAck {
                lease_id,
                expires_at_unix_ms,
            },
            Err(err) => ControlResponse::Error(err),
        },
        ControlRequest::RequestFastPath { slot_id, kind } => {
            match leases.request_fast_path(&slot_id, kind, peer) {
                Ok(outcome) => ControlResponse::FastPathReady {
                    slot_id: outcome.slot_id,
                    kind: outcome.kind,
                    session_token: outcome.session_token,
                    data_port: outcome.data_port,
                    volume_name: outcome.volume_name,
                },
                Err(err) => ControlResponse::Error(err),
            }
        }
    }
}

/// Typed result of [`ControlClient::acquire_lease`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcquiredLease {
    pub lease: LeaseInfo,
    pub busid: Option<String>,
    pub device: Option<UsbDeviceSummary>,
    pub session_token: Option<String>,
    pub data_port: u16,
    pub preferred_fast_path: Option<FastPathKind>,
    pub storage_volume_name: Option<String>,
}

/// Typed result of [`ControlClient::request_fast_path`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastPathGrant {
    pub slot_id: String,
    pub kind: FastPathKind,
    pub session_token: String,
    pub data_port: u16,
    pub volume_name: Option<String>,
}

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<ControlResponse>>>>;

/// Client-side Control Plane RPC & push-event multiplexer connected to a remote Host (`:32410`).
pub struct ControlClient {
    next_request_id: AtomicU64,
    tx: mpsc::Sender<ControlFrame>,
    pending: PendingMap,
    event_tx: broadcast::Sender<HostPushEvent>,
    events: tokio::sync::Mutex<Option<broadcast::Receiver<HostPushEvent>>>,
    closed_tx: watch::Sender<bool>,
    io_tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl ControlClient {
    /// Connects to `peer_addr:control_port` over `transport` and spawns background I/O tasks.
    pub async fn connect(
        transport: &dyn MeshTransport,
        peer_addr: &str,
        control_port: u16,
    ) -> Result<Self> {
        let stream = transport.dial(peer_addr, control_port).await?;
        let framed = Framed::new(stream, ControlCodec::new());
        let (mut sink, mut rx) = framed.split();

        let (tx, mut outbound_rx) = mpsc::channel::<ControlFrame>(64);
        let (event_tx, event_rx) = broadcast::channel::<HostPushEvent>(256);
        let (closed_tx, _closed_rx) = watch::channel(false);
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));

        let write_closed_tx = closed_tx.clone();
        let write_pending = Arc::clone(&pending);
        let write_task = tokio::spawn(async move {
            while let Some(frame) = outbound_rx.recv().await {
                if sink.send(frame).await.is_err() {
                    break;
                }
            }
            // Exact lock-linearized order with `ControlClient::call`: mark closed FIRST,
            // then clear `pending` under the mutex so no RPC can be inserted after clear.
            write_closed_tx.send_replace(true);
            write_pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
        });

        let read_pending = Arc::clone(&pending);
        let read_event_tx = event_tx.clone();
        let read_closed_tx = closed_tx.clone();
        let read_task = tokio::spawn(async move {
            while let Some(frame_res) = rx.next().await {
                match frame_res {
                    Ok(ControlFrame::Response {
                        request_id,
                        response,
                        ..
                    }) => {
                        let waiter = {
                            let mut map = read_pending
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            map.remove(&request_id)
                        };
                        if let Some(ch) = waiter {
                            let _ = ch.send(response);
                        }
                    }
                    Ok(ControlFrame::Event { event, .. }) => {
                        // Broadcast send is non-blocking and evicts oldest unread events when
                        // full, ensuring RPC response demuxing can never deadlock behind an
                        // unpolled event consumer while preserving the newest state events.
                        let _ = read_event_tx.send(event);
                    }
                    Ok(ControlFrame::Request { .. }) => {
                        debug!("ignoring unexpected request frame from host");
                    }
                    Err(err) => {
                        debug!(error = %err, "control client stream decode ended");
                        break;
                    }
                }
            }

            // Exact lock-linearized order with `ControlClient::call`: mark closed FIRST
            // (using `send_replace` so the flag updates even when `receiver_count() == 0`),
            // then wake all in-flight RPC waiters by clearing `pending`.
            read_closed_tx.send_replace(true);
            read_pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
        });

        Ok(Self {
            next_request_id: AtomicU64::new(1),
            tx,
            pending,
            event_tx,
            events: tokio::sync::Mutex::new(Some(event_rx)),
            closed_tx,
            io_tasks: Mutex::new(vec![write_task, read_task]),
        })
    }

    async fn call(&self, request: ControlRequest) -> Result<ControlResponse> {
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let (resp_tx, resp_rx) = oneshot::channel();
        {
            let mut map = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.is_closed() {
                return Err(DaemonError::ControlClosed);
            }
            map.insert(request_id, resp_tx);
        }

        if self
            .tx
            .send(ControlFrame::request(request_id, request))
            .await
            .is_err()
        {
            let mut map = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.remove(&request_id);
            return Err(DaemonError::ControlClosed);
        }

        resp_rx.await.map_err(|_| DaemonError::ControlClosed)
    }

    /// Lists all shared USB slots exported by the remote Host.
    pub async fn list_shared_slots(&self) -> Result<Vec<SharedSlotInfo>> {
        match self.call(ControlRequest::ListSharedSlots).await? {
            ControlResponse::SharedSlots { slots } => Ok(slots),
            ControlResponse::Error(err) => Err(DaemonError::RemoteControl(err)),
            other => Err(DaemonError::UnexpectedResponse(format!("{other:?}"))),
        }
    }

    /// Acquires (or renews) a lease on `slot_id`.
    pub async fn acquire_lease(
        &self,
        slot_id: impl Into<String>,
        client_capabilities: ClientCapabilities,
    ) -> Result<AcquiredLease> {
        match self
            .call(ControlRequest::AcquireLease {
                slot_id: slot_id.into(),
                client_capabilities,
            })
            .await?
        {
            ControlResponse::LeaseAcquired {
                lease,
                busid,
                device,
                session_token,
                data_port,
                preferred_fast_path,
                storage_volume_name,
            } => Ok(AcquiredLease {
                lease,
                busid,
                device: device.map(|d| *d),
                session_token,
                data_port,
                preferred_fast_path,
                storage_volume_name,
            }),
            ControlResponse::Error(err) => Err(DaemonError::RemoteControl(err)),
            other => Err(DaemonError::UnexpectedResponse(format!("{other:?}"))),
        }
    }

    /// Releases an active lease on the remote Host.
    pub async fn release_lease(&self, lease_id: impl Into<String>) -> Result<()> {
        match self
            .call(ControlRequest::ReleaseLease {
                lease_id: lease_id.into(),
            })
            .await?
        {
            ControlResponse::LeaseReleased { .. } => Ok(()),
            ControlResponse::Error(err) => Err(DaemonError::RemoteControl(err)),
            other => Err(DaemonError::UnexpectedResponse(format!("{other:?}"))),
        }
    }

    /// Sends a heartbeat to renew `lease_id` and returns the updated expiry timestamp (ms).
    pub async fn heartbeat(&self, lease_id: impl Into<String>) -> Result<u64> {
        match self
            .call(ControlRequest::Heartbeat {
                lease_id: lease_id.into(),
            })
            .await?
        {
            ControlResponse::HeartbeatAck {
                expires_at_unix_ms, ..
            } => Ok(expires_at_unix_ms),
            ControlResponse::Error(err) => Err(DaemonError::RemoteControl(err)),
            other => Err(DaemonError::UnexpectedResponse(format!("{other:?}"))),
        }
    }

    /// Requests a native fast-path session token (e.g. Serial / ADB) for a leased slot.
    pub async fn request_fast_path(
        &self,
        slot_id: impl Into<String>,
        kind: FastPathKind,
    ) -> Result<FastPathGrant> {
        match self
            .call(ControlRequest::RequestFastPath {
                slot_id: slot_id.into(),
                kind,
            })
            .await?
        {
            ControlResponse::FastPathReady {
                slot_id,
                kind,
                session_token,
                data_port,
                volume_name,
            } => Ok(FastPathGrant {
                slot_id,
                kind,
                session_token,
                data_port,
                volume_name,
            }),
            ControlResponse::Error(err) => Err(DaemonError::RemoteControl(err)),
            other => Err(DaemonError::UnexpectedResponse(format!("{other:?}"))),
        }
    }

    /// Receives the next pushed [`HostPushEvent`] from the remote Host (skipping lagged events).
    pub async fn recv_event(&self) -> Option<HostPushEvent> {
        let mut guard = self.events.lock().await;
        let rx = guard.as_mut()?;
        loop {
            match rx.recv().await {
                Ok(event) => return Some(event),
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    debug!(skipped, "control client skipped lagged push events");
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }

    /// Creates a new subscriber for future pushed [`HostPushEvent`]s.
    pub fn subscribe_events(&self) -> broadcast::Receiver<HostPushEvent> {
        self.event_tx.subscribe()
    }

    /// Takes ownership of the initial push event receiver for external `tokio::select!` loops.
    pub async fn take_event_rx(&self) -> Option<broadcast::Receiver<HostPushEvent>> {
        self.events.lock().await.take()
    }

    /// Returns a watch receiver that transitions to `true` as soon as the underlying
    /// Control Plane stream closes, fails, or is explicitly closed.
    pub fn closed_signal(&self) -> watch::Receiver<bool> {
        self.closed_tx.subscribe()
    }

    /// Returns `true` once the underlying Control Plane connection has closed.
    pub fn is_closed(&self) -> bool {
        *self.closed_tx.borrow()
    }

    /// Closes the Control Plane connection, aborts background I/O tasks, and wakes any in-flight RPC waiters.
    pub fn close(&self) {
        self.closed_tx.send_replace(true);
        let mut tasks = self
            .io_tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for handle in tasks.drain(..) {
            handle.abort();
        }
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.clear();
    }
}

impl Drop for ControlClient {
    fn drop(&mut self) {
        self.close();
    }
}

/// Convenience helper for extracting a structured [`ControlError`] from [`DaemonError`].
pub fn as_control_error(err: &DaemonError) -> Option<&ControlError> {
    match err {
        DaemonError::RemoteControl(ctrl) => Some(ctrl),
        _ => None,
    }
}
