//! Mock Android flashing device backend for automated unit and end-to-end testing.
//!
//! Simulates a smartphone starting in **ADB mode (`18d1:4ee7`)** on a USB 3.0 port (`"2-3"`):
//! - Full EP0 `GET_DESCRIPTOR` support (Device, Configuration, String, and USB 3.0 BOS descriptors)
//! - Tracks `SET_CONFIGURATION`, `SET_INTERFACE`, and `CLEAR_FEATURE(ENDPOINT_HALT)` state
//! - Bulk OUT (`0x01`) / Bulk IN (`0x81`) echo with exact 512-byte ZLP boundary tracking
//! - Cancellable blocking Bulk IN reads for deterministic `USBIP_CMD_UNLINK` testing
//! - Simulated disconnect + re-enumeration into **Fastboot mode (`18d1:4ee0`)** on a USB 2.0
//!   companion port (`"1-3"`) when `"reboot:bootloader"` is sent over Bulk OUT

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use tailcable_usbip_proto::{
    SetupPacket, UrbTransferFlags, UsbIpDevice, UsbIpDirection, UsbIpInterface, UsbIpSpeed,
};
use tokio::sync::{broadcast, Notify};
use tokio_util::sync::CancellationToken;

use crate::backend::{should_send_zlp, EndpointKind, UsbDeviceBackend, UsbTransferError};
use crate::server::DeviceRegistry;

/// Google / Android Vendor ID.
pub const MOCK_ANDROID_VID: u16 = 0x18d1;
/// Android ADB Product ID.
pub const MOCK_ADB_PID: u16 = 0x4ee7;
/// Android Fastboot Product ID.
pub const MOCK_FASTBOOT_PID: u16 = 0x4ee0;

/// Bulk OUT endpoint address.
pub const MOCK_EP_BULK_OUT: u8 = 0x01;
/// Bulk IN endpoint address.
pub const MOCK_EP_BULK_IN: u8 = 0x81;
/// Interrupt IN endpoint address.
pub const MOCK_EP_INT_IN: u8 = 0x82;
/// Bulk endpoint `wMaxPacketSize` (USB 2.0 High Speed / standard 512B boundary).
pub const MOCK_BULK_MAX_PACKET_SIZE: usize = 512;
/// Interrupt endpoint `wMaxPacketSize`.
pub const MOCK_INT_MAX_PACKET_SIZE: usize = 64;

/// Current mode of the simulated phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockPhoneMode {
    /// Initial ADB mode (`18d1:4ee7`, USB 3.0 SuperSpeed).
    Adb,
    /// Disconnected mid-reboot while switching modes.
    Disconnected,
    /// Bootloader Fastboot mode (`18d1:4ee0`, USB 2.0 HighSpeed companion port).
    Fastboot,
}

/// Record of a Bulk OUT transfer observed by [`MockFlashDeviceBackend`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkOutRecord {
    pub ep_addr: u8,
    pub payload: Bytes,
    pub zero_packet_flag: bool,
    pub zlp_sent: bool,
}

/// Event emitted when the mock phone disconnects and re-enumerates into Fastboot mode.
#[derive(Clone)]
pub enum ReenumerationEvent {
    /// Old ADB device disconnected after receiving `"reboot:bootloader"`.
    Disconnected {
        old_busid: String,
        old_vid: u16,
        old_pid: u16,
    },
    /// New Fastboot device enumerated on the companion USB 2.0 port.
    Reenumerated {
        new_busid: String,
        new_vid: u16,
        new_pid: u16,
        device: Arc<MockFlashDeviceBackend>,
    },
}

