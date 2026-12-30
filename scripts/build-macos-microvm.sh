#!/usr/bin/env bash
# =============================================================================
# TailCable macOS Lightweight Linux Micro-VM Image Builder (vfkit)
# =============================================================================
# Builds a minimal Linux kernel (with CONFIG_USBIP_CORE=y and
# CONFIG_USBIP_VHCI_HCD=y + virtio-fs / virtio-vsock / virtio-net) and an
# Alpine-based initramfs pre-loaded with flashing & debugging tools:
#   - android-tools (adb, fastboot)
#   - dfu-util
#   - esptool
#   - openocd
#   - usbutils (lsusb) & linux-tools-usbip (usbip)
#
# Output artifacts (default: ~/.local/share/tailcable/vm):
#   - vmlinux-<arch>          Uncompressed Linux kernel for vfkit
#   - initramfs-<arch>.cpio.gz Compressed initramfs root filesystem
#   - id_ed25519(.pub)        Dedicated SSH keypair for key-only `tailcable exec`
#   - vm-manifest.json        Build metadata consumed by `tailcable vm up`
#
# Usage:
#   ./scripts/build-macos-microvm.sh [--arch arm64|x86_64] [--out-dir DIR] [--dry-run]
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

OUT_DIR="${TAILCABLE_VM_DIR:-${HOME}/.local/share/tailcable/vm}"
ALPINE_VERSION="${ALPINE_VERSION:-3.21}"
KERNEL_VERSION="${KERNEL_VERSION:-6.12.11}"
DRY_RUN=0
CONTAINER_ENGINE=""

usage() {
  cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Build a minimal Linux kernel + Alpine initramfs for TailCable's macOS vfkit Micro-VM.

Options:
  --arch <arm64|x86_64>     Target architecture (default: ${ARCH})
  --out-dir <path>          Output directory (default: ${OUT_DIR})
  --alpine <version>        Alpine release version (default: ${ALPINE_VERSION})
  --kernel <version>        Linux kernel version (default: ${KERNEL_VERSION})
  --engine <docker|podman>  Container runtime used for cross-building Linux artifacts
  --dry-run                 Print resolved configuration and build steps without executing
  -h, --help                Show this help message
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
    --alpine)
      ALPINE_VERSION="${2:?--alpine requires a value}"
      shift 2
      ;;
    --kernel)
      KERNEL_VERSION="${2:?--kernel requires a value}"
      shift 2
      ;;
    --engine)
      CONTAINER_ENGINE="${2:?--engine requires a value}"
      shift 2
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

case "${ARCH}" in
  arm64)
    DOCKER_PLATFORM="linux/arm64"
    KERNEL_ARCH="arm64"
    KERNEL_IMAGE_REL="arch/arm64/boot/Image"
    ;;
  x86_64)
    DOCKER_PLATFORM="linux/amd64"
    KERNEL_ARCH="x86_64"
    KERNEL_IMAGE_REL="arch/x86_64/boot/bzImage"
    ;;
  *)
    echo "Unsupported --arch '${ARCH}'. Expected arm64 or x86_64." >&2
    exit 1
    ;;
esac

if [[ -z "${CONTAINER_ENGINE}" ]]; then
  if command -v docker >/dev/null 2>&1; then
    CONTAINER_ENGINE="docker"
  elif command -v podman >/dev/null 2>&1; then
    CONTAINER_ENGINE="podman"
  elif command -v orbctl >/dev/null 2>&1; then
    CONTAINER_ENGINE="docker"
  fi
fi

cat <<EOF
[tailcable-vm] Build Configuration
  Architecture    : ${ARCH} (${DOCKER_PLATFORM})
  Alpine Version  : ${ALPINE_VERSION}
  Linux Kernel    : ${KERNEL_VERSION}
  Output Dir      : ${OUT_DIR}
  Container Tool  : ${CONTAINER_ENGINE:-<none detected>}
  Required Kconfig: CONFIG_USB_SUPPORT=y, CONFIG_USB=y, CONFIG_USBIP_CORE=y,
                    CONFIG_USBIP_VHCI_HCD=y, CONFIG_USBIP_VHCI_HC_PORTS=8,
                    CONFIG_USBIP_VHCI_NR_HCS=1, CONFIG_VIRTIO_FS=y,
                    CONFIG_FUSE_FS=y, CONFIG_VIRTIO_VSOCKETS=y, CONFIG_VIRTIO_NET=y
  Guest Packages  : android-tools (adb/fastboot), dfu-util, esptool, openocd,
                    usbutils, linux-tools-usbip, openssh-server, iproute2
EOF

if [[ "${DRY_RUN}" -eq 1 ]]; then
  echo "[tailcable-vm] --dry-run specified; exiting before container build."
  exit 0
fi

if [[ -z "${CONTAINER_ENGINE}" ]] || ! command -v "${CONTAINER_ENGINE}" >/dev/null 2>&1; then
  cat >&2 <<EOF
