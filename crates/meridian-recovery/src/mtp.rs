//! Clean-room standalone userspace USB FunctionFS + MTP 1.1 Responder daemon in pure Rust.
//! Writes Linux FunctionFS v2 descriptors to `/dev/usb-ffs/mtp/ep0` and serves `/data/media/0`
//! (or `/sdcard`) over Bulk IN/OUT endpoints (`ep1`/`ep2`) with zero C/C++ dependencies.

use anyhow::{bail, Result};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;

// MTP Container Types
const CONT_CMD: u16 = 1;
const CONT_DATA: u16 = 2;
const CONT_RESP: u16 = 3;

// MTP Operation Codes
const OP_GET_DEVICE_INFO: u16 = 0x1001;
const OP_OPEN_SESSION: u16 = 0x1002;
const OP_CLOSE_SESSION: u16 = 0x1003;
const OP_GET_STORAGE_IDS: u16 = 0x1004;
const OP_GET_STORAGE_INFO: u16 = 0x1005;
const OP_GET_NUM_OBJECTS: u16 = 0x1006;
const OP_GET_OBJECT_HANDLES: u16 = 0x1007;
const OP_GET_OBJECT_INFO: u16 = 0x1008;
const OP_GET_OBJECT: u16 = 0x1009;
const OP_DELETE_OBJECT: u16 = 0x100B;
const OP_SEND_OBJECT_INFO: u16 = 0x100C;
const OP_SEND_OBJECT: u16 = 0x100D;
const OP_GET_DEVICE_PROP_DESC: u16 = 0x1014;
const OP_GET_DEVICE_PROP_VALUE: u16 = 0x1015;
const OP_GET_PARTIAL_OBJECT: u16 = 0x101B;
const OP_GET_PARTIAL_OBJECT_64: u16 = 0x95C1;
const OP_GET_OBJECT_PROPS_SUPPORTED: u16 = 0x9801;
const OP_GET_OBJECT_PROP_DESC: u16 = 0x9802;
const OP_GET_OBJECT_PROP_VALUE: u16 = 0x9803;
const OP_SET_OBJECT_PROP_VALUE: u16 = 0x9804;
const OP_GET_OBJECT_PROP_LIST: u16 = 0x9805;

// MTP Response Codes
const RESP_OK: u16 = 0x2001;
const RESP_GENERAL_ERROR: u16 = 0x2002;
const RESP_OP_NOT_SUPPORTED: u16 = 0x2005;
const RESP_INVALID_STORAGE_ID: u16 = 0x2008;
const RESP_INVALID_OBJECT_HANDLE: u16 = 0x2009;
const RESP_DEVICE_PROP_NOT_SUPPORTED: u16 = 0x200A;
const RESP_OBJECT_PROP_NOT_SUPPORTED: u16 = 0xA80A;
const RESP_INVALID_OBJECT_PROP_VALUE: u16 = 0xA803;

// USB FunctionFS ep0 control events + MTP class-specific requests (MTP 1.1 Appendix D)
const FFS_EVENT_SIZE: usize = 12;
const FUNCTIONFS_SETUP: u8 = 4;
const MTP_REQ_CANCEL: u8 = 0x64;
const MTP_REQ_DEVICE_RESET: u8 = 0x66;
const MTP_REQ_GET_DEVICE_STATUS: u8 = 0x67;

// MTP Object Property Codes & Data Types
const PROP_STORAGE_ID: u16 = 0xDC01;
const PROP_OBJECT_FORMAT: u16 = 0xDC02;
const PROP_PROTECTION_STATUS: u16 = 0xDC03;
const PROP_OBJECT_SIZE: u16 = 0xDC04;
const PROP_OBJECT_FILE_NAME: u16 = 0xDC07;
const PROP_DATE_MODIFIED: u16 = 0xDC09;
const PROP_PARENT_OBJECT: u16 = 0xDC0B;
const PROP_PERSISTENT_UID: u16 = 0xDC41;
const PROP_NAME: u16 = 0xDC44;

const DT_UINT16: u16 = 0x0004;
const DT_UINT32: u16 = 0x0006;
const DT_UINT64: u16 = 0x0008;
const DT_UINT128: u16 = 0x000A;
const DT_STR: u16 = 0xFFFF;

const SUPPORTED_OBJECT_PROPS: &[u16] = &[
    PROP_STORAGE_ID,
    PROP_OBJECT_FORMAT,
    PROP_PROTECTION_STATUS,
    PROP_OBJECT_SIZE,
    PROP_OBJECT_FILE_NAME,
    PROP_DATE_MODIFIED,
    PROP_PARENT_OBJECT,
    PROP_PERSISTENT_UID,
    PROP_NAME,
];

const STORAGE_ID_INTERNAL: u32 = 0x0001_0001;
const FMT_UNDEFINED: u16 = 0x3000;
const FMT_ASSOCIATION: u16 = 0x3001;

// Bulk transfer chunk size: 64 KiB (exact multiple of 64B FS, 512B HS, and 1024B SS wMaxPacketSize)
const BULK_CHUNK_SIZE: usize = 65536;

// Linux FunctionFS v2 constants
const FUNCTIONFS_DESCRIPTORS_MAGIC_V2: u32 = 3;
const FUNCTIONFS_STRINGS_MAGIC: u32 = 2;
const FUNCTIONFS_HAS_FS_DESC: u32 = 1;
const FUNCTIONFS_HAS_HS_DESC: u32 = 2;
const FUNCTIONFS_HAS_SS_DESC: u32 = 4;
// _IOR('g', 130, struct usb_endpoint_descriptor[9 bytes])
const FUNCTIONFS_ENDPOINT_DESC: libc::c_ulong = 0x8009_6782;

fn build_ffs_descriptors() -> Vec<u8> {
    // Standard USB Interface Descriptor (9 bytes): MTP (Still Image class 0x06 / 0x01 / 0x01)
    let intf: [u8; 9] = [9, 0x04, 0, 0, 3, 0x06, 0x01, 0x01, 1];
    // FS Endpoints (7 bytes each): Bulk IN 0x81 (64B), Bulk OUT 0x02 (64B), Int IN 0x83 (28B)
    let fs_in: [u8; 7] = [7, 0x05, 0x81, 0x02, 64, 0, 0];
    let fs_out: [u8; 7] = [7, 0x05, 0x02, 0x02, 64, 0, 0];
    let fs_int: [u8; 7] = [7, 0x05, 0x83, 0x03, 28, 0, 6];
    // HS Endpoints (7 bytes each): Bulk IN/OUT 512B
    let hs_in: [u8; 7] = [7, 0x05, 0x81, 0x02, 0x00, 0x02, 0];
    let hs_out: [u8; 7] = [7, 0x05, 0x02, 0x02, 0x00, 0x02, 0];
    let hs_int: [u8; 7] = [7, 0x05, 0x83, 0x03, 28, 0, 6];
    // SS Endpoints (7B + 6B SS Companion each): Bulk IN/OUT 1024B
    let ss_in: [u8; 7] = [7, 0x05, 0x81, 0x02, 0x00, 0x04, 0];
    let ss_out: [u8; 7] = [7, 0x05, 0x02, 0x02, 0x00, 0x04, 0];
    let ss_int: [u8; 7] = [7, 0x05, 0x83, 0x03, 28, 0, 6];
    let ss_comp_bulk: [u8; 6] = [6, 0x30, 15, 0, 0, 0];
    let ss_comp_int: [u8; 6] = [6, 0x30, 0, 0, 28, 0];

    let mut body = Vec::with_capacity(160);
    // FS count = 4, HS count = 4, SS count = 7
    body.extend_from_slice(&4u32.to_le_bytes());
    body.extend_from_slice(&4u32.to_le_bytes());
    body.extend_from_slice(&7u32.to_le_bytes());
    // FS
    body.extend_from_slice(&intf);
    body.extend_from_slice(&fs_in);
    body.extend_from_slice(&fs_out);
    body.extend_from_slice(&fs_int);
    // HS
    body.extend_from_slice(&intf);
    body.extend_from_slice(&hs_in);
    body.extend_from_slice(&hs_out);
    body.extend_from_slice(&hs_int);
    // SS
    body.extend_from_slice(&intf);
    body.extend_from_slice(&ss_in);
    body.extend_from_slice(&ss_comp_bulk);
    body.extend_from_slice(&ss_out);
    body.extend_from_slice(&ss_comp_bulk);
    body.extend_from_slice(&ss_int);
    body.extend_from_slice(&ss_comp_int);

    let total_len = (12 + body.len()) as u32;
    let flags = FUNCTIONFS_HAS_FS_DESC | FUNCTIONFS_HAS_HS_DESC | FUNCTIONFS_HAS_SS_DESC;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&FUNCTIONFS_DESCRIPTORS_MAGIC_V2.to_le_bytes());
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn build_ffs_strings() -> Vec<u8> {
    let s = b"MTP\0";
    let total_len = (16 + 2 + s.len()) as u32;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&FUNCTIONFS_STRINGS_MAGIC.to_le_bytes());
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // str_count = 1
    out.extend_from_slice(&1u32.to_le_bytes()); // lang_count = 1
    out.extend_from_slice(&0x0409u16.to_le_bytes()); // en-US
    out.extend_from_slice(s);
    out
}

