//! Android 14–17 FBEv2 & Metadata Encryption runtime engine for Meridian Recovery.
//!
//! Architecture (aligned with Skyward Recovery):
//! - Reuses native device TEE / KeyMint / Weaver / Gatekeeper HAL services directly from
//!   read-only `super` partitions (zero per-device HAL bloat in ramdisk).
//! - Ephemeral HAL lifecycle: brings up HALs only during decryption, then tears them down
//!   cleanly once keys are installed in the kernel (`dm-default-key` + `fscrypt` keyring),
//!   preserving Fastbootd `super` exclusivity, Wi-Fi 7, CS40L26 haptics, HTTP, and MTP.

pub mod binder_aidl;
pub mod dm_default_key;
pub mod fscrypt;
pub mod hal_runner;
pub mod orchestrator;

pub use fscrypt::is_data_ce_unlocked;
pub use orchestrator::{
    current_state, retry_probe, start_background_probe, submit_credential, take_ui_dirty,
    teardown_for_fastbootd, teardown_for_reboot,
};
