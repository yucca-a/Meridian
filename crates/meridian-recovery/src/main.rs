mod display;
mod input;

use anyhow::Result;
use display::Display;
use input::{HardwareKey, InputAction, TouchInput};
use meridian_core::{DeviceInfo, FileEntry, PartitionEntry, PlatformBackend, RebootTarget};
use meridian_ui::canvas::FontPack;
use meridian_ui::{App, Page};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use tiny_skia::Pixmap;

fn log_line(msg: &str) {
    let line = format!("[meridian] {msg}\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open("/tmp/meridian.log") {
        let _ = f.write_all(line.as_bytes());
    }
    if let Ok(mut k) = OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = k.write_all(line.as_bytes());
    }
}

/// Clear the AOSP Bootloader Control Block (BCB, first 2048 bytes of /misc) so
/// rebooting to System does not loop back into Recovery when entered via `adb reboot recovery`.
fn clear_bcb_misc() {
    let candidates = [
        "/dev/block/by-name/misc",
        "/dev/block/bootdevice/by-name/misc",
    ];
    for path in candidates {
        if let Ok(mut f) = OpenOptions::new().write(true).open(path) {
            let zeros = [0u8; 2048];
            if f.write_all(&zeros).is_ok() {
                let _ = f.sync_all();
                log_line(&format!("cleared BCB in {path}"));
                return;
            }
        }
    }
    log_line("warn: could not clear /misc BCB");
}

struct AndroidBackend;

impl PlatformBackend for AndroidBackend {
    fn device_info(&self) -> DeviceInfo {
        let getprop = |k: &str| -> String {
            Command::new("getprop")
                .arg(k)
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default()
        };
        let model = {
            let m = getprop("ro.boot.em.model");
            if m.is_empty() {
                getprop("ro.product.model")
            } else {
                m
            }
        };
        let codename = {
            let c = getprop("ro.product.device");
            if c.is_empty() {
                getprop("ro.product.vendor.device")
            } else {
                c
            }
        };
        let batt = std::fs::read_to_string("/sys/class/power_supply/battery/capacity")
            .ok()
            .and_then(|s| s.trim().parse::<u8>().ok())
            .unwrap_or(100);
        let charging = std::fs::read_to_string("/sys/class/power_supply/battery/status")
            .map(|s| s.trim().eq_ignore_ascii_case("Charging"))
            .unwrap_or(false);
        DeviceInfo {
            codename: if codename.is_empty() { "dm3q".into() } else { codename },
            model: if model.is_empty() { "Galaxy".into() } else { model },
            os_name: "YuccaOS · One UI 9".into(),
            battery_pct: batt,
            charging,
            slot_info: "Meridian Native".into(),
            data_decrypted: Path::new("/data/media/0").is_dir(),
        }
    }

    fn partitions(&self) -> Vec<PartitionEntry> {
        let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        let is_mounted = |mp: &str| mounts.lines().any(|l| l.split_whitespace().nth(1) == Some(mp));
        vec![
            PartitionEntry {
                name: "Data".into(),
                mount_point: "/data".into(),
                fs_type: "f2fs".into(),
                mounted: is_mounted("/data"),
                size_label: "内置存储".into(),
            },
            PartitionEntry {
                name: "Cache".into(),
                mount_point: "/cache".into(),
                fs_type: "ext4".into(),
                mounted: is_mounted("/cache"),
                size_label: "缓存".into(),
            },
            PartitionEntry {
                name: "USB-OTG".into(),
                mount_point: "/usb_otg".into(),
                fs_type: "vfat".into(),
                mounted: is_mounted("/usb_otg"),
                size_label: "外置存储".into(),
            },
        ]
    }

    fn toggle_mount(&mut self, mount_point: &str) -> Result<bool> {
        let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
        let currently = mounts.lines().any(|l| l.split_whitespace().nth(1) == Some(mount_point));
        let cmd = if currently { "umount" } else { "mount" };
        let status = Command::new(cmd).arg(mount_point).status()?;
        if !status.success() {
            anyhow::bail!("{cmd} {mount_point} exited with {status}");
        }
        Ok(!currently)
    }

