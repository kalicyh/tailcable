use bytes::{Buf, BufMut, Bytes, BytesMut};

use crate::error::ProtocolError;
use crate::types::{
    command, op_status, opcode, CodecLimits, ExportedDevice, IsoPacketDescriptor, OpReply,
    OpRequest, UrbCmdSubmit, UrbCmdUnlink, UrbHeaderBasic, UrbRequest, UrbResponse, UrbRetSubmit,
    UrbRetUnlink, UrbTransferFlags, UsbIpDevice, UsbIpDirection, UsbIpInterface, BUSID_LEN,
    ISO_DESCRIPTOR_LEN, ISO_PACKETS_NONE_SENTINEL, OP_HEADER_LEN, PATH_LEN, URB_HEADER_LEN,
    USBIP_DEVICE_LEN, USBIP_INTERFACE_LEN, USBIP_VERSION,
};

#[inline]
pub(crate) fn normalized_iso_count(raw: u32, limits: &CodecLimits) -> Result<usize, ProtocolError> {
    if raw == 0 || raw == ISO_PACKETS_NONE_SENTINEL {
        return Ok(0);
    }
    if raw > limits.max_iso_packets {
        return Err(ProtocolError::TooManyIsoPackets {
            count: raw,
            limit: limits.max_iso_packets,
        });
    }
    Ok(raw as usize)
}

/// Encode a 312-byte `UsbIpDevice` into `dst`.
pub fn encode_usbip_device(dev: &UsbIpDevice, dst: &mut BytesMut) {
    dst.reserve(USBIP_DEVICE_LEN);
    dst.put_slice(&dev.path);
    dst.put_slice(&dev.busid);
    dst.put_u32(dev.busnum);
    dst.put_u32(dev.devnum);
    dst.put_u32(dev.speed);
    dst.put_u16(dev.id_vendor);
    dst.put_u16(dev.id_product);
    dst.put_u16(dev.bcd_device);
    dst.put_u8(dev.b_device_class);
    dst.put_u8(dev.b_device_sub_class);
    dst.put_u8(dev.b_device_protocol);
    dst.put_u8(dev.b_configuration_value);
    dst.put_u8(dev.b_num_configurations);
    dst.put_u8(dev.b_num_interfaces);
}

/// Decode a 312-byte `UsbIpDevice` from a slice of at least 312 bytes.
pub fn decode_usbip_device(mut buf: &[u8]) -> Result<UsbIpDevice, ProtocolError> {
    if buf.len() < USBIP_DEVICE_LEN {
        return Err(ProtocolError::UnexpectedEof);
    }
    let mut path = [0u8; PATH_LEN];
    buf.copy_to_slice(&mut path);
    let mut busid = [0u8; BUSID_LEN];
    buf.copy_to_slice(&mut busid);
    let busnum = buf.get_u32();
    let devnum = buf.get_u32();
    let speed = buf.get_u32();
    let id_vendor = buf.get_u16();
    let id_product = buf.get_u16();
    let bcd_device = buf.get_u16();
    let b_device_class = buf.get_u8();
    let b_device_sub_class = buf.get_u8();
    let b_device_protocol = buf.get_u8();
    let b_configuration_value = buf.get_u8();
    let b_num_configurations = buf.get_u8();
    let b_num_interfaces = buf.get_u8();

    Ok(UsbIpDevice {
        path,
        busid,
        busnum,
        devnum,
        speed,
        id_vendor,
        id_product,
        bcd_device,
        b_device_class,
        b_device_sub_class,
        b_device_protocol,
        b_configuration_value,
        b_num_configurations,
        b_num_interfaces,
    })
}

/// Encode a 4-byte `UsbIpInterface` into `dst`.
pub fn encode_usbip_interface(intf: &UsbIpInterface, dst: &mut BytesMut) {
    dst.reserve(USBIP_INTERFACE_LEN);
    dst.put_u8(intf.b_interface_class);
    dst.put_u8(intf.b_interface_sub_class);
    dst.put_u8(intf.b_interface_protocol);
    dst.put_u8(intf.padding);
}

