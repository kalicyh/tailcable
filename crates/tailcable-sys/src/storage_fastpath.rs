//! Cross-platform USB Mass Storage File-Level Fast-Path helpers:
//! - Host-side USB physical device -> mounted volume path resolution (macOS IOKit
//!   `ioreg` + `diskutil apfs list` + `/sbin/mount`, Linux sysfs + `/proc/mounts`).
//! - Client-side WebDAV auto-mount and safe unmount (macOS `mount_webdav`/`umount`,
//!   Windows `net use`, Linux `gio mount`).
//!
//! Pure parsing, sanitization, matching, and security validation logic is compiled
//! and unit-tested unconditionally across all operating systems.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{EnumeratedUsbDevice, Result, SysError};

/// A single mounted filesystem partition belonging to a physical USB storage device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountedUsbVolume {
    pub volume_name: String,
    pub mount_path: PathBuf,
    pub bsd_device: Option<String>,
}

/// Resolved filesystem export root for a physical USB Mass Storage device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageExportRoot {
    SingleVolume {
        name: String,
        path: PathBuf,
    },
    MultiVolume {
        label: String,
        volumes: Vec<MountedUsbVolume>,
    },
}

impl StorageExportRoot {
    /// Returns the human-readable display name of this exported storage root.
    pub fn display_name(&self) -> &str {
        match self {
            Self::SingleVolume { name, .. } => name.as_str(),
            Self::MultiVolume { label, .. } => label.as_str(),
        }
    }
}

/// Result of attempting to mount a remote WebDAV USB storage volume on the client OS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageMountInfo {
    pub mount_path: Option<PathBuf>,
    pub webdav_url: String,
    pub volume_name: String,
    pub auto_mounted: bool,
    pub note: Option<String>,
}

/// Returns the default client directory root where TailCable mounts remote USB drives
/// (`$HOME/TailCable/Drives` on Unix, `%USERPROFILE%\TailCable\Drives` on Windows).
pub fn default_storage_mount_root() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            if !profile.is_empty() {
                return PathBuf::from(profile).join("TailCable").join("Drives");
            }
        }
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            if !local_app_data.is_empty() {
                return PathBuf::from(local_app_data)
                    .join("TailCable")
                    .join("Drives");
            }
        }
        std::env::temp_dir().join("TailCable").join("Drives")
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home).join("TailCable").join("Drives");
            }
        }
        PathBuf::from("/tmp/TailCable/Drives")
    }
}

/// Sanitizes a volume or slot label into a safe single directory name component.
///
/// Preserves Unicode / CJK characters cleanly while removing path separators,
/// control/NUL characters, traversal sequences (`..`), leading/trailing dots,
/// and Windows reserved device names.
pub fn sanitize_volume_dir_name(name: &str, fallback_slot: &str) -> String {
    fn clean_once(raw: &str) -> String {
        let mut out = String::new();
        let mut prev_sep = false;
        for ch in raw.trim().chars() {
            if ch == '\0'
                || ch.is_control()
                || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                if !out.is_empty() && !prev_sep {
                    out.push('_');
                    prev_sep = true;
                }
                continue;
            }
            out.push(ch);
            prev_sep = false;
        }

        // Collapse any `..` runs so traversal sequences can never appear.
        while out.contains("..") {
            out = out.replace("..", "_");
        }

        // Strip leading dots/spaces/underscores and trailing dots/spaces (Windows & dotfiles).
        let trimmed = out
            .trim_start_matches(|c: char| c == '.' || c.is_whitespace() || c == '_')
            .trim_end_matches(|c: char| c == '.' || c.is_whitespace() || c == '_');

        // Bound length safely on UTF-8 char boundary.
        let bounded: String = trimmed.chars().take(64).collect();
        let bounded = bounded
            .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
            .to_string();

        if bounded.is_empty() || is_windows_reserved_name(&bounded) {
            String::new()
        } else {
            bounded
        }
    }

    let primary = clean_once(name);
    if !primary.is_empty() {
        return primary;
    }
    let fallback = clean_once(fallback_slot);
    if !fallback.is_empty() {
        return fallback;
    }
    "usb-drive".to_string()
}

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Sanitizes a volume label into a clean, whitespace-free, single-segment ASCII
/// NFSv3 export name (`[A-Za-z0-9_-]+`, max 48 chars, fallback `"TailCable"`).
///
/// Ensures `mount_nfs` remote specs (`TailCable.localhost:/<seg>`) never contain
/// spaces, slashes, or escaping quirks while the local mountpoint folder still
/// preserves the full Unicode display name (`~/TailCable/Drives/Drive E`).
pub fn sanitize_nfs_export_segment(volume_name: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = false;
    for ch in volume_name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_sep = false;
        } else if (ch == '-' || ch == '_') && !out.is_empty() && !prev_sep {
            out.push(ch);
            prev_sep = true;
        } else if !out.is_empty() && !prev_sep {
            out.push('_');
            prev_sep = true;
        }
    }
    let trimmed = out.trim_matches(['_', '-']);
    let bounded: String = trimmed.chars().take(48).collect();
    let bounded = bounded.trim_matches(['_', '-']);
    if bounded.is_empty() {
        "TailCable".to_string()
    } else {
        bounded.to_string()
    }
}

/// Builds the macOS `/sbin/mount_nfs -o ...` option string for TailCable's
/// local loopback NFSv3 bridge on `port`.
pub fn build_macos_mount_nfs_options(port: u16) -> String {
    format!(
        "vers=3,tcp,port={port},mountport={port},locallocks,soft,intr,timeo=15,retrans=2,deadtimeout=10,rsize=131072,wsize=131072,nfc"
    )
}

/// Returns `true` if `mount_nfs` output indicates a hostname resolution error
/// for `TailCable.localhost` so the caller can automatically retry `127.0.0.1`.
pub fn is_macos_nfs_host_lookup_error(stderr: &str, stdout: &str) -> bool {
    let combined = format!("{stderr} {stdout}").to_ascii_lowercase();
    [
        "nodename",
        "not known",
        "lookup",
        "resolve",
        "unknown host",
        "servname",
    ]
    .iter()
    .any(|needle| combined.contains(needle))
}

/// Validates a local WebDAV bridge URL (`http://` or `https://`), strictly
/// restricting the host to loopback (`127.0.0.1`, `[::1]`, `localhost`, or
/// `TailCable.localhost`, case-insensitive) and rejecting userinfo (`@`),
/// whitespace, control characters, or non-numeric/zero ports.
pub fn validate_webdav_url(url: &str) -> Result<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(SysError::InvalidArgument(format!(
            "invalid WebDAV URL: {url:?}"
        )));
    }
    let after_scheme = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .ok_or_else(|| SysError::InvalidArgument(format!("invalid WebDAV URL: {url:?}")))?;

    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(SysError::InvalidArgument(format!(
            "invalid WebDAV URL authority: {url:?}"
        )));
    }

    let (host, port_opt) = if let Some(rest) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            return Err(SysError::InvalidArgument(format!(
                "malformed IPv6 host in WebDAV URL: {url:?}"
            )));
        };
        let port = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return Err(SysError::InvalidArgument(format!(
                "malformed port in WebDAV URL: {url:?}"
            )));
        };
        (format!("[{ipv6}]"), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (h.to_string(), Some(p))
    } else {
        (authority.to_string(), None)
    };

    if let Some(p) = port_opt {
        let port_num: u16 = p.parse().map_err(|_| {
            SysError::InvalidArgument(format!("invalid port in WebDAV URL: {url:?}"))
        })?;
        if port_num == 0 {
            return Err(SysError::InvalidArgument(format!(
                "port must be non-zero in WebDAV URL: {url:?}"
            )));
        }
    }

    let host_allowed = host == "127.0.0.1"
        || host == "[::1]"
        || host.eq_ignore_ascii_case("localhost")
        || host.eq_ignore_ascii_case("tailcable.localhost");
    if !host_allowed {
        return Err(SysError::InvalidArgument(format!(
            "WebDAV URL host `{host}` is not an allowed loopback host (127.0.0.1, [::1], localhost, TailCable.localhost)"
        )));
    }

    Ok(trimmed.to_string())
}

/// Converts an `http://` / `https://` WebDAV URL into `dav://` / `davs://` for Linux `gio`.
pub fn http_to_dav_url(webdav_url: &str) -> Result<String> {
    let valid = validate_webdav_url(webdav_url)?;
    if let Some(rest) = valid.strip_prefix("http://") {
        Ok(format!("dav://{rest}"))
    } else if let Some(rest) = valid.strip_prefix("https://") {
        Ok(format!("davs://{rest}"))
    } else {
        Err(SysError::InvalidArgument(format!(
            "unsupported WebDAV scheme: {webdav_url:?}"
        )))
    }
}

// ============================================================================
// Pure macOS `ioreg`, `diskutil apfs list`, and `/sbin/mount` Parsers
// ============================================================================

/// Parsed `IOUSBHostDevice` subtree extracted from `ioreg -p IOService -c IOUSBHostDevice -r -l -w 0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IoRegUsbDevice {
    pub name: String,
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub location_id: Option<u32>,
    pub serial: Option<String>,
    pub product_name: Option<String>,
    pub bsd_names: Vec<String>,
}

/// Parses `ioreg -p IOService -c IOUSBHostDevice -r -l -w 0` output with an
/// indent-aware stack so nested `IOUSBHostDevice` nodes (e.g. a flash drive
/// behind a USB hub) never attribute their `BSD Name` entries to parent hubs.
pub fn parse_macos_ioreg_usb_devices(output: &str) -> Vec<IoRegUsbDevice> {
    struct ActiveDevice {
        indent: usize,
        in_own_props: bool,
        record: IoRegUsbDevice,
    }

    let mut completed: Vec<IoRegUsbDevice> = Vec::new();
    let mut stack: Vec<ActiveDevice> = Vec::new();

    for line in output.lines() {
        if let Some(node_pos) = line.find("+-o ") {
            // Pop any active USB device whose subtree has ended (`indent >= node_pos`).
            while stack.last().is_some_and(|top| top.indent >= node_pos) {
                if let Some(finished) = stack.pop() {
                    completed.push(finished.record);
                }
            }

            // Any remaining open parent device is now in a child node, not its own property dict.
            if let Some(parent) = stack.last_mut() {
                parent.in_own_props = false;
            }

            let after = &line[node_pos + 4..];
            let is_usb_host_device = after.contains("<class IOUSBHostDevice")
                || after.contains("<class AppleUSBHostDevice")
                || after.contains("<class IOUSBDevice");

            if is_usb_host_device {
                let raw_name = after
                    .split("  <class ")
                    .next()
                    .unwrap_or(after)
                    .trim()
                    .to_string();
                let name = raw_name
                    .split('@')
                    .next()
                    .unwrap_or(&raw_name)
                    .trim()
                    .to_string();
                stack.push(ActiveDevice {
                    indent: node_pos,
                    in_own_props: true,
                    record: IoRegUsbDevice {
                        name,
                        vid: None,
                        pid: None,
                        location_id: None,
                        serial: None,
                        product_name: None,
                        bsd_names: Vec::new(),
                    },
                });
            }
            continue;
        }

        let Some(current) = stack.last_mut() else {
            continue;
        };

        let trimmed = line.trim_start_matches([' ', '|']).trim();
        if trimmed == "}" && current.in_own_props {
            current.in_own_props = false;
            continue;
        }

        if let Some((key, raw_val)) = parse_ioreg_property(trimmed) {
            if current.in_own_props {
                match key {
                    "idVendor" => {
                        if let Some(v) =
                            parse_ioreg_u64(raw_val).and_then(|n| u16::try_from(n).ok())
                        {
                            current.record.vid = Some(v);
                        }
                    }
                    "idProduct" => {
                        if let Some(v) =
                            parse_ioreg_u64(raw_val).and_then(|n| u16::try_from(n).ok())
                        {
                            current.record.pid = Some(v);
                        }
                    }
                    "locationID" => {
                        if let Some(v) =
                            parse_ioreg_u64(raw_val).and_then(|n| u32::try_from(n).ok())
                        {
                            current.record.location_id = Some(v);
                        }
                    }
                    "USB Serial Number" | "kUSBSerialNumberString" => {
                        if let Some(s) = parse_ioreg_string(raw_val) {
                            if !s.is_empty() {
                                current.record.serial = Some(s);
                            }
                        }
                    }
                    "USB Product Name" | "kUSBProductString" => {
                        if let Some(s) = parse_ioreg_string(raw_val) {
                            if !s.is_empty() {
                                current.record.product_name = Some(s);
                            }
                        }
                    }
                    _ => {}
                }
            }

            if key == "BSD Name" {
                if let Some(bsd) = parse_ioreg_string(raw_val) {
                    if is_valid_bsd_disk_name(&bsd) && !current.record.bsd_names.contains(&bsd) {
                        current.record.bsd_names.push(bsd);
                    }
                }
            }
        }
    }

    while let Some(finished) = stack.pop() {
        completed.push(finished.record);
    }

    completed
}

fn parse_ioreg_property(trimmed: &str) -> Option<(&str, &str)> {
    let rest = trimmed.strip_prefix('"')?;
    let end_quote = rest.find('"')?;
    let key = &rest[..end_quote];
    let after_key = rest[end_quote + 1..].trim_start();
    let val = after_key.strip_prefix('=')?.trim();
    Some((key, val))
}

fn parse_ioreg_u64(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

fn parse_ioreg_string(raw: &str) -> Option<String> {
    let s = raw.trim();
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    Some(inner.replace("\\\"", "\"").replace("\\\\", "\\"))
}

fn is_valid_bsd_disk_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("disk") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit() || b == b's')
}

