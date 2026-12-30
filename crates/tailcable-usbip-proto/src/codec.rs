use std::collections::HashMap;

use bytes::{Bytes, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::codec::{Decoder, Encoder};

use crate::error::ProtocolError;
use crate::types::{
    command, op_status, opcode, CodecLimits, ExportedDevice, IsoPacketDescriptor, OpReply,
    OpRequest, UrbCmdSubmit, UrbCmdUnlink, UrbHeaderBasic, UrbRequest, UrbResponse, UrbRetSubmit,
    UrbRetUnlink, UrbTransferFlags, UsbIpDirection, BUSID_LEN, ISO_DESCRIPTOR_LEN, OP_HEADER_LEN,
    URB_HEADER_LEN, USBIP_DEVICE_LEN, USBIP_INTERFACE_LEN, USBIP_VERSION,
};
use crate::wire::{
    decode_iso_descriptor, decode_op_reply_from_buf, decode_op_request_from_buf,
    decode_urb_request_from_buf, decode_urb_response_from_buf, decode_usbip_device,
    decode_usbip_interface, encode_op_reply, encode_op_request, encode_urb_request,
    encode_urb_response, normalized_iso_count,
};

/// Server-side `tokio_util::codec` for USB/IP management PDUs (`OP_REQ_*` / `OP_REP_*`).
#[derive(Debug, Clone, Default)]
pub struct OpServerCodec;

impl OpServerCodec {
    pub const fn new() -> Self {
        Self
    }
}

impl Decoder for OpServerCodec {
    type Item = OpRequest;
    type Error = ProtocolError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        decode_op_request_from_buf(src)
    }

    fn decode_eof(&mut self, buf: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        match self.decode(buf)? {
            Some(frame) => Ok(Some(frame)),
            None if buf.is_empty() => Ok(None),
            None => Err(ProtocolError::UnexpectedEof),
        }
    }
}

impl Encoder<OpReply> for OpServerCodec {
    type Error = ProtocolError;

    fn encode(&mut self, item: OpReply, dst: &mut BytesMut) -> Result<(), Self::Error> {
        encode_op_reply(&item, dst)
    }
}

/// Client-side `tokio_util::codec` for USB/IP management PDUs (`OP_REQ_*` / `OP_REP_*`).
#[derive(Debug, Clone, Default)]
pub struct OpClientCodec {
    limits: CodecLimits,
}

impl OpClientCodec {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn with_limits(limits: CodecLimits) -> Self {
        Self { limits }
    }
}

impl Decoder for OpClientCodec {
    type Item = OpReply;
    type Error = ProtocolError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        decode_op_reply_from_buf(src, &self.limits)
    }

    fn decode_eof(&mut self, buf: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        match self.decode(buf)? {
            Some(frame) => Ok(Some(frame)),
            None if buf.is_empty() => Ok(None),
            None => Err(ProtocolError::UnexpectedEof),
        }
    }
}

impl Encoder<OpRequest> for OpClientCodec {
    type Error = ProtocolError;

    fn encode(&mut self, item: OpRequest, dst: &mut BytesMut) -> Result<(), Self::Error> {
        encode_op_request(&item, dst)
    }
}

/// Server-side `tokio_util::codec` for USB/IP URB PDUs (decodes `UrbRequest`, encodes `UrbResponse`).
#[derive(Debug, Clone, Default)]
pub struct UrbServerCodec {
    limits: CodecLimits,
}

impl UrbServerCodec {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn with_limits(limits: CodecLimits) -> Self {
        Self { limits }
    }

    pub const fn limits(&self) -> CodecLimits {
        self.limits
    }
}

impl Decoder for UrbServerCodec {
    type Item = UrbRequest;
    type Error = ProtocolError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        decode_urb_request_from_buf(src, &self.limits)
    }

    fn decode_eof(&mut self, buf: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        match self.decode(buf)? {
            Some(frame) => Ok(Some(frame)),
            None if buf.is_empty() => Ok(None),
            None => Err(ProtocolError::UnexpectedEof),
        }
    }
}

