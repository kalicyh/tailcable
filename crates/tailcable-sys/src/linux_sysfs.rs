//! Pure Linux sysfs parsing, `vhci_hcd` control formatting, and USB/IP
//! `OP_REQ_IMPORT` wire framing helpers.
//!
//! This module is intentionally compiled and unit-tested on **all** operating
//! systems (macOS, Windows, and Linux) so kernel interface logic never rots
//! when developing on non-Linux hosts.

use std::fs;
use std::path::Path;

use crate::{
    format_busid, AttachedPortInfo, DoctorReport, DoctorRole, DoctorStatus, HubSpeed, PortAddress,
    Result, SysError, UsbSpeed, VhciPortStatus,
};

/// USB/IP wire protocol version v1.1.1 (`0x0111`).
pub const USBIP_VERSION: u16 = 0x0111;
/// USB/IP `OP_REQ_IMPORT` opcode (`0x8003`).
pub const OP_REQ_IMPORT: u16 = 0x8003;
/// USB/IP `OP_REP_IMPORT` opcode (`0x0003`).
pub const OP_REP_IMPORT: u16 = 0x0003;
/// Exact byte length of `OP_REQ_IMPORT` PDU (8B header + 32B NUL-padded busid).
pub const OP_REQ_IMPORT_LEN: usize = 40;
/// Exact byte length of `OP_REP_IMPORT` device descriptor body (`UsbIpDevice`).
pub const OP_REP_IMPORT_BODY_LEN: usize = 312;

/// Linux kernel `usbip_device_status` constants used by `vhci_hcd`.
pub const VDEV_ST_NULL: u32 = 4;
pub const VDEV_ST_NOTASSIGNED: u32 = 5;
pub const VDEV_ST_USED: u32 = 6;
pub const VDEV_ST_ERROR: u32 = 7;

// ============================================================================
// 1. Linux sysfs USB2/USB3 Companion Port `/peer` Resolution
// ============================================================================

/// Parses a Linux sysfs USB port or device directory name into a [`PortAddress`].
///
/// Supported sysfs naming formats:
/// - Root-hub port directory: `"usb2-port3"` -> `bus_id="2", port_chain=[3]`
/// - External hub port directory: `"2-1.4-port2"` -> `bus_id="2", port_chain=[1, 4, 2]`
/// - Device busid directory: `"1-3"` -> `bus_id="1", port_chain=[3]`
/// - Nested device busid directory: `"1-3.2.1"` -> `bus_id="1", port_chain=[3, 2, 1]`
pub fn parse_sysfs_port_name(name: &str) -> Option<PortAddress> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Format 1: root-hub port `usb<bus>-port<num>` (e.g. `usb2-port3`)
    if let Some(rest) = trimmed.strip_prefix("usb") {
        if let Some((bus_str, port_str)) = rest.split_once("-port") {
            if !bus_str.is_empty() && bus_str.chars().all(|c| c.is_ascii_digit()) {
                let port: u8 = port_str.parse().ok()?;
                return Some(PortAddress::new(bus_str.to_string(), vec![port]));
            }
        }
        return None;
    }

    // Format 2: hub port `<bus>-<chain>-port<num>` (e.g. `2-1.4-port2`)
    if let Some((hub_busid, port_str)) = trimmed.rsplit_once("-port") {
        let port: u8 = port_str.parse().ok()?;
        let mut parent = PortAddress::parse_canonical(hub_busid)?;
        parent.port_chain.push(port);
        return Some(parent);
    }

    // Format 3: device busid `<bus>-<chain>` (e.g. `1-3` or `1-3.2`)
    // Reject interface names such as `1-3:1.0`.
    if trimmed.contains(':') {
        return None;
    }
    PortAddress::parse_canonical(trimmed)
}

/// Parses the target path of a Linux sysfs `peer` symlink into its companion [`PortAddress`].
///
/// Examples:
/// - `../../../../usb2/2-0:1.0/usb2-port3` -> `2-3`
/// - `../../../2-1/2-1:1.0/2-1-port4` -> `2-1.4`
/// - `../2-3` -> `2-3`
pub fn parse_peer_symlink_target(target: &Path) -> Option<PortAddress> {
    let file_name = target.file_name()?.to_str()?;
    parse_sysfs_port_name(file_name)
}

