//! AOSP `vold` `KeyStorage` directory parser & KeyMint decryption parameter builder.
//!
//! Aligns with AOSP `system/vold/KeyStorage.cpp`:
//! - Reads `version`, `encrypted_key`, `keymaster_key_blob` (or `keymaster_key_blob_upgraded`),
//!   `secdiscardable`, `stretching`, and optional `salt`.
//! - Computes the exact 128-byte block-padded `"Android secdiscardable SHA512"` hash.
//! - Applies `scrypt:<logN>:<logR>:<logP>` stretching when required (CE keys).

use anyhow::{bail, ensure, Context, Result};
use scrypt::{scrypt, Params as ScryptParams};
use sha2::{Digest, Sha512};
use std::fs;
use std::path::Path;
use zeroize::Zeroizing;

pub const KEYSTORAGE_VERSION_V1: &str = "1";
pub const GCM_NONCE_LEN: usize = 12;
pub const GCM_TAG_LEN: usize = 16;
const SHA512_BLOCK_LEN: usize = 128;
const SECDISCARDABLE_HASH_PREFIX: &[u8] = b"Android secdiscardable SHA512";

/// Key stretching mode recorded in `<key_dir>/stretching`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StretchingMode {
    NoPassword,
    Default,
    Scrypt { log_n: u8, log_r: u8, log_p: u8 },
}

impl StretchingMode {
    pub fn parse(raw: &str) -> Result<Self> {
        let s = raw.trim();
        if s == "nopassword" || s.is_empty() {
            return Ok(Self::NoPassword);
        }
        if s == "default" {
            return Ok(Self::Default);
        }
        if let Some(rest) = s.strip_prefix("scrypt:") {
            let parts: Vec<&str> = rest.split(':').collect();
            ensure!(parts.len() == 3, "无效的 scrypt 参数格式: {s}");
            let log_n: u8 = parts[0].parse().context("解析 scrypt logN")?;
            let log_r: u8 = parts[1].parse().context("解析 scrypt logR")?;
            let log_p: u8 = parts[2].parse().context("解析 scrypt logP")?;
            return Ok(Self::Scrypt { log_n, log_r, log_p });
        }
        bail!("不支持的 KeyStorage stretching 模式: {s}");
    }
}

/// Parsed on-disk AOSP `vold` key directory (Metadata, DE, or CE key).
#[derive(Debug, Clone)]
pub struct VoldKeyBlob {
    pub version: String,
    pub keymaster_key_blob: Vec<u8>,
    pub encrypted_key: Vec<u8>,
    pub secdiscardable: Vec<u8>,
    pub stretching: StretchingMode,
    pub salt: Option<Vec<u8>>,
}

/// Prepared inputs for `IKeyMintDevice::begin(DECRYPT, AES-256-GCM)` + `finish`.
#[derive(Debug, Clone)]
pub struct KeyMintDecryptInput {
    pub key_blob: Vec<u8>,
    pub application_id: Zeroizing<Vec<u8>>,
    pub nonce: [u8; GCM_NONCE_LEN],
    pub ciphertext_and_tag: Vec<u8>,
}

/// Compute AOSP `KeyStorage::hashSecdiscardable`:
/// `SHA-512(zero_pad_128("Android secdiscardable SHA512") || secdiscardable)`.
pub fn hash_secdiscardable(secdiscardable: &[u8]) -> [u8; 64] {
    let mut prefix = [0u8; SHA512_BLOCK_LEN];
    prefix[..SECDISCARDABLE_HASH_PREFIX.len()].copy_from_slice(SECDISCARDABLE_HASH_PREFIX);
    let mut hasher = Sha512::new();
    hasher.update(prefix);
    hasher.update(secdiscardable);
    let digest = hasher.finalize();
    let mut out = [0u8; 64];
    out.copy_from_slice(&digest);
    out
}

/// Stretch a secret according to `StretchingMode` (matching `vold/KeyStorage.cpp`).
pub fn stretch_secret(
    mode: &StretchingMode,
    secret: &[u8],
    salt: Option<&[u8]>,
) -> Result<Zeroizing<Vec<u8>>> {
    match mode {
        StretchingMode::NoPassword => Ok(Zeroizing::new(Vec::new())),
        StretchingMode::Default => Ok(Zeroizing::new(secret.to_vec())),
        StretchingMode::Scrypt { log_n, log_r, log_p } => {
            let salt = salt.ok_or_else(|| anyhow::anyhow!("scrypt 拉伸缺少 salt 文件"))?;
            let r = 1u32
                .checked_shl(*log_r as u32)
                .ok_or_else(|| anyhow::anyhow!("scrypt log_r 溢出: {log_r}"))?;
            let p = 1u32
                .checked_shl(*log_p as u32)
                .ok_or_else(|| anyhow::anyhow!("scrypt log_p 溢出: {log_p}"))?;
            let params = ScryptParams::new(*log_n, r, p, 32)
                .map_err(|e| anyhow::anyhow!("scrypt 参数无效 (logN={log_n}, r={r}, p={p}): {e}"))?;
            let mut out = Zeroizing::new(vec![0u8; 32]);
            scrypt(secret, salt, &params, &mut out)
                .map_err(|e| anyhow::anyhow!("scrypt 运算失败: {e}"))?;
            Ok(out)
        }
    }
}

