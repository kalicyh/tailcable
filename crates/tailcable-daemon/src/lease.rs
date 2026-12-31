use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tailcable_net::PeerIdentity;
use tailcable_proto::{
    AccessPolicy, ClientCapabilities, ControlError, ControlErrorCode, FastPathKind, HostPushEvent,
    LeaseInfo, PolicyDecision, ShareMode, SharedSlotInfo, SlotState, UsbDeviceSummary,
    DEFAULT_DATA_PORT,
};
use tokio::sync::broadcast;

use crate::config::{
    DEFAULT_HEARTBEAT_INTERVAL_MS, DEFAULT_LEASE_TIMEOUT_MS, DEFAULT_REENUM_GRACE_MS,
    DEFAULT_SESSION_TOKEN_TTL_MS,
};

/// Internal lifecycle state of a managed physical slot following the
/// Port-Sticky Lease State Machine (`Idle` -> `SharedAvailable` -> `Attached`
/// <-> `Reenumerating` <-> `WaitingDevice`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotLifecycleState {
    Idle,
    SharedAvailable,
    Attached,
    Reenumerating,
    WaitingDevice,
}

impl SlotLifecycleState {
    /// Converts to the Control Plane [`SlotState`] (`None` when `Idle` / not shared).
    pub const fn to_proto_state(self) -> Option<SlotState> {
        match self {
            Self::Idle => None,
            Self::SharedAvailable => Some(SlotState::Available),
            Self::Attached => Some(SlotState::Attached),
            Self::Reenumerating => Some(SlotState::Reenumerating),
            Self::WaitingDevice => Some(SlotState::WaitingDevice),
        }
    }
}

/// Configuration parameters controlling lease timeouts, re-enumeration grace, and token TTLs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseManagerConfig {
    pub data_port: u16,
    pub lease_timeout: Duration,
    pub heartbeat_interval: Duration,
    pub reenum_grace: Duration,
    pub session_token_ttl: Duration,
}

impl Default for LeaseManagerConfig {
    fn default() -> Self {
        Self {
            data_port: DEFAULT_DATA_PORT,
            lease_timeout: Duration::from_millis(DEFAULT_LEASE_TIMEOUT_MS),
            heartbeat_interval: Duration::from_millis(DEFAULT_HEARTBEAT_INTERVAL_MS),
            reenum_grace: Duration::from_millis(DEFAULT_REENUM_GRACE_MS),
            session_token_ttl: Duration::from_millis(DEFAULT_SESSION_TOKEN_TTL_MS),
        }
    }
}

/// Targeted push notification routed by the Control Plane server to the peer
/// identified by `target_node_id`.
#[derive(Debug, Clone, PartialEq)]
pub struct LeaseNotification {
    pub target_node_id: String,
    pub event: HostPushEvent,
}

/// Snapshot of a physical USB device currently enumerated on a shared slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentUsbDevice {
    pub bus_id: String,
    pub port_chain: Vec<u8>,
    pub busid: String,
    pub summary: UsbDeviceSummary,
}

/// Successful lease acquisition result returned to the Control Plane RPC handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcquireLeaseOutcome {
    pub lease: LeaseInfo,
    pub busid: Option<String>,
    pub device: Option<UsbDeviceSummary>,
    pub session_token: Option<String>,
    pub data_port: u16,
    pub preferred_fast_path: Option<FastPathKind>,
    pub storage_volume_name: Option<String>,
}

/// Successful fast-path request grant returned to the Control Plane RPC handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastPathOutcome {
    pub slot_id: String,
    pub kind: FastPathKind,
    pub session_token: String,
    pub data_port: u16,
    pub volume_name: Option<String>,
}

/// Verified and consumed one-time data stream session token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumedSessionToken {
    pub lease_id: String,
    pub slot_id: String,
    pub busid: String,
    pub fast_path: Option<FastPathKind>,
}

/// Failure reasons returned when validating a one-time data stream `session_token`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TokenValidationError {
    #[error("session token is unknown or has already been consumed")]
    NotFoundOrUsed,
    #[error("session token has expired")]
    Expired,
    #[error("session token is bound to a different peer identity")]
    PeerMismatch,
    #[error("session token does not authorize busid '{0}'")]
    BusIdMismatch(String),
    #[error("session token fast-path mismatch: token authorizes {expected:?}, handshake requested {requested:?}")]
    FastPathMismatch {
        expected: Option<FastPathKind>,
        requested: Option<FastPathKind>,
    },
    #[error("lease associated with session token is no longer active")]
    LeaseInactive,
}

