//! Pure-Rust bridge invoking the local/bundled `tailcable` CLI binary via
//! argv-only `tokio::process::Command` (never invoking a shell).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::timeout;

#[cfg(target_os = "windows")]
const CLI_BIN_NAME: &str = "tailcable.exe";
#[cfg(not(target_os = "windows"))]
const CLI_BIN_NAME: &str = "tailcable";

pub const EVENT_DAEMON_LOG: &str = "tailcable://daemon-log";
pub const EVENT_DAEMON_STARTUP: &str = "tailcable://daemon-startup";
pub const EVENT_DAEMON_EXIT: &str = "tailcable://daemon-exit";
pub const EVENT_FIX_LOG: &str = "tailcable://fix-log";
pub const EVENT_FIX_EXIT: &str = "tailcable://fix-exit";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorFixAction {
    MacosInstallVfkit,
    MacosBuildMicrovm,
    WindowsInstallUsbipd,
    LinuxLoadVhci,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorFixPreview {
    pub action: DoctorFixAction,
    pub available: bool,
    pub unavailable_reason: Option<String>,
    pub command_display: String,
    pub program: String,
    pub args: Vec<String>,
    pub target_dir: Option<String>,
    pub requires_note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorFixStarted {
    pub action: DoctorFixAction,
    pub pid: Option<u32>,
    pub command_display: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FixLogEvent {
    pub action: DoctorFixAction,
    pub stream: String,
    pub line: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FixExitEvent {
    pub action: DoctorFixAction,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HostInfo {
    pub os: String,
    pub arch: String,
    pub hostname: String,
    pub resolved_binary: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DaemonLogEvent {
    pub stream: String,
    pub line: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DaemonExitEvent {
    pub code: Option<i32>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeConfigUpdate {
    pub custom_cli_path: Option<String>,
    pub ipc_endpoint: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeStartConfig {
    #[serde(default)]
    pub transport_mode: Option<String>,
    pub hostname: String,
    pub control_mode: String,
    pub control_url: String,
    pub auth_key: String,
    pub ephemeral: bool,
    pub no_vhci: bool,
    pub control_port: String,
    pub data_port: String,
    pub cli_path: String,
    pub ipc_endpoint: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharePortRequest {
    pub port: String,
    pub slot_id: Option<String>,
    pub allow_peers: Vec<String>,
    pub allow_tags: Vec<String>,
    pub exclusive: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachSlotRequest {
    pub peer: String,
    pub slot_id: String,
    pub sticky: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnDaemonResponse {
    pub pid: Option<u32>,
    pub binary: String,
}

struct ManagedDaemon {
    child: Child,
}

struct ManagedFix {
    action: DoctorFixAction,
    child: Child,
    cancelled: Arc<AtomicBool>,
}

pub struct BridgeState {
    custom_cli_path: Mutex<Option<String>>,
    ipc_endpoint: Mutex<Option<String>>,
    resolved_bin: Mutex<Option<PathBuf>>,
    daemon: AsyncMutex<Option<ManagedDaemon>>,
    daemon_pid: Mutex<Option<u32>>,
    fix_task: AsyncMutex<Option<ManagedFix>>,
    fix_pid: Mutex<Option<u32>>,
    fix_lock: Mutex<Option<DoctorFixAction>>,
}

impl Default for BridgeState {
    fn default() -> Self {
        Self {
            custom_cli_path: Mutex::new(None),
            ipc_endpoint: Mutex::new(None),
            resolved_bin: Mutex::new(None),
            daemon: AsyncMutex::new(None),
            daemon_pid: Mutex::new(None),
            fix_task: AsyncMutex::new(None),
            fix_pid: Mutex::new(None),
            fix_lock: Mutex::new(None),
        }
    }
}

impl BridgeState {
    pub fn set_config(&self, cfg: BridgeConfigUpdate) {
        if let Ok(mut guard) = self.custom_cli_path.lock() {
            let next = cfg
                .custom_cli_path
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if *guard != next {
                *guard = next;
                if let Ok(mut bin) = self.resolved_bin.lock() {
                    *bin = None;
                }
            }
        }
        if let Ok(mut guard) = self.ipc_endpoint.lock() {
            *guard = cfg
                .ipc_endpoint
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
    }

    pub fn get_resolved_binary(&self) -> Option<String> {
        self.resolved_bin
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|p| p.display().to_string()))
    }

    fn current_custom_path(&self) -> Option<String> {
        self.custom_cli_path.lock().ok().and_then(|g| g.clone())
    }

    fn current_ipc_endpoint(&self) -> Option<String> {
        self.ipc_endpoint.lock().ok().and_then(|g| g.clone())
    }

    fn with_global_args(&self, args: Vec<String>) -> Vec<String> {
        if let Some(ipc) = self.current_ipc_endpoint() {
            let mut out = Vec::with_capacity(args.len() + 2);
            out.push("--ipc".to_string());
            out.push(ipc);
            out.extend(args);
            out
        } else {
            args
        }
    }

    pub fn resolve_binary(&self, app: &AppHandle) -> Result<PathBuf, String> {
        let custom = self.current_custom_path();
        if let Some(custom_path) = custom {
            let path = PathBuf::from(&custom_path);
            if path.is_file()
                || (!custom_path.contains(std::path::MAIN_SEPARATOR) && !custom_path.contains('/'))
            {
                if let Ok(mut guard) = self.resolved_bin.lock() {
                    *guard = Some(path.clone());
                }
                return Ok(path);
            }
            return Err(format!(
                "Custom tailcable binary not found at '{custom_path}'. Check the path in Settings."
            ));
        }

        if let Ok(env_val) = std::env::var("TAILCABLE_BIN") {
            let trimmed = env_val.trim();
            if !trimmed.is_empty() {
                let path = PathBuf::from(trimmed);
                if path.is_file() {
                    if let Ok(mut guard) = self.resolved_bin.lock() {
                        *guard = Some(path.clone());
                    }
                    return Ok(path);
                }
                return Err(format!(
                    "TAILCABLE_BIN points to missing binary '{trimmed}'."
                ));
            }
        }

        if let Ok(guard) = self.resolved_bin.lock() {
            if let Some(cached) = guard.as_ref() {
                if cached.is_file() || cached == Path::new(CLI_BIN_NAME) {
                    return Ok(cached.clone());
                }
            }
        }

        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let resource_dir = app.path().resource_dir().ok();
        let manifest_dir = option_env!("CARGO_MANIFEST_DIR").map(PathBuf::from);

        let candidates = build_binary_candidates(
            exe_dir.as_deref(),
            resource_dir.as_deref(),
            manifest_dir.as_deref(),
            CLI_BIN_NAME,
        );

        for candidate in &candidates {
            if candidate.is_file() {
                if let Ok(mut guard) = self.resolved_bin.lock() {
                    *guard = Some(candidate.clone());
                }
                return Ok(candidate.clone());
            }
        }

        // Fall back to PATH resolution.
        if let Some(found) = find_in_path(CLI_BIN_NAME) {
            if let Ok(mut guard) = self.resolved_bin.lock() {
                *guard = Some(found.clone());
            }
            return Ok(found);
        }

        let fallback = PathBuf::from(CLI_BIN_NAME);
        Ok(fallback)
    }

    pub async fn run_cli(
        &self,
        app: &AppHandle,
        args: Vec<String>,
        timeout_secs: u64,
    ) -> Result<CliOutput, String> {
        let bin = self.resolve_binary(app)?;
        let full_args = self.with_global_args(args);
        let workdir = ensure_writable_workdir(app);

        let mut cmd = Command::new(&bin);
        cmd.args(&full_args)
            .current_dir(&workdir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if std::env::var_os("TAILCABLE_VM_DIR").is_none() {
            if let Some(vm_dir) = resolve_bundled_vm_dir(app) {
                cmd.env("TAILCABLE_VM_DIR", vm_dir);
            }
        }

        #[cfg(target_os = "windows")]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let output = timeout(Duration::from_secs(timeout_secs), cmd.output())
            .await
            .map_err(|_| format!("Command timed out after {timeout_secs}s"))?
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    format!(
                        "Could not find 'tailcable' CLI binary ({}). Build it with `cargo build --release -p tailcable-cli` or configure its path in Settings.",
                        bin.display()
                    )
                } else {
                    format!("Failed to execute '{}': {e}", bin.display())
                }
            })?;

        Ok(CliOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    pub async fn stop_managed_daemon(&self) {
        let mut guard = self.daemon.lock().await;
        if let Some(mut managed) = guard.take() {
            let _ = managed.child.start_kill();
            let _ = timeout(Duration::from_secs(2), managed.child.wait()).await;
        }
        if let Ok(mut pid_guard) = self.daemon_pid.lock() {
            *pid_guard = None;
        }
    }

    /// Best-effort synchronous kill called from `RunEvent::Exit` so no orphaned
    /// `tailcable up` process remains after closing the desktop app.
    pub fn kill_managed_daemon_sync(&self) {
        if let Ok(mut pid_guard) = self.daemon_pid.lock() {
            if let Some(pid) = pid_guard.take() {
                terminate_pid_sync(pid);
            }
        }
    }

    pub async fn spawn_daemon(
        &self,
        app: AppHandle,
        cfg: NodeStartConfig,
    ) -> Result<SpawnDaemonResponse, String> {
        self.set_config(BridgeConfigUpdate {
            custom_cli_path: Some(cfg.cli_path.clone()),
            ipc_endpoint: Some(cfg.ipc_endpoint.clone()),
        });
        self.stop_managed_daemon().await;

        let bin = self.resolve_binary(&app)?;
        let up_args = self.with_global_args(build_up_args(&cfg));
        let workdir = ensure_writable_workdir(&app);

        let mut cmd = Command::new(&bin);
        cmd.args(&up_args)
            .current_dir(&workdir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        if std::env::var_os("TAILCABLE_VM_DIR").is_none() {
            if let Some(vm_dir) = resolve_bundled_vm_dir(&app) {
                cmd.env("TAILCABLE_VM_DIR", vm_dir);
            }
        }

        // Pass AuthKey via environment variable (`TS_AUTHKEY`) rather than CLI argv
        // so the secret is never exposed in process argument listings (`ps aux`).
        let auth_key = cfg.auth_key.trim();
        if !auth_key.is_empty() {
            cmd.env("TS_AUTHKEY", auth_key);
        }

        #[cfg(target_os = "windows")]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to spawn tailcable daemon '{}': {e}", bin.display()))?;

        let pid = child.id();
        if let Ok(mut pid_guard) = self.daemon_pid.lock() {
            *pid_guard = pid;
        }

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        {
            let mut guard = self.daemon.lock().await;
            *guard = Some(ManagedDaemon { child });
        }

        if let Some(out) = stdout {
            let app_out = app.clone();
            tauri::async_runtime::spawn(async move {
                let mut reader = BufReader::new(out).lines();
                let mut json_buf = String::new();
                let mut depth: i32 = 0;

                while let Ok(Some(line)) = reader.next_line().await {
                    let _ = app_out.emit(
                        EVENT_DAEMON_LOG,
                        DaemonLogEvent {
                            stream: "stdout".to_string(),
                            line: line.clone(),
                        },
                    );
                    let trimmed = line.trim();
                    if depth == 0 && trimmed.starts_with('{') {
                        json_buf.clear();
                        json_buf.push_str(trimmed);
                    } else if depth > 0 {
                        json_buf.push('\n');
                        json_buf.push_str(trimmed);
                    }

                    if !json_buf.is_empty() {
                        for ch in trimmed.chars() {
                            match ch {
                                '{' => depth += 1,
                                '}' => depth -= 1,
                                _ => {}
                            }
                        }
                        if depth <= 0 {
                            if let Some(val) = try_parse_json(&json_buf) {
                                if val.get("status").is_some() {
                                    let _ = app_out.emit(EVENT_DAEMON_STARTUP, val);
                                }
                            }
                            json_buf.clear();
                            depth = 0;
                        }
                    }
                }
            });
        }

        let stderr_tail: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        if let Some(err) = stderr {
            let app_err = app.clone();
            let tail_ref = Arc::clone(&stderr_tail);
            tauri::async_runtime::spawn(async move {
                let mut reader = BufReader::new(err).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        if let Ok(mut buf) = tail_ref.lock() {
                            if buf.len() >= 12 {
                                buf.remove(0);
                            }
                            buf.push(trimmed.to_string());
                        }
                    }
                    let _ = app_err.emit(
                        EVENT_DAEMON_LOG,
                        DaemonLogEvent {
                            stream: "stderr".to_string(),
                            line: line.clone(),
                        },
                    );
                    if let Some(url) = extract_https_url(&line) {
                        if line.to_ascii_lowercase().contains("login")
                            || line.to_ascii_lowercase().contains("auth")
                        {
                            let _ = app_err.emit(
                                EVENT_DAEMON_STARTUP,
                                serde_json::json!({
                                    "status": "needs_login",
                                    "online": false,
                                    "auth_url": url
                                }),
                            );
                        }
                    }
                }
            });
        }

        // Watch child exit so frontend surfaces stderr errors immediately if daemon crashes.
        let app_watch = app.clone();
        let tail_watch = Arc::clone(&stderr_tail);
        tauri::async_runtime::spawn(async move {
            let mut ticks: u32 = 0;
            loop {
                let delay = if ticks < 15 { 150 } else { 600 };
                tokio::time::sleep(Duration::from_millis(delay)).await;
                ticks = ticks.saturating_add(1);
                let state = app_watch.state::<BridgeState>();
                let mut guard = state.daemon.lock().await;
                match guard.as_mut() {
                    Some(managed) => {
                        if let Ok(Some(status)) = managed.child.try_wait() {
                            let code = status.code();
                            *guard = None;
                            if let Ok(mut pid_guard) = state.daemon_pid.lock() {
                                *pid_guard = None;
                            }
                            // Allow stderr reader a brief moment to drain final error lines.
                            tokio::time::sleep(Duration::from_millis(60)).await;
                            let error = if code != Some(0) {
                                tail_watch
                                    .lock()
                                    .ok()
                                    .and_then(|lines| extract_last_error_line(&lines))
                            } else {
                                None
                            };
                            let _ =
                                app_watch.emit(EVENT_DAEMON_EXIT, DaemonExitEvent { code, error });
                            break;
                        }
                    }
                    None => break,
                }
            }
        });

        Ok(SpawnDaemonResponse {
            pid,
            binary: bin.display().to_string(),
        })
    }

    pub fn try_acquire_fix_slot(&self, action: DoctorFixAction) -> Result<(), String> {
        let mut guard = self
            .fix_lock
            .lock()
            .map_err(|_| "Internal fix lock error".to_string())?;
        if guard.is_some() {
            return Err("Another environment fix task is already running.".to_string());
        }
        *guard = Some(action);
        Ok(())
    }

    pub fn release_fix_slot(&self) {
        if let Ok(mut guard) = self.fix_lock.lock() {
            *guard = None;
        }
    }

    pub fn preview_doctor_fix(&self, app: &AppHandle, action: DoctorFixAction) -> DoctorFixPreview {
        let dirs = enriched_path_dirs();
        let script_path = resolve_microvm_script_path(app);
        let vm_dir = default_microvm_dir();
        build_doctor_fix_preview(action, &dirs, script_path.as_deref(), vm_dir.as_deref())
    }

    pub async fn run_doctor_fix(
        &self,
        app: AppHandle,
        action: DoctorFixAction,
    ) -> Result<DoctorFixStarted, String> {
        self.try_acquire_fix_slot(action)?;

        let preview = self.preview_doctor_fix(&app, action);
        if !preview.available {
            self.release_fix_slot();
            return Err(preview
                .unavailable_reason
                .unwrap_or_else(|| "Required prerequisite for this fix is not available.".into()));
        }

        let workdir = ensure_writable_workdir(&app);
        let path_env = join_path_dirs(&enriched_path_dirs());

        let mut cmd = Command::new(&preview.program);
        cmd.args(&preview.args)
            .current_dir(&workdir)
            .env("PATH", path_env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(target_os = "windows")]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.release_fix_slot();
                return Err(format!("Failed to execute '{}': {e}", preview.program));
            }
        };

        let pid = child.id();
        if let Ok(mut pid_guard) = self.fix_pid.lock() {
            *pid_guard = pid;
        }

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stderr_tail: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        {
            let mut guard = self.fix_task.lock().await;
            *guard = Some(ManagedFix {
                action,
                child,
                cancelled: Arc::clone(&cancelled),
            });
        }

        if let Some(out) = stdout {
            let app_out = app.clone();
            tauri::async_runtime::spawn(async move {
                let mut reader = BufReader::new(out).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let _ = app_out.emit(
                        EVENT_FIX_LOG,
                        FixLogEvent {
                            action,
                            stream: "stdout".to_string(),
                            line,
                        },
                    );
                }
            });
        }

        if let Some(err) = stderr {
            let app_err = app.clone();
            let tail_ref = Arc::clone(&stderr_tail);
            tauri::async_runtime::spawn(async move {
                let mut reader = BufReader::new(err).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        if let Ok(mut buf) = tail_ref.lock() {
                            if buf.len() >= 16 {
                                buf.remove(0);
                            }
                            buf.push(trimmed.to_string());
                        }
                    }
                    let _ = app_err.emit(
                        EVENT_FIX_LOG,
                        FixLogEvent {
                            action,
                            stream: "stderr".to_string(),
                            line,
                        },
                    );
                }
            });
        }

        let app_watch = app.clone();
        let tail_watch = Arc::clone(&stderr_tail);
        let cancel_watch = Arc::clone(&cancelled);
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                let state = app_watch.state::<BridgeState>();
                let mut guard = state.fix_task.lock().await;
                match guard.as_mut() {
                    Some(managed) => {
                        if let Ok(Some(status)) = managed.child.try_wait() {
                            let code = status.code();
                            let was_cancelled = cancel_watch.load(Ordering::SeqCst);
                            let finished_action = managed.action;
                            *guard = None;
                            drop(guard);
                            if let Ok(mut pid_guard) = state.fix_pid.lock() {
                                *pid_guard = None;
                            }
                            state.release_fix_slot();
                            tokio::time::sleep(Duration::from_millis(60)).await;
                            let success = !was_cancelled && status.success();
                            let error = if was_cancelled {
                                Some("cancelled".to_string())
                            } else if !success {
                                tail_watch
                                    .lock()
                                    .ok()
                                    .and_then(|lines| extract_last_error_line(&lines))
                                    .or_else(|| {
                                        Some(format!(
                                            "Command exited with status {}",
                                            code.map(|c| c.to_string())
                                                .unwrap_or_else(|| "unknown".to_string())
                                        ))
                                    })
                            } else {
                                None
                            };
                            let _ = app_watch.emit(
                                EVENT_FIX_EXIT,
                                FixExitEvent {
                                    action: finished_action,
                                    success,
                                    exit_code: code,
                                    error,
                                },
                            );
                            break;
                        }
                    }
                    None => break,
                }
            }
        });

        Ok(DoctorFixStarted {
            action,
            pid,
            command_display: preview.command_display,
        })
    }

    pub async fn cancel_doctor_fix(&self, app: &AppHandle) -> Result<(), String> {
        let mut guard = self.fix_task.lock().await;
        if let Some(mut managed) = guard.take() {
            managed.cancelled.store(true, Ordering::SeqCst);
            let action = managed.action;
            let _ = managed.child.start_kill();
            let _ = timeout(Duration::from_secs(2), managed.child.wait()).await;
            drop(guard);
            if let Ok(mut pid_guard) = self.fix_pid.lock() {
                *pid_guard = None;
            }
            self.release_fix_slot();
            let _ = app.emit(
                EVENT_FIX_EXIT,
                FixExitEvent {
                    action,
                    success: false,
                    exit_code: None,
                    error: Some("cancelled".to_string()),
                },
            );
        } else {
            self.release_fix_slot();
        }
        Ok(())
    }

    pub fn kill_managed_fix_sync(&self) {
        if let Ok(mut pid_guard) = self.fix_pid.lock() {
            if let Some(pid) = pid_guard.take() {
                terminate_pid_sync(pid);
            }
        }
        self.release_fix_slot();
    }
}

pub struct CliOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

#[cfg(unix)]
fn terminate_pid_sync(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(target_os = "windows")]
fn terminate_pid_sync(pid: u32) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

pub fn default_writable_workdir() -> PathBuf {
    #[cfg(unix)]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            return PathBuf::from(home).join(".tailcable");
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(local).join("TailCable");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return PathBuf::from(profile).join(".tailcable");
        }
    }
    std::env::temp_dir().join("tailcable")
}

