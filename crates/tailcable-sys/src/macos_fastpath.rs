//! Native zero-VM protocol fast-path helpers for macOS (and Unix hosts).
//!
//! Because macOS restricts third-party kernel/DriverKit virtual USB host
//! controllers (`IOUSBHostControllerInterface`) under SIP, TailCable provides
//! two zero-VM fast paths so macOS users can flash serial MCUs (ESP32, STM32,
//! RP2040) and run native `adb` without booting a Linux Micro-VM:
//!
//! 1. [`SerialPtyFastPath`]: Allocates a raw-mode POSIX PTY pair, publishes a
//!    predictable symlink `/tmp/tailcable-tty-<slot>`, and bridges bytes
//!    full-duplex between the PTY master and a TCP stream (to the remote
//!    TailCable host's serial fast-path endpoint).
//! 2. [`AdbTcpForwarder`]: Listens on `127.0.0.1:<port>` with `TCP_NODELAY`
//!    and forwards raw TCP streams bi-directionally to the remote ADB bridge.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::{Result, SysError};

/// Sanitizes a physical slot identifier into a safe filename component for
/// `/tmp/tailcable-tty-<slot>`.
///
/// Rejects empty strings, path separators, `..`, or control characters to
/// prevent path traversal.
pub fn sanitize_slot_name(slot: &str) -> Result<String> {
    let trimmed = slot.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(SysError::InvalidArgument(format!(
            "invalid slot name length for PTY symlink: {slot:?}"
        )));
    }
    if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
        return Err(SysError::InvalidArgument(format!(
            "slot name must not contain path traversal segments: {slot:?}"
        )));
    }
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else if ch == ':' || ch == '/' || ch == '\\' || ch == ' ' {
            out.push('_');
        } else {
            return Err(SysError::InvalidArgument(format!(
                "unsupported character {ch:?} in slot name {slot:?}"
            )));
        }
    }
    if out.is_empty() || out.starts_with('.') {
        return Err(SysError::InvalidArgument(format!(
            "sanitized slot name cannot be empty or start with '.': {slot:?}"
        )));
    }
    Ok(out)
}

/// Computes the default symlink path `/tmp/tailcable-tty-<slot>` for a given slot.
pub fn default_pty_symlink_path(slot: &str) -> Result<PathBuf> {
    let safe = sanitize_slot_name(slot)?;
    Ok(PathBuf::from(format!("/tmp/tailcable-tty-{safe}")))
}

// ============================================================================
// UART Serial PTY Fast-Path (Unix / macOS)
// ============================================================================

/// Configuration for [`SerialPtyFastPath`].
#[derive(Debug, Clone)]
pub struct SerialPtyConfig {
    /// Physical slot identifier (used to derive `/tmp/tailcable-tty-<slot>` when
    /// `symlink_path` is `None`).
    pub slot_name: String,
    /// Remote or local bridge TCP endpoint carrying raw UART serial bytes.
    pub remote_tcp_addr: SocketAddr,
    /// Optional explicit symlink path (defaults to `/tmp/tailcable-tty-<slot>`).
    pub symlink_path: Option<PathBuf>,
}

/// Active UART serial PTY <-> TCP bridge handle.
///
/// Dropping or calling [`SerialPtyFastPath::stop`] shuts down the bridge task
/// and unlinks the `/tmp/tailcable-tty-<slot>` symlink.
pub struct SerialPtyFastPath {
    symlink_path: PathBuf,
    slave_device_path: PathBuf,
    remote_tcp_addr: SocketAddr,
    shutdown_tx: Option<watch::Sender<bool>>,
    bridge_task: Option<JoinHandle<()>>,
    #[cfg(unix)]
    _slave_keepalive: Option<std::os::unix::io::OwnedFd>,
}

impl std::fmt::Debug for SerialPtyFastPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SerialPtyFastPath")
            .field("symlink_path", &self.symlink_path)
            .field("slave_device_path", &self.slave_device_path)
            .field("remote_tcp_addr", &self.remote_tcp_addr)
            .finish()
    }
}

