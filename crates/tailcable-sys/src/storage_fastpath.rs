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

use crate::{Result, SysError};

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

fn validate_webdav_url(url: &str) -> Result<String> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        || !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
    {
        return Err(SysError::InvalidArgument(format!(
            "invalid WebDAV URL: {url:?}"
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
// Live OS Host Volume Resolution & Client WebDAV Mount / Unmount
// ============================================================================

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
        let _ = (vid, pid, serial, location_id, bus_id, port_chain);
        Err(SysError::UnsupportedPlatform(
            "Windows Host A exports USB storage natively via raw USB/IP block passthrough (file-level storage fast-path is not needed on Windows host)".to_string(),
        ))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (vid, pid, serial, location_id, bus_id, port_chain);
        Err(SysError::UnsupportedPlatform(
            "USB storage volume resolution is unsupported on this OS".to_string(),
        ))
    }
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

/// Safely unmounts a previously mounted WebDAV volume and cleans up its empty
/// mountpoint directory (strictly via `std::fs::remove_dir`, NEVER `remove_dir_all`).
pub async fn unmount_webdav_volume(mount_path: &Path, webdav_url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = webdav_url;
        unmount_webdav_macos(mount_path).await
    }
    #[cfg(target_os = "windows")]
    {
        let _ = webdav_url;
        unmount_webdav_windows(mount_path).await
    }
    #[cfg(target_os = "linux")]
    {
        let _ = mount_path;
        unmount_webdav_linux(webdav_url).await
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (mount_path, webdav_url);
        Ok(())
    }
}

#[cfg(target_os = "macos")]
async fn macos_is_mountpoint(target: &Path) -> bool {
    let Ok(out) = tokio::process::Command::new("/sbin/mount")
        .kill_on_drop(true)
        .output()
        .await
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let canonical_target = std::fs::canonicalize(target).ok();
    let mounts = parse_macos_mount_output(&String::from_utf8_lossy(&out.stdout));
    mounts.iter().any(|(_, mpath)| {
        mpath == target
            || canonical_target.as_ref().is_some_and(|c| {
                c == mpath || std::fs::canonicalize(mpath).ok().as_ref() == Some(c)
            })
    })
}

#[cfg(target_os = "macos")]
async fn mount_webdav_macos(url: &str, display_name: &str, slot_id: &str) -> StorageMountInfo {
    use std::time::Duration;
    use tokio::process::Command as AsyncCommand;

    let root = default_storage_mount_root();
    if let Err(e) = std::fs::create_dir_all(&root) {
        return StorageMountInfo {
            mount_path: None,
            webdav_url: url.to_string(),
            volume_name: display_name.to_string(),
            auto_mounted: false,
            note: Some(format!(
                "failed to create mount directory {}: {e}",
                root.display()
            )),
        };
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

    if let Err(e) = std::fs::create_dir_all(&candidate) {
        return StorageMountInfo {
            mount_path: None,
            webdav_url: url.to_string(),
            volume_name: display_name.to_string(),
            auto_mounted: false,
            note: Some(format!(
                "failed to create mountpoint {}: {e}",
                candidate.display()
            )),
        };
    }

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
            let _ = std::fs::remove_dir(&candidate);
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
            let _ = std::fs::remove_dir(&candidate);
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
            let _ = std::fs::remove_dir(&candidate);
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
async fn unmount_webdav_macos(mount_path: &Path) -> Result<()> {
    use std::time::Duration;
    use tokio::process::Command as AsyncCommand;

    if macos_is_mountpoint(mount_path).await {
        let mut umount_cmd = AsyncCommand::new("/sbin/umount");
        umount_cmd.arg(mount_path).kill_on_drop(true);
        let umount_ok = matches!(
            tokio::time::timeout(Duration::from_secs(8), umount_cmd.output()).await,
            Ok(Ok(out)) if out.status.success()
        );

        if !umount_ok && macos_is_mountpoint(mount_path).await {
            let mut diskutil_cmd = AsyncCommand::new("/usr/sbin/diskutil");
            diskutil_cmd
                .args(["unmount", "force"])
                .arg(mount_path)
                .kill_on_drop(true);
            let out = tokio::time::timeout(Duration::from_secs(8), diskutil_cmd.output())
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

    // Strictly remove ONLY an empty mountpoint directory (never `remove_dir_all`).
    if mount_path.exists() {
        let _ = std::fs::remove_dir(mount_path);
    }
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
