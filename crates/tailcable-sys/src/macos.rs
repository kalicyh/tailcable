//! macOS IOKit USB topology, USB2/USB3 companion-port pairing (heuristic +
//! explicit user calibration map), and macOS environment doctor checks.
//!
//! Pure `locationID` decoding, calibration persistence, and companion-port
//! pairing heuristics are compiled unconditionally so they can be unit-tested
//! on all operating systems.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{EnumeratedUsbDevice, PortAddress, Result, SysError, UsbSpeed};

/// Decoded components of a macOS IOKit 32-bit `locationID`.
///
/// Format:
/// - Bits 31..24: host controller / bus ID byte (`bus_id = format!("{:02x}", controller_id)`).
/// - Bits 23..0: up to 6 non-zero-terminated 4-bit nibbles giving the hub port chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOsLocationId {
    pub controller_id: u8,
    pub bus_id: String,
    pub port_chain: Vec<u8>,
}

/// Decodes a macOS IOKit `locationID` using the exact nibble layout used by
/// Apple IOKit (`AppleUSBHostController`) and `nusb`.
pub fn parse_macos_location_id(location_id: u32) -> MacOsLocationId {
    let controller_id = (location_id >> 24) as u8;
    let bus_id = format!("{controller_id:02x}");

    let mut port_chain = Vec::new();
    let mut shift = location_id << 8;
    while shift != 0 {
        let nibble = (shift >> 28) as u8;
        port_chain.push(nibble);
        shift <<= 4;
    }

    MacOsLocationId {
        controller_id,
        bus_id,
        port_chain,
    }
}

/// Encodes `(controller_id, port_chain)` back into a 32-bit macOS `locationID`
/// (up to 6 hub levels, 4 bits per port).
pub fn encode_macos_location_id(controller_id: u8, port_chain: &[u8]) -> Option<u32> {
    if port_chain.len() > 6 || port_chain.iter().any(|&p| p > 0x0f) {
        return None;
    }
    let mut id = u32::from(controller_id) << 24;
    for (idx, &port) in port_chain.iter().enumerate() {
        let shift = 20 - (idx * 4);
        id |= u32::from(port) << shift;
    }
    Some(id)
}

/// Simplified descriptor of a macOS USB host controller bus (from `nusb::list_buses`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacOsBusDescriptor {
    pub bus_id: String,
    pub location_id: u32,
    pub class_name: String,
    pub provider_class_name: String,
    pub is_xhci: bool,
    pub is_ehci: bool,
}

/// Explicit bidirectional user calibration map for macOS USB2/USB3 companion
/// ports (persisted as JSON when the user runs port calibration).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanionCalibrationMap {
    /// Maps canonical port address string (e.g. `"01-1.2"`) to paired companion ports.
    pub pairs: BTreeMap<String, Vec<PortAddress>>,
}

impl CompanionCalibrationMap {
    /// Creates an empty calibration map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a symmetric companion pair `a <-> b`.
    pub fn add_pair(&mut self, a: PortAddress, b: PortAddress) {
        if a == b {
            return;
        }
        let a_key = a.canonical_id();
        let b_key = b.canonical_id();

        let a_list = self.pairs.entry(a_key).or_default();
        if !a_list.contains(&b) {
            a_list.push(b.clone());
        }

        let b_list = self.pairs.entry(b_key).or_default();
        if !b_list.contains(&a) {
            b_list.push(a);
        }
    }

    /// Looks up all explicitly calibrated companion ports for `addr`.
    pub fn companions_for(&self, addr: &PortAddress) -> Vec<PortAddress> {
        self.pairs
            .get(&addr.canonical_id())
            .cloned()
            .unwrap_or_default()
    }

    /// Loads a calibration map from a JSON file; returns empty if missing.
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw).map_err(|e| {
            SysError::InvalidArgument(format!(
                "invalid macOS companion calibration JSON at {}: {e}",
                path.display()
            ))
        })
    }

    /// Saves the calibration map to a JSON file, creating parent directories if needed.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| {
            SysError::InvalidArgument(format!("failed to serialize calibration map: {e}"))
        })?;
        fs::write(path, json)?;
        Ok(())
    }
}

