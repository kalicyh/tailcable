//! macOS lightweight Linux Micro-VM orchestrator (`vfkit` primary using Apple
//! `Virtualization.framework`, with automatic `orbctl` / `limactl` fallback).
//!
//! Enables full-protocol client-side USB flashing on macOS (`fastboot`, `dfu-util`,
//! Qualcomm EDL, MTK BROM, `openocd`) by booting a ~30 MB Linux guest with
//! `CONFIG_USBIP_VHCI_HCD=y`, mounting the host working directory via `virtio-fs`,
//! and bridging `vhci_hcd` over TCP/vsock to the macOS host's `tailcable` daemon.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::process::Command as AsyncCommand;
use tracing::{debug, info};

use crate::linux_sysfs::parse_vhci_status;
use crate::windows_driver::validate_busid;
use crate::{
    AttachedPortHandle, AttachedPortInfo, ClientVhciAdapter, Result, SysError, UsbSpeed,
    VhciBackendKind,
};

/// Default `virtio-fs` mount tag shared into the guest at `/workspace`.
pub const DEFAULT_VIRTIO_FS_MOUNT_TAG: &str = "tailcable-work";
/// Default `virtio-vsock` port for host<->guest TailCable bridge traffic.
pub const DEFAULT_VSOCK_PORT: u32 = 32400;
/// Default Apple `Virtualization.framework` vmnet NAT host gateway IP seen by guest.
pub const DEFAULT_VFKIT_HOST_GATEWAY: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 64, 1));

/// Supported Linux Micro-VM runtimes on macOS (in preference order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VmRuntime {
    /// Apple native `Virtualization.framework` lightweight runner (`vfkit`).
    Vfkit,
    /// OrbStack Linux VM fallback (`orbctl`).
    OrbStack,
    /// Lima Linux VM fallback (`limactl`).
    Lima,
}

impl VmRuntime {
    /// CLI executable name for this runtime.
    pub const fn binary_name(&self) -> &'static str {
        match self {
            Self::Vfkit => "vfkit",
            Self::OrbStack => "orbctl",
            Self::Lima => "limactl",
        }
    }

    /// Human-readable runtime label.
    pub const fn display_name(&self) -> &'static str {
        match self {
            Self::Vfkit => "vfkit (Apple Virtualization.framework)",
            Self::OrbStack => "OrbStack",
            Self::Lima => "Lima",
        }
    }
}

/// Returns the default directory holding `vfkit` kernel/initramfs artifacts
/// (`$TAILCABLE_VM_DIR` or `~/.local/share/tailcable/vm`).
pub fn default_vm_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("TAILCABLE_VM_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".local/share/tailcable/vm");
    }
    PathBuf::from("/tmp/tailcable-vm")
}

/// Searches `PATH` (and Homebrew default `/opt/homebrew/bin` + `/usr/local/bin`)
/// for an executable.
pub fn find_binary_in_path(name: &str) -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let candidate = Path::new(extra).join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Returns all Micro-VM runtimes installed on this machine, ordered by preference.
pub fn detect_available_runtimes() -> Vec<VmRuntime> {
    [VmRuntime::Vfkit, VmRuntime::OrbStack, VmRuntime::Lima]
        .into_iter()
        .filter(|rt| find_binary_in_path(rt.binary_name()).is_some())
        .collect()
}

