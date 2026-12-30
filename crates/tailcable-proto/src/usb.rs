use std::fmt;

use serde::{Deserialize, Serialize};

/// USB link speed following Linux kernel `enum usb_device_speed` / USB/IP v1.1.1 values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsbSpeed {
    #[default]
    Unknown,
    /// USB 1.0 Low Speed (1.5 Mbps).
    Low,
    /// USB 1.1 Full Speed (12 Mbps).
    Full,
    /// USB 2.0 High Speed (480 Mbps).
    High,
    /// USB 2.5 Wireless.
    Wireless,
    /// USB 3.0 SuperSpeed (5 Gbps).
    Super,
    /// USB 3.1/3.2 SuperSpeed+ (10+ Gbps).
    SuperPlus,
}

impl UsbSpeed {
    /// Converts to the USB/IP v1.1.1 / Linux kernel `usb_device_speed` wire value.
    pub const fn to_usbip_speed(self) -> u32 {
        match self {
            Self::Unknown => 0,
            Self::Low => 1,
            Self::Full => 2,
            Self::High => 3,
            Self::Wireless => 4,
            Self::Super => 5,
            Self::SuperPlus => 6,
        }
    }

    /// Parses a USB/IP v1.1.1 / Linux kernel `usb_device_speed` wire value.
    pub const fn from_usbip_speed(raw: u32) -> Self {
        match raw {
            1 => Self::Low,
            2 => Self::Full,
            3 => Self::High,
            4 => Self::Wireless,
            5 => Self::Super,
            6 => Self::SuperPlus,
            _ => Self::Unknown,
        }
    }

    /// Returns `true` for USB 3.x SuperSpeed / SuperSpeed+ devices (used for `vhci_hcd` SS hub selection).
    pub const fn is_super_speed(self) -> bool {
        matches!(self, Self::Super | Self::SuperPlus)
    }
}

impl fmt::Display for UsbSpeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Unknown => "unknown",
            Self::Low => "low (1.5 Mbps)",
            Self::Full => "full (12 Mbps)",
            Self::High => "high (480 Mbps)",
            Self::Wireless => "wireless",
            Self::Super => "super (5 Gbps)",
            Self::SuperPlus => "super+ (10 Gbps)",
        };
        f.write_str(label)
    }
}

/// Summary of a single USB interface descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UsbInterfaceSummary {
    pub interface_number: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_name: Option<String>,
}

/// High-level functional mode inferred from VID:PID, USB class/subclass/protocol,
/// and product/interface descriptors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InferredDeviceMode {
    Adb,
    Fastboot,
    QualcommEdl,
    MtkBrom,
    Dfu,
    CdcSerial,
    Uf2MassStorage,
    JtagSwd,
    MassStorage,
    #[default]
    Unknown,
}

impl fmt::Display for InferredDeviceMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Adb => "ADB",
            Self::Fastboot => "Fastboot",
            Self::QualcommEdl => "Qualcomm EDL (9008)",
            Self::MtkBrom => "MTK BROM",
            Self::Dfu => "DFU",
            Self::CdcSerial => "CDC Serial",
            Self::Uf2MassStorage => "UF2 Mass Storage",
            Self::JtagSwd => "JTAG/SWD",
            Self::MassStorage => "Mass Storage",
            Self::Unknown => "Unknown",
        };
        f.write_str(label)
    }
}

/// Concise USB device metadata shared across the Control Plane and CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbDeviceSummary {
    pub vid: u16,
    pub pid: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    pub speed: UsbSpeed,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
    #[serde(default)]
    pub interfaces: Vec<UsbInterfaceSummary>,
    pub inferred_mode: InferredDeviceMode,
}

impl UsbDeviceSummary {
    /// Formats `VID:PID` in standard lowercase 4-hex-digit form (e.g. `"18d1:4ee7"`).
    pub fn vid_pid_string(&self) -> String {
        format!("{:04x}:{:04x}", self.vid, self.pid)
    }
}