/// Decode a 4-byte `UsbIpInterface` from a slice of at least 4 bytes.
pub fn decode_usbip_interface(mut buf: &[u8]) -> Result<UsbIpInterface, ProtocolError> {
    if buf.len() < USBIP_INTERFACE_LEN {
        return Err(ProtocolError::UnexpectedEof);
    }
    Ok(UsbIpInterface {
        b_interface_class: buf.get_u8(),
        b_interface_sub_class: buf.get_u8(),
        b_interface_protocol: buf.get_u8(),
        padding: buf.get_u8(),
    })
}

/// Encode a 16-byte `IsoPacketDescriptor` into `dst`.
pub fn encode_iso_descriptor(desc: &IsoPacketDescriptor, dst: &mut BytesMut) {
    dst.reserve(ISO_DESCRIPTOR_LEN);
    dst.put_u32(desc.offset);
    dst.put_u32(desc.length);
    dst.put_u32(desc.actual_length);
    dst.put_i32(desc.status);
}

/// Decode a 16-byte `IsoPacketDescriptor` from a slice of at least 16 bytes.
pub fn decode_iso_descriptor(mut buf: &[u8]) -> Result<IsoPacketDescriptor, ProtocolError> {
    if buf.len() < ISO_DESCRIPTOR_LEN {
        return Err(ProtocolError::UnexpectedEof);
    }
    Ok(IsoPacketDescriptor {
        offset: buf.get_u32(),
        length: buf.get_u32(),
        actual_length: buf.get_u32(),
        status: buf.get_i32(),
    })
}

/// Encode an `OpRequest` into `dst`.
pub fn encode_op_request(req: &OpRequest, dst: &mut BytesMut) -> Result<(), ProtocolError> {
    match req {
        OpRequest::DevList => {
            dst.reserve(OP_HEADER_LEN);
            dst.put_u16(USBIP_VERSION);
            dst.put_u16(opcode::OP_REQ_DEVLIST);
            dst.put_u32(op_status::ST_OK);
        }
        OpRequest::Import { busid } => {
            dst.reserve(OP_HEADER_LEN + BUSID_LEN);
            dst.put_u16(USBIP_VERSION);
            dst.put_u16(opcode::OP_REQ_IMPORT);
            dst.put_u32(op_status::ST_OK);
            dst.put_slice(busid);
        }
    }
    Ok(())
}

/// Encode an `OpReply` into `dst`.
pub fn encode_op_reply(rep: &OpReply, dst: &mut BytesMut) -> Result<(), ProtocolError> {
    match rep {
        OpReply::DevList { status, devices } => {
            if *status != op_status::ST_OK {
                dst.reserve(OP_HEADER_LEN);
                dst.put_u16(USBIP_VERSION);
                dst.put_u16(opcode::OP_REP_DEVLIST);
                dst.put_u32(*status);
                return Ok(());
            }
            let total_ifaces: usize = devices.iter().map(|d| d.interfaces.len()).sum();
            dst.reserve(
                OP_HEADER_LEN
                    + 4
                    + devices.len() * USBIP_DEVICE_LEN
                    + total_ifaces * USBIP_INTERFACE_LEN,
            );
            dst.put_u16(USBIP_VERSION);
            dst.put_u16(opcode::OP_REP_DEVLIST);
            dst.put_u32(op_status::ST_OK);
            let ndev = u32::try_from(devices.len())
                .map_err(|_| ProtocolError::InvalidFrame("too many devices".into()))?;
            dst.put_u32(ndev);
            for entry in devices {
                let mut dev = entry.device.clone();
                if entry.interfaces.len() > u8::MAX as usize {
                    return Err(ProtocolError::InvalidFrame(
                        "device has more than 255 interfaces".into(),
                    ));
                }
                dev.b_num_interfaces = entry.interfaces.len() as u8;
                encode_usbip_device(&dev, dst);
                for intf in &entry.interfaces {
                    encode_usbip_interface(intf, dst);
                }
            }
            Ok(())
        }
        OpReply::Import { status, device } => {
            if *status != op_status::ST_OK {
                dst.reserve(OP_HEADER_LEN);
                dst.put_u16(USBIP_VERSION);
                dst.put_u16(opcode::OP_REP_IMPORT);
                dst.put_u32(*status);
                return Ok(());
            }
            let dev = device.as_deref().ok_or_else(|| {
                ProtocolError::InvalidFrame("OP_REP_IMPORT with ST_OK must include device".into())
            })?;
            dst.reserve(OP_HEADER_LEN + USBIP_DEVICE_LEN);
            dst.put_u16(USBIP_VERSION);
            dst.put_u16(opcode::OP_REP_IMPORT);
            dst.put_u32(op_status::ST_OK);
            encode_usbip_device(dev, dst);
            Ok(())
        }
    }
}