fn push_mtp_str(buf: &mut Vec<u8>, s: &str) {
    if s.is_empty() {
        buf.push(0);
        return;
    }
    let utf16: Vec<u16> = s.encode_utf16().take(254).collect();
    buf.push((utf16.len() + 1) as u8);
    for u in utf16 {
        buf.extend_from_slice(&u.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());
}

fn read_mtp_str(data: &[u8], pos: &mut usize) -> String {
    if *pos >= data.len() {
        return String::new();
    }
    let count = data[*pos] as usize;
    *pos += 1;
    if count == 0 || *pos + count * 2 > data.len() {
        return String::new();
    }
    let mut u16s = Vec::with_capacity(count);
    for _ in 0..count {
        let v = u16::from_le_bytes([data[*pos], data[*pos + 1]]);
        *pos += 2;
        if v != 0 {
            u16s.push(v);
        }
    }
    String::from_utf16_lossy(&u16s)
}

/// Encode the MTP 1.1 container total length field.
/// Per MTP 1.1 specification, any container whose total byte length is `>= 0xFFFFFFFF`
/// MUST encode `0xFFFFFFFF` in the 32-bit `ContainerLength` header field.
fn encode_container_len(payload_len: u64) -> u32 {
    let total = 12u64.saturating_add(payload_len);
    if total >= u32::MAX as u64 {
        u32::MAX
    } else {
        total as u32
    }
}

/// Abstraction over the USB Bulk IN endpoint (`ep1`) so protocol framing, chunking,
/// and ZLP termination are 100% unit-testable without real USB hardware.
trait MtpInEndpoint {
    /// Submit one USB Bulk IN transfer. Must be called with exact multiples of
    /// `max_packet_size()` for all non-final chunks so FunctionFS does not emit a
    /// premature short packet that terminates the Bulk IN transaction!
    fn write_packet(&mut self, data: &[u8]) -> std::io::Result<()>;
    /// Submit a Zero-Length Packet (ZLP) on Bulk IN when total transfer length is
    /// an exact non-zero multiple of `max_packet_size()`.
    fn write_zlp(&mut self) -> std::io::Result<()>;
    /// Active USB Bulk IN `wMaxPacketSize` (64 FS, 512 HS, 1024 SS).
    fn max_packet_size(&self) -> usize;
}

struct FfsInEndpoint {
    file: File,
}

impl FfsInEndpoint {
    fn new(file: File) -> Self {
        Self { file }
    }

    fn detect_mps(&self) -> usize {
        // 1. Prefer Linux FunctionFS FUNCTIONFS_ENDPOINT_DESC ioctl on ep1
        let mut desc = [0u8; 9];
        let rc = unsafe {
            libc::ioctl(
                self.file.as_raw_fd(),
                FUNCTIONFS_ENDPOINT_DESC as _,
                desc.as_mut_ptr(),
            )
        };
        if rc == 0 {
            let mps = (u16::from_le_bytes([desc[4], desc[5]]) & 0x07FF) as usize;
            if mps == 64 || mps == 512 || mps == 1024 {
                return mps;
            }
        }
        // 2. Fallback: read negotiated link speed from /sys/class/udc/*/current_speed
        if let Ok(entries) = std::fs::read_dir("/sys/class/udc") {
            for e in entries.flatten() {
                let sp_path = e.path().join("current_speed");
                if let Ok(s) = std::fs::read_to_string(sp_path) {
                    let s = s.trim();
                    if s.starts_with("super-speed") {
                        return 1024;
                    } else if s == "high-speed" {
                        return 512;
                    } else if s == "full-speed" {
                        return 64;
                    }
                }
            }
        }
        512
    }
}

impl MtpInEndpoint for FfsInEndpoint {
    fn write_packet(&mut self, data: &[u8]) -> std::io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        // Single write() syscall per Bulk URB so FunctionFS never splits a chunk
        // into an unintended short packet.
        let mut off = 0usize;
        while off < data.len() {
            let n = self.file.write(&data[off..])?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "ep1 bulk IN write returned 0",
                ));
            }
            off += n;
        }
        Ok(())
    }

    fn write_zlp(&mut self) -> std::io::Result<()> {
        let rc = unsafe { libc::write(self.file.as_raw_fd(), std::ptr::null(), 0) };
        if rc < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn max_packet_size(&self) -> usize {
        self.detect_mps()
    }
}

fn send_container<E: MtpInEndpoint>(
    ep_in: &mut E,
    ctype: u16,
    code: u16,
    tx: u32,
    payload: &[u8],
) -> std::io::Result<()> {
    let total_len = 12 + payload.len();
    let header_len = encode_container_len(payload.len() as u64);
    let mps = ep_in.max_packet_size().max(64);

    if total_len <= BULK_CHUNK_SIZE {
        let mut pkt = Vec::with_capacity(total_len);
        pkt.extend_from_slice(&header_len.to_le_bytes());
        pkt.extend_from_slice(&ctype.to_le_bytes());
        pkt.extend_from_slice(&code.to_le_bytes());
        pkt.extend_from_slice(&tx.to_le_bytes());
        pkt.extend_from_slice(payload);
        ep_in.write_packet(&pkt)?;
    } else {
        // Large metadata payload (> 64 KiB): pack header + first payload bytes into
        // an exact BULK_CHUNK_SIZE write so no premature short packet is emitted.
        let mut chunk = vec![0u8; BULK_CHUNK_SIZE];
        chunk[0..4].copy_from_slice(&header_len.to_le_bytes());
        chunk[4..6].copy_from_slice(&ctype.to_le_bytes());
        chunk[6..8].copy_from_slice(&code.to_le_bytes());
        chunk[8..12].copy_from_slice(&tx.to_le_bytes());
        let first_take = BULK_CHUNK_SIZE - 12;
        chunk[12..].copy_from_slice(&payload[..first_take]);
        ep_in.write_packet(&chunk)?;

        let mut off = first_take;
        while off < payload.len() {
            let end = (off + BULK_CHUNK_SIZE).min(payload.len());
            ep_in.write_packet(&payload[off..end])?;
            off = end;
        }
    }

    if total_len > 0 && total_len % mps == 0 {
        ep_in.write_zlp()?;
    }
    Ok(())
}

