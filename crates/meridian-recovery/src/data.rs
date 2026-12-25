//! File-level Data snapshots. PAX RHT.security.selinux matches AOSP toybox
//! toys/posix/tar.c --selinux. Never follow an archive path through a symlink.
use anyhow::{bail, ensure, Context, Result};
use flate2::read::MultiGzDecoder;
use std::collections::HashSet;
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{lchown, symlink, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const LABEL: &str = "security.selinux";
const PAX: &str = "RHT.security.selinux";
const STAGE_PREFIX: &str = ".meridian-restore-old-";
const SPACE_HEADROOM_BYTES: u64 = 16 * 1024 * 1024;

fn is_fscrypt_key_errno(errno: Option<i32>) -> bool {
    matches!(
        errno,
        Some(libc::ENOKEY | libc::EKEYEXPIRED | libc::EKEYREVOKED | libc::EKEYREJECTED)
    )
}

/// Probe an Android FBE directory via the kernel fscrypt driver: creating a temporary file
/// or opening an existing file in a locked CE directory returns `ENOKEY` (126).
fn probe_dir_unlocked(dir: &Path, require_writable: bool) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let probe = dir.join(format!(".meridian-fbe-probe-{}", std::process::id()));
    match File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&probe)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
        }
        Err(e) if is_fscrypt_key_errno(e.raw_os_error()) => {
            bail!(
                "Data 处于 FBE 加密锁定状态（{} 无法解密，errno={}），已中止操作",
                dir.display(),
                e.raw_os_error().unwrap_or(0)
            );
        }
        Err(e) if e.raw_os_error() == Some(libc::EROFS) && !require_writable => {
            // Read-only mount during backup: fall back to probing an existing regular file.
            if let Ok(entries) = fs::read_dir(dir) {
                for ent in entries.flatten().take(32) {
                    let p = ent.path();
                    if p.symlink_metadata().is_ok_and(|m| m.is_file()) {
                        if let Err(oe) = File::open(&p) {
                            if is_fscrypt_key_errno(oe.raw_os_error()) {
                                bail!(
                                    "Data 处于 FBE 加密锁定状态（{} 无法读取），已中止操作",
                                    p.display()
                                );
                            }
                        }
                        break;
                    }
                }
            }
        }
        Err(e) if require_writable => {
            return Err(e).with_context(|| format!("Data 目录不可写: {}", dir.display()));
        }
        Err(_) => {}
    }
    Ok(())
}

/// Verify `/data` is mounted and actually decrypted (not FBE-locked where top-level
/// `/data/media/0` and `/data/system` still exist as plaintext directories).
pub fn ready(require_writable: bool) -> Result<()> {
    let mounts = fs::read_to_string("/proc/mounts")?;
    ensure!(
        mounts
            .lines()
            .any(|l| l.split_whitespace().nth(1) == Some("/data")),
        "请先挂载 Data"
    );
    ensure!(
        Path::new("/data/media/0").is_dir() && Path::new("/data/system").is_dir(),
        "无法确认 Data 已解密，已停止"
    );
    // Probe CE-encrypted directories when FBE metadata is present (or always probe media/0 & system_ce/0).
    probe_dir_unlocked(Path::new("/data/media/0"), require_writable)?;
    for ce_dir in [
        Path::new("/data/system_ce/0"),
        Path::new("/data/user/0"),
        Path::new("/data/misc_ce/0"),
    ] {
        probe_dir_unlocked(ce_dir, require_writable)?;
    }
    Ok(())
}

/// Non-following `lgetxattr` wrapper so symlinks never leak or fail on their target's label.
fn lget_selinux(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
    let cname = CString::new(LABEL).unwrap();
    let sz = unsafe { libc::lgetxattr(cpath.as_ptr(), cname.as_ptr(), std::ptr::null_mut(), 0) };
    if sz < 0 {
        let err = io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::ENODATA | libc::ENOTSUP)) {
            return Ok(None);
        }
        return Err(err);
    }
    let mut buf = vec![0u8; sz as usize];
    let n = unsafe {
        libc::lgetxattr(
            cpath.as_ptr(),
            cname.as_ptr(),
            buf.as_mut_ptr() as *mut libc::c_void,
            buf.len(),
        )
    };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    buf.truncate(n as usize);
    Ok(Some(buf))
}

