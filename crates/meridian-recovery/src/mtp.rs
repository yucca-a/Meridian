//! Clean-room standalone userspace USB FunctionFS + MTP 1.1 Responder daemon in pure Rust.
//! Writes Linux FunctionFS v2 descriptors to `/dev/usb-ffs/mtp/ep0` and serves `/data/media/0`
//! (or `/sdcard`) over Bulk IN/OUT endpoints (`ep1`/`ep2`) with zero C/C++ dependencies.

use anyhow::{bail, Result};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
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

// MTP Response Codes
const RESP_OK: u16 = 0x2001;
const RESP_GENERAL_ERROR: u16 = 0x2002;
const RESP_OP_NOT_SUPPORTED: u16 = 0x2005;
const RESP_INVALID_STORAGE_ID: u16 = 0x2008;
const RESP_INVALID_OBJECT_HANDLE: u16 = 0x2009;
const RESP_DEVICE_PROP_NOT_SUPPORTED: u16 = 0x200A;

const STORAGE_ID_INTERNAL: u32 = 0x0001_0001;
const FMT_UNDEFINED: u16 = 0x3000;
const FMT_ASSOCIATION: u16 = 0x3001;

// Linux FunctionFS v2 constants
const FUNCTIONFS_DESCRIPTORS_MAGIC_V2: u32 = 3;
const FUNCTIONFS_STRINGS_MAGIC: u32 = 2;
const FUNCTIONFS_HAS_FS_DESC: u32 = 1;
const FUNCTIONFS_HAS_HS_DESC: u32 = 2;
const FUNCTIONFS_HAS_SS_DESC: u32 = 4;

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

fn send_container(ep_in: &mut File, ctype: u16, code: u16, tx: u32, payload: &[u8]) -> std::io::Result<()> {
    let len = (12 + payload.len()) as u32;
    let mut pkt = Vec::with_capacity(len as usize);
    pkt.extend_from_slice(&len.to_le_bytes());
    pkt.extend_from_slice(&ctype.to_le_bytes());
    pkt.extend_from_slice(&code.to_le_bytes());
    pkt.extend_from_slice(&tx.to_le_bytes());
    pkt.extend_from_slice(payload);
    ep_in.write_all(&pkt)
}

fn send_resp(ep_in: &mut File, code: u16, tx: u32, params: &[u32]) -> std::io::Result<()> {
    let mut p = Vec::with_capacity(params.len() * 4);
    for &v in params {
        p.extend_from_slice(&v.to_le_bytes());
    }
    send_container(ep_in, CONT_RESP, code, tx, &p)
}

struct ObjectIndex {
    root: PathBuf,
    next_id: u32,
    id_to_path: HashMap<u32, PathBuf>,
    path_to_id: HashMap<PathBuf, u32>,
    pending_send: Option<(PathBuf, bool)>,
}

impl ObjectIndex {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            next_id: 1,
            id_to_path: HashMap::new(),
            path_to_id: HashMap::new(),
            pending_send: None,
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

