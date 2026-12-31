//! Pure Windows USB/IP driver command builders, output parsers, companion-port
//! location-path helpers, and doctor installation diagnostics.
//!
//! Compiled and unit-tested unconditionally on **all** operating systems so
//! Windows `usbip-win2` (UDE client) and `usbipd-win` (non-WinUSB host helper)
//! integration stays verified from macOS/Linux CI as well.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::{
    AttachedPortInfo, DoctorReport, DoctorRole, DoctorStatus, EnumeratedUsbDevice, HubSpeed,
    PortAddress, Result, SysError, UsbSpeed, VhciPortStatus,
};

/// Official `winget` installation command for `usbipd-win` (Host A non-WinUSB helper).
pub const USBIPD_WIN_WINGET_CMD: &str = "winget install --exact dorssel.usbipd-win";

/// Official release / install guidance for `usbip-win2` (Client B signed UDE VHCI driver).
pub const USBIP_WIN2_INSTALL_GUIDE: &str =
    "Install signed usbip-win2 (UDE) from https://github.com/vadimgrn/usbip-win2/releases (run the MSI installer as Administrator; no Test Signing required).";

/// Standard installation search paths for `usbip-win2`'s `usbip.exe`.
pub const USBIP_WIN2_DEFAULT_PATHS: &[&str] = &[
    r"C:\Program Files\USBip\usbip.exe",
    r"C:\Program Files\usbip-win2\usbip.exe",
];

/// Standard installation search paths for `usbipd-win`'s `usbipd.exe`.
pub const USBIPD_WIN_DEFAULT_PATHS: &[&str] = &[r"C:\Program Files\usbipd-win\usbipd.exe"];

/// Validates a USB/IP `busid` string before passing it to external driver CLIs
/// (`usbip.exe`, `usbipd.exe`, guest `usbip`).
///
/// Rejects empty strings, leading dashes (option smuggling), whitespace, and
/// non-alphanumeric characters outside `.`, `-`, `_`.
pub fn validate_busid(busid: &str) -> Result<()> {
    if busid.is_empty() || busid.len() >= 32 {
        return Err(SysError::InvalidArgument(format!(
            "invalid USB/IP busid length: {busid:?}"
        )));
    }
    if busid.starts_with('-') {
        return Err(SysError::InvalidArgument(format!(
            "busid must not start with '-': {busid:?}"
        )));
    }
    if !busid
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
    {
        return Err(SysError::InvalidArgument(format!(
            "busid contains disallowed characters: {busid:?}"
        )));
    }
    Ok(())
}

// ============================================================================
// 1. `usbip-win2` (Client B UDE Virtual USB Driver) CLI Builders & Parsers
// ============================================================================

/// Builds safe argv for `usbip.exe` (from `usbip-win2`) to attach a remote USB/IP
/// device exposed at `host:port` with `busid`.
///
/// Note: in `usbip-win2`, `--tcp-port` is a global flag placed before `attach`.
pub fn build_usbip_win2_attach_args(host: IpAddr, port: u16, busid: &str) -> Result<Vec<String>> {
    validate_busid(busid)?;
    if port == 0 {
        return Err(SysError::InvalidArgument(
            "USB/IP TCP port must be non-zero".to_string(),
        ));
    }
    Ok(vec![
        "--tcp-port".to_string(),
        port.to_string(),
        "attach".to_string(),
        "-r".to_string(),
        host.to_string(),
        "-b".to_string(),
        busid.to_string(),
    ])
}

/// Builds safe argv for `usbip.exe` to detach a virtual port `rhport`.
pub fn build_usbip_win2_detach_args(rhport: u32) -> Vec<String> {
    vec!["detach".to_string(), "-p".to_string(), rhport.to_string()]
}

/// Builds safe argv for `usbip.exe` to list imported virtual USB ports.
pub fn build_usbip_win2_port_args() -> Vec<String> {
    vec!["port".to_string()]
}

/// Extracts the newly assigned `rhport` from `usbip.exe attach` output.
///
/// Handles both upstream and `usbip-win2` wording variations, e.g.:
/// - `succesfully attached to port 1`
/// - `successfully attached to port 0`
/// - `attached to port 3`
/// - `Port 02: ...`
pub fn parse_usbip_win2_attach_output(stdout: &str, stderr: &str) -> Option<u32> {
    for stream in [stdout, stderr] {
        for line in stream.lines() {
            let lower = line.to_ascii_lowercase();
            if let Some(idx) = lower.find("port ") {
                let after = lower[idx + "port ".len()..].trim_start();
                let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(port) = digits.parse::<u32>() {
                    return Some(port);
                }
            }
        }
    }
    None
}

