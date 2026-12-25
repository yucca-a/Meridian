use anyhow::{ensure, Result};
use meridian_ui::InfoDialog;
use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub enum Inspection {
    Preview(bool, Vec<String>),
    Properties(InfoDialog),
}

pub fn preview(path: &Path, max_bytes: usize) -> Result<(bool, Vec<String>)> {
    ensure!(path.metadata()?.is_file(), "仅支持普通文件");
    let mut buf = Vec::new();
    fs::File::open(path)?
        .take(max_bytes.min(512 * 1024) as u64)
        .read_to_end(&mut buf)?;
    Ok(meridian_core::preview_lines(&buf))
}

pub fn inspect(path: &Path, properties: bool, tz_hours: i32) -> Result<Inspection> {
    if !properties {
        let (hex, lines) = preview(path, 512 * 1024)?;
        return Ok(Inspection::Preview(hex, lines));
    }
    let meta = path.symlink_metadata()?;
    let mut pending = vec![path.to_owned()];
    let mut size = 0u64;
    let mut seen = std::collections::HashSet::new();
    while let Some(p) = pending.pop() {
        let m = p.symlink_metadata()?;
        if m.dev() != meta.dev() || !seen.insert((m.dev(), m.ino())) {
            continue;
        }
        if m.is_dir() {
            for entry in fs::read_dir(p)? {
                pending.push(entry?.path());
            }
        } else if m.is_file() {
            size = size.saturating_add(m.len());
        }
    }
    let modified = chrono::DateTime::from_timestamp(meta.mtime(), 0)
        .zip(chrono::FixedOffset::east_opt(tz_hours * 3600))
        .map(|(date, tz)| {
            date.with_timezone(&tz)
                .format("%Y-%m-%d %H:%M:%S %:z")
                .to_string()
        })
        .unwrap_or_else(|| "未知".into());
    Ok(Inspection::Properties(InfoDialog {
        title: format!(
            "属性 · {}",
            path.file_name().unwrap_or_default().to_string_lossy()
        ),
        rows: vec![
            (
                "大小".into(),
                format!("{size} 字节 ({:.2} MB)", size as f64 / 1048576.0),
            ),
            (
                "权限".into(),
                format!(
                    "{:04o}  UID {}  GID {}",
                    meta.mode() & 0o7777,
                    meta.uid(),
                    meta.gid()
                ),
            ),
            ("修改时间".into(), modified),
        ],
    }))
}

pub fn delete(items: Vec<PathBuf>) -> Result<String> {
    let count = items.len();
    for p in items {
        if p.symlink_metadata()?.is_dir() {
            fs::remove_dir_all(p)?;
        } else {
            fs::remove_file(p)?;
        }
    }
    Ok(format!("已删除 {count} 项"))
}

pub fn rename(path: &Path, name: &str) -> Result<String> {
    ensure!(
        !matches!(name, "" | "." | "..") && !name.contains('/'),
        "名称无效"
    );
    let dest = path.with_file_name(name);
    ensure!(
        dest == path
            || dest
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "目标名称已存在或不可用"
    );
    fs::rename(path, dest)?;
    Ok(format!("已重命名为 {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_skip_links_and_rename_protects_existing_files() -> Result<()> {
        let root = std::env::temp_dir().join(format!("meridian-files-{}", std::process::id()));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("sub"))?;
        fs::write(root.join("sub/a"), b"123")?;
        std::os::unix::fs::symlink(&root, root.join("sub/loop"))?;
        let Inspection::Properties(d) = inspect(&root, true, 8)? else {
            panic!()
        };
        assert!(d.rows[0].1.starts_with("3 字节"));
        assert!(rename(&root.join("sub/a"), "loop").is_err());
        rename(&root.join("sub"), "dir")?;
        delete(vec![root])?;
        Ok(())
    }
}
