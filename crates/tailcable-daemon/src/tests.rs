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
use crate::config::{default_hostname, sanitize_hostname, SavedShareConfig, TailCableConfig};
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

    // Non-existent path returns defaults with an absolute, writable user state_dir
    let default_cfg = TailCableConfig::load_or_default(&cfg_path).expect("load_or_default");
    assert_eq!(default_cfg.control_port, 32410);
    assert_eq!(default_cfg.data_port, 32400);
    assert!(
        default_cfg.state_dir.is_absolute(),
        "default state_dir must be absolute so macOS .app (cwd=/) never writes to /: {:?}",
        default_cfg.state_dir
    );

    let slot =
        PhysicalSlotId::with_companion_ports("2", vec![3], vec![PortAddress::new("1", vec![3])]);
    let mut cfg = TailCableConfig {
        hostname: "lab-host-a".into(),
        state_dir: dir.join("state"),
        control_url: Some("https://hs.example.com".into()),
        auth_key: Some("tskey-auth-secret".into()),
        ephemeral: true,
        mode: crate::TransportMode::Lan,
        control_port: 32410,
        data_port: 32400,
        lan_discovery_port: 32411,
        lan_pair_port: 32412,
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
fn sanitize_hostname_strips_suffixes_normalizes_and_enforces_dns_label_limits() {
    assert_eq!(
        sanitize_hostname("MacBook-Air-M4.local").as_deref(),
        Some("MacBook-Air-M4")
    );
    assert_eq!(
        sanitize_hostname("MacBook-Air-M4.LOCAL.").as_deref(),
        Some("MacBook-Air-M4")
    );
    assert_eq!(sanitize_hostname("dev-box.lan").as_deref(), Some("dev-box"));
    assert_eq!(
        sanitize_hostname("DEV-WORKSTATION.LAN").as_deref(),
        Some("DEV-WORKSTATION")
    );
    assert_eq!(
        sanitize_hostname("Alice's MacBook Pro.local").as_deref(),
        Some("Alice-s-MacBook-Pro")
    );
    assert_eq!(
        sanitize_hostname("  ---my__host...name---  ").as_deref(),
        Some("my-host-name")
    );
    // Multi-byte UTF-8 prefix + ASCII .local suffix must never panic on char boundaries
    assert_eq!(
        sanitize_hostname("张三的MacBook.local").as_deref(),
        Some("MacBook")
    );
    assert_eq!(sanitize_hostname("中文主机名"), None);
    assert_eq!(sanitize_hostname(""), None);
    assert_eq!(sanitize_hostname("   "), None);
    assert_eq!(sanitize_hostname("---"), None);
    assert_eq!(sanitize_hostname(".local"), None);
    assert_eq!(sanitize_hostname(".lan"), None);

    // Enforces 63-char DNS label limit and strips any trailing '-' created at the cutoff
    let long = "a".repeat(70);
    assert_eq!(sanitize_hostname(&long), Some("a".repeat(63)));

    let dash_at_cutoff = format!("{}-b", "a".repeat(62));
    assert_eq!(sanitize_hostname(&dash_at_cutoff), Some("a".repeat(62)));

    // Leading dashes should not consume the 63-char budget
    let leading_dashes = format!("---{}", "b".repeat(63));
    assert_eq!(sanitize_hostname(&leading_dashes), Some("b".repeat(63)));
}

#[test]
fn default_hostname_returns_valid_distinct_machine_label() {
    let host = default_hostname();
    assert!(!host.is_empty());
    assert!(host.len() <= 63);
    assert!(!host.starts_with('-'));
    assert!(!host.ends_with('-'));
    assert!(!host.contains("--"));
    assert!(host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    assert!(!host.to_ascii_lowercase().ends_with(".local"));
    assert!(!host.to_ascii_lowercase().ends_with(".lan"));

    let cfg = TailCableConfig::default();
    assert_eq!(cfg.hostname, host);
    cfg.validate()
        .expect("default config with OS hostname must validate");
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
            ..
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

    // Flood >300 push events in two batches (yielding briefly in between so Batch 1 reaches
    // ControlClient before Batch 2 genuinely overflows ControlClient's own 256-entry ring buffer).
    for batch in 0..2 {
        for _ in 0..100 {
            leases.on_device_departed("1", &[1], "flood");
            leases.on_device_arrived(PresentUsbDevice {
                bus_id: "1".into(),
                port_chain: vec![1],
                busid: "1-1".into(),
                summary: sample_fastboot_device(),
            });
        }
        if batch == 0 {
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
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

    // Verify draining after lag still yields recent slot lifecycle events cleanly,
    // skipping any initial or periodic LinkTelemetry push frames.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut got_slot_event = false;
    for _ in 0..16 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let ev = tokio::time::timeout(remaining, ctrl.recv_event())
            .await
            .expect("recv event timeout")
            .expect("recent event available after lag");
        match ev {
            HostPushEvent::LinkTelemetry(_) => continue,
            HostPushEvent::SlotReenumerating { .. } | HostPushEvent::SlotDeviceReady { .. } => {
                got_slot_event = true;
                break;
            }
            other => panic!("unexpected event after flood: {other:?}"),
        }
    }
    assert!(
        got_slot_event,
        "expected SlotReenumerating or SlotDeviceReady event after flood"
    );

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

#[tokio::test]
async fn lan_mode_one_click_confirm_pin_fallback_and_control_plane_zero_tailscale() {
    use tailcable_net::{LanConfig, LanTransport, TransportMode};

    let dir = temp_test_dir("lan-e2e");

    // Verify transport factory builds Lan / Tailscale / Hybrid cleanly
    let lan_factory_cfg = TailCableConfig {
        hostname: "lan-only".into(),
        state_dir: dir.join("factory-lan"),
        mode: TransportMode::Lan,
        lan_discovery_port: 0,
        lan_pair_port: 0,
        ..TailCableConfig::default()
    };
    let built_lan =
        crate::create_transport_for_config(&lan_factory_cfg).expect("build lan transport");
    assert!(built_lan.lan.is_some());

    let hybrid_factory_cfg = TailCableConfig {
        mode: TransportMode::Hybrid,
        ..lan_factory_cfg.clone()
    };
    let built_hybrid =
        crate::create_transport_for_config(&hybrid_factory_cfg).expect("build hybrid transport");
    assert!(built_hybrid.lan.is_some());

    let ts_factory_cfg = TailCableConfig {
        mode: TransportMode::Tailscale,
        ..lan_factory_cfg
    };
    let built_ts =
        crate::create_transport_for_config(&ts_factory_cfg).expect("build tailscale transport");
    assert!(built_ts.lan.is_none());

    // Start two real LanTransport nodes on loopback with ZERO Tailscale account!
    let host_lan = Arc::new(LanTransport::new(LanConfig {
        bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        control_port: 0,
        data_port: 0,
        discovery_port: 0,
        pair_port: 0,
        enable_discovery: false,
    }));
    let client_lan = Arc::new(LanTransport::new(LanConfig {
        bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        control_port: 0,
        data_port: 0,
        discovery_port: 0,
        pair_port: 0,
        enable_discovery: false,
    }));

    let host_cfg = TailCableConfig {
        hostname: "lan-host-a".into(),
        state_dir: dir.join("host-state"),
        mode: TransportMode::Lan,
        control_port: 32510,
        data_port: 32500,
        lan_discovery_port: 0,
        lan_pair_port: 0,
        ..TailCableConfig::default()
    };
    let client_cfg = TailCableConfig {
        hostname: "lan-client-b".into(),
        state_dir: dir.join("client-state"),
        mode: TransportMode::Lan,
        control_port: 32520,
        data_port: 32530,
        lan_discovery_port: 0,
        lan_pair_port: 0,
        ..TailCableConfig::default()
    };

    host_lan
        .start(host_cfg.to_mesh_config())
        .await
        .expect("start host lan");
    client_lan
        .start(client_cfg.to_mesh_config())
        .await
        .expect("start client lan");

    let host_daemon = TailCableDaemon::with_built_transport(
        host_cfg.clone(),
        crate::BuiltTransport {
            transport: Arc::clone(&host_lan) as Arc<dyn MeshTransport>,
            lan: Some(Arc::clone(&host_lan)),
        },
    )
    .expect("host daemon");
    let client_daemon = TailCableDaemon::with_built_transport(
        client_cfg,
        crate::BuiltTransport {
            transport: Arc::clone(&client_lan) as Arc<dyn MeshTransport>,
            lan: Some(Arc::clone(&client_lan)),
        },
    )
    .expect("client daemon");

    let host_services = host_daemon
        .start_services(
            EchoDataHandler::new(),
            IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
        )
        .await
        .expect("start host services");
    let client_services = client_daemon
        .start_services(
            EchoDataHandler::new(),
            IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
        )
        .await
        .expect("start client services");

    let host_ep = host_services.ipc.endpoint().clone();
    let client_ep = client_services.ipc.endpoint().clone();
    let host_pair_target = format!("127.0.0.1:{}", host_lan.pair_port());

    // 1. 1-Click Confirm Pairing via IPC: client calls LanRequestPair -> host sees LanPendingPairs -> host calls LanApprovePair
    let req_task = {
        let ep = client_ep.clone();
        let target = host_pair_target.clone();
        tokio::spawn(
            async move { IpcClient::call(&ep, IpcRequest::LanRequestPair { target }).await },
        )
    };

    let pending_id = loop {
        match IpcClient::call(&host_ep, IpcRequest::LanPendingPairs)
            .await
            .expect("pending pairs")
        {
            IpcResponse::LanPendingPairs { requests, .. } if !requests.is_empty() => {
                assert_eq!(requests[0].hostname, "lan-client-b");
                assert_eq!(requests[0].confirm_code.len(), 6);
                break requests[0].request_id.clone();
            }
            IpcResponse::LanPendingPairs { .. } => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            other => panic!("expected LanPendingPairs, got {other:?}"),
        }
    };

    // Host approves via IPC -> both sides become paired
    let approved_peer = match IpcClient::call(
        &host_ep,
        IpcRequest::LanApprovePair {
            request_id: pending_id,
        },
    )
    .await
    .expect("approve pair")
    {
        IpcResponse::LanPaired { peer } => peer,
        other => panic!("expected LanPaired on approve, got {other:?}"),
    };
    assert_eq!(approved_peer.hostname, "lan-client-b");

    match req_task.await.expect("join req").expect("client pair resp") {
        IpcResponse::LanPaired { peer } => assert_eq!(peer.hostname, "lan-host-a"),
        other => panic!("expected LanPaired on initiator, got {other:?}"),
    }

    // 2. Share a USB slot on Host restricted strictly to `tag:lan:paired` -> Client lists & acquires lease over LAN!
    let slot =
        PhysicalSlotId::with_companion_ports("2", vec![3], vec![PortAddress::new("1", vec![3])]);
    host_daemon.leases().share_slot(
        "2-3",
        ShareMode::PortSticky(slot),
        AccessPolicy::for_tags(["lan:paired"]),
        Some(PresentUsbDevice {
            bus_id: "2".into(),
            port_chain: vec![3],
            busid: "2-3".into(),
            summary: sample_adb_device(),
        }),
    );

    let ctrl = ControlClient::connect(client_lan.as_ref(), "lan-host-a", host_cfg.control_port)
        .await
        .expect("connect control plane over paired LAN");
    let slots = ctrl.list_shared_slots().await.expect("list slots over LAN");
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].slot_id, "2-3");

    let lease = ctrl
        .acquire_lease("2-3", ClientCapabilities::default())
        .await
        .expect("acquire lease over LAN with WhoIs tag lan:paired");
    assert_eq!(lease.busid.as_deref(), Some("2-3"));
    assert!(lease.session_token.is_some());
    ctrl.release_lease(&lease.lease.lease_id)
        .await
        .expect("release lease");
    ctrl.close();

    // 3. Unpair via IPC & verify 6-digit PIN fallback re-pairs cleanly via IPC
    let client_node_id = client_lan.node_id().expect("client node_id");
    assert!(matches!(
        IpcClient::call(
            &host_ep,
            IpcRequest::LanUnpair {
                node_id: client_node_id,
            }
        )
        .await
        .expect("unpair"),
        IpcResponse::LanUnpaired { .. }
    ));

    let code = match IpcClient::call(&host_ep, IpcRequest::LanGenerateCode)
        .await
        .expect("gen code")
    {
        IpcResponse::LanPairingCode(c) => c,
        other => panic!("expected LanPairingCode, got {other:?}"),
    };
    assert_eq!(code.code.len(), 6);

    match IpcClient::call(
        &client_ep,
        IpcRequest::LanPair {
            target: host_pair_target,
            code: code.code,
        },
    )
    .await
    .expect("pin pair")
    {
        IpcResponse::LanPaired { peer } => assert_eq!(peer.hostname, "lan-host-a"),
        other => panic!("expected LanPaired via PIN, got {other:?}"),
    }

    // LanDiscover reports paired_peers cleanly
    match IpcClient::call(&host_ep, IpcRequest::LanDiscover)
        .await
        .expect("lan discover")
    {
        IpcResponse::LanDiscovered {
            paired_peers,
            pair_port,
            ..
        } => {
            assert_eq!(pair_port, host_lan.pair_port());
            assert_eq!(paired_peers.len(), 1);
            assert_eq!(paired_peers[0].hostname, "lan-client-b");
        }
        other => panic!("expected LanDiscovered, got {other:?}"),
    }

    client_services.shutdown().await;
    host_services.shutdown().await;
    let _ = host_lan.shutdown().await;
    let _ = client_lan.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn zero_vm_adb_fastpath_cnxn_wrte_reconnect_and_fastboot_transition() {
    use crate::runtime::{
        AdbTransportFactory, ClientAttachHook, HostDeviceBackendFactory, StickyAttachEvent,
        UsbIpDataHandler,
    };
    use std::sync::atomic::AtomicUsize;
    use tailcable_sys::{
        AttachedPortHandle, AttachedPortInfo, ClientVhciAdapter, EnumeratedUsbDevice, HotplugEvent,
        TopologyProvider, VhciBackendKind,
    };
    use tailcable_usbip::mock::MockFlashDeviceBackend;
    use tailcable_usbip::{
        adb_cmd, parse_header, AdbPacketHeader, AdbUsbTransport, DeviceRegistry,
        MockAdbUsbTransport, UsbDeviceBackend, ADB_HEADER_LEN,
    };
    use tailcable_usbip_proto::{
        op_status, read_op_reply, write_op_request, CodecLimits, OpReply, OpRequest,
    };

    // 1. Verify strict fast_path token binding in PortStickyLeaseManager.
    {
        let mgr = PortStickyLeaseManager::new(LeaseManagerConfig::default());
        let t0 = Instant::now();
        let peer_b = peer_id("node-b", "dev-macbook", 2, &["tag:flasher"]);
        mgr.share_slot(
            "2-3",
            ShareMode::PortSticky(PhysicalSlotId::new("2", vec![3])),
            AccessPolicy::for_tags(["tag:flasher"]),
            Some(PresentUsbDevice {
                bus_id: "2".into(),
                port_chain: vec![3],
                busid: "2-3".into(),
                summary: sample_adb_device(),
            }),
        );
        let acq = mgr
            .acquire_lease_at("2-3", &peer_b, ClientCapabilities::default(), t0)
            .expect("acquire");
        let usbip_tok = acq.session_token.expect("usbip token");
        assert!(matches!(
            mgr.consume_session_token_for_at(
                &usbip_tok,
                "2-3",
                Some(FastPathKind::Adb),
                &peer_b,
                t0 + Duration::from_secs(1),
            ),
            Err(TokenValidationError::FastPathMismatch {
                expected: None,
                requested: Some(FastPathKind::Adb),
            })
        ));
        let fp = mgr
            .request_fast_path_at(
                "2-3",
                FastPathKind::Adb,
                &peer_b,
                t0 + Duration::from_secs(1),
            )
            .expect("request adb fast path");
        assert!(matches!(
            mgr.consume_session_token_for_at(
                &fp.session_token,
                "2-3",
                None,
                &peer_b,
                t0 + Duration::from_secs(2),
            ),
            Err(TokenValidationError::FastPathMismatch {
                expected: Some(FastPathKind::Adb),
                requested: None,
            })
        ));
        let consumed = mgr
            .consume_session_token_for_at(
                &fp.session_token,
                "2-3",
                Some(FastPathKind::Adb),
                &peer_b,
                t0 + Duration::from_secs(2),
            )
            .expect("matching fast_path token succeeds");
        assert_eq!(consumed.fast_path, Some(FastPathKind::Adb));
    }

    struct MockTopology {
        devices: std::sync::Mutex<Vec<EnumeratedUsbDevice>>,
        hotplug_rx: std::sync::Mutex<Option<tokio::sync::mpsc::Receiver<HotplugEvent>>>,
    }

    impl TopologyProvider for MockTopology {
        fn list_devices(&self) -> tailcable_sys::Result<Vec<EnumeratedUsbDevice>> {
            Ok(self.devices.lock().expect("lock").clone())
        }

        fn resolve_physical_slot(&self, dev: &EnumeratedUsbDevice) -> PhysicalSlotId {
            if dev.bus_id == "2" && dev.port_chain == [3] {
                PhysicalSlotId::with_companion_ports(
                    "2",
                    vec![3],
                    vec![PortAddress::new("1", vec![3])],
                )
            } else {
                PhysicalSlotId::new(dev.bus_id.clone(), dev.port_chain.clone())
            }
        }

        fn watch_hotplug(
            &self,
        ) -> tailcable_sys::Result<tokio::sync::mpsc::Receiver<HotplugEvent>> {
            self.hotplug_rx
                .lock()
                .expect("lock")
                .take()
                .ok_or_else(|| tailcable_sys::SysError::Usb("already taken".into()))
        }
    }

    struct MockBackendFactory;
    #[async_trait]
    impl HostDeviceBackendFactory for MockBackendFactory {
        async fn open_device(
            &self,
            dev: &EnumeratedUsbDevice,
        ) -> Result<Arc<dyn UsbDeviceBackend>> {
            if dev.summary.inferred_mode == InferredDeviceMode::Fastboot {
                Ok(MockFlashDeviceBackend::new_fastboot())
            } else {
                Ok(MockFlashDeviceBackend::new_adb())
            }
        }
    }

    struct MockAdbFactory {
        opens: AtomicUsize,
        last_seen: std::sync::Mutex<Option<(String, u16, u16)>>,
    }
    #[async_trait]
    impl AdbTransportFactory for MockAdbFactory {
        async fn open_adb_transport(
            &self,
            busid: &str,
            vid: u16,
            pid: u16,
        ) -> Result<Arc<dyn AdbUsbTransport>> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            *self.last_seen.lock().expect("lock") = Some((busid.to_string(), vid, pid));
            Ok(MockAdbUsbTransport::new(512))
        }
    }

    struct RecordingVhci {
        attached_busids: tokio::sync::Mutex<Vec<String>>,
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
            let mut list = self.attached_busids.lock().await;
            let rhport = list.len() as u32;
            list.push(busid.to_string());
            Ok(AttachedPortHandle {
                rhport,
                busid: busid.to_string(),
                devid,
                speed,
                backend: VhciBackendKind::LinuxVhciHcd,
                local_addr,
            })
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

    async fn send_adb_packet(
        stream: &mut TcpStream,
        cmd: u32,
        arg0: u32,
        arg1: u32,
        payload: &[u8],
    ) {
        let hdr = AdbPacketHeader::new(cmd, arg0, arg1, payload);
        stream
            .write_all(&hdr.encode())
            .await
            .expect("write adb hdr");
        if !payload.is_empty() {
            stream.write_all(payload).await.expect("write adb payload");
        }
        stream.flush().await.expect("flush adb");
    }

    async fn read_adb_packet(stream: &mut TcpStream) -> (AdbPacketHeader, Vec<u8>) {
        let mut hdr_buf = [0u8; ADB_HEADER_LEN];
        tokio::time::timeout(Duration::from_secs(2), stream.read_exact(&mut hdr_buf))
            .await
            .expect("adb reply header timeout")
            .expect("adb reply header");
        let hdr = parse_header(&hdr_buf).expect("valid adb reply header");
        let mut payload = vec![0u8; hdr.data_length as usize];
        if !payload.is_empty() {
            tokio::time::timeout(Duration::from_secs(2), stream.read_exact(&mut payload))
                .await
                .expect("adb reply payload timeout")
                .expect("adb reply payload");
        }
        (hdr, payload)
    }

    let make_enum_device =
        |id: &str, bus: &str, chain: Vec<u8>, busid: &str, summary| EnumeratedUsbDevice {
            device_id: id.into(),
            bus_id: bus.into(),
            port_chain: chain,
            busnum: bus.parse::<u8>().ok(),
            device_address: 5,
            busid: busid.into(),
            devid: crate::runtime::devid_from_busid(busid),
            sysfs_path: None,
            location_id: None,
            windows_instance_id: None,
            windows_location_paths: Vec::new(),
            windows_driver: None,
            summary,
        };

    let hub = MockMeshHub::new();
    let host_transport = Arc::new(
        LocalMockTransport::new(Arc::clone(&hub))
            .with_node_id("node-host-adb")
            .with_tags(["tag:host"]),
    );
    let client_transport = Arc::new(
        LocalMockTransport::new(Arc::clone(&hub))
            .with_node_id("node-client-mac")
            .with_tags(["tag:flasher"]),
    );

    let dir = temp_test_dir("adb-fastpath-e2e");
    let host_cfg = TailCableConfig {
        hostname: "adb-host-a".into(),
        state_dir: dir.join("host"),
        ..TailCableConfig::default()
    };
    let client_cfg = TailCableConfig {
        hostname: "mac-client-b".into(),
        state_dir: dir.join("client"),
        ..TailCableConfig::default()
    };

    host_transport
        .start(host_cfg.to_mesh_config())
        .await
        .expect("start host");
    client_transport
        .start(client_cfg.to_mesh_config())
        .await
        .expect("start client");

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
    let adb_factory = Arc::new(MockAdbFactory {
        opens: AtomicUsize::new(0),
        last_seen: std::sync::Mutex::new(None),
    });

    host_daemon.set_host_runtime(
        topology,
        Arc::clone(&registry),
        Arc::new(MockBackendFactory),
    );
    host_daemon.set_adb_transport_factory(Some(Arc::clone(&adb_factory) as _));

    let vhci = Arc::new(RecordingVhci {
        attached_busids: tokio::sync::Mutex::new(Vec::new()),
        detached_busids: tokio::sync::Mutex::new(Vec::new()),
    });
    let (hook_tx, mut hook_rx) = tokio::sync::mpsc::unbounded_channel();
    client_daemon.set_vhci_adapter(Some(Arc::clone(&vhci) as _));
    client_daemon.set_attach_hook(Some(Arc::new(ChannelHook { tx: hook_tx })));
    client_daemon.set_prefer_adb_fastpath(true);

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

    // Share ADB slot on Host A.
    match IpcClient::call(
        &host_ep,
        IpcRequest::Share {
            slot_id: "2-3".into(),
            share_mode: ShareMode::PortSticky(PhysicalSlotId::new("2", vec![3])),
            policy: AccessPolicy::for_peers(["mac-client-b"]),
        },
    )
    .await
    .expect("share")
    {
        IpcResponse::Shared { slot } => assert_eq!(slot.busid.as_deref(), Some("2-3")),
        other => panic!("expected Shared, got {other:?}"),
    }

    // Attach from Client B: must route via Zero-VM ADB fast-path WITHOUT invoking VHCI!
    let attachment = match IpcClient::call(
        &client_ep,
        IpcRequest::Attach {
            peer_addr: "adb-host-a".into(),
            slot_id: "2-3".into(),
            sticky: true,
            control_port: None,
        },
    )
    .await
    .expect("attach adb")
    {
        IpcResponse::Attached { attachment } => *attachment,
        other => panic!("expected Attached, got {other:?}"),
    };
    assert_eq!(attachment.state, SlotState::Attached);
    let adb_addr = attachment
        .local_bridge_addr
        .expect("ADB fast-path must expose local_bridge_addr");
    assert_eq!(adb_addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert!(
        vhci.attached_busids.lock().await.is_empty(),
        "Zero-VM ADB fast-path must NOT invoke VHCI / Micro-VM!"
    );

    let ev_initial = tokio::time::timeout(Duration::from_secs(2), hook_rx.recv())
        .await
        .expect("initial hook timeout")
        .expect("initial event");
    assert!(matches!(
        ev_initial,
        StickyAttachEvent::Attached {
            ref busid,
            vhci_handle: None,
            ..
        } if busid == "2-3"
    ));

    // Session 1: ADB CNXN + OPEN + 512B WRTE round-trip through local TCP -> Mesh -> Host MockAdbUsbTransport!
    {
        let mut s1 = TcpStream::connect(adb_addr).await.expect("connect adb 1");
        send_adb_packet(
            &mut s1,
            adb_cmd::A_CNXN,
            0x0100_0001,
            1024 * 1024,
            b"host::\0",
        )
        .await;
        let (cnxn_hdr, cnxn_payload) = read_adb_packet(&mut s1).await;
        assert_eq!(cnxn_hdr.command, adb_cmd::A_CNXN);
        assert!(
            String::from_utf8_lossy(&cnxn_payload).contains("TailCableMock"),
            "unexpected CNXN banner: {:?}",
            String::from_utf8_lossy(&cnxn_payload)
        );

        send_adb_packet(&mut s1, adb_cmd::A_OPEN, 7, 0, b"shell:id\0").await;
        let (okay_hdr, _) = read_adb_packet(&mut s1).await;
        assert_eq!(okay_hdr.command, adb_cmd::A_OKAY);

        let zlp_payload = vec![0x5au8; 512];
        send_adb_packet(&mut s1, adb_cmd::A_WRTE, 7, 1, &zlp_payload).await;
        let (wrte_okay, _) = read_adb_packet(&mut s1).await;
        assert_eq!(wrte_okay.command, adb_cmd::A_OKAY);
        let (echo_hdr, echo_payload) = read_adb_packet(&mut s1).await;
        assert_eq!(echo_hdr.command, adb_cmd::A_WRTE);
        assert_eq!(echo_payload, zlp_payload);
    }

    // Session 2: Reconnecting native `adb` client mints a fresh FastPathKind::Adb token cleanly!
    {
        let mut s2 = TcpStream::connect(adb_addr).await.expect("connect adb 2");
        send_adb_packet(
            &mut s2,
            adb_cmd::A_CNXN,
            0x0100_0001,
            1024 * 1024,
            b"host::reconnect\0",
        )
        .await;
        let (cnxn_hdr2, cnxn_payload2) = read_adb_packet(&mut s2).await;
        assert_eq!(cnxn_hdr2.command, adb_cmd::A_CNXN);
        assert!(String::from_utf8_lossy(&cnxn_payload2).contains("TailCableMock"));
    }

    assert_eq!(adb_factory.opens.load(Ordering::SeqCst), 2);
    assert_eq!(
        *adb_factory.last_seen.lock().expect("lock"),
        Some(("2-3".to_string(), 0x18d1, 0x4ee7))
    );

    // Seamless transition: `adb reboot bootloader` disconnects ADB ("2-3") and arrives as Fastboot ("1-3")
    // -> must automatically switch from Zero-VM ADB fast-path to VHCI + USB/IP v1.1.1!
    hp_tx
        .send(HotplugEvent::Disconnected {
            device_id: "dev-adb".into(),
            last_known: Some(adb_enum),
        })
        .await
        .expect("send disconnect");

    let ev_reenum = tokio::time::timeout(Duration::from_secs(2), hook_rx.recv())
        .await
        .expect("reenum timeout")
        .expect("reenum event");
    assert!(matches!(ev_reenum, StickyAttachEvent::Reenumerating { .. }));

    hp_tx
        .send(HotplugEvent::Connected(fastboot_enum))
        .await
        .expect("send fastboot connect");

    let fb_bridge_addr = match tokio::time::timeout(Duration::from_secs(2), hook_rx.recv())
        .await
        .expect("fastboot reattach timeout")
        .expect("fastboot event")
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
            assert!(
                vhci_handle.is_some(),
                "Fastboot re-enumeration must seamlessly hand off to VHCI / Micro-VM"
            );
            local_bridge_addr
        }
        other => panic!("expected Fastboot Attached event, got {other:?}"),
    };
    assert_eq!(vhci.attached_busids.lock().await.as_slice(), &["1-3"]);

    // Verify Fastboot bridge serves raw USB/IP v1.1.1 OP_REQ_IMPORT cleanly.
    let mut fb_sock = TcpStream::connect(fb_bridge_addr)
        .await
        .expect("connect fastboot usbip bridge");
    write_op_request(&mut fb_sock, &OpRequest::import("1-3"))
        .await
        .expect("write fastboot import");
    let fb_reply = read_op_reply(&mut fb_sock, &CodecLimits::default())
        .await
        .expect("read fastboot import reply");
    assert!(matches!(
        fb_reply,
        OpReply::Import {
            status: op_status::ST_OK,
            device: Some(ref dev),
        } if dev.id_vendor == 0x18d1 && dev.id_product == 0x4ee0
    ));
    drop(fb_sock);

    let _ = IpcClient::call(
        &client_ep,
        IpcRequest::Detach {
            attachment_id: attachment.attachment_id,
        },
    )
    .await
    .expect("detach");

    client_services.shutdown().await;
    host_services.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn adb_smartsocket_protocol_auto_register_disconnect_and_late_start_watcher() {
    use std::collections::BTreeSet;
    use std::sync::Mutex as StdMutex;
    use tokio::net::TcpListener;

    use crate::control::FastPathGrant;
    use crate::runtime::{
        adb_server_connect, adb_server_disconnect, adb_server_list_devices,
        adb_smartsocket_command, AdbFastPathBridgeHandle,
    };

    #[derive(Default)]
    struct MockAdbServerState {
        commands: Vec<String>,
        devices: BTreeSet<String>,
        fail_connect_reason: Option<String>,
    }

    struct MockAdbServer {
        addr: SocketAddr,
        state: Arc<StdMutex<MockAdbServerState>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl MockAdbServer {
        async fn start_on(bind_addr: SocketAddr) -> Self {
            let listener = TcpListener::bind(bind_addr).await.expect("bind mock adb");
            let addr = listener.local_addr().expect("mock adb addr");
            let state = Arc::new(StdMutex::new(MockAdbServerState::default()));
            let task_state = Arc::clone(&state);

            let task = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let conn_state = Arc::clone(&task_state);
                    tokio::spawn(async move {
                        let mut len_buf = [0u8; 4];
                        if stream.read_exact(&mut len_buf).await.is_err() {
                            return;
                        }
                        let Ok(len_str) = std::str::from_utf8(&len_buf) else {
                            return;
                        };
                        let Ok(cmd_len) = usize::from_str_radix(len_str, 16) else {
                            return;
                        };
                        let mut cmd_buf = vec![0u8; cmd_len];
                        if stream.read_exact(&mut cmd_buf).await.is_err() {
                            return;
                        }
                        let cmd = String::from_utf8_lossy(&cmd_buf).into_owned();

                        let (ok, body) = {
                            let mut guard = conn_state.lock().expect("mock adb lock");
                            guard.commands.push(cmd.clone());
                            if cmd == "host:devices" {
                                let listing: String = guard
                                    .devices
                                    .iter()
                                    .map(|d| format!("{d}\tdevice\n"))
                                    .collect();
                                (true, listing)
                            } else if let Some(target) = cmd.strip_prefix("host:connect:") {
                                if let Some(reason) = guard.fail_connect_reason.take() {
                                    (false, reason)
                                } else {
                                    guard.devices.insert(target.to_string());
                                    (true, format!("connected to {target}"))
                                }
                            } else if let Some(target) = cmd.strip_prefix("host:disconnect:") {
                                guard.devices.remove(target);
                                (true, format!("disconnected {target}"))
                            } else {
                                (false, format!("unknown command '{cmd}'"))
                            }
                        };

                        let status = if ok { "OKAY" } else { "FAIL" };
                        let wire = format!("{status}{:04x}{body}", body.len());
                        let _ = stream.write_all(wire.as_bytes()).await;
                        let _ = stream.flush().await;
                    });
                }
            });

            Self { addr, state, task }
        }

        fn commands(&self) -> Vec<String> {
            self.state.lock().expect("lock").commands.clone()
        }

        fn stop(self) {
            self.task.abort();
        }
    }

    // 1. Direct SmartSocket wire formatting & OKAY/FAIL parsing
    let server = MockAdbServer::start_on(SocketAddr::from(([127, 0, 0, 1], 0))).await;
    let fake_target = SocketAddr::from(([127, 0, 0, 1], 15599));

    assert_eq!(
        adb_server_list_devices(server.addr)
            .await
            .expect("empty devices"),
        ""
    );
    let conn_msg = adb_server_connect(server.addr, fake_target)
        .await
        .expect("connect ok");
    assert_eq!(conn_msg, format!("connected to {fake_target}"));
    let listed = adb_server_list_devices(server.addr)
        .await
        .expect("listed devices");
    assert!(listed.contains(&format!("{fake_target}\tdevice")));

    let disc_msg = adb_server_disconnect(server.addr, fake_target)
        .await
        .expect("disconnect ok");
    assert_eq!(disc_msg, format!("disconnected {fake_target}"));
    assert_eq!(
        adb_server_list_devices(server.addr)
            .await
            .expect("empty after disconnect"),
        ""
    );

    // FAIL responses must surface descriptive error containing the ADB server's failure reason.
    server.state.lock().expect("lock").fail_connect_reason =
        Some("unable to connect to 127.0.0.1:15599".to_string());
    let fail_err = adb_server_connect(server.addr, fake_target)
        .await
        .expect_err("expected FAIL error");
    assert!(
        fail_err
            .to_string()
            .contains("unable to connect to 127.0.0.1:15599"),
        "unexpected error: {fail_err}"
    );
    let unknown_err = adb_smartsocket_command(server.addr, "host:bogus")
        .await
        .expect_err("unknown command must fail");
    assert!(unknown_err.to_string().contains("unknown command"));

    // Spin up a lightweight ControlServer/ControlClient over LocalMockTransport to drive AdbFastPathBridgeHandle.
    let hub = MockMeshHub::new();
    let host_t = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("ss-host"));
    let client_t = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("ss-client"));
    let dir = temp_test_dir("adb-smartsocket");
    host_t
        .start(MeshConfig::new("ss-host", dir.join("host")))
        .await
        .expect("start host");
    client_t
        .start(MeshConfig::new("ss-client", dir.join("client")))
        .await
        .expect("start client");
    let leases = Arc::new(PortStickyLeaseManager::new(LeaseManagerConfig::default()));
    let ctrl_server = ControlServer::start(
        Arc::clone(&host_t) as Arc<dyn MeshTransport>,
        Arc::clone(&leases),
        35410,
        ControlServerConfig::default(),
    )
    .await
    .expect("start ctrl server");
    let ctrl_client = Arc::new(
        ControlClient::connect(client_t.as_ref(), "ss-host", 35410)
            .await
            .expect("connect ctrl client"),
    );

    let make_grant = || FastPathGrant {
        slot_id: "2-3".into(),
        kind: FastPathKind::Adb,
        session_token: "tok-ss-1".into(),
        data_port: 35400,
        volume_name: None,
    };

    // 2. AdbFastPathBridgeHandle with running mock 5037: auto-connects on start and auto-disconnects on shutdown!
    server.state.lock().expect("lock").commands.clear();
    let bridge1 = AdbFastPathBridgeHandle::start_with_adb_server(
        Arc::clone(&client_t) as Arc<dyn MeshTransport>,
        Arc::clone(&ctrl_client),
        "ss-host".into(),
        "2-3".into(),
        "2-3".into(),
        make_grant(),
        server.addr,
        Duration::from_millis(40),
        true,
        false,
    )
    .await
    .expect("start bridge1");
    let addr1 = bridge1.local_addr();
    let expected_connect1 = format!("host:connect:{addr1}");
    let expected_disconnect1 = format!("host:disconnect:{addr1}");

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if server.commands().contains(&expected_connect1) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "bridge1 did not auto-register with running mock 5037: {:?}",
            server.commands()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    bridge1.shutdown().await;
    assert!(
        server.commands().contains(&expected_disconnect1),
        "bridge1 shutdown must send host:disconnect: {:?}",
        server.commands()
    );
    assert!(
        !adb_server_list_devices(server.addr)
            .await
            .expect("list")
            .contains(&addr1.to_string()),
        "device must be removed from mock 5037 after shutdown"
    );
    server.stop();

    // 3. Late-start 5037 watcher: start bridge BEFORE mock 5037 binds, verify automatic
    //    registration once 5037 starts, NO spam after manual disconnect while 5037 stays up,
    //    and automatic re-registration if 5037 stops & restarts!
    let reserved_addr = {
        let tmp = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("reserve port");
        tmp.local_addr().expect("reserved addr")
    };

    let bridge2 = AdbFastPathBridgeHandle::start_with_adb_server(
        Arc::clone(&client_t) as Arc<dyn MeshTransport>,
        Arc::clone(&ctrl_client),
        "ss-host".into(),
        "2-3".into(),
        "2-3".into(),
        make_grant(),
        reserved_addr,
        Duration::from_millis(40),
        true,
        false,
    )
    .await
    .expect("start bridge2 before 5037 exists");
    let addr2 = bridge2.local_addr();
    let expected_connect2 = format!("host:connect:{addr2}");
    let expected_disconnect2 = format!("host:disconnect:{addr2}");

    // Let watcher observe 5037 offline initially.
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Now start mock 5037 (simulating user opening scrcpy / custom adb later).
    let late_server1 = MockAdbServer::start_on(reserved_addr).await;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if late_server1.commands().contains(&expected_connect2) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "late-start watcher failed to register once mock 5037 came up: {:?}",
            late_server1.commands()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // If user manually runs `adb disconnect` while 5037 stays alive, watcher must NOT fight them!
    adb_server_disconnect(reserved_addr, addr2)
        .await
        .expect("manual disconnect");
    tokio::time::sleep(Duration::from_millis(160)).await;
    let connect_count = late_server1
        .commands()
        .iter()
        .filter(|c| *c == &expected_connect2)
        .count();
    assert_eq!(
        connect_count, 1,
        "watcher must not spam host:connect while 5037 stays up after manual disconnect"
    );

    // If 5037 stops and restarts later, watcher resets and auto-registers again cleanly!
    late_server1.stop();
    tokio::time::sleep(Duration::from_millis(120)).await;

    let late_server2 = MockAdbServer::start_on(reserved_addr).await;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if late_server2.commands().contains(&expected_connect2) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "watcher failed to re-register after 5037 restart: {:?}",
            late_server2.commands()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    bridge2.shutdown().await;
    assert!(
        late_server2.commands().contains(&expected_disconnect2),
        "bridge2 shutdown must disconnect from restarted 5037"
    );
    late_server2.stop();

    ctrl_client.close();
    ctrl_server.shutdown().await;
    let _ = client_t.shutdown().await;
    let _ = host_t.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn bridge_bind_scope_vmnet_peer_filtering_and_reject_loop() {
    use std::net::Ipv6Addr;

    use crate::bridge::{is_allowed_bridge_peer, BridgeBindScope};

    let loopback_v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let loopback_v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let mapped_loopback = IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped());
    let vmnet_guest = IpAddr::V4(Ipv4Addr::new(192, 168, 64, 2));
    let vmnet_gw = IpAddr::V4(Ipv4Addr::new(192, 168, 64, 1));
    let mapped_vmnet = IpAddr::V6(Ipv4Addr::new(192, 168, 64, 2).to_ipv6_mapped());
    let lan_other = IpAddr::V4(Ipv4Addr::new(192, 168, 9, 108));
    let mapped_lan = IpAddr::V6(Ipv4Addr::new(192, 168, 9, 108).to_ipv6_mapped());
    let corp_other = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5));
    let adjacent_subnet = IpAddr::V4(Ipv4Addr::new(192, 168, 65, 2));

    // 1. LoopbackOnly allows loopback only, rejecting vmnet and LAN peers.
    assert!(is_allowed_bridge_peer(
        loopback_v4,
        BridgeBindScope::LoopbackOnly
    ));
    assert!(is_allowed_bridge_peer(
        loopback_v6,
        BridgeBindScope::LoopbackOnly
    ));
    assert!(is_allowed_bridge_peer(
        mapped_loopback,
        BridgeBindScope::LoopbackOnly
    ));
    assert!(!is_allowed_bridge_peer(
        vmnet_guest,
        BridgeBindScope::LoopbackOnly
    ));
    assert!(!is_allowed_bridge_peer(
        mapped_vmnet,
        BridgeBindScope::LoopbackOnly
    ));
    assert!(!is_allowed_bridge_peer(
        lan_other,
        BridgeBindScope::LoopbackOnly
    ));

    // 2. LoopbackAndVmnet allows loopback + 192.168.64.0/24 (incl. IPv4-mapped IPv6),
    //    and rejects arbitrary LAN / RFC1918 peers.
    assert!(is_allowed_bridge_peer(
        loopback_v4,
        BridgeBindScope::LoopbackAndVmnet
    ));
    assert!(is_allowed_bridge_peer(
        loopback_v6,
        BridgeBindScope::LoopbackAndVmnet
    ));
    assert!(is_allowed_bridge_peer(
        vmnet_guest,
        BridgeBindScope::LoopbackAndVmnet
    ));
    assert!(is_allowed_bridge_peer(
        vmnet_gw,
        BridgeBindScope::LoopbackAndVmnet
    ));
    assert!(is_allowed_bridge_peer(
        mapped_vmnet,
        BridgeBindScope::LoopbackAndVmnet
    ));
    assert!(!is_allowed_bridge_peer(
        lan_other,
        BridgeBindScope::LoopbackAndVmnet
    ));
    assert!(!is_allowed_bridge_peer(
        mapped_lan,
        BridgeBindScope::LoopbackAndVmnet
    ));
    assert!(!is_allowed_bridge_peer(
        corp_other,
        BridgeBindScope::LoopbackAndVmnet
    ));
    assert!(!is_allowed_bridge_peer(
        adjacent_subnet,
        BridgeBindScope::LoopbackAndVmnet
    ));

    // 3. Real LoopbackAndVmnet bridge binds 0.0.0.0:<port>, exposes 127.0.0.1:<port>,
    //    immediately drops rejected connections without tearing down the listener, and pumps
    //    bidirectional bytes cleanly once an allowed peer connects.
    let (client_end, mut host_end) = tokio::io::duplex(4096);
    let host_echo = tokio::spawn(async move {
        let mut buf = [0u8; 16];
        let n = host_end.read(&mut buf).await.expect("host read");
        assert_eq!(&buf[..n], b"usbip-vmnet-ok");
        host_end.write_all(b"host-ack").await.expect("host write");
        host_end.flush().await.expect("host flush");
    });

    let attempts = Arc::new(AtomicUsize::new(0));
    let filter_attempts = Arc::clone(&attempts);
    let bridge = LoopbackBridge::bind_and_spawn_with_filter(
        Box::new(client_end),
        BridgeBindScope::LoopbackAndVmnet,
        move |ip| {
            let n = filter_attempts.fetch_add(1, Ordering::SeqCst);
            // Reject the very first connection to exercise the unauthorized-peer drop & loop path,
            // then enforce the real LoopbackAndVmnet allowlist on subsequent connections.
            n > 0 && is_allowed_bridge_peer(ip, BridgeBindScope::LoopbackAndVmnet)
        },
    )
    .await
    .expect("bind scoped bridge");

    assert_eq!(bridge.bind_scope(), BridgeBindScope::LoopbackAndVmnet);
    assert!(
        bridge.bound_addr().ip().is_unspecified(),
        "LoopbackAndVmnet must bind 0.0.0.0 so vmnet gateway 192.168.64.1 reaches it, got {}",
        bridge.bound_addr()
    );
    assert_eq!(bridge.local_addr().ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_eq!(bridge.local_addr().port(), bridge.bound_addr().port());

    // First (rejected) connection must close immediately without consuming the mesh stream.
    let mut rejected = TcpStream::connect(bridge.local_addr())
        .await
        .expect("connect rejected peer");
    let mut probe = [0u8; 8];
    let read_res = tokio::time::timeout(Duration::from_secs(1), rejected.read(&mut probe))
        .await
        .expect("rejected peer must close promptly");
    assert!(
        matches!(read_res, Ok(0) | Err(_)),
        "unauthorized peer must be dropped immediately, got {read_res:?}"
    );
    drop(rejected);

    // Second (allowed) connection succeeds and exchanges bidirectional bytes cleanly.
    let mut allowed = TcpStream::connect(bridge.local_addr())
        .await
        .expect("connect allowed peer");
    allowed
        .write_all(b"usbip-vmnet-ok")
        .await
        .expect("write allowed");
    allowed.flush().await.expect("flush allowed");
    let mut ack = [0u8; 8];
    allowed.read_exact(&mut ack).await.expect("read ack");
    assert_eq!(&ack, b"host-ack");
    drop(allowed);

    host_echo.await.expect("host echo task");
    let stats = bridge.wait().await.expect("bridge stats");
    assert_eq!(stats.local_to_remote_bytes, 14);
    assert_eq!(stats.remote_to_local_bytes, 8);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn storage_fastpath_e2e_macos_host_webdav_crud_range_and_detach() {
    use tailcable_sys::{
        AttachedPortHandle, AttachedPortInfo, ClientVhciAdapter, EnumeratedUsbDevice, HotplugEvent,
        StorageExportRoot, TopologyProvider, VhciBackendKind,
    };
    use tailcable_usbip::{DeviceRegistry, UsbDeviceBackend};

    use crate::runtime::{HostDeviceBackendFactory, StorageVolumeResolver, UsbIpDataHandler};

    let sample_mass_storage = || UsbDeviceSummary {
        vid: 0x0781,
        pid: 0x5581,
        manufacturer: Some("SanDisk".into()),
        product: Some("Ultra USB 3.0".into()),
        serial: Some("SD-USB-001".into()),
        speed: UsbSpeed::Super,
        device_class: 0,
        device_subclass: 0,
        device_protocol: 0,
        interfaces: vec![UsbInterfaceSummary {
            interface_number: 0,
            class: 0x08,
            subclass: 0x06,
            protocol: 0x50,
            interface_name: Some("Mass Storage".into()),
        }],
        inferred_mode: InferredDeviceMode::MassStorage,
    };

    struct MockStorageTopology {
        devices: std::sync::Mutex<Vec<EnumeratedUsbDevice>>,
        hotplug_rx: std::sync::Mutex<Option<tokio::sync::mpsc::Receiver<HotplugEvent>>>,
    }
    impl TopologyProvider for MockStorageTopology {
        fn list_devices(&self) -> tailcable_sys::Result<Vec<EnumeratedUsbDevice>> {
            Ok(self.devices.lock().expect("lock").clone())
        }
        fn resolve_physical_slot(&self, dev: &EnumeratedUsbDevice) -> PhysicalSlotId {
            PhysicalSlotId::new(dev.bus_id.clone(), dev.port_chain.clone())
        }
        fn watch_hotplug(
            &self,
        ) -> tailcable_sys::Result<tokio::sync::mpsc::Receiver<HotplugEvent>> {
            self.hotplug_rx
                .lock()
                .expect("lock")
                .take()
                .ok_or_else(|| tailcable_sys::SysError::Usb("already taken".into()))
        }
    }

    // Simulates macOS SIP/IOUSBMassStorageDriver blocking raw nusb::open on a mounted U盘:
    // sharing MUST STILL SUCCEED via File-Level Storage Fast-Path!
    struct FailingRawUsbFactory;
    #[async_trait]
    impl HostDeviceBackendFactory for FailingRawUsbFactory {
        async fn open_device(
            &self,
            _dev: &EnumeratedUsbDevice,
        ) -> Result<Arc<dyn UsbDeviceBackend>> {
            Err(DaemonError::UsbIp(
                "kIOReturnExclusiveAccess: mass storage claimed by macOS kernel".into(),
            ))
        }
    }

    struct MockVolumeResolver {
        volume_dir: std::path::PathBuf,
    }
    #[async_trait]
    impl StorageVolumeResolver for MockVolumeResolver {
        async fn resolve_volumes(&self, _dev: &EnumeratedUsbDevice) -> Result<StorageExportRoot> {
            Ok(StorageExportRoot::SingleVolume {
                name: "TailUSB".into(),
                path: self.volume_dir.clone(),
            })
        }
    }

    struct NeverCalledVhci {
        attach_calls: AtomicUsize,
    }
    #[async_trait]
    impl ClientVhciAdapter for NeverCalledVhci {
        async fn attach(
            &self,
            local_addr: SocketAddr,
            busid: &str,
            devid: u32,
            speed: UsbSpeed,
        ) -> tailcable_sys::Result<AttachedPortHandle> {
            self.attach_calls.fetch_add(1, Ordering::SeqCst);
            Ok(AttachedPortHandle {
                rhport: 0,
                busid: busid.to_string(),
                devid,
                speed,
                backend: VhciBackendKind::LinuxVhciHcd,
                local_addr,
            })
        }
        async fn detach(&self, _handle: &AttachedPortHandle) -> tailcable_sys::Result<()> {
            Ok(())
        }
        async fn list_attached(&self) -> tailcable_sys::Result<Vec<AttachedPortInfo>> {
            Ok(Vec::new())
        }
    }

    async fn http_call(addr: SocketAddr, req: &[u8]) -> (u16, String, Vec<u8>) {
        let mut s = TcpStream::connect(addr).await.expect("connect webdav");
        s.write_all(req).await.expect("write");
        s.flush().await.expect("flush");
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let head_end = loop {
            let n = tokio::time::timeout(Duration::from_secs(2), s.read(&mut tmp))
                .await
                .expect("http read timeout")
                .expect("http read");
            assert!(n > 0, "EOF before HTTP response headers");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
        let status: u16 = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let clen: usize = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.eq_ignore_ascii_case("content-length") {
                    v.trim().parse().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let mut body = buf[head_end..].to_vec();
        while body.len() < clen {
            let n = tokio::time::timeout(Duration::from_secs(2), s.read(&mut tmp))
                .await
                .expect("http body timeout")
                .expect("http body");
            assert!(n > 0, "EOF mid HTTP body");
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(clen);
        (status, head, body)
    }

    let dir = temp_test_dir("storage-fastpath-e2e");
    let vol_dir = dir.join("mounted_tailusb");
    std::fs::create_dir_all(&vol_dir).expect("mkdir vol");
    std::fs::write(vol_dir.join("seed.txt"), b"0123456789tailcable-drive").expect("write seed");

    let hub = MockMeshHub::new();
    let host_t = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("sf-host"));
    let client_t = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("sf-client"));

    let host_cfg = TailCableConfig {
        hostname: "mac-host-storage".into(),
        state_dir: dir.join("host"),
        ..TailCableConfig::default()
    };
    let client_cfg = TailCableConfig {
        hostname: "client-box".into(),
        state_dir: dir.join("client"),
        ..TailCableConfig::default()
    };
    host_t
        .start(host_cfg.to_mesh_config())
        .await
        .expect("start host");
    client_t
        .start(client_cfg.to_mesh_config())
        .await
        .expect("start client");

    let host_daemon = TailCableDaemon::new(host_cfg, host_t).expect("host daemon");
    let client_daemon = TailCableDaemon::new(client_cfg, client_t).expect("client daemon");

    let usb_dev = EnumeratedUsbDevice {
        device_id: "dev-usb-disk".into(),
        bus_id: "01".into(),
        port_chain: vec![2],
        busnum: Some(1),
        device_address: 4,
        busid: "01-2".into(),
        devid: crate::runtime::devid_from_busid("01-2"),
        sysfs_path: None,
        location_id: Some(0x0120_0000),
        windows_instance_id: None,
        windows_location_paths: Vec::new(),
        windows_driver: None,
        summary: sample_mass_storage(),
    };
    let (_hp_tx, hp_rx) = tokio::sync::mpsc::channel(8);
    let topology = Arc::new(MockStorageTopology {
        devices: std::sync::Mutex::new(vec![usb_dev]),
        hotplug_rx: std::sync::Mutex::new(Some(hp_rx)),
    });
    let registry = Arc::new(DeviceRegistry::new());
    let resolver = Arc::new(MockVolumeResolver {
        volume_dir: vol_dir.clone(),
    });

    // Enable macOS-style host storage fast-path (works deterministically on macOS, Linux & Windows tests).
    host_daemon.set_storage_volume_resolver(Some(resolver), Some(true));
    host_daemon.set_host_runtime(
        topology,
        Arc::clone(&registry),
        Arc::new(FailingRawUsbFactory),
    );

    let vhci = Arc::new(NeverCalledVhci {
        attach_calls: AtomicUsize::new(0),
    });
    client_daemon.set_vhci_adapter(Some(Arc::clone(&vhci) as _));
    client_daemon.set_auto_mount_storage(false);
    client_daemon.set_prefer_storage_nfs(false);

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

    // 1. Host shares Mass Storage slot even though FailingRawUsbFactory fails raw USB open!
    let shared_slot = match IpcClient::call(
        &host_ep,
        IpcRequest::Share {
            slot_id: "01-2".into(),
            share_mode: ShareMode::PortSticky(PhysicalSlotId::new("01", vec![2])),
            policy: AccessPolicy::for_peers(["client-box"]),
        },
    )
    .await
    .expect("share storage slot")
    {
        IpcResponse::Shared { slot } => *slot,
        other => panic!("expected Shared, got {other:?}"),
    };
    assert_eq!(shared_slot.preferred_fast_path, Some(FastPathKind::Storage));
    assert_eq!(shared_slot.storage_volume_name.as_deref(), Some("TailUSB"));

    // 2. Client attaches: auto-routes to FastPathKind::Storage WITHOUT invoking VHCI/Micro-VM!
    let attachment = match IpcClient::call(
        &client_ep,
        IpcRequest::Attach {
            peer_addr: "mac-host-storage".into(),
            slot_id: "01-2".into(),
            sticky: true,
            control_port: None,
        },
    )
    .await
    .expect("attach storage")
    {
        IpcResponse::Attached { attachment } => *attachment,
        other => panic!("expected Attached, got {other:?}"),
    };
    assert_eq!(attachment.fast_path, Some(FastPathKind::Storage));
    assert_eq!(attachment.volume_name.as_deref(), Some("TailUSB"));
    let bridge_addr = attachment
        .local_bridge_addr
        .expect("storage fast-path bridge addr");
    assert_eq!(
        attachment.webdav_url.as_deref(),
        Some(format!("http://{bridge_addr}/").as_str())
    );
    assert_eq!(
        vhci.attach_calls.load(Ordering::SeqCst),
        0,
        "Storage Fast-Path must never invoke VHCI/Micro-VM"
    );

    // 3. Full WebDAV round-trip over encrypted mesh Data Plane (:32400) across parallel connections!
    let (st_opt, head_opt, _) = http_call(
        bridge_addr,
        b"OPTIONS / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st_opt, 200);
    assert!(head_opt.contains("DAV: 1, 2"));

    let (st_pf, _, body_pf) = http_call(
        bridge_addr,
        b"PROPFIND / HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st_pf, 207);
    assert!(String::from_utf8_lossy(&body_pf).contains("seed.txt"));

    // Concurrent PUT + Range GET over separate TCP connections (proves fresh token minting & parallel WebDAV!).
    let put_fut = http_call(
        bridge_addr,
        b"PUT /uploaded.bin HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 11\r\nConnection: close\r\n\r\nhello-drive",
    );
    let range_fut = http_call(
        bridge_addr,
        b"GET /seed.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=10-18\r\nConnection: close\r\n\r\n",
    );
    let ((st_put, _, _), (st_range, head_range, body_range)) = tokio::join!(put_fut, range_fut);
    assert_eq!(st_put, 201);
    assert_eq!(st_range, 206);
    assert!(head_range.contains("Content-Range: bytes 10-18/25"));
    assert_eq!(&body_range, b"tailcable");
    assert_eq!(
        std::fs::read(vol_dir.join("uploaded.bin")).expect("read uploaded"),
        b"hello-drive"
    );

    // MOVE & DELETE
    let (st_mv, _, _) = http_call(
        bridge_addr,
        b"MOVE /uploaded.bin HTTP/1.1\r\nHost: 127.0.0.1\r\nDestination: http://127.0.0.1/renamed.bin\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st_mv, 201);
    assert!(vol_dir.join("renamed.bin").exists());

    let (st_del, _, _) = http_call(
        bridge_addr,
        b"DELETE /renamed.bin HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st_del, 204);
    assert!(!vol_dir.join("renamed.bin").exists());

    // 4. Clean detach releases lease and closes WebDAV bridge listener.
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

    client_services.shutdown().await;
    host_services.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sync_slot_device_prefers_exact_primary_port_over_simultaneous_companion_and_falls_back_when_absent(
) {
    use std::collections::HashMap;
    use tailcable_sys::{EnumeratedUsbDevice, HotplugEvent, TopologyProvider};
    use tailcable_usbip::mock::MockFlashDeviceBackend;
    use tailcable_usbip::{DeviceRegistry, UsbDeviceBackend};

    use crate::runtime::{HostDeviceBackendFactory, HostHotplugBridge, StorageVolumeResolver};

    struct MutableTopology {
        devices: std::sync::Mutex<Vec<EnumeratedUsbDevice>>,
    }
    impl TopologyProvider for MutableTopology {
        fn list_devices(&self) -> tailcable_sys::Result<Vec<EnumeratedUsbDevice>> {
            Ok(self.devices.lock().expect("lock").clone())
        }
        fn resolve_physical_slot(&self, dev: &EnumeratedUsbDevice) -> PhysicalSlotId {
            PhysicalSlotId::new(dev.bus_id.clone(), dev.port_chain.clone())
        }
        fn watch_hotplug(
            &self,
        ) -> tailcable_sys::Result<tokio::sync::mpsc::Receiver<HotplugEvent>> {
            let (_tx, rx) = tokio::sync::mpsc::channel(4);
            Ok(rx)
        }
    }

    struct RecordingBackendFactory {
        opened: std::sync::Mutex<Vec<String>>,
    }
    #[async_trait]
    impl HostDeviceBackendFactory for RecordingBackendFactory {
        async fn open_device(
            &self,
            dev: &EnumeratedUsbDevice,
        ) -> Result<Arc<dyn UsbDeviceBackend>> {
            self.opened.lock().expect("lock").push(dev.busid.clone());
            Ok(MockFlashDeviceBackend::new_adb() as Arc<dyn UsbDeviceBackend>)
        }
    }

    struct UnusedResolver;
    #[async_trait]
    impl StorageVolumeResolver for UnusedResolver {
        async fn resolve_volumes(
            &self,
            _dev: &EnumeratedUsbDevice,
        ) -> Result<tailcable_sys::StorageExportRoot> {
            Err(DaemonError::UsbIp("not used".into()))
        }
    }

    let companion_mouse = EnumeratedUsbDevice {
        device_id: "dev-mouse".into(),
        bus_id: "3635".into(),
        port_chain: vec![5, 1],
        busnum: None,
        device_address: 7,
        busid: "3635-5.1".into(),
        devid: crate::runtime::devid_from_busid("3635-5.1"),
        sysfs_path: None,
        location_id: None,
        windows_instance_id: Some("USB\\VID_09DA&PID_F613\\MOUSE".into()),
        windows_location_paths: Vec::new(),
        windows_driver: Some("HidUsb".into()),
        summary: UsbDeviceSummary {
            vid: 0x09da,
            pid: 0xf613,
            manufacturer: Some("A4Tech".into()),
            product: Some("USB Mouse".into()),
            serial: None,
            speed: UsbSpeed::Full,
            device_class: 0,
            device_subclass: 0,
            device_protocol: 0,
            interfaces: vec![UsbInterfaceSummary {
                interface_number: 0,
                class: 0x03,
                subclass: 0x01,
                protocol: 0x02,
                interface_name: Some("HID".into()),
            }],
            inferred_mode: InferredDeviceMode::Unknown,
        },
    };

    let primary_phone = EnumeratedUsbDevice {
        device_id: "dev-primary".into(),
        bus_id: "3635".into(),
        port_chain: vec![13, 1],
        busnum: None,
        device_address: 9,
        busid: "3635-13.1".into(),
        devid: crate::runtime::devid_from_busid("3635-13.1"),
        sysfs_path: None,
        location_id: None,
        windows_instance_id: Some("USB\\VID_18D1&PID_4EE7\\PHONE".into()),
        windows_location_paths: Vec::new(),
        windows_driver: Some("WinUSB".into()),
        summary: sample_adb_device(),
    };

    // Place companion port BEFORE primary port in enumeration order to reproduce hijack ordering.
    let topology = Arc::new(MutableTopology {
        devices: std::sync::Mutex::new(vec![companion_mouse.clone(), primary_phone.clone()]),
    });
    let leases = Arc::new(PortStickyLeaseManager::new(LeaseManagerConfig::default()));
    let registry = Arc::new(DeviceRegistry::new());
    let factory = Arc::new(RecordingBackendFactory {
        opened: std::sync::Mutex::new(Vec::new()),
    });

    let bridge = HostHotplugBridge::with_storage_fastpath(
        Arc::clone(&topology) as _,
        Arc::clone(&leases),
        Arc::clone(&registry),
        Arc::clone(&factory) as _,
        Arc::new(std::sync::Mutex::new(HashMap::new())),
        Arc::new(UnusedResolver),
        false,
    );

    leases.share_slot(
        "3635-13.1",
        ShareMode::PortSticky(PhysicalSlotId::with_companion_ports(
            "3635",
            vec![13, 1],
            vec![PortAddress::new("3635", vec![5, 1])],
        )),
        AccessPolicy::allow_all_tailnet(),
        None,
    );

    // 1. sync_slot_device MUST pick exact primary port `3635-13.1`, NOT earlier companion `3635-5.1`.
    let synced = bridge
        .sync_slot_device("3635-13.1")
        .await
        .expect("sync_slot_device")
        .expect("present device");
    assert_eq!(synced.busid, "3635-13.1");
    assert_eq!(synced.summary.vid, 0x18d1);
    assert!(registry.get("3635-13.1").is_some());
    assert!(registry.get("3635-5.1").is_none());

    // 2. sync_all_shared_slots MUST also capture only the primary port (never the occupied companion).
    factory.opened.lock().expect("lock").clear();
    let count = bridge
        .sync_all_shared_slots()
        .await
        .expect("sync_all_shared_slots");
    assert_eq!(count, 1);
    assert_eq!(
        factory.opened.lock().expect("lock").as_slice(),
        &["3635-13.1"]
    );

    // 3. Defense-in-depth: while primary `3635-13.1` is present, a companion arrival MUST NOT overwrite it.
    let notes = leases.on_device_arrived(crate::runtime::enumerated_to_present(&companion_mouse));
    assert!(notes.is_empty());
    let slot_now = leases
        .list_shared_slots()
        .into_iter()
        .find(|s| s.slot_id == "3635-13.1")
        .expect("slot");
    assert_eq!(slot_now.current_device.expect("device").vid, 0x18d1);

    // 4. When primary port `3635-13.1` departs (e.g. phone re-enumerates onto USB2 companion `3635-5.1`),
    // sync_slot_device cleanly falls back to companion `3635-5.1`.
    leases.on_device_departed("3635", &[13, 1], "mode switch");
    *topology.devices.lock().expect("lock") = vec![companion_mouse];
    let fallback = bridge
        .sync_slot_device("3635-13.1")
        .await
        .expect("sync fallback")
        .expect("companion present");
    assert_eq!(fallback.busid, "3635-5.1");
    assert_eq!(fallback.summary.vid, 0x09da);
}

#[tokio::test]
async fn windows_usbstor_storage_fastpath_fallback_when_raw_open_fails_serves_webdav() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tailcable_sys::{
        AttachedPortHandle, AttachedPortInfo, ClientVhciAdapter, EnumeratedUsbDevice, HotplugEvent,
        StorageExportRoot, TopologyProvider, VhciBackendKind,
    };
    use tailcable_usbip::{DeviceRegistry, UsbDeviceBackend};

    use crate::runtime::{HostDeviceBackendFactory, StorageVolumeResolver, UsbIpDataHandler};

    struct WinTopology {
        devices: std::sync::Mutex<Vec<EnumeratedUsbDevice>>,
        hotplug_rx: std::sync::Mutex<Option<tokio::sync::mpsc::Receiver<HotplugEvent>>>,
    }
    impl TopologyProvider for WinTopology {
        fn list_devices(&self) -> tailcable_sys::Result<Vec<EnumeratedUsbDevice>> {
            Ok(self.devices.lock().expect("lock").clone())
        }
        fn resolve_physical_slot(&self, dev: &EnumeratedUsbDevice) -> PhysicalSlotId {
            PhysicalSlotId::new(dev.bus_id.clone(), dev.port_chain.clone())
        }
        fn watch_hotplug(
            &self,
        ) -> tailcable_sys::Result<tokio::sync::mpsc::Receiver<HotplugEvent>> {
            self.hotplug_rx
                .lock()
                .expect("lock")
                .take()
                .ok_or_else(|| tailcable_sys::SysError::Usb("already taken".into()))
        }
    }

    // Simulates Windows USBSTOR blocking raw `nusb::open` (without Zadig/usbipd-win).
    struct WindowsUsbStorFailingFactory;
    #[async_trait]
    impl HostDeviceBackendFactory for WindowsUsbStorFailingFactory {
        async fn open_device(
            &self,
            _dev: &EnumeratedUsbDevice,
        ) -> Result<Arc<dyn UsbDeviceBackend>> {
            Err(DaemonError::UsbIp(
                "Windows USBSTOR driver owns this Mass Storage device (WinUSB not bound)".into(),
            ))
        }
    }

    struct CapturingWindowsVolumeResolver {
        volume_dir: std::path::PathBuf,
        seen_instance_ids: std::sync::Mutex<Vec<Option<String>>>,
    }
    #[async_trait]
    impl StorageVolumeResolver for CapturingWindowsVolumeResolver {
        async fn resolve_volumes(&self, dev: &EnumeratedUsbDevice) -> Result<StorageExportRoot> {
            self.seen_instance_ids
                .lock()
                .expect("lock")
                .push(dev.windows_instance_id.clone());
            Ok(StorageExportRoot::SingleVolume {
                name: "Ventoy".into(),
                path: self.volume_dir.clone(),
            })
        }
    }

    struct NeverVhci(AtomicUsize);
    #[async_trait]
    impl ClientVhciAdapter for NeverVhci {
        async fn attach(
            &self,
            local_addr: SocketAddr,
            busid: &str,
            devid: u32,
            speed: UsbSpeed,
        ) -> tailcable_sys::Result<AttachedPortHandle> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(AttachedPortHandle {
                rhport: 0,
                busid: busid.to_string(),
                devid,
                speed,
                backend: VhciBackendKind::LinuxVhciHcd,
                local_addr,
            })
        }
        async fn detach(&self, _handle: &AttachedPortHandle) -> tailcable_sys::Result<()> {
            Ok(())
        }
        async fn list_attached(&self) -> tailcable_sys::Result<Vec<AttachedPortInfo>> {
            Ok(Vec::new())
        }
    }

    async fn raw_http(addr: SocketAddr, req: &[u8]) -> (u16, Vec<u8>) {
        let mut s = TcpStream::connect(addr).await.expect("connect");
        s.write_all(req).await.expect("write");
        s.flush().await.expect("flush");
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let head_end = loop {
            let n = tokio::time::timeout(Duration::from_secs(2), s.read(&mut tmp))
                .await
                .expect("read timeout")
                .expect("read");
            assert!(n > 0);
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]);
        let status: u16 = head
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let clen: usize = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.eq_ignore_ascii_case("content-length") {
                    v.trim().parse().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let mut body = buf[head_end..].to_vec();
        while body.len() < clen {
            let n = tokio::time::timeout(Duration::from_secs(2), s.read(&mut tmp))
                .await
                .expect("body timeout")
                .expect("body read");
            assert!(n > 0);
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(clen);
        (status, body)
    }

    let dir = temp_test_dir("win-usbstor-fastpath");
    let vol_dir = dir.join("drive_e");
    std::fs::create_dir_all(&vol_dir).expect("mkdir drive_e");
    std::fs::write(vol_dir.join("iso-list.txt"), b"windows-drive-ok").expect("seed");

    let hub = MockMeshHub::new();
    let host_t = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("win-host"));
    let client_t = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("mac-client"));

    let host_cfg = TailCableConfig {
        hostname: "win-desktop".into(),
        state_dir: dir.join("host"),
        ..TailCableConfig::default()
    };
    let client_cfg = TailCableConfig {
        hostname: "macbook".into(),
        state_dir: dir.join("client"),
        ..TailCableConfig::default()
    };
    host_t
        .start(host_cfg.to_mesh_config())
        .await
        .expect("start host");
    client_t
        .start(client_cfg.to_mesh_config())
        .await
        .expect("start client");

    let host_daemon = TailCableDaemon::new(host_cfg, host_t).expect("host daemon");
    let client_daemon = TailCableDaemon::new(client_cfg, client_t).expect("client daemon");

    let win_instance = "USB\\VID_0781&PID_5581\\4C53000123456789".to_string();
    let win_usb_disk = EnumeratedUsbDevice {
        device_id: "win-disk-1".into(),
        bus_id: "3635".into(),
        port_chain: vec![13, 1],
        busnum: None,
        device_address: 5,
        busid: "3635-13.1".into(),
        devid: crate::runtime::devid_from_busid("3635-13.1"),
        sysfs_path: None,
        location_id: None,
        windows_instance_id: Some(win_instance.clone()),
        windows_location_paths: vec!["PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(13)#USB(1)".into()],
        windows_driver: Some("USBSTOR".into()),
        summary: UsbDeviceSummary {
            vid: 0x0781,
            pid: 0x5581,
            manufacturer: Some("SanDisk".into()),
            product: Some("Ventoy USB".into()),
            serial: Some("4C53000123456789".into()),
            speed: UsbSpeed::Super,
            device_class: 0,
            device_subclass: 0,
            device_protocol: 0,
            interfaces: vec![UsbInterfaceSummary {
                interface_number: 0,
                class: 0x08,
                subclass: 0x06,
                protocol: 0x50,
                interface_name: Some("Mass Storage".into()),
            }],
            inferred_mode: InferredDeviceMode::MassStorage,
        },
    };

    let (_tx, rx) = tokio::sync::mpsc::channel(4);
    let topology = Arc::new(WinTopology {
        devices: std::sync::Mutex::new(vec![win_usb_disk]),
        hotplug_rx: std::sync::Mutex::new(Some(rx)),
    });
    let registry = Arc::new(DeviceRegistry::new());
    let resolver = Arc::new(CapturingWindowsVolumeResolver {
        volume_dir: vol_dir.clone(),
        seen_instance_ids: std::sync::Mutex::new(Vec::new()),
    });
    let vhci = Arc::new(NeverVhci(AtomicUsize::new(0)));

    host_daemon.set_storage_volume_resolver(Some(Arc::clone(&resolver) as _), Some(true));
    host_daemon.set_host_runtime(
        topology,
        Arc::clone(&registry),
        Arc::new(WindowsUsbStorFailingFactory),
    );
    client_daemon.set_vhci_adapter(Some(Arc::clone(&vhci) as _));
    client_daemon.set_auto_mount_storage(false);
    client_daemon.set_prefer_storage_nfs(false);

    let host_services = host_daemon
        .start_live_services(IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))))
        .await
        .expect("start host");
    let client_services = client_daemon
        .start_services(
            UsbIpDataHandler::new(Arc::new(DeviceRegistry::new())),
            IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
        )
        .await
        .expect("start client");

    let shared = match IpcClient::call(
        host_services.ipc.endpoint(),
        IpcRequest::Share {
            slot_id: "3635-13.1".into(),
            share_mode: ShareMode::PortSticky(PhysicalSlotId::new("3635", vec![13, 1])),
            policy: AccessPolicy::for_peers(["macbook"]),
        },
    )
    .await
    .expect("share")
    {
        IpcResponse::Shared { slot } => *slot,
        other => panic!("expected Shared, got {other:?}"),
    };
    assert_eq!(shared.preferred_fast_path, Some(FastPathKind::Storage));
    assert_eq!(shared.storage_volume_name.as_deref(), Some("Ventoy"));

    let attachment = match IpcClient::call(
        client_services.ipc.endpoint(),
        IpcRequest::Attach {
            peer_addr: "win-desktop".into(),
            slot_id: "3635-13.1".into(),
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
    assert_eq!(attachment.fast_path, Some(FastPathKind::Storage));
    assert_eq!(attachment.volume_name.as_deref(), Some("Ventoy"));
    assert_eq!(vhci.0.load(Ordering::SeqCst), 0);
    let addr = attachment.local_bridge_addr.expect("bridge addr");

    // Verify full read + write + delete over WebDAV and that `windows_instance_id` reached the resolver.
    let (st_get, body_get) = raw_http(
        addr,
        b"GET /iso-list.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st_get, 200);
    assert_eq!(body_get, b"windows-drive-ok");

    let (st_put, _) = raw_http(
        addr,
        b"PUT /from-mac.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 9\r\nConnection: close\r\n\r\nmac-write",
    )
    .await;
    assert_eq!(st_put, 201);
    assert_eq!(
        std::fs::read(vol_dir.join("from-mac.txt")).expect("read written"),
        b"mac-write"
    );

    let (st_del, _) = raw_http(
        addr,
        b"DELETE /from-mac.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st_del, 204);
    assert!(!vol_dir.join("from-mac.txt").exists());

    let seen = resolver.seen_instance_ids.lock().expect("lock").clone();
    assert_eq!(
        seen.len(),
        1,
        "expected host capture to cache StorageExportRoot so WebDAV connections skip re-resolving"
    );
    assert!(seen
        .iter()
        .all(|id| id.as_deref() == Some(win_instance.as_str())));

    client_services.shutdown().await;
    host_services.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn client_prunes_revoked_attachment_on_host_unshare_and_allows_reattach() {
    let dir = temp_test_dir("prune-unshare");
    let hub = MockMeshHub::new();

    let host_t = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("host-unshare"));
    let client_t =
        Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("client-unshare"));

    let host_cfg = TailCableConfig {
        hostname: "host-kali".into(),
        state_dir: dir.join("host"),
        ..TailCableConfig::default()
    };
    let client_cfg = TailCableConfig {
        hostname: "client-mac".into(),
        state_dir: dir.join("client"),
        ..TailCableConfig::default()
    };
    host_t
        .start(host_cfg.to_mesh_config())
        .await
        .expect("start host");
    client_t
        .start(client_cfg.to_mesh_config())
        .await
        .expect("start client");

    let host_daemon = TailCableDaemon::new(host_cfg, host_t).expect("host daemon");
    let client_daemon = TailCableDaemon::new(client_cfg, client_t).expect("client daemon");

    let host_services = host_daemon
        .start_services(
            EchoDataHandler::new(),
            IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
        )
        .await
        .expect("start host services");
    let client_services = client_daemon
        .start_services(
            EchoDataHandler::new(),
            IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
        )
        .await
        .expect("start client services");

    let host_ep = host_services.ipc.endpoint().clone();
    let client_ep = client_services.ipc.endpoint().clone();

    // 1. Host shares slot and publishes device; Client attaches.
    assert!(matches!(
        IpcClient::call(
            &host_ep,
            IpcRequest::Share {
                slot_id: "2-3".into(),
                share_mode: ShareMode::PortSticky(PhysicalSlotId::new("2", vec![3])),
                policy: AccessPolicy::for_peers(["client-mac"]),
            },
        )
        .await
        .expect("share"),
        IpcResponse::Shared { .. }
    ));
    host_daemon.leases().on_device_arrived(PresentUsbDevice {
        bus_id: "2".into(),
        port_chain: vec![3],
        busid: "2-3".into(),
        summary: sample_adb_device(),
    });

    let attached = match IpcClient::call(
        &client_ep,
        IpcRequest::Attach {
            peer_addr: "host-kali".into(),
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
    let bridge_addr = attached.local_bridge_addr.expect("bridge addr");

    // Verify Client Status sees 1 active attachment.
    match IpcClient::call(&client_ep, IpcRequest::Status)
        .await
        .expect("status")
    {
        IpcResponse::Status { attachments, .. } => assert_eq!(attachments.len(), 1),
        other => panic!("expected Status, got {other:?}"),
    }

    // 2. Host unshares the slot -> pushes SlotRevoked -> Client automatically detaches & prunes!
    assert!(matches!(
        IpcClient::call(
            &host_ep,
            IpcRequest::Unshare {
                slot_id: "2-3".into(),
            },
        )
        .await
        .expect("unshare"),
        IpcResponse::Unshared { .. }
    ));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        match IpcClient::call(&client_ep, IpcRequest::Status)
            .await
            .expect("status poll")
        {
            IpcResponse::Status { attachments, .. } if attachments.is_empty() => break,
            IpcResponse::Status { attachments, .. } => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "zombie attachment remained after Host Unshare: {attachments:?}"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            other => panic!("expected Status, got {other:?}"),
        }
    }

    // Old local bridge listener must be shut down.
    assert!(
        TcpStream::connect(bridge_addr).await.is_err(),
        "bridge listener should be closed after SlotRevoked"
    );

    // 3. Host re-shares slot -> Client can cleanly re-attach (no stale "already active" error!).
    assert!(matches!(
        IpcClient::call(
            &host_ep,
            IpcRequest::Share {
                slot_id: "2-3".into(),
                share_mode: ShareMode::PortSticky(PhysicalSlotId::new("2", vec![3])),
                policy: AccessPolicy::for_peers(["client-mac"]),
            },
        )
        .await
        .expect("re-share"),
        IpcResponse::Shared { .. }
    ));
    let reattached = match IpcClient::call(
        &client_ep,
        IpcRequest::Attach {
            peer_addr: "host-kali".into(),
            slot_id: "2-3".into(),
            sticky: true,
            control_port: None,
        },
    )
    .await
    .expect("re-attach")
    {
        IpcResponse::Attached { attachment } => *attachment,
        other => panic!("expected Attached after unshare+reshare, got {other:?}"),
    };
    assert_eq!(reattached.attachment_id, "host-kali/2-3");

    // 4. IpcRequest::Shutdown drains & shuts down active attachments cleanly.
    assert!(matches!(
        IpcClient::call(&client_ep, IpcRequest::Shutdown)
            .await
            .expect("client shutdown"),
        IpcResponse::ShuttingDown
    ));
    match IpcClient::call(&client_ep, IpcRequest::Status)
        .await
        .expect("status post-shutdown")
    {
        IpcResponse::Status { attachments, .. } => assert!(attachments.is_empty()),
        other => panic!("expected Status, got {other:?}"),
    }

    client_services.shutdown().await;
    host_services.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn client_detaches_and_prunes_immediately_when_host_control_plane_drops() {
    let dir = temp_test_dir("prune-eof");
    let hub = MockMeshHub::new();

    let host_t = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("host-eof"));
    let client_t = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("client-eof"));

    // Deliberately use a long 15s heartbeat so only ControlClient EOF (not heartbeat failure)
    // can trigger prompt cleanup within < 1.5s!
    let host_cfg = TailCableConfig {
        hostname: "win-restart".into(),
        state_dir: dir.join("host"),
        lease_timeout_ms: 60_000,
        heartbeat_interval_ms: 15_000,
        ..TailCableConfig::default()
    };
    let client_cfg = TailCableConfig {
        hostname: "mac-client".into(),
        state_dir: dir.join("client"),
        lease_timeout_ms: 60_000,
        heartbeat_interval_ms: 15_000,
        ..TailCableConfig::default()
    };
    host_t
        .start(host_cfg.to_mesh_config())
        .await
        .expect("start host");
    client_t
        .start(client_cfg.to_mesh_config())
        .await
        .expect("start client");

    let host_daemon = TailCableDaemon::new(host_cfg, host_t).expect("host daemon");
    let client_daemon = TailCableDaemon::new(client_cfg, client_t).expect("client daemon");

    let host_services = host_daemon
        .start_services(
            EchoDataHandler::new(),
            IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
        )
        .await
        .expect("start host services");
    let client_services = client_daemon
        .start_services(
            EchoDataHandler::new(),
            IpcEndpoint::Tcp(SocketAddr::from(([127, 0, 0, 1], 0))),
        )
        .await
        .expect("start client services");

    let host_ep = host_services.ipc.endpoint().clone();
    let client_ep = client_services.ipc.endpoint().clone();

    assert!(matches!(
        IpcClient::call(
            &host_ep,
            IpcRequest::Share {
                slot_id: "3635-13.1".into(),
                share_mode: ShareMode::PortSticky(PhysicalSlotId::new("3635", vec![13, 1])),
                policy: AccessPolicy::for_peers(["mac-client"]),
            },
        )
        .await
        .expect("share"),
        IpcResponse::Shared { .. }
    ));
    host_daemon.leases().on_device_arrived(PresentUsbDevice {
        bus_id: "3635".into(),
        port_chain: vec![13, 1],
        busid: "3635-13.1".into(),
        summary: sample_adb_device(),
    });

    let attached = match IpcClient::call(
        &client_ep,
        IpcRequest::Attach {
            peer_addr: "win-restart".into(),
            slot_id: "3635-13.1".into(),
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
    let bridge_addr = attached.local_bridge_addr.expect("bridge addr");

    // Simulate Host A stopping/restarting WITHOUT sending SlotRevoked (drops Control Plane TCP).
    let started = tokio::time::Instant::now();
    host_services.shutdown().await;

    // Wait for supervisor task to exit on ControlClient::closed_signal(), strictly < 1.5s
    // (10x faster than the 15s heartbeat interval!).
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
    loop {
        match IpcClient::call(&client_ep, IpcRequest::Status)
            .await
            .expect("status")
        {
            IpcResponse::Status { attachments, .. } if attachments.is_empty() => break,
            IpcResponse::Status { attachments, .. } => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "attachment did not detach promptly on Control Plane EOF: {attachments:?}"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            other => panic!("expected Status, got {other:?}"),
        }
    }
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "Control Plane EOF cleanup took too long: {:?}",
        started.elapsed()
    );
    assert!(
        TcpStream::connect(bridge_addr).await.is_err(),
        "bridge listener should be closed promptly after Control Plane EOF"
    );

    client_services.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn control_client_call_returns_closed_immediately_after_read_task_eof_with_zero_receivers() {
    use tailcable_proto::DEFAULT_CONTROL_PORT;

    let dir = temp_test_dir("cc-eof");
    let hub = MockMeshHub::new();
    let host_t = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("eof-host"));
    let client_t = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("eof-client"));

    host_t
        .start(MeshConfig {
            hostname: "eof-host".into(),
            state_dir: dir.join("host"),
            auth_key: None,
            control_url: None,
            ephemeral: true,
        })
        .await
        .expect("start host");
    client_t
        .start(MeshConfig {
            hostname: "eof-client".into(),
            state_dir: dir.join("client"),
            auth_key: None,
            control_url: None,
            ephemeral: true,
        })
        .await
        .expect("start client");

    let leases = Arc::new(PortStickyLeaseManager::new(LeaseManagerConfig::default()));
    let server = ControlServer::start(
        Arc::clone(&host_t) as _,
        leases,
        DEFAULT_CONTROL_PORT,
        ControlServerConfig::default(),
    )
    .await
    .expect("start control server");

    // Deliberately do NOT call `closed_signal()` yet so `closed_tx.receiver_count() == 0`!
    let client = ControlClient::connect(client_t.as_ref(), "eof-host", DEFAULT_CONTROL_PORT)
        .await
        .expect("connect control client");
    assert!(!client.is_closed());
    assert!(client.list_shared_slots().await.expect("list").is_empty());

    // Shut down server -> triggers `read_task` EOF while `receiver_count() == 0`.
    server.shutdown().await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !client.is_closed() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "ControlClient::is_closed() did not flip to true when receiver_count == 0"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Late subscriber MUST immediately observe `true`.
    let late_rx = client.closed_signal();
    assert!(*late_rx.borrow());

    // Post-EOF RPC MUST fail immediately with `ControlClosed` (never hang in pending map!).
    let rpc_res = tokio::time::timeout(Duration::from_millis(500), client.list_shared_slots())
        .await
        .expect("post-EOF RPC must not hang");
    assert!(
        matches!(rpc_res, Err(DaemonError::ControlClosed)),
        "expected DaemonError::ControlClosed, got {rpc_res:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn storage_export_cache_serves_parallel_webdav_in_one_resolve_evicts_on_disconnect_and_coalesces_misses(
) {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tailcable_sys::{EnumeratedUsbDevice, HotplugEvent, StorageExportRoot, TopologyProvider};
    use tailcable_usbip::{DeviceRegistry, UsbDeviceBackend};

    use crate::runtime::{
        HostDeviceBackendFactory, HostHotplugBridge, NusbAdbTransportFactory,
        StorageVolumeResolver, UsbIpDataHandler,
    };

    struct StaticTopology(Vec<EnumeratedUsbDevice>);
    impl TopologyProvider for StaticTopology {
        fn list_devices(&self) -> tailcable_sys::Result<Vec<EnumeratedUsbDevice>> {
            Ok(self.0.clone())
        }
        fn resolve_physical_slot(&self, dev: &EnumeratedUsbDevice) -> PhysicalSlotId {
            PhysicalSlotId::new(dev.bus_id.clone(), dev.port_chain.clone())
        }
        fn watch_hotplug(
            &self,
        ) -> tailcable_sys::Result<tokio::sync::mpsc::Receiver<HotplugEvent>> {
            let (_tx, rx) = tokio::sync::mpsc::channel(4);
            Ok(rx)
        }
    }

    struct FailingFactory;
    #[async_trait]
    impl HostDeviceBackendFactory for FailingFactory {
        async fn open_device(
            &self,
            _dev: &EnumeratedUsbDevice,
        ) -> Result<Arc<dyn UsbDeviceBackend>> {
            Err(DaemonError::UsbIp("USBSTOR raw open unavailable".into()))
        }
    }

    struct CountingResolver {
        vol_dir: std::path::PathBuf,
        calls: AtomicUsize,
        delay: Duration,
    }
    #[async_trait]
    impl StorageVolumeResolver for CountingResolver {
        async fn resolve_volumes(&self, _dev: &EnumeratedUsbDevice) -> Result<StorageExportRoot> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            Ok(StorageExportRoot::SingleVolume {
                name: "Drive E".into(),
                path: self.vol_dir.clone(),
            })
        }
    }

    async fn run_webdav_request(
        handler: Arc<UsbIpDataHandler>,
        busid: String,
        req: &'static [u8],
    ) -> String {
        let (client_end, server_end) = tokio::io::duplex(16 * 1024);
        let ctx = DataSessionContext {
            peer: PeerIdentity {
                node_id: "peer-mac".into(),
                hostname: "MacBook-Air".into(),
                user_login: "user@example.com".into(),
                tags: Vec::new(),
                tailnet_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            },
            lease_id: "lease-1".into(),
            slot_id: busid.clone(),
            busid,
            fast_path: Some(FastPathKind::Storage),
        };
        let serve_task = tokio::spawn(async move {
            handler
                .handle_session(Box::new(server_end), ctx)
                .await
                .expect("serve webdav");
        });

        let mut s = client_end;
        s.write_all(req).await.expect("write req");
        s.flush().await.expect("flush req");
        let mut resp = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), s.read_to_end(&mut resp))
            .await
            .expect("read timeout")
            .expect("read resp");
        drop(s);
        serve_task.await.expect("join serve");
        String::from_utf8_lossy(&resp).into_owned()
    }

    let dir = temp_test_dir("storage-cache");
    let vol_dir = dir.join("drive_e");
    std::fs::create_dir_all(&vol_dir).expect("mkdir vol");
    std::fs::write(vol_dir.join("cyh.pptx"), b"slides").expect("write pptx");

    let dev = EnumeratedUsbDevice {
        device_id: "win-sandisk".into(),
        bus_id: "3635".into(),
        port_chain: vec![13, 1],
        busnum: None,
        device_address: 4,
        busid: "3635-13.1".into(),
        devid: crate::runtime::devid_from_busid("3635-13.1"),
        sysfs_path: None,
        location_id: None,
        windows_instance_id: Some("USB\\VID_0781&PID_5591\\SANDISK".into()),
        windows_location_paths: Vec::new(),
        windows_driver: Some("USBSTOR".into()),
        summary: UsbDeviceSummary {
            vid: 0x0781,
            pid: 0x5591,
            manufacturer: Some("SanDisk".into()),
            product: Some("SanDisk 3.2Gen1".into()),
            serial: Some("0501c6076527645277".into()),
            speed: UsbSpeed::Super,
            device_class: 0,
            device_subclass: 0,
            device_protocol: 0,
            interfaces: vec![UsbInterfaceSummary {
                interface_number: 0,
                class: 0x08,
                subclass: 0x06,
                protocol: 0x50,
                interface_name: Some("Mass Storage".into()),
            }],
            inferred_mode: InferredDeviceMode::MassStorage,
        },
    };

    let leases = Arc::new(PortStickyLeaseManager::new(LeaseManagerConfig::default()));
    let registry = Arc::new(DeviceRegistry::new());
    let resolver = Arc::new(CountingResolver {
        vol_dir: vol_dir.clone(),
        calls: AtomicUsize::new(0),
        delay: Duration::from_millis(60),
    });

    let bridge = HostHotplugBridge::with_storage_fastpath(
        Arc::new(StaticTopology(vec![dev.clone()])),
        Arc::clone(&leases),
        Arc::clone(&registry),
        Arc::new(FailingFactory),
        Arc::new(std::sync::Mutex::new(HashMap::new())),
        Arc::clone(&resolver) as _,
        true,
    );
    let handler = UsbIpDataHandler::with_storage_cache(
        Arc::clone(&registry),
        NusbAdbTransportFactory::new(),
        bridge.enumerated_devices(),
        bridge.storage_exports(),
        Arc::clone(&resolver) as _,
    );

    leases.share_slot(
        "3635-13.1",
        ShareMode::PortSticky(PhysicalSlotId::new("3635", vec![13, 1])),
        AccessPolicy::allow_all_tailnet(),
        None,
    );

    // 1. Host capture resolves ONCE and populates `storage_exports`.
    bridge
        .sync_slot_device("3635-13.1")
        .await
        .expect("sync")
        .expect("present");
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 1);

    // 2. Five concurrent/sequential WebDAV OPTIONS + PROPFIND connections MUST hit the cache
    //    (0 extra `resolve_volumes` calls; total count stays strictly == 1!).
    let futs: Vec<_> = (0..5)
        .map(|i| {
            let req: &'static [u8] = if i % 2 == 0 {
                b"OPTIONS / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            } else {
                b"PROPFIND / HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\nConnection: close\r\n\r\n"
            };
            run_webdav_request(Arc::clone(&handler), "3635-13.1".into(), req)
        })
        .collect();
    let responses = futures_util::future::join_all(futs).await;
    for (idx, resp) in responses.iter().enumerate() {
        if idx % 2 == 0 {
            assert!(resp.starts_with("HTTP/1.1 200 OK"), "resp={resp}");
        } else {
            assert!(resp.starts_with("HTTP/1.1 207 Multi-Status"), "resp={resp}");
            assert!(resp.contains("cyh.pptx"), "resp={resp}");
        }
    }
    assert_eq!(
        resolver.calls.load(Ordering::SeqCst),
        1,
        "cached StorageExportRoot must serve all 5 WebDAV connections with 0 extra resolves"
    );

    // 3. Unplug (`HotplugEvent::Disconnected`) evicts the cached export cleanly.
    bridge
        .handle_hotplug_event(HotplugEvent::Disconnected {
            device_id: dev.device_id.clone(),
            last_known: Some(dev.clone()),
        })
        .await;
    assert!(bridge
        .storage_exports()
        .lock()
        .expect("lock")
        .get("3635-13.1")
        .is_none());

    // Also verify `unregister_busid` evicts cache after re-capture.
    bridge
        .sync_slot_device("3635-13.1")
        .await
        .expect("re-sync")
        .expect("present");
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 2);
    assert!(bridge
        .storage_exports()
        .lock()
        .expect("lock")
        .contains_key("3635-13.1"));
    bridge.unregister_busid("3635-13.1");
    assert!(bridge.storage_exports().lock().expect("lock").is_empty());

    // 4. Cache-miss stampede coalescing: 4 concurrent WebDAV connections hitting an empty cache
    //    (e.g. direct `UsbIpDataHandler` usage) MUST coalesce into strictly 1 resolve call!
    let direct_enums = Arc::new(std::sync::Mutex::new(HashMap::from([(
        "3635-13.1".to_string(),
        dev,
    )])));
    let direct_resolver = Arc::new(CountingResolver {
        vol_dir: vol_dir.clone(),
        calls: AtomicUsize::new(0),
        delay: Duration::from_millis(80),
    });
    let direct_handler = UsbIpDataHandler::with_factories(
        Arc::new(DeviceRegistry::new()),
        NusbAdbTransportFactory::new(),
        direct_enums,
        Arc::clone(&direct_resolver) as _,
    );
    let stampede_futs: Vec<_> = (0..4)
        .map(|_| {
            run_webdav_request(
                Arc::clone(&direct_handler),
                "3635-13.1".into(),
                b"PROPFIND / HTTP/1.1\r\nHost: 127.0.0.1\r\nDepth: 1\r\nConnection: close\r\n\r\n",
            )
        })
        .collect();
    let stampede_resps = futures_util::future::join_all(stampede_futs).await;
    for resp in &stampede_resps {
        assert!(resp.starts_with("HTTP/1.1 207 Multi-Status"), "resp={resp}");
        assert!(resp.contains("cyh.pptx"), "resp={resp}");
    }
    assert_eq!(
        direct_resolver.calls.load(Ordering::SeqCst),
        1,
        "4 concurrent cache-miss WebDAV connections must coalesce into strictly 1 resolve"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn storage_nfs_fastpath_e2e_over_data_plane_serves_mount_read_write_and_evicts_handles() {
    use std::net::Ipv6Addr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tailcable_sys::{
        AttachedPortHandle, AttachedPortInfo, ClientVhciAdapter, EnumeratedUsbDevice, HotplugEvent,
        StorageExportRoot, TopologyProvider, VhciBackendKind,
    };
    use tailcable_usbip::{DeviceRegistry, UsbDeviceBackend};

    use crate::nfs::xdr::{
        create_mode, mount_proc, mount_stat, nfs_proc, nfs_stat, read_rpc_record, stable_how,
        write_rpc_record_unflushed, XdrReader, XdrWriter, ACCEPT_SUCCESS, AUTH_NONE, AUTH_UNIX,
        MOUNT_V3, MSG_TYPE_CALL, MSG_TYPE_REPLY, NFS_V3, PROG_MOUNT, PROG_NFS,
        REPLY_STAT_MSG_ACCEPTED, RPC_VERSION,
    };
    use crate::runtime::{HostDeviceBackendFactory, StorageVolumeResolver, UsbIpDataHandler};

    struct MockNfsTopology {
        devices: std::sync::Mutex<Vec<EnumeratedUsbDevice>>,
        hotplug_rx: std::sync::Mutex<Option<tokio::sync::mpsc::Receiver<HotplugEvent>>>,
    }
    impl TopologyProvider for MockNfsTopology {
        fn list_devices(&self) -> tailcable_sys::Result<Vec<EnumeratedUsbDevice>> {
            Ok(self.devices.lock().expect("lock").clone())
        }
        fn resolve_physical_slot(&self, dev: &EnumeratedUsbDevice) -> PhysicalSlotId {
            PhysicalSlotId::new(dev.bus_id.clone(), dev.port_chain.clone())
        }
        fn watch_hotplug(
            &self,
        ) -> tailcable_sys::Result<tokio::sync::mpsc::Receiver<HotplugEvent>> {
            self.hotplug_rx
                .lock()
                .expect("lock")
                .take()
                .ok_or_else(|| tailcable_sys::SysError::Usb("hotplug rx already taken".into()))
        }
    }

    struct FailingRawFactory;
    #[async_trait]
    impl HostDeviceBackendFactory for FailingRawFactory {
        async fn open_device(
            &self,
            _dev: &EnumeratedUsbDevice,
        ) -> Result<Arc<dyn UsbDeviceBackend>> {
            Err(DaemonError::UsbIp("USBSTOR owns mass storage".into()))
        }
    }

    struct CountingVolumeResolver {
        vol_dir: std::path::PathBuf,
        calls: AtomicUsize,
    }
    #[async_trait]
    impl StorageVolumeResolver for CountingVolumeResolver {
        async fn resolve_volumes(&self, _dev: &EnumeratedUsbDevice) -> Result<StorageExportRoot> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(StorageExportRoot::SingleVolume {
                name: "Drive E".into(),
                path: self.vol_dir.clone(),
            })
        }
    }

    struct NeverVhci(AtomicUsize);
    #[async_trait]
    impl ClientVhciAdapter for NeverVhci {
        async fn attach(
            &self,
            local_addr: SocketAddr,
            busid: &str,
            devid: u32,
            speed: UsbSpeed,
        ) -> tailcable_sys::Result<AttachedPortHandle> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(AttachedPortHandle {
                rhport: 0,
                busid: busid.to_string(),
                devid,
                speed,
                backend: VhciBackendKind::LinuxVhciHcd,
                local_addr,
            })
        }
        async fn detach(&self, _handle: &AttachedPortHandle) -> tailcable_sys::Result<()> {
            Ok(())
        }
        async fn list_attached(&self) -> tailcable_sys::Result<Vec<AttachedPortInfo>> {
            Ok(Vec::new())
        }
    }

    async fn rpc_call(
        stream: &mut TcpStream,
        xid: u32,
        prog: u32,
        vers: u32,
        proc_num: u32,
        args: &[u8],
    ) -> Vec<u8> {
        let mut req = XdrWriter::with_capacity(64 + args.len());
        req.write_u32(xid);
        req.write_u32(MSG_TYPE_CALL);
        req.write_u32(RPC_VERSION);
        req.write_u32(prog);
        req.write_u32(vers);
        req.write_u32(proc_num);
        // AUTH_UNIX (uid=501, gid=20)
        let mut auth = XdrWriter::new();
        auth.write_u32(0); // stamp
        auth.write_string("macbook");
        auth.write_u32(501);
        auth.write_u32(20);
        auth.write_u32(0); // gids len
        req.write_u32(AUTH_UNIX);
        req.write_opaque(&auth.into_vec());
        // AUTH_NONE verifier
        req.write_u32(AUTH_NONE);
        req.write_opaque(&[]);
        req.write_raw(args);

        write_rpc_record_unflushed(stream, &req.into_vec())
            .await
            .expect("write rpc record");
        stream.flush().await.expect("flush rpc record");

        let reply = tokio::time::timeout(Duration::from_secs(3), read_rpc_record(stream))
            .await
            .expect("rpc reply timeout")
            .expect("rpc reply io")
            .expect("rpc reply frame");

        let mut r = XdrReader::new(&reply);
        assert_eq!(r.read_u32().unwrap(), xid);
        assert_eq!(r.read_u32().unwrap(), MSG_TYPE_REPLY);
        assert_eq!(r.read_u32().unwrap(), REPLY_STAT_MSG_ACCEPTED);
        let _verf_flavor = r.read_u32().unwrap();
        let _verf_body = r.read_opaque(400).unwrap();
        assert_eq!(r.read_u32().unwrap(), ACCEPT_SUCCESS);
        reply[reply.len() - r.remaining()..].to_vec()
    }

    fn skip_fattr3(r: &mut XdrReader<'_>) {
        let _ = r.read_u32().unwrap(); // type
        let _ = r.read_u32().unwrap(); // mode
        let _ = r.read_u32().unwrap(); // nlink
        let _ = r.read_u32().unwrap(); // uid
        let _ = r.read_u32().unwrap(); // gid
        let _ = r.read_u64().unwrap(); // size
        let _ = r.read_u64().unwrap(); // used
        let _ = r.read_u32().unwrap(); // specdata1
        let _ = r.read_u32().unwrap(); // specdata2
        let _ = r.read_u64().unwrap(); // fsid
        let _ = r.read_u64().unwrap(); // fileid
        let _ = r.read_nfstime3().unwrap(); // atime
        let _ = r.read_nfstime3().unwrap(); // mtime
        let _ = r.read_nfstime3().unwrap(); // ctime
    }

    fn skip_post_op_attr(r: &mut XdrReader<'_>) {
        if r.read_bool().unwrap() {
            skip_fattr3(r);
        }
    }

    fn skip_wcc_data(r: &mut XdrReader<'_>) {
        if r.read_bool().unwrap() {
            let _ = r.read_u64().unwrap();
            let _ = r.read_nfstime3().unwrap();
            let _ = r.read_nfstime3().unwrap();
        }
        skip_post_op_attr(r);
    }

    fn write_empty_sattr3(w: &mut XdrWriter) {
        w.write_bool(false); // mode
        w.write_bool(false); // uid
        w.write_bool(false); // gid
        w.write_bool(false); // size
        w.write_u32(0); // atime DONT_CHANGE
        w.write_u32(0); // mtime DONT_CHANGE
    }

    let dir = temp_test_dir("storage-nfs-e2e");
    let vol_dir = dir.join("drive_e");
    std::fs::create_dir_all(&vol_dir).expect("mkdir drive_e");
    std::fs::write(vol_dir.join("seed.txt"), b"hello-nfsv3-usb").expect("write seed");
    std::fs::write(vol_dir.join("中文报告.txt"), b"utf8-ok").expect("write utf8");

    let hub = MockMeshHub::new();
    let host_t = Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("win-nfs-host"));
    let client_t =
        Arc::new(LocalMockTransport::new(Arc::clone(&hub)).with_node_id("mac-nfs-client"));

    let host_cfg = TailCableConfig {
        hostname: "win-nfs-host".into(),
        state_dir: dir.join("host"),
        ..TailCableConfig::default()
    };
    let client_cfg = TailCableConfig {
        hostname: "mac-nfs-client".into(),
        state_dir: dir.join("client"),
        ..TailCableConfig::default()
    };
    host_t
        .start(host_cfg.to_mesh_config())
        .await
        .expect("start host");
    client_t
        .start(client_cfg.to_mesh_config())
        .await
        .expect("start client");

    let host_daemon = TailCableDaemon::new(host_cfg, host_t).expect("host daemon");
    let client_daemon = TailCableDaemon::new(client_cfg, client_t).expect("client daemon");

    let usb_dev = EnumeratedUsbDevice {
        device_id: "win-nfs-disk".into(),
        bus_id: "3635".into(),
        port_chain: vec![13, 1],
        busnum: None,
        device_address: 6,
        busid: "3635-13.1".into(),
        devid: crate::runtime::devid_from_busid("3635-13.1"),
        sysfs_path: None,
        location_id: None,
        windows_instance_id: Some("USB\\VID_0781&PID_5591\\NFS01".into()),
        windows_location_paths: Vec::new(),
        windows_driver: Some("USBSTOR".into()),
        summary: UsbDeviceSummary {
            vid: 0x0781,
            pid: 0x5591,
            manufacturer: Some("SanDisk".into()),
            product: Some("SanDisk Extreme".into()),
            serial: Some("NFS01".into()),
            speed: UsbSpeed::Super,
            device_class: 0,
            device_subclass: 0,
            device_protocol: 0,
            interfaces: vec![UsbInterfaceSummary {
                interface_number: 0,
                class: 0x08,
                subclass: 0x06,
                protocol: 0x50,
                interface_name: Some("Mass Storage".into()),
            }],
            inferred_mode: InferredDeviceMode::MassStorage,
        },
    };

    let (_hp_tx, hp_rx) = tokio::sync::mpsc::channel(8);
    let topology = Arc::new(MockNfsTopology {
        devices: std::sync::Mutex::new(vec![usb_dev.clone()]),
        hotplug_rx: std::sync::Mutex::new(Some(hp_rx)),
    });
    let registry = Arc::new(DeviceRegistry::new());
    let resolver = Arc::new(CountingVolumeResolver {
        vol_dir: vol_dir.clone(),
        calls: AtomicUsize::new(0),
    });
    let vhci = Arc::new(NeverVhci(AtomicUsize::new(0)));

    host_daemon.set_storage_volume_resolver(Some(Arc::clone(&resolver) as _), Some(true));
    host_daemon.set_host_runtime(topology, Arc::clone(&registry), Arc::new(FailingRawFactory));

    client_daemon.set_vhci_adapter(Some(Arc::clone(&vhci) as _));
    client_daemon.set_auto_mount_storage(false);
    client_daemon.set_prefer_storage_nfs(true);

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

    // 1. Host shares Mass Storage slot even though raw USB open fails under USBSTOR.
    let shared_slot = match IpcClient::call(
        host_services.ipc.endpoint(),
        IpcRequest::Share {
            slot_id: "3635-13.1".into(),
            share_mode: ShareMode::PortSticky(PhysicalSlotId::new("3635", vec![13, 1])),
            policy: AccessPolicy::for_peers(["mac-nfs-client"]),
        },
    )
    .await
    .expect("share")
    {
        IpcResponse::Shared { slot } => *slot,
        other => panic!("expected Shared, got {other:?}"),
    };
    assert_eq!(shared_slot.preferred_fast_path, Some(FastPathKind::Storage));
    assert_eq!(shared_slot.storage_volume_name.as_deref(), Some("Drive E"));

    // 2. Client attaches with StorageNfs enabled -> zero VHCI calls, nfs:// endpoint URL!
    let attachment = match IpcClient::call(
        client_services.ipc.endpoint(),
        IpcRequest::Attach {
            peer_addr: "win-nfs-host".into(),
            slot_id: "3635-13.1".into(),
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
    assert_eq!(attachment.fast_path, Some(FastPathKind::StorageNfs));
    assert_eq!(attachment.volume_name.as_deref(), Some("Drive E"));
    assert_eq!(vhci.0.load(Ordering::SeqCst), 0);
    let bridge_addr = attachment.local_bridge_addr.expect("bridge addr");
    let endpoint_url = attachment.webdav_url.as_deref().expect("nfs endpoint url");
    assert!(
        endpoint_url.starts_with("nfs://")
            && endpoint_url.ends_with(&format!(":{}/Drive_E", bridge_addr.port())),
        "unexpected nfs endpoint url: {endpoint_url}"
    );

    // 3. Connection 1 (IPv4 loopback): MOUNTv3 MNT returns 16-byte root file handle.
    let root_fh = {
        let mut mnt_conn = TcpStream::connect(bridge_addr)
            .await
            .expect("connect v4 bridge for MOUNTv3");
        let mut mnt_args = XdrWriter::new();
        mnt_args.write_string("/Drive_E");
        let rep = rpc_call(
            &mut mnt_conn,
            1,
            PROG_MOUNT,
            MOUNT_V3,
            mount_proc::MNT,
            &mnt_args.into_vec(),
        )
        .await;
        let mut r = XdrReader::new(&rep);
        assert_eq!(r.read_u32().unwrap(), mount_stat::MNT3_OK);
        let fh = r.read_opaque(64).unwrap();
        assert_eq!(fh.len(), 16);
        fh
    };

    // 4. Connection 2 (SEPARATE TCP stream — uses IPv6 `[::1]:port` when available to also verify
    //    dual-stack `TailCable.localhost` binding, and proves shared `Arc<NfsExportState>` across
    //    MOUNTv3 and NFSv3 connections!).
    let mut nfs_conn =
        match TcpStream::connect(SocketAddr::from((Ipv6Addr::LOCALHOST, bridge_addr.port()))).await
        {
            Ok(s) => s,
            Err(_) => TcpStream::connect(bridge_addr)
                .await
                .expect("connect v4 bridge for NFSv3"),
        };

    // 4a. FSSTAT
    let mut fsstat_args = XdrWriter::new();
    fsstat_args.write_opaque(&root_fh);
    let fsstat_rep = rpc_call(
        &mut nfs_conn,
        2,
        PROG_NFS,
        NFS_V3,
        nfs_proc::FSSTAT,
        &fsstat_args.into_vec(),
    )
    .await;
    {
        let mut r = XdrReader::new(&fsstat_rep);
        assert_eq!(r.read_u32().unwrap(), nfs_stat::NFS3_OK);
        skip_post_op_attr(&mut r);
        let tbytes = r.read_u64().unwrap();
        assert!(tbytes > 0, "expected positive FSSTAT tbytes");
    }

    // 4b. READDIRPLUS sees both ASCII and UTF-8 filenames on the shared drive.
    let mut rdp_args = XdrWriter::new();
    rdp_args.write_opaque(&root_fh);
    rdp_args.write_u64(0);
    rdp_args.write_fixed_opaque(&[0u8; 8]);
    rdp_args.write_u32(4096);
    rdp_args.write_u32(16384);
    let rdp_rep = rpc_call(
        &mut nfs_conn,
        3,
        PROG_NFS,
        NFS_V3,
        nfs_proc::READDIRPLUS,
        &rdp_args.into_vec(),
    )
    .await;
    {
        let mut r = XdrReader::new(&rdp_rep);
        assert_eq!(r.read_u32().unwrap(), nfs_stat::NFS3_OK);
        skip_post_op_attr(&mut r);
        let _verf = r.read_fixed_opaque::<8>().unwrap();
        let mut names = Vec::new();
        while r.read_bool().unwrap() {
            let _fileid = r.read_u64().unwrap();
            names.push(r.read_string(255).unwrap());
            let _cookie = r.read_u64().unwrap();
            skip_post_op_attr(&mut r);
            if r.read_bool().unwrap() {
                let _fh = r.read_opaque(64).unwrap();
            }
        }
        assert!(names.contains(&"seed.txt".to_string()), "names={names:?}");
        assert!(
            names.contains(&"中文报告.txt".to_string()),
            "names={names:?}"
        );
    }

    // 4c. CREATE + out-of-order random-offset WRITE + COMMIT + READ.
    let mut cr_args = XdrWriter::new();
    cr_args.write_opaque(&root_fh);
    cr_args.write_string("seek_rw.bin");
    cr_args.write_u32(create_mode::GUARDED);
    write_empty_sattr3(&mut cr_args);
    let cr_rep = rpc_call(
        &mut nfs_conn,
        4,
        PROG_NFS,
        NFS_V3,
        nfs_proc::CREATE,
        &cr_args.into_vec(),
    )
    .await;
    let file_fh = {
        let mut r = XdrReader::new(&cr_rep);
        assert_eq!(r.read_u32().unwrap(), nfs_stat::NFS3_OK);
        assert!(r.read_bool().unwrap());
        r.read_opaque(64).unwrap()
    };

    for (xid, offset, chunk) in [
        (5u32, 8u64, b"TAILCABLE".as_slice()),
        (6u32, 0u64, b"01234567".as_slice()),
    ] {
        let mut wr = XdrWriter::new();
        wr.write_opaque(&file_fh);
        wr.write_u64(offset);
        wr.write_u32(chunk.len() as u32);
        wr.write_u32(stable_how::UNSTABLE);
        wr.write_opaque(chunk);
        let rep = rpc_call(
            &mut nfs_conn,
            xid,
            PROG_NFS,
            NFS_V3,
            nfs_proc::WRITE,
            &wr.into_vec(),
        )
        .await;
        let mut r = XdrReader::new(&rep);
        assert_eq!(r.read_u32().unwrap(), nfs_stat::NFS3_OK);
        skip_wcc_data(&mut r);
        assert_eq!(r.read_u32().unwrap(), chunk.len() as u32);
    }

    let mut cm_args = XdrWriter::new();
    cm_args.write_opaque(&file_fh);
    cm_args.write_u64(0);
    cm_args.write_u32(0);
    let cm_rep = rpc_call(
        &mut nfs_conn,
        7,
        PROG_NFS,
        NFS_V3,
        nfs_proc::COMMIT,
        &cm_args.into_vec(),
    )
    .await;
    assert_eq!(
        XdrReader::new(&cm_rep).read_u32().unwrap(),
        nfs_stat::NFS3_OK
    );

    let mut rd_args = XdrWriter::new();
    rd_args.write_opaque(&file_fh);
    rd_args.write_u64(4);
    rd_args.write_u32(13);
    let rd_rep = rpc_call(
        &mut nfs_conn,
        8,
        PROG_NFS,
        NFS_V3,
        nfs_proc::READ,
        &rd_args.into_vec(),
    )
    .await;
    {
        let mut r = XdrReader::new(&rd_rep);
        assert_eq!(r.read_u32().unwrap(), nfs_stat::NFS3_OK);
        skip_post_op_attr(&mut r);
        assert_eq!(r.read_u32().unwrap(), 13);
        assert!(r.read_bool().unwrap()); // eof
        assert_eq!(r.read_opaque(1024).unwrap(), b"4567TAILCABLE");
    }
    assert_eq!(
        std::fs::read(vol_dir.join("seek_rw.bin")).expect("read physical seek_rw.bin"),
        b"01234567TAILCABLE"
    );

    // 4d. Virtualized macOS junk (`.DS_Store` & `._seed.txt`) succeeds over NFSv3 without
    //     creating physical files on the USB drive!
    for (idx, junk_name) in [".DS_Store", "._seed.txt"].into_iter().enumerate() {
        let mut jcr = XdrWriter::new();
        jcr.write_opaque(&root_fh);
        jcr.write_string(junk_name);
        jcr.write_u32(create_mode::UNCHECKED);
        write_empty_sattr3(&mut jcr);
        let jrep = rpc_call(
            &mut nfs_conn,
            20 + idx as u32,
            PROG_NFS,
            NFS_V3,
            nfs_proc::CREATE,
            &jcr.into_vec(),
        )
        .await;
        assert_eq!(XdrReader::new(&jrep).read_u32().unwrap(), nfs_stat::NFS3_OK);
        assert!(
            !vol_dir.join(junk_name).exists(),
            "virtualized macOS junk {junk_name} must not pollute physical USB drive"
        );
    }

    // Both MOUNTv3 + NFSv3 connections hit the cached StorageExportRoot (1 total resolve!).
    assert_eq!(
        resolver.calls.load(Ordering::SeqCst),
        1,
        "MOUNTv3 + NFSv3 streams must reuse cached StorageExportRoot"
    );

    // 5. Verify shared NfsExportState is cached on HostHotplugBridge and cleanly evicted on
    //    USB hotplug Disconnected (releasing cached OS file handles for Windows!).
    let host_bridge = host_daemon.hotplug_bridge().expect("host hotplug bridge");
    assert!(
        host_bridge
            .nfs_exports()
            .lock()
            .expect("lock")
            .contains_key("3635-13.1"),
        "expected NfsExportState cached for active busid 3635-13.1"
    );

    drop(nfs_conn);

    host_bridge
        .handle_hotplug_event(HotplugEvent::Disconnected {
            device_id: usb_dev.device_id.clone(),
            last_known: Some(usb_dev.clone()),
        })
        .await;
    assert!(
        host_bridge
            .nfs_exports()
            .lock()
            .expect("lock")
            .get("3635-13.1")
            .is_none(),
        "HotplugEvent::Disconnected must evict NfsExportState and clear open handles"
    );
    assert!(
        host_bridge
            .storage_exports()
            .lock()
            .expect("lock")
            .get("3635-13.1")
            .is_none(),
        "HotplugEvent::Disconnected must evict cached StorageExportRoot"
    );

    // 6. Clean Detach shuts down the local bridge cleanly (both IPv4 & IPv6 listeners closed).
    assert!(matches!(
        IpcClient::call(
            client_services.ipc.endpoint(),
            IpcRequest::Detach {
                attachment_id: attachment.attachment_id,
            },
        )
        .await
        .expect("detach"),
        IpcResponse::Detached { .. }
    ));
    assert!(
        TcpStream::connect(bridge_addr).await.is_err(),
        "NFSv3 bridge IPv4 listener should be closed after Detach"
    );

    client_services.shutdown().await;
    host_services.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
