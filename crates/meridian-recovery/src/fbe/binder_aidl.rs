//! Minimal pure-Rust Android Binder (`/dev/binder`, `/dev/vndbinder`) & AIDL Parcel client
//! for talking directly to native `IServiceManager`, `IKeyMintDevice`, `IWeaver`, and `IGatekeeper`.
//!
//! Targets 64-bit Linux Android kernels (Android 14–17, `binder_size_t = u64`).

use anyhow::{bail, ensure, Context, Result};
use meridian_core::fbe::hal::{CryptoHal, GatekeeperVerifyOutcome, WeaverReadOutcome};
use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use zeroize::Zeroizing;

// 64-bit Linux Binder ioctl codes (`uapi/linux/android/binder.h`)
pub const BINDER_WRITE_READ: libc::c_ulong = 0xC030_6201; // sizeof(binder_write_read) == 48
pub const BINDER_SET_MAX_THREADS: libc::c_ulong = 0x4004_6205;
pub const BINDER_VERSION: libc::c_ulong = 0xC004_6209;

pub const BC_TRANSACTION: u32 = 0x4040_6300; // sizeof(binder_transaction_data) == 64
pub const BC_FREE_BUFFER: u32 = 0x4008_6303;
pub const BC_ENTER_LOOPER: u32 = 0x0000_630C;

pub const BR_ERROR: u32 = 0x8004_7200;
pub const BR_OK: u32 = 0x0000_7201;
pub const BR_TRANSACTION_COMPLETE: u32 = 0x0000_7206;
pub const BR_REPLY: u32 = 0x8040_7203;
pub const BR_NOOP: u32 = 0x0000_720C;
pub const BR_FAILED_REPLY: u32 = 0x0000_7211;
pub const BR_DEAD_REPLY: u32 = 0x0000_7205;

pub const BINDER_TYPE_HANDLE: u32 = 0x7368_2A85; // 'sh*\x85'
pub const BINDER_HEADER_SYSTEM: i32 = 0x5359_5348; // 'SYSH'
#[allow(dead_code)]
pub const BINDER_HEADER_VENDOR: i32 = 0x564E_4448; // 'VNDH'

// AIDL Interface Descriptors (Android 14–17)
pub const IFACE_SERVICE_MANAGER: &str = "android.os.IServiceManager";
pub const IFACE_KEYMINT: &str = "android.hardware.security.keymint.IKeyMintDevice";
pub const IFACE_KEYMINT_OP: &str = "android.hardware.security.keymint.IKeyMintOperation";
pub const IFACE_WEAVER: &str = "android.hardware.weaver.IWeaver";
pub const IFACE_GATEKEEPER: &str = "android.hardware.gatekeeper.IGatekeeper";

// KeyMint AIDL Tags (`android/hardware/security/keymint/Tag.aidl`)
pub const KM_TAG_ALGORITHM: i32 = 0x1000_0002;
pub const KM_TAG_BLOCK_MODE: i32 = 0x2000_0004;
pub const KM_TAG_PADDING: i32 = 0x2000_0006;
pub const KM_TAG_MAC_LENGTH: i32 = 0x3000_03EB;
pub const KM_TAG_NONCE: i32 = -1_879_047_191; // 0x9000_03E9 as i32
pub const KM_TAG_APPLICATION_ID: i32 = -1_879_047_591; // 0x9000_0259 as i32

pub const KM_PURPOSE_DECRYPT: i32 = 1;
pub const KM_ALGORITHM_AES: i32 = 32;
pub const KM_BLOCK_MODE_GCM: i32 = 32;
pub const KM_PADDING_NONE: i32 = 1;

// KeyParameterValue AIDL union tags
const KM_VAL_ALGORITHM: i32 = 3;
const KM_VAL_BLOCK_MODE: i32 = 4;
const KM_VAL_PADDING: i32 = 5;
const KM_VAL_INTEGER: i32 = 14;
const KM_VAL_BLOB: i32 = 17;

