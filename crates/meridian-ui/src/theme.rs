use tiny_skia::Color;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkinStyle {
    OneUi,
    OxygenOs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg: Color,
    pub card: Color,
    pub card_alt: Color,
    pub divider: Color,
    pub accent: Color,
    pub accent_soft: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub switch_off: Color,
    pub card_radius_dp: f32,
    pub is_dark: bool,
}

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color::from_rgba8(r, g, b, a)
}

impl Palette {
    pub fn resolve(skin: SkinStyle, mode: ColorMode) -> Self {
        match (skin, mode) {
            (SkinStyle::OneUi, ColorMode::Dark) => Self {
                bg: rgba(1, 1, 1, 255),
                card: rgba(23, 23, 26, 255),
                card_alt: rgba(36, 36, 41, 255),
                divider: rgba(46, 46, 52, 255),
                accent: rgba(62, 145, 255, 255),       // One UI 9 Dark Blue
                accent_soft: rgba(62, 145, 255, 38),
                text_primary: rgba(250, 250, 252, 255),
                text_secondary: rgba(154, 154, 163, 255),
                text_muted: rgba(102, 102, 112, 255),
                success: rgba(45, 204, 112, 255),
                warning: rgba(245, 165, 36, 255),
                danger: rgba(247, 85, 85, 255),
                switch_off: rgba(74, 74, 82, 255),
                card_radius_dp: 26.0,
                is_dark: true,
            },
            (SkinStyle::OneUi, ColorMode::Light) => Self {
                bg: rgba(246, 246, 248, 255),          // One UI 9 Soft Gray
                card: rgba(255, 255, 255, 255),
                card_alt: rgba(238, 238, 242, 255),
                divider: rgba(230, 230, 235, 255),
                accent: rgba(3, 129, 254, 255),        // One UI Official Blue #0381FE
                accent_soft: rgba(3, 129, 254, 28),
                text_primary: rgba(1, 1, 2, 255),
                text_secondary: rgba(99, 99, 108, 255),
                text_muted: rgba(142, 142, 152, 255),
                success: rgba(22, 163, 74, 255),
                warning: rgba(217, 119, 6, 255),
                danger: rgba(220, 38, 38, 255),
                switch_off: rgba(196, 196, 204, 255),
                card_radius_dp: 26.0,
                is_dark: false,
            },
            (SkinStyle::OxygenOs, ColorMode::Dark) => Self {
                bg: rgba(0, 0, 0, 255),
                card: rgba(22, 22, 24, 255),
                card_alt: rgba(34, 34, 38, 255),
                divider: rgba(44, 44, 48, 255),
                accent: rgba(240, 24, 60, 255),        // OnePlus Red
                accent_soft: rgba(240, 24, 60, 38),
                text_primary: rgba(250, 250, 250, 255),
                text_secondary: rgba(155, 155, 162, 255),
                text_muted: rgba(102, 102, 108, 255),
                success: rgba(45, 204, 112, 255),
                warning: rgba(245, 165, 36, 255),
                danger: rgba(247, 85, 85, 255),
                switch_off: rgba(74, 74, 82, 255),
                card_radius_dp: 18.0,
                is_dark: true,
            },
            (SkinStyle::OxygenOs, ColorMode::Light) => Self {
                bg: rgba(245, 245, 247, 255),
                card: rgba(255, 255, 255, 255),
                card_alt: rgba(235, 235, 239, 255),
                divider: rgba(228, 228, 232, 255),
                accent: rgba(235, 0, 40, 255),
                accent_soft: rgba(235, 0, 40, 26),
                text_primary: rgba(15, 15, 18, 255),
                text_secondary: rgba(100, 100, 108, 255),
                text_muted: rgba(145, 145, 152, 255),
                success: rgba(22, 163, 74, 255),
                warning: rgba(217, 119, 6, 255),
                danger: rgba(220, 38, 38, 255),
                switch_off: rgba(196, 196, 204, 255),
                card_radius_dp: 18.0,
                is_dark: false,
            },
        }
    }
}
