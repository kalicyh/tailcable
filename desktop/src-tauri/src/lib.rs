//! Tauri v2 entry library configuring native macOS frosted glass vibrancy
//! (`window-vibrancy`) and registering typed commands for the TailCable CLI.

mod bridge;

use std::path::{Path, PathBuf};
use std::process::Stdio;

use bridge::{
    build_share_args, detect_local_hostname, extract_error_message, open_url_in_browser,
    try_parse_json, AttachSlotRequest, BridgeConfigUpdate, BridgeState, DoctorFixAction,
    DoctorFixPreview, DoctorFixStarted, HostInfo, NodeStartConfig, SharePortRequest,
    SpawnDaemonResponse,
};
use serde_json::Value;
use tauri::{AppHandle, Manager, RunEvent, State, Theme};

#[cfg(target_os = "macos")]
use window_vibrancy::{
    apply_vibrancy, clear_vibrancy, NSVisualEffectMaterial, NSVisualEffectState,
};

#[cfg(target_os = "windows")]
use window_vibrancy::{apply_acrylic, apply_mica};

#[tauri::command]
fn get_host_info(app: AppHandle, state: State<'_, BridgeState>) -> HostInfo {
    let resolved = state.get_resolved_binary().or_else(|| {
        state
            .resolve_binary(&app)
            .ok()
            .map(|p| p.display().to_string())
    });
    HostInfo {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        hostname: detect_local_hostname(),
        resolved_binary: resolved,
    }
}

#[tauri::command]
fn set_bridge_config(state: State<'_, BridgeState>, config: BridgeConfigUpdate) -> Option<String> {
    state.set_config(config);
    state.get_resolved_binary()
}

#[tauri::command]
fn set_window_theme(app: AppHandle, theme: String) -> Result<(), String> {
    let Some(window) = app.get_webview_window("main") else {
        return Ok(());
    };
    let tauri_theme = match theme.as_str() {
        "dark" => Some(Theme::Dark),
        "light" => Some(Theme::Light),
        _ => None,
    };
    let _ = window.set_theme(tauri_theme);

    #[cfg(target_os = "macos")]
    {
        let _ = clear_vibrancy(&window);
        let material = match theme.as_str() {
            "light" => NSVisualEffectMaterial::UnderWindowBackground,
            "system" => NSVisualEffectMaterial::UnderWindowBackground,
            _ => NSVisualEffectMaterial::HudWindow,
        };
        let _ = apply_vibrancy(&window, material, Some(NSVisualEffectState::Active), None);
    }

    #[cfg(target_os = "windows")]
    {
        let dark_opt = match theme.as_str() {
            "dark" => Some(true),
            "light" => Some(false),
            _ => None,
        };
        if apply_mica(&window, dark_opt).is_err() {
            let _ = apply_acrylic(&window, Some((16, 20, 28, 170)));
        }
    }

    Ok(())
}

#[tauri::command]
async fn tailcable_doctor(app: AppHandle, state: State<'_, BridgeState>) -> Result<Value, String> {
    let res = state
        .run_cli(&app, vec!["--json".into(), "doctor".into()], 12)
        .await?;
    if let Some(parsed) = try_parse_json(&res.stdout) {
        if parsed.is_array() {
            return Ok(parsed);
        }
    }
    Err(extract_error_message(
        &res.stderr,
        &res.stdout,
        "Failed to parse doctor output",
    ))
}

#[tauri::command]
async fn tailcable_list_local(
    app: AppHandle,
    state: State<'_, BridgeState>,
) -> Result<Value, String> {
    let res = state
        .run_cli(&app, vec!["--json".into(), "list".into()], 10)
        .await?;
    if res.code == Some(0) {
        if let Some(parsed) = try_parse_json(&res.stdout) {
            if parsed.is_array() {
                return Ok(parsed);
            }
        }
    }
    Err(extract_error_message(
        &res.stderr,
        &res.stdout,
        "Failed to list local USB devices",
    ))
}