// AIDL transaction codes (FIRST_CALL_TRANSACTION = 1)
#[allow(dead_code)]
pub const TXN_SM_GET_SERVICE: u32 = 1;
pub const TXN_SM_CHECK_SERVICE: u32 = 2;
#[allow(dead_code)]
pub const TXN_KM_UPGRADE_KEY: u32 = 8;
pub const TXN_KM_BEGIN: u32 = 12;
pub const TXN_KM_CONVERT_STORAGE_KEY: u32 = 14;
pub const TXN_KM_OP_FINISH: u32 = 2;
#[allow(dead_code)]
pub const TXN_WEAVER_GET_CONFIG: u32 = 1;
pub const TXN_WEAVER_READ: u32 = 2;
pub const TXN_GATEKEEPER_VERIFY: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BinderWriteRead {
    pub write_size: u64,
    pub write_consumed: u64,
    pub write_buffer: u64,
    pub read_size: u64,
    pub read_consumed: u64,
    pub read_buffer: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct BinderTransactionData {
    pub target_handle: u64, // union { __u32 handle; binder_uintptr_t ptr; }
    pub cookie: u64,
    pub code: u32,
    pub flags: u32,
    pub sender_pid: i32,
    pub sender_euid: u32,
    pub data_size: u64,
    pub offsets_size: u64,
    pub data_buffer: u64,
    pub data_offsets: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FlatBinderObject {
    pub hdr_type: u32,
    pub flags: u32,
    pub handle_or_binder: u64,
    pub cookie: u64,
}

/// 4-byte-aligned Android AIDL Parcel writer.
#[derive(Debug, Default, Clone)]
pub struct ParcelWriter {
    pub data: Vec<u8>,
}

impl ParcelWriter {
    pub fn new() -> Self {
        Self { data: Vec::with_capacity(256) }
    }

    fn align4(&mut self) {
        while self.data.len() % 4 != 0 {
            self.data.push(0);
        }
    }

    pub fn write_i32(&mut self, v: i32) {
        self.data.extend_from_slice(&v.to_le_bytes());
    }

    #[allow(dead_code)]
    pub fn write_u32(&mut self, v: u32) {
        self.data.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_i64(&mut self, v: i64) {
        self.data.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_utf16_str(&mut self, s: &str) {
        let units: Vec<u16> = s.encode_utf16().collect();
        self.write_i32(units.len() as i32);
        for u in units {
            self.data.extend_from_slice(&u.to_le_bytes());
        }
        self.data.extend_from_slice(&0u16.to_le_bytes());
        self.align4();
    }

    /// Write an Android 12–17 `libbinder` interface token header (`SYSH` or `VNDH`).
    pub fn write_interface_token(&mut self, iface: &str, domain_header: i32) {
        self.write_i32(0); // strict_mode_policy
        self.write_i32(-1); // work_source_uid (UNSET_WORK_SOURCE)
        self.write_i32(domain_header);
        self.write_utf16_str(iface);
    }

    pub fn write_byte_array(&mut self, bytes: &[u8]) {
        self.write_i32(bytes.len() as i32);
        self.data.extend_from_slice(bytes);
        self.align4();
    }

    pub fn write_null_array(&mut self) {
        self.write_i32(-1);
    }

    /// Write an AIDL structured parcelable with automatic length prefix (`[1][size][body...]`).
    pub fn write_parcelable<F: FnOnce(&mut Self)>(&mut self, f: F) {
        self.write_i32(1); // non-null indicator
        let size_pos = self.data.len();
        self.write_i32(0); // placeholder
        let start = self.data.len();
        f(self);
        let end = self.data.len();
        let size = (end - start + 4) as i32; // NDK AIDL includes the 4-byte size field itself
        self.data[size_pos..size_pos + 4].copy_from_slice(&size.to_le_bytes());
    }

    pub fn write_null_parcelable(&mut self) {
        self.write_i32(0);
    }

    /// Write a KeyMint `KeyParameter` parcelable (`tag` + `KeyParameterValue` union).
    pub fn write_km_param_enum(&mut self, tag: i32, union_tag: i32, val: i32) {
        self.write_parcelable(|p| {
            p.write_i32(tag);
            p.write_i32(union_tag);
            p.write_i32(val);
        });
    }

    pub fn write_km_param_blob(&mut self, tag: i32, bytes: &[u8]) {
        self.write_parcelable(|p| {
            p.write_i32(tag);
            p.write_i32(KM_VAL_BLOB);
            p.write_byte_array(bytes);
        });
    }
}

/// 4-byte-aligned Android AIDL Parcel reader.
pub struct ParcelReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ParcelReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn align4(&mut self) {
        self.pos = (self.pos + 3) & !3;
    }

    pub fn read_i32(&mut self) -> Result<i32> {
        ensure!(self.pos + 4 <= self.data.len(), "Parcel read_i32 越界");
        let v = i32::from_le_bytes(self.data[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        Ok(v)
    }

    #[allow(dead_code)]
    pub fn read_u32(&mut self) -> Result<u32> {
        Ok(self.read_i32()? as u32)
    }

    pub fn read_i64(&mut self) -> Result<i64> {
        ensure!(self.pos + 8 <= self.data.len(), "Parcel read_i64 越界");
        let v = i64::from_le_bytes(self.data[self.pos..self.pos + 8].try_into().unwrap());
        self.pos += 8;
        Ok(v)
    }

    pub fn read_utf16_str(&mut self) -> Result<String> {
        let len = self.read_i32()?;
        if len < 0 {
            return Ok(String::new());
        }
        let byte_len = (len as usize + 1) * 2;
        ensure!(self.pos + byte_len <= self.data.len(), "Parcel UTF-16 越界");
        let mut units = Vec::with_capacity(len as usize);
        for i in 0..len as usize {
            let o = self.pos + i * 2;
            units.push(u16::from_le_bytes([self.data[o], self.data[o + 1]]));
        }
        self.pos += byte_len;
        self.align4();
        Ok(String::from_utf16_lossy(&units))
    }

    pub fn read_byte_array(&mut self) -> Result<Vec<u8>> {
        let len = self.read_i32()?;
        if len <= 0 {
            return Ok(Vec::new());
        }
        let n = len as usize;
        ensure!(self.pos + n <= self.data.len(), "Parcel byte[] 越界");
        let out = self.data[self.pos..self.pos + n].to_vec();
        self.pos += n;
        self.align4();
        Ok(out)
    }

    /// Read AIDL Binder exception header (`0` = OK, `-8` = ServiceSpecificException).
    pub fn read_status(&mut self) -> Result<()> {
        let ex = self.read_i32()?;
        if ex == 0 {
            return Ok(());
        }
        let msg = self.read_utf16_str().unwrap_or_default();
        if ex == -8 {
            // EX_SERVICE_SPECIFIC
            let header_len = self.read_i32().unwrap_or(0);
            if header_len > 0 {
                self.pos = (self.pos + header_len as usize).min(self.data.len());
                self.align4();
            }
            let code = self.read_i32().unwrap_or(ex);
            bail!("AIDL ServiceSpecificException(code={code}): {msg}");
        }
        bail!("AIDL Binder 异常(code={ex}): {msg}");
    }

    /// Read a `flat_binder_object` handle (used when `IServiceManager` or `IKeyMintDevice::begin`
    /// returns a binder interface reference).
    pub fn read_binder_handle(&mut self) -> Result<u32> {
        ensure!(
            self.pos + std::mem::size_of::<FlatBinderObject>() <= self.data.len(),
            "Parcel flat_binder_object 越界"
        );
        let obj: FlatBinderObject = unsafe {
            std::ptr::read_unaligned(self.data[self.pos..].as_ptr() as *const FlatBinderObject)
        };
        self.pos += std::mem::size_of::<FlatBinderObject>();
        ensure!(
            obj.hdr_type == BINDER_TYPE_HANDLE,
            "期望 BINDER_TYPE_HANDLE, 实际 0x{:08x}",
            obj.hdr_type
        );
        Ok(obj.handle_or_binder as u32)
    }
}

/// Live connection to `/dev/binder` (or `/dev/vndbinder`) with an mmap'd reply ring.
pub struct BinderSession {
    file: File,
    map_ptr: *mut libc::c_void,
    map_len: usize,
    domain_header: i32,
}

impl BinderSession {
    pub fn open(dev_path: &str, domain_header: i32) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dev_path)
            .with_context(|| format!("打开 Binder 设备失败: {dev_path}"))?;
        let mut ver: i32 = 0;
        let rc = unsafe { libc::ioctl(file.as_raw_fd(), BINDER_VERSION as _, &mut ver) };
        ensure!(rc == 0, "BINDER_VERSION 失败: {}", std::io::Error::last_os_error());

        let max_threads: u32 = 0;
        let _ = unsafe { libc::ioctl(file.as_raw_fd(), BINDER_SET_MAX_THREADS as _, &max_threads) };

        let map_len = 128 * 1024;
        let map_ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        ensure!(
            map_ptr != libc::MAP_FAILED,
            "Binder mmap 失败: {}",
            std::io::Error::last_os_error()
        );

        let mut sess = Self {
            file,
            map_ptr,
            map_len,
            domain_header,
        };
        sess.enter_looper()?;
        Ok(sess)
    }

    fn enter_looper(&mut self) -> Result<()> {
        let cmd = BC_ENTER_LOOPER;
        let mut bwr = BinderWriteRead {
            write_size: 4,
            write_buffer: &cmd as *const u32 as u64,
            ..Default::default()
        };
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), BINDER_WRITE_READ as _, &mut bwr) };
        ensure!(rc == 0, "BC_ENTER_LOOPER 失败");
        Ok(())
    }

    /// Execute a synchronous Binder transaction and return the reply bytes.
    pub fn transact(&mut self, handle: u32, code: u32, payload: &[u8]) -> Result<Vec<u8>> {
        let mut wbuf = Vec::with_capacity(4 + std::mem::size_of::<BinderTransactionData>());
        wbuf.extend_from_slice(&BC_TRANSACTION.to_le_bytes());
        let tr = BinderTransactionData {
            target_handle: handle as u64,
            cookie: 0,
            code,
            flags: 0,
            sender_pid: 0,
            sender_euid: 0,
            data_size: payload.len() as u64,
            offsets_size: 0,
            data_buffer: payload.as_ptr() as u64,
            data_offsets: 0,
        };
        let tr_bytes = unsafe {
            std::slice::from_raw_parts(
                &tr as *const BinderTransactionData as *const u8,
                std::mem::size_of::<BinderTransactionData>(),
            )
        };
        wbuf.extend_from_slice(tr_bytes);

        let mut rbuf = [0u8; 512];
        let mut write_pending = true;
        for _ in 0..16 {
            let mut bwr = BinderWriteRead {
                write_size: if write_pending { wbuf.len() as u64 } else { 0 },
                write_buffer: if write_pending { wbuf.as_ptr() as u64 } else { 0 },
                read_size: rbuf.len() as u64,
                read_buffer: rbuf.as_mut_ptr() as u64,
                ..Default::default()
            };
            write_pending = false;
            let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), BINDER_WRITE_READ as _, &mut bwr) };
            ensure!(
                rc == 0,
                "BINDER_WRITE_READ 失败: {}",
                std::io::Error::last_os_error()
            );

            let mut off = 0usize;
            let end = bwr.read_consumed as usize;
            while off + 4 <= end {
                let cmd = u32::from_le_bytes(rbuf[off..off + 4].try_into().unwrap());
                off += 4;
                match cmd {
                    BR_OK | BR_NOOP | BR_TRANSACTION_COMPLETE => {}
                    BR_ERROR => {
                        let err = if off + 4 <= end {
                            i32::from_le_bytes(rbuf[off..off + 4].try_into().unwrap())
                        } else {
                            -1
                        };
                        bail!("Binder BR_ERROR: {err}");
                    }
                    BR_DEAD_REPLY => bail!("Binder BR_DEAD_REPLY（目标 HAL 服务已退出）"),
                    BR_FAILED_REPLY => bail!("Binder BR_FAILED_REPLY"),
                    BR_REPLY => {
                        let tr_sz = std::mem::size_of::<BinderTransactionData>();
                        ensure!(off + tr_sz <= end, "BR_REPLY 数据截断");
                        let reply_tr: BinderTransactionData = unsafe {
                            std::ptr::read_unaligned(rbuf[off..].as_ptr() as *const BinderTransactionData)
                        };
                        let data_slice = unsafe {
                            std::slice::from_raw_parts(
                                reply_tr.data_buffer as *const u8,
                                reply_tr.data_size as usize,
                            )
                        };
                        let reply = data_slice.to_vec();
                        self.free_buffer(reply_tr.data_buffer);
                        return Ok(reply);
                    }
                    other => {
                        // Skip payload size encoded in ioctl _IOC_SIZE bits [29:16]
                        let sz = ((other >> 16) & 0x3FFF) as usize;
                        off = (off + sz).min(end);
                    }
                }
            }
        }
        bail!("Binder 等待 BR_REPLY 超时");
    }

    fn free_buffer(&mut self, buf_ptr: u64) {
        let mut cmd = [0u8; 12];
        cmd[0..4].copy_from_slice(&BC_FREE_BUFFER.to_le_bytes());
        cmd[4..12].copy_from_slice(&buf_ptr.to_le_bytes());
        let mut bwr = BinderWriteRead {
            write_size: cmd.len() as u64,
            write_buffer: cmd.as_ptr() as u64,
            ..Default::default()
        };
        let _ = unsafe { libc::ioctl(self.file.as_raw_fd(), BINDER_WRITE_READ as _, &mut bwr) };
    }

    /// Query `IServiceManager` (handle 0) for a named AIDL service.
    pub fn check_service(&mut self, name: &str) -> Result<Option<u32>> {
        let mut p = ParcelWriter::new();
        p.write_interface_token(IFACE_SERVICE_MANAGER, self.domain_header);
        p.write_utf16_str(name);
        let reply = self.transact(0, TXN_SM_CHECK_SERVICE, &p.data)?;
        let mut r = ParcelReader::new(&reply);
        r.read_status()?;
        if r.data.len() < r.pos + std::mem::size_of::<FlatBinderObject>() {
            return Ok(None);
        }
        match r.read_binder_handle() {
            Ok(h) => Ok(Some(h)),
            Err(_) => Ok(None),
        }
    }
}

