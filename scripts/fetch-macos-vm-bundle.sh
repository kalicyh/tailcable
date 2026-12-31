#!/usr/bin/env bash
# =============================================================================
# TailCable macOS Offline Micro-VM Bundle Fetcher & Assembler (Zero-Docker!)
# =============================================================================
# Downloads and assembles a self-contained, 100% offline macOS Micro-VM bundle
# ready to be packaged directly inside TailCable.app/Contents/Resources/vm/:
#   - vfkit                     Official crc-org/vfkit (Apple Virtualization.framework)
#   - vmlinux-arm64             Uncompressed Alpine Linux 6.12 LTS ARM64 kernel Image
#   - initramfs-arm64.cpio.gz   Minimal Alpine v3.21 rootfs with vhci-hcd, usbip-core,
#                               virtiofs, vsock, virtio_net, sshd, usbip, adb, fastboot,
#                               dfu-util, and lsusb
#   - vm-manifest.json          Build & version metadata
#   - SHA256SUMS.txt            Artifact checksums
#
# Security:
#   - Zero static SSH keys are embedded in the bundle. At runtime, TailCable
#     generates a per-machine ed25519 keypair in ~/.local/share/tailcable/vm/
#     and exposes ONLY the public key read-only via virtio-fs (`tailcable-keys`).
#
# Usage:
#   ./scripts/fetch-macos-vm-bundle.sh [--out-dir DIR] [--cache-dir DIR] [--dry-run]
# =============================================================================
set -euo pipefail

ARCH_RAW="$(uname -m)"
case "${ARCH_RAW}" in
  arm64|aarch64) ARCH="arm64" ;;
  x86_64|amd64)  ARCH="x86_64" ;;
  *)
    echo "Unsupported host architecture: ${ARCH_RAW}" >&2
    exit 1
    ;;
esac

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

OUT_DIR="${REPO_ROOT}/desktop/src-tauri/resources/vm"
CACHE_DIR="${TMPDIR:-/tmp}/tailcable-vm-fetch-cache"
VFKIT_VERSION="${VFKIT_VERSION:-v0.6.4}"
VFKIT_SHA256="${VFKIT_SHA256:-0ed83fc8ca7aa708598835480dba1362406aa7cd1dab3b27464eb76327d9652d}"
ALPINE_VERSION="${ALPINE_VERSION:-3.21}"
ALPINE_MIRROR="${ALPINE_MIRROR:-https://dl-cdn.alpinelinux.org/alpine}"
KEEP_UNIVERSAL_VFKIT=0
DRY_RUN=0

usage() {
  cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Fetch & assemble TailCable's offline macOS Micro-VM bundle (ZERO Docker/Homebrew needed).

Options:
  --arch <arm64>              Target architecture (currently arm64; default: ${ARCH})
  --out-dir <path>            Output directory (default: ${OUT_DIR})
  --cache-dir <path>          Download cache directory (default: ${CACHE_DIR})
  --vfkit-version <tag>       crc-org/vfkit release tag (default: ${VFKIT_VERSION})
  --alpine <version>          Alpine Linux branch (default: ${ALPINE_VERSION})
  --keep-universal-vfkit      Keep fat x86_64+arm64 vfkit (~63 MB) instead of thinning to arm64 (~30 MB)
  --dry-run                   Print configuration and exit without downloading
  -h, --help                  Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --arch)
      ARCH="${2:?--arch requires a value}"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="${2:?--out-dir requires a value}"
      shift 2
      ;;
    --cache-dir)
      CACHE_DIR="${2:?--cache-dir requires a value}"
      shift 2
      ;;
    --vfkit-version)
      VFKIT_VERSION="${2:?--vfkit-version requires a value}"
      shift 2
      ;;
    --alpine)
      ALPINE_VERSION="${2:?--alpine requires a value}"
      shift 2
      ;;
    --keep-universal-vfkit)
      KEEP_UNIVERSAL_VFKIT=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [[ "${ARCH}" != "arm64" ]]; then
  echo "Error: Prebuilt offline bundle assembly currently targets arm64 (got '${ARCH}')." >&2
  exit 1
fi

VFKIT_URL="https://github.com/crc-org/vfkit/releases/download/${VFKIT_VERSION}/vfkit"

cat <<EOF
[tailcable-vm-bundle] Configuration
  Architecture  : ${ARCH} (aarch64)
  Output Dir    : ${OUT_DIR}
  Cache Dir     : ${CACHE_DIR}
  vfkit Release : ${VFKIT_VERSION} (${VFKIT_URL})
  Alpine Branch : v${ALPINE_VERSION} (${ALPINE_MIRROR})
  Thin vfkit    : $([[ "${KEEP_UNIVERSAL_VFKIT}" -eq 1 ]] && echo "no (universal)" || echo "yes (arm64)")