#[tauri::command]
async fn tailcable_status(
    app: AppHandle,
    state: State<'_, BridgeState>,
) -> Result<Option<Value>, String> {
    let res = state
        .run_cli(&app, vec!["--json".into(), "status".into()], 6)
        .await?;
    if res.code != Some(0) {
        let lower = format!("{}\n{}", res.stderr, res.stdout).to_ascii_lowercase();
        if lower.contains("failed to connect")
            || lower.contains("connection refused")
            || lower.contains("no such file")
            || lower.contains("tailcable up")
        {
            return Ok(None);
        }
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            "Failed to query daemon status",
        ));
    }
    let parsed = try_parse_json(&res.stdout)
        .ok_or_else(|| "Daemon returned invalid JSON for status".to_string())?;
    Ok(Some(parsed))
}

#[tauri::command]
async fn tailcable_peers(app: AppHandle, state: State<'_, BridgeState>) -> Result<Value, String> {
    let res = state
        .run_cli(&app, vec!["--json".into(), "peers".into()], 6)
        .await?;
    if res.code != Some(0) {
        return Ok(Value::Array(Vec::new()));
    }
    Ok(try_parse_json(&res.stdout)
        .filter(Value::is_array)
        .unwrap_or_else(|| Value::Array(Vec::new())))
}

#[tauri::command]
async fn tailcable_remote_list(
    app: AppHandle,
    state: State<'_, BridgeState>,
    peer: String,
) -> Result<Value, String> {
    let peer_trimmed = peer.trim();
    if peer_trimmed.is_empty() {
        return Err("Peer hostname must not be empty".to_string());
    }
    let res = state
        .run_cli(
            &app,
            vec![
                "--json".into(),
                "remote".into(),
                "list".into(),
                peer_trimmed.into(),
            ],
            10,
        )
        .await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            &format!("Failed to list shared slots on {peer_trimmed}"),
        ));
    }
    try_parse_json(&res.stdout)
        .filter(Value::is_array)
        .ok_or_else(|| format!("Invalid JSON returned by remote list for {peer_trimmed}"))
}

#[tauri::command]
async fn tailcable_share_port(
    app: AppHandle,
    state: State<'_, BridgeState>,
    req: SharePortRequest,
) -> Result<Value, String> {
    if req.port.trim().is_empty() {
        return Err("Physical port must not be empty".to_string());
    }
    let args = build_share_args(&req);
    let res = state.run_cli(&app, args, 20).await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            &format!("Failed to share port {}", req.port),
        ));
    }
    try_parse_json(&res.stdout).ok_or_else(|| "Invalid JSON returned by share command".to_string())
}

#[tauri::command]
async fn tailcable_unshare(
    app: AppHandle,
    state: State<'_, BridgeState>,
    slot_id: String,
) -> Result<(), String> {
    let trimmed = slot_id.trim();
    if trimmed.is_empty() {
        return Err("Slot ID must not be empty".to_string());
    }
    let res = state
        .run_cli(
            &app,
            vec!["--json".into(), "unshare".into(), trimmed.into()],
            10,
        )
        .await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            &format!("Failed to unshare {trimmed}"),
        ));
    }
    Ok(())
}

#[tauri::command]
async fn tailcable_attach(
    app: AppHandle,
    state: State<'_, BridgeState>,
    req: AttachSlotRequest,
) -> Result<Value, String> {
    let peer = req.peer.trim();
    let slot_id = req.slot_id.trim();
    if peer.is_empty() || slot_id.is_empty() {
        return Err("Both peer and slotId must be non-empty".to_string());
    }
    let target = format!("{peer}/{slot_id}");
    let sticky_flag = if req.sticky {
        "--sticky"
    } else {
        "--no-sticky"
    };
    let res = state
        .run_cli(
            &app,
            vec![
                "--json".into(),
                "attach".into(),
                target.clone(),
                sticky_flag.into(),
            ],
            15,
        )
        .await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            &format!("Failed to attach {target}"),
        ));
    }
    try_parse_json(&res.stdout).ok_or_else(|| "Invalid JSON returned by attach command".to_string())
}

#[tauri::command]
async fn tailcable_detach(
    app: AppHandle,
    state: State<'_, BridgeState>,
    attachment_id: String,
) -> Result<(), String> {
    let trimmed = attachment_id.trim();
    if trimmed.is_empty() {
        return Err("Attachment ID must not be empty".to_string());
    }
    let res = state
        .run_cli(
            &app,
            vec!["--json".into(), "detach".into(), trimmed.into()],
            10,
        )
        .await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            &format!("Failed to detach {trimmed}"),
        ));
    }
    Ok(())
}