impl Drop for BinderSession {
    fn drop(&mut self) {
        if !self.map_ptr.is_null() && self.map_ptr != libc::MAP_FAILED {
            unsafe {
                libc::munmap(self.map_ptr, self.map_len);
            }
        }
    }
}

/// Live Android 14–17 `CryptoHal` backed by native device KeyMint / Weaver / Gatekeeper HALs
/// over `/dev/binder`.
pub struct BinderCryptoHal {
    binder: BinderSession,
    keymint_handle: u32,
    weaver_handle: Option<u32>,
    gatekeeper_handle: Option<u32>,
}

impl BinderCryptoHal {
    /// Connect to `/dev/binder` and resolve `IKeyMintDevice`, optional `IWeaver`, and optional `IGatekeeper`.
    pub fn connect() -> Result<Self> {
        let mut binder = BinderSession::open("/dev/binder", BINDER_HEADER_SYSTEM)?;
        let keymint_handle = binder
            .check_service(&format!("{IFACE_KEYMINT}/default"))?
            .or_else(|| binder.check_service(&format!("{IFACE_KEYMINT}/strongbox")).ok().flatten())
            .ok_or_else(|| anyhow::anyhow!("未在 servicemanager 中找到 IKeyMintDevice 服务"))?;
        let weaver_handle = binder
            .check_service(&format!("{IFACE_WEAVER}/default"))
            .ok()
            .flatten();
        let gatekeeper_handle = binder
            .check_service(&format!("{IFACE_GATEKEEPER}/default"))
            .ok()
            .flatten();
        Ok(Self {
            binder,
            keymint_handle,
            weaver_handle,
            gatekeeper_handle,
        })
    }

