use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tailcable_net::{
    LanConfig, MeshConfig, TransportMode, DEFAULT_LAN_DISCOVERY_PORT, DEFAULT_LAN_PAIR_PORT,
};
use tailcable_proto::{AccessPolicy, ShareMode, DEFAULT_CONTROL_PORT, DEFAULT_DATA_PORT};

use crate::{DaemonError, Result};

/// Default lease expiry duration if no heartbeat is received (30 seconds).
pub const DEFAULT_LEASE_TIMEOUT_MS: u64 = 30_000;
/// Default client lease heartbeat cadence (5 seconds).
pub const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 5_000;
/// Default re-enumeration fast-switch grace window (30 seconds).
pub const DEFAULT_REENUM_GRACE_MS: u64 = 30_000;
/// Default single-use data stream session token lifetime (15 seconds).
pub const DEFAULT_SESSION_TOKEN_TTL_MS: u64 = 15_000;
/// Default RTT threshold (ms) above which a flashing warning is emitted.
pub const DEFAULT_DERP_WARN_RTT_MS: f32 = 40.0;
/// Default number of pre-warmed outbound data streams maintained per remote host.
pub const DEFAULT_PREWARM_POOL_SIZE: usize = 2;

/// Fallback hostname used when the OS hostname cannot be read or sanitizes to empty.
pub const FALLBACK_HOSTNAME: &str = "tailcable-node";

/// Strips an ASCII suffix from `s` case-insensitively without risking UTF-8 boundary panics.
fn strip_ascii_suffix_ignore_case<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    debug_assert!(suffix.is_ascii());
    if s.len() >= suffix.len() {
        let split = s.len() - suffix.len();
        if s.is_char_boundary(split) && s[split..].eq_ignore_ascii_case(suffix) {
            return Some(&s[..split]);
        }
    }
    None
}

/// Sanitizes a raw OS hostname into a Tailscale/mDNS-friendly DNS label.
///
/// Strips trailing `.` plus a trailing `.local` or `.lan` suffix (case-insensitive),
/// retains only ASCII `[A-Za-z0-9-]`, collapses repeated `-`, trims leading/trailing `-`,
/// and enforces the 63-byte DNS label limit. Returns `None` if nothing valid remains.
pub fn sanitize_hostname(raw: &str) -> Option<String> {
    let mut base = raw.trim().trim_end_matches('.');
    if let Some(stripped) = strip_ascii_suffix_ignore_case(base, ".local") {
        base = stripped;
    } else if let Some(stripped) = strip_ascii_suffix_ignore_case(base, ".lan") {
        base = stripped;
    }

    let mut out = String::with_capacity(base.len().min(63));
    let mut prev_dash = true; // suppresses leading '-'

    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 63 {
            break;
        }
    }

    while out.ends_with('-') {
        out.pop();
    }

    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

#[cfg(unix)]
fn read_os_hostname() -> Option<String> {
    use std::ffi::{c_char, c_int, CStr};

    extern "C" {
        fn gethostname(name: *mut c_char, len: usize) -> c_int;
    }

    // POSIX guarantees HOST_NAME_MAX <= 255; reserve the final byte for NUL.
    let mut buf = [0 as c_char; 256];
    let len = buf.len() - 1;
    // SAFETY: `buf` is a valid writable buffer of `buf.len()` bytes; we write a trailing
    // NUL byte before reading back via `CStr::from_ptr`.
    let rc = unsafe { gethostname(buf.as_mut_ptr(), len) };
    if rc == 0 {
        buf[len] = 0;
        // SAFETY: `buf` is guaranteed NUL-terminated at or before index `len`.
        let raw = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy();
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    if let Ok(env_host) = std::env::var("HOSTNAME") {
        let trimmed = env_host.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    if let Ok(file_host) = fs::read_to_string("/etc/hostname") {
        let trimmed = file_host.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    None
}

#[cfg(windows)]
fn read_os_hostname() -> Option<String> {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(not(any(unix, windows)))]
fn read_os_hostname() -> Option<String> {
    std::env::var("HOSTNAME")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Returns the default TailCable node hostname derived from the machine's OS hostname
/// (e.g., `MacBook-Air-M4` on macOS or `%COMPUTERNAME%` on Windows), sanitized for
/// Tailscale/mDNS compatibility. Falls back to [`FALLBACK_HOSTNAME`] (`"tailcable-node"`)
/// if lookup fails or sanitizes to empty.
pub fn default_hostname() -> String {
    read_os_hostname()
        .as_deref()
        .and_then(sanitize_hostname)
        .unwrap_or_else(|| FALLBACK_HOSTNAME.to_string())
}

/// Returns a stable, absolute, user-writable state directory so both CLI commands
/// and GUI bundles (such as macOS `.app` launched with `cwd = /` or Windows shortcuts
/// under `Program Files`) share one writable state directory and IPC socket path.
///
/// Uses `~/.tailcable` on Unix (short path safely under macOS's 104-byte Unix socket
/// `SUN_LEN` limit) and `%LOCALAPPDATA%\TailCable` (falling back to `%USERPROFILE%\.tailcable`)
/// on Windows.
pub fn default_state_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            if !local_app_data.is_empty() {
                return PathBuf::from(local_app_data).join("TailCable");
            }
        }
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            if !profile.is_empty() {
                return PathBuf::from(profile).join(".tailcable");
            }
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home).join(".tailcable");
            }
        }
    }

    std::env::temp_dir().join("tailcable")
}

