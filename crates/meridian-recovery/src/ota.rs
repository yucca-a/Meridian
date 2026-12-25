//! AOSP system/update_engine/update_metadata.proto (major 2) and
//! bootable/recovery/install/install.cpp::SetUpAbUpdateCommands.
use anyhow::{bail, ensure, Context, Result};
use prost::Message;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zip::{CompressionMethod, ZipArchive};

#[derive(Clone, Message)]
struct Manifest {
    #[prost(uint32, optional, tag = "3", default = "4096")]
    block_size: Option<u32>,
    #[prost(uint64, optional, tag = "4")]
    signatures_offset: Option<u64>,
    #[prost(uint32, tag = "12")]
    minor: u32,
    #[prost(message, repeated, tag = "13")]
    partitions: Vec<Partition>,
    #[prost(bool, tag = "16")]
    partial: bool,
}

#[derive(Clone, Message)]
struct Partition {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(bool, tag = "2")]
    postinstall: bool,
    #[prost(bytes, optional, tag = "6")]
    old: Option<Vec<u8>>,
    #[prost(message, optional, tag = "7")]
    new: Option<Info>,
    #[prost(message, repeated, tag = "8")]
    ops: Vec<Op>,
    #[prost(bool, tag = "9")]
    optional: bool,
}

#[derive(Clone, Message)]
struct Info {
    #[prost(uint64, tag = "1")]
    size: u64,
    #[prost(bytes, tag = "2")]
    hash: Vec<u8>,
}

#[derive(Clone, Message)]
struct Op {
    #[prost(int32, optional, tag = "1")]
    kind: Option<i32>,
    #[prost(uint64, tag = "2")]
    offset: u64,
    #[prost(uint64, tag = "3")]
    length: u64,
    #[prost(message, repeated, tag = "4")]
    src: Vec<Extent>,
    #[prost(message, repeated, tag = "6")]
    dst: Vec<Extent>,
    #[prost(bytes, tag = "8")]
    hash: Vec<u8>,
}

#[derive(Clone, Message)]
struct Extent {
    #[prost(uint64, optional, tag = "1")]
    start: Option<u64>,
    #[prost(uint64, tag = "2")]
    blocks: u64,
}

fn header(bytes: &[u8; 24], size: u64) -> Result<(usize, u64)> {
    ensure!(&bytes[..4] == b"CrAU", "payload 标识错误");
    ensure!(
        u64::from_be_bytes(bytes[4..12].try_into()?) == 2,
        "仅支持 CrAU v2"
    );
    let len = u64::from_be_bytes(bytes[12..20].try_into()?);
    ensure!((1..=32 * 1024 * 1024).contains(&len), "manifest 长度异常");
    let start = 24 + len + u32::from_be_bytes(bytes[20..].try_into()?) as u64;
    ensure!(start <= size, "payload 元数据截断");
    Ok((len as usize, start))
}

fn manifest(bytes: &[u8]) -> Result<Manifest> {
    let m = Manifest::decode(bytes).context("manifest 解析失败")?;
    ensure!(
        m.minor == 0
            && !m.partial
            && !m.partitions.iter().any(|p| p.old.is_some()
                || p.ops
                    .iter()
                    .any(|o| !o.src.is_empty() || matches!(o.kind, Some(2..=5 | 9..=13)))),
        "不支持增量 OTA 或部分更新"
    );
    ensure!(!m.partitions.is_empty(), "OTA 未包含分区");
    let mut names = HashSet::new();
    for p in &m.partitions {
        ensure!(
            !p.name.is_empty()
                && p.name.len() <= 80
                && p.name
                    .bytes()
                    .all(|v| v.is_ascii_alphanumeric() || v == b'_')
                && !p.name.ends_with("_a")
                && !p.name.ends_with("_b")
                && names.insert(&p.name),
            "OTA 分区名无效或重复"
        );
    }
    Ok(m)
}

