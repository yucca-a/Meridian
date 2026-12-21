pub mod canvas;
pub mod icons;
pub mod theme;

use crate::canvas::{Canvas, FontPack};
use crate::icons::{draw_icon, IconKind};
use crate::theme::{ColorMode, Palette, SkinStyle};
use meridian_core::{DeviceInfo, NoonAdvice, PlatformBackend, RebootTarget};
use std::path::PathBuf;
use tiny_skia::{Color, Pixmap};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    Splash,
    Home,
    Install,
    Wipe,
    Mount,
    Tools,
    About,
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
    CycleTimezone,
    TapVersionEgg,
    ToolPlaceholder(&'static str),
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
    pub tz_hours: i32,
    pub scroll_y: f32,
    pub toast: Option<String>,
    pub logs: Vec<String>,
    pub noon_override: Option<NoonAdvice>,
    pub egg_taps: u8,
    pub hitboxes: Vec<HitBox>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            page: Page::Home,
            skin: SkinStyle::OneUi,
            mode: ColorMode::Light, // Native One UI 9 Settings Light default
            tz_hours: 8,
            scroll_y: 0.0,
            toast: None,
            logs: Vec::new(),
            noon_override: None,
            egg_taps: 0,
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
        let clicked = self
            .hitboxes
            .iter()
            .rev()
            .find(|h| x >= h.x && x <= h.x + h.w && y >= h.y && y <= h.y + h.h)
            .map(|h| h.action.clone());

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
                    self.toast = Some(format!(
                        "已准备: {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    ));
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
            Action::CycleTimezone => {
                self.tz_hours = match self.tz_hours {
                    8 => 0,
                    0 => 9,
                    _ => 8,
                };
                self.toast = Some(format!("时区已切换为 UTC{:+}", self.tz_hours));
            }
            Action::TapVersionEgg => {
                self.egg_taps = self.egg_taps.saturating_add(1);
                if self.egg_taps >= 5 {
                    self.egg_taps = 0;
                    let (real_advice, _) = NoonAdvice::now_with_tz(self.tz_hours);
                    let advice = self.noon_override.unwrap_or(real_advice);
                    self.toast = Some(advice.easter_egg_zh().to_string());
                } else if self.egg_taps >= 3 {
                    self.toast = Some(format!("再点 {} 次查看 Meridian 彩蛋", 5 - self.egg_taps));
                }
            }
            Action::ToolPlaceholder(name) => {
                self.toast = Some(format!("{name}将在 3.2/3.3 阶段接入实机能力"));
            }
            Action::DismissToast => self.toast = None,
        }
        true
    }

    pub fn on_scroll(&mut self, dy: f32) {
        self.scroll_y = (self.scroll_y - dy).clamp(0.0, 560.0);
    }

    pub fn render(&mut self, pixmap: &mut Pixmap, fonts: &FontPack, backend: &dyn PlatformBackend) {
        self.hitboxes.clear();
        let pal = Palette::resolve(self.skin, self.mode);
        let info = backend.device_info();
        let (real_advice, clock) = NoonAdvice::now_with_tz(self.tz_hours);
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
            Page::Home => self.render_home(&mut c, &pal, &info),
            Page::Install => self.render_install(&mut c, &pal, backend),
            Page::Wipe => self.render_wipe(&mut c, &pal),
            Page::Mount => self.render_mount(&mut c, &pal, backend),
            Page::Tools => self.render_tools(&mut c, &pal, &info),
            Page::About => self.render_about(&mut c, &pal, &info, advice),
            Page::Reboot => self.render_reboot(&mut c, &pal),
            Page::Settings => self.render_settings(&mut c, &pal, &info),
        }

        if let Some(msg) = &self.toast {
            let w = c.pixmap.width() as f32;
            let h = c.pixmap.height() as f32;
            let pw = w - c.dp(36.0);
            let ph = c.dp(46.0);
            let px = c.dp(18.0);
            let py = h - ph - c.dp(28.0);
            let toast_bg = if pal.is_dark {
                Color::from_rgba8(42, 42, 48, 245)
            } else {
                Color::from_rgba8(34, 34, 40, 240)
            };
            c.fill_round_rect(px, py, pw, ph, c.dp(23.0), toast_bg);
            c.draw_text_centered(msg, w * 0.5, py + c.dp(14.0), c.dp(13.5), Color::WHITE, false);
            self.hitboxes.push(HitBox {
                x: px,
                y: py,
                w: pw,
                h: ph,
                action: Action::DismissToast,
            });
        }
    }

    fn render_splash(&mut self, c: &mut Canvas, pal: &Palette, info: &DeviceInfo) {
        let w = c.pixmap.width() as f32;
        let h = c.pixmap.height() as f32;
        c.clear(pal.bg);
        let halo = if pal.is_dark {
            Color::from_rgba8(62, 145, 255, 24)
        } else {
            Color::from_rgba8(3, 129, 254, 18)
        };
        c.fill_circle(w * 0.5, h * 0.40, c.dp(68.0), halo);
        draw_icon(c, IconKind::MeridianEmblem, w * 0.5, h * 0.40, c.dp(92.0), pal.accent);
        c.draw_text_centered("Meridian", w * 0.5, h * 0.505, c.dp(34.0), pal.text_primary, true);
        c.draw_text_centered(
            &format!("{}  ·  {}", info.marketing_name, info.os_name),
            w * 0.5,
            h * 0.568,
            c.dp(13.0),
            pal.text_secondary,
            false,
        );
    }

    fn render_status_bar(
        &self,
        c: &mut Canvas,
        pal: &Palette,
        clock: &str,
        batt: u8,
        charging: bool,
    ) {
        let w = c.pixmap.width() as f32;
        c.draw_text(clock, c.dp(22.0), c.dp(14.0), c.dp(13.5), pal.text_primary, true);
        let batt_label = if charging {
            format!("⚡ {batt}%")
        } else {
            format!("{batt}%")
        };
        c.draw_text_right(
            &batt_label,
            w - c.dp(22.0),
            c.dp(14.0),
            c.dp(13.0),
            pal.text_primary,
            false,
        );
    }

    /// Native One UI 9 Settings Home Screen:
    /// Collapsible hero header + top device card + colorful circular-icon grouped list cards.
    fn render_home(&mut self, c: &mut Canvas, pal: &Palette, info: &DeviceInfo) {
        let w = c.pixmap.width() as f32;
        let pad = c.dp(16.0);
        let cw = w - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        // Collapsible One UI Settings hero title
        let collapse = (self.scroll_y / c.dp(88.0)).clamp(0.0, 1.0);
        let title_size = c.dp(34.0 - 13.0 * collapse);
        let title_y = c.dp(72.0 - 24.0 * collapse);
        let hero_title = if self.skin == SkinStyle::OneUi {
            "Meridian"
        } else {
            "Meridian · Oxygen"
        };
        c.draw_text(hero_title, c.dp(24.0), title_y, title_size, pal.text_primary, true);

        // Subtle One UI top-right quick theme icon (Sun/Moon)
        let icon_cx = w - c.dp(34.0);
        let icon_cy = title_y + title_size * 0.55;
        let quick_icon = if pal.is_dark { IconKind::Sun } else { IconKind::Moon };
        draw_icon(c, quick_icon, icon_cx, icon_cy, c.dp(20.0), pal.text_primary);
        self.hitboxes.push(HitBox {
            x: icon_cx - c.dp(24.0),
            y: icon_cy - c.dp(24.0),
            w: c.dp(48.0),
            h: c.dp(48.0),
            action: Action::ToggleColorMode,
        });

        let mut y = c.dp(136.0) - self.scroll_y * 0.85;

        // Top Device Profile Card (just like One UI Settings top Samsung Account / Device card)
        let dev_h = c.dp(86.0);
        c.fill_round_rect(pad, y, cw, dev_h, r, pal.card);
        let avatar_cx = pad + c.dp(34.0);
        let avatar_cy = y + dev_h * 0.5;
        c.fill_circle(avatar_cx, avatar_cy, c.dp(21.0), pal.accent_soft);
        draw_icon(c, IconKind::Phone, avatar_cx, avatar_cy, c.dp(22.0), pal.accent);

        let tx = pad + c.dp(66.0);
        c.draw_text(&info.marketing_name, tx, y + c.dp(16.0), c.dp(16.5), pal.text_primary, true);
        c.draw_text(
            &format!("{}  ·  {}", info.model, info.os_name),
            tx,
            y + c.dp(39.0),
            c.dp(12.2),
            pal.text_secondary,
            false,
        );

        // Slim storage bar inside top device card
        let bar_y = y + c.dp(62.0);
        let bar_w = cw - c.dp(106.0);
        let ratio = if info.storage_total_gb > 0.0 {
            (info.storage_used_gb / info.storage_total_gb).clamp(0.04, 1.0)
        } else {
            0.35
        };
        c.fill_round_rect(tx, bar_y, bar_w, c.dp(5.0), c.dp(2.5), pal.card_alt);
        c.fill_round_rect(tx, bar_y, bar_w * ratio, c.dp(5.0), c.dp(2.5), pal.accent);
        draw_icon(c, IconKind::ChevronRight, pad + cw - c.dp(22.0), avatar_cy, c.dp(14.0), pal.text_muted);

        self.hitboxes.push(HitBox {
            x: pad,
            y,
            w: cw,
            h: dev_h,
            action: Action::Navigate(Page::About),
        });
        y += dev_h + c.dp(14.0);

        // Group 1: Core Recovery Operations (One UI grouped card with colored circular icons)
        y = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (
                    IconKind::Install,
                    Color::from_rgba8(47, 128, 237, 255),
                    "安装刷机包",
                    "刷入 ZIP 卡刷包或分区镜像",
                    Action::Navigate(Page::Install),
                ),
                (
                    IconKind::Wipe,
                    Color::from_rgba8(242, 140, 40, 255),
                    "清除与格式化",
                    "清除缓存、应用数据或格式化 Data",
                    Action::Navigate(Page::Wipe),
                ),
                (
                    IconKind::Mount,
                    Color::from_rgba8(24, 184, 153, 255),
                    "分区挂载",
                    "挂载 Data、Cache、USB-OTG 与系统分区",
                    Action::Navigate(Page::Mount),
                ),
            ],
        );

        // Group 2: Advanced Tools & About Device
        let about_sub = format!("{} · {} · 内核与分区详情", info.model, info.codename);
        y = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (
                    IconKind::Tools,
                    Color::from_rgba8(123, 97, 255, 255),
                    "高级工具",
                    "终端、AVB、SELinux、文件系统与日志导出",
                    Action::Navigate(Page::Tools),
                ),
                (
                    IconKind::Info,
                    Color::from_rgba8(59, 130, 246, 255),
                    "关于设备",
                    &about_sub,
                    Action::Navigate(Page::About),
                ),
            ],
        );

        // Group 3: Appearance & Power
        let mode_str = if pal.is_dark { "深色模式" } else { "浅色模式" };
        let skin_str = if self.skin == SkinStyle::OneUi {
            "One UI 9"
        } else {
            "OxygenOS"
        };
        let settings_sub = format!("{mode_str} · {skin_str} · UTC{:+}", self.tz_hours);
        let _ = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (
                    IconKind::Settings,
                    Color::from_rgba8(52, 184, 101, 255),
                    "外观与设置",
                    &settings_sub,
                    Action::Navigate(Page::Settings),
                ),
                (
                    IconKind::Reboot,
                    Color::from_rgba8(239, 83, 80, 255),
                    "电源与重启",
                    "重启系统、Recovery、Download 或关机",
                    Action::Navigate(Page::Reboot),
                ),
            ],
        );
    }

    fn render_settings_group(
        &mut self,
        c: &mut Canvas,
        pal: &Palette,
        x: f32,
        y: f32,
        w: f32,
        rows: &[(IconKind, Color, &str, &str, Action)],
    ) -> f32 {
        let row_h = c.dp(68.0);
        let total_h = row_h * rows.len() as f32;
        let r = c.dp(pal.card_radius_dp);
        c.fill_round_rect(x, y, w, total_h, r, pal.card);

        for (i, (icon, badge_color, title, sub, action)) in rows.iter().enumerate() {
            let ry = y + i as f32 * row_h;
            if i > 0 {
                // One UI inset hairline starting at text column
                c.fill_round_rect(x + c.dp(64.0), ry, w - c.dp(82.0), 1.0, 0.0, pal.divider);
            }
            let icx = x + c.dp(32.0);
            let icy = ry + row_h * 0.5;
            c.fill_circle(icx, icy, c.dp(17.5), *badge_color);
            draw_icon(c, *icon, icx, icy, c.dp(17.5), Color::WHITE);

            c.draw_text(title, x + c.dp(64.0), ry + c.dp(15.0), c.dp(15.5), pal.text_primary, false);
            c.draw_text(sub, x + c.dp(64.0), ry + c.dp(38.0), c.dp(12.0), pal.text_secondary, false);
            draw_icon(c, IconKind::ChevronRight, x + w - c.dp(22.0), icy, c.dp(13.0), pal.text_muted);

            self.hitboxes.push(HitBox {
                x,
                y: ry,
                w,
                h: row_h,
                action: action.clone(),
            });
        }
        y + total_h + c.dp(14.0)
    }

    fn render_sub_header(&mut self, c: &mut Canvas, pal: &Palette, title: &str) -> f32 {
        let bx = c.dp(24.0);
        let by = c.dp(62.0);
        draw_icon(c, IconKind::Back, bx, by, c.dp(20.0), pal.text_primary);
        self.hitboxes.push(HitBox {
            x: c.dp(6.0),
            y: c.dp(38.0),
            w: c.dp(52.0),
            h: c.dp(48.0),
            action: Action::Back,
        });
        c.draw_text(title, c.dp(50.0), c.dp(49.0), c.dp(21.0), pal.text_primary, true);
        c.dp(98.0) - self.scroll_y * 0.8
    }

    fn render_about(
        &mut self,
        c: &mut Canvas,
        pal: &Palette,
        info: &DeviceInfo,
        advice: NoonAdvice,
    ) {
        let mut y = self.render_sub_header(c, pal, "关于设备");
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        // Hero Device Summary Card (mirrors One UI "关于手机")
        let hero_h = c.dp(118.0);
        c.fill_round_rect(pad, y, cw, hero_h, r, pal.card);
        let cx = pad + c.dp(40.0);
        let cy = y + c.dp(46.0);
        c.fill_circle(cx, cy, c.dp(24.0), pal.accent_soft);
        draw_icon(c, IconKind::Phone, cx, cy, c.dp(26.0), pal.accent);

        let tx = pad + c.dp(76.0);
        c.draw_text(&info.marketing_name, tx, y + c.dp(18.0), c.dp(18.5), pal.text_primary, true);
        c.draw_text(
            &format!("{}  ·  {}", info.model, info.codename),
            tx,
            y + c.dp(44.0),
            c.dp(13.0),
            pal.text_secondary,
            false,
        );
        // Storage bar + label
        let bar_y = y + c.dp(76.0);
        let bar_w = cw - c.dp(36.0);
        let ratio = if info.storage_total_gb > 0.0 {
            (info.storage_used_gb / info.storage_total_gb).clamp(0.03, 1.0)
        } else {
            0.35
        };
        c.fill_round_rect(pad + c.dp(18.0), bar_y, bar_w, c.dp(6.0), c.dp(3.0), pal.card_alt);
        c.fill_round_rect(pad + c.dp(18.0), bar_y, bar_w * ratio, c.dp(6.0), c.dp(3.0), pal.accent);
        c.draw_text(
            &format!("内置存储  {:.1} GB / {:.0} GB", info.storage_used_gb, info.storage_total_gb),
            pad + c.dp(18.0),
            bar_y + c.dp(12.0),
            c.dp(11.5),
            pal.text_secondary,
            false,
        );
        y += hero_h + c.dp(14.0);

        // Spec Group Card
        let decrypt_str = if info.data_decrypted { "已解密" } else { "已加密" };
        let specs = [
            ("系统版本", info.os_name.as_str()),
            ("Android 版本", info.android_version.as_str()),
            ("处理器平台", info.soc_name.as_str()),
            ("内核版本", info.kernel_version.as_str()),
            ("分区架构", info.slot_info.as_str()),
            ("用户数据状态", decrypt_str),
            ("SELinux 模式", info.selinux_mode.as_str()),
            ("AVB 校验状态", info.avb_status.as_str()),
        ];
        let row_h = c.dp(58.0);
        c.fill_round_rect(pad, y, cw, row_h * specs.len() as f32, r, pal.card);
        for (i, (k, v)) in specs.iter().enumerate() {
            let ry = y + i as f32 * row_h;
            if i > 0 {
                c.fill_round_rect(pad + c.dp(18.0), ry, cw - c.dp(36.0), 1.0, 0.0, pal.divider);
            }
            c.draw_text(k, pad + c.dp(18.0), ry + c.dp(11.0), c.dp(14.5), pal.text_primary, false);
            c.draw_text(v, pad + c.dp(18.0), ry + c.dp(32.0), c.dp(12.2), pal.text_secondary, false);
        }
        y += row_h * specs.len() as f32 + c.dp(14.0);

        // Meridian Software Info Card (tap 5 times for hidden Easter egg!)
        let ver_h = c.dp(64.0);
        c.fill_round_rect(pad, y, cw, ver_h, r, pal.card);
        c.draw_text("Meridian Recovery", pad + c.dp(18.0), y + c.dp(13.0), c.dp(15.0), pal.text_primary, false);
        c.draw_text("v0.3.1 · AGPL-3.0 · Rust Native", pad + c.dp(18.0), y + c.dp(36.0), c.dp(12.0), pal.text_secondary, false);
        self.hitboxes.push(HitBox {
            x: pad,
            y,
            w: cw,
            h: ver_h,
            action: Action::TapVersionEgg,
        });
        y += ver_h + c.dp(18.0);

        // Subtle Noon-only whispered Easter egg in About footer
        if advice == NoonAdvice::PrimeNoon {
            c.draw_text_centered(
                "午时已到，宜刷机",
                c.pixmap.width() as f32 * 0.5,
                y,
                c.dp(11.5),
                pal.text_muted,
                false,
            );
        }
    }

    fn render_tools(&mut self, c: &mut Canvas, pal: &Palette, info: &DeviceInfo) {
        let mut y = self.render_sub_header(c, pal, "高级工具");
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;

        y = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (
                    IconKind::Tools,
                    Color::from_rgba8(75, 85, 99, 255),
                    "终端（Terminal）",
                    "执行 Shell 命令与实时日志输出",
                    Action::ToolPlaceholder("终端"),
                ),
                (
                    IconKind::Files,
                    Color::from_rgba8(59, 130, 246, 255),
                    "文件管理器",
                    "浏览、复制、删除与修改权限",
                    Action::ToolPlaceholder("文件管理器"),
                ),
            ],
        );

        let selinux_sub = format!("当前状态：{}", info.selinux_mode);
        let avb_sub = format!("当前状态：{}", info.avb_status);
        let _ = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (
                    IconKind::Shield,
                    Color::from_rgba8(16, 185, 129, 255),
                    "AVB / VBMeta 管理",
                    &avb_sub,
                    Action::ToolPlaceholder("AVB 管理"),
                ),
                (
                    IconKind::Shield,
                    Color::from_rgba8(139, 92, 246, 255),
                    "SELinux 模式",
                    &selinux_sub,
                    Action::ToolPlaceholder("SELinux 切换"),
                ),
                (
                    IconKind::Mount,
                    Color::from_rgba8(245, 158, 11, 255),
                    "文件系统检查与修复",
                    "fsck.f2fs / e2fsck / resize2fs",
                    Action::ToolPlaceholder("文件系统修复"),
                ),
                (
                    IconKind::Install,
                    Color::from_rgba8(236, 72, 153, 255),
                    "导出诊断日志",
                    "打包 dmesg、meridian.log 到内置存储",
                    Action::ToolPlaceholder("导出日志"),
                ),
            ],
        );
    }

    fn render_install(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend) {
        let mut y = self.render_sub_header(c, pal, "安装刷机包");
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        c.draw_text("存储位置：/sdcard", pad + c.dp(6.0), y, c.dp(12.5), pal.text_secondary, false);
        y += c.dp(24.0);

        let files = backend.list_dir(std::path::Path::new("/sdcard")).unwrap_or_default();
        if files.is_empty() {
            c.fill_round_rect(pad, y, cw, c.dp(74.0), r, pal.card);
            c.draw_text("未检测到文件（请先在「分区挂载」挂载 Data）", pad + c.dp(18.0), y + c.dp(28.0), c.dp(13.5), pal.text_secondary, false);
        } else {
            let row_h = c.dp(66.0);
            c.fill_round_rect(pad, y, cw, row_h * files.len() as f32, r, pal.card);
            for (i, f) in files.iter().enumerate() {
                let ry = y + i as f32 * row_h;
                if i > 0 {
                    c.fill_round_rect(pad + c.dp(60.0), ry, cw - c.dp(78.0), 1.0, 0.0, pal.divider);
                }
                let icon = if f.is_dir { IconKind::Files } else { IconKind::Install };
                let ic_col = if f.is_dir {
                    Color::from_rgba8(245, 158, 11, 255)
                } else {
                    pal.accent
                };
                c.fill_circle(pad + c.dp(30.0), ry + row_h * 0.5, c.dp(16.0), ic_col);
                draw_icon(c, icon, pad + c.dp(30.0), ry + row_h * 0.5, c.dp(16.0), Color::WHITE);
                c.draw_text(&f.name, pad + c.dp(58.0), ry + c.dp(14.0), c.dp(14.5), pal.text_primary, false);
                let meta = if f.is_dir {
                    "文件夹".to_string()
                } else {
                    format!("{:.1} MB", f.size_bytes as f64 / 1_048_576.0)
                };
                c.draw_text(&meta, pad + c.dp(58.0), ry + c.dp(37.0), c.dp(12.0), pal.text_secondary, false);
                if !f.is_dir {
                    self.hitboxes.push(HitBox {
                        x: pad,
                        y: ry,
                        w: cw,
                        h: row_h,
                        action: Action::FlashFile(f.path.clone()),
                    });
                }
            }
            y += row_h * files.len() as f32 + c.dp(14.0);
        }

        if !self.logs.is_empty() {
            let lh = c.dp(24.0 + self.logs.len() as f32 * 20.0);
            c.fill_round_rect(pad, y, cw, lh, r, pal.card);
            for (i, line) in self.logs.iter().enumerate() {
                c.draw_text(line, pad + c.dp(16.0), y + c.dp(12.0 + i as f32 * 20.0), c.dp(12.0), pal.text_secondary, false);
            }
        }
    }

    fn render_wipe(&mut self, c: &mut Canvas, pal: &Palette) {
        let y = self.render_sub_header(c, pal, "清除与格式化");
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let _ = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (
                    IconKind::Wipe,
                    Color::from_rgba8(59, 130, 246, 255),
                    "清除 Dalvik / Cache",
                    "安全清理应用编译缓存，不丢失个人数据",
                    Action::Wipe("Dalvik / Cache".into()),
                ),
                (
                    IconKind::Wipe,
                    Color::from_rgba8(245, 158, 11, 255),
                    "恢复出厂设置（保留内置存储）",
                    "清除 /data 应用数据与 /cache，保留照片与下载",
                    Action::Wipe("恢复出厂设置".into()),
                ),
                (
                    IconKind::Wipe,
                    Color::from_rgba8(239, 68, 68, 255),
                    "格式化 Data（解除加密）",
                    "彻底清空内置存储与加密元数据，需二次确认",
                    Action::Wipe("格式化 Data".into()),
                ),
            ],
        );
    }

    fn render_mount(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend) {
        let y = self.render_sub_header(c, pal, "分区挂载");
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);
        let parts = backend.partitions();
        let row_h = c.dp(68.0);
        c.fill_round_rect(pad, y, cw, row_h * parts.len() as f32, r, pal.card);

        for (i, p) in parts.iter().enumerate() {
            let ry = y + i as f32 * row_h;
            if i > 0 {
                c.fill_round_rect(pad + c.dp(18.0), ry, cw - c.dp(36.0), 1.0, 0.0, pal.divider);
            }
            c.draw_text(&p.name, pad + c.dp(18.0), ry + c.dp(14.0), c.dp(15.5), pal.text_primary, false);
            c.draw_text(
                &format!("{} · {} · {}", p.mount_point, p.fs_type, p.size_label),
                pad + c.dp(18.0),
                ry + c.dp(38.0),
                c.dp(12.0),
                pal.text_secondary,
                false,
            );
            // One UI Switch Pill
            let sw = c.dp(46.0);
            let sh = c.dp(26.0);
            let sx = pad + cw - sw - c.dp(18.0);
            let sy = ry + (row_h - sh) * 0.5;
            let track = if p.mounted { pal.accent } else { pal.switch_off };
            c.fill_round_rect(sx, sy, sw, sh, sh * 0.5, track);
            let knob_x = if p.mounted { sx + sw - sh * 0.5 } else { sx + sh * 0.5 };
            c.fill_circle(knob_x, sy + sh * 0.5, c.dp(10.0), Color::WHITE);
            self.hitboxes.push(HitBox {
                x: pad,
                y: ry,
                w: cw,
                h: row_h,
                action: Action::ToggleMount(p.mount_point.clone()),
            });
        }
    }

    fn render_reboot(&mut self, c: &mut Canvas, pal: &Palette) {
        let y = self.render_sub_header(c, pal, "电源与重启");
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let _ = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (IconKind::Reboot, Color::from_rgba8(52, 184, 101, 255), "重启系统", "正常启动至 YuccaOS", Action::Reboot(RebootTarget::System)),
                (IconKind::Reboot, Color::from_rgba8(59, 130, 246, 255), "重启至 Recovery", "重新进入 Meridian Recovery", Action::Reboot(RebootTarget::Recovery)),
                (IconKind::Reboot, Color::from_rgba8(24, 184, 153, 255), "重启至 Download 模式", "进入 Odin / Brokkr 线刷模式", Action::Reboot(RebootTarget::Download)),
                (IconKind::Reboot, Color::from_rgba8(123, 97, 255, 255), "重启至 Fastbootd", "进入用户态 Fastboot 模式", Action::Reboot(RebootTarget::Fastbootd)),
                (IconKind::Reboot, Color::from_rgba8(239, 83, 80, 255), "关机", "安全关闭设备电源", Action::Reboot(RebootTarget::PowerOff)),
            ],
        );
    }

    fn render_settings(&mut self, c: &mut Canvas, pal: &Palette, _info: &DeviceInfo) {
        let y = self.render_sub_header(c, pal, "外观与设置");
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let mode_sub = if pal.is_dark { "当前：深色模式" } else { "当前：浅色模式（One UI 默认）" };
        let skin_sub = if self.skin == SkinStyle::OneUi {
            "当前：One UI 9"
        } else {
            "当前：OxygenOS"
        };
        let tz_sub = format!("当前：UTC{:+}", self.tz_hours);
        let _ = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (
                    if pal.is_dark { IconKind::Moon } else { IconKind::Sun },
                    Color::from_rgba8(59, 130, 246, 255),
                    "浅色 / 深色模式",
                    mode_sub,
                    Action::ToggleColorMode,
                ),
                (
                    IconKind::Settings,
                    Color::from_rgba8(123, 97, 255, 255),
                    "界面主题风格",
                    skin_sub,
                    Action::ToggleSkinStyle,
                ),
                (
                    IconKind::Info,
                    Color::from_rgba8(24, 184, 153, 255),
                    "状态栏时区",
                    &tz_sub,
                    Action::CycleTimezone,
                ),
            ],
        );
    }
}