impl Encoder<UrbResponse> for UrbServerCodec {
    type Error = ProtocolError;

    fn encode(&mut self, item: UrbResponse, dst: &mut BytesMut) -> Result<(), Self::Error> {
        encode_urb_response(&item, dst, &self.limits)
    }
}

/// Client-side `tokio_util::codec` for USB/IP URB PDUs (encodes `UrbRequest`, decodes `UrbResponse`).
///
/// Tracks pending `seqnum -> UsbIpDirection` automatically on `encode(CmdSubmit)` so `RET_SUBMIT`
/// frames (which carry `direction == 0` on the wire per Linux USB/IP convention) are framed accurately.
#[derive(Debug, Clone, Default)]
pub struct UrbClientCodec {
    limits: CodecLimits,
    pending_directions: HashMap<u32, UsbIpDirection>,
    pending_unlinks: HashMap<u32, u32>,
}

impl UrbClientCodec {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_limits(limits: CodecLimits) -> Self {
        Self {
            limits,
            pending_directions: HashMap::new(),
            pending_unlinks: HashMap::new(),
        }
    }

    /// Manually register the direction of an expected `RET_SUBMIT` `seqnum`.
    pub fn register_direction(&mut self, seqnum: u32, direction: UsbIpDirection) {
        self.pending_directions.insert(seqnum, direction);
    }
}

impl Encoder<UrbRequest> for UrbClientCodec {
    type Error = ProtocolError;

    fn encode(&mut self, item: UrbRequest, dst: &mut BytesMut) -> Result<(), Self::Error> {
        encode_urb_request(&item, dst, &self.limits)?;
        match &item {
            UrbRequest::CmdSubmit(cmd) => {
                if let Some(dir) = cmd.header.direction_enum() {
                    self.pending_directions.insert(cmd.header.seqnum, dir);
                }
            }
            UrbRequest::CmdUnlink(unlink) => {
                self.pending_unlinks
                    .insert(unlink.header.seqnum, unlink.unlink_seqnum);
            }
        }
        Ok(())
    }
}

impl Decoder for UrbClientCodec {
    type Item = UrbResponse;
    type Error = ProtocolError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        let mut resolved_seq: Option<u32> = None;
        let pending = &self.pending_directions;
        let decoded = decode_urb_response_from_buf(src, &self.limits, |seqnum, wire_dir| {
            resolved_seq = Some(seqnum);
            pending.get(&seqnum).copied().unwrap_or_else(|| {
                UsbIpDirection::from_raw(wire_dir).unwrap_or(UsbIpDirection::Out)
            })
        })?;

        if let Some(ref resp) = decoded {
            match resp {
                UrbResponse::RetSubmit(ret) => {
                    self.pending_directions.remove(&ret.header.seqnum);
                }
                UrbResponse::RetUnlink(ret) => {
                    if let Some(target_seq) = self.pending_unlinks.remove(&ret.header.seqnum) {
                        if ret.status != 0 {
                            self.pending_directions.remove(&target_seq);
                        }
                    }
                }
            }
        }
        Ok(decoded)
    }

    fn decode_eof(&mut self, buf: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        match self.decode(buf)? {
            Some(frame) => Ok(Some(frame)),
            None if buf.is_empty() => Ok(None),
            None => Err(ProtocolError::UnexpectedEof),
        }
    }
}

// ---------------------------------------------------------------------------
// Direct AsyncRead / AsyncWrite helpers (read exact bytes with zero read-ahead)
// ---------------------------------------------------------------------------

/// Write an `OpRequest` to an async writer and flush it.
pub async fn write_op_request<W: AsyncWrite + Unpin>(
    writer: &mut W,
    req: &OpRequest,
) -> Result<(), ProtocolError> {
    let mut buf = BytesMut::new();
    encode_op_request(req, &mut buf)?;
    writer.write_all(&buf).await?;
    writer.flush().await?;
    Ok(())
}

