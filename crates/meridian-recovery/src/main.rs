mod ab;
mod archive;
mod data;
mod als;
mod display;
mod fbe;
mod files;
mod input;
mod lp_dm;
mod mtp;
mod ota;
mod sideload;
mod web_server;
mod wifi;

use anyhow::Result;
use display::{set_backlight_percent, Display};
use input::{Haptics, HardwareKey, InputAction, TouchInput};
use meridian_core::{
    BackupPartition, BackupSnapshot, DeviceInfo, FileEntry, FlashablePartition, ModuleEntry,
    PartitionEntry, PlatformBackend, RebootTarget, SuperLayoutInfo, WebServerStatus, WifiNetwork,
    WifiStatus,
};
use meridian_ui::canvas::FontPack;
use meridian_ui::theme::{ColorMode, SkinStyle};
use meridian_ui::{App, BgJob, Page};
use std::cell::RefCell;
use std::ffi::CString;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tiny_skia::Pixmap;

fn log_line(msg: &str) {
    let line = format!("[meridian] {msg}\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open("/tmp/meridian.log") {
        let _ = f.write_all(line.as_bytes());
        unsafe {
            let p = CString::new("/tmp/meridian.log").unwrap();
            libc::chmod(p.as_ptr(), 0o644);
        }
    }
    if let Ok(mut k) = OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = k.write_all(line.as_bytes());
    }
}

fn clear_bcb_misc() {
    let candidates = [
        "/dev/block/by-name/misc",
        "/dev/block/bootdevice/by-name/misc",
    ];
    for path in candidates {
        if let Ok(mut f) = OpenOptions::new().write(true).open(path) {
            let zeros = [0u8; 2048];
            if f.write_all(&zeros).is_ok() {
                let _ = f.sync_all();
                log_line(&format!("cleared BCB in {path}"));
                return;
            }
        }
    }
    log_line("warn: could not clear /misc BCB");
}

fn write_bcb_command(cmd: &str) {
    let candidates = [
        "/dev/block/by-name/misc",
        "/dev/block/bootdevice/by-name/misc",
    ];
    let mut bcb = [0u8; 2048];
    let bytes = cmd.as_bytes();
    let n = bytes.len().min(31);
    bcb[..n].copy_from_slice(&bytes[..n]);
    for path in candidates {
        if let Ok(mut f) = OpenOptions::new().write(true).open(path) {
            if f.write_all(&bcb).is_ok() {
                let _ = f.sync_all();
                log_line(&format!("wrote BCB command={cmd:?} in {path}"));
                return;
            }
        }
    }
}

/// Inspect AOSP Bootloader Control Block (BCB, first 2048 bytes of /misc) and
/// kernel/argv flags to detect `fastboot reboot fastboot` (`boot-fastboot` / `--fastboot`),
/// then clear BCB so the next reboot boots cleanly into System without looping.
fn read_and_clear_bcb_boot_fastboot() -> bool {
    let mut wants_fastbootd = std::env::args().any(|a| a == "--fastboot");

    if !wants_fastbootd {
        if let Ok(cmdline) = std::fs::read_to_string("/proc/cmdline") {
            for tok in cmdline.split_whitespace() {
                if tok == "androidboot.mode=fastboot"
                    || tok == "androidboot.bootreason=fastboot"
                    || tok == "androidboot.bootreason=reboot,fastboot"
                    || tok.starts_with("androidboot.bootreason=") && tok.ends_with(",fastboot")
                {
                    wants_fastbootd = true;
                    log_line(&format!("cmdline requested fastbootd: {tok}"));
                    break;
                }
            }
        }
    }

    let candidates = [
        "/dev/block/by-name/misc",
        "/dev/block/bootdevice/by-name/misc",
    ];
    for path in candidates {
        if let Ok(mut f) = OpenOptions::new().read(true).write(true).open(path) {
            let mut bcb = [0u8; 2048];
            if f.read_exact(&mut bcb).is_ok() {
                let cmd_end = bcb[0..32].iter().position(|&b| b == 0).unwrap_or(32);
                let cmd_str = String::from_utf8_lossy(&bcb[0..cmd_end]).trim().to_string();
                let rec_end = bcb[64..1088].iter().position(|&b| b == 0).unwrap_or(1024);
                let rec_str = String::from_utf8_lossy(&bcb[64..64 + rec_end]).to_string();
                if !cmd_str.is_empty() || !rec_str.is_empty() {
                    log_line(&format!(
                        "read BCB from {path}: command={cmd_str:?}, recovery={:?}",
                        rec_str.lines().take(3).collect::<Vec<_>>()
                    ));
                }
                if cmd_str == "boot-fastboot" || rec_str.lines().any(|l| l.trim() == "--fastboot") {
                    wants_fastbootd = true;
                }
            }
            if f.seek(SeekFrom::Start(0)).is_ok() {
                let zeros = [0u8; 2048];
                if f.write_all(&zeros).is_ok() {
                    let _ = f.sync_all();
                    log_line(&format!("cleared BCB in {path}"));
                    return wants_fastbootd;
                }
            }
        }
    }
    log_line("warn: could not read/clear /misc BCB");
    wants_fastbootd
}

/// Sync Linux CLOCK_REALTIME from Qualcomm PMIC RTC + persist/data `ats_2` millisecond offset.
fn sync_qualcomm_rtc_clock() {
    let rtc_secs: u64 = match std::fs::read_to_string("/sys/class/rtc/rtc0/since_epoch")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        Some(v) => v,
        None => return,
    };

    let read_ats2 = |p: &str| -> Option<u64> {
        let b = std::fs::read(p).ok()?;
        if b.len() >= 8 {
            Some(u64::from_le_bytes(b[..8].try_into().ok()?))
        } else {
            None
        }
    };

    let mut ats2_ms = read_ats2("/mnt/vendor/persist/time/ats_2")
        .or_else(|| read_ats2("/persist/time/ats_2"))
        .or_else(|| read_ats2("/data/vendor/time/ats_2"));

    // If persist isn't mounted yet, temporarily mount /dev/block/by-name/persist read-only
    if ats2_ms.is_none() {
        let mp = "/tmp/meridian_persist";
        let _ = std::fs::create_dir_all(mp);
        let mounted = Command::new("mount")
            .args(["-t", "ext4", "-o", "ro", "/dev/block/by-name/persist", mp])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if mounted {
            ats2_ms = read_ats2("/tmp/meridian_persist/time/ats_2");
            let _ = Command::new("umount").arg(mp).status();
        }
    }

    if let Some(ms) = ats2_ms {
        let real_secs = rtc_secs.saturating_add(ms / 1000);
        if real_secs > 1_700_000_000 {
            let ts = libc::timespec {
                tv_sec: real_secs as libc::time_t,
                tv_nsec: ((ms % 1000) * 1_000_000) as libc::c_long,
            };
            unsafe {
                if libc::clock_settime(libc::CLOCK_REALTIME, &ts) == 0 {
                    log_line(&format!("RTC synced via ats_2: unix={real_secs}"));
                }
            }
        }
    }
}

fn read_build_prop_key(paths: &[&str], keys: &[&str]) -> Option<String> {
    for p in paths {
        let Ok(txt) = std::fs::read_to_string(p) else {
            continue;
        };
        for line in txt.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                if !v.is_empty() && keys.contains(&k) {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

fn marketing_name_for(codename: &str, model: &str) -> String {
    // 1. Prefer true manufacturer marketname from mounted /odm/etc/build.prop or system props
    //    (works automatically across all Xiaomi / Redmi / POCO / OnePlus / OPPO devices).
    for prop in [
        "ro.product.marketname",
        "ro.product.odm.marketname",
        "ro.product.vendor.marketname",
    ] {
        if let Ok(o) = Command::new("getprop").arg(prop).output() {
            let v = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if !v.is_empty() {
                return v;
            }
        }
    }
    if let Some(v) = read_build_prop_key(
        &["/odm/etc/build.prop", "/vendor/build.prop"],
        &[
            "ro.product.odm.marketname",
            "ro.product.marketname",
            "ro.product.vendor.marketname",
        ],
    ) {
        return v;
    }

    match codename {
        "dm3q" => "Galaxy S23 Ultra".into(),
        "dm2q" => "Galaxy S23+".into(),
        "dm1q" => "Galaxy S23".into(),
        "e3q" => "Galaxy S24 Ultra".into(),
        "e2q" => "Galaxy S24+".into(),
        "e1q" => "Galaxy S24".into(),
        "pa3q" => "Galaxy S25 Ultra".into(),
        "pa2q" => "Galaxy S25+".into(),
        "pa1q" => "Galaxy S25".into(),
        "popsicle" => "Xiaomi 17 Pro Max".into(),
        "q6q" => "Galaxy Z Fold6".into(),
        _ => if model.is_empty() { "Galaxy Device".into() } else { model.into() },
    }
}

fn physical_storage_tier_gb() -> Option<f32> {
    for blk in ["/sys/block/sda/size", "/sys/block/mmcblk0/size"] {
        if let Ok(s) = std::fs::read_to_string(blk) {
            if let Ok(sectors) = s.trim().parse::<u64>() {
                let raw_gb = (sectors as f64 * 512.0) / 1_000_000_000.0;
                if raw_gb > 16.0 {
                    // Snap to standard UFS/eMMC marketing tiers (matching Samsung Device Care)
                    for tier in [32.0, 64.0, 128.0, 256.0, 512.0, 1024.0, 2048.0] {
                        if raw_gb <= tier * 1.05 {
                            return Some(tier as f32);
                        }
                    }
                    return Some(raw_gb.round() as f32);
                }
            }
        }
    }
    None
}

fn statvfs_gb(path: &str) -> (f32, f32) {
    let Ok(cpath) = CString::new(path) else {
        return (0.0, 0.0);
    };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(cpath.as_ptr(), &mut st) } != 0 || st.f_blocks == 0 {
        return (0.0, 0.0);
    }
    let frsize = st.f_frsize as f64;
    // Match Samsung Settings / Android StorageManager decimal GB (10^9) + physical flash tier
    let free_gb = (st.f_bavail as f64 * frsize) / 1_000_000_000.0;
    let total_gb = physical_storage_tier_gb()
        .map(|t| t as f64)
        .unwrap_or_else(|| (st.f_blocks as f64 * frsize) / 1_000_000_000.0);
    ((total_gb - free_gb).max(0.0) as f32, total_gb as f32)
}

struct AndroidBackend {
    haptics: Haptics,
    mtp_daemon: Option<mtp::MtpDaemon>,
    cached_info: RefCell<(DeviceInfo, Instant)>,
}

impl AndroidBackend {
    fn new(haptics: Haptics) -> Self {
        let info = Self::read_full_device_info();
        Self {
            haptics,
            mtp_daemon: None,
            cached_info: RefCell::new((info, Instant::now())),
        }
    }

    fn read_full_device_info() -> DeviceInfo {
        let getprop = |k: &str| -> String {
            Command::new("getprop")
                .arg(k)
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default()
        };
        let model = {
            let m = getprop("ro.boot.em.model");
            if !m.is_empty() {
                m
            } else {
                let m2 = getprop("ro.product.model");
                if !m2.is_empty() {
                    m2
                } else {
                    read_build_prop_key(
                        &["/odm/etc/build.prop", "/vendor/build.prop"],
                        &["ro.product.odm.model", "ro.product.model_for_attestation"],
                    )
                    .unwrap_or_default()
                }
            }
        };
        let codename = {
            let c = getprop("ro.product.device");
            if !c.is_empty() {
                c
            } else {
                let c2 = getprop("ro.product.vendor.device");
                if !c2.is_empty() && c2 != "mivendor" {
                    c2
                } else {
                    read_build_prop_key(
                        &["/odm/etc/build.prop"],
                        &["ro.product.odm.device", "ro.product.device_for_attestation"],
                    )
                    .unwrap_or_default()
                }
            }
        };
        let brand = {
            let b = getprop("ro.product.brand");
            if !b.is_empty() {
                b
            } else {
                read_build_prop_key(
                    &["/odm/etc/build.prop", "/vendor/build.prop"],
                    &["ro.product.odm.brand", "ro.product.vendor.brand"],
                )
                .unwrap_or_default()
            }
        };
        let board = getprop("ro.board.platform");
        let soc_name = match board.as_str() {
            "kalama" => "Snapdragon 8 Gen 2 (kalama)".into(),
            "pineapple" => "Snapdragon 8 Gen 3 (pineapple)".into(),
            "sun" => "Snapdragon 8 Elite (sun)".into(),
            "canoe" => "Snapdragon 8 Elite Gen 5 (canoe)".into(),
            "" => "Qualcomm Snapdragon".into(),
            other => other.into(),
        };
        let kernel_version = std::fs::read_to_string("/proc/version")
            .ok()
            .and_then(|s| s.split_whitespace().nth(2).map(|v| v.to_string()))
            .unwrap_or_else(|| "Linux Kernel".into());
        let avb_state = getprop("ro.boot.vbmeta.device_state");
        let avb_status = if avb_state.eq_ignore_ascii_case("unlocked") {
            "Unlocked (已解锁)".into()
        } else if avb_state.is_empty() {
            "Disabled / Custom".into()
        } else {
            avb_state
        };
        let codename_clean = if codename.is_empty() { "dm3q".into() } else { codename };
        let model_clean = if model.is_empty() { "SM-S9180".into() } else { model };
        let marketing_name = marketing_name_for(&codename_clean, &model_clean);
        let is_xiaomi = matches!(
            brand.to_lowercase().as_str(),
            "xiaomi" | "redmi" | "poco"
        );
        let os_name = if is_xiaomi {
            "Meridian OS · HyperOS".into()
        } else {
            "Meridian OS · One UI 9.0".into()
        };
        let slot_suffix = getprop("ro.boot.slot_suffix");
        let slot_info = match slot_suffix.as_str() {
            "_a" => "Dynamic · A/B (Slot A)".into(),
            "_b" => "Dynamic · A/B (Slot B)".into(),
            _ => "Dynamic · Non-A/B".into(),
        };
        let mut info = DeviceInfo {
            marketing_name,
            codename: codename_clean,
            model: model_clean,
            os_name,
            android_version: "Android 17".into(),
            soc_name,
            kernel_version,
            selinux_mode: "Permissive".into(),
            avb_status,
            storage_used_gb: 0.0,
            storage_total_gb: 0.0,
            battery_pct: 100,
            charging: false,
            temp_celsius: 32.0,
            slot_info,
            data_decrypted: false,
        };
        Self::refresh_dynamic_fields(&mut info);
        info
    }

    fn refresh_dynamic_fields(info: &mut DeviceInfo) {
        info.selinux_mode = match std::fs::read_to_string("/sys/fs/selinux/enforce")
            .ok()
            .map(|s| s.trim().to_string())
            .as_deref()
        {
            Some("1") => "Enforcing".into(),
            Some("0") => "Permissive".into(),
            _ => "Permissive".into(),
        };
        info.battery_pct = std::fs::read_to_string("/sys/class/power_supply/battery/capacity")
            .ok()
            .and_then(|s| s.trim().parse::<u8>().ok())
            .unwrap_or(100);
        info.charging = std::fs::read_to_string("/sys/class/power_supply/battery/status")
            .map(|s| s.trim().eq_ignore_ascii_case("Charging"))
            .unwrap_or(false);
        info.temp_celsius = std::fs::read_to_string("/sys/class/power_supply/battery/temp")
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .map(|v| if v > 150.0 { v / 10.0 } else { v })
            .unwrap_or(32.0);
        let (used_gb, total_gb) = statvfs_gb("/data");
        info.storage_used_gb = used_gb;
        info.storage_total_gb = total_gb;
        info.data_decrypted = fbe::is_data_ce_unlocked();
    }

    /// Safely detect external USB-OTG block device (never matches internal UFS sda..sdf).
    fn find_usb_otg_block() -> Option<String> {
        let entries = std::fs::read_dir("/sys/block").ok()?;
        let mut candidates: Vec<String> = Vec::new();
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.starts_with("sd") {
                continue;
            }
            let sys_path = e.path();
            let removable = std::fs::read_to_string(sys_path.join("removable"))
                .map(|s| s.trim() == "1")
                .unwrap_or(false);
            let is_usb = std::fs::canonicalize(&sys_path)
                .map(|p| p.to_string_lossy().contains("/usb"))
                .unwrap_or(false);
            if !removable && !is_usb {
                continue;
            }
            // Prefer first partition (e.g. sdg1) if present, else whole disk (sdg)
            let p1 = format!("/dev/block/{name}1");
            if Path::new(&p1).exists() {
                candidates.push(p1);
            } else {
                let whole = format!("/dev/block/{name}");
                if Path::new(&whole).exists() {
                    candidates.push(whole);
                }
            }
        }
        candidates.sort();
        candidates.into_iter().next()
    }

    fn canonical_mp(mp: &str) -> String {
        std::fs::canonicalize(mp)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| mp.to_string())
    }

    fn is_mp_mounted(mounts: &str, mp: &str) -> bool {
        let canon = Self::canonical_mp(mp);
        mounts.lines().any(|l| {
            matches!(l.split_whitespace().nth(1), Some(m) if m == mp || m == canon.as_str())
        })
    }
}

impl PlatformBackend for AndroidBackend {
    fn device_info(&self) -> DeviceInfo {
        let mut guard = self.cached_info.borrow_mut();
        if guard.1.elapsed() >= Duration::from_secs(2) {
            Self::refresh_dynamic_fields(&mut guard.0);
            guard.1 = Instant::now();
        }
        guard.0.clone()
    }