/// Parses `diskutil apfs list` text output into a map from APFS Physical Store
/// BSD device (e.g. `"disk6s2"`) to its synthesized APFS volume BSD devices
/// (e.g. `["disk7s1", "disk7s2"]`).
pub fn parse_macos_apfs_physical_to_volumes(apfs_list: &str) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current_stores: Vec<String> = Vec::new();
    let mut current_volumes: Vec<String> = Vec::new();

    let flush = |stores: &mut Vec<String>,
                 volumes: &mut Vec<String>,
                 out: &mut BTreeMap<String, Vec<String>>| {
        for store in stores.drain(..) {
            let entry = out.entry(store).or_default();
            for vol in volumes.iter() {
                if !entry.contains(vol) {
                    entry.push(vol.clone());
                }
            }
        }
        volumes.clear();
    };

    for raw_line in apfs_list.lines() {
        let line = raw_line.trim();
        if line.starts_with("+-- Container ") || line.starts_with("Container ") {
            flush(&mut current_stores, &mut current_volumes, &mut map);
            continue;
        }

        if let Some(idx) = line.find("Physical Store ") {
            let after = line[idx + "Physical Store ".len()..].trim();
            if let Some(token) = after.split_whitespace().next() {
                if is_valid_bsd_disk_name(token) && !current_stores.contains(&token.to_string()) {
                    current_stores.push(token.to_string());
                }
            }
            continue;
        }

        if let Some(idx) = line.find("APFS Physical Store Disk:") {
            let after = line[idx + "APFS Physical Store Disk:".len()..].trim();
            if let Some(token) = after.split_whitespace().next() {
                if is_valid_bsd_disk_name(token) && !current_stores.contains(&token.to_string()) {
                    current_stores.push(token.to_string());
                }
            }
            continue;
        }

        if let Some(idx) = line.find("APFS Volume Disk") {
            if let Some(colon) = line[idx..].find(':') {
                let after = line[idx + colon + 1..].trim();
                if let Some(token) = after.split_whitespace().next() {
                    if is_valid_bsd_disk_name(token)
                        && !current_volumes.contains(&token.to_string())
                    {
                        current_volumes.push(token.to_string());
                    }
                }
            }
        }
    }

    flush(&mut current_stores, &mut current_volumes, &mut map);
    map
}

/// Parses `/sbin/mount` output into `(source, mount_path)` entries.
///
/// Format: `<source> on <mount_path> (<options>)` — handles spaces inside `<mount_path>`.
pub fn parse_macos_mount_output(mount_output: &str) -> Vec<(String, PathBuf)> {
    let mut entries = Vec::new();
    for line in mount_output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((src, rest)) = trimmed.split_once(" on ") else {
            continue;
        };
        let Some(opt_idx) = rest.rfind(" (") else {
            continue;
        };
        let mount_str = &rest[..opt_idx];
        if mount_str.is_empty() {
            continue;
        }
        entries.push((src.trim().to_string(), PathBuf::from(mount_str)));
    }
    entries
}

/// Strictly validates that a macOS mount path is an external/mounted volume under
/// `/Volumes/<name>` and NEVER `/`, `/System/...`, `/private/...`, or any system path.
pub fn is_safe_macos_volume_mount_path(path: &Path) -> bool {
    let mut comps = path.components();
    if comps.next() != Some(Component::RootDir) {
        return false;
    }
    let Some(Component::Normal(first)) = comps.next() else {
        return false;
    };
    if first != "Volumes" {
        return false;
    }
    let Some(Component::Normal(vol_name)) = comps.next() else {
        return false;
    };
    if vol_name.is_empty() {
        return false;
    }
    // Reject any `..` or nested subpaths outside `/Volumes/<vol_name>`.
    comps.next().is_none()
}

/// Matches a target physical USB device in parsed `ioreg` devices using strict
/// priority: exact `location_id` -> exact `(vid, pid, serial)` -> unique `(vid, pid)`.
///
/// Never falls back to an unrelated disk or arbitrarily picks between two ambiguous
/// identical drives.
pub fn select_matching_ioreg_device<'a>(
    devices: &'a [IoRegUsbDevice],
    vid: u16,
    pid: u16,
    serial: Option<&str>,
    location_id: Option<u32>,
) -> Result<&'a IoRegUsbDevice> {
    if let Some(loc) = location_id {
        let loc_matches: Vec<&IoRegUsbDevice> = devices
            .iter()
            .filter(|d| {
                d.location_id == Some(loc)
                    && d.vid.is_none_or(|v| v == vid)
                    && d.pid.is_none_or(|p| p == pid)
            })
            .collect();
        if loc_matches.len() == 1 {
            return Ok(loc_matches[0]);
        }
    }

    if let Some(sn) = serial.map(str::trim).filter(|s| !s.is_empty()) {
        let sn_matches: Vec<&IoRegUsbDevice> = devices
            .iter()
            .filter(|d| d.vid == Some(vid) && d.pid == Some(pid) && d.serial.as_deref() == Some(sn))
            .collect();
        if sn_matches.len() == 1 {
            return Ok(sn_matches[0]);
        }
        if sn_matches.len() > 1 {
            return Err(SysError::FastPath(format!(
                "multiple macOS USB devices matched {vid:04x}:{pid:04x} serial={sn}; cannot resolve storage volume unambiguously"
            )));
        }
    }

    let vid_pid_matches: Vec<&IoRegUsbDevice> = devices
        .iter()
        .filter(|d| d.vid == Some(vid) && d.pid == Some(pid))
        .collect();
    match vid_pid_matches.len() {
        1 => Ok(vid_pid_matches[0]),
        0 => Err(SysError::FastPath(format!(
            "USB storage device {vid:04x}:{pid:04x} not found in macOS IOKit registry"
        ))),
        n => Err(SysError::FastPath(format!(
            "found {n} identical USB devices ({vid:04x}:{pid:04x}) without unique locationID or serial match; refusing to guess which volume to share"
        ))),
    }
}

/// Physical USB device identity used to match mounted storage volumes.
#[derive(Debug, Clone, Copy)]
pub struct UsbStorageQuery<'a> {
    pub vid: u16,
    pub pid: u16,
    pub serial: Option<&'a str>,
    pub location_id: Option<u32>,
    pub bus_id: &'a str,
    pub port_chain: &'a [u8],
}

/// Pure resolver combining parsed `ioreg`, `diskutil apfs list`, and `/sbin/mount`
/// outputs into a validated [`StorageExportRoot`].
pub fn resolve_macos_volumes_from_outputs(
    ioreg_output: &str,
    apfs_list_output: &str,
    mount_output: &str,
    query: UsbStorageQuery<'_>,
) -> Result<StorageExportRoot> {
    let UsbStorageQuery {
        vid,
        pid,
        serial,
        location_id,
        bus_id,
        port_chain,
    } = query;
    let effective_location_id = location_id.or_else(|| {
        let ctrl_id = u8::from_str_radix(bus_id.trim().trim_start_matches("0x"), 16).ok()?;
        crate::macos::encode_macos_location_id(ctrl_id, port_chain)
    });

    let devices = parse_macos_ioreg_usb_devices(ioreg_output);
    let target = select_matching_ioreg_device(&devices, vid, pid, serial, effective_location_id)?;

    if target.bsd_names.is_empty() {
        return Err(SysError::FastPath(format!(
            "USB storage device '{}' ({vid:04x}:{pid:04x}) has no BSD disk nodes attached in macOS",
            target.product_name.as_deref().unwrap_or(&target.name)
        )));
    }

    let apfs_map = parse_macos_apfs_physical_to_volumes(apfs_list_output);
    let mut candidate_bsds: BTreeSet<String> = BTreeSet::new();
    for bsd in &target.bsd_names {
        candidate_bsds.insert(bsd.clone());
        if let Some(synth_vols) = apfs_map.get(bsd) {
            for sv in synth_vols {
                candidate_bsds.insert(sv.clone());
            }
        }
    }

    let mounts = parse_macos_mount_output(mount_output);
    let mut volumes: Vec<MountedUsbVolume> = Vec::new();
    let mut seen_paths: BTreeSet<PathBuf> = BTreeSet::new();

    for (src, mount_path) in mounts {
        let Some(bsd_dev) = src.strip_prefix("/dev/") else {
            continue;
        };
        if !candidate_bsds.contains(bsd_dev) {
            continue;
        }
        if !is_safe_macos_volume_mount_path(&mount_path) {
            continue;
        }
        if !seen_paths.insert(mount_path.clone()) {
            continue;
        }
        let volume_name = mount_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("USB Drive")
            .to_string();
        volumes.push(MountedUsbVolume {
            volume_name,
            mount_path,
            bsd_device: Some(bsd_dev.to_string()),
        });
    }

    volumes.sort_by(|a, b| {
        a.volume_name
            .cmp(&b.volume_name)
            .then(a.mount_path.cmp(&b.mount_path))
    });

    match volumes.len() {
        0 => Err(SysError::FastPath(format!(
            "USB drive '{}' ({vid:04x}:{pid:04x}) is not currently mounted in macOS Finder/Disk Utility (mount the volume under /Volumes/ to share files over the storage fast-path)",
            target.product_name.as_deref().unwrap_or(&target.name)
        ))),
        1 => {
            let vol = volumes.remove(0);
            Ok(StorageExportRoot::SingleVolume {
                name: vol.volume_name,
                path: vol.mount_path,
            })
        }
        _ => {
            let label = target
                .product_name
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    if !target.name.trim().is_empty() {
                        target.name.clone()
                    } else {
                        volumes[0].volume_name.clone()
                    }
                });
            Ok(StorageExportRoot::MultiVolume { label, volumes })
        }
    }
}

// ============================================================================
// Pure Linux `/proc/mounts` & Windows `net use` Parsers
// ============================================================================

/// Unescapes `/proc/mounts` octal escape sequences (such as `\040` for space).
fn unescape_proc_mount_field(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let o1 = bytes[i + 1];
            let o2 = bytes[i + 2];
            let o3 = bytes[i + 3];
            if (b'0'..=b'7').contains(&o1)
                && (b'0'..=b'7').contains(&o2)
                && (b'0'..=b'7').contains(&o3)
            {
                let val = ((o1 - b'0') << 6) | ((o2 - b'0') << 3) | (o3 - b'0');
                out.push(val);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses Linux `/proc/mounts` into `(source, mount_path)` entries.
pub fn parse_linux_proc_mounts(proc_mounts: &str) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for line in proc_mounts.lines() {
        let mut parts = line.split_whitespace();
        let Some(src) = parts.next() else {
            continue;
        };
        let Some(target) = parts.next() else {
            continue;
        };
        out.push((
            unescape_proc_mount_field(src),
            PathBuf::from(unescape_proc_mount_field(target)),
        ));
    }
    out
}

/// Rejects root `/` and Linux system mount points, allowing removable drive mounts
/// such as `/media/...`, `/run/media/...`, `/mnt/...`, or user-managed subdirectories.
pub fn is_safe_linux_volume_mount_path(path: &Path) -> bool {
    let comps: Vec<Component<'_>> = path.components().collect();
    if comps.len() < 2 || comps[0] != Component::RootDir {
        return false;
    }
    if comps
        .iter()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return false;
    }
    let Component::Normal(first) = comps[1] else {
        return false;
    };
    let first_str = first.to_string_lossy();
    match first_str.as_ref() {
        "boot" | "dev" | "etc" | "lib" | "lib64" | "proc" | "root" | "sbin" | "bin" | "snap"
        | "sys" | "tmp" | "usr" | "var" => false,
        "run" => {
            // Allow only `/run/media/<user>/<vol>` (length >= 4), reject other `/run/*`.
            comps.len() >= 4 && matches!(comps.get(2), Some(Component::Normal(s)) if *s == "media")
        }
        "home" => comps.len() >= 4,
        _ => true,
    }
}

/// Parses the assigned Windows drive letter (e.g. `"Z:"`) from `net use * <url>`
/// output across English and Chinese (Simplified/Traditional) locales.
///
/// Examples:
/// - `Drive Z: is now connected to http://127.0.0.1:18555/.`
/// - `驱动器 Z: 现已连接到 http://127.0.0.1:18555/。`
/// - `磁碟機 Y: 現已連線到 http://127.0.0.1:18555/。`
pub fn parse_windows_net_use_drive(stdout: &str, stderr: &str) -> Option<String> {
    for stream in [stdout, stderr] {
        for line in stream.lines() {
            for token in line.split_whitespace() {
                let cleaned = token.trim_matches(|c: char| {
                    matches!(
                        c,
                        '"' | '\'' | '(' | ')' | '[' | ']' | ',' | '.' | ';' | '。' | '，'
                    )
                });
                let bytes = cleaned.as_bytes();
                if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                    return Some(format!("{}:", (bytes[0] as char).to_ascii_uppercase()));
                }
            }
        }
    }
    None
}

// ============================================================================
// Pure Windows Host USB Storage Volume JSON Parser
// ============================================================================

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum OneOrMany<T> {
    Many(Vec<T>),
    One(T),
}

