//! TailCable daemon core and live runtime orchestration.
//!
//! Coordinates persistent `tailcable.toml` configuration, the Port-Sticky USB
//! lease state machine (`PortStickyLeaseManager`), Control Plane RPC & push
//! events (`ControlServer` / `ControlClient`), client Loopback TCP Bridge +
//! pre-warmed stream pool + host Data Plane listener (`bridge`), local CLI
//! IPC (`ipc`), and concrete `tsnet` / `usbip` / `tailcable-sys` runtime wiring (`runtime`).

pub mod bridge;
pub mod config;
pub mod control;
pub mod ipc;
pub mod lease;
pub mod nfs;
pub mod runtime;
pub mod webdav;

use std::collections::HashMap;
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;

use async_trait::async_trait;
use tailcable_net::{LanTransport, MeshTransport};
use tailcable_proto::ControlError;
use tailcable_sys::{ClientVhciAdapter, TopologyProvider};
use tailcable_usbip::DeviceRegistry;
use tokio::sync::{watch, Mutex};

pub use bridge::{
    BridgeStats, DataPlaneServer, DataPlaneServerHandle, DataSessionContext, DataSessionHandler,
    LoopbackBridge, LoopbackBridgeHandle, PrewarmedStreamPool, DEFAULT_DATA_HANDSHAKE_TIMEOUT,
    DEFAULT_PREWARM_MAX_IDLE, LOOPBACK_SOCKET_BUF_BYTES,
};
pub use config::{SavedShareConfig, TailCableConfig};
pub use control::{
    assess_link_quality, evaluate_flash_warning, AcquiredLease, ControlClient, ControlServer,
    ControlServerConfig, ControlServerHandle, FastPathGrant, LinkAssessment,
};
pub use ipc::{
    IpcClient, IpcEndpoint, IpcHandler, IpcRequest, IpcResponse, IpcServer, IpcServerHandle,
    LocalAttachmentInfo, LocalUsbDeviceInfo, DEFAULT_WINDOWS_IPC_PORT,
};
pub use lease::{
    AcquireLeaseOutcome, ConsumedSessionToken, FastPathOutcome, LeaseManagerConfig,
    LeaseNotification, PortStickyLeaseManager, PresentUsbDevice, SlotLifecycleState,
    TokenValidationError,
};
pub use nfs::{serve_nfs_stream, NfsExportState, NfsServerConfig};
pub use runtime::{
    create_and_start_transport_for_config, create_and_start_tsnet_transport,
    create_transport_for_config, create_tsnet_transport, devid_from_busid, enumerated_to_present,
    find_adb_binary, AdbTransportFactory, BuiltTransport, ClientAttachHook, EnumeratedDeviceMap,
    HostDeviceBackendFactory, HostHotplugBridge, HostHotplugHandle, NfsExportStateMap,
    NusbAdbTransportFactory, NusbDeviceBackendFactory, StickyAttachConfig, StickyAttachEvent,
    StickyAttachHandle, StickyAttachOptions, StickyAttachSupervisor, StorageExportMap,
    StorageVolumeResolver, SysStorageVolumeResolver, UsbIpDataHandler, ADB_FASTPATH_PORT_END,
    ADB_FASTPATH_PORT_START, STORAGE_FASTPATH_PORT_END, STORAGE_FASTPATH_PORT_START,
};
pub use tailcable_net::{
    HybridTransport, LanConfig, LanDiscoveredPeer, LanPairingCode, OutgoingLanPairInfo,
    PairedLanPeer, PendingLanPairRequest, TransportMode, DEFAULT_LAN_DISCOVERY_PORT,
    DEFAULT_LAN_PAIR_PORT,
};
pub use webdav::{serve_webdav_stream, WebDavExportRoot, WebDavLockTable, WebDavVolume};

/// Result alias for `tailcable-daemon` operations.
pub type Result<T> = std::result::Result<T, DaemonError>;