/// Read an `OpRequest` directly from an async reader without over-reading past the frame boundary.
///
/// This is ideal for the management handshake preceding `OP_REQ_IMPORT`, because any subsequent
/// pipelined URB bytes remain untouched in the underlying stream.
pub async fn read_op_request<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<OpRequest, ProtocolError> {
    let mut hdr = [0u8; OP_HEADER_LEN];
    read_exact_or_eof(reader, &mut hdr).await?;
    let version = u16::from_be_bytes([hdr[0], hdr[1]]);
    if version != USBIP_VERSION {
        return Err(ProtocolError::UnsupportedVersion(version));
    }
    let code = u16::from_be_bytes([hdr[2], hdr[3]]);
    match code {
        opcode::OP_REQ_DEVLIST => Ok(OpRequest::DevList),
        opcode::OP_REQ_IMPORT => {
            let mut busid = [0u8; BUSID_LEN];
            read_exact_or_eof(reader, &mut busid).await?;
            Ok(OpRequest::Import { busid })
        }
        opcode::OP_REP_DEVLIST | opcode::OP_REP_IMPORT => {
            Err(ProtocolError::UnexpectedOpCode(code))
        }
        other => Err(ProtocolError::UnknownOpCode(other)),
    }
}

/// Write an `OpReply` to an async writer and flush it.
pub async fn write_op_reply<W: AsyncWrite + Unpin>(
    writer: &mut W,
    rep: &OpReply,
) -> Result<(), ProtocolError> {
    let mut buf = BytesMut::new();
    encode_op_reply(rep, &mut buf)?;
    writer.write_all(&buf).await?;
    writer.flush().await?;
    Ok(())
}

/// Read an `OpReply` directly from an async reader without over-reading.
pub async fn read_op_reply<R: AsyncRead + Unpin>(
    reader: &mut R,
    limits: &CodecLimits,
) -> Result<OpReply, ProtocolError> {
    let mut hdr = [0u8; OP_HEADER_LEN];
    read_exact_or_eof(reader, &mut hdr).await?;
    let version = u16::from_be_bytes([hdr[0], hdr[1]]);
    if version != USBIP_VERSION {
        return Err(ProtocolError::UnsupportedVersion(version));
    }
    let code = u16::from_be_bytes([hdr[2], hdr[3]]);
    let status = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);

    match code {
        opcode::OP_REP_DEVLIST => {
            if status != op_status::ST_OK {
                return Ok(OpReply::DevList {
                    status,
                    devices: Vec::new(),
                });
            }
            let mut count_buf = [0u8; 4];
            read_exact_or_eof(reader, &mut count_buf).await?;
            let ndev = u32::from_be_bytes(count_buf);
            if ndev > limits.max_devlist_devices {
                return Err(ProtocolError::TooManyDevices {
                    count: ndev,
                    limit: limits.max_devlist_devices,
                });
            }
            let mut devices = Vec::with_capacity(ndev as usize);
            let mut dev_buf = [0u8; USBIP_DEVICE_LEN];
            let mut iface_buf = [0u8; USBIP_INTERFACE_LEN];
            for _ in 0..ndev {
                read_exact_or_eof(reader, &mut dev_buf).await?;
                let device = decode_usbip_device(&dev_buf)?;
                let mut interfaces = Vec::with_capacity(device.b_num_interfaces as usize);
                for _ in 0..device.b_num_interfaces {
                    read_exact_or_eof(reader, &mut iface_buf).await?;
                    interfaces.push(decode_usbip_interface(&iface_buf)?);
                }
                devices.push(ExportedDevice { device, interfaces });
            }
            Ok(OpReply::DevList { status, devices })
        }
        opcode::OP_REP_IMPORT => {
            if status != op_status::ST_OK {
                return Ok(OpReply::Import {
                    status,
                    device: None,
                });
            }
            let mut dev_buf = [0u8; USBIP_DEVICE_LEN];
            read_exact_or_eof(reader, &mut dev_buf).await?;
            let device = decode_usbip_device(&dev_buf)?;
            Ok(OpReply::Import {
                status,
                device: Some(Box::new(device)),
            })
        }
        opcode::OP_REQ_DEVLIST | opcode::OP_REQ_IMPORT => {
            Err(ProtocolError::UnexpectedOpCode(code))
        }
        other => Err(ProtocolError::UnknownOpCode(other)),
    }
}

