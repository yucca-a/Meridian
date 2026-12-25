//! Clean-room Skyward-aligned native Android HAL service orchestrator.
//!
//! Dynamically mounts read-only partitions from `super` + essential APEX containers
//! (`/apex/com.android.runtime`, `vndk`, `i18n`), runs native `/system/bin/linkerconfig`
//! (with permissive fallback), parses `/vendor/etc/init/*.rc` & VINTF manifests to launch
//! exact TEE / eSE / KeyMint (TEE + StrongBox) / Weaver / Gatekeeper services with their
//! real CLI arguments and env vars, and tears everything down cleanly on `teardown()` / `Drop`.

use anyhow::Result;
use meridian_core::fbe::fstab::{parse_fstab, DataCryptoConfig};
use meridian_core::fbe::init_rc::{
    parse_init_rc, parse_vintf_manifest, InitRcService, VintfHalEntry,
};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::fbe::apex::MountedApexSession;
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
    let dirs = [
        PathBuf::from("/vendor/etc"),
        PathBuf::from("/odm/etc"),
        PathBuf::from("/first_stage_ramdisk"),
        PathBuf::from("/system/etc"),
        PathBuf::from("/etc"),
    ];
    let mut files: Vec<PathBuf> = Vec::new();
    for dir in &dirs {
        if let Ok(rd) = fs::read_dir(dir) {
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

/// Parse all `init.*.rc` service blocks across vendor/odm/system init directories.
pub fn discover_init_rc_services(dirs: &[&Path]) -> Vec<InitRcService> {
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(rd) = fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("rc"))
            .collect();
        files.sort();
        for f in files {
            if let Ok(txt) = fs::read_to_string(&f) {
                out.extend(parse_init_rc(&txt));
            }
        }
    }
    out
}

/// Parse VINTF manifests from `/vendor/etc/vintf` and `/odm/etc/vintf`.
pub fn discover_vintf_hals() -> Vec<VintfHalEntry> {
    let mut files = vec![
        PathBuf::from("/vendor/etc/vintf/manifest.xml"),
        PathBuf::from("/odm/etc/vintf/manifest.xml"),
    ];
    for dir in ["/vendor/etc/vintf/manifest", "/odm/etc/vintf/manifest"] {
        if let Ok(rd) = fs::read_dir(dir) {
            let mut local: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("xml"))
                .collect();
            local.sort();
            files.extend(local);
        }
    }
    let mut out = Vec::new();
    for f in files {
        if let Ok(xml) = fs::read_to_string(&f) {
            out.extend(parse_vintf_manifest(&xml));
        }
    }
    out
}

/// Build the permissive recovery linker config fallback when native `/system/bin/linkerconfig`
/// cannot run.
pub fn build_recovery_ld_config() -> String {
    let paths = [
        "/system/lib64",
        "/system/lib64/bootstrap",
        "/system_root/system/lib64",
        "/system_root/system/lib64/bootstrap",
        "/system_ext/lib64",
        "/vendor/lib64",
        "/vendor/lib64/hw",
        "/odm/lib64",
        "/apex/com.android.runtime/lib64/bionic",
    ]
    .join(":");
    format!(
        "dir.recovery = /system/bin\n\
         dir.vendor = /vendor/bin\n\
         dir.odm = /odm/bin\n\
         [recovery]\n\
         additional.namespaces = system\n\
         namespace.default.isolated = false\n\
         namespace.default.search.paths = {paths}\n\
         namespace.default.permitted.paths = /system:/system_root:/system_ext:/vendor:/odm:/apex\n\
         [vendor]\n\
         namespace.default.isolated = false\n\
         namespace.default.search.paths = {paths}\n\
         namespace.default.permitted.paths = /system:/system_root:/system_ext:/vendor:/odm:/apex\n\
         [odm]\n\
         namespace.default.isolated = false\n\
         namespace.default.search.paths = {paths}\n\
         namespace.default.permitted.paths = /system:/system_root:/system_ext:/vendor:/odm:/apex\n"
    )
}