/// Try to decode an `OpRequest` from `src`. Returns `Ok(None)` if more bytes are needed.
pub fn decode_op_request_from_buf(src: &mut BytesMut) -> Result<Option<OpRequest>, ProtocolError> {
    if src.len() < OP_HEADER_LEN {
        return Ok(None);
    }
    let version = u16::from_be_bytes([src[0], src[1]]);
    if version != USBIP_VERSION {
        return Err(ProtocolError::UnsupportedVersion(version));
    }
    let code = u16::from_be_bytes([src[2], src[3]]);
    match code {
        opcode::OP_REQ_DEVLIST => {
            src.advance(OP_HEADER_LEN);
            Ok(Some(OpRequest::DevList))
        }
        opcode::OP_REQ_IMPORT => {
            let total = OP_HEADER_LEN + BUSID_LEN;
            if src.len() < total {
                src.reserve(total - src.len());
                return Ok(None);
            }
            src.advance(OP_HEADER_LEN);
            let mut busid = [0u8; BUSID_LEN];
            src.copy_to_slice(&mut busid);
            Ok(Some(OpRequest::Import { busid }))
        }
        opcode::OP_REP_DEVLIST | opcode::OP_REP_IMPORT => {
            Err(ProtocolError::UnexpectedOpCode(code))
        }
        other => Err(ProtocolError::UnknownOpCode(other)),
    }
}

