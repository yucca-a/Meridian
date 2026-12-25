use meridian_core::{MockBackend, NoonAdvice, PlatformBackend};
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

fn render_variants(
    out_dir: &std::path::Path, name: &str, fonts: &FontPack, backend: &dyn PlatformBackend,
    setup: impl Fn(&mut App),
) -> anyhow::Result<()> {
    for (skin, brand) in [(SkinStyle::OneUi, "oneui"), (SkinStyle::HyperOs, "hyperos")] {
        for (mode, tone) in [(ColorMode::Light, "light"), (ColorMode::Dark, "dark")] {
            let mut app = App { skin, mode, ..App::default() };
            setup(&mut app);
            let mut pixmap = Pixmap::new(1080, 2316).unwrap();
            app.render(&mut pixmap, fonts, backend);
            pixmap.save_png(out_dir.join(format!("{name}-{brand}-{tone}.png")))?;
        }
    }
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
    render_shot(&out_dir, "09-terminal-oneui9-dark.png", &fonts, &backend, Page::Terminal, SkinStyle::OneUi, ColorMode::Dark, None)?;
    render_shot(&out_dir, "10-files-oneui9-light.png", &fonts, &backend, Page::Files, SkinStyle::OneUi, ColorMode::Light, None)?;
    render_shot(&out_dir, "11-adv-wipe-hyperos-light.png", &fonts, &backend, Page::AdvancedWipe, SkinStyle::HyperOs, ColorMode::Light, None)?;
    render_shot(&out_dir, "12-reboot-hyperos-light.png", &fonts, &backend, Page::Reboot, SkinStyle::HyperOs, ColorMode::Light, None)?;
    render_shot(&out_dir, "13-fsck-oneui9-light.png", &fonts, &backend, Page::Fsck, SkinStyle::OneUi, ColorMode::Light, None)?;

    // FlashConsole preview (progress bar + wrapped log stream + post-flash buttons)
    let mut fc_pixmap = Pixmap::new(1080, 2316).unwrap();
    let mut fc_app = App {
        page: Page::FlashConsole,
        skin: SkinStyle::OneUi,
        mode: ColorMode::Light,
        flash_title: "MeridianOS_S9180ZHS8GZK4.zip".into(),
        flash_running: false,
        flash_finished_ok: Some(true),
        flash_progress: Some(1.0),
        flash_elapsed_secs: 47,
        flash_logs: vec![
            "[Meridian] 开始刷入 /sdcard/MeridianOS_S9180ZHS8GZK4_Decrypted.zip".into(),
            "[Meridian] 正在从 ZIP 提取 update-binary...".into(),
            "[Meridian] 检测到原生 ELF update-binary，直接执行...".into(),
            "[进度] 45% · 正在写入 system_a / vendor_a 动态分区镜像".into(),
            "[进度] 100%".into(),
            "[Meridian] ZIP 卡刷完成！".into(),
        ],
        ..App::default()
    };
    fc_app.render(&mut fc_pixmap, &fonts, &backend);
    fc_pixmap.save_png(out_dir.join("14-flash-console-oneui9-light.png"))?;
    println!("Rendered {}", out_dir.join("14-flash-console-oneui9-light.png").display());

    // Format Data (`yes` confirmation modal with unified soft keyboard)
    let mut fd_pixmap = Pixmap::new(1080, 2316).unwrap();
    let mut fd_app = App {
        page: Page::Wipe,
        skin: SkinStyle::HyperOs,
        mode: ColorMode::Dark,
        ..App::default()
    };
    let mut mock_mut = MockBackend::default();
    fd_app.on_tap(0.0, 0.0, &mut mock_mut);
    fd_app.text_modal = Some(meridian_ui::TextInputModal {
        kind: meridian_ui::TextModalKind::FormatDataConfirm,
        title: "格式化 Data 确认".into(),
        subtitle: "将彻底格式化 /data 并清空全部个人数据与加密密钥。请输入 yes 继续：".into(),
        placeholder: "输入 yes 以确认".into(),
        confirm_label: "格式化".into(),
        destructive: true,
        text: "ye".into(),
    });
    fd_app.render(&mut fd_pixmap, &fonts, &backend);
    fd_pixmap.save_png(out_dir.join("15-format-data-modal-hyperos-dark.png"))?;
    println!("Rendered {}", out_dir.join("15-format-data-modal-hyperos-dark.png").display());

    // P1 previews: Backup list, Selective Restore Picker, Modules Safe Mode, AVB VBMeta Patch
    render_shot(&out_dir, "16-backup-oneui9-light.png", &fonts, &backend, Page::Backup, SkinStyle::OneUi, ColorMode::Light, None)?;
    render_shot(&out_dir, "18-modules-safemode-oneui9-light.png", &fonts, &backend, Page::Modules, SkinStyle::OneUi, ColorMode::Light, None)?;
    render_shot(&out_dir, "19-avb-patch-hyperos-light.png", &fonts, &backend, Page::Avb, SkinStyle::HyperOs, ColorMode::Light, None)?;

    let mut rp_pixmap = Pixmap::new(1080, 2316).unwrap();
    let snaps = backend.list_backups();
    let mut rp_app = App {
        page: Page::Backup,
        skin: SkinStyle::HyperOs,
        mode: ColorMode::Dark,
        restore_picker: Some(meridian_ui::RestorePickerState {
            snapshot: snaps[0].clone(),
            selected_parts: vec!["boot".into(), "init_boot".into(), "recovery".into()],
        }),
        ..App::default()
    };
    rp_app.render(&mut rp_pixmap, &fonts, &backend);
    rp_pixmap.save_png(out_dir.join("17-restore-picker-hyperos-dark.png"))?;
    println!("Rendered {}", out_dir.join("17-restore-picker-hyperos-dark.png").display());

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
    render_variants(&out_dir, "20-sideload", &fonts, &backend, |app| {
        app.page = Page::FlashConsole;
        app.flash_running = true;
        app.flash_is_sideload = true;
        app.flash_title = "ADB Sideload".into();
        app.flash_logs = vec!["[Sideload] 请在电脑执行: adb sideload <刷机包.zip>".into()];
    })?;
    render_variants(&out_dir, "21-ota", &fonts, &backend, |app| {
        app.page = Page::FlashConsole;
        app.flash_running = true;
        app.flash_title = "A/B OTA".into();
        app.flash_progress = Some(0.7);
        app.flash_logs = vec![
            "[OTA] A/B 整包，目标槽位 _b".into(),
            "[OTA] 缺少 update_engine_sideload，使用内置写入，校验 SHA-256，不验证发布者签名".into(),
            "[OTA] 正在写入 boot_b".into(),
            "[进度] 70%".into(),
        ];
    })?;
    render_variants(&out_dir, "22-gzip", &fonts, &backend, |app| {
        app.page = Page::FlashConsole;
        app.flash_running = true;
        app.flash_post_actions = false;
        app.flash_title = "备份分区".into();
        app.flash_progress = Some(0.5);
        app.flash_logs = vec![
            "[备份] 未找到 gzip，使用内置 gzip 压缩".into(),
            "[进度] 50% · [备份] boot.img.gz 完成 (22.5 MB)".into(),
        ];
    })?;
    render_variants(&out_dir, "23-files", &fonts, &backend, |app| {
        app.page = Page::Files;
    })?;
    render_variants(&out_dir, "24-folder", &fonts, &backend, |app| {
        app.page = Page::Files;
        app.file_selected = Some("/sdcard/Download".into());
        app.selected_directory = true;
    })?;
    render_variants(&out_dir, "25-properties", &fonts, &backend, |app| {
        app.page = Page::Files;
        app.info_dialog = Some(meridian_ui::InfoDialog {
            title: "属性 · Download".into(),
            rows: vec![("大小".into(), "1293942 字节 (1.23 MB)".into()),
                ("权限".into(), "0770  UID 1023  GID 1023".into()),
                ("修改时间".into(), "2026-12-24 12:00:00 +08:00".into())],
        });
    })?;
    render_variants(&out_dir, "26-hex", &fonts, &backend, |app| {
        app.page = Page::TextViewer;
        app.text_viewer_title = "recovery.img".into();
        app.hex_view = true;
        app.text_viewer_lines = meridian_core::preview_lines(&(0..=127).collect::<Vec<u8>>()).1;
    })?;
    render_variants(&out_dir, "27-text", &fonts, &backend, |app| {
        app.page = Page::TextViewer;
        app.text_viewer_title = "recovery.log".into();
        app.text_viewer_lines = vec!["[Meridian] 分区挂载完成".into(), "文件管理器 · 日志预览".into()];
    })?;
    render_variants(&out_dir, "28-zip", &fonts, &backend, |app| {
        app.page = Page::Files;
        app.file_selected = Some("/sdcard/KernelSU_Next_v3.3.1.zip".into());
    })?;
    render_variants(&out_dir, "29-data", &fonts, &backend, |app| {
        app.page = Page::Backup;
        app.backup_selected = vec!["data".into()];
    })?;
    render_variants(&out_dir, "30-select", &fonts, &backend, |app| {
        app.page = Page::Backup;
        let mut snap = backend.list_backups().remove(0);
        snap.partitions.push(("data".into(), 8270));
        app.restore_picker = Some(meridian_ui::RestorePickerState {
            snapshot: snap,
            selected_parts: vec!["data".into()],
        });
    })?;
    render_variants(&out_dir, "31-confirm", &fonts, &backend, |app| {
        app.page = Page::Backup;
        let mut modal = meridian_ui::TextInputModal::restore_data(
            "/sdcard/Meridian/Backups/PreFlash".into(), vec!["data".into()]);
        modal.text = "restore".into();
        app.text_modal = Some(modal);
    })?;
    render_variants(&out_dir, "32-pack", &fonts, &backend, |app| {
        app.page = Page::FlashConsole;
        app.flash_running = true;
        app.flash_post_actions = false;
        app.flash_progress = Some(0.5);
        app.flash_title = "备份 · PreFlash".into();
        app.flash_logs = vec![
            "[Data] 备份未加密，请妥善保存。跳过媒体和缓存目录".into(),
            "[Data] 已归档 5000 项".into(),
        ];
    })?;
    render_variants(&out_dir, "33-data-bottom", &fonts, &backend, |app| {
        app.page = Page::Backup;
        app.scroll_y = 450.0;
        app.backup_selected = vec!["data".into()];
    })?;

    // Mount page with Super Dynamic Partition Layout card (scrolled to showcase Super card)
    render_shot(&out_dir, "34-mount-super-oneui9-light.png", &fonts, &backend, Page::Mount, SkinStyle::OneUi, ColorMode::Light, None)?;
    {
        let mut pix = Pixmap::new(1080, 2316).unwrap();
        let mut app = App { page: Page::Mount, skin: SkinStyle::HyperOs, mode: ColorMode::Dark, scroll_y: 420.0, ..App::default() };
        app.render(&mut pix, &fonts, &backend);
        pix.save_png(out_dir.join("35-mount-super-hyperos-dark.png"))?;
        println!("Rendered {}", out_dir.join("35-mount-super-hyperos-dark.png").display());
    }

    // Connected Wi-Fi + Active HTTP Web Server + A/B Slot Recovery Sync previews
    struct ConnectedAbMock(MockBackend);
    impl PlatformBackend for ConnectedAbMock {
        fn device_info(&self) -> meridian_core::DeviceInfo { self.0.device_info() }
        fn partitions(&self) -> Vec<meridian_core::PartitionEntry> { self.0.partitions() }
        fn toggle_mount(&mut self, mp: &str) -> anyhow::Result<bool> { self.0.toggle_mount(mp) }
        fn list_dir(&self, d: &std::path::Path) -> anyhow::Result<Vec<meridian_core::FileEntry>> { self.0.list_dir(d) }
        fn flash_package(&mut self, p: &std::path::Path) -> anyhow::Result<Vec<String>> { self.0.flash_package(p) }
        fn wipe_target(&mut self, t: &str) -> anyhow::Result<String> { self.0.wipe_target(t) }
        fn reboot(&mut self, t: meridian_core::RebootTarget) -> anyhow::Result<String> { self.0.reboot(t) }
        fn is_ab_device(&self) -> bool { true }
        fn active_slot(&self) -> Option<String> { Some("_a".into()) }
        fn wifi_status(&self) -> meridian_core::WifiStatus {
            meridian_core::WifiStatus {
                available: true,
                connected: true,
                ssid: "Meridian-WiFi7-5G".into(),
                ip: "192.168.1.88".into(),
                detail: String::new(),
            }
        }
        fn wifi_cached_networks(&self) -> Vec<meridian_core::WifiNetwork> {
            vec![
                meridian_core::WifiNetwork { ssid: "Office_6G".into(), rssi: -52, secured: true },
                meridian_core::WifiNetwork { ssid: "Guest_2.4G".into(), rssi: -68, secured: false },
            ]
        }
        fn web_server_status(&self) -> meridian_core::WebServerStatus {
            meridian_core::WebServerStatus {
                running: true,
                url: "http://192.168.1.88:8080".into(),
                password: "a2f807c6e931".into(),
                root_dir: "/sdcard".into(),
                uploads: 2,
                downloads: 5,
            }
        }
    }
    let ab_wifi = ConnectedAbMock(MockBackend::default());
    render_variants(&out_dir, "46-wifi-sharing", &fonts, &ab_wifi, |app| app.page = Page::Wifi)?;
    render_variants(&out_dir, "47-tools-sharing", &fonts, &ab_wifi, |app| app.page = Page::Tools)?;
    for (name, page, skin, mode) in [
        ("36-wifi-http-oneui9-light.png", Page::Wifi, SkinStyle::OneUi, ColorMode::Light),
        ("37-wifi-http-hyperos-dark.png", Page::Wifi, SkinStyle::HyperOs, ColorMode::Dark),
        ("38-reboot-ab-sync-hyperos-light.png", Page::Reboot, SkinStyle::HyperOs, ColorMode::Light),
    ] {
        let mut pix = Pixmap::new(1080, 2316).unwrap();
        let mut app = App { page, skin, mode, ..App::default() };
        app.render(&mut pix, &fonts, &ab_wifi);
        pix.save_png(out_dir.join(name))?;
        println!("Rendered {}", out_dir.join(name).display());
    }

    // FBEv2 Decryption UI previews (PIN / Pattern / Password / Hardware Throttle) across One UI 9 & HyperOS
    render_variants(&out_dir, "39-decrypt-pin", &fonts, &backend, |app| {
        app.page = Page::Decrypt;
        app.decrypt.mode = meridian_core::fbe::CredentialType::Pin { expected_len: Some(6) };
        app.decrypt.summary = "FBEv2 (ICE wrappedkey) · Weaver".into();
        app.decrypt.input = "2580".into();
    })?;
    render_variants(&out_dir, "40-decrypt-pattern", &fonts, &backend, |app| {
        app.page = Page::Decrypt;
        app.decrypt.mode = meridian_core::fbe::CredentialType::Pattern { grid_size: 3 };
        app.decrypt.summary = "FBEv2 · KeyMint / Weaver".into();
        app.decrypt.pattern_nodes = vec![0, 3, 6, 7, 8];
    })?;
    render_variants(&out_dir, "41-decrypt-password", &fonts, &backend, |app| {
        app.page = Page::Decrypt;
        app.decrypt.mode = meridian_core::fbe::CredentialType::Password;
        app.decrypt.summary = "FBEv2 · KeyMint / Gatekeeper".into();
        app.decrypt.input = "Meridian2026".into();
    })?;
    render_variants(&out_dir, "42-decrypt-throttle", &fonts, &backend, |app| {
        app.page = Page::Decrypt;
        app.decrypt.mode = meridian_core::fbe::CredentialType::Pin { expected_len: Some(6) };
        app.decrypt.summary = "FBEv2 (ICE wrappedkey) · Weaver".into();
        app.decrypt.error_msg = Some("密码错误，请重试".into());
        app.decrypt.throttle_until = Some(std::time::Instant::now() + std::time::Duration::from_secs(28));
    })?;
    render_variants(&out_dir, "43-decrypt-verifying", &fonts, &backend, |app| {
        app.page = Page::Decrypt;
        app.decrypt.mode = meridian_core::fbe::CredentialType::Pin { expected_len: Some(6) };
        app.decrypt.summary = "FBEv2 (ICE wrappedkey) · StrongBox / Weaver".into();
        app.decrypt.verifying = true;
        app.decrypt.verify_spin_phase = 1.2;
    })?;
    render_variants(&out_dir, "45-decrypt-service-error", &fonts, &backend, |app| {
        app.page = Page::Decrypt;
        app.decrypt.mode = meridian_core::fbe::CredentialType::Password;
        app.decrypt.error_msg = Some("后台服务不可用，请重启 Recovery".into());
    })?;
    render_variants(&out_dir, "44-switch-slot", &fonts, &backend, |app| {
        app.page = Page::FlashConsole;
        app.flash_title = "切换启动槽位".into();
        app.flash_progress = Some(0.0);
        app.flash_post_actions = false;
        app.flash_finished_ok = Some(false);
        app.flash_logs = vec![
            "[Meridian] 任务已开始，正在后台执行…".into(),
            "[Meridian] 正在检查快照状态，目标槽位 _b".into(),
            "[错误] 槽位切换失败: 检测到未完成的 Virtual A/B 快照合并，请先重启进入系统完成合并。".into(),
        ];
    })?;

    // Galaxy Z Fold6 (q6q) unfolded inner display previews (2160x1856 native landscape & 1856x2160)
    for (fname, w, h, page, qp) in [
        ("46-fold6-home-oneui-dark.png", 2160u32, 1856u32, Page::Home, false),
        ("47-fold6-quick-panel-oneui-dark.png", 2160, 1856, Page::Home, true),
        ("48-fold6-decrypt-pin-oneui-dark.png", 2160, 1856, Page::Decrypt, false),
        ("49-fold6-portrait-qp-oneui-dark.png", 1856, 2160, Page::Home, true),
    ] {
        let mut pix = Pixmap::new(w, h).unwrap();
        let mut app = App {
            page,
            skin: SkinStyle::OneUi,
            mode: ColorMode::Dark,
            quick_panel_open: qp,
            qp_anim: if qp { 1.0 } else { 0.0 },
            ..App::default()
        };
        if app.page == Page::Decrypt {
            app.decrypt.mode = meridian_core::fbe::CredentialType::Pin { expected_len: Some(6) };
            app.decrypt.summary = "FBEv2 (ICE wrappedkey) · Weaver".into();
            app.decrypt.input = "2580".into();
        }
        app.render(&mut pix, &fonts, &backend);
        pix.save_png(out_dir.join(fname))?;
        println!("Rendered {}", out_dir.join(fname).display());
    }
    Ok(())
}
