use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
enum AlsBackend {
    /// Samsung direct-I2C rear ALS (e.g. AMS TSL2585 on Galaxy S23/S24/S25 Ultra)
    SamsungRear { dir: PathBuf },
    /// Standard Samsung/Android front light_sensor sysfs
    LightSensorSysfs { lux_path: PathBuf },
    /// Standard Linux IIO illuminance channel (Xiaomi / OnePlus / Pixel / generic)
    IioIlluminance { path: PathBuf },
}

/// Clean-room iOS-style Adaptive Auto-Brightness controller.
/// Uses logarithmic Weber-Fechner mapping, hysteresis anti-flicker, asymmetric
/// smooth easing (fast brighten, gentle darken), and non-conflicting manual bias.
pub struct AlsController {
    backend: Option<AlsBackend>,
    sensor_name: String,
    active: bool,
    last_sample: Instant,
    drift_since: Option<Instant>,
    stable_lux: f32,
    has_reading: bool,
    current_pct: f32,
    target_pct: f32,
    bias: f32,
    last_applied_pct: u8,
    logged_first_lux: bool,
}

impl AlsController {
    pub fn probe(initial_pct: u8, bias: f32) -> Self {
        let (backend, sensor_name) = Self::detect_backend();
        let init = (initial_pct.clamp(1, 100)) as f32;
        Self {
            backend,
            sensor_name,
            active: false,
            last_sample: Instant::now() - Duration::from_secs(5),
            drift_since: None,
            stable_lux: 80.0,
            has_reading: false,
            current_pct: init,
            target_pct: init,
            bias: bias.clamp(-40.0, 40.0),
            last_applied_pct: initial_pct.clamp(1, 100),
            logged_first_lux: false,
        }
    }