/// Resolves USB 2.0 / USB 3.0 companion peer ports for `(bus_id, port_chain)`
/// under the given sysfs root (normally `/sys` on Linux, or a temporary fixture
/// directory in unit tests).
///
/// Probes all standard kernel sysfs symlink locations:
/// 1. `<sysfs_root>/bus/usb/devices/<busid>/port/peer` (connected device -> upstream port -> peer)
/// 2. `<sysfs_root>/bus/usb/devices/<busid>/peer` (direct port entry peer symlink)
/// 3. `<sysfs_root>/bus/usb/devices/usb<bus>/<bus>-0:1.0/usb<bus>-port<p>/peer` (root hub port)
/// 4. `<sysfs_root>/bus/usb/devices/<parent>/<parent>:1.0/<parent>-port<last>/peer` (external hub port)
pub fn resolve_companion_ports_in_sysfs(
    sysfs_root: &Path,
    bus_id: &str,
    port_chain: &[u8],
) -> Vec<PortAddress> {
    let mut companions = Vec::new();
    let busid = format_busid(bus_id, port_chain);
    let devices_dir = sysfs_root.join("bus/usb/devices");

    let mut candidates = vec![
        devices_dir.join(&busid).join("port").join("peer"),
        devices_dir.join(&busid).join("peer"),
    ];

    if port_chain.len() == 1 {
        let p = port_chain[0];
        let rh_port_dir = format!("usb{bus_id}-port{p}");
        candidates.push(
            devices_dir
                .join(format!("usb{bus_id}"))
                .join(format!("{bus_id}-0:1.0"))
                .join(&rh_port_dir)
                .join("peer"),
        );
        candidates.push(
            devices_dir
                .join(format!("{bus_id}-0:1.0"))
                .join(&rh_port_dir)
                .join("peer"),
        );
    } else if port_chain.len() > 1 {
        let parent_chain = &port_chain[..port_chain.len() - 1];
        let last_port = port_chain[port_chain.len() - 1];
        let parent_busid = format_busid(bus_id, parent_chain);
        let port_dir = format!("{parent_busid}-port{last_port}");
        candidates.push(
            devices_dir
                .join(&parent_busid)
                .join(format!("{parent_busid}:1.0"))
                .join(&port_dir)
                .join("peer"),
        );
        candidates.push(
            devices_dir
                .join(format!("{parent_busid}:1.0"))
                .join(&port_dir)
                .join("peer"),
        );
    }

    for candidate in candidates {
        if let Ok(target) = fs::read_link(&candidate) {
            if let Some(peer_addr) = parse_peer_symlink_target(&target) {
                if !peer_addr.matches(bus_id, port_chain) && !companions.contains(&peer_addr) {
                    companions.push(peer_addr);
                }
            }
        }
    }

    companions
}

// ============================================================================
// 2. Linux `vhci_hcd` sysfs `status`, `attach`, and `detach`
// ============================================================================

