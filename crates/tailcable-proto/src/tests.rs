use bytes::BytesMut;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::codec::{Decoder, Encoder, Framed};

use crate::{
    infer_device_mode, normalize_bus_id, read_data_handshake, write_data_handshake, AccessPolicy,
    ClientCapabilities, ControlCodec, ControlError, ControlErrorCode, ControlFrame, ControlRequest,
    ControlResponse, DataHandshakeCodec, DataStreamHandshake, FastPathKind, HostPushEvent,
    InferredDeviceMode, LeaseInfo, LinkTelemetry, PhysicalSlotId, PolicyDecision, PortAddress,
    ProtoError, ShareMode, SharedSlotInfo, SlotState, UsbDeviceSummary, UsbInterfaceSummary,
    UsbSpeed, CONTROL_PROTOCOL_VERSION, DEFAULT_DATA_PORT,
};

fn iface(
    num: u8,
    class: u8,
    subclass: u8,
    protocol: u8,
    name: Option<&str>,
) -> UsbInterfaceSummary {
    UsbInterfaceSummary {
        interface_number: num,
        class,
        subclass,
        protocol,
        interface_name: name.map(str::to_string),
    }
}

#[test]
fn normalize_bus_id_preserves_short_hex_and_hashes_windows_pnp_deterministically() {
    // Linux numeric bus IDs preserved verbatim
    assert_eq!(normalize_bus_id("1"), "1");
    assert_eq!(normalize_bus_id("12"), "12");
    assert_eq!(normalize_bus_id("  12  "), "12");

    // macOS hex bus IDs preserved verbatim (up to 8 ASCII hex digits)
    assert_eq!(normalize_bus_id("00"), "00");
    assert_eq!(normalize_bus_id("01"), "01");
    assert_eq!(normalize_bus_id("14"), "14");
    assert_eq!(normalize_bus_id("02000000"), "02000000");

    // Windows PnP location strings deterministically mapped into 100..=9999
    let win_xhci = "PCIROOT(0)#PCI(1400)#USBROOT(0)";
    let norm_xhci = normalize_bus_id(win_xhci);
    let parsed_xhci: u16 = norm_xhci.parse().expect("decimal u16");
    assert!((100..=9999).contains(&parsed_xhci));
    // Determinism & idempotence
    assert_eq!(normalize_bus_id(win_xhci), norm_xhci);
    assert_eq!(normalize_bus_id(&norm_xhci), norm_xhci);

    // Distinct PCIe bridge paths hash to distinct normalized IDs in 100..=9999
    let bridge_a = "PCIROOT(0)#PCI(1C04)#PCI(0000)#USBROOT(0)";
    let bridge_b = "PCIROOT(0)#PCI(1C05)#PCI(0000)#USBROOT(0)";
    let norm_a = normalize_bus_id(bridge_a);
    let norm_b = normalize_bus_id(bridge_b);
    let parsed_a: u16 = norm_a.parse().expect("bridge_a decimal u16");
    let parsed_b: u16 = norm_b.parse().expect("bridge_b decimal u16");
    assert!((100..=9999).contains(&parsed_a));
    assert!((100..=9999).contains(&parsed_b));
    assert_ne!(norm_a, norm_b);
    assert_eq!(normalize_bus_id(&norm_a), norm_a);
    assert_eq!(normalize_bus_id(&norm_b), norm_b);

    // Max hub depth busid remains well under USB/IP's 31-byte limit
    let deep_busid =
        PortAddress::new(norm_xhci.clone(), vec![15, 14, 13, 12, 11, 10, 9]).canonical_id();
    assert!(deep_busid.len() <= 31, "deep busid too long: {deep_busid}");

    // Empty / whitespace fallback produces a valid deterministic ID in 100..=9999
    let empty_norm = normalize_bus_id("");
    let ws_norm = normalize_bus_id("   ");
    assert_eq!(empty_norm, ws_norm);
    let parsed_empty: u16 = empty_norm.parse().expect("empty fallback decimal u16");
    assert!((100..=9999).contains(&parsed_empty));
    assert_eq!(normalize_bus_id(&empty_norm), empty_norm);
}