/// Configuration for [`MicroVmManager`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmConfig {
    /// Explicit runtime override; `None` auto-detects `vfkit -> orbctl -> limactl`.
    pub runtime: Option<VmRuntime>,
    /// Logical VM instance name (used for `lima`/`orbstack` and PID files).
    pub vm_name: String,
    /// Directory storing VM images, PID files, serial log, and vsock Unix socket.
    pub state_dir: PathBuf,
    /// Path to uncompressed Linux kernel (`vmlinux-arm64` / `vmlinux-x86_64`).
    pub kernel_path: PathBuf,
    /// Path to compressed initramfs (`initramfs-arm64.cpio.gz`).
    pub initramfs_path: PathBuf,
    /// Number of vCPUs allocated to the Micro-VM.
    pub cpus: u8,
    /// Guest RAM in MiB.
    pub memory_mib: u32,
    /// Host working directory mounted via `virtio-fs` into `/workspace`.
    pub work_dir: PathBuf,
    /// `virtio-fs` mount tag.
    pub mount_tag: String,
    /// `virtio-vsock` port for host<->guest bridge.
    pub vsock_port: u32,
    /// Host IP reachable from inside the guest VM (e.g. `192.168.64.1` for `vfkit` NAT).
    pub guest_host_gateway: IpAddr,
    /// Guest SSH endpoint used by `vfkit` for `exec_in_vm` (e.g. `192.168.64.2:22`).
    pub guest_ssh_addr: SocketAddr,
    /// Dedicated ed25519 private key installed into the Micro-VM's `/root/.ssh/authorized_keys`
    /// by `scripts/build-macos-microvm.sh`.
    pub ssh_identity_path: PathBuf,
}

impl Default for VmConfig {
    fn default() -> Self {
        let vm_dir = default_vm_dir();
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "x86_64"
        };
        let work_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/tmp"));
        Self {
            runtime: None,
            vm_name: "tailcable-vm".to_string(),
            kernel_path: vm_dir.join(format!("vmlinux-{arch}")),
            initramfs_path: vm_dir.join(format!("initramfs-{arch}.cpio.gz")),
            ssh_identity_path: vm_dir.join("id_ed25519"),
            state_dir: vm_dir,
            cpus: 2,
            memory_mib: 512,
            work_dir,
            mount_tag: DEFAULT_VIRTIO_FS_MOUNT_TAG.to_string(),
            vsock_port: DEFAULT_VSOCK_PORT,
            guest_host_gateway: DEFAULT_VFKIT_HOST_GATEWAY,
            guest_ssh_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 64, 2)), 22),
        }
    }
}

impl VmConfig {
    /// Path to the PID file tracking a running `vfkit` process.
    pub fn pid_file(&self) -> PathBuf {
        self.state_dir.join(format!("{}.pid", self.vm_name))
    }

    /// Path to the `virtio-vsock` Unix domain socket exposed by `vfkit`.
    pub fn vsock_socket_path(&self) -> PathBuf {
        self.state_dir.join(format!("{}.vsock", self.vm_name))
    }

    /// Path to the guest serial console log file.
    pub fn serial_log_path(&self) -> PathBuf {
        self.state_dir.join(format!("{}-console.log", self.vm_name))
    }
}

/// Live status of the macOS Linux Micro-VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum VmStatus {
    Running {
        runtime: VmRuntime,
        pid: Option<u32>,
        vsock_socket: Option<PathBuf>,
    },
    Stopped {
        runtime: VmRuntime,
    },
    NotInstalled {
        searched: Vec<VmRuntime>,
    },
}

/// Captured result of running a command inside the Micro-VM via [`MicroVmManager::exec_in_vm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmExecOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

// ============================================================================
// Pure Safe Argument Builders (Always Compiled & Unit-Tested)
// ============================================================================

fn ensure_vfkit_safe_value(label: &str, value: &str) -> Result<()> {
    if value.is_empty()
        || value.contains(',')
        || value.contains('\n')
        || value.contains('\r')
        || value.contains('\0')
    {
        return Err(SysError::InvalidArgument(format!(
            "vfkit {label} contains disallowed delimiter/control characters: {value:?}"
        )));
    }
    Ok(())
}

/// Escapes an argument safely for POSIX `/bin/sh` single-quoted execution over SSH.
pub fn posix_shell_escape(arg: &str) -> String {
    if arg.is_empty() {
        return "''".to_string();
    }
    if arg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':' | '=' | '+'))
    {
        return arg.to_string();
    }
    let escaped = arg.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

