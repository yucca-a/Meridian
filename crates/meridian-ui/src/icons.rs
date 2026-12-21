use crate::canvas::Canvas;
use tiny_skia::{Color, PathBuilder, Paint, Stroke, Transform};

#[derive(Debug, Clone, Copy)]
pub enum IconKind {
    Install,
    Wipe,
    Mount,
    Files,
    Reboot,
    Settings,
    Sun,
    Moon,
    ChevronRight,
    Back,
    MeridianEmblem,
}

pub fn draw_icon(c: &mut Canvas, kind: IconKind, cx: f32, cy: f32, size: f32, color: Color) {
    let s = size * 0.5;
    let sw = (size * 0.095).max(1.8);
    match kind {
        IconKind::Install => {
            // Downward arrow into tray
            c.stroke_line(cx, cy - s * 0.65, cx, cy + s * 0.25, sw, color);
            c.stroke_line(cx - s * 0.38, cy - s * 0.08, cx, cy + s * 0.30, sw, color);
            c.stroke_line(cx + s * 0.38, cy - s * 0.08, cx, cy + s * 0.30, sw, color);
            c.stroke_line(cx - s * 0.58, cy + s * 0.62, cx + s * 0.58, cy + s * 0.62, sw, color);
        }
        IconKind::Wipe => {
            // Clean trash/erase silhouette
            c.stroke_line(cx - s * 0.55, cy - s * 0.42, cx + s * 0.55, cy - s * 0.42, sw, color);
            c.stroke_line(cx - s * 0.22, cy - s * 0.62, cx + s * 0.22, cy - s * 0.62, sw, color);
            c.stroke_round_rect(cx - s * 0.42, cy - s * 0.32, s * 0.84, s * 0.96, s * 0.16, sw, color);
            c.stroke_line(cx - s * 0.14, cy - s * 0.08, cx - s * 0.14, cy + s * 0.38, sw * 0.85, color);
            c.stroke_line(cx + s * 0.14, cy - s * 0.08, cx + s * 0.14, cy + s * 0.38, sw * 0.85, color);
        }
        IconKind::Mount => {
            // Stacked drive layers
            c.stroke_round_rect(cx - s * 0.62, cy - s * 0.52, s * 1.24, s * 0.44, s * 0.16, sw, color);
            c.stroke_round_rect(cx - s * 0.62, cy + s * 0.10, s * 1.24, s * 0.44, s * 0.16, sw, color);
            c.fill_circle(cx + s * 0.32, cy - s * 0.30, sw * 0.7, color);
            c.fill_circle(cx + s * 0.32, cy + s * 0.32, sw * 0.7, color);
        }
        IconKind::Files => {
            // Folder outline
            c.stroke_round_rect(cx - s * 0.62, cy - s * 0.36, s * 1.24, s * 0.90, s * 0.18, sw, color);
            c.stroke_line(cx - s * 0.52, cy - s * 0.54, cx - s * 0.08, cy - s * 0.54, sw, color);
        }
        IconKind::Reboot => {
            // Circular power/reboot emblem
            draw_arc(c, cx, cy, s * 0.56, -0.9, 4.7, sw, color);
            c.stroke_line(cx, cy - s * 0.72, cx, cy - s * 0.12, sw, color);
        }
        IconKind::Settings => {
            // Gear ring + inner circle
            draw_arc(c, cx, cy, s * 0.54, 0.0, std::f32::consts::TAU, sw, color);
            c.fill_circle(cx, cy, s * 0.20, color);
        }
        IconKind::Sun => {
            c.fill_circle(cx, cy, s * 0.36, color);
            for i in 0..8 {
                let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
                let (dx, dy) = (ang.cos(), ang.sin());
                c.stroke_line(cx + dx * s * 0.54, cy + dy * s * 0.54, cx + dx * s * 0.76, cy + dy * s * 0.76, sw, color);
            }
        }
        IconKind::Moon => {
            c.fill_circle(cx, cy, s * 0.54, color);
            // Crescent cutout simulated via arc
            draw_arc(c, cx + s * 0.18, cy - s * 0.12, s * 0.44, 0.0, std::f32::consts::TAU, sw * 1.3, Color::from_rgba8(23, 23, 26, 255));
        }
        IconKind::ChevronRight => {
            c.stroke_line(cx - s * 0.22, cy - s * 0.42, cx + s * 0.24, cy, sw, color);
            c.stroke_line(cx + s * 0.24, cy, cx - s * 0.22, cy + s * 0.42, sw, color);
        }
        IconKind::Back => {
            c.stroke_line(cx + s * 0.24, cy - s * 0.46, cx - s * 0.26, cy, sw * 1.1, color);
            c.stroke_line(cx - s * 0.26, cy, cx + s * 0.24, cy + s * 0.46, sw * 1.1, color);
        }
        IconKind::MeridianEmblem => {
            // Meridian sundial / vertical meridian axis + noon sun
            draw_arc(c, cx, cy, s * 0.86, 0.0, std::f32::consts::TAU, sw * 0.9, Color::from_rgba8(255, 255, 255, 55));
            c.stroke_line(cx, cy - s * 0.96, cx, cy + s * 0.96, sw * 0.95, Color::from_rgba8(62, 145, 255, 255));
            c.stroke_line(cx - s * 0.66, cy, cx + s * 0.66, cy, sw * 0.7, Color::from_rgba8(255, 255, 255, 110));
            c.fill_circle(cx, cy - s * 0.34, s * 0.24, Color::from_rgba8(62, 145, 255, 255));
            c.fill_circle(cx, cy - s * 0.34, s * 0.11, Color::WHITE);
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
