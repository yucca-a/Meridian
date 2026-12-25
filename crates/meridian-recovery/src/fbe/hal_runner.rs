//! Skyward-style ephemeral native Android HAL service runner.
//!
//! Dynamically mounts read-only partitions from `super` via `lp_dm`, prepares a clean
//! recovery linker namespace, discovers the device's own TEE / KeyMint / Weaver / Gatekeeper
//! binaries on `/vendor` & `/system`, starts them only while decryption is in progress, and
//! deterministically terminates them on `teardown()` / `Drop`.

use anyhow::Result;
use meridian_core::fbe::fstab::{parse_fstab, DataCryptoConfig};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::fbe::binder_aidl::BinderCryptoHal;
use crate::lp_dm;

fn hal_log(msg: &str) {
    let line = format!("[meridian] fbe_hal: {msg}\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open("/tmp/meridian.log") {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Candidate fstab search paths ordered by priority (vendor/odm real device fstab first).
pub fn discover_data_crypto_config() -> Option<(PathBuf, DataCryptoConfig)> {
    let mut dirs = vec![
        PathBuf::from("/vendor/etc"),
        PathBuf::from("/odm/etc"),
        PathBuf::from("/first_stage_ramdisk"),
        PathBuf::from("/system/etc"),
        PathBuf::from("/etc"),
    ];
    let mut files: Vec<PathBuf> = Vec::new();
    for dir in dirs.drain(..) {
        if let Ok(rd) = fs::read_dir(&dir) {
            let mut local: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.file_name()
                            .and_then(|s| s.to_str())
                            .is_some_and(|n| n.starts_with("fstab.") || n == "recovery.fstab")
                })
                .collect();
            local.sort();
            files.extend(local);
        }
    }

    let mut fallback: Option<(PathBuf, DataCryptoConfig)> = None;
    for path in files {
        let Ok(txt) = fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(cfg) = parse_fstab(&txt) {
            if cfg.is_encrypted() {
                return Some((path, cfg));
            }
            if fallback.is_none() {
                fallback = Some((path, cfg));
            }
        }
    }
    fallback
}

/// Build the permissive recovery linker config so vendor HALs launched out of `/vendor/bin/hw`
/// resolve both `/vendor/lib64` and `/system/lib64` (including `/system_root/system/lib64`).
pub fn build_recovery_ld_config() -> String {
    let mut paths = vec![
        "/system/lib64",
        "/system/lib64/bootstrap",
        "/system_root/system/lib64",
        "/system_root/system/lib64/bootstrap",
        "/system_ext/lib64",
        "/vendor/lib64",
        "/vendor/lib64/hw",
        "/odm/lib64",
        "/apex/com.android.runtime/lib64/bionic",
    ];
    paths.dedup();
    let joined = paths.join(":");
    format!(
        "dir.recovery = /system/bin\n\
         dir.vendor = /vendor/bin\n\
         dir.odm = /odm/bin\n\
         [recovery]\n\
         additional.namespaces = system\n\
         namespace.default.isolated = false\n\
         namespace.default.search.paths = {joined}\n\
         namespace.default.permitted.paths = /system:/system_root:/system_ext:/vendor:/odm:/apex\n\
         [vendor]\n\
         namespace.default.isolated = false\n\
         namespace.default.search.paths = {joined}\n\
         namespace.default.permitted.paths = /system:/system_root:/system_ext:/vendor:/odm:/apex\n\
         [odm]\n\
         namespace.default.isolated = false\n\
         namespace.default.search.paths = {joined}\n\
         namespace.default.permitted.paths = /system:/system_root:/system_ext:/vendor:/odm:/apex\n"
    )
}

/// Build `LD_LIBRARY_PATH` matching all mounted native partitions.
pub fn recovery_ld_library_path() -> String {
    [
        "/vendor/lib64",
        "/vendor/lib64/hw",
        "/odm/lib64",
        "/system/lib64",
        "/system_root/system/lib64",
        "/system_ext/lib64",
        "/apex/com.android.runtime/lib64/bionic",
    ]
    .join(":")
}