/// Try to decode an `OpReply` from `src`. Returns `Ok(None)` if more bytes are needed.
pub fn decode_op_reply_from_buf(
    src: &mut BytesMut,
    limits: &CodecLimits,
) -> Result<Option<OpReply>, ProtocolError> {
    if src.len() < OP_HEADER_LEN {
        return Ok(None);
    }
    let version = u16::from_be_bytes([src[0], src[1]]);
    if version != USBIP_VERSION {
        return Err(ProtocolError::UnsupportedVersion(version));
    }
    let code = u16::from_be_bytes([src[2], src[3]]);
    let status = u32::from_be_bytes([src[4], src[5], src[6], src[7]]);

    match code {
        opcode::OP_REP_DEVLIST => {
            if status != op_status::ST_OK {
                src.advance(OP_HEADER_LEN);
                return Ok(Some(OpReply::DevList {
                    status,
                    devices: Vec::new(),
                }));
            }
            if src.len() < OP_HEADER_LEN + 4 {
                return Ok(None);
            }
            let ndev = u32::from_be_bytes([src[8], src[9], src[10], src[11]]);
            if ndev > limits.max_devlist_devices {
                return Err(ProtocolError::TooManyDevices {
                    count: ndev,
                    limit: limits.max_devlist_devices,
                });
            }
            // Scan ahead without mutating `src` to ensure the entire frame has arrived.
            let mut cursor = OP_HEADER_LEN + 4;
            for _ in 0..ndev {
                if src.len() < cursor + USBIP_DEVICE_LEN {
                    src.reserve((cursor + USBIP_DEVICE_LEN) - src.len());
                    return Ok(None);
                }
                let n_ifaces = src[cursor + USBIP_DEVICE_LEN - 1] as usize;
                let entry_len = USBIP_DEVICE_LEN + n_ifaces * USBIP_INTERFACE_LEN;
                if src.len() < cursor + entry_len {
                    src.reserve((cursor + entry_len) - src.len());
                    return Ok(None);
                }
                cursor += entry_len;
            }
            let frame = src.split_to(cursor);
            let mut slice = &frame[OP_HEADER_LEN + 4..];
            let mut devices = Vec::with_capacity(ndev as usize);
            for _ in 0..ndev {
                let device = decode_usbip_device(slice)?;
                slice = &slice[USBIP_DEVICE_LEN..];
                let n_ifaces = device.b_num_interfaces as usize;
                let mut interfaces = Vec::with_capacity(n_ifaces);
                for _ in 0..n_ifaces {
                    interfaces.push(decode_usbip_interface(slice)?);
                    slice = &slice[USBIP_INTERFACE_LEN..];
                }
                devices.push(ExportedDevice { device, interfaces });
            }
            Ok(Some(OpReply::DevList { status, devices }))
        }
        opcode::OP_REP_IMPORT => {
            if status != op_status::ST_OK {
                src.advance(OP_HEADER_LEN);
                return Ok(Some(OpReply::Import {
                    status,
                    device: None,
                }));
            }
            let total = OP_HEADER_LEN + USBIP_DEVICE_LEN;
            if src.len() < total {
                src.reserve(total - src.len());
                return Ok(None);
            }
            let frame = src.split_to(total);
            let device = decode_usbip_device(&frame[OP_HEADER_LEN..])?;
            Ok(Some(OpReply::Import {
                status,
                device: Some(Box::new(device)),
            }))
        }
        opcode::OP_REQ_DEVLIST | opcode::OP_REQ_IMPORT => {
            Err(ProtocolError::UnexpectedOpCode(code))
        }
        other => Err(ProtocolError::UnknownOpCode(other)),
    }
}

fn encode_basic_header(h: &UrbHeaderBasic, dst: &mut BytesMut) {
    dst.put_u32(h.command);
    dst.put_u32(h.seqnum);
    dst.put_u32(h.devid);
    dst.put_u32(h.direction);
    dst.put_u32(h.ep);
}

fn decode_basic_header(buf: &[u8]) -> UrbHeaderBasic {
    UrbHeaderBasic {
        command: u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]),
        seqnum: u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]),
        devid: u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]),
        direction: u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]),
        ep: u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]),
    }
}

