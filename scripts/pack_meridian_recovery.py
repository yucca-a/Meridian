#!/usr/bin/env python3
"""Pack a static ARM64 meridian-recovery binary into a device's stock recovery.img
and output an Odin-flashable AP .tar archive.

Preserves 100% of the stock kernel, dtb, recovery_dtbo, vendor kernel modules,
init scripts, adbd, and fastbootd; replaces only /system/bin/recovery, bundles
the Meridian CJK font at /res/fonts/meridian.ttf, and enables root ADB for bring-up.
"""
from __future__ import annotations

import argparse
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import fetch_stock_recovery

DEVICE_PROFILES = {
    "dm1q": ("SM-S9110", "CHC", "S23", "recovery.img"),
    "dm2q": ("SM-S9160", "CHC", "S23Plus", "recovery.img"),
    "dm3q": ("SM-S9180", "CHC", "S23Ultra", "recovery.img"),
    "e1q": ("SM-S9210", "CHC", "S24", "recovery.img"),
    "e2q": ("SM-S9260", "CHC", "S24Plus", "recovery.img"),
    "e3q": ("SM-S9280", "CHC", "S24Ultra", "recovery.img"),
    "pa1q": ("SM-S9310", "CHC", "S25", "vendor_boot.img"),
    "pa2q": ("SM-S9360", "CHC", "S25Plus", "vendor_boot.img"),
    "pa3q": ("SM-S9380", "CHC", "S25Ultra", "vendor_boot.img"),
    "q6q": ("SM-F9560", "CHC", "Fold6", "recovery.img"),
}

ADB_PROP_OVERRIDES = {
    "ro.adb.secure": "0",
    "ro.debuggable": "1",
    "ro.secure": "0",
    "service.adb.root": "1",
    "persist.sys.usb.config": "adb",
}


def _patch_props_text(text: str) -> str:
    seen = set()
    out_lines = []
    for line in text.splitlines():
        stripped = line.strip()
        if "=" in stripped and not stripped.startswith("#"):
            key = stripped.split("=", 1)[0].strip()
            if key in ADB_PROP_OVERRIDES:
                out_lines.append(f"{key}={ADB_PROP_OVERRIDES[key]}")
                seen.add(key)
                continue
        out_lines.append(line)
    for k, v in ADB_PROP_OVERRIDES.items():
        if k not in seen:
            out_lines.append(f"{k}={v}")
    return "\n".join(out_lines) + "\n"


def _patch_header_permissive(header_path: Path) -> None:
    if not header_path.is_file():
        return
    lines = header_path.read_text(encoding="utf-8", errors="ignore").splitlines()
    changed = False
    for idx, line in enumerate(lines):
        if line.startswith("cmdline="):
            if "androidboot.selinux=permissive" not in line:
                lines[idx] = f"{line} androidboot.selinux=permissive".strip()
                changed = True
            break
    if changed:
        header_path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def _patch_fstab_bytes(data: bytes, *, avb: bool, decrypt: bool) -> bytes:
    """Strip AVB / fileencryption fs_mgr flags from fstab.* identically to Meridian OS."""
    def _repl(match: re.Match[bytes]) -> bytes:
        flags = match.group(4).split(b",")
        remove = {b"avb", b"avb_keys", b"verify", b"verifyatboot"} if avb else set()
        if decrypt and match.group(2) == b"/data":
            remove |= {
                b"fileencryption",
                b"metadata_encryption",
                b"forceencrypt",
                b"forcefdeorfbe",
                b"keydirectory",
                b"wrappedkey",
                b"inlinecrypt_optimized",
            }
        keep = [f for f in flags if f.partition(b"=")[0] not in remove]
        return match.group(1) + match.group(2) + match.group(3) + (b",".join(keep) or b"defaults")

    return re.sub(
        rb"(?m)^([ \t]*[^#\s]+[ \t]+)(\S+)([ \t]+\S+[ \t]+\S+[ \t]+)([^\s#]+)",
        _repl,
        data,
    )


