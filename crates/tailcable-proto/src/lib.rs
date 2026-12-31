//! Control plane RPC protocol, physical USB slot models, zero-trust access
//! policies, device mode inference, and length-delimited framing codecs for
//! TailCable.

pub mod codec;
pub mod policy;
pub mod rpc;
pub mod slot;
pub mod usb;

pub use codec::{
    read_data_handshake, write_data_handshake, ControlCodec, DataHandshakeCodec,
    MAX_CONTROL_FRAME_LEN, MAX_HANDSHAKE_FRAME_LEN,
};
pub use policy::{AccessPolicy, PolicyDecision};
pub use rpc::{
    ClientCapabilities, ControlError, ControlErrorCode, ControlFrame, ControlRequest,
    ControlResponse, DataStreamHandshake, FastPathKind, HostPushEvent, LeaseInfo, LinkTelemetry,
    SharedSlotInfo,
};
pub use slot::{normalize_bus_id, PhysicalSlotId, PortAddress, ShareMode, SlotState};
pub use usb::{
    infer_device_mode, InferredDeviceMode, UsbDeviceSummary, UsbInterfaceSummary, UsbSpeed,
};

/// Current control plane wire protocol version.
pub const CONTROL_PROTOCOL_VERSION: u16 = 1;

/// Default Tailnet TCP port for the TailCable Control Plane RPC stream.
pub const DEFAULT_CONTROL_PORT: u16 = 32410;

/// Default Tailnet TCP port for the TailCable USB/IP Data Plane stream.
pub const DEFAULT_DATA_PORT: u16 = 32400;

/// Errors returned by `tailcable-proto` codecs and handshake helpers.
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("empty frame received")]
    EmptyFrame,

    #[error("frame length {len} exceeds maximum allowed {max} bytes")]
    FrameTooLarge { len: usize, max: usize },

    #[error("unsupported control protocol version {found} (expected {expected})")]
    UnsupportedVersion { found: u16, expected: u16 },

    #[error("invalid handshake: {0}")]
    InvalidHandshake(String),

    #[error("json serialization/deserialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

#[cfg(test)]
mod tests;
