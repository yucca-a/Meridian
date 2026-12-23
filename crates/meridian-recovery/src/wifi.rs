//! Clean-room Universal Linux Wi-Fi manager for Meridian Recovery.
//! Dynamically maps & mounts the device's own read-only `vendor_dlkm` / `vendor` / firmware
//! partitions via `lptools`, loads the matching Wi-Fi kernel modules (`qca_cld3`, `cnss2`,
//! `bcmdhd`, `wlan_drv_gen4m`, etc.) with zero per-device ramdisk bloat, brings up `wlan0`
//! via native Linux ioctls, drives static `wpa_supplicant`/`wpa_cli`, and acquires IPv4 via
//! a pure-Rust DHCPv4 client (zero `ip`/`ifconfig`/`udhcpc` dependency).

use anyhow::{bail, Result};
use meridian_core::{WifiNetwork, WifiStatus};
use std::fs::OpenOptions;
use std::io::Write;
use std::net::{Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const WPA_CTRL_DIR: &str = "/tmp/wpa_ctrl";
const WPA_CONF_PATH: &str = "/tmp/meridian_wpa.conf";

struct WifiCache {
    enabled: bool,
    status: WifiStatus,
    networks: Vec<WifiNetwork>,
    busy_label: Option<String>,
}

enum WifiCmd {
    Scan,
    SetEnabled(bool),
    Connect { ssid: String, password: String },
}

struct WifiWorker {
    cache: Arc<Mutex<WifiCache>>,
    tx: mpsc::Sender<WifiCmd>,
    ui_dirty: Arc<AtomicBool>,
}

static WORKER: OnceLock<WifiWorker> = OnceLock::new();

pub fn start_background_worker() {
    let _ = WORKER.get_or_init(|| {
        let has_preloaded = find_wlan_iface().is_some();
        let initial = WifiCache {
            enabled: has_preloaded,
            status: WifiStatus {
                available: has_preloaded,
                connected: false,
                ssid: String::new(),
                ip: String::new(),
                detail: if has_preloaded {
                    "正在初始化 Wi-Fi...".into()
                } else {
                    "点击开启或扫描以加载 Wi-Fi".into()
                },
            },
            networks: Vec::new(),
            busy_label: if has_preloaded {
                Some("正在初始化 Wi-Fi...".into())
            } else {
                None
            },
        };
        let cache = Arc::new(Mutex::new(initial));
        let ui_dirty = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<WifiCmd>();

        let cache_bg = Arc::clone(&cache);
        let dirty_bg = Arc::clone(&ui_dirty);
        std::thread::spawn(move || {
            // Only auto-scan on boot if wlan0 was already brought up by ramdisk/init;
            // otherwise stay lazy until the user opens/toggles Wi-Fi (saves power & prevents
            // uninitialized MHI PCIe Wi-Fi chips from tripping watchdog resets at boot).
            if let Some(iface) = find_wlan_iface() {
                let _ = iface_up(&iface);
                let _ = ensure_wpa_supplicant(&iface);
                let nets = scan_networks_sync().unwrap_or_default();
                let st = query_wifi_status_sync();
                if let Ok(mut g) = cache_bg.lock() {
                    g.status = st;
                    g.networks = nets;
                    g.busy_label = None;
                }
                dirty_bg.store(true, Ordering::Relaxed);
            }

            // 3. Command loop + periodic passive status refresh every 3s
            loop {
                match rx.recv_timeout(Duration::from_secs(3)) {
                    Ok(WifiCmd::SetEnabled(en)) => {
                        if !en {
                            let _ = Command::new("killall").arg("wpa_supplicant").status();
                            if let Some(iface) = find_wlan_iface() {
                                let _ = std::fs::remove_file(Path::new(WPA_CTRL_DIR).join(&iface));
                                let _ = iface_down(&iface);
                            }
                            if let Ok(mut g) = cache_bg.lock() {
                                g.enabled = false;
                                g.networks.clear();
                                g.busy_label = None;
                                g.status = WifiStatus {
                                    available: false,
                                    connected: false,
                                    ssid: String::new(),
                                    ip: String::new(),
                                    detail: "已关闭".into(),
                                };
                            }
                            dirty_bg.store(true, Ordering::Relaxed);
                        } else {
                            if let Ok(mut g) = cache_bg.lock() {
                                g.enabled = true;
                                g.busy_label = Some("正在开启...".into());
                                g.status.available = true;
                            }
                            dirty_bg.store(true, Ordering::Relaxed);
                            let mut boot_msg = String::new();
                            if find_wlan_iface().is_none() {
                                boot_msg = bootstrap_wifi_driver();
                            }
                            if let Some(iface) = find_wlan_iface() {
                                let _ = iface_up(&iface);
                                let _ = ensure_wpa_supplicant(&iface);
                                let res = scan_networks_sync();
                                let st = query_wifi_status_sync();
                                if let Ok(mut g) = cache_bg.lock() {
                                    if g.enabled {
                                        g.status = st;
                                        if let Ok(list) = res {
                                            g.networks = list;
                                        }
                                        g.busy_label = None;
                                    }
                                }
                            } else if let Ok(mut g) = cache_bg.lock() {
                                g.enabled = false;
                                g.networks.clear();
                                g.busy_label = None;
                                g.status = WifiStatus {
                                    available: false,
                                    connected: false,
                                    ssid: String::new(),
                                    ip: String::new(),
                                    detail: if boot_msg.is_empty() { "未检测到 Wi-Fi 设备".into() } else { boot_msg },
                                };
                            }
                            dirty_bg.store(true, Ordering::Relaxed);
                        }
                    }
                    Ok(WifiCmd::Scan) => {
                        let is_en = cache_bg.lock().map(|g| g.enabled).unwrap_or(true);
                        if !is_en {
                            continue;
                        }
                        if let Ok(mut g) = cache_bg.lock() {
                            g.busy_label = Some("正在扫描...".into());
                        }
                        dirty_bg.store(true, Ordering::Relaxed);
                        let res = scan_networks_sync();
                        let st = query_wifi_status_sync();
                        if let Ok(mut g) = cache_bg.lock() {
                            if g.enabled {
                                g.status = st;
                                if let Ok(list) = res {
                                    g.networks = list;
                                }
                                g.busy_label = None;
                            }
                        }
                        dirty_bg.store(true, Ordering::Relaxed);
                    }
                    Ok(WifiCmd::Connect { ssid, password }) => {
                        if let Ok(mut g) = cache_bg.lock() {
                            g.busy_label = Some(format!("正在连接 {ssid}..."));
                        }
                        dirty_bg.store(true, Ordering::Relaxed);
                        let res = connect_network_sync(&ssid, &password);
                        let mut st = query_wifi_status_sync();
                        if let Err(e) = res {
                            st.detail = format!("连接失败: {e}");
                        }
                        if let Ok(mut g) = cache_bg.lock() {
                            if g.enabled {
                                g.status = st;
                                g.busy_label = None;
                            }
                        }
                        dirty_bg.store(true, Ordering::Relaxed);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let is_en = cache_bg.lock().map(|g| g.enabled).unwrap_or(true);
                        if !is_en {
                            continue;
                        }
                        let st = query_wifi_status_sync();
                        if let Ok(mut g) = cache_bg.lock() {
                            if g.enabled
                                && (g.status.connected != st.connected
                                    || g.status.ip != st.ip
                                    || g.status.ssid != st.ssid
                                    || g.status.available != st.available)
                            {
                                g.status = st;
                                dirty_bg.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });

        WifiWorker { cache, tx, ui_dirty }
    });
}

pub fn take_ui_dirty() -> bool {
    WORKER
        .get()
        .map(|w| w.ui_dirty.swap(false, Ordering::Relaxed))
        .unwrap_or(false)
}

pub fn cached_networks() -> Vec<WifiNetwork> {
    start_background_worker();
    WORKER
        .get()
        .and_then(|w| w.cache.lock().ok().map(|g| g.networks.clone()))
        .unwrap_or_default()
}

pub fn set_enabled(enabled: bool) -> Result<()> {
    start_background_worker();
    if let Some(w) = WORKER.get() {
        let _ = w.tx.send(WifiCmd::SetEnabled(enabled));
    }
    Ok(())
}

pub fn busy_label() -> Option<String> {
    start_background_worker();
    WORKER
        .get()
        .and_then(|w| w.cache.lock().ok().and_then(|g| g.busy_label.clone()))
}

fn wifi_log(msg: &str) {
    let line = format!("[meridian] wifi: {msg}\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open("/tmp/meridian.log") {
        let _ = f.write_all(line.as_bytes());
    }
    if let Ok(mut k) = OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = k.write_all(line.as_bytes());
    }
}

fn find_wlan_iface() -> Option<String> {
    if Path::new("/sys/class/net/wlan0").exists() {
        return Some("wlan0".to_string());
    }
    let entries = std::fs::read_dir("/sys/class/net").ok()?;
    let mut fallback = None;
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("wifi-aware") || name.starts_with("p2p") || name.starts_with("ap") {
            continue;
        }
        if name.starts_with("wlan") || name.starts_with("wlp") {
            return Some(name);
        }
        if e.path().join("wireless").exists() {
            fallback = Some(name);
        }
    }
    fallback
}

fn find_bin(name: &str) -> Option<PathBuf> {
    for dir in ["/system/bin", "/sbin", "/bin", "/tmp"] {
        let p = Path::new(dir).join(name);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn has_bin(name: &str) -> bool {
    find_bin(name).is_some()
}

fn is_mounted(mp: &str) -> bool {
    std::fs::read_to_string("/proc/mounts")
        .unwrap_or_default()
        .lines()
        .any(|l| l.split_whitespace().nth(1) == Some(mp))
}

fn mount_ro_any(dev: &str, mp: &str, fs_list: &[&str]) -> bool {
    if is_mounted(mp) {
        return true;
    }
    if !Path::new(dev).exists() {
        return false;
    }
    let _ = std::fs::create_dir_all(mp);
    for &fs in fs_list {
        if let Ok(st) = Command::new("mount")
            .args(["-t", fs, "-o", "ro", dev, mp])
            .status()
        {
            if st.success() {
                wifi_log(&format!("mounted {dev} ({fs}, ro) -> {mp}"));
                return true;
            }
        }
    }
    false
}

fn map_and_mount_logical(base_name: &str, mp: &str) -> bool {
    if is_mounted(mp) {
        return true;
    }
    let slot = Command::new("getprop")
        .arg("ro.boot.slot_suffix")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let mut names = vec![base_name.to_string()];
    if !slot.is_empty() {
        names.insert(0, format!("{base_name}{slot}"));
    }
    for name in &names {
        let mapper = format!("/dev/block/mapper/{name}");
        if !Path::new(&mapper).exists() {
            if let Err(e) = crate::lp_dm::map_logical_partition(name) {
                if Path::new("/system/bin/lptools").exists() {
                    let out = Command::new("/system/bin/lptools")
                        .args(["map", name])
                        .output();
                    if let Ok(o) = out {
                        wifi_log(&format!(
                            "lptools map {name}: ok={} stderr={}",
                            o.status.success(),
                            String::from_utf8_lossy(&o.stderr).trim()
                        ));
                    }
                } else {
                    wifi_log(&format!("lp_dm map {name} skipped: {e}"));
                }
            }
        }
        if Path::new(&mapper).exists() {
            if mount_ro_any(&mapper, mp, &["erofs", "ext4", "f2fs"]) {
                return true;
            }
        }
    }
    false
}

fn collect_ko_files(dir: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    if depth == 0 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_ko_files(&p, depth - 1, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("ko") {
            out.push(p);
        }
    }
}

fn parse_modules_dep(mod_dir: &Path) -> std::collections::HashMap<String, Vec<String>> {
    let mut map = std::collections::HashMap::new();
    let dep_path = mod_dir.join("modules.dep");
    let Ok(txt) = std::fs::read_to_string(&dep_path) else {
        return map;
    };
    for line in txt.lines() {
        let Some((lhs, rhs)) = line.split_once(':') else {
            continue;
        };
        let target = Path::new(lhs.trim())
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        if target.is_empty() {
            continue;
        }
        let deps: Vec<String> = rhs
            .split_whitespace()
            .filter_map(|p| Path::new(p).file_name().and_then(|s| s.to_str()))
            .map(|s| s.to_lowercase())
            .collect();
        map.insert(target, deps);
    }
    map
}

fn insmod_one_recursive(
    fname: &str,
    ko_map: &std::collections::HashMap<String, PathBuf>,
    dep_map: &std::collections::HashMap<String, Vec<String>>,
    visited: &mut std::collections::HashSet<String>,
    loaded: &mut Vec<String>,
    depth: u8,
) {
    if depth == 0 || !visited.insert(fname.to_string()) {
        return;
    }
    if let Some(deps) = dep_map.get(fname) {
        for dep in deps {
            insmod_one_recursive(dep, ko_map, dep_map, visited, loaded, depth - 1);
        }
    }
    let Some(ko_path) = ko_map.get(fname) else {
        return;
    };
    let out = Command::new("insmod").arg(ko_path).output();
    match out {
        Ok(o) if o.status.success() => {
            wifi_log(&format!("insmod OK: {fname}"));
            loaded.push(fname.to_string());
        }
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
            if err.contains("File exists") {
                loaded.push(fname.to_string());
            } else {
                wifi_log(&format!("insmod {fname} failed: {err}"));
            }
        }
        Err(e) => wifi_log(&format!("insmod {fname} err: {e}")),
    }
}

fn insmod_if_match(all_kos: &[PathBuf], patterns: &[&str]) -> Vec<String> {
    let mut ko_map: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();
    // Prefer /vendor_dlkm over /vendor over /lib (insert in reverse or skip if already present)
    for ko in all_kos {
        if let Some(fname) = ko.file_name().and_then(|n| n.to_str()) {
            ko_map.entry(fname.to_lowercase()).or_insert_with(|| ko.clone());
        }
    }
    let mut dep_map = parse_modules_dep(Path::new("/vendor_dlkm/lib/modules"));
    if dep_map.is_empty() {
        dep_map = parse_modules_dep(Path::new("/vendor/lib/modules"));
    }
    let mut visited = std::collections::HashSet::new();
    let mut loaded = Vec::new();

    for pat in patterns {
        let mut targets: Vec<String> = ko_map
            .keys()
            .filter(|fname| {
                if let Some(prefix) = pat.strip_suffix('*') {
                    fname.starts_with(prefix)
                } else {
                    fname.as_str() == *pat
                }
            })
            .cloned()
            .collect();
        targets.sort();
        for fname in targets {
            insmod_one_recursive(&fname, &ko_map, &dep_map, &mut visited, &mut loaded, 8);
        }
    }
    loaded
}

/// Self-heal USB ConfigFS + FunctionFS ADB on GKI 6.6+ devices (e.g. S25 Ultra / SM8750)
/// where `usb_f_fs.ko` / `libcomposite.ko` live in `/vendor_dlkm` and `init` failed to mount functionfs.
fn ensure_adb_usb_gadget(all_kos: &[PathBuf]) {
    if Path::new("/dev/usb-ffs/adb/ep0").exists() {
        return;
    }
    wifi_log("ADB FunctionFS /dev/usb-ffs/adb/ep0 missing; self-healing USB ConfigFS gadget from vendor_dlkm...");
    let _ = insmod_if_match(all_kos, &["configfs.ko", "libcomposite.ko", "usb_f_fs.ko", "usb_f_mtp.ko"]);

    let _ = std::fs::create_dir_all("/config");
    if !is_mounted("/config") {
        let _ = Command::new("mount").args(["-t", "configfs", "none", "/config"]).status();
    }
    let _ = std::fs::create_dir_all("/dev/usb-ffs/adb");
    if !is_mounted("/dev/usb-ffs/adb") {
        let st = Command::new("mount")
            .args(["-t", "functionfs", "-o", "uid=2000,gid=2000", "adb", "/dev/usb-ffs/adb"])
            .status();
        wifi_log(&format!("mount functionfs adb: ok={}", st.map(|s| s.success()).unwrap_or(false)));
    }

    let g1 = Path::new("/config/usb_gadget/g1");
    let _ = std::fs::create_dir_all(g1.join("strings/0x409"));
    let _ = std::fs::create_dir_all(g1.join("configs/b.1/strings/0x409"));
    let _ = std::fs::create_dir_all(g1.join("functions/ffs.adb"));
    let _ = std::fs::write(g1.join("idVendor"), "0x04e8");
    let _ = std::fs::write(g1.join("idProduct"), "0x6860");
    let _ = std::fs::write(g1.join("strings/0x409/manufacturer"), "Samsung");
    let _ = std::fs::write(g1.join("strings/0x409/product"), "Meridian Recovery");
    let _ = std::fs::write(g1.join("configs/b.1/MaxPower"), "500");
    let link = g1.join("configs/b.1/f1");
    if !link.exists() {
        let _ = std::os::unix::fs::symlink(g1.join("functions/ffs.adb"), &link);
    }

    let _ = Command::new("setprop").args(["sys.usb.configfs", "1"]).status();
    let _ = Command::new("setprop").args(["ctl.restart", "adbd"]).status();
    std::thread::sleep(Duration::from_millis(600));

    // Bind UDC (e.g. a600000.dwc3) so host PC enumerates ADB immediately
    if let Ok(entries) = std::fs::read_dir("/sys/class/udc") {
        if let Some(udc) = entries.flatten().next() {
            let udc_name = udc.file_name().to_string_lossy().to_string();
            let _ = std::fs::write(g1.join("UDC"), "");
            std::thread::sleep(Duration::from_millis(80));
            let ok = std::fs::write(g1.join("UDC"), &udc_name).is_ok();
            wifi_log(&format!("bound ConfigFS ADB gadget to UDC={udc_name} (ok={ok})"));
        }
    }
}

#[cfg(target_os = "linux")]
fn iface_up(iface: &str) -> Result<()> {
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if fd < 0 {
            bail!("socket(AF_INET) failed");
        }
        let mut ifr: libc::ifreq = std::mem::zeroed();
        let bytes = iface.as_bytes();
        let len = bytes.len().min(libc::IFNAMSIZ - 1);
        for i in 0..len {
            ifr.ifr_name[i] = bytes[i] as libc::c_char;
        }
        if libc::ioctl(fd, libc::SIOCGIFFLAGS as _, &mut ifr) < 0 {
            libc::close(fd);
            bail!("SIOCGIFFLAGS({iface}) failed");
        }
        ifr.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
        let rc = libc::ioctl(fd, libc::SIOCSIFFLAGS as _, &mut ifr);
        libc::close(fd);
        if rc < 0 {
            bail!("SIOCSIFFLAGS({iface}, IFF_UP) failed");
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn iface_up(_iface: &str) -> Result<()> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn iface_down(iface: &str) -> Result<()> {
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if fd < 0 {
            bail!("socket(AF_INET) failed");
        }
        let mut ifr: libc::ifreq = std::mem::zeroed();
        let bytes = iface.as_bytes();
        let len = bytes.len().min(libc::IFNAMSIZ - 1);
        for i in 0..len {
            ifr.ifr_name[i] = bytes[i] as libc::c_char;
        }
        if libc::ioctl(fd, libc::SIOCGIFFLAGS as _, &mut ifr) < 0 {
            libc::close(fd);
            bail!("SIOCGIFFLAGS({iface}) failed");
        }
        ifr.ifr_ifru.ifru_flags &= !(libc::IFF_UP as libc::c_short);
        let _ = libc::ioctl(fd, libc::SIOCSIFFLAGS as _, &mut ifr);
        libc::close(fd);
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn iface_down(_iface: &str) -> Result<()> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn iface_ipv4(iface: &str) -> Option<String> {
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if fd < 0 {
            return None;
        }
        let mut ifr: libc::ifreq = std::mem::zeroed();
        let bytes = iface.as_bytes();
        let len = bytes.len().min(libc::IFNAMSIZ - 1);
        for i in 0..len {
            ifr.ifr_name[i] = bytes[i] as libc::c_char;
        }
        let rc = libc::ioctl(fd, libc::SIOCGIFADDR as _, &mut ifr);
        libc::close(fd);
        if rc < 0 {
            return None;
        }
        let sa: libc::sockaddr_in = *(&ifr.ifr_ifru.ifru_addr as *const libc::sockaddr as *const libc::sockaddr_in);
        let ip = Ipv4Addr::from(u32::from_be(sa.sin_addr.s_addr));
        if ip.is_unspecified() {
            None
        } else {
            Some(ip.to_string())
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn iface_ipv4(_iface: &str) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
fn configure_ipv4(iface: &str, ip: Ipv4Addr, mask: Ipv4Addr, gw: Option<Ipv4Addr>, dns: Option<Ipv4Addr>) -> Result<()> {
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if fd < 0 {
            bail!("socket(AF_INET) failed");
        }
        let make_sa = |addr: Ipv4Addr| -> libc::sockaddr {
            let mut sin: libc::sockaddr_in = std::mem::zeroed();
            sin.sin_family = libc::AF_INET as libc::sa_family_t;
            sin.sin_addr.s_addr = u32::from(addr).to_be();
            *(&sin as *const libc::sockaddr_in as *const libc::sockaddr)
        };
        let mut ifr: libc::ifreq = std::mem::zeroed();
        let bytes = iface.as_bytes();
        let len = bytes.len().min(libc::IFNAMSIZ - 1);
        for i in 0..len {
            ifr.ifr_name[i] = bytes[i] as libc::c_char;
        }
        ifr.ifr_ifru.ifru_addr = make_sa(ip);
        if libc::ioctl(fd, libc::SIOCSIFADDR as _, &mut ifr) < 0 {
            libc::close(fd);
            bail!("SIOCSIFADDR failed");
        }
        ifr.ifr_ifru.ifru_netmask = make_sa(mask);
        let _ = libc::ioctl(fd, libc::SIOCSIFNETMASK as _, &mut ifr);

        if let Some(gateway) = gw {
            let mut rt: libc::rtentry = std::mem::zeroed();
            rt.rt_dst = make_sa(Ipv4Addr::UNSPECIFIED);
            rt.rt_genmask = make_sa(Ipv4Addr::UNSPECIFIED);
            rt.rt_gateway = make_sa(gateway);
            rt.rt_flags = (libc::RTF_UP | libc::RTF_GATEWAY) as libc::c_ushort;
            let mut dev_buf = [0u8; 32];
            let dlen = bytes.len().min(31);
            dev_buf[..dlen].copy_from_slice(&bytes[..dlen]);
            rt.rt_dev = dev_buf.as_mut_ptr() as *mut libc::c_char;
            let _ = libc::ioctl(fd, libc::SIOCADDRT as _, &mut rt);
        }
        libc::close(fd);
    }
    if let Some(d) = dns {
        let _ = std::fs::write("/etc/resolv.conf", format!("nameserver {d}\nnameserver 8.8.8.8\n"));
        let _ = std::fs::write("/tmp/resolv.conf", format!("nameserver {d}\nnameserver 8.8.8.8\n"));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn configure_ipv4(_iface: &str, _ip: Ipv4Addr, _mask: Ipv4Addr, _gw: Option<Ipv4Addr>, _dns: Option<Ipv4Addr>) -> Result<()> {
    Ok(())
}

fn read_mac_bytes(iface: &str) -> [u8; 6] {
    let mut mac = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    if let Ok(s) = std::fs::read_to_string(format!("/sys/class/net/{iface}/address")) {
        let parts: Vec<u8> = s
            .trim()
            .split(':')
            .filter_map(|h| u8::from_str_radix(h, 16).ok())
            .collect();
        if parts.len() == 6 {
            mac.copy_from_slice(&parts);
        }
    }
    mac
}

fn parse_dhcp_options(pkt: &[u8]) -> (u8, Option<Ipv4Addr>, Option<Ipv4Addr>, Option<Ipv4Addr>, Option<Ipv4Addr>) {
    let mut msg_type = 0u8;
    let mut server_id = None;
    let mut mask = None;
    let mut router = None;
    let mut dns = None;
    if pkt.len() < 240 || &pkt[236..240] != &[99, 130, 83, 99] {
        return (0, None, None, None, None);
    }
    let mut i = 240;
    while i < pkt.len() {
        let opt = pkt[i];
        if opt == 255 {
            break;
        }
        if opt == 0 {
            i += 1;
            continue;
        }
        if i + 1 >= pkt.len() {
            break;
        }
        let len = pkt[i + 1] as usize;
        if i + 2 + len > pkt.len() {
            break;
        }
        let val = &pkt[i + 2..i + 2 + len];
        match opt {
            53 if len >= 1 => msg_type = val[0],
            54 if len >= 4 => server_id = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3])),
            1 if len >= 4 => mask = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3])),
            3 if len >= 4 => router = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3])),
            6 if len >= 4 => dns = Some(Ipv4Addr::new(val[0], val[1], val[2], val[3])),
            _ => {}
        }
        i += 2 + len;
    }
    (msg_type, server_id, mask, router, dns)
}

/// Pure-Rust minimal DHCPv4 client (DISCOVER -> OFFER -> REQUEST -> ACK).
fn dhcpv4_acquire(iface: &str) -> Result<Ipv4Addr> {
    let mac = read_mac_bytes(iface);
    let sock = UdpSocket::bind("0.0.0.0:68")?;
    sock.set_broadcast(true)?;
    sock.set_read_timeout(Some(Duration::from_millis(1800)))?;

    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::unix::io::AsRawFd;
        let mut dev = [0u8; 32];
        let b = iface.as_bytes();
        let n = b.len().min(31);
        dev[..n].copy_from_slice(&b[..n]);
        let _ = libc::setsockopt(
            sock.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            dev.as_ptr() as *const libc::c_void,
            (n + 1) as libc::socklen_t,
        );
    }

    let xid = (SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u32)
        ^ 0x4d45_5244;

    let build_pkt = |msg_type: u8, req_ip: Option<Ipv4Addr>, srv_ip: Option<Ipv4Addr>| -> Vec<u8> {
        let mut p = vec![0u8; 300];
        p[0] = 1; // BOOTREQUEST
        p[1] = 1; // Ethernet
        p[2] = 6; // HLEN
        p[4..8].copy_from_slice(&xid.to_be_bytes());
        p[10] = 0x80; // Broadcast flag
        p[28..34].copy_from_slice(&mac);
        p[236..240].copy_from_slice(&[99, 130, 83, 99]); // Magic cookie
        let mut o = 240;
        p[o..o + 3].copy_from_slice(&[53, 1, msg_type]);
        o += 3;
        if let Some(ip) = req_ip {
            p[o..o + 2].copy_from_slice(&[50, 4]);
            p[o + 2..o + 6].copy_from_slice(&ip.octets());
            o += 6;
        }
        if let Some(srv) = srv_ip {
            p[o..o + 2].copy_from_slice(&[54, 4]);
            p[o + 2..o + 6].copy_from_slice(&srv.octets());
            o += 6;
        }
        p[o..o + 5].copy_from_slice(&[55, 3, 1, 3, 6]); // Param request: mask, router, dns
        o += 5;
        p[o] = 255;
        p
    };

    let mut offered_ip = None;
    let mut server_ip = None;
    let mut buf = [0u8; 1500];

    for _attempt in 0..3 {
        let disc = build_pkt(1, None, None);
        let _ = sock.send_to(&disc, "255.255.255.255:67");
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(2) {
            if let Ok((n, _)) = sock.recv_from(&mut buf) {
                if n >= 244 && buf[0] == 2 && buf[4..8] == xid.to_be_bytes() {
                    let (mt, sid, _, _, _) = parse_dhcp_options(&buf[..n]);
                    if mt == 2 {
                        offered_ip = Some(Ipv4Addr::new(buf[16], buf[17], buf[18], buf[19]));
                        server_ip = sid;
                        break;
                    }
                }
            }
        }
        if offered_ip.is_some() {
            break;
        }
    }

    let Some(yiaddr) = offered_ip else {
        bail!("DHCP 未收到 Offer");
    };

    for _attempt in 0..3 {
        let req = build_pkt(3, Some(yiaddr), server_ip);
        let _ = sock.send_to(&req, "255.255.255.255:67");
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(2) {
            if let Ok((n, _)) = sock.recv_from(&mut buf) {
                if n >= 244 && buf[0] == 2 && buf[4..8] == xid.to_be_bytes() {
                    let (mt, _, mask, router, dns) = parse_dhcp_options(&buf[..n]);
                    if mt == 5 {
                        let ip = Ipv4Addr::new(buf[16], buf[17], buf[18], buf[19]);
                        let m = mask.unwrap_or(Ipv4Addr::new(255, 255, 255, 0));
                        configure_ipv4(iface, ip, m, router, dns)?;
                        wifi_log(&format!("DHCP ACK: ip={ip} mask={m} gw={router:?} dns={dns:?}"));
                        return Ok(ip);
                    }
                }
            }
        }
    }
    bail!("DHCP 未收到 ACK")
}

/// Universally bootstrap Wi-Fi by read-only mounting the device's own `vendor_dlkm` / `vendor` /
/// firmware partitions and loading its matching Wi-Fi kernel modules.
pub fn bootstrap_wifi_driver() -> String {
    if let Some(iface) = find_wlan_iface() {
        return format!("{iface} 已就绪");
    }
    wifi_log("bootstrapping universal dynamic Wi-Fi driver...");

    // 1. Map & mount read-only system_dlkm, vendor_dlkm, vendor, firmware_mnt, persist
    let sys_dlkm_ok = map_and_mount_logical("system_dlkm", "/system_dlkm");
    let dlkm_ok = map_and_mount_logical("vendor_dlkm", "/vendor_dlkm");
    let vendor_ok = map_and_mount_logical("vendor", "/vendor");

    let slot = Command::new("getprop")
        .arg("ro.boot.slot_suffix")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    let mut fw_ok = is_mounted("/vendor/firmware_mnt");
    if !fw_ok {
        let mut fw_devs: Vec<String> = Vec::new();
        if !slot.is_empty() {
            fw_devs.push(format!("/dev/block/by-name/modem{slot}"));
        }
        fw_devs.extend([
            "/dev/block/by-name/apnhlos".to_string(),
            "/dev/block/by-name/modem".to_string(),
            "/dev/block/by-name/modem_a".to_string(),
            "/dev/block/by-name/modem_b".to_string(),
        ]);
        for dev in &fw_devs {
            if mount_ro_any(dev, "/vendor/firmware_mnt", &["vfat", "ext4", "erofs"]) {
                fw_ok = true;
                break;
            }
        }
    }
    let _ = std::fs::create_dir_all("/mnt/vendor/persist");
    let _ = std::fs::create_dir_all("/data/vendor/wlan_logs");
    let _ = mount_ro_any(
        "/dev/block/by-name/persist",
        "/mnt/vendor/persist",
        &["ext4", "f2fs"],
    );

    // 2. Build unified firmware search directory (/tmp/meridian_fw) symlinking entries from
    // /vendor/firmware_mnt/image, /vendor/firmware, and /odm/firmware.
    // Critical on Snapdragon SM8850 (WCN785x peach): cnss2 loads peach/amss20.bin from
    // /vendor/firmware_mnt/image/peach while qca_cld3_peach_v2 loads wlan/qca_cld/peach_v2/WCNSS_qcom_cfg.ini
    // from /vendor/firmware/wlan — firmware_class.path only takes ONE directory!
    let peach_fw_in_mnt = Path::new("/vendor/firmware_mnt/image/peach/amss20.bin").is_file()
        || Path::new("/vendor/firmware_mnt/image/kiwi/amss20.bin").is_file();
    let vendor_fw_present = Path::new("/vendor/firmware/kiwi").is_dir()
        || Path::new("/vendor/firmware/wlan").is_dir()
        || Path::new("/vendor/firmware/qca6490").is_dir();
    if peach_fw_in_mnt || vendor_fw_present {
        let unified = Path::new("/tmp/meridian_fw");
        let _ = std::fs::create_dir_all(unified);
        for src_dir in ["/vendor/firmware_mnt/image", "/vendor/firmware", "/odm/firmware"] {
            if let Ok(rd) = std::fs::read_dir(src_dir) {
                for entry in rd.flatten() {
                    let dst = unified.join(entry.file_name());
                    if !dst.exists() {
                        let _ = std::os::unix::fs::symlink(entry.path(), &dst);
                    }
                }
            }
        }
        if std::fs::write("/sys/module/firmware_class/parameters/path", "/tmp/meridian_fw").is_ok() {
            wifi_log("set firmware_class.path = /tmp/meridian_fw (unified firmware_mnt + vendor + odm)");
        }
    }

    // 3. Collect .ko modules from mounted system_dlkm / vendor_dlkm / vendor / ramdisk
    let mut kos = Vec::new();
    for (root, depth) in [
        ("/system_dlkm/lib/modules", 6),
        ("/vendor_dlkm/lib/modules", 4),
        ("/vendor/lib/modules", 4),
        ("/lib/modules", 4),
    ] {
        collect_ko_files(Path::new(root), depth, &mut kos);
    }
    wifi_log(&format!(
        "partitions: system_dlkm={sys_dlkm_ok}, vendor_dlkm={dlkm_ok}, vendor={vendor_ok}, firmware_mnt={fw_ok}, total_ko={}",
        kos.len()
    ));

    // 3.2. Detect Qualcomm PCIe MHI WCN785x (peach) / kiwi / wcn7750 platform
    let is_cnss_peach = Path::new("/sys/devices/platform/soc/b0000000.qcom,cnss-peach").exists()
        || std::fs::read_dir("/sys/devices/platform/soc")
            .ok()
            .map(|rd| {
                rd.flatten()
                    .any(|e| e.file_name().to_string_lossy().contains("cnss-peach"))
            })
            .unwrap_or(false);
    let is_cnss_kiwi = std::fs::read_dir("/sys/devices/platform/soc")
        .ok()
        .map(|rd| {
            rd.flatten()
                .any(|e| e.file_name().to_string_lossy().contains("cnss-kiwi"))
        })
        .unwrap_or(false);

    if is_cnss_peach && !peach_fw_in_mnt {
        let reason = "WCN785x 固件未挂载（已安全拦截以防内核重启）";
        wifi_log(&format!("GUARD: skipped cnss2/peach insmod: {reason}"));
        return reason.to_string();
    }

    // 3.3. Start Qualcomm cnss-daemon BEFORE loading cnss2.ko so QMI WLFW handshake succeeds!
    // Put /system/lib64 BEFORE /vendor/lib64 so stock recovery libutils.so is resolved cleanly
    // without requiring full system_a VNDK libraries.
    if (is_cnss_peach || is_cnss_kiwi) && Path::new("/vendor/bin/cnss-daemon").is_file() {
        let already_running = Command::new("pidof")
            .arg("cnss-daemon")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !already_running {
            match Command::new("/vendor/bin/cnss-daemon")
                .args(["-n", "-l"])
                .env("LD_LIBRARY_PATH", "/system/lib64:/vendor/lib64")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(_) => {
                    wifi_log("started /vendor/bin/cnss-daemon with LD_LIBRARY_PATH=/system/lib64:/vendor/lib64");
                    std::thread::sleep(Duration::from_millis(600));
                }
                Err(e) => {
                    wifi_log(&format!("failed to start cnss-daemon: {e}"));
                    if is_cnss_peach {
                        return "无法启动 cnss-daemon（已安全拦截防重启）".to_string();
                    }
                }
            }
        }
    }

    // 3.5. Self-heal USB ConfigFS/FunctionFS ADB on GKI 6.6+ devices (S25 Ultra / SM8750)
    ensure_adb_usb_gadget(&kos);

    // 4. Load core Wi-Fi & CNSS platform dependency stack first
    let base_order = [
        "rfkill.ko",
        "cfg80211.ko",
        "smem-mailbox*",
        "smem_mailbox*",
        "qcom_smem*",
        "qcom_ramdump.ko",
        "qcom_va_minidump.ko",
        "rmnet_mem.ko",
        "gsim.ko",
        "ipam.ko",
        "cnss_utils.ko",
        "cnss_prealloc.ko",
        "cnss_nl.ko",
        "wlan_firmware_service.ko",
        "cnss_plat_ipc_qmi_svc.ko",
        "cnss2.ko",
    ];
    let mut loaded = insmod_if_match(&kos, &base_order);

    // 4.5. Enable graceful WLAN SSR recovery (recovery=3 prevents kernel panic!) & signal fs_ready=1
    if Path::new("/sys/kernel/cnss/recovery").exists() {
        if std::fs::write("/sys/kernel/cnss/recovery", "3").is_ok() {
            wifi_log("enabled graceful /sys/kernel/cnss/recovery = 3");
        }
    }
    if vendor_fw_present || fw_ok {
        let mut signaled = false;
        if Path::new("/sys/kernel/cnss/fs_ready").exists() {
            if std::fs::write("/sys/kernel/cnss/fs_ready", "1").is_ok() {
                wifi_log("triggered /sys/kernel/cnss/fs_ready = 1");
                signaled = true;
            }
        }
        if let Ok(entries) = std::fs::read_dir("/sys/devices/platform/soc") {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.contains("cnss") {
                    let fs_ready = e.path().join("fs_ready");
                    if fs_ready.exists() && std::fs::write(&fs_ready, "1").is_ok() {
                        wifi_log(&format!("triggered {}", fs_ready.display()));
                        signaled = true;
                    }
                }
            }
        }
        if signaled {
            // Wait for WCN785x QMI WLFW firmware + REGDB + BDF download to finish (~0.8-1.5s)
            std::thread::sleep(Duration::from_millis(1600));
        }
    }

    // 5. Load chip-matched WLAN driver (NEVER load kiwi_v2 + peach_v2 + wcn7750 together!)
    let wlan_order: Vec<&str> = if is_cnss_peach {
        vec!["qca_cld3_peach*"]
    } else if is_cnss_kiwi {
        vec!["qca_cld3_kiwi*"]
    } else {
        vec![
            "qca_cld3_*",
            "wlan.ko",
            "bcmdhd*",
            "dhd.ko",
            "wmt_drv.ko",
            "wlan_drv_*",
        ]
    };
    loaded.extend(insmod_if_match(&kos, &wlan_order));

    // Trigger /dev/wlan ON if interface hasn't registered yet
    if find_wlan_iface().is_none() && (vendor_fw_present || fw_ok) && Path::new("/dev/wlan").exists() {
        if std::fs::write("/dev/wlan", "ON").is_ok() {
            wifi_log("triggered /dev/wlan ON");
        }
    }

    // 6. Wait up to 20s for kernel to complete cold-boot calibration (~8.5s on WCN785x) & register wlan0
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(20) {
        if let Some(iface) = find_wlan_iface() {
            let _ = iface_up(&iface);
            wifi_log(&format!("SUCCESS: {iface} came online after {:?}", t0.elapsed()));
            return format!("{iface} 已自动加载");
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    let summary = format!(
        "已挂载 dlkm={dlkm_ok}/vendor={vendor_ok}/fw={fw_ok}，加载 {} 个模块，未见 wlan0",
        loaded.len()
    );
    wifi_log(&summary);
    summary
}

fn ensure_wpa_supplicant(iface: &str) -> Result<()> {
    let sock = Path::new(WPA_CTRL_DIR).join(iface);
    if sock.exists() {
        return Ok(());
    }
    let Some(wpa_supplicant) = find_bin("wpa_supplicant") else {
        bail!("缺少静态 wpa_supplicant");
    };
    let _ = std::fs::create_dir_all(WPA_CTRL_DIR);
    if !Path::new(WPA_CONF_PATH).exists() {
        std::fs::write(
            WPA_CONF_PATH,
            format!("ctrl_interface={WPA_CTRL_DIR}\nupdate_config=1\n"),
        )?;
    }
    let _ = iface_up(iface);
    let st = Command::new(&wpa_supplicant)
        .args(["-B", "-Dnl80211", "-i", iface, "-c", WPA_CONF_PATH])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !st.success() {
        bail!("wpa_supplicant 启动失败 ({st})");
    }
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        if sock.exists() {
            wifi_log("wpa_supplicant ctrl socket ready");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    Ok(())
}

fn unescape_wpa_ssid(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() && bytes[i + 1] == b'x' {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 2..i + 4]) {
                if let Ok(v) = u8::from_str_radix(hex_str, 16) {
                    out.push(v);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub fn wifi_status() -> WifiStatus {
    start_background_worker();
    WORKER
        .get()
        .and_then(|w| w.cache.lock().ok().map(|g| g.status.clone()))
        .unwrap_or_else(|| WifiStatus {
            available: false,
            connected: false,
            ssid: String::new(),
            ip: String::new(),
            detail: "Wi-Fi 初始化中...".into(),
        })
}

fn query_wifi_status_sync() -> WifiStatus {
    let Some(iface) = find_wlan_iface() else {
        return WifiStatus {
            available: false,
            connected: false,
            ssid: String::new(),
            ip: String::new(),
            detail: "点击扫描将自动挂载本机驱动并拉起 Wi-Fi".into(),
        };
    };

    let mut ssid = String::new();
    let mut ip = iface_ipv4(&iface).unwrap_or_default();
    let mut connected = false;

    if let Some(wpa_cli) = find_bin("wpa_cli") {
        if let Ok(out) = Command::new(wpa_cli)
            .args(["-p", WPA_CTRL_DIR, "-i", &iface, "status"])
            .output()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some(v) = line.strip_prefix("ssid=") {
                    ssid = unescape_wpa_ssid(v.trim());
                } else if let Some(v) = line.strip_prefix("ip_address=") {
                    if ip.is_empty() {
                        ip = v.trim().to_string();
                    }
                } else if line.trim() == "wpa_state=COMPLETED" {
                    connected = true;
                }
            }
        }
    }

    let detail = if connected && !ip.is_empty() {
        format!("{iface} · {ssid} · {ip}")
    } else if connected {
        format!("{iface} · 已关联 {ssid} (等待 IP)")
    } else if !has_bin("wpa_supplicant") {
        format!("{iface} 已拉起 · 缺少 wpa_supplicant")
    } else {
        format!("{iface} 已就绪 · 未连接")
    };

    WifiStatus {
        available: true,
        connected,
        ssid,
        ip,
        detail,
    }
}

pub fn scan_networks() -> Result<Vec<WifiNetwork>> {
    start_background_worker();
    if let Some(w) = WORKER.get() {
        let _ = w.tx.send(WifiCmd::Scan);
        if let Ok(g) = w.cache.lock() {
            return Ok(g.networks.clone());
        }
    }
    Ok(Vec::new())
}

fn scan_networks_sync() -> Result<Vec<WifiNetwork>> {
    if find_wlan_iface().is_none() {
        let boot_msg = bootstrap_wifi_driver();
        if find_wlan_iface().is_none() {
            bail!("{boot_msg}");
        }
    }
    let Some(iface) = find_wlan_iface() else {
        bail!("未检测到 wlan0 网卡");
    };
    let _ = iface_up(&iface);
    ensure_wpa_supplicant(&iface)?;

    let mut nets: Vec<WifiNetwork> = Vec::new();
    let Some(wpa_cli) = find_bin("wpa_cli") else {
        bail!("网卡 {iface} 已拉起，但缺少 wpa_cli");
    };
    let _ = Command::new(&wpa_cli)
        .args(["-p", WPA_CTRL_DIR, "-i", &iface, "scan"])
        .status();
    // Poll scan_results up to 3.6s so 2.4GHz+5GHz SSIDs populate reliably on first scan
    for attempt in 0..3 {
        std::thread::sleep(Duration::from_millis(1200));
        nets.clear();
        if let Ok(out) = Command::new(&wpa_cli)
            .args(["-p", WPA_CTRL_DIR, "-i", &iface, "scan_results"])
            .output()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines().skip(1) {
                let cols: Vec<&str> = line.split('\t').collect();
                if cols.len() >= 5 {
                    let rssi = cols[2].trim().parse::<i32>().unwrap_or(-70);
                    let flags = cols[3];
                    let ssid = unescape_wpa_ssid(cols[4].trim());
                    if !ssid.is_empty() && !nets.iter().any(|n| n.ssid == ssid) {
                        nets.push(WifiNetwork {
                            ssid,
                            rssi,
                            secured: flags.contains("WPA") || flags.contains("WEP") || flags.contains("SAE"),
                        });
                    }
                }
            }
        }
        if !nets.is_empty() || attempt == 2 {
            break;
        }
    }

    nets.sort_by(|a, b| b.rssi.cmp(&a.rssi));
    wifi_log(&format!("scan_networks found {} SSIDs", nets.len()));
    Ok(nets)
}

pub fn connect_network(ssid: &str, password: &str) -> Result<String> {
    start_background_worker();
    if let Some(w) = WORKER.get() {
        let _ = w.tx.send(WifiCmd::Connect {
            ssid: ssid.to_string(),
            password: password.to_string(),
        });
    }
    Ok(format!("正在连接 {ssid}..."))
}

fn connect_network_sync(ssid: &str, password: &str) -> Result<String> {
    let Some(iface) = find_wlan_iface() else {
        bail!("未检测到 wlan0 网卡");
    };
    let Some(wpa_cli) = find_bin("wpa_cli") else {
        bail!("缺少 wpa_cli");
    };
    let _ = iface_up(&iface);
    ensure_wpa_supplicant(&iface)?;

    let run_cli = |args: &[&str]| {
        Command::new(&wpa_cli)
            .args(["-p", WPA_CTRL_DIR, "-i", &iface])
            .args(args)
            .output()
    };

    let _ = run_cli(&["remove_network", "all"]);
    let add_out = run_cli(&["add_network"])?;
    let net_id = String::from_utf8_lossy(&add_out.stdout).trim().to_string();
    let net_id = if net_id.is_empty() { "0" } else { net_id.as_str() };

    let ssid_q = format!("\"{}\"", ssid.replace('\\', "\\\\").replace('"', "\\\""));
    let _ = run_cli(&["set_network", net_id, "ssid", &ssid_q]);
    if password.is_empty() {
        let _ = run_cli(&["set_network", net_id, "key_mgmt", "NONE"]);
    } else {
        let psk_q = format!("\"{}\"", password.replace('\\', "\\\\").replace('"', "\\\""));
        let _ = run_cli(&["set_network", net_id, "psk", &psk_q]);
    }
    let _ = run_cli(&["enable_network", net_id]);
    let _ = run_cli(&["select_network", net_id]);

    // Wait up to 12s for WPA association
    let t0 = Instant::now();
    let mut associated = false;
    while t0.elapsed() < Duration::from_secs(12) {
        if let Ok(out) = run_cli(&["status"]) {
            let txt = String::from_utf8_lossy(&out.stdout);
            if txt.contains("wpa_state=COMPLETED") {
                associated = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(400));
    }
    if !associated {
        bail!("认证超时，请检查密码是否正确");
    }

    match dhcpv4_acquire(&iface) {
        Ok(ip) => Ok(format!("已连接 {ssid} ({ip})")),
        Err(e) => Ok(format!("已关联 {ssid}，DHCP 失败: {e}")),
    }
}
