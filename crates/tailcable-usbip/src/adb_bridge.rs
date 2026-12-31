//! Pure-Rust Zero-VM USB-ADB ↔ TCP-ADB Bridge.
//!
//! Android's ADB wire protocol on USB Bulk endpoints (`class=0xFF, subclass=0x42, protocol=0x01`)
//! uses the exact same 24-byte little-endian packet header and payload format as ADB over TCP
//! (`adb connect 127.0.0.1:<port>`):
//!
//! ```text
//! struct adb_message {
//!     u32 command;     // LE 4CC: CNXN, AUTH, OPEN, OKAY, CLSE, WRTE, SYNC, STLS
//!     u32 arg0;        // LE
//!     u32 arg1;        // LE
//!     u32 data_length; // LE payload length in bytes (0..=MAX_ADB_DATA_LEN)
//!     u32 data_check;  // LE byte-sum checksum (may be 0 on newer protocol versions)
//!     u32 magic;       // LE command ^ 0xffff_ffff
//! }
//! ```
//!
//! Key USB transport details handled faithfully for real Android devices (Samsung, Pixel, etc.):
//! - Each ADB packet is transmitted on Bulk OUT as two distinct USB transfers: first the 24-byte
//!   header, then (when `data_length > 0`) the payload — matching AOSP `adbd` (`f_ffs`).
//! - Whenever a Bulk OUT payload length is a non-zero multiple of `wMaxPacketSize` (512 or 1024),
//!   an explicit 0-byte Bulk OUT Zero-Length Packet (ZLP) is transmitted immediately after.
//! - Bulk IN reads are ADB-packet-framed (`mps`-aligned header read, then exact `remaining`-capped
//!   aligned payload reads) so devices work cleanly both WITH and WITHOUT trailing IN ZLPs, never
//!   stalling on exact `wMaxPacketSize` packet boundaries.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use nusb::descriptors::TransferType;
use nusb::transfer::{Buffer, Bulk, Direction, In, Out, TransferError};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex, Notify};
use tokio_util::sync::CancellationToken;
use tracing::{debug, trace, warn};

use crate::backend::{align_in_length, should_send_zlp};

/// Standard Android ADB USB interface class (`0xFF`, Vendor-specific).
pub const ADB_INTERFACE_CLASS: u8 = 0xff;
/// Standard Android ADB USB interface subclass (`0x42`).
pub const ADB_INTERFACE_SUBCLASS: u8 = 0x42;
/// Standard Android ADB USB interface protocol (`0x01`).
pub const ADB_INTERFACE_PROTOCOL: u8 = 0x01;

/// Exact wire size of an ADB packet header (6 × `u32` little-endian).
pub const ADB_HEADER_LEN: usize = 24;

/// Maximum ADB payload length accepted per packet (16 MiB) to prevent OOM on malformed frames.
pub const MAX_ADB_DATA_LEN: u32 = 16 * 1024 * 1024;

/// Maximum Bulk IN chunk size requested per USB transfer (64 KiB, exact multiple of 64/512/1024).
const MAX_BULK_IN_CHUNK: usize = 64 * 1024;

/// Maximum pooled Bulk IN buffer capacity retained on [`NusbAdbTransport`].
const MAX_POOLED_IN_CAP: usize = 128 * 1024;

/// Bounded wait when draining cancelled `nusb` transfers.
const CANCEL_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

/// Standard ADB wire command identifiers (4CC little-endian `u32`).
pub mod adb_cmd {
    pub const A_SYNC: u32 = 0x434e_5953; // "SYNC"
    pub const A_CNXN: u32 = 0x4e58_4e43; // "CNXN"
    pub const A_AUTH: u32 = 0x4854_5541; // "AUTH"
    pub const A_OPEN: u32 = 0x4e45_504f; // "OPEN"
    pub const A_OKAY: u32 = 0x5941_4b4f; // "OKAY"
    pub const A_CLSE: u32 = 0x4553_4c43; // "CLSE"
    pub const A_WRTE: u32 = 0x4554_5257; // "WRTE"
    pub const A_STLS: u32 = 0x534c_5453; // "STLS"
}

/// Errors returned by ADB USB-to-TCP bridge operations.
#[derive(Debug, Error)]
pub enum AdbBridgeError {
    /// Target USB device was not found during `nusb` enumeration.
    #[error("ADB USB device '{busid}' ({vid:04x}:{pid:04x}) not found")]
    DeviceNotFound { busid: String, vid: u16, pid: u16 },

    /// Device does not expose an ADB interface (`0xFF/0x42/0x01`) with Bulk IN + Bulk OUT endpoints.
    #[error("USB device does not expose a valid ADB interface (class 0xff/0x42/0x01 with Bulk IN/OUT): {0}")]
    NoAdbInterface(String),

    /// ADB interface is already claimed by another process (most commonly a local `adb` daemon).
    #[error("ADB USB interface {interface} is busy or claimed by another process on the host (most commonly a local adb server); run `adb kill-server` on the host machine and retry ({detail})")]
    InterfaceBusy { interface: u8, detail: String },

    /// Header magic validation failed (`magic != command ^ 0xffff_ffff`).
    #[error("invalid ADB packet magic for command 0x{command:08x}: expected 0x{expected:08x}, got 0x{actual:08x}")]
    InvalidMagic {
        command: u32,
        expected: u32,
        actual: u32,
    },

    /// Header slice was shorter than 24 bytes.
    #[error("truncated ADB packet header: got {0} bytes, need {ADB_HEADER_LEN}")]
    TruncatedHeader(usize),

    /// Packet `data_length` exceeded [`MAX_ADB_DATA_LEN`].
    #[error("ADB packet payload length {length} exceeds maximum allowed {limit} bytes")]
    PayloadTooLarge { length: u32, limit: u32 },

    /// Stream terminated mid-packet (partial header or payload).
    #[error("unexpected EOF mid-ADB packet")]
    UnexpectedEof,

    /// USB device disconnected while bridging.
    #[error("ADB USB device disconnected")]
    Disconnected,

    /// USB endpoint stalled.
    #[error("ADB USB endpoint stalled")]
    Stall,

    /// Transfer was cancelled during shutdown or teardown.
    #[error("ADB USB transfer cancelled")]
    Cancelled,

    /// USB transfer or drain timed out.
    #[error("ADB USB transfer timed out")]
    Timeout,

    /// Underlying USB error.
    #[error("USB error: {0}")]
    Usb(String),

    /// Underlying TCP / stream I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Decoded 24-byte ADB wire packet header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdbPacketHeader {
    pub command: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub data_length: u32,
    pub data_check: u32,
    pub magic: u32,
}

impl AdbPacketHeader {
    /// Construct a valid header for `command` and `payload`, automatically setting
    /// `data_length`, `data_check` (wrapping byte sum), and `magic = command ^ 0xffff_ffff`.
    pub fn new(command: u32, arg0: u32, arg1: u32, payload: &[u8]) -> Self {
        Self {
            command,
            arg0,
            arg1,
            data_length: u32::try_from(payload.len()).unwrap_or(u32::MAX),
            data_check: adb_checksum(payload),
            magic: command ^ 0xffff_ffff,
        }
    }

