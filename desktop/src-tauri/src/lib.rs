//! Tauri v2 entry library configuring native macOS frosted glass vibrancy
//! (`window-vibrancy`) and registering typed commands for the TailCable CLI.

mod bridge;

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
    let res = state.run_cli(&app, args, 10).await?;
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
    state.stop_managed_daemon().await;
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
            state.kill_managed_daemon_sync();
            state.kill_managed_fix_sync();
        }
    });
}
