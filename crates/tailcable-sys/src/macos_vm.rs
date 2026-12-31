//! macOS lightweight Linux Micro-VM orchestrator (`vfkit` primary using Apple
//! `Virtualization.framework`, with automatic `orbctl` / `limactl` fallback).
//!
//! Enables full-protocol client-side USB flashing on macOS (`fastboot`, `dfu-util`,
//! Qualcomm EDL, MTK BROM, `openocd`) by booting a ~30 MB Linux guest with
//! `CONFIG_USBIP_VHCI_HCD=y`, mounting the host working directory via `virtio-fs`,
//! and bridging `vhci_hcd` over TCP/vsock to the macOS host's `tailcable` daemon.

use std::ffi::OsStr;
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
/// Default read-only `virtio-fs` mount tag exposing ONLY the per-machine SSH public key
/// (`id_ed25519.pub`) to the guest `/init` script at `/run/tailcable-keys`.
pub const DEFAULT_KEYS_MOUNT_TAG: &str = "tailcable-keys";
/// Default `virtio-vsock` port for host<->guest TailCable bridge traffic.
pub const DEFAULT_VSOCK_PORT: u32 = 32400;
/// Default Apple `Virtualization.framework` vmnet NAT host gateway IP seen by guest.
pub const DEFAULT_VFKIT_HOST_GATEWAY: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 64, 1));
/// Maximum time `start_vfkit()` waits for `TAILCABLE_VM_READY` in the guest serial log.
const VFKIT_BOOT_READY_TIMEOUT: Duration = Duration::from_secs(15);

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

/// Returns the architecture-specific kernel and initramfs filenames.
pub const fn vm_image_filenames() -> (&'static str, &'static str) {
    if cfg!(target_arch = "aarch64") {
        ("vmlinux-arm64", "initramfs-arm64.cpio.gz")
    } else {
        ("vmlinux-x86_64", "initramfs-x86_64.cpio.gz")
    }
}

/// Returns the writable runtime directory for Micro-VM state (PID file, vsock
/// socket, serial log, and per-machine SSH keypair): `~/.local/share/tailcable/vm`.
///
/// Always resolves to a user-writable directory (never inside a read-only `.app`
/// bundle) so `vfkit` runtime state and per-machine SSH keys stay safely outside
/// signed application resources.
pub fn default_vm_state_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home).join(".local/share/tailcable/vm");
        }
    }
    PathBuf::from("/tmp/tailcable-vm")
}

/// Returns the default directory holding user-built `vfkit` kernel/initramfs
/// artifacts (`$TAILCABLE_VM_DIR` or `~/.local/share/tailcable/vm`).
pub fn default_vm_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("TAILCABLE_VM_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    default_vm_state_dir()
}

/// Returns true if `dir` contains bundled Micro-VM assets (`vfkit` executable
/// or the architecture's `vmlinux-<arch>` + `initramfs-<arch>.cpio.gz` pair).
pub fn dir_has_vm_assets(dir: &Path) -> bool {
    let (kernel_name, initramfs_name) = vm_image_filenames();
    is_executable_file(&dir.join("vfkit"))
        || (dir.join(kernel_name).is_file() && dir.join(initramfs_name).is_file())
}

/// Builds ordered candidate directories for bundled Micro-VM assets from an
/// optional `TAILCABLE_VM_DIR` override and `current_exe` path.
///
/// Supports both:
/// - `TailCable.app/Contents/Resources/bin/tailcable` -> `../vm` (`Contents/Resources/vm`)
/// - `TailCable.app/Contents/MacOS/tailcable-desktop` -> `../Resources/vm` (`Contents/Resources/vm`)
pub fn bundled_vm_dir_candidates(
    env_vm_dir: Option<&OsStr>,
    current_exe: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_unique = |dir: PathBuf| {
        if !dir.as_os_str().is_empty() && !out.contains(&dir) {
            out.push(dir);
        }
    };

    if let Some(raw) = env_vm_dir {
        if !raw.is_empty() {
            push_unique(PathBuf::from(raw));
        }
    }

    if let Some(exe) = current_exe {
        if let Some(exe_dir) = exe.parent() {
            push_unique(exe_dir.join("vm"));
            if let Some(parent) = exe_dir.parent() {
                // Contents/Resources/bin/tailcable -> Contents/Resources/vm
                push_unique(parent.join("vm"));
                // Contents/MacOS/tailcable-desktop -> Contents/Resources/vm
                push_unique(parent.join("Resources").join("vm"));
                push_unique(parent.join("Resources").join("resources").join("vm"));
                if let Some(grandparent) = parent.parent() {
                    push_unique(grandparent.join("Resources").join("vm"));
                }
            }
        }
    }

    out
}

