//! Concrete runtime wiring connecting `tailcable-daemon` to:
//! - `tailcable-net-tsnet` (`TsnetTransport`)
//! - `tailcable-usbip` (`DeviceRegistry`, `UsbIpServerSession`, `NusbBackend`)
//! - `tailcable-sys` (`TopologyProvider`, `ClientVhciAdapter`, hotplug watcher)
//! - Sticky client auto-reattach supervisor across USB2/USB3 re-enumeration.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tailcable_net::{
    AsyncMeshStream, HybridTransport, LanTransport, MeshNodeInfo, MeshTransport, TransportMode,
};
use tailcable_net_tsnet::TsnetTransport;
use tailcable_proto::{
    write_data_handshake, ClientCapabilities, DataStreamHandshake, FastPathKind, HostPushEvent,
    InferredDeviceMode, PortAddress, ShareMode, SlotState, UsbDeviceSummary,
};
use tailcable_sys::{
    compute_devid, default_topology_provider, mount_nfs_volume, mount_webdav_volume,
    resolve_usb_storage_volumes_for_device, sanitize_nfs_export_segment, unmount_storage_volume,
    unmount_storage_volume_with_force, AttachedPortHandle, ClientVhciAdapter, EnumeratedUsbDevice,
    HotplugEvent, StorageExportRoot, TopologyProvider,
};
use tailcable_usbip::{
    bridge_adb_stream_cancellable, open_adb_device_by_busid, AdbBridgeError, AdbUsbTransport,
    DeviceRegistry, NusbBackend, NusbBackendConfig, UsbDeviceBackend, UsbIpServerSession,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{broadcast, watch, Mutex as AsyncMutex, RwLock, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::bridge::{
    BridgeBindScope, DataSessionContext, DataSessionHandler, LoopbackBridge, LoopbackBridgeHandle,
    PrewarmedStreamPool, LOOPBACK_SOCKET_BUF_BYTES,
};
use crate::config::TailCableConfig;
use crate::control::{evaluate_flash_warning, ControlClient, FastPathGrant};
use crate::ipc::{LocalAttachmentInfo, LocalUsbDeviceInfo};
use crate::lease::{PortStickyLeaseManager, PresentUsbDevice};
use crate::nfs::{serve_nfs_stream, NfsExportState, NfsServerConfig};
use crate::webdav::{serve_webdav_stream, WebDavExportRoot, WebDavLockTable};
use crate::{DaemonError, Result};

/// Transport bundle produced by [`create_transport_for_config`], exposing both the
/// unified [`MeshTransport`] and the optional [`LanTransport`] handle for LAN pairing RPCs.
pub struct BuiltTransport {
    pub transport: Arc<dyn MeshTransport>,
    pub lan: Option<Arc<LanTransport>>,
}

/// Builds the appropriate transport stack (`Lan`, `Tailscale`, or `Hybrid`) for `config`.
///
/// - `TransportMode::Lan`: pure Gigabit LAN pairing transport (zero Tailscale startup).
/// - `TransportMode::Tailscale`: embedded Tailscale/Headscale `TsnetTransport` only.
/// - `TransportMode::Hybrid`: runs `LanTransport` immediately alongside `TsnetTransport`
///   so local LAN pairing works even before Tailscale login completes.
pub fn create_transport_for_config(config: &TailCableConfig) -> Result<BuiltTransport> {
    config.validate()?;
    match config.mode {
        TransportMode::Lan => {
            let lan = Arc::new(LanTransport::new(config.to_lan_config()));
            Ok(BuiltTransport {
                transport: Arc::clone(&lan) as Arc<dyn MeshTransport>,
                lan: Some(lan),
            })
        }
        TransportMode::Tailscale => {
            let ts = Arc::new(TsnetTransport::new()) as Arc<dyn MeshTransport>;
            Ok(BuiltTransport {
                transport: ts,
                lan: None,
            })
        }
        TransportMode::Hybrid => {
            let lan = Arc::new(LanTransport::new(config.to_lan_config()));
            let ts = Arc::new(TsnetTransport::new()) as Arc<dyn MeshTransport>;
            let hybrid = Arc::new(HybridTransport::new(Arc::clone(&lan), Some(ts)))
                as Arc<dyn MeshTransport>;
            Ok(BuiltTransport {
                transport: hybrid,
                lan: Some(lan),
            })
        }
    }
}

/// Builds and starts the configured transport stack (`Lan`, `Tailscale`, or `Hybrid`).
pub async fn create_and_start_transport_for_config(
    config: &TailCableConfig,
) -> Result<(BuiltTransport, MeshNodeInfo)> {
    let built = create_transport_for_config(config)?;
    let info = built.transport.start(config.to_mesh_config()).await?;
    Ok((built, info))
}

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

/// Pluggable host-side factory opening an [`AdbUsbTransport`] for a shared USB device
/// when serving a zero-VM [`FastPathKind::Adb`] data session.
#[async_trait]
pub trait AdbTransportFactory: Send + Sync {
    async fn open_adb_transport(
        &self,
        busid: &str,
        vid: u16,
        pid: u16,
    ) -> Result<Arc<dyn AdbUsbTransport>>;
}

/// Live cross-platform [`AdbTransportFactory`] opening physical Android ADB interfaces via `nusb`.
#[derive(Debug, Default)]
pub struct NusbAdbTransportFactory;

impl NusbAdbTransportFactory {
    /// Creates a new live `nusb`-backed [`AdbTransportFactory`].
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

#[async_trait]
impl AdbTransportFactory for NusbAdbTransportFactory {
    async fn open_adb_transport(
        &self,
        busid: &str,
        vid: u16,
        pid: u16,
    ) -> Result<Arc<dyn AdbUsbTransport>> {
        open_adb_device_by_busid(busid, vid, pid)
            .await
            .map_err(|err| DaemonError::UsbIp(err.to_string()))
    }
}

struct AdbBusSlot {
    /// Serializes exclusive USB ADB interface ownership per `busid` so reconnecting ADB
    /// clients wait for the prior session to drop its `NusbAdbTransport` cleanly.
    session_lock: Arc<AsyncMutex<()>>,
    /// Cancellation token for the currently active ADB session on this `busid`, if any.
    active_cancel: StdMutex<Option<CancellationToken>>,
}

impl AdbBusSlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            session_lock: Arc::new(AsyncMutex::new(())),
            active_cancel: StdMutex::new(None),
        })
    }
}

/// Shared `busid -> EnumeratedUsbDevice` metadata map populated by [`HostHotplugBridge`]
/// so [`UsbIpDataHandler`] can resolve mounted USB storage volumes for the exact authorized
/// `ctx.busid` when serving [`FastPathKind::Storage`] sessions.
pub type EnumeratedDeviceMap = Arc<StdMutex<HashMap<String, EnumeratedUsbDevice>>>;

/// Shared `busid -> StorageExportRoot` cache populated by [`HostHotplugBridge`] on device
/// capture and consulted by [`UsbIpDataHandler`] on every incoming [`FastPathKind::Storage`]
/// and [`FastPathKind::StorageNfs`] TCP connection (`< 1ms` fast path, avoiding per-connection
/// OS volume probes).
pub type StorageExportMap = Arc<StdMutex<HashMap<String, StorageExportRoot>>>;

/// Shared per-`busid` cache of live [`NfsExportState`] instances paired with the
/// [`StorageExportRoot`] they were built from.
///
/// Sharing one `Arc<NfsExportState>` across concurrent and reconnecting ONC-RPC TCP streams
/// for the same `busid` preserves `session_gen` and `nfs_fh3` validity between `MOUNTv3`
/// and `NFSv3` connections. Evicting an entry on hotplug disconnect, unshare, or root change
/// calls [`NfsExportState::clear_open_handles`] so Windows immediately closes cached OS file
/// descriptors on the USB drive.
pub type NfsExportStateMap =
    Arc<StdMutex<HashMap<String, (StorageExportRoot, Arc<NfsExportState>)>>>;

fn evict_nfs_export_state(nfs_exports: &NfsExportStateMap, busid: &str) {
    let removed = {
        let mut guard = nfs_exports
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(busid)
    };
    if let Some((_, state)) = removed {
        state.clear_open_handles();
    }
}

fn evict_nfs_export_state_if_root_changed(
    nfs_exports: &NfsExportStateMap,
    busid: &str,
    new_root: &StorageExportRoot,
) {
    let removed = {
        let mut guard = nfs_exports
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root_changed = guard
            .get(busid)
            .is_some_and(|(cached_root, _)| cached_root != new_root);
        if root_changed {
            guard.remove(busid)
        } else {
            None
        }
    };
    if let Some((_, state)) = removed {
        state.clear_open_handles();
    }
}

/// Pluggable host-side resolver mapping a shared USB Mass Storage device to its OS-mounted
/// filesystem volume(s) for [`FastPathKind::Storage`] WebDAV export.
#[async_trait]
pub trait StorageVolumeResolver: Send + Sync {
    async fn resolve_volumes(&self, dev: &EnumeratedUsbDevice) -> Result<StorageExportRoot>;
}

/// Live OS-native [`StorageVolumeResolver`] backed by `tailcable_sys::resolve_usb_storage_volumes_for_device`.
#[derive(Debug, Default)]
pub struct SysStorageVolumeResolver;

impl SysStorageVolumeResolver {
    /// Creates a new live OS storage volume resolver.
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

#[async_trait]
impl StorageVolumeResolver for SysStorageVolumeResolver {
    async fn resolve_volumes(&self, dev: &EnumeratedUsbDevice) -> Result<StorageExportRoot> {
        let dev_owned = dev.clone();
        tokio::task::spawn_blocking(move || {
            resolve_usb_storage_volumes_for_device(&dev_owned).map_err(DaemonError::from)
        })
        .await
        .map_err(|err| DaemonError::TaskJoin(err.to_string()))?
    }
}

/// Host-side [`DataSessionHandler`] that serves authenticated `:32400` streams via:
/// - [`tailcable_usbip::UsbIpServerSession`] (standard USB/IP v1.1.1 when `fast_path == None`),
/// - pure-Rust zero-VM USB-ADB ↔ TCP-ADB bridge (`FastPathKind::Adb`),
/// - pure-Rust RFC 4918 streaming WebDAV server (`FastPathKind::Storage`, concurrent HTTP/1.1), or
/// - pure-Rust pipelined ONC-RPC MOUNTv3 + NFSv3 server (`FastPathKind::StorageNfs`).
///
/// Security invariant: each session is strictly scoped to the single `ctx.busid`
/// authorized by the consumed one-time `session_token`, preventing a peer leased on
/// one slot from importing or browsing another slot registered on this host.
pub struct UsbIpDataHandler {
    registry: Arc<DeviceRegistry>,
    adb_factory: Arc<dyn AdbTransportFactory>,
    adb_slots: StdMutex<HashMap<String, Arc<AdbBusSlot>>>,
    enumerated_devices: EnumeratedDeviceMap,
    storage_exports: StorageExportMap,
    nfs_exports: NfsExportStateMap,
    storage_resolve_locks: StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    storage_resolver: Arc<dyn StorageVolumeResolver>,
    webdav_locks: StdMutex<HashMap<String, Arc<WebDavLockTable>>>,
}

impl UsbIpDataHandler {
    /// Creates a new `UsbIpDataHandler` backed by `registry` and live `nusb` / OS fast-paths.
    pub fn new(registry: Arc<DeviceRegistry>) -> Arc<Self> {
        Self::with_adb_factory(registry, NusbAdbTransportFactory::new())
    }