pub fn tool(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    ["/system/bin", "/sbin", "/system/xbin", "/bin"]
        .into_iter()
        .map(PathBuf::from)
        .chain(std::env::split_paths(&path).filter(|p| p.is_absolute()))
        .map(|dir| dir.join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

#[derive(Default)]
struct Progress {
    base: f64,
    segment: f64,
}

impl Progress {
    fn parse(&mut self, line: &str) -> Option<u32> {
        let mut tokens = line.split_whitespace();
        let cmd = tokens.next()?;
        let n: f64 = tokens.next()?.parse().ok()?;
        if !(0.0..=1.0).contains(&n) {
            return None;
        }
        let value = match cmd {
            "progress" => {
                self.base += self.segment;
                self.segment = n;
                self.base
            }
            "set_progress" => {
                self.base
                    + n * if self.segment > 0.0 {
                        self.segment
                    } else {
                        1.0
                    }
            }
            _ => return None,
        };
        Some((value * 100.0).round().min(99.0) as u32)
    }
}

fn engine(
    bin: &Path,
    path: &Path,
    offset: u64,
    props: &str,
    emit: &mut dyn FnMut(String),
) -> Result<()> {
    emit("[OTA] 使用 update_engine_sideload，槽位切换由系统引擎管理".into());
    let mut child = Command::new(bin)
        .arg(format!("--payload=file://{}", path.display()))
        .arg(format!("--offset={offset}"))
        .arg(format!("--headers={props}"))
        .arg("--status_fd=1")
        .stdout(Stdio::piped())
        .spawn()?;
    let mut progress = Progress::default();
    let reader = BufReader::new(child.stdout.take().unwrap());
    for line in reader.lines().map_while(Result::ok) {
        if let Some(n) = progress.parse(&line) {
            emit(format!("[进度] {n}%"));
        } else if let Some(text) = line.strip_prefix("ui_print ") {
            emit(text.to_owned());
        }
    }
    let code = child.wait()?;
    ensure!(
        code.success(),
        "update_engine_sideload 失败 ({code})，已停止"
    );
    Ok(())
}

fn digest(mut input: impl Read, len: u64) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    ensure!(
        io::copy(&mut input.by_ref().take(len), &mut hash)? == len,
        "数据截断"
    );
    Ok(hash.finalize().into())
}

fn check_plan(part: &Partition, block: u64, available: u64) -> Result<&Info> {
    let info = part.new.as_ref().context("缺少新分区信息")?;
    ensure!(
        info.hash.len() == 32 && info.size > 0,
        "缺少分区大小或 SHA-256"
    );
    ensure!(
        !part.postinstall || part.optional,
        "需要 update_engine 执行 postinstall"
    );
    let mut spans = Vec::new();
    for op in &part.ops {
        ensure!(
            matches!(op.kind, Some(0 | 1 | 6 | 8)),
            "不支持的 OTA 操作 {:?}",
            op.kind
        );
        ensure!(!op.dst.is_empty(), "缺少写入范围");
        let mut total = 0u64;
        for e in &op.dst {
            let start = e.start.context("缺少起始块")?;
            let end = start.checked_add(e.blocks).context("块范围溢出")?;
            ensure!(e.blocks > 0 && end <= info.size / block, "块范围越界");
            spans.push((start, end));
            total = total
                .checked_add(e.blocks * block)
                .context("数据长度溢出")?;
        }
        if op.kind == Some(6) {
            ensure!(op.length == 0, "ZERO 长度错误");
        } else {
            ensure!(
                op.length > 0
                    && op
                        .offset
                        .checked_add(op.length)
                        .is_some_and(|n| n <= available),
                "OTA 数据越界"
            );
            ensure!(op.kind != Some(0) || total == op.length, "REPLACE 长度错误");
        }
    }
    spans.sort_unstable();
    let mut next = 0;
    for (start, end) in spans {
        ensure!(start == next, "目标块重叠或缺失");
        next = end;
    }
    ensure!(next * block == info.size, "分区数据不完整");
    Ok(info)
}

fn apply_op(
    src: &mut (impl Seek + Read),
    base: u64,
    block: u64,
    op: &Op,
    dst: &mut (impl Seek + Write),
) -> Result<()> {
    let mut input: Box<dyn Read + '_> = if op.kind == Some(6) {
        Box::new(io::repeat(0))
    } else {
        let pos = base.checked_add(op.offset).context("数据偏移溢出")?;
        src.seek(SeekFrom::Start(pos))?;
        if !op.hash.is_empty() {
            ensure!(
                digest(&mut *src, op.length)?.as_slice() == op.hash,
                "数据块 SHA-256 不匹配"
            );
            src.seek(SeekFrom::Start(pos))?;
        }
        let data = src.take(op.length);
        match op.kind {
            Some(0) => Box::new(data),
            Some(1) => Box::new(bzip2::read::BzDecoder::new(data)),
            Some(8) => Box::new(lzma_rust2::XzReader::new_mem_limit(data, false, 128 * 1024)),
            _ => bail!("不支持的 OTA 操作"),
        }
    };
    for e in &op.dst {
        dst.seek(SeekFrom::Start(e.start.context("缺少起始块")? * block))?;
        let len = e.blocks * block;
        ensure!(
            io::copy(&mut input.by_ref().take(len), dst)? == len,
            "解压数据截断"
        );
    }
    ensure!(
        op.kind == Some(6) || input.read(&mut [0])? == 0,
        "解压数据超出目标范围"
    );
    Ok(())
}

