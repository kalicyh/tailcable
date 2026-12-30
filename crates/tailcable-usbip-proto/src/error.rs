use thiserror::Error;

/// Errors produced while encoding or decoding USB/IP v1.1.1 frames.
#[derive(Debug, Error)]
pub enum ProtocolError {
    /// Underlying I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Unexpected USB/IP protocol version (expected `0x0111`).
    #[error("unsupported USB/IP protocol version: 0x{0:04x} (expected 0x0111)")]
    UnsupportedVersion(u16),

    /// Unknown or invalid management opcode.
    #[error("unknown USB/IP management opcode: 0x{0:04x}")]
    UnknownOpCode(u16),

    /// Unexpected management opcode for the current peer role (client vs server).
    #[error("unexpected USB/IP management opcode: 0x{0:04x}")]
    UnexpectedOpCode(u16),

    /// Unknown or invalid URB command code.
    #[error("unknown USB/IP URB command: 0x{0:08x}")]
    UnknownCommand(u32),

    /// Unexpected URB command for the current peer role (client vs server).
    #[error("unexpected USB/IP URB command: 0x{0:08x}")]
    UnexpectedCommand(u32),

    /// Invalid URB transfer direction (must be 0 for OUT or 1 for IN).
    #[error("invalid USB/IP transfer direction: {0}")]
    InvalidDirection(u32),

    /// Invalid frame payload or header length exceeding configured safety limits.
    #[error("transfer buffer length {length} exceeds safety limit {limit}")]
    TransferTooLarge { length: u32, limit: u32 },

    /// ISO packet descriptor count exceeds configured safety limits.
    #[error("ISO packet count {count} exceeds safety limit {limit}")]
    TooManyIsoPackets { count: u32, limit: u32 },

    /// Exported device count in `OP_REP_DEVLIST` exceeds configured safety limits.
    #[error("exported device count {count} exceeds safety limit {limit}")]
    TooManyDevices { count: u32, limit: u32 },

    /// Mismatch between header fields and payload slices during encoding or validation.
    #[error("inconsistent USB/IP frame: {0}")]
    InvalidFrame(String),

    /// Unexpected EOF before a complete frame could be read.
    #[error("unexpected EOF while decoding USB/IP frame")]
    UnexpectedEof,
}
