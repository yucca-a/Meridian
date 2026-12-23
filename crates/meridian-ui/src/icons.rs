use crate::canvas::Canvas;
use tiny_skia::{Color, Paint, PathBuilder, Stroke, Transform};

#[derive(Debug, Clone, Copy)]
pub enum IconKind {
    Install,
    Wipe,
    Mount,
    Files,
    Tools,
    Info,
    Phone,
    Shield,
    Reboot,
    Settings,
    Sun,
    Moon,
    Camera,
    Vibrate,
    ChevronRight,
    Back,
    Wifi,
    Lock,
    Check,
    MeridianEmblem,
}

pub fn draw_icon(c: &mut Canvas, kind: IconKind, cx: f32, cy: f32, size: f32, color: Color) {
    let s = size * 0.5;
    let sw = (size * 0.105).max(1.8);
    match kind {
        IconKind::Install => {
            c.stroke_line(cx, cy - s * 0.62, cx, cy + s * 0.24, sw, color);
            c.stroke_line(cx - s * 0.36, cy - s * 0.08, cx, cy + s * 0.28, sw, color);
            c.stroke_line(cx + s * 0.36, cy - s * 0.08, cx, cy + s * 0.28, sw, color);
            c.stroke_line(cx - s * 0.55, cy + s * 0.58, cx + s * 0.55, cy + s * 0.58, sw, color);
        }
        IconKind::Wipe => {
            c.stroke_line(cx - s * 0.52, cy - s * 0.40, cx + s * 0.52, cy - s * 0.40, sw, color);
            c.stroke_line(cx - s * 0.20, cy - s * 0.60, cx + s * 0.20, cy - s * 0.60, sw, color);
            c.stroke_round_rect(cx - s * 0.40, cy - s * 0.30, s * 0.80, s * 0.90, s * 0.16, sw, color);
            c.stroke_line(cx - s * 0.14, cy - s * 0.06, cx - s * 0.14, cy + s * 0.36, sw * 0.85, color);
            c.stroke_line(cx + s * 0.14, cy - s * 0.06, cx + s * 0.14, cy + s * 0.36, sw * 0.85, color);
        }
        IconKind::Mount => {
            // Crisp SD card / storage drive glyph
            let mut pb = PathBuilder::new();
            pb.move_to(cx - s * 0.44, cy - s * 0.62);
            pb.line_to(cx + s * 0.16, cy - s * 0.62);
            pb.line_to(cx + s * 0.46, cy - s * 0.30);
            pb.line_to(cx + s * 0.46, cy + s * 0.62);
            pb.line_to(cx - s * 0.44, cy + s * 0.62);
            pb.close();
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(color);
                paint.anti_alias = true;
                let stroke = Stroke { width: sw, line_join: tiny_skia::LineJoin::Round, ..Stroke::default() };
                c.pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
            c.stroke_line(cx - s * 0.22, cy - s * 0.42, cx - s * 0.22, cy - s * 0.16, sw * 0.85, color);
            c.stroke_line(cx, cy - s * 0.42, cx, cy - s * 0.16, sw * 0.85, color);
        }
        IconKind::Files => {
            c.stroke_round_rect(cx - s * 0.58, cy - s * 0.34, s * 1.16, s * 0.84, s * 0.18, sw, color);
            c.stroke_line(cx - s * 0.48, cy - s * 0.52, cx - s * 0.06, cy - s * 0.52, sw, color);
        }
        IconKind::Tools => {
            // Clean HyperOS 3-line horizontal sliders / tune glyph
            let rows = [(-0.42f32, -0.22f32), (0.0f32, 0.24f32), (0.42f32, -0.10f32)];
            for (dy, kx) in rows {
                let y = cy + s * dy;
                c.stroke_line(cx - s * 0.60, y, cx + s * 0.60, y, sw * 0.9, color);
                c.fill_circle(cx + s * kx, y, sw * 1.05, color);
            }
        }
        IconKind::Info => {
            draw_arc(c, cx, cy, s * 0.62, 0.0, std::f32::consts::TAU, sw, color);
            c.fill_circle(cx, cy - s * 0.24, sw * 0.68, color);
            c.stroke_line(cx, cy - s * 0.02, cx, cy + s * 0.32, sw, color);
        }
        IconKind::Phone => {
            c.stroke_round_rect(cx - s * 0.38, cy - s * 0.64, s * 0.76, s * 1.28, s * 0.18, sw, color);
            c.stroke_line(cx - s * 0.14, cy + s * 0.44, cx + s * 0.14, cy + s * 0.44, sw * 0.85, color);
        }
        IconKind::Shield => {
            // Crisp archive / backup box glyph (top lid + container + center handle)
            c.stroke_round_rect(cx - s * 0.62, cy - s * 0.56, s * 1.24, s * 0.32, s * 0.10, sw, color);
            c.stroke_round_rect(cx - s * 0.50, cy - s * 0.24, s * 1.00, s * 0.80, s * 0.14, sw, color);
            c.stroke_line(cx - s * 0.20, cy + s * 0.06, cx + s * 0.20, cy + s * 0.06, sw * 0.95, color);
        }
        IconKind::Reboot => {
            draw_arc(c, cx, cy, s * 0.54, -0.9, 4.7, sw, color);
            c.stroke_line(cx, cy - s * 0.68, cx, cy - s * 0.12, sw, color);
        }
        IconKind::Settings => {
            // Crisp 8-tooth gear glyph
            draw_arc(c, cx, cy, s * 0.44, 0.0, std::f32::consts::TAU, sw * 1.1, color);
            c.fill_circle(cx, cy, s * 0.15, color);
            for i in 0..8 {
                let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
                let (dx, dy) = (ang.cos(), ang.sin());
                c.stroke_line(cx + dx * s * 0.46, cy + dy * s * 0.46, cx + dx * s * 0.68, cy + dy * s * 0.68, sw * 1.25, color);
            }
        }
        IconKind::Sun => {
            c.fill_circle(cx, cy, s * 0.34, color);
            for i in 0..8 {
                let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
                let (dx, dy) = (ang.cos(), ang.sin());
                c.stroke_line(cx + dx * s * 0.52, cy + dy * s * 0.52, cx + dx * s * 0.74, cy + dy * s * 0.74, sw, color);
            }
        }
        IconKind::Moon => {
            draw_arc(c, cx, cy, s * 0.52, 0.6, 5.1, sw * 1.15, color);
            draw_arc(c, cx + s * 0.22, cy - s * 0.12, s * 0.38, 1.4, 4.4, sw * 0.95, color);
        }
        IconKind::Camera => {
            c.stroke_round_rect(cx - s * 0.62, cy - s * 0.38, s * 1.24, s * 0.84, s * 0.18, sw, color);
            c.stroke_line(cx - s * 0.24, cy - s * 0.54, cx + s * 0.24, cy - s * 0.54, sw, color);
            draw_arc(c, cx, cy + s * 0.04, s * 0.22, 0.0, std::f32::consts::TAU, sw * 0.9, color);
        }
        IconKind::Vibrate => {
            // Crisp vibrating phone glyph (phone rectangle + side vibration waves)
            c.stroke_round_rect(cx - s * 0.26, cy - s * 0.54, s * 0.52, s * 1.08, s * 0.14, sw, color);
            c.stroke_line(cx - s * 0.52, cy - s * 0.32, cx - s * 0.52, cy + s * 0.32, sw * 0.9, color);
            c.stroke_line(cx + s * 0.52, cy - s * 0.32, cx + s * 0.52, cy + s * 0.32, sw * 0.9, color);
            c.stroke_line(cx - s * 0.74, cy - s * 0.16, cx - s * 0.74, cy + s * 0.16, sw * 0.85, color);
            c.stroke_line(cx + s * 0.74, cy - s * 0.16, cx + s * 0.74, cy + s * 0.16, sw * 0.85, color);
        }
        IconKind::ChevronRight => {
            let cw = (size * 0.082).max(1.3);
            c.stroke_line(cx - s * 0.24, cy - s * 0.46, cx + s * 0.26, cy, cw, color);
            c.stroke_line(cx + s * 0.26, cy, cx - s * 0.24, cy + s * 0.46, cw, color);
        }
        IconKind::Back => {
            let bw = (size * 0.068).max(1.4);
            c.stroke_line(cx + s * 0.28, cy - s * 0.56, cx - s * 0.30, cy, bw, color);
            c.stroke_line(cx - s * 0.30, cy, cx + s * 0.28, cy + s * 0.56, bw, color);
        }
        IconKind::Wifi => {
            let base_y = cy + s * 0.46;
            c.fill_circle(cx, base_y, sw * 0.62, color);
            draw_arc(c, cx, base_y, s * 0.42, -std::f32::consts::FRAC_PI_4 * 3.0, -std::f32::consts::FRAC_PI_4, sw * 0.92, color);
            draw_arc(c, cx, base_y, s * 0.78, -std::f32::consts::FRAC_PI_4 * 3.0, -std::f32::consts::FRAC_PI_4, sw * 0.92, color);
            draw_arc(c, cx, base_y, s * 1.14, -std::f32::consts::FRAC_PI_4 * 3.0, -std::f32::consts::FRAC_PI_4, sw * 0.92, color);
        }
        IconKind::Lock => {
            // Crisp solid filled padlock body + shackle arc
            c.fill_round_rect(cx - s * 0.42, cy - s * 0.06, s * 0.84, s * 0.66, s * 0.18, color);
            draw_arc(c, cx, cy - s * 0.06, s * 0.28, std::f32::consts::PI, std::f32::consts::TAU, sw * 1.05, color);
        }
        IconKind::Check => {
            let cw = (size * 0.13).max(1.8);
            c.stroke_line(cx - s * 0.44, cy + s * 0.04, cx - s * 0.10, cy + s * 0.38, cw, color);
            c.stroke_line(cx - s * 0.10, cy + s * 0.38, cx + s * 0.46, cy - s * 0.34, cw, color);
        }
        IconKind::MeridianEmblem => {
            draw_arc(c, cx, cy, s * 0.86, 0.0, std::f32::consts::TAU, sw * 0.85, Color::from_rgba8(3, 129, 254, 70));
            c.stroke_line(cx, cy - s * 0.94, cx, cy + s * 0.94, sw * 0.9, color);
            c.stroke_line(cx - s * 0.62, cy, cx + s * 0.62, cy, sw * 0.65, Color::from_rgba8(140, 150, 168, 130));
            c.fill_circle(cx, cy - s * 0.34, s * 0.22, color);
            c.fill_circle(cx, cy - s * 0.34, s * 0.10, Color::WHITE);
        }
    }
}

fn draw_arc(c: &mut Canvas, cx: f32, cy: f32, r: f32, start: f32, end: f32, width: f32, color: Color) {
    let steps = 28;
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let t = start + (end - start) * (i as f32 / steps as f32);
        let x = cx + t.cos() * r;
        let y = cy + t.sin() * r;
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    let Some(path) = pb.finish() else { return };
    let mut paint = Paint::default();
    paint.set_color(color);
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        line_cap: tiny_skia::LineCap::Round,
        ..Stroke::default()
    };
    c.pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}
