# TailCable

Cross-platform USB-over-Tailscale built in Rust for **remote mobile flashing** (ADB, Fastboot, Qualcomm EDL 9008, MTK BROM, DFU) and **remote embedded debugging/flashing** (ESP32, STM32, RP2040, Rockusb, JTAG/SWD, UART).

A single `tailcable` binary embeds Tailscale `tsnet` directly (supporting both official Tailscale and self-hosted Headscale) so two machines connect securely across NATs with **zero system Tailscale daemon, zero port forwarding, and zero public IP**.

---

## Key Features

- **Single Binary with Embedded `tsnet`**: Statically links a minimal Go `tsnet` C-ABI shim (`tailcable-net-tsnet`) into Rust—zero Go runtime dependency at execution time. Supports AuthKeys (`TS_AUTHKEY`), interactive browser login (`AuthURL`), and Headscale `--control-url`.
- **Port-Sticky Leases + USB 2.0/3.0 Companion Pairing**: Phones switching from USB 3.x ADB (`2-3`) to USB 2.0 Fastboot/EDL (`1-3`) stay bound to the same `PhysicalSlotId` and re-attach automatically in milliseconds.
- **Pure-Rust Async USB/IP v1.1.1 Server (`tailcable-usbip`)**: Concurrent per-URB pipelining, `USBIP_CMD_UNLINK` (`-ECONNRESET`), `URB_ZERO_PACKET` ZLP enforcement for `fastboot`/`adb` image flashing, and EP0 standard request interception.
- **Zero-Trust Security**: Control (`:32410`) and Data (`:32400`) streams authenticate peers via Tailscale `WhoIs` (`AccessPolicy` by peer hostname/login or ACL `tag:*`) and single-use 256-bit peer-bound `session_token`s scoped to the exact authorized USB busid.
- **Cross-Platform Driver Strategy**:
  - **Linux**: Pure Rust `nusb` host capture + native kernel `vhci_hcd` sysfs attach (`AsRawFd` directly into `/sys/devices/platform/vhci_hcd.0/attach`, no `usbip` CLI required) + `/peer` sysfs USB2/USB3 companion discovery.
  - **Windows 10/11**: Signed `usbip-win2` UDE virtual USB client driver (`usbip.exe`) + `usbipd-win` host helper for non-WinUSB vendor-driver devices (no Zadig required).
  - **macOS**: Native `nusb`/IOKit Host A sharing + dual Client B tracks:
    1. **Full-Protocol Micro-VM (`tailcable vm` / `tailcable exec`)**: Lightweight Linux Micro-VM via `vfkit` (Apple `Virtualization.framework`, with `orbctl`/`limactl` fallback) carrying `CONFIG_USBIP_VHCI_HCD=y` and `virtio-fs` workspace sharing.
    2. **Zero-VM Fast-Path (`tailcable fastpath`)**: Raw-mode POSIX PTY (`/tmp/tailcable-tty-<slot>`) for UART flashing (`esptool`, `stm32flash`) and loopback TCP forwarder for native `adb`.

---

## Workspace Layout

