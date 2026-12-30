//! Concrete runtime wiring connecting `tailcable-daemon` to:
//! - `tailcable-net-tsnet` (`TsnetTransport`)
//! - `tailcable-usbip` (`DeviceRegistry`, `UsbIpServerSession`, `NusbBackend`)
//! - `tailcable-sys` (`TopologyProvider`, `ClientVhciAdapter`, hotplug watcher)
//! - Sticky client auto-reattach supervisor across USB2/USB3 re-enumeration.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tailcable_net::{AsyncMeshStream, MeshNodeInfo, MeshTransport};
use tailcable_net_tsnet::TsnetTransport;
use tailcable_proto::{
    ClientCapabilities, DataStreamHandshake, HostPushEvent, PortAddress, ShareMode, SlotState,
    UsbDeviceSummary,
};
use tailcable_sys::{
    compute_devid, default_topology_provider, AttachedPortHandle, ClientVhciAdapter,
    EnumeratedUsbDevice, HotplugEvent, TopologyProvider,
};
use tailcable_usbip::{
    DeviceRegistry, NusbBackend, NusbBackendConfig, UsbDeviceBackend, UsbIpServerSession,
};
use tokio::sync::{broadcast, watch, RwLock};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::bridge::{
    DataSessionContext, DataSessionHandler, LoopbackBridge, LoopbackBridgeHandle,
    PrewarmedStreamPool,
};
use crate::config::TailCableConfig;
use crate::control::{evaluate_flash_warning, ControlClient};
use crate::ipc::{LocalAttachmentInfo, LocalUsbDeviceInfo};
use crate::lease::{PortStickyLeaseManager, PresentUsbDevice};
use crate::{DaemonError, Result};

/// Creates a production embedded Tailscale [`MeshTransport`] backed by `tailcable-net-tsnet`.
pub fn create_tsnet_transport(config: &TailCableConfig) -> Result<Arc<dyn MeshTransport>> {
    config.validate()?;
    Ok(Arc::new(TsnetTransport::new()) as Arc<dyn MeshTransport>)
}

/// Creates and starts a production embedded Tailscale [`MeshTransport`] using `config`.
pub async fn create_and_start_tsnet_transport(
    config: &TailCableConfig,
) -> Result<(Arc<dyn MeshTransport>, MeshNodeInfo)> {
    let transport = create_tsnet_transport(config)?;
    let info = transport.start(config.to_mesh_config()).await?;
    Ok((transport, info))
}

/// Host-side [`DataSessionHandler`] that serves authenticated `:32400` streams via
/// [`tailcable_usbip::UsbIpServerSession`].
///
/// Security invariant: each session is strictly scoped to the single `ctx.busid`
/// authorized by the consumed one-time `session_token`, preventing a peer leased on
/// one slot from importing another slot registered in the shared [`DeviceRegistry`].
pub struct UsbIpDataHandler {
    registry: Arc<DeviceRegistry>,
}

impl UsbIpDataHandler {
    /// Creates a new `UsbIpDataHandler` backed by `registry`.
    pub fn new(registry: Arc<DeviceRegistry>) -> Arc<Self> {
        Arc::new(Self { registry })
    }

    /// Returns the underlying shared [`DeviceRegistry`].
    pub fn registry(&self) -> &Arc<DeviceRegistry> {
        &self.registry
    }
}

#[async_trait]
impl DataSessionHandler for UsbIpDataHandler {
    async fn handle_session(
        &self,
        stream: Box<dyn AsyncMeshStream>,
        ctx: DataSessionContext,
    ) -> Result<()> {
        if let Some(fast_path) = ctx.fast_path {
            return Err(DaemonError::UsbIp(format!(
                "fast-path {:?} stream dispatched to USB/IP handler for busid '{}'",
                fast_path, ctx.busid
            )));
        }

        let Some(backend) = self.registry.get(&ctx.busid) else {
            return Err(DaemonError::UsbIp(format!(
                "no USB/IP backend registered for authorized busid '{}'",
                ctx.busid
            )));
        };

        // Strictly scope the USB/IP session to the single authorized device so the peer
        // cannot enumerate or import any other shared USB device on this host.
        let session = UsbIpServerSession::single_device(backend);
        session
            .serve(stream)
            .await
            .map_err(|err| DaemonError::UsbIp(err.to_string()))
    }
}

