use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tailcable_net::{
    LanDiscoveredPeer, LanPairingCode, MeshPeer, MeshStatus, OutgoingLanPairInfo, PairedLanPeer,
    PendingLanPairRequest,
};
use tailcable_proto::{
    AccessPolicy, FastPathKind, PhysicalSlotId, ShareMode, SharedSlotInfo, SlotState,
    UsbDeviceSummary,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::codec::{Decoder, Encoder, Framed, LengthDelimitedCodec};
use tracing::warn;

use crate::{DaemonError, Result};

/// Maximum permitted byte length for a single local IPC frame (4 MiB).
pub const MAX_IPC_FRAME_LEN: usize = 4 * 1024 * 1024;

/// Default loopback TCP port used for local daemon IPC on Windows (`127.0.0.1:32419`).
pub const DEFAULT_WINDOWS_IPC_PORT: u16 = 32419;

/// Local transport endpoint used by the daemon IPC server and CLI client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcEndpoint {
    /// Unix domain socket path (preferred on macOS and Linux).
    #[cfg(unix)]
    Unix(PathBuf),
    /// Loopback TCP address (default fallback on Windows; also supported on Unix).
    Tcp(SocketAddr),
}

impl IpcEndpoint {
    /// Builds the platform-default IPC endpoint from a socket path (Unix) or loopback port (Windows).
    #[cfg(unix)]
    pub fn from_path(path: impl Into<PathBuf>) -> Self {
        Self::Unix(path.into())
    }

    /// Builds the platform-default loopback IPC endpoint on non-Unix platforms.
    #[cfg(not(unix))]
    pub fn from_path(_path: impl Into<PathBuf>) -> Self {
        Self::Tcp(SocketAddr::from(([127, 0, 0, 1], DEFAULT_WINDOWS_IPC_PORT)))
    }
}

/// Summary of a locally attached physical USB device returned by `IpcRequest::ListLocal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalUsbDeviceInfo {
    pub busid: String,
    pub slot: PhysicalSlotId,
    pub device: UsbDeviceSummary,
    pub shared: bool,
}

/// Summary of a client-side remote USB attachment managed by the local daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalAttachmentInfo {
    pub attachment_id: String,
    pub peer_addr: String,
    pub slot_id: String,
    pub lease_id: String,
    pub sticky: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_bridge_addr: Option<SocketAddr>,
    pub state: SlotState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_path: Option<FastPathKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_url: Option<String>,
}

/// Commands issued by `tailcable-cli` (or GUI/Web UI) to the local `tailcable-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    Status,
    Peers,
    ListLocal,
    Share {
        slot_id: String,
        share_mode: ShareMode,
        #[serde(default)]
        policy: AccessPolicy,
    },
    Unshare {
        slot_id: String,
    },
    RemoteList {
        peer_addr: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control_port: Option<u16>,
    },
    Attach {
        peer_addr: String,
        slot_id: String,
        #[serde(default = "default_true")]
        sticky: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control_port: Option<u16>,
    },
    Detach {
        attachment_id: String,
    },
    /// Returns nearby discovered LAN hosts, local LAN IPs, paired LAN peers, and pending confirmations.
    LanDiscover,
    /// Returns pending incoming 1-click LAN pairing requests and any active outgoing visual SAS code.
    LanPendingPairs,
    /// Initiates a 1-click LAN confirmation pairing request to `target` (hostname, IP, or `ip:port`).
    LanRequestPair {
        target: String,
    },
    /// Approves an incoming 1-click LAN pairing request by `request_id`.
    LanApprovePair {
        request_id: String,
    },
    /// Rejects an incoming 1-click LAN pairing request by `request_id`.
    LanRejectPair {
        request_id: String,
    },
    /// Generates a 6-digit PIN pairing code (headless CLI / server fallback).
    LanGenerateCode,
    /// Pairs with `target` using a 6-digit PIN code (headless CLI / server fallback).
    LanPair {
        target: String,
        code: String,
    },
    /// Unpairs a previously paired LAN peer by `node_id`.
    LanUnpair {
        node_id: String,
    },
    Shutdown,
}

const fn default_true() -> bool {
    true
}

