//! Human-readable and `--json` output formatters for `tailcable-cli`.

use std::fmt::Write as _;
use std::net::IpAddr;

use anyhow::Result;
use serde::Serialize;
use tailcable_daemon::{
    LanDiscoveredPeer, LanPairingCode, LocalAttachmentInfo, LocalUsbDeviceInfo,
    OutgoingLanPairInfo, PairedLanPeer, PendingLanPairRequest,
};
use tailcable_net::{LinkPath, MeshPeer, MeshStatus};
use tailcable_proto::{FastPathKind, InferredDeviceMode, ShareMode, SharedSlotInfo, SlotState};
use tailcable_sys::{DoctorReport, DoctorRole, DoctorStatus};

/// Prints `value` as pretty JSON.
pub fn print_json<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// Formats a [`LinkPath`] for human-readable terminal display.
pub fn format_link_path(path: Option<&LinkPath>) -> String {
    match path {
        Some(LinkPath::LanDirect(addr)) => format!("LAN Direct ({addr})"),
        Some(LinkPath::Direct(addr)) => format!("Direct P2P ({addr})"),
        Some(LinkPath::DerpRelay { region }) => format!("DERP Relay ({region})"),
        None => "Unknown".to_string(),
    }
}

/// Formats a [`SlotState`] badge.
pub fn format_slot_state(state: SlotState) -> &'static str {
    match state {
        SlotState::Available => "available",
        SlotState::Attached => "attached",
        SlotState::Reenumerating => "reenumerating",
        SlotState::WaitingDevice => "waiting-device",
    }
}

/// Formats an [`InferredDeviceMode`] bracketed tag (e.g. `[ADB]`, `[Fastboot]`).
pub fn format_mode_badge(mode: InferredDeviceMode) -> String {
    match mode {
        InferredDeviceMode::Adb => "[ADB]".to_string(),
        InferredDeviceMode::Fastboot => "[Fastboot]".to_string(),
        InferredDeviceMode::QualcommEdl => "[EDL-9008]".to_string(),
        InferredDeviceMode::MtkBrom => "[MTK-BROM]".to_string(),
        InferredDeviceMode::Dfu => "[DFU]".to_string(),
        InferredDeviceMode::CdcSerial => "[CDC-Serial]".to_string(),
        InferredDeviceMode::Uf2MassStorage => "[UF2-Boot]".to_string(),
        InferredDeviceMode::JtagSwd => "[JTAG/SWD]".to_string(),
        InferredDeviceMode::MassStorage => "[MassStorage]".to_string(),
        InferredDeviceMode::Unknown => "[USB]".to_string(),
    }
}

/// Prints daemon `status` response in human-readable form.
pub fn print_status_human(
    mesh: &MeshStatus,
    shared_slots: &[SharedSlotInfo],
    attachments: &[LocalAttachmentInfo],
) {
    println!("TailCable Node Status");
    println!("---------------------");
    println!(
        "Backend State : {} (running={})",
        mesh.backend_state, mesh.running
    );
    if let Some(self_node) = &mesh.self_node {
        let ips = self_node
            .tailnet_ips
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        println!("Hostname      : {}", self_node.hostname);
        println!(
            "Tailnet IP(s) : {}",
            if ips.is_empty() { "<pending>" } else { &ips }
        );
        if let Some(dns) = &self_node.dns_name {
            println!("MagicDNS      : {dns}");
        }
        println!("Online        : {}", self_node.online);
    }
    if let Some(auth_url) = &mesh.auth_url {
        println!("Auth Required : {auth_url}");
    }

    let lan_count = mesh
        .peers
        .iter()
        .filter(|p| p.link_path.as_ref().is_some_and(LinkPath::is_lan_direct))
        .count();
    let p2p_count = mesh
        .peers
        .iter()
        .filter(|p| {
            p.link_path
                .as_ref()
                .is_some_and(|l| l.is_direct() && !l.is_lan_direct())
        })
        .count();
    let derp_count = mesh
        .peers
        .iter()
        .filter(|p| p.link_path.as_ref().is_some_and(|l| !l.is_direct()))
        .count();
    let online_count = mesh.peers.iter().filter(|p| p.online).count();
    println!(
        "Peers         : {} online / {} total (LAN Direct: {}, Direct P2P: {}, DERP Relay: {})",
        online_count,
        mesh.peers.len(),
        lan_count,
        p2p_count,
        derp_count
    );

    println!();
    println!("Shared Local Slots ({}):", shared_slots.len());
    if shared_slots.is_empty() {
        println!("  (none)");
    } else {
        for slot in shared_slots {
            print_shared_slot_line(slot);
        }
    }

    println!();
    println!("Active Remote Attachments ({}):", attachments.len());
    if attachments.is_empty() {
        println!("  (none)");
    } else {
        for att in attachments {
            print_attachment_line(att);
        }
    }
}

