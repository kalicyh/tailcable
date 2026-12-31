//! Cross-platform OS USB topology discovery, USB2/USB3 companion-port pairing,
//! and Host/Client virtual USB (VHCI) driver adapters for TailCable.
//!
//! Pure parsing, formatting, companion-port heuristics, and CLI argument
//! builders for Linux (`linux_sysfs`), Windows (`windows_driver`), and macOS
//! (`macos`, `macos_vm`, `macos_fastpath`) are compiled unconditionally so they
//! can be unit-tested on every development platform.

use std::net::SocketAddr;
use std::path::PathBuf;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

pub use tailcable_proto::{
    infer_device_mode, normalize_bus_id, InferredDeviceMode, PhysicalSlotId, PortAddress,
    UsbDeviceSummary, UsbInterfaceSummary, UsbSpeed,
};

pub mod linux_sysfs;
pub mod macos;
pub mod macos_fastpath;
pub mod macos_vm;
pub mod nusb_topo;
pub mod storage_fastpath;
pub mod windows_driver;

pub use storage_fastpath::{
    default_storage_mount_root, mount_nfs_volume, mount_webdav_volume, normalize_macos_mount_path,
    parse_windows_usb_volumes_json, resolve_usb_storage_volumes,
    resolve_usb_storage_volumes_for_device, sanitize_nfs_export_segment, sanitize_volume_dir_name,
    unmount_storage_volume, unmount_storage_volume_with_force, unmount_webdav_volume,
    validate_webdav_url, MountedUsbVolume, StorageExportRoot, StorageMountInfo,
};

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "windows")]
pub mod windows;

/// Unified error type for `tailcable-sys`.
#[derive(Debug, thiserror::Error)]
pub enum SysError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("USB enumeration/access error: {0}")]
    Usb(String),

    #[error("sysfs parsing error: {0}")]
    SysfsParse(String),

    #[error("virtual USB driver error: {0}")]
    Driver(String),

    #[error("no free {hub:?} port available on VHCI controller")]
    NoFreeVhciPort { hub: HubSpeed },

    #[error("micro-VM error: {0}")]
    Vm(String),

    #[error("fast-path error: {0}")]
    FastPath(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("unsupported on this platform: {0}")]
    UnsupportedPlatform(String),

    #[error("external command `{program}` failed (exit={status:?}): {stderr}")]
    CommandFailed {
        program: String,
        status: Option<i32>,
        stderr: String,
    },
}

/// Convenience result alias for `tailcable-sys`.
pub type Result<T> = std::result::Result<T, SysError>;

/// Formats a canonical USB/IP-style busid (e.g. `"1-2.3"`, `"01-1.2"`, or `"4821-5.1"`).
///
/// Normalizes `bus_id` via [`normalize_bus_id`] so long Windows PnP paths are
/// always shortened into USB/IP-safe identifiers (`< 32` bytes).
pub fn format_busid(bus_id: &str, port_chain: &[u8]) -> String {
    PortAddress::new(normalize_bus_id(bus_id), port_chain.to_vec()).canonical_id()
}

/// Computes a 32-bit USB/IP `devid = (busnum << 16) | devnum`.
///
/// Uses `busnum` when available (Linux); otherwise parses `bus_id` as decimal
/// or hexadecimal, falling back to a deterministic non-zero hash byte.
pub fn compute_devid(bus_id: &str, busnum: Option<u8>, device_address: u8) -> u32 {
    let bus_u16 = if let Some(b) = busnum {
        u16::from(b)
    } else if let Ok(dec) = bus_id.parse::<u16>() {
        dec
    } else if let Ok(hex) = u16::from_str_radix(bus_id.trim_start_matches("0x"), 16) {
        hex
    } else {
        // Deterministic non-zero fallback derived from bus_id bytes.
        let mut h: u16 = 0;
        for b in bus_id.as_bytes() {
            h = h.wrapping_mul(31).wrapping_add(u16::from(*b));
        }
        h.max(1)
    };
    let dev_u16 = u16::from(device_address.max(1));
    (u32::from(bus_u16.max(1)) << 16) | u32::from(dev_u16)
}

