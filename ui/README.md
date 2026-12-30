# TailCable Desktop UI (`ui/`)

Cross-platform native desktop GUI for **TailCable**, built with [Native Shell (`nsh`)](https://nsh.dev) (AppKit on macOS, Win32/Direct2D on Windows, GTK 4 on Linux). Defaults to Simplified Chinese (`zh-CN`) with live English (`en-US`) switching in Settings.

## Architecture

- **Zero Go CGO linkage in the UI**: `TailCable` UI is a pure-TSX Native Shell app that delegates all Tailnet/USB/IP/OS driver operations to the bundled or sibling `tailcable` binary using NSH's built-in Rust `process` module (`process.run` / `process.spawn`).
- **Binary resolution order**:
  1. Custom path saved in Settings (`Storage`, requires matching `capabilities.process.execute` grant)
  2. `TAILCABLE_BIN` environment variable
  3. Bundled NSH helper (`asset:/@tailcable/tailcable.exe` on Windows, `asset:/@tailcable/tailcable` on macOS/Linux)
  4. `tailcable.exe` (Windows, searches beside `tailcable-ui.exe` then `PATH`) / `tailcable` on system `PATH`
- **Screens**:
  - **拓扑连接 (Topology — Default Home)**: Visual 3-column dual-host architecture canvas (`本机电脑 Host A` ↔ `Tailscale 加密隧道` ↔ `远端电脑 Peer B`) supporting bidirectional drag-and-drop (drag local physical USB right to `share --port <slot> --allow <peer>`, drag remote shared USB left to `attach <peer>/<slot> --sticky`, plus quick action buttons and live P2P / DERP tunnel telemetry).
  - **本机设备 (Local USB — Host A)**: Physical USB device cards with `VID:PID`, inferred mode (`ADB`, `Fastboot`, `EDL 9008`, `DFU`, `串口 CDC`, `JTAG / SWD`), physical slot + USB2/USB3 companion badges, filters, and Port-Sticky share modal with peer allowlist & ACL tag controls.
  - **远端设备 (Remote USB — Client B)**: Online Tailnet peers with Direct P2P / DERP + RTT badges, prominent amber pre-flash DERP warning banner, sticky auto-reattach (`已挂载` / `切换模式重连中...`), and 1-click Attach/Detach.
  - **环境体检 (Doctor)**: Live `tailcable --json doctor` checks (`[OK]` / `[WARN]` / `[FAIL]`) with 1-click copyable driver install commands (`usbip-win2`, `usbipd-win`, `vhci_hcd`, `vfkit`).
  - **设置 (Settings)**: Tailscale / Headscale mesh parameters (Hostname, Control URL, masked AuthKey, Control/Data ports, Ephemeral, `--no-vhci`), custom CLI path & IPC endpoint, theme (`跟随系统` / `浅色` / `深色`), language (`简体中文` / `English`), and 1-click Restore Defaults.

## Local Development & Verification

```sh
cd ui

# Type-check with TypeScript 7 (managed by nsh)
nsh check

# Run headless UI tests (macOS/Linux/Windows CI)
nsh test

# Bundle & compile QuickJS bytecode
nsh build --release

# Launch native desktop window with hot reload
nsh run

# Package native app
nsh package --target macos      # macOS TailCable.app
nsh package --target windows    # Windows tailcable-ui.exe + nsh/
```
