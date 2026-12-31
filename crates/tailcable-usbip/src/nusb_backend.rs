use std::collections::{BTreeMap, HashMap};
use std::future::{Future, IntoFuture};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use nusb::descriptors::TransferType;
use nusb::transfer::{
    Buffer, Bulk, ControlIn, ControlOut, ControlType, In, Interrupt, Out, Recipient, TransferError,
};
use tailcable_usbip_proto::{
    SetupPacket, UrbTransferFlags, UsbIpDevice, UsbIpDirection, UsbIpInterface, UsbIpSpeed,
};
use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;
use tracing::{debug, trace, warn};

use crate::backend::{
    align_in_length, intercept_ep0_standard_request, should_send_zlp, EndpointKind,
    StandardControlAction, UsbDeviceBackend, UsbTransferError,
};

/// Maximum cached IN buffer capacity retained per endpoint (256 KiB).
const MAX_POOLED_BUFFER_CAP: usize = 256 * 1024;

/// Default timeout for EP0 control transfers and blocking OS control operations.
const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// Extra grace window added on top of `control_timeout` for the Rust-side safety timeout so
/// healthy OS/IOKit timeouts (`IOUSBDevRequestTO`) still complete first when working normally,
/// while a stalled OS callback is guaranteed to fail with `-ETIMEDOUT` (`-110`).
const CONTROL_SAFETY_TIMEOUT_MARGIN: Duration = Duration::from_millis(500);

/// Maximum time to wait when draining a cancelled `nusb` transfer completion.
const CANCEL_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

/// On Windows (WinUSB) and macOS (IOKit), re-issuing `SET_CONFIGURATION` for the already-active
/// configuration is either unsupported (WinUSB) or triggers blocking kernel arbitration/teardown
/// against sibling or kernel-owned interfaces (e.g. `IOUSBMassStorageDriver` or composite Android
/// MTP+ADB). Treat matching active configurations as an idempotent no-op on both platforms.
const IDEMPOTENT_SET_CONFIGURATION: bool = cfg!(any(target_os = "windows", target_os = "macos"));

/// Only Linux distinguishes `detach_and_claim_interface` from `claim_interface`; on macOS and
/// Windows `nusb` aliases them to the exact same call.
const RETRY_CLAIM_AFTER_DETACH: bool = cfg!(target_os = "linux");

#[inline]
const fn is_idempotent_active_configuration(
    active_config: Option<u8>,
    requested: u8,
    os_idempotent: bool,
) -> bool {
    os_idempotent && matches!(active_config, Some(active) if active == requested)
}

#[inline]
fn should_retry_claim_after_detach_error(kind: nusb::ErrorKind, is_linux: bool) -> bool {
    is_linux
        && !matches!(
            kind,
            nusb::ErrorKind::Busy | nusb::ErrorKind::Disconnected | nusb::ErrorKind::NotFound
        )
}

#[inline]
fn control_safety_timeout(control_timeout: Duration) -> Duration {
    control_timeout.saturating_add(CONTROL_SAFETY_TIMEOUT_MARGIN)
}

async fn await_cancellable_with_timeout<T, F>(
    fut: F,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<T, UsbTransferError>
where
    F: Future<Output = Result<T, UsbTransferError>>,
{
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(UsbTransferError::Cancelled),
        res = tokio::time::timeout(timeout, fut) => match res {
            Ok(inner) => inner,
            Err(_) => Err(UsbTransferError::Timeout),
        },
    }
}

async fn await_control_with_safety_timeout<T, F>(
    fut: F,
    control_timeout: Duration,
    cancel: &CancellationToken,
) -> Result<T, UsbTransferError>
where
    F: Future<Output = Result<T, UsbTransferError>>,
{
    await_cancellable_with_timeout(fut, control_safety_timeout(control_timeout), cancel).await
}

trait ClaimError: std::fmt::Display {
    fn kind(&self) -> nusb::ErrorKind;
    fn into_transfer_error(self) -> UsbTransferError;
}

impl ClaimError for nusb::Error {
    fn kind(&self) -> nusb::ErrorKind {
        nusb::Error::kind(self)
    }

    fn into_transfer_error(self) -> UsbTransferError {
        map_nusb_error(self)
    }
}

#[derive(Clone, Copy)]
struct ClaimOptions<'a> {
    timeout: Duration,
    cancel: &'a CancellationToken,
    is_linux: bool,
}

async fn claim_with_policy<I, E, FDetach, FClaim, FutDetach, FutClaim>(
    iface_num: u8,
    opts: ClaimOptions<'_>,
    detach_and_claim: FDetach,
    claim_only: FClaim,
) -> Result<I, UsbTransferError>
where
    E: ClaimError,
    FDetach: FnOnce() -> FutDetach,
    FClaim: FnOnce() -> FutClaim,
    FutDetach: IntoFuture<Output = Result<I, E>>,
    FutClaim: IntoFuture<Output = Result<I, E>>,
{
    let deadline = tokio::time::Instant::now() + opts.timeout;
    let first_attempt = await_cancellable_with_timeout(
        async { Ok(detach_and_claim().await) },
        opts.timeout,
        opts.cancel,
    )
    .await;

    let first_err = match first_attempt {
        Ok(Ok(iface)) => return Ok(iface),
        Ok(Err(err)) => err,
        Err(UsbTransferError::Timeout) => {
            warn!(
                interface = iface_num,
                timeout_ms = opts.timeout.as_millis() as u64,
                "claiming USB interface timed out"
            );
            return Err(UsbTransferError::Timeout);
        }
        Err(err) => return Err(err),
    };

    let err_kind = first_err.kind();
    if err_kind == nusb::ErrorKind::Busy {
        #[cfg(target_os = "macos")]
        warn!(
            interface = iface_num,
            error = %first_err,
            "failed to claim USB interface: exclusive access denied (kIOReturnExclusiveAccess); \
             a macOS kernel driver (such as IOUSBMassStorageDriver) holds this interface and \
             cannot be detached from user space under SIP"
        );
        #[cfg(not(target_os = "macos"))]
        warn!(
            interface = iface_num,
            error = %first_err,
            "failed to claim USB interface: interface is busy / exclusively owned by another driver"
        );
    }

    if !should_retry_claim_after_detach_error(err_kind, opts.is_linux) {
        return Err(first_err.into_transfer_error());
    }

    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        warn!(
            interface = iface_num,
            timeout_ms = opts.timeout.as_millis() as u64,
            "claiming USB interface timed out before retry"
        );
        return Err(UsbTransferError::Timeout);
    }

    debug!(
        interface = iface_num,
        error = %first_err,
        "detach_and_claim_interface failed on Linux, retrying claim_interface"
    );
    let retry_attempt =
        await_cancellable_with_timeout(async { Ok(claim_only().await) }, remaining, opts.cancel)
            .await;

    match retry_attempt {
        Ok(Ok(iface)) => Ok(iface),
        Ok(Err(err)) => {
            if err.kind() == nusb::ErrorKind::Busy {
                warn!(
                    interface = iface_num,
                    error = %err,
                    "failed to claim USB interface on retry: interface is busy / exclusively owned"
                );
            }
            Err(err.into_transfer_error())
        }
        Err(UsbTransferError::Timeout) => {
            warn!(
                interface = iface_num,
                timeout_ms = opts.timeout.as_millis() as u64,
                "retrying USB interface claim timed out"
            );
            Err(UsbTransferError::Timeout)
        }
        Err(err) => Err(err),
    }
}

/// Lock-free (across OS I/O) claimed-interface cache with per-interface claim serialization and
/// configuration-generation invalidation.
struct InterfaceCache<I> {
    claimed: RwLock<BTreeMap<u8, I>>,
    claim_locks: StdMutex<HashMap<u8, Arc<Mutex<()>>>>,
    config_generation: AtomicU64,
}

impl<I: Clone> InterfaceCache<I> {
    fn new() -> Self {
        Self {
            claimed: RwLock::new(BTreeMap::new()),
            claim_locks: StdMutex::new(HashMap::new()),
            config_generation: AtomicU64::new(0),
        }
    }