const fn default_control_port() -> u16 {
    DEFAULT_CONTROL_PORT
}

const fn default_data_port() -> u16 {
    DEFAULT_DATA_PORT
}

const fn default_lease_timeout_ms() -> u64 {
    DEFAULT_LEASE_TIMEOUT_MS
}

const fn default_heartbeat_interval_ms() -> u64 {
    DEFAULT_HEARTBEAT_INTERVAL_MS
}

const fn default_reenum_grace_ms() -> u64 {
    DEFAULT_REENUM_GRACE_MS
}

const fn default_session_token_ttl_ms() -> u64 {
    DEFAULT_SESSION_TOKEN_TTL_MS
}

const fn default_derp_warn_rtt_ms() -> f32 {
    DEFAULT_DERP_WARN_RTT_MS
}

const fn default_prewarm_pool_size() -> usize {
    DEFAULT_PREWARM_POOL_SIZE
}

const fn default_lan_discovery_port() -> u16 {
    DEFAULT_LAN_DISCOVERY_PORT
}

const fn default_lan_pair_port() -> u16 {
    DEFAULT_LAN_PAIR_PORT
}

/// Persisted USB slot sharing rule stored in `tailcable.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedShareConfig {
    pub slot_id: String,
    pub share_mode: ShareMode,
    #[serde(default)]
    pub policy: AccessPolicy,
}

/// Persistent daemon configuration loaded from / saved to `tailcable.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TailCableConfig {
    #[serde(default = "default_hostname")]
    pub hostname: String,

    #[serde(default = "default_state_dir")]
    pub state_dir: PathBuf,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_url: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_key: Option<String>,

    #[serde(default)]
    pub ephemeral: bool,

    /// Transport mode (`lan`, `tailscale`, or `hybrid`). Defaults to `hybrid`.
    #[serde(default)]
    pub mode: TransportMode,

    #[serde(default = "default_control_port")]
    pub control_port: u16,

    #[serde(default = "default_data_port")]
    pub data_port: u16,

    /// UDP port used for LAN multicast/broadcast auto-discovery (`0` disables discovery).
    #[serde(default = "default_lan_discovery_port")]
    pub lan_discovery_port: u16,

    /// TCP port used for LAN 1-click & 6-digit PIN pairing (`0` selects an ephemeral port).
    #[serde(default = "default_lan_pair_port")]
    pub lan_pair_port: u16,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipc_socket_path: Option<PathBuf>,

    #[serde(default = "default_lease_timeout_ms")]
    pub lease_timeout_ms: u64,

    #[serde(default = "default_heartbeat_interval_ms")]
    pub heartbeat_interval_ms: u64,

    #[serde(default = "default_reenum_grace_ms")]
    pub reenum_grace_ms: u64,

    #[serde(default = "default_session_token_ttl_ms")]
    pub session_token_ttl_ms: u64,

    #[serde(default = "default_derp_warn_rtt_ms")]
    pub derp_warn_rtt_ms: f32,

    #[serde(default = "default_prewarm_pool_size")]
    pub prewarm_pool_size: usize,

    #[serde(default)]
    pub saved_shares: Vec<SavedShareConfig>,
}

impl Default for TailCableConfig {
    fn default() -> Self {
        Self {
            hostname: default_hostname(),
            state_dir: default_state_dir(),
            control_url: None,
            auth_key: None,
            ephemeral: false,
            mode: TransportMode::default(),
            control_port: default_control_port(),
            data_port: default_data_port(),
            lan_discovery_port: default_lan_discovery_port(),
            lan_pair_port: default_lan_pair_port(),
            ipc_socket_path: None,
            lease_timeout_ms: default_lease_timeout_ms(),
            heartbeat_interval_ms: default_heartbeat_interval_ms(),
            reenum_grace_ms: default_reenum_grace_ms(),
            session_token_ttl_ms: default_session_token_ttl_ms(),
            derp_warn_rtt_ms: default_derp_warn_rtt_ms(),
            prewarm_pool_size: default_prewarm_pool_size(),
            saved_shares: Vec::new(),
        }
    }
}

