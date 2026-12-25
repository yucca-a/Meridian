use ab_glyph::{Font, FontArc, FontVec, PxScale, ScaleFont};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

pub struct CachedGlyph {
    pub width: i32,
    pub height: i32,
    pub min_x: i32,
    pub min_y: i32,
    pub alpha: Vec<u8>,
}

pub struct FontPack {
    pub regular: FontArc,
    pub bold: FontArc,
    pub cache: RefCell<HashMap<(u16, u16, bool), CachedGlyph>>,
}

fn load_font_bytes(bytes: Vec<u8>) -> anyhow::Result<FontArc> {
    if let Ok(fv) = FontVec::try_from_vec_and_index(bytes.clone(), 0) {
        return Ok(FontArc::new(fv));
    }
    Ok(FontArc::try_from_vec(bytes)?)
}

impl FontPack {
    pub fn load_system_or_path(override_path: Option<&Path>) -> anyhow::Result<Self> {
        let regular_candidates: Vec<&str> = vec![
            "/res/fonts/meridian.ttf",
            "/res/fonts/meridian.ttc",
            "/system/fonts/NotoSansCJK-Regular.ttc",
            "/twres/fonts/DroidSansFallback.ttf",
            "/mnt/c/Windows/Fonts/msyh.ttc",
            "/mnt/c/Windows/Fonts/Deng.ttf",
            "/mnt/c/Windows/Fonts/NotoSansSC-VF.ttf",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ];
        let bold_candidates: Vec<&str> = vec![
            "/res/fonts/meridian-bold.ttf",
            "/res/fonts/meridian.ttf",
            "/res/fonts/meridian.ttc",
            "/mnt/c/Windows/Fonts/msyhbd.ttc",
            "/mnt/c/Windows/Fonts/Dengb.ttf",
            "/mnt/c/Windows/Fonts/NotoSansSC-VF.ttf",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        ];

        let reg_bytes = if let Some(p) = override_path {
            std::fs::read(p)?
        } else {
            let mut found = None;
            for p in &regular_candidates {
                if Path::new(p).is_file() {
                    if let Ok(b) = std::fs::read(p) {
                        found = Some(b);
                        break;
                    }
                }
            }
            found.ok_or_else(|| anyhow::anyhow!("No readable TTF/OTF/TTC font found on system"))?
        };
        let regular = load_font_bytes(reg_bytes)?;

        let mut bold = regular.clone();
        for p in &bold_candidates {
            if Path::new(p).is_file() {
                if let Ok(b) = std::fs::read(p) {
                    if let Ok(f) = load_font_bytes(b) {
                        bold = f;
                        break;
                    }
                }
            }
        }
        Ok(Self {
            regular,
            bold,
            cache: RefCell::new(HashMap::with_capacity(512)),
        })
    }
}

/// Compute responsive pixels-per-dp density scale.
/// - Standard phones (`h / w >= 2.0`, e.g. 1080×2316, 1440×3088, 1200×2608, Fold6 cover 968×2376):
///   returns exact `width / 360.0` (100% pixel-identical to existing candybar phone layouts).
/// - Unfolded foldables & landscape tablets (e.g. Galaxy Z Fold6 inner 2160×1856 or 1856×2160):
///   clamps by `height / 720.0` so logical viewport height stays `>= 720 dp`, preventing
///   oversized UI and bottom-clipped Quick Panel / keyboards / modals.
#[inline]
pub fn dp_scale_for(width: f32, height: f32) -> f32 {
    let by_w = width / 360.0;
    let by_h = height / 720.0;
    by_w.min(by_h).max(1.0)
}

pub struct Canvas<'a> {
    pub pixmap: &'a mut Pixmap,
    pub fonts: &'a FontPack,
    pub scale: f32, // pixels per dp
}

impl<'a> Canvas<'a> {
    pub fn new(pixmap: &'a mut Pixmap, fonts: &'a FontPack) -> Self {
        let scale = dp_scale_for(pixmap.width() as f32, pixmap.height() as f32);
        Self { pixmap, fonts, scale }
    }

    /// Construct a Canvas with an explicit pixels-per-dp `scale` (used for offscreen sheets
    /// whose pixmap height is smaller than the full display height, e.g. Quick Panel).
    pub fn with_scale(pixmap: &'a mut Pixmap, fonts: &'a FontPack, scale: f32) -> Self {
        Self { pixmap, fonts, scale: scale.max(1.0) }
    }

    #[inline]
    pub fn dp(&self, v: f32) -> f32 {
        v * self.scale
    }

    pub fn clear(&mut self, color: Color) {
        self.pixmap.fill(color);
    }

