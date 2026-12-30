use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Length in bytes of the per-bridge loopback authentication secret.
pub const BRIDGE_SECRET_LEN: usize = 32;
/// 1-byte OK acknowledgement sent by Go's one-shot dial bridge upon secret verification.
pub const BRIDGE_DIAL_ACK_BYTE: u8 = 0x01;
/// Maximum allowed length for the `remote_addr` UTF-8 string in the listener prelude.
pub const BRIDGE_MAX_ADDR_LEN: usize = 512;
/// Timeout applied to local loopback bridge handshakes to prevent slow-client stalls.
pub const BRIDGE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum BridgeProtoError {
    #[error("loopback bridge handshake timed out")]
    Timeout,
    #[error("loopback bridge secret authentication failed")]
    InvalidSecret,
    #[error("invalid remote_addr length {0} in loopback prelude")]
    InvalidAddrLen(usize),
    #[error("invalid UTF-8 remote_addr in loopback prelude: {0}")]
    InvalidUtf8(#[from] std::string::FromUtf8Error),
    #[error("invalid remote SocketAddr {addr:?}: {source}")]
    InvalidSocketAddr {
        addr: String,
        source: std::net::AddrParseError,
    },
    #[error("unexpected dial bridge ACK byte: 0x{0:02x}")]
    InvalidDialAck(u8),
    #[error("invalid hex secret: {0}")]
    InvalidHexSecret(String),
    #[error("OS CSPRNG error: {0}")]
    Rng(String),
    #[error("loopback I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Generates a fresh 32-byte cryptographically secure random loopback secret.
pub fn generate_secret() -> Result<[u8; BRIDGE_SECRET_LEN], BridgeProtoError> {
    let mut secret = [0u8; BRIDGE_SECRET_LEN];
    getrandom::getrandom(&mut secret).map_err(|e| BridgeProtoError::Rng(e.to_string()))?;
    Ok(secret)
}

/// Encodes a 32-byte secret as lowercase 64-char hex.
pub fn encode_secret_hex(secret: &[u8; BRIDGE_SECRET_LEN]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(BRIDGE_SECRET_LEN * 2);
    for &b in secret {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Decodes a 64-char hex string into a 32-byte secret.
pub fn decode_secret_hex(hex_str: &str) -> Result<[u8; BRIDGE_SECRET_LEN], BridgeProtoError> {
    let trimmed = hex_str.trim();
    if trimmed.len() != BRIDGE_SECRET_LEN * 2 {
        return Err(BridgeProtoError::InvalidHexSecret(format!(
            "expected {} hex chars, got {}",
            BRIDGE_SECRET_LEN * 2,
            trimmed.len()
        )));
    }
    let bytes = trimmed.as_bytes();
    let mut out = [0u8; BRIDGE_SECRET_LEN];
    for i in 0..BRIDGE_SECRET_LEN {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, BridgeProtoError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(BridgeProtoError::InvalidHexSecret(format!(
            "invalid hex byte 0x{b:02x}"
        ))),
    }
}

/// Constant-time equality check for secret authentication.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// Authenticates an incoming loopback bridge connection from Go's tsnet listener
/// and reads the real Tailnet peer `SocketAddr` prelude:
///
/// `[32-byte secret][u16 BE remote_addr_len][remote_addr UTF-8 bytes]`
///
/// Always enables `TCP_NODELAY` on the accepted stream.
pub async fn accept_listener_prelude(
    stream: &mut TcpStream,
    expected_secret: &[u8; BRIDGE_SECRET_LEN],
    timeout: Duration,
) -> Result<SocketAddr, BridgeProtoError> {
    stream.set_nodelay(true)?;

    tokio::time::timeout(timeout, async {
        let mut got_secret = [0u8; BRIDGE_SECRET_LEN];
        stream.read_exact(&mut got_secret).await?;
        if !constant_time_eq(&got_secret, expected_secret) {
            return Err(BridgeProtoError::InvalidSecret);
        }

        let mut len_buf = [0u8; 2];
        stream.read_exact(&mut len_buf).await?;
        let addr_len = u16::from_be_bytes(len_buf) as usize;
        if addr_len == 0 || addr_len > BRIDGE_MAX_ADDR_LEN {
            return Err(BridgeProtoError::InvalidAddrLen(addr_len));
        }

        let mut addr_bytes = vec![0u8; addr_len];
        stream.read_exact(&mut addr_bytes).await?;
        let addr_str = String::from_utf8(addr_bytes)?;
        let remote_addr = addr_str.parse::<SocketAddr>().map_err(|source| {
            BridgeProtoError::InvalidSocketAddr {
                addr: addr_str,
                source,
            }
        })?;

        Ok(remote_addr)
    })
    .await
    .map_err(|_| BridgeProtoError::Timeout)?
}

/// Connects to Go's one-shot dial bridge on loopback, sets `TCP_NODELAY`,
/// authenticates with the 32-byte secret, and waits for the 1-byte `0x01` ACK.
pub async fn connect_dial_bridge(
    local_addr: SocketAddr,
    secret: &[u8; BRIDGE_SECRET_LEN],
    timeout: Duration,
) -> Result<TcpStream, BridgeProtoError> {
    if !local_addr.ip().is_loopback() {
        return Err(BridgeProtoError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("dial bridge address {local_addr} is not loopback"),
        )));
    }

    tokio::time::timeout(timeout, async {
        let mut stream = TcpStream::connect(local_addr).await?;
        stream.set_nodelay(true)?;
        stream.write_all(secret).await?;
        stream.flush().await?;

        let mut ack = [0u8; 1];
        stream.read_exact(&mut ack).await?;
        if ack[0] != BRIDGE_DIAL_ACK_BYTE {
            return Err(BridgeProtoError::InvalidDialAck(ack[0]));
        }
        Ok(stream)
    })
    .await
    .map_err(|_| BridgeProtoError::Timeout)?
}
