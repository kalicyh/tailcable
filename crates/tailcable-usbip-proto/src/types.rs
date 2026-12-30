use bitflags::bitflags;
use bytes::Bytes;

/// USB/IP protocol version 1.1.1 (`0x0111`).
pub const USBIP_VERSION: u16 = 0x0111;

/// Exact byte length of the management header (`version`, `opcode`, `status`).
pub const OP_HEADER_LEN: usize = 8;

/// Exact byte length of the NUL-padded sysfs device path field.
pub const PATH_LEN: usize = 256;

/// Exact byte length of the NUL-padded bus ID field.
pub const BUSID_LEN: usize = 32;

/// Exact byte length of `OP_REQ_IMPORT` (8B header + 32B busid).
pub const OP_REQ_IMPORT_LEN: usize = OP_HEADER_LEN + BUSID_LEN;

/// Exact byte length of a serialized `UsbIpDevice` descriptor on the wire.
pub const USBIP_DEVICE_LEN: usize = 312;

/// Exact byte length of a serialized `UsbIpInterface` descriptor on the wire.
pub const USBIP_INTERFACE_LEN: usize = 4;

/// Exact byte length of a USB/IP URB header (20B basic + 28B command-specific).
pub const URB_HEADER_LEN: usize = 48;

/// Exact byte length of a single `IsoPacketDescriptor` on the wire.
pub const ISO_DESCRIPTOR_LEN: usize = 16;

/// Default maximum transfer buffer length (16 MiB) to prevent OOM on malformed frames.
pub const DEFAULT_MAX_TRANSFER_BUFFER_LEN: u32 = 16 * 1024 * 1024;

/// Default maximum number of ISO packet descriptors per URB.
pub const DEFAULT_MAX_ISO_PACKETS: u32 = 1024;

/// Default maximum number of exported devices accepted in `OP_REP_DEVLIST`.
pub const DEFAULT_MAX_DEVLIST_DEVICES: u32 = 1024;

/// Sentinel value used by some USB/IP implementations for `number_of_packets` on non-ISO URBs.
pub const ISO_PACKETS_NONE_SENTINEL: u32 = 0xffff_ffff;

/// Management opcodes (big-endian `u16`).
pub mod opcode {
    pub const OP_REQ_DEVLIST: u16 = 0x8005;
    pub const OP_REP_DEVLIST: u16 = 0x0005;
    pub const OP_REQ_IMPORT: u16 = 0x8003;
    pub const OP_REP_IMPORT: u16 = 0x0003;
}

/// Management status codes (big-endian `u32`, matching Linux `usbip_network.h`).
pub mod op_status {
    /// Request succeeded.
    pub const ST_OK: u32 = 0x0000_0000;
    /// Request failed / not available.
    pub const ST_NA: u32 = 0x0000_0001;
    /// Device busy (already exported).
    pub const ST_DEV_BUSY: u32 = 0x0000_0002;
    /// Device in error state.
    pub const ST_DEV_ERR: u32 = 0x0000_0003;
    /// Requested device not found.
    pub const ST_NODEV: u32 = 0x0000_0004;
    /// Unexpected server error.
    pub const ST_ERROR: u32 = 0x0000_0005;
}

/// URB command codes (big-endian `u32`).
pub mod command {
    pub const USBIP_CMD_SUBMIT: u32 = 0x0000_0001;
    pub const USBIP_CMD_UNLINK: u32 = 0x0000_0002;
    pub const USBIP_RET_SUBMIT: u32 = 0x0000_0003;
    pub const USBIP_RET_UNLINK: u32 = 0x0000_0004;
}

