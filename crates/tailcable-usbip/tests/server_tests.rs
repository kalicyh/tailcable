use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tailcable_usbip::mock::{
    MockFlashConfig, MockFlashDeviceBackend, MockPhoneMode, ReenumerationEvent, MOCK_ADB_PID,
    MOCK_ANDROID_VID, MOCK_EP_BULK_IN, MOCK_FASTBOOT_PID,
};
use tailcable_usbip::{
    align_in_length, intercept_ep0_standard_request, should_send_zlp, DeviceRegistry,
    StandardControlAction, UsbDeviceBackend, UsbIpServerSession,
};
use tailcable_usbip_proto::{
    op_status, read_op_reply, urb_status, write_op_request, CodecLimits, OpReply, OpRequest,
    SetupPacket, UrbClientCodec, UrbCmdSubmit, UrbCmdUnlink, UrbHeaderBasic, UrbRequest,
    UrbResponse, UrbTransferFlags, UsbIpDirection, UsbIpSpeed,
};
use tokio::io::DuplexStream;
use tokio_util::codec::Framed;

fn make_control_in(seqnum: u32, devid: u32, setup: SetupPacket) -> UrbRequest {
    UrbRequest::CmdSubmit(UrbCmdSubmit {
        header: UrbHeaderBasic::cmd_submit(seqnum, devid, UsbIpDirection::In, 0),
        transfer_flags: UrbTransferFlags::empty(),
        transfer_buffer_length: u32::from(setup.w_length),
        start_frame: 0,
        number_of_packets: 0,
        interval: 0,
        setup: setup.to_bytes(),
        transfer_buffer: Bytes::new(),
        iso_packet_descriptors: Vec::new(),
    })
}

fn make_control_out(seqnum: u32, devid: u32, setup: SetupPacket, data: Bytes) -> UrbRequest {
    UrbRequest::CmdSubmit(UrbCmdSubmit {
        header: UrbHeaderBasic::cmd_submit(seqnum, devid, UsbIpDirection::Out, 0),
        transfer_flags: UrbTransferFlags::empty(),
        transfer_buffer_length: data.len() as u32,
        start_frame: 0,
        number_of_packets: 0,
        interval: 0,
        setup: setup.to_bytes(),
        transfer_buffer: data,
        iso_packet_descriptors: Vec::new(),
    })
}

fn make_bulk_out(
    seqnum: u32,
    devid: u32,
    ep: u32,
    data: Bytes,
    flags: UrbTransferFlags,
) -> UrbRequest {
    UrbRequest::CmdSubmit(UrbCmdSubmit {
        header: UrbHeaderBasic::cmd_submit(seqnum, devid, UsbIpDirection::Out, ep),
        transfer_flags: flags,
        transfer_buffer_length: data.len() as u32,
        start_frame: 0,
        number_of_packets: 0,
        interval: 0,
        setup: [0; 8],
        transfer_buffer: data,
        iso_packet_descriptors: Vec::new(),
    })
}

fn make_bulk_in(
    seqnum: u32,
    devid: u32,
    ep: u32,
    length: u32,
    flags: UrbTransferFlags,
) -> UrbRequest {
    UrbRequest::CmdSubmit(UrbCmdSubmit {
        header: UrbHeaderBasic::cmd_submit(seqnum, devid, UsbIpDirection::In, ep),
        transfer_flags: flags,
        transfer_buffer_length: length,
        start_frame: 0,
        number_of_packets: 0,
        interval: 0,
        setup: [0; 8],
        transfer_buffer: Bytes::new(),
        iso_packet_descriptors: Vec::new(),
    })
}

async fn import_device(
    registry: Arc<DeviceRegistry>,
    busid: &str,
) -> (
    Framed<DuplexStream, UrbClientCodec>,
    u32,
    tokio::task::JoinHandle<()>,
) {
    let (mut client_io, server_io) = tokio::io::duplex(64 * 1024);
    let session = UsbIpServerSession::new(registry);
    let server_handle = tokio::spawn(async move {
        session.serve(server_io).await.unwrap();
    });

    write_op_request(&mut client_io, &OpRequest::import(busid))
        .await
        .unwrap();
    let reply = read_op_reply(&mut client_io, &CodecLimits::default())
        .await
        .unwrap();
    let devid = match reply {
        OpReply::Import {
            status: op_status::ST_OK,
            device: Some(dev),
        } => dev.devid(),
        other => panic!("expected ST_OK import reply, got {other:?}"),
    };

    (
        Framed::new(client_io, UrbClientCodec::new()),
        devid,
        server_handle,
    )
}