    /// Encode this header into its 24-byte little-endian wire representation.
    pub fn encode(&self) -> [u8; ADB_HEADER_LEN] {
        encode_header(self)
    }
}

/// Compute the standard ADB payload checksum (wrapping 32-bit sum of all payload bytes).
pub fn adb_checksum(data: &[u8]) -> u32 {
    data.iter()
        .fold(0u32, |acc, &byte| acc.wrapping_add(u32::from(byte)))
}

/// Parse and validate a 24-byte little-endian ADB packet header.
///
/// Enforces `magic == command ^ 0xffff_ffff` and `data_length <= MAX_ADB_DATA_LEN`.
pub fn parse_header(buf: &[u8]) -> Result<AdbPacketHeader, AdbBridgeError> {
    if buf.len() < ADB_HEADER_LEN {
        return Err(AdbBridgeError::TruncatedHeader(buf.len()));
    }
    let command = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let arg0 = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let arg1 = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
    let data_length = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
    let data_check = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
    let magic = u32::from_le_bytes([buf[20], buf[21], buf[22], buf[23]]);

    let expected = command ^ 0xffff_ffff;
    if magic != expected {
        return Err(AdbBridgeError::InvalidMagic {
            command,
            expected,
            actual: magic,
        });
    }
    if data_length > MAX_ADB_DATA_LEN {
        return Err(AdbBridgeError::PayloadTooLarge {
            length: data_length,
            limit: MAX_ADB_DATA_LEN,
        });
    }

    Ok(AdbPacketHeader {
        command,
        arg0,
        arg1,
        data_length,
        data_check,
        magic,
    })
}

/// Encode an [`AdbPacketHeader`] into its 24-byte little-endian wire format.
pub fn encode_header(hdr: &AdbPacketHeader) -> [u8; ADB_HEADER_LEN] {
    let mut out = [0u8; ADB_HEADER_LEN];
    out[0..4].copy_from_slice(&hdr.command.to_le_bytes());
    out[4..8].copy_from_slice(&hdr.arg0.to_le_bytes());
    out[8..12].copy_from_slice(&hdr.arg1.to_le_bytes());
    out[12..16].copy_from_slice(&hdr.data_length.to_le_bytes());
    out[16..20].copy_from_slice(&hdr.data_check.to_le_bytes());
    out[20..24].copy_from_slice(&hdr.magic.to_le_bytes());
    out
}

/// Async abstraction over an Android ADB USB Bulk endpoint pair (Bulk OUT + Bulk IN).
#[async_trait]
pub trait AdbUsbTransport: Send + Sync {
    /// Return the ADB Bulk endpoint `wMaxPacketSize` (typically 512 for USB 2.0 or 1024 for USB 3.0).
    fn max_packet_size(&self) -> usize;

    /// Write a single Bulk OUT transfer to the Android device.
    ///
    /// When `zero_packet` is `true` and `data.len()` is a non-zero multiple of
    /// [`Self::max_packet_size`], the implementation MUST send an explicit 0-byte Bulk OUT ZLP
    /// immediately after the payload transfer.
    async fn bulk_out(
        &self,
        data: Bytes,
        zero_packet: bool,
        cancel: CancellationToken,
    ) -> Result<(), AdbBridgeError>;

    /// Read the next Bulk IN transfer from the Android device (requesting up to `max_len` bytes,
    /// rounded up to a nonzero multiple of [`Self::max_packet_size`] on `nusb`).
    ///
    /// May return empty `Bytes` if the device transmitted a zero-length packet.
    async fn bulk_in(
        &self,
        max_len: usize,
        cancel: CancellationToken,
    ) -> Result<Bytes, AdbBridgeError>;
}

struct PooledAdbBulkIn {
    ep: nusb::Endpoint<Bulk, In>,
    buf_pool: Option<Buffer>,
}

/// Real cross-platform USB ADB transport backed by `nusb 0.2` (macOS IOKit, Linux usbfs, Windows WinUSB).
///
/// Uses independent locks for Bulk OUT and Bulk IN so full-duplex ADB traffic flows concurrently
/// without head-of-line blocking, and releases the USB interface cleanly when dropped.
pub struct NusbAdbTransport {
    _device: nusb::Device,
    _interface: nusb::Interface,
    interface_number: u8,
    max_packet_size: usize,
    ep_out: Mutex<nusb::Endpoint<Bulk, Out>>,
    ep_in: Mutex<PooledAdbBulkIn>,
}

impl NusbAdbTransport {
    /// Open an Android ADB USB device from a live [`nusb::DeviceInfo`], locate its ADB interface
    /// (`0xFF/0x42/0x01`), claim it exclusively, and open its Bulk IN and Bulk OUT endpoints.
    pub async fn open_from_device_info(info: &nusb::DeviceInfo) -> Result<Self, AdbBridgeError> {
        let device = info
            .open()
            .await
            .map_err(|err| map_open_error(err, info.vendor_id(), info.product_id()))?;
        Self::from_open_device(device).await
    }

