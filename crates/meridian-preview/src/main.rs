use meridian_core::{MockBackend, NoonAdvice};
use meridian_ui::canvas::FontPack;
use meridian_ui::theme::{ColorMode, SkinStyle};
use meridian_ui::{App, Page};
use std::path::PathBuf;
use tiny_skia::Pixmap;

fn render_shot(
    out_dir: &PathBuf,
    name: &str,
    fonts: &FontPack,
    backend: &MockBackend,
    page: Page,
    skin: SkinStyle,
    mode: ColorMode,
    noon: Option<NoonAdvice>,
) -> anyhow::Result<()> {
    let mut pixmap = Pixmap::new(1080, 2316).unwrap();
    let mut app = App {
        page,
        skin,
        mode,
        noon_override: noon,
        ..App::default()
    };
    app.render(&mut pixmap, fonts, backend);
    let path = out_dir.join(name);
    pixmap.save_png(&path)?;
    println!("Rendered {}", path.display());
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let out_dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("previews"));
    std::fs::create_dir_all(&out_dir)?;

    let fonts = FontPack::load_system_or_path(None)?;
    let backend = MockBackend::default();

    render_shot(&out_dir, "01-home-oneui9-light.png", &fonts, &backend, Page::Home, SkinStyle::OneUi, ColorMode::Light, None)?;
    render_shot(&out_dir, "02-home-oneui9-dark.png", &fonts, &backend, Page::Home, SkinStyle::OneUi, ColorMode::Dark, None)?;
    render_shot(&out_dir, "03-about-oneui9-light.png", &fonts, &backend, Page::About, SkinStyle::OneUi, ColorMode::Light, Some(NoonAdvice::PrimeNoon))?;
    render_shot(&out_dir, "04-tools-oneui9-light.png", &fonts, &backend, Page::Tools, SkinStyle::OneUi, ColorMode::Light, None)?;
    render_shot(&out_dir, "06-home-hyperos-light.png", &fonts, &backend, Page::Home, SkinStyle::HyperOs, ColorMode::Light, None)?;
    render_shot(&out_dir, "07-settings-hyperos-dark.png", &fonts, &backend, Page::Settings, SkinStyle::HyperOs, ColorMode::Dark, None)?;
    render_shot(&out_dir, "08-timezone-hyperos-light.png", &fonts, &backend, Page::Timezone, SkinStyle::HyperOs, ColorMode::Light, None)?;

    let mut qp_pixmap = Pixmap::new(1080, 2316).unwrap();
    let mut qp_app = App {
        page: Page::Home,
        skin: SkinStyle::OneUi,
        mode: ColorMode::Light,
        quick_panel_open: true,
        qp_anim: 1.0,
        ..App::default()
    };
    qp_app.render(&mut qp_pixmap, &fonts, &backend);
    qp_pixmap.save_png(out_dir.join("05-quick-panel-oneui9-light.png"))?;
    println!("Rendered {}", out_dir.join("05-quick-panel-oneui9-light.png").display());
    Ok(())
}