/// Parses textual `usbip.exe port` output into structured [`AttachedPortInfo`] entries.
///
/// Example `usbip-win2` output:
/// ```text
/// Imported USB devices
/// ====================
/// Port 00: <Port in Use> at High Speed(480Mbps)
///        Google Inc. : Pixel (18d1:4ee7)
///        1-2 -> usbip://127.0.0.1:32400/1-2
///            -> remote bus/dev 001/002
/// Port 01: <Port in Use> at Super Speed(5000Mbps)
///        STMicroelectronics : STM32 BOOTLOADER (0483:df11)
///        2-3.1 -> usbip://127.0.0.1:32400/2-3.1
///            -> remote bus/dev 002/007
/// ```
pub fn parse_usbip_win2_port_output(stdout: &str) -> Vec<AttachedPortInfo> {
    let mut results: Vec<AttachedPortInfo> = Vec::new();
    let mut current: Option<AttachedPortInfo> = None;

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("Imported USB") || line.starts_with("====") {
            continue;
        }

        if let Some(rest) = line.strip_prefix("Port ") {
            if let Some(prev) = current.take() {
                results.push(prev);
            }
            let Some((port_str, detail)) = rest.split_once(':') else {
                continue;
            };
            let Ok(rhport) = port_str.trim().parse::<u32>() else {
                continue;
            };

            let status = if detail.contains("Port in Use") {
                VhciPortStatus::Used
            } else if detail.contains("Port Available") || detail.contains("Not Assigned") {
                VhciPortStatus::Available
            } else if detail.contains("Error") {
                VhciPortStatus::Error
            } else {
                VhciPortStatus::Used
            };

            let speed = parse_usbip_speed_label(detail);
            let hub_speed = speed
                .map(HubSpeed::for_usb_speed)
                .unwrap_or(HubSpeed::HighSpeed);

            current = Some(AttachedPortInfo {
                rhport,
                hub_speed,
                status,
                devid: None,
                busid: None,
                speed,
            });
            continue;
        }

        if let Some(entry) = current.as_mut() {
            // Line like: `1-2 -> usbip://127.0.0.1:32400/1-2`
            if let Some((lhs, rhs)) = line.split_once("->") {
                let lhs_trim = lhs.trim();
                let rhs_trim = rhs.trim();
                if !lhs_trim.is_empty() && rhs_trim.starts_with("usbip://") {
                    // Prefer the busid suffix after the last `/` if valid, else lhs.
                    let candidate = rhs_trim
                        .rsplit('/')
                        .next()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(lhs_trim);
                    entry.busid = Some(candidate.to_string());
                } else if let Some(bus_dev) = rhs_trim.strip_prefix("remote bus/dev ") {
                    // Line like: `-> remote bus/dev 001/002`
                    if let Some((bus_s, dev_s)) = bus_dev.trim().split_once('/') {
                        if let (Ok(bus), Ok(dev)) =
                            (bus_s.trim().parse::<u32>(), dev_s.trim().parse::<u32>())
                        {
                            entry.devid = Some((bus << 16) | (dev & 0xffff));
                        }
                    }
                }
            }
        }
    }

    if let Some(last) = current.take() {
        results.push(last);
    }

    results
}

fn parse_usbip_speed_label(text: &str) -> Option<UsbSpeed> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("super speed+") || lower.contains("superplus") || lower.contains("10000mbps")
    {
        Some(UsbSpeed::SuperPlus)
    } else if lower.contains("super speed") || lower.contains("5000mbps") {
        Some(UsbSpeed::Super)
    } else if lower.contains("high speed") || lower.contains("480mbps") {
        Some(UsbSpeed::High)
    } else if lower.contains("full speed") || lower.contains("12mbps") {
        Some(UsbSpeed::Full)
    } else if lower.contains("low speed") || lower.contains("1.5mbps") {
        Some(UsbSpeed::Low)
    } else {
        None
    }
}

// ============================================================================
// 2. `usbipd-win` (Host A Non-WinUSB Sharing Helper) CLI Builders & Parsers
// ============================================================================

/// Builds safe argv for `usbipd.exe state` (JSON output in `usbipd-win` v4+).
pub fn build_usbipd_state_args() -> Vec<String> {
    vec!["state".to_string()]
}

/// Builds safe argv for `usbipd.exe list`.
pub fn build_usbipd_list_args() -> Vec<String> {
    vec!["list".to_string()]
}

/// Builds safe argv for `usbipd.exe bind --busid <busid> [--force]`.
pub fn build_usbipd_bind_args(busid: &str, force: bool) -> Result<Vec<String>> {
    validate_busid(busid)?;
    let mut args = vec!["bind".to_string(), "--busid".to_string(), busid.to_string()];
    if force {
        args.push("--force".to_string());
    }
    Ok(args)
}

/// Builds safe argv for `usbipd.exe unbind --busid <busid>`.
pub fn build_usbipd_unbind_args(busid: &str) -> Result<Vec<String>> {
    validate_busid(busid)?;
    Ok(vec![
        "unbind".to_string(),
        "--busid".to_string(),
        busid.to_string(),
    ])
}

/// Structured device entry returned by `usbipd state` JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct UsbipdDeviceState {
    #[serde(default)]
    pub bus_id: Option<String>,
    #[serde(default)]
    pub client_ip_address: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub instance_id: String,
    #[serde(default)]
    pub is_forced: bool,
    #[serde(default)]
    pub persisted_guid: Option<String>,
    #[serde(default)]
    pub stub_instance_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UsbipdStateEnvelope {
    #[serde(default)]
    devices: Vec<UsbipdDeviceState>,
}

