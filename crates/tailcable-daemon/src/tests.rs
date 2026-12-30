use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tailcable_net::{
    AsyncMeshStream, LinkPath, LinkQuality, LocalMockTransport, MeshConfig, MeshTransport,
    MockMeshHub, PeerIdentity,
};
use tailcable_proto::{
    AccessPolicy, ClientCapabilities, ControlErrorCode, DataStreamHandshake, FastPathKind,
    HostPushEvent, InferredDeviceMode, PhysicalSlotId, PortAddress, ShareMode, SlotState,
    UsbDeviceSummary, UsbInterfaceSummary, UsbSpeed,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::bridge::{
    DataPlaneServer, DataSessionContext, DataSessionHandler, LoopbackBridge, PrewarmedStreamPool,
};
use crate::config::{SavedShareConfig, TailCableConfig};
use crate::control::{
    as_control_error, assess_link_quality, evaluate_flash_warning, ControlClient, ControlServer,
    ControlServerConfig,
};
use crate::ipc::{IpcClient, IpcEndpoint, IpcRequest, IpcResponse, LocalUsbDeviceInfo};
use crate::lease::{
    LeaseManagerConfig, PortStickyLeaseManager, PresentUsbDevice, SlotLifecycleState,
    TokenValidationError,
};
use crate::{DaemonError, Result, TailCableDaemon};

fn sample_adb_device() -> UsbDeviceSummary {
    UsbDeviceSummary {
        vid: 0x18d1,
        pid: 0x4ee7,
        manufacturer: Some("Google".into()),
        product: Some("Pixel 9".into()),
        serial: Some("PX9-001".into()),
        speed: UsbSpeed::Super,
        device_class: 0,
        device_subclass: 0,
        device_protocol: 0,
        interfaces: vec![UsbInterfaceSummary {
            interface_number: 0,
            class: 0xff,
            subclass: 0x42,
            protocol: 0x01,
            interface_name: Some("ADB".into()),
        }],
        inferred_mode: InferredDeviceMode::Adb,
    }
}

fn sample_fastboot_device() -> UsbDeviceSummary {
    UsbDeviceSummary {
        vid: 0x18d1,
        pid: 0x4ee0,
        manufacturer: Some("Google".into()),
        product: Some("Android Fastboot".into()),
        serial: Some("PX9-001".into()),
        speed: UsbSpeed::High,
        device_class: 0,
        device_subclass: 0,
        device_protocol: 0,
        interfaces: vec![UsbInterfaceSummary {
            interface_number: 0,
            class: 0xff,
            subclass: 0x42,
            protocol: 0x03,
            interface_name: Some("Fastboot".into()),
        }],
        inferred_mode: InferredDeviceMode::Fastboot,
    }
}

fn peer_id(node_id: &str, hostname: &str, ip_last: u8, tags: &[&str]) -> PeerIdentity {
    PeerIdentity {
        node_id: node_id.to_string(),
        hostname: hostname.to_string(),
        user_login: format!("{hostname}@example.com"),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        tailnet_ip: IpAddr::V4(Ipv4Addr::new(100, 64, 0, ip_last)),
    }
}

fn temp_test_dir(tag: &str) -> std::path::PathBuf {
    let mut rnd = [0u8; 8];
    getrandom::getrandom(&mut rnd).expect("csprng");
    let suffix: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
    std::env::temp_dir().join(format!("tailcable-daemon-{tag}-{suffix}"))
}

struct EchoDataHandler {
    invocations: AtomicUsize,
}

impl EchoDataHandler {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            invocations: AtomicUsize::new(0),
        })
    }

    fn count(&self) -> usize {
        self.invocations.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl DataSessionHandler for EchoDataHandler {
    async fn handle_session(
        &self,
        mut stream: Box<dyn AsyncMeshStream>,
        ctx: DataSessionContext,
    ) -> Result<()> {
        self.invocations.fetch_add(1, Ordering::SeqCst);
        // Echo back payload prefixed with busid tag so tests prove exact stream alignment.
        let mut buf = [0u8; 1024];
        loop {
            let n = stream.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            let mut reply = format!("[{}]", ctx.busid).into_bytes();
            reply.extend_from_slice(&buf[..n]);
            stream.write_all(&reply).await?;
            stream.flush().await?;
        }
        Ok(())
    }
}

#[test]
fn config_toml_round_trip_and_validation() {
    let dir = temp_test_dir("cfg");
    let cfg_path = dir.join("tailcable.toml");

    // Non-existent path returns defaults
    let default_cfg = TailCableConfig::load_or_default(&cfg_path).expect("load_or_default");
    assert_eq!(default_cfg.control_port, 32410);
    assert_eq!(default_cfg.data_port, 32400);

    let slot =
        PhysicalSlotId::with_companion_ports("2", vec![3], vec![PortAddress::new("1", vec![3])]);
    let mut cfg = TailCableConfig {
        hostname: "lab-host-a".into(),
        state_dir: dir.join("state"),
        control_url: Some("https://hs.example.com".into()),
        auth_key: Some("tskey-auth-secret".into()),
        ephemeral: true,
        control_port: 32410,
        data_port: 32400,
        ipc_socket_path: Some(dir.join("daemon.sock")),
        lease_timeout_ms: 45_000,
        heartbeat_interval_ms: 5_000,
        reenum_grace_ms: 25_000,
        session_token_ttl_ms: 10_000,
        derp_warn_rtt_ms: 35.0,
        prewarm_pool_size: 3,
        saved_shares: vec![SavedShareConfig {
            slot_id: "2-3".into(),
            share_mode: ShareMode::PortSticky(slot),
            policy: AccessPolicy::for_peers(["dev-macbook"]),
        }],
    };

    cfg.save_to_path(&cfg_path).expect("save config");
    let loaded = TailCableConfig::load_from_path(&cfg_path).expect("reload config");
    assert_eq!(loaded, cfg);

    // Overwriting an existing tailcable.toml must succeed cleanly on both Unix and Windows,
    // leaving no leftover temporary files behind.
    cfg.hostname = "lab-host-a-updated".into();
    cfg.derp_warn_rtt_ms = 50.0;
    cfg.save_to_path(&cfg_path)
        .expect("overwrite existing config");
    let reloaded = TailCableConfig::load_from_path(&cfg_path).expect("reload overwritten config");
    assert_eq!(reloaded, cfg);
    let leftover_tmps = std::fs::read_dir(&dir)
        .expect("read config dir")
        .filter_map(std::result::Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .count();
    assert_eq!(leftover_tmps, 0, "no temporary config files should remain");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&cfg_path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "config with auth_key must be 0600 on Unix");
    }

    // Invalid configs must fail validation
    cfg.heartbeat_interval_ms = cfg.lease_timeout_ms;
    assert!(matches!(cfg.validate(), Err(DaemonError::InvalidConfig(_))));
    cfg.heartbeat_interval_ms = 5_000;
    cfg.control_port = cfg.data_port;
    assert!(matches!(cfg.validate(), Err(DaemonError::InvalidConfig(_))));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lease_state_machine_companion_ports_expiry_and_token_security() {
    let mgr = PortStickyLeaseManager::new(LeaseManagerConfig {
        data_port: 32400,
        lease_timeout: Duration::from_secs(30),
        heartbeat_interval: Duration::from_secs(5),
        reenum_grace: Duration::from_secs(10),
        session_token_ttl: Duration::from_secs(15),
    });

    let t0 = Instant::now();
    let slot_phys =
        PhysicalSlotId::with_companion_ports("2", vec![3], vec![PortAddress::new("1", vec![3])]);
    let peer_b = peer_id("node-b", "dev-macbook", 2, &["tag:flasher"]);
    let peer_c = peer_id("node-c", "other-host", 3, &["tag:viewer"]);

    assert_eq!(mgr.slot_lifecycle_state("2-3"), SlotLifecycleState::Idle);

    // Idle -> SharedAvailable
    mgr.share_slot(
        "2-3",
        ShareMode::PortSticky(slot_phys),
        AccessPolicy::for_tags(["tag:flasher"]),
        Some(PresentUsbDevice {
            bus_id: "2".into(),
            port_chain: vec![3],
            busid: "2-3".into(),
            summary: sample_adb_device(),
        }),
    );
    assert_eq!(
        mgr.slot_lifecycle_state("2-3"),
        SlotLifecycleState::SharedAvailable
    );

    // Unauthorized peer rejected
    let denied = mgr
        .acquire_lease_at("2-3", &peer_c, ClientCapabilities::default(), t0)
        .expect_err("unauthorized peer must fail");
    assert_eq!(denied.code, ControlErrorCode::Unauthorized);

    // Authorized peer acquires lease -> Attached + one-time session_token
    let acq = mgr
        .acquire_lease_at("2-3", &peer_b, ClientCapabilities::default(), t0)
        .expect("acquire");
    assert_eq!(
        mgr.slot_lifecycle_state("2-3"),
        SlotLifecycleState::Attached
    );
    let tok1 = acq.session_token.expect("initial token");
    assert_eq!(tok1.len(), 64);

    // Wrong peer trying to consume tok1 fails without burning it for peer_b
    assert_eq!(
        mgr.consume_session_token_at(&tok1, "2-3", &peer_c, t0 + Duration::from_secs(1)),
        Err(TokenValidationError::PeerMismatch)
    );
    // Wrong busid rejected
    assert!(matches!(
        mgr.consume_session_token_at(&tok1, "9-9", &peer_b, t0 + Duration::from_secs(1)),
        Err(TokenValidationError::BusIdMismatch(_))
    ));
    // Legitimate peer consumes tok1 once
    let consumed = mgr
        .consume_session_token_at(&tok1, "2-3", &peer_b, t0 + Duration::from_secs(2))
        .expect("consume valid token");
    assert_eq!(consumed.lease_id, acq.lease.lease_id);
    assert_eq!(consumed.busid, "2-3");
    // Replay of tok1 immediately rejected
    assert_eq!(
        mgr.consume_session_token_at(&tok1, "2-3", &peer_b, t0 + Duration::from_secs(2)),
        Err(TokenValidationError::NotFoundOrUsed)
    );

    // USB3 ADB disconnects -> Attached -> Reenumerating
    let dep_notes = mgr.on_device_departed_at(
        "2",
        &[3],
        "adb reboot bootloader",
        t0 + Duration::from_secs(3),
    );
    assert_eq!(
        mgr.slot_lifecycle_state("2-3"),
        SlotLifecycleState::Reenumerating
    );
    assert_eq!(dep_notes.len(), 1);
    assert!(matches!(
        dep_notes[0].event,
        HostPushEvent::SlotReenumerating { .. }
    ));

    // Renew heartbeat at t0 + 15s (so lease stays alive past reenum grace window)
    mgr.heartbeat_at(&acq.lease.lease_id, &peer_b, t0 + Duration::from_secs(15))
        .expect("heartbeat");

    // Sweep past reenum grace (t0 + 3s + 10s = t0 + 13s) -> Reenumerating -> WaitingDevice
    let grace_notes = mgr.sweep_expired_at(t0 + Duration::from_secs(16));
    assert!(grace_notes.is_empty(), "lease still alive");
    assert_eq!(
        mgr.slot_lifecycle_state("2-3"),
        SlotLifecycleState::WaitingDevice
    );

    // Fastboot arrives on USB2 companion port (bus 1, port [3]) -> WaitingDevice -> Attached
    let arr_notes = mgr.on_device_arrived_at(
        PresentUsbDevice {
            bus_id: "1".into(),
            port_chain: vec![3],
            busid: "1-3".into(),
            summary: sample_fastboot_device(),
        },
        t0 + Duration::from_secs(17),
    );
    assert_eq!(
        mgr.slot_lifecycle_state("2-3"),
        SlotLifecycleState::Attached
    );
    assert_eq!(arr_notes.len(), 1);
    let tok2 = match &arr_notes[0].event {
        HostPushEvent::SlotDeviceReady {
            busid,
            device,
            session_token,
            ..
        } => {
            assert_eq!(busid, "1-3");
            assert_eq!(device.inferred_mode, InferredDeviceMode::Fastboot);
            session_token.clone()
        }
        other => panic!("expected SlotDeviceReady, got {other:?}"),
    };

    // Token expires after TTL (15s -> expired at t0 + 33s)
    assert_eq!(
        mgr.consume_session_token_at(&tok2, "1-3", &peer_b, t0 + Duration::from_secs(33)),
        Err(TokenValidationError::Expired)
    );

    // Fast path token issuance
    let fp = mgr
        .request_fast_path_at(
            "2-3",
            FastPathKind::Adb,
            &peer_b,
            t0 + Duration::from_secs(20),
        )
        .expect("fast path");
    let fp_consumed = mgr
        .consume_session_token_at(
            &fp.session_token,
            "1-3",
            &peer_b,
            t0 + Duration::from_secs(21),
        )
        .expect("consume fast path token");
    assert_eq!(fp_consumed.fast_path, Some(FastPathKind::Adb));

    // Fast path token issuance fails once lease expires (even before sweep runs)
    let fp_expired = mgr
        .request_fast_path_at(
            "2-3",
            FastPathKind::Adb,
            &peer_b,
            t0 + Duration::from_secs(46),
        )
        .expect_err("expired lease must reject fast path");
    assert_eq!(fp_expired.code, ControlErrorCode::LeaseNotFound);

    // Lease expiry sweep revokes lease and returns slot to SharedAvailable
    let exp_notes = mgr.sweep_expired_at(t0 + Duration::from_secs(50));
    assert_eq!(exp_notes.len(), 1);
    assert!(matches!(
        exp_notes[0].event,
        HostPushEvent::SlotRevoked { .. }
    ));
    assert_eq!(
        mgr.slot_lifecycle_state("2-3"),
        SlotLifecycleState::SharedAvailable
    );

    // Unshare returns slot to Idle
    assert!(mgr.unshare_slot("2-3", "done").is_some());
    assert_eq!(mgr.slot_lifecycle_state("2-3"), SlotLifecycleState::Idle);
}

#[test]
fn link_assessment_flags_derp_and_high_rtt() {
    let direct_fast = LinkQuality {
        path: LinkPath::Direct(SocketAddr::from(([198, 51, 100, 1], 41641))),
        rtt_ms: 4.2,
    };
    let a1 = assess_link_quality(&direct_fast, 40.0);
    assert!(a1.telemetry.direct_p2p);
    assert!(a1.flash_warning.is_none());

    let direct_slow = LinkQuality {
        path: LinkPath::Direct(SocketAddr::from(([198, 51, 100, 1], 41641))),
        rtt_ms: 72.5,
    };
    let a2 = assess_link_quality(&direct_slow, 40.0);
    assert!(a2
        .flash_warning
        .as_deref()
        .is_some_and(|w| w.contains("72.5")));

    let derp = LinkQuality {
        path: LinkPath::DerpRelay {
            region: "tok".into(),
        },
        rtt_ms: 25.0,
    };
    let a3 = assess_link_quality(&derp, 40.0);
    assert!(!a3.telemetry.direct_p2p);
    assert_eq!(a3.telemetry.derp_region.as_deref(), Some("tok"));
    assert!(a3
        .flash_warning
        .as_deref()
        .is_some_and(|w| w.contains("DERP")));
    assert!(evaluate_flash_warning(&a3.telemetry, 40.0).is_some());
}

#[tokio::test]
async fn control_plane_whois_acl_exclusivity_and_usb3_to_usb2_reenumeration() {
    let hub = MockMeshHub::new();
    let host_a = Arc::new(
        LocalMockTransport::new(Arc::clone(&hub))
            .with_node_id("host-a")
            .with_tags(["tag:usb-host"]),
    );
    let client_b = Arc::new(
        LocalMockTransport::new(Arc::clone(&hub))
            .with_node_id("client-b")
            .with_tags(["tag:flasher"]),
    );
    let client_c = Arc::new(
        LocalMockTransport::new(Arc::clone(&hub))
            .with_node_id("client-c")
            .with_tags(["tag:flasher"]),
    );
    let intruder = Arc::new(
        LocalMockTransport::new(Arc::clone(&hub))
            .with_node_id("intruder")
            .with_tags(["tag:guest"]),
    );

    let info_a = host_a
        .start(MeshConfig::new("lab-host-a", "/tmp/tc-a"))
        .await
        .expect("start a");
    let info_b = client_b
        .start(MeshConfig::new("dev-macbook", "/tmp/tc-b"))
        .await
        .expect("start b");
    client_c
        .start(MeshConfig::new("win-flasher", "/tmp/tc-c"))
        .await
        .expect("start c");
    intruder
        .start(MeshConfig::new("guest-laptop", "/tmp/tc-i"))
        .await
        .expect("start intruder");

    // Simulate DERP relay for client B so initial LinkTelemetry warning is testable
    hub.set_link_quality(
        info_b.tailnet_ips[0],
        LinkQuality {
            path: LinkPath::DerpRelay {
                region: "sfo".into(),
            },
            rtt_ms: 55.0,
        },
    );

    let leases = Arc::new(PortStickyLeaseManager::new(LeaseManagerConfig::default()));
    let slot =
        PhysicalSlotId::with_companion_ports("2", vec![3], vec![PortAddress::new("1", vec![3])]);
    leases.share_slot(
        "2-3",
        ShareMode::PortSticky(slot),
        AccessPolicy::for_tags(["tag:flasher"]),
        Some(PresentUsbDevice {
            bus_id: "2".into(),
            port_chain: vec![3],
            busid: "2-3".into(),
            summary: sample_adb_device(),
        }),
    );

    let server = ControlServer::start(
        host_a.clone(),
        Arc::clone(&leases),
        32410,
        ControlServerConfig::default(),
    )
    .await
    .expect("start control server");

    // 1. Intruder is denied via WhoIs ACL
    let intruder_client = ControlClient::connect(intruder.as_ref(), "lab-host-a", 32410)
        .await
        .expect("intruder connect");
    let slots = intruder_client
        .list_shared_slots()
        .await
        .expect("list slots");
    assert_eq!(slots.len(), 1);
    let err = intruder_client
        .acquire_lease("2-3", ClientCapabilities::default())
        .await
        .expect_err("intruder must be unauthorized");
    assert_eq!(
        as_control_error(&err).map(|e| e.code),
        Some(ControlErrorCode::Unauthorized)
    );

    // 2. Client B acquires exclusive lease and receives initial DERP LinkTelemetry event
    let ctrl_b = ControlClient::connect(client_b.as_ref(), "lab-host-a", 32410)
        .await
        .expect("client b connect");
    let initial_ev = tokio::time::timeout(Duration::from_secs(2), ctrl_b.recv_event())
        .await
        .expect("telemetry timeout")
        .expect("telemetry event");
    match initial_ev {
        HostPushEvent::LinkTelemetry(tel) => {
            assert!(!tel.direct_p2p);
            assert_eq!(tel.derp_region.as_deref(), Some("sfo"));
            assert!(evaluate_flash_warning(&tel, 40.0).is_some());
        }
        other => panic!("expected initial LinkTelemetry, got {other:?}"),
    }

    let acquired = ctrl_b
        .acquire_lease(
            "2-3",
            ClientCapabilities {
                platform: "macos".into(),
                supports_usbip: true,
                sticky_reenumeration: true,
                ..Default::default()
            },
        )
        .await
        .expect("client b acquire");
    assert_eq!(acquired.busid.as_deref(), Some("2-3"));
    assert!(acquired.session_token.is_some());

    // 3. Client C (also tag:flasher) is blocked by exclusivity with SlotBusy
    let ctrl_c =
        ControlClient::connect(client_c.as_ref(), &info_a.tailnet_ips[0].to_string(), 32410)
            .await
            .expect("client c connect");
    let busy_err = ctrl_c
        .acquire_lease("2-3", ClientCapabilities::default())
        .await
        .expect_err("exclusive slot must reject C");
    assert_eq!(
        as_control_error(&busy_err).map(|e| e.code),
        Some(ControlErrorCode::SlotBusy)
    );

    // 4. Simulate `adb reboot bootloader`: USB3 2-3 departs -> USB2 companion 1-3 arrives as Fastboot
    leases.on_device_departed("2", &[3], "usb device disconnected");
    let ev1 = tokio::time::timeout(Duration::from_secs(2), ctrl_b.recv_event())
        .await
        .expect("reenum event timeout")
        .expect("reenum event");
    assert!(matches!(
        ev1,
        HostPushEvent::SlotReenumerating { ref slot_id, .. } if slot_id == "2-3"
    ));

    leases.on_device_arrived(PresentUsbDevice {
        bus_id: "1".into(),
        port_chain: vec![3],
        busid: "1-3".into(),
        summary: sample_fastboot_device(),
    });
    let ev2 = tokio::time::timeout(Duration::from_secs(2), ctrl_b.recv_event())
        .await
        .expect("ready event timeout")
        .expect("ready event");
    match ev2 {
        HostPushEvent::SlotDeviceReady {
            lease_id,
            slot_id,
            busid,
            device,
            session_token,
            data_port,
        } => {
            assert_eq!(lease_id, acquired.lease.lease_id);
            assert_eq!(slot_id, "2-3");
            assert_eq!(busid, "1-3");
            assert_eq!(device.inferred_mode, InferredDeviceMode::Fastboot);
            assert!(!session_token.is_empty());
            assert_eq!(data_port, 32400);
        }
        other => panic!("expected SlotDeviceReady, got {other:?}"),
    }

    // 5. Client B sends heartbeat & releases lease -> Client C can now acquire it
    let new_exp = ctrl_b
        .heartbeat(&acquired.lease.lease_id)
        .await
        .expect("heartbeat");
    assert!(new_exp > 0);
    ctrl_b
        .release_lease(&acquired.lease.lease_id)
        .await
        .expect("release");

    let acq_c = ctrl_c
        .acquire_lease("2-3", ClientCapabilities::default())
        .await
        .expect("client c acquires after release");
    assert_eq!(acq_c.busid.as_deref(), Some("1-3"));

    server.shutdown().await;
}

#[tokio::test]
async fn data_plane_bridge_pumps_bidirectional_data_and_rejects_token_replay() {
    let hub = MockMeshHub::new();
    let host_a = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("host-a"));
    let client_b = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("client-b"));
    let client_c = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("client-c"));

    host_a
        .start(MeshConfig::new("lab-host-a", "/tmp/dp-a"))
        .await
        .expect("start a");
    let info_b = client_b
        .start(MeshConfig::new("dev-macbook", "/tmp/dp-b"))
        .await
        .expect("start b");
    client_c
        .start(MeshConfig::new("other-client", "/tmp/dp-c"))
        .await
        .expect("start c");

    let leases = Arc::new(PortStickyLeaseManager::new(LeaseManagerConfig::default()));
    leases.share_slot(
        "1-3",
        ShareMode::PortSticky(PhysicalSlotId::new("1", vec![3])),
        AccessPolicy::allow_all_tailnet(),
        Some(PresentUsbDevice {
            bus_id: "1".into(),
            port_chain: vec![3],
            busid: "1-3".into(),
            summary: sample_fastboot_device(),
        }),
    );

    let peer_b = PeerIdentity {
        node_id: "client-b".into(),
        hostname: "dev-macbook".into(),
        user_login: "mock-user@tailcable.local".into(),
        tags: vec![],
        tailnet_ip: info_b.tailnet_ips[0],
    };
    let acq = leases
        .acquire_lease("1-3", &peer_b, ClientCapabilities::default())
        .expect("acquire");
    let token = acq.session_token.expect("token");

    let handler = EchoDataHandler::new();
    let data_server = DataPlaneServer::start(
        host_a.clone(),
        Arc::clone(&leases),
        handler.clone(),
        32400,
        Duration::from_secs(5),
    )
    .await
    .expect("start data server");

    // Wrong peer attempting to use client B's token must be rejected without consuming it
    let bad_stream = client_c.dial("lab-host-a", 32400).await.expect("dial c");
    let bad_bridge = LoopbackBridge::start_with_stream(
        bad_stream,
        DataStreamHandshake::new(token.clone(), "1-3"),
    )
    .await
    .expect("start bad bridge");
    let mut bad_local = TcpStream::connect(bad_bridge.local_addr())
        .await
        .expect("connect bad local");
    bad_local.write_all(b"stolen").await.expect("write");
    let mut tmp = [0u8; 16];
    let n = bad_local.read(&mut tmp).await.expect("read eof");
    assert_eq!(n, 0, "stolen token connection must be closed by host");
    drop(bad_local);
    let _ = bad_bridge.wait().await;
    assert_eq!(handler.count(), 0, "handler must not run for wrong peer");

    // Legitimate client B uses PrewarmedStreamPool + LoopbackBridge
    let pool = PrewarmedStreamPool::new(client_b.clone(), "lab-host-a", 32400, 2);
    let warmed = pool.warm_up().await.expect("warm up");
    assert_eq!(warmed, 2);
    assert_eq!(pool.len().await, 2);

    let bridge =
        LoopbackBridge::start_with_pool(&pool, DataStreamHandshake::new(token.clone(), "1-3"))
            .await
            .expect("start bridge");

    let mut local_vhci = TcpStream::connect(bridge.local_addr())
        .await
        .expect("connect loopback bridge");
    local_vhci.set_nodelay(true).expect("nodelay");
    local_vhci
        .write_all(b"fastboot-getvar-product")
        .await
        .expect("write payload");
    local_vhci.flush().await.expect("flush");

    let expected = b"[1-3]fastboot-getvar-product";
    let mut echoed = vec![0u8; expected.len()];
    local_vhci
        .read_exact(&mut echoed)
        .await
        .expect("read echoed payload");
    assert_eq!(echoed, expected);

    // Cleanly close local end and verify bridge stats
    drop(local_vhci);
    let stats = tokio::time::timeout(Duration::from_secs(2), bridge.wait())
        .await
        .expect("bridge wait timeout")
        .expect("bridge stats");
    assert_eq!(
        stats.local_to_remote_bytes,
        b"fastboot-getvar-product".len() as u64
    );
    assert_eq!(stats.remote_to_local_bytes, expected.len() as u64);
    assert_eq!(handler.count(), 1);

    // Replaying the exact same single-use token from client B must be rejected
    let replay_stream = client_b
        .dial("lab-host-a", 32400)
        .await
        .expect("dial replay");
    let replay_bridge =
        LoopbackBridge::start_with_stream(replay_stream, DataStreamHandshake::new(token, "1-3"))
            .await
            .expect("start replay bridge");
    let mut replay_local = TcpStream::connect(replay_bridge.local_addr())
        .await
        .expect("connect replay local");
    replay_local.write_all(b"replay").await.expect("write");
    let mut buf = [0u8; 16];
    let n = replay_local.read(&mut buf).await.expect("read eof");
    assert_eq!(n, 0, "replayed token must be rejected");
    drop(replay_local);
    let _ = replay_bridge.wait().await;
    assert_eq!(handler.count(), 1, "handler must not execute on replay");

    data_server.shutdown().await;
}