    fn partitions(&self) -> Vec<PartitionEntry> {
        let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        let is_mounted = |mp: &str| Self::is_mp_mounted(&mounts, mp);
        vec![
            PartitionEntry {
                name: "Data".into(),
                mount_point: "/data".into(),
                fs_type: "f2fs".into(),
                mounted: is_mounted("/data"),
                size_label: "内置存储".into(),
            },
            PartitionEntry {
                name: "Cache".into(),
                mount_point: "/cache".into(),
                fs_type: "ext4".into(),
                mounted: is_mounted("/cache"),
                size_label: "缓存分区".into(),
            },
            PartitionEntry {
                name: "Metadata".into(),
                mount_point: "/metadata".into(),
                fs_type: "ext4/f2fs".into(),
                mounted: is_mounted("/metadata"),
                size_label: "加密与动态分区".into(),
            },
            PartitionEntry {
                name: "Persist".into(),
                mount_point: "/mnt/vendor/persist".into(),
                fs_type: "ext4".into(),
                mounted: is_mounted("/mnt/vendor/persist"),
                size_label: "校准与时钟".into(),
            },
            PartitionEntry {
                name: "USB-OTG".into(),
                mount_point: "/usb_otg".into(),
                fs_type: "exfat/vfat/ext4".into(),
                mounted: is_mounted("/usb_otg"),
                size_label: if Self::find_usb_otg_block().is_some() {
                    "已检测到外接 U 盘".into()
                } else {
                    "未插入外置存储".into()
                },
            },
        ]
    }

    fn toggle_mount(&mut self, mount_point: &str) -> Result<bool> {
        let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        let target_mp = Self::canonical_mp(mount_point);
        let currently = Self::is_mp_mounted(&mounts, mount_point);
        if currently {
            if mount_point == "/data" {
                let _ = Command::new("umount").arg("/sdcard").status();
                if Self::is_mp_mounted(&mounts, "/cache") {
                    let _ = Command::new("umount").arg(&Self::canonical_mp("/cache")).status();
                }
            }
            let st = Command::new("umount").arg(&target_mp).status()?;
            if !st.success() {
                anyhow::bail!("umount {target_mp} 失败 ({st})");
            }
            return Ok(false);
        }

        let _ = std::fs::create_dir_all(&target_mp);
        if mount_point == "/usb_otg" {
            unlock_samsung_usb_host();
            let Some(dev) = Self::find_usb_otg_block() else {
                anyhow::bail!("未检测到 USB-OTG 存储设备（若刚插入请拔插一次重试）");
            };
            for fs in ["exfat", "sdfat", "vfat", "ext4", "f2fs", "ntfs3"] {
                if let Ok(st) = Command::new("mount").args(["-t", fs, &dev, &target_mp]).status() {
                    if st.success() {
                        log_line(&format!("mounted USB-OTG {dev} ({fs}) -> {target_mp}"));
                        return Ok(true);
                    }
                }
            }
            if let Ok(st) = Command::new("mount").args([&dev, &target_mp]).status() {
                if st.success() {
                    return Ok(true);
                }
            }
            anyhow::bail!("挂载 USB-OTG 失败 ({dev})");
        }
        // Direct block-device mapping for Samsung recovery when /etc/fstab lacks entries
        let direct: &[(&str, &str)] = match mount_point {
            "/data" => &[("f2fs", "/dev/block/by-name/userdata"), ("ext4", "/dev/block/by-name/userdata")],
            "/cache" => &[("ext4", "/dev/block/by-name/cache"), ("f2fs", "/dev/block/by-name/cache")],
            "/metadata" => &[("ext4", "/dev/block/by-name/metadata"), ("f2fs", "/dev/block/by-name/metadata")],
            "/mnt/vendor/persist" => &[("ext4", "/dev/block/by-name/persist")],
            _ => &[],
        };
        for &(fs, dev) in direct {
            if let Ok(st) = Command::new("mount").args(["-t", fs, dev, &target_mp]).status() {
                if st.success() {
                    if mount_point == "/data" && Path::new("/data/media/0").is_dir() {
                        let _ = std::fs::create_dir_all("/sdcard");
                        let _ = Command::new("mount").args(["--bind", "/data/media/0", "/sdcard"]).status();
                    }
                    return Ok(true);
                }
            }
        }
        let status = Command::new("mount").arg(&target_mp).status()?;
        if !status.success() {
            anyhow::bail!("mount {target_mp} 失败 ({status})");
        }
        Ok(true)
    }

    fn list_dir(&self, dir: &Path) -> Result<Vec<FileEntry>> {
        list_dir_impl(dir)
    }

    fn flash_package(&mut self, path: &Path) -> Result<Vec<String>> {
        self.flash_package_stream(path, &mut |_| {})
    }

    fn flash_package_stream(
        &self,
        path: &Path,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<Vec<String>> {
        flash_package_stream_impl(path, on_line)
    }

    fn start_adb_sideload(&self, on_line: &mut dyn FnMut(&str)) -> Result<Vec<String>> {
        let cancel = AtomicBool::new(false);
        start_adb_sideload_cancelable_impl(&cancel, || {}, on_line)
    }

    fn start_adb_sideload_cancelable(
        &self,
        cancel: &AtomicBool,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<Vec<String>> {
        start_adb_sideload_cancelable_impl(cancel, || {}, on_line)
    }

    fn wipe_target(&mut self, target: &str) -> Result<String> {
        wipe_target_impl(target)
    }

    fn reboot(&mut self, target: RebootTarget) -> Result<String> {
        fbe::teardown_for_reboot();
        if matches!(target, RebootTarget::System | RebootTarget::PowerOff) {
            clear_bcb_misc();
        } else if matches!(target, RebootTarget::Fastbootd) {
            write_bcb_command("boot-fastboot");
        }
        // Gracefully shut down Qualcomm CNSS PCIe WLAN (WCN785x/kiwi) before warm reboot/poweroff
        let shutdown_wlan = Path::new("/sys/kernel/shutdown_wlan/shutdown");
        if shutdown_wlan.exists() {
            let _ = std::fs::write(shutdown_wlan, "1");
        }
        let _ = Command::new("killall").args(["wpa_supplicant", "cnss-daemon"]).status();
        // Cleanly reset Samsung USB overrides & soft-disconnect DWC3 PHY before warm reboot
        // so max77705/CCIC never latches stale USB state into Download/Odin Mode or Android OS.
        let usb_conf = Path::new("/sys/class/power_supply/battery/usb_conf_test");
        if usb_conf.exists() {
            let _ = std::fs::write(usb_conf, "0");
        }
        let usb_sl = Path::new("/sys/class/usb_notify/usb_control/usb_sl");
        if usb_sl.exists() {
            let _ = std::fs::write(usb_sl, "SKY_DEFAULT");
        }
        let _ = Command::new("setprop").args(["sys.usb.config", "none"]).status();
        std::thread::sleep(Duration::from_millis(180));

        let prop = match target {
            RebootTarget::System => "reboot",
            RebootTarget::Recovery => "reboot,recovery",
            RebootTarget::Download => "reboot,download",
            RebootTarget::Bootloader => "reboot,bootloader",
            RebootTarget::Fastbootd => "reboot,fastboot",
            RebootTarget::Edl => "reboot,edl",
            RebootTarget::PowerOff => "shutdown",
        };
        log_line(&format!("reboot requested: {target:?} -> sys.powerctl={prop}"));
        let _ = Command::new("setprop").args(["sys.powerctl", prop]).status();
        let fallback_arg = match target {
            RebootTarget::System => "",
            RebootTarget::Recovery => "recovery",
            RebootTarget::Download => "download",
            RebootTarget::Bootloader => "bootloader",
            RebootTarget::Fastbootd => "fastboot",
            RebootTarget::Edl => "edl",
            RebootTarget::PowerOff => "-p",
        };
        let mut cmd = Command::new("reboot");
        if !fallback_arg.is_empty() {
            cmd.arg(fallback_arg);
        }
        let _ = cmd.status();
        Ok(format!("正在重启至 {target:?}..."))
    }

    fn set_brightness(&mut self, pct: u8) {
        set_backlight_percent(pct as u32);
    }

    fn vibrate(&mut self, strength_pct: u8, duration_ms: u16) {
        self.haptics.pulse(strength_pct, duration_ms);
    }

    fn export_logs(&mut self) -> Result<String> {
        let mut content = String::new();
        content.push_str("=== MERIDIAN LOG ===\n");
        if let Ok(ml) = std::fs::read_to_string("/tmp/meridian.log") {
            content.push_str(&ml);
        }
        content.push_str("\n");
        content.push_str(&fbe::diagnostic_report());
        content.push_str("\n=== DMESG ===\n");
        if let Ok(out) = Command::new("dmesg").output() {
            content.push_str(&String::from_utf8_lossy(&out.stdout));
        }
        let _ = std::fs::write("/tmp/meridian_export.log", &content);
        if Path::new("/data/media/0").is_dir() {
            let dir = Path::new("/data/media/0/Meridian-Logs");
            let _ = std::fs::create_dir_all(dir);
            let dst = dir.join("meridian_latest.log");
            std::fs::write(&dst, &content)?;
            return Ok(format!("已导出日志至 {}", dst.display()));
        }
        Ok("已导出日志至 /tmp/meridian_export.log".into())
    }

    fn toggle_selinux(&mut self) -> Result<String> {
        let cur = std::fs::read_to_string("/sys/fs/selinux/enforce")
            .unwrap_or_else(|_| "0".into());
        let next = if cur.trim() == "1" { "0" } else { "1" };
        std::fs::write("/sys/fs/selinux/enforce", next)?;
        let label = if next == "1" { "Enforcing" } else { "Permissive" };
        Self::refresh_dynamic_fields(&mut self.cached_info.borrow_mut().0);
        Ok(format!("SELinux 已切换为 {label}"))
    }

    fn delete_path(&mut self, path: &Path) -> Result<String> {
        if path.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else {
            std::fs::remove_file(path)?;
        }
        Ok(format!("已删除 {}", path.file_name().unwrap_or_default().to_string_lossy()))
    }

    fn copy_path(&mut self, src: &Path, dst_dir: &Path, move_file: bool) -> Result<String> {
        copy_path_impl(src, dst_dir, move_file)
    }

    fn create_dir(&mut self, parent: &Path, name: &str) -> Result<String> {
        let p = parent.join(name);
        std::fs::create_dir_all(&p)?;
        Ok(format!("已新建目录: {name}"))
    }

    fn chmod_path(&mut self, path: &Path, mode: u32) -> Result<String> {
        let cstr = CString::new(path.to_string_lossy().as_bytes())?;
        let rc = unsafe { libc::chmod(cstr.as_ptr(), mode as libc::mode_t) };
        if rc != 0 {
            anyhow::bail!("chmod 失败 (errno={})", std::io::Error::last_os_error());
        }
        Ok(format!(
            "权限已设为 {:04o}: {}",
            mode,
            path.file_name().unwrap_or_default().to_string_lossy()
        ))
    }

    fn read_text_preview(&self, path: &Path, max_bytes: usize) -> Result<Vec<String>> {
        Ok(files::preview(path, max_bytes)?.1)
    }

    fn fsck_partition(&mut self, mount_point: &str) -> Result<String> {
        fsck_partition_impl(mount_point)
    }

    fn clear_lockscreen_credentials(&mut self) -> Result<String> {
        let targets = [
            "/data/system/locksettings.db",
            "/data/system/locksettings.db-wal",
            "/data/system/locksettings.db-shm",
            "/data/system/gatekeeper.password.key",
            "/data/system/gatekeeper.pattern.key",
        ];
        let mut removed = 0usize;
        for t in targets {
            if Path::new(t).exists() && std::fs::remove_file(t).is_ok() {
                removed += 1;
            }
        }
        log_line(&format!("cleared lockscreen credentials: removed={removed}"));
        if removed == 0 {
            Ok("未发现锁屏凭据文件（/data 未挂载或本机未设锁屏密码）".into())
        } else {
            Ok(format!("已清除 {removed} 个系统锁屏凭据文件，重启后生效"))
        }
    }

    fn start_fastbootd(&mut self) -> Result<String> {
        if !Path::new("/system/bin/fastbootd").exists() {
            anyhow::bail!("当前底包缺少 /system/bin/fastbootd");
        }
        // 1. Release USB MTP gadget if active so ConfigFS ffs.fastboot binds cleanly
        if let Some(d) = self.mtp_daemon.take() {
            drop(d);
            log_line("stopped MTP daemon before entering fastbootd");
        }
        // 2. Unmount /data & /metadata and tear down ephemeral FBE HALs + dm-default-key
        //    so `fastboot erase userdata/metadata` never hits EBUSY
        for mp in ["/sdcard", "/data", "/metadata", "/cache"] {
            let _ = Command::new("umount").arg(mp).status();
            if let Ok(cmp) = CString::new(mp) {
                unsafe {
                    let _ = libc::umount2(cmp.as_ptr(), libc::MNT_DETACH);
                }
            }
        }
        fbe::teardown_for_fastbootd();
        // 3. Unmount & DM_DEV_REMOVE all logical partitions backed by `super` so
        //    userspace fastbootd can open and flash /dev/block/by-name/super directly!
        let (unmapped, remaining) = lp_dm::unmap_all_super_partitions();

        // 4. Transition USB ConfigFS: none -> fastboot (with retry to avoid early-boot init race)
        let getprop = |k: &str| -> String {
            Command::new("getprop")
                .arg(k)
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default()
        };
        let mut running = false;
        for attempt in 0..2 {
            let _ = Command::new("setprop").args(["sys.usb.config", "none"]).status();
            for _ in 0..16 {
                if getprop("sys.usb.state") == "none" && getprop("init.svc.fastbootd") != "running" {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            std::thread::sleep(Duration::from_millis(120));
            let _ = Command::new("setprop").args(["sys.usb.config", "fastboot"]).status();
            for _ in 0..40 {
                if getprop("init.svc.fastbootd") == "running" {
                    running = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if running {
                break;
            }
            log_line(&format!("fastbootd start attempt {} still waiting, retrying...", attempt + 1));
        }

        log_line(&format!(
            "started userspace fastbootd: running={running}, unmapped_dm={unmapped}, super_holders={remaining}"
        ));
        Ok("Fastbootd 已就绪".into())
    }

    fn stop_fastbootd(&mut self) -> Result<String> {
        let _ = Command::new("setprop").args(["sys.usb.config", "none"]).status();
        std::thread::sleep(Duration::from_millis(300));
        let _ = Command::new("setprop").args(["sys.usb.config", "adb"]).status();
        std::thread::sleep(Duration::from_millis(300));
        // Restore /data mount for Recovery file browser & backups
        auto_mount_data();
        log_line("stopped fastbootd and restored adbd (via none -> adb)");
        Ok("已退出 Fastbootd，ADB 已恢复".into())
    }

    fn fastbootd_running(&self) -> bool {
        Command::new("getprop")
            .arg("init.svc.fastbootd")
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "running")
            .unwrap_or(false)
    }

    fn remount_partition(&mut self, mount_point: &str, read_only: bool) -> Result<String> {
        let target_mp = Self::canonical_mp(mount_point);
        let flag = if read_only { "remount,ro" } else { "remount,rw" };
        let st = Command::new("mount").args(["-o", flag, &target_mp]).status()?;
        if !st.success() {
            anyhow::bail!("重新挂载 {target_mp} 失败 ({st})");
        }
        let mode = if read_only { "只读 (RO)" } else { "可读写 (RW)" };
        log_line(&format!("remounted {target_mp} as {mode}"));
        Ok(format!("{mount_point} 已切换为{mode}"))
    }

    fn rename_path(&mut self, src: &Path, new_name: &str) -> Result<String> {
        let parent = src.parent().ok_or_else(|| anyhow::anyhow!("无法获取父目录"))?;
        let dst = parent.join(new_name);
        std::fs::rename(src, &dst)?;
        Ok(format!("已重命名为 {new_name}"))
    }

    fn export_current_recovery(&mut self) -> Result<String> {
        export_current_recovery_impl()
    }

    fn flash_image_to_partition(
        &self,
        path: &Path,
        part: &str,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<Vec<String>> {
        flash_image_to_partition_slot_impl(path, part, "current", on_line)
    }

    fn flash_image_to_partition_slot(
        &self,
        path: &Path,
        part: &str,
        slot_mode: &str,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<Vec<String>> {
        flash_image_to_partition_slot_impl(path, part, slot_mode, on_line)
    }

    fn flashable_partitions(&self) -> Vec<FlashablePartition> {
        ab::probe_flashable_partitions()
    }

    fn compute_file_hashes(&self, path: &Path) -> Result<(String, String)> {
        meridian_core::hash::compute_file_hashes_pure(path)
    }

    fn extract_zip(&mut self, path: &Path) -> Result<String> {
        extract_zip_impl(path, &mut |_| {})
    }

    fn run_shell(&mut self, cmd: &str) -> Result<Vec<String>> {
        self.run_shell_in_dir(Path::new("/"), cmd)
    }

    fn run_shell_in_dir(&mut self, cwd: &Path, cmd: &str) -> Result<Vec<String>> {
        let mut command = Command::new("/system/bin/sh");
        command.args(["-c", cmd]);
        if cwd.is_dir() {
            command.current_dir(cwd);
        }
        let out = command.output()?;
        let mut out_lines = Vec::new();
        for l in String::from_utf8_lossy(&out.stdout).lines().take(500) {
            out_lines.push(l.to_string());
        }
        for l in String::from_utf8_lossy(&out.stderr).lines().take(120) {
            out_lines.push(format!("! {l}"));
        }
        Ok(out_lines)
    }

    fn is_samsung_device(&self) -> bool {
        let brand = Command::new("getprop")
            .arg("ro.product.brand")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_lowercase())
            .unwrap_or_default();
        let mfr = Command::new("getprop")
            .arg("ro.product.manufacturer")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_lowercase())
            .unwrap_or_default();
        if !brand.is_empty() || !mfr.is_empty() {
            return brand.contains("samsung") || mfr.contains("samsung");
        }
        let info = &self.cached_info.borrow().0;
        let combined = format!("{} {}", info.marketing_name, info.model).to_lowercase();
        combined.contains("galaxy") || combined.contains("samsung") || combined.contains("sm-")
    }

    fn avb_details(&self) -> Vec<(String, String)> {
        let gp = |k: &str| -> String {
            Command::new("getprop")
                .arg(k)
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "N/A".into())
        };
        let vb_node = ab::resolve_partition_block("vbmeta")
            .unwrap_or_else(|| "未检测到".into());
        let flags_str = match self.vbmeta_flags() {
            Some(f) => meridian_core::avb::describe_vbmeta_flags(f),
            None => "无法读取（需解锁或分区不可访问）".into(),
        };
        vec![
            ("VBMeta 头部 Flags".into(), flags_str),
            ("Bootloader 解锁状态".into(), gp("ro.boot.vbmeta.device_state")),
            ("AVB 版本".into(), gp("ro.boot.vbmeta.avb_version")),
            ("VBMeta 哈希算法".into(), gp("ro.boot.vbmeta.hash_alg")),
            ("VBMeta 分区大小".into(), gp("ro.boot.vbmeta.size")),
            ("VBMeta 块设备".into(), vb_node),
        ]
    }

    fn vbmeta_flags(&self) -> Option<u32> {
        use std::io::Read;
        let dev = ab::resolve_partition_block("vbmeta")?;
        let mut f = std::fs::File::open(dev).ok()?;
        let mut hdr = [0u8; meridian_core::avb::AVB_HEADER_SIZE];
        f.read_exact(&mut hdr).ok()?;
        meridian_core::avb::parse_vbmeta_flags(&hdr).ok()
    }

    fn patch_vbmeta_flags(&mut self, flags: u32) -> Result<String> {
        use std::io::{Read, Seek, SeekFrom};
        let dev = ab::resolve_partition_block("vbmeta")
            .ok_or_else(|| anyhow::anyhow!("未找到 vbmeta 分区块设备"))?;
        let mut f = OpenOptions::new().read(true).write(true).open(&dev)?;
        let mut hdr = [0u8; meridian_core::avb::AVB_HEADER_SIZE];
        f.read_exact(&mut hdr)?;
        let old = meridian_core::avb::patch_vbmeta_header_flags(&mut hdr, flags)?;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&hdr)?;
        f.sync_all()?;
        let _ = Command::new("sync").status();
        self.cached_info.borrow_mut().0.avb_status =
            meridian_core::avb::describe_vbmeta_flags(flags);
        let msg = format!(
            "VBMeta ({dev}) flags 已从 0x{old:02X} 修补为 {}",
            meridian_core::avb::describe_vbmeta_flags(flags)
        );
        log_line(&msg);
        Ok(msg)
    }

    fn mtp_enabled(&self) -> bool {
        self.mtp_daemon.is_some()
            || Command::new("getprop")
                .arg("sys.usb.config")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).contains("mtp"))
                .unwrap_or(false)
    }

    fn toggle_mtp(&mut self) -> Result<bool> {
        let next = !self.mtp_enabled();
        if next {
            let root = if Path::new("/data/media/0").is_dir() {
                std::path::PathBuf::from("/data/media/0")
            } else {
                std::path::PathBuf::from("/sdcard")
            };
            let dev_name = self.cached_info.borrow().0.marketing_name.clone();
            let daemon = mtp::MtpDaemon::start(root, dev_name)?;
            self.mtp_daemon = Some(daemon);
            let _ = Command::new("setprop").args(["sys.usb.config", "none"]).status();
            std::thread::sleep(Duration::from_millis(250));
            let _ = Command::new("setprop").args(["sys.usb.config", "mtp,adb"]).status();
            let _ = Command::new("setprop").args(["persist.sys.usb.config", "mtp,adb"]).status();
            log_line("USB MTP standalone Rust FunctionFS daemon started -> mtp,adb");
            Ok(true)
        } else {
            if let Some(d) = self.mtp_daemon.take() {
                d.stop();
            }
            let _ = Command::new("setprop").args(["sys.usb.config", "none"]).status();
            std::thread::sleep(Duration::from_millis(200));
            let _ = Command::new("setprop").args(["sys.usb.config", "adb"]).status();
            let _ = Command::new("setprop").args(["persist.sys.usb.config", "adb"]).status();
            log_line("USB MTP daemon stopped -> adb");
            Ok(false)
        }
    }

    fn list_modules(&self) -> Vec<ModuleEntry> {
        let mut out = Vec::new();
        let dir = Path::new("/data/adb/modules");
        let Ok(entries) = std::fs::read_dir(dir) else {
            return out;
        };
        for e in entries.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let id = e.file_name().to_string_lossy().to_string();
            let mut name = id.clone();
            let mut version = String::new();
            let mut author = String::new();
            if let Ok(prop) = std::fs::read_to_string(p.join("module.prop")) {
                for line in prop.lines() {
                    if let Some(v) = line.strip_prefix("name=") {
                        name = v.trim().to_string();
                    } else if let Some(v) = line.strip_prefix("version=") {
                        version = v.trim().to_string();
                    } else if let Some(v) = line.strip_prefix("author=") {
                        author = v.trim().to_string();
                    }
                }
            }
            out.push(ModuleEntry {
                id,
                name,
                version,
                author,
                enabled: !p.join("disable").exists(),
                pending_remove: p.join("remove").exists(),
            });
        }
        out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        out
    }