#[test]
fn physical_slot_matches_primary_and_usb2_usb3_companion_ports() {
    // Phone enumerates on USB 3.0 bus 2 port [3] in ADB mode,
    // and drops to USB 2.0 bus 1 port [3] in Fastboot/EDL mode.
    let mut slot = PhysicalSlotId::with_companion_ports(
        "2",
        vec![3],
        vec![
            PortAddress::new("1", vec![3]),
            PortAddress::new("2", vec![3]), // duplicate of primary should be ignored
            PortAddress::new("1", vec![3]), // duplicate companion should be deduplicated
        ],
    );

    assert_eq!(slot.companion_ports.len(), 1);
    assert_eq!(slot.canonical_id(), "2-3");
    assert!(slot.matches_port("2", &[3]));
    assert!(slot.matches_port("1", &[3]));
    assert!(!slot.matches_port("1", &[4]));
    assert!(!slot.matches_port("2", &[3, 1]));

    // Hub cascade companion port: USB3 2-1.4 paired with USB2 1-1.4
    slot.add_companion_port(PortAddress::new("1", vec![1, 4]));
    assert!(slot.matches_port("1", &[1, 4]));
    assert_eq!(slot.all_addresses().len(), 3);

    // Overlap check between two PhysicalSlotId descriptions referencing the same socket
    let companion_view =
        PhysicalSlotId::with_companion_ports("1", vec![3], vec![PortAddress::new("2", vec![3])]);
    assert!(slot.overlaps(&companion_view));

    let unrelated = PhysicalSlotId::new("3", vec![2]);
    assert!(!slot.overlaps(&unrelated));
}

#[test]
fn port_address_canonical_parse_and_display() {
    let addr = PortAddress::parse_canonical("1-2.3.4").expect("valid canonical id");
    assert_eq!(addr.bus_id, "1");
    assert_eq!(addr.port_chain, vec![2, 3, 4]);
    assert_eq!(addr.to_string(), "1-2.3.4");

    // Bus IDs containing hyphens (e.g. PCI controller prefix)
    let hyphen_bus = PortAddress::parse_canonical("pci-0000:00:14.0-2.1").expect("valid bus id");
    assert_eq!(hyphen_bus.bus_id, "pci-0000:00:14.0");
    assert_eq!(hyphen_bus.port_chain, vec![2, 1]);

    assert!(PortAddress::parse_canonical("invalid").is_none());
    assert!(PortAddress::parse_canonical("-1.2").is_none());
    assert!(PortAddress::parse_canonical("1-").is_none());
    assert!(PortAddress::parse_canonical("1-2..3").is_none());
    assert!(PortAddress::parse_canonical("1-999").is_none());
}