Error: Neither 'docker' nor 'podman' was found on PATH.
Install one to cross-compile the Linux kernel + Alpine initramfs on macOS:
  brew install --cask orbstack   # or: brew install podman && podman machine init && podman machine start
  brew install vfkit             # Apple Virtualization.framework Micro-VM runner
EOF
  exit 1
fi

mkdir -p "${OUT_DIR}"
WORK_TMP="$(mktemp -d "${TMPDIR:-/tmp}/tailcable-vm-build.XXXXXX")"
trap 'rm -rf "${WORK_TMP}"' EXIT

# Generate a dedicated ed25519 SSH keypair for key-only BatchMode `tailcable exec`
SSH_KEY_PATH="${OUT_DIR}/id_ed25519"
if [[ ! -f "${SSH_KEY_PATH}" || ! -f "${SSH_KEY_PATH}.pub" ]]; then
  if ! command -v ssh-keygen >/dev/null 2>&1; then
    echo "Error: 'ssh-keygen' is required to generate the Micro-VM SSH keypair." >&2
    exit 1
  fi
  rm -f "${SSH_KEY_PATH}" "${SSH_KEY_PATH}.pub"
  ssh-keygen -q -t ed25519 -N "" -C "tailcable-microvm" -f "${SSH_KEY_PATH}"
  chmod 600 "${SSH_KEY_PATH}"
fi
cp "${SSH_KEY_PATH}.pub" "${WORK_TMP}/authorized_keys"

# Generate minimal kernel config fragment ensuring vhci_hcd + virtio-fs + vsock are built-in.
cat > "${WORK_TMP}/tailcable-vm.config" <<'EOF'
# Core virtualisation & console
CONFIG_VIRTIO=y
CONFIG_VIRTIO_PCI=y
CONFIG_VIRTIO_MMIO=y
CONFIG_VIRTIO_NET=y
CONFIG_VIRTIO_CONSOLE=y
CONFIG_HW_RANDOM_VIRTIO=y
CONFIG_SERIAL_AMBA_PL011=y
CONFIG_SERIAL_AMBA_PL011_CONSOLE=y
CONFIG_SERIAL_8250=y
CONFIG_SERIAL_8250_CONSOLE=y

# Host workspace sharing via virtio-fs
CONFIG_FUSE_FS=y
CONFIG_VIRTIO_FS=y

# Host<->Guest control/data channel via virtio-vsock & TCP
CONFIG_NET=y
CONFIG_INET=y
CONFIG_UNIX=y
CONFIG_VSOCKETS=y
CONFIG_VIRTIO_VSOCKETS=y

# USB core + USB/IP Virtual Host Controller (built-in for instant boot)
CONFIG_USB_SUPPORT=y
CONFIG_USB=y
CONFIG_USB_COMMON=y
CONFIG_USB_ANNOUNCE_NEW_DEVICES=y
CONFIG_USB_ACM=y
CONFIG_USB_SERIAL=y
CONFIG_USB_SERIAL_GENERIC=y
CONFIG_USB_SERIAL_CP210X=y
CONFIG_USB_SERIAL_FTDI_SIO=y
CONFIG_USB_SERIAL_CH341=y
CONFIG_USBIP_CORE=y
CONFIG_USBIP_VHCI_HCD=y
CONFIG_USBIP_VHCI_HC_PORTS=8
CONFIG_USBIP_VHCI_NR_HCS=1
EOF

# Generate the /init PID 1 script for the initramfs.
cat > "${WORK_TMP}/init" <<'EOF'
#!/bin/sh
set -eu

export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev
mkdir -p /dev/pts /run /tmp /workspace
mount -t devpts devpts /dev/pts
mount -t tmpfs tmpfs /run
mount -t tmpfs tmpfs /tmp

hostname tailcable-vm

# Bring up loopback and virtio-net (DHCP from vfkit NAT)
ip link set lo up
if ip link show eth0 >/dev/null 2>&1; then
  ip link set eth0 up
  udhcpc -i eth0 -n -q -t 5 || true
fi

# Mount host working directory exposed by vfkit virtio-fs
if grep -q virtiofs /proc/filesystems; then
  mount -t virtiofs tailcable-work /workspace || echo "[init] virtiofs mount skipped"
fi

# Ensure vhci_hcd is active (built-in or module)
modprobe vhci-hcd 2>/dev/null || true
if [ -r /sys/devices/platform/vhci_hcd.0/status ]; then
  echo "[init] vhci_hcd ready ($(wc -l < /sys/devices/platform/vhci_hcd.0/status) lines)"
else
  echo "[init] WARNING: /sys/devices/platform/vhci_hcd.0/status not found"
fi

# Generate ephemeral SSH host keys and launch key-only sshd for `tailcable exec`
if command -v sshd >/dev/null 2>&1; then
  ssh-keygen -A >/dev/null 2>&1 || true
  /usr/sbin/sshd \
    -o PermitRootLogin=prohibit-password \
    -o PubkeyAuthentication=yes \
    -o PasswordAuthentication=no \
    -o PermitEmptyPasswords=no || true
