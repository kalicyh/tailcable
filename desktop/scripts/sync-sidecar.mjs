#!/usr/bin/env node
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const desktopDir = path.resolve(__dirname, "..");
const repoRoot = path.resolve(desktopDir, "..");
const isWin = process.platform === "win32";
const binName = isWin ? "tailcable.exe" : "tailcable";

const candidates = [
  process.env.TAILCABLE_BIN,
  path.join(repoRoot, "target", "release", binName),
  path.join(repoRoot, "target", "debug", binName),
].filter(Boolean);

const src = candidates.find((p) => fs.existsSync(p));
const outDir = path.join(desktopDir, "src-tauri", "resources", "bin");
fs.mkdirSync(outDir, { recursive: true });
const dest = path.join(outDir, binName);

if (!src) {
  console.warn(
    `[sync-sidecar] WARNING: ${binName} not found in target/release or target/debug. ` +
      `Build it first with 'cargo build --release -p tailcable-cli'.`,
  );
  process.exit(0);
}

fs.copyFileSync(src, dest);
if (!isWin) {
  fs.chmodSync(dest, 0o755);
}
const sizeMb = (fs.statSync(dest).size / (1024 * 1024)).toFixed(1);
console.log(`[sync-sidecar] Synced ${src} -> ${dest} (${sizeMb} MB)`);

// Also stage helper scripts (e.g. build-macos-microvm.sh) into Tauri bundle resources
const scriptSrc = path.join(repoRoot, "scripts", "build-macos-microvm.sh");
const scriptsOutDir = path.join(desktopDir, "src-tauri", "resources", "scripts");
fs.mkdirSync(scriptsOutDir, { recursive: true });
const scriptDest = path.join(scriptsOutDir, "build-macos-microvm.sh");
if (fs.existsSync(scriptSrc)) {
  fs.copyFileSync(scriptSrc, scriptDest);
  if (!isWin) {
    fs.chmodSync(scriptDest, 0o755);
  }
  console.log(`[sync-sidecar] Synced ${scriptSrc} -> ${scriptDest}`);
} else {
  console.warn(`[sync-sidecar] WARNING: ${scriptSrc} not found.`);
}