/// Auto-discovers a bundled Micro-VM asset directory (e.g.
/// `TailCable.app/Contents/Resources/vm/` or `$TAILCABLE_VM_DIR`).
pub fn detect_bundled_vm_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    let env_dir = std::env::var_os("TAILCABLE_VM_DIR");
    bundled_vm_dir_candidates(env_dir.as_deref(), exe.as_deref())
        .into_iter()
        .find(|dir| dir_has_vm_assets(dir))
}

/// Resolves the preferred `(kernel_path, initramfs_path, is_bundled)` for the
/// current architecture, preferring bundled `.app` / `$TAILCABLE_VM_DIR` assets
/// over `~/.local/share/tailcable/vm`.
pub fn resolve_vm_image_paths() -> (PathBuf, PathBuf, bool) {
    let (kernel_name, initramfs_name) = vm_image_filenames();

    if let Some(bundled_dir) = detect_bundled_vm_dir() {
        let k = bundled_dir.join(kernel_name);
        let i = bundled_dir.join(initramfs_name);
        if k.is_file() && i.is_file() {
            return (k, i, true);
        }
    }

    let fallback_dir = default_vm_dir();
    (
        fallback_dir.join(kernel_name),
        fallback_dir.join(initramfs_name),
        false,
    )
}

/// Builds the ordered list of directories searched for macOS Micro-VM binaries
/// and helpers, prioritizing an optional bundled VM asset directory FIRST, then
/// `PATH`, `/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin`, and
/// `$HOME/.orbstack/bin`.
pub fn binary_search_dirs_with_bundled(
    bundled_vm_dir: Option<&Path>,
    path_var: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |dir: PathBuf| {
        if !dir.as_os_str().is_empty() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };

    if let Some(bundled) = bundled_vm_dir {
        push_unique(bundled.to_path_buf());
    }

    if let Some(raw_path) = path_var {
        for dir in std::env::split_paths(raw_path) {
            push_unique(dir);
        }
    }

    for extra in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        push_unique(PathBuf::from(extra));
    }

    if let Some(raw_home) = home {
        if !raw_home.is_empty() {
            push_unique(PathBuf::from(raw_home).join(".orbstack").join("bin"));
        }
    }

    dirs
}