/// Parses the textual content of `/sys/devices/platform/vhci_hcd.0/status`
/// (and `status.<N>` for multi-hub controllers).
///
/// Expected Linux kernel format (`drivers/usb/usbip/vhci_sysfs.c`):
/// ```text
/// hub port sta spd dev      socket local_busid
/// hs  0000 004 000 00000000 00000000 0-0
/// hs  0001 006 003 00010002 00000000 3-1
/// ss  0008 004 000 00000000 00000000 0-0
/// ```
pub fn parse_vhci_status(content: &str) -> Result<Vec<AttachedPortInfo>> {
    let mut ports = Vec::new();

    for (line_idx, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("hub") {
            continue;
        }

        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 7 {
            return Err(SysError::SysfsParse(format!(
                "vhci_hcd status line {} has {} columns (expected 7): {:?}",
                line_idx + 1,
                cols.len(),
                line
            )));
        }

        let hub_speed = match cols[0] {
            "hs" => HubSpeed::HighSpeed,
            "ss" => HubSpeed::SuperSpeed,
            other => {
                return Err(SysError::SysfsParse(format!(
                    "vhci_hcd status line {}: unknown hub speed {:?}",
                    line_idx + 1,
                    other
                )));
            }
        };

        let rhport: u32 = cols[1].parse().map_err(|e| {
            SysError::SysfsParse(format!(
                "vhci_hcd status line {}: invalid rhport {:?}: {e}",
                line_idx + 1,
                cols[1]
            ))
        })?;

        let sta_code: u32 = cols[2].parse().map_err(|e| {
            SysError::SysfsParse(format!(
                "vhci_hcd status line {}: invalid status {:?}: {e}",
                line_idx + 1,
                cols[2]
            ))
        })?;
        let status = match sta_code {
            VDEV_ST_NULL => VhciPortStatus::Available,
            VDEV_ST_NOTASSIGNED => VhciPortStatus::NotAssigned,
            VDEV_ST_USED => VhciPortStatus::Used,
            VDEV_ST_ERROR => VhciPortStatus::Error,
            other => VhciPortStatus::Unknown(other),
        };

        let spd_code: u32 = cols[3].parse().map_err(|e| {
            SysError::SysfsParse(format!(
                "vhci_hcd status line {}: invalid speed {:?}: {e}",
                line_idx + 1,
                cols[3]
            ))
        })?;

        let devid_raw = u32::from_str_radix(cols[4], 16).map_err(|e| {
            SysError::SysfsParse(format!(
                "vhci_hcd status line {}: invalid hex devid {:?}: {e}",
                line_idx + 1,
                cols[4]
            ))
        })?;

        // cols[5] is the kernel socket token/pointer (8 or 16 hex digits); validate hex.
        if !cols[5].chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(SysError::SysfsParse(format!(
                "vhci_hcd status line {}: invalid socket field {:?}",
                line_idx + 1,
                cols[5]
            )));
        }

        let local_busid = cols[6];
        let is_used = status == VhciPortStatus::Used;

        ports.push(AttachedPortInfo {
            rhport,
            hub_speed,
            status,
            devid: if is_used && devid_raw != 0 {
                Some(devid_raw)
            } else {
                None
            },
            busid: if is_used && local_busid != "0-0" {
                Some(local_busid.to_string())
            } else {
                None
            },
            speed: if spd_code != 0 {
                Some(UsbSpeed::from_usbip_speed(spd_code))
            } else {
                None
            },
        });
    }

    Ok(ports)
}

/// Reads and merges `status` (plus any `status.1`, `status.2`, ...) files inside
/// a `vhci_hcd` sysfs directory (e.g. `/sys/devices/platform/vhci_hcd.0`).
pub fn read_vhci_status_dir(vhci_dir: &Path) -> Result<Vec<AttachedPortInfo>> {
    let primary = vhci_dir.join("status");
    let content = fs::read_to_string(&primary).map_err(|e| {
        SysError::Driver(format!(
            "failed to read {}: {e} (is `vhci_hcd` kernel module loaded?)",
            primary.display()
        ))
    })?;
    let mut ports = parse_vhci_status(&content)?;

    for idx in 1..64u32 {
        let extra = vhci_dir.join(format!("status.{idx}"));
        if !extra.exists() {
            break;
        }
        let extra_content = fs::read_to_string(&extra)?;
        ports.extend(parse_vhci_status(&extra_content)?);
    }

    ports.sort_by_key(|p| p.rhport);
    Ok(ports)
}

/// Finds the first available (`VDEV_ST_NULL`) `rhport` whose hub speed (`hs` vs
/// `ss`) matches the target USB device's [`UsbSpeed`].
pub fn find_free_rhport(ports: &[AttachedPortInfo], speed: UsbSpeed) -> Option<u32> {
    let required_hub = HubSpeed::for_usb_speed(speed);
    ports
        .iter()
        .find(|p| p.hub_speed == required_hub && p.status == VhciPortStatus::Available)
        .map(|p| p.rhport)
}

