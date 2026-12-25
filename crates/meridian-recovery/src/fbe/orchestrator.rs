//! Asynchronous FBEv2 decryption orchestrator & lifecycle manager.
//!
//! Runs off the 120Hz UI thread (mirroring `wifi.rs`):
//! 1. Probes `/data` + `fstab` + `/metadata` at boot.
//! 2. Unlocks `dm-default-key` metadata encryption & mounts `/data` if needed.
//! 3. Installs DE fscrypt key, inspects `locksettings.db` + `spblob/`.
//! 4. Silently auto-unlocks CE if no screen lock is set, or transitions to
//!    `FbeState::LockedNeedsCredential` for `Page::Decrypt`.
//! 5. On successful unlock, binds `/sdcard`, marks UI dirty, and tears down ephemeral HALs.

use anyhow::{bail, Result};
use meridian_core::fbe::fstab::DataCryptoConfig;
use meridian_core::fbe::hal::{
    decrypt_vold_key, unwrap_ce_secret_with_hal, CryptoHal, SpUnlockContext,
};
use meridian_core::fbe::keyblob::VoldKeyBlob;
use meridian_core::fbe::spblob::{PwdMetadata, SpBlob};
use meridian_core::fbe::sqlite_ro::{read_keystore2_blob, read_locksettings_db};
use meridian_core::fbe::{CredentialType, FbeState, UnlockPrompt, UnlockResult, UserCredential};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::fbe::dm_default_key::{
    map_userdata_default_key, unmap_userdata_default_key, DefaultKeyTargetSpec,
};
use crate::fbe::fscrypt::{add_encryption_key, is_data_ce_unlocked};
use crate::fbe::hal_runner::{discover_data_crypto_config, EphemeralHalSession};
use crate::lp_dm;

enum FbeCmd {
    Probe,
    Submit {
        cred: UserCredential,
        reply: mpsc::Sender<UnlockResult>,
    },
    Teardown {
        unmap_userdata: bool,
        done: mpsc::Sender<()>,
    },
}

struct FbeWorker {
    state: Arc<Mutex<FbeState>>,
    tx: mpsc::Sender<FbeCmd>,
    ui_dirty: Arc<AtomicBool>,
    just_unlocked: Arc<AtomicBool>,
}

static WORKER: OnceLock<FbeWorker> = OnceLock::new();