    fn toggle_module(&mut self, id: &str) -> Result<bool> {
        let dis = Path::new("/data/adb/modules").join(id).join("disable");
        if dis.exists() {
            std::fs::remove_file(&dis)?;
            Ok(true)
        } else {
            std::fs::write(&dis, b"")?;
            Ok(false)
        }
    }

    fn remove_module(&mut self, id: &str) -> Result<String> {
        let mod_dir = Path::new("/data/adb/modules").join(id);
        let rem = mod_dir.join("remove");
        if rem.exists() {
            std::fs::remove_dir_all(&mod_dir)?;
            Ok(format!("已彻底删除模块 {id}"))
        } else {
            std::fs::write(&rem, b"")?;
            Ok(format!("已标记卸载 {id}（再次点击将立即删除）"))
        }
    }

    fn set_all_modules_enabled(&mut self, enabled: bool) -> Result<String> {
        let dir = Path::new("/data/adb/modules");
        if !dir.is_dir() {
            anyhow::bail!("/data/adb/modules 不存在或 /data 未挂载");
        }
        let mut count = 0usize;
        for e in std::fs::read_dir(dir)? {
            let e = e?;
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let dis = p.join("disable");
            if enabled {
                if dis.exists() {
                    let _ = std::fs::remove_file(&dis);
                }
            } else {
                let _ = std::fs::write(&dis, b"");
            }
            count += 1;
        }
        let _ = Command::new("sync").status();
        let msg = if enabled {
            format!("已重新启用全部 {count} 个模块")
        } else {
            format!("安全模式已生效：已禁用全部 {count} 个模块（防卡米）")
        };
        log_line(&msg);
        Ok(msg)
    }

    fn backup_partitions_info(&self) -> Vec<BackupPartition> {
        backup_partitions_info_impl()
    }

    fn create_backup(&mut self, names: &[String]) -> Result<String> {
        self.create_backup_stream(names, &mut |_| {})
    }

    fn create_backup_stream(
        &self,
        names: &[String],
        on_line: &mut dyn FnMut(&str),
    ) -> Result<String> {
        self.create_backup_stream_opts(names, true, false, on_line)
    }

    fn create_backup_stream_opts(
        &self,
        names: &[String],
        compress: bool,
        to_otg: bool,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<String> {
        self.create_backup_stream_named(names, "", compress, to_otg, on_line)
    }

    fn create_backup_stream_named(
        &self,
        names: &[String],
        backup_name: &str,
        compress: bool,
        to_otg: bool,
        on_line: &mut dyn FnMut(&str),
    ) -> Result<String> {
        let parts = self.backup_partitions_info();
        create_backup_stream_named_impl(&parts, names, backup_name, compress, to_otg, on_line)
    }

    fn delete_backup(&mut self, dir: &Path) -> Result<String> {
        delete_backup_impl(dir)
    }

    fn list_backups(&self) -> Vec<BackupSnapshot> {
        list_backups_impl()
    }

    fn restore_backup(&mut self, dir: &Path) -> Result<String> {
        let parts = self.backup_partitions_info();
        restore_backup_stream_impl(&parts, dir, &[], &mut |_| {})
    }

    fn restore_backup_parts(&mut self, dir: &Path, selected_parts: &[String]) -> Result<String> {
        let parts = self.backup_partitions_info();
        restore_backup_stream_impl(&parts, dir, selected_parts, &mut |_| {})
    }

    fn is_ab_device(&self) -> bool {
        ab::is_ab_device()
    }

    fn active_slot(&self) -> Option<String> {
        ab::current_slot_suffix()
    }

    fn set_active_slot(&mut self, slot: &str) -> Result<String> {
        let msg = ab::set_active_slot(slot)?;
        log_line(&format!("A/B slot switch: {msg}"));
        Ok(msg)
    }

    fn wifi_status(&self) -> WifiStatus {
        wifi::wifi_status()
    }

    fn wifi_cached_networks(&self) -> Vec<WifiNetwork> {
        wifi::cached_networks()
    }

    fn wifi_busy_label(&self) -> Option<String> {
        wifi::busy_label()
    }

    fn wifi_set_enabled(&mut self, enabled: bool) -> Result<()> {
        wifi::set_enabled(enabled)
    }

    fn wifi_scan(&mut self) -> Result<Vec<WifiNetwork>> {
        wifi::scan_networks()
    }

    fn wifi_connect(&mut self, ssid: &str, password: &str) -> Result<String> {
        wifi::connect_network(ssid, password)
    }

    fn web_server_status(&self) -> WebServerStatus {
        web_server::status()
    }

    fn toggle_web_server(&mut self) -> Result<WebServerStatus> {
        let st = web_server::toggle()?;
        log_line(&format!("web_server toggled: running={} url={}", st.running, st.url));
        Ok(st)
    }

    fn super_layout_info(&self) -> Option<SuperLayoutInfo> {
        lp_dm::inspect_super_layout()
    }

    fn sync_recovery_to_inactive_slot(&self, on_line: &mut dyn FnMut(&str)) -> Result<String> {
        ab::sync_recovery_to_inactive_slot(on_line)
    }

    fn fbe_state(&self) -> meridian_core::fbe::FbeState {
        fbe::current_state()
    }

    fn submit_fbe_credential(
        &mut self,
        cred: &meridian_core::fbe::UserCredential,
    ) -> meridian_core::fbe::UnlockResult {
        let res = fbe::submit_credential(cred.clone());
        if matches!(res, meridian_core::fbe::UnlockResult::Success) {
            Self::refresh_dynamic_fields(&mut self.cached_info.borrow_mut().0);
        }
        res
    }

    fn retry_fbe_probe(&mut self) -> meridian_core::fbe::FbeState {
        let st = fbe::retry_probe();
        Self::refresh_dynamic_fields(&mut self.cached_info.borrow_mut().0);
        st
    }

    fn submit_fbe_credential_async(
        &mut self,
        cred: &meridian_core::fbe::UserCredential,
    ) -> Option<meridian_core::fbe::UnlockResult> {
        fbe::submit_credential_async(cred.clone());
        None
    }

    fn take_fbe_unlock_result(&mut self) -> Option<meridian_core::fbe::UnlockResult> {
        let res = fbe::take_unlock_result();
        if matches!(res, Some(meridian_core::fbe::UnlockResult::Success)) {
            Self::refresh_dynamic_fields(&mut self.cached_info.borrow_mut().0);
        }
        res
    }

    fn fbe_verifying(&self) -> bool {
        fbe::is_verifying()
    }

    fn fbe_diagnostic_report(&self) -> String {
        fbe::diagnostic_report()
    }
}

fn configure_cpu_power_management() {
    let base = Path::new("/sys/devices/system/cpu/cpufreq");
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let mut switched = 0u32;
    let mut chosen_gov = String::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("policy") {
            continue;
        }
        let avail = std::fs::read_to_string(dir.join("scaling_available_governors"))
            .unwrap_or_default();
        let gov = if avail.split_whitespace().any(|g| g == "walt") {
            "walt"
        } else if avail.split_whitespace().any(|g| g == "schedutil") {
            "schedutil"
        } else if avail.split_whitespace().any(|g| g == "conservative") {
            "conservative"
        } else {
            continue;
        };
        if std::fs::write(dir.join("scaling_governor"), gov).is_ok() {
            switched += 1;
            chosen_gov = gov.to_string();
        }
    }
    if switched > 0 {
        log_line(&format!(
            "CPU cpufreq switched to '{chosen_gov}' across {switched} policies (idle power saving)"
        ));
    }

    // Unlock Qualcomm LPM deep sleep (C4 / cluster power collapse).
    // Stock Android enables this in init.qcom.post_boot.sh, which doesn't run in Recovery,
    // leaving CPUs trapped in shallow WFI (>99%) and drawing ~250-300mA extra.
    for lpm_path in [
        "/sys/devices/system/cpu/qcom_lpm/parameters/sleep_disabled",
        "/sys/module/lpm_levels/parameters/sleep_disabled",
    ] {
        let p = Path::new(lpm_path);
        if p.exists() {
            let before = std::fs::read_to_string(p).unwrap_or_default();
            if std::fs::write(p, "0").is_ok() {
                let after = std::fs::read_to_string(p).unwrap_or_default();
                log_line(&format!(
                    "Qualcomm LPM unlocked: {lpm_path} ({} -> {})",
                    before.trim(),
                    after.trim()
                ));
            }
        }
    }

    // Allow higher USB input current on Samsung sec-battery so Recovery doesn't drain while connected
    let usb_hi = Path::new("/sys/class/power_supply/battery/batt_high_current_usb");
    if usb_hi.exists() && std::fs::write(usb_hi, "1").is_ok() {
        log_line("enabled Samsung batt_high_current_usb=1");
    }
    let boot_done = Path::new("/sys/class/power_supply/battery/boot_completed");
    if boot_done.exists() {
        let _ = std::fs::write(boot_done, "1");
    }
    // If Samsung sec_battery is stuck in VOTER_USB_100MA (unconfigured 100mA USB cap in Recovery),
    // notify USB configured state via usb_conf_test:
    //   0=UNCONFIGURED(100mA), 1=SUSPENDED(0mA), 2=HIGH_SPEED(500mA), 3=SUPER_SPEED(900mA).
    let voter_path = Path::new("/sys/class/power_supply/battery/voter_status");
    let usb_conf = Path::new("/sys/class/power_supply/battery/usb_conf_test");
    if usb_conf.exists() {
        let voters = std::fs::read_to_string(voter_path).unwrap_or_default();
        if voters.contains("VOTER_USB_100MA") {
            let is_ss = std::fs::read_dir("/sys/class/udc")
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .any(|e| {
                    std::fs::read_to_string(e.path().join("current_speed"))
                        .map(|s| s.contains("super-speed"))
                        .unwrap_or(false)
                });
            let mode = if is_ss { "3" } else { "2" };
            if std::fs::write(usb_conf, mode).is_ok() {
                log_line(&format!(
                    "triggered Samsung usb_conf_test={mode} ({}) to lift VOTER_USB_100MA",
                    if is_ss { "SuperSpeed 900mA" } else { "HighSpeed 500mA" }
                ));
            }
        }
    }

    // Pin UI main thread to Gold/Prime cores (CPU 3..7 on 8-core SoCs) so 1440x3088 software
    // rendering never gets stuck on 307MHz Silver cores while idle CPUs still enter C4 deep sleep.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        for cpu in 3..8 {
            libc::CPU_SET(cpu, &mut set);
        }
        if libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) == 0 {
            log_line("pinned UI thread affinity to Gold/Prime cores (cpu 3..7)");
        }
    }
}

struct InteractiveBoost {
    active: bool,
    last_input: Instant,
    policy_dir: Option<std::path::PathBuf>,
    idle_min_freq: String,
    boost_min_freq: String,
}

impl InteractiveBoost {
    fn new() -> Self {
        // Prefer mid/big cluster (policy3 or policy4) for snappy 120Hz frame rendering during touch
        let mut policy_dir = None;
        let mut idle_min = String::new();
        let mut boost_min = String::new();
        for cand in [
            "/sys/devices/system/cpu/cpufreq/policy3",
            "/sys/devices/system/cpu/cpufreq/policy4",
            "/sys/devices/system/cpu/cpufreq/policy0",
        ] {
            let p = Path::new(cand);
            if p.join("scaling_min_freq").exists() {
                let hw_min = std::fs::read_to_string(p.join("cpuinfo_min_freq"))
                    .unwrap_or_else(|_| "499200".into())
                    .trim()
                    .to_string();
                let avail = std::fs::read_to_string(p.join("scaling_available_frequencies"))
                    .unwrap_or_default();
                let freqs: Vec<u64> = avail
                    .split_whitespace()
                    .filter_map(|s| s.parse::<u64>().ok())
                    .collect();
                // Pick ~70% of available frequency table (~1.8-2.0GHz) for sub-8ms software render
                let target = if !freqs.is_empty() {
                    freqs[(freqs.len() * 7 / 10).min(freqs.len() - 1)].to_string()
                } else {
                    "1804800".into()
                };
                policy_dir = Some(p.to_path_buf());
                idle_min = hw_min;
                boost_min = target;
                break;
            }
        }
        Self {
            active: false,
            last_input: Instant::now(),
            policy_dir,
            idle_min_freq: idle_min,
            boost_min_freq: boost_min,
        }
    }

    fn pulse(&mut self) {
        self.last_input = Instant::now();
        if !self.active {
            if let Some(dir) = &self.policy_dir {
                let _ = std::fs::write(dir.join("scaling_min_freq"), &self.boost_min_freq);
            }
            self.active = true;
        }
    }

    fn maybe_relax(&mut self) {
        if self.active && self.last_input.elapsed() >= Duration::from_millis(1200) {
            if let Some(dir) = &self.policy_dir {
                let _ = std::fs::write(dir.join("scaling_min_freq"), &self.idle_min_freq);
            }
            self.active = false;
        }
    }
}

