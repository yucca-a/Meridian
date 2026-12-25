//! Clean-room Linux /dev/input/event* evdev multi-touch (MT Protocol B),
//! hardware key reader, and EV_FF linear-motor haptics driver.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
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

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FfTrigger {
    button: u16,
    interval: u16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FfReplay {
    length: u16,
    delay: u16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct FfEnvelope {
    attack_length: u16,
    attack_level: u16,
    fade_length: u16,
    fade_level: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FfPeriodicEffect {
    waveform: u16,
    period: u16,
    magnitude: i16,
    offset: i16,
    phase: u16,
    envelope: FfEnvelope,
    _pad: u16,
    custom_len: u32,
    custom_data: *mut i16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FfEffect {
    effect_type: u16,
    id: i16,
    direction: u16,
    trigger: FfTrigger,
    replay: FfReplay,
    _pad: u16,
    u: [u64; 4],
}

const EV_SYN: u16 = 0x00;
const SYN_REPORT: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;
const FF_PERIODIC: u16 = 0x51;
const FF_CONSTANT: u16 = 0x52;
const FF_SINE: u16 = 0x5a;
const FF_CUSTOM: u16 = 0x5d;
const FF_GAIN: u16 = 0x60;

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
const EVIOCSFF: libc::c_ulong = 0x40304580;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareKey {
    VolumeUp,
    VolumeDown,
    Power,
    /// TWRP / Android standard Power + Volume Down hardware screenshot chord
    ScreenshotCombo,
}

/// Cross-device hardware key chord detector (`pmic_pwrkey` + `gpio-keys` are often separate
/// evdev nodes on Qualcomm/Samsung/Xiaomi devices). Defers `Power` toggle to key release so
/// pressing `Power` shortly before `Volume Down` never blanks the screen before taking a screenshot.
#[derive(Default)]
struct KeyChordDetector {
    power_down: bool,
    vol_down: bool,
    combo_fired: bool,
}

impl KeyChordDetector {
    fn on_key(&mut self, code: u16, value: i32, out: &mut Vec<InputAction>) {
        match (code, value) {
            (KEY_VOLUMEUP, 1) => {
                out.push(InputAction::Key(HardwareKey::VolumeUp));
            }
            (KEY_POWER, 1) => {
                self.power_down = true;
                if self.vol_down && !self.combo_fired {
                    self.combo_fired = true;
                    out.push(InputAction::Key(HardwareKey::ScreenshotCombo));
                }
            }
            (KEY_POWER, 0) => {
                let was_down = self.power_down;
                self.power_down = false;
                if was_down && !self.combo_fired {
                    out.push(InputAction::Key(HardwareKey::Power));
                }
                if !self.vol_down {
                    self.combo_fired = false;
                }
            }
            (KEY_VOLUMEDOWN, 1) => {
                self.vol_down = true;
                if self.power_down && !self.combo_fired {
                    self.combo_fired = true;
                    out.push(InputAction::Key(HardwareKey::ScreenshotCombo));
                } else if !self.power_down {
                    out.push(InputAction::Key(HardwareKey::VolumeDown));
                }
            }
            (KEY_VOLUMEDOWN, 0) => {
                self.vol_down = false;
                if !self.power_down {
                    self.combo_fired = false;
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum InputAction {
    Tap(f32, f32),
    Drag {
        start_x: f32,
        start_y: f32,
        x: f32,
        y: f32,
        dy: f32,
    },
    Release,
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
    pending_press: bool,
    pending_release: bool,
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
                if dy.abs() < 400.0 {
                    out.push(InputAction::Drag {
                        start_x: self.start_x,
                        start_y: self.start_y,
                        x: self.cur_x,
                        y: self.cur_y,
                        dy,
                    });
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
                } else {
                    out.push(InputAction::Release);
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
    chords: KeyChordDetector,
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

                // On dual-screen Xiaomi devices (e.g. Xiaomi 17 Pro Max), skip rear display touch
                // (`Xiaomi_Touch_Input_1`) so holding the back of the phone never triggers ghost taps.
                if name.eq_ignore_ascii_case("Xiaomi_Touch_Input_1") {
                    continue;
                }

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
            chords: KeyChordDetector::default(),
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

    pub fn wait_events(&self, timeout_ms: i32) {
        if self.devices.is_empty() {
            if timeout_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(timeout_ms as u64));
            }
            return;
        }
        let mut fds: Vec<libc::pollfd> = self
            .devices
            .iter()
            .map(|d| libc::pollfd {
                fd: d.file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        unsafe {
            let _ = libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms);
        }
    }

    pub fn poll(&mut self) -> Vec<InputAction> {
        let mut out = Vec::new();
        let ev_size = std::mem::size_of::<InputEvent>();
        let mut buf = vec![0u8; ev_size * 128];
        let sw = self.screen_w;
        let sh = self.screen_h;
        let tap_slop = (sw / 360.0).min(sh / 720.0).max(1.0) * 10.0;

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
                        (EV_KEY, KEY_VOLUMEUP | KEY_VOLUMEDOWN | KEY_POWER)
                            if ev.value == 0 || ev.value == 1 =>
                        {
                            self.chords.on_key(ev.code, ev.value, &mut out);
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

/// Clean-room Linux EV_FF force-feedback linear motor haptics driver
/// (supports Samsung sec_vibrator_inputff FF_PERIODIC + FF_GAIN and standard FF_RUMBLE).
pub struct Haptics {
    file: Option<File>,
    device_name: String,
    fw_status: String,
    effect_id: i16,
    logged_pulse: bool,
}

impl Haptics {
    pub fn open() -> Self {
        // Trigger Samsung CS40L26 DSP firmware load if sysfs node is present and unloaded
        let mut fw_status = String::from("n/a");
        let fw_node = std::path::Path::new("/sys/class/sec_vib_inputff/control/firmware_load");
        if fw_node.exists() {
            let cur = std::fs::read_to_string(fw_node).unwrap_or_default();
            if cur.trim() == "0" {
                let _ = std::fs::write(fw_node, "1");
                // CS40L26 DSP upload takes ~300-450ms; poll up to 1s for fw_load=1
                for _ in 0..10 {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    if let Ok(s) = std::fs::read_to_string(fw_node) {
                        if s.trim() == "1" {
                            fw_status = "1".into();
                            break;
                        }
                        fw_status = s.trim().to_string();
                    }
                }
            } else {
                fw_status = cur.trim().to_string();
            }
        }
        // 5-tier universal Android haptics backend:
        //   Tier 1: Samsung CS40L26 FF_CUSTOM RAM waveform bank (crisp One UI ticks)
        //   Tier 2: Qualcomm qcom-hv-haptics / Awinic EV_FF FF_CONSTANT
        //   Tier 3: Standard EV_FF FF_PERIODIC (FF_SINE)
        //   Tier 4: Standard EV_FF FF_RUMBLE
        //   Tier 5: Universal sysfs (/sys/class/leds/vibrator or /sys/class/timed_output/vibrator)
        if let Ok(entries) = std::fs::read_dir("/dev/input") {
            for e in entries.flatten() {
                let path = e.path();
                if !path
                    .file_name()
                    .map(|n| n.to_string_lossy().starts_with("event"))
                    .unwrap_or(false)
                {
                    continue;
                }
                let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
                    continue;
                };
                let mut name_buf = [0u8; 128];
                if unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGNAME_128 as _, name_buf.as_mut_ptr()) }
                    >= 0
                {
                    let end = name_buf.iter().position(|&b| b == 0).unwrap_or(name_buf.len());
                    let raw_name = String::from_utf8_lossy(&name_buf[..end]).to_string();
                    let name = raw_name.to_lowercase();
                    if name.contains("vibrator")
                        || name.contains("haptic")
                        || name.contains("cs40l")
                        || name.contains("aw86")
                        || name.contains("awinic")
                        || name.contains("qcom-hv")
                        || name.contains("richtap")
                    {
                        return Self {
                            file: Some(file),
                            device_name: raw_name,
                            fw_status,
                            effect_id: -1,
                            logged_pulse: false,
                        };
                    }
                }
            }
        }
        let fallback_name = if std::path::Path::new("/sys/class/leds/vibrator/activate").exists() {
            "sysfs:leds/vibrator"
        } else if std::path::Path::new("/sys/class/timed_output/vibrator/enable").exists() {
            "sysfs:timed_output/vibrator"
        } else {
            "none"
        };
        Self {
            file: None,
            device_name: fallback_name.into(),
            fw_status,
            effect_id: -1,
            logged_pulse: false,
        }
    }

    pub fn device_name(&self) -> String {
        format!("{} (fw_load={})", self.device_name, self.fw_status)
    }

    fn pulse_sysfs(strength_pct: u8, duration_ms: u16) -> bool {
        let dur = duration_ms.clamp(10, 120);
        let leds_act = std::path::Path::new("/sys/class/leds/vibrator/activate");
        if leds_act.exists() {
            let gain_path = std::path::Path::new("/sys/class/leds/vibrator/gain");
            if gain_path.exists() {
                let g = ((strength_pct.min(100) as u32 * 0x80) / 100).max(0x18);
                let _ = std::fs::write(gain_path, format!("{g:x}"));
            }
            let _ = std::fs::write("/sys/class/leds/vibrator/duration", dur.to_string());
            return std::fs::write(leds_act, "1").is_ok();
        }
        let timed = std::path::Path::new("/sys/class/timed_output/vibrator/enable");
        if timed.exists() {
            return std::fs::write(timed, dur.to_string()).is_ok();
        }
        false
    }

    pub fn pulse(&mut self, strength_pct: u8, duration_ms: u16) {
        if strength_pct == 0 {
            return;
        }
        let Some(file) = self.file.as_mut() else {
            let _ = Self::pulse_sysfs(strength_pct, duration_ms);
            return;
        };
        let lower_name = self.device_name.to_lowercase();
        let is_sec = lower_name.contains("sec_vib");
        let is_cs40l = lower_name.contains("cs40l");
        // Samsung cs40l26_set_gain divides FF_GAIN value by 100 (expects 0..=10000 for 0..=100%);
        // standard Linux EV_FF (including upstream/Xiaomi cs40l26_input) expects 0..=0xffff.
        let gain_val = if is_sec {
            (strength_pct.clamp(1, 100) as i32) * 100
        } else {
            ((strength_pct.min(100) as i32 * 0xffff) / 100).clamp(0x1000, 0xffff)
        };
        // Set EV_FF FF_GAIN first (required by Samsung sec_vibrator_inputff)
        let gain_ev = InputEvent {
            tv_sec: 0,
            tv_usec: 0,
            ev_type: EV_FF,
            code: FF_GAIN,
            value: gain_val,
        };
        let gain_bytes = unsafe {
            std::slice::from_raw_parts(
                (&gain_ev as *const InputEvent) as *const u8,
                std::mem::size_of::<InputEvent>(),
            )
        };
        let _ = file.write_all(gain_bytes);

        let dur = duration_ms.clamp(12, 120);
        let mut eff = FfEffect {
            effect_type: FF_PERIODIC,
            id: self.effect_id,
            direction: 0,
            trigger: FfTrigger::default(),
            replay: FfReplay { length: dur, delay: 0 },
            _pad: 0,
            u: [0u64; 4],
        };

        let mut path_used = "FF_SINE";
        let mut uploaded = false;
        let mut custom_err = 0i32;

        // 1. On Samsung/Xiaomi CS40L26 (RAM waveforms loaded), try native FF_CUSTOM RAM bank (bank=0)
        //    first for crisp linear-motor "tick" feedback; keep custom_buf alive across ioctl!
        if (is_sec && self.fw_status == "1") || is_cs40l {
            // Crisp short RAM waveform indices on Samsung CS40L26:
            //   <=18ms: ultra-crisp light tap (RAM idx 1)
            //   >18ms: firm tick / confirm / wake (RAM idx 3)
            let ram_idx: i16 = if duration_ms <= 18 { 1 } else { 3 };
            let mut custom_buf: [i16; 2] = [0, ram_idx]; // [bank=0 (RAM), index]
            let per = FfPeriodicEffect {
                waveform: FF_CUSTOM,
                period: 0,
                magnitude: 0,
                offset: 0,
                phase: 0,
                envelope: FfEnvelope::default(),
                _pad: 0,
                custom_len: custom_buf.len() as u32,
                custom_data: custom_buf.as_mut_ptr(),
            };
            eff.replay.length = 0; // Let CS40L26 DSP play exact native RAM waveform duration
            eff.u = unsafe { std::mem::transmute::<FfPeriodicEffect, [u64; 4]>(per) };
            if unsafe { libc::ioctl(file.as_raw_fd(), EVIOCSFF as _, &mut eff) } == 0 {
                uploaded = true;
                path_used = "FF_CUSTOM_RAM";
            } else {
                custom_err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            }
        }

        // 2. On non-Samsung Qualcomm/Awinic EV_FF devices, try FF_CONSTANT (native QTI hv-haptics path)
        if !uploaded && !is_sec {
            let level = ((strength_pct.min(100) as u32 * 0x7fff) / 100).max(0x1800) as u16;
            eff.effect_type = FF_CONSTANT;
            eff.id = self.effect_id;
            eff.replay = FfReplay { length: dur, delay: 0 };
            eff.u = [0u64; 4];
            eff.u[0] = level as u64;
            if unsafe { libc::ioctl(file.as_raw_fd(), EVIOCSFF as _, &mut eff) } == 0 {
                uploaded = true;
                path_used = "FF_CONSTANT";
            }
        }

        // 3. Fallback to FF_PERIODIC + FF_SINE (0x5a, 200Hz LRA; Samsung requires mag in 0..=255)
        if !uploaded {
            let mag = if is_sec {
                ((strength_pct.min(100) as u32 * 255) / 100).clamp(32, 255) as u16
            } else {
                ((strength_pct.min(100) as u32 * 0x7fff) / 100).max(0x1200) as u16
            };
            eff.effect_type = FF_PERIODIC;
            eff.id = self.effect_id;
            eff.replay = FfReplay { length: dur, delay: 0 };
            eff.u = [0u64; 4];
            eff.u[0] = (FF_SINE as u64) | (5u64 << 16) | ((mag as u64) << 32);
            uploaded = unsafe { libc::ioctl(file.as_raw_fd(), EVIOCSFF as _, &mut eff) } == 0;
            path_used = if uploaded { "FF_SINE" } else { "FAILED" };
        }

        // 3. Fallback to FF_RUMBLE for generic Android vibrators
        if !uploaded {
            let periodic_err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            let rmag = ((strength_pct.min(100) as u32 * 0xffff) / 100) as u16;
            eff.effect_type = FF_RUMBLE;
            eff.id = self.effect_id;
            eff.replay = FfReplay { length: dur, delay: 0 };
            eff.u = [0u64; 4];
            eff.u[0] = (rmag as u64) | ((rmag as u64) << 16);
            uploaded = unsafe { libc::ioctl(file.as_raw_fd(), EVIOCSFF as _, &mut eff) } == 0;
            path_used = if uploaded { "FF_RUMBLE" } else { "FAILED" };
            if !self.logged_pulse {
                self.logged_pulse = true;
                let rumble_err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                if let Ok(mut f) = OpenOptions::new().create(true).append(true).open("/tmp/meridian.log") {
                    let _ = writeln!(
                        f,
                        "[meridian] haptics pulse: path={path_used} custom_errno={custom_err} periodic_errno={periodic_err} rumble_errno={rumble_err} id={}",
                        eff.id
                    );
                }
            }
        } else if !self.logged_pulse {
            self.logged_pulse = true;
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open("/tmp/meridian.log") {
                let _ = writeln!(
                    f,
                    "[meridian] haptics pulse: path={path_used} custom_errno={custom_err} id={} dur={}ms strength={}%",
                    eff.id, dur, strength_pct
                );
            }
        }

        if uploaded {
            self.effect_id = eff.id;
            let play = InputEvent {
                tv_sec: 0,
                tv_usec: 0,
                ev_type: EV_FF,
                code: eff.id as u16,
                value: 1,
            };
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (&play as *const InputEvent) as *const u8,
                    std::mem::size_of::<InputEvent>(),
                )
            };
            let _ = file.write_all(bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn evdev_absinfo_and_ff_sizes_match_linux_abi() {
        assert_eq!(size_of::<InputAbsInfo>(), 24);
        assert_eq!(size_of::<FfEffect>(), 48);
        assert_eq!(size_of::<FfPeriodicEffect>(), 32);
    }

    #[test]
    fn power_plus_voldown_chord_triggers_screenshot_without_sleep() {
        let mut det = KeyChordDetector::default();
        let mut out = Vec::new();

        // 1. Solo Power tap emits Power on release
        det.on_key(KEY_POWER, 1, &mut out);
        assert!(out.is_empty());
        det.on_key(KEY_POWER, 0, &mut out);
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0], InputAction::Key(HardwareKey::Power)));
        out.clear();

        // 2. Power pressed first, then VolDown -> ScreenshotCombo, NO Power sleep on release
        det.on_key(KEY_POWER, 1, &mut out);
        det.on_key(KEY_VOLUMEDOWN, 1, &mut out);
        det.on_key(KEY_POWER, 0, &mut out);
        det.on_key(KEY_VOLUMEDOWN, 0, &mut out);
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0], InputAction::Key(HardwareKey::ScreenshotCombo)));
        out.clear();

        // 3. VolDown pressed first, then Power -> ScreenshotCombo, NO Power sleep on release
        det.on_key(KEY_VOLUMEDOWN, 1, &mut out);
        det.on_key(KEY_POWER, 1, &mut out);
        det.on_key(KEY_VOLUMEDOWN, 0, &mut out);
        det.on_key(KEY_POWER, 0, &mut out);
        assert!(out.iter().any(|e| matches!(e, InputAction::Key(HardwareKey::ScreenshotCombo))));
        assert!(!out.iter().any(|e| matches!(e, InputAction::Key(HardwareKey::Power))));
    }
}