/// Resolves macOS USB 2.0 / USB 3.0 companion ports for `device` using:
///
/// 1. Explicit entries in `calibration` (highest priority, exact match).
/// 2. **Apple Silicon per-socket XHCI heuristic**: On Apple Silicon Macs
///    (`AppleT81xxUSBXHCI` / `AppleUSBXHCI`), each USB-C receptacle owns an
///    XHCI controller whose root port `1` carries USB 2.0 (LS/FS/HS) and root
///    port `2` carries USB 3.x (SS/SS+) — preserving identical downstream hub
///    port suffixes `port_chain[1..]`.
/// 3. **Dual-controller / Intel paired-bus heuristic**: When two host
///    controllers represent paired USB2/USB3 buses (e.g. EHCI+XHCI or adjacent
///    controller IDs under the same PCI provider), pairs `(companion_bus, same_port_chain)`.
pub fn resolve_macos_companions(
    device: &EnumeratedUsbDevice,
    known_buses: &[MacOsBusDescriptor],
    calibration: &CompanionCalibrationMap,
) -> Vec<PortAddress> {
    let primary = device.port_address();
    let mut companions = Vec::new();
    let mut push_unique = |candidate: PortAddress| {
        if candidate != primary && !companions.contains(&candidate) {
            companions.push(candidate);
        }
    };

    // 1. Explicit user calibration always takes precedence.
    for calibrated in calibration.companions_for(&primary) {
        push_unique(calibrated);
    }

    // Derive normalized port_chain (preferring location_id if port_chain empty).
    let (bus_id, port_chain) = if !device.port_chain.is_empty() {
        (device.bus_id.clone(), device.port_chain.clone())
    } else if let Some(loc_id) = device.location_id {
        let decoded = parse_macos_location_id(loc_id);
        (decoded.bus_id, decoded.port_chain)
    } else {
        (device.bus_id.clone(), Vec::new())
    };

    let own_bus = known_buses.iter().find(|b| b.bus_id == bus_id);
    let is_apple_silicon_xhci = own_bus.is_some_and(|b| {
        b.is_xhci
            && (b.class_name.starts_with("AppleT8")
                || b.class_name.starts_with("AppleT6")
                || b.class_name.contains("USBXHCI"))
    });

    // 2. Apple Silicon single-socket XHCI heuristic:
    // Root port 1 (USB2) <-> Root port 2 (USB3), keeping downstream hub suffix intact.
    if !port_chain.is_empty() && (is_apple_silicon_xhci || known_buses.is_empty()) {
        let root_port = port_chain[0];
        let paired_root = match (root_port, device.summary.speed) {
            (1, UsbSpeed::Low | UsbSpeed::Full | UsbSpeed::High | UsbSpeed::Unknown) => Some(2),
            (2, UsbSpeed::Super | UsbSpeed::SuperPlus | UsbSpeed::Unknown) => Some(1),
            // Even if speed wasn't strictly in the expected tier (e.g. USB2 hub on port 2
            // or USB3 device re-enumerating on port 1), toggle 1 <-> 2 on Apple Silicon XHCI.
            (1, _) if is_apple_silicon_xhci => Some(2),
            (2, _) if is_apple_silicon_xhci => Some(1),
            _ => None,
        };
        if let Some(alt_root) = paired_root {
            let mut alt_chain = port_chain.clone();
            alt_chain[0] = alt_root;
            push_unique(PortAddress::new(bus_id.clone(), alt_chain));
        }
    }

    // 3. Dual-controller / paired USB2/USB3 bus heuristic (Intel Macs / Thunderbolt docks):
    // Pair another bus sharing the same provider or EHCI<->XHCI pair with identical port_chain.
    if let Some(bus) = own_bus {
        let own_ctrl = (bus.location_id >> 24) as u8;
        for other in known_buses {
            if other.bus_id == bus.bus_id {
                continue;
            }
            let other_ctrl = (other.location_id >> 24) as u8;
            let complementary_hci =
                (bus.is_ehci && other.is_xhci) || (bus.is_xhci && other.is_ehci);
            let same_provider_adjacent = !bus.provider_class_name.is_empty()
                && bus.provider_class_name == other.provider_class_name
                && own_ctrl.abs_diff(other_ctrl) == 1
                && !bus.class_name.starts_with("AppleT8")
                && !bus.class_name.starts_with("AppleT6");

            if (complementary_hci || same_provider_adjacent) && !port_chain.is_empty() {
                push_unique(PortAddress::new(other.bus_id.clone(), port_chain.clone()));
            }
        }
    }

    companions
}

