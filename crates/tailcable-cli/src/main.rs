//! Entrypoint for the `tailcable` single-binary CLI.

mod cli;
mod commands;
mod output;

use std::process::ExitCode;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use crate::cli::Cli;

#[tokio::main]
async fn main() -> ExitCode {
    let parsed = Cli::parse();

    let default_level = if parsed.verbose { "debug" } else { "warn" };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();

    match commands::execute(parsed).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::Arc;

    use async_trait::async_trait;
    use clap::Parser;
    use tailcable_daemon::{
        DataSessionContext, DataSessionHandler, IpcClient, IpcEndpoint, IpcRequest, IpcResponse,
        LanConfig, LocalAttachmentInfo, LocalUsbDeviceInfo, TailCableConfig, TailCableDaemon,
        TransportMode,
    };
    use tailcable_net::{
        LanTransport, LinkPath, LinkQuality, LocalMockTransport, MeshConfig, MeshNodeInfo,
        MeshTransport, MockMeshHub,
    };
    use tailcable_proto::{
        AccessPolicy, FastPathKind, InferredDeviceMode, PhysicalSlotId, PortAddress, ShareMode,
        SharedSlotInfo, SlotState, UsbDeviceSummary, UsbSpeed,
    };

    use crate::cli::{
        parse_port_spec, parse_remote_target, parse_vid_pid, resolve_ipc_endpoint, Cli, Commands,
        FastpathCommands, LanCommands, RemoteCommands, TransportModeArg, VmCommands, VmRuntimeArg,
    };
    use crate::commands::{
        apply_up_overrides, build_share_request, build_up_started_info, run_attach, run_detach,
        run_down, run_lan, run_list, run_peers, run_remote, run_share, run_status, run_unshare,
    };
    use crate::output::{
        format_attachment_lines, format_doctor_human, format_link_path, format_shared_slot_line,
        format_six_digit_code,
    };
    use tailcable_sys::{DoctorReport, DoctorRole, DoctorStatus};

    struct NoopDataHandler;

    #[async_trait]
    impl DataSessionHandler for NoopDataHandler {
        async fn handle_session(
            &self,
            _stream: Box<dyn tailcable_net::AsyncMeshStream>,
            _ctx: DataSessionContext,
        ) -> tailcable_daemon::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn parse_port_spec_supports_canonical_and_colon_formats() {
        let a = parse_port_spec("1-2.3").unwrap();
        assert_eq!(a.bus_id, "1");
        assert_eq!(a.port_chain, vec![2, 3]);

        let b = parse_port_spec("bus1:2.3").unwrap();
        assert_eq!(b.bus_id, "1");
        assert_eq!(b.port_chain, vec![2, 3]);

        let c = parse_port_spec("01:1.4.2").unwrap();
        assert_eq!(c.bus_id, "01");
        assert_eq!(c.port_chain, vec![1, 4, 2]);

        assert!(parse_port_spec("").is_err());
        assert!(parse_port_spec("bus1:").is_err());
        assert!(parse_port_spec("1-abc").is_err());
    }

    #[test]
    fn parse_vid_pid_and_remote_target() {
        assert_eq!(parse_vid_pid("18d1:4ee7").unwrap(), (0x18d1, 0x4ee7));
        assert_eq!(parse_vid_pid("0x0483:0xdf11").unwrap(), (0x0483, 0xdf11));
        assert!(parse_vid_pid("18d1").is_err());
        assert!(parse_vid_pid("zzzz:1234").is_err());

        assert_eq!(
            parse_remote_target("lab-host-a/1-2.3").unwrap(),
            ("lab-host-a".to_string(), "1-2.3".to_string())
        );
        assert!(parse_remote_target("lab-host-a").is_err());
        assert!(parse_remote_target("/1-2.3").is_err());
        assert!(parse_remote_target("lab-host-a/").is_err());
    }

    #[test]
    fn resolve_ipc_endpoint_rejects_non_loopback_tcp() {
        let cfg = TailCableConfig::default();
        assert!(resolve_ipc_endpoint(Some("0.0.0.0:32419"), &cfg).is_err());
        let ok = resolve_ipc_endpoint(Some("127.0.0.1:32419"), &cfg).unwrap();
        assert_eq!(
            ok,
            IpcEndpoint::Tcp("127.0.0.1:32419".parse::<SocketAddr>().unwrap())
        );
        #[cfg(not(unix))]
        assert!(resolve_ipc_endpoint(Some("/tmp/not-a-tcp-addr.sock"), &cfg).is_err());
    }

    #[test]
    fn up_started_info_json_reflects_needs_login_and_running_states() {
        let cfg = TailCableConfig::default();
        let endpoint = IpcEndpoint::Tcp("127.0.0.1:32419".parse::<SocketAddr>().unwrap());

        let pending = MeshNodeInfo {
            node_id: "node-1".to_string(),
            hostname: "lab-host-a".to_string(),
            tailnet_ips: Vec::new(),
            dns_name: None,
            auth_url: Some("https://login.tailscale.com/a/example".to_string()),
            online: false,
        };
        let pending_json: serde_json::Value =
            serde_json::to_value(build_up_started_info(&pending, &cfg, &endpoint)).unwrap();
        assert_eq!(pending_json["status"], "needs_login");
        assert_eq!(pending_json["online"], false);
        assert_eq!(
            pending_json["auth_url"],
            "https://login.tailscale.com/a/example"
        );

        let running = MeshNodeInfo {
            node_id: "node-1".to_string(),
            hostname: "lab-host-a".to_string(),
            tailnet_ips: vec!["100.64.0.10".parse().unwrap()],
            dns_name: Some("lab-host-a.tail.ts.net".to_string()),
            auth_url: None,
            online: true,
        };
        let running_json: serde_json::Value =
            serde_json::to_value(build_up_started_info(&running, &cfg, &endpoint)).unwrap();
        assert_eq!(running_json["status"], "running");
        assert_eq!(running_json["online"], true);
        assert!(running_json.get("auth_url").is_none());
    }

    #[test]
    fn doctor_human_and_json_output_separate_host_and_client_roles() {
        let reports = vec![
            DoctorReport {
                name: "macos.host.iokit_usb".to_string(),
                role: DoctorRole::HostShare,
                optional: false,
                status: DoctorStatus::Ok,
                summary: "IOKit USB access ready".to_string(),
                remediation: None,
            },
            DoctorReport {
                name: "macos.client.fastpath".to_string(),
                role: DoctorRole::ClientReceive,
                optional: false,
                status: DoctorStatus::Ok,
                summary: "Native zero-VM UART & ADB ready".to_string(),
                remediation: None,
            },
            DoctorReport {
                name: "macos.client.microvm_runtime".to_string(),
                role: DoctorRole::ClientReceive,
                optional: true,
                status: DoctorStatus::Warn,
                summary: "No Linux Micro-VM runtime detected".to_string(),
                remediation: Some("brew install vfkit".to_string()),
            },
        ];

        let rendered = format_doctor_human(&reports);
        let host_idx = rendered.find("Host Share (A -> B)").unwrap();
        let client_idx = rendered.find("Client Receive (B <- A)").unwrap();
        let iokit_idx = rendered.find("macos.host.iokit_usb").unwrap();
        let fastpath_idx = rendered.find("macos.client.fastpath").unwrap();
        let vm_idx = rendered
            .find("macos.client.microvm_runtime (optional)")
            .unwrap();

        assert!(host_idx < iokit_idx);
        assert!(iokit_idx < client_idx);
        assert!(client_idx < fastpath_idx);
        assert!(fastpath_idx < vm_idx);
        assert!(rendered.contains("Fix: brew install vfkit"));
        assert!(!rendered.contains("\nCommon\n"));

        let json_val = serde_json::to_value(&reports).unwrap();
        let arr = json_val.as_array().unwrap();
        assert_eq!(arr[0]["role"], "host_share");
        assert_eq!(arr[0]["optional"], false);
        assert_eq!(arr[1]["role"], "client_receive");
        assert_eq!(arr[1]["optional"], false);
        assert_eq!(arr[2]["role"], "client_receive");
        assert_eq!(arr[2]["optional"], true);
    }

    #[test]
    fn shared_slot_and_attachment_human_format_show_storage_and_adb_fastpath() {
        let slot = SharedSlotInfo {
            slot_id: "01-2".to_string(),
            share_mode: ShareMode::PortSticky(PhysicalSlotId::new("01", vec![2])),
            state: SlotState::Available,
            policy: AccessPolicy::default(),
            busid: Some("01-2".to_string()),
            current_device: Some(UsbDeviceSummary {
                vid: 0x346d,
                pid: 0x5678,
                manufacturer: Some("Generic".to_string()),
                product: Some("USB Disk 20".to_string()),
                serial: None,
                speed: UsbSpeed::Super,
                device_class: 0,
                device_subclass: 0,
                device_protocol: 0,
                interfaces: Vec::new(),
                inferred_mode: InferredDeviceMode::MassStorage,
            }),
            active_lease_holder: None,
            host_os: Some("macos".to_string()),
            preferred_fast_path: Some(FastPathKind::Storage),
            storage_volume_name: Some("Ventoy".to_string()),
        };
        let slot_line = format_shared_slot_line(&slot);
        assert!(slot_line.contains("[MassStorage]"));
        assert!(slot_line.contains("[Storage Fast-Path: Ventoy] [WebDAV]"));

        let mut nfs_slot = slot.clone();
        nfs_slot.preferred_fast_path = Some(FastPathKind::StorageNfs);
        nfs_slot.storage_volume_name = Some("Drive E".to_string());
        let nfs_slot_line = format_shared_slot_line(&nfs_slot);
        assert!(nfs_slot_line.contains("[Storage Fast-Path: Drive E] [NFSv3]"));

        let storage_att = LocalAttachmentInfo {
            attachment_id: "mac-host/01-2".to_string(),
            peer_addr: "mac-host".to_string(),
            slot_id: "01-2".to_string(),
            lease_id: "lease-1".to_string(),
            sticky: true,
            busid: Some("01-2".to_string()),
            local_bridge_addr: Some("127.0.0.1:18555".parse().unwrap()),
            state: SlotState::Attached,
            link_warning: None,
            fast_path: Some(FastPathKind::Storage),
            mount_path: Some("/Users/dev/TailCable/Drives/Ventoy".to_string()),
            volume_name: Some("Ventoy".to_string()),
            webdav_url: Some("http://TailCable.localhost:18555/".to_string()),
        };
        let storage_out = format_attachment_lines(&storage_att);
        assert!(storage_out.contains("fast_path=storage"));
        assert!(
            storage_out.contains("Mounted   : /Users/dev/TailCable/Drives/Ventoy (Ventoy, WebDAV)")
        );
        assert!(storage_out.contains("WebDAV    : http://TailCable.localhost:18555/"));

        let nfs_att = LocalAttachmentInfo {
            attachment_id: "win-host/3635-13.1".to_string(),
            peer_addr: "win-host".to_string(),
            slot_id: "3635-13.1".to_string(),
            lease_id: "lease-nfs".to_string(),
            sticky: true,
            busid: Some("3635-13.1".to_string()),
            local_bridge_addr: Some("127.0.0.1:18555".parse().unwrap()),
            state: SlotState::Attached,
            link_warning: None,
            fast_path: Some(FastPathKind::StorageNfs),
            mount_path: Some("/Users/dev/TailCable/Drives/Drive E".to_string()),
            volume_name: Some("Drive E".to_string()),
            webdav_url: Some("nfs://TailCable.localhost:18555/Drive_E".to_string()),
        };
        let nfs_out = format_attachment_lines(&nfs_att);
        assert!(nfs_out.contains("fast_path=storage_nfs"));
        assert!(
            nfs_out.contains("Mounted   : /Users/dev/TailCable/Drives/Drive E (Drive E, NFSv3)")
        );
        assert!(nfs_out.contains("NFSv3     : nfs://TailCable.localhost:18555/Drive_E"));

        let adb_att = LocalAttachmentInfo {
            attachment_id: "mac-host/01-1".to_string(),
            peer_addr: "mac-host".to_string(),
            slot_id: "01-1".to_string(),
            lease_id: "lease-2".to_string(),
            sticky: true,
            busid: Some("01-1".to_string()),
            local_bridge_addr: Some("127.0.0.1:15555".parse().unwrap()),
            state: SlotState::Attached,
            link_warning: None,
            fast_path: Some(FastPathKind::Adb),
            mount_path: None,
            volume_name: None,
            webdav_url: None,
        };
        let adb_out = format_attachment_lines(&adb_att);
        assert!(adb_out.contains("fast_path=adb"));
        assert!(adb_out.contains("ADB Direct: adb connect 127.0.0.1:15555"));
    }

    #[test]
    fn clap_parses_all_subcommands_cleanly() {
        let up = Cli::try_parse_from([
            "tailcable",
            "up",
            "--hostname",
            "lab-host-a",
            "--mode",
            "lan",
            "--control-url",
            "https://hs.example.com",
            "--auth-key",
            "tskey-test",
            "--lan-discovery-port",
            "32411",
            "--lan-pair-port",
            "32412",
            "--ephemeral",
            "--no-vhci",
        ])
        .unwrap();
        match up.command {
            Commands::Up(args) => {
                assert_eq!(args.hostname.as_deref(), Some("lab-host-a"));
                assert_eq!(args.mode, Some(TransportModeArg::Lan));
                assert_eq!(args.control_url.as_deref(), Some("https://hs.example.com"));
                assert_eq!(args.auth_key.as_deref(), Some("tskey-test"));
                assert_eq!(args.lan_discovery_port, Some(32411));
                assert_eq!(args.lan_pair_port, Some(32412));
                assert!(args.ephemeral);
                assert!(args.no_vhci);
                let applied = apply_up_overrides(TailCableConfig::default(), &args);
                assert_eq!(applied.mode, TransportMode::Lan);
                assert_eq!(applied.lan_discovery_port, 32411);
                assert_eq!(applied.lan_pair_port, 32412);
            }
            other => panic!("expected Up, got {other:?}"),
        }

        assert!(matches!(
            Cli::try_parse_from(["tailcable", "lan", "discover"])
                .unwrap()
                .command,
            Commands::Lan(l) if matches!(l.command, LanCommands::Discover)
        ));
        assert!(matches!(
            Cli::try_parse_from(["tailcable", "lan", "pending"])
                .unwrap()
                .command,
            Commands::Lan(l) if matches!(l.command, LanCommands::Pending)
        ));
        assert!(matches!(
            Cli::try_parse_from(["tailcable", "lan", "request", "Win11-PC"])
                .unwrap()
                .command,
            Commands::Lan(l) if matches!(l.command, LanCommands::Request { ref target } if target == "Win11-PC")
        ));
        assert!(matches!(
            Cli::try_parse_from(["tailcable", "lan", "approve", "req-1"])
                .unwrap()
                .command,
            Commands::Lan(l) if matches!(l.command, LanCommands::Approve { ref request_id } if request_id == "req-1")
        ));
        assert!(matches!(
            Cli::try_parse_from(["tailcable", "lan", "reject", "req-2"])
                .unwrap()
                .command,
            Commands::Lan(l) if matches!(l.command, LanCommands::Reject { ref request_id } if request_id == "req-2")
        ));
        assert!(matches!(
            Cli::try_parse_from(["tailcable", "lan", "code"])
                .unwrap()
                .command,
            Commands::Lan(l) if matches!(l.command, LanCommands::Code)
        ));
        assert!(matches!(
            Cli::try_parse_from(["tailcable", "lan", "pair", "192.168.1.42:32412", "--code", "482917"])
                .unwrap()
                .command,
            Commands::Lan(l) if matches!(l.command, LanCommands::Pair { ref target, ref code } if target == "192.168.1.42:32412" && code == "482917")
        ));
        assert!(matches!(
            Cli::try_parse_from(["tailcable", "lan", "unpair", "lan-node-1"])
                .unwrap()
                .command,
            Commands::Lan(l) if matches!(l.command, LanCommands::Unpair { ref node_id } if node_id == "lan-node-1")
        ));
        assert_eq!(format_six_digit_code("482917"), "482 917");
        assert_eq!(
            format_link_path(Some(&LinkPath::LanDirect(
                "192.168.1.42:32410".parse().unwrap()
            ))),
            "LAN Direct (192.168.1.42:32410)"
        );

        let share = Cli::try_parse_from([
            "tailcable",
            "share",
            "--port",
            "1-2.3",
            "--allow",
            "dev-macbook,win-flasher",
            "--allow-tag",
            "tag:flasher",
        ])
        .unwrap();
        match share.command {
            Commands::Share(args) => {
                let req = build_share_request(&args).unwrap();
                match req {
                    IpcRequest::Share {
                        slot_id,
                        share_mode,
                        policy,
                    } => {
                        assert_eq!(slot_id, "1-2.3");
                        assert_eq!(
                            share_mode,
                            ShareMode::PortSticky(PhysicalSlotId::new("1", vec![2, 3]))
                        );
                        assert_eq!(policy.allow_peers, vec!["dev-macbook", "win-flasher"]);
                        assert_eq!(policy.allow_tags, vec!["tag:flasher"]);
                        assert!(policy.exclusive);
                    }
                    other => panic!("expected Share request, got {other:?}"),
                }
            }
            other => panic!("expected Share, got {other:?}"),
        }

        let share_dev = Cli::try_parse_from([
            "tailcable",
            "share",
            "--device",
            "18d1:4ee7",
            "--serial",
            "ABC123",
            "--non-exclusive",
        ])
        .unwrap();
        match share_dev.command {
            Commands::Share(args) => {
                let req = build_share_request(&args).unwrap();
                match req {
                    IpcRequest::Share {
                        share_mode, policy, ..
                    } => {
                        assert_eq!(
                            share_mode,
                            ShareMode::DeviceMatch {
                                vid: 0x18d1,
                                pid: 0x4ee7,
                                serial: Some("ABC123".to_string()),
                            }
                        );
                        assert!(!policy.exclusive);
                    }
                    other => panic!("expected Share, got {other:?}"),
                }
            }
            other => panic!("expected Share, got {other:?}"),
        }

        let remote =
            Cli::try_parse_from(["tailcable", "--json", "remote", "list", "lab-host-a"]).unwrap();
        assert!(remote.json);
        assert!(matches!(
            remote.command,
            Commands::Remote(r) if matches!(r.command, RemoteCommands::List { ref peer, .. } if peer == "lab-host-a")
        ));

        let attach =
            Cli::try_parse_from(["tailcable", "attach", "lab-host-a/1-2.3", "--sticky"]).unwrap();
        match attach.command {
            Commands::Attach(a) => {
                assert_eq!(a.target, "lab-host-a/1-2.3");
                assert!(a.sticky_enabled());
            }
            other => panic!("expected Attach, got {other:?}"),
        }

        let vm = Cli::try_parse_from([
            "tailcable",
            "vm",
            "--runtime",
            "vfkit",
            "up",
            "--cpus",
            "4",
            "--memory",
            "1024",
        ])
        .unwrap();
        match vm.command {
            Commands::Vm(v) => {
                assert_eq!(v.runtime, Some(VmRuntimeArg::Vfkit));
                assert!(matches!(
                    v.command,
                    VmCommands::Up {
                        cpus: Some(4),
                        memory: Some(1024)
                    }
                ));
            }
            other => panic!("expected Vm, got {other:?}"),
        }

        let exec = Cli::try_parse_from([
            "tailcable",
            "exec",
            "--",
            "fastboot",
            "flash",
            "boot",
            "./boot.img",
        ])
        .unwrap();
        match exec.command {
            Commands::Exec(e) => {
                assert_eq!(e.command, vec!["fastboot", "flash", "boot", "./boot.img"]);
            }
            other => panic!("expected Exec, got {other:?}"),
        }

        let fp_serial = Cli::try_parse_from([
            "tailcable",
            "fastpath",
            "serial",
            "--slot",
            "01-1.2",
            "--remote",
            "127.0.0.1:4000",
        ])
        .unwrap();
        assert!(matches!(
            fp_serial.command,
            Commands::Fastpath(f) if matches!(f.command, FastpathCommands::Serial { .. })
        ));

        let fp_adb = Cli::try_parse_from([
            "tailcable",
            "fastpath",
            "adb",
            "--listen",
            "5555",
            "--remote",
            "127.0.0.1:5037",
        ])
        .unwrap();
        assert!(matches!(
            fp_adb.command,
            Commands::Fastpath(f) if matches!(f.command, FastpathCommands::Adb { listen: 5555, .. })
        ));

        assert!(matches!(
            Cli::try_parse_from(["tailcable", "doctor"])
                .unwrap()
                .command,
            Commands::Doctor
        ));
    }

    #[tokio::test]
    async fn e2e_cli_ipc_to_daemon_roundtrip_over_local_mock_mesh() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = MockMeshHub::new();

        // Host A daemon
        let host_transport = Arc::new(LocalMockTransport::new(hub.clone()));
        let host_info = host_transport
            .start(MeshConfig::new("lab-host-a", tmp.path().join("host-a")))
            .await
            .unwrap();
        let host_ip = host_info.tailnet_ips[0];
        let host_cfg = TailCableConfig {
            hostname: "lab-host-a".to_string(),
            state_dir: tmp.path().join("host-a"),
            ..TailCableConfig::default()
        };
        let host_daemon = TailCableDaemon::new(host_cfg, host_transport.clone()).unwrap();
        let slot = PhysicalSlotId::with_companion_ports(
            "2",
            vec![3],
            vec![PortAddress::new("1", vec![3])],
        );
        host_daemon
            .set_local_devices(vec![LocalUsbDeviceInfo {
                busid: "2-3".to_string(),
                slot: slot.clone(),
                device: UsbDeviceSummary {
                    vid: 0x18d1,
                    pid: 0x4ee7,
                    manufacturer: Some("Google".to_string()),
                    product: Some("Pixel".to_string()),
                    serial: Some("PX01".to_string()),
                    speed: UsbSpeed::Super,
                    device_class: 0,
                    device_subclass: 0,
                    device_protocol: 0,
                    interfaces: Vec::new(),
                    inferred_mode: InferredDeviceMode::Adb,
                },
                shared: false,
            }])
            .await;

        #[cfg(unix)]
        let host_ipc_endpoint = IpcEndpoint::from_path(tmp.path().join("host-a.sock"));
        #[cfg(not(unix))]
        let host_ipc_endpoint = IpcEndpoint::Tcp("127.0.0.1:0".parse().unwrap());
        let host_services = host_daemon
            .start_services(Arc::new(NoopDataHandler), host_ipc_endpoint)
            .await
            .unwrap();
        let host_ipc = host_services.ipc.endpoint().clone();

        // Client B daemon (configured with a DERP link to Host A to verify pre-flash warning!)
        hub.set_link_quality(
            host_ip,
            LinkQuality {
                path: LinkPath::DerpRelay {
                    region: "tok".to_string(),
                },
                rtt_ms: 82.0,
            },
        );
        let client_transport = Arc::new(LocalMockTransport::new(hub.clone()));
        client_transport
            .start(MeshConfig::new("dev-macbook", tmp.path().join("client-b")))
            .await
            .unwrap();
        let client_cfg = TailCableConfig {
            hostname: "dev-macbook".to_string(),
            state_dir: tmp.path().join("client-b"),
            ..TailCableConfig::default()
        };
        let client_daemon = TailCableDaemon::new(client_cfg, client_transport.clone()).unwrap();
        #[cfg(unix)]
        let client_ipc_endpoint = IpcEndpoint::from_path(tmp.path().join("client-b.sock"));
        #[cfg(not(unix))]
        let client_ipc_endpoint = IpcEndpoint::Tcp("127.0.0.1:0".parse().unwrap());
        let client_services = client_daemon
            .start_services(Arc::new(NoopDataHandler), client_ipc_endpoint)
            .await
            .unwrap();
        let client_ipc = client_services.ipc.endpoint().clone();

        // 1. CLI `list` and `share --port 2-3 --allow dev-macbook` on Host A
        run_list(&host_ipc, true).await.unwrap();
        // Also verify `list` falls back cleanly when daemon IPC endpoint is unreachable!
        #[cfg(unix)]
        let missing_ipc = IpcEndpoint::from_path(tmp.path().join("nonexistent.sock"));
        #[cfg(not(unix))]
        let missing_ipc = {
            // Allocate and immediately drop an ephemeral loopback listener to get a closed port.
            let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let closed_addr = probe.local_addr().unwrap();
            drop(probe);
            IpcEndpoint::Tcp(closed_addr)
        };
        run_list(&missing_ipc, true).await.unwrap();

        let share_cli = Cli::try_parse_from([
            "tailcable",
            "share",
            "--port",
            "2-3",
            "--allow",
            "dev-macbook",
        ])
        .unwrap();
        if let Commands::Share(args) = share_cli.command {
            run_share(&host_ipc, args, true).await.unwrap();
        }

        // 2. CLI `status` and `peers` on Client B
        run_status(&client_ipc, true).await.unwrap();
        run_peers(&client_ipc, true).await.unwrap();

        // 3. CLI `remote list lab-host-a` on Client B
        let remote_cli =
            Cli::try_parse_from(["tailcable", "remote", "list", "lab-host-a"]).unwrap();
        if let Commands::Remote(args) = remote_cli.command {
            run_remote(&client_ipc, args, true).await.unwrap();
        }

        // 4. CLI `attach lab-host-a/2-3 --sticky` on Client B
        let attach_cli =
            Cli::try_parse_from(["tailcable", "attach", "lab-host-a/2-3", "--sticky"]).unwrap();
        if let Commands::Attach(args) = attach_cli.command {
            run_attach(&client_ipc, args, true).await.unwrap();
        }

        // Verify attachment is visible in daemon status via IPC
        let status_resp = IpcClient::call(&client_ipc, IpcRequest::Status)
            .await
            .unwrap();
        match status_resp {
            IpcResponse::Status { attachments, .. } => {
                assert_eq!(attachments.len(), 1);
                assert_eq!(attachments[0].attachment_id, "lab-host-a/2-3");
                assert!(attachments[0].sticky);
            }
            other => panic!("expected Status response, got {other:?}"),
        }

        // 5. CLI `detach lab-host-a/2-3` on Client B & `unshare 2-3` on Host A
        let detach_cli = Cli::try_parse_from(["tailcable", "detach", "lab-host-a/2-3"]).unwrap();
        if let Commands::Detach(args) = detach_cli.command {
            run_detach(&client_ipc, args, true).await.unwrap();
        }
        let unshare_cli = Cli::try_parse_from(["tailcable", "unshare", "2-3"]).unwrap();
        if let Commands::Unshare(args) = unshare_cli.command {
            run_unshare(&host_ipc, args, true).await.unwrap();
        }

        // 6. CLI `down` triggers graceful daemon shutdown signal via IPC
        let mut shutdown_rx = client_daemon.shutdown_signal();
        assert!(!*shutdown_rx.borrow());
        run_down(&client_ipc, true).await.unwrap();
        shutdown_rx.changed().await.unwrap();
        assert!(*shutdown_rx.borrow());

        client_services.shutdown().await;
        host_services.shutdown().await;
        client_transport.shutdown().await.unwrap();
        host_transport.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn e2e_cli_lan_1click_and_pin_pairing_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();

        // Start Node A and Node B on loopback with ephemeral pairing ports and discovery disabled.
        let lan_a = Arc::new(LanTransport::new(LanConfig {
            bind_ip: "127.0.0.1".parse().unwrap(),
            control_port: 33410,
            data_port: 33400,
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
        }));
        lan_a
            .start(MeshConfig::new("mac-host", tmp.path().join("node-a")))
            .await
            .unwrap();

        let lan_b = Arc::new(LanTransport::new(LanConfig {
            bind_ip: "127.0.0.1".parse().unwrap(),
            control_port: 33420,
            data_port: 33421,
            discovery_port: 0,
            pair_port: 0,
            enable_discovery: false,
        }));
        lan_b
            .start(MeshConfig::new("win-flasher", tmp.path().join("node-b")))
            .await
            .unwrap();

        let cfg_a = TailCableConfig {
            hostname: "mac-host".to_string(),
            state_dir: tmp.path().join("node-a"),
            mode: TransportMode::Lan,
            control_port: 33410,
            data_port: 33400,
            lan_discovery_port: 0,
            lan_pair_port: lan_a.pair_port(),
            ..TailCableConfig::default()
        };
        let cfg_b = TailCableConfig {
            hostname: "win-flasher".to_string(),
            state_dir: tmp.path().join("node-b"),
            mode: TransportMode::Lan,
            control_port: 33420,
            data_port: 33421,
            lan_discovery_port: 0,
            lan_pair_port: lan_b.pair_port(),
            ..TailCableConfig::default()
        };

        let daemon_a =
            TailCableDaemon::new(cfg_a, Arc::clone(&lan_a) as Arc<dyn MeshTransport>).unwrap();
        daemon_a.set_lan_transport(Some(Arc::clone(&lan_a)));
        let daemon_b =
            TailCableDaemon::new(cfg_b, Arc::clone(&lan_b) as Arc<dyn MeshTransport>).unwrap();
        daemon_b.set_lan_transport(Some(Arc::clone(&lan_b)));

        #[cfg(unix)]
        let ipc_a_ep = IpcEndpoint::from_path(tmp.path().join("a.sock"));
        #[cfg(not(unix))]
        let ipc_a_ep = IpcEndpoint::Tcp("127.0.0.1:0".parse().unwrap());
        #[cfg(unix)]
        let ipc_b_ep = IpcEndpoint::from_path(tmp.path().join("b.sock"));
        #[cfg(not(unix))]
        let ipc_b_ep = IpcEndpoint::Tcp("127.0.0.1:0".parse().unwrap());

        let svc_a = daemon_a
            .start_services(Arc::new(NoopDataHandler), ipc_a_ep)
            .await
            .unwrap();
        let svc_b = daemon_b
            .start_services(Arc::new(NoopDataHandler), ipc_b_ep)
            .await
            .unwrap();
        let ipc_a = svc_a.ipc.endpoint().clone();
        let ipc_b = svc_b.ipc.endpoint().clone();

        // 1. CLI `lan discover` and `lan pending`
        if let Commands::Lan(args) = Cli::try_parse_from(["tailcable", "lan", "discover"])
            .unwrap()
            .command
        {
            run_lan(&ipc_b, args, true).await.unwrap();
        }
        if let Commands::Lan(args) = Cli::try_parse_from(["tailcable", "lan", "pending"])
            .unwrap()
            .command
        {
            run_lan(&ipc_b, args, true).await.unwrap();
        }

        // 2. 1-Click Confirm flow via CLI: A runs `lan request`, B polls pending and runs `lan approve`
        let target_b = format!("127.0.0.1:{}", lan_b.pair_port());
        let ipc_a_clone = ipc_a.clone();
        let target_b_clone = target_b.clone();
        let req_task = tokio::spawn(async move {
            let cli =
                Cli::try_parse_from(["tailcable", "lan", "request", &target_b_clone]).unwrap();
            if let Commands::Lan(args) = cli.command {
                run_lan(&ipc_a_clone, args, true).await
            } else {
                unreachable!()
            }
        });

        let pending_req_id = {
            let mut found = None;
            for _ in 0..50 {
                if let IpcResponse::LanPendingPairs { requests, .. } =
                    IpcClient::call(&ipc_b, IpcRequest::LanPendingPairs)
                        .await
                        .unwrap()
                {
                    if let Some(first) = requests.first() {
                        found = Some(first.request_id.clone());
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            found.expect("Node B should see pending 1-click pairing request")
        };

        if let Commands::Lan(args) =
            Cli::try_parse_from(["tailcable", "lan", "approve", &pending_req_id])
                .unwrap()
                .command
        {
            run_lan(&ipc_b, args, true).await.unwrap();
        }
        req_task.await.unwrap().unwrap();

        let paired_b = lan_b.list_paired();
        assert_eq!(paired_b.len(), 1);
        let node_a_id = paired_b[0].node_id.clone();

        // 3. Unpair via CLI `lan unpair`
        if let Commands::Lan(args) = Cli::try_parse_from(["tailcable", "lan", "unpair", &node_a_id])
            .unwrap()
            .command
        {
            run_lan(&ipc_b, args, true).await.unwrap();
        }
        assert!(lan_b.list_paired().is_empty());

        // 4. 6-Digit PIN fallback via CLI (`lan code` + `lan pair --code`)
        let code_resp = IpcClient::call(&ipc_b, IpcRequest::LanGenerateCode)
            .await
            .unwrap();
        let pin = match code_resp {
            IpcResponse::LanPairingCode(c) => c.code,
            other => panic!("expected LanPairingCode, got {other:?}"),
        };
        if let Commands::Lan(args) =
            Cli::try_parse_from(["tailcable", "lan", "pair", &target_b, "--code", &pin])
                .unwrap()
                .command
        {
            run_lan(&ipc_a, args, true).await.unwrap();
        }
        assert_eq!(lan_b.list_paired().len(), 1);

        svc_a.shutdown().await;
        svc_b.shutdown().await;
        lan_a.shutdown().await.unwrap();
        lan_b.shutdown().await.unwrap();
    }
}
