use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};

/// Raw status JSON returned by `tc_tsnet_status_json`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RawTsnetStatus {
    pub backend_state: String,
    #[serde(default)]
    pub auth_url: String,
    #[serde(default)]
    pub magic_dns_suffix: String,
    #[serde(default)]
    pub tailscale_ips: Vec<String>,
    #[serde(default)]
    pub self_node: Option<RawPeerStatus>,
    #[serde(default)]
    pub peers: Vec<RawPeerStatus>,
    #[serde(default)]
    pub health: Vec<String>,
}

/// We alias `self` in JSON because `self` is a Rust keyword.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct WireTsnetStatus {
    pub backend_state: String,
    #[serde(default)]
    pub auth_url: String,
    #[serde(default)]
    pub magic_dns_suffix: String,
    #[serde(default)]
    pub tailscale_ips: Vec<String>,
    #[serde(rename = "self", default)]
    pub self_node: Option<RawPeerStatus>,
    #[serde(default)]
    pub peers: Vec<RawPeerStatus>,
    #[serde(default)]
    pub health: Vec<String>,
}

impl From<WireTsnetStatus> for RawTsnetStatus {
    fn from(w: WireTsnetStatus) -> Self {
        Self {
            backend_state: w.backend_state,
            auth_url: w.auth_url,
            magic_dns_suffix: w.magic_dns_suffix,
            tailscale_ips: w.tailscale_ips,
            self_node: w.self_node,
            peers: w.peers,
            health: w.health,
        }
    }
}

/// Peer entry inside `tc_tsnet_status_json`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RawPeerStatus {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub host_name: String,
    #[serde(default)]
    pub dns_name: String,
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub user_login: String,
    #[serde(default)]
    pub tailscale_ips: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub active: bool,
    /// Non-empty `ip:port` when peer has an established Direct P2P UDP path.
    #[serde(default)]
    pub cur_addr: String,
    /// DERP region code (e.g. `"hkg"`, `"sin"`) when relayed or as home DERP.
    #[serde(default)]
    pub relay: String,
    #[serde(default)]
    pub peer_relay: String,
}

/// Observed path classification derived from `RawPeerStatus` or `RawPingResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectedLinkPath {
    Direct(SocketAddr),
    DerpRelay(String),
    Unknown,
}

impl RawPeerStatus {
    /// Parses all valid IP addresses from `tailscale_ips`.
    pub fn parsed_ips(&self) -> Vec<IpAddr> {
        self.tailscale_ips
            .iter()
            .filter_map(|s| s.parse::<IpAddr>().ok())
            .collect()
    }

    /// Detects whether this peer is currently reached via Direct P2P or DERP relay.
    ///
    /// Tailscale populates `cur_addr` (`ip:port`) when direct UDP communication is
    /// established, and `relay` (DERP region code) when traffic is relayed.
    pub fn detected_link_path(&self) -> DetectedLinkPath {
        if !self.cur_addr.is_empty() {
            if let Ok(addr) = self.cur_addr.parse::<SocketAddr>() {
                return DetectedLinkPath::Direct(addr);
            }
        }
        if !self.peer_relay.is_empty() {
            return DetectedLinkPath::DerpRelay(format!("peer-relay:{}", self.peer_relay));
        }
        if !self.relay.is_empty() {
            return DetectedLinkPath::DerpRelay(self.relay.clone());
        }
        DetectedLinkPath::Unknown
    }
}

/// Raw ping JSON returned by `tc_tsnet_ping_json`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct RawPingResult {
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub node_ip: String,
    #[serde(default)]
    pub node_name: String,
    #[serde(default)]
    pub latency_ms: f64,
    #[serde(default)]
    pub endpoint: String,
    #[serde(default)]
    pub peer_relay: String,
    #[serde(default)]
    pub derp_region_id: i32,
    #[serde(default)]
    pub derp_region_code: String,
    #[serde(default)]
    pub is_direct: bool,
}

impl RawPingResult {
    /// Classifies the ping response as Direct P2P or DERP Relay.
    pub fn detected_link_path(&self) -> DetectedLinkPath {
        if self.is_direct
            || (!self.endpoint.is_empty() && self.derp_region_id == 0 && self.peer_relay.is_empty())
        {
            if let Ok(addr) = self.endpoint.parse::<SocketAddr>() {
                return DetectedLinkPath::Direct(addr);
            }
        }
        if !self.derp_region_code.is_empty() {
            return DetectedLinkPath::DerpRelay(self.derp_region_code.clone());
        }
        if self.derp_region_id > 0 {
            return DetectedLinkPath::DerpRelay(format!("derp-{}", self.derp_region_id));
        }
        if !self.peer_relay.is_empty() {
            return DetectedLinkPath::DerpRelay(format!("peer-relay:{}", self.peer_relay));
        }
        DetectedLinkPath::Unknown
    }
}

/// Raw WhoIs JSON returned by `tc_tsnet_whois_json`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RawWhoIs {
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub host_name: String,
    #[serde(default)]
    pub dns_name: String,
    #[serde(default)]
    pub login_name: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub ip: String,
    #[serde(default)]
    pub tailscale_ips: Vec<String>,
}

/// Parses JSON output from `tc_tsnet_status_json`.
pub fn parse_status_json(raw: &str) -> Result<RawTsnetStatus, serde_json::Error> {
    let wire: WireTsnetStatus = serde_json::from_str(raw)?;
    Ok(wire.into())
}

/// Parses JSON output from `tc_tsnet_ping_json`.
pub fn parse_ping_json(raw: &str) -> Result<RawPingResult, serde_json::Error> {
    serde_json::from_str(raw)
}

/// Parses JSON output from `tc_tsnet_whois_json`.
pub fn parse_whois_json(raw: &str) -> Result<RawWhoIs, serde_json::Error> {
    serde_json::from_str(raw)
}