fi

echo "[init] TailCable Micro-VM boot complete."
exec /bin/sh
EOF
chmod +x "${WORK_TMP}/init"

# Generate the in-container builder script that builds kernel + initramfs.
cat > "${WORK_TMP}/build-inside-container.sh" <<EOF
#!/bin/sh
set -eu

apk add --no-cache \
  bash bc bison build-base cpio curl flex gmp-dev gzip linux-headers \
  mpc1-dev mpfr-dev ncurses-dev openssl-dev perl python3 xz

# ---------------------------------------------------------------------------
# 1. Build minimal Linux kernel with built-in USB/IP VHCI + virtio-fs + vsock
# ---------------------------------------------------------------------------
KVER="${KERNEL_VERSION}"
KMAJOR="\$(echo "\${KVER}" | cut -d. -f1)"
mkdir -p /build/kernel
cd /build/kernel

if [ ! -f "linux-\${KVER}.tar.xz" ]; then
  curl -fL "https://cdn.kernel.org/pub/linux/kernel/v\${KMAJOR}.x/linux-\${KVER}.tar.xz" \
    -o "linux-\${KVER}.tar.xz"
fi
tar -xf "linux-\${KVER}.tar.xz"
cd "linux-\${KVER}"

make ARCH="${KERNEL_ARCH}" defconfig
scripts/kconfig/merge_config.sh -m .config /work/tailcable-vm.config
make ARCH="${KERNEL_ARCH}" olddefconfig
make -j"\$(nproc)" ARCH="${KERNEL_ARCH}" "$(basename "${KERNEL_IMAGE_REL}")"
cp "${KERNEL_IMAGE_REL}" "/out/vmlinux-${ARCH}"

# ---------------------------------------------------------------------------
# 2. Assemble Alpine initramfs with flashing/debugging tools
# ---------------------------------------------------------------------------
ROOTFS="/build/rootfs"
mkdir -p "\${ROOTFS}/etc/apk"
cat > "\${ROOTFS}/etc/apk/repositories" <<REPOS
https://dl-cdn.alpinelinux.org/alpine/v${ALPINE_VERSION}/main
https://dl-cdn.alpinelinux.org/alpine/v${ALPINE_VERSION}/community
REPOS

apk --root "\${ROOTFS}" --initdb --no-cache \
  --keys-dir /etc/apk/keys \
  add alpine-baselayout busybox musl iproute2 usbutils openssh-server \
      dfu-util openocd python3 android-tools esptool linux-tools-usbip

cp /work/init "\${ROOTFS}/init"
chmod +x "\${ROOTFS}/init"
mkdir -p "\${ROOTFS}/proc" "\${ROOTFS}/sys" "\${ROOTFS}/dev" "\${ROOTFS}/workspace" "\${ROOTFS}/root/.ssh"
cp /work/authorized_keys "\${ROOTFS}/root/.ssh/authorized_keys"
chmod 700 "\${ROOTFS}/root/.ssh"
chmod 600 "\${ROOTFS}/root/.ssh/authorized_keys"
chown -R 0:0 "\${ROOTFS}/root/.ssh"
# Unlock root account in /etc/shadow for key-only login ('*' disables passwords while allowing pubkey auth)
if [ -f "\${ROOTFS}/etc/shadow" ]; then
  sed -i 's/^root:!:/root:*:/' "\${ROOTFS}/etc/shadow"
fi

(
  cd "\${ROOTFS}"
  find . -print0 | cpio --null -ov --format=newc | gzip -9 > "/out/initramfs-${ARCH}.cpio.gz"
)
EOF
chmod +x "${WORK_TMP}/build-inside-container.sh"

echo "[tailcable-vm] Launching ${CONTAINER_ENGINE} build (${DOCKER_PLATFORM})..."
"${CONTAINER_ENGINE}" run --rm \
  --platform "${DOCKER_PLATFORM}" \
  -v "${WORK_TMP}:/work:ro" \
  -v "${OUT_DIR}:/out:rw" \
  "alpine:${ALPINE_VERSION}" \
  /bin/sh /work/build-inside-container.sh

cat > "${OUT_DIR}/vm-manifest.json" <<EOF
{
  "arch": "${ARCH}",
  "alpine_version": "${ALPINE_VERSION}",
  "kernel_version": "${KERNEL_VERSION}",
  "kernel": "vmlinux-${ARCH}",
  "initramfs": "initramfs-${ARCH}.cpio.gz",
  "ssh_identity": "id_ed25519",
  "mount_tag": "tailcable-work",
  "tools": ["adb", "fastboot", "dfu-util", "esptool", "openocd", "usbip", "lsusb"]
}
EOF

echo "[tailcable-vm] Build complete:"
ls -lh "${OUT_DIR}/vmlinux-${ARCH}" "${OUT_DIR}/initramfs-${ARCH}.cpio.gz" "${OUT_DIR}/vm-manifest.json"
