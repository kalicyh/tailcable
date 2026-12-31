use async_trait::async_trait;
use bytes::Bytes;
use tailcable_usbip_proto::{
    urb_status, SetupPacket, UrbTransferFlags, UsbIpDevice, UsbIpInterface,
};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

/// USB endpoint transfer kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EndpointKind {
    Control,
    Isochronous,
    Bulk,
    Interrupt,
}

/// Standard EP0 control request intercepted and routed to native OS/backend operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandardControlAction {
    /// Standard Device `SET_CONFIGURATION (0x09)`.
    SetConfiguration { configuration: u8 },
    /// Standard Interface `SET_INTERFACE (0x0B)`.
    SetAltSetting { interface: u8, alt_setting: u8 },
    /// Standard Endpoint `CLEAR_FEATURE ENDPOINT_HALT (0x01, wValue=0x0000)`.
    ClearHalt { endpoint_addr: u8 },
}

/// Inspect an EP0 SETUP packet and detect standard USB requests that must be routed to
/// OS-native configuration/interface/halt operations rather than raw control transfers.
pub const fn intercept_ep0_standard_request(setup: SetupPacket) -> Option<StandardControlAction> {
    // Standard Device SET_CONFIGURATION: bmRequestType=0x00, bRequest=0x09
    if setup.bm_request_type == 0x00 && setup.b_request == 0x09 {
        return Some(StandardControlAction::SetConfiguration {
            configuration: (setup.w_value & 0x00ff) as u8,
        });
    }
    // Standard Interface SET_INTERFACE: bmRequestType=0x01, bRequest=0x0B
    if setup.bm_request_type == 0x01 && setup.b_request == 0x0b {
        return Some(StandardControlAction::SetAltSetting {
            interface: (setup.w_index & 0x00ff) as u8,
            alt_setting: (setup.w_value & 0x00ff) as u8,
        });
    }
    // Standard Endpoint CLEAR_FEATURE(ENDPOINT_HALT): bmRequestType=0x02, bRequest=0x01, wValue=0x0000
    if setup.bm_request_type == 0x02 && setup.b_request == 0x01 && setup.w_value == 0x0000 {
        return Some(StandardControlAction::ClearHalt {
            endpoint_addr: (setup.w_index & 0x00ff) as u8,
        });
    }
    None
}

/// Determine whether a trailing Zero-Length Packet (ZLP) must be transmitted after an OUT transfer.
///
/// Per USB 2.0/3.0 and Linux `URB_ZERO_PACKET`, a ZLP is required when `zero_packet` is set,
/// the transfer carried at least one byte, and the payload length is an exact multiple of
/// the endpoint's `wMaxPacketSize`.
#[inline]
pub const fn should_send_zlp(
    payload_len: usize,
    max_packet_size: usize,
    zero_packet: bool,
) -> bool {
    zero_packet
        && payload_len > 0
        && max_packet_size > 0
        && payload_len.is_multiple_of(max_packet_size)
}

/// Round an IN transfer length up to a nonzero multiple of `max_packet_size` as required by `nusb`.
#[inline]
pub const fn align_in_length(length: usize, max_packet_size: usize) -> usize {
    if max_packet_size == 0 {
        return length;
    }
    if length == 0 {
        return max_packet_size;
    }
    length.div_ceil(max_packet_size) * max_packet_size
}

/// Errors returned by [`UsbDeviceBackend`] operations.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum UsbTransferError {
    /// Transfer cancelled via `USBIP_CMD_UNLINK` or session teardown.
    #[error("USB transfer cancelled")]
    Cancelled,

    /// Endpoint returned STALL (`-EPIPE`).
    #[error("USB endpoint stalled")]
    Stall,

    /// Device was disconnected (`-ENODEV`).
    #[error("USB device disconnected")]
    Disconnected,

    /// Transfer timed out (`-ETIMEDOUT`).
    #[error("USB transfer timed out")]
    Timeout,

    /// Hardware fault or protocol violation (`-EPROTO`).
    #[error("USB protocol or hardware fault: {0}")]
    Fault(String),

    /// Invalid endpoint, length, or request argument (`-EINVAL`).
    #[error("invalid USB transfer argument: {0}")]
    InvalidArgument(String),

    /// Device sent more bytes than requested (`-EOVERFLOW`).
    #[error("USB transfer overflow / babble")]
    Overflow,

    /// Operation unsupported on this platform or device (`-EPIPE`).
    #[error("unsupported USB operation: {0}")]
    Unsupported(String),
}