#[tauri::command]
async fn tailcable_down(app: AppHandle, state: State<'_, BridgeState>) -> Result<(), String> {
    let ipc_result = state
        .run_cli(&app, vec!["--json".into(), "down".into()], 6)
        .await;
    state
        .wait_or_stop_managed_daemon(std::time::Duration::from_millis(400))
        .await;
    if let Ok(res) = ipc_result {
        if res.code != Some(0) {
            // If we killed our managed daemon cleanly, treat offline errors as success.
            let lower = format!("{}\n{}", res.stderr, res.stdout).to_ascii_lowercase();
            if !(lower.contains("connection refused")
                || lower.contains("failed to connect")
                || lower.contains("no such file"))
            {
                return Err(extract_error_message(
                    &res.stderr,
                    &res.stdout,
                    "Failed to stop daemon",
                ));
            }
        }
    }
    Ok(())
}

#[tauri::command]
async fn tailcable_spawn_daemon(
    app: AppHandle,
    state: State<'_, BridgeState>,
    config: NodeStartConfig,
) -> Result<SpawnDaemonResponse, String> {
    state.spawn_daemon(app, config).await
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    open_url_in_browser(&url)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ValidatedStorageTarget {
    LocalDir(PathBuf),
    LoopbackWebDav(String),
}

fn default_storage_drives_root() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join("TailCable").join("Drives"))
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("USERPROFILE")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join("TailCable").join("Drives"))
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        None
    }
}

#[cfg(any(target_os = "windows", test))]
fn is_windows_drive_root(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() < 2 || bytes.len() > 3 {
        return false;
    }
    if !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return false;
    }
    bytes.len() == 2 || bytes[2] == b'\\' || bytes[2] == b'/'
}

fn validate_loopback_webdav_url(trimmed: &str) -> Result<String, String> {
    if trimmed.chars().any(char::is_whitespace) || trimmed.chars().any(char::is_control) {
        return Err("Refused invalid loopback WebDAV URL.".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("http://127.0.0.1:") else {
        return Err("Only loopback http://127.0.0.1:<port>/ WebDAV URLs are allowed.".to_string());
    };
    let (port_str, suffix) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Loopback WebDAV URL must specify a numeric port.".to_string());
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| "Loopback WebDAV URL port is out of range.".to_string())?;
    if port == 0 {
        return Err("Loopback WebDAV URL port must be non-zero.".to_string());
    }
    if !suffix.is_empty() && !suffix.starts_with('/') {
        return Err("Loopback WebDAV URL has an invalid authority.".to_string());
    }
    Ok(trimmed.to_string())
}

fn validate_storage_mount_target(
    raw: &str,
    drives_root: Option<&Path>,
) -> Result<ValidatedStorageTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err("Storage mount target is empty or contains invalid characters.".to_string());
    }

    // URL branch: strictly allow ONLY `http://127.0.0.1:<port>/...`
    if trimmed.contains("://") || trimmed.to_ascii_lowercase().starts_with("file:") {
        let safe_url = validate_loopback_webdav_url(trimmed)?;
        return Ok(ValidatedStorageTarget::LoopbackWebDav(safe_url));
    }

    // Windows mapped drive root branch (e.g. `Z:\`)
    #[cfg(target_os = "windows")]
    if is_windows_drive_root(trimmed) {
        let drive_letter = trimmed.as_bytes()[0].to_ascii_uppercase() as char;
        let root_path = PathBuf::from(format!("{drive_letter}:\\"));
        if !root_path.is_dir() {
            return Err(format!("Drive {} is not mounted.", root_path.display()));
        }
        return Ok(ValidatedStorageTarget::LocalDir(root_path));
    }

    // Local directory branch: canonical path must exist as a directory STRICTLY inside
    // `$HOME/TailCable/Drives/` (or `%USERPROFILE%\TailCable\Drives\`).
    let root = drives_root
        .ok_or_else(|| "Unable to determine TailCable Drives mount directory.".to_string())?;
    let canonical_root = std::fs::canonicalize(root).map_err(|_| {
        format!(
            "TailCable Drives directory '{}' does not exist yet.",
            root.display()
        )
    })?;
    let candidate = Path::new(trimmed);
    let canonical_target = std::fs::canonicalize(candidate)
        .map_err(|_| format!("Mount directory '{}' does not exist.", candidate.display()))?;
    if !canonical_target.is_dir() {
        return Err("Storage mount target is not a directory.".to_string());
    }
    if !canonical_target.starts_with(&canonical_root) || canonical_target == canonical_root {
        return Err("Refused to open path outside TailCable's Drives mount directory.".to_string());
    }

    Ok(ValidatedStorageTarget::LocalDir(canonical_target))
}