/// Ensures `tailcable` CLI children NEVER inherit macOS Finder's read-only `/`
/// working directory. Uses the canonical per-user TailCable data directory.
pub fn ensure_writable_workdir(app: &AppHandle) -> PathBuf {
    let dir = default_writable_workdir();
    if std::fs::create_dir_all(&dir).is_ok() {
        return dir;
    }
    if let Ok(app_dir) = app.path().app_local_data_dir() {
        if std::fs::create_dir_all(&app_dir).is_ok() {
            return app_dir;
        }
    }
    let tmp = std::env::temp_dir().join("tailcable");
    let _ = std::fs::create_dir_all(&tmp);
    tmp
}

pub fn extract_last_error_line(lines: &[String]) -> Option<String> {
    let preferred = lines
        .iter()
        .rev()
        .find(|l| l.to_ascii_lowercase().contains("error"))
        .or_else(|| lines.last())?;
    let cleaned = preferred
        .strip_prefix("Error:")
        .or_else(|| preferred.strip_prefix("error:"))
        .map(str::trim)
        .unwrap_or(preferred.trim());
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

pub fn build_enriched_path_dirs(
    inherited_path: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !dirs.contains(&p) {
            dirs.push(p);
        }
    };

    #[cfg(unix)]
    {
        push(PathBuf::from("/opt/homebrew/bin"));
        push(PathBuf::from("/usr/local/bin"));
        if let Some(h) = home {
            push(h.join(".orbstack").join("bin"));
            push(h.join(".docker").join("bin"));
        }
    }

    if let Some(path_val) = inherited_path {
        for dir in std::env::split_paths(path_val) {
            push(dir);
        }
    }

    #[cfg(unix)]
    {
        for sys in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
            push(PathBuf::from(sys));
        }
    }

    #[cfg(not(unix))]
    let _ = home;

    dirs
}

