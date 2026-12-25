//! Linux kernel `fscrypt` policy v2 UAPI ioctl wrapper (`linux/fscrypt.h`).
//!
//! Provides:
//! - `FS_IOC_ADD_ENCRYPTION_KEY`: install DE/CE keys (raw or `wrappedkey_v0`) into `/data`.
//! - `FS_IOC_GET_ENCRYPTION_POLICY_EX`: inspect whether a directory carries an fscrypt policy.
//! - `FS_IOC_GET_ENCRYPTION_KEY_STATUS`: query kernel keyring directly to eliminate false
//!   positives from `Path::new("/data/media/0").is_dir()` on FBE-locked devices.

use anyhow::{bail, ensure, Context, Result};
use std::fs::File;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use zeroize::Zeroize;

#[allow(dead_code)]
pub const FSCRYPT_KEY_SPEC_TYPE_DESCRIPTOR: u32 = 1;
pub const FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER: u32 = 2;

#[allow(dead_code)]
pub const FSCRYPT_KEY_STATUS_ABSENT: u32 = 1;
pub const FSCRYPT_KEY_STATUS_PRESENT: u32 = 2;
#[allow(dead_code)]
pub const FSCRYPT_KEY_STATUS_INCOMPLETELY_REMOVED: u32 = 3;

pub const FSCRYPT_POLICY_V1: u8 = 0;
pub const FSCRYPT_POLICY_V2: u8 = 2;

// Linux UAPI ioctl numbers (identical across x86_64 and aarch64)
pub const FS_IOC_GET_ENCRYPTION_POLICY_EX: libc::c_ulong = 0xC009_6616;
pub const FS_IOC_ADD_ENCRYPTION_KEY: libc::c_ulong = 0xC050_6617;
#[allow(dead_code)]
pub const FS_IOC_REMOVE_ENCRYPTION_KEY: libc::c_ulong = 0xC040_6618;
pub const FS_IOC_GET_ENCRYPTION_KEY_STATUS: libc::c_ulong = 0xC080_661A;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FscryptKeySpecifier {
    pub kind: u32,
    pub __reserved: u32,
    pub u: [u8; 32],
}

impl Default for FscryptKeySpecifier {
    fn default() -> Self {
        Self {
            kind: FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER,
            __reserved: 0,
            u: [0u8; 32],
        }
    }
}

/// Fixed 80-byte header of `struct fscrypt_add_key_arg` (followed by `raw[raw_size]`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FscryptAddKeyArgHeader {
    pub key_spec: FscryptKeySpecifier,
    pub raw_size: u32,
    pub key_id: u32,
    pub __reserved: [u32; 8],
}

/// `struct fscrypt_get_key_status_arg` (128 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FscryptGetKeyStatusArg {
    pub key_spec: FscryptKeySpecifier,
    pub __reserved: [u32; 6],
    pub status: u32,
    pub status_flags: u32,
    pub user_count: u32,
    pub __out_reserved: [u32; 13],
}

impl Default for FscryptGetKeyStatusArg {
    fn default() -> Self {
        Self {
            key_spec: FscryptKeySpecifier::default(),
            __reserved: [0; 6],
            status: 0,
            status_flags: 0,
            user_count: 0,
            __out_reserved: [0; 13],
        }
    }
}

/// `struct fscrypt_policy_v2` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FscryptPolicyV2 {
    pub version: u8,
    pub contents_encryption_mode: u8,
    pub filenames_encryption_mode: u8,
    pub flags: u8,
    pub log2_data_unit_size: u8,
    pub __reserved: [u8; 3],
    pub master_key_identifier: [u8; 16],
}

/// Buffer for `FS_IOC_GET_ENCRYPTION_POLICY_EX` (`policy_size: u64` + 24-byte policy union).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FscryptGetPolicyExBuf {
    pub policy_size: u64,
    pub policy: FscryptPolicyV2,
}

impl Default for FscryptGetPolicyExBuf {
    fn default() -> Self {
        Self {
            policy_size: std::mem::size_of::<FscryptPolicyV2>() as u64,
            policy: FscryptPolicyV2::default(),
        }
    }
}

/// Result of querying a directory's fscrypt policy & key presence in the kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FscryptDirStatus {
    /// Directory has no fscrypt encryption policy (plaintext / unencrypted).
    Unencrypted,
    /// Policy v2 is active and its 16-byte master key is installed in the kernel keyring.
    UnlockedV2([u8; 16]),
    /// Policy v2 is active, but the master key is absent/revoked (locked).
    LockedV2([u8; 16]),
    /// Legacy policy v1 detected (fallback to ENOKEY read probe).
    PolicyV1,
    /// Directory does not exist or filesystem not mounted.
    Missing,
}

