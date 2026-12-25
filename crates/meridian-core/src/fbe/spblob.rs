//! AOSP `SyntheticPasswordCrypto` & `SyntheticPasswordManager` pure-Rust protocol engine.
//!
//! Covers Android 10–17 (`SYNTHETIC_PASSWORD_VERSION_V1`, `V2`, `V3`):
//! - Pattern encoding (`LockPatternUtils.patternToByteArray`)
//! - `personalisedHash` (128-byte padded SHA-512 domain-separated hash)
//! - Two-layer AES-256-GCM SP blob wrap/unwrap (V1 & V2/V3)
//! - Weaver key derivation & secret mixing
//! - CE `fbe-key` derivation and Linux `fscrypt` v2 HKDF-SHA512 key identifier calculation

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use anyhow::{bail, ensure, Result};
use hkdf::Hkdf;
use scrypt::{scrypt, Params as ScryptParams};
use sha2::{Digest, Sha256, Sha512};
use zeroize::Zeroizing;

pub const SP_VERSION_V1: u8 = 1;
pub const SP_VERSION_V2: u8 = 2;
pub const SP_VERSION_V3: u8 = 3;

pub const SP_TYPE_DEFAULT: u8 = 0;
pub const SP_TYPE_PASSWORD: u8 = 1;
pub const SP_TYPE_TOKEN: u8 = 2;

const SHA512_BLOCK_LEN: usize = 128;
const GCM_NONCE_LEN: usize = 12;
const GCM_TAG_LEN: usize = 16;

pub const PERSONALIZATION_APPLICATION_ID: &[u8] = b"application-id";
pub const PERSONALIZATION_SECDIS_KEY: &[u8] = b"secdis-key-encryption";
pub const PERSONALIZATION_FBE_KEY: &[u8] = b"fbe-key";
pub const PERSONALIZATION_WEAVER_KEY: &[u8] = b"weaver-key";
pub const PERSONALIZATION_WEAVER_PASSWORD: &[u8] = b"weaver-pwd";
pub const PERSONALIZATION_AUTHSECRET_KEY: &[u8] = b"authsecret-key";
pub const PERSONALIZATION_SP_KEY: &[u8] = b"synthetic_password_key";
pub const PERSONALIZATION_CONTEXT: &[u8] = b"android-synthetic-password-personalization-context";
pub const DEFAULT_PASSWORD: &[u8] = b"default-password";

/// Decoded AOSP `HardwareAuthToken` (`android.hardware.security.keymint.HardwareAuthToken`)
/// unpacked from Gatekeeper's 69-byte `hw_auth_token_t` wire struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareAuthToken {
    pub challenge: i64,
    pub user_id: i64,
    pub authenticator_id: i64,
    pub authenticator_type: i32,
    pub timestamp_ms: i64,
    pub mac: [u8; 32],
}

impl HardwareAuthToken {
    /// Decode 69-byte AOSP `hw_auth_token_t`:
    /// `version(1) | challenge(8 LE) | user_id(8 LE) | authenticator_id(8 LE) | authenticator_type(4 BE) | timestamp(8 BE) | hmac(32)`.
    pub fn from_gatekeeper_bytes(raw: &[u8]) -> Result<Self> {
        ensure!(
            raw.len() == 69,
            "hw_auth_token_t 长度应为 69 字节，实际 {} 字节",
            raw.len()
        );
        ensure!(raw[0] == 0, "不支持的 hw_auth_token_t 版本: {}", raw[0]);
        let challenge = i64::from_le_bytes(raw[1..9].try_into().unwrap());
        let user_id = i64::from_le_bytes(raw[9..17].try_into().unwrap());
        let authenticator_id = i64::from_le_bytes(raw[17..25].try_into().unwrap());
        let authenticator_type = u32::from_be_bytes(raw[25..29].try_into().unwrap()) as i32;
        let timestamp_ms = u64::from_be_bytes(raw[29..37].try_into().unwrap()) as i64;
        let mut mac = [0u8; 32];
        mac.copy_from_slice(&raw[37..69]);
        Ok(Self {
            challenge,
            user_id,
            authenticator_id,
            authenticator_type,
            timestamp_ms,
            mac,
        })
    }
}

/// Parsed header + payload of `/data/system_de/0/spblob/<handle>.spblob`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpBlob {
    pub version: u8,
    pub protector_type: u8,
    pub payload: Vec<u8>,
}