#[test]
fn test_pure_helpers_ep0_interception_zlp_and_alignment() {
    // SET_CONFIGURATION (0x00, 0x09)
    let set_cfg = SetupPacket {
        bm_request_type: 0x00,
        b_request: 0x09,
        w_value: 2,
        w_index: 0,
        w_length: 0,
    };
    assert_eq!(
        intercept_ep0_standard_request(set_cfg),
        Some(StandardControlAction::SetConfiguration { configuration: 2 })
    );

    // SET_INTERFACE (0x01, 0x0B)
    let set_intf = SetupPacket {
        bm_request_type: 0x01,
        b_request: 0x0b,
        w_value: 3,
        w_index: 1,
        w_length: 0,
    };
    assert_eq!(
        intercept_ep0_standard_request(set_intf),
        Some(StandardControlAction::SetAltSetting {
            interface: 1,
            alt_setting: 3
        })
    );

    // CLEAR_FEATURE ENDPOINT_HALT (0x02, 0x01, wValue=0)
    let clear_halt = SetupPacket {
        bm_request_type: 0x02,
        b_request: 0x01,
        w_value: 0,
        w_index: 0x81,
        w_length: 0,
    };
    assert_eq!(
        intercept_ep0_standard_request(clear_halt),
        Some(StandardControlAction::ClearHalt {
            endpoint_addr: 0x81
        })
    );

    // CLEAR_FEATURE with non-zero feature selector must NOT be treated as ENDPOINT_HALT
    let clear_other = SetupPacket {
        bm_request_type: 0x02,
        b_request: 0x01,
        w_value: 1,
        w_index: 0x81,
        w_length: 0,
    };
    assert_eq!(intercept_ep0_standard_request(clear_other), None);

    // GET_DESCRIPTOR must NOT be intercepted
    let get_desc = SetupPacket {
        bm_request_type: 0x80,
        b_request: 0x06,
        w_value: 0x0100,
        w_index: 0,
        w_length: 18,
    };
    assert_eq!(intercept_ep0_standard_request(get_desc), None);

    // ZLP boundary logic
    assert!(should_send_zlp(512, 512, true));
    assert!(should_send_zlp(1024, 512, true));
    assert!(!should_send_zlp(512, 512, false));
    assert!(!should_send_zlp(511, 512, true));
    assert!(!should_send_zlp(513, 512, true));
    assert!(!should_send_zlp(0, 512, true));

    // IN alignment for nusb
    assert_eq!(align_in_length(0, 512), 512);
    assert_eq!(align_in_length(1, 512), 512);
    assert_eq!(align_in_length(24, 512), 512);
    assert_eq!(align_in_length(512, 512), 512);
    assert_eq!(align_in_length(513, 512), 1024);
}

#[tokio::test]
async fn test_devlist_import_and_get_descriptor_over_duplex() {
    let mock = MockFlashDeviceBackend::new_adb();
    let registry = Arc::new(DeviceRegistry::new());
    registry.register(mock.clone());

    // 1. OP_REQ_DEVLIST
    {
        let (mut client_io, server_io) = tokio::io::duplex(8192);
        let session = UsbIpServerSession::new(Arc::clone(&registry));
        let srv = tokio::spawn(async move { session.serve(server_io).await.unwrap() });

        write_op_request(&mut client_io, &OpRequest::DevList)
            .await
            .unwrap();
        let rep = read_op_reply(&mut client_io, &CodecLimits::default())
            .await
            .unwrap();
        match rep {
            OpReply::DevList { status, devices } => {
                assert_eq!(status, op_status::ST_OK);
                assert_eq!(devices.len(), 1);
                assert_eq!(devices[0].device.busid_str(), "2-3");
                assert_eq!(devices[0].device.id_vendor, MOCK_ANDROID_VID);
                assert_eq!(devices[0].device.id_product, MOCK_ADB_PID);
                assert_eq!(devices[0].device.speed_enum(), UsbIpSpeed::Super);
                assert_eq!(devices[0].interfaces.len(), 1);
                assert_eq!(devices[0].interfaces[0].b_interface_class, 0xff);
                assert_eq!(devices[0].interfaces[0].b_interface_sub_class, 0x42);
                assert_eq!(devices[0].interfaces[0].b_interface_protocol, 0x01);
            }
            other => panic!("unexpected devlist reply: {other:?}"),
        }
        srv.await.unwrap();
    }

    // 2. OP_REQ_IMPORT unknown busid -> ST_NODEV
    {
        let (mut client_io, server_io) = tokio::io::duplex(8192);
        let session = UsbIpServerSession::new(Arc::clone(&registry));
        let srv = tokio::spawn(async move { session.serve(server_io).await.unwrap() });

        write_op_request(&mut client_io, &OpRequest::import("9-9"))
            .await
            .unwrap();
        let rep = read_op_reply(&mut client_io, &CodecLimits::default())
            .await
            .unwrap();
        assert_eq!(
            rep,
            OpReply::Import {
                status: op_status::ST_NODEV,
                device: None
            }
        );
        srv.await.unwrap();
    }

    // 3. OP_REQ_IMPORT valid busid + GET_DESCRIPTOR (Device, Config, String, BOS)
    let (mut framed, devid, srv) = import_device(Arc::clone(&registry), "2-3").await;

    // GET_DESCRIPTOR Device (18 bytes)
    let setup_dev = SetupPacket {
        bm_request_type: 0x80,
        b_request: 0x06,
        w_value: 0x0100,
        w_index: 0,
        w_length: 18,
    };
    framed
        .send(make_control_in(1, devid, setup_dev))
        .await
        .unwrap();
    let resp = framed.next().await.unwrap().unwrap();
    match resp {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.header.seqnum, 1);
            assert_eq!(ret.status, urb_status::OK);
            assert_eq!(ret.actual_length, 18);
            assert_eq!(ret.transfer_buffer.len(), 18);
            let vid = u16::from_le_bytes([ret.transfer_buffer[8], ret.transfer_buffer[9]]);
            let pid = u16::from_le_bytes([ret.transfer_buffer[10], ret.transfer_buffer[11]]);
            assert_eq!(vid, MOCK_ANDROID_VID);
            assert_eq!(pid, MOCK_ADB_PID);
        }
        other => panic!("unexpected response: {other:?}"),
    }

    // GET_DESCRIPTOR Configuration (39 bytes)
    let setup_cfg = SetupPacket {
        bm_request_type: 0x80,
        b_request: 0x06,
        w_value: 0x0200,
        w_index: 0,
        w_length: 64,
    };
    framed
        .send(make_control_in(2, devid, setup_cfg))
        .await
        .unwrap();
    let resp = framed.next().await.unwrap().unwrap();
    match resp {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.status, urb_status::OK);
            assert_eq!(ret.actual_length, 39);
            assert_eq!(ret.transfer_buffer[1], 0x02);
        }
        other => panic!("unexpected response: {other:?}"),
    }

    // GET_DESCRIPTOR String index 3 (Serial)
    let setup_serial = SetupPacket {
        bm_request_type: 0x80,
        b_request: 0x06,
        w_value: 0x0303,
        w_index: 0x0409,
        w_length: 64,
    };
    framed
        .send(make_control_in(3, devid, setup_serial))
        .await
        .unwrap();
    let resp = framed.next().await.unwrap().unwrap();
    match resp {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.status, urb_status::OK);
            let utf16: Vec<u16> = ret.transfer_buffer[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            assert_eq!(String::from_utf16(&utf16).unwrap(), "TC-MOCK-PIXEL-01");
        }
        other => panic!("unexpected response: {other:?}"),
    }

    // GET_DESCRIPTOR BOS (type 0x0F)
    let setup_bos = SetupPacket {
        bm_request_type: 0x80,
        b_request: 0x06,
        w_value: 0x0f00,
        w_index: 0,
        w_length: 32,
    };
    framed
        .send(make_control_in(4, devid, setup_bos))
        .await
        .unwrap();
    let resp = framed.next().await.unwrap().unwrap();
    match resp {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.status, urb_status::OK);
            assert_eq!(ret.transfer_buffer[1], 0x0f);
        }
        other => panic!("unexpected response: {other:?}"),
    }

    drop(framed);
    srv.await.unwrap();
}