/// A live USB device discovered by the host OS topology layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumeratedUsbDevice {
    /// Opaque stable identifier string matching [`HotplugEvent::Disconnected`].
    pub device_id: String,
    /// Host controller / bus identifier string (e.g. `"1"` on Linux, `"01"` on macOS).
    pub bus_id: String,
    /// Hub port path from root hub down to this physical device.
    pub port_chain: Vec<u8>,
    /// Numeric bus number when exposed by the OS (Linux `busnum`).
    pub busnum: Option<u8>,
    /// USB device address assigned on the bus (`devnum`).
    pub device_address: u8,
    /// Canonical USB/IP-style busid (e.g. `"1-2.3"`).
    pub busid: String,
    /// USB/IP 32-bit `devid = (busnum << 16) | devnum`.
    pub devid: u32,
    /// Linux sysfs device path (`/sys/bus/usb/devices/...`), if on Linux.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sysfs_path: Option<PathBuf>,
    /// macOS IOKit `locationID`, if on macOS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location_id: Option<u32>,
    /// Windows PnP device instance ID, if on Windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_instance_id: Option<String>,
    /// Windows PnP location paths (used for companion port pairing).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows_location_paths: Vec<String>,
    /// Windows driver service name bound to this device (e.g. `"WinUSB"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_driver: Option<String>,
    /// Protocol-level USB summary (VID/PID, strings, speed, interfaces, inferred mode).
    pub summary: UsbDeviceSummary,
}

impl EnumeratedUsbDevice {
    /// Returns the primary [`PortAddress`] of this device.
    pub fn port_address(&self) -> PortAddress {
        PortAddress::new(self.bus_id.clone(), self.port_chain.clone())
    }
}

/// Asynchronous hotplug notification produced by [`TopologyProvider::watch_hotplug`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotplugEvent {
    /// A USB device was connected and enumerated.
    Connected(EnumeratedUsbDevice),
    /// A USB device disconnected; `last_known` carries its previously observed
    /// topology metadata when available so Port-Sticky leases can transition
    /// immediately into `Reenumerating`.
    Disconnected {
        device_id: String,
        last_known: Option<EnumeratedUsbDevice>,
    },
}

/// Virtual USB root-hub speed tier (`vhci_hcd` splits High-Speed and SuperSpeed hubs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubSpeed {
    /// USB 1.x / 2.0 hub (`hs` in Linux `vhci_hcd`).
    HighSpeed,
    /// USB 3.x SuperSpeed / SuperSpeed+ hub (`ss` in Linux `vhci_hcd`).
    SuperSpeed,
}

impl HubSpeed {
    /// Returns the hub speed required for a given [`UsbSpeed`].
    pub const fn for_usb_speed(speed: UsbSpeed) -> Self {
        if speed.is_super_speed() {
            Self::SuperSpeed
        } else {
            Self::HighSpeed
        }
    }
}

/// Attachment status of a virtual root-hub port (`vhci_hcd` / `usbip-win2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VhciPortStatus {
    /// `VDEV_ST_NULL` (4): port is free and ready to accept an attach.
    Available,
    /// `VDEV_ST_NOTASSIGNED` (5): transition state before kernel assignment.
    NotAssigned,
    /// `VDEV_ST_USED` (6): an active remote USB device is attached.
    Used,
    /// `VDEV_ST_ERROR` (7): port encountered a transport or protocol error.
    Error,
    /// Unrecognized status code reported by the kernel/driver.
    Unknown(u32),
}

/// Underlying virtual USB client backend implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VhciBackendKind {
    LinuxVhciHcd,
    WindowsUsbipWin2,
    MacOsMicroVm,
    MacOsFastPath,
}