/// Parses JSON emitted by `usbipd state`.
pub fn parse_usbipd_state_json(json: &str) -> Result<Vec<UsbipdDeviceState>> {
    let env: UsbipdStateEnvelope = serde_json::from_str(json)
        .map_err(|e| SysError::Driver(format!("failed to parse `usbipd state` JSON: {e}")))?;
    Ok(env.devices)
}

/// Fallback parsed row from `usbipd list` human-readable table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbipdListEntry {
    pub busid: String,
    pub vid: u16,
    pub pid: u16,
    pub device: String,
    pub state: String,
}

/// Parses tabular `usbipd list` output (`Connected:` section).
pub fn parse_usbipd_list_output(stdout: &str) -> Vec<UsbipdListEntry> {
    let mut entries = Vec::new();
    let mut in_connected = true;

    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("Connected:") {
            in_connected = true;
            continue;
        }
        if line.starts_with("Persisted:") {
            in_connected = false;
            continue;
        }
        if !in_connected || line.starts_with("BUSID") {
            continue;
        }

        // Format: `1-4    18d1:4ee7  Google Pixel ADB Interface                 Shared`
        let mut tokens = line.split_whitespace();
        let Some(busid) = tokens.next() else {
            continue;
        };
        let Some(vid_pid) = tokens.next() else {
            continue;
        };
        let Some((vid_s, pid_s)) = vid_pid.split_once(':') else {
            continue;
        };
        let (Ok(vid), Ok(pid)) = (
            u16::from_str_radix(vid_s, 16),
            u16::from_str_radix(pid_s, 16),
        ) else {
            continue;
        };

        // Locate tail after vid_pid in the original line to split device name vs state
        // by 2+ consecutive spaces (column delimiter used by usbipd-win).
        let Some(after_vp_idx) = line.find(vid_pid).map(|i| i + vid_pid.len()) else {
            continue;
        };
        let remainder = line[after_vp_idx..].trim();
        let (device, state) = split_trailing_column(remainder);
        entries.push(UsbipdListEntry {
            busid: busid.to_string(),
            vid,
            pid,
            device,
            state,
        });
    }

    entries
}

fn split_trailing_column(text: &str) -> (String, String) {
    // Find the last run of >=2 spaces separating DEVICE and STATE.
    if let Some(pos) = text.rfind("  ") {
        let dev = text[..pos].trim().to_string();
        let state = text[pos..].trim().to_string();
        if !dev.is_empty() && !state.is_empty() {
            return (dev, state);
        }
    }
    (text.to_string(), String::new())
}

// ============================================================================
// 3. Windows PnP Location Path Companion-Port Pairing
// ============================================================================

/// Parsed Windows PnP USB location path, e.g.
/// `PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(3)#USB(1)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsUsbLocation {
    /// PCI host controller prefix (e.g. `PCIROOT(0)#PCI(1400)`).
    pub controller_prefix: String,
    /// Root hub index inside the controller (`USBROOT(N)`).
    pub usb_root: u32,
    /// Port chain (`USB(p1)#USB(p2)...`).
    pub port_chain: Vec<u8>,
}

/// Parses a Windows `DEVPKEY_Device_LocationPaths` USB string.
pub fn parse_windows_location_path(path: &str) -> Option<WindowsUsbLocation> {
    let upper = path.trim().to_ascii_uppercase();
    let root_marker = "#USBROOT(";
    let root_idx = upper.find(root_marker)?;
    let controller_prefix = upper[..root_idx].to_string();
    let after_root = &upper[root_idx + root_marker.len()..];
    let close_idx = after_root.find(')')?;
    let usb_root: u32 = after_root[..close_idx].parse().ok()?;

    let mut port_chain = Vec::new();
    let tail = &after_root[close_idx + 1..];
    for seg in tail.split('#') {
        if let Some(inner) = seg.strip_prefix("USB(").and_then(|s| s.strip_suffix(')')) {
            if let Ok(port) = inner.parse::<u8>() {
                port_chain.push(port);
            }
        }
    }
    if port_chain.is_empty() {
        return None;
    }

    Some(WindowsUsbLocation {
        controller_prefix,
        usb_root,
        port_chain,
    })
}

/// USB base class code for hubs (`USB_CLASS_HUB`).
const USB_CLASS_HUB: u8 = 0x09;

/// Returns `true` if `device` is a USB hub (`device_class == 0x09`).
fn is_usb_hub(device: &EnumeratedUsbDevice) -> bool {
    device.summary.device_class == USB_CLASS_HUB
}

