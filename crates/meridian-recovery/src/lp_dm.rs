//! Clean-room pure-Rust Android `super` (AOSP `liblp`) metadata parser + Linux
//! `/dev/device-mapper` ioctl mapper and early hardware partition/module bootstrapper.
//!
//! Works across all Android 10–17 dynamic-partition devices (Xiaomi/HyperOS, Samsung/One UI,
//! OnePlus, Pixel) with zero external `lptools` dependency.

use anyhow::{bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;

const LP_GEOMETRY_OFFSET: u64 = 4096;
const LP_GEOMETRY_SIZE: u64 = 4096;
const LP_GEOMETRY_MAGIC: u32 = 0x616c_4467;
const LP_HEADER_MAGIC: u32 = 0x414C_5030;
const LP_TARGET_TYPE_LINEAR: u32 = 0;

// Linux dm-ioctl ABI (aarch64, sizeof(dm_ioctl) == 312 == 0x138)
pub(crate) const DM_IOCTL_SIZE: usize = 312;
pub(crate) const DM_DEV_CREATE: libc::c_ulong = 0xC138_FD03;
pub(crate) const DM_DEV_REMOVE: libc::c_ulong = 0xC138_FD04;
pub(crate) const DM_DEV_SUSPEND: libc::c_ulong = 0xC138_FD06;
pub(crate) const DM_DEV_STATUS: libc::c_ulong = 0xC138_FD07;
pub(crate) const DM_TABLE_LOAD: libc::c_ulong = 0xC138_FD09;
pub(crate) const DM_READONLY_FLAG: u32 = 1 << 0;
const DM_DEFERRED_REMOVE_FLAG: u32 = 1 << 17;

#[derive(Debug, Clone)]
pub struct LogicalExtent {
    pub num_sectors: u64,
    pub target_type: u32,
    pub physical_sector: u64,
}

#[derive(Debug, Clone)]
pub struct LogicalPartition {
    pub name: String,
    pub extents: Vec<LogicalExtent>,
}

fn lp_log(msg: &str) {
    let line = format!("[meridian] lp_dm: {msg}\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open("/tmp/meridian.log") {
        let _ = f.write_all(line.as_bytes());
    }
    if let Ok(mut k) = OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = k.write_all(line.as_bytes());
    }
}

fn read_u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

pub(crate) fn read_u64_le(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

fn find_super_block_dev() -> Option<String> {
    for p in [
        "/dev/block/by-name/super",
        "/dev/block/bootdevice/by-name/super",
    ] {
        if Path::new(p).exists() {
            return Some(p.to_string());
        }
    }
    None
}

fn super_kernel_name() -> Option<String> {
    let dev = find_super_block_dev()?;
    let canon = std::fs::canonicalize(&dev).ok()?;
    canon.file_name().map(|s| s.to_string_lossy().to_string())
}

fn block_holders(kname: &str) -> Vec<String> {
    let mut out = Vec::new();
    let dir = format!("/sys/class/block/{kname}/holders");
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.is_empty() {
                out.push(name);
            }
        }
    }
    out.sort();
    out
}

fn dm_name_for_kname(dm_kname: &str) -> Option<String> {
    let raw = std::fs::read_to_string(format!("/sys/class/block/{dm_kname}/dm/name")).ok()?;
    let s = raw.trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

fn force_umount_point(mp: &str) {
    if !is_mounted(mp) {
        return;
    }
    let ok = Command::new("umount")
        .arg(mp)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        if let Ok(cmp) = CString::new(mp) {
            unsafe {
                let rc = libc::umount2(cmp.as_ptr(), libc::MNT_DETACH);
                if rc == 0 {
                    lp_log(&format!("umount2(MNT_DETACH) ok: {mp}"));
                }
            }
        }
    } else {
        lp_log(&format!("umount ok: {mp}"));
    }
}

fn unmount_sources_matching(tokens: &[String]) {
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let mut targets: Vec<String> = Vec::new();
    for line in mounts.lines() {
        let mut parts = line.split_whitespace();
        let Some(src) = parts.next() else { continue };
        let Some(mp) = parts.next() else { continue };
        if mp == "/" || mp == "/tmp" || mp == "/dev" || mp == "/proc" || mp == "/sys" {
            continue;
        }
        if tokens.iter().any(|t| !t.is_empty() && (src == t || src.ends_with(&format!("/{t}")))) {
            targets.push(mp.to_string());
        }
    }
    // Unmount deeper paths first
    targets.sort_by(|a, b| b.len().cmp(&a.len()));
    targets.dedup();
    for mp in targets {
        force_umount_point(&mp);
    }
}