impl<T> OneOrMany<T> {
    fn into_vec(self) -> Vec<T> {
        match self {
            Self::Many(v) => v,
            Self::One(item) => vec![item],
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct WindowsLogicalDiskJson {
    #[serde(default)]
    device_id: String,
    #[serde(default)]
    volume_name: String,
    #[serde(default)]
    drive_type: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
struct WindowsUsbDiskJson {
    #[serde(default)]
    pnp_device_id: String,
    #[serde(default)]
    serial: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    parent_ids: Option<OneOrMany<String>>,
    #[serde(default)]
    volumes: Option<OneOrMany<WindowsLogicalDiskJson>>,
}

/// Normalizes a Windows drive root (`"E:"`, `"e:\\"`, `"E:/"`) into uppercase
/// `"E:"`. Strictly rejects UNC paths, subdirectories, relative paths, and
/// malformed strings.
fn normalize_windows_drive_letter(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return None;
    }
    let stripped = trimmed
        .strip_suffix('\\')
        .or_else(|| trimmed.strip_suffix('/'))
        .unwrap_or(trimmed);
    let bytes = stripped.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some(format!("{}:", (bytes[0] as char).to_ascii_uppercase()))
    } else {
        None
    }
}

/// Returns `true` if `drive_colon` (`"E:"`) is a safe, non-system Windows USB
/// logical drive. Strictly rejects `system_drive` (defaulting to `"C:"`).
fn is_safe_windows_usb_drive(drive_colon: &str, system_drive: &str) -> bool {
    let sys = normalize_windows_drive_letter(system_drive).unwrap_or_else(|| "C:".to_string());
    !drive_colon.eq_ignore_ascii_case(&sys)
}

fn windows_disk_all_ids(disk: &WindowsUsbDiskJson) -> Vec<String> {
    let mut ids = Vec::new();
    let pnp = disk.pnp_device_id.trim();
    if !pnp.is_empty() {
        ids.push(pnp.to_string());
    }
    if let Some(parents) = &disk.parent_ids {
        for p in parents.clone().into_vec() {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                ids.push(trimmed.to_string());
            }
        }
    }
    ids
}

fn windows_disk_matches_instance_id(disk: &WindowsUsbDiskJson, instance_id: &str) -> bool {
    let needle = instance_id.trim();
    if needle.is_empty() {
        return false;
    }
    windows_disk_all_ids(disk)
        .iter()
        .any(|id| id.eq_ignore_ascii_case(needle))
}

fn windows_disk_matches_vid_pid(disk: &WindowsUsbDiskJson, vid: u16, pid: u16) -> bool {
    let needle = format!("VID_{vid:04X}&PID_{pid:04X}");
    windows_disk_all_ids(disk)
        .iter()
        .any(|id| id.to_ascii_uppercase().contains(&needle))
}

fn normalize_alnum_lower(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Returns `true` if `disk` explicitly advertises a `VID_xxxx&PID_yyyy` tag in
/// its `pnp_device_id` or `parent_ids` that contradicts `(vid, pid)`.
fn windows_disk_has_conflicting_vid_pid(disk: &WindowsUsbDiskJson, vid: u16, pid: u16) -> bool {
    let expected = format!("VID_{vid:04X}&PID_{pid:04X}");
    let mut saw_any_vid_pid = false;
    for id in windows_disk_all_ids(disk) {
        let upper = id.to_ascii_uppercase();
        if upper.contains(&expected) {
            return false;
        }
        let bytes = upper.as_bytes();
        for (pos, _) in upper.match_indices("VID_") {
            let b = &bytes[pos..];
            if b.len() >= 17
                && b[8] == b'&'
                && &b[9..13] == b"PID_"
                && b[4..8].iter().all(u8::is_ascii_hexdigit)
                && b[13..17].iter().all(u8::is_ascii_hexdigit)
            {
                saw_any_vid_pid = true;
            }
        }
    }
    saw_any_vid_pid
}

fn windows_disk_matches_serial(disk: &WindowsUsbDiskJson, serial: &str) -> bool {
    const MIN_PREFIX_ALNUM_LEN: usize = 8;

    let needle = serial.trim();
    if needle.is_empty() {
        return false;
    }
    let norm_needle = normalize_alnum_lower(needle);

    let matches_candidate = |cand: &str| -> bool {
        let trimmed = cand.trim();
        if trimmed.is_empty() {
            return false;
        }
        let base = trimmed.split('&').next().unwrap_or(trimmed).trim();
        if trimmed.eq_ignore_ascii_case(needle) || base.eq_ignore_ascii_case(needle) {
            return true;
        }
        if norm_needle.len() >= MIN_PREFIX_ALNUM_LEN {
            let norm_base = normalize_alnum_lower(base);
            if norm_base.len() >= MIN_PREFIX_ALNUM_LEN
                && (norm_needle.starts_with(&norm_base) || norm_base.starts_with(&norm_needle))
            {
                return true;
            }
        }
        false
    };

    if matches_candidate(&disk.serial) {
        return true;
    }
    windows_disk_all_ids(disk).iter().any(|id| {
        let instance_part = id.rsplit('\\').next().unwrap_or(id);
        matches_candidate(instance_part)
    })
}

/// Extracts meaningful lowercase tokens from a USB product/model name, skipping
/// generic storage boilerplate (`usb`, `device`, `disk`, `drive`, etc.).
fn extract_storage_model_tokens(raw: &str) -> Vec<String> {
    const GENERIC: &[&str] = &[
        "usb", "device", "disk", "drive", "flash", "mass", "storage", "generic", "usbstor", "scsi",
        "ven", "prod", "rev",
    ];
    let mut tokens = Vec::new();
    for part in raw.split(|c: char| !(c.is_ascii_alphanumeric() || c == '.')) {
        let tok = part.trim_matches('.').to_ascii_lowercase();
        if tok.len() < 2 || GENERIC.contains(&tok.as_str()) {
            continue;
        }
        if !tokens.contains(&tok) {
            tokens.push(tok);
        }
    }
    tokens
}

fn windows_disk_matches_product(disk: &WindowsUsbDiskJson, product: &str) -> bool {
    let req_tokens = extract_storage_model_tokens(product);
    if req_tokens.is_empty() || !req_tokens.iter().any(|t| t.len() >= 3) {
        return false;
    }
    let haystack = format!("{} {}", disk.model, disk.pnp_device_id).to_ascii_lowercase();
    let haystack_alnum = normalize_alnum_lower(&haystack);
    req_tokens.iter().all(|tok| {
        haystack.contains(tok.as_str())
            || (tok.len() >= 4 && haystack_alnum.contains(&normalize_alnum_lower(tok)))
    })
}

fn extract_safe_windows_volumes(
    disk: &WindowsUsbDiskJson,
    system_drive: &str,
) -> Vec<MountedUsbVolume> {
    let mut volumes = Vec::new();
    let mut seen_drives = BTreeSet::new();
    let Some(disk_vols) = &disk.volumes else {
        return volumes;
    };
    for vol in disk_vols.clone().into_vec() {
        // Allow Removable (2), Local Fixed (3 — external USB SSD/HDD), or omitted/0.
        // Reject Network/WebDAV (4), CD-ROM (5), RAM Disk (6).
        if let Some(dt) = vol.drive_type {
            if !matches!(dt, 0 | 2 | 3) {
                continue;
            }
        }
        let Some(drive) = normalize_windows_drive_letter(&vol.device_id) else {
            continue;
        };
        if !is_safe_windows_usb_drive(&drive, system_drive) {
            continue;
        }
        if !seen_drives.insert(drive.clone()) {
            continue;
        }
        let label = vol.volume_name.trim();
        let volume_name = if !label.is_empty() {
            label.to_string()
        } else {
            format!("Drive {}", drive.trim_end_matches(':'))
        };
        volumes.push(MountedUsbVolume {
            volume_name,
            mount_path: PathBuf::from(format!("{drive}\\")),
            bsd_device: Some(drive),
        });
    }
    volumes
}

/// Parses the JSON output produced by the Windows Storage/CIM/PnP USB disk
/// query and resolves the mounted filesystem volume(s) for a specific physical
/// USB storage device.
///
/// See [`parse_windows_usb_volumes_json_with_product`] for the full 5-tier
/// matching rules and security guarantees.
pub fn parse_windows_usb_volumes_json(
    json: &str,
    vid: u16,
    pid: u16,
    serial: Option<&str>,
    windows_instance_id: Option<&str>,
    system_drive: &str,
) -> Result<StorageExportRoot> {
    parse_windows_usb_volumes_json_with_product(
        json,
        vid,
        pid,
        serial,
        None,
        windows_instance_id,
        system_drive,
    )
}

/// Parses the JSON output produced by the Windows Storage/CIM/PnP USB disk
/// query and resolves the mounted filesystem volume(s) for a specific physical
/// USB storage device across 5 security-safe matching tiers:
///
/// 1. Exact case-insensitive `windows_instance_id` match against `pnp_device_id` / `parent_ids`.
/// 2. `VID_{vid:04X}&PID_{pid:04X}` + exact-or-prefix (`>= 8` alnum) `serial` match.
/// 3. Unique `serial` match (exact or `>= 8` alnum prefix — handles SanDisk
///    120-char serial truncation even when `parent_ids` is empty) with no conflicting VID:PID.
/// 4. Unique `VID_{vid:04X}&PID_{pid:04X}` match across USB disks (refuses ambiguous matches).
/// 5. Unique `product`/model token match (no conflicting VID:PID), or sole-USB-disk
///    fallback when `disks.len() == 1` (no conflicting VID:PID and has safe non-system volumes).
///
/// Security: strictly rejects `system_drive` (e.g. `C:`), UNC paths, subdirs,
/// and network/CD/RAM drive types (`drive_type == 4 | 5 | 6`).
pub fn parse_windows_usb_volumes_json_with_product(
    json: &str,
    vid: u16,
    pid: u16,
    serial: Option<&str>,
    product: Option<&str>,
    windows_instance_id: Option<&str>,
    system_drive: &str,
) -> Result<StorageExportRoot> {
    let trimmed = json.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        return Err(SysError::FastPath(format!(
            "no mounted USB storage disks found on Windows host for {vid:04x}:{pid:04x}"
        )));
    }

    let parsed: Option<OneOrMany<WindowsUsbDiskJson>> =
        serde_json::from_str(trimmed).map_err(|e| {
            SysError::FastPath(format!("failed to parse Windows USB disk volume JSON: {e}"))
        })?;
    let disks = parsed.map(OneOrMany::into_vec).unwrap_or_default();
    if disks.is_empty() {
        return Err(SysError::FastPath(format!(
            "no mounted USB storage disks found on Windows host for {vid:04x}:{pid:04x}"
        )));
    }

    let norm_serial = serial.map(str::trim).filter(|s| !s.is_empty());

    // Tier 1: exact case-insensitive `windows_instance_id` match.
    let mut selected: Vec<&WindowsUsbDiskJson> =
        if let Some(inst) = windows_instance_id.map(str::trim).filter(|s| !s.is_empty()) {
            disks
                .iter()
                .filter(|d| windows_disk_matches_instance_id(d, inst))
                .collect()
        } else {
            Vec::new()
        };

    // Tier 2: VID:PID + serial (exact or >= 8-char alnum prefix) match.
    if selected.is_empty() {
        if let Some(sn) = norm_serial {
            let p2: Vec<&WindowsUsbDiskJson> = disks
                .iter()
                .filter(|d| {
                    windows_disk_matches_vid_pid(d, vid, pid) && windows_disk_matches_serial(d, sn)
                })
                .collect();
            if p2.len() > 1 {
                return Err(SysError::FastPath(format!(
                    "ambiguous Windows USB storage match for {vid:04x}:{pid:04x} (serial `{sn}` matched {} disks)",
                    p2.len()
                )));
            }
            selected = p2;
        }
    }

    // Tier 3: unique serial match (exact or >= 8-char alnum prefix) even if `parent_ids`
    // lacks `VID_xxxx&PID_yyyy`, provided the disk does not advertise a conflicting VID:PID.
    if selected.is_empty() {
        if let Some(sn) = norm_serial {
            let p3: Vec<&WindowsUsbDiskJson> = disks
                .iter()
                .filter(|d| {
                    !windows_disk_has_conflicting_vid_pid(d, vid, pid)
                        && windows_disk_matches_serial(d, sn)
                })
                .collect();
            if p3.len() > 1 {
                return Err(SysError::FastPath(format!(
                    "ambiguous Windows USB storage match for {vid:04x}:{pid:04x} (serial `{sn}` matched {} USB disks)",
                    p3.len()
                )));
            }
            selected = p3;
        }
    }

    // Tier 4: unique VID:PID match across all USB disks (refuse ambiguous fallback).
    if selected.is_empty() {
        let p4: Vec<&WindowsUsbDiskJson> = disks
            .iter()
            .filter(|d| windows_disk_matches_vid_pid(d, vid, pid))
            .collect();
        if p4.len() > 1 {
            return Err(SysError::FastPath(format!(
                "ambiguous Windows USB storage match: {} USB disks share VID:PID {vid:04x}:{pid:04x} without a unique instance ID or serial",
                p4.len()
            )));
        }
        selected = p4;
    }

    // Tier 5a: unique product/model token match (no conflicting VID:PID).
    if selected.is_empty() {
        if let Some(prod) = product.map(str::trim).filter(|s| !s.is_empty()) {
            let p5a: Vec<&WindowsUsbDiskJson> = disks
                .iter()
                .filter(|d| {
                    !windows_disk_has_conflicting_vid_pid(d, vid, pid)
                        && windows_disk_matches_product(d, prod)
                })
                .collect();
            if p5a.len() == 1 {
                selected = p5a;
            }
        }
    }

    // Tier 5b: sole-USB-disk fallback when literally 1 USB disk exists on the
    // Windows PC, has no conflicting VID:PID, and has safe non-system volumes.
    if selected.is_empty()
        && disks.len() == 1
        && !windows_disk_has_conflicting_vid_pid(&disks[0], vid, pid)
        && !extract_safe_windows_volumes(&disks[0], system_drive).is_empty()
    {
        selected.push(&disks[0]);
    }

    if selected.is_empty() {
        return Err(SysError::FastPath(format!(
            "no Windows USB storage disk matched {vid:04x}:{pid:04x} (enumerated {} USB disk(s))",
            disks.len()
        )));
    }

    let mut volumes = Vec::new();
    let mut seen_drives = BTreeSet::new();
    let mut fallback_label: Option<String> = None;

    for disk in &selected {
        let model = disk.model.trim();
        if fallback_label.is_none() && !model.is_empty() {
            fallback_label = Some(model.to_string());
        }
        for vol in extract_safe_windows_volumes(disk, system_drive) {
            if let Some(drive) = &vol.bsd_device {
                if !seen_drives.insert(drive.clone()) {
                    continue;
                }
            }
            volumes.push(vol);
        }
    }

    match volumes.len() {
        0 => Err(SysError::FastPath(format!(
            "Windows USB storage device {vid:04x}:{pid:04x} matched a disk, but it has no safe mounted drive letter (or only rejected system/non-drive paths)"
        ))),
        1 => {
            let v = volumes.remove(0);
            Ok(StorageExportRoot::SingleVolume {
                name: v.volume_name,
                path: v.mount_path,
            })
        }
        _ => {
            let label = fallback_label.unwrap_or_else(|| volumes[0].volume_name.clone());
            Ok(StorageExportRoot::MultiVolume { label, volumes })
        }
    }
}

// ============================================================================
// Live OS Host Volume Resolution & Client WebDAV Mount / Unmount
// ============================================================================

/// Resolves the mounted filesystem volume(s) backing a physical USB Mass Storage
/// [`EnumeratedUsbDevice`] on the current host OS (macOS, Windows, or Linux).
///
/// Prefer this over [`resolve_usb_storage_volumes`] so Windows hosts can match
/// by exact `windows_instance_id`, truncated serial, `VID:PID`, and product model.
pub fn resolve_usb_storage_volumes_for_device(
    dev: &EnumeratedUsbDevice,
) -> Result<StorageExportRoot> {
    #[cfg(target_os = "macos")]
    {
        resolve_macos_live_volumes(
            dev.summary.vid,
            dev.summary.pid,
            dev.summary.serial.as_deref(),
            dev.location_id,
            &dev.bus_id,
            &dev.port_chain,
        )
    }
    #[cfg(target_os = "linux")]
    {
        resolve_linux_live_volumes(&dev.bus_id, &dev.port_chain)
    }
    #[cfg(target_os = "windows")]
    {
        resolve_windows_live_volumes(
            dev.summary.vid,
            dev.summary.pid,
            dev.summary.serial.as_deref(),
            dev.summary.product.as_deref(),
            dev.windows_instance_id.as_deref(),
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = dev;
        Err(SysError::UnsupportedPlatform(
            "USB storage volume resolution is unsupported on this OS".to_string(),
        ))
    }
}

/// Resolves the mounted filesystem volume(s) backing a physical USB Mass Storage
/// device on the current host OS.
pub fn resolve_usb_storage_volumes(
    vid: u16,
    pid: u16,
    serial: Option<&str>,
    location_id: Option<u32>,
    bus_id: &str,
    port_chain: &[u8],
) -> Result<StorageExportRoot> {
    #[cfg(target_os = "macos")]
    {
        resolve_macos_live_volumes(vid, pid, serial, location_id, bus_id, port_chain)
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (vid, pid, serial, location_id);
        resolve_linux_live_volumes(bus_id, port_chain)
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (location_id, bus_id, port_chain);
        resolve_windows_live_volumes(vid, pid, serial, None, None)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (vid, pid, serial, location_id, bus_id, port_chain);
        Err(SysError::UnsupportedPlatform(
            "USB storage volume resolution is unsupported on this OS".to_string(),
        ))
    }
}

#[cfg(target_os = "windows")]
fn resolve_windows_live_volumes(
    vid: u16,
    pid: u16,
    serial: Option<&str>,
    product: Option<&str>,
    windows_instance_id: Option<&str>,
) -> Result<StorageExportRoot> {
    use std::io::Read as _;
    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const QUERY_TIMEOUT: Duration = Duration::from_secs(12);

    // 1. Enumerate USB disks via `Get-Disk | Where-Object { $_.BusType -eq 'USB' }`
    //    (covers BOTH USBSTOR and UASP SCSI USB 3.x drives while skipping all
    //    internal NVMe/SATA drives!) joined with `Win32_DiskDrive` by disk Index.
    // 2. Walk up to 3 PnP parents ONLY on those USB disks via `DEVPKEY_Device_Parent`.
    // 3. Collect mounted drive letters from BOTH `Get-Partition -> Get-Volume`
    //    AND `Win32_DiskPartition -> Win32_LogicalDisk` (deduplicated by drive).
    const PS_SCRIPT: &str = r#"
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$OutputEncoding = [Console]::OutputEncoding
$ErrorActionPreference = 'SilentlyContinue'

$usbDiskNums = @{}
$storageDisksByNum = @{}
foreach ($sd in @(Get-Disk | Where-Object { $_.BusType -eq 'USB' })) {
  $n = [int]$sd.Number
  $usbDiskNums[$n] = $true
  $storageDisksByNum[$n] = $sd
}

$cimByNum = @{}
foreach ($d in @(Get-CimInstance -ClassName Win32_DiskDrive)) {
  $idx = [int]$d.Index
  $cimByNum[$idx] = $d
  if ($d.InterfaceType -eq 'USB' -or $d.PNPDeviceID -like 'USBSTOR\*') {
    $usbDiskNums[$idx] = $true
  }
}

$result = @(foreach ($idx in ($usbDiskNums.Keys | Sort-Object)) {
  $d = $cimByNum[$idx]
  $sd = $storageDisksByNum[$idx]
  $pnpId = if ($d -and $null -ne $d.PNPDeviceID) { [string]$d.PNPDeviceID } else { '' }
  $serial = if ($d -and -not [string]::IsNullOrWhiteSpace($d.SerialNumber)) {
    [string]$d.SerialNumber
  } elseif ($sd -and -not [string]::IsNullOrWhiteSpace($sd.SerialNumber)) {
    [string]$sd.SerialNumber
  } else { '' }
  $model = if ($d -and -not [string]::IsNullOrWhiteSpace($d.Model)) {
    [string]$d.Model
  } elseif ($sd -and -not [string]::IsNullOrWhiteSpace($sd.FriendlyName)) {
    [string]$sd.FriendlyName
  } else { '' }

  $parents = @()
  $cur = $pnpId
  for ($i = 0; $i -lt 3 -and -not [string]::IsNullOrWhiteSpace($cur); $i++) {
    $prop = Get-PnpDeviceProperty -InstanceId $cur -KeyName 'DEVPKEY_Device_Parent' -ErrorAction SilentlyContinue
    $p = if ($prop -and $null -ne $prop.Data) { [string]$prop.Data } else { '' }
    if ([string]::IsNullOrWhiteSpace($p)) { break }
    $parents += $p
    $cur = $p
  }

  $volByDrive = @{}
  foreach ($part in @(Get-Partition -DiskNumber $idx | Where-Object { $_.DriveLetter -and ([string]$_.DriveLetter) -match '^[A-Za-z]$' })) {
    $dl = ([string]$part.DriveLetter).Trim().ToUpperInvariant()
    $devId = "${dl}:"
    $v = Get-Volume -Partition $part -ErrorAction SilentlyContinue
    $vlabel = if ($v -and $null -ne $v.FileSystemLabel) { [string]$v.FileSystemLabel } else { '' }
    $dtype = switch ([string]$v.DriveType) {
      'Fixed'     { 3 }
      'Removable' { 2 }
      'Network'   { 4 }
      'CD-ROM'    { 5 }
      'RAM'       { 6 }
      default     { 2 }
    }
    $volByDrive[$devId] = [pscustomobject]@{
      device_id   = $devId
      volume_name = $vlabel
      drive_type  = $dtype
    }
  }
  if ($d) {
    foreach ($part in @(Get-CimAssociatedInstance -InputObject $d -ResultClassName Win32_DiskPartition)) {
      foreach ($ld in @(Get-CimAssociatedInstance -InputObject $part -ResultClassName Win32_LogicalDisk)) {
        if (-not [string]::IsNullOrWhiteSpace($ld.DeviceID)) {
          $devId = ([string]$ld.DeviceID).Trim().ToUpperInvariant()
          if (-not $volByDrive.ContainsKey($devId)) {
            $volByDrive[$devId] = [pscustomobject]@{
              device_id   = $devId
              volume_name = if ($null -ne $ld.VolumeName) { [string]$ld.VolumeName } else { '' }
              drive_type  = [int]$ld.DriveType
            }
          } elseif ([string]::IsNullOrWhiteSpace($volByDrive[$devId].volume_name) -and -not [string]::IsNullOrWhiteSpace($ld.VolumeName)) {
            $volByDrive[$devId].volume_name = [string]$ld.VolumeName
          }
        }
      }
    }
  }

  $vols = @($volByDrive.Keys | Sort-Object | ForEach-Object { $volByDrive[$_] })
  [pscustomobject]@{
    pnp_device_id = $pnpId
    serial        = $serial
    model         = $model
    parent_ids    = @($parents)
    volumes       = @($vols)
  }
})
ConvertTo-Json -InputObject @($result) -Depth 4 -Compress
"#;

    let mut child = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", PS_SCRIPT])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| SysError::FastPath(format!("failed to spawn powershell.exe: {e}")))?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + QUERY_TIMEOUT;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(SysError::FastPath(
                        "timed out querying Windows USB disk volumes via powershell.exe (12s)"
                            .to_string(),
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    };

    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();
    if !status.success() {
        return Err(SysError::CommandFailed {
            program: "powershell.exe".to_string(),
            status: status.code(),
            stderr: String::from_utf8_lossy(&stderr_bytes).trim().to_string(),
        });
    }

    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    parse_windows_usb_volumes_json_with_product(
        &stdout,
        vid,
        pid,
        serial,
        product,
        windows_instance_id,
        &system_drive,
    )
}

#[cfg(target_os = "macos")]
fn resolve_macos_live_volumes(
    vid: u16,
    pid: u16,
    serial: Option<&str>,
    location_id: Option<u32>,
    bus_id: &str,
    port_chain: &[u8],
) -> Result<StorageExportRoot> {
    use std::process::Command;

    let ioreg_out = Command::new("/usr/sbin/ioreg")
        .args([
            "-p",
            "IOService",
            "-c",
            "IOUSBHostDevice",
            "-r",
            "-l",
            "-w",
            "0",
        ])
        .output()
        .map_err(|e| SysError::FastPath(format!("failed to execute `/usr/sbin/ioreg`: {e}")))?;
    if !ioreg_out.status.success() {
        return Err(SysError::CommandFailed {
            program: "/usr/sbin/ioreg".to_string(),
            status: ioreg_out.status.code(),
            stderr: String::from_utf8_lossy(&ioreg_out.stderr)
                .trim()
                .to_string(),
        });
    }

    let mount_out = Command::new("/sbin/mount")
        .output()
        .map_err(|e| SysError::FastPath(format!("failed to execute `/sbin/mount`: {e}")))?;
    if !mount_out.status.success() {
        return Err(SysError::CommandFailed {
            program: "/sbin/mount".to_string(),
            status: mount_out.status.code(),
            stderr: String::from_utf8_lossy(&mount_out.stderr)
                .trim()
                .to_string(),
        });
    }

    // Best-effort APFS synthesized container resolution (failure is non-fatal for FAT/exFAT drives).
    let apfs_stdout = Command::new("/usr/sbin/diskutil")
        .args(["apfs", "list"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();

    resolve_macos_volumes_from_outputs(
        &String::from_utf8_lossy(&ioreg_out.stdout),
        &apfs_stdout,
        &String::from_utf8_lossy(&mount_out.stdout),
        UsbStorageQuery {
            vid,
            pid,
            serial,
            location_id,
            bus_id,
            port_chain,
        },
    )
}

#[cfg(target_os = "linux")]
fn resolve_linux_live_volumes(bus_id: &str, port_chain: &[u8]) -> Result<StorageExportRoot> {
    let busid = crate::format_busid(bus_id, port_chain);
    let sysfs_dev = PathBuf::from("/sys/bus/usb/devices").join(&busid);
    if !sysfs_dev.exists() {
        return Err(SysError::FastPath(format!(
            "Linux sysfs USB device path {} does not exist",
            sysfs_dev.display()
        )));
    }

    let mut block_devs: BTreeSet<String> = BTreeSet::new();
    collect_linux_block_devices(&sysfs_dev, 0, &mut block_devs);
    if block_devs.is_empty() {
        return Err(SysError::FastPath(format!(
            "no Linux block devices found under {}",
            sysfs_dev.display()
        )));
    }

    let proc_mounts = std::fs::read_to_string("/proc/mounts")?;
    let mounts = parse_linux_proc_mounts(&proc_mounts);
    let mut volumes = Vec::new();
    let mut seen_paths = BTreeSet::new();

    for (src, mount_path) in mounts {
        let Some(dev_name) = src.strip_prefix("/dev/") else {
            continue;
        };
        if !block_devs.contains(dev_name) {
            continue;
        }
        if !is_safe_linux_volume_mount_path(&mount_path) {
            continue;
        }
        if !seen_paths.insert(mount_path.clone()) {
            continue;
        }
        let volume_name = mount_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(dev_name)
            .to_string();
        volumes.push(MountedUsbVolume {
            volume_name,
            mount_path,
            bsd_device: Some(dev_name.to_string()),
        });
    }

    volumes.sort_by(|a, b| a.volume_name.cmp(&b.volume_name));

    match volumes.len() {
        0 => Err(SysError::FastPath(format!(
            "USB storage device `{busid}` has block devices ({}) but no safe mounted filesystem",
            block_devs.into_iter().collect::<Vec<_>>().join(", ")
        ))),
        1 => {
            let v = volumes.remove(0);
            Ok(StorageExportRoot::SingleVolume {
                name: v.volume_name,
                path: v.mount_path,
            })
        }
        _ => {
            let label = volumes[0].volume_name.clone();
            Ok(StorageExportRoot::MultiVolume { label, volumes })
        }
    }
}

#[cfg(target_os = "linux")]
fn collect_linux_block_devices(dir: &Path, depth: usize, out: &mut BTreeSet<String>) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name == "block" && path.is_dir() {
            if let Ok(blocks) = std::fs::read_dir(&path) {
                for blk in blocks.flatten() {
                    let bname = blk.file_name().to_string_lossy().into_owned();
                    if !bname.is_empty() {
                        out.insert(bname.clone());
                        // Also collect child partitions (e.g. `sda/sda1`, `sda/sda2`).
                        if let Ok(parts) = std::fs::read_dir(blk.path()) {
                            for p in parts.flatten() {
                                let pname = p.file_name().to_string_lossy().into_owned();
                                if pname.starts_with(&bname) && p.path().join("partition").exists()
                                {
                                    out.insert(pname);
                                }
                            }
                        }
                    }
                }
            }
            continue;
        }
        // Avoid following symlink loops (`subsystem`, `driver`, `device`, `firmware_node`).
        let is_real_dir = entry.file_type().is_ok_and(|ft| ft.is_dir());
        if is_real_dir {
            collect_linux_block_devices(&path, depth + 1, out);
        }
    }
}

/// Best-effort client OS auto-mount of a remote WebDAV USB storage endpoint.
///
/// Never fails the attach: if OS mounting fails (e.g. Windows `WebClient` service
/// disabled or Linux `gio` missing), returns `auto_mounted: false` with a clear
/// `note` while preserving the usable `webdav_url`.
pub async fn mount_webdav_volume(
    webdav_url: &str,
    volume_name: &str,
    slot_id: &str,
) -> StorageMountInfo {
    let display_name = sanitize_volume_dir_name(volume_name, slot_id);
    let url = match validate_webdav_url(webdav_url) {
        Ok(u) => u,
        Err(e) => {
            return StorageMountInfo {
                mount_path: None,
                webdav_url: webdav_url.to_string(),
                volume_name: display_name,
                auto_mounted: false,
                note: Some(e.to_string()),
            };
        }
    };

    #[cfg(target_os = "macos")]
    {
        mount_webdav_macos(&url, &display_name, slot_id).await
    }
    #[cfg(target_os = "windows")]
    {
        let _ = slot_id;
        mount_webdav_windows(&url, &display_name).await
    }
    #[cfg(target_os = "linux")]
    {
        let _ = slot_id;
        mount_webdav_linux(&url, &display_name).await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = slot_id;
        StorageMountInfo {
            mount_path: None,
            webdav_url: url,
            volume_name: display_name,
            auto_mounted: false,
            note: Some("Automatic WebDAV mounting is not supported on this OS; open the WebDAV URL directly.".to_string()),
        }
    }
}

/// Best-effort macOS kernel NFSv3 auto-mount of a local loopback TailCable
/// NFSv3 storage bridge (`TailCable.localhost:/<export_seg>` with automatic
/// fallback to `127.0.0.1:/<export_seg>` on DNS lookup failure).
///
/// Never fails the attach: returns `auto_mounted: false` with a diagnostic
/// `note` on failure or on non-macOS operating systems (Windows/Linux clients
/// use WebDAV auto-mount).
pub async fn mount_nfs_volume(port: u16, volume_name: &str, slot_id: &str) -> StorageMountInfo {
    let display_name = sanitize_volume_dir_name(volume_name, slot_id);
    let export_seg = sanitize_nfs_export_segment(&display_name);
    if port == 0 {
        return StorageMountInfo {
            mount_path: None,
            webdav_url: format!("nfs://TailCable.localhost:0/{export_seg}"),
            volume_name: display_name,
            auto_mounted: false,
            note: Some("invalid NFSv3 bridge port (0)".to_string()),
        };
    }

    #[cfg(target_os = "macos")]
    {
        mount_nfs_macos(port, &display_name, &export_seg, slot_id).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = slot_id;
        StorageMountInfo {
            mount_path: None,
            webdav_url: format!("nfs://127.0.0.1:{port}/{export_seg}"),
            volume_name: display_name,
            auto_mounted: false,
            note: Some(
                "Kernel NFSv3 auto-mount is only used on macOS; Windows and Linux clients use WebDAV auto-mount."
                    .to_string(),
            ),
        }
    }
}

/// Safely unmounts a previously mounted storage fast-path volume (NFSv3 or
/// WebDAV) and cleans up its empty mountpoint directory (strictly via
/// `std::fs::remove_dir`, NEVER `remove_dir_all`, and 100% VFS-free on macOS).
///
/// When `force_first` is `true` on macOS (e.g. Host A already disconnected),
/// skips plain `/sbin/umount` (`unmount(path, 0)`) and goes straight to
/// `/sbin/umount -f` (`MNT_FORCE`) so XNU does not hold `vfs_busy` for ~9s
/// retrying dead NFSv3 RPCs.
pub async fn unmount_storage_volume_with_force(
    mount_path: &Path,
    endpoint_url: &str,
    force_first: bool,
) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = endpoint_url;
        unmount_webdav_macos(mount_path, force_first).await
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (endpoint_url, force_first);
        unmount_webdav_windows(mount_path).await
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (mount_path, force_first);
        unmount_webdav_linux(endpoint_url).await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (mount_path, endpoint_url, force_first);
        Ok(())
    }
}

