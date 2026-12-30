use bytes::{BufMut, Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use tailcable_usbip_proto::{
    command, decode_iso_descriptor, decode_usbip_device, decode_usbip_interface,
    encode_iso_descriptor, encode_usbip_device, encode_usbip_interface, op_status, opcode,
    read_op_reply, read_op_request, read_urb_request, read_urb_response, urb_status,
    write_op_reply, write_op_request, write_urb_request, write_urb_response, CodecLimits,
    ExportedDevice, IsoPacketDescriptor, OpClientCodec, OpReply, OpRequest, OpServerCodec,
    ProtocolError, SetupPacket, UrbClientCodec, UrbCmdSubmit, UrbCmdUnlink, UrbHeaderBasic,
    UrbRequest, UrbResponse, UrbRetSubmit, UrbRetUnlink, UrbServerCodec, UrbTransferFlags,
    UsbIpDevice, UsbIpDirection, UsbIpInterface, UsbIpSpeed, BUSID_LEN, ISO_DESCRIPTOR_LEN,
    ISO_PACKETS_NONE_SENTINEL, OP_HEADER_LEN, OP_REQ_IMPORT_LEN, PATH_LEN, URB_HEADER_LEN,
    USBIP_DEVICE_LEN, USBIP_INTERFACE_LEN, USBIP_VERSION,
};
use tokio::io::AsyncWriteExt;
use tokio_util::codec::{Decoder, Encoder, Framed};

fn sample_adb_device() -> UsbIpDevice {
    let mut dev = UsbIpDevice {
        busnum: 2,
        devnum: 7,
        speed: UsbIpSpeed::Super.as_raw(),
        id_vendor: 0x18d1,
        id_product: 0x4ee7,
        bcd_device: 0x0440,
        b_device_class: 0x00,
        b_device_sub_class: 0x00,
        b_device_protocol: 0x00,
        b_configuration_value: 1,
        b_num_configurations: 1,
        b_num_interfaces: 2,
        ..Default::default()
    };
    dev.set_path("/sys/devices/pci0000:00/0000:00:14.0/usb2/2-3");
    dev.set_busid("2-3");
    dev
}

#[test]
fn test_exact_wire_sizes_and_offsets() {
    assert_eq!(OP_HEADER_LEN, 8);
    assert_eq!(PATH_LEN, 256);
    assert_eq!(BUSID_LEN, 32);
    assert_eq!(OP_REQ_IMPORT_LEN, 40);
    assert_eq!(USBIP_DEVICE_LEN, 312);
    assert_eq!(USBIP_INTERFACE_LEN, 4);
    assert_eq!(URB_HEADER_LEN, 48);
    assert_eq!(ISO_DESCRIPTOR_LEN, 16);

    // 312-byte UsbIpDevice exact field offsets
    let dev = sample_adb_device();
    let mut buf = BytesMut::new();
    encode_usbip_device(&dev, &mut buf);
    assert_eq!(buf.len(), 312);

    // path at 0..256
    assert_eq!(&buf[..45], b"/sys/devices/pci0000:00/0000:00:14.0/usb2/2-3");
    assert!(buf[45..256].iter().all(|&b| b == 0));
    // busid at 256..288
    assert_eq!(&buf[256..259], b"2-3");
    assert!(buf[259..288].iter().all(|&b| b == 0));
    // busnum (u32 BE) at 288..292
    assert_eq!(&buf[288..292], &2u32.to_be_bytes());
    // devnum (u32 BE) at 292..296
    assert_eq!(&buf[292..296], &7u32.to_be_bytes());
    // speed (u32 BE) at 296..300
    assert_eq!(&buf[296..300], &5u32.to_be_bytes());
    // idVendor, idProduct, bcdDevice (u16 BE) at 300..306
    assert_eq!(&buf[300..302], &[0x18, 0xd1]);
    assert_eq!(&buf[302..304], &[0x4e, 0xe7]);
    assert_eq!(&buf[304..306], &[0x04, 0x40]);
    // 6 single-byte fields at 306..312
    assert_eq!(&buf[306..312], &[0x00, 0x00, 0x00, 0x01, 0x01, 0x02]);

    let decoded = decode_usbip_device(&buf).unwrap();
    assert_eq!(decoded, dev);
    assert_eq!(decoded.busid_str(), "2-3");
    assert_eq!(
        decoded.path_str(),
        "/sys/devices/pci0000:00/0000:00:14.0/usb2/2-3"
    );
    assert_eq!(decoded.devid(), (2 << 16) | 7);

    // 4-byte UsbIpInterface
    let intf = UsbIpInterface::new(0xff, 0x42, 0x01);
    let mut ibuf = BytesMut::new();
    encode_usbip_interface(&intf, &mut ibuf);
    assert_eq!(ibuf.len(), 4);
    assert_eq!(&ibuf[..], &[0xff, 0x42, 0x01, 0x00]);
    assert_eq!(decode_usbip_interface(&ibuf).unwrap(), intf);

    // 16-byte IsoPacketDescriptor
    let iso = IsoPacketDescriptor {
        offset: 512,
        length: 256,
        actual_length: 240,
        status: -71,
    };
    let mut isobuf = BytesMut::new();
    encode_iso_descriptor(&iso, &mut isobuf);
    assert_eq!(isobuf.len(), 16);
    assert_eq!(&isobuf[0..4], &512u32.to_be_bytes());
    assert_eq!(&isobuf[4..8], &256u32.to_be_bytes());
    assert_eq!(&isobuf[8..12], &240u32.to_be_bytes());
    assert_eq!(&isobuf[12..16], &(-71i32).to_be_bytes());
    assert_eq!(decode_iso_descriptor(&isobuf).unwrap(), iso);
}

#[test]
fn test_urb_transfer_flags_and_setup_packet() {
    assert_eq!(UrbTransferFlags::SHORT_NOT_OK.bits(), 0x0001);
    assert_eq!(UrbTransferFlags::ISO_ASAP.bits(), 0x0002);
    assert_eq!(UrbTransferFlags::ZERO_PACKET.bits(), 0x0040);

    // Unknown high bits must be preserved via from_bits_retain.
    let raw = 0x8000_0041;
    let flags = UrbTransferFlags::from_bits_retain(raw);
    assert!(flags.contains(UrbTransferFlags::SHORT_NOT_OK));
    assert!(flags.contains(UrbTransferFlags::ZERO_PACKET));
    assert_eq!(flags.bits(), raw);

    // GET_DESCRIPTOR (Device, index 0, lang 0, len 18)
    let setup = SetupPacket {
        bm_request_type: 0x80,
        b_request: 0x06,
        w_value: 0x0100,
        w_index: 0x0000,
        w_length: 18,
    };
    let wire = setup.to_bytes();
    assert_eq!(wire, [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x12, 0x00]);
    let parsed = SetupPacket::from_bytes(wire);
    assert_eq!(parsed, setup);
    assert_eq!(parsed.direction(), UsbIpDirection::In);
    assert_eq!(parsed.request_type(), 0);
    assert_eq!(parsed.recipient(), 0);
}

#[test]
fn test_management_codec_roundtrips_and_exact_sizes() {
    let mut client = OpClientCodec::new();
    let mut server = OpServerCodec::new();
    let mut wire = BytesMut::new();

    // OP_REQ_DEVLIST -> exact 8 bytes
    client.encode(OpRequest::DevList, &mut wire).unwrap();
    assert_eq!(wire.len(), 8);
    assert_eq!(&wire[..], &[0x01, 0x11, 0x80, 0x05, 0x00, 0x00, 0x00, 0x00]);
    assert_eq!(server.decode(&mut wire).unwrap(), Some(OpRequest::DevList));
    assert!(wire.is_empty());

    // OP_REP_DEVLIST with 2 devices (2 ifaces and 1 iface) -> 8 + 4 + (312+8) + (312+4) = 648 bytes
    let dev1 = sample_adb_device();
    let mut dev2 = sample_adb_device();
    dev2.set_busid("1-3");
    dev2.id_product = 0x4ee0;
    dev2.b_num_interfaces = 1;
    let rep = OpReply::devlist_ok(vec![
        ExportedDevice {
            device: dev1.clone(),
            interfaces: vec![
                UsbIpInterface::new(0xff, 0x42, 0x01),
                UsbIpInterface::new(0x02, 0x02, 0x01),
            ],
        },
        ExportedDevice {
            device: dev2,
            interfaces: vec![UsbIpInterface::new(0xff, 0x42, 0x03)],
        },
    ]);
    server.encode(rep.clone(), &mut wire).unwrap();
    assert_eq!(wire.len(), 8 + 4 + (312 + 8) + (312 + 4));
    assert_eq!(client.decode(&mut wire).unwrap(), Some(rep));
    assert!(wire.is_empty());

    // OP_REP_DEVLIST error -> exact 8 bytes
    let rep_err = OpReply::devlist_err(op_status::ST_NA);
    server.encode(rep_err.clone(), &mut wire).unwrap();
    assert_eq!(wire.len(), 8);
    assert_eq!(client.decode(&mut wire).unwrap(), Some(rep_err));

    // OP_REQ_IMPORT -> exact 40 bytes
    let import_req = OpRequest::import("2-3");
    client.encode(import_req.clone(), &mut wire).unwrap();
    assert_eq!(wire.len(), 40);
    assert_eq!(&wire[0..8], &[0x01, 0x11, 0x80, 0x03, 0, 0, 0, 0]);
    assert_eq!(&wire[8..11], b"2-3");
    assert_eq!(server.decode(&mut wire).unwrap(), Some(import_req));

    // OP_REP_IMPORT OK -> exact 320 bytes (no interfaces!)
    let import_ok = OpReply::import_ok(dev1);
    server.encode(import_ok.clone(), &mut wire).unwrap();
    assert_eq!(wire.len(), 320);
    assert_eq!(client.decode(&mut wire).unwrap(), Some(import_ok));

    // OP_REP_IMPORT error -> exact 8 bytes
    let import_err = OpReply::import_err(op_status::ST_NODEV);
    server.encode(import_err.clone(), &mut wire).unwrap();
    assert_eq!(wire.len(), 8);
    assert_eq!(client.decode(&mut wire).unwrap(), Some(import_err));
}

#[test]
fn test_urb_codec_roundtrips_zlp_iso_unlink() {
    let mut client = UrbClientCodec::new();
    let mut server = UrbServerCodec::new();
    let mut c2s = BytesMut::new();
    let mut s2c = BytesMut::new();

    // 1. Bulk OUT with URB_ZERO_PACKET (exact 512 bytes)
    let payload = Bytes::from(vec![0xAB; 512]);
    let cmd_out = UrbRequest::CmdSubmit(UrbCmdSubmit {
        header: UrbHeaderBasic::cmd_submit(1, 0x0002_0007, UsbIpDirection::Out, 1),
        transfer_flags: UrbTransferFlags::ZERO_PACKET,
        transfer_buffer_length: 512,
        start_frame: 0,
        number_of_packets: 0,
        interval: 0,
        setup: [0; 8],
        transfer_buffer: payload.clone(),
        iso_packet_descriptors: Vec::new(),
    });
    client.encode(cmd_out.clone(), &mut c2s).unwrap();
    assert_eq!(c2s.len(), 48 + 512);
    // Verify transfer_flags big-endian at bytes 20..24
    assert_eq!(&c2s[20..24], &0x0000_0040u32.to_be_bytes());
    assert_eq!(server.decode(&mut c2s).unwrap(), Some(cmd_out));

    // RET_SUBMIT for OUT has actual_length = 512, wire size = exact 48 bytes!
    let ret_out = UrbResponse::RetSubmit(UrbRetSubmit::ok_out(1, 512));
    server.encode(ret_out.clone(), &mut s2c).unwrap();
    assert_eq!(s2c.len(), 48);
    assert_eq!(client.decode(&mut s2c).unwrap(), Some(ret_out));

    // 2. Bulk IN with 0xffff_ffff non-ISO sentinel
    let cmd_in = UrbRequest::CmdSubmit(UrbCmdSubmit {
        header: UrbHeaderBasic::cmd_submit(2, 0x0002_0007, UsbIpDirection::In, 1),
        transfer_flags: UrbTransferFlags::SHORT_NOT_OK,
        transfer_buffer_length: 1024,
        start_frame: 0,
        number_of_packets: ISO_PACKETS_NONE_SENTINEL,
        interval: 0,
        setup: [0; 8],
        transfer_buffer: Bytes::new(),
        iso_packet_descriptors: Vec::new(),
    });
    client.encode(cmd_in.clone(), &mut c2s).unwrap();
    assert_eq!(c2s.len(), 48);
    assert_eq!(server.decode(&mut c2s).unwrap(), Some(cmd_in));

    // RET_SUBMIT for IN carries actual_length bytes
    let in_data = Bytes::from_static(b"FASTBOOT_OKAY");
    let ret_in = UrbResponse::RetSubmit(UrbRetSubmit::ok_in(2, in_data.clone()));
    server.encode(ret_in.clone(), &mut s2c).unwrap();
    assert_eq!(s2c.len(), 48 + in_data.len());
    assert_eq!(client.decode(&mut s2c).unwrap(), Some(ret_in));

    // 3. ISO IN with 2 IsoPacketDescriptors
    let iso_descs = vec![
        IsoPacketDescriptor {
            offset: 0,
            length: 128,
            actual_length: 128,
            status: 0,
        },
        IsoPacketDescriptor {
            offset: 128,
            length: 128,
            actual_length: 64,
            status: 0,
        },
    ];
    let cmd_iso = UrbRequest::CmdSubmit(UrbCmdSubmit {
        header: UrbHeaderBasic::cmd_submit(3, 0x0002_0007, UsbIpDirection::In, 2),
        transfer_flags: UrbTransferFlags::ISO_ASAP,
        transfer_buffer_length: 256,
        start_frame: 100,
        number_of_packets: 2,
        interval: 1,
        setup: [0; 8],
        transfer_buffer: Bytes::new(),
        iso_packet_descriptors: iso_descs.clone(),
    });
    client.encode(cmd_iso.clone(), &mut c2s).unwrap();
    assert_eq!(c2s.len(), 48 + 2 * 16);
    assert_eq!(server.decode(&mut c2s).unwrap(), Some(cmd_iso));

    let ret_iso = UrbResponse::RetSubmit(UrbRetSubmit {
        header: UrbHeaderBasic::ret_submit(3),
        status: 0,
        actual_length: 192,
        start_frame: 100,
        number_of_packets: 2,
        error_count: 0,
        transfer_buffer: Bytes::from(vec![0x55; 192]),
        iso_packet_descriptors: iso_descs,
    });
    server.encode(ret_iso.clone(), &mut s2c).unwrap();
    assert_eq!(s2c.len(), 48 + 192 + 2 * 16);
    assert_eq!(client.decode(&mut s2c).unwrap(), Some(ret_iso));

    // 4. CMD_UNLINK & RET_UNLINK (-ECONNRESET = -104)
    let cmd_unlink = UrbRequest::CmdUnlink(UrbCmdUnlink {
        header: UrbHeaderBasic::cmd_unlink(4, 0x0002_0007, UsbIpDirection::In, 1),
        unlink_seqnum: 99,
    });
    client.encode(cmd_unlink.clone(), &mut c2s).unwrap();
    assert_eq!(c2s.len(), 48);
    assert_eq!(&c2s[20..24], &99u32.to_be_bytes());
    assert!(c2s[24..48].iter().all(|&b| b == 0));
    assert_eq!(server.decode(&mut c2s).unwrap(), Some(cmd_unlink));

    let ret_unlink = UrbResponse::RetUnlink(UrbRetUnlink::new(4, urb_status::ECONNRESET));
    server.encode(ret_unlink.clone(), &mut s2c).unwrap();
    assert_eq!(s2c.len(), 48);
    assert_eq!(&s2c[20..24], &(-104i32).to_be_bytes());
    assert_eq!(client.decode(&mut s2c).unwrap(), Some(ret_unlink));
}

#[test]
fn test_malformed_input_rejection_and_oom_caps() {
    let limits = CodecLimits {
        max_transfer_buffer_len: 1024,
        max_iso_packets: 8,
        max_devlist_devices: 4,
    };

    // Wrong version
    let mut buf = BytesMut::from(&[0x01, 0x10, 0x80, 0x05, 0, 0, 0, 0][..]);
    let mut op_srv = OpServerCodec::new();
    assert!(matches!(
        op_srv.decode(&mut buf),
        Err(ProtocolError::UnsupportedVersion(0x0110))
    ));

    // Unknown opcode
    let mut buf = BytesMut::from(&[0x01, 0x11, 0x99, 0x99, 0, 0, 0, 0][..]);
    assert!(matches!(
        op_srv.decode(&mut buf),
        Err(ProtocolError::UnknownOpCode(0x9999))
    ));

    // Unexpected reply opcode on server
    let mut buf = BytesMut::new();
    buf.put_u16(USBIP_VERSION);
    buf.put_u16(opcode::OP_REP_DEVLIST);
    buf.put_u32(0);
    assert!(matches!(
        op_srv.decode(&mut buf),
        Err(ProtocolError::UnexpectedOpCode(opcode::OP_REP_DEVLIST))
    ));

    // Too many devices in OP_REP_DEVLIST (OOM protection)
    let mut op_cli = OpClientCodec::with_limits(limits);
    let mut buf = BytesMut::new();
    buf.put_u16(USBIP_VERSION);
    buf.put_u16(opcode::OP_REP_DEVLIST);
    buf.put_u32(op_status::ST_OK);
    buf.put_u32(999_999);
    assert!(matches!(
        op_cli.decode(&mut buf),
        Err(ProtocolError::TooManyDevices {
            count: 999_999,
            limit: 4
        })
    ));

    // Oversized transfer_buffer_length in CMD_SUBMIT (OOM protection)
    let mut urb_srv = UrbServerCodec::with_limits(limits);
    let mut buf = BytesMut::new();
    buf.put_u32(command::USBIP_CMD_SUBMIT);
    buf.put_u32(1); // seqnum
    buf.put_u32(1); // devid
    buf.put_u32(0); // OUT
    buf.put_u32(1); // ep
    buf.put_u32(0); // flags
    buf.put_u32(100_000_000); // transfer_buffer_length >> 1024
    buf.put_bytes(0, 20);
    assert!(matches!(
        urb_srv.decode(&mut buf),
        Err(ProtocolError::TransferTooLarge {
            length: 100_000_000,
            limit: 1024
        })
    ));

    // Oversized number_of_packets (OOM protection, not 0xffff_ffff)
    let mut buf = BytesMut::new();
    buf.put_u32(command::USBIP_CMD_SUBMIT);
    buf.put_u32(1);
    buf.put_u32(1);
    buf.put_u32(1); // IN
    buf.put_u32(1);
    buf.put_u32(0); // flags
    buf.put_u32(64); // transfer_buffer_length
    buf.put_u32(0); // start_frame
    buf.put_u32(500); // number_of_packets >> 8
    buf.put_u32(0); // interval
    buf.put_bytes(0, 8); // setup
    assert!(matches!(
        urb_srv.decode(&mut buf),
        Err(ProtocolError::TooManyIsoPackets {
            count: 500,
            limit: 8
        })
    ));

    // Invalid direction (2)
    let mut buf = BytesMut::new();
    buf.put_u32(command::USBIP_CMD_SUBMIT);
    buf.put_u32(1);
    buf.put_u32(1);
    buf.put_u32(2); // invalid direction
    buf.put_u32(1);
    buf.put_bytes(0, 28);
    assert!(matches!(
        urb_srv.decode(&mut buf),
        Err(ProtocolError::InvalidDirection(2))
    ));

    // Unknown command
    let mut buf = BytesMut::new();
    buf.put_u32(0xDEAD_BEEF);
    buf.put_bytes(0, 44);
    assert!(matches!(
        urb_srv.decode(&mut buf),
        Err(ProtocolError::UnknownCommand(0xDEAD_BEEF))
    ));

    // Truncated EOF
    let mut buf = BytesMut::from(&[0x01, 0x11, 0x80][..]);
    assert!(matches!(
        op_srv.decode_eof(&mut buf),
        Err(ProtocolError::UnexpectedEof)
    ));
}

#[test]
fn test_byte_by_byte_fragmented_streaming_decode() {
    let mut client = UrbClientCodec::new();
    let mut server = UrbServerCodec::new();

    let cmd = UrbRequest::CmdSubmit(UrbCmdSubmit {
        header: UrbHeaderBasic::cmd_submit(42, 0x0001_0002, UsbIpDirection::Out, 1),
        transfer_flags: UrbTransferFlags::ZERO_PACKET,
        transfer_buffer_length: 16,
        start_frame: 0,
        number_of_packets: 1,
        interval: 0,
        setup: [0; 8],
        transfer_buffer: Bytes::from_static(b"0123456789abcdef"),
        iso_packet_descriptors: vec![IsoPacketDescriptor {
            offset: 0,
            length: 16,
            actual_length: 0,
            status: 0,
        }],
    });

    let mut full = BytesMut::new();
    client.encode(cmd.clone(), &mut full).unwrap();
    assert_eq!(full.len(), 48 + 16 + 16);

    let mut trickle = BytesMut::new();
    for (i, &byte) in full.iter().enumerate() {
        trickle.put_u8(byte);
        let decoded = server.decode(&mut trickle).unwrap();
        if i + 1 < full.len() {
            assert!(decoded.is_none(), "unexpected early decode at byte {i}");
        } else {
            assert_eq!(decoded, Some(cmd.clone()));
        }
    }
    assert!(trickle.is_empty());
}

#[tokio::test]
async fn test_async_helpers_and_pipelined_import_to_urb_handoff() {
    let (mut client_io, mut server_io) = tokio::io::duplex(4096);
    let limits = CodecLimits::default();
    let dev = sample_adb_device();

    // Client writes OP_REQ_IMPORT and immediately pipelines a CMD_SUBMIT before waiting for reply.
    let cmd = UrbRequest::CmdSubmit(UrbCmdSubmit {
        header: UrbHeaderBasic::cmd_submit(7, dev.devid(), UsbIpDirection::Out, 1),
        transfer_flags: UrbTransferFlags::empty(),
        transfer_buffer_length: 5,
        start_frame: 0,
        number_of_packets: 0,
        interval: 0,
        setup: [0; 8],
        transfer_buffer: Bytes::from_static(b"hello"),
        iso_packet_descriptors: Vec::new(),
    });

    let dev_clone = dev.clone();
    let cmd_clone = cmd.clone();
    let server_task = tokio::spawn(async move {
        let req = read_op_request(&mut server_io).await.unwrap();
        assert_eq!(req.import_busid_str().as_deref(), Some("2-3"));

        write_op_reply(&mut server_io, &OpReply::import_ok(dev_clone))
            .await
            .unwrap();

        // Now hand off stream directly to Framed<_, UrbServerCodec> — pipelined CMD_SUBMIT must be intact!
        let mut framed = Framed::new(server_io, UrbServerCodec::new());
        let received = framed.next().await.unwrap().unwrap();
        assert_eq!(received, cmd_clone);

        framed
            .send(UrbResponse::RetSubmit(UrbRetSubmit::ok_out(7, 5)))
            .await
            .unwrap();
    });

    write_op_request(&mut client_io, &OpRequest::import("2-3"))
        .await
        .unwrap();
    write_urb_request(&mut client_io, &cmd, &limits)
        .await
        .unwrap();

    let reply = read_op_reply(&mut client_io, &limits).await.unwrap();
    assert_eq!(reply, OpReply::import_ok(dev));

    let urb_resp = read_urb_response(&mut client_io, &limits, |_| UsbIpDirection::Out)
        .await
        .unwrap();
    assert_eq!(urb_resp, UrbResponse::RetSubmit(UrbRetSubmit::ok_out(7, 5)));

    client_io.shutdown().await.unwrap();
    server_task.await.unwrap();
}

#[tokio::test]
async fn test_direct_async_urb_read_write_helpers() {
    let (mut client_io, mut server_io) = tokio::io::duplex(4096);
    let limits = CodecLimits::default();

    let cmd_in = UrbRequest::CmdSubmit(UrbCmdSubmit {
        header: UrbHeaderBasic::cmd_submit(11, 0x0002_0007, UsbIpDirection::In, 1),
        transfer_flags: UrbTransferFlags::empty(),
        transfer_buffer_length: 64,
        start_frame: 0,
        number_of_packets: 0,
        interval: 0,
        setup: [0; 8],
        transfer_buffer: Bytes::new(),
        iso_packet_descriptors: Vec::new(),
    });
    let cmd_unlink = UrbRequest::CmdUnlink(UrbCmdUnlink {
        header: UrbHeaderBasic::cmd_unlink(12, 0x0002_0007, UsbIpDirection::In, 1),
        unlink_seqnum: 11,
    });

    let cmd_in_clone = cmd_in.clone();
    let cmd_unlink_clone = cmd_unlink.clone();
    let server = tokio::spawn(async move {
        let r1 = read_urb_request(&mut server_io, &limits).await.unwrap();
        assert_eq!(r1, cmd_in_clone);
        let r2 = read_urb_request(&mut server_io, &limits).await.unwrap();
        assert_eq!(r2, cmd_unlink_clone);

        write_urb_response(
            &mut server_io,
            &UrbResponse::RetSubmit(UrbRetSubmit::ok_in(11, Bytes::from_static(b"OKAY"))),
            &limits,
        )
        .await
        .unwrap();
        write_urb_response(
            &mut server_io,
            &UrbResponse::RetUnlink(UrbRetUnlink::new(12, 0)),
            &limits,
        )
        .await
        .unwrap();
    });

    write_urb_request(&mut client_io, &cmd_in, &limits)
        .await
        .unwrap();
    write_urb_request(&mut client_io, &cmd_unlink, &limits)
        .await
        .unwrap();

    let resp1 = read_urb_response(&mut client_io, &limits, |_| UsbIpDirection::In)
        .await
        .unwrap();
    assert_eq!(
        resp1,
        UrbResponse::RetSubmit(UrbRetSubmit::ok_in(11, Bytes::from_static(b"OKAY")))
    );
    let resp2 = read_urb_response(&mut client_io, &limits, |_| UsbIpDirection::In)
        .await
        .unwrap();
    assert_eq!(resp2, UrbResponse::RetUnlink(UrbRetUnlink::new(12, 0)));

    client_io.shutdown().await.unwrap();
    server.await.unwrap();
}