/// Encode a `UrbRequest` (`CMD_SUBMIT` or `CMD_UNLINK`) into `dst`.
pub fn encode_urb_request(
    req: &UrbRequest,
    dst: &mut BytesMut,
    limits: &CodecLimits,
) -> Result<(), ProtocolError> {
    match req {
        UrbRequest::CmdSubmit(cmd) => {
            let dir = UsbIpDirection::from_raw(cmd.header.direction)
                .ok_or(ProtocolError::InvalidDirection(cmd.header.direction))?;
            if cmd.transfer_buffer_length > limits.max_transfer_buffer_len {
                return Err(ProtocolError::TransferTooLarge {
                    length: cmd.transfer_buffer_length,
                    limit: limits.max_transfer_buffer_len,
                });
            }
            let iso_count = normalized_iso_count(cmd.number_of_packets, limits)?;
            if cmd.iso_packet_descriptors.len() != iso_count {
                return Err(ProtocolError::InvalidFrame(format!(
                    "CMD_SUBMIT iso_packet_descriptors len {} != number_of_packets {}",
                    cmd.iso_packet_descriptors.len(),
                    iso_count
                )));
            }
            match dir {
                UsbIpDirection::Out => {
                    if cmd.transfer_buffer.len() != cmd.transfer_buffer_length as usize {
                        return Err(ProtocolError::InvalidFrame(format!(
                            "CMD_SUBMIT OUT buffer len {} != transfer_buffer_length {}",
                            cmd.transfer_buffer.len(),
                            cmd.transfer_buffer_length
                        )));
                    }
                }
                UsbIpDirection::In => {
                    if !cmd.transfer_buffer.is_empty() {
                        return Err(ProtocolError::InvalidFrame(
                            "CMD_SUBMIT IN must not carry a transfer_buffer".into(),
                        ));
                    }
                }
            }

            let mut header = cmd.header;
            header.command = command::USBIP_CMD_SUBMIT;

            let total = URB_HEADER_LEN + cmd.transfer_buffer.len() + iso_count * ISO_DESCRIPTOR_LEN;
            dst.reserve(total);
            encode_basic_header(&header, dst);
            dst.put_u32(cmd.transfer_flags.bits());
            dst.put_u32(cmd.transfer_buffer_length);
            dst.put_u32(cmd.start_frame);
            dst.put_u32(cmd.number_of_packets);
            dst.put_u32(cmd.interval);
            dst.put_slice(&cmd.setup);
            if dir == UsbIpDirection::Out {
                dst.put_slice(&cmd.transfer_buffer);
            }
            for iso in &cmd.iso_packet_descriptors {
                encode_iso_descriptor(iso, dst);
            }
            Ok(())
        }
        UrbRequest::CmdUnlink(unlink) => {
            let mut header = unlink.header;
            header.command = command::USBIP_CMD_UNLINK;
            dst.reserve(URB_HEADER_LEN);
            encode_basic_header(&header, dst);
            dst.put_u32(unlink.unlink_seqnum);
            dst.put_bytes(0, 24);
            Ok(())
        }
    }
}

/// Encode a `UrbResponse` (`RET_SUBMIT` or `RET_UNLINK`) into `dst`.
pub fn encode_urb_response(
    resp: &UrbResponse,
    dst: &mut BytesMut,
    limits: &CodecLimits,
) -> Result<(), ProtocolError> {
    match resp {
        UrbResponse::RetSubmit(ret) => {
            if ret.actual_length > limits.max_transfer_buffer_len {
                return Err(ProtocolError::TransferTooLarge {
                    length: ret.actual_length,
                    limit: limits.max_transfer_buffer_len,
                });
            }
            if ret.transfer_buffer.len() > limits.max_transfer_buffer_len as usize {
                return Err(ProtocolError::TransferTooLarge {
                    length: ret.transfer_buffer.len() as u32,
                    limit: limits.max_transfer_buffer_len,
                });
            }
            if !ret.transfer_buffer.is_empty()
                && ret.transfer_buffer.len() != ret.actual_length as usize
            {
                return Err(ProtocolError::InvalidFrame(format!(
                    "RET_SUBMIT transfer_buffer len {} != actual_length {}",
                    ret.transfer_buffer.len(),
                    ret.actual_length
                )));
            }
            let iso_count = normalized_iso_count(ret.number_of_packets, limits)?;
            if ret.iso_packet_descriptors.len() != iso_count {
                return Err(ProtocolError::InvalidFrame(format!(
                    "RET_SUBMIT iso_packet_descriptors len {} != number_of_packets {}",
                    ret.iso_packet_descriptors.len(),
                    iso_count
                )));
            }
            let mut header = ret.header;
            header.command = command::USBIP_RET_SUBMIT;
            let total = URB_HEADER_LEN + ret.transfer_buffer.len() + iso_count * ISO_DESCRIPTOR_LEN;
            dst.reserve(total);
            encode_basic_header(&header, dst);
            dst.put_i32(ret.status);
            dst.put_u32(ret.actual_length);
            dst.put_u32(ret.start_frame);
            dst.put_u32(ret.number_of_packets);
            dst.put_u32(ret.error_count);
            dst.put_bytes(0, 8);
            if !ret.transfer_buffer.is_empty() {
                dst.put_slice(&ret.transfer_buffer);
            }
            for iso in &ret.iso_packet_descriptors {
                encode_iso_descriptor(iso, dst);
            }
            Ok(())
        }
        UrbResponse::RetUnlink(ret) => {
            let mut header = ret.header;
            header.command = command::USBIP_RET_UNLINK;
            dst.reserve(URB_HEADER_LEN);
            encode_basic_header(&header, dst);
            dst.put_i32(ret.status);
            dst.put_bytes(0, 24);
            Ok(())
        }
    }
}