/// Builds the ordered list of directories searched for macOS Micro-VM binaries
/// and helpers (`PATH`, `/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin`, and
/// `$HOME/.orbstack/bin`).
pub fn binary_search_dirs(path_var: Option<&OsStr>, home: Option<&OsStr>) -> Vec<PathBuf> {
    binary_search_dirs_with_bundled(None, path_var, home)
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match fs::metadata(path) {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

/// Searches an explicit ordered list of directories for an executable `name`.
pub fn find_binary_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    if name.trim().is_empty() {
        return None;
    }
    for dir in dirs {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Searches bundled VM assets FIRST, then `PATH`, `/opt/homebrew/bin`,
/// `/usr/local/bin`, `/usr/bin`, and `$HOME/.orbstack/bin` for an executable
/// and returns its resolved path.
pub fn find_binary_in_path(name: &str) -> Option<PathBuf> {
    let bundled = detect_bundled_vm_dir();
    let dirs = binary_search_dirs_with_bundled(
        bundled.as_deref(),
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("HOME").as_deref(),
    );
    find_binary_in_dirs(name, &dirs)
}

/// Resolves a required host binary (`ssh`, `vfkit`, `orbctl`, `limactl`) to a
/// full executable path, returning a descriptive [`SysError::Vm`] if missing.
pub fn resolve_binary_path(name: &str) -> Result<PathBuf> {
    find_binary_in_path(name).ok_or_else(|| {
        SysError::Vm(format!(
            "required binary `{name}` not found in PATH, /opt/homebrew/bin, /usr/local/bin, /usr/bin, or ~/.orbstack/bin"
        ))
    })
}

async fn run_vm_command<I, S>(program: &Path, args: I) -> Result<std::process::Output>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    AsyncCommand::new(program)
        .args(args)
        .output()
        .await
        .map_err(|e| SysError::Vm(format!("failed to execute `{}`: {e}", program.display())))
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
        let state_dir = default_vm_state_dir();
        let (kernel_path, initramfs_path, _) = resolve_vm_image_paths();
        let work_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/tmp"));
        Self {
            runtime: None,
            vm_name: "tailcable-vm".to_string(),
            kernel_path,
            initramfs_path,
            ssh_identity_path: state_dir.join("id_ed25519"),
            state_dir,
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

    /// Path to the directory containing ONLY the per-machine SSH public key
    /// (`id_ed25519.pub`) shared into the guest via `virtio-fs` (`tailcable-keys`).
    pub fn keys_dir(&self) -> PathBuf {
        self.state_dir.join("keys")
    }
}

/// Structured readiness & networking metadata parsed from the guest serial log.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct VmConsoleInfo {
    pub ready: bool,
    pub guest_ip: Option<IpAddr>,
    pub host_gateway: Option<IpAddr>,
}

/// Parses `TAILCABLE_VM_IP=`, `TAILCABLE_VM_GATEWAY=`, and `TAILCABLE_VM_READY`
/// markers emitted by the guest `/init` script on `/dev/hvc0` (handling CRLF).
pub fn parse_vm_console_info(console_log: &str) -> VmConsoleInfo {
    let mut info = VmConsoleInfo::default();
    for raw_line in console_log.lines() {
        let line = raw_line.trim();
        if line == "TAILCABLE_VM_READY" {
            info.ready = true;
        } else if let Some(ip_str) = line.strip_prefix("TAILCABLE_VM_IP=") {
            if let Ok(ip) = ip_str.trim().parse::<IpAddr>() {
                info.guest_ip = Some(ip);
            }
        } else if let Some(gw_str) = line.strip_prefix("TAILCABLE_VM_GATEWAY=") {
            if let Ok(ip) = gw_str.trim().parse::<IpAddr>() {
                info.host_gateway = Some(ip);
            }
        }
    }
    info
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
    let keys_dir = cfg.keys_dir();
    let keys_dir_str = keys_dir.to_string_lossy();
    let work_dir = cfg.work_dir.to_string_lossy();
    let vsock = cfg.vsock_socket_path();
    let vsock_str = vsock.to_string_lossy();
    let log = cfg.serial_log_path();
    let log_str = log.to_string_lossy();

    ensure_vfkit_safe_value("kernel_path", &kernel)?;
    ensure_vfkit_safe_value("initramfs_path", &initrd)?;
    ensure_vfkit_safe_value("keys_dir", &keys_dir_str)?;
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
    let virtio_fs_keys =
        format!("virtio-fs,sharedDir={keys_dir_str},mountTag={DEFAULT_KEYS_MOUNT_TAG}");
    let virtio_fs_work = format!("virtio-fs,sharedDir={work_dir},mountTag={}", cfg.mount_tag);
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
        virtio_fs_keys,
        "--device".to_string(),
        virtio_fs_work,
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
///
/// Resolves the host binary (`ssh`, `limactl`, `orbctl`) via
/// [`find_binary_in_path`] when present so macOS `.app` launches with a
/// stripped `PATH` invoke the full absolute path.
pub fn build_exec_in_vm_command(
    runtime: VmRuntime,
    cfg: &VmConfig,
    command: &[String],
) -> Result<(PathBuf, Vec<String>)> {
    if command.is_empty() {
        return Err(SysError::InvalidArgument(
            "exec_in_vm requires a non-empty command".to_string(),
        ));
    }

    let resolve_or_name =
        |bin: &str| find_binary_in_path(bin).unwrap_or_else(|| PathBuf::from(bin));

    match runtime {
        VmRuntime::Vfkit => {
            let remote_cmd = command
                .iter()
                .map(|arg| posix_shell_escape(arg))
                .collect::<Vec<_>>()
                .join(" ");
            let wrapped = format!("cd /workspace && {remote_cmd}");
            Ok((
                resolve_or_name("ssh"),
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
                    "LogLevel=ERROR".to_string(),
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
            Ok((resolve_or_name("limactl"), args))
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
            Ok((resolve_or_name("orbctl"), args))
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

    /// Resolves the full executable path for `runtime` (`vfkit`, `orbctl`, or
    /// `limactl`), returning a clear [`SysError::Vm`] if missing.
    pub fn resolve_runtime_binary(&self, runtime: VmRuntime) -> Result<PathBuf> {
        find_binary_in_path(runtime.binary_name()).ok_or_else(|| {
            SysError::Vm(format!(
                "{} binary `{}` not found in PATH, /opt/homebrew/bin, /usr/local/bin, /usr/bin, or ~/.orbstack/bin",
                runtime.display_name(),
                runtime.binary_name()
            ))
        })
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
                let limactl_bin = self.resolve_runtime_binary(VmRuntime::Lima)?;
                let out =
                    run_vm_command(&limactl_bin, ["list", "--format", "{{.Name}}={{.Status}}"])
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
                let orbctl_bin = self.resolve_runtime_binary(VmRuntime::OrbStack)?;
                let out = run_vm_command(&orbctl_bin, ["list", "-f", "name,state"]).await?;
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
                    let limactl_bin = self.resolve_runtime_binary(VmRuntime::Lima)?;
                    let out =
                        run_vm_command(&limactl_bin, ["start", self.config.vm_name.as_str()])
                            .await?;
                    if !out.status.success() {
                        return Err(SysError::CommandFailed {
                            program: limactl_bin.display().to_string(),
                            status: out.status.code(),
                            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                        });
                    }
                    self.vm_status().await
                }
                VmRuntime::OrbStack => {
                    let orbctl_bin = self.resolve_runtime_binary(VmRuntime::OrbStack)?;
                    let out =
                        run_vm_command(&orbctl_bin, ["start", self.config.vm_name.as_str()]).await?;
                    if !out.status.success() {
                        return Err(SysError::CommandFailed {
                            program: orbctl_bin.display().to_string(),
                            status: out.status.code(),
                            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                        });
                    }
                    self.vm_status().await
                }
            },
        }
    }

    /// Ensures a per-machine ed25519 SSH keypair exists in `state_dir` and
    /// copies ONLY the public key (`id_ed25519.pub`) into `keys_dir` so it can
    /// be exposed read-only to the guest via `virtio-fs` (`tailcable-keys`).
    async fn ensure_vm_ssh_keypair(&self) -> Result<()> {
        fs::create_dir_all(&self.config.state_dir)?;
        let keys_dir = self.config.keys_dir();
        fs::create_dir_all(&keys_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&keys_dir, fs::Permissions::from_mode(0o700));
        }

        let priv_key = &self.config.ssh_identity_path;
        let pub_key = PathBuf::from(format!("{}.pub", priv_key.display()));

        if !priv_key.is_file() || !pub_key.is_file() {
            if let Some(parent) = priv_key.parent() {
                fs::create_dir_all(parent)?;
            }
            let _ = fs::remove_file(priv_key);
            let _ = fs::remove_file(&pub_key);

            let keygen_bin = resolve_binary_path("ssh-keygen")?;
            let priv_str = priv_key.to_string_lossy().into_owned();
            let out = run_vm_command(
                &keygen_bin,
                [
                    "-q",
                    "-t",
                    "ed25519",
                    "-N",
                    "",
                    "-C",
                    "tailcable-microvm",
                    "-f",
                    &priv_str,
                ],
            )
            .await?;
            if !out.status.success() {
                return Err(SysError::CommandFailed {
                    program: keygen_bin.display().to_string(),
                    status: out.status.code(),
                    stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                });
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(priv_key, fs::Permissions::from_mode(0o600));
            }
        }

        let shared_pub = keys_dir.join("id_ed25519.pub");
        fs::copy(&pub_key, &shared_pub)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&shared_pub, fs::Permissions::from_mode(0o644));
        }
        Ok(())
    }

    /// Reads dynamic guest IP / host gateway / readiness metadata from the
    /// `vfkit` serial console log if present.
    pub fn read_console_info(&self) -> VmConsoleInfo {
        fs::read_to_string(self.config.serial_log_path())
            .map(|raw| parse_vm_console_info(&raw))
            .unwrap_or_default()
    }

    async fn start_vfkit(&self) -> Result<VmStatus> {
        if !self.config.kernel_path.is_file() || !self.config.initramfs_path.is_file() {
            return Err(SysError::Vm(format!(
                "missing vfkit kernel ({}) or initramfs ({}); run `scripts/fetch-macos-vm-bundle.sh` or use the bundled TailCable.app",
                self.config.kernel_path.display(),
                self.config.initramfs_path.display()
            )));
        }
        self.ensure_vm_ssh_keypair().await?;

        let vsock = self.config.vsock_socket_path();
        if vsock.exists() {
            let _ = fs::remove_file(&vsock);
        }
        let console_log = self.config.serial_log_path();
        if console_log.exists() {
            let _ = fs::remove_file(&console_log);
        }

        let vfkit_bin = self.resolve_runtime_binary(VmRuntime::Vfkit)?;
        let args = build_vfkit_args(&self.config)?;
        debug!(bin = %vfkit_bin.display(), ?args, "spawning vfkit Micro-VM");

        let mut child = AsyncCommand::new(&vfkit_bin)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                SysError::Vm(format!("failed to execute `{}`: {e}", vfkit_bin.display()))
            })?;

        let pid = child
            .id()
            .ok_or_else(|| SysError::Vm("vfkit exited immediately upon spawn".to_string()))?;
        fs::write(self.config.pid_file(), pid.to_string())?;

        // Wait for guest `/init` to emit `TAILCABLE_VM_READY` on serial console
        // while polling `child.try_wait()` to catch immediate crashes/entitlement errors.
        let deadline = tokio::time::Instant::now() + VFKIT_BOOT_READY_TIMEOUT;
        while tokio::time::Instant::now() < deadline {
            if let Some(exit_status) = child.try_wait().map_err(|e| {
                SysError::Vm(format!(
                    "failed to check `{}` process status: {e}",
                    vfkit_bin.display()
                ))
            })? {
                let _ = fs::remove_file(self.config.pid_file());
                return Err(SysError::Vm(format!(
                    "vfkit terminated immediately (exit={exit_status}); check console log at {}",
                    console_log.display()
                )));
            }
            if self.read_console_info().ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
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
                    for _ in 0..15 {
                        if !is_process_alive(pid) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    if is_process_alive(pid) {
                        debug!(pid, "vfkit ignored SIGTERM; escalating to SIGKILL");
                        force_kill_process(pid);
                        for _ in 0..10 {
                            if !is_process_alive(pid) {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(100)).await;
                        }
                    }
                }
                let _ = fs::remove_file(self.config.pid_file());
                let _ = fs::remove_file(self.config.vsock_socket_path());
                Ok(())
            }
            VmRuntime::Lima => {
                let limactl_bin = self.resolve_runtime_binary(VmRuntime::Lima)?;
                let out =
                    run_vm_command(&limactl_bin, ["stop", self.config.vm_name.as_str()]).await?;
                if !out.status.success() {
                    return Err(SysError::CommandFailed {
                        program: limactl_bin.display().to_string(),
                        status: out.status.code(),
                        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
                    });
                }
                Ok(())
            }
            VmRuntime::OrbStack => {
                let orbctl_bin = self.resolve_runtime_binary(VmRuntime::OrbStack)?;
                let out =
                    run_vm_command(&orbctl_bin, ["stop", self.config.vm_name.as_str()]).await?;
                if !out.status.success() {
                    return Err(SysError::CommandFailed {
                        program: orbctl_bin.display().to_string(),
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

        let mut effective_cfg = self.config.clone();
        if runtime == VmRuntime::Vfkit {
            let console_info = self.read_console_info();
            if let Some(guest_ip) = console_info.guest_ip {
                effective_cfg.guest_ssh_addr =
                    SocketAddr::new(guest_ip, effective_cfg.guest_ssh_addr.port());
            }
        }

        let (_, args) = build_exec_in_vm_command(runtime, &effective_cfg, command)?;
        let program = match runtime {
            VmRuntime::Vfkit => resolve_binary_path("ssh")?,
            VmRuntime::Lima | VmRuntime::OrbStack => self.resolve_runtime_binary(runtime)?,
        };
        debug!(program = %program.display(), ?args, "executing command in Micro-VM");

        let out = run_vm_command(&program, &args).await?;
        Ok(VmExecOutput {
            exit_code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// Combines non-empty `stdout` and `stderr` lines from a failed guest command
/// so diagnostic messages printed to either stream (e.g. `usbip` errors) are
/// preserved verbatim in [`SysError::CommandFailed`].
pub fn combine_exec_output(stdout: &str, stderr: &str) -> String {
    let out = stdout.trim();
    let err = stderr.trim();
    match (out.is_empty(), err.is_empty()) {
        (true, true) => String::new(),
        (false, true) => out.to_string(),
        (true, false) => err.to_string(),
        (false, false) => format!("{err}\n{out}"),
    }
}

/// Identifies the newly assigned `rhport` after `usbip attach` succeeds in the
/// guest Micro-VM.
///
/// Linux `vhci_hcd` initially places a freshly attached port in
/// `VDEV_ST_NOTASSIGNED` (`sta=005`, `dev=00000000`, `local_busid=0-0`) until
/// `usbcore` completes enumeration, and once `Used` (`sta=006`), `local_busid`
/// reflects the guest virtual busid (e.g. `1-1`) rather than the remote host's
/// `busid`. Matching by `devid`/`busid` first and falling back to the
/// `before -> after` port transition (`Available -> Used | NotAssigned`)
/// reliably resolves `rhport` in all states.
pub fn resolve_newly_attached_rhport(
    before: &[AttachedPortInfo],
    after: &[AttachedPortInfo],
    busid: &str,
    devid: u32,
) -> Option<u32> {
    if let Some(port) = after
        .iter()
        .find(|p| (devid != 0 && p.devid == Some(devid)) || p.busid.as_deref() == Some(busid))
    {
        return Some(port.rhport);
    }

    if !before.is_empty() {
        for post in after {
            if matches!(
                post.status,
                crate::VhciPortStatus::Used | crate::VhciPortStatus::NotAssigned
            ) {
                let was_available = before
                    .iter()
                    .find(|pre| pre.rhport == post.rhport)
                    .is_some_and(|pre| pre.status == crate::VhciPortStatus::Available);
                if was_available {
                    return Some(post.rhport);
                }
            }
        }
    }

    // Fallback when `before` snapshot was unavailable: match a single freshly
    // transitioning `NotAssigned` port.
    let mut not_assigned = after
        .iter()
        .filter(|p| p.status == crate::VhciPortStatus::NotAssigned);
    let first = not_assigned.next()?;
    if not_assigned.next().is_none() {
        Some(first.rhport)
    } else {
        None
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
        // Seamless zero-CLI UX: if the bundled/local `vfkit` Micro-VM is stopped
        // and its kernel + initramfs assets are available, boot it automatically.
        if let VmStatus::Stopped {
            runtime: VmRuntime::Vfkit,
        } = self.manager.vm_status().await?
        {
            let cfg = self.manager.config();
            if cfg.kernel_path.is_file() && cfg.initramfs_path.is_file() {
                info!("auto-starting bundled vfkit Micro-VM before USB/IP attach");
                self.manager.vm_start().await?;
            }
        }

        let before_attached = self.list_attached().await.unwrap_or_default();

        let gateway = self
            .manager
            .read_console_info()
            .host_gateway
            .unwrap_or(self.manager.config().guest_host_gateway);
        let cmd = build_guest_vhci_attach_cmd(gateway, local_addr.port(), busid)?;
        let out = self.manager.exec_in_vm(&cmd).await?;
        if out.exit_code != 0 {
            return Err(SysError::CommandFailed {
                program: "vm:usbip".to_string(),
                status: Some(out.exit_code),
                stderr: combine_exec_output(&out.stdout, &out.stderr),
            });
        }

        // Inspect guest `/sys/devices/platform/vhci_hcd.0/status` to find assigned rhport,
        // retrying briefly while vhci_hcd transitions from Available -> NotAssigned/Used.
        let mut rhport = None;
        for attempt in 0..6 {
            let attached = self.list_attached().await?;
            if let Some(found) =
                resolve_newly_attached_rhport(&before_attached, &attached, busid, devid)
            {
                rhport = Some(found);
                break;
            }
            if attempt < 5 {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        let rhport = rhport.ok_or_else(|| {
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
                stderr: combine_exec_output(&out.stdout, &out.stderr),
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
                stderr: combine_exec_output(&out.stdout, &out.stderr),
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

#[cfg(unix)]
fn force_kill_process(pid: u32) {
    if let Ok(pid_i32) = i32::try_from(pid) {
        if pid_i32 > 0 {
            // SAFETY: send SIGKILL to our managed vfkit child PID if it ignored SIGTERM.
            unsafe {
                libc::kill(pid_i32, libc::SIGKILL);
            }
        }
    }
}

#[cfg(not(unix))]
fn force_kill_process(_pid: u32) {}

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
        let expected_keys_fs = format!(
            "virtio-fs,sharedDir={},mountTag={DEFAULT_KEYS_MOUNT_TAG}",
            cfg.keys_dir().display()
        );
        assert!(args.iter().any(|a| a == &expected_keys_fs));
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
    fn bundled_vm_dir_candidates_and_priority() {
        let cli_exe = Path::new("/Applications/TailCable.app/Contents/Resources/bin/tailcable");
        let cli_cands = bundled_vm_dir_candidates(None, Some(cli_exe));
        assert!(cli_cands.contains(&PathBuf::from(
            "/Applications/TailCable.app/Contents/Resources/vm"
        )));

        let app_exe = Path::new("/Applications/TailCable.app/Contents/MacOS/tailcable-desktop");
        let app_cands = bundled_vm_dir_candidates(None, Some(app_exe));
        assert!(app_cands.contains(&PathBuf::from(
            "/Applications/TailCable.app/Contents/Resources/vm"
        )));

        let env_cands = bundled_vm_dir_candidates(Some(OsStr::new("/custom/vm")), Some(cli_exe));
        assert_eq!(env_cands[0], PathBuf::from("/custom/vm"));

        // Verify bundled dir is searched BEFORE PATH / Homebrew / OrbStack.
        let tmp = tempfile::tempdir().unwrap();
        let bundled = tmp.path().join("bundled");
        let path_dir = tmp.path().join("path");
        fs::create_dir_all(&bundled).unwrap();
        fs::create_dir_all(&path_dir).unwrap();
        let bundled_vfkit = bundled.join("vfkit");
        let path_vfkit = path_dir.join("vfkit");
        fs::write(&bundled_vfkit, "#!/bin/sh\nexit 0\n").unwrap();
        fs::write(&path_vfkit, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bundled_vfkit, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&path_vfkit, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let dirs = binary_search_dirs_with_bundled(
            Some(&bundled),
            Some(path_dir.as_os_str()),
            Some(tmp.path().as_os_str()),
        );
        assert_eq!(find_binary_in_dirs("vfkit", &dirs), Some(bundled_vfkit));
    }

    #[test]
    fn parse_vm_console_info_handles_crlf_and_ready_marker() {
        let log = "[init] TailCable ARM64 Micro-VM booting\r\n\
                   TAILCABLE_VM_IP=192.168.64.3\r\n\
                   TAILCABLE_VM_GATEWAY=192.168.64.1\r\n\
                   TAILCABLE_VM_READY\r\n";
        let info = parse_vm_console_info(log);
        assert!(info.ready);
        assert_eq!(info.guest_ip, Some("192.168.64.3".parse().unwrap()));
        assert_eq!(info.host_gateway, Some("192.168.64.1".parse().unwrap()));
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
        assert_eq!(prog.file_name().and_then(|n| n.to_str()), Some("ssh"));
        #[cfg(target_os = "macos")]
        assert!(
            prog.is_absolute(),
            "ssh should resolve to an absolute path on macOS, got {}",
            prog.display()
        );
        assert_eq!(args[0], "-i");
        assert_eq!(args[1], cfg.ssh_identity_path.to_string_lossy());
        assert!(args.contains(&"IdentitiesOnly=yes".to_string()));
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.contains(&"LogLevel=ERROR".to_string()));
        let last = args.last().unwrap();
        assert!(last.starts_with("cd /workspace && fastboot flash boot "));
        // Semicolon and single quote must be inside single-quoted shell escape.
        assert!(last.contains("'./my boot'\"'\"'s; rm -rf /.img'"));

        let (lima_prog, lima_args) = build_exec_in_vm_command(VmRuntime::Lima, &cfg, &cmd).unwrap();
        assert_eq!(
            lima_prog.file_name().and_then(|n| n.to_str()),
            Some("limactl")
        );
        assert_eq!(lima_args[0], "shell");
        assert!(lima_args.contains(&"--".to_string()));

        let (orb_prog, orb_args) =
            build_exec_in_vm_command(VmRuntime::OrbStack, &cfg, &cmd).unwrap();
        assert_eq!(
            orb_prog.file_name().and_then(|n| n.to_str()),
            Some("orbctl")
        );
        assert_eq!(orb_args[0], "run");
        assert_eq!(orb_args[1], "-m");
        assert!(orb_args.contains(&"--".to_string()));
        let dash_pos = orb_args.iter().position(|a| a == "--").unwrap();
        assert_eq!(&orb_args[dash_pos + 1..], cmd.as_slice());
    }

    #[test]
    fn binary_search_dirs_includes_homebrew_usr_bin_and_orbstack_home() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path();
        let orb_bin_dir = fake_home.join(".orbstack").join("bin");
        fs::create_dir_all(&orb_bin_dir).unwrap();
        let fake_orbctl = orb_bin_dir.join("orbctl");
        fs::write(&fake_orbctl, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&fake_orbctl, fs::Permissions::from_mode(0o755)).unwrap();
        }

        // Simulate macOS Finder stripped PATH (`/usr/bin:/bin`).
        let dirs = binary_search_dirs(
            Some(OsStr::new("/usr/bin:/bin")),
            Some(fake_home.as_os_str()),
        );
        assert!(dirs.contains(&PathBuf::from("/opt/homebrew/bin")));
        assert!(dirs.contains(&PathBuf::from("/usr/local/bin")));
        assert!(dirs.contains(&PathBuf::from("/usr/bin")));
        assert!(dirs.contains(&orb_bin_dir));

        // Verify pure directory lookup resolves orbctl from $HOME/.orbstack/bin
        // even when PATH has no Homebrew or OrbStack entries.
        let found =
            find_binary_in_dirs("orbctl", &[PathBuf::from("/nonexistent-dir"), orb_bin_dir]);
        assert_eq!(found, Some(fake_orbctl));
        assert_eq!(find_binary_in_dirs("", &dirs), None);
    }

    #[tokio::test]
    async fn resolve_runtime_binary_and_command_error_wrapping() {
        // Missing host binary returns SysError::Vm with clear diagnostic (never bare IO os error 2).
        let missing_err = resolve_binary_path("tailcable-definitely-nonexistent-bin").unwrap_err();
        match missing_err {
            SysError::Vm(msg) => {
                assert!(msg.contains("tailcable-definitely-nonexistent-bin"));
                assert!(msg.contains(".orbstack/bin"));
            }
            other => panic!("expected SysError::Vm, got {other:?}"),
        }

        // Spawning an absolute nonexistent binary via run_vm_command maps io::Error -> SysError::Vm.
        let bogus = PathBuf::from("/nonexistent-tailcable-dir/orbctl");
        let exec_err = run_vm_command(&bogus, ["list"]).await.unwrap_err();
        match exec_err {
            SysError::Vm(msg) => {
                assert!(msg.contains("failed to execute"));
                assert!(msg.contains("orbctl"));
            }
            other => panic!("expected SysError::Vm, got {other:?}"),
        }

        // MicroVmManager::resolve_runtime_binary returns either an absolute path (if installed)
        // or a descriptive SysError::Vm (never panics or returns raw IO error).
        let mgr = MicroVmManager::with_default_config();
        for rt in [VmRuntime::Vfkit, VmRuntime::OrbStack, VmRuntime::Lima] {
            match mgr.resolve_runtime_binary(rt) {
                Ok(path) => {
                    assert_eq!(
                        path.file_name().and_then(|n| n.to_str()),
                        Some(rt.binary_name())
                    );
                }
                Err(SysError::Vm(msg)) => {
                    assert!(msg.contains(rt.binary_name()));
                }
                Err(other) => panic!("expected SysError::Vm for {rt:?}, got {other:?}"),
            }
        }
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

    #[test]
    fn combine_exec_output_and_newly_attached_rhport_resolution() {
        assert_eq!(combine_exec_output("", ""), "");
        assert_eq!(
            combine_exec_output("usbip stdout err\n", ""),
            "usbip stdout err"
        );
        assert_eq!(
            combine_exec_output("", "usbip stderr err\n"),
            "usbip stderr err"
        );
        assert_eq!(
            combine_exec_output("stdout line\n", "stderr line\n"),
            "stderr line\nstdout line"
        );

        let before = parse_vhci_status(
            "hub port sta spd dev      sockfd local_busid\n\
             hs  0000 004 000 00000000 000000 0-0\n\
             hs  0001 004 000 00000000 000000 0-0\n",
        )
        .unwrap();
        // Immediately after `usbip attach`, vhci_hcd puts port 0 in VDEV_ST_NOTASSIGNED (005)
        // with dev=00000000 and local_busid=0-0 while usbcore enumerates.
        let after_not_assigned = parse_vhci_status(
            "hub port sta spd dev      sockfd local_busid\n\
             hs  0000 005 000 00000000 000000 0-0\n\
             hs  0001 004 000 00000000 000000 0-0\n",
        )
        .unwrap();
        assert_eq!(
            resolve_newly_attached_rhport(&before, &after_not_assigned, "01-2", 0x0001_0002),
            Some(0)
        );
        // Once enumeration finishes, guest local_busid is `1-1` (not remote `01-2`) and devid matches.
        let after_used = parse_vhci_status(
            "hub port sta spd dev      sockfd local_busid\n\
             hs  0000 006 003 00010002 000000 1-1\n\
             hs  0001 004 000 00000000 000000 0-0\n",
        )
        .unwrap();
        assert_eq!(
            resolve_newly_attached_rhport(&before, &after_used, "01-2", 0x0001_0002),
            Some(0)
        );
    }
}