def _patch_cpio_fstabs(magiskboot: Path, cpio_path: Path, work: Path, *, avb: bool, decrypt: bool) -> int:
    if not (avb or decrypt) or not cpio_path.is_file():
        return 0
    raw = cpio_path.read_bytes()
    pos = 0
    updates: list[str] = []
    idx = 0
    while raw[pos:pos + 6] == b"070701":
        hdr = raw[pos + 6:pos + 110]
        fields = [int(hdr[i:i + 8], 16) for i in range(0, 104, 8)]
        nstart = pos + 110
        name = raw[nstart:nstart + fields[11] - 1].decode("utf-8", errors="ignore")
        dstart = (nstart + fields[11] + 3) & ~3
        dend = dstart + fields[6]
        if dend > len(raw):
            break
        if name == "TRAILER!!!":
            break
        base = Path(name).name
        is_reg = (fields[1] >> 12) == 8
        if is_reg and (base == "recovery.fstab" or base.startswith("fstab.")):
            orig = raw[dstart:dend]
            patched = _patch_fstab_bytes(orig, avb=avb, decrypt=decrypt)
            if patched != orig:
                tmp_f = work / f"fstab-patched-{idx}"
                tmp_f.write_bytes(patched)
                mode = fields[1] & 0o7777
                updates.append(f"add {mode:o} {name} {tmp_f}")
                print(
                    f"[meridian] Patched {cpio_path.name}:{name} (avb={avb}, decrypt={decrypt})",
                    flush=True,
                )
                idx += 1
        pos = (dend + 3) & ~3
    if updates:
        _run([str(magiskboot), "cpio", str(cpio_path), *updates], cwd=work)
    return len(updates)


def _run(cmd: list[str], cwd: Path | None = None, check: bool = True) -> subprocess.CompletedProcess:
    print(f"+ {' '.join(cmd)}", flush=True)
    return subprocess.run(cmd, cwd=str(cwd) if cwd else None, check=check)