/// Formats the exact string expected by Linux `/sys/devices/platform/vhci_hcd.0/attach`:
/// `"{rhport} {sockfd} {devid} {speed}"` (all unsigned decimal integers per
/// `drivers/usb/usbip/vhci_sysfs.c:attach_store`).
pub fn format_vhci_attach(rhport: u32, sockfd: i32, devid: u32, speed: UsbSpeed) -> Result<String> {
    if sockfd < 0 {
        return Err(SysError::InvalidArgument(format!(
            "invalid negative socket fd {sockfd} for vhci attach"
        )));
    }
    if devid == 0 {
        return Err(SysError::InvalidArgument(
            "vhci attach devid must be non-zero".to_string(),
        ));
    }
    let speed_code = speed.to_usbip_speed();
    if speed_code == 0 {
        return Err(SysError::InvalidArgument(
            "vhci attach speed cannot be Unknown (0); kernel rejects USB_SPEED_UNKNOWN".to_string(),
        ));
    }
    Ok(format!("{rhport} {sockfd} {devid} {speed_code}"))
}

/// Formats the exact string expected by Linux `/sys/devices/platform/vhci_hcd.0/detach`:
/// `"{rhport}"`.
pub fn format_vhci_detach(rhport: u32) -> String {
    format!("{rhport}")
}

// ============================================================================
// 3. USB/IP v1.1.1 `OP_REQ_IMPORT` / `OP_REP_IMPORT` Handshake Helpers
// ============================================================================

/// Metadata extracted from a successful `OP_REP_IMPORT` reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedDeviceReply {
    pub busid: String,
    pub busnum: u32,
    pub devnum: u32,
    pub devid: u32,
    pub speed: UsbSpeed,
    pub id_vendor: u16,
    pub id_product: u16,
}

/// Encodes a 40-byte big-endian USB/IP v1.1.1 `OP_REQ_IMPORT` PDU.
pub fn encode_op_req_import(busid: &str) -> Result<[u8; OP_REQ_IMPORT_LEN]> {
    if busid.is_empty() || busid.len() >= 32 || !busid.is_ascii() || busid.contains('\0') {
        return Err(SysError::InvalidArgument(format!(
            "invalid USB/IP busid for OP_REQ_IMPORT: {busid:?}"
        )));
    }
    let mut buf = [0u8; OP_REQ_IMPORT_LEN];
    buf[0..2].copy_from_slice(&USBIP_VERSION.to_be_bytes());
    buf[2..4].copy_from_slice(&OP_REQ_IMPORT.to_be_bytes());
    buf[4..8].copy_from_slice(&0u32.to_be_bytes());
    buf[8..8 + busid.len()].copy_from_slice(busid.as_bytes());
    Ok(buf)
}

/// Validates the 8-byte `OP_REP_IMPORT` header (`version == 0x0111`,
/// `opcode == 0x0003`, `status == 0`) before reading the 312-byte body.
pub fn validate_op_rep_import_header(header: &[u8; 8]) -> Result<()> {
    let version = u16::from_be_bytes([header[0], header[1]]);
    let opcode = u16::from_be_bytes([header[2], header[3]]);
    let status = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);

    if version != USBIP_VERSION {
        return Err(SysError::Driver(format!(
            "OP_REP_IMPORT version mismatch: got 0x{version:04x}, expected 0x{USBIP_VERSION:04x}"
        )));
    }
    if opcode != OP_REP_IMPORT {
        return Err(SysError::Driver(format!(
            "OP_REP_IMPORT opcode mismatch: got 0x{opcode:04x}, expected 0x{OP_REP_IMPORT:04x}"
        )));
    }
    if status != 0 {
        return Err(SysError::Driver(format!(
            "USB/IP host rejected OP_REQ_IMPORT with status={status}"
        )));
    }
    Ok(())
}