fn fbe_log(msg: &str) {
    let line = format!("[meridian] fbe: {msg}\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open("/tmp/meridian.log") {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Start the background FBE probe & unlock worker (idempotent).
pub fn start_background_probe() {
    let worker = ensure_worker();
    let _ = worker.tx.send(FbeCmd::Probe);
}

pub fn retry_probe() -> FbeState {
    let worker = ensure_worker();
    let _ = worker.tx.send(FbeCmd::Probe);
    current_state()
}

pub fn current_state() -> FbeState {
    WORKER
        .get()
        .and_then(|w| w.state.lock().ok().map(|g| g.clone()))
        .unwrap_or_else(|| {
            if is_data_ce_unlocked() {
                FbeState::Unlocked
            } else {
                FbeState::Probing
            }
        })
}

pub fn submit_credential(cred: UserCredential) -> UnlockResult {
    let worker = ensure_worker();
    let (reply_tx, reply_rx) = mpsc::channel();
    if worker
        .tx
        .send(FbeCmd::Submit {
            cred,
            reply: reply_tx,
        })
        .is_err()
    {
        return UnlockResult::Error("FBE 后台工作线程未运行".into());
    }
    reply_rx
        .recv_timeout(Duration::from_secs(30))
        .unwrap_or_else(|_| UnlockResult::Error("验证超时，请重试".into()))
}

pub fn take_ui_dirty() -> bool {
    WORKER
        .get()
        .map(|w| w.ui_dirty.swap(false, Ordering::Relaxed))
        .unwrap_or(false)
}

pub fn take_just_unlocked() -> bool {
    WORKER
        .get()
        .map(|w| w.just_unlocked.swap(false, Ordering::Relaxed))
        .unwrap_or(false)
}

/// Tear down temporary HAL daemons and remove `dm-default-key` userdata mapping before Fastbootd.
pub fn teardown_for_fastbootd() {
    if let Some(w) = WORKER.get() {
        let (tx, rx) = mpsc::channel();
        let _ = w.tx.send(FbeCmd::Teardown {
            unmap_userdata: true,
            done: tx,
        });
        let _ = rx.recv_timeout(Duration::from_secs(3));
    } else {
        let _ = unmap_userdata_default_key();
    }
}

/// Tear down temporary HAL daemons cleanly before reboot/poweroff.
pub fn teardown_for_reboot() {
    if let Some(w) = WORKER.get() {
        let (tx, rx) = mpsc::channel();
        let _ = w.tx.send(FbeCmd::Teardown {
            unmap_userdata: false,
            done: tx,
        });
        let _ = rx.recv_timeout(Duration::from_secs(2));
    }
}

fn ensure_worker() -> &'static FbeWorker {
    WORKER.get_or_init(|| {
        let initial = if is_data_ce_unlocked() {
            FbeState::Unlocked
        } else {
            FbeState::Probing
        };
        let state = Arc::new(Mutex::new(initial));
        let ui_dirty = Arc::new(AtomicBool::new(false));
        let just_unlocked = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<FbeCmd>();

        let state_bg = Arc::clone(&state);
        let dirty_bg = Arc::clone(&ui_dirty);
        let unlocked_bg = Arc::clone(&just_unlocked);

        std::thread::spawn(move || {
            let mut active_hal: Option<EphemeralHalSession> = None;
            let mut cached_cfg: Option<DataCryptoConfig> = None;
            let mut cached_handle: u64 = 0;

            while let Ok(cmd) = rx.recv() {
                match cmd {
                    FbeCmd::Probe => {
                        let next = run_probe_step(&mut active_hal, &mut cached_cfg, &mut cached_handle);
                        let is_now_unlocked = next.is_unlocked();
                        if is_now_unlocked {
                            bind_sdcard_if_ready();
                            // Ephemeral HAL policy: release HALs immediately once CE is unlocked!
                            if let Some(mut h) = active_hal.take() {
                                h.teardown();
                            }
                            unlocked_bg.store(true, Ordering::Relaxed);
                        }
                        if let Ok(mut g) = state_bg.lock() {
                            *g = next;
                        }
                        dirty_bg.store(true, Ordering::Relaxed);
                    }
                    FbeCmd::Submit { cred, reply } => {
                        let res = run_unlock_step(
                            &mut active_hal,
                            cached_cfg.as_ref(),
                            cached_handle,
                            &cred,
                        );
                        if matches!(res, UnlockResult::Success) {
                            bind_sdcard_if_ready();
                            if let Some(mut h) = active_hal.take() {
                                h.teardown();
                            }
                            if let Ok(mut g) = state_bg.lock() {
                                *g = FbeState::Unlocked;
                            }
                            unlocked_bg.store(true, Ordering::Relaxed);
                            dirty_bg.store(true, Ordering::Relaxed);
                        } else if let UnlockResult::WrongCredential { throttle_ms, .. }
                        | UnlockResult::Throttled { throttle_ms } = &res
                        {
                            if let Ok(mut g) = state_bg.lock() {
                                if let FbeState::LockedNeedsCredential(ref mut p) = *g {
                                    p.failed_attempts = p.failed_attempts.saturating_add(1);
                                    p.throttle_remaining_ms = *throttle_ms;
                                }
                            }
                            dirty_bg.store(true, Ordering::Relaxed);
                        }
                        let _ = reply.send(res);
                    }
                    FbeCmd::Teardown {
                        unmap_userdata,
                        done,
                    } => {
                        if let Some(mut h) = active_hal.take() {
                            h.teardown();
                        }
                        if unmap_userdata {
                            let _ = unmap_userdata_default_key();
                        }
                        let _ = done.send(());
                    }
                }
            }
        });

        FbeWorker {
            state,
            tx,
            ui_dirty,
            just_unlocked,
        }
    })
}

fn mount_metadata_if_needed(cfg: &DataCryptoConfig) {
    if lp_dm::is_mounted("/metadata") {
        return;
    }
    let dev = cfg
        .metadata_dev
        .as_deref()
        .unwrap_or("/dev/block/by-name/metadata");
    if !Path::new(dev).exists() {
        return;
    }
    let _ = fs::create_dir_all("/metadata");
    let mut fs_order = Vec::new();
    if let Some(ref f) = cfg.metadata_fs_type {
        fs_order.push(f.as_str());
    }
    for f in ["ext4", "f2fs"] {
        if !fs_order.contains(&f) {
            fs_order.push(f);
        }
    }
    for fst in fs_order {
        if Command::new("mount")
            .args(["-t", fst, "-o", "ro", dev, "/metadata"])
            .status()
            .is_ok_and(|s| s.success())
        {
            fbe_log(&format!("mounted {dev} ({fst}, ro) -> /metadata"));
            return;
        }
    }
}

fn mount_data_block(dev: &str, cfg: &DataCryptoConfig) -> Result<()> {
    if lp_dm::is_mounted("/data") {
        return Ok(());
    }
    let _ = fs::create_dir_all("/data");
    let mut opts = vec!["noatime", "nosuid", "nodev"];
    if cfg.inlinecrypt_mount_opt || cfg.uses_wrapped_keys() {
        opts.push("inlinecrypt");
    }
    let opt_str = opts.join(",");
    let fs_candidates = if cfg.data_fs_type == "ext4" {
        ["ext4", "f2fs"]
    } else {
        ["f2fs", "ext4"]
    };
    for fst in fs_candidates {
        if Command::new("mount")
            .args(["-t", fst, "-o", &opt_str, dev, "/data"])
            .status()
            .is_ok_and(|s| s.success())
        {
            fbe_log(&format!("mounted {dev} ({fst}, {opt_str}) -> /data"));
            return Ok(());
        }
        // Retry without inlinecrypt in case kernel build lacks option on ext4/f2fs
        if Command::new("mount")
            .args(["-t", fst, dev, "/data"])
            .status()
            .is_ok_and(|s| s.success())
        {
            fbe_log(&format!("mounted {dev} ({fst}) -> /data"));
            return Ok(());
        }
    }
    bail!("无法挂载 {dev} 至 /data");
}

fn bind_sdcard_if_ready() {
    if Path::new("/data/media/0").is_dir() && !lp_dm::is_mounted("/sdcard") {
        let _ = fs::create_dir_all("/sdcard");
        if Command::new("mount")
            .args(["--bind", "/data/media/0", "/sdcard"])
            .status()
            .is_ok_and(|s| s.success())
        {
            fbe_log("bind-mounted /data/media/0 -> /sdcard");
        }
    }
}

fn install_key_dir(
    hal: &mut dyn CryptoHal,
    key_dir: &Path,
    secret: &[u8],
    wrappedkey: bool,
) -> Result<[u8; 16]> {
    let blob = VoldKeyBlob::load_from_dir(key_dir)?;
    let km_in = blob.build_keymint_input(secret)?;
    let raw = decrypt_vold_key(hal, &km_in)?;
    let to_install = if wrappedkey {
        hal.keymint_convert_storage_key_to_ephemeral(&raw)?
    } else {
        raw
    };
    add_encryption_key(Path::new("/data"), &to_install)
}

fn run_probe_step(
    active_hal: &mut Option<EphemeralHalSession>,
    cached_cfg: &mut Option<DataCryptoConfig>,
    cached_handle: &mut u64,
) -> FbeState {
    // Fast path: already mounted and verified CE-unlocked (unencrypted/DFE or previously unlocked)
    if is_data_ce_unlocked() {
        fbe_log("probe: /data already mounted and CE-unlocked");
        return FbeState::Unlocked;
    }

    let Some((fstab_path, cfg)) = discover_data_crypto_config() else {
        fbe_log("probe: no fstab with /data found; attempting direct mount fallback");
        if Command::new("mount")
            .args(["-t", "f2fs", "/dev/block/by-name/userdata", "/data"])
            .status()
            .is_ok_and(|s| s.success())
            && is_data_ce_unlocked()
        {
            return FbeState::Unencrypted;
        }
        return FbeState::LockedUnavailable("未发现 fstab 加密配置".into());
    };
    fbe_log(&format!(
        "probe: parsed {} -> {}",
        fstab_path.display(),
        cfg.summary()
    ));
    *cached_cfg = Some(cfg.clone());

    if !cfg.is_encrypted() {
        if mount_data_block(&cfg.userdata_dev, &cfg).is_ok() {
            return FbeState::Unencrypted;
        }
        return FbeState::LockedUnavailable("无法挂载未加密的 /data".into());
    }

    mount_metadata_if_needed(&cfg);

    // Start ephemeral HALs (KeyMint / Weaver / Gatekeeper) from super
    if active_hal.is_none() {
        match EphemeralHalSession::start() {
            Ok(sess) => *active_hal = Some(sess),
            Err(e) => {
                fbe_log(&format!("HAL start failed: {e}"));
                return FbeState::LockedUnavailable(format!("安全 HAL 启动失败: {e}"));
            }
        }
    }
    let Some(sess) = active_hal.as_ref() else {
        return FbeState::LockedUnavailable("安全 HAL 会话未建立".into());
    };
    let mut hal = match sess.wait_for_keymint(Duration::from_secs(6)) {
        Ok(h) => h,
        Err(e) => {
            fbe_log(&format!("KeyMint connect failed: {e}"));
            return FbeState::LockedUnavailable(format!("KeyMint 服务未就绪: {e}"));
        }
    };

    // 1. Metadata Encryption (`dm-default-key`) if configured and `/data` not yet mounted
    if !lp_dm::is_mounted("/data") {
        let mount_dev = if let Some(ref me) = cfg.metadata_encryption {
            let key_dir = Path::new(&me.key_directory).join("key");
            match VoldKeyBlob::load_from_dir(&key_dir)
                .and_then(|b| b.build_keymint_input(b""))
                .and_then(|km| decrypt_vold_key(&mut hal, &km))
                .and_then(|raw| {
                    if me.wrappedkey_v0 {
                        hal.keymint_convert_storage_key_to_ephemeral(&raw)
                    } else {
                        Ok(raw)
                    }
                })
                .and_then(|meta_key| {
                    let spec = DefaultKeyTargetSpec::from_fstab_cipher(&me.cipher, me.wrappedkey_v0);
                    map_userdata_default_key(&cfg.userdata_dev, &spec, &meta_key)
                }) {
                Ok(dm_dev) => dm_dev,
                Err(e) => {
                    fbe_log(&format!("metadata encryption unlock failed: {e}"));
                    return FbeState::LockedUnavailable(format!("Metadata 加密解封失败: {e}"));
                }
            }
        } else {
            cfg.userdata_dev.clone()
        };

        if let Err(e) = mount_data_block(&mount_dev, &cfg) {
            fbe_log(&format!("mount /data failed: {e}"));
            return FbeState::LockedUnavailable(format!("挂载 /data 失败: {e}"));
        }
    }

    // 2. Install Device-Encrypted (DE) keys
    let wrapped = cfg.uses_wrapped_keys();
    for de_dir in [
        Path::new("/data/unencrypted/key"),
        Path::new("/data/misc/vold/user_keys/de/0"),
    ] {
        if de_dir.join("encrypted_key").is_file() {
            match install_key_dir(&mut hal, de_dir, b"", wrapped) {
                Ok(id) => fbe_log(&format!("installed DE key from {} (id={:02x?})", de_dir.display(), &id[..4])),
                Err(e) => fbe_log(&format!("warn: DE key {} failed: {e}", de_dir.display())),
            }
        }
    }

    if is_data_ce_unlocked() {
        return FbeState::Unlocked;
    }

    // 3. Read locksettings.db + spblob directory to determine credential type
    let ls_info = read_locksettings_db(Path::new("/data/system/locksettings.db"), 0).ok();
    let handle = ls_info
        .as_ref()
        .and_then(|i| i.sp_handle)
        .unwrap_or(0);
    *cached_handle = handle;

    let cred_type = ls_info
        .as_ref()
        .map(|i| i.credential_type)
        .unwrap_or(CredentialType::Password);

    // Silent auto-unlock if no lockscreen credential is configured
    if cred_type == CredentialType::None || handle == 0 {
        if matches!(
            unlock_ce_with_connected_hal(&mut hal, &cfg, handle, &UserCredential::None),
            UnlockResult::Success
        ) {
            fbe_log("auto-unlocked CE with default empty credential");
            return FbeState::Unlocked;
        }
    }

    let uses_weaver = hal.has_weaver()
        && Path::new(&format!("/data/system_de/0/spblob/{handle:016x}.weaver")).is_file();
    let enc_summary = format!(
        "{} · {}",
        cfg.summary(),
        if uses_weaver { "Weaver" } else if hal.has_gatekeeper() { "Gatekeeper" } else { "KeyMint" }
    );

    FbeState::LockedNeedsCredential(UnlockPrompt {
        user_id: 0,
        credential_type: if cred_type == CredentialType::None {
            CredentialType::Pin { expected_len: None }
        } else {
            cred_type
        },
        handle,
        uses_weaver,
        throttle_remaining_ms: 0,
        failed_attempts: 0,
        encryption_summary: enc_summary,
    })
}

fn run_unlock_step(
    active_hal: &mut Option<EphemeralHalSession>,
    cfg: Option<&DataCryptoConfig>,
    handle: u64,
    cred: &UserCredential,
) -> UnlockResult {
    let Some(cfg) = cfg else {
        return UnlockResult::Error("尚未完成 FBE 环境探测".into());
    };
    if active_hal.is_none() {
        match EphemeralHalSession::start() {
            Ok(s) => *active_hal = Some(s),
            Err(e) => return UnlockResult::Error(format!("安全 HAL 启动失败: {e}")),
        }
    }
    let mut hal = match active_hal
        .as_ref()
        .unwrap()
        .wait_for_keymint(Duration::from_secs(5))
    {
        Ok(h) => h,
        Err(e) => return UnlockResult::Error(format!("KeyMint 连接失败: {e}")),
    };
    unlock_ce_with_connected_hal(&mut hal, cfg, handle, cred)
}

fn unlock_ce_with_connected_hal(
    hal: &mut dyn CryptoHal,
    cfg: &DataCryptoConfig,
    handle: u64,
    cred: &UserCredential,
) -> UnlockResult {
    let sp_dir = Path::new("/data/system_de/0/spblob");
    let hex_handle = format!("{handle:016x}");
    let sp_raw = match fs::read(sp_dir.join(format!("{hex_handle}.spblob"))) {
        Ok(b) => b,
        Err(e) => return UnlockResult::Error(format!("读取 {hex_handle}.spblob 失败: {e}")),
    };
    let spblob = match SpBlob::parse(&sp_raw) {
        Ok(b) => b,
        Err(e) => return UnlockResult::Error(format!("解析 spblob 失败: {e}")),
    };
    let secdis = match fs::read(sp_dir.join(format!("{hex_handle}.secdis"))) {
        Ok(b) => b,
        Err(e) => return UnlockResult::Error(format!("读取 {hex_handle}.secdis 失败: {e}")),
    };
    let pwd = fs::read(sp_dir.join(format!("{hex_handle}.pwd")))
        .ok()
        .and_then(|b| PwdMetadata::parse(&b).ok());
    let weaver_slot = fs::read(sp_dir.join(format!("{hex_handle}.weaver")))
        .ok()
        .filter(|b| b.len() >= 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let gk_handle = fs::read(sp_dir.join(format!("{hex_handle}.handle"))).ok();

    let alias = format!("synthetic_password_{hex_handle}");
    let ks_entry = match read_keystore2_blob(Path::new("/data/misc/keystore/persistent.sqlite"), &alias)
    {
        Ok(Some(k)) => k,
        Ok(None) => return UnlockResult::Error(format!("persistent.sqlite 中未找到 {alias}")),
        Err(e) => return UnlockResult::Error(format!("读取 persistent.sqlite 失败: {e}")),
    };

    let ctx = SpUnlockContext {
        spblob: &spblob,
        secdiscardable: &secdis,
        pwd: pwd.as_ref(),
        weaver_slot,
        gatekeeper_handle: gk_handle.as_deref(),
        ks_key_blob: &ks_entry.blob,
    };

    let ce_secret = match unwrap_ce_secret_with_hal(hal, &ctx, cred) {
        Ok(s) => s,
        Err(unlock_err) => return unlock_err,
    };

    let ce_dir = Path::new("/data/misc/vold/user_keys/ce/0/current");
    let wrapped = cfg.uses_wrapped_keys();
    if let Err(e) = install_key_dir(hal, ce_dir, &ce_secret[..], wrapped) {
        return UnlockResult::Error(format!("CE 密钥安装至内核失败: {e}"));
    }

    if is_data_ce_unlocked() {
        UnlockResult::Success
    } else {
        UnlockResult::Error("CE 密钥已安装，但内核 fscrypt 校验未通过".into())
    }
}