#[tokio::test]
async fn test_ep0_standard_request_interception_over_wire() {
    let mock = MockFlashDeviceBackend::new_adb();
    let registry = Arc::new(DeviceRegistry::new());
    registry.register(mock.clone());
    let (mut framed, devid, srv) = import_device(registry, "2-3").await;

    // SET_CONFIGURATION(2)
    framed
        .send(make_control_out(
            10,
            devid,
            SetupPacket {
                bm_request_type: 0x00,
                b_request: 0x09,
                w_value: 2,
                w_index: 0,
                w_length: 0,
            },
            Bytes::new(),
        ))
        .await
        .unwrap();
    let r = framed.next().await.unwrap().unwrap();
    assert!(matches!(r, UrbResponse::RetSubmit(ret) if ret.header.seqnum == 10 && ret.status == 0));
    assert_eq!(mock.active_configuration(), 2);

    // SET_INTERFACE(iface=0, alt=1)
    framed
        .send(make_control_out(
            11,
            devid,
            SetupPacket {
                bm_request_type: 0x01,
                b_request: 0x0b,
                w_value: 1,
                w_index: 0,
                w_length: 0,
            },
            Bytes::new(),
        ))
        .await
        .unwrap();
    let r = framed.next().await.unwrap().unwrap();
    assert!(matches!(r, UrbResponse::RetSubmit(ret) if ret.header.seqnum == 11 && ret.status == 0));
    assert_eq!(mock.alt_setting(0), 1);

    // CLEAR_FEATURE(ENDPOINT_HALT, ep=0x81)
    framed
        .send(make_control_out(
            12,
            devid,
            SetupPacket {
                bm_request_type: 0x02,
                b_request: 0x01,
                w_value: 0,
                w_index: u16::from(MOCK_EP_BULK_IN),
                w_length: 0,
            },
            Bytes::new(),
        ))
        .await
        .unwrap();
    let r = framed.next().await.unwrap().unwrap();
    assert!(matches!(r, UrbResponse::RetSubmit(ret) if ret.header.seqnum == 12 && ret.status == 0));
    assert_eq!(mock.cleared_halts(), vec![MOCK_EP_BULK_IN]);

    drop(framed);
    srv.await.unwrap();
}