#[tokio::test]
async fn daemon_ipc_end_to_end_share_remote_list_attach_detach_and_shutdown() {
    let dir = temp_test_dir("ipc");
    let hub = MockMeshHub::new();

    let host_transport = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("host-a"));
    let client_transport =
        Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("client-b"));

    let host_cfg = TailCableConfig {
        hostname: "lab-host-a".into(),
        state_dir: dir.join("host-state"),
        ..TailCableConfig::default()
    };
    let client_cfg = TailCableConfig {
        hostname: "dev-macbook".into(),
        state_dir: dir.join("client-state"),
        ..TailCableConfig::default()
    };

    host_transport
        .start(host_cfg.to_mesh_config())
        .await
        .expect("start host transport");
    client_transport
        .start(client_cfg.to_mesh_config())
        .await
        .expect("start client transport");

    let host_daemon = TailCableDaemon::new(host_cfg, host_transport).expect("host daemon");
    let client_daemon = TailCableDaemon::new(client_cfg, client_transport).expect("client daemon");

    let slot =
        PhysicalSlotId::with_companion_ports("2", vec![3], vec![PortAddress::new("1", vec![3])]);
    host_daemon
        .set_local_devices(vec![LocalUsbDeviceInfo {
            busid: "2-3".into(),
            slot: slot.clone(),
            device: sample_adb_device(),
            shared: false,
        }])
        .await;

    let host_handler = EchoDataHandler::new();
    let client_handler = EchoDataHandler::new();

    #[cfg(unix)]
    let host_ipc_ep = IpcEndpoint::Unix(dir.join("host.sock"));
    #[cfg(not(unix))]
    let host_ipc_ep = IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)));
    let client_ipc_ep = IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0)));

    let host_services = host_daemon
        .start_services(host_handler.clone(), host_ipc_ep)
        .await
        .expect("start host services");
    let client_services = client_daemon
        .start_services(client_handler, client_ipc_ep)
        .await
        .expect("start client services");

    let host_ep = host_services.ipc.endpoint().clone();
    let client_ep = client_services.ipc.endpoint().clone();

    // 1. Host IPC: status, peers, list_local, share
    assert!(matches!(
        IpcClient::call(&host_ep, IpcRequest::Status)
            .await
            .expect("host status"),
        IpcResponse::Status { .. }
    ));
    match IpcClient::call(&host_ep, IpcRequest::Peers)
        .await
        .expect("host peers")
    {
        IpcResponse::Peers { peers } => {
            assert_eq!(peers.len(), 1);
            assert_eq!(peers[0].hostname, "dev-macbook");
        }
        other => panic!("expected Peers, got {other:?}"),
    }
    match IpcClient::call(&host_ep, IpcRequest::ListLocal)
        .await
        .expect("list local")
    {
        IpcResponse::LocalDevices { devices } => assert_eq!(devices.len(), 1),
        other => panic!("expected LocalDevices, got {other:?}"),
    }
    match IpcClient::call(
        &host_ep,
        IpcRequest::Share {
            slot_id: "2-3".into(),
            share_mode: ShareMode::PortSticky(slot),
            policy: AccessPolicy::for_peers(["dev-macbook"]),
        },
    )
    .await
    .expect("share")
    {
        IpcResponse::Shared { slot } => assert_eq!(slot.slot_id, "2-3"),
        other => panic!("expected Shared, got {other:?}"),
    }

    // Mark physical ADB device present on host's shared slot
    host_daemon.leases().on_device_arrived(PresentUsbDevice {
        bus_id: "2".into(),
        port_chain: vec![3],
        busid: "2-3".into(),
        summary: sample_adb_device(),
    });

    // 2. Client IPC: remote_list -> attach -> pump bytes through loopback bridge -> detach
    match IpcClient::call(
        &client_ep,
        IpcRequest::RemoteList {
            peer_addr: "lab-host-a".into(),
            control_port: None,
        },
    )
    .await
    .expect("remote list")
    {
        IpcResponse::RemoteSlots { slots, .. } => {
            assert_eq!(slots.len(), 1);
            assert_eq!(slots[0].slot_id, "2-3");
        }
        other => panic!("expected RemoteSlots, got {other:?}"),
    }

    let attachment = match IpcClient::call(
        &client_ep,
        IpcRequest::Attach {
            peer_addr: "lab-host-a".into(),
            slot_id: "2-3".into(),
            sticky: true,
            control_port: None,
        },
    )
    .await
    .expect("attach")
    {
        IpcResponse::Attached { attachment } => *attachment,
        other => panic!("expected Attached, got {other:?}"),
    };
    assert_eq!(attachment.state, SlotState::Attached);
    let bridge_addr = attachment
        .local_bridge_addr
        .expect("bridge addr must be present");

    let mut vhci_sock = TcpStream::connect(bridge_addr)
        .await
        .expect("connect to daemon loopback bridge");
    vhci_sock.write_all(b"CNXN").await.expect("write adb");
    let mut resp = [0u8; 9];
    vhci_sock.read_exact(&mut resp).await.expect("read echo");
    assert_eq!(&resp, b"[2-3]CNXN");
    drop(vhci_sock);

    assert!(matches!(
        IpcClient::call(
            &client_ep,
            IpcRequest::Detach {
                attachment_id: attachment.attachment_id.clone(),
            }
        )
        .await
        .expect("detach"),
        IpcResponse::Detached { .. }
    ));

    // 3. Unshare & Shutdown signal over IPC
    assert!(matches!(
        IpcClient::call(
            &host_ep,
            IpcRequest::Unshare {
                slot_id: "2-3".into(),
            }
        )
        .await
        .expect("unshare"),
        IpcResponse::Unshared { .. }
    ));

    let mut shutdown_rx = host_daemon.shutdown_signal();
    assert!(matches!(
        IpcClient::call(&host_ep, IpcRequest::Shutdown)
            .await
            .expect("shutdown"),
        IpcResponse::ShuttingDown
    ));
    assert!(*shutdown_rx.borrow_and_update());

    client_services.shutdown().await;
    host_services.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn control_client_rpcs_do_not_deadlock_under_unconsumed_push_event_flood() {
    let hub = MockMeshHub::new();
    let host = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("host"));
    let client = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("client"));

    host.start(MeshConfig::new("flood-host", "/tmp/fl-h"))
        .await
        .expect("start host");
    client
        .start(MeshConfig::new("flood-client", "/tmp/fl-c"))
        .await
        .expect("start client");

    let leases = Arc::new(PortStickyLeaseManager::new(LeaseManagerConfig::default()));
    leases.share_slot(
        "1-1",
        ShareMode::PortSticky(PhysicalSlotId::new("1", vec![1])),
        AccessPolicy::allow_all_tailnet(),
        Some(PresentUsbDevice {
            bus_id: "1".into(),
            port_chain: vec![1],
            busid: "1-1".into(),
            summary: sample_adb_device(),
        }),
    );

    let server = ControlServer::start(
        host.clone(),
        Arc::clone(&leases),
        32410,
        ControlServerConfig::default(),
    )
    .await
    .expect("start control server");

    let ctrl = ControlClient::connect(client.as_ref(), "flood-host", 32410)
        .await
        .expect("connect");
    let acq = ctrl
        .acquire_lease("1-1", ClientCapabilities::default())
        .await
        .expect("acquire");

    // Flood >300 push events (exceeding the 256-entry ring buffer) without ever draining recv_event.
    for _ in 0..160 {
        leases.on_device_departed("1", &[1], "flood");
        leases.on_device_arrived(PresentUsbDevice {
            bus_id: "1".into(),
            port_chain: vec![1],
            busid: "1-1".into(),
            summary: sample_fastboot_device(),
        });
    }

    // RPC calls must complete promptly without deadlocking on the unpolled event channel.
    let exp = tokio::time::timeout(Duration::from_secs(2), ctrl.heartbeat(&acq.lease.lease_id))
        .await
        .expect("heartbeat must not deadlock")
        .expect("heartbeat ok");
    assert!(exp > 0);

    tokio::time::timeout(
        Duration::from_secs(2),
        ctrl.release_lease(&acq.lease.lease_id),
    )
    .await
    .expect("release must not deadlock")
    .expect("release ok");

    // Verify draining after lag still yields recent events cleanly.
    let ev = tokio::time::timeout(Duration::from_secs(2), ctrl.recv_event())
        .await
        .expect("recv event timeout")
        .expect("recent event available after lag");
    assert!(matches!(
        ev,
        HostPushEvent::SlotReenumerating { .. } | HostPushEvent::SlotDeviceReady { .. }
    ));

    server.shutdown().await;
}

