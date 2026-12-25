//! File-level Data snapshots. PAX RHT.security.selinux matches AOSP toybox
//! toys/posix/tar.c --selinux. Never follow an archive path through a symlink.
use anyhow::{ensure, Context, Result};
use flate2::read::MultiGzDecoder;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::{lchown, symlink, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

const LABEL: &str = "security.selinux";
const PAX: &str = "RHT.security.selinux";

pub fn ready() -> Result<()> {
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
    Ok(())
}

fn excluded(path: &Path) -> bool {
    path.starts_with("media")
        || path.starts_with("lost+found")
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
            match xattr::get(&path, LABEL) {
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
            if xattr::set(path, LABEL, label).is_err() {
                *errors += 1;
            }
        }
        Ok(())
    }
}

pub fn restore(
    root: &Path,
    source: &Path,
    gz: bool,
    apply: bool,
    line: &mut dyn FnMut(&str),
) -> Result<()> {
    let file = BufReader::new(File::open(source)?);
    if gz {
        unpack(root, MultiGzDecoder::new(file), apply, line)
    } else {
        unpack(root, file, apply, line)
    }
}

fn unpack(root: &Path, src: impl Read, apply: bool, line: &mut dyn FnMut(&str)) -> Result<()> {
    let device = root.metadata()?.dev();
    let mut archive = tar::Archive::new(src);
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let (mut count, mut errors) = (0, 0);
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
        if let Ok(existing) = path.symlink_metadata() {
            ensure!(
                existing.is_dir() == kind.is_dir(),
                "恢复目标类型冲突: {}",
                rel.display()
            );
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
            // Replace individual files atomically; never truncate a destination hard link.
            let temp =
                path.with_file_name(format!(".meridian-restore-{}-{count}", std::process::id()));
            let mut file = if let Some(target) = target {
                symlink(target, &temp)?;
                None
            } else {
                use std::os::unix::fs::OpenOptionsExt;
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
                    dst.sync_all()?;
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_roundtrip_exclusions_owner_mode_and_symlink() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-data-{}", std::process::id()));
        let src = dir.join("src");
        let dst = dir.join("dst");
        fs::create_dir_all(src.join("user/0/example/cache"))?;
        fs::create_dir_all(src.join("media/0"))?;
        fs::create_dir_all(&dst)?;
        fs::write(src.join("user/0/example/cache/skip"), b"cache")?;
        fs::write(src.join("media/0/skip"), b"media")?;
        let rel = "user/0/example/test";
        fs::write(src.join(rel), b"hello")?;
        fs::set_permissions(src.join(rel), fs::Permissions::from_mode(0o640))?;
        symlink("test", src.join("user/0/example/link"))?;
        let mut buf = Vec::new();
        let gzip = dir.join("data.tar.gz");
        crate::archive::write_backup(&gzip, true, None, |out| pack(&src, out, &mut |_| {}))?;
        restore(&dst, &gzip, true, false, &mut |_| {})?;
        let mut broken = fs::read(&gzip)?;
        broken.pop();
        fs::write(&gzip, broken)?;
        assert!(restore(&dst, &gzip, true, false, &mut |_| {}).is_err());
        pack(&src, &mut buf, &mut |_| {})?;
        unpack(&dst, &buf[..], false, &mut |_| {})?;
        assert!(!dst.join("user").exists());
        unpack(&dst, &buf[..], true, &mut |_| {})?;
        assert!(!dst.join("media").exists());
        assert!(!dst.join("user/0/example/cache").exists());
        assert_eq!(fs::read(dst.join("user/0/example/link"))?, b"hello");
        let a = src.join(rel).metadata()?;
        let b = dst.join(rel).metadata()?;
        assert_eq!((a.mode(), a.uid(), a.gid()), (b.mode(), b.uid(), b.gid()));
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn refuse_escape_media_and_symlink_parent() -> Result<()> {
        let root = std::env::temp_dir().join(format!("meridian-data-check-{}", std::process::id()));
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