/// Formats a [`FastPathKind`] short label.
pub fn format_fast_path_kind(kind: FastPathKind) -> &'static str {
    match kind {
        FastPathKind::Serial => "serial",
        FastPathKind::Adb => "adb",
        FastPathKind::Storage => "storage",
        FastPathKind::StorageNfs => "storage_nfs",
    }
}

/// Formats a single [`SharedSlotInfo`] summary line.
pub fn format_shared_slot_line(slot: &SharedSlotInfo) -> String {
    let target_desc = match &slot.share_mode {
        ShareMode::PortSticky(phys) => {
            if phys.companion_ports.is_empty() {
                format!("port {}", phys.canonical_id())
            } else {
                let comps = phys
                    .companion_ports
                    .iter()
                    .map(|p| p.canonical_id())
                    .collect::<Vec<_>>()
                    .join(",");
                format!("port {} (companions: {comps})", phys.canonical_id())
            }
        }
        ShareMode::DeviceMatch { vid, pid, serial } => match serial {
            Some(sn) => format!("device {vid:04x}:{pid:04x} serial={sn}"),
            None => format!("device {vid:04x}:{pid:04x}"),
        },
    };

    let dev_desc = match &slot.current_device {
        Some(d) => format!(
            "{} {} {}",
            format_mode_badge(d.inferred_mode),
            d.vid_pid_string(),
            d.product.as_deref().unwrap_or("USB Device")
        ),
        None => "(no device present)".to_string(),
    };

    let fast_path_desc = match slot.preferred_fast_path {
        Some(FastPathKind::StorageNfs) => match slot.storage_volume_name.as_deref() {
            Some(vol) if !vol.is_empty() => format!(" [Storage Fast-Path: {vol}] [NFSv3]"),
            _ => " [Storage Fast-Path] [NFSv3]".to_string(),
        },
        Some(FastPathKind::Storage) => match slot.storage_volume_name.as_deref() {
            Some(vol) if !vol.is_empty() => format!(" [Storage Fast-Path: {vol}] [WebDAV]"),
            _ => " [Storage Fast-Path] [WebDAV]".to_string(),
        },
        Some(FastPathKind::Adb) => " [ADB Fast-Path]".to_string(),
        Some(FastPathKind::Serial) => " [Serial Fast-Path]".to_string(),
        None => String::new(),
    };

    let lease_desc = match &slot.active_lease_holder {
        Some(holder) => format!(" leased-by={holder}"),
        None => String::new(),
    };

    format!(
        "  - {} [{}] ({}) -> {}{}{}",
        slot.slot_id,
        format_slot_state(slot.state),
        target_desc,
        dev_desc,
        fast_path_desc,
        lease_desc
    )
}

/// Prints a single [`SharedSlotInfo`] summary line.
pub fn print_shared_slot_line(slot: &SharedSlotInfo) {
    println!("{}", format_shared_slot_line(slot));
}