/// Linux kernel negative errno status codes carried in `USBIP_RET_SUBMIT` and `USBIP_RET_UNLINK`.
pub mod urb_status {
    /// Transfer succeeded.
    pub const OK: i32 = 0;
    /// Synchronous unlink / URB not found (`-ENOENT`).
    pub const ENOENT: i32 = -2;
    /// Device disconnected / no such device (`-ENODEV`).
    pub const ENODEV: i32 = -19;
    /// Invalid argument (`-EINVAL`).
    pub const EINVAL: i32 = -22;
    /// Endpoint stalled (`-EPIPE`).
    pub const EPIPE: i32 = -32;
    /// Protocol or hardware fault (`-EPROTO`).
    pub const EPROTO: i32 = -71;
    /// Babble / buffer overflow (`-EOVERFLOW`).
    pub const EOVERFLOW: i32 = -75;
    /// Asynchronous unlink via `USBIP_CMD_UNLINK` (`-ECONNRESET`).
    pub const ECONNRESET: i32 = -104;
    /// Endpoint or host controller shut down (`-ESHUTDOWN`).
    pub const ESHUTDOWN: i32 = -108;
    /// Transfer timed out (`-ETIMEDOUT`).
    pub const ETIMEDOUT: i32 = -110;
    /// Short packet received when `URB_SHORT_NOT_OK` was set (`-EREMOTEIO`).
    pub const EREMOTEIO: i32 = -121;
}

/// USB/IP transfer direction (big-endian `u32` on the wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum UsbIpDirection {
    /// Host-to-device (`0`).
    Out = 0,
    /// Device-to-host (`1`).
    In = 1,
}

impl UsbIpDirection {
    /// Convert a raw wire `u32` into a `UsbIpDirection`.
    pub fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::Out),
            1 => Some(Self::In),
            _ => None,
        }
    }

    /// Return the wire representation (`0` for OUT, `1` for IN).
    #[inline]
    pub const fn as_raw(self) -> u32 {
        self as u32
    }
}

/// USB connection speed matching Linux `enum usb_device_speed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum UsbIpSpeed {
    Unknown = 0,
    Low = 1,
    Full = 2,
    High = 3,
    Wireless = 4,
    Super = 5,
    SuperPlus = 6,
}

impl UsbIpSpeed {
    /// Convert from raw wire `u32`, mapping unrecognized values to `Unknown`.
    pub fn from_raw(raw: u32) -> Self {
        match raw {
            1 => Self::Low,
            2 => Self::Full,
            3 => Self::High,
            4 => Self::Wireless,
            5 => Self::Super,
            6 => Self::SuperPlus,
            _ => Self::Unknown,
        }
    }

    #[inline]
    pub const fn as_raw(self) -> u32 {
        self as u32
    }
}

bitflags! {
    /// Linux kernel URB transfer flags (`include/linux/usb.h`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct UrbTransferFlags: u32 {
        /// Report short IN reads as `-EREMOTEIO` (`-121`).
        const SHORT_NOT_OK = 0x0000_0001;
        /// Schedule isochronous transfer as soon as possible.
        const ISO_ASAP = 0x0000_0002;
        /// Transfer DMA buffer already mapped by caller.
        const NO_TRANSFER_DMA_MAP = 0x0000_0004;
        /// Terminate Bulk OUT transfers that are exact multiples of `wMaxPacketSize` with a ZLP.
        const ZERO_PACKET = 0x0000_0040;
        /// Hint that completion interrupt is not required immediately.
        const NO_INTERRUPT = 0x0000_0080;
        /// Free transfer buffer with the URB.
        const FREE_BUFFER = 0x0000_0100;
        /// Transfer direction is IN (device-to-host).
        const DIR_IN = 0x0000_0200;
        /// Kernel DMA mapping flags.
        const DMA_MAP_SINGLE = 0x0001_0000;
        const DMA_MAP_PAGE = 0x0002_0000;
        const DMA_MAP_SG = 0x0004_0000;
        const MAP_LOCAL = 0x0008_0000;
        const SETUP_MAP_SINGLE = 0x0010_0000;
        const SETUP_MAP_LOCAL = 0x0020_0000;
        const DMA_SG_COMBINED = 0x0040_0000;
        const ALIGNED_TEMP_BUFFER = 0x0080_0000;
    }
}

/// Decoded 8-byte USB control SETUP packet carried in `USBIP_CMD_SUBMIT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupPacket {
    pub bm_request_type: u8,
    pub b_request: u8,
    pub w_value: u16,
    pub w_index: u16,
    pub w_length: u16,
}