impl SpBlob {
    pub fn parse(raw: &[u8]) -> Result<Self> {
        ensure!(raw.len() >= 2 + GCM_NONCE_LEN + GCM_TAG_LEN, "spblob 长度不足");
        let version = raw[0];
        ensure!(
            matches!(version, SP_VERSION_V1 | SP_VERSION_V2 | SP_VERSION_V3),
            "不支持的 spblob 版本: {version}"
        );
        let protector_type = raw[1];
        Ok(Self {
            version,
            protector_type,
            payload: raw[2..].to_vec(),
        })
    }

    pub fn is_default_empty(&self) -> bool {
        self.protector_type == SP_TYPE_DEFAULT
    }
}

/// Parsed `/data/system_de/0/spblob/<handle>.pwd` metadata (scrypt params + salt).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PwdMetadata {
    pub credential_type: u8,
    pub log_n: u8,
    pub log_r: u8,
    pub log_p: u8,
    pub salt: Vec<u8>,
}

impl PwdMetadata {
    /// Parse AOSP `PasswordData.fromBytes` binary format:
    /// `[credType: i32 BE][scryptN: u8][scryptR: u8][scryptP: u8][saltLen: i32 BE][salt...]`
    pub fn parse(raw: &[u8]) -> Result<Self> {
        ensure!(raw.len() >= 11, "pwd 文件长度不足: {}", raw.len());
        let cred_type = i32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let log_n = raw[4];
        let log_r = raw[5];
        let log_p = raw[6];
        let salt_len = i32::from_be_bytes([raw[7], raw[8], raw[9], raw[10]]);
        ensure!(
            salt_len >= 0 && raw.len() >= 11 + salt_len as usize,
            "pwd salt 长度越界: {salt_len}"
        );
        let salt = raw[11..11 + salt_len as usize].to_vec();
        Ok(Self {
            credential_type: cred_type.clamp(0, 255) as u8,
            log_n,
            log_r,
            log_p,
            salt,
        })
    }

    /// Run `scrypt` over raw credential bytes using the exact parameters from `.pwd`.
    pub fn stretch_credential(&self, cred_bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        let r = 1u32
            .checked_shl(self.log_r as u32)
            .ok_or_else(|| anyhow::anyhow!("pwd scrypt log_r 溢出"))?;
        let p = 1u32
            .checked_shl(self.log_p as u32)
            .ok_or_else(|| anyhow::anyhow!("pwd scrypt log_p 溢出"))?;
        let params = ScryptParams::new(self.log_n, r, p, 32)
            .map_err(|e| anyhow::anyhow!("pwd scrypt 参数无效: {e}"))?;
        let mut out = Zeroizing::new(vec![0u8; 32]);
        scrypt(cred_bytes, &self.salt, &params, &mut out)
            .map_err(|e| anyhow::anyhow!("pwd scrypt 运算失败: {e}"))?;
        Ok(out)
    }
}

/// Encode 0-based pattern node indices into AOSP Android 10–17 `LockPatternUtils.patternToByteArray`.
///
/// For a 3x3 grid, node `i` (`0..9`) encodes as ASCII `'1' + i` (`0x31..=0x39`), matching
/// modern Android `LockPatternUtils.patternToByteArray(pattern, gridSize)` where 1-based byte
/// values `'1'..` are used in `SyntheticPasswordManager`.
pub fn encode_pattern_aosp(nodes: &[u8], grid_size: u8) -> Vec<u8> {
    let max_nodes = grid_size.saturating_mul(grid_size);
    nodes
        .iter()
        .copied()
        .filter(|&n| n < max_nodes)
        .map(|n| b'1'.wrapping_add(n))
        .collect()
}

/// AOSP `SyntheticPasswordCrypto.personalisedHash(personalization, message...)`:
/// `SHA-512(zero_pad_128(personalization) || message[0] || message[1] || ...)`.
pub fn personalised_hash(personalization: &[u8], chunks: &[&[u8]]) -> [u8; 64] {
    let mut padded = [0u8; SHA512_BLOCK_LEN];
    let copy_len = personalization.len().min(SHA512_BLOCK_LEN);
    padded[..copy_len].copy_from_slice(&personalization[..copy_len]);
    let mut hasher = Sha512::new();
    hasher.update(padded);
    for c in chunks {
        hasher.update(c);
    }
    let d = hasher.finalize();
    let mut out = [0u8; 64];
    out.copy_from_slice(&d);
    out
}

/// Derive a 32-byte AES-256 key from `key_material` and `personalization` via `personalisedHash`.
pub fn derive_aes256_key(personalization: &[u8], chunks: &[&[u8]]) -> Zeroizing<[u8; 32]> {
    let full = personalised_hash(personalization, chunks);
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&full[..32]);
    key
}