impl UsbTransferError {
    /// Convert this error to the standard Linux negative errno carried in `USBIP_RET_SUBMIT.status`.
    pub const fn to_urb_status(&self) -> i32 {
        match self {
            Self::Cancelled => urb_status::ECONNRESET,
            Self::Stall | Self::Unsupported(_) => urb_status::EPIPE,
            Self::Disconnected => urb_status::ENODEV,
            Self::Timeout => urb_status::ETIMEDOUT,
            Self::Fault(_) => urb_status::EPROTO,
            Self::InvalidArgument(_) => urb_status::EINVAL,
            Self::Overflow => urb_status::EOVERFLOW,
        }
    }
}

/// Async abstraction over a physical (`NusbBackend`) or virtual (`MockFlashDeviceBackend`) USB device.
#[async_trait]
pub trait UsbDeviceBackend: Send + Sync {
    /// Return the 312-byte USB/IP device descriptor metadata for `OP_REP_DEVLIST` / `OP_REP_IMPORT`.
    fn usbip_device(&self) -> UsbIpDevice;

    /// Return the interface descriptors for the active configuration (`OP_REP_DEVLIST`).
    fn usbip_interfaces(&self) -> Vec<UsbIpInterface>;

    /// Return the exported USB/IP bus ID string.
    fn busid(&self) -> String {
        self.usbip_device().busid_str()
    }

    /// Return the USB/IP `devid` (`(busnum << 16) | devnum`).
    fn devid(&self) -> u32 {
        self.usbip_device().devid()
    }

    /// Return the transfer kind (Bulk, Interrupt, Control, Isochronous) for an endpoint address
    /// (including direction bit `0x80` for IN).
    fn endpoint_transfer_type(&self, ep_addr: u8) -> Option<EndpointKind>;

    /// Return `wMaxPacketSize` for the given endpoint address, if known.
    fn endpoint_max_packet_size(&self, ep_addr: u8) -> Option<usize>;

    /// Execute an EP0 control transfer (IN or OUT based on `setup.direction()`).
    ///
    /// For IN transfers, returns the received bytes (up to `setup.w_length`).
    /// For OUT transfers, transmits `data` and returns empty `Bytes`.
    async fn control_transfer(
        &self,
        setup: SetupPacket,
        data: Bytes,
        flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<Bytes, UsbTransferError>;

    /// Execute a Bulk IN transfer on `ep_addr` (e.g. `0x81`), reading up to `length` bytes.
    async fn bulk_in(
        &self,
        ep_addr: u8,
        length: usize,
        flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<Bytes, UsbTransferError>;

    /// Execute a Bulk OUT transfer on `ep_addr` (e.g. `0x01`), sending `data`.
    ///
    /// When `zero_packet` is true and `data.len()` is a non-zero multiple of the endpoint's
    /// `wMaxPacketSize`, the backend MUST send an additional Zero-Length Packet (ZLP).
    async fn bulk_out(
        &self,
        ep_addr: u8,
        data: Bytes,
        zero_packet: bool,
        flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<usize, UsbTransferError>;

    /// Execute an Interrupt IN transfer on `ep_addr`, reading up to `length` bytes.
    async fn interrupt_in(
        &self,
        ep_addr: u8,
        length: usize,
        flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<Bytes, UsbTransferError>;

    /// Execute an Interrupt OUT transfer on `ep_addr`, sending `data`.
    async fn interrupt_out(
        &self,
        ep_addr: u8,
        data: Bytes,
        zero_packet: bool,
        flags: UrbTransferFlags,
        cancel: CancellationToken,
    ) -> Result<usize, UsbTransferError>;

    /// Select active USB configuration (`SET_CONFIGURATION`).
    async fn set_configuration(
        &self,
        configuration: u8,
        cancel: CancellationToken,
    ) -> Result<(), UsbTransferError>;

    /// Select interface alternate setting (`SET_INTERFACE`).
    async fn set_alt_setting(
        &self,
        interface: u8,
        alt_setting: u8,
        cancel: CancellationToken,
    ) -> Result<(), UsbTransferError>;

    /// Clear endpoint HALT / STALL condition (`CLEAR_FEATURE ENDPOINT_HALT`).
    async fn clear_halt(
        &self,
        ep_addr: u8,
        cancel: CancellationToken,
    ) -> Result<(), UsbTransferError>;

    /// Reset the USB device.
    async fn reset(&self) -> Result<(), UsbTransferError>;
}
