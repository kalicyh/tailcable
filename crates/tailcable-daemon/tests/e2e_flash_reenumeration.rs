//! End-to-end integration tests for TailCable remote flashing and USB2/USB3 re-enumeration.
//!
//! Exercises the full vertical stack over loopback TCP (`LocalMockTransport`):
//! `TailCableDaemon` + `ControlServer` + `DataPlaneServer` + `UsbIpDataHandler`
//! + `UsbIpServerSession` + `MockFlashDeviceBackend` + `StickyAttachSupervisor`
//! + `LoopbackBridge` + `PrewarmedStreamPool` + raw USB/IP v1.1.1 wire client.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tailcable_daemon::{
    evaluate_flash_warning, ClientAttachHook, ControlClient, DaemonError, IpcEndpoint,
    LoopbackBridge, PresentUsbDevice, PrewarmedStreamPool, RunningDaemonServices,
    StickyAttachConfig, StickyAttachEvent, StickyAttachSupervisor, TailCableConfig,
    TailCableDaemon, UsbIpDataHandler,
};
use tailcable_net::{
    LinkPath, LinkQuality, LocalMockTransport, MeshConfig, MeshTransport, MockMeshHub,
};
use tailcable_proto::{
    write_data_handshake, AccessPolicy, ClientCapabilities, ControlErrorCode, DataStreamHandshake,
    FastPathKind, HostPushEvent, InferredDeviceMode, PhysicalSlotId, PolicyDecision, PortAddress,
    ShareMode, UsbDeviceSummary, UsbInterfaceSummary, UsbSpeed,
};
use tailcable_usbip::mock::{
    MockFlashConfig, MockFlashDeviceBackend, MockPhoneMode, ReenumerationEvent, MOCK_ADB_PID,
    MOCK_ANDROID_VID, MOCK_FASTBOOT_PID,
};
use tailcable_usbip::DeviceRegistry;
use tailcable_usbip_proto::{
    op_status, read_op_reply, urb_status, write_op_request, CodecLimits, OpReply, OpRequest,
    SetupPacket, UrbClientCodec, UrbCmdSubmit, UrbCmdUnlink, UrbHeaderBasic, UrbRequest,
    UrbResponse, UrbTransferFlags, UsbIpDirection, UsbIpSpeed,
};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_util::codec::Framed;

const TEST_CONTROL_PORT: u16 = 32410;
const TEST_DATA_PORT: u16 = 32400;

struct RecordingAttachHook {
    tx: mpsc::UnboundedSender<StickyAttachEvent>,
}

impl RecordingAttachHook {
    fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<StickyAttachEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Arc::new(Self { tx }), rx)
    }
}

#[async_trait]
impl ClientAttachHook for RecordingAttachHook {
    async fn on_event(&self, event: StickyAttachEvent) {
        let _ = self.tx.send(event);
    }
}

fn adb_device_summary() -> UsbDeviceSummary {
    UsbDeviceSummary {
        vid: MOCK_ANDROID_VID,
        pid: MOCK_ADB_PID,
        manufacturer: Some("Google".to_string()),
        product: Some("TailCable Mock ADB".to_string()),
        serial: Some("TC-MOCK-PIXEL-01".to_string()),
        speed: UsbSpeed::Super,
        device_class: 0x00,
        device_subclass: 0x00,
        device_protocol: 0x00,
        interfaces: vec![UsbInterfaceSummary {
            interface_number: 0,
            class: 0xff,
            subclass: 0x42,
            protocol: 0x01,
            interface_name: Some("ADB Interface".to_string()),
        }],
        inferred_mode: InferredDeviceMode::Adb,
    }
}

fn fastboot_device_summary() -> UsbDeviceSummary {
    UsbDeviceSummary {
        vid: MOCK_ANDROID_VID,
        pid: MOCK_FASTBOOT_PID,
        manufacturer: Some("Google".to_string()),
        product: Some("TailCable Mock Fastboot".to_string()),
        serial: Some("TC-MOCK-PIXEL-01".to_string()),
        speed: UsbSpeed::High,
        device_class: 0x00,
        device_subclass: 0x00,
        device_protocol: 0x00,
        interfaces: vec![UsbInterfaceSummary {
            interface_number: 0,
            class: 0xff,
            subclass: 0x42,
            protocol: 0x03,
            interface_name: Some("Fastboot Interface".to_string()),
        }],
        inferred_mode: InferredDeviceMode::Fastboot,
    }
}

fn present_adb_device() -> PresentUsbDevice {
    PresentUsbDevice {
        bus_id: "2".to_string(),
        port_chain: vec![3],
        busid: "2-3".to_string(),
        summary: adb_device_summary(),
    }
}