pub fn enriched_path_dirs() -> Vec<PathBuf> {
    let inherited = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    build_enriched_path_dirs(inherited.as_deref(), home.as_deref())
}

pub fn join_path_dirs(dirs: &[PathBuf]) -> OsString {
    std::env::join_paths(dirs).unwrap_or_default()
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

pub fn find_executable_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in dirs {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

pub fn build_bundled_vm_dir_candidates(
    exe_dir: Option<&Path>,
    resource_dir: Option<&Path>,
    manifest_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };

    if let Some(res) = resource_dir {
        push(res.join("vm"));
        push(res.join("resources").join("vm"));
    }

    if let Some(dir) = exe_dir {
        if let Some(contents) = dir.parent() {
            push(contents.join("Resources").join("vm"));
            push(contents.join("Resources").join("resources").join("vm"));
        }
    }

    if let Some(manifest) = manifest_dir {
        push(manifest.join("resources").join("vm"));
    }

    out
}

pub fn resolve_bundled_vm_dir(app: &AppHandle) -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let resource_dir = app.path().resource_dir().ok();
    let manifest_dir = option_env!("CARGO_MANIFEST_DIR").map(PathBuf::from);
    build_bundled_vm_dir_candidates(
        exe_dir.as_deref(),
        resource_dir.as_deref(),
        manifest_dir.as_deref(),
    )
    .into_iter()
    .find(|dir| {
        dir.is_dir()
            && (dir.join("vfkit").is_file()
                || dir.join("vmlinux-arm64").is_file()
                || dir.join("vmlinux-x86_64").is_file())
    })
}