def pack_recovery(
    *,
    magiskboot: Path,
    meridian_bin: Path,
    font_path: Path,
    stock_recovery: Path,
    out_dir: Path,
    codename: str,
    label: str,
    image_name: str = "recovery.img",
    firmware_dir: Path | None = None,
    wpa_dir: Path | None = None,
    patch_avb: bool = False,
    decrypt: bool = False,
    variant_suffix: str = "",
) -> Path:
    out_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="meridian-pack-") as tmp:
        work = Path(tmp)
        stock_copy = work / f"stock_{image_name}"
        shutil.copy2(stock_recovery, stock_copy)

        is_vendor_boot = image_name == "vendor_boot.img"
        unpack_cmd = [str(magiskboot), "unpack", str(stock_copy)] if is_vendor_boot else [str(magiskboot), "unpack", "-h", str(stock_copy)]
        res_unpack = _run(unpack_cmd, cwd=work, check=False)
        if res_unpack.returncode not in (0, 3):
            raise RuntimeError(f"magiskboot unpack failed ({res_unpack.returncode}) for {stock_copy.name}")

        # Support both classic recovery.img (ramdisk.cpio) and GKI A/B vendor_boot v4
        # (ramdisk.cpio or vendor_ramdisk/recovery.cpio)
        ramdisk = work / "ramdisk.cpio"
        if not ramdisk.is_file():
            v4_rec = work / "vendor_ramdisk" / "recovery.cpio"
            if v4_rec.is_file():
                ramdisk = v4_rec
                print("[meridian] Detected GKI A/B vendor_boot v4 (vendor_ramdisk/recovery.cpio)", flush=True)
            else:
                v4_dir = work / "vendor_ramdisk"
                cpios = sorted(v4_dir.glob("*.cpio")) if v4_dir.is_dir() else []
                if cpios:
                    ramdisk = cpios[0]
                    print(f"[meridian] Detected vendor_boot v4 ramdisk: {ramdisk.name}", flush=True)
                else:
                    raise RuntimeError("magiskboot unpack did not produce ramdisk.cpio or vendor_ramdisk/*.cpio")

        # Never alter vendor_boot header/cmdline (shared with normal Android boot; permissive/header
        # edits can prevent Samsung One UI 7/8 system boot). Only patch classic recovery.img header.
        if not is_vendor_boot:
            _patch_header_permissive(work / "header")
        else:
            # Patch platform ramdisk fstab.* (AVB / optional decrypt) so custom ROMs boot cleanly
            plat_cpio = work / "vendor_ramdisk" / "ramdisk.cpio"
            _patch_cpio_fstabs(magiskboot, plat_cpio, work, avb=patch_avb, decrypt=decrypt)
            _patch_cpio_fstabs(magiskboot, ramdisk, work, avb=patch_avb, decrypt=decrypt)

        # Patch prop.default / system/etc/prop.default for root ADB if present
        for prop_entry in ("prop.default", "default.prop", "system/etc/prop.default"):
            extracted = work / "prop.tmp"
            if extracted.exists():
                extracted.unlink()
            res = subprocess.run(
                [str(magiskboot), "cpio", str(ramdisk), f"extract {prop_entry} {extracted}"],
                cwd=str(work),
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            if res.returncode == 0 and extracted.is_file():
                patched = _patch_props_text(extracted.read_text(encoding="utf-8", errors="ignore"))
                extracted.write_text(patched, encoding="utf-8")
                _run(
                    [str(magiskboot), "cpio", str(ramdisk), f"add 0644 {prop_entry} {extracted}"],
                    cwd=work,
                )
                print(f"[meridian] Patched {prop_entry} for root ADB", flush=True)

        # Patch init.recovery.usb.rc MaxPower (2mA -> 500mA) so USB charging isn't capped at 100mA (VOTER_USB_100MA)
        usb_rc = work / "init.recovery.usb.rc.tmp"
        res_usb = subprocess.run(
            [str(magiskboot), "cpio", str(ramdisk), f"extract init.recovery.usb.rc {usb_rc}"],
            cwd=str(work),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        if res_usb.returncode == 0 and usb_rc.is_file():
            rc_txt = usb_rc.read_text(encoding="utf-8", errors="ignore")
            new_rc = rc_txt.replace("configs/b.1/MaxPower 2", "configs/b.1/MaxPower 500")
            new_rc = new_rc.replace("configs/b.1/MaxPower 1", "configs/b.1/MaxPower 500")
            if "configs/b.1/MaxPower" not in new_rc:
                lines = new_rc.splitlines()
                out_lines = []
                for ln in lines:
                    out_lines.append(ln)
                    if "mkdir /config/usb_gadget/g1/configs/b.1 " in ln or ln.strip().endswith("/configs/b.1"):
                        out_lines.append("    write /config/usb_gadget/g1/configs/b.1/MaxPower 500")
                new_rc = "\n".join(out_lines) + "\n"
            if new_rc != rc_txt:
                usb_rc.write_text(new_rc, encoding="utf-8")
                _run(
                    [str(magiskboot), "cpio", str(ramdisk), f"add 0750 init.recovery.usb.rc {usb_rc}"],
                    cwd=work,
                )
                print("[meridian] Patched init.recovery.usb.rc MaxPower -> 500mA", flush=True)

        # Clean up any leftover TWRP UI resources if grafting onto a recovery base
        subprocess.run(
            [str(magiskboot), "cpio", str(ramdisk), "rm -r twres"],
            cwd=str(work),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )

        # Inject Meridian recovery binary, CJK font, and minimal mountpoint stubs for
        # dynamic FBEv2 HAL reuse (zero device-specific HAL blobs bundled into ramdisk).
        cpio_ops = [
            f"add 0755 system/bin/recovery {meridian_bin}",
            "mkdir 0755 res",
            "mkdir 0755 res/fonts",
            f"add 0644 res/fonts/meridian.ttf {font_path}",
            "mkdir 0755 metadata",
            "mkdir 0755 mnt",
            "mkdir 0755 mnt/vendor",
            "mkdir 0755 mnt/vendor/persist",
            "mkdir 0755 apex",
            "mkdir 0755 linkerconfig",
        ]
        if firmware_dir and firmware_dir.is_dir():
            fw_files = sorted(p for p in firmware_dir.iterdir() if p.is_file())
            if fw_files:
                cpio_ops.extend([
                    "mkdir 0755 vendor",
                    "mkdir 0755 vendor/firmware",
                    "mkdir 0755 vendor/firmware_mnt",
                    "mkdir 0755 vendor/firmware_mnt/image",
                ])
                for fw in fw_files:
                    cpio_ops.append(f"add 0644 vendor/firmware/{fw.name} {fw}")
                    cpio_ops.append(f"add 0644 vendor/firmware_mnt/image/{fw.name} {fw}")
                print(f"[meridian] Bundling {len(fw_files)} firmware blob(s) from {firmware_dir}", flush=True)
        if wpa_dir and wpa_dir.is_dir():
            for bin_name in ("wpa_supplicant", "wpa_cli"):
                bp = wpa_dir / bin_name
                if bp.is_file():
                    cpio_ops.append(f"add 0755 system/bin/{bin_name} {bp}")
                    print(f"[meridian] Bundling static {bin_name} ({bp.stat().st_size // 1024} KiB)", flush=True)
        _run(
            [str(magiskboot), "cpio", str(ramdisk), *cpio_ops],
            cwd=work,
        )

        out_img = out_dir / image_name
        _run([str(magiskboot), "repack", str(stock_copy), str(out_img)], cwd=work)

        suf = f"-{variant_suffix}" if variant_suffix else ""
        tar_name = f"Meridian-{label}-{codename}{suf}-AP-Odin.tar"
        tar_path = out_dir / tar_name
        with tarfile.open(tar_path, "w", format=tarfile.USTAR_FORMAT) as tf:
            tf.add(out_img, arcname=image_name)

        sha = hashlib.sha256(tar_path.read_bytes()).hexdigest()
        (out_dir / f"{tar_name}.sha256").write_text(f"{sha}  {tar_name}\n", encoding="utf-8")
        print(
            f"[meridian] Built {tar_path.name} ({tar_path.stat().st_size / 1048576:.2f} MiB) sha256={sha[:16]}...",
            flush=True,
        )
        return tar_path


def main() -> int:
    parser = argparse.ArgumentParser(description="Pack Meridian Recovery into Odin AP .tar")
    parser.add_argument("--device", default="dm3q", choices=sorted(DEVICE_PROFILES.keys()))
    parser.add_argument("--model", default="", help="Override Samsung model (e.g. SM-S9180)")
    parser.add_argument("--region", default="", help="Override Samsung CSC region (e.g. CHC)")
    parser.add_argument("--stock-recovery", default="", help="Optional local stock/base recovery.img")
    parser.add_argument("--base-tar", default="", help="Optional Odin .tar containing recovery.img")
    parser.add_argument("--meridian-bin", required=True, help="Path to static aarch64 meridian-recovery")
    parser.add_argument("--font", required=True, help="Path to TTF/OTF/TTC font file")
    parser.add_argument("--magiskboot", default="magiskboot", help="Path to magiskboot binary")
    parser.add_argument("--firmware-dir", default="", help="Optional directory of device firmware blobs (e.g. cs40l26*) to bundle into /vendor/firmware")
    parser.add_argument("--wpa-dir", default="", help="Optional directory containing static arm64 wpa_supplicant & wpa_cli")
    parser.add_argument("--patch-avb", action="store_true", help="Strip AVB/dm-verity flags from vendor_boot fstab.*")
    parser.add_argument("--decrypt", action="store_true", help="Strip /data fileencryption flags from vendor_boot fstab.*")
    parser.add_argument("--variant-suffix", default="", help="Optional suffix in output tar filename (e.g. Encrypted / Decrypted)")
    parser.add_argument("--out-dir", required=True, help="Output directory")
    args = parser.parse_args()

    default_model, default_region, label, image_name = DEVICE_PROFILES[args.device]
    model = args.model or default_model
    region = args.region or default_region

    meridian_bin = Path(args.meridian_bin).resolve()
    font_path = Path(args.font).resolve()
    magiskboot = Path(shutil.which(args.magiskboot) or args.magiskboot).resolve()
    firmware_dir = Path(args.firmware_dir).resolve() if args.firmware_dir else None
    wpa_dir = Path(args.wpa_dir).resolve() if args.wpa_dir else None
    out_dir = Path(args.out_dir).resolve()

    if args.stock_recovery:
        stock_img = Path(args.stock_recovery).resolve()
        pack_recovery(
            magiskboot=magiskboot,
            meridian_bin=meridian_bin,
            font_path=font_path,
            stock_recovery=stock_img,
            out_dir=out_dir,
            codename=args.device,
            label=label,
            image_name=image_name,
            firmware_dir=firmware_dir,
            wpa_dir=wpa_dir,
            patch_avb=args.patch_avb,
            decrypt=args.decrypt,
            variant_suffix=args.variant_suffix,
        )
    elif args.base_tar:
        with tempfile.TemporaryDirectory(prefix="meridian-base-") as tmp:
            stock_img = Path(tmp) / image_name
            with tarfile.open(args.base_tar, "r:*") as tf:
                member = next(
                    (m for m in tf.getmembers() if m.name.endswith(image_name)),
                    None,
                ) or next(m for m in tf.getmembers() if m.name.endswith(".img"))
                with tf.extractfile(member) as src, stock_img.open("wb") as dst:
                    shutil.copyfileobj(src, dst)
            pack_recovery(
                magiskboot=magiskboot,
                meridian_bin=meridian_bin,
                font_path=font_path,
                stock_recovery=stock_img,
                out_dir=out_dir,
                codename=args.device,
                label=label,
                image_name=image_name,
                firmware_dir=firmware_dir,
                patch_avb=args.patch_avb,
                decrypt=args.decrypt,
                variant_suffix=args.variant_suffix,
            )
    else:
        with tempfile.TemporaryDirectory(prefix="meridian-fus-") as tmp:
            stock_img = Path(tmp) / f"stock_{image_name}"
            print(f"[meridian] Streaming stock {image_name} from Samsung FUS ({model}/{region})...", flush=True)
            fetch_stock_recovery.fetch_from_fus(model, region, stock_img, member_name=image_name)
            pack_recovery(
                magiskboot=magiskboot,
                meridian_bin=meridian_bin,
                font_path=font_path,
                stock_recovery=stock_img,
                out_dir=out_dir,
                codename=args.device,
                label=label,
                image_name=image_name,
                firmware_dir=firmware_dir,
                patch_avb=args.patch_avb,
                decrypt=args.decrypt,
                variant_suffix=args.variant_suffix,
            )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