impl VoldKeyBlob {
    /// Load a `vold` key directory from disk (read-only).
    pub fn load_from_dir(dir: &Path) -> Result<Self> {
        let version = fs::read_to_string(dir.join("version"))
            .with_context(|| format!("读取 {}/version 失败", dir.display()))?
            .trim()
            .to_string();
        ensure!(
            version == KEYSTORAGE_VERSION_V1,
            "不支持的 KeyStorage 版本: {version} (dir={})",
            dir.display()
        );

        let upgraded_path = dir.join("keymaster_key_blob_upgraded");
        let keymaster_key_blob = if upgraded_path.is_file() {
            let b = fs::read(&upgraded_path)?;
            if !b.is_empty() {
                b
            } else {
                fs::read(dir.join("keymaster_key_blob"))
                    .with_context(|| format!("读取 {}/keymaster_key_blob 失败", dir.display()))?
            }
        } else {
            fs::read(dir.join("keymaster_key_blob"))
                .with_context(|| format!("读取 {}/keymaster_key_blob 失败", dir.display()))?
        };
        ensure!(!keymaster_key_blob.is_empty(), "keymaster_key_blob 为空");

        let encrypted_key = fs::read(dir.join("encrypted_key"))
            .with_context(|| format!("读取 {}/encrypted_key 失败", dir.display()))?;
        ensure!(
            encrypted_key.len() > GCM_NONCE_LEN + GCM_TAG_LEN,
            "encrypted_key 长度过短: {} 字节",
            encrypted_key.len()
        );

        let secdiscardable = fs::read(dir.join("secdiscardable"))
            .with_context(|| format!("读取 {}/secdiscardable 失败", dir.display()))?;
        let stretching_raw = fs::read_to_string(dir.join("stretching"))
            .unwrap_or_else(|_| "nopassword".to_string());
        let stretching = StretchingMode::parse(&stretching_raw)?;

        let salt_path = dir.join("salt");
        let salt = if salt_path.is_file() {
            Some(fs::read(&salt_path)?)
        } else {
            None
        };

        Ok(Self {
            version,
            keymaster_key_blob,
            encrypted_key,
            secdiscardable,
            stretching,
            salt,
        })
    }

    /// Build `KeyMintDecryptInput` (`APPLICATION_ID`, 12B GCM IV, ciphertext+tag)
    /// for a given optional secret (empty for Metadata/DE keys, `fbe-key` for CE keys).
    pub fn build_keymint_input(&self, secret: &[u8]) -> Result<KeyMintDecryptInput> {
        let secdis_hash = hash_secdiscardable(&self.secdiscardable);
        let stretched = stretch_secret(&self.stretching, secret, self.salt.as_deref())?;

        let mut app_id = Zeroizing::new(Vec::with_capacity(64 + stretched.len()));
        app_id.extend_from_slice(&secdis_hash);
        app_id.extend_from_slice(&stretched);

        let mut nonce = [0u8; GCM_NONCE_LEN];
        nonce.copy_from_slice(&self.encrypted_key[..GCM_NONCE_LEN]);
        let ciphertext_and_tag = self.encrypted_key[GCM_NONCE_LEN..].to_vec();

        Ok(KeyMintDecryptInput {
            key_blob: self.keymaster_key_blob.clone(),
            application_id: app_id,
            nonce,
            ciphertext_and_tag,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keystorage_nopassword_and_scrypt_parsing() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-keyblob-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;

        fs::write(dir.join("version"), "1")?;
        fs::write(dir.join("keymaster_key_blob"), b"KM_BLOB_SAMPLE")?;
        let mut enc = vec![0x11u8; GCM_NONCE_LEN];
        enc.extend_from_slice(&[0x22u8; 32]);
        enc.extend_from_slice(&[0x33u8; GCM_TAG_LEN]);
        fs::write(dir.join("encrypted_key"), &enc)?;
        fs::write(dir.join("secdiscardable"), vec![0xAAu8; 64])?;
        fs::write(dir.join("stretching"), "nopassword")?;

        let blob = VoldKeyBlob::load_from_dir(&dir)?;
        let km_in = blob.build_keymint_input(b"")?;
        assert_eq!(km_in.application_id.len(), 64);
        assert_eq!(km_in.nonce, [0x11u8; 12]);
        assert_eq!(km_in.ciphertext_and_tag.len(), 48);

        // Now test scrypt stretching with fast test params (logN=4, logR=3 -> r=8, logP=0 -> p=1)
        fs::write(dir.join("stretching"), "scrypt:4:3:0")?;
        fs::write(dir.join("salt"), b"0123456789abcdef")?;
        let blob2 = VoldKeyBlob::load_from_dir(&dir)?;
        let km_in2 = blob2.build_keymint_input(b"ce-secret-material")?;
        assert_eq!(km_in2.application_id.len(), 96); // 64B secdis hash + 32B scrypt
        assert_eq!(&km_in2.application_id[..64], &km_in.application_id[..64]);

        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
