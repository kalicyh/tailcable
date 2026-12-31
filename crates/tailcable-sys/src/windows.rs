//! Windows platform adapters for TailCable:
//! - [`WindowsTopologyProvider`]: `nusb` enumeration enriched with Windows PnP
//!   location-path companion-port resolution.
//! - [`WindowsVhciAdapter`]: `ClientVhciAdapter` targeting `usbip-win2` UDE
//!   virtual USB driver (`usbip.exe`).
//! - [`WindowsUsbipdHostAdapter`]: `HostCaptureAdapter` orchestrating
//!   `usbipd-win` for non-WinUSB vendor-driver devices (avoiding Zadig).
//! - [`doctor_checks`]: detects `usbip2_ude`, `usbip.exe`, and `usbipd.exe`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;

use async_trait::async_trait;
use tokio::process::Command as AsyncCommand;
use tokio::sync::mpsc;
use tracing::{debug, info};

use crate::nusb_topo::NusbTopologyProvider;
use crate::windows_driver::{
    build_usbip_win2_attach_args, build_usbip_win2_detach_args, build_usbip_win2_port_args,
    build_usbipd_bind_args, build_usbipd_state_args, build_usbipd_unbind_args,
    evaluate_usbip_win2_service_check, evaluate_usbipd_win_check, evaluate_winusb_host_check,
    find_windows_companion_ports, parse_usbip_win2_attach_output, parse_usbip_win2_port_output,
    parse_usbipd_state_json, UsbipdDeviceState, USBIPD_WIN_DEFAULT_PATHS, USBIP_WIN2_DEFAULT_PATHS,
    USBIP_WIN2_INSTALL_GUIDE,
};
use crate::{
    AttachedPortHandle, AttachedPortInfo, ClientVhciAdapter, DoctorCheck, DoctorReport,
    EnumeratedUsbDevice, HostCaptureAdapter, HotplugEvent, PhysicalSlotId, PortAddress, Result,
    SysError, TopologyProvider, UsbSpeed, VhciBackendKind,
};