#[tokio::test]
async fn test_bulk_echo_zlp_512b_boundary_and_short_not_ok() {
    let mock = MockFlashDeviceBackend::new_adb();
    let registry = Arc::new(DeviceRegistry::new());
    registry.register(mock.clone());
    let (mut framed, devid, srv) = import_device(registry, "2-3").await;

    // 1. Exact 512B Bulk OUT with URB_ZERO_PACKET -> ZLP MUST fire!
    let block_512 = Bytes::from(vec![0xA5; 512]);
    framed
        .send(make_bulk_out(
            1,
            devid,
            1,
            block_512.clone(),
            UrbTransferFlags::ZERO_PACKET,
        ))
        .await
        .unwrap();
    let r = framed.next().await.unwrap().unwrap();
    assert!(
        matches!(r, UrbResponse::RetSubmit(ret) if ret.status == 0 && ret.actual_length == 512)
    );
    assert_eq!(mock.zlp_sent_count(), 1);

    // Read echoed 512B back on Bulk IN
    framed
        .send(make_bulk_in(2, devid, 1, 512, UrbTransferFlags::empty()))
        .await
        .unwrap();
    let r = framed.next().await.unwrap().unwrap();
    match r {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.status, 0);
            assert_eq!(ret.transfer_buffer, block_512);
        }
        other => panic!("unexpected: {other:?}"),
    }

    // 2. Exact 512B Bulk OUT WITHOUT URB_ZERO_PACKET -> ZLP must NOT fire
    framed
        .send(make_bulk_out(
            3,
            devid,
            1,
            block_512.clone(),
            UrbTransferFlags::empty(),
        ))
        .await
        .unwrap();
    let _ = framed.next().await.unwrap().unwrap();
    assert_eq!(mock.zlp_sent_count(), 1);
    framed
        .send(make_bulk_in(4, devid, 1, 512, UrbTransferFlags::empty()))
        .await
        .unwrap();
    let _ = framed.next().await.unwrap().unwrap();

    // 3. 513B Bulk OUT WITH URB_ZERO_PACKET -> not a multiple of 512, ZLP must NOT fire
    framed
        .send(make_bulk_out(
            5,
            devid,
            1,
            Bytes::from(vec![0x33; 513]),
            UrbTransferFlags::ZERO_PACKET,
        ))
        .await
        .unwrap();
    let _ = framed.next().await.unwrap().unwrap();
    assert_eq!(mock.zlp_sent_count(), 1);
    framed
        .send(make_bulk_in(6, devid, 1, 513, UrbTransferFlags::empty()))
        .await
        .unwrap();
    let _ = framed.next().await.unwrap().unwrap();

    // 4. 1024B Bulk OUT WITH URB_ZERO_PACKET -> exact multiple of 512, ZLP MUST fire!
    framed
        .send(make_bulk_out(
            7,
            devid,
            1,
            Bytes::from(vec![0x77; 1024]),
            UrbTransferFlags::ZERO_PACKET,
        ))
        .await
        .unwrap();
    let _ = framed.next().await.unwrap().unwrap();
    assert_eq!(mock.zlp_sent_count(), 2);
    framed
        .send(make_bulk_in(8, devid, 1, 1024, UrbTransferFlags::empty()))
        .await
        .unwrap();
    let _ = framed.next().await.unwrap().unwrap();

    // 5. URB_SHORT_NOT_OK on short Bulk IN -> -EREMOTEIO (-121) with data preserved
    let short_payload = Bytes::from_static(b"SHORT_PKT!");
    framed
        .send(make_bulk_out(
            9,
            devid,
            1,
            short_payload.clone(),
            UrbTransferFlags::empty(),
        ))
        .await
        .unwrap();
    let _ = framed.next().await.unwrap().unwrap();

    framed
        .send(make_bulk_in(
            10,
            devid,
            1,
            64,
            UrbTransferFlags::SHORT_NOT_OK,
        ))
        .await
        .unwrap();
    let r = framed.next().await.unwrap().unwrap();
    match r {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.header.seqnum, 10);
            assert_eq!(ret.status, urb_status::EREMOTEIO);
            assert_eq!(ret.actual_length, short_payload.len() as u32);
            assert_eq!(ret.transfer_buffer, short_payload);
        }
        other => panic!("unexpected: {other:?}"),
    }

    drop(framed);
    srv.await.unwrap();
}

