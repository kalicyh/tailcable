//! Safe RAII & async Rust wrapper around the embedded Go `tsnet` bridge.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Mutex, Semaphore};
use tokio::task::JoinHandle;

use crate::bridge_proto::{
    accept_listener_prelude, connect_dial_bridge, decode_secret_hex, encode_secret_hex,
    generate_secret, BridgeProtoError, BRIDGE_HANDSHAKE_TIMEOUT, BRIDGE_SECRET_LEN,
};
use crate::dto::{
    parse_ping_json, parse_status_json, parse_whois_json, RawPingResult, RawTsnetStatus, RawWhoIs,
};
use crate::ffi::{self, TsnetFfiError, TsnetNewParams, UpOutcome};

const MAX_CONCURRENT_HANDSHAKES: usize = 64;
const READY_ACCEPT_QUEUE_CAP: usize = 64;
const DEFAULT_UP_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_DIAL_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, thiserror::Error)]
pub enum TsnetError {
    #[error(transparent)]
    Ffi(#[from] TsnetFfiError),
    #[error(transparent)]
    Bridge(#[from] BridgeProtoError),
    #[error("failed to parse JSON from tsnet bridge: {0}")]
    Json(#[from] serde_json::Error),
    #[error("blocking FFI worker task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("loopback I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("tsnet server is not started or already closed")]
    NotStarted,
    #[error("tsnet listener closed")]
    ListenerClosed,
}

/// RAII handle guard ensuring `tc_tsnet_close` is called at most once.
#[derive(Debug)]
pub(crate) struct ServerHandleGuard {
    handle: AtomicI64,
}

impl ServerHandleGuard {
    pub(crate) fn new(handle: i64) -> Self {
        Self {
            handle: AtomicI64::new(handle),
        }
    }

    pub(crate) fn get(&self) -> Result<i64, TsnetError> {
        let h = self.handle.load(Ordering::Acquire);
        if h <= 0 {
            return Err(TsnetError::NotStarted);
        }
        Ok(h)
    }

    pub(crate) fn take(&self) -> i64 {
        self.handle.swap(0, Ordering::AcqRel)
    }
}

impl Drop for ServerHandleGuard {
    fn drop(&mut self) {
        let h = self.take();
        if h > 0 {
            if let Err(err) = ffi::tsnet_close(h) {
                tracing::debug!("tsnet_close in Drop for handle {h}: {err}");
            }
        }
    }
}

/// Safe async wrapper around a single embedded Go `tsnet.Server` instance.
#[derive(Debug)]
pub struct TsnetServer {
    guard: Arc<ServerHandleGuard>,
}

impl TsnetServer {
    /// Creates a new `tsnet.Server` instance inside Go (does not yet join Tailnet).
    pub async fn create(params: TsnetNewParams) -> Result<Self, TsnetError> {
        let handle = tokio::task::spawn_blocking(move || ffi::tsnet_new(&params)).await??;
        Ok(Self {
            guard: Arc::new(ServerHandleGuard::new(handle)),
        })
    }

    /// Synchronous constructor helper useful for lifecycle tests.
    pub fn create_blocking(params: &TsnetNewParams) -> Result<Self, TsnetError> {
        let handle = ffi::tsnet_new(params)?;
        Ok(Self {
            guard: Arc::new(ServerHandleGuard::new(handle)),
        })
    }

    /// Returns the raw positive Go handle if still open.
    pub fn handle(&self) -> Result<i64, TsnetError> {
        self.guard.get()
    }

    /// Starts the embedded node and waits up to `timeout` for `Running` or an interactive `AuthURL`.
    pub async fn up(&self, timeout: Option<Duration>) -> Result<UpOutcome, TsnetError> {
        let h = self.guard.get()?;
        let wait = timeout.unwrap_or(DEFAULT_UP_TIMEOUT);
        let outcome = tokio::task::spawn_blocking(move || ffi::tsnet_up(h, wait)).await??;
        Ok(outcome)
    }

    /// Returns parsed node & peer status JSON.
    pub async fn status(&self) -> Result<RawTsnetStatus, TsnetError> {
        let h = self.guard.get()?;
        let raw = tokio::task::spawn_blocking(move || ffi::tsnet_status_json(h)).await??;
        Ok(parse_status_json(&raw)?)
    }

    /// Executes a `PingDisco` probe to `target_ip`.
    pub async fn ping(&self, target_ip: IpAddr) -> Result<RawPingResult, TsnetError> {
        let h = self.guard.get()?;
        let ip_str = target_ip.to_string();
        let raw = tokio::task::spawn_blocking(move || ffi::tsnet_ping_json(h, &ip_str)).await??;
        Ok(parse_ping_json(&raw)?)
    }

    /// Queries Tailscale `WhoIs` identity for an incoming peer `remote_addr`.
    pub async fn whois(&self, remote_addr: SocketAddr) -> Result<RawWhoIs, TsnetError> {
        let h = self.guard.get()?;
        let addr_str = remote_addr.to_string();
        let raw =
            tokio::task::spawn_blocking(move || ffi::tsnet_whois_json(h, &addr_str)).await??;
        Ok(parse_whois_json(&raw)?)
    }

    /// Listens on TCP `:port` over the Tailnet using a secret-authenticated loopback bridge.
    pub async fn listen(&self, port: u16) -> Result<TsnetBridgeListener, TsnetError> {
        let h = self.guard.get()?;
        let secret = generate_secret()?;
        let secret_hex = encode_secret_hex(&secret);

        let local_listener = TcpListener::bind("127.0.0.1:0").await?;
        let local_addr = local_listener.local_addr()?.to_string();

        let res = tokio::task::spawn_blocking(move || {
            ffi::tsnet_listen_bridge(h, port, &local_addr, &secret_hex)
        })
        .await??;

        Ok(TsnetBridgeListener::new(
            res.listener_handle,
            res.actual_port,
            local_listener,
            secret,
            Arc::clone(&self.guard),
        ))
    }

    /// Dials `peer_addr:port` over the Tailnet and connects via Go's one-shot
    /// secret-authenticated loopback bridge with `TCP_NODELAY` enabled.
    pub async fn dial(
        &self,
        peer_addr: &str,
        port: u16,
        timeout: Option<Duration>,
    ) -> Result<TcpStream, TsnetError> {
        let h = self.guard.get()?;
        let peer = peer_addr.to_string();
        let wait = timeout.unwrap_or(DEFAULT_DIAL_TIMEOUT);

        let dial_res =
            tokio::task::spawn_blocking(move || ffi::tsnet_dial_bridge(h, &peer, port, wait))
                .await??;

        let local_addr: SocketAddr =
            dial_res
                .local_addr
                .parse()
                .map_err(|source| BridgeProtoError::InvalidSocketAddr {
                    addr: dial_res.local_addr,
                    source,
                })?;
        let secret = decode_secret_hex(&dial_res.secret_hex)?;
        let stream = connect_dial_bridge(local_addr, &secret, BRIDGE_HANDSHAKE_TIMEOUT).await?;
        Ok(stream)
    }

    /// Explicitly shuts down the embedded tsnet server and closes owned listeners.
    pub async fn shutdown(&self) -> Result<(), TsnetError> {
        let h = self.guard.take();
        if h <= 0 {
            return Ok(());
        }
        tokio::task::spawn_blocking(move || ffi::tsnet_close(h)).await??;
        Ok(())
    }
}

/// Spawns a bounded-concurrency, cancel-safe loopback acceptor that authenticates
/// the 32-byte secret and extracts the real Tailnet `SocketAddr` prelude before
/// queuing `(TcpStream, SocketAddr)` for `accept()`.
pub(crate) fn spawn_loopback_acceptor(
    local_listener: TcpListener,
    secret: [u8; BRIDGE_SECRET_LEN],
    handshake_timeout: Duration,
) -> (mpsc::Receiver<(TcpStream, SocketAddr)>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel(READY_ACCEPT_QUEUE_CAP);
    let permits = Arc::new(Semaphore::new(MAX_CONCURRENT_HANDSHAKES));

    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _loopback_peer) = match local_listener.accept().await {
                Ok(pair) => pair,
                Err(err) => {
                    tracing::debug!("loopback bridge listener stopped: {err}");
                    break;
                }
            };

            let permit = match Arc::clone(&permits).acquire_owned().await {
                Ok(p) => p,
                Err(_) => break,
            };

            let tx = tx.clone();
            tokio::spawn(async move {
                let _permit = permit;
                match accept_listener_prelude(&mut stream, &secret, handshake_timeout).await {
                    Ok(remote_addr) => {
                        let _ = tx.send((stream, remote_addr)).await;
                    }
                    Err(err) => {
                        tracing::warn!(
                            "rejected invalid or unauthorized loopback bridge connection: {err}"
                        );
                    }
                }
            });
        }
    });

    (rx, task)
}