/// Write a `UrbRequest` to an async writer and flush it.
pub async fn write_urb_request<W: AsyncWrite + Unpin>(
    writer: &mut W,
    req: &UrbRequest,
    limits: &CodecLimits,
) -> Result<(), ProtocolError> {
    let mut buf = BytesMut::new();
    encode_urb_request(req, &mut buf, limits)?;
    writer.write_all(&buf).await?;
    writer.flush().await?;
    Ok(())
}

/// Read a `UrbRequest` directly from an async reader.
pub async fn read_urb_request<R: AsyncRead + Unpin>(
    reader: &mut R,
    limits: &CodecLimits,
) -> Result<UrbRequest, ProtocolError> {
    let mut hdr = [0u8; URB_HEADER_LEN];
    read_exact_or_eof(reader, &mut hdr).await?;
    let basic = UrbHeaderBasic {
        command: u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]),
        seqnum: u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]),
        devid: u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]),
        direction: u32::from_be_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]),
        ep: u32::from_be_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]),
    };
    match basic.command {
        command::USBIP_CMD_SUBMIT => {
            let dir = UsbIpDirection::from_raw(basic.direction)
                .ok_or(ProtocolError::InvalidDirection(basic.direction))?;
            let transfer_flags = UrbTransferFlags::from_bits_retain(u32::from_be_bytes([
                hdr[20], hdr[21], hdr[22], hdr[23],
            ]));
            let transfer_buffer_length = u32::from_be_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]);
            if transfer_buffer_length > limits.max_transfer_buffer_len {
                return Err(ProtocolError::TransferTooLarge {
                    length: transfer_buffer_length,
                    limit: limits.max_transfer_buffer_len,
                });
            }
            let start_frame = u32::from_be_bytes([hdr[28], hdr[29], hdr[30], hdr[31]]);
            let number_of_packets = u32::from_be_bytes([hdr[32], hdr[33], hdr[34], hdr[35]]);
            let iso_count = normalized_iso_count(number_of_packets, limits)?;
            let interval = u32::from_be_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]);
            let mut setup = [0u8; 8];
            setup.copy_from_slice(&hdr[40..48]);

            let transfer_buffer = if dir == UsbIpDirection::Out && transfer_buffer_length > 0 {
                let mut data = vec![0u8; transfer_buffer_length as usize];
                read_exact_or_eof(reader, &mut data).await?;
                Bytes::from(data)
            } else {
                Bytes::new()
            };

            let iso_packet_descriptors = read_iso_descriptors(reader, iso_count).await?;
            Ok(UrbRequest::CmdSubmit(UrbCmdSubmit {
                header: basic,
                transfer_flags,
                transfer_buffer_length,
                start_frame,
                number_of_packets,
                interval,
                setup,
                transfer_buffer,
                iso_packet_descriptors,
            }))
        }
        command::USBIP_CMD_UNLINK => {
            let unlink_seqnum = u32::from_be_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
            Ok(UrbRequest::CmdUnlink(UrbCmdUnlink {
                header: basic,
                unlink_seqnum,
            }))
        }
        command::USBIP_RET_SUBMIT | command::USBIP_RET_UNLINK => {
            Err(ProtocolError::UnexpectedCommand(basic.command))
        }
        other => Err(ProtocolError::UnknownCommand(other)),
    }
}