    fn claim_lock_for(&self, iface_num: u8) -> Arc<Mutex<()>> {
        let mut guard = self
            .claim_locks
            .lock()
            .expect("interface claim lock map poisoned");
        Arc::clone(
            guard
                .entry(iface_num)
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    #[cfg(any(not(target_os = "windows"), test))]
    async fn get(&self, iface_num: u8) -> Option<I> {
        self.claimed.read().await.get(&iface_num).cloned()
    }

    #[cfg(target_os = "windows")]
    async fn first_cancellable(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Option<I>, UsbTransferError> {
        let guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(UsbTransferError::Cancelled),
            g = self.claimed.read() => g,
        };
        Ok(guard.values().next().cloned())
    }

    async fn clear_for_reconfigure(
        &self,
        cancel: Option<&CancellationToken>,
    ) -> Result<(), UsbTransferError> {
        let mut guard = match cancel {
            Some(token) => tokio::select! {
                biased;
                _ = token.cancelled() => return Err(UsbTransferError::Cancelled),
                g = self.claimed.write() => g,
            },
            None => self.claimed.write().await,
        };
        self.config_generation.fetch_add(1, Ordering::AcqRel);
        guard.clear();
        Ok(())
    }

    async fn ensure_claimed<E, FDetach, FClaim, FutDetach, FutClaim, FOnInsert>(
        &self,
        iface_num: u8,
        opts: ClaimOptions<'_>,
        detach_and_claim: FDetach,
        claim_only: FClaim,
        on_insert: FOnInsert,
    ) -> Result<I, UsbTransferError>
    where
        E: ClaimError,
        FDetach: FnOnce() -> FutDetach,
        FClaim: FnOnce() -> FutClaim,
        FutDetach: IntoFuture<Output = Result<I, E>>,
        FutClaim: IntoFuture<Output = Result<I, E>>,
        FOnInsert: FnOnce(&I),
    {
        if opts.cancel.is_cancelled() {
            return Err(UsbTransferError::Cancelled);
        }

        // Fast path: already claimed.
        {
            let guard = tokio::select! {
                biased;
                _ = opts.cancel.cancelled() => return Err(UsbTransferError::Cancelled),
                g = self.claimed.read() => g,
            };
            if let Some(iface) = guard.get(&iface_num) {
                return Ok(iface.clone());
            }
        }

        // Serialize concurrent claims ONLY for this specific interface number, never holding
        // `self.claimed.write()` across blocking OS `claim_interface` calls.
        let claim_lock = self.claim_lock_for(iface_num);
        let _claim_guard = tokio::select! {
            biased;
            _ = opts.cancel.cancelled() => return Err(UsbTransferError::Cancelled),
            g = claim_lock.lock() => g,
        };

        // Re-check cache after acquiring per-interface claim lock.
        {
            let guard = tokio::select! {
                biased;
                _ = opts.cancel.cancelled() => return Err(UsbTransferError::Cancelled),
                g = self.claimed.read() => g,
            };
            if let Some(iface) = guard.get(&iface_num) {
                return Ok(iface.clone());
            }
        }

        let gen_before = self.config_generation.load(Ordering::Acquire);
        debug!(interface = iface_num, "claiming USB interface via nusb");

        let claimed = claim_with_policy(iface_num, opts, detach_and_claim, claim_only).await?;

        let mut guard = self.claimed.write().await;
        if self.config_generation.load(Ordering::Acquire) != gen_before {
            drop(claimed);
            return Err(UsbTransferError::Cancelled);
        }
        on_insert(&claimed);
        guard.insert(iface_num, claimed.clone());
        if opts.cancel.is_cancelled() {
            return Err(UsbTransferError::Cancelled);
        }
        Ok(claimed)
    }
}

#[derive(Debug, Clone, Copy)]
struct EndpointMeta {
    interface_number: u8,
    kind: EndpointKind,
    max_packet_size: usize,
}

#[derive(Debug, Clone)]
struct DeviceTopologyCache {
    usbip_device: UsbIpDevice,
    interfaces: Vec<UsbIpInterface>,
    endpoints: HashMap<u8, EndpointMeta>,
}

struct PooledBulkIn {
    ep: nusb::Endpoint<Bulk, In>,
    buf_pool: Option<Buffer>,
}

struct PooledInterruptIn {
    ep: nusb::Endpoint<Interrupt, In>,
    buf_pool: Option<Buffer>,
}

enum OpenEndpoint {
    BulkIn(PooledBulkIn),
    BulkOut(nusb::Endpoint<Bulk, Out>),
    InterruptIn(PooledInterruptIn),
    InterruptOut(nusb::Endpoint<Interrupt, Out>),
}

/// Configuration for [`NusbBackend`].
#[derive(Debug, Clone)]
pub struct NusbBackendConfig {
    /// Optional explicit USB/IP `busid` override (otherwise synthesized from `bus_id` + `port_chain`).
    pub busid_override: Option<String>,
    /// Optional explicit USB/IP `path` override.
    pub path_override: Option<String>,
    /// Timeout for EP0 control requests.
    pub control_timeout: Duration,
}

impl Default for NusbBackendConfig {
    fn default() -> Self {
        Self {
            busid_override: None,
            path_override: None,
            control_timeout: DEFAULT_CONTROL_TIMEOUT,
        }
    }
}

/// Physical USB host backend wrapping `nusb` (macOS IOKit, Linux usbfs, Windows WinUSB).
pub struct NusbBackend {
    device: nusb::Device,
    control_timeout: Duration,
    /// Synchronous descriptor snapshot so `usbip_device()`, `usbip_interfaces()`, and endpoint
    /// lookups never need async locks.
    cache: StdRwLock<DeviceTopologyCache>,
    /// Claimed interfaces indexed by `bInterfaceNumber` (never held locked across OS claim I/O).
    interfaces: InterfaceCache<nusb::Interface>,
    /// Opened endpoints indexed by 8-bit USB endpoint address (e.g. `0x01`, `0x81`).
    /// Each endpoint has its own `tokio::sync::Mutex` so Bulk IN, Bulk OUT, Interrupt, and EP0
    /// execute concurrently without head-of-line blocking.
    endpoints: RwLock<HashMap<u8, Arc<Mutex<OpenEndpoint>>>>,
}

impl NusbBackend {
    /// Open a physical USB device from an `nusb::DeviceInfo`.
    pub async fn open(
        info: &nusb::DeviceInfo,
        config: NusbBackendConfig,
    ) -> Result<Self, UsbTransferError> {
        let device = info.open().await.map_err(map_nusb_error)?;
        let (busnum, devnum, default_busid, default_path) = synthesize_device_identity(info);
        let busid = config.busid_override.unwrap_or(default_busid);
        let path = config.path_override.unwrap_or(default_path);
        let cache = build_topology_cache(&device, &path, &busid, busnum, devnum);

        Ok(Self {
            device,
            control_timeout: config.control_timeout,
            cache: StdRwLock::new(cache),
            interfaces: InterfaceCache::new(),
            endpoints: RwLock::new(HashMap::new()),
        })
    }

    /// Wrap an already-opened `nusb::Device` with explicit USB/IP identity fields.
    pub fn from_open_device(
        device: nusb::Device,
        path: &str,
        busid: &str,
        busnum: u32,
        devnum: u32,
        control_timeout: Duration,
    ) -> Self {
        let cache = build_topology_cache(&device, path, busid, busnum, devnum);
        Self {
            device,
            control_timeout,
            cache: StdRwLock::new(cache),
            interfaces: InterfaceCache::new(),
            endpoints: RwLock::new(HashMap::new()),
        }
    }

    /// Return the underlying `nusb::Device` handle.
    pub fn device(&self) -> &nusb::Device {
        &self.device
    }

    /// Refresh cached USB/IP device, interface, and endpoint metadata from `self.device`.
    fn refresh_cache(&self) {
        let (path, busid, busnum, devnum) = {
            let guard = self.cache.read().expect("topology cache lock poisoned");
            (
                guard.usbip_device.path_str(),
                guard.usbip_device.busid_str(),
                guard.usbip_device.busnum,
                guard.usbip_device.devnum,
            )
        };
        let mut updated = build_topology_cache(&self.device, &path, &busid, busnum, devnum);
        // Apply current alt settings for any claimed interfaces if known via active descriptors.
        let mut guard = self.cache.write().expect("topology cache lock poisoned");
        std::mem::swap(&mut *guard, &mut updated);
    }

    /// Refresh endpoints for a specific interface after `set_alt_setting`.
    fn refresh_interface_endpoints(&self, iface: &nusb::Interface) {
        let iface_num = iface.interface_number();
        let mut guard = self.cache.write().expect("topology cache lock poisoned");
        guard
            .endpoints
            .retain(|_, meta| meta.interface_number != iface_num);
        if let Some(desc) = iface.descriptor() {
            for ep in desc.endpoints() {
                guard.endpoints.insert(
                    ep.address(),
                    EndpointMeta {
                        interface_number: iface_num,
                        kind: map_transfer_type(ep.transfer_type()),
                        max_packet_size: ep.max_packet_size(),
                    },
                );
            }
        }
    }

    /// Ensure an interface is claimed (detaching kernel driver on Linux when needed) without
    /// holding the global interfaces write lock across blocking OS calls.
    async fn ensure_interface(
        &self,
        iface_num: u8,
        cancel: &CancellationToken,
    ) -> Result<nusb::Interface, UsbTransferError> {
        let opts = ClaimOptions {
            timeout: self.control_timeout,
            cancel,
            is_linux: RETRY_CLAIM_AFTER_DETACH,
        };
        self.interfaces
            .ensure_claimed(
                iface_num,
                opts,
                || self.device.detach_and_claim_interface(iface_num),
                || self.device.claim_interface(iface_num),
                |claimed| self.refresh_interface_endpoints(claimed),
            )
            .await
    }

    /// Ensure an endpoint handle is opened and cached for `ep_addr`.
    async fn ensure_endpoint(
        &self,
        ep_addr: u8,
        cancel: &CancellationToken,
    ) -> Result<Arc<Mutex<OpenEndpoint>>, UsbTransferError> {
        if cancel.is_cancelled() {
            return Err(UsbTransferError::Cancelled);
        }
        {
            let guard = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(UsbTransferError::Cancelled),
                g = self.endpoints.read() => g,
            };
            if let Some(ep) = guard.get(&ep_addr) {
                return Ok(Arc::clone(ep));
            }
        }

        let meta = {
            let guard = self.cache.read().expect("topology cache lock poisoned");
            guard.endpoints.get(&ep_addr).copied()
        }
        .ok_or_else(|| {
            UsbTransferError::InvalidArgument(format!("unknown endpoint 0x{ep_addr:02x}"))
        })?;

        let iface = self.ensure_interface(meta.interface_number, cancel).await?;

        let mut guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(UsbTransferError::Cancelled),
            g = self.endpoints.write() => g,
        };
        if let Some(ep) = guard.get(&ep_addr) {
            return Ok(Arc::clone(ep));
        }

        let is_in = (ep_addr & 0x80) != 0;
        let opened = match (meta.kind, is_in) {
            (EndpointKind::Bulk, true) => {
                let ep = iface
                    .endpoint::<Bulk, In>(ep_addr)
                    .map_err(map_nusb_error)?;
                OpenEndpoint::BulkIn(PooledBulkIn { ep, buf_pool: None })
            }
            (EndpointKind::Bulk, false) => {
                let ep = iface
                    .endpoint::<Bulk, Out>(ep_addr)
                    .map_err(map_nusb_error)?;
                OpenEndpoint::BulkOut(ep)
            }
            (EndpointKind::Interrupt, true) => {
                let ep = iface
                    .endpoint::<Interrupt, In>(ep_addr)
                    .map_err(map_nusb_error)?;
                OpenEndpoint::InterruptIn(PooledInterruptIn { ep, buf_pool: None })
            }
            (EndpointKind::Interrupt, false) => {
                let ep = iface
                    .endpoint::<Interrupt, Out>(ep_addr)
                    .map_err(map_nusb_error)?;
                OpenEndpoint::InterruptOut(ep)
            }
            (EndpointKind::Control | EndpointKind::Isochronous, _) => {
                return Err(UsbTransferError::Unsupported(format!(
                    "endpoint 0x{ep_addr:02x} kind {:?} is not supported via Bulk/Interrupt queue",
                    meta.kind
                )));
            }
        };

        let shared = Arc::new(Mutex::new(opened));
        guard.insert(ep_addr, Arc::clone(&shared));
        Ok(shared)
    }

