//! Clean-room Linux Wi-Fi manager for Meridian Recovery.
//! Probes for `wlan0` + `wpa_supplicant` / `iw` / `udhcpc` dynamically so devices with
//! Wi-Fi kernel modules in their recovery/vendor_boot ramdisk work out of the box, while
//! stripped stock recoveries report exact missing components clearly.

use anyhow::{bail, Result};
use meridian_core::{WifiNetwork, WifiStatus};
use std::path::Path;
use std::process::Command;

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

fn has_bin(name: &str) -> bool {
    for dir in ["/system/bin", "/sbin", "/vendor/bin", "/bin"] {
        if Path::new(dir).join(name).exists() {
            return true;
        }
    }
    false
}

pub fn wifi_status() -> WifiStatus {
    let Some(iface) = find_wlan_iface() else {
        return WifiStatus {
            available: false,
            connected: false,
            ssid: String::new(),
            ip: String::new(),
            detail: "当前底包未加载 wlan0 驱动（需注入设备 wlan.ko + wpa_supplicant）".into(),
        };
    };

    let mut ssid = String::new();
    let mut ip = String::new();
    let mut connected = false;

    if has_bin("wpa_cli") {
        if let Ok(out) = Command::new("wpa_cli").args(["-i", &iface, "status"]).output() {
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
        format!("检测到网卡 {iface}，但缺少 wpa_supplicant")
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
    let Some(iface) = find_wlan_iface() else {
        bail!("未检测到 wlan0 网卡（当前 Recovery 底包不含 Wi-Fi 驱动模块）");
    };
    let _ = Command::new("ifconfig").args([&iface, "up"]).status();

    let mut nets: Vec<WifiNetwork> = Vec::new();
    if has_bin("wpa_cli") {
        let _ = Command::new("wpa_cli").args(["-i", &iface, "scan"]).status();
        std::thread::sleep(std::time::Duration::from_millis(800));
        if let Ok(out) = Command::new("wpa_cli").args(["-i", &iface, "scan_results"]).output() {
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
    } else if has_bin("iw") {
        if let Ok(out) = Command::new("iw").args(["dev", &iface, "scan"]).output() {
            let mut cur_rssi = -70i32;
            let mut cur_sec = false;
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let t = line.trim();
                if let Some(v) = t.strip_prefix("signal:") {
                    cur_rssi = v.split_whitespace().next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(-70.0) as i32;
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
        bail!("网卡 {iface} 已就绪，但缺少 wpa_cli / iw 扫描工具");
    }

    nets.sort_by(|a, b| b.rssi.cmp(&a.rssi));
    Ok(nets)
}

pub fn connect_network(ssid: &str, password: &str) -> Result<String> {
    let Some(iface) = find_wlan_iface() else {
        bail!("未检测到 wlan0 网卡");
    };
    if !has_bin("wpa_supplicant") {
        bail!("当前 Recovery 缺少 wpa_supplicant");
    }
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
    let st = Command::new("wpa_supplicant")
        .args(["-B", "-i", &iface, "-c", conf_path])
        .status()?;
    if !st.success() {
        bail!("wpa_supplicant 启动失败 ({st})");
    }
    if has_bin("udhcpc") {
        let _ = Command::new("udhcpc").args(["-i", &iface, "-n", "-q", "-t", "5"]).status();
    }
    Ok(format!("已尝试连接 Wi-Fi: {ssid}"))
}