pub fn build_microvm_script_candidates(
    exe_dir: Option<&Path>,
    resource_dir: Option<&Path>,
    manifest_dir: Option<&Path>,
) -> Vec<PathBuf> {
    const SCRIPT_NAME: &str = "build-macos-microvm.sh";
    let mut out = Vec::new();
    let mut push = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };

    if let Some(res) = resource_dir {
        push(res.join("scripts").join(SCRIPT_NAME));
        push(res.join("resources").join("scripts").join(SCRIPT_NAME));
        push(res.join(SCRIPT_NAME));
    }

    if let Some(dir) = exe_dir {
        if let Some(contents) = dir.parent() {
            push(contents.join("Resources").join("scripts").join(SCRIPT_NAME));
            push(
                contents
                    .join("Resources")
                    .join("resources")
                    .join("scripts")
                    .join(SCRIPT_NAME),
            );
        }
    }

    if let Some(manifest) = manifest_dir {
        push(manifest.join("resources").join("scripts").join(SCRIPT_NAME));
        if let Some(repo_root) = manifest.parent().and_then(Path::parent) {
            push(repo_root.join("scripts").join(SCRIPT_NAME));
        }
    }

    if let Some(dir) = exe_dir {
        let mut cursor = Some(dir);
        for _ in 0..6 {
            if let Some(cur) = cursor {
                push(cur.join("scripts").join(SCRIPT_NAME));
                cursor = cur.parent();
            } else {
                break;
            }
        }
    }

    out
}