/// Builds exact `vfkit` command-line arguments configuring Linux boot,
/// `virtio-net`, `virtio-fs` (`work_dir` -> `mount_tag`), `virtio-vsock`,
/// `virtio-rng`, and serial console logging.
pub fn build_vfkit_args(cfg: &VmConfig) -> Result<Vec<String>> {
    if cfg.cpus == 0 {
        return Err(SysError::InvalidArgument(
            "vfkit cpus must be >= 1".to_string(),
        ));
    }
    if cfg.memory_mib < 128 {
        return Err(SysError::InvalidArgument(
            "vfkit memory_mib must be >= 128 MiB".to_string(),
        ));
    }

    let kernel = cfg.kernel_path.to_string_lossy();
    let initrd = cfg.initramfs_path.to_string_lossy();
    let work_dir = cfg.work_dir.to_string_lossy();
    let vsock = cfg.vsock_socket_path();
    let vsock_str = vsock.to_string_lossy();
    let log = cfg.serial_log_path();
    let log_str = log.to_string_lossy();

    ensure_vfkit_safe_value("kernel_path", &kernel)?;
    ensure_vfkit_safe_value("initramfs_path", &initrd)?;
    ensure_vfkit_safe_value("work_dir", &work_dir)?;
    ensure_vfkit_safe_value("mount_tag", &cfg.mount_tag)?;
    ensure_vfkit_safe_value("vsock_socket", &vsock_str)?;
    ensure_vfkit_safe_value("serial_log", &log_str)?;

    let console_dev = if cfg!(target_arch = "aarch64") {
        "hvc0"
    } else {
        "ttyS0"
    };
    let bootloader = format!(
        "linux,kernel={kernel},initrd={initrd},cmdline=console={console_dev} root=/dev/ram0 rdinit=/init quiet"
    );
    let virtio_fs = format!("virtio-fs,sharedDir={work_dir},mountTag={}", cfg.mount_tag);
    let virtio_vsock = format!(
        "virtio-vsock,port={},socketURL={vsock_str},listen",
        cfg.vsock_port
    );
    let virtio_serial = format!("virtio-serial,logFilePath={log_str}");

    Ok(vec![
        "--cpus".to_string(),
        cfg.cpus.to_string(),
        "--memory".to_string(),
        cfg.memory_mib.to_string(),
        "--bootloader".to_string(),
        bootloader,
        "--device".to_string(),
        "virtio-net,nat".to_string(),
        "--device".to_string(),
        virtio_fs,
        "--device".to_string(),
        virtio_vsock,
        "--device".to_string(),
        "virtio-rng".to_string(),
        "--device".to_string(),
        virtio_serial,
    ])
}

/// Builds the host-side program & argv required to execute `command` inside the
/// Micro-VM (mounted at `/workspace` for `vfkit`, or current `work_dir` for
/// `orbctl`/`limactl`).
pub fn build_exec_in_vm_command(
    runtime: VmRuntime,
    cfg: &VmConfig,
    command: &[String],
) -> Result<(String, Vec<String>)> {
    if command.is_empty() {
        return Err(SysError::InvalidArgument(
            "exec_in_vm requires a non-empty command".to_string(),
        ));
    }

    match runtime {
        VmRuntime::Vfkit => {
            let remote_cmd = command
                .iter()
                .map(|arg| posix_shell_escape(arg))
                .collect::<Vec<_>>()
                .join(" ");
            let wrapped = format!("cd /workspace && {remote_cmd}");
            Ok((
                "ssh".to_string(),
                vec![
                    "-i".to_string(),
                    cfg.ssh_identity_path.to_string_lossy().into_owned(),
                    "-o".to_string(),
                    "IdentitiesOnly=yes".to_string(),
                    "-o".to_string(),
                    "BatchMode=yes".to_string(),
                    "-o".to_string(),
                    "StrictHostKeyChecking=no".to_string(),
                    "-o".to_string(),
                    "UserKnownHostsFile=/dev/null".to_string(),
                    "-o".to_string(),
                    "ConnectTimeout=5".to_string(),
                    "-p".to_string(),
                    cfg.guest_ssh_addr.port().to_string(),
                    format!("root@{}", cfg.guest_ssh_addr.ip()),
                    "--".to_string(),
                    wrapped,
                ],
            ))
        }
        VmRuntime::Lima => {
            let mut args = vec![
                "shell".to_string(),
                "--workdir".to_string(),
                cfg.work_dir.to_string_lossy().into_owned(),
                cfg.vm_name.clone(),
                "--".to_string(),
            ];
            args.extend(command.iter().cloned());
            Ok(("limactl".to_string(), args))
        }
        VmRuntime::OrbStack => {
            let mut args = vec![
                "run".to_string(),
                "-m".to_string(),
                cfg.vm_name.clone(),
                "-w".to_string(),
                cfg.work_dir.to_string_lossy().into_owned(),
                "--".to_string(),
            ];
            args.extend(command.iter().cloned());
            Ok(("orbctl".to_string(), args))
        }
    }
}