impl SetupPacket {
    /// Parse an 8-byte raw USB SETUP packet (little-endian fields per USB 2.0/3.0 spec).
    pub const fn from_bytes(raw: [u8; 8]) -> Self {
        Self {
            bm_request_type: raw[0],
            b_request: raw[1],
            w_value: u16::from_le_bytes([raw[2], raw[3]]),
            w_index: u16::from_le_bytes([raw[4], raw[5]]),
            w_length: u16::from_le_bytes([raw[6], raw[7]]),
        }
    }

    /// Encode into the 8-byte USB SETUP wire format.
    pub const fn to_bytes(self) -> [u8; 8] {
        let v = self.w_value.to_le_bytes();
        let i = self.w_index.to_le_bytes();
        let l = self.w_length.to_le_bytes();
        [
            self.bm_request_type,
            self.b_request,
            v[0],
            v[1],
            i[0],
            i[1],
            l[0],
            l[1],
        ]
    }

    /// Direction bit (`bmRequestType & 0x80`).
    #[inline]
    pub const fn direction(self) -> UsbIpDirection {
        if self.bm_request_type & 0x80 != 0 {
            UsbIpDirection::In
        } else {
            UsbIpDirection::Out
        }
    }

    /// Request type field (`(bmRequestType >> 5) & 0x03`): 0=Standard, 1=Class, 2=Vendor.
    #[inline]
    pub const fn request_type(self) -> u8 {
        (self.bm_request_type >> 5) & 0x03
    }

    /// Recipient field (`bmRequestType & 0x1F`): 0=Device, 1=Interface, 2=Endpoint, 3=Other.
    #[inline]
    pub const fn recipient(self) -> u8 {
        self.bm_request_type & 0x1f
    }
}

/// 4-byte USB/IP interface descriptor emitted in `OP_REP_DEVLIST`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UsbIpInterface {
    pub b_interface_class: u8,
    pub b_interface_sub_class: u8,
    pub b_interface_protocol: u8,
    pub padding: u8,
}

impl UsbIpInterface {
    pub const fn new(class: u8, subclass: u8, protocol: u8) -> Self {
        Self {
            b_interface_class: class,
            b_interface_sub_class: subclass,
            b_interface_protocol: protocol,
            padding: 0,
        }
    }
}

/// 312-byte USB/IP device descriptor emitted in `OP_REP_DEVLIST` and `OP_REP_IMPORT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbIpDevice {
    /// 256-byte NUL-padded sysfs/virtual path.
    pub path: [u8; PATH_LEN],
    /// 32-byte NUL-padded bus ID (e.g., `"1-2.3"`).
    pub busid: [u8; BUSID_LEN],
    pub busnum: u32,
    pub devnum: u32,
    pub speed: u32,
    pub id_vendor: u16,
    pub id_product: u16,
    pub bcd_device: u16,
    pub b_device_class: u8,
    pub b_device_sub_class: u8,
    pub b_device_protocol: u8,
    pub b_configuration_value: u8,
    pub b_num_configurations: u8,
    pub b_num_interfaces: u8,
}

impl Default for UsbIpDevice {
    fn default() -> Self {
        Self {
            path: [0u8; PATH_LEN],
            busid: [0u8; BUSID_LEN],
            busnum: 0,
            devnum: 0,
            speed: UsbIpSpeed::Unknown.as_raw(),
            id_vendor: 0,
            id_product: 0,
            bcd_device: 0,
            b_device_class: 0,
            b_device_sub_class: 0,
            b_device_protocol: 0,
            b_configuration_value: 0,
            b_num_configurations: 0,
            b_num_interfaces: 0,
        }
    }
}

impl UsbIpDevice {
    /// Encode a NUL-padded string into a fixed-length byte array, always keeping at least one trailing NUL byte.
    pub fn write_padded_str<const N: usize>(dst: &mut [u8; N], value: &str) {
        dst.fill(0);
        if N <= 1 {
            return;
        }
        let max = N - 1;
        let bytes = value.as_bytes();
        let mut copy_len = bytes.len().min(max);
        // Avoid splitting a multi-byte UTF-8 sequence.
        while copy_len > 0 && !value.is_char_boundary(copy_len) {
            copy_len -= 1;
        }
        dst[..copy_len].copy_from_slice(&bytes[..copy_len]);
    }

