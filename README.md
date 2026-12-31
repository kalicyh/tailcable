# TailCable

Cross-platform **USB-over-LAN & USB-over-Tailscale** built in Rust for **remote mobile flashing** (ADB, Fastboot, Qualcomm EDL 9008, MTK BROM, DFU) and **remote embedded debugging/flashing** (ESP32, STM32, RP2040, Rockusb, JTAG/SWD, UART).

TailCable combines **zero-login Gigabit LAN 1-click pairing** with an **embedded Tailscale/Headscale `tsnet` mesh** inside a single `tailcable` binary and a native **Tauri v2 Spatial Hardware Desktop App (`desktop/`)**—no system Tailscale daemon, no port forwarding, and no Docker or Homebrew required on macOS.

---

## Key Features

- **Zero-Login LAN Auto-Discovery & 1-Click Pairing (`--mode lan` / `--mode hybrid`)**: Computers on the same Wi-Fi/Ethernet auto-discover each other over UDP (`:32411`) and pair with an AirDrop-style 1-click confirmation card (ephemeral X25519 key exchange + 6-digit visual SAS + persistent HMAC-SHA256 authenticated `< 1ms` LAN Direct links, plus 6-digit PIN headless fallback and authenticated liveness probes).
- **Single Binary with Embedded `tsnet` (`--mode hybrid` / `--mode tailscale`)**: Statically links a minimal Go `tsnet` C-ABI shim (`tailcable-net-tsnet`) into Rust—zero Go runtime dependency at execution time. Supports AuthKeys (`TS_AUTHKEY`), interactive browser login (`AuthURL`), and Headscale `--control-url`.
- **Tauri v2 Spatial Hardware Desktop App (`desktop/`)**: Native macOS frosted vibrancy (`window-vibrancy`) & Windows Mica/Acrylic UI featuring curved bezier USB topology trees, bidirectional drag-and-drop USB routing, AirDrop-style LAN pairing popups, centered Liquid Glass modals, and a **Role-Split Environment Doctor** (`Host Share (A -> B)` vs `Client Receive (B <- A)`).
- **Port-Sticky Leases + USB 2.0/3.0 Companion Pairing**: Phones switching from USB 3.x ADB (`2-3`) to USB 2.0 Fastboot/EDL (`1-3`) stay bound to the same `PhysicalSlotId` and re-attach automatically in milliseconds.
- **Zero-VM Native USB-ADB ↔ TCP-ADB Fast-Path on macOS**: Attaching a remote Android `[ADB]` device on macOS bridges USB Bulk endpoints directly over TCP to `127.0.0.1:15555..=15575` and auto-registers with local ADB SmartSocket (`127.0.0.1:5037`, including late-start `scrcpy`/Android Studio) with zero VM overhead—then seamlessly hands off to the Micro-VM if the phone reboots into `Fastboot`.
- **All-in-One Bundled Offline macOS ARM64 Micro-VM**: `TailCable.app/Contents/Resources/vm/` bundles `vfkit` (Apple `Virtualization.framework`), an uncompressed Alpine Linux 6.12 LTS ARM64 kernel (`vhci-hcd`, `usbip-core`, `virtiofs`, `vsock`, `usb-storage`, `sd_mod`, `sg`, `vfat`, `exfat`), and a prebuilt flashing initramfs (`adb`, `fastboot`, `dfu-util`, `usbip`, `lsusb`) with per-machine ephemeral SSH keys—**100% offline out of the box, zero Docker and zero Homebrew**.
- **Pure-Rust Async USB/IP v1.1.1 Server (`tailcable-usbip`)**: Concurrent per-URB pipelining, `USBIP_CMD_UNLINK` (`-ECONNRESET`), `URB_ZERO_PACKET` ZLP enforcement for `fastboot`/`adb` image flashing, and EP0 standard request interception.
- **Zero-Trust Security**: Control (`:32410`) and Data (`:32400`) streams authenticate peers via LAN mutual HMAC-SHA256 or Tailscale `WhoIs` (`AccessPolicy` by peer hostname/login or ACL `tag:*`) and single-use 256-bit peer-bound `session_token`s strictly bound to both `busid` and protocol (`FastPathKind`).

---

## Workspace Layout