/// Build `LD_LIBRARY_PATH` including dynamically mounted VNDK/runtime APEX directories.
pub fn recovery_ld_library_path() -> String {
    let mut dirs = vec![
        "/vendor/lib64".to_string(),
        "/vendor/lib64/hw".to_string(),
        "/odm/lib64".to_string(),
        "/system/lib64".to_string(),
        "/system_root/system/lib64".to_string(),
        "/system_ext/lib64".to_string(),
        "/apex/com.android.runtime/lib64/bionic".to_string(),
    ];
    if let Ok(rd) = fs::read_dir("/apex") {
        let mut extra: Vec<String> = rd
            .flatten()
            .map(|e| e.path().join("lib64"))
            .filter(|p| p.is_dir())
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        extra.sort();
        for p in extra {
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    dirs.join(":")
}

/// Fallback filename-pattern HAL binary scanner (used only if `init/*.rc` lacks declarations).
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

/// Resolve an Android RC path (e.g. `/system/bin/...`) to an existing path in Recovery
/// (checking `/system_root/system/...` if `/system/...` is not populated).
fn resolve_service_binary(rc_bin: &str) -> Option<PathBuf> {
    let p = Path::new(rc_bin);
    if p.is_file() {
        return Some(p.to_path_buf());
    }
    if let Some(rest) = rc_bin.strip_prefix("/system/") {
        let alt = PathBuf::from(format!("/system_root/system/{rest}"));
        if alt.is_file() {
            return Some(alt);
        }
    }
    None
}

/// Generate a complete FBEv2 diagnostic report for `/tmp/meridian.log` and `fbe-diag`.
pub fn collect_diagnostic_snapshot() -> String {
    let mut out = String::from("=== MERIDIAN FBEv2 DIAGNOSTIC ===\n");
    match discover_data_crypto_config() {
        Some((p, cfg)) => {
            out.push_str(&format!(
                "fstab: {} -> {} (dev={}, fs={}, inlinecrypt={}, wrapped={})\n",
                p.display(),
                cfg.summary(),
                cfg.userdata_dev,
                cfg.data_fs_type,
                cfg.inlinecrypt_mount_opt,
                cfg.uses_wrapped_keys()
            ));
        }
        None => out.push_str("fstab: <not found>\n"),
    }

    let dev_nodes: Vec<&str> = [
        "/dev/binder",
        "/dev/vndbinder",
        "/dev/hwbinder",
        "/dev/device-mapper",
        "/dev/qseecom",
        "/dev/smcinvoke",
        "/dev/tee0",
        "/dev/nq-nci",
    ]
    .into_iter()
    .filter(|p| Path::new(p).exists())
    .collect();
    out.push_str(&format!("dev nodes: {}\n", dev_nodes.join(", ")));

    if let Ok(rd) = fs::read_dir("/apex") {
        let mut names: Vec<String> = rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        out.push_str(&format!("mounted /apex: {}\n", names.join(", ")));
    }

    let vintf = discover_vintf_hals();
    let sec_vintf: Vec<String> = vintf
        .iter()
        .filter(|h| {
            let l = h.name.to_ascii_lowercase();
            l.contains("keymint") || l.contains("keymaster") || l.contains("weaver") || l.contains("gatekeeper")
        })
        .map(|h| format!("{}[{}]: {:?}", h.name, h.format, h.fqnames))
        .collect();
    out.push_str(&format!("vintf security HALs: {}\n", sec_vintf.join(" ; ")));

    let rc_svcs = discover_init_rc_services(&[
        Path::new("/vendor/etc/init"),
        Path::new("/odm/etc/init"),
    ]);
    let sec_rc: Vec<String> = rc_svcs
        .iter()
        .filter(|s| s.is_keymint() || s.is_weaver() || s.is_gatekeeper() || s.is_tee_or_ese_dep())
        .map(|s| format!("{} -> {} {:?}", s.name, s.binary, s.args))
        .collect();
    out.push_str(&format!("rc security services ({}):\n", sec_rc.len()));
    for line in sec_rc {
        out.push_str(&format!("  - {line}\n"));
    }
    out
}

/// Manages temporary APEX mounts + native Android HAL processes during FBEv2 decryption.
pub struct EphemeralHalSession {
    apex: MountedApexSession,
    children: Vec<(String, Child)>,
    created_ld_config: bool,
}

impl EphemeralHalSession {
    pub fn empty() -> Self {
        Self {
            apex: MountedApexSession::empty(),
            children: Vec::new(),
            created_ld_config: false,
        }
    }

    /// Mount read-only `super` partitions + essential APEXes, configure linkerconfig, sync
    /// security patch props, and launch Binder managers + TEE/eSE + KeyMint/Weaver/Gatekeeper.
    pub fn start() -> Result<Self> {
        let mut sess = Self::empty();
        let mounted = lp_dm::mount_super_for_hal_reuse();
        hal_log(&format!("mounted super partitions for HAL reuse: {mounted:?}"));

        // Mount persist / efs / firmware_mnt read-only if present (required by QSEE/StrongBox/eSE)
        let slot = Command::new("getprop")
            .arg("ro.boot.slot_suffix")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let mut extra_mounts: Vec<(String, &'static str)> = vec![
            ("/dev/block/by-name/persist".into(), "/mnt/vendor/persist"),
            ("/dev/block/by-name/efs".into(), "/mnt/vendor/efs"),
            ("/dev/block/by-name/modem".into(), "/vendor/firmware_mnt"),
            ("/dev/block/by-name/apnhlos".into(), "/vendor/firmware_mnt"),
        ];
        if !slot.is_empty() {
            extra_mounts.insert(2, (format!("/dev/block/by-name/modem{slot}"), "/vendor/firmware_mnt"));
        }
        for (dev, mp) in extra_mounts {
            if Path::new(&dev).exists() && !lp_dm::is_mounted(mp) {
                let _ = lp_dm::mount_ro(&dev, mp);
            }
        }

        // Mount essential APEX packages (com.android.runtime, vndk, i18n) so linker64 & bionic work
        sess.apex = MountedApexSession::mount_essential();

        // Ensure /linkerconfig/ld.config.txt: prefer native /system/bin/linkerconfig, else fallback
        let ld_cfg = Path::new("/linkerconfig/ld.config.txt");
        if !ld_cfg.exists() {
            let _ = fs::create_dir_all("/linkerconfig");
            let native_lc = resolve_service_binary("/system/bin/linkerconfig");
            let generated = native_lc.is_some_and(|lc| {
                Command::new(&lc)
                    .args(["--target", "/linkerconfig"])
                    .env("LD_LIBRARY_PATH", recovery_ld_library_path())
                    .status()
                    .is_ok_and(|s| s.success())
                    && ld_cfg.is_file()
            });
            if generated {
                sess.created_ld_config = true;
                hal_log("generated /linkerconfig/ld.config.txt via native linkerconfig");
            } else if fs::write(ld_cfg, build_recovery_ld_config()).is_ok() {
                sess.created_ld_config = true;
                hal_log("generated permissive fallback /linkerconfig/ld.config.txt");
            }
        }

        Self::sync_security_patch_props();

        let ld_path = recovery_ld_library_path();
        let mut launched_bins: HashSet<PathBuf> = HashSet::new();

        // 1. Binder managers (servicemanager + optional vndservicemanager / hwservicemanager)
        for mgr in [
            "/system/bin/servicemanager",
            "/system/bin/vndservicemanager",
            "/system/bin/hwservicemanager",
        ] {
            if let Some(bin) = resolve_service_binary(mgr) {
                let name = bin.file_name().unwrap_or_default().to_string_lossy().to_string();
                if name == "vndservicemanager" && !Path::new("/dev/vndbinder").exists() {
                    continue;
                }
                if name == "hwservicemanager" && !Path::new("/dev/hwbinder").exists() {
                    continue;
                }
                if !Self::process_running(&name) && launched_bins.insert(bin.clone()) {
                    sess.spawn_daemon(&bin, &[], &[], &ld_path);
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }

        // 2. Discover exact RC services (preserving real args & setenv!)
        let rc_services = discover_init_rc_services(&[
            Path::new("/vendor/etc/init"),
            Path::new("/odm/etc/init"),
            Path::new("/system_root/system/etc/init"),
        ]);

        // 2a. TEE / QSEE / eSE prerequisite daemons first
        for svc in rc_services.iter().filter(|s| s.is_tee_or_ese_dep()) {
            if let Some(bin) = resolve_service_binary(&svc.binary) {
                let cname = bin.file_name().unwrap_or_default().to_string_lossy().to_string();
                if !Self::process_running(&cname) && launched_bins.insert(bin.clone()) {
                    sess.spawn_daemon(&bin, &svc.args, &svc.env, &ld_path);
                }
            }
        }
        // Fallback TEE daemon scan if RC didn't declare any
        let daemon_dirs = [Path::new("/vendor/bin"), Path::new("/odm/bin")];
        for bin in find_hal_binaries(
            &daemon_dirs,
            &["qseecomd", "ssgtzd", "qteeconnector", "tzdaemon", "teegris", "tee-supplicant"],
        ) {
            let cname = bin.file_name().unwrap_or_default().to_string_lossy().to_string();
            if !Self::process_running(&cname) && launched_bins.insert(bin.clone()) {
                sess.spawn_daemon(&bin, &[], &[], &ld_path);
            }
        }
        std::thread::sleep(Duration::from_millis(160));

        // 2b. Security HALs from RC (KeyMint TEE + StrongBox, Weaver, Gatekeeper)
        for svc in rc_services
            .iter()
            .filter(|s| s.is_keymint() || s.is_weaver() || s.is_gatekeeper())
        {
            if let Some(bin) = resolve_service_binary(&svc.binary) {
                let cname = bin.file_name().unwrap_or_default().to_string_lossy().to_string();
                if !Self::process_running(&cname) && launched_bins.insert(bin.clone()) {
                    sess.spawn_daemon(&bin, &svc.args, &svc.env, &ld_path);
                }
            }
        }

        // Fallback HAL binary scan if RC was empty/missing
        let hal_dirs = [
            Path::new("/vendor/bin/hw"),
            Path::new("/odm/bin/hw"),
            Path::new("/system/bin/hw"),
            Path::new("/system_root/system/bin/hw"),
        ];
        for bin in find_hal_binaries(&hal_dirs, &["keymint", "weaver", "gatekeeper"]) {
            let cname = bin.file_name().unwrap_or_default().to_string_lossy().to_string();
            if !Self::process_running(&cname) && launched_bins.insert(bin.clone()) {
                sess.spawn_daemon(&bin, &[], &[], &ld_path);
            }
        }

        Ok(sess)
    }

    /// Wait up to `timeout` for `IKeyMintDevice` to register on `/dev/binder`.
    pub fn wait_for_keymint(&self, timeout: Duration) -> Result<BinderCryptoHal> {
        let deadline = Instant::now() + timeout;
        let mut last_err = anyhow::anyhow!("等待 KeyMint 服务超时");
        while Instant::now() < deadline {
            match BinderCryptoHal::connect() {
                Ok(hal) => {
                    hal_log(&format!(
                        "connected KeyMint AIDL (strongbox={}, weaver={}, gatekeeper={})",
                        hal.has_strongbox(),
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

    fn spawn_daemon(
        &mut self,
        bin: &Path,
        args: &[String],
        envs: &[(String, String)],
        ld_path: &str,
    ) {
        let label = bin.file_name().unwrap_or_default().to_string_lossy().to_string();
        let mut cmd = Command::new(bin);
        cmd.args(args)
            .env("LD_LIBRARY_PATH", ld_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        match cmd.spawn() {
            Ok(child) => {
                hal_log(&format!("spawned {label} {:?} (pid={})", args, child.id()));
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
            "ro.build.version.sdk",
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

    /// Gracefully stop all spawned HAL processes and unmount temporary APEX containers.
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
        self.apex.teardown();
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

    #[test]
    fn discover_init_rc_services_reads_vendor_rc_files() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("meridian-rc-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("android.hardware.security.keymint.rc"),
            "service keymint_sb /vendor/bin/hw/android.hardware.security.keymint-service.strongbox --sb\n    interface aidl android.hardware.security.keymint.IKeyMintDevice/strongbox\n",
        )?;
        let svcs = discover_init_rc_services(&[dir.as_path()]);
        assert_eq!(svcs.len(), 1);
        assert!(svcs[0].is_keymint());
        assert!(svcs[0].is_strongbox());
        assert_eq!(svcs[0].args, vec!["--sb"]);
        fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
