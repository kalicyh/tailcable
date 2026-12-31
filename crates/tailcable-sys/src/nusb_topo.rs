//! Live cross-platform USB enumeration and hotplug watching powered by `nusb`.
//!
//! Works natively on macOS (IOKit), Linux (sysfs/usbfs), and Windows (WinUSB /
//! SetupAPI), extracting full descriptor metadata and invoking
//! [`tailcable_proto::infer_device_mode`] to tag flashing/debugging modes.

use std::collections::HashMap;
use std::thread;

use futures_lite::stream::StreamExt;
use nusb::hotplug::HotplugEvent as NusbHotplugEvent;
use nusb::{DeviceId, DeviceInfo, MaybeFuture, Speed as NusbSpeed};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::{
    compute_devid, format_busid, infer_device_mode, normalize_bus_id, EnumeratedUsbDevice,
    HotplugEvent, PhysicalSlotId, Result, SysError, TopologyProvider, UsbDeviceSummary,
    UsbInterfaceSummary, UsbSpeed,
};

/// Maps `nusb::Speed` into `tailcable_proto::UsbSpeed`.
pub fn map_nusb_speed(speed: Option<NusbSpeed>) -> UsbSpeed {
    match speed {
        Some(NusbSpeed::Low) => UsbSpeed::Low,
        Some(NusbSpeed::Full) => UsbSpeed::Full,
        Some(NusbSpeed::High) => UsbSpeed::High,
        Some(NusbSpeed::Super) => UsbSpeed::Super,
        Some(NusbSpeed::SuperPlus) => UsbSpeed::SuperPlus,
        _ => UsbSpeed::Unknown,
    }
}

/// Formats an opaque `nusb::DeviceId` into a stable string key.
pub fn format_device_id(id: DeviceId) -> String {
    format!("{id:?}")
}

/// Converts a live `nusb::DeviceInfo` into a TailCable [`EnumeratedUsbDevice`].
pub fn device_info_to_enumerated(info: &DeviceInfo) -> EnumeratedUsbDevice {
    let bus_id = normalize_bus_id(info.bus_id());
    let port_chain = info.port_chain().to_vec();
    let device_address = info.device_address();
    let busid = format_busid(&bus_id, &port_chain);

    #[cfg(target_os = "linux")]
    let (busnum, sysfs_path) = (Some(info.busnum()), Some(info.sysfs_path().to_path_buf()));
    #[cfg(not(target_os = "linux"))]
    let (busnum, sysfs_path) = (None, None);

    #[cfg(target_os = "macos")]
    let location_id = Some(info.location_id());
    #[cfg(not(target_os = "macos"))]
    let location_id = None;

    #[cfg(target_os = "windows")]
    let (windows_instance_id, windows_location_paths, windows_driver) = (
        Some(info.instance_id().to_string_lossy().into_owned()),
        info.location_paths()
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        info.driver().map(str::to_owned),
    );
    #[cfg(not(target_os = "windows"))]
    let (windows_instance_id, windows_location_paths, windows_driver) = (None, Vec::new(), None);

    let devid = compute_devid(&bus_id, busnum, device_address);
    let speed = map_nusb_speed(info.speed());
    let interfaces: Vec<UsbInterfaceSummary> = info
        .interfaces()
        .map(|iface| UsbInterfaceSummary {
            interface_number: iface.interface_number(),
            class: iface.class(),
            subclass: iface.subclass(),
            protocol: iface.protocol(),
            interface_name: iface.interface_string().map(str::to_owned),
        })
        .collect();

    let product = info.product_string().map(str::to_owned);
    let inferred_mode = infer_device_mode(
        info.vendor_id(),
        info.product_id(),
        info.class(),
        info.subclass(),
        info.protocol(),
        &interfaces,
        product.as_deref(),
    );

    let summary = UsbDeviceSummary {
        vid: info.vendor_id(),
        pid: info.product_id(),
        manufacturer: info.manufacturer_string().map(str::to_owned),
        product,
        serial: info.serial_number().map(str::to_owned),
        speed,
        device_class: info.class(),
        device_subclass: info.subclass(),
        device_protocol: info.protocol(),
        interfaces,
        inferred_mode,
    };

    EnumeratedUsbDevice {
        device_id: format_device_id(info.id()),
        bus_id,
        port_chain,
        busnum,
        device_address,
        busid,
        devid,
        sysfs_path,
        location_id,
        windows_instance_id,
        windows_location_paths,
        windows_driver,
        summary,
    }
}