fn auto_mount_data() {
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    if !mounts.lines().any(|l| l.split_whitespace().nth(1) == Some("/data")) {
        let _ = std::fs::create_dir_all("/data");
        let ok = Command::new("mount")
            .args(["-t", "f2fs", "/dev/block/by-name/userdata", "/data"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            log_line("auto-mounted /data (f2fs)");
        }
    }
    if Path::new("/data/media/0").is_dir() {
        let mounts2 = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        if !mounts2.lines().any(|l| l.split_whitespace().nth(1) == Some("/sdcard")) {
            let _ = std::fs::create_dir_all("/sdcard");
            let ok = Command::new("mount")
                .args(["--bind", "/data/media/0", "/sdcard"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                log_line("bind-mounted /data/media/0 -> /sdcard");
            }
        }
    }
}

fn auto_mount_cache() {
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    if mounts.lines().any(|l| l.split_whitespace().nth(1) == Some("/cache")) {
        let _ = Command::new("mount").args(["-o", "remount,rw", "/cache"]).status();
        return;
    }
    let _ = std::fs::create_dir_all("/cache");
    for dev in ["/dev/block/by-name/cache", "/dev/block/bootdevice/by-name/cache"] {
        if !Path::new(dev).exists() {
            continue;
        }
        for fs in ["ext4", "f2fs"] {
            if Command::new("mount")
                .args(["-t", fs, "-o", "rw", dev, "/cache"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
            {
                log_line(&format!("auto-mounted /cache ({fs}, {dev})"));
                return;
            }
        }
    }
}

fn path_available_bytes(path: &Path) -> u64 {
    let Ok(cpath) = CString::new(path.to_string_lossy().as_bytes()) else {
        return 0;
    };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut st) };
    if rc != 0 {
        return 0;
    }
    (st.f_bavail as u64).saturating_mul(st.f_frsize as u64)
}

fn is_dir_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".meridian_probe_{}", std::process::id()));
    match OpenOptions::new().create(true).write(true).truncate(true).open(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

struct CacheStashGuard {
    bind_mounted: bool,
}

impl Drop for CacheStashGuard {
    fn drop(&mut self) {
        if !self.bind_mounted {
            return;
        }
        let ok = Command::new("umount")
            .arg("/cache")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            if let Ok(mp) = CString::new("/cache") {
                unsafe {
                    libc::umount2(mp.as_ptr(), libc::MNT_DETACH);
                }
            }
        }
        let _ = std::fs::remove_dir_all("/data/ota_stash");
    }
}

fn ensure_cache_stash_for_ota(
    zip_path: &Path,
    required_cache: u64,
    emit: &mut dyn FnMut(String),
) -> Result<(std::path::PathBuf, CacheStashGuard)> {
    auto_mount_cache();
    let needed = required_cache
        .saturating_add(16 * 1024 * 1024)
        .max(32 * 1024 * 1024);
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let cache_mounted = mounts
        .lines()
        .any(|l| l.split_whitespace().nth(1) == Some("/cache"));
    if cache_mounted
        && is_dir_writable(Path::new("/cache/recovery"))
        && path_available_bytes(Path::new("/cache")) >= needed
    {
        return Ok((
            zip_path.to_path_buf(),
            CacheStashGuard { bind_mounted: false },
        ));
    }

    auto_mount_data();
    let mounts2 = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let data_mounted = mounts2
        .lines()
        .any(|l| l.split_whitespace().nth(1) == Some("/data"));
    if !data_mounted {
        anyhow::bail!("/cache 不可用或空间不足（需要 {} MiB），且 /data 未挂载", needed / (1024 * 1024));
    }
    let stash_root = Path::new("/data/ota_stash");
    let stash_rec = stash_root.join("recovery");
    if !is_dir_writable(&stash_rec) {
        anyhow::bail!("无法创建或写入 /data/ota_stash/recovery");
    }
    let avail_data = path_available_bytes(Path::new("/data"));
    if avail_data < needed {
        anyhow::bail!(
            "/data 剩余空间不足以提供 OTA stash（可用 {} MiB，需要 {} MiB）",
            avail_data / (1024 * 1024),
            needed / (1024 * 1024)
        );
    }

    // If the source ZIP itself lives inside /cache, copy it into /data/ota_stash before
    // bind-mounting /data/ota_stash over /cache so the package remains reachable.
    let mut effective_zip = zip_path.to_path_buf();
    if zip_path.starts_with("/cache") {
        let fname = zip_path
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("无法解析 OTA 文件名"))?;
        let relocated = stash_root.join(fname);
        std::fs::copy(zip_path, &relocated)?;
        effective_zip = Path::new("/cache").join(fname);
    }

    let _ = std::fs::create_dir_all("/cache");
    let st = Command::new("mount")
        .args(["--bind", "/data/ota_stash", "/cache"])
        .status()?;
    if !st.success() {
        anyhow::bail!("绑定挂载 /data/ota_stash -> /cache 失败 ({st})");
    }
    emit(format!(
        "[OTA] /cache 不可用或空间不足，已自动回退绑定 /data/ota_stash -> /cache（可用 {} MiB）",
        avail_data / (1024 * 1024)
    ));
    Ok((
        effective_zip,
        CacheStashGuard { bind_mounted: true },
    ))
}

fn detect_default_skin() -> SkinStyle {
    let brand = Command::new("getprop")
        .arg("ro.product.brand")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_lowercase())
        .unwrap_or_default();
    let mfr = Command::new("getprop")
        .arg("ro.product.manufacturer")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_lowercase())
        .unwrap_or_default();
    let combined = format!("{brand} {mfr}");
    if combined.contains("xiaomi") || combined.contains("redmi") || combined.contains("poco") {
        SkinStyle::HyperOs
    } else if combined.contains("oneplus") || combined.contains("oplus") || combined.contains("realme") {
        SkinStyle::OxygenOs
    } else {
        SkinStyle::OneUi
    }
}

fn settings_file_path() -> Option<&'static Path> {
    if Path::new("/data/adb").is_dir() || Path::new("/data/media/0").is_dir() {
        Some(Path::new("/data/adb/meridian/settings.conf"))
    } else if Path::new("/cache").is_dir() {
        Some(Path::new("/cache/meridian/settings.conf"))
    } else {
        None
    }
}

fn load_persisted_settings(app: &mut App, backend: &mut AndroidBackend) {
    let candidates = [
        Path::new("/data/adb/meridian/settings.conf"),
        Path::new("/cache/meridian/settings.conf"),
    ];
    for path in candidates {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let k = k.trim();
            let v = v.trim();
            match k {
                "mode" => {
                    app.mode = if v == "dark" {
                        ColorMode::Dark
                    } else {
                        ColorMode::Light
                    };
                }
                "tz_hours" => {
                    if let Ok(tz) = v.parse::<i32>() {
                        app.tz_hours = tz.clamp(-12, 14);
                    }
                }
                "brightness_pct" => {
                    if let Ok(b) = v.parse::<u8>() {
                        app.brightness_pct = b.clamp(1, 100);
                    }
                }
                "haptic_enabled" => {
                    app.haptic_enabled = v == "1" || v == "true";
                }
                "haptic_pct" => {
                    if let Ok(h) = v.parse::<u8>() {
                        app.haptic_pct = h.clamp(0, 100);
                    }
                }
                "screen_timeout_secs" => {
                    if let Ok(t) = v.parse::<u64>() {
                        if matches!(t, 0 | 30 | 60 | 120 | 300) {
                            app.screen_timeout_secs = t;
                        }
                    }
                }
                "lockscreen_enabled" => {
                    app.lockscreen_enabled = v == "1" || v == "true";
                }
                "auto_brightness" => {
                    app.auto_brightness = v == "1" || v == "true";
                }
                "auto_brightness_bias" => {
                    if let Ok(b) = v.parse::<f32>() {
                        app.auto_brightness_bias = b.clamp(-40.0, 40.0);
                    }
                }
                _ => {}
            }
        }
        backend.set_brightness(app.brightness_pct);
        log_line(&format!(
            "loaded settings from {} (mode={:?}, bl={}%, timeout={}s, lock={})",
            path.display(),
            app.mode,
            app.brightness_pct,
            app.screen_timeout_secs,
            app.lockscreen_enabled
        ));
        return;
    }
}

fn save_persisted_settings(app: &App) {
    let Some(path) = settings_file_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mode_str = match app.mode {
        ColorMode::Dark => "dark",
        ColorMode::Light => "light",
    };
    let content = format!(
        "mode={}\ntz_hours={}\nbrightness_pct={}\nhaptic_enabled={}\nhaptic_pct={}\nscreen_timeout_secs={}\nlockscreen_enabled={}\nauto_brightness={}\nauto_brightness_bias={:.1}\n",
        mode_str,
        app.tz_hours,
        app.brightness_pct,
        if app.haptic_enabled { 1 } else { 0 },
        app.haptic_pct,
        app.screen_timeout_secs,
        if app.lockscreen_enabled { 1 } else { 0 },
        if app.auto_brightness { 1 } else { 0 },
        app.auto_brightness_bias,
    );
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, content.as_bytes()).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    } else {
        let _ = std::fs::write(path, content.as_bytes());
    }
}

/// Unlock Samsung's USB Secure Lock (`usb_sl`) in Recovery so Type-C USB-OTG host mode
/// is not blocked by `usb_notify` (`SKY_DEFAULT` -> `SUNNY_WORK_MODE` = `USB_NOTIFY_UNLOCK`).
fn unlock_samsung_usb_host() {
    let sl_path = Path::new("/sys/class/usb_notify/usb_control/usb_sl");
    if sl_path.exists() {
        let cur = std::fs::read_to_string(sl_path).unwrap_or_default();
        if cur.trim() != "SUNNY_WORK_MODE" {
            if std::fs::write(sl_path, "SUNNY_WORK_MODE").is_ok() {
                log_line(&format!(
                    "unlocked Samsung USB Host (usb_sl: {} -> SUNNY_WORK_MODE)",
                    cur.trim()
                ));
            }
        }
    }
    let dis_path = Path::new("/sys/class/usb_notify/usb_control/disable");
    if dis_path.exists() {
        let cur = std::fs::read_to_string(dis_path).unwrap_or_default();
        if cur.trim() != "OFF" {
            let _ = std::fs::write(dis_path, "OFF");
        }
    }
}

fn flash_package_stream_impl(
    path: &Path,
    on_line: &mut dyn FnMut(&str),
) -> Result<Vec<String>> {
    use std::io::{BufRead, BufReader, Read};
    use std::process::Stdio;

    let mut logs = Vec::new();
    let mut emit = |msg: String| {
        log_line(&format!("flash: {msg}"));
        on_line(&msg);
        logs.push(msg);
    };
    emit(format!("[Meridian] 开始刷入 {}", path.display()));
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();

    if ext == "img" {
        let part = if fname.contains("vendor_kernel_boot") {
            "vendor_kernel_boot"
        } else if fname.contains("vendor_boot") {
            "vendor_boot"
        } else if fname.contains("init_boot") {
            "init_boot"
        } else if fname.contains("recovery") {
            "recovery"
        } else if fname.contains("boot") {
            "boot"
        } else if fname.contains("dtbo") {
            "dtbo"
        } else if fname.contains("vbmeta_system") {
            "vbmeta_system"
        } else if fname.contains("vbmeta") {
            "vbmeta"
        } else if fname.contains("super") {
            "super"
        } else {
            anyhow::bail!("无法从文件名识别目标分区: {fname}");
        };
        return flash_image_to_partition_slot_impl(path, part, "current", on_line);
    }

    if ext == "zip" {
        if ota::try_flash(path, &mut emit)? {
            return Ok(logs);
        }
        let reqs = ota::inspect_zip_requirements(path);
        let ub = Path::new("/tmp/meridian_update_binary");
        emit("[Meridian] 正在从 ZIP 提取 update-binary...".into());
        let unzip = ota::tool("unzip");
        if unzip.is_none() {
            emit("[Meridian] 未找到 unzip，使用内置 ZIP 解压器".into());
        }
        let bytes = archive::updater(path, unzip.as_deref())?;
        std::fs::write(ub, &bytes)?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(ub, std::fs::Permissions::from_mode(0o755))?;
        let is_elf = meridian_core::is_elf_binary(&bytes);

        let mut effective_zip = path.to_path_buf();
        let mut _cache_guard: Option<CacheStashGuard> = None;
        if is_elf {
            fbe::teardown_for_reboot();
            let (unmapped, remaining) = lp_dm::unmap_all_super_partitions();
            if unmapped > 0 || remaining > 0 || reqs.has_dynamic_partitions_op_list {
                emit(format!(
                    "[OTA] 已释放 {unmapped} 个 super 动态分区映射（剩余占用 {remaining}）"
                ));
            }
            if reqs.required_cache_bytes > 0 || reqs.has_dynamic_partitions_op_list {
                let (zip_for_ub, guard) =
                    ensure_cache_stash_for_ota(path, reqs.required_cache_bytes, &mut emit)?;
                effective_zip = zip_for_ub;
                _cache_guard = Some(guard);
            }
        }

        let mut child = if is_elf {
            emit("[Meridian] 检测到原生 ELF update-binary，直接执行...".into());
            Command::new(ub)
                .args(["3", "1", &effective_zip.to_string_lossy()])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?
        } else {
            emit("[Meridian] 检测到 Shell 脚本 update-binary，通过 /system/bin/sh 执行...".into());
            Command::new("/system/bin/sh")
                .args(["/tmp/meridian_update_binary", "3", "1", &effective_zip.to_string_lossy()])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?
        };

        // Drain diagnostics concurrently: a full stderr pipe can deadlock the updater.
        let stderr = child.stderr.take().map(|mut stream| std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stream.by_ref().take(65536).read_to_end(&mut buf);
            let _ = std::io::copy(&mut stream, &mut std::io::sink());
            String::from_utf8_lossy(&buf).into_owned()
        }));
        if let Some(stdout) = child.stdout.take() {
            let mut progress = ota::Progress::default();
            let mut last_pct: Option<u32> = None;
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if let Some(pct) = progress.parse(&line) {
                    if last_pct != Some(pct) {
                        last_pct = Some(pct);
                        emit(format!("[进度] {pct}%"));
                    }
                } else if let Some(rest) = line.strip_prefix("ui_print") {
                    let msg = rest.strip_prefix(' ').unwrap_or(rest);
                    if !msg.trim().is_empty() {
                        emit(msg.to_string());
                    }
                } else if !line.trim().is_empty()
                    && !line.starts_with("log ")
                    && !line.starts_with("clear_display")
                {
                    emit(line);
                }
            }
        }
        let status = child.wait()?;
        let err = stderr.and_then(|t| t.join().ok()).unwrap_or_default();
        drop(_cache_guard);
        if !status.success() {
            if !err.trim().is_empty() {
                emit(format!("STDERR: {}", err.trim()));
            }
            anyhow::bail!("update-binary 退出码 {status}");
        }
        let _ = Command::new("sync").status();
        emit("[Meridian] ZIP 卡刷完成！".into());
        return Ok(logs);
    }

    anyhow::bail!("暂不支持该文件格式（仅支持 .zip / .img）")
}

fn flash_image_to_partition_slot_impl(
    path: &Path,
    part: &str,
    slot_mode: &str,
    on_line: &mut dyn FnMut(&str),
) -> Result<Vec<String>> {
    use std::io::Read;
    let mut logs = Vec::new();
    let mut emit = |msg: String| {
        log_line(&format!("flash_img: {msg}"));
        on_line(&msg);
        logs.push(msg);
    };
    let targets = ab::resolve_partition_block_for_slot(part, slot_mode);
    if targets.is_empty() {
        anyhow::bail!("目标分区节点不存在: /dev/block/by-name/{part}");
    }
    let total_bytes = std::fs::metadata(path)?.len().max(1);
    let target_count = targets.len() as u64;
    for (idx, (disp_name, dev)) in targets.iter().enumerate() {
        emit(format!(
            "[Meridian] 直刷镜像 {} -> {dev} ({:.1} MB)",
            path.file_name().unwrap_or_default().to_string_lossy(),
            total_bytes as f64 / 1_048_576.0
        ));
        let mut src = std::fs::File::open(path)?;
        let mut dst = OpenOptions::new().write(true).open(dev)?;
        let mut buf = vec![0u8; 4 * 1024 * 1024];
        let mut written = 0u64;
        let mut last_pct = 0u64;
        loop {
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
            written += n as u64;
            let pct = (written * 100 / total_bytes).min(100);
            if pct >= last_pct + 5 || pct == 100 {
                last_pct = pct;
                let overall = ((idx as u64 * 100) + pct) / target_count;
                emit(format!(
                    "[进度] {overall}% · 写入 {disp_name}: {pct}% ({:.1} / {:.1} MB)",
                    written as f64 / 1_048_576.0,
                    total_bytes as f64 / 1_048_576.0
                ));
            }
        }
        dst.sync_all()?;
        emit(format!("[Meridian] {disp_name} 分区写入完成"));
    }
    let _ = Command::new("sync").status();
    emit("[Meridian] 所有目标分区写入完成并已 sync".into());
    Ok(logs)
}

fn start_adb_sideload_cancelable_impl(
    cancel: &AtomicBool,
    mut on_install: impl FnMut(),
    on_line: &mut dyn FnMut(&str),
) -> Result<Vec<String>> {
    let mut logs = Vec::new();
    let mut emit = |msg: String| {
        log_line(&format!("sideload: {msg}"));
        on_line(&msg);
        logs.push(msg);
    };
    if !Path::new("/system/bin/minadbd").exists() {
        anyhow::bail!("当前 Recovery 镜像缺少 /system/bin/minadbd");
    }
    emit("[Sideload] 正在切换至 minadbd 接收模式...".into());
    emit("[Sideload] 请在电脑执行: adb sideload <刷机包.zip>".into());
    let flashed = sideload::run(cancel, &mut |path| {
        on_install();
        on_line("[Sideload] FUSE 已就绪，开始刷入，写入期间无法取消");
        flash_package_stream_impl(path, on_line)
    })?;
    if let Some(lines) = flashed {
        logs.extend(lines);
    } else {
        let msg = "[Sideload] 已取消 ADB Sideload";
        on_line(msg);
        logs.push(msg.into());
    }
    Ok(logs)
}

