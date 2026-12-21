use anyhow::Result;
use meridian_core::{MockBackend, NoonAdvice};
use meridian_ui::canvas::FontPack;
use meridian_ui::theme::{ColorMode, SkinStyle};
use meridian_ui::{App, Page};
use std::path::PathBuf;
use tiny_skia::Pixmap;

fn render_png(app: &mut App, fonts: &FontPack, backend: &MockBackend, width: u32, height: u32, out: &PathBuf) -> Result<()> {
    let mut pixmap = Pixmap::new(width, height).ok_or_else(|| anyhow::anyhow!("Invalid dimensions"))?;
    app.render(&mut pixmap, fonts, backend);
    pixmap.save_png(out)?;
    println!("Rendered {}", out.display());
    Ok(())
}

fn main() -> Result<()> {
    let out_dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("preview-out"));
    std::fs::create_dir_all(&out_dir)?;

    let fonts = FontPack::load_system_or_path(None)?;
    let backend = MockBackend::default();
    // Exact Galaxy S23 Ultra (dm3q) physical resolution: 1080x2316
    let (w, h) = (1080, 2316);

    let shots: [(&str, Page, SkinStyle, ColorMode, Option<NoonAdvice>); 6] = [
        ("01-splash.png", Page::Splash, SkinStyle::OneUi, ColorMode::Dark, None),
        ("02-home-oneui-dark-noon.png", Page::Home, SkinStyle::OneUi, ColorMode::Dark, Some(NoonAdvice::PrimeNoon)),
        ("03-home-oneui-light-late.png", Page::Home, SkinStyle::OneUi, ColorMode::Light, Some(NoonAdvice::EarlyOrLate)),
        ("04-install-oneui-dark.png", Page::Install, SkinStyle::OneUi, ColorMode::Dark, Some(NoonAdvice::PrimeNoon)),
        ("05-mount-oneui-dark.png", Page::Mount, SkinStyle::OneUi, ColorMode::Dark, None),
        ("06-home-oxygen-dark.png", Page::Home, SkinStyle::OxygenOs, ColorMode::Dark, Some(NoonAdvice::PrimeNoon)),
    ];

    for (name, page, skin, mode, noon) in shots {
        let mut app = App {
            page,
            skin,
            mode,
            noon_override: noon,
            ..App::default()
        };
        render_png(&mut app, &fonts, &backend, w, h, &out_dir.join(name))?;
    }
    Ok(())
}