/// Safely unmounts a previously mounted storage fast-path volume (NFSv3 or
/// WebDAV) using graceful unmount first (`force_first = false`).
pub async fn unmount_storage_volume(mount_path: &Path, endpoint_url: &str) -> Result<()> {
    unmount_storage_volume_with_force(mount_path, endpoint_url, false).await
}

/// Safely unmounts a previously mounted WebDAV volume and cleans up its empty
/// mountpoint directory (forwarding wrapper around [`unmount_storage_volume`]).
pub async fn unmount_webdav_volume(mount_path: &Path, webdav_url: &str) -> Result<()> {
    unmount_storage_volume(mount_path, webdav_url).await
}

/// Normalizes a macOS mount path purely in memory (zero filesystem syscalls)
/// so comparing `/sbin/mount` entries against a target mountpoint never triggers
/// `stat()`/`realpath()` VFS up-calls into a stalled `webdavfs` mount.
///
/// - Trims trailing `/` (preserving `"/"`).
/// - Maps macOS's `/private/{tmp,var,etc}` symlink prefixes to `/{tmp,var,etc}`.
pub fn normalize_macos_mount_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim_end_matches('/');
    let base = if trimmed.is_empty() { "/" } else { trimmed };

    for prefix in ["/private/tmp", "/private/var", "/private/etc"] {
        if base == prefix {
            return prefix
                .strip_prefix("/private")
                .unwrap_or(prefix)
                .to_string();
        }
        if let Some(rest) = base.strip_prefix(prefix) {
            if rest.starts_with('/') {
                let short = prefix.strip_prefix("/private").unwrap_or(prefix);
                return format!("{short}{rest}");
            }
        }
    }
    base.to_string()
}