fn backup_partitions_info_impl() -> Vec<BackupPartition> {
    let slot = ab::current_slot_suffix().unwrap_or_default();
    let candidates = [
        ("boot", "Boot"),
        ("init_boot", "Init Boot"),
        ("recovery", "Recovery"),
        ("vendor_boot", "Vendor Boot"),
        ("dtbo", "DTBO"),
        ("super", "Super"),
        ("efs", "EFS"),
        ("sec_efs", "Sec EFS"),
        ("optics", "Optics"),
        ("prism", "Prism"),
        ("modem", "Modem"),
        ("vbmeta", "VBMeta"),
        ("vbmeta_system", "VBMeta System"),
    ];
    let mut out = vec![BackupPartition {
        name: "data".into(), label: "Data · 文件备份".into(),
        block_path: "/data".into(), size_mb: 0,
    }];
    for (name, label) in candidates {
        let p_slot = Path::new("/dev/block/by-name").join(format!("{name}{slot}"));
        let p_plain = Path::new("/dev/block/by-name").join(name);
        let path = if !slot.is_empty() && p_slot.exists() {
            p_slot
        } else if p_plain.exists() {
            p_plain
        } else {
            continue;
        };
        let mut size_mb = 0u64;
        if let Ok(canon) = std::fs::canonicalize(&path) {
            if let Some(dev_name) = canon.file_name().and_then(|n| n.to_str()) {
                let sys = format!("/sys/class/block/{dev_name}/size");
                if let Ok(s) = std::fs::read_to_string(&sys) {
                    if let Ok(sectors) = s.trim().parse::<u64>() {
                        size_mb = (sectors * 512) / (1024 * 1024);
                    }
                }
            }
        }
        out.push(BackupPartition {
            name: name.into(),
            label: label.into(),
            block_path: path,
            size_mb: size_mb.max(1),
        });
    }
    out
}

fn backup_entry(name: &str) -> Option<(&str, bool)> {
    let stem = name.strip_suffix(".gz").unwrap_or(name);
    let gzip = stem != name;
    if stem == "data.tar" {
        return Some(("data", gzip));
    }
    stem.strip_suffix(".img").filter(|p| *p != "data").map(|p| (p, gzip))
}

fn list_backups_impl() -> Vec<BackupSnapshot> {
    let mut out = Vec::new();
    for base in [
        Path::new("/data/media/0/Meridian/Backups"),
        Path::new("/usb_otg/Meridian/Backups"),
    ] {
        let Ok(entries) = std::fs::read_dir(base) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if !p.is_dir() || p.join(".incomplete").exists() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            let mut part_entries: Vec<(String, u64)> = Vec::new();
            let mut total_mb = 0u64;
            if let Ok(sub) = std::fs::read_dir(&p) {
                for f in sub.flatten() {
                    let fname = f.file_name().to_string_lossy().to_string();
                    if let Some((stem, _)) = backup_entry(&fname) {
                        let sz_mb = f
                            .metadata()
                            .map(|m| (m.len() + 524_287) / (1024 * 1024))
                            .unwrap_or(0)
                            .max(1);
                        total_mb += sz_mb;
                        part_entries.push((stem.to_string(), sz_mb));
                    }
                }
            }
            if !part_entries.is_empty() {
                part_entries.sort_by(|a, b| a.0.cmp(&b.0));
                let names: Vec<&str> = part_entries.iter().map(|(n, _)| n.as_str()).collect();
                let has_sha = p.join("backup.sha256").exists();
                let source_slot = std::fs::read_to_string(p.join("backup.meta"))
                    .ok()
                    .and_then(|txt| {
                        txt.lines()
                            .find_map(|l| l.strip_prefix("slot="))
                            .map(|s| s.trim().to_string())
                            .filter(|s| s == "_a" || s == "_b")
                    });
                let tag = if base.starts_with("/usb_otg") { "[OTG] " } else { "" };
                let slot_tag = match source_slot.as_deref() {
                    Some("_a") => "Slot A · ",
                    Some("_b") => "Slot B · ",
                    _ => "",
                };
                let sha_tag = if has_sha { " · SHA256" } else { "" };
                out.push(BackupSnapshot {
                    name: format!("{tag}{name}"),
                    path: p,
                    summary: format!("{slot_tag}{} ({} MB{})", names.join(", "), total_mb, sha_tag),
                    partitions: part_entries,
                    has_sha256: has_sha,
                    source_slot,
                });
            }
        }
    }
    out.sort_by(|a, b| b.name.cmp(&a.name));
    out
}

fn delete_backup_impl(dir: &Path) -> Result<String> {
    let allowed = [
        Path::new("/data/media/0/Meridian/Backups"),
        Path::new("/usb_otg/Meridian/Backups"),
        Path::new("/tmp/meridian_backups"),
    ];
    if !allowed.iter().any(|base| dir.starts_with(base) && dir != *base) {
        anyhow::bail!("拒绝删除非备份目录: {}", dir.display());
    }
    let name = dir.file_name().unwrap_or_default().to_string_lossy().to_string();
    std::fs::remove_dir_all(dir)?;
    let _ = Command::new("sync").status();
    log_line(&format!("deleted backup snapshot: {}", dir.display()));
    Ok(format!("已删除备份快照 {name}"))
}

fn create_backup_stream_named_impl(
    parts: &[BackupPartition],
    names: &[String],
    backup_name: &str,
    compress: bool,
    to_otg: bool,
    on_line: &mut dyn FnMut(&str),
) -> Result<String> {
    use std::io::Read;
    if names.is_empty() {
        anyhow::bail!("请先选择至少一个分区");
    }
    if names.iter().any(|n| n == "data") {
        data::ready(false)?;
        on_line("[Data] 备份未加密，请妥善保存。跳过媒体和缓存目录");
    }
    let clean_name = backup_name.trim();
    if clean_name.contains('/') || clean_name.contains("..") {
        anyhow::bail!("备份名称不能包含 / 或 ..");
    }
    let folder_name = if clean_name.is_empty() {
        chrono::Utc::now()
            .with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).unwrap())
            .format("%Y%m%d-%H%M%S")
            .to_string()
    } else {
        clean_name.to_string()
    };
    let base_dir = if to_otg {
        if !Path::new("/usb_otg").is_dir()
            || !std::fs::read_to_string("/proc/mounts")
                .unwrap_or_default()
                .lines()
                .any(|l| l.split_whitespace().nth(1) == Some("/usb_otg"))
        {
            anyhow::bail!("USB-OTG 未挂载，请先在「分区挂载」开启 USB-OTG");
        }
        Path::new("/usb_otg/Meridian/Backups")
    } else if Path::new("/data/media/0").is_dir() {
        Path::new("/data/media/0/Meridian/Backups")
    } else {
        Path::new("/tmp/meridian_backups")
    };
    let root = base_dir.join(&folder_name);
    std::fs::create_dir_all(base_dir)?;
    std::fs::create_dir(&root).map_err(|e| anyhow::anyhow!("无法新建备份目录，请检查名称是否重复: {e}"))?;
    std::fs::write(root.join(".incomplete"), b"")?;
    let gzip = ota::tool("gzip");
    if compress && gzip.is_none() {
        on_line("[备份] 未找到 gzip，使用内置 gzip 压缩");
    }
    let use_gzip = compress;
    let target_parts: Vec<&BackupPartition> = parts
        .iter()
        .filter(|p| names.iter().any(|n| n == &p.name))
        .collect();
    anyhow::ensure!(!target_parts.is_empty(), "没有可备份的分区");
    let total_parts = target_parts.len();
    let mut backed = 0usize;
    let mut sha_lines = Vec::new();
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    for (p_idx, p) in target_parts.iter().enumerate() {
        let suffix = if p.name == "data" { "tar" } else { "img" };
        let out_name = format!("{}.{suffix}{}", p.name, if compress { ".gz" } else { "" });
        let out_path = root.join(&out_name);
        on_line(&format!(
            "[进度] {}% · [备份 {}/{}] 正在读取 {} ({}{})...",
            (p_idx * 100) / total_parts,
            p_idx + 1,
            total_parts,
            p.name,
            if p.name == "data" { "文件".into() } else { format!("{} MB", p.size_mb) },
            if use_gzip { ", gzip" } else { "" }
        ));

        let total_bytes = (p.size_mb.max(1)) * 1024 * 1024;
        let mut copied = 0u64;
        let mut last_step = 0u64;
        archive::write_backup(&out_path, compress, gzip.as_deref(), |dst| {
            if p.name == "data" {
                return data::pack(&p.block_path, dst, on_line);
            }
            let mut src = std::fs::File::open(&p.block_path)?;
            loop {
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                dst.write_all(&buf[..n])?;
                copied += n as u64;
                if total_bytes >= 32 * 1024 * 1024 {
                    let pct = (copied * 100 / total_bytes).min(100);
                    if pct >= last_step + 10 {
                        last_step = pct;
                        let overall = ((p_idx as u64 * 100) + pct) / total_parts as u64;
                        on_line(&format!("[进度] {overall}% · {}: {pct}% ({} / {} MB)",
                            p.name, copied / (1024 * 1024), p.size_mb));
                    }
                }
            }
            Ok(())
        })?;
        on_line(&format!("[备份] 正在计算 SHA-256: {out_name}"));
        let (_, sha256) = meridian_core::hash::compute_file_hashes_pure(&out_path)?;
        sha_lines.push(format!("{sha256}  {out_name}"));
        let final_mb = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0) as f64 / 1_048_576.0;
        backed += 1;
        on_line(&format!(
            "[进度] {}% · [备份] {} 完成 ({:.1} MB)",
            (backed * 100) / total_parts,
            out_name,
            final_mb
        ));
    }
    if !sha_lines.is_empty() {
        std::fs::write(root.join("backup.sha256"), sha_lines.join("\n") + "\n")?;
    }
    if let Some(slot) = ab::current_slot_suffix() {
        let _ = std::fs::write(root.join("backup.meta"), format!("slot={slot}\n"));
    }
    let _ = Command::new("sync").status();
    std::fs::remove_file(root.join(".incomplete"))?;
    let summary = format!(
        "已备份 {backed} 个分区到 {}/{folder_name}{}",
        base_dir.display(),
        if use_gzip { " (gzip+SHA256)" } else { " (SHA256)" }
    );
    log_line(&summary);
    on_line(&format!("[备份] {summary}"));
    Ok(summary)
}

fn restore_backup_stream_impl(
    parts: &[BackupPartition],
    dir: &Path,
    selected_parts: &[String],
    on_line: &mut dyn FnMut(&str),
) -> Result<String> {
    use anyhow::Context;
    use std::collections::HashMap;
    use std::io::Read;

    anyhow::ensure!(!dir.join(".incomplete").exists(), "备份未完成，已拒绝恢复");
    let mut expected_sha: HashMap<String, String> = HashMap::new();
    let sha_file = dir.join("backup.sha256");
    if let Ok(content) = std::fs::read_to_string(&sha_file) {
        for line in content.lines() {
            let mut it = line.split_whitespace();
            if let (Some(hash), Some(fname)) = (it.next(), it.next()) {
                expected_sha.insert(fname.trim_start_matches('*').to_string(), hash.to_lowercase());
            }
        }
    }

    let mut to_restore: Vec<(String, std::path::PathBuf, String, bool, std::path::PathBuf)> = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let fp = e.path();
        let fname = e.file_name().to_string_lossy().to_string();
        let Some((stem, is_gz)) = backup_entry(&fname) else { continue };
        let stem = stem.to_owned();
        // A legacy restore-all request has no explicit Data confirmation.
        if stem == "data" && !selected_parts.iter().any(|s| s == "data") {
            continue;
        }
        if !selected_parts.is_empty() && !selected_parts.iter().any(|s| s == &stem) {
            continue;
        }
        if let Some(target) = parts.iter().find(|p| p.name == stem) {
            anyhow::ensure!(e.file_type()?.is_file(), "备份条目不是普通文件");
            anyhow::ensure!(!to_restore.iter().any(|it| it.0 == stem), "重复的备份条目: {stem}");
            to_restore.push((stem, fp, fname, is_gz, target.block_path.clone()));
        }
    }
    if to_restore.is_empty() {
        anyhow::bail!("未匹配到任何可恢复的分区镜像");
    }
    anyhow::ensure!(selected_parts.iter().all(|p| to_restore.iter().any(|item| &item.0 == p)),
        "所选备份不完整或分区不存在");
    to_restore.sort_by(|a, b| a.0.cmp(&b.0));
    if selected_parts.iter().any(|p| p == "data") {
        anyhow::ensure!(to_restore.iter().all(|item| expected_sha.contains_key(&item.2)),
            "包含 Data 的恢复必须有完整的 SHA-256 清单");
        data::ready(true)?;
    }
    if let Some(cur_slot) = ab::current_slot_suffix() {
        let has_block = to_restore.iter().any(|item| item.0 != "data");
        if has_block {
            let src_slot = std::fs::read_to_string(dir.join("backup.meta"))
                .ok()
                .and_then(|t| t.lines().find_map(|l| l.strip_prefix("slot=")).map(|s| s.trim().to_string()));
            if let Some(src) = src_slot.as_deref() {
                if src != cur_slot {
                    on_line(&format!("[警告] 跨槽恢复：备份来源为 {src}，当前写入槽位为 {cur_slot}"));
                } else {
                    on_line(&format!("[恢复] 目标槽位核对一致: {cur_slot}"));
                }
            } else {
                on_line(&format!("[恢复] A/B 设备当前写入目标槽位: {cur_slot}"));
            }
        }
    }

    // Phase 1: Verify SHA-256 of every selected partition before writing a single byte to flash!
    if !expected_sha.is_empty() {
        on_line(&format!("[恢复] 正在校验所选 {} 个分区的 SHA-256 完整性...", to_restore.len()));
        for (stem, fp, fname, gz, root) in &to_restore {
            if let Some(want) = expected_sha.get(fname) {
                if stem == "data" {
                    on_line("[Data] 预检归档、空间及挂载点…");
                    data::restore(root, fp, *gz, false, want, on_line)?;
                } else {
                    let (_, got) = meridian_core::hash::compute_file_hashes_pure(fp)?;
                    if &got != want {
                        anyhow::bail!("分区 {stem} ({fname}) SHA256 校验失败，已中止恢复以保护设备！");
                    }
                }
                on_line(&format!("[恢复] SHA256 校验通过: {fname}"));
            }
        }
    }

    // Phase 2: Stream selected images to block devices
    let total = to_restore.len();
    let mut restored = 0usize;
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    for (idx, (stem, fp, fname, is_gz, block_path)) in to_restore.iter().enumerate() {
        on_line(&format!(
            "[进度] {}% · [恢复 {}/{}] 正在写入 {} -> {}...",
            (idx * 100) / total,
            idx + 1,
            total,
            stem,
            block_path.display()
        ));
        if stem == "data" {
            on_line("[Data] 清理前复核备份，恢复将保留 /data/media");
            let want = expected_sha.get(fname).context("Data 备份缺少 SHA-256")?;
            data::restore(block_path, fp, *is_gz, true, want, on_line)?;
        } else if *is_gz {
            let gzip = ota::tool("gzip");
            if gzip.is_none() {
                on_line("[恢复] 未找到 gzip，使用内置 gzip 解压");
            }
            let mut dst = OpenOptions::new().write(true).open(block_path)?;
            archive::restore_gzip(fp, &mut dst, gzip.as_deref())?;
        } else {
            let mut src = std::fs::File::open(fp)?;
            let mut dst = OpenOptions::new().write(true).open(block_path)?;
            loop {
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                dst.write_all(&buf[..n])?;
            }
            dst.sync_all()?;
        }
        restored += 1;
        on_line(&format!(
            "[进度] {}% · [恢复] {} 分区已写回",
            (restored * 100) / total,
            stem
        ));
    }
    let _ = Command::new("sync").status();
    let summary = format!("已恢复 {restored} 项备份");
    log_line(&summary);
    on_line(&format!("[恢复] {summary}"));
    Ok(summary)
}