/// Install a raw or hardware-wrapped (`wrappedkey_v0`) fscrypt v2 key onto `mount_point` (e.g. `/data`).
/// Returns the 16-byte `master_key_identifier` populated by the Linux kernel.
pub fn add_encryption_key(mount_point: &Path, key_bytes: &[u8]) -> Result<[u8; 16]> {
    ensure!(!key_bytes.is_empty(), "fscrypt 密钥为空");
    let dir = File::open(mount_point)
        .with_context(|| format!("打开挂载点失败: {}", mount_point.display()))?;

    let hdr_size = std::mem::size_of::<FscryptAddKeyArgHeader>();
    let total = hdr_size + key_bytes.len();
    let mut buf = vec![0u8; total];

    let hdr = FscryptAddKeyArgHeader {
        key_spec: FscryptKeySpecifier {
            kind: FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER,
            __reserved: 0,
            u: [0u8; 32],
        },
        raw_size: key_bytes.len() as u32,
        key_id: 0,
        __reserved: [0; 8],
    };
    unsafe {
        std::ptr::copy_nonoverlapping(
            &hdr as *const FscryptAddKeyArgHeader as *const u8,
            buf.as_mut_ptr(),
            hdr_size,
        );
    }
    buf[hdr_size..].copy_from_slice(key_bytes);

    let rc = unsafe { libc::ioctl(dir.as_raw_fd(), FS_IOC_ADD_ENCRYPTION_KEY as _, buf.as_mut_ptr()) };
    let mut identifier = [0u8; 16];
    if rc == 0 {
        let out_hdr: FscryptAddKeyArgHeader =
            unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const FscryptAddKeyArgHeader) };
        identifier.copy_from_slice(&out_hdr.key_spec.u[..16]);
    }
    let err = if rc != 0 {
        Some(std::io::Error::last_os_error())
    } else {
        None
    };
    buf.zeroize();

    if let Some(e) = err {
        bail!("FS_IOC_ADD_ENCRYPTION_KEY({}) 失败: {e}", mount_point.display());
    }
    Ok(identifier)
}

/// Query kernel keyring status for a 16-byte fscrypt v2 key identifier on `mount_point`.
pub fn get_key_status(mount_point: &Path, identifier: &[u8; 16]) -> Result<u32> {
    let dir = File::open(mount_point)?;
    let mut arg = FscryptGetKeyStatusArg::default();
    arg.key_spec.kind = FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER;
    arg.key_spec.u[..16].copy_from_slice(identifier);
    let rc = unsafe {
        libc::ioctl(
            dir.as_raw_fd(),
            FS_IOC_GET_ENCRYPTION_KEY_STATUS as _,
            &mut arg as *mut FscryptGetKeyStatusArg,
        )
    };
    if rc != 0 {
        bail!(
            "FS_IOC_GET_ENCRYPTION_KEY_STATUS 失败: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(arg.status)
}

/// Inspect a directory's fscrypt policy and check whether its key is loaded on `mount_point`.
pub fn probe_dir_status(mount_point: &Path, dir_path: &Path) -> FscryptDirStatus {
    if !dir_path.is_dir() {
        return FscryptDirStatus::Missing;
    }
    let Ok(f) = File::open(dir_path) else {
        return FscryptDirStatus::Missing;
    };
    let mut buf = FscryptGetPolicyExBuf::default();
    let rc = unsafe {
        libc::ioctl(
            f.as_raw_fd(),
            FS_IOC_GET_ENCRYPTION_POLICY_EX as _,
            &mut buf as *mut FscryptGetPolicyExBuf,
        )
    };
    if rc != 0 {
        let errno = std::io::Error::last_os_error().raw_os_error();
        if matches!(
            errno,
            Some(libc::ENODATA | libc::ENOTTY | libc::EOPNOTSUPP | libc::EINVAL)
        ) {
            return FscryptDirStatus::Unencrypted;
        }
        return FscryptDirStatus::Missing;
    }
    if buf.policy.version == FSCRYPT_POLICY_V2 {
        let id = buf.policy.master_key_identifier;
        match get_key_status(mount_point, &id) {
            Ok(FSCRYPT_KEY_STATUS_PRESENT) => FscryptDirStatus::UnlockedV2(id),
            _ => FscryptDirStatus::LockedV2(id),
        }
    } else if buf.policy.version == FSCRYPT_POLICY_V1 {
        FscryptDirStatus::PolicyV1
    } else {
        FscryptDirStatus::Unencrypted
    }
}

/// Accurate CE decryption check for `/data`:
/// - Returns `false` if `/data` is not mounted or `/data/media/0` does not exist.
/// - Queries Linux fscrypt policy v2 key status directly (`FS_IOC_GET_ENCRYPTION_KEY_STATUS`).
/// - Cross-checks with `crate::data::ready(false)` (read-only `ENOKEY` probe).
pub fn is_data_ce_unlocked() -> bool {
    let data = Path::new("/data");
    let media0 = Path::new("/data/media/0");
    if !media0.is_dir() {
        return false;
    }
    match probe_dir_status(data, media0) {
        FscryptDirStatus::LockedV2(_) | FscryptDirStatus::Missing => return false,
        FscryptDirStatus::UnlockedV2(_) => {}
        FscryptDirStatus::Unencrypted | FscryptDirStatus::PolicyV1 => {}
    }
    // Also verify CE system/user directory if present
    for ce in [Path::new("/data/system_ce/0"), Path::new("/data/user/0")] {
        if let FscryptDirStatus::LockedV2(_) = probe_dir_status(data, ce) {
            return false;
        }
    }
    crate::data::ready(false).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn fscrypt_uapi_struct_sizes_match_linux_abi() {
        assert_eq!(size_of::<FscryptKeySpecifier>(), 40);
        assert_eq!(size_of::<FscryptAddKeyArgHeader>(), 80);
        assert_eq!(size_of::<FscryptGetKeyStatusArg>(), 128);
        assert_eq!(size_of::<FscryptPolicyV2>(), 24);
        assert_eq!(FS_IOC_ADD_ENCRYPTION_KEY, 0xC050_6617);
        assert_eq!(FS_IOC_GET_ENCRYPTION_KEY_STATUS, 0xC080_661A);
    }
}