    /// Decode a NUL-padded byte slice up to the first NUL byte.
    pub fn read_padded_str(buf: &[u8]) -> String {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    }

    /// Set the 256-byte NUL-padded `path` field.
    pub fn set_path(&mut self, path: &str) {
        Self::write_padded_str(&mut self.path, path);
    }

    /// Return the `path` field decoded up to the first NUL byte.
    pub fn path_str(&self) -> String {
        Self::read_padded_str(&self.path)
    }

    /// Set the 32-byte NUL-padded `busid` field.
    pub fn set_busid(&mut self, busid: &str) {
        Self::write_padded_str(&mut self.busid, busid);
    }

    /// Return the `busid` field decoded up to the first NUL byte.
    pub fn busid_str(&self) -> String {
        Self::read_padded_str(&self.busid)
    }

    /// Return the standard USB/IP `devid` (`(busnum << 16) | (devnum & 0xFFFF)`).
    #[inline]
    pub const fn devid(&self) -> u32 {
        (self.busnum << 16) | (self.devnum & 0xffff)
    }

    /// Return the typed speed enum.
    #[inline]
    pub fn speed_enum(&self) -> UsbIpSpeed {
        UsbIpSpeed::from_raw(self.speed)
    }
}

/// Device + interface list entry returned in `OP_REP_DEVLIST`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedDevice {
    pub device: UsbIpDevice,
    pub interfaces: Vec<UsbIpInterface>,
}

/// USB/IP management request (Client -> Server).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpRequest {
    /// `OP_REQ_DEVLIST` (`0x8005`).
    DevList,
    /// `OP_REQ_IMPORT` (`0x8003`) with 32-byte NUL-padded `busid`.
    Import { busid: [u8; BUSID_LEN] },
}

impl OpRequest {
    /// Construct an `OP_REQ_IMPORT` from a busid string.
    pub fn import(busid: &str) -> Self {
        let mut buf = [0u8; BUSID_LEN];
        UsbIpDevice::write_padded_str(&mut buf, busid);
        Self::Import { busid: buf }
    }

    /// Extract the busid string if this is `OpRequest::Import`.
    pub fn import_busid_str(&self) -> Option<String> {
        match self {
            Self::Import { busid } => Some(UsbIpDevice::read_padded_str(busid)),
            Self::DevList => None,
        }
    }
}

/// USB/IP management reply (Server -> Client).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpReply {
    /// `OP_REP_DEVLIST` (`0x0005`). When `status != 0`, no device list payload follows on the wire.
    DevList {
        status: u32,
        devices: Vec<ExportedDevice>,
    },
    /// `OP_REP_IMPORT` (`0x0003`). When `status == 0`, `device` is `Some`; when `status != 0`, `device` is `None`.
    Import {
        status: u32,
        device: Option<Box<UsbIpDevice>>,
    },
}

impl OpReply {
    pub fn devlist_ok(devices: Vec<ExportedDevice>) -> Self {
        Self::DevList {
            status: op_status::ST_OK,
            devices,
        }
    }

    pub fn devlist_err(status: u32) -> Self {
        Self::DevList {
            status: if status == op_status::ST_OK {
                op_status::ST_ERROR
            } else {
                status
            },
            devices: Vec::new(),
        }
    }

    pub fn import_ok(device: UsbIpDevice) -> Self {
        Self::Import {
            status: op_status::ST_OK,
            device: Some(Box::new(device)),
        }
    }

    pub fn import_err(status: u32) -> Self {
        Self::Import {
            status: if status == op_status::ST_OK {
                op_status::ST_ERROR
            } else {
                status
            },
            device: None,
        }
    }
}

/// Common 20-byte basic header present at the start of every 48-byte URB PDU header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UrbHeaderBasic {
    pub command: u32,
    pub seqnum: u32,
    pub devid: u32,
    pub direction: u32,
    pub ep: u32,
}