pub(crate) fn remove_dm_device(dm_name: &str) -> bool {
    let Ok(dm) = open_dm_control() else {
        return false;
    };
    let fd = dm.as_raw_fd();
    let mut hdr = [0u8; DM_IOCTL_SIZE];
    for attempt in 0..3 {
        let flags = if attempt == 2 { DM_DEFERRED_REMOVE_FLAG } else { 0 };
        init_dm_buf(&mut hdr, dm_name, flags, 0);
        let rc = unsafe { libc::ioctl(fd, DM_DEV_REMOVE as _, hdr.as_mut_ptr()) };
        if rc == 0 {
            let mapper = format!("/dev/block/mapper/{dm_name}");
            let _ = std::fs::remove_file(&mapper);
            lp_log(&format!("DM_DEV_REMOVE({dm_name}) ok (attempt={attempt})"));
            return true;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENXIO) {
            let _ = std::fs::remove_file(format!("/dev/block/mapper/{dm_name}"));
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
    }
    lp_log(&format!("warn: DM_DEV_REMOVE({dm_name}) failed after retries"));
    false
}

fn collect_dm_stack_top_down(kname: &str, visited: &mut HashSet<String>, out: &mut Vec<String>) {
    for holder in block_holders(kname) {
        if visited.insert(holder.clone()) {
            collect_dm_stack_top_down(&holder, visited, out);
            out.push(holder);
        }
    }
}

/// Unmount and remove every Device-Mapper logical partition backed by `super` so
/// userspace `fastbootd` can open and flash `/dev/block/by-name/super` exclusively
/// at full UFS/USB3 speed (matching stock Xiaomi/AOSP fastbootd behavior).
///
/// Returns `(unmapped_count, remaining_holders)`.
pub fn unmap_all_super_partitions() -> (usize, usize) {
    // 1. Stop any helper daemons that may keep /vendor or /odm open
    for proc_name in ["wpa_supplicant", "cnss-daemon"] {
        let _ = Command::new("killall").args(["-9", proc_name]).status();
    }

    // 2. Unmount all known dynamic/logical mount points (deepest first)
    for mp in [
        "/mnt/vendor/mi_ext",
        "/mnt/system",
        "/system_dlkm",
        "/vendor_dlkm",
        "/odm_dlkm",
        "/system_ext",
        "/system_root",
        "/mi_ext",
        "/product",
        "/vendor",
        "/odm",
        "/optics",
        "/prism",
        "/system",
    ] {
        force_umount_point(mp);
    }

    let Some(super_kname) = super_kernel_name() else {
        lp_log("unmap_all_super_partitions: no super device present");
        return (0, 0);
    };

    // 3. Collect all dm-* holders top-down (nested verity/cow holders removed before base linear)
    let mut visited = HashSet::new();
    let mut stack = Vec::new();
    collect_dm_stack_top_down(&super_kname, &mut visited, &mut stack);

    let mut unmapped = 0usize;
    for dm_kname in &stack {
        let dm_name = dm_name_for_kname(dm_kname);
        let mut tokens = vec![dm_kname.clone()];
        if let Some(ref n) = dm_name {
            tokens.push(n.clone());
            tokens.push(format!("/dev/block/mapper/{n}"));
        }
        unmount_sources_matching(&tokens);
        if let Some(ref n) = dm_name {
            if remove_dm_device(n) {
                unmapped += 1;
            }
        }
    }

    // 4. Clean up any stale /dev/block/mapper/* nodes for logical partitions
    if let Ok(rd) = std::fs::read_dir("/dev/block/mapper") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if matches!(
                name.as_str(),
                "userdata" | "metadata" | "misc" | "control"
            ) {
                continue;
            }
            // Only remove if not backing userdata encryption
            if !name.contains("userdata") && remove_dm_device(&name) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    let remaining = block_holders(&super_kname).len();
    lp_log(&format!(
        "unmap_all_super_partitions({super_kname}): unmapped={unmapped}, remaining_holders={remaining}"
    ));
    (unmapped, remaining)
}

fn active_slot_index() -> u32 {
    let slot = Command::new("getprop")
        .arg("ro.boot.slot_suffix")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if slot == "_b" {
        1
    } else {
        0
    }
}

/// Parse all logical partitions from Android's `super` block device for the active slot.
pub fn read_super_partitions(super_dev: &str) -> Result<Vec<LogicalPartition>> {
    let mut f = File::open(super_dev).with_context(|| format!("open {super_dev}"))?;

    // 1. Read LpMetadataGeometry at 4096 (or backup at 8192)
    let mut geom = [0u8; 64];
    f.seek(SeekFrom::Start(LP_GEOMETRY_OFFSET))?;
    f.read_exact(&mut geom)?;
    if read_u32_le(&geom, 0) != LP_GEOMETRY_MAGIC {
        f.seek(SeekFrom::Start(LP_GEOMETRY_OFFSET + LP_GEOMETRY_SIZE))?;
        f.read_exact(&mut geom)?;
        if read_u32_le(&geom, 0) != LP_GEOMETRY_MAGIC {
            bail!("LP geometry magic not found in {super_dev}");
        }
    }
    let metadata_max_size = read_u32_le(&geom, 40) as u64;
    let slot_count = read_u32_le(&geom, 44).max(1);
    let slot = active_slot_index().min(slot_count - 1) as u64;

    // 2. Read LpMetadataHeader at primary metadata region
    let meta_base = LP_GEOMETRY_OFFSET + 2 * LP_GEOMETRY_SIZE + slot * metadata_max_size;
    let mut hdr = [0u8; 256];
    f.seek(SeekFrom::Start(meta_base))?;
    f.read_exact(&mut hdr)?;
    if read_u32_le(&hdr, 0) != LP_HEADER_MAGIC {
        bail!("LP header magic mismatch at 0x{meta_base:x}");
    }
    let header_size = read_u32_le(&hdr, 8) as u64;
    let tables_size = read_u32_le(&hdr, 44) as usize;
    if tables_size == 0 || tables_size > 2 * 1024 * 1024 {
        bail!("unreasonable LP tables_size={tables_size}");
    }

    let part_off = read_u32_le(&hdr, 80) as usize;
    let part_num = read_u32_le(&hdr, 84) as usize;
    let part_esize = read_u32_le(&hdr, 88) as usize;

    let ext_off = read_u32_le(&hdr, 92) as usize;
    let ext_num = read_u32_le(&hdr, 96) as usize;
    let ext_esize = read_u32_le(&hdr, 100) as usize;

    let mut tables = vec![0u8; tables_size];
    f.seek(SeekFrom::Start(meta_base + header_size))?;
    f.read_exact(&mut tables)?;

    let mut extents = Vec::with_capacity(ext_num);
    for i in 0..ext_num {
        let o = ext_off + i * ext_esize;
        if o + 24 > tables.len() {
            break;
        }
        extents.push(LogicalExtent {
            num_sectors: read_u64_le(&tables, o),
            target_type: read_u32_le(&tables, o + 8),
            physical_sector: read_u64_le(&tables, o + 12),
        });
    }

    let mut out = Vec::with_capacity(part_num);
    for i in 0..part_num {
        let o = part_off + i * part_esize;
        if o + 52 > tables.len() {
            break;
        }
        let name_raw = &tables[o..o + 36];
        let end = name_raw.iter().position(|&c| c == 0).unwrap_or(36);
        let name = String::from_utf8_lossy(&name_raw[..end]).to_string();
        let first_ext = read_u32_le(&tables, o + 40) as usize;
        let num_ext = read_u32_le(&tables, o + 44) as usize;
        let mut p_exts = Vec::new();
        for k in first_ext..first_ext.saturating_add(num_ext) {
            if let Some(e) = extents.get(k) {
                p_exts.push(e.clone());
            }
        }
        if !name.is_empty() && !p_exts.is_empty() {
            out.push(LogicalPartition {
                name,
                extents: p_exts,
            });
        }
    }
    Ok(out)
}

/// Inspect the `super` block device LP metadata and return total/used size + logical partitions.
pub fn inspect_super_layout() -> Option<meridian_core::SuperLayoutInfo> {
    let super_dev = find_super_block_dev()?;
    let mut f = File::open(&super_dev).ok()?;
    let total_bytes = f.seek(SeekFrom::End(0)).unwrap_or(0);

    let mut geom = [0u8; 64];
    f.seek(SeekFrom::Start(LP_GEOMETRY_OFFSET)).ok()?;
    f.read_exact(&mut geom).ok()?;
    if read_u32_le(&geom, 0) != LP_GEOMETRY_MAGIC {
        f.seek(SeekFrom::Start(LP_GEOMETRY_OFFSET + LP_GEOMETRY_SIZE)).ok()?;
        f.read_exact(&mut geom).ok()?;
        if read_u32_le(&geom, 0) != LP_GEOMETRY_MAGIC {
            return None;
        }
    }
    let slot_count = read_u32_le(&geom, 44).max(1);
    let logical = read_super_partitions(&super_dev).ok()?;

    let mut used_bytes = 0u64;
    let mut partitions: Vec<meridian_core::SuperPartitionEntry> = logical
        .into_iter()
        .map(|p| {
            let sz: u64 = p
                .extents
                .iter()
                .map(|e| e.num_sectors.saturating_mul(512))
                .sum();
            used_bytes = used_bytes.saturating_add(sz);
            let mapped = Path::new(&format!("/dev/block/mapper/{}", p.name)).exists();
            meridian_core::SuperPartitionEntry {
                name: p.name,
                size_bytes: sz,
                mapped,
            }
        })
        .collect();
    partitions.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes));

    Some(meridian_core::SuperLayoutInfo {
        total_bytes,
        used_bytes,
        slot_count,
        partitions,
    })
}

