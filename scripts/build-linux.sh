#!/usr/bin/env bash
# Assemble a bootable Linux from official Alpine packages: their unmodified
# riscv64 kernel, and an initramfs made of their minimal root filesystem, the
# virtio modules this machine uses, and scripts/linux-init as /init.
#
# Nothing downloaded is executed on the host.
#
# Output: third_party/linux/Image and third_party/linux/initramfs.cpio.gz
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIR="$ROOT/third_party/linux"
ALPINE=https://dl-cdn.alpinelinux.org/alpine/v3.25
KERNEL=linux-lts-7.3.11-r0.apk
KERNEL_SHA=98e7a83aa78d8bf7068a4183bda673654113e22a72638e73dba4801fe94c6b97
ROOTFS=alpine-minirootfs-3.25.1-riscv64.tar.gz
ROOTFS_SHA=a063c755016f21902d3fee36674737e9dffd2008b610eeefe59221512c93cd72

fetch() { # <url> <file> <sha256>
  [ -f "$DIR/download/$2" ] || curl -fL --progress-bar -o "$DIR/download/$2" "$1"
  echo "$3  $DIR/download/$2" | shasum -a 256 -c - >/dev/null ||
    { echo "checksum mismatch: $DIR/download/$2 (delete it to download again)"; exit 1; }
}
mkdir -p "$DIR/download"
fetch "$ALPINE/main/riscv64/$KERNEL" "$KERNEL" "$KERNEL_SHA"
fetch "$ALPINE/releases/riscv64/$ROOTFS" "$ROOTFS" "$ROOTFS_SHA"

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
mkdir "$TMP/kernel" "$TMP/root"
tar xzf "$DIR/download/$KERNEL" -C "$TMP/kernel" 2>/dev/null
tar xzf "$DIR/download/$ROOTFS" -C "$TMP/root"

gunzip -c "$TMP/kernel/boot/vmlinuz-lts" > "$DIR/Image"

# Copy the modules /init loads, with everything they depend on.
MODULES="$(cd "$TMP/kernel/lib/modules" && echo *)"
from="$TMP/kernel/lib/modules/$MODULES"; to="$TMP/root/lib/modules/$MODULES"
mkdir -p "$to"
for m in virtio_mmio virtio_blk virtio_net virtio_input evdev af_packet; do
  dep_line="$(grep "/$m\.ko" "$from/modules.dep" | grep "^[^:]*/$m\.ko")"
  for file in ${dep_line/:/ }; do
    mkdir -p "$to/$(dirname "$file")"
    cp "$from/$file" "$to/$file"
    grep "^$file:" "$from/modules.dep" >> "$TMP/deps"
  done
done
sort -u "$TMP/deps" > "$to/modules.dep"

install -m 755 "$ROOT/scripts/linux-init" "$TMP/root/init"
echo riscv-emu > "$TMP/root/etc/hostname"
(cd "$TMP/root" && find . | LC_ALL=C sort | cpio -o -H newc -R 0:0 2>/dev/null | gzip -9n) > "$DIR/initramfs.cpio.gz"

ls -l "$DIR/Image" "$DIR/initramfs.cpio.gz"
