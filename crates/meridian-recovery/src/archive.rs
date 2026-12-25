//! Streaming fallbacks for recovery ramdisks without unzip or gzip.
use anyhow::{ensure, Context, Result};
use flate2::{read::MultiGzDecoder, write::GzEncoder, Compression};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path};
use std::process::{Command, Stdio};
use zip::ZipArchive;

const UPDATER: &str = "META-INF/com/google/android/update-binary";

pub fn updater(path: &Path, unzip: Option<&Path>) -> Result<Vec<u8>> {
    let bytes = if let Some(bin) = unzip {
        let out = Command::new(bin)
            .arg("-p")
            .arg(path)
            .arg(UPDATER)
            .output()?;
        ensure!(out.status.success(), "unzip 提取 update-binary 失败");
        out.stdout
    } else {
        let mut zip = ZipArchive::new(File::open(path)?)?;
        let mut data = Vec::new();
        zip.by_name(UPDATER)
            .context("ZIP 包中未找到 update-binary")?
            .take(64 * 1024 * 1024 + 1)
            .read_to_end(&mut data)?;
        ensure!(data.len() <= 64 * 1024 * 1024, "update-binary 过大");
        data
    };
    ensure!(!bytes.is_empty(), "update-binary 为空");
    Ok(bytes)
}

pub fn extract(path: &Path, dest: &Path) -> Result<()> {
    let mut zip = ZipArchive::new(File::open(path)?)?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let relative = entry.enclosed_name().context("ZIP 包含越界路径")?;
        ensure!(
            !entry.is_symlink() && !relative.components().any(|c| c == Component::ParentDir),
            "ZIP 包含符号链接或上级路径"
        );
        let mut out = dest.to_owned();
        let mut parts = relative.components().peekable();
        while let Some(component) = parts.next() {
            if component == Component::CurDir {
                continue;
            }
            out.push(component);
            if parts.peek().is_some() || entry.is_dir() {
                match fs::symlink_metadata(&out) {
                    Ok(m) => ensure!(m.is_dir(), "目录冲突或符号链接: {}", out.display()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&out)?,
                    Err(e) => return Err(e.into()),
                }
            } else {
                // Never truncate an existing link, including a hard link.
                let mut dst = File::create_new(&out)
                    .with_context(|| format!("无法新建 {}，请检查重名文件", out.display()))?;
                io::copy(&mut entry, &mut dst)?;
                dst.sync_all()?;
            }
        }
    }
    Ok(())
}

pub fn write_backup(
    path: &Path,
    compress: bool,
    gzip: Option<&Path>,
    write: impl FnOnce(&mut dyn Write) -> Result<()>,
) -> Result<()> {
    let mut file = File::create_new(path)?;
    if !compress {
        write(&mut file)?;
    } else if let Some(bin) = gzip {
        let mut child = Command::new(bin)
            .args(["-1", "-c"])
            .stdin(Stdio::piped())
            .stdout(file.try_clone()?)
            .spawn()?;
        let result = write(&mut child.stdin.take().context("gzip 输入不可用")?);
        let status = child.wait()?;
        result?;
        ensure!(status.success(), "gzip 压缩失败 ({status})");
    } else {
        let mut encoder = GzEncoder::new(&mut file, Compression::fast());
        write(&mut encoder)?;
        encoder.finish()?;
    }
    file.sync_all()?;
    Ok(())
}

pub fn restore_gzip(path: &Path, target: &mut File, gzip: Option<&Path>) -> Result<()> {
    if let Some(bin) = gzip {
        let status = Command::new(bin)
            .arg("-dc")
            .arg(path)
            .stdout(target.try_clone()?)
            .status()?;
        ensure!(status.success(), "gzip 恢复失败 ({status})");
    } else {
        let mut reader = MultiGzDecoder::new(BufReader::new(File::open(path)?));
        io::copy(&mut reader, target)?;
    }
    target.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::{write::SimpleFileOptions, ZipWriter};

    #[test]
    fn gzip_round_trip_and_crc() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-gz-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("boot.img.gz");
        let data = vec![42; 100_000];
        write_backup(&path, true, None, |w| Ok(w.write_all(&data)?))?;
        let img = dir.join("boot.img");
        restore_gzip(&path, &mut File::create(&img)?, None)?;
        assert_eq!(fs::read(&img)?, data);
        let mut broken = fs::read(&path)?;
        broken.pop();
        fs::write(&path, broken)?;
        assert!(restore_gzip(&path, &mut File::create(img)?, None).is_err());
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn rust_unzip_updater_and_escape_rejection() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-zip-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("test.zip");
        let mut writer = ZipWriter::new(File::create(&path)?);
        writer.start_file(UPDATER, SimpleFileOptions::default())?;
        writer.write_all(b"#!/system/bin/sh")?;
        writer.start_file("../escape", SimpleFileOptions::default())?;
        writer.write_all(b"bad")?;
        writer.finish()?;
        assert_eq!(updater(&path, None)?, b"#!/system/bin/sh");
        assert!(extract(&path, &dir).is_err());
        assert_eq!(fs::read(dir.join(UPDATER))?, b"#!/system/bin/sh");
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
