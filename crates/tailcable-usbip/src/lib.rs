//! Pure-Rust async USB/IP v1.1.1 host server engine for TailCable.
//!
//! Translates remote USB/IP management and URB streams into asynchronous USB I/O against
//! any [`UsbDeviceBackend`] implementation:
//! - [`NusbBackend`]: real physical USB access via `nusb` (macOS IOKit, Linux usbfs, Windows WinUSB)
//! - [`mock::MockFlashDeviceBackend`]: deterministic virtual ADB -> Fastboot phone for testing
//! - [`UrbScheduler`]: concurrent per-`seqnum` URB pipelining with `USBIP_CMD_UNLINK` cancellation
//! - [`UsbIpServerSession`]: full `OP_REQ_DEVLIST` / `OP_REQ_IMPORT` -> URB session engine

pub mod adb_bridge;
pub mod backend;
pub mod mock;
pub mod nusb_backend;
pub mod scheduler;
pub mod server;

pub use adb_bridge::{
    adb_checksum, adb_cmd, bridge_adb_stream, bridge_adb_stream_cancellable, encode_header,
    open_adb_device_by_busid, parse_header, AdbBridgeError, AdbPacketHeader, AdbUsbTransport,
    MockAdbOutTransfer, MockAdbUsbTransport, NusbAdbTransport, ADB_HEADER_LEN, ADB_INTERFACE_CLASS,
    ADB_INTERFACE_PROTOCOL, ADB_INTERFACE_SUBCLASS, MAX_ADB_DATA_LEN,
};

pub use backend::{
    align_in_length, intercept_ep0_standard_request, should_send_zlp, EndpointKind,
    StandardControlAction, UsbDeviceBackend, UsbTransferError,
};
pub use nusb_backend::{NusbBackend, NusbBackendConfig};
pub use scheduler::{UrbScheduler, DEFAULT_RESPONSE_CHANNEL_CAPACITY};
pub use server::{DeviceRegistry, UsbIpServerError, UsbIpServerSession};
pub use tailcable_usbip_proto as proto;
