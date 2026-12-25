//! A/B slot detection and guarded bootctl / AOSP bootloader_control updates.

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Command;

const BOOT_CTRL_MAGIC: u32 = 0x4241_4342; // "BCAB" little-endian
const BOOT_CTRL_VERSION: u8 = 1;
const BCB_AB_OFFSET: u64 = 2048; // offsetof(bootloader_message_ab, slot_suffix)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BootloaderControl([u8; 32]);

impl BootloaderControl {
    const SUFFIX_A: [u8; 4] = *b"_a\0\0";
    const SUFFIX_B: [u8; 4] = *b"_b\0\0";

    fn parse(raw: [u8; 32]) -> Result<Self> {
        let magic = u32::from_le_bytes(raw[4..8].try_into().context("读取魔数失败")?);
        if magic != BOOT_CTRL_MAGIC {
            bail!(
                "无效的 BootloaderControl 魔数: 0x{magic:08x}（期望 0x{BOOT_CTRL_MAGIC:08x}）"
            );
        }

        let version = raw[8];
        if version != BOOT_CTRL_VERSION {
            bail!("不支持的 BootloaderControl 版本: {version}（期望 {BOOT_CTRL_VERSION}）");
        }

        let stored_crc = u32::from_le_bytes(raw[28..32].try_into().context("读取 CRC32 失败")?);
        let calc_crc = crc32_ieee(&raw[..28]);
        if stored_crc != calc_crc {
            bail!(
                "BootloaderControl CRC32 校验失败: 存储值 0x{stored_crc:08x}，计算值 0x{calc_crc:08x}"
            );
        }

        let flags = u16::from_le_bytes([raw[9], raw[10]]);
        let slot_count = flags & 0x07;
        if slot_count != 2 {
            bail!("不支持的槽位数量: {slot_count}（期望 2）");
        }

        Ok(Self(raw))
    }

    fn active_slot(&self) -> Option<&'static str> {
        match &self.0[0..4] {
            b"_a\0\0" => Some("_a"),
            b"_b\0\0" => Some("_b"),
            _ => None,
        }
    }

    // AOSP boot_control_definition.h: three consecutive packed 3-bit fields.
    fn merge_status(&self) -> u8 {
        let flags = u16::from_le_bytes([self.0[9], self.0[10]]);
        ((flags >> 6) & 0x07) as u8
    }

    fn prepare_ota(&mut self, running: usize, target: usize) -> Result<()> {
        check_merge(self.merge_status())?;
        if running >= 2 || target >= 2 || running == target {
            bail!("无效的 OTA 槽位组合: running={running}, target={target}（必须为互补的 0/1）");
        }

        self.set_suffix(running);

        let running_b0 = &mut self.0[12 + 2 * running];
        *running_b0 = (*running_b0 & 0x80) | (7 << 4) | 15;

        self.0[12 + 2 * target] = 0;

        self.update_crc();
        Ok(())
    }

    fn set_active(&mut self, target: usize) -> Result<()> {
        check_merge(self.merge_status())?;
        if target >= 2 {
            bail!("无效的目标槽位索引: {target}（必须为 0 或 1）");
        }

        let other = 1 - target;
        self.set_suffix(target);

        self.0[12 + 2 * target] = (7 << 4) | 15;
        self.0[13 + 2 * target] &= !0x01;

        let other_b0 = &mut self.0[12 + 2 * other];
        if (*other_b0 & 0x0f) == 15 {
            *other_b0 = (*other_b0 & 0xf0) | 14;
        }

        self.update_crc();
        Ok(())
    }

    fn set_suffix(&mut self, slot: usize) {
        let suffix = if slot == 0 {
            Self::SUFFIX_A
        } else {
            Self::SUFFIX_B
        };
        self.0[0..4].copy_from_slice(&suffix);
    }

    fn update_crc(&mut self) {
        let crc = crc32_ieee(&self.0[..28]);
        self.0[28..32].copy_from_slice(&crc.to_le_bytes());
    }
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