/// Builds the guest-side command to attach a host USB/IP loopback bridge via
/// `usbip` inside the Linux Micro-VM.
pub fn build_guest_vhci_attach_cmd(
    guest_host_gateway: IpAddr,
    bridge_port: u16,
    busid: &str,
) -> Result<Vec<String>> {
    validate_busid(busid)?;
    if bridge_port == 0 {
        return Err(SysError::InvalidArgument(
            "USB/IP bridge port must be non-zero".to_string(),
        ));
    }
    Ok(vec![
        "usbip".to_string(),
        "--tcp-port".to_string(),
        bridge_port.to_string(),
        "attach".to_string(),
        "-r".to_string(),
        guest_host_gateway.to_string(),
        "-b".to_string(),
        busid.to_string(),
    ])
}

/// Builds the guest-side command to detach `rhport` inside the Linux Micro-VM.
pub fn build_guest_vhci_detach_cmd(rhport: u32) -> Vec<String> {
    vec![
        "usbip".to_string(),
        "detach".to_string(),
        "-p".to_string(),
        rhport.to_string(),
    ]
}

// ============================================================================
// MicroVmManager Lifecycle Orchestrator
// ============================================================================

/// Orchestrates the lifecycle (`vm_status`, `vm_start`, `vm_stop`, `exec_in_vm`)
/// of the macOS Linux Micro-VM.
#[derive(Debug, Clone)]
pub struct MicroVmManager {
    config: VmConfig,
}

impl MicroVmManager {
    /// Creates a manager with the given [`VmConfig`].
    pub fn new(config: VmConfig) -> Self {
        Self { config }
    }

    /// Creates a manager with default settings.
    pub fn with_default_config() -> Self {
        Self::new(VmConfig::default())
    }

    /// Returns the active [`VmConfig`].
    pub fn config(&self) -> &VmConfig {
        &self.config
    }

    /// Resolves which VM runtime to use (`config.runtime` or first auto-detected).
    pub fn resolve_runtime(&self) -> Option<VmRuntime> {
        if let Some(rt) = self.config.runtime {
            if find_binary_in_path(rt.binary_name()).is_some() {
                return Some(rt);
            }
            return None;
        }
        detect_available_runtimes().into_iter().next()
    }