/// Formats an active [`LocalAttachmentInfo`] including Storage / ADB Fast-Path
/// mount & endpoint details and any prominent pre-flash warning.
pub fn format_attachment_lines(att: &LocalAttachmentInfo) -> String {
    let mut out = String::new();
    let bridge = att
        .local_bridge_addr
        .map(|a| a.to_string())
        .unwrap_or_else(|| "<pending>".to_string());
    let busid = att.busid.as_deref().unwrap_or("<waiting>");
    let fp_suffix = match att.fast_path {
        Some(kind) => format!(" fast_path={}", format_fast_path_kind(kind)),
        None => String::new(),
    };
    let _ = writeln!(
        out,
        "  - {} [{}] sticky={} busid={} bridge={}{} lease={}",
        att.attachment_id,
        format_slot_state(att.state),
        att.sticky,
        busid,
        bridge,
        fp_suffix,
        att.lease_id
    );
    match att.fast_path {
        Some(FastPathKind::StorageNfs) => {
            if let Some(mount_path) = &att.mount_path {
                match att.volume_name.as_deref() {
                    Some(vol) if !vol.is_empty() => {
                        let _ = writeln!(out, "    Mounted   : {mount_path} ({vol}, NFSv3)");
                    }
                    _ => {
                        let _ = writeln!(out, "    Mounted   : {mount_path} (NFSv3)");
                    }
                }
            }
            if let Some(nfs_url) = &att.webdav_url {
                let _ = writeln!(out, "    NFSv3     : {nfs_url}");
            }
        }
        Some(FastPathKind::Storage) => {
            if let Some(mount_path) = &att.mount_path {
                match att.volume_name.as_deref() {
                    Some(vol) if !vol.is_empty() => {
                        let _ = writeln!(out, "    Mounted   : {mount_path} ({vol}, WebDAV)");
                    }
                    _ => {
                        let _ = writeln!(out, "    Mounted   : {mount_path} (WebDAV)");
                    }
                }
            }
            if let Some(webdav_url) = &att.webdav_url {
                let _ = writeln!(out, "    WebDAV    : {webdav_url}");
            }
        }
        Some(FastPathKind::Adb) => {
            if let Some(addr) = att.local_bridge_addr {
                let _ = writeln!(out, "    ADB Direct: adb connect {addr}");
            }
        }
        Some(FastPathKind::Serial) | None => {}
    }
    if let Some(warning) = &att.link_warning {
        let _ = writeln!(out, "    [WARNING] {warning}");
    }
    out
}

/// Prints an active [`LocalAttachmentInfo`] with prominent pre-flash warning if present.
pub fn print_attachment_line(att: &LocalAttachmentInfo) {
    print!("{}", format_attachment_lines(att));
}

/// Prints `peers` in tabular human-readable form.
pub fn print_peers_human(peers: &[MeshPeer]) {
    if peers.is_empty() {
        println!("No Tailnet peers discovered yet.");
        return;
    }
    println!(
        "{:<22} {:<8} {:<18} {:<26} TAGS",
        "HOSTNAME", "STATE", "TAILNET IP", "LINK PATH"
    );
    for peer in peers {
        let state = if peer.online { "online" } else { "offline" };
        let ip = peer
            .tailnet_ips
            .first()
            .map(ToString::to_string)
            .unwrap_or_else(|| "-".to_string());
        let link = format_link_path(peer.link_path.as_ref());
        let tags = if peer.tags.is_empty() {
            "-".to_string()
        } else {
            peer.tags.join(",")
        };
        println!(
            "{:<22} {:<8} {:<18} {:<26} {}",
            peer.hostname, state, ip, link, tags
        );
    }
}