    /// Claim the ADB interface (`0xFF/0x42/0x01`) on an already-opened [`nusb::Device`].
    pub async fn from_open_device(device: nusb::Device) -> Result<Self, AdbBridgeError> {
        // On macOS, single-interface vendor devices may arrive unconfigured until set_configuration().
        #[cfg(not(target_os = "windows"))]
        if device.active_configuration().is_err() {
            if let Some(first_cfg) = device.configurations().next() {
                let cfg_val = first_cfg.configuration_value();
                debug!(
                    configuration = cfg_val,
                    "device unconfigured on open; selecting first configuration"
                );
                let _ = device.set_configuration(cfg_val).await;
            }
        }

        let cfg = device
            .active_configuration()
            .ok()
            .or_else(|| device.configurations().next())
            .ok_or_else(|| {
                AdbBridgeError::NoAdbInterface("device has no configuration descriptors".into())
            })?;

        let mut found: Option<(u8, u8, u8, u8, usize)> = None;
        for alt in cfg.interface_alt_settings() {
            if alt.class() == ADB_INTERFACE_CLASS
                && alt.subclass() == ADB_INTERFACE_SUBCLASS
                && alt.protocol() == ADB_INTERFACE_PROTOCOL
            {
                let mut bulk_out: Option<(u8, usize)> = None;
                let mut bulk_in: Option<(u8, usize)> = None;
                for ep in alt.endpoints() {
                    if ep.transfer_type() == TransferType::Bulk {
                        match ep.direction() {
                            Direction::Out => {
                                bulk_out.get_or_insert((ep.address(), ep.max_packet_size()));
                            }
                            Direction::In => {
                                bulk_in.get_or_insert((ep.address(), ep.max_packet_size()));
                            }
                        }
                    }
                }
                if let (Some((out_addr, out_mps)), Some((in_addr, in_mps))) = (bulk_out, bulk_in) {
                    let mps = out_mps.min(in_mps).max(64);
                    found = Some((
                        alt.interface_number(),
                        alt.alternate_setting(),
                        out_addr,
                        in_addr,
                        mps,
                    ));
                    break;
                }
            }
        }

        let (iface_num, alt_setting, out_addr, in_addr, mps) = found.ok_or_else(|| {
            AdbBridgeError::NoAdbInterface(
                "no interface with class=0xff, subclass=0x42, protocol=0x01 and Bulk IN/OUT endpoints"
                    .into(),
            )
        })?;

        let interface = match device.detach_and_claim_interface(iface_num).await {
            Ok(i) => i,
            Err(err) => {
                if is_busy_error(&err) {
                    return Err(AdbBridgeError::InterfaceBusy {
                        interface: iface_num,
                        detail: err.to_string(),
                    });
                }
                device
                    .claim_interface(iface_num)
                    .await
                    .map_err(|claim_err| {
                        if is_busy_error(&claim_err) {
                            AdbBridgeError::InterfaceBusy {
                                interface: iface_num,
                                detail: claim_err.to_string(),
                            }
                        } else {
                            AdbBridgeError::Usb(format!(
                                "failed to claim ADB interface {iface_num}: {claim_err}"
                            ))
                        }
                    })?
            }
        };

        if alt_setting != 0 && interface.get_alt_setting() != alt_setting {
            interface
                .set_alt_setting(alt_setting)
                .await
                .map_err(|err| {
                    AdbBridgeError::Usb(format!(
                        "failed to select alt setting {alt_setting} on ADB interface {iface_num}: {err}"
                    ))
                })?;
        }

        let ep_out = interface.endpoint::<Bulk, Out>(out_addr).map_err(|err| {
            AdbBridgeError::Usb(format!("failed to open Bulk OUT 0x{out_addr:02x}: {err}"))
        })?;
        let ep_in = interface.endpoint::<Bulk, In>(in_addr).map_err(|err| {
            AdbBridgeError::Usb(format!("failed to open Bulk IN 0x{in_addr:02x}: {err}"))
        })?;

        let actual_mps = match (ep_out.max_packet_size(), ep_in.max_packet_size()) {
            (0, 0) => mps,
            (o, 0) => o,
            (0, i) => i,
            (o, i) => o.min(i),
        };
        debug!(
            interface = iface_num,
            ep_out = format_args!("0x{out_addr:02x}"),
            ep_in = format_args!("0x{in_addr:02x}"),
            max_packet_size = actual_mps,
            "opened native USB ADB transport via nusb"
        );

        Ok(Self {
            _device: device,
            _interface: interface,
            interface_number: iface_num,
            max_packet_size: actual_mps,
            ep_out: Mutex::new(ep_out),
            ep_in: Mutex::new(PooledAdbBulkIn {
                ep: ep_in,
                buf_pool: None,
            }),
        })
    }

    /// Return the claimed USB interface number.
    pub const fn interface_number(&self) -> u8 {
        self.interface_number
    }
}

#[async_trait]
impl AdbUsbTransport for NusbAdbTransport {
    fn max_packet_size(&self) -> usize {
        self.max_packet_size
    }

    async fn bulk_out(
        &self,
        data: Bytes,
        zero_packet: bool,
        cancel: CancellationToken,
    ) -> Result<(), AdbBridgeError> {
        let mut ep = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AdbBridgeError::Cancelled),
            guard = self.ep_out.lock() => guard,
        };

        drain_stale_pending(&mut ep, None, &cancel).await?;

        let payload_len = data.len();
        let mps = if ep.max_packet_size() > 0 {
            ep.max_packet_size()
        } else {
            self.max_packet_size
        };
        let need_zlp = should_send_zlp(payload_len, mps, zero_packet);

        ep.submit(Buffer::from(data.to_vec()));
        let comp = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                cancel_and_drain(&mut ep, None).await;
                return Err(AdbBridgeError::Cancelled);
            }
            comp = ep.next_complete() => comp,
        };
        comp.status.map_err(map_transfer_error)?;

        if need_zlp && comp.actual_len == payload_len {
            trace!(
                ep = format_args!("0x{:02x}", ep.endpoint_address()),
                payload_len,
                mps,
                "sending trailing 0-byte ADB Bulk OUT ZLP"
            );
            ep.submit(Buffer::from(Vec::<u8>::new()));
            let zlp_comp = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    cancel_and_drain(&mut ep, None).await;
                    return Err(AdbBridgeError::Cancelled);
                }
                comp = ep.next_complete() => comp,
            };
            zlp_comp.status.map_err(map_transfer_error)?;
        }

        Ok(())
    }

    async fn bulk_in(
        &self,
        max_len: usize,
        cancel: CancellationToken,
    ) -> Result<Bytes, AdbBridgeError> {
        let mut pooled = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AdbBridgeError::Cancelled),
            guard = self.ep_in.lock() => guard,
        };

        let PooledAdbBulkIn { ep, buf_pool } = &mut *pooled;
        drain_stale_pending(ep, Some(buf_pool), &cancel).await?;

        let mps = ep.max_packet_size().max(1);
        let aligned_len = align_in_length(max_len.max(1), mps);
        let buf = match buf_pool.take() {
            Some(mut b) if b.capacity() >= aligned_len => {
                b.clear();
                b.set_requested_len(aligned_len);
                b
            }
            _ => ep.allocate(aligned_len),
        };

        ep.submit(buf);
        let comp = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                cancel_and_drain(ep, Some(buf_pool)).await;
                return Err(AdbBridgeError::Cancelled);
            }
            comp = ep.next_complete() => comp,
        };

        let status = comp.status;
        let actual_len = comp.actual_len;
        let buf = comp.buffer;

        if let Err(err) = status {
            if buf.capacity() <= MAX_POOLED_IN_CAP {
                *buf_pool = Some(buf);
            }
            return Err(map_transfer_error(err));
        }

        let bytes = if buf.capacity() <= MAX_POOLED_IN_CAP {
            let out = Bytes::copy_from_slice(&buf[..actual_len]);
            *buf_pool = Some(buf);
            out
        } else {
            let mut vec = buf.into_vec();
            vec.truncate(actual_len);
            Bytes::from(vec)
        };

        Ok(bytes)
    }
}

fn format_adb_device_busid(raw_bus_id: &str, port_chain: &[u8]) -> String {
    let norm_bus = tailcable_proto::normalize_bus_id(raw_bus_id);
    let chain = port_chain
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(".");
    if chain.is_empty() {
        norm_bus
    } else {
        format!("{norm_bus}-{chain}")
    }
}

fn format_raw_device_busid(raw_bus_id: &str, port_chain: &[u8]) -> String {
    let chain = port_chain
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(".");
    if chain.is_empty() {
        raw_bus_id.to_string()
    } else {
        format!("{raw_bus_id}-{chain}")
    }
}