/// Try to decode a `UrbRequest` from `src`. Returns `Ok(None)` if more bytes are needed.
pub fn decode_urb_request_from_buf(
    src: &mut BytesMut,
    limits: &CodecLimits,
) -> Result<Option<UrbRequest>, ProtocolError> {
    if src.len() < URB_HEADER_LEN {
        return Ok(None);
    }
    let basic = decode_basic_header(&src[..20]);
    match basic.command {
        command::USBIP_CMD_SUBMIT => {
            let dir = UsbIpDirection::from_raw(basic.direction)
                .ok_or(ProtocolError::InvalidDirection(basic.direction))?;
            let transfer_flags = UrbTransferFlags::from_bits_retain(u32::from_be_bytes([
                src[20], src[21], src[22], src[23],
            ]));
            let transfer_buffer_length = u32::from_be_bytes([src[24], src[25], src[26], src[27]]);
            if transfer_buffer_length > limits.max_transfer_buffer_len {
                return Err(ProtocolError::TransferTooLarge {
                    length: transfer_buffer_length,
                    limit: limits.max_transfer_buffer_len,
                });
            }
            let start_frame = u32::from_be_bytes([src[28], src[29], src[30], src[31]]);
            let number_of_packets = u32::from_be_bytes([src[32], src[33], src[34], src[35]]);
            let iso_count = normalized_iso_count(number_of_packets, limits)?;
            let interval = u32::from_be_bytes([src[36], src[37], src[38], src[39]]);
            let mut setup = [0u8; 8];
            setup.copy_from_slice(&src[40..48]);

            let payload_len = match dir {
                UsbIpDirection::Out => transfer_buffer_length as usize,
                UsbIpDirection::In => 0,
            };
            let iso_bytes_len = iso_count * ISO_DESCRIPTOR_LEN;
            let total_len = URB_HEADER_LEN
                .checked_add(payload_len)
                .and_then(|v| v.checked_add(iso_bytes_len))
                .ok_or_else(|| ProtocolError::InvalidFrame("URB frame size overflow".into()))?;

            if src.len() < total_len {
                src.reserve(total_len - src.len());
                return Ok(None);
            }

            src.advance(URB_HEADER_LEN);
            let transfer_buffer = if payload_len > 0 {
                src.split_to(payload_len).freeze()
            } else {
                Bytes::new()
            };
            let mut iso_packet_descriptors = Vec::with_capacity(iso_count);
            if iso_count > 0 {
                let iso_raw = src.split_to(iso_bytes_len);
                for chunk in iso_raw.as_chunks::<ISO_DESCRIPTOR_LEN>().0 {
                    iso_packet_descriptors.push(decode_iso_descriptor(chunk)?);
                }
            }
            Ok(Some(UrbRequest::CmdSubmit(UrbCmdSubmit {
                header: basic,
                transfer_flags,
                transfer_buffer_length,
                start_frame,
                number_of_packets,
                interval,
                setup,
                transfer_buffer,
                iso_packet_descriptors,
            })))
        }
        command::USBIP_CMD_UNLINK => {
            let unlink_seqnum = u32::from_be_bytes([src[20], src[21], src[22], src[23]]);
            src.advance(URB_HEADER_LEN);
            Ok(Some(UrbRequest::CmdUnlink(UrbCmdUnlink {
                header: basic,
                unlink_seqnum,
            })))
        }
        command::USBIP_RET_SUBMIT | command::USBIP_RET_UNLINK => {
            Err(ProtocolError::UnexpectedCommand(basic.command))
        }
        other => Err(ProtocolError::UnknownCommand(other)),
    }
}

