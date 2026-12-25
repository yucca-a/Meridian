//! Clean-room AOSP A/B (Virtual A/B) slot detection and Bootloader Control Block (BCB)
//! slot switcher (updates `bootloader_control` at offset 2048 of `/misc` with CRC32-LE,
//! zero dependency on external `bootctl` binaries).

use anyhow::{bail, Result};
use std::fs::OpenOptions;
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

/// Guard `/misc` `bootloader_control` before fallback OTA writes to `target_slot`:
/// 1. Reject if a Virtual A/B snapshot merge is pending (`SNAPSHOTTED` / `MERGING`).
/// 2. Pin BCB active slot back to `running_slot` (in case user switched slot before rebooting)
///    and mark `target_slot` unbootable so a mid-flash failure can never boot a half-written slot.
pub fn prepare_inactive_slot_for_ota(running_slot: &str, target_slot: &str) -> Result<()> {
    let (run_idx, tgt_idx) = match (running_slot, target_slot) {
        ("_a", "_b") => (0usize, 1usize),
        ("_b", "_a") => (1usize, 0usize),
        _ => bail!("无效的 A/B 槽位组合: running={running_slot}, target={target_slot}"),
    };
    let Some(misc_path) = find_misc_block() else {
        return Ok(());
    };
    let mut f = OpenOptions::new().read(true).write(true).open(misc_path)?;
    f.seek(SeekFrom::Start(BCB_AB_OFFSET))?;
    let mut raw = [0u8; 32];
    f.read_exact(&mut raw)?;

    let mut bc = parse_bcb_control(&raw).unwrap_or(BootloaderControl {
        slot_suffix: if run_idx == 0 { *b"_a\0\0" } else { *b"_b\0\0" },
        magic: BOOT_CTRL_MAGIC,
        version: BOOT_CTRL_VERSION,
        nb_slot: 2,
        recovery_tries_remaining: 0,
        merge_status: 0,
        slot_info: [SlotMetadata::default(); 4],
        reserved1: [0u8; 8],
        crc32_le: 0,
    });
    prepare_bc_for_ota(&mut bc, run_idx, tgt_idx)?;
    let final_bytes: [u8; 32] = unsafe { std::mem::transmute(bc) };
    f.seek(SeekFrom::Start(BCB_AB_OFFSET))?;
    f.write_all(&final_bytes)?;
    f.sync_all()?;
    Ok(())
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
}
