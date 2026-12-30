//! Embedded Tailscale `tsnet` C-ABI bridge and [`tailcable_net::MeshTransport`] implementation.
//!
//! By default (`tsnet-go` feature), `build.rs` compiles the official Go `tailscale.com/tsnet`
//! shim in `go/` via `go build -buildmode=c-archive` and links it statically into the Rust
//! binary so users need zero runtime Go or `tailscaled` dependencies.
//!
//! A reserved `pure-rust-tsnet` feature provides [`PureRustTsnetTransport`] as a zero-invasive
//! swap point for a future pure-Rust `tailscale-rs` backend.

pub mod bridge_proto;
pub mod dto;
pub mod ffi;
#[cfg(feature = "pure-rust-tsnet")]
pub mod pure_rust;
pub mod transport;
pub mod tsnet_server;

pub use dto::{
    parse_ping_json, parse_status_json, parse_whois_json, DetectedLinkPath, RawPeerStatus,
    RawPingResult, RawTsnetStatus, RawWhoIs,
};
pub use ffi::{TsnetFfiError, TsnetNewParams, UpOutcome};
#[cfg(feature = "pure-rust-tsnet")]
pub use pure_rust::PureRustTsnetTransport;
pub use transport::TsnetTransport;
pub use tsnet_server::{TsnetBridgeListener, TsnetError, TsnetServer};

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::time::Duration;
    use tailcable_net::LinkPath;
    #[cfg(any(feature = "tsnet-go", feature = "pure-rust-tsnet"))]
    use tailcable_net::{MeshConfig, MeshTransport, NetError};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use crate::bridge_proto::{
        connect_dial_bridge, constant_time_eq, decode_secret_hex, encode_secret_hex,
        generate_secret, BridgeProtoError, BRIDGE_DIAL_ACK_BYTE, BRIDGE_SECRET_LEN,
    };
    use crate::transport::{
        raw_ping_to_link_quality, raw_status_to_mesh_status, raw_whois_to_peer_identity,
    };
    use crate::tsnet_server::spawn_loopback_acceptor;

    #[test]
    fn status_json_parsing_detects_direct_and_derp_peers() {
        let json = r#"{
            "backend_state": "Running",
            "auth_url": "",
            "magic_dns_suffix": "tail1234.ts.net",
            "tailscale_ips": ["100.64.0.10", "fd7a:115c:a1e0::10"],
            "self": {
                "id": "self-node-1",
                "host_name": "lab-host-a",
                "dns_name": "lab-host-a.tail1234.ts.net",
                "os": "macOS",
                "user_login": "dev@example.com",
                "tailscale_ips": ["100.64.0.10"],
                "tags": ["tag:usb-host"],
                "online": true,
                "active": true,
                "cur_addr": "",
                "relay": "hkg",
                "peer_relay": ""
            },
            "peers": [
                {
                    "id": "peer-direct",
                    "host_name": "flasher-linux",
                    "dns_name": "flasher-linux.tail1234.ts.net",
                    "os": "linux",
                    "user_login": "dev@example.com",
                    "tailscale_ips": ["100.64.0.20"],
                    "tags": ["tag:flasher"],
                    "online": true,
                    "active": true,
                    "cur_addr": "203.0.113.42:41641",
                    "relay": "hkg",
                    "peer_relay": ""
                },
                {
                    "id": "peer-derp",
                    "host_name": "win-bench",
                    "dns_name": "win-bench.tail1234.ts.net",
                    "os": "windows",
                    "user_login": "qa@example.com",
                    "tailscale_ips": ["100.64.0.30"],
                    "tags": [],
                    "online": true,
                    "active": false,
                    "cur_addr": "",
                    "relay": "sin",
                    "peer_relay": ""
                }
            ],
            "health": []
        }"#;

        let raw = parse_status_json(json).expect("valid status JSON");
        let status = raw_status_to_mesh_status(&raw, "fallback");

        assert!(status.running);
        assert_eq!(status.backend_state, "Running");
        assert!(status.auth_url.is_none());

        let self_node = status.self_node.expect("self node present");
        assert_eq!(self_node.node_id, "self-node-1");
        assert_eq!(self_node.hostname, "lab-host-a");
        assert!(self_node.online);
        assert_eq!(
            self_node.tailnet_ips,
            vec![IpAddr::V4(Ipv4Addr::new(100, 64, 0, 10))]
        );

        assert_eq!(status.peers.len(), 2);

        // Peer 0 has cur_addr => Direct P2P preferred over home DERP relay field.
        let p_direct = &status.peers[0];
        assert_eq!(p_direct.hostname, "flasher-linux");
        assert_eq!(p_direct.tags, vec!["tag:flasher"]);
        assert_eq!(
            p_direct.link_path,
            Some(LinkPath::Direct(
                "203.0.113.42:41641".parse::<SocketAddr>().unwrap()
            ))
        );

        // Peer 1 has empty cur_addr and relay = "sin" => DERP relay.
        let p_derp = &status.peers[1];
        assert_eq!(p_derp.hostname, "win-bench");
        assert_eq!(
            p_derp.link_path,
            Some(LinkPath::DerpRelay {
                region: "sin".to_string()
            })
        );
    }

    #[test]
    fn ping_and_whois_json_parsing_works() {
        let direct_json = r#"{
            "ip": "100.64.0.20",
            "node_ip": "100.64.0.20",
            "node_name": "flasher-linux",
            "latency_ms": 8.25,
            "endpoint": "198.51.100.7:41641",
            "peer_relay": "",
            "derp_region_id": 0,
            "derp_region_code": "",
            "is_direct": true
        }"#;
        let q_direct = raw_ping_to_link_quality(&parse_ping_json(direct_json).unwrap());
        assert!(q_direct.is_direct());
        assert!((q_direct.rtt_ms - 8.25).abs() < 0.001);

        let derp_json = r#"{
            "ip": "100.64.0.30",
            "node_ip": "100.64.0.30",
            "node_name": "win-bench",
            "latency_ms": 62.5,
            "endpoint": "",
            "peer_relay": "",
            "derp_region_id": 9,
            "derp_region_code": "tok",
            "is_direct": false
        }"#;
        let q_derp = raw_ping_to_link_quality(&parse_ping_json(derp_json).unwrap());
        assert!(!q_derp.is_direct());
        assert_eq!(q_derp.path.derp_region(), Some("tok"));

        let whois_json = r#"{
            "node_id": "n-abc123",
            "host_name": "flasher-linux",
            "dns_name": "flasher-linux.tail1234.ts.net",
            "login_name": "dev@example.com",
            "display_name": "Dev",
            "tags": ["tag:flasher", "tag:lab"],
            "ip": "100.64.0.20",
            "tailscale_ips": ["100.64.0.20"]
        }"#;
        let id = raw_whois_to_peer_identity(
            &parse_whois_json(whois_json).unwrap(),
            "100.64.0.20:51234".parse().unwrap(),
        )
        .unwrap();
        assert_eq!(id.node_id, "n-abc123");
        assert_eq!(id.hostname, "flasher-linux");
        assert_eq!(id.user_login, "dev@example.com");
        assert_eq!(id.tags, vec!["tag:flasher", "tag:lab"]);
        assert_eq!(id.tailnet_ip, IpAddr::V4(Ipv4Addr::new(100, 64, 0, 20)));
    }

    #[test]
    fn secret_hex_roundtrip_and_constant_time_eq() {
        let s1 = generate_secret().expect("CSPRNG secret");
        let s2 = generate_secret().expect("CSPRNG secret");
        assert_ne!(s1, s2);

        let hex = encode_secret_hex(&s1);
        assert_eq!(hex.len(), BRIDGE_SECRET_LEN * 2);
        let decoded = decode_secret_hex(&hex).expect("valid hex");
        assert!(constant_time_eq(&s1, &decoded));
        assert!(!constant_time_eq(&s1, &s2));
        assert!(decode_secret_hex("deadbeef").is_err());
    }

    #[tokio::test]
    async fn loopback_acceptor_authenticates_secret_and_preserves_remote_addr() {
        let secret = generate_secret().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_addr = listener.local_addr().unwrap();

        let (mut rx, task) = spawn_loopback_acceptor(listener, secret, Duration::from_millis(250));

        // 1. Rogue client sends wrong secret -> must be silently rejected.
        let mut rogue = TcpStream::connect(local_addr).await.unwrap();
        rogue.write_all(&[0u8; BRIDGE_SECRET_LEN]).await.unwrap();
        rogue.shutdown().await.unwrap();

        // 2. Slowloris client connects and stalls -> must NOT block legitimate peer.
        let _stalled = TcpStream::connect(local_addr).await.unwrap();

        // 3. Legitimate Go bridge connection sends valid secret + Tailnet remote_addr + payload.
        let expected_remote: SocketAddr = "100.64.0.77:43210".parse().unwrap();
        let remote_str = expected_remote.to_string();
        let mut legit = TcpStream::connect(local_addr).await.unwrap();
        legit.write_all(&secret).await.unwrap();
        legit
            .write_all(&(remote_str.len() as u16).to_be_bytes())
            .await
            .unwrap();
        legit.write_all(remote_str.as_bytes()).await.unwrap();
        legit.write_all(b"USBIP_PAYLOAD").await.unwrap();
        legit.flush().await.unwrap();

        let (mut accepted_stream, got_remote) =
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("accept did not stall")
                .expect("received connection");

        assert_eq!(got_remote, expected_remote);
        assert!(accepted_stream.nodelay().unwrap());

        let mut buf = [0u8; 13];
        accepted_stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"USBIP_PAYLOAD");

        task.abort();
    }

    #[tokio::test]
    async fn dial_bridge_client_verifies_ack_and_sets_nodelay() {
        let secret = generate_secret().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut got = [0u8; BRIDGE_SECRET_LEN];
            s.read_exact(&mut got).await.unwrap();
            assert!(constant_time_eq(&got, &secret));
            s.write_all(&[BRIDGE_DIAL_ACK_BYTE]).await.unwrap();
            s.write_all(b"pong").await.unwrap();
        });

        let mut client = connect_dial_bridge(local_addr, &secret, Duration::from_secs(2))
            .await
            .expect("dial bridge connected");
        assert!(client.nodelay().unwrap());
        let mut reply = [0u8; 4];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"pong");
        server_task.await.unwrap();

        // Reject invalid ACK byte.
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_addr2 = listener2.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut s, _) = listener2.accept().await.unwrap();
            let mut got = [0u8; BRIDGE_SECRET_LEN];
            s.read_exact(&mut got).await.unwrap();
            s.write_all(&[0xFF]).await.unwrap();
        });
        let err = connect_dial_bridge(local_addr2, &secret, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(matches!(err, BridgeProtoError::InvalidDialAck(0xFF)));
    }

    #[cfg(feature = "pure-rust-tsnet")]
    #[tokio::test]
    async fn pure_rust_stub_returns_documented_backend_error() {
        let transport = PureRustTsnetTransport::new();
        let tmp = tempfile::tempdir().unwrap();
        let err = transport
            .start(MeshConfig::new("stub-node", tmp.path()))
            .await
            .unwrap_err();
        assert!(matches!(err, NetError::Backend(_)));
        transport.shutdown().await.expect("stub shutdown ok");
    }

    #[cfg(feature = "tsnet-go")]
    #[test]
    fn ffi_linkage_new_status_and_close_lifecycle() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let params = TsnetNewParams {
            hostname: "tailcable-unit-test".to_string(),
            state_dir: Some(tmp.path().to_string_lossy().into_owned()),
            auth_key: None,
            control_url: Some("https://headscale.invalid".to_string()),
            ephemeral: true,
        };

        let handle = ffi::tsnet_new(&params).expect("tc_tsnet_new succeeded");
        assert!(handle > 0);

        // Status before `up` returns NoState cleanly without contacting the network.
        let raw_json = ffi::tsnet_status_json(handle).expect("tc_tsnet_status_json succeeded");
        let status = parse_status_json(&raw_json).expect("status JSON parsed");
        assert_eq!(status.backend_state, "NoState");
        assert!(status.peers.is_empty());

        // Ping and WhoIs before start fail cleanly with Go error (no crash / leak).
        assert!(matches!(
            ffi::tsnet_ping_json(handle, "100.64.0.1"),
            Err(TsnetFfiError::GoError(_))
        ));
        assert!(matches!(
            ffi::tsnet_whois_json(handle, "100.64.0.1:12345"),
            Err(TsnetFfiError::GoError(_))
        ));

        // Close succeeds once, then second close returns a clean error.
        ffi::tsnet_close(handle).expect("tc_tsnet_close succeeded");
        assert!(matches!(
            ffi::tsnet_close(handle),
            Err(TsnetFfiError::GoError(_))
        ));
    }

    #[cfg(feature = "tsnet-go")]
    #[test]
    fn ffi_error_handling_for_invalid_inputs_and_handles() {
        // Empty hostname rejected cleanly.
        let err = ffi::tsnet_new(&TsnetNewParams {
            hostname: "   ".to_string(),
            state_dir: None,
            auth_key: None,
            control_url: None,
            ephemeral: false,
        })
        .unwrap_err();
        assert!(matches!(err, TsnetFfiError::GoError(_)));

        // Interior NUL byte rejected in Rust before crossing FFI.
        let err = ffi::tsnet_new(&TsnetNewParams {
            hostname: "bad\0host".to_string(),
            state_dir: None,
            auth_key: None,
            control_url: None,
            ephemeral: false,
        })
        .unwrap_err();
        assert!(matches!(
            err,
            TsnetFfiError::InteriorNul { field: "hostname" }
        ));

        // Unknown handle rejected cleanly across all FFI functions.
        assert!(matches!(
            ffi::tsnet_status_json(987_654_321),
            Err(TsnetFfiError::GoError(_))
        ));
        assert!(matches!(
            ffi::tsnet_listener_close(987_654_321),
            Err(TsnetFfiError::GoError(_))
        ));
        assert!(matches!(
            ffi::tsnet_close(-1),
            Err(TsnetFfiError::GoError(_))
        ));
    }

    #[cfg(feature = "tsnet-go")]
    #[tokio::test]
    async fn tsnet_transport_idle_state_and_raii_drop() {
        let transport = TsnetTransport::new();

        // Status while idle reports Stopped.
        let status = transport.status().await.expect("idle status");
        assert_eq!(status.backend_state, "Stopped");
        assert!(!status.running);
        assert!(status.self_node.is_none());

        // Operations requiring an active node return NetError::NotStarted.
        assert!(matches!(transport.peers().await, Err(NetError::NotStarted)));
        assert!(matches!(
            transport.listen(32410).await,
            Err(NetError::NotStarted)
        ));
        assert!(matches!(
            transport.dial("100.64.0.2", 32410).await,
            Err(NetError::NotStarted)
        ));
        assert!(matches!(
            transport.whois("100.64.0.2:12345".parse().unwrap()).await,
            Err(NetError::NotStarted)
        ));

        // Empty hostname fails validation before touching Go.
        let tmp = tempfile::tempdir().unwrap();
        let err = transport
            .start(MeshConfig::new("", tmp.path()))
            .await
            .unwrap_err();
        assert!(matches!(err, NetError::InvalidConfig(_)));

        // RAII TsnetServer drop closes the Go handle cleanly.
        let server = TsnetServer::create(TsnetNewParams {
            hostname: "raii-drop-check".to_string(),
            state_dir: Some(tmp.path().to_string_lossy().into_owned()),
            auth_key: None,
            control_url: None,
            ephemeral: true,
        })
        .await
        .expect("create server");
        let raw_handle = server.handle().expect("valid handle");
        drop(server);
        assert!(
            ffi::tsnet_status_json(raw_handle).is_err(),
            "Drop must have closed the Go server handle"
        );
    }

    /// Live Tailnet smoke test (ignored by default).
    ///
    /// Run with:
    /// `TS_TEST_AUTHKEY=tskey-auth-... cargo test --manifest-path crates/tailcable-net-tsnet/Cargo.toml -- --ignored --nocapture`
    /// Optionally set `TS_TEST_CONTROL_URL=https://hs.example.com` for Headscale.
    #[cfg(feature = "tsnet-go")]
    #[tokio::test]
    #[ignore = "requires TS_TEST_AUTHKEY to join a real Tailnet or Headscale server"]
    async fn live_tailnet_smoke_test() {
        let auth_key = std::env::var("TS_TEST_AUTHKEY")
            .expect("set TS_TEST_AUTHKEY env var to run live_tailnet_smoke_test");
        let control_url = std::env::var("TS_TEST_CONTROL_URL").ok();

        let tmp = tempfile::tempdir().expect("tempdir");
        let mut cfg = MeshConfig::new("tailcable-smoke-test", tmp.path())
            .with_auth_key(auth_key)
            .with_ephemeral(true);
        if let Some(url) = control_url {
            cfg = cfg.with_control_url(url);
        }

        let transport = TsnetTransport::new().with_up_timeout(Duration::from_secs(45));
        let info = transport.start(cfg).await.expect("tsnet start");
        assert!(info.online, "node should be online: {info:?}");
        assert!(
            !info.tailnet_ips.is_empty(),
            "node should receive Tailnet IP(s)"
        );

        let status = transport.status().await.expect("status");
        assert!(status.running);

        let listener = transport.listen(0).await.expect("listen on ephemeral port");
        assert!(listener.local_port() > 0);
        drop(listener);

        transport.shutdown().await.expect("shutdown");
    }
}