/// Returns `true` if another simultaneously connected physical non-hub device
/// currently occupies `candidate`.
///
/// A single physical USB receptacle can accept only one plug at a time, so a
/// port currently occupied by a different leaf device cannot be a USB2/USB3
/// companion port of `device`.
fn is_occupied_by_other_leaf(
    candidate: &PortAddress,
    device: &EnumeratedUsbDevice,
    all_devices: &[EnumeratedUsbDevice],
) -> bool {
    all_devices.iter().any(|other| {
        !is_usb_hub(other)
            && other.device_id != device.device_id
            && other.port_address() == *candidate
    })
}

/// Returns `true` when `hub_a` and `hub_b` represent the paired USB 2.0 and
/// USB 3.x halves of one physical dual-speed hub on the same xHCI root hub.
fn are_paired_dual_speed_hubs(hub_a: &EnumeratedUsbDevice, hub_b: &EnumeratedUsbDevice) -> bool {
    if hub_a.device_id == hub_b.device_id || !is_usb_hub(hub_a) || !is_usb_hub(hub_b) {
        return false;
    }

    let vendor_matches = hub_a.summary.vid == hub_b.summary.vid
        || match (
            hub_a.summary.manufacturer.as_deref(),
            hub_b.summary.manufacturer.as_deref(),
        ) {
            (Some(ma), Some(mb)) => {
                let ma = ma.trim();
                let mb = mb.trim();
                !ma.is_empty() && ma.eq_ignore_ascii_case(mb)
            }
            _ => false,
        };

    let speed_a = hub_a.summary.speed;
    let speed_b = hub_b.summary.speed;
    match (speed_a, speed_b) {
        (UsbSpeed::Unknown, _) | (_, UsbSpeed::Unknown) => {
            // If speed is unknown on either hub, require exact vendor match.
            hub_a.summary.vid == hub_b.summary.vid
        }
        (a, b) => vendor_matches && (a.is_super_speed() != b.is_super_speed()),
    }
}

/// Resolves Windows companion USB2/USB3 port candidates for `device` using the
/// full live [`EnumeratedUsbDevice`] snapshot.
///
/// Key invariants:
/// 1. **Never** pairs `device` with a port currently occupied by a different
///    simultaneously connected non-hub leaf device (`device_class != 9`).
/// 2. Pairs a downstream port `[hub_a..., suffix...]` with a virtual companion
///    `[hub_b..., suffix...]` only when `hub_a` and `hub_b` are an actual
///    paired USB2/USB3 dual-speed hub on the same PCI controller (matching
///    vendor + opposite USB2/USB3 speed tiers, or matching hub chain across
///    different `USBROOT`s), and the target companion port is unoccupied.
/// 3. Keeps cross-`USBROOT` pairing (`a.usb_root != b.usb_root && same
///    port_chain`) only when the target companion port is not occupied by an
///    unrelated leaf device.
pub fn find_windows_companion_ports_from_devices(
    device: &EnumeratedUsbDevice,
    all_devices: &[EnumeratedUsbDevice],
) -> Vec<PortAddress> {
    let primary = device.port_address();
    let parsed_primary: Vec<WindowsUsbLocation> = device
        .windows_location_paths
        .iter()
        .filter_map(|p| parse_windows_location_path(p))
        .collect();
    if parsed_primary.is_empty() {
        return Vec::new();
    }

    let parsed_devices: Vec<(&EnumeratedUsbDevice, Vec<WindowsUsbLocation>)> = all_devices
        .iter()
        .map(|d| {
            let locs = d
                .windows_location_paths
                .iter()
                .filter_map(|p| parse_windows_location_path(p))
                .collect();
            (d, locs)
        })
        .collect();

    let hubs: Vec<(&EnumeratedUsbDevice, &[WindowsUsbLocation])> = parsed_devices
        .iter()
        .filter(|(d, _)| is_usb_hub(d))
        .map(|(d, locs)| (*d, locs.as_slice()))
        .collect();

    let mut companions = Vec::new();
    let mut try_push = |candidate: PortAddress| {
        if candidate != primary
            && !companions.contains(&candidate)
            && !is_occupied_by_other_leaf(&candidate, device, all_devices)
        {
            companions.push(candidate);
        }
    };

    // 1. Paired dual-speed external/internal hub resolution:
    //    If `device` sits behind `hub_a` at `a.port_chain[..prefix_len]` and
    //    `hub_b` is its paired opposite-speed hub half on the same controller,
    //    map `[hub_a..., suffix...]` -> `[hub_b..., suffix...]`.
    for a in &parsed_primary {
        for prefix_len in 1..a.port_chain.len() {
            let hub_a_chain = &a.port_chain[..prefix_len];
            let suffix = &a.port_chain[prefix_len..];

            for (hub_a, hub_a_locs) in &hubs {
                let matches_hub_a = hub_a_locs.iter().any(|loc| {
                    loc.controller_prefix == a.controller_prefix
                        && loc.usb_root == a.usb_root
                        && loc.port_chain == hub_a_chain
                });
                if !matches_hub_a {
                    continue;
                }

                for (hub_b, hub_b_locs) in &hubs {
                    if hub_b.device_id == hub_a.device_id {
                        continue;
                    }
                    for loc_b in *hub_b_locs {
                        if loc_b.controller_prefix != a.controller_prefix {
                            continue;
                        }
                        let is_partner_hub = if loc_b.usb_root == a.usb_root {
                            loc_b.port_chain.len() == hub_a_chain.len()
                                && loc_b.port_chain != hub_a_chain
                                && are_paired_dual_speed_hubs(hub_a, hub_b)
                        } else {
                            loc_b.port_chain == hub_a_chain
                        };
                        if !is_partner_hub {
                            continue;
                        }

                        let mut cand_chain = loc_b.port_chain.clone();
                        cand_chain.extend_from_slice(suffix);
                        try_push(PortAddress::new(hub_b.bus_id.clone(), cand_chain));
                    }
                }
            }
        }
    }

    // 2. Cross-USBROOT pairing on the same PCI controller (`a.usb_root != b.usb_root`,
    //    identical `port_chain`), guarded against any occupied leaf device.
    for a in &parsed_primary {
        for (other, other_locs) in &parsed_devices {
            if other.device_id == device.device_id {
                continue;
            }
            let shares_controller_other_root = other_locs
                .iter()
                .any(|b| b.controller_prefix == a.controller_prefix && b.usb_root != a.usb_root);
            if shares_controller_other_root {
                try_push(PortAddress::new(other.bus_id.clone(), a.port_chain.clone()));
            }
        }
    }

    companions
}

