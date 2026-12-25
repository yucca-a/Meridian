//! Linux `dm-default-key` block-layer Metadata Encryption mapper.
//!
//! Reuses `lp_dm.rs`'s `/dev/device-mapper` ioctl engine to map an encrypted `userdata`
//! partition to `/dev/block/mapper/userdata` (RW) before mounting `/data`.

use anyhow::{bail, Context, Result};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use zeroize::{Zeroize, Zeroizing};

use crate::lp_dm::{
    ensure_block_node, init_dm_buf, open_dm_control, read_u64_le, remove_dm_device, DM_DEV_CREATE,
    DM_DEV_STATUS, DM_DEV_SUSPEND, DM_IOCTL_SIZE, DM_TABLE_LOAD,
};

pub const USERDATA_DM_NAME: &str = "userdata";
const BLKGETSIZE64: libc::c_ulong = 0x8008_1272;

#[derive(Debug, Clone)]
pub struct DefaultKeyTargetSpec {
    pub cipher: String,
    pub sector_size: u32,
    pub allow_discards: bool,
    pub iv_large_sectors: bool,
    pub wrappedkey_v0: bool,
}

impl DefaultKeyTargetSpec {
    pub fn from_fstab_cipher(fstab_cipher: &str, wrappedkey_v0: bool) -> Self {
        let kernel_cipher = match fstab_cipher.trim() {
            "aes-256-xts" => "aes-xts-plain64".to_string(),
            "adiantum" => "xchacha12,aes-adiantum-plain64".to_string(),
            other => other.to_string(),
        };
        Self {
            cipher: kernel_cipher,
            sector_size: 4096,
            allow_discards: true,
            iv_large_sectors: true,
            wrappedkey_v0,
        }
    }

    /// Format the exact Linux `dm-default-key` target parameter string matching AOSP `MetadataCrypt.cpp`:
    /// `<cipher> <hex_key> 0 <major:minor> 0 <num_opt> [allow_discards] [sector_size:4096] [iv_large_sectors] [wrappedkey_v0]`
    pub fn format_target_params(
        &self,
        major: u32,
        minor: u32,
        raw_or_ephemeral_key: &[u8],
    ) -> Zeroizing<String> {
        let mut hex = Zeroizing::new(String::with_capacity(raw_or_ephemeral_key.len() * 2));
        for &b in raw_or_ephemeral_key {
            use std::fmt::Write as _;
            let _ = write!(&mut *hex, "{b:02x}");
        }
        let mut opts: Vec<String> = Vec::new();
        if self.allow_discards {
            opts.push("allow_discards".into());
        }
        if self.sector_size > 0 {
            opts.push(format!("sector_size:{}", self.sector_size));
        }
        if self.iv_large_sectors {
            opts.push("iv_large_sectors".into());
        }
        if self.wrappedkey_v0 {
            opts.push("wrappedkey_v0".into());
        }
        let mut s = format!(
            "{} {} 0 {}:{} 0 {}",
            self.cipher,
            hex.as_str(),
            major,
            minor,
            opts.len()
        );
        for opt in &opts {
            s.push(' ');
            s.push_str(opt);
        }
        Zeroizing::new(s)
    }
}

fn fbe_dm_log(msg: &str) {
    let line = format!("[meridian] dm_default_key: {msg}\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open("/tmp/meridian.log") {
        let _ = f.write_all(line.as_bytes());
    }
}