// ============================================================================
// Live macOS TopologyProvider & Doctor Checks
// ============================================================================

#[cfg(target_os = "macos")]
mod platform {
    use std::path::{Path, PathBuf};

    use nusb::{MaybeFuture, UsbControllerType};
    use tokio::sync::mpsc;

    use super::{resolve_macos_companions, CompanionCalibrationMap, MacOsBusDescriptor};
    use crate::macos_vm::{
        detect_available_runtimes, detect_bundled_vm_dir, find_binary_in_path,
        resolve_vm_image_paths, VmRuntime,
    };
    use crate::nusb_topo::NusbTopologyProvider;
    use crate::{
        DoctorCheck, DoctorReport, DoctorRole, DoctorStatus, EnumeratedUsbDevice, HotplugEvent,
        PhysicalSlotId, Result, TopologyProvider,
    };

    /// Default calibration map file location on macOS (`~/.config/tailcable/companion_ports.json`).
    pub fn default_calibration_path() -> Option<PathBuf> {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|h| h.join(".config/tailcable/companion_ports.json"))
    }

    /// macOS [`TopologyProvider`] backed by `nusb`/IOKit with USB2/USB3
    /// companion-port heuristics and optional calibration map.
    #[derive(Debug, Clone)]
    pub struct MacOsTopologyProvider {
        inner: NusbTopologyProvider,
        calibration: CompanionCalibrationMap,
    }

    impl Default for MacOsTopologyProvider {
        fn default() -> Self {
            Self::new()
        }
    }

    impl MacOsTopologyProvider {
        /// Creates a `MacOsTopologyProvider`, loading `~/.config/tailcable/companion_ports.json`
        /// if present.
        pub fn new() -> Self {
            let calibration = default_calibration_path()
                .and_then(|p| CompanionCalibrationMap::load_or_default(&p).ok())
                .unwrap_or_default();
            Self {
                inner: NusbTopologyProvider::new(),
                calibration,
            }
        }

        /// Creates a `MacOsTopologyProvider` with an explicit calibration map.
        pub fn with_calibration(calibration: CompanionCalibrationMap) -> Self {
            Self {
                inner: NusbTopologyProvider::new(),
                calibration,
            }
        }

        fn query_buses() -> Vec<MacOsBusDescriptor> {
            let Ok(iter) = nusb::list_buses().wait() else {
                return Vec::new();
            };
            iter.map(|b| MacOsBusDescriptor {
                bus_id: b.bus_id().to_string(),
                location_id: b.location_id(),
                class_name: b.class_name().to_string(),
                provider_class_name: b.provider_class_name().to_string(),
                is_xhci: b.controller_type() == Some(UsbControllerType::XHCI),
                is_ehci: b.controller_type() == Some(UsbControllerType::EHCI),
            })
            .collect()
        }
    }

    impl TopologyProvider for MacOsTopologyProvider {
        fn list_devices(&self) -> Result<Vec<EnumeratedUsbDevice>> {
            self.inner.list_devices()
        }

        fn resolve_physical_slot(&self, device: &EnumeratedUsbDevice) -> PhysicalSlotId {
            let buses = Self::query_buses();
            let companions = resolve_macos_companions(device, &buses, &self.calibration);
            PhysicalSlotId::with_companion_ports(
                device.bus_id.clone(),
                device.port_chain.clone(),
                companions,
            )
        }

        fn watch_hotplug(&self) -> Result<mpsc::Receiver<HotplugEvent>> {
            self.inner.watch_hotplug()
        }
    }

    struct MacOsIoKitUsbDoctorCheck;

    impl DoctorCheck for MacOsIoKitUsbDoctorCheck {
        fn name(&self) -> &'static str {
            "macos.host.iokit_usb"
        }

        fn check(&self) -> DoctorReport {
            match NusbTopologyProvider::enumerate_devices() {
                Ok(devs) => DoctorReport {
                    name: self.name().to_string(),
                    role: DoctorRole::HostShare,
                    optional: false,
                    status: DoctorStatus::Ok,
                    summary: format!(
                        "IOKit USB access ready ({} device(s) visible) — sharing local phones and dev-boards to Windows/Linux works natively with zero extra drivers or VM",
                        devs.len()
                    ),
                    remediation: None,
                },
                Err(e) => DoctorReport {
                    name: self.name().to_string(),
                    role: DoctorRole::HostShare,
                    optional: false,
                    status: DoctorStatus::Fail,
                    summary: format!("IOKit USB enumeration failed: {e}"),
                    remediation: Some(
                        "Ensure the process is not sandboxed from IOKit USB services.".to_string(),
                    ),
                },
            }
        }
    }

    struct MacOsFastPathDoctorCheck;

    impl DoctorCheck for MacOsFastPathDoctorCheck {
        fn name(&self) -> &'static str {
            "macos.client.fastpath"
        }

        fn check(&self) -> DoctorReport {
            if Path::new("/dev/ptmx").exists() {
                DoctorReport {
                    name: self.name().to_string(),
                    role: DoctorRole::ClientReceive,
                    optional: false,
                    status: DoctorStatus::Ok,
                    summary: "Native zero-VM UART serial PTY (/tmp/tailcable-tty-*), ADB TCP forwarding & USB storage file-level fast-path ready".to_string(),
                    remediation: None,
                }
            } else {
                DoctorReport {
                    name: self.name().to_string(),
                    role: DoctorRole::ClientReceive,
                    optional: false,
                    status: DoctorStatus::Warn,
                    summary: "/dev/ptmx unavailable; ADB TCP forwarding works natively, but zero-VM UART serial PTY cannot open pseudo-terminals".to_string(),
                    remediation: Some(
                        "Ensure the process is not restricted from accessing /dev/ptmx.".to_string(),
                    ),
                }
            }
        }
    }

    struct MacOsMicroVmRuntimeDoctorCheck;

    impl DoctorCheck for MacOsMicroVmRuntimeDoctorCheck {
        fn name(&self) -> &'static str {
            "macos.client.microvm_runtime"
        }

        fn check(&self) -> DoctorReport {
            let bundled_dir = detect_bundled_vm_dir();
            if let (Some(bdir), Some(vfkit_path)) = (&bundled_dir, find_binary_in_path("vfkit")) {
                if vfkit_path.starts_with(bdir) {
                    return DoctorReport {
                        name: self.name().to_string(),
                        role: DoctorRole::ClientReceive,
                        optional: true,
                        status: DoctorStatus::Ok,
                        summary: format!(
                            "Bundled vfkit Micro-VM runtime ready ({}) — offline remote Fastboot/DFU/EDL flashing works out of the box",
                            vfkit_path.display()
                        ),
                        remediation: None,
                    };
                }
            }

            let available = detect_available_runtimes();
            if !available.is_empty() {
                let names: Vec<&str> = available.iter().map(VmRuntime::binary_name).collect();
                DoctorReport {
                    name: self.name().to_string(),
                    role: DoctorRole::ClientReceive,
                    optional: true,
                    status: DoctorStatus::Ok,
                    summary: format!(
                        "Micro-VM runtime available: {} (preferred: {}) — full-protocol remote Fastboot/DFU/EDL flashing ready",
                        names.join(", "),
                        available[0].display_name()
                    ),
                    remediation: None,
                }
            } else {
                DoctorReport {
                    name: self.name().to_string(),
                    role: DoctorRole::ClientReceive,
                    optional: true,
                    status: DoctorStatus::Warn,
                    summary: "No Linux Micro-VM runtime detected (`vfkit`, `orbctl`, or `limactl`). Optional: only needed when flashing remote Fastboot/DFU/EDL devices directly from macOS.".to_string(),
                    remediation: Some(
                        "Use the bundled TailCable.app (includes vfkit offline) or install vfkit via Homebrew: `brew install vfkit`.".to_string(),
                    ),
                }
            }
        }
    }

    struct MacOsMicroVmImageDoctorCheck;

    impl DoctorCheck for MacOsMicroVmImageDoctorCheck {
        fn name(&self) -> &'static str {
            "macos.client.microvm_image"
        }

        fn check(&self) -> DoctorReport {
            let (kernel, initramfs, is_bundled) = resolve_vm_image_paths();
            let dir_display = kernel
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| kernel.display().to_string());
            if kernel.is_file() && initramfs.is_file() {
                let summary = if is_bundled {
                    format!(
                        "Bundled offline Linux kernel (vhci_hcd) & flashing initramfs ready in {dir_display}"
                    )
                } else {
                    format!("vfkit kernel & initramfs present in {dir_display}")
                };
                DoctorReport {
                    name: self.name().to_string(),
                    role: DoctorRole::ClientReceive,
                    optional: true,
                    status: DoctorStatus::Ok,
                    summary,
                    remediation: None,
                }
            } else {
                DoctorReport {
                    name: self.name().to_string(),
                    role: DoctorRole::ClientReceive,
                    optional: true,
                    status: DoctorStatus::Warn,
                    summary: format!(
                        "vfkit Micro-VM kernel/initramfs not installed yet in {dir_display} (optional: only needed for remote Fastboot/DFU/EDL flashing from macOS)"
                    ),
                    remediation: Some(
                        "Use the bundled TailCable.app (includes prebuilt ARM64 kernel + initramfs offline) or run `scripts/fetch-macos-vm-bundle.sh`.".to_string(),
                    ),
                }
            }
        }
    }

    /// Returns all macOS-specific [`DoctorCheck`] instances.
    pub fn doctor_checks() -> Vec<Box<dyn DoctorCheck>> {
        vec![
            Box::new(MacOsIoKitUsbDoctorCheck),
            Box::new(MacOsFastPathDoctorCheck),
            Box::new(MacOsMicroVmRuntimeDoctorCheck),
            Box::new(MacOsMicroVmImageDoctorCheck),
        ]
    }
}