#[tokio::test]
async fn test_concurrent_urb_pipelining_without_head_of_line_blocking() {
    let mock = MockFlashDeviceBackend::new_adb();
    let registry = Arc::new(DeviceRegistry::new());
    registry.register(mock.clone());
    let (mut framed, devid, srv) = import_device(registry, "2-3").await;

    // Submit a blocking Bulk IN (seqnum=100) while queue is empty.
    framed
        .send(make_bulk_in(100, devid, 1, 64, UrbTransferFlags::empty()))
        .await
        .unwrap();

    // Push an interrupt packet and fire concurrent Control + Interrupt URBs while seq 100 is blocked.
    mock.push_interrupt_in(Bytes::from_static(b"INT_EVT"));

    let get_dev_desc = SetupPacket {
        bm_request_type: 0x80,
        b_request: 0x06,
        w_value: 0x0100,
        w_index: 0,
        w_length: 18,
    };
    framed
        .send(make_control_in(101, devid, get_dev_desc))
        .await
        .unwrap();
    framed
        .send(make_bulk_in(102, devid, 2, 64, UrbTransferFlags::empty()))
        .await
        .unwrap();

    // Both 101 and 102 MUST complete even though 100 is still blocked!
    let mut completed = std::collections::HashMap::new();
    for _ in 0..2 {
        let resp = tokio::time::timeout(Duration::from_secs(2), framed.next())
            .await
            .expect("pipelined URB blocked behind slow Bulk IN!")
            .unwrap()
            .unwrap();
        match resp {
            UrbResponse::RetSubmit(ret) => {
                assert_eq!(ret.status, 0);
                completed.insert(ret.header.seqnum, ret.transfer_buffer);
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }
    assert_eq!(completed.get(&101).unwrap().len(), 18);
    assert_eq!(
        completed.get(&102).unwrap(),
        &Bytes::from_static(b"INT_EVT")
    );

    // Now unblock seqnum 100 by sending a Bulk OUT (seqnum=103).
    framed
        .send(make_bulk_out(
            103,
            devid,
            1,
            Bytes::from_static(b"WAKE_BULK_IN"),
            UrbTransferFlags::empty(),
        ))
        .await
        .unwrap();

    let mut remaining = std::collections::HashMap::new();
    for _ in 0..2 {
        let resp = tokio::time::timeout(Duration::from_secs(2), framed.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match resp {
            UrbResponse::RetSubmit(ret) => {
                assert_eq!(ret.status, 0);
                remaining.insert(ret.header.seqnum, ret);
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }
    assert_eq!(
        remaining.get(&100).unwrap().transfer_buffer,
        Bytes::from_static(b"WAKE_BULK_IN")
    );
    assert_eq!(remaining.get(&103).unwrap().actual_length, 12);

    drop(framed);
    srv.await.unwrap();
}

#[tokio::test]
async fn test_cmd_unlink_cancels_inflight_and_handles_missing_urb() {
    let mock = MockFlashDeviceBackend::new_adb();
    let registry = Arc::new(DeviceRegistry::new());
    registry.register(mock.clone());
    let (mut framed, devid, srv) = import_device(registry, "2-3").await;

    // 1. Submit blocking Bulk IN (seqnum=200)
    framed
        .send(make_bulk_in(200, devid, 1, 512, UrbTransferFlags::empty()))
        .await
        .unwrap();

    // Give the spawned task a tick to enter bulk_in await (though even without this,
    // in_flight registration happens synchronously before spawn).
    tokio::task::yield_now().await;

    // 2. Send CMD_UNLINK (cmd seqnum=201, unlink target=200)
    framed
        .send(UrbRequest::CmdUnlink(UrbCmdUnlink {
            header: UrbHeaderBasic::cmd_unlink(201, devid, UsbIpDirection::In, 1),
            unlink_seqnum: 200,
        }))
        .await
        .unwrap();

    let resp = tokio::time::timeout(Duration::from_secs(2), framed.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match resp {
        UrbResponse::RetUnlink(ret) => {
            assert_eq!(ret.header.seqnum, 201);
            assert_eq!(ret.status, urb_status::ECONNRESET); // -104
        }
        other => panic!("expected RET_UNLINK(-104), got {other:?}"),
    }

    // Wait briefly to confirm backend saw cancellation AND no stray RET_SUBMIT(200) arrives.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(mock.cancelled_urb_count() >= 1);

    // 3. Unlinking an already-cancelled / unknown seqnum returns RET_UNLINK(status = 0).
    framed
        .send(UrbRequest::CmdUnlink(UrbCmdUnlink {
            header: UrbHeaderBasic::cmd_unlink(202, devid, UsbIpDirection::In, 1),
            unlink_seqnum: 200,
        }))
        .await
        .unwrap();

    let resp = tokio::time::timeout(Duration::from_secs(2), framed.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match resp {
        UrbResponse::RetUnlink(ret) => {
            assert_eq!(ret.header.seqnum, 202);
            assert_eq!(ret.status, urb_status::OK); // 0
        }
        other => panic!("expected RET_UNLINK(0), got {other:?}"),
    }

    // 4. Verify session remains completely healthy after unlink.
    framed
        .send(make_bulk_out(
            203,
            devid,
            1,
            Bytes::from_static(b"AFTER_UNLINK"),
            UrbTransferFlags::empty(),
        ))
        .await
        .unwrap();
    let r = framed.next().await.unwrap().unwrap();
    assert!(
        matches!(r, UrbResponse::RetSubmit(ret) if ret.header.seqnum == 203 && ret.status == 0)
    );

    framed
        .send(make_bulk_in(204, devid, 1, 64, UrbTransferFlags::empty()))
        .await
        .unwrap();
    let r = framed.next().await.unwrap().unwrap();
    match r {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.header.seqnum, 204);
            assert_eq!(ret.status, 0);
            assert_eq!(ret.transfer_buffer, Bytes::from_static(b"AFTER_UNLINK"));
        }
        other => panic!("unexpected response after unlink: {other:?}"),
    }

    drop(framed);
    srv.await.unwrap();
}

#[tokio::test]
async fn test_adb_to_fastboot_mock_reenumeration_transition() {
    let config = MockFlashConfig {
        reenumeration_delay: Duration::from_millis(25),
        ..Default::default()
    };
    let adb_mock = MockFlashDeviceBackend::with_config(config, MockPhoneMode::Adb);
    let registry = Arc::new(DeviceRegistry::new());
    registry.register(adb_mock.clone());
    adb_mock.attach_registry(Arc::clone(&registry));

    let callback_fired = Arc::new(AtomicBool::new(false));
    let cb_flag = Arc::clone(&callback_fired);
    adb_mock.set_reenumeration_callback(move |ev| {
        if matches!(ev, ReenumerationEvent::Reenumerated { new_pid, .. } if new_pid == MOCK_FASTBOOT_PID) {
            cb_flag.store(true, Ordering::SeqCst);
        }
    });
    let mut events_rx = adb_mock.subscribe_reenumeration();

    // Session 1: Attach ADB device ("2-3", 18d1:4ee7) and send "reboot:bootloader".
    let (mut adb_framed, adb_devid, adb_srv) = import_device(Arc::clone(&registry), "2-3").await;
    assert_eq!(adb_mock.mode(), MockPhoneMode::Adb);

    adb_framed
        .send(make_bulk_out(
            1,
            adb_devid,
            1,
            Bytes::from_static(b"reboot:bootloader"),
            UrbTransferFlags::empty(),
        ))
        .await
        .unwrap();
    let reboot_ack = adb_framed.next().await.unwrap().unwrap();
    assert!(matches!(
        reboot_ack,
        UrbResponse::RetSubmit(ret) if ret.header.seqnum == 1 && ret.status == 0
    ));

    // Expect Disconnected event immediately.
    let ev1 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        ev1,
        ReenumerationEvent::Disconnected {
            ref old_busid,
            old_vid: MOCK_ANDROID_VID,
            old_pid: MOCK_ADB_PID,
        } if old_busid == "2-3"
    ));

    // Subsequent URB on old ADB session must fail with -ENODEV (-19).
    adb_framed
        .send(make_bulk_in(2, adb_devid, 1, 64, UrbTransferFlags::empty()))
        .await
        .unwrap();
    let err_resp = adb_framed.next().await.unwrap().unwrap();
    assert!(matches!(
        err_resp,
        UrbResponse::RetSubmit(ret) if ret.header.seqnum == 2 && ret.status == urb_status::ENODEV
    ));
    drop(adb_framed);
    adb_srv.await.unwrap();

    // Wait for Fastboot re-enumeration on USB 2.0 companion port ("1-3", 18d1:4ee0).
    let ev2 = tokio::time::timeout(Duration::from_secs(1), events_rx.recv())
        .await
        .unwrap()
        .unwrap();
    let fastboot_busid = match ev2 {
        ReenumerationEvent::Reenumerated {
            new_busid,
            new_vid,
            new_pid,
            device,
        } => {
            assert_eq!(new_busid, "1-3");
            assert_eq!(new_vid, MOCK_ANDROID_VID);
            assert_eq!(new_pid, MOCK_FASTBOOT_PID);
            assert_eq!(device.mode(), MockPhoneMode::Fastboot);
            assert_eq!(device.usbip_device().speed_enum(), UsbIpSpeed::High);
            new_busid
        }
        other => panic!("expected Reenumerated event, got {other:?}"),
    };
    assert!(callback_fired.load(Ordering::SeqCst));

    // Verify DEVLIST now exports Fastboot on "1-3" instead of ADB on "2-3".
    {
        let (mut client_io, server_io) = tokio::io::duplex(8192);
        let session = UsbIpServerSession::new(Arc::clone(&registry));
        let srv = tokio::spawn(async move { session.serve(server_io).await.unwrap() });
        write_op_request(&mut client_io, &OpRequest::DevList)
            .await
            .unwrap();
        let rep = read_op_reply(&mut client_io, &CodecLimits::default())
            .await
            .unwrap();
        match rep {
            OpReply::DevList { status, devices } => {
                assert_eq!(status, op_status::ST_OK);
                assert_eq!(devices.len(), 1);
                assert_eq!(devices[0].device.busid_str(), "1-3");
                assert_eq!(devices[0].device.id_vendor, MOCK_ANDROID_VID);
                assert_eq!(devices[0].device.id_product, MOCK_FASTBOOT_PID);
                assert_eq!(devices[0].device.speed_enum(), UsbIpSpeed::High);
                assert_eq!(devices[0].interfaces[0].b_interface_protocol, 0x03);
            }
            other => panic!("unexpected devlist reply: {other:?}"),
        }
        srv.await.unwrap();
    }

    // Session 2: Import Fastboot ("1-3") and execute fastboot getvar + flash commands!
    let (mut fb_framed, fb_devid, fb_srv) =
        import_device(Arc::clone(&registry), &fastboot_busid).await;

    fb_framed
        .send(make_bulk_out(
            1,
            fb_devid,
            1,
            Bytes::from_static(b"getvar:product"),
            UrbTransferFlags::empty(),
        ))
        .await
        .unwrap();
    let _ = fb_framed.next().await.unwrap().unwrap();

    fb_framed
        .send(make_bulk_in(2, fb_devid, 1, 64, UrbTransferFlags::empty()))
        .await
        .unwrap();
    let resp = fb_framed.next().await.unwrap().unwrap();
    match resp {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.status, 0);
            assert_eq!(
                ret.transfer_buffer,
                Bytes::from_static(b"OKAYtailcable-mock")
            );
        }
        other => panic!("unexpected fastboot response: {other:?}"),
    }

    fb_framed
        .send(make_bulk_out(
            3,
            fb_devid,
            1,
            Bytes::from_static(b"flash:boot"),
            UrbTransferFlags::empty(),
        ))
        .await
        .unwrap();
    let _ = fb_framed.next().await.unwrap().unwrap();

    fb_framed
        .send(make_bulk_in(4, fb_devid, 1, 64, UrbTransferFlags::empty()))
        .await
        .unwrap();
    let resp = fb_framed.next().await.unwrap().unwrap();
    match resp {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.status, 0);
            assert_eq!(ret.transfer_buffer, Bytes::from_static(b"OKAY"));
        }
        other => panic!("unexpected fastboot flash response: {other:?}"),
    }

    drop(fb_framed);
    fb_srv.await.unwrap();
}