fn find_misc_block() -> Option<&'static str> {
    [
        "/dev/block/by-name/misc",
        "/dev/block/bootdevice/by-name/misc",
    ]
    .into_iter()
    .find(|p| Path::new(p).exists())
}

fn bootctl_bin() -> Option<&'static str> {
    ["/system/bin/bootctl", "/sbin/bootctl"]
        .into_iter()
        .find(|p| Path::new(p).exists())
}

// AOSP bootloader_message.h: misc_system_space_layout starts with the
// independent, packed 64-byte misc_virtual_ab_message (also on GPT devices).
const VIRTUAL_AB_OFFSET: u64 = 32 * 1024;
const VIRTUAL_AB_MAGIC: u32 = 0x5674_0ab0;

fn check_merge(status: u8) -> Result<()> {
    match status {
        0 | 4 => Ok(()), // NONE or CANCELLED
        2 | 3 => bail!("检测到未完成的 Virtual A/B 快照合并，请先重启进入系统完成合并。"),
        _ => bail!("快照合并状态未知（{status}），已拒绝写入"),
    }
}

fn read_control(f: &mut (impl Read + Seek)) -> Result<Option<BootloaderControl>> {
    f.seek(SeekFrom::Start(VIRTUAL_AB_OFFSET))?;
    let mut msg = [0; 64];
    f.read_exact(&mut msg).context("读取 Virtual A/B 状态失败")?;
    if msg[1..5] == VIRTUAL_AB_MAGIC.to_le_bytes() {
        if msg[0] != 2 {
            bail!("无法识别 Virtual A/B 记录版本 {}", msg[0]);
        }
        check_merge(msg[5])?;
    }

    f.seek(SeekFrom::Start(BCB_AB_OFFSET))?;
    let mut raw = [0; 32];
    f.read_exact(&mut raw)?;
    // The bootloader may use a private format or GPT instead of BCAB.
    if raw[4..8] != BOOT_CTRL_MAGIC.to_le_bytes() {
        return Ok(None);
    }
    let bc = BootloaderControl::parse(raw)?;
    check_merge(bc.merge_status())?;
    Ok(Some(bc))
}

fn check_hal_merge(bin: &str) -> Result<()> {
    let out = Command::new(bin).arg("get-snapshot-merge-status").output()?;
    if !out.status.success() {
        // Only the 1.0 HAL lacks the snapshot API. A failure on a newer
        // HAL must not be treated as evidence that no merge is happening.
        let info = Command::new(bin).arg("hal-info").output()?;
        if info.status.success()
            && String::from_utf8_lossy(&info.stdout).trim()
                == "HAL Version: android.hardware.boot@1.0::IBootControl"
        {
            return Ok(());
        }
        bail!("bootctl 无法查询快照合并状态");
    }
    check_merge(match String::from_utf8_lossy(&out.stdout).trim() {
        "none" => 0,
        "snapshotted" => 2,
        "merging" => 3,
        "cancelled" => 4,
        _ => 1,
    })
}

/// Check both sources before engine unmapping, HAL calls or direct writes.
pub fn check_slot_state() -> Result<Option<&'static str>> {
    let mut active = None;
    if let Some(path) = find_misc_block() {
        active = read_control(&mut File::open(path)?)?.and_then(|bc| bc.active_slot());
    }
    if let Some(bin) = bootctl_bin() {
        check_hal_merge(bin)?;
    }
    Ok(active)
}

fn update_control(change: impl FnOnce(&mut BootloaderControl) -> Result<()>) -> Result<()> {
    let path = find_misc_block().context("未找到 /misc，无法保护启动槽位")?;
    let mut f = OpenOptions::new().read(true).write(true).open(path)?;
    let mut bc = read_control(&mut f)?.context("缺少有效的 BCAB 或 bootctl，已拒绝写入")?;
    change(&mut bc)?;
    f.seek(SeekFrom::Start(BCB_AB_OFFSET))?;
    f.write_all(&bc.0)?;
    f.sync_all()?;
    Ok(())
}

fn set_hal_slot(bin: &str, command: &str, idx: usize) -> Result<()> {
    let st = Command::new(bin).args([command, &idx.to_string()]).status()?;
    if !st.success() {
        bail!("bootctl {command} {idx} 失败，已中止操作");
    }
    Ok(())
}