impl std::fmt::Debug for ReenumerationEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disconnected {
                old_busid,
                old_vid,
                old_pid,
            } => f
                .debug_struct("Disconnected")
                .field("old_busid", old_busid)
                .field("old_vid", &format_args!("0x{old_vid:04x}"))
                .field("old_pid", &format_args!("0x{old_pid:04x}"))
                .finish(),
            Self::Reenumerated {
                new_busid,
                new_vid,
                new_pid,
                ..
            } => f
                .debug_struct("Reenumerated")
                .field("new_busid", new_busid)
                .field("new_vid", &format_args!("0x{new_vid:04x}"))
                .field("new_pid", &format_args!("0x{new_pid:04x}"))
                .finish(),
        }
    }
}

/// Configuration for [`MockFlashDeviceBackend`].
#[derive(Debug, Clone)]
pub struct MockFlashConfig {
    /// Bus ID while in ADB mode (defaults to USB 3.0 `"2-3"`).
    pub adb_busid: String,
    /// Bus number in ADB mode.
    pub adb_busnum: u32,
    /// Device number in ADB mode.
    pub adb_devnum: u32,
    /// Bus ID after re-enumerating into Fastboot mode (defaults to USB 2.0 companion `"1-3"`).
    pub fastboot_busid: String,
    /// Bus number in Fastboot mode.
    pub fastboot_busnum: u32,
    /// Device number in Fastboot mode.
    pub fastboot_devnum: u32,
    /// Delay between disconnect and Fastboot re-enumeration.
    pub reenumeration_delay: Duration,
    /// Serial string reported in USB string descriptor index 3.
    pub serial: String,
}

impl Default for MockFlashConfig {
    fn default() -> Self {
        Self {
            adb_busid: "2-3".to_string(),
            adb_busnum: 2,
            adb_devnum: 5,
            fastboot_busid: "1-3".to_string(),
            fastboot_busnum: 1,
            fastboot_devnum: 8,
            reenumeration_delay: Duration::from_millis(30),
            serial: "TC-MOCK-PIXEL-01".to_string(),
        }
    }
}

type ReenumCallback = Arc<dyn Fn(ReenumerationEvent) + Send + Sync>;

struct MockInnerState {
    mode: MockPhoneMode,
    active_configuration: u8,
    alt_settings: HashMap<u8, u8>,
    cleared_halts: Vec<u8>,
    bulk_out_records: Vec<BulkOutRecord>,
    bulk_in_queue: VecDeque<Bytes>,
    int_in_queue: VecDeque<Bytes>,
    vendor_control_store: Vec<u8>,
    callback: Option<ReenumCallback>,
    registry: Option<Arc<DeviceRegistry>>,
}

/// Virtual USB device simulating an Android phone (ADB -> Fastboot re-enumeration, ZLP, unlink).
pub struct MockFlashDeviceBackend {
    config: MockFlashConfig,
    busid: String,
    busnum: u32,
    devnum: u32,
    initial_mode: MockPhoneMode,
    disconnected: AtomicBool,
    zlp_sent_count: AtomicUsize,
    cancelled_urb_count: AtomicUsize,
    reset_count: AtomicUsize,
    state: StdMutex<MockInnerState>,
    bulk_in_notify: Notify,
    int_in_notify: Notify,
    events_tx: broadcast::Sender<ReenumerationEvent>,
}

impl MockFlashDeviceBackend {
    /// Create a new mock phone starting in ADB mode (`18d1:4ee7`) with default configuration.
    pub fn new_adb() -> Arc<Self> {
        Self::with_config(MockFlashConfig::default(), MockPhoneMode::Adb)
    }

    /// Create a new mock phone starting in Fastboot mode (`18d1:4ee0`) with default configuration.
    pub fn new_fastboot() -> Arc<Self> {
        Self::with_config(MockFlashConfig::default(), MockPhoneMode::Fastboot)
    }