impl SerialPtyFastPath {
    /// Starts a native POSIX PTY in raw 8N1 mode, creates the symlink, and
    /// bridges PTY I/O bi-directionally with `cfg.remote_tcp_addr`.
    #[cfg(unix)]
    pub async fn start(cfg: SerialPtyConfig) -> Result<Self> {
        use std::ffi::CStr;
        use std::os::unix::fs as unix_fs;
        use std::os::unix::io::{FromRawFd, OwnedFd};

        let symlink_path = match cfg.symlink_path {
            Some(p) => p,
            None => default_pty_symlink_path(&cfg.slot_name)?,
        };

        // Connect TCP upstream first so errors surface immediately without
        // leaving a dangling PTY symlink.
        let tcp_stream = TcpStream::connect(cfg.remote_tcp_addr).await.map_err(|e| {
            SysError::FastPath(format!(
                "failed to connect serial fast-path TCP endpoint {}: {e}",
                cfg.remote_tcp_addr
            ))
        })?;
        let _ = tcp_stream.set_nodelay(true);

        // Allocate POSIX PTY pair via openpty() and put the slave into raw mode
        // so binary flashing protocols (esptool, stm32flash, xmodem) pass through
        // without NL->CRNL translation, echo, or Ctrl-C/Ctrl-D signal handling.
        let (master_fd, slave_fd, slave_path) = {
            let mut master_raw: libc::c_int = -1;
            let mut slave_raw: libc::c_int = -1;
            let mut name_buf = [0 as libc::c_char; 256];

            // SAFETY: openpty writes valid file descriptors into master_raw and
            // slave_raw and NUL-terminated slave TTY path into name_buf on success.
            let rc = unsafe {
                libc::openpty(
                    &mut master_raw,
                    &mut slave_raw,
                    name_buf.as_mut_ptr(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if rc != 0 {
                return Err(SysError::Io(std::io::Error::last_os_error()));
            }

            // SAFETY: master_raw and slave_raw are freshly opened valid FDs.
            let master_owned = unsafe { OwnedFd::from_raw_fd(master_raw) };
            let slave_owned = unsafe { OwnedFd::from_raw_fd(slave_raw) };

            // Ensure FD_CLOEXEC on both ends so child processes never inherit them.
            set_cloexec(master_raw)?;
            set_cloexec(slave_raw)?;

            // Configure slave termios in raw mode (8N1, no echo, no canonical processing).
            configure_raw_termios(slave_raw)?;

            // Set master FD non-blocking for Tokio AsyncFd.
            set_nonblocking(master_raw)?;

            // SAFETY: openpty guarantees NUL-terminated slave path inside name_buf.
            let slave_cstr = unsafe { CStr::from_ptr(name_buf.as_ptr()) };
            let slave_str = slave_cstr
                .to_str()
                .map_err(|e| SysError::FastPath(format!("non-UTF8 PTY slave path: {e}")))?;
            (master_owned, slave_owned, PathBuf::from(slave_str))
        };

        // Atomically replace any stale tailcable symlink at symlink_path.
        if let Ok(meta) = std::fs::symlink_metadata(&symlink_path) {
            if meta.file_type().is_symlink() {
                let _ = std::fs::remove_file(&symlink_path);
            } else {
                return Err(SysError::FastPath(format!(
                    "refusing to overwrite non-symlink path {}",
                    symlink_path.display()
                )));
            }
        }
        unix_fs::symlink(&slave_path, &symlink_path).map_err(|e| {
            SysError::FastPath(format!(
                "failed to create PTY symlink {} -> {}: {e}",
                symlink_path.display(),
                slave_path.display()
            ))
        })?;

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let bridge_task = tokio::spawn(run_pty_tcp_bridge(
            master_fd,
            tcp_stream,
            shutdown_tx.clone(),
            shutdown_rx,
        ));

        debug!(
            symlink = %symlink_path.display(),
            slave = %slave_path.display(),
            remote = %cfg.remote_tcp_addr,
            "started UART serial PTY fast-path"
        );

        Ok(Self {
            symlink_path,
            slave_device_path: slave_path,
            remote_tcp_addr: cfg.remote_tcp_addr,
            shutdown_tx: Some(shutdown_tx),
            bridge_task: Some(bridge_task),
            // Holding one slave FD open prevents macOS kqueue/master from seeing
            // spurious EOF between back-to-back serial tool runs (e.g. esptool
            // reset -> flash -> serial monitor).
            _slave_keepalive: Some(slave_fd),
        })
    }

    /// Non-Unix platforms do not support POSIX PTY symlinks.
    #[cfg(not(unix))]
    pub async fn start(_cfg: SerialPtyConfig) -> Result<Self> {
        Err(SysError::UnsupportedPlatform(
            "POSIX PTY serial fast-path is only supported on macOS and Linux".to_string(),
        ))
    }

    /// Returns the user-facing symlink path (e.g. `/tmp/tailcable-tty-01-1.2`).
    pub fn symlink_path(&self) -> &Path {
        &self.symlink_path
    }

    /// Returns the underlying OS PTY slave device path (e.g. `/dev/ttys012`).
    pub fn slave_device_path(&self) -> &Path {
        &self.slave_device_path
    }

    /// Returns the upstream TCP endpoint being bridged.
    pub fn remote_tcp_addr(&self) -> SocketAddr {
        self.remote_tcp_addr
    }

    /// Gracefully stops the PTY bridge and removes the symlink.
    pub async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.bridge_task.take() {
            let _ = task.await;
        }
        self.cleanup_symlink();
    }

    fn cleanup_symlink(&self) {
        if let Ok(meta) = std::fs::symlink_metadata(&self.symlink_path) {
            if meta.file_type().is_symlink() {
                let _ = std::fs::remove_file(&self.symlink_path);
            }
        }
    }
}

impl Drop for SerialPtyFastPath {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.bridge_task.take() {
            task.abort();
        }
        self.cleanup_symlink();
    }
}

#[cfg(unix)]
fn set_cloexec(fd: libc::c_int) -> Result<()> {
    // SAFETY: fcntl(F_GETFD / F_SETFD) on a valid open FD.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(SysError::Io(std::io::Error::last_os_error()));
    }
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
    if rc < 0 {
        return Err(SysError::Io(std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(unix)]
fn set_nonblocking(fd: libc::c_int) -> Result<()> {
    // SAFETY: fcntl(F_GETFL / F_SETFL) on a valid open FD.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(SysError::Io(std::io::Error::last_os_error()));
    }
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    if rc < 0 {
        return Err(SysError::Io(std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(unix)]
fn configure_raw_termios(fd: libc::c_int) -> Result<()> {
    // SAFETY: termios is POD and initialized by tcgetattr before modification.
    let mut termios: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut termios) } != 0 {
        return Err(SysError::Io(std::io::Error::last_os_error()));
    }
    unsafe { libc::cfmakeraw(&mut termios) };
    termios.c_cflag |= libc::CLOCAL | libc::CREAD;
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &termios) } != 0 {
        return Err(SysError::Io(std::io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(unix)]
async fn wait_shutdown(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

#[cfg(unix)]
async fn run_pty_tcp_bridge(
    master_fd: std::os::unix::io::OwnedFd,
    tcp_stream: TcpStream,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: watch::Receiver<bool>,
) {
    use std::io;
    use std::os::unix::io::AsRawFd;
    use tokio::io::{unix::AsyncFd, AsyncReadExt, AsyncWriteExt};

    // SAFETY: `master_fd` is a valid, open `OwnedFd` whose ownership is moved
    // directly into `AsyncFd`, guaranteeing the descriptor stays open and
    // unchanged for the entire lifetime of `async_master`.
    let async_master = match unsafe { AsyncFd::register(master_fd) } {
        Ok(fd) => Arc::new(fd),
        Err(e) => {
            warn!("failed to register PTY master with Tokio AsyncFd: {e}");
            return;
        }
    };

    let (mut tcp_read, mut tcp_write) = tcp_stream.into_split();

    let master_tx = Arc::clone(&async_master);
    let tx_signal_a = shutdown_tx.clone();
    let mut rx_signal_a = shutdown_rx.clone();

    // Direction 1: TCP -> PTY master (cancellation-aware even if PTY buffer fills).
    let tcp_to_pty = async move {
        let mut tcp_buf = [0u8; 8192];
        loop {
            let read_res = tokio::select! {
                biased;
                _ = wait_shutdown(&mut rx_signal_a) => {
                    debug!("serial PTY fast-path TCP->PTY received shutdown");
                    break;
                }
                res = tcp_read.read(&mut tcp_buf) => res,
            };
            match read_res {
                Ok(0) => {
                    debug!("serial fast-path TCP upstream closed");
                    let _ = tx_signal_a.send(true);
                    break;
                }
                Ok(n) => {
                    match write_all_pty_cancellable(&master_tx, &tcp_buf[..n], &mut rx_signal_a)
                        .await
                    {
                        Ok(true) => {}
                        Ok(false) => {
                            debug!("serial PTY fast-path write cancelled during shutdown");
                            break;
                        }
                        Err(e) => {
                            warn!("PTY master write error: {e}");
                            let _ = tx_signal_a.send(true);
                            break;
                        }
                    }
                }
                Err(e) => {
                    warn!("serial fast-path TCP read error: {e}");
                    let _ = tx_signal_a.send(true);
                    break;
                }
            }
        }
    };

    let master_rx = Arc::clone(&async_master);
    let tx_signal_b = shutdown_tx;
    let mut rx_signal_b = shutdown_rx;

    // Direction 2: PTY master -> TCP (independent full-duplex & cancellation-aware).
    let pty_to_tcp = async move {
        let mut pty_buf = [0u8; 8192];
        loop {
            let ready = tokio::select! {
                biased;
                _ = wait_shutdown(&mut rx_signal_b) => {
                    debug!("serial PTY fast-path PTY->TCP received shutdown");
                    break;
                }
                res = master_rx.readable() => res,
            };
            let mut guard = match ready {
                Ok(g) => g,
                Err(e) => {
                    warn!("PTY AsyncFd readable error: {e}");
                    let _ = tx_signal_b.send(true);
                    break;
                }
            };
            let raw_fd = guard.get_inner().as_raw_fd();
            // SAFETY: non-blocking read into valid stack buffer.
            let n = unsafe { libc::read(raw_fd, pty_buf.as_mut_ptr().cast(), pty_buf.len()) };
            if n > 0 {
                let count = n as usize;
                let write_res = tokio::select! {
                    biased;
                    _ = wait_shutdown(&mut rx_signal_b) => {
                        debug!("serial PTY fast-path TCP write cancelled during shutdown");
                        break;
                    }
                    res = tcp_write.write_all(&pty_buf[..count]) => res,
                };
                if let Err(e) = write_res {
                    warn!("serial fast-path TCP write error: {e}");
                    let _ = tx_signal_b.send(true);
                    break;
                }
            } else if n == 0 {
                guard.clear_ready();
                tokio::select! {
                    biased;
                    _ = wait_shutdown(&mut rx_signal_b) => break,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
                }
            } else {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                } else if err.kind() == io::ErrorKind::WouldBlock {
                    guard.clear_ready();
                } else if err.raw_os_error() == Some(libc::EIO) {
                    // Slave closed momentarily between tool runs.
                    guard.clear_ready();
                    tokio::select! {
                        biased;
                        _ = wait_shutdown(&mut rx_signal_b) => break,
                        _ = tokio::time::sleep(std::time::Duration::from_millis(15)) => {}
                    }
                } else {
                    warn!("PTY master read error: {err}");
                    let _ = tx_signal_b.send(true);
                    break;
                }
            }
        }
    };

    tokio::join!(tcp_to_pty, pty_to_tcp);
}

#[cfg(unix)]
async fn write_all_pty_cancellable(
    async_master: &tokio::io::unix::AsyncFd<std::os::unix::io::OwnedFd>,
    mut data: &[u8],
    shutdown_rx: &mut watch::Receiver<bool>,
) -> std::io::Result<bool> {
    use std::os::unix::io::AsRawFd;

    while !data.is_empty() {
        let mut guard = tokio::select! {
            biased;
            _ = wait_shutdown(shutdown_rx) => return Ok(false),
            res = async_master.writable() => res?,
        };
        let raw_fd = guard.get_inner().as_raw_fd();
        // SAFETY: non-blocking write from valid slice.
        let written = unsafe { libc::write(raw_fd, data.as_ptr().cast(), data.len()) };
        if written > 0 {
            data = &data[written as usize..];
        } else if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "zero-byte write to PTY master",
            ));
        } else {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            } else if err.kind() == std::io::ErrorKind::WouldBlock {
                guard.clear_ready();
            } else {
                return Err(err);
            }
        }
    }
    Ok(true)
}