    /// Creates a new `UsbIpDataHandler` with an injectable [`AdbTransportFactory`] (for tests).
    pub fn with_adb_factory(
        registry: Arc<DeviceRegistry>,
        adb_factory: Arc<dyn AdbTransportFactory>,
    ) -> Arc<Self> {
        Self::with_factories(
            registry,
            adb_factory,
            Arc::new(StdMutex::new(HashMap::new())),
            SysStorageVolumeResolver::new(),
        )
    }

    /// Creates a new `UsbIpDataHandler` with explicit ADB and Storage fast-path wiring.
    pub fn with_factories(
        registry: Arc<DeviceRegistry>,
        adb_factory: Arc<dyn AdbTransportFactory>,
        enumerated_devices: EnumeratedDeviceMap,
        storage_resolver: Arc<dyn StorageVolumeResolver>,
    ) -> Arc<Self> {
        Self::with_storage_cache(
            registry,
            adb_factory,
            enumerated_devices,
            Arc::new(StdMutex::new(HashMap::new())),
            storage_resolver,
        )
    }

    /// Creates a new `UsbIpDataHandler` sharing a pre-populated [`StorageExportMap`] cache
    /// with [`HostHotplugBridge`].
    pub fn with_storage_cache(
        registry: Arc<DeviceRegistry>,
        adb_factory: Arc<dyn AdbTransportFactory>,
        enumerated_devices: EnumeratedDeviceMap,
        storage_exports: StorageExportMap,
        storage_resolver: Arc<dyn StorageVolumeResolver>,
    ) -> Arc<Self> {
        Self::with_storage_and_nfs_cache(
            registry,
            adb_factory,
            enumerated_devices,
            storage_exports,
            Arc::new(StdMutex::new(HashMap::new())),
            storage_resolver,
        )
    }

    /// Creates a new `UsbIpDataHandler` sharing both [`StorageExportMap`] and
    /// [`NfsExportStateMap`] caches with [`HostHotplugBridge`].
    pub fn with_storage_and_nfs_cache(
        registry: Arc<DeviceRegistry>,
        adb_factory: Arc<dyn AdbTransportFactory>,
        enumerated_devices: EnumeratedDeviceMap,
        storage_exports: StorageExportMap,
        nfs_exports: NfsExportStateMap,
        storage_resolver: Arc<dyn StorageVolumeResolver>,
    ) -> Arc<Self> {
        Arc::new(Self {
            registry,
            adb_factory,
            adb_slots: StdMutex::new(HashMap::new()),
            enumerated_devices,
            storage_exports,
            nfs_exports,
            storage_resolve_locks: StdMutex::new(HashMap::new()),
            storage_resolver,
            webdav_locks: StdMutex::new(HashMap::new()),
        })
    }

    /// Returns the shared [`NfsExportStateMap`] used by [`FastPathKind::StorageNfs`] sessions.
    pub fn nfs_exports(&self) -> NfsExportStateMap {
        Arc::clone(&self.nfs_exports)
    }

    fn get_or_create_nfs_state(
        &self,
        busid: &str,
        export_root: &StorageExportRoot,
    ) -> Result<Arc<NfsExportState>> {
        {
            let guard = self
                .nfs_exports
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((cached_root, state)) = guard.get(busid) {
                if cached_root == export_root {
                    return Ok(Arc::clone(state));
                }
            }
        }

        let created = Arc::new(NfsExportState::new(
            export_root.clone().into(),
            NfsServerConfig::default(),
        )?);

        let still_present = {
            let guard = self
                .enumerated_devices
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.contains_key(busid)
        };
        if !still_present {
            return Ok(created);
        }

        let mut evicted_old: Option<Arc<NfsExportState>> = None;
        let state = {
            let mut guard = self
                .nfs_exports
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((cached_root, existing)) = guard.get(busid) {
                if cached_root == export_root {
                    // Concurrent MOUNTv3 / NFSv3 connections raced on cold start; share the
                    // winning state so both TCP streams observe the exact same `session_gen`.
                    Arc::clone(existing)
                } else {
                    evicted_old = guard
                        .insert(
                            busid.to_string(),
                            (export_root.clone(), Arc::clone(&created)),
                        )
                        .map(|(_, old)| old);
                    created
                }
            } else {
                guard.insert(
                    busid.to_string(),
                    (export_root.clone(), Arc::clone(&created)),
                );
                created
            }
        };

        if let Some(old) = evicted_old {
            old.clear_open_handles();
        }

        Ok(state)
    }

    /// Returns the underlying shared [`DeviceRegistry`].
    pub fn registry(&self) -> &Arc<DeviceRegistry> {
        &self.registry
    }

    fn adb_slot_for(&self, busid: &str) -> Arc<AdbBusSlot> {
        let mut guard = self
            .adb_slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .entry(busid.to_string())
            .or_insert_with(AdbBusSlot::new)
            .clone()
    }

    fn webdav_locks_for(&self, busid: &str) -> Arc<WebDavLockTable> {
        let mut guard = self
            .webdav_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.entry(busid.to_string()).or_default().clone()
    }

    fn storage_resolve_lock_for(&self, busid: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self
            .storage_resolve_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.entry(busid.to_string()).or_default().clone()
    }

