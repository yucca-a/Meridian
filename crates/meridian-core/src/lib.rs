pub mod avb;
pub mod fbe;
pub mod hash;

use chrono::{FixedOffset, Timelike, Utc};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Returns true if the leading bytes carry the ELF binary magic (`\x7fELF`).
pub fn is_elf_binary(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && &bytes[..4] == b"\x7fELF"
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebootTarget {
    System,
    Recovery,
    Download,
    Bootloader,
    Fastbootd,
    Edl,
    PowerOff,
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub marketing_name: String,
    pub codename: String,
    pub model: String,
    pub os_name: String,
    pub android_version: String,
    pub soc_name: String,
    pub kernel_version: String,
    pub selinux_mode: String,
    pub avb_status: String,
    pub storage_used_gb: f32,
    pub storage_total_gb: f32,
    pub battery_pct: u8,
    pub charging: bool,
    pub temp_celsius: f32,
    pub slot_info: String,
    pub data_decrypted: bool,
}

impl Default for DeviceInfo {
    fn default() -> Self {
        Self {
            marketing_name: "Galaxy S23 Ultra".into(),
            codename: "dm3q".into(),
            model: "SM-S9180".into(),
            os_name: "Meridian OS · One UI 9.0".into(),
            android_version: "Android 17".into(),
            soc_name: "Snapdragon 8 Gen 2 (kalama)".into(),
            kernel_version: "5.15.149-android13-8".into(),
            selinux_mode: "Permissive".into(),
            avb_status: "Disabled (Unlocked)".into(),
            storage_used_gb: 94.2,
            storage_total_gb: 256.0,
            battery_pct: 86,
            charging: true,
            temp_celsius: 33.6,
            slot_info: "Dynamic · Non-A/B".into(),
            data_decrypted: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PartitionEntry {
    pub name: String,
    pub mount_point: String,
    pub fs_type: String,
    pub mounted: bool,
    pub size_label: String,
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_secs: u64,
}

#[derive(Debug, Clone)]
pub struct FlashablePartition {
    pub name: String,
    pub label: String,
    pub is_slotted: bool,
}

#[derive(Debug, Clone)]
pub struct ModuleEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub enabled: bool,
    pub pending_remove: bool,
}

#[derive(Debug, Clone)]
pub struct BackupPartition {
    pub name: String,
    pub label: String,
    pub block_path: PathBuf,
    pub size_mb: u64,
}

#[derive(Debug, Clone)]
pub struct BackupSnapshot {
    pub name: String,
    pub path: PathBuf,
    pub summary: String,
    pub partitions: Vec<(String, u64)>,
    pub has_sha256: bool,
    pub source_slot: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WifiStatus {
    pub available: bool,
    pub connected: bool,
    pub ssid: String,
    pub ip: String,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct WifiNetwork {
    pub ssid: String,
    pub rssi: i32,
    pub secured: bool,
}

#[derive(Debug, Clone)]
pub struct WebServerStatus {
    pub running: bool,
    pub url: String,
    pub root_dir: String,
    pub uploads: u64,
    pub downloads: u64,
}

#[derive(Debug, Clone)]
pub struct SuperPartitionEntry {
    pub name: String,
    pub size_bytes: u64,
    pub mapped: bool,
}

#[derive(Debug, Clone)]
pub struct SuperLayoutInfo {
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub slot_count: u32,
    pub partitions: Vec<SuperPartitionEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoonAdvice {
    /// 11:30 - 13:30: Prime flashing window ("午时已到，宜刷机")
    PrimeNoon,
    /// Morning or late evening ("早晚刷机容易出事，确定不等中午？")
    EarlyOrLate,
    /// Normal daytime hours
    Daytime,
}

impl NoonAdvice {
    pub fn for_time(hour: u32, minute: u32) -> Self {
        let mins = hour * 60 + minute;
        if (11 * 60 + 30..=13 * 60 + 30).contains(&mins) {
            Self::PrimeNoon
        } else if mins < 9 * 60 + 30 || mins >= 21 * 60 {
            Self::EarlyOrLate
        } else {
            Self::Daytime
        }
    }

    pub fn now_with_tz(tz_hours: i32) -> (Self, String) {
        let offset = FixedOffset::east_opt(tz_hours * 3600)
            .unwrap_or_else(|| FixedOffset::east_opt(8 * 3600).unwrap());
        let now = Utc::now().with_timezone(&offset);
        let advice = Self::for_time(now.hour(), now.minute());
        let clock = format!("{:02}:{:02}", now.hour(), now.minute());
        (advice, clock)
    }

    pub fn date_zh_with_tz(tz_hours: i32) -> String {
        use chrono::Datelike;
        let offset = FixedOffset::east_opt(tz_hours * 3600)
            .unwrap_or_else(|| FixedOffset::east_opt(8 * 3600).unwrap());
        let now = Utc::now().with_timezone(&offset);
        format!("{}年{}月{}日", now.year(), now.month(), now.day())
    }

    pub fn backup_timestamp_with_tz(tz_hours: i32) -> String {
        let offset = FixedOffset::east_opt(tz_hours * 3600)
            .unwrap_or_else(|| FixedOffset::east_opt(8 * 3600).unwrap());
        Utc::now().with_timezone(&offset).format("%Y%m%d-%H%M%S").to_string()
    }

    pub fn now() -> (Self, String) {
        Self::now_with_tz(8)
    }

    pub fn easter_egg_zh(self) -> &'static str {
        match self {
            Self::PrimeNoon => "午时已到，宜刷机",
            Self::EarlyOrLate => "玩机古训：早晚刷机容易出事，确定不等中午？",
            Self::Daytime => "Meridian · 静候午时正当时",
        }
    }
}

pub trait PlatformBackend {
    fn device_info(&self) -> DeviceInfo;
    fn partitions(&self) -> Vec<PartitionEntry>;
    fn toggle_mount(&mut self, mount_point: &str) -> anyhow::Result<bool>;
    fn list_dir(&self, dir: &Path) -> anyhow::Result<Vec<FileEntry>>;
    fn flash_package(&mut self, path: &Path) -> anyhow::Result<Vec<String>>;
    fn flash_package_stream(
        &self,
        path: &Path,
        on_line: &mut dyn FnMut(&str),
    ) -> anyhow::Result<Vec<String>> {
        let msg = format!("[Meridian] 刷入 {}", path.display());
        on_line(&msg);
        Ok(vec![msg])
    }
    fn start_adb_sideload(
        &self,
        on_line: &mut dyn FnMut(&str),
    ) -> anyhow::Result<Vec<String>> {
        let msg = "[Meridian] ADB Sideload 仅在真机 Recovery 模式下可用";
        on_line(msg);
        Ok(vec![msg.into()])
    }
    fn start_adb_sideload_cancelable(
        &self,
        _cancel: &AtomicBool,
        on_line: &mut dyn FnMut(&str),
    ) -> anyhow::Result<Vec<String>> {
        self.start_adb_sideload(on_line)
    }
    fn wipe_target(&mut self, target: &str) -> anyhow::Result<String>;
    fn wipe_targets_multi(&mut self, targets: &[String]) -> anyhow::Result<String> {
        let mut done = Vec::new();
        for t in targets {
            self.wipe_target(t)?;
            done.push(t.as_str());
        }
        Ok(format!("已清除: {}", done.join("、")))
    }
    fn reboot(&mut self, target: RebootTarget) -> anyhow::Result<String>;
    fn set_brightness(&mut self, _pct: u8) {}
    fn vibrate(&mut self, _strength_pct: u8, _duration_ms: u16) {}
    fn export_logs(&mut self) -> anyhow::Result<String> {
        Ok("日志已导出（模拟模式）".into())
    }
    fn toggle_selinux(&mut self) -> anyhow::Result<String> {
        Ok("SELinux 已切换（模拟模式）".into())
    }
    fn delete_path(&mut self, path: &Path) -> anyhow::Result<String> {
        Ok(format!("已删除 {}", path.display()))
    }
    fn copy_path(&mut self, src: &Path, dst_dir: &Path, move_file: bool) -> anyhow::Result<String> {
        let verb = if move_file { "移动" } else { "复制" };
        Ok(format!("已{verb} {} -> {}", src.display(), dst_dir.display()))
    }
    fn create_dir(&mut self, parent: &Path, name: &str) -> anyhow::Result<String> {
        Ok(format!("已新建文件夹 {}", parent.join(name).display()))
    }
    fn chmod_path(&mut self, path: &Path, mode: u32) -> anyhow::Result<String> {
        Ok(format!("已修改权限 {:04o}: {}", mode, path.display()))
    }
    fn read_text_preview(&self, path: &Path, _max_bytes: usize) -> anyhow::Result<Vec<String>> {
        Ok(vec![format!("[预览模式] {}", path.display())])
    }
    fn fsck_partition(&mut self, mount_point: &str) -> anyhow::Result<String> {
        Ok(format!("已检查 {mount_point}（模拟模式）"))
    }
    fn clear_lockscreen_credentials(&mut self) -> anyhow::Result<String> {
        Ok("已清除系统锁屏凭据（模拟模式）".into())
    }
    fn start_fastbootd(&mut self) -> anyhow::Result<String> {
        Ok("Fastbootd 已启动（模拟模式）".into())
    }
    fn stop_fastbootd(&mut self) -> anyhow::Result<String> {
        Ok("Fastbootd 已停止，ADB 已恢复（模拟模式）".into())
    }
    fn fastbootd_running(&self) -> bool {
        false
    }
    fn remount_partition(&mut self, mount_point: &str, read_only: bool) -> anyhow::Result<String> {
        let mode = if read_only { "只读 (RO)" } else { "读写 (RW)" };
        Ok(format!("已将 {mount_point} 重新挂载为 {mode}（模拟模式）"))
    }
    fn rename_path(&mut self, src: &Path, new_name: &str) -> anyhow::Result<String> {
        Ok(format!("已重命名 {} -> {new_name}", src.display()))
    }
    fn export_current_recovery(&mut self) -> anyhow::Result<String> {
        Ok("已导出当前 Recovery 镜像（模拟模式）".into())
    }
    fn flash_image_to_partition(
        &self,
        path: &Path,
        part: &str,
        on_line: &mut dyn FnMut(&str),
    ) -> anyhow::Result<Vec<String>> {
        let msg = format!("[Meridian] 刷入镜像 {} -> {part}", path.display());
        on_line(&msg);
        Ok(vec![msg])
    }
    fn flash_image_to_partition_slot(
        &self,
        path: &Path,
        part: &str,
        slot_mode: &str,
        on_line: &mut dyn FnMut(&str),
    ) -> anyhow::Result<Vec<String>> {
        let target_desc = match slot_mode {
            "_a" => format!("{part}_a"),
            "_b" => format!("{part}_b"),
            "both" => format!("{part} (A+B)"),
            _ => part.to_string(),
        };
        self.flash_image_to_partition(path, &target_desc, on_line)
    }
    fn flashable_partitions(&self) -> Vec<FlashablePartition> {
        let ab = self.is_ab_device();
        vec![
            FlashablePartition { name: "boot".into(), label: "Boot (内核)".into(), is_slotted: ab },
            FlashablePartition { name: "init_boot".into(), label: "Init Boot (Ramdisk)".into(), is_slotted: ab },
            FlashablePartition { name: "recovery".into(), label: "Recovery".into(), is_slotted: ab },
            FlashablePartition { name: "vendor_boot".into(), label: "Vendor Boot".into(), is_slotted: ab },
            FlashablePartition { name: "vendor_kernel_boot".into(), label: "Vendor Kernel Boot".into(), is_slotted: ab },
            FlashablePartition { name: "dtbo".into(), label: "DTBO".into(), is_slotted: ab },
            FlashablePartition { name: "vbmeta".into(), label: "VBMeta".into(), is_slotted: ab },
            FlashablePartition { name: "vbmeta_system".into(), label: "VBMeta System".into(), is_slotted: ab },
            FlashablePartition { name: "super".into(), label: "Super (动态分区)".into(), is_slotted: false },
        ]
    }
    fn compute_file_hashes(&self, path: &Path) -> anyhow::Result<(String, String)> {
        if path.is_file() {
            hash::compute_file_hashes_pure(path)
        } else {
            Ok((
                "d41d8cd98f00b204e9800998ecf8427e".into(),
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(),
            ))
        }
    }
    fn extract_zip(&mut self, path: &Path) -> anyhow::Result<String> {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        Ok(format!("已解压至 {stem}/（模拟模式）"))
    }
    fn run_shell_in_dir(&mut self, _cwd: &Path, cmd: &str) -> anyhow::Result<Vec<String>> {
        self.run_shell(cmd)
    }
    fn is_samsung_device(&self) -> bool {
        let info = self.device_info();
        let combined = format!("{} {} {}", info.marketing_name, info.model, info.os_name).to_lowercase();
        combined.contains("galaxy") || combined.contains("samsung") || combined.contains("sm-") || combined.contains("one ui")
    }
    fn create_backup_stream_opts(
        &self,
        names: &[String],
        _compress: bool,
        _to_otg: bool,
        on_line: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        self.create_backup_stream(names, on_line)
    }
    fn create_backup_stream_named(
        &self,
        names: &[String],
        _backup_name: &str,
        compress: bool,
        to_otg: bool,
        on_line: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        self.create_backup_stream_opts(names, compress, to_otg, on_line)
    }
    fn delete_backup(&mut self, dir: &Path) -> anyhow::Result<String> {
        Ok(format!(
            "已删除备份 {}（模拟模式）",
            dir.file_name().unwrap_or_default().to_string_lossy()
        ))
    }
    fn restore_backup_parts(
        &mut self,
        dir: &Path,
        selected_parts: &[String],
    ) -> anyhow::Result<String> {
        if selected_parts.is_empty() {
            anyhow::bail!("请先勾选至少一个要恢复的分区");
        }
        Ok(format!(
            "已从 {} 恢复 {} 个分区（模拟模式）",
            dir.file_name().unwrap_or_default().to_string_lossy(),
            selected_parts.len()
        ))
    }
    fn vbmeta_flags(&self) -> Option<u32> {
        Some(avb::AVB_FLAG_DISABLE_ALL)
    }
    fn patch_vbmeta_flags(&mut self, flags: u32) -> anyhow::Result<String> {
        Ok(format!(
            "VBMeta flags 已修补为 {}（模拟模式）",
            avb::describe_vbmeta_flags(flags)
        ))
    }
    fn set_all_modules_enabled(&mut self, enabled: bool) -> anyhow::Result<String> {
        if enabled {
            Ok("已重新启用全部模块（模拟模式）".into())
        } else {
            Ok("已开启安全模式：全部模块已禁用（模拟模式）".into())
        }
    }
    fn run_shell(&mut self, cmd: &str) -> anyhow::Result<Vec<String>> {
        Ok(vec![format!("$ {cmd}"), "[预览模式] 模拟输出：OK".into()])
    }
    fn avb_details(&self) -> Vec<(String, String)> {
        vec![
            ("Bootloader 状态".into(), "Unlocked (已解锁)".into()),
            ("VBMeta 算法".into(), "SHA256_RSA4096".into()),
            ("AVB 版本".into(), "1.2".into()),
            ("校验模式".into(), "Disabled (0x03)".into()),
        ]
    }
    fn mtp_enabled(&self) -> bool {
        false
    }
    fn toggle_mtp(&mut self) -> anyhow::Result<bool> {
        Ok(true)
    }
    fn list_modules(&self) -> Vec<ModuleEntry> {
        vec![ModuleEntry {
            id: "zygisk_next".into(),
            name: "Zygisk Next".into(),
            version: "v1.2.8".into(),
            author: "Dr-TSNG".into(),
            enabled: true,
            pending_remove: false,
        }]
    }
    fn toggle_module(&mut self, id: &str) -> anyhow::Result<bool> {
        Ok(!id.is_empty())
    }
    fn remove_module(&mut self, id: &str) -> anyhow::Result<String> {
        Ok(format!("已标记卸载模块 {id}"))
    }
    fn backup_partitions_info(&self) -> Vec<BackupPartition> {
        vec![
            BackupPartition { name: "data".into(), label: "Data · 文件备份".into(), block_path: PathBuf::from("/data"), size_mb: 0 },
            BackupPartition { name: "boot".into(), label: "Boot".into(), block_path: PathBuf::from("/dev/block/by-name/boot"), size_mb: 64 },
            BackupPartition { name: "init_boot".into(), label: "Init Boot".into(), block_path: PathBuf::from("/dev/block/by-name/init_boot"), size_mb: 8 },
            BackupPartition { name: "recovery".into(), label: "Recovery".into(), block_path: PathBuf::from("/dev/block/by-name/recovery"), size_mb: 104 },
            BackupPartition { name: "efs".into(), label: "EFS".into(), block_path: PathBuf::from("/dev/block/by-name/efs"), size_mb: 20 },
        ]
    }
    fn create_backup(&mut self, names: &[String]) -> anyhow::Result<String> {
        Ok(format!("已备份 {} 个分区（模拟模式）", names.len()))
    }
    fn create_backup_stream(
        &self,
        names: &[String],
        on_line: &mut dyn FnMut(&str),
    ) -> anyhow::Result<String> {
        let res = format!("已备份 {} 个分区（模拟模式）", names.len());
        on_line(&res);
        Ok(res)
    }
    fn list_backups(&self) -> Vec<BackupSnapshot> {
        vec![
            BackupSnapshot {
                name: "20261224-120000_PreFlash".into(),
                path: PathBuf::from("/sdcard/Meridian/Backups/20261224-120000_PreFlash"),
                summary: "boot, efs, init_boot, recovery (96 MB · SHA256)".into(),
                partitions: vec![
                    ("boot".into(), 32),
                    ("efs".into(), 8),
                    ("init_boot".into(), 4),
                    ("recovery".into(), 52),
                ],
                has_sha256: true,
                source_slot: None,
            },
            BackupSnapshot {
                name: "20261220-093015_StockEFS".into(),
                path: PathBuf::from("/sdcard/Meridian/Backups/20261220-093015_StockEFS"),
                summary: "efs, sec_efs (16 MB · SHA256)".into(),
                partitions: vec![("efs".into(), 10), ("sec_efs".into(), 6)],
                has_sha256: true,
                source_slot: None,
            },
        ]
    }
    fn restore_backup(&mut self, path: &Path) -> anyhow::Result<String> {
        Ok(format!("已恢复备份 {}", path.display()))
    }
    fn is_ab_device(&self) -> bool {
        false
    }
    fn active_slot(&self) -> Option<String> {
        None
    }
    fn set_active_slot(&mut self, slot: &str) -> anyhow::Result<String> {
        Ok(format!("已切换槽位至 {slot}（模拟模式）"))
    }
    fn wifi_status(&self) -> WifiStatus {
        WifiStatus {
            available: false,
            connected: false,
            ssid: String::new(),
            ip: String::new(),
            detail: "预览模式：未接入真实无线网卡".into(),
        }
    }
    fn wifi_cached_networks(&self) -> Vec<WifiNetwork> {
        Vec::new()
    }
    fn wifi_busy_label(&self) -> Option<String> {
        None
    }
    fn wifi_set_enabled(&mut self, _enabled: bool) -> anyhow::Result<()> {
        Ok(())
    }
    fn wifi_scan(&mut self) -> anyhow::Result<Vec<WifiNetwork>> {
        Ok(Vec::new())
    }
    fn wifi_connect(&mut self, ssid: &str, _password: &str) -> anyhow::Result<String> {
        Ok(format!("已尝试连接 {ssid}（模拟模式）"))
    }
    fn web_server_status(&self) -> WebServerStatus {
        WebServerStatus {
            running: false,
            url: "http://192.168.1.88:8080".into(),
            root_dir: "/sdcard".into(),
            uploads: 0,
            downloads: 0,
        }
    }
    fn toggle_web_server(&mut self) -> anyhow::Result<WebServerStatus> {
        Ok(WebServerStatus {
            running: true,
            url: "http://192.168.1.88:8080".into(),
            root_dir: "/sdcard".into(),
            uploads: 0,
            downloads: 0,
        })
    }
    fn super_layout_info(&self) -> Option<SuperLayoutInfo> {
        Some(SuperLayoutInfo {
            total_bytes: 11_744_051_200,
            used_bytes: 8_921_030_656,
            slot_count: 2,
            partitions: vec![
                SuperPartitionEntry { name: "system_a".into(), size_bytes: 4_120_000_000, mapped: true },
                SuperPartitionEntry { name: "vendor_a".into(), size_bytes: 1_850_000_000, mapped: true },
                SuperPartitionEntry { name: "product_a".into(), size_bytes: 2_310_000_000, mapped: false },
                SuperPartitionEntry { name: "system_ext_a".into(), size_bytes: 520_000_000, mapped: false },
                SuperPartitionEntry { name: "odm_a".into(), size_bytes: 121_030_656, mapped: true },
            ],
        })
    }
    fn sync_recovery_to_inactive_slot(&self, on_line: &mut dyn FnMut(&str)) -> anyhow::Result<String> {
        let msg = "已将 Meridian Recovery 同步到非活动槽位（模拟模式）".to_string();
        on_line(&msg);
        Ok(msg)
    }
    fn fbe_state(&self) -> fbe::FbeState {
        if self.device_info().data_decrypted {
            fbe::FbeState::Unlocked
        } else {
            fbe::FbeState::LockedNeedsCredential(fbe::UnlockPrompt::default())
        }
    }
    fn submit_fbe_credential(&mut self, cred: &fbe::UserCredential) -> fbe::UnlockResult {
        match cred {
            fbe::UserCredential::None => fbe::UnlockResult::Success,
            fbe::UserCredential::Pin(s) if s == "123456" => fbe::UnlockResult::Success,
            fbe::UserCredential::Password(s) if s == "meridian" => fbe::UnlockResult::Success,
            fbe::UserCredential::Pattern { nodes, .. } if nodes.as_slice() == [0, 3, 6, 7] => {
                fbe::UnlockResult::Success
            }
            _ => fbe::UnlockResult::WrongCredential {
                throttle_ms: 0,
                message: "密码错误（模拟密码：PIN 123456 / 密码 meridian / L形图案）".into(),
            },
        }
    }
    fn retry_fbe_probe(&mut self) -> fbe::FbeState {
        self.fbe_state()
    }
    /// Non-blocking credential submission (defaults to synchronous `submit_fbe_credential`
    /// for mocks; real devices spawn async verification without stalling 120Hz UI).
    fn submit_fbe_credential_async(&mut self, cred: &fbe::UserCredential) -> Option<fbe::UnlockResult> {
        Some(self.submit_fbe_credential(cred))
    }
    /// Poll completion of an in-flight async FBE credential verification.
    fn take_fbe_unlock_result(&mut self) -> Option<fbe::UnlockResult> {
        None
    }
    /// True while an async FBE credential verification is in progress.
    fn fbe_verifying(&self) -> bool {
        false
    }
    /// Return a human-readable FBEv2 runtime diagnostic report (fstab, APEX, HALs, KeyMint/Weaver).
    fn fbe_diagnostic_report(&self) -> String {
        format!("FBE State: {:?} (mock)", self.fbe_state())
    }
}

/// Desktop / unit-test mock backend simulating Galaxy S23 Ultra (dm3q).
pub struct MockBackend {
    pub info: DeviceInfo,
    pub parts: Vec<PartitionEntry>,
    pub fbe_override: Option<fbe::FbeState>,
    pub mock_pin: String,
    pub mock_password: String,
    pub mock_pattern: Vec<u8>,
    pub mock_fails: u32,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self {
            info: DeviceInfo::default(),
            parts: vec![
                PartitionEntry { name: "Data".into(), mount_point: "/data".into(), fs_type: "f2fs".into(), mounted: true, size_label: "161.8 GB 可用".into() },
                PartitionEntry { name: "System".into(), mount_point: "/system_root".into(), fs_type: "ext4".into(), mounted: false, size_label: "动态分区".into() },
                PartitionEntry { name: "Vendor".into(), mount_point: "/vendor".into(), fs_type: "erofs".into(), mounted: false, size_label: "只读".into() },
                PartitionEntry { name: "Product".into(), mount_point: "/product".into(), fs_type: "ext4".into(), mounted: false, size_label: "动态分区".into() },
                PartitionEntry { name: "Cache".into(), mount_point: "/cache".into(), fs_type: "ext4".into(), mounted: true, size_label: "512 MB".into() },
                PartitionEntry { name: "USB-OTG".into(), mount_point: "/usb_otg".into(), fs_type: "vfat".into(), mounted: false, size_label: "未插入".into() },
            ],
            fbe_override: None,
            mock_pin: "123456".into(),
            mock_password: "meridian".into(),
            mock_pattern: vec![0, 3, 6, 7],
            mock_fails: 0,
        }
    }
}

impl PlatformBackend for MockBackend {
    fn device_info(&self) -> DeviceInfo {
        self.info.clone()
    }

    fn partitions(&self) -> Vec<PartitionEntry> {
        self.parts.clone()
    }

    fn toggle_mount(&mut self, mount_point: &str) -> anyhow::Result<bool> {
        if let Some(p) = self.parts.iter_mut().find(|p| p.mount_point == mount_point) {
            p.mounted = !p.mounted;
            return Ok(p.mounted);
        }
        anyhow::bail!("Unknown partition: {mount_point}")
    }

    fn list_dir(&self, _dir: &Path) -> anyhow::Result<Vec<FileEntry>> {
        Ok(vec![
            FileEntry { name: "MeridianOS_S9180ZHS8GZK4_Decrypted.zip".into(), path: PathBuf::from("/sdcard/MeridianOS_S9180ZHS8GZK4_Decrypted.zip"), is_dir: false, size_bytes: 6_480_000_000, modified_secs: 1_766_500_000 },
            FileEntry { name: "KernelSU_Next_v3.3.1.zip".into(), path: PathBuf::from("/sdcard/KernelSU_Next_v3.3.1.zip"), is_dir: false, size_bytes: 18_400_000, modified_secs: 1_766_480_000 },
            FileEntry { name: "recovery.img".into(), path: PathBuf::from("/sdcard/recovery.img"), is_dir: false, size_bytes: 109_051_904, modified_secs: 1_766_420_000 },
            FileEntry { name: "Download".into(), path: PathBuf::from("/sdcard/Download"), is_dir: true, size_bytes: 0, modified_secs: 1_766_490_000 },
            FileEntry { name: "Meridian".into(), path: PathBuf::from("/sdcard/Meridian"), is_dir: true, size_bytes: 0, modified_secs: 1_766_460_000 },
        ])
    }

    fn flash_package(&mut self, path: &Path) -> anyhow::Result<Vec<String>> {
        Ok(vec![
            format!("[Meridian] 校验刷机包: {}", path.file_name().unwrap_or_default().to_string_lossy()),
            "[Meridian] 模拟模式：已通过完整性检查".into(),
            "[Meridian] 刷入完成（桌面预览模式未写入硬件）".into(),
        ])
    }

    fn wipe_target(&mut self, target: &str) -> anyhow::Result<String> {
        Ok(format!("已清除 {target}（桌面预览模拟）"))
    }

    fn reboot(&mut self, target: RebootTarget) -> anyhow::Result<String> {
        Ok(format!("准备重启至 {target:?}（桌面预览模拟）"))
    }

    fn fbe_state(&self) -> fbe::FbeState {
        if let Some(st) = &self.fbe_override {
            return st.clone();
        }
        if self.info.data_decrypted {
            fbe::FbeState::Unlocked
        } else {
            fbe::FbeState::LockedNeedsCredential(fbe::UnlockPrompt::default())
        }
    }

    fn submit_fbe_credential(&mut self, cred: &fbe::UserCredential) -> fbe::UnlockResult {
        let ok = match cred {
            fbe::UserCredential::None => true,
            fbe::UserCredential::Pin(s) => s == &self.mock_pin,
            fbe::UserCredential::Password(s) => s == &self.mock_password,
            fbe::UserCredential::Pattern { nodes, .. } => nodes == &self.mock_pattern,
        };
        if ok {
            self.mock_fails = 0;
            self.info.data_decrypted = true;
            self.fbe_override = Some(fbe::FbeState::Unlocked);
            fbe::UnlockResult::Success
        } else {
            self.mock_fails += 1;
            let throttle_ms = if self.mock_fails >= 5 { 30_000 } else { 0 };
            if let Some(fbe::FbeState::LockedNeedsCredential(ref mut p)) = self.fbe_override {
                p.failed_attempts = self.mock_fails;
                p.throttle_remaining_ms = throttle_ms;
            }
            fbe::UnlockResult::WrongCredential {
                throttle_ms,
                message: format!("凭据错误（已失败 {} 次）", self.mock_fails),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elf_magic_detection() {
        assert!(is_elf_binary(b"\x7fELF\x02\x01\x01\x00"));
        assert!(!is_elf_binary(b"#!/sbin/sh\necho hi"));
        assert!(!is_elf_binary(b"\x7fEL"));
    }

    #[test]
    fn noon_advice_windows() {
        assert_eq!(NoonAdvice::for_time(12, 0), NoonAdvice::PrimeNoon);
        assert_eq!(NoonAdvice::for_time(11, 30), NoonAdvice::PrimeNoon);
        assert_eq!(NoonAdvice::for_time(13, 30), NoonAdvice::PrimeNoon);
        assert_eq!(NoonAdvice::for_time(2, 15), NoonAdvice::EarlyOrLate);
        assert_eq!(NoonAdvice::for_time(22, 45), NoonAdvice::EarlyOrLate);
        assert_eq!(NoonAdvice::for_time(15, 0), NoonAdvice::Daytime);
    }
}

/// Keep binary previews bounded and avoid treating a cut-off final UTF-8 character as binary.
pub fn preview_lines(bytes: &[u8]) -> (bool, Vec<String>) {
    let decoded = String::from_utf8_lossy(bytes);
    let invalid = decoded.matches('\u{fffd}').count();
    let binary = bytes.contains(&0) || (std::str::from_utf8(bytes).is_err()
        && invalid * 20 > bytes.len() && std::str::from_utf8(bytes).unwrap_err().error_len().is_some());
    if binary {
        let lines = bytes.chunks(8).take(2000).enumerate().map(|(i, row)| {
            let hex = row.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
            format!("{:08X}   {hex}", i * 8)
        }).collect();
        (true, lines)
    } else {
        (false, decoded.lines().take(2000).map(str::to_owned).collect())
    }
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn binary_detection_and_offsets() {
        assert!(!preview_lines("文档\n测试".as_bytes()).0);
        assert!(!preview_lines(b"abc\xe4\xb8").0);
        assert!(preview_lines(&[0xff,0xef,0x12]).0);
        let (hex,lines) = preview_lines(b"abc\0defgh");
        assert!(hex);
        assert_eq!(lines[0],"00000000   61 62 63 00 64 65 66 67");
        assert_eq!(lines[1],"00000008   68");
    }
}