#[cfg(target_os = "macos")]
async fn macos_is_mountpoint(target: &Path) -> bool {
    use std::time::Duration;

    let mut cmd = tokio::process::Command::new("/sbin/mount");
    cmd.kill_on_drop(true);
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(3), cmd.output()).await else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let normalized_target = normalize_macos_mount_path(target);
    let mounts = parse_macos_mount_output(&String::from_utf8_lossy(&out.stdout));
    mounts
        .iter()
        .any(|(_, mpath)| normalize_macos_mount_path(mpath) == normalized_target)
}

#[cfg(target_os = "macos")]
async fn prepare_macos_mountpoint(
    display_name: &str,
    slot_id: &str,
) -> std::result::Result<PathBuf, String> {
    let root = default_storage_mount_root();
    if let Err(e) = std::fs::create_dir_all(&root) {
        return Err(format!(
            "failed to create mount directory {}: {e}",
            root.display()
        ));
    }

    let safe_slot = sanitize_volume_dir_name(slot_id, "slot");
    let mut candidate = root.join(display_name);
    if macos_is_mountpoint(&candidate).await {
        let with_slot = format!("{display_name}-{safe_slot}");
        candidate = root.join(&with_slot);
        let mut idx = 2u32;
        while macos_is_mountpoint(&candidate).await && idx < 32 {
            candidate = root.join(format!("{with_slot}-{idx}"));
            idx += 1;
        }
    }
    if macos_is_mountpoint(&candidate).await {
        return Err(format!(
            "all mountpoint slots for `{display_name}` are currently active"
        ));
    }

    if let Err(e) = std::fs::create_dir_all(&candidate) {
        return Err(format!(
            "failed to create mountpoint {}: {e}",
            candidate.display()
        ));
    }

    Ok(candidate)
}

#[cfg(target_os = "macos")]
async fn mount_nfs_macos(
    port: u16,
    display_name: &str,
    export_seg: &str,
    slot_id: &str,
) -> StorageMountInfo {
    use std::time::Duration;
    use tokio::process::Command as AsyncCommand;

    let default_url = format!("nfs://TailCable.localhost:{port}/{export_seg}");
    let candidate = match prepare_macos_mountpoint(display_name, slot_id).await {
        Ok(path) => path,
        Err(msg) => {
            return StorageMountInfo {
                mount_path: None,
                webdav_url: default_url,
                volume_name: display_name.to_string(),
                auto_mounted: false,
                note: Some(msg),
            };
        }
    };

    let options = build_macos_mount_nfs_options(port);
    let mut host = "TailCable.localhost";
    let mut attempt = 0u8;

    loop {
        let remote_spec = format!("{host}:/{export_seg}");
        let mut cmd = AsyncCommand::new("/sbin/mount_nfs");
        cmd.args(["-o", &options, &remote_spec])
            .arg(&candidate)
            .kill_on_drop(true);

        match tokio::time::timeout(Duration::from_secs(8), cmd.output()).await {
            Ok(Ok(out)) if out.status.success() => {
                let endpoint_url = format!("nfs://{host}:{port}/{export_seg}");
                if macos_is_mountpoint(&candidate).await {
                    return StorageMountInfo {
                        mount_path: Some(candidate),
                        webdav_url: endpoint_url,
                        volume_name: display_name.to_string(),
                        auto_mounted: true,
                        note: None,
                    };
                }
                let _ = std::fs::remove_dir(&candidate);
                return StorageMountInfo {
                    mount_path: None,
                    webdav_url: endpoint_url,
                    volume_name: display_name.to_string(),
                    auto_mounted: false,
                    note: Some(format!(
                        "mount_nfs exited 0 but {} was not active in /sbin/mount",
                        candidate.display()
                    )),
                };
            }
            Ok(Ok(out)) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if attempt == 0
                    && host == "TailCable.localhost"
                    && is_macos_nfs_host_lookup_error(&stderr, &stdout)
                {
                    host = "127.0.0.1";
                    attempt = 1;
                    continue;
                }
                if !macos_is_mountpoint(&candidate).await {
                    let _ = std::fs::remove_dir(&candidate);
                }
                let detail = format!("{stderr} {stdout}").trim().to_string();
                return StorageMountInfo {
                    mount_path: None,
                    webdav_url: format!("nfs://{host}:{port}/{export_seg}"),
                    volume_name: display_name.to_string(),
                    auto_mounted: false,
                    note: Some(format!(
                        "mount_nfs failed (exit={:?}): {detail}",
                        out.status.code()
                    )),
                };
            }
            Ok(Err(e)) => {
                if !macos_is_mountpoint(&candidate).await {
                    let _ = std::fs::remove_dir(&candidate);
                }
                return StorageMountInfo {
                    mount_path: None,
                    webdav_url: format!("nfs://{host}:{port}/{export_seg}"),
                    volume_name: display_name.to_string(),
                    auto_mounted: false,
                    note: Some(format!("failed to spawn /sbin/mount_nfs: {e}")),
                };
            }
            Err(_) => {
                if !macos_is_mountpoint(&candidate).await {
                    let _ = std::fs::remove_dir(&candidate);
                }
                return StorageMountInfo {
                    mount_path: None,
                    webdav_url: format!("nfs://{host}:{port}/{export_seg}"),
                    volume_name: display_name.to_string(),
                    auto_mounted: false,
                    note: Some("/sbin/mount_nfs timed out after 8s".to_string()),
                };
            }
        }
    }
}