#[test]
fn infer_device_mode_covers_mobile_and_embedded_targets() {
    // Google Pixel ADB (interface ff/42/01)
    assert_eq!(
        infer_device_mode(
            0x18d1,
            0x4ee7,
            0x00,
            0x00,
            0x00,
            &[iface(0, 0xff, 0x42, 0x01, Some("ADB Interface"))],
            Some("Pixel 9"),
        ),
        InferredDeviceMode::Adb
    );

    // OEM-agnostic Android ADB (e.g. Xiaomi VID:PID detected via class triple)
    assert_eq!(
        infer_device_mode(
            0x2717,
            0xff48,
            0x00,
            0x00,
            0x00,
            &[
                iface(0, 0x06, 0x01, 0x01, Some("MTP")),
                iface(1, 0xff, 0x42, 0x01, None),
            ],
            Some("Xiaomi Phone"),
        ),
        InferredDeviceMode::Adb
    );

    // Google Pixel Fastboot (interface ff/42/03)
    assert_eq!(
        infer_device_mode(
            0x18d1,
            0x4ee0,
            0x00,
            0x00,
            0x00,
            &[iface(0, 0xff, 0x42, 0x03, Some("Android Fastboot"))],
            Some("Android"),
        ),
        InferredDeviceMode::Fastboot
    );

    // OEM-agnostic Fastboot via interface triple only
    assert_eq!(
        infer_device_mode(
            0x2a70,
            0x9011,
            0x00,
            0x00,
            0x00,
            &[iface(0, 0xff, 0x42, 0x03, None)],
            None,
        ),
        InferredDeviceMode::Fastboot
    );

    // Qualcomm EDL 9008
    assert_eq!(
        infer_device_mode(
            0x05c6,
            0x9008,
            0x00,
            0x00,
            0x00,
            &[iface(0, 0xff, 0xff, 0xff, None)],
            Some("QUSB_BULK"),
        ),
        InferredDeviceMode::QualcommEdl
    );

    // MediaTek BROM & Preloader
    assert_eq!(
        infer_device_mode(
            0x0e8d,
            0x0003,
            0x02,
            0x00,
            0x00,
            &[],
            Some("MT65xx BootROM")
        ),
        InferredDeviceMode::MtkBrom
    );
    assert_eq!(
        infer_device_mode(
            0x0e8d,
            0x2000,
            0x02,
            0x00,
            0x00,
            &[],
            Some("MT65xx Preloader")
        ),
        InferredDeviceMode::MtkBrom
    );

    // STM32 DFU Bootloader
    assert_eq!(
        infer_device_mode(
            0x0483,
            0xdf11,
            0x00,
            0x00,
            0x00,
            &[iface(0, 0xfe, 0x01, 0x02, Some("@Internal Flash"))],
            Some("STM32 BOOTLOADER"),
        ),
        InferredDeviceMode::Dfu
    );

    // Generic USB-IF DFU device (unknown VID:PID)
    assert_eq!(
        infer_device_mode(
            0x1209,
            0x0001,
            0x00,
            0x00,
            0x00,
            &[iface(0, 0xfe, 0x01, 0x02, None)],
            None,
        ),
        InferredDeviceMode::Dfu
    );

    // STM32 ST-Link V2-1 composite (Debug + CDC VCP + Mass Storage -> should infer JtagSwd)
    assert_eq!(
        infer_device_mode(
            0x0483,
            0x374b,
            0xef,
            0x02,
            0x01,
            &[
                iface(0, 0xff, 0xff, 0xff, Some("ST-Link Debug")),
                iface(1, 0x08, 0x06, 0x50, Some("ST-Link Mass storage")),
                iface(2, 0x02, 0x02, 0x01, Some("ST-Link VCP Ctrl")),
            ],
            Some("STM32 STLink"),
        ),
        InferredDeviceMode::JtagSwd
    );

    // STM32 Virtual COM Port
    assert_eq!(
        infer_device_mode(
            0x0483,
            0x5740,
            0x02,
            0x00,
            0x00,
            &[iface(0, 0x02, 0x02, 0x01, None)],
            Some("STM32 Virtual ComPort"),
        ),
        InferredDeviceMode::CdcSerial
    );

    // ESP32 via CP2102 and CH340 USB-to-UART bridges (vendor class 0xFF)
    assert_eq!(
        infer_device_mode(
            0x10c4,
            0xea60,
            0x00,
            0x00,
            0x00,
            &[iface(0, 0xff, 0x00, 0x00, None)],
            Some("CP2102 USB to UART Bridge Controller"),
        ),
        InferredDeviceMode::CdcSerial
    );
    assert_eq!(
        infer_device_mode(
            0x1a86,
            0x7523,
            0xff,
            0x00,
            0x00,
            &[iface(0, 0xff, 0x01, 0x02, None)],
            Some("USB Serial"),
        ),
        InferredDeviceMode::CdcSerial
    );

    // ESP32-S3 built-in USB JTAG/serial debug unit
    assert_eq!(
        infer_device_mode(
            0x303a,
            0x1001,
            0xef,
            0x02,
            0x01,
            &[
                iface(0, 0x02, 0x02, 0x00, None),
                iface(2, 0xff, 0xff, 0x01, None),
            ],
            Some("USB JTAG/serial debug unit"),
        ),
        InferredDeviceMode::JtagSwd
    );

    // ESP32-S2 native CDC serial
    assert_eq!(
        infer_device_mode(
            0x303a,
            0x0002,
            0x02,
            0x00,
            0x00,
            &[iface(0, 0x02, 0x02, 0x00, None)],
            Some("ESP32-S2"),
        ),
        InferredDeviceMode::CdcSerial
    );

    // RP2040 UF2 BOOTSEL
    assert_eq!(
        infer_device_mode(
            0x2e8a,
            0x0003,
            0x00,
            0x00,
            0x00,
            &[iface(0, 0x08, 0x06, 0x50, None)],
            Some("RP2 Boot"),
        ),
        InferredDeviceMode::Uf2MassStorage
    );

    // Regular USB flash drive
    assert_eq!(
        infer_device_mode(
            0x0781,
            0x5583,
            0x00,
            0x00,
            0x00,
            &[iface(0, 0x08, 0x06, 0x50, None)],
            Some("Ultra Fit"),
        ),
        InferredDeviceMode::MassStorage
    );

    // Unrelated USB HID keyboard
    assert_eq!(
        infer_device_mode(
            0x046d,
            0xc31c,
            0x00,
            0x00,
            0x00,
            &[iface(0, 0x03, 0x01, 0x01, None)],
            Some("USB Keyboard"),
        ),
        InferredDeviceMode::Unknown
    );
}