impl UrbHeaderBasic {
    /// Create a basic header for `USBIP_CMD_SUBMIT`.
    pub const fn cmd_submit(seqnum: u32, devid: u32, direction: UsbIpDirection, ep: u32) -> Self {
        Self {
            command: command::USBIP_CMD_SUBMIT,
            seqnum,
            devid,
            direction: direction.as_raw(),
            ep,
        }
    }

    /// Create a basic header for `USBIP_CMD_UNLINK`.
    pub const fn cmd_unlink(seqnum: u32, devid: u32, direction: UsbIpDirection, ep: u32) -> Self {
        Self {
            command: command::USBIP_CMD_UNLINK,
            seqnum,
            devid,
            direction: direction.as_raw(),
            ep,
        }
    }

    /// Create a basic header for `USBIP_RET_SUBMIT` (per Linux spec, `devid`, `direction`, `ep` are 0).
    pub const fn ret_submit(seqnum: u32) -> Self {
        Self {
            command: command::USBIP_RET_SUBMIT,
            seqnum,
            devid: 0,
            direction: 0,
            ep: 0,
        }
    }

    /// Create a basic header for `USBIP_RET_UNLINK` (per Linux spec, `devid`, `direction`, `ep` are 0).
    pub const fn ret_unlink(seqnum: u32) -> Self {
        Self {
            command: command::USBIP_RET_UNLINK,
            seqnum,
            devid: 0,
            direction: 0,
            ep: 0,
        }
    }

    /// Parse the `direction` field.
    pub fn direction_enum(&self) -> Option<UsbIpDirection> {
        UsbIpDirection::from_raw(self.direction)
    }

    /// Compute the 8-bit USB endpoint address (`(ep & 0x0f) | (0x80 if IN)`).
    pub const fn endpoint_address(&self) -> u8 {
        let num = (self.ep & 0x0f) as u8;
        if self.direction == UsbIpDirection::In as u32 && num != 0 {
            num | 0x80
        } else {
            num
        }
    }
}

/// 16-byte Isochronous packet descriptor appended after the transfer buffer when `number_of_packets > 0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IsoPacketDescriptor {
    pub offset: u32,
    pub length: u32,
    pub actual_length: u32,
    pub status: i32,
}

/// `USBIP_CMD_SUBMIT` (`0x0000_0001`) request PDU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrbCmdSubmit {
    pub header: UrbHeaderBasic,
    pub transfer_flags: UrbTransferFlags,
    pub transfer_buffer_length: u32,
    pub start_frame: u32,
    pub number_of_packets: u32,
    pub interval: u32,
    pub setup: [u8; 8],
    /// Present for `OUT` transfers (`transfer_buffer_length` bytes); empty for `IN` transfers.
    pub transfer_buffer: Bytes,
    /// Present when `number_of_packets` is non-zero and not `0xffff_ffff`.
    pub iso_packet_descriptors: Vec<IsoPacketDescriptor>,
}

impl UrbCmdSubmit {
    /// Return the parsed 8-byte SETUP packet.
    #[inline]
    pub const fn setup_packet(&self) -> SetupPacket {
        SetupPacket::from_bytes(self.setup)
    }

    /// Return the number of ISO packet descriptors represented by `number_of_packets`.
    #[inline]
    pub const fn iso_packet_count(&self) -> u32 {
        if self.number_of_packets == ISO_PACKETS_NONE_SENTINEL {
            0
        } else {
            self.number_of_packets
        }
    }
}

/// `USBIP_CMD_UNLINK` (`0x0000_0002`) request PDU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrbCmdUnlink {
    pub header: UrbHeaderBasic,
    /// `seqnum` of the previously submitted `USBIP_CMD_SUBMIT` to cancel.
    pub unlink_seqnum: u32,
}

