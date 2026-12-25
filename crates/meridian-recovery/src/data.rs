//! File-level Data snapshots. PAX RHT.security.selinux matches AOSP toybox
//! toys/posix/tar.c --selinux. Never follow an archive path through a symlink.
use anyhow::{bail, ensure, Context, Result};
use flate2::read::MultiGzDecoder;
use sha2::Digest;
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
const LEGACY_STAGE_PREFIX: &str = ".meridian-restore-old-";
const SPACE_HEADROOM_BYTES: u64 = 16 * 1024 * 1024;

fn is_fscrypt_key_errno(errno: Option<i32>) -> bool {
    matches!(
        errno,
        Some(libc::ENOKEY | libc::EKEYEXPIRED | libc::EKEYREVOKED | libc::EKEYREJECTED)
    )
}

/// Read-only FBE probe: checks `read_dir` and tries opening an existing regular file
/// without writing any temporary probe file to disk.
fn probe_dir_readable(dir: &Path) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if is_fscrypt_key_errno(e.raw_os_error()) => {
            bail!(
                "Data 处于 FBE 加密锁定状态（{} 无法读取，errno={}），已中止操作",
                dir.display(),
                e.raw_os_error().unwrap_or(0)
            );
        }
        Err(_) => return Ok(()),
    };
    for ent in entries.flatten().take(32) {
        let p = ent.path();
        if p.symlink_metadata().is_ok_and(|m| m.is_file()) {
            if let Err(oe) = File::open(&p) {
                if is_fscrypt_key_errno(oe.raw_os_error()) {
                    bail!(
                        "Data 处于 FBE 加密锁定状态（{} 无法解密读取），已中止操作",
                        p.display()
                    );
                }
            }
            break;
        }
    }
    Ok(())
}

/// Probe an Android FBE directory via the kernel fscrypt driver:
/// - Backup (`require_writable == false`): strictly read-only probe (never creates temp files).
/// - Restore (`require_writable == true`): creates & removes a temp probe to verify unlocked + writable.
fn probe_dir_unlocked(dir: &Path, require_writable: bool) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    if !require_writable {
        return probe_dir_readable(dir);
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
        Err(e) => {
            return Err(e).with_context(|| format!("Data 目录不可写: {}", dir.display()));
        }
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
            .is_some_and(|s| s.starts_with(LEGACY_STAGE_PREFIX))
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

fn is_preserved_top_entry(name: &std::ffi::OsStr) -> bool {
    name == "media" || name == "lost+found"
}

fn is_legacy_stage_entry(name: &std::ffi::OsStr) -> bool {
    name.as_bytes().starts_with(LEGACY_STAGE_PREFIX.as_bytes())
}

fn is_under_wiped_subtree(canon_root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(canon_root) else {
        return false;
    };
    match rel.components().next() {
        None => false,
        Some(Component::Normal(first)) => !is_preserved_top_entry(first),
        Some(_) => true,
    }
}

fn unescape_mountinfo_path(raw: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;

    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let decoded = match &bytes[i + 1..i + 4] {
                b"040" => Some(b' '),
                b"011" => Some(b'\t'),
                b"012" => Some(b'\n'),
                b"134" => Some(b'\\'),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

fn check_nested_mounts(canon_root: &Path, mountinfo: &str) -> Result<()> {
    for line in mountinfo.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Some(raw_mp) = line.split_ascii_whitespace().nth(4) else {
            bail!("无法解析 /proc/self/mountinfo 挂载点条目");
        };
        let mp = unescape_mountinfo_path(raw_mp);
        ensure!(
            !is_under_wiped_subtree(canon_root, &mp),
            "检测到待清理目录内存在嵌套挂载点（含绑定挂载），已中止以防误删: {}",
            mp.display()
        );
    }
    Ok(())
}

fn check_no_legacy_staging(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if is_legacy_stage_entry(&entry.file_name()) {
            bail!(
                "检测到残留的旧恢复暂存目录/文件，已中止以防数据丢失，请先手动处理: {}",
                entry.path().display()
            );
        }
    }
    Ok(())
}

fn check_source_location(canon_root: &Path, source: &Path) -> Result<()> {
    let canon_src = fs::canonicalize(source)
        .with_context(|| format!("无法解析归档路径: {}", source.display()))?;
    ensure!(
        !is_under_wiped_subtree(canon_root, &canon_src),
        "归档文件位于将被清理的目录内，请先移至 /data/media 或外部存储: {}",
        canon_src.display()
    );
    Ok(())
}

fn reclaimable_bytes(root: &Path, device: u64) -> Result<u64> {
    let mut total = 0u64;
    let mut stack = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if is_preserved_top_entry(&name) || is_legacy_stage_entry(&name) {
            continue;
        }
        stack.push(entry.path());
    }
    while let Some(path) = stack.pop() {
        let meta = path.symlink_metadata()?;
        ensure!(meta.dev() == device, "拒绝跨挂载点统计 Data");
        if meta.is_file() {
            if meta.nlink() == 1 {
                total = total.saturating_add(meta.blocks().saturating_mul(512));
            }
        } else if meta.is_dir() {
            for entry in fs::read_dir(&path)? {
                stack.push(entry?.path());
            }
        }
    }
    Ok(total)
}