/// Convenience helper that locates a live Android ADB device via `nusb::list_devices()` matching
/// `busid` + `vid:pid` (with safe fallback matching when `busid` formatting differs across OSes)
/// and opens it as an [`AdbUsbTransport`].
pub async fn open_adb_device_by_busid(
    busid: &str,
    vid: u16,
    pid: u16,
) -> Result<Arc<dyn AdbUsbTransport>, AdbBridgeError> {
    let devices: Vec<nusb::DeviceInfo> = nusb::list_devices()
        .await
        .map_err(|err| AdbBridgeError::Usb(format!("nusb::list_devices failed: {err}")))?
        .collect();

    let has_adb_iface = |d: &nusb::DeviceInfo| {
        d.interfaces().any(|i| {
            i.class() == ADB_INTERFACE_CLASS
                && i.subclass() == ADB_INTERFACE_SUBCLASS
                && i.protocol() == ADB_INTERFACE_PROTOCOL
        })
    };

    let busid_matches = |d: &nusb::DeviceInfo| {
        format_adb_device_busid(d.bus_id(), d.port_chain()) == busid
            || format_raw_device_busid(d.bus_id(), d.port_chain()) == busid
    };

    let vid_pid_matches = |d: &nusb::DeviceInfo| {
        (vid == 0 || d.vendor_id() == vid) && (pid == 0 || d.product_id() == pid)
    };

    // Priority 1: Exact normalized (or raw) busid match + VID:PID match.
    let selected = devices
        .iter()
        .find(|d| busid_matches(d) && vid_pid_matches(d))
        // Priority 2: Exact normalized (or raw) busid match (ignoring VID:PID if 0 or changed).
        .or_else(|| devices.iter().find(|d| busid_matches(d)))
        // Priority 3: VID:PID match exposing an ADB interface (handles OS busid prefix differences).
        .or_else(|| {
            if vid != 0 && pid != 0 {
                devices
                    .iter()
                    .find(|d| d.vendor_id() == vid && d.product_id() == pid && has_adb_iface(d))
            } else {
                None
            }
        })
        // Priority 4: Any VID:PID match (Windows non-composite devices may omit pre-open interfaces).
        .or_else(|| {
            if vid != 0 && pid != 0 {
                devices
                    .iter()
                    .find(|d| d.vendor_id() == vid && d.product_id() == pid)
            } else {
                None
            }
        })
        .ok_or_else(|| AdbBridgeError::DeviceNotFound {
            busid: busid.to_string(),
            vid,
            pid,
        })?;

    let transport = NusbAdbTransport::open_from_device_info(selected).await?;
    Ok(Arc::new(transport) as Arc<dyn AdbUsbTransport>)
}

/// Bridge an ADB TCP/mesh stream full-duplex to a USB [`AdbUsbTransport`].
///
/// - **TCP → USB**: reads exact 24-byte ADB headers (validating `magic == command ^ 0xffff_ffff`
///   and `data_length <= MAX_ADB_DATA_LEN`), writes the 24-byte header to Bulk OUT, and when
///   `data_length > 0` reads exact `data_length` payload bytes and writes them to Bulk OUT with
///   ZLP termination on exact `max_packet_size` boundaries.
/// - **USB → TCP**: reads ADB packets from Bulk IN (packet-framed to prevent stalls on exact
///   `max_packet_size` payloads regardless of whether `adbd` sends trailing IN ZLPs) and streams
///   exact bytes to the TCP/mesh peer.
///
/// Exits cleanly with `Ok(())` when the TCP peer closes the connection on a packet boundary,
/// cancelling and draining the opposite direction before returning so the USB interface can be
/// released or immediately reused by the next `adb connect`.
pub async fn bridge_adb_stream<S>(
    usb: Arc<dyn AdbUsbTransport>,
    stream: S,
) -> Result<(), AdbBridgeError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    bridge_adb_stream_cancellable(usb, stream, CancellationToken::new()).await
}

/// Same as [`bridge_adb_stream`], with an external [`CancellationToken`] for graceful shutdown.
pub async fn bridge_adb_stream_cancellable<S>(
    usb: Arc<dyn AdbUsbTransport>,
    stream: S,
    shutdown: CancellationToken,
) -> Result<(), AdbBridgeError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut tcp_read, mut tcp_write) = tokio::io::split(stream);
    let cancel = shutdown.child_token();

    let usb_out = Arc::clone(&usb);
    let cancel_out = cancel.clone();
    let tcp_to_usb = async move {
        let mut hdr_buf = [0u8; ADB_HEADER_LEN];
        loop {
            let got_header = tokio::select! {
                biased;
                _ = cancel_out.cancelled() => return Ok(()),
                res = read_header_or_clean_eof(&mut tcp_read, &mut hdr_buf) => res?,
            };
            if !got_header {
                debug!("ADB TCP peer closed connection cleanly");
                cancel_out.cancel();
                return Ok(());
            }

            let hdr = match parse_header(&hdr_buf) {
                Ok(h) => h,
                Err(err) => {
                    cancel_out.cancel();
                    return Err(err);
                }
            };

            // Transfer #1: 24-byte ADB header on Bulk OUT.
            if let Err(err) = usb_out
                .bulk_out(Bytes::copy_from_slice(&hdr_buf), false, cancel_out.clone())
                .await
            {
                let was_cancelled = cancel_out.is_cancelled();
                cancel_out.cancel();
                return if matches!(err, AdbBridgeError::Cancelled) && was_cancelled {
                    Ok(())
                } else {
                    Err(err)
                };
            }

            // Transfer #2: payload (if any) on Bulk OUT with ZLP enforcement on max_packet_size multiples.
            if hdr.data_length > 0 {
                let mut payload = vec![0u8; hdr.data_length as usize];
                let read_res = tokio::select! {
                    biased;
                    _ = cancel_out.cancelled() => return Ok(()),
                    res = read_exact_payload(&mut tcp_read, &mut payload) => res,
                };
                if let Err(err) = read_res {
                    cancel_out.cancel();
                    return Err(err);
                }
                if let Err(err) = usb_out
                    .bulk_out(Bytes::from(payload), true, cancel_out.clone())
                    .await
                {
                    let was_cancelled = cancel_out.is_cancelled();
                    cancel_out.cancel();
                    return if matches!(err, AdbBridgeError::Cancelled) && was_cancelled {
                        Ok(())
                    } else {
                        Err(err)
                    };
                }
            }
        }
    };

    let usb_in = Arc::clone(&usb);
    let cancel_in = cancel.clone();
    let usb_to_tcp = async move {
        let mps = usb_in.max_packet_size().max(64);
        let mut rx_buf = BytesMut::with_capacity(MAX_BULK_IN_CHUNK);

        loop {
            if cancel_in.is_cancelled() {
                break;
            }

            // Read 24-byte ADB header from USB Bulk IN (skipping any stray 0-byte ZLPs).
            while rx_buf.len() < ADB_HEADER_LEN {
                let chunk = match usb_in.bulk_in(mps, cancel_in.clone()).await {
                    Ok(c) => c,
                    Err(AdbBridgeError::Cancelled) if cancel_in.is_cancelled() => {
                        return Ok(());
                    }
                    Err(err) => {
                        cancel_in.cancel();
                        return Err(err);
                    }
                };
                if chunk.is_empty() {
                    // Trailing ZLP from previous exact-multiple packet; ignore cleanly.
                    continue;
                }
                rx_buf.extend_from_slice(&chunk);
            }

            let hdr_bytes = rx_buf.split_to(ADB_HEADER_LEN);
            let hdr = match parse_header(&hdr_bytes) {
                Ok(h) => h,
                Err(err) => {
                    cancel_in.cancel();
                    return Err(err);
                }
            };

            if let Err(err) = write_all_cancellable(&mut tcp_write, &hdr_bytes, &cancel_in).await {
                cancel_in.cancel();
                return if matches!(err, AdbBridgeError::Cancelled) {
                    Ok(())
                } else {
                    Err(err)
                };
            }

            let mut remaining = hdr.data_length as usize;
            while remaining > 0 {
                if !rx_buf.is_empty() {
                    let take = remaining.min(rx_buf.len());
                    let piece = rx_buf.split_to(take);
                    if let Err(err) =
                        write_all_cancellable(&mut tcp_write, &piece, &cancel_in).await
                    {
                        cancel_in.cancel();
                        return if matches!(err, AdbBridgeError::Cancelled) {
                            Ok(())
                        } else {
                            Err(err)
                        };
                    }
                    remaining -= take;
                    continue;
                }

                let req_len = remaining.min(MAX_BULK_IN_CHUNK);
                let chunk = match usb_in.bulk_in(req_len, cancel_in.clone()).await {
                    Ok(c) => c,
                    Err(AdbBridgeError::Cancelled) if cancel_in.is_cancelled() => {
                        return Ok(());
                    }
                    Err(err) => {
                        cancel_in.cancel();
                        return Err(err);
                    }
                };
                if chunk.is_empty() {
                    continue;
                }

                if chunk.len() <= remaining {
                    if let Err(err) =
                        write_all_cancellable(&mut tcp_write, &chunk, &cancel_in).await
                    {
                        cancel_in.cancel();
                        return if matches!(err, AdbBridgeError::Cancelled) {
                            Ok(())
                        } else {
                            Err(err)
                        };
                    }
                    remaining -= chunk.len();
                } else {
                    let (now, extra) = chunk.split_at(remaining);
                    if let Err(err) = write_all_cancellable(&mut tcp_write, now, &cancel_in).await {
                        cancel_in.cancel();
                        return if matches!(err, AdbBridgeError::Cancelled) {
                            Ok(())
                        } else {
                            Err(err)
                        };
                    }
                    rx_buf.extend_from_slice(extra);
                    remaining = 0;
                }
            }

            if let Err(err) = flush_cancellable(&mut tcp_write, &cancel_in).await {
                cancel_in.cancel();
                return if matches!(err, AdbBridgeError::Cancelled) {
                    Ok(())
                } else {
                    Err(err)
                };
            }
        }

        let _ = tcp_write.shutdown().await;
        Ok(())
    };

    let (res_out, res_in) = tokio::join!(tcp_to_usb, usb_to_tcp);
    res_out?;
    res_in?;
    Ok(())
}

