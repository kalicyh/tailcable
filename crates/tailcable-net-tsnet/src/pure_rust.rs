//! Placeholder backend for a future pure-Rust Tailscale implementation (e.g. `tailscale-rs`).
//!
//! Enable with `--no-default-features --features pure-rust-tsnet` to compile without
//! invoking the Go toolchain. All runtime methods currently return
//! [`tailcable_net::NetError::Backend`] explaining that the pure-Rust backend is
//! not yet implemented.

use std::net::{IpAddr, SocketAddr};

use async_trait::async_trait;
use tailcable_net::{
    AsyncMeshStream, LinkQuality, MeshConfig, MeshListener, MeshNodeInfo, MeshPeer, MeshStatus,
    MeshTransport, NetError, PeerIdentity, Result as NetResult,
};

const NOT_IMPLEMENTED_MSG: &str =
    "pure-rust-tsnet backend is a reserved stub for future tailscale-rs integration; use default `tsnet-go` feature";

/// Stub [`MeshTransport`] reserved for a future pure-Rust Tailscale stack.
#[derive(Debug, Default, Clone)]
pub struct PureRustTsnetTransport;

impl PureRustTsnetTransport {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl MeshTransport for PureRustTsnetTransport {
    async fn start(&self, _cfg: MeshConfig) -> NetResult<MeshNodeInfo> {
        Err(NetError::Backend(NOT_IMPLEMENTED_MSG.to_string()))
    }

    async fn status(&self) -> NetResult<MeshStatus> {
        Err(NetError::Backend(NOT_IMPLEMENTED_MSG.to_string()))
    }

    async fn peers(&self) -> NetResult<Vec<MeshPeer>> {
        Err(NetError::Backend(NOT_IMPLEMENTED_MSG.to_string()))
    }

    async fn ping(&self, _target_ip: IpAddr) -> NetResult<LinkQuality> {
        Err(NetError::Backend(NOT_IMPLEMENTED_MSG.to_string()))
    }

    async fn listen(&self, _port: u16) -> NetResult<Box<dyn MeshListener>> {
        Err(NetError::Backend(NOT_IMPLEMENTED_MSG.to_string()))
    }

    async fn dial(&self, _peer_addr: &str, _port: u16) -> NetResult<Box<dyn AsyncMeshStream>> {
        Err(NetError::Backend(NOT_IMPLEMENTED_MSG.to_string()))
    }

    async fn whois(&self, _remote_addr: SocketAddr) -> NetResult<PeerIdentity> {
        Err(NetError::Backend(NOT_IMPLEMENTED_MSG.to_string()))
    }

    async fn shutdown(&self) -> NetResult<()> {
        Ok(())
    }
}