fn block_device_sectors(dev_path: &str) -> Result<u64> {
    let f = File::open(dev_path).with_context(|| format!("打开块设备失败: {dev_path}"))?;
    let mut size_bytes: u64 = 0;
    let rc = unsafe { libc::ioctl(f.as_raw_fd(), BLKGETSIZE64 as _, &mut size_bytes) };
    if rc != 0 || size_bytes < 512 {
        bail!(
            "BLKGETSIZE64({dev_path}) 失败: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(size_bytes / 512)
}

/// Build an 8-byte-aligned `dm_target_spec` + parameter payload for `DM_TABLE_LOAD`.
pub fn build_default_key_target_entry(num_sectors: u64, params: &str) -> Zeroizing<Vec<u8>> {
    let ttype = b"default-key";
    let param_len = params.len() + 1; // NUL terminator
    let entry_len = (40 + param_len + 7) & !7;
    let mut entry = Zeroizing::new(vec![0u8; entry_len]);
    entry[0..8].copy_from_slice(&0u64.to_le_bytes()); // sector_start = 0
    entry[8..16].copy_from_slice(&num_sectors.to_le_bytes());
    entry[20..24].copy_from_slice(&(entry_len as u32).to_le_bytes());
    entry[24..24 + ttype.len()].copy_from_slice(ttype);
    entry[40..40 + params.len()].copy_from_slice(params.as_bytes());
    entry
}

/// Map `backing_dev` (e.g. `/dev/block/by-name/userdata`) via `dm-default-key` and
/// return `/dev/block/mapper/userdata`.
pub fn map_userdata_default_key(
    backing_dev: &str,
    spec: &DefaultKeyTargetSpec,
    key: &[u8],
) -> Result<String> {
    let mapper_path = format!("/dev/block/mapper/{USERDATA_DM_NAME}");
    let meta = std::fs::metadata(backing_dev)
        .with_context(|| format!("读取 {backing_dev} 元数据失败"))?;
    let rdev = meta.rdev();
    let major = libc::major(rdev);
    let minor = libc::minor(rdev);
    let num_sectors = block_device_sectors(backing_dev)?;

    let dm = open_dm_control()?;
    let fd = dm.as_raw_fd();

    let mut hdr = [0u8; DM_IOCTL_SIZE];
    init_dm_buf(&mut hdr, USERDATA_DM_NAME, 0, 0);
    let already_exists = unsafe { libc::ioctl(fd, DM_DEV_STATUS as _, hdr.as_mut_ptr()) } == 0;
    if !already_exists {
        init_dm_buf(&mut hdr, USERDATA_DM_NAME, 0, 0);
        let rc = unsafe { libc::ioctl(fd, DM_DEV_CREATE as _, hdr.as_mut_ptr()) };
        if rc != 0 {
            bail!(
                "DM_DEV_CREATE({USERDATA_DM_NAME}) 失败: {}",
                std::io::Error::last_os_error()
            );
        }

        let params = spec.format_target_params(major, minor, key);
        let entry = build_default_key_target_entry(num_sectors, &params);
        let mut load_buf = vec![0u8; DM_IOCTL_SIZE + entry.len()];
        init_dm_buf(&mut load_buf, USERDATA_DM_NAME, 0, 1);
        load_buf[DM_IOCTL_SIZE..].copy_from_slice(&entry);

        let load_rc = unsafe { libc::ioctl(fd, DM_TABLE_LOAD as _, load_buf.as_mut_ptr()) };
        // Scrub key hex from load buffer immediately
        load_buf.zeroize();
        if load_rc != 0 {
            let err = std::io::Error::last_os_error();
            let _ = remove_dm_device(USERDATA_DM_NAME);
            bail!("DM_TABLE_LOAD(default-key) 失败: {err}");
        }

        init_dm_buf(&mut hdr, USERDATA_DM_NAME, 0, 0);
        let res_rc = unsafe { libc::ioctl(fd, DM_DEV_SUSPEND as _, hdr.as_mut_ptr()) };
        if res_rc != 0 {
            let err = std::io::Error::last_os_error();
            let _ = remove_dm_device(USERDATA_DM_NAME);
            bail!("DM_DEV_SUSPEND/resume({USERDATA_DM_NAME}) 失败: {err}");
        }
    }

    let dm_dev = read_u64_le(&hdr, 40);
    let dm_minor = libc::minor(dm_dev as libc::dev_t);
    let _ = ensure_block_node(&format!("/dev/block/dm-{dm_minor}"), dm_dev);
    ensure_block_node(&mapper_path, dm_dev)?;
    fbe_dm_log(&format!(
        "mapped {backing_dev} ({num_sectors} sectors, cipher={}, wrapped={}) -> {mapper_path} (dm-{dm_minor})",
        spec.cipher, spec.wrappedkey_v0
    ));
    Ok(mapper_path)
}

/// Remove the `dm-default-key` userdata mapping (called before Fastbootd or Format Data).
pub fn unmap_userdata_default_key() -> bool {
    if Path::new(&format!("/dev/block/mapper/{USERDATA_DM_NAME}")).exists() {
        remove_dm_device(USERDATA_DM_NAME)
    } else {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_key_target_string_and_alignment() {
        let spec = DefaultKeyTargetSpec::from_fstab_cipher("aes-256-xts", true);
        let key = [0xABu8; 32];
        let params = spec.format_target_params(259, 42, &key);
        assert!(params.starts_with("aes-xts-plain64 "));
        assert!(params.contains(&"ab".repeat(32)));
        assert!(params.ends_with(" 0 259:42 0 4 allow_discards sector_size:4096 iv_large_sectors wrappedkey_v0"));

        let entry = build_default_key_target_entry(1048576, &params);
        assert_eq!(entry.len() % 8, 0);
        assert_eq!(&entry[24..35], b"default-key");
        assert_eq!(entry[35], 0);
        assert_eq!(u64::from_le_bytes(entry[8..16].try_into().unwrap()), 1048576);
    }
}