pub(crate) fn init_dm_buf(buf: &mut [u8], name: &str, flags: u32, target_count: u32) {
    let total_len = buf.len() as u32;
    buf.fill(0);
    // version = [4, 0, 0]
    buf[0..4].copy_from_slice(&4u32.to_le_bytes());
    buf[12..16].copy_from_slice(&total_len.to_le_bytes());
    buf[16..20].copy_from_slice(&(DM_IOCTL_SIZE as u32).to_le_bytes());
    buf[20..24].copy_from_slice(&target_count.to_le_bytes());
    buf[28..32].copy_from_slice(&flags.to_le_bytes());
    let nb = name.as_bytes();
    let n = nb.len().min(127);
    buf[48..48 + n].copy_from_slice(&nb[..n]);
}

pub(crate) fn open_dm_control() -> Result<File> {
    for p in ["/dev/device-mapper", "/dev/mapper/control"] {
        if Path::new(p).exists() {
            return OpenOptions::new()
                .read(true)
                .write(true)
                .open(p)
                .with_context(|| format!("open {p}"));
        }
    }
    bail!("no /dev/device-mapper control node")
}

pub(crate) fn ensure_block_node(path: &str, dev_t: u64) -> Result<()> {
    if let Some(parent) = Path::new(path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if Path::new(path).exists() {
        return Ok(());
    }
    let cpath = CString::new(path)?;
    let rc = unsafe { libc::mknod(cpath.as_ptr(), libc::S_IFBLK | 0o600, dev_t as libc::dev_t) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EEXIST) {
            bail!("mknod {path} failed: {err}");
        }
    }
    Ok(())
}

