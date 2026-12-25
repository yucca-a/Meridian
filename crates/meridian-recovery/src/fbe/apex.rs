//! Clean-room Android 14–17 APEX container mounter for Recovery HAL reuse.
//!
//! Android 14–17 native services (`servicemanager`, `KeyMint`, `Weaver`, `Gatekeeper`) depend
//! on `/apex/com.android.runtime/bin/linker64`, `bionic/libc.so`, `com.android.vndk.*`, and
//! `com.android.i18n`. This module mounts essential APEXes from `/system_root/system/apex`
//! (both flattened directories via bind-mount and `.apex` ZIP-wrapped `apex_payload.img`
//! images via Linux `LOOP_CTL_GET_FREE` + `LOOP_SET_FD` + `LOOP_SET_STATUS64`) and cleanly
//! tears down every mount and loop device on `Drop` so `super` stays free for Fastbootd.

use anyhow::{bail, ensure, Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::lp_dm;

// Linux UAPI loop ioctl codes (`uapi/linux/loop.h`)
pub const LOOP_SET_FD: libc::c_ulong = 0x4C00;
pub const LOOP_CLR_FD: libc::c_ulong = 0x4C01;
pub const LOOP_SET_STATUS64: libc::c_ulong = 0x4C04;
pub const LOOP_CTL_GET_FREE: libc::c_ulong = 0x4C82;
pub const LO_FLAGS_READ_ONLY: u32 = 1;
pub const LO_FLAGS_AUTOCLEAR: u32 = 4;

const ZIP_EOCD_SIG: u32 = 0x0605_4B50;
const ZIP_CD_SIG: u32 = 0x0201_4B50;
const ZIP_LFH_SIG: u32 = 0x0403_4B50;

/// Exact Linux `struct loop_info64` (232 bytes on Linux aarch64/x86_64).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LoopInfo64 {
    pub lo_device: u64,
    pub lo_inode: u64,
    pub lo_rdevice: u64,
    pub lo_offset: u64,
    pub lo_sizelimit: u64,
    pub lo_number: u32,
    pub lo_encrypt_type: u32,
    pub lo_encrypt_key_size: u32,
    pub lo_flags: u32,
    pub lo_file_name: [u8; 64],
    pub lo_crypt_name: [u8; 64],
    pub lo_encrypt_key: [u8; 32],
    pub lo_init: [u64; 2],
}

impl Default for LoopInfo64 {
    fn default() -> Self {
        Self {
            lo_device: 0,
            lo_inode: 0,
            lo_rdevice: 0,
            lo_offset: 0,
            lo_sizelimit: 0,
            lo_number: 0,
            lo_encrypt_type: 0,
            lo_encrypt_key_size: 0,
            lo_flags: 0,
            lo_file_name: [0; 64],
            lo_crypt_name: [0; 64],
            lo_encrypt_key: [0; 32],
            lo_init: [0; 2],
        }
    }
}

/// Byte span of an uncompressed `apex_payload.img` inside a `.apex` ZIP container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApexPayloadSpan {
    pub data_offset: u64,
    pub data_size: u64,
}