/// Pluggable factory that opens a physical (or mock) [`UsbDeviceBackend`] from an
/// enumerated USB device descriptor.
#[async_trait]
pub trait HostDeviceBackendFactory: Send + Sync {
    async fn open_device(&self, dev: &EnumeratedUsbDevice) -> Result<Arc<dyn UsbDeviceBackend>>;
}

/// Live cross-platform [`HostDeviceBackendFactory`] opening physical USB devices via `nusb`.
#[derive(Debug, Default)]
pub struct NusbDeviceBackendFactory {
    control_timeout: Option<Duration>,
}

impl NusbDeviceBackendFactory {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn with_control_timeout(timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            control_timeout: Some(timeout),
        })
    }
}

#[async_trait]
impl HostDeviceBackendFactory for NusbDeviceBackendFactory {
    async fn open_device(&self, dev: &EnumeratedUsbDevice) -> Result<Arc<dyn UsbDeviceBackend>> {
        let devices = nusb::list_devices()
            .await
            .map_err(|err| DaemonError::UsbIp(format!("nusb list_devices failed: {err}")))?;

        let info = devices
            .into_iter()
            .find(|candidate| {
                candidate.bus_id() == dev.bus_id
                    && candidate.port_chain() == dev.port_chain.as_slice()
                    && candidate.device_address() == dev.device_address
                    && candidate.vendor_id() == dev.summary.vid
                    && candidate.product_id() == dev.summary.pid
            })
            .ok_or_else(|| {
                DaemonError::UsbIp(format!(
                    "USB device '{}' ({:04x}:{:04x}) not found when opening nusb handle",
                    dev.busid, dev.summary.vid, dev.summary.pid
                ))
            })?;

        let mut cfg = NusbBackendConfig {
            busid_override: Some(dev.busid.clone()),
            ..NusbBackendConfig::default()
        };
        if let Some(timeout) = self.control_timeout {
            cfg.control_timeout = timeout;
        }

        let backend = NusbBackend::open(&info, cfg)
            .await
            .map_err(|err| DaemonError::UsbIp(format!("failed to open nusb device: {err}")))?;

        Ok(Arc::new(backend) as Arc<dyn UsbDeviceBackend>)
    }
}

/// Converts a `tailcable-sys` [`EnumeratedUsbDevice`] into a lease-manager [`PresentUsbDevice`].
pub fn enumerated_to_present(dev: &EnumeratedUsbDevice) -> PresentUsbDevice {
    PresentUsbDevice {
        bus_id: dev.bus_id.clone(),
        port_chain: dev.port_chain.clone(),
        busid: dev.busid.clone(),
        summary: dev.summary.clone(),
    }
}