    pub fn has_weaver(&self) -> bool {
        self.weaver_handle.is_some()
    }

    pub fn has_gatekeeper(&self) -> bool {
        self.gatekeeper_handle.is_some()
    }
}

/// Build the AIDL `IKeyMintDevice::begin(DECRYPT, keyBlob, params, authToken)` request parcel.
pub fn encode_keymint_begin_decrypt(
    domain_header: i32,
    key_blob: &[u8],
    application_id: Option<&[u8]>,
    nonce: &[u8; 12],
    auth_token: Option<&[u8]>,
) -> ParcelWriter {
    let mut p = ParcelWriter::new();
    p.write_interface_token(IFACE_KEYMINT, domain_header);
    p.write_i32(KM_PURPOSE_DECRYPT);
    p.write_byte_array(key_blob);

    let param_count = 5 + usize::from(application_id.is_some());
    p.write_i32(param_count as i32);
    p.write_km_param_enum(KM_TAG_ALGORITHM, KM_VAL_ALGORITHM, KM_ALGORITHM_AES);
    p.write_km_param_enum(KM_TAG_BLOCK_MODE, KM_VAL_BLOCK_MODE, KM_BLOCK_MODE_GCM);
    p.write_km_param_enum(KM_TAG_PADDING, KM_VAL_PADDING, KM_PADDING_NONE);
    p.write_km_param_enum(KM_TAG_MAC_LENGTH, KM_VAL_INTEGER, 128);
    p.write_km_param_blob(KM_TAG_NONCE, nonce);
    if let Some(app_id) = application_id {
        p.write_km_param_blob(KM_TAG_APPLICATION_ID, app_id);
    }

    if let Some(hat) = auth_token {
        p.write_parcelable(|hp| {
            hp.write_byte_array(hat);
        });
    } else {
        p.write_null_parcelable();
    }
    p
}