/// Match candidate HAL executables in `/vendor/bin/hw`, `/odm/bin/hw`, `/system/bin/hw`.
pub fn find_hal_binaries(dirs: &[&Path], patterns: &[&str]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir in dirs {
        let Ok(rd) = fs::read_dir(dir) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            if !p.is_file() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let low = name.to_ascii_lowercase();
            if patterns.iter().any(|pat| low.contains(pat)) {
                found.push(p);
            }
        }
    }
    found
}

/// Manages temporary native Android HAL processes during FBEv2 decryption.
pub struct EphemeralHalSession {
    children: Vec<(String, Child)>,
    created_ld_config: bool,
}

impl EphemeralHalSession {
    pub fn empty() -> Self {
        Self {
            children: Vec::new(),
            created_ld_config: false,
        }
    }

    /// Mount read-only `super` partitions, prepare linker environment, sync security patch
    /// props, and spawn TEE + `servicemanager` + `KeyMint` / `Weaver` / `Gatekeeper`.
    pub fn start() -> Result<Self> {
        let mut sess = Self::empty();
        let mounted = lp_dm::mount_super_for_hal_reuse();
        hal_log(&format!("mounted super partitions for HAL reuse: {mounted:?}"));

        // Mount /mnt/vendor/persist & /efs read-only if available (required by TEE/StrongBox)
        for (dev, mp) in [
            ("/dev/block/by-name/persist", "/mnt/vendor/persist"),
            ("/dev/block/by-name/efs", "/mnt/vendor/efs"),
        ] {
            if Path::new(dev).exists() && !lp_dm::is_mounted(mp) {
                let _ = lp_dm::mount_ro(dev, mp);
            }
        }

        // Ensure /linkerconfig/ld.config.txt exists if stock recovery didn't generate one
        let ld_cfg = Path::new("/linkerconfig/ld.config.txt");
        if !ld_cfg.exists() {
            let _ = fs::create_dir_all("/linkerconfig");
            if fs::write(ld_cfg, build_recovery_ld_config()).is_ok() {
                sess.created_ld_config = true;
                hal_log("generated permissive /linkerconfig/ld.config.txt");
            }
        }

        Self::sync_security_patch_props();

        let ld_path = recovery_ld_library_path();
        let hal_dirs = [
            Path::new("/vendor/bin/hw"),
            Path::new("/odm/bin/hw"),
            Path::new("/system/bin/hw"),
            Path::new("/system_root/system/bin/hw"),
        ];
        let daemon_dirs = [
            Path::new("/vendor/bin"),
            Path::new("/odm/bin"),
            Path::new("/system/bin"),
            Path::new("/system_root/system/bin"),
        ];

        // 1. Binder servicemanager
        for sm in [
            "/system/bin/servicemanager",
            "/system_root/system/bin/servicemanager",
        ] {
            if Path::new(sm).is_file() && !Self::process_running("servicemanager") {
                sess.spawn_daemon(Path::new(sm), &ld_path);
                std::thread::sleep(Duration::from_millis(120));
                break;
            }
        }

        // 2. Vendor TEE daemons (Qualcomm QSEE/SMCinoke, Samsung TZ/TEEgris, generic TEE)
        let tee_bins = find_hal_binaries(
            &daemon_dirs,
            &[
                "qseecomd",
                "ssgtzd",
                "qteeconnector",
                "tzdaemon",
                "teegris",
                "mcdrivers",
                "tee-supplicant",
            ],
        );
        for bin in tee_bins {
            let name = bin.file_name().unwrap_or_default().to_string_lossy().to_string();
            if !Self::process_running(&name) {
                sess.spawn_daemon(&bin, &ld_path);
            }
        }
        std::thread::sleep(Duration::from_millis(150));

        // 3. KeyMint, Weaver, and Gatekeeper AIDL HALs
        let sec_hals = find_hal_binaries(&hal_dirs, &["keymint", "weaver", "gatekeeper"]);
        for bin in sec_hals {
            let name = bin.file_name().unwrap_or_default().to_string_lossy().to_string();
            if !Self::process_running(&name) {
                sess.spawn_daemon(&bin, &ld_path);
            }
        }

        Ok(sess)
    }