#[test]
fn share_mode_matches_port_sticky_and_device_match() {
    let slot =
        PhysicalSlotId::with_companion_ports("2", vec![3], vec![PortAddress::new("1", vec![3])]);
    let dev = UsbDeviceSummary {
        vid: 0x18d1,
        pid: 0x4ee0,
        manufacturer: Some("Google".to_string()),
        product: Some("Pixel Fastboot".to_string()),
        serial: Some("SER12345".to_string()),
        speed: UsbSpeed::High,
        device_class: 0,
        device_subclass: 0,
        device_protocol: 0,
        interfaces: vec![iface(0, 0xff, 0x42, 0x03, None)],
        inferred_mode: InferredDeviceMode::Fastboot,
    };

    let sticky = ShareMode::PortSticky(slot);
    assert!(sticky.matches_device("2", &[3], &dev));
    assert!(sticky.matches_device("1", &[3], &dev));
    assert!(!sticky.matches_device("1", &[4], &dev));

    let exact = ShareMode::DeviceMatch {
        vid: 0x18d1,
        pid: 0x4ee0,
        serial: Some("SER12345".to_string()),
    };
    assert!(exact.matches_device("9", &[9], &dev));

    let wrong_serial = ShareMode::DeviceMatch {
        vid: 0x18d1,
        pid: 0x4ee0,
        serial: Some("OTHER".to_string()),
    };
    assert!(!wrong_serial.matches_device("2", &[3], &dev));
}

#[test]
fn access_policy_evaluates_peers_tags_and_exclusivity() {
    // Open to all Tailnet peers when allow lists are empty
    let open = AccessPolicy::allow_all_tailnet();
    assert!(open.is_peer_allowed("any-host", "n1", "alice@example.com", &[]));
    assert!(open.exclusive);

    // Peer hostname / user login allow list (case-insensitive)
    let by_peer = AccessPolicy::for_peers(["dev-macbook", "ci@example.com"]);
    assert_eq!(
        by_peer.evaluate("DEV-MACBOOK", "node-2", "bob@example.com", &[]),
        PolicyDecision::Allowed
    );
    assert_eq!(
        by_peer.evaluate("runner-01", "node-3", "CI@example.com", &[]),
        PolicyDecision::Allowed
    );
    assert!(!by_peer.is_peer_allowed("untrusted-host", "node-9", "mallory@example.com", &[]));

    // ACL tag allow list (normalizes optional "tag:" prefix)
    let by_tag = AccessPolicy::for_tags(["tag:flasher", "embedded-lab"]);
    assert!(by_tag.is_peer_allowed(
        "win-box",
        "node-4",
        "dev@example.com",
        &["flasher".to_string()]
    ));
    assert!(by_tag.is_peer_allowed(
        "linux-box",
        "node-5",
        "dev@example.com",
        &["tag:EMBEDDED-LAB".to_string()]
    ));
    assert!(!by_tag.is_peer_allowed(
        "guest-box",
        "node-6",
        "guest@example.com",
        &["tag:viewer".to_string()]
    ));

    // Exclusive vs non-exclusive lease acquisition
    assert!(by_peer.can_acquire_lease(None, "dev-macbook"));
    assert!(by_peer.can_acquire_lease(Some("dev-macbook"), "DEV-MACBOOK"));
    assert!(!by_peer.can_acquire_lease(Some("dev-macbook"), "win-flasher"));

    let mut shared = AccessPolicy::allow_all_tailnet();
    shared.exclusive = false;
    assert!(shared.can_acquire_lease(Some("dev-macbook"), "win-flasher"));
}