/// Read an exact 24-byte ADB header from `reader`.
///
/// Returns `Ok(false)` on clean EOF at byte 0, `Ok(true)` when all 24 bytes are read,
/// or `Err(AdbBridgeError::UnexpectedEof)` if EOF occurs mid-header.
async fn read_header_or_clean_eof<R: AsyncRead + Unpin>(
    reader: &mut R,
    dst: &mut [u8; ADB_HEADER_LEN],
) -> Result<bool, AdbBridgeError> {
    let mut filled = 0usize;
    while filled < ADB_HEADER_LEN {
        let n = reader.read(&mut dst[filled..]).await?;
        if n == 0 {
            return if filled == 0 {
                Ok(false)
            } else {
                Err(AdbBridgeError::UnexpectedEof)
            };
        }
        filled += n;
    }
    Ok(true)
}

async fn read_exact_payload<R: AsyncRead + Unpin>(
    reader: &mut R,
    dst: &mut [u8],
) -> Result<(), AdbBridgeError> {
    match reader.read_exact(dst).await {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => {
            Err(AdbBridgeError::UnexpectedEof)
        }
        Err(err) => Err(AdbBridgeError::Io(err)),
    }
}

async fn write_all_cancellable<W: AsyncWrite + Unpin>(
    writer: &mut W,
    data: &[u8],
    cancel: &CancellationToken,
) -> Result<(), AdbBridgeError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AdbBridgeError::Cancelled),
        res = writer.write_all(data) => res.map_err(AdbBridgeError::Io),
    }
}

async fn flush_cancellable<W: AsyncWrite + Unpin>(
    writer: &mut W,
    cancel: &CancellationToken,
) -> Result<(), AdbBridgeError> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AdbBridgeError::Cancelled),
        res = writer.flush() => res.map_err(AdbBridgeError::Io),
    }
}

async fn drain_stale_pending<
    EpType: nusb::transfer::BulkOrInterrupt,
    Dir: nusb::transfer::EndpointDirection,
>(
    ep: &mut nusb::Endpoint<EpType, Dir>,
    mut pool: Option<&mut Option<Buffer>>,
    cancel: &CancellationToken,
) -> Result<(), AdbBridgeError> {
    if ep.pending() == 0 {
        return Ok(());
    }
    warn!(
        ep = format_args!("0x{:02x}", ep.endpoint_address()),
        pending = ep.pending(),
        "draining stale pending ADB USB transfers before submitting new transfer"
    );
    ep.cancel_all();
    let deadline = tokio::time::Instant::now() + CANCEL_DRAIN_TIMEOUT;
    while ep.pending() > 0 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(AdbBridgeError::Timeout);
        }
        let comp = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AdbBridgeError::Cancelled),
            res = tokio::time::timeout(remaining, ep.next_complete()) => match res {
                Ok(c) => c,
                Err(_) => return Err(AdbBridgeError::Timeout),
            },
        };
        if let Some(ref mut p) = pool {
            if comp.buffer.capacity() <= MAX_POOLED_IN_CAP {
                **p = Some(comp.buffer);
            }
        }
    }
    Ok(())
}

async fn cancel_and_drain<
    EpType: nusb::transfer::BulkOrInterrupt,
    Dir: nusb::transfer::EndpointDirection,
>(
    ep: &mut nusb::Endpoint<EpType, Dir>,
    mut pool: Option<&mut Option<Buffer>>,
) {
    ep.cancel_all();
    let deadline = tokio::time::Instant::now() + CANCEL_DRAIN_TIMEOUT;
    while ep.pending() > 0 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, ep.next_complete()).await {
            Ok(comp) => {
                if let Some(ref mut p) = pool {
                    if comp.buffer.capacity() <= MAX_POOLED_IN_CAP {
                        **p = Some(comp.buffer);
                    }
                }
            }
            Err(_) => break,
        }
    }
}

