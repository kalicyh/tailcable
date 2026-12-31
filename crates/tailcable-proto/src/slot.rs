use std::fmt;

use serde::{Deserialize, Serialize};

use crate::usb::UsbDeviceSummary;

/// Normalizes an OS-provided USB host controller `bus_id` into a short,
/// deterministic, USB/IP-safe identifier.
///
/// - Already-short Linux/macOS numeric or hex IDs (`1..=8` ASCII hex digits,
///   e.g. `"1"`, `"01"`, `"14"`) are preserved verbatim.
/// - Long or non-alphanumeric Windows PnP location strings (e.g.
///   `"PCIROOT(0)#PCI(1400)#USBROOT(0)"`) are deterministically mapped via
///   32-bit FNV-1a to a 3–4 digit decimal ID in `100..=9999` (fits `u16`
///   for `devid`, keeps `busid` well under USB/IP's 31-char limit even at
///   max hub depth, and stays stable across reboots/hotplugs for Port-Sticky).
pub fn normalize_bus_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && trimmed.len() <= 8 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return trimmed.to_string();
    }

    let mut hash: u32 = 0x811c_9dc5;
    for &b in trimmed.as_bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    (100 + (hash % 9900)).to_string()
}

/// A single OS-reported USB bus & hub port-chain address (e.g. bus `"1"`, port chain `[2, 3]`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PortAddress {
    pub bus_id: String,
    pub port_chain: Vec<u8>,
}

impl PortAddress {
    /// Creates a new `PortAddress`.
    pub fn new(bus_id: impl Into<String>, port_chain: Vec<u8>) -> Self {
        Self {
            bus_id: bus_id.into(),
            port_chain,
        }
    }

    /// Returns `true` if `bus_id` and `port_chain` match this address exactly.
    pub fn matches(&self, bus_id: &str, port_chain: &[u8]) -> bool {
        self.bus_id == bus_id && self.port_chain.as_slice() == port_chain
    }

    /// Formats the port address in canonical USB topology notation (e.g. `"1-2.3"`).
    pub fn canonical_id(&self) -> String {
        if self.port_chain.is_empty() {
            return self.bus_id.clone();
        }
        let chain = self
            .port_chain
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(".");
        format!("{}-{chain}", self.bus_id)
    }

    /// Parses canonical USB topology notation such as `"1-2.3"` or `"pci0-1.4"`.
    pub fn parse_canonical(input: &str) -> Option<Self> {
        let trimmed = input.trim();
        let (bus_id, chain_str) = trimmed.rsplit_once('-')?;
        if bus_id.is_empty() || chain_str.is_empty() {
            return None;
        }
        let mut port_chain = Vec::new();
        for segment in chain_str.split('.') {
            if segment.is_empty() {
                return None;
            }
            port_chain.push(segment.parse::<u8>().ok()?);
        }
        Some(Self {
            bus_id: bus_id.to_string(),
            port_chain,
        })
    }
}

impl fmt::Display for PortAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical_id())
    }
}

/// Stable physical USB receptacle identifier that binds a primary `(bus_id, port_chain)`
/// together with its USB 2.0 / USB 3.0 companion peer ports.
///
/// When a mobile device reboots from ADB (USB 3.x SuperSpeed) into Fastboot or EDL
/// (USB 2.0 High-Speed), the OS enumerates it on a different root hub bus that shares
/// the same physical socket. Matching across `companion_ports` preserves the exclusive
/// slot lease seamlessly across mode transitions.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PhysicalSlotId {
    pub bus_id: String,
    pub port_chain: Vec<u8>,
    #[serde(default)]
    pub companion_ports: Vec<PortAddress>,
}

impl PhysicalSlotId {
    /// Creates a `PhysicalSlotId` with no companion ports yet.
    pub fn new(bus_id: impl Into<String>, port_chain: Vec<u8>) -> Self {
        Self {
            bus_id: bus_id.into(),
            port_chain,
            companion_ports: Vec::new(),
        }
    }