pub fn resolve_microvm_script_path(app: &AppHandle) -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let resource_dir = app.path().resource_dir().ok();
    let manifest_dir = option_env!("CARGO_MANIFEST_DIR").map(PathBuf::from);
    build_microvm_script_candidates(
        exe_dir.as_deref(),
        resource_dir.as_deref(),
        manifest_dir.as_deref(),
    )
    .into_iter()
    .find(|p| p.is_file())
}

fn default_microvm_dir() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("TAILCABLE_VM_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(custom));
    }
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| {
        PathBuf::from(h)
            .join(".local")
            .join("share")
            .join("tailcable")
            .join("vm")
    })
}

fn quote_display_arg(arg: &str) -> String {
    if arg.contains(char::is_whitespace) {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

fn format_command_display(program: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    parts.push(quote_display_arg(program));
    for a in args {
        parts.push(quote_display_arg(a));
    }
    parts.join(" ")
}

pub fn build_doctor_fix_preview(
    action: DoctorFixAction,
    search_dirs: &[PathBuf],
    script_path: Option<&Path>,
    vm_target_dir: Option<&Path>,
) -> DoctorFixPreview {
    match action {
        DoctorFixAction::MacosInstallVfkit => {
            let args = vec!["install".to_string(), "vfkit".to_string()];
            if let Some(brew) = find_executable_in_dirs("brew", search_dirs) {
                let program = brew.display().to_string();
                let command_display = format_command_display(&program, &args);
                DoctorFixPreview {
                    action,
                    available: true,
                    unavailable_reason: None,
                    command_display,
                    program,
                    args,
                    target_dir: None,
                    requires_note: None,
                }
            } else {
                DoctorFixPreview {
                    action,
                    available: false,
                    unavailable_reason: Some("homebrew_missing".to_string()),
                    command_display: "brew install vfkit".to_string(),
                    program: "brew".to_string(),
                    args,
                    target_dir: None,
                    requires_note: Some("homebrew".to_string()),
                }
            }
        }
        DoctorFixAction::MacosBuildMicrovm => {
            let target_dir = vm_target_dir.map(|p| p.display().to_string());
            let has_container_engine = find_executable_in_dirs("docker", search_dirs).is_some()
                || find_executable_in_dirs("podman", search_dirs).is_some()
                || find_executable_in_dirs("orbctl", search_dirs).is_some();
            let bash_path = find_executable_in_dirs("bash", search_dirs)
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "/bin/bash".to_string());

            match script_path {
                Some(script) => {
                    let script_str = script.display().to_string();
                    let args = vec![script_str];
                    let command_display = format_command_display(&bash_path, &args);
                    if !has_container_engine {
                        DoctorFixPreview {
                            action,
                            available: false,
                            unavailable_reason: Some("container_engine_missing".to_string()),
                            command_display,
                            program: bash_path,
                            args,
                            target_dir,
                            requires_note: Some("docker_or_podman".to_string()),
                        }
                    } else {
                        DoctorFixPreview {
                            action,
                            available: true,
                            unavailable_reason: None,
                            command_display,
                            program: bash_path,
                            args,
                            target_dir,
                            requires_note: Some("docker_or_podman".to_string()),
                        }
                    }
                }
                None => DoctorFixPreview {
                    action,
                    available: false,
                    unavailable_reason: Some("script_missing".to_string()),
                    command_display: String::new(),
                    program: bash_path,
                    args: Vec::new(),
                    target_dir,
                    requires_note: Some("docker_or_podman".to_string()),
                },
            }
        }
        DoctorFixAction::WindowsInstallUsbipd => {
            let args = vec![
                "install".to_string(),
                "--exact".to_string(),
                "--id".to_string(),
                "dorssel.usbipd-win".to_string(),
                "--accept-package-agreements".to_string(),
                "--accept-source-agreements".to_string(),
            ];
            let winget = find_executable_in_dirs("winget.exe", search_dirs)
                .or_else(|| find_executable_in_dirs("winget", search_dirs));
            if let Some(bin) = winget {
                let program = bin.display().to_string();
                let command_display = format_command_display(&program, &args);
                DoctorFixPreview {
                    action,
                    available: true,
                    unavailable_reason: None,
                    command_display,
                    program,
                    args,
                    target_dir: None,
                    requires_note: None,
                }
            } else {
                DoctorFixPreview {
                    action,
                    available: false,
                    unavailable_reason: Some("winget_missing".to_string()),
                    command_display: format_command_display("winget", &args),
                    program: "winget".to_string(),
                    args,
                    target_dir: None,
                    requires_note: Some("winget".to_string()),
                }
            }
        }
        DoctorFixAction::LinuxLoadVhci => {
            let args = vec!["modprobe".to_string(), "vhci-hcd".to_string()];
            if let Some(pkexec) = find_executable_in_dirs("pkexec", search_dirs) {
                let program = pkexec.display().to_string();
                let command_display = format_command_display(&program, &args);
                DoctorFixPreview {
                    action,
                    available: true,
                    unavailable_reason: None,
                    command_display,
                    program,
                    args,
                    target_dir: None,
                    requires_note: None,
                }
            } else {
                DoctorFixPreview {
                    action,
                    available: false,
                    unavailable_reason: Some("pkexec_missing".to_string()),
                    command_display: "sudo modprobe vhci-hcd".to_string(),
                    program: "pkexec".to_string(),
                    args,
                    target_dir: None,
                    requires_note: Some("pkexec".to_string()),
                }
            }
        }
    }
}

pub fn build_binary_candidates(
    exe_dir: Option<&Path>,
    resource_dir: Option<&Path>,
    manifest_dir: Option<&Path>,
    bin_name: &str,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };

    if let Some(dir) = exe_dir {
        push(dir.join(bin_name));
        // Inside macOS .app bundle: Contents/MacOS -> Contents/Resources/bin/tailcable
        if let Some(contents) = dir.parent() {
            push(contents.join("Resources").join("bin").join(bin_name));
            push(
                contents
                    .join("Resources")
                    .join("resources")
                    .join("bin")
                    .join(bin_name),
            );
        }
    }

    if let Some(res) = resource_dir {
        push(res.join("bin").join(bin_name));
        push(res.join("resources").join("bin").join(bin_name));
        push(res.join(bin_name));
    }

    // Dev workspace relative to desktop/src-tauri -> ../../target/{release,debug}/tailcable
    if let Some(manifest) = manifest_dir {
        push(manifest.join("resources").join("bin").join(bin_name));
        if let Some(repo_root) = manifest.parent().and_then(Path::parent) {
            push(repo_root.join("target").join("release").join(bin_name));
            push(repo_root.join("target").join("debug").join(bin_name));
        }
    }

    if let Some(dir) = exe_dir {
        let mut cursor = Some(dir);
        for _ in 0..6 {
            if let Some(cur) = cursor {
                push(cur.join("target").join("release").join(bin_name));
                push(cur.join("target").join("debug").join(bin_name));
                cursor = cur.parent();
            } else {
                break;
            }
        }
    }

    out
}