/// Derive the 16-byte Weaver slot key from a stretched credential (AOSP `passwordToWeaverKey`).
pub fn derive_weaver_key(stretched_credential: &[u8]) -> Zeroizing<[u8; 16]> {
    let hash = personalised_hash(PERSONALIZATION_WEAVER_KEY, &[stretched_credential]);
    let mut key = Zeroizing::new([0u8; 16]);
    key.copy_from_slice(&hash[..16]);
    key
}

/// Combine stretched credential + Weaver secret into the protector secret (`passwordTokenToSecret`).
pub fn combine_weaver_secret(
    stretched_credential: &[u8],
    weaver_secret: &[u8],
) -> Zeroizing<Vec<u8>> {
    let hash = personalised_hash(
        PERSONALIZATION_WEAVER_PASSWORD,
        &[stretched_credential, weaver_secret],
    );
    Zeroizing::new(hash[..32].to_vec())
}

/// Transform protector secret under `secdiscardable` (AOSP `transformUnderSecdiscardable`).
pub fn transform_under_secdiscardable(
    protector_secret: &[u8],
    secdiscardable: &[u8],
) -> Zeroizing<Vec<u8>> {
    let secdis_hash = Sha256::digest(secdiscardable);
    let mut combined = Zeroizing::new(Vec::with_capacity(protector_secret.len() + 32));
    combined.extend_from_slice(protector_secret);
    combined.extend_from_slice(&secdis_hash);
    combined
}

/// Software AES-256-GCM decrypt `[12B nonce][ciphertext][16B tag]`.
pub fn aes256_gcm_decrypt(key_bytes: &[u8; 32], blob: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    ensure!(
        blob.len() >= GCM_NONCE_LEN + GCM_TAG_LEN,
        "AES-GCM 密文长度不足"
    );
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key_bytes));
    let nonce = Nonce::from_slice(&blob[..GCM_NONCE_LEN]);
    let pt = cipher
        .decrypt(nonce, &blob[GCM_NONCE_LEN..])
        .map_err(|_| anyhow::anyhow!("AES-256-GCM 认证解密失败（凭据错误或数据损坏）"))?;
    Ok(Zeroizing::new(pt))
}

/// Software AES-256-GCM encrypt producing `[12B nonce][ciphertext][16B tag]`.
pub fn aes256_gcm_encrypt(
    key_bytes: &[u8; 32],
    nonce_bytes: &[u8; GCM_NONCE_LEN],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key_bytes));
    let nonce = Nonce::from_slice(nonce_bytes);
    let ct = cipher
        .encrypt(nonce, plaintext)
        .map_err(|_| anyhow::anyhow!("AES-256-GCM 加密失败"))?;
    let mut out = Vec::with_capacity(GCM_NONCE_LEN + ct.len());
    out.extend_from_slice(nonce_bytes);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Unwrap a Synthetic Password blob (`V1`, `V2`, or `V3`) given the software `application_id`
/// and a KeyMint decryption closure `km_decrypt(nonce_12b, ct_and_tag)`.
///
/// - **V1** (legacy): KeyMint outer → Software AES-256-GCM inner
/// - **V2 / V3** (Android 9–17): Software AES-256-GCM outer → KeyMint inner
pub fn decrypt_sp_blob<F>(
    blob: &SpBlob,
    application_id: &[u8],
    mut km_decrypt: F,
) -> Result<Zeroizing<Vec<u8>>>
where
    F: FnMut(&[u8; GCM_NONCE_LEN], &[u8]) -> Result<Zeroizing<Vec<u8>>>,
{
    let sw_key = derive_aes256_key(PERSONALIZATION_APPLICATION_ID, &[application_id]);

    match blob.version {
        SP_VERSION_V1 => {
            ensure!(blob.payload.len() >= GCM_NONCE_LEN + GCM_TAG_LEN, "V1 spblob 过短");
            let mut iv = [0u8; GCM_NONCE_LEN];
            iv.copy_from_slice(&blob.payload[..GCM_NONCE_LEN]);
            let intermediate = km_decrypt(&iv, &blob.payload[GCM_NONCE_LEN..])?;
            aes256_gcm_decrypt(&sw_key, &intermediate)
        }
        SP_VERSION_V2 | SP_VERSION_V3 => {
            let intermediate = aes256_gcm_decrypt(&sw_key, &blob.payload)?;
            ensure!(
                intermediate.len() >= GCM_NONCE_LEN + GCM_TAG_LEN,
                "V2/V3 内层密文过短"
            );
            let mut iv = [0u8; GCM_NONCE_LEN];
            iv.copy_from_slice(&intermediate[..GCM_NONCE_LEN]);
            km_decrypt(&iv, &intermediate[GCM_NONCE_LEN..])
        }
        v => bail!("未知的 spblob 版本: {v}"),
    }
}

