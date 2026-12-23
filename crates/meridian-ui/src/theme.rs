use tiny_skia::Color;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkinStyle {
    OneUi,
    HyperOs,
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
                bg: rgba(0, 0, 0, 255),                 // True AMOLED Black
                card: rgba(23, 23, 26, 255),            // #17171A sesl dark surface
                card_alt: rgba(37, 37, 40, 255),        // #252528 sesl floating surface
                divider: rgba(58, 58, 61, 255),         // #3A3A3D sesl_list_divider_dark
                accent: rgba(56, 122, 255, 255),        // #387AFF authentic One UI blue
                accent_soft: rgba(56, 122, 255, 36),
                text_primary: rgba(250, 250, 255, 255), // #FAFAFF sesl_text1_dark
                text_secondary: rgba(183, 183, 187, 255), // #B7B7BB sesl_text4_dark
                text_muted: rgba(153, 153, 158, 255),   // #99999E sesl_list_subheader_dark
                success: rgba(129, 201, 149, 255),
                warning: rgba(253, 214, 99, 255),
                danger: rgba(242, 139, 130, 255),
                switch_off: rgba(99, 99, 104, 255),     // #636368 sesl_switch_track_off_dark
                card_radius_dp: 26.0,                   // sesl_rounded_corner_radius (SecSettings.apk)
                is_dark: true,
            },
            (SkinStyle::OneUi, ColorMode::Light) => Self {
                bg: rgba(246, 246, 248, 255),           // #F6F6F8 One UI 9 Settings canvas
                card: rgba(255, 255, 255, 255),         // #FFFFFF grouped card
                card_alt: rgba(229, 231, 235, 255),     // #E5E7EB One UI 9 master bar / tonal surface
                divider: rgba(230, 230, 234, 255),      // #E6E6EA hairline divider
                accent: rgba(47, 120, 240, 255),        // #2F78F0 authentic Samsung One UI 9 blue
                accent_soft: rgba(47, 120, 240, 26),
                text_primary: rgba(17, 17, 17, 255),    // #111111 One UI 9 primary text
                text_secondary: rgba(118, 118, 122, 255), // #76767A One UI 9 secondary text
                text_muted: rgba(118, 118, 122, 255),   // #76767A One UI 9 section subheader
                success: rgba(40, 184, 106, 255),       // #28B86A Samsung green (+)
                warning: rgba(137, 89, 0, 255),
                danger: rgba(187, 51, 34, 255),
                switch_off: rgba(153, 153, 157, 255),   // #99999D sesl_switch_track_off
                card_radius_dp: 26.0,                   // 26dp One UI 9 card radius
                is_dark: false,
            },
            (SkinStyle::HyperOs, ColorMode::Dark) => Self {
                bg: rgba(0, 0, 0, 255),                 // True AMOLED Black (HyperOS Dark)
                card: rgba(31, 31, 31, 255),            // #1F1F1F Miuix dark surfaceContainer
                card_alt: rgba(44, 44, 44, 255),        // #2C2C2C Miuix dark secondary surface
                divider: rgba(51, 51, 51, 255),         // #333333 Miuix dark hairline
                accent: rgba(39, 122, 247, 255),        // #277AF7 authentic HyperOS Dark Blue
                accent_soft: rgba(39, 122, 247, 40),
                text_primary: rgba(242, 242, 242, 255), // #F2F2F2 HyperOS dark primary
                text_secondary: rgba(153, 153, 153, 255), // #999999 HyperOS dark summary
                text_muted: rgba(112, 112, 112, 255),   // #707070 HyperOS dark muted
                success: rgba(52, 199, 89, 255),
                warning: rgba(255, 179, 64, 255),
                danger: rgba(255, 69, 58, 255),
                switch_off: rgba(68, 68, 68, 255),      // #444444 HyperOS dark switch track off
                card_radius_dp: 16.0,                   // 16dp Miuix CardDefaults squircle radius
                is_dark: true,
            },
            (SkinStyle::HyperOs, ColorMode::Light) => Self {
                bg: rgba(247, 247, 247, 255),           // #F7F7F7 authentic HyperOS Light canvas
                card: rgba(255, 255, 255, 255),         // #FFFFFF pure white squircle card
                card_alt: rgba(239, 239, 239, 255),     // #EFEFEF Miuix light secondary surface
                divider: rgba(230, 230, 230, 255),      // #E6E6E6 Miuix light hairline
                accent: rgba(52, 130, 255, 255),        // #3482FF authentic HyperOS Light Blue
                accent_soft: rgba(52, 130, 255, 28),
                text_primary: rgba(0, 0, 0, 255),       // #000000 crisp HyperOS primary text
                text_secondary: rgba(102, 102, 102, 255), // #666666 HyperOS summary text
                text_muted: rgba(153, 153, 153, 255),   // #999999 HyperOS muted caption
                success: rgba(40, 188, 92, 255),
                warning: rgba(224, 134, 0, 255),
                danger: rgba(230, 57, 46, 255),
                switch_off: rgba(224, 224, 224, 255),   // #E0E0E0 HyperOS light switch track off
                card_radius_dp: 16.0,                   // 16dp Miuix CardDefaults squircle radius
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