    /// Wait up to `timeout` for `IKeyMintDevice` to become reachable on `/dev/binder`.
    pub fn wait_for_keymint(&self, timeout: Duration) -> Result<BinderCryptoHal> {
        let deadline = Instant::now() + timeout;
        let mut last_err = anyhow::anyhow!("等待 KeyMint 服务超时");
        while Instant::now() < deadline {
            match BinderCryptoHal::connect() {
                Ok(hal) => {
                    hal_log(&format!(
                        "connected KeyMint AIDL (weaver={}, gatekeeper={})",
                        hal.has_weaver(),
                        hal.has_gatekeeper()
                    ));
                    return Ok(hal);
                }
                Err(e) => {
                    last_err = e;
                    std::thread::sleep(Duration::from_millis(120));
                }
            }
        }
        Err(last_err)
    }

    fn spawn_daemon(&mut self, bin: &Path, ld_path: &str) {
        let label = bin.file_name().unwrap_or_default().to_string_lossy().to_string();
        match Command::new(bin)
            .env("LD_LIBRARY_PATH", ld_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => {
                hal_log(&format!("spawned {label} (pid={})", child.id()));
                self.children.push((label, child));
            }
            Err(e) => {
                hal_log(&format!("warn: failed to spawn {}: {e}", bin.display()));
            }
        }
    }

    fn process_running(name: &str) -> bool {
        let Ok(rd) = fs::read_dir("/proc") else {
            return false;
        };
        for ent in rd.flatten() {
            let fname = ent.file_name();
            let s = fname.to_string_lossy();
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if let Ok(comm) = fs::read_to_string(ent.path().join("comm")) {
                if comm.trim() == name {
                    return true;
                }
            }
        }
        false
    }

    fn sync_security_patch_props() {
        let prop_files = [
            "/vendor/build.prop",
            "/system_root/system/build.prop",
            "/odm/etc/build.prop",
        ];
        let keys = [
            "ro.build.version.security_patch",
            "ro.vendor.build.security_patch",
            "ro.build.version.release",
        ];
        let resetprop = ["/sbin/resetprop", "/system/bin/resetprop"]
            .into_iter()
            .find(|p| Path::new(p).is_file());
        let Some(rp) = resetprop else {
            return;
        };
        for pf in prop_files {
            let Ok(txt) = fs::read_to_string(pf) else {
                continue;
            };
            for line in txt.lines() {
                let line = line.trim();
                if let Some((k, v)) = line.split_once('=') {
                    let k = k.trim();
                    let v = v.trim();
                    if keys.contains(&k) && !v.is_empty() {
                        let _ = Command::new(rp).args([k, v]).status();
                    }
                }
            }
        }
    }

    /// Gracefully stop all spawned ephemeral HAL processes in reverse startup order.
    pub fn teardown(&mut self) {
        while let Some((name, mut child)) = self.children.pop() {
            let pid = child.id() as libc::pid_t;
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_millis(250);
            let mut exited = false;
            while Instant::now() < deadline {
                if let Ok(Some(_)) = child.try_wait() {
                    exited = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            if !exited {
                let _ = child.kill();
                let _ = child.wait();
            }
            hal_log(&format!("stopped ephemeral HAL {name} (pid={pid})"));
        }
        if self.created_ld_config {
            let _ = fs::remove_file("/linkerconfig/ld.config.txt");
            self.created_ld_config = false;
        }
    }
}

impl Drop for EphemeralHalSession {
    fn drop(&mut self) {
        self.teardown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_ld_config_contains_vendor_and_system_namespaces() {
        let cfg = build_recovery_ld_config();
        assert!(cfg.contains("[vendor]"));
        assert!(cfg.contains("/vendor/lib64"));
        assert!(cfg.contains("/system_root/system/lib64"));
        assert!(cfg.contains("/apex/com.android.runtime/lib64/bionic"));
    }

    #[test]
    fn find_hal_binaries_matches_keymint_weaver_gatekeeper() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-hal-find-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        for f in [
            "android.hardware.security.keymint-service-qti",
            "android.hardware.weaver-service.nxp",
            "android.hardware.gatekeeper-service-qti",
            "android.hardware.audio.service",
        ] {
            fs::write(dir.join(f), b"")?;
        }
        let found = find_hal_binaries(&[dir.as_path()], &["keymint", "weaver", "gatekeeper"]);
        assert_eq!(found.len(), 3);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
