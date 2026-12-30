//! Human-readable and `--json` output formatters for `tailcable-cli`.

use anyhow::Result;
use serde::Serialize;
use tailcable_daemon::{LocalAttachmentInfo, LocalUsbDeviceInfo};
use tailcable_net::{LinkPath, MeshPeer, MeshStatus};
use tailcable_proto::{InferredDeviceMode, ShareMode, SharedSlotInfo, SlotState};
use tailcable_sys::{DoctorReport, DoctorStatus};

/// Prints `value` as pretty JSON.
pub fn print_json<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// Formats a [`LinkPath`] for human-readable terminal display.
pub fn format_link_path(path: Option<&LinkPath>) -> String {
    match path {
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

    let direct_count = mesh
        .peers
        .iter()
        .filter(|p| p.link_path.as_ref().is_some_and(LinkPath::is_direct))
        .count();
    let derp_count = mesh
        .peers
        .iter()
        .filter(|p| p.link_path.as_ref().is_some_and(|l| !l.is_direct()))
        .count();
    let online_count = mesh.peers.iter().filter(|p| p.online).count();
    println!(
        "Peers         : {} online / {} total (Direct P2P: {}, DERP Relay: {})",
        online_count,
        mesh.peers.len(),
        direct_count,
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

/// Prints a single [`SharedSlotInfo`] summary line.
pub fn print_shared_slot_line(slot: &SharedSlotInfo) {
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

    let lease_desc = match &slot.active_lease_holder {
        Some(holder) => format!(" leased-by={holder}"),
        None => String::new(),
    };

    println!(
        "  - {} [{}] ({}) -> {}{}",
        slot.slot_id,
        format_slot_state(slot.state),
        target_desc,
        dev_desc,
        lease_desc
    );
}

/// Prints an active [`LocalAttachmentInfo`] with prominent pre-flash warning if present.
pub fn print_attachment_line(att: &LocalAttachmentInfo) {
    let bridge = att
        .local_bridge_addr
        .map(|a| a.to_string())
        .unwrap_or_else(|| "<pending>".to_string());
    let busid = att.busid.as_deref().unwrap_or("<waiting>");
    println!(
        "  - {} [{}] sticky={} busid={} bridge={} lease={}",
        att.attachment_id,
        format_slot_state(att.state),
        att.sticky,
        busid,
        bridge,
        att.lease_id
    );
    if let Some(warning) = &att.link_warning {
        println!("    [WARNING] {warning}");
    }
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

/// Prints `tailcable doctor` diagnostic checks with actionable remediation hints.
pub fn print_doctor_human(reports: &[DoctorReport]) {
    println!(
        "TailCable Environment Doctor ({} / {})",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    println!("------------------------------------------");
    for r in reports {
        let badge = match r.status {
            DoctorStatus::Ok => "[OK]  ",
            DoctorStatus::Warn => "[WARN]",
            DoctorStatus::Fail => "[FAIL]",
        };
        println!("{badge} {} — {}", r.name, r.summary);
        if let Some(hint) = &r.remediation {
            println!("       Fix: {hint}");
        }
    }
}
