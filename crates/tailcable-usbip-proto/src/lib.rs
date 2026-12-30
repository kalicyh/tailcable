//! Pure-Rust zero-copy USB/IP v1.1.1 big-endian wire protocol codec.
//!
//! Implements the Linux kernel `vhci_hcd` / `usbip_host` and Windows `usbip-win2`
//! wire protocol (`0x0111`):
//! - Management PDUs: `OP_REQ_DEVLIST`, `OP_REP_DEVLIST`, `OP_REQ_IMPORT`, `OP_REP_IMPORT`
//! - Exact 312-byte `UsbIpDevice` and 4-byte `UsbIpInterface` descriptors
//! - Exact 48-byte URB headers: `USBIP_CMD_SUBMIT`, `USBIP_CMD_UNLINK`, `USBIP_RET_SUBMIT`, `USBIP_RET_UNLINK`
//! - 16-byte `IsoPacketDescriptor` arrays and Linux `UrbTransferFlags` (including `URB_ZERO_PACKET`)
//! - Bounded `tokio_util::codec` framing and direct async `read_*`/`write_*` helpers

pub mod codec;
pub mod error;
pub mod types;
pub mod wire;

pub use codec::{
    read_op_reply, read_op_request, read_urb_request, read_urb_response, write_op_reply,
    write_op_request, write_urb_request, write_urb_response, OpClientCodec, OpServerCodec,
    UrbClientCodec, UrbServerCodec,
};
pub use error::ProtocolError;
pub use types::{
    command, op_status, opcode, urb_status, CodecLimits, ExportedDevice, IsoPacketDescriptor,
    OpReply, OpRequest, SetupPacket, UrbCmdSubmit, UrbCmdUnlink, UrbHeaderBasic, UrbRequest,
    UrbResponse, UrbRetSubmit, UrbRetUnlink, UrbTransferFlags, UsbIpDevice, UsbIpDirection,
    UsbIpInterface, UsbIpSpeed, BUSID_LEN, DEFAULT_MAX_DEVLIST_DEVICES, DEFAULT_MAX_ISO_PACKETS,
    DEFAULT_MAX_TRANSFER_BUFFER_LEN, ISO_DESCRIPTOR_LEN, ISO_PACKETS_NONE_SENTINEL, OP_HEADER_LEN,
    OP_REQ_IMPORT_LEN, PATH_LEN, URB_HEADER_LEN, USBIP_DEVICE_LEN, USBIP_INTERFACE_LEN,
    USBIP_VERSION,
};
pub use wire::{
    decode_iso_descriptor, decode_usbip_device, decode_usbip_interface, encode_iso_descriptor,
    encode_usbip_device, encode_usbip_interface,
};