/// Async Tailnet TCP listener backed by a Go `tsnet` listener + authenticated loopback bridge.
#[derive(Debug)]
pub struct TsnetBridgeListener {
    listener_handle: AtomicI64,
    actual_port: u16,
    accept_rx: Mutex<mpsc::Receiver<(TcpStream, SocketAddr)>>,
    acceptor_task: JoinHandle<()>,
    _server_guard: Arc<ServerHandleGuard>,
}

impl TsnetBridgeListener {
    fn new(
        listener_handle: i64,
        actual_port: u16,
        local_listener: TcpListener,
        secret: [u8; BRIDGE_SECRET_LEN],
        server_guard: Arc<ServerHandleGuard>,
    ) -> Self {
        let (rx, acceptor_task) =
            spawn_loopback_acceptor(local_listener, secret, BRIDGE_HANDSHAKE_TIMEOUT);
        Self {
            listener_handle: AtomicI64::new(listener_handle),
            actual_port,
            accept_rx: Mutex::new(rx),
            acceptor_task,
            _server_guard: server_guard,
        }
    }

    /// Returns the actual bound Tailnet TCP port (especially useful when listening on port 0).
    pub fn port(&self) -> u16 {
        self.actual_port
    }

    /// Accepts the next authenticated Tailnet connection alongside its real Tailnet `SocketAddr`.
    pub async fn accept(&self) -> Result<(TcpStream, SocketAddr), TsnetError> {
        let mut rx = self.accept_rx.lock().await;
        rx.recv().await.ok_or(TsnetError::ListenerClosed)
    }
}

impl Drop for TsnetBridgeListener {
    fn drop(&mut self) {
        self.acceptor_task.abort();
        let lh = self.listener_handle.swap(0, Ordering::AcqRel);
        if lh > 0 {
            if let Err(err) = ffi::tsnet_listener_close(lh) {
                tracing::debug!("tsnet_listener_close in Drop for handle {lh}: {err}");
            }
        }
    }
}