fn wipe_target_impl(target: &str) -> Result<String> {
    match target {
        "Cache" => {
            if let Ok(entries) = std::fs::read_dir("/cache") {
                for e in entries.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        let _ = std::fs::remove_dir_all(&p);
                    } else {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
            let _ = Command::new("sync").status();
            Ok("已清除 Cache".into())
        }
        "Dalvik / Cache" => {
            let _ = Command::new("rm")
                .args(["-rf", "/data/dalvik-cache", "/cache/dalvik-cache"])
                .status();
            if let Ok(entries) = std::fs::read_dir("/cache") {
                for e in entries.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        let _ = std::fs::remove_dir_all(&p);
                    } else {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
            let _ = Command::new("sync").status();
            Ok("已清除 Dalvik / Cache".into())
        }
        "恢复出厂设置" | "Data" | "Data（保留内置存储）" => {
            if !Path::new("/data").is_dir() {
                anyhow::bail!("/data 未挂载");
            }
            if let Ok(entries) = std::fs::read_dir("/data") {
                for e in entries.flatten() {
                    let name = e.file_name();
                    if name == "media" {
                        continue; // Preserve /data/media internal storage (TWRP standard)
                    }
                    let p = e.path();
                    if p.is_dir() {
                        let _ = std::fs::remove_dir_all(&p);
                    } else {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
            let _ = Command::new("sync").status();
            Ok("已完成 Data 清除（已保留内置存储）".into())
        }
        "Metadata" => {
            if Path::new("/metadata").is_dir() {
                for sub in ["vold", "fbe", "apex", "gsi", "ota"] {
                    let p = Path::new("/metadata").join(sub);
                    if p.is_dir() {
                        let _ = std::fs::remove_dir_all(&p);
                    }
                }
                let _ = Command::new("sync").status();
                Ok("已清除 Metadata 分区数据".into())
            } else {
                anyhow::bail!("/metadata 未挂载或不存在")
            }
        }
        "内置存储 /sdcard" | "Internal Storage" => {
            let target_dir = if Path::new("/data/media/0").is_dir() {
                Path::new("/data/media/0")
            } else if Path::new("/sdcard").is_dir() {
                Path::new("/sdcard")
            } else {
                anyhow::bail!("内置存储未挂载");
            };
            if let Ok(entries) = std::fs::read_dir(target_dir) {
                for e in entries.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        let _ = std::fs::remove_dir_all(&p);
                    } else {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
            let _ = Command::new("sync").status();
            Ok("已清空内置存储 /sdcard".into())
        }
        "格式化 Data" => {
            log_line("Format Data requested: unmounting /sdcard and /data...");
            let _ = Command::new("umount").args(["-lf", "/sdcard"]).status();
            let _ = Command::new("umount").args(["-lf", "/data/media/0"]).status();
            let _ = Command::new("umount").args(["-lf", "/data"]).status();
            let _ = Command::new("sync").status();

            let dev = [
                "/dev/block/by-name/userdata",
                "/dev/block/bootdevice/by-name/userdata",
                "/dev/block/platform/soc/1d84000.ufshc/by-name/userdata",
            ]
            .into_iter()
            .find(|p| Path::new(p).exists())
            .ok_or_else(|| anyhow::anyhow!("未找到 userdata 分区设备节点"))?;

            let formatted = if Path::new("/system/bin/make_f2fs").exists() {
                // Match AOSP fs_mgr_format.cpp: `-g android` alone does NOT enable
                // extra_attr/project_quota/quota in f2fs-tools, which causes vold's
                // FS_IOC_FSSETXATTR on /data/media/0/Android/data/* to fail with EOPNOTSUPP.
                let mut ok = false;
                for args in f2fs_format_arg_variants(dev) {
                    let st = Command::new("/system/bin/make_f2fs").args(&args).status();
                    if st.map(|s| s.success()).unwrap_or(false) {
                        log_line(&format!("Format Data: make_f2fs {}", args.join(" ")));
                        ok = true;
                        break;
                    }
                }
                ok
            } else if Path::new("/system/bin/mke2fs").exists() {
                let mut ok = false;
                for args in ext4_format_arg_variants(dev) {
                    let st = Command::new("/system/bin/mke2fs").args(&args).status();
                    if st.map(|s| s.success()).unwrap_or(false) {
                        log_line(&format!("Format Data: mke2fs {}", args.join(" ")));
                        ok = true;
                        break;
                    }
                }
                ok
            } else {
                false
            };

            if !formatted {
                anyhow::bail!("格式化 {dev} 失败，请检查分区是否仍被占用");
            }

            // Clear /metadata FBE encryption keys if mounted/present (TWRP / OrangeFox standard)
            if Path::new("/metadata").is_dir() {
                for sub in ["vold", "fbe", "apex", "gsi"] {
                    let p = Path::new("/metadata").join(sub);
                    if p.is_dir() {
                        let _ = std::fs::remove_dir_all(&p);
                    }
                }
            }

            // Remount clean /data and bind-mount /sdcard
            let _ = std::fs::create_dir_all("/data");
            let _ = Command::new("mount").args(["-t", "f2fs", dev, "/data"]).status();
            let _ = std::fs::create_dir_all("/data/media/0");
            let _ = std::fs::create_dir_all("/sdcard");
            let _ = Command::new("mount").args(["--bind", "/data/media/0", "/sdcard"]).status();
            let _ = Command::new("sync").status();
            log_line(&format!("Format Data succeeded on {dev}"));
            Ok("已完成 Data 分区格式化".into())
        }
        _ => anyhow::bail!("未知清除目标: {target}"),
    }
}

fn list_dir_impl(dir: &Path) -> Result<Vec<FileEntry>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        let modified_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        out.push(FileEntry {
            name: entry.file_name().to_string_lossy().to_string(),
            path: entry.path(),
            is_dir: meta.is_dir(),
            size_bytes: meta.len(),
            modified_secs,
        });
    }
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

fn copy_path_impl(src: &Path, dst_dir: &Path, move_file: bool) -> Result<String> {
    let fname = src
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("无效的源路径"))?;
    let dst = dst_dir.join(fname);
    if src.is_dir() && dst_dir.canonicalize()?.starts_with(src.canonicalize()?) {
        anyhow::bail!("不能将目录复制或移动到自身内部");
    }
    if dst.symlink_metadata().is_ok() {
        anyhow::bail!("目标已存在，请先重命名");
    }
    if src == dst {
        anyhow::bail!("源路径与目标路径相同");
    }
    if move_file {
        if std::fs::rename(src, &dst).is_ok() {
            return Ok(format!("已移动至 {}", dst.display()));
        }
    }
    if src.is_dir() {
        let st = Command::new("cp").args(["-a", &src.to_string_lossy(), &dst.to_string_lossy()]).status()?;
        if !st.success() {
            anyhow::bail!("复制目录失败 ({st})");
        }
        if move_file {
            std::fs::remove_dir_all(src)?;
        }
    } else {
        std::fs::copy(src, &dst)?;
        if move_file {
            std::fs::remove_file(src)?;
        }
    }
    let verb = if move_file { "移动" } else { "复制" };
    Ok(format!("已{verb}: {}", fname.to_string_lossy()))
}

fn fsck_partition_impl(mount_point: &str) -> Result<String> {
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    if AndroidBackend::is_mp_mounted(&mounts, mount_point) {
        anyhow::bail!("{mount_point} 当前已挂载，请先在「分区挂载」关闭挂载开关再执行检查修复");
    }
    let (dev, tools): (&str, &[(&str, &[&str])]) = match mount_point {
        "/data" => (
            "/dev/block/by-name/userdata",
            &[
                ("/system/bin/fsck.f2fs", &["-f"]),
                ("/system/bin/e2fsck", &["-p", "-f"]),
            ],
        ),
        "/cache" => (
            "/dev/block/by-name/cache",
            &[
                ("/system/bin/e2fsck", &["-p", "-f"]),
                ("/system/bin/fsck.f2fs", &["-f"]),
            ],
        ),
        "/metadata" => (
            "/dev/block/by-name/metadata",
            &[
                ("/system/bin/e2fsck", &["-p", "-f"]),
                ("/system/bin/fsck.f2fs", &["-f"]),
            ],
        ),
        _ => anyhow::bail!("不支持检查分区 {mount_point}"),
    };
    if !Path::new(dev).exists() {
        anyhow::bail!("块设备不存在: {dev}");
    }
    for &(bin, args) in tools {
        if !Path::new(bin).exists() {
            continue;
        }
        let out = Command::new(bin).args(args).arg(dev).output()?;
        let code = out.status.code().unwrap_or(-1);
        log_line(&format!("fsck {mount_point} ({bin}): exit={code}"));
        if code == 0 || code == 1 {
            return Ok(format!("{mount_point} 文件系统检查完成（{bin} exit={code}）"));
        }
    }
    anyhow::bail!("未找到可用的 fsck 工具或检查返回错误")
}

fn export_current_recovery_impl() -> Result<String> {
    let (part, dev) = if let Some(d) = ab::resolve_partition_block("recovery") {
        ("recovery", d)
    } else if let Some(d) = ab::resolve_partition_block("vendor_boot") {
        ("vendor_boot", d)
    } else {
        anyhow::bail!("未找到 recovery 或 vendor_boot 分区节点");
    };
    let out_dir = if Path::new("/data/media/0").is_dir() {
        Path::new("/data/media/0/Meridian")
    } else {
        Path::new("/tmp")
    };
    std::fs::create_dir_all(out_dir)?;
    let out_path = out_dir.join(format!("{part}_current.img"));
    std::fs::copy(&dev, &out_path)?;
    let mb = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0) / (1024 * 1024);
    log_line(&format!("exported {part} ({mb} MB) -> {}", out_path.display()));
    Ok(format!("已导出 {part}_current.img ({mb} MB)"))
}

fn extract_zip_impl(path: &Path, on_line: &mut dyn FnMut(&str)) -> Result<String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("/sdcard"));
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("extracted");
    let dest = parent.join(stem);
    anyhow::ensure!(stem != "." && stem != "..", "压缩包名称无效");
    std::fs::create_dir_all(&dest)?;
    anyhow::ensure!(dest.symlink_metadata()?.is_dir(), "解压目标不能是符号链接");
    let Some(bin) = ota::tool("unzip") else {
        on_line("[Meridian] 未找到 unzip，使用内置 ZIP 解压器");
        archive::extract(path, &dest)?;
        return Ok(format!("已使用内置 ZIP 解压至 {stem}/"));
    };
    let out = Command::new(bin)
        .args(["-o", &path.to_string_lossy(), "-d", &dest.to_string_lossy()])
        .output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("解压失败 ({}): {}", out.status, err.trim());
    }
    log_line(&format!("extracted zip {} -> {}", path.display(), dest.display()));
    Ok(format!("已解压至 {stem}/"))
}

enum TermEvent {
    Line(String),
    Done(i32),
}

/// Spawn `/system/bin/sh -c` in its own process group, streaming merged stdout/stderr line by line.
fn spawn_shell_worker(cwd: &Path, cmd: &str) -> Result<(mpsc::Receiver<TermEvent>, i32)> {
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let mut command = Command::new("/system/bin/sh");
    command
        .args(["-c", &format!("exec 2>&1; {cmd}")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    if cwd.is_dir() {
        command.current_dir(cwd);
    }
    let mut child = command.spawn()?;
    let pid = child.id() as i32;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("无法获取 shell 输出管道"))?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::with_capacity(256);
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf)
                        .trim_end_matches(['\n', '\r'])
                        .to_string();
                    if tx.send(TermEvent::Line(line)).is_err() {
                        break;
                    }
                }
            }
        }
        let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
        let _ = tx.send(TermEvent::Done(code));
    });
    Ok((rx, pid))
}

fn run_bg_job(job: BgJob, on_line: &mut dyn FnMut(&str)) -> std::result::Result<String, String> {
    match job {
        BgJob::DeleteBackup(dir) => delete_backup_impl(&dir).map_err(|e| e.to_string()),
        BgJob::Delete(items) => files::delete(items).map_err(|e| e.to_string()),
        BgJob::Rename(path, name) => files::rename(&path, &name).map_err(|e| e.to_string()),
        BgJob::Wipe(targets) => {
            let total = targets.len().max(1);
            let mut done = Vec::new();
            for (i, t) in targets.iter().enumerate() {
                on_line(&format!("[进度] {}% · 正在清除 {t}…", i * 100 / total));
                let msg = wipe_target_impl(t).map_err(|e| format!("清除 {t} 失败: {e}"))?;
                on_line(&msg);
                done.push(t.clone());
            }
            on_line("[进度] 100%");
            Ok(format!("已完成: {}", done.join("、")))
        }
        BgJob::Fsck(mp) => {
            on_line(&format!("[Meridian] 正在检查 {mp} 文件系统…"));
            let msg = fsck_partition_impl(&mp).map_err(|e| e.to_string())?;
            on_line(&msg);
            Ok(msg)
        }
        BgJob::Hash(p) => {
            use std::io::Read;
            let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
            let total = std::fs::metadata(&p).map_err(|e| e.to_string())?.len().max(1);
            let mut f = std::fs::File::open(&p).map_err(|e| e.to_string())?;
            let mut md5 = meridian_core::hash::Md5::new();
            let mut sha = meridian_core::hash::Sha256::new();
            let mut buf = vec![0u8; 1 << 20];
            let (mut done, mut last) = (0u64, 0u64);
            on_line(&format!(
                "[Meridian] 正在计算 {name} 的 MD5 / SHA-256 ({:.1} MB)",
                total as f64 / 1_048_576.0
            ));
            loop {
                let n = f.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                md5.update(&buf[..n]);
                sha.update(&buf[..n]);
                done += n as u64;
                let pct = (done * 100 / total).min(100);
                if pct >= last + 5 {
                    last = pct;
                    on_line(&format!("[进度] {pct}%"));
                }
            }
            on_line(&format!("MD5: {}", md5.finalize_hex()));
            on_line(&format!("SHA-256: {}", sha.finalize_hex()));
            Ok("校验和计算完成（结果见日志）".into())
        }
        BgJob::ExtractZip(p) => {
            on_line(&format!("[Meridian] 正在解压 {}…", p.display()));
            let msg = extract_zip_impl(&p, on_line).map_err(|e| e.to_string())?;
            on_line(&msg);
            Ok(msg)
        }
        BgJob::Paste { items, dst, is_move } => {
            let total = items.len().max(1);
            let verb = if is_move { "移动" } else { "复制" };
            let (mut ok, mut errs) = (0usize, 0usize);
            for (i, src) in items.iter().enumerate() {
                let name = src.file_name().unwrap_or_default().to_string_lossy().to_string();
                on_line(&format!("[进度] {}% · 正在{verb} {name}…", i * 100 / total));
                match copy_path_impl(src, &dst, is_move) {
                    Ok(m) => {
                        ok += 1;
                        on_line(&m);
                    }
                    Err(e) => {
                        errs += 1;
                        on_line(&format!("[错误] {name}: {e}"));
                    }
                }
            }
            on_line("[进度] 100%");
            if ok == 0 && errs > 0 {
                Err(format!("{verb}失败（{errs} 项出错）"))
            } else {
                Ok(format!("已{verb} {ok}/{} 项", items.len()))
            }
        }
        BgJob::ExportRecovery => {
            on_line("[Meridian] 正在导出当前 Recovery 镜像…");
            let msg = export_current_recovery_impl().map_err(|e| e.to_string())?;
            on_line(&msg);
            Ok(msg)
        }
        BgJob::SwitchSlot(slot) => {
            on_line(&format!("[Meridian] 正在检查快照状态，目标槽位 {slot}"));
            let msg = ab::set_active_slot(&slot).map_err(|e| format!("槽位切换失败: {e:#}"))?;
            log_line(&format!("A/B slot switch: {msg}"));
            Ok(msg)
        }
        BgJob::SyncRecoverySlot => {
            ab::sync_recovery_to_inactive_slot(on_line).map_err(|e| e.to_string())
        }
    }
}

enum FlashWorkerEvent {
    Installing,
    Line(String),
    Progress(f32),
    Done(std::result::Result<String, String>),
}

fn parse_progress_from_line(line: &str) -> Option<f32> {
    if let Some(rest) = line.strip_prefix("[进度]") {
        let tok = rest.trim().split(|c: char| !c.is_ascii_digit() && c != '.').next()?;
        if let Ok(v) = tok.parse::<f32>() {
            return Some((v / 100.0).clamp(0.0, 1.0));
        }
    }
    None
}