fn open_validated_storage_target(target: &ValidatedStorageTarget) -> Result<(), String> {
    match target {
        ValidatedStorageTarget::LoopbackWebDav(url) => open_url_in_browser(url),
        ValidatedStorageTarget::LocalDir(dir) => {
            #[cfg(target_os = "macos")]
            let status = std::process::Command::new("/usr/bin/open")
                .arg(dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();

            #[cfg(target_os = "linux")]
            let status = std::process::Command::new("xdg-open")
                .arg(dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();

            #[cfg(target_os = "windows")]
            let status = {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                std::process::Command::new("explorer.exe")
                    .arg(dir)
                    .creation_flags(CREATE_NO_WINDOW)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
            };

            match status {
                Ok(s) if s.success() => Ok(()),
                Ok(s) => Err(format!("File manager exited with status {s}")),
                Err(e) => Err(format!("Failed to open storage folder: {e}")),
            }
        }
    }
}

#[tauri::command]
fn open_storage_mount(path_or_url: String) -> Result<(), String> {
    let drives_root = default_storage_drives_root();
    let validated = validate_storage_mount_target(&path_or_url, drives_root.as_deref())?;
    open_validated_storage_target(&validated)
}

#[tauri::command]
async fn tailcable_lan_discover(
    app: AppHandle,
    state: State<'_, BridgeState>,
) -> Result<Value, String> {
    let res = state
        .run_cli(
            &app,
            vec!["--json".into(), "lan".into(), "discover".into()],
            6,
        )
        .await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            "Failed to discover LAN peers",
        ));
    }
    try_parse_json(&res.stdout).ok_or_else(|| "Invalid JSON returned by lan discover".to_string())
}

#[tauri::command]
async fn tailcable_lan_pending(
    app: AppHandle,
    state: State<'_, BridgeState>,
) -> Result<Value, String> {
    let res = state
        .run_cli(
            &app,
            vec!["--json".into(), "lan".into(), "pending".into()],
            6,
        )
        .await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            "Failed to query pending LAN pair requests",
        ));
    }
    try_parse_json(&res.stdout).ok_or_else(|| "Invalid JSON returned by lan pending".to_string())
}

#[tauri::command]
async fn tailcable_lan_request_pair(
    app: AppHandle,
    state: State<'_, BridgeState>,
    target: String,
) -> Result<Value, String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("Target address or hostname must not be empty".to_string());
    }
    // Initiator waits up to 60s for the remote user to click Approve.
    let res = state
        .run_cli(
            &app,
            vec![
                "--json".into(),
                "lan".into(),
                "request".into(),
                trimmed.into(),
            ],
            70,
        )
        .await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            &format!("LAN pairing request to {trimmed} was declined or timed out"),
        ));
    }
    try_parse_json(&res.stdout).ok_or_else(|| "Invalid JSON returned by lan request".to_string())
}

#[tauri::command]
async fn tailcable_lan_approve_pair(
    app: AppHandle,
    state: State<'_, BridgeState>,
    request_id: String,
) -> Result<Value, String> {
    let trimmed = request_id.trim();
    if trimmed.is_empty() {
        return Err("Request ID must not be empty".to_string());
    }
    let res = state
        .run_cli(
            &app,
            vec![
                "--json".into(),
                "lan".into(),
                "approve".into(),
                trimmed.into(),
            ],
            10,
        )
        .await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            "Failed to approve LAN pairing request",
        ));
    }
    try_parse_json(&res.stdout).ok_or_else(|| "Invalid JSON returned by lan approve".to_string())
}

#[tauri::command]
async fn tailcable_lan_reject_pair(
    app: AppHandle,
    state: State<'_, BridgeState>,
    request_id: String,
) -> Result<(), String> {
    let trimmed = request_id.trim();
    if trimmed.is_empty() {
        return Err("Request ID must not be empty".to_string());
    }
    let res = state
        .run_cli(
            &app,
            vec![
                "--json".into(),
                "lan".into(),
                "reject".into(),
                trimmed.into(),
            ],
            10,
        )
        .await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            "Failed to reject LAN pairing request",
        ));
    }
    Ok(())
}