/// Remove all non-media top-level entries inside `/data` (standard TWRP
/// `Wipe_Data_Without_Wiping_Media` flow), preserving `/data/media`, `lost+found`,
/// and any nested mount points; aborts without deleting if legacy staging exists.
fn wipe_non_media_data(root: &Path, device: u64) -> Result<usize> {
    check_no_legacy_staging(root)?;
    let mut removed = 0usize;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if is_preserved_top_entry(&name) || is_legacy_stage_entry(&name) {
            continue;
        }
        let path = entry.path();
        let meta = path.symlink_metadata()?;
        if meta.dev() != device {
            continue;
        }
        if meta.is_dir() {
            fs::remove_dir_all(&path)
                .with_context(|| format!("清理旧目录失败: {}", path.display()))?;
        } else {
            fs::remove_file(&path)
                .with_context(|| format!("清理旧文件失败: {}", path.display()))?;
        }
        removed += 1;
    }
    Ok(removed)
}

// Hash the exact compressed or plain stream consumed by archive preflight.
struct VerifiedReader<'a> {
    source: &'a mut File,
    sha: sha2::Sha256,
}

impl Read for VerifiedReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.source.read(buf)?;
        self.sha.update(&buf[..n]);
        Ok(n)
    }
}

fn restore_impl(
    root: &Path,
    source: &Path,
    gz: bool,
    apply: bool,
    expected_sha: &str,
    avail_bytes: &mut dyn FnMut(&Path) -> Result<u64>,
    line: &mut dyn FnMut(&str),
) -> Result<()> {
    let canon_root = fs::canonicalize(root)
        .with_context(|| format!("无法解析目标目录: {}", root.display()))?;
    let root_meta = fs::metadata(&canon_root)
        .with_context(|| format!("无法读取目标目录属性: {}", canon_root.display()))?;
    ensure!(
        root_meta.is_dir(),
        "目标路径不是目录: {}",
        canon_root.display()
    );
    let device = root_meta.dev();

    check_no_legacy_staging(&canon_root)?;
    check_source_location(&canon_root, source)?;

    let mut file = File::open(source)
        .with_context(|| format!("无法打开归档文件: {}", source.display()))?;
    ensure!(file.metadata()?.is_file(), "Data 备份不是普通文件");
    let mut verified = VerifiedReader { source: &mut file, sha: sha2::Sha256::new() };
    let required = {
        let reader = BufReader::new(&mut verified);
        if gz {
            unpack(&canon_root, MultiGzDecoder::new(reader), false, line)?
        } else {
            unpack(&canon_root, reader, false, line)?
        }
    };
    ensure!(
        format!("{:x}", verified.sha.finalize()) == expected_sha,
        "Data 归档 SHA-256 校验失败，已中止恢复"
    );
    io::Seek::rewind(&mut file).context("归档文件不支持重置读取位置，无法安全恢复")?;

    let mountinfo = fs::read_to_string("/proc/self/mountinfo")
        .context("无法检查 Data 嵌套挂载点")?;
    check_nested_mounts(&canon_root, &mountinfo)?;
    let need = required.saturating_add(SPACE_HEADROOM_BYTES);
    let avail = avail_bytes(&canon_root)?;
    if avail < need {
        let reclaimable = reclaimable_bytes(&canon_root, device)?;
        let projected = avail.saturating_add(reclaimable);
        ensure!(
            projected >= need,
            "Data 预计可用空间不足（需 {:.1} MB，当前可用 {:.1} MB，预计可释放 {:.1} MB）",
            need as f64 / 1_048_576.0,
            avail as f64 / 1_048_576.0,
            reclaimable as f64 / 1_048_576.0
        );
    }

    if !apply {
        return Ok(());
    }

    line("[Data] 归档校验通过，正在清理旧应用数据（保留 /data/media）…");
    // Refresh after the potentially long space scan, before any removal.
    check_nested_mounts(&canon_root, &fs::read_to_string("/proc/self/mountinfo")?)?;
    let wiped = wipe_non_media_data(&canon_root, device)?;
    line(&format!("[Data] 已清理 {wiped} 个旧顶层目录/文件"));

    let avail_after = avail_bytes(&canon_root)?;
    ensure!(
        avail_after >= need,
        "Data 剩余空间不足（需 {:.1} MB，可用 {:.1} MB）",
        need as f64 / 1_048_576.0,
        avail_after as f64 / 1_048_576.0
    );

    let reader = BufReader::new(&mut file);
    if gz {
        unpack(&canon_root, MultiGzDecoder::new(reader), true, line)?;
    } else {
        unpack(&canon_root, reader, true, line)?;
    }
    unsafe { libc::sync() };
    Ok(())
}