    pub fn fill_round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
        let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
        let Some(path) = rounded_rect_path(x, y, w, h, r) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        self.pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    /// HyperOS / Miuix continuous-curvature squircle (smooth rounded corner).
    pub fn fill_squircle(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
        let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
        let Some(path) = squircle_rect_path(x, y, w, h, r) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        self.pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    pub fn stroke_squircle(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, color: Color) {
        let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
        let Some(path) = squircle_rect_path(x, y, w, h, r) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke { width, ..Stroke::default() };
        self.pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    /// Filled rectangle with independent top and bottom corner radii (for selected first/last rows inside a card).
    pub fn fill_card_row(&mut self, x: f32, y: f32, w: f32, h: f32, r_top: f32, r_bot: f32, color: Color) {
        let rt = r_top.min(w * 0.5).min(h * 0.5).max(0.0);
        let rb = r_bot.min(w * 0.5).min(h * 0.5).max(0.0);
        let st = (rt * 1.12).min(w * 0.5).min(h * 0.5);
        let sb = (rb * 1.12).min(w * 0.5).min(h * 0.5);
        let ct = st * 0.54;
        let cb = sb * 0.54;
        let mut pb = PathBuilder::new();
        pb.move_to(x + st, y);
        pb.line_to(x + w - st, y);
        if st > 0.5 {
            pb.cubic_to(x + w - ct, y, x + w, y + ct, x + w, y + st);
        }
        pb.line_to(x + w, y + h - sb);
        if sb > 0.5 {
            pb.cubic_to(x + w, y + h - cb, x + w - cb, y + h, x + w - sb, y + h);
        }
        pb.line_to(x + sb, y + h);
        if sb > 0.5 {
            pb.cubic_to(x + cb, y + h, x, y + h - cb, x, y + h - sb);
        }
        pb.line_to(x, y + st);
        if st > 0.5 {
            pb.cubic_to(x, y + ct, x + ct, y, x + st, y);
        }
        pb.close();
        let Some(path) = pb.finish() else { return };
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        self.pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    /// Vertical linear-gradient filled squircle (used for HyperOS theme preview cards).
    pub fn fill_squircle_vgrad(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, top: Color, bottom: Color) {
        let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
        let Some(path) = squircle_rect_path(x, y, w, h, r) else {
            return;
        };
        let Some(shader) = tiny_skia::LinearGradient::new(
            tiny_skia::Point::from_xy(x, y),
            tiny_skia::Point::from_xy(x, y + h),
            vec![
                tiny_skia::GradientStop::new(0.0, top),
                tiny_skia::GradientStop::new(1.0, bottom),
            ],
            tiny_skia::SpreadMode::Pad,
            Transform::identity(),
        ) else {
            return;
        };
        let mut paint = Paint::default();
        paint.shader = shader;
        paint.anti_alias = true;
        self.pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    pub fn stroke_round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, color: Color) {
        let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
        let Some(path) = rounded_rect_path(x, y, w, h, r) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke { width, ..Stroke::default() };
        self.pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: Color) {
        let Some(path) = PathBuilder::from_circle(cx, cy, r) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        self.pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    pub fn stroke_line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: Color) {
        let mut pb = PathBuilder::new();
        pb.move_to(x1, y1);
        pb.line_to(x2, y2);
        let Some(path) = pb.finish() else { return };
        let mut paint = Paint::default();
        paint.set_color(color);
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            line_cap: tiny_skia::LineCap::Round,
            line_join: tiny_skia::LineJoin::Round,
            ..Stroke::default()
        };
        self.pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }

    pub fn measure_text(&self, text: &str, size_px: f32, bold: bool) -> f32 {
        let font = if bold { &self.fonts.bold } else { &self.fonts.regular };
        let scaled = font.as_scaled(PxScale::from(size_px));
        let mut width = 0.0f32;
        let mut prev = None;
        for ch in text.chars() {
            let gid = scaled.glyph_id(ch);
            if let Some(p) = prev {
                width += scaled.kern(p, gid);
            }
            width += scaled.h_advance(gid);
            prev = Some(gid);
        }
        width
    }

    pub fn draw_text(&mut self, text: &str, x: f32, y_top: f32, size_px: f32, color: Color, bold: bool) {
        let font = if bold { &self.fonts.bold } else { &self.fonts.regular };
        let scaled = font.as_scaled(PxScale::from(size_px));
        let baseline = y_top + scaled.ascent();

        let pw = self.pixmap.width() as i32;
        let ph = self.pixmap.height() as i32;
        let pixels = self.pixmap.data_mut();

        let cr = (color.red() * 255.0) as u32;
        let cg = (color.green() * 255.0) as u32;
        let cb = (color.blue() * 255.0) as u32;
        let ca = (color.alpha() * 255.0) as u32;
        let size_key = (size_px * 2.0).round() as u16;

        let mut cache = self.fonts.cache.borrow_mut();
        if cache.len() > 2048 {
            cache.clear();
        }

        let mut cursor_x = x;
        let mut prev = None;
        for ch in text.chars() {
            let gid = scaled.glyph_id(ch);
            if let Some(p) = prev {
                cursor_x += scaled.kern(p, gid);
            }
            let key = (gid.0, size_key, bold);
            let entry = cache.entry(key).or_insert_with(|| {
                let glyph = gid.with_scale_and_position(
                    PxScale::from(size_px),
                    ab_glyph::point(0.0, 0.0),
                );
                if let Some(outlined) = font.outline_glyph(glyph) {
                    let b = outlined.px_bounds();
                    let w = (b.width().ceil() as i32).max(1);
                    let h = (b.height().ceil() as i32).max(1);
                    let mut alpha = vec![0u8; (w * h) as usize];
                    outlined.draw(|gx, gy, cov| {
                        let idx = (gy as i32 * w + gx as i32) as usize;
                        if idx < alpha.len() {
                            alpha[idx] = (cov.clamp(0.0, 1.0) * 255.0) as u8;
                        }
                    });
                    CachedGlyph {
                        width: w,
                        height: h,
                        min_x: b.min.x.floor() as i32,
                        min_y: b.min.y.floor() as i32,
                        alpha,
                    }
                } else {
                    CachedGlyph {
                        width: 0,
                        height: 0,
                        min_x: 0,
                        min_y: 0,
                        alpha: Vec::new(),
                    }
                }
            });

            if entry.width > 0 && entry.height > 0 {
                let ox = cursor_x.round() as i32 + entry.min_x;
                let oy = baseline.round() as i32 + entry.min_y;
                for gy in 0..entry.height {
                    let py = oy + gy;
                    if py < 0 || py >= ph {
                        continue;
                    }
                    let row_off = (gy * entry.width) as usize;
                    let dst_row = (py * pw) as usize;
                    for gx in 0..entry.width {
                        let cov = entry.alpha[row_off + gx as usize] as u32;
                        if cov == 0 {
                            continue;
                        }
                        let px = ox + gx;
                        if px < 0 || px >= pw {
                            continue;
                        }
                        let a = (cov * ca) >> 8;
                        if a == 0 {
                            continue;
                        }
                        let inv = 255 - a;
                        let idx = (dst_row + px as usize) * 4;
                        pixels[idx] = ((cr * a + pixels[idx] as u32 * inv) >> 8) as u8;
                        pixels[idx + 1] = ((cg * a + pixels[idx + 1] as u32 * inv) >> 8) as u8;
                        pixels[idx + 2] = ((cb * a + pixels[idx + 2] as u32 * inv) >> 8) as u8;
                        pixels[idx + 3] = 255;
                    }
                }
            }
            cursor_x += scaled.h_advance(gid);
            prev = Some(gid);
        }
    }

    pub fn draw_text_centered(&mut self, text: &str, cx: f32, y_top: f32, size_px: f32, color: Color, bold: bool) {
        let w = self.measure_text(text, size_px, bold);
        self.draw_text(text, cx - w * 0.5, y_top, size_px, color, bold);
    }

    pub fn draw_text_right(&mut self, text: &str, x_right: f32, y_top: f32, size_px: f32, color: Color, bold: bool) {
        let w = self.measure_text(text, size_px, bold);
        self.draw_text(text, x_right - w, y_top, size_px, color, bold);
    }

    /// Wrap a single text line to fit within `max_width_px` using exact glyph advances.
    pub fn wrap_text(&self, text: &str, max_width_px: f32, size_px: f32, bold: bool) -> Vec<String> {
        if text.is_empty() || max_width_px <= size_px {
            return vec![text.to_string()];
        }
        let font = if bold { &self.fonts.bold } else { &self.fonts.regular };
        let scaled = font.as_scaled(PxScale::from(size_px));
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut cur_w = 0.0f32;
        let mut prev = None;
        for ch in text.chars() {
            let gid = scaled.glyph_id(ch);
            let kern = prev.map(|p| scaled.kern(p, gid)).unwrap_or(0.0);
            let adv = scaled.h_advance(gid);
            if !cur.is_empty() && cur_w + kern + adv > max_width_px {
                out.push(std::mem::take(&mut cur));
                cur_w = adv;
                cur.push(ch);
                prev = Some(gid);
            } else {
                cur.push(ch);
                cur_w += kern + adv;
                prev = Some(gid);
            }
        }
        if !cur.is_empty() || out.is_empty() {
            out.push(cur);
        }
        out
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    let k = 0.55228475 * r;
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

/// G2-like smooth superellipse squircle path (crisp HyperOS / Miuix continuous curvature).
fn squircle_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if r <= 0.5 {
        return rounded_rect_path(x, y, w, h, r);
    }
    let s = (r * 1.12).min(w * 0.5).min(h * 0.5);
    let c = s * 0.54;
    let mut pb = PathBuilder::new();
    pb.move_to(x + s, y);
    pb.line_to(x + w - s, y);
    pb.cubic_to(x + w - c, y, x + w, y + c, x + w, y + s);
    pb.line_to(x + w, y + h - s);
    pb.cubic_to(x + w, y + h - c, x + w - c, y + h, x + w - s, y + h);
    pb.line_to(x + s, y + h);
    pb.cubic_to(x + c, y + h, x, y + h - c, x, y + h - s);
    pb.line_to(x, y + s);
    pb.cubic_to(x, y + c, x + c, y, x + s, y);
    pb.close();
    pb.finish()
}