    /// Create a new mock phone with explicit config and starting mode.
    pub fn with_config(config: MockFlashConfig, start_mode: MockPhoneMode) -> Arc<Self> {
        let (busid, busnum, devnum) = match start_mode {
            MockPhoneMode::Fastboot => (
                config.fastboot_busid.clone(),
                config.fastboot_busnum,
                config.fastboot_devnum,
            ),
            MockPhoneMode::Adb | MockPhoneMode::Disconnected => (
                config.adb_busid.clone(),
                config.adb_busnum,
                config.adb_devnum,
            ),
        };
        let (events_tx, _) = broadcast::channel(16);
        let mut alt_settings = HashMap::new();
        alt_settings.insert(0, 0);

        Arc::new(Self {
            config,
            busid,
            busnum,
            devnum,
            initial_mode: start_mode,
            disconnected: AtomicBool::new(start_mode == MockPhoneMode::Disconnected),
            zlp_sent_count: AtomicUsize::new(0),
            cancelled_urb_count: AtomicUsize::new(0),
            reset_count: AtomicUsize::new(0),
            state: StdMutex::new(MockInnerState {
                mode: start_mode,
                active_configuration: 1,
                alt_settings,
                cleared_halts: Vec::new(),
                bulk_out_records: Vec::new(),
                bulk_in_queue: VecDeque::new(),
                int_in_queue: VecDeque::new(),
                vendor_control_store: Vec::new(),
                callback: None,
                registry: None,
            }),
            bulk_in_notify: Notify::new(),
            int_in_notify: Notify::new(),
            events_tx,
        })
    }

    /// Subscribe to disconnect / Fastboot re-enumeration events.
    pub fn subscribe_reenumeration(&self) -> broadcast::Receiver<ReenumerationEvent> {
        self.events_tx.subscribe()
    }

    /// Register a callback invoked on disconnect and Fastboot re-enumeration.
    pub fn set_reenumeration_callback<F>(&self, cb: F)
    where
        F: Fn(ReenumerationEvent) + Send + Sync + 'static,
    {
        let mut guard = self.state.lock().expect("mock state lock poisoned");
        guard.callback = Some(Arc::new(cb));
    }

    /// Attach a [`DeviceRegistry`] so ADB disconnect unregisters the old busid and Fastboot
    /// re-enumeration automatically registers the new Fastboot backend under its companion busid.
    pub fn attach_registry(&self, registry: Arc<DeviceRegistry>) {
        let mut guard = self.state.lock().expect("mock state lock poisoned");
        guard.registry = Some(registry);
    }

    /// Push bytes into the Bulk IN (`0x81`) queue, waking any waiting Bulk IN URB.
    pub fn push_bulk_in(&self, data: impl Into<Bytes>) {
        {
            let mut guard = self.state.lock().expect("mock state lock poisoned");
            guard.bulk_in_queue.push_back(data.into());
        }
        self.bulk_in_notify.notify_one();
    }

    /// Push bytes into the Interrupt IN (`0x82`) queue, waking any waiting Interrupt IN URB.
    pub fn push_interrupt_in(&self, data: impl Into<Bytes>) {
        {
            let mut guard = self.state.lock().expect("mock state lock poisoned");
            guard.int_in_queue.push_back(data.into());
        }
        self.int_in_notify.notify_one();
    }

    /// Return current simulated phone mode.
    pub fn mode(&self) -> MockPhoneMode {
        self.state.lock().expect("mock state lock poisoned").mode
    }

    /// Number of trailing ZLPs observed on Bulk OUT transfers.
    pub fn zlp_sent_count(&self) -> usize {
        self.zlp_sent_count.load(Ordering::SeqCst)
    }

    /// Number of URBs cancelled via `CancellationToken` / `USBIP_CMD_UNLINK`.
    pub fn cancelled_urb_count(&self) -> usize {
        self.cancelled_urb_count.load(Ordering::SeqCst)
    }

    /// Number of times `reset()` was invoked.
    pub fn reset_count(&self) -> usize {
        self.reset_count.load(Ordering::SeqCst)
    }

    /// Active USB configuration value set via `SET_CONFIGURATION`.
    pub fn active_configuration(&self) -> u8 {
        self.state
            .lock()
            .expect("mock state lock poisoned")
            .active_configuration
    }