fn is_busy_error(err: &nusb::Error) -> bool {
    if matches!(
        err.kind(),
        nusb::ErrorKind::Busy | nusb::ErrorKind::PermissionDenied
    ) {
        return true;
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("exclusive")
        || msg.contains("busy")
        || msg.contains("in use")
        || msg.contains("sharing violation")
}

fn map_open_error(err: nusb::Error, vid: u16, pid: u16) -> AdbBridgeError {
    if is_busy_error(&err) {
        return AdbBridgeError::InterfaceBusy {
            interface: 0,
            detail: format!("device {vid:04x}:{pid:04x}: {err}"),
        };
    }
    if err.kind() == nusb::ErrorKind::Disconnected {
        return AdbBridgeError::Disconnected;
    }
    AdbBridgeError::Usb(format!("failed to open device {vid:04x}:{pid:04x}: {err}"))
}

fn map_transfer_error(err: TransferError) -> AdbBridgeError {
    match err {
        TransferError::Cancelled => AdbBridgeError::Cancelled,
        TransferError::Stall => AdbBridgeError::Stall,
        TransferError::Disconnected => AdbBridgeError::Disconnected,
        TransferError::Fault => AdbBridgeError::Usb("USB hardware/protocol fault".into()),
        TransferError::InvalidArgument => {
            AdbBridgeError::Usb("invalid USB transfer argument".into())
        }
        TransferError::Unknown(code) => {
            AdbBridgeError::Usb(format!("OS USB transfer error code 0x{code:08x}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Public Mock ADB USB Transport for unit & daemon integration tests
// ---------------------------------------------------------------------------

/// Recorded Bulk OUT transfer observed by [`MockAdbUsbTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockAdbOutTransfer {
    pub data: Bytes,
    pub zero_packet_flag: bool,
    pub zlp_sent: bool,
}

struct MockAdbState {
    /// Raw Bulk OUT transfers received (header & payload arrive as separate USB transfers!).
    out_transfers: Vec<MockAdbOutTransfer>,
    /// Pending Bulk OUT header waiting for its payload (when `data_length > 0`).
    pending_out_header: Option<AdbPacketHeader>,
    /// Queued Bulk IN USB transfers waiting to be read by the bridge.
    in_transfers: VecDeque<Bytes>,
    /// Last received `A_WRTE` payload for test assertions.
    received_writes: Vec<Bytes>,
    /// Optional trailing ZLP emission on exact `max_packet_size` IN transfers.
    emit_in_zlp: bool,
}

/// Deterministic mock [`AdbUsbTransport`] simulating an Android `adbd` USB gadget.
///
/// Automatically responds to:
/// - `A_CNXN` -> replies with `A_CNXN` (`"device::ro.product.model=TailCableMock;\0"`)
/// - `A_OPEN` -> replies with `A_OKAY(local_id=1, remote_id=arg0)`
/// - `A_WRTE` -> records payload, replies with `A_OKAY(1, arg0)` AND echoes the payload back in
///   an `A_WRTE(1, arg0, payload)` packet so callers can verify full round-trip + ZLP boundaries!
/// - `A_CLSE` -> replies with `A_CLSE(1, arg0)`
pub struct MockAdbUsbTransport {
    max_packet_size: usize,
    disconnected: AtomicBool,
    zlp_sent_count: AtomicUsize,
    state: StdMutex<MockAdbState>,
    in_notify: Notify,
}

impl MockAdbUsbTransport {
    /// Create a new mock ADB USB transport with the given `max_packet_size` (e.g. `512` or `1024`).
    pub fn new(max_packet_size: usize) -> Arc<Self> {
        Arc::new(Self {
            max_packet_size: max_packet_size.max(64),
            disconnected: AtomicBool::new(false),
            zlp_sent_count: AtomicUsize::new(0),
            state: StdMutex::new(MockAdbState {
                out_transfers: Vec::new(),
                pending_out_header: None,
                in_transfers: VecDeque::new(),
                received_writes: Vec::new(),
                emit_in_zlp: false,
            }),
            in_notify: Notify::new(),
        })
    }

    /// Configure whether the mock gadget appends an explicit 0-byte Bulk IN ZLP after IN payloads
    /// whose length is a non-zero multiple of `max_packet_size`.
    pub fn set_emit_in_zlp(&self, enabled: bool) {
        self.state.lock().expect("mock adb lock").emit_in_zlp = enabled;
    }

    /// Simulate USB cable disconnect, waking any blocked Bulk IN readers.
    pub fn disconnect(&self) {
        self.disconnected.store(true, Ordering::SeqCst);
        self.in_notify.notify_waiters();
    }

    /// Number of trailing Bulk OUT ZLPs observed.
    pub fn zlp_sent_count(&self) -> usize {
        self.zlp_sent_count.load(Ordering::SeqCst)
    }

    /// Return all raw Bulk OUT USB transfers recorded so far.
    pub fn out_transfers(&self) -> Vec<MockAdbOutTransfer> {
        self.state
            .lock()
            .expect("mock adb lock")
            .out_transfers
            .clone()
    }

    /// Return all `A_WRTE` payloads received from the host.
    pub fn received_writes(&self) -> Vec<Bytes> {
        self.state
            .lock()
            .expect("mock adb lock")
            .received_writes
            .clone()
    }

    /// Manually push a raw USB Bulk IN transfer into the mock gadget's IN queue.
    pub fn push_raw_in(&self, chunk: Bytes) {
        self.state
            .lock()
            .expect("mock adb lock")
            .in_transfers
            .push_back(chunk);
        self.in_notify.notify_one();
    }

    fn enqueue_adb_reply(
        state: &mut MockAdbState,
        mps: usize,
        command: u32,
        arg0: u32,
        arg1: u32,
        payload: &[u8],
    ) {
        let hdr = AdbPacketHeader::new(command, arg0, arg1, payload);
        state
            .in_transfers
            .push_back(Bytes::copy_from_slice(&hdr.encode()));
        if !payload.is_empty() {
            state
                .in_transfers
                .push_back(Bytes::copy_from_slice(payload));
            if state.emit_in_zlp && payload.len().is_multiple_of(mps) {
                state.in_transfers.push_back(Bytes::new());
            }
        }
    }

    fn handle_complete_packet(
        &self,
        state: &mut MockAdbState,
        hdr: AdbPacketHeader,
        payload: Bytes,
    ) {
        let mps = self.max_packet_size;
        match hdr.command {
            adb_cmd::A_CNXN => {
                Self::enqueue_adb_reply(
                    state,
                    mps,
                    adb_cmd::A_CNXN,
                    0x0100_0001,
                    1024 * 1024,
                    b"device::ro.product.model=TailCableMock;\0",
                );
            }
            adb_cmd::A_OPEN => {
                Self::enqueue_adb_reply(state, mps, adb_cmd::A_OKAY, 1, hdr.arg0, &[]);
            }
            adb_cmd::A_WRTE => {
                state.received_writes.push(payload.clone());
                Self::enqueue_adb_reply(state, mps, adb_cmd::A_OKAY, 1, hdr.arg0, &[]);
                Self::enqueue_adb_reply(state, mps, adb_cmd::A_WRTE, 1, hdr.arg0, &payload);
            }
            adb_cmd::A_CLSE => {
                Self::enqueue_adb_reply(state, mps, adb_cmd::A_CLSE, 1, hdr.arg0, &[]);
            }
            _ => {}
        }
    }
}

#[async_trait]
impl AdbUsbTransport for MockAdbUsbTransport {
    fn max_packet_size(&self) -> usize {
        self.max_packet_size
    }

    async fn bulk_out(
        &self,
        data: Bytes,
        zero_packet: bool,
        cancel: CancellationToken,
    ) -> Result<(), AdbBridgeError> {
        if cancel.is_cancelled() {
            return Err(AdbBridgeError::Cancelled);
        }
        if self.disconnected.load(Ordering::SeqCst) {
            return Err(AdbBridgeError::Disconnected);
        }

        let zlp_sent = should_send_zlp(data.len(), self.max_packet_size, zero_packet);
        if zlp_sent {
            self.zlp_sent_count.fetch_add(1, Ordering::SeqCst);
        }

        let mut woke_in = false;
        {
            let mut guard = self.state.lock().expect("mock adb lock");
            guard.out_transfers.push(MockAdbOutTransfer {
                data: data.clone(),
                zero_packet_flag: zero_packet,
                zlp_sent,
            });

            if let Some(pending_hdr) = guard.pending_out_header.take() {
                self.handle_complete_packet(&mut guard, pending_hdr, data);
                woke_in = true;
            } else {
                let hdr = parse_header(&data)?;
                if hdr.data_length == 0 {
                    self.handle_complete_packet(&mut guard, hdr, Bytes::new());
                    woke_in = true;
                } else {
                    guard.pending_out_header = Some(hdr);
                }
            }
        }

        if woke_in {
            self.in_notify.notify_waiters();
        }
        Ok(())
    }

    async fn bulk_in(
        &self,
        max_len: usize,
        cancel: CancellationToken,
    ) -> Result<Bytes, AdbBridgeError> {
        let aligned_max = align_in_length(max_len.max(1), self.max_packet_size);
        loop {
            if self.disconnected.load(Ordering::SeqCst) {
                return Err(AdbBridgeError::Disconnected);
            }
            if cancel.is_cancelled() {
                return Err(AdbBridgeError::Cancelled);
            }

            let notified = self.in_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut guard = self.state.lock().expect("mock adb lock");
                if let Some(mut chunk) = guard.in_transfers.pop_front() {
                    if chunk.len() > aligned_max {
                        let rest = chunk.split_off(aligned_max);
                        guard.in_transfers.push_front(rest);
                    }
                    return Ok(chunk);
                }
            }
            if self.disconnected.load(Ordering::SeqCst) {
                return Err(AdbBridgeError::Disconnected);
            }

            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AdbBridgeError::Cancelled),
                _ = &mut notified => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn write_adb_packet<W: AsyncWrite + Unpin>(
        writer: &mut W,
        command: u32,
        arg0: u32,
        arg1: u32,
        payload: &[u8],
    ) {
        let hdr = AdbPacketHeader::new(command, arg0, arg1, payload);
        writer.write_all(&hdr.encode()).await.unwrap();
        if !payload.is_empty() {
            writer.write_all(payload).await.unwrap();
        }
        writer.flush().await.unwrap();
    }

    async fn read_adb_packet<R: AsyncRead + Unpin>(reader: &mut R) -> (AdbPacketHeader, Vec<u8>) {
        let mut hdr_buf = [0u8; ADB_HEADER_LEN];
        reader.read_exact(&mut hdr_buf).await.unwrap();
        let hdr = parse_header(&hdr_buf).unwrap();
        let mut payload = vec![0u8; hdr.data_length as usize];
        if hdr.data_length > 0 {
            reader.read_exact(&mut payload).await.unwrap();
        }
        (hdr, payload)
    }

    #[test]
    fn header_parse_encode_and_validation() {
        let payload = b"host::features=stat_v2,shell_v2\0";
        let hdr = AdbPacketHeader::new(adb_cmd::A_CNXN, 0x0100_0001, 1024 * 1024, payload);
        assert_eq!(hdr.data_length, payload.len() as u32);
        assert_eq!(hdr.magic, adb_cmd::A_CNXN ^ 0xffff_ffff);
        assert_eq!(hdr.data_check, adb_checksum(payload));

        let raw = encode_header(&hdr);
        assert_eq!(raw.len(), ADB_HEADER_LEN);
        assert_eq!(parse_header(&raw).unwrap(), hdr);

        // Truncated header rejected
        assert!(matches!(
            parse_header(&raw[..23]),
            Err(AdbBridgeError::TruncatedHeader(23))
        ));

        // Corrupt magic rejected
        let mut bad_magic = raw;
        bad_magic[20] ^= 0xff;
        assert!(matches!(
            parse_header(&bad_magic),
            Err(AdbBridgeError::InvalidMagic { .. })
        ));

        // Oversized data_length (> 16 MiB) rejected to prevent OOM
        let mut huge = raw;
        huge[12..16].copy_from_slice(&(MAX_ADB_DATA_LEN + 1).to_le_bytes());
        assert!(matches!(
            parse_header(&huge),
            Err(AdbBridgeError::PayloadTooLarge { .. })
        ));
    }

    #[tokio::test]
    async fn bridge_cnxn_open_wrte_with_exact_512b_zlp_and_clean_eof() {
        let mock_usb = MockAdbUsbTransport::new(512);
        // Enable IN ZLP as well to verify skipping trailing 0-byte Bulk IN packets.
        mock_usb.set_emit_in_zlp(true);

        let (mut tcp_client, bridge_stream) = tokio::io::duplex(64 * 1024);
        let bridge_usb = Arc::clone(&mock_usb) as Arc<dyn AdbUsbTransport>;
        let bridge_task =
            tokio::spawn(async move { bridge_adb_stream(bridge_usb, bridge_stream).await });

        // 1. CNXN handshake
        write_adb_packet(
            &mut tcp_client,
            adb_cmd::A_CNXN,
            0x0100_0001,
            1024 * 1024,
            b"host::tailcable\0",
        )
        .await;
        let (cnxn_hdr, cnxn_data) = read_adb_packet(&mut tcp_client).await;
        assert_eq!(cnxn_hdr.command, adb_cmd::A_CNXN);
        assert!(std::str::from_utf8(&cnxn_data)
            .unwrap()
            .contains("TailCableMock"));

        // 2. OPEN stream 7 -> receives OKAY(1, 7)
        write_adb_packet(&mut tcp_client, adb_cmd::A_OPEN, 7, 0, b"shell:id\0").await;
        let (open_hdr, open_data) = read_adb_packet(&mut tcp_client).await;
        assert_eq!(open_hdr.command, adb_cmd::A_OKAY);
        assert_eq!(open_hdr.arg0, 1);
        assert_eq!(open_hdr.arg1, 7);
        assert!(open_data.is_empty());

        // 3. WRTE with exact 512-byte payload -> MUST trigger ZLP on Bulk OUT and round-trip cleanly!
        let payload_512 = vec![0x5a; 512];
        write_adb_packet(&mut tcp_client, adb_cmd::A_WRTE, 7, 1, &payload_512).await;

        let (okay_hdr, _) = read_adb_packet(&mut tcp_client).await;
        assert_eq!(okay_hdr.command, adb_cmd::A_OKAY);
        let (echo_hdr, echo_data) = read_adb_packet(&mut tcp_client).await;
        assert_eq!(echo_hdr.command, adb_cmd::A_WRTE);
        assert_eq!(echo_data, payload_512);
        assert_eq!(
            mock_usb.zlp_sent_count(),
            1,
            "exact 512B ADB WRTE payload must trigger trailing Bulk OUT ZLP"
        );

        // Verify header and payload were transmitted as SEPARATE USB Bulk OUT transfers!
        let outs = mock_usb.out_transfers();
        assert_eq!(outs.len(), 6); // 3 packets * (24B header + payload)
        assert_eq!(outs[4].data.len(), ADB_HEADER_LEN);
        assert!(!outs[4].zlp_sent);
        assert_eq!(outs[5].data.len(), 512);
        assert!(outs[5].zlp_sent);

        // 4. Subsequent WRTE (non-multiple 13B) after IN ZLP works seamlessly (proving IN ZLP skipped!)
        write_adb_packet(&mut tcp_client, adb_cmd::A_WRTE, 7, 1, b"after-in-zlp!").await;
        let (okay2, _) = read_adb_packet(&mut tcp_client).await;
        assert_eq!(okay2.command, adb_cmd::A_OKAY);
        let (echo2, data2) = read_adb_packet(&mut tcp_client).await;
        assert_eq!(echo2.command, adb_cmd::A_WRTE);
        assert_eq!(data2, b"after-in-zlp!");
        assert_eq!(mock_usb.zlp_sent_count(), 1); // unchanged

        // Clean TCP close exits bridge with Ok(())
        tcp_client.shutdown().await.unwrap();
        drop(tcp_client);
        let res = tokio::time::timeout(Duration::from_secs(2), bridge_task)
            .await
            .expect("bridge did not exit on clean EOF")
            .unwrap();
        assert!(res.is_ok(), "expected clean Ok(()) on EOF, got {res:?}");
    }

    #[tokio::test]
    async fn bridge_rejects_invalid_magic_and_stops_cleanly() {
        let mock_usb = MockAdbUsbTransport::new(512);
        let (mut tcp_client, bridge_stream) = tokio::io::duplex(4096);
        let bridge_usb = Arc::clone(&mock_usb) as Arc<dyn AdbUsbTransport>;
        let bridge_task =
            tokio::spawn(async move { bridge_adb_stream(bridge_usb, bridge_stream).await });

        // Send 24 bytes with bogus magic
        let mut corrupt = [0u8; ADB_HEADER_LEN];
        corrupt[0..4].copy_from_slice(&adb_cmd::A_CNXN.to_le_bytes());
        corrupt[20..24].copy_from_slice(&0xdead_beefu32.to_le_bytes());
        tcp_client.write_all(&corrupt).await.unwrap();
        tcp_client.flush().await.unwrap();

        let res = tokio::time::timeout(Duration::from_secs(2), bridge_task)
            .await
            .expect("bridge did not terminate on invalid magic")
            .unwrap();
        assert!(matches!(res, Err(AdbBridgeError::InvalidMagic { .. })));
        assert!(mock_usb.out_transfers().is_empty());
    }

    #[tokio::test]
    async fn bridge_propagates_usb_disconnect_cleanly() {
        let mock_usb = MockAdbUsbTransport::new(512);
        let (mut tcp_client, bridge_stream) = tokio::io::duplex(4096);
        let bridge_usb = Arc::clone(&mock_usb) as Arc<dyn AdbUsbTransport>;
        let bridge_task =
            tokio::spawn(async move { bridge_adb_stream(bridge_usb, bridge_stream).await });

        // Trigger disconnect while USB IN is idle and TCP is open.
        tokio::task::yield_now().await;
        mock_usb.disconnect();

        let res = tokio::time::timeout(Duration::from_secs(2), bridge_task)
            .await
            .expect("bridge did not exit on USB disconnect")
            .unwrap();
        assert!(matches!(res, Err(AdbBridgeError::Disconnected)));

        // TCP side observes EOF once bridge drops its stream half.
        let mut buf = [0u8; 8];
        let n = tcp_client.read(&mut buf).await.unwrap();
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn bridge_large_128k_multi_chunk_transfer_and_external_cancel() {
        let mock_usb = MockAdbUsbTransport::new(1024); // USB 3.0 SuperSpeed 1024B MPS
        let (mut tcp_client, bridge_stream) = tokio::io::duplex(256 * 1024);
        let shutdown = CancellationToken::new();
        let bridge_usb = Arc::clone(&mock_usb) as Arc<dyn AdbUsbTransport>;
        let bridge_shutdown = shutdown.clone();
        let bridge_task = tokio::spawn(async move {
            bridge_adb_stream_cancellable(bridge_usb, bridge_stream, bridge_shutdown).await
        });

        let big_payload: Vec<u8> = (0..(128 * 1024)).map(|i| (i & 0xff) as u8).collect();
        write_adb_packet(&mut tcp_client, adb_cmd::A_WRTE, 3, 1, &big_payload).await;

        let (okay_hdr, _) = read_adb_packet(&mut tcp_client).await;
        assert_eq!(okay_hdr.command, adb_cmd::A_OKAY);
        let (echo_hdr, echo_data) = read_adb_packet(&mut tcp_client).await;
        assert_eq!(echo_hdr.command, adb_cmd::A_WRTE);
        assert_eq!(echo_data, big_payload);
        assert_eq!(mock_usb.zlp_sent_count(), 1);

        // External cancellation shuts down idle bridge promptly with Ok(()).
        shutdown.cancel();
        let res = tokio::time::timeout(Duration::from_secs(2), bridge_task)
            .await
            .expect("bridge did not exit on external cancellation")
            .unwrap();
        assert!(
            res.is_ok(),
            "expected Ok(()) on external cancel, got {res:?}"
        );
    }

    #[tokio::test]
    async fn bridge_reports_unexpected_eof_on_truncated_packet() {
        let mock_usb = MockAdbUsbTransport::new(512);
        let (mut tcp_client, bridge_stream) = tokio::io::duplex(4096);
        let bridge_usb = Arc::clone(&mock_usb) as Arc<dyn AdbUsbTransport>;
        let bridge_task =
            tokio::spawn(async move { bridge_adb_stream(bridge_usb, bridge_stream).await });

        // Write valid header claiming 100 bytes of payload, then only 10 bytes and close.
        let hdr = AdbPacketHeader::new(adb_cmd::A_WRTE, 1, 2, &[0xaa; 100]);
        tcp_client.write_all(&hdr.encode()).await.unwrap();
        tcp_client.write_all(&[0xaa; 10]).await.unwrap();
        tcp_client.shutdown().await.unwrap();
        drop(tcp_client);

        let res = tokio::time::timeout(Duration::from_secs(2), bridge_task)
            .await
            .expect("bridge did not exit on truncated payload")
            .unwrap();
        assert!(matches!(res, Err(AdbBridgeError::UnexpectedEof)));
    }

    #[test]
    fn adb_busid_formatting_normalizes_windows_pnp_and_preserves_unix() {
        let raw_win = "PCIROOT(0)#PCI(1400)#USBROOT(0)";
        let norm_win = tailcable_proto::normalize_bus_id(raw_win);
        let formatted = format_adb_device_busid(raw_win, &[5, 1]);
        assert_eq!(formatted, format!("{norm_win}-5.1"));
        assert!(formatted.len() < 32);
        assert_eq!(format_adb_device_busid(raw_win, &[]), norm_win);
        assert_eq!(format_adb_device_busid("01", &[2]), "01-2");
        assert_eq!(format_adb_device_busid("1", &[3, 1]), "1-3.1");
    }
}