/// Cross-platform base [`TopologyProvider`] backed directly by `nusb`.
///
/// Platform-specific providers (`LinuxTopologyProvider`, `MacOsTopologyProvider`,
/// `WindowsTopologyProvider`) wrap this type and enrich [`resolve_physical_slot`]
/// with OS-specific USB 2.0 / USB 3.0 companion-port pairing.
#[derive(Debug, Default, Clone)]
pub struct NusbTopologyProvider;

impl NusbTopologyProvider {
    /// Creates a new `NusbTopologyProvider`.
    pub fn new() -> Self {
        Self
    }

    /// Lists all connected USB devices via `nusb`.
    pub fn enumerate_devices() -> Result<Vec<EnumeratedUsbDevice>> {
        let iter = nusb::list_devices()
            .wait()
            .map_err(|e| SysError::Usb(format!("nusb::list_devices failed: {e}")))?;
        Ok(iter.map(|info| device_info_to_enumerated(&info)).collect())
    }

    /// Starts a live `nusb::watch_devices()` stream pumped into a bounded Tokio
    /// [`mpsc::Receiver`] on a lightweight background thread.
    ///
    /// Snapshots existing devices immediately after registering the OS watcher
    /// (per `nusb` guidance) so disconnect events carry `last_known` metadata.
    pub fn spawn_hotplug_watcher(channel_capacity: usize) -> Result<mpsc::Receiver<HotplugEvent>> {
        let mut watch = nusb::watch_devices()
            .map_err(|e| SysError::Usb(format!("nusb::watch_devices failed: {e}")))?;

        let mut known: HashMap<DeviceId, EnumeratedUsbDevice> = nusb::list_devices()
            .wait()
            .map_err(|e| SysError::Usb(format!("nusb::list_devices snapshot failed: {e}")))?
            .map(|info| (info.id(), device_info_to_enumerated(&info)))
            .collect();

        let (tx, rx) = mpsc::channel(channel_capacity.max(1));

        thread::Builder::new()
            .name("tailcable-usb-hotplug".to_string())
            .spawn(move || {
                futures_lite::future::block_on(async move {
                    while let Some(ev) = watch.next().await {
                        let mapped = match ev {
                            NusbHotplugEvent::Connected(info) => {
                                let id = info.id();
                                let enumerated = device_info_to_enumerated(&info);
                                debug!(
                                    busid = %enumerated.busid,
                                    vid_pid = %enumerated.summary.vid_pid_string(),
                                    mode = %enumerated.summary.inferred_mode,
                                    "USB device connected"
                                );
                                known.insert(id, enumerated.clone());
                                HotplugEvent::Connected(enumerated)
                            }
                            NusbHotplugEvent::Disconnected(id) => {
                                let last_known = known.remove(&id);
                                let device_id = format_device_id(id);
                                debug!(
                                    %device_id,
                                    busid = last_known.as_ref().map(|d| d.busid.as_str()).unwrap_or("unknown"),
                                    "USB device disconnected"
                                );
                                HotplugEvent::Disconnected {
                                    device_id,
                                    last_known,
                                }
                            }
                        };

                        if tx.blocking_send(mapped).is_err() {
                            debug!("hotplug receiver dropped; stopping USB watcher thread");
                            break;
                        }
                    }
                });
            })
            .map_err(|e| {
                warn!("failed to spawn USB hotplug thread: {e}");
                SysError::Io(e)
            })?;

        Ok(rx)
    }
}