fn find_executable(binary_name: &str, fallback_paths: &[&str]) -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(binary_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for path in fallback_paths {
        let p = PathBuf::from(path);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Windows [`TopologyProvider`] backed by `nusb` with PnP location-path
/// companion-port resolution.
#[derive(Debug, Default, Clone)]
pub struct WindowsTopologyProvider {
    inner: NusbTopologyProvider,
}

impl WindowsTopologyProvider {
    /// Creates a new `WindowsTopologyProvider`.
    pub fn new() -> Self {
        Self {
            inner: NusbTopologyProvider::new(),
        }
    }
}

impl TopologyProvider for WindowsTopologyProvider {
    fn list_devices(&self) -> Result<Vec<EnumeratedUsbDevice>> {
        self.inner.list_devices()
    }

    fn resolve_physical_slot(&self, device: &EnumeratedUsbDevice) -> PhysicalSlotId {
        let primary = device.port_address();
        let peers: Vec<(PortAddress, Vec<String>)> = self
            .inner
            .list_devices()
            .unwrap_or_default()
            .into_iter()
            .map(|d| (d.port_address(), d.windows_location_paths))
            .collect();

        let companions =
            find_windows_companion_ports(&primary, &device.windows_location_paths, &peers);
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

/// Windows Client B [`ClientVhciAdapter`] targeting the signed `usbip-win2` UDE
/// driver (`usbip2_ude`) via `usbip.exe`.
#[derive(Debug, Clone)]
pub struct WindowsVhciAdapter {
    usbip_exe: PathBuf,
}

impl WindowsVhciAdapter {
    /// Creates an adapter pointing at an explicit `usbip.exe` path.
    pub fn new(usbip_exe: PathBuf) -> Self {
        Self { usbip_exe }
    }

    /// Auto-discovers `usbip.exe` on `PATH` or default `usbip-win2` install paths.
    pub fn discover() -> Result<Self> {
        let exe = find_executable("usbip.exe", USBIP_WIN2_DEFAULT_PATHS).ok_or_else(|| {
            SysError::Driver(format!(
                "usbip.exe (from usbip-win2) not found on PATH or standard install directories. {USBIP_WIN2_INSTALL_GUIDE}"
            ))
        })?;
        Ok(Self { usbip_exe: exe })
    }

    /// Returns the resolved path to `usbip.exe`.
    pub fn executable_path(&self) -> &Path {
        &self.usbip_exe
    }
}

#[async_trait]
impl ClientVhciAdapter for WindowsVhciAdapter {
    async fn attach(
        &self,
        local_addr: SocketAddr,
        busid: &str,
        devid: u32,
        speed: UsbSpeed,
    ) -> Result<AttachedPortHandle> {
        let args = build_usbip_win2_attach_args(local_addr.ip(), local_addr.port(), busid)?;
        debug!(exe = %self.usbip_exe.display(), ?args, "invoking usbip-win2 attach");

        let output = AsyncCommand::new(&self.usbip_exe)
            .args(&args)
            .output()
            .await?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            return Err(SysError::CommandFailed {
                program: self.usbip_exe.display().to_string(),
                status: output.status.code(),
                stderr: format!("{stdout}\n{stderr}").trim().to_string(),
            });
        }

        let rhport = match parse_usbip_win2_attach_output(&stdout, &stderr) {
            Some(p) => p,
            None => {
                // Fall back to querying `usbip.exe port` and matching by busid or devid.
                let listed = self.list_attached().await?;
                listed
                    .iter()
                    .find(|p| {
                        p.busid.as_deref() == Some(busid)
                            || (devid != 0 && p.devid == Some(devid))
                    })
                    .map(|p| p.rhport)
                    .ok_or_else(|| {
                        SysError::Driver(format!(
                            "usbip.exe attach succeeded for `{busid}` but assigned rhport could not be determined"
                        ))
                    })?
            }
        };

        info!(rhport, busid, %local_addr, "attached remote USB device via usbip-win2");

        Ok(AttachedPortHandle {
            rhport,
            busid: busid.to_string(),
            devid,
            speed,
            backend: VhciBackendKind::WindowsUsbipWin2,
            local_addr,
        })
    }

    async fn detach(&self, handle: &AttachedPortHandle) -> Result<()> {
        let args = build_usbip_win2_detach_args(handle.rhport);
        let output = AsyncCommand::new(&self.usbip_exe)
            .args(&args)
            .output()
            .await?;
        if !output.status.success() {
            return Err(SysError::CommandFailed {
                program: self.usbip_exe.display().to_string(),
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(())
    }

    async fn list_attached(&self) -> Result<Vec<AttachedPortInfo>> {
        let args = build_usbip_win2_port_args();
        let output = AsyncCommand::new(&self.usbip_exe)
            .args(&args)
            .output()
            .await?;
        if !output.status.success() {
            return Err(SysError::CommandFailed {
                program: self.usbip_exe.display().to_string(),
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(parse_usbip_win2_port_output(&stdout))
    }
}

/// Windows Host A [`HostCaptureAdapter`] orchestrating `usbipd-win` for devices
/// bound to proprietary/vendor drivers (avoiding manual Zadig WinUSB replacement).
#[derive(Debug, Clone)]
pub struct WindowsUsbipdHostAdapter {
    usbipd_exe: PathBuf,
    force_bind: bool,
}

impl WindowsUsbipdHostAdapter {
    /// Creates an adapter targeting an explicit `usbipd.exe` path.
    pub fn new(usbipd_exe: PathBuf, force_bind: bool) -> Self {
        Self {
            usbipd_exe,
            force_bind,
        }
    }

    /// Auto-discovers `usbipd.exe` on `PATH` or default install location.
    pub fn discover(force_bind: bool) -> Result<Self> {
        let exe = find_executable("usbipd.exe", USBIPD_WIN_DEFAULT_PATHS).ok_or_else(|| {
            SysError::Driver(
                "usbipd.exe not found; install with `winget install --exact dorssel.usbipd-win`"
                    .to_string(),
            )
        })?;
        Ok(Self::new(exe, force_bind))
    }

    /// Queries structured device state via `usbipd state`.
    pub async fn query_state(&self) -> Result<Vec<UsbipdDeviceState>> {
        let output = AsyncCommand::new(&self.usbipd_exe)
            .args(build_usbipd_state_args())
            .output()
            .await?;
        if !output.status.success() {
            return Err(SysError::CommandFailed {
                program: self.usbipd_exe.display().to_string(),
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_usbipd_state_json(&stdout)
    }
}

#[async_trait]
impl HostCaptureAdapter for WindowsUsbipdHostAdapter {
    fn adapter_name(&self) -> &'static str {
        "windows.usbipd-win"
    }

    async fn prepare_device(&self, busid: &str) -> Result<()> {
        let args = build_usbipd_bind_args(busid, self.force_bind)?;
        let output = AsyncCommand::new(&self.usbipd_exe)
            .args(&args)
            .output()
            .await?;
        if !output.status.success() {
            return Err(SysError::CommandFailed {
                program: self.usbipd_exe.display().to_string(),
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(())
    }

    async fn release_device(&self, busid: &str) -> Result<()> {
        let args = build_usbipd_unbind_args(busid)?;
        let output = AsyncCommand::new(&self.usbipd_exe)
            .args(&args)
            .output()
            .await?;
        if !output.status.success() {
            return Err(SysError::CommandFailed {
                program: self.usbipd_exe.display().to_string(),
                status: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(())
    }
}

// ============================================================================
// Windows Doctor Checks
// ============================================================================

struct WindowsWinUsbDoctorCheck;

impl DoctorCheck for WindowsWinUsbDoctorCheck {
    fn name(&self) -> &'static str {
        "windows.host.winusb"
    }

    fn check(&self) -> DoctorReport {
        match NusbTopologyProvider::enumerate_devices() {
            Ok(devs) => evaluate_winusb_host_check(Ok(devs.len())),
            Err(err) => {
                let msg = err.to_string();
                evaluate_winusb_host_check(Err(&msg))
            }
        }
    }
}

struct WindowsUsbipdDoctorCheck;

impl DoctorCheck for WindowsUsbipdDoctorCheck {
    fn name(&self) -> &'static str {
        "windows.host.usbipd_win"
    }

    fn check(&self) -> DoctorReport {
        let Some(exe) = find_executable("usbipd.exe", USBIPD_WIN_DEFAULT_PATHS) else {
            return evaluate_usbipd_win_check(None);
        };
        let version = Command::new(&exe)
            .arg("--version")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_else(|| exe.display().to_string());
        evaluate_usbipd_win_check(Some(&version))
    }
}

struct WindowsUsbipWin2DoctorCheck;

impl DoctorCheck for WindowsUsbipWin2DoctorCheck {
    fn name(&self) -> &'static str {
        "windows.client.usbip_win2"
    }

    fn check(&self) -> DoctorReport {
        let usbip_exe_found = find_executable("usbip.exe", USBIP_WIN2_DEFAULT_PATHS).is_some();
        let sc = Command::new("sc.exe")
            .args(["query", "usbip2_ude"])
            .output();
        match sc {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                evaluate_usbip_win2_service_check(out.status.success(), &stdout, usbip_exe_found)
            }
            Err(_) => evaluate_usbip_win2_service_check(false, "", usbip_exe_found),
        }
    }
}

/// Returns all Windows-specific [`DoctorCheck`] instances.
pub fn doctor_checks() -> Vec<Box<dyn DoctorCheck>> {
    vec![
        Box::new(WindowsWinUsbDoctorCheck),
        Box::new(WindowsUsbipdDoctorCheck),
        Box::new(WindowsUsbipWin2DoctorCheck),
    ]
}