| Crate / Path | Purpose |
| :--- | :--- |
| `crates/tailcable-proto` | Control Plane RPC types, `PhysicalSlotId` companion-port matching, USB device mode inference, `AccessPolicy`, framed codec, and `DataStreamHandshake` |
| `crates/tailcable-net` | Async `MeshTransport`, `MeshListener`, `AsyncMeshStream` traits and deterministic loopback `LocalMockTransport` |
| `crates/tailcable-net-tsnet` | Embedded Tailscale `tsnet` C-ABI static library bridge (`go build -buildmode=c-archive`) |
| `crates/tailcable-usbip-proto` | Zero-copy big-endian USB/IP v1.1.1 binary wire codec (`OP_REQ/REP_DEVLIST`, `OP_REQ/REP_IMPORT`, URB + ISO descriptors) |
| `crates/tailcable-usbip` | Pure-Rust async USB/IP host engine (`NusbBackend`, `UrbScheduler`, `UsbIpServerSession`, `MockFlashDeviceBackend`) |
| `crates/tailcable-sys` | Cross-platform `nusb` topology, Linux sysfs/VHCI, Windows `usbip-win2`/`usbipd-win`, macOS IOKit/Micro-VM/PTY fast-path, and `doctor` |
| `crates/tailcable-daemon` | Orchestrator daemon (`tailcable.toml`, `PortStickyLeaseManager`, Control/Data servers, `PrewarmedStreamPool`, `LoopbackBridge`, `StickyAttachSupervisor`, local IPC) |
| `crates/tailcable-cli` | Single-binary `tailcable` CLI |
| `ui/` | Cross-platform native desktop GUI built with [Native Shell (`nsh`)](https://nsh.dev) (Win32/Direct2D on Windows, AppKit on macOS, GTK 4 on Linux) |
| `scripts/build-macos-microvm.sh` | Automated builder for the minimal macOS `vfkit` Linux kernel (`CONFIG_USBIP_VHCI_HCD=y`) + Alpine initramfs (`adb`, `fastboot`, `dfu-util`, `esptool`, `openocd`) |

---

## Build Prerequisites & Compilation

- **Rust** (1.88+ / edition 2021)
- **Go** (1.26.6+, required only at build time to compile the embedded `tsnet` C-archive; zero runtime dependency)

```bash
# Build release binary
cargo build --release -p tailcable-cli
# Binary output: target/release/tailcable

# Run full workspace checks & tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Optional live Tailnet FFI smoke test (requires a reusable/ephemeral Tailscale auth key):

```bash
TS_TEST_AUTHKEY=tskey-auth-... cargo test -p tailcable-net-tsnet -- --ignored
```

## Desktop GUI (`ui/`) & Prebuilt Windows Releases

TailCable ships a native desktop GUI (`ui/`, built with [Native Shell (`nsh`)](https://nsh.dev)) providing 1-click Tailscale/Headscale node control, Local USB port-sticky sharing, Remote USB sticky attach with DERP pre-flash warnings, and an interactive Driver Doctor.

- **Prebuilt Windows x86_64 Release (`tailcable-<tag>-windows-x86_64.zip`)**: Includes both `tailcable-ui.exe` (double-click native Win32/Direct2D GUI with bundled CLI helper) and standalone `tailcable.exe` (zero MinGW/Go runtime DLL dependencies).
- **Local UI Development**:
  ```bash
  cd ui
  nsh check && nsh test
  nsh run
  ```

---

## Quickstart: Remote Android Flashing & Embedded Debugging

### 1. Check OS prerequisites on both machines

```bash
tailcable doctor
```

### 2. Start the embedded Tailnet daemon on Host A (physical device attached) and Client B

```bash
# Official Tailscale (interactive browser login or TS_AUTHKEY):
tailcable up --hostname lab-host-a

# Self-hosted Headscale with pre-auth key:
tailcable up --hostname lab-host-a \
  --control-url https://headscale.example.com \
  --auth-key tskey-auth-...
```

Verify connectivity and check **Direct P2P vs DERP Relay** path quality:

```bash
tailcable status
tailcable peers
```

### 3. [Host A] Inspect local USB topology and share a physical port

```bash
# Works even before `tailcable up` is started!
tailcable list

# Share physical port 2-3 (auto-pairs USB2/USB3 companion port) restricted to `dev-macbook`:
tailcable share --port 2-3 --allow dev-macbook
# Or match by VID:PID (+ optional serial):
tailcable share --device 18d1:4ee7 --serial ABC123 --allow-tag tag:flasher
```

### 4. [Client B] Discover and attach the remote USB slot

```bash
tailcable remote list lab-host-a
tailcable attach lab-host-a/2-3 --sticky
```

Now run your flashing or debugging tools locally:

```bash
# Linux / Windows native VHCI:
adb devices
adb reboot bootloader     # TailCable automatically re-attaches on USB2 companion port!
fastboot devices
fastboot flash boot ./boot.img

# Detach when finished:
tailcable detach lab-host-a/2-3
```

### 5. [Client B on macOS] Micro-VM & Zero-VM Fast-Path

```bash
# Option A: Full-protocol flashing via lightweight Linux Micro-VM (vfkit / orbctl / limactl)
brew install vfkit
./scripts/build-macos-microvm.sh
tailcable vm up
tailcable exec -- fastboot flash boot ./boot.img

# Option B: Zero-VM native fast-path for UART serial MCUs & ADB
tailcable fastpath serial --slot 01-1.2 --remote 127.0.0.1:4000
# -> Flash using /tmp/tailcable-tty-01-1.2 (e.g. esptool --port /tmp/tailcable-tty-01-1.2 ...)

tailcable fastpath adb --listen 5555 --remote 127.0.0.1:5037
# -> Connect using `adb connect 127.0.0.1:5555`
```

---

## Platform Driver Notes

- **Linux**: Load `sudo modprobe vhci-hcd` for Client B virtual USB attachment. For non-root Host A capture, add a udev rule (`/etc/udev/rules.d/70-tailcable-usb.rules`): `SUBSYSTEM=="usb", MODE="0660", GROUP="plugdev"`.
- **Windows 10/11**:
  - Client B: Install the signed [`usbip-win2`](https://github.com/vadimgrn/usbip-win2/releases) UDE driver MSI (no Test Signing required).
  - Host A (optional, for non-WinUSB vendor-driver devices): `winget install --exact dorssel.usbipd-win`.
- **macOS**: Host A USB sharing and Zero-VM UART/ADB fast-paths work natively with zero extra drivers. Full-protocol client flashing uses `vfkit` (recommended) with `orbctl`/`limactl` fallback.

---

## CLI Command Reference

| Command | Description |
| :--- | :--- |
| `tailcable up` (`daemon`) | Start embedded `tsnet`, Control (`:32410`), Data (`:32400`), hotplug watcher, and local IPC |
| `tailcable down` | Gracefully stop the running local daemon via IPC |
| `tailcable status [--json]` | Show Tailnet node info, P2P/DERP peer counts, shared slots, and attachments |
| `tailcable peers [--json]` | List Tailnet peers, tags, and `Direct P2P` vs `DERP Relay` link path |
| `tailcable list [--json]` | List local USB devices with `PhysicalSlotId`, companions, and inferred mode (works without daemon) |
| `tailcable share --port <bus:chain> \| --device <vid:pid>` | Export a local physical USB port or device with WhoIs ACLs |
| `tailcable unshare <slot_id>` | Stop sharing a local USB slot |
| `tailcable remote list <peer> [--json]` | List USB slots shared by a remote peer |
| `tailcable attach <peer>/<slot_id> [--sticky]` | Attach a remote USB slot with automatic re-enumeration recovery |
| `tailcable detach <attachment_id>` | Detach an active remote USB attachment |
| `tailcable vm <up\|stop\|status>` | Manage the macOS Linux Micro-VM |
| `tailcable exec [--workdir <dir>] -- <cmd...>` | Execute a command inside the macOS Micro-VM with host directory mounted |
| `tailcable fastpath <serial\|adb>` | Start zero-VM macOS UART PTY or ADB loopback TCP forwarder |
| `tailcable doctor [--json]` | Diagnose OS drivers, permissions, and Micro-VM availability |