impl TailCableConfig {
    /// Loads and validates a `tailcable.toml` file from `path`.
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self> {
        let raw = fs::read_to_string(path.as_ref())?;
        let cfg: Self = toml::from_str(&raw)?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Loads `tailcable.toml` if present, or returns [`Self::default`] if the file does not exist.
    pub fn load_or_default(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(Self::default());
        }
        Self::load_from_path(path)
    }

    /// Validates and atomically writes this configuration to `path` as TOML.
    pub fn save_to_path(&self, path: impl AsRef<Path>) -> Result<()> {
        self.validate()?;
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let serialized = toml::to_string_pretty(self)?;
        let mut rnd = [0u8; 6];
        getrandom::getrandom(&mut rnd).map_err(|err| {
            DaemonError::Io(std::io::Error::other(format!("csprng error: {err}")))
        })?;
        let mut suffix = String::with_capacity(12);
        for b in rnd {
            use std::fmt::Write as _;
            let _ = write!(&mut suffix, "{b:02x}");
        }
        let tmp_name = format!(
            ".{}.tmp.{}.{suffix}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("tailcable.toml"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);

        let write_result = (|| -> std::io::Result<()> {
            use std::io::Write as _;
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            if self.auth_key.is_some() {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }

        if let Err(err) = replace_file_from_temp(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(())
    }

    /// Validates configuration invariants.
    pub fn validate(&self) -> Result<()> {
        if self.hostname.trim().is_empty() {
            return Err(DaemonError::InvalidConfig(
                "hostname must not be empty".to_string(),
            ));
        }
        if self.control_port == 0 || self.data_port == 0 {
            return Err(DaemonError::InvalidConfig(
                "control_port and data_port must be non-zero".to_string(),
            ));
        }
        if self.control_port == self.data_port {
            return Err(DaemonError::InvalidConfig(
                "control_port and data_port must be distinct".to_string(),
            ));
        }
        if self.lan_pair_port != 0
            && (self.lan_pair_port == self.control_port || self.lan_pair_port == self.data_port)
        {
            return Err(DaemonError::InvalidConfig(
                "lan_pair_port must be distinct from control_port and data_port".to_string(),
            ));
        }
        if self.lease_timeout_ms == 0 || self.heartbeat_interval_ms == 0 {
            return Err(DaemonError::InvalidConfig(
                "lease_timeout_ms and heartbeat_interval_ms must be > 0".to_string(),
            ));
        }
        if self.heartbeat_interval_ms >= self.lease_timeout_ms {
            return Err(DaemonError::InvalidConfig(
                "heartbeat_interval_ms must be strictly less than lease_timeout_ms".to_string(),
            ));
        }
        if self.session_token_ttl_ms == 0 {
            return Err(DaemonError::InvalidConfig(
                "session_token_ttl_ms must be > 0".to_string(),
            ));
        }
        if !self.derp_warn_rtt_ms.is_finite() || self.derp_warn_rtt_ms <= 0.0 {
            return Err(DaemonError::InvalidConfig(
                "derp_warn_rtt_ms must be a positive finite number".to_string(),
            ));
        }
        Ok(())
    }

    /// Converts network settings into a [`MeshConfig`] for `MeshTransport::start`.
    pub fn to_mesh_config(&self) -> MeshConfig {
        MeshConfig {
            hostname: self.hostname.clone(),
            state_dir: self.state_dir.clone(),
            auth_key: self.auth_key.clone(),
            control_url: self.control_url.clone(),
            ephemeral: self.ephemeral,
        }
    }

    /// Converts LAN transport settings into a [`LanConfig`] for `LanTransport::new`.
    pub fn to_lan_config(&self) -> LanConfig {
        LanConfig {
            bind_ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            control_port: self.control_port,
            data_port: self.data_port,
            discovery_port: self.lan_discovery_port,
            pair_port: self.lan_pair_port,
            enable_discovery: self.lan_discovery_port != 0,
        }
    }

    /// Returns the effective Unix domain socket path for local daemon IPC.
    pub fn effective_ipc_path(&self) -> PathBuf {
        self.ipc_socket_path
            .clone()
            .unwrap_or_else(|| self.state_dir.join("tailcable.sock"))
    }
}

/// Replaces `dest_path` with `tmp_path`, handling Windows overwrite edge cases
/// where `std::fs::rename` can fail if the target file already exists or is read-only.
fn replace_file_from_temp(tmp_path: &Path, dest_path: &Path) -> std::io::Result<()> {
    match fs::rename(tmp_path, dest_path) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied
            ) && dest_path.exists() =>
        {
            if let Ok(meta) = fs::metadata(dest_path) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    // Windows-only: clears FILE_ATTRIBUTE_READONLY (does not apply Unix chmod 0666).
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(dest_path, perms);
                }
            }
            fs::remove_file(dest_path)?;
            fs::rename(tmp_path, dest_path)
        }
        Err(err) => Err(err),
    }
}