/// Map a single logical partition (e.g. `vendor_dlkm_a`) from `super` via `/dev/device-mapper`
/// and create `/dev/block/mapper/<name>`. Returns the device path on success.
pub fn map_logical_partition(part_name: &str) -> Result<String> {
    let mapper_path = format!("/dev/block/mapper/{part_name}");
    if Path::new(&mapper_path).exists() {
        return Ok(mapper_path);
    }

    let super_dev = find_super_block_dev().ok_or_else(|| anyhow::anyhow!("no super device"))?;
    let super_meta = std::fs::metadata(&super_dev)?;
    let super_rdev = super_meta.rdev();
    let super_major = libc::major(super_rdev);
    let super_minor = libc::minor(super_rdev);

    let parts = read_super_partitions(&super_dev)?;
    let part = parts
        .into_iter()
        .find(|p| p.name == part_name)
        .ok_or_else(|| anyhow::anyhow!("partition {part_name} not found in super"))?;

    let dm = open_dm_control()?;
    let fd = dm.as_raw_fd();

    // 1. Check if DM device already exists, else DM_DEV_CREATE
    let mut hdr = [0u8; DM_IOCTL_SIZE];
    init_dm_buf(&mut hdr, part_name, DM_READONLY_FLAG, 0);
    let status_rc = unsafe { libc::ioctl(fd, DM_DEV_STATUS as _, hdr.as_mut_ptr()) };
    if status_rc != 0 {
        init_dm_buf(&mut hdr, part_name, DM_READONLY_FLAG, 0);
        let rc = unsafe { libc::ioctl(fd, DM_DEV_CREATE as _, hdr.as_mut_ptr()) };
        if rc != 0 {
            bail!(
                "DM_DEV_CREATE({part_name}) failed: {}",
                std::io::Error::last_os_error()
            );
        }

        // 2. Build DM_TABLE_LOAD buffer with linear targets
        let mut target_payload = Vec::new();
        let mut logical_sector: u64 = 0;
        let mut target_count: u32 = 0;
        for ext in &part.extents {
            let (ttype, param) = if ext.target_type == LP_TARGET_TYPE_LINEAR {
                (
                    "linear",
                    format!("{super_major}:{super_minor} {}", ext.physical_sector),
                )
            } else {
                ("zero", String::new())
            };
            let param_len = param.len() + 1; // NUL
            let entry_len = (40 + param_len + 7) & !7; // 8-byte aligned
            let mut entry = vec![0u8; entry_len];
            entry[0..8].copy_from_slice(&logical_sector.to_le_bytes());
            entry[8..16].copy_from_slice(&ext.num_sectors.to_le_bytes());
            entry[20..24].copy_from_slice(&(entry_len as u32).to_le_bytes());
            let tb = ttype.as_bytes();
            entry[24..24 + tb.len()].copy_from_slice(tb);
            entry[40..40 + param.len()].copy_from_slice(param.as_bytes());
            target_payload.extend_from_slice(&entry);
            logical_sector += ext.num_sectors;
            target_count += 1;
        }

        let mut load_buf = vec![0u8; DM_IOCTL_SIZE + target_payload.len()];
        init_dm_buf(&mut load_buf, part_name, DM_READONLY_FLAG, target_count);
        load_buf[DM_IOCTL_SIZE..].copy_from_slice(&target_payload);
        let rc = unsafe { libc::ioctl(fd, DM_TABLE_LOAD as _, load_buf.as_mut_ptr()) };
        if rc != 0 {
            bail!(
                "DM_TABLE_LOAD({part_name}) failed: {}",
                std::io::Error::last_os_error()
            );
        }

        // 3. DM_DEV_SUSPEND with flags=0 resumes and activates the live table
        init_dm_buf(&mut hdr, part_name, DM_READONLY_FLAG, 0);
        let rc = unsafe { libc::ioctl(fd, DM_DEV_SUSPEND as _, hdr.as_mut_ptr()) };
        if rc != 0 {
            bail!(
                "DM_DEV_SUSPEND/resume({part_name}) failed: {}",
                std::io::Error::last_os_error()
            );
        }
    }

    let dm_dev = read_u64_le(&hdr, 40);
    let dm_minor = libc::minor(dm_dev as libc::dev_t);
    let _ = ensure_block_node(&format!("/dev/block/dm-{dm_minor}"), dm_dev);
    ensure_block_node(&mapper_path, dm_dev)?;
    lp_log(&format!(
        "mapped {part_name} -> {mapper_path} (dm-{dm_minor}, {} extents)",
        part.extents.len()
    ));
    Ok(mapper_path)
}