    /// Alternate setting for `interface` set via `SET_INTERFACE`.
    pub fn alt_setting(&self, interface: u8) -> u8 {
        self.state
            .lock()
            .expect("mock state lock poisoned")
            .alt_settings
            .get(&interface)
            .copied()
            .unwrap_or(0)
    }

    /// Endpoints for which `CLEAR_FEATURE(ENDPOINT_HALT)` was executed.
    pub fn cleared_halts(&self) -> Vec<u8> {
        self.state
            .lock()
            .expect("mock state lock poisoned")
            .cleared_halts
            .clone()
    }

    /// All recorded Bulk OUT transfers (including ZLP flag and ZLP boundary status).
    pub fn bulk_out_records(&self) -> Vec<BulkOutRecord> {
        self.state
            .lock()
            .expect("mock state lock poisoned")
            .bulk_out_records
            .clone()
    }

    fn current_vid_pid(&self) -> (u16, u16) {
        match self.initial_mode {
            MockPhoneMode::Fastboot => (MOCK_ANDROID_VID, MOCK_FASTBOOT_PID),
            MockPhoneMode::Adb | MockPhoneMode::Disconnected => (MOCK_ANDROID_VID, MOCK_ADB_PID),
        }
    }

    fn current_speed(&self) -> UsbIpSpeed {
        match self.initial_mode {
            MockPhoneMode::Fastboot => UsbIpSpeed::High,
            MockPhoneMode::Adb | MockPhoneMode::Disconnected => UsbIpSpeed::Super,
        }
    }

    fn current_interface_protocol(&self) -> u8 {
        match self.initial_mode {
            MockPhoneMode::Fastboot => 0x03,                          // Fastboot
            MockPhoneMode::Adb | MockPhoneMode::Disconnected => 0x01, // ADB
        }
    }

    fn build_device_descriptor(&self) -> Vec<u8> {
        let (vid, pid) = self.current_vid_pid();
        let bcd_usb: u16 = match self.initial_mode {
            MockPhoneMode::Fastboot => 0x0200,
            MockPhoneMode::Adb | MockPhoneMode::Disconnected => 0x0310,
        };
        let vid_le = vid.to_le_bytes();
        let pid_le = pid.to_le_bytes();
        let usb_le = bcd_usb.to_le_bytes();
        vec![
            18,        // bLength
            0x01,      // bDescriptorType = DEVICE
            usb_le[0], // bcdUSB lo
            usb_le[1], // bcdUSB hi
            0x00,      // bDeviceClass (defined at interface)
            0x00,      // bDeviceSubClass
            0x00,      // bDeviceProtocol
            64,        // bMaxPacketSize0
            vid_le[0], // idVendor lo
            vid_le[1], // idVendor hi
            pid_le[0], // idProduct lo
            pid_le[1], // idProduct hi
            0x40,      // bcdDevice lo (0x0440)
            0x04,      // bcdDevice hi
            1,         // iManufacturer
            2,         // iProduct
            3,         // iSerialNumber
            1,         // bNumConfigurations
        ]
    }