/// `USBIP_RET_SUBMIT` (`0x0000_0003`) response PDU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrbRetSubmit {
    pub header: UrbHeaderBasic,
    pub status: i32,
    pub actual_length: u32,
    pub start_frame: u32,
    pub number_of_packets: u32,
    pub error_count: u32,
    /// Present for `IN` transfers (`actual_length` bytes); empty for `OUT` transfers.
    pub transfer_buffer: Bytes,
    /// Present when `number_of_packets` is non-zero and not `0xffff_ffff`.
    pub iso_packet_descriptors: Vec<IsoPacketDescriptor>,
}

impl UrbRetSubmit {
    /// Construct a `USBIP_RET_SUBMIT` reply for a non-ISO IN transfer.
    pub fn ok_in(seqnum: u32, data: Bytes) -> Self {
        let actual_length = data.len() as u32;
        Self {
            header: UrbHeaderBasic::ret_submit(seqnum),
            status: urb_status::OK,
            actual_length,
            start_frame: 0,
            number_of_packets: 0,
            error_count: 0,
            transfer_buffer: data,
            iso_packet_descriptors: Vec::new(),
        }
    }

    /// Construct a `USBIP_RET_SUBMIT` reply for a non-ISO OUT transfer.
    pub fn ok_out(seqnum: u32, actual_length: u32) -> Self {
        Self {
            header: UrbHeaderBasic::ret_submit(seqnum),
            status: urb_status::OK,
            actual_length,
            start_frame: 0,
            number_of_packets: 0,
            error_count: 0,
            transfer_buffer: Bytes::new(),
            iso_packet_descriptors: Vec::new(),
        }
    }

    /// Construct an error `USBIP_RET_SUBMIT` reply with no transfer payload.
    pub fn err(seqnum: u32, status: i32) -> Self {
        Self {
            header: UrbHeaderBasic::ret_submit(seqnum),
            status,
            actual_length: 0,
            start_frame: 0,
            number_of_packets: 0,
            error_count: 0,
            transfer_buffer: Bytes::new(),
            iso_packet_descriptors: Vec::new(),
        }
    }

    /// Construct a short-read error (`-EREMOTEIO`) reply that still carries the bytes read.
    pub fn err_in_with_data(seqnum: u32, status: i32, data: Bytes) -> Self {
        let actual_length = data.len() as u32;
        Self {
            header: UrbHeaderBasic::ret_submit(seqnum),
            status,
            actual_length,
            start_frame: 0,
            number_of_packets: 0,
            error_count: 0,
            transfer_buffer: data,
            iso_packet_descriptors: Vec::new(),
        }
    }

    /// Return the number of ISO packet descriptors represented by `number_of_packets`.
    #[inline]
    pub const fn iso_packet_count(&self) -> u32 {
        if self.number_of_packets == ISO_PACKETS_NONE_SENTINEL {
            0
        } else {
            self.number_of_packets
        }
    }
}

/// `USBIP_RET_UNLINK` (`0x0000_0004`) response PDU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrbRetUnlink {
    pub header: UrbHeaderBasic,
    /// `-104` (`-ECONNRESET`) if cancelled while in-flight, or `0` if already completed/not found.
    pub status: i32,
}

impl UrbRetUnlink {
    pub const fn new(seqnum: u32, status: i32) -> Self {
        Self {
            header: UrbHeaderBasic::ret_unlink(seqnum),
            status,
        }
    }
}

/// Client-to-server URB request PDU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrbRequest {
    CmdSubmit(UrbCmdSubmit),
    CmdUnlink(UrbCmdUnlink),
}

/// Server-to-client URB response PDU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrbResponse {
    RetSubmit(UrbRetSubmit),
    RetUnlink(UrbRetUnlink),
}

/// Safety caps enforced during frame decoding to prevent OOM on malformed/hostile streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodecLimits {
    pub max_transfer_buffer_len: u32,
    pub max_iso_packets: u32,
    pub max_devlist_devices: u32,
}

impl Default for CodecLimits {
    fn default() -> Self {
        Self {
            max_transfer_buffer_len: DEFAULT_MAX_TRANSFER_BUFFER_LEN,
            max_iso_packets: DEFAULT_MAX_ISO_PACKETS,
            max_devlist_devices: DEFAULT_MAX_DEVLIST_DEVICES,
        }
    }
}