fn present_fastboot_device() -> PresentUsbDevice {
    PresentUsbDevice {
        bus_id: "1".to_string(),
        port_chain: vec![3],
        busid: "1-3".to_string(),
        summary: fastboot_device_summary(),
    }
}

fn usb3_with_usb2_companion_slot() -> PhysicalSlotId {
    PhysicalSlotId::with_companion_ports("2", vec![3], vec![PortAddress::new("1", vec![3])])
}

async fn start_mock_peer(
    hub: &Arc<MockMeshHub>,
    node_id: &str,
    hostname: &str,
    user_login: &str,
    tags: &[&str],
) -> (Arc<dyn MeshTransport>, IpAddr) {
    let transport = LocalMockTransport::new(Arc::clone(hub))
        .with_node_id(node_id)
        .with_user_login(user_login)
        .with_tags(tags.iter().copied());
    let info = transport
        .start(MeshConfig::new(hostname, format!("/tmp/tc-e2e-{node_id}")))
        .await
        .expect("start mock peer");
    let ip = info.tailnet_ips[0];
    (Arc::new(transport) as Arc<dyn MeshTransport>, ip)
}

async fn start_host_daemon(
    transport: Arc<dyn MeshTransport>,
    registry: Arc<DeviceRegistry>,
) -> (Arc<TailCableDaemon>, RunningDaemonServices) {
    let cfg = TailCableConfig {
        hostname: "lab-host-a".to_string(),
        control_port: TEST_CONTROL_PORT,
        data_port: TEST_DATA_PORT,
        lease_timeout_ms: 15_000,
        heartbeat_interval_ms: 1_000,
        reenum_grace_ms: 15_000,
        session_token_ttl_ms: 15_000,
        derp_warn_rtt_ms: 40.0,
        prewarm_pool_size: 2,
        ..TailCableConfig::default()
    };
    let daemon = TailCableDaemon::new(cfg, transport).expect("create host daemon");
    let handler = UsbIpDataHandler::new(registry);
    let ipc_ep = IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)));
    let services = daemon
        .start_services(handler, ipc_ep)
        .await
        .expect("start host daemon services");
    (daemon, services)
}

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

async fn connect_usbip_over_bridge(
    bridge_addr: SocketAddr,
    busid: &str,
) -> (
    Framed<TcpStream, UrbClientCodec>,
    tailcable_usbip_proto::UsbIpDevice,
) {
    let mut tcp = TcpStream::connect(bridge_addr)
        .await
        .expect("connect to loopback bridge");
    tcp.set_nodelay(true).expect("TCP_NODELAY");

    write_op_request(&mut tcp, &OpRequest::import(busid))
        .await
        .expect("write OP_REQ_IMPORT");
    let reply = read_op_reply(&mut tcp, &CodecLimits::default())
        .await
        .expect("read OP_REP_IMPORT");

    let dev = match reply {
        OpReply::Import {
            status: op_status::ST_OK,
            device: Some(dev),
        } => *dev,
        other => panic!("expected ST_OK OP_REP_IMPORT for '{busid}', got {other:?}"),
    };

    (Framed::new(tcp, UrbClientCodec::new()), dev)
}