const USB_CLASS_CDC: u8 = 0x02;
const USB_CLASS_MASS_STORAGE: u8 = 0x08;
const USB_CLASS_APP_SPECIFIC: u8 = 0xFE;
const USB_SUBCLASS_DFU: u8 = 0x01;
const USB_CLASS_VENDOR_SPECIFIC: u8 = 0xFF;
const GOOGLE_ANDROID_SUBCLASS: u8 = 0x42;
const GOOGLE_ADB_PROTOCOL: u8 = 0x01;
const GOOGLE_FASTBOOT_PROTOCOL: u8 = 0x03;

fn has_triple(
    device_class: u8,
    device_subclass: u8,
    device_protocol: u8,
    interfaces: &[UsbInterfaceSummary],
    class: u8,
    subclass: Option<u8>,
    protocol: Option<u8>,
) -> bool {
    let matches_fields = |c: u8, sc: u8, p: u8| {
        c == class
            && subclass.is_none_or(|expected| sc == expected)
            && protocol.is_none_or(|expected| p == expected)
    };
    if matches_fields(device_class, device_subclass, device_protocol) {
        return true;
    }
    interfaces
        .iter()
        .any(|iface| matches_fields(iface.class, iface.subclass, iface.protocol))
}

fn contains_any_ascii_ci(haystack: &str, needles: &[&str]) -> bool {
    let lower = haystack.to_ascii_lowercase();
    needles.iter().any(|needle| lower.contains(needle))
}

fn text_matches_any(
    product_name: Option<&str>,
    interfaces: &[UsbInterfaceSummary],
    needles: &[&str],
) -> bool {
    if product_name.is_some_and(|name| contains_any_ascii_ci(name, needles)) {
        return true;
    }
    interfaces.iter().any(|iface| {
        iface
            .interface_name
            .as_deref()
            .is_some_and(|name| contains_any_ascii_ci(name, needles))
    })
}

