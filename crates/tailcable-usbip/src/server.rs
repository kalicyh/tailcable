use std::sync::Arc;

use dashmap::DashMap;
use tailcable_usbip_proto::{
    op_status, read_op_request, write_op_reply, CodecLimits, ExportedDevice, OpReply, OpRequest,
    ProtocolError,
};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};
use tracing::{debug, info};

use crate::backend::UsbDeviceBackend;
use crate::scheduler::{UrbScheduler, DEFAULT_RESPONSE_CHANNEL_CAPACITY};

/// Errors produced by [`UsbIpServerSession`] and [`UrbScheduler`].
#[derive(Debug, Error)]
pub enum UsbIpServerError {
    /// USB/IP wire protocol or I/O error.
    #[error("USB/IP protocol error: {0}")]
    Protocol(#[from] ProtocolError),

    /// Response writer task closed unexpectedly.
    #[error("USB/IP response writer channel closed")]
    WriterClosed,
}

/// Thread-safe registry of exported USB devices keyed by `busid`.
#[derive(Default)]
pub struct DeviceRegistry {
    devices: DashMap<String, Arc<dyn UsbDeviceBackend>>,
}

impl DeviceRegistry {
    /// Create an empty device registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register or replace a device under its `busid`.
    pub fn register(&self, backend: Arc<dyn UsbDeviceBackend>) -> String {
        let busid = backend.busid();
        self.devices.insert(busid.clone(), backend);
        busid
    }

    /// Register a device under an explicit `busid` key.
    pub fn register_with_busid(
        &self,
        busid: impl Into<String>,
        backend: Arc<dyn UsbDeviceBackend>,
    ) {
        self.devices.insert(busid.into(), backend);
    }

    /// Unregister a device by `busid`, returning it if present.
    pub fn unregister(&self, busid: &str) -> Option<Arc<dyn UsbDeviceBackend>> {
        self.devices.remove(busid).map(|(_, v)| v)
    }

    /// Look up a registered device by `busid`.
    pub fn get(&self, busid: &str) -> Option<Arc<dyn UsbDeviceBackend>> {
        self.devices
            .get(busid)
            .map(|entry| Arc::clone(entry.value()))
    }

    /// List all currently exported devices sorted deterministically by `busid`.
    pub fn list_exported(&self) -> Vec<ExportedDevice> {
        let mut items: Vec<ExportedDevice> = self
            .devices
            .iter()
            .map(|entry| {
                let backend = entry.value();
                let mut device = backend.usbip_device();
                let interfaces = backend.usbip_interfaces();
                device.b_num_interfaces = u8::try_from(interfaces.len()).unwrap_or(u8::MAX);
                ExportedDevice { device, interfaces }
            })
            .collect();
        items.sort_by_key(|a| a.device.busid_str());
        items
    }

    /// Return the number of registered devices.
    pub fn len(&self) -> usize {
        self.devices.len()
    }

    /// Return true if no devices are registered.
    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }
}

/// Handles a single incoming USB/IP TCP/stream connection through the management phase
/// (`OP_REQ_DEVLIST` / `OP_REQ_IMPORT`) and into concurrent URB streaming via [`UrbScheduler`].
pub struct UsbIpServerSession {
    registry: Arc<DeviceRegistry>,
    limits: CodecLimits,
    response_channel_capacity: usize,
}

impl UsbIpServerSession {
    /// Create a session backed by a shared [`DeviceRegistry`].
    pub fn new(registry: Arc<DeviceRegistry>) -> Self {
        Self {
            registry,
            limits: CodecLimits::default(),
            response_channel_capacity: DEFAULT_RESPONSE_CHANNEL_CAPACITY,
        }
    }

    /// Convenience constructor for serving a single pre-selected USB device.
    pub fn single_device(backend: Arc<dyn UsbDeviceBackend>) -> Self {
        let registry = Arc::new(DeviceRegistry::new());
        registry.register(backend);
        Self::new(registry)
    }

    /// Override codec safety limits.
    pub fn with_limits(mut self, limits: CodecLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Override bounded response queue capacity.
    pub fn with_response_channel_capacity(mut self, capacity: usize) -> Self {
        self.response_channel_capacity = capacity.max(1);
        self
    }

    /// Serve a full USB/IP connection starting from the management handshake.
    ///
    /// - On `OP_REQ_DEVLIST`: sends `OP_REP_DEVLIST` and returns `Ok(())`.
    /// - On `OP_REQ_IMPORT`: looks up `busid`; if missing sends `OP_REP_IMPORT` with `ST_NODEV`
    ///   and returns `Ok(())`; if found sends `OP_REP_IMPORT` with `ST_OK` + 312B `UsbIpDevice`
    ///   and transitions immediately into concurrent URB streaming.
    pub async fn serve<S>(self, mut stream: S) -> Result<(), UsbIpServerError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let req = match read_op_request(&mut stream).await {
            Ok(req) => req,
            Err(ProtocolError::UnexpectedEof) => {
                debug!("USB/IP client closed connection before sending management request");
                return Ok(());
            }
            Err(err) => return Err(UsbIpServerError::Protocol(err)),
        };

        match req {
            OpRequest::DevList => {
                let exported = self.registry.list_exported();
                debug!(count = exported.len(), "serving OP_REQ_DEVLIST");
                write_op_reply(&mut stream, &OpReply::devlist_ok(exported)).await?;
                Ok(())
            }
            OpRequest::Import { busid } => {
                let busid_str = tailcable_usbip_proto::UsbIpDevice::read_padded_str(&busid);
                let Some(backend) = self.registry.get(&busid_str) else {
                    debug!(busid = %busid_str, "OP_REQ_IMPORT requested unknown busid");
                    write_op_reply(&mut stream, &OpReply::import_err(op_status::ST_NODEV)).await?;
                    return Ok(());
                };

                let dev_desc = backend.usbip_device();
                info!(
                    busid = %busid_str,
                    vid = format_args!("{:04x}", dev_desc.id_vendor),
                    pid = format_args!("{:04x}", dev_desc.id_product),
                    "accepted OP_REQ_IMPORT; entering URB streaming phase"
                );
                write_op_reply(&mut stream, &OpReply::import_ok(dev_desc)).await?;

                UrbScheduler::new(backend)
                    .with_limits(self.limits)
                    .with_response_channel_capacity(self.response_channel_capacity)
                    .run(stream)
                    .await
            }
        }
    }

    /// Directly serve the URB phase for a pre-attached `backend` (bypassing `OP_REQ_IMPORT`).
    pub async fn serve_urb_stream<S>(
        backend: Arc<dyn UsbDeviceBackend>,
        stream: S,
    ) -> Result<(), UsbIpServerError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        UrbScheduler::new(backend).run(stream).await
    }
}
