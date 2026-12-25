//! Clean-room AOSP A/B (Virtual A/B) slot detection and Bootloader Control Block (BCB)
//! slot switcher (updates `bootloader_control` at offset 2048 of `/misc` with CRC32-LE,
//! zero dependency on external `bootctl` binaries).

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Command;

const BOOT_CTRL_MAGIC: u32 = 0x4241_4342; // "BCAB" little-endian
const BOOT_CTRL_VERSION: u8 = 1;
const BCB_AB_OFFSET: u64 = 2048; // offsetof(bootloader_message_ab, slot_suffix)

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SlotMetadata {
    priority_tries_flags: u16, // priority:4 | tries_remaining:3 | successful_boot:1 | verity_corrupted:1 | reserved:7
}

#[repr(C)]
#[derive(Clone, Copy)]
struct BootloaderControl {
    slot_suffix: [u8; 4],
    magic: u32,
    version: u8,
    nb_slot: u8,
    recovery_tries_remaining: u8,
    merge_status: u8,
    slot_info: [SlotMetadata; 4],
    reserved1: [u8; 8],
    crc32_le: u32,
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Detect active A/B slot suffix (`"_a"`, `"_b"`) or `None` on Non-A/B devices.
pub fn current_slot_suffix() -> Option<String> {
    if let Ok(out) = Command::new("getprop").arg("ro.boot.slot_suffix").output() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if s == "_a" || s == "_b" {
            return Some(s);
        }
    }
    if let Ok(cmd) = std::fs::read_to_string("/proc/cmdline") {
        for tok in cmd.split_whitespace() {
            if let Some(v) = tok.strip_prefix("androidboot.slot_suffix=") {
                if v == "_a" || v == "_b" {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

pub fn is_ab_device() -> bool {
    current_slot_suffix().is_some()
        || Path::new("/dev/block/by-name/boot_a").exists()
        || Path::new("/dev/block/by-name/init_boot_a").exists()
}

/// Resolve `/dev/block/by-name/<name><slot>` on A/B devices, falling back to `<name>`.
pub fn resolve_partition_block(name: &str) -> Option<String> {
    if let Some(slot) = current_slot_suffix() {
        let slotted = format!("/dev/block/by-name/{name}{slot}");
        if Path::new(&slotted).exists() {
            return Some(slotted);
        }
    }
    let plain = format!("/dev/block/by-name/{name}");
    if Path::new(&plain).exists() {
        return Some(plain);
    }
    None
}

/// Resolve one or two block devices for a partition given a slot mode:
/// `"current"` (active slot or plain), `"_a"`, `"_b"`, or `"both"` (A + B).
pub fn resolve_partition_block_for_slot(name: &str, slot_mode: &str) -> Vec<(String, String)> {
    let mut targets = Vec::new();
    match slot_mode {
        "_a" | "_b" => {
            let slotted = format!("/dev/block/by-name/{name}{slot_mode}");
            if Path::new(&slotted).exists() {
                targets.push((format!("{name}{slot_mode}"), slotted));
            } else {
                let plain = format!("/dev/block/by-name/{name}");
                if Path::new(&plain).exists() {
                    targets.push((name.to_string(), plain));
                }
            }
        }
        "both" => {
            for suf in ["_a", "_b"] {
                let slotted = format!("/dev/block/by-name/{name}{suf}");
                if Path::new(&slotted).exists() {
                    targets.push((format!("{name}{suf}"), slotted));
                }
            }
            if targets.is_empty() {
                let plain = format!("/dev/block/by-name/{name}");
                if Path::new(&plain).exists() {
                    targets.push((name.to_string(), plain));
                }
            }
        }
        _ => {
            if let Some(dev) = resolve_partition_block(name) {
                let disp = Path::new(&dev)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| name.to_string());
                targets.push((disp, dev));
            }
        }
    }
    targets
}

/// Dynamically probe real flashable image partitions present under `/dev/block/by-name/`.
pub fn probe_flashable_partitions() -> Vec<meridian_core::FlashablePartition> {
    let candidates: &[(&str, &str)] = &[
        ("boot", "Boot (内核)"),
        ("init_boot", "Init Boot (Ramdisk)"),
        ("recovery", "Recovery"),
        ("vendor_boot", "Vendor Boot"),
        ("vendor_kernel_boot", "Vendor Kernel Boot"),
        ("dtbo", "DTBO"),
        ("vbmeta", "VBMeta"),
        ("vbmeta_system", "VBMeta System"),
        ("vbmeta_vendor", "VBMeta Vendor"),
        ("super", "Super (动态分区)"),
        ("optics", "Optics"),
        ("prism", "Prism"),
        ("modem", "Modem"),
    ];
    let mut out = Vec::new();
    for &(name, label) in candidates {
        let a = format!("/dev/block/by-name/{name}_a");
        let b = format!("/dev/block/by-name/{name}_b");
        let plain = format!("/dev/block/by-name/{name}");
        if Path::new(&a).exists() || Path::new(&b).exists() {
            out.push(meridian_core::FlashablePartition {
                name: name.into(),
                label: label.into(),
                is_slotted: true,
            });
        } else if Path::new(&plain).exists() {
            out.push(meridian_core::FlashablePartition {
                name: name.into(),
                label: label.into(),
                is_slotted: false,
            });
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BcbSlotState {
    pub active_slot: Option<String>,
    /// AOSP MergeStatus: 0=NONE, 1=UNKNOWN, 2=SNAPSHOTTED, 3=MERGING, 4=CANCELLED
    pub merge_status: u8,
}

impl BcbSlotState {
    pub fn has_pending_merge(&self) -> bool {
        matches!(self.merge_status, 2 | 3)
    }
}

fn find_misc_block() -> Option<&'static str> {
    [
        "/dev/block/by-name/misc",
        "/dev/block/bootdevice/by-name/misc",
    ]
    .into_iter()
    .find(|p| Path::new(p).exists())
}

fn parse_bcb_control(raw: &[u8; 32]) -> Option<BootloaderControl> {
    let bc: BootloaderControl =
        unsafe { std::ptr::read_unaligned(raw.as_ptr() as *const BootloaderControl) };
    if bc.magic != BOOT_CTRL_MAGIC || bc.version != BOOT_CTRL_VERSION {
        return None;
    }
    if crc32_ieee(&raw[..28]) != bc.crc32_le {
        return None;
    }
    Some(bc)
}

/// Read the validated AOSP `bootloader_control` struct at `/misc` offset 2048.
pub fn read_bcb_slot_state() -> Option<BcbSlotState> {
    let misc_path = find_misc_block()?;
    let mut f = OpenOptions::new().read(true).open(misc_path).ok()?;
    f.seek(SeekFrom::Start(BCB_AB_OFFSET)).ok()?;
    let mut raw = [0u8; 32];
    f.read_exact(&mut raw).ok()?;
    let bc = parse_bcb_control(&raw)?;
    let s = std::str::from_utf8(&bc.slot_suffix)
        .ok()
        .map(|s| s.trim_end_matches('\0').to_string())
        .filter(|s| s == "_a" || s == "_b");
    Some(BcbSlotState {
        active_slot: s,
        merge_status: bc.merge_status,
    })
}

fn prepare_bc_for_ota(
    bc: &mut BootloaderControl,
    running_idx: usize,
    target_idx: usize,
) -> Result<()> {
    if matches!(bc.merge_status, 2 | 3) {
        bail!("检测到未完成的 Virtual A/B 快照合并（merge_status={}），请先重启进入系统完成合并后再刷入 OTA", bc.merge_status);
    }
    bc.slot_suffix = if running_idx == 0 { *b"_a\0\0" } else { *b"_b\0\0" };
    // Keep currently booted slot bootable at highest priority while overwriting target slot
    let run_succ = bc.slot_info[running_idx].priority_tries_flags & (1 << 7);
    bc.slot_info[running_idx].priority_tries_flags = 15 | (7 << 4) | run_succ;
    // Mark inactive target slot unbootable (priority=0, tries=0, successful=0) during write
    bc.slot_info[target_idx].priority_tries_flags = 0;
    let bytes: [u8; 32] = unsafe { std::mem::transmute(*bc) };
    bc.crc32_le = crc32_ieee(&bytes[..28]);
    Ok(())
}

fn bootctl_bin() -> Option<&'static str> {
    ["/system/bin/bootctl", "/sbin/bootctl"]
        .into_iter()
        .find(|p| Path::new(p).exists())
}

/// Guard boot-control slot state before fallback OTA writes to `target_slot`:
/// 1. Reject if `/misc` reports a pending Virtual A/B snapshot merge (`SNAPSHOTTED`/`MERGING`).
/// 2. Prefer Vendor `bootctl` HAL (covers both GPT-attribute Qualcomm devices and misc-bootctrl):
///    mark `target_slot` unbootable and pin active slot back to `running_slot` if pre-switched.
/// 3. Fall back to `/misc` `BCAB` ONLY when `/misc` already contains a valid `BCAB` header
///    (avoiding writing unused `BCAB` bytes onto GPT-only bootloaders).
pub fn prepare_inactive_slot_for_ota(running_slot: &str, target_slot: &str) -> Result<()> {
    let (run_idx, tgt_idx) = match (running_slot, target_slot) {
        ("_a", "_b") => (0usize, 1usize),
        ("_b", "_a") => (1usize, 0usize),
        _ => bail!("无效的 A/B 槽位组合: running={running_slot}, target={target_slot}"),
    };

    // 1. Always check Virtual A/B merge_status if /misc has valid BCAB
    if let Some(bcb) = read_bcb_slot_state() {
        if bcb.has_pending_merge() {
            bail!(
                "检测到未完成的 Virtual A/B 快照合并（merge_status={}），请先重启进入系统完成合并后再刷入 OTA",
                bcb.merge_status
            );
        }
    }

    // 2. Prefer Vendor bootctl HAL (works on Qualcomm GPT-attribute A/B devices)
    if let Some(bc_bin) = bootctl_bin() {
        let mut hal_ok = false;
        if let Ok(st) = Command::new(bc_bin)
            .args(["set-slot-as-unbootable", &tgt_idx.to_string()])
            .status()
        {
            if st.success() {
                hal_ok = true;
            }
        }
        // Only reset active boot slot if bootctl reports next active slot differs from running_slot
        if let Ok(out) = Command::new(bc_bin).arg("get-active-boot-slot").output() {
            let cur_active = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if cur_active == tgt_idx.to_string() {
                let _ = Command::new(bc_bin)
                    .args(["set-active-boot-slot", &run_idx.to_string()])
                    .status();
            }
        }
        if hal_ok {
            return Ok(());
        }
    }

    // 3. Fallback: update /misc BCAB only if this device actually uses /misc BCAB
    let Some(misc_path) = find_misc_block() else {
        return Ok(());
    };
    let mut f = OpenOptions::new().read(true).write(true).open(misc_path)?;
    f.seek(SeekFrom::Start(BCB_AB_OFFSET))?;
    let mut raw = [0u8; 32];
    f.read_exact(&mut raw)?;

    let Some(mut bc) = parse_bcb_control(&raw) else {
        // Device uses GPT partition attributes (no BCAB in /misc); do not fabricate one.
        return Ok(());
    };
    prepare_bc_for_ota(&mut bc, run_idx, tgt_idx)?;
    let final_bytes: [u8; 32] = unsafe { std::mem::transmute(bc) };
    f.seek(SeekFrom::Start(BCB_AB_OFFSET))?;
    f.write_all(&final_bytes)?;
    f.sync_all()?;
    Ok(())
}

/// Stream-copy `src_path` to `dst_path` in 1 MiB chunks and verify the written bytes via SHA-256.
fn copy_and_verify_partition(
    src_path: &Path,
    dst_path: &Path,
    on_line: &mut dyn FnMut(&str),
) -> Result<(u64, String)> {
    let mut src = File::open(src_path).with_context(|| format!("打开源分区失败: {}", src_path.display()))?;
    let total = src.seek(SeekFrom::End(0))?;
    src.seek(SeekFrom::Start(0))?;
    if total == 0 {
        bail!("源分区大小为 0");
    }

    let mut dst = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dst_path)
        .with_context(|| format!("打开目标分区失败: {}", dst_path.display()))?;
    let dst_len = dst.seek(SeekFrom::End(0))?;
    if dst_len < total {
        bail!("目标分区容量 ({dst_len}) 小于源分区 ({total})");
    }
    dst.seek(SeekFrom::Start(0))?;

    let mut buf = vec![0u8; 1024 * 1024];
    let mut written = 0u64;
    let mut src_hasher = Sha256::new();
    let mut last_pct = 999u64;
    while written < total {
        let want = ((total - written) as usize).min(buf.len());
        let n = src.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        src_hasher.update(&buf[..n]);
        dst.write_all(&buf[..n])?;
        written += n as u64;
        let pct = (written * 80) / total;
        if pct != last_pct && pct % 10 == 0 {
            last_pct = pct;
            on_line(&format!("[进度] {pct}%"));
        }
    }
    dst.sync_all()?;
    let expected = src_hasher.finalize();

    // Read-back SHA-256 verification on target partition
    on_line("[Meridian] 正在回读校验目标槽位 SHA-256…");
    dst.seek(SeekFrom::Start(0))?;
    let mut dst_hasher = Sha256::new();
    let mut verified = 0u64;
    while verified < written {
        let want = ((written - verified) as usize).min(buf.len());
        let n = dst.read(&mut buf[..want])?;
        if n == 0 {
            bail!("目标分区校验读取提前结束");
        }
        dst_hasher.update(&buf[..n]);
        verified += n as u64;
    }
    let actual = dst_hasher.finalize();
    if actual != expected {
        bail!("目标槽位回读校验失败（SHA-256 不匹配）");
    }
    let hex: String = expected.iter().map(|b| format!("{b:02x}")).collect();
    on_line("[进度] 100%");
    Ok((written, hex))
}

/// Preserve Meridian Recovery after an A/B OTA by mirroring the active slot's dedicated
/// `recovery_{a,b}` partition to the inactive slot (with SHA-256 read-back verification).
/// Refuses to copy `vendor_boot`/`boot` since those carry OTA-version-specific kernels/DTBs.
pub fn sync_recovery_to_inactive_slot(on_line: &mut dyn FnMut(&str)) -> Result<String> {
    let running = current_slot_suffix()
        .ok_or_else(|| anyhow::anyhow!("当前设备非 A/B 分区，无需同步 Recovery 槽位"))?;
    let target = if running == "_a" { "_b" } else { "_a" };
    let src = format!("/dev/block/by-name/recovery{running}");
    let dst = format!("/dev/block/by-name/recovery{target}");
    if !Path::new(&src).exists() || !Path::new(&dst).exists() {
        bail!(
            "当前设备无独立 recovery_a/recovery_b 分区（Recovery 与 vendor_boot/boot 共用）；为避免覆盖新 OTA 内核，请刷入匹配新版本的 Recovery 镜像"
        );
    }
    on_line(&format!("[Meridian] 同步 Recovery: recovery{running} -> recovery{target}"));
    let (bytes, sha) = copy_and_verify_partition(Path::new(&src), Path::new(&dst), on_line)?;
    let mb = bytes as f64 / 1_048_576.0;
    on_line(&format!("[Meridian] 同步完成 ({mb:.1} MB · SHA256 {}…)", &sha[..12]));
    Ok(format!("已将 Meridian Recovery 同步到槽位 {target}（{mb:.1} MB，校验通过）"))
}

/// Switch active A/B slot to `"_a"` or `"_b"` by updating AOSP `bootloader_control` in `/misc`
/// (with `bootctl` fallback if present in ramdisk).
pub fn set_active_slot(target: &str) -> Result<String> {
    let target_idx: usize = match target {
        "_a" | "a" | "A" => 0,
        "_b" | "b" | "B" => 1,
        _ => bail!("无效槽位参数: {target}"),
    };
    if !is_ab_device() {
        bail!("当前设备为 Non-A/B 分区架构，无需切换槽位");
    }

    // Prefer bootctl HAL if available in ramdisk
    if Path::new("/system/bin/bootctl").exists() {
        let st = Command::new("/system/bin/bootctl")
            .args(["set-active-boot-slot", &target_idx.to_string()])
            .status();
        if matches!(st, Ok(s) if s.success()) {
            return Ok(format!("已通过 bootctl 将活动槽位切换为 Slot {}", if target_idx == 0 { "A" } else { "B" }));
        }
    }

    // Direct clean-room AOSP misc bootloader_control update (works on every A/B device without bootctl)
    let misc_path = ["/dev/block/by-name/misc", "/dev/block/bootdevice/by-name/misc"]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .ok_or_else(|| anyhow::anyhow!("未找到 /misc 分区块设备"))?;

    let mut f = OpenOptions::new().read(true).write(true).open(misc_path)?;
    f.seek(SeekFrom::Start(BCB_AB_OFFSET))?;
    let mut raw = [0u8; 32];
    f.read_exact(&mut raw)?;

    let mut bc: BootloaderControl = unsafe { std::ptr::read_unaligned(raw.as_ptr() as *const BootloaderControl) };
    if bc.magic != BOOT_CTRL_MAGIC || bc.version != BOOT_CTRL_VERSION {
        bc = BootloaderControl {
            slot_suffix: *b"_a\0\0",
            magic: BOOT_CTRL_MAGIC,
            version: BOOT_CTRL_VERSION,
            nb_slot: 2,
            recovery_tries_remaining: 0,
            merge_status: 0,
            slot_info: [SlotMetadata::default(); 4],
            reserved1: [0u8; 8],
            crc32_le: 0,
        };
    }

    let other_idx = 1 - target_idx;
    bc.slot_suffix = if target_idx == 0 { *b"_a\0\0" } else { *b"_b\0\0" };
    // priority=15, tries=7, successful_boot=0 (bootloader will verify on next boot)
    bc.slot_info[target_idx].priority_tries_flags = 15 | (7 << 4);
    // Keep other slot bootable at lower priority=14
    let other_succ = bc.slot_info[other_idx].priority_tries_flags & (1 << 7);
    bc.slot_info[other_idx].priority_tries_flags = 14 | (3 << 4) | other_succ;

    let bytes: [u8; 32] = unsafe { std::mem::transmute(bc) };
    let crc = crc32_ieee(&bytes[..28]);
    bc.crc32_le = crc;
    let final_bytes: [u8; 32] = unsafe { std::mem::transmute(bc) };

    f.seek(SeekFrom::Start(BCB_AB_OFFSET))?;
    f.write_all(&final_bytes)?;
    f.sync_all()?;

    Ok(format!(
        "已将活动槽位切换为 Slot {}（重启生效）",
        if target_idx == 0 { "A" } else { "B" }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn bootloader_control_abi_and_crc32() {
        assert_eq!(size_of::<BootloaderControl>(), 32);
        // Standard IEEE CRC32 check vector "123456789" -> 0xCBF43926
        assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn ota_bcb_guard_reverts_pre_switched_slot_and_rejects_pending_merge() {
        // Simulate: booted on _a, user already switched BCB to _b before rebooting
        let mut bc = BootloaderControl {
            slot_suffix: *b"_b\0\0",
            magic: BOOT_CTRL_MAGIC,
            version: BOOT_CTRL_VERSION,
            nb_slot: 2,
            recovery_tries_remaining: 0,
            merge_status: 0,
            slot_info: [
                SlotMetadata { priority_tries_flags: 14 | (3 << 4) | (1 << 7) },
                SlotMetadata { priority_tries_flags: 15 | (7 << 4) },
                SlotMetadata::default(),
                SlotMetadata::default(),
            ],
            reserved1: [0u8; 8],
            crc32_le: 0,
        };
        prepare_bc_for_ota(&mut bc, 0, 1).unwrap();
        assert_eq!(&bc.slot_suffix, b"_a\0\0");
        assert_eq!(bc.slot_info[1].priority_tries_flags, 0); // target _b marked unbootable
        assert_eq!(bc.slot_info[0].priority_tries_flags & 0x0f, 15); // running _a highest priority
        let raw: [u8; 32] = unsafe { std::mem::transmute(bc) };
        assert!(parse_bcb_control(&raw).is_some());

        // Pending Virtual A/B merge (SNAPSHOTTED=2 or MERGING=3) must be rejected
        bc.merge_status = 2;
        assert!(prepare_bc_for_ota(&mut bc, 0, 1).is_err());
        bc.merge_status = 3;
        assert!(prepare_bc_for_ota(&mut bc, 0, 1).is_err());
    }

    #[test]
    fn copy_and_verify_partition_checks_sha256() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-ab-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let src = dir.join("recovery_a");
        let dst = dir.join("recovery_b");
        let payload = vec![0x5Au8; 256 * 1024 + 137];
        std::fs::write(&src, &payload)?;
        std::fs::write(&dst, vec![0u8; payload.len()])?;

        let mut logs = Vec::new();
        let (bytes, sha) = copy_and_verify_partition(&src, &dst, &mut |l| logs.push(l.to_string()))?;
        assert_eq!(bytes as usize, payload.len());
        assert_eq!(sha.len(), 64);
        assert_eq!(std::fs::read(&dst)?, payload);
        assert!(logs.iter().any(|l| l.contains("100%")));

        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