    /// Checks whether the Micro-VM is currently running, stopped, or missing a runtime.
    pub async fn vm_status(&self) -> Result<VmStatus> {
        let Some(runtime) = self.resolve_runtime() else {
            return Ok(VmStatus::NotInstalled {
                searched: vec![VmRuntime::Vfkit, VmRuntime::OrbStack, VmRuntime::Lima],
            });
        };

        match runtime {
            VmRuntime::Vfkit => {
                if let Some(pid) = read_pid_file(&self.config.pid_file()) {
                    if is_process_alive(pid) {
                        return Ok(VmStatus::Running {
                            runtime,
                            pid: Some(pid),
                            vsock_socket: Some(self.config.vsock_socket_path()),
                        });
                    }
                    // Stale PID file from a crashed VM.
                    let _ = fs::remove_file(self.config.pid_file());
                }
                Ok(VmStatus::Stopped { runtime })
            }
            VmRuntime::Lima => {
                let out = AsyncCommand::new("limactl")
                    .args(["list", "--format", "{{.Name}}={{.Status}}"])
                    .output()
                    .await?;
                let stdout = String::from_utf8_lossy(&out.stdout);
                let expected = format!("{}=Running", self.config.vm_name);
                if stdout.lines().any(|l| l.trim() == expected) {
                    Ok(VmStatus::Running {
                        runtime,
                        pid: None,
                        vsock_socket: None,
                    })
                } else {
                    Ok(VmStatus::Stopped { runtime })
                }
            }
            VmRuntime::OrbStack => {
                let out = AsyncCommand::new("orbctl")
                    .args(["list", "-f", "name,state"])
                    .output()
                    .await?;
                let stdout = String::from_utf8_lossy(&out.stdout);
                let running = stdout.lines().any(|l| {
                    let cols: Vec<&str> = l.split_whitespace().collect();
                    cols.first() == Some(&self.config.vm_name.as_str())
                        && cols
                            .get(1)
                            .is_some_and(|s| s.eq_ignore_ascii_case("running"))
                });
                if running {
                    Ok(VmStatus::Running {
                        runtime,
                        pid: None,
                        vsock_socket: None,
                    })
                } else {
                    Ok(VmStatus::Stopped { runtime })
                }
            }
        }
    }

    /// Starts the Micro-VM if it is not already running.
    pub async fn vm_start(&self) -> Result<VmStatus> {
        let status = self.vm_status().await?;
        match status {
            VmStatus::Running { .. } => Ok(status),
            VmStatus::NotInstalled { .. } => Err(SysError::Vm(
                "no Micro-VM runtime installed (install `vfkit` via `brew install vfkit`, or `lima` / `orbstack`)".to_string(),
            )),
            VmStatus::Stopped { runtime } => match runtime {
                VmRuntime::Vfkit => self.start_vfkit().await,
                VmRuntime::Lima => {
                    let out = AsyncCommand::new("limactl")
                        .args(["start", &self.config.vm_name])
                        .output()
                        .await?;
                    if !out.status.success() {
                        return Err(SysError::CommandFailed {
                            program: "limactl".to_string(),
                            status: out.status.code(),
                            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                        });
                    }
                    self.vm_status().await
                }
                VmRuntime::OrbStack => {
                    let out = AsyncCommand::new("orbctl")
                        .args(["start", &self.config.vm_name])
                        .output()
                        .await?;
                    if !out.status.success() {
                        return Err(SysError::CommandFailed {
                            program: "orbctl".to_string(),
                            status: out.status.code(),
                            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                        });
                    }
                    self.vm_status().await
                }
            },
        }
    }