#[cfg(target_os = "macos")]
async fn mount_webdav_macos(url: &str, display_name: &str, slot_id: &str) -> StorageMountInfo {
    use std::time::Duration;
    use tokio::process::Command as AsyncCommand;

    let candidate = match prepare_macos_mountpoint(display_name, slot_id).await {
        Ok(path) => path,
        Err(msg) => {
            return StorageMountInfo {
                mount_path: None,
                webdav_url: url.to_string(),
                volume_name: display_name.to_string(),
                auto_mounted: false,
                note: Some(format!("{msg}; connect manually in Finder with {url}")),
            };
        }
    };

    let mut cmd = AsyncCommand::new("/sbin/mount_webdav");
    cmd.args(["-S", "-v", display_name, url])
        .arg(&candidate)
        .kill_on_drop(true);

    let result = tokio::time::timeout(Duration::from_secs(8), cmd.output()).await;
    match result {
        Ok(Ok(out)) if out.status.success() => {
            if macos_is_mountpoint(&candidate).await {
                StorageMountInfo {
                    mount_path: Some(candidate),
                    webdav_url: url.to_string(),
                    volume_name: display_name.to_string(),
                    auto_mounted: true,
                    note: None,
                }
            } else {
                let _ = std::fs::remove_dir(&candidate);
                StorageMountInfo {
                    mount_path: None,
                    webdav_url: url.to_string(),
                    volume_name: display_name.to_string(),
                    auto_mounted: false,
                    note: Some(format!(
                        "mount_webdav exited 0 but {} was not active in /sbin/mount; connect via Finder Go -> Connect to Server ({url})",
                        candidate.display()
                    )),
                }
            }
        }
        Ok(Ok(out)) => {
            if !macos_is_mountpoint(&candidate).await {
                let _ = std::fs::remove_dir(&candidate);
            }
            let detail = format!(
                "{} {}",
                String::from_utf8_lossy(&out.stderr).trim(),
                String::from_utf8_lossy(&out.stdout).trim()
            )
            .trim()
            .to_string();
            StorageMountInfo {
                mount_path: None,
                webdav_url: url.to_string(),
                volume_name: display_name.to_string(),
                auto_mounted: false,
                note: Some(format!(
                    "mount_webdav failed (exit={:?}): {detail}; connect manually in Finder with {url}",
                    out.status.code()
                )),
            }
        }
        Ok(Err(e)) => {
            if !macos_is_mountpoint(&candidate).await {
                let _ = std::fs::remove_dir(&candidate);
            }
            StorageMountInfo {
                mount_path: None,
                webdav_url: url.to_string(),
                volume_name: display_name.to_string(),
                auto_mounted: false,
                note: Some(format!(
                    "failed to spawn /sbin/mount_webdav: {e}; connect manually in Finder with {url}"
                )),
            }
        }
        Err(_) => {
            if !macos_is_mountpoint(&candidate).await {
                let _ = std::fs::remove_dir(&candidate);
            }
            StorageMountInfo {
                mount_path: None,
                webdav_url: url.to_string(),
                volume_name: display_name.to_string(),
                auto_mounted: false,
                note: Some(format!(
                    "/sbin/mount_webdav timed out after 8s; connect manually in Finder with {url}"
                )),
            }
        }
    }
}

#[cfg(target_os = "macos")]
async fn unmount_webdav_macos(mount_path: &Path, force_first: bool) -> Result<()> {
    use std::time::Duration;
    use tokio::process::Command as AsyncCommand;

    if macos_is_mountpoint(mount_path).await {
        // Step 1: Gentle `/sbin/umount` with a short 2.5s budget (skipped when
        // `force_first == true`, e.g. dead NFSv3 upstream where plain
        // `unmount(2)` would hold XNU's `vfs_busy` lock for ~9s).
        let umount_ok = if force_first {
            false
        } else {
            let mut umount_cmd = AsyncCommand::new("/sbin/umount");
            umount_cmd.arg(mount_path).kill_on_drop(true);
            matches!(
                tokio::time::timeout(Duration::from_millis(2500), umount_cmd.output()).await,
                Ok(Ok(out)) if out.status.success()
            )
        };

        // Step 2: Fast kernel `MNT_FORCE` via `/sbin/umount -f` (4s budget) so a
        // dead upstream NFSv3 or `webdavfs` mount clears rapidly without stalling.
        let force_umount_ok = if !umount_ok && macos_is_mountpoint(mount_path).await {
            let mut force_cmd = AsyncCommand::new("/sbin/umount");
            force_cmd.arg("-f").arg(mount_path).kill_on_drop(true);
            matches!(
                tokio::time::timeout(Duration::from_secs(4), force_cmd.output()).await,
                Ok(Ok(out)) if out.status.success()
            )
        } else {
            umount_ok
        };

        // Step 3: Final fallback to `/usr/sbin/diskutil unmount force` (5s budget).
        if !force_umount_ok && macos_is_mountpoint(mount_path).await {
            let mut diskutil_cmd = AsyncCommand::new("/usr/sbin/diskutil");
            diskutil_cmd
                .args(["unmount", "force"])
                .arg(mount_path)
                .kill_on_drop(true);
            let out = tokio::time::timeout(Duration::from_secs(5), diskutil_cmd.output())
                .await
                .map_err(|_| {
                    SysError::FastPath(format!(
                        "timed out unmounting WebDAV volume {}",
                        mount_path.display()
                    ))
                })??;
            if !out.status.success() && macos_is_mountpoint(mount_path).await {
                return Err(SysError::CommandFailed {
                    program: "/usr/sbin/diskutil".to_string(),
                    status: out.status.code(),
                    stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                });
            }
        }
    }

    if macos_is_mountpoint(mount_path).await {
        return Err(SysError::FastPath(format!(
            "refusing to clean up {} because it is still mounted",
            mount_path.display()
        )));
    }

    // Strictly remove ONLY an empty mountpoint directory (never `remove_dir_all`),
    // and only after VFS-free `macos_is_mountpoint` confirmed it is unmounted.
    let _ = std::fs::remove_dir(mount_path);
    Ok(())
}

#[cfg(target_os = "windows")]
async fn mount_webdav_windows(url: &str, display_name: &str) -> StorageMountInfo {
    use std::time::Duration;
    use tokio::process::Command as AsyncCommand;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = AsyncCommand::new("net.exe");
    cmd.args(["use", "*", url])
        .creation_flags(CREATE_NO_WINDOW)
        .kill_on_drop(true);

    match tokio::time::timeout(Duration::from_secs(6), cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            if let Some(drive) = parse_windows_net_use_drive(&stdout, &stderr) {
                StorageMountInfo {
                    mount_path: Some(PathBuf::from(format!("{drive}\\"))),
                    webdav_url: url.to_string(),
                    volume_name: display_name.to_string(),
                    auto_mounted: true,
                    note: None,
                }
            } else {
                StorageMountInfo {
                    mount_path: None,
                    webdav_url: url.to_string(),
                    volume_name: display_name.to_string(),
                    auto_mounted: false,
                    note: Some(format!(
                        "`net use` succeeded but assigned drive letter could not be parsed; open {url} in File Explorer"
                    )),
                }
            }
        }
        Ok(Ok(out)) => {
            let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
            StorageMountInfo {
                mount_path: None,
                webdav_url: url.to_string(),
                volume_name: display_name.to_string(),
                auto_mounted: false,
                note: Some(format!(
                    "Windows WebDAV auto-mount failed ({detail}). Ensure the Windows `WebClient` service is running (`net start WebClient`) or open {url} directly."
                )),
            }
        }
        Ok(Err(e)) => StorageMountInfo {
            mount_path: None,
            webdav_url: url.to_string(),
            volume_name: display_name.to_string(),
            auto_mounted: false,
            note: Some(format!(
                "failed to spawn `net.exe`: {e}; open {url} directly in File Explorer"
            )),
        },
        Err(_) => StorageMountInfo {
            mount_path: None,
            webdav_url: url.to_string(),
            volume_name: display_name.to_string(),
            auto_mounted: false,
            note: Some(format!(
                "`net use` timed out after 6s (check Windows `WebClient` service); open {url} directly"
            )),
        },
    }
}