#[derive(Debug, Clone)]
struct ActiveLease {
    lease_id: String,
    holder: PeerIdentity,
    #[allow(dead_code)]
    capabilities: ClientCapabilities,
    expires_at: Instant,
    expires_at_unix_ms: u64,
}

#[derive(Debug, Clone)]
struct ManagedSlot {
    slot_id: String,
    share_mode: ShareMode,
    policy: AccessPolicy,
    state: SlotLifecycleState,
    present_device: Option<PresentUsbDevice>,
    preferred_fast_path: Option<FastPathKind>,
    storage_volume_name: Option<String>,
    leases: Vec<ActiveLease>,
    reenum_started_at: Option<Instant>,
}

#[derive(Debug, Clone)]
struct SessionTokenRecord {
    lease_id: String,
    slot_id: String,
    busid: String,
    bound_node_id: String,
    bound_tailnet_ip: IpAddr,
    fast_path: Option<FastPathKind>,
    expires_at: Instant,
}

#[derive(Debug, Default)]
struct LeaseManagerState {
    slots: HashMap<String, ManagedSlot>,
    /// Maps `lease_id` -> `slot_id` for O(1) heartbeat / release lookup.
    lease_index: HashMap<String, String>,
    /// Single-use, peer-bound, TTL-enforced session tokens.
    tokens: HashMap<String, SessionTokenRecord>,
}

/// Generates a 256-bit cryptographically random hex string using the OS CSPRNG.
fn generate_random_hex(byte_len: usize) -> String {
    let mut bytes = vec![0u8; byte_len];
    getrandom::getrandom(&mut bytes).expect("OS CSPRNG unavailable");
    let mut hex = String::with_capacity(byte_len * 2);
    const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
    for b in bytes {
        hex.push(HEX_DIGITS[(b >> 4) as usize] as char);
        hex.push(HEX_DIGITS[(b & 0x0f) as usize] as char);
    }
    hex
}