    async fn start_vfkit(&self) -> Result<VmStatus> {
        if !self.config.kernel_path.is_file() || !self.config.initramfs_path.is_file() {
            return Err(SysError::Vm(format!(
                "missing vfkit kernel ({}) or initramfs ({}); run `./scripts/build-macos-microvm.sh` first",
                self.config.kernel_path.display(),
                self.config.initramfs_path.display()
            )));
        }
        fs::create_dir_all(&self.config.state_dir)?;
        let vsock = self.config.vsock_socket_path();
        if vsock.exists() {
            let _ = fs::remove_file(&vsock);
        }

        let vfkit_bin = find_binary_in_path("vfkit")
            .ok_or_else(|| SysError::Vm("vfkit binary not found on PATH".to_string()))?;
        let args = build_vfkit_args(&self.config)?;
        debug!(bin = %vfkit_bin.display(), ?args, "spawning vfkit Micro-VM");

        let mut child = AsyncCommand::new(&vfkit_bin)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;

        let pid = child
            .id()
            .ok_or_else(|| SysError::Vm("vfkit exited immediately upon spawn".to_string()))?;
        fs::write(self.config.pid_file(), pid.to_string())?;

        // Give vfkit a short grace window and check `try_wait()` (rather than
        // `kill(pid, 0)`, which still succeeds for an unreaped zombie child).
        tokio::time::sleep(Duration::from_millis(200)).await;
        if let Some(exit_status) = child.try_wait()? {
            let _ = fs::remove_file(self.config.pid_file());
            return Err(SysError::Vm(format!(
                "vfkit terminated immediately (exit={exit_status}); check console log at {}",
                self.config.serial_log_path().display()
            )));
        }

        info!(pid, vm = %self.config.vm_name, "vfkit Micro-VM started");
        Ok(VmStatus::Running {
            runtime: VmRuntime::Vfkit,
            pid: Some(pid),
            vsock_socket: Some(vsock),
        })
    }