/// Running handle to a spawned [`HostHotplugBridge`] watcher task.
pub struct HostHotplugHandle {
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl HostHotplugHandle {
    /// Gracefully stops the hotplug watcher task.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for HostHotplugHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Bridges OS USB topology & hotplug events (`TopologyProvider`) with
/// [`PortStickyLeaseManager`] and [`DeviceRegistry`] for live USB/IP sharing.
pub struct HostHotplugBridge {
    topology: Arc<dyn TopologyProvider>,
    leases: Arc<PortStickyLeaseManager>,
    registry: Arc<DeviceRegistry>,
    backend_factory: Arc<dyn HostDeviceBackendFactory>,
}

impl HostHotplugBridge {
    /// Creates a `HostHotplugBridge` with explicit providers (useful for tests and custom backends).
    pub fn new(
        topology: Arc<dyn TopologyProvider>,
        leases: Arc<PortStickyLeaseManager>,
        registry: Arc<DeviceRegistry>,
        backend_factory: Arc<dyn HostDeviceBackendFactory>,
    ) -> Arc<Self> {
        Arc::new(Self {
            topology,
            leases,
            registry,
            backend_factory,
        })
    }

    /// Creates a live OS-native `HostHotplugBridge` using [`default_topology_provider`] and [`NusbDeviceBackendFactory`].
    pub fn live(leases: Arc<PortStickyLeaseManager>, registry: Arc<DeviceRegistry>) -> Arc<Self> {
        let topology: Arc<dyn TopologyProvider> = Arc::from(default_topology_provider());
        Self::new(topology, leases, registry, NusbDeviceBackendFactory::new())
    }

    /// Enumerates locally connected physical USB devices with resolved USB2/USB3 companion ports
    /// and marks whether each device matches a currently shared slot.
    pub fn list_local_devices(&self) -> Result<Vec<LocalUsbDeviceInfo>> {
        let devices = self.topology.list_devices()?;
        let shared_slots = self.leases.list_shared_slots();
        let mut out = Vec::with_capacity(devices.len());

        for dev in devices {
            let slot = self.topology.resolve_physical_slot(&dev);
            let shared = shared_slots.iter().any(|s| {
                s.share_mode
                    .matches_device(&dev.bus_id, &dev.port_chain, &dev.summary)
            });
            out.push(LocalUsbDeviceInfo {
                busid: dev.busid,
                slot,
                device: dev.summary,
                shared,
            });
        }

        Ok(out)
    }

    /// Enriches a [`ShareMode::PortSticky`] rule with OS-resolved USB2/USB3 companion ports
    /// when `companion_ports` was left empty by the caller (e.g. `tailcable share --port 2-3`).
    pub fn enrich_share_mode(&self, slot_id: &str, share_mode: ShareMode) -> ShareMode {
        let ShareMode::PortSticky(mut phys) = share_mode else {
            return share_mode;
        };
        if !phys.companion_ports.is_empty() {
            return ShareMode::PortSticky(phys);
        }

        if let Ok(devices) = self.topology.list_devices() {
            if let Some(dev) = devices
                .iter()
                .find(|d| phys.matches_port(&d.bus_id, &d.port_chain) || d.busid == slot_id)
            {
                let resolved = self.topology.resolve_physical_slot(dev);
                for companion in resolved.companion_ports {
                    phys.add_companion_port(companion);
                }
            }
        }

        ShareMode::PortSticky(phys)
    }

    /// Opens and registers any currently plugged-in device matching `slot_id` in [`DeviceRegistry`]
    /// and notifies [`PortStickyLeaseManager`].
    pub async fn sync_slot_device(&self, slot_id: &str) -> Result<Option<PresentUsbDevice>> {
        let Some(slot_info) = self
            .leases
            .list_shared_slots()
            .into_iter()
            .find(|s| s.slot_id == slot_id)
        else {
            return Ok(None);
        };

        let devices = self.topology.list_devices()?;
        let Some(dev) = devices.into_iter().find(|d| {
            slot_info
                .share_mode
                .matches_device(&d.bus_id, &d.port_chain, &d.summary)
        }) else {
            return Ok(None);
        };

        self.capture_and_notify(&dev).await?;
        Ok(Some(enumerated_to_present(&dev)))
    }

    /// Scans all currently connected USB devices and captures any that match shared slots.
    pub async fn sync_all_shared_slots(&self) -> Result<usize> {
        let devices = self.topology.list_devices()?;
        let shared_slots = self.leases.list_shared_slots();
        let mut captured = 0usize;

        for dev in devices {
            let matches_any = shared_slots.iter().any(|s| {
                s.share_mode
                    .matches_device(&dev.bus_id, &dev.port_chain, &dev.summary)
            });
            if matches_any {
                match self.capture_and_notify(&dev).await {
                    Ok(()) => captured += 1,
                    Err(err) => {
                        warn!(
                            busid = %dev.busid,
                            error = %err,
                            "failed to capture initially connected shared USB device"
                        );
                    }
                }
            }
        }

        Ok(captured)
    }

    /// Processes a single [`HotplugEvent`] from `TopologyProvider::watch_hotplug()`.
    pub async fn handle_hotplug_event(&self, event: HotplugEvent) {
        match event {
            HotplugEvent::Connected(dev) => {
                let matches_any = self.leases.list_shared_slots().iter().any(|slot| {
                    slot.share_mode
                        .matches_device(&dev.bus_id, &dev.port_chain, &dev.summary)
                });
                if !matches_any {
                    return;
                }
                if let Err(err) = self.capture_and_notify(&dev).await {
                    warn!(
                        busid = %dev.busid,
                        vid = format_args!("{:04x}", dev.summary.vid),
                        pid = format_args!("{:04x}", dev.summary.pid),
                        error = %err,
                        "failed to capture newly arrived shared USB device"
                    );
                }
            }
            HotplugEvent::Disconnected {
                device_id,
                last_known,
            } => {
                if let Some(dev) = last_known {
                    self.registry.unregister(&dev.busid);
                    let notes = self.leases.on_device_departed(
                        &dev.bus_id,
                        &dev.port_chain,
                        format!("usb device disconnected ({device_id})"),
                    );
                    debug!(
                        busid = %dev.busid,
                        notifications = notes.len(),
                        "processed USB departure"
                    );
                }
            }
        }
    }

    /// Unregisters a device from [`DeviceRegistry`] (e.g. when a slot is unshared).
    pub fn unregister_busid(&self, busid: &str) {
        self.registry.unregister(busid);
    }

    /// Starts watching live OS USB hotplug events in a background task.
    pub fn spawn_watcher(self: Arc<Self>) -> Result<HostHotplugHandle> {
        let mut rx = self.topology.watch_hotplug()?;
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    maybe_event = rx.recv() => {
                        match maybe_event {
                            Some(event) => self.handle_hotplug_event(event).await,
                            None => break,
                        }
                    }
                }
            }
        });

        Ok(HostHotplugHandle {
            shutdown_tx,
            task: Some(task),
        })
    }

    async fn capture_and_notify(&self, dev: &EnumeratedUsbDevice) -> Result<()> {
        let backend = self.backend_factory.open_device(dev).await?;
        // Register in DeviceRegistry BEFORE emitting SlotDeviceReady so an immediate
        // client OP_REQ_IMPORT after receiving the event never races with registration.
        self.registry
            .register_with_busid(dev.busid.clone(), backend);
        let present = enumerated_to_present(dev);
        let notes = self.leases.on_device_arrived(present);
        info!(
            busid = %dev.busid,
            mode = %dev.summary.inferred_mode,
            notifications = notes.len(),
            "captured USB device for shared slot"
        );
        Ok(())
    }
}