/// Recheck after the large payload hash, before modifying either slot.
pub fn prepare_inactive_slot_for_ota(running_slot: &str, target_slot: &str) -> Result<()> {
    let (running, target) = match (running_slot, target_slot) {
        ("_a", "_b") => (0, 1),
        ("_b", "_a") => (1, 0),
        _ => bail!("无效的 A/B 槽位组合: running={running_slot}, target={target_slot}"),
    };
    if let Some(bin) = bootctl_bin() {
        check_slot_state()?;
        let active = Command::new(bin).arg("get-active-boot-slot").output()?;
        // Older HALs can't report the next slot. Explicitly pin the current
        // one before invalidating the target, and never mix HAL and raw writes.
        if !active.status.success() || String::from_utf8_lossy(&active.stdout).trim() != running.to_string() {
            set_hal_slot(bin, "set-active-boot-slot", running)?;
        }
        set_hal_slot(bin, "set-slot-as-unbootable", target)
    } else {
        update_control(|bc| bc.prepare_ota(running, target))
    }
}

/// Stream-copy `src_path` to `dst_path` in 1 MiB chunks and verify the written bytes via SHA-256.
fn copy_and_verify_partition(
    src_path: &Path,
    dst_path: &Path,
    on_line: &mut dyn FnMut(&str),
) -> Result<(u64, String)> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let mut src =
        File::open(src_path).with_context(|| format!("打开源分区失败: {}", src_path.display()))?;
    let mut dst = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dst_path)
        .with_context(|| format!("打开目标分区失败: {}", dst_path.display()))?;

    let src_meta = src
        .metadata()
        .with_context(|| format!("读取源分区元数据失败: {}", src_path.display()))?;
    let dst_meta = dst
        .metadata()
        .with_context(|| format!("读取目标分区元数据失败: {}", dst_path.display()))?;

    // Validate the opened handles, not the by-name symlinks. Unit tests use
    // regular files and hard links to simulate separate or aliased partitions.
    let blocks = src_meta.file_type().is_block_device() && dst_meta.file_type().is_block_device();
    if !blocks && !(cfg!(test) && src_meta.is_file() && dst_meta.is_file()) {
        bail!("源分区和目标分区必须均为块设备");
    }
    if (src_meta.dev() == dst_meta.dev() && src_meta.ino() == dst_meta.ino())
        || (blocks && src_meta.rdev() == dst_meta.rdev())
    {
        bail!("源分区与目标分区指向同一设备，已拒绝同步");
    }

    let total = src.seek(SeekFrom::End(0))?;
    src.seek(SeekFrom::Start(0))?;
    if total == 0 {
        bail!("源分区大小为 0");
    }

    let dst_len = dst.seek(SeekFrom::End(0))?;
    if dst_len < total {
        bail!("目标分区容量 ({dst_len}) 小于源分区 ({total})");
    }
    dst.seek(SeekFrom::Start(0))?;

    copy_and_verify_stream(src, &mut dst, total, on_line)
}