fn apex_log(msg: &str) {
    let line = format!("[meridian] apex: {msg}\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open("/tmp/meridian.log") {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Locate the uncompressed (`STORED`) `apex_payload.img` byte offset & length inside a `.apex` ZIP.
pub fn find_apex_payload_span(apex_path: &Path) -> Result<ApexPayloadSpan> {
    let mut f = File::open(apex_path)
        .with_context(|| format!("打开 APEX 文件失败: {}", apex_path.display()))?;
    let file_len = f.seek(SeekFrom::End(0))?;
    ensure!(file_len >= 22, "APEX 文件过短");

    let tail_len = file_len.min(65557) as usize;
    f.seek(SeekFrom::Start(file_len - tail_len as u64))?;
    let mut tail = vec![0u8; tail_len];
    f.read_exact(&mut tail)?;

    let eocd_rel = (0..=tail_len - 22)
        .rev()
        .find(|&i| u32::from_le_bytes(tail[i..i + 4].try_into().unwrap()) == ZIP_EOCD_SIG)
        .ok_or_else(|| anyhow::anyhow!("APEX 中未找到 ZIP EOCD"))?;

    let cd_entries = u16::from_le_bytes(tail[eocd_rel + 10..eocd_rel + 12].try_into().unwrap()) as usize;
    let cd_size = u32::from_le_bytes(tail[eocd_rel + 12..eocd_rel + 16].try_into().unwrap()) as usize;
    let cd_offset = u32::from_le_bytes(tail[eocd_rel + 16..eocd_rel + 20].try_into().unwrap()) as u64;
    ensure!(cd_offset + cd_size as u64 <= file_len, "APEX ZIP 中央目录越界");

    let mut cd = vec![0u8; cd_size];
    f.seek(SeekFrom::Start(cd_offset))?;
    f.read_exact(&mut cd)?;

    let mut pos = 0usize;
    for _ in 0..cd_entries {
        if pos + 46 > cd.len() {
            break;
        }
        if u32::from_le_bytes(cd[pos..pos + 4].try_into().unwrap()) != ZIP_CD_SIG {
            break;
        }
        let method = u16::from_le_bytes(cd[pos + 10..pos + 12].try_into().unwrap());
        let comp_size = u32::from_le_bytes(cd[pos + 20..pos + 24].try_into().unwrap()) as u64;
        let name_len = u16::from_le_bytes(cd[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(cd[pos + 30..pos + 32].try_into().unwrap()) as usize;
        let comment_len = u16::from_le_bytes(cd[pos + 32..pos + 34].try_into().unwrap()) as usize;
        let lfh_off = u32::from_le_bytes(cd[pos + 42..pos + 46].try_into().unwrap()) as u64;

        let name_end = (pos + 46 + name_len).min(cd.len());
        let name = String::from_utf8_lossy(&cd[pos + 46..name_end]);
        if name == "apex_payload.img" {
            ensure!(method == 0, "apex_payload.img 非 STORED 格式 (method={method})");
            let mut lfh = [0u8; 30];
            f.seek(SeekFrom::Start(lfh_off))?;
            f.read_exact(&mut lfh)?;
            ensure!(
                u32::from_le_bytes(lfh[0..4].try_into().unwrap()) == ZIP_LFH_SIG,
                "APEX 本地文件头魔数无效"
            );
            let lfh_name_len = u16::from_le_bytes(lfh[26..28].try_into().unwrap()) as u64;
            let lfh_extra_len = u16::from_le_bytes(lfh[28..30].try_into().unwrap()) as u64;
            let data_offset = lfh_off + 30 + lfh_name_len + lfh_extra_len;
            ensure!(data_offset + comp_size <= file_len, "apex_payload.img 范围越界");
            return Ok(ApexPayloadSpan {
                data_offset,
                data_size: comp_size,
            });
        }
        pos += 46 + name_len + extra_len + comment_len;
    }
    bail!("APEX 中未找到 apex_payload.img: {}", apex_path.display());
}

/// Normalize an APEX filename or directory name to its canonical mount name under `/apex/`.
/// e.g. `com.android.runtime.apex` -> `com.android.runtime`, `com.android.vndk.v34.apex` -> `com.android.vndk.v34`.
pub fn canonical_apex_name(file_name: &str) -> Option<String> {
    let base = file_name
        .strip_suffix(".apex")
        .or_else(|| file_name.strip_suffix(".capex"))
        .unwrap_or(file_name);
    let essential = [
        "com.android.runtime",
        "com.android.vndk",
        "com.android.i18n",
        "com.android.tzdata",
        "com.android.conscrypt",
        "com.android.os.statsd",
    ];
    if essential.iter().any(|p| base == *p || base.starts_with(&format!("{p}."))) {
        Some(base.to_string())
    } else {
        None
    }
}

/// Tracks mounted `/apex/*` directories and loop devices for deterministic teardown.
pub struct MountedApexSession {
    pub mounted_paths: Vec<PathBuf>,
    loop_devs: Vec<PathBuf>,
}

impl MountedApexSession {
    pub fn empty() -> Self {
        Self {
            mounted_paths: Vec::new(),
            loop_devs: Vec::new(),
        }
    }

    /// Discover and mount essential runtime/VNDK/i18n APEXes from mounted `system` / `system_ext`.
    pub fn mount_essential() -> Self {
        let mut sess = Self::empty();
        let _ = fs::create_dir_all("/apex");

        let search_dirs = [
            Path::new("/system_root/system/apex"),
            Path::new("/system/apex"),
            Path::new("/system_ext/apex"),
            Path::new("/vendor/apex"),
        ];

        for dir in search_dirs {
            let Ok(rd) = fs::read_dir(dir) else {
                continue;
            };
            let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            entries.sort();
            for entry in entries {
                let Some(fname) = entry.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let Some(apex_name) = canonical_apex_name(fname) else {
                    continue;
                };
                let target = PathBuf::from(format!("/apex/{apex_name}"));
                if target.join("lib64").is_dir() || lp_dm::is_mounted(&target.to_string_lossy()) {
                    continue;
                }
                let _ = fs::create_dir_all(&target);

                if entry.is_dir() {
                    if Command::new("mount")
                        .args(["--bind", &entry.to_string_lossy(), &target.to_string_lossy()])
                        .status()
                        .is_ok_and(|s| s.success())
                    {
                        apex_log(&format!("bind-mounted flattened APEX {} -> {}", entry.display(), target.display()));
                        sess.mounted_paths.push(target);
                    }
                } else if fname.ends_with(".apex") {
                    match Self::mount_zip_apex(&entry, &target) {
                        Ok(loop_path) => {
                            apex_log(&format!(
                                "mounted .apex {} via {} -> {}",
                                entry.display(),
                                loop_path.display(),
                                target.display()
                            ));
                            sess.mounted_paths.push(target);
                            sess.loop_devs.push(loop_path);
                        }
                        Err(e) => {
                            apex_log(&format!("warn: failed to mount {}: {e}", entry.display()));
                        }
                    }
                }
            }
        }
        sess
    }

    fn mount_zip_apex(apex_path: &Path, mount_point: &Path) -> Result<PathBuf> {
        let span = find_apex_payload_span(apex_path)?;
        let ctl = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/loop-control")
            .context("打开 /dev/loop-control 失败")?;
        let loop_num = unsafe { libc::ioctl(ctl.as_raw_fd(), LOOP_CTL_GET_FREE as _) };
        ensure!(loop_num >= 0, "LOOP_CTL_GET_FREE 失败");

        let loop_path = [
            format!("/dev/block/loop{loop_num}"),
            format!("/dev/loop{loop_num}"),
        ]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .unwrap_or_else(|| format!("/dev/block/loop{loop_num}"));

        let loop_file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&loop_path)
            .with_context(|| format!("打开 loop 设备失败: {loop_path}"))?;
        let backing = File::open(apex_path)?;

        let rc_fd = unsafe { libc::ioctl(loop_file.as_raw_fd(), LOOP_SET_FD as _, backing.as_raw_fd()) };
        ensure!(rc_fd == 0, "LOOP_SET_FD({loop_path}) 失败: {}", std::io::Error::last_os_error());

        let mut info = LoopInfo64 {
            lo_offset: span.data_offset,
            lo_sizelimit: span.data_size,
            lo_flags: LO_FLAGS_READ_ONLY | LO_FLAGS_AUTOCLEAR,
            ..Default::default()
        };
        let name_bytes = apex_path.to_string_lossy();
        let copy_n = name_bytes.len().min(63);
        info.lo_file_name[..copy_n].copy_from_slice(&name_bytes.as_bytes()[..copy_n]);

        let rc_st = unsafe {
            libc::ioctl(
                loop_file.as_raw_fd(),
                LOOP_SET_STATUS64 as _,
                &info as *const LoopInfo64,
            )
        };
        if rc_st != 0 {
            let err = std::io::Error::last_os_error();
            unsafe {
                let _ = libc::ioctl(loop_file.as_raw_fd(), LOOP_CLR_FD as _, 0);
            }
            bail!("LOOP_SET_STATUS64({loop_path}) 失败: {err}");
        }

        if lp_dm::mount_ro(&loop_path, &mount_point.to_string_lossy()) {
            Ok(PathBuf::from(loop_path))
        } else {
            unsafe {
                let _ = libc::ioctl(loop_file.as_raw_fd(), LOOP_CLR_FD as _, 0);
            }
            bail!("挂载 APEX loop 镜像失败: {loop_path} -> {}", mount_point.display());
        }
    }

    /// Unmount every mounted APEX and detach its loop device in reverse order.
    pub fn teardown(&mut self) {
        while let Some(mp) = self.mounted_paths.pop() {
            let s = mp.to_string_lossy().to_string();
            let _ = Command::new("umount").arg(&s).status();
            apex_log(&format!("unmounted APEX {s}"));
        }
        while let Some(lp) = self.loop_devs.pop() {
            if let Ok(f) = OpenOptions::new().read(true).write(true).open(&lp) {
                unsafe {
                    let _ = libc::ioctl(f.as_raw_fd(), LOOP_CLR_FD as _, 0);
                }
            }
        }
    }
}

impl Drop for MountedApexSession {
    fn drop(&mut self) {
        self.teardown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn loop_info64_matches_linux_uapi_size() {
        assert_eq!(size_of::<LoopInfo64>(), 232);
    }

    #[test]
    fn canonical_apex_name_filters_essential_packages() {
        assert_eq!(
            canonical_apex_name("com.android.runtime.apex").as_deref(),
            Some("com.android.runtime")
        );
        assert_eq!(
            canonical_apex_name("com.android.vndk.v34.apex").as_deref(),
            Some("com.android.vndk.v34")
        );
        assert_eq!(canonical_apex_name("com.android.media.apex"), None);
    }

    #[test]
    fn find_apex_payload_span_parses_stored_zip_offset() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-apex-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        let apex = dir.join("com.android.runtime.apex");

        let payload = vec![0x5Au8; 4096];
        {
            let f = File::create(&apex)?;
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zw.start_file("apex_manifest.pb", opts)?;
            zw.write_all(b"manifest")?;
            zw.start_file("apex_payload.img", opts)?;
            zw.write_all(&payload)?;
            zw.finish()?;
        }

        let span = find_apex_payload_span(&apex)?;
        assert_eq!(span.data_size, 4096);
        let raw = fs::read(&apex)?;
        let start = span.data_offset as usize;
        assert_eq!(&raw[start..start + 4096], &payload[..]);

        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