    async fn drop_endpoints_for_interface(
        &self,
        iface_num: u8,
        cancel: &CancellationToken,
    ) -> Result<(), UsbTransferError> {
        let ep_addrs: Vec<u8> = {
            let guard = self.cache.read().expect("topology cache lock poisoned");
            guard
                .endpoints
                .iter()
                .filter(|(_, meta)| meta.interface_number == iface_num)
                .map(|(&addr, _)| addr)
                .collect()
        };
        let mut guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(UsbTransferError::Cancelled),
            g = self.endpoints.write() => g,
        };
        for addr in ep_addrs {
            guard.remove(&addr);
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    async fn windows_control_interface(
        &self,
        recipient: Recipient,
        index: u16,
        cancel: &CancellationToken,
    ) -> Result<nusb::Interface, UsbTransferError> {
        if recipient == Recipient::Interface {
            let iface_num = (index & 0xff) as u8;
            return self.ensure_interface(iface_num, cancel).await;
        }

        // Reuse an already-claimed WinUSB interface when available (e.g. ADB on composite interface 1).
        if let Some(iface) = self.interfaces.first_cancellable(cancel).await? {
            return Ok(iface);
        }

        // Otherwise try interface 0 first, then any other known interface in the active config.
        let mut candidates = vec![0u8];
        {
            let guard = self.cache.read().expect("topology cache lock poisoned");
            for meta in guard.endpoints.values() {
                if !candidates.contains(&meta.interface_number) {
                    candidates.push(meta.interface_number);
                }
            }
        }
        for iface_num in candidates {
            match self.ensure_interface(iface_num, cancel).await {
                Ok(iface) => return Ok(iface),
                Err(UsbTransferError::Cancelled) => return Err(UsbTransferError::Cancelled),
                Err(_) => continue,
            }
        }
        Err(UsbTransferError::InvalidArgument(
            "no WinUSB interface available for control transfer".into(),
        ))
    }

    async fn execute_control_in(
        &self,
        ctrl: ControlIn,
        cancel: CancellationToken,
    ) -> Result<Bytes, UsbTransferError> {
        let timeout = self.control_timeout;

        #[cfg(not(target_os = "windows"))]
        let fut = async {
            if ctrl.recipient == Recipient::Interface {
                let iface_num = (ctrl.index & 0xff) as u8;
                if let Some(iface) = self.interfaces.get(iface_num).await {
                    return iface
                        .control_in(ctrl, timeout)
                        .await
                        .map(Bytes::from)
                        .map_err(|err| map_control_transfer_error(err, &cancel));
                }
            }
            self.device
                .control_in(ctrl, timeout)
                .await
                .map(Bytes::from)
                .map_err(|err| map_control_transfer_error(err, &cancel))
        };

        #[cfg(target_os = "windows")]
        let fut = async {
            // Standard GET_DESCRIPTOR works via HubPort on Windows without claiming any WinUSB
            // interface (critical for composite Android phones where interface 0 is MTP).
            if ctrl.control_type == ControlType::Standard
                && ctrl.recipient == Recipient::Device
                && ctrl.request == 0x06
            {
                let desc_type = (ctrl.value >> 8) as u8;
                let desc_index = (ctrl.value & 0xff) as u8;
                let mut data = self
                    .device
                    .get_descriptor(desc_type, desc_index, ctrl.index, timeout)
                    .await
                    .map_err(|err| match err {
                        nusb::GetDescriptorError::Transfer(te) => {
                            map_control_transfer_error(te, &cancel)
                        }
                        nusb::GetDescriptorError::InvalidDescriptor => {
                            UsbTransferError::Fault("invalid USB descriptor".into())
                        }
                    })?;
                data.truncate(usize::from(ctrl.length));
                return Ok(Bytes::from(data));
            }
            let iface = self
                .windows_control_interface(ctrl.recipient, ctrl.index, &cancel)
                .await?;
            iface
                .control_in(ctrl, timeout)
                .await
                .map(Bytes::from)
                .map_err(|err| map_control_transfer_error(err, &cancel))
        };

        let res = await_control_with_safety_timeout(fut, timeout, &cancel).await;
        if matches!(res, Err(UsbTransferError::Timeout)) {
            warn!(
                request = format_args!("0x{:02x}", ctrl.request),
                value = format_args!("0x{:04x}", ctrl.value),
                index = format_args!("0x{:04x}", ctrl.index),
                timeout_ms = control_safety_timeout(timeout).as_millis() as u64,
                "EP0 control IN transfer timed out"
            );
        }
        res
    }

    async fn execute_control_out(
        &self,
        ctrl: ControlOut<'_>,
        cancel: CancellationToken,
    ) -> Result<Bytes, UsbTransferError> {
        let timeout = self.control_timeout;

        #[cfg(not(target_os = "windows"))]
        let fut = async {
            if ctrl.recipient == Recipient::Interface {
                let iface_num = (ctrl.index & 0xff) as u8;
                if let Some(iface) = self.interfaces.get(iface_num).await {
                    return iface
                        .control_out(ctrl, timeout)
                        .await
                        .map(|()| Bytes::new())
                        .map_err(|err| map_control_transfer_error(err, &cancel));
                }
            }
            self.device
                .control_out(ctrl, timeout)
                .await
                .map(|()| Bytes::new())
                .map_err(|err| map_control_transfer_error(err, &cancel))
        };

        #[cfg(target_os = "windows")]
        let fut = async {
            let iface = self
                .windows_control_interface(ctrl.recipient, ctrl.index, &cancel)
                .await?;
            iface
                .control_out(ctrl, timeout)
                .await
                .map(|()| Bytes::new())
                .map_err(|err| map_control_transfer_error(err, &cancel))
        };

        let res = await_control_with_safety_timeout(fut, timeout, &cancel).await;
        if matches!(res, Err(UsbTransferError::Timeout)) {
            warn!(
                request = format_args!("0x{:02x}", ctrl.request),
                value = format_args!("0x{:04x}", ctrl.value),
                index = format_args!("0x{:04x}", ctrl.index),
                timeout_ms = control_safety_timeout(timeout).as_millis() as u64,
                "EP0 control OUT transfer timed out"
            );
        }
        res
    }
}

#[async_trait]
impl UsbDeviceBackend for NusbBackend {
    fn usbip_device(&self) -> UsbIpDevice {
        self.cache
            .read()
            .expect("topology cache lock poisoned")
            .usbip_device
            .clone()
    }

