use std::sync::{Arc, OnceLock};

use dashmap::DashMap;
use futures_util::{SinkExt, StreamExt};
use tailcable_usbip_proto::{
    urb_status, CodecLimits, UrbCmdSubmit, UrbCmdUnlink, UrbRequest, UrbResponse, UrbRetSubmit,
    UrbRetUnlink, UrbServerCodec, UrbTransferFlags, UsbIpDirection,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio_util::codec::{FramedRead, FramedWrite};
use tokio_util::sync::CancellationToken;
use tracing::{debug, trace, warn};

use crate::backend::{
    intercept_ep0_standard_request, EndpointKind, StandardControlAction, UsbDeviceBackend,
    UsbTransferError,
};
use crate::server::UsbIpServerError;

/// Default bounded channel capacity for the serialized response writer task.
pub const DEFAULT_RESPONSE_CHANNEL_CAPACITY: usize = 256;

struct InFlightUrb {
    cancel: CancellationToken,
    abort: OnceLock<AbortHandle>,
}

impl InFlightUrb {
    fn new(cancel: CancellationToken) -> Self {
        Self {
            cancel,
            abort: OnceLock::new(),
        }
    }

    fn cancel_and_abort(&self) {
        self.cancel.cancel();
        if let Some(handle) = self.abort.get() {
            handle.abort();
        }
    }
}

/// Concurrent per-`seqnum` USB/IP URB scheduler for a single attached device session.
///
/// Key invariants:
/// - Every `USBIP_CMD_SUBMIT` runs in its own Tokio task so Bulk IN/OUT, Interrupt, and EP0
///   Control URBs pipeline concurrently without head-of-line blocking.
/// - Every in-flight `seqnum` is registered in a [`DashMap`] *before* spawning and removed
///   atomically either on completion or by `USBIP_CMD_UNLINK`, guaranteeing that at most one of
///   `RET_SUBMIT` or `RET_UNLINK(-ECONNRESET)` is emitted per URB.
/// - All outbound PDUs pass through a single bounded `mpsc` channel into a dedicated writer task,
///   so frames never interleave on the underlying byte stream.
pub struct UrbScheduler {
    backend: Arc<dyn UsbDeviceBackend>,
    limits: CodecLimits,
    response_channel_capacity: usize,
    in_flight: Arc<DashMap<u32, Arc<InFlightUrb>>>,
}

impl UrbScheduler {
    /// Create a new scheduler for `backend` with default safety limits.
    pub fn new(backend: Arc<dyn UsbDeviceBackend>) -> Self {
        Self {
            backend,
            limits: CodecLimits::default(),
            response_channel_capacity: DEFAULT_RESPONSE_CHANNEL_CAPACITY,
            in_flight: Arc::new(DashMap::new()),
        }
    }

    /// Configure custom protocol safety limits.
    pub fn with_limits(mut self, limits: CodecLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Configure the bounded response channel capacity.
    pub fn with_response_channel_capacity(mut self, capacity: usize) -> Self {
        self.response_channel_capacity = capacity.max(1);
        self
    }

    /// Return the current number of in-flight URBs.
    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    /// Drive the URB request/response loop over `stream` until EOF, protocol error, or cancellation.
    pub async fn run<S>(self, stream: S) -> Result<(), UsbIpServerError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (reader, writer) = tokio::io::split(stream);
        let mut framed_read = FramedRead::new(reader, UrbServerCodec::with_limits(self.limits));
        let mut framed_write = FramedWrite::new(writer, UrbServerCodec::with_limits(self.limits));

        let (resp_tx, mut resp_rx) = mpsc::channel::<UrbResponse>(self.response_channel_capacity);

        // Dedicated writer task: serializes all URB responses so TCP/stream frames never interleave.
        let writer_task = tokio::spawn(async move {
            while let Some(first) = resp_rx.recv().await {
                framed_write.feed(first).await?;
                // Coalesce immediately ready responses before flushing to reduce syscalls.
                while let Ok(next) = resp_rx.try_recv() {
                    framed_write.feed(next).await?;
                }
                framed_write.flush().await?;
            }
            Ok::<(), tailcable_usbip_proto::ProtocolError>(())
        });

        let mut read_result: Result<(), UsbIpServerError> = Ok(());

        while let Some(frame_res) = framed_read.next().await {
            let req = match frame_res {
                Ok(req) => req,
                Err(err) => {
                    read_result = Err(UsbIpServerError::Protocol(err));
                    break;
                }
            };

            match req {
                UrbRequest::CmdSubmit(cmd) => {
                    if let Err(err) = self.handle_submit(cmd, &resp_tx).await {
                        read_result = Err(err);
                        break;
                    }
                }
                UrbRequest::CmdUnlink(unlink) => {
                    if let Err(err) = self.handle_unlink(unlink, &resp_tx).await {
                        read_result = Err(err);
                        break;
                    }
                }
            }
        }

        // Teardown: gracefully cancel and abort all remaining in-flight URB tasks.
        self.cancel_all_in_flight();

        // Close sender so writer task flushes remaining queued frames and exits cleanly.
        drop(resp_tx);
        match writer_task.await {
            Ok(Ok(())) => read_result,
            Ok(Err(proto_err)) => {
                if read_result.is_ok() {
                    Err(UsbIpServerError::Protocol(proto_err))
                } else {
                    read_result
                }
            }
            Err(join_err) => {
                warn!(error = %join_err, "URB writer task terminated abnormally");
                read_result
            }
        }
    }

    async fn handle_submit(
        &self,
        cmd: UrbCmdSubmit,
        resp_tx: &mpsc::Sender<UrbResponse>,
    ) -> Result<(), UsbIpServerError> {
        let seqnum = cmd.header.seqnum;
        let cancel = CancellationToken::new();
        let entry = Arc::new(InFlightUrb::new(cancel.clone()));

        // Insert atomically BEFORE spawning so a pipelined CMD_UNLINK immediately after
        // CMD_SUBMIT is guaranteed to observe this seqnum.
        match self.in_flight.entry(seqnum) {
            dashmap::mapref::entry::Entry::Occupied(_) => {
                warn!(seqnum, "duplicate in-flight URB seqnum rejected");
                resp_tx
                    .send(UrbResponse::RetSubmit(UrbRetSubmit::err(
                        seqnum,
                        urb_status::EINVAL,
                    )))
                    .await
                    .map_err(|_| UsbIpServerError::WriterClosed)?;
                return Ok(());
            }
            dashmap::mapref::entry::Entry::Vacant(vacant) => {
                vacant.insert(Arc::clone(&entry));
            }
        }

        let backend = Arc::clone(&self.backend);
        let in_flight = Arc::clone(&self.in_flight);
        let tx = resp_tx.clone();

        let join_handle = tokio::spawn(async move {
            let ret = execute_urb(backend.as_ref(), cmd, cancel).await;
            // Atomically claim response ownership: if CMD_UNLINK already removed this seqnum,
            // it emitted RET_UNLINK(-ECONNRESET) and we must NOT emit RET_SUBMIT.
            if in_flight.remove(&seqnum).is_some() {
                if tx.send(UrbResponse::RetSubmit(ret)).await.is_err() {
                    trace!(seqnum, "dropping RET_SUBMIT because writer channel closed");
                }
            } else {
                trace!(seqnum, "suppressing RET_SUBMIT for unlinked URB");
            }
        });

        let _ = entry.abort.set(join_handle.abort_handle());
        Ok(())
    }

    async fn handle_unlink(
        &self,
        unlink: UrbCmdUnlink,
        resp_tx: &mpsc::Sender<UrbResponse>,
    ) -> Result<(), UsbIpServerError> {
        let cmd_seqnum = unlink.header.seqnum;
        let target_seqnum = unlink.unlink_seqnum;

        let status = if let Some((_, entry)) = self.in_flight.remove(&target_seqnum) {
            debug!(
                cmd_seqnum,
                target_seqnum, "unlinking in-flight URB -> status -ECONNRESET (-104)"
            );
            // Trigger graceful cancellation so backends (like nusb) cancel & drain OS transfers.
            entry.cancel.cancel();
            urb_status::ECONNRESET
        } else {
            debug!(
                cmd_seqnum,
                target_seqnum, "unlink target already completed or unknown -> status 0"
            );
            urb_status::OK
        };

        resp_tx
            .send(UrbResponse::RetUnlink(UrbRetUnlink::new(
                cmd_seqnum, status,
            )))
            .await
            .map_err(|_| UsbIpServerError::WriterClosed)?;
        Ok(())
    }

    fn cancel_all_in_flight(&self) {
        let keys: Vec<u32> = self.in_flight.iter().map(|entry| *entry.key()).collect();
        for seqnum in keys {
            if let Some((_, entry)) = self.in_flight.remove(&seqnum) {
                entry.cancel_and_abort();
            }
        }
    }
}

async fn execute_urb(
    backend: &dyn UsbDeviceBackend,
    cmd: UrbCmdSubmit,
    cancel: CancellationToken,
) -> UrbRetSubmit {
    let seqnum = cmd.header.seqnum;
    let Some(dir) = cmd.header.direction_enum() else {
        return UrbRetSubmit::err(seqnum, urb_status::EINVAL);
    };

    let ep_num = cmd.header.ep & 0x0f;
    let ep_addr = cmd.header.endpoint_address();
    let flags = cmd.transfer_flags;
    let zero_packet = flags.contains(UrbTransferFlags::ZERO_PACKET);
    let short_not_ok = flags.contains(UrbTransferFlags::SHORT_NOT_OK);

    // Endpoint 0: Control transfers (with interception of standard config/interface/halt requests).
    if ep_num == 0 {
        let setup = cmd.setup_packet();
        if let Some(action) = intercept_ep0_standard_request(setup) {
            let res = match action {
                StandardControlAction::SetConfiguration { configuration } => {
                    backend.set_configuration(configuration, cancel).await
                }
                StandardControlAction::SetAltSetting {
                    interface,
                    alt_setting,
                } => {
                    backend
                        .set_alt_setting(interface, alt_setting, cancel)
                        .await
                }
                StandardControlAction::ClearHalt { endpoint_addr } => {
                    backend.clear_halt(endpoint_addr, cancel).await
                }
            };
            return match res {
                Ok(()) => UrbRetSubmit::ok_out(seqnum, 0),
                Err(err) => UrbRetSubmit::err(seqnum, err.to_urb_status()),
            };
        }

        let res = backend
            .control_transfer(setup, cmd.transfer_buffer, flags, cancel)
            .await;
        return match (dir, res) {
            (UsbIpDirection::In, Ok(data)) => {
                if data.len() > cmd.transfer_buffer_length as usize {
                    UrbRetSubmit::err(seqnum, urb_status::EOVERFLOW)
                } else if short_not_ok && (data.len() as u32) < cmd.transfer_buffer_length {
                    UrbRetSubmit::err_in_with_data(seqnum, urb_status::EREMOTEIO, data)
                } else {
                    UrbRetSubmit::ok_in(seqnum, data)
                }
            }
            (UsbIpDirection::Out, Ok(_)) => {
                UrbRetSubmit::ok_out(seqnum, cmd.transfer_buffer_length)
            }
            (_, Err(err)) => UrbRetSubmit::err(seqnum, err.to_urb_status()),
        };
    }

    // Non-EP0: dispatch according to endpoint transfer type (Bulk or Interrupt).
    let kind = backend
        .endpoint_transfer_type(ep_addr)
        .unwrap_or(EndpointKind::Bulk);

    match (kind, dir) {
        (EndpointKind::Bulk, UsbIpDirection::In) => {
            let req_len = cmd.transfer_buffer_length as usize;
            match backend.bulk_in(ep_addr, req_len, flags, cancel).await {
                Ok(data) => {
                    if short_not_ok && data.len() < req_len {
                        UrbRetSubmit::err_in_with_data(seqnum, urb_status::EREMOTEIO, data)
                    } else {
                        UrbRetSubmit::ok_in(seqnum, data)
                    }
                }
                Err(err) => UrbRetSubmit::err(seqnum, err.to_urb_status()),
            }
        }
        (EndpointKind::Bulk, UsbIpDirection::Out) => {
            match backend
                .bulk_out(ep_addr, cmd.transfer_buffer, zero_packet, flags, cancel)
                .await
            {
                Ok(written) => UrbRetSubmit::ok_out(seqnum, written as u32),
                Err(err) => UrbRetSubmit::err(seqnum, err.to_urb_status()),
            }
        }
        (EndpointKind::Interrupt, UsbIpDirection::In) => {
            let req_len = cmd.transfer_buffer_length as usize;
            match backend.interrupt_in(ep_addr, req_len, flags, cancel).await {
                Ok(data) => {
                    if short_not_ok && data.len() < req_len {
                        UrbRetSubmit::err_in_with_data(seqnum, urb_status::EREMOTEIO, data)
                    } else {
                        UrbRetSubmit::ok_in(seqnum, data)
                    }
                }
                Err(err) => UrbRetSubmit::err(seqnum, err.to_urb_status()),
            }
        }
        (EndpointKind::Interrupt, UsbIpDirection::Out) => {
            match backend
                .interrupt_out(ep_addr, cmd.transfer_buffer, zero_packet, flags, cancel)
                .await
            {
                Ok(written) => UrbRetSubmit::ok_out(seqnum, written as u32),
                Err(err) => UrbRetSubmit::err(seqnum, err.to_urb_status()),
            }
        }
        (EndpointKind::Control | EndpointKind::Isochronous, _) => UrbRetSubmit::err(
            seqnum,
            UsbTransferError::Unsupported("ISO/Control on non-EP0".into()).to_urb_status(),
        ),
    }
}
