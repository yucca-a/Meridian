//! Clean-room Linux /dev/input/event* evdev multi-touch (MT Protocol B) & hardware key reader
//! with automatic EVIOCGABS coordinate calibration and SYN_REPORT frame committing.

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct InputEvent {
    tv_sec: isize,
    tv_usec: isize,
    ev_type: u16,
    code: u16,
    value: i32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

const EV_SYN: u16 = 0x00;
const SYN_REPORT: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;

const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;
const KEY_POWER: u16 = 116;
const BTN_TOUCH: u16 = 0x14a;

const ABS_MT_SLOT: u16 = 0x2f;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;

const EVIOCGABS_MT_X: libc::c_ulong = 0x80184575;
const EVIOCGABS_MT_Y: libc::c_ulong = 0x80184576;
const EVIOCGNAME_128: libc::c_ulong = 0x80804506;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareKey {
    VolumeUp,
    VolumeDown,
    Power,
}

#[derive(Debug, Clone, Copy)]
pub enum InputAction {
    Tap(f32, f32),
    Scroll(f32),
    Key(HardwareKey),
}

struct EvdevDevice {
    file: File,
    name: String,
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
    slot: i32,
    uses_mt_tracking: bool,
    // Buffered frame state committed on SYN_REPORT
    pending_press: bool,
    pending_release: bool,
    // Active touch state
    down: bool,
    dragged: bool,
    start_x: f32,
    start_y: f32,
    last_y: f32,
    cur_x: f32,
    cur_y: f32,
}

impl EvdevDevice {
    fn map_x(&self, raw: i32, screen_w: f32) -> f32 {
        let span = self.max_x - self.min_x;
        if span > 0 {
            (((raw - self.min_x) as f32) / (span as f32)).clamp(0.0, 1.0) * screen_w
        } else {
            (raw as f32).clamp(0.0, screen_w)
        }
    }

    fn map_y(&self, raw: i32, screen_h: f32) -> f32 {
        let span = self.max_y - self.min_y;
        if span > 0 {
            (((raw - self.min_y) as f32) / (span as f32)).clamp(0.0, 1.0) * screen_h
        } else {
            (raw as f32).clamp(0.0, screen_h)
        }
    }

    fn commit_syn(&mut self, tap_slop: f32, out: &mut Vec<InputAction>) {
        if self.pending_press {
            self.pending_press = false;
            self.down = true;
            self.dragged = false;
            self.start_x = self.cur_x;
            self.start_y = self.cur_y;
            self.last_y = self.cur_y;
        } else if self.down && !self.pending_release {
            let dist = (self.cur_x - self.start_x).hypot(self.cur_y - self.start_y);
            if dist > tap_slop {
                self.dragged = true;
            }
            if self.dragged {
                let dy = self.cur_y - self.last_y;
                if dy.abs() > 0.5 && dy.abs() < 400.0 {
                    out.push(InputAction::Scroll(dy));
                }
            }
            self.last_y = self.cur_y;
        }

        if self.pending_release {
            self.pending_release = false;
            if self.down {
                self.down = false;
                if !self.dragged {
                    out.push(InputAction::Tap(self.cur_x, self.cur_y));
                }
                self.dragged = false;
            }
        }
    }
}

pub struct TouchInput {
    devices: Vec<EvdevDevice>,
    screen_w: f32,
    screen_h: f32,
}

impl TouchInput {
    pub fn open_all(screen_w: u32, screen_h: u32) -> Self {
        let mut devices = Vec::new();
        if let Ok(entries) = std::fs::read_dir("/dev/input") {
            let mut paths: Vec<_> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().starts_with("event"))
                        .unwrap_or(false)
                })
                .collect();
            paths.sort();

            for path in paths {
                let Ok(file) = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&path)
                else {
                    continue;
                };
                let fd = file.as_raw_fd();
                let mut name_buf = [0u8; 128];
                let name = if unsafe {
                    libc::ioctl(fd, EVIOCGNAME_128 as _, name_buf.as_mut_ptr())
                } >= 0
                {
                    let end = name_buf.iter().position(|&b| b == 0).unwrap_or(name_buf.len());
                    String::from_utf8_lossy(&name_buf[..end]).to_string()
                } else {
                    path.display().to_string()
                };

                let mut abs_x = InputAbsInfo::default();
                let mut abs_y = InputAbsInfo::default();
                let has_x = unsafe { libc::ioctl(fd, EVIOCGABS_MT_X as _, &mut abs_x) } == 0;
                let has_y = unsafe { libc::ioctl(fd, EVIOCGABS_MT_Y as _, &mut abs_y) } == 0;

                devices.push(EvdevDevice {
                    file,
                    name,
                    min_x: if has_x { abs_x.minimum } else { 0 },
                    max_x: if has_x { abs_x.maximum } else { 0 },
                    min_y: if has_y { abs_y.minimum } else { 0 },
                    max_y: if has_y { abs_y.maximum } else { 0 },
                    slot: 0,
                    uses_mt_tracking: false,
                    pending_press: false,
                    pending_release: false,
                    down: false,
                    dragged: false,
                    start_x: 0.0,
                    start_y: 0.0,
                    last_y: 0.0,
                    cur_x: 0.0,
                    cur_y: 0.0,
                });
            }
        }
        Self {
            devices,
            screen_w: screen_w as f32,
            screen_h: screen_h as f32,
        }
    }

    pub fn summary(&self) -> String {
        let mut lines = Vec::new();
        for d in &self.devices {
            if d.max_x > d.min_x || d.name.contains("key") || d.name.contains("pwr") {
                lines.push(format!(
                    "{} (x={}..{}, y={}..{})",
                    d.name, d.min_x, d.max_x, d.min_y, d.max_y
                ));
            }
        }
        lines.join(", ")
    }

    pub fn poll(&mut self) -> Vec<InputAction> {
        let mut out = Vec::new();
        let ev_size = std::mem::size_of::<InputEvent>();
        let mut buf = vec![0u8; ev_size * 128];
        let sw = self.screen_w;
        let sh = self.screen_h;
        // ~10dp tap slop scaled to display density
        let tap_slop = (sw / 360.0) * 10.0;

        for dev in &mut self.devices {
            while let Ok(n) = dev.file.read(&mut buf) {
                if n < ev_size {
                    break;
                }
                for chunk in buf[..n].chunks_exact(ev_size) {
                    let ev: InputEvent =
                        unsafe { std::ptr::read_unaligned(chunk.as_ptr() as *const InputEvent) };
                    match (ev.ev_type, ev.code) {
                        (EV_ABS, ABS_MT_SLOT) => {
                            dev.slot = ev.value;
                        }
                        (EV_ABS, ABS_MT_POSITION_X) if dev.slot == 0 => {
                            dev.cur_x = dev.map_x(ev.value, sw);
                        }
                        (EV_ABS, ABS_MT_POSITION_Y) if dev.slot == 0 => {
                            dev.cur_y = dev.map_y(ev.value, sh);
                        }
                        (EV_ABS, ABS_MT_TRACKING_ID) if dev.slot == 0 => {
                            dev.uses_mt_tracking = true;
                            if ev.value >= 0 {
                                dev.pending_press = true;
                            } else {
                                dev.pending_release = true;
                            }
                        }
                        (EV_KEY, BTN_TOUCH) if !dev.uses_mt_tracking => {
                            if ev.value == 1 {
                                dev.pending_press = true;
                            } else if ev.value == 0 {
                                dev.pending_release = true;
                            }
                        }
                        (EV_KEY, KEY_VOLUMEUP) if ev.value == 1 => {
                            out.push(InputAction::Key(HardwareKey::VolumeUp));
                        }
                        (EV_KEY, KEY_VOLUMEDOWN) if ev.value == 1 => {
                            out.push(InputAction::Key(HardwareKey::VolumeDown));
                        }
                        (EV_KEY, KEY_POWER) if ev.value == 1 => {
                            out.push(InputAction::Key(HardwareKey::Power));
                        }
                        (EV_SYN, SYN_REPORT) => {
                            dev.commit_syn(tap_slop, &mut out);
                        }
                        _ => {}
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn evdev_absinfo_size_matches_linux_abi() {
        assert_eq!(size_of::<InputAbsInfo>(), 24);
    }
}