/// Structured responses returned by the local daemon over IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    Status {
        mesh: Box<MeshStatus>,
        shared_slots: Vec<SharedSlotInfo>,
        attachments: Vec<LocalAttachmentInfo>,
    },
    Peers {
        peers: Vec<MeshPeer>,
    },
    LocalDevices {
        devices: Vec<LocalUsbDeviceInfo>,
    },
    Shared {
        slot: Box<SharedSlotInfo>,
    },
    Unshared {
        slot_id: String,
    },
    RemoteSlots {
        peer_addr: String,
        slots: Vec<SharedSlotInfo>,
    },
    Attached {
        attachment: Box<LocalAttachmentInfo>,
    },
    Detached {
        attachment_id: String,
    },
    LanDiscovered {
        peers: Vec<LanDiscoveredPeer>,
        local_ips: Vec<IpAddr>,
        pair_port: u16,
        #[serde(default)]
        pending_requests: Vec<PendingLanPairRequest>,
        #[serde(default)]
        paired_peers: Vec<PairedLanPeer>,
    },
    LanPendingPairs {
        requests: Vec<PendingLanPairRequest>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outgoing: Option<OutgoingLanPairInfo>,
    },
    LanPairingCode(LanPairingCode),
    LanPaired {
        peer: PairedLanPeer,
    },
    LanPairRejected {
        request_id: String,
    },
    LanUnpaired {
        node_id: String,
    },
    ShuttingDown,
    Error {
        message: String,
    },
}

/// Handler trait implemented by the daemon to serve local CLI [`IpcRequest`]s.
#[async_trait]
pub trait IpcHandler: Send + Sync {
    async fn handle(&self, request: IpcRequest) -> IpcResponse;
}

struct JsonFrameCodec<Dec, Enc> {
    inner: LengthDelimitedCodec,
    _marker: std::marker::PhantomData<(Dec, Enc)>,
}

impl<Dec, Enc> JsonFrameCodec<Dec, Enc> {
    fn new() -> Self {
        let inner = LengthDelimitedCodec::builder()
            .big_endian()
            .length_field_length(4)
            .max_frame_length(MAX_IPC_FRAME_LEN)
            .new_codec();
        Self {
            inner,
            _marker: std::marker::PhantomData,
        }
    }
}

impl<Dec, Enc> Decoder for JsonFrameCodec<Dec, Enc>
where
    Dec: for<'de> Deserialize<'de>,
{
    type Item = Dec;
    type Error = DaemonError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>> {
        let Some(payload) = self.inner.decode(src)? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&payload)?))
    }
}

impl<Dec, Enc> Encoder<Enc> for JsonFrameCodec<Dec, Enc>
where
    Enc: Serialize,
{
    type Error = DaemonError;

    fn encode(&mut self, item: Enc, dst: &mut BytesMut) -> Result<()> {
        let bytes = serde_json::to_vec(&item)?;
        self.inner.encode(Bytes::from(bytes), dst)?;
        Ok(())
    }
}

/// Handle to a running local [`IpcServer`].
pub struct IpcServerHandle {
    endpoint: IpcEndpoint,
    shutdown_tx: watch::Sender<bool>,
    accept_task: Option<JoinHandle<()>>,
    #[cfg(unix)]
    cleanup_path: Option<PathBuf>,
}

impl IpcServerHandle {
    /// Returns the bound [`IpcEndpoint`] clients should connect to.
    pub fn endpoint(&self) -> &IpcEndpoint {
        &self.endpoint
    }