fn fallback(
    src: &mut File,
    m: &Manifest,
    base: u64,
    available: u64,
    slot: &str,
    emit: &mut dyn FnMut(String),
) -> Result<()> {
    let block = m.block_size() as u64;
    ensure!(
        block.is_power_of_two() && (512..=65536).contains(&block),
        "块大小错误"
    );
    let mut targets = Vec::new();
    let mut devices = HashSet::new();
    let mut total = 0u64;
    let active = if slot == "_a" { "_b" } else { "_a" };
    // Never use the image picker's unslotted fallback. Open and size ALL pairs before writing.
    for p in &m.partitions {
        let info =
            check_plan(p, block, available).with_context(|| format!("{} 操作检查失败", p.name))?;
        let prefix = format!("/dev/block/by-name/{}", p.name);
        let current = std::fs::metadata(format!("{prefix}{active}")).with_context(|| {
            format!(
                "缺少 {}{active}，动态分区请使用 update_engine_sideload",
                p.name
            )
        })?;
        let mut dst = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("{prefix}{slot}"))
            .with_context(|| format!("无法打开 {}{slot}，未写入任何分区", p.name))?;
        let target = dst.metadata()?;
        ensure!(
            current.file_type().is_block_device()
                && target.file_type().is_block_device()
                && devices.insert(current.rdev())
                && devices.insert(target.rdev()),
            "槽位节点重复或无效"
        );
        ensure!(
            dst.seek(SeekFrom::End(0))? >= info.size,
            "{}{slot} 空间不足",
            p.name
        );
        total = total.checked_add(info.size).context("OTA 大小溢出")?;
        targets.push((dst, info));
    }
    let mut written = 0;
    let mut last = 0;
    for (p, (mut dst, info)) in m.partitions.iter().zip(targets) {
        emit(format!("[OTA] 正在写入 {}{slot}", p.name));
        for op in &p.ops {
            apply_op(src, base, block, op, &mut dst)?;
            written += op.dst.iter().map(|e| e.blocks * block).sum::<u64>();
            let pct = (written as u128 * 99 / total as u128) as u32;
            if pct > last {
                emit(format!("[进度] {pct}%"));
                last = pct;
            }
        }
        dst.sync_all()?;
        dst.rewind()?;
        ensure!(
            digest(dst, info.size)?.as_slice() == info.hash,
            "{} 回读校验失败，请勿切槽",
            p.name
        );
    }
    emit(format!("[OTA] 校验完成，请在重启页切换至槽位 {slot}"));
    Ok(())
}