/// Prints local physical USB devices (`tailcable list`).
pub fn print_local_devices_human(devices: &[LocalUsbDeviceInfo], from_daemon: bool) {
    let source = if from_daemon {
        "daemon"
    } else {
        "direct OS topology (daemon not running)"
    };
    if devices.is_empty() {
        println!("No physical USB devices found ({source}).");
        return;
    }
    println!("Local USB Devices ({}, source: {source}):", devices.len());
    println!(
        "{:<12} {:<16} {:<11} {:<16} {:<14} {:<7} PRODUCT",
        "SLOT", "COMPANIONS", "VID:PID", "SPEED", "MODE", "SHARED"
    );
    for item in devices {
        let companions = if item.slot.companion_ports.is_empty() {
            "-".to_string()
        } else {
            item.slot
                .companion_ports
                .iter()
                .map(|c| c.canonical_id())
                .collect::<Vec<_>>()
                .join(",")
        };
        let label = match (&item.device.manufacturer, &item.device.product) {
            (Some(m), Some(p)) if !p.starts_with(m) => format!("{m} {p}"),
            (_, Some(p)) => p.clone(),
            (Some(m), None) => m.clone(),
            (None, None) => "<unknown>".to_string(),
        };
        let serial_suffix = item
            .device
            .serial
            .as_deref()
            .map(|s| format!(" (sn:{s})"))
            .unwrap_or_default();
        println!(
            "{:<12} {:<16} {:<11} {:<16} {:<14} {:<7} {}{}",
            item.slot.canonical_id(),
            companions,
            item.device.vid_pid_string(),
            item.device.speed.to_string(),
            format_mode_badge(item.device.inferred_mode),
            if item.shared { "yes" } else { "no" },
            label,
            serial_suffix
        );
    }
}

/// Formats `tailcable doctor` diagnostic checks grouped by role
/// (`Host Share (A -> B)`, `Client Receive (B <- A)`, and `Common` when present).
pub fn format_doctor_human(reports: &[DoctorReport]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "TailCable Environment Doctor ({} / {})",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let _ = writeln!(out, "==========================================");

    let sections: [(&str, DoctorRole, bool); 3] = [
        (
            "Host Share (A -> B) — sharing this computer's USB devices out",
            DoctorRole::HostShare,
            true,
        ),
        (
            "Client Receive (B <- A) — attaching & flashing remote USB devices here",
            DoctorRole::ClientReceive,
            true,
        ),
        ("Common", DoctorRole::Common, false),
    ];

    for (title, role, always_show) in sections {
        let items: Vec<&DoctorReport> = reports.iter().filter(|r| r.role == role).collect();
        if items.is_empty() && !always_show {
            continue;
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "{title}");
        if items.is_empty() {
            let _ = writeln!(out, "  (none)");
            continue;
        }
        for r in items {
            let badge = match r.status {
                DoctorStatus::Ok => "[OK]  ",
                DoctorStatus::Warn => "[WARN]",
                DoctorStatus::Fail => "[FAIL]",
            };
            let opt_suffix = if r.optional { " (optional)" } else { "" };
            let _ = writeln!(out, "  {badge} {}{} — {}", r.name, opt_suffix, r.summary);
            if let Some(hint) = &r.remediation {
                let _ = writeln!(out, "         Fix: {hint}");
            }
        }
    }

    out
}

/// Formats a 6-digit PIN/SAS code with a middle space (e.g. `"482917"` -> `"482 917"`).
pub fn format_six_digit_code(code: &str) -> String {
    let trimmed = code.trim();
    if trimmed.len() == 6 && trimmed.chars().all(|c| c.is_ascii_digit()) {
        format!("{} {}", &trimmed[..3], &trimmed[3..])
    } else {
        trimmed.to_string()
    }
}

