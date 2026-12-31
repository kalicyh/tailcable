#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

if (process.platform !== "darwin") {
  console.log("[sign-macos-bundle] Skipping macOS signing on non-macOS host.");
  process.exit(0);
}

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const desktopDir = path.resolve(__dirname, "..");
const srcTauriDir = path.join(desktopDir, "src-tauri");
const appPath = path.join(
  srcTauriDir,
  "target",
  "release",
  "bundle",
  "macos",
  "TailCable.app",
);
const entitlementsPath = path.join(srcTauriDir, "entitlements-vfkit.plist");

function run(cmd, args, opts = {}) {
  return execFileSync(cmd, args, { stdio: "pipe", encoding: "utf8", ...opts });
}

function stripXattrs(target) {
  try {
    run("xattr", ["-cr", target]);
  } catch {
    // Best effort on paths without xattrs.
  }
}

function signBundleInPlace(bundlePath) {
  const tailcableBin = path.join(bundlePath, "Contents", "Resources", "bin", "tailcable");
  const vfkitBin = path.join(bundlePath, "Contents", "Resources", "vm", "vfkit");

  stripXattrs(bundlePath);

  if (fs.existsSync(tailcableBin)) {
    fs.chmodSync(tailcableBin, 0o755);
    run("codesign", ["--force", "--sign", "-", tailcableBin]);
    console.log(`[sign-macos-bundle] Signed ${tailcableBin}`);
  }

  if (fs.existsSync(vfkitBin)) {
    fs.chmodSync(vfkitBin, 0o755);
    if (!fs.existsSync(entitlementsPath)) {
      console.error(`[sign-macos-bundle] Missing entitlements plist: ${entitlementsPath}`);
      process.exit(1);
    }
    run("codesign", [
      "--force",
      "--sign",
      "-",
      "--entitlements",
      entitlementsPath,
      vfkitBin,
    ]);
    const entOut = run("codesign", ["-d", "--entitlements", "-", "--xml", vfkitBin]);
    for (const key of [
      "com.apple.security.virtualization",
      "com.apple.security.network.client",
      "com.apple.security.network.server",
    ]) {
      if (!entOut.includes(key)) {
        console.error(`[sign-macos-bundle] ERROR: ${key} missing on vfkit!`);
        process.exit(1);
      }
    }
    console.log(
      `[sign-macos-bundle] Signed ${vfkitBin} with virtualization + network client/server entitlements`,
    );
  }

  stripXattrs(bundlePath);
  run("codesign", ["--force", "--sign", "-", bundlePath]);
}

if (!fs.existsSync(appPath)) {
  console.error(`[sign-macos-bundle] App bundle not found: ${appPath}`);
  process.exit(1);
}

// Stage in /tmp first so macOS iCloud Drive (~/Documents) cannot race com.apple.FinderInfo
// onto the bundle during deep strict verification, then ditto --noextattr back cleanly.
const stageDir = fs.mkdtempSync(path.join(os.tmpdir(), "tailcable-sign-"));
const stagedApp = path.join(stageDir, "TailCable.app");
try {
  run("ditto", ["--noextattr", appPath, stagedApp]);
  signBundleInPlace(stagedApp);
  run("codesign", ["--verify", "--deep", "--strict", "--verbose=2", stagedApp]);
  console.log(`[sign-macos-bundle] Strict deep verification passed in stage: ${stagedApp}`);

  fs.rmSync(appPath, { recursive: true, force: true });
  run("ditto", ["--noextattr", stagedApp, appPath]);
} finally {
  fs.rmSync(stageDir, { recursive: true, force: true });
}

stripXattrs(appPath);
signBundleInPlace(appPath);

// Verify bundle strictly (re-stripping once if FileProvider stamped FinderInfo mid-sign)
try {
  run("codesign", ["--verify", "--deep", "--strict", "--verbose=2", appPath]);
} catch {
  stripXattrs(appPath);
  run("codesign", ["--verify", "--deep", "--strict", "--verbose=2", appPath]);
}
console.log(`[sign-macos-bundle] Verified ${appPath} (valid on disk, strict)`);