/// Validates the 8-byte `OP_REP_IMPORT` header and parses the 312-byte
/// `UsbIpDevice` descriptor body when `status == 0`.
pub fn decode_op_rep_import(
    header: &[u8; 8],
    body: Option<&[u8; OP_REP_IMPORT_BODY_LEN]>,
) -> Result<ImportedDeviceReply> {
    validate_op_rep_import_header(header)?;

    let body = body.ok_or_else(|| {
        SysError::Driver("OP_REP_IMPORT status=0 requires 312-byte UsbIpDevice body".to_string())
    })?;

    // Exact 312-byte UsbIpDevice wire layout:
    // [0..256]   path (256B NUL-padded)
    // [256..288] busid (32B NUL-padded)
    // [288..292] busnum (u32 BE)
    // [292..296] devnum (u32 BE)
    // [296..300] speed (u32 BE)
    // [300..302] idVendor (u16 BE)
    // [302..304] idProduct (u16 BE)
    let busid_slice = &body[256..288];
    let busid_end = busid_slice
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(busid_slice.len());
    let busid = std::str::from_utf8(&busid_slice[..busid_end])
        .map_err(|e| SysError::Driver(format!("invalid UTF-8 busid in OP_REP_IMPORT: {e}")))?
        .to_string();

    let busnum = u32::from_be_bytes([body[288], body[289], body[290], body[291]]);
    let devnum = u32::from_be_bytes([body[292], body[293], body[294], body[295]]);
    let speed_raw = u32::from_be_bytes([body[296], body[297], body[298], body[299]]);
    let id_vendor = u16::from_be_bytes([body[300], body[301]]);
    let id_product = u16::from_be_bytes([body[302], body[303]]);

    Ok(ImportedDeviceReply {
        busid,
        busnum,
        devnum,
        devid: (busnum << 16) | (devnum & 0xffff),
        speed: UsbSpeed::from_usbip_speed(speed_raw),
        id_vendor,
        id_product,
    })
}

// ============================================================================
// 4. Linux Doctor Evaluators
// ============================================================================

/// Evaluates Linux `/dev/bus/usb` host sharing permission probes into a [`DoctorReport`].
pub fn evaluate_linux_usbfs_check(
    usbfs_exists: bool,
    total_nodes: usize,
    writable_nodes: usize,
) -> DoctorReport {
    if !usbfs_exists {
        return DoctorReport {
            name: "linux.host.usbfs_perms".to_string(),
            role: DoctorRole::HostShare,
            optional: false,
            status: DoctorStatus::Fail,
            summary: "/dev/bus/usb does not exist".to_string(),
            remediation: Some("Verify Linux usbfs/devtmpfs is mounted.".to_string()),
        };
    }

    if total_nodes == 0 || writable_nodes > 0 {
        DoctorReport {
            name: "linux.host.usbfs_perms".to_string(),
            role: DoctorRole::HostShare,
            optional: false,
            status: DoctorStatus::Ok,
            summary: format!(
                "/dev/bus/usb accessible ({writable_nodes}/{total_nodes} device nodes writable)"
            ),
            remediation: None,
        }
    } else {
        DoctorReport {
            name: "linux.host.usbfs_perms".to_string(),
            role: DoctorRole::HostShare,
            optional: false,
            status: DoctorStatus::Warn,
            summary: format!(
                "none of the {total_nodes} USB device nodes in /dev/bus/usb are writable by current user"
            ),
            remediation: Some(
                "Install a udev rule in /etc/udev/rules.d/70-tailcable-usb.rules: `SUBSYSTEM==\"usb\", MODE=\"0660\", GROUP=\"plugdev\"`, add yourself to `plugdev`, and run `sudo udevadm control --reload-rules && sudo udevadm trigger`.".to_string(),
            ),
        }
    }
}

