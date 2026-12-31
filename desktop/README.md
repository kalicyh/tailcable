# TailCable Desktop (Tauri v2 Spatial Hardware UI)

Cross-platform spatial desktop UI for TailCable built with **Tauri v2**, native macOS frosted glass vibrancy (`window-vibrancy`), **React 19**, **TypeScript**, **Vite**, and **Tailwind CSS v4**.

## Highlights

- **Native Frosted Glass & Spatial Canvas**: Uses macOS `NSVisualEffectMaterial::HudWindow` vibrancy (`UnderWindowBackground` in Light Glass) with a whisper-quiet overlay top bar and zero sidebars.
- **Spatial Hardware Tree & Bidirectional Drag-and-Drop**: Adaptive solo / dual-host hardware tree with custom SVG MacBook/PC silhouettes, silky cubic-bezier USB branches, horizontal WireGuard tunnel health arc (Direct P2P vs DERP relay warning), and pointer-driven drag-and-drop with live glowing SVG tether beams and strict least-privilege ACLs.
- **Role-Split Environment Doctor**: Clearly separates **Host Share (Host A)** vs **Client Receive (Client B)** in 100% localized Simplified Chinese (default) with English toggle, distinguishing macOS native zero-VM sharing and UART/ADB fast-path from optional `vfkit` Micro-VM flashing.
- **Pure-Rust CLI Sidecar Bridge**: Invokes the bundled/local `tailcable` CLI via argv-only `tokio::process::Command` (zero shell invocation, zero Go CGO linkage in the UI binary, automatic managed daemon cleanup on exit).

## Local Development & macOS Build

Ensure the `tailcable` CLI release binary is built first from the repository root:

```sh
cargo build --release -p tailcable-cli
```

Then from `desktop/`:

```sh
pnpm install
pnpm typecheck
pnpm test
pnpm build

# Verify Rust backend
cd src-tauri && cargo clippy --all-targets -- -D warnings && cargo test

# Build standalone macOS .app bundle (bundles target/release/tailcable inside TailCable.app)
cd .. && pnpm run tauri:build:macos
```

The standalone macOS bundle is emitted at:
`desktop/src-tauri/target/release/bundle/macos/TailCable.app`