pub(crate) fn is_mounted(mp: &str) -> bool {
    std::fs::read_to_string("/proc/mounts")
        .unwrap_or_default()
        .lines()
        .any(|l| l.split_whitespace().nth(1) == Some(mp))
}

pub(crate) fn mount_ro(dev: &str, mp: &str) -> bool {
    if is_mounted(mp) {
        return true;
    }
    let _ = std::fs::create_dir_all(mp);
    for fs in ["erofs", "ext4", "f2fs"] {
        if let Ok(st) = Command::new("mount")
            .args(["-t", fs, "-o", "ro", dev, mp])
            .status()
        {
            if st.success() {
                lp_log(&format!("mounted {dev} ({fs}, ro) -> {mp}"));
                return true;
            }
        }
    }
    false
}

fn parse_modules_dep(mod_dir: &Path) -> HashMap<String, Vec<String>> {
    let mut map = HashMap::new();
    let Ok(txt) = std::fs::read_to_string(mod_dir.join("modules.dep")) else {
        return map;
    };
    for line in txt.lines() {
        let Some((lhs, rhs)) = line.split_once(':') else {
            continue;
        };
        let target = Path::new(lhs.trim())
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        if target.is_empty() {
            continue;
        }
        let deps: Vec<String> = rhs
            .split_whitespace()
            .filter_map(|p| Path::new(p).file_name().and_then(|s| s.to_str()))
            .map(|s| s.to_lowercase())
            .collect();
        map.insert(target, deps);
    }
    map
}