/// Lifecycle events emitted by [`StickyAttachSupervisor`] to an optional [`ClientAttachHook`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StickyAttachEvent {
    /// Device is ready and bridged on `local_bridge_addr` (and attached to VHCI when configured).
    Attached {
        slot_id: String,
        busid: String,
        local_bridge_addr: SocketAddr,
        device: Box<UsbDeviceSummary>,
        vhci_handle: Option<AttachedPortHandle>,
    },
    /// Physical device disconnected on host and entered re-enumeration grace window; old VHCI
    /// port and loopback bridge were cleanly detached while retaining the exclusive lease.
    Reenumerating {
        slot_id: String,
        reason: String,
        grace_ms: u64,
    },
    /// Host revoked the lease (unshared or expired).
    Revoked { slot_id: String, reason: String },
    /// Link telemetry crossed a DERP relay or high-RTT flashing warning threshold.
    LinkWarning { slot_id: String, warning: String },
}

/// Injectable observer hook for [`StickyAttachSupervisor`] lifecycle transitions
/// (ideal for CLI live status displays and E2E re-enumeration tests without kernel VHCI).
#[async_trait]
pub trait ClientAttachHook: Send + Sync {
    async fn on_event(&self, event: StickyAttachEvent);
}

/// Startup parameters for [`StickyAttachSupervisor`].
#[derive(Debug, Clone)]
pub struct StickyAttachConfig {
    pub peer_addr: String,
    pub control_port: u16,
    pub slot_id: String,
    pub sticky: bool,
    pub prewarm_pool_size: usize,
    pub derp_warn_rtt_ms: f32,
}