/// Try to decode a `UrbResponse` from `src`.
///
/// `resolve_direction` maps a `RET_SUBMIT`'s `seqnum` to the original `CMD_SUBMIT` transfer
/// direction (`In` or `Out`), because Linux USB/IP servers zero out `basic.direction` on the wire
/// in `RET_SUBMIT` headers.
pub fn decode_urb_response_from_buf<F>(
    src: &mut BytesMut,
    limits: &CodecLimits,
    resolve_direction: F,
) -> Result<Option<UrbResponse>, ProtocolError>
where
    F: FnOnce(u32, u32) -> UsbIpDirection,
{
    if src.len() < URB_HEADER_LEN {
        return Ok(None);
    }
    let basic = decode_basic_header(&src[..20]);
    match basic.command {
        command::USBIP_RET_SUBMIT => {
            let status = i32::from_be_bytes([src[20], src[21], src[22], src[23]]);
            let actual_length = u32::from_be_bytes([src[24], src[25], src[26], src[27]]);
            if actual_length > limits.max_transfer_buffer_len {
                return Err(ProtocolError::TransferTooLarge {
                    length: actual_length,
                    limit: limits.max_transfer_buffer_len,
                });
            }
            let start_frame = u32::from_be_bytes([src[28], src[29], src[30], src[31]]);
            let number_of_packets = u32::from_be_bytes([src[32], src[33], src[34], src[35]]);
            let iso_count = normalized_iso_count(number_of_packets, limits)?;
            let error_count = u32::from_be_bytes([src[36], src[37], src[38], src[39]]);

            let dir = resolve_direction(basic.seqnum, basic.direction);
            let payload_len = match dir {
                UsbIpDirection::In => actual_length as usize,
                UsbIpDirection::Out => 0,
            };
            let iso_bytes_len = iso_count * ISO_DESCRIPTOR_LEN;
            let total_len = URB_HEADER_LEN
                .checked_add(payload_len)
                .and_then(|v| v.checked_add(iso_bytes_len))
                .ok_or_else(|| ProtocolError::InvalidFrame("URB frame size overflow".into()))?;

            if src.len() < total_len {
                src.reserve(total_len - src.len());
                return Ok(None);
            }

            src.advance(URB_HEADER_LEN);
            let transfer_buffer = if payload_len > 0 {
                src.split_to(payload_len).freeze()
            } else {
                Bytes::new()
            };
            let mut iso_packet_descriptors = Vec::with_capacity(iso_count);
            if iso_count > 0 {
                let iso_raw = src.split_to(iso_bytes_len);
                for chunk in iso_raw.as_chunks::<ISO_DESCRIPTOR_LEN>().0 {
                    iso_packet_descriptors.push(decode_iso_descriptor(chunk)?);
                }
            }
            Ok(Some(UrbResponse::RetSubmit(UrbRetSubmit {
                header: basic,
                status,
                actual_length,
                start_frame,
                number_of_packets,
                error_count,
                transfer_buffer,
                iso_packet_descriptors,
            })))
        }
        command::USBIP_RET_UNLINK => {
            let status = i32::from_be_bytes([src[20], src[21], src[22], src[23]]);
            src.advance(URB_HEADER_LEN);
            Ok(Some(UrbResponse::RetUnlink(UrbRetUnlink {
                header: basic,
                status,
            })))
        }
        command::USBIP_CMD_SUBMIT | command::USBIP_CMD_UNLINK => {
            Err(ProtocolError::UnexpectedCommand(basic.command))
        }
        other => Err(ProtocolError::UnknownCommand(other)),
    }
}