fn collect_ko(dir: &Path, depth: u8, out: &mut HashMap<String, PathBuf>) {
    if depth == 0 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_ko(&p, depth - 1, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("ko") {
            if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                out.entry(name.to_lowercase()).or_insert(p);
            }
        }
    }
}

fn insmod_with_deps(
    key: &str,
    ko_map: &HashMap<String, PathBuf>,
    dep_map: &HashMap<String, Vec<String>>,
    visited: &mut HashSet<String>,
    loaded: &mut usize,
) {
    if !visited.insert(key.to_string()) {
        return;
    }
    if let Some(deps) = dep_map.get(key) {
        for dep in deps {
            insmod_with_deps(dep, ko_map, dep_map, visited, loaded);
        }
    }
    if let Some(path) = ko_map.get(key) {
        if let Ok(st) = Command::new("insmod").arg(path).status() {
            if st.success() {
                *loaded += 1;
                lp_log(&format!("insmod ok: {key}"));
            }
        }
    }
}

/// Ensure read-only system/vendor/odm partitions from `super` are mounted for
/// Skyward-style native HAL reuse (servicemanager, linker64, KeyMint, Weaver, Gatekeeper).
pub fn mount_super_for_hal_reuse() -> Vec<String> {
    let slot = Command::new("getprop")
        .arg("ro.boot.slot_suffix")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    let mut mounted = Vec::new();
    for (base, mp) in [
        ("system", "/system_root"),
        ("system_ext", "/system_ext"),
        ("vendor", "/vendor"),
        ("odm", "/odm"),
        ("vendor_dlkm", "/vendor_dlkm"),
        ("system_dlkm", "/system_dlkm"),
    ] {
        if is_mounted(mp) {
            mounted.push(mp.to_string());
            continue;
        }
        let mut names = vec![base.to_string()];
        if !slot.is_empty() {
            names.insert(0, format!("{base}{slot}"));
        }
        for name in &names {
            if let Ok(dev) = map_logical_partition(name) {
                if mount_ro(&dev, mp) {
                    mounted.push(mp.to_string());
                    break;
                }
            }
        }
    }
    mounted
}