/// Validate the full archive and projected capacity even during the read-only
/// pass. Apply still needs a post-wipe check as block reclamation is an estimate.
pub fn restore(
    root: &Path,
    source: &Path,
    gz: bool,
    apply: bool,
    expected_sha: &str,
    line: &mut dyn FnMut(&str),
) -> Result<()> {
    restore_impl(root, source, gz, apply, expected_sha, &mut available_bytes, line)
}

fn unpack(root: &Path, src: impl Read, apply: bool, line: &mut dyn FnMut(&str)) -> Result<u64> {
    let device = root.metadata()?.dev();
    let mut archive = tar::Archive::new(src);
    let mut dirs = Vec::new();
    let mut seen = std::collections::HashMap::new();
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
        if let Some(parent) = rel.parent() {
            if !parent.as_os_str().is_empty() {
                ensure!(
                    seen.get(parent) == Some(&true),
                    "父路径不是已声明的目录: {}",
                    parent.display()
                );
            }
        }
        ensure!(
            seen.insert(rel.clone(), kind.is_dir()).is_none(),
            "归档包含重复路径: {}",
            rel.display()
        );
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
        let sha = format!("{:x}", sha2::Sha256::digest(fs::read(&gzip)?));
        restore(&dst, &gzip, true, false, &sha, &mut |_| {})?;
        // Preflight must not disturb existing dst files
        assert!(dst.join("user/0/example/app.db-wal").exists());

        restore(&dst, &gzip, true, true, &sha, &mut |_| {})?;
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
        assert!(restore(&dst, &gzip, true, true, &sha, &mut |_| {}).is_err());
        assert_eq!(fs::read(dst.join(rel))?, b"hello");
        assert_eq!(fs::read(dst.join("media/0/photo.jpg"))?, b"keep-me");

        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn wipe_non_media_refuses_to_destroy_legacy_stage() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-data-wipe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("root");
        fs::create_dir_all(root.join("system"))?;
        fs::create_dir_all(root.join("media/0"))?;
        fs::create_dir_all(root.join(format!("{LEGACY_STAGE_PREFIX}999")))?;
        fs::write(root.join("system/packages.xml"), b"old")?;
        fs::write(root.join("media/0/keep"), b"media-ok")?;

        let device = root.metadata()?.dev();
        assert!(wipe_non_media_data(&root, device).is_err());
        assert!(root.join(format!("{LEGACY_STAGE_PREFIX}999")).exists());
        assert_eq!(fs::read(root.join("system/packages.xml"))?, b"old");
        fs::remove_dir(root.join(format!("{LEGACY_STAGE_PREFIX}999")))?;
        let removed = wipe_non_media_data(&root, device)?;
        assert_eq!(removed, 1);
        assert!(!root.join("system").exists());
        assert!(!root.join(format!("{LEGACY_STAGE_PREFIX}999")).exists());
        assert_eq!(fs::read(root.join("media/0/keep"))?, b"media-ok");

        // Read-only probe must not write any files inside dir
        probe_dir_unlocked(&root.join("media/0"), false)?;
        let entries: Vec<_> = fs::read_dir(root.join("media/0"))?.collect();
        assert_eq!(entries.len(), 1);

        fs::remove_dir_all(dir)?;
        Ok(())
    }

    struct RestoreGuardDir(PathBuf);

    impl RestoreGuardDir {
        fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "meridian_restore_guard_{}_{}_{}",
                std::process::id(),
                id,
                tag
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(fs::canonicalize(&path).unwrap())
        }
    }

    impl Drop for RestoreGuardDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_guard_tar(path: &Path, entry_name: &str, payload: &[u8]) {
        let file = File::create(path).unwrap();
        let mut builder = tar::Builder::new(file);
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o644);
        header.set_uid(unsafe { libc::geteuid() as u64 });
        header.set_gid(unsafe { libc::getegid() as u64 });
        header.set_cksum();
        builder
            .append_data(&mut header, entry_name, payload)
            .unwrap();
        builder.finish().unwrap();
    }

    #[test]
    fn test_mountinfo_unescape_and_nested_mount_rules() {
        assert_eq!(
            unescape_mountinfo_path(r"/data/a\040b\011c\012d\134e"),
            PathBuf::from("/data/a b\tc\nd\\e")
        );
        assert_eq!(
            unescape_mountinfo_path(r"/data/\134040"),
            PathBuf::from(r"/data/\040")
        );

        let root = Path::new("/data");
        let permitted = "\
    20 1 253:1 / /data rw - ext4 /dev/block/dm-1 rw
    21 20 0:42 / /data/media rw - sdcardfs /data/media rw
    22 21 0:43 / /data/media/0 rw - fuse /dev/fuse rw
    23 20 253:2 / /data/lost+found rw - ext4 /dev/block/dm-2 rw
    24 1 253:3 / /data2/app rw - ext4 /dev/block/dm-3 rw
    ";
        assert!(check_nested_mounts(root, permitted).is_ok());

        for forbidden in [
            "25 20 253:9 / /data/app rw - ext4 /dev/block/dm-9 rw\n",
            "26 20 253:1 /adb/modules /data/adb/modules rw - ext4 /dev/block/dm-1 rw\n",
            "27 20 253:1 /x /data/my\\040app rw - ext4 /dev/block/dm-1 rw\n",
            "28 20 253:1 /x /data/media\\040extra rw - ext4 /dev/block/dm-1 rw\n",
        ] {
            assert!(
                check_nested_mounts(root, forbidden).is_err(),
                "expected rejection for: {forbidden}"
            );
        }
    }

    #[test]
    fn test_reclaimable_bytes_and_projected_capacity() {
        let base = RestoreGuardDir::new("reclaimable");
        let root = base.0.join("data");
        fs::create_dir_all(root.join("app")).unwrap();
        fs::create_dir_all(root.join("media")).unwrap();
        fs::create_dir_all(root.join("lost+found")).unwrap();
        let legacy = root.join(format!("{LEGACY_STAGE_PREFIX}1"));
        fs::create_dir_all(&legacy).unwrap();

        let normal = root.join("app/normal.bin");
        fs::write(&normal, vec![0xABu8; 64 * 1024]).unwrap();
        let hl_a = root.join("app/hl_a.bin");
        fs::write(&hl_a, vec![0xCDu8; 64 * 1024]).unwrap();
        fs::hard_link(&hl_a, root.join("app/hl_b.bin")).unwrap();
        let media_file = root.join("media/keep.bin");
        fs::write(&media_file, vec![0xEFu8; 64 * 1024]).unwrap();
        fs::write(root.join("lost+found/keep.bin"), vec![0x11u8; 64 * 1024]).unwrap();
        fs::write(legacy.join("old.bin"), vec![0x22u8; 64 * 1024]).unwrap();
        std::os::unix::fs::symlink(&media_file, root.join("app/sym_media.bin")).unwrap();

        let device = fs::metadata(&root).unwrap().dev();
        let expected = fs::symlink_metadata(&normal).unwrap().blocks() * 512;
        assert_eq!(reclaimable_bytes(&root, device).unwrap(), expected);

        fs::remove_dir_all(&legacy).unwrap();
        let src = base.0.join("backup.tar");
        let payload = b"hello";
        write_guard_tar(&src, "restored.txt", payload);
        if expected > 0 {
            let need = 4096 + SPACE_HEADROOM_BYTES;
            let sha = format!("{:x}", sha2::Sha256::digest(fs::read(&src).unwrap()));
            let ok_avail = need.saturating_sub(expected);
            assert!(restore_impl(
                &root,
                &src,
                false,
                false,
                &sha,
                &mut |_| Ok(ok_avail),
                &mut |_| {}
            )
            .is_ok());
            assert!(restore_impl(
                &root,
                &src,
                false,
                false,
                &sha,
                &mut |_| Ok(ok_avail.saturating_sub(1)),
                &mut |_| {}
            )
            .is_err());
        }
    }

    #[test]
    fn preflight_failure_preserves_user_files() -> Result<()> {
        let base = RestoreGuardDir::new("preflight");
        let root = base.0.join("data");
        fs::create_dir_all(root.join("app"))?;
        fs::create_dir_all(root.join("media"))?;
        let saved = root.join("app/old");
        fs::write(&saved, b"keep")?;
        let src = root.join("media/data.tar");
        write_guard_tar(&src, "file", b"validated");
        let sha = format!("{:x}", sha2::Sha256::digest(fs::read(&src)?));
        let bad = root.join("app/data.tar");
        fs::copy(&src, &bad)?;
        for apply in [false, true] {
            let err = restore_impl(&root, &src, false, apply, &sha, &mut |_| Ok(0), &mut |_| {})
                .unwrap_err();
            assert!(err.to_string().contains("空间不足"));
            assert!(restore(&root, &src, false, apply, "invalid", &mut |_| {}).is_err());
            assert!(restore(&root, &bad, false, apply, &sha, &mut |_| {}).is_err());
            assert_eq!(fs::read(&saved)?, b"keep");
        }
        // Replacing the source path after preflight must not redirect extraction.
        restore(&root, &src, false, true, &sha, &mut |line| {
            if line.contains("归档校验通过") {
                fs::rename(&src, root.join("media/original.tar")).unwrap();
                write_guard_tar(&src, "file", b"substituted");
            }
        })?;
        assert_eq!(fs::read(root.join("file"))?, b"validated");
        Ok(())
    }

    #[test]
    fn preflight_rejects_duplicate_file_then_dir() {
        let mut buf = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut buf);

            let mut file_hdr = tar::Header::new_gnu();
            file_hdr.set_entry_type(tar::EntryType::Regular);
            file_hdr.set_size(1);
            file_hdr.set_mode(0o644);
            file_hdr.set_uid(0);
            file_hdr.set_gid(0);
            file_hdr.set_mtime(0);
            builder.append_data(&mut file_hdr, "dup", &b"x"[..]).unwrap();

            let mut dir_hdr = tar::Header::new_gnu();
            dir_hdr.set_entry_type(tar::EntryType::Directory);
            dir_hdr.set_size(0);
            dir_hdr.set_mode(0o755);
            dir_hdr.set_uid(0);
            dir_hdr.set_gid(0);
            dir_hdr.set_mtime(0);
            builder
                .append_data(&mut dir_hdr, "dup", std::io::empty())
                .unwrap();

            builder.finish().unwrap();
        }

        let guard = RestoreGuardDir::new("duplicate");
        let root = &guard.0;
        let err = unpack(root, buf.as_slice(), false, &mut |_| {}).unwrap_err();
        assert!(err.to_string().contains("重复"), "预期重复路径错误，实际: {err}");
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
