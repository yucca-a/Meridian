#!/usr/bin/env bash
# Meridian Recovery — Universal All-Device Image Patcher (AGPL-3.0)
# Supports:
#   1) Non-A/B recovery.img (Samsung Galaxy S23/S24/S25/Fold, legacy Android)
#   2) Modern A/B vendor_boot.img v4 (OnePlus, Xiaomi, Pixel, Nothing, etc.)
#
# Usage:
#   ./meridian-patcher.sh <stock_recovery_or_vendor_boot.img> <meridian-recovery-aarch64> <output.img> [magiskboot_path]

set -euo pipefail

if [ "$#" -lt 3 ]; then
  echo "Usage: $0 <input_boot_or_vendor_boot.img> <meridian-recovery-aarch64> <output.img> [magiskboot]" >&2
  exit 1
fi

INPUT_IMG="$(realpath "$1")"
MERIDIAN_BIN="$(realpath "$2")"
OUTPUT_IMG="$3"
MAGISKBOOT="${4:-magiskboot}"

WORKDIR="$(mktemp -d /tmp/meridian_patch_XXXXXX)"
trap 'rm -rf "$WORKDIR"' EXIT
cd "$WORKDIR"

echo "[meridian-patcher] Unpacking $INPUT_IMG ..."
"$MAGISKBOOT" unpack -h "$INPUT_IMG"

patched=0
patch_cpio() {
  local cpio="$1"
  local listing
  listing="$("$MAGISKBOOT" cpio "$cpio" "ls /" 2>/dev/null || true)"
  if "$MAGISKBOOT" cpio "$cpio" "exists system/bin/recovery" 2>/dev/null; then
    echo "[meridian-patcher] Grafting Meridian into $cpio -> system/bin/recovery"
    "$MAGISKBOOT" cpio "$cpio" "add 0755 system/bin/recovery $MERIDIAN_BIN"
    patched=1
  elif "$MAGISKBOOT" cpio "$cpio" "exists sbin/recovery" 2>/dev/null; then
    echo "[meridian-patcher] Grafting Meridian into $cpio -> sbin/recovery"
    "$MAGISKBOOT" cpio "$cpio" "add 0755 sbin/recovery $MERIDIAN_BIN"
    patched=1
  fi
}

# Case 1: Standard boot/recovery image (single ramdisk.cpio)
if [ -f ramdisk.cpio ]; then
  patch_cpio ramdisk.cpio
  if [ "$patched" -eq 0 ]; then
    echo "[meridian-patcher] No existing recovery binary found; injecting system/bin/recovery"
    "$MAGISKBOOT" cpio ramdisk.cpio "mkdir 0755 system" || true
    "$MAGISKBOOT" cpio ramdisk.cpio "mkdir 0755 system/bin" || true
    "$MAGISKBOOT" cpio ramdisk.cpio "add 0755 system/bin/recovery $MERIDIAN_BIN"
    patched=1
  fi
fi

# Case 2: Modern A/B vendor_boot v4 multi-fragment ramdisks (ramdisk.cpio.*)
for frag in ramdisk.cpio.*; do
  [ -f "$frag" ] || continue
  patch_cpio "$frag"
done

if [ "$patched" -eq 0 ]; then
  echo "[meridian-patcher] ERROR: No ramdisk fragment with recovery binary found in $INPUT_IMG" >&2
  exit 2
fi

echo "[meridian-patcher] Repacking -> $OUTPUT_IMG ..."
"$MAGISKBOOT" repack "$INPUT_IMG" new-image.img
cp -f new-image.img "$OUTPUT_IMG"
echo "[meridian-patcher] Done! Patched image ready at: $OUTPUT_IMG"