/// Errors returned by `tailcable-daemon` components.
#[derive(Debug, thiserror::Error)]
pub enum DaemonError {
    #[error("invalid daemon configuration: {0}")]
    InvalidConfig(String),

    #[error("control plane connection closed")]
    ControlClosed,

    #[error("local IPC connection closed")]
    IpcClosed,

    #[error("remote control error ({:?}): {}", .0.code, .0.message)]
    RemoteControl(ControlError),

    #[error("unexpected control plane response: {0}")]
    UnexpectedResponse(String),

    #[error("background task join error: {0}")]
    TaskJoin(String),

    #[error("USB/IP session error: {0}")]
    UsbIp(String),

    #[error("platform sys error: {0}")]
    Sys(#[from] tailcable_sys::SysError),

    #[error("mesh transport error: {0}")]
    Net(#[from] tailcable_net::NetError),

    #[error("protocol error: {0}")]
    Proto(#[from] tailcable_proto::ProtoError),

    #[error("toml deserialization error: {0}")]
    TomlDe(#[from] toml::de::Error),

    #[error("toml serialization error: {0}")]
    TomlSer(#[from] toml::ser::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// Optional platform & runtime adapters plugged into [`TailCableDaemon`].
#[derive(Default)]
struct RuntimeWiring {
    registry: Option<Arc<DeviceRegistry>>,
    hotplug: Option<Arc<HostHotplugBridge>>,
    adb_factory: Option<Arc<dyn AdbTransportFactory>>,
    storage_resolver: Option<Arc<dyn StorageVolumeResolver>>,
    prefer_host_storage_fastpath: Option<bool>,
    vhci: Option<Arc<dyn ClientVhciAdapter>>,
    attach_hook: Option<Arc<dyn ClientAttachHook>>,
    lan: Option<Arc<LanTransport>>,
    prefer_adb_fastpath: bool,
    auto_adb_connect: bool,
    prefer_storage_fastpath: bool,
    auto_mount_storage: bool,
    prefer_storage_nfs: Option<bool>,
}

/// High-level TailCable daemon coordinating [`MeshTransport`], [`PortStickyLeaseManager`],
/// Control Plane, Data Plane (`UsbIpDataHandler`), OS hotplug bridge, sticky re-attach
/// supervisors, and local CLI IPC.
pub struct TailCableDaemon {
    config: TailCableConfig,
    transport: Arc<dyn MeshTransport>,
    leases: Arc<PortStickyLeaseManager>,
    wiring: StdRwLock<RuntimeWiring>,
    local_devices: Mutex<Vec<LocalUsbDeviceInfo>>,
    attachments: Arc<Mutex<HashMap<String, StickyAttachHandle>>>,
    shutdown_tx: watch::Sender<bool>,
}

impl TailCableDaemon {
    /// Creates a new `TailCableDaemon` backed by `transport` and loads any saved share policies.
    pub fn new(config: TailCableConfig, transport: Arc<dyn MeshTransport>) -> Result<Arc<Self>> {
        config.validate()?;
        let lease_cfg = LeaseManagerConfig {
            data_port: config.data_port,
            lease_timeout: Duration::from_millis(config.lease_timeout_ms),
            heartbeat_interval: Duration::from_millis(config.heartbeat_interval_ms),
            reenum_grace: Duration::from_millis(config.reenum_grace_ms),
            session_token_ttl: Duration::from_millis(config.session_token_ttl_ms),
        };
        let leases = Arc::new(PortStickyLeaseManager::new(lease_cfg));
        for saved in &config.saved_shares {
            leases.share_slot(
                saved.slot_id.clone(),
                saved.share_mode.clone(),
                saved.policy.clone(),
                None,
            );
        }
        let (shutdown_tx, _) = watch::channel(false);

        Ok(Arc::new(Self {
            config,
            transport,
            leases,
            wiring: StdRwLock::new(RuntimeWiring::default()),
            local_devices: Mutex::new(Vec::new()),
            attachments: Arc::new(Mutex::new(HashMap::new())),
            shutdown_tx,
        }))
    }

    /// Creates a `TailCableDaemon` from a [`BuiltTransport`] (`Lan`, `Tailscale`, or `Hybrid`),
    /// automatically wiring its [`LanTransport`] handle for LAN discovery & pairing IPC commands.
    pub fn with_built_transport(
        config: TailCableConfig,
        built: BuiltTransport,
    ) -> Result<Arc<Self>> {
        let daemon = Self::new(config, built.transport)?;
        daemon.set_lan_transport(built.lan);
        Ok(daemon)
    }

    /// Wires or clears the [`LanTransport`] handle serving LAN discovery and pairing IPC commands.
    pub fn set_lan_transport(&self, lan: Option<Arc<LanTransport>>) {
        let mut guard = self
            .wiring
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.lan = lan;
    }

    /// Returns the wired [`LanTransport`] handle, if LAN or Hybrid mode is active.
    pub fn lan_transport(&self) -> Option<Arc<LanTransport>> {
        self.wiring
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .lan
            .clone()
    }

    /// Configures live OS topology, `DeviceRegistry`, and `NusbDeviceBackendFactory`
    /// (plus optional default `ClientVhciAdapter`).
    ///
    /// Automatically enables zero-VM native ADB fast-path routing on macOS (or whenever
    /// no local kernel VHCI adapter is available) so Android ADB devices attach instantly
    /// without needing a Linux Micro-VM.
    pub fn enable_live_runtime(&self, enable_vhci: bool) {
        let registry = Arc::new(DeviceRegistry::new());
        let hotplug = HostHotplugBridge::live(Arc::clone(&self.leases), Arc::clone(&registry));
        let vhci = if enable_vhci {
            tailcable_sys::default_vhci_adapter()
                .ok()
                .map(Arc::<dyn ClientVhciAdapter>::from)
        } else {
            None
        };
        let prefer_adb_fastpath = cfg!(target_os = "macos") || vhci.is_none();

        let mut guard = self
            .wiring
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.registry = Some(registry);
        guard.hotplug = Some(hotplug);
        guard.vhci = vhci;
        guard.prefer_adb_fastpath = prefer_adb_fastpath;
        guard.auto_adb_connect = true;
        guard.auto_mount_storage = true;
    }

    /// Explicitly configures whether ADB devices should route via the zero-VM native ADB
    /// fast-path (`127.0.0.1:15555..15575`) when attaching via IPC.
    pub fn set_prefer_adb_fastpath(&self, prefer: bool) {
        let mut guard = self
            .wiring
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.prefer_adb_fastpath = prefer;
    }

    /// Explicitly configures whether client attachments should force Storage Fast-Path for
    /// Mass Storage devices even when Host A did not advertise it (default `false` so Windows/Linux
    /// hosts keep raw USB/IP block passthrough while macOS hosts advertise Storage Fast-Path).
    pub fn set_prefer_storage_fastpath(&self, prefer: bool) {
        let mut guard = self
            .wiring
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.prefer_storage_fastpath = prefer;
    }

    /// Explicitly enables or disables client OS storage auto-mounting on Storage Fast-Path attach.
    pub fn set_auto_mount_storage(&self, auto_mount: bool) {
        let mut guard = self
            .wiring
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.auto_mount_storage = auto_mount;
    }

    /// Explicitly overrides whether client Storage Fast-Path attachments use embedded NFSv3
    /// (`FastPathKind::StorageNfs`) or WebDAV (`FastPathKind::Storage`). When unset, defaults to
    /// `true` on macOS and `false` on Windows/Linux.
    pub fn set_prefer_storage_nfs(&self, prefer: bool) {
        let mut guard = self
            .wiring
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.prefer_storage_nfs = Some(prefer);
    }

    /// Wires a custom host-side [`StorageVolumeResolver`] and optional host-side storage fast-path
    /// override (ideal for cross-platform E2E tests). Call before [`Self::set_host_runtime`] or
    /// pass via [`Self::set_host_runtime_with_storage`].
    pub fn set_storage_volume_resolver(
        &self,
        resolver: Option<Arc<dyn StorageVolumeResolver>>,
        prefer_host_storage_fastpath: Option<bool>,
    ) {
        let mut guard = self
            .wiring
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.storage_resolver = resolver;
        guard.prefer_host_storage_fastpath = prefer_host_storage_fastpath;
    }

    /// Returns the configured custom [`StorageVolumeResolver`], if any.
    pub fn storage_volume_resolver(&self) -> Option<Arc<dyn StorageVolumeResolver>> {
        self.wiring
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .storage_resolver
            .clone()
    }

    /// Wires a custom host-side [`AdbTransportFactory`] for serving [`FastPathKind::Adb`]
    /// data streams (defaults to live `nusb` [`NusbAdbTransportFactory`] when `None`).
    pub fn set_adb_transport_factory(&self, factory: Option<Arc<dyn AdbTransportFactory>>) {
        let mut guard = self
            .wiring
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.adb_factory = factory;
    }

    /// Returns the configured custom [`AdbTransportFactory`], if any.
    pub fn adb_transport_factory(&self) -> Option<Arc<dyn AdbTransportFactory>> {
        self.wiring
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .adb_factory
            .clone()
    }

    /// Wires explicit topology, device registry, and USB backend factory (ideal for tests).
    pub fn set_host_runtime(
        &self,
        topology: Arc<dyn TopologyProvider>,
        registry: Arc<DeviceRegistry>,
        backend_factory: Arc<dyn HostDeviceBackendFactory>,
    ) -> Arc<HostHotplugBridge> {
        let (storage_resolver, prefer_host_storage_fastpath) = {
            let guard = self
                .wiring
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                guard
                    .storage_resolver
                    .clone()
                    .unwrap_or_else(|| SysStorageVolumeResolver::new() as _),
                guard
                    .prefer_host_storage_fastpath
                    .unwrap_or(cfg!(any(target_os = "macos", target_os = "windows"))),
            )
        };
        let hotplug = HostHotplugBridge::with_storage_fastpath(
            topology,
            Arc::clone(&self.leases),
            Arc::clone(&registry),
            backend_factory,
            Arc::new(std::sync::Mutex::new(HashMap::new())),
            storage_resolver,
            prefer_host_storage_fastpath,
        );
        let mut guard = self
            .wiring
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.registry = Some(registry);
        guard.hotplug = Some(Arc::clone(&hotplug));
        hotplug
    }

    /// Sets the client-side [`ClientVhciAdapter`] invoked by [`StickyAttachSupervisor`].
    pub fn set_vhci_adapter(&self, vhci: Option<Arc<dyn ClientVhciAdapter>>) {
        let mut guard = self
            .wiring
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.vhci = vhci;
    }

    /// Sets an injectable [`ClientAttachHook`] invoked on sticky attach/re-enumeration transitions.
    pub fn set_attach_hook(&self, hook: Option<Arc<dyn ClientAttachHook>>) {
        let mut guard = self
            .wiring
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.attach_hook = hook;
    }

    /// Returns the daemon's active configuration.
    pub const fn config(&self) -> &TailCableConfig {
        &self.config
    }

    /// Returns the shared [`PortStickyLeaseManager`].
    pub fn leases(&self) -> &Arc<PortStickyLeaseManager> {
        &self.leases
    }

    /// Returns the underlying [`MeshTransport`].
    pub fn transport(&self) -> &Arc<dyn MeshTransport> {
        &self.transport
    }

    /// Returns the configured [`DeviceRegistry`], if host runtime is wired.
    pub fn device_registry(&self) -> Option<Arc<DeviceRegistry>> {
        self.wiring
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .registry
            .clone()
    }

    /// Returns the configured [`HostHotplugBridge`], if host runtime is wired.
    pub fn hotplug_bridge(&self) -> Option<Arc<HostHotplugBridge>> {
        self.wiring
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .hotplug
            .clone()
    }

    /// Subscribes to daemon shutdown notifications (triggered by `IpcRequest::Shutdown`).
    pub fn shutdown_signal(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Updates the fallback snapshot of locally enumerated physical USB devices reported by
    /// `ListLocal` when no live [`TopologyProvider`] is wired.
    pub async fn set_local_devices(&self, devices: Vec<LocalUsbDeviceInfo>) {
        *self.local_devices.lock().await = devices;
    }

    /// Starts Control Plane (`:control_port`), Data Plane (`:data_port`), and local IPC servers
    /// using an explicit [`DataSessionHandler`].
    pub async fn start_services(
        self: &Arc<Self>,
        data_handler: Arc<dyn DataSessionHandler>,
        ipc_endpoint: IpcEndpoint,
    ) -> Result<RunningDaemonServices> {
        let control = ControlServer::start(
            Arc::clone(&self.transport),
            Arc::clone(&self.leases),
            self.config.control_port,
            ControlServerConfig {
                derp_warn_rtt_ms: self.config.derp_warn_rtt_ms,
                ..ControlServerConfig::default()
            },
        )
        .await?;

        let data = DataPlaneServer::start(
            Arc::clone(&self.transport),
            Arc::clone(&self.leases),
            data_handler,
            self.config.data_port,
            DEFAULT_DATA_HANDSHAKE_TIMEOUT,
        )
        .await?;

        let ipc_handler: Arc<dyn IpcHandler> = Arc::clone(self) as Arc<dyn IpcHandler>;
        let ipc = IpcServer::start(ipc_endpoint, ipc_handler).await?;

        Ok(RunningDaemonServices {
            control,
            data,
            ipc,
            hotplug: None,
            attachments: Arc::clone(&self.attachments),
        })
    }

    /// Starts full live daemon services: syncs initially attached shared devices, spawns the OS
    /// USB hotplug watcher, serves USB/IP v1.1.1 over `:data_port` via [`UsbIpDataHandler`], and
    /// serves Control Plane + local CLI IPC.
    pub async fn start_live_services(
        self: &Arc<Self>,
        ipc_endpoint: IpcEndpoint,
    ) -> Result<RunningDaemonServices> {
        if self.device_registry().is_none() {
            self.enable_live_runtime(false);
        }

        let registry = self
            .device_registry()
            .unwrap_or_else(|| Arc::new(DeviceRegistry::new()));
        let adb_factory = self
            .adb_transport_factory()
            .unwrap_or_else(|| NusbAdbTransportFactory::new() as _);
        let storage_resolver = self
            .storage_volume_resolver()
            .unwrap_or_else(|| SysStorageVolumeResolver::new() as _);
        let enumerated_devices = self
            .hotplug_bridge()
            .map(|b| b.enumerated_devices())
            .unwrap_or_else(|| Arc::new(std::sync::Mutex::new(HashMap::new())));
        let storage_exports = self
            .hotplug_bridge()
            .map(|b| b.storage_exports())
            .unwrap_or_else(|| Arc::new(std::sync::Mutex::new(HashMap::new())));
        let nfs_exports = self
            .hotplug_bridge()
            .map(|b| b.nfs_exports())
            .unwrap_or_else(|| Arc::new(std::sync::Mutex::new(HashMap::new())));
        let data_handler = UsbIpDataHandler::with_storage_and_nfs_cache(
            registry,
            adb_factory,
            enumerated_devices,
            storage_exports,
            nfs_exports,
            storage_resolver,
        );

        let hotplug_handle = if let Some(bridge) = self.hotplug_bridge() {
            let _ = bridge.sync_all_shared_slots().await;
            Some(bridge.spawn_watcher()?)
        } else {
            None
        };

        let mut services = self.start_services(data_handler, ipc_endpoint).await?;
        services.hotplug = hotplug_handle;
        Ok(services)
    }

    async fn prune_finished_attachments(&self) {
        let mut guard = self.attachments.lock().await;
        guard.retain(|_, handle| !handle.is_finished());
    }
}

/// Active server handles owned by a running [`TailCableDaemon`].
pub struct RunningDaemonServices {
    pub control: ControlServerHandle,
    pub data: DataPlaneServerHandle,
    pub ipc: IpcServerHandle,
    pub hotplug: Option<HostHotplugHandle>,
    attachments: Arc<Mutex<HashMap<String, StickyAttachHandle>>>,
}

impl RunningDaemonServices {
    /// Gracefully detaches active client attachments (VHCI & WebDAV mounts) and stops
    /// hotplug watcher, IPC, Data Plane, and Control Plane listeners.
    pub async fn shutdown(self) {
        let drained: Vec<StickyAttachHandle> = {
            let mut guard = self.attachments.lock().await;
            guard.drain().map(|(_, handle)| handle).collect()
        };
        for handle in drained {
            handle.shutdown().await;
        }
        if let Some(hotplug) = self.hotplug {
            hotplug.shutdown().await;
        }
        self.ipc.shutdown().await;
        self.data.shutdown().await;
        self.control.shutdown().await;
    }
}

#[async_trait]
impl IpcHandler for TailCableDaemon {
    async fn handle(&self, request: IpcRequest) -> IpcResponse {
        match request {
            IpcRequest::Status => match self.transport.status().await {
                Ok(mesh) => {
                    let shared_slots = self.leases.list_shared_slots();
                    let mut guard = self.attachments.lock().await;
                    guard.retain(|_, handle| !handle.is_finished());
                    let mut attachments = Vec::with_capacity(guard.len());
                    for handle in guard.values() {
                        attachments.push(handle.info().await);
                    }
                    IpcResponse::Status {
                        mesh: Box::new(mesh),
                        shared_slots,
                        attachments,
                    }
                }
                Err(err) => IpcResponse::Error {
                    message: err.to_string(),
                },
            },
            IpcRequest::Peers => match self.transport.peers().await {
                Ok(peers) => IpcResponse::Peers { peers },
                Err(err) => IpcResponse::Error {
                    message: err.to_string(),
                },
            },
            IpcRequest::ListLocal => {
                if let Some(hotplug) = self.hotplug_bridge() {
                    match hotplug.list_local_devices() {
                        Ok(devices) => IpcResponse::LocalDevices { devices },
                        Err(err) => IpcResponse::Error {
                            message: err.to_string(),
                        },
                    }
                } else {
                    let devices = self.local_devices.lock().await.clone();
                    IpcResponse::LocalDevices { devices }
                }
            }
            IpcRequest::Share {
                slot_id,
                share_mode,
                policy,
            } => {
                let hotplug = self.hotplug_bridge();
                let effective_mode = match &hotplug {
                    Some(bridge) => bridge.enrich_share_mode(&slot_id, share_mode),
                    None => share_mode,
                };

                let mut slot =
                    self.leases
                        .share_slot(slot_id.clone(), effective_mode, policy, None);

                if let Some(bridge) = hotplug {
                    match bridge.sync_slot_device(&slot_id).await {
                        Ok(Some(_)) => {
                            if let Some(updated) = self
                                .leases
                                .list_shared_slots()
                                .into_iter()
                                .find(|s| s.slot_id == slot_id)
                            {
                                slot = updated;
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            tracing::warn!(
                                slot_id = %slot_id,
                                error = %err,
                                "shared slot registered, but immediate device capture failed"
                            );
                        }
                    }
                }

                IpcResponse::Shared {
                    slot: Box::new(slot),
                }
            }
            IpcRequest::Unshare { slot_id } => {
                let current_busid = self
                    .leases
                    .list_shared_slots()
                    .into_iter()
                    .find(|s| s.slot_id == slot_id)
                    .and_then(|s| s.busid);

                if self
                    .leases
                    .unshare_slot(&slot_id, "host unshared slot via CLI")
                    .is_some()
                {
                    if let (Some(busid), Some(bridge)) = (current_busid, self.hotplug_bridge()) {
                        bridge.unregister_busid(&busid);
                    }
                    IpcResponse::Unshared { slot_id }
                } else {
                    IpcResponse::Error {
                        message: format!("slot '{slot_id}' is not currently shared"),
                    }
                }
            }
            IpcRequest::RemoteList {
                peer_addr,
                control_port,
            } => {
                let port = control_port.unwrap_or(self.config.control_port);
                match ControlClient::connect(self.transport.as_ref(), &peer_addr, port).await {
                    Ok(client) => match client.list_shared_slots().await {
                        Ok(slots) => IpcResponse::RemoteSlots { peer_addr, slots },
                        Err(err) => IpcResponse::Error {
                            message: err.to_string(),
                        },
                    },
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                }
            }
            IpcRequest::Attach {
                peer_addr,
                slot_id,
                sticky,
                control_port,
            } => {
                self.prune_finished_attachments().await;
                let attachment_id = format!("{peer_addr}/{slot_id}");
                if self.attachments.lock().await.contains_key(&attachment_id) {
                    return IpcResponse::Error {
                        message: format!("attachment '{attachment_id}' is already active"),
                    };
                }

                let (vhci, hook, options) = {
                    let guard = self
                        .wiring
                        .read()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    (
                        guard.vhci.clone(),
                        guard.attach_hook.clone(),
                        StickyAttachOptions {
                            prefer_adb_fastpath: guard.prefer_adb_fastpath,
                            auto_adb_connect: guard.auto_adb_connect,
                            prefer_storage_fastpath: guard.prefer_storage_fastpath,
                            auto_mount_storage: guard.auto_mount_storage,
                            prefer_storage_nfs: guard.prefer_storage_nfs,
                        },
                    )
                };

                let cfg = StickyAttachConfig {
                    peer_addr,
                    control_port: control_port.unwrap_or(self.config.control_port),
                    slot_id,
                    sticky,
                    prewarm_pool_size: self.config.prewarm_pool_size,
                    derp_warn_rtt_ms: self.config.derp_warn_rtt_ms,
                };

                match StickyAttachSupervisor::start_with_options(
                    Arc::clone(&self.transport),
                    cfg,
                    vhci,
                    hook,
                    options,
                )
                .await
                {
                    Ok(handle) => {
                        let info = handle.info().await;
                        self.attachments
                            .lock()
                            .await
                            .insert(handle.attachment_id().to_string(), handle);
                        IpcResponse::Attached {
                            attachment: Box::new(info),
                        }
                    }
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                }
            }
            IpcRequest::Detach { attachment_id } => {
                // Remove target first so an already-finished attachment cleanly returns
                // `Detached` instead of `not found`, while also pruning any other stale handles.
                let removed = {
                    let mut guard = self.attachments.lock().await;
                    let removed = guard.remove(&attachment_id);
                    guard.retain(|_, handle| !handle.is_finished());
                    removed
                };
                let Some(handle) = removed else {
                    return IpcResponse::Error {
                        message: format!("attachment '{attachment_id}' not found"),
                    };
                };
                handle.shutdown().await;
                IpcResponse::Detached { attachment_id }
            }
            IpcRequest::LanDiscover => {
                let Some(lan) = self.lan_transport() else {
                    return IpcResponse::Error {
                        message: "LAN transport is disabled (current mode is tailscale-only)"
                            .to_string(),
                    };
                };
                IpcResponse::LanDiscovered {
                    peers: lan.discovered_peers(),
                    local_ips: lan.local_lan_ips(),
                    pair_port: lan.pair_port(),
                    pending_requests: lan.pending_pair_requests(),
                    paired_peers: lan.list_paired(),
                }
            }
            IpcRequest::LanPendingPairs => {
                let Some(lan) = self.lan_transport() else {
                    return IpcResponse::Error {
                        message: "LAN transport is disabled (current mode is tailscale-only)"
                            .to_string(),
                    };
                };
                IpcResponse::LanPendingPairs {
                    requests: lan.pending_pair_requests(),
                    outgoing: lan.active_outgoing_pair(),
                }
            }
            IpcRequest::LanRequestPair { target } => {
                let Some(lan) = self.lan_transport() else {
                    return IpcResponse::Error {
                        message: "LAN transport is disabled (current mode is tailscale-only)"
                            .to_string(),
                    };
                };
                let target_addr = match lan.resolve_pair_target(&target) {
                    Ok(addr) => addr,
                    Err(err) => {
                        return IpcResponse::Error {
                            message: err.to_string(),
                        };
                    }
                };
                match lan.request_pair(target_addr).await {
                    Ok(peer) => IpcResponse::LanPaired { peer },
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                }
            }
            IpcRequest::LanApprovePair { request_id } => {
                let Some(lan) = self.lan_transport() else {
                    return IpcResponse::Error {
                        message: "LAN transport is disabled (current mode is tailscale-only)"
                            .to_string(),
                    };
                };
                match lan.approve_pair(&request_id).await {
                    Ok(peer) => IpcResponse::LanPaired { peer },
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                }
            }
            IpcRequest::LanRejectPair { request_id } => {
                let Some(lan) = self.lan_transport() else {
                    return IpcResponse::Error {
                        message: "LAN transport is disabled (current mode is tailscale-only)"
                            .to_string(),
                    };
                };
                match lan.reject_pair(&request_id) {
                    Ok(true) => IpcResponse::LanPairRejected { request_id },
                    Ok(false) => IpcResponse::Error {
                        message: format!(
                            "pending pairing request '{request_id}' not found or expired"
                        ),
                    },
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                }
            }
            IpcRequest::LanGenerateCode => {
                let Some(lan) = self.lan_transport() else {
                    return IpcResponse::Error {
                        message: "LAN transport is disabled (current mode is tailscale-only)"
                            .to_string(),
                    };
                };
                match lan.generate_pairing_code() {
                    Ok(code) => IpcResponse::LanPairingCode(code),
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                }
            }
            IpcRequest::LanPair { target, code } => {
                let Some(lan) = self.lan_transport() else {
                    return IpcResponse::Error {
                        message: "LAN transport is disabled (current mode is tailscale-only)"
                            .to_string(),
                    };
                };
                let target_addr = match lan.resolve_pair_target(&target) {
                    Ok(addr) => addr,
                    Err(err) => {
                        return IpcResponse::Error {
                            message: err.to_string(),
                        };
                    }
                };
                match lan.pair_with_peer(target_addr, &code).await {
                    Ok(peer) => IpcResponse::LanPaired { peer },
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                }
            }
            IpcRequest::LanUnpair { node_id } => {
                let Some(lan) = self.lan_transport() else {
                    return IpcResponse::Error {
                        message: "LAN transport is disabled (current mode is tailscale-only)"
                            .to_string(),
                    };
                };
                match lan.unpair(&node_id) {
                    Ok(true) => IpcResponse::LanUnpaired { node_id },
                    Ok(false) => IpcResponse::Error {
                        message: format!("LAN peer '{node_id}' is not paired"),
                    },
                    Err(err) => IpcResponse::Error {
                        message: err.to_string(),
                    },
                }
            }
            IpcRequest::Shutdown => {
                let drained: Vec<StickyAttachHandle> = {
                    let mut guard = self.attachments.lock().await;
                    guard.drain().map(|(_, handle)| handle).collect()
                };
                for handle in drained {
                    handle.shutdown().await;
                }
                self.shutdown_tx.send_replace(true);
                IpcResponse::ShuttingDown
            }
        }
    }
}

#[cfg(test)]
mod tests;
