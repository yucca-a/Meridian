//! Clean-room Universal Linux Wi-Fi manager for Meridian Recovery.
//! Dynamically maps & mounts the device's own read-only `vendor_dlkm` / `vendor` / firmware
//! partitions via `lptools`, loads the matching Wi-Fi kernel modules (`qca_cld3`, `cnss2`,
//! `bcmdhd`, `wlan_drv_gen4m`, etc.) with zero per-device ramdisk bloat, and drives `wlan0`.

use anyhow::{bail, Result};
use meridian_core::{WifiNetwork, WifiStatus};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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
    let entries = std::fs::read_dir("/sys/class/net").ok()?;
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("wlan") || name.starts_with("wlp") || e.path().join("wireless").exists() {
            return Some(name);
        }
    }
    None
}

fn find_bin(name: &str) -> Option<PathBuf> {
    for dir in ["/system/bin", "/sbin", "/vendor/bin", "/vendor/bin/hw", "/bin"] {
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
        if !Path::new(&mapper).exists() && Path::new("/system/bin/lptools").exists() {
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

fn insmod_if_match(all_kos: &[PathBuf], patterns: &[&str]) -> Vec<String> {
    let mut loaded = Vec::new();
    for pat in patterns {
        for ko in all_kos {
            let fname = ko
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_lowercase();
            let matched = if let Some(prefix) = pat.strip_suffix('*') {
                fname.starts_with(prefix)
            } else {
                fname == *pat
            };
            if matched {
                let out = Command::new("insmod").arg(ko).output();
                match out {
                    Ok(o) if o.status.success() => {
                        wifi_log(&format!("insmod OK: {fname}"));
                        loaded.push(fname);
                    }
                    Ok(o) => {
                        let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        if err.contains("File exists") {
                            loaded.push(fname);
                        } else {
                            wifi_log(&format!("insmod {fname} failed: {err}"));
                        }
                    }
                    Err(e) => wifi_log(&format!("insmod {fname} err: {e}")),
                }
            }
        }
    }
    loaded
}

/// Universally bootstrap Wi-Fi by read-only mounting the device's own `vendor_dlkm` / `vendor` /
/// firmware partitions and loading its matching Wi-Fi kernel modules.
pub fn bootstrap_wifi_driver() -> String {
    if let Some(iface) = find_wlan_iface() {
        return format!("{iface} 已就绪");
    }
    wifi_log("bootstrapping universal dynamic Wi-Fi driver...");

    // 1. Map & mount read-only vendor_dlkm, vendor, firmware_mnt, persist
    let dlkm_ok = map_and_mount_logical("vendor_dlkm", "/vendor_dlkm");
    let vendor_ok = map_and_mount_logical("vendor", "/vendor");

    // Mount modem/apnhlos firmware partition (Samsung Qualcomm uses apnhlos or modem)
    let mut fw_ok = is_mounted("/vendor/firmware_mnt");
    if !fw_ok {
        for dev in [
            "/dev/block/by-name/apnhlos",
            "/dev/block/by-name/modem",
            "/dev/block/by-name/modem_a",
            "/dev/block/by-name/modem_b",
        ] {
            if mount_ro_any(dev, "/vendor/firmware_mnt", &["vfat", "ext4", "erofs"]) {
                fw_ok = true;
                break;
            }
        }
    }
    let _ = mount_ro_any(
        "/dev/block/by-name/persist",
        "/mnt/vendor/persist",
        &["ext4", "f2fs"],
    );

    // 2. Collect .ko modules from mounted vendor_dlkm / vendor / ramdisk
    let mut kos = Vec::new();
    for root in [
        "/vendor_dlkm/lib/modules",
        "/vendor/lib/modules",
        "/lib/modules",
    ] {
        collect_ko_files(Path::new(root), 3, &mut kos);
    }
    wifi_log(&format!(
        "partitions: vendor_dlkm={dlkm_ok}, vendor={vendor_ok}, firmware_mnt={fw_ok}, total_ko={}",
        kos.len()
    ));

    // 3. Load Wi-Fi dependency stack in order (Qualcomm CNSS/WCN, Broadcom, MediaTek)
    let order = [
        "cnss_utils.ko",
        "cnss_prealloc.ko",
        "cnss_nl.ko",
        "wlan_firmware_service.ko",
        "cnss_plat_ipc_qmi_svc.ko",
        "cnss2.ko",
        "qca_cld3_*",
        "wlan.ko",
        "bcmdhd*",
        "dhd.ko",
        "wmt_drv.ko",
        "wlan_drv_*",
    ];
    let loaded = insmod_if_match(&kos, &order);

    // 4. Start cnss-daemon if available and wlan0 not yet up (needed by Qualcomm WCN7850/6855)
    if find_wlan_iface().is_none() && Path::new("/vendor/bin/cnss-daemon").exists() {
        let _ = Command::new("/vendor/bin/cnss-daemon")
            .args(["-n", "-l"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        wifi_log("spawned /vendor/bin/cnss-daemon");
    }

    // 5. Wait up to 2.5s for kernel to register wlan0
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_millis(2500) {
        if let Some(iface) = find_wlan_iface() {
            wifi_log(&format!("SUCCESS: {iface} came online after {:?}", t0.elapsed()));
            return format!("{iface} 已自动加载 ({})", loaded.join(", "));
        }
        std::thread::sleep(Duration::from_millis(150));
    }

    let summary = format!(
        "已挂载 dlkm={dlkm_ok}/vendor={vendor_ok}/fw={fw_ok}，加载 {} 个模块，未见 wlan0",
        loaded.len()
    );
    wifi_log(&summary);
    summary
}

pub fn wifi_status() -> WifiStatus {
    let Some(iface) = find_wlan_iface() else {
        return WifiStatus {
            available: false,
            connected: false,
            ssid: String::new(),
            ip: String::new(),
            detail: "点击下方扫描将自动挂载本机 vendor_dlkm 并加载 Wi-Fi 驱动".into(),
        };
    };

    let mut ssid = String::new();
    let mut ip = String::new();
    let mut connected = false;

    if let Some(wpa_cli) = find_bin("wpa_cli") {
        if let Ok(out) = Command::new(wpa_cli).args(["-i", &iface, "status"]).output() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some(v) = line.strip_prefix("ssid=") {
                    ssid = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("ip_address=") {
                    ip = v.trim().to_string();
                } else if line.trim() == "wpa_state=COMPLETED" {
                    connected = true;
                }
            }
        }
    }
    if ip.is_empty() && has_bin("ifconfig") {
        if let Ok(out) = Command::new("ifconfig").arg(&iface).output() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some(pos) = line.find("inet addr:") {
                    let rest = &line[pos + 10..];
                    if let Some(addr) = rest.split_whitespace().next() {
                        ip = addr.to_string();
                    }
                }
            }
        }
    }

    let detail = if connected {
        format!("{iface} · 已连接 {ssid} ({ip})")
    } else if !has_bin("wpa_supplicant") {
        format!("网卡 {iface} 已拉起，但缺少 wpa_supplicant")
    } else {
        format!("{iface} 就绪 · 未连接")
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
    if find_wlan_iface().is_none() {
        let boot_msg = bootstrap_wifi_driver();
        if find_wlan_iface().is_none() {
            bail!("{boot_msg}");
        }
    }
    let Some(iface) = find_wlan_iface() else {
        bail!("未检测到 wlan0 网卡");
    };
    let _ = Command::new("ifconfig").args([&iface, "up"]).status();

    let mut nets: Vec<WifiNetwork> = Vec::new();
    if let Some(wpa_cli) = find_bin("wpa_cli") {
        let _ = Command::new(&wpa_cli).args(["-i", &iface, "scan"]).status();
        std::thread::sleep(Duration::from_millis(800));
        if let Ok(out) = Command::new(&wpa_cli).args(["-i", &iface, "scan_results"]).output() {
            for line in String::from_utf8_lossy(&out.stdout).lines().skip(1) {
                let cols: Vec<&str> = line.split('\t').collect();
                if cols.len() >= 5 {
                    let rssi = cols[2].trim().parse::<i32>().unwrap_or(-70);
                    let flags = cols[3];
                    let ssid = cols[4].trim();
                    if !ssid.is_empty() && !nets.iter().any(|n| n.ssid == ssid) {
                        nets.push(WifiNetwork {
                            ssid: ssid.to_string(),
                            rssi,
                            secured: flags.contains("WPA") || flags.contains("WEP") || flags.contains("SAE"),
                        });
                    }
                }
            }
        }
    } else if let Some(iw) = find_bin("iw") {
        if let Ok(out) = Command::new(iw).args(["dev", &iface, "scan"]).output() {
            let mut cur_rssi = -70i32;
            let mut cur_sec = false;
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let t = line.trim();
                if let Some(v) = t.strip_prefix("signal:") {
                    cur_rssi = v
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse::<f32>().ok())
                        .unwrap_or(-70.0) as i32;
                } else if t.contains("RSN:") || t.contains("WPA:") {
                    cur_sec = true;
                } else if let Some(v) = t.strip_prefix("SSID:") {
                    let ssid = v.trim();
                    if !ssid.is_empty() && !nets.iter().any(|n| n.ssid == ssid) {
                        nets.push(WifiNetwork {
                            ssid: ssid.to_string(),
                            rssi: cur_rssi,
                            secured: cur_sec,
                        });
                    }
                    cur_sec = false;
                }
            }
        }
    } else {
        bail!("网卡 {iface} 已拉起！但缺少 wpa_cli / iw 扫描工具");
    }

    nets.sort_by(|a, b| b.rssi.cmp(&a.rssi));
    Ok(nets)
}

pub fn connect_network(ssid: &str, password: &str) -> Result<String> {
    let Some(iface) = find_wlan_iface() else {
        bail!("未检测到 wlan0 网卡");
    };
    let Some(wpa_supplicant) = find_bin("wpa_supplicant") else {
        bail!("当前 Recovery 缺少 wpa_supplicant");
    };
    let _ = Command::new("ifconfig").args([&iface, "up"]).status();
    let conf = if password.is_empty() {
        format!(
            "ctrl_interface=/tmp/wpa_ctrl\nupdate_config=1\nnetwork={{\n  ssid=\"{ssid}\"\n  key_mgmt=NONE\n}}\n"
        )
    } else {
        format!(
            "ctrl_interface=/tmp/wpa_ctrl\nupdate_config=1\nnetwork={{\n  ssid=\"{ssid}\"\n  psk=\"{password}\"\n}}\n"
        )
    };
    let conf_path = "/tmp/meridian_wpa.conf";
    std::fs::write(conf_path, conf)?;
    let _ = Command::new("killall").arg("wpa_supplicant").status();
    let st = Command::new(wpa_supplicant)
        .args(["-B", "-i", &iface, "-c", conf_path])
        .status()?;
    if !st.success() {
        bail!("wpa_supplicant 启动失败 ({st})");
    }
    if let Some(udhcpc) = find_bin("udhcpc") {
        let _ = Command::new(udhcpc)
            .args(["-i", &iface, "-n", "-q", "-t", "5"])
            .status();
    }
    Ok(format!("已尝试连接 Wi-Fi: {ssid}"))
}