fn run() -> Result<()> {
    log_line("Meridian Recovery v0.6.6 starting (AGPL-3.0)");
    configure_cpu_power_management();
    unlock_samsung_usb_host();
    let boot_fastboot = read_and_clear_bcb_boot_fastboot();
    sync_qualcomm_rtc_clock();
    if !boot_fastboot {
        auto_mount_cache();
        auto_mount_data();
    } else {
        log_line("boot-fastboot detected: deferring /data mount & entering fastbootd directly");
    }

    let mut display = Display::open()?;
    log_line(&format!(
        "display opened: mode={} {}x{}@{}Hz",
        display.backend_name(),
        display.width(),
        display.height(),
        display.refresh_hz()
    ));

    let fonts = FontPack::load_system_or_path(None)?;
    log_line("font pack loaded");

    // Map & mount read-only vendor_dlkm/vendor/odm from `super` via pure-Rust device-mapper,
    // load touchscreen modules if missing, and re-bind cs40l26 haptics with /vendor/firmware.
    // Once kernel modules & haptics firmware are loaded into RAM, fastbootd can safely
    // unmount & DM_DEV_REMOVE all super holders while keeping full touch + haptics working!
    lp_dm::bootstrap_dynamic_hardware();

    let haptics = Haptics::open();
    log_line(&format!("haptics opened: {}", haptics.device_name()));
    if !boot_fastboot {
        wifi::start_background_worker();
        fbe::start_background_probe();
    }
    let mut backend = AndroidBackend::new(haptics);
    let mut initial_toast: Option<String> = None;
    if boot_fastboot {
        match backend.start_fastbootd() {
            Ok(msg) => {
                initial_toast = Some(msg);
            }
            Err(e) => {
                log_line(&format!("boot-fastboot auto-start failed: {e}"));
                initial_toast = Some(format!("Fastbootd 启动异常: {e}"));
            }
        }
    } else {
        let mod_cnt = backend.list_modules().len();
        let part_cnt = backend.backup_partitions_info().len();
        let sd_cnt = backend.list_dir(Path::new("/sdcard")).map(|v| v.len()).unwrap_or(0);
        log_line(&format!(
            "stage3.4 probe: modules={mod_cnt}, backup_parts={part_cnt}, sdcard_entries={sd_cnt}"
        ));
    }
    let mut input = TouchInput::open_all(display.width(), display.height());
    log_line(&format!("input devices: {}", input.summary()));

    let mut pixmap = Pixmap::new(display.width(), display.height()).ok_or_else(|| {
        anyhow::anyhow!("Invalid display size {}x{}", display.width(), display.height())
    })?;

    let mut app = App {
        page: if boot_fastboot { Page::Fastbootd } else { Page::Splash },
        skin: detect_default_skin(),
        toast: initial_toast,
        ..App::default()
    };
    if !boot_fastboot {
        load_persisted_settings(&mut app, &mut backend);
    // Real device: run shell commands and heavy file/partition jobs off the UI thread
    app.async_shell = true;
    app.async_jobs = true;
    }
    let mut als = als::AlsController::probe(app.brightness_pct, app.auto_brightness_bias);
    log_line(&format!(
        "als probed: sensor={} available={} auto={}",
        als.sensor_name(),
        als.is_available(),
        app.auto_brightness
    ));
    app.render(&mut pixmap, &fonts, &backend);
    display.present(&pixmap);

    let splash_start = Instant::now();
    let mut last_tick = Instant::now();
    let mut last_activity = Instant::now();
    let mut boost = InteractiveBoost::new();
    let mut was_asleep = false;
    let mut last_power_toggle = Instant::now() - Duration::from_secs(5);
    let mut qp_prewarmed = false;
    let mut perf_logs = 0u8;
    let mut logged_flip = false;
    let mut flash_rx: Option<mpsc::Receiver<FlashWorkerEvent>> = None;
    let mut flash_cancel = Arc::new(AtomicBool::new(false));
    let mut fsck_job_mp: Option<String> = None;
    let mut term_rx: Option<mpsc::Receiver<TermEvent>> = None;
    let mut inspect_rx: Option<mpsc::Receiver<Result<files::Inspection>>> = None;
    let mut backup_rx = None;
    let mut web_rx = None;
    let mut backup_refresh = None::<Instant>;
    let mut dir_rx = None;
    let mut requested_dir = std::path::PathBuf::new();
    let mut requested_sort = None;
    let mut refreshed_dir = Instant::now();
    let mut term_pid: Option<i32> = None;
    let mut term_kill_at: Option<Instant> = None;
    let mut fbd_last_poll = Instant::now();
    let mut fbd_last_state: Option<bool> = None;
    let boot_probe_started = Instant::now();
    let mut pending_unattended_ota: Option<Result<ota::UnattendedOtaJob>> = if !boot_fastboot {
        let claimed = ota::claim_unattended_trigger_in(&[
            Path::new("/cache/recovery"),
            Path::new("/data/cache/recovery"),
        ]);
        if claimed.is_some() {
            log_line("claimed unattended OTA trigger at boot");
        }
        claimed
    } else {
        None
    };
    let mut active_unattended_ota: Option<ota::UnattendedOtaJob> = None;
    let mut unattended_decrypt_notified = false;
    loop {
        let now = Instant::now();
        let dt_secs = (now - last_tick).as_secs_f32();
        last_tick = now;
        boost.maybe_relax();

        let mut dirty = false;
        if app.page == Page::Splash && splash_start.elapsed() >= Duration::from_millis(1200) {
            app.page = Page::Home;
            app.sync_fbe_from_backend(&backend);
            dirty = true;
        }
        let mut scroll_accum = 0.0f32;
        let mut last_drag: Option<(f32, f32, f32, f32)> = None;
        let events = input.poll();
        if !events.is_empty() {
            boost.pulse();
            last_activity = Instant::now();
        }
        for ev in events {
            match ev {
                InputAction::Tap(x, y) => {
                    last_drag = None;
                    if app.on_tap(x, y, &mut backend) {
                        dirty = true;
                    }
                }
                InputAction::Drag { start_x, start_y, x, y, dy } => {
                    scroll_accum += dy;
                    last_drag = Some((start_x, start_y, x, y));
                }
                InputAction::Release => {
                    // Flush any final drag BEFORE release so edge-back / QP never stick!
                    if let Some((sx, sy, x, y)) = last_drag.take() {
                        if app.on_drag(sx, sy, x, y, scroll_accum, &mut backend) {
                            dirty = true;
                        }
                        scroll_accum = 0.0;
                    }
                    if app.on_release(&mut backend) {
                        dirty = true;
                    }
                }
                InputAction::Key(key) => match key {
                    HardwareKey::VolumeUp => {
                        if !app.screen_asleep && !app.screen_locked {
                            scroll_accum += 160.0;
                        }
                    }
                    HardwareKey::VolumeDown => {
                        if !app.screen_asleep && !app.screen_locked {
                            scroll_accum -= 160.0;
                        }
                    }
                    HardwareKey::Power => {
                        // Dedicated, instant Power-key blank/wake on every page (250ms debounce)
                        if last_power_toggle.elapsed() >= Duration::from_millis(250) {
                            last_power_toggle = Instant::now();
                            app.screen_asleep = !app.screen_asleep;
                            if !app.screen_asleep {
                                dirty = true;
                            }
                        }
                    }
                    HardwareKey::ScreenshotCombo => {
                        // TWRP / Android standard Power + Volume Down hardware screenshot
                        if !app.screen_asleep {
                            app.screenshot_requested = true;
                            if app.haptic_enabled {
                                backend.vibrate(app.haptic_pct.clamp(30, 80), 26);
                            }
                        }
                    }
                },
            }
        }
        if let Some((sx, sy, x, y)) = last_drag {
            if !app.screen_asleep && app.on_drag(sx, sy, x, y, scroll_accum, &mut backend) {
                dirty = true;
            }
        } else if !app.screen_asleep && scroll_accum.abs() > 0.5 {
            app.on_scroll(scroll_accum);
            dirty = true;
        }
        if app.tick_animation(dt_secs) {
            dirty = true;
        }
        if app.page == Page::Wifi && wifi::take_ui_dirty() {
            dirty = true;
        }
        if fbe::take_ui_dirty() {
            app.poll_fbe_unlock_result(&mut backend);
            if fbe::orchestrator::take_just_unlocked() {
                load_persisted_settings(&mut app, &mut backend);
                app.invalidate_caches();
                if pending_unattended_ota.is_none() && active_unattended_ota.is_none() && !boot_fastboot {
                    if let Some(claimed) = ota::claim_unattended_trigger_in(&[
                        Path::new("/cache/recovery"),
                        Path::new("/data/cache/recovery"),
                    ]) {
                        log_line("claimed unattended OTA trigger after FBE unlock");
                        pending_unattended_ota = Some(claimed);
                    }
                }
            }
            if app.page != Page::Splash {
                app.sync_fbe_from_backend(&backend);
            }
            dirty = true;
        }
        // Unattended OTA boot hook: waits for Splash & FBE unlock (if encrypted), then
        // verifies SHA-256 + built-in ota.x509.pem signature and runs flashing on FlashConsole.
        if app.page != Page::Splash && flash_rx.is_none() && pending_unattended_ota.is_some() {
            let fbe_st = backend.fbe_state();
            let waiting_probe = matches!(fbe_st, meridian_core::fbe::FbeState::Probing)
                && boot_probe_started.elapsed() < Duration::from_secs(8);
            if matches!(fbe_st, meridian_core::fbe::FbeState::LockedNeedsCredential(_)) {
                if !unattended_decrypt_notified {
                    unattended_decrypt_notified = true;
                    app.sync_fbe_from_backend(&backend);
                    app.toast = Some("检测到自动 OTA 更新任务，请先解锁 Data".into());
                    dirty = true;
                }
            } else if !waiting_probe {
                if let Some(trigger_res) = pending_unattended_ota.take() {
                    auto_mount_data();
                    match trigger_res {
                        Err(e) => {
                            app.enter_flash_console(
                                "自动系统更新 (OTA)".into(),
                                vec![format!("[错误] 自动 OTA 触发文件无效: {e:#}")],
                                false,
                            );
                            app.flash_running = false;
                            app.flash_finished_ok = Some(false);
                            app.flash_progress = Some(0.0);
                            app.toast = Some(format!("自动 OTA 失败: {e}"));
                            dirty = true;
                        }
                        Ok(job) => {
                            let initial_msg = format!(
                                "[OTA] 自动更新目标: {}",
                                job.zip_path.display()
                            );
                            app.enter_flash_console(
                                "自动系统更新 (OTA)".into(),
                                vec![initial_msg],
                                false,
                            );
                            active_unattended_ota = Some(job.clone());
                            let (tx, rx) = mpsc::channel();
                            flash_rx = Some(rx);
                            flash_cancel = Arc::new(AtomicBool::new(false));
                            std::thread::spawn(move || {
                                let res: Result<String> = (|| {
                                    let resolved_zip = if job.zip_path.is_file() {
                                        job.zip_path.clone()
                                    } else if let Ok(rel) = job.zip_path.strip_prefix("/sdcard") {
                                        let alt = Path::new("/data/media/0").join(rel);
                                        if alt.is_file() { alt } else { job.zip_path.clone() }
                                    } else {
                                        job.zip_path.clone()
                                    };
                                    if !resolved_zip.is_file() {
                                        anyhow::bail!("找不到 OTA 更新包: {}", resolved_zip.display());
                                    }
                                    let _ = tx.send(FlashWorkerEvent::Line(
                                        "[OTA] 正在校验 SHA-256 与内置 ota.x509.pem 签名...".into(),
                                    ));
                                    let _ = tx.send(FlashWorkerEvent::Progress(0.0));
                                    let mut last_vpct = 0u32;
                                    ota::verify_ota_package(
                                        &resolved_zip,
                                        job.sha256.as_deref(),
                                        ota::BUILTIN_OTA_CERT_PEM,
                                        &mut |pct| {
                                            if pct >= last_vpct + 5 || pct == 100 {
                                                last_vpct = pct;
                                                let _ = tx.send(FlashWorkerEvent::Progress(
                                                    (pct as f32 / 100.0).clamp(0.0, 1.0),
                                                ));
                                            }
                                        },
                                    )?;
                                    let _ = tx.send(FlashWorkerEvent::Line(
                                        "[OTA] 签名与 SHA-256 校验通过，开始刷入...".into(),
                                    ));
                                    let _ = tx.send(FlashWorkerEvent::Progress(0.0));
                                    flash_package_stream_impl(&resolved_zip, &mut |line| {
                                        let _ = tx.send(FlashWorkerEvent::Line(line.to_string()));
                                    })?;
                                    if job.wipe_cache {
                                        let _ = tx.send(FlashWorkerEvent::Line(
                                            "[OTA] 正在清理 Cache / Dalvik...".into(),
                                        ));
                                        let _ = wipe_target_impl("Dalvik / Cache");
                                    }
                                    let _ = std::fs::remove_file(&resolved_zip);
                                    let _ = std::fs::remove_file(format!("{}.sha256", resolved_zip.display()));
                                    let _ = std::fs::remove_file(&job.claimed_trigger);
                                    clear_bcb_misc();
                                    let _ = Command::new("sync").status();
                                    Ok("自动 OTA 更新完成，正在重启进入系统...".into())
                                })();
                                match res {
                                    Ok(msg) => {
                                        let _ = tx.send(FlashWorkerEvent::Done(Ok(msg)));
                                    }
                                    Err(e) => {
                                        let _ = tx.send(FlashWorkerEvent::Done(Err(format!(
                                            "自动 OTA 失败: {e:#}"
                                        ))));
                                    }
                                }
                            });
                            dirty = true;
                        }
                    }
                }
            }
        }
        // Adaptive Auto-Brightness (iOS-style logarithmic + hysteresis + smooth asymmetric easing)
        if app.brightness_user_adjusted {
            app.brightness_user_adjusted = false;
            als.on_manual_adjust(app.brightness_pct);
            app.auto_brightness_bias = als.bias();
        }
        als.set_active(
            app.auto_brightness && !app.screen_asleep && app.page != Page::Splash,
            app.brightness_pct,
        );
        if !app.screen_asleep && app.page != Page::Splash {
            let (maybe_pct, first_lux) = als.tick(dt_secs);
            if let Some(lux) = first_lux {
                log_line(&format!("als live reading: lux={lux:.1}, bias={:+.1}", als.bias()));
            }
            if let Some(pct) = maybe_pct {
                app.brightness_pct = pct;
                backend.set_brightness(pct);
                if app.quick_panel_open {
                    dirty = true;
                }
            }
        }
        // Auto-sleep after configured idle timeout (disabled during Splash, active flashing, or when set to 0)
        if !app.screen_asleep
            && app.page != Page::Splash
            && !app.flash_running
            && app.screen_timeout_secs > 0
            && last_activity.elapsed() >= Duration::from_secs(app.screen_timeout_secs)
        {
            app.screen_asleep = true;
            log_line(&format!("auto-sleep triggered after {}s idle", app.screen_timeout_secs));
        }
        // Handle KMS plane detach on screen blank and clean pipeline restore on wake
        if app.screen_asleep && !was_asleep {
            was_asleep = true;
            if app.page == Page::Decrypt {
                app.decrypt.clear_secret();
                app.kb.reset();
            }
            set_backlight_percent(0);
            let blanked = display.set_blank(true);
            log_line(&format!("display blanked (kms_detach={blanked})"));
        } else if !app.screen_asleep && was_asleep {
            was_asleep = false;
            last_activity = Instant::now();
            boost.pulse();
            display.set_blank(false);
            if app.lockscreen_enabled {
                app.enter_lockscreen(&pixmap);
            }
            app.render(&mut pixmap, &fonts, &backend);
            // Frame 1: modeset commit (CRTC ACTIVE=1, dsi_display_enable)
            display.present(&pixmap);
            // Frame 2: active-pipeline flip to the alternating buffer so Qualcomm SDE /
            // Samsung Command-Mode DSI deterministically fires `ss_event_frame_update_post : DISPLAY_ON`
            // (0x29) on every single wake instead of staying at display_on=0 (~50% black screen).
            display.present(&pixmap);
            let target_bl = app.brightness_pct.max(15);
            backend.set_brightness(target_bl);
            // Re-assert backlight after 25ms in case panel post-enable resets it
            std::thread::sleep(Duration::from_millis(25));
            backend.set_brightness(target_bl);
            if app.haptic_enabled {
                backend.vibrate(app.haptic_pct.min(70), 22);
            }
            log_line(&format!(
                "display woken (kms pipeline restored + 2-frame DISPLAY_ON, locked={})",
                app.screen_locked
            ));
            dirty = false;
        }
        if dirty && !app.screen_asleep {
            let t0 = Instant::now();
            app.render(&mut pixmap, &fonts, &backend);
            let t1 = Instant::now();
            display.present(&pixmap);
            let t2 = Instant::now();
            if !logged_flip {
                logged_flip = true;
                log_line(&format!("active flip path: {}", display.backend_name()));
            }
            if !qp_prewarmed && app.page == Page::Home {
                qp_prewarmed = true;
                app.prewarm_quick_panel(&pixmap, &fonts, &backend);
                log_line("quick panel offscreen + backdrop cache pre-warmed");
            }
            if perf_logs < 30 && app.page != Page::Splash {
                perf_logs += 1;
                let (blit_ms, sync_ms, flip_ms) = display.perf_breakdown();
                log_line(&format!(
                    "frame perf: render={:.1}ms blit={:.1}ms sync={:.1}ms flip={:.1}ms total={:.1}ms qp={:.2}",
                    (t1 - t0).as_secs_f32() * 1000.0,
                    blit_ms,
                    sync_ms,
                    flip_ms,
                    (t2 - t0).as_secs_f32() * 1000.0,
                    app.qp_anim
                ));
            }
        }
        // Live Fastbootd service status: poll every 500ms while on the Fastbootd page,
        // redraw only when `init.svc.fastbootd` actually changes.
        if app.page == Page::Fastbootd && !app.screen_asleep {
            if fbd_last_poll.elapsed() >= Duration::from_millis(500) {
                fbd_last_poll = Instant::now();
                let running = backend.fastbootd_running();
                if fbd_last_state != Some(running) {
                    fbd_last_state = Some(running);
                    dirty = true;
                }
            }
        } else {
            fbd_last_state = None;
        }

        // Non-blocking terminal worker (logcat / top / ping never freeze the UI)
        if let Some((cwd, cmd)) = app.pending_term_cmd.take() {
            match spawn_shell_worker(&cwd, &cmd) {
                Ok((rx, pid)) => {
                    term_rx = Some(rx);
                    term_pid = Some(pid);
                    term_kill_at = None;
                }
                Err(e) => {
                    app.push_term_line(format!("ERR: {e}"));
                    app.term_running = false;
                }
            }
            dirty = true;
        }
        if app.term_interrupt_requested {
            app.term_interrupt_requested = false;
            if let Some(pid) = term_pid {
                unsafe {
                    libc::kill(-pid, libc::SIGINT);
                }
                term_kill_at = Some(Instant::now() + Duration::from_millis(800));
            }
        }
        if let (Some(pid), Some(at)) = (term_pid, term_kill_at) {
            if Instant::now() >= at {
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
                term_kill_at = None;
            }
        }
        if let Some(rx) = &term_rx {
            let mut finished = false;
            let mut got = 0usize;
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    TermEvent::Line(l) => app.push_term_line(l),
                    TermEvent::Done(code) => {
                        if code != 0 {
                            app.push_term_line(format!("[退出码 {code}]"));
                        }
                        finished = true;
                        break;
                    }
                }
                got += 1;
                if got >= 2000 {
                    break;
                }
            }
            if got > 0 || finished {
                dirty = true;
                last_activity = Instant::now();
            }
            if finished {
                term_rx = None;
                term_pid = None;
                term_kill_at = None;
                app.term_running = false;
            }
        }

        // Network setup and draining active transfers stay off the render thread.
        if app.pending_web_toggle && web_rx.is_none() {
            let (tx, rx) = mpsc::channel();
            web_rx = Some(rx);
            std::thread::spawn(move || {
                let _ = tx.send(web_server::toggle().map_err(|e| e.to_string()));
            });
        }
        if let Some(rx) = &web_rx {
            let message = match rx.try_recv() {
                Ok(Ok(st)) if st.running => Some(format!("无线传输已开启，浏览器访问 {}", st.url)),
                Ok(Ok(_)) => Some("无线文件服务已关闭".into()),
                Ok(Err(e)) => Some(e),
                Err(mpsc::TryRecvError::Disconnected) => Some("无线文件服务异常退出".into()),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(msg) = message {
                app.pending_web_toggle = false;
                web_rx = None;
                app.invalidate_caches();
                app.toast = Some(msg);
                dirty = true;
            }
        }

        // Forward user cancel request to background Sideload worker
        if app.flash_cancel_requested {
            app.flash_cancel_requested = false;
            flash_cancel.store(true, Ordering::Relaxed);
        }

        if app.page == Page::Backup {
            if backup_rx.is_none() && backup_refresh.is_none_or(|t| t.elapsed() > Duration::from_millis(2500)) {
                let (tx, rx) = mpsc::channel();
                backup_rx = Some(rx);
                std::thread::spawn(move || {
                    let _ = tx.send((backup_partitions_info_impl(), list_backups_impl()));
                });
            }
            if let Some((parts, snapshots)) = backup_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                backup_rx = None;
                backup_refresh = Some(Instant::now());
                app.cache_backups(parts, snapshots);
                dirty = true;
            }
        } else {
            backup_refresh = None;
            backup_rx = None;
        }
        if let Some((path, properties)) = app.pending_inspect.take() {
            let (tx, rx) = mpsc::channel();
            inspect_rx = Some(rx);
            let tz = app.tz_hours;
            std::thread::spawn(move || {
                let _ = tx.send(files::inspect(&path, properties, tz));
            });
        }
        if let Some(result) = inspect_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            inspect_rx = None;
            app.viewer_wrap = None;
            match result {
                Ok(files::Inspection::Preview(hex, lines)) if app.page == Page::TextViewer => {
                    app.hex_view = hex;
                    app.text_viewer_lines = lines;
                }
                Ok(files::Inspection::Properties(dlg)) if app.page == Page::Files && app.info_dialog.is_some() => {
                    app.info_dialog = Some(dlg);
                }
                Err(e) if app.page == Page::TextViewer => app.text_viewer_lines = vec![format!("无法读取: {e}")],
                Err(e) if app.page == Page::Files => {
                    app.info_dialog = None;
                    app.toast = Some(format!("读取属性失败: {e}"));
                }
                _ => {}
            }
            dirty = true;
        }
        if matches!(app.page, Page::Files | Page::Install) {
            let sort = (app.file_sort, app.file_sort_desc);
            if requested_dir != app.current_dir || requested_sort != Some(sort) || (dir_rx.is_none() && refreshed_dir.elapsed() > Duration::from_millis(2500)) {
                let dir = app.current_dir.clone();
                requested_dir = dir.clone();
                requested_sort = Some(sort);
                let (tx, rx) = mpsc::channel();
                dir_rx = Some(rx);
                std::thread::spawn(move || {
                    let _ = tx.send(list_dir_impl(&dir).map(|v| App::sort_entries(v, sort.0, sort.1)));
                });
            }
            if let Some(result) = dir_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
                dir_rx = None;
                refreshed_dir = Instant::now();
                if let Err(e) = &result {
                    app.toast = Some(format!("读取目录失败: {e}"));
                }
                app.cache_directory(requested_dir.clone(), result.unwrap_or_default());
                dirty = true;
            }
        } else {
            requested_dir.clear();
            dir_rx = None;
        }

        // Drain non-blocking background flash / sideload worker events
        if let Some(rx) = &flash_rx {
            let mut finished = false;
            while let Ok(ev) = rx.try_recv() {
                dirty = true;
                last_activity = Instant::now();
                match ev {
                    FlashWorkerEvent::Installing => app.flash_is_sideload = false,
                    FlashWorkerEvent::Line(line) => {
                        if let Some(p) = parse_progress_from_line(&line) {
                            app.flash_progress = Some(p);
                        }
                        app.flash_logs.push(line.clone());
                        if app.flash_logs.len() > 1000 {
                            app.flash_logs.remove(0);
                        }
                        app.logs.push(line);
                        if app.logs.len() > 200 {
                            app.logs.remove(0);
                        }
                    }
                    FlashWorkerEvent::Progress(p) => {
                        app.flash_progress = Some(p.clamp(0.0, 1.0));
                    }
                    FlashWorkerEvent::Done(res) => {
                        app.flash_running = false;
                        app.flash_is_sideload = false;
                        app.invalidate_caches();
                        if let Some(mp) = fsck_job_mp.take() {
                            let line = match &res {
                                Ok(m) => format!("[OK] {m}"),
                                Err(e) => format!("[ERR] {mp}: {e}"),
                            };
                            app.fsck_results.push(line);
                            if app.fsck_results.len() > 20 {
                                app.fsck_results.remove(0);
                            }
                        }
                        finished = true;
                        let was_unattended = active_unattended_ota.take().is_some();
                        match res {
                            Ok(msg) => {
                                app.flash_finished_ok = Some(true);
                                app.flash_progress = Some(1.0);
                                app.toast = Some(msg);
                                if was_unattended {
                                    app.flash_logs.push("[OTA] 更新成功，即将自动重启进入系统...".into());
                                    app.render(&mut pixmap, &fonts, &backend);
                                    display.present(&pixmap);
                                    std::thread::sleep(Duration::from_millis(600));
                                    let _ = backend.reboot(RebootTarget::System);
                                }
                            }
                            Err(e) => {
                                app.flash_finished_ok = Some(false);
                                app.flash_logs.push(format!("[错误] {e}"));
                                app.toast = Some(e);
                            }
                        }
                    }
                }
            }
            if finished {
                flash_rx = None;
            }
        }

        // Update elapsed timer on active FlashConsole
        if app.flash_running {
            if let Some(t0) = app.flash_started_at {
                let secs = t0.elapsed().as_secs();
                if secs != app.flash_elapsed_secs {
                    app.flash_elapsed_secs = secs;
                    dirty = true;
                }
            }
        }

        // Spawn non-blocking background workers for Flash / Queue / IMG / Sideload
        if flash_rx.is_none() {
            if let Some(flash_path) = app.pending_flash.take() {
                let (tx, rx) = mpsc::channel();
                flash_rx = Some(rx);
                flash_cancel = Arc::new(AtomicBool::new(false));
                app.flash_running = true;
                app.flash_is_sideload = false;
                app.flash_finished_ok = None;
                app.flash_progress = Some(0.0);
                app.flash_started_at = Some(Instant::now());
                app.flash_elapsed_secs = 0;
                std::thread::spawn(move || {
                    let fname = flash_path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    let res = flash_package_stream_impl(&flash_path, &mut |line| {
                        let _ = tx.send(FlashWorkerEvent::Line(line.to_string()));
                    });
                    match res {
                        Ok(_) => {
                            let _ = tx.send(FlashWorkerEvent::Done(Ok(format!("刷入完成: {fname}"))));
                        }
                        Err(e) => {
                            let _ = tx.send(FlashWorkerEvent::Done(Err(format!("刷入失败: {e}"))));
                        }
                    }
                });
                dirty = true;
            } else if !app.pending_flash_queue.is_empty() {
                let queue = std::mem::take(&mut app.pending_flash_queue);
                let (tx, rx) = mpsc::channel();
                flash_rx = Some(rx);
                flash_cancel = Arc::new(AtomicBool::new(false));
                app.flash_running = true;
                app.flash_is_sideload = false;
                app.flash_finished_ok = None;
                app.flash_progress = Some(0.0);
                app.flash_started_at = Some(Instant::now());
                app.flash_elapsed_secs = 0;
                std::thread::spawn(move || {
                    let total = queue.len();
                    let mut ok_cnt = 0usize;
                    let mut err_out: Option<String> = None;
                    for (idx, qpath) in queue.iter().enumerate() {
                        let qname = qpath
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_string();
                        let _ = tx.send(FlashWorkerEvent::Line(format!(
                            "[队列 {}/{}] 开始刷入 {qname}",
                            idx + 1,
                            total
                        )));
                        let _ = tx.send(FlashWorkerEvent::Progress(idx as f32 / total as f32));
                        let res = flash_package_stream_impl(qpath, &mut |line| {
                            let _ = tx.send(FlashWorkerEvent::Line(line.to_string()));
                        });
                        match res {
                            Ok(_) => {
                                ok_cnt += 1;
                                let _ = tx.send(FlashWorkerEvent::Progress(
                                    ok_cnt as f32 / total as f32,
                                ));
                            }
                            Err(e) => {
                                err_out = Some(format!("队列在第 {} 个包中止: {e}", idx + 1));
                                break;
                            }
                        }
                    }
                    if let Some(e) = err_out {
                        let _ = tx.send(FlashWorkerEvent::Done(Err(e)));
                    } else {
                        let _ = tx.send(FlashWorkerEvent::Done(Ok(format!(
                            "队列连刷完成 ({ok_cnt}/{total})"
                        ))));
                    }
                });
                dirty = true;
            } else if let Some((img_path, part, slot_mode)) = app.pending_flash_img.take() {
                let (tx, rx) = mpsc::channel();
                flash_rx = Some(rx);
                flash_cancel = Arc::new(AtomicBool::new(false));
                app.flash_running = true;
                app.flash_is_sideload = false;
                app.flash_finished_ok = None;
                app.flash_progress = Some(0.0);
                app.flash_started_at = Some(Instant::now());
                app.flash_elapsed_secs = 0;
                std::thread::spawn(move || {
                    let res = flash_image_to_partition_slot_impl(
                        &img_path,
                        &part,
                        &slot_mode,
                        &mut |line| {
                            let _ = tx.send(FlashWorkerEvent::Line(line.to_string()));
                        },
                    );
                    match res {
                        Ok(_) => {
                            let _ = tx.send(FlashWorkerEvent::Done(Ok(format!(
                                "镜像已成功刷入 {part}"
                            ))));
                        }
                        Err(e) => {
                            let _ = tx.send(FlashWorkerEvent::Done(Err(format!(
                                "刷入 {part} 失败: {e}"
                            ))));
                        }
                    }
                });
                dirty = true;
            } else if app.pending_sideload {
                app.pending_sideload = false;
                let (tx, rx) = mpsc::channel();
                flash_rx = Some(rx);
                flash_cancel = Arc::new(AtomicBool::new(false));
                let cancel_flag = flash_cancel.clone();
                app.flash_running = true;
                app.flash_is_sideload = true;
                app.flash_finished_ok = None;
                app.flash_progress = None; // indeterminate until flashing starts
                app.flash_started_at = Some(Instant::now());
                app.flash_elapsed_secs = 0;
                std::thread::spawn(move || {
                    let mut installing = false;
                    let res = start_adb_sideload_cancelable_impl(&cancel_flag, || {
                        installing = true;
                        let _ = tx.send(FlashWorkerEvent::Installing);
                    }, &mut |line| {
                        let _ = tx.send(FlashWorkerEvent::Line(line.to_string()));
                    });
                    match res {
                        Ok(_) => {
                            let msg = if !installing && cancel_flag.load(Ordering::Relaxed) {
                                "ADB Sideload 已取消，ADB 已恢复".into()
                            } else {
                                "ADB Sideload 已结束".into()
                            };
                            let _ = tx.send(FlashWorkerEvent::Done(Ok(msg)));
                        }
                        Err(e) => {
                            let _ = tx.send(FlashWorkerEvent::Done(Err(format!(
                                "Sideload 失败: {e}"
                            ))));
                        }
                    }
                });
                dirty = true;
            } else if let Some((part_names, backup_name)) = app.pending_backup.take() {
                let (tx, rx) = mpsc::channel();
                flash_rx = Some(rx);
                flash_cancel = Arc::new(AtomicBool::new(false));
                let compress = app.backup_compress;
                let to_otg = app.backup_to_otg;
                app.flash_running = true;
                app.flash_is_sideload = false;
                app.flash_finished_ok = None;
                app.flash_progress = Some(0.0);
                app.flash_started_at = Some(Instant::now());
                app.flash_elapsed_secs = 0;
                std::thread::spawn(move || {
                    let parts_info = backup_partitions_info_impl();
                    let res = create_backup_stream_named_impl(
                        &parts_info,
                        &part_names,
                        &backup_name,
                        compress,
                        to_otg,
                        &mut |line| {
                            let _ = tx.send(FlashWorkerEvent::Line(line.to_string()));
                        },
                    );
                    match res {
                        Ok(msg) => {
                            let _ = tx.send(FlashWorkerEvent::Done(Ok(msg)));
                        }
                        Err(e) => {
                            let _ = tx.send(FlashWorkerEvent::Done(Err(format!("备份失败: {e}"))));
                        }
                    }
                });
                dirty = true;
            } else if let Some((snap_dir, selected_parts)) = app.pending_restore.take() {
                let (tx, rx) = mpsc::channel();
                flash_rx = Some(rx);
                flash_cancel = Arc::new(AtomicBool::new(false));
                app.flash_running = true;
                app.flash_is_sideload = false;
                app.flash_finished_ok = None;
                app.flash_progress = Some(0.0);
                app.flash_started_at = Some(Instant::now());
                app.flash_elapsed_secs = 0;
                std::thread::spawn(move || {
                    let parts_info = backup_partitions_info_impl();
                    let res = restore_backup_stream_impl(
                        &parts_info,
                        &snap_dir,
                        &selected_parts,
                        &mut |line| {
                            let _ = tx.send(FlashWorkerEvent::Line(line.to_string()));
                        },
                    );
                    match res {
                        Ok(msg) => {
                            let _ = tx.send(FlashWorkerEvent::Done(Ok(msg)));
                        }
                        Err(e) => {
                            let _ = tx.send(FlashWorkerEvent::Done(Err(format!("恢复失败: {e}"))));
                        }
                    }
                });
                dirty = true;
            } else if let Some(job) = app.pending_job.take() {
                let (tx, rx) = mpsc::channel();
                flash_rx = Some(rx);
                flash_cancel = Arc::new(AtomicBool::new(false));
                if let BgJob::Fsck(mp) = &job {
                    fsck_job_mp = Some(mp.clone());
                }
                let indeterminate = matches!(
                    job,
                    BgJob::Fsck(_) | BgJob::ExtractZip(_) | BgJob::ExportRecovery
                );
                app.flash_running = true;
                app.flash_is_sideload = false;
                app.flash_finished_ok = None;
                app.flash_progress = if indeterminate { None } else { Some(0.0) };
                app.flash_started_at = Some(Instant::now());
                app.flash_elapsed_secs = 0;
                std::thread::spawn(move || {
                    let res = run_bg_job(job, &mut |line| {
                        let _ = tx.send(FlashWorkerEvent::Line(line.to_string()));
                    });
                    let _ = tx.send(FlashWorkerEvent::Done(res));
                });
                dirty = true;
            }
        }
        if app.settings_dirty && !app.qp_dragging {
            app.settings_dirty = false;
            save_persisted_settings(&app);
        }
        if app.screenshot_requested || Path::new("/tmp/meridian_shot").exists() {
            app.screenshot_requested = false;
            let _ = std::fs::remove_file("/tmp/meridian_shot");
            if let Err(e) = pixmap.save_png("/tmp/meridian_screen.png") {
                log_line(&format!("screenshot failed: {e}"));
                app.toast = Some(format!("截屏失败: {e}"));
            } else {
                let offset = chrono::FixedOffset::east_opt(app.tz_hours * 3600)
                    .unwrap_or_else(|| chrono::FixedOffset::east_opt(8 * 3600).unwrap());
                let ts = chrono::Utc::now()
                    .with_timezone(&offset)
                    .format("%Y%m%d_%H%M%S")
                    .to_string();
                let fname = format!("Meridian_{ts}.png");
                let pic_base = if Path::new("/data/media/0").is_dir() {
                    Some(Path::new("/data/media/0/Pictures/Meridian"))
                } else if Path::new("/sdcard").is_dir() {
                    Some(Path::new("/sdcard/Pictures/Meridian"))
                } else {
                    None
                };
                if let Some(dir) = pic_base {
                    let _ = std::fs::create_dir_all(dir);
                    let dst = dir.join(&fname);
                    if std::fs::copy("/tmp/meridian_screen.png", &dst).is_ok() {
                        log_line(&format!("saved screenshot -> {}", dst.display()));
                        app.toast = Some(format!("截图已保存: Pictures/Meridian/{fname}"));
                    } else {
                        app.toast = Some("截图已保存至 /tmp/meridian_screen.png".into());
                    }
                } else {
                    log_line("saved /tmp/meridian_screen.png (/sdcard not mounted)");
                    app.toast = Some("截图已保存至 /tmp/meridian_screen.png".into());
                }
            }
            app.render(&mut pixmap, &fonts, &backend);
            display.present(&pixmap);
        }
        if !dirty && !app.is_animating() {
            boost.maybe_relax();
            // Sleep in kernel poll() until touch/key arrives (0% idle CPU, <0.1ms wakeup;
            // long timeout lets Qualcomm LPM enter C4 / cluster power collapse cleanly)
            let mut wait_ms = if dir_rx.is_some() || inspect_rx.is_some() || backup_rx.is_some() || web_rx.is_some() {
                30
            } else if flash_rx.is_some() || term_rx.is_some() {
                100
            } else if als.is_gliding() {
                33
            } else if app.auto_brightness && als.is_available() && !app.screen_asleep {
                350
            } else {
                1000
            };
            if let Some(rem) = app.toast_remaining_ms() {
                wait_ms = wait_ms.min(rem.max(15));
            }
            if app.page == Page::Fastbootd {
                wait_ms = wait_ms.min(500);
            }
            input.wait_events(wait_ms);
        } else if !dirty && app.page == Page::Splash {
            input.wait_events(40);
        }
    }
}