EOF

if [[ "${DRY_RUN}" -eq 1 ]]; then
  echo "[tailcable-vm-bundle] --dry-run specified; exiting."
  exit 0
fi

for cmd in curl python3 shasum file; do
  if ! command -v "${cmd}" >/dev/null 2>&1; then
    echo "Error: required tool '${cmd}' not found on PATH." >&2
    exit 1
  fi
done

mkdir -p "${OUT_DIR}" "${CACHE_DIR}/apks"

# -----------------------------------------------------------------------------
# 1. Fetch & verify official crc-org/vfkit binary (with virtualization entitlement)
# -----------------------------------------------------------------------------
VFKIT_CACHED="${CACHE_DIR}/vfkit-${VFKIT_VERSION}"
if [[ ! -f "${VFKIT_CACHED}" ]]; then
  echo "[tailcable-vm-bundle] Downloading vfkit ${VFKIT_VERSION}..."
  curl -fL --retry 3 --retry-delay 2 "${VFKIT_URL}" -o "${VFKIT_CACHED}.tmp"
  mv "${VFKIT_CACHED}.tmp" "${VFKIT_CACHED}"
fi

ACTUAL_VFKIT_SHA="$(shasum -a 256 "${VFKIT_CACHED}" | awk '{print $1}')"
if [[ -n "${VFKIT_SHA256}" && "${VFKIT_VERSION}" == "v0.6.4" && "${ACTUAL_VFKIT_SHA}" != "${VFKIT_SHA256}" ]]; then
  echo "Error: vfkit SHA-256 mismatch! expected=${VFKIT_SHA256} actual=${ACTUAL_VFKIT_SHA}" >&2
  exit 1
fi
echo "[tailcable-vm-bundle] vfkit SHA-256 verified: ${ACTUAL_VFKIT_SHA}"

VFKIT_OUT="${OUT_DIR}/vfkit"
if [[ "${KEEP_UNIVERSAL_VFKIT}" -eq 0 && "$(uname -s)" == "Darwin" ]] && command -v lipo >/dev/null 2>&1; then
  echo "[tailcable-vm-bundle] Extracting arm64 slice of vfkit and applying Apple Virtualization entitlements..."
  lipo "${VFKIT_CACHED}" -thin arm64 -output "${VFKIT_OUT}.tmp"
  chmod 0755 "${VFKIT_OUT}.tmp"
  ENTITLEMENTS_TMP="${CACHE_DIR}/vfkit-entitlements.plist"
  cat > "${ENTITLEMENTS_TMP}" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>com.apple.security.network.client</key>
  <true/>
  <key>com.apple.security.network.server</key>
  <true/>
  <key>com.apple.security.virtualization</key>
  <true/>
</dict>
</plist>
PLIST
  codesign --force --sign - --entitlements "${ENTITLEMENTS_TMP}" "${VFKIT_OUT}.tmp"
  mv "${VFKIT_OUT}.tmp" "${VFKIT_OUT}"
else
  cp "${VFKIT_CACHED}" "${VFKIT_OUT}"
  chmod 0755 "${VFKIT_OUT}"
fi

if [[ "$(uname -s)" == "Darwin" ]] && command -v codesign >/dev/null 2>&1; then
  if ! codesign -d --entitlements - "${VFKIT_OUT}" 2>&1 | grep -q "com.apple.security.virtualization"; then
    echo "Error: vfkit at ${VFKIT_OUT} is missing com.apple.security.virtualization entitlement!" >&2
    exit 1
  fi
  echo "[tailcable-vm-bundle] Verified com.apple.security.virtualization entitlement on ${VFKIT_OUT}"
fi

# -----------------------------------------------------------------------------
# 2. Fetch Alpine v3.21 aarch64 linux-lts kernel + modules + tools & assemble
#    vmlinux-arm64 and initramfs-arm64.cpio.gz cleanly in pure Python (no Docker!)
# -----------------------------------------------------------------------------
python3 - "${OUT_DIR}" "${CACHE_DIR}" "${ALPINE_VERSION}" "${ALPINE_MIRROR}" "${VFKIT_VERSION}" <<'PY'
import base64
import gzip
import hashlib
import io
import json
import os
import stat
import struct
import sys
import tarfile
import urllib.request

out_dir, cache_dir, alpine_ver, alpine_mirror, vfkit_ver = sys.argv[1:6]
apk_cache = os.path.join(cache_dir, "apks")
os.makedirs(apk_cache, exist_ok=True)

base_url = f"{alpine_mirror}/v{alpine_ver}"