        thread::spawn(move || {
            // Keep ep0 alive for the lifetime of the MTP daemon and drain control events
            let _ep0_keep = ep0;
            let ep1_path = Path::new("/dev/usb-ffs/mtp/ep1");
            let ep2_path = Path::new("/dev/usb-ffs/mtp/ep2");
            let mut ep_in = match OpenOptions::new().write(true).open(ep1_path) {
                Ok(f) => f,
                Err(_) => return,
            };
            let mut ep_out = match OpenOptions::new().read(true).open(ep2_path) {
                Ok(f) => f,
                Err(_) => return,
            };

            let mut idx = ObjectIndex::new(root_dir);
            let mut buf = vec![0u8; 65536];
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
                let ctype = u16::from_le_bytes([buf[4], buf[5]]);
                let code = u16::from_le_bytes([buf[6], buf[7]]);
                let tx = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
                if ctype != CONT_CMD {
                    continue;
                }
                let param = |i: usize| -> u32 {
                    let off = 12 + i * 4;
                    if off + 4 <= n {
                        u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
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
                        push_mtp_str(&mut d, "microsoft.com: 1.0;");
                        d.extend_from_slice(&0u16.to_le_bytes()); // FunctionalMode
                        let ops: &[u16] = &[
                            OP_GET_DEVICE_INFO, OP_OPEN_SESSION, OP_CLOSE_SESSION,
                            OP_GET_STORAGE_IDS, OP_GET_STORAGE_INFO, OP_GET_NUM_OBJECTS,
                            OP_GET_OBJECT_HANDLES, OP_GET_OBJECT_INFO, OP_GET_OBJECT,
                            OP_DELETE_OBJECT, OP_SEND_OBJECT_INFO, OP_SEND_OBJECT,
                            OP_GET_DEVICE_PROP_DESC, OP_GET_DEVICE_PROP_VALUE,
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
                        push_mtp_str(&mut d, &device_name);
                        push_mtp_str(&mut d, "1.0");
                        push_mtp_str(&mut d, "MERIDIAN-MTP");
                        let _ = send_container(&mut ep_in, CONT_DATA, code, tx, &d);
                        let _ = send_resp(&mut ep_in, RESP_OK, tx, &[]);
                    }
                    OP_OPEN_SESSION | OP_CLOSE_SESSION => {
                        let _ = send_resp(&mut ep_in, RESP_OK, tx, &[]);
                    }
                    OP_GET_STORAGE_IDS => {
                        let mut d = Vec::with_capacity(8);
                        d.extend_from_slice(&1u32.to_le_bytes());
                        d.extend_from_slice(&STORAGE_ID_INTERNAL.to_le_bytes());
                        let _ = send_container(&mut ep_in, CONT_DATA, code, tx, &d);
                        let _ = send_resp(&mut ep_in, RESP_OK, tx, &[]);
                    }
                    OP_GET_STORAGE_INFO => {
                        if param(0) != STORAGE_ID_INTERNAL {
                            let _ = send_resp(&mut ep_in, RESP_INVALID_STORAGE_ID, tx, &[]);
                            continue;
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
                        let _ = send_container(&mut ep_in, CONT_DATA, code, tx, &d);
                        let _ = send_resp(&mut ep_in, RESP_OK, tx, &[]);
                    }
                    OP_GET_NUM_OBJECTS => {
                        let handles = idx.list_children(param(2));
                        let _ = send_resp(&mut ep_in, RESP_OK, tx, &[handles.len() as u32]);
                    }
                    OP_GET_OBJECT_HANDLES => {
                        let handles = idx.list_children(param(2));
                        let mut d = Vec::with_capacity(4 + handles.len() * 4);
                        d.extend_from_slice(&(handles.len() as u32).to_le_bytes());
                        for h in handles {
                            d.extend_from_slice(&h.to_le_bytes());
                        }
                        let _ = send_container(&mut ep_in, CONT_DATA, code, tx, &d);
                        let _ = send_resp(&mut ep_in, RESP_OK, tx, &[]);
                    }
                    OP_GET_OBJECT_INFO => {
                        let h = param(0);
                        let Some(path) = idx.id_to_path.get(&h).cloned() else {
                            let _ = send_resp(&mut ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                            continue;
                        };
                        let meta = match std::fs::metadata(&path) {
                            Ok(m) => m,
                            Err(_) => {
                                let _ = send_resp(&mut ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                                continue;
                            }
                        };
                        let is_dir = meta.is_dir();
                        let fmt = if is_dir { FMT_ASSOCIATION } else { FMT_UNDEFINED };
                        let sz = if is_dir { 0 } else { meta.len().min(u32::MAX as u64) as u32 };
                        let parent_h = path
                            .parent()
                            .and_then(|p| if p == idx.root { Some(0) } else { idx.path_to_id.get(p).copied() })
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
                        push_mtp_str(&mut d, ""); // DateCreated
                        push_mtp_str(&mut d, ""); // DateModified
                        push_mtp_str(&mut d, ""); // Keywords
                        let _ = send_container(&mut ep_in, CONT_DATA, code, tx, &d);
                        let _ = send_resp(&mut ep_in, RESP_OK, tx, &[]);
                    }
                    OP_GET_OBJECT => {
                        let h = param(0);
                        let Some(path) = idx.id_to_path.get(&h).cloned() else {
                            let _ = send_resp(&mut ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                            continue;
                        };
                        if let Ok(mut f) = File::open(&path) {
                            let file_len = f.metadata().map(|m| m.len()).unwrap_or(0);
                            let total = (12 + file_len).min(u32::MAX as u64) as u32;
                            let mut hdr = [0u8; 12];
                            hdr[0..4].copy_from_slice(&total.to_le_bytes());
                            hdr[4..6].copy_from_slice(&CONT_DATA.to_le_bytes());
                            hdr[6..8].copy_from_slice(&code.to_le_bytes());
                            hdr[8..12].copy_from_slice(&tx.to_le_bytes());
                            let _ = ep_in.write_all(&hdr);
                            let mut chunk = vec![0u8; 65536];
                            loop {
                                match f.read(&mut chunk) {
                                    Ok(0) => break,
                                    Ok(r) => {
                                        if ep_in.write_all(&chunk[..r]).is_err() {
                                            break;
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                            let _ = send_resp(&mut ep_in, RESP_OK, tx, &[]);
                        } else {
                            let _ = send_resp(&mut ep_in, RESP_GENERAL_ERROR, tx, &[]);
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
                                &mut ep_in,
                                if res.is_ok() { RESP_OK } else { RESP_GENERAL_ERROR },
                                tx,
                                &[],
                            );
                        } else {
                            let _ = send_resp(&mut ep_in, RESP_INVALID_OBJECT_HANDLE, tx, &[]);
                        }
                    }
                    OP_SEND_OBJECT_INFO => {
                        let parent_h = param(1);
                        let parent_dir = if parent_h == 0 || parent_h == 0xffff_ffff {
                            idx.root.clone()
                        } else {
                            idx.id_to_path.get(&parent_h).cloned().unwrap_or_else(|| idx.root.clone())
                        };
                        if let Ok(dn) = ep_out.read(&mut buf) {
                            if dn >= 64 {
                                let fmt = u16::from_le_bytes([buf[16], buf[17]]);
                                let mut pos = 12 + 52;
                                let fname = read_mtp_str(&buf[..dn], &mut pos);
                                let dest = parent_dir.join(if fname.is_empty() { "unnamed.bin" } else { &fname });
                                let is_dir = fmt == FMT_ASSOCIATION;
                                if is_dir {
                                    let _ = std::fs::create_dir_all(&dest);
                                }
                                let new_h = idx.intern(dest.clone());
                                idx.pending_send = Some((dest, is_dir));
                                let _ = send_resp(&mut ep_in, RESP_OK, tx, &[STORAGE_ID_INTERNAL, parent_h, new_h]);
                            } else {
                                let _ = send_resp(&mut ep_in, RESP_GENERAL_ERROR, tx, &[]);
                            }
                        }
                    }
                    OP_SEND_OBJECT => {
                        if let Some((dest, is_dir)) = idx.pending_send.take() {
                            if !is_dir {
                                if let Ok(mut out_f) = File::create(&dest) {
                                    if let Ok(dn) = ep_out.read(&mut buf) {
                                        if dn >= 12 {
                                            let total = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
                                            let mut received = dn;
                                            let _ = out_f.write_all(&buf[12..dn]);
                                            while received < total {
                                                match ep_out.read(&mut buf) {
                                                    Ok(0) | Err(_) => break,
                                                    Ok(r) => {
                                                        let _ = out_f.write_all(&buf[..r]);
                                                        received += r;
                                                    }
                                                }
                                            }
                                            let _ = out_f.sync_all();
                                        }
                                    }
                                }
                            }
                            let _ = send_resp(&mut ep_in, RESP_OK, tx, &[]);
                        } else {
                            let _ = send_resp(&mut ep_in, RESP_GENERAL_ERROR, tx, &[]);
                        }
                    }
                    OP_GET_DEVICE_PROP_DESC | OP_GET_DEVICE_PROP_VALUE => {
                        if param(0) == 0xD402 {
                            let mut d = Vec::new();
                            if code == OP_GET_DEVICE_PROP_DESC {
                                d.extend_from_slice(&0xD402u16.to_le_bytes());
                                d.extend_from_slice(&0xFFFFu16.to_le_bytes()); // String
                                d.push(0); // Get only
                                push_mtp_str(&mut d, &device_name);
                                push_mtp_str(&mut d, &device_name);
                                d.push(0); // FormFlag None
                            } else {
                                push_mtp_str(&mut d, &device_name);
                            }
                            let _ = send_container(&mut ep_in, CONT_DATA, code, tx, &d);
                            let _ = send_resp(&mut ep_in, RESP_OK, tx, &[]);
                        } else {
                            let _ = send_resp(&mut ep_in, RESP_DEVICE_PROP_NOT_SUPPORTED, tx, &[]);
                        }
                    }
                    _ => {
                        let _ = send_resp(&mut ep_in, RESP_OP_NOT_SUPPORTED, tx, &[]);
                    }
                }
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

    #[test]
    fn ffs_descriptor_headers_match_linux_uapi() {
        let desc = build_ffs_descriptors();
        assert_eq!(u32::from_le_bytes(desc[0..4].try_into().unwrap()), FUNCTIONFS_DESCRIPTORS_MAGIC_V2);
        assert_eq!(u32::from_le_bytes(desc[4..8].try_into().unwrap()) as usize, desc.len());
        let strs = build_ffs_strings();
        assert_eq!(u32::from_le_bytes(strs[0..4].try_into().unwrap()), FUNCTIONFS_STRINGS_MAGIC);
        assert_eq!(u32::from_le_bytes(strs[4..8].try_into().unwrap()) as usize, strs.len());
    }
}
