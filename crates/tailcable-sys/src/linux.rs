//! Native Linux USB topology (with sysfs `/peer` USB2/USB3 companion-port
//! discovery), zero-CLI `vhci_hcd` sysfs attach/detach, and environment doctor.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;
use tracing::{debug, info};

use crate::linux_sysfs::{
    decode_op_rep_import, encode_op_req_import, find_free_rhport, format_vhci_attach,
    format_vhci_detach, read_vhci_status_dir, resolve_companion_ports_in_sysfs,
    validate_op_rep_import_header, OP_REP_IMPORT_BODY_LEN,
};
use crate::nusb_topo::NusbTopologyProvider;
use crate::{
    AttachedPortHandle, AttachedPortInfo, ClientVhciAdapter, DoctorCheck, DoctorReport,
    DoctorStatus, EnumeratedUsbDevice, HotplugEvent, HubSpeed, PhysicalSlotId, Result, SysError,
    TopologyProvider, UsbSpeed, VhciBackendKind,
};

/// Default sysfs root path on Linux.
pub const DEFAULT_SYSFS_ROOT: &str = "/sys";
/// Default `vhci_hcd` sysfs controller path on Linux.
pub const DEFAULT_VHCI_SYSFS_DIR: &str = "/sys/devices/platform/vhci_hcd.0";

/// Linux [`TopologyProvider`] enriching `nusb` devices with USB2/USB3 companion
/// ports discovered via `/sys/bus/usb/devices/.../peer` symlinks.
#[derive(Debug, Clone)]
pub struct LinuxTopologyProvider {
    inner: NusbTopologyProvider,
    sysfs_root: PathBuf,
}

impl Default for LinuxTopologyProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxTopologyProvider {
    /// Creates a `LinuxTopologyProvider` targeting `/sys`.
    pub fn new() -> Self {
        Self::with_sysfs_root(PathBuf::from(DEFAULT_SYSFS_ROOT))
    }

    /// Creates a `LinuxTopologyProvider` targeting a custom sysfs root.
    pub fn with_sysfs_root(sysfs_root: PathBuf) -> Self {
        Self {
            inner: NusbTopologyProvider::new(),
            sysfs_root,
        }
    }
}

impl TopologyProvider for LinuxTopologyProvider {
    fn list_devices(&self) -> Result<Vec<EnumeratedUsbDevice>> {
        self.inner.list_devices()
    }