    fn usbip_interfaces(&self) -> Vec<UsbIpInterface> {
        self.cache
            .read()
            .expect("topology cache lock poisoned")
            .interfaces
            .clone()
    }

    fn endpoint_transfer_type(&self, ep_addr: u8) -> Option<EndpointKind> {
        if ep_addr == 0 {
            return Some(EndpointKind::Control);
        }
        self.cache
            .read()
            .expect("topology cache lock poisoned")
            .endpoints
            .get(&ep_addr)
            .map(|m| m.kind)
    }

    fn endpoint_max_packet_size(&self, ep_addr: u8) -> Option<usize> {
        self.cache
            .read()
            .expect("topology cache lock poisoned")
            .endpoints
            .get(&ep_addr)
            .map(|m| m.max_packet_size)
    }

    async fn control_transfer(
        &self,
        setup: SetupPacket,
        data: Bytes,
        _flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<Bytes, UsbTransferError> {
        // Intercept standard EP0 requests even if called directly without UrbScheduler.
        if let Some(action) = intercept_ep0_standard_request(setup) {
            match action {
                StandardControlAction::SetConfiguration { configuration } => {
                    self.set_configuration(configuration, cancel).await?;
                    return Ok(Bytes::new());
                }
                StandardControlAction::SetAltSetting {
                    interface,
                    alt_setting,
                } => {
                    self.set_alt_setting(interface, alt_setting, cancel).await?;
                    return Ok(Bytes::new());
                }
                StandardControlAction::ClearHalt { endpoint_addr } => {
                    self.clear_halt(endpoint_addr, cancel).await?;
                    return Ok(Bytes::new());
                }
            }
        }

        let control_type = match setup.request_type() {
            0 => ControlType::Standard,
            1 => ControlType::Class,
            2 => ControlType::Vendor,
            other => {
                return Err(UsbTransferError::InvalidArgument(format!(
                    "invalid USB control request type: {other}"
                )));
            }
        };
        let recipient = match setup.recipient() {
            0 => Recipient::Device,
            1 => Recipient::Interface,
            2 => Recipient::Endpoint,
            3 => Recipient::Other,
            other => {
                return Err(UsbTransferError::InvalidArgument(format!(
                    "invalid USB control recipient: {other}"
                )));
            }
        };

        match setup.direction() {
            UsbIpDirection::In => {
                self.execute_control_in(
                    ControlIn {
                        control_type,
                        recipient,
                        request: setup.b_request,
                        value: setup.w_value,
                        index: setup.w_index,
                        length: setup.w_length,
                    },
                    cancel,
                )
                .await
            }
            UsbIpDirection::Out => {
                self.execute_control_out(
                    ControlOut {
                        control_type,
                        recipient,
                        request: setup.b_request,
                        value: setup.w_value,
                        index: setup.w_index,
                        data: &data,
                    },
                    cancel,
                )
                .await
            }
        }
    }

    async fn bulk_in(
        &self,
        ep_addr: u8,
        length: usize,
        _flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<Bytes, UsbTransferError> {
        if length == 0 {
            return Ok(Bytes::new());
        }
        let ep_lock = self.ensure_endpoint(ep_addr, &cancel).await?;
        let mut ep_guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(UsbTransferError::Cancelled),
            g = ep_lock.lock() => g,
        };
        let OpenEndpoint::BulkIn(pooled) = &mut *ep_guard else {
            return Err(UsbTransferError::InvalidArgument(format!(
                "endpoint 0x{ep_addr:02x} is not Bulk IN"
            )));
        };

        submit_and_await_in(&mut pooled.ep, &mut pooled.buf_pool, length, cancel).await
    }

    async fn bulk_out(
        &self,
        ep_addr: u8,
        data: Bytes,
        zero_packet: bool,
        _flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<usize, UsbTransferError> {
        let ep_lock = self.ensure_endpoint(ep_addr, &cancel).await?;
        let mut ep_guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(UsbTransferError::Cancelled),
            g = ep_lock.lock() => g,
        };
        let OpenEndpoint::BulkOut(ep) = &mut *ep_guard else {
            return Err(UsbTransferError::InvalidArgument(format!(
                "endpoint 0x{ep_addr:02x} is not Bulk OUT"
            )));
        };

        submit_and_await_out(ep, data, zero_packet, cancel).await
    }

    async fn interrupt_in(
        &self,
        ep_addr: u8,
        length: usize,
        _flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<Bytes, UsbTransferError> {
        if length == 0 {
            return Ok(Bytes::new());
        }
        let ep_lock = self.ensure_endpoint(ep_addr, &cancel).await?;
        let mut ep_guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(UsbTransferError::Cancelled),
            g = ep_lock.lock() => g,
        };
        let OpenEndpoint::InterruptIn(pooled) = &mut *ep_guard else {
            return Err(UsbTransferError::InvalidArgument(format!(
                "endpoint 0x{ep_addr:02x} is not Interrupt IN"
            )));
        };

        submit_and_await_in(&mut pooled.ep, &mut pooled.buf_pool, length, cancel).await
    }

    async fn interrupt_out(
        &self,
        ep_addr: u8,
        data: Bytes,
        zero_packet: bool,
        _flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<usize, UsbTransferError> {
        let ep_lock = self.ensure_endpoint(ep_addr, &cancel).await?;
        let mut ep_guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(UsbTransferError::Cancelled),
            g = ep_lock.lock() => g,
        };
        let OpenEndpoint::InterruptOut(ep) = &mut *ep_guard else {
            return Err(UsbTransferError::InvalidArgument(format!(
                "endpoint 0x{ep_addr:02x} is not Interrupt OUT"
            )));
        };

        submit_and_await_out(ep, data, zero_packet, cancel).await
    }

    async fn set_configuration(
        &self,
        configuration: u8,
        cancel: CancellationToken,
    ) -> Result<(), UsbTransferError> {
        if cancel.is_cancelled() {
            return Err(UsbTransferError::Cancelled);
        }
        debug!(configuration, "executing native nusb set_configuration");

        // WinUSB does not support changing configurations via set_configuration(), and on macOS
        // IOKit calling SetConfiguration() for the already-active configuration can block >5s or
        // fail with kIOReturnExclusiveAccess when a kernel driver holds an interface. USB/IP
        // clients (vhci_hcd / usbip-win2) routinely send SET_CONFIGURATION for the already-active
        // configuration during enumeration and reset recovery, so succeed cleanly when it matches.
        let active_config = self
            .device
            .active_configuration()
            .ok()
            .map(|c| c.configuration_value());
        if is_idempotent_active_configuration(
            active_config,
            configuration,
            IDEMPOTENT_SET_CONFIGURATION,
        ) {
            debug!(
                configuration,
                "set_configuration is a no-op because requested configuration is already active"
            );
            return Ok(());
        }

        // Drop all open endpoints and claimed interfaces before switching configurations.
        {
            let mut eps = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(UsbTransferError::Cancelled),
                g = self.endpoints.write() => g,
            };
            eps.clear();
        }
        self.interfaces.clear_for_reconfigure(Some(&cancel)).await?;

        let timeout = self.control_timeout;
        let res = await_cancellable_with_timeout(
            async {
                match self.device.set_configuration(configuration).await {
                    Ok(()) => Ok(()),
                    Err(err)
                        if err.kind() == nusb::ErrorKind::Unsupported
                            && self
                                .device
                                .active_configuration()
                                .ok()
                                .map(|c| c.configuration_value())
                                == Some(configuration) =>
                    {
                        debug!(
                            configuration,
                            "set_configuration unsupported by OS driver, but requested configuration is already active"
                        );
                        Ok(())
                    }
                    Err(err) => Err(map_nusb_error(err)),
                }
            },
            timeout,
            &cancel,
        )
        .await;

        match res {
            Ok(()) => {
                self.refresh_cache();
                Ok(())
            }
            Err(UsbTransferError::Timeout) => {
                warn!(
                    configuration,
                    timeout_ms = timeout.as_millis() as u64,
                    "native nusb set_configuration timed out"
                );
                Err(UsbTransferError::Timeout)
            }
            Err(err) => Err(err),
        }
    }