#[tokio::test]
async fn e2e_acl_whois_and_exclusive_lease_enforcement() {
    let hub = MockMeshHub::new();

    let (host_a, _) =
        start_mock_peer(&hub, "host-a", "lab-host-a", "lab@corp.dev", &["tag:host"]).await;
    let (peer_b, _) = start_mock_peer(
        &hub,
        "client-b",
        "flash-client-b",
        "alice@corp.dev",
        &["tag:flasher"],
    )
    .await;
    let (peer_c, _) = start_mock_peer(
        &hub,
        "intruder-c",
        "intruder",
        "mallory@external.dev",
        &["tag:guest"],
    )
    .await;
    let (peer_d, _) = start_mock_peer(
        &hub,
        "client-d",
        "flash-client-d",
        "bob@corp.dev",
        &["tag:flasher"],
    )
    .await;

    let registry = Arc::new(DeviceRegistry::new());
    let adb_mock = MockFlashDeviceBackend::new_adb();
    registry.register(adb_mock);

    let (daemon_a, services_a) = start_host_daemon(Arc::clone(&host_a), registry).await;

    let policy = AccessPolicy {
        allow_peers: vec!["flash-client-b".to_string()],
        allow_tags: vec!["tag:flasher".to_string()],
        exclusive: true,
    };
    daemon_a.leases().share_slot(
        "2-3",
        ShareMode::PortSticky(usb3_with_usb2_companion_slot()),
        policy,
        Some(present_adb_device()),
    );

    // 1. Unauthorized Peer C ("intruder") inspects slots and is rejected via WhoIs on AcquireLease & FastPath.
    let ctrl_c = ControlClient::connect(peer_c.as_ref(), "lab-host-a", TEST_CONTROL_PORT)
        .await
        .expect("connect peer C");
    let listed_c = ctrl_c.list_shared_slots().await.expect("list slots C");
    assert_eq!(listed_c.len(), 1);
    assert!(matches!(
        listed_c[0].policy.evaluate(
            "intruder",
            "intruder-c",
            "mallory@external.dev",
            &["tag:guest".to_string()]
        ),
        PolicyDecision::Denied { .. }
    ));

    let err_acquire_c = ctrl_c
        .acquire_lease("2-3", ClientCapabilities::default())
        .await
        .expect_err("intruder must be denied AcquireLease via WhoIs");
    assert!(matches!(
        err_acquire_c,
        DaemonError::RemoteControl(ref e) if e.code == ControlErrorCode::Unauthorized
    ));

    let err_fp_c = ctrl_c
        .request_fast_path("2-3", FastPathKind::Adb)
        .await
        .expect_err("intruder must be denied RequestFastPath via WhoIs");
    assert!(matches!(
        err_fp_c,
        DaemonError::RemoteControl(ref e) if e.code == ControlErrorCode::Unauthorized
    ));

    // 2. Authorized Peer B acquires the exclusive lease.
    let ctrl_b = ControlClient::connect(peer_b.as_ref(), "lab-host-a", TEST_CONTROL_PORT)
        .await
        .expect("connect peer B");
    let acquired_b = ctrl_b
        .acquire_lease("2-3", ClientCapabilities::default())
        .await
        .expect("peer B should acquire exclusive lease");
    assert_eq!(acquired_b.busid.as_deref(), Some("2-3"));
    let token_b = acquired_b
        .session_token
        .clone()
        .expect("session token issued for Peer B");

    // 3. Peer C attempting to hijack Peer B's session_token over :32400 is rejected via WhoIs
    // without burning Peer B's legitimate token.
    {
        let mut hijack_stream = peer_c
            .dial("lab-host-a", TEST_DATA_PORT)
            .await
            .expect("dial data port from intruder");
        write_data_handshake(
            &mut hijack_stream,
            &DataStreamHandshake::new(token_b.clone(), "2-3"),
        )
        .await
        .expect("write hijacked handshake");
        let _ = write_op_request(&mut hijack_stream, &OpRequest::import("2-3")).await;
        let hijack_reply = tokio::time::timeout(
            Duration::from_secs(2),
            read_op_reply(&mut hijack_stream, &CodecLimits::default()),
        )
        .await
        .expect("intruder data stream must close promptly");
        assert!(
            hijack_reply.is_err(),
            "DataPlaneServer must reject stolen token from wrong peer"
        );
    }

    // Confirm Peer B's legitimate token was NOT burned by Peer C's rejected hijack attempt.
    {
        let mut legit_stream = peer_b
            .dial("lab-host-a", TEST_DATA_PORT)
            .await
            .expect("dial data port from Peer B");
        write_data_handshake(&mut legit_stream, &DataStreamHandshake::new(token_b, "2-3"))
            .await
            .expect("write Peer B handshake");
        write_op_request(&mut legit_stream, &OpRequest::import("2-3"))
            .await
            .expect("write OP_REQ_IMPORT from Peer B");
        let rep = read_op_reply(&mut legit_stream, &CodecLimits::default())
            .await
            .expect("read OP_REP_IMPORT for Peer B");
        assert!(matches!(
            rep,
            OpReply::Import {
                status: op_status::ST_OK,
                device: Some(ref dev),
            } if dev.id_vendor == MOCK_ANDROID_VID && dev.id_product == MOCK_ADB_PID
        ));
    }

    // 4. Authorized Peer D (also carrying tag:flasher) is blocked with SlotBusy while Peer B holds lease.
    let ctrl_d = ControlClient::connect(peer_d.as_ref(), "lab-host-a", TEST_CONTROL_PORT)
        .await
        .expect("connect peer D");
    let err_d = ctrl_d
        .acquire_lease("2-3", ClientCapabilities::default())
        .await
        .expect_err("Peer D must be blocked while Peer B holds exclusive lease");
    assert!(matches!(
        err_d,
        DaemonError::RemoteControl(ref e) if e.code == ControlErrorCode::SlotBusy
    ));

    // 5. Peer B releases lease -> Peer D can now acquire cleanly.
    ctrl_b
        .release_lease(&acquired_b.lease.lease_id)
        .await
        .expect("Peer B release lease");
    let acquired_d = ctrl_d
        .acquire_lease("2-3", ClientCapabilities::default())
        .await
        .expect("Peer D should acquire lease after Peer B releases");
    assert_eq!(acquired_d.lease.holder_peer, "flash-client-d");
    assert_eq!(acquired_d.busid.as_deref(), Some("2-3"));

    ctrl_d
        .release_lease(&acquired_d.lease.lease_id)
        .await
        .expect("Peer D release lease");
    ctrl_b.close();
    ctrl_c.close();
    ctrl_d.close();
    services_a.shutdown().await;
}

