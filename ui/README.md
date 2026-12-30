# TailCable Desktop UI (`ui/`)

Cross-platform native desktop GUI for **TailCable**, built with [Native Shell (`nsh`)](https://nsh.dev) (AppKit on macOS, Win32/Direct2D on Windows, GTK 4 on Linux).

## Architecture

- **Zero Go CGO linkage in the UI**: `TailCable` UI is a pure-TSX Native Shell app that delegates all Tailnet/USB/IP/OS driver operations to the sibling `tailcable` binary using NSH's built-in Rust `process` module (`process.run` / `process.spawn`).
- **Binary resolution order**:
  1. Custom path saved in Node Settings (`Storage`, requires matching `capabilities.process.execute` grant)
  2. `TAILCABLE_BIN` environment variable
  3. Bundled NSH helper (`asset:/@tailcable/tailcable.exe` on Windows, `asset:/@tailcable/tailcable` on macOS/Linux)
  4. `tailcable.exe` (Windows, searches beside `tailcable-ui.exe` then `PATH`) / `tailcable` on system `PATH`
- **Screens**:
  - **Overview**: Node status (`Online` / `Needs Login` / `Offline`), Tailscale vs custom Headscale URL, clickable interactive login banner, P2P vs DERP health badge, 1-click Start/Stop Node, live daemon log.
  - **Local USB (Host A)**: Physical USB device cards with `VID:PID`, inferred mode (`ADB`, `Fastboot`, `EDL 9008`, `DFU`, `CDC-Serial`, `JTAG/SWD`), physical slot + USB2/USB3 companion badges, and 1-click Port-Sticky share modal with peer allowlist & ACL tag controls.
  - **Remote USB (Client B)**: Online Tailnet peers with Direct P2P / DERP + RTT badges, prominent amber pre-flash DERP warning banner, sticky auto-reattach (`Attached` / `Re-enumerating...`) status, and 1-click Attach/Detach.
  - **Doctor**: Live `tailcable --json doctor` checks (`[OK]` / `[WARN]` / `[FAIL]`) with 1-click copyable driver install commands (`usbip-win2`, `usbipd-win`, `vhci_hcd`, `vfkit`).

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
nsh package --target macos      # macOS .app
nsh package --target windows    # Windows TailCable.exe + nsh/
```