pub fn try_flash(path: &Path, emit: &mut dyn FnMut(String)) -> Result<bool> {
    use base64::Engine;
    let mut zip = ZipArchive::new(File::open(path)?)?;
    if zip.index_for_name("payload.bin").is_none()
        && zip.index_for_name("payload_properties.txt").is_none()
    {
        return Ok(false);
    }
    let metadata = "META-INF/com/android/metadata";
    if zip.index_for_name(metadata).is_some() {
        let mut text = String::new();
        zip.by_name(metadata)?
            .take(65537)
            .read_to_string(&mut text)?;
        ensure!(text.len() <= 65536, "OTA 元数据过长");
        if let Some(names) = text.lines().find_map(|s| s.strip_prefix("pre-device=")) {
            let output = Command::new("getprop").arg("ro.product.device").output()?;
            let device = String::from_utf8_lossy(&output.stdout);
            ensure!(
                !device.trim().is_empty() && names.split('|').any(|v| v == device.trim()),
                "OTA 目标机型不匹配 ({names})"
            );
        }
    }
    let mut props = String::new();
    zip.by_name("payload_properties.txt")
        .context("缺少 payload_properties.txt")?
        .take(65537)
        .read_to_string(&mut props)?;
    ensure!(
        !props.trim().is_empty() && props.len() <= 65536,
        "OTA 属性无效"
    );
    let (offset, size) = {
        let file = zip.by_name("payload.bin").context("缺少 payload.bin")?;
        ensure!(
            file.compression() == CompressionMethod::Stored
                && file.size() == file.compressed_size(),
            "payload.bin 必须以 ZIP 存储模式打包"
        );
        (file.data_start(), file.size())
    };
    let mut src = zip.into_inner();
    ensure!(
        offset
            .checked_add(size)
            .is_some_and(|end| end <= src.metadata().map_or(0, |s| s.len())),
        "payload 截断"
    );
    src.seek(SeekFrom::Start(offset))?;
    let mut bytes = [0; 24];
    src.read_exact(&mut bytes)?;
    let (len, start) = header(&bytes, size)?;
    let mut buf = vec![0; len];
    src.read_exact(&mut buf)?;
    let m = manifest(&buf)?;
    let (running, slot) = match super::ab::current_slot_suffix().as_deref() {
        Some("_a") => ("_a", "_b"),
        Some("_b") => ("_b", "_a"),
        _ => bail!("非 A/B 设备或当前槽位未知，已拒绝写入"),
    };
    if let Some(bcb) = super::ab::read_bcb_slot_state() {
        ensure!(
            !bcb.has_pending_merge(),
            "检测到未完成的 Virtual A/B 快照合并（merge_status={}），请先重启进入系统完成合并后再刷入 OTA",
            bcb.merge_status
        );
        if bcb.active_slot.as_deref() == Some(slot) {
            emit(format!(
                "[OTA] 警告：BCB 下次启动槽位已指向目标槽位 {slot}，写入前将先保护并锁定回当前槽位 {running}"
            ));
        }
    }
    emit(format!("[OTA] A/B 整包，当前运行 {running} -> 目标槽位 {slot}"));
    if let Some(bin) = tool("update_engine_sideload") {
        let (unmapped, remaining) = super::lp_dm::unmap_all_super_partitions();
        if unmapped > 0 {
            emit(format!(
                "[OTA] 已释放 {unmapped} 个 super 动态分区映射（剩余占用 {remaining}）"
            ));
        }
        engine(&bin, path, offset, &props, emit)?;
        emit(format!("[OTA] 请核对下次启动槽位为 {slot}"));
    } else {
        emit(
            "[OTA] 缺少 update_engine_sideload，使用内置写入，校验 SHA-256，不验证发布者签名"
                .into(),
        );
        let expected = props
            .lines()
            .find_map(|s| s.strip_prefix("FILE_HASH="))
            .context("缺少 FILE_HASH")?;
        src.seek(SeekFrom::Start(offset))?;
        ensure!(
            base64::engine::general_purpose::STANDARD.encode(digest(&mut src, size)?) == expected,
            "payload SHA-256 不匹配"
        );
        let data_len = m.signatures_offset.unwrap_or(size - start);
        ensure!(data_len <= size - start, "签名偏移越界");
        super::ab::prepare_inactive_slot_for_ota(running, slot)
            .context("写入前保护 /misc BCB 槽位失败")?;
        fallback(&mut src, &m, offset + start, data_len, slot, emit)
            .map_err(|e| anyhow::anyhow!("{e:#}，请勿切槽"))?;
    }
    emit("[进度] 100%".into());
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use io::Cursor;

    #[test]
    fn crau_big_endian_and_bounds() {
        let mut h = [0; 24];
        h[..4].copy_from_slice(b"CrAU");
        h[11] = 2;
        h[18] = 1;
        h[23] = 5;
        assert_eq!(header(&h, 285).unwrap(), (256, 285));
        assert!(header(&h, 284).is_err());
        h[12] = 1;
        assert!(header(&h, u64::MAX).is_err());
        h[12] = 0;
        h[11] = 1;
        assert!(header(&h, 285).is_err());
        h[11] = 2;
        h[0] = 0;
        assert!(header(&h, 285).is_err());
    }

    #[test]
    fn manifest_wire_fields_and_delta_rejection() {
        // DeltaArchiveManifest.partitions[0]: boot, ZERO, dst_extents [(0,1)].
        let wire = [
            106, 16, 10, 4, 98, 111, 111, 116, 66, 8, 8, 6, 50, 4, 8, 0, 16, 1,
        ];
        let m = manifest(&wire).unwrap();
        assert_eq!(m.block_size(), 4096);
        assert_eq!(m.partitions[0].name, "boot");
        let op = &m.partitions[0].ops[0];
        assert_eq!(op.kind, Some(6));
        assert_eq!(op.dst[0].blocks, 1);
        assert!(manifest(&wire[..16]).is_err());
        for field in [vec![96, 1], vec![128, 1, 1]] {
            assert!(manifest(&[wire.as_slice(), &field].concat())
                .unwrap_err()
                .to_string()
                .contains("不支持"));
        }
        let mut m = m;
        m.partitions[0].old = Some(vec![]);
        assert!(manifest(&m.encode_to_vec()).is_err());
        m.partitions[0].old = None;
        m.partitions[0].name = "../boot".into();
        assert!(manifest(&m.encode_to_vec()).is_err());
    }

    #[test]
    fn four_full_operations_scatter_and_bounds() {
        let plain = [vec![65; 512], vec![66; 512]].concat();
        let bz = vec![
            66, 90, 104, 57, 49, 65, 89, 38, 83, 89, 88, 86, 27, 213, 0, 0, 0, 4, 0, 176, 0, 0, 8,
            32, 0, 48, 204, 9, 50, 52, 46, 40, 163, 34, 113, 119, 36, 83, 133, 9, 5, 133, 97, 189,
            80,
        ];
        let xz = vec![
            253, 55, 122, 88, 90, 0, 0, 4, 230, 214, 180, 70, 2, 0, 33, 1, 22, 0, 0, 0, 116, 47,
            229, 163, 224, 3, 255, 0, 13, 93, 0, 32, 239, 251, 190, 179, 128, 197, 188, 144, 173,
            151, 34, 0, 0, 0, 0, 0, 38, 187, 227, 107, 89, 47, 238, 221, 0, 1, 41, 128, 8, 0, 0, 0,
            94, 24, 164, 151, 177, 196, 103, 251, 2, 0, 0, 0, 0, 4, 89, 90,
        ];
        for (kind, data) in [(0, plain), (1, bz), (8, xz), (6, vec![])] {
            let op = Op {
                kind: Some(kind),
                length: data.len() as u64,
                dst: vec![
                    Extent {
                        start: Some(1),
                        blocks: 1,
                    },
                    Extent {
                        start: Some(0),
                        blocks: 1,
                    },
                ],
                ..Op::default()
            };
            let mut p = Partition {
                ops: vec![op.clone()],
                new: Some(Info {
                    size: 1024,
                    hash: vec![0; 32],
                }),
                ..Partition::default()
            };
            check_plan(&p, 512, 1024).unwrap();
            let mut dst = Cursor::new(vec![99; 1024]);
            apply_op(&mut Cursor::new(data), 0, 512, &op, &mut dst).unwrap();
            let expected = if kind == 6 {
                vec![0; 1024]
            } else {
                [vec![66; 512], vec![65; 512]].concat()
            };
            assert_eq!(dst.into_inner(), expected);
            p.ops[0].dst[0].start = Some(0);
            assert!(check_plan(&p, 512, 1024).is_err());
            p.ops[0].dst[0].start = Some(u64::MAX);
            assert!(check_plan(&p, 512, 1024).is_err());
        }
    }

    #[test]
    fn engine_segment_progress() {
        let mut p = Progress::default();
        assert_eq!(p.parse("progress 0.5 0"), Some(0));
        assert_eq!(p.parse("set_progress 0.4"), Some(20));
        assert_eq!(p.parse("progress 0.5 0"), Some(50));
        assert_eq!(p.parse("set_progress 0.4"), Some(70));
        assert_eq!(p.parse("set_progress NaN"), None);
    }
}