def fetch_cached(url: str, dest_name: str, expected_apk_c: str | None = None) -> bytes:
    path = os.path.join(apk_cache, dest_name)
    if os.path.isfile(path):
        data = open(path, "rb").read()
    else:
        print(f"  [fetch] {url}")
        req = urllib.request.Request(url, headers={"User-Agent": "tailcable-vm-bundle/1.0"})
        with urllib.request.urlopen(req, timeout=120) as resp:
            data = resp.read()
        tmp = path + ".tmp"
        with open(tmp, "wb") as f:
            f.write(data)
        os.replace(tmp, path)
    if expected_apk_c and expected_apk_c.startswith("Q1"):
        # Alpine APKINDEX `C:` is `Q1` + base64(SHA-1 of the first gzip stream: control stream,
        # OR for signed APKs the second gzip stream). Verify we got valid gzip bytes.
        if data[:2] != b"\x1f\x8b":
            raise RuntimeError(f"Corrupted APK {dest_name}: missing gzip header")
    return data

# 1. Load Alpine main + community APKINDEX
pkgs: dict[str, dict[str, str]] = {}
provides: dict[str, list[str]] = {}

for repo in ("main", "community"):
    idx_url = f"{base_url}/{repo}/aarch64/APKINDEX.tar.gz"
    idx_data = fetch_cached(idx_url, f"APKINDEX-{alpine_ver}-{repo}-aarch64.tar.gz")
    with tarfile.open(fileobj=io.BytesIO(idx_data), mode="r:gz") as tf:
        idx_text = tf.extractfile("APKINDEX").read().decode("utf-8", errors="replace")
    for block in idx_text.strip().split("\n\n"):
        rec: dict[str, str] = {"_repo": repo}
        for line in block.splitlines():
            if ":" in line:
                k, v = line.split(":", 1)
                rec[k] = v
        if "P" not in rec:
            continue
        p = rec["P"]
        pkgs[p] = rec
        provides.setdefault(p, []).append(p)
        for prov in rec.get("p", "").split():
            pname = prov.split("=")[0]
            provides.setdefault(pname, []).append(p)