impl TopologyProvider for NusbTopologyProvider {
    fn list_devices(&self) -> Result<Vec<EnumeratedUsbDevice>> {
        Self::enumerate_devices()
    }

    fn resolve_physical_slot(&self, device: &EnumeratedUsbDevice) -> PhysicalSlotId {
        PhysicalSlotId::new(device.bus_id.clone(), device.port_chain.clone())
    }

    fn watch_hotplug(&self) -> Result<mpsc::Receiver<HotplugEvent>> {
        Self::spawn_hotplug_watcher(64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_nusb_enumeration_smoke_test() {
        let provider = NusbTopologyProvider::new();
        let devices = provider
            .list_devices()
            .expect("nusb::list_devices should succeed on host OS");

        for dev in &devices {
            assert!(!dev.device_id.is_empty());
            assert!(!dev.bus_id.is_empty());
            assert!(!dev.busid.is_empty());
            crate::windows_driver::validate_busid(&dev.busid)
                .expect("enumerated busid must be USB/IP-safe");
            assert_ne!(dev.devid, 0);
            let slot = provider.resolve_physical_slot(dev);
            assert!(slot.matches_port(&dev.bus_id, &dev.port_chain));
        }
    }

    #[test]
    fn windows_pnp_bus_id_normalizes_to_usbip_safe_busid_and_devid() {
        let raw_a = "PCIROOT(0)#PCI(1400)#USBROOT(0)";
        let raw_b = "PCIROOT(0)#PCI(1C04)#PCI(0000)#USBROOT(0)";
        let raw_c = "PCIROOT(0)#PCI(1C05)#PCI(0000)#USBROOT(0)";

        let norm_a = normalize_bus_id(raw_a);
        let norm_b = normalize_bus_id(raw_b);
        let norm_c = normalize_bus_id(raw_c);
        assert_eq!(norm_a, normalize_bus_id(raw_a));
        assert_eq!(norm_a, normalize_bus_id(&norm_a));
        assert_ne!(norm_b, norm_c);

        // Even at max USB hub depth (6 tiers), formatted busid stays well under USB/IP's 31-byte cap.
        let deep_chain = [13u8, 4, 2, 1, 3, 2];
        let busid_from_raw = format_busid(raw_a, &deep_chain);
        let busid_from_norm = format_busid(&norm_a, &deep_chain);
        assert_eq!(busid_from_raw, busid_from_norm);
        assert!(
            busid_from_norm.len() < 32,
            "busid too long: {busid_from_norm}"
        );
        crate::windows_driver::validate_busid(&busid_from_norm)
            .expect("normalized Windows busid must pass validate_busid");

        let parsed_bus: u16 = norm_a
            .parse()
            .expect("normalized Windows bus_id must fit u16");
        assert!((100..=9999).contains(&parsed_bus));
        assert_eq!(
            compute_devid(&norm_a, None, 7),
            (u32::from(parsed_bus) << 16) | 7
        );
    }

    #[test]
    fn live_nusb_hotplug_watcher_starts_and_drops_cleanly() {
        let provider = NusbTopologyProvider::new();
        let rx = provider
            .watch_hotplug()
            .expect("nusb::watch_devices should initialize cleanly");
        drop(rx);
    }

    #[test]
    fn speed_mapping_matches_proto() {
        assert_eq!(map_nusb_speed(Some(NusbSpeed::Low)), UsbSpeed::Low);
        assert_eq!(map_nusb_speed(Some(NusbSpeed::Full)), UsbSpeed::Full);
        assert_eq!(map_nusb_speed(Some(NusbSpeed::High)), UsbSpeed::High);
        assert_eq!(map_nusb_speed(Some(NusbSpeed::Super)), UsbSpeed::Super);
        assert_eq!(
            map_nusb_speed(Some(NusbSpeed::SuperPlus)),
            UsbSpeed::SuperPlus
        );
        assert_eq!(map_nusb_speed(None), UsbSpeed::Unknown);
    }
}