/// Stream an MTP Data Container from `reader` of exact byte length `data_len` over Bulk IN.
/// Packs the 12-byte MTP container header into the FIRST Bulk IN transfer buffer and buffers
/// intermediate reads to exact `BULK_CHUNK_SIZE` (64 KiB, multiple of 512B/1024B) so Linux
/// FunctionFS never emits a premature short packet! Appends a ZLP when `12 + data_len` is an
/// exact multiple of `ep_in.max_packet_size()`.
fn send_data_stream<E: MtpInEndpoint, R: Read>(
    ep_in: &mut E,
    code: u16,
    tx: u32,
    reader: &mut R,
    data_len: u64,
    cancel: &AtomicBool,
) -> std::io::Result<u64> {
    let header_len = encode_container_len(data_len);
    let mps = ep_in.max_packet_size().max(64);
    let mut buf = vec![0u8; BULK_CHUNK_SIZE];
    buf[0..4].copy_from_slice(&header_len.to_le_bytes());
    buf[4..6].copy_from_slice(&CONT_DATA.to_le_bytes());
    buf[6..8].copy_from_slice(&code.to_le_bytes());
    buf[8..12].copy_from_slice(&tx.to_le_bytes());

    let mut filled = 12usize;
    let mut remaining = data_len;
    let mut total_sent = 0u64;

    loop {
        // Fill `buf` up to BULK_CHUNK_SIZE (or until all `remaining` bytes are read)
        while remaining > 0 && filled < BULK_CHUNK_SIZE {
            let want = (BULK_CHUNK_SIZE - filled).min(remaining as usize);
            match reader.read(&mut buf[filled..filled + want]) {
                Ok(0) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "source file truncated during MTP read",
                    ));
                }
                Ok(r) => {
                    filled += r;
                    remaining -= r as u64;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }

        if filled > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "MTP transfer cancelled by host",
                ));
            }
            ep_in.write_packet(&buf[..filled])?;
            total_sent += filled as u64;
            filled = 0;
        }

        if remaining == 0 {
            break;
        }
    }

    if total_sent > 0 && (total_sent % mps as u64) == 0 {
        ep_in.write_zlp()?;
    }
    Ok(data_len)
}

fn send_resp<E: MtpInEndpoint>(
    ep_in: &mut E,
    code: u16,
    tx: u32,
    params: &[u32],
) -> std::io::Result<()> {
    let mut p = Vec::with_capacity(params.len() * 4);
    for &v in params {
        p.extend_from_slice(&v.to_le_bytes());
    }
    send_container(ep_in, CONT_RESP, code, tx, &p)
}

fn prop_datatype(prop_code: u16) -> Option<u16> {
    match prop_code {
        PROP_STORAGE_ID | PROP_PARENT_OBJECT => Some(DT_UINT32),
        PROP_OBJECT_FORMAT | PROP_PROTECTION_STATUS => Some(DT_UINT16),
        PROP_OBJECT_SIZE => Some(DT_UINT64),
        PROP_PERSISTENT_UID => Some(DT_UINT128),
        PROP_OBJECT_FILE_NAME | PROP_NAME | PROP_DATE_MODIFIED => Some(DT_STR),
        _ => None,
    }
}

fn push_prop_value(
    out: &mut Vec<u8>,
    prop_code: u16,
    handle: u32,
    path: &Path,
    meta: &std::fs::Metadata,
    idx: &ObjectIndex,
) -> bool {
    let is_dir = meta.is_dir();
    match prop_code {
        PROP_STORAGE_ID => out.extend_from_slice(&STORAGE_ID_INTERNAL.to_le_bytes()),
        PROP_OBJECT_FORMAT => {
            let fmt = if is_dir { FMT_ASSOCIATION } else { FMT_UNDEFINED };
            out.extend_from_slice(&fmt.to_le_bytes());
        }
        PROP_PROTECTION_STATUS => out.extend_from_slice(&0u16.to_le_bytes()),
        PROP_OBJECT_SIZE => {
            let sz: u64 = if is_dir { 0 } else { meta.len() };
            out.extend_from_slice(&sz.to_le_bytes());
        }
        PROP_OBJECT_FILE_NAME | PROP_NAME => {
            let fname = path.file_name().unwrap_or_default().to_string_lossy();
            push_mtp_str(out, &fname);
        }
        PROP_DATE_MODIFIED => push_mtp_str(out, &mtp_datetime(meta)),
        PROP_PARENT_OBJECT => {
            let parent_h = path
                .parent()
                .and_then(|p| {
                    if p == idx.root {
                        Some(0)
                    } else {
                        idx.path_to_id.get(p).copied()
                    }
                })
                .unwrap_or(0);
            out.extend_from_slice(&parent_h.to_le_bytes());
        }
        PROP_PERSISTENT_UID => {
            // Deterministic 128-bit UID scoped to this MTP storage + handle
            let mut uid = [0u8; 16];
            uid[0..4].copy_from_slice(&handle.to_le_bytes());
            uid[4..8].copy_from_slice(&STORAGE_ID_INTERNAL.to_le_bytes());
            out.extend_from_slice(&uid);
        }
        _ => return false,
    }
    true
}

struct ObjectIndex {
    root: PathBuf,
    next_id: u32,
    id_to_path: HashMap<u32, PathBuf>,
    path_to_id: HashMap<PathBuf, u32>,
    pending_send: Option<(PathBuf, bool)>,
    cancel: Arc<AtomicBool>,
}

/// MTP `DateTime` string (`YYYYMMDDThhmmss`, UTC) from a Unix timestamp.
fn mtp_datetime_from_secs(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Howard Hinnant civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}{m:02}{d:02}T{h:02}{mi:02}{s:02}")
}

fn mtp_datetime(meta: &std::fs::Metadata) -> String {
    let secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    mtp_datetime_from_secs(secs)
}

enum Ep0Reply {
    DataIn(Vec<u8>),
    AckOut { read_len: usize },
    Stall,
}

/// Handle MTP class-specific control requests so Windows cancel / reset never hangs the bus.
fn handle_ep0_setup(setup: &[u8; 8], cancel: &AtomicBool) -> Ep0Reply {
    let bm = setup[0];
    let req = setup[1];
    let w_length = u16::from_le_bytes([setup[6], setup[7]]) as usize;
    let dir_in = bm & 0x80 != 0;
    if (bm & 0x60) != 0x20 {
        return Ep0Reply::Stall;
    }
    match req {
        MTP_REQ_CANCEL | MTP_REQ_DEVICE_RESET if !dir_in => {
            cancel.store(true, Ordering::Relaxed);
            Ep0Reply::AckOut { read_len: w_length }
        }
        MTP_REQ_GET_DEVICE_STATUS if dir_in => {
            let mut d = Vec::with_capacity(4);
            d.extend_from_slice(&4u16.to_le_bytes());
            d.extend_from_slice(&RESP_OK.to_le_bytes());
            d.truncate(w_length);
            Ep0Reply::DataIn(d)
        }
        _ => Ep0Reply::Stall,
    }
}

fn ep0_control_loop(mut ep0: File, running: Arc<AtomicBool>, cancel: Arc<AtomicBool>) {
    let mut buf = [0u8; FFS_EVENT_SIZE * 4];
    while running.load(Ordering::Relaxed) {
        let n = match ep0.read(&mut buf) {
            Ok(0) => {
                thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            Ok(n) => n,
            Err(_) => {
                thread::sleep(std::time::Duration::from_millis(50));
                continue;
            }
        };
        for ev in buf[..n].chunks_exact(FFS_EVENT_SIZE) {
            if ev[8] != FUNCTIONFS_SETUP {
                continue;
            }
            let setup: [u8; 8] = ev[0..8].try_into().unwrap();
            match handle_ep0_setup(&setup, &cancel) {
                Ep0Reply::DataIn(d) => {
                    let _ = ep0.write(&d);
                }
                Ep0Reply::AckOut { read_len } => {
                    let mut tmp = vec![0u8; read_len];
                    let _ = ep0.read(&mut tmp);
                }
                Ep0Reply::Stall => {
                    // FunctionFS: read() stalls an IN request, write() stalls an OUT request
                    if setup[0] & 0x80 != 0 {
                        let _ = ep0.read(&mut [0u8; 0]);
                    } else {
                        let _ = ep0.write(&[]);
                    }
                }
            }
        }
    }
}

impl ObjectIndex {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            next_id: 1,
            id_to_path: HashMap::new(),
            path_to_id: HashMap::new(),
            pending_send: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Re-map a renamed object (and any descendants) to its new path, keeping handles stable.
    fn rename(&mut self, old: &Path, new: &Path) {
        let affected: Vec<(u32, PathBuf)> = self
            .id_to_path
            .iter()
            .filter(|(_, p)| p.starts_with(old))
            .map(|(id, p)| (*id, p.clone()))
            .collect();
        for (id, p) in affected {
            let rel = p.strip_prefix(old).map(|r| r.to_path_buf()).unwrap_or_default();
            let np = if rel.as_os_str().is_empty() { new.to_path_buf() } else { new.join(rel) };
            self.path_to_id.remove(&p);
            self.path_to_id.insert(np.clone(), id);
            self.id_to_path.insert(id, np);
        }
    }

    fn intern(&mut self, p: PathBuf) -> u32 {
        if let Some(&id) = self.path_to_id.get(&p) {
            return id;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.id_to_path.insert(id, p.clone());
        self.path_to_id.insert(p, id);
        id
    }

    fn list_children(&mut self, parent_handle: u32) -> Vec<u32> {
        let dir = if parent_handle == 0 || parent_handle == 0xffff_ffff {
            self.root.clone()
        } else {
            match self.id_to_path.get(&parent_handle) {
                Some(p) => p.clone(),
                None => return Vec::new(),
            }
        };
        let mut out = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                out.push(self.intern(e.path()));
            }
        }
        out
    }
}