// ============================================================================
// ADB TCP Fast-Path Forwarder (Zero-VM native `adb` over loopback TCP)
// ============================================================================

/// Configuration for [`AdbTcpForwarder`].
#[derive(Debug, Clone)]
pub struct AdbForwardConfig {
    /// Local loopback listen address (e.g. `127.0.0.1:5555` or `127.0.0.1:0`
    /// for an OS-assigned ephemeral port).
    pub listen_addr: SocketAddr,
    /// Remote or local TailCable ADB bridge target address.
    pub target_addr: SocketAddr,
}

/// Active native ADB loopback TCP forwarder (`127.0.0.1:<port>` <-> target TCP).
#[derive(Debug)]
pub struct AdbTcpForwarder {
    local_addr: SocketAddr,
    target_addr: SocketAddr,
    active_connections: Arc<AtomicUsize>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    accept_task: Option<JoinHandle<()>>,
}

impl AdbTcpForwarder {
    /// Binds a local loopback TCP listener (enforcing loopback-only bind for
    /// safety) and forwards incoming connections bi-directionally to
    /// `cfg.target_addr` with `TCP_NODELAY`.
    pub async fn start(cfg: AdbForwardConfig) -> Result<Self> {
        if !cfg.listen_addr.ip().is_loopback() {
            return Err(SysError::InvalidArgument(format!(
                "ADB fast-path listener must bind to loopback only, refusing {}",
                cfg.listen_addr
            )));
        }

        let listener = TcpListener::bind(cfg.listen_addr).await.map_err(|e| {
            SysError::FastPath(format!(
                "failed to bind ADB fast-path listener on {}: {e}",
                cfg.listen_addr
            ))
        })?;
        let local_addr = listener.local_addr()?;
        let active_connections = Arc::new(AtomicUsize::new(0));
        let active_clone = Arc::clone(&active_connections);
        let target_addr = cfg.target_addr;
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();

        let accept_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        debug!(%local_addr, "ADB TCP forwarder shutting down");
                        break;
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((mut inbound, peer)) => {
                                let _ = inbound.set_nodelay(true);
                                let active = Arc::clone(&active_clone);
                                active.fetch_add(1, Ordering::Relaxed);
                                tokio::spawn(async move {
                                    let _guard = ActiveConnGuard(active);
                                    match TcpStream::connect(target_addr).await {
                                        Ok(mut outbound) => {
                                            let _ = outbound.set_nodelay(true);
                                            if let Err(e) = tokio::io::copy_bidirectional(
                                                &mut inbound,
                                                &mut outbound,
                                            ).await {
                                                debug!(%peer, %target_addr, "ADB forward stream ended: {e}");
                                            }
                                        }
                                        Err(e) => {
                                            warn!(%peer, %target_addr, "ADB fast-path upstream connect failed: {e}");
                                        }
                                    }
                                });
                            }
                            Err(e) => {
                                warn!(%local_addr, "ADB listener accept error: {e}");
                                break;
                            }
                        }
                    }
                }
            }
        });

        debug!(%local_addr, %target_addr, "started ADB TCP fast-path forwarder");

        Ok(Self {
            local_addr,
            target_addr,
            active_connections,
            shutdown_tx: Some(shutdown_tx),
            accept_task: Some(accept_task),
        })
    }

    /// Returns the actual bound local loopback socket address (e.g. for `adb connect`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the remote bridge target address.
    pub fn target_addr(&self) -> SocketAddr {
        self.target_addr
    }

    /// Returns the number of currently active forwarded TCP connections.
    pub fn active_connections(&self) -> usize {
        self.active_connections.load(Ordering::Relaxed)
    }

    /// Stops accepting new connections and shuts down the accept loop.
    pub async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.accept_task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for AdbTcpForwarder {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.accept_task.take() {
            task.abort();
        }
    }
}