#[cfg(target_os = "windows")]
async fn unmount_webdav_windows(mount_path: &Path) -> Result<()> {
    use std::time::Duration;
    use tokio::process::Command as AsyncCommand;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let raw = mount_path.to_string_lossy();
    let trimmed = raw.trim().trim_end_matches('\\').trim_end_matches('/');
    let bytes = trimmed.as_bytes();
    if bytes.len() != 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return Ok(());
    }
    let drive = format!("{}:", (bytes[0] as char).to_ascii_uppercase());

    let mut cmd = AsyncCommand::new("net.exe");
    cmd.args(["use", &drive, "/delete", "/y"])
        .creation_flags(CREATE_NO_WINDOW)
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(6), cmd.output())
        .await
        .map_err(|_| SysError::FastPath(format!("timed out disconnecting drive {drive}")))??;
    if !out.status.success() {
        return Err(SysError::CommandFailed {
            program: "net.exe".to_string(),
            status: out.status.code(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn mount_webdav_linux(url: &str, display_name: &str) -> StorageMountInfo {
    use std::time::Duration;
    use tokio::process::Command as AsyncCommand;

    let Ok(dav_url) = http_to_dav_url(url) else {
        return StorageMountInfo {
            mount_path: None,
            webdav_url: url.to_string(),
            volume_name: display_name.to_string(),
            auto_mounted: false,
            note: Some(format!("invalid WebDAV URL: {url}")),
        };
    };

    let mut cmd = AsyncCommand::new("gio");
    cmd.args(["mount", &dav_url]).kill_on_drop(true);

    match tokio::time::timeout(Duration::from_secs(6), cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => StorageMountInfo {
            mount_path: None,
            webdav_url: url.to_string(),
            volume_name: display_name.to_string(),
            auto_mounted: true,
            note: Some(format!("Mounted via GVFS (`{dav_url}`)")),
        },
        Ok(Ok(out)) => StorageMountInfo {
            mount_path: None,
            webdav_url: url.to_string(),
            volume_name: display_name.to_string(),
            auto_mounted: false,
            note: Some(format!(
                "`gio mount` failed ({}); open `{dav_url}` or `{url}` in your file manager",
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        },
        Ok(Err(e)) => StorageMountInfo {
            mount_path: None,
            webdav_url: url.to_string(),
            volume_name: display_name.to_string(),
            auto_mounted: false,
            note: Some(format!(
                "`gio` not available ({e}); open `{dav_url}` or `{url}` in your file manager"
            )),
        },
        Err(_) => StorageMountInfo {
            mount_path: None,
            webdav_url: url.to_string(),
            volume_name: display_name.to_string(),
            auto_mounted: false,
            note: Some(format!(
                "`gio mount` timed out after 6s; open `{dav_url}` or `{url}` in your file manager"
            )),
        },
    }
}

#[cfg(target_os = "linux")]
async fn unmount_webdav_linux(webdav_url: &str) -> Result<()> {
    use std::time::Duration;
    use tokio::process::Command as AsyncCommand;

    let Ok(dav_url) = http_to_dav_url(webdav_url) else {
        return Ok(());
    };
    let mut cmd = AsyncCommand::new("gio");
    cmd.args(["mount", "-u", &dav_url]).kill_on_drop(true);
    let _ = tokio::time::timeout(Duration::from_secs(6), cmd.output()).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_VENTOY_IOREG: &str = r#"
+-o USB Disk 20@01200000  <class IOUSBHostDevice, id 0x100012345, registered, matched, active, busy 0 (5 ms), retain 25>
  {
    "idVendor" = 13421
    "idProduct" = 22136
    "locationID" = 18874368
    "USB Serial Number" = "VENTOY-SN-001"
    "USB Product Name" = "USB Disk 20"
  }
  +-o IOUSBHostInterface@0  <class IOUSBHostInterface, id 0x100012346>
    +-o IOUSBMassStorageDriver  <class IOUSBMassStorageDriver, id 0x100012347>
      +-o IOSCSIPeripheralDeviceNub  <class IOSCSIPeripheralDeviceNub, id 0x100012348>
        +-o IOMedia  <class IOMedia, id 0x100012349>
          {
            "BSD Name" = "disk6"
          }
          +-o IOFDiskPartitionScheme  <class IOFDiskPartitionScheme, id 0x100012350>
            +-o Untitled 1@1  <class IOMedia, id 0x100012351>
              {
                "BSD Name" = "disk6s1"
              }
            +-o Untitled 2@2  <class IOMedia, id 0x100012352>
              {
                "BSD Name" = "disk6s2"
              }
"#;

    const SAMPLE_DUAL_IDENTICAL_IOREG: &str = r#"
+-o USB Hub@01100000  <class IOUSBHostDevice, id 0x100000001>
  {
    "idVendor" = 3034
    "idProduct" = 21504
    "locationID" = 17825792
    "USB Product Name" = "USB 3.0 Hub"
  }
  +-o USB Flash A@01110000  <class IOUSBHostDevice, id 0x100000002>
    {
      "idVendor" = 13421
      "idProduct" = 22136
      "locationID" = 17891328
      "USB Serial Number" = "AAA-111"
      "USB Product Name" = "USB Disk 20"
    }
    +-o IOMedia  <class IOMedia, id 0x100000003>
      {
        "BSD Name" = "disk6s1"
      }
  +-o USB Flash B@01120000  <class IOUSBHostDevice, id 0x100000004>
    {
      "idVendor" = 13421
      "idProduct" = 22136
      "locationID" = 17956864
      "USB Serial Number" = "BBB-222"
      "USB Product Name" = "USB Disk 20"
    }
    +-o IOMedia  <class IOMedia, id 0x100000005>
      {
        "BSD Name" = "disk7s1"
      }
"#;

    #[test]
    fn sanitize_volume_dir_name_preserves_unicode_and_blocks_traversal() {
        assert_eq!(sanitize_volume_dir_name("Ventoy", "01-2"), "Ventoy");
        assert_eq!(
            sanitize_volume_dir_name("工作备份 U盘", "01-2"),
            "工作备份 U盘"
        );
        assert_eq!(
            sanitize_volume_dir_name("../../../etc/passwd", "01-2"),
            "etc_passwd"
        );
        assert_eq!(
            sanitize_volume_dir_name("..hidden..name..", "01-2"),
            "hidden_name"
        );
        assert_eq!(sanitize_volume_dir_name("...\0///", "01-2"), "01-2");
        assert_eq!(sanitize_volume_dir_name("CON", "01-2"), "01-2");
        assert_eq!(sanitize_volume_dir_name("   ", "   "), "usb-drive");
        assert!(!sanitize_volume_dir_name("a/b\\c:d*e?f\"g<h>i|j", "01-2").contains('/'));
    }

    #[test]
    fn macos_ioreg_single_and_multi_volume_ventoy_resolution() {
        // Single mounted partition (Ventoy only; VTOYEFI unmounted).
        let mount_single = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)
/dev/disk3s5 on /System/Volumes/Data (apfs, local, journaled, nobrowse)
/dev/disk6s1 on /Volumes/Ventoy (exfat, local, nodev, nosuid, noowners)
";
        let single = resolve_macos_volumes_from_outputs(
            SAMPLE_VENTOY_IOREG,
            "",
            mount_single,
            UsbStorageQuery {
                vid: 0x346d,
                pid: 0x5678,
                serial: Some("VENTOY-SN-001"),
                location_id: None,
                bus_id: "01",
                port_chain: &[2],
            },
        )
        .unwrap();
        assert_eq!(
            single,
            StorageExportRoot::SingleVolume {
                name: "Ventoy".to_string(),
                path: PathBuf::from("/Volumes/Ventoy"),
            }
        );
        assert_eq!(single.display_name(), "Ventoy");

        // Multi-partition mounted (Ventoy + VTOYEFI, plus a space in volume name).
        let mount_multi = "\
/dev/disk6s1 on /Volumes/Ventoy Data (exfat, local, nodev, nosuid)
/dev/disk6s2 on /Volumes/VTOYEFI (msdos, local, nodev, nosuid)
";
        let multi = resolve_macos_volumes_from_outputs(
            SAMPLE_VENTOY_IOREG,
            "",
            mount_multi,
            UsbStorageQuery {
                vid: 0x346d,
                pid: 0x5678,
                serial: None,
                location_id: Some(0x0120_0000),
                bus_id: "01",
                port_chain: &[2],
            },
        )
        .unwrap();
        match multi {
            StorageExportRoot::MultiVolume { label, volumes } => {
                assert_eq!(label, "USB Disk 20");
                assert_eq!(volumes.len(), 2);
                assert_eq!(volumes[0].volume_name, "VTOYEFI");
                assert_eq!(volumes[0].mount_path, PathBuf::from("/Volumes/VTOYEFI"));
                assert_eq!(volumes[1].volume_name, "Ventoy Data");
                assert_eq!(volumes[1].mount_path, PathBuf::from("/Volumes/Ventoy Data"));
            }
            other => panic!("expected MultiVolume, got {other:?}"),
        }
    }

    #[test]
    fn macos_apfs_synthesized_container_and_system_mount_rejection() {
        let apfs_list = "\
+-- Container disk8 11111111-2222-3333-4444-555555555555
|   +-< Physical Store disk6s2 AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE
|   |   APFS Physical Store Disk:   disk6s2
|   |   APFS Volume Disk (Role):   disk8s1 (No specific role)
|   |   Mount Point:               /Volumes/External APFS
";
        let mount_out = "\
/dev/disk6s1 on / (apfs, sealed)
/dev/disk6s1 on /System/Volumes/Data (apfs, local)
/dev/disk6s1 on /private/var/run/cryptex (apfs, local)
/dev/disk8s1 on /Volumes/External APFS (apfs, local, nodev, nosuid)
";
        let resolved = resolve_macos_volumes_from_outputs(
            SAMPLE_VENTOY_IOREG,
            apfs_list,
            mount_out,
            UsbStorageQuery {
                vid: 0x346d,
                pid: 0x5678,
                serial: Some("VENTOY-SN-001"),
                location_id: Some(0x0120_0000),
                bus_id: "01",
                port_chain: &[2],
            },
        )
        .unwrap();
        assert_eq!(
            resolved,
            StorageExportRoot::SingleVolume {
                name: "External APFS".to_string(),
                path: PathBuf::from("/Volumes/External APFS"),
            }
        );

        // If ONLY `/` and `/System/...` are present for a disk, strictly reject them!
        let unsafe_mounts = "\
/dev/disk6s1 on / (apfs, local)
/dev/disk6s2 on /System/Volumes/Preboot (apfs, local)
/dev/disk6s2 on /private/tmp/mnt (apfs, local)
";
        assert!(resolve_macos_volumes_from_outputs(
            SAMPLE_VENTOY_IOREG,
            "",
            unsafe_mounts,
            UsbStorageQuery {
                vid: 0x346d,
                pid: 0x5678,
                serial: Some("VENTOY-SN-001"),
                location_id: Some(0x0120_0000),
                bus_id: "01",
                port_chain: &[2],
            },
        )
        .is_err());

        assert!(is_safe_macos_volume_mount_path(Path::new(
            "/Volumes/Ventoy"
        )));
        assert!(!is_safe_macos_volume_mount_path(Path::new("/")));
        assert!(!is_safe_macos_volume_mount_path(Path::new("/Volumes")));
        assert!(!is_safe_macos_volume_mount_path(Path::new(
            "/System/Volumes/Data"
        )));
        assert!(!is_safe_macos_volume_mount_path(Path::new(
            "/private/var/tmp"
        )));
    }

    #[test]
    fn macos_disambiguates_identical_vid_pid_by_location_id_and_serial_and_isolates_hub() {
        let mount_out = "\
/dev/disk6s1 on /Volumes/DriveA (exfat, local)
/dev/disk7s1 on /Volumes/DriveB (exfat, local)
";
        // Parent hub must NOT absorb child drives' BSD names.
        let parsed = parse_macos_ioreg_usb_devices(SAMPLE_DUAL_IDENTICAL_IOREG);
        let hub = parsed.iter().find(|d| d.vid == Some(3034)).unwrap();
        assert!(hub.bsd_names.is_empty());

        // Match Drive B by locationID (`01-1.2` -> 0x0112_0000).
        let by_loc = resolve_macos_volumes_from_outputs(
            SAMPLE_DUAL_IDENTICAL_IOREG,
            "",
            mount_out,
            UsbStorageQuery {
                vid: 0x346d,
                pid: 0x5678,
                serial: None,
                location_id: None,
                bus_id: "01",
                port_chain: &[1, 2],
            },
        )
        .unwrap();
        assert_eq!(by_loc.display_name(), "DriveB");

        // Match Drive A by serial when locationID is absent/unmatched.
        let by_serial = resolve_macos_volumes_from_outputs(
            SAMPLE_DUAL_IDENTICAL_IOREG,
            "",
            mount_out,
            UsbStorageQuery {
                vid: 0x346d,
                pid: 0x5678,
                serial: Some("AAA-111"),
                location_id: None,
                bus_id: "ff",
                port_chain: &[],
            },
        )
        .unwrap();
        assert_eq!(by_serial.display_name(), "DriveA");

        // Refuse to guess when two identical drives exist and neither locationID nor serial matches!
        assert!(resolve_macos_volumes_from_outputs(
            SAMPLE_DUAL_IDENTICAL_IOREG,
            "",
            mount_out,
            UsbStorageQuery {
                vid: 0x346d,
                pid: 0x5678,
                serial: None,
                location_id: None,
                bus_id: "ff",
                port_chain: &[],
            },
        )
        .is_err());
    }

    #[test]
    fn windows_net_use_drive_parser_handles_en_and_zh_locales() {
        assert_eq!(
            parse_windows_net_use_drive(
                "Drive Z: is now connected to http://127.0.0.1:18555/.\n\nThe command completed successfully.\n",
                ""
            ),
            Some("Z:".to_string())
        );
        assert_eq!(
            parse_windows_net_use_drive(
                "驱动器 Y: 现已连接到 http://127.0.0.1:18555/。\n\n命令成功完成。\n",
                ""
            ),
            Some("Y:".to_string())
        );
        assert_eq!(
            parse_windows_net_use_drive("磁碟機 X: 現已連線到 http://127.0.0.1:18555/。\n", ""),
            Some("X:".to_string())
        );
        assert_eq!(
            parse_windows_net_use_drive("", "System error 67 has occurred.\n"),
            None
        );
    }

    #[test]
    fn linux_proc_mounts_unescapes_spaces_and_filters_system_paths() {
        let sample = "\
/dev/nvme0n1p2 / ext4 rw,relatime 0 0
/dev/sda1 /run/media/alice/My\\040Ventoy exfat rw,nosuid,nodev 0 0
";
        let parsed = parse_linux_proc_mounts(sample);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[1].0, "/dev/sda1");
        assert_eq!(parsed[1].1, PathBuf::from("/run/media/alice/My Ventoy"));

        assert!(!is_safe_linux_volume_mount_path(Path::new("/")));
        assert!(!is_safe_linux_volume_mount_path(Path::new("/boot/efi")));
        assert!(!is_safe_linux_volume_mount_path(Path::new(
            "/run/user/1000"
        )));
        assert!(is_safe_linux_volume_mount_path(Path::new(
            "/run/media/alice/My Ventoy"
        )));
        assert!(is_safe_linux_volume_mount_path(Path::new(
            "/media/alice/USB"
        )));
        assert!(is_safe_linux_volume_mount_path(Path::new("/mnt/usb")));
    }

    #[test]
    fn windows_usb_volumes_json_single_multivolume_uasp_disambiguation_and_security() {
        // 1. Single-object JSON (PowerShell 5.1 unrolled single disk + single volume object)
        let single_obj_json = r#"{
            "pnp_device_id": "USBSTOR\\DISK&VEN_SANDISK&PROD_ULTRA&REV_1.00\\4C53000123456789&0",
            "serial": "4C53000123456789",
            "model": "SanDisk Ultra USB Device",
            "parent_ids": "USB\\VID_0781&PID_5581\\4C53000123456789",
            "volumes": { "device_id": "E:", "volume_name": "我的U盘", "drive_type": 2 }
        }"#;
        let single = parse_windows_usb_volumes_json(
            single_obj_json,
            0x0781,
            0x5581,
            Some("4C53000123456789"),
            Some("USB\\VID_0781&PID_5581\\4C53000123456789"),
            "C:",
        )
        .expect("single-object Windows JSON should resolve");
        assert_eq!(
            single,
            StorageExportRoot::SingleVolume {
                name: "我的U盘".to_string(),
                path: PathBuf::from(r"E:\"),
            }
        );

        // 2. Multi-partition Ventoy + EFI drive
        let ventoy_json = r#"[{
            "pnp_device_id": "USBSTOR\\DISK&VEN_GENERIC&PROD_FLASH\\AA11BB22&0",
            "serial": "AA11BB22",
            "model": "Ventoy Flash",
            "parent_ids": ["USB\\VID_346D&PID_5678\\AA11BB22"],
            "volumes": [
                { "device_id": "E:", "volume_name": "Ventoy", "drive_type": 2 },
                { "device_id": "F:", "volume_name": "VTOYEFI", "drive_type": 2 }
            ]
        }]"#;
        let multi = parse_windows_usb_volumes_json(ventoy_json, 0x346d, 0x5678, None, None, "C:")
            .expect("Ventoy multi-partition should resolve");
        assert_eq!(
            multi,
            StorageExportRoot::MultiVolume {
                label: "Ventoy Flash".to_string(),
                volumes: vec![
                    MountedUsbVolume {
                        volume_name: "Ventoy".to_string(),
                        mount_path: PathBuf::from(r"E:\"),
                        bsd_device: Some("E:".to_string()),
                    },
                    MountedUsbVolume {
                        volume_name: "VTOYEFI".to_string(),
                        mount_path: PathBuf::from(r"F:\"),
                        bsd_device: Some("F:".to_string()),
                    },
                ],
            }
        );

        // 3. UASP SCSI disk matched via grandparent USB instance ID (2 hops up)
        let uasp_json = r#"[{
            "pnp_device_id": "SCSI\\DISK&VEN_SAMSUNG&PROD_PSSD_T7\\7&1A2B3C4D&0&000000",
            "serial": "S5XYNJ0R123456",
            "model": "Samsung PSSD T7",
            "parent_ids": [
                "USB\\VID_04E8&PID_61F5&MI_00\\6&9F8E7D6C&0&0000",
                "USB\\VID_04E8&PID_61F5\\S5XYNJ0R123456"
            ],
            "volumes": [{ "device_id": "G:", "volume_name": "T7_SSD", "drive_type": 3 }]
        }]"#;
        let uasp = parse_windows_usb_volumes_json(
            uasp_json,
            0x04e8,
            0x61f5,
            Some("S5XYNJ0R123456"),
            Some("usb\\vid_04e8&pid_61f5\\s5xynj0r123456"),
            "C:",
        )
        .expect("UASP grandparent match should resolve");
        assert_eq!(
            uasp,
            StorageExportRoot::SingleVolume {
                name: "T7_SSD".to_string(),
                path: PathBuf::from(r"G:\"),
            }
        );

        // 4. Two identical VID:PID drives disambiguated by instance ID / serial, and ambiguous refused
        let dual_json = r#"[
            {
                "pnp_device_id": "USBSTOR\\DISK&VEN_SANDISK\\SN_ALPHA&0",
                "serial": "SN_ALPHA",
                "model": "SanDisk",
                "parent_ids": ["USB\\VID_0781&PID_5581\\SN_ALPHA"],
                "volumes": [{ "device_id": "E:", "volume_name": "ALPHA", "drive_type": 2 }]
            },
            {
                "pnp_device_id": "USBSTOR\\DISK&VEN_SANDISK\\SN_BETA&0",
                "serial": "SN_BETA",
                "model": "SanDisk",
                "parent_ids": ["USB\\VID_0781&PID_5581\\SN_BETA"],
                "volumes": [{ "device_id": "F:", "volume_name": "BETA", "drive_type": 2 }]
            }
        ]"#;
        let by_inst = parse_windows_usb_volumes_json(
            dual_json,
            0x0781,
            0x5581,
            None,
            Some("USB\\VID_0781&PID_5581\\SN_BETA"),
            "C:",
        )
        .expect("instance ID must disambiguate identical VID:PID drives");
        assert_eq!(
            by_inst,
            StorageExportRoot::SingleVolume {
                name: "BETA".to_string(),
                path: PathBuf::from(r"F:\"),
            }
        );

        let by_serial =
            parse_windows_usb_volumes_json(dual_json, 0x0781, 0x5581, Some("sn_alpha"), None, "C:")
                .expect("serial must disambiguate identical VID:PID drives");
        assert_eq!(
            by_serial,
            StorageExportRoot::SingleVolume {
                name: "ALPHA".to_string(),
                path: PathBuf::from(r"E:\"),
            }
        );

        assert!(
            parse_windows_usb_volumes_json(dual_json, 0x0781, 0x5581, None, None, "C:").is_err(),
            "ambiguous VID:PID without instance ID or serial must fail"
        );

        // 5. Security: strictly reject system drive (C:), UNC paths, subdirs, and network drives
        let unsafe_json = r#"[{
            "pnp_device_id": "USBSTOR\\DISK&VEN_TEST\\BAD1&0",
            "parent_ids": ["USB\\VID_1234&PID_5678\\BAD1"],
            "volumes": [
                { "device_id": "C:", "volume_name": "Windows", "drive_type": 3 },
                { "device_id": "\\\\evil\\share", "volume_name": "UNC", "drive_type": 2 },
                { "device_id": "E:\\Windows", "volume_name": "Subdir", "drive_type": 2 },
                { "device_id": "Z:", "volume_name": "WebDAVLoop", "drive_type": 4 }
            ]
        }]"#;
        assert!(
            parse_windows_usb_volumes_json(unsafe_json, 0x1234, 0x5678, None, None, "C:").is_err(),
            "system drive, UNC, subdir, and network drive must all be rejected"
        );

        // Empty / null outputs fail cleanly
        assert!(parse_windows_usb_volumes_json("", 0x1234, 0x5678, None, None, "C:").is_err());
        assert!(parse_windows_usb_volumes_json("null", 0x1234, 0x5678, None, None, "C:").is_err());
        assert!(parse_windows_usb_volumes_json("[]", 0x1234, 0x5678, None, None, "C:").is_err());
    }

    #[test]
    fn windows_usb_volumes_sandisk_120char_serial_product_sole_disk_and_ambiguity() {
        // 1. Live SanDisk 3.2Gen1 (0781:5591) with 120-char USB serial truncated in
        //    Windows USBSTOR and empty parent_ids -> resolved cleanly via Tier 3 serial prefix!
        let long_serial = "0501c60765276452778899aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899aa";
        assert_eq!(long_serial.len(), 120);
        let sandisk_and_other = r#"[
            {
                "pnp_device_id": "USBSTOR\\DISK&VEN_USB&PROD_SANDISK_3.2GEN1&REV_1.00\\0501c60765276452778899aa&0",
                "serial": "0501c60765276452778899aa",
                "model": "USB SanDisk 3.2Gen1 USB Device",
                "parent_ids": [],
                "volumes": [{ "device_id": "E:", "volume_name": "SanDisk", "drive_type": 2 }]
            },
            {
                "pnp_device_id": "USBSTOR\\DISK&VEN_KINGSTON&PROD_DATATRAVELER&REV_PMAP\\AABBCCDD11223344&0",
                "serial": "AABBCCDD11223344",
                "model": "Kingston DataTraveler 3.0 USB Device",
                "parent_ids": [],
                "volumes": [{ "device_id": "F:", "volume_name": "KINGSTON", "drive_type": 2 }]
            }
        ]"#;
        let resolved = parse_windows_usb_volumes_json_with_product(
            sandisk_and_other,
            0x0781,
            0x5591,
            Some(long_serial),
            Some("SanDisk 3.2Gen1"),
            None,
            "C:",
        )
        .expect("120-char SanDisk serial prefix with empty parent_ids must resolve");
        assert_eq!(
            resolved,
            StorageExportRoot::SingleVolume {
                name: "SanDisk".to_string(),
                path: PathBuf::from(r"E:\"),
            }
        );

        // 2. Product/model token match (Tier 5a) when both parent_ids and serial are absent
        let by_product = parse_windows_usb_volumes_json_with_product(
            sandisk_and_other,
            0x0781,
            0x5591,
            None,
            Some("SanDisk 3.2Gen1"),
            None,
            "C:",
        )
        .expect("unique product/model match must resolve SanDisk among 2 USB drives");
        assert_eq!(
            by_product,
            StorageExportRoot::SingleVolume {
                name: "SanDisk".to_string(),
                path: PathBuf::from(r"E:\"),
            }
        );

        // 3. Multi-USB-disk ambiguity refusal when neither serial, VID:PID, nor product matches
        assert!(
            parse_windows_usb_volumes_json_with_product(
                sandisk_and_other,
                0x0781,
                0x5591,
                None,
                None,
                None,
                "C:",
            )
            .is_err(),
            "must refuse to guess when 2+ USB disks exist without unique match"
        );

        // 4. UASP BusType=USB disk + sole-USB-disk fallback (Tier 5b) when parent_ids is empty
        let sole_uasp = r#"[{
            "pnp_device_id": "SCSI\\DISK&VEN_REALTEK&PROD_RTL9210B&REV_1.00\\6&12345678&0&000000",
            "serial": "",
            "model": "Realtek RTL9210B NVME",
            "parent_ids": [],
            "volumes": [{ "device_id": "H:", "volume_name": "NVME_USB", "drive_type": 3 }]
        }]"#;
        let sole_resolved = parse_windows_usb_volumes_json_with_product(
            sole_uasp, 0x0bda, 0x9210, None, None, None, "C:",
        )
        .expect("sole USB disk with safe non-system volume must resolve via Tier 5b");
        assert_eq!(
            sole_resolved,
            StorageExportRoot::SingleVolume {
                name: "NVME_USB".to_string(),
                path: PathBuf::from(r"H:\"),
            }
        );

        // 5. Sole USB disk with an EXPLICIT conflicting VID:PID must NOT be exported for another device!
        let conflicting_sole = r#"[{
            "pnp_device_id": "USBSTOR\\DISK&VEN_OTHER\\OTHER1&0",
            "serial": "OTHER1",
            "model": "Other Flash",
            "parent_ids": ["USB\\VID_9999&PID_8888\\OTHER1"],
            "volumes": [{ "device_id": "H:", "volume_name": "WRONG_DRIVE", "drive_type": 2 }]
        }]"#;
        assert!(
            parse_windows_usb_volumes_json_with_product(
                conflicting_sole,
                0x0781,
                0x5591,
                None,
                None,
                None,
                "C:",
            )
            .is_err(),
            "sole USB disk with conflicting VID:PID must NOT be misattributed"
        );

        // 6. Non-ASCII UTF-8 bytes immediately after `VID_` must never panic
        let utf8_vid_sole = r#"[{
            "pnp_device_id": "USBSTOR\\DISK&VID_中文名称测试&0",
            "serial": "",
            "model": "SanDisk 3.2Gen1",
            "parent_ids": ["VID_日本語_VID_9999&PID_8888"],
            "volumes": [{ "device_id": "H:", "volume_name": "UTF8_TEST", "drive_type": 2 }]
        }]"#;
        assert!(
            parse_windows_usb_volumes_json_with_product(
                utf8_vid_sole,
                0x0781,
                0x5591,
                None,
                Some("SanDisk 3.2Gen1"),
                None,
                "C:",
            )
            .is_err(),
            "non-ASCII UTF-8 after VID_ must not panic and trailing conflicting VID:PID must still be detected"
        );
    }

    #[test]
    fn normalize_macos_mount_path_handles_private_prefixes_spaces_and_trailing_slashes() {
        assert_eq!(normalize_macos_mount_path(Path::new("/")), "/");
        assert_eq!(normalize_macos_mount_path(Path::new("///")), "/");
        assert_eq!(
            normalize_macos_mount_path(Path::new("/Users/kalicyh/TailCable/Drives/Drive E")),
            "/Users/kalicyh/TailCable/Drives/Drive E"
        );
        assert_eq!(
            normalize_macos_mount_path(Path::new("/Users/kalicyh/TailCable/Drives/Drive E/")),
            "/Users/kalicyh/TailCable/Drives/Drive E"
        );
        assert_eq!(
            normalize_macos_mount_path(Path::new("/private/tmp/tc/Drive E/")),
            normalize_macos_mount_path(Path::new("/tmp/tc/Drive E"))
        );
        assert_eq!(
            normalize_macos_mount_path(Path::new("/private/tmp")),
            "/tmp"
        );
        assert_eq!(
            normalize_macos_mount_path(Path::new("/private/var/folders/ab/Drives/我的U盘")),
            "/var/folders/ab/Drives/我的U盘"
        );
        assert_eq!(
            normalize_macos_mount_path(Path::new("/private/var/")),
            "/var"
        );
        assert_eq!(
            normalize_macos_mount_path(Path::new("/private/etc/hosts")),
            "/etc/hosts"
        );
        // Must not strip unrelated sibling prefixes like `/private/tmp2/...`
        assert_eq!(
            normalize_macos_mount_path(Path::new("/private/tmp2/foo")),
            "/private/tmp2/foo"
        );
    }

    #[test]
    fn nfs_export_segment_options_mount_output_and_webdav_url_allowlist() {
        // 1. Export segment sanitization (whitespace-free ASCII single segment)
        assert_eq!(sanitize_nfs_export_segment("Drive E"), "Drive_E");
        assert_eq!(sanitize_nfs_export_segment("Ventoy"), "Ventoy");
        assert_eq!(
            sanitize_nfs_export_segment("SanDisk 3.2Gen1"),
            "SanDisk_3_2Gen1"
        );
        assert_eq!(sanitize_nfs_export_segment("我的硬盘"), "TailCable");
        assert_eq!(sanitize_nfs_export_segment("   "), "TailCable");
        assert_eq!(sanitize_nfs_export_segment("---__foo__---"), "foo");
        assert_eq!(
            sanitize_nfs_export_segment("../../../etc/passwd"),
            "etc_passwd"
        );

        // 2. macOS mount_nfs option string & host lookup error classifier
        let opts = build_macos_mount_nfs_options(18555);
        assert_eq!(
            opts,
            "vers=3,tcp,port=18555,mountport=18555,locallocks,soft,intr,timeo=15,retrans=2,deadtimeout=10,rsize=131072,wsize=131072,nfc"
        );
        assert!(is_macos_nfs_host_lookup_error(
            "mount_nfs: can't resolve host TailCable.localhost: nodename nor servname provided, or not known",
            ""
        ));
        assert!(!is_macos_nfs_host_lookup_error(
            "mount_nfs: can't mount /Drive_E from 127.0.0.1 onto /tmp/x: Connection refused",
            ""
        ));

        // 3. parse_macos_mount_output handles real mount_nfs output with spaces in mountpoint
        let nfs_mount_out = "\
/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)
TailCable.localhost:/Drive_E on /Users/kalicyh/TailCable/Drives/Drive E (nfs, nodev, nosuid, mounted by kalicyh)
";
        let parsed = parse_macos_mount_output(nfs_mount_out);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[1].0, "TailCable.localhost:/Drive_E");
        assert_eq!(
            parsed[1].1,
            PathBuf::from("/Users/kalicyh/TailCable/Drives/Drive E")
        );

        // 4. validate_webdav_url accepts TailCable.localhost + loopback, rejects external/spoofed hosts
        assert_eq!(
            validate_webdav_url("http://TailCable.localhost:18555/").unwrap(),
            "http://TailCable.localhost:18555/"
        );
        assert_eq!(
            validate_webdav_url("http://tailcable.localhost:18555/").unwrap(),
            "http://tailcable.localhost:18555/"
        );
        assert_eq!(
            validate_webdav_url("http://127.0.0.1:18555/").unwrap(),
            "http://127.0.0.1:18555/"
        );
        assert_eq!(
            validate_webdav_url("http://[::1]:18555/").unwrap(),
            "http://[::1]:18555/"
        );
        assert_eq!(
            validate_webdav_url("http://localhost:18555/").unwrap(),
            "http://localhost:18555/"
        );
        assert!(validate_webdav_url("http://evil.com:18555/").is_err());
        assert!(validate_webdav_url("http://TailCable.localhost.evil.com:18555/").is_err());
        assert!(validate_webdav_url("http://127.0.0.1@evil.com:18555/").is_err());
        assert!(validate_webdav_url("http://TailCable.localhost:0/").is_err());
        assert!(validate_webdav_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn default_storage_mount_root_ends_with_tailcable_drives() {
        let root = default_storage_mount_root();
        let tail: Vec<_> = root
            .components()
            .rev()
            .take(2)
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        assert_eq!(tail, vec!["Drives".to_string(), "TailCable".to_string()]);
    }
}