/// Handle representing an active virtual USB attachment on a client host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedPortHandle {
    /// Assigned virtual root-hub port index (`rhport`).
    pub rhport: u32,
    /// Remote USB/IP busid (e.g. `"1-2.3"`).
    pub busid: String,
    /// USB/IP 32-bit device identifier (`(busnum << 16) | devnum`).
    pub devid: u32,
    /// Negotiated USB link speed.
    pub speed: UsbSpeed,
    /// Platform VHCI backend that owns this handle.
    pub backend: VhciBackendKind,
    /// Local loopback TCP bridge address passed to the VHCI driver.
    pub local_addr: SocketAddr,
}

/// Status snapshot of a single virtual root-hub port reported by [`ClientVhciAdapter::list_attached`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedPortInfo {
    /// Virtual root-hub port number (`rhport`).
    pub rhport: u32,
    /// Hub speed tier (`hs` vs `ss`).
    pub hub_speed: HubSpeed,
    /// Current port state.
    pub status: VhciPortStatus,
    /// Attached device's `devid`, if in use.
    pub devid: Option<u32>,
    /// Local/remote busid associated with the port, if in use.
    pub busid: Option<String>,
    /// Link speed of the attached device, if known.
    pub speed: Option<UsbSpeed>,
}

/// Cross-platform OS USB topology enumerator, companion-port resolver, and hotplug watcher.
pub trait TopologyProvider: Send + Sync {
    /// Enumerates all currently connected physical USB devices.
    fn list_devices(&self) -> Result<Vec<EnumeratedUsbDevice>>;

    /// Resolves a device to its stable [`PhysicalSlotId`], including any paired
    /// USB 2.0 / USB 3.0 companion ports on the same physical receptacle.
    fn resolve_physical_slot(&self, device: &EnumeratedUsbDevice) -> PhysicalSlotId;

    /// Starts an asynchronous hotplug watcher emitting [`HotplugEvent`]s.
    fn watch_hotplug(&self) -> Result<mpsc::Receiver<HotplugEvent>>;
}

/// Client-side virtual USB host controller (VHCI) adapter.
#[async_trait]
pub trait ClientVhciAdapter: Send + Sync {
    /// Attaches a remote USB device exposed on `local_addr` (loopback USB/IP
    /// endpoint) into the OS virtual USB controller.
    async fn attach(
        &self,
        local_addr: SocketAddr,
        busid: &str,
        devid: u32,
        speed: UsbSpeed,
    ) -> Result<AttachedPortHandle>;

    /// Detaches a previously attached virtual USB device.
    async fn detach(&self, handle: &AttachedPortHandle) -> Result<()>;

    /// Lists all virtual root-hub ports and their current attachment status.
    async fn list_attached(&self) -> Result<Vec<AttachedPortInfo>>;
}

/// Optional host-side device capture helper (e.g. Windows `usbipd-win` binding
/// for non-WinUSB vendor-driver devices).
#[async_trait]
pub trait HostCaptureAdapter: Send + Sync {
    /// Human-readable adapter name.
    fn adapter_name(&self) -> &'static str;

    /// Prepares or binds a physical device for USB/IP export.
    async fn prepare_device(&self, busid: &str) -> Result<()>;

    /// Releases a previously bound device back to its original host driver.
    async fn release_device(&self, busid: &str) -> Result<()>;
}

/// Functional role a [`DoctorReport`] diagnostic check applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorRole {
    /// Host A: sharing this computer's local physical USB devices out.
    HostShare,
    /// Client B: attaching and flashing remote USB devices on this computer.
    ClientReceive,
    /// Shared environment prerequisites applying to both roles.
    Common,
}

/// Severity level returned by a [`DoctorCheck`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorStatus {
    Ok,
    Warn,
    Fail,
}

/// Diagnostic result emitted by [`DoctorCheck::check`] and [`run_doctor`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub name: String,
    pub role: DoctorRole,
    pub optional: bool,
    pub status: DoctorStatus,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

/// Individual environment prerequisite check for `tailcable doctor`.
pub trait DoctorCheck: Send + Sync {
    /// Short identifier for this diagnostic check.
    fn name(&self) -> &'static str;

