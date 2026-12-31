//! Execution logic for every `tailcable` CLI subcommand.

use std::path::Path;
use std::process::ExitCode;

use anyhow::{bail, Context, Result};
use serde::Serialize;
use tailcable_daemon::{
    create_and_start_transport_for_config, DaemonError, IpcClient, IpcEndpoint, IpcRequest,
    IpcResponse, LanDiscoveredPeer, LocalUsbDeviceInfo, OutgoingLanPairInfo, PairedLanPeer,
    PendingLanPairRequest, TailCableConfig, TailCableDaemon, TransportMode,
};
use tailcable_net::NetError;
use tailcable_proto::{AccessPolicy, ShareMode};
use tailcable_sys::{default_topology_provider, run_doctor, DoctorStatus};
use tracing::{info, warn};

use crate::cli::{
    parse_port_spec, parse_remote_target, parse_vid_pid, resolve_ipc_endpoint, AttachArgs, Cli,
    Commands, DetachArgs, ExecArgs, FastpathArgs, LanArgs, LanCommands, RemoteArgs, RemoteCommands,
    ShareArgs, UnshareArgs, UpArgs, VmArgs,
};
#[cfg(target_os = "macos")]
use crate::cli::{FastpathCommands, VmCommands};
use crate::output::{
    print_attachment_line, print_doctor_human, print_json, print_lan_code_human,
    print_lan_discover_human, print_lan_paired_human, print_lan_pending_human,
    print_local_devices_human, print_peers_human, print_shared_slot_line, print_status_human,
};

/// Loads `TailCableConfig` from `--config` if specified, otherwise returns defaults.
pub fn load_config(config_path: Option<&Path>) -> Result<TailCableConfig> {
    match config_path {
        Some(path) => TailCableConfig::load_or_default(path)
            .with_context(|| format!("failed to load config from {}", path.display())),
        None => Ok(TailCableConfig::default()),
    }
}