    async fn set_alt_setting(
        &self,
        interface: u8,
        alt_setting: u8,
        cancel: CancellationToken,
    ) -> Result<(), UsbTransferError> {
        if cancel.is_cancelled() {
            return Err(UsbTransferError::Cancelled);
        }
        debug!(
            interface,
            alt_setting, "executing native nusb set_alt_setting"
        );
        // nusb requires no open endpoints on the interface while changing alternate settings.
        self.drop_endpoints_for_interface(interface, &cancel)
            .await?;
        let iface = self.ensure_interface(interface, &cancel).await?;
        let timeout = self.control_timeout;
        let res = await_cancellable_with_timeout(
            async {
                iface
                    .set_alt_setting(alt_setting)
                    .await
                    .map_err(map_nusb_error)
            },
            timeout,
            &cancel,
        )
        .await;
        match res {
            Ok(()) => {
                self.refresh_interface_endpoints(&iface);
                Ok(())
            }
            Err(UsbTransferError::Timeout) => {
                warn!(
                    interface,
                    alt_setting,
                    timeout_ms = timeout.as_millis() as u64,
                    "native nusb set_alt_setting timed out"
                );
                Err(UsbTransferError::Timeout)
            }
            Err(err) => Err(err),
        }
    }

    async fn clear_halt(
        &self,
        ep_addr: u8,
        cancel: CancellationToken,
    ) -> Result<(), UsbTransferError> {
        if cancel.is_cancelled() {
            return Err(UsbTransferError::Cancelled);
        }
        debug!(
            ep_addr = format_args!("0x{ep_addr:02x}"),
            "executing native nusb clear_halt"
        );
        // EP0 automatically clears STALL on the next SETUP packet per USB 2.0 spec.
        if (ep_addr & 0x0f) == 0 {
            return Ok(());
        }
        let ep_lock = self.ensure_endpoint(ep_addr, &cancel).await?;
        let mut ep_guard = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(UsbTransferError::Cancelled),
            g = ep_lock.lock() => g,
        };
        let timeout = self.control_timeout;
        let res = match &mut *ep_guard {
            OpenEndpoint::BulkIn(p) => {
                drain_stale_pending(&mut p.ep, Some(&mut p.buf_pool), Some(&cancel)).await?;
                await_cancellable_with_timeout(
                    async { p.ep.clear_halt().await.map_err(map_nusb_error) },
                    timeout,
                    &cancel,
                )
                .await
            }
            OpenEndpoint::BulkOut(ep) => {
                drain_stale_pending(ep, None, Some(&cancel)).await?;
                await_cancellable_with_timeout(
                    async { ep.clear_halt().await.map_err(map_nusb_error) },
                    timeout,
                    &cancel,
                )
                .await
            }
            OpenEndpoint::InterruptIn(p) => {
                drain_stale_pending(&mut p.ep, Some(&mut p.buf_pool), Some(&cancel)).await?;
                await_cancellable_with_timeout(
                    async { p.ep.clear_halt().await.map_err(map_nusb_error) },
                    timeout,
                    &cancel,
                )
                .await
            }
            OpenEndpoint::InterruptOut(ep) => {
                drain_stale_pending(ep, None, Some(&cancel)).await?;
                await_cancellable_with_timeout(
                    async { ep.clear_halt().await.map_err(map_nusb_error) },
                    timeout,
                    &cancel,
                )
                .await
            }
        };
        if matches!(res, Err(UsbTransferError::Timeout)) {
            warn!(
                ep_addr = format_args!("0x{ep_addr:02x}"),
                timeout_ms = timeout.as_millis() as u64,
                "native nusb clear_halt timed out"
            );
        }
        res
    }

    async fn reset(&self) -> Result<(), UsbTransferError> {
        debug!("executing native nusb device reset");
        {
            let mut eps = self.endpoints.write().await;
            eps.clear();
        }
        self.interfaces.clear_for_reconfigure(None).await?;
        match tokio::time::timeout(self.control_timeout, self.device.reset().into_future()).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(map_nusb_error(err)),
            Err(_) => {
                warn!(
                    timeout_ms = self.control_timeout.as_millis() as u64,
                    "native nusb device reset timed out"
                );
                Err(UsbTransferError::Timeout)
            }
        }
    }
}

/// Cancel and drain any leftover pending transfers on `ep` before submitting a new URB or clearing
/// halt, ensuring a previously timed-out cancellation can never desynchronize `next_complete()`
/// off-by-one.
async fn drain_stale_pending<
    EpType: nusb::transfer::BulkOrInterrupt,
    Dir: nusb::transfer::EndpointDirection,