/// Build the AIDL `IKeyMintOperation::finish(input, ...)` request parcel.
pub fn encode_keymint_op_finish(domain_header: i32, ciphertext_and_tag: &[u8]) -> ParcelWriter {
    let mut p = ParcelWriter::new();
    p.write_interface_token(IFACE_KEYMINT_OP, domain_header);
    p.write_byte_array(ciphertext_and_tag);
    p.write_null_array(); // signature
    p.write_null_parcelable(); // authToken
    p.write_null_parcelable(); // timestampToken
    p.write_null_array(); // confirmationToken
    p
}

/// Build the AIDL `IWeaver::read(slotId, key)` request parcel.
pub fn encode_weaver_read(domain_header: i32, slot_id: u32, key: &[u8; 16]) -> ParcelWriter {
    let mut p = ParcelWriter::new();
    p.write_interface_token(IFACE_WEAVER, domain_header);
    p.write_i32(slot_id as i32);
    p.write_byte_array(key);
    p
}

impl CryptoHal for BinderCryptoHal {
    fn keymint_decrypt(
        &mut self,
        key_blob: &[u8],
        application_id: Option<&[u8]>,
        nonce: &[u8; 12],
        ciphertext_and_tag: &[u8],
        auth_token: Option<&[u8]>,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let req = encode_keymint_begin_decrypt(
            self.binder.domain_header,
            key_blob,
            application_id,
            nonce,
            auth_token,
        );
        let reply = self.binder.transact(self.keymint_handle, TXN_KM_BEGIN, &req.data)?;
        let mut r = ParcelReader::new(&reply);
        r.read_status()?;
        // BeginResult parcelable: [1][size][challenge: i64][params: KeyParameter[]][operation: IBinder]
        let non_null = r.read_i32()?;
        ensure!(non_null == 1, "KeyMint begin 返回空 BeginResult");
        let _size = r.read_i32()?;
        let _challenge = r.read_i64()?;
        let out_params_len = r.read_i32()?;
        for _ in 0..out_params_len.max(0) {
            let pn = r.read_i32()?;
            if pn == 1 {
                let psz = r.read_i32()?.max(4) as usize;
                r.pos = (r.pos + psz - 4).min(r.data.len());
            }
        }
        let op_handle = r.read_binder_handle()?;

        let fin_req = encode_keymint_op_finish(self.binder.domain_header, ciphertext_and_tag);
        let fin_reply = self.binder.transact(op_handle, TXN_KM_OP_FINISH, &fin_req.data)?;
        let mut fr = ParcelReader::new(&fin_reply);
        fr.read_status()?;
        let pt = fr.read_byte_array()?;
        Ok(Zeroizing::new(pt))
    }