#[tokio::test]
async fn e2e_usbip_bulk_zlp_unlink_and_token_replay_over_mesh() {
    let hub = MockMeshHub::new();
    let (host_a, _) =
        start_mock_peer(&hub, "host-a", "lab-host-a", "lab@corp.dev", &["tag:host"]).await;
    let (client_b, _) = start_mock_peer(
        &hub,
        "client-b",
        "flash-client-b",
        "alice@corp.dev",
        &["tag:flasher"],
    )
    .await;

    let adb_mock = MockFlashDeviceBackend::new_adb();
    let registry = Arc::new(DeviceRegistry::new());
    registry.register(adb_mock.clone());

    let (daemon_a, services_a) = start_host_daemon(Arc::clone(&host_a), registry).await;
    daemon_a.leases().share_slot(
        "2-3",
        ShareMode::PortSticky(usb3_with_usb2_companion_slot()),
        AccessPolicy::allow_all_tailnet(),
        Some(present_adb_device()),
    );

    // Client B acquires lease and starts LoopbackBridge via PrewarmedStreamPool.
    let ctrl_b = ControlClient::connect(client_b.as_ref(), "lab-host-a", TEST_CONTROL_PORT)
        .await
        .expect("connect control B");
    let acquired = ctrl_b
        .acquire_lease("2-3", ClientCapabilities::default())
        .await
        .expect("acquire lease");
    let token = acquired
        .session_token
        .clone()
        .expect("initial session_token");
    assert_eq!(acquired.busid.as_deref(), Some("2-3"));

    let pool = PrewarmedStreamPool::new(Arc::clone(&client_b), "lab-host-a", acquired.data_port, 2);
    pool.warm_up().await.expect("warm up prewarmed pool");

    let bridge = LoopbackBridge::start_with_pool(
        &pool,
        DataStreamHandshake::new(token.clone(), "2-3".to_string()),
    )
    .await
    .expect("start loopback bridge");

    // 1. Raw USB/IP v1.1.1 client connects to Client B's LoopbackBridge and executes OP_REQ_IMPORT.
    let (mut usbip, dev) = connect_usbip_over_bridge(bridge.local_addr(), "2-3").await;
    assert_eq!(dev.busid_str(), "2-3");
    assert_eq!(dev.id_vendor, MOCK_ANDROID_VID);
    assert_eq!(dev.id_product, MOCK_ADB_PID);
    assert_eq!(dev.speed_enum(), UsbIpSpeed::Super);
    let devid = dev.devid();

    // 2. EP0 GET_DESCRIPTOR over the full mesh + bridge path.
    let get_dev_desc = SetupPacket {
        bm_request_type: 0x80,
        b_request: 0x06,
        w_value: 0x0100,
        w_index: 0,
        w_length: 18,
    };
    usbip
        .send(make_control_in(1, devid, get_dev_desc))
        .await
        .expect("send GET_DESCRIPTOR");
    match usbip.next().await.expect("resp").expect("decode") {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.header.seqnum, 1);
            assert_eq!(ret.status, urb_status::OK);
            assert_eq!(ret.actual_length, 18);
            let vid = u16::from_le_bytes([ret.transfer_buffer[8], ret.transfer_buffer[9]]);
            let pid = u16::from_le_bytes([ret.transfer_buffer[10], ret.transfer_buffer[11]]);
            assert_eq!(vid, MOCK_ANDROID_VID);
            assert_eq!(pid, MOCK_ADB_PID);
        }
        other => panic!("unexpected GET_DESCRIPTOR reply: {other:?}"),
    }

    // 3. Exact 512-byte Bulk OUT with URB_ZERO_PACKET -> ZLP boundary tracking + Bulk IN echo.
    let block_512 = Bytes::from(vec![0x5A; 512]);
    usbip
        .send(make_bulk_out(
            2,
            devid,
            1,
            block_512.clone(),
            UrbTransferFlags::ZERO_PACKET,
        ))
        .await
        .expect("send 512B ZLP Bulk OUT");
    match usbip.next().await.expect("resp").expect("decode") {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.header.seqnum, 2);
            assert_eq!(ret.status, urb_status::OK);
            assert_eq!(ret.actual_length, 512);
        }
        other => panic!("unexpected Bulk OUT reply: {other:?}"),
    }
    assert_eq!(
        adb_mock.zlp_sent_count(),
        1,
        "URB_ZERO_PACKET on 512B boundary must trigger trailing ZLP"
    );

    usbip
        .send(make_bulk_in(3, devid, 1, 512, UrbTransferFlags::empty()))
        .await
        .expect("send Bulk IN");
    match usbip.next().await.expect("resp").expect("decode") {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.header.seqnum, 3);
            assert_eq!(ret.status, urb_status::OK);
            assert_eq!(ret.transfer_buffer, block_512);
        }
        other => panic!("unexpected Bulk IN reply: {other:?}"),
    }

    // 4. Slow blocking Bulk IN (seqnum=500) + concurrent EP0 Control (seqnum=501) + USBIP_CMD_UNLINK (-104).
    usbip
        .send(make_bulk_in(500, devid, 1, 512, UrbTransferFlags::empty()))
        .await
        .expect("send blocking Bulk IN");
    usbip
        .send(make_control_in(501, devid, get_dev_desc))
        .await
        .expect("send concurrent EP0 GET_DESCRIPTOR");

    // Control URB 501 must complete while Bulk IN 500 is still blocked!
    let ctrl_resp = tokio::time::timeout(Duration::from_secs(2), usbip.next())
        .await
        .expect("concurrent control URB blocked behind Bulk IN")
        .expect("stream item")
        .expect("decode");
    match ctrl_resp {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.header.seqnum, 501);
            assert_eq!(ret.status, urb_status::OK);
            assert_eq!(ret.actual_length, 18);
        }
        other => panic!("expected RET_SUBMIT(501), got {other:?}"),
    }

    // Cancel blocked Bulk IN 500 via USBIP_CMD_UNLINK (seqnum=502 -> target 500).
    usbip
        .send(UrbRequest::CmdUnlink(UrbCmdUnlink {
            header: UrbHeaderBasic::cmd_unlink(502, devid, UsbIpDirection::In, 1),
            unlink_seqnum: 500,
        }))
        .await
        .expect("send CMD_UNLINK");

    let unlink_resp = tokio::time::timeout(Duration::from_secs(2), usbip.next())
        .await
        .expect("CMD_UNLINK response timed out")
        .expect("stream item")
        .expect("decode");
    match unlink_resp {
        UrbResponse::RetUnlink(ret) => {
            assert_eq!(ret.header.seqnum, 502);
            assert_eq!(ret.status, urb_status::ECONNRESET); // -104
        }
        other => panic!("expected RET_UNLINK(-104), got {other:?}"),
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        adb_mock.cancelled_urb_count() >= 1,
        "backend must observe cancellation on CMD_UNLINK"
    );

    // 5. Single-use session_token replay rejection: reusing already-consumed token on :32400 fails.
    {
        let mut replay_stream = client_b
            .dial("lab-host-a", TEST_DATA_PORT)
            .await
            .expect("dial data port for replay test");
        write_data_handshake(
            &mut replay_stream,
            &DataStreamHandshake::new(token.clone(), "2-3"),
        )
        .await
        .expect("write replayed handshake");
        let _ = write_op_request(&mut replay_stream, &OpRequest::import("2-3")).await;
        let replay_reply = tokio::time::timeout(
            Duration::from_secs(2),
            read_op_reply(&mut replay_stream, &CodecLimits::default()),
        )
        .await
        .expect("replay connection must close promptly");
        assert!(
            replay_reply.is_err(),
            "DataPlaneServer must reject replayed single-use session_token"
        );
    }

    drop(usbip);
    let _ = bridge.shutdown().await;
    ctrl_b
        .release_lease(&acquired.lease.lease_id)
        .await
        .expect("release lease");
    ctrl_b.close();
    services_a.shutdown().await;
}

