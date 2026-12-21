use ab_glyph::{Font, FontArc, FontVec, PxScale, ScaleFont};
use std::path::Path;
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

pub struct FontPack {
    pub regular: FontArc,
    pub bold: FontArc,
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
            "/mnt/c/Windows/Fonts/NotoSansSC-VF.ttf",
            "/mnt/c/Windows/Fonts/Deng.ttf",
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ];
        let bold_candidates: Vec<&str> = vec![
            "/res/fonts/meridian-bold.ttf",
            "/res/fonts/meridian.ttf",
            "/res/fonts/meridian.ttc",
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
        Ok(Self { regular, bold })
    }
}

pub struct Canvas<'a> {
    pub pixmap: &'a mut Pixmap,
    pub fonts: &'a FontPack,
    pub scale: f32, // pixels per dp (width / 360.0)
}

impl<'a> Canvas<'a> {
    pub fn new(pixmap: &'a mut Pixmap, fonts: &'a FontPack) -> Self {
        let scale = pixmap.width() as f32 / 360.0;
        Self { pixmap, fonts, scale }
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

        let cr = (color.red() * 255.0) as f32;
        let cg = (color.green() * 255.0) as f32;
        let cb = (color.blue() * 255.0) as f32;
        let ca = color.alpha();

        let mut cursor_x = x;
        let mut prev = None;
        for ch in text.chars() {
            let gid = scaled.glyph_id(ch);
            if let Some(p) = prev {
                cursor_x += scaled.kern(p, gid);
            }
            let glyph = gid.with_scale_and_position(
                PxScale::from(size_px),
                ab_glyph::point(cursor_x, baseline),
            );
            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                outlined.draw(|gx, gy, cov| {
                    let alpha = (cov * ca).clamp(0.0, 1.0);
                    if alpha <= 0.002 {
                        return;
                    }
                    let px = bounds.min.x as i32 + gx as i32;
                    let py = bounds.min.y as i32 + gy as i32;
                    if px < 0 || py < 0 || px >= pw || py >= ph {
                        return;
                    }
                    let idx = ((py * pw + px) * 4) as usize;
                    // Premultiplied RGBA8 alpha blend
                    let inv = 1.0 - alpha;
                    let dst_r = pixels[idx] as f32;
                    let dst_g = pixels[idx + 1] as f32;
                    let dst_b = pixels[idx + 2] as f32;
                    let dst_a = pixels[idx + 3] as f32 / 255.0;
                    let out_r = (cr * alpha + dst_r * inv).clamp(0.0, 255.0);
                    let out_g = (cg * alpha + dst_g * inv).clamp(0.0, 255.0);
                    let out_b = (cb * alpha + dst_b * inv).clamp(0.0, 255.0);
                    let out_a = ((alpha + dst_a * inv) * 255.0).clamp(0.0, 255.0);
                    pixels[idx] = out_r as u8;
                    pixels[idx + 1] = out_g as u8;
                    pixels[idx + 2] = out_b as u8;
                    pixels[idx + 3] = out_a as u8;
                });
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