| Crate / Path | Purpose |
| :--- | :--- |
| `crates/tailcable-proto` | Control Plane RPC types, `PhysicalSlotId` companion-port matching, USB device mode inference, `AccessPolicy`, framed codec, and `DataStreamHandshake` (`fast_path`) |
| `crates/tailcable-net` | `MeshTransport`, `LanTransport` (UDP discovery, X25519 1-click/PIN pairing, authenticated liveness probes), `HybridTransport`, and `LocalMockTransport` |
| `crates/tailcable-net-tsnet` | Embedded Tailscale `tsnet` C-ABI static library bridge (`go build -buildmode=c-archive`) |
| `crates/tailcable-usbip-proto` | Zero-copy big-endian USB/IP v1.1.1 binary wire codec (`OP_REQ/REP_DEVLIST`, `OP_REQ/REP_IMPORT`, URB + ISO descriptors) |
| `crates/tailcable-usbip` | Pure-Rust async USB/IP host engine (`NusbBackend`, `UrbScheduler`, `UsbIpServerSession`) and Zero-VM USB-ADB ↔ TCP-ADB bridge (`adb_bridge`) |
| `crates/tailcable-sys` | Cross-platform `nusb` topology, Linux sysfs/VHCI, Windows `usbip-win2`/`usbipd-win`, macOS IOKit/bundled `vfkit` Micro-VM/PTY fast-path, and role-split `doctor` |
| `crates/tailcable-daemon` | Orchestrator daemon (`tailcable.toml`, `PortStickyLeaseManager`, Control/Data servers, `PrewarmedStreamPool`, scoped `LoopbackBridge`, `StickyAttachSupervisor`, ADB SmartSocket `5037` watcher, local IPC) |
| `crates/tailcable-cli` | Single-binary `tailcable` CLI |
| `desktop/` | Native Tauri v2 + React 19 + Tailwind CSS v4 Spatial Hardware Desktop UI (`TailCable.app` on macOS, `TailCable.exe` on Windows) |
| `scripts/fetch-macos-vm-bundle.sh` | Zero-Docker reproducible assembler for `TailCable.app/Contents/Resources/vm/` (`vfkit` + Alpine 6.12 ARM64 kernel + `vhci_hcd` flashing initramfs) |
| `scripts/build-macos-microvm.sh` | Optional custom container-based kernel + initramfs builder (Docker/Podman) |

---

## Build Prerequisites & Compilation

- **Rust** (1.88+ / edition 2021)
- **Go** (1.26.6+, required only at build time to compile the embedded `tsnet` C-archive; zero runtime dependency)
- **Node.js 22+ & pnpm 10+** (for `desktop/` Tauri v2 GUI)

```bash
# 1. Build standalone release CLI
cargo build --release -p tailcable-cli
# Binary output: target/release/tailcable

# 2. Run full Rust workspace checks & tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### Building the Tauri v2 Desktop App (`desktop/`)

```bash
# Fetch prebuilt offline ARM64 Micro-VM assets on macOS (zero Docker/Homebrew!)
./scripts/fetch-macos-vm-bundle.sh --out-dir desktop/src-tauri/resources/vm

# Typecheck, test, build & sign all-in-one macOS TailCable.app
cd desktop
pnpm install --frozen-lockfile
pnpm typecheck && pnpm test
pnpm run tauri:build:macos
# Bundle output: desktop/src-tauri/target/release/bundle/macos/TailCable.app
```

Optional live Tailnet FFI smoke test (requires a reusable/ephemeral Tailscale auth key):

```bash
TS_TEST_AUTHKEY=tskey-auth-... cargo test -p tailcable-net-tsnet -- --ignored
```

---

## Quickstart: Zero-Login LAN & Remote Tailscale Flashing

### 1. Check role-split OS prerequisites

```bash
tailcable doctor
# Clearly separates Host Share (A -> B) vs Client Receive (B <- A)
```

### 2. Start the daemon (LAN-only, Hybrid, or Tailscale/Headscale)

```bash
# Zero-login Gigabit LAN mode (instant online, no Tailscale account needed):
tailcable up --mode lan

# Hybrid mode (default: LAN active immediately + Tailscale/Headscale in parallel):
tailcable up --mode hybrid

# Self-hosted Headscale with pre-auth key:
tailcable up --mode tailscale \
  --control-url https://headscale.example.com \
  --auth-key tskey-auth-...
```

### 3. Pair two computers on the same LAN (zero PIN typing, or headless 6-digit PIN)

```bash
# Discover nearby LAN computers:
tailcable lan discover

# Primary flow — 1-click confirmation (no PIN typing):
tailcable lan request Win11-PC         # on initiator
tailcable lan pending                  # on receiver (shows visual 6-digit SAS + request_id)
tailcable lan approve <request_id>     # on receiver