    /// Gracefully stops the IPC server and removes any Unix socket file.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.accept_task.take() {
            let _ = task.await;
        }
        #[cfg(unix)]
        if let Some(path) = self.cleanup_path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for IpcServerHandle {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.accept_task.take() {
            task.abort();
        }
        #[cfg(unix)]
        if let Some(path) = self.cleanup_path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Local IPC server accepting framed JSON requests from `tailcable-cli`.
pub struct IpcServer;

impl IpcServer {
    /// Binds `endpoint` and spawns the IPC accept loop.
    pub async fn start(
        endpoint: IpcEndpoint,
        handler: Arc<dyn IpcHandler>,
    ) -> Result<IpcServerHandle> {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        match endpoint {
            #[cfg(unix)]
            IpcEndpoint::Unix(path) => {
                if let Some(parent) = path.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)?;
                    }
                }
                if path.exists() {
                    let _ = std::fs::remove_file(&path);
                }
                let listener = tokio::net::UnixListener::bind(&path)?;
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                }

                let mut accept_shutdown = shutdown_rx;
                let accept_task = tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _ = accept_shutdown.changed() => {
                                if *accept_shutdown.borrow() {
                                    break;
                                }
                            }
                            accepted = listener.accept() => {
                                match accepted {
                                    Ok((stream, _)) => {
                                        let h = Arc::clone(&handler);
                                        tokio::spawn(async move {
                                            serve_ipc_stream(stream, h).await;
                                        });
                                    }
                                    Err(err) => {
                                        if *accept_shutdown.borrow() {
                                            break;
                                        }
                                        warn!(error = %err, "unix ipc accept failed");
                                    }
                                }
                            }
                        }
                    }
                });

                Ok(IpcServerHandle {
                    endpoint: IpcEndpoint::Unix(path.clone()),
                    shutdown_tx,
                    accept_task: Some(accept_task),
                    cleanup_path: Some(path),
                })
            }
            IpcEndpoint::Tcp(addr) => {
                if !addr.ip().is_loopback() {
                    return Err(DaemonError::InvalidConfig(format!(
                        "IPC TCP endpoint must bind to a loopback address, got {addr}"
                    )));
                }
                let listener = TcpListener::bind(addr).await?;
                let bound_addr = listener.local_addr()?;
                let mut accept_shutdown = shutdown_rx;
                let accept_task = tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _ = accept_shutdown.changed() => {
                                if *accept_shutdown.borrow() {
                                    break;
                                }
                            }
                            accepted = listener.accept() => {
                                match accepted {
                                    Ok((stream, _)) => {
                                        let _ = stream.set_nodelay(true);
                                        let h = Arc::clone(&handler);
                                        tokio::spawn(async move {
                                            serve_ipc_stream(stream, h).await;
                                        });
                                    }
                                    Err(err) => {
                                        if *accept_shutdown.borrow() {
                                            break;
                                        }
                                        warn!(error = %err, "tcp ipc accept failed");
                                    }
                                }
                            }
                        }
                    }
                });

                Ok(IpcServerHandle {
                    endpoint: IpcEndpoint::Tcp(bound_addr),
                    shutdown_tx,
                    accept_task: Some(accept_task),
                    #[cfg(unix)]
                    cleanup_path: None,
                })
            }
        }
    }
}

async fn serve_ipc_stream<S>(stream: S, handler: Arc<dyn IpcHandler>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut framed = Framed::new(stream, JsonFrameCodec::<IpcRequest, IpcResponse>::new());
    while let Some(item) = framed.next().await {
        match item {
            Ok(req) => {
                let resp = handler.handle(req).await;
                if let Err(err) = framed.send(resp).await {
                    warn!(error = %err, "failed to send IPC response");
                    break;
                }
            }
            Err(err) => {
                let _ = framed
                    .send(IpcResponse::Error {
                        message: format!("invalid IPC request: {err}"),
                    })
                    .await;
                break;
            }
        }
    }
}

/// Local IPC client used by `tailcable-cli` to communicate with a running daemon.
pub struct IpcClient;

impl IpcClient {
    /// Connects to `endpoint`, sends a single [`IpcRequest`], and returns the [`IpcResponse`].
    pub async fn call(endpoint: &IpcEndpoint, request: IpcRequest) -> Result<IpcResponse> {
        match endpoint {
            #[cfg(unix)]
            IpcEndpoint::Unix(path) => {
                let stream = tokio::net::UnixStream::connect(path).await?;
                call_over_stream(stream, request).await
            }
            IpcEndpoint::Tcp(addr) => {
                let stream = TcpStream::connect(addr).await?;
                let _ = stream.set_nodelay(true);
                call_over_stream(stream, request).await
            }
        }
    }
}

async fn call_over_stream<S>(stream: S, request: IpcRequest) -> Result<IpcResponse>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut framed = Framed::new(stream, JsonFrameCodec::<IpcResponse, IpcRequest>::new());
    framed.send(request).await?;
    framed.next().await.ok_or(DaemonError::IpcClosed)?
}