    /// Creates a `PhysicalSlotId` with an explicit list of companion ports,
    /// deduplicating entries and omitting duplicates of the primary port.
    pub fn with_companion_ports(
        bus_id: impl Into<String>,
        port_chain: Vec<u8>,
        companion_ports: Vec<PortAddress>,
    ) -> Self {
        let mut slot = Self::new(bus_id, port_chain);
        for companion in companion_ports {
            slot.add_companion_port(companion);
        }
        slot
    }

    /// Adds a companion USB2/USB3 port if it is not already the primary port or listed.
    pub fn add_companion_port(&mut self, addr: PortAddress) {
        if self.matches_port(&addr.bus_id, &addr.port_chain) {
            return;
        }
        self.companion_ports.push(addr);
    }

    /// Returns the primary `PortAddress`.
    pub fn primary_address(&self) -> PortAddress {
        PortAddress {
            bus_id: self.bus_id.clone(),
            port_chain: self.port_chain.clone(),
        }
    }

    /// Returns all port addresses belonging to this physical receptacle (primary first,
    /// followed by companion ports).
    pub fn all_addresses(&self) -> Vec<PortAddress> {
        let mut addrs = Vec::with_capacity(1 + self.companion_ports.len());
        addrs.push(self.primary_address());
        addrs.extend(self.companion_ports.iter().cloned());
        addrs
    }

    /// Returns `true` if `(bus_id, port_chain)` matches either the primary port
    /// or any companion USB2/USB3 port associated with this physical slot.
    pub fn matches_port(&self, bus_id: &str, port_chain: &[u8]) -> bool {
        if self.bus_id == bus_id && self.port_chain.as_slice() == port_chain {
            return true;
        }
        self.companion_ports
            .iter()
            .any(|companion| companion.matches(bus_id, port_chain))
    }

    /// Returns `true` if `addr` matches this physical slot.
    pub fn matches_address(&self, addr: &PortAddress) -> bool {
        self.matches_port(&addr.bus_id, &addr.port_chain)
    }

    /// Returns `true` if any port address in `self` matches any port address in `other`.
    pub fn overlaps(&self, other: &PhysicalSlotId) -> bool {
        if self.matches_port(&other.bus_id, &other.port_chain) {
            return true;
        }
        other
            .companion_ports
            .iter()
            .any(|addr| self.matches_address(addr))
    }

    /// Canonical identifier derived from the primary port address (e.g. `"2-3"`).
    pub fn canonical_id(&self) -> String {
        self.primary_address().canonical_id()
    }
}

impl fmt::Display for PhysicalSlotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical_id())
    }
}

/// Strategy used by a host to bind and re-bind USB devices to a shared slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ShareMode {
    /// Bind to a physical USB receptacle (including USB2/USB3 companion ports).
    PortSticky(PhysicalSlotId),
    /// Match a specific USB device by VID, PID, and optional serial number.
    DeviceMatch {
        vid: u16,
        pid: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        serial: Option<String>,
    },
}

impl ShareMode {
    /// Checks whether a newly enumerated USB device at `(bus_id, port_chain)` matches
    /// this share configuration.
    pub fn matches_device(
        &self,
        bus_id: &str,
        port_chain: &[u8],
        device: &UsbDeviceSummary,
    ) -> bool {
        match self {
            Self::PortSticky(slot) => slot.matches_port(bus_id, port_chain),
            Self::DeviceMatch { vid, pid, serial } => {
                device.vid == *vid
                    && device.pid == *pid
                    && serial
                        .as_deref()
                        .is_none_or(|expected| device.serial.as_deref() == Some(expected))
            }
        }
    }
}

/// Lifecycle state of a shared physical slot on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotState {
    /// Shared and available for a client to acquire a lease.
    Available,
    /// Leased by a client and actively attached to a present USB device.
    Attached,
    /// Physical device disconnected (e.g. rebooting into bootloader) within grace window.
    Reenumerating,
    /// Lease retained while waiting for a device to appear on the physical slot.
    WaitingDevice,
}