/// Running handle to a client-side [`StickyAttachSupervisor`].
pub struct StickyAttachHandle {
    attachment_id: String,
    snapshot: Arc<RwLock<LocalAttachmentInfo>>,
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl StickyAttachHandle {
    /// Returns the attachment identifier (`"<peer_addr>/<slot_id>"`).
    pub fn attachment_id(&self) -> &str {
        &self.attachment_id
    }

    /// Returns a live snapshot of this attachment's current state, `busid`, and `local_bridge_addr`.
    pub async fn info(&self) -> LocalAttachmentInfo {
        self.snapshot.read().await.clone()
    }

    /// Gracefully detaches VHCI, stops the loopback bridge, releases the remote lease,
    /// and awaits supervisor task completion.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for StickyAttachHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Computes a deterministic 32-bit USB/IP `devid` from a canonical `busid` string (e.g. `"1-3"`).
pub fn devid_from_busid(busid: &str) -> u32 {
    if let Some(addr) = PortAddress::parse_canonical(busid) {
        let busnum = addr.bus_id.parse::<u8>().ok();
        let devnum = addr.port_chain.last().copied().unwrap_or(1);
        compute_devid(&addr.bus_id, busnum, devnum)
    } else {
        compute_devid(busid, None, 1)
    }
}

/// Client-side supervisor maintaining an exclusive slot lease, background heartbeats,
/// pre-warmed Data Plane stream pool, local `LoopbackBridge`, and automatic VHCI
/// detach/reattach across USB2/USB3 mode-switch re-enumerations.
pub struct StickyAttachSupervisor;

impl StickyAttachSupervisor {
    /// Connects to the remote Host Control Plane, acquires the lease, attaches any initially
    /// present device, and spawns the background heartbeat & re-enumeration supervisor task.
    pub async fn start(
        transport: Arc<dyn MeshTransport>,
        cfg: StickyAttachConfig,
        vhci: Option<Arc<dyn ClientVhciAdapter>>,
        hook: Option<Arc<dyn ClientAttachHook>>,
    ) -> Result<StickyAttachHandle> {
        let client =
            ControlClient::connect(transport.as_ref(), &cfg.peer_addr, cfg.control_port).await?;
        let mut event_rx = client
            .take_event_rx()
            .await
            .unwrap_or_else(|| client.subscribe_events());

        let caps = ClientCapabilities {
            platform: std::env::consts::OS.to_string(),
            supports_usbip: true,
            supports_fastpath_serial: cfg!(target_os = "macos"),
            supports_fastpath_adb: cfg!(target_os = "macos"),
            sticky_reenumeration: cfg.sticky,
        };

        let acquired = client.acquire_lease(&cfg.slot_id, caps).await?;
        let lease_id = acquired.lease.lease_id.clone();
        let heartbeat_ms = acquired.lease.heartbeat_interval_ms.clamp(250, 15_000);
        let mut active_data_port = acquired.data_port;

        let mut pool = PrewarmedStreamPool::new(
            Arc::clone(&transport),
            cfg.peer_addr.clone(),
            active_data_port,
            cfg.prewarm_pool_size,
        );
        if cfg.prewarm_pool_size > 0 {
            if let Err(err) = pool.warm_up().await {
                debug!(error = %err, "initial pre-warm pool fill skipped");
            }
        }

        let mut active_bridge: Option<LoopbackBridgeHandle> = None;
        let mut active_vhci: Option<AttachedPortHandle> = None;

        let (initial_local_addr, initial_state) = if let (Some(busid), Some(device), Some(token)) =
            (&acquired.busid, &acquired.device, &acquired.session_token)
        {
            match LoopbackBridge::start_with_pool(
                &pool,
                DataStreamHandshake::new(token.clone(), busid.clone()),
            )
            .await
            {
                Ok(bridge) => {
                    let local_addr = bridge.local_addr();
                    let vhci_handle = if let Some(adapter) = &vhci {
                        match adapter
                            .attach(local_addr, busid, devid_from_busid(busid), device.speed)
                            .await
                        {
                            Ok(handle) => Some(handle),
                            Err(err) => {
                                let _ = bridge.shutdown().await;
                                let _ = client.release_lease(&lease_id).await;
                                return Err(err.into());
                            }
                        }
                    } else {
                        None
                    };

                    if let Some(h) = &hook {
                        h.on_event(StickyAttachEvent::Attached {
                            slot_id: cfg.slot_id.clone(),
                            busid: busid.clone(),
                            local_bridge_addr: local_addr,
                            device: Box::new(device.clone()),
                            vhci_handle: vhci_handle.clone(),
                        })
                        .await;
                    }

                    active_bridge = Some(bridge);
                    active_vhci = vhci_handle;
                    (Some(local_addr), SlotState::Attached)
                }
                Err(err) => {
                    let _ = client.release_lease(&lease_id).await;
                    return Err(err);
                }
            }
        } else {
            (None, SlotState::WaitingDevice)
        };

        let attachment_id = format!("{}/{}", cfg.peer_addr, cfg.slot_id);
        let snapshot = Arc::new(RwLock::new(LocalAttachmentInfo {
            attachment_id: attachment_id.clone(),
            peer_addr: cfg.peer_addr.clone(),
            slot_id: cfg.slot_id.clone(),
            lease_id: lease_id.clone(),
            sticky: cfg.sticky,
            busid: acquired.busid,
            local_bridge_addr: initial_local_addr,
            state: initial_state,
            link_warning: None,
        }));

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let task_snapshot = Arc::clone(&snapshot);

        let task = tokio::spawn(async move {
            let mut heartbeat_tick = tokio::time::interval(Duration::from_millis(heartbeat_ms));
            heartbeat_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Consume immediate tick so the first heartbeat fires after heartbeat_ms.
            heartbeat_tick.tick().await;

            let mut lease_still_active = true;
            let mut had_attached = active_bridge.is_some();

            loop {
                tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    _ = heartbeat_tick.tick() => {
                        if let Err(err) = client.heartbeat(&lease_id).await {
                            warn!(lease_id = %lease_id, error = %err, "sticky lease heartbeat failed");
                            break;
                        }
                    }
                    ev = event_rx.recv() => {
                        match ev {
                            Ok(HostPushEvent::SlotReenumerating {
                                lease_id: ev_lease,
                                slot_id,
                                reason,
                                grace_ms,
                            }) if ev_lease == lease_id => {
                                detach_active_transport(&vhci, &mut active_vhci, &mut active_bridge).await;
                                {
                                    let mut guard = task_snapshot.write().await;
                                    guard.state = SlotState::Reenumerating;
                                    guard.local_bridge_addr = None;
                                }
                                if let Some(h) = &hook {
                                    h.on_event(StickyAttachEvent::Reenumerating {
                                        slot_id,
                                        reason,
                                        grace_ms,
                                    })
                                    .await;
                                }
                                if !cfg.sticky && had_attached {
                                    break;
                                }
                                if cfg.prewarm_pool_size > 0 {
                                    let warm_pool = Arc::clone(&pool);
                                    tokio::spawn(async move {
                                        let _ = warm_pool.warm_up().await;
                                    });
                                }
                            }
                            Ok(HostPushEvent::SlotDeviceReady {
                                lease_id: ev_lease,
                                slot_id,
                                busid,
                                device,
                                session_token,
                                data_port,
                            }) if ev_lease == lease_id => {
                                if !cfg.sticky && had_attached {
                                    continue;
                                }
                                detach_active_transport(&vhci, &mut active_vhci, &mut active_bridge).await;

                                if data_port != active_data_port {
                                    active_data_port = data_port;
                                    pool = PrewarmedStreamPool::new(
                                        Arc::clone(&transport),
                                        cfg.peer_addr.clone(),
                                        active_data_port,
                                        cfg.prewarm_pool_size,
                                    );
                                }

                                match LoopbackBridge::start_with_pool(
                                    &pool,
                                    DataStreamHandshake::new(session_token, busid.clone()),
                                )
                                .await
                                {
                                    Ok(bridge) => {
                                        let local_addr = bridge.local_addr();
                                        let vhci_handle = if let Some(adapter) = &vhci {
                                            match adapter
                                                .attach(
                                                    local_addr,
                                                    &busid,
                                                    devid_from_busid(&busid),
                                                    device.speed,
                                                )
                                                .await
                                            {
                                                Ok(handle) => Some(handle),
                                                Err(err) => {
                                                    warn!(
                                                        busid = %busid,
                                                        error = %err,
                                                        "VHCI reattach failed after re-enumeration"
                                                    );
                                                    let _ = bridge.shutdown().await;
                                                    continue;
                                                }
                                            }
                                        } else {
                                            None
                                        };

                                        {
                                            let mut guard = task_snapshot.write().await;
                                            guard.state = SlotState::Attached;
                                            guard.busid = Some(busid.clone());
                                            guard.local_bridge_addr = Some(local_addr);
                                        }

                                        if let Some(h) = &hook {
                                            h.on_event(StickyAttachEvent::Attached {
                                                slot_id,
                                                busid,
                                                local_bridge_addr: local_addr,
                                                device: Box::new(device),
                                                vhci_handle: vhci_handle.clone(),
                                            })
                                            .await;
                                        }

                                        active_bridge = Some(bridge);
                                        active_vhci = vhci_handle;
                                        had_attached = true;
                                    }
                                    Err(err) => {
                                        warn!(
                                            busid = %busid,
                                            error = %err,
                                            "failed to establish loopback bridge on SlotDeviceReady"
                                        );
                                    }
                                }
                            }
                            Ok(HostPushEvent::SlotRevoked {
                                lease_id: ev_lease,
                                slot_id,
                                reason,
                            }) if ev_lease == lease_id => {
                                lease_still_active = false;
                                detach_active_transport(&vhci, &mut active_vhci, &mut active_bridge).await;
                                {
                                    let mut guard = task_snapshot.write().await;
                                    guard.state = SlotState::Available;
                                    guard.local_bridge_addr = None;
                                }
                                if let Some(h) = &hook {
                                    h.on_event(StickyAttachEvent::Revoked { slot_id, reason }).await;
                                }
                                break;
                            }
                            Ok(HostPushEvent::LinkTelemetry(tel)) => {
                                let warning = evaluate_flash_warning(&tel, cfg.derp_warn_rtt_ms);
                                {
                                    let mut guard = task_snapshot.write().await;
                                    guard.link_warning = warning.clone();
                                }
                                if let Some(warning) = warning {
                                    if let Some(h) = &hook {
                                        h.on_event(StickyAttachEvent::LinkWarning {
                                            slot_id: cfg.slot_id.clone(),
                                            warning,
                                        })
                                        .await;
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                debug!(skipped, "sticky supervisor skipped lagged events");
                            }
                            Err(broadcast::error::RecvError::Closed) => {
                                break;
                            }
                        }
                    }
                }
            }

            detach_active_transport(&vhci, &mut active_vhci, &mut active_bridge).await;
            if lease_still_active {
                let _ = client.release_lease(&lease_id).await;
            }
            client.close();
        });

        Ok(StickyAttachHandle {
            attachment_id,
            snapshot,
            shutdown_tx,
            task: Some(task),
        })
    }
}

async fn detach_active_transport(
    vhci: &Option<Arc<dyn ClientVhciAdapter>>,
    active_vhci: &mut Option<AttachedPortHandle>,
    active_bridge: &mut Option<LoopbackBridgeHandle>,
) {
    if let (Some(adapter), Some(handle)) = (vhci, active_vhci.take()) {
        if let Err(err) = adapter.detach(&handle).await {
            warn!(rhport = handle.rhport, busid = %handle.busid, error = %err, "VHCI detach failed");
        }
    }
    if let Some(bridge) = active_bridge.take() {
        let _ = bridge.shutdown().await;
    }
}
