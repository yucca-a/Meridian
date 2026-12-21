use chrono::{Local, Timelike};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebootTarget {
    System,
    Recovery,
    Download,
    Fastbootd,
    PowerOff,
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub codename: String,
    pub model: String,
    pub os_name: String,
    pub battery_pct: u8,
    pub charging: bool,
    pub slot_info: String,
    pub data_decrypted: bool,
}

impl Default for DeviceInfo {
    fn default() -> Self {
        Self {
            codename: "dm3q".into(),
            model: "SM-S9180".into(),
            os_name: "YuccaOS · One UI 9".into(),
            battery_pct: 86,
            charging: true,
            slot_info: "Non-A/B · recovery".into(),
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

    pub fn now() -> (Self, String) {
        let now = Local::now();
        let advice = Self::for_time(now.hour(), now.minute());
        let clock = format!("{:02}:{:02}", now.hour(), now.minute());
        (advice, clock)
    }

    pub fn banner_zh(self) -> (&'static str, &'static str) {
        match self {
            Self::PrimeNoon => ("午时已到，宜刷机", "正值 Meridian 正午吉时，放心开刷"),
            Self::EarlyOrLate => ("早晚刷机容易出事", "玩机古训：早晚不刷机，确定不等中午再刷？"),
            Self::Daytime => ("Meridian 就绪", "建议先备份关键分区，刷机过程请勿断电"),
        }
    }
}

pub trait PlatformBackend {
    fn device_info(&self) -> DeviceInfo;
    fn partitions(&self) -> Vec<PartitionEntry>;
    fn toggle_mount(&mut self, mount_point: &str) -> anyhow::Result<bool>;
    fn list_dir(&self, dir: &Path) -> anyhow::Result<Vec<FileEntry>>;
    fn flash_package(&mut self, path: &Path) -> anyhow::Result<Vec<String>>;
    fn wipe_target(&mut self, target: &str) -> anyhow::Result<String>;
    fn reboot(&mut self, target: RebootTarget) -> anyhow::Result<String>;
}

/// Desktop / unit-test mock backend simulating Galaxy S23 Ultra (dm3q).
pub struct MockBackend {
    pub info: DeviceInfo,
    pub parts: Vec<PartitionEntry>,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self {
            info: DeviceInfo::default(),
            parts: vec![
                PartitionEntry { name: "Data".into(), mount_point: "/data".into(), fs_type: "f2fs".into(), mounted: true, size_label: "218 GB 可用".into() },
                PartitionEntry { name: "System".into(), mount_point: "/system_root".into(), fs_type: "ext4".into(), mounted: false, size_label: "可读写".into() },
                PartitionEntry { name: "Vendor".into(), mount_point: "/vendor".into(), fs_type: "erofs".into(), mounted: false, size_label: "只读".into() },
                PartitionEntry { name: "Product".into(), mount_point: "/product".into(), fs_type: "ext4".into(), mounted: false, size_label: "可读写".into() },
                PartitionEntry { name: "Cache".into(), mount_point: "/cache".into(), fs_type: "ext4".into(), mounted: true, size_label: "512 MB".into() },
                PartitionEntry { name: "USB-OTG".into(), mount_point: "/usb_otg".into(), fs_type: "vfat".into(), mounted: false, size_label: "未插入".into() },
            ],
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
            FileEntry { name: "YuccaOS_S9180ZHS8FZK2_Decrypted.zip".into(), path: PathBuf::from("/sdcard/YuccaOS_S9180ZHS8FZK2_Decrypted.zip"), is_dir: false, size_bytes: 6_480_000_000 },
            FileEntry { name: "KernelSU_Next_v3.3.1.zip".into(), path: PathBuf::from("/sdcard/KernelSU_Next_v3.3.1.zip"), is_dir: false, size_bytes: 18_400_000 },
            FileEntry { name: "recovery.img".into(), path: PathBuf::from("/sdcard/recovery.img"), is_dir: false, size_bytes: 109_051_904 },
            FileEntry { name: "Download".into(), path: PathBuf::from("/sdcard/Download"), is_dir: true, size_bytes: 0 },
            FileEntry { name: "TWRP".into(), path: PathBuf::from("/sdcard/TWRP"), is_dir: true, size_bytes: 0 },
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