#[tokio::test]
async fn test_high_concurrency_stress_no_frame_interleaving() {
    let mock = MockFlashDeviceBackend::new_adb();
    let registry = Arc::new(DeviceRegistry::new());
    registry.register(mock);
    let (mut framed, devid, srv) = import_device(registry, "2-3").await;

    let setup_dev = SetupPacket {
        bm_request_type: 0x80,
        b_request: 0x06,
        w_value: 0x0100,
        w_index: 0,
        w_length: 18,
    };

    const BURST: u32 = 64;
    for seq in 1..=BURST {
        framed
            .send(make_control_in(seq, devid, setup_dev))
            .await
            .unwrap();
    }

    let mut seen = std::collections::HashSet::new();
    for _ in 0..BURST {
        let resp = tokio::time::timeout(Duration::from_secs(3), framed.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match resp {
            UrbResponse::RetSubmit(ret) => {
                assert_eq!(ret.status, 0);
                assert_eq!(ret.actual_length, 18);
                assert!(seen.insert(ret.header.seqnum), "duplicate seqnum received");
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }
    assert_eq!(seen.len(), BURST as usize);

    drop(framed);
    srv.await.unwrap();
}

#[tokio::test]
async fn test_nusb_live_enumeration_smoke() {
    // Verifies nusb 0.2 links and runs cleanly on the host OS without opening any physical device.
    let devices: Vec<_> = nusb::list_devices().await.unwrap().collect();
    // Just inspect metadata cleanly without asserting a specific physical device is plugged in.
    for dev in &devices {
        let _ = (dev.vendor_id(), dev.product_id(), dev.bus_id());
    }
}

/// Custom backend whose `set_configuration`, `set_alt_setting`, and `clear_halt` stall until
/// cancelled via `CancellationToken`, and whose vendor/class control request `0xFE` returns
/// `UsbTransferError::Timeout` (`-ETIMEDOUT` / `-110`).
struct StallingControlBackend {
    op_started: Arc<tokio::sync::Notify>,
    op_cancelled: Arc<tokio::sync::Notify>,
    cancelled_count: Arc<std::sync::atomic::AtomicUsize>,
}

impl StallingControlBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            op_started: Arc::new(tokio::sync::Notify::new()),
            op_cancelled: Arc::new(tokio::sync::Notify::new()),
            cancelled_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        })
    }
}

