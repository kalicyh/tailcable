use bytes::{Bytes, BytesMut};
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::codec::{Decoder, Encoder, LengthDelimitedCodec};

use crate::rpc::{ControlFrame, DataStreamHandshake};
use crate::{ProtoError, CONTROL_PROTOCOL_VERSION};

/// Maximum permitted byte length of a single Control Plane JSON frame (4 MiB).
pub const MAX_CONTROL_FRAME_LEN: usize = 4 * 1024 * 1024;

/// Maximum permitted byte length of a `:32400` Data Plane handshake prelude (16 KiB).
pub const MAX_HANDSHAKE_FRAME_LEN: usize = 16 * 1024;

#[derive(Deserialize)]
struct VersionHeader {
    version: u16,
}

/// Framed big-endian 4-byte length-delimited JSON codec for [`ControlFrame`].
#[derive(Debug)]
pub struct ControlCodec {
    inner: LengthDelimitedCodec,
    max_frame_len: usize,
}

impl Default for ControlCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl ControlCodec {
    /// Creates a `ControlCodec` with the default [`MAX_CONTROL_FRAME_LEN`] limit.
    pub fn new() -> Self {
        Self::with_max_frame_len(MAX_CONTROL_FRAME_LEN)
    }

    /// Creates a `ControlCodec` enforcing a custom maximum frame length in bytes.
    pub fn with_max_frame_len(max_frame_len: usize) -> Self {
        let inner = LengthDelimitedCodec::builder()
            .big_endian()
            .length_field_length(4)
            .max_frame_length(max_frame_len)
            .new_codec();
        Self {
            inner,
            max_frame_len,
        }
    }

    /// Returns the configured maximum frame length in bytes.
    pub const fn max_frame_len(&self) -> usize {
        self.max_frame_len
    }
}

impl Decoder for ControlCodec {
    type Item = ControlFrame;
    type Error = ProtoError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        let Some(payload) = self.inner.decode(src)? else {
            return Ok(None);
        };
        if payload.is_empty() {
            return Err(ProtoError::EmptyFrame);
        }

        // Validate wire protocol version first so version mismatches report a clear
        // UnsupportedVersion error even if a newer version changes request/response fields.
        let header: VersionHeader = serde_json::from_slice(&payload)?;
        if header.version != CONTROL_PROTOCOL_VERSION {
            return Err(ProtoError::UnsupportedVersion {
                found: header.version,
                expected: CONTROL_PROTOCOL_VERSION,
            });
        }

        let frame: ControlFrame = serde_json::from_slice(&payload)?;
        Ok(Some(frame))
    }
}

impl Encoder<ControlFrame> for ControlCodec {
    type Error = ProtoError;

    fn encode(&mut self, item: ControlFrame, dst: &mut BytesMut) -> Result<(), Self::Error> {
        let json = serde_json::to_vec(&item)?;
        if json.len() > self.max_frame_len {
            return Err(ProtoError::FrameTooLarge {
                len: json.len(),
                max: self.max_frame_len,
            });
        }
        self.inner.encode(Bytes::from(json), dst)?;
        Ok(())
    }
}

/// Framed length-delimited JSON codec for [`DataStreamHandshake`].
///
/// Note: When immediately switching the same stream to raw USB/IP v1.1.1 bytes after
/// reading the handshake, prefer [`read_data_handshake`] and [`write_data_handshake`],
/// which read exact byte counts without buffering trailing USB/IP bytes.
#[derive(Debug)]
pub struct DataHandshakeCodec {
    inner: LengthDelimitedCodec,
    max_frame_len: usize,
}

impl Default for DataHandshakeCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl DataHandshakeCodec {
    /// Creates a `DataHandshakeCodec` with the default [`MAX_HANDSHAKE_FRAME_LEN`] limit.
    pub fn new() -> Self {
        Self::with_max_frame_len(MAX_HANDSHAKE_FRAME_LEN)
    }

    /// Creates a `DataHandshakeCodec` with a custom maximum frame length in bytes.
    pub fn with_max_frame_len(max_frame_len: usize) -> Self {
        let inner = LengthDelimitedCodec::builder()
            .big_endian()
            .length_field_length(4)
            .max_frame_length(max_frame_len)
            .new_codec();
        Self {
            inner,
            max_frame_len,
        }
    }
}

impl Decoder for DataHandshakeCodec {
    type Item = DataStreamHandshake;
    type Error = ProtoError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        let Some(payload) = self.inner.decode(src)? else {
            return Ok(None);
        };
        if payload.is_empty() {
            return Err(ProtoError::EmptyFrame);
        }
        let handshake: DataStreamHandshake = serde_json::from_slice(&payload)?;
        handshake.validate()?;
        Ok(Some(handshake))
    }
}

impl Encoder<DataStreamHandshake> for DataHandshakeCodec {
    type Error = ProtoError;

    fn encode(&mut self, item: DataStreamHandshake, dst: &mut BytesMut) -> Result<(), Self::Error> {
        item.validate()?;
        let json = serde_json::to_vec(&item)?;
        if json.len() > self.max_frame_len {
            return Err(ProtoError::FrameTooLarge {
                len: json.len(),
                max: self.max_frame_len,
            });
        }
        self.inner.encode(Bytes::from(json), dst)?;
        Ok(())
    }
}

/// Writes a length-delimited [`DataStreamHandshake`] prelude onto `writer` in a single
/// contiguous write, ready for raw USB/IP v1.1.1 bytes to follow immediately.
pub async fn write_data_handshake<W>(
    writer: &mut W,
    handshake: &DataStreamHandshake,
) -> Result<(), ProtoError>
where
    W: AsyncWrite + Unpin,
{
    handshake.validate()?;
    let json = serde_json::to_vec(handshake)?;
    if json.len() > MAX_HANDSHAKE_FRAME_LEN {
        return Err(ProtoError::FrameTooLarge {
            len: json.len(),
            max: MAX_HANDSHAKE_FRAME_LEN,
        });
    }
    let len_u32 = u32::try_from(json.len()).map_err(|_| ProtoError::FrameTooLarge {
        len: json.len(),
        max: MAX_HANDSHAKE_FRAME_LEN,
    })?;
    let mut buf = Vec::with_capacity(4 + json.len());
    buf.extend_from_slice(&len_u32.to_be_bytes());
    buf.extend_from_slice(&json);
    writer.write_all(&buf).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads an exact length-delimited [`DataStreamHandshake`] prelude from `reader`
/// without reading past the end of the handshake frame, leaving subsequent raw
/// USB/IP v1.1.1 bytes untouched in `reader`.
pub async fn read_data_handshake<R>(reader: &mut R) -> Result<DataStreamHandshake, ProtoError>
where
    R: AsyncRead + Unpin,
{
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 {
        return Err(ProtoError::EmptyFrame);
    }
    if len > MAX_HANDSHAKE_FRAME_LEN {
        return Err(ProtoError::FrameTooLarge {
            len,
            max: MAX_HANDSHAKE_FRAME_LEN,
        });
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    let handshake: DataStreamHandshake = serde_json::from_slice(&payload)?;
    handshake.validate()?;
    Ok(handshake)
}