>(
    ep: &mut nusb::Endpoint<EpType, Dir>,
    mut pool: Option<&mut Option<Buffer>>,
    cancel: Option<&CancellationToken>,
) -> Result<(), UsbTransferError> {
    if ep.pending() == 0 {
        return Ok(());
    }
    warn!(
        ep = format_args!("0x{:02x}", ep.endpoint_address()),
        pending = ep.pending(),
        "draining stale pending transfers before reusing endpoint"
    );
    ep.cancel_all();
    let deadline = tokio::time::Instant::now() + CANCEL_DRAIN_TIMEOUT;
    while ep.pending() > 0 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            warn!(
                ep = format_args!("0x{:02x}", ep.endpoint_address()),
                pending = ep.pending(),
                "endpoint still has wedged pending transfer after drain timeout"
            );
            return Err(UsbTransferError::Timeout);
        }
        let comp = match cancel {
            Some(token) => tokio::select! {
                biased;
                _ = token.cancelled() => return Err(UsbTransferError::Cancelled),
                res = tokio::time::timeout(remaining, ep.next_complete()) => match res {
                    Ok(c) => c,
                    Err(_) => {
                        warn!(
                            ep = format_args!("0x{:02x}", ep.endpoint_address()),
                            pending = ep.pending(),
                            "timed out draining stale pending transfer on endpoint"
                        );
                        return Err(UsbTransferError::Timeout);
                    }
                },
            },
            None => match tokio::time::timeout(remaining, ep.next_complete()).await {
                Ok(c) => c,
                Err(_) => {
                    warn!(
                        ep = format_args!("0x{:02x}", ep.endpoint_address()),
                        pending = ep.pending(),
                        "timed out draining stale pending transfer on endpoint"
                    );
                    return Err(UsbTransferError::Timeout);
                }
            },
        };
        if let Some(ref mut p) = pool {
            if comp.buffer.capacity() <= MAX_POOLED_BUFFER_CAP {
                **p = Some(comp.buffer);
            }
        }
    }
    Ok(())
}

/// Best-effort cancel and bounded drain immediately after an active URB's `CancellationToken` fires.
async fn cancel_and_drain<
    EpType: nusb::transfer::BulkOrInterrupt,
    Dir: nusb::transfer::EndpointDirection,
>(
    ep: &mut nusb::Endpoint<EpType, Dir>,
    mut pool: Option<&mut Option<Buffer>>,
) {
    ep.cancel_all();
    let deadline = tokio::time::Instant::now() + CANCEL_DRAIN_TIMEOUT;
    while ep.pending() > 0 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            warn!(
                ep = format_args!("0x{:02x}", ep.endpoint_address()),
                pending = ep.pending(),
                "timed out draining cancelled transfer"
            );
            break;
        }
        match tokio::time::timeout(remaining, ep.next_complete()).await {
            Ok(drained) => {
                if let Some(ref mut p) = pool {
                    if drained.buffer.capacity() <= MAX_POOLED_BUFFER_CAP {
                        **p = Some(drained.buffer);
                    }
                }
            }
            Err(_) => {
                warn!(
                    ep = format_args!("0x{:02x}", ep.endpoint_address()),
                    pending = ep.pending(),
                    "timed out draining cancelled transfer"
                );
                break;
            }
        }
    }
}

async fn submit_and_await_in<EpType: nusb::transfer::BulkOrInterrupt>(
    ep: &mut nusb::Endpoint<EpType, In>,
    pool: &mut Option<Buffer>,
    requested_len: usize,
    cancel: CancellationToken,
) -> Result<Bytes, UsbTransferError> {
    drain_stale_pending(ep, Some(pool), Some(&cancel)).await?;

    let mps = ep.max_packet_size().max(1);
    let aligned_len = align_in_length(requested_len, mps);

    let buf = match pool.take() {
        Some(mut b) if b.capacity() >= aligned_len => {
            b.clear();
            b.set_requested_len(aligned_len);
            b
        }
        _ => ep.allocate(aligned_len),
    };

    ep.submit(buf);

    let completion = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            cancel_and_drain(ep, Some(pool)).await;
            return Err(UsbTransferError::Cancelled);
        }
        comp = ep.next_complete() => comp,
    };

    let status = completion.status;
    let actual_len = completion.actual_len;
    let buf = completion.buffer;

    if let Err(err) = status {
        if buf.capacity() <= MAX_POOLED_BUFFER_CAP {
            *pool = Some(buf);
        }
        return Err(map_transfer_error(err));
    }

    if actual_len > requested_len {
        if buf.capacity() <= MAX_POOLED_BUFFER_CAP {
            *pool = Some(buf);
        }
        return Err(UsbTransferError::Overflow);
    }

    let bytes = if buf.capacity() <= MAX_POOLED_BUFFER_CAP {
        let out = Bytes::copy_from_slice(&buf[..actual_len]);
        *pool = Some(buf);
        out
    } else {
        let mut vec = buf.into_vec();
        vec.truncate(actual_len);
        Bytes::from(vec)
    };

    Ok(bytes)
}

async fn submit_and_await_out<EpType: nusb::transfer::BulkOrInterrupt>(
    ep: &mut nusb::Endpoint<EpType, Out>,
    data: Bytes,
    zero_packet: bool,
    cancel: CancellationToken,
) -> Result<usize, UsbTransferError> {
    drain_stale_pending(ep, None, Some(&cancel)).await?;

    let payload_len = data.len();
    let mps = ep.max_packet_size();
    let need_zlp = should_send_zlp(payload_len, mps, zero_packet);

    ep.submit(Buffer::from(data.to_vec()));

    let completion = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            cancel_and_drain(ep, None).await;
            return Err(UsbTransferError::Cancelled);
        }
        comp = ep.next_complete() => comp,
    };

    completion.status.map_err(map_transfer_error)?;
    let actual_len = completion.actual_len;

    if need_zlp && actual_len == payload_len {
        trace!(
            ep = format_args!("0x{:02x}", ep.endpoint_address()),
            payload_len,
            mps,
            "transmitting trailing ZLP for URB_ZERO_PACKET"
        );
        ep.submit(Buffer::from(Vec::<u8>::new()));
        let zlp_comp = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                cancel_and_drain(ep, None).await;
                return Err(UsbTransferError::Cancelled);
            }
            comp = ep.next_complete() => comp,
        };
        zlp_comp.status.map_err(map_transfer_error)?;
    }

    Ok(actual_len)
}

fn build_topology_cache(
    device: &nusb::Device,
    path: &str,
    busid: &str,
    busnum: u32,
    devnum: u32,
) -> DeviceTopologyCache {
    let desc = device.device_descriptor();
    let active_cfg = device
        .active_configuration()
        .ok()
        .or_else(|| device.configurations().next());

    let mut interfaces = Vec::new();
    let mut endpoints = HashMap::new();
    let mut config_value = 0u8;

    if let Some(cfg) = active_cfg {
        config_value = cfg.configuration_value();
        for intf_group in cfg.interfaces() {
            let alt0 = intf_group.first_alt_setting();
            interfaces.push(UsbIpInterface::new(
                alt0.class(),
                alt0.subclass(),
                alt0.protocol(),
            ));
            let iface_num = alt0.interface_number();
            for ep in alt0.endpoints() {
                endpoints.insert(
                    ep.address(),
                    EndpointMeta {
                        interface_number: iface_num,
                        kind: map_transfer_type(ep.transfer_type()),
                        max_packet_size: ep.max_packet_size(),
                    },
                );
            }
        }
    }

    let mut usbip_device = UsbIpDevice {
        busnum,
        devnum,
        speed: map_nusb_speed(device.speed()).as_raw(),
        id_vendor: desc.vendor_id(),
        id_product: desc.product_id(),
        bcd_device: desc.device_version(),
        b_device_class: desc.class(),
        b_device_sub_class: desc.subclass(),
        b_device_protocol: desc.protocol(),
        b_configuration_value: config_value,
        b_num_configurations: desc.num_configurations(),
        b_num_interfaces: u8::try_from(interfaces.len()).unwrap_or(u8::MAX),
        ..Default::default()
    };
    usbip_device.set_path(path);
    usbip_device.set_busid(busid);

    DeviceTopologyCache {
        usbip_device,
        interfaces,
        endpoints,
    }
}

fn synthesize_device_identity(info: &nusb::DeviceInfo) -> (u32, u32, String, String) {
    synthesize_device_identity_from_parts(info.bus_id(), info.port_chain(), info.device_address())
}