    /// Executes the check and returns a structured [`DoctorReport`].
    fn check(&self) -> DoctorReport;
}

/// Runs all OS-specific prerequisite checks for the current platform.
pub fn run_doctor() -> Vec<DoctorReport> {
    let checks: Vec<Box<dyn DoctorCheck>> = platform_doctor_checks();
    checks.into_iter().map(|c| c.check()).collect()
}

fn platform_doctor_checks() -> Vec<Box<dyn DoctorCheck>> {
    #[cfg(target_os = "linux")]
    {
        linux::doctor_checks()
    }
    #[cfg(target_os = "windows")]
    {
        windows::doctor_checks()
    }
    #[cfg(target_os = "macos")]
    {
        macos::doctor_checks()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        Vec::new()
    }
}

/// Returns the default OS-native [`TopologyProvider`] for the current platform.
pub fn default_topology_provider() -> Box<dyn TopologyProvider> {
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxTopologyProvider::new())
    }
    #[cfg(target_os = "windows")]
    {
        Box::new(windows::WindowsTopologyProvider::new())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacOsTopologyProvider::new())
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        Box::new(nusb_topo::NusbTopologyProvider::new())
    }
}

/// Returns the default OS-native [`ClientVhciAdapter`] for the current platform.
pub fn default_vhci_adapter() -> Result<Box<dyn ClientVhciAdapter>> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::LinuxVhciAdapter::new()))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(windows::WindowsVhciAdapter::discover()?))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(macos_vm::MacOsVmVhciAdapter::with_default_config()))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        Err(SysError::UnsupportedPlatform(
            "no client VHCI adapter available on this OS".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_devid_handles_busnum_decimal_and_hex() {
        assert_eq!(compute_devid("1", Some(2), 5), (2 << 16) | 5);
        assert_eq!(compute_devid("3", None, 7), (3 << 16) | 7);
        assert_eq!(compute_devid("0a", None, 4), (0x0a << 16) | 4);
        assert_ne!(compute_devid("pci-root-a", None, 1), 0);
    }

    #[test]
    fn doctor_role_and_report_json_schema() {
        assert_eq!(
            serde_json::to_string(&DoctorRole::HostShare).unwrap(),
            "\"host_share\""
        );
        assert_eq!(
            serde_json::to_string(&DoctorRole::ClientReceive).unwrap(),
            "\"client_receive\""
        );
        assert_eq!(
            serde_json::to_string(&DoctorRole::Common).unwrap(),
            "\"common\""
        );

        let report = DoctorReport {
            name: "macos.client.microvm_runtime".to_string(),
            role: DoctorRole::ClientReceive,
            optional: true,
            status: DoctorStatus::Warn,
            summary: "No Linux Micro-VM runtime detected".to_string(),
            remediation: Some("brew install vfkit".to_string()),
        };
        let value = serde_json::to_value(&report).unwrap();
        assert_eq!(value["name"], "macos.client.microvm_runtime");
        assert_eq!(value["role"], "client_receive");
        assert_eq!(value["optional"], true);
        assert_eq!(value["status"], "warn");
        assert_eq!(value["remediation"], "brew install vfkit");

        let roundtrip: DoctorReport = serde_json::from_value(value).unwrap();
        assert_eq!(roundtrip, report);
    }

    #[test]
    fn run_doctor_returns_platform_reports() {
        let reports = run_doctor();
        assert!(
            !reports.is_empty(),
            "doctor should report checks on host OS"
        );
        for report in &reports {
            assert!(!report.name.is_empty());
            assert!(!report.summary.is_empty());
        }
        assert!(
            reports.iter().any(|r| r.role == DoctorRole::HostShare),
            "doctor should include at least one HostShare check"
        );
        assert!(
            reports.iter().any(|r| r.role == DoctorRole::ClientReceive),
            "doctor should include at least one ClientReceive check"
        );
    }
}