#[test]
fn usb_speed_round_trips_with_usbip_wire_values() {
    let cases = [
        (UsbSpeed::Unknown, 0, false),
        (UsbSpeed::Low, 1, false),
        (UsbSpeed::Full, 2, false),
        (UsbSpeed::High, 3, false),
        (UsbSpeed::Wireless, 4, false),
        (UsbSpeed::Super, 5, true),
        (UsbSpeed::SuperPlus, 6, true),
    ];
    for (speed, raw, is_ss) in cases {
        assert_eq!(speed.to_usbip_speed(), raw);
        assert_eq!(UsbSpeed::from_usbip_speed(raw), speed);
        assert_eq!(speed.is_super_speed(), is_ss);
    }
    assert_eq!(UsbSpeed::from_usbip_speed(99), UsbSpeed::Unknown);
}

#[tokio::test]
async fn control_codec_round_trips_requests_responses_and_events() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let mut client = Framed::new(client_io, ControlCodec::new());
    let mut server = Framed::new(server_io, ControlCodec::new());

    let slot =
        PhysicalSlotId::with_companion_ports("2", vec![3], vec![PortAddress::new("1", vec![3])]);
    let device = UsbDeviceSummary {
        vid: 0x18d1,
        pid: 0x4ee7,
        manufacturer: Some("Google".into()),
        product: Some("Pixel 9".into()),
        serial: Some("ABC123".into()),
        speed: UsbSpeed::Super,
        device_class: 0,
        device_subclass: 0,
        device_protocol: 0,
        interfaces: vec![iface(0, 0xff, 0x42, 0x01, Some("ADB"))],
        inferred_mode: InferredDeviceMode::Adb,
    };

    let frames = vec![
        ControlFrame::request(1, ControlRequest::ListSharedSlots),
        ControlFrame::response(
            1,
            ControlResponse::SharedSlots {
                slots: vec![SharedSlotInfo {
                    slot_id: "2-3".into(),
                    share_mode: ShareMode::PortSticky(slot),
                    policy: AccessPolicy::for_peers(["dev-macbook"]),
                    state: SlotState::Available,
                    busid: Some("2-3".into()),
                    current_device: Some(device.clone()),
                    active_lease_holder: None,
                    host_os: Some("macos".into()),
                    preferred_fast_path: Some(FastPathKind::Storage),
                    storage_volume_name: Some("Ventoy".into()),
                }],
            },
        ),
        ControlFrame::request(
            2,
            ControlRequest::AcquireLease {
                slot_id: "2-3".into(),
                client_capabilities: ClientCapabilities {
                    platform: "macos".into(),
                    supports_usbip: true,
                    supports_fastpath_serial: true,
                    supports_fastpath_adb: true,
                    supports_fastpath_storage: true,
                    supports_fastpath_storage_nfs: true,
                    sticky_reenumeration: true,
                },
            },
        ),
        ControlFrame::response(
            2,
            ControlResponse::LeaseAcquired {
                lease: LeaseInfo {
                    lease_id: "lease-001".into(),
                    slot_id: "2-3".into(),
                    holder_peer: "dev-macbook".into(),
                    expires_at_unix_ms: 1_700_000_030_000,
                    heartbeat_interval_ms: 5_000,
                    reenumeration_grace_ms: 30_000,
                },
                busid: Some("2-3".into()),
                device: Some(Box::new(device.clone())),
                session_token: Some("tok-one-time-1".into()),
                data_port: DEFAULT_DATA_PORT,
                preferred_fast_path: Some(FastPathKind::Storage),
                storage_volume_name: Some("Ventoy".into()),
            },
        ),
        ControlFrame::request(
            3,
            ControlRequest::Heartbeat {
                lease_id: "lease-001".into(),
            },
        ),
        ControlFrame::response(
            3,
            ControlResponse::HeartbeatAck {
                lease_id: "lease-001".into(),
                expires_at_unix_ms: 1_700_000_060_000,
            },
        ),
        ControlFrame::request(
            4,
            ControlRequest::RequestFastPath {
                slot_id: "2-3".into(),
                kind: FastPathKind::Storage,
            },
        ),
        ControlFrame::response(
            4,
            ControlResponse::FastPathReady {
                slot_id: "2-3".into(),
                kind: FastPathKind::Storage,
                session_token: "tok-storage-1".into(),
                data_port: DEFAULT_DATA_PORT,
                volume_name: Some("Ventoy".into()),
            },
        ),
        ControlFrame::request(
            5,
            ControlRequest::ReleaseLease {
                lease_id: "lease-001".into(),
            },
        ),
        ControlFrame::response(
            5,
            ControlResponse::Error(ControlError::new(
                ControlErrorCode::Unauthorized,
                "peer not allowed",
            )),
        ),
        ControlFrame::event(HostPushEvent::SlotReenumerating {
            lease_id: "lease-001".into(),
            slot_id: "2-3".into(),
            reason: "usb device disconnected".into(),
            grace_ms: 30_000,
        }),
        ControlFrame::event(HostPushEvent::SlotDeviceReady {
            lease_id: "lease-001".into(),
            slot_id: "2-3".into(),
            busid: "1-3".into(),
            device,
            session_token: "tok-one-time-2".into(),
            data_port: DEFAULT_DATA_PORT,
            preferred_fast_path: None,
            storage_volume_name: None,
        }),
        ControlFrame::event(HostPushEvent::SlotRevoked {
            lease_id: "lease-001".into(),
            slot_id: "2-3".into(),
            reason: "host unshared slot".into(),
        }),
        ControlFrame::event(HostPushEvent::LinkTelemetry(LinkTelemetry {
            direct_p2p: false,
            peer_endpoint: None,
            derp_region: Some("tok".into()),
            rtt_ms: 41.25,
        })),
    ];

    for frame in &frames {
        assert_eq!(frame.version(), CONTROL_PROTOCOL_VERSION);
        assert!(frame.is_compatible());
        client.send(frame.clone()).await.expect("send frame");
        let received = server
            .next()
            .await
            .expect("stream open")
            .expect("decode frame");
        assert_eq!(&received, frame);
    }
}