    async fn resolve_or_get_storage_export(
        &self,
        busid: &str,
        dev: &EnumeratedUsbDevice,
    ) -> Result<StorageExportRoot> {
        // Fast path (< 0.1ms): reuse cached StorageExportRoot when its directory still exists.
        if let Some(cached) = {
            let guard = self
                .storage_exports
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(busid).cloned()
        } {
            if is_storage_export_root_valid(&cached).await {
                return Ok(cached);
            }
        }

        // Cache miss or stale directory: coalesce concurrent WebDAV connections per busid
        // so parallel Finder/webdavfs streams never stampede `powershell.exe` / `ioreg`.
        let resolve_lock = self.storage_resolve_lock_for(busid);
        let _resolve_guard = resolve_lock.lock().await;

        if let Some(cached) = {
            let guard = self
                .storage_exports
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(busid).cloned()
        } {
            if is_storage_export_root_valid(&cached).await {
                return Ok(cached);
            }
            // Stale entry whose path disappeared: evict before re-resolving.
            {
                let mut guard = self
                    .storage_exports
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.remove(busid);
            }
            evict_nfs_export_state(&self.nfs_exports, busid);
        }

        let resolved = self.storage_resolver.resolve_volumes(dev).await?;
        let still_present = {
            let guard = self
                .enumerated_devices
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.contains_key(busid)
        };
        if still_present {
            let mut guard = self
                .storage_exports
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(busid.to_string(), resolved.clone());
        }
        Ok(resolved)
    }
}

async fn is_storage_export_root_valid(root: &StorageExportRoot) -> bool {
    match root {
        StorageExportRoot::SingleVolume { path, .. } => tokio::fs::metadata(path)
            .await
            .is_ok_and(|meta| meta.is_dir()),
        StorageExportRoot::MultiVolume { volumes, .. } => {
            for vol in volumes {
                if tokio::fs::metadata(&vol.mount_path)
                    .await
                    .is_ok_and(|meta| meta.is_dir())
                {
                    return true;
                }
            }
            false
        }
    }
}

#[async_trait]
impl DataSessionHandler for UsbIpDataHandler {
    async fn handle_session(
        &self,
        stream: Box<dyn AsyncMeshStream>,
        ctx: DataSessionContext,
    ) -> Result<()> {
        match ctx.fast_path {
            Some(FastPathKind::Adb) => {
                let (vid, pid) = self
                    .registry
                    .get(&ctx.busid)
                    .map(|backend| {
                        let dev = backend.usbip_device();
                        (dev.id_vendor, dev.id_product)
                    })
                    .unwrap_or((0, 0));

                let adb_slot = self.adb_slot_for(&ctx.busid);
                let cancel = CancellationToken::new();
                {
                    let mut guard = adb_slot
                        .active_cancel
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Some(prev) = guard.replace(cancel.clone()) {
                        prev.cancel();
                    }
                }

                // Wait for any previous ADB session on this busid to exit and drop its USB
                // interface handle before opening the new transport.
                let _session_guard = adb_slot.session_lock.lock().await;
                if cancel.is_cancelled() {
                    return Ok(());
                }

                let usb_adb = self
                    .adb_factory
                    .open_adb_transport(&ctx.busid, vid, pid)
                    .await?;
                info!(
                    peer = %ctx.peer.hostname,
                    busid = %ctx.busid,
                    vid = format_args!("{vid:04x}"),
                    pid = format_args!("{pid:04x}"),
                    "serving zero-VM native ADB fast-path session"
                );
                let res = bridge_adb_stream_cancellable(usb_adb, stream, cancel).await;
                match res {
                    Ok(()) | Err(AdbBridgeError::Cancelled) => Ok(()),
                    Err(err) => Err(DaemonError::UsbIp(err.to_string())),
                }
            }
            Some(FastPathKind::Storage) => {
                // Storage Fast-Path runs concurrently across parallel HTTP/1.1 WebDAV streams
                // (macOS `webdavfs` opens multiple connections simultaneously), strictly scoped
                // to the authorized `ctx.busid`.
                let dev = {
                    let guard = self
                        .enumerated_devices
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.get(&ctx.busid).cloned()
                }
                .ok_or_else(|| {
                    DaemonError::UsbIp(format!(
                        "no enumerated USB storage device metadata found for authorized busid '{}'",
                        ctx.busid
                    ))
                })?;

                let export_root: WebDavExportRoot = self
                    .resolve_or_get_storage_export(&ctx.busid, &dev)
                    .await?
                    .into();
                let locks = self.webdav_locks_for(&ctx.busid);
                debug!(
                    peer = %ctx.peer.hostname,
                    busid = %ctx.busid,
                    volume = %export_root.display_name(),
                    "serving Storage Fast-Path WebDAV stream"
                );
                serve_webdav_stream(export_root, locks, stream, CancellationToken::new()).await
            }
            Some(FastPathKind::StorageNfs) => {
                // Storage NFSv3 Fast-Path shares one `Arc<NfsExportState>` per authorized
                // `ctx.busid` across concurrent MOUNTv3 + NFSv3 TCP streams so file handles
                // and `session_gen` remain coherent while respecting strict single-busid scoping.
                let dev = {
                    let guard = self
                        .enumerated_devices
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.get(&ctx.busid).cloned()
                }
                .ok_or_else(|| {
                    DaemonError::UsbIp(format!(
                        "no enumerated USB storage device metadata found for authorized busid '{}'",
                        ctx.busid
                    ))
                })?;

                let export_root = self.resolve_or_get_storage_export(&ctx.busid, &dev).await?;
                let nfs_state = self.get_or_create_nfs_state(&ctx.busid, &export_root)?;
                debug!(
                    peer = %ctx.peer.hostname,
                    busid = %ctx.busid,
                    volume = %nfs_state.display_name(),
                    "serving Storage Fast-Path NFSv3 stream"
                );
                serve_nfs_stream(nfs_state, stream, CancellationToken::new()).await
            }
            Some(other) => Err(DaemonError::UsbIp(format!(
                "fast-path {:?} stream dispatched to USB/IP handler for busid '{}'",
                other, ctx.busid
            ))),
            None => {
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
                tailcable_proto::normalize_bus_id(candidate.bus_id()) == dev.bus_id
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
/// [`PortStickyLeaseManager`], [`DeviceRegistry`], and [`StorageVolumeResolver`]
/// for live USB/IP and macOS Storage Fast-Path sharing.
pub struct HostHotplugBridge {
    topology: Arc<dyn TopologyProvider>,
    leases: Arc<PortStickyLeaseManager>,
    registry: Arc<DeviceRegistry>,
    backend_factory: Arc<dyn HostDeviceBackendFactory>,
    enumerated_devices: EnumeratedDeviceMap,
    storage_exports: StorageExportMap,
    nfs_exports: NfsExportStateMap,
    storage_resolver: Arc<dyn StorageVolumeResolver>,
    prefer_host_storage_fastpath: bool,
}

impl HostHotplugBridge {
    /// Creates a `HostHotplugBridge` with explicit providers (useful for tests and custom backends).
    pub fn new(
        topology: Arc<dyn TopologyProvider>,
        leases: Arc<PortStickyLeaseManager>,
        registry: Arc<DeviceRegistry>,
        backend_factory: Arc<dyn HostDeviceBackendFactory>,
    ) -> Arc<Self> {
        Self::with_storage_fastpath(
            topology,
            leases,
            registry,
            backend_factory,
            Arc::new(StdMutex::new(HashMap::new())),
            SysStorageVolumeResolver::new(),
            cfg!(any(target_os = "macos", target_os = "windows")),
        )
    }

    /// Creates a `HostHotplugBridge` with explicit Storage Fast-Path wiring (for tests & live daemon).
    #[allow(clippy::too_many_arguments)]
    pub fn with_storage_fastpath(
        topology: Arc<dyn TopologyProvider>,
        leases: Arc<PortStickyLeaseManager>,
        registry: Arc<DeviceRegistry>,
        backend_factory: Arc<dyn HostDeviceBackendFactory>,
        enumerated_devices: EnumeratedDeviceMap,
        storage_resolver: Arc<dyn StorageVolumeResolver>,
        prefer_host_storage_fastpath: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            topology,
            leases,
            registry,
            backend_factory,
            enumerated_devices,
            storage_exports: Arc::new(StdMutex::new(HashMap::new())),
            nfs_exports: Arc::new(StdMutex::new(HashMap::new())),
            storage_resolver,
            prefer_host_storage_fastpath,
        })
    }

    /// Creates a live OS-native `HostHotplugBridge` using [`default_topology_provider`] and [`NusbDeviceBackendFactory`].
    pub fn live(leases: Arc<PortStickyLeaseManager>, registry: Arc<DeviceRegistry>) -> Arc<Self> {
        let topology: Arc<dyn TopologyProvider> = Arc::from(default_topology_provider());
        Self::new(topology, leases, registry, NusbDeviceBackendFactory::new())
    }

    /// Returns the shared `busid -> EnumeratedUsbDevice` map populated on capture.
    pub fn enumerated_devices(&self) -> EnumeratedDeviceMap {
        Arc::clone(&self.enumerated_devices)
    }

    /// Returns the shared `busid -> StorageExportRoot` cache populated on capture.
    pub fn storage_exports(&self) -> StorageExportMap {
        Arc::clone(&self.storage_exports)
    }

    /// Returns the shared `busid -> (StorageExportRoot, Arc<NfsExportState>)` cache evicted on
    /// hotplug disconnect or unshare so Windows immediately releases open file handles.
    pub fn nfs_exports(&self) -> NfsExportStateMap {
        Arc::clone(&self.nfs_exports)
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
            let exact = devices.iter().find(|d| {
                (d.bus_id == phys.bus_id && d.port_chain == phys.port_chain) || d.busid == slot_id
            });
            let matched = exact.or_else(|| {
                devices
                    .iter()
                    .find(|d| phys.matches_port(&d.bus_id, &d.port_chain))
            });
            if let Some(dev) = matched {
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
        let Some(dev) = find_preferred_device_for_share_mode(&devices, &slot_info.share_mode)
        else {
            return Ok(None);
        };

        self.capture_and_notify(dev, false).await?;
        Ok(Some(enumerated_to_present(dev)))
    }

    /// Scans all currently connected USB devices and captures any that match shared slots,
    /// always preferring exact primary-port matches over companion ports.
    pub async fn sync_all_shared_slots(&self) -> Result<usize> {
        let devices = self.topology.list_devices()?;
        let shared_slots = self.leases.list_shared_slots();
        let mut captured_busids: HashSet<String> = HashSet::new();
        let mut captured = 0usize;

        for slot in &shared_slots {
            let Some(dev) = find_preferred_device_for_share_mode(&devices, &slot.share_mode) else {
                continue;
            };
            if !captured_busids.insert(dev.busid.clone()) {
                continue;
            }
            match self.capture_and_notify(dev, false).await {
                Ok(()) => captured += 1,
                Err(err) => {
                    warn!(
                        slot_id = %slot.slot_id,
                        busid = %dev.busid,
                        error = %err,
                        "failed to capture initially connected shared USB device"
                    );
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
                if let Err(err) = self.capture_and_notify(&dev, true).await {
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
                    {
                        let mut guard = self
                            .enumerated_devices
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.remove(&dev.busid);
                    }
                    {
                        let mut guard = self
                            .storage_exports
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.remove(&dev.busid);
                    }
                    evict_nfs_export_state(&self.nfs_exports, &dev.busid);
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
        {
            let mut guard = self
                .enumerated_devices
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(busid);
        }
        {
            let mut guard = self
                .storage_exports
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(busid);
        }
        evict_nfs_export_state(&self.nfs_exports, busid);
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

    async fn resolve_storage_volumes_for_capture(
        &self,
        dev: &EnumeratedUsbDevice,
        retry_on_hotplug: bool,
    ) -> Result<StorageExportRoot> {
        let max_attempts =
            if retry_on_hotplug && cfg!(any(target_os = "macos", target_os = "windows")) {
                // macOS DiskArbitration and Windows USBSTOR/MountMgr often assign `/Volumes/<Name>`
                // or a drive letter 300ms-1500ms after USB arrival; retry briefly on live hotplug.
                8usize
            } else {
                1usize
            };
        let mut last_err = None;
        for attempt in 0..max_attempts {
            match self.storage_resolver.resolve_volumes(dev).await {
                Ok(root) => return Ok(root),
                Err(err) => {
                    last_err = Some(err);
                    if attempt + 1 < max_attempts {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
            }
        }
        Err(last_err.expect("max_attempts is at least 1"))
    }

    async fn capture_and_notify(
        &self,
        dev: &EnumeratedUsbDevice,
        retry_on_hotplug: bool,
    ) -> Result<()> {
        {
            let mut guard = self
                .enumerated_devices
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(dev.busid.clone(), dev.clone());
        }

        let is_mass_storage = matches!(
            dev.summary.inferred_mode,
            InferredDeviceMode::MassStorage | InferredDeviceMode::Uf2MassStorage
        );

        if self.prefer_host_storage_fastpath && is_mass_storage {
            match self
                .resolve_storage_volumes_for_capture(dev, retry_on_hotplug)
                .await
            {
                Ok(export_root) => {
                    let volume_name = export_root.display_name().to_string();
                    // Cache the resolved StorageExportRoot BEFORE notifying leases so every
                    // incoming WebDAV / NFSv3 TCP connection serves in < 1ms without re-running OS probes.
                    evict_nfs_export_state_if_root_changed(
                        &self.nfs_exports,
                        &dev.busid,
                        &export_root,
                    );
                    {
                        let mut guard = self
                            .storage_exports
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.insert(dev.busid.clone(), export_root);
                    }
                    // Best-effort raw USB backend registration; on macOS (SIP/IOUSBMassStorageDriver)
                    // and Windows (USBSTOR), raw `nusb` open may fail — which MUST NOT block
                    // File-Level Storage Fast-Path sharing!
                    match self.backend_factory.open_device(dev).await {
                        Ok(backend) => {
                            self.registry
                                .register_with_busid(dev.busid.clone(), backend);
                        }
                        Err(err) => {
                            debug!(
                                busid = %dev.busid,
                                volume = %volume_name,
                                error = %err,
                                "raw USB open skipped for host Mass Storage; serving via File-Level Storage Fast-Path"
                            );
                        }
                    }

                    let present = enumerated_to_present(dev);
                    let notes = self.leases.on_device_arrived_with_fast_path(
                        present,
                        Some(FastPathKind::Storage),
                        Some(volume_name.clone()),
                    );
                    info!(
                        busid = %dev.busid,
                        volume = %volume_name,
                        notifications = notes.len(),
                        "captured USB Mass Storage device via File-Level Storage Fast-Path"
                    );
                    return Ok(());
                }
                Err(resolve_err) => {
                    warn!(
                        busid = %dev.busid,
                        vid = format_args!("{:04x}", dev.summary.vid),
                        pid = format_args!("{:04x}", dev.summary.pid),
                        error = %resolve_err,
                        "host Storage Fast-Path volume resolution failed; falling back to raw USB/IP"
                    );
                    // Clear any stale cached storage export if volume resolution failed.
                    {
                        let mut guard = self
                            .storage_exports
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.remove(&dev.busid);
                    }
                    evict_nfs_export_state(&self.nfs_exports, &dev.busid);
                    // If the user explicitly unmounted the drive (or volume resolution failed),
                    // try raw USB open as fallback; if raw open also fails, surface the clear
                    // volume-resolution guidance.
                    match self.backend_factory.open_device(dev).await {
                        Ok(backend) => {
                            self.registry
                                .register_with_busid(dev.busid.clone(), backend);
                            let present = enumerated_to_present(dev);
                            let notes = self.leases.on_device_arrived(present);
                            info!(
                                busid = %dev.busid,
                                mode = %dev.summary.inferred_mode,
                                notifications = notes.len(),
                                "captured unmounted USB Mass Storage device via raw USB/IP"
                            );
                            return Ok(());
                        }
                        Err(_) => return Err(resolve_err),
                    }
                }
            }
        }

        {
            let mut guard = self
                .storage_exports
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(&dev.busid);
        }
        evict_nfs_export_state(&self.nfs_exports, &dev.busid);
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

/// Selects the best matching device for `share_mode`.
///
/// For [`ShareMode::PortSticky`], an exact primary-port match always takes precedence
/// over companion ports so a simultaneously connected device on a companion port can
/// never hijack the user's selected physical port; companion ports are only used as a
/// fallback when the primary port is vacant (e.g. phone mode-switch re-enumeration).
fn find_preferred_device_for_share_mode<'a>(
    devices: &'a [EnumeratedUsbDevice],
    share_mode: &ShareMode,
) -> Option<&'a EnumeratedUsbDevice> {
    if let ShareMode::PortSticky(phys) = share_mode {
        if let Some(primary) = devices
            .iter()
            .find(|d| d.bus_id == phys.bus_id && d.port_chain == phys.port_chain)
        {
            return Some(primary);
        }
    }
    devices
        .iter()
        .find(|d| share_mode.matches_device(&d.bus_id, &d.port_chain, &d.summary))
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

/// Optional runtime routing options for [`StickyAttachSupervisor::start_with_options`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StickyAttachOptions {
    /// Route [`InferredDeviceMode::Adb`] devices over the zero-VM native ADB TCP fast-path
    /// (`127.0.0.1:15555..15575`) instead of requiring a Linux Micro-VM / kernel VHCI driver.
    pub prefer_adb_fastpath: bool,
    /// When using the native ADB fast-path, auto-register with `127.0.0.1:5037` / `adb connect`.
    pub auto_adb_connect: bool,
    /// Force [`InferredDeviceMode::MassStorage`] / [`InferredDeviceMode::Uf2MassStorage`] devices
    /// onto [`FastPathKind::Storage`] even when Host A did not advertise `preferred_fast_path`.
    /// (macOS Host A advertises `preferred_fast_path: Some(FastPathKind::Storage)` automatically,
    /// so Windows/Linux hosts keep full raw USB/IP block passthrough when this is `false`.)
    pub prefer_storage_fastpath: bool,
    /// When attaching via [`FastPathKind::Storage`] or [`FastPathKind::StorageNfs`], automatically
    /// mount the local loopback endpoint into the client OS (`~/TailCable/Drives/<vol>` via kernel
    /// NFSv3 on macOS, WebDAV drive letter on Windows, `gio mount` on Linux) and unmount cleanly
    /// on detach/shutdown.
    pub auto_mount_storage: bool,
    /// Override whether client storage attachments select [`FastPathKind::StorageNfs`] (`Some(true)`)
    /// or WebDAV [`FastPathKind::Storage`] (`Some(false)`). Defaults to `None`, which resolves to
    /// `cfg!(target_os = "macos")` (NFSv3 on macOS, WebDAV on Windows/Linux).
    pub prefer_storage_nfs: Option<bool>,
}

/// Default TCP port for the local ADB SmartSocket server (`127.0.0.1:5037`).
pub const DEFAULT_ADB_SERVER_PORT: u16 = 5037;
/// First preferred local TCP port for zero-VM native ADB fast-path bridges (`adb connect`).
pub const ADB_FASTPATH_PORT_START: u16 = 15555;
/// Last preferred local TCP port before falling back to an ephemeral loopback port.
pub const ADB_FASTPATH_PORT_END: u16 = 15575;
/// First preferred local TCP port for USB Mass Storage File-Level WebDAV bridges.
pub const STORAGE_FASTPATH_PORT_START: u16 = 18555;
/// Last preferred local TCP port for USB Mass Storage File-Level WebDAV bridges.
pub const STORAGE_FASTPATH_PORT_END: u16 = 18575;
/// Maximum concurrent local WebDAV TCP connections bridged per storage attachment.
const MAX_CONCURRENT_STORAGE_CONNS: usize = 64;
/// Maximum age at which the pre-fetched initial fast-path token is reused directly before
/// minting a fresh token via `ControlClient::request_fast_path`.
const INITIAL_FASTPATH_TOKEN_MAX_AGE: Duration = Duration::from_secs(5);
/// Timeout waiting for a superseded local ADB TCP session to exit cleanly on reconnect.
const ADB_RECONNECT_DRAIN_TIMEOUT: Duration = Duration::from_millis(500);
/// Default timeout for direct ADB SmartSocket (`127.0.0.1:5037`) commands (`1.5s`).
const ADB_SMARTSOCKET_CMD_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Fast timeout for periodic `host:devices` liveness checks against `127.0.0.1:5037`.
const ADB_SMARTSOCKET_POLL_TIMEOUT: Duration = Duration::from_millis(400);
/// Default polling cadence for the late-start `127.0.0.1:5037` watcher.
const ADB_SMARTSOCKET_WATCH_INTERVAL: Duration = Duration::from_secs(3);
/// Maximum ADB SmartSocket response body length (256 KiB) to prevent unbounded allocation.
const MAX_ADB_SMARTSOCKET_BODY_LEN: usize = 256 * 1024;

/// Handle to a persistent client-side local ADB TCP listener (`127.0.0.1:15555..15575`)
/// that bridges native `adb` connections to Host A via [`FastPathKind::Adb`] and auto-registers
/// with the local ADB SmartSocket server (`127.0.0.1:5037`).
pub(crate) struct AdbFastPathBridgeHandle {
    local_addr: SocketAddr,
    adb_server_addr: SocketAddr,
    auto_adb_connect: bool,
    allow_cli_fallback: bool,
    shutdown: CancellationToken,
    task: Option<JoinHandle<()>>,
    watcher_task: Option<JoinHandle<()>>,
}

impl AdbFastPathBridgeHandle {
    pub(crate) const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    async fn start(
        transport: Arc<dyn MeshTransport>,
        client: Arc<ControlClient>,
        peer_addr: String,
        slot_id: String,
        busid: String,
        initial_grant: FastPathGrant,
        auto_adb_connect: bool,
    ) -> Result<Self> {
        Self::start_with_adb_server(
            transport,
            client,
            peer_addr,
            slot_id,
            busid,
            initial_grant,
            default_adb_server_addr(),
            ADB_SMARTSOCKET_WATCH_INTERVAL,
            auto_adb_connect,
            true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start_with_adb_server(
        transport: Arc<dyn MeshTransport>,
        client: Arc<ControlClient>,
        peer_addr: String,
        slot_id: String,
        busid: String,
        initial_grant: FastPathGrant,
        adb_server_addr: SocketAddr,
        watch_interval: Duration,
        auto_adb_connect: bool,
        allow_cli_fallback: bool,
    ) -> Result<Self> {
        let listener = bind_adb_fastpath_listener()?;
        let local_addr = listener.local_addr()?;
        let shutdown = CancellationToken::new();
        let task_shutdown = shutdown.clone();
        let initial_issued_at = Instant::now();

        let task = tokio::spawn(async move {
            let mut cached_grant = Some((initial_grant, initial_issued_at));
            let mut active_session: Option<(CancellationToken, JoinHandle<()>)> = None;

            loop {
                let accepted = tokio::select! {
                    biased;
                    _ = task_shutdown.cancelled() => break,
                    res = listener.accept() => res,
                };

                let (mut local_stream, remote_client) = match accepted {
                    Ok(pair) => pair,
                    Err(err) => {
                        if task_shutdown.is_cancelled() {
                            break;
                        }
                        warn!(error = %err, "ADB fast-path local TCP accept failed");
                        continue;
                    }
                };
                let _ = local_stream.set_nodelay(true);

                // ADB over USB is single-session; cleanly stop any prior bridged TCP session
                // first so Host A releases the USB interface before the reconnect arrives.
                if let Some((prev_cancel, mut prev_handle)) = active_session.take() {
                    prev_cancel.cancel();
                    if tokio::time::timeout(ADB_RECONNECT_DRAIN_TIMEOUT, &mut prev_handle)
                        .await
                        .is_err()
                    {
                        prev_handle.abort();
                    }
                }

                let grant = match cached_grant.take() {
                    Some((g, issued_at))
                        if issued_at.elapsed() < INITIAL_FASTPATH_TOKEN_MAX_AGE =>
                    {
                        Ok(g)
                    }
                    _ => tokio::select! {
                        biased;
                        _ = task_shutdown.cancelled() => break,
                        res = client.request_fast_path(&slot_id, FastPathKind::Adb) => res,
                    },
                };

                let grant = match grant {
                    Ok(g) => g,
                    Err(err) => {
                        warn!(
                            slot_id = %slot_id,
                            error = %err,
                            "failed to obtain fresh ADB fast-path token for incoming TCP client"
                        );
                        continue;
                    }
                };

                let mut mesh_stream = match tokio::select! {
                    biased;
                    _ = task_shutdown.cancelled() => break,
                    res = transport.dial(&peer_addr, grant.data_port) => res,
                } {
                    Ok(s) => s,
                    Err(err) => {
                        warn!(
                            peer = %peer_addr,
                            port = grant.data_port,
                            error = %err,
                            "failed to dial Host Data Plane for ADB fast-path session"
                        );
                        continue;
                    }
                };

                let hs = DataStreamHandshake::new_fast_path(
                    grant.session_token,
                    busid.clone(),
                    FastPathKind::Adb,
                );
                let hs_res = tokio::select! {
                    biased;
                    _ = task_shutdown.cancelled() => break,
                    res = write_data_handshake(&mut mesh_stream, &hs) => res,
                };
                if let Err(err) = hs_res {
                    warn!(
                        busid = %busid,
                        error = %err,
                        "failed to write ADB fast-path handshake"
                    );
                    continue;
                }

                let session_cancel = task_shutdown.child_token();
                let run_cancel = session_cancel.clone();
                let busid_log = busid.clone();
                let handle = tokio::spawn(async move {
                    debug!(%remote_client, busid = %busid_log, "bridging local ADB TCP client over fast-path");
                    let res = tokio::select! {
                        biased;
                        _ = run_cancel.cancelled() => Ok((0u64, 0u64)),
                        copied = tokio::io::copy_bidirectional(&mut local_stream, &mut mesh_stream) => copied,
                    };
                    if let Err(err) = res {
                        debug!(%remote_client, busid = %busid_log, error = %err, "ADB fast-path session ended");
                    }
                });
                active_session = Some((session_cancel, handle));
            }

            if let Some((prev_cancel, mut prev_handle)) = active_session.take() {
                prev_cancel.cancel();
                if tokio::time::timeout(ADB_RECONNECT_DRAIN_TIMEOUT, &mut prev_handle)
                    .await
                    .is_err()
                {
                    prev_handle.abort();
                }
            }
        });

        let watcher_task = if auto_adb_connect {
            let watcher_shutdown = shutdown.clone();
            Some(tokio::spawn(async move {
                run_adb_smartsocket_auto_register(
                    adb_server_addr,
                    local_addr,
                    watch_interval,
                    allow_cli_fallback,
                    watcher_shutdown,
                )
                .await;
            }))
        } else {
            None
        };

        Ok(Self {
            local_addr,
            adb_server_addr,
            auto_adb_connect,
            allow_cli_fallback,
            shutdown,
            task: Some(task),
            watcher_task,
        })
    }

    pub(crate) async fn shutdown(mut self) {
        self.shutdown.cancel();
        if let Some(watcher) = self.watcher_task.take() {
            let _ = watcher.await;
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        if self.auto_adb_connect {
            match adb_server_disconnect(self.adb_server_addr, self.local_addr).await {
                Ok(resp) => {
                    debug!(
                        server = %self.adb_server_addr,
                        target = %self.local_addr,
                        %resp,
                        "disconnected ADB fast-path via direct SmartSocket"
                    );
                }
                Err(DaemonError::Io(ref io_err))
                    if matches!(
                        io_err.kind(),
                        std::io::ErrorKind::ConnectionRefused
                            | std::io::ErrorKind::AddrNotAvailable
                    ) =>
                {
                    // Local ADB server isn't running; skip CLI disconnect so we don't spawn a new daemon.
                    debug!(
                        server = %self.adb_server_addr,
                        target = %self.local_addr,
                        "ADB SmartSocket not listening on shutdown; nothing to disconnect"
                    );
                }
                Err(err) => {
                    debug!(
                        server = %self.adb_server_addr,
                        target = %self.local_addr,
                        error = %err,
                        "direct SmartSocket disconnect failed"
                    );
                    if self.allow_cli_fallback {
                        spawn_adb_cli_best_effort("disconnect", self.local_addr);
                    }
                }
            }
        }
    }
}

impl Drop for AdbFastPathBridgeHandle {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(watcher) = self.watcher_task.take() {
            watcher.abort();
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Handle to a persistent dual-stack loopback TCP bridge (`127.0.0.1:18555..18575` plus
/// best-effort `[::1]` on the same port) forwarding concurrent local OS storage connections
/// (`mount_nfs` / `mount_webdav` / Windows WebClient / `gio`) over TailCable's encrypted `:32400`
/// Data Plane via [`FastPathKind::StorageNfs`] or [`FastPathKind::Storage`].
struct StorageFastPathBridgeHandle {
    local_addr: SocketAddr,
    webdav_url: String,
    volume_name: String,
    mount_path: Option<PathBuf>,
    auto_mounted: bool,
    client: Arc<ControlClient>,
    shutdown: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl StorageFastPathBridgeHandle {
    const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    fn webdav_url(&self) -> &str {
        &self.webdav_url
    }

    fn volume_name(&self) -> &str {
        &self.volume_name
    }

    fn mount_path_string(&self) -> Option<String> {
        self.mount_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
    }

    #[allow(clippy::too_many_arguments)]
    async fn start(
        transport: Arc<dyn MeshTransport>,
        client: Arc<ControlClient>,
        peer_addr: String,
        slot_id: String,
        busid: String,
        kind: FastPathKind,
        initial_grant: FastPathGrant,
        preferred_volume_name: Option<String>,
        auto_mount_storage: bool,
    ) -> Result<Self> {
        let (v4_listener, v6_listener) = bind_storage_loopback_listeners(
            STORAGE_FASTPATH_PORT_START,
            STORAGE_FASTPATH_PORT_END,
        )?;
        let local_addr = v4_listener.local_addr()?;
        let volume_name = initial_grant
            .volume_name
            .clone()
            .or(preferred_volume_name)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("USB-{slot_id}"));
        let default_endpoint_url = match kind {
            FastPathKind::StorageNfs => {
                let export_seg = sanitize_nfs_export_segment(&volume_name);
                if cfg!(target_os = "macos") {
                    format!(
                        "nfs://TailCable.localhost:{}/{export_seg}",
                        local_addr.port()
                    )
                } else {
                    format!("nfs://127.0.0.1:{}/{export_seg}", local_addr.port())
                }
            }
            _ => {
                if cfg!(target_os = "macos") && auto_mount_storage {
                    format!("http://TailCable.localhost:{}/", local_addr.port())
                } else {
                    format!("http://{local_addr}/")
                }
            }
        };

        let shutdown = CancellationToken::new();
        let task_shutdown = shutdown.clone();
        let cached_grant = Arc::new(StdMutex::new(Some((initial_grant, Instant::now()))));
        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_STORAGE_CONNS));

        let slot_for_loop = slot_id.clone();
        let loop_client = Arc::clone(&client);
        let task = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    biased;
                    _ = task_shutdown.cancelled() => break,
                    res = v4_listener.accept() => res,
                    res = accept_v6_optional(v6_listener.as_ref()) => res,
                };

                let (mut local_stream, remote_client) = match accepted {
                    Ok(pair) => pair,
                    Err(err) => {
                        if task_shutdown.is_cancelled() {
                            break;
                        }
                        warn!(error = %err, kind = ?kind, "Storage Fast-Path TCP accept failed");
                        continue;
                    }
                };
                let _ = local_stream.set_nodelay(true);

                let Ok(permit) = Arc::clone(&sem).acquire_owned().await else {
                    break;
                };

                let conn_transport = Arc::clone(&transport);
                let conn_client = Arc::clone(&loop_client);
                let conn_cached = Arc::clone(&cached_grant);
                let conn_peer = peer_addr.clone();
                let conn_slot = slot_for_loop.clone();
                let conn_busid = busid.clone();
                let conn_cancel = task_shutdown.child_token();

                tokio::spawn(async move {
                    let _permit = permit;
                    if conn_client.is_closed() {
                        close_storage_client_on_upstream_error(&mut local_stream, kind).await;
                        return;
                    }

                    let cached = {
                        let mut guard = conn_cached
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.take()
                    };

                    let grant = match cached {
                        Some((g, issued_at))
                            if issued_at.elapsed() < INITIAL_FASTPATH_TOKEN_MAX_AGE =>
                        {
                            Ok(g)
                        }
                        _ => {
                            tokio::select! {
                                biased;
                                _ = conn_cancel.cancelled() => {
                                    close_storage_client_on_upstream_error(&mut local_stream, kind).await;
                                    return;
                                }
                                timed = tokio::time::timeout(
                                    STORAGE_UPSTREAM_TIMEOUT,
                                    conn_client.request_fast_path(&conn_slot, kind),
                                ) => {
                                    match timed {
                                        Ok(res) => res,
                                        Err(_) => Err(DaemonError::UsbIp(
                                            "timed out requesting Storage Fast-Path token from host"
                                                .to_string(),
                                        )),
                                    }
                                }
                            }
                        }
                    };

                    let grant = match grant {
                        Ok(g) => g,
                        Err(err) => {
                            warn!(
                                slot_id = %conn_slot,
                                kind = ?kind,
                                error = %err,
                                "failed to mint Storage Fast-Path session token for connection"
                            );
                            close_storage_client_on_upstream_error(&mut local_stream, kind).await;
                            return;
                        }
                    };

                    let mut mesh_stream = match tokio::select! {
                        biased;
                        _ = conn_cancel.cancelled() => {
                            close_storage_client_on_upstream_error(&mut local_stream, kind).await;
                            return;
                        }
                        timed = tokio::time::timeout(
                            STORAGE_UPSTREAM_TIMEOUT,
                            conn_transport.dial(&conn_peer, grant.data_port),
                        ) => {
                            match timed {
                                Ok(res) => res,
                                Err(_) => Err(tailcable_net::NetError::Timeout(
                                    "timed out dialing Host Data Plane for Storage Fast-Path"
                                        .to_string(),
                                )),
                            }
                        }
                    } {
                        Ok(s) => s,
                        Err(err) => {
                            warn!(
                                peer = %conn_peer,
                                port = grant.data_port,
                                kind = ?kind,
                                error = %err,
                                "failed to dial Host Data Plane for Storage Fast-Path connection"
                            );
                            close_storage_client_on_upstream_error(&mut local_stream, kind).await;
                            return;
                        }
                    };

                    let hs = DataStreamHandshake::new_fast_path(
                        grant.session_token,
                        conn_busid.clone(),
                        kind,
                    );
                    let hs_res = tokio::select! {
                        biased;
                        _ = conn_cancel.cancelled() => {
                            close_storage_client_on_upstream_error(&mut local_stream, kind).await;
                            return;
                        }
                        timed = tokio::time::timeout(
                            STORAGE_UPSTREAM_TIMEOUT,
                            write_data_handshake(&mut mesh_stream, &hs),
                        ) => {
                            match timed {
                                Ok(res) => res.map_err(DaemonError::from),
                                Err(_) => Err(DaemonError::UsbIp(
                                    "timed out writing Storage Fast-Path handshake".to_string(),
                                )),
                            }
                        }
                    };
                    if let Err(err) = hs_res {
                        warn!(
                            busid = %conn_busid,
                            kind = ?kind,
                            error = %err,
                            "failed to write Storage Fast-Path handshake"
                        );
                        close_storage_client_on_upstream_error(&mut local_stream, kind).await;
                        return;
                    }

                    trace_storage_conn(remote_client, &conn_busid, kind);
                    let res = tokio::select! {
                        biased;
                        _ = conn_cancel.cancelled() => Ok((0u64, 0u64)),
                        copied = tokio::io::copy_bidirectional(&mut local_stream, &mut mesh_stream) => copied,
                    };
                    if let Err(err) = res {
                        debug!(
                            %remote_client,
                            busid = %conn_busid,
                            kind = ?kind,
                            error = %err,
                            "Storage Fast-Path connection ended"
                        );
                    }
                });
            }
        });

        let (mount_path, auto_mounted, final_volume_name, final_webdav_url) = if auto_mount_storage
        {
            let mount_info = match kind {
                FastPathKind::StorageNfs => {
                    mount_nfs_volume(local_addr.port(), &volume_name, &slot_id).await
                }
                _ => mount_webdav_volume(&default_endpoint_url, &volume_name, &slot_id).await,
            };
            if mount_info.auto_mounted {
                info!(
                    slot_id = %slot_id,
                    kind = ?kind,
                    volume = %mount_info.volume_name,
                    mount_path = ?mount_info.mount_path,
                    endpoint_url = %mount_info.webdav_url,
                    "auto-mounted remote USB storage via File-Level Fast-Path"
                );
            } else {
                info!(
                    slot_id = %slot_id,
                    kind = ?kind,
                    volume = %mount_info.volume_name,
                    endpoint_url = %mount_info.webdav_url,
                    note = ?mount_info.note,
                    "Storage Fast-Path bridge active (OS auto-mount unavailable)"
                );
            }
            (
                mount_info.mount_path,
                mount_info.auto_mounted,
                mount_info.volume_name,
                mount_info.webdav_url,
            )
        } else {
            (None, false, volume_name, default_endpoint_url)
        };

        Ok(Self {
            local_addr,
            webdav_url: final_webdav_url,
            volume_name: final_volume_name,
            mount_path,
            auto_mounted,
            client,
            shutdown,
            task: Some(task),
        })
    }

    async fn shutdown(mut self) {
        let mount_path = self.mount_path.take();
        let needs_unmount = self.auto_mounted || mount_path.is_some();

        // If Host A's Control Plane already dropped, stop the local loopback bridge FIRST so
        // any stalled NFSv3/WebDAV socket receives immediate EOF before `unmount_storage_volume`
        // runs (`umount` -> `umount -f`). During a normal live Detach, unmount FIRST while the
        // bridge is still serving so the OS flushes dirty writes (`COMMIT`) and sends `UMNT`
        // cleanly with zero data loss.
        if self.client.is_closed() {
            self.shutdown.cancel();
            if let Some(task) = self.task.take() {
                let _ = task.await;
            }
            if needs_unmount {
                let target = mount_path.as_deref().unwrap_or(std::path::Path::new(""));
                if let Err(err) =
                    unmount_storage_volume_with_force(target, &self.webdav_url, true).await
                {
                    warn!(
                        mount_path = %target.display(),
                        endpoint_url = %self.webdav_url,
                        error = %err,
                        "failed to force-unmount storage volume during dead-host fast-path shutdown"
                    );
                }
            }
        } else {
            if needs_unmount {
                let target = mount_path.as_deref().unwrap_or(std::path::Path::new(""));
                if let Err(err) = unmount_storage_volume(target, &self.webdav_url).await {
                    warn!(
                        mount_path = %target.display(),
                        endpoint_url = %self.webdav_url,
                        error = %err,
                        "failed to unmount storage volume during fast-path shutdown"
                    );
                }
            }
            self.shutdown.cancel();
            if let Some(task) = self.task.take() {
                let _ = task.await;
            }
        }
    }
}

impl Drop for StorageFastPathBridgeHandle {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

const STORAGE_UPSTREAM_TIMEOUT: Duration = Duration::from_secs(3);
const STORAGE_503_RESPONSE: &[u8] =
    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

async fn send_storage_503_and_close(stream: &mut TcpStream) {
    let _ = tokio::time::timeout(
        Duration::from_millis(200),
        stream.write_all(STORAGE_503_RESPONSE),
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_millis(200), stream.shutdown()).await;
}

async fn close_storage_client_on_upstream_error(stream: &mut TcpStream, kind: FastPathKind) {
    if kind == FastPathKind::Storage {
        send_storage_503_and_close(stream).await;
    } else {
        // Binary ONC-RPC / NFSv3 stream: never write HTTP text into the socket; close cleanly
        // so macOS kernel `mount_nfs` fails the in-flight RPC immediately.
        let _ = tokio::time::timeout(Duration::from_millis(200), stream.shutdown()).await;
    }
}

async fn accept_v6_optional(v6: Option<&TcpListener>) -> std::io::Result<(TcpStream, SocketAddr)> {
    match v6 {
        Some(listener) => listener.accept().await,
        None => std::future::pending().await,
    }
}

fn trace_storage_conn(remote_client: SocketAddr, busid: &str, kind: FastPathKind) {
    debug!(%remote_client, %busid, ?kind, "bridging local storage client over Fast-Path");
}

enum ActiveClientTransport {
    UsbIp {
        bridge: LoopbackBridgeHandle,
        vhci_handle: Option<AttachedPortHandle>,
    },
    AdbFastPath {
        bridge: AdbFastPathBridgeHandle,
    },
    StorageFastPath {
        bridge: StorageFastPathBridgeHandle,
    },
}

struct AttachOutcome {
    transport: ActiveClientTransport,
    local_addr: SocketAddr,
    vhci_handle: Option<AttachedPortHandle>,
    fast_path: Option<FastPathKind>,
    mount_path: Option<String>,
    volume_name: Option<String>,
    webdav_url: Option<String>,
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

    /// Returns `true` once the background sticky supervisor task has exited
    /// (e.g. after `SlotRevoked`, heartbeat failure/timeout, or Control Plane disconnect).
    pub fn is_finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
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
    /// present device over standard USB/IP, and spawns the background heartbeat & re-enumeration
    /// supervisor task.
    pub async fn start(
        transport: Arc<dyn MeshTransport>,
        cfg: StickyAttachConfig,
        vhci: Option<Arc<dyn ClientVhciAdapter>>,
        hook: Option<Arc<dyn ClientAttachHook>>,
    ) -> Result<StickyAttachHandle> {
        Self::start_with_options(transport, cfg, vhci, hook, StickyAttachOptions::default()).await
    }

    /// Same as [`Self::start`], with explicit [`StickyAttachOptions`] (e.g. enabling zero-VM
    /// native ADB fast-path routing on macOS or when no kernel VHCI driver is active).
    pub async fn start_with_options(
        transport: Arc<dyn MeshTransport>,
        cfg: StickyAttachConfig,
        vhci: Option<Arc<dyn ClientVhciAdapter>>,
        hook: Option<Arc<dyn ClientAttachHook>>,
        options: StickyAttachOptions,
    ) -> Result<StickyAttachHandle> {
        let client = Arc::new(
            ControlClient::connect(transport.as_ref(), &cfg.peer_addr, cfg.control_port).await?,
        );
        let mut event_rx = client
            .take_event_rx()
            .await
            .unwrap_or_else(|| client.subscribe_events());

        let prefer_storage_nfs = options
            .prefer_storage_nfs
            .unwrap_or(cfg!(target_os = "macos"));
        let caps = ClientCapabilities {
            platform: std::env::consts::OS.to_string(),
            supports_usbip: true,
            supports_fastpath_serial: cfg!(target_os = "macos"),
            supports_fastpath_adb: options.prefer_adb_fastpath || cfg!(target_os = "macos"),
            supports_fastpath_storage: true,
            supports_fastpath_storage_nfs: prefer_storage_nfs,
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

        let mut active_transport: Option<ActiveClientTransport> = None;

        let (
            initial_local_addr,
            initial_state,
            initial_fast_path,
            initial_mount_path,
            initial_volume_name,
            initial_webdav_url,
        ) = if let (Some(busid), Some(device), Some(token)) =
            (&acquired.busid, &acquired.device, &acquired.session_token)
        {
            match attach_device_for_mode(
                &transport,
                &client,
                &pool,
                &vhci,
                &cfg,
                options,
                busid,
                device,
                token.clone(),
                acquired.preferred_fast_path,
                acquired.storage_volume_name.clone(),
            )
            .await
            {
                Ok(outcome) => {
                    if let Some(h) = &hook {
                        h.on_event(StickyAttachEvent::Attached {
                            slot_id: cfg.slot_id.clone(),
                            busid: busid.clone(),
                            local_bridge_addr: outcome.local_addr,
                            device: Box::new(device.clone()),
                            vhci_handle: outcome.vhci_handle,
                        })
                        .await;
                    }

                    active_transport = Some(outcome.transport);
                    (
                        Some(outcome.local_addr),
                        SlotState::Attached,
                        outcome.fast_path,
                        outcome.mount_path,
                        outcome.volume_name,
                        outcome.webdav_url,
                    )
                }
                Err(err) => {
                    if !client.is_closed() {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2),
                            client.release_lease(&lease_id),
                        )
                        .await;
                    }
                    client.close();
                    return Err(err);
                }
            }
        } else {
            (None, SlotState::WaitingDevice, None, None, None, None)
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
            fast_path: initial_fast_path,
            mount_path: initial_mount_path,
            volume_name: initial_volume_name,
            webdav_url: initial_webdav_url,
        }));

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let task_snapshot = Arc::clone(&snapshot);
        // Subscribe BEFORE spawning so `closed_signal` is active immediately even if Host A
        // disconnects right after `Attach` returns.
        let mut control_closed = client.closed_signal();

        let task = tokio::spawn(async move {
            let mut heartbeat_tick = tokio::time::interval(Duration::from_millis(heartbeat_ms));
            heartbeat_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            // Consume immediate tick so the first heartbeat fires after heartbeat_ms.
            heartbeat_tick.tick().await;

            let mut lease_still_active = true;
            let mut had_attached = active_transport.is_some();

            loop {
                if *control_closed.borrow() {
                    drain_buffered_revoked(&mut event_rx, &lease_id, &hook).await;
                    lease_still_active = false;
                    debug!(
                        lease_id = %lease_id,
                        "remote Control Plane closed; detaching sticky attachment"
                    );
                    break;
                }

                tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    _ = heartbeat_tick.tick() => {
                        match tokio::time::timeout(
                            Duration::from_secs(5),
                            client.heartbeat(&lease_id),
                        )
                        .await
                        {
                            Ok(Ok(_)) => {}
                            Ok(Err(err)) => {
                                lease_still_active = false;
                                warn!(lease_id = %lease_id, error = %err, "sticky lease heartbeat failed");
                                break;
                            }
                            Err(_) => {
                                lease_still_active = false;
                                warn!(lease_id = %lease_id, "sticky lease heartbeat timed out after 5s");
                                break;
                            }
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
                                detach_active_transport(&vhci, &mut active_transport).await;
                                {
                                    let mut guard = task_snapshot.write().await;
                                    guard.state = SlotState::Reenumerating;
                                    guard.local_bridge_addr = None;
                                    guard.fast_path = None;
                                    guard.mount_path = None;
                                    guard.volume_name = None;
                                    guard.webdav_url = None;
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
                                preferred_fast_path,
                                storage_volume_name,
                            }) if ev_lease == lease_id => {
                                if !cfg.sticky && had_attached {
                                    continue;
                                }
                                detach_active_transport(&vhci, &mut active_transport).await;

                                if data_port != active_data_port {
                                    active_data_port = data_port;
                                    pool = PrewarmedStreamPool::new(
                                        Arc::clone(&transport),
                                        cfg.peer_addr.clone(),
                                        active_data_port,
                                        cfg.prewarm_pool_size,
                                    );
                                }

                                match attach_device_for_mode(
                                    &transport,
                                    &client,
                                    &pool,
                                    &vhci,
                                    &cfg,
                                    options,
                                    &busid,
                                    &device,
                                    session_token,
                                    preferred_fast_path,
                                    storage_volume_name,
                                )
                                .await
                                {
                                    Ok(outcome) => {
                                        {
                                            let mut guard = task_snapshot.write().await;
                                            guard.state = SlotState::Attached;
                                            guard.busid = Some(busid.clone());
                                            guard.local_bridge_addr = Some(outcome.local_addr);
                                            guard.fast_path = outcome.fast_path;
                                            guard.mount_path = outcome.mount_path;
                                            guard.volume_name = outcome.volume_name;
                                            guard.webdav_url = outcome.webdav_url;
                                        }

                                        if let Some(h) = &hook {
                                            h.on_event(StickyAttachEvent::Attached {
                                                slot_id,
                                                busid,
                                                local_bridge_addr: outcome.local_addr,
                                                device: Box::new(device),
                                                vhci_handle: outcome.vhci_handle,
                                            })
                                            .await;
                                        }

                                        active_transport = Some(outcome.transport);
                                        had_attached = true;
                                    }
                                    Err(err) => {
                                        warn!(
                                            busid = %busid,
                                            mode = %device.inferred_mode,
                                            error = %err,
                                            "failed to attach device on SlotDeviceReady"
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
                                detach_active_transport(&vhci, &mut active_transport).await;
                                {
                                    let mut guard = task_snapshot.write().await;
                                    guard.state = SlotState::Available;
                                    guard.local_bridge_addr = None;
                                    guard.fast_path = None;
                                    guard.mount_path = None;
                                    guard.volume_name = None;
                                    guard.webdav_url = None;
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
                                lease_still_active = false;
                                break;
                            }
                        }
                    }
                    changed = control_closed.changed() => {
                        if changed.is_err() || *control_closed.borrow() {
                            drain_buffered_revoked(&mut event_rx, &lease_id, &hook).await;
                            lease_still_active = false;
                            debug!(
                                lease_id = %lease_id,
                                "remote Control Plane disconnected; detaching sticky attachment"
                            );
                            break;
                        }
                    }
                }
            }

            detach_active_transport(&vhci, &mut active_transport).await;
            {
                let mut guard = task_snapshot.write().await;
                guard.state = SlotState::Available;
                guard.local_bridge_addr = None;
                guard.fast_path = None;
                guard.mount_path = None;
                guard.volume_name = None;
                guard.webdav_url = None;
            }
            if lease_still_active && !client.is_closed() {
                let _ =
                    tokio::time::timeout(Duration::from_secs(2), client.release_lease(&lease_id))
                        .await;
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

async fn drain_buffered_revoked(
    event_rx: &mut broadcast::Receiver<HostPushEvent>,
    lease_id: &str,
    hook: &Option<Arc<dyn ClientAttachHook>>,
) {
    loop {
        match event_rx.try_recv() {
            Ok(HostPushEvent::SlotRevoked {
                lease_id: ev_lease,
                slot_id,
                reason,
            }) if ev_lease == lease_id => {
                if let Some(h) = hook {
                    h.on_event(StickyAttachEvent::Revoked { slot_id, reason })
                        .await;
                }
                break;
            }
            Ok(_) => {}
            Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed) => {
                break
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn attach_device_for_mode(
    transport: &Arc<dyn MeshTransport>,
    client: &Arc<ControlClient>,
    pool: &Arc<PrewarmedStreamPool>,
    vhci: &Option<Arc<dyn ClientVhciAdapter>>,
    cfg: &StickyAttachConfig,
    options: StickyAttachOptions,
    busid: &str,
    device: &UsbDeviceSummary,
    usbip_token: String,
    preferred_fast_path: Option<FastPathKind>,
    storage_volume_name: Option<String>,
) -> Result<AttachOutcome> {
    let is_mass_storage = matches!(
        device.inferred_mode,
        InferredDeviceMode::MassStorage | InferredDeviceMode::Uf2MassStorage
    );
    let use_storage_fastpath = matches!(
        preferred_fast_path,
        Some(FastPathKind::Storage | FastPathKind::StorageNfs)
    ) || (options.prefer_storage_fastpath && is_mass_storage);

    if use_storage_fastpath {
        let storage_kind = if options
            .prefer_storage_nfs
            .unwrap_or(cfg!(target_os = "macos"))
        {
            FastPathKind::StorageNfs
        } else {
            FastPathKind::Storage
        };
        let initial_grant = client.request_fast_path(&cfg.slot_id, storage_kind).await?;
        let bridge = StorageFastPathBridgeHandle::start(
            Arc::clone(transport),
            Arc::clone(client),
            cfg.peer_addr.clone(),
            cfg.slot_id.clone(),
            busid.to_string(),
            storage_kind,
            initial_grant,
            storage_volume_name,
            options.auto_mount_storage,
        )
        .await?;
        let local_addr = bridge.local_addr();
        let mount_path = bridge.mount_path_string();
        let volume_name = Some(bridge.volume_name().to_string());
        let webdav_url = Some(bridge.webdav_url().to_string());
        info!(
            slot_id = %cfg.slot_id,
            busid = %busid,
            kind = ?storage_kind,
            %local_addr,
            volume = ?volume_name,
            mount_path = ?mount_path,
            "attached USB storage device via File-Level Storage Fast-Path"
        );
        return Ok(AttachOutcome {
            transport: ActiveClientTransport::StorageFastPath { bridge },
            local_addr,
            vhci_handle: None,
            fast_path: Some(storage_kind),
            mount_path,
            volume_name,
            webdav_url,
        });
    }

    if options.prefer_adb_fastpath && device.inferred_mode == InferredDeviceMode::Adb {
        let initial_grant = client
            .request_fast_path(&cfg.slot_id, FastPathKind::Adb)
            .await?;
        let bridge = AdbFastPathBridgeHandle::start(
            Arc::clone(transport),
            Arc::clone(client),
            cfg.peer_addr.clone(),
            cfg.slot_id.clone(),
            busid.to_string(),
            initial_grant,
            options.auto_adb_connect,
        )
        .await?;
        let local_addr = bridge.local_addr();
        info!(
            slot_id = %cfg.slot_id,
            busid = %busid,
            %local_addr,
            "attached ADB device via zero-VM native ADB fast-path"
        );
        return Ok(AttachOutcome {
            transport: ActiveClientTransport::AdbFastPath { bridge },
            local_addr,
            vhci_handle: None,
            fast_path: Some(FastPathKind::Adb),
            mount_path: None,
            volume_name: None,
            webdav_url: None,
        });
    }

    let bridge_scope = if cfg!(target_os = "macos") && vhci.is_some() {
        BridgeBindScope::LoopbackAndVmnet
    } else {
        BridgeBindScope::LoopbackOnly
    };
    let bridge = LoopbackBridge::start_with_pool_scoped(
        pool,
        DataStreamHandshake::new(usbip_token, busid.to_string()),
        bridge_scope,
    )
    .await?;
    let local_addr = bridge.local_addr();
    let vhci_handle = if let Some(adapter) = vhci {
        match adapter
            .attach(local_addr, busid, devid_from_busid(busid), device.speed)
            .await
        {
            Ok(handle) => Some(handle),
            Err(err) => {
                let _ = bridge.shutdown().await;
                return Err(err.into());
            }
        }
    } else {
        None
    };

    Ok(AttachOutcome {
        transport: ActiveClientTransport::UsbIp {
            bridge,
            vhci_handle: vhci_handle.clone(),
        },
        local_addr,
        vhci_handle,
        fast_path: None,
        mount_path: None,
        volume_name: None,
        webdav_url: None,
    })
}

async fn detach_active_transport(
    vhci: &Option<Arc<dyn ClientVhciAdapter>>,
    active_transport: &mut Option<ActiveClientTransport>,
) {
    match active_transport.take() {
        Some(ActiveClientTransport::UsbIp {
            bridge,
            vhci_handle,
        }) => {
            if let (Some(adapter), Some(handle)) = (vhci, vhci_handle) {
                if let Err(err) = adapter.detach(&handle).await {
                    warn!(
                        rhport = handle.rhport,
                        busid = %handle.busid,
                        error = %err,
                        "VHCI detach failed"
                    );
                }
            }
            let _ = bridge.shutdown().await;
        }
        Some(ActiveClientTransport::AdbFastPath { bridge }) => {
            bridge.shutdown().await;
        }
        Some(ActiveClientTransport::StorageFastPath { bridge }) => {
            bridge.shutdown().await;
        }
        None => {}
    }
}

fn bind_adb_fastpath_listener() -> Result<TcpListener> {
    bind_loopback_port_range(ADB_FASTPATH_PORT_START, ADB_FASTPATH_PORT_END)
}

fn bind_loopback_port_range(start_port: u16, end_port: u16) -> Result<TcpListener> {
    for port in start_port..=end_port {
        match bind_loopback_tcp_port(port) {
            Ok(listener) => return Ok(listener),
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                continue;
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(bind_loopback_tcp_port(0)?)
}

fn bind_loopback_tcp_port(port: u16) -> std::io::Result<TcpListener> {
    let socket = TcpSocket::new_v4()?;
    if let Err(err) = socket.set_recv_buffer_size(LOOPBACK_SOCKET_BUF_BYTES) {
        debug!(error = %err, "unable to tune fast-path SO_RCVBUF");
    }
    if let Err(err) = socket.set_send_buffer_size(LOOPBACK_SOCKET_BUF_BYTES) {
        debug!(error = %err, "unable to tune fast-path SO_SNDBUF");
    }
    socket.bind(SocketAddr::from(([127, 0, 0, 1], port)))?;
    socket.listen(16)
}

fn bind_loopback_v6_tcp_port(port: u16) -> std::io::Result<TcpListener> {
    let socket = TcpSocket::new_v6()?;
    if let Err(err) = socket.set_recv_buffer_size(LOOPBACK_SOCKET_BUF_BYTES) {
        debug!(error = %err, "unable to tune IPv6 storage fast-path SO_RCVBUF");
    }
    if let Err(err) = socket.set_send_buffer_size(LOOPBACK_SOCKET_BUF_BYTES) {
        debug!(error = %err, "unable to tune IPv6 storage fast-path SO_SNDBUF");
    }
    socket.bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port)))?;
    socket.listen(16)
}

fn bind_storage_loopback_listeners(
    start_port: u16,
    end_port: u16,
) -> Result<(TcpListener, Option<TcpListener>)> {
    for port in start_port..=end_port {
        let v4 = match bind_loopback_tcp_port(port) {
            Ok(l) => l,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                continue;
            }
            Err(err) => return Err(err.into()),
        };
        match bind_loopback_v6_tcp_port(port) {
            Ok(v6) => return Ok((v4, Some(v6))),
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
                // Another process holds `[::1]:port`; try the next port so both IPv4 and IPv6
                // `TailCable.localhost` lookups connect to our dual-stack bridge on first SYN.
                drop(v4);
                continue;
            }
            Err(err) => {
                debug!(port, error = %err, "IPv6 loopback bind skipped for Storage Fast-Path");
                return Ok((v4, None));
            }
        }
    }
    let v4 = bind_loopback_tcp_port(0)?;
    let port = v4.local_addr()?.port();
    let v6 = match bind_loopback_v6_tcp_port(port) {
        Ok(l) => Some(l),
        Err(err) => {
            debug!(port, error = %err, "ephemeral IPv6 loopback bind skipped for Storage Fast-Path");
            None
        }
    };
    Ok((v4, v6))
}

/// Locates a local `adb` CLI binary across `PATH`, Homebrew, and standard Android SDK paths.
pub fn find_adb_binary() -> Option<PathBuf> {
    let bin_name = if cfg!(windows) { "adb.exe" } else { "adb" };
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if !dir.as_os_str().is_empty() {
                candidates.push(dir.join(bin_name));
            }
        }
    }

    #[cfg(not(windows))]
    {
        candidates.push(PathBuf::from("/opt/homebrew/bin/adb"));
        candidates.push(PathBuf::from("/usr/local/bin/adb"));
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            candidates.push(home.join("Library/Android/sdk/platform-tools/adb"));
            candidates.push(home.join("Android/Sdk/platform-tools/adb"));
        }
    }

    #[cfg(windows)]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            candidates
                .push(PathBuf::from(local_app_data).join("Android\\Sdk\\platform-tools\\adb.exe"));
        }
    }

    for env_key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(root) = std::env::var_os(env_key) {
            if !root.is_empty() {
                candidates.push(PathBuf::from(root).join("platform-tools").join(bin_name));
            }
        }
    }

    candidates.into_iter().find(|path| is_executable_file(path))
}

fn is_executable_file(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn spawn_adb_cli_best_effort(subcommand: &'static str, addr: SocketAddr) {
    let Some(adb_bin) = find_adb_binary() else {
        debug!(subcommand, %addr, "adb CLI not found; skipping automatic adb {subcommand}");
        return;
    };
    tokio::spawn(async move {
        let target = addr.to_string();
        let fut = tokio::process::Command::new(&adb_bin)
            .args([subcommand, &target])
            .output();
        match tokio::time::timeout(Duration::from_secs(4), fut).await {
            Ok(Ok(out)) if out.status.success() => {
                debug!(
                    adb = %adb_bin.display(),
                    subcommand,
                    %addr,
                    stdout = %String::from_utf8_lossy(&out.stdout).trim(),
                    "auto adb command completed"
                );
            }
            Ok(Ok(out)) => {
                debug!(
                    adb = %adb_bin.display(),
                    subcommand,
                    %addr,
                    code = ?out.status.code(),
                    stderr = %String::from_utf8_lossy(&out.stderr).trim(),
                    "auto adb command returned non-zero status (best-effort)"
                );
            }
            Ok(Err(err)) => {
                debug!(
                    adb = %adb_bin.display(),
                    subcommand,
                    %addr,
                    error = %err,
                    "failed to spawn best-effort adb command"
                );
            }
            Err(_) => {
                debug!(adb = %adb_bin.display(), subcommand, %addr, "best-effort adb command timed out");
            }
        }
    });
}

// ============================================================================
// Pure-Rust ADB SmartSocket (127.0.0.1:5037) Client & Late-Start Watcher
// ============================================================================

/// Returns the local ADB SmartSocket server address (`127.0.0.1:5037` by default, or
/// `127.0.0.1:$ANDROID_ADB_SERVER_PORT` when set to a valid non-zero port).
pub fn default_adb_server_addr() -> SocketAddr {
    let port = std::env::var("ANDROID_ADB_SERVER_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_ADB_SERVER_PORT);
    SocketAddr::from(([127, 0, 0, 1], port))
}

/// Sends a single length-prefixed command over the ADB SmartSocket protocol (`{:04x}{cmd}`)
/// to `server_addr` with a `1.5s` timeout, returning the UTF-8 payload on `OKAY` or a
/// descriptive error on `FAIL` / I/O failure.
pub async fn adb_smartsocket_command(server_addr: SocketAddr, cmd: &str) -> Result<String> {
    adb_smartsocket_command_with_timeout(server_addr, cmd, ADB_SMARTSOCKET_CMD_TIMEOUT).await
}

/// Timeout-configurable variant of [`adb_smartsocket_command`].
pub async fn adb_smartsocket_command_with_timeout(
    server_addr: SocketAddr,
    cmd: &str,
    timeout: Duration,
) -> Result<String> {
    if cmd.len() > 0xffff {
        return Err(DaemonError::InvalidConfig(format!(
            "ADB SmartSocket command length {} exceeds 65535 bytes",
            cmd.len()
        )));
    }

    let wire_req = format!("{:04x}{cmd}", cmd.len());
    let fut = async move {
        let mut stream = TcpStream::connect(server_addr).await?;
        let _ = stream.set_nodelay(true);
        stream.write_all(wire_req.as_bytes()).await?;
        stream.flush().await?;

        let mut status = [0u8; 4];
        stream.read_exact(&mut status).await?;

        match &status {
            b"OKAY" => read_adb_smartsocket_optional_body(&mut stream).await,
            b"FAIL" => {
                let reason = read_adb_smartsocket_optional_body(&mut stream)
                    .await
                    .unwrap_or_else(|_| "unknown ADB server failure".to_string());
                Err(DaemonError::UsbIp(format!(
                    "ADB server rejected '{cmd}': {reason}"
                )))
            }
            other => Err(DaemonError::UsbIp(format!(
                "unexpected ADB SmartSocket status '{}'",
                String::from_utf8_lossy(other)
            ))),
        }
    };

    tokio::time::timeout(timeout, fut).await.map_err(|_| {
        DaemonError::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("ADB SmartSocket command '{cmd}' to {server_addr} timed out"),
        ))
    })?
}

async fn read_adb_smartsocket_optional_body(stream: &mut TcpStream) -> Result<String> {
    let mut len_hex = [0u8; 4];
    let mut filled = 0usize;
    while filled < 4 {
        let n = stream.read(&mut len_hex[filled..]).await?;
        if n == 0 {
            return if filled == 0 {
                Ok(String::new())
            } else {
                Err(DaemonError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "truncated ADB SmartSocket length header",
                )))
            };
        }
        filled += n;
    }

    let len_str = std::str::from_utf8(&len_hex).map_err(|_| {
        DaemonError::UsbIp("non-UTF-8 length prefix in ADB SmartSocket response".to_string())
    })?;
    let body_len = usize::from_str_radix(len_str, 16).map_err(|_| {
        DaemonError::UsbIp(format!(
            "invalid hex length prefix '{len_str}' in ADB SmartSocket response"
        ))
    })?;
    if body_len > MAX_ADB_SMARTSOCKET_BODY_LEN {
        return Err(DaemonError::UsbIp(format!(
            "ADB SmartSocket response length {body_len} exceeds limit {MAX_ADB_SMARTSOCKET_BODY_LEN}"
        )));
    }
    if body_len == 0 {
        return Ok(String::new());
    }

    let mut body = vec![0u8; body_len];
    stream.read_exact(&mut body).await?;
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Lists devices currently tracked by the ADB server at `server_addr` (`host:devices`).
pub async fn adb_server_list_devices(server_addr: SocketAddr) -> Result<String> {
    adb_smartsocket_command(server_addr, "host:devices").await
}

/// Registers a TCP ADB endpoint `target` with the ADB server at `server_addr` (`host:connect:<target>`).
pub async fn adb_server_connect(server_addr: SocketAddr, target: SocketAddr) -> Result<String> {
    adb_smartsocket_command(server_addr, &format!("host:connect:{target}")).await
}

/// Unregisters a TCP ADB endpoint `target` from the ADB server at `server_addr` (`host:disconnect:<target>`).
pub async fn adb_server_disconnect(server_addr: SocketAddr, target: SocketAddr) -> Result<String> {
    adb_smartsocket_command(server_addr, &format!("host:disconnect:{target}")).await
}

fn adb_devices_lists_target(devices_output: &str, target: SocketAddr) -> bool {
    let needle = target.to_string();
    devices_output
        .lines()
        .any(|line| line.split_whitespace().next() == Some(needle.as_str()))
}

async fn run_adb_smartsocket_auto_register(
    adb_server_addr: SocketAddr,
    local_addr: SocketAddr,
    watch_interval: Duration,
    allow_cli_fallback: bool,
    shutdown: CancellationToken,
) {
    let mut registered_while_server_up = false;

    // 1. Immediate direct registration attempt against running ADB SmartSocket (e.g. scrcpy / Android Studio).
    let initial_res = tokio::select! {
        biased;
        _ = shutdown.cancelled() => return,
        res = adb_server_connect(adb_server_addr, local_addr) => res,
    };

    match initial_res {
        Ok(resp) => {
            info!(
                server = %adb_server_addr,
                target = %local_addr,
                %resp,
                "auto-registered ADB fast-path via direct SmartSocket"
            );
            registered_while_server_up = true;
        }
        Err(err) => {
            debug!(
                server = %adb_server_addr,
                target = %local_addr,
                error = %err,
                "direct ADB SmartSocket not available on attach; trying CLI fallback & watching for late start"
            );
            if allow_cli_fallback {
                spawn_adb_cli_best_effort("connect", local_addr);
            }
        }
    }

    // 2. Late-start / restart watcher: checks every `watch_interval` (3s in production) whether
    //    `127.0.0.1:5037` has come online since last failure and registers once per server uptime.
    let mut tick = tokio::time::interval(watch_interval.max(Duration::from_millis(20)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Consume the immediate tick since we just ran the startup attempt above.
    tick.tick().await;

    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            _ = tick.tick() => {
                let devices_res = tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    res = adb_smartsocket_command_with_timeout(
                        adb_server_addr,
                        "host:devices",
                        ADB_SMARTSOCKET_POLL_TIMEOUT,
                    ) => res,
                };

                match devices_res {
                    Ok(devices_output) => {
                        if !registered_while_server_up {
                            if adb_devices_lists_target(&devices_output, local_addr) {
                                registered_while_server_up = true;
                            } else {
                                let connect_res = tokio::select! {
                                    biased;
                                    _ = shutdown.cancelled() => break,
                                    res = adb_server_connect(adb_server_addr, local_addr) => res,
                                };
                                match connect_res {
                                    Ok(resp) => {
                                        info!(
                                            server = %adb_server_addr,
                                            target = %local_addr,
                                            %resp,
                                            "auto-registered ADB fast-path after SmartSocket server came online"
                                        );
                                        registered_while_server_up = true;
                                    }
                                    Err(err) => {
                                        debug!(
                                            server = %adb_server_addr,
                                            target = %local_addr,
                                            error = %err,
                                            "late ADB SmartSocket connect attempt failed"
                                        );
                                    }
                                }
                            }
                        }
                    }
                    Err(_) => {
                        // ADB server is down or restarted; allow fresh registration once it returns.
                        registered_while_server_up = false;
                    }
                }
            }
        }
    }
}
