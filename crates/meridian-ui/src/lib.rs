pub mod canvas;
pub mod icons;
pub mod theme;

use crate::canvas::{Canvas, FontPack};
use crate::icons::{draw_icon, IconKind};
use crate::theme::{ColorMode, Palette, SkinStyle};
use meridian_core::{NoonAdvice, PlatformBackend, RebootTarget};
use std::path::PathBuf;
use tiny_skia::{Color, Pixmap};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    Splash,
    Home,
    Install,
    Wipe,
    Mount,
    Reboot,
    Settings,
}

#[derive(Debug, Clone)]
pub enum Action {
    Navigate(Page),
    Back,
    ToggleMount(String),
    FlashFile(PathBuf),
    Wipe(String),
    Reboot(RebootTarget),
    ToggleColorMode,
    ToggleSkinStyle,
    DismissToast,
}

#[derive(Debug, Clone)]
pub struct HitBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub action: Action,
}

pub struct App {
    pub page: Page,
    pub skin: SkinStyle,
    pub mode: ColorMode,
    pub scroll_y: f32,
    pub toast: Option<String>,
    pub logs: Vec<String>,
    pub noon_override: Option<NoonAdvice>,
    pub hitboxes: Vec<HitBox>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            page: Page::Home,
            skin: SkinStyle::OneUi,
            mode: ColorMode::Dark,
            scroll_y: 0.0,
            toast: None,
            logs: Vec::new(),
            noon_override: None,
            hitboxes: Vec::new(),
        }
    }
}