#[test]
fn control_codec_rejects_unsupported_version_and_oversized_frames() {
    let mut codec = ControlCodec::with_max_frame_len(256);

    // Unsupported version must report ProtoError::UnsupportedVersion even with unknown payload shape
    let bad_ver_json = br#"{"version":99,"kind":"future_variant","x":123}"#;
    let mut buf = BytesMut::new();
    buf.extend_from_slice(&(bad_ver_json.len() as u32).to_be_bytes());
    buf.extend_from_slice(bad_ver_json);

    let err = codec
        .decode(&mut buf)
        .expect_err("must reject unknown protocol version");
    assert!(matches!(
        err,
        ProtoError::UnsupportedVersion {
            found: 99,
            expected: CONTROL_PROTOCOL_VERSION
        }
    ));

    // Empty frame rejection
    let mut empty_buf = BytesMut::from(&0u32.to_be_bytes()[..]);
    assert!(matches!(
        codec.decode(&mut empty_buf),
        Err(ProtoError::EmptyFrame)
    ));

    // Oversized frame rejection on encode
    let huge = ControlFrame::event(HostPushEvent::SlotRevoked {
        lease_id: "l1".into(),
        slot_id: "1-1".into(),
        reason: "x".repeat(512),
    });
    let mut dst = BytesMut::new();
    assert!(matches!(
        codec.encode(huge, &mut dst),
        Err(ProtoError::FrameTooLarge { .. })
    ));
}

#[tokio::test]
async fn data_stream_handshake_leaves_trailing_usbip_bytes_untouched() {
    let (mut client, mut server) = tokio::io::duplex(4096);
    let handshake = DataStreamHandshake::new("tok-abc-123", "1-3");

    // Simulate USB/IP OP_REQ_IMPORT bytes pipelined immediately after the handshake prelude.
    let trailing_usbip_bytes: [u8; 8] = [0x01, 0x11, 0x80, 0x03, 0x00, 0x00, 0x00, 0x00];

    let writer = tokio::spawn(async move {
        write_data_handshake(&mut client, &handshake)
            .await
            .expect("write handshake");
        client
            .write_all(&trailing_usbip_bytes)
            .await
            .expect("write raw usbip");
        client.flush().await.expect("flush");
    });

    let decoded = read_data_handshake(&mut server)
        .await
        .expect("read handshake");
    assert_eq!(decoded.session_token, "tok-abc-123");
    assert_eq!(decoded.busid, "1-3");
    assert_eq!(decoded.fast_path, None);

    // Verify NOT A SINGLE BYTE of the raw USB/IP stream was over-read by the handshake reader.
    let mut next_bytes = [0u8; 8];
    server
        .read_exact(&mut next_bytes)
        .await
        .expect("read trailing usbip bytes");
    assert_eq!(next_bytes, trailing_usbip_bytes);

    writer.await.expect("writer task");
}

