//! Abstract Hardware Security HAL trait (`KeyMint` / `Weaver` / `Gatekeeper`)
//! and software `MockCryptoHal` for offline end-to-end FBEv2 testing & preview.

use anyhow::{bail, Result};
use std::collections::HashMap;
use zeroize::Zeroizing;

use crate::fbe::keyblob::KeyMintDecryptInput;
use crate::fbe::spblob::{
    self, aes256_gcm_decrypt, aes256_gcm_encrypt, combine_weaver_secret, decrypt_sp_blob,
    derive_ce_secret_candidates, derive_weaver_key, transform_under_secdiscardable,
    HardwareAuthToken, PwdMetadata, SpBlob,
};
use crate::fbe::{UnlockResult, UserCredential};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WeaverReadOutcome {
    Ok(Zeroizing<Vec<u8>>),
    IncorrectKey { throttle_ms: u64 },
    Throttled { throttle_ms: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatekeeperVerifyOutcome {
    Ok { auth_token: Vec<u8> },
    Retry { throttle_ms: u64 },
    Error(String),
}

/// Platform-independent interface to Android hardware security services.
///
/// On real devices this is backed by Meridian's Binder/AIDL client talking to the
/// device's native `IKeyMintDevice`, `IWeaver`, and `IGatekeeper` HAL services.
pub trait CryptoHal {
    /// Decrypt an AES-256-GCM ciphertext using a hardware-bound KeyMint `key_blob`.
    fn keymint_decrypt(
        &mut self,
        key_blob: &[u8],
        application_id: Option<&[u8]>,
        nonce: &[u8; 12],
        ciphertext_and_tag: &[u8],
        auth_token: Option<&HardwareAuthToken>,
    ) -> Result<Zeroizing<Vec<u8>>>;

    /// Convert a long-term hardware-wrapped storage key (`wrappedkey_v0`) into an
    /// ephemeral wrapped key suitable for `dm-default-key` or `FS_IOC_ADD_ENCRYPTION_KEY`.
    fn keymint_convert_storage_key_to_ephemeral(
        &mut self,
        storage_key_blob: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>> {
        Ok(Zeroizing::new(storage_key_blob.to_vec()))
    }

    /// Read a hardware-protected Weaver slot (anti-brute-force rate-limited).
    fn weaver_read(&mut self, slot_id: u32, key: &[u8; 16]) -> Result<WeaverReadOutcome>;

    /// Verify a stretched credential against Gatekeeper (for devices without Weaver).
    fn gatekeeper_verify(
        &mut self,
        uid: u32,
        challenge: u64,
        enrolled_handle: &[u8],
        provided_password: &[u8],
    ) -> Result<GatekeeperVerifyOutcome>;
}

/// Helper: unwrap a `VoldKeyBlob` via `CryptoHal::keymint_decrypt`.
pub fn decrypt_vold_key(
    hal: &mut dyn CryptoHal,
    input: &KeyMintDecryptInput,
) -> Result<Zeroizing<Vec<u8>>> {
    hal.keymint_decrypt(
        &input.key_blob,
        Some(&input.application_id),
        &input.nonce,
        &input.ciphertext_and_tag,
        None,
    )
}

/// Complete offline-testable Synthetic Password CE secret unwrapping pipeline.
///
/// Given on-disk SP artifacts (`spblob`, `secdis`, `pwd`, optional `weaver_slot`, and
/// the KeyMint `ks_key_blob` extracted read-only from `persistent.sqlite`), verifies
/// `credential` via Weaver/Gatekeeper and returns the 32-byte `fbe-key` CE secret.
pub struct SpUnlockContext<'a> {
    pub spblob: &'a SpBlob,
    pub secdiscardable: &'a [u8],
    pub pwd: Option<&'a PwdMetadata>,
    pub weaver_slot: Option<u32>,
    pub gatekeeper_handle: Option<&'a [u8]>,
    pub ks_key_blob: &'a [u8],
}

/// Unwrap Synthetic Password and return ordered CE unlock secret candidates
/// (`derive_ce_secret_candidates`) covering Android 10–17 upgrade paths.
pub fn unwrap_ce_secret_candidates_with_hal(
    hal: &mut dyn CryptoHal,
    ctx: &SpUnlockContext<'_>,
    cred: &UserCredential,
) -> std::result::Result<Vec<Zeroizing<Vec<u8>>>, UnlockResult> {
    // 1. Default (no-password) protector fast path
    let (protector_secret, auth_token) = if ctx.spblob.is_default_empty() {
        (Zeroizing::new(spblob::DEFAULT_PASSWORD.to_vec()), None)
    } else {
        let pwd = match ctx.pwd {
            Some(p) => p,
            None => return Err(UnlockResult::Error("缺少 .pwd 密钥拉伸元数据".into())),
        };
        let raw_bytes = cred.to_aosp_bytes();
        let stretched = match pwd.stretch_credential(&raw_bytes) {
            Ok(s) => s,
            Err(e) => return Err(UnlockResult::Error(format!("凭据拉伸失败: {e}"))),
        };

        if let Some(slot_id) = ctx.weaver_slot {
            let wkey = derive_weaver_key(&stretched);
            match hal.weaver_read(slot_id, &wkey) {
                Ok(WeaverReadOutcome::Ok(secret)) => (combine_weaver_secret(&stretched, &secret), None),
                Ok(WeaverReadOutcome::IncorrectKey { throttle_ms }) => {
                    return Err(UnlockResult::WrongCredential {
                        throttle_ms,
                        message: "密码错误，请重试".into(),
                    });
                }
                Ok(WeaverReadOutcome::Throttled { throttle_ms }) => {
                    return Err(UnlockResult::Throttled { throttle_ms });
                }
                Err(e) => return Err(UnlockResult::Error(format!("Weaver 验证异常: {e}"))),
            }
        } else if let Some(gk_handle) = ctx.gatekeeper_handle {
            match hal.gatekeeper_verify(0, 0, gk_handle, &stretched) {
                Ok(GatekeeperVerifyOutcome::Ok { auth_token }) => {
                    let hat = HardwareAuthToken::from_gatekeeper_bytes(&auth_token).ok();
                    (stretched, hat)
                }
                Ok(GatekeeperVerifyOutcome::Retry { throttle_ms }) => {
                    return Err(UnlockResult::WrongCredential {
                        throttle_ms,
                        message: "密码错误，请重试".into(),
                    });
                }
                Ok(GatekeeperVerifyOutcome::Error(msg)) => {
                    return Err(UnlockResult::Error(format!("Gatekeeper 错误: {msg}")));
                }
                Err(e) => return Err(UnlockResult::Error(format!("Gatekeeper 调用失败: {e}"))),
            }
        } else {
            (stretched, None)
        }
    };

    // 2. Transform protector secret with secdiscardable and decrypt two-layer SP blob
    let app_id = transform_under_secdiscardable(&protector_secret, ctx.secdiscardable);
    let sp = decrypt_sp_blob(ctx.spblob, &app_id, |iv, ct_tag| {
        // First try without APPLICATION_ID (Android 12–17 Keystore2 standard),
        // then retry with app_id for Android versions binding APPLICATION_ID on SP key.
        hal.keymint_decrypt(ctx.ks_key_blob, None, iv, ct_tag, auth_token.as_ref())
            .or_else(|_| {
                hal.keymint_decrypt(
                    ctx.ks_key_blob,
                    Some(&app_id),
                    iv,
                    ct_tag,
                    auth_token.as_ref(),
                )
            })
    })
    .map_err(|_| UnlockResult::WrongCredential {
        throttle_ms: 0,
        message: "凭据验证失败，无法解封 Synthetic Password".into(),
    })?;

    Ok(derive_ce_secret_candidates(&sp))
}

pub fn unwrap_ce_secret_with_hal(
    hal: &mut dyn CryptoHal,
    ctx: &SpUnlockContext<'_>,
    cred: &UserCredential,
) -> std::result::Result<Zeroizing<[u8; 32]>, UnlockResult> {
    let cands = unwrap_ce_secret_candidates_with_hal(hal, ctx, cred)?;
    let mut out = Zeroizing::new([0u8; 32]);
    if let Some(first) = cands.first() {
        if first.len() >= 32 {
            out.copy_from_slice(&first[..32]);
        }
    }
    Ok(out)
}

/// Pure-software mock implementation of `CryptoHal` for offline integration tests & UI previews.
#[derive(Default)]
pub struct MockCryptoHal {
    /// Map `key_blob` -> `(raw_aes256_key, expected_app_id)`.
    pub keys: HashMap<Vec<u8>, ([u8; 32], Option<Vec<u8>>)>,
    /// Map `slot_id` -> `(expected_16b_key, secret_value, failed_count)`.
    pub weaver_slots: HashMap<u32, ([u8; 16], Vec<u8>, u32)>,
}

impl MockCryptoHal {
    pub fn register_key(&mut self, blob: Vec<u8>, key: [u8; 32], app_id: Option<Vec<u8>>) {
        self.keys.insert(blob, (key, app_id));
    }

    pub fn register_weaver_slot(&mut self, slot: u32, key: [u8; 16], value: Vec<u8>) {
        self.weaver_slots.insert(slot, (key, value, 0));
    }

    pub fn encrypt_with_registered_key(
        &self,
        blob: &[u8],
        nonce: &[u8; 12],
        plaintext: &[u8],
    ) -> Result<Vec<u8>> {
        let (key, _) = self
            .keys
            .get(blob)
            .ok_or_else(|| anyhow::anyhow!("MockKeyMint: 未注册的 key_blob"))?;
        aes256_gcm_encrypt(key, nonce, plaintext)
    }
}

impl CryptoHal for MockCryptoHal {
    fn keymint_decrypt(
        &mut self,
        key_blob: &[u8],
        application_id: Option<&[u8]>,
        nonce: &[u8; 12],
        ciphertext_and_tag: &[u8],
        _auth_token: Option<&HardwareAuthToken>,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let (key, expected_app_id) = self
            .keys
            .get(key_blob)
            .ok_or_else(|| anyhow::anyhow!("MockKeyMint: key_blob 不存在"))?;
        if let Some(exp) = expected_app_id {
            if application_id != Some(exp.as_slice()) {
                bail!("MockKeyMint: APPLICATION_ID 不匹配");
            }
        }
        let mut buf = Vec::with_capacity(12 + ciphertext_and_tag.len());
        buf.extend_from_slice(nonce);
        buf.extend_from_slice(ciphertext_and_tag);
        aes256_gcm_decrypt(key, &buf)
    }

    fn weaver_read(&mut self, slot_id: u32, key: &[u8; 16]) -> Result<WeaverReadOutcome> {
        let Some((expected, value, fails)) = self.weaver_slots.get_mut(&slot_id) else {
            bail!("MockWeaver: slot {slot_id} 不存在");
        };
        if key == expected {
            *fails = 0;
            Ok(WeaverReadOutcome::Ok(Zeroizing::new(value.clone())))
        } else {
            *fails += 1;
            let throttle_ms = if *fails >= 5 { 30_000 } else { 0 };
            Ok(WeaverReadOutcome::IncorrectKey { throttle_ms })
        }
    }

    fn gatekeeper_verify(
        &mut self,
        _uid: u32,
        _challenge: u64,
        enrolled_handle: &[u8],
        provided_password: &[u8],
    ) -> Result<GatekeeperVerifyOutcome> {
        if enrolled_handle == provided_password {
            Ok(GatekeeperVerifyOutcome::Ok {
                auth_token: vec![0x01; 69],
            })
        } else {
            Ok(GatekeeperVerifyOutcome::Retry { throttle_ms: 0 })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fbe::spblob::{
        derive_aes256_key, derive_ce_secret, PERSONALIZATION_APPLICATION_ID, SP_TYPE_PASSWORD,
        SP_VERSION_V3,
    };

    #[test]
    fn end_to_end_synthetic_password_unlock_with_mock_weaver_and_keymint() -> Result<()> {
        let mut hal = MockCryptoHal::default();
        let ks_blob = b"MOCK_KS_KEY_BLOB".to_vec();
        let km_key = [0x55u8; 32];
        hal.register_key(ks_blob.clone(), km_key, None);

        let pwd = PwdMetadata {
            credential_type: 1,
            log_n: 4,
            log_r: 3,
            log_p: 0,
            salt: b"meridian_salt_16".to_vec(),
        };
        let pin = UserCredential::Pin("258080".into());
        let stretched = pwd.stretch_credential(&pin.to_aosp_bytes())?;
        let wkey = derive_weaver_key(&stretched);
        let wsecret = vec![0xDEu8; 16];
        hal.register_weaver_slot(7, *wkey, wsecret.clone());

        let secdis = [0xCCu8; 64];
        let sp_plain = b"SYNTHETIC_PASSWORD_SECRET_64_BYTES_0123456789ABCDEF0123456789AB!";
        let prot_secret = combine_weaver_secret(&stretched, &wsecret);
        let app_id = transform_under_secdiscardable(&prot_secret, &secdis);
        let sw_key = derive_aes256_key(PERSONALIZATION_APPLICATION_ID, &[&app_id]);

        let inner = hal.encrypt_with_registered_key(&ks_blob, &[0x12; 12], sp_plain)?;
        let outer = aes256_gcm_encrypt(&sw_key, &[0x34; 12], &inner)?;
        let mut raw_sp = vec![SP_VERSION_V3, SP_TYPE_PASSWORD];
        raw_sp.extend_from_slice(&outer);
        let spblob = SpBlob::parse(&raw_sp)?;

        let ctx = SpUnlockContext {
            spblob: &spblob,
            secdiscardable: &secdis,
            pwd: Some(&pwd),
            weaver_slot: Some(7),
            gatekeeper_handle: None,
            ks_key_blob: &ks_blob,
        };

        // 5 wrong attempts trigger Weaver 30s hardware throttling
        for i in 1..=5 {
            let res = unwrap_ce_secret_with_hal(&mut hal, &ctx, &UserCredential::Pin("000000".into()));
            match res {
                Err(UnlockResult::WrongCredential { throttle_ms, .. }) => {
                    assert_eq!(throttle_ms, if i == 5 { 30_000 } else { 0 });
                }
                other => panic!("expected WrongCredential on attempt {i}, got {other:?}"),
            }
        }

        // Correct PIN recovers exact expected CE fbe-key
        let ce_key = unwrap_ce_secret_with_hal(&mut hal, &ctx, &pin)
            .expect("correct PIN must unlock CE secret");
        assert_eq!(&ce_key[..], &derive_ce_secret(sp_plain)[..]);
        Ok(())
    }
}