fn unix_ms_after(offset: Duration) -> u64 {
    let target = SystemTime::now() + offset;
    target
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Manages shared USB physical slots, USB2/USB3 companion-port re-enumeration tracking,
/// zero-trust WhoIs `AccessPolicy` checks, exclusive leases, heartbeat expiry, and
/// cryptographically random single-use `session_token`s.
#[derive(Debug)]
pub struct PortStickyLeaseManager {
    config: LeaseManagerConfig,
    state: Mutex<LeaseManagerState>,
    notifications: broadcast::Sender<LeaseNotification>,
}

impl PortStickyLeaseManager {
    /// Creates a new `PortStickyLeaseManager`.
    pub fn new(config: LeaseManagerConfig) -> Self {
        let (notifications, _) = broadcast::channel(256);
        Self {
            config,
            state: Mutex::new(LeaseManagerState::default()),
            notifications,
        }
    }

    /// Returns the manager's configuration.
    pub const fn config(&self) -> LeaseManagerConfig {
        self.config
    }

    /// Subscribes to live [`LeaseNotification`] events pushed by state transitions.
    pub fn subscribe(&self) -> broadcast::Receiver<LeaseNotification> {
        self.notifications.subscribe()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, LeaseManagerState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn emit_notifications(&self, notes: &[LeaseNotification]) {
        for note in notes {
            let _ = self.notifications.send(note.clone());
        }
    }

    fn to_shared_slot_info(slot: &ManagedSlot) -> SharedSlotInfo {
        SharedSlotInfo {
            slot_id: slot.slot_id.clone(),
            share_mode: slot.share_mode.clone(),
            policy: slot.policy.clone(),
            state: slot.state.to_proto_state().unwrap_or(SlotState::Available),
            busid: slot.present_device.as_ref().map(|d| d.busid.clone()),
            current_device: slot.present_device.as_ref().map(|d| d.summary.clone()),
            active_lease_holder: slot.leases.first().map(|l| l.holder.hostname.clone()),
            host_os: Some(std::env::consts::OS.to_string()),
            preferred_fast_path: slot.preferred_fast_path,
            storage_volume_name: slot.storage_volume_name.clone(),
        }
    }

    fn build_lease_info(&self, slot_id: &str, lease: &ActiveLease) -> LeaseInfo {
        LeaseInfo {
            lease_id: lease.lease_id.clone(),
            slot_id: slot_id.to_string(),
            holder_peer: lease.holder.hostname.clone(),
            expires_at_unix_ms: lease.expires_at_unix_ms,
            heartbeat_interval_ms: self.config.heartbeat_interval.as_millis() as u64,
            reenumeration_grace_ms: self.config.reenum_grace.as_millis() as u64,
        }
    }

    fn issue_token_locked(
        &self,
        state: &mut LeaseManagerState,
        lease: &ActiveLease,
        slot_id: &str,
        busid: &str,
        fast_path: Option<FastPathKind>,
        now: Instant,
    ) -> String {
        let token = generate_random_hex(32);
        state.tokens.insert(
            token.clone(),
            SessionTokenRecord {
                lease_id: lease.lease_id.clone(),
                slot_id: slot_id.to_string(),
                busid: busid.to_string(),
                bound_node_id: lease.holder.node_id.clone(),
                bound_tailnet_ip: lease.holder.tailnet_ip,
                fast_path,
                expires_at: now + self.config.session_token_ttl,
            },
        );
        token
    }

    /// Registers (or updates) a shared USB slot, moving it from `Idle` -> `SharedAvailable`.
    pub fn share_slot(
        &self,
        slot_id: impl Into<String>,
        share_mode: ShareMode,
        policy: AccessPolicy,
        initial_device: Option<PresentUsbDevice>,
    ) -> SharedSlotInfo {
        let slot_id = slot_id.into();
        let mut state = self.lock_state();
        let entry = state
            .slots
            .entry(slot_id.clone())
            .or_insert_with(|| ManagedSlot {
                slot_id: slot_id.clone(),
                share_mode: share_mode.clone(),
                policy: policy.clone(),
                state: SlotLifecycleState::SharedAvailable,
                present_device: None,
                preferred_fast_path: None,
                storage_volume_name: None,
                leases: Vec::new(),
                reenum_started_at: None,
            });
        entry.share_mode = share_mode;
        entry.policy = policy;
        if let Some(dev) = initial_device {
            entry.present_device = Some(dev);
        }
        Self::to_shared_slot_info(entry)
    }

    /// Removes a shared slot (returning to `Idle`), revoking all active leases and tokens.
    pub fn unshare_slot(
        &self,
        slot_id: &str,
        reason: impl Into<String>,
    ) -> Option<Vec<LeaseNotification>> {
        let reason = reason.into();
        let notifications = {
            let mut state = self.lock_state();
            let removed = state.slots.remove(slot_id)?;
            let mut notes = Vec::with_capacity(removed.leases.len());
            for lease in &removed.leases {
                state.lease_index.remove(&lease.lease_id);
                state.tokens.retain(|_, tok| tok.lease_id != lease.lease_id);
                notes.push(LeaseNotification {
                    target_node_id: lease.holder.node_id.clone(),
                    event: HostPushEvent::SlotRevoked {
                        lease_id: lease.lease_id.clone(),
                        slot_id: removed.slot_id.clone(),
                        reason: reason.clone(),
                    },
                });
            }
            notes
        };
        self.emit_notifications(&notifications);
        Some(notifications)
    }

    /// Returns the internal lifecycle state of `slot_id` (`SlotLifecycleState::Idle` if unshared).
    pub fn slot_lifecycle_state(&self, slot_id: &str) -> SlotLifecycleState {
        let state = self.lock_state();
        state
            .slots
            .get(slot_id)
            .map_or(SlotLifecycleState::Idle, |slot| slot.state)
    }

    /// Lists all shared slots sorted deterministically by `slot_id`.
    pub fn list_shared_slots(&self) -> Vec<SharedSlotInfo> {
        let state = self.lock_state();
        let mut slots: Vec<SharedSlotInfo> = state
            .slots
            .values()
            .map(Self::to_shared_slot_info)
            .collect();
        slots.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
        slots
    }

    /// Evaluates WhoIs [`AccessPolicy`] + exclusivity and acquires (or renews) a lease.
    pub fn acquire_lease(
        &self,
        slot_id: &str,
        peer: &PeerIdentity,
        capabilities: ClientCapabilities,
    ) -> Result<AcquireLeaseOutcome, ControlError> {
        self.acquire_lease_at(slot_id, peer, capabilities, Instant::now())
    }

    /// Deterministic clock variant of [`Self::acquire_lease`] useful for unit tests.
    pub fn acquire_lease_at(
        &self,
        slot_id: &str,
        peer: &PeerIdentity,
        capabilities: ClientCapabilities,
        now: Instant,
    ) -> Result<AcquireLeaseOutcome, ControlError> {
        let mut state = self.lock_state();
        let Some(slot) = state.slots.get_mut(slot_id) else {
            return Err(ControlError::new(
                ControlErrorCode::SlotNotFound,
                format!("shared slot '{slot_id}' does not exist"),
            ));
        };

        // 1. Zero-trust WhoIs AccessPolicy evaluation
        if let PolicyDecision::Denied { reason } =
            slot.policy
                .evaluate(&peer.hostname, &peer.node_id, &peer.user_login, &peer.tags)
        {
            return Err(ControlError::new(ControlErrorCode::Unauthorized, reason));
        }

        // Prune any leases on this slot whose heartbeat already expired before checking exclusivity.
        let mut expired_ids = Vec::new();
        slot.leases.retain(|lease| {
            if now >= lease.expires_at {
                expired_ids.push(lease.lease_id.clone());
                false
            } else {
                true
            }
        });

        // 2. Exclusivity check (authoritatively keyed by peer.node_id)
        let existing_same_peer_idx = slot
            .leases
            .iter()
            .position(|l| l.holder.node_id == peer.node_id);

        if existing_same_peer_idx.is_none() {
            let current_holder_id = slot.leases.first().map(|l| l.holder.node_id.as_str());
            if !slot
                .policy
                .can_acquire_lease(current_holder_id, &peer.node_id)
            {
                let holder_name = slot
                    .leases
                    .first()
                    .map(|l| l.holder.hostname.clone())
                    .unwrap_or_else(|| "unknown".to_string());
                for expired_id in expired_ids {
                    state.lease_index.remove(&expired_id);
                    state.tokens.retain(|_, tok| tok.lease_id != expired_id);
                }
                return Err(ControlError::new(
                    ControlErrorCode::SlotBusy,
                    format!("slot '{slot_id}' is exclusively leased by '{holder_name}'"),
                ));
            }
        }

        let expires_at = now + self.config.lease_timeout;
        let expires_at_unix_ms = unix_ms_after(self.config.lease_timeout);

        let active_lease = if let Some(idx) = existing_same_peer_idx {
            let existing = &mut slot.leases[idx];
            existing.holder = peer.clone();
            existing.capabilities = capabilities;
            existing.expires_at = expires_at;
            existing.expires_at_unix_ms = expires_at_unix_ms;
            existing.clone()
        } else {
            let lease_id = format!("lease-{}", generate_random_hex(12));
            let created = ActiveLease {
                lease_id: lease_id.clone(),
                holder: peer.clone(),
                capabilities,
                expires_at,
                expires_at_unix_ms,
            };
            slot.leases.push(created.clone());
            created
        };

        let present_snapshot = slot.present_device.clone();
        let preferred_fast_path = slot.preferred_fast_path;
        let storage_volume_name = slot.storage_volume_name.clone();
        slot.state = if present_snapshot.is_some() {
            slot.reenum_started_at = None;
            SlotLifecycleState::Attached
        } else if slot.state == SlotLifecycleState::Reenumerating {
            SlotLifecycleState::Reenumerating
        } else {
            SlotLifecycleState::WaitingDevice
        };

        let lease_info = self.build_lease_info(slot_id, &active_lease);
        for expired_id in expired_ids {
            state.lease_index.remove(&expired_id);
            state.tokens.retain(|_, tok| tok.lease_id != expired_id);
        }
        state
            .lease_index
            .insert(active_lease.lease_id.clone(), slot_id.to_string());

        let (busid, device, session_token) = if let Some(present) = present_snapshot {
            let token = self.issue_token_locked(
                &mut state,
                &active_lease,
                slot_id,
                &present.busid,
                None,
                now,
            );
            (Some(present.busid), Some(present.summary), Some(token))
        } else {
            (None, None, None)
        };

        Ok(AcquireLeaseOutcome {
            lease: lease_info,
            busid,
            device,
            session_token,
            data_port: self.config.data_port,
            preferred_fast_path,
            storage_volume_name,
        })
    }

    /// Releases an active lease held by `peer` and revokes any outstanding session tokens.
    pub fn release_lease(
        &self,
        lease_id: &str,
        peer: &PeerIdentity,
    ) -> Result<String, ControlError> {
        let mut state = self.lock_state();
        let Some(slot_id) = state.lease_index.get(lease_id).cloned() else {
            return Err(ControlError::new(
                ControlErrorCode::LeaseNotFound,
                format!("lease '{lease_id}' not found"),
            ));
        };

        let Some(slot) = state.slots.get_mut(&slot_id) else {
            state.lease_index.remove(lease_id);
            return Err(ControlError::new(
                ControlErrorCode::LeaseNotFound,
                format!("lease '{lease_id}' not found"),
            ));
        };

        let Some(pos) = slot.leases.iter().position(|l| l.lease_id == lease_id) else {
            state.lease_index.remove(lease_id);
            return Err(ControlError::new(
                ControlErrorCode::LeaseNotFound,
                format!("lease '{lease_id}' not found"),
            ));
        };

        if slot.leases[pos].holder.node_id != peer.node_id {
            return Err(ControlError::new(
                ControlErrorCode::Unauthorized,
                format!("lease '{lease_id}' is owned by another peer"),
            ));
        }

        slot.leases.remove(pos);
        if slot.leases.is_empty() {
            slot.state = SlotLifecycleState::SharedAvailable;
            slot.reenum_started_at = None;
        }
        state.lease_index.remove(lease_id);
        state.tokens.retain(|_, tok| tok.lease_id != lease_id);

        Ok(slot_id)
    }

    /// Renews an active lease's expiry timestamp on client heartbeat.
    pub fn heartbeat(&self, lease_id: &str, peer: &PeerIdentity) -> Result<u64, ControlError> {
        self.heartbeat_at(lease_id, peer, Instant::now())
    }

    /// Deterministic clock variant of [`Self::heartbeat`].
    pub fn heartbeat_at(
        &self,
        lease_id: &str,
        peer: &PeerIdentity,
        now: Instant,
    ) -> Result<u64, ControlError> {
        let mut state = self.lock_state();
        let Some(slot_id) = state.lease_index.get(lease_id).cloned() else {
            return Err(ControlError::new(
                ControlErrorCode::LeaseNotFound,
                format!("lease '{lease_id}' not found"),
            ));
        };
        let Some(slot) = state.slots.get_mut(&slot_id) else {
            return Err(ControlError::new(
                ControlErrorCode::LeaseNotFound,
                format!("lease '{lease_id}' not found"),
            ));
        };
        let Some(pos) = slot.leases.iter().position(|l| l.lease_id == lease_id) else {
            state.lease_index.remove(lease_id);
            return Err(ControlError::new(
                ControlErrorCode::LeaseNotFound,
                format!("lease '{lease_id}' not found"),
            ));
        };

        if slot.leases[pos].holder.node_id != peer.node_id {
            return Err(ControlError::new(
                ControlErrorCode::Unauthorized,
                format!("lease '{lease_id}' is owned by another peer"),
            ));
        }

        if now >= slot.leases[pos].expires_at {
            slot.leases.remove(pos);
            if slot.leases.is_empty() {
                slot.state = SlotLifecycleState::SharedAvailable;
                slot.reenum_started_at = None;
            }
            state.lease_index.remove(lease_id);
            state.tokens.retain(|_, tok| tok.lease_id != lease_id);
            return Err(ControlError::new(
                ControlErrorCode::LeaseNotFound,
                format!("lease '{lease_id}' has expired"),
            ));
        }

        let lease = &mut slot.leases[pos];
        lease.expires_at = now + self.config.lease_timeout;
        lease.expires_at_unix_ms = unix_ms_after(self.config.lease_timeout);
        Ok(lease.expires_at_unix_ms)
    }

    /// Issues a peer-bound one-time session token for a native fast-path stream (Serial / ADB).
    pub fn request_fast_path(
        &self,
        slot_id: &str,
        kind: FastPathKind,
        peer: &PeerIdentity,
    ) -> Result<FastPathOutcome, ControlError> {
        self.request_fast_path_at(slot_id, kind, peer, Instant::now())
    }

    /// Deterministic clock variant of [`Self::request_fast_path`].
    pub fn request_fast_path_at(
        &self,
        slot_id: &str,
        kind: FastPathKind,
        peer: &PeerIdentity,
        now: Instant,
    ) -> Result<FastPathOutcome, ControlError> {
        let mut state = self.lock_state();
        let Some(slot) = state.slots.get(slot_id) else {
            return Err(ControlError::new(
                ControlErrorCode::SlotNotFound,
                format!("shared slot '{slot_id}' does not exist"),
            ));
        };

        if let PolicyDecision::Denied { reason } =
            slot.policy
                .evaluate(&peer.hostname, &peer.node_id, &peer.user_login, &peer.tags)
        {
            return Err(ControlError::new(ControlErrorCode::Unauthorized, reason));
        }

        let Some(lease) = slot
            .leases
            .iter()
            .find(|l| l.holder.node_id == peer.node_id)
            .cloned()
        else {
            return Err(ControlError::new(
                ControlErrorCode::Unauthorized,
                format!(
                    "peer '{}' must acquire a lease on '{slot_id}' before requesting fast-path",
                    peer.hostname
                ),
            ));
        };

        if now >= lease.expires_at {
            return Err(ControlError::new(
                ControlErrorCode::LeaseNotFound,
                format!("lease '{}' on slot '{slot_id}' has expired", lease.lease_id),
            ));
        }

        let Some(present) = slot.present_device.clone() else {
            return Err(ControlError::new(
                ControlErrorCode::DeviceUnavailable,
                format!("no USB device is currently present in slot '{slot_id}'"),
            ));
        };
        let volume_name = if matches!(kind, FastPathKind::Storage | FastPathKind::StorageNfs) {
            slot.storage_volume_name.clone()
        } else {
            None
        };

        let session_token =
            self.issue_token_locked(&mut state, &lease, slot_id, &present.busid, Some(kind), now);

        Ok(FastPathOutcome {
            slot_id: slot_id.to_string(),
            kind,
            session_token,
            data_port: self.config.data_port,
            volume_name,
        })
    }

    /// Handles a USB hotplug arrival event, matching primary or USB2/USB3 companion ports
    /// via `PhysicalSlotId::matches_port` (or `DeviceMatch`), transitioning leased slots back
    /// to `Attached`, and pushing `HostPushEvent::SlotDeviceReady` with fresh one-time tokens.
    pub fn on_device_arrived(&self, device: PresentUsbDevice) -> Vec<LeaseNotification> {
        self.on_device_arrived_with_fast_path_at(device, None, None, Instant::now())
    }

    /// Handles a USB hotplug arrival event with optional host-recommended fast-path hints
    /// (such as [`FastPathKind::Storage`] and its volume name on macOS Mass Storage devices).
    pub fn on_device_arrived_with_fast_path(
        &self,
        device: PresentUsbDevice,
        preferred_fast_path: Option<FastPathKind>,
        storage_volume_name: Option<String>,
    ) -> Vec<LeaseNotification> {
        self.on_device_arrived_with_fast_path_at(
            device,
            preferred_fast_path,
            storage_volume_name,
            Instant::now(),
        )
    }

    /// Deterministic clock variant of [`Self::on_device_arrived`].
    pub fn on_device_arrived_at(
        &self,
        device: PresentUsbDevice,
        now: Instant,
    ) -> Vec<LeaseNotification> {
        self.on_device_arrived_with_fast_path_at(device, None, None, now)
    }

    /// Deterministic clock variant of [`Self::on_device_arrived_with_fast_path`].
    pub fn on_device_arrived_with_fast_path_at(
        &self,
        device: PresentUsbDevice,
        preferred_fast_path: Option<FastPathKind>,
        storage_volume_name: Option<String>,
        now: Instant,
    ) -> Vec<LeaseNotification> {
        let notifications = {
            let mut state = self.lock_state();
            let matching_slot_ids: Vec<String> = state
                .slots
                .values()
                .filter(|slot| {
                    slot.share_mode.matches_device(
                        &device.bus_id,
                        &device.port_chain,
                        &device.summary,
                    )
                })
                .map(|slot| slot.slot_id.clone())
                .collect();

            let mut notes = Vec::new();
            for slot_id in matching_slot_ids {
                let leases_to_notify: Vec<ActiveLease> = {
                    let Some(slot) = state.slots.get_mut(&slot_id) else {
                        continue;
                    };
                    // Defense-in-depth: for PortSticky slots, if the exact primary port is
                    // already occupied by a live device, never allow a different companion-port
                    // arrival to overwrite it while the primary device is still connected.
                    if let ShareMode::PortSticky(phys) = &slot.share_mode {
                        let incoming_is_primary =
                            device.bus_id == phys.bus_id && device.port_chain == phys.port_chain;
                        let primary_currently_present =
                            slot.present_device.as_ref().is_some_and(|cur| {
                                cur.bus_id == phys.bus_id && cur.port_chain == phys.port_chain
                            });
                        if primary_currently_present && !incoming_is_primary {
                            continue;
                        }
                    }
                    slot.present_device = Some(device.clone());
                    slot.preferred_fast_path = preferred_fast_path;
                    slot.storage_volume_name = storage_volume_name.clone();
                    if slot.leases.is_empty() {
                        slot.state = SlotLifecycleState::SharedAvailable;
                        slot.reenum_started_at = None;
                        Vec::new()
                    } else {
                        slot.state = SlotLifecycleState::Attached;
                        slot.reenum_started_at = None;
                        slot.leases.clone()
                    }
                };

                for lease in leases_to_notify {
                    let session_token = self.issue_token_locked(
                        &mut state,
                        &lease,
                        &slot_id,
                        &device.busid,
                        None,
                        now,
                    );
                    notes.push(LeaseNotification {
                        target_node_id: lease.holder.node_id.clone(),
                        event: HostPushEvent::SlotDeviceReady {
                            lease_id: lease.lease_id,
                            slot_id: slot_id.clone(),
                            busid: device.busid.clone(),
                            device: device.summary.clone(),
                            session_token,
                            data_port: self.config.data_port,
                            preferred_fast_path,
                            storage_volume_name: storage_volume_name.clone(),
                        },
                    });
                }
            }
            notes
        };

        self.emit_notifications(&notifications);
        notifications
    }

    /// Handles a USB hotplug departure event on `(bus_id, port_chain)`, transitioning active
    /// leased slots into `Reenumerating`, invalidating stale tokens for the departed device,
    /// and pushing `HostPushEvent::SlotReenumerating`.
    pub fn on_device_departed(
        &self,
        bus_id: &str,
        port_chain: &[u8],
        reason: impl Into<String>,
    ) -> Vec<LeaseNotification> {
        self.on_device_departed_at(bus_id, port_chain, reason, Instant::now())
    }

    /// Deterministic clock variant of [`Self::on_device_departed`].
    pub fn on_device_departed_at(
        &self,
        bus_id: &str,
        port_chain: &[u8],
        reason: impl Into<String>,
        now: Instant,
    ) -> Vec<LeaseNotification> {
        let reason = reason.into();
        let grace_ms = self.config.reenum_grace.as_millis() as u64;

        let notifications = {
            let mut state = self.lock_state();
            let mut departed_slots = Vec::new();

            for slot in state.slots.values_mut() {
                let matches_present = slot
                    .present_device
                    .as_ref()
                    .is_some_and(|d| d.bus_id == bus_id && d.port_chain.as_slice() == port_chain);
                let matches_slot_port = match &slot.share_mode {
                    ShareMode::PortSticky(phys) => phys.matches_port(bus_id, port_chain),
                    ShareMode::DeviceMatch { .. } => false,
                };

                if !matches_present && !matches_slot_port {
                    continue;
                }

                // Ignore spurious departure notifications when no device is present on the slot.
                let Some(departed) = slot.present_device.take() else {
                    continue;
                };
                slot.preferred_fast_path = None;
                slot.storage_volume_name = None;
                let old_busid = Some(departed.busid);
                if !slot.leases.is_empty() {
                    slot.state = SlotLifecycleState::Reenumerating;
                    slot.reenum_started_at = Some(now);
                    departed_slots.push((slot.slot_id.clone(), old_busid, slot.leases.clone()));
                } else {
                    slot.state = SlotLifecycleState::SharedAvailable;
                    slot.reenum_started_at = None;
                }
            }

            let mut notes = Vec::new();
            for (slot_id, old_busid, leases) in departed_slots {
                if let Some(old_busid) = old_busid {
                    state
                        .tokens
                        .retain(|_, tok| !(tok.slot_id == slot_id && tok.busid == old_busid));
                }
                for lease in leases {
                    notes.push(LeaseNotification {
                        target_node_id: lease.holder.node_id,
                        event: HostPushEvent::SlotReenumerating {
                            lease_id: lease.lease_id,
                            slot_id: slot_id.clone(),
                            reason: reason.clone(),
                            grace_ms,
                        },
                    });
                }
            }
            notes
        };

        self.emit_notifications(&notifications);
        notifications
    }

    /// Validates and atomically consumes a single-use, peer-bound, TTL-enforced session token
    /// without enforcing a specific [`FastPathKind`] expectation.
    pub fn consume_session_token(
        &self,
        token: &str,
        busid: &str,
        peer: &PeerIdentity,
    ) -> Result<ConsumedSessionToken, TokenValidationError> {
        self.consume_session_token_at(token, busid, peer, Instant::now())
    }

    /// Validates and atomically consumes a single-use session token, enforcing that the token's
    /// bound [`FastPathKind`] matches `requested_fast_path` (so USB/IP tokens cannot be elevated
    /// to fast-path streams and vice versa).
    pub fn consume_session_token_for(
        &self,
        token: &str,
        busid: &str,
        requested_fast_path: Option<FastPathKind>,
        peer: &PeerIdentity,
    ) -> Result<ConsumedSessionToken, TokenValidationError> {
        self.consume_session_token_for_at(token, busid, requested_fast_path, peer, Instant::now())
    }

    /// Deterministic clock variant of [`Self::consume_session_token`].
    pub fn consume_session_token_at(
        &self,
        token: &str,
        busid: &str,
        peer: &PeerIdentity,
        now: Instant,
    ) -> Result<ConsumedSessionToken, TokenValidationError> {
        self.consume_session_token_internal(token, busid, None, peer, now)
    }

    /// Deterministic clock variant of [`Self::consume_session_token_for`].
    pub fn consume_session_token_for_at(
        &self,
        token: &str,
        busid: &str,
        requested_fast_path: Option<FastPathKind>,
        peer: &PeerIdentity,
        now: Instant,
    ) -> Result<ConsumedSessionToken, TokenValidationError> {
        self.consume_session_token_internal(token, busid, Some(requested_fast_path), peer, now)
    }

    fn consume_session_token_internal(
        &self,
        token: &str,
        busid: &str,
        check_fast_path: Option<Option<FastPathKind>>,
        peer: &PeerIdentity,
        now: Instant,
    ) -> Result<ConsumedSessionToken, TokenValidationError> {
        let mut state = self.lock_state();
        let Some(record) = state.tokens.get(token).cloned() else {
            return Err(TokenValidationError::NotFoundOrUsed);
        };

        if now > record.expires_at {
            state.tokens.remove(token);
            return Err(TokenValidationError::Expired);
        }

        if record.bound_node_id != peer.node_id || record.bound_tailnet_ip != peer.tailnet_ip {
            return Err(TokenValidationError::PeerMismatch);
        }

        if record.busid != busid {
            return Err(TokenValidationError::BusIdMismatch(busid.to_string()));
        }

        if let Some(requested_fast_path) = check_fast_path {
            if record.fast_path != requested_fast_path {
                return Err(TokenValidationError::FastPathMismatch {
                    expected: record.fast_path,
                    requested: requested_fast_path,
                });
            }
        }

        // Verify the underlying lease is still active and not expired.
        let lease_active = state
            .slots
            .get(&record.slot_id)
            .and_then(|slot| slot.leases.iter().find(|l| l.lease_id == record.lease_id))
            .is_some_and(|lease| now <= lease.expires_at);

        // Consume token regardless of lease activity so it can never be replayed.
        state.tokens.remove(token);

        if !lease_active {
            return Err(TokenValidationError::LeaseInactive);
        }

        Ok(ConsumedSessionToken {
            lease_id: record.lease_id,
            slot_id: record.slot_id,
            busid: record.busid,
            fast_path: record.fast_path,
        })
    }

    /// Sweeps expired leases and tokens, transitioning timed-out `Reenumerating` slots
    /// to `WaitingDevice` while their lease remains alive, and revoking expired leases.
    pub fn sweep_expired(&self) -> Vec<LeaseNotification> {
        self.sweep_expired_at(Instant::now())
    }

    /// Deterministic clock variant of [`Self::sweep_expired`].
    pub fn sweep_expired_at(&self, now: Instant) -> Vec<LeaseNotification> {
        let notifications = {
            let mut state = self.lock_state();

            // 1. Purge expired one-time session tokens.
            state.tokens.retain(|_, tok| now <= tok.expires_at);

            // 2. Sweep expired leases and re-enumeration grace windows across all slots.
            let mut expired_lease_ids = Vec::new();
            let mut notes = Vec::new();

            for slot in state.slots.values_mut() {
                let mut retained = Vec::with_capacity(slot.leases.len());
                for lease in slot.leases.drain(..) {
                    if now >= lease.expires_at {
                        expired_lease_ids.push(lease.lease_id.clone());
                        notes.push(LeaseNotification {
                            target_node_id: lease.holder.node_id,
                            event: HostPushEvent::SlotRevoked {
                                lease_id: lease.lease_id,
                                slot_id: slot.slot_id.clone(),
                                reason: "lease heartbeat expired".to_string(),
                            },
                        });
                    } else {
                        retained.push(lease);
                    }
                }
                slot.leases = retained;

                if slot.leases.is_empty() {
                    slot.state = SlotLifecycleState::SharedAvailable;
                    slot.reenum_started_at = None;
                } else if slot.state == SlotLifecycleState::Reenumerating {
                    if let Some(started) = slot.reenum_started_at {
                        if now.saturating_duration_since(started) >= self.config.reenum_grace {
                            slot.state = SlotLifecycleState::WaitingDevice;
                            slot.reenum_started_at = None;
                        }
                    }
                }
            }

            for lease_id in expired_lease_ids {
                state.lease_index.remove(&lease_id);
                state.tokens.retain(|_, tok| tok.lease_id != lease_id);
            }

            notes
        };

        self.emit_notifications(&notifications);
        notifications
    }
}