    fn keymint_convert_storage_key_to_ephemeral(
        &mut self,
        storage_key_blob: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>> {
        let mut p = ParcelWriter::new();
        p.write_interface_token(IFACE_KEYMINT, self.binder.domain_header);
        p.write_byte_array(storage_key_blob);
        let reply = self
            .binder
            .transact(self.keymint_handle, TXN_KM_CONVERT_STORAGE_KEY, &p.data)?;
        let mut r = ParcelReader::new(&reply);
        r.read_status()?;
        Ok(Zeroizing::new(r.read_byte_array()?))
    }

    fn weaver_read(&mut self, slot_id: u32, key: &[u8; 16]) -> Result<WeaverReadOutcome> {
        let handle = self
            .weaver_handle
            .ok_or_else(|| anyhow::anyhow!("设备未提供 IWeaver 服务"))?;
        let req = encode_weaver_read(self.binder.domain_header, slot_id, key);
        let reply = self.binder.transact(handle, TXN_WEAVER_READ, &req.data)?;
        let mut r = ParcelReader::new(&reply);
        r.read_status()?;
        // WeaverReadResponse: [1][size][status: i32][timeout: i64][value: byte[]]
        let non_null = r.read_i32()?;
        ensure!(non_null == 1, "Weaver read 返回空响应");
        let _sz = r.read_i32()?;
        let status = r.read_i32()?;
        let timeout_ms = r.read_i64()?.max(0) as u64;
        let val = r.read_byte_array()?;
        match status {
            0 => Ok(WeaverReadOutcome::Ok(Zeroizing::new(val))),
            2 => Ok(WeaverReadOutcome::IncorrectKey { throttle_ms: timeout_ms }),
            3 => Ok(WeaverReadOutcome::Throttled { throttle_ms: timeout_ms }),
            other => bail!("Weaver 返回未知状态码: {other}"),
        }
    }

    fn gatekeeper_verify(
        &mut self,
        uid: u32,
        challenge: u64,
        enrolled_handle: &[u8],
        provided_password: &[u8],
    ) -> Result<GatekeeperVerifyOutcome> {
        let handle = self
            .gatekeeper_handle
            .ok_or_else(|| anyhow::anyhow!("设备未提供 IGatekeeper 服务"))?;
        let mut p = ParcelWriter::new();
        p.write_interface_token(IFACE_GATEKEEPER, self.binder.domain_header);
        p.write_i32(uid as i32);
        p.write_i64(challenge as i64);
        p.write_byte_array(enrolled_handle);
        p.write_byte_array(provided_password);
        let reply = self.binder.transact(handle, TXN_GATEKEEPER_VERIFY, &p.data)?;
        let mut r = ParcelReader::new(&reply);
        r.read_status()?;
        let non_null = r.read_i32()?;
        ensure!(non_null == 1, "Gatekeeper verify 返回空响应");
        let _sz = r.read_i32()?;
        let status = r.read_i32()?;
        let timeout_ms = r.read_i32()?.max(0) as u64;
        let hat = r.read_byte_array()?;
        match status {
            0 | 2 => Ok(GatekeeperVerifyOutcome::Ok { auth_token: hat }),
            1 => Ok(GatekeeperVerifyOutcome::Retry { throttle_ms: timeout_ms }),
            other => Ok(GatekeeperVerifyOutcome::Error(format!("status={other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn binder_uapi_struct_sizes_match_64bit_linux_abi() {
        assert_eq!(size_of::<BinderWriteRead>(), 48);
        assert_eq!(size_of::<BinderTransactionData>(), 64);
        assert_eq!(size_of::<FlatBinderObject>(), 24);
        assert_eq!(BINDER_WRITE_READ, 0xC030_6201);
        assert_eq!(BC_TRANSACTION, 0x4040_6300);
    }

    #[test]
    fn aidl_parcel_encoding_and_decoding_roundtrip() -> Result<()> {
        let mut w = ParcelWriter::new();
        w.write_i32(0); // EX_NONE
        w.write_utf16_str(IFACE_KEYMINT);
        w.write_byte_array(&[0xDE, 0xAD, 0xBE, 0xEF, 0x42]);
        assert_eq!(w.data.len() % 4, 0);

        let mut r = ParcelReader::new(&w.data);
        r.read_status()?;
        assert_eq!(r.read_utf16_str()?, IFACE_KEYMINT);
        assert_eq!(r.read_byte_array()?, vec![0xDE, 0xAD, 0xBE, 0xEF, 0x42]);

        let km_req = encode_keymint_begin_decrypt(
            BINDER_HEADER_SYSTEM,
            b"blob",
            Some(b"appid"),
            &[0x11; 12],
            None,
        );
        assert_eq!(km_req.data.len() % 4, 0);
        assert!(km_req.data.len() > 120);

        let wv_req = encode_weaver_read(BINDER_HEADER_SYSTEM, 3, &[0x22; 16]);
        assert_eq!(wv_req.data.len() % 4, 0);
        Ok(())
    }
}