fn find_in_path(bin_name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

pub fn parse_valid_port(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = trimmed.parse().ok()?;
    if port == 0 {
        return None;
    }
    Some(port)
}

pub fn build_up_args(cfg: &NodeStartConfig) -> Vec<String> {
    let mut args = vec!["--json".to_string(), "up".to_string()];
    if let Some(mode) = cfg.transport_mode.as_deref().map(str::trim) {
        if matches!(mode, "lan" | "tailscale" | "hybrid") {
            args.push("--mode".to_string());
            args.push(mode.to_string());
        }
    }
    let hostname = cfg.hostname.trim();
    if !hostname.is_empty() {
        args.push("--hostname".to_string());
        args.push(hostname.to_string());
    }
    if cfg.control_mode == "headscale" {
        let url = cfg.control_url.trim();
        if !url.is_empty() {
            args.push("--control-url".to_string());
            args.push(url.to_string());
        }
    }
    if cfg.ephemeral {
        args.push("--ephemeral".to_string());
    }
    if cfg.no_vhci {
        args.push("--no-vhci".to_string());
    }
    if let Some(cp) = parse_valid_port(&cfg.control_port) {
        if cp != 32410 {
            args.push("--control-port".to_string());
            args.push(cp.to_string());
        }
    }
    if let Some(dp) = parse_valid_port(&cfg.data_port) {
        if dp != 32400 {
            args.push("--data-port".to_string());
            args.push(dp.to_string());
        }
    }
    args
}

pub fn build_share_args(req: &SharePortRequest) -> Vec<String> {
    let mut args = vec![
        "--json".to_string(),
        "share".to_string(),
        "--port".to_string(),
        req.port.trim().to_string(),
    ];
    if let Some(slot_id) = &req.slot_id {
        let trimmed = slot_id.trim();
        if !trimmed.is_empty() {
            args.push("--slot-id".to_string());
            args.push(trimmed.to_string());
        }
    }
    let allow_peers: Vec<String> = req
        .allow_peers
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if !allow_peers.is_empty() {
        args.push("--allow".to_string());
        args.push(allow_peers.join(","));
    }
    let allow_tags: Vec<String> = req
        .allow_tags
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if !allow_tags.is_empty() {
        args.push("--allow-tag".to_string());
        args.push(allow_tags.join(","));
    }
    if !req.exclusive {
        args.push("--non-exclusive".to_string());
    }
    args
}

pub fn extract_error_message(stderr: &str, stdout: &str, fallback: &str) -> String {
    let text = if !stderr.trim().is_empty() {
        stderr.trim()
    } else {
        stdout.trim()
    };
    if text.is_empty() {
        return fallback.to_string();
    }
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(fallback);
    first
        .strip_prefix("Error:")
        .or_else(|| first.strip_prefix("error:"))
        .map(str::trim)
        .unwrap_or(first)
        .to_string()
}

pub fn try_parse_json(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return Some(val);
    }
    let start_obj = trimmed.find('{');
    let start_arr = trimmed.find('[');
    let start = match (start_obj, start_arr) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => return None,
    };
    serde_json::from_str::<Value>(&trimmed[start..]).ok()
}