    fn detect_backend() -> (Option<AlsBackend>, String) {
        // 1. Samsung direct-I2C rear ALS (TSL2585 etc., works in Recovery without SSC daemon)
        let rear = Path::new("/sys/class/sensors/als_rear");
        if rear.join("als_enable").exists() {
            let name = std::fs::read_to_string(rear.join("name"))
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| "als_rear".into());
            if !name.is_empty() && name != "Unknown" {
                return (
                    Some(AlsBackend::SamsungRear {
                        dir: rear.to_path_buf(),
                    }),
                    format!("als_rear ({name})"),
                );
            }
        }
        // 2. Standard light_sensor sysfs (when initialized by kernel without HAL)
        let front = Path::new("/sys/class/sensors/light_sensor");
        if front.join("lux").exists() {
            let vendor = std::fs::read_to_string(front.join("vendor"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if !vendor.is_empty() && vendor != "Unknown" {
                return (
                    Some(AlsBackend::LightSensorSysfs {
                        lux_path: front.join("lux"),
                    }),
                    format!("light_sensor ({vendor})"),
                );
            }
        }
        // 3. Generic Linux IIO illuminance devices
        if let Ok(entries) = std::fs::read_dir("/sys/bus/iio/devices") {
            for e in entries.flatten() {
                let p = e.path();
                for cand in ["in_illuminance_input", "in_illuminance_raw", "in_illuminance0_input"] {
                    let f = p.join(cand);
                    if f.exists() {
                        let name = std::fs::read_to_string(p.join("name"))
                            .map(|s| s.trim().to_string())
                            .unwrap_or_else(|_| "iio_als".into());
                        return (Some(AlsBackend::IioIlluminance { path: f }), format!("iio ({name})"));
                    }
                }
            }
        }
        (None, "none".into())
    }

    pub fn is_available(&self) -> bool {
        self.backend.is_some()
    }

    pub fn sensor_name(&self) -> &str {
        &self.sensor_name
    }

    pub fn bias(&self) -> f32 {
        self.bias
    }

    pub fn set_active(&mut self, enable: bool, current_ui_pct: u8) {
        if self.active == enable {
            return;
        }
        self.active = enable;
        if let Some(AlsBackend::SamsungRear { ref dir }) = self.backend {
            let _ = std::fs::write(dir.join("als_enable"), if enable { "1" } else { "0" });
        }
        if enable {
            // Anchor seamlessly at current UI brightness and wait 300ms for TSL2585 first
            // integration cycle so we NEVER dip to 0-lux / 6% and bounce back!
            let cur = (current_ui_pct.clamp(1, 100)) as f32;
            self.current_pct = cur;
            self.target_pct = cur;
            self.last_applied_pct = current_ui_pct.clamp(1, 100);
            self.last_sample = Instant::now();
            self.has_reading = false;
            self.drift_since = None;
        }
    }

    /// Non-conflicting manual adjustment: keeps Auto-Brightness enabled and shifts personal bias.
    pub fn on_manual_adjust(&mut self, manual_pct: u8) {
        let m = (manual_pct.clamp(1, 100)) as f32;
        if self.has_reading {
            let base = Self::lux_to_base_pct(self.stable_lux);
            self.bias = (m - base).clamp(-40.0, 40.0);
        }
        self.current_pct = m;
        self.target_pct = m;
        self.last_applied_pct = manual_pct.clamp(1, 100);
    }

    /// Logarithmic Weber-Fechner curve (0..10000+ lux -> 6%..100%).
    pub fn lux_to_base_pct(lux: f32) -> f32 {
        let clamped = lux.max(0.0);
        let norm = (clamped + 1.0).ln() / (10000.0_f32 + 1.0).ln();
        (6.0 + norm.clamp(0.0, 1.0) * 94.0).clamp(6.0, 100.0)
    }

    fn read_lux_raw(&self) -> Option<f32> {
        match self.backend.as_ref()? {
            AlsBackend::SamsungRear { dir } => {
                // Primary: als_data ("lux, ..." or "ch0, ch1")
                if let Ok(s) = std::fs::read_to_string(dir.join("als_data")) {
                    if let Some(first) = s.split(|c: char| c == ',' || c.is_whitespace()).find(|t| !t.is_empty()) {
                        if let Ok(v) = first.parse::<f32>() {
                            if v >= 0.0 {
                                return Some(v);
                            }
                        }
                    }
                }
                // Fallback: als_clear (raw photodiode clear channel, scale conservatively to lux)
                if let Ok(s) = std::fs::read_to_string(dir.join("als_clear")) {
                    if let Ok(v) = s.trim().parse::<f32>() {
                        if v >= 0.0 {
                            return Some(v * 0.25);
                        }
                    }
                }
                None
            }
            AlsBackend::LightSensorSysfs { lux_path } => {
                let s = std::fs::read_to_string(lux_path).ok()?;
                let first = s.split(|c: char| c == ',' || c.is_whitespace()).find(|t| !t.is_empty())?;
                let v = first.parse::<f32>().ok()?;
                (v >= 0.0).then_some(v)
            }
            AlsBackend::IioIlluminance { path } => {
                let s = std::fs::read_to_string(path).ok()?;
                let v = s.trim().parse::<f32>().ok()?;
                (v >= 0.0).then_some(v)
            }
        }
    }

    /// Tick auto-brightness. Returns `Some((new_pct, first_lux_log))` when hardware backlight should update.
    pub fn tick(&mut self, dt_secs: f32) -> (Option<u8>, Option<f32>) {
        if !self.active || self.backend.is_none() {
            return (None, None);
        }
        let mut first_lux = None;
        // Sample hardware sensor every 350ms
        if self.last_sample.elapsed() >= Duration::from_millis(350) {
            self.last_sample = Instant::now();
            if let Some(lux) = self.read_lux_raw() {
                if !self.logged_first_lux {
                    self.logged_first_lux = true;
                    first_lux = Some(lux);
                }
                if !self.has_reading {
                    self.has_reading = true;
                    self.stable_lux = lux;
                    // Anchor bias to current brightness on enable so toggling Auto ON keeps
                    // brightness completely steady, then smoothly adapts as ambient light changes.
                    let base = Self::lux_to_base_pct(lux);
                    self.bias = (self.current_pct - base).clamp(-40.0, 40.0);
                    self.target_pct = self.current_pct;
                    self.drift_since = None;
                } else {
                    let ratio = (lux + 2.0) / (self.stable_lux + 2.0);
                    let significant = ratio >= 1.25 || ratio <= 0.78 || (lux - self.stable_lux).abs() >= 15.0;
                    if significant {
                        let since = *self.drift_since.get_or_insert_with(Instant::now);
                        // Brightening commits quickly (0.45s); darkening waits 1.2s to ignore brief shadows
                        let hold = if lux > self.stable_lux {
                            Duration::from_millis(450)
                        } else {
                            Duration::from_millis(1200)
                        };
                        if since.elapsed() >= hold {
                            self.stable_lux = lux;
                            self.target_pct = (Self::lux_to_base_pct(lux) + self.bias).clamp(2.0, 100.0);
                            self.drift_since = None;
                        }
                    } else {
                        self.drift_since = None;
                    }
                }
            }
        }

        // Asymmetric iOS-style smooth easing (fast brighten ~1.2s, gentle darken ~3.5s)
        let diff = self.target_pct - self.current_pct;
        if diff.abs() > 0.25 {
            let dt = dt_secs.clamp(0.008, 0.25);
            let rate = if diff > 0.0 { 2.2 } else { 0.75 };
            let k = 1.0 - (-rate * dt).exp();
            self.current_pct = (self.current_pct + diff * k).clamp(1.0, 100.0);
        } else {
            self.current_pct = self.target_pct;
        }

        let rounded = self.current_pct.round().clamp(1.0, 100.0) as u8;
        if rounded != self.last_applied_pct {
            self.last_applied_pct = rounded;
            return (Some(rounded), first_lux);
        }
        (None, first_lux)
    }

    pub fn is_gliding(&self) -> bool {
        self.active && (self.target_pct - self.current_pct).abs() > 0.35
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logarithmic_curve_is_monotonic_and_natural() {
        let dark = AlsController::lux_to_base_pct(0.0);
        let indoor = AlsController::lux_to_base_pct(100.0);
        let bright = AlsController::lux_to_base_pct(10000.0);
        assert!(dark >= 5.0 && dark <= 10.0);
        assert!(indoor > dark + 25.0 && indoor < bright - 25.0);
        assert!((bright - 100.0).abs() < 0.1);
    }

    #[test]
    fn manual_adjust_shifts_bias_without_disabling_auto() {
        let mut als = AlsController::probe(25, 0.0);
        als.has_reading = true;
        als.stable_lux = 100.0;
        let base = AlsController::lux_to_base_pct(100.0);
        als.on_manual_adjust((base + 12.0).round() as u8);
        assert!((als.bias() - 12.0).abs() <= 1.0);
    }
}