/// Non-following `lsetxattr` wrapper so restoring a symlink never modifies its target's label.
fn lset_selinux(path: &Path, val: &[u8]) -> io::Result<()> {
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
    let cname = CString::new(LABEL).unwrap();
    let rc = unsafe {
        libc::lsetxattr(
            cpath.as_ptr(),
            cname.as_ptr(),
            val.as_ptr() as *const libc::c_void,
            val.len(),
            0,
        )
    };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn available_bytes(path: &Path) -> Result<u64> {
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| anyhow::anyhow!("路径包含非法字符"))?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut st) };
    ensure!(rc == 0, "无法读取目标分区剩余空间");
    Ok((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

fn excluded(path: &Path) -> bool {
    path.starts_with("media")
        || path.starts_with("lost+found")
        || path
            .components()
            .next()
            .and_then(|c| c.as_os_str().to_str())
            .is_some_and(|s| s.starts_with(STAGE_PREFIX))
        || path.components().any(|p| {
            matches!(
                p.as_os_str().to_str(),
                Some("cache" | "Cache" | "code_cache" | "dalvik-cache" | "resource-cache")
            )
        })
}

fn report(errors: usize, count: usize, line: &mut dyn FnMut(&str)) {
    line(&format!("[Data] 处理 {count} 项"));
    if errors > 0 {
        line(&format!(
            "[警告] {errors} 项 SELinux 标签未能保留，请核对上下文"
        ));
    }
}

pub fn pack(root: &Path, writer: &mut dyn Write, line: &mut dyn FnMut(&str)) -> Result<()> {
    let mut tar = tar::Builder::new(writer);
    tar.follow_symlinks(false);
    tar.sparse(false);
    let device = root.metadata()?.dev();
    let mut dirs = vec![root.to_owned()];
    let mut visited = HashSet::new();
    let (mut errors, mut count) = (0, 0);
    while let Some(dir) = dirs.pop() {
        let meta = dir.symlink_metadata()?;
        ensure!(
            meta.is_dir() && meta.dev() == device,
            "Data 目录在备份期间发生变化"
        );
        if !visited.insert(meta.ino()) {
            continue;
        }
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            let relative = path.strip_prefix(root)?;
            if excluded(relative) {
                continue;
            }
            let m = path.symlink_metadata()?;
            if m.dev() != device || !(m.is_file() || m.is_symlink() || m.is_dir()) {
                continue;
            }
            match lget_selinux(&path) {
                Ok(Some(bytes)) => {
                    let value = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
                    tar.append_pax_extensions([(PAX, value)])?;
                }
                Ok(None) => {}
                Err(_) => errors += 1,
            }
            tar.append_path_with_name(&path, relative)
                .with_context(|| format!("归档失败: {}", relative.display()))?;
            if m.is_dir() {
                dirs.push(path);
            }
            count += 1;
            if count % 5000 == 0 {
                line(&format!("[Data] 已归档 {count} 项"));
            }
        }
    }
    ensure!(count > 0, "Data 内容为空");
    tar.finish()?;
    report(errors, count, line);
    Ok(())
}

fn checked_path(root: &Path, rel: &Path, device: u64) -> Result<PathBuf> {
    ensure!(
        !rel.as_os_str().is_empty()
            && rel.components().all(|c| matches!(c, Component::Normal(_)))
            && !excluded(rel),
        "Data 路径无效或属于排除目录: {}",
        rel.display()
    );
    let mut path = root.to_owned();
    for part in rel.components() {
        path.push(part);
        match path.symlink_metadata() {
            Ok(m) => {
                ensure!(m.dev() == device, "拒绝跨挂载点恢复");
                ensure!(path == root.join(rel) || m.is_dir(), "父路径不是普通目录");
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(path)
}

struct Attributes {
    uid: u32,
    gid: u32,
    mode: u32,
    mtime: u64,
    label: Option<Vec<u8>>,
}

impl Attributes {
    fn apply(&self, path: &Path, link: bool, errors: &mut usize) -> Result<()> {
        lchown(path, Some(self.uid), Some(self.gid))?;
        if !link {
            fs::set_permissions(path, fs::Permissions::from_mode(self.mode & 0o7777))?;
            if let Some(time) = UNIX_EPOCH.checked_add(Duration::from_secs(self.mtime)) {
                File::open(path)?.set_modified(time)?;
            }
        }
        if let Some(label) = &self.label {
            if lset_selinux(path, label).is_err() {
                *errors += 1;
            }
        }
        Ok(())
    }
}

fn is_preserved_top_entry(name: &std::ffi::OsStr, stage_name: &std::ffi::OsStr) -> bool {
    name == "media"
        || name == "lost+found"
        || name == stage_name
        || name
            .to_str()
            .is_some_and(|s| s.starts_with(STAGE_PREFIX))
}

/// Move all non-media top-level entries of `root` into `stage_dir` (O(1) same-FS rename)
/// so old SQLite `-wal`/`-shm` or stale app files never mix with the restored snapshot.
fn stage_existing_entries(root: &Path, stage_dir: &Path, device: u64) -> Result<Vec<std::ffi::OsString>> {
    fs::create_dir(stage_dir)?;
    let stage_name = stage_dir.file_name().unwrap_or_default();
    let mut moved = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if is_preserved_top_entry(&name, stage_name) {
            continue;
        }
        let src = entry.path();
        let meta = src.symlink_metadata()?;
        if meta.dev() != device {
            // Never disturb nested mount points
            continue;
        }
        let dst = stage_dir.join(&name);
        if let Err(e) = fs::rename(&src, &dst) {
            // Roll back already-moved entries before returning error
            for prev in moved.into_iter().rev() {
                let _ = fs::rename(stage_dir.join(&prev), root.join(&prev));
            }
            let _ = fs::remove_dir(stage_dir);
            return Err(e).with_context(|| format!("暂存旧目录失败: {}", src.display()));
        }
        moved.push(name);
    }
    Ok(moved)
}

/// Roll back a failed restore by removing newly-written non-media entries and moving
/// every staged original entry back into `root`.
fn rollback_staged_entries(root: &Path, stage_dir: &Path, moved: &[std::ffi::OsString], device: u64) {
    let stage_name = stage_dir.file_name().unwrap_or_default();
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if is_preserved_top_entry(&name, stage_name) {
                continue;
            }
            let p = entry.path();
            if let Ok(m) = p.symlink_metadata() {
                if m.dev() != device {
                    continue;
                }
                if m.is_dir() {
                    let _ = fs::remove_dir_all(&p);
                } else {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }
    for name in moved.iter().rev() {
        let _ = fs::rename(stage_dir.join(name), root.join(name));
    }
    let _ = fs::remove_dir(stage_dir);
}

/// Preflight (`apply == false`) validates the archive and checks free space;
/// Apply (`apply == true`) stages existing non-media `/data` entries for atomic rollback,
/// unpacks cleanly, syncs, and removes the staged old data only on full success.
pub fn restore(
    root: &Path,
    source: &Path,
    gz: bool,
    apply: bool,
    line: &mut dyn FnMut(&str),
) -> Result<()> {
    let required = {
        let file = BufReader::new(File::open(source)?);
        if gz {
            unpack(root, MultiGzDecoder::new(file), false, line)?
        } else {
            unpack(root, file, false, line)?
        }
    };
    let avail = available_bytes(root)?;
    let need = required.saturating_add(SPACE_HEADROOM_BYTES);
    ensure!(
        avail >= need,
        "Data 剩余空间不足以安全回滚恢复（需 {:.1} MB，可用 {:.1} MB）；请先清理空间或清除 Data 后重试",
        need as f64 / 1_048_576.0,
        avail as f64 / 1_048_576.0
    );
    if !apply {
        return Ok(());
    }

    let device = root.metadata()?.dev();
    let stage_dir = root.join(format!("{STAGE_PREFIX}{}", std::process::id()));
    line("[Data] 正在暂存原有 Data（保留 /data/media）以支持失败自动回滚…");
    let moved = stage_existing_entries(root, &stage_dir, device)?;

    let res = (|| -> Result<u64> {
        let file = BufReader::new(File::open(source)?);
        if gz {
            unpack(root, MultiGzDecoder::new(file), true, line)
        } else {
            unpack(root, file, true, line)
        }
    })();

    match res {
        Ok(_) => {
            unsafe { libc::sync() };
            line("[Data] 恢复成功，正在清理旧数据暂存区…");
            let _ = fs::remove_dir_all(&stage_dir);
            unsafe { libc::sync() };
            Ok(())
        }
        Err(e) => {
            line(&format!("[Data] 恢复中途出错 ({e})，正在回滚原有 Data…"));
            rollback_staged_entries(root, &stage_dir, &moved, device);
            unsafe { libc::sync() };
            Err(e.context("Data 恢复失败，已自动回滚至恢复前状态"))
        }
    }
}

fn unpack(root: &Path, src: impl Read, apply: bool, line: &mut dyn FnMut(&str)) -> Result<u64> {
    let device = root.metadata()?.dev();
    let mut archive = tar::Archive::new(src);
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let (mut count, mut errors) = (0usize, 0usize);
    let mut total_bytes = 0u64;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let rel = entry.path()?.into_owned();
        let path = checked_path(root, &rel, device)?;
        let kind = entry.header().entry_type();
        ensure!(
            kind.is_file() || kind.is_dir() || kind.is_symlink(),
            "不支持的 Data 条目"
        );
        if let Some(parent) = rel.parent().filter(|p| !p.as_os_str().is_empty()) {
            ensure!(seen.contains(parent), "Data 归档父目录无效");
        }
        if kind.is_dir() {
            ensure!(seen.insert(rel.clone()), "重复的目录");
        } else {
            ensure!(!seen.contains(&rel), "拒绝覆盖目录");
        }
        let mut attrs = Attributes {
            uid: entry.header().uid()?.try_into()?,
            gid: entry.header().gid()?.try_into()?,
            mode: entry.header().mode()?,
            mtime: entry.header().mtime()?,
            label: None,
        };
        if let Some(extensions) = entry.pax_extensions()? {
            for pair in extensions {
                let pair = pair?;
                if pair.key()? == PAX {
                    let mut value = pair.value_bytes().to_vec();
                    value.push(0);
                    attrs.label = Some(value);
                }
            }
        }
        let target = if kind.is_symlink() {
            Some(entry.link_name()?.context("缺少符号链接目标")?.into_owned())
        } else {
            None
        };
        if kind.is_file() {
            let rounded = (entry.size().saturating_add(4095) / 4096) * 4096;
            total_bytes = total_bytes.saturating_add(rounded);
        }
        count += 1;
        if !apply {
            let len = entry.size();
            ensure!(
                io::copy(&mut entry, &mut io::sink())? == len,
                "Data 条目截断"
            );
            continue;
        }
        if kind.is_dir() {
            if !path.try_exists()? {
                fs::create_dir(&path)?;
            }
            dirs.push((path, attrs));
        } else {
            let temp =
                path.with_file_name(format!(".meridian-restore-{}-{count}", std::process::id()));
            let mut file = if let Some(target) = target {
                symlink(target, &temp)?;
                None
            } else {
                Some(
                    File::options()
                        .create_new(true)
                        .write(true)
                        .mode(0o600)
                        .open(&temp)?,
                )
            };
            let result: Result<()> = (|| {
                if let Some(dst) = file.as_mut() {
                    let len = entry.size();
                    ensure!(io::copy(&mut entry, dst)? == len, "Data 条目截断");
                }
                attrs.apply(&temp, kind.is_symlink(), &mut errors)?;
                fs::rename(&temp, &path)?;
                Ok(())
            })();
            if result.is_err() {
                let _ = fs::remove_file(&temp);
            }
            result?;
        }
        if count % 5000 == 0 {
            line(&format!("[Data] 已恢复 {count} 项"));
        }
    }
    ensure!(count > 0, "Data 归档为空");
    // Consume the trailer so the gzip CRC is checked during preflight as well.
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    for (path, attrs) in dirs.into_iter().rev() {
        attrs.apply(&path, false, &mut errors)?;
    }
    if apply {
        report(errors, count, line);
    }
    Ok(total_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_roundtrip_exclusions_owner_mode_and_symlink() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-data-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let src = dir.join("src");
        let dst = dir.join("dst");
        fs::create_dir_all(src.join("user/0/example/cache"))?;
        fs::create_dir_all(src.join("media/0"))?;
        fs::create_dir_all(dst.join("media/0"))?;
        // Stale file & SQLite WAL in dst must be cleaned by clean-then-restore, while media survives!
        fs::write(dst.join("media/0/photo.jpg"), b"keep-me")?;
        fs::create_dir_all(dst.join("user/0/example"))?;
        fs::write(dst.join("user/0/example/app.db-wal"), b"stale-wal")?;
        fs::write(src.join("user/0/example/cache/skip"), b"cache")?;
        fs::write(src.join("media/0/skip"), b"media")?;
        let rel = "user/0/example/test";
        fs::write(src.join(rel), b"hello")?;
        fs::set_permissions(src.join(rel), fs::Permissions::from_mode(0o640))?;
        symlink("test", src.join("user/0/example/link"))?;

        let gzip = dir.join("data.tar.gz");
        crate::archive::write_backup(&gzip, true, None, |out| pack(&src, out, &mut |_| {}))?;
        restore(&dst, &gzip, true, false, &mut |_| {})?;
        // Preflight must not disturb existing dst files
        assert!(dst.join("user/0/example/app.db-wal").exists());

        restore(&dst, &gzip, true, true, &mut |_| {})?;
        // Stale WAL removed, media preserved, restored content & perms intact
        assert!(!dst.join("user/0/example/app.db-wal").exists());
        assert_eq!(fs::read(dst.join("media/0/photo.jpg"))?, b"keep-me");
        assert!(!dst.join("user/0/example/cache").exists());
        assert_eq!(fs::read(dst.join("user/0/example/link"))?, b"hello");
        let a = src.join(rel).metadata()?;
        let b = dst.join(rel).metadata()?;
        assert_eq!((a.mode(), a.uid(), a.gid()), (b.mode(), b.uid(), b.gid()));

        // Corrupted archive must fail during preflight without altering dst
        let mut broken = fs::read(&gzip)?;
        broken.pop();
        fs::write(&gzip, broken)?;
        assert!(restore(&dst, &gzip, true, true, &mut |_| {}).is_err());
        assert_eq!(fs::read(dst.join(rel))?, b"hello");
        assert_eq!(fs::read(dst.join("media/0/photo.jpg"))?, b"keep-me");

        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn rollback_restores_original_data_on_failure() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-data-rb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("root");
        fs::create_dir_all(root.join("system"))?;
        fs::create_dir_all(root.join("media/0"))?;
        fs::write(root.join("system/packages.xml"), b"original-state")?;
        fs::write(root.join("media/0/keep"), b"media-ok")?;

        let device = root.metadata()?.dev();
        let stage = root.join(format!("{STAGE_PREFIX}test"));
        let moved = stage_existing_entries(&root, &stage, device)?;
        assert!(!root.join("system").exists());
        assert!(root.join("media/0/keep").exists());

        // Simulate partial failed write
        fs::create_dir_all(root.join("system"))?;
        fs::write(root.join("system/partial"), b"half")?;

        rollback_staged_entries(&root, &stage, &moved, device);
        assert_eq!(fs::read(root.join("system/packages.xml"))?, b"original-state");
        assert!(!root.join("system/partial").exists());
        assert_eq!(fs::read(root.join("media/0/keep"))?, b"media-ok");
        assert!(!stage.exists());

        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn fscrypt_key_errnos_detected() {
        assert!(is_fscrypt_key_errno(Some(libc::ENOKEY)));
        assert!(is_fscrypt_key_errno(Some(libc::EKEYREVOKED)));
        assert!(!is_fscrypt_key_errno(Some(libc::EACCES)));
        assert!(!is_fscrypt_key_errno(None));
    }

    #[test]
    fn refuse_escape_media_and_symlink_parent() -> Result<()> {
        let root = std::env::temp_dir().join(format!("meridian-data-check-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root)?;
        symlink("/", root.join("redirect"))?;
        for path in [
            "../a",
            "/etc/file",
            "media/0",
            "redirect/test",
            "user/0/app/code_cache/x",
        ] {
            assert!(checked_path(&root, Path::new(path), root.metadata()?.dev()).is_err());
        }
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn toybox_selinux_pax_encoding() -> Result<()> {
        let mut buf = Vec::new();
        let mut builder = tar::Builder::new(&mut buf);
        builder.append_pax_extensions([(PAX, b"u:object_r:system_data_file:s0".as_slice())])?;
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        builder.append_data(&mut header, "test", io::empty())?;
        builder.finish()?;
        drop(builder);
        let mut archive = tar::Archive::new(&buf[..]);
        let mut entry = archive.entries()?.next().unwrap()?;
        let pair = entry.pax_extensions()?.unwrap().next().unwrap()?;
        assert_eq!(pair.key()?, "RHT.security.selinux");
        assert_eq!(pair.value()?, "u:object_r:system_data_file:s0");
        Ok(())
    }
}