#[tauri::command]
async fn tailcable_lan_generate_code(
    app: AppHandle,
    state: State<'_, BridgeState>,
) -> Result<Value, String> {
    let res = state
        .run_cli(&app, vec!["--json".into(), "lan".into(), "code".into()], 8)
        .await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            "Failed to generate LAN pairing code",
        ));
    }
    try_parse_json(&res.stdout).ok_or_else(|| "Invalid JSON returned by lan code".to_string())
}

#[tauri::command]
async fn tailcable_lan_pair_with_code(
    app: AppHandle,
    state: State<'_, BridgeState>,
    target: String,
    code: String,
) -> Result<Value, String> {
    let trimmed_target = target.trim();
    let trimmed_code = code.trim();
    if trimmed_target.is_empty() || trimmed_code.is_empty() {
        return Err("Target and 6-digit code must not be empty".to_string());
    }
    let res = state
        .run_cli(
            &app,
            vec![
                "--json".into(),
                "lan".into(),
                "pair".into(),
                trimmed_target.into(),
                "--code".into(),
                trimmed_code.into(),
            ],
            15,
        )
        .await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            &format!("Failed to pair with {trimmed_target}"),
        ));
    }
    try_parse_json(&res.stdout).ok_or_else(|| "Invalid JSON returned by lan pair".to_string())
}

#[tauri::command]
async fn tailcable_lan_unpair(
    app: AppHandle,
    state: State<'_, BridgeState>,
    node_id: String,
) -> Result<(), String> {
    let trimmed = node_id.trim();
    if trimmed.is_empty() {
        return Err("Node ID must not be empty".to_string());
    }
    let res = state
        .run_cli(
            &app,
            vec![
                "--json".into(),
                "lan".into(),
                "unpair".into(),
                trimmed.into(),
            ],
            10,
        )
        .await?;
    if res.code != Some(0) {
        return Err(extract_error_message(
            &res.stderr,
            &res.stdout,
            "Failed to unpair LAN device",
        ));
    }
    Ok(())
}

#[tauri::command]
fn tailcable_preview_doctor_fix(
    app: AppHandle,
    state: State<'_, BridgeState>,
    action: DoctorFixAction,
) -> Result<DoctorFixPreview, String> {
    Ok(state.preview_doctor_fix(&app, action))
}

#[tauri::command]
async fn tailcable_run_doctor_fix(
    app: AppHandle,
    state: State<'_, BridgeState>,
    action: DoctorFixAction,
) -> Result<DoctorFixStarted, String> {
    state.run_doctor_fix(app, action).await
}