/// Derive the CE storage unlock secret (`fbe-key`) from the unwrapped Synthetic Password.
///
/// Matches AOSP `SyntheticPassword.deriveKeyStorePassword()` / `deriveFbeKey()`:
/// `personalisedHash("fbe-key", sp)[..32]`.
pub fn derive_ce_secret(synthetic_password: &[u8]) -> Zeroizing<[u8; 32]> {
    derive_aes256_key(PERSONALIZATION_FBE_KEY, &[synthetic_password])
}

/// Generate ordered CE unlock secret candidates covering Android 10–17 upgrade paths:
/// 1. 32-byte raw `personalisedHash("fbe-key", sp)[..32]` (Android 14–17 V3 standard)
/// 2. 64-byte full SHA-512 `personalisedHash("fbe-key", sp)` (Android 12–13 / OEM variants)
/// 3. 64-byte lowercase ASCII hex encoding of (1) (legacy `deriveDiskEncryptionKey` string path)
/// 4. If `sp` is 64-byte ASCII hex, also derive (1) from hex-decoded 32-byte raw SP.
pub fn derive_ce_secret_candidates(synthetic_password: &[u8]) -> Vec<Zeroizing<Vec<u8>>> {
    let full = personalised_hash(PERSONALIZATION_FBE_KEY, &[synthetic_password]);
    let raw32 = full[..32].to_vec();
    let mut hex64 = Vec::with_capacity(64);
    for &b in &raw32 {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        hex64.push(HEX[(b >> 4) as usize]);
        hex64.push(HEX[(b & 0x0f) as usize]);
    }

    let mut out = vec![
        Zeroizing::new(raw32),
        Zeroizing::new(full.to_vec()),
        Zeroizing::new(hex64),
    ];

    if synthetic_password.len() == 64 && synthetic_password.iter().all(|b| b.is_ascii_hexdigit()) {
        if let Some(decoded) = decode_hex_bytes(synthetic_password) {
            let dec_full = personalised_hash(PERSONALIZATION_FBE_KEY, &decoded.as_slice().chunks(decoded.len()).collect::<Vec<_>>());
            out.push(Zeroizing::new(dec_full[..32].to_vec()));
        }
    }
    out
}

fn decode_hex_bytes(hex: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    if hex.len() % 2 != 0 {
        return None;
    }
    let val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Zeroizing::new(Vec::with_capacity(hex.len() / 2));
    for pair in hex.chunks_exact(2) {
        out.push((val(pair[0])? << 4) | val(pair[1])?);
    }
    Some(out)
}

