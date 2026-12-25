//! Android 14–17 FBEv2 & Metadata Encryption runtime engine for Meridian Recovery.
//!
//! Clean-room architecture aligned with Skyward Recovery:
//! - Mounts read-only `super` partitions + essential APEX containers (`com.android.runtime`,
//!   `vndk`, `i18n`) via loop devices and runs native `linkerconfig`.
//! - Parses `/vendor/etc/init/*.rc` & VINTF manifests to launch native TEE / eSE / KeyMint
//!   (TEE + StrongBox) / Weaver / Gatekeeper services with exact arguments & env.
//! - Ephemeral HAL lifecycle: tears down HALs & APEX mounts once keys are installed in the
//!   kernel (`dm-default-key` + `fscrypt`), preserving Fastbootd, Wi-Fi 7, CS40L26, HTTP & MTP.

pub mod apex;
pub mod binder_aidl;
pub mod dm_default_key;
pub mod fscrypt;
pub mod hal_runner;
pub mod orchestrator;

pub use fscrypt::is_data_ce_unlocked;
pub use orchestrator::{
    current_state, diagnostic_report, is_verifying, retry_probe, start_background_probe,
    submit_credential, submit_credential_async, take_ui_dirty, take_unlock_result,
    teardown_for_fastbootd, teardown_for_reboot,
};