#[tauri::command]
async fn tailcable_cancel_doctor_fix(
    app: AppHandle,
    state: State<'_, BridgeState>,
) -> Result<(), String> {
    state.cancel_doctor_fix(&app).await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .manage(BridgeState::default())
        .setup(|app| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_theme(Some(Theme::Dark));

                #[cfg(target_os = "macos")]
                {
                    let _ = apply_vibrancy(
                        &window,
                        NSVisualEffectMaterial::HudWindow,
                        Some(NSVisualEffectState::Active),
                        None,
                    );
                }

                #[cfg(target_os = "windows")]
                {
                    let _ = window.set_decorations(false);
                    let _ = window.set_shadow(true);
                    if apply_mica(&window, Some(true)).is_err() {
                        let _ = apply_acrylic(&window, Some((16, 20, 28, 170)));
                    }
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_host_info,
            set_bridge_config,
            set_window_theme,
            tailcable_doctor,
            tailcable_list_local,
            tailcable_status,
            tailcable_peers,
            tailcable_remote_list,
            tailcable_share_port,
            tailcable_unshare,
            tailcable_attach,
            tailcable_detach,
            tailcable_down,
            tailcable_spawn_daemon,
            open_external_url,
            open_storage_mount,
            tailcable_lan_discover,
            tailcable_lan_pending,
            tailcable_lan_request_pair,
            tailcable_lan_approve_pair,
            tailcable_lan_reject_pair,
            tailcable_lan_generate_code,
            tailcable_lan_pair_with_code,
            tailcable_lan_unpair,
            tailcable_preview_doctor_fix,
            tailcable_run_doctor_fix,
            tailcable_cancel_doctor_fix,
        ])
        .build(tauri::generate_context!())
        .expect("error while building TailCable desktop application");

    app.run(|app_handle, event| {
        if matches!(event, RunEvent::Exit) {
            let state = app_handle.state::<BridgeState>();
            state.kill_managed_daemon_sync(app_handle);
            state.kill_managed_fix_sync();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_storage_mount_allowlist_accepts_loopback_and_drives_subdir_and_rejects_escapes() {
        let base = std::env::temp_dir().join(format!(
            "tailcable-storage-allowlist-{}",
            std::process::id()
        ));
        let drives_root = base.join("TailCable").join("Drives");
        let vol_dir = drives_root.join("Ventoy");
        let ssh_dir = base.join(".ssh");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&vol_dir).expect("create volume dir");
        std::fs::create_dir_all(&ssh_dir).expect("create sibling .ssh dir");

        // Accepts existing directory strictly inside `$HOME/TailCable/Drives/`
        let accepted =
            validate_storage_mount_target(&vol_dir.display().to_string(), Some(&drives_root))
                .expect("should allow volume inside TailCable/Drives");
        assert_eq!(
            accepted,
            ValidatedStorageTarget::LocalDir(std::fs::canonicalize(&vol_dir).unwrap())
        );

        // Accepts loopback WebDAV URL strictly on 127.0.0.1:<port>
        assert_eq!(
            validate_storage_mount_target("http://127.0.0.1:18555/", Some(&drives_root)),
            Ok(ValidatedStorageTarget::LoopbackWebDav(
                "http://127.0.0.1:18555/".to_string()
            ))
        );
        assert_eq!(
            validate_storage_mount_target("http://127.0.0.1:18555/Ventoy/", Some(&drives_root)),
            Ok(ValidatedStorageTarget::LoopbackWebDav(
                "http://127.0.0.1:18555/Ventoy/".to_string()
            ))
        );

        // Rejects system directories, sibling $HOME/.ssh, traversal, and drives root itself
        assert!(validate_storage_mount_target("/etc", Some(&drives_root)).is_err());
        assert!(
            validate_storage_mount_target(&ssh_dir.display().to_string(), Some(&drives_root))
                .is_err()
        );
        assert!(validate_storage_mount_target(
            &drives_root.display().to_string(),
            Some(&drives_root)
        )
        .is_err());
        assert!(validate_storage_mount_target(
            &format!("{}/../../.ssh", vol_dir.display()),
            Some(&drives_root)
        )
        .is_err());

        // Rejects non-loopback or non-http URLs and authority-spoofing tricks
        assert!(validate_storage_mount_target("file:///etc/passwd", Some(&drives_root)).is_err());
        assert!(validate_storage_mount_target("https://evil.com", Some(&drives_root)).is_err());
        assert!(
            validate_storage_mount_target("https://127.0.0.1:18555/", Some(&drives_root)).is_err()
        );
        assert!(
            validate_storage_mount_target("http://192.168.1.10:18555/", Some(&drives_root))
                .is_err()
        );
        assert!(
            validate_storage_mount_target("http://127.0.0.1:80@evil.com/", Some(&drives_root))
                .is_err()
        );
        assert!(validate_storage_mount_target("http://127.0.0.1/", Some(&drives_root)).is_err());
        assert!(validate_storage_mount_target("http://127.0.0.1:0/", Some(&drives_root)).is_err());

        // Symlink inside Drives pointing outside must be rejected after canonicalization
        #[cfg(unix)]
        {
            let escape_link = drives_root.join("escape");
            std::os::unix::fs::symlink(&ssh_dir, &escape_link).expect("create escape symlink");
            assert!(validate_storage_mount_target(
                &escape_link.display().to_string(),
                Some(&drives_root)
            )
            .is_err());
        }

        // Windows drive root pattern helper sanity check
        assert!(is_windows_drive_root("Z:\\"));
        assert!(is_windows_drive_root("d:/"));
        assert!(is_windows_drive_root("E:"));
        assert!(!is_windows_drive_root("C:\\Windows"));
        assert!(!is_windows_drive_root("\\\\server\\share"));
        assert!(!is_windows_drive_root("1:\\"));

        let _ = std::fs::remove_dir_all(&base);
    }
}