/// Compute Linux kernel `fscrypt` policy v2 16-byte key identifier via RFC 5869 HKDF-SHA512.
///
/// Matches `fs/crypto/hkdf.c`:
/// - `PRK = HKDF-Extract(salt = "", IKM = raw_master_key)`
/// - `OKM = HKDF-Expand(PRK, info = "fscrypt\0" || 0x01, L = 16)`
pub fn compute_fscrypt_v2_key_id(raw_master_key: &[u8]) -> Result<[u8; 16]> {
    ensure!(!raw_master_key.is_empty(), "fscrypt 主密钥为空");
    let hk = Hkdf::<Sha512>::new(None, raw_master_key);
    let mut id = [0u8; 16];
    let info = b"fscrypt\0\x01";
    hk.expand(info, &mut id)
        .map_err(|_| anyhow::anyhow!("HKDF-SHA512 派生 fscrypt key_id 失败"))?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_encoding_matches_android_10_to_17() {
        // L-shape on 3x3 grid: (0,0)->(1,0)->(2,0)->(2,1) = nodes [0, 3, 6, 7]
        assert_eq!(encode_pattern_aosp(&[0, 3, 6, 7], 3), b"1478");
        // Out-of-range nodes filtered safely
        assert_eq!(encode_pattern_aosp(&[0, 8, 9, 255], 3), b"19");
    }

    #[test]
    fn spblob_v3_and_v1_roundtrip_with_wrong_password_rejection() -> Result<()> {
        let sp_plaintext = b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let km_key = [0x42u8; 32];
        let weaver_secret = [0x99u8; 16];
        let secdis = [0x77u8; 64];

        // Construct .pwd metadata (fast scrypt params logN=4, logR=3, logP=0)
        let mut pwd_bytes = Vec::new();
        pwd_bytes.extend_from_slice(&1i32.to_be_bytes());
        pwd_bytes.push(4);
        pwd_bytes.push(3);
        pwd_bytes.push(0);
        pwd_bytes.extend_from_slice(&16i32.to_be_bytes());
        pwd_bytes.extend_from_slice(b"saltsaltsaltsalt");
        let pwd = PwdMetadata::parse(&pwd_bytes)?;

        let stretched = pwd.stretch_credential(b"123456")?;
        let weaver_key = derive_weaver_key(&stretched);
        assert_eq!(weaver_key.len(), 16);

        let prot_secret = combine_weaver_secret(&stretched, &weaver_secret);
        let app_id = transform_under_secdiscardable(&prot_secret, &secdis);
        let sw_key = derive_aes256_key(PERSONALIZATION_APPLICATION_ID, &[&app_id]);

        // --- Test V3 (KeyMint inner, Software outer) ---
        let inner_ct = aes256_gcm_encrypt(&km_key, &[0x11u8; 12], sp_plaintext)?;
        let outer_ct = aes256_gcm_encrypt(&sw_key, &[0x22u8; 12], &inner_ct)?;
        let mut raw_v3 = vec![SP_VERSION_V3, SP_TYPE_PASSWORD];
        raw_v3.extend_from_slice(&outer_ct);
        let blob_v3 = SpBlob::parse(&raw_v3)?;

        let recovered = decrypt_sp_blob(&blob_v3, &app_id, |iv, ct_tag| {
            let mut joined = Vec::with_capacity(12 + ct_tag.len());
            joined.extend_from_slice(iv);
            joined.extend_from_slice(ct_tag);
            aes256_gcm_decrypt(&km_key, &joined)
        })?;
        assert_eq!(&recovered[..], sp_plaintext);

        // Wrong PIN must fail AES-GCM authentication before touching KeyMint
        let wrong_stretched = pwd.stretch_credential(b"654321")?;
        let wrong_prot = combine_weaver_secret(&wrong_stretched, &weaver_secret);
        let wrong_app_id = transform_under_secdiscardable(&wrong_prot, &secdis);
        assert!(decrypt_sp_blob(&blob_v3, &wrong_app_id, |_, _| {
            panic!("V3 wrong credential should fail outer GCM before KeyMint")
        })
        .is_err());

        // --- Test V1 (Software inner, KeyMint outer) ---
        let inner_sw = aes256_gcm_encrypt(&sw_key, &[0x33u8; 12], sp_plaintext)?;
        let outer_km = aes256_gcm_encrypt(&km_key, &[0x44u8; 12], &inner_sw)?;
        let mut raw_v1 = vec![SP_VERSION_V1, SP_TYPE_PASSWORD];
        raw_v1.extend_from_slice(&outer_km);
        let blob_v1 = SpBlob::parse(&raw_v1)?;
        let recovered_v1 = decrypt_sp_blob(&blob_v1, &app_id, |iv, ct_tag| {
            let mut joined = Vec::with_capacity(12 + ct_tag.len());
            joined.extend_from_slice(iv);
            joined.extend_from_slice(ct_tag);
            aes256_gcm_decrypt(&km_key, &joined)
        })?;
        assert_eq!(&recovered_v1[..], sp_plaintext);

        // Derive CE secret and fscrypt v2 key identifier
        let ce = derive_ce_secret(&recovered);
        let cands = derive_ce_secret_candidates(&recovered);
        assert_eq!(cands.len(), 4); // 64B hex SP triggers all 4 Android 10-17 candidates
        assert_eq!(cands[0].as_slice(), &ce[..]);
        assert_eq!(cands[1].len(), 64);
        assert_eq!(cands[2].len(), 64);
        let key_id = compute_fscrypt_v2_key_id(&ce[..])?;
        assert_ne!(key_id, [0u8; 16]);

        // Decode 69-byte Gatekeeper hw_auth_token_t
        let mut raw_hat = [0u8; 69];
        raw_hat[0] = 0;
        raw_hat[1..9].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        raw_hat[9..17].copy_from_slice(&42u64.to_le_bytes());
        raw_hat[25..29].copy_from_slice(&1u32.to_be_bytes()); // HW_AUTH_PASSWORD
        raw_hat[29..37].copy_from_slice(&987654u64.to_be_bytes());
        raw_hat[37..69].fill(0xEE);
        let hat = HardwareAuthToken::from_gatekeeper_bytes(&raw_hat)?;
        assert_eq!(hat.challenge, 0x1122_3344_5566_7788);
        assert_eq!(hat.user_id, 42);
        assert_eq!(hat.authenticator_type, 1);
        assert_eq!(hat.timestamp_ms, 987654);
        assert_eq!(hat.mac, [0xEEu8; 32]);
        Ok(())
    }
}