/// Prints `tailcable lan discover` output in human-readable form.
pub fn print_lan_discover_human(
    peers: &[LanDiscoveredPeer],
    local_ips: &[IpAddr],
    pair_port: u16,
    pending_requests: &[PendingLanPairRequest],
    paired_peers: &[PairedLanPeer],
) {
    let ips = if local_ips.is_empty() {
        "<none>".to_string()
    } else {
        local_ips
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    println!("TailCable LAN Discovery");
    println!("-----------------------");
    println!("Local LAN IP(s) : {ips} (pair port :{pair_port})");

    println!();
    println!("Nearby LAN Computers ({}):", peers.len());
    if peers.is_empty() {
        println!("  (none discovered yet)");
    } else {
        println!(
            "  {:<22} {:<10} {:<22} {:<10} NODE ID",
            "HOSTNAME", "OS", "ADDRESS", "STATUS"
        );
        for p in peers {
            let status = if p.paired { "paired" } else { "unpaired" };
            let addr = format!("{}:{}", p.lan_ip, p.pair_port);
            println!(
                "  {:<22} {:<10} {:<22} {:<10} {}",
                p.hostname, p.os, addr, status, p.node_id
            );
        }
    }

    if !pending_requests.is_empty() {
        println!();
        println!(
            "Pending Incoming Pair Requests ({}):",
            pending_requests.len()
        );
        for req in pending_requests {
            println!(
                "  - {} ({}, {}) — confirm code: {} [request_id: {}]",
                req.hostname,
                req.remote_ip,
                req.os,
                format_six_digit_code(&req.confirm_code),
                req.request_id
            );
            println!(
                "    Approve: `tailcable lan approve {}` | Reject: `tailcable lan reject {}`",
                req.request_id, req.request_id
            );
        }
    }

    println!();
    println!("Paired LAN Peers ({}):", paired_peers.len());
    if paired_peers.is_empty() {
        println!("  (none)");
    } else {
        for peer in paired_peers {
            println!(
                "  - {} ({}, {}) [node_id: {}]",
                peer.hostname, peer.last_ip, peer.os, peer.node_id
            );
        }
    }
}

/// Prints `tailcable lan pending` output in human-readable form.
pub fn print_lan_pending_human(
    requests: &[PendingLanPairRequest],
    outgoing: Option<&OutgoingLanPairInfo>,
) {
    println!("Pending Incoming Pair Requests ({}):", requests.len());
    if requests.is_empty() {
        println!("  (none)");
    } else {
        for req in requests {
            println!(
                "  - {} ({}, {}) — confirm code: {} [request_id: {}]",
                req.hostname,
                req.remote_ip,
                req.os,
                format_six_digit_code(&req.confirm_code),
                req.request_id
            );
        }
    }

    if let Some(out) = outgoing {
        println!();
        println!(
            "Active Outgoing Pair Request -> {} ({}): confirm code {}",
            out.remote_hostname,
            out.target,
            format_six_digit_code(&out.confirm_code)
        );
    }
}

/// Prints `tailcable lan code` output in human-readable form.
pub fn print_lan_code_human(code: &LanPairingCode) {
    let ips = if code.lan_ips.is_empty() {
        "<local-ip>".to_string()
    } else {
        code.lan_ips
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    println!("LAN Pairing PIN (valid for 5 minutes):");
    println!("  PIN       : {}", format_six_digit_code(&code.code));
    println!("  Address   : {ips} (port :{})", code.pair_port);
    if let Some(first_ip) = code.lan_ips.first() {
        println!(
            "  On peer   : tailcable lan pair {}:{} --code {}",
            first_ip, code.pair_port, code.code
        );
    }
}

/// Prints paired LAN peer confirmation in human-readable form.
pub fn print_lan_paired_human(peer: &PairedLanPeer) {
    println!(
        "Paired with LAN computer '{}' ({}, {}) [node_id: {}]",
        peer.hostname, peer.last_ip, peer.os, peer.node_id
    );
}

/// Prints `tailcable doctor` diagnostic checks with role sections and remediation hints.
pub fn print_doctor_human(reports: &[DoctorReport]) {
    print!("{}", format_doctor_human(reports));
}