struct ActiveConnGuard(Arc<AtomicUsize>);

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn sanitize_slot_name_rejects_traversal_and_special_chars() {
        assert_eq!(sanitize_slot_name("01-1.2").unwrap(), "01-1.2");
        assert_eq!(sanitize_slot_name("1-2:1.0").unwrap(), "1-2_1.0");
        assert!(sanitize_slot_name("").is_err());
        assert!(sanitize_slot_name("..").is_err());
        assert!(sanitize_slot_name("../etc/passwd").is_err());
        assert!(sanitize_slot_name(".hidden").is_err());
        assert!(sanitize_slot_name("slot;rm -rf").is_err());
    }

    #[test]
    fn default_pty_symlink_path_format() {
        let p = default_pty_symlink_path("01-2.3").unwrap();
        assert_eq!(p, PathBuf::from("/tmp/tailcable-tty-01-2.3"));
    }

    #[tokio::test]
    async fn adb_tcp_forwarder_rejects_non_loopback_bind() {
        let err = AdbTcpForwarder::start(AdbForwardConfig {
            listen_addr: "0.0.0.0:0".parse().unwrap(),
            target_addr: "127.0.0.1:5555".parse().unwrap(),
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("loopback"));
    }

    #[tokio::test]
    async fn adb_tcp_forwarder_bidirectional_echo() {
        // Spawn a mock ADB echo server on loopback.
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let (mut sock, _) = upstream.accept().await.unwrap();
            let mut buf = [0u8; 64];
            let n = sock.read(&mut buf).await.unwrap();
            sock.write_all(&buf[..n]).await.unwrap();
        });

        let fwd = AdbTcpForwarder::start(AdbForwardConfig {
            listen_addr: "127.0.0.1:0".parse().unwrap(),
            target_addr: upstream_addr,
        })
        .await
        .unwrap();

        let mut client = TcpStream::connect(fwd.local_addr()).await.unwrap();
        let payload = b"000chost:version";
        client.write_all(payload).await.unwrap();
        let mut echoed = vec![0u8; payload.len()];
        client.read_exact(&mut echoed).await.unwrap();
        assert_eq!(echoed, payload);

        drop(client);
        server_task.await.unwrap();
        fwd.stop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn serial_pty_fastpath_raw_binary_roundtrip_and_cleanup() {
        use std::io::{Read, Write};

        // Spawn a loopback TCP echo server simulating the remote UART host.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let remote_addr = listener.local_addr().unwrap();
        let echo_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 256];
            while let Ok(n) = sock.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if sock.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
        });

        let tmp = tempfile::tempdir().unwrap();
        let link_path = tmp.path().join("tailcable-tty-test0");

        let pty = SerialPtyFastPath::start(SerialPtyConfig {
            slot_name: "test0".to_string(),
            remote_tcp_addr: remote_addr,
            symlink_path: Some(link_path.clone()),
        })
        .await
        .unwrap();

        assert!(link_path.exists());
        assert_eq!(pty.symlink_path(), link_path.as_path());

        // Test binary payload containing NUL, Ctrl-C (0x03), Ctrl-D (0x04),
        // LF (0x0a), CR (0x0d), and 0xff to prove raw mode preserves bytes!
        let binary_payload: Vec<u8> =
            vec![0xC0, 0x00, 0x03, 0x04, 0x0A, 0x0D, 0x55, 0xAA, 0xFF, 0xC0];
        let payload_clone = binary_payload.clone();
        let link_clone = link_path.clone();

        let received = tokio::task::spawn_blocking(move || {
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&link_clone)
                .expect("open PTY slave symlink");
            file.write_all(&payload_clone).expect("write to PTY slave");
            file.flush().expect("flush PTY slave");

            let mut out = vec![0u8; payload_clone.len()];
            file.read_exact(&mut out)
                .expect("read echoed bytes from PTY slave");
            out
        })
        .await
        .unwrap();

        assert_eq!(received, binary_payload);

        pty.stop().await;
        // Symlink must be cleaned up on stop.
        assert!(std::fs::symlink_metadata(&link_path).is_err());
        echo_task.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn serial_pty_fastpath_stop_does_not_hang_when_pty_buffer_full() {
        // Simulate a chatty MCU (e.g. ESP32) flooding >16KB over UART TCP before
        // any local terminal or flashing tool opens the PTY slave.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let remote_addr = listener.local_addr().unwrap();
        let flood_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let flood = vec![b'A'; 16 * 1024];
            let _ = sock.write_all(&flood).await;
            // Hold TCP connection open so bridge does not exit via EOF.
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        });

        let tmp = tempfile::tempdir().unwrap();
        let link_path = tmp.path().join("tailcable-tty-flood0");

        let pty = SerialPtyFastPath::start(SerialPtyConfig {
            slot_name: "flood0".to_string(),
            remote_tcp_addr: remote_addr,
            symlink_path: Some(link_path.clone()),
        })
        .await
        .unwrap();

        // Give the flood task time to saturate the ~1KB macOS PTY buffer.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // Stopping must cancel the blocked PTY write and finish well within 500ms.
        tokio::time::timeout(std::time::Duration::from_millis(500), pty.stop())
            .await
            .expect("SerialPtyFastPath::stop must not hang when PTY write buffer is full");

        assert!(std::fs::symlink_metadata(&link_path).is_err());
        flood_task.abort();
    }
}