/// Resolves Windows companion USB2/USB3 port candidates from raw
/// `(PortAddress, location_paths)` pairs across distinct `USBROOT`s on the same
/// PCI controller.
///
/// Prefer [`find_windows_companion_ports_from_devices`] when the full
/// [`EnumeratedUsbDevice`] list is available so dual-speed hub pairing and
/// simultaneous-occupancy guards are enforced accurately.
pub fn find_windows_companion_ports(
    primary: &PortAddress,
    primary_location_paths: &[String],
    peers: &[(PortAddress, Vec<String>)],
) -> Vec<PortAddress> {
    let parsed_primary: Vec<WindowsUsbLocation> = primary_location_paths
        .iter()
        .filter_map(|p| parse_windows_location_path(p))
        .collect();
    if parsed_primary.is_empty() {
        return Vec::new();
    }

    let mut companions = Vec::new();
    for (peer_addr, peer_paths) in peers {
        if peer_addr == primary || companions.contains(peer_addr) {
            continue;
        }
        let peer_locs: Vec<WindowsUsbLocation> = peer_paths
            .iter()
            .filter_map(|p| parse_windows_location_path(p))
            .collect();

        let matched = parsed_primary.iter().any(|a| {
            peer_locs.iter().any(|b| {
                a.controller_prefix == b.controller_prefix
                    && a.usb_root != b.usb_root
                    && a.port_chain == b.port_chain
            })
        });

        if matched {
            companions.push(peer_addr.clone());
        }
    }

    companions
}

// ============================================================================
// 4. Windows Doctor Driver Detection Parsers
// ============================================================================

/// Evaluates Windows native WinUSB host enumeration readiness into a [`DoctorReport`].
pub fn evaluate_winusb_host_check(
    enumeration_result: std::result::Result<usize, &str>,
) -> DoctorReport {
    match enumeration_result {
        Ok(device_count) => DoctorReport {
            name: "windows.host.winusb".to_string(),
            role: DoctorRole::HostShare,
            optional: false,
            status: DoctorStatus::Ok,
            summary: format!(
                "WinUSB native host sharing ready ({device_count} USB device(s) visible via nusb — zero extra drivers needed for WinUSB devices)"
            ),
            remediation: None,
        },
        Err(err) => DoctorReport {
            name: "windows.host.winusb".to_string(),
            role: DoctorRole::HostShare,
            optional: false,
            status: DoctorStatus::Fail,
            summary: format!("WinUSB native USB enumeration failed: {err}"),
            remediation: Some(
                "Verify Windows USB device access permissions and WinUSB driver availability."
                    .to_string(),
            ),
        },
    }
}

/// Evaluates `sc query usbip2_ude` stdout/exit status into a [`DoctorReport`].
pub fn evaluate_usbip_win2_service_check(
    sc_succeeded: bool,
    sc_stdout: &str,
    usbip_exe_found: bool,
) -> DoctorReport {
    let running = sc_succeeded && sc_stdout.to_ascii_uppercase().contains("RUNNING");
    let installed = sc_succeeded && sc_stdout.to_ascii_uppercase().contains("USBIP2_UDE");

    if running && usbip_exe_found {
        DoctorReport {
            name: "windows.client.usbip_win2".to_string(),
            role: DoctorRole::ClientReceive,
            optional: false,
            status: DoctorStatus::Ok,
            summary: "usbip-win2 UDE driver (`usbip2_ude`) is RUNNING and `usbip.exe` is available"
                .to_string(),
            remediation: None,
        }
    } else if installed {
        DoctorReport {
            name: "windows.client.usbip_win2".to_string(),
            role: DoctorRole::ClientReceive,
            optional: false,
            status: DoctorStatus::Warn,
            summary: format!(
                "usbip2_ude driver detected (running={running}, usbip.exe_found={usbip_exe_found})"
            ),
            remediation: Some(format!(
                "Ensure the usbip-win2 UDE device is enabled in Device Manager and `usbip.exe` is on PATH. {USBIP_WIN2_INSTALL_GUIDE}"
            )),
        }
    } else {
        DoctorReport {
            name: "windows.client.usbip_win2".to_string(),
            role: DoctorRole::ClientReceive,
            optional: false,
            status: DoctorStatus::Fail,
            summary: "usbip-win2 UDE virtual USB client driver (`usbip2_ude`) not detected"
                .to_string(),
            remediation: Some(USBIP_WIN2_INSTALL_GUIDE.to_string()),
        }
    }
}