fn synthesize_device_identity_from_parts(
    raw_bus_id: &str,
    port_chain: &[u8],
    device_address: u8,
) -> (u32, u32, String, String) {
    let norm_bus = tailcable_proto::normalize_bus_id(raw_bus_id);
    let busnum = norm_bus
        .parse::<u32>()
        .or_else(|_| u32::from_str_radix(&norm_bus, 16))
        .unwrap_or(1);
    let devnum = u32::from(device_address);
    let chain = port_chain
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(".");
    let busid = if chain.is_empty() {
        format!("{norm_bus}-{devnum}")
    } else {
        format!("{norm_bus}-{chain}")
    };
    let path = format!("/tailcable/usb/{norm_bus}/{busid}");
    (busnum, devnum, busid, path)
}

fn map_nusb_speed(speed: Option<nusb::Speed>) -> UsbIpSpeed {
    match speed {
        Some(nusb::Speed::Low) => UsbIpSpeed::Low,
        Some(nusb::Speed::Full) => UsbIpSpeed::Full,
        Some(nusb::Speed::High) => UsbIpSpeed::High,
        Some(nusb::Speed::Super) => UsbIpSpeed::Super,
        Some(nusb::Speed::SuperPlus) => UsbIpSpeed::SuperPlus,
        _ => UsbIpSpeed::Unknown,
    }
}

fn map_transfer_type(t: TransferType) -> EndpointKind {
    match t {
        TransferType::Control => EndpointKind::Control,
        TransferType::Isochronous => EndpointKind::Isochronous,
        TransferType::Bulk => EndpointKind::Bulk,
        TransferType::Interrupt => EndpointKind::Interrupt,
    }
}

fn map_control_transfer_error(err: TransferError, cancel: &CancellationToken) -> UsbTransferError {
    match err {
        // `nusb` maps OS control timeouts (e.g. macOS kIOUSBTransactionTimeout, Linux ETIMEDOUT,
        // Windows ERROR_SEM_TIMEOUT) to `TransferError::Cancelled`. When the URB was not unlinked
        // via `cancel`, report `-ETIMEDOUT` (`-110`) instead of `-ECONNRESET` (`-104`).
        TransferError::Cancelled if !cancel.is_cancelled() => UsbTransferError::Timeout,
        other => map_transfer_error(other),
    }
}

fn map_transfer_error(err: TransferError) -> UsbTransferError {
    match err {
        TransferError::Cancelled => UsbTransferError::Cancelled,
        TransferError::Stall => UsbTransferError::Stall,
        TransferError::Disconnected => UsbTransferError::Disconnected,
        TransferError::Fault => UsbTransferError::Fault("USB hardware/protocol fault".into()),
        TransferError::InvalidArgument => {
            UsbTransferError::InvalidArgument("invalid USB transfer argument".into())
        }
        TransferError::Unknown(code) => {
            UsbTransferError::Fault(format!("OS USB transfer error code 0x{code:08x}"))
        }
    }
}