fn main() {
    if let Err(e) = run() {
        log_line(&format!("FATAL: {e:#}"));
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
}

fn f2fs_format_arg_variants(dev: &str) -> Vec<Vec<&str>> {
    vec![
        vec![
            "-g",
            "android",
            "-f",
            "-O",
            "extra_attr,project_quota,quota,inode_checksum,sb_checksum,compression",
            dev,
        ],
        vec![
            "-g",
            "android",
            "-f",
            "-O",
            "extra_attr,project_quota,quota,inode_checksum,sb_checksum",
            dev,
        ],
        vec![
            "-f",
            "-O",
            "extra_attr,project_quota,quota,inode_checksum,sb_checksum,compression",
            dev,
        ],
        vec!["-f", "-O", "extra_attr,project_quota,quota", dev],
        vec!["-f", dev],
    ]
}

fn ext4_format_arg_variants(dev: &str) -> Vec<Vec<&str>> {
    vec![
        vec!["-t", "ext4", "-O", "project,quota", "-F", dev],
        vec!["-t", "ext4", "-F", dev],
    ]
}

#[cfg(test)]
mod backup_tests {
    use super::*;

    #[test]
    fn format_data_f2fs_enables_project_quota_and_extra_attr() {
        let variants = f2fs_format_arg_variants("/dev/block/by-name/userdata");
        assert!(variants.len() >= 4);
        // Primary and first three fallbacks must explicitly enable extra_attr + project_quota + quota.
        for args in &variants[..4] {
            let o_idx = args.iter().position(|&a| a == "-O").expect("missing -O flag");
            let features = args[o_idx + 1];
            assert!(features.contains("extra_attr"), "missing extra_attr in {features}");
            assert!(features.contains("project_quota"), "missing project_quota in {features}");
            assert!(features.contains(",quota"), "missing quota in {features}");
            assert_eq!(args.last().copied(), Some("/dev/block/by-name/userdata"));
        }
        let ext4_variants = ext4_format_arg_variants("/dev/block/by-name/userdata");
        assert!(ext4_variants[0].contains(&"project,quota"));
    }

    #[test]
    fn data_requires_explicit_selection_and_checksum() -> Result<()> {
        assert_eq!(backup_entry("data.tar.gz"), Some(("data", true)));
        assert_eq!(backup_entry("data.tar"), Some(("data", false)));
        assert_eq!(backup_entry("data.img"), None);
        let path = std::env::temp_dir().join(format!("meridian-verify-{}", std::process::id()));
        std::fs::create_dir(&path)?;
        std::fs::write(path.join("data.tar"), b"invalid")?;
        let parts = [BackupPartition {
            name: "data".into(), label: "Data".into(), block_path: path.clone(), size_mb: 0,
        }];
        assert!(restore_backup_stream_impl(&parts, &path, &[], &mut |_| {}).is_err());
        let err = restore_backup_stream_impl(&parts, &path, &["data".into()], &mut |_| {}).unwrap_err();
        assert!(err.to_string().contains("SHA-256"));
        std::fs::remove_dir_all(path)?;
        Ok(())
    }
}