# Headless CLI/server fallback — 6-digit PIN:
tailcable lan code                     # on receiver (5-min TTL, 5-attempt lockout)
tailcable lan pair 192.168.1.42 --code 482917
```

### 4. [Host A] Inspect local USB topology & share a physical port

```bash
tailcable list
tailcable share --port 2-3 --allow dev-macbook
# Or match by VID:PID (+ optional serial):
tailcable share --device 18d1:4ee7 --serial ABC123 --allow-tag tag:flasher
```

### 5. [Client B] Discover and attach the remote USB slot

```bash
tailcable remote list lab-host-a
tailcable attach lab-host-a/2-3 --sticky
```

- **Linux / Windows Client B**: Native virtual USB (`vhci_hcd` / `usbip-win2`) attaches directly—run `adb`, `fastboot`, `esptool`, or `openocd` natively in your local shell!
- **macOS Client B (Android ADB)**: Automatically engages Zero-VM Native ADB Fast-Path (`127.0.0.1:15555`) and auto-registers with local ADB SmartSocket (`127.0.0.1:5037`)—run `adb devices` or `scrcpy` immediately!
- **macOS Client B (Fastboot / DFU / EDL / Low-Level USB)**: Automatically uses the bundled offline `vfkit` Micro-VM (`tailcable vm up`, `tailcable exec -- fastboot flash boot ./boot.img`).

---

## Platform Driver & OS Notes

- **Linux**:
  - **Host Share (A)**: For non-root `/dev/bus/usb` capture, install udev rule `/etc/udev/rules.d/70-tailcable-usb.rules`: `SUBSYSTEM=="usb", MODE="0660", GROUP="plugdev"`.
  - **Client Receive (B)**: Load `sudo modprobe vhci-hcd`.
- **Windows 10/11**:
  - **Host Share (A)**: WinUSB devices share natively; install optional `usbipd-win` (`winget install --exact dorssel.usbipd-win`) for non-WinUSB vendor-driver phones/boards.
  - **Client Receive (B)**: Install the signed [`usbip-win2`](https://github.com/vadimgrn/usbip-win2/releases) UDE driver MSI (no Test Signing required).
- **macOS**:
  - **Host Share (A)**: Native IOKit/libusb sharing works out of the box with zero extra drivers or VM for phones (ADB / Fastboot / EDL / DFU) and embedded dev boards (UART / JTAG / SWD / ESP32 / STM32).
    > **macOS Kernel Exclusivity Limitation**: macOS system kernel drivers hold exclusive ownership over **USB Mass Storage (flash drives, class `0x08`)** and **HID keyboards/mice (class `0x03`)** on Host A, which can prevent raw USB/IP passthrough of flash drives from a macOS host. Mobile phones (ADB/Fastboot) and dev boards are unaffected; to share USB flash drives, host them from Windows or Linux.
  - **Client Receive (B)**: Zero-VM native UART PTY & ADB fast-path work natively; the bundled `TailCable.app` includes an offline ARM64 `vfkit` Micro-VM (`vhci_hcd`) for full-protocol Fastboot/DFU/EDL flashing with zero Docker or Homebrew.

---

## CLI Command Reference

| Command | Description |
| :--- | :--- |
| `tailcable up [--mode lan\|tailscale\|hybrid]` | Start LAN discovery/pairing and/or embedded `tsnet`, Control (`:32410`), Data (`:32400`), hotplug watcher, and local IPC |
| `tailcable down` | Gracefully stop the running local daemon via IPC |
| `tailcable status [--json]` | Show node info, LAN Direct / Direct P2P / DERP Relay peer counts, shared slots, and attachments |
| `tailcable peers [--json]` | List LAN & Tailnet peers, tags, and link paths |
| `tailcable lan <discover\|pending\|request\|approve\|reject\|code\|pair\|unpair>` | Discover nearby LAN computers and manage 1-click or 6-digit PIN pairing |
| `tailcable list [--json]` | List local USB devices with `PhysicalSlotId`, companions, and inferred mode (works without daemon) |
| `tailcable share --port <bus:chain> \| --device <vid:pid>` | Export a local physical USB port or device with peer/tag ACLs |
| `tailcable unshare <slot_id>` | Stop sharing a local USB slot |
| `tailcable remote list <peer> [--json]` | List USB slots shared by a remote peer |
| `tailcable attach <peer>/<slot_id> [--sticky]` | Attach a remote USB slot with sticky auto-reattach (auto-uses ADB Fast-Path on macOS) |
| `tailcable detach <attachment_id>` | Detach an active remote USB attachment |
| `tailcable vm <up\|stop\|status>` | Manage the macOS offline Linux Micro-VM |
| `tailcable exec [--workdir <dir>] -- <cmd...>` | Execute a command inside the macOS Micro-VM with host directory mounted |
| `tailcable fastpath <serial\|adb>` | Start standalone zero-VM macOS UART PTY or ADB loopback TCP forwarder |
| `tailcable doctor [--json]` | Run role-split (`Host Share` vs `Client Receive`) environment & driver diagnostics |