fn map_nusb_error(err: nusb::Error) -> UsbTransferError {
    match err.kind() {
        nusb::ErrorKind::Disconnected => UsbTransferError::Disconnected,
        nusb::ErrorKind::NotFound => UsbTransferError::InvalidArgument(err.to_string()),
        nusb::ErrorKind::Unsupported => UsbTransferError::Unsupported(err.to_string()),
        nusb::ErrorKind::Busy | nusb::ErrorKind::PermissionDenied | nusb::ErrorKind::Other => {
            UsbTransferError::Fault(err.to_string())
        }
        _ => UsbTransferError::Fault(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tailcable_usbip_proto::urb_status;
    use tokio::sync::Notify;

    #[derive(Debug, Clone)]
    struct FakeClaimError {
        kind: nusb::ErrorKind,
        msg: &'static str,
    }

    impl fmt::Display for FakeClaimError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.msg)
        }
    }

    impl ClaimError for FakeClaimError {
        fn kind(&self) -> nusb::ErrorKind {
            self.kind
        }

        fn into_transfer_error(self) -> UsbTransferError {
            match self.kind {
                nusb::ErrorKind::Disconnected => UsbTransferError::Disconnected,
                nusb::ErrorKind::NotFound => UsbTransferError::InvalidArgument(self.msg.into()),
                nusb::ErrorKind::Unsupported => UsbTransferError::Unsupported(self.msg.into()),
                _ => UsbTransferError::Fault(self.msg.into()),
            }
        }
    }

    #[test]
    fn test_idempotent_set_configuration_policy() {
        // Windows/macOS: matching active configuration is an idempotent no-op.
        assert!(is_idempotent_active_configuration(Some(1), 1, true));
        assert!(is_idempotent_active_configuration(Some(2), 2, true));
        // Switching to a different configuration or configuring an unconfigured device runs natively.
        assert!(!is_idempotent_active_configuration(Some(1), 2, true));
        assert!(!is_idempotent_active_configuration(Some(1), 0, true));
        assert!(!is_idempotent_active_configuration(None, 1, true));
        // Linux: always issues real set_configuration.
        assert!(!is_idempotent_active_configuration(Some(1), 1, false));
        // Verify compile-time platform flag matches requirement on macOS/Windows.
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        const {
            assert!(IDEMPOTENT_SET_CONFIGURATION);
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        const {
            assert!(!IDEMPOTENT_SET_CONFIGURATION);
        }
    }

    #[test]
    fn test_retry_claim_policy_matrix() {
        // macOS / Windows: never retry because detach_and_claim == claim.
        assert!(!should_retry_claim_after_detach_error(
            nusb::ErrorKind::Busy,
            false
        ));
        assert!(!should_retry_claim_after_detach_error(
            nusb::ErrorKind::PermissionDenied,
            false
        ));
        assert!(!should_retry_claim_after_detach_error(
            nusb::ErrorKind::Other,
            false
        ));

        // Linux: never retry Busy, Disconnected, or NotFound; retry PermissionDenied/Other.
        assert!(!should_retry_claim_after_detach_error(
            nusb::ErrorKind::Busy,
            true
        ));
        assert!(!should_retry_claim_after_detach_error(
            nusb::ErrorKind::Disconnected,
            true
        ));
        assert!(!should_retry_claim_after_detach_error(
            nusb::ErrorKind::NotFound,
            true
        ));
        assert!(should_retry_claim_after_detach_error(
            nusb::ErrorKind::PermissionDenied,
            true
        ));
        assert!(should_retry_claim_after_detach_error(
            nusb::ErrorKind::Other,
            true
        ));
    }

    #[tokio::test]
    async fn test_claim_busy_does_not_retry_on_macos_windows_or_linux() {
        for is_linux in [false, true] {
            let detach_calls = Arc::new(AtomicUsize::new(0));
            let claim_calls = Arc::new(AtomicUsize::new(0));
            let cancel = CancellationToken::new();

            let d = Arc::clone(&detach_calls);
            let c = Arc::clone(&claim_calls);
            let res: Result<u8, UsbTransferError> = claim_with_policy(
                0,
                ClaimOptions {
                    timeout: Duration::from_secs(1),
                    cancel: &cancel,
                    is_linux,
                },
                || async move {
                    d.fetch_add(1, Ordering::SeqCst);
                    Err(FakeClaimError {
                        kind: nusb::ErrorKind::Busy,
                        msg: "kIOReturnExclusiveAccess",
                    })
                },
                || async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(0u8)
                },
            )
            .await;

            assert!(matches!(res, Err(UsbTransferError::Fault(_))));
            assert_eq!(detach_calls.load(Ordering::SeqCst), 1);
            assert_eq!(
                claim_calls.load(Ordering::SeqCst),
                0,
                "Busy must never trigger a duplicate claim_interface retry (is_linux={is_linux})"
            );
        }
    }

    #[tokio::test]
    async fn test_claim_linux_retries_non_terminal_error_and_succeeds() {
        let detach_calls = Arc::new(AtomicUsize::new(0));
        let claim_calls = Arc::new(AtomicUsize::new(0));
        let cancel = CancellationToken::new();

        let d = Arc::clone(&detach_calls);
        let c = Arc::clone(&claim_calls);
        let res: Result<u8, UsbTransferError> = claim_with_policy(
            1,
            ClaimOptions {
                timeout: Duration::from_secs(1),
                cancel: &cancel,
                is_linux: true,
            },
            || async move {
                d.fetch_add(1, Ordering::SeqCst);
                Err(FakeClaimError {
                    kind: nusb::ErrorKind::PermissionDenied,
                    msg: "detach ioctl denied",
                })
            },
            || async move {
                c.fetch_add(1, Ordering::SeqCst);
                Ok(1u8)
            },
        )
        .await;

        assert_eq!(res, Ok(1));
        assert_eq!(detach_calls.load(Ordering::SeqCst), 1);
        assert_eq!(claim_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn test_interface_cache_claim_does_not_hold_global_lock_and_respects_cancel_and_generation(
    ) {
        let cache = Arc::new(InterfaceCache::<u8>::new());
        let claim0_started = Arc::new(Notify::new());
        let release_claim0 = Arc::new(Notify::new());

        // Start a stalled claim on interface 0.
        let cache_bg = Arc::clone(&cache);
        let started_bg = Arc::clone(&claim0_started);
        let release_bg = Arc::clone(&release_claim0);
        let cancel0 = CancellationToken::new();
        let cancel0_bg = cancel0.clone();

        let claim0_task = tokio::spawn(async move {
            cache_bg
                .ensure_claimed(
                    0,
                    ClaimOptions {
                        timeout: Duration::from_secs(5),
                        cancel: &cancel0_bg,
                        is_linux: false,
                    },
                    || async move {
                        started_bg.notify_one();
                        release_bg.notified().await;
                        Ok::<u8, FakeClaimError>(0)
                    },
                    || async { unreachable!("should not retry") },
                    |_| {},
                )
                .await
        });

        claim0_started.notified().await;

        // While interface 0 is blocked inside OS claim_interface:
        // 1. Claiming interface 1 succeeds immediately (global lock NOT held).
        let cancel1 = CancellationToken::new();
        let claimed1 = tokio::time::timeout(
            Duration::from_millis(200),
            cache.ensure_claimed(
                1,
                ClaimOptions {
                    timeout: Duration::from_secs(1),
                    cancel: &cancel1,
                    is_linux: false,
                },
                || async { Ok::<u8, FakeClaimError>(1) },
                || async { unreachable!("should not retry") },
                |_| {},
            ),
        )
        .await
        .expect("claiming interface 1 must not block on interface 0")
        .unwrap();
        assert_eq!(claimed1, 1);

        // 2. Reading cached interfaces succeeds immediately.
        assert_eq!(
            tokio::time::timeout(Duration::from_millis(200), cache.get(1))
                .await
                .expect("interfaces.read() must not block on stalled claim"),
            Some(1)
        );

        // 3. Clearing for reconfigure (e.g. SET_CONFIGURATION) succeeds immediately and bumps
        //    config_generation so when claim0 finishes later it does NOT insert a stale handle.
        tokio::time::timeout(
            Duration::from_millis(200),
            cache.clear_for_reconfigure(None),
        )
        .await
        .expect("clear_for_reconfigure must not block on stalled claim")
        .unwrap();

        // Release claim0: stale handle must be dropped and rejected with Cancelled.
        release_claim0.notify_one();
        let res0 = claim0_task.await.unwrap();
        assert_eq!(res0, Err(UsbTransferError::Cancelled));
        assert_eq!(cache.get(0).await, None);

        // 4. Cancelling a stalled claim returns Cancelled immediately without waiting for timeout.
        let claim2_started = Arc::new(Notify::new());
        let cache_bg2 = Arc::clone(&cache);
        let started_bg2 = Arc::clone(&claim2_started);
        let cancel2 = CancellationToken::new();
        let cancel2_bg = cancel2.clone();
        let claim2_task = tokio::spawn(async move {
            cache_bg2
                .ensure_claimed(
                    2,
                    ClaimOptions {
                        timeout: Duration::from_secs(10),
                        cancel: &cancel2_bg,
                        is_linux: false,
                    },
                    || async move {
                        started_bg2.notify_one();
                        std::future::pending::<Result<u8, FakeClaimError>>().await
                    },
                    || async { unreachable!() },
                    |_| {},
                )
                .await
        });

        claim2_started.notified().await;
        cancel2.cancel();
        let res2 = tokio::time::timeout(Duration::from_millis(200), claim2_task)
            .await
            .expect("cancelled claim must exit immediately")
            .unwrap();
        assert_eq!(res2, Err(UsbTransferError::Cancelled));

        // 5. Stalled claim without cancel hits bounded timeout (-ETIMEDOUT / -110).
        let cancel3 = CancellationToken::new();
        let res3 = cache
            .ensure_claimed(
                3,
                ClaimOptions {
                    timeout: Duration::from_millis(30),
                    cancel: &cancel3,
                    is_linux: false,
                },
                || async { std::future::pending::<Result<u8, FakeClaimError>>().await },
                || async { unreachable!() },
                |_| {},
            )
            .await;
        assert_eq!(res3, Err(UsbTransferError::Timeout));
        assert_eq!(res3.unwrap_err().to_urb_status(), urb_status::ETIMEDOUT);
    }

    #[tokio::test]
    async fn test_control_safety_timeout_maps_to_etimedout_110() {
        let cancel = CancellationToken::new();

        // Safety timeout = control_timeout + 500ms. Use control_timeout = 10ms -> ~510ms cap.
        let res: Result<Bytes, UsbTransferError> = await_control_with_safety_timeout(
            std::future::pending::<Result<Bytes, UsbTransferError>>(),
            Duration::from_millis(10),
            &cancel,
        )
        .await;
        assert_eq!(res, Err(UsbTransferError::Timeout));
        assert_eq!(res.unwrap_err().to_urb_status(), urb_status::ETIMEDOUT);
        assert_eq!(urb_status::ETIMEDOUT, -110);

        // OS TransferError::Cancelled when URB was NOT unlinked maps to Timeout (-110).
        let uncancelled = CancellationToken::new();
        let err = map_control_transfer_error(TransferError::Cancelled, &uncancelled);
        assert_eq!(err, UsbTransferError::Timeout);
        assert_eq!(err.to_urb_status(), -110);

        // OS TransferError::Cancelled when URB WAS unlinked maps to Cancelled (-104).
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let err = map_control_transfer_error(TransferError::Cancelled, &cancelled);
        assert_eq!(err, UsbTransferError::Cancelled);
        assert_eq!(err.to_urb_status(), urb_status::ECONNRESET);
    }

    #[test]
    fn test_synthesize_device_identity_normalizes_windows_pnp_and_preserves_unix() {
        // Windows PnP bus_id is normalized into 100..=9999, producing a USB/IP-safe busid <= 31B.
        let raw_win = "PCIROOT(0)#PCI(1400)#USBROOT(0)";
        let (busnum, devnum, busid, path) =
            synthesize_device_identity_from_parts(raw_win, &[5, 1], 12);
        let expected_bus = tailcable_proto::normalize_bus_id(raw_win);
        assert!((100..=9999).contains(&busnum));
        assert_eq!(busnum, expected_bus.parse::<u32>().unwrap());
        assert_eq!(devnum, 12);
        assert_eq!(busid, format!("{expected_bus}-5.1"));
        assert!(busid.len() < tailcable_usbip_proto::BUSID_LEN);
        assert!(!busid.contains('#') && !busid.contains('(') && !busid.contains(')'));
        assert_eq!(path, format!("/tailcable/usb/{expected_bus}/{busid}"));

        // Linux & macOS short decimal/hex bus IDs are preserved verbatim.
        let (lin_bus, _, lin_busid, _) = synthesize_device_identity_from_parts("1", &[3], 4);
        assert_eq!(lin_bus, 1);
        assert_eq!(lin_busid, "1-3");

        let (mac_bus, _, mac_busid, _) = synthesize_device_identity_from_parts("01", &[2], 7);
        assert_eq!(mac_bus, 1);
        assert_eq!(mac_busid, "01-2");

        let (hex_bus, _, hex_busid, _) = synthesize_device_identity_from_parts("1a", &[2, 4], 9);
        assert_eq!(hex_bus, 0x1a);
        assert_eq!(hex_busid, "1a-2.4");
    }
}