fn copy_and_verify_stream(
    mut src: impl Read,
    dst: &mut File,
    total: u64,
    on_line: &mut dyn FnMut(&str),
) -> Result<(u64, String)> {
    let mut buf = vec![0u8; 1024 * 1024];
    let mut written = 0u64;
    let mut src_hasher = Sha256::new();
    let mut last_pct = 999u64;
    while written < total {
        let want = ((total - written) as usize).min(buf.len());
        let n = src.read(&mut buf[..want])?;
        if n == 0 {
            bail!("源分区提前结束（已写 {written}/{total} 字节），请勿使用目标槽位");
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
    while verified < total {
        let want = ((total - verified) as usize).min(buf.len());
        let n = dst.read(&mut buf[..want])?;
        if n == 0 {
            bail!("目标分区校验读取提前结束（已校验 {verified}/{total} 字节）");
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

/// Prefer the vendor HAL. Only edit an existing validated BCAB without it.
pub fn set_active_slot(target: &str) -> Result<String> {
    let target_idx: usize = match target {
        "_a" | "a" | "A" => 0,
        "_b" | "b" | "B" => 1,
        _ => bail!("无效槽位参数: {target}"),
    };
    if !is_ab_device() {
        bail!("当前设备为 Non-A/B 分区架构，无需切换槽位");
    }

    if let Some(bin) = bootctl_bin() {
        check_slot_state()?;
        set_hal_slot(bin, "set-active-boot-slot", target_idx)?;
    } else {
        update_control(|bc| bc.set_active(target_idx))?;
    }

    Ok(format!(
        "已将活动槽位切换为 Slot {}（重启生效）",
        if target_idx == 0 { "A" } else { "B" }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // AArch64 Clang packed bitfield layout, CRC fixtures computed independently
    // with zlib.crc32. Slot B selected, recovery tries=5, reserved byte 11=0xa5.
    const CONTROL: [u8; 32] = [
        0x5f, 0x62, 0, 0, 0x42, 0x43, 0x41, 0x42, 1, 0x2a, 0, 0xa5, 0xbe, 0xd2, 0x7f, 0x80,
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 0x71, 0xb9, 0x93, 0x33,
    ];

    #[test]
    fn packed_merge_crosses_bytes_and_blocks_both_writers() {
        assert_eq!(std::mem::size_of::<BootloaderControl>(), 32);
        assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);
        for (flags, crc, status) in [
            ([0x6a, 0], [0x59, 0x55, 0x9b, 0x7e], 1),
            ([0xaa, 0], [0x21, 0x61, 0x82, 0xa9], 2),
            ([0xea, 0], [0x09, 0x8d, 0x8a, 0xe4], 3),
            ([0x2a, 1], [0x90, 0x0f, 0xc1, 0xdc], 4),
        ] {
            let mut raw = CONTROL;
            raw[9..11].copy_from_slice(&flags);
            raw[28..].copy_from_slice(&crc);
            let mut bc = BootloaderControl::parse(raw).unwrap();
            assert_eq!(bc.merge_status(), status);
            if status == 4 {
                assert!(bc.prepare_ota(0, 1).is_ok());
            } else {
                assert!(bc.prepare_ota(0, 1).is_err());
                assert!(bc.set_active(1).is_err());
                assert_eq!(bc.0, raw);
            }
        }
    }

    #[test]
    fn ota_protects_running_slot_and_preserves_reserved_bytes() -> Result<()> {
        let mut bc = BootloaderControl::parse(CONTROL)?;
        assert_eq!(bc.active_slot(), Some("_b"));
        bc.prepare_ota(0, 1)?;
        assert_eq!(bc.active_slot(), Some("_a"));
        assert_eq!(&bc.0[4..12], &CONTROL[4..12]);
        assert_eq!(&bc.0[12..16], &[0xff, 0xd2, 0, 0x80]);
        assert_eq!(&bc.0[16..28], &CONTROL[16..28]);
        let mut bc = BootloaderControl::parse(bc.0)?;
        bc.set_active(0)?;
        assert_eq!(bc.0[14], 0);
        bc.set_active(1)?;
        assert_eq!(bc.0[12] & 15, 14);
        assert_eq!(bc.0[14], 0x7f);
        BootloaderControl::parse(bc.0)?;
        Ok(())
    }

    #[test]
    fn invalid_bcab_cannot_be_edited() {
        for (index, value) in [(4, 0), (8, 2), (9, 1), (9, 3), (28, 0)] {
            let mut raw = CONTROL;
            raw[index] = value;
            if index != 28 {
                let crc = crc32_ieee(&raw[..28]);
                raw[28..].copy_from_slice(&crc.to_le_bytes());
            }
            assert!(BootloaderControl::parse(raw).is_err());
        }
    }

    #[test]
    fn virtual_ab_message_is_checked_independently_of_bcab() {
        use std::io::Cursor;
        let mut misc = vec![0; 32768 + 64];
        assert!(read_control(&mut Cursor::new(&misc)).unwrap().is_none());
        misc[32768..32774].copy_from_slice(&[2, 0xb0, 0x0a, 0x74, 0x56, 3]);
        assert!(read_control(&mut Cursor::new(&misc)).is_err());
        misc[2048..2080].copy_from_slice(&CONTROL);
        for status in [1, 2, 3, 5] {
            misc[32773] = status;
            assert!(read_control(&mut Cursor::new(&misc)).is_err());
        }
        misc[32773] = 0;
        assert!(read_control(&mut Cursor::new(&misc)).unwrap().is_some());
        misc[32768] = 7;
        assert!(read_control(&mut Cursor::new(&misc)).is_err());
        assert!(read_control(&mut Cursor::new(&misc[..32780])).is_err());
    }

    #[test]
    fn copy_and_verify_stream_rejects_truncated_source_without_100_percent() {
        use std::io::Cursor;

        let dir = std::env::temp_dir().join(format!("meridian-sync-trunc-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let dst_path = dir.join("dst.img");
        std::fs::write(&dst_path, vec![0xAAu8; 64]).unwrap();

        let mut dst = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&dst_path)
            .unwrap();
        let src = Cursor::new(vec![0x11u8; 32]);
        let mut lines = Vec::new();

        let res = copy_and_verify_stream(src, &mut dst, 64, &mut |line| {
            lines.push(line.to_string());
        });

        let _ = std::fs::remove_dir_all(&dir);
        assert!(res.unwrap_err().to_string().contains("源分区提前结束"));
        assert!(!lines.iter().any(|l| l.contains("100%")));
    }

    #[test]
    fn copy_and_verify_partition_refuses_hardlink_alias_before_write() {
        let dir = std::env::temp_dir().join(format!("meridian-sync-alias-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let src_path = dir.join("slot_a.img");
        let dst_path = dir.join("slot_b.img");
        let original = b"meridian-immutable-partition-payload".to_vec();
        std::fs::write(&src_path, &original).unwrap();
        std::fs::hard_link(&src_path, &dst_path).unwrap();

        let mut lines = Vec::new();
        let res = copy_and_verify_partition(&src_path, &dst_path, &mut |line| {
            lines.push(line.to_string());
        });
        let after = std::fs::read(&src_path).unwrap();

        let _ = std::fs::remove_dir_all(&dir);
        assert!(res.unwrap_err().to_string().contains("同一设备"));
        assert_eq!(after, original);
        assert!(!lines.iter().any(|l| l.contains("100%")));
    }

    #[test]
    fn copy_and_verify_partition_rejects_too_small_target_unchanged() {
        let dir = std::env::temp_dir().join(format!("meridian-sync-small-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let src_path = dir.join("src.img");
        let dst_path = dir.join("dst.img");
        let dst_original = vec![0xC3u8; 32];
        std::fs::write(&src_path, vec![0x5Au8; 64]).unwrap();
        std::fs::write(&dst_path, &dst_original).unwrap();

        let mut lines = Vec::new();
        let res = copy_and_verify_partition(&src_path, &dst_path, &mut |line| {
            lines.push(line.to_string());
        });
        let dst_after = std::fs::read(&dst_path).unwrap();

        let _ = std::fs::remove_dir_all(&dir);
        assert!(res.unwrap_err().to_string().contains("容量"));
        assert_eq!(dst_after, dst_original);
        assert!(!lines.iter().any(|l| l.contains("100%")));
    }

    #[test]
    fn sync_detects_corruption_between_write_and_readback() -> Result<()> {
        let path = std::env::temp_dir().join(format!("meridian-sync-corrupt-{}", std::process::id()));
        let mut dst = File::options().create_new(true).read(true).write(true).open(&path)?;
        let mut fault = dst.try_clone()?;
        std::fs::remove_file(path)?;
        let mut completed = false;
        let res = copy_and_verify_stream(&b"abcd"[..], &mut dst, 4, &mut |line| {
            if line.contains("回读校验") {
                fault.rewind().unwrap();
                fault.write_all(b"x").unwrap();
            }
            completed |= line.contains("100%");
        });
        assert!(res.unwrap_err().to_string().contains("SHA-256 不匹配"));
        assert!(!completed);
        Ok(())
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