/// Early boot helper: map & mount read-only `vendor_dlkm` / `vendor` / `odm` from `super`,
/// configure kernel firmware search path, load touchscreen modules if missing, and re-bind
/// `cs40l26` haptics so firmware loads cleanly from `/vendor/firmware`.
pub fn bootstrap_dynamic_hardware() {
    let slot = Command::new("getprop")
        .arg("ro.boot.slot_suffix")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    for (base, mp) in [
        ("system_dlkm", "/system_dlkm"),
        ("vendor_dlkm", "/vendor_dlkm"),
        ("vendor", "/vendor"),
        ("odm", "/odm"),
    ] {
        let mut names = vec![base.to_string()];
        if !slot.is_empty() {
            names.insert(0, format!("{base}{slot}"));
        }
        for name in &names {
            if let Ok(dev) = map_logical_partition(name) {
                if mount_ro(&dev, mp) {
                    break;
                }
            }
        }
    }

    // Point kernel firmware_class loader to /vendor/firmware so cs40l26 / touch / wlan firmware loads
    if Path::new("/vendor/firmware").is_dir() {
        let _ = std::fs::write("/sys/module/firmware_class/parameters/path", "/vendor/firmware");
    }

    // Load touchscreen kernel modules from /vendor_dlkm if no touchscreen input device is present yet
    let has_touch = std::fs::read_to_string("/proc/bus/input/devices")
        .map(|s| {
            let low = s.to_lowercase();
            low.contains("touch") || low.contains("sec_ts") || low.contains("goodix") || low.contains("fts")
        })
        .unwrap_or(false);

    if !has_touch {
        let mut ko_map = HashMap::new();
        for d in [
            "/vendor_dlkm/lib/modules",
            "/vendor/lib/modules",
            "/lib/modules",
        ] {
            collect_ko(Path::new(d), 4, &mut ko_map);
        }
        let mut dep_map = parse_modules_dep(Path::new("/vendor_dlkm/lib/modules"));
        for (k, v) in parse_modules_dep(Path::new("/vendor/lib/modules")) {
            dep_map.entry(k).or_insert(v);
        }
        for (k, v) in parse_modules_dep(Path::new("/lib/modules")) {
            dep_map.entry(k).or_insert(v);
        }

        let touch_patterns = [
            "xiaomi_touch",
            "mi_touch",
            "goodix",
            "focaltech",
            "fts_touch",
            "gt9",
            "synaptics",
            "novatek",
            "nt36",
            "ilitek",
            "himax",
            "sec_ts",
            "touchscreen",
            "_ts.ko",
            "_tp.ko",
        ];
        let mut candidates: Vec<String> = ko_map
            .keys()
            .filter(|k| touch_patterns.iter().any(|p| k.contains(p)))
            .cloned()
            .collect();
        // Load core hub (xiaomi_touch) first, then panel IC drivers
        candidates.sort_by_key(|k| if k.contains("xiaomi_touch") { 0 } else { 1 });

        let mut visited = HashSet::new();
        let mut loaded = 0usize;
        for c in &candidates {
            insmod_with_deps(c, &ko_map, &dep_map, &mut visited, &mut loaded);
        }
        if loaded > 0 {
            lp_log(&format!("loaded {loaded} touch module(s) from vendor_dlkm"));
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }

    // Re-probe cs40l26 I2C haptics if driver is loaded but failed earlier due to missing firmware
    let cs40_fw_dir = ["/odm/firmware", "/vendor/firmware"]
        .into_iter()
        .find(|d| Path::new(d).join("cs40l26.wmfw").exists());
    if let Some(fw_dir) = cs40_fw_dir {
        let _ = std::fs::write("/sys/module/firmware_class/parameters/path", fw_dir);
        let drv_bind = Path::new("/sys/bus/i2c/drivers/cs40l26/bind");
        if drv_bind.exists() {
            if let Ok(entries) = std::fs::read_dir("/sys/bus/i2c/devices") {
                for e in entries.flatten() {
                    let p = e.path();
                    let name = std::fs::read_to_string(p.join("name")).unwrap_or_default();
                    if name.trim().to_lowercase().contains("cs40l26") && !p.join("driver").exists() {
                        let dev_id = e.file_name().to_string_lossy().to_string();
                        if std::fs::write(drv_bind, dev_id.as_bytes()).is_ok() {
                            lp_log(&format!("re-bound cs40l26 i2c device {dev_id} with {fw_dir}"));
                            std::thread::sleep(std::time::Duration::from_millis(250));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dm_ioctl_header_is_312_bytes() {
        let mut buf = [0u8; DM_IOCTL_SIZE];
        init_dm_buf(&mut buf, "vendor_dlkm_a", DM_READONLY_FLAG, 1);
        assert_eq!(buf.len(), 312);
        assert_eq!(read_u32_le(&buf, 0), 4);
        assert_eq!(read_u32_le(&buf, 12), 312);
        assert_eq!(read_u32_le(&buf, 16), 312);
        assert_eq!(read_u32_le(&buf, 20), 1);
        assert_eq!(read_u32_le(&buf, 28), DM_READONLY_FLAG);
        assert_eq!(DM_DEV_REMOVE, 0xC138_FD04);
    }
}