#[tokio::test]
async fn e2e_android_adb_to_fastboot_companion_port_reenumeration() {
    let hub = MockMeshHub::new();
    let (host_a, _) =
        start_mock_peer(&hub, "host-a", "lab-host-a", "lab@corp.dev", &["tag:host"]).await;
    let (client_b, _) = start_mock_peer(
        &hub,
        "client-b",
        "flash-client-b",
        "alice@corp.dev",
        &["tag:flasher"],
    )
    .await;

    // Configure MockFlashDeviceBackend with 300ms USB3 ADB ("2-3") -> USB2 Fastboot ("1-3") delay.
    let mock_cfg = MockFlashConfig {
        adb_busid: "2-3".to_string(),
        fastboot_busid: "1-3".to_string(),
        reenumeration_delay: Duration::from_millis(300),
        ..MockFlashConfig::default()
    };
    let adb_mock = MockFlashDeviceBackend::with_config(mock_cfg, MockPhoneMode::Adb);
    let mut mock_events = adb_mock.subscribe_reenumeration();

    let registry = Arc::new(DeviceRegistry::new());
    registry.register_with_busid("2-3", adb_mock.clone());

    let (daemon_a, services_a) =
        start_host_daemon(Arc::clone(&host_a), Arc::clone(&registry)).await;

    // Share physical USB3 slot "2-3" paired with USB2 companion port "1-3".
    daemon_a.leases().share_slot(
        "2-3",
        ShareMode::PortSticky(usb3_with_usb2_companion_slot()),
        AccessPolicy::allow_all_tailnet(),
        Some(present_adb_device()),
    );

    // Bridge mock device disconnect/re-enumeration callbacks into Host A's DeviceRegistry + LeaseManager.
    let hotplug_registry = Arc::clone(&registry);
    let hotplug_leases = Arc::clone(daemon_a.leases());
    let fastboot_backend_slot: Arc<std::sync::Mutex<Option<Arc<MockFlashDeviceBackend>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let fb_slot_for_task = Arc::clone(&fastboot_backend_slot);
    let hotplug_task = tokio::spawn(async move {
        while let Ok(ev) = mock_events.recv().await {
            match ev {
                ReenumerationEvent::Disconnected { old_busid, .. } => {
                    hotplug_registry.unregister(&old_busid);
                    hotplug_leases.on_device_departed("2", &[3], "adb reboot bootloader");
                }
                ReenumerationEvent::Reenumerated {
                    new_busid, device, ..
                } => {
                    *fb_slot_for_task.lock().unwrap() = Some(Arc::clone(&device));
                    // Register in DeviceRegistry BEFORE notifying lease manager so immediate
                    // client OP_REQ_IMPORT on SlotDeviceReady never races.
                    hotplug_registry.register_with_busid(new_busid, device);
                    hotplug_leases.on_device_arrived(present_fastboot_device());
                }
            }
        }
    });

    // Client B starts StickyAttachSupervisor with an injectable RecordingAttachHook.
    let (hook, mut attach_events) = RecordingAttachHook::new();
    let supervisor = StickyAttachSupervisor::start(
        Arc::clone(&client_b),
        StickyAttachConfig {
            peer_addr: "lab-host-a".to_string(),
            control_port: TEST_CONTROL_PORT,
            slot_id: "2-3".to_string(),
            sticky: true,
            prewarm_pool_size: 2,
            derp_warn_rtt_ms: 40.0,
        },
        None,
        Some(hook),
    )
    .await
    .expect("start StickyAttachSupervisor");

    // 1. Observe initial ADB attachment on USB3 port "2-3" (18d1:4ee7).
    let adb_bridge_addr = match tokio::time::timeout(Duration::from_secs(2), attach_events.recv())
        .await
        .expect("initial Attached event timeout")
        .expect("initial event")
    {
        StickyAttachEvent::Attached {
            slot_id,
            busid,
            local_bridge_addr,
            device,
            ..
        } => {
            assert_eq!(slot_id, "2-3");
            assert_eq!(busid, "2-3");
            assert_eq!(device.vid, MOCK_ANDROID_VID);
            assert_eq!(device.pid, MOCK_ADB_PID);
            assert_eq!(device.speed, UsbSpeed::Super);
            assert_eq!(device.inferred_mode, InferredDeviceMode::Adb);
            local_bridge_addr
        }
        other => panic!("expected initial Attached event, got {other:?}"),
    };

    // 2. Connect to ADB bridge, import "2-3" (18d1:4ee7), and send Bulk OUT "reboot:bootloader".
    let (mut adb_usbip, adb_dev) = connect_usbip_over_bridge(adb_bridge_addr, "2-3").await;
    assert_eq!(adb_dev.id_vendor, MOCK_ANDROID_VID);
    assert_eq!(adb_dev.id_product, MOCK_ADB_PID);
    assert_eq!(adb_dev.speed_enum(), UsbIpSpeed::Super);

    let reboot_sent_at = Instant::now();
    adb_usbip
        .send(make_bulk_out(
            1,
            adb_dev.devid(),
            1,
            Bytes::from_static(b"reboot:bootloader"),
            UrbTransferFlags::empty(),
        ))
        .await
        .expect("send reboot:bootloader");
    let reboot_ack = adb_usbip.next().await.expect("reboot ack").expect("decode");
    assert!(matches!(
        reboot_ack,
        UrbResponse::RetSubmit(ret) if ret.header.seqnum == 1 && ret.status == urb_status::OK
    ));
    drop(adb_usbip);

    // 3. Assert Client B observes SlotReenumerating, followed by Fastboot Attached on companion port "1-3" (< 1500ms).
    let mut saw_reenumerating = false;
    let fastboot_bridge_addr = loop {
        let elapsed = reboot_sent_at.elapsed();
        assert!(
            elapsed < Duration::from_millis(1500),
            "re-enumeration took too long: {elapsed:?}"
        );
        let remaining = Duration::from_millis(1500).saturating_sub(elapsed);
        let ev = tokio::time::timeout(remaining, attach_events.recv())
            .await
            .expect("timed out waiting for Fastboot re-attachment within 1500ms")
            .expect("attach event channel closed");

        match ev {
            StickyAttachEvent::Reenumerating { slot_id, .. } => {
                assert_eq!(slot_id, "2-3");
                saw_reenumerating = true;
            }
            StickyAttachEvent::Attached {
                slot_id,
                busid,
                local_bridge_addr,
                device,
                ..
            } => {
                assert!(
                    saw_reenumerating,
                    "must observe Reenumerating before Fastboot re-attachment"
                );
                assert_eq!(slot_id, "2-3");
                assert_eq!(busid, "1-3");
                assert_eq!(device.vid, MOCK_ANDROID_VID);
                assert_eq!(device.pid, MOCK_FASTBOOT_PID);
                assert_eq!(device.speed, UsbSpeed::High);
                assert_eq!(device.inferred_mode, InferredDeviceMode::Fastboot);
                assert_ne!(local_bridge_addr, adb_bridge_addr);
                break local_bridge_addr;
            }
            StickyAttachEvent::LinkWarning { .. } => {}
            other => panic!("unexpected StickyAttachEvent during re-enumeration: {other:?}"),
        }
    };
    assert!(
        reboot_sent_at.elapsed() < Duration::from_millis(1500),
        "ADB -> Fastboot reattach exceeded 1500ms SLA"
    );

    // 4. Connect to new Fastboot LoopbackBridge, OP_REQ_IMPORT ("1-3", 18d1:4ee0), and flash!
    let (mut fb_usbip, fb_dev) = connect_usbip_over_bridge(fastboot_bridge_addr, "1-3").await;
    assert_eq!(fb_dev.busid_str(), "1-3");
    assert_eq!(fb_dev.id_vendor, MOCK_ANDROID_VID);
    assert_eq!(fb_dev.id_product, MOCK_FASTBOOT_PID);
    assert_eq!(fb_dev.speed_enum(), UsbIpSpeed::High);
    let fb_devid = fb_dev.devid();

    // Fastboot getvar:product
    fb_usbip
        .send(make_bulk_out(
            10,
            fb_devid,
            1,
            Bytes::from_static(b"getvar:product"),
            UrbTransferFlags::empty(),
        ))
        .await
        .expect("send fastboot getvar");
    let _ = fb_usbip.next().await.expect("out ack").expect("decode");
    fb_usbip
        .send(make_bulk_in(11, fb_devid, 1, 64, UrbTransferFlags::empty()))
        .await
        .expect("send fastboot getvar IN");
    match fb_usbip.next().await.expect("in resp").expect("decode") {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.status, urb_status::OK);
            assert_eq!(
                ret.transfer_buffer,
                Bytes::from_static(b"OKAYtailcable-mock")
            );
        }
        other => panic!("unexpected fastboot getvar response: {other:?}"),
    }

    // Fastboot flash:boot + 1024B ZLP firmware block verification
    fb_usbip
        .send(make_bulk_out(
            12,
            fb_devid,
            1,
            Bytes::from_static(b"flash:boot"),
            UrbTransferFlags::empty(),
        ))
        .await
        .expect("send fastboot flash:boot");
    let _ = fb_usbip.next().await.expect("flash ack").expect("decode");
    fb_usbip
        .send(make_bulk_in(13, fb_devid, 1, 64, UrbTransferFlags::empty()))
        .await
        .expect("read flash OKAY");
    match fb_usbip.next().await.expect("flash resp").expect("decode") {
        UrbResponse::RetSubmit(ret) => {
            assert_eq!(ret.status, urb_status::OK);
            assert_eq!(ret.transfer_buffer, Bytes::from_static(b"OKAY"));
        }
        other => panic!("unexpected fastboot flash response: {other:?}"),
    }

    let fw_chunk = Bytes::from(vec![0xCC; 1024]);
    fb_usbip
        .send(make_bulk_out(
            14,
            fb_devid,
            1,
            fw_chunk.clone(),
            UrbTransferFlags::ZERO_PACKET,
        ))
        .await
        .expect("send 1024B firmware chunk");
    fb_usbip
        .send(make_bulk_in(
            15,
            fb_devid,
            1,
            1024,
            UrbTransferFlags::empty(),
        ))
        .await
        .expect("read echoed firmware chunk");

    let mut fb_replies = HashMap::new();
    for _ in 0..2 {
        match fb_usbip.next().await.expect("reply").expect("decode") {
            UrbResponse::RetSubmit(ret) => {
                assert_eq!(ret.status, urb_status::OK);
                fb_replies.insert(ret.header.seqnum, ret);
            }
            other => panic!("unexpected firmware reply: {other:?}"),
        }
    }
    assert_eq!(fb_replies.get(&14).unwrap().actual_length, 1024);
    assert_eq!(fb_replies.get(&15).unwrap().transfer_buffer, fw_chunk);
    let fb_mock = fastboot_backend_slot
        .lock()
        .unwrap()
        .clone()
        .expect("fastboot backend registered on re-enumeration");
    assert_eq!(
        fb_mock.zlp_sent_count(),
        1,
        "1024B Fastboot firmware transfer with URB_ZERO_PACKET must trigger ZLP"
    );

    drop(fb_usbip);
    supervisor.shutdown().await;
    hotplug_task.abort();
    services_a.shutdown().await;
}