    fn build_configuration_descriptor(&self) -> Vec<u8> {
        let total_len: u16 = 9 + 9 + 7 + 7 + 7; // Config + Interface + 3 Endpoints = 39 bytes
        let tl = total_len.to_le_bytes();
        let bulk_mps = (MOCK_BULK_MAX_PACKET_SIZE as u16).to_le_bytes();
        let int_mps = (MOCK_INT_MAX_PACKET_SIZE as u16).to_le_bytes();
        let proto = self.current_interface_protocol();
        vec![
            // Configuration descriptor (9 bytes)
            9,
            0x02, // CONFIGURATION
            tl[0],
            tl[1],
            1,    // bNumInterfaces
            1,    // bConfigurationValue
            0,    // iConfiguration
            0x80, // bmAttributes (bus powered)
            250,  // bMaxPower (500 mA)
            // Interface descriptor (9 bytes)
            9,
            0x04, // INTERFACE
            0,    // bInterfaceNumber
            0,    // bAlternateSetting
            3,    // bNumEndpoints
            0xff, // bInterfaceClass (Vendor)
            0x42, // bInterfaceSubClass (ADB/Fastboot)
            proto,
            0, // iInterface
            // Bulk OUT endpoint 0x01 (7 bytes)
            7,
            0x05, // ENDPOINT
            MOCK_EP_BULK_OUT,
            0x02, // Bulk
            bulk_mps[0],
            bulk_mps[1],
            0,
            // Bulk IN endpoint 0x81 (7 bytes)
            7,
            0x05, // ENDPOINT
            MOCK_EP_BULK_IN,
            0x02, // Bulk
            bulk_mps[0],
            bulk_mps[1],
            0,
            // Interrupt IN endpoint 0x82 (7 bytes)
            7,
            0x05, // ENDPOINT
            MOCK_EP_INT_IN,
            0x03, // Interrupt
            int_mps[0],
            int_mps[1],
            4,
        ]
    }

    fn build_string_descriptor(&self, index: u8) -> Option<Vec<u8>> {
        if index == 0 {
            // Supported languages: US English (0x0409)
            return Some(vec![4, 0x03, 0x09, 0x04]);
        }
        let text = match index {
            1 => "Google",
            2 => match self.initial_mode {
                MockPhoneMode::Fastboot => "TailCable Mock Fastboot",
                MockPhoneMode::Adb | MockPhoneMode::Disconnected => "TailCable Mock ADB",
            },
            3 => self.config.serial.as_str(),
            _ => return None,
        };
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let len = 2 + utf16.len() * 2;
        let mut out = Vec::with_capacity(len);
        out.push(len as u8);
        out.push(0x03);
        for code in utf16 {
            out.extend_from_slice(&code.to_le_bytes());
        }
        Some(out)
    }

    fn build_bos_descriptor(&self) -> Vec<u8> {
        // 5-byte BOS header + 7-byte USB 2.0 Extension capability = 12 bytes
        vec![
            5, 0x0f, 12, 0, 1, // BOS header
            7, 0x10, 0x02, 0x02, 0x00, 0x00, 0x00, // USB 2.0 Extension
        ]
    }

    fn trigger_reboot_to_bootloader(&self) {
        if self.disconnected.swap(true, Ordering::SeqCst) {
            return;
        }
        let (callback, registry, old_vid, old_pid) = {
            let mut guard = self.state.lock().expect("mock state lock poisoned");
            guard.mode = MockPhoneMode::Disconnected;
            let (vid, pid) = self.current_vid_pid();
            (guard.callback.clone(), guard.registry.clone(), vid, pid)
        };

        // Wake any blocked readers so they observe Disconnected (-ENODEV).
        self.bulk_in_notify.notify_waiters();
        self.int_in_notify.notify_waiters();

        if let Some(ref reg) = registry {
            reg.unregister(&self.busid);
        }

        let disc_event = ReenumerationEvent::Disconnected {
            old_busid: self.busid.clone(),
            old_vid,
            old_pid,
        };
        let _ = self.events_tx.send(disc_event.clone());
        if let Some(ref cb) = callback {
            cb(disc_event);
        }

        let delay = self.config.reenumeration_delay;
        let next_config = self.config.clone();
        let events_tx = self.events_tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let fastboot_dev =
                MockFlashDeviceBackend::with_config(next_config.clone(), MockPhoneMode::Fastboot);
            if let Some(ref reg) = registry {
                reg.register(fastboot_dev.clone());
            }
            let reenum_event = ReenumerationEvent::Reenumerated {
                new_busid: next_config.fastboot_busid.clone(),
                new_vid: MOCK_ANDROID_VID,
                new_pid: MOCK_FASTBOOT_PID,
                device: fastboot_dev,
            };
            let _ = events_tx.send(reenum_event.clone());
            if let Some(cb) = callback {
                cb(reenum_event);
            }
        });
    }
}

