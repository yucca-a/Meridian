//! Android 14–17 File-Based Encryption v2 (FBEv2) & Metadata Encryption core primitives.
//!
//! Platform-independent protocol parsers, cryptographic routines, read-only SQLite3/WAL
//! extractors for `locksettings.db` and Keystore 2.0 `persistent.sqlite`, and abstract
//! `CryptoHal` traits for KeyMint / Weaver / Gatekeeper.

pub mod fstab;
pub mod hal;
pub mod init_rc;
pub mod keyblob;
pub mod spblob;
pub mod sqlite_ro;

use zeroize::{Zeroize, ZeroizeOnDrop};

/// Type of lock screen knowledge factor (LSKF) configured for an Android user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialType {
    /// No lock screen credential (default empty Synthetic Password).
    None,
    /// Numeric PIN.
    Pin { expected_len: Option<u8> },
    /// Lock pattern grid (3x3 standard, 4x4/5x5/6x6 on custom ROMs).
    Pattern { grid_size: u8 },
    /// Alphanumeric password.
    Password,
}

impl CredentialType {
    /// Map Android `DevicePolicyManager.PASSWORD_QUALITY_*` stored in `locksettings.db`
    /// (`lockscreen.password_type`) to a Meridian `CredentialType`.
    pub fn from_android_quality(quality: i64, grid_size: u8, pin_len: Option<u8>) -> Self {
        let grid = grid_size.clamp(3, 6);
        match quality {
            0 => Self::None,
            // PASSWORD_QUALITY_SOMETHING (0x10000 = 65536) -> Pattern
            0x10000 => Self::Pattern { grid_size: grid },
            // PASSWORD_QUALITY_NUMERIC (0x20000) / NUMERIC_COMPLEX (0x30000) -> PIN
            0x20000 | 0x30000 => Self::Pin { expected_len: pin_len },
            // ALPHABETIC (0x40000) / ALPHANUMERIC (0x50000) / COMPLEX (0x60000) -> Password
            0x40000 | 0x50000 | 0x60000 => Self::Password,
            // Unknown non-zero quality defaults safely to full Password input
            _ => Self::Password,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::None => "无锁屏密码",
            Self::Pin { .. } => "数字密码 (PIN)",
            Self::Pattern { .. } => "图案解锁",
            Self::Password => "混合密码",
        }
    }
}

/// Information presented to the UI when `/data` CE storage requires user authentication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnlockPrompt {
    pub user_id: u32,
    pub credential_type: CredentialType,
    pub handle: u64,
    pub uses_weaver: bool,
    pub throttle_remaining_ms: u64,
    pub failed_attempts: u32,
    pub encryption_summary: String,
}

impl Default for UnlockPrompt {
    fn default() -> Self {
        Self {
            user_id: 0,
            credential_type: CredentialType::Pin { expected_len: Some(6) },
            handle: 0,
            uses_weaver: true,
            throttle_remaining_ms: 0,
            failed_attempts: 0,
            encryption_summary: "FBEv2 · KeyMint / Weaver".into(),
        }
    }
}

/// High-level FBE decryption state exposed by `PlatformBackend`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FbeState {
    /// `/data` is not encrypted (or DFE-patched) and mounted directly.
    Unencrypted,
    /// Boot-time metadata + DE probe is still running asynchronously.
    Probing,
    /// `/data` CE storage is unlocked and verified free of `ENOKEY`.
    Unlocked,
    /// `/data` metadata & DE are unlocked; waiting for user LSKF to unlock CE.
    LockedNeedsCredential(UnlockPrompt),
    /// Metadata encryption or HAL bring-up failed before reaching credential prompt.
    LockedUnavailable(String),
}

impl FbeState {
    pub fn is_unlocked(&self) -> bool {
        matches!(self, Self::Unencrypted | Self::Unlocked)
    }

    pub fn needs_credential(&self) -> bool {
        matches!(self, Self::LockedNeedsCredential(_))
    }
}

/// Sensitive user-entered credential; automatically zeroized on drop.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub enum UserCredential {
    None,
    Pin(String),
    Password(String),
    /// 0-based cell indices (row * grid_size + col) in drawing order.
    Pattern { nodes: Vec<u8>, grid_size: u8 },
}

impl std::fmt::Debug for UserCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => write!(f, "UserCredential::None"),
            Self::Pin(s) => write!(f, "UserCredential::Pin(len={})", s.len()),
            Self::Password(s) => write!(f, "UserCredential::Password(len={})", s.len()),
            Self::Pattern { nodes, grid_size } => {
                write!(f, "UserCredential::Pattern({grid_size}x{grid_size}, len={})", nodes.len())
            }
        }
    }
}

impl UserCredential {
    /// Encode credential into the exact byte representation expected by AOSP
    /// `SyntheticPasswordManager` (Android 10–17).
    pub fn to_aosp_bytes(&self) -> zeroize::Zeroizing<Vec<u8>> {
        match self {
            Self::None => zeroize::Zeroizing::new(Vec::new()),
            Self::Pin(s) | Self::Password(s) => zeroize::Zeroizing::new(s.as_bytes().to_vec()),
            Self::Pattern { nodes, grid_size } => {
                zeroize::Zeroizing::new(spblob::encode_pattern_aosp(nodes, *grid_size))
            }
        }
    }
}

/// Outcome of submitting a user credential to unlock `/data` CE storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnlockResult {
    /// CE keys unlocked and installed into the kernel fscrypt keyring.
    Success,
    /// Credential rejected by Weaver / Gatekeeper / GCM tag verification.
    WrongCredential { throttle_ms: u64, message: String },
    /// Hardware anti-brute-force throttling is active; wait before retrying.
    Throttled { throttle_ms: u64 },
    /// Unrecoverable or unexpected backend failure (HAL error, missing key, etc.).
    Error(String),
}