fn handle_command<E: MtpInEndpoint, R: Read>(
    ep_in: &mut E,
    ep_out: &mut R,
    idx: &mut ObjectIndex,
    device_name: &str,
    cmd_pkt: &[u8],
    io_buf: &mut Vec<u8>,
) {
    if cmd_pkt.len() < 12 {
        return;
    }
    let ctype = u16::from_le_bytes([cmd_pkt[4], cmd_pkt[5]]);
    let code = u16::from_le_bytes([cmd_pkt[6], cmd_pkt[7]]);
    let tx = u32::from_le_bytes([cmd_pkt[8], cmd_pkt[9], cmd_pkt[10], cmd_pkt[11]]);
    if ctype != CONT_CMD {
        return;
    }
    // A new transaction starts: clear any stale host cancel request
    idx.cancel.store(false, Ordering::Relaxed);
    let param = |i: usize| -> u32 {
        let off = 12 + i * 4;
        if off + 4 <= cmd_pkt.len() {
            u32::from_le_bytes([
                cmd_pkt[off],
                cmd_pkt[off + 1],
                cmd_pkt[off + 2],
                cmd_pkt[off + 3],
            ])
        } else {
            0
        }
    };

    match code {
        OP_GET_DEVICE_INFO => {
            let mut d = Vec::with_capacity(256);
            d.extend_from_slice(&100u16.to_le_bytes()); // StandardVersion
            d.extend_from_slice(&6u32.to_le_bytes()); // VendorExtensionID (Microsoft)
            d.extend_from_slice(&100u16.to_le_bytes()); // VendorExtensionVersion
            push_mtp_str(&mut d, "microsoft.com: 1.0; android.com: 1.0;");
            d.extend_from_slice(&0u16.to_le_bytes()); // FunctionalMode
            let ops: &[u16] = &[
                OP_GET_DEVICE_INFO,
                OP_OPEN_SESSION,
                OP_CLOSE_SESSION,
                OP_GET_STORAGE_IDS,
                OP_GET_STORAGE_INFO,
                OP_GET_NUM_OBJECTS,
                OP_GET_OBJECT_HANDLES,
                OP_GET_OBJECT_INFO,
                OP_GET_OBJECT,
                OP_DELETE_OBJECT,
                OP_SEND_OBJECT_INFO,
                OP_SEND_OBJECT,
                OP_GET_DEVICE_PROP_DESC,
                OP_GET_DEVICE_PROP_VALUE,
                OP_GET_PARTIAL_OBJECT,
                OP_GET_PARTIAL_OBJECT_64,
                OP_GET_OBJECT_PROPS_SUPPORTED,
                OP_GET_OBJECT_PROP_DESC,
                OP_GET_OBJECT_PROP_VALUE,
                OP_SET_OBJECT_PROP_VALUE,
                OP_GET_OBJECT_PROP_LIST,
            ];
            d.extend_from_slice(&(ops.len() as u32).to_le_bytes());
            for &op in ops {
                d.extend_from_slice(&op.to_le_bytes());
            }
            d.extend_from_slice(&0u32.to_le_bytes()); // EventsSupported
            d.extend_from_slice(&1u32.to_le_bytes()); // DevicePropsSupported
            d.extend_from_slice(&0xD402u16.to_le_bytes()); // FriendlyName
            d.extend_from_slice(&0u32.to_le_bytes()); // CaptureFormats
            d.extend_from_slice(&2u32.to_le_bytes()); // PlaybackFormats
            d.extend_from_slice(&FMT_UNDEFINED.to_le_bytes());
            d.extend_from_slice(&FMT_ASSOCIATION.to_le_bytes());
            push_mtp_str(&mut d, "Meridian");
            push_mtp_str(&mut d, device_name);
            push_mtp_str(&mut d, "1.0");
            push_mtp_str(&mut d, "MERIDIAN-MTP");
            if send_container(ep_in, CONT_DATA, code, tx, &d).is_ok() {
                let _ = send_resp(ep_in, RESP_OK, tx, &[]);
            }
        }
        OP_OPEN_SESSION | OP_CLOSE_SESSION => {
            let _ = send_resp(ep_in, RESP_OK, tx, &[]);
        }
        OP_GET_STORAGE_IDS => {
            let mut d = Vec::with_capacity(8);
            d.extend_from_slice(&1u32.to_le_bytes());
            d.extend_from_slice(&STORAGE_ID_INTERNAL.to_le_bytes());
            if send_container(ep_in, CONT_DATA, code, tx, &d).is_ok() {
                let _ = send_resp(ep_in, RESP_OK, tx, &[]);
            }
        }
        OP_GET_STORAGE_INFO => {
            if param(0) != STORAGE_ID_INTERNAL {
                let _ = send_resp(ep_in, RESP_INVALID_STORAGE_ID, tx, &[]);
                return;
            }
            let (max_cap, free_cap) = storage_capacity_bytes(&idx.root);
            let mut d = Vec::with_capacity(128);
            d.extend_from_slice(&0x0003u16.to_le_bytes()); // Fixed RAM
            d.extend_from_slice(&0x0002u16.to_le_bytes()); // Generic Hierarchical
            d.extend_from_slice(&0x0000u16.to_le_bytes()); // Read-Write
            d.extend_from_slice(&max_cap.to_le_bytes());
            d.extend_from_slice(&free_cap.to_le_bytes());
            d.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // FreeSpaceInImages
            push_mtp_str(&mut d, "Internal Storage");
            push_mtp_str(&mut d, "Meridian");
            if send_container(ep_in, CONT_DATA, code, tx, &d).is_ok() {
                let _ = send_resp(ep_in, RESP_OK, tx, &[]);
            }
        }
        OP_GET_NUM_OBJECTS => {
            let handles = idx.list_children(param(2));
            let _ = send_resp(ep_in, RESP_OK, tx, &[handles.len() as u32]);
        }
        OP_GET_OBJECT_HANDLES => {
            let handles = idx.list_children(param(2));
            let mut d = Vec::with_capacity(4 + handles.len() * 4);
            d.extend_from_slice(&(handles.len() as u32).to_le_bytes());
            for h in handles {
                d.extend_from_slice(&h.to_le_bytes());
            }
            if send_container(ep_in, CONT_DATA, code, tx, &d).is_ok() {
                let _ = send_resp(ep_in, RESP_OK, tx, &[]);
            }
        }
        OP_GET_OBJECT_INFO => {
            let h = param(0);
            let Some(path) = idx.id_to_path.get(&h).cloned() else {
                let _ = send_resp(ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                return;
            };
            let meta = match std::fs::metadata(&path) {
                Ok(m) => m,
                Err(_) => {
                    let _ = send_resp(ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                    return;
                }
            };
            let is_dir = meta.is_dir();
            let fmt = if is_dir { FMT_ASSOCIATION } else { FMT_UNDEFINED };
            let sz = if is_dir {
                0
            } else {
                meta.len().min(u32::MAX as u64) as u32
            };
            let parent_h = path
                .parent()
                .and_then(|p| {
                    if p == idx.root {
                        Some(0)
                    } else {
                        idx.path_to_id.get(p).copied()
                    }
                })
                .unwrap_or(0);
            let mut d = Vec::with_capacity(128);
            d.extend_from_slice(&STORAGE_ID_INTERNAL.to_le_bytes());
            d.extend_from_slice(&fmt.to_le_bytes());
            d.extend_from_slice(&0u16.to_le_bytes()); // ProtectionStatus
            d.extend_from_slice(&sz.to_le_bytes());
            d.extend_from_slice(&0u16.to_le_bytes()); // ThumbFormat
            d.extend_from_slice(&0u32.to_le_bytes()); // ThumbCompressedSize
            d.extend_from_slice(&0u32.to_le_bytes()); // ThumbPixWidth
            d.extend_from_slice(&0u32.to_le_bytes()); // ThumbPixHeight
            d.extend_from_slice(&0u32.to_le_bytes()); // ImagePixWidth
            d.extend_from_slice(&0u32.to_le_bytes()); // ImagePixHeight
            d.extend_from_slice(&0u32.to_le_bytes()); // ImageBitDepth
            d.extend_from_slice(&parent_h.to_le_bytes());
            d.extend_from_slice(&(if is_dir { 1u16 } else { 0u16 }).to_le_bytes()); // AssocType
            d.extend_from_slice(&0u32.to_le_bytes()); // AssocDesc
            d.extend_from_slice(&0u32.to_le_bytes()); // SequenceNumber
            let fname = path.file_name().unwrap_or_default().to_string_lossy();
            push_mtp_str(&mut d, &fname);
            let mtime_str = mtp_datetime(&meta);
            push_mtp_str(&mut d, &mtime_str); // DateCreated
            push_mtp_str(&mut d, &mtime_str); // DateModified
            push_mtp_str(&mut d, ""); // Keywords
            if send_container(ep_in, CONT_DATA, code, tx, &d).is_ok() {
                let _ = send_resp(ep_in, RESP_OK, tx, &[]);
            }
        }
        OP_GET_OBJECT => {
            let h = param(0);
            let Some(path) = idx.id_to_path.get(&h).cloned() else {
                let _ = send_resp(ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                return;
            };
            let Ok(mut f) = File::open(&path) else {
                let _ = send_resp(ep_in, RESP_GENERAL_ERROR, tx, &[]);
                return;
            };
            let Ok(meta) = f.metadata() else {
                let _ = send_resp(ep_in, RESP_GENERAL_ERROR, tx, &[]);
                return;
            };
            if meta.is_dir() {
                let _ = send_resp(ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                return;
            }
            let file_len = meta.len();
            if send_data_stream(ep_in, code, tx, &mut f, file_len, &idx.cancel).is_ok() {
                let _ = send_resp(ep_in, RESP_OK, tx, &[]);
            }
        }
        OP_GET_PARTIAL_OBJECT | OP_GET_PARTIAL_OBJECT_64 => {
            let h = param(0);
            let (offset, max_bytes): (u64, u64) = if code == OP_GET_PARTIAL_OBJECT_64 {
                let lo = param(1) as u64;
                let hi = param(2) as u64;
                ((hi << 32) | lo, param(3) as u64)
            } else {
                (param(1) as u64, param(2) as u64)
            };
            let Some(path) = idx.id_to_path.get(&h).cloned() else {
                let _ = send_resp(ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                return;
            };
            let Ok(mut f) = File::open(&path) else {
                let _ = send_resp(ep_in, RESP_GENERAL_ERROR, tx, &[]);
                return;
            };
            let Ok(meta) = f.metadata() else {
                let _ = send_resp(ep_in, RESP_GENERAL_ERROR, tx, &[]);
                return;
            };
            if meta.is_dir() {
                let _ = send_resp(ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                return;
            }
            let file_len = meta.len();
            let actual = if offset >= file_len {
                0
            } else {
                (file_len - offset).min(max_bytes)
            };
            if actual > 0 && f.seek(SeekFrom::Start(offset)).is_err() {
                let _ = send_resp(ep_in, RESP_GENERAL_ERROR, tx, &[]);
                return;
            }
            if send_data_stream(ep_in, code, tx, &mut f, actual, &idx.cancel).is_ok() {
                let _ = send_resp(ep_in, RESP_OK, tx, &[actual as u32]);
            }
        }
        OP_GET_OBJECT_PROPS_SUPPORTED => {
            let mut d = Vec::with_capacity(4 + SUPPORTED_OBJECT_PROPS.len() * 2);
            d.extend_from_slice(&(SUPPORTED_OBJECT_PROPS.len() as u32).to_le_bytes());
            for &p in SUPPORTED_OBJECT_PROPS {
                d.extend_from_slice(&p.to_le_bytes());
            }
            if send_container(ep_in, CONT_DATA, code, tx, &d).is_ok() {
                let _ = send_resp(ep_in, RESP_OK, tx, &[]);
            }
        }
        OP_GET_OBJECT_PROP_DESC => {
            let prop_code = param(0) as u16;
            let Some(dt) = prop_datatype(prop_code) else {
                let _ = send_resp(ep_in, RESP_OBJECT_PROP_NOT_SUPPORTED, tx, &[]);
                return;
            };
            let mut d = Vec::with_capacity(32);
            d.extend_from_slice(&prop_code.to_le_bytes());
            d.extend_from_slice(&dt.to_le_bytes());
            d.push(if prop_code == PROP_OBJECT_FILE_NAME { 1 } else { 0 }); // Get/Set
            match dt {
                DT_UINT16 => d.extend_from_slice(&0u16.to_le_bytes()),
                DT_UINT32 => d.extend_from_slice(&0u32.to_le_bytes()),
                DT_UINT64 => d.extend_from_slice(&0u64.to_le_bytes()),
                DT_UINT128 => d.extend_from_slice(&[0u8; 16]),
                DT_STR => d.push(0),
                _ => {}
            }
            d.extend_from_slice(&0u32.to_le_bytes()); // GroupCode
            d.push(0); // FormFlag None
            if send_container(ep_in, CONT_DATA, code, tx, &d).is_ok() {
                let _ = send_resp(ep_in, RESP_OK, tx, &[]);
            }
        }
        OP_GET_OBJECT_PROP_VALUE => {
            let h = param(0);
            let prop_code = param(1) as u16;
            let Some(path) = idx.id_to_path.get(&h).cloned() else {
                let _ = send_resp(ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                return;
            };
            let Ok(meta) = std::fs::metadata(&path) else {
                let _ = send_resp(ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                return;
            };
            let mut d = Vec::with_capacity(64);
            if !push_prop_value(&mut d, prop_code, h, &path, &meta, idx) {
                let _ = send_resp(ep_in, RESP_OBJECT_PROP_NOT_SUPPORTED, tx, &[]);
                return;
            }
            if send_container(ep_in, CONT_DATA, code, tx, &d).is_ok() {
                let _ = send_resp(ep_in, RESP_OK, tx, &[]);
            }
        }
        OP_SET_OBJECT_PROP_VALUE => {
            let h = param(0);
            let prop_code = param(1) as u16;
            // Always drain the host data phase before responding
            let dn = match ep_out.read(io_buf) {
                Ok(n) => n,
                Err(_) => {
                    let _ = send_resp(ep_in, RESP_GENERAL_ERROR, tx, &[]);
                    return;
                }
            };
            if prop_code != PROP_OBJECT_FILE_NAME && prop_code != PROP_NAME {
                let _ = send_resp(ep_in, RESP_OBJECT_PROP_NOT_SUPPORTED, tx, &[]);
                return;
            }
            let Some(old) = idx.id_to_path.get(&h).cloned() else {
                let _ = send_resp(ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                return;
            };
            let mut pos = 12usize;
            let new_name = if dn > 12 { read_mtp_str(&io_buf[..dn], &mut pos) } else { String::new() };
            if new_name.is_empty() || new_name.contains('/') || new_name == "." || new_name == ".." {
                let _ = send_resp(ep_in, RESP_INVALID_OBJECT_PROP_VALUE, tx, &[]);
                return;
            }
            let new_path = old.with_file_name(&new_name);
            match std::fs::rename(&old, &new_path) {
                Ok(()) => {
                    idx.rename(&old, &new_path);
                    let _ = send_resp(ep_in, RESP_OK, tx, &[]);
                }
                Err(_) => {
                    let _ = send_resp(ep_in, RESP_GENERAL_ERROR, tx, &[]);
                }
            }
        }
        OP_GET_OBJECT_PROP_LIST => {
            let h = param(0);
            let _fmt_filter = param(1);
            let prop_param = param(2);
            let depth = param(4);

            let props: Vec<u16> = if prop_param == 0xFFFF_FFFF || prop_param == 0 {
                SUPPORTED_OBJECT_PROPS.to_vec()
            } else {
                let p = prop_param as u16;
                if prop_datatype(p).is_some() {
                    vec![p]
                } else {
                    let _ = send_resp(ep_in, RESP_OBJECT_PROP_NOT_SUPPORTED, tx, &[]);
                    return;
                }
            };

            let mut target_handles = Vec::new();
            if h == 0 || h == 0xFFFF_FFFF {
                if depth >= 1 {
                    target_handles.extend(idx.list_children(0));
                }
            } else {
                if !idx.id_to_path.contains_key(&h) {
                    let _ = send_resp(ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                    return;
                }
                target_handles.push(h);
                if depth >= 1 {
                    target_handles.extend(idx.list_children(h));
                }
            }

            let mut count = 0u32;
            let mut body = Vec::with_capacity(target_handles.len() * props.len() * 16);
            for th in target_handles {
                let Some(path) = idx.id_to_path.get(&th).cloned() else {
                    continue;
                };
                let Ok(meta) = std::fs::metadata(&path) else {
                    continue;
                };
                for &pc in &props {
                    let Some(dt) = prop_datatype(pc) else {
                        continue;
                    };
                    body.extend_from_slice(&th.to_le_bytes());
                    body.extend_from_slice(&pc.to_le_bytes());
                    body.extend_from_slice(&dt.to_le_bytes());
                    push_prop_value(&mut body, pc, th, &path, &meta, idx);
                    count += 1;
                }
            }
            let mut d = Vec::with_capacity(4 + body.len());
            d.extend_from_slice(&count.to_le_bytes());
            d.extend_from_slice(&body);
            if send_container(ep_in, CONT_DATA, code, tx, &d).is_ok() {
                let _ = send_resp(ep_in, RESP_OK, tx, &[]);
            }
        }
        OP_DELETE_OBJECT => {
            let h = param(0);
            if let Some(p) = idx.id_to_path.remove(&h) {
                idx.path_to_id.remove(&p);
                let res = if p.is_dir() {
                    std::fs::remove_dir_all(&p)
                } else {
                    std::fs::remove_file(&p)
                };
                let _ = send_resp(
                    ep_in,
                    if res.is_ok() {
                        RESP_OK
                    } else {
                        RESP_GENERAL_ERROR
                    },
                    tx,
                    &[],
                );
            } else {
                let _ = send_resp(ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
            }
        }
        OP_SEND_OBJECT_INFO => {
            let parent_h = param(1);
            let parent_dir = if parent_h == 0 || parent_h == 0xffff_ffff {
                idx.root.clone()
            } else {
                idx.id_to_path
                    .get(&parent_h)
                    .cloned()
                    .unwrap_or_else(|| idx.root.clone())
            };
            if let Ok(dn) = ep_out.read(io_buf) {
                if dn >= 64 {
                    let fmt = u16::from_le_bytes([io_buf[16], io_buf[17]]);
                    let mut pos = 12 + 52;
                    let fname = read_mtp_str(&io_buf[..dn], &mut pos);
                    let dest = parent_dir.join(if fname.is_empty() {
                        "unnamed.bin"
                    } else {
                        &fname
                    });
                    let is_dir = fmt == FMT_ASSOCIATION;
                    if is_dir {
                        let _ = std::fs::create_dir_all(&dest);
                    }
                    let new_h = idx.intern(dest.clone());
                    idx.pending_send = Some((dest, is_dir));
                    let _ = send_resp(
                        ep_in,
                        RESP_OK,
                        tx,
                        &[STORAGE_ID_INTERNAL, parent_h, new_h],
                    );
                } else {
                    let _ = send_resp(ep_in, RESP_GENERAL_ERROR, tx, &[]);
                }
            }
        }
        OP_SEND_OBJECT => {
            if let Some((dest, is_dir)) = idx.pending_send.take() {
                let mut ok = true;
                if !is_dir {
                    if let Ok(mut out_f) = File::create(&dest) {
                        if let Ok(dn) = ep_out.read(io_buf) {
                            if dn >= 12 {
                                let total = u32::from_le_bytes([
                                    io_buf[0], io_buf[1], io_buf[2], io_buf[3],
                                ]);
                                let mps = ep_in.max_packet_size().max(64);
                                let mut received = dn as u64;
                                if out_f.write_all(&io_buf[12..dn]).is_err() {
                                    ok = false;
                                }
                                if total == u32::MAX {
                                    // >= 4 GiB undetermined length: terminate on short packet or ZLP
                                    let mut last_read = dn;
                                    while ok && last_read > 0 && last_read % mps == 0 {
                                        if idx.cancel.load(Ordering::Relaxed) {
                                            ok = false;
                                            break;
                                        }
                                        match ep_out.read(io_buf) {
                                            Ok(0) => break,
                                            Ok(r) => {
                                                if out_f.write_all(&io_buf[..r]).is_err() {
                                                    ok = false;
                                                    break;
                                                }
                                                last_read = r;
                                            }
                                            Err(_) => {
                                                ok = false;
                                                break;
                                            }
                                        }
                                    }
                                } else {
                                    while ok && received < total as u64 {
                                        if idx.cancel.load(Ordering::Relaxed) {
                                            ok = false;
                                            break;
                                        }
                                        match ep_out.read(io_buf) {
                                            Ok(0) => break,
                                            Ok(r) => {
                                                if out_f.write_all(&io_buf[..r]).is_err() {
                                                    ok = false;
                                                    break;
                                                }
                                                received += r as u64;
                                            }
                                            Err(_) => {
                                                ok = false;
                                                break;
                                            }
                                        }
                                    }
                                }
                                let _ = out_f.sync_all();
                            }
                        } else {
                            ok = false;
                        }
                    } else {
                        ok = false;
                    }
                }
                let cancelled = idx.cancel.load(Ordering::Relaxed);
                if cancelled {
                    // Host aborted the transfer: drop the partial file, send no response
                    if !is_dir {
                        let _ = std::fs::remove_file(&dest);
                    }
                    return;
                }
                let _ = send_resp(
                    ep_in,
                    if ok { RESP_OK } else { RESP_GENERAL_ERROR },
                    tx,
                    &[],
                );
            } else {
                let _ = send_resp(ep_in, RESP_GENERAL_ERROR, tx, &[]);
            }
        }
        OP_GET_DEVICE_PROP_DESC | OP_GET_DEVICE_PROP_VALUE => {
            if param(0) == 0xD402 {
                let mut d = Vec::new();
                if code == OP_GET_DEVICE_PROP_DESC {
                    d.extend_from_slice(&0xD402u16.to_le_bytes());
                    d.extend_from_slice(&0xFFFFu16.to_le_bytes()); // String
                    d.push(0); // Get only
                    push_mtp_str(&mut d, device_name);
                    push_mtp_str(&mut d, device_name);
                    d.push(0); // FormFlag None
                } else {
                    push_mtp_str(&mut d, device_name);
                }
                if send_container(ep_in, CONT_DATA, code, tx, &d).is_ok() {
                    let _ = send_resp(ep_in, RESP_OK, tx, &[]);
                }
            } else {
                let _ = send_resp(ep_in, RESP_DEVICE_PROP_NOT_SUPPORTED, tx, &[]);
            }
        }
        _ => {
            let _ = send_resp(ep_in, RESP_OP_NOT_SUPPORTED, tx, &[]);
        }
    }
}

pub struct MtpDaemon {
    running: Arc<AtomicBool>,
}

impl MtpDaemon {
    pub fn start(root_dir: PathBuf, device_name: String) -> Result<Self> {
        let ep0_path = Path::new("/dev/usb-ffs/mtp/ep0");
        if !ep0_path.exists() {
            bail!("未找到 /dev/usb-ffs/mtp/ep0（内核未挂载 MTP FunctionFS）");
        }
        let mut ep0 = OpenOptions::new().read(true).write(true).open(ep0_path)?;
        ep0.write_all(&build_ffs_descriptors())?;
        ep0.write_all(&build_ffs_strings())?;

        let running = Arc::new(AtomicBool::new(true));
        let flag = running.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        {
            // Dedicated ep0 thread: answers MTP class control requests (Cancel / Reset / Status)
            let flag0 = running.clone();
            let cancel0 = cancel.clone();
            thread::spawn(move || ep0_control_loop(ep0, flag0, cancel0));
        }

        thread::spawn(move || {
            let ep1_path = Path::new("/dev/usb-ffs/mtp/ep1");
            let ep2_path = Path::new("/dev/usb-ffs/mtp/ep2");
            let ep_in_file = match OpenOptions::new().write(true).open(ep1_path) {
                Ok(f) => f,
                Err(_) => return,
            };
            let mut ep_in = FfsInEndpoint::new(ep_in_file);
            let mut ep_out = match OpenOptions::new().read(true).open(ep2_path) {
                Ok(f) => f,
                Err(_) => return,
            };

            let mut idx = ObjectIndex::new(root_dir);
            idx.cancel = cancel;
            let mut buf = vec![0u8; BULK_CHUNK_SIZE];
            let mut io_buf = vec![0u8; BULK_CHUNK_SIZE];
            while flag.load(Ordering::Relaxed) {
                let n = match ep_out.read(&mut buf) {
                    Ok(0) => {
                        thread::sleep(std::time::Duration::from_millis(20));
                        continue;
                    }
                    Ok(n) => n,
                    Err(_) => {
                        thread::sleep(std::time::Duration::from_millis(50));
                        continue;
                    }
                };
                if n < 12 {
                    continue;
                }
                handle_command(
                    &mut ep_in,
                    &mut ep_out,
                    &mut idx,
                    &device_name,
                    &buf[..n],
                    &mut io_buf,
                );
            }
        });

        Ok(Self { running })
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

fn storage_capacity_bytes(path: &Path) -> (u64, u64) {
    let Ok(cpath) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) else {
        return (0, 0);
    };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(cpath.as_ptr(), &mut st) } != 0 {
        return (0, 0);
    }
    let fr = st.f_frsize as u64;
    ((st.f_blocks as u64) * fr, (st.f_bavail as u64) * fr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct MockInEndpoint {
        mps: usize,
        /// Each entry is one USB Bulk IN transfer (`Vec::new()` represents a ZLP).
        transfers: Vec<Vec<u8>>,
    }

    impl MockInEndpoint {
        fn new(mps: usize) -> Self {
            Self {
                mps,
                transfers: Vec::new(),
            }
        }
    }

    impl MtpInEndpoint for MockInEndpoint {
        fn write_packet(&mut self, data: &[u8]) -> std::io::Result<()> {
            self.transfers.push(data.to_vec());
            Ok(())
        }

        fn write_zlp(&mut self) -> std::io::Result<()> {
            self.transfers.push(Vec::new());
            Ok(())
        }

        fn max_packet_size(&self) -> usize {
            self.mps
        }
    }

    fn build_cmd(code: u16, tx: u32, params: &[u32]) -> Vec<u8> {
        let len = (12 + params.len() * 4) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&CONT_CMD.to_le_bytes());
        out.extend_from_slice(&code.to_le_bytes());
        out.extend_from_slice(&tx.to_le_bytes());
        for &p in params {
            out.extend_from_slice(&p.to_le_bytes());
        }
        out
    }

    fn make_temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "meridian_mtp_test_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ffs_descriptor_headers_match_linux_uapi() {
        let desc = build_ffs_descriptors();
        assert_eq!(
            u32::from_le_bytes(desc[0..4].try_into().unwrap()),
            FUNCTIONFS_DESCRIPTORS_MAGIC_V2
        );
        assert_eq!(
            u32::from_le_bytes(desc[4..8].try_into().unwrap()) as usize,
            desc.len()
        );
        let strs = build_ffs_strings();
        assert_eq!(
            u32::from_le_bytes(strs[0..4].try_into().unwrap()),
            FUNCTIONFS_STRINGS_MAGIC
        );
        assert_eq!(
            u32::from_le_bytes(strs[4..8].try_into().unwrap()) as usize,
            strs.len()
        );
    }

    #[test]
    fn container_len_encodes_4gb_boundary() {
        assert_eq!(encode_container_len(0), 12);
        assert_eq!(encode_container_len(500), 512);
        assert_eq!(encode_container_len((u32::MAX as u64) - 13), u32::MAX - 1);
        assert_eq!(encode_container_len((u32::MAX as u64) - 12), u32::MAX);
        assert_eq!(encode_container_len(5_000_000_000), u32::MAX);
    }

    #[test]
    fn get_object_packs_header_with_data_and_emits_zlp_on_hs_and_ss_boundaries() {
        let dir = make_temp_dir("zlp");
        // 500 bytes payload + 12 bytes header = 512 bytes (exact HS MPS!)
        let f500 = dir.join("exact512.bin");
        let data500: Vec<u8> = (0..500).map(|i| (i & 0xff) as u8).collect();
        std::fs::write(&f500, &data500).unwrap();

        let mut idx = ObjectIndex::new(dir.clone());
        let h = idx.intern(f500.clone());

        // High-Speed (512B MPS): MUST send 1 packet (512B), 1 ZLP (0B), then 1 RESP_OK (12B)
        let mut ep_hs = MockInEndpoint::new(512);
        let mut ep_out = Cursor::new(Vec::<u8>::new());
        let mut io_buf = vec![0u8; BULK_CHUNK_SIZE];
        let cmd = build_cmd(OP_GET_OBJECT, 7, &[h]);
        handle_command(&mut ep_hs, &mut ep_out, &mut idx, "TestDev", &cmd, &mut io_buf);

        assert_eq!(ep_hs.transfers.len(), 3, "expected [DATA(512), ZLP(0), RESP_OK(12)]");
        assert_eq!(ep_hs.transfers[0].len(), 512);
        assert_eq!(u32::from_le_bytes(ep_hs.transfers[0][0..4].try_into().unwrap()), 512);
        assert_eq!(u16::from_le_bytes(ep_hs.transfers[0][4..6].try_into().unwrap()), CONT_DATA);
        assert_eq!(&ep_hs.transfers[0][12..], data500.as_slice());
        assert!(ep_hs.transfers[1].is_empty(), "ZLP required at 512B boundary on HS");
        assert_eq!(u16::from_le_bytes(ep_hs.transfers[2][4..6].try_into().unwrap()), CONT_RESP);
        assert_eq!(u16::from_le_bytes(ep_hs.transfers[2][6..8].try_into().unwrap()), RESP_OK);

        // SuperSpeed (1024B MPS): 512B is already a short packet -> NO ZLP!
        let mut ep_ss = MockInEndpoint::new(1024);
        handle_command(&mut ep_ss, &mut ep_out, &mut idx, "TestDev", &cmd, &mut io_buf);
        assert_eq!(ep_ss.transfers.len(), 2, "expected [DATA(512), RESP_OK(12)] with no ZLP on SS");

        // 1012 bytes payload + 12 bytes header = 1024 bytes -> ZLP required on SS!
        let f1012 = dir.join("exact1024.bin");
        std::fs::write(&f1012, vec![0xABu8; 1012]).unwrap();
        let h2 = idx.intern(f1012);
        let mut ep_ss2 = MockInEndpoint::new(1024);
        let cmd2 = build_cmd(OP_GET_OBJECT, 8, &[h2]);
        handle_command(&mut ep_ss2, &mut ep_out, &mut idx, "TestDev", &cmd2, &mut io_buf);
        assert_eq!(ep_ss2.transfers.len(), 3);
        assert_eq!(ep_ss2.transfers[0].len(), 1024);
        assert!(ep_ss2.transfers[1].is_empty(), "ZLP required at 1024B boundary on SS");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_object_multichunk_has_no_intermediate_short_packets() {
        let dir = make_temp_dir("multichunk");
        // 150 KiB file -> 3 Bulk IN transfers: 65536, 65536, (12 + 153600 - 131072 = 22540)
        let size = 150 * 1024;
        let payload: Vec<u8> = (0..size).map(|i| ((i * 31) & 0xff) as u8).collect();
        let fpath = dir.join("large.bin");
        std::fs::write(&fpath, &payload).unwrap();

        let mut idx = ObjectIndex::new(dir.clone());
        let h = idx.intern(fpath);
        let mut ep = MockInEndpoint::new(1024);
        let mut ep_out = Cursor::new(Vec::<u8>::new());
        let mut io_buf = vec![0u8; BULK_CHUNK_SIZE];
        let cmd = build_cmd(OP_GET_OBJECT, 42, &[h]);
        handle_command(&mut ep, &mut ep_out, &mut idx, "TestDev", &cmd, &mut io_buf);

        // 3 data transfers + 1 response transfer
        assert_eq!(ep.transfers.len(), 4);
        assert_eq!(ep.transfers[0].len(), BULK_CHUNK_SIZE);
        assert_eq!(ep.transfers[1].len(), BULK_CHUNK_SIZE);
        assert_eq!(ep.transfers[2].len(), 12 + size - 2 * BULK_CHUNK_SIZE);
        assert_eq!(u16::from_le_bytes(ep.transfers[3][6..8].try_into().unwrap()), RESP_OK);

        // Reassemble and verify byte-for-byte payload integrity
        let mut combined = Vec::new();
        combined.extend_from_slice(&ep.transfers[0][12..]);
        combined.extend_from_slice(&ep.transfers[1]);
        combined.extend_from_slice(&ep.transfers[2]);
        assert_eq!(combined, payload);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_partial_object_and_64_and_object_props() {
        let dir = make_temp_dir("partial");
        let payload: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
        let fpath = dir.join("sample.img");
        std::fs::write(&fpath, &payload).unwrap();

        let mut idx = ObjectIndex::new(dir.clone());
        let h = idx.intern(fpath);
        let mut ep_out = Cursor::new(Vec::<u8>::new());
        let mut io_buf = vec![0u8; BULK_CHUNK_SIZE];

        // 1. OP_GET_PARTIAL_OBJECT (0x101B)
        let mut ep = MockInEndpoint::new(512);
        let cmd = build_cmd(OP_GET_PARTIAL_OBJECT, 10, &[h, 1000, 300]);
        handle_command(&mut ep, &mut ep_out, &mut idx, "TestDev", &cmd, &mut io_buf);
        assert_eq!(ep.transfers.len(), 2);
        assert_eq!(&ep.transfers[0][12..], &payload[1000..1300]);
        assert_eq!(u16::from_le_bytes(ep.transfers[1][6..8].try_into().unwrap()), RESP_OK);
        assert_eq!(u32::from_le_bytes(ep.transfers[1][12..16].try_into().unwrap()), 300);

        // 2. OP_GET_PARTIAL_OBJECT_64 (0x95C1) clamped to EOF
        let mut ep64 = MockInEndpoint::new(512);
        let cmd64 = build_cmd(OP_GET_PARTIAL_OBJECT_64, 11, &[h, 4000, 0, 500]);
        handle_command(&mut ep64, &mut ep_out, &mut idx, "TestDev", &cmd64, &mut io_buf);
        assert_eq!(&ep64.transfers[0][12..], &payload[4000..4096]);
        assert_eq!(u32::from_le_bytes(ep64.transfers[1][12..16].try_into().unwrap()), 96);

        // 3. OP_GET_OBJECT_PROP_VALUE (0x9803) for ObjectSize (0xDC04)
        let mut ep_prop = MockInEndpoint::new(512);
        let cmd_prop = build_cmd(OP_GET_OBJECT_PROP_VALUE, 12, &[h, PROP_OBJECT_SIZE as u32]);
        handle_command(&mut ep_prop, &mut ep_out, &mut idx, "TestDev", &cmd_prop, &mut io_buf);
        assert_eq!(ep_prop.transfers[0].len(), 12 + 8);
        assert_eq!(u64::from_le_bytes(ep_prop.transfers[0][12..20].try_into().unwrap()), 4096);
        assert_eq!(u16::from_le_bytes(ep_prop.transfers[1][6..8].try_into().unwrap()), RESP_OK);

        // 4. OP_GET_OBJECT_PROP_LIST (0x9805) for all supported props of handle
        let mut ep_list = MockInEndpoint::new(512);
        let cmd_list = build_cmd(OP_GET_OBJECT_PROP_LIST, 13, &[h, 0, 0xFFFF_FFFF, 0, 0]);
        handle_command(&mut ep_list, &mut ep_out, &mut idx, "TestDev", &cmd_list, &mut io_buf);
        let prop_count = u32::from_le_bytes(ep_list.transfers[0][12..16].try_into().unwrap());
        assert_eq!(prop_count as usize, SUPPORTED_OBJECT_PROPS.len());
        assert_eq!(u16::from_le_bytes(ep_list.transfers[1][6..8].try_into().unwrap()), RESP_OK);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn device_info_declares_partial_and_prop_operations() {
        let dir = make_temp_dir("devinfo");
        let mut idx = ObjectIndex::new(dir.clone());
        let mut ep = MockInEndpoint::new(512);
        let mut ep_out = Cursor::new(Vec::<u8>::new());
        let mut io_buf = vec![0u8; BULK_CHUNK_SIZE];
        let cmd = build_cmd(OP_GET_DEVICE_INFO, 1, &[]);
        handle_command(&mut ep, &mut ep_out, &mut idx, "Galaxy S23 Ultra", &cmd, &mut io_buf);
        let data = &ep.transfers[0][12..];
        // Verify required opcodes appear in the OperationsSupported array
        let bytes_contains_op = |op: u16| {
            let le = op.to_le_bytes();
            data.windows(2).any(|w| w == le)
        };
        assert!(bytes_contains_op(OP_GET_OBJECT));
        assert!(bytes_contains_op(OP_GET_PARTIAL_OBJECT));
        assert!(bytes_contains_op(OP_GET_PARTIAL_OBJECT_64));
        assert!(bytes_contains_op(OP_GET_OBJECT_PROP_VALUE));
        assert!(bytes_contains_op(OP_GET_OBJECT_PROP_LIST));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_object_prop_value_renames_file_and_mtp_dates() {
        let dir = make_temp_dir("rename");
        let f = dir.join("old.txt");
        std::fs::write(&f, b"hello").unwrap();
        let mut idx = ObjectIndex::new(dir.clone());
        let h = idx.intern(f.clone());

        let mut payload = Vec::new();
        push_mtp_str(&mut payload, "new.txt");
        let mut data = Vec::new();
        data.extend_from_slice(&((12 + payload.len()) as u32).to_le_bytes());
        data.extend_from_slice(&CONT_DATA.to_le_bytes());
        data.extend_from_slice(&OP_SET_OBJECT_PROP_VALUE.to_le_bytes());
        data.extend_from_slice(&5u32.to_le_bytes());
        data.extend_from_slice(&payload);
        let mut ep_out = Cursor::new(data);
        let mut ep = MockInEndpoint::new(512);
        let mut io_buf = vec![0u8; BULK_CHUNK_SIZE];
        let cmd = build_cmd(OP_SET_OBJECT_PROP_VALUE, 5, &[h, PROP_OBJECT_FILE_NAME as u32]);
        handle_command(&mut ep, &mut ep_out, &mut idx, "TestDev", &cmd, &mut io_buf);

        assert_eq!(u16::from_le_bytes(ep.transfers[0][6..8].try_into().unwrap()), RESP_OK);
        assert!(dir.join("new.txt").exists());
        assert!(!f.exists());
        assert_eq!(idx.id_to_path.get(&h), Some(&dir.join("new.txt")));

        assert_eq!(mtp_datetime_from_secs(0), "19700101T000000");
        assert_eq!(mtp_datetime_from_secs(1_700_000_000), "20231114T221320");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ep0_class_requests_cancel_and_device_status() {
        let cancel = AtomicBool::new(false);
        // Host-to-device class Cancel Request (0x21, 0x64, wLength=6)
        match handle_ep0_setup(&[0x21, MTP_REQ_CANCEL, 0, 0, 0, 0, 6, 0], &cancel) {
            Ep0Reply::AckOut { read_len } => assert_eq!(read_len, 6),
            _ => panic!("cancel must be acked"),
        }
        assert!(cancel.load(Ordering::Relaxed));
        // Device-to-host Get Device Status (0xA1, 0x67, wLength=4)
        match handle_ep0_setup(&[0xA1, MTP_REQ_GET_DEVICE_STATUS, 0, 0, 0, 0, 4, 0], &cancel) {
            Ep0Reply::DataIn(d) => assert_eq!(d, vec![4, 0, 0x01, 0x20]),
            _ => panic!("status must return data"),
        }
        // Standard (non-class) requests are stalled
        assert!(matches!(handle_ep0_setup(&[0x80, 6, 0, 1, 0, 0, 18, 0], &cancel), Ep0Reply::Stall));
    }
}
