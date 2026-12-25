//! Android 14–17 `fstab.*` & `recovery.fstab` encryption parameter parser.
//!
//! Extracts `/data` and `/metadata` block paths, filesystem types, mount options
//! (`inlinecrypt`), `fileencryption=...`, `metadata_encryption=...`, and `keydirectory=...`
//! across Qualcomm/Exynos/MTK (Xiaomi HyperOS, Samsung One UI, Pixel, OnePlus).

use anyhow::{bail, Result};

/// Parsed `fileencryption=<contents>[:<filenames>[:<flags>]]` specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEncryptionSpec {
    pub contents_mode: String,
    pub filenames_mode: String,
    pub policy_version: u8,
    pub inlinecrypt_optimized: bool,
    pub emmc_optimized: bool,
    pub wrappedkey_v0: bool,
    pub iv_ino_lblk_64: bool,
    pub iv_ino_lblk_32: bool,
}

impl Default for FileEncryptionSpec {
    fn default() -> Self {
        Self {
            contents_mode: "aes-256-xts".into(),
            filenames_mode: "aes-256-cts".into(),
            policy_version: 2,
            inlinecrypt_optimized: false,
            emmc_optimized: false,
            wrappedkey_v0: false,
            iv_ino_lblk_64: false,
            iv_ino_lblk_32: false,
        }
    }
}

/// Parsed `metadata_encryption=<cipher>[:<options>]` specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataEncryptionSpec {
    pub cipher: String,
    pub wrappedkey_v0: bool,
    pub key_directory: String,
}

/// Complete `/data` + `/metadata` encryption configuration parsed from an Android fstab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataCryptoConfig {
    pub userdata_dev: String,
    pub data_fs_type: String,
    pub data_mount_flags: Vec<String>,
    pub inlinecrypt_mount_opt: bool,
    pub metadata_dev: Option<String>,
    pub metadata_fs_type: Option<String>,
    pub file_encryption: Option<FileEncryptionSpec>,
    pub metadata_encryption: Option<MetadataEncryptionSpec>,
}

impl DataCryptoConfig {
    pub fn is_encrypted(&self) -> bool {
        self.file_encryption.is_some() || self.metadata_encryption.is_some()
    }

    pub fn uses_wrapped_keys(&self) -> bool {
        self.file_encryption
            .as_ref()
            .is_some_and(|f| f.wrappedkey_v0)
            || self
                .metadata_encryption
                .as_ref()
                .is_some_and(|m| m.wrappedkey_v0)
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(fe) = &self.file_encryption {
            let mut tag = format!("FBEv{}", fe.policy_version);
            if fe.wrappedkey_v0 {
                tag.push_str(" (ICE wrappedkey)");
            }
            parts.push(tag);
        }
        if let Some(me) = &self.metadata_encryption {
            parts.push(format!("Meta:{}", me.cipher));
        }
        if parts.is_empty() {
            "未加密".into()
        } else {
            parts.join(" · ")
        }
    }
}

/// Parse a `fileencryption=` value such as:
/// - `aes-256-xts:aes-256-cts:v2+inlinecrypt_optimized+wrappedkey_v0`
/// - `::v2`
/// - `ice` (legacy alias)
pub fn parse_fileencryption_value(raw: &str, legacy_wrappedkey: bool) -> FileEncryptionSpec {
    let mut spec = FileEncryptionSpec::default();
    if raw.eq_ignore_ascii_case("ice") {
        spec.inlinecrypt_optimized = true;
        spec.wrappedkey_v0 = legacy_wrappedkey;
        return spec;
    }
    let mut segs = raw.split(':');
    if let Some(c) = segs.next() {
        let c = c.trim();
        if !c.is_empty() {
            spec.contents_mode = c.to_string();
        }
    }
    if let Some(f) = segs.next() {
        let f = f.trim();
        if !f.is_empty() {
            spec.filenames_mode = f.to_string();
        }
    }
    if let Some(flags_str) = segs.next() {
        for flag in flags_str.split('+').map(str::trim).filter(|s| !s.is_empty()) {
            match flag {
                "v1" => spec.policy_version = 1,
                "v2" => spec.policy_version = 2,
                "inlinecrypt_optimized" => spec.inlinecrypt_optimized = true,
                "emmc_optimized" => spec.emmc_optimized = true,
                "wrappedkey_v0" => spec.wrappedkey_v0 = true,
                "iv_ino_lblk_64" => spec.iv_ino_lblk_64 = true,
                "iv_ino_lblk_32" => spec.iv_ino_lblk_32 = true,
                _ => {}
            }
        }
    }
    if legacy_wrappedkey {
        spec.wrappedkey_v0 = true;
    }
    spec
}

