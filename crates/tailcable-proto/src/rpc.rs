use serde::{Deserialize, Serialize};

use crate::policy::AccessPolicy;
use crate::slot::{ShareMode, SlotState};
use crate::usb::UsbDeviceSummary;
use crate::{ProtoError, CONTROL_PROTOCOL_VERSION};

/// Metadata describing a shared USB slot exported by a TailCable Host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedSlotInfo {
    pub slot_id: String,
    pub share_mode: ShareMode,
    pub policy: AccessPolicy,
    pub state: SlotState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_device: Option<UsbDeviceSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_lease_holder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_fast_path: Option<FastPathKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_volume_name: Option<String>,
}

/// Active lease details granted by a Host to a Client for a shared USB slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseInfo {
    pub lease_id: String,
    pub slot_id: String,
    pub holder_peer: String,
    pub expires_at_unix_ms: u64,
    pub heartbeat_interval_ms: u64,
    pub reenumeration_grace_ms: u64,
}

/// Real-time Tailnet transport path quality reported over the Control Plane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkTelemetry {
    pub direct_p2p: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derp_region: Option<String>,
    pub rtt_ms: f32,
}

/// Capabilities advertised by a client when acquiring a slot lease.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ClientCapabilities {
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub supports_usbip: bool,
    #[serde(default)]
    pub supports_fastpath_serial: bool,
    #[serde(default)]
    pub supports_fastpath_adb: bool,
    #[serde(default)]
    pub supports_fastpath_storage: bool,
    #[serde(default)]
    pub supports_fastpath_storage_nfs: bool,
    #[serde(default)]
    pub sticky_reenumeration: bool,
}

/// Native zero-VM protocol fast-path type (Serial PTY, ADB TCP, WebDAV Storage, or NFSv3 Storage).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FastPathKind {
    Serial,
    Adb,
    Storage,
    StorageNfs,
}

/// Control Plane requests sent from Client -> Host over `:32410`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlRequest {
    ListSharedSlots,
    AcquireLease {
        slot_id: String,
        #[serde(default)]
        client_capabilities: ClientCapabilities,
    },
    ReleaseLease {
        lease_id: String,
    },
    Heartbeat {
        lease_id: String,
    },
    RequestFastPath {
        slot_id: String,
        kind: FastPathKind,
    },
}

/// Machine-readable error codes returned by the Host Control Plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlErrorCode {
    UnsupportedVersion,
    Unauthorized,
    SlotNotFound,
    SlotBusy,
    LeaseNotFound,
    DeviceUnavailable,
    FastPathUnsupported,
    InvalidRequest,
    Internal,
}

/// Structured Control Plane error payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlError {
    pub code: ControlErrorCode,
    pub message: String,
}

impl ControlError {
    pub fn new(code: ControlErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Control Plane responses sent from Host -> Client matching a `request_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlResponse {
    SharedSlots {
        slots: Vec<SharedSlotInfo>,
    },
    LeaseAcquired {
        lease: LeaseInfo,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        busid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<Box<UsbDeviceSummary>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_token: Option<String>,
        data_port: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preferred_fast_path: Option<FastPathKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        storage_volume_name: Option<String>,
    },
    LeaseReleased {
        lease_id: String,
    },
    HeartbeatAck {
        lease_id: String,
        expires_at_unix_ms: u64,
    },
    FastPathReady {
        slot_id: String,
        kind: FastPathKind,
        session_token: String,
        data_port: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        volume_name: Option<String>,
    },
    Error(ControlError),
}

/// Asynchronous events pushed from Host -> Client on the Control Plane stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HostPushEvent {
    SlotDeviceReady {
        lease_id: String,
        slot_id: String,
        busid: String,
        device: UsbDeviceSummary,
        session_token: String,
        data_port: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preferred_fast_path: Option<FastPathKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        storage_volume_name: Option<String>,
    },
    SlotReenumerating {
        lease_id: String,
        slot_id: String,
        reason: String,
        grace_ms: u64,
    },
    SlotRevoked {
        lease_id: String,
        slot_id: String,
        reason: String,
    },
    LinkTelemetry(LinkTelemetry),
}

/// Top-level versioned Control Plane wire frame exchanged over `:32410`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ControlFrame {
    Request {
        version: u16,
        request_id: u64,
        request: ControlRequest,
    },
    Response {
        version: u16,
        request_id: u64,
        response: ControlResponse,
    },
    Event {
        version: u16,
        event: HostPushEvent,
    },
}

impl ControlFrame {
    /// Builds a `ControlFrame::Request` tagged with [`CONTROL_PROTOCOL_VERSION`].
    pub fn request(request_id: u64, request: ControlRequest) -> Self {
        Self::Request {
            version: CONTROL_PROTOCOL_VERSION,
            request_id,
            request,
        }
    }

    /// Builds a `ControlFrame::Response` tagged with [`CONTROL_PROTOCOL_VERSION`].
    pub fn response(request_id: u64, response: ControlResponse) -> Self {
        Self::Response {
            version: CONTROL_PROTOCOL_VERSION,
            request_id,
            response,
        }
    }

    /// Builds a `ControlFrame::Event` tagged with [`CONTROL_PROTOCOL_VERSION`].
    pub fn event(event: HostPushEvent) -> Self {
        Self::Event {
            version: CONTROL_PROTOCOL_VERSION,
            event,
        }
    }

    /// Returns the wire protocol version header carried by this frame.
    pub const fn version(&self) -> u16 {
        match self {
            Self::Request { version, .. }
            | Self::Response { version, .. }
            | Self::Event { version, .. } => *version,
        }
    }

    /// Returns `true` if this frame matches [`CONTROL_PROTOCOL_VERSION`].
    pub const fn is_compatible(&self) -> bool {
        self.version() == CONTROL_PROTOCOL_VERSION
    }
}

/// Short framed prelude transmitted at the start of a `:32400` Data Plane stream
/// to authenticate a one-time lease `session_token` and select the target `busid`
/// immediately before raw USB/IP v1.1.1 (or native fast-path) bytes begin flowing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataStreamHandshake {
    pub session_token: String,
    pub busid: String,
    /// Optional native zero-VM fast-path protocol (`None` = standard USB/IP v1.1.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_path: Option<FastPathKind>,
}

impl DataStreamHandshake {
    /// Creates a standard USB/IP `DataStreamHandshake` (`fast_path: None`).
    pub fn new(session_token: impl Into<String>, busid: impl Into<String>) -> Self {
        Self {
            session_token: session_token.into(),
            busid: busid.into(),
            fast_path: None,
        }
    }

    /// Creates a native zero-VM fast-path `DataStreamHandshake` (e.g. [`FastPathKind::Adb`]).
    pub fn new_fast_path(
        session_token: impl Into<String>,
        busid: impl Into<String>,
        kind: FastPathKind,
    ) -> Self {
        Self {
            session_token: session_token.into(),
            busid: busid.into(),
            fast_path: Some(kind),
        }
    }

    /// Validates that required fields are non-empty.
    pub fn validate(&self) -> Result<(), ProtoError> {
        if self.session_token.trim().is_empty() {
            return Err(ProtoError::InvalidHandshake(
                "session_token must not be empty".to_string(),
            ));
        }
        if self.busid.trim().is_empty() {
            return Err(ProtoError::InvalidHandshake(
                "busid must not be empty".to_string(),
            ));
        }
        Ok(())
    }
}