#[cfg(target_os = "macos")]
pub use platform::{default_calibration_path, doctor_checks, MacOsTopologyProvider};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{InferredDeviceMode, UsbDeviceSummary};

    fn sample_macos_device(
        bus_id: &str,
        port_chain: Vec<u8>,
        location_id: u32,
        speed: UsbSpeed,
    ) -> EnumeratedUsbDevice {
        EnumeratedUsbDevice {
            device_id: "1234".to_string(),
            bus_id: bus_id.to_string(),
            port_chain: port_chain.clone(),
            busnum: None,
            device_address: 2,
            busid: crate::format_busid(bus_id, &port_chain),
            devid: 0x0001_0002,
            sysfs_path: None,
            location_id: Some(location_id),
            windows_instance_id: None,
            windows_location_paths: Vec::new(),
            windows_driver: None,
            summary: UsbDeviceSummary {
                vid: 0x18d1,
                pid: 0x4ee7,
                manufacturer: Some("Google".to_string()),
                product: Some("Pixel".to_string()),
                serial: Some("SERIAL1".to_string()),
                speed,
                device_class: 0,
                device_subclass: 0,
                device_protocol: 0,
                interfaces: Vec::new(),
                inferred_mode: InferredDeviceMode::Adb,
            },
        }
    }

    #[test]
    fn location_id_decode_and_encode_roundtrip() {
        let decoded = parse_macos_location_id(0x0123_4000);
        assert_eq!(decoded.controller_id, 0x01);
        assert_eq!(decoded.bus_id, "01");
        assert_eq!(decoded.port_chain, vec![2, 3, 4]);
        assert_eq!(
            encode_macos_location_id(0x01, &[2, 3, 4]),
            Some(0x0123_4000)
        );

        let root_only = parse_macos_location_id(0x0010_0000);
        assert_eq!(root_only.bus_id, "00");
        assert_eq!(root_only.port_chain, vec![1]);
        assert_eq!(encode_macos_location_id(0x00, &[1]), Some(0x0010_0000));
    }

    #[test]
    fn apple_silicon_xhci_pairs_usb3_and_usb2_on_same_socket() {
        let buses = vec![MacOsBusDescriptor {
            bus_id: "01".to_string(),
            location_id: 0x0100_0000,
            class_name: "AppleT8132USBXHCI".to_string(),
            provider_class_name: "AppleARMIODevice".to_string(),
            is_xhci: true,
            is_ehci: false,
        }];

        // Phone connected via USB 3.0 SuperSpeed behind a USB-C hub: bus 01, chain [2, 3].
        let adb_dev = sample_macos_device("01", vec![2, 3], 0x0123_0000, UsbSpeed::Super);
        let companions =
            resolve_macos_companions(&adb_dev, &buses, &CompanionCalibrationMap::new());
        assert_eq!(companions, vec![PortAddress::new("01", vec![1, 3])]);

        // After `adb reboot bootloader`, phone re-enumerates at USB 2.0 HighSpeed on [1, 3].
        let fb_dev = sample_macos_device("01", vec![1, 3], 0x0113_0000, UsbSpeed::High);
        let fb_companions =
            resolve_macos_companions(&fb_dev, &buses, &CompanionCalibrationMap::new());
        assert_eq!(fb_companions, vec![PortAddress::new("01", vec![2, 3])]);
    }

    #[test]
    fn dual_controller_ehci_xhci_pairs_same_port_chain() {
        let buses = vec![
            MacOsBusDescriptor {
                bus_id: "14".to_string(),
                location_id: 0x1400_0000,
                class_name: "AppleUSBEHCI".to_string(),
                provider_class_name: "IOPCIDevice".to_string(),
                is_xhci: false,
                is_ehci: true,
            },
            MacOsBusDescriptor {
                bus_id: "15".to_string(),
                location_id: 0x1500_0000,
                class_name: "AppleUSBXHCI".to_string(),
                provider_class_name: "IOPCIDevice".to_string(),
                is_xhci: true,
                is_ehci: false,
            },
        ];

        let dev = sample_macos_device("14", vec![3, 1], 0x1431_0000, UsbSpeed::High);
        let companions = resolve_macos_companions(&dev, &buses, &CompanionCalibrationMap::new());
        assert_eq!(companions, vec![PortAddress::new("15", vec![3, 1])]);
    }

    #[test]
    fn explicit_calibration_map_persists_and_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("companion_ports.json");

        let mut map = CompanionCalibrationMap::new();
        let usb3 = PortAddress::new("02", vec![4, 1]);
        let usb2 = PortAddress::new("03", vec![1, 1]);
        map.add_pair(usb3.clone(), usb2.clone());
        map.save(&file).unwrap();

        let reloaded = CompanionCalibrationMap::load_or_default(&file).unwrap();
        assert_eq!(reloaded.companions_for(&usb3), vec![usb2.clone()]);
        assert_eq!(reloaded.companions_for(&usb2), vec![usb3.clone()]);

        let dev = sample_macos_device("02", vec![4, 1], 0x0241_0000, UsbSpeed::Super);
        let resolved = resolve_macos_companions(&dev, &[], &reloaded);
        assert!(resolved.contains(&usb2));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn live_macos_topology_provider_enumerates_and_resolves() {
        use crate::TopologyProvider;
        let provider = MacOsTopologyProvider::new();
        let devices = provider.list_devices().expect("macOS IOKit list_devices");
        for dev in &devices {
            let slot = provider.resolve_physical_slot(dev);
            assert!(slot.matches_port(&dev.bus_id, &dev.port_chain));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_doctor_separates_host_and_client_roles() {
        use crate::{DoctorRole, DoctorStatus};

        let reports: Vec<_> = doctor_checks().into_iter().map(|c| c.check()).collect();
        assert_eq!(reports.len(), 4);

        assert_eq!(reports[0].name, "macos.host.iokit_usb");
        assert_eq!(reports[0].role, DoctorRole::HostShare);
        assert!(!reports[0].optional);
        assert_eq!(reports[0].status, DoctorStatus::Ok);

        assert_eq!(reports[1].name, "macos.client.fastpath");
        assert_eq!(reports[1].role, DoctorRole::ClientReceive);
        assert!(!reports[1].optional);
        assert_eq!(reports[1].status, DoctorStatus::Ok);

        assert_eq!(reports[2].name, "macos.client.microvm_runtime");
        assert_eq!(reports[2].role, DoctorRole::ClientReceive);
        assert!(reports[2].optional);

        assert_eq!(reports[3].name, "macos.client.microvm_image");
        assert_eq!(reports[3].role, DoctorRole::ClientReceive);
        assert!(reports[3].optional);
    }
}
