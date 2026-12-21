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
            c.stroke_round_rect(cx - s * 0.58, cy - s * 0.50, s * 1.16, s * 0.42, s * 0.16, sw, color);
            c.stroke_round_rect(cx - s * 0.58, cy + s * 0.10, s * 1.16, s * 0.42, s * 0.16, sw, color);
            c.fill_circle(cx + s * 0.30, cy - s * 0.29, sw * 0.65, color);
            c.fill_circle(cx + s * 0.30, cy + s * 0.31, sw * 0.65, color);
        }
        IconKind::Files => {
            c.stroke_round_rect(cx - s * 0.58, cy - s * 0.34, s * 1.16, s * 0.84, s * 0.18, sw, color);
            c.stroke_line(cx - s * 0.48, cy - s * 0.52, cx - s * 0.06, cy - s * 0.52, sw, color);
        }
        IconKind::Tools => {
            // Terminal prompt `>_` inside rounded frame
            c.stroke_round_rect(cx - s * 0.60, cy - s * 0.48, s * 1.20, s * 0.96, s * 0.20, sw, color);
            c.stroke_line(cx - s * 0.30, cy - s * 0.18, cx - s * 0.08, cy, sw, color);
            c.stroke_line(cx - s * 0.08, cy, cx - s * 0.30, cy + s * 0.18, sw, color);
            c.stroke_line(cx + s * 0.06, cy + s * 0.18, cx + s * 0.34, cy + s * 0.18, sw, color);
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
            c.stroke_round_rect(cx - s * 0.48, cy - s * 0.54, s * 0.96, s * 1.04, s * 0.24, sw, color);
            c.stroke_line(cx - s * 0.18, cy + s * 0.02, cx - s * 0.02, cy + s * 0.18, sw, color);
            c.stroke_line(cx - s * 0.02, cy + s * 0.18, cx + s * 0.24, cy - s * 0.14, sw, color);
        }
        IconKind::Reboot => {
            draw_arc(c, cx, cy, s * 0.54, -0.9, 4.7, sw, color);
            c.stroke_line(cx, cy - s * 0.68, cx, cy - s * 0.12, sw, color);
        }
        IconKind::Settings => {
            draw_arc(c, cx, cy, s * 0.52, 0.0, std::f32::consts::TAU, sw, color);
            c.fill_circle(cx, cy, s * 0.19, color);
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
            // Sound/haptic vertical bars
            c.stroke_line(cx, cy - s * 0.56, cx, cy + s * 0.56, sw * 1.1, color);
            c.stroke_line(cx - s * 0.36, cy - s * 0.30, cx - s * 0.36, cy + s * 0.30, sw * 1.1, color);
            c.stroke_line(cx + s * 0.36, cy - s * 0.30, cx + s * 0.36, cy + s * 0.30, sw * 1.1, color);
            c.stroke_line(cx - s * 0.68, cy - s * 0.12, cx - s * 0.68, cy + s * 0.12, sw, color);
            c.stroke_line(cx + s * 0.68, cy - s * 0.12, cx + s * 0.68, cy + s * 0.12, sw, color);
        }
        IconKind::ChevronRight => {
            c.stroke_line(cx - s * 0.20, cy - s * 0.38, cx + s * 0.22, cy, sw, color);
            c.stroke_line(cx + s * 0.22, cy, cx - s * 0.20, cy + s * 0.38, sw, color);
        }
        IconKind::Back => {
            c.stroke_line(cx + s * 0.22, cy - s * 0.44, cx - s * 0.24, cy, sw * 1.1, color);
            c.stroke_line(cx - s * 0.24, cy, cx + s * 0.22, cy + s * 0.44, sw * 1.1, color);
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