#[async_trait]
impl UsbDeviceBackend for MockFlashDeviceBackend {
    fn usbip_device(&self) -> UsbIpDevice {
        let (vid, pid) = self.current_vid_pid();
        let cfg_val = self.active_configuration();
        let mut dev = UsbIpDevice {
            busnum: self.busnum,
            devnum: self.devnum,
            speed: self.current_speed().as_raw(),
            id_vendor: vid,
            id_product: pid,
            bcd_device: 0x0440,
            b_device_class: 0x00,
            b_device_sub_class: 0x00,
            b_device_protocol: 0x00,
            b_configuration_value: cfg_val,
            b_num_configurations: 1,
            b_num_interfaces: 1,
            ..Default::default()
        };
        dev.set_path(&format!("/mock/usb/{}/{}", self.busnum, self.busid));
        dev.set_busid(&self.busid);
        dev
    }

    fn usbip_interfaces(&self) -> Vec<UsbIpInterface> {
        vec![UsbIpInterface::new(
            0xff,
            0x42,
            self.current_interface_protocol(),
        )]
    }

    fn endpoint_transfer_type(&self, ep_addr: u8) -> Option<EndpointKind> {
        match ep_addr {
            0x00 => Some(EndpointKind::Control),
            MOCK_EP_BULK_OUT | MOCK_EP_BULK_IN => Some(EndpointKind::Bulk),
            MOCK_EP_INT_IN => Some(EndpointKind::Interrupt),
            _ => None,
        }
    }

    fn endpoint_max_packet_size(&self, ep_addr: u8) -> Option<usize> {
        match ep_addr {
            0x00 => Some(64),
            MOCK_EP_BULK_OUT | MOCK_EP_BULK_IN => Some(MOCK_BULK_MAX_PACKET_SIZE),
            MOCK_EP_INT_IN => Some(MOCK_INT_MAX_PACKET_SIZE),
            _ => None,
        }
    }