#[tokio::test]
async fn e2e_derp_relay_pre_flash_warning() {
    let hub = MockMeshHub::new();
    let (host_a, host_a_ip) =
        start_mock_peer(&hub, "host-a", "lab-host-a", "lab@corp.dev", &["tag:host"]).await;
    let (client_b, client_b_ip) = start_mock_peer(
        &hub,
        "client-b",
        "flash-client-b",
        "alice@corp.dev",
        &["tag:flasher"],
    )
    .await;

    // Simulate DERP relay through Tokyo ("tok") in both directions.
    let derp_quality = LinkQuality {
        path: LinkPath::DerpRelay {
            region: "tok".to_string(),
        },
        rtt_ms: 68.5,
    };
    hub.set_link_quality(client_b_ip, derp_quality.clone());
    hub.set_link_quality(host_a_ip, derp_quality);

    let registry = Arc::new(DeviceRegistry::new());
    registry.register(MockFlashDeviceBackend::new_adb());
    let (daemon_a, services_a) = start_host_daemon(Arc::clone(&host_a), registry).await;
    daemon_a.leases().share_slot(
        "2-3",
        ShareMode::PortSticky(usb3_with_usb2_companion_slot()),
        AccessPolicy::allow_all_tailnet(),
        Some(present_adb_device()),
    );

    // 1. Direct ControlClient telemetry check.
    let ctrl_b = ControlClient::connect(client_b.as_ref(), "lab-host-a", TEST_CONTROL_PORT)
        .await
        .expect("connect control B");
    let first_event = tokio::time::timeout(Duration::from_secs(2), ctrl_b.recv_event())
        .await
        .expect("initial LinkTelemetry timed out")
        .expect("telemetry event");
    match first_event {
        HostPushEvent::LinkTelemetry(tel) => {
            assert!(!tel.direct_p2p);
            assert_eq!(tel.derp_region.as_deref(), Some("tok"));
            assert!((tel.rtt_ms - 68.5).abs() < 0.01);
            let warn = evaluate_flash_warning(&tel, 40.0).expect("DERP must produce warning");
            assert!(warn.contains("DERP") && warn.contains("tok"));
        }
        other => panic!("expected initial LinkTelemetry event, got {other:?}"),
    }
    ctrl_b.close();

    // 2. StickyAttachSupervisor emits StickyAttachEvent::LinkWarning and updates snapshot.
    let (hook, mut attach_events) = RecordingAttachHook::new();
    let supervisor = StickyAttachSupervisor::start(
        Arc::clone(&client_b),
        StickyAttachConfig {
            peer_addr: "lab-host-a".to_string(),
            control_port: TEST_CONTROL_PORT,
            slot_id: "2-3".to_string(),
            sticky: true,
            prewarm_pool_size: 1,
            derp_warn_rtt_ms: 40.0,
        },
        None,
        Some(hook),
    )
    .await
    .expect("start StickyAttachSupervisor under DERP");

    let mut warning_text = None;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(rem, attach_events.recv()).await {
            Ok(Some(StickyAttachEvent::LinkWarning { slot_id, warning })) => {
                assert_eq!(slot_id, "2-3");
                warning_text = Some(warning);
                break;
            }
            Ok(Some(_)) => continue,
            _ => break,
        }
    }

    let warning = warning_text.expect("StickyAttachSupervisor must emit DERP LinkWarning");
    assert!(
        warning.contains("DERP") && warning.contains("tok"),
        "unexpected DERP warning text: {warning}"
    );
    let snapshot = supervisor.info().await;
    assert_eq!(snapshot.link_warning.as_deref(), Some(warning.as_str()));

    supervisor.shutdown().await;
    services_a.shutdown().await;
}