#[tokio::test]
async fn ipc_server_rejects_non_loopback_tcp_bind_address() {
    struct DummyHandler;
    #[async_trait]
    impl crate::ipc::IpcHandler for DummyHandler {
        async fn handle(&self, _req: IpcRequest) -> IpcResponse {
            IpcResponse::ShuttingDown
        }
    }

    let err = crate::ipc::IpcServer::start(
        IpcEndpoint::Tcp(SocketAddr::from(([0, 0, 0, 0], 0))),
        Arc::new(DummyHandler),
    )
    .await
    .err()
    .expect("non-loopback IPC bind must be rejected");
    assert!(matches!(err, DaemonError::InvalidConfig(_)));
}

#[test]
fn create_tsnet_transport_constructs_and_validates_config() {
    let valid_cfg = TailCableConfig::default();
    let transport = crate::runtime::create_tsnet_transport(&valid_cfg)
        .expect("create_tsnet_transport must succeed for valid config");
    let _ = transport;

    let invalid_cfg = TailCableConfig {
        hostname: "   ".into(),
        ..TailCableConfig::default()
    };
    assert!(matches!(
        crate::runtime::create_tsnet_transport(&invalid_cfg),
        Err(DaemonError::InvalidConfig(_))
    ));
}

#[tokio::test]
async fn runtime_sticky_supervisor_hotplug_and_usbip_session_end_to_end() {
    use tailcable_sys::{
        AttachedPortHandle, AttachedPortInfo, ClientVhciAdapter, EnumeratedUsbDevice, HotplugEvent,
        TopologyProvider, VhciBackendKind,
    };
    use tailcable_usbip::mock::MockFlashDeviceBackend;
    use tailcable_usbip::{DeviceRegistry, UsbDeviceBackend};
    use tailcable_usbip_proto::{
        op_status, read_op_reply, write_op_request, CodecLimits, OpReply, OpRequest,
    };

    use crate::runtime::{
        ClientAttachHook, HostDeviceBackendFactory, StickyAttachEvent, UsbIpDataHandler,
    };

    fn make_enum_device(
        device_id: &str,
        bus_id: &str,
        port_chain: Vec<u8>,
        busid: &str,
        summary: UsbDeviceSummary,
    ) -> EnumeratedUsbDevice {
        EnumeratedUsbDevice {
            device_id: device_id.into(),
            bus_id: bus_id.into(),
            port_chain,
            busnum: bus_id.parse::<u8>().ok(),
            device_address: 5,
            busid: busid.into(),
            devid: crate::runtime::devid_from_busid(busid),
            sysfs_path: None,
            location_id: None,
            windows_instance_id: None,
            windows_location_paths: Vec::new(),
            windows_driver: None,
            summary,
        }
    }

    struct MockTopology {
        devices: std::sync::Mutex<Vec<EnumeratedUsbDevice>>,
        hotplug_rx: std::sync::Mutex<Option<tokio::sync::mpsc::Receiver<HotplugEvent>>>,
    }

    impl TopologyProvider for MockTopology {
        fn list_devices(&self) -> tailcable_sys::Result<Vec<EnumeratedUsbDevice>> {
            Ok(self.devices.lock().expect("lock").clone())
        }

        fn resolve_physical_slot(&self, device: &EnumeratedUsbDevice) -> PhysicalSlotId {
            // Pair USB 3.0 bus "2" port [3] with USB 2.0 companion bus "1" port [3].
            let mut slot = PhysicalSlotId::new(device.bus_id.clone(), device.port_chain.clone());
            if device.bus_id == "2" && device.port_chain == [3] {
                slot.add_companion_port(PortAddress::new("1", vec![3]));
            } else if device.bus_id == "1" && device.port_chain == [3] {
                slot.add_companion_port(PortAddress::new("2", vec![3]));
            }
            slot
        }

        fn watch_hotplug(
            &self,
        ) -> tailcable_sys::Result<tokio::sync::mpsc::Receiver<HotplugEvent>> {
            self.hotplug_rx
                .lock()
                .expect("lock")
                .take()
                .ok_or_else(|| tailcable_sys::SysError::Usb("hotplug already taken".into()))
        }
    }

    struct MockBackendFactory;
    #[async_trait]
    impl HostDeviceBackendFactory for MockBackendFactory {
        async fn open_device(
            &self,
            dev: &EnumeratedUsbDevice,
        ) -> Result<Arc<dyn UsbDeviceBackend>> {
            if dev.summary.pid == 0x4ee0 {
                Ok(MockFlashDeviceBackend::new_fastboot() as Arc<dyn UsbDeviceBackend>)
            } else {
                Ok(MockFlashDeviceBackend::new_adb() as Arc<dyn UsbDeviceBackend>)
            }
        }
    }

    struct RecordingVhci {
        attached: tokio::sync::Mutex<Vec<AttachedPortHandle>>,
        detached_busids: tokio::sync::Mutex<Vec<String>>,
    }

    #[async_trait]
    impl ClientVhciAdapter for RecordingVhci {
        async fn attach(
            &self,
            local_addr: SocketAddr,
            busid: &str,
            devid: u32,
            speed: UsbSpeed,
        ) -> tailcable_sys::Result<AttachedPortHandle> {
            let mut guard = self.attached.lock().await;
            let handle = AttachedPortHandle {
                rhport: guard.len() as u32,
                busid: busid.to_string(),
                devid,
                speed,
                backend: VhciBackendKind::LinuxVhciHcd,
                local_addr,
            };
            guard.push(handle.clone());
            Ok(handle)
        }

        async fn detach(&self, handle: &AttachedPortHandle) -> tailcable_sys::Result<()> {
            self.detached_busids.lock().await.push(handle.busid.clone());
            Ok(())
        }

        async fn list_attached(&self) -> tailcable_sys::Result<Vec<AttachedPortInfo>> {
            Ok(Vec::new())
        }
    }

    struct ChannelHook {
        tx: tokio::sync::mpsc::UnboundedSender<StickyAttachEvent>,
    }

    #[async_trait]
    impl ClientAttachHook for ChannelHook {
        async fn on_event(&self, event: StickyAttachEvent) {
            let _ = self.tx.send(event);
        }
    }

    let dir = temp_test_dir("runtime-e2e");
    let hub = MockMeshHub::new();

    let host_transport = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("host-a"));
    let client_transport =
        Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("client-b"));

    let host_cfg = TailCableConfig {
        hostname: "lab-host-a".into(),
        state_dir: dir.join("host-state"),
        ..TailCableConfig::default()
    };
    let client_cfg = TailCableConfig {
        hostname: "dev-macbook".into(),
        state_dir: dir.join("client-state"),
        ..TailCableConfig::default()
    };

    host_transport
        .start(host_cfg.to_mesh_config())
        .await
        .expect("start host transport");
    client_transport
        .start(client_cfg.to_mesh_config())
        .await
        .expect("start client transport");

    let host_daemon = TailCableDaemon::new(host_cfg, host_transport).expect("host daemon");
    let client_daemon = TailCableDaemon::new(client_cfg, client_transport).expect("client daemon");

    let adb_enum = make_enum_device("dev-adb", "2", vec![3], "2-3", sample_adb_device());
    let fastboot_enum = make_enum_device("dev-fb", "1", vec![3], "1-3", sample_fastboot_device());

    let (hp_tx, hp_rx) = tokio::sync::mpsc::channel(16);
    let topology = Arc::new(MockTopology {
        devices: std::sync::Mutex::new(vec![adb_enum.clone()]),
        hotplug_rx: std::sync::Mutex::new(Some(hp_rx)),
    });
    let registry = Arc::new(DeviceRegistry::new());
    // Also register a second unrelated device to verify zero-trust single-device scoping in UsbIpDataHandler.
    registry.register_with_busid("9-9", MockFlashDeviceBackend::new_fastboot());

    let hotplug_bridge = host_daemon.set_host_runtime(
        topology.clone(),
        Arc::clone(&registry),
        Arc::new(MockBackendFactory),
    );

    let vhci = Arc::new(RecordingVhci {
        attached: tokio::sync::Mutex::new(Vec::new()),
        detached_busids: tokio::sync::Mutex::new(Vec::new()),
    });
    let (hook_tx, mut hook_rx) = tokio::sync::mpsc::unbounded_channel();
    client_daemon.set_vhci_adapter(Some(vhci.clone()));
    client_daemon.set_attach_hook(Some(Arc::new(ChannelHook { tx: hook_tx })));

    let host_services = host_daemon
        .start_live_services(IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))))
        .await
        .expect("start host live services");
    let client_services = client_daemon
        .start_services(
            UsbIpDataHandler::new(Arc::new(DeviceRegistry::new())),
            IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
        )
        .await
        .expect("start client services");

    let host_ep = host_services.ipc.endpoint().clone();
    let client_ep = client_services.ipc.endpoint().clone();

    // 1. Host IPC `list_local` uses live TopologyProvider with companion ports resolved.
    match IpcClient::call(&host_ep, IpcRequest::ListLocal)
        .await
        .expect("list local")
    {
        IpcResponse::LocalDevices { devices } => {
            assert_eq!(devices.len(), 1);
            assert_eq!(devices[0].busid, "2-3");
            assert_eq!(
                devices[0].slot.companion_ports,
                vec![PortAddress::new("1", vec![3])]
            );
        }
        other => panic!("expected LocalDevices, got {other:?}"),
    }

    // 2. Host IPC `share` with empty companion_ports enriches companion ports from topology
    //    and immediately opens + registers "2-3" in DeviceRegistry.
    match IpcClient::call(
        &host_ep,
        IpcRequest::Share {
            slot_id: "2-3".into(),
            share_mode: ShareMode::PortSticky(PhysicalSlotId::new("2", vec![3])),
            policy: AccessPolicy::for_peers(["dev-macbook"]),
        },
    )
    .await
    .expect("share")
    {
        IpcResponse::Shared { slot } => {
            assert_eq!(slot.busid.as_deref(), Some("2-3"));
            match slot.share_mode {
                ShareMode::PortSticky(phys) => {
                    assert!(
                        phys.matches_port("1", &[3]),
                        "companion USB2 port must be auto-enriched"
                    );
                }
                other => panic!("expected PortSticky, got {other:?}"),
            }
        }
        other => panic!("expected Shared, got {other:?}"),
    }
    assert!(registry.get("2-3").is_some());

    // 3. Client IPC `attach` spawns StickyAttachSupervisor -> attaches "2-3" on VHCI & hook.
    let attachment = match IpcClient::call(
        &client_ep,
        IpcRequest::Attach {
            peer_addr: "lab-host-a".into(),
            slot_id: "2-3".into(),
            sticky: true,
            control_port: None,
        },
    )
    .await
    .expect("attach")
    {
        IpcResponse::Attached { attachment } => *attachment,
        other => panic!("expected Attached, got {other:?}"),
    };
    let bridge1_addr = attachment.local_bridge_addr.expect("initial bridge addr");

    let ev_initial = tokio::time::timeout(Duration::from_secs(2), hook_rx.recv())
        .await
        .expect("initial hook timeout")
        .expect("initial hook event");
    assert!(matches!(
        ev_initial,
        StickyAttachEvent::Attached { ref busid, .. } if busid == "2-3"
    ));

    // 4. Verify live USB/IP v1.1.1 OP_REQ_IMPORT through LoopbackBridge -> DataPlaneServer -> UsbIpDataHandler!
    let mut usbip_sock = TcpStream::connect(bridge1_addr)
        .await
        .expect("connect usbip bridge 1");
    write_op_request(&mut usbip_sock, &OpRequest::import("2-3"))
        .await
        .expect("send OP_REQ_IMPORT");
    let reply1 = read_op_reply(&mut usbip_sock, &CodecLimits::default())
        .await
        .expect("read OP_REP_IMPORT");
    match reply1 {
        OpReply::Import {
            status,
            device: Some(dev),
        } => {
            assert_eq!(status, op_status::ST_OK);
            assert_eq!(dev.id_vendor, 0x18d1);
            assert_eq!(dev.id_product, 0x4ee7);
            assert_eq!(dev.busid_str(), "2-3");
        }
        other => panic!("expected ST_OK ADB import, got {other:?}"),
    }
    drop(usbip_sock);

    // 5. Simulate `adb reboot bootloader`: hotplug disconnect on USB 3.0 "2-3" -> connect Fastboot on USB 2.0 "1-3".
    hp_tx
        .send(HotplugEvent::Disconnected {
            device_id: "dev-adb".into(),
            last_known: Some(adb_enum),
        })
        .await
        .expect("send disconnect");

    let ev_reenum = tokio::time::timeout(Duration::from_secs(2), hook_rx.recv())
        .await
        .expect("reenum hook timeout")
        .expect("reenum hook event");
    assert!(matches!(
        ev_reenum,
        StickyAttachEvent::Reenumerating { ref slot_id, .. } if slot_id == "2-3"
    ));
    assert_eq!(vhci.detached_busids.lock().await.as_slice(), &["2-3"]);

    hp_tx
        .send(HotplugEvent::Connected(fastboot_enum))
        .await
        .expect("send fastboot connect");

    let bridge2_addr = match tokio::time::timeout(Duration::from_secs(2), hook_rx.recv())
        .await
        .expect("reattach hook timeout")
        .expect("reattach hook event")
    {
        StickyAttachEvent::Attached {
            busid,
            local_bridge_addr,
            device,
            vhci_handle,
            ..
        } => {
            assert_eq!(busid, "1-3");
            assert_eq!(device.inferred_mode, InferredDeviceMode::Fastboot);
            assert!(vhci_handle.is_some());
            local_bridge_addr
        }
        other => panic!("expected re-attached Fastboot event, got {other:?}"),
    };

    // 6. Verify USB/IP zero-trust single-device scoping: importing unauthorized "9-9" on a "1-3" session fails with ST_NODEV!
    let mut usbip_sock2 = TcpStream::connect(bridge2_addr)
        .await
        .expect("connect usbip bridge 2");
    write_op_request(&mut usbip_sock2, &OpRequest::import("9-9"))
        .await
        .expect("send unauthorized OP_REQ_IMPORT");
    let reply_unauth = read_op_reply(&mut usbip_sock2, &CodecLimits::default())
        .await
        .expect("read OP_REP_IMPORT");
    assert!(matches!(
        reply_unauth,
        OpReply::Import {
            status,
            device: None,
        } if status == op_status::ST_NODEV
    ));
    drop(usbip_sock2);

    // 7. Detach cleans up VHCI and lease cleanly.
    assert!(matches!(
        IpcClient::call(
            &client_ep,
            IpcRequest::Detach {
                attachment_id: attachment.attachment_id,
            }
        )
        .await
        .expect("detach"),
        IpcResponse::Detached { .. }
    ));
    assert_eq!(
        vhci.detached_busids.lock().await.as_slice(),
        &["2-3", "1-3"]
    );

    drop(hotplug_bridge);
    client_services.shutdown().await;
    host_services.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