    async fn control_transfer(
        &self,
        setup: SetupPacket,
        data: Bytes,
        _flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<Bytes, UsbTransferError> {
        if cancel.is_cancelled() {
            self.cancelled_urb_count.fetch_add(1, Ordering::SeqCst);
            return Err(UsbTransferError::Cancelled);
        }
        if self.disconnected.load(Ordering::SeqCst) {
            return Err(UsbTransferError::Disconnected);
        }

        // Standard GET_DESCRIPTOR (bmRequestType=0x80, bRequest=0x06)
        if setup.bm_request_type == 0x80 && setup.b_request == 0x06 {
            let desc_type = (setup.w_value >> 8) as u8;
            let desc_index = (setup.w_value & 0xff) as u8;
            let mut raw = match desc_type {
                0x01 => self.build_device_descriptor(),
                0x02 => self.build_configuration_descriptor(),
                0x03 => self
                    .build_string_descriptor(desc_index)
                    .ok_or(UsbTransferError::Stall)?,
                0x0f => self.build_bos_descriptor(),
                _ => return Err(UsbTransferError::Stall),
            };
            let max_len = setup.w_length as usize;
            if raw.len() > max_len {
                raw.truncate(max_len);
            }
            return Ok(Bytes::from(raw));
        }

        // Standard GET_STATUS (Device/Interface/Endpoint)
        if (setup.bm_request_type & 0x9c) == 0x80 && setup.b_request == 0x00 {
            let max_len = (setup.w_length as usize).min(2);
            return Ok(Bytes::copy_from_slice(&[0u8, 0u8][..max_len]));
        }

        // Standard GET_CONFIGURATION
        if setup.bm_request_type == 0x80 && setup.b_request == 0x08 {
            let cfg = self.active_configuration();
            return Ok(Bytes::copy_from_slice(&[cfg]));
        }

        // Vendor control loopback for testing arbitrary vendor EP0 commands.
        if setup.request_type() == 2 {
            let mut guard = self.state.lock().expect("mock state lock poisoned");
            return match setup.direction() {
                UsbIpDirection::Out => {
                    guard.vendor_control_store = data.to_vec();
                    Ok(Bytes::new())
                }
                UsbIpDirection::In => {
                    let max_len = setup.w_length as usize;
                    let len = guard.vendor_control_store.len().min(max_len);
                    Ok(Bytes::copy_from_slice(&guard.vendor_control_store[..len]))
                }
            };
        }

        Err(UsbTransferError::Stall)
    }

    async fn bulk_in(
        &self,
        ep_addr: u8,
        length: usize,
        _flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<Bytes, UsbTransferError> {
        if ep_addr != MOCK_EP_BULK_IN {
            return Err(UsbTransferError::InvalidArgument(format!(
                "invalid mock Bulk IN endpoint 0x{ep_addr:02x}"
            )));
        }
        loop {
            if self.disconnected.load(Ordering::SeqCst) {
                return Err(UsbTransferError::Disconnected);
            }
            if cancel.is_cancelled() {
                self.cancelled_urb_count.fetch_add(1, Ordering::SeqCst);
                return Err(UsbTransferError::Cancelled);
            }

            // Pin and enable Notify BEFORE checking queue/disconnect to guarantee zero lost wakeups.
            let notified = self.bulk_in_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut guard = self.state.lock().expect("mock state lock poisoned");
                if let Some(mut chunk) = guard.bulk_in_queue.pop_front() {
                    if chunk.len() > length {
                        let rest = chunk.split_off(length);
                        guard.bulk_in_queue.push_front(rest);
                    }
                    return Ok(chunk);
                }
            }
            if self.disconnected.load(Ordering::SeqCst) {
                return Err(UsbTransferError::Disconnected);
            }

            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    self.cancelled_urb_count.fetch_add(1, Ordering::SeqCst);
                    return Err(UsbTransferError::Cancelled);
                }
                _ = &mut notified => {}
            }
        }
    }

    async fn bulk_out(
        &self,
        ep_addr: u8,
        data: Bytes,
        zero_packet: bool,
        _flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<usize, UsbTransferError> {
        if ep_addr != MOCK_EP_BULK_OUT {
            return Err(UsbTransferError::InvalidArgument(format!(
                "invalid mock Bulk OUT endpoint 0x{ep_addr:02x}"
            )));
        }
        if cancel.is_cancelled() {
            self.cancelled_urb_count.fetch_add(1, Ordering::SeqCst);
            return Err(UsbTransferError::Cancelled);
        }
        if self.disconnected.load(Ordering::SeqCst) {
            return Err(UsbTransferError::Disconnected);
        }

        let len = data.len();
        let zlp_sent = should_send_zlp(len, MOCK_BULK_MAX_PACKET_SIZE, zero_packet);
        if zlp_sent {
            self.zlp_sent_count.fetch_add(1, Ordering::SeqCst);
        }

        let text = std::str::from_utf8(&data).ok();
        let should_reboot = self.initial_mode == MockPhoneMode::Adb
            && text.is_some_and(|s| s.contains("reboot:bootloader"));

        {
            let mut guard = self.state.lock().expect("mock state lock poisoned");
            guard.bulk_out_records.push(BulkOutRecord {
                ep_addr,
                payload: data.clone(),
                zero_packet_flag: zero_packet,
                zlp_sent,
            });

            if !should_reboot {
                // In Fastboot mode respond to standard fastboot commands; otherwise echo payload.
                let response = if self.initial_mode == MockPhoneMode::Fastboot {
                    match text {
                        Some("getvar:product") => Bytes::from_static(b"OKAYtailcable-mock"),
                        Some("getvar:version") => Bytes::from_static(b"OKAY0.4"),
                        Some(cmd) if cmd.starts_with("flash:") => Bytes::from_static(b"OKAY"),
                        _ => data,
                    }
                } else {
                    data
                };
                guard.bulk_in_queue.push_back(response);
            }
        }

        if should_reboot {
            self.trigger_reboot_to_bootloader();
        } else {
            self.bulk_in_notify.notify_one();
        }

        Ok(len)
    }

    async fn interrupt_in(
        &self,
        ep_addr: u8,
        length: usize,
        _flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<Bytes, UsbTransferError> {
        if ep_addr != MOCK_EP_INT_IN {
            return Err(UsbTransferError::InvalidArgument(format!(
                "invalid mock Interrupt IN endpoint 0x{ep_addr:02x}"
            )));
        }
        loop {
            if self.disconnected.load(Ordering::SeqCst) {
                return Err(UsbTransferError::Disconnected);
            }
            if cancel.is_cancelled() {
                self.cancelled_urb_count.fetch_add(1, Ordering::SeqCst);
                return Err(UsbTransferError::Cancelled);
            }

            let notified = self.int_in_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut guard = self.state.lock().expect("mock state lock poisoned");
                if let Some(mut chunk) = guard.int_in_queue.pop_front() {
                    if chunk.len() > length {
                        let rest = chunk.split_off(length);
                        guard.int_in_queue.push_front(rest);
                    }
                    return Ok(chunk);
                }
            }
            if self.disconnected.load(Ordering::SeqCst) {
                return Err(UsbTransferError::Disconnected);
            }

            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    self.cancelled_urb_count.fetch_add(1, Ordering::SeqCst);
                    return Err(UsbTransferError::Cancelled);
                }
                _ = &mut notified => {}
            }
        }
    }

    async fn interrupt_out(
        &self,
        ep_addr: u8,
        _data: Bytes,
        _zero_packet: bool,
        _flags: UrbTransferFlags,
        _cancel: CancellationToken,
    ) -> Result<usize, UsbTransferError> {
        Err(UsbTransferError::InvalidArgument(format!(
            "mock device has no Interrupt OUT endpoint 0x{ep_addr:02x}"
        )))
    }

    async fn set_configuration(
        &self,
        configuration: u8,
        cancel: CancellationToken,
    ) -> Result<(), UsbTransferError> {
        if cancel.is_cancelled() {
            self.cancelled_urb_count.fetch_add(1, Ordering::SeqCst);
            return Err(UsbTransferError::Cancelled);
        }
        if self.disconnected.load(Ordering::SeqCst) {
            return Err(UsbTransferError::Disconnected);
        }
        let mut guard = self.state.lock().expect("mock state lock poisoned");
        guard.active_configuration = configuration;
        Ok(())
    }

    async fn set_alt_setting(
        &self,
        interface: u8,
        alt_setting: u8,
        cancel: CancellationToken,
    ) -> Result<(), UsbTransferError> {
        if cancel.is_cancelled() {
            self.cancelled_urb_count.fetch_add(1, Ordering::SeqCst);
            return Err(UsbTransferError::Cancelled);
        }
        if self.disconnected.load(Ordering::SeqCst) {
            return Err(UsbTransferError::Disconnected);
        }
        let mut guard = self.state.lock().expect("mock state lock poisoned");
        guard.alt_settings.insert(interface, alt_setting);
        Ok(())
    }

    async fn clear_halt(
        &self,
        ep_addr: u8,
        cancel: CancellationToken,
    ) -> Result<(), UsbTransferError> {
        if cancel.is_cancelled() {
            self.cancelled_urb_count.fetch_add(1, Ordering::SeqCst);
            return Err(UsbTransferError::Cancelled);
        }
        if self.disconnected.load(Ordering::SeqCst) {
            return Err(UsbTransferError::Disconnected);
        }
        let mut guard = self.state.lock().expect("mock state lock poisoned");
        guard.cleared_halts.push(ep_addr);
        Ok(())
    }

    async fn reset(&self) -> Result<(), UsbTransferError> {
        if self.disconnected.load(Ordering::SeqCst) {
            return Err(UsbTransferError::Disconnected);
        }
        self.reset_count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