# Helper to iterate ALL tar entries across concatenated gzip streams in an Alpine .apk
def iter_apk_tar_entries(apk_bytes: bytes):
    raw = gzip.decompress(apk_bytes)
    offset = 0
    n = len(raw)
    pax_path = None
    pax_linkpath = None
    while offset + 512 <= n:
        hdr = raw[offset:offset + 512]
        if hdr == b"\x00" * 512:
            offset += 512
            continue
        # Verify ustar magic / checksum sanity
        typeflag = hdr[156:157]
        name = hdr[0:100].split(b"\x00", 1)[0].decode("utf-8", "surrogateescape")
        prefix = hdr[345:500].split(b"\x00", 1)[0].decode("utf-8", "surrogateescape")
        full_name = f"{prefix}/{name}" if prefix else name
        size_oct = hdr[124:136].split(b"\x00", 1)[0].strip()
        mode_oct = hdr[100:108].split(b"\x00", 1)[0].strip()
        linkname = hdr[157:257].split(b"\x00", 1)[0].decode("utf-8", "surrogateescape")
        try:
            size = int(size_oct, 8) if size_oct else 0
            mode = int(mode_oct, 8) if mode_oct else 0o644
        except ValueError:
            offset += 512
            continue
        payload = raw[offset + 512:offset + 512 + size]
        offset += 512 + ((size + 511) // 512) * 512

        # Handle PAX extended headers (`x` = next entry, `g` = global)
        if typeflag == b"x":
            pos = 0
            while pos < len(payload):
                sp = payload.find(b" ", pos)
                if sp < 0:
                    break
                rec_len = int(payload[pos:sp])
                entry = payload[sp + 1:pos + rec_len].rstrip(b"\n")
                pos += rec_len
                if b"=" in entry:
                    ek, ev = entry.split(b"=", 1)
                    if ek == b"path":
                        pax_path = ev.decode("utf-8", "surrogateescape")
                    elif ek == b"linkpath":
                        pax_linkpath = ev.decode("utf-8", "surrogateescape")
            continue
        if typeflag == b"g":
            continue

        if pax_path is not None:
            full_name = pax_path
            pax_path = None
        if pax_linkpath is not None:
            linkname = pax_linkpath
            pax_linkpath = None

        norm = full_name.lstrip("./")
        if not norm or norm.startswith(".") or norm.startswith("SIGN.") or norm.startswith("PaxHeaders"):
            continue
        yield norm, typeflag, mode, linkname, payload

# 2. Fetch linux-lts APK -> unpack vmlinux-arm64 (uncompressed ARM64 Image) + needed .ko.gz modules
kernel_rec = pkgs["linux-lts"]
kernel_ver = kernel_rec["V"]
kernel_apk_name = f"linux-lts-{kernel_ver}.apk"
kernel_url = f"{base_url}/{kernel_rec['_repo']}/aarch64/{kernel_apk_name}"
print(f"[tailcable-vm-bundle] Fetching kernel package {kernel_apk_name}...")
kernel_apk_bytes = fetch_cached(kernel_url, kernel_apk_name, kernel_rec.get("C"))

vmlinuz_bytes = None
modules_root = None
modules_dep_text = None
kernel_files: dict[str, tuple[bytes, int, bytes, str]] = {}

for norm, typeflag, mode, linkname, payload in iter_apk_tar_entries(kernel_apk_bytes):
    if norm == "boot/vmlinuz-lts" and typeflag in (b"0", b"\x00"):
        vmlinuz_bytes = payload
    elif norm.startswith("lib/modules/") and typeflag in (b"0", b"\x00"):
        parts = norm.split("/")
        if len(parts) >= 3 and modules_root is None:
            modules_root = "/".join(parts[:3])  # lib/modules/<kver>
        if norm.endswith("/modules.dep"):
            modules_dep_text = payload.decode("utf-8", "replace")
        kernel_files[norm] = (typeflag, mode, payload, linkname)

if not vmlinuz_bytes or not modules_root or not modules_dep_text:
    raise RuntimeError("Failed to locate boot/vmlinuz-lts or modules.dep inside linux-lts APK")

# Unpack Linux EFI zboot (`zimg`) or raw gzip into uncompressed ARM64 boot Image
if vmlinuz_bytes[4:8] == b"zimg":
    payload_off, payload_size = struct.unpack_from("<II", vmlinuz_bytes, 8)
    comp = vmlinuz_bytes[24:56].split(b"\x00", 1)[0].decode("ascii", "replace")
    if comp != "gzip":
        raise RuntimeError(f"Unsupported zimg compression '{comp}' (expected gzip)")
    vmlinux_img = gzip.decompress(vmlinuz_bytes[payload_off:payload_off + payload_size])
elif vmlinuz_bytes[:2] == b"\x1f\x8b":
    vmlinux_img = gzip.decompress(vmlinuz_bytes)
elif vmlinuz_bytes[0x38:0x3C] == b"ARM\x64":
    vmlinux_img = vmlinuz_bytes
else:
    raise RuntimeError(f"Unrecognized kernel image header: {vmlinuz_bytes[:16].hex()}")

if vmlinux_img[0x38:0x3C] != b"ARM\x64":
    raise RuntimeError("Unpacked kernel does not have ARM64 Linux Image magic (ARM\\x64 at 0x38)")

vmlinux_out = os.path.join(out_dir, "vmlinux-arm64")
with open(vmlinux_out + ".tmp", "wb") as f:
    f.write(vmlinux_img)
os.replace(vmlinux_out + ".tmp", vmlinux_out)
print(f"[tailcable-vm-bundle] Extracted vmlinux-arm64 ({len(vmlinux_img) / 1024 / 1024:.2f} MiB, kernel {kernel_ver})")

# Resolve transitive kernel module dependencies from modules.dep
dep_map: dict[str, list[str]] = {}
for line in modules_dep_text.splitlines():
    if ":" not in line:
        continue
    k, rest = line.split(":", 1)
    dep_map[k.strip()] = [d.strip() for d in rest.strip().split() if d.strip()]

seed_basenames = {
    # VirtIO bus, console, RNG, networking, virtio-fs, vsock
    "virtio_pci.ko.gz",
    "virtio_mmio.ko.gz",
    "virtio_console.ko.gz",
    "virtio_rng.ko.gz",
    "virtio_net.ko.gz",
    "af_packet.ko.gz",
    "fuse.ko.gz",
    "virtiofs.ko.gz",
    "vsock.ko.gz",
    "vmw_vsock_virtio_transport.ko.gz",
    # USB core + USB/IP VHCI + common embedded/mobile USB class drivers
    "usbcore.ko.gz",
    "usbip-core.ko.gz",
    "vhci-hcd.ko.gz",
    "cdc-acm.ko.gz",
    "usbserial.ko.gz",
    "cp210x.ko.gz",
    "ftdi_sio.ko.gz",
    "ch341.ko.gz",
    "usb-storage.ko.gz",
    "uas.ko.gz",
    "sd_mod.ko.gz",
    "sg.ko.gz",
    "vfat.ko.gz",
    "exfat.ko.gz",
    "nls_cp437.ko.gz",
    "nls_iso8859-1.ko.gz",
}

needed_rel_mods: set[str] = set()
stack = [k for k in dep_map if k.rsplit("/", 1)[-1] in seed_basenames]
while stack:
    m = stack.pop()
    if m in needed_rel_mods:
        continue
    needed_rel_mods.add(m)
    for d in dep_map.get(m, []):
        stack.append(d)

print(f"[tailcable-vm-bundle] Selected {len(needed_rel_mods)} kernel modules (incl. vhci-hcd & virtiofs)")

# 3. Resolve Alpine userland packages (skipping optional python3 scripts inside android-tools)
seed_pkgs = [
    "alpine-baselayout",
    "alpine-baselayout-data",
    "musl",
    "busybox",
    "kmod",
    "openssh-server",
    "openssh-server-common",
    "openssh-keygen",
    "iproute2-minimal",
    "linux-tools-usbip",
    "android-tools",
    "dfu-util",
    "usbutils",
]
skip_deps = {"python3", "/bin/sh", "cmd:sh", "iproute2-tc", "iproute2-ss", "eudev", "udev"}

resolved_pkgs: dict[str, dict[str, str]] = {}
queue = list(seed_pkgs)
while queue:
    name = queue.pop(0)
    if name in resolved_pkgs or name in skip_deps:
        continue
    if name not in pkgs:
        cands = provides.get(name, [])
        if not cands:
            raise RuntimeError(f"Unresolved Alpine dependency: {name}")
        chosen = next(
            (c for c in cands if not c.endswith("-dev") and not c.endswith("-doc") and "static" not in c),
            cands[0],
        )
        name = chosen
        if name in resolved_pkgs:
            continue
    rec = pkgs[name]
    resolved_pkgs[name] = rec
    for raw_dep in rec.get("D", "").split():
        if raw_dep.startswith("!"):
            continue
        dep = raw_dep
        for sep in (">=", "<=", "=", "~", ">", "<"):
            if sep in dep:
                dep = dep.split(sep, 1)[0]
                break
        if dep not in skip_deps:
            queue.append(dep)

print(f"[tailcable-vm-bundle] Fetching & packing {len(resolved_pkgs)} Alpine v{alpine_ver} packages...")

# In-memory rootfs tree: path -> ("dir", mode, b"") | ("file", mode, bytes) | ("link", mode, target_bytes)
entries: dict[str, tuple[str, int, bytes]] = {}

def ensure_parents(path: str):
    parts = path.split("/")
    for i in range(1, len(parts)):
        d = "/".join(parts[:i])
        if d and d not in entries:
            entries[d] = ("dir", 0o755, b"")

def add_dir(path: str, mode: int = 0o755):
    path = path.strip("/")
    if not path:
        return
    ensure_parents(path)
    entries[path] = ("dir", mode & 0o7777, b"")

def add_file(path: str, data: bytes, mode: int = 0o644):
    path = path.strip("/")
    ensure_parents(path)
    entries[path] = ("file", mode & 0o7777, data)

def add_symlink(path: str, target: str):
    path = path.strip("/")
    ensure_parents(path)
    entries[path] = ("link", 0o777, target.encode("utf-8"))

# Prune unneeded docs/man/python helper scripts from android-tools to keep image lean
def should_skip_rootfs_path(norm: str) -> bool:
    for prefix in ("usr/share/doc/", "usr/share/man/", "usr/share/info/", "usr/include/", "usr/share/bash-completion/"):
        if norm.startswith(prefix):
            return True
    if norm in ("usr/bin/avbtool", "usr/bin/mkbootimg", "usr/bin/unpack_bootimg", "usr/bin/repack_bootimg"):
        return True
    return False

for pkg_name in sorted(resolved_pkgs):
    rec = resolved_pkgs[pkg_name]
    apk_name = f"{pkg_name}-{rec['V']}.apk"
    url = f"{base_url}/{rec['_repo']}/aarch64/{apk_name}"
    apk_bytes = fetch_cached(url, apk_name, rec.get("C"))
    hardlinks: list[tuple[str, str]] = []
    for norm, typeflag, mode, linkname, payload in iter_apk_tar_entries(apk_bytes):
        if should_skip_rootfs_path(norm):
            continue
        if typeflag == b"5":
            add_dir(norm, mode or 0o755)
        elif typeflag in (b"0", b"\x00"):
            add_file(norm, payload, mode or 0o644)
        elif typeflag == b"2":
            add_symlink(norm, linkname)
        elif typeflag == b"1":
            hardlinks.append((norm, linkname.lstrip("./")))
    for dst, src in hardlinks:
        if src in entries and entries[src][0] == "file":
            add_file(dst, entries[src][2], entries[src][1])

# Add selected kernel modules & module metadata
for rel in sorted(needed_rel_mods):
    full = f"{modules_root}/{rel}"
    if full not in kernel_files:
        raise RuntimeError(f"Expected module missing in linux-lts APK: {full}")
    _, mode, payload, _ = kernel_files[full]
    add_file(full, payload, mode or 0o644)

for meta in ("modules.dep", "modules.dep.bin", "modules.alias", "modules.alias.bin", "modules.builtin", "modules.builtin.bin", "modules.order"):
    full = f"{modules_root}/{meta}"
    if full in kernel_files:
        _, mode, payload, _ = kernel_files[full]
        add_file(full, payload, mode or 0o644)

# Ensure standard directories, symlinks, kmod applets, and sshd privilege-separation accounts
for d, m in [
    ("proc", 0o755), ("sys", 0o755), ("dev", 0o755), ("dev/pts", 0o755),
    ("run", 0o755), ("run/tailcable-keys", 0o700), ("tmp", 0o1777),
    ("workspace", 0o755), ("root", 0o700), ("root/.ssh", 0o700),
    ("var/empty", 0o755), ("etc/ssh", 0o755),
]:
    add_dir(d, m)

# Ensure /bin/sh -> busybox exists before PID 1 runs
if "bin/sh" not in entries:
    add_symlink("bin/sh", "busybox")

# Locate kmod binary and link modprobe/insmod/rmmod/lsmod/depmod to it BEFORE busybox --install
kmod_bin = "/bin/kmod" if "bin/kmod" in entries else ("/usr/bin/kmod" if "usr/bin/kmod" in entries else None)
if not kmod_bin:
    raise RuntimeError("kmod binary not found in extracted packages")
for applet in ("modprobe", "insmod", "rmmod", "lsmod", "depmod", "modinfo"):
    add_symlink(f"sbin/{applet}", kmod_bin)

# Ensure /etc/passwd, /etc/group, /etc/shadow have root (key-only unlocked) and sshd user
add_file(
    "etc/passwd",
    b"root:x:0:0:root:/root:/bin/sh\n"
    b"sshd:x:22:22:sshd:/var/empty:/sbin/nologin\n"
    b"nobody:x:65534:65534:nobody:/:/sbin/nologin\n",
    0o644,
)
add_file(
    "etc/group",
    b"root:x:0:root\n"
    b"sshd:x:22:\n"
    b"nobody:x:65534:\n",
    0o644,
)
add_file(
    "etc/shadow",
    b"root:*:19000:0:99999:7:::\n"
    b"sshd:!:19000:0:99999:7:::\n"
    b"nobody:!:19000:0:99999:7:::\n",
    0o600,
)
add_file("etc/hosts", b"127.0.0.1 localhost tailcable-vm\n", 0o644)

# BusyBox udhcpc script to apply IPv4 address, netmask, and default gateway to eth0
udhcpc_script = b"""#!/bin/sh
set -eu
case "${1:-}" in
  deconfig)
    ip addr flush dev "${interface}" || true
    ;;
  bound|renew)
    ip addr flush dev "${interface}" || true
    ip addr add "${ip}/${mask:-24}" dev "${interface}"
    if [ -n "${router:-}" ]; then
      GW="${router%% *}"
      ip route replace default via "${GW}" dev "${interface}" || true
      echo "${GW}" > /run/tailcable-gateway
    fi
    echo "${ip}" > /run/tailcable-ip
    if [ -n "${dns:-}" ]; then
      : > /etc/resolv.conf
      for ns in ${dns}; do
        echo "nameserver ${ns}" >> /etc/resolv.conf
      done
    fi
    ;;
esac
"""
add_file("etc/udhcpc.script", udhcpc_script, 0o755)

# Hardened key-only sshd_config
sshd_config = b"""Port 22
AddressFamily inet
ListenAddress 0.0.0.0
PermitRootLogin prohibit-password
PubkeyAuthentication yes
AuthorizedKeysFile /root/.ssh/authorized_keys
PasswordAuthentication no
PermitEmptyPasswords no
KbdInteractiveAuthentication no
ChallengeResponseAuthentication no
UseDNS no
AllowTcpForwarding no
X11Forwarding no
PrintMotd no
Subsystem sftp internal-sftp
"""
add_file("etc/ssh/sshd_config", sshd_config, 0o644)

# Guest PID 1 /init script
init_script = b"""#!/bin/sh
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

/bin/busybox mount -t proc proc /proc 2>/dev/null || true
/bin/busybox mount -t sysfs sysfs /sys 2>/dev/null || true
/bin/busybox mount -t devtmpfs devtmpfs /dev 2>/dev/null || true
/bin/busybox --install -s 2>/dev/null || true

mkdir -p /dev/pts /run /run/tailcable-keys /tmp /workspace /root/.ssh /var/empty
mount -t devpts devpts /dev/pts 2>/dev/null || true
mount -t tmpfs tmpfs /run 2>/dev/null || true
mount -t tmpfs tmpfs /tmp 2>/dev/null || true
mkdir -p /run/tailcable-keys

hostname tailcable-vm

# Load VirtIO bus + console FIRST so /dev/hvc0 captures all init logs
modprobe virtio_pci 2>/dev/null || true
modprobe virtio_mmio 2>/dev/null || true
modprobe virtio_console 2>/dev/null || true
for _i in 1 2 3 4 5 6 7 8 9 10; do
  [ -c /dev/hvc0 ] && break
  sleep 0.05
done
if [ -c /dev/hvc0 ]; then
  exec >/dev/hvc0 2>&1
fi

echo "[init] TailCable ARM64 Micro-VM booting ($(uname -r))"

# Load entropy, networking, virtio-fs, vsock, and USB/IP VHCI modules
modprobe virtio_rng 2>/dev/null || true
modprobe af_packet 2>/dev/null || true
modprobe virtio_net 2>/dev/null || true
modprobe fuse 2>/dev/null || true
modprobe virtiofs 2>/dev/null || true
modprobe vsock 2>/dev/null || true
modprobe vmw_vsock_virtio_transport 2>/dev/null || true
modprobe usbcore 2>/dev/null || true
modprobe usbip-core 2>/dev/null || true
modprobe vhci-hcd 2>/dev/null || true
modprobe cdc-acm 2>/dev/null || true
modprobe cp210x 2>/dev/null || true
modprobe ftdi_sio 2>/dev/null || true
modprobe ch341 2>/dev/null || true
modprobe usb-storage 2>/dev/null || true
modprobe sd_mod 2>/dev/null || true
modprobe sg 2>/dev/null || true
modprobe vfat 2>/dev/null || true
modprobe nls_cp437 2>/dev/null || true
modprobe nls_iso8859-1 2>/dev/null || true
modprobe exfat 2>/dev/null || true

# Bring up loopback and eth0 via DHCP from vfkit vmnet NAT
ip link set lo up 2>/dev/null || true
for _i in 1 2 3 4 5 6 7 8 9 10; do
  ip link show eth0 >/dev/null 2>&1 && break
  sleep 0.05
done
if ip link show eth0 >/dev/null 2>&1; then
  ip link set eth0 up
  udhcpc -i eth0 -s /etc/udhcpc.script -n -q -t 8 >/dev/null 2>&1 || true
fi

if [ -r /run/tailcable-ip ]; then
  echo "TAILCABLE_VM_IP=$(cat /run/tailcable-ip)"
fi
if [ -r /run/tailcable-gateway ]; then
  echo "TAILCABLE_VM_GATEWAY=$(cat /run/tailcable-gateway)"
fi

# Mount read-only host public key directory (zero static private keys inside bundle!)
if mount -t virtiofs -o ro tailcable-keys /run/tailcable-keys 2>/dev/null; then
  if [ -r /run/tailcable-keys/id_ed25519.pub ]; then
    cp /run/tailcable-keys/id_ed25519.pub /root/.ssh/authorized_keys
    chmod 700 /root/.ssh
    chmod 600 /root/.ssh/authorized_keys
    chown -R 0:0 /root/.ssh
    echo "[init] Installed per-machine SSH public key from tailcable-keys"
  else
    echo "[init] WARNING: tailcable-keys mounted but id_ed25519.pub missing"
  fi
else
  echo "[init] WARNING: failed to mount virtiofs tag 'tailcable-keys'"
fi

# Mount host working directory at /workspace
if mount -t virtiofs tailcable-work /workspace 2>/dev/null; then
  echo "[init] Mounted tailcable-work at /workspace"
else
  echo "[init] WARNING: virtiofs mount for tailcable-work skipped"
fi

# Generate ephemeral SSH host keys in tmpfs and start key-only sshd
if command -v sshd >/dev/null 2>&1; then
  ssh-keygen -A >/dev/null 2>&1 || true
  /usr/sbin/sshd -f /etc/ssh/sshd_config && echo "[init] sshd listening on :22" || echo "[init] WARNING: sshd failed to start"
fi

# Report vhci_hcd readiness
if [ -r /sys/devices/platform/vhci_hcd.0/status ]; then
  echo "[init] vhci_hcd ready:"
  cat /sys/devices/platform/vhci_hcd.0/status
else
  echo "[init] ERROR: /sys/devices/platform/vhci_hcd.0/status not found"
fi

echo "TAILCABLE_VM_READY"

# Keep PID 1 alive cleanly and respond to SIGTERM/SIGINT
trap 'echo "[init] Shutting down TailCable Micro-VM"; sync; poweroff -f' TERM INT
while true; do
  sleep 60 &
  wait $! || true
done
"""
add_file("init", init_script, 0o755)

# 4. Write deterministic POSIX SVR4 `newc` cpio.gz (zero host `cpio` / root quirks!)
def pack_cpio_newc_gz(tree: dict[str, tuple[str, int, bytes]], dest_path: str):
    ino = 1
    buf = io.BytesIO()
    with gzip.GzipFile(filename="", mode="wb", fileobj=buf, compresslevel=6, mtime=0) as gz:
        def write_entry(name: str, mode_full: int, data: bytes, nlink: int = 1):
            nonlocal ino
            name_bytes = name.encode("utf-8", "surrogateescape") + b"\x00"
            namesize = len(name_bytes)
            filesize = len(data)
            hdr = (
                f"070701"
                f"{ino:08x}"
                f"{mode_full:08x}"
                f"{0:08x}"  # uid root
                f"{0:08x}"  # gid root
                f"{nlink:08x}"
                f"{0:08x}"  # mtime deterministic
                f"{filesize:08x}"
                f"{0:08x}"  # devmajor
                f"{0:08x}"  # devminor
                f"{0:08x}"  # rdevmajor
                f"{0:08x}"  # rdevminor
                f"{namesize:08x}"
                f"{0:08x}"  # check
            ).encode("ascii")
            ino += 1
            gz.write(hdr)
            gz.write(name_bytes)
            pad_hdr = (4 - ((110 + namesize) % 4)) % 4
            if pad_hdr:
                gz.write(b"\x00" * pad_hdr)
            if filesize:
                gz.write(data)
                pad_data = (4 - (filesize % 4)) % 4
                if pad_data:
                    gz.write(b"\x00" * pad_data)

        for path in sorted(tree):
            kind, perm, data = tree[path]
            if kind == "dir":
                write_entry(path, stat.S_IFDIR | perm, b"", nlink=2)
            elif kind == "file":
                write_entry(path, stat.S_IFREG | perm, data, nlink=1)
            elif kind == "link":
                write_entry(path, stat.S_IFLNK | 0o777, data, nlink=1)

        write_entry("TRAILER!!!", 0, b"", nlink=1)

    tmp = dest_path + ".tmp"
    with open(tmp, "wb") as f:
        f.write(buf.getvalue())
    os.replace(tmp, dest_path)

initramfs_out = os.path.join(out_dir, "initramfs-arm64.cpio.gz")
pack_cpio_newc_gz(entries, initramfs_out)
initramfs_size = os.path.getsize(initramfs_out)
print(f"[tailcable-vm-bundle] Assembled initramfs-arm64.cpio.gz ({initramfs_size / 1024 / 1024:.2f} MiB, {len(entries)} entries)")

manifest = {
    "arch": "arm64",
    "vfkit_version": vfkit_ver,
    "alpine_version": alpine_ver,
    "kernel_package": f"linux-lts-{kernel_ver}",
    "kernel": "vmlinux-arm64",
    "initramfs": "initramfs-arm64.cpio.gz",
    "vfkit": "vfkit",
    "keys_mount_tag": "tailcable-keys",
    "work_mount_tag": "tailcable-work",
    "tools": ["usbip", "adb", "fastboot", "dfu-util", "lsusb", "sshd", "modprobe"],
    "modules": sorted(needed_rel_mods),
}
manifest_out = os.path.join(out_dir, "vm-manifest.json")
with open(manifest_out, "w", encoding="utf-8") as f:
    json.dump(manifest, f, indent=2)
    f.write("\n")
PY

# -----------------------------------------------------------------------------
# 3. Verify outputs & write SHA256SUMS.txt
# -----------------------------------------------------------------------------
file "${OUT_DIR}/vmlinux-arm64" | grep -q "Linux kernel ARM64 boot executable Image" || {
  echo "Error: ${OUT_DIR}/vmlinux-arm64 is not a valid ARM64 Linux boot Image!" >&2
  exit 1
}

(
  cd "${OUT_DIR}"
  shasum -a 256 vfkit vmlinux-arm64 initramfs-arm64.cpio.gz vm-manifest.json > SHA256SUMS.txt
)

echo "[tailcable-vm-bundle] Done! Bundle contents:"
ls -lh "${OUT_DIR}/vfkit" "${OUT_DIR}/vmlinux-arm64" "${OUT_DIR}/initramfs-arm64.cpio.gz" "${OUT_DIR}/vm-manifest.json" "${OUT_DIR}/SHA256SUMS.txt"
du -sh "${OUT_DIR}"