    /// Stops the running Micro-VM gracefully and cleans up state files.
    pub async fn vm_stop(&self) -> Result<()> {
        let status = self.vm_status().await?;
        let VmStatus::Running { runtime, pid, .. } = status else {
            return Ok(());
        };

        match runtime {
            VmRuntime::Vfkit => {
                if let Some(pid) = pid {
                    terminate_process(pid);
                    for _ in 0..25 {
                        if !is_process_alive(pid) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
                let _ = fs::remove_file(self.config.pid_file());
                let _ = fs::remove_file(self.config.vsock_socket_path());
                Ok(())
            }
            VmRuntime::Lima => {
                let out = AsyncCommand::new("limactl")
                    .args(["stop", &self.config.vm_name])
                    .output()
                    .await?;
                if !out.status.success() {
                    return Err(SysError::CommandFailed {
                        program: "limactl".to_string(),
                        status: out.status.code(),
                        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                    });
                }
                Ok(())
            }
            VmRuntime::OrbStack => {
                let out = AsyncCommand::new("orbctl")
                    .args(["stop", &self.config.vm_name])
                    .output()
                    .await?;
                if !out.status.success() {
                    return Err(SysError::CommandFailed {
                        program: "orbctl".to_string(),
                        status: out.status.code(),
                        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                    });
                }
                Ok(())
            }
        }
    }

    /// Executes `command` inside the Micro-VM with the host working directory
    /// mounted via `virtio-fs` (e.g. `fastboot flash boot ./boot.img`).
    pub async fn exec_in_vm(&self, command: &[String]) -> Result<VmExecOutput> {
        let runtime = match self.vm_status().await? {
            VmStatus::Running { runtime, .. } => runtime,
            VmStatus::Stopped { runtime } => {
                return Err(SysError::Vm(format!(
                    "Micro-VM ({}) is stopped; run `tailcable vm up` first",
                    runtime.display_name()
                )));
            }
            VmStatus::NotInstalled { .. } => {
                return Err(SysError::Vm(
                    "no Micro-VM runtime installed (`vfkit`, `orbctl`, or `limactl`)".to_string(),
                ));
            }
        };

        let (program, args) = build_exec_in_vm_command(runtime, &self.config, command)?;
        debug!(%program, ?args, "executing command in Micro-VM");

        let out = AsyncCommand::new(&program).args(&args).output().await?;
        Ok(VmExecOutput {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// [`ClientVhciAdapter`] on macOS that delegates USB/IP `vhci_hcd` attachment
/// into the running Linux Micro-VM managed by [`MicroVmManager`].
#[derive(Debug, Clone)]
pub struct MacOsVmVhciAdapter {
    manager: MicroVmManager,
}

impl MacOsVmVhciAdapter {
    /// Creates an adapter backed by an existing [`MicroVmManager`].
    pub fn new(manager: MicroVmManager) -> Self {
        Self { manager }
    }

    /// Creates an adapter using default [`VmConfig`].
    pub fn with_default_config() -> Self {
        Self::new(MicroVmManager::with_default_config())
    }

    /// Returns a reference to the underlying [`MicroVmManager`].
    pub fn manager(&self) -> &MicroVmManager {
        &self.manager
    }
}

#[async_trait]
impl ClientVhciAdapter for MacOsVmVhciAdapter {
    async fn attach(
        &self,
        local_addr: SocketAddr,
        busid: &str,
        devid: u32,
        speed: UsbSpeed,
    ) -> Result<AttachedPortHandle> {
        let cmd = build_guest_vhci_attach_cmd(
            self.manager.config().guest_host_gateway,
            local_addr.port(),
            busid,
        )?;
        let out = self.manager.exec_in_vm(&cmd).await?;
        if out.exit_code != 0 {
            return Err(SysError::CommandFailed {
                program: "vm:usbip".to_string(),
                status: Some(out.exit_code),
                stderr: out.stderr.trim().to_string(),
            });
        }

        // Inspect guest `/sys/devices/platform/vhci_hcd.0/status` to find assigned rhport.
        let attached = self.list_attached().await?;
        let rhport = attached
            .iter()
            .find(|p| (devid != 0 && p.devid == Some(devid)) || p.busid.as_deref() == Some(busid))
            .map(|p| p.rhport)
            .ok_or_else(|| {
                SysError::Driver(format!(
                    "guest usbip attach succeeded for `{busid}` but assigned rhport was not found in guest vhci_hcd status"
                ))
            })?;

        Ok(AttachedPortHandle {
            rhport,
            busid: busid.to_string(),
            devid,
            speed,
            backend: VhciBackendKind::MacOsMicroVm,
            local_addr,
        })
    }

    async fn detach(&self, handle: &AttachedPortHandle) -> Result<()> {
        let cmd = build_guest_vhci_detach_cmd(handle.rhport);
        let out = self.manager.exec_in_vm(&cmd).await?;
        if out.exit_code != 0 {
            return Err(SysError::CommandFailed {
                program: "vm:usbip".to_string(),
                status: Some(out.exit_code),
                stderr: out.stderr.trim().to_string(),
            });
        }
        Ok(())
    }

    async fn list_attached(&self) -> Result<Vec<AttachedPortInfo>> {
        let cmd = vec![
            "cat".to_string(),
            "/sys/devices/platform/vhci_hcd.0/status".to_string(),
        ];
        let out = self.manager.exec_in_vm(&cmd).await?;
        if out.exit_code != 0 {
            return Err(SysError::CommandFailed {
                program: "vm:vhci_status".to_string(),
                status: Some(out.exit_code),
                stderr: out.stderr.trim().to_string(),
            });
        }
        parse_vhci_status(&out.stdout)
    }
}

fn read_pid_file(path: &Path) -> Option<u32> {
    fs::read_to_string(path).ok()?.trim().parse::<u32>().ok()
}

#[cfg(unix)]
fn is_process_alive(pid: u32) -> bool {
    let Ok(pid_i32) = i32::try_from(pid) else {
        return false;
    };
    if pid_i32 <= 0 {
        return false;
    }
    // SAFETY: kill(pid, 0) checks process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid_i32, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
fn is_process_alive(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn terminate_process(pid: u32) {
    if let Ok(pid_i32) = i32::try_from(pid) {
        if pid_i32 > 0 {
            // SAFETY: send SIGTERM to our managed vfkit child PID.
            unsafe {
                libc::kill(pid_i32, libc::SIGTERM);
            }
        }
    }
}

#[cfg(not(unix))]
fn terminate_process(_pid: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_vfkit_args_formats_devices_and_rejects_comma_injection() {
        let mut cfg = VmConfig {
            state_dir: PathBuf::from("/tmp/tc-vm"),
            kernel_path: PathBuf::from("/tmp/tc-vm/vmlinux-arm64"),
            initramfs_path: PathBuf::from("/tmp/tc-vm/initramfs-arm64.cpio.gz"),
            work_dir: PathBuf::from("/Users/dev/firmware"),
            ..VmConfig::default()
        };

        let args = build_vfkit_args(&cfg).unwrap();
        assert!(args.contains(&"virtio-net,nat".to_string()));
        assert!(args
            .iter()
            .any(|a| a == "virtio-fs,sharedDir=/Users/dev/firmware,mountTag=tailcable-work"));
        let expected_vsock = format!(
            "virtio-vsock,port=32400,socketURL={},listen",
            cfg.vsock_socket_path().display()
        );
        assert!(args.iter().any(|a| a == &expected_vsock));
        assert!(args.iter().any(|a| a.starts_with(
            "linux,kernel=/tmp/tc-vm/vmlinux-arm64,initrd=/tmp/tc-vm/initramfs-arm64.cpio.gz"
        )));

        // Comma inside work_dir would smuggle extra vfkit device options and must be rejected.
        cfg.work_dir = PathBuf::from("/Users/dev/bad,mountTag=evil");
        assert!(build_vfkit_args(&cfg).is_err());
    }

    #[test]
    fn build_exec_in_vm_escapes_ssh_args_safely() {
        let cfg = VmConfig::default();
        let cmd = vec![
            "fastboot".to_string(),
            "flash".to_string(),
            "boot".to_string(),
            "./my boot's; rm -rf /.img".to_string(),
        ];

        let (prog, args) = build_exec_in_vm_command(VmRuntime::Vfkit, &cfg, &cmd).unwrap();
        assert_eq!(prog, "ssh");
        assert_eq!(args[0], "-i");
        assert_eq!(args[1], cfg.ssh_identity_path.to_string_lossy());
        assert!(args.contains(&"IdentitiesOnly=yes".to_string()));
        assert!(args.contains(&"BatchMode=yes".to_string()));
        let last = args.last().unwrap();
        assert!(last.starts_with("cd /workspace && fastboot flash boot "));
        // Semicolon and single quote must be inside single-quoted shell escape.
        assert!(last.contains("'./my boot'\"'\"'s; rm -rf /.img'"));

        let (lima_prog, lima_args) = build_exec_in_vm_command(VmRuntime::Lima, &cfg, &cmd).unwrap();
        assert_eq!(lima_prog, "limactl");
        assert_eq!(lima_args[0], "shell");
        assert!(lima_args.contains(&"--".to_string()));

        let (orb_prog, orb_args) =
            build_exec_in_vm_command(VmRuntime::OrbStack, &cfg, &cmd).unwrap();
        assert_eq!(orb_prog, "orbctl");
        assert_eq!(orb_args[0], "run");
        assert_eq!(orb_args[1], "-m");
        assert!(orb_args.contains(&"--".to_string()));
        let dash_pos = orb_args.iter().position(|a| a == "--").unwrap();
        assert_eq!(&orb_args[dash_pos + 1..], cmd.as_slice());
    }

    #[test]
    fn guest_vhci_attach_and_detach_cmds() {
        let attach =
            build_guest_vhci_attach_cmd(DEFAULT_VFKIT_HOST_GATEWAY, 32400, "1-2.3").unwrap();
        assert_eq!(
            attach,
            vec![
                "usbip",
                "--tcp-port",
                "32400",
                "attach",
                "-r",
                "192.168.64.1",
                "-b",
                "1-2.3"
            ]
        );
        assert!(build_guest_vhci_attach_cmd(DEFAULT_VFKIT_HOST_GATEWAY, 32400, "--evil").is_err());
        assert_eq!(
            build_guest_vhci_detach_cmd(4),
            vec!["usbip", "detach", "-p", "4"]
        );
    }
}