/// Top-level command dispatcher returning a process [`ExitCode`].
pub async fn execute(cli: Cli) -> Result<ExitCode> {
    let config = load_config(cli.config.as_deref())?;
    let endpoint = resolve_ipc_endpoint(cli.ipc.as_deref(), &config)?;

    match cli.command {
        Commands::Up(args) => {
            run_up(config, args, cli.ipc.as_deref(), cli.json).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Down => {
            run_down(&endpoint, cli.json).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Status => {
            run_status(&endpoint, cli.json).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Peers => {
            run_peers(&endpoint, cli.json).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::List => {
            run_list(&endpoint, cli.json).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Share(args) => {
            run_share(&endpoint, args, cli.json).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Unshare(args) => {
            run_unshare(&endpoint, args, cli.json).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Remote(args) => {
            run_remote(&endpoint, args, cli.json).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Attach(args) => {
            run_attach(&endpoint, args, cli.json).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Detach(args) => {
            run_detach(&endpoint, args, cli.json).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Lan(args) => {
            run_lan(&endpoint, args, cli.json).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Vm(args) => {
            run_vm(args, cli.json).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Exec(args) => run_exec(args).await,
        Commands::Fastpath(args) => {
            run_fastpath(args).await?;
            Ok(ExitCode::SUCCESS)
        }
        Commands::Doctor => Ok(run_doctor_cmd(cli.json)?),
    }
}

/// Applies `tailcable up` CLI overrides onto a base [`TailCableConfig`].
pub fn apply_up_overrides(mut cfg: TailCableConfig, args: &UpArgs) -> TailCableConfig {
    if let Some(hostname) = &args.hostname {
        cfg.hostname = hostname.clone();
    }
    if let Some(state_dir) = &args.state_dir {
        cfg.state_dir = state_dir.clone();
    }
    if let Some(mode) = args.mode {
        cfg.mode = mode.into();
    }
    if let Some(auth_key) = &args.auth_key {
        if !auth_key.trim().is_empty() {
            cfg.auth_key = Some(auth_key.clone());
        }
    }
    if let Some(control_url) = &args.control_url {
        cfg.control_url = Some(control_url.clone());
    }
    if args.ephemeral {
        cfg.ephemeral = true;
    }
    if let Some(port) = args.control_port {
        cfg.control_port = port;
    }
    if let Some(port) = args.data_port {
        cfg.data_port = port;
    }
    if let Some(port) = args.lan_discovery_port {
        cfg.lan_discovery_port = port;
    }
    if let Some(port) = args.lan_pair_port {
        cfg.lan_pair_port = port;
    }
    cfg
}

/// Structured `--json` startup output emitted by `tailcable up`.
#[derive(Debug, Serialize)]
pub struct UpStartedInfo<'a> {
    pub status: &'static str,
    pub online: bool,
    pub mode: TransportMode,
    pub hostname: &'a str,
    pub tailnet_ips: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<&'a str>,
    pub control_port: u16,
    pub data_port: u16,
    pub lan_discovery_port: u16,
    pub lan_pair_port: u16,
    pub ipc: String,
}

/// Builds the structured startup payload for `tailcable up --json`.
pub fn build_up_started_info<'a>(
    node_info: &'a tailcable_net::MeshNodeInfo,
    cfg: &TailCableConfig,
    endpoint: &IpcEndpoint,
) -> UpStartedInfo<'a> {
    let status = if node_info.online {
        "running"
    } else if node_info.auth_url.is_some() {
        "needs_login"
    } else {
        "starting"
    };
    UpStartedInfo {
        status,
        online: node_info.online,
        mode: cfg.mode,
        hostname: &node_info.hostname,
        tailnet_ips: node_info
            .tailnet_ips
            .iter()
            .map(ToString::to_string)
            .collect(),
        auth_url: node_info.auth_url.as_deref(),
        control_port: cfg.control_port,
        data_port: cfg.data_port,
        lan_discovery_port: cfg.lan_discovery_port,
        lan_pair_port: cfg.lan_pair_port,
        ipc: format!("{endpoint:?}"),
    }
}

async fn run_up(
    base_config: TailCableConfig,
    args: UpArgs,
    ipc_override: Option<&str>,
    as_json: bool,
) -> Result<()> {
    let cfg = apply_up_overrides(base_config, &args);
    cfg.validate()?;
    let endpoint = resolve_ipc_endpoint(ipc_override, &cfg)?;

    info!(
        hostname = %cfg.hostname,
        mode = ?cfg.mode,
        state_dir = %cfg.state_dir.display(),
        control_url = cfg.control_url.as_deref().unwrap_or("https://controlplane.tailscale.com"),
        "starting TailCable transport"
    );

    let (built, node_info) = match create_and_start_transport_for_config(&cfg).await {
        Ok(started) => started,
        Err(DaemonError::Net(NetError::AuthRequired { auth_url })) => {
            if as_json {
                #[derive(Serialize)]
                struct AuthPrompt<'a> {
                    status: &'static str,
                    auth_url: &'a str,
                }
                print_json(&AuthPrompt {
                    status: "auth_required",
                    auth_url: &auth_url,
                })?;
            } else {
                println!("============================================================");
                println!("TailCable Interactive Login Required");
                println!("Open the URL below in your browser to authenticate this node:");
                println!();
                println!("  {auth_url}");
                println!();
                println!("Complete login in your browser, then re-run `tailcable up`.");
                println!(
                    "Tip: for headless login, pass `--auth-key tskey-...` or set `TS_AUTHKEY`."
                );
                println!(
                    "Tip: for zero-login local Wi-Fi/Ethernet use, run `tailcable up --mode lan`."
                );
                println!("============================================================");
            }
            return Ok(());
        }
        Err(err) => return Err(err).context("failed to start TailCable transport"),
    };

    let transport = built.transport.clone();
    let daemon = TailCableDaemon::with_built_transport(cfg.clone(), built)?;
    daemon.enable_live_runtime(!args.no_vhci);
    let services = daemon
        .start_live_services(endpoint.clone())
        .await
        .context("failed to start TailCable daemon services")?;

    let ips = node_info
        .tailnet_ips
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");

    if as_json {
        print_json(&build_up_started_info(&node_info, &cfg, &endpoint))?;
    } else {
        if let Some(auth_url) = &node_info.auth_url {
            println!("============================================================");
            println!("TailCable Interactive Login Required (Tailscale)");
            println!("Open this URL in your browser to authenticate this node:");
            println!();
            println!("  {auth_url}");
            println!();
            println!("Tip: for headless login, pass `--auth-key tskey-...` or set `TS_AUTHKEY`.");
            if cfg.mode == TransportMode::Hybrid {
                println!("Note: LAN discovery & pairing are already active while Tailscale awaits login.");
            }
            println!("============================================================");
        }
        let mode_label = match cfg.mode {
            TransportMode::Lan => "lan",
            TransportMode::Tailscale => "tailscale",
            TransportMode::Hybrid => "hybrid",
        };
        println!(
            "TailCable daemon is {}!",
            if node_info.online {
                "running"
            } else {
                "running (awaiting Tailnet login)"
            }
        );
        println!("  Mode         : {mode_label}");
        println!("  Hostname     : {}", node_info.hostname);
        println!(
            "  Node IP(s)   : {}",
            if ips.is_empty() { "<pending>" } else { &ips }
        );
        if let Some(dns) = &node_info.dns_name {
            println!("  MagicDNS     : {dns}");
        }
        println!("  Control Port : :{}", cfg.control_port);
        println!("  Data Port    : :{}", cfg.data_port);
        if cfg.mode != TransportMode::Tailscale {
            println!(
                "  LAN Pairing  : :{} (UDP discovery: {})",
                cfg.lan_pair_port,
                if cfg.lan_discovery_port == 0 {
                    "disabled".to_string()
                } else {
                    format!(":{}", cfg.lan_discovery_port)
                }
            );
        }
        println!("  Local IPC    : {endpoint:?}");
        println!("Press Ctrl-C to stop.");
    }

    let mut ipc_shutdown = daemon.shutdown_signal();
    wait_for_shutdown_signal(&mut ipc_shutdown).await;

    info!("shutting down TailCable daemon gracefully");
    services.shutdown().await;
    if let Err(err) = transport.shutdown().await {
        warn!("mesh transport shutdown returned warning: {err}");
    }
    Ok(())
}

async fn wait_for_shutdown_signal(ipc_shutdown: &mut tokio::sync::watch::Receiver<bool>) {
    let wait_ipc = async {
        if *ipc_shutdown.borrow() {
            return;
        }
        while ipc_shutdown.changed().await.is_ok() {
            if *ipc_shutdown.borrow() {
                return;
            }
        }
    };

    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
            _ = wait_ipc => {}
        }
    }

    #[cfg(not(unix))]
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = wait_ipc => {}
        }
    }
}

/// Calls the local daemon IPC endpoint and unwraps protocol-level `IpcResponse::Error`.
pub async fn call_daemon(endpoint: &IpcEndpoint, request: IpcRequest) -> Result<IpcResponse> {
    let response = IpcClient::call(endpoint, request).await.with_context(|| {
        format!(
            "failed to connect to local TailCable daemon at {endpoint:?} (is `tailcable up` running?)"
        )
    })?;
    if let IpcResponse::Error { message } = response {
        bail!("daemon error: {message}");
    }
    Ok(response)
}

pub async fn run_down(endpoint: &IpcEndpoint, as_json: bool) -> Result<()> {
    let resp = call_daemon(endpoint, IpcRequest::Shutdown).await?;
    if as_json {
        print_json(&resp)?;
    } else {
        println!("TailCable daemon shutdown requested.");
    }
    Ok(())
}

pub async fn run_status(endpoint: &IpcEndpoint, as_json: bool) -> Result<()> {
    let resp = call_daemon(endpoint, IpcRequest::Status).await?;
    match resp {
        IpcResponse::Status {
            mesh,
            shared_slots,
            attachments,
        } => {
            if as_json {
                #[derive(Serialize)]
                struct StatusOut<'a> {
                    mesh: &'a tailcable_net::MeshStatus,
                    shared_slots: &'a [tailcable_proto::SharedSlotInfo],
                    attachments: &'a [tailcable_daemon::LocalAttachmentInfo],
                }
                print_json(&StatusOut {
                    mesh: &mesh,
                    shared_slots: &shared_slots,
                    attachments: &attachments,
                })?;
            } else {
                print_status_human(&mesh, &shared_slots, &attachments);
            }
            Ok(())
        }
        other => bail!("unexpected IPC response for status: {other:?}"),
    }
}

pub async fn run_peers(endpoint: &IpcEndpoint, as_json: bool) -> Result<()> {
    let resp = call_daemon(endpoint, IpcRequest::Peers).await?;
    match resp {
        IpcResponse::Peers { peers } => {
            if as_json {
                print_json(&peers)?;
            } else {
                print_peers_human(&peers);
            }
            Ok(())
        }
        other => bail!("unexpected IPC response for peers: {other:?}"),
    }
}

/// Lists local USB devices via the running daemon IPC, automatically falling back
/// to direct OS `TopologyProvider` enumeration when the daemon isn't running.
pub async fn run_list(endpoint: &IpcEndpoint, as_json: bool) -> Result<()> {
    let (devices, from_daemon) = match IpcClient::call(endpoint, IpcRequest::ListLocal).await {
        Ok(IpcResponse::LocalDevices { devices }) => (devices, true),
        Ok(IpcResponse::Error { message }) => bail!("daemon error: {message}"),
        Ok(other) => bail!("unexpected IPC response for list: {other:?}"),
        Err(_) => {
            let provider = default_topology_provider();
            let raw = provider
                .list_devices()
                .context("failed to enumerate local USB devices via OS topology")?;
            let mapped = raw
                .into_iter()
                .map(|dev| {
                    let slot = provider.resolve_physical_slot(&dev);
                    LocalUsbDeviceInfo {
                        busid: dev.busid,
                        slot,
                        device: dev.summary,
                        shared: false,
                    }
                })
                .collect();
            (mapped, false)
        }
    };

    if as_json {
        print_json(&devices)?;
    } else {
        print_local_devices_human(&devices, from_daemon);
    }
    Ok(())
}

/// Builds an [`IpcRequest::Share`] from parsed [`ShareArgs`].
pub fn build_share_request(args: &ShareArgs) -> Result<IpcRequest> {
    let (default_slot_id, share_mode) = if let Some(port_spec) = &args.port {
        let slot = parse_port_spec(port_spec)?;
        (slot.canonical_id(), ShareMode::PortSticky(slot))
    } else if let Some(dev_spec) = &args.device {
        let (vid, pid) = parse_vid_pid(dev_spec)?;
        let default_id = match &args.serial {
            Some(sn) => format!("dev-{vid:04x}-{pid:04x}-{sn}"),
            None => format!("dev-{vid:04x}-{pid:04x}"),
        };
        (
            default_id,
            ShareMode::DeviceMatch {
                vid,
                pid,
                serial: args.serial.clone(),
            },
        )
    } else {
        bail!("either --port or --device must be provided");
    };

    let slot_id = args.slot_id.clone().unwrap_or(default_slot_id);
    let allow_peers = args
        .allow
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let allow_tags = args
        .allow_tags
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let policy = AccessPolicy {
        allow_peers,
        allow_tags,
        exclusive: !args.non_exclusive,
    };

    Ok(IpcRequest::Share {
        slot_id,
        share_mode,
        policy,
    })
}

pub async fn run_share(endpoint: &IpcEndpoint, args: ShareArgs, as_json: bool) -> Result<()> {
    let req = build_share_request(&args)?;
    let resp = call_daemon(endpoint, req).await?;
    match resp {
        IpcResponse::Shared { slot } => {
            if as_json {
                print_json(&slot)?;
            } else {
                println!("Shared slot registered:");
                print_shared_slot_line(&slot);
            }
            Ok(())
        }
        other => bail!("unexpected IPC response for share: {other:?}"),
    }
}

pub async fn run_unshare(endpoint: &IpcEndpoint, args: UnshareArgs, as_json: bool) -> Result<()> {
    let resp = call_daemon(
        endpoint,
        IpcRequest::Unshare {
            slot_id: args.slot_id,
        },
    )
    .await?;
    match resp {
        IpcResponse::Unshared { slot_id } => {
            if as_json {
                print_json(&serde_json::json!({ "unshared": slot_id }))?;
            } else {
                println!("Stopped sharing slot '{slot_id}'.");
            }
            Ok(())
        }
        other => bail!("unexpected IPC response for unshare: {other:?}"),
    }
}

pub async fn run_remote(endpoint: &IpcEndpoint, args: RemoteArgs, as_json: bool) -> Result<()> {
    match args.command {
        RemoteCommands::List { peer, port } => {
            let resp = call_daemon(
                endpoint,
                IpcRequest::RemoteList {
                    peer_addr: peer,
                    control_port: port,
                },
            )
            .await?;
            match resp {
                IpcResponse::RemoteSlots { peer_addr, slots } => {
                    if as_json {
                        print_json(&slots)?;
                    } else {
                        println!("Remote Shared Slots on '{peer_addr}' ({}):", slots.len());
                        if slots.is_empty() {
                            println!("  (none)");
                        } else {
                            for slot in &slots {
                                print_shared_slot_line(slot);
                            }
                        }
                    }
                    Ok(())
                }
                other => bail!("unexpected IPC response for remote list: {other:?}"),
            }
        }
    }
}

pub async fn run_attach(endpoint: &IpcEndpoint, args: AttachArgs, as_json: bool) -> Result<()> {
    let (peer_addr, slot_id) = parse_remote_target(&args.target)?;
    let resp = call_daemon(
        endpoint,
        IpcRequest::Attach {
            peer_addr,
            slot_id,
            sticky: args.sticky_enabled(),
            control_port: args.control_port,
        },
    )
    .await?;
    match resp {
        IpcResponse::Attached { attachment } => {
            if as_json {
                print_json(&attachment)?;
            } else {
                println!("Remote USB slot attached:");
                print_attachment_line(&attachment);
            }
            Ok(())
        }
        other => bail!("unexpected IPC response for attach: {other:?}"),
    }
}

pub async fn run_detach(endpoint: &IpcEndpoint, args: DetachArgs, as_json: bool) -> Result<()> {
    let resp = call_daemon(
        endpoint,
        IpcRequest::Detach {
            attachment_id: args.attachment_id,
        },
    )
    .await?;
    match resp {
        IpcResponse::Detached { attachment_id } => {
            if as_json {
                print_json(&serde_json::json!({ "detached": attachment_id }))?;
            } else {
                println!("Detached remote USB attachment '{attachment_id}'.");
            }
            Ok(())
        }
        other => bail!("unexpected IPC response for detach: {other:?}"),
    }
}

pub async fn run_lan(endpoint: &IpcEndpoint, args: LanArgs, as_json: bool) -> Result<()> {
    match args.command {
        LanCommands::Discover => {
            let resp = call_daemon(endpoint, IpcRequest::LanDiscover).await?;
            match resp {
                IpcResponse::LanDiscovered {
                    peers,
                    local_ips,
                    pair_port,
                    pending_requests,
                    paired_peers,
                } => {
                    if as_json {
                        #[derive(Serialize)]
                        struct LanDiscoverOut<'a> {
                            peers: &'a [LanDiscoveredPeer],
                            local_ips: &'a [std::net::IpAddr],
                            pair_port: u16,
                            pending_requests: &'a [PendingLanPairRequest],
                            paired_peers: &'a [PairedLanPeer],
                        }
                        print_json(&LanDiscoverOut {
                            peers: &peers,
                            local_ips: &local_ips,
                            pair_port,
                            pending_requests: &pending_requests,
                            paired_peers: &paired_peers,
                        })?;
                    } else {
                        print_lan_discover_human(
                            &peers,
                            &local_ips,
                            pair_port,
                            &pending_requests,
                            &paired_peers,
                        );
                    }
                    Ok(())
                }
                other => bail!("unexpected IPC response for lan discover: {other:?}"),
            }
        }
        LanCommands::Pending => {
            let resp = call_daemon(endpoint, IpcRequest::LanPendingPairs).await?;
            match resp {
                IpcResponse::LanPendingPairs { requests, outgoing } => {
                    if as_json {
                        #[derive(Serialize)]
                        struct LanPendingOut<'a> {
                            requests: &'a [PendingLanPairRequest],
                            #[serde(skip_serializing_if = "Option::is_none")]
                            outgoing: Option<&'a OutgoingLanPairInfo>,
                        }
                        print_json(&LanPendingOut {
                            requests: &requests,
                            outgoing: outgoing.as_ref(),
                        })?;
                    } else {
                        print_lan_pending_human(&requests, outgoing.as_ref());
                    }
                    Ok(())
                }
                other => bail!("unexpected IPC response for lan pending: {other:?}"),
            }
        }
        LanCommands::Request { target } => {
            let resp = call_daemon(endpoint, IpcRequest::LanRequestPair { target }).await?;
            match resp {
                IpcResponse::LanPaired { peer } => {
                    if as_json {
                        print_json(&peer)?;
                    } else {
                        print_lan_paired_human(&peer);
                    }
                    Ok(())
                }
                other => bail!("unexpected IPC response for lan request: {other:?}"),
            }
        }
        LanCommands::Approve { request_id } => {
            let resp = call_daemon(endpoint, IpcRequest::LanApprovePair { request_id }).await?;
            match resp {
                IpcResponse::LanPaired { peer } => {
                    if as_json {
                        print_json(&peer)?;
                    } else {
                        print_lan_paired_human(&peer);
                    }
                    Ok(())
                }
                other => bail!("unexpected IPC response for lan approve: {other:?}"),
            }
        }
        LanCommands::Reject { request_id } => {
            let resp = call_daemon(endpoint, IpcRequest::LanRejectPair { request_id }).await?;
            match resp {
                IpcResponse::LanPairRejected { request_id } => {
                    if as_json {
                        print_json(&serde_json::json!({ "rejected": request_id }))?;
                    } else {
                        println!("Rejected LAN pairing request '{request_id}'.");
                    }
                    Ok(())
                }
                other => bail!("unexpected IPC response for lan reject: {other:?}"),
            }
        }
        LanCommands::Code => {
            let resp = call_daemon(endpoint, IpcRequest::LanGenerateCode).await?;
            match resp {
                IpcResponse::LanPairingCode(code) => {
                    if as_json {
                        print_json(&code)?;
                    } else {
                        print_lan_code_human(&code);
                    }
                    Ok(())
                }
                other => bail!("unexpected IPC response for lan code: {other:?}"),
            }
        }
        LanCommands::Pair { target, code } => {
            let resp = call_daemon(endpoint, IpcRequest::LanPair { target, code }).await?;
            match resp {
                IpcResponse::LanPaired { peer } => {
                    if as_json {
                        print_json(&peer)?;
                    } else {
                        print_lan_paired_human(&peer);
                    }
                    Ok(())
                }
                other => bail!("unexpected IPC response for lan pair: {other:?}"),
            }
        }
        LanCommands::Unpair { node_id } => {
            let resp = call_daemon(endpoint, IpcRequest::LanUnpair { node_id }).await?;
            match resp {
                IpcResponse::LanUnpaired { node_id } => {
                    if as_json {
                        print_json(&serde_json::json!({ "unpaired": node_id }))?;
                    } else {
                        println!("Unpaired LAN peer '{node_id}'.");
                    }
                    Ok(())
                }
                other => bail!("unexpected IPC response for lan unpair: {other:?}"),
            }
        }
    }
}

#[cfg(target_os = "macos")]
async fn run_vm(args: VmArgs, as_json: bool) -> Result<()> {
    use tailcable_sys::macos_vm::{MicroVmManager, VmConfig};

    let mut cfg = VmConfig::default();
    if let Some(rt) = args.runtime {
        cfg.runtime = Some(rt.into());
    }
    if let Some(workdir) = args.workdir {
        cfg.work_dir = workdir;
    }

    match args.command {
        VmCommands::Up { cpus, memory } => {
            if let Some(c) = cpus {
                cfg.cpus = c;
            }
            if let Some(m) = memory {
                cfg.memory_mib = m;
            }
            let mgr = MicroVmManager::new(cfg);
            let status = mgr.vm_start().await?;
            if as_json {
                print_json(&status)?;
            } else {
                println!("macOS Micro-VM started: {status:?}");
            }
        }
        VmCommands::Stop => {
            let mgr = MicroVmManager::new(cfg);
            mgr.vm_stop().await?;
            if as_json {
                print_json(&serde_json::json!({ "state": "stopped" }))?;
            } else {
                println!("macOS Micro-VM stopped.");
            }
        }
        VmCommands::Status => {
            let mgr = MicroVmManager::new(cfg);
            let status = mgr.vm_status().await?;
            if as_json {
                print_json(&status)?;
            } else {
                println!("macOS Micro-VM status: {status:?}");
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn run_vm(_args: VmArgs, _as_json: bool) -> Result<()> {
    bail!(
        "`tailcable vm` is only required on macOS (Linux uses native kernel `vhci_hcd`; Windows uses signed `usbip-win2`)."
    )
}

#[cfg(target_os = "macos")]
async fn run_exec(args: ExecArgs) -> Result<ExitCode> {
    use std::io::Write as _;
    use tailcable_sys::macos_vm::{MicroVmManager, VmConfig};

    let mut cfg = VmConfig::default();
    if let Some(rt) = args.runtime {
        cfg.runtime = Some(rt.into());
    }
    if let Some(workdir) = args.workdir {
        cfg.work_dir = workdir;
    }

    let mgr = MicroVmManager::new(cfg);
    let out = mgr.exec_in_vm(&args.command).await?;
    std::io::stdout().write_all(out.stdout.as_bytes())?;
    std::io::stderr().write_all(out.stderr.as_bytes())?;
    let code = u8::try_from(out.exit_code).unwrap_or(1);
    Ok(ExitCode::from(code))
}

#[cfg(not(target_os = "macos"))]
async fn run_exec(_args: ExecArgs) -> Result<ExitCode> {
    bail!(
        "`tailcable exec` is only required on macOS Micro-VM clients; on Linux and Windows run `adb` / `fastboot` / `esptool` directly in your local shell."
    )
}

#[cfg(target_os = "macos")]
async fn run_fastpath(args: FastpathArgs) -> Result<()> {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use tailcable_sys::macos_fastpath::{
        AdbForwardConfig, AdbTcpForwarder, SerialPtyConfig, SerialPtyFastPath,
    };

    match args.command {
        FastpathCommands::Serial {
            slot,
            remote,
            symlink,
        } => {
            let pty = SerialPtyFastPath::start(SerialPtyConfig {
                slot_name: slot,
                remote_tcp_addr: remote,
                symlink_path: symlink,
            })
            .await?;
            println!(
                "Zero-VM UART serial PTY ready: {} (slave: {}) <-> {}",
                pty.symlink_path().display(),
                pty.slave_device_path().display(),
                pty.remote_tcp_addr()
            );
            println!("Press Ctrl-C to stop.");
            let (_tx, mut dummy_rx) = tokio::sync::watch::channel(false);
            wait_for_shutdown_signal(&mut dummy_rx).await;
            pty.stop().await;
            println!("Serial PTY fast-path stopped.");
        }
        FastpathCommands::Adb { listen, remote } => {
            let listen_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), listen);
            let fwd = AdbTcpForwarder::start(AdbForwardConfig {
                listen_addr,
                target_addr: remote,
            })
            .await?;
            println!(
                "Zero-VM ADB TCP forwarder listening on {} <-> {}",
                fwd.local_addr(),
                fwd.target_addr()
            );
            println!("Connect with: adb connect {}", fwd.local_addr());
            println!("Press Ctrl-C to stop.");
            let (_tx, mut dummy_rx) = tokio::sync::watch::channel(false);
            wait_for_shutdown_signal(&mut dummy_rx).await;
            fwd.stop().await;
            println!("ADB fast-path forwarder stopped.");
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn run_fastpath(_args: FastpathArgs) -> Result<()> {
    bail!(
        "`tailcable fastpath` is designed for zero-VM macOS clients; on Linux/Windows use native `tailcable attach`."
    )
}

fn run_doctor_cmd(as_json: bool) -> Result<ExitCode> {
    let reports = run_doctor();
    if as_json {
        print_json(&reports)?;
    } else {
        print_doctor_human(&reports);
    }
    let has_required_fail = reports
        .iter()
        .any(|r| !r.optional && r.status == DoctorStatus::Fail);
    if has_required_fail {
        Ok(ExitCode::from(1))
    } else {
        Ok(ExitCode::SUCCESS)
    }
}