    fn resolve_physical_slot(&self, device: &EnumeratedUsbDevice) -> PhysicalSlotId {
        let companions =
            resolve_companion_ports_in_sysfs(&self.sysfs_root, &device.bus_id, &device.port_chain);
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

/// Native Linux `vhci_hcd` [`ClientVhciAdapter`].
///
/// Opens a direct `TcpStream` to TailCable's loopback USB/IP bridge, completes
/// the USB/IP `OP_REQ_IMPORT` / `OP_REP_IMPORT` handshake in Rust, and writes
/// `"{rhport} {sockfd} {devid} {speed}"` directly into
/// `/sys/devices/platform/vhci_hcd.0/attach` — requiring zero external `usbip`
/// CLI binaries!
#[derive(Debug, Clone)]
pub struct LinuxVhciAdapter {
    vhci_dir: PathBuf,
    handshake_timeout: Duration,
}

impl Default for LinuxVhciAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxVhciAdapter {
    /// Creates a `LinuxVhciAdapter` targeting `/sys/devices/platform/vhci_hcd.0`.
    pub fn new() -> Self {
        Self::with_vhci_dir(PathBuf::from(DEFAULT_VHCI_SYSFS_DIR))
    }

    /// Creates a `LinuxVhciAdapter` targeting a custom `vhci_hcd` sysfs path.
    pub fn with_vhci_dir(vhci_dir: PathBuf) -> Self {
        Self {
            vhci_dir,
            handshake_timeout: Duration::from_secs(10),
        }
    }

    fn attach_blocking(
        vhci_dir: &Path,
        timeout: Duration,
        local_addr: SocketAddr,
        busid: &str,
        devid: u32,
        speed: UsbSpeed,
    ) -> Result<AttachedPortHandle> {
        // 1. Open loopback TCP connection to the TailCable USB/IP bridge.
        let mut stream = TcpStream::connect_timeout(&local_addr, timeout).map_err(|e| {
            SysError::Driver(format!(
                "failed to connect to local USB/IP bridge {local_addr}: {e}"
            ))
        })?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;

        // 2. Perform USB/IP v1.1.1 OP_REQ_IMPORT -> OP_REP_IMPORT handshake.
        let req = encode_op_req_import(busid)?;
        stream.write_all(&req)?;
        stream.flush()?;

        let mut rep_hdr = [0u8; 8];
        stream.read_exact(&mut rep_hdr)?;
        validate_op_rep_import_header(&rep_hdr)?;

        let mut body = [0u8; OP_REP_IMPORT_BODY_LEN];
        stream.read_exact(&mut body)?;
        let imported = decode_op_rep_import(&rep_hdr, Some(&body))?;

        // Clear timeouts before handing the socket FD to the Linux kernel.
        stream.set_read_timeout(None)?;
        stream.set_write_timeout(None)?;

        let effective_devid = if devid != 0 { devid } else { imported.devid };
        let effective_speed = if speed != UsbSpeed::Unknown {
            speed
        } else {
            imported.speed
        };

        // 3. Select a free rhport matching the negotiated HS vs SS hub right
        // before writing `attach` (minimizes TOCTOU window and guarantees hub match).
        let ports = read_vhci_status_dir(vhci_dir)?;
        let rhport = find_free_rhport(&ports, effective_speed).ok_or(SysError::NoFreeVhciPort {
            hub: HubSpeed::for_usb_speed(effective_speed),
        })?;

        // 4. Pass the live socket FD directly to `/sys/devices/platform/vhci_hcd.0/attach`.
        // The kernel takes its own reference via sockfd_lookup() during the write,
        // so `stream` can be safely dropped immediately after write returns Ok.
        let attach_payload =
            format_vhci_attach(rhport, stream.as_raw_fd(), effective_devid, effective_speed)?;
        let attach_path = vhci_dir.join("attach");
        debug!(
            path = %attach_path.display(),
            rhport,
            devid = effective_devid,
            speed = %effective_speed,
            busid,
            "writing native vhci_hcd attach"
        );
        fs::write(&attach_path, attach_payload.as_bytes()).map_err(|e| {
            SysError::Driver(format!(
                "failed to write `{attach_payload}` to {}: {e}",
                attach_path.display()
            ))
        })?;

        info!(
            rhport,
            busid,
            devid = effective_devid,
            "attached USB/IP device to vhci_hcd"
        );

        Ok(AttachedPortHandle {
            rhport,
            busid: busid.to_string(),
            devid: effective_devid,
            speed: effective_speed,
            backend: VhciBackendKind::LinuxVhciHcd,
            local_addr,
        })
    }
}

#[async_trait]
impl ClientVhciAdapter for LinuxVhciAdapter {
    async fn attach(
        &self,
        local_addr: SocketAddr,
        busid: &str,
        devid: u32,
        speed: UsbSpeed,
    ) -> Result<AttachedPortHandle> {
        let vhci_dir = self.vhci_dir.clone();
        let timeout = self.handshake_timeout;
        let busid = busid.to_string();
        tokio::task::spawn_blocking(move || {
            Self::attach_blocking(&vhci_dir, timeout, local_addr, &busid, devid, speed)
        })
        .await
        .map_err(|e| SysError::Driver(format!("vhci attach task panicked: {e}")))?
    }

    async fn detach(&self, handle: &AttachedPortHandle) -> Result<()> {
        let detach_path = self.vhci_dir.join("detach");
        let payload = format_vhci_detach(handle.rhport);
        tokio::task::spawn_blocking(move || {
            fs::write(&detach_path, payload.as_bytes()).map_err(|e| {
                SysError::Driver(format!(
                    "failed to detach rhport `{payload}` via {}: {e}",
                    detach_path.display()
                ))
            })
        })
        .await
        .map_err(|e| SysError::Driver(format!("vhci detach task panicked: {e}")))?
    }

    async fn list_attached(&self) -> Result<Vec<AttachedPortInfo>> {
        let vhci_dir = self.vhci_dir.clone();
        tokio::task::spawn_blocking(move || read_vhci_status_dir(&vhci_dir))
            .await
            .map_err(|e| SysError::Driver(format!("vhci status task panicked: {e}")))?
    }
}

// ============================================================================
// Linux Doctor Checks
// ============================================================================

struct VhciSysfsDoctorCheck {
    vhci_dir: PathBuf,
}

impl DoctorCheck for VhciSysfsDoctorCheck {
    fn name(&self) -> &'static str {
        "linux.vhci_hcd"
    }

    fn check(&self) -> DoctorReport {
        let status_path = self.vhci_dir.join("status");
        let attach_path = self.vhci_dir.join("attach");
        if !status_path.exists() {
            return DoctorReport {
                name: self.name().to_string(),
                status: DoctorStatus::Fail,
                summary: format!("{} not found (vhci_hcd module not loaded)", status_path.display()),
                remediation: Some(
                    "Load the USB/IP virtual host controller module: `sudo modprobe vhci-hcd` (and add `vhci-hcd` to /etc/modules-load.d/tailcable.conf).".to_string(),
                ),
            };
        }

        let writable = fs::OpenOptions::new()
            .write(true)
            .open(&attach_path)
            .is_ok();
        if writable {
            DoctorReport {
                name: self.name().to_string(),
                status: DoctorStatus::Ok,
                summary: format!("vhci_hcd loaded and {} is writable", attach_path.display()),
                remediation: None,
            }
        } else {
            DoctorReport {
                name: self.name().to_string(),
                status: DoctorStatus::Warn,
                summary: format!("vhci_hcd is loaded, but {} requires elevated privileges", attach_path.display()),
                remediation: Some(
                    "Run `tailcable` daemon with CAP_SYS_ADMIN / root, or grant group write permissions to /sys/devices/platform/vhci_hcd.0/{attach,detach}.".to_string(),
                ),
            }
        }
    }
}

struct DevBusUsbDoctorCheck;

impl DoctorCheck for DevBusUsbDoctorCheck {
    fn name(&self) -> &'static str {
        "linux.dev_bus_usb"
    }