/// Evaluates Linux `vhci_hcd` sysfs probes into a [`DoctorReport`].
pub fn evaluate_linux_vhci_check(
    status_path: &Path,
    attach_path: &Path,
    status_exists: bool,
    attach_writable: bool,
) -> DoctorReport {
    if !status_exists {
        return DoctorReport {
            name: "linux.client.vhci_hcd".to_string(),
            role: DoctorRole::ClientReceive,
            optional: false,
            status: DoctorStatus::Fail,
            summary: format!(
                "{} not found (vhci_hcd module not loaded)",
                status_path.display()
            ),
            remediation: Some(
                "Load the USB/IP virtual host controller module: `sudo modprobe vhci-hcd` (and add `vhci-hcd` to /etc/modules-load.d/tailcable.conf).".to_string(),
            ),
        };
    }

    if attach_writable {
        DoctorReport {
            name: "linux.client.vhci_hcd".to_string(),
            role: DoctorRole::ClientReceive,
            optional: false,
            status: DoctorStatus::Ok,
            summary: format!("vhci_hcd loaded and {} is writable", attach_path.display()),
            remediation: None,
        }
    } else {
        DoctorReport {
            name: "linux.client.vhci_hcd".to_string(),
            role: DoctorRole::ClientReceive,
            optional: false,
            status: DoctorStatus::Warn,
            summary: format!(
                "vhci_hcd is loaded, but {} requires elevated privileges",
                attach_path.display()
            ),
            remediation: Some(
                "Run `tailcable` daemon with CAP_SYS_ADMIN / root, or grant group write permissions to /sys/devices/platform/vhci_hcd.0/{attach,detach}.".to_string(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn parse_sysfs_port_name_all_formats() {
        assert_eq!(
            parse_sysfs_port_name("usb2-port3"),
            Some(PortAddress::new("2", vec![3]))
        );
        assert_eq!(
            parse_sysfs_port_name("2-1.4-port2"),
            Some(PortAddress::new("2", vec![1, 4, 2]))
        );
        assert_eq!(
            parse_sysfs_port_name("1-3"),
            Some(PortAddress::new("1", vec![3]))
        );
        assert_eq!(
            parse_sysfs_port_name("1-3.2.1"),
            Some(PortAddress::new("1", vec![3, 2, 1]))
        );
        // Interface entries must be ignored.
        assert_eq!(parse_sysfs_port_name("1-3:1.0"), None);
        assert_eq!(parse_sysfs_port_name(""), None);
    }

    #[test]
    fn parse_peer_symlink_targets() {
        assert_eq!(
            parse_peer_symlink_target(Path::new("../../../../usb2/2-0:1.0/usb2-port3")),
            Some(PortAddress::new("2", vec![3]))
        );
        assert_eq!(
            parse_peer_symlink_target(Path::new("../../../2-1/2-1:1.0/2-1-port4")),
            Some(PortAddress::new("2", vec![1, 4]))
        );
        assert_eq!(
            parse_peer_symlink_target(Path::new("../1-3")),
            Some(PortAddress::new("1", vec![3]))
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_companion_ports_from_synthetic_sysfs_tree() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // Case A: Real kernel layout `<sysfs>/bus/usb/devices/2-3/port/peer -> ../../../../usb1/1-0:1.0/usb1-port3`
        let dev_port_dir = root.join("bus/usb/devices/2-3/port");
        fs::create_dir_all(&dev_port_dir).unwrap();
        symlink(
            "../../../../usb1/1-0:1.0/usb1-port3",
            dev_port_dir.join("peer"),
        )
        .unwrap();

        let peers = resolve_companion_ports_in_sysfs(root, "2", &[3]);
        assert_eq!(peers, vec![PortAddress::new("1", vec![3])]);

        // Case B: Direct `/sys/bus/usb/devices/<port>/peer` symlink on an external hub port
        let direct_dir = root.join("bus/usb/devices/1-2.4");
        fs::create_dir_all(&direct_dir).unwrap();
        symlink("../../../2-2/2-2:1.0/2-2-port4", direct_dir.join("peer")).unwrap();

        let hub_peers = resolve_companion_ports_in_sysfs(root, "1", &[2, 4]);
        assert_eq!(hub_peers, vec![PortAddress::new("2", vec![2, 4])]);
    }

    #[test]
    fn parse_vhci_status_and_select_matching_hub_rhport() {
        let sample = "\
hub port sta spd dev      socket local_busid
hs  0000 006 003 00010002 0000000000000000 3-1
hs  0001 004 000 00000000 0000000000000000 0-0
hs  0002 007 000 00000000 0000000000000000 0-0
ss  0008 006 005 00020004 0000000000000000 4-1
ss  0009 004 000 00000000 0000000000000000 0-0
";
        let ports = parse_vhci_status(sample).unwrap();
        assert_eq!(ports.len(), 5);

        assert_eq!(ports[0].rhport, 0);
        assert_eq!(ports[0].hub_speed, HubSpeed::HighSpeed);
        assert_eq!(ports[0].status, VhciPortStatus::Used);
        assert_eq!(ports[0].devid, Some(0x0001_0002));
        assert_eq!(ports[0].busid.as_deref(), Some("3-1"));
        assert_eq!(ports[0].speed, Some(UsbSpeed::High));

        assert_eq!(ports[2].status, VhciPortStatus::Error);

        assert_eq!(ports[3].rhport, 8);
        assert_eq!(ports[3].hub_speed, HubSpeed::SuperSpeed);
        assert_eq!(ports[3].status, VhciPortStatus::Used);
        assert_eq!(ports[3].devid, Some(0x0002_0004));
        assert_eq!(ports[3].speed, Some(UsbSpeed::Super));

        // High-Speed / Full-Speed / Low-Speed select HS hub port 1 (port 0 is used).
        assert_eq!(find_free_rhport(&ports, UsbSpeed::High), Some(1));
        assert_eq!(find_free_rhport(&ports, UsbSpeed::Full), Some(1));
        assert_eq!(find_free_rhport(&ports, UsbSpeed::Low), Some(1));

        // SuperSpeed / SuperSpeed+ select SS hub port 9 (port 8 is used).
        assert_eq!(find_free_rhport(&ports, UsbSpeed::Super), Some(9));
        assert_eq!(find_free_rhport(&ports, UsbSpeed::SuperPlus), Some(9));
    }

    #[test]
    fn parse_vhci_status_rejects_malformed_lines() {
        assert!(parse_vhci_status("hs 0000 004").is_err());
        assert!(parse_vhci_status("xx 0000 004 000 00000000 00000000 0-0").is_err());
    }

    #[test]
    fn read_vhci_status_dir_merges_additional_status_files() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(
            tmp.path().join("status"),
            "hub port sta spd dev socket local_busid\nhs 0000 006 003 00010002 00000000 3-1\n",
        )
        .unwrap();
        fs::write(
            tmp.path().join("status.1"),
            "hub port sta spd dev socket local_busid\nss 0008 004 000 00000000 00000000 0-0\n",
        )
        .unwrap();

        let ports = read_vhci_status_dir(tmp.path()).unwrap();
        assert_eq!(ports.len(), 2);
        assert_eq!(find_free_rhport(&ports, UsbSpeed::High), None);
        assert_eq!(find_free_rhport(&ports, UsbSpeed::Super), Some(8));
    }

    #[test]
    fn format_vhci_attach_and_detach_exact_kernel_syntax() {
        let attach_hs = format_vhci_attach(1, 7, 0x0001_0002, UsbSpeed::High).unwrap();
        assert_eq!(attach_hs, "1 7 65538 3");

        let attach_ss = format_vhci_attach(8, 12, 0x0002_0005, UsbSpeed::Super).unwrap();
        assert_eq!(attach_ss, "8 12 131077 5");

        assert!(format_vhci_attach(0, -1, 65538, UsbSpeed::High).is_err());
        assert!(format_vhci_attach(0, 5, 0, UsbSpeed::High).is_err());
        assert!(format_vhci_attach(0, 5, 65538, UsbSpeed::Unknown).is_err());

        assert_eq!(format_vhci_detach(8), "8");
    }

    #[test]
    fn op_req_import_and_op_rep_import_wire_roundtrip() {
        let req = encode_op_req_import("1-2.3").unwrap();
        assert_eq!(req.len(), 40);
        assert_eq!(&req[0..2], &[0x01, 0x11]);
        assert_eq!(&req[2..4], &[0x80, 0x03]);
        assert_eq!(&req[4..8], &[0, 0, 0, 0]);
        assert_eq!(&req[8..13], b"1-2.3");
        assert!(req[13..40].iter().all(|&b| b == 0));

        assert!(encode_op_req_import("").is_err());
        assert!(encode_op_req_import(&"a".repeat(32)).is_err());

        let mut rep_hdr = [0u8; 8];
        rep_hdr[0..2].copy_from_slice(&USBIP_VERSION.to_be_bytes());
        rep_hdr[2..4].copy_from_slice(&OP_REP_IMPORT.to_be_bytes());
        rep_hdr[4..8].copy_from_slice(&0u32.to_be_bytes());

        let mut body = [0u8; OP_REP_IMPORT_BODY_LEN];
        body[256..261].copy_from_slice(b"1-2.3");
        body[288..292].copy_from_slice(&1u32.to_be_bytes());
        body[292..296].copy_from_slice(&7u32.to_be_bytes());
        body[296..300].copy_from_slice(&5u32.to_be_bytes());
        body[300..302].copy_from_slice(&0x18d1u16.to_be_bytes());
        body[302..304].copy_from_slice(&0x4ee7u16.to_be_bytes());

        let parsed = decode_op_rep_import(&rep_hdr, Some(&body)).unwrap();
        assert_eq!(parsed.busid, "1-2.3");
        assert_eq!(parsed.busnum, 1);
        assert_eq!(parsed.devnum, 7);
        assert_eq!(parsed.devid, (1 << 16) | 7);
        assert_eq!(parsed.speed, UsbSpeed::Super);
        assert_eq!(parsed.id_vendor, 0x18d1);
        assert_eq!(parsed.id_product, 0x4ee7);

        // Non-zero status must fail cleanly.
        let mut err_hdr = rep_hdr;
        err_hdr[4..8].copy_from_slice(&1u32.to_be_bytes());
        assert!(decode_op_rep_import(&err_hdr, None).is_err());

        // PathBuf unused import check avoided.
        let _ = PathBuf::from("/sys");
    }

    #[test]
    fn linux_doctor_evaluators() {
        let usbfs_ok = evaluate_linux_usbfs_check(true, 4, 2);
        assert_eq!(usbfs_ok.name, "linux.host.usbfs_perms");
        assert_eq!(usbfs_ok.role, DoctorRole::HostShare);
        assert!(!usbfs_ok.optional);
        assert_eq!(usbfs_ok.status, DoctorStatus::Ok);

        let usbfs_warn = evaluate_linux_usbfs_check(true, 4, 0);
        assert_eq!(usbfs_warn.status, DoctorStatus::Warn);
        assert!(usbfs_warn.remediation.unwrap().contains("udev"));

        let usbfs_fail = evaluate_linux_usbfs_check(false, 0, 0);
        assert_eq!(usbfs_fail.status, DoctorStatus::Fail);

        let status_p = Path::new("/sys/devices/platform/vhci_hcd.0/status");
        let attach_p = Path::new("/sys/devices/platform/vhci_hcd.0/attach");

        let vhci_ok = evaluate_linux_vhci_check(status_p, attach_p, true, true);
        assert_eq!(vhci_ok.name, "linux.client.vhci_hcd");
        assert_eq!(vhci_ok.role, DoctorRole::ClientReceive);
        assert!(!vhci_ok.optional);
        assert_eq!(vhci_ok.status, DoctorStatus::Ok);

        let vhci_warn = evaluate_linux_vhci_check(status_p, attach_p, true, false);
        assert_eq!(vhci_warn.status, DoctorStatus::Warn);

        let vhci_fail = evaluate_linux_vhci_check(status_p, attach_p, false, false);
        assert_eq!(vhci_fail.status, DoctorStatus::Fail);
        assert!(vhci_fail.remediation.unwrap().contains("modprobe vhci-hcd"));
    }
}