/// Evaluates `usbipd.exe` presence into a [`DoctorReport`].
pub fn evaluate_usbipd_win_check(usbipd_version: Option<&str>) -> DoctorReport {
    match usbipd_version {
        Some(ver) => DoctorReport {
            name: "windows.host.usbipd_win".to_string(),
            role: DoctorRole::HostShare,
            optional: true,
            status: DoctorStatus::Ok,
            summary: format!(
                "usbipd-win available ({}) — ready for sharing non-WinUSB phones and vendor-driver boards",
                ver.trim()
            ),
            remediation: None,
        },
        None => DoctorReport {
            name: "windows.host.usbipd_win".to_string(),
            role: DoctorRole::HostShare,
            optional: true,
            status: DoctorStatus::Warn,
            summary: "usbipd-win not installed (optional; needed only for sharing non-WinUSB phones/boards bound to vendor drivers)".to_string(),
            remediation: Some(format!("Install via winget: `{USBIPD_WIN_WINGET_CMD}`")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_busid_blocks_injection() {
        assert!(validate_busid("1-2.3").is_ok());
        assert!(validate_busid("2-14").is_ok());
        assert!(validate_busid("").is_err());
        assert!(validate_busid("--force").is_err());
        assert!(validate_busid("1-2; calc.exe").is_err());
        assert!(validate_busid("1-2 & whoami").is_err());
    }

    #[test]
    fn build_usbip_win2_and_usbipd_args() {
        let attach =
            build_usbip_win2_attach_args("127.0.0.1".parse().unwrap(), 32400, "1-2.3").unwrap();
        assert_eq!(
            attach,
            vec![
                "--tcp-port",
                "32400",
                "attach",
                "-r",
                "127.0.0.1",
                "-b",
                "1-2.3"
            ]
        );
        assert!(build_usbip_win2_attach_args("127.0.0.1".parse().unwrap(), 0, "1-2").is_err());

        assert_eq!(build_usbip_win2_detach_args(2), vec!["detach", "-p", "2"]);
        assert_eq!(build_usbip_win2_port_args(), vec!["port"]);

        assert_eq!(
            build_usbipd_bind_args("1-4", true).unwrap(),
            vec!["bind", "--busid", "1-4", "--force"]
        );
        assert_eq!(
            build_usbipd_unbind_args("1-4").unwrap(),
            vec!["unbind", "--busid", "1-4"]
        );
    }

    #[test]
    fn parse_usbip_win2_port_and_attach_output() {
        let port_stdout = "\
Imported USB devices
====================
Port 00: <Port in Use> at High Speed(480Mbps)
       Google Inc. : Pixel (18d1:4ee7)
       1-2 -> usbip://127.0.0.1:32400/1-2
           -> remote bus/dev 001/002
Port 01: <Port in Use> at Super Speed(5000Mbps)
       STMicroelectronics : STM32 BOOTLOADER (0483:df11)
       2-3.1 -> usbip://127.0.0.1:32400/2-3.1
           -> remote bus/dev 002/007
";
        let ports = parse_usbip_win2_port_output(port_stdout);
        assert_eq!(ports.len(), 2);

        assert_eq!(ports[0].rhport, 0);
        assert_eq!(ports[0].hub_speed, HubSpeed::HighSpeed);
        assert_eq!(ports[0].status, VhciPortStatus::Used);
        assert_eq!(ports[0].busid.as_deref(), Some("1-2"));
        assert_eq!(ports[0].devid, Some((1 << 16) | 2));
        assert_eq!(ports[0].speed, Some(UsbSpeed::High));

        assert_eq!(ports[1].rhport, 1);
        assert_eq!(ports[1].hub_speed, HubSpeed::SuperSpeed);
        assert_eq!(ports[1].busid.as_deref(), Some("2-3.1"));
        assert_eq!(ports[1].devid, Some((2 << 16) | 7));
        assert_eq!(ports[1].speed, Some(UsbSpeed::Super));

        assert_eq!(
            parse_usbip_win2_attach_output("usbip: info: succesfully attached to port 3\n", ""),
            Some(3)
        );
        assert_eq!(
            parse_usbip_win2_attach_output("", "attached to port 0"),
            Some(0)
        );
    }

    #[test]
    fn parse_usbipd_state_json_and_list_output() {
        let json = r#"{
            "Devices": [
                {
                    "BusId": "1-4",
                    "ClientIPAddress": null,
                    "Description": "Google Pixel ADB Interface",
                    "InstanceId": "USB\\VID_18D1&PID_4EE7\\ABC123",
                    "IsForced": false,
                    "PersistedGuid": "11111111-2222-3333-4444-555555555555",
                    "StubInstanceId": null
                }
            ]
        }"#;
        let devices = parse_usbipd_state_json(json).unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].bus_id.as_deref(), Some("1-4"));
        assert_eq!(
            devices[0].description.as_deref(),
            Some("Google Pixel ADB Interface")
        );

        let list_out = "\
Connected:
BUSID  VID:PID    DEVICE                                                        STATE
1-4    18d1:4ee7  Google Pixel ADB Interface                                    Shared
2-1    10c4:ea60  Silicon Labs CP210x USB to UART Bridge (COM3)                 Not shared

Persisted:
GUID                                  DEVICE
11111111-2222-3333-4444-555555555555  Google Pixel ADB Interface
";
        let rows = parse_usbipd_list_output(list_out);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].busid, "1-4");
        assert_eq!(rows[0].vid, 0x18d1);
        assert_eq!(rows[0].pid, 0x4ee7);
        assert_eq!(rows[0].state, "Shared");
        assert_eq!(rows[1].busid, "2-1");
        assert_eq!(rows[1].state, "Not shared");
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_win_device(
        id: &str,
        bus_id: &str,
        port_chain: Vec<u8>,
        location_path: &str,
        vid: u16,
        pid: u16,
        device_class: u8,
        speed: UsbSpeed,
    ) -> EnumeratedUsbDevice {
        EnumeratedUsbDevice {
            device_id: id.to_string(),
            bus_id: bus_id.to_string(),
            port_chain: port_chain.clone(),
            busnum: None,
            device_address: 1,
            busid: crate::format_busid(bus_id, &port_chain),
            devid: 0x0e33_0001,
            sysfs_path: None,
            location_id: None,
            windows_instance_id: Some(format!("USB\\VID_{vid:04X}&PID_{pid:04X}\\{id}")),
            windows_location_paths: vec![location_path.to_string()],
            windows_driver: None,
            summary: crate::UsbDeviceSummary {
                vid,
                pid,
                manufacturer: None,
                product: None,
                serial: None,
                speed,
                device_class,
                device_subclass: 0,
                device_protocol: 0,
                interfaces: Vec::new(),
                inferred_mode: crate::InferredDeviceMode::Unknown,
            },
        }
    }

    #[test]
    fn windows_location_path_companion_pairing() {
        let loc =
            parse_windows_location_path("PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(3)#USB(2)").unwrap();
        assert_eq!(loc.controller_prefix, "PCIROOT(0)#PCI(1400)");
        assert_eq!(loc.usb_root, 0);
        assert_eq!(loc.port_chain, vec![3, 2]);

        // Paired dual-speed hub: USB2 half on [3] + USB3 half on [15] (same vendor, opposite speed).
        // Phone sits on USB2 [3, 2]; companion port [15, 2] is UNOCCUPIED -> cleanly resolved!
        let hub_hs = sample_win_device(
            "hub-hs",
            "3635",
            vec![3],
            "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(3)",
            0x2109,
            0x2817,
            0x09,
            UsbSpeed::High,
        );
        let hub_ss = sample_win_device(
            "hub-ss",
            "3635",
            vec![15],
            "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(15)",
            0x2109,
            0x0817,
            0x09,
            UsbSpeed::Super,
        );
        let phone = sample_win_device(
            "phone",
            "3635",
            vec![3, 2],
            "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(3)#USB(2)",
            0x18d1,
            0x4ee7,
            0x00,
            UsbSpeed::High,
        );
        let unrelated = sample_win_device(
            "unrelated",
            "3635",
            vec![15, 4],
            "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(15)#USB(4)",
            0x0781,
            0x5581,
            0x00,
            UsbSpeed::Super,
        );

        let companions = find_windows_companion_ports_from_devices(
            &phone,
            &[hub_hs, hub_ss, phone.clone(), unrelated],
        );
        assert_eq!(companions, vec![PortAddress::new("3635", vec![15, 2])]);

        // Cross-USBROOT Case 1: different USBROOT on same controller with identical port_chain.
        let primary = PortAddress::new("101", vec![2]);
        let cross_root = PortAddress::new("102", vec![2]);
        let legacy = find_windows_companion_ports(
            &primary,
            &["PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(2)".to_string()],
            &[(
                cross_root.clone(),
                vec!["PCIROOT(0)#PCI(1400)#USBROOT(1)#USB(2)".to_string()],
            )],
        );
        assert_eq!(legacy, vec![cross_root]);
    }

    #[test]
    fn windows_simultaneously_connected_leaf_devices_never_hijack_as_companions() {
        // Exact live regression scenario:
        // - Hub `3635-13` (USB3) + USB flash drive `3635-13.1`
        // - Hub `3635-5` (USB2) + A4Tech HID mouse `3635-5.1`
        // Even when the two hubs share VID & opposite speeds, `3635-5.1` is
        // physically occupied by the mouse at the exact same time, so
        // `3635-13.1` MUST NEVER list `3635-5.1` as a companion port!
        let hub_13 = sample_win_device(
            "hub-13",
            "3635",
            vec![13],
            "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(13)",
            0x05e3,
            0x0626,
            0x09,
            UsbSpeed::Super,
        );
        let usb_disk = sample_win_device(
            "usb-disk",
            "3635",
            vec![13, 1],
            "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(13)#USB(1)",
            0x0781,
            0x5581,
            0x00,
            UsbSpeed::Super,
        );
        let hub_5 = sample_win_device(
            "hub-5",
            "3635",
            vec![5],
            "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(5)",
            0x05e3,
            0x0610,
            0x09,
            UsbSpeed::High,
        );
        let a4tech_mouse = sample_win_device(
            "a4tech-mouse",
            "3635",
            vec![5, 1],
            "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(5)#USB(1)",
            0x09da,
            0x2268,
            0x00,
            UsbSpeed::Full,
        );

        let all = [hub_13, usb_disk.clone(), hub_5, a4tech_mouse.clone()];

        let disk_companions = find_windows_companion_ports_from_devices(&usb_disk, &all);
        assert!(
            disk_companions.is_empty(),
            "USB disk on 3635-13.1 must NOT hijack occupied mouse on 3635-5.1; got {disk_companions:?}"
        );

        let mouse_companions = find_windows_companion_ports_from_devices(&a4tech_mouse, &all);
        assert!(
            mouse_companions.is_empty(),
            "HID mouse on 3635-5.1 must NOT hijack occupied USB disk on 3635-13.1; got {mouse_companions:?}"
        );

        // Two unrelated hubs of different vendors must also never pair even if target port is empty.
        let other_hub_a = sample_win_device(
            "hub-a",
            "3635",
            vec![13],
            "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(13)",
            0x0bda,
            0x0411,
            0x09,
            UsbSpeed::Super,
        );
        let other_hub_b = sample_win_device(
            "hub-b",
            "3635",
            vec![5],
            "PCIROOT(0)#PCI(1400)#USBROOT(0)#USB(5)",
            0x05e3,
            0x0610,
            0x09,
            UsbSpeed::High,
        );
        let disk_only_companions = find_windows_companion_ports_from_devices(
            &usb_disk,
            &[other_hub_a, other_hub_b, usb_disk.clone()],
        );
        assert!(
            disk_only_companions.is_empty(),
            "hubs with different vendors must not pair; got {disk_only_companions:?}"
        );
    }

    #[test]
    fn windows_doctor_evaluators() {
        let winusb_ok = evaluate_winusb_host_check(Ok(3));
        assert_eq!(winusb_ok.name, "windows.host.winusb");
        assert_eq!(winusb_ok.role, DoctorRole::HostShare);
        assert!(!winusb_ok.optional);
        assert_eq!(winusb_ok.status, DoctorStatus::Ok);

        let winusb_err = evaluate_winusb_host_check(Err("access denied"));
        assert_eq!(winusb_err.name, "windows.host.winusb");
        assert_eq!(winusb_err.role, DoctorRole::HostShare);
        assert!(!winusb_err.optional);
        assert_eq!(winusb_err.status, DoctorStatus::Fail);

        let ok = evaluate_usbip_win2_service_check(
            true,
            "SERVICE_NAME: usbip2_ude\n        STATE              : 4  RUNNING\n",
            true,
        );
        assert_eq!(ok.name, "windows.client.usbip_win2");
        assert_eq!(ok.role, DoctorRole::ClientReceive);
        assert!(!ok.optional);
        assert_eq!(ok.status, DoctorStatus::Ok);

        let missing = evaluate_usbip_win2_service_check(false, "", false);
        assert_eq!(missing.name, "windows.client.usbip_win2");
        assert_eq!(missing.role, DoctorRole::ClientReceive);
        assert!(!missing.optional);
        assert_eq!(missing.status, DoctorStatus::Fail);
        assert!(missing.remediation.unwrap().contains("usbip-win2"));

        let present_usbipd = evaluate_usbipd_win_check(Some("4.3.0"));
        assert_eq!(present_usbipd.name, "windows.host.usbipd_win");
        assert_eq!(present_usbipd.role, DoctorRole::HostShare);
        assert!(present_usbipd.optional);
        assert_eq!(present_usbipd.status, DoctorStatus::Ok);

        let missing_usbipd = evaluate_usbipd_win_check(None);
        assert_eq!(missing_usbipd.name, "windows.host.usbipd_win");
        assert_eq!(missing_usbipd.role, DoctorRole::HostShare);
        assert!(missing_usbipd.optional);
        assert_eq!(missing_usbipd.status, DoctorStatus::Warn);
        assert!(missing_usbipd.remediation.unwrap().contains("winget"));
    }
}
