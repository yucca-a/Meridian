//! Clean-room AOSP AVB 2.0 `AvbVBMetaImageHeader` parser and flags patcher.
//!
//! Per AOSP `libavb/avb_vbmeta_image.h`:
//! - Bytes `0..4`: ASCII magic `"AVB0"`
//! - Bytes `120..124`: big-endian `u32` `flags`
//!   - bit 0 (`0x01`): `AVB_VBMETA_IMAGE_FLAGS_HASHTREE_DISABLED` (disable dm-verity)
//!   - bit 1 (`0x02`): `AVB_VBMETA_IMAGE_FLAGS_VERIFICATION_DISABLED` (disable AVB verification)
//!   - `0x03`: both disabled (equivalent to `fastboot --disable-verity --disable-verification`)

use anyhow::{bail, Result};

pub const AVB_MAGIC: &[u8; 4] = b"AVB0";
pub const AVB_HEADER_SIZE: usize = 256;
pub const AVB_FLAGS_OFFSET: usize = 120;

pub const AVB_FLAG_HASHTREE_DISABLED: u32 = 0x01;
pub const AVB_FLAG_VERIFICATION_DISABLED: u32 = 0x02;
pub const AVB_FLAG_DISABLE_ALL: u32 = AVB_FLAG_HASHTREE_DISABLED | AVB_FLAG_VERIFICATION_DISABLED;

/// Parse the big-endian `flags` field at offset 120 of an `AVB0` VBMeta header.
pub fn parse_vbmeta_flags(header: &[u8]) -> Result<u32> {
    if header.len() < AVB_HEADER_SIZE {
        bail!("VBMeta 头部长度不足 ({} < {AVB_HEADER_SIZE})", header.len());
    }
    if &header[0..4] != AVB_MAGIC {
        bail!("无效的 VBMeta 魔数（未检测到 AVB0 头部）");
    }
    Ok(u32::from_be_bytes([
        header[AVB_FLAGS_OFFSET],
        header[AVB_FLAGS_OFFSET + 1],
        header[AVB_FLAGS_OFFSET + 2],
        header[AVB_FLAGS_OFFSET + 3],
    ]))
}

/// Patch the big-endian `flags` field at offset 120 in-place, returning the previous flags value.
pub fn patch_vbmeta_header_flags(header: &mut [u8], new_flags: u32) -> Result<u32> {
    let old = parse_vbmeta_flags(header)?;
    let be = new_flags.to_be_bytes();
    header[AVB_FLAGS_OFFSET..AVB_FLAGS_OFFSET + 4].copy_from_slice(&be);
    Ok(old)
}

/// Human-readable Chinese description for AVB VBMeta flags.
pub fn describe_vbmeta_flags(flags: u32) -> String {
    match flags {
        0 => "0x00（默认开启 AVB 与 dm-verity）".into(),
        1 => "0x01（已禁用 dm-verity）".into(),
        2 => "0x02（已禁用 AVB 校验）".into(),
        3 => "0x03（已禁用 dm-verity 与 AVB 校验）".into(),
        other => format!("0x{other:02X}（自定义标志位）"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vbmeta_header_parse_and_patch_roundtrip() {
        let mut hdr = [0u8; AVB_HEADER_SIZE];
        hdr[0..4].copy_from_slice(AVB_MAGIC);
        assert_eq!(parse_vbmeta_flags(&hdr).unwrap(), 0);

        let prev = patch_vbmeta_header_flags(&mut hdr, AVB_FLAG_DISABLE_ALL).unwrap();
        assert_eq!(prev, 0);
        assert_eq!(&hdr[120..124], &[0, 0, 0, 3]);
        assert_eq!(parse_vbmeta_flags(&hdr).unwrap(), 3);

        let prev2 = patch_vbmeta_header_flags(&mut hdr, AVB_FLAG_HASHTREE_DISABLED).unwrap();
        assert_eq!(prev2, 3);
        assert_eq!(parse_vbmeta_flags(&hdr).unwrap(), 1);

        // Reject invalid magic
        let mut bad = [0u8; AVB_HEADER_SIZE];
        bad[0..4].copy_from_slice(b"NOPE");
        assert!(parse_vbmeta_flags(&bad).is_err());
        assert!(patch_vbmeta_header_flags(&mut bad, 3).is_err());
    }
}
