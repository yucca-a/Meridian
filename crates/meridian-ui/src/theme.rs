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
                bg: rgba(0, 0, 0, 255),                 // #000000 Pure OLED True Black (HyperOS Dark)
                card: rgba(28, 28, 28, 255),            // #1C1C1C flat dark charcoal (zero border/shadow)
                card_alt: rgba(46, 46, 46, 255),        // #2E2E2E capsule slider track / secondary fill
                divider: rgba(46, 46, 46, 255),         // unused inside HyperOS grouped cards
                accent: rgba(84, 136, 248, 255),        // #5488F8 authentic HyperOS Dark Blue
                accent_soft: rgba(84, 136, 248, 36),
                text_primary: rgba(251, 251, 251, 255), // #FBFBFB crisp HyperOS dark primary
                text_secondary: rgba(141, 141, 141, 255), // #8D8D8D HyperOS dark summary / values
                text_muted: rgba(86, 86, 86, 255),      // #565656 feather-thin dark chevron
                success: rgba(29, 205, 58, 255),        // #1DCD3A HyperOS charging battery green
                warning: rgba(255, 146, 46, 255),       // #FF922E HyperOS warm orange
                danger: rgba(242, 83, 75, 255),         // #F2534B HyperOS coral red
                switch_off: rgba(58, 58, 60, 255),      // #3A3A3C HyperOS dark switch track off
                card_radius_dp: 14.5,                   // crisp 14.5dp (16.2dp smooth shoulder) HyperOS card
                is_dark: true,
            },
            (SkinStyle::HyperOs, ColorMode::Light) => Self {
                bg: rgba(243, 243, 243, 255),           // #F3F3F3 authentic HyperOS Light canvas
                card: rgba(255, 255, 255, 255),         // #FFFFFF pure white flat card (zero shadow)
                card_alt: rgba(229, 229, 229, 255),     // #E5E5E5 search pill / slider track
                divider: rgba(230, 230, 230, 255),      // unused inside HyperOS grouped cards
                accent: rgba(74, 128, 247, 255),        // #4A80F7 authentic HyperOS Light Blue
                accent_soft: rgba(74, 128, 247, 28),
                text_primary: rgba(0, 0, 0, 255),       // #000000 pure HyperOS black
                text_secondary: rgba(96, 96, 96, 255),  // #606060 crisp readable HyperOS light subtitle
                text_muted: rgba(163, 163, 163, 255),   // #A3A3A3 feather-thin light chevron
                success: rgba(29, 205, 58, 255),        // #1DCD3A HyperOS charging battery green
                warning: rgba(255, 146, 46, 255),       // #FF922E HyperOS warm orange
                danger: rgba(242, 83, 75, 255),         // #F2534B HyperOS coral red
                switch_off: rgba(224, 224, 224, 255),   // #E0E0E0 HyperOS light switch track off
                card_radius_dp: 14.5,                   // crisp 14.5dp (16.2dp smooth shoulder) HyperOS card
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