#[async_trait::async_trait]
impl UsbDeviceBackend for StallingControlBackend {
    fn usbip_device(&self) -> tailcable_usbip_proto::UsbIpDevice {
        let mut dev = tailcable_usbip_proto::UsbIpDevice {
            busnum: 3,
            devnum: 1,
            speed: UsbIpSpeed::Super.as_raw(),
            id_vendor: 0x346d,
            id_product: 0x5678,
            bcd_device: 0x0100,
            b_configuration_value: 1,
            b_num_configurations: 1,
            b_num_interfaces: 1,
            ..Default::default()
        };
        dev.set_path("/mock/usb/3/3-1");
        dev.set_busid("3-1");
        dev
    }

    fn usbip_interfaces(&self) -> Vec<tailcable_usbip_proto::UsbIpInterface> {
        vec![tailcable_usbip_proto::UsbIpInterface::new(0x08, 0x06, 0x50)]
    }

    fn endpoint_transfer_type(&self, ep_addr: u8) -> Option<tailcable_usbip::EndpointKind> {
        match ep_addr {
            0x00 => Some(tailcable_usbip::EndpointKind::Control),
            0x01 | 0x81 => Some(tailcable_usbip::EndpointKind::Bulk),
            _ => None,
        }
    }

    fn endpoint_max_packet_size(&self, ep_addr: u8) -> Option<usize> {
        match ep_addr {
            0x00 => Some(64),
            0x01 | 0x81 => Some(1024),
            _ => None,
        }
    }