    fn check(&self) -> DoctorReport {
        let root = Path::new("/dev/bus/usb");
        if !root.exists() {
            return DoctorReport {
                name: self.name().to_string(),
                status: DoctorStatus::Fail,
                summary: "/dev/bus/usb does not exist".to_string(),
                remediation: Some("Verify Linux usbfs/devtmpfs is mounted.".to_string()),
            };
        }

        let mut total_nodes = 0usize;
        let mut writable_nodes = 0usize;
        if let Ok(buses) = fs::read_dir(root) {
            for bus_entry in buses.flatten() {
                if let Ok(devs) = fs::read_dir(bus_entry.path()) {
                    for dev_entry in devs.flatten() {
                        total_nodes += 1;
                        if fs::OpenOptions::new()
                            .read(true)
                            .write(true)
                            .open(dev_entry.path())
                            .is_ok()
                        {
                            writable_nodes += 1;
                        }
                    }
                }
            }
        }

        if total_nodes == 0 || writable_nodes > 0 {
            DoctorReport {
                name: self.name().to_string(),
                status: DoctorStatus::Ok,
                summary: format!(
                    "/dev/bus/usb accessible ({writable_nodes}/{total_nodes} device nodes writable)"
                ),
                remediation: None,
            }
        } else {
            DoctorReport {
                name: self.name().to_string(),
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
}

/// Returns all Linux-specific [`DoctorCheck`] instances.
pub fn doctor_checks() -> Vec<Box<dyn DoctorCheck>> {
    vec![
        Box::new(VhciSysfsDoctorCheck {
            vhci_dir: PathBuf::from(DEFAULT_VHCI_SYSFS_DIR),
        }),
        Box::new(DevBusUsbDoctorCheck),
    ]
}
