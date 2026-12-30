use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock as StdRwLock};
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

/// Default timeout for EP0 control transfers.
const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum time to wait when draining a cancelled `nusb` transfer completion.
const CANCEL_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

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
    /// Claimed interfaces indexed by `bInterfaceNumber`.
    interfaces: RwLock<BTreeMap<u8, nusb::Interface>>,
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
            interfaces: RwLock::new(BTreeMap::new()),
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
            interfaces: RwLock::new(BTreeMap::new()),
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

    /// Ensure an interface is claimed (detaching kernel driver on Linux when needed).
    async fn ensure_interface(&self, iface_num: u8) -> Result<nusb::Interface, UsbTransferError> {
        {
            let guard = self.interfaces.read().await;
            if let Some(iface) = guard.get(&iface_num) {
                return Ok(iface.clone());
            }
        }

        let mut guard = self.interfaces.write().await;
        if let Some(iface) = guard.get(&iface_num) {
            return Ok(iface.clone());
        }

        debug!(interface = iface_num, "claiming USB interface via nusb");
        let claimed = match self.device.detach_and_claim_interface(iface_num).await {
            Ok(i) => i,
            Err(err) => {
                debug!(
                    interface = iface_num,
                    error = %err,
                    "detach_and_claim_interface failed, retrying claim_interface"
                );
                self.device
                    .claim_interface(iface_num)
                    .await
                    .map_err(map_nusb_error)?
            }
        };
        self.refresh_interface_endpoints(&claimed);
        guard.insert(iface_num, claimed.clone());
        Ok(claimed)
    }

    /// Ensure an endpoint handle is opened and cached for `ep_addr`.
    async fn ensure_endpoint(
        &self,
        ep_addr: u8,
    ) -> Result<Arc<Mutex<OpenEndpoint>>, UsbTransferError> {
        {
            let guard = self.endpoints.read().await;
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

        let iface = self.ensure_interface(meta.interface_number).await?;

        let mut guard = self.endpoints.write().await;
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

    async fn drop_endpoints_for_interface(&self, iface_num: u8) {
        let ep_addrs: Vec<u8> = {
            let guard = self.cache.read().expect("topology cache lock poisoned");
            guard
                .endpoints
                .iter()
                .filter(|(_, meta)| meta.interface_number == iface_num)
                .map(|(&addr, _)| addr)
                .collect()
        };
        let mut guard = self.endpoints.write().await;
        for addr in ep_addrs {
            guard.remove(&addr);
        }
    }

    #[cfg(target_os = "windows")]
    async fn windows_control_interface(
        &self,
        recipient: Recipient,
        index: u16,
    ) -> Result<nusb::Interface, TransferError> {
        if recipient == Recipient::Interface {
            let iface_num = (index & 0xff) as u8;
            return self
                .ensure_interface(iface_num)
                .await
                .map_err(|_| TransferError::InvalidArgument);
        }

        // Reuse an already-claimed WinUSB interface when available (e.g. ADB on composite interface 1).
        if let Some(iface) = self.interfaces.read().await.values().next().cloned() {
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
            if let Ok(iface) = self.ensure_interface(iface_num).await {
                return Ok(iface);
            }
        }
        Err(TransferError::InvalidArgument)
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
                let maybe_iface = {
                    let guard = self.interfaces.read().await;
                    guard.get(&iface_num).cloned()
                };
                if let Some(iface) = maybe_iface {
                    return iface.control_in(ctrl, timeout).await;
                }
            }
            self.device.control_in(ctrl, timeout).await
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
                        nusb::GetDescriptorError::Transfer(te) => te,
                        nusb::GetDescriptorError::InvalidDescriptor => TransferError::Fault,
                    })?;
                data.truncate(usize::from(ctrl.length));
                return Ok(data);
            }
            let iface = self
                .windows_control_interface(ctrl.recipient, ctrl.index)
                .await?;
            iface.control_in(ctrl, timeout).await
        };

        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(UsbTransferError::Cancelled),
            res = fut => res.map(Bytes::from).map_err(map_transfer_error),
        }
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
                let maybe_iface = {
                    let guard = self.interfaces.read().await;
                    guard.get(&iface_num).cloned()
                };
                if let Some(iface) = maybe_iface {
                    return iface.control_out(ctrl, timeout).await;
                }
            }
            self.device.control_out(ctrl, timeout).await
        };

        #[cfg(target_os = "windows")]
        let fut = async {
            let iface = self
                .windows_control_interface(ctrl.recipient, ctrl.index)
                .await?;
            iface.control_out(ctrl, timeout).await
        };

        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(UsbTransferError::Cancelled),
            res = fut => res.map(|()| Bytes::new()).map_err(map_transfer_error),
        }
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
                    self.set_configuration(configuration).await?;
                    return Ok(Bytes::new());
                }
                StandardControlAction::SetAltSetting {
                    interface,
                    alt_setting,
                } => {
                    self.set_alt_setting(interface, alt_setting).await?;
                    return Ok(Bytes::new());
                }
                StandardControlAction::ClearHalt { endpoint_addr } => {
                    self.clear_halt(endpoint_addr).await?;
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
        let ep_lock = self.ensure_endpoint(ep_addr).await?;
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
        let ep_lock = self.ensure_endpoint(ep_addr).await?;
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
        let ep_lock = self.ensure_endpoint(ep_addr).await?;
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
        let ep_lock = self.ensure_endpoint(ep_addr).await?;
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

    async fn set_configuration(&self, configuration: u8) -> Result<(), UsbTransferError> {
        debug!(configuration, "executing native nusb set_configuration");

        // WinUSB does not support changing configurations via set_configuration(), yet USB/IP
        // clients (vhci_hcd / usbip-win2) always send SET_CONFIGURATION for the already-active
        // configuration during enumeration. Succeed cleanly when it already matches.
        #[cfg(target_os = "windows")]
        if self
            .device
            .active_configuration()
            .ok()
            .map(|c| c.configuration_value())
            == Some(configuration)
        {
            debug!(
                configuration,
                "WinUSB set_configuration is a no-op because requested configuration is already active"
            );
            return Ok(());
        }

        // Drop all open endpoints and claimed interfaces before switching configurations.
        {
            let mut eps = self.endpoints.write().await;
            eps.clear();
        }
        {
            let mut ifaces = self.interfaces.write().await;
            ifaces.clear();
        }
        match self.device.set_configuration(configuration).await {
            Ok(()) => {
                self.refresh_cache();
                Ok(())
            }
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
                self.refresh_cache();
                Ok(())
            }
            Err(err) => Err(map_nusb_error(err)),
        }
    }

    async fn set_alt_setting(
        &self,
        interface: u8,
        alt_setting: u8,
    ) -> Result<(), UsbTransferError> {
        debug!(
            interface,
            alt_setting, "executing native nusb set_alt_setting"
        );
        // nusb requires no open endpoints on the interface while changing alternate settings.
        self.drop_endpoints_for_interface(interface).await;
        let iface = self.ensure_interface(interface).await?;
        iface
            .set_alt_setting(alt_setting)
            .await
            .map_err(map_nusb_error)?;
        self.refresh_interface_endpoints(&iface);
        Ok(())
    }

    async fn clear_halt(&self, ep_addr: u8) -> Result<(), UsbTransferError> {
        debug!(
            ep_addr = format_args!("0x{ep_addr:02x}"),
            "executing native nusb clear_halt"
        );
        // EP0 automatically clears STALL on the next SETUP packet per USB 2.0 spec.
        if (ep_addr & 0x0f) == 0 {
            return Ok(());
        }
        let ep_lock = self.ensure_endpoint(ep_addr).await?;
        let mut ep_guard = ep_lock.lock().await;
        match &mut *ep_guard {
            OpenEndpoint::BulkIn(p) => {
                drain_stale_pending(&mut p.ep, Some(&mut p.buf_pool), None).await?;
                p.ep.clear_halt().await.map_err(map_nusb_error)
            }
            OpenEndpoint::BulkOut(ep) => {
                drain_stale_pending(ep, None, None).await?;
                ep.clear_halt().await.map_err(map_nusb_error)
            }
            OpenEndpoint::InterruptIn(p) => {
                drain_stale_pending(&mut p.ep, Some(&mut p.buf_pool), None).await?;
                p.ep.clear_halt().await.map_err(map_nusb_error)
            }
            OpenEndpoint::InterruptOut(ep) => {
                drain_stale_pending(ep, None, None).await?;
                ep.clear_halt().await.map_err(map_nusb_error)
            }
        }
    }

    async fn reset(&self) -> Result<(), UsbTransferError> {
        debug!("executing native nusb device reset");
        {
            let mut eps = self.endpoints.write().await;
            eps.clear();
        }
        {
            let mut ifaces = self.interfaces.write().await;
            ifaces.clear();
        }
        self.device.reset().await.map_err(map_nusb_error)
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
    let bus_str = info.bus_id();
    let busnum = bus_str.parse::<u32>().unwrap_or_else(|_| {
        // Stable non-zero busnum on macOS/Windows where bus_id may be hex/PCI string.
        let mut hash = 1u32;
        for b in bus_str.as_bytes() {
            hash = hash.wrapping_mul(31).wrapping_add(*b as u32);
        }
        (hash % 254) + 1
    });
    let devnum = u32::from(info.device_address());
    let chain = info
        .port_chain()
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(".");
    let busid = if chain.is_empty() {
        format!("{busnum}-{devnum}")
    } else {
        format!("{busnum}-{chain}")
    };
    let path = format!("/tailcable/usb/{bus_str}/{busid}");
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