    async fn control_transfer(
        &self,
        setup: SetupPacket,
        _data: Bytes,
        _flags: UrbTransferFlags,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Bytes, tailcable_usbip::UsbTransferError> {
        if setup.b_request == 0xfe {
            return Err(tailcable_usbip::UsbTransferError::Timeout);
        }
        Ok(Bytes::from(vec![0x12u8; setup.w_length as usize]))
    }

    async fn bulk_in(
        &self,
        _ep_addr: u8,
        _length: usize,
        _flags: UrbTransferFlags,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Bytes, tailcable_usbip::UsbTransferError> {
        Err(tailcable_usbip::UsbTransferError::Fault(
            "kIOReturnExclusiveAccess".into(),
        ))
    }

    async fn bulk_out(
        &self,
        _ep_addr: u8,
        _data: Bytes,
        _zero_packet: bool,
        _flags: UrbTransferFlags,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<usize, tailcable_usbip::UsbTransferError> {
        Err(tailcable_usbip::UsbTransferError::Fault(
            "kIOReturnExclusiveAccess".into(),
        ))
    }

    async fn interrupt_in(
        &self,
        _ep_addr: u8,
        _length: usize,
        _flags: UrbTransferFlags,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<Bytes, tailcable_usbip::UsbTransferError> {
        Err(tailcable_usbip::UsbTransferError::Unsupported(
            "no interrupt ep".into(),
        ))
    }

    async fn interrupt_out(
        &self,
        _ep_addr: u8,
        _data: Bytes,
        _zero_packet: bool,
        _flags: UrbTransferFlags,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<usize, tailcable_usbip::UsbTransferError> {
        Err(tailcable_usbip::UsbTransferError::Unsupported(
            "no interrupt ep".into(),
        ))
    }

    async fn set_configuration(
        &self,
        _configuration: u8,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<(), tailcable_usbip::UsbTransferError> {
        self.op_started.notify_one();
        cancel.cancelled().await;
        self.cancelled_count.fetch_add(1, Ordering::SeqCst);
        self.op_cancelled.notify_one();
        Err(tailcable_usbip::UsbTransferError::Cancelled)
    }

    async fn set_alt_setting(
        &self,
        _interface: u8,
        _alt_setting: u8,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<(), tailcable_usbip::UsbTransferError> {
        self.op_started.notify_one();
        cancel.cancelled().await;
        self.cancelled_count.fetch_add(1, Ordering::SeqCst);
        self.op_cancelled.notify_one();
        Err(tailcable_usbip::UsbTransferError::Cancelled)
    }

    async fn clear_halt(
        &self,
        _ep_addr: u8,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<(), tailcable_usbip::UsbTransferError> {
        self.op_started.notify_one();
        cancel.cancelled().await;
        self.cancelled_count.fetch_add(1, Ordering::SeqCst);
        self.op_cancelled.notify_one();
        Err(tailcable_usbip::UsbTransferError::Cancelled)
    }

    async fn reset(&self) -> Result<(), tailcable_usbip::UsbTransferError> {
        Ok(())
    }
}

#[tokio::test]
async fn test_cmd_unlink_cancels_stalled_ep0_standard_requests_and_control_timeout_is_110() {
    let backend = StallingControlBackend::new();
    let registry = Arc::new(DeviceRegistry::new());
    registry.register(backend.clone());
    let (mut framed, devid, srv) = import_device(registry, "3-1").await;

    let cases = [
        (
            100u32,
            101u32,
            SetupPacket {
                bm_request_type: 0x00,
                b_request: 0x09, // SET_CONFIGURATION
                w_value: 1,
                w_index: 0,
                w_length: 0,
            },
        ),
        (
            102u32,
            103u32,
            SetupPacket {
                bm_request_type: 0x01,
                b_request: 0x0b, // SET_INTERFACE
                w_value: 0,
                w_index: 0,
                w_length: 0,
            },
        ),
        (
            104u32,
            105u32,
            SetupPacket {
                bm_request_type: 0x02,
                b_request: 0x01, // CLEAR_FEATURE(ENDPOINT_HALT)
                w_value: 0,
                w_index: 0x81,
                w_length: 0,
            },
        ),
    ];

    for (idx, (submit_seq, unlink_seq, setup)) in cases.into_iter().enumerate() {
        let started = backend.op_started.notified();
        tokio::pin!(started);
        started.as_mut().enable();
        let cancelled = backend.op_cancelled.notified();
        tokio::pin!(cancelled);
        cancelled.as_mut().enable();

        framed
            .send(make_control_out(submit_seq, devid, setup, Bytes::new()))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), started)
            .await
            .expect("stalled EP0 standard op should start");

        framed
            .send(UrbRequest::CmdUnlink(UrbCmdUnlink {
                header: UrbHeaderBasic::cmd_unlink(unlink_seq, devid, UsbIpDirection::Out, 0),
                unlink_seqnum: submit_seq,
            }))
            .await
            .unwrap();

        let resp = tokio::time::timeout(Duration::from_secs(1), framed.next())
            .await
            .expect("RET_UNLINK must arrive promptly")
            .unwrap()
            .unwrap();
        match resp {
            UrbResponse::RetUnlink(ret) => {
                assert_eq!(ret.header.seqnum, unlink_seq);
                assert_eq!(ret.status, urb_status::ECONNRESET);
            }
            other => panic!("expected RET_UNLINK(-ECONNRESET), got {other:?}"),
        }

        tokio::time::timeout(Duration::from_secs(1), cancelled)
            .await
            .expect("backend cancel token must fire on CMD_UNLINK");
        assert_eq!(backend.cancelled_count.load(Ordering::SeqCst), idx + 1);
    }

    // Control transfer timeout maps to RET_SUBMIT(status = -110 / -ETIMEDOUT) on the wire.
    framed
        .send(make_control_in(
            200,
            devid,
            SetupPacket {
                bm_request_type: 0xa1,
                b_request: 0xfe,
                w_value: 0,
                w_index: 0,
                w_length: 1,
            },
        ))
        .await
        .unwrap();
    let resp = tokio::time::timeout(Duration::from_secs(1), framed.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match resp {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.header.seqnum, 200);
            assert_eq!(ret.status, urb_status::ETIMEDOUT);
            assert_eq!(ret.status, -110);
        }
        other => panic!("expected RET_SUBMIT(-110), got {other:?}"),
    }

    // Subsequent healthy EP0 GET_DESCRIPTOR continues cleanly (no stray RET_SUBMIT from unlinked URBs).
    framed
        .send(make_control_in(
            201,
            devid,
            SetupPacket {
                bm_request_type: 0x80,
                b_request: 0x06,
                w_value: 0x0100,
                w_index: 0,
                w_length: 18,
            },
        ))
        .await
        .unwrap();
    let resp = tokio::time::timeout(Duration::from_secs(1), framed.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match resp {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.header.seqnum, 201);
            assert_eq!(ret.status, urb_status::OK);
            assert_eq!(ret.actual_length, 18);
        }
        other => panic!("expected healthy RET_SUBMIT for seqnum 201, got {other:?}"),
    }

    drop(framed);
    srv.await.unwrap();
}