/// Infers the flashing or embedded debugging mode of a USB device from its VID:PID,
/// USB device/interface class triples, and optional product/interface strings.
pub fn infer_device_mode(
    vid: u16,
    pid: u16,
    device_class: u8,
    device_subclass: u8,
    device_protocol: u8,
    interfaces: &[UsbInterfaceSummary],
    product_name: Option<&str>,
) -> InferredDeviceMode {
    // 1. Unambiguous low-level flashing bootloaders by VID:PID.
    match (vid, pid) {
        // Qualcomm HS-USB QDLoader 9008 / Emergency Download (EDL)
        (0x05c6, 0x9008 | 0x9006) => return InferredDeviceMode::QualcommEdl,

        // MediaTek BootROM (BROM) & Preloader
        (0x0e8d, 0x0003 | 0x2000 | 0x2001) => return InferredDeviceMode::MtkBrom,

        // Dedicated DFU / BootROM flashing VID:PIDs:
        // - STM32 DFU Bootloader (0483:df11)
        // - GD32 DFU Bootloader (28e9:0189)
        // - Apple DFU / Recovery (05ac:1227, 05ac:1281)
        // - Allwinner FEL (1f3a:efe8)
        // - Rockchip Maskrom / Rockusb (2207:320a..350b)
        (0x0483, 0xdf11)
        | (0x28e9, 0x0189)
        | (0x05ac, 0x1227 | 0x1281)
        | (0x1f3a, 0xefe8)
        | (0x2207, 0x320a | 0x320b | 0x320c | 0x330a | 0x330c | 0x350a | 0x350b) => {
            return InferredDeviceMode::Dfu;
        }

        // Raspberry Pi RP2040 / RP2350 UF2 BOOTSEL mass storage bootloaders
        (0x2e8a, 0x0003 | 0x000f) => return InferredDeviceMode::Uf2MassStorage,

        _ => {}
    }

    // 2. Standard Android Fastboot / ADB and USB-IF DFU class descriptors (OEM-agnostic).
    if has_triple(
        device_class,
        device_subclass,
        device_protocol,
        interfaces,
        USB_CLASS_VENDOR_SPECIFIC,
        Some(GOOGLE_ANDROID_SUBCLASS),
        Some(GOOGLE_FASTBOOT_PROTOCOL),
    ) {
        return InferredDeviceMode::Fastboot;
    }

    if has_triple(
        device_class,
        device_subclass,
        device_protocol,
        interfaces,
        USB_CLASS_VENDOR_SPECIFIC,
        Some(GOOGLE_ANDROID_SUBCLASS),
        Some(GOOGLE_ADB_PROTOCOL),
    ) {
        return InferredDeviceMode::Adb;
    }

    if has_triple(
        device_class,
        device_subclass,
        device_protocol,
        interfaces,
        USB_CLASS_APP_SPECIFIC,
        Some(USB_SUBCLASS_DFU),
        None,
    ) {
        return InferredDeviceMode::Dfu;
    }

    // 3. Well-known Fastboot & ADB VID:PIDs when interface descriptors are omitted.
    match (vid, pid) {
        (0x18d1, 0x4ee0 | 0xd00d) | (0x0bb4, 0x0fff) | (0x22b8, 0x2e80) => {
            return InferredDeviceMode::Fastboot;
        }
        (0x18d1, 0x4ee7 | 0x4ee2 | 0x4ee6 | 0xd001 | 0x4e12 | 0x4e22 | 0x4e42) => {
            return InferredDeviceMode::Adb;
        }
        _ => {}
    }

    // 4. Dedicated JTAG/SWD debug probes (checked before CDC Serial because probes such
    //    as ST-Link V2-1/V3, J-Link, DAPLink, and Black Magic Probe also expose a VCP UART).
    let is_known_jtag_vid_pid = matches!(
        (vid, pid),
        // ST-LINK V2 / V2-1 / V3
        (0x0483, 0x3748 | 0x374b | 0x374e | 0x374f | 0x3752 | 0x3753 | 0x3754)
        // SEGGER J-Link
        | (0x1366, _)
        // ARM CMSIS-DAP / DAPLink
        | (0x0d28, 0x0204)
        // Raspberry Pi Debug Probe (CMSIS-DAP)
        | (0x2e8a, 0x000c)
        // Black Magic Probe
        | (0x1d50, 0x6018)
    );
    if is_known_jtag_vid_pid
        || text_matches_any(
            product_name,
            interfaces,
            &[
                "cmsis-dap",
                "daplink",
                "st-link",
                "stlink",
                "j-link",
                "jlink",
                "jtag",
                "swd",
                "black magic",
            ],
        )
    {
        return InferredDeviceMode::JtagSwd;
    }

    // 5. Known USB-to-UART bridges (ESP32/STM32/Arduino boards often use vendor class 0xFF)
    //    and standard USB CDC-ACM serial devices.
    let is_known_serial_bridge = matches!(
        (vid, pid),
        // Silicon Labs CP210x
        (0x10c4, 0xea60 | 0xea70 | 0xea71)
        // WCH CH340 / CH341 / CH343 / CH9102
        | (0x1a86, 0x7523 | 0x7522 | 0x5523 | 0x55d2 | 0x55d3 | 0x55d4)
        // FTDI FT232 / FT2232 / FT4232 / FT231X
        | (0x0403, 0x6001 | 0x6010 | 0x6011 | 0x6014 | 0x6015)
        // Prolific PL2303
        | (0x067b, 0x2303 | 0x23a3 | 0x23c3)
        // Espressif native USB CDC / Serial-JTAG (when not matched as JTAG above)
        | (0x303a, 0x0002 | 0x1001)
        // STM32 Virtual COM Port
        | (0x0483, 0x5740)
    );
    if is_known_serial_bridge
        || has_triple(
            device_class,
            device_subclass,
            device_protocol,
            interfaces,
            USB_CLASS_CDC,
            None,
            None,
        )
    {
        return InferredDeviceMode::CdcSerial;
    }

    // 6. USB Mass Storage (distinguishing UF2 bootloaders from regular drives).
    if has_triple(
        device_class,
        device_subclass,
        device_protocol,
        interfaces,
        USB_CLASS_MASS_STORAGE,
        None,
        None,
    ) {
        let is_uf2_hint = product_name.is_some_and(|name| {
            let lower = name.to_ascii_lowercase();
            lower.contains("uf2")
                || lower.contains("rpi-rp2")
                || lower.contains("rp2350")
                || lower.ends_with("boot")
                || lower.contains("bootloader")
        });
        if is_uf2_hint {
            return InferredDeviceMode::Uf2MassStorage;
        }
        return InferredDeviceMode::MassStorage;
    }

    InferredDeviceMode::Unknown
}