#[tokio::test]
async fn data_stream_handshake_fast_path_roundtrip_and_backward_compat() {
    // Legacy JSON without `fast_path` deserializes cleanly with `fast_path: None`.
    let legacy_json = r#"{"session_token":"tok-legacy","busid":"2-1"}"#;
    let legacy: DataStreamHandshake = serde_json::from_str(legacy_json).expect("parse legacy");
    assert_eq!(legacy, DataStreamHandshake::new("tok-legacy", "2-1"));
    assert_eq!(legacy.fast_path, None);
    let reencoded = serde_json::to_string(&legacy).expect("encode legacy");
    assert!(
        !reencoded.contains("fast_path"),
        "fast_path: None must be omitted from JSON for backward compatibility"
    );

    // FastPathKind::Adb handshake round-trips without over-reading trailing 24-byte ADB CNXN header.
    let (mut client, mut server) = tokio::io::duplex(4096);
    let hs = DataStreamHandshake::new_fast_path("tok-adb-1", "1-2", FastPathKind::Adb);
    let adb_cnxn_prefix: [u8; 24] = [
        0x43, 0x4e, 0x58, 0x4e, // "CNXN"
        0x00, 0x00, 0x00, 0x01, // version
        0x00, 0x00, 0x10, 0x00, // maxdata
        0x00, 0x00, 0x00, 0x00, // data_length = 0
        0x00, 0x00, 0x00, 0x00, // data_check = 0
        0xbc, 0xb1, 0xa7, 0xb1, // magic = CNXN ^ 0xffffffff
    ];

    let writer = tokio::spawn(async move {
        write_data_handshake(&mut client, &hs)
            .await
            .expect("write fast_path handshake");
        client
            .write_all(&adb_cnxn_prefix)
            .await
            .expect("write adb cnxn");
        client.flush().await.expect("flush");
    });

    let decoded = read_data_handshake(&mut server)
        .await
        .expect("read fast_path handshake");
    assert_eq!(decoded.session_token, "tok-adb-1");
    assert_eq!(decoded.busid, "1-2");
    assert_eq!(decoded.fast_path, Some(FastPathKind::Adb));

    let mut trailing = [0u8; 24];
    server
        .read_exact(&mut trailing)
        .await
        .expect("read trailing adb bytes");
    assert_eq!(trailing, adb_cnxn_prefix);
    writer.await.expect("writer task");
}

#[test]
fn data_handshake_codec_validates_non_empty_fields() {
    let mut codec = DataHandshakeCodec::new();
    let mut dst = BytesMut::new();

    let invalid = DataStreamHandshake::new("  ", "1-3");
    assert!(matches!(
        codec.encode(invalid, &mut dst),
        Err(ProtoError::InvalidHandshake(_))
    ));

    let valid = DataStreamHandshake::new("secret-token", "2-3");
    codec.encode(valid.clone(), &mut dst).expect("encode valid");
    let decoded = codec
        .decode(&mut dst)
        .expect("decode valid")
        .expect("some handshake");
    assert_eq!(decoded, valid);
}

#[tokio::test]
async fn data_stream_handshake_rejects_empty_and_oversized_wire_frames() {
    // Zero-length frame
    let (mut w1, mut r1) = tokio::io::duplex(64);
    w1.write_all(&0u32.to_be_bytes()).await.expect("write");
    drop(w1);
    assert!(matches!(
        read_data_handshake(&mut r1).await,
        Err(ProtoError::EmptyFrame)
    ));

    // Oversized frame header (> MAX_HANDSHAKE_FRAME_LEN)
    let (mut w2, mut r2) = tokio::io::duplex(64);
    w2.write_all(&((crate::MAX_HANDSHAKE_FRAME_LEN as u32) + 1).to_be_bytes())
        .await
        .expect("write");
    drop(w2);
    assert!(matches!(
        read_data_handshake(&mut r2).await,
        Err(ProtoError::FrameTooLarge { .. })
    ));
}