pub fn extract_https_url(line: &str) -> Option<String> {
    for token in line.split_whitespace() {
        let cleaned = token
            .trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | '(' | '[' | '{'))
            .trim_end_matches(|c: char| {
                matches!(c, ')' | '.' | ',' | ';' | ':' | '!' | '?' | ']' | '}')
            });
        if validate_external_url(cleaned).is_ok() {
            return Some(cleaned.to_string());
        }
    }
    None
}

pub fn validate_external_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.chars().any(char::is_control)
    {
        return Err("Refused invalid external URL.".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else {
        return Err("Only http:// and https:// URLs may be opened externally.".to_string());
    };
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() {
        return Err("External URL is missing a host.".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn detect_local_hostname() -> String {
    if let Ok(val) = std::env::var("HOSTNAME") {
        let t = val.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Ok(val) = std::env::var("COMPUTERNAME") {
        let t = val.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("scutil")
            .args(["--get", "ComputerName"])
            .output()
        {
            if out.status.success() {
                let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !name.is_empty() {
                    return name;
                }
            }
        }
    }
    if let Ok(out) = std::process::Command::new("hostname").output() {
        if out.status.success() {
            let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !name.is_empty() {
                return name.trim_end_matches(".local").to_string();
            }
        }
    }
    "TailCable Host".to_string()
}

pub fn open_url_in_browser(url: &str) -> Result<(), String> {
    let safe_url = validate_external_url(url)?;
    #[cfg(target_os = "macos")]
    let status = std::process::Command::new("open")
        .arg(&safe_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    #[cfg(target_os = "linux")]
    let status = std::process::Command::new("xdg-open")
        .arg(&safe_url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    #[cfg(target_os = "windows")]
    let status = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", &safe_url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();

    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("Browser launcher exited with status {s}")),
        Err(e) => Err(format!("Failed to launch system browser: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_only_http_and_https_urls() {
        assert!(validate_external_url("https://login.tailscale.com/a/12345").is_ok());
        assert!(validate_external_url("http://127.0.0.1:8080/auth").is_ok());
        assert!(validate_external_url("file:///etc/passwd").is_err());
        assert!(validate_external_url("javascript:alert(1)").is_err());
        assert!(validate_external_url("ssh://root@1.2.3.4").is_err());
        assert!(validate_external_url("https://login.tailscale.com/a/123 && rm -rf /").is_err());
    }

    #[test]
    fn extracts_https_url_stripping_punctuation() {
        let line = "Interactive login required: (https://login.tailscale.com/a/abc123).";
        assert_eq!(
            extract_https_url(line).as_deref(),
            Some("https://login.tailscale.com/a/abc123")
        );
        assert_eq!(extract_https_url("no url here"), None);
    }

    #[test]
    fn parses_json_with_leading_log_noise() {
        let raw = "INFO booting\n[{\"name\":\"macos.host.iokit_usb\",\"status\":\"ok\"}]";
        let val = try_parse_json(raw).expect("should parse array");
        assert!(val.is_array());
        assert_eq!(val[0]["name"], "macos.host.iokit_usb");
    }

    #[test]
    fn builds_up_and_share_args_safely() {
        let cfg = NodeStartConfig {
            transport_mode: Some("lan".into()),
            hostname: "macbook-air".into(),
            control_mode: "headscale".into(),
            control_url: "https://hs.example.com".into(),
            auth_key: "tskey-auth-secret".into(),
            ephemeral: true,
            no_vhci: true,
            control_port: "32510".into(),
            data_port: "32400".into(),
            cli_path: "".into(),
            ipc_endpoint: "".into(),
        };
        let args = build_up_args(&cfg);
        assert_eq!(
            args,
            vec![
                "--json",
                "up",
                "--mode",
                "lan",
                "--hostname",
                "macbook-air",
                "--control-url",
                "https://hs.example.com",
                "--ephemeral",
                "--no-vhci",
                "--control-port",
                "32510",
            ]
        );
        // Secret auth_key must NEVER appear in CLI argv (passed via TS_AUTHKEY env).
        assert!(!args.iter().any(|a| a.contains("tskey-auth-secret")));

        let share = SharePortRequest {
            port: "00-1".into(),
            slot_id: None,
            allow_peers: vec!["win-flasher".into()],
            allow_tags: vec![],
            exclusive: true,
        };
        assert_eq!(
            build_share_args(&share),
            vec![
                "--json",
                "share",
                "--port",
                "00-1",
                "--allow",
                "win-flasher"
            ]
        );
    }

    #[test]
    fn writable_workdir_is_never_root_and_extracts_stderr_error() {
        let dir = default_writable_workdir();
        assert_ne!(dir, Path::new("/"));
        assert!(dir.is_absolute());

        let lines = vec![
            "INFO booting".to_string(),
            "error: failed to start TailCable transport: Read-only file system".to_string(),
        ];
        assert_eq!(
            extract_last_error_line(&lines).as_deref(),
            Some("failed to start TailCable transport: Read-only file system")
        );
    }

    #[test]
    fn binary_candidates_include_bundle_and_workspace_targets() {
        let exe = Path::new("/Applications/TailCable.app/Contents/MacOS");
        let res = Path::new("/Applications/TailCable.app/Contents/Resources");
        let manifest = Path::new("/repo/desktop/src-tauri");
        let cands = build_binary_candidates(Some(exe), Some(res), Some(manifest), "tailcable");
        assert!(cands.contains(&PathBuf::from(
            "/Applications/TailCable.app/Contents/Resources/bin/tailcable"
        )));
        assert!(cands.contains(&PathBuf::from("/repo/target/release/tailcable")));
    }

    #[test]
    fn binary_candidates_include_windows_portable_sibling_and_resources() {
        let exe = Path::new("/portable/TailCable");
        let res = Path::new("/portable/TailCable");
        let manifest = Path::new("/repo/desktop/src-tauri");
        let cands = build_binary_candidates(Some(exe), Some(res), Some(manifest), "tailcable.exe");
        // Portable release zip places `tailcable.exe` right next to `TailCable.exe` as first choice.
        assert_eq!(
            cands.first(),
            Some(&PathBuf::from("/portable/TailCable/tailcable.exe"))
        );
        assert!(cands.contains(&PathBuf::from(
            "/portable/TailCable/resources/bin/tailcable.exe"
        )));
        assert!(cands.contains(&PathBuf::from("/portable/TailCable/bin/tailcable.exe")));
    }

    #[test]
    fn microvm_script_candidates_include_bundle_and_dev_paths() {
        let exe = Path::new("/Applications/TailCable.app/Contents/MacOS");
        let res = Path::new("/Applications/TailCable.app/Contents/Resources");
        let manifest = Path::new("/repo/desktop/src-tauri");
        let cands = build_microvm_script_candidates(Some(exe), Some(res), Some(manifest));
        assert!(cands.contains(&PathBuf::from(
            "/Applications/TailCable.app/Contents/Resources/scripts/build-macos-microvm.sh"
        )));
        assert!(cands.contains(&PathBuf::from("/repo/scripts/build-macos-microvm.sh")));

        let vm_cands = build_bundled_vm_dir_candidates(Some(exe), Some(res), Some(manifest));
        assert!(vm_cands.contains(&PathBuf::from(
            "/Applications/TailCable.app/Contents/Resources/vm"
        )));
        assert!(vm_cands.contains(&PathBuf::from("/repo/desktop/src-tauri/resources/vm")));
    }

    #[cfg(unix)]
    #[test]
    fn enriched_path_includes_homebrew_orbstack_docker_and_system_dirs() {
        let home = Path::new("/Users/tester");
        let dirs = build_enriched_path_dirs(Some(std::ffi::OsStr::new("/custom/bin")), Some(home));
        assert!(dirs.contains(&PathBuf::from("/opt/homebrew/bin")));
        assert!(dirs.contains(&PathBuf::from("/usr/local/bin")));
        assert!(dirs.contains(&PathBuf::from("/Users/tester/.orbstack/bin")));
        assert!(dirs.contains(&PathBuf::from("/Users/tester/.docker/bin")));
        assert!(dirs.contains(&PathBuf::from("/custom/bin")));
        assert!(dirs.contains(&PathBuf::from("/usr/bin")));
    }

    #[test]
    fn doctor_fix_preview_reports_missing_prereqs_and_builds_allowlisted_commands() {
        let empty_dirs: Vec<PathBuf> = Vec::new();
        let vfkit_missing =
            build_doctor_fix_preview(DoctorFixAction::MacosInstallVfkit, &empty_dirs, None, None);
        assert!(!vfkit_missing.available);
        assert_eq!(
            vfkit_missing.unavailable_reason.as_deref(),
            Some("homebrew_missing")
        );
        assert_eq!(vfkit_missing.command_display, "brew install vfkit");

        let script = Path::new(
            "/Applications/TailCable.app/Contents/Resources/scripts/build-macos-microvm.sh",
        );
        let vm_dir = Path::new("/Users/tester/.local/share/tailcable/vm");
        let vm_no_docker = build_doctor_fix_preview(
            DoctorFixAction::MacosBuildMicrovm,
            &empty_dirs,
            Some(script),
            Some(vm_dir),
        );
        assert!(!vm_no_docker.available);
        assert_eq!(
            vm_no_docker.unavailable_reason.as_deref(),
            Some("container_engine_missing")
        );
        assert_eq!(
            vm_no_docker.target_dir.as_deref(),
            Some("/Users/tester/.local/share/tailcable/vm")
        );
        assert!(vm_no_docker.command_display.contains(
            "/Applications/TailCable.app/Contents/Resources/scripts/build-macos-microvm.sh"
        ));
        assert!(!vm_no_docker.command_display.contains("./scripts/"));

        let win_missing = build_doctor_fix_preview(
            DoctorFixAction::WindowsInstallUsbipd,
            &empty_dirs,
            None,
            None,
        );
        assert!(!win_missing.available);
        assert_eq!(
            win_missing.args,
            vec![
                "install",
                "--exact",
                "--id",
                "dorssel.usbipd-win",
                "--accept-package-agreements",
                "--accept-source-agreements",
            ]
        );
    }

    #[test]
    fn single_active_fix_lock_prevents_concurrent_runs() {
        let state = BridgeState::default();
        assert!(state
            .try_acquire_fix_slot(DoctorFixAction::MacosInstallVfkit)
            .is_ok());
        assert!(state
            .try_acquire_fix_slot(DoctorFixAction::MacosBuildMicrovm)
            .is_err());
        state.release_fix_slot();
        assert!(state
            .try_acquire_fix_slot(DoctorFixAction::MacosBuildMicrovm)
            .is_ok());
    }
}