/// Parse a `metadata_encryption=` value such as:
/// - `aes-256-xts:wrappedkey_v0`
/// - `aes-256-xts`
/// - `adiantum`
pub fn parse_metadata_encryption_value(
    raw: &str,
    key_dir: Option<&str>,
    legacy_wrappedkey: bool,
) -> MetadataEncryptionSpec {
    let mut parts = raw.split(':');
    let cipher = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("aes-256-xts")
        .to_string();
    let mut wrapped = legacy_wrappedkey;
    for opt in parts.flat_map(|p| p.split('+')).map(str::trim) {
        if opt == "wrappedkey_v0" {
            wrapped = true;
        }
    }
    let key_directory = key_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/metadata/vold/metadata_encryption")
        .to_string();
    MetadataEncryptionSpec {
        cipher,
        wrappedkey_v0: wrapped,
        key_directory,
    }
}

/// Parse an Android `fstab` text and return the `/data` (+ optional `/metadata`) crypto config.
///
/// If multiple `/data` entries exist (e.g. `f2fs` primary and `ext4` fallback), prefers the
/// first entry carrying encryption flags, or the first `/data` entry overall.
pub fn parse_fstab(text: &str) -> Result<DataCryptoConfig> {
    let mut data_candidates: Vec<DataCryptoConfig> = Vec::new();
    let mut metadata_entry: Option<(String, String)> = None;

    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }
        let src = cols[0];
        let mp = cols[1];
        let fs_type = cols[2];
        let mnt_flags: Vec<String> = cols[3]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        let fs_mgr_flags: Vec<&str> = cols[4]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();

        if mp == "/metadata" && metadata_entry.is_none() {
            metadata_entry = Some((src.to_string(), fs_type.to_string()));
            continue;
        }
        if mp != "/data" {
            continue;
        }

        let mut file_enc_raw: Option<&str> = None;
        let mut meta_enc_raw: Option<&str> = None;
        let mut key_dir: Option<&str> = None;
        let mut legacy_wrapped = false;

        for flag in &fs_mgr_flags {
            if let Some(v) = flag.strip_prefix("fileencryption=") {
                file_enc_raw = Some(v);
            } else if *flag == "fileencryption" {
                file_enc_raw = Some("");
            } else if let Some(v) = flag.strip_prefix("metadata_encryption=") {
                meta_enc_raw = Some(v);
            } else if *flag == "metadata_encryption" {
                meta_enc_raw = Some("");
            } else if let Some(v) = flag.strip_prefix("keydirectory=") {
                key_dir = Some(v);
            } else if *flag == "wrappedkey" {
                legacy_wrapped = true;
            }
        }

        let file_encryption =
            file_enc_raw.map(|v| parse_fileencryption_value(v, legacy_wrapped));
        let metadata_encryption = meta_enc_raw
            .map(|v| parse_metadata_encryption_value(v, key_dir, legacy_wrapped));
        let inlinecrypt_mount_opt = mnt_flags.iter().any(|f| f == "inlinecrypt");

        data_candidates.push(DataCryptoConfig {
            userdata_dev: src.to_string(),
            data_fs_type: fs_type.to_string(),
            data_mount_flags: mnt_flags,
            inlinecrypt_mount_opt,
            metadata_dev: None,
            metadata_fs_type: None,
            file_encryption,
            metadata_encryption,
        });
    }

    let mut chosen = if let Some(idx) = data_candidates.iter().position(|c| c.is_encrypted()) {
        data_candidates.remove(idx)
    } else if !data_candidates.is_empty() {
        data_candidates.remove(0)
    } else {
        bail!("fstab 中未找到 /data 挂载条目");
    };

    if let Some((mdev, mfs)) = metadata_entry {
        chosen.metadata_dev = Some(mdev);
        chosen.metadata_fs_type = Some(mfs);
    }
    Ok(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_xiaomi_hyperos_qcom_fstab() -> Result<()> {
        let fstab = r#"
# Qualcomm Snapdragon 8 Elite / HyperOS Android 16 fstab
/dev/block/by-name/metadata /metadata f2fs noatime,nosuid,nodev,discard wait,check,formattable,first_stage_mount
/dev/block/bootdevice/by-name/userdata /data f2fs noatime,nosuid,nodev,discard,inlinecrypt,reserve_root=32768,resgid=1065,fsync_mode=nobarrier latemount,wait,check,formattable,fileencryption=aes-256-xts:aes-256-cts:v2+inlinecrypt_optimized+wrappedkey_v0,metadata_encryption=aes-256-xts:wrappedkey_v0,keydirectory=/metadata/vold/metadata_encryption,quota,checkpoint=fs
"#;
        let cfg = parse_fstab(fstab)?;
        assert_eq!(cfg.userdata_dev, "/dev/block/bootdevice/by-name/userdata");
        assert_eq!(cfg.data_fs_type, "f2fs");
        assert!(cfg.inlinecrypt_mount_opt);
        assert_eq!(cfg.metadata_dev.as_deref(), Some("/dev/block/by-name/metadata"));
        assert_eq!(cfg.metadata_fs_type.as_deref(), Some("f2fs"));
        assert!(cfg.is_encrypted());
        assert!(cfg.uses_wrapped_keys());

        let fe = cfg.file_encryption.as_ref().unwrap();
        assert_eq!(fe.contents_mode, "aes-256-xts");
        assert_eq!(fe.filenames_mode, "aes-256-cts");
        assert_eq!(fe.policy_version, 2);
        assert!(fe.inlinecrypt_optimized);
        assert!(fe.wrappedkey_v0);

        let me = cfg.metadata_encryption.as_ref().unwrap();
        assert_eq!(me.cipher, "aes-256-xts");
        assert!(me.wrappedkey_v0);
        assert_eq!(me.key_directory, "/metadata/vold/metadata_encryption");
        Ok(())
    }

    #[test]
    fn parse_samsung_oneui_fstab_and_dfe_unencrypted() -> Result<()> {
        let samsung = r#"
/dev/block/by-name/metadata /metadata ext4 noatime,nosuid,nodev,noauto_da_alloc,discard,journal_checksum,data=ordered,errors=panic wait,check,formattable,first_stage_mount
/dev/block/by-name/userdata /data f2fs noatime,nosuid,nodev,discard,usrquota,grpquota,fsync_mode=nobarrier,reserve_root=32768,whint_mode=fs-based,inlinecrypt latemount,wait,check,fileencryption=::v2+inlinecrypt_optimized+wrappedkey_v0,keydirectory=/metadata/vold/metadata_encryption,metadata_encryption=aes-256-xts:wrappedkey_v0,quota,reservedsize=128M,checkpoint=fs
"#;
        let cfg = parse_fstab(samsung)?;
        let fe = cfg.file_encryption.as_ref().unwrap();
        assert_eq!(fe.contents_mode, "aes-256-xts");
        assert_eq!(fe.filenames_mode, "aes-256-cts");
        assert_eq!(fe.policy_version, 2);
        assert!(fe.wrappedkey_v0);
        assert!(cfg.metadata_encryption.is_some());

        let dfe = "/dev/block/by-name/userdata /data f2fs noatime,nosuid,nodev latemount,wait,check,quota\n";
        let dfe_cfg = parse_fstab(dfe)?;
        assert!(!dfe_cfg.is_encrypted());
        assert!(!dfe_cfg.uses_wrapped_keys());
        assert_eq!(dfe_cfg.summary(), "未加密");
        Ok(())
    }
}