    fn list_dir(&self, dir: &Path) -> Result<Vec<FileEntry>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            out.push(FileEntry {
                name: entry.file_name().to_string_lossy().to_string(),
                path: entry.path(),
                is_dir: meta.is_dir(),
                size_bytes: meta.len(),
            });
        }
        out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
        Ok(out)
    }

    fn flash_package(&mut self, path: &Path) -> Result<Vec<String>> {
        Ok(vec![
            format!("[Meridian] 准备刷入 {}", path.display()),
            "[Meridian] Phase 3 将接入完整 ZIP/IMG 刷机引擎".into(),
        ])
    }

    fn wipe_target(&mut self, target: &str) -> Result<String> {
        Ok(format!("已接收清除请求: {target}"))
    }

    fn reboot(&mut self, target: RebootTarget) -> Result<String> {
        if matches!(target, RebootTarget::System | RebootTarget::PowerOff) {
            clear_bcb_misc();
        }
        let prop = match target {
            RebootTarget::System => "reboot",
            RebootTarget::Recovery => "reboot,recovery",
            RebootTarget::Download => "reboot,download",
            RebootTarget::Fastbootd => "reboot,fastboot",
            RebootTarget::PowerOff => "shutdown",
        };
        log_line(&format!("reboot requested: {target:?} -> sys.powerctl={prop}"));
        let _ = Command::new("setprop").args(["sys.powerctl", prop]).status();
        let fallback_arg = match target {
            RebootTarget::System => "",
            RebootTarget::Recovery => "recovery",
            RebootTarget::Download => "download",
            RebootTarget::Fastbootd => "fastboot",
            RebootTarget::PowerOff => "-p",
        };
        let mut cmd = Command::new("reboot");
        if !fallback_arg.is_empty() {
            cmd.arg(fallback_arg);
        }
        let _ = cmd.status();
        Ok(format!("正在重启至 {target:?}..."))
    }
}

fn run() -> Result<()> {
    log_line("Meridian Recovery starting (AGPL-3.0)");
    clear_bcb_misc();
    let mut display = Display::open()?;
    log_line(&format!(
        "display opened: backend={} {}x{}",
        display.backend_name(),
        display.width(),
        display.height()
    ));

    let fonts = FontPack::load_system_or_path(None)?;
    log_line("font pack loaded");

    let mut backend = AndroidBackend;
    let mut input = TouchInput::open_all(display.width(), display.height());
    log_line(&format!("input devices: {}", input.summary()));

    let mut pixmap = Pixmap::new(display.width(), display.height())
        .ok_or_else(|| anyhow::anyhow!("Invalid display size {}x{}", display.width(), display.height()))?;

    let mut app = App {
        page: Page::Splash,
        ..App::default()
    };
    app.render(&mut pixmap, &fonts, &backend);
    display.present(&pixmap);

    let splash_start = Instant::now();
    loop {
        let mut dirty = false;
        if app.page == Page::Splash && splash_start.elapsed() >= Duration::from_millis(1500) {
            app.page = Page::Home;
            dirty = true;
        }
        let mut scroll_accum = 0.0f32;
        for ev in input.poll() {
            match ev {
                InputAction::Tap(x, y) => {
                    if app.on_tap(x, y, &mut backend) {
                        dirty = true;
                    }
                }
                InputAction::Scroll(dy) => {
                    scroll_accum += dy;
                }
                InputAction::Key(key) => match key {
                    HardwareKey::VolumeUp => {
                        scroll_accum += 160.0;
                    }
                    HardwareKey::VolumeDown => {
                        scroll_accum -= 160.0;
                    }
                    HardwareKey::Power => {
                        if app.page != Page::Home {
                            app.page = Page::Home;
                            app.scroll_y = 0.0;
                            dirty = true;
                        }
                    }
                },
            }
        }
        if scroll_accum.abs() > 0.5 {
            app.on_scroll(scroll_accum);
            dirty = true;
        }
        if dirty {
            app.render(&mut pixmap, &fonts, &backend);
            display.present(&pixmap);
        }
        // Remote screenshot trigger via ADB: `adb shell touch /tmp/meridian_shot`
        if Path::new("/tmp/meridian_shot").exists() {
            let _ = std::fs::remove_file("/tmp/meridian_shot");
            if let Err(e) = pixmap.save_png("/tmp/meridian_screen.png") {
                log_line(&format!("screenshot failed: {e}"));
            } else {
                log_line("saved /tmp/meridian_screen.png");
            }
        }
        std::thread::sleep(Duration::from_millis(8));
    }
}

fn main() {
    if let Err(e) = run() {
        log_line(&format!("FATAL: {e:#}"));
        // Keep recovery process alive so ADB remains accessible for diagnostics
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
}