#[test]
fn control_codec_handles_fragmented_reads() {
    let mut enc = ControlCodec::new();
    let mut dec = ControlCodec::new();
    let frame = ControlFrame::request(42, ControlRequest::ListSharedSlots);

    let mut wire = BytesMut::new();
    enc.encode(frame.clone(), &mut wire).expect("encode");

    // Feed bytes one at a time to ensure streaming length-delimited reassembly works.
    let mut partial = BytesMut::new();
    let mut decoded = None;
    for byte in wire {
        partial.extend_from_slice(&[byte]);
        if let Some(item) = dec.decode(&mut partial).expect("decode step") {
            decoded = Some(item);
        }
    }
    assert_eq!(decoded, Some(frame));
    assert!(partial.is_empty());
}

#[test]
fn storage_fast_path_wire_fields_are_backward_compatible() {
    // Legacy SharedSlotInfo / ClientCapabilities / FastPathReady JSON lacking new storage fields
    // must deserialize cleanly with None / false defaults.
    let legacy_caps: ClientCapabilities = serde_json::from_str(
        r#"{"platform":"macos","supports_usbip":true,"supports_fastpath_adb":true}"#,
    )
    .expect("parse legacy ClientCapabilities");
    assert!(!legacy_caps.supports_fastpath_storage);
    assert!(!legacy_caps.supports_fastpath_storage_nfs);

    let legacy_fp: ControlResponse = serde_json::from_str(
        r#"{"type":"fast_path_ready","slot_id":"2-3","kind":"adb","session_token":"tok","data_port":32400}"#,
    )
    .expect("parse legacy FastPathReady");
    assert!(matches!(
        legacy_fp,
        ControlResponse::FastPathReady {
            kind: FastPathKind::Adb,
            volume_name: None,
            ..
        }
    ));

    let storage_fp: ControlResponse = serde_json::from_str(
        r#"{"type":"fast_path_ready","slot_id":"2-3","kind":"storage","session_token":"tok","data_port":32400,"volume_name":"Ventoy"}"#,
    )
    .expect("parse storage FastPathReady");
    assert!(matches!(
        storage_fp,
        ControlResponse::FastPathReady {
            kind: FastPathKind::Storage,
            volume_name: Some(ref v),
            ..
        } if v == "Ventoy"
    ));

    // FastPathKind::StorageNfs ("storage_nfs") + ClientCapabilities::supports_fastpath_storage_nfs
    let nfs_kind_json =
        serde_json::to_string(&FastPathKind::StorageNfs).expect("serialize StorageNfs");
    assert_eq!(nfs_kind_json, r#""storage_nfs""#);
    let nfs_kind_back: FastPathKind =
        serde_json::from_str(&nfs_kind_json).expect("deserialize StorageNfs");
    assert_eq!(nfs_kind_back, FastPathKind::StorageNfs);

    let nfs_caps = ClientCapabilities {
        platform: "macos".into(),
        supports_usbip: true,
        supports_fastpath_serial: true,
        supports_fastpath_adb: true,
        supports_fastpath_storage: true,
        supports_fastpath_storage_nfs: true,
        sticky_reenumeration: true,
    };
    let nfs_caps_json = serde_json::to_string(&nfs_caps).expect("serialize nfs caps");
    assert!(nfs_caps_json.contains(r#""supports_fastpath_storage_nfs":true"#));
    let nfs_caps_back: ClientCapabilities =
        serde_json::from_str(&nfs_caps_json).expect("deserialize nfs caps");
    assert_eq!(nfs_caps_back, nfs_caps);
    assert!(!ClientCapabilities::default().supports_fastpath_storage_nfs);

    let nfs_fp: ControlResponse = serde_json::from_str(
        r#"{"type":"fast_path_ready","slot_id":"2-3","kind":"storage_nfs","session_token":"tok","data_port":32400,"volume_name":"Drive E"}"#,
    )
    .expect("parse storage_nfs FastPathReady");
    assert!(matches!(
        nfs_fp,
        ControlResponse::FastPathReady {
            kind: FastPathKind::StorageNfs,
            volume_name: Some(ref v),
            ..
        } if v == "Drive E"
    ));
}