/// Write a `UrbResponse` to an async writer and flush it.
pub async fn write_urb_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    resp: &UrbResponse,
    limits: &CodecLimits,
) -> Result<(), ProtocolError> {
    let mut buf = BytesMut::new();
    encode_urb_response(resp, &mut buf, limits)?;
    writer.write_all(&buf).await?;
    writer.flush().await?;
    Ok(())
}

/// Read a `UrbResponse` directly from an async reader, using `resolve_direction` to determine
/// whether a `RET_SUBMIT` carries `actual_length` bytes of payload (`UsbIpDirection::In`).
pub async fn read_urb_response<R, F>(
    reader: &mut R,
    limits: &CodecLimits,
    resolve_direction: F,
) -> Result<UrbResponse, ProtocolError>
where
    R: AsyncRead + Unpin,
    F: FnOnce(u32) -> UsbIpDirection,
{
    let mut hdr = [0u8; URB_HEADER_LEN];
    read_exact_or_eof(reader, &mut hdr).await?;
    let basic = UrbHeaderBasic {
        command: u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]),
        seqnum: u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]),
        devid: u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]),
        direction: u32::from_be_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]),
        ep: u32::from_be_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]),
    };
    match basic.command {
        command::USBIP_RET_SUBMIT => {
            let status = i32::from_be_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
            let actual_length = u32::from_be_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]);
            if actual_length > limits.max_transfer_buffer_len {
                return Err(ProtocolError::TransferTooLarge {
                    length: actual_length,
                    limit: limits.max_transfer_buffer_len,
                });
            }
            let start_frame = u32::from_be_bytes([hdr[28], hdr[29], hdr[30], hdr[31]]);
            let number_of_packets = u32::from_be_bytes([hdr[32], hdr[33], hdr[34], hdr[35]]);
            let iso_count = normalized_iso_count(number_of_packets, limits)?;
            let error_count = u32::from_be_bytes([hdr[36], hdr[37], hdr[38], hdr[39]]);

            let dir = resolve_direction(basic.seqnum);
            let transfer_buffer = if dir == UsbIpDirection::In && actual_length > 0 {
                let mut data = vec![0u8; actual_length as usize];
                read_exact_or_eof(reader, &mut data).await?;
                Bytes::from(data)
            } else {
                Bytes::new()
            };
            let iso_packet_descriptors = read_iso_descriptors(reader, iso_count).await?;
            Ok(UrbResponse::RetSubmit(UrbRetSubmit {
                header: basic,
                status,
                actual_length,
                start_frame,
                number_of_packets,
                error_count,
                transfer_buffer,
                iso_packet_descriptors,
            }))
        }
        command::USBIP_RET_UNLINK => {
            let status = i32::from_be_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
            Ok(UrbResponse::RetUnlink(UrbRetUnlink {
                header: basic,
                status,
            }))
        }
        command::USBIP_CMD_SUBMIT | command::USBIP_CMD_UNLINK => {
            Err(ProtocolError::UnexpectedCommand(basic.command))
        }
        other => Err(ProtocolError::UnknownCommand(other)),
    }
}

async fn read_iso_descriptors<R: AsyncRead + Unpin>(
    reader: &mut R,
    count: usize,
) -> Result<Vec<IsoPacketDescriptor>, ProtocolError> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut raw = vec![0u8; count * ISO_DESCRIPTOR_LEN];
    read_exact_or_eof(reader, &mut raw).await?;
    let mut out = Vec::with_capacity(count);
    for chunk in raw.as_chunks::<ISO_DESCRIPTOR_LEN>().0 {
        out.push(decode_iso_descriptor(chunk)?);
    }
    Ok(out)
}

async fn read_exact_or_eof<R: AsyncRead + Unpin>(
    reader: &mut R,
    buf: &mut [u8],
) -> Result<(), ProtocolError> {
    match reader.read_exact(buf).await {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            Err(ProtocolError::UnexpectedEof)
        }
        Err(e) => Err(ProtocolError::Io(e)),
    }
}