impl App {
    pub fn on_tap(&mut self, x: f32, y: f32, backend: &mut dyn PlatformBackend) -> bool {
        if self.page == Page::Splash {
            self.page = Page::Home;
            return true;
        }
        let clicked = self.hitboxes.iter().rev().find(|h| {
            x >= h.x && x <= h.x + h.w && y >= h.y && y <= h.y + h.h
        }).map(|h| h.action.clone());

        let Some(action) = clicked else {
            if self.toast.is_some() {
                self.toast = None;
                return true;
            }
            return false;
        };

        match action {
            Action::Navigate(p) => {
                self.page = p;
                self.scroll_y = 0.0;
                self.toast = None;
            }
            Action::Back => {
                self.page = Page::Home;
                self.scroll_y = 0.0;
                self.toast = None;
            }
            Action::ToggleMount(mp) => match backend.toggle_mount(&mp) {
                Ok(m) => self.toast = Some(format!("{} {}", mp, if m { "已挂载" } else { "已卸载" })),
                Err(e) => self.toast = Some(format!("挂载失败: {e}")),
            },
            Action::FlashFile(path) => match backend.flash_package(&path) {
                Ok(lines) => {
                    self.logs = lines;
                    self.toast = Some(format!("刷入完成: {}", path.file_name().unwrap_or_default().to_string_lossy()));
                }
                Err(e) => self.toast = Some(format!("刷入失败: {e}")),
            },
            Action::Wipe(target) => match backend.wipe_target(&target) {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("清除失败: {e}")),
            },
            Action::Reboot(target) => match backend.reboot(target) {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("重启失败: {e}")),
            },
            Action::ToggleColorMode => {
                self.mode = match self.mode {
                    ColorMode::Dark => ColorMode::Light,
                    ColorMode::Light => ColorMode::Dark,
                };
            }
            Action::ToggleSkinStyle => {
                self.skin = match self.skin {
                    SkinStyle::OneUi => SkinStyle::OxygenOs,
                    SkinStyle::OxygenOs => SkinStyle::OneUi,
                };
            }
            Action::DismissToast => self.toast = None,
        }
        true
    }

    pub fn on_scroll(&mut self, dy: f32) {
        self.scroll_y = (self.scroll_y - dy).clamp(0.0, 420.0);
    }

    pub fn render(&mut self, pixmap: &mut Pixmap, fonts: &FontPack, backend: &dyn PlatformBackend) {
        self.hitboxes.clear();
        let pal = Palette::resolve(self.skin, self.mode);
        let info = backend.device_info();
        let (real_advice, clock) = NoonAdvice::now();
        let advice = self.noon_override.unwrap_or(real_advice);

        let mut c = Canvas::new(pixmap, fonts);
        c.clear(pal.bg);

        if self.page == Page::Splash {
            self.render_splash(&mut c, &pal, &info);
            return;
        }

        self.render_status_bar(&mut c, &pal, &clock, info.battery_pct, info.charging);

        match self.page {
            Page::Splash => unreachable!(),
            Page::Home => self.render_home(&mut c, &pal, &info, advice),
            Page::Install => self.render_install(&mut c, &pal, backend, advice),
            Page::Wipe => self.render_wipe(&mut c, &pal),
            Page::Mount => self.render_mount(&mut c, &pal, backend),
            Page::Reboot => self.render_reboot(&mut c, &pal),
            Page::Settings => self.render_settings(&mut c, &pal, &info),
        }

        if let Some(msg) = &self.toast {
            let w = c.pixmap.width() as f32;
            let h = c.pixmap.height() as f32;
            let pw = w - c.dp(32.0);
            let ph = c.dp(48.0);
            let px = c.dp(16.0);
            let py = h - ph - c.dp(28.0);
            c.fill_round_rect(px, py, pw, ph, c.dp(24.0), pal.accent);
            c.draw_text_centered(msg, w * 0.5, py + c.dp(14.0), c.dp(14.0), Color::WHITE, true);
            self.hitboxes.push(HitBox { x: px, y: py, w: pw, h: ph, action: Action::DismissToast });
        }
    }

    fn render_splash(&mut self, c: &mut Canvas, pal: &Palette, info: &meridian_core::DeviceInfo) {
        let w = c.pixmap.width() as f32;
        let h = c.pixmap.height() as f32;
        c.clear(Color::from_rgba8(2, 2, 4, 255));
        // Subtle radial accent halo
        c.fill_circle(w * 0.5, h * 0.38, c.dp(74.0), Color::from_rgba8(62, 145, 255, 20));
        draw_icon(c, IconKind::MeridianEmblem, w * 0.5, h * 0.38, c.dp(106.0), pal.accent);
        c.draw_text_centered("Meridian", w * 0.5, h * 0.50, c.dp(38.0), Color::WHITE, true);
        c.draw_text_centered(
            &format!("for {}  ·  {}", info.os_name, info.codename),
            w * 0.5,
            h * 0.575,
            c.dp(13.5),
            Color::from_rgba8(154, 154, 166, 255),
            false,
        );
        c.draw_text_centered(
            "早晚不刷机 · 午时正当时",
            w * 0.5,
            h * 0.86,
            c.dp(12.5),
            Color::from_rgba8(95, 165, 255, 210),
            false,
        );
    }

    fn render_status_bar(&self, c: &mut Canvas, pal: &Palette, clock: &str, batt: u8, charging: bool) {
        let w = c.pixmap.width() as f32;
        let y = c.dp(14.0);
        c.draw_text(clock, c.dp(22.0), y, c.dp(13.0), pal.text_primary, true);
        let right = format!("{}{}%", if charging { "⚡ " } else { "" }, batt);
        c.draw_text_right(&right, w - c.dp(22.0), y, c.dp(13.0), pal.text_primary, true);
    }

    fn render_subpage_header(&mut self, c: &mut Canvas, pal: &Palette, title: &str) -> f32 {
        let y = c.dp(46.0);
        let bx = c.dp(14.0);
        let bs = c.dp(40.0);
        draw_icon(c, IconKind::Back, bx + bs * 0.5, y + bs * 0.5, c.dp(22.0), pal.text_primary);
        self.hitboxes.push(HitBox { x: bx, y, w: bs + c.dp(10.0), h: bs, action: Action::Back });
        c.draw_text(title, c.dp(56.0), y + c.dp(7.0), c.dp(21.0), pal.text_primary, true);
        y + c.dp(58.0)
    }

    fn render_home(&mut self, c: &mut Canvas, pal: &Palette, info: &meridian_core::DeviceInfo, advice: NoonAdvice) {
        let w = c.pixmap.width() as f32;
        let pad = c.dp(14.0);
        let cw = w - pad * 2.0;
        let rad = c.dp(pal.card_radius_dp);

        // One UI signature collapsible hero header
        let hero_y = c.dp(72.0) - self.scroll_y * 0.35;
        c.draw_text_centered("Meridian", w * 0.5, hero_y, c.dp(34.0), pal.text_primary, true);
        let sub = format!("{}  ·  {}  ·  {}", info.model, info.os_name, if info.data_decrypted { "已解密" } else { "已加密" });
        c.draw_text_centered(&sub, w * 0.5, hero_y + c.dp(44.0), c.dp(12.5), pal.text_secondary, false);

        let mut y = c.dp(168.0) - self.scroll_y;

        // Meridian Noon Easter-egg Banner Card
        let (banner_title, banner_sub) = advice.banner_zh();
        let banner_h = c.dp(76.0);
        c.fill_round_rect(pad, y, cw, banner_h, rad, pal.card);
        let badge_col = match advice {
            NoonAdvice::PrimeNoon => pal.success,
            NoonAdvice::EarlyOrLate => pal.warning,
            NoonAdvice::Daytime => pal.accent,
        };
        let badge_r = c.dp(20.0);
        c.fill_circle(pad + c.dp(34.0), y + banner_h * 0.5, badge_r, badge_col);
        draw_icon(
            c,
            if advice == NoonAdvice::EarlyOrLate { IconKind::Moon } else { IconKind::Sun },
            pad + c.dp(34.0),
            y + banner_h * 0.5,
            c.dp(22.0),
            Color::WHITE,
        );
        c.draw_text(banner_title, pad + c.dp(66.0), y + c.dp(17.0), c.dp(15.5), pal.text_primary, true);
        c.draw_text(banner_sub, pad + c.dp(66.0), y + c.dp(41.0), c.dp(12.0), pal.text_secondary, false);
        y += banner_h + c.dp(14.0);

        // Group 1: Core Flashing Actions (One UI grouped card)
        let group1: [(&str, &str, IconKind, Color, Page); 3] = [
            ("安装刷机包", "卡刷 ZIP 刷机包、模块或镜像文件", IconKind::Install, Color::from_rgba8(3, 129, 254, 255), Page::Install),
            ("清除与格式化", "清除缓存、Dalvik 或格式化 Data", IconKind::Wipe, Color::from_rgba8(245, 101, 101, 255), Page::Wipe),
            ("分区挂载", "挂载 /data、/system、USB-OTG", IconKind::Mount, Color::from_rgba8(34, 197, 94, 255), Page::Mount),
        ];
        y = self.render_card_group(c, pal, pad, y, cw, rad, &group1);
        y += c.dp(14.0);

        // Group 2: System & Preferences
        let group2: [(&str, &str, IconKind, Color, Page); 2] = [
            ("电源与重启", "重启至系统、Recovery 或挖煤模式", IconKind::Reboot, Color::from_rgba8(245, 158, 11, 255), Page::Reboot),
            ("外观与设置", "深浅色模式、One UI / OxygenOS 皮肤", IconKind::Settings, Color::from_rgba8(139, 92, 246, 255), Page::Settings),
        ];
        let _ = self.render_card_group(c, pal, pad, y, cw, rad, &group2);
    }

    fn render_card_group(
        &mut self,
        c: &mut Canvas,
        pal: &Palette,
        x: f32,
        y: f32,
        w: f32,
        rad: f32,
        items: &[(&str, &str, IconKind, Color, Page)],
    ) -> f32 {
        let row_h = c.dp(74.0);
        let total_h = row_h * items.len() as f32;
        c.fill_round_rect(x, y, w, total_h, rad, pal.card);

        for (i, (title, sub, icon, badge_col, page)) in items.iter().enumerate() {
            let ry = y + row_h * i as f32;
            let cy = ry + row_h * 0.5;
            c.fill_circle(x + c.dp(34.0), cy, c.dp(19.0), *badge_col);
            draw_icon(c, *icon, x + c.dp(34.0), cy, c.dp(20.0), Color::WHITE);
            c.draw_text(title, x + c.dp(66.0), ry + c.dp(16.0), c.dp(16.0), pal.text_primary, true);
            c.draw_text(sub, x + c.dp(66.0), ry + c.dp(40.0), c.dp(12.0), pal.text_secondary, false);
            draw_icon(c, IconKind::ChevronRight, x + w - c.dp(24.0), cy, c.dp(16.0), pal.text_muted);

            if i + 1 < items.len() {
                // One UI inset divider
                c.stroke_line(x + c.dp(66.0), ry + row_h, x + w - c.dp(18.0), ry + row_h, c.dp(0.8), pal.divider);
            }
            self.hitboxes.push(HitBox { x, y: ry, w, h: row_h, action: Action::Navigate(page.clone()) });
        }
        y + total_h
    }

    fn render_install(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend, advice: NoonAdvice) {
        let mut y = self.render_subpage_header(c, pal, "安装刷机包");
        let w = c.pixmap.width() as f32;
        let pad = c.dp(14.0);
        let cw = w - pad * 2.0;
        let rad = c.dp(pal.card_radius_dp);

        // Noon advice pill
        let (t, s) = advice.banner_zh();
        let pill_h = c.dp(56.0);
        c.fill_round_rect(pad, y, cw, pill_h, c.dp(20.0), pal.accent_soft);
        c.draw_text(&format!("{} · {}", t, s), pad + c.dp(18.0), y + c.dp(19.0), c.dp(12.5), pal.accent, true);
        y += pill_h + c.dp(14.0);

        let files = backend.list_dir(std::path::Path::new("/sdcard")).unwrap_or_default();
        let row_h = c.dp(68.0);
        let total_h = row_h * files.len().max(1) as f32;
        c.fill_round_rect(pad, y, cw, total_h, rad, pal.card);

        for (i, f) in files.iter().enumerate() {
            let ry = y + row_h * i as f32;
            let cy = ry + row_h * 0.5;
            let badge_col = if f.is_dir { Color::from_rgba8(245, 158, 11, 255) } else { pal.accent };
            c.fill_circle(pad + c.dp(32.0), cy, c.dp(17.0), badge_col);
            draw_icon(c, if f.is_dir { IconKind::Files } else { IconKind::Install }, pad + c.dp(32.0), cy, c.dp(18.0), Color::WHITE);
            c.draw_text(&f.name, pad + c.dp(60.0), ry + c.dp(14.0), c.dp(14.5), pal.text_primary, true);
            let meta = if f.is_dir {
                "文件夹".to_string()
            } else {
                format!("{:.1} MB · 点击刷入", f.size_bytes as f64 / (1024.0 * 1024.0))
            };
            c.draw_text(&meta, pad + c.dp(60.0), ry + c.dp(37.0), c.dp(11.5), pal.text_secondary, false);
            if i + 1 < files.len() {
                c.stroke_line(pad + c.dp(60.0), ry + row_h, pad + cw - c.dp(16.0), ry + row_h, c.dp(0.8), pal.divider);
            }
            if !f.is_dir {
                self.hitboxes.push(HitBox { x: pad, y: ry, w: cw, h: row_h, action: Action::FlashFile(f.path.clone()) });
            }
        }
    }

    fn render_wipe(&mut self, c: &mut Canvas, pal: &Palette) {
        let y = self.render_subpage_header(c, pal, "清除与格式化");
        let w = c.pixmap.width() as f32;
        let pad = c.dp(14.0);
        let cw = w - pad * 2.0;
        let rad = c.dp(pal.card_radius_dp);

        let items = [
            ("清除 Cache 与 Dalvik", "安全清除缓存，不丢失个人数据", "Cache / Dalvik", pal.accent),
            ("恢复出厂设置", "清除 Data 与缓存（保留内置存储）", "Factory Reset", pal.warning),
            ("格式化 Data 分区", "彻底清除数据并移除 FBE 加密", "Format Data", pal.danger),
        ];
        let row_h = c.dp(76.0);
        c.fill_round_rect(pad, y, cw, row_h * items.len() as f32, rad, pal.card);
        for (i, (title, sub, key, col)) in items.iter().enumerate() {
            let ry = y + row_h * i as f32;
            c.fill_circle(pad + c.dp(34.0), ry + row_h * 0.5, c.dp(18.0), *col);
            draw_icon(c, IconKind::Wipe, pad + c.dp(34.0), ry + row_h * 0.5, c.dp(18.0), Color::WHITE);
            c.draw_text(title, pad + c.dp(64.0), ry + c.dp(16.0), c.dp(15.5), pal.text_primary, true);
            c.draw_text(sub, pad + c.dp(64.0), ry + c.dp(41.0), c.dp(12.0), pal.text_secondary, false);
            if i + 1 < items.len() {
                c.stroke_line(pad + c.dp(64.0), ry + row_h, pad + cw - c.dp(16.0), ry + row_h, c.dp(0.8), pal.divider);
            }
            self.hitboxes.push(HitBox { x: pad, y: ry, w: cw, h: row_h, action: Action::Wipe((*key).into()) });
        }
    }

    fn render_mount(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend) {
        let y = self.render_subpage_header(c, pal, "分区挂载");
        let w = c.pixmap.width() as f32;
        let pad = c.dp(14.0);
        let cw = w - pad * 2.0;
        let rad = c.dp(pal.card_radius_dp);
        let parts = backend.partitions();
        let row_h = c.dp(68.0);
        c.fill_round_rect(pad, y, cw, row_h * parts.len() as f32, rad, pal.card);

        for (i, p) in parts.iter().enumerate() {
            let ry = y + row_h * i as f32;
            let cy = ry + row_h * 0.5;
            c.draw_text(&p.name, pad + c.dp(22.0), ry + c.dp(14.0), c.dp(15.5), pal.text_primary, true);
            c.draw_text(&format!("{} · {} · {}", p.mount_point, p.fs_type, p.size_label), pad + c.dp(22.0), ry + c.dp(37.0), c.dp(11.5), pal.text_secondary, false);

            // One UI rounded pill switch
            let sw = c.dp(48.0);
            let sh = c.dp(26.0);
            let sx = pad + cw - sw - c.dp(20.0);
            let sy = cy - sh * 0.5;
            c.fill_round_rect(sx, sy, sw, sh, sh * 0.5, if p.mounted { pal.accent } else { pal.switch_off });
            let knob_x = if p.mounted { sx + sw - sh * 0.5 } else { sx + sh * 0.5 };
            c.fill_circle(knob_x, cy, sh * 0.39, Color::WHITE);

            if i + 1 < parts.len() {
                c.stroke_line(pad + c.dp(22.0), ry + row_h, pad + cw - c.dp(18.0), ry + row_h, c.dp(0.8), pal.divider);
            }
            self.hitboxes.push(HitBox { x: pad, y: ry, w: cw, h: row_h, action: Action::ToggleMount(p.mount_point.clone()) });
        }
    }

    fn render_reboot(&mut self, c: &mut Canvas, pal: &Palette) {
        let y = self.render_subpage_header(c, pal, "电源与重启");
        let w = c.pixmap.width() as f32;
        let pad = c.dp(14.0);
        let cw = w - pad * 2.0;
        let rad = c.dp(pal.card_radius_dp);
        let items = [
            ("重启到系统", "正常启动 YuccaOS", RebootTarget::System, pal.accent),
            ("重启到 Recovery", "重新进入 Meridian", RebootTarget::Recovery, Color::from_rgba8(139, 92, 246, 255)),
            ("重启到挖煤模式 (Download)", "进入三星 Odin 刷机模式", RebootTarget::Download, pal.warning),
            ("进入 Fastbootd", "用户态 Fastboot 逻辑分区刷写", RebootTarget::Fastbootd, pal.success),
            ("关机", "安全关闭设备电源", RebootTarget::PowerOff, pal.danger),
        ];
        let row_h = c.dp(72.0);
        c.fill_round_rect(pad, y, cw, row_h * items.len() as f32, rad, pal.card);
        for (i, (title, sub, tgt, col)) in items.iter().enumerate() {
            let ry = y + row_h * i as f32;
            c.fill_circle(pad + c.dp(34.0), ry + row_h * 0.5, c.dp(17.0), *col);
            draw_icon(c, IconKind::Reboot, pad + c.dp(34.0), ry + row_h * 0.5, c.dp(18.0), Color::WHITE);
            c.draw_text(title, pad + c.dp(64.0), ry + c.dp(15.0), c.dp(15.5), pal.text_primary, true);
            c.draw_text(sub, pad + c.dp(64.0), ry + c.dp(39.0), c.dp(12.0), pal.text_secondary, false);
            if i + 1 < items.len() {
                c.stroke_line(pad + c.dp(64.0), ry + row_h, pad + cw - c.dp(16.0), ry + row_h, c.dp(0.8), pal.divider);
            }
            self.hitboxes.push(HitBox { x: pad, y: ry, w: cw, h: row_h, action: Action::Reboot(*tgt) });
        }
    }

    fn render_settings(&mut self, c: &mut Canvas, pal: &Palette, info: &meridian_core::DeviceInfo) {
        let mut y = self.render_subpage_header(c, pal, "外观与设置");
        let w = c.pixmap.width() as f32;
        let pad = c.dp(14.0);
        let cw = w - pad * 2.0;
        let rad = c.dp(pal.card_radius_dp);
        let row_h = c.dp(72.0);

        c.fill_round_rect(pad, y, cw, row_h * 2.0, rad, pal.card);
        // Row 1: Dark / Light mode
        let mode_label = if self.mode == ColorMode::Dark { "深色模式（OLED 纯黑）" } else { "浅色模式（One UI 柔和灰）" };
        c.draw_text("显示主题", pad + c.dp(22.0), y + c.dp(15.0), c.dp(15.5), pal.text_primary, true);
        c.draw_text(mode_label, pad + c.dp(22.0), y + c.dp(39.0), c.dp(12.0), pal.text_secondary, false);
        c.draw_text_right("切换", pad + cw - c.dp(22.0), y + c.dp(26.0), c.dp(13.5), pal.accent, true);
        self.hitboxes.push(HitBox { x: pad, y, w: cw, h: row_h, action: Action::ToggleColorMode });

        c.stroke_line(pad + c.dp(22.0), y + row_h, pad + cw - c.dp(18.0), y + row_h, c.dp(0.8), pal.divider);

        // Row 2: Skin style (One UI vs OxygenOS)
        let r2y = y + row_h;
        let skin_label = if self.skin == SkinStyle::OneUi { "One UI 9（三星风格）" } else { "OxygenOS（一加风格预览）" };
        c.draw_text("界面风格", pad + c.dp(22.0), r2y + c.dp(15.0), c.dp(15.5), pal.text_primary, true);
        c.draw_text(skin_label, pad + c.dp(22.0), r2y + c.dp(39.0), c.dp(12.0), pal.text_secondary, false);
        c.draw_text_right("切换", pad + cw - c.dp(22.0), r2y + c.dp(26.0), c.dp(13.5), pal.accent, true);
        self.hitboxes.push(HitBox { x: pad, y: r2y, w: cw, h: row_h, action: Action::ToggleSkinStyle });

        y += row_h * 2.0 + c.dp(16.0);
        let about_h = c.dp(124.0);
        c.fill_round_rect(pad, y, cw, about_h, rad, pal.card);
        c.draw_text("关于 Meridian", pad + c.dp(22.0), y + c.dp(18.0), c.dp(15.5), pal.text_primary, true);
        c.draw_text(&format!("版本: Meridian v0.1.0 (Rust Native)"), pad + c.dp(22.0), y + c.dp(46.0), c.dp(12.5), pal.text_secondary, false);
        c.draw_text(&format!("机型: {} ({}) · {}", info.model, info.codename, info.slot_info), pad + c.dp(22.0), y + c.dp(68.0), c.dp(12.5), pal.text_secondary, false);
        c.draw_text("彩蛋: 早晚不刷机，只在 Meridian（正午）刷", pad + c.dp(22.0), y + c.dp(90.0), c.dp(12.0), pal.accent, false);
    }
}
