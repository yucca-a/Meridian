pub mod canvas;
pub mod decrypt;
pub mod icons;
pub mod keyboard;
pub mod theme;

use crate::canvas::{dp_scale_for, Canvas, FontPack};
use crate::decrypt::{render_decrypt, DecryptUiState};
use crate::icons::{draw_icon, IconKind};
use crate::keyboard::{keyboard_height_px, render_soft_keyboard, SoftKeyboardState};
use crate::theme::{ColorMode, Palette, SkinStyle};
use meridian_core::{
    BackupPartition, BackupSnapshot, DeviceInfo, FileEntry, FlashablePartition, ModuleEntry,
    NoonAdvice, PartitionEntry, PlatformBackend, RebootTarget, SuperLayoutInfo,
};
use std::rc::Rc;
use std::path::{Component, Path, PathBuf};
use tiny_skia::{Color, Paint, PathBuilder, Pixmap, Transform};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Page {
    Splash,
    Decrypt,
    Home,
    Install,
    FlashConsole,
    Files,
    TextViewer,
    Wipe,
    AdvancedWipe,
    Mount,
    Fsck,
    Tools,
    Terminal,
    Avb,
    Modules,
    Backup,
    Wifi,
    About,
    Reboot,
    Fastbootd,
    Settings,
    ScreenTimeout,
    Timezone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileSortMode {
    Name,
    Size,
    Time,
}

/// Long-running operations executed off the UI thread (rendered in `Page::FlashConsole`).
#[derive(Debug, Clone)]
pub enum BgJob {
    Wipe(Vec<String>),
    Fsck(String),
    DeleteBackup(PathBuf),
    Delete(Vec<PathBuf>),
    Rename(PathBuf, String),
    Hash(PathBuf),
    ExtractZip(PathBuf),
    Paste { items: Vec<PathBuf>, dst: PathBuf, is_move: bool },
    ExportRecovery,
    SwitchSlot(String),
    SyncRecoverySlot,
}

/// Short-lived render cache so pages never hit the filesystem / `getprop` on every frame.
#[derive(Default)]
pub struct UiCache {
    born: Option<std::time::Instant>,
    raw_dir: Option<(PathBuf, Rc<Vec<FileEntry>>)>,
    sorted_dir: Option<((PathBuf, FileSortMode, bool), Rc<Vec<FileEntry>>)>,
    backups: Option<Rc<Vec<BackupSnapshot>>>,
    backup_parts: Option<Rc<Vec<BackupPartition>>>,
    modules: Option<Rc<Vec<ModuleEntry>>>,
    avb: Option<(Option<u32>, Rc<Vec<(String, String)>>)>,
    flashable: Option<Rc<Vec<FlashablePartition>>>,
    partitions: Option<Rc<Vec<PartitionEntry>>>,
    super_layout: Option<Option<Rc<SuperLayoutInfo>>>,
    ab: Option<(bool, Option<String>)>,
    samsung: Option<bool>,
    mtp: Option<bool>,
    web: Option<meridian_core::WebServerStatus>,
}

#[derive(Debug, Clone)]
pub enum TextModalKind {
    RenameFile(PathBuf),
    NewFolder,
    FormatDataConfirm,
    RestoreData(PathBuf, Vec<String>),
    BackupName,
}

#[derive(Debug, Clone)]
pub struct TextInputModal {
    pub kind: TextModalKind,
    pub title: String,
    pub subtitle: String,
    pub placeholder: String,
    pub confirm_label: String,
    pub destructive: bool,
    pub text: String,
}

impl TextInputModal {
    pub fn restore_data(path: PathBuf, selected: Vec<String>) -> Self {
        Self {
            kind: TextModalKind::RestoreData(path, selected),
            title: "恢复 Data 应用数据？".into(),
            subtitle: "输入 restore 清理旧应用数据并恢复备份（保留 /data/media 内置存储）。".into(),
            placeholder: "输入 restore".into(),
            confirm_label: "确认恢复".into(),
            destructive: true,
            text: String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RestorePickerState {
    pub snapshot: meridian_core::BackupSnapshot,
    pub selected_parts: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ImgPickerState {
    pub path: PathBuf,
    pub selected_part: String,
    pub slot_mode: String, // "current" | "_a" | "_b" | "both"
}

#[derive(Debug, Clone)]
pub struct InfoDialog {
    pub title: String,
    pub rows: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub enum Action {
    Navigate(Page),
    Back,
    ToggleMount(String),
    FlashFile(PathBuf),
    Wipe(String),
    ToggleAdvWipe(String),
    ExecuteAdvWipe,
    OpenFormatDataModal,
    Reboot(RebootTarget),
    ToggleColorMode,
    SetColorMode(ColorMode),
    ToggleSkinStyle,
    CycleTimezone,
    SetTimezone(i32),
    CycleScreenTimeout,
    SetScreenTimeout(u64),
    ToggleLockscreen,
    EnterFastbootd,
    ExitFastbootd,
    ToggleMountRoMode,
    ToggleFileMultiSelect,
    ToggleFileChecked(PathBuf),
    DeleteCheckedFiles,
    CopyCheckedFiles,
    MoveCheckedFiles,
    SetFileSort(FileSortMode),
    OpenRenameModal(PathBuf),
    OpenNewFolderModal,
    SubmitTextModal,
    CancelTextModal,
    ComputeFileHash(PathBuf),
    CloseInfoDialog,
    ExtractZip(PathBuf),
    SetLogFilter(&'static str),
    ExportCurrentRecovery,
    TapVersionEgg,
    OpenQuickPanel,
    CloseQuickPanel,
    ToggleHaptic,
    SleepScreen,
    SetBrightness(u8),
    SetHaptic(u8),
    OpenDir(PathBuf),
    DirUp,
    SelectFile(PathBuf),
    DirectoryActions(PathBuf),
    Properties(PathBuf),
    CloseFileSheet,
    CopyFile(PathBuf),
    MoveFile(PathBuf),
    PasteFile,
    ClearClipboard,
    ChmodFile(PathBuf, u32),
    ViewTextFile(PathBuf),
    DeleteFile(PathBuf),
    QueueAdd(PathBuf),
    QueueClear,
    QueueFlashAll,
    OpenImgPicker(PathBuf),
    ImgPickerSelectPart(String),
    ImgPickerSelectSlot(String),
    ImgPickerConfirm,
    ImgPickerCancel,
    CancelSideload,
    FsckPartition(String),
    ToggleBackupCompress,
    ToggleBackupToOtg,
    ClearLockCredentials,
    ExportLogs,
    ToggleSelinux,
    ToggleMtp,
    ToggleWebServer,
    ToggleModule(String),
    RemoveModule(String),
    ModulesSafeMode,
    ModulesEnableAll,
    PatchVbmetaFlags(u32),
    ToggleBackupPart(String),
    OpenBackupNameModal,
    CreateBackup,
    DeleteBackup(PathBuf),
    OpenRestorePicker(meridian_core::BackupSnapshot),
    RestorePickerTogglePart(String),
    RestorePickerConfirm,
    RestorePickerCancel,
    RestoreBackup(PathBuf),
    StartAdbSideload,
    SwitchSlot(String),
    SyncRecoveryToInactiveSlot,
    WifiScan,
    WifiToggle,
    WifiSelect(String),
    WifiConnect,
    WifiCancelSelect,
    KbChar(&'static str),
    KbBackspace,
    KbShift,
    KbToggleSymMain,
    KbToggleSymPage,
    OpenDecryptPage,
    DecryptSetMode(meridian_core::fbe::CredentialType),
    DecryptPinDigit(&'static str),
    DecryptClear,
    DecryptTogglePlaintext,
    DecryptSubmit,
    DecryptSkip,
    Noop,
    TermExec,
    TermQuickCmd(&'static str),
    TermHistoryPrev,
    TermHistoryNext,
    TermTabComplete,
    TermInterrupt,
    ToolPlaceholder(&'static str),
    ConfirmDialog,
    CancelDialog,
    DismissToast,
}

#[derive(Debug, Clone)]
pub struct ConfirmDialog {
    pub title: String,
    pub message: String,
    pub confirm_label: String,
    pub destructive: bool,
    pub action: Action,
}

#[derive(Debug, Clone, Copy)]
pub struct SliderRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone)]
pub struct HitBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub action: Action,
}

pub struct App {
    pub page: Page,
    pub page_stack: Vec<Page>,
    pub skin: SkinStyle,
    pub mode: ColorMode,
    pub tz_hours: i32,
    pub scroll_y: f32,
    pub scroll_vel: f32,
    pub max_scroll_y: f32,
    pub current_dir: PathBuf,
    pub toast: Option<String>,
    pub toast_set_at: Option<std::time::Instant>,
    pub last_toast_text: Option<String>,
    pub logs: Vec<String>,
    pub noon_override: Option<NoonAdvice>,
    pub egg_taps: u8,
    pub quick_panel_open: bool,
    pub qp_anim: f32,
    pub qp_dragging: bool,
    pub qp_backdrop: Option<Vec<u8>>,
    pub qp_backdrop_prewarm: Option<Vec<u8>>,
    pub qp_sheet: Option<Pixmap>,
    pub qp_sheet_key: Option<(u32, u32, u8, u8, bool, bool, ColorMode, SkinStyle, String)>,
    pub backup_selected: Vec<String>,
    pub edge_back_side: i8, // -1 left, 1 right, 0 none
    pub edge_back_y: f32,
    pub edge_back_progress: f32,
    pub edge_back_engaged: bool,
    pub edge_back_ticked: bool,
    pub edge_back_retracting: bool,
    pub term_input: String,
    pub term_lines: Vec<String>,
    pub term_cwd: PathBuf,
    pub term_prev_cwd: PathBuf,
    pub term_history: Vec<String>,
    pub term_hist_idx: Option<usize>,
    pub term_scroll_offset: f32,
    pub term_max_scroll: f32,
    pub kb: SoftKeyboardState,
    pub decrypt: DecryptUiState,
    pub async_shell: bool,
    pub async_jobs: bool,
    pub term_running: bool,
    pub term_interrupt_requested: bool,
    pub pending_term_cmd: Option<(PathBuf, String)>,
    pub pending_job: Option<BgJob>,
    pub pending_web_toggle: bool,
    pub flash_post_actions: bool,
    pub ui_cache: UiCache,
    pub text_modal: Option<TextInputModal>,
    pub info_dialog: Option<InfoDialog>,
    pub img_picker: Option<ImgPickerState>,
    pub restore_picker: Option<RestorePickerState>,
    pub adv_wipe_selected: Vec<String>,
    pub fsck_results: Vec<String>,
    pub brightness_pct: u8,
    pub auto_brightness: bool,
    pub auto_brightness_bias: f32,
    pub brightness_user_adjusted: bool,
    pub haptic_pct: u8,
    pub haptic_enabled: bool,
    pub screen_asleep: bool,
    pub screen_locked: bool,
    pub lockscreen_enabled: bool,
    pub screen_timeout_secs: u64,
    pub lock_drag: f32,
    pub lock_dragging: bool,
    pub lock_unlocking: bool,
    pub lock_ticked: bool,
    pub lock_backdrop: Option<Vec<u8>>,
    pub settings_dirty: bool,
    pub screenshot_requested: bool,
    pub brightness_slider: Option<SliderRect>,
    pub haptic_slider: Option<SliderRect>,
    pub last_screen_w: f32,
    pub last_screen_h: f32,
    pub last_gesture_origin: (i32, i32),
    pub gesture_fired: bool,
    pub confirm_dialog: Option<ConfirmDialog>,
    pub pending_flash: Option<PathBuf>,
    pub pending_flash_queue: Vec<PathBuf>,
    pub pending_flash_img: Option<(PathBuf, String, String)>,
    pub pending_backup: Option<(Vec<String>, String)>,
    pub pending_restore: Option<(PathBuf, Vec<String>)>,
    pub pending_sideload: bool,
    pub flash_title: String,
    pub flash_running: bool,
    pub flash_is_sideload: bool,
    pub flash_cancel_requested: bool,
    pub flash_progress: Option<f32>,
    pub flash_started_at: Option<std::time::Instant>,
    pub flash_elapsed_secs: u64,
    pub flash_finished_ok: Option<bool>,
    pub flash_logs: Vec<String>,
    pub flash_log_scroll_offset: f32,
    pub flash_log_max_scroll: f32,
    pub flash_anim_phase: f32,
    pub flash_queue: Vec<PathBuf>,
    pub selected_directory: bool,
    pub pending_inspect: Option<(PathBuf, bool)>,
    pub hex_view: bool,
    pub viewer_wrap: Option<(&'static str, u32, Vec<String>)>,
    pub file_selected: Option<PathBuf>,
    pub file_clipboard: Vec<PathBuf>,
    pub file_clipboard_move: bool,
    pub file_sort: FileSortMode,
    pub file_sort_desc: bool,
    pub text_viewer_title: String,
    pub text_viewer_lines: Vec<String>,
    pub backup_compress: bool,
    pub backup_to_otg: bool,
    pub mount_read_only: bool,
    pub file_multi_select: bool,
    pub file_checked: Vec<PathBuf>,
    pub log_filter: &'static str,
    pub wifi_networks: Vec<meridian_core::WifiNetwork>,
    pub wifi_selected_ssid: Option<String>,
    pub wifi_password: String,
    pub wifi_spin_phase: f32,
    pub wifi_is_busy: bool,
    pub wifi_ptr_pull: f32,
    pub wifi_ptr_dragging: bool,
    pub wifi_ptr_ticked: bool,
    pub prev_frame_buf: Vec<u8>,
    pub page_scroll_stack: Vec<f32>,
    pub page_snap_stack: Vec<Vec<u8>>, // Saved parent page snapshots for live 1:1 Predictive Back
    pub page_trans_snap: Option<Vec<u8>>,
    pub page_trans_new_buf: Vec<u8>, // Reusable incoming page buffer (zero 18MB heap alloc on Frame 0!)
    pub page_trans_new_ready: bool,
    pub page_trans_first_tick: bool, // Prevents Frame-0 dt spike from skipping first 55% of slide!
    pub page_trans_dir: i8, // +1 push, -1 pop, 0 idle
    pub page_trans_prog: f32,
    pub last_asleep_tap: Option<std::time::Instant>,
    pub hitboxes: Vec<HitBox>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            page: Page::Home,
            page_stack: Vec::new(),
            skin: SkinStyle::OneUi,
            mode: ColorMode::Light, // Native One UI 9 Settings Light default
            tz_hours: 8,
            scroll_y: 0.0,
            scroll_vel: 0.0,
            max_scroll_y: 1200.0,
            current_dir: PathBuf::from("/sdcard"),
            toast: None,
            toast_set_at: None,
            last_toast_text: None,
            logs: Vec::new(),
            noon_override: None,
            egg_taps: 0,
            quick_panel_open: false,
            qp_anim: 0.0,
            qp_dragging: false,
            qp_backdrop: None,
            qp_backdrop_prewarm: None,
            qp_sheet: None,
            qp_sheet_key: None,
            backup_selected: vec![
                "boot".into(),
                "init_boot".into(),
                "recovery".into(),
                "efs".into(),
                "sec_efs".into(),
            ],
            edge_back_side: 0,
            edge_back_y: 0.0,
            edge_back_progress: 0.0,
            edge_back_engaged: false,
            edge_back_ticked: false,
            edge_back_retracting: false,
            term_input: String::new(),
            term_lines: vec![
                "Meridian Shell v0.7.0 (AGPL-3.0)".into(),
                "支持 cd 持久化目录、↑/↓ 历史、Tab 补全与滑动回看".into(),
            ],
            term_cwd: PathBuf::from("/sdcard"),
            term_prev_cwd: PathBuf::from("/sdcard"),
            term_history: Vec::new(),
            term_hist_idx: None,
            term_scroll_offset: 0.0,
            term_max_scroll: 0.0,
            kb: SoftKeyboardState::default(),
            decrypt: DecryptUiState::default(),
            async_shell: false,
            async_jobs: false,
            term_running: false,
            term_interrupt_requested: false,
            pending_term_cmd: None,
            pending_job: None,
            pending_web_toggle: false,
            flash_post_actions: true,
            ui_cache: UiCache::default(),
            text_modal: None,
            info_dialog: None,
            img_picker: None,
            restore_picker: None,
            adv_wipe_selected: vec!["Dalvik / Cache".into(), "Cache".into()],
            fsck_results: Vec::new(),
            brightness_pct: 22,
            auto_brightness: true,
            auto_brightness_bias: 0.0,
            brightness_user_adjusted: false,
            haptic_pct: 60,
            haptic_enabled: true,
            screen_asleep: false,
            screen_locked: false,
            lockscreen_enabled: true,
            screen_timeout_secs: 60,
            lock_drag: 0.0,
            lock_dragging: false,
            lock_unlocking: false,
            lock_ticked: false,
            lock_backdrop: None,
            settings_dirty: false,
            screenshot_requested: false,
            brightness_slider: None,
            haptic_slider: None,
            last_screen_w: 1080.0,
            last_screen_h: 2316.0,
            last_gesture_origin: (-1, -1),
            gesture_fired: false,
            confirm_dialog: None,
            pending_flash: None,
            pending_flash_queue: Vec::new(),
            pending_flash_img: None,
            pending_backup: None,
            pending_restore: None,
            pending_sideload: false,
            flash_title: String::new(),
            flash_running: false,
            flash_is_sideload: false,
            flash_cancel_requested: false,
            flash_progress: None,
            flash_started_at: None,
            flash_elapsed_secs: 0,
            flash_finished_ok: None,
            flash_logs: Vec::new(),
            flash_log_scroll_offset: 0.0,
            flash_log_max_scroll: 0.0,
            flash_anim_phase: 0.0,
            flash_queue: Vec::new(),
            selected_directory: false,
            pending_inspect: None,
            hex_view: false,
            viewer_wrap: None,
            file_selected: None,
            file_clipboard: Vec::new(),
            file_clipboard_move: false,
            file_sort: FileSortMode::Name,
            file_sort_desc: false,
            text_viewer_title: String::new(),
            text_viewer_lines: Vec::new(),
            backup_compress: true,
            backup_to_otg: false,
            mount_read_only: false,
            file_multi_select: false,
            file_checked: Vec::new(),
            log_filter: "",
            wifi_networks: Vec::new(),
            wifi_selected_ssid: None,
            wifi_password: String::new(),
            wifi_spin_phase: 0.0,
            wifi_is_busy: false,
            wifi_ptr_pull: 0.0,
            wifi_ptr_dragging: false,
            wifi_ptr_ticked: false,
            prev_frame_buf: Vec::new(),
            page_scroll_stack: Vec::new(),
            page_snap_stack: Vec::new(),
            page_trans_snap: None,
            page_trans_new_buf: Vec::new(),
            page_trans_new_ready: false,
            page_trans_first_tick: false,
            page_trans_dir: 0,
            page_trans_prog: 1.0,
            last_asleep_tap: None,
            hitboxes: Vec::new(),
        }
    }
}

impl App {
    pub fn on_tap(&mut self, x: f32, y: f32, backend: &mut dyn PlatformBackend) -> bool {
        self.edge_back_side = 0;
        self.edge_back_progress = 0.0;
        self.edge_back_engaged = false;
        self.edge_back_ticked = false;
        self.edge_back_retracting = false;
        self.qp_dragging = false;
        if self.screen_asleep {
            // Double-tap to wake (350ms window) prevents pocket/accidental single-tap wakes
            let now = std::time::Instant::now();
            if let Some(prev) = self.last_asleep_tap {
                if now.duration_since(prev) <= std::time::Duration::from_millis(350) {
                    self.last_asleep_tap = None;
                    self.screen_asleep = false;
                    return true;
                }
            }
            self.last_asleep_tap = Some(now);
            return false;
        }
        if self.screen_locked {
            // Absorb accidental taps while locked; user must swipe up to unlock
            return false;
        }
        if self.page == Page::Splash {
            self.page = Page::Home;
            return true;
        }
        // Check sliders inside Quick Panel OR HyperOS Settings page for instant tap-to-set
        if self.quick_panel_open || (self.is_hyperos() && self.page == Page::Settings) {
            let dp = dp_scale_for(self.last_screen_w, self.last_screen_h);
            let has_auto_btn = self.quick_panel_open;
            if let Some(s) = self.brightness_slider {
                if x >= s.x && x <= s.x + s.w && y >= s.y && y <= s.y + s.h {
                    // Rightmost 42dp circle in Quick Panel is the dedicated 'A' (Auto-Brightness) toggle button
                    if has_auto_btn && x >= s.x + s.w - dp * 42.0 {
                        self.auto_brightness = !self.auto_brightness;
                        self.settings_dirty = true;
                        self.toast = Some(if self.auto_brightness {
                            "自动亮度已开启".into()
                        } else {
                            "自动亮度已关闭".into()
                        });
                        if self.haptic_enabled {
                            backend.vibrate(self.haptic_pct.min(50).max(20), 14);
                        }
                        return true;
                    }
                    let usable_w = if has_auto_btn { (s.w - dp * 42.0).max(1.0) } else { s.w.max(1.0) };
                    let pct = (((x - s.x) / usable_w).clamp(0.01, 1.0) * 100.0).round().max(1.0) as u8;
                    self.brightness_pct = pct.clamp(1, 100);
                    self.brightness_user_adjusted = true;
                    self.settings_dirty = true;
                    backend.set_brightness(self.brightness_pct);
                    if self.haptic_enabled {
                        backend.vibrate(self.haptic_pct / 2, 16);
                    }
                    return true;
                }
            }
            if let Some(s) = self.haptic_slider {
                if x >= s.x && x <= s.x + s.w && y >= s.y && y <= s.y + s.h {
                    let pct = (((x - s.x) / s.w.max(1.0)).clamp(0.0, 1.0) * 100.0).round() as u8;
                    self.haptic_pct = pct.clamp(0, 100);
                    self.haptic_enabled = self.haptic_pct > 0;
                    self.settings_dirty = true;
                    backend.vibrate(self.haptic_pct, 25);
                    return true;
                }
            }
        }
        let clicked = self
            .hitboxes
            .iter()
            .rev()
            .find(|h| x >= h.x && x <= h.x + h.w && y >= h.y && y <= h.y + h.h)
            .map(|h| h.action.clone());

        let Some(action) = clicked else {
            if self.confirm_dialog.is_some() {
                self.confirm_dialog = None;
                return true;
            }
            if self.quick_panel_open {
                self.quick_panel_open = false;
                return true;
            }
            if self.toast.is_some() {
                self.toast = None;
                return true;
            }
            return false;
        };

        if self.haptic_enabled {
            backend.vibrate(self.haptic_pct.min(70), 15);
        }

        // Handle active One UI 9 bottom confirmation dialog first
        match &action {
            Action::CancelDialog => {
                self.confirm_dialog = None;
                return true;
            }
            Action::ConfirmDialog => {
                if let Some(dlg) = self.confirm_dialog.take() {
                    self.execute_action(dlg.action, backend);
                }
                return true;
            }
            _ => {}
        }

        // Gate destructive / high-impact operations behind native One UI 9 bottom confirm dialog
        match &action {
            Action::Wipe(target) => {
                if target.contains("格式化") {
                    self.execute_action(Action::OpenFormatDataModal, backend);
                    return true;
                }
                self.confirm_dialog = Some(ConfirmDialog {
                    title: format!("确认执行「{target}」？"),
                    message: if target.contains("出厂") {
                        "此操作将清除所有应用与系统设置（保留内置存储照片与下载）。".into()
                    } else {
                        "将安全清理 Dalvik 与 Cache 缓存，不会丢失个人文件。".into()
                    },
                    confirm_label: "确认清除".into(),
                    destructive: !target.contains("Dalvik") && target != "Cache",
                    action,
                });
                return true;
            }
            Action::ExecuteAdvWipe => {
                if self.adv_wipe_selected.is_empty() {
                    self.toast = Some("请先勾选至少一个清除项目".into());
                    return true;
                }
                let joined = self.adv_wipe_selected.join("、");
                let has_danger = self.adv_wipe_selected.iter().any(|t| {
                    t.contains("Data") || t.contains("Metadata") || t.contains("内置存储")
                });
                self.confirm_dialog = Some(ConfirmDialog {
                    title: format!("确认清除 {} 项分区？", self.adv_wipe_selected.len()),
                    message: format!("即将清除：{joined}。此操作不可撤销，请确认已做好备份。"),
                    confirm_label: "立即清除".into(),
                    destructive: has_danger,
                    action,
                });
                return true;
            }
            Action::RestoreBackup(dir) => {
                let name = dir.file_name().unwrap_or_default().to_string_lossy();
                self.confirm_dialog = Some(ConfirmDialog {
                    title: "确认恢复分区备份？".into(),
                    message: format!("将把快照「{name}」写回对应底层分区，请勿中途断电或重启。"),
                    confirm_label: "立即恢复".into(),
                    destructive: true,
                    action,
                });
                return true;
            }
            Action::RestorePickerConfirm => {
                let Some(rp) = &self.restore_picker else {
                    return true;
                };
                if rp.selected_parts.is_empty() {
                    self.toast = Some("请先勾选至少一个要恢复的分区".into());
                    return true;
                }
                let joined = rp.selected_parts.join(", ");
                let has_block = rp.selected_parts.iter().any(|p| p != "data");
                let slot_note = if has_block && backend.is_ab_device() {
                    let cur = backend.active_slot().unwrap_or_else(|| "_a".into());
                    let cur_lbl = if cur == "_b" { "Slot B" } else { "Slot A" };
                    match rp.snapshot.source_slot.as_deref() {
                        Some(src) if src != cur => {
                            let src_lbl = if src == "_b" { "Slot B" } else { "Slot A" };
                            format!(" 警告：跨槽恢复（来源 {src_lbl} -> 当前 {cur_lbl}），可能导致版本错配无法开机！")
                        }
                        _ => format!(" 目标槽位：{cur_lbl}。"),
                    }
                } else {
                    String::new()
                };
                self.confirm_dialog = Some(ConfirmDialog {
                    title: format!("确认恢复 {} 个分区？", rp.selected_parts.len()),
                    message: format!(
                        "将从快照「{}」校验并恢复：{joined}。{slot_note}请勿中途断电或重启。",
                        rp.snapshot.name
                    ),
                    confirm_label: "立即恢复".into(),
                    destructive: true,
                    action,
                });
                return true;
            }
            Action::DeleteBackup(dir) => {
                let name = dir.file_name().unwrap_or_default().to_string_lossy();
                self.confirm_dialog = Some(ConfirmDialog {
                    title: format!("删除备份「{name}」？"),
                    message: "该备份快照目录及内部镜像文件将被永久删除，无法恢复。".into(),
                    confirm_label: "永久删除".into(),
                    destructive: true,
                    action,
                });
                return true;
            }
            Action::ModulesSafeMode => {
                self.confirm_dialog = Some(ConfirmDialog {
                    title: "启用一键安全模式？".into(),
                    message: "将禁用所有已安装的 Magisk / KernelSU / APatch 模块（仅写入 disable 标记，不删除文件），用于解决模块冲突导致的卡米问题。".into(),
                    confirm_label: "全部禁用".into(),
                    destructive: true,
                    action,
                });
                return true;
            }
            Action::SyncRecoveryToInactiveSlot => {
                self.confirm_dialog = Some(ConfirmDialog {
                    title: "保留 Meridian 到另一槽位？".into(),
                    message: "将把当前槽位的独立 recovery 分区镜像同步写入非活动槽位，并执行 SHA-256 回读校验。不会修改 vendor_boot / boot，避免覆盖新 OTA 内核。".into(),
                    confirm_label: "开始同步".into(),
                    destructive: true,
                    action,
                });
                return true;
            }
            Action::PatchVbmetaFlags(flags) => {
                let desc = meridian_core::avb::describe_vbmeta_flags(*flags);
                self.confirm_dialog = Some(ConfirmDialog {
                    title: format!("修补 VBMeta Flags (0x{flags:02X})？"),
                    message: format!("将直接原地修改 vbmeta 分区头部 offset 120 为 {desc}。请确认 Bootloader 已解锁。"),
                    confirm_label: "确认修补".into(),
                    destructive: true,
                    action,
                });
                return true;
            }
            Action::RemoveModule(id) => {
                self.confirm_dialog = Some(ConfirmDialog {
                    title: format!("卸载模块「{id}」？"),
                    message: "将在模块目录写入卸载标记，下次重启进入系统时自动移除。".into(),
                    confirm_label: "标记卸载".into(),
                    destructive: true,
                    action,
                });
                return true;
            }
            Action::DeleteFile(p) => {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                self.confirm_dialog = Some(ConfirmDialog {
                    title: format!("删除「{name}」？"),
                    message: "所选文件或文件夹及其全部内容将永久删除。".into(),
                    confirm_label: "删除".into(),
                    destructive: true,
                    action,
                });
                return true;
            }
            Action::FlashFile(p) => {
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
                if ext == "img" {
                    self.execute_action(Action::OpenImgPicker(p.clone()), backend);
                    return true;
                }
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                self.confirm_dialog = Some(ConfirmDialog {
                    title: "确认刷入文件？".into(),
                    message: format!("即将刷入「{name}」，请确认该包适用于当前机型。"),
                    confirm_label: "开始刷入".into(),
                    destructive: false,
                    action,
                });
                return true;
            }
            Action::ImgPickerConfirm => {
                let Some(pk) = &self.img_picker else {
                    return true;
                };
                if pk.selected_part.is_empty() {
                    self.toast = Some("请先选择目标分区".into());
                    return true;
                }
                let name = pk.path.file_name().unwrap_or_default().to_string_lossy();
                let slot_txt = match pk.slot_mode.as_str() {
                    "_a" => " (Slot A)",
                    "_b" => " (Slot B)",
                    "both" => " (Slot A + B 双槽)",
                    _ => "",
                };
                self.confirm_dialog = Some(ConfirmDialog {
                    title: format!("刷入镜像到 {}{}？", pk.selected_part, slot_txt),
                    message: format!("将把「{name}」直接写入底层 {}{} 分区，请确认镜像匹配当前机型。", pk.selected_part, slot_txt),
                    confirm_label: "确认写入".into(),
                    destructive: true,
                    action,
                });
                return true;
            }
            Action::QueueFlashAll => {
                let cnt = self.flash_queue.len();
                if cnt == 0 {
                    self.toast = Some("刷机队列为空".into());
                    return true;
                }
                self.confirm_dialog = Some(ConfirmDialog {
                    title: format!("连续刷入队列中的 {cnt} 个包？"),
                    message: "将按添加顺序依次执行流式刷入，过程中请勿断电。".into(),
                    confirm_label: "开始连刷".into(),
                    destructive: false,
                    action,
                });
                return true;
            }
            Action::ClearLockCredentials => {
                self.confirm_dialog = Some(ConfirmDialog {
                    title: "清除系统锁屏密码？".into(),
                    message: "将移除 /data/system/locksettings.db 及 gatekeeper 密钥，用于忘记密码救砖。".into(),
                    confirm_label: "立即清除".into(),
                    destructive: true,
                    action,
                });
                return true;
            }
            Action::DeleteCheckedFiles => {
                let n = self.file_checked.len();
                if n == 0 {
                    self.toast = Some("请先勾选文件".into());
                    return true;
                }
                self.confirm_dialog = Some(ConfirmDialog {
                    title: format!("删除已选的 {n} 项？"),
                    message: "所选文件或文件夹将永久删除，无法恢复。".into(),
                    confirm_label: "确认删除".into(),
                    destructive: true,
                    action,
                });
                return true;
            }
            Action::Reboot(target) => {
                let (title, message, confirm_label, destructive) = match target {
                    RebootTarget::System => (
                        "重启到系统？",
                        "设备将正常重启进入 Android / Meridian OS。",
                        "立即重启",
                        false,
                    ),
                    RebootTarget::Recovery => (
                        "重启到 Recovery？",
                        "设备将重新启动并再次进入 Meridian Recovery。",
                        "立即重启",
                        false,
                    ),
                    RebootTarget::Download => (
                        "重启到 Download 模式？",
                        "设备将重启进入 Odin / Brokkr 线刷模式。",
                        "确认进入",
                        false,
                    ),
                    RebootTarget::Bootloader => (
                        "重启到 Bootloader (Fastboot)？",
                        "设备将重启进入底层 Fastboot / Bootloader 引导刷机模式。",
                        "确认进入",
                        false,
                    ),
                    RebootTarget::Fastbootd => (
                        "重启到 Fastbootd？",
                        "设备将重启进入用户态 Fastboot 模式。",
                        "确认进入",
                        false,
                    ),
                    RebootTarget::Edl => (
                        "进入高通 EDL 9008 模式？",
                        "设备将黑屏进入底层 9008 深度刷机模式，仅在救砖时使用。",
                        "确认进入",
                        true,
                    ),
                    RebootTarget::PowerOff => (
                        "确认关机？",
                        "设备将安全关闭电源。",
                        "立即关机",
                        true,
                    ),
                };
                self.confirm_dialog = Some(ConfirmDialog {
                    title: title.into(),
                    message: message.into(),
                    confirm_label: confirm_label.into(),
                    destructive,
                    action,
                });
                return true;
            }
            _ => {}
        }

        self.execute_action(action, backend);
        true
    }

    fn execute_action(&mut self, action: Action, backend: &mut dyn PlatformBackend) {
        // The password keyboard and the mode selector can still deliver taps
        // while an asynchronous result is pending. Keep exit actions available.
        if self.page == Page::Decrypt
            && (self.decrypt.verifying || self.decrypt.is_throttled())
            && matches!(action, Action::KbChar(_) | Action::KbBackspace | Action::DecryptPinDigit(_)
                | Action::DecryptSetMode(_) | Action::DecryptTogglePlaintext | Action::DecryptSubmit)
        {
            return;
        }
        // Any user action may mutate storage / mounts / modules: drop render caches.
        self.invalidate_caches();
        match action {
            Action::Navigate(p) => {
                if self.page == Page::Decrypt && p != Page::Decrypt {
                    self.decrypt.clear_secret();
                    self.kb.reset();
                }
                if self.page != p && self.page != Page::Splash {
                    self.start_page_transition(if p == Page::Home { -1 } else { 1 });
                }
                if p == Page::Home {
                    self.page_stack.clear();
                    self.page_scroll_stack.clear();
                    self.page_snap_stack.clear();
                } else if self.page != p && self.page != Page::Splash {
                    self.page_stack.push(self.page.clone());
                    self.page_scroll_stack.push(self.scroll_y);
                    if !self.prev_frame_buf.is_empty() {
                        if self.page_snap_stack.len() >= 4 {
                            self.page_snap_stack.remove(0);
                        }
                        self.page_snap_stack.push(self.prev_frame_buf.clone());
                    }
                }
                self.page = p.clone();
                self.quick_panel_open = false;
                self.scroll_y = 0.0;
                self.scroll_vel = 0.0;
                self.toast = None;
                if p == Page::Wifi {
                    self.wifi_selected_ssid = None;
                    self.wifi_password.clear();
                    self.kb.reset();
                    if backend.wifi_status().available {
                        let _ = backend.wifi_scan();
                    }
                }
                if p == Page::Terminal {
                    self.kb.reset();
                    self.term_scroll_offset = 0.0;
                }
            }
            Action::Back => {
                self.navigate_back(backend);
            }
            Action::OpenQuickPanel => {
                self.quick_panel_open = true;
                self.qp_dragging = false;
            }
            Action::CloseQuickPanel => {
                self.quick_panel_open = false;
                self.qp_dragging = false;
            }
            Action::ToggleHaptic => {
                self.haptic_enabled = !self.haptic_enabled;
                if self.haptic_enabled {
                    if self.haptic_pct == 0 {
                        self.haptic_pct = 60;
                    }
                    backend.vibrate(self.haptic_pct, 25);
                }
                self.settings_dirty = true;
            }
            Action::SleepScreen => {
                self.quick_panel_open = false;
                self.screen_asleep = true;
                backend.set_brightness(0);
            }
            Action::SetBrightness(pct) => {
                self.brightness_pct = pct.clamp(1, 100);
                backend.set_brightness(self.brightness_pct);
                self.settings_dirty = true;
            }
            Action::SetHaptic(pct) => {
                self.haptic_pct = pct.clamp(0, 100);
                self.haptic_enabled = self.haptic_pct > 0;
                backend.vibrate(self.haptic_pct, 22);
                self.settings_dirty = true;
            }
            Action::OpenDir(dir) => {
                self.current_dir = dir;
                self.scroll_y = 0.0;
                self.scroll_vel = 0.0;
                self.file_selected = None;
            }
            Action::DirUp => {
                if let Some(parent) = self.current_dir.parent() {
                    let p = if parent.as_os_str().is_empty() {
                        PathBuf::from("/")
                    } else {
                        parent.to_path_buf()
                    };
                    self.current_dir = p;
                    self.scroll_y = 0.0;
                    self.scroll_vel = 0.0;
                    self.file_selected = None;
                }
            }
            Action::DirectoryActions(p) => {
                self.selected_directory = true;
                self.file_selected = Some(p);
            }
            Action::Properties(p) => {
                self.file_selected = None;
                self.info_dialog = Some(InfoDialog { title: "正在统计属性…".into(), rows: Vec::new() });
                self.pending_inspect = Some((p, true));
            }
            Action::SelectFile(p) => {
                self.selected_directory = false;
                self.file_selected = Some(p);
            }
            Action::CloseFileSheet => {
                self.file_selected = None;
            }
            Action::CopyFile(p) => {
                let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                self.file_clipboard = vec![p];
                self.file_clipboard_move = false;
                self.file_selected = None;
                self.toast = Some(format!("已复制「{name}」，进入目标目录点击粘贴"));
            }
            Action::MoveFile(p) => {
                let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                self.file_clipboard = vec![p];
                self.file_clipboard_move = true;
                self.file_selected = None;
                self.toast = Some(format!("已剪切「{name}」，进入目标目录点击粘贴"));
            }
            Action::PasteFile => {
                if !self.file_clipboard.is_empty() {
                    let items = self.file_clipboard.clone();
                    let is_move = self.file_clipboard_move;
                    if self.async_jobs {
                        if is_move {
                            self.file_clipboard.clear();
                        }
                        let verb = if is_move { "移动" } else { "复制" };
                        let dst = self.current_dir.clone();
                        self.start_bg_job(
                            format!("{verb} {} 项", items.len()),
                            BgJob::Paste { items, dst, is_move },
                        );
                        return;
                    }
                    let mut ok = 0usize;
                    let mut last_err = None;
                    for src in &items {
                        match backend.copy_path(src, &self.current_dir, is_move) {
                            Ok(_) => ok += 1,
                            Err(e) => last_err = Some(e.to_string()),
                        }
                    }
                    if is_move && ok > 0 {
                        self.file_clipboard.clear();
                    }
                    let verb = if is_move { "移动" } else { "复制" };
                    if let Some(err) = last_err {
                        self.toast = Some(format!("已{verb} {ok}/{} 项（部分失败: {err}）", items.len()));
                    } else {
                        self.toast = Some(format!("已{verb} {ok} 项至当前目录"));
                    }
                }
            }
            Action::ClearClipboard => {
                self.file_clipboard.clear();
                self.toast = Some("已清空剪贴板".into());
            }
            Action::ChmodFile(p, mode) => {
                self.file_selected = None;
                match backend.chmod_path(&p, mode) {
                    Ok(msg) => self.toast = Some(msg),
                    Err(e) => self.toast = Some(format!("修改权限失败: {e}")),
                }
            }
            Action::ViewTextFile(p) => {
                self.file_selected = None;
                let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                self.log_filter = "";
                self.hex_view = false;
                self.viewer_wrap = None;
                if self.async_jobs {
                    self.pending_inspect = Some((p, false));
                    self.text_viewer_title = name;
                    self.text_viewer_lines = vec!["正在读取…".into()];
                    self.execute_action(Action::Navigate(Page::TextViewer), backend);
                    return;
                }
                match backend.read_text_preview(&p, 512 * 1024) {
                    Ok(lines) => {
                        self.text_viewer_title = name;
                        self.text_viewer_lines = lines;
                        if self.page != Page::TextViewer {
                            self.page_stack.push(self.page.clone());
                        }
                        self.page = Page::TextViewer;
                        self.scroll_y = 0.0;
                    }
                    Err(e) => self.toast = Some(format!("无法读取文本: {e}")),
                }
            }
            Action::OpenRenameModal(p) => {
                self.file_selected = None;
                let fname = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                self.kb.reset();
                self.text_modal = Some(TextInputModal {
                    kind: TextModalKind::RenameFile(p),
                    title: "重命名".into(),
                    subtitle: format!("原名称：{fname}"),
                    placeholder: "输入新文件名".into(),
                    confirm_label: "重命名".into(),
                    destructive: false,
                    text: fname,
                });
            }
            Action::OpenNewFolderModal => {
                self.kb.reset();
                self.text_modal = Some(TextInputModal {
                    kind: TextModalKind::NewFolder,
                    title: "新建文件夹".into(),
                    subtitle: format!("创建位置：{}", self.current_dir.display()),
                    placeholder: "输入文件夹名称".into(),
                    confirm_label: "创建".into(),
                    destructive: false,
                    text: String::new(),
                });
            }
            Action::OpenFormatDataModal => {
                self.kb.reset();
                self.text_modal = Some(TextInputModal {
                    kind: TextModalKind::FormatDataConfirm,
                    title: "格式化 Data 确认".into(),
                    subtitle: "将彻底格式化 /data 并清空全部个人数据与加密密钥。请输入 yes 继续：".into(),
                    placeholder: "输入 yes 以确认".into(),
                    confirm_label: "格式化".into(),
                    destructive: true,
                    text: String::new(),
                });
            }
            Action::CancelTextModal => {
                self.text_modal = None;
                self.kb.reset();
            }
            Action::SubmitTextModal => {
                if let Some(modal) = self.text_modal.clone() {
                    let val = modal.text.trim().to_string();
                    match modal.kind {
                        TextModalKind::RenameFile(src) => {
                            if val.is_empty() || val.contains('/') {
                                self.toast = Some("文件名不能为空且不能包含 /".into());
                                return;
                            }
                            self.text_modal = None;
                            self.kb.reset();
                            if self.async_jobs {
                                self.start_bg_job("重命名".into(), BgJob::Rename(src, val));
                                return;
                            }
                            match backend.rename_path(&src, &val) {
                                Ok(msg) => self.toast = Some(msg),
                                Err(e) => self.toast = Some(format!("重命名失败: {e}")),
                            }
                        }
                        TextModalKind::NewFolder => {
                            if val.is_empty() || val.contains('/') {
                                self.toast = Some("文件夹名不能为空且不能包含 /".into());
                                return;
                            }
                            self.text_modal = None;
                            self.kb.reset();
                            match backend.create_dir(&self.current_dir, &val) {
                                Ok(msg) => self.toast = Some(msg),
                                Err(e) => self.toast = Some(format!("新建失败: {e}")),
                            }
                        }
                        TextModalKind::FormatDataConfirm => {
                            if val.eq_ignore_ascii_case("yes") {
                                self.text_modal = None;
                                self.kb.reset();
                                if self.async_jobs {
                                    self.start_bg_job(
                                        "格式化 Data".into(),
                                        BgJob::Wipe(vec!["格式化 Data".into()]),
                                    );
                                    return;
                                }
                                match backend.wipe_target("格式化 Data") {
                                    Ok(msg) => self.toast = Some(msg),
                                    Err(e) => self.toast = Some(format!("格式化失败: {e}")),
                                }
                            } else {
                                self.toast = Some("请输入 yes 以确认格式化 Data".into());
                            }
                        }
                        TextModalKind::RestoreData(path, selected) => {
                            if val != "restore" {
                                self.toast = Some("请输入 restore 确认恢复".into());
                                return;
                            }
                            self.text_modal = None;
                            self.kb.reset();
                            self.enter_flash_console("恢复 Data".into(),
                                vec!["[Meridian] 校验完成后将覆盖所选数据".into()], false);
                            self.flash_post_actions = false;
                            self.pending_restore = Some((path, selected));
                        }
                        TextModalKind::BackupName => {
                            if val.contains('/') || val.contains("..") {
                                self.toast = Some("备份名称不能包含 / 或 ..".into());
                                return;
                            }
                            let final_name = if val.is_empty() {
                                NoonAdvice::backup_timestamp_with_tz(self.tz_hours)
                            } else {
                                val
                            };
                            let parts = self.backup_selected.clone();
                            self.text_modal = None;
                            self.kb.reset();
                            self.enter_flash_console(
                                format!("备份 · {final_name}"),
                                vec![format!(
                                    "[Meridian] 准备备份 {} 个分区至 {final_name}...",
                                    parts.len()
                                )],
                                false,
                            );
                            self.pending_backup = Some((parts, final_name));
                        }
                    }
                }
            }
            Action::ComputeFileHash(p) => {
                self.file_selected = None;
                if self.async_jobs {
                    let fname = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                    self.start_bg_job(format!("校验和 · {fname}"), BgJob::Hash(p));
                    return;
                }
                let fname = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                match backend.compute_file_hashes(&p) {
                    Ok((md5, sha256)) => {
                        self.info_dialog = Some(InfoDialog {
                            title: format!("校验和 · {fname}"),
                            rows: vec![
                                ("MD5".into(), md5),
                                ("SHA-256".into(), sha256),
                            ],
                        });
                    }
                    Err(e) => self.toast = Some(format!("计算校验和失败: {e}")),
                }
            }
            Action::CloseInfoDialog => {
                self.info_dialog = None;
            }
            Action::ExtractZip(p) => {
                self.file_selected = None;
                if self.async_jobs {
                    let fname = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                    self.start_bg_job(format!("解压 · {fname}"), BgJob::ExtractZip(p));
                    return;
                }
                match backend.extract_zip(&p) {
                    Ok(msg) => self.toast = Some(msg),
                    Err(e) => self.toast = Some(format!("解压失败: {e}")),
                }
            }
            Action::SetFileSort(mode) => {
                if self.file_sort == mode {
                    self.file_sort_desc = !self.file_sort_desc;
                } else {
                    self.file_sort = mode;
                    self.file_sort_desc = false;
                }
                self.scroll_y = 0.0;
            }
            Action::QueueAdd(p) => {
                self.file_selected = None;
                if self.flash_queue.iter().any(|x| x == &p) {
                    self.toast = Some("该包已在刷机队列中".into());
                } else {
                    let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                    self.flash_queue.push(p);
                    self.toast = Some(format!("已加入队列 ({})：{name}", self.flash_queue.len()));
                }
            }
            Action::QueueClear => {
                self.flash_queue.clear();
                self.toast = Some("已清空刷机队列".into());
            }
            Action::QueueFlashAll => {
                if !self.flash_queue.is_empty() {
                    let cnt = self.flash_queue.len();
                    let queue = std::mem::take(&mut self.flash_queue);
                    self.enter_flash_console(
                        format!("队列连刷 ({cnt} 个包)"),
                        vec![format!("[Meridian] 准备连续刷入 {cnt} 个队列包...")],
                        false,
                    );
                    self.pending_flash_queue = queue;
                }
            }
            Action::OpenImgPicker(p) => {
                self.file_selected = None;
                let parts = backend.flashable_partitions();
                let guessed = Self::guess_img_partition(&p, &parts);
                self.img_picker = Some(ImgPickerState {
                    path: p,
                    selected_part: guessed,
                    slot_mode: "current".into(),
                });
            }
            Action::ImgPickerSelectPart(part) => {
                if let Some(pk) = &mut self.img_picker {
                    pk.selected_part = part;
                }
            }
            Action::ImgPickerSelectSlot(slot) => {
                if let Some(pk) = &mut self.img_picker {
                    pk.slot_mode = slot;
                }
            }
            Action::ImgPickerCancel => {
                self.img_picker = None;
            }
            Action::ImgPickerConfirm => {
                if let Some(pk) = self.img_picker.take() {
                    let name = pk.path.file_name().unwrap_or_default().to_string_lossy().to_string();
                    let slot_label = match pk.slot_mode.as_str() {
                        "_a" => " [Slot A]",
                        "_b" => " [Slot B]",
                        "both" => " [Slot A+B]",
                        _ => "",
                    };
                    self.enter_flash_console(
                        format!("刷入镜像 -> {}{}", pk.selected_part, slot_label),
                        vec![format!("[Meridian] 准备刷入镜像 {name} -> {}{}...", pk.selected_part, slot_label)],
                        false,
                    );
                    self.pending_flash_img = Some((pk.path, pk.selected_part, pk.slot_mode));
                }
            }
            Action::CancelSideload => {
                if self.flash_running && self.flash_is_sideload {
                    self.flash_cancel_requested = true;
                    self.flash_logs.push("[Sideload] 正在取消 minadbd 并恢复 ADB...".into());
                    self.toast = Some("正在取消 ADB Sideload...".into());
                }
            }
            Action::FsckPartition(mp) if self.async_jobs => {
                self.start_bg_job(format!("文件系统检查 · {mp}"), BgJob::Fsck(mp));
            }
            Action::FsckPartition(mp) => match backend.fsck_partition(&mp) {
                Ok(msg) => {
                    self.fsck_results.push(format!("[OK] {msg}"));
                    if self.fsck_results.len() > 20 {
                        self.fsck_results.remove(0);
                    }
                    self.toast = Some(msg);
                }
                Err(e) => {
                    let msg = format!("[ERR] {mp}: {e}");
                    self.fsck_results.push(msg);
                    if self.fsck_results.len() > 20 {
                        self.fsck_results.remove(0);
                    }
                    self.toast = Some(format!("检查失败: {e}"));
                }
            },
            Action::ToggleBackupCompress => {
                self.backup_compress = !self.backup_compress;
                self.toast = Some(if self.backup_compress {
                    "已开启 gzip 压缩备份 + SHA256 校验".into()
                } else {
                    "已关闭压缩，仍校验 SHA256".into()
                });
            }
            Action::ToggleBackupToOtg => {
                self.backup_to_otg = !self.backup_to_otg;
                self.toast = Some(if self.backup_to_otg {
                    "备份目标：USB-OTG (/usb_otg/Meridian/Backups)".into()
                } else {
                    "备份目标：内置存储 (/sdcard/Meridian/Backups)".into()
                });
            }
            Action::ClearLockCredentials => match backend.clear_lockscreen_credentials() {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("清除失败: {e}")),
            },
            Action::DeleteFile(p) if self.async_jobs => {
                self.file_selected = None;
                self.start_bg_job("删除".into(), BgJob::Delete(vec![p]));
            }
            Action::DeleteFile(p) => match backend.delete_path(&p) {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("删除失败: {e}")),
            },
            Action::ExportLogs => match backend.export_logs() {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("导出失败: {e}")),
            },
            Action::ToggleSelinux => match backend.toggle_selinux() {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("SELinux 切换失败: {e}")),
            },
            Action::ToggleMtp => match backend.toggle_mtp() {
                Ok(on) => {
                    self.qp_sheet_key = None;
                    self.toast = Some(if on {
                        "MTP 文件传输已开启 (mtp,adb)".into()
                    } else {
                        "MTP 文件传输已关闭 (仅 ADB)".into()
                    });
                }
                Err(e) => self.toast = Some(format!("MTP 切换失败: {e}")),
            },
            Action::ToggleWebServer if self.async_jobs => {
                self.pending_web_toggle = true;
            }
            Action::ToggleWebServer => match backend.toggle_web_server() {
                Ok(st) => {
                    self.toast = Some(if st.running {
                        format!("无线文件服务已开启：{}", st.url)
                    } else {
                        "无线文件服务已关闭".into()
                    });
                }
                Err(e) => self.toast = Some(format!("无线文件服务切换失败: {e}")),
            },
            Action::ToggleModule(id) => match backend.toggle_module(&id) {
                Ok(en) => self.toast = Some(format!("模块 {} {}", id, if en { "已启用" } else { "已禁用" })),
                Err(e) => self.toast = Some(format!("操作失败: {e}")),
            },
            Action::RemoveModule(id) => match backend.remove_module(&id) {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("卸载失败: {e}")),
            },
            Action::ModulesSafeMode => match backend.set_all_modules_enabled(false) {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("安全模式失败: {e}")),
            },
            Action::ModulesEnableAll => match backend.set_all_modules_enabled(true) {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("启用失败: {e}")),
            },
            Action::PatchVbmetaFlags(flags) => match backend.patch_vbmeta_flags(flags) {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("修补 VBMeta 失败: {e}")),
            },
            Action::ToggleBackupPart(name) => {
                if let Some(pos) = self.backup_selected.iter().position(|x| x == &name) {
                    self.backup_selected.remove(pos);
                } else {
                    self.backup_selected.push(name);
                }
            }
            Action::OpenBackupNameModal => {
                if self.backup_selected.is_empty() {
                    self.toast = Some("请先选择至少一个分区".into());
                } else {
                    let def_name = NoonAdvice::backup_timestamp_with_tz(self.tz_hours);
                    self.kb.reset();
                    self.text_modal = Some(TextInputModal {
                        kind: TextModalKind::BackupName,
                        title: "备份名称".into(),
                        subtitle: format!(
                            "已选 {} 个分区，可使用默认时间戳或自定义名称：",
                            self.backup_selected.len()
                        ),
                        placeholder: "输入备份目录名称".into(),
                        confirm_label: "开始备份".into(),
                        destructive: false,
                        text: def_name,
                    });
                }
            }
            Action::CreateBackup => {
                self.execute_action(Action::OpenBackupNameModal, backend);
            }
            Action::DeleteBackup(dir) if self.async_jobs => {
                self.start_bg_job("删除备份".into(), BgJob::DeleteBackup(dir));
            }
            Action::DeleteBackup(dir) => match backend.delete_backup(&dir) {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("删除失败: {e}")),
            },
            Action::OpenRestorePicker(snap) => {
                let selected_parts: Vec<String> =
                    snap.partitions.iter().map(|(n, _)| n.clone()).collect();
                self.restore_picker = Some(RestorePickerState {
                    snapshot: snap,
                    selected_parts,
                });
            }
            Action::RestorePickerTogglePart(part) => {
                if let Some(rp) = &mut self.restore_picker {
                    if let Some(pos) = rp.selected_parts.iter().position(|x| x == &part) {
                        rp.selected_parts.remove(pos);
                    } else {
                        rp.selected_parts.push(part);
                    }
                }
            }
            Action::RestorePickerCancel => {
                self.restore_picker = None;
            }
            Action::RestorePickerConfirm => {
                if let Some(rp) = self.restore_picker.take() {
                    let selected = rp.selected_parts;
                    if selected.iter().any(|p| p == "data") {
                        self.kb.reset();
                        self.text_modal = Some(TextInputModal::restore_data(rp.snapshot.path, selected));
                        return;
                    }
                    let name = rp.snapshot.name;
                    self.enter_flash_console(
                        format!("恢复 · {name}"),
                        vec![format!(
                            "[Meridian] 准备从 {name} 恢复 {} 个分区...",
                            selected.len()
                        )],
                        false,
                    );
                    self.pending_restore = Some((rp.snapshot.path, selected));
                }
            }
            Action::StartAdbSideload => {
                self.enter_flash_console(
                    "ADB Sideload 线刷".into(),
                    vec![
                        "[Meridian] 正在启动 ADB Sideload...".into(),
                        "请在电脑端执行: adb sideload <刷机包.zip>".into(),
                    ],
                    true,
                );
                self.pending_sideload = true;
            }
            Action::SwitchSlot(slot) if self.async_jobs => {
                self.start_bg_job("切换启动槽位".into(), BgJob::SwitchSlot(slot));
            }
            Action::SwitchSlot(slot) => match backend.set_active_slot(&slot) {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("槽位切换失败: {e}")),
            },
            Action::SyncRecoveryToInactiveSlot if self.async_jobs => {
                self.start_bg_job("同步 Recovery 到另一槽位".into(), BgJob::SyncRecoverySlot);
            }
            Action::SyncRecoveryToInactiveSlot => {
                match backend.sync_recovery_to_inactive_slot(&mut |_| {}) {
                    Ok(msg) => self.toast = Some(msg),
                    Err(e) => self.toast = Some(format!("同步失败: {e}")),
                }
            }
            Action::WifiScan => {
                let _ = backend.wifi_scan();
            }
            Action::WifiToggle => {
                let st = backend.wifi_status();
                let next = !st.available;
                if !next {
                    self.wifi_selected_ssid = None;
                    self.wifi_password.clear();
                }
                let _ = backend.wifi_set_enabled(next);
            }
            Action::WifiSelect(ssid) => {
                self.wifi_selected_ssid = Some(ssid.clone());
                self.wifi_password.clear();
                self.kb.reset();
                let nets = backend.wifi_cached_networks();
                let secured = nets
                    .iter()
                    .find(|n| n.ssid == ssid)
                    .map(|n| n.secured)
                    .unwrap_or(true);
                if !secured {
                    match backend.wifi_connect(&ssid, "") {
                        Ok(msg) => {
                            self.wifi_selected_ssid = None;
                            self.toast = Some(msg);
                        }
                        Err(e) => self.toast = Some(format!("连接失败: {e}")),
                    }
                }
            }
            Action::WifiCancelSelect => {
                self.wifi_selected_ssid = None;
                self.wifi_password.clear();
                self.kb.reset();
            }
            Action::KbChar(s) => {
                if let Some(modal) = &mut self.text_modal {
                    if modal.text.len() < 128 {
                        modal.text.push_str(s);
                        self.kb.on_char_inserted();
                    }
                } else if self.wifi_selected_ssid.is_some() {
                    if self.wifi_password.len() < 64 {
                        self.wifi_password.push_str(s);
                        self.kb.on_char_inserted();
                    }
                } else if self.page == Page::Decrypt {
                    if self.decrypt.input.len() < 64 {
                        self.decrypt.input.push_str(s);
                        self.decrypt.error_msg = None;
                        self.kb.on_char_inserted();
                    }
                } else if self.page == Page::Terminal && self.term_input.len() < 256 {
                    self.term_input.push_str(s);
                    self.kb.on_char_inserted();
                }
            }
            Action::KbBackspace => {
                if let Some(modal) = &mut self.text_modal {
                    modal.text.pop();
                } else if self.wifi_selected_ssid.is_some() {
                    self.wifi_password.pop();
                } else if self.page == Page::Decrypt {
                    self.decrypt.input.pop();
                    self.decrypt.error_msg = None;
                } else if self.page == Page::Terminal {
                    self.term_input.pop();
                }
            }
            Action::KbShift => {
                self.kb.tap_shift();
            }
            Action::KbToggleSymMain => {
                self.kb.toggle_symbols_main();
            }
            Action::KbToggleSymPage => {
                self.kb.toggle_symbols_page();
            }
            Action::OpenDecryptPage => {
                if let meridian_core::fbe::FbeState::LockedNeedsCredential(p) = backend.fbe_state() {
                    self.decrypt.apply_prompt(&p);
                }
                self.decrypt.clear_secret();
                self.decrypt.error_msg = None;
                self.kb.reset();
                self.page_stack.push(self.page.clone());
                self.page = Page::Decrypt;
                self.scroll_y = 0.0;
            }
            Action::DecryptSetMode(mode) => {
                self.decrypt.mode = mode;
                self.decrypt.clear_secret();
                self.decrypt.error_msg = None;
                self.kb.reset();
            }
            Action::DecryptPinDigit(d) => {
                if !self.decrypt.is_throttled() && self.decrypt.input.len() < 16 {
                    self.decrypt.input.push_str(d);
                    self.decrypt.error_msg = None;
                }
            }
            Action::DecryptClear => {
                self.decrypt.clear_secret();
                self.decrypt.error_msg = None;
            }
            Action::DecryptTogglePlaintext => {
                self.decrypt.show_plaintext = !self.decrypt.show_plaintext;
            }
            Action::DecryptSubmit => {
                self.submit_decrypt_credential(backend);
            }
            Action::DecryptSkip => {
                self.decrypt.clear_secret();
                self.decrypt.skipped = true;
                self.kb.reset();
                self.page_stack.clear();
                self.page = Page::Home;
                self.scroll_y = 0.0;
                self.toast = Some("已跳过解密，可在「分区挂载」随时解锁 Data".into());
            }
            Action::Noop => {}
            Action::WifiConnect => {
                if let Some(ssid) = self.wifi_selected_ssid.clone() {
                    let pw = self.wifi_password.clone();
                    match backend.wifi_connect(&ssid, &pw) {
                        Ok(msg) => {
                            self.wifi_selected_ssid = None;
                            self.wifi_password.clear();
                            self.kb.reset();
                            self.toast = Some(msg);
                        }
                        Err(e) => self.toast = Some(format!("连接失败: {e}")),
                    }
                }
            }
            Action::RestoreBackup(dir) => match backend.restore_backup(&dir) {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("恢复失败: {e}")),
            },
            Action::TermExec => {
                let cmd = self.term_input.trim().to_string();
                self.term_input.clear();
                self.term_hist_idx = None;
                self.term_scroll_offset = 0.0;
                if !cmd.is_empty() {
                    if self.term_history.last().map(|s| s.as_str()) != Some(cmd.as_str()) {
                        self.term_history.push(cmd.clone());
                        if self.term_history.len() > 100 {
                            self.term_history.remove(0);
                        }
                    }
                    self.exec_terminal_command(&cmd, backend);
                }
            }
            Action::TermQuickCmd(cmd) => {
                self.term_scroll_offset = 0.0;
                self.exec_terminal_command(cmd, backend);
            }
            Action::TermHistoryPrev => {
                if !self.term_history.is_empty() {
                    let next_idx = match self.term_hist_idx {
                        None => self.term_history.len() - 1,
                        Some(0) => 0,
                        Some(i) => i - 1,
                    };
                    self.term_hist_idx = Some(next_idx);
                    self.term_input = self.term_history[next_idx].clone();
                }
            }
            Action::TermHistoryNext => {
                if let Some(i) = self.term_hist_idx {
                    if i + 1 < self.term_history.len() {
                        self.term_hist_idx = Some(i + 1);
                        self.term_input = self.term_history[i + 1].clone();
                    } else {
                        self.term_hist_idx = None;
                        self.term_input.clear();
                    }
                }
            }
            Action::TermTabComplete => {
                self.term_tab_complete(backend);
            }
            Action::TermInterrupt => {
                if self.term_running {
                    self.term_interrupt_requested = true;
                    self.push_term_line("^C".into());
                }
            }
            Action::ToggleMount(mp) => match backend.toggle_mount(&mp) {
                Ok(m) => self.toast = Some(format!("{} {}", mp, if m { "已挂载" } else { "已卸载" })),
                Err(e) => self.toast = Some(format!("挂载失败: {e}")),
            },
            Action::FlashFile(path) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                self.enter_flash_console(
                    format!("刷入 {name}"),
                    vec![format!("[Meridian] 正在准备刷入 {name}...")],
                    false,
                );
                self.pending_flash = Some(path);
            }
            Action::Wipe(target) if self.async_jobs => {
                self.start_bg_job(format!("清除 · {target}"), BgJob::Wipe(vec![target]));
            }
            Action::Wipe(target) => match backend.wipe_target(&target) {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("清除失败: {e}")),
            },
            Action::ToggleAdvWipe(target) => {
                if let Some(pos) = self.adv_wipe_selected.iter().position(|x| x == &target) {
                    self.adv_wipe_selected.remove(pos);
                } else {
                    self.adv_wipe_selected.push(target);
                }
            }
            Action::ExecuteAdvWipe => {
                let targets = self.adv_wipe_selected.clone();
                if self.async_jobs {
                    self.start_bg_job(format!("高级清除 ({} 项)", targets.len()), BgJob::Wipe(targets));
                    return;
                }
                match backend.wipe_targets_multi(&targets) {
                    Ok(msg) => self.toast = Some(msg),
                    Err(e) => self.toast = Some(format!("高级清除失败: {e}")),
                }
            }
            Action::Reboot(target) => match backend.reboot(target) {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("重启失败: {e}")),
            },
            Action::ToggleColorMode => {
                self.mode = match self.mode {
                    ColorMode::Dark => ColorMode::Light,
                    ColorMode::Light => ColorMode::Dark,
                };
                self.qp_backdrop = None;
                self.qp_backdrop_prewarm = None;
                self.settings_dirty = true;
            }
            Action::SetColorMode(target_mode) => {
                if self.mode != target_mode {
                    self.mode = target_mode;
                    self.qp_backdrop = None;
                    self.qp_backdrop_prewarm = None;
                    self.settings_dirty = true;
                }
            }
            Action::ToggleSkinStyle => {
                // UI style is locked automatically by device brand to avoid shallow recoloring
                self.toast = Some("界面风格已按设备品牌自动锁定".into());
            }
            Action::CycleTimezone => {
                self.tz_hours = match self.tz_hours {
                    8 => 0,
                    0 => 9,
                    _ => 8,
                };
                self.toast = Some(format!("时区已切换为 UTC{:+}", self.tz_hours));
                self.settings_dirty = true;
            }
            Action::SetTimezone(tz) => {
                self.tz_hours = tz.clamp(-12, 14);
                self.settings_dirty = true;
            }
            Action::CycleScreenTimeout => {
                self.screen_timeout_secs = match self.screen_timeout_secs {
                    30 => 60,
                    60 => 120,
                    120 => 300,
                    300 => 0,
                    _ => 30,
                };
                let label = Self::timeout_label(self.screen_timeout_secs);
                self.toast = Some(format!("屏幕自动熄灭：{label}"));
                self.settings_dirty = true;
            }
            Action::SetScreenTimeout(secs) => {
                self.screen_timeout_secs = secs;
                self.settings_dirty = true;
            }
            Action::ToggleLockscreen => {
                self.lockscreen_enabled = !self.lockscreen_enabled;
                self.settings_dirty = true;
            }
            Action::EnterFastbootd => {
                match backend.start_fastbootd() {
                    Ok(msg) => {
                        if self.page != Page::Fastbootd {
                            self.page_stack.push(self.page.clone());
                        }
                        self.page = Page::Fastbootd;
                        self.scroll_y = 0.0;
                        self.toast = Some(msg);
                    }
                    Err(e) => self.toast = Some(format!("启动 Fastbootd 失败: {e}")),
                }
            }
            Action::ExitFastbootd => {
                match backend.stop_fastbootd() {
                    Ok(msg) => {
                        self.page = self.page_stack.pop().unwrap_or(Page::Home);
                        self.scroll_y = 0.0;
                        self.toast = Some(msg);
                    }
                    Err(e) => {
                        self.page = self.page_stack.pop().unwrap_or(Page::Home);
                        self.toast = Some(format!("退出 Fastbootd: {e}"));
                    }
                }
            }
            Action::ToggleMountRoMode => {
                self.mount_read_only = !self.mount_read_only;
                match backend.remount_partition("/data", self.mount_read_only) {
                    Ok(msg) => self.toast = Some(msg),
                    Err(e) => self.toast = Some(format!("切换失败: {e}")),
                }
            }
            Action::ToggleFileMultiSelect => {
                self.file_multi_select = !self.file_multi_select;
                self.file_checked.clear();
                self.file_selected = None;
            }
            Action::ToggleFileChecked(p) => {
                if let Some(pos) = self.file_checked.iter().position(|x| x == &p) {
                    self.file_checked.remove(pos);
                } else {
                    self.file_checked.push(p);
                }
            }
            Action::DeleteCheckedFiles => {
                let items = std::mem::take(&mut self.file_checked);
                if self.async_jobs {
                    self.file_multi_select = false;
                    self.start_bg_job("批量删除".into(), BgJob::Delete(items));
                    return;
                }
                let mut ok = 0usize;
                for p in items {
                    if backend.delete_path(&p).is_ok() {
                        ok += 1;
                    }
                }
                self.file_multi_select = false;
                self.toast = Some(format!("已批量删除 {ok} 项"));
            }
            Action::CopyCheckedFiles => {
                if self.file_checked.is_empty() {
                    self.toast = Some("请先勾选文件".into());
                } else {
                    let n = self.file_checked.len();
                    self.file_clipboard = std::mem::take(&mut self.file_checked);
                    self.file_clipboard_move = false;
                    self.file_multi_select = false;
                    self.toast = Some(format!("已复制 {n} 项，进入目标目录点击粘贴"));
                }
            }
            Action::MoveCheckedFiles => {
                if self.file_checked.is_empty() {
                    self.toast = Some("请先勾选文件".into());
                } else {
                    let n = self.file_checked.len();
                    self.file_clipboard = std::mem::take(&mut self.file_checked);
                    self.file_clipboard_move = true;
                    self.file_multi_select = false;
                    self.toast = Some(format!("已剪切 {n} 项，进入目标目录点击粘贴"));
                }
            }
            Action::SetLogFilter(flt) => {
                self.log_filter = flt;
                self.scroll_y = 0.0;
            }
            Action::ExportCurrentRecovery if self.async_jobs => {
                self.start_bg_job("导出 Recovery 镜像".into(), BgJob::ExportRecovery);
            }
            Action::ExportCurrentRecovery => match backend.export_current_recovery() {
                Ok(msg) => self.toast = Some(msg),
                Err(e) => self.toast = Some(format!("导出失败: {e}")),
            },
            Action::TapVersionEgg => {
                self.egg_taps = self.egg_taps.saturating_add(1);
                if self.egg_taps >= 5 {
                    self.egg_taps = 0;
                    let (real_advice, _) = NoonAdvice::now_with_tz(self.tz_hours);
                    let advice = self.noon_override.unwrap_or(real_advice);
                    self.toast = Some(advice.easter_egg_zh().to_string());
                } else if self.egg_taps >= 3 {
                    self.toast = Some(format!("再点 {} 次查看 Meridian 彩蛋", 5 - self.egg_taps));
                }
            }
            Action::ToolPlaceholder(name) => {
                self.toast = Some(format!("{name}将在后续版本接入实机能力"));
            }
            Action::ConfirmDialog | Action::CancelDialog => {}
            Action::DismissToast => self.toast = None,
        }
    }

    /// Synchronize UI page with backend FBEv2 state (auto-enters `Page::Decrypt` when locked
    /// unless the user explicitly skipped; returns to `Page::Home` once unlocked).
    pub fn sync_fbe_from_backend(&mut self, backend: &dyn PlatformBackend) {
        match backend.fbe_state() {
            meridian_core::fbe::FbeState::LockedNeedsCredential(prompt) => {
                self.decrypt.apply_prompt(&prompt);
                if !self.decrypt.skipped && self.page == Page::Home {
                    self.page = Page::Decrypt;
                    self.scroll_y = 0.0;
                }
            }
            meridian_core::fbe::FbeState::Unlocked | meridian_core::fbe::FbeState::Unencrypted => {
                if self.page == Page::Decrypt {
                    self.decrypt.clear_secret();
                    self.decrypt.error_msg = None;
                    self.kb.reset();
                    self.page_stack.clear();
                    self.page = Page::Home;
                    self.scroll_y = 0.0;
                    self.toast = Some("Data 已成功解密".into());
                }
            }
            _ => {}
        }
    }

    fn apply_decrypt_result(
        &mut self,
        res: meridian_core::fbe::UnlockResult,
        backend: &mut dyn PlatformBackend,
    ) {
        self.decrypt.verifying = false;
        match res {
            meridian_core::fbe::UnlockResult::Success => {
                self.decrypt.clear_secret();
                self.decrypt.error_msg = None;
                self.decrypt.throttle_until = None;
                self.invalidate_caches();
                // A result may arrive after Skip while a different task is active.
                if self.page != Page::Decrypt {
                    return;
                }
                self.kb.reset();
                self.page_stack.clear();
                self.page = Page::Home;
                self.scroll_y = 0.0;
                self.toast = Some("Data 解密成功，已挂载内置存储".into());
                if self.haptic_enabled {
                    backend.vibrate(self.haptic_pct.min(55).max(24), 18);
                }
            }
            meridian_core::fbe::UnlockResult::WrongCredential {
                throttle_ms,
                message,
            } => {
                self.decrypt.failed_attempts = self.decrypt.failed_attempts.saturating_add(1);
                self.decrypt.trigger_error(message, throttle_ms);
                if self.haptic_enabled {
                    backend.vibrate(self.haptic_pct.min(80).max(36), 28);
                }
            }
            meridian_core::fbe::UnlockResult::Throttled { throttle_ms } => {
                self.decrypt
                    .trigger_error("硬件防爆破冷却中，请稍后重试".into(), throttle_ms);
                if self.haptic_enabled {
                    backend.vibrate(self.haptic_pct.min(75).max(32), 26);
                }
            }
            meridian_core::fbe::UnlockResult::Error(msg) => {
                self.decrypt.trigger_error(msg, 0);
                if self.haptic_enabled {
                    backend.vibrate(self.haptic_pct.min(70).max(30), 24);
                }
            }
        }
    }

    pub fn poll_fbe_unlock_result(&mut self, backend: &mut dyn PlatformBackend) {
        if let Some(res) = backend.take_fbe_unlock_result() {
            self.apply_decrypt_result(res, backend);
        } else {
            self.decrypt.verifying = backend.fbe_verifying();
        }
    }

    fn submit_decrypt_credential(&mut self, backend: &mut dyn PlatformBackend) {
        if self.decrypt.is_throttled() || self.decrypt.verifying {
            return;
        }
        let Some(cred) = self.decrypt.build_credential() else {
            self.decrypt.trigger_error("请输入完整的锁屏凭据".into(), 0);
            if self.haptic_enabled {
                backend.vibrate(self.haptic_pct.min(60).max(28), 20);
            }
            return;
        };
        if let Some(immediate_res) = backend.submit_fbe_credential_async(&cred) {
            self.apply_decrypt_result(immediate_res, backend);
        } else {
            // Real-device async path: keep 120Hz UI responsive with verifying animation
            self.decrypt.clear_secret();
            self.kb.reset();
            self.decrypt.verifying = true;
            self.decrypt.error_msg = None;
        }
    }

    pub fn invalidate_caches(&mut self) {
        let previous = std::mem::take(&mut self.ui_cache);
        if self.async_jobs {
            self.ui_cache.backups = previous.backups;
            self.ui_cache.backup_parts = previous.backup_parts;
            self.ui_cache.raw_dir = previous.raw_dir;
            self.ui_cache.sorted_dir = previous.sorted_dir;
        }
    }

    /// Expire render caches every 2.5s so external changes (MTP, USB-OTG, adb push) still appear.
    fn refresh_cache_epoch(&mut self) {
        let now = std::time::Instant::now();
        let fresh = self
            .ui_cache
            .born
            .map(|t| now.duration_since(t) < std::time::Duration::from_millis(2500))
            .unwrap_or(false);
        if !fresh {
            self.invalidate_caches();
            self.ui_cache.born = Some(now);
        }
    }

    pub fn sort_entries(mut entries: Vec<FileEntry>, mode: FileSortMode, desc: bool) -> Vec<FileEntry> {
        entries.sort_by(|a, b2| {
            // Directories always listed before files
            b2.is_dir.cmp(&a.is_dir).then_with(|| {
                let ord = match mode {
                    FileSortMode::Name => a.name.to_lowercase().cmp(&b2.name.to_lowercase()),
                    FileSortMode::Size => a.size_bytes.cmp(&b2.size_bytes),
                    FileSortMode::Time => a.modified_secs.cmp(&b2.modified_secs),
                };
                if desc { ord.reverse() } else { ord }
            })
        });
        entries
    }

    pub fn cache_directory(&mut self, dir: PathBuf, entries: Vec<FileEntry>) {
        self.ui_cache.raw_dir = Some((dir, Rc::new(entries)));
        self.ui_cache.sorted_dir = None;
    }

    fn c_raw_dir(&mut self, b: &dyn PlatformBackend) -> Rc<Vec<FileEntry>> {
        if let Some((d, v)) = &self.ui_cache.raw_dir {
            if *d == self.current_dir {
                return v.clone();
            }
        }
        if self.async_jobs {
            return Rc::new(Vec::new());
        }
        let v = Rc::new(b.list_dir(&self.current_dir).unwrap_or_default());
        self.ui_cache.raw_dir = Some((self.current_dir.clone(), v.clone()));
        v
    }

    fn c_sorted_dir(&mut self, b: &dyn PlatformBackend) -> Rc<Vec<FileEntry>> {
        let key = (self.current_dir.clone(), self.file_sort, self.file_sort_desc);
        if let Some((k, v)) = &self.ui_cache.sorted_dir {
            if *k == key {
                return v.clone();
            }
        }
        if self.async_jobs {
            return self.c_raw_dir(b);
        }
        let entries = Self::sort_entries((*self.c_raw_dir(b)).clone(), self.file_sort, self.file_sort_desc);
        let v = Rc::new(entries);
        self.ui_cache.sorted_dir = Some((key, v.clone()));
        v
    }

    pub fn cache_backups(&mut self, parts: Vec<BackupPartition>, snapshots: Vec<BackupSnapshot>) {
        self.backup_selected.retain(|name| parts.iter().any(|p| &p.name == name));
        self.ui_cache.backup_parts = Some(Rc::new(parts));
        self.ui_cache.backups = Some(Rc::new(snapshots));
    }

    fn c_backups(&mut self, b: &dyn PlatformBackend) -> Rc<Vec<BackupSnapshot>> {
        self.ui_cache.backups.get_or_insert_with(|| Rc::new(if self.async_jobs { Vec::new() } else { b.list_backups() })).clone()
    }

    fn c_backup_parts(&mut self, b: &dyn PlatformBackend) -> Rc<Vec<BackupPartition>> {
        self.ui_cache.backup_parts.get_or_insert_with(|| Rc::new(if self.async_jobs { Vec::new() } else { b.backup_partitions_info() })).clone()
    }

    fn c_modules(&mut self, b: &dyn PlatformBackend) -> Rc<Vec<ModuleEntry>> {
        self.ui_cache.modules.get_or_insert_with(|| Rc::new(b.list_modules())).clone()
    }

    fn c_avb(&mut self, b: &dyn PlatformBackend) -> (Option<u32>, Rc<Vec<(String, String)>>) {
        self.ui_cache
            .avb
            .get_or_insert_with(|| (b.vbmeta_flags(), Rc::new(b.avb_details())))
            .clone()
    }

    fn c_flashable(&mut self, b: &dyn PlatformBackend) -> Rc<Vec<FlashablePartition>> {
        self.ui_cache.flashable.get_or_insert_with(|| Rc::new(b.flashable_partitions())).clone()
    }

    fn c_partitions(&mut self, b: &dyn PlatformBackend) -> Rc<Vec<PartitionEntry>> {
        self.ui_cache.partitions.get_or_insert_with(|| Rc::new(b.partitions())).clone()
    }

    fn c_super_layout(&mut self, b: &dyn PlatformBackend) -> Option<Rc<SuperLayoutInfo>> {
        self.ui_cache
            .super_layout
            .get_or_insert_with(|| b.super_layout_info().map(Rc::new))
            .clone()
    }

    fn c_ab(&mut self, b: &dyn PlatformBackend) -> (bool, Option<String>) {
        self.ui_cache.ab.get_or_insert_with(|| (b.is_ab_device(), b.active_slot())).clone()
    }

    fn c_samsung(&mut self, b: &dyn PlatformBackend) -> bool {
        *self.ui_cache.samsung.get_or_insert_with(|| b.is_samsung_device())
    }

    fn c_web(&mut self, b: &dyn PlatformBackend) -> meridian_core::WebServerStatus {
        self.ui_cache.web.get_or_insert_with(|| b.web_server_status()).clone()
    }

    fn c_mtp(&mut self, b: &dyn PlatformBackend) -> bool {
        *self.ui_cache.mtp.get_or_insert_with(|| b.mtp_enabled())
    }

    fn start_bg_job(&mut self, title: String, job: BgJob) {
        self.enter_flash_console(title, vec!["[Meridian] 任务已开始，正在后台执行…".into()], false);
        self.flash_post_actions = false;
        self.pending_job = Some(job);
    }

    pub fn enter_flash_console(&mut self, title: String, initial_logs: Vec<String>, is_sideload: bool) {
        if self.page != Page::FlashConsole {
            self.start_page_transition(1);
            self.page_stack.push(self.page.clone());
            self.page_scroll_stack.push(self.scroll_y);
            if !self.prev_frame_buf.is_empty() {
                if self.page_snap_stack.len() >= 4 {
                    self.page_snap_stack.remove(0);
                }
                self.page_snap_stack.push(self.prev_frame_buf.clone());
            }
        }
        self.page = Page::FlashConsole;
        self.scroll_y = 0.0;
        self.scroll_vel = 0.0;
        self.flash_title = title;
        self.flash_logs = initial_logs.clone();
        self.logs = initial_logs;
        self.flash_log_scroll_offset = 0.0;
        self.flash_running = true;
        self.flash_is_sideload = is_sideload;
        self.flash_cancel_requested = false;
        self.flash_progress = if is_sideload { None } else { Some(0.0) };
        self.flash_started_at = Some(std::time::Instant::now());
        self.flash_elapsed_secs = 0;
        self.flash_finished_ok = None;
        self.flash_post_actions = true;
        self.toast = None;
    }

    fn guess_img_partition(path: &Path, parts: &[meridian_core::FlashablePartition]) -> String {
        let fname = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_lowercase();
        let priority = [
            "vendor_kernel_boot",
            "vendor_boot",
            "init_boot",
            "vbmeta_system",
            "vbmeta_vendor",
            "vbmeta",
            "recovery",
            "boot",
            "dtbo",
            "super",
            "optics",
            "prism",
            "modem",
        ];
        for cand in priority {
            if fname.contains(cand) && parts.iter().any(|p| p.name == cand) {
                return cand.to_string();
            }
        }
        parts.first().map(|p| p.name.clone()).unwrap_or_else(|| "boot".into())
    }

    pub fn normalize_posix_path(base: &Path, input: &str) -> PathBuf {
        let raw = if input.starts_with('/') {
            PathBuf::from(input)
        } else {
            base.join(input)
        };
        let mut out = PathBuf::from("/");
        for comp in raw.components() {
            match comp {
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                    if out.as_os_str().is_empty() {
                        out.push("/");
                    }
                }
                Component::Normal(seg) => out.push(seg),
                Component::Prefix(_) => {}
            }
        }
        if out.as_os_str().is_empty() {
            PathBuf::from("/")
        } else {
            out
        }
    }

    fn truncate_with_ellipsis(c: &Canvas, text: &str, max_w: f32, size_px: f32, bold: bool) -> String {
        if c.measure_text(text, size_px, bold) <= max_w {
            return text.to_string();
        }
        let ell_w = c.measure_text("…", size_px, bold);
        let budget = (max_w - ell_w).max(0.0);
        let mut out = String::new();
        for ch in text.chars() {
            let mut next = out.clone();
            next.push(ch);
            if c.measure_text(&next, size_px, bold) > budget {
                break;
            }
            out.push(ch);
        }
        out.push('…');
        out
    }

    pub fn push_term_line(&mut self, line: String) {
        self.term_lines.push(line);
        if self.term_lines.len() > 500 {
            let drain = self.term_lines.len() - 500;
            self.term_lines.drain(0..drain);
        }
    }

    fn term_prompt_prefix(&self) -> String {
        let s = self.term_cwd.to_string_lossy();
        if s.len() <= 20 {
            format!("{s} $ ")
        } else {
            let tail: String = s.chars().rev().take(17).collect::<String>().chars().rev().collect();
            format!("...{tail} $ ")
        }
    }

    pub fn exec_terminal_command(&mut self, cmd: &str, backend: &mut dyn PlatformBackend) {
        let prompt = format!("{}{}", self.term_prompt_prefix(), cmd);
        self.push_term_line(prompt);
        if cmd == "clear" {
            self.term_lines.clear();
            return;
        }
        // Built-in `cd` handling to maintain persistent `term_cwd`
        if cmd == "cd" || cmd.starts_with("cd ") {
            let arg = cmd.strip_prefix("cd").unwrap_or("").trim();
            let target = if arg.is_empty() || arg == "~" {
                PathBuf::from("/sdcard")
            } else if arg == "-" {
                self.term_prev_cwd.clone()
            } else if let Some(rest) = arg.strip_prefix("~/") {
                Self::normalize_posix_path(Path::new("/sdcard"), rest)
            } else {
                Self::normalize_posix_path(&self.term_cwd, arg)
            };
            // Verify directory exists via backend.list_dir (works on Android & Mock)
            if backend.list_dir(&target).is_ok() {
                self.term_prev_cwd = self.term_cwd.clone();
                self.term_cwd = target;
            } else {
                self.push_term_line(format!("cd: {}: No such directory", target.display()));
            }
            return;
        }
        if cmd == "pwd" {
            let cwd = self.term_cwd.display().to_string();
            self.push_term_line(cwd);
            return;
        }
        if cmd == "fbe-diag" {
            for line in backend.fbe_diagnostic_report().lines() {
                self.push_term_line(line.to_string());
            }
            return;
        }
        if self.async_shell {
            if self.term_running {
                self.push_term_line("! 上一条命令仍在运行，请先点 ^C 中断".into());
                return;
            }
            self.term_running = true;
            self.pending_term_cmd = Some((self.term_cwd.clone(), cmd.to_string()));
            return;
        }
        match backend.run_shell_in_dir(&self.term_cwd, cmd) {
            Ok(lines) => {
                for l in lines {
                    self.push_term_line(l);
                }
            }
            Err(e) => self.push_term_line(format!("ERR: {e}")),
        }
    }

    pub fn term_tab_complete(&mut self, backend: &dyn PlatformBackend) {
        let input = self.term_input.clone();
        let split_at = input
            .rfind(|c: char| c.is_whitespace())
            .map(|i| i + 1)
            .unwrap_or(0);
        let token = &input[split_at..];
        let (dir_prefix, name_prefix) = match token.rfind('/') {
            Some(slash) => (&token[..=slash], &token[slash + 1..]),
            None => ("", token),
        };
        let search_dir = if dir_prefix.is_empty() {
            self.term_cwd.clone()
        } else {
            Self::normalize_posix_path(&self.term_cwd, dir_prefix)
        };
        let Ok(entries) = backend.list_dir(&search_dir) else {
            return;
        };
        let matches: Vec<_> = entries
            .into_iter()
            .filter(|e| e.name.starts_with(name_prefix))
            .collect();
        if matches.is_empty() {
            return;
        }
        if matches.len() == 1 {
            let m = &matches[0];
            let suffix = if m.is_dir { "/" } else { "" };
            self.term_input.truncate(split_at);
            self.term_input.push_str(dir_prefix);
            self.term_input.push_str(&m.name);
            self.term_input.push_str(suffix);
        } else {
            // Longest common prefix among matches
            let first = matches[0].name.as_bytes();
            let mut lcp_len = first.len();
            for m in &matches[1..] {
                let b = m.name.as_bytes();
                let common = first.iter().zip(b.iter()).take_while(|(a, c)| a == c).count();
                lcp_len = lcp_len.min(common);
            }
            while lcp_len > 0 && !matches[0].name.is_char_boundary(lcp_len) {
                lcp_len -= 1;
            }
            let lcp = &matches[0].name[..lcp_len];
            if lcp.len() > name_prefix.len() {
                self.term_input.truncate(split_at);
                self.term_input.push_str(dir_prefix);
                self.term_input.push_str(lcp);
            } else {
                let names: Vec<String> = matches
                    .iter()
                    .take(12)
                    .map(|m| if m.is_dir { format!("{}/", m.name) } else { m.name.clone() })
                    .collect();
                self.push_term_line(names.join("  "));
            }
        }
    }

    pub fn on_drag(
        &mut self,
        start_x: f32,
        start_y: f32,
        x: f32,
        y: f32,
        dy: f32,
        backend: &mut dyn PlatformBackend,
    ) -> bool {
        let dp = dp_scale_for(self.last_screen_w, self.last_screen_h);
        let origin = (start_x as i32, start_y as i32);
        if origin != self.last_gesture_origin {
            self.last_gesture_origin = origin;
            self.gesture_fired = false;
        }

        if self.screen_locked {
            // One UI 9 Lock Screen: 1:1 follow-finger upward swipe to unlock
            let pull_up = (start_y - y).max(0.0);
            if pull_up > dp * 4.0 || self.lock_dragging {
                self.lock_dragging = true;
                self.lock_unlocking = false;
                let prog = (pull_up / (dp * 220.0)).clamp(0.0, 1.0);
                self.lock_drag = prog;
                if prog >= 0.28 && !self.lock_ticked {
                    self.lock_ticked = true;
                    if self.haptic_enabled {
                        backend.vibrate(self.haptic_pct.min(45).max(20), 12);
                    }
                } else if prog < 0.20 {
                    self.lock_ticked = false;
                }
                return true;
            }
            return false;
        }

        if self.quick_panel_open || (self.is_hyperos() && self.page == Page::Settings) {
            let has_auto_btn = self.quick_panel_open;
            // Live brightness slider drag (excludes right-side 'A' Auto toggle button in Quick Panel)
            if let Some(s) = self.brightness_slider {
                let usable_w = if has_auto_btn { (s.w - dp * 42.0).max(1.0) } else { s.w.max(1.0) };
                if start_x >= s.x - 16.0
                    && start_x <= s.x + usable_w
                    && start_y >= s.y - 16.0
                    && start_y <= s.y + s.h + 16.0
                {
                    let pct = (((x - s.x) / usable_w).clamp(0.01, 1.0) * 100.0).round().max(1.0) as u8;
                    if pct != self.brightness_pct {
                        self.brightness_pct = pct;
                        self.brightness_user_adjusted = true;
                        self.settings_dirty = true;
                        backend.set_brightness(self.brightness_pct);
                        return true;
                    }
                    return false;
                }
            }
            // Live haptic strength slider drag
            if let Some(s) = self.haptic_slider {
                if start_x >= s.x - 16.0
                    && start_x <= s.x + s.w + 16.0
                    && start_y >= s.y - 16.0
                    && start_y <= s.y + s.h + 16.0
                {
                    let pct = (((x - s.x) / s.w.max(1.0)).clamp(0.0, 1.0) * 100.0).round() as u8;
                    if pct != self.haptic_pct {
                        self.haptic_pct = pct;
                        self.haptic_enabled = pct > 0;
                        self.settings_dirty = true;
                        backend.vibrate(self.haptic_pct, 18);
                        return true;
                    }
                    return false;
                }
            }
            if self.quick_panel_open {
                // Real-time 1:1 upward drag to close Quick Panel
                if start_y - y > dp * 12.0 {
                    let sheet_h = dp * 468.0;
                    self.qp_dragging = true;
                    self.qp_anim = (1.0 - (start_y - y) / sheet_h).clamp(0.0, 1.0);
                    return true;
                }
                return false;
            }
        }

        // Full-screen gesture 1: Real-time 1:1 pull down from top status bar -> Quick Panel
        if start_y < dp * 54.0 && y > start_y + dp * 8.0 {
            let sheet_h = dp * 468.0;
            self.qp_dragging = true;
            self.qp_anim = ((y - start_y) / sheet_h).clamp(0.0, 1.0);
            return true;
        }

        // Pattern unlock drawing on Page::Decrypt (consumes drag inside grid before edge-back/scroll)
        if self.page == Page::Decrypt && !self.decrypt.verifying && !self.decrypt.is_throttled() {
            if let Some((gx, gy, gw, gh)) = self.decrypt.pattern_grid_rect {
                let pad = dp * 18.0;
                let inside = start_x >= gx - pad
                    && start_x <= gx + gw + pad
                    && start_y >= gy - pad
                    && start_y <= gy + gh + pad;
                if inside || self.decrypt.pattern_dragging {
                    if !self.decrypt.pattern_dragging {
                        self.decrypt.pattern_nodes.clear();
                        self.decrypt.error_msg = None;
                        self.decrypt.pattern_dragging = true;
                        let _ = self.decrypt.hit_pattern_point(start_x, start_y);
                    }
                    self.decrypt.pattern_cursor = (x, y);
                    if self.decrypt.hit_pattern_point(x, y) && self.haptic_enabled {
                        backend.vibrate(self.haptic_pct.min(48).max(18), 10);
                    }
                    return true;
                }
            }
        }

        // Full-screen gesture 2: Live 1:1 One UI 9 Predictive Edge-Back (ONLY on subpages!)
        if self.page != Page::Home && self.page != Page::Decrypt {
            let from_left_edge = start_x < dp * 28.0 && x >= start_x;
            let from_right_edge = start_x > self.last_screen_w - dp * 28.0 && x <= start_x;
            if !self.gesture_fired && (from_left_edge || from_right_edge) && (y - start_y).abs() < dp * 140.0 {
                let pull = if from_left_edge { x - start_x } else { start_x - x };
                let prog = (pull / (dp * 120.0)).clamp(0.0, 1.0);
                if self.edge_back_side == 0 {
                    // Lock bubble Y at gesture engage point (authentic One UI behavior: does not wiggle up/down)
                    self.edge_back_y = y.clamp(dp * 100.0, self.last_screen_h - dp * 100.0);
                }
                self.edge_back_side = if from_left_edge { -1 } else { 1 };
                self.edge_back_progress = prog;
                self.edge_back_retracting = false;
                if prog >= 0.08 && !self.edge_back_engaged {
                    self.edge_back_engaged = true;
                    if self.haptic_enabled {
                        backend.vibrate(self.haptic_pct.min(28).max(16), 8);
                    }
                }
                if prog >= 0.45 && !self.edge_back_ticked {
                    self.edge_back_ticked = true;
                    if self.haptic_enabled {
                        backend.vibrate(self.haptic_pct.min(50).max(24), 14);
                    }
                } else if prog < 0.35 {
                    self.edge_back_ticked = false;
                }
                return true;
            }
        }

        // Full-screen gesture 3: Bottom pill swipe up -> Home
        if !self.gesture_fired && start_y > self.last_screen_h - dp * 40.0 && start_y - y > dp * 38.0 {
            self.gesture_fired = true;
            if self.page != Page::Home || self.scroll_y > 0.0 {
                if self.page == Page::Fastbootd {
                    let _ = backend.stop_fastbootd();
                }
                if self.page == Page::Decrypt {
                    self.decrypt.clear_secret();
                    self.kb.reset();
                }
                self.page_stack.clear();
                self.page = Page::Home;
                self.scroll_y = 0.0;
                self.scroll_vel = 0.0;
                self.toast = None;
                if self.haptic_enabled {
                    backend.vibrate(self.haptic_pct.min(60), 18);
                }
                return true;
            }
            return false;
        }

        // Wi-Fi Page One UI 9 Pull-to-Refresh gesture when at top of list
        if self.page == Page::Wifi
            && self.wifi_selected_ssid.is_none()
            && self.scroll_y <= 0.5
            && !self.gesture_fired
            && y > start_y + dp * 6.0
        {
            let pull = ((y - start_y) / (dp * 88.0)).clamp(0.0, 1.0);
            self.wifi_ptr_dragging = true;
            self.wifi_ptr_pull = pull;
            if pull >= 0.72 && !self.wifi_ptr_ticked {
                self.wifi_ptr_ticked = true;
                if self.haptic_enabled {
                    backend.vibrate(self.haptic_pct.min(48).max(20), 12);
                }
            } else if pull < 0.55 {
                self.wifi_ptr_ticked = false;
            }
            return true;
        }

        if !self.gesture_fired && dy.abs() > 0.5 {
            if self.page == Page::Terminal {
                // Dragging down (+dy) scrolls back into older history (increases offset from bottom)
                self.term_scroll_offset = (self.term_scroll_offset + dy).clamp(0.0, self.term_max_scroll);
                return true;
            }
            if self.page == Page::FlashConsole {
                self.flash_log_scroll_offset = (self.flash_log_scroll_offset + dy).clamp(0.0, self.flash_log_max_scroll);
                return true;
            }
            self.on_scroll(dy);
            return true;
        }
        false
    }

    pub fn on_release(&mut self, backend: &mut dyn PlatformBackend) -> bool {
        let mut changed = false;
        if self.screen_locked {
            if self.lock_dragging {
                self.lock_dragging = false;
                self.lock_ticked = false;
                if self.lock_drag >= 0.28 {
                    self.lock_unlocking = true;
                    if self.haptic_enabled {
                        backend.vibrate(self.haptic_pct.min(60).max(25), 20);
                    }
                }
                return true;
            }
            return false;
        }
        if self.page == Page::Decrypt && self.decrypt.pattern_dragging {
            self.decrypt.pattern_dragging = false;
            if self.decrypt.pattern_nodes.len() >= 4 {
                self.submit_decrypt_credential(backend);
            } else if !self.decrypt.pattern_nodes.is_empty() {
                self.decrypt.trigger_error("请至少连接 4 个点".into(), 0);
                if self.haptic_enabled {
                    backend.vibrate(self.haptic_pct.min(65).max(30), 22);
                }
            }
            return true;
        }
        if self.qp_dragging {
            self.qp_dragging = false;
            let should_open = if self.quick_panel_open {
                self.qp_anim > 0.70
            } else {
                self.qp_anim > 0.28
            };
            self.quick_panel_open = should_open;
            if should_open && self.haptic_enabled {
                backend.vibrate(self.haptic_pct.min(45), 12);
            }
            changed = true;
        }
        if self.wifi_ptr_dragging {
            self.wifi_ptr_dragging = false;
            self.wifi_ptr_ticked = false;
            if self.wifi_ptr_pull >= 0.72 {
                let _ = backend.wifi_scan();
            }
            changed = true;
        }
        if self.edge_back_side != 0 {
            let triggered = self.edge_back_progress >= 0.45;
            let current_split_frac = (self.edge_back_progress * 0.52).clamp(0.0, 0.52);
            self.edge_back_engaged = false;
            self.edge_back_ticked = false;
            if triggered && self.page != Page::Home {
                self.edge_back_side = 0;
                self.edge_back_progress = 0.0;
                self.edge_back_retracting = false;
                self.navigate_back(backend);
                // Seamlessly continue the Pop slide-out from the finger's live release position!
                if self.page_trans_dir < 0 {
                    // Invert quartic ease-out: 1 - (1 - p)^4 = frac => p = 1 - (1 - frac)^0.25
                    self.page_trans_prog = (1.0 - (1.0 - current_split_frac).powf(0.25)).clamp(0.0, 0.9);
                    self.page_trans_first_tick = false;
                }
                if self.haptic_enabled {
                    backend.vibrate(self.haptic_pct.min(50), 12);
                }
            } else {
                // Smoothly spring-retract foreground page & bubble back to 0
                self.edge_back_retracting = true;
            }
            changed = true;
        }
        changed
    }

    pub fn on_scroll(&mut self, dy: f32) {
        self.scroll_y = (self.scroll_y - dy).clamp(0.0, self.max_scroll_y);
        self.scroll_vel = self.scroll_vel * 0.45 + dy * 0.55;
    }

    pub fn toast_remaining_ms(&self) -> Option<i32> {
        let t0 = self.toast_set_at?;
        let elapsed = t0.elapsed();
        let total = std::time::Duration::from_millis(2200);
        if elapsed >= total {
            Some(0)
        } else {
            Some((total - elapsed).as_millis() as i32 + 10)
        }
    }

    pub fn is_animating(&self) -> bool {
        let qp_target = if self.quick_panel_open { 1.0f32 } else { 0.0f32 };
        let qp_moving = !self.qp_dragging && (qp_target - self.qp_anim).abs() > 0.005;
        let lock_moving = self.screen_locked && !self.lock_dragging && (self.lock_unlocking || self.lock_drag > 0.005);
        let edge_moving = self.edge_back_retracting && self.edge_back_side != 0;
        let scroll_moving = self.scroll_vel.abs() >= 0.8;
        let page_moving = self.page_trans_dir != 0;
        let wifi_spinning = self.page == Page::Wifi && (self.wifi_is_busy || self.wifi_ptr_pull > 0.01);
        let flash_indeterminate = self.page == Page::FlashConsole && self.flash_running && self.flash_progress.is_none();
        let decrypt_anim = self.page == Page::Decrypt
            && (self.decrypt.shake_phase > 0.005
                || self.decrypt.verifying
                || self.decrypt.is_throttled());
        qp_moving || lock_moving || edge_moving || scroll_moving || page_moving || wifi_spinning || flash_indeterminate || decrypt_anim || self.page == Page::Splash
    }

    pub fn tick_animation(&mut self, dt_secs: f32) -> bool {
        let mut changed = false;
        let dt = dt_secs.clamp(0.004, 0.05);

        // Track toast auto-dismiss timer (2.2s crisp fade-out)
        if self.toast != self.last_toast_text {
            self.last_toast_text = self.toast.clone();
            self.toast_set_at = self.toast.as_ref().map(|_| std::time::Instant::now());
        }
        if let Some(t0) = self.toast_set_at {
            if t0.elapsed() >= std::time::Duration::from_millis(2200) {
                self.toast = None;
                self.last_toast_text = None;
                self.toast_set_at = None;
                changed = true;
            }
        }

        // Smooth unlock fade-out or spring-back on One UI 9 Lock Screen
        if self.screen_locked && !self.lock_dragging {
            let target = if self.lock_unlocking { 1.0f32 } else { 0.0f32 };
            let diff = target - self.lock_drag;
            if diff.abs() > 0.02 {
                let k = 1.0 - (-20.0 * dt).exp();
                self.lock_drag = (self.lock_drag + diff * k).clamp(0.0, 1.0);
                changed = true;
            } else if self.lock_drag != target || self.lock_unlocking {
                self.lock_drag = target;
                if self.lock_unlocking {
                    self.screen_locked = false;
                    self.lock_unlocking = false;
                    self.lock_drag = 0.0;
                    self.lock_backdrop = None;
                }
                changed = true;
            }
        }

        // Time-based exponential ease-out for Quick Panel (~180ms crisp snap)
        if !self.qp_dragging {
            let qp_target = if self.quick_panel_open { 1.0f32 } else { 0.0f32 };
            let qp_diff = qp_target - self.qp_anim;
            if qp_diff.abs() > 0.015 {
                let k = 1.0 - (-18.0 * dt).exp();
                self.qp_anim = (self.qp_anim + qp_diff * k).clamp(0.0, 1.0);
                changed = true;
            } else if self.qp_anim != qp_target {
                self.qp_anim = qp_target;
                if qp_target == 0.0 {
                    self.qp_backdrop = None;
                    self.qp_sheet = None;
                    self.qp_sheet_key = None;
                }
                changed = true;
            }
        }

        // Smooth spring retract for released Edge-Back jelly tab
        if self.edge_back_retracting && self.edge_back_side != 0 {
            self.edge_back_progress *= (-24.0 * dt).exp();
            if self.edge_back_progress < 0.02 {
                self.edge_back_progress = 0.0;
                self.edge_back_side = 0;
                self.edge_back_retracting = false;
            }
            changed = true;
        }

        // Samsung 4-dot blue/green orbiting Wi-Fi scan spinner + Pull-to-Refresh spring return
        if self.page == Page::Wifi {
            if self.wifi_is_busy || self.wifi_ptr_pull > 0.01 {
                self.wifi_spin_phase = (self.wifi_spin_phase + dt * 5.2) % std::f32::consts::TAU;
                changed = true;
            }
            if !self.wifi_ptr_dragging && self.wifi_ptr_pull > 0.0 {
                let target = if self.wifi_is_busy && self.wifi_ptr_pull >= 0.55 { 0.65 } else { 0.0 };
                let diff = target - self.wifi_ptr_pull;
                if diff.abs() > 0.015 {
                    self.wifi_ptr_pull += diff * (1.0 - (-16.0 * dt).exp());
                    changed = true;
                } else {
                    self.wifi_ptr_pull = target;
                    changed = true;
                }
            }
        }

        // Indeterminate progress bar glide on FlashConsole (e.g. waiting for ADB Sideload)
        if self.page == Page::FlashConsole && self.flash_running && self.flash_progress.is_none() {
            self.flash_anim_phase = (self.flash_anim_phase + dt * 0.85) % 1.0;
            changed = true;
        }

        // Decrypt page error shake decay, async verifying pulse & throttle countdown refresh
        if self.page == Page::Decrypt {
            if self.decrypt.verifying {
                self.decrypt.verify_spin_phase =
                    (self.decrypt.verify_spin_phase + dt * 5.0) % std::f32::consts::TAU;
                changed = true;
            }
            if self.decrypt.shake_phase > 0.005 {
                self.decrypt.shake_phase = (self.decrypt.shake_phase - dt / 0.36).max(0.0);
                changed = true;
            }
            if let Some(until) = self.decrypt.throttle_until {
                if std::time::Instant::now() >= until {
                    self.decrypt.throttle_until = None;
                    changed = true;
                } else {
                    changed = true;
                }
            }
        }

        // Smooth 120Hz One UI 9 Page Push/Pop transition (300ms quartic ease-out, zero Frame-0 dt jump!)
        if self.page_trans_dir != 0 {
            if self.page_trans_first_tick {
                // First frame after tap/release: hold near start so Frame-0 render latency never eats 50% of slide
                self.page_trans_first_tick = false;
                if self.page_trans_prog < 0.01 {
                    self.page_trans_prog = 0.01;
                }
            } else {
                // Cap per-frame step to 16ms so a cold CPU ramp frame never causes a visible teleport
                let step_dt = dt.min(0.016);
                self.page_trans_prog += step_dt / 0.30;
            }
            if self.page_trans_prog >= 1.0 {
                self.page_trans_prog = 1.0;
                self.page_trans_dir = 0;
                self.page_trans_snap = None;
                self.page_trans_new_ready = false;
            }
            changed = true;
        }

        // Time-based scroll inertia glide
        if self.scroll_vel.abs() >= 0.8 {
            let prev = self.scroll_y;
            self.scroll_y = (self.scroll_y - self.scroll_vel).clamp(0.0, self.max_scroll_y);
            self.scroll_vel *= (-10.0 * dt).exp();
            if (self.scroll_y - prev).abs() > 0.3 {
                changed = true;
            }
        } else {
            self.scroll_vel = 0.0;
        }
        changed
    }

    fn start_page_transition(&mut self, dir: i8) {
        if !self.prev_frame_buf.is_empty() && self.page != Page::Splash {
            self.page_trans_snap = Some(self.prev_frame_buf.clone());
            self.page_trans_new_ready = false;
            self.page_trans_first_tick = true;
            self.page_trans_dir = dir;
            self.page_trans_prog = 0.0;
        }
    }

    /// Zero-redraw 120Hz One UI 9 Push/Pop composite (~2.0ms/frame!).
    fn composite_page_transition(&self, pixmap: &mut Pixmap) {
        let Some(old_snap) = &self.page_trans_snap else {
            return;
        };
        if !self.page_trans_new_ready {
            return;
        }
        let new_snap = &self.page_trans_new_buf;
        let w = pixmap.width() as usize;
        let h = pixmap.height() as usize;
        let dst = pixmap.data_mut();
        if old_snap.len() != dst.len() || new_snap.len() != dst.len() || w == 0 || h == 0 {
            return;
        }
        let p = self.page_trans_prog.clamp(0.0, 1.0);
        // Authentic Samsung One UI 9 silky quartic ease-out curve (smooth long deceleration tail)
        let ease = 1.0 - (1.0 - p).powi(4);
        let row_bytes = w * 4;

        if self.page_trans_dir > 0 {
            // Push: new_snap slides in from right [split..w]; old_snap parallax-shifts left + dims in [0..split]
            let split = (((1.0 - ease) * w as f32) as usize).min(w);
            let parallax = ((0.22 * ease * w as f32) as usize).min(w.saturating_sub(split));
            let dim_num = ((1.0 - 0.22 * ease) * 256.0) as u32;
            let split_bytes = split * 4;
            let right_bytes = (w - split) * 4;
            for y in 0..h {
                let row_off = y * row_bytes;
                let row = &mut dst[row_off..row_off + row_bytes];
                if right_bytes > 0 {
                    row[split_bytes..row_bytes].copy_from_slice(&new_snap[row_off..row_off + right_bytes]);
                }
                let srow = &old_snap[row_off..row_off + row_bytes];
                for x in 0..split {
                    let sx = (x + parallax).min(w - 1) * 4;
                    let dx = x * 4;
                    let sh = if split - x <= 10 {
                        let k = 10 - (split - x);
                        dim_num.saturating_sub((k as u32) * 4)
                    } else {
                        dim_num
                    };
                    row[dx] = ((srow[sx] as u32 * sh) >> 8) as u8;
                    row[dx + 1] = ((srow[sx + 1] as u32 * sh) >> 8) as u8;
                    row[dx + 2] = ((srow[sx + 2] as u32 * sh) >> 8) as u8;
                    row[dx + 3] = 255;
                }
            }
        } else {
            // Pop: old_snap slides out right [split..w]; new_snap (parent) returns from -22% parallax in [0..split]
            let split = ((ease * w as f32) as usize).min(w);
            let inv = 1.0 - ease;
            let parallax = ((0.22 * inv * w as f32) as usize).min(w.saturating_sub(split));
            let dim_num = ((1.0 - 0.22 * inv) * 256.0) as u32;
            let split_bytes = split * 4;
            let right_bytes = (w - split) * 4;
            for y in 0..h {
                let row_off = y * row_bytes;
                let row = &mut dst[row_off..row_off + row_bytes];
                let nrow = &new_snap[row_off..row_off + row_bytes];
                for x in 0..split {
                    let sx = (x + parallax).min(w - 1) * 4;
                    let dx = x * 4;
                    let sh = if split - x <= 10 {
                        let k = 10 - (split - x);
                        dim_num.saturating_sub((k as u32) * 4)
                    } else {
                        dim_num
                    };
                    row[dx] = ((nrow[sx] as u32 * sh) >> 8) as u8;
                    row[dx + 1] = ((nrow[sx + 1] as u32 * sh) >> 8) as u8;
                    row[dx + 2] = ((nrow[sx + 2] as u32 * sh) >> 8) as u8;
                    row[dx + 3] = 255;
                }
                if right_bytes > 0 {
                    row[split_bytes..row_bytes].copy_from_slice(&old_snap[row_off..row_off + right_bytes]);
                }
            }
        }
    }

    /// Ultra-fast zero-redraw Predictive Edge-Back composite (~2.2ms -> locked 120Hz!).
    fn composite_live_edge_back_fast(&self, pixmap: &mut Pixmap) {
        let Some(parent_snap) = self.page_snap_stack.last() else {
            return;
        };
        let fg_snap = &self.prev_frame_buf;
        let w = pixmap.width() as usize;
        let h = pixmap.height() as usize;
        let dst = pixmap.data_mut();
        if parent_snap.len() != dst.len() || fg_snap.len() != dst.len() || w == 0 || h == 0 {
            return;
        }
        let frac = (self.edge_back_progress.clamp(0.0, 1.0) * 0.52).clamp(0.0, 0.55);
        let split = ((frac * w as f32) as usize).min(w);
        if split == 0 {
            dst.copy_from_slice(fg_snap);
            return;
        }
        let inv = 1.0 - frac;
        let parallax = ((0.22 * inv * w as f32) as usize).min(w.saturating_sub(split));
        let dim_num = ((1.0 - 0.22 * inv) * 256.0) as u32;
        let row_bytes = w * 4;
        let fg_copy_bytes = (w - split) * 4;
        let split_bytes = split * 4;
        for y in 0..h {
            let row_off = y * row_bytes;
            let row = &mut dst[row_off..row_off + row_bytes];
            if fg_copy_bytes > 0 {
                let frow = &fg_snap[row_off..row_off + fg_copy_bytes];
                row[split_bytes..row_bytes].copy_from_slice(frow);
            }
            let prow = &parent_snap[row_off..row_off + row_bytes];
            for x in 0..split {
                let sx = (x + parallax).min(w - 1) * 4;
                let dx = x * 4;
                let sh = if split - x <= 10 {
                    let k = 10 - (split - x);
                    dim_num.saturating_sub((k as u32) * 4)
                } else {
                    dim_num
                };
                row[dx] = ((prow[sx] as u32 * sh) >> 8) as u8;
                row[dx + 1] = ((prow[sx + 1] as u32 * sh) >> 8) as u8;
                row[dx + 2] = ((prow[sx + 2] as u32 * sh) >> 8) as u8;
                row[dx + 3] = 255;
            }
        }
    }

    fn navigate_back(&mut self, backend: &mut dyn PlatformBackend) {
        if self.text_modal.is_some() {
            self.text_modal = None;
            self.kb.reset();
            return;
        }
        if self.info_dialog.is_some() {
            self.info_dialog = None;
            return;
        }
        if self.img_picker.is_some() {
            self.img_picker = None;
            return;
        }
        if self.restore_picker.is_some() {
            self.restore_picker = None;
            return;
        }
        if self.page == Page::Wifi && self.wifi_selected_ssid.is_some() {
            self.wifi_selected_ssid = None;
            self.wifi_password.clear();
            self.kb.reset();
            return;
        }
        if self.page == Page::FlashConsole && self.flash_running {
            if self.flash_is_sideload {
                self.flash_cancel_requested = true;
                self.toast = Some("正在取消 ADB Sideload...".into());
            } else {
                self.toast = Some("正在刷入分区，请勿中断".into());
            }
            return;
        }
        if self.page == Page::Fastbootd {
            let _ = backend.stop_fastbootd();
        }
        if self.page == Page::Decrypt {
            self.decrypt.clear_secret();
            self.kb.reset();
        }
        self.start_page_transition(-1);
        self.file_selected = None;
        self.file_multi_select = false;
        self.file_checked.clear();
        self.page = self.page_stack.pop().unwrap_or(Page::Home);
        let _ = self.page_snap_stack.pop();
        self.scroll_y = self.page_scroll_stack.pop().unwrap_or(0.0);
        self.scroll_vel = 0.0;
        self.toast = None;
    }

    pub fn timezone_short_label(tz: i32) -> String {
        match tz {
            -8 => "UTC-8 · 洛杉矶 / 温哥华".into(),
            -5 => "UTC-5 · 纽约 / 多伦多".into(),
            0 => "UTC+0 · 伦敦 (GMT)".into(),
            1 => "UTC+1 · 巴黎 / 柏林".into(),
            3 => "UTC+3 · 莫斯科 / 伊斯坦布尔".into(),
            4 => "UTC+4 · 迪拜".into(),
            7 => "UTC+7 · 曼谷 / 河内".into(),
            8 => "UTC+8 · 北京 / 香港 / 新加坡".into(),
            9 => "UTC+9 · 东京 / 首尔".into(),
            10 => "UTC+10 · 悉尼".into(),
            other => format!("UTC{other:+}"),
        }
    }

    pub fn timeout_label(secs: u64) -> &'static str {
        match secs {
            0 => "常亮",
            30 => "30 秒",
            60 => "1 分钟",
            120 => "2 分钟",
            300 => "5 分钟",
            _ => "1 分钟",
        }
    }

    /// Capture and pre-blur the current screen into a frosted-glass backdrop for the lock screen.
    pub fn enter_lockscreen(&mut self, current_pixmap: &Pixmap) {
        if !self.lockscreen_enabled || self.page == Page::Splash {
            return;
        }
        let reuse_backdrop = self.screen_locked && self.lock_backdrop.is_some();
        self.quick_panel_open = false;
        self.qp_anim = 0.0;
        self.qp_dragging = false;
        self.screen_locked = true;
        self.lock_drag = 0.0;
        self.lock_dragging = false;
        self.lock_unlocking = false;
        self.lock_ticked = false;
        if !reuse_backdrop {
            self.lock_backdrop = Some(Self::build_frosted_backdrop(
                current_pixmap.data(),
                current_pixmap.width() as usize,
                current_pixmap.height() as usize,
            ));
        }
    }

    /// Ultra-fast 16x downsampled 2-pass separable box blur + bilinear upscale with dark frosted veil.
    /// Runs in ~2-3ms on ARM64 for 1440x3088 and is cached for the entire lock screen session.
    fn build_frosted_backdrop(src: &[u8], w: usize, h: usize) -> Vec<u8> {
        if w == 0 || h == 0 || src.len() < w * h * 4 {
            return src.to_vec();
        }
        let scale = 16usize;
        let sw = (w / scale).max(1);
        let sh = (h / scale).max(1);
        let mut small = vec![0u32; sw * sh * 3];
        for sy in 0..sh {
            let py = (sy * scale + scale / 2).min(h - 1);
            for sx in 0..sw {
                let px = (sx * scale + scale / 2).min(w - 1);
                let idx = (py * w + px) * 4;
                let di = (sy * sw + sx) * 3;
                small[di] = src[idx] as u32;
                small[di + 1] = src[idx + 1] as u32;
                small[di + 2] = src[idx + 2] as u32;
            }
        }
        // 2 passes of 5-tap separable box blur
        let mut tmp = vec![0u32; sw * sh * 3];
        for _ in 0..2 {
            for sy in 0..sh {
                for sx in 0..sw {
                    let mut r = 0u32;
                    let mut g = 0u32;
                    let mut b = 0u32;
                    for dx in -2isize..=2 {
                        let nx = (sx as isize + dx).clamp(0, sw as isize - 1) as usize;
                        let si = (sy * sw + nx) * 3;
                        r += small[si];
                        g += small[si + 1];
                        b += small[si + 2];
                    }
                    let di = (sy * sw + sx) * 3;
                    tmp[di] = r / 5;
                    tmp[di + 1] = g / 5;
                    tmp[di + 2] = b / 5;
                }
            }
            for sy in 0..sh {
                for sx in 0..sw {
                    let mut r = 0u32;
                    let mut g = 0u32;
                    let mut b = 0u32;
                    for dy in -2isize..=2 {
                        let ny = (sy as isize + dy).clamp(0, sh as isize - 1) as usize;
                        let si = (ny * sw + sx) * 3;
                        r += tmp[si];
                        g += tmp[si + 1];
                        b += tmp[si + 2];
                    }
                    let di = (sy * sw + sx) * 3;
                    small[di] = r / 5;
                    small[di + 1] = g / 5;
                    small[di + 2] = b / 5;
                }
            }
        }
        // Bilinear upscale back to w x h with subtle dark glass veil (52% blurred + 48% deep slate)
        let mut out = vec![0u8; w * h * 4];
        let max_sx = (sw - 1) as u32;
        let max_sy = (sh - 1) as u32;
        for y in 0..h {
            let fy_fp = ((y * (sh - 1)) << 8) / h.max(1);
            let sy0 = (fy_fp >> 8).min(max_sy as usize);
            let sy1 = (sy0 + 1).min(max_sy as usize);
            let wy = (fy_fp & 0xff) as u32;
            let iwy = 256 - wy;
            let row_off = y * w * 4;
            for x in 0..w {
                let fx_fp = ((x * (sw - 1)) << 8) / w.max(1);
                let sx0 = (fx_fp >> 8).min(max_sx as usize);
                let sx1 = (sx0 + 1).min(max_sx as usize);
                let wx = (fx_fp & 0xff) as u32;
                let iwx = 256 - wx;
                let i00 = (sy0 * sw + sx0) * 3;
                let i10 = (sy0 * sw + sx1) * 3;
                let i01 = (sy1 * sw + sx0) * 3;
                let i11 = (sy1 * sw + sx1) * 3;
                let w00 = iwx * iwy;
                let w10 = wx * iwy;
                let w01 = iwx * wy;
                let w11 = wx * wy;
                let r = (small[i00] * w00 + small[i10] * w10 + small[i01] * w01 + small[i11] * w11) >> 16;
                let g = (small[i00 + 1] * w00 + small[i10 + 1] * w10 + small[i01 + 1] * w01 + small[i11 + 1] * w11) >> 16;
                let b = (small[i00 + 2] * w00 + small[i10 + 2] * w10 + small[i01 + 2] * w01 + small[i11 + 2] * w11) >> 16;
                // Frosted One UI 9 slate glass veil: 54% blurred content + 46% deep midnight tint
                let o = row_off + x * 4;
                out[o] = ((r * 138 + 10 * 118) >> 8) as u8;
                out[o + 1] = ((g * 138 + 14 * 118) >> 8) as u8;
                out[o + 2] = ((b * 138 + 24 * 118) >> 8) as u8;
                out[o + 3] = 255;
            }
        }
        out
    }

    fn render_lockscreen(
        &mut self,
        pixmap: &mut Pixmap,
        fonts: &FontPack,
        info: &DeviceInfo,
        clock: &str,
        date_zh: &str,
    ) {
        let pw = pixmap.width() as usize;
        let ph = pixmap.height() as usize;
        if self.lock_backdrop.as_ref().map(|b| b.len()) != Some(pw * ph * 4) {
            self.lock_backdrop = Some(Self::build_frosted_backdrop(pixmap.data(), pw, ph));
        }
        let fade = (1.0 - self.lock_drag * 1.15).clamp(0.0, 1.0);
        if let Some(bg) = &self.lock_backdrop {
            let dst = pixmap.data_mut();
            if self.lock_drag < 0.01 {
                dst.copy_from_slice(bg);
            } else {
                // Smoothly reveal the underlying page as the user swipes up
                let a = (fade * 256.0).round().clamp(0.0, 256.0) as u32;
                let ia = 256 - a;
                for (d, s) in dst.chunks_exact_mut(4).zip(bg.chunks_exact(4)) {
                    d[0] = ((s[0] as u32 * a + d[0] as u32 * ia) >> 8) as u8;
                    d[1] = ((s[1] as u32 * a + d[1] as u32 * ia) >> 8) as u8;
                    d[2] = ((s[2] as u32 * a + d[2] as u32 * ia) >> 8) as u8;
                    d[3] = 255;
                }
            }
        }

        let mut c = Canvas::new(pixmap, fonts);
        let w = c.pixmap.width() as f32;
        let h = c.pixmap.height() as f32;
        let lift = self.lock_drag * c.dp(88.0);
        let alpha_u8 = |base: u8| ((base as f32 * fade).round().clamp(0.0, 255.0)) as u8;

        // Top lock indicator + battery %
        let top_fg = Color::from_rgba8(255, 255, 255, alpha_u8(215));
        let bat_str = format!("{}%", info.battery_pct);
        c.draw_text(&bat_str, w - c.dp(54.0), c.dp(20.0), c.dp(13.0), top_fg, true);

        // Centered One UI 9 Big Lock Clock
        let clock_y = h * 0.21 - lift;
        c.draw_text_centered(
            clock,
            w * 0.5,
            clock_y,
            c.dp(68.0),
            Color::from_rgba8(255, 255, 255, alpha_u8(250)),
            true,
        );
        c.draw_text_centered(
            date_zh,
            w * 0.5,
            clock_y + c.dp(82.0),
            c.dp(16.5),
            Color::from_rgba8(255, 255, 255, alpha_u8(220)),
            false,
        );
        c.draw_text_centered(
            "Meridian Recovery · 已锁定防误触",
            w * 0.5,
            clock_y + c.dp(108.0),
            c.dp(12.5),
            Color::from_rgba8(220, 230, 245, alpha_u8(170)),
            false,
        );

        // Bottom frosted battery/status pill
        let pill_w = c.dp(208.0);
        let pill_h = c.dp(34.0);
        let pill_y = h - c.dp(132.0) - lift * 0.55;
        c.fill_round_rect(
            (w - pill_w) * 0.5,
            pill_y,
            pill_w,
            pill_h,
            pill_h * 0.5,
            Color::from_rgba8(255, 255, 255, alpha_u8(34)),
        );
        let status_pill = if info.charging {
            format!("充电中 · {}% · {:.1}°C", info.battery_pct, info.temp_celsius)
        } else {
            format!("电量 {}% · {:.1}°C", info.battery_pct, info.temp_celsius)
        };
        c.draw_text_centered(
            &status_pill,
            w * 0.5,
            pill_y + c.dp(9.5),
            c.dp(12.5),
            Color::from_rgba8(255, 255, 255, alpha_u8(230)),
            true,
        );

        // Bottom upward chevron + swipe-to-unlock hint
        let hint_y = h - c.dp(64.0) - lift * 0.4;
        let chev_col = Color::from_rgba8(255, 255, 255, alpha_u8(210));
        let cx = w * 0.5;
        let cy = hint_y - c.dp(14.0);
        let mut pb = PathBuilder::new();
        pb.move_to(cx - c.dp(9.0), cy + c.dp(4.0));
        pb.line_to(cx, cy - c.dp(4.0));
        pb.line_to(cx + c.dp(9.0), cy + c.dp(4.0));
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(chev_col);
            paint.anti_alias = true;
            let mut stroke = tiny_skia::Stroke::default();
            stroke.width = c.dp(2.2);
            stroke.line_cap = tiny_skia::LineCap::Round;
            stroke.line_join = tiny_skia::LineJoin::Round;
            c.pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
        let hint_text = if self.lock_drag >= 0.28 {
            "松手即可解锁"
        } else {
            "向上滑动解锁"
        };
        c.draw_text_centered(
            hint_text,
            w * 0.5,
            hint_y,
            c.dp(13.5),
            Color::from_rgba8(255, 255, 255, alpha_u8(215)),
            false,
        );

        // Bottom white gesture pill
        let gw = c.dp(116.0);
        let gh = c.dp(4.0);
        c.fill_round_rect(
            (w - gw) * 0.5,
            h - c.dp(12.0),
            gw,
            gh,
            gh * 0.5,
            Color::from_rgba8(255, 255, 255, alpha_u8(160)),
        );
    }

    /// Pre-warm both the offscreen Quick Panel sheet AND the backdrop buffer during idle boot
    /// so the very first pull-down frame (qp=0.05) hits the 8.2ms fast path with zero redraw.
    pub fn prewarm_quick_panel(
        &mut self,
        current_pixmap: &Pixmap,
        fonts: &FontPack,
        backend: &dyn PlatformBackend,
    ) {
        let width = current_pixmap.width();
        let height = current_pixmap.height();
        if width == 0 || height == 0 {
            return;
        }
        self.qp_backdrop_prewarm = Some(current_pixmap.data().to_vec());
        if self.qp_sheet.is_some() {
            return;
        }
        let pal = Palette::resolve(self.skin, self.mode);
        let info = backend.device_info();
        let (_, clock) = NoonAdvice::now_with_tz(self.tz_hours);
        let date_zh = NoonAdvice::date_zh_with_tz(self.tz_hours);
        let mtp_on = self.c_mtp(backend);
        let scale = dp_scale_for(width as f32, height as f32);
        let sheet_h = (468.0 * scale).min(height as f32 * 0.82);
        let sheet_h_px = (sheet_h.ceil() as u32).min(height).max(1);
        let cache_key = (
            width,
            sheet_h_px,
            self.brightness_pct,
            self.haptic_pct,
            self.haptic_enabled,
            mtp_on,
            self.mode,
            self.skin,
            format!("{clock}|{date_zh}|{}|{:.1}|{}", info.battery_pct, info.temp_celsius, info.data_decrypted),
        );
        if let Some(mut sheet) = Pixmap::new(width, sheet_h_px) {
            let mut sc = Canvas::with_scale(&mut sheet, fonts, scale);
            self.paint_quick_panel_sheet(&mut sc, &pal, &info, &clock, &date_zh, sheet_h, mtp_on);
            self.qp_sheet = Some(sheet);
            self.qp_sheet_key = Some(cache_key);
        }
    }

    pub fn render(&mut self, pixmap: &mut Pixmap, fonts: &FontPack, backend: &dyn PlatformBackend) {
        self.refresh_cache_epoch();
        self.hitboxes.clear();
        self.brightness_slider = None;
        self.haptic_slider = None;
        self.last_screen_w = pixmap.width() as f32;
        self.last_screen_h = pixmap.height() as f32;
        self.max_scroll_y = 0.0;
        let pal = Palette::resolve(self.skin, self.mode);
        let info = backend.device_info();
        let (real_advice, clock) = NoonAdvice::now_with_tz(self.tz_hours);
        let date_zh = NoonAdvice::date_zh_with_tz(self.tz_hours);
        let advice = self.noon_override.unwrap_or(real_advice);

        let qp_active = self.qp_anim > 0.01 || self.qp_dragging;
        if !qp_active {
            self.qp_backdrop = None;
        } else {
            if self.qp_backdrop.is_none() {
                if let Some(pre) = self.qp_backdrop_prewarm.take() {
                    if pre.len() == pixmap.data().len() {
                        self.qp_backdrop = Some(pre);
                    }
                }
            }
            if let Some(bg_bytes) = &self.qp_backdrop {
                if bg_bytes.len() != pixmap.data().len() {
                    self.qp_backdrop = None;
                }
            }
        }

        if self.page == Page::Splash {
            let mut c = Canvas::new(pixmap, fonts);
            c.clear(pal.bg);
            self.render_splash(&mut c, &pal, &info);
            return;
        }

        // Fast path when fully locked and not yet dragging: skip underlying page redraw completely
        let locked_opaque = self.screen_locked && self.lock_drag < 0.01 && self.lock_backdrop.is_some();
        // Zero-redraw 120Hz fast paths during live Predictive Edge-Back OR Push/Pop page transition!
        let live_edge_fast = !locked_opaque
            && !qp_active
            && self.page_trans_dir == 0
            && self.edge_back_side != 0
            && self.edge_back_progress > 0.01
            && self.page != Page::Home
            && !self.page_snap_stack.is_empty()
            && self.prev_frame_buf.len() == pixmap.data().len();
        let page_trans_fast = !locked_opaque
            && !qp_active
            && self.page_trans_dir != 0
            && self.page_trans_new_ready
            && self.page_trans_new_buf.len() == pixmap.data().len();

        if !locked_opaque && !live_edge_fast && !page_trans_fast && (!qp_active || self.qp_backdrop.is_none()) {
            let mut c = Canvas::new(pixmap, fonts);
            c.clear(pal.bg);
            // Layer 1: Page content + opaque top app bar
            match self.page {
                Page::Splash => unreachable!(),
                Page::Decrypt => render_decrypt(self, &mut c, &pal),
                Page::Home => self.render_home(&mut c, &pal, &info, backend),
                Page::Install => self.render_install(&mut c, &pal, backend),
                Page::FlashConsole => self.render_flash_console(&mut c, &pal),
                Page::Files => self.render_files(&mut c, &pal, backend),
                Page::TextViewer => self.render_text_viewer(&mut c, &pal),
                Page::Wipe => self.render_wipe(&mut c, &pal),
                Page::AdvancedWipe => self.render_advanced_wipe(&mut c, &pal),
                Page::Mount => self.render_mount(&mut c, &pal, backend),
                Page::Fsck => self.render_fsck(&mut c, &pal, backend),
                Page::Tools => self.render_tools(&mut c, &pal, &info, backend),
                Page::Terminal => self.render_terminal(&mut c, &pal),
                Page::Avb => self.render_avb(&mut c, &pal, backend),
                Page::Modules => self.render_modules(&mut c, &pal, backend),
                Page::Backup => self.render_backup(&mut c, &pal, backend),
                Page::Wifi => self.render_wifi(&mut c, &pal, backend),
                Page::About => self.render_about(&mut c, &pal, &info, advice),
                Page::Reboot => self.render_reboot(&mut c, &pal, backend),
                Page::Fastbootd => self.render_fastbootd(&mut c, &pal, &info, backend),
                Page::Settings => self.render_settings(&mut c, &pal, &info),
                Page::ScreenTimeout => self.render_screen_timeout(&mut c, &pal),
                Page::Timezone => self.render_timezone(&mut c, &pal),
            }
            // Layer 2: Status Bar ALWAYS painted on top of page content & header
            self.render_status_bar(&mut c, &pal, &info, &clock);

            if qp_active {
                self.qp_backdrop = Some(c.pixmap.data().to_vec());
            }
        }

        // Composite 120Hz One UI 9 Page Push/Pop OR Live 1:1 Predictive Edge-Back (both zero-redraw fast paths!)
        if !locked_opaque && !qp_active {
            if self.page_trans_dir != 0 {
                if !self.page_trans_new_ready {
                    let src = pixmap.data();
                    if self.page_trans_new_buf.len() != src.len() {
                        self.page_trans_new_buf.resize(src.len(), 0);
                    }
                    self.page_trans_new_buf.copy_from_slice(src);
                    self.page_trans_new_ready = true;
                }
                self.composite_page_transition(pixmap);
            } else if live_edge_fast {
                self.composite_live_edge_back_fast(pixmap);
            } else {
                let src = pixmap.data();
                if self.prev_frame_buf.len() != src.len() {
                    self.prev_frame_buf.resize(src.len(), 0);
                }
                self.prev_frame_buf.copy_from_slice(src);
            }
        }

        // Layer 5 (topmost when locked): One UI 9 Frosted-Glass Lock Screen
        if self.screen_locked {
            self.hitboxes.clear();
            self.render_lockscreen(pixmap, fonts, &info, &clock, &date_zh);
            return;
        }

        // Layer 3: Ultra-fast cached Quick Panel sheet + fused integer dim composite
        if qp_active {
            let mtp_on = self.c_mtp(backend);
            self.render_quick_panel_fast(pixmap, fonts, &pal, &info, &clock, &date_zh, self.qp_anim, mtp_on);
        }

        let mut c = Canvas::new(pixmap, fonts);
        if !qp_active && !self.is_hyperos() {
            // Subtle One UI 9 bottom full-screen gesture hint pill (HyperOS omits bottom bar for zero collision)
            let w = c.pixmap.width() as f32;
            let h = c.pixmap.height() as f32;
            let pw = c.dp(116.0);
            let ph = c.dp(4.0);
            c.fill_round_rect((w - pw) * 0.5, h - c.dp(12.0), pw, ph, ph * 0.5, pal.text_muted);
        }

        // Layer 4: Brand-native Edge-Back Indicator (HyperOS edge teardrop vs One UI 9 circular disc)
        if self.edge_back_side != 0 && self.edge_back_progress > 0.02 {
            let w = c.pixmap.width() as f32;
            let p = self.edge_back_progress.clamp(0.0, 1.0);
            let rubber = (p / 0.45).clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - rubber).powi(2);
            let is_left = self.edge_back_side < 0;
            let dir = if is_left { 1.0f32 } else { -1.0f32 };
            let edge_x = if is_left { 0.0 } else { w };
            let cy = self.edge_back_y;

            let (cx, fg) = if self.is_hyperos() {
                // HyperOS edge-anchored teardrop/pill tab
                let tab_w = c.dp(24.0 + 12.0 * ease);
                let tab_h = c.dp(56.0 + 16.0 * ease);
                let tx = if is_left { -c.dp(8.0) } else { w - tab_w + c.dp(8.0) };
                let tab_bg = Color::from_rgba8(20, 20, 24, (208.0 * ease.max(0.35)) as u8);
                c.fill_squircle(tx, cy - tab_h * 0.5, tab_w, tab_h, c.dp(18.0), tab_bg);
                (edge_x + dir * (tab_w * 0.40), Color::from_rgba8(255, 255, 255, (245.0 * ease.max(0.35)) as u8))
            } else {
                // Samsung One UI 9 translucent circular disc
                let radius = c.dp(18.0 + 6.0 * ease);
                let cx = edge_x + dir * (c.dp(10.0) + c.dp(28.0) * ease);
                c.fill_circle(
                    cx,
                    cy + c.dp(1.5),
                    radius + c.dp(1.5),
                    Color::from_rgba8(0, 0, 0, (18.0 * ease) as u8),
                );
                let pill_bg = if pal.is_dark {
                    Color::from_rgba8(58, 58, 66, (224.0 * ease.max(0.35)) as u8)
                } else {
                    Color::from_rgba8(235, 235, 240, (218.0 * ease.max(0.35)) as u8)
                };
                c.fill_circle(cx, cy, radius, pill_bg);
                let fg_base = if pal.is_dark {
                    Color::from_rgba8(230, 230, 236, 255)
                } else {
                    Color::from_rgba8(102, 102, 106, 255)
                };
                let fg = Color::from_rgba(fg_base.red(), fg_base.green(), fg_base.blue(), ease)
                    .unwrap_or(fg_base);
                (cx, fg)
            };
            let arm = c.dp(5.5);
            let stroke = c.dp(2.0);
            if is_left {
                c.stroke_line(cx - arm * 0.42, cy - arm, cx + arm * 0.42, cy, stroke, fg);
                c.stroke_line(cx + arm * 0.42, cy, cx - arm * 0.42, cy + arm, stroke, fg);
            } else {
                c.stroke_line(cx + arm * 0.42, cy - arm, cx - arm * 0.42, cy, stroke, fg);
                c.stroke_line(cx - arm * 0.42, cy, cx + arm * 0.42, cy + arm, stroke, fg);
            }
        }

        if let Some(sel_path) = self.file_selected.clone() {
            self.render_file_action_sheet(&mut c, &pal, &sel_path);
        }

        if let Some(pk) = self.img_picker.clone() {
            self.render_img_picker(&mut c, &pal, &pk, backend);
        }

        if let Some(rp) = self.restore_picker.clone() {
            self.render_restore_picker(&mut c, &pal, &rp);
        }

        if let Some(info_dlg) = self.info_dialog.clone() {
            self.render_info_dialog(&mut c, &pal, &info_dlg);
        }

        if let Some(modal) = self.text_modal.clone() {
            self.render_text_input_modal(&mut c, &pal, &modal);
        }

        if let Some(dlg) = self.confirm_dialog.clone() {
            self.render_confirm_dialog(&mut c, &pal, &dlg);
        } else if let Some(msg) = &self.toast {
            let w = c.pixmap.width() as f32;
            let h = c.pixmap.height() as f32;
            let pw = w - c.dp(36.0);
            let ph = c.dp(46.0);
            let px = c.dp(18.0);
            let py = h - ph - c.dp(28.0);
            let toast_bg = if pal.is_dark {
                Color::from_rgba8(42, 42, 48, 245)
            } else {
                Color::from_rgba8(34, 34, 40, 240)
            };
            c.fill_round_rect(px, py, pw, ph, c.dp(23.0), toast_bg);
            c.draw_text_centered(msg, w * 0.5, py + c.dp(14.0), c.dp(13.5), Color::WHITE, false);
            self.hitboxes.push(HitBox {
                x: px,
                y: py,
                w: pw,
                h: ph,
                action: Action::DismissToast,
            });
        }
    }

    /// Authentic One UI 9 bottom-anchored SeslAlertDialog
    /// (measured from SecSettings.apk: 26dp radius, 17sp title, 14sp body, 48dp 2-button bar).
    #[inline]
    fn is_hyperos(&self) -> bool {
        self.skin == SkinStyle::HyperOs
    }

    #[inline]
    fn fill_surface(&self, c: &mut Canvas, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
        if self.is_hyperos() {
            c.fill_squircle(x, y, w, h, r, color);
        } else {
            c.fill_round_rect(x, y, w, h, r, color);
        }
    }

    fn render_confirm_dialog(&mut self, c: &mut Canvas, pal: &Palette, dlg: &ConfirmDialog) {
        let w = c.pixmap.width() as f32;
        let h = c.pixmap.height() as f32;
        // Block background taps via scrim
        self.hitboxes.clear();
        c.fill_round_rect(0.0, 0.0, w, h, 0.0, Color::from_rgba8(0, 0, 0, if self.is_hyperos() { 136 } else { 122 }));
        self.hitboxes.push(HitBox {
            x: 0.0,
            y: 0.0,
            w,
            h,
            action: Action::CancelDialog,
        });

        let margin_x = c.dp(12.0);
        let margin_b = c.dp(16.0);
        let dw = (w - margin_x * 2.0).min(c.dp(500.0));
        let dlg_left = (w - dw) * 0.5;
        let pad_x = c.dp(24.0);

        // Simple UTF-8 char wrap (~22 CJK chars per line)
        let mut lines: Vec<String> = Vec::new();
        let mut cur = String::new();
        let mut units = 0usize;
        for ch in dlg.message.chars() {
            let cw = if ch.is_ascii() { 1 } else { 2 };
            if units + cw > 38 {
                lines.push(std::mem::take(&mut cur));
                units = 0;
            }
            cur.push(ch);
            units += cw;
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        let body_h = (lines.len().max(1) as f32) * c.dp(21.0);

        if self.is_hyperos() {
            // Authentic HyperOS / Miuix SuperDialog: 28dp squircle bottom sheet,
            // centered bold title, and side-by-side filled squircle action buttons.
            let btn_h = c.dp(48.0);
            let dh = c.dp(26.0 + 28.0 + 10.0) + body_h + c.dp(22.0) + btn_h + c.dp(22.0);
            let dx = dlg_left;
            let dy = h - dh - margin_b;
            let dlg_bg = if pal.is_dark {
                Color::from_rgba8(36, 36, 36, 255)
            } else {
                Color::from_rgba8(255, 255, 255, 255)
            };
            c.fill_squircle(dx, dy, dw, dh, c.dp(28.0), dlg_bg);

            c.draw_text_centered(&dlg.title, dx + dw * 0.5, dy + c.dp(24.0), c.dp(18.0), pal.text_primary, true);
            for (i, line) in lines.iter().enumerate() {
                c.draw_text(
                    line,
                    dx + pad_x,
                    dy + c.dp(58.0) + i as f32 * c.dp(21.0),
                    c.dp(14.5),
                    pal.text_secondary,
                    false,
                );
            }

            let by = dy + dh - btn_h - c.dp(20.0);
            let btn_gap = c.dp(12.0);
            let bw = (dw - pad_x * 2.0 - btn_gap) * 0.5;
            let bx1 = dx + pad_x;
            let bx2 = bx1 + bw + btn_gap;
            let btn_r = c.dp(14.0);

            c.fill_squircle(bx1, by, bw, btn_h, btn_r, pal.card_alt);
            c.draw_text_centered("取消", bx1 + bw * 0.5, by + c.dp(14.5), c.dp(16.0), pal.text_primary, true);

            let confirm_bg = if dlg.destructive { pal.danger } else { pal.accent };
            c.fill_squircle(bx2, by, bw, btn_h, btn_r, confirm_bg);
            c.draw_text_centered(&dlg.confirm_label, bx2 + bw * 0.5, by + c.dp(14.5), c.dp(16.0), Color::WHITE, true);

            self.hitboxes.push(HitBox { x: bx1, y: by, w: bw, h: btn_h, action: Action::CancelDialog });
            self.hitboxes.push(HitBox { x: bx2, y: by, w: bw, h: btn_h, action: Action::ConfirmDialog });
            return;
        }

        let radius = c.dp(26.0); // sesl_dialog_background_corner_radius
        let btn_bar_h = c.dp(48.0); // sesl_alert_dialog_button_bar_height
        let dh = c.dp(24.0 + 26.0 + 10.0) + body_h + c.dp(18.0) + btn_bar_h + c.dp(8.0);
        let dx = dlg_left;
        let dy = h - dh - c.dp(20.0);

        let dlg_bg = if pal.is_dark {
            Color::from_rgba8(37, 37, 40, 255) // #252528 sesl floating surface
        } else {
            Color::from_rgba8(252, 252, 255, 255) // #FCFCFF One UI light dialog
        };
        c.fill_round_rect(dx, dy, dw, dh, radius, dlg_bg);

        // Title (17sp bold) & Body (14sp)
        c.draw_text(&dlg.title, dx + pad_x, dy + c.dp(24.0), c.dp(17.0), pal.text_primary, true);
        for (i, line) in lines.iter().enumerate() {
            c.draw_text(
                line,
                dx + pad_x,
                dy + c.dp(56.0) + i as f32 * c.dp(21.0),
                c.dp(14.0),
                pal.text_secondary,
                false,
            );
        }

        // Bottom horizontal button bar with vertical center divider (authentic One UI AlertDialog)
        let by = dy + dh - btn_bar_h - c.dp(8.0);
        let half_w = dw * 0.5;
        let div_h = c.dp(20.0);
        c.fill_round_rect(dx + half_w - 0.5, by + (btn_bar_h - div_h) * 0.5, 1.0, div_h, 0.0, pal.divider);

        c.draw_text_centered("取消", dx + half_w * 0.5, by + c.dp(14.0), c.dp(16.5), pal.text_primary, true);
        let confirm_col = if dlg.destructive { pal.danger } else { pal.accent };
        c.draw_text_centered(&dlg.confirm_label, dx + half_w * 1.5, by + c.dp(14.0), c.dp(16.5), confirm_col, true);

        self.hitboxes.push(HitBox {
            x: dx,
            y: by,
            w: half_w,
            h: btn_bar_h + c.dp(8.0),
            action: Action::CancelDialog,
        });
        self.hitboxes.push(HitBox {
            x: dx + half_w,
            y: by,
            w: half_w,
            h: btn_bar_h + c.dp(8.0),
            action: Action::ConfirmDialog,
        });
    }

    /// Brand-native switch pill: HyperOS / Miuix chunky 50x30dp switch (23dp embedded thumb) vs One UI 9 46x26dp.
    fn draw_oneui_switch(&self, c: &mut Canvas, pal: &Palette, right_x: f32, cy: f32, on: bool) {
        if self.is_hyperos() {
            let sw = c.dp(50.0);
            let sh = c.dp(30.0);
            let sx = right_x - sw;
            let sy = cy - sh * 0.5;
            let track = if on { pal.accent } else { pal.switch_off };
            c.fill_round_rect(sx, sy, sw, sh, sh * 0.5, track);
            let knob_r = c.dp(10.8);
            let knob_x = if on { sx + sw - sh * 0.5 } else { sx + sh * 0.5 };
            c.fill_circle(knob_x, cy, knob_r, Color::WHITE);
            return;
        }
        let sw = c.dp(46.0);
        let sh = c.dp(26.0);
        let sx = right_x - sw;
        let sy = cy - sh * 0.5;
        let track = if on { pal.accent } else { pal.switch_off };
        c.fill_round_rect(sx, sy, sw, sh, sh * 0.5, track);
        let knob_r = c.dp(10.2);
        let knob_x = if on { sx + sw - sh * 0.5 } else { sx + sh * 0.5 };
        c.fill_circle(knob_x, cy, knob_r + c.dp(0.6), Color::from_rgba8(0, 0, 0, 24));
        c.fill_circle(knob_x, cy, knob_r, Color::WHITE);
    }

    /// Brand-native activity spinner: HyperOS sweeping circular arc vs Samsung One UI 9 4-dot orbit.
    fn draw_samsung_4dot_spinner(&self, c: &mut Canvas, cx: f32, cy: f32, phase: f32) {
        if self.is_hyperos() {
            let r = c.dp(8.0);
            let stroke = tiny_skia::Stroke {
                width: c.dp(2.2),
                line_cap: tiny_skia::LineCap::Round,
                ..tiny_skia::Stroke::default()
            };
            let mut pb = PathBuilder::new();
            let steps = 18;
            let sweep = std::f32::consts::PI * 1.45;
            for s in 0..=steps {
                let a = phase + sweep * (s as f32 / steps as f32);
                let px = cx + a.cos() * r;
                let py = cy + a.sin() * r;
                if s == 0 { pb.move_to(px, py); } else { pb.line_to(px, py); }
            }
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(Color::from_rgba8(52, 130, 255, 255));
                paint.anti_alias = true;
                c.pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
            return;
        }
        let orbit = c.dp(5.8);
        let dot_r = c.dp(2.8);
        let colors = [
            Color::from_rgba8(47, 120, 240, 255),  // Samsung Blue
            Color::from_rgba8(40, 184, 106, 255),  // Samsung Green
            Color::from_rgba8(92, 164, 255, 220),  // Light Blue
            Color::from_rgba8(72, 206, 152, 220),  // Mint Teal
        ];
        for (i, &col) in colors.iter().enumerate() {
            let ang = phase + i as f32 * std::f32::consts::FRAC_PI_2;
            c.fill_circle(cx + ang.cos() * orbit, cy + ang.sin() * orbit, dot_r, col);
        }
    }

    /// Samsung One UI 9 blue Wi-Fi fan icon + optional bottom-right blue padlock (frame_013/016.png).
    fn draw_oneui_wifi_icon(&self, c: &mut Canvas, cx: f32, cy: f32, rssi: i32, secured: bool, active_col: Color, dim_col: Color) {
        let level = if rssi >= -55 { 3 } else if rssi >= -72 { 2 } else { 1 };
        let base_y = cy + c.dp(7.5);
        // Bottom dot
        c.fill_circle(cx, base_y, c.dp(1.8), active_col);
        // 3 concentric Wi-Fi arcs (~-135deg to -45deg)
        let radii = [c.dp(5.5), c.dp(9.8), c.dp(14.2)];
        let stroke = tiny_skia::Stroke {
            width: c.dp(1.85),
            line_cap: tiny_skia::LineCap::Round,
            ..tiny_skia::Stroke::default()
        };
        for (idx, &rad) in radii.iter().enumerate() {
            let col = if idx < level { active_col } else { dim_col };
            let mut pb = PathBuilder::new();
            let steps = 10;
            let a0 = -std::f32::consts::FRAC_PI_4 * 3.0; // -135 deg
            let a1 = -std::f32::consts::FRAC_PI_4;       // -45 deg
            for s in 0..=steps {
                let t = s as f32 / steps as f32;
                let a = a0 + (a1 - a0) * t;
                let px = cx + a.cos() * rad;
                let py = base_y + a.sin() * rad;
                if s == 0 {
                    pb.move_to(px, py);
                } else {
                    pb.line_to(px, py);
                }
            }
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(col);
                paint.anti_alias = true;
                c.pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
        // Tiny blue padlock at bottom-right of Wi-Fi fan when secured
        if secured {
            let lx = cx + c.dp(7.5);
            let ly = cy + c.dp(4.0);
            let lw = c.dp(6.4);
            let lh = c.dp(5.2);
            c.stroke_round_rect(lx, ly, lw, lh, c.dp(1.3), c.dp(1.2), active_col);
            c.stroke_round_rect(lx + c.dp(1.4), ly - c.dp(2.6), lw - c.dp(2.8), c.dp(3.0), c.dp(1.4), c.dp(1.1), active_col);
        }
    }

    fn render_splash(&mut self, c: &mut Canvas, pal: &Palette, info: &DeviceInfo) {
        let w = c.pixmap.width() as f32;
        let h = c.pixmap.height() as f32;
        c.clear(pal.bg);
        let halo = if pal.is_dark {
            Color::from_rgba8(62, 145, 255, 24)
        } else {
            Color::from_rgba8(3, 129, 254, 18)
        };
        c.fill_circle(w * 0.5, h * 0.40, c.dp(68.0), halo);
        draw_icon(c, IconKind::MeridianEmblem, w * 0.5, h * 0.40, c.dp(92.0), pal.accent);
        c.draw_text_centered("Meridian", w * 0.5, h * 0.505, c.dp(34.0), pal.text_primary, true);
        c.draw_text_centered(
            &format!("{}  ·  {}", info.marketing_name, info.os_name),
            w * 0.5,
            h * 0.568,
            c.dp(13.0),
            pal.text_secondary,
            false,
        );
    }

    fn render_status_bar(
        &mut self,
        c: &mut Canvas,
        pal: &Palette,
        info: &DeviceInfo,
        clock: &str,
    ) {
        let w = c.pixmap.width() as f32;
        let batt = info.battery_pct;
        let charging = info.charging;

        if self.is_hyperos() {
            // Authentic HyperOS status bar: generous 30dp corner inset, clock left,
            // compact temp + slot badge + padlock + iconic solid battery capsule with embedded number!
            let inset_x = c.dp(30.0);
            let cy = c.dp(21.0);
            c.draw_text(clock, inset_x, cy - c.dp(7.0), c.dp(13.8), pal.text_primary, true);

            // Rightmost: solid battery capsule (green #1DCD3A when charging, ink when discharging)
            let cap_w = c.dp(24.0);
            let cap_h = c.dp(13.0);
            let cap_x = w - inset_x - cap_w;
            let cap_y = cy - cap_h * 0.5;
            let cap_col = if charging {
                pal.success
            } else if batt <= 15 {
                pal.danger
            } else {
                pal.text_primary
            };
            let cap_fg = if charging || batt <= 15 || !pal.is_dark {
                Color::WHITE
            } else {
                Color::BLACK
            };
            c.fill_round_rect(cap_x, cap_y, cap_w, cap_h, c.dp(4.5), cap_col);
            c.draw_text_centered(&format!("{batt}"), cap_x + cap_w * 0.5, cap_y + c.dp(2.0), c.dp(9.2), cap_fg, true);

            // Lock/encryption padlock left of battery
            let mut rx = cap_x - c.dp(8.0);
            let lock_col = if info.data_decrypted { pal.text_secondary } else { pal.text_primary };
            draw_icon(c, IconKind::Lock, rx - c.dp(5.0), cy, c.dp(11.5), lock_col);
            rx -= c.dp(16.0);

            // Tiny filled A/B slot badge when A/B device
            let slot_ch = if info.slot_info.contains("Slot A") {
                Some("A")
            } else if info.slot_info.contains("Slot B") {
                Some("B")
            } else {
                None
            };
            if let Some(ch) = slot_ch {
                let ssz = c.dp(13.0);
                let sx = rx - ssz;
                let sy = cy - ssz * 0.5;
                c.fill_round_rect(sx, sy, ssz, ssz, c.dp(3.0), pal.text_primary);
                c.draw_text_centered(
                    ch,
                    sx + ssz * 0.5,
                    sy + c.dp(1.8),
                    c.dp(9.0),
                    if pal.is_dark { Color::BLACK } else { Color::WHITE },
                    true,
                );
                rx = sx - c.dp(7.0);
            }

            // Compact temperature readout (matched crisp weight)
            c.draw_text_right(
                &format!("{:.1}°C", info.temp_celsius),
                rx,
                cy - c.dp(5.5),
                c.dp(11.0),
                pal.text_primary,
                true,
            );
        } else {
            c.draw_text(clock, c.dp(22.0), c.dp(14.0), c.dp(13.5), pal.text_primary, true);

            // Crisp vector battery pill + charging indicator (replaces missing emoji glyph)
            let pct_text = format!("{batt}%");
            let bw = c.dp(22.0);
            let bh = c.dp(11.0);
            let bx = w - c.dp(22.0) - bw;
            let by = c.dp(15.5);
            c.stroke_round_rect(bx, by, bw, bh, c.dp(3.0), c.dp(1.2), pal.text_primary);
            c.fill_round_rect(bx + bw + c.dp(1.0), by + c.dp(3.0), c.dp(2.0), c.dp(5.0), c.dp(1.0), pal.text_primary);
            let fill_w = ((bw - c.dp(4.0)) * (batt.min(100) as f32 / 100.0)).max(c.dp(2.0));
            let fill_col = if charging {
                pal.success
            } else if batt <= 15 {
                pal.danger
            } else {
                pal.text_primary
            };
            c.fill_round_rect(bx + c.dp(2.0), by + c.dp(2.0), fill_w, bh - c.dp(4.0), c.dp(1.5), fill_col);
            c.draw_text_right(&pct_text, bx - c.dp(6.0), c.dp(14.0), c.dp(12.5), pal.text_primary, false);
        }

        // Tapping status bar also opens Quick Panel
        self.hitboxes.push(HitBox {
            x: 0.0,
            y: 0.0,
            w,
            h: c.dp(42.0),
            action: Action::OpenQuickPanel,
        });
    }

    #[inline]
    fn qp_content_pad(&self, w: f32, scale: f32) -> f32 {
        let base = if self.is_hyperos() { 12.0 } else { 16.0 } * scale;
        let max_cw = 540.0 * scale;
        ((w - max_cw) * 0.5).max(base)
    }

    fn render_quick_panel_fast(
        &mut self,
        pixmap: &mut Pixmap,
        fonts: &FontPack,
        pal: &Palette,
        info: &DeviceInfo,
        clock: &str,
        date_zh: &str,
        anim: f32,
        mtp_on: bool,
    ) {
        let pw = pixmap.width();
        let ph = pixmap.height();
        let scale = dp_scale_for(pw as f32, ph as f32);
        let dp = |v: f32| v * scale;
        let w = pw as f32;
        let h = ph as f32;

        let sheet_h = dp(468.0).min(h * 0.82);
        let sheet_h_px = (sheet_h.ceil() as u32).min(ph).max(1);
        let y_shift = -(1.0 - anim) * sheet_h;

        // 1. Rebuild cached Quick Panel sheet Pixmap ONLY when its content changes
        let key = (
            pw,
            sheet_h_px,
            self.brightness_pct,
            self.haptic_pct,
            self.haptic_enabled,
            mtp_on,
            self.mode,
            self.skin,
            format!("{clock}|auto={}", self.auto_brightness),
        );
        if self.qp_sheet.is_none() || self.qp_sheet_key.as_ref() != Some(&key) {
            if let Some(mut sheet_pm) = Pixmap::new(pw, sheet_h_px) {
                sheet_pm.fill(Color::TRANSPARENT);
                let mut sc = Canvas::with_scale(&mut sheet_pm, fonts, scale);
                self.paint_quick_panel_sheet(&mut sc, pal, info, clock, date_zh, sheet_h, mtp_on);
                self.qp_sheet = Some(sheet_pm);
                self.qp_sheet_key = Some(key);
            }
        }

        // 2. Ultra-fast single-pass composite of cached qp_backdrop (dimmed) + cached qp_sheet
        let dim_alpha = (145.0 * anim).round().clamp(0.0, 145.0) as u32;
        let inv_dim = 256u32 - dim_alpha;
        let sheet_bottom = ((y_shift + sheet_h).round() as i32).clamp(0, ph as i32) as usize;
        let corner_rows = (dp(32.0).ceil() as usize).min(sheet_h_px as usize);
        let solid_end = sheet_bottom.saturating_sub(corner_rows);
        let row_bytes = (pw as usize) * 4;
        let sheet_src_y0 = (sheet_h_px as usize).saturating_sub(sheet_bottom);

        if let (Some(bg_bytes), Some(sheet_pm)) = (&self.qp_backdrop, &self.qp_sheet) {
            let sheet_bytes = sheet_pm.data();
            let dst = pixmap.data_mut();
            let total_rows = ph as usize;

            // Band A: Solid opaque Quick Panel body -> pure memcpy (zero blending, zero backdrop read!)
            if solid_end > 0 {
                let src_off = sheet_src_y0 * row_bytes;
                let len = solid_end * row_bytes;
                if src_off + len <= sheet_bytes.len() && len <= dst.len() {
                    dst[..len].copy_from_slice(&sheet_bytes[src_off..src_off + len]);
                }
            }

            // Band B: Rounded bottom corner strip (~32dp) -> dim backdrop + SrcOver premultiplied sheet
            for y in solid_end..sheet_bottom {
                let sy = sheet_src_y0 + y;
                let d_off = y * row_bytes;
                let s_off = sy * row_bytes;
                if s_off + row_bytes > sheet_bytes.len() || d_off + row_bytes > dst.len() {
                    continue;
                }
                let d_row = &mut dst[d_off..d_off + row_bytes];
                let b_row = &bg_bytes[d_off..d_off + row_bytes];
                let s_row = &sheet_bytes[s_off..s_off + row_bytes];
                for x in (0..row_bytes).step_by(4) {
                    let sa = s_row[x + 3] as u32;
                    if sa == 255 {
                        d_row[x] = s_row[x];
                        d_row[x + 1] = s_row[x + 1];
                        d_row[x + 2] = s_row[x + 2];
                        d_row[x + 3] = 255;
                    } else {
                        let br = (b_row[x] as u32 * inv_dim) >> 8;
                        let bg = (b_row[x + 1] as u32 * inv_dim) >> 8;
                        let bb = (b_row[x + 2] as u32 * inv_dim) >> 8;
                        if sa == 0 {
                            d_row[x] = br as u8;
                            d_row[x + 1] = bg as u8;
                            d_row[x + 2] = bb as u8;
                            d_row[x + 3] = 255;
                        } else {
                            let inv_sa = 255 - sa;
                            d_row[x] = (s_row[x] as u32 + ((br * inv_sa) >> 8)).min(255) as u8;
                            d_row[x + 1] = (s_row[x + 1] as u32 + ((bg * inv_sa) >> 8)).min(255) as u8;
                            d_row[x + 2] = (s_row[x + 2] as u32 + ((bb * inv_sa) >> 8)).min(255) as u8;
                            d_row[x + 3] = 255;
                        }
                    }
                }
            }

            // Band C: Dimmed backdrop below sheet -> fast integer multiply
            for y in sheet_bottom..total_rows {
                let off = y * row_bytes;
                let d_row = &mut dst[off..off + row_bytes];
                let b_row = &bg_bytes[off..off + row_bytes];
                for (dpix, bpix) in d_row.chunks_exact_mut(4).zip(b_row.chunks_exact(4)) {
                    dpix[0] = ((bpix[0] as u32 * inv_dim) >> 8) as u8;
                    dpix[1] = ((bpix[1] as u32 * inv_dim) >> 8) as u8;
                    dpix[2] = ((bpix[2] as u32 * inv_dim) >> 8) as u8;
                    dpix[3] = 255;
                }
            }
        }

        // 3. Populate hitboxes & slider rects for the current y_shift (pure math, <0.005ms)
        let pad = self.qp_content_pad(w, scale);
        let cw = w - pad * 2.0;
        let sl_y = y_shift + dp(if self.is_hyperos() { 348.0 } else { 354.0 });
        let sl_h = dp(48.0);
        let sl_gap = dp(12.0);
        let sl_w = (cw - sl_gap) * 0.5;
        self.brightness_slider = Some(SliderRect { x: pad, y: sl_y, w: sl_w, h: sl_h });
        self.haptic_slider = Some(SliderRect { x: pad + sl_w + sl_gap, y: sl_y, w: sl_w, h: sl_h });

        if self.quick_panel_open {
            self.hitboxes.clear();
            self.hitboxes.push(HitBox { x: 0.0, y: 0.0, w, h, action: Action::CloseQuickPanel });
            self.hitboxes.push(HitBox { x: 0.0, y: y_shift, w, h: sheet_h, action: Action::DismissToast });

            if self.is_hyperos() {
                // HyperOS Control Center hitboxes: 2x1 Big Hero Toggle Pills + 3x2 Compact Squircle Pills
                let hero_y = y_shift + dp(84.0);
                let hero_h = dp(64.0);
                let hero_gap = dp(10.0);
                let hero_w = (cw - hero_gap) * 0.5;
                self.hitboxes.push(HitBox { x: pad, y: hero_y, w: hero_w, h: hero_h, action: Action::ToggleColorMode });
                self.hitboxes.push(HitBox { x: pad + hero_w + hero_gap, y: hero_y, w: hero_w, h: hero_h, action: Action::ToggleMtp });

                let sub_actions = [
                    Action::ToggleHaptic,
                    Action::Navigate(Page::Modules),
                    Action::Navigate(Page::Files),
                    Action::Navigate(Page::Terminal),
                    Action::Navigate(Page::Wifi),
                    Action::SleepScreen,
                ];
                let cols = 3usize;
                let pill_gap = dp(8.0);
                let pill_w = (cw - pill_gap * 2.0) / 3.0;
                let pill_h = dp(44.0);
                let py0 = y_shift + dp(160.0);
                for (idx, action) in sub_actions.into_iter().enumerate() {
                    let col = (idx % cols) as f32;
                    let row = (idx / cols) as f32;
                    self.hitboxes.push(HitBox {
                        x: pad + col * (pill_w + pill_gap),
                        y: py0 + row * (pill_h + dp(10.0)),
                        w: pill_w,
                        h: pill_h,
                        action,
                    });
                }
            } else {
                let actions = [
                    Action::ToggleColorMode,
                    Action::ToggleHaptic,
                    Action::ToggleMtp,
                    Action::Navigate(Page::Modules),
                    Action::Navigate(Page::Files),
                    Action::Navigate(Page::Terminal),
                    Action::Navigate(Page::Wifi),
                    Action::SleepScreen,
                ];
                let cols = 4usize;
                let pad_x = pad + dp(4.0);
                let cell_w = (w - pad_x * 2.0) / cols as f32;
                let tile_y0 = y_shift + dp(92.0);
                let row_gap = dp(88.0);
                let tile_r = dp(25.0);
                for (idx, action) in actions.into_iter().enumerate() {
                    let col = idx % cols;
                    let row = idx / cols;
                    let cx = pad_x + (col as f32 + 0.5) * cell_w;
                    let cy = tile_y0 + row as f32 * row_gap + tile_r;
                    self.hitboxes.push(HitBox {
                        x: cx - tile_r - dp(6.0),
                        y: cy - tile_r - dp(4.0),
                        w: (tile_r + dp(6.0)) * 2.0,
                        h: tile_r * 2.0 + dp(26.0),
                        action,
                    });
                }
            }
        }
    }

    fn paint_quick_panel_sheet(
        &self,
        c: &mut Canvas,
        pal: &Palette,
        info: &DeviceInfo,
        clock: &str,
        date_zh: &str,
        sheet_h: f32,
        mtp_on: bool,
    ) {
        let w = c.pixmap.width() as f32;
        let sheet_bg = if self.is_hyperos() {
            if pal.is_dark { Color::from_rgba8(20, 20, 22, 255) } else { Color::from_rgba8(247, 247, 247, 255) }
        } else if pal.is_dark {
            Color::from_rgba8(24, 24, 29, 255)
        } else {
            Color::from_rgba8(248, 248, 251, 255)
        };
        self.fill_surface(c, 0.0, -c.dp(24.0), w, sheet_h + c.dp(24.0), c.dp(if self.is_hyperos() { 28.0 } else { 30.0 }), sheet_bg);

        let pad = self.qp_content_pad(w, c.scale);
        let cw = w - pad * 2.0;

        // Big Clock + Date header
        c.draw_text(clock, pad + c.dp(4.0), c.dp(26.0), c.dp(34.0), pal.text_primary, true);
        c.draw_text(date_zh, pad + c.dp(108.0), c.dp(41.0), c.dp(13.5), pal.text_secondary, false);

        if self.is_hyperos() {
            // Authentic HyperOS Control Center: 2x1 Big Hero Toggle Pills + 3x2 Squircle Pills
            let hero_y = c.dp(84.0);
            let hero_h = c.dp(64.0);
            let hero_gap = c.dp(10.0);
            let hero_w = (cw - hero_gap) * 0.5;
            let hero_items = [
                (
                    if pal.is_dark { IconKind::Sun } else { IconKind::Moon },
                    if pal.is_dark { "深色模式" } else { "浅色模式" },
                    if pal.is_dark { "已开启" } else { "日间" },
                    pal.is_dark,
                ),
                (
                    IconKind::Mount,
                    "MTP 传输",
                    if mtp_on { "已开启" } else { "已关闭" },
                    mtp_on,
                ),
            ];
            for (i, (icon, title, sub, active)) in hero_items.iter().enumerate() {
                let hx = pad + i as f32 * (hero_w + hero_gap);
                let bg = if *active { pal.accent } else { pal.card };
                let fg = if *active { Color::WHITE } else { pal.text_primary };
                let sub_col = if *active { Color::from_rgba8(255, 255, 255, 210) } else { pal.text_secondary };
                c.fill_squircle(hx, hero_y, hero_w, hero_h, c.dp(18.0), bg);
                let icx = hx + c.dp(26.0);
                let icy = hero_y + hero_h * 0.5;
                if !*active {
                    c.fill_squircle(icx - c.dp(16.0), icy - c.dp(16.0), c.dp(32.0), c.dp(32.0), c.dp(10.0), pal.card_alt);
                }
                draw_icon(c, *icon, icx, icy, c.dp(19.0), fg);
                c.draw_text(title, hx + c.dp(50.0), hero_y + c.dp(15.0), c.dp(14.5), fg, true);
                c.draw_text(sub, hx + c.dp(50.0), hero_y + c.dp(36.0), c.dp(11.5), sub_col, false);
            }

            let sub_tiles: [(IconKind, &str, bool); 6] = [
                (IconKind::Vibrate, "震动", self.haptic_enabled),
                (IconKind::Shield, "模块", false),
                (IconKind::Files, "文件", false),
                (IconKind::Tools, "终端", false),
                (IconKind::Wifi, "WLAN", false),
                (IconKind::Reboot, "熄屏", false),
            ];
            let cols = 3usize;
            let pill_gap = c.dp(8.0);
            let pill_w = (cw - pill_gap * 2.0) / 3.0;
            let pill_h = c.dp(44.0);
            let py0 = c.dp(160.0);
            for (idx, (icon, label, active)) in sub_tiles.iter().enumerate() {
                let col = (idx % cols) as f32;
                let row = (idx / cols) as f32;
                let px = pad + col * (pill_w + pill_gap);
                let py = py0 + row * (pill_h + c.dp(10.0));
                let bg = if *active { pal.accent } else { pal.card };
                let fg = if *active { Color::WHITE } else { pal.text_primary };
                c.fill_squircle(px, py, pill_w, pill_h, c.dp(14.0), bg);
                draw_icon(c, *icon, px + c.dp(22.0), py + pill_h * 0.5, c.dp(17.5), fg);
                c.draw_text(label, px + c.dp(40.0), py + c.dp(13.5), c.dp(13.0), fg, *active);
            }
        } else {
            // 4x2 Circular One UI Quick Tiles
            let tiles: [(IconKind, &str, bool); 8] = [
                (if pal.is_dark { IconKind::Sun } else { IconKind::Moon }, if pal.is_dark { "深色" } else { "浅色" }, pal.is_dark),
                (IconKind::Vibrate, "震动", self.haptic_enabled),
                (IconKind::Mount, "MTP 传输", mtp_on),
                (IconKind::Shield, "模块管理", false),
                (IconKind::Files, "文件管理", false),
                (IconKind::Tools, "终端", false),
                (IconKind::Wifi, "Wi-Fi", false),
                (IconKind::Reboot, "熄屏", false),
            ];

            let cols = 4usize;
            let pad_x = pad + c.dp(4.0);
            let cell_w = (w - pad_x * 2.0) / cols as f32;
            let tile_y0 = c.dp(92.0);
            let row_gap = c.dp(88.0);
            let tile_r = c.dp(25.0);

            for (idx, (icon, label, active)) in tiles.iter().enumerate() {
                let col = idx % cols;
                let row = idx / cols;
                let cx = pad_x + (col as f32 + 0.5) * cell_w;
                let cy = tile_y0 + row as f32 * row_gap + tile_r;
                let bg = if *active { pal.accent } else { pal.card_alt };
                let fg = if *active { Color::WHITE } else { pal.text_primary };
                c.fill_circle(cx, cy, tile_r, bg);
                draw_icon(c, *icon, cx, cy, c.dp(21.0), fg);
                c.draw_text_centered(label, cx, cy + tile_r + c.dp(8.0), c.dp(11.5), pal.text_secondary, false);
            }
        }

        // Live Hardware Telemetry Pill (Data / Slot / Battery / Temperature)
        let tel_y = c.dp(if self.is_hyperos() { 274.0 } else { 278.0 });
        let tel_h = c.dp(60.0);
        self.fill_surface(c, pad, tel_y, cw, tel_h, c.dp(if self.is_hyperos() { 16.0 } else { 24.0 }), pal.card);

        let dec_val = if info.data_decrypted { "已解密" } else { "已加密" };
        let slot_val = if info.slot_info.contains("Slot A") {
            "Slot A"
        } else if info.slot_info.contains("Slot B") {
            "Slot B"
        } else {
            "Non-A/B"
        };
        let batt_val = format!("{}%", info.battery_pct);
        let temp_val = format!("{:.1}°C", info.temp_celsius);
        let stats = [
            (dec_val, "数据"),
            (slot_val, "分区"),
            (batt_val.as_str(), "电量"),
            (temp_val.as_str(), "温度"),
        ];
        let seg_w = cw / 4.0;
        for (i, (val, cap)) in stats.iter().enumerate() {
            let sx = pad + (i as f32 + 0.5) * seg_w;
            c.draw_text_centered(val, sx, tel_y + c.dp(12.0), c.dp(14.0), pal.text_primary, true);
            c.draw_text_centered(cap, sx, tel_y + c.dp(34.0), c.dp(11.0), pal.text_secondary, false);
        }

        // Side-by-side Sliders: Brightness & Haptic Strength (HyperOS 16dp squircle vs One UI pill)
        let sl_y = c.dp(if self.is_hyperos() { 348.0 } else { 354.0 });
        let sl_h = c.dp(48.0);
        let sl_gap = c.dp(12.0);
        let sl_w = (cw - sl_gap) * 0.5;
        let sl_r = if self.is_hyperos() { c.dp(16.0) } else { sl_h * 0.5 };
        let sl_track_bg = if self.is_hyperos() { pal.card } else { pal.card_alt };

        let bx = pad;
        self.fill_surface(c, bx, sl_y, sl_w, sl_h, sl_r, sl_track_bg);
        let bf = (sl_w * (self.brightness_pct as f32 / 100.0)).max(sl_h);
        self.fill_surface(c, bx, sl_y, bf, sl_h, sl_r, pal.accent);
        draw_icon(c, IconKind::Sun, bx + sl_h * 0.5, sl_y + sl_h * 0.5, c.dp(19.0), Color::WHITE);
        c.draw_text_right(
            &format!("{}%", self.brightness_pct),
            bx + sl_w - c.dp(40.0),
            sl_y + c.dp(15.0),
            c.dp(11.5),
            if self.brightness_pct > 58 { Color::WHITE } else { pal.text_primary },
            true,
        );
        // Embedded 'A' (Auto-Brightness) toggle circle inside brightness slider
        let ax = bx + sl_w - c.dp(22.0);
        let ay = sl_y + sl_h * 0.5;
        let ar = c.dp(14.5);
        let (abg, afg) = if self.auto_brightness {
            if self.brightness_pct > 82 {
                (Color::WHITE, pal.accent)
            } else {
                (pal.accent, Color::WHITE)
            }
        } else {
            (pal.card_alt, pal.text_secondary)
        };
        c.fill_circle(ax, ay, ar, abg);
        c.draw_text_centered("A", ax, ay - c.dp(6.5), c.dp(12.0), afg, true);

        let hx = pad + sl_w + sl_gap;
        self.fill_surface(c, hx, sl_y, sl_w, sl_h, sl_r, sl_track_bg);
        let hf = if self.haptic_pct == 0 {
            sl_h
        } else {
            (sl_w * (self.haptic_pct as f32 / 100.0)).max(sl_h)
        };
        let h_col = if self.haptic_enabled && self.haptic_pct > 0 { pal.accent } else { pal.switch_off };
        self.fill_surface(c, hx, sl_y, hf, sl_h, sl_r, h_col);
        draw_icon(c, IconKind::Vibrate, hx + sl_h * 0.5, sl_y + sl_h * 0.5, c.dp(19.0), Color::WHITE);
        c.draw_text_right(
            &format!("{}%", self.haptic_pct),
            hx + sl_w - c.dp(12.0),
            sl_y + c.dp(15.0),
            c.dp(12.0),
            if self.haptic_pct > 72 { Color::WHITE } else { pal.text_primary },
            true,
        );

        // Bottom pill grab handle
        let hw = c.dp(42.0);
        c.fill_round_rect((w - hw) * 0.5, sheet_h - c.dp(16.0), hw, c.dp(4.5), c.dp(2.25), pal.text_muted);
    }

    /// Native One UI 9 Settings Home Screen:
    /// Scrolling cards rendered FIRST, then opaque collapsible top app bar painted cleanly on top
    /// so cards never bleed through the title or overlap the status bar.
    fn finish_scroll_bounds(&mut self, c: &Canvas, content_end_y: f32) {
        let unscrolled_end = content_end_y + self.scroll_y;
        let view_h = c.pixmap.height() as f32;
        self.max_scroll_y = (unscrolled_end - view_h + c.dp(36.0)).max(0.0);
        if self.scroll_y > self.max_scroll_y {
            self.scroll_y = self.max_scroll_y;
        }
    }

    /// HyperOS / Miuix `31dp` chunky capsule slider with a `23dp` pure-white circular thumb
    /// nested completely inside the filled blue capsule with a clean 4dp halo.
    fn draw_hyperos_capsule_slider(&self, c: &mut Canvas, pal: &Palette, x: f32, y: f32, w: f32, h: f32, pct: u8) {
        let r = h * 0.5;
        c.fill_round_rect(x, y, w, h, r, pal.card_alt);
        let frac = (pct as f32 / 100.0).clamp(0.0, 1.0);
        let fill_w = (h + (w - h) * frac).clamp(h, w);
        c.fill_round_rect(x, y, fill_w, h, r, pal.accent);
        let thumb_r = (h - c.dp(8.0)) * 0.5;
        let thumb_cx = x + fill_w - r;
        let thumb_cy = y + r;
        c.fill_circle(thumb_cx, thumb_cy, thumb_r, Color::WHITE);
    }

    fn render_home(&mut self, c: &mut Canvas, pal: &Palette, info: &DeviceInfo, backend: &dyn PlatformBackend) {
        let w = c.pixmap.width() as f32;
        let is_hyper = self.is_hyperos();
        let pad = c.dp(if is_hyper { 12.0 } else { 16.0 });
        let cw = w - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        if is_hyper {
            // Authentic HyperOS / Miuix Home Screen:
            // Radical restraint — generous airy top band above Regular-weight Large Title,
            // zero bottom nav bar, zero borders/shadows, zero dividers inside grouped cards,
            // uniform 28dp crisp squircles aligned on one razor-sharp vertical text column!
            let collapse = (self.scroll_y / c.dp(68.0)).clamp(0.0, 1.0);
            let header_h = c.dp(136.0 - 52.0 * collapse);
            let mut y = c.dp(142.0) - self.scroll_y * 0.85;

            // 1. Standalone Hero Device Card (70dp, neutral light-gray circle + white phone glyph)
            let dev_h = c.dp(70.0);
            c.fill_squircle(pad, y, cw, dev_h, r, pal.card);
            let icon_cx = pad + c.dp(32.0);
            let icon_cy = y + dev_h * 0.5;
            let circle_bg = if pal.is_dark {
                Color::from_rgba8(46, 46, 48, 255)
            } else {
                Color::from_rgba8(221, 223, 226, 255)
            };
            c.fill_circle(icon_cx, icon_cy, c.dp(17.0), circle_bg);
            draw_icon(c, IconKind::Phone, icon_cx, icon_cy, c.dp(18.0), Color::WHITE);

            let text_x = pad + c.dp(62.0);
            c.draw_text(&info.marketing_name, text_x, y + c.dp(14.0), c.dp(16.8), pal.text_primary, false);
            c.draw_text(
                &format!("{} · {}", info.codename, info.os_name),
                text_x,
                y + c.dp(39.0),
                c.dp(13.0),
                pal.text_secondary,
                false,
            );
            draw_icon(c, IconKind::ChevronRight, pad + cw - c.dp(20.0), icon_cy, c.dp(14.0), pal.text_muted);
            self.hitboxes.push(HitBox {
                x: pad,
                y,
                w: cw,
                h: dev_h,
                action: Action::Navigate(Page::About),
            });
            y += dev_h + c.dp(12.0);

            // 2. Standalone WLAN Card (56dp, HyperOS Blue 28dp crisp squircle + live status)
            let wlan_h = c.dp(56.0);
            c.fill_squircle(pad, y, cw, wlan_h, r, pal.card);
            let wcy = y + wlan_h * 0.5;
            let sq = c.dp(28.0);
            c.fill_squircle(icon_cx - sq * 0.5, wcy - sq * 0.5, sq, sq, c.dp(6.0), Color::from_rgba8(74, 128, 247, 255));
            draw_icon(c, IconKind::Wifi, icon_cx, wcy, c.dp(15.5), Color::WHITE);
            c.draw_text("WLAN", text_x, wcy - c.dp(9.2), c.dp(16.2), pal.text_primary, false);
            let wifi_st = backend.wifi_status();
            let wifi_val = if wifi_st.connected && !wifi_st.ssid.is_empty() {
                wifi_st.ssid.as_str()
            } else if wifi_st.available {
                "已开启"
            } else {
                "已关闭"
            };
            let val_col = if pal.is_dark { pal.text_secondary } else { Color::from_rgba8(140, 140, 140, 255) };
            c.draw_text_right(wifi_val, pad + cw - c.dp(32.0), wcy - c.dp(8.0), c.dp(14.2), val_col, false);
            draw_icon(c, IconKind::ChevronRight, pad + cw - c.dp(20.0), wcy, c.dp(14.0), pal.text_muted);
            self.hitboxes.push(HitBox {
                x: pad,
                y,
                w: cw,
                h: wlan_h,
                action: Action::Navigate(Page::Wifi),
            });
            y += wlan_h + c.dp(12.0);

            // 3. Core Recovery Actions Card (ZERO dividers, uniform 28dp HyperOS colored squircles)
            let dec_status = if info.data_decrypted { "已解密" } else { "未解密" };
            y = self.render_hyperos_group(
                c,
                pal,
                pad,
                y,
                cw,
                &[
                    (IconKind::Install, Color::from_rgba8(97, 202, 81, 255), "安装", "", Action::Navigate(Page::Install)),
                    (IconKind::Shield, Color::from_rgba8(74, 128, 247, 255), "备份与恢复", "", Action::Navigate(Page::Backup)),
                    (IconKind::Mount, Color::from_rgba8(143, 156, 174, 255), "挂载", dec_status, Action::Navigate(Page::Mount)),
                    (IconKind::Wipe, Color::from_rgba8(242, 83, 75, 255), "清除数据", "", Action::Navigate(Page::Wipe)),
                ],
            );

            // 4. Maintenance, Settings & Power Card (ZERO dividers)
            let end_y = self.render_hyperos_group(
                c,
                pal,
                pad,
                y,
                cw,
                &[
                    (IconKind::Files, Color::from_rgba8(116, 104, 240, 255), "文件管理", "", Action::Navigate(Page::Files)),
                    (IconKind::Tools, Color::from_rgba8(143, 156, 174, 255), "高级", "", Action::Navigate(Page::Tools)),
                    (IconKind::Settings, Color::from_rgba8(143, 156, 174, 255), "设置", "", Action::Navigate(Page::Settings)),
                    (IconKind::Reboot, Color::from_rgba8(255, 146, 46, 255), "重启", "系统", Action::Navigate(Page::Reboot)),
                ],
            );
            self.finish_scroll_bounds(c, end_y);

            // Airy HyperOS LargeTopAppBar: pure flat canvas mask + crisp Regular 38sp title aligned at x=26dp!
            c.fill_round_rect(0.0, 0.0, w, header_h, 0.0, pal.bg);
            let title_size = c.dp(38.0 - 15.0 * collapse);
            let title_y = c.dp(74.0 - 26.0 * collapse);
            c.draw_text("Meridian", c.dp(26.0), title_y, title_size, pal.text_primary, false);
            return;
        }

        // Authentic One UI 9 collapsible AppBar (SecSettings.apk: 56dp toolbar + ~105dp extended title)
        let collapse = (self.scroll_y / c.dp(92.0)).clamp(0.0, 1.0);
        let header_h = c.dp(156.0 - 66.0 * collapse);
        let mut y = c.dp(162.0) - self.scroll_y * 0.85;

        // Top Device Profile Card (just like One UI Settings top Samsung Account / Device card)
        let dev_h = c.dp(86.0);
        c.fill_round_rect(pad, y, cw, dev_h, r, pal.card);
        let avatar_cx = pad + c.dp(34.0);
        let avatar_cy = y + dev_h * 0.5;
        c.fill_circle(avatar_cx, avatar_cy, c.dp(21.0), pal.accent_soft);
        draw_icon(c, IconKind::Phone, avatar_cx, avatar_cy, c.dp(22.0), pal.accent);

        let tx = pad + c.dp(66.0);
        c.draw_text(&info.marketing_name, tx, y + c.dp(16.0), c.dp(16.5), pal.text_primary, true);
        c.draw_text(
            &format!("{}  ·  {}", info.model, info.os_name),
            tx,
            y + c.dp(39.0),
            c.dp(12.2),
            pal.text_secondary,
            false,
        );

        // Slim storage bar inside top device card
        let bar_y = y + c.dp(62.0);
        let bar_w = cw - c.dp(106.0);
        let ratio = if info.storage_total_gb > 0.0 {
            (info.storage_used_gb / info.storage_total_gb).clamp(0.04, 1.0)
        } else {
            0.35
        };
        c.fill_round_rect(tx, bar_y, bar_w, c.dp(5.0), c.dp(2.5), pal.card_alt);
        c.fill_round_rect(tx, bar_y, bar_w * ratio, c.dp(5.0), c.dp(2.5), pal.accent);
        draw_icon(c, IconKind::ChevronRight, pad + cw - c.dp(22.0), avatar_cy, c.dp(14.0), pal.text_muted);

        self.hitboxes.push(HitBox {
            x: pad,
            y,
            w: cw,
            h: dev_h,
            action: Action::Navigate(Page::About),
        });
        y += dev_h + c.dp(14.0);

        // Group 1: Core Recovery Operations
        y = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (IconKind::Install, Color::from_rgba8(52, 130, 255, 255), "安装刷机包", "", Action::Navigate(Page::Install)),
                (IconKind::Shield, Color::from_rgba8(99, 102, 241, 255), "备份与恢复", "", Action::Navigate(Page::Backup)),
                (IconKind::Wipe, Color::from_rgba8(245, 136, 36, 255), "清除与格式化", "", Action::Navigate(Page::Wipe)),
                (IconKind::Mount, Color::from_rgba8(24, 184, 153, 255), "分区挂载", "", Action::Navigate(Page::Mount)),
            ],
        );

        // Group 2: Advanced Tools & About Device
        y = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (IconKind::Tools, Color::from_rgba8(123, 97, 255, 255), "高级工具", "", Action::Navigate(Page::Tools)),
                (IconKind::Info, Color::from_rgba8(52, 130, 255, 255), "关于设备", "", Action::Navigate(Page::About)),
            ],
        );

        // Group 3: Appearance & Power
        let end_y = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (IconKind::Settings, Color::from_rgba8(48, 186, 98, 255), "外观与设置", "", Action::Navigate(Page::Settings)),
                (IconKind::Reboot, Color::from_rgba8(239, 83, 80, 255), "电源与重启", "", Action::Navigate(Page::Reboot)),
            ],
        );
        self.finish_scroll_bounds(c, end_y);

        // Paint opaque collapsible top header mask OVER scrolled cards (zero bleed-through!)
        c.fill_round_rect(0.0, 0.0, w, header_h, 0.0, pal.bg);
        if collapse > 0.65 {
            c.fill_round_rect(0.0, header_h - 1.0, w, 1.0, 0.0, pal.divider);
        }
        let title_size = c.dp(34.0 - 14.0 * collapse); // One UI 9: 34sp -> 20sp
        let title_y = c.dp(84.0 - 34.0 * collapse);
        c.draw_text("Meridian", c.dp(24.0), title_y, title_size, pal.text_primary, true);

        let icon_cx = w - c.dp(34.0);
        let icon_cy = title_y + title_size * 0.55;
        let quick_icon = if pal.is_dark { IconKind::Sun } else { IconKind::Moon };
        draw_icon(c, quick_icon, icon_cx, icon_cy, c.dp(20.0), pal.text_primary);
        self.hitboxes.push(HitBox {
            x: icon_cx - c.dp(24.0),
            y: icon_cy - c.dp(24.0),
            w: c.dp(48.0),
            h: c.dp(48.0),
            action: Action::ToggleColorMode,
        });
    }

    /// HyperOS / Miuix flat grouped card: ZERO internal dividers, uniform 28dp filled squircles,
    /// crisp Regular-weight labels aligned on one vertical column, optional muted right-side value.
    fn render_hyperos_group(
        &mut self,
        c: &mut Canvas,
        pal: &Palette,
        x: f32,
        y: f32,
        w: f32,
        rows: &[(IconKind, Color, &str, &str, Action)],
    ) -> f32 {
        let row_h = c.dp(56.0);
        let total_h = row_h * rows.len() as f32;
        let r = c.dp(pal.card_radius_dp);
        c.fill_squircle(x, y, w, total_h, r, pal.card);

        let sq = c.dp(28.0);
        let icon_cx = x + c.dp(32.0);
        let text_x = x + c.dp(62.0);
        let val_col = if pal.is_dark { pal.text_secondary } else { Color::from_rgba8(140, 140, 140, 255) };
        for (i, (icon, badge_color, title, right_val, action)) in rows.iter().enumerate() {
            let ry = y + i as f32 * row_h;
            let icy = ry + row_h * 0.5;
            c.fill_squircle(icon_cx - sq * 0.5, icy - sq * 0.5, sq, sq, c.dp(6.0), *badge_color);
            draw_icon(c, *icon, icon_cx, icy, c.dp(15.5), Color::WHITE);
            c.draw_text(title, text_x, icy - c.dp(9.2), c.dp(16.2), pal.text_primary, false);
            if !right_val.is_empty() {
                c.draw_text_right(right_val, x + w - c.dp(32.0), icy - c.dp(8.0), c.dp(14.2), val_col, false);
            }
            draw_icon(c, IconKind::ChevronRight, x + w - c.dp(20.0), icy, c.dp(14.0), pal.text_muted);
            self.hitboxes.push(HitBox {
                x,
                y: ry,
                w,
                h: row_h,
                action: action.clone(),
            });
        }
        y + total_h + c.dp(12.0)
    }

    fn render_settings_group(
        &mut self,
        c: &mut Canvas,
        pal: &Palette,
        x: f32,
        y: f32,
        w: f32,
        rows: &[(IconKind, Color, &str, &str, Action)],
    ) -> f32 {
        let is_hyper = self.is_hyperos();
        let has_any_sub = rows.iter().any(|(_, _, _, sub, _)| !sub.is_empty());
        let row_h = if has_any_sub { c.dp(66.0) } else { c.dp(56.0) };
        let total_h = row_h * rows.len() as f32;
        let r = c.dp(pal.card_radius_dp);
        self.fill_surface(c, x, y, w, total_h, r, pal.card);

        for (i, (icon, badge_color, title, sub, action)) in rows.iter().enumerate() {
            let ry = y + i as f32 * row_h;
            if i > 0 && !is_hyper {
                c.fill_round_rect(x + c.dp(64.0), ry, w - c.dp(80.0), 1.0, 0.0, pal.divider);
            }
            let icx = x + c.dp(32.0);
            let icy = ry + row_h * 0.5;
            if is_hyper {
                // HyperOS uniform 28dp filled squircle with crisp white icon (zero dividers!)
                let sz = c.dp(28.0);
                c.fill_squircle(icx - sz * 0.5, icy - sz * 0.5, sz, sz, c.dp(7.5), *badge_color);
                draw_icon(c, *icon, icx, icy, c.dp(15.5), Color::WHITE);
            } else {
                c.fill_circle(icx, icy, c.dp(17.0), *badge_color);
                draw_icon(c, *icon, icx, icy, c.dp(17.0), Color::WHITE);
            }

            let text_x = x + c.dp(if is_hyper { 60.0 } else { 64.0 });
            if sub.is_empty() {
                c.draw_text(title, text_x, ry + row_h * 0.5 - c.dp(9.5), c.dp(16.0), pal.text_primary, false);
            } else {
                c.draw_text(title, text_x, ry + c.dp(14.0), c.dp(15.5), pal.text_primary, false);
                c.draw_text(sub, text_x, ry + c.dp(37.0), c.dp(12.2), pal.accent, false);
            }
            draw_icon(c, IconKind::ChevronRight, x + w - c.dp(20.0), icy, c.dp(13.0), pal.text_muted);

            self.hitboxes.push(HitBox {
                x,
                y: ry,
                w,
                h: row_h,
                action: action.clone(),
            });
        }
        y + total_h + c.dp(if is_hyper { 12.0 } else { 14.0 })
    }

    fn render_sub_header_overlay(&mut self, c: &mut Canvas, pal: &Palette, title: &str) {
        let w = c.pixmap.width() as f32;
        if self.is_hyperos() {
            // Authentic HyperOS / Miuix sub-page header:
            // Standalone crisp 22dp hairline '<' back chevron on upper row + Regular-weight 36sp Large Title below,
            // collapsing cleanly into the compact top bar as you scroll!
            let collapse = (self.scroll_y / c.dp(56.0)).clamp(0.0, 1.0);
            let bar_h = c.dp(134.0 - 50.0 * collapse);
            c.fill_round_rect(0.0, 0.0, w, bar_h, 0.0, pal.bg);

            let bx = c.dp(24.0);
            let by = c.dp(58.0);
            draw_icon(c, IconKind::Back, bx, by, c.dp(23.0), pal.text_primary);
            self.hitboxes.push(HitBox {
                x: c.dp(4.0),
                y: c.dp(36.0),
                w: c.dp(54.0),
                h: c.dp(46.0),
                action: Action::Back,
            });

            let title_size = c.dp(36.0 - 14.5 * collapse);
            let title_x = c.dp(26.0 + 22.0 * collapse);
            let title_y = c.dp(82.0 - 36.0 * collapse);
            c.draw_text(title, title_x, title_y, title_size, pal.text_primary, false);
            return;
        }
        let bar_h = c.dp(88.0);
        c.fill_round_rect(0.0, 0.0, w, bar_h, 0.0, pal.bg);
        if self.scroll_y > 6.0 {
            c.fill_round_rect(0.0, bar_h - 1.0, w, 1.0, 0.0, pal.divider);
        }
        let bx = c.dp(24.0);
        let by = c.dp(62.0);
        draw_icon(c, IconKind::Back, bx, by, c.dp(20.0), pal.text_primary);
        self.hitboxes.push(HitBox {
            x: c.dp(6.0),
            y: c.dp(40.0),
            w: c.dp(52.0),
            h: c.dp(46.0),
            action: Action::Back,
        });
        c.draw_text(title, c.dp(50.0), c.dp(49.0), c.dp(21.0), pal.text_primary, true);
    }

    fn sub_content_y(&self, c: &Canvas) -> f32 {
        c.dp(if self.is_hyperos() { 142.0 } else { 96.0 }) - self.scroll_y * 0.8
    }

    fn render_sub_header(&mut self, c: &mut Canvas, pal: &Palette, title: &str) -> f32 {
        self.render_sub_header_overlay(c, pal, title);
        self.sub_content_y(c)
    }

    fn render_about(
        &mut self,
        c: &mut Canvas,
        pal: &Palette,
        info: &DeviceInfo,
        advice: NoonAdvice,
    ) {
        let mut y = self.render_sub_header(c, pal, "关于设备");
        let is_hyper = self.is_hyperos();
        let pad = c.dp(if is_hyper { 12.0 } else { 16.0 });
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);
        let decrypt_str = if info.data_decrypted { "已解密" } else { "已加密" };

        if is_hyper {
            // HyperOS "我的设备" Hero Banner + 2x2 Spec Squircle Grid
            let hero_h = c.dp(116.0);
            self.fill_surface(c, pad, y, cw, hero_h, r, pal.card);
            let badge_sz = c.dp(48.0);
            c.fill_squircle(pad + c.dp(18.0), y + c.dp(18.0), badge_sz, badge_sz, c.dp(13.0), pal.accent_soft);
            draw_icon(c, IconKind::Phone, pad + c.dp(42.0), y + c.dp(42.0), c.dp(24.0), pal.accent);

            let tx = pad + c.dp(78.0);
            c.draw_text(&info.marketing_name, tx, y + c.dp(18.0), c.dp(19.0), pal.text_primary, true);
            c.draw_text(
                &format!("{}  ·  {}", info.model, info.codename),
                tx,
                y + c.dp(45.0),
                c.dp(12.5),
                pal.text_secondary,
                false,
            );

            let bar_y = y + c.dp(78.0);
            let bar_w = cw - c.dp(36.0);
            let ratio = if info.storage_total_gb > 0.0 {
                (info.storage_used_gb / info.storage_total_gb).clamp(0.03, 1.0)
            } else {
                0.35
            };
            c.fill_round_rect(pad + c.dp(18.0), bar_y, bar_w, c.dp(6.0), c.dp(3.0), pal.card_alt);
            c.fill_round_rect(pad + c.dp(18.0), bar_y, bar_w * ratio, c.dp(6.0), c.dp(3.0), pal.accent);
            c.draw_text(
                &format!("内置存储  {:.1} GB / {:.0} GB", info.storage_used_gb, info.storage_total_gb),
                pad + c.dp(18.0),
                bar_y + c.dp(11.0),
                c.dp(11.2),
                pal.text_secondary,
                false,
            );
            y += hero_h + c.dp(12.0);

            // 2x2 HyperOS Spec Tiles
            let gap = c.dp(10.0);
            let tile_w = (cw - gap) * 0.5;
            let tile_h = c.dp(74.0);
            let tiles = [
                ("系统版本", info.os_name.as_str()),
                ("Android", info.android_version.as_str()),
                ("分区架构", info.slot_info.as_str()),
                ("用户数据", decrypt_str),
            ];
            for (i, (label, val)) in tiles.iter().enumerate() {
                let col = (i % 2) as f32;
                let row = (i / 2) as f32;
                let tx0 = pad + col * (tile_w + gap);
                let ty0 = y + row * (tile_h + gap);
                self.fill_surface(c, tx0, ty0, tile_w, tile_h, r, pal.card);
                c.draw_text(label, tx0 + c.dp(16.0), ty0 + c.dp(14.0), c.dp(12.0), pal.text_secondary, false);
                c.draw_text(val, tx0 + c.dp(16.0), ty0 + c.dp(37.0), c.dp(14.0), pal.text_primary, true);
            }
            y += tile_h * 2.0 + gap + c.dp(12.0);

            let specs = [
                ("处理器平台", info.soc_name.as_str()),
                ("内核版本", info.kernel_version.as_str()),
                ("SELinux 模式", info.selinux_mode.as_str()),
                ("AVB 校验状态", info.avb_status.as_str()),
            ];
            let row_h = c.dp(58.0);
            self.fill_surface(c, pad, y, cw, row_h * specs.len() as f32, r, pal.card);
            for (i, (k, v)) in specs.iter().enumerate() {
                let ry = y + i as f32 * row_h;
                if i > 0 {
                    c.fill_round_rect(pad + c.dp(16.0), ry, cw - c.dp(32.0), 1.0, 0.0, pal.divider);
                }
                c.draw_text(k, pad + c.dp(16.0), ry + c.dp(11.0), c.dp(14.5), pal.text_primary, false);
                c.draw_text(v, pad + c.dp(16.0), ry + c.dp(32.0), c.dp(12.0), pal.text_secondary, false);
            }
            y += row_h * specs.len() as f32 + c.dp(12.0);
        } else {
            // Hero Device Summary Card (mirrors One UI "关于手机")
            let hero_h = c.dp(118.0);
            c.fill_round_rect(pad, y, cw, hero_h, r, pal.card);
            let cx = pad + c.dp(40.0);
            let cy = y + c.dp(46.0);
            c.fill_circle(cx, cy, c.dp(24.0), pal.accent_soft);
            draw_icon(c, IconKind::Phone, cx, cy, c.dp(26.0), pal.accent);

            let tx = pad + c.dp(76.0);
            c.draw_text(&info.marketing_name, tx, y + c.dp(18.0), c.dp(18.5), pal.text_primary, true);
            c.draw_text(
                &format!("{}  ·  {}", info.model, info.codename),
                tx,
                y + c.dp(44.0),
                c.dp(13.0),
                pal.text_secondary,
                false,
            );
            // Storage bar + label
            let bar_y = y + c.dp(76.0);
            let bar_w = cw - c.dp(36.0);
            let ratio = if info.storage_total_gb > 0.0 {
                (info.storage_used_gb / info.storage_total_gb).clamp(0.03, 1.0)
            } else {
                0.35
            };
            c.fill_round_rect(pad + c.dp(18.0), bar_y, bar_w, c.dp(6.0), c.dp(3.0), pal.card_alt);
            c.fill_round_rect(pad + c.dp(18.0), bar_y, bar_w * ratio, c.dp(6.0), c.dp(3.0), pal.accent);
            c.draw_text(
                &format!("内置存储  {:.1} GB / {:.0} GB", info.storage_used_gb, info.storage_total_gb),
                pad + c.dp(18.0),
                bar_y + c.dp(12.0),
                c.dp(11.5),
                pal.text_secondary,
                false,
            );
            y += hero_h + c.dp(14.0);

            // Spec Group Card
            let specs = [
                ("系统版本", info.os_name.as_str()),
                ("Android 版本", info.android_version.as_str()),
                ("处理器平台", info.soc_name.as_str()),
                ("内核版本", info.kernel_version.as_str()),
                ("分区架构", info.slot_info.as_str()),
                ("用户数据状态", decrypt_str),
                ("SELinux 模式", info.selinux_mode.as_str()),
                ("AVB 校验状态", info.avb_status.as_str()),
            ];
            let row_h = c.dp(58.0);
            c.fill_round_rect(pad, y, cw, row_h * specs.len() as f32, r, pal.card);
            for (i, (k, v)) in specs.iter().enumerate() {
                let ry = y + i as f32 * row_h;
                if i > 0 {
                    c.fill_round_rect(pad + c.dp(18.0), ry, cw - c.dp(36.0), 1.0, 0.0, pal.divider);
                }
                c.draw_text(k, pad + c.dp(18.0), ry + c.dp(11.0), c.dp(14.5), pal.text_primary, false);
                c.draw_text(v, pad + c.dp(18.0), ry + c.dp(32.0), c.dp(12.2), pal.text_secondary, false);
            }
            y += row_h * specs.len() as f32 + c.dp(14.0);
        }

        // Meridian Software Info Card (tap 5 times for hidden Easter egg!)
        let ver_h = c.dp(64.0);
        self.fill_surface(c, pad, y, cw, ver_h, r, pal.card);
        c.draw_text("Meridian Recovery", pad + c.dp(18.0), y + c.dp(13.0), c.dp(15.0), pal.text_primary, false);
        c.draw_text("v0.6.5 · AGPL-3.0 · Rust Native", pad + c.dp(18.0), y + c.dp(36.0), c.dp(12.0), pal.text_secondary, false);
        self.hitboxes.push(HitBox {
            x: pad,
            y,
            w: cw,
            h: ver_h,
            action: Action::TapVersionEgg,
        });
        y += ver_h + c.dp(18.0);

        // Subtle Noon-only whispered Easter egg in About footer
        if advice == NoonAdvice::PrimeNoon {
            c.draw_text_centered(
                "午时已到，宜刷机",
                c.pixmap.width() as f32 * 0.5,
                y,
                c.dp(11.5),
                pal.text_muted,
                false,
            );
        }
        self.finish_scroll_bounds(c, y + c.dp(16.0));
        self.render_sub_header_overlay(c, pal, "关于设备");
    }

    fn render_tools(&mut self, c: &mut Canvas, pal: &Palette, info: &DeviceInfo, backend: &dyn PlatformBackend) {
        let mut y = self.sub_content_y(c);
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let mtp_sub = if self.c_mtp(backend) { "已开启" } else { "已关闭" };
        let web_st = self.c_web(backend);
        let web_title = if web_st.running { &web_st.url } else { "无线文件传输 (HTTP)" };
        let web_sub = if self.pending_web_toggle {
            "正在切换服务…".to_string()
        } else if web_st.running {
            format!("用户 meridian · 密码 {}", web_st.password)
        } else {
            "已关闭 · 明文传输，仅限可信 Wi-Fi".into()
        };

        y = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (IconKind::Shield, Color::from_rgba8(99, 102, 241, 255), "模块管理", "", Action::Navigate(Page::Modules)),
                (IconKind::Wipe, Color::from_rgba8(239, 68, 68, 255), "清除锁屏密码", "", Action::ClearLockCredentials),
                (IconKind::Mount, Color::from_rgba8(14, 165, 233, 255), "MTP 文件传输", mtp_sub, Action::ToggleMtp),
                (IconKind::Info, Color::from_rgba8(16, 185, 129, 255), web_title, &web_sub, Action::ToggleWebServer),
                (IconKind::Info, Color::from_rgba8(34, 197, 94, 255), "Wi-Fi", "", Action::Navigate(Page::Wifi)),
                (IconKind::Tools, Color::from_rgba8(75, 85, 99, 255), "终端", "", Action::Navigate(Page::Terminal)),
                (IconKind::Files, Color::from_rgba8(59, 130, 246, 255), "文件管理器", "", Action::Navigate(Page::Files)),
            ],
        );

        let end_y = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (IconKind::Shield, Color::from_rgba8(16, 185, 129, 255), "AVB / VBMeta", &info.avb_status, Action::Navigate(Page::Avb)),
                (IconKind::Shield, Color::from_rgba8(139, 92, 246, 255), "SELinux 模式", &info.selinux_mode, Action::ToggleSelinux),
                (IconKind::Mount, Color::from_rgba8(245, 158, 11, 255), "文件系统检测", "", Action::Navigate(Page::Fsck)),
                (IconKind::Install, Color::from_rgba8(236, 72, 153, 255), "导出诊断日志", "", Action::ExportLogs),
                (IconKind::Shield, Color::from_rgba8(14, 165, 233, 255), "导出 Recovery 镜像", "", Action::ExportCurrentRecovery),
            ],
        );
        self.finish_scroll_bounds(c, end_y);
        self.render_sub_header_overlay(c, pal, "高级工具");
    }

    fn render_avb(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend) {
        let mut y = self.sub_content_y(c);
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        // 1. Live VBMeta Flags Hero Status Card
        let (cur_flags, avb_items) = self.c_avb(backend);
        let hero_h = c.dp(92.0);
        self.fill_surface(c, pad, y, cw, hero_h, r, pal.card);
        c.draw_text("VBMeta 当前头部标志位 (AVB0)", pad + c.dp(18.0), y + c.dp(16.0), c.dp(13.0), pal.text_secondary, true);
        let (flag_txt, flag_col) = match cur_flags {
            Some(f) => (
                meridian_core::avb::describe_vbmeta_flags(f),
                if f == meridian_core::avb::AVB_FLAG_DISABLE_ALL {
                    Color::from_rgba8(16, 185, 129, 255)
                } else if f == 0 {
                    pal.accent
                } else {
                    Color::from_rgba8(245, 158, 11, 255)
                },
            ),
            None => ("未检测到 vbmeta 块设备或头部".into(), pal.text_muted),
        };
        c.draw_text(&flag_txt, pad + c.dp(18.0), y + c.dp(46.0), c.dp(16.0), flag_col, true);
        y += hero_h + c.dp(14.0);

        // 2. One-Tap VBMeta Flags Patch Actions
        c.draw_text("VBMeta 一键修补", pad + c.dp(12.0), y, c.dp(12.5), pal.text_muted, true);
        y += c.dp(22.0);
        y = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (
                    IconKind::Shield,
                    Color::from_rgba8(16, 185, 129, 255),
                    "一键修补 VBMeta (0x03)",
                    "禁用 dm-verity + 校验",
                    Action::PatchVbmetaFlags(meridian_core::avb::AVB_FLAG_DISABLE_ALL),
                ),
                (
                    IconKind::Shield,
                    Color::from_rgba8(245, 158, 11, 255),
                    "仅禁用 dm-verity (0x01)",
                    "仅跳过 hashtree",
                    Action::PatchVbmetaFlags(meridian_core::avb::AVB_FLAG_HASHTREE_DISABLED),
                ),
                (
                    IconKind::Shield,
                    Color::from_rgba8(59, 130, 246, 255),
                    "恢复默认校验 (0x00)",
                    "还原默认标志位",
                    Action::PatchVbmetaFlags(0),
                ),
            ],
        );

        // 3. Detailed AVB / VBMeta Properties Card
        c.draw_text("底层 AVB 属性", pad + c.dp(12.0), y, c.dp(12.5), pal.text_muted, true);
        y += c.dp(22.0);
        let items = avb_items;
        let row_h = c.dp(60.0);
        self.fill_surface(c, pad, y, cw, row_h * items.len() as f32, r, pal.card);
        for (i, (k, v)) in items.iter().enumerate() {
            let ry = y + i as f32 * row_h;
            if i > 0 && !self.is_hyperos() {
                c.fill_round_rect(pad + c.dp(18.0), ry, cw - c.dp(36.0), 1.0, 0.0, pal.divider);
            }
            c.draw_text(k, pad + c.dp(18.0), ry + c.dp(11.0), c.dp(14.5), pal.text_primary, false);
            c.draw_text(v, pad + c.dp(18.0), ry + c.dp(33.0), c.dp(12.0), pal.text_secondary, false);
        }
        self.finish_scroll_bounds(c, y + row_h * items.len() as f32 + c.dp(24.0));
        self.render_sub_header_overlay(c, pal, "AVB / VBMeta");
    }

    fn render_terminal(&mut self, c: &mut Canvas, pal: &Palette) {
        let w = c.pixmap.width() as f32;
        let pad = c.dp(12.0);
        let cw = w - pad * 2.0;

        // Reserve space for docked unified keyboard + Shell quick control bar
        let kb_h = keyboard_height_px(c);
        let bar_h = c.dp(34.0);
        let gap_y = c.dp(8.0);
        let bar_y = c.pixmap.height() as f32 - kb_h - bar_h - gap_y;

        // Console output card (dark terminal surface with wrapped scrollable history)
        let term_y = c.dp(90.0);
        let term_h = (bar_y - term_y - c.dp(10.0)).max(c.dp(140.0));
        let term_r = c.dp(if self.is_hyperos() { 20.0 } else { 18.0 });
        self.fill_surface(c, pad, term_y, cw, term_h, term_r, Color::from_rgba8(15, 17, 22, 255));

        let text_size = c.dp(11.6);
        let line_h = c.dp(17.0);
        let text_pad_x = c.dp(12.0);
        let text_max_w = cw - text_pad_x * 2.0 - c.dp(6.0);
        let prompt_area_h = c.dp(34.0);
        let view_top = term_y + c.dp(10.0);
        let view_h = (term_h - prompt_area_h - c.dp(14.0)).max(line_h);

        // Wrap all terminal lines dynamically to console width (no 46-char truncation!)
        let mut wrapped: Vec<String> = Vec::with_capacity(self.term_lines.len() * 2);
        for raw in &self.term_lines {
            for seg in c.wrap_text(raw, text_max_w, text_size, false) {
                wrapped.push(seg);
            }
        }
        let total_content_h = wrapped.len() as f32 * line_h;
        self.term_max_scroll = (total_content_h - view_h).max(0.0);
        self.term_scroll_offset = self.term_scroll_offset.clamp(0.0, self.term_max_scroll);

        // Bottom-anchored viewport offset (offset 0.0 = pinned to newest output)
        let top_px = (total_content_h - view_h - self.term_scroll_offset).max(0.0);
        let first_idx = (top_px / line_h).floor() as usize;
        let max_vis = (view_h / line_h).ceil() as usize + 1;
        let end_idx = (first_idx + max_vis).min(wrapped.len());

        for idx in first_idx..end_idx {
            let ly = view_top + (idx as f32 * line_h - top_px);
            if ly < view_top - c.dp(2.0) || ly + line_h > view_top + view_h + c.dp(4.0) {
                continue;
            }
            let line = &wrapped[idx];
            let col = if line.starts_with('!') || line.starts_with("ERR:") || line.starts_with("cd:") {
                Color::from_rgba8(248, 113, 113, 255)
            } else if line.contains(" $ ") {
                Color::from_rgba8(125, 211, 252, 255)
            } else {
                Color::from_rgba8(224, 232, 242, 255)
            };
            c.draw_text(line, pad + text_pad_x, ly, text_size, col, false);
        }

        // Subtle scrollbar indicator inside console right edge when scrollable
        if self.term_max_scroll > 1.0 {
            let track_h = view_h;
            let thumb_h = ((view_h / total_content_h) * track_h).clamp(c.dp(22.0), track_h);
            let scroll_frac = 1.0 - (self.term_scroll_offset / self.term_max_scroll);
            let thumb_y = view_top + scroll_frac * (track_h - thumb_h);
            c.fill_round_rect(
                pad + cw - c.dp(6.0),
                thumb_y,
                c.dp(3.0),
                thumb_h,
                c.dp(1.5),
                Color::from_rgba8(148, 163, 184, 150),
            );
        }

        // Prompt divider + live CWD prompt input line at console bottom
        let prompt_div_y = term_y + term_h - prompt_area_h;
        c.fill_round_rect(pad + c.dp(10.0), prompt_div_y, cw - c.dp(20.0), 1.0, 0.0, Color::from_rgba8(42, 48, 60, 255));
        let prompt_str = if self.term_running {
            format!("[运行中 · ^C 中断] {}|", self.term_input)
        } else {
            format!("{}{}|", self.term_prompt_prefix(), self.term_input)
        };
        let prompt_lines = c.wrap_text(&prompt_str, text_max_w, c.dp(12.2), true);
        let visible_prompt = prompt_lines.last().map(|s| s.as_str()).unwrap_or(&prompt_str);
        c.draw_text(
            visible_prompt,
            pad + text_pad_x,
            prompt_div_y + c.dp(8.5),
            c.dp(12.2),
            pal.accent,
            true,
        );

        // Top Shell quick control bar: Tab, ↑, ↓, _, /, -, *, |
        let controls: [(&str, Action); 9] = [
            ("^C", Action::TermInterrupt),
            ("Tab", Action::TermTabComplete),
            ("↑", Action::TermHistoryPrev),
            ("↓", Action::TermHistoryNext),
            ("_", Action::KbChar("_")),
            ("/", Action::KbChar("/")),
            ("-", Action::KbChar("-")),
            ("*", Action::KbChar("*")),
            ("|", Action::KbChar("|")),
        ];
        let cgap = c.dp(4.0);
        let ctrl_w = (cw - cgap * (controls.len() as f32 - 1.0)) / controls.len() as f32;
        for (i, (lbl, act)) in controls.into_iter().enumerate() {
            let cx = pad + i as f32 * (ctrl_w + cgap);
            let is_nav = i < 4;
            let bg = if i == 0 && self.term_running {
                pal.danger
            } else if is_nav {
                pal.card_alt
            } else {
                pal.card
            };
            self.fill_surface(c, cx, bar_y, ctrl_w, bar_h, c.dp(10.0), bg);
            c.draw_text_centered(
                lbl,
                cx + ctrl_w * 0.5,
                bar_y + c.dp(9.0),
                c.dp(if is_nav { 12.0 } else { 14.0 }),
                pal.text_primary,
                true,
            );
            self.hitboxes.push(HitBox {
                x: cx,
                y: bar_y,
                w: ctrl_w,
                h: bar_h,
                action: act,
            });
        }

        // Unified multi-page soft keyboard docked flush at bottom
        render_soft_keyboard(
            c,
            pal,
            self.skin,
            &self.kb,
            "执行",
            &mut self.hitboxes,
            Action::TermExec,
        );

        self.render_sub_header_overlay(c, pal, "终端");
    }

    fn render_file_action_sheet(&mut self, c: &mut Canvas, pal: &Palette, path: &PathBuf) {
        let w = c.pixmap.width() as f32;
        let h = c.pixmap.height() as f32;
        c.fill_round_rect(0.0, 0.0, w, h, 0.0, Color::from_rgba8(0, 0, 0, 145));
        self.hitboxes.clear();
        self.hitboxes.push(HitBox { x: 0.0, y: 0.0, w, h, action: Action::CloseFileSheet });

        let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
        let mut btns: Vec<(&str, Color, Action)> = Vec::new();
        if !self.selected_directory {
            if ext == "zip" {
                btns.push(("立即刷入", pal.accent, Action::FlashFile(path.clone())));
                btns.push(("加入队列", Color::from_rgba8(14, 165, 233, 255), Action::QueueAdd(path.clone())));
                btns.push(("一键解压", Color::from_rgba8(99, 102, 241, 255), Action::ExtractZip(path.clone())));
            } else if ext == "img" {
                btns.push(("选择分区刷入", pal.accent, Action::OpenImgPicker(path.clone())));
            }
            btns.push(("查看内容", Color::from_rgba8(16, 185, 129, 255), Action::ViewTextFile(path.clone())));
            btns.push(("查看校验和", Color::from_rgba8(245, 158, 11, 255), Action::ComputeFileHash(path.clone())));
        }
        btns.push(("查看属性", pal.card_alt, Action::Properties(path.clone())));
        btns.push(("重命名", pal.card_alt, Action::OpenRenameModal(path.clone())));
        btns.push(("复制", pal.card_alt, Action::CopyFile(path.clone())));
        btns.push(("移动", pal.card_alt, Action::MoveFile(path.clone())));
        if !self.selected_directory {
            btns.push(("权限 0644", pal.card_alt, Action::ChmodFile(path.clone(), 0o644)));
            btns.push(("权限 0755", pal.card_alt, Action::ChmodFile(path.clone(), 0o755)));
        }
        btns.push((if self.selected_directory { "删除文件夹" } else { "删除文件" }, pal.danger, Action::DeleteFile(path.clone())));

        let cols = 2usize;
        let rows = (btns.len() + 1) / cols;
        let pad = c.dp(16.0);
        let cw = w - pad * 2.0;
        let btn_h = c.dp(42.0);
        let gap = c.dp(9.0);
        let sheet_h = c.dp(92.0) + rows as f32 * (btn_h + gap);
        let sy = h - sheet_h - c.dp(20.0);
        let r = c.dp(pal.card_radius_dp);

        self.fill_surface(c, pad, sy, cw, sheet_h, r, pal.card);
        self.hitboxes.push(HitBox { x: pad, y: sy, w: cw, h: sheet_h, action: Action::Noop });
        let short_name = Self::truncate_with_ellipsis(c, &name, cw - c.dp(40.0), c.dp(16.0), true);
        let short_path = Self::truncate_with_ellipsis(c, &path.display().to_string(), cw - c.dp(40.0), c.dp(11.0), false);
        c.draw_text(&short_name, pad + c.dp(20.0), sy + c.dp(18.0), c.dp(16.0), pal.text_primary, true);
        c.draw_text(&short_path, pad + c.dp(20.0), sy + c.dp(42.0), c.dp(11.0), pal.text_secondary, false);

        let bw = (cw - c.dp(40.0) - gap) * 0.5;
        for (i, (label, bg, act)) in btns.into_iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let bx = pad + c.dp(20.0) + col as f32 * (bw + gap);
            let by = sy + c.dp(68.0) + row as f32 * (btn_h + gap);
            let fg = if bg == pal.card_alt { pal.text_primary } else { Color::WHITE };
            self.fill_surface(c, bx, by, bw, btn_h, if self.is_hyperos() { c.dp(14.0) } else { btn_h * 0.5 }, bg);
            c.draw_text_centered(label, bx + bw * 0.5, by + c.dp(12.5), c.dp(13.2), fg, true);
            self.hitboxes.push(HitBox { x: bx, y: by, w: bw, h: btn_h, action: act });
        }
    }

    fn render_text_viewer(&mut self, c: &mut Canvas, pal: &Palette) {
        let mut y = self.sub_content_y(c);
        let pad = c.dp(14.0);
        let screen_h = c.pixmap.height() as f32;
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        if self.hex_view {
            c.draw_text("十六进制 · 每行 8 字节 · 最多预览 16,000 字节", pad + c.dp(8.0), y, c.dp(12.0), pal.text_secondary, false);
            y += c.dp(26.0);
        } else {
            // Log keyword filter pills (全部 / ERROR / WARN / meridian)
            let filters = [("全部", ""), ("ERROR", "error"), ("WARN", "warn"), ("meridian", "meridian")];
            let pw = (cw - c.dp(18.0)) / 4.0;
            let ph = c.dp(30.0);
            for (i, (lbl, flt)) in filters.iter().enumerate() {
                let px = pad + i as f32 * (pw + c.dp(6.0));
                let active = self.log_filter == *flt;
                self.fill_surface(c, px, y, pw, ph, ph * 0.5, if active { pal.accent } else { pal.card });
                c.draw_text_centered(lbl, px + pw * 0.5, y + c.dp(7.0), c.dp(11.5), if active { Color::WHITE } else { pal.text_primary }, active);
                self.hitboxes.push(HitBox { x: px, y, w: pw, h: ph, action: Action::SetLogFilter(flt) });
            }
            y += ph + c.dp(10.0);

        }
        let text_size = c.dp(11.6);
        let max_text_w = cw - c.dp(28.0);
        let width = c.pixmap.width();
        let wrapped_lines = if self.hex_view {
            &self.text_viewer_lines
        } else {
            if !matches!(&self.viewer_wrap, Some((filter, w, _)) if *filter == self.log_filter && *w == width) {
                let mut lines = Vec::new();
                let needle = self.log_filter.to_lowercase();
                for raw in &self.text_viewer_lines {
                    if needle.is_empty() || raw.to_lowercase().contains(&needle) {
                        lines.extend(c.wrap_text(raw, max_text_w, text_size, false));
                    }
                }
                self.viewer_wrap = Some((self.log_filter, width, lines));
            }
            &self.viewer_wrap.as_ref().unwrap().2
        };

        let line_h = c.dp(18.5);
        let total_lines = wrapped_lines.len().max(1);
        let card_h = c.dp(28.0) + total_lines as f32 * line_h;
        // Clamp card backdrop draw height to visible screen slice so huge files stay fast
        let draw_top = y.max(-c.dp(40.0));
        let draw_bot = (y + card_h).min(screen_h + c.dp(40.0));
        if draw_bot > draw_top {
            self.fill_surface(c, pad, draw_top, cw, draw_bot - draw_top, r, pal.card);
        }
        if wrapped_lines.is_empty() {
            c.draw_text("(无匹配内容)", pad + c.dp(16.0), y + c.dp(16.0), c.dp(13.0), pal.text_secondary, false);
        } else {
            let text_y0 = y + c.dp(14.0);
            let first = (((-text_y0).max(0.0)) / line_h).floor() as usize;
            let last = ((((screen_h - text_y0).max(0.0)) / line_h).ceil() as usize + 1).min(wrapped_lines.len());
            for i in first..last {
                let ly = text_y0 + i as f32 * line_h;
                c.draw_text(&wrapped_lines[i], pad + c.dp(14.0), ly, text_size, pal.text_primary, false);
            }
        }
        self.finish_scroll_bounds(c, y + card_h);
        let title = if self.text_viewer_title.is_empty() {
            "文本查看器".to_string()
        } else {
            self.text_viewer_title.clone()
        };
        let title = Self::truncate_with_ellipsis(c, &title, cw - c.dp(48.0),
            c.dp(if self.is_hyperos() { 36.0 } else { 21.0 }), !self.is_hyperos());
        self.render_sub_header_overlay(c, pal, &title);
    }

    fn render_files(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend) {
        let mut y = self.render_sub_header(c, pal, "文件管理器");
        let pad = c.dp(16.0);
        let screen_h = c.pixmap.height() as f32;
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        // Quick root path pills (/sdcard, /usb_otg, /data, /)
        let roots = [("内置存储", "/sdcard"), ("USB-OTG", "/usb_otg"), ("/data", "/data"), ("根目录", "/")];
        let pill_w = (cw - c.dp(18.0)) / 4.0;
        let pill_h = c.dp(32.0);
        for (i, (label, path)) in roots.iter().enumerate() {
            let px = pad + i as f32 * (pill_w + c.dp(6.0));
            let active = self.current_dir.to_string_lossy() == *path;
            self.fill_surface(c, px, y, pill_w, pill_h, pill_h * 0.5, if active { pal.accent } else { pal.card });
            c.draw_text_centered(label, px + pill_w * 0.5, y + c.dp(8.0), c.dp(11.5), if active { Color::WHITE } else { pal.text_primary }, active);
            self.hitboxes.push(HitBox {
                x: px,
                y,
                w: pill_w,
                h: pill_h,
                action: Action::OpenDir(PathBuf::from(path)),
            });
        }
        y += pill_h + c.dp(8.0);

        // Sort bar (名称 / 大小 / 修改时间) + Multi-Select & New Folder buttons
        let sort_items = [
            ("名称", FileSortMode::Name),
            ("大小", FileSortMode::Size),
            ("时间", FileSortMode::Time),
        ];
        let sw = c.dp(56.0);
        let sh = c.dp(26.0);
        for (i, (lbl, mode)) in sort_items.iter().enumerate() {
            let sx = pad + i as f32 * (sw + c.dp(5.0));
            let active = self.file_sort == *mode;
            let txt = if active {
                format!("{}{}", lbl, if self.file_sort_desc { "↓" } else { "↑" })
            } else {
                (*lbl).to_string()
            };
            self.fill_surface(c, sx, y, sw, sh, sh * 0.5, if active { pal.accent } else { pal.card });
            c.draw_text_centered(
                &txt,
                sx + sw * 0.5,
                y + c.dp(6.0),
                c.dp(11.0),
                if active { Color::WHITE } else { pal.text_secondary },
                active,
            );
            self.hitboxes.push(HitBox { x: sx, y: y - c.dp(2.0), w: sw, h: sh + c.dp(4.0), action: Action::SetFileSort(*mode) });
        }
        let nf_w = c.dp(64.0);
        let ms_w = c.dp(48.0);
        let nf_x = pad + cw - nf_w;
        let ms_x = nf_x - ms_w - c.dp(6.0);
        self.fill_surface(c, ms_x, y, ms_w, sh, sh * 0.5, if self.file_multi_select { pal.accent } else { pal.card });
        c.draw_text_centered(
            if self.file_multi_select { "完成" } else { "多选" },
            ms_x + ms_w * 0.5,
            y + c.dp(6.0),
            c.dp(11.0),
            if self.file_multi_select { Color::WHITE } else { pal.text_primary },
            true,
        );
        self.hitboxes.push(HitBox { x: ms_x, y: y - c.dp(2.0), w: ms_w, h: sh + c.dp(4.0), action: Action::ToggleFileMultiSelect });
        self.fill_surface(c, nf_x, y, nf_w, sh, sh * 0.5, pal.card);
        c.draw_text_centered("+ 新建", nf_x + nf_w * 0.5, y + c.dp(6.0), c.dp(11.0), pal.accent, true);
        self.hitboxes.push(HitBox { x: nf_x, y: y - c.dp(2.0), w: nf_w, h: sh + c.dp(4.0), action: Action::OpenNewFolderModal });
        y += sh + c.dp(8.0);

        // Clipboard bar if one or more files are copied/cut
        if !self.file_clipboard.is_empty() {
            let bar_h = c.dp(44.0);
            self.fill_surface(c, pad, y, cw, bar_h, c.dp(18.0), pal.card);
            let mode_s = if self.file_clipboard_move { "移动" } else { "复制" };
            let summary = if self.file_clipboard.len() == 1 {
                let cname = self.file_clipboard[0].file_name().unwrap_or_default().to_string_lossy();
                let short_c: String = cname.chars().take(14).collect();
                format!("剪贴板({mode_s}): {short_c}")
            } else {
                format!("剪贴板({mode_s} {} 项)", self.file_clipboard.len())
            };
            c.draw_text(&summary, pad + c.dp(14.0), y + c.dp(14.0), c.dp(12.2), pal.text_primary, true);
            let paste_w = c.dp(74.0);
            let cancel_w = c.dp(46.0);
            let px = pad + cw - paste_w - cancel_w - c.dp(14.0);
            self.fill_surface(c, px, y + c.dp(7.0), paste_w, c.dp(30.0), c.dp(15.0), pal.accent);
            c.draw_text_centered("粘贴至此", px + paste_w * 0.5, y + c.dp(14.0), c.dp(11.5), Color::WHITE, true);
            self.hitboxes.push(HitBox { x: px, y, w: paste_w, h: bar_h, action: Action::PasteFile });
            let cx = px + paste_w + c.dp(6.0);
            self.fill_surface(c, cx, y + c.dp(7.0), cancel_w, c.dp(30.0), c.dp(15.0), pal.card_alt);
            c.draw_text_centered("取消", cx + cancel_w * 0.5, y + c.dp(14.0), c.dp(11.5), pal.text_secondary, false);
            self.hitboxes.push(HitBox { x: cx, y, w: cancel_w, h: bar_h, action: Action::ClearClipboard });
            y += bar_h + c.dp(8.0);
        }

        // Multi-select batch action bar: Copy / Move / Delete
        if self.file_multi_select {
            let bh = c.dp(44.0);
            self.fill_surface(c, pad, y, cw, bh, c.dp(18.0), pal.card);
            c.draw_text(&format!("已选 {} 项", self.file_checked.len()), pad + c.dp(14.0), y + c.dp(14.0), c.dp(12.2), pal.text_primary, true);
            let bw = c.dp(58.0);
            let gap = c.dp(6.0);
            let del_x = pad + cw - bw - c.dp(8.0);
            let mv_x = del_x - bw - gap;
            let cp_x = mv_x - bw - gap;
            self.fill_surface(c, cp_x, y + c.dp(7.0), bw, c.dp(30.0), c.dp(15.0), pal.accent);
            c.draw_text_centered("复制", cp_x + bw * 0.5, y + c.dp(14.0), c.dp(11.5), Color::WHITE, true);
            self.hitboxes.push(HitBox { x: cp_x, y, w: bw, h: bh, action: Action::CopyCheckedFiles });

            self.fill_surface(c, mv_x, y + c.dp(7.0), bw, c.dp(30.0), c.dp(15.0), Color::from_rgba8(14, 165, 233, 255));
            c.draw_text_centered("移动", mv_x + bw * 0.5, y + c.dp(14.0), c.dp(11.5), Color::WHITE, true);
            self.hitboxes.push(HitBox { x: mv_x, y, w: bw, h: bh, action: Action::MoveCheckedFiles });

            self.fill_surface(c, del_x, y + c.dp(7.0), bw, c.dp(30.0), c.dp(15.0), pal.danger);
            c.draw_text_centered("删除", del_x + bw * 0.5, y + c.dp(14.0), c.dp(11.5), Color::WHITE, true);
            self.hitboxes.push(HitBox { x: del_x, y, w: bw, h: bh, action: Action::DeleteCheckedFiles });
            y += bh + c.dp(8.0);
        }

        // Current path + entry count
        let entries = self.c_sorted_dir(backend);
        let caption = Self::truncate_with_ellipsis(c, &format!("{}（共 {} 项）", self.current_dir.display(), entries.len()),
            cw - c.dp(12.0), c.dp(11.8), false);
        c.draw_text(
            &caption,
            pad + c.dp(6.0),
            y,
            c.dp(11.8),
            pal.text_secondary,
            false,
        );
        y += c.dp(22.0);

        let has_parent = self.current_dir != PathBuf::from("/");
        let total_rows = entries.len() + usize::from(has_parent);
        if total_rows == 0 {
            self.fill_surface(c, pad, y, cw, c.dp(72.0), r, pal.card);
            c.draw_text("目录为空或未挂载（USB-OTG 请先在「分区挂载」开启）", pad + c.dp(18.0), y + c.dp(26.0), c.dp(12.8), pal.text_secondary, false);
            self.render_sub_header_overlay(c, pal, "文件管理器");
            return;
        }

        let row_h = c.dp(62.0);
        let list_h = row_h * total_rows as f32;
        self.finish_scroll_bounds(c, y + list_h);

        // Viewport-culled card surface + row rendering (handles 1000+ entries smoothly!)
        let vis_top = y.max(-c.dp(40.0));
        let vis_bot = (y + list_h).min(screen_h + c.dp(40.0));
        if vis_bot > vis_top {
            self.fill_surface(c, pad, vis_top, cw, vis_bot - vis_top, r, pal.card);
        }

        let first_row = (((-y - row_h).max(0.0)) / row_h).floor() as usize;
        let last_row = ((((screen_h - y).max(0.0)) / row_h).ceil() as usize + 1).min(total_rows);

        for row_idx in first_row..last_row {
            let ry = y + row_idx as f32 * row_h;
            if ry + row_h < c.dp(70.0) || ry > screen_h {
                continue;
            }
            if has_parent && row_idx == 0 {
                c.fill_circle(pad + c.dp(30.0), ry + row_h * 0.5, c.dp(15.0), pal.card_alt);
                draw_icon(c, IconKind::Back, pad + c.dp(30.0), ry + row_h * 0.5, c.dp(14.0), pal.text_primary);
                c.draw_text("..（返回上一级）", pad + c.dp(56.0), ry + c.dp(21.0), c.dp(14.0), pal.text_primary, false);
                self.hitboxes.push(HitBox { x: pad, y: ry, w: cw, h: row_h, action: Action::DirUp });
                continue;
            }
            let entry_idx = if has_parent { row_idx - 1 } else { row_idx };
            let f = &entries[entry_idx];
            if row_idx > 0 && !self.is_hyperos() {
                c.fill_round_rect(pad + c.dp(56.0), ry, cw - c.dp(74.0), 1.0, 0.0, pal.divider);
            }
            let ic_col = if f.is_dir {
                Color::from_rgba8(245, 158, 11, 255)
            } else {
                pal.accent
            };
            let checked = self.file_checked.iter().any(|x| x == &f.path);
            if self.file_multi_select {
                let cx = pad + c.dp(30.0);
                let cy = ry + row_h * 0.5;
                c.fill_circle(cx, cy, c.dp(11.0), if checked { pal.accent } else { pal.card_alt });
                if checked {
                    c.fill_circle(cx, cy, c.dp(4.5), Color::WHITE);
                }
            } else {
                c.fill_circle(pad + c.dp(30.0), ry + row_h * 0.5, c.dp(15.0), ic_col);
                draw_icon(c, if f.is_dir { IconKind::Files } else { IconKind::Install }, pad + c.dp(30.0), ry + row_h * 0.5, c.dp(15.0), Color::WHITE);
            }
            let dname = Self::truncate_with_ellipsis(c, &f.name, cw - c.dp(110.0), c.dp(14.0), false);
            c.draw_text(&dname, pad + c.dp(56.0), ry + c.dp(12.0), c.dp(14.0), pal.text_primary, false);
            let meta = if self.file_multi_select {
                if checked { "已勾选".into() } else { "点击勾选".into() }
            } else if f.is_dir {
                "文件夹 · 点击进入".into()
            } else if f.size_bytes >= 1_048_576 {
                format!("{:.1} MB · 点击更多操作", f.size_bytes as f64 / 1_048_576.0)
            } else {
                format!("{} KB · 点击更多操作", (f.size_bytes + 1023) / 1024)
            };
            c.draw_text(&meta, pad + c.dp(56.0), ry + c.dp(34.0), c.dp(11.5), pal.text_secondary, false);

            let action = if self.file_multi_select {
                Action::ToggleFileChecked(f.path.clone())
            } else if f.is_dir {
                Action::OpenDir(f.path.clone())
            } else {
                Action::SelectFile(f.path.clone())
            };
            self.hitboxes.push(HitBox { x: pad, y: ry, w: cw - c.dp(54.0), h: row_h, action });

            if self.file_multi_select { continue; }
            let dx = pad + cw - c.dp(44.0);
            let dy = ry + (row_h - c.dp(28.0)) * 0.5;
            self.fill_surface(c, dx, dy, c.dp(30.0), c.dp(28.0), c.dp(14.0), pal.card_alt);
            if f.is_dir {
                for x in [9.0, 15.0, 21.0] {
                    c.fill_circle(dx + c.dp(x), dy + c.dp(14.0), c.dp(1.6), pal.text_primary);
                }
            } else {
                draw_icon(c, IconKind::Wipe, dx + c.dp(15.0), dy + c.dp(14.0), c.dp(13.0), pal.danger);
            }
            self.hitboxes.push(HitBox {
                x: dx - c.dp(4.0),
                y: ry,
                w: c.dp(44.0),
                h: row_h,
                action: if f.is_dir { Action::DirectoryActions(f.path.clone()) } else { Action::DeleteFile(f.path.clone()) },
            });
        }
        self.render_sub_header_overlay(c, pal, "文件管理器");
    }

    fn render_install(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend) {
        let mut y = self.sub_content_y(c);
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        // ADB Sideload action card at top of Install page
        let sl_h = c.dp(62.0);
        c.fill_round_rect(pad, y, cw, sl_h, r, pal.card);
        c.fill_circle(pad + c.dp(30.0), y + sl_h * 0.5, c.dp(16.0), Color::from_rgba8(14, 165, 233, 255));
        draw_icon(c, IconKind::Install, pad + c.dp(30.0), y + sl_h * 0.5, c.dp(16.0), Color::WHITE);
        c.draw_text("ADB Sideload 线刷", pad + c.dp(58.0), y + c.dp(12.0), c.dp(14.8), pal.text_primary, true);
        c.draw_text("启动 minadbd 接收电脑 adb sideload <包.zip>", pad + c.dp(58.0), y + c.dp(35.0), c.dp(11.8), pal.text_secondary, false);
        draw_icon(c, IconKind::ChevronRight, pad + cw - c.dp(22.0), y + sl_h * 0.5, c.dp(13.0), pal.text_muted);
        self.hitboxes.push(HitBox { x: pad, y, w: cw, h: sl_h, action: Action::StartAdbSideload });
        y += sl_h + c.dp(12.0);

        // Multi-ZIP Flash Queue card (shown when queue is non-empty)
        if !self.flash_queue.is_empty() {
            let qh = c.dp(88.0 + (self.flash_queue.len().min(4) as f32) * 18.0);
            c.fill_round_rect(pad, y, cw, qh, r, pal.card);
            c.draw_text(
                &format!("多包刷机队列（{} 个包）", self.flash_queue.len()),
                pad + c.dp(18.0),
                y + c.dp(14.0),
                c.dp(14.5),
                pal.text_primary,
                true,
            );
            for (qi, qp) in self.flash_queue.iter().take(4).enumerate() {
                let qn = qp.file_name().unwrap_or_default().to_string_lossy();
                let short_q: String = qn.chars().take(34).collect();
                c.draw_text(
                    &format!("{}. {}", qi + 1, short_q),
                    pad + c.dp(18.0),
                    y + c.dp(38.0 + qi as f32 * 18.0),
                    c.dp(11.8),
                    pal.text_secondary,
                    false,
                );
            }
            let by = y + qh - c.dp(44.0);
            let bw1 = (cw - c.dp(44.0)) * 0.65;
            let bw2 = (cw - c.dp(44.0)) * 0.35;
            c.fill_round_rect(pad + c.dp(16.0), by, bw1, c.dp(34.0), c.dp(17.0), pal.accent);
            c.draw_text_centered("一键连续刷入", pad + c.dp(16.0) + bw1 * 0.5, by + c.dp(9.0), c.dp(12.5), Color::WHITE, true);
            self.hitboxes.push(HitBox { x: pad + c.dp(16.0), y: by, w: bw1, h: c.dp(36.0), action: Action::QueueFlashAll });
            let bx2 = pad + c.dp(24.0) + bw1;
            c.fill_round_rect(bx2, by, bw2, c.dp(34.0), c.dp(17.0), pal.card_alt);
            c.draw_text_centered("清空队列", bx2 + bw2 * 0.5, by + c.dp(9.0), c.dp(12.2), pal.text_primary, false);
            self.hitboxes.push(HitBox { x: bx2, y: by, w: bw2, h: c.dp(36.0), action: Action::QueueClear });
            y += qh + c.dp(12.0);
        }

        // Quick storage location switcher pills (/sdcard, /usb_otg, /data, /)
        let roots = [("内置存储", "/sdcard"), ("USB-OTG", "/usb_otg"), ("/data", "/data"), ("根目录", "/")];
        let pill_w = (cw - c.dp(18.0)) / 4.0;
        let pill_h = c.dp(32.0);
        for (i, (label, path)) in roots.iter().enumerate() {
            let px = pad + i as f32 * (pill_w + c.dp(6.0));
            let active = self.current_dir.to_string_lossy() == *path;
            c.fill_round_rect(px, y, pill_w, pill_h, pill_h * 0.5, if active { pal.accent } else { pal.card });
            c.draw_text_centered(label, px + pill_w * 0.5, y + c.dp(8.0), c.dp(11.5), if active { Color::WHITE } else { pal.text_primary }, active);
            self.hitboxes.push(HitBox {
                x: px,
                y,
                w: pill_w,
                h: pill_h,
                action: Action::OpenDir(PathBuf::from(path)),
            });
        }
        y += pill_h + c.dp(10.0);

        // Current path bar + Up button
        let path_str = self.current_dir.to_string_lossy().to_string();
        c.fill_round_rect(pad, y, cw, c.dp(46.0), c.dp(23.0), pal.card);
        c.draw_text(&format!("目录：{path_str}"), pad + c.dp(16.0), y + c.dp(14.0), c.dp(12.5), pal.text_secondary, false);
        if self.current_dir != std::path::Path::new("/") {
            let up_w = c.dp(64.0);
            let up_x = pad + cw - up_w - c.dp(8.0);
            c.fill_round_rect(up_x, y + c.dp(8.0), up_w, c.dp(30.0), c.dp(15.0), pal.card_alt);
            c.draw_text_centered("上一级", up_x + up_w * 0.5, y + c.dp(15.0), c.dp(11.5), pal.text_primary, true);
            self.hitboxes.push(HitBox { x: up_x, y: y + c.dp(4.0), w: up_w, h: c.dp(38.0), action: Action::DirUp });
        }
        y += c.dp(58.0);

        let files = self.c_raw_dir(backend);
        if files.is_empty() {
            c.fill_round_rect(pad, y, cw, c.dp(74.0), r, pal.card);
            c.draw_text("当前目录为空（可在「分区挂载」确认 /data 已挂载）", pad + c.dp(18.0), y + c.dp(28.0), c.dp(13.0), pal.text_secondary, false);
            y += c.dp(88.0);
        } else {
            let row_h = c.dp(66.0);
            c.fill_round_rect(pad, y, cw, row_h * files.len() as f32, r, pal.card);
            for (i, f) in files.iter().enumerate() {
                let ry = y + i as f32 * row_h;
                if i > 0 {
                    c.fill_round_rect(pad + c.dp(58.0), ry, cw - c.dp(76.0), 1.0, 0.0, pal.divider);
                }
                let icon = if f.is_dir { IconKind::Files } else { IconKind::Install };
                let ic_col = if f.is_dir {
                    Color::from_rgba8(245, 158, 11, 255)
                } else {
                    pal.accent
                };
                c.fill_circle(pad + c.dp(30.0), ry + row_h * 0.5, c.dp(16.0), ic_col);
                draw_icon(c, icon, pad + c.dp(30.0), ry + row_h * 0.5, c.dp(16.0), Color::WHITE);
                let is_zip = !f.is_dir && f.name.to_lowercase().ends_with(".zip");
                let name_max_w = if is_zip { cw - c.dp(132.0) } else { cw - c.dp(74.0) };
                let dname = Self::truncate_with_ellipsis(c, &f.name, name_max_w, c.dp(14.5), false);
                c.draw_text(&dname, pad + c.dp(58.0), ry + c.dp(14.0), c.dp(14.5), pal.text_primary, false);
                let is_img = !f.is_dir && f.name.to_lowercase().ends_with(".img");
                let meta = if f.is_dir {
                    "文件夹 · 点击进入".to_string()
                } else if is_img {
                    format!("{:.1} MB · 点击选择分区刷入", f.size_bytes as f64 / 1_048_576.0)
                } else {
                    format!("{:.1} MB · 点击刷入", f.size_bytes as f64 / 1_048_576.0)
                };
                c.draw_text(&meta, pad + c.dp(58.0), ry + c.dp(37.0), c.dp(12.0), pal.text_secondary, false);
                let act = if f.is_dir {
                    Action::OpenDir(f.path.clone())
                } else if is_img {
                    Action::OpenImgPicker(f.path.clone())
                } else {
                    Action::FlashFile(f.path.clone())
                };
                let hit_w = if is_zip { cw - c.dp(72.0) } else { cw };
                self.hitboxes.push(HitBox { x: pad, y: ry, w: hit_w, h: row_h, action: act });
                if is_zip {
                    let qx = pad + cw - c.dp(66.0);
                    let qy = ry + (row_h - c.dp(28.0)) * 0.5;
                    c.fill_round_rect(qx, qy, c.dp(54.0), c.dp(28.0), c.dp(14.0), pal.card_alt);
                    c.draw_text_centered("+队列", qx + c.dp(27.0), qy + c.dp(7.0), c.dp(11.2), pal.accent, true);
                    self.hitboxes.push(HitBox {
                        x: qx - c.dp(4.0),
                        y: ry,
                        w: c.dp(66.0),
                        h: row_h,
                        action: Action::QueueAdd(f.path.clone()),
                    });
                }
            }
            y += row_h * files.len() as f32 + c.dp(14.0);
        }

        if !self.logs.is_empty() {
            c.draw_text("刷机输出日志", pad + c.dp(16.0), y, c.dp(12.5), pal.text_muted, true);
            y += c.dp(22.0);
            let show_n = self.logs.len().min(20);
            let start = self.logs.len() - show_n;
            let lh = c.dp(24.0 + show_n as f32 * 19.0);
            c.fill_round_rect(pad, y, cw, lh, r, pal.card);
            for (i, line) in self.logs[start..].iter().enumerate() {
                let s: String = line.chars().take(44).collect();
                c.draw_text(&s, pad + c.dp(16.0), y + c.dp(12.0 + i as f32 * 19.0), c.dp(11.8), pal.text_secondary, false);
            }
            y += lh + c.dp(24.0);
        }
        self.finish_scroll_bounds(c, y);
        self.render_sub_header_overlay(c, pal, "安装刷机包");
    }

    fn render_flash_console(&mut self, c: &mut Canvas, pal: &Palette) {
        let w = c.pixmap.width() as f32;
        let h = c.pixmap.height() as f32;
        let pad = c.dp(16.0);
        let cw = w - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        let top_y = self.sub_content_y(c);
        // 1. Progress & Elapsed Timer Status Card
        let card_h = c.dp(106.0);
        self.fill_surface(c, pad, top_y, cw, card_h, r, pal.card);

        let title = if self.flash_title.is_empty() {
            "刷机控制台"
        } else {
            &self.flash_title
        };
        let (badge_txt, badge_bg, badge_fg) = if self.flash_running {
            if self.flash_is_sideload {
                ("等待 Sideload", Color::from_rgba8(14, 165, 233, 36), Color::from_rgba8(14, 165, 233, 255))
            } else {
                (if self.flash_post_actions { "正在刷入" } else { "正在执行" }, Color::from_rgba8(59, 130, 246, 36), pal.accent)
            }
        } else if self.flash_finished_ok == Some(true) {
            (if self.flash_post_actions { "刷入完成" } else { "已完成" }, Color::from_rgba8(16, 185, 129, 36), Color::from_rgba8(16, 185, 129, 255))
        } else {
            ("已中止 / 失败", Color::from_rgba8(239, 68, 68, 36), pal.danger)
        };
        let bw = c.measure_text(badge_txt, c.dp(11.5), true) + c.dp(20.0);
        let bx = pad + cw - bw - c.dp(16.0);
        let by = top_y + c.dp(14.0);
        let title_max_w = (bx - (pad + c.dp(18.0)) - c.dp(10.0)).max(c.dp(80.0));
        let short_title = Self::truncate_with_ellipsis(c, title, title_max_w, c.dp(16.0), true);
        c.draw_text(&short_title, pad + c.dp(18.0), top_y + c.dp(16.0), c.dp(16.0), pal.text_primary, true);
        c.fill_round_rect(bx, by, bw, c.dp(24.0), c.dp(12.0), badge_bg);
        c.draw_text_centered(badge_txt, bx + bw * 0.5, by + c.dp(5.0), c.dp(11.5), badge_fg, true);

        // Elapsed timer + progress percentage
        let mins = self.flash_elapsed_secs / 60;
        let secs = self.flash_elapsed_secs % 60;
        let pct_str = match self.flash_progress {
            Some(p) => format!("{:.0}%", (p.clamp(0.0, 1.0) * 100.0)),
            None => "等待传输...".to_string(),
        };
        c.draw_text(
            &format!("已耗时 {:02}:{:02}", mins, secs),
            pad + c.dp(18.0),
            top_y + c.dp(46.0),
            c.dp(12.5),
            pal.text_secondary,
            false,
        );
        c.draw_text_right(
            &pct_str,
            pad + cw - c.dp(18.0),
            top_y + c.dp(46.0),
            c.dp(12.5),
            pal.text_primary,
            true,
        );

        // Progress bar track + fill (determinate or animated indeterminate)
        let bar_x = pad + c.dp(18.0);
        let bar_y = top_y + c.dp(74.0);
        let bar_w = cw - c.dp(36.0);
        let bar_h = c.dp(10.0);
        c.fill_round_rect(bar_x, bar_y, bar_w, bar_h, bar_h * 0.5, pal.card_alt);
        let fill_col = if self.flash_finished_ok == Some(false) {
            pal.danger
        } else if self.flash_finished_ok == Some(true) {
            Color::from_rgba8(16, 185, 129, 255)
        } else {
            pal.accent
        };
        if let Some(p) = self.flash_progress {
            let fw = (bar_w * p.clamp(0.0, 1.0)).max(if p > 0.0 { bar_h } else { 0.0 });
            if fw > 0.5 {
                c.fill_round_rect(bar_x, bar_y, fw, bar_h, bar_h * 0.5, fill_col);
            }
        } else {
            let seg_w = bar_w * 0.34;
            let travel = bar_w - seg_w;
            let sx = bar_x + travel * self.flash_anim_phase;
            c.fill_round_rect(sx, bar_y, seg_w, bar_h, bar_h * 0.5, fill_col);
        }

        // 2. Bottom Action Controls
        let bot_bar_h = c.dp(50.0);
        let bot_y = h - bot_bar_h - c.dp(24.0);

        // 3. Scrollable Dark Log Stream Console
        let log_y = top_y + card_h + c.dp(12.0);
        let log_h = (bot_y - log_y - c.dp(14.0)).max(c.dp(160.0));
        self.fill_surface(c, pad, log_y, cw, log_h, r, Color::from_rgba8(15, 17, 22, 255));

        let text_size = c.dp(11.6);
        let line_h = c.dp(17.5);
        let text_pad_x = c.dp(14.0);
        let text_max_w = cw - text_pad_x * 2.0 - c.dp(6.0);
        let view_top = log_y + c.dp(12.0);
        let view_h = (log_h - c.dp(24.0)).max(line_h);

        let mut wrapped = Vec::with_capacity(self.flash_logs.len() * 2);
        for raw in &self.flash_logs {
            let error = raw.contains("错误") || raw.starts_with("STDERR:") || raw.starts_with('!');
            for seg in c.wrap_text(raw, text_max_w, text_size, false) {
                wrapped.push((seg, error));
            }
        }
        let total_h = wrapped.len() as f32 * line_h;
        self.flash_log_max_scroll = (total_h - view_h).max(0.0);
        self.flash_log_scroll_offset = self.flash_log_scroll_offset.clamp(0.0, self.flash_log_max_scroll);

        let top_px = (total_h - view_h - self.flash_log_scroll_offset).max(0.0);
        let first_idx = (top_px / line_h).floor() as usize;
        let max_vis = (view_h / line_h).ceil() as usize + 1;
        let end_idx = (first_idx + max_vis).min(wrapped.len());

        for idx in first_idx..end_idx {
            let ly = view_top + (idx as f32 * line_h - top_px);
            if ly < view_top - c.dp(2.0) || ly + line_h > view_top + view_h + c.dp(4.0) {
                continue;
            }
            let (line, error) = &wrapped[idx];
            let col = if *error {
                Color::from_rgba8(248, 113, 113, 255)
            } else if line.contains("完成") || line.contains("成功") {
                Color::from_rgba8(74, 222, 128, 255)
            } else if line.starts_with("[进度]") || line.starts_with("[Sideload]") {
                Color::from_rgba8(125, 211, 252, 255)
            } else {
                Color::from_rgba8(224, 232, 242, 255)
            };
            c.draw_text(line, pad + text_pad_x, ly, text_size, col, false);
        }

        if self.flash_log_max_scroll > 1.0 {
            let thumb_h = ((view_h / total_h) * view_h).clamp(c.dp(24.0), view_h);
            let frac = 1.0 - (self.flash_log_scroll_offset / self.flash_log_max_scroll);
            let thumb_y = view_top + frac * (view_h - thumb_h);
            c.fill_round_rect(
                pad + cw - c.dp(6.0),
                thumb_y,
                c.dp(3.0),
                thumb_h,
                c.dp(1.5),
                Color::from_rgba8(148, 163, 184, 160),
            );
        }

        // Paint Bottom Buttons
        let btn_r = if self.is_hyperos() { c.dp(16.0) } else { bot_bar_h * 0.5 };
        if self.flash_running {
            if self.flash_is_sideload {
                self.fill_surface(c, pad, bot_y, cw, bot_bar_h, btn_r, pal.danger);
                c.draw_text_centered("取消 ADB Sideload", pad + cw * 0.5, bot_y + c.dp(15.0), c.dp(15.0), Color::WHITE, true);
                self.hitboxes.push(HitBox { x: pad, y: bot_y, w: cw, h: bot_bar_h, action: Action::CancelSideload });
            } else {
                self.fill_surface(c, pad, bot_y, cw, bot_bar_h, btn_r, pal.card);
                c.draw_text_centered(if self.flash_post_actions { "正在刷入底层分区，请勿断电或重启…" } else { "任务执行中，请勿断电或重启…" }, pad + cw * 0.5, bot_y + c.dp(15.5), c.dp(13.5), pal.text_secondary, false);
            }
        } else if !self.flash_post_actions {
            self.fill_surface(c, pad, bot_y, cw, bot_bar_h, btn_r, pal.accent);
            c.draw_text_centered("完成并返回", pad + cw * 0.5, bot_y + c.dp(15.0), c.dp(15.0), Color::WHITE, true);
            self.hitboxes.push(HitBox { x: pad, y: bot_y, w: cw, h: bot_bar_h, action: Action::Back });
        } else {
            let gap = c.dp(8.0);
            let bw = (cw - gap * 2.0) / 3.0;
            let b0 = pad;
            let b1 = b0 + bw + gap;
            let b2 = b1 + bw + gap;
            self.fill_surface(c, b0, bot_y, bw, bot_bar_h, btn_r, pal.card);
            c.draw_text_centered("清除 Cache", b0 + bw * 0.5, bot_y + c.dp(15.5), c.dp(13.5), pal.text_primary, true);
            self.hitboxes.push(HitBox { x: b0, y: bot_y, w: bw, h: bot_bar_h, action: Action::Wipe("Dalvik / Cache".into()) });

            self.fill_surface(c, b1, bot_y, bw, bot_bar_h, btn_r, pal.accent);
            c.draw_text_centered("重启系统", b1 + bw * 0.5, bot_y + c.dp(15.5), c.dp(13.5), Color::WHITE, true);
            self.hitboxes.push(HitBox { x: b1, y: bot_y, w: bw, h: bot_bar_h, action: Action::Reboot(RebootTarget::System) });

            self.fill_surface(c, b2, bot_y, bw, bot_bar_h, btn_r, pal.card);
            c.draw_text_centered("返回", b2 + bw * 0.5, bot_y + c.dp(15.5), c.dp(13.5), pal.text_primary, true);
            self.hitboxes.push(HitBox { x: b2, y: bot_y, w: bw, h: bot_bar_h, action: Action::Back });
        }

        self.render_sub_header_overlay(c, pal, "刷机进度");
    }

    fn render_wipe(&mut self, c: &mut Canvas, pal: &Palette) {
        let y = self.sub_content_y(c);
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let end_y = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (IconKind::Wipe, Color::from_rgba8(59, 130, 246, 255), "清除 Dalvik / Cache", "安全清理缓存", Action::Wipe("Dalvik / Cache".into())),
                (IconKind::Tools, Color::from_rgba8(14, 165, 233, 255), "高级清除", "自定义勾选分区", Action::Navigate(Page::AdvancedWipe)),
                (IconKind::Wipe, Color::from_rgba8(245, 158, 11, 255), "恢复出厂设置", "保留内置存储", Action::Wipe("恢复出厂设置".into())),
                (IconKind::Wipe, Color::from_rgba8(239, 68, 68, 255), "格式化 Data", "需输入 yes 确认", Action::OpenFormatDataModal),
            ],
        );
        self.finish_scroll_bounds(c, end_y);
        self.render_sub_header_overlay(c, pal, "清除与格式化");
    }

    fn render_advanced_wipe(&mut self, c: &mut Canvas, pal: &Palette) {
        let mut y = self.sub_content_y(c);
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        let items: [(&str, &str, bool); 5] = [
            ("Dalvik / Cache", "清理应用 ART/Dalvik 编译缓存与 /cache", false),
            ("Cache", "仅清空 /cache 分区", false),
            ("Data（保留内置存储）", "清空 /data 下应用与系统设置（保留 /data/media）", true),
            ("Metadata", "清空 /metadata 分区加密与 OTA 元数据", true),
            ("内置存储 /sdcard", "清空照片、下载与个人文件（谨慎勾选）", true),
        ];

        let row_h = c.dp(66.0);
        self.fill_surface(c, pad, y, cw, row_h * items.len() as f32, r, pal.card);
        for (i, (name, desc, danger)) in items.iter().enumerate() {
            let ry = y + i as f32 * row_h;
            if i > 0 && !self.is_hyperos() {
                c.fill_round_rect(pad + c.dp(54.0), ry, cw - c.dp(72.0), 1.0, 0.0, pal.divider);
            }
            let checked = self.adv_wipe_selected.iter().any(|s| s == *name);
            let cx = pad + c.dp(28.0);
            let cy = ry + row_h * 0.5;
            let fill = if checked {
                if *danger { pal.danger } else { pal.accent }
            } else {
                pal.card_alt
            };
            c.fill_circle(cx, cy, c.dp(11.5), fill);
            if checked {
                // Crisp checkmark
                c.stroke_line(cx - c.dp(4.5), cy + c.dp(0.5), cx - c.dp(1.2), cy + c.dp(3.8), c.dp(2.0), Color::WHITE);
                c.stroke_line(cx - c.dp(1.2), cy + c.dp(3.8), cx + c.dp(5.0), cy - c.dp(3.5), c.dp(2.0), Color::WHITE);
            }
            c.draw_text(name, pad + c.dp(52.0), ry + c.dp(13.0), c.dp(15.0), if *danger { pal.danger } else { pal.text_primary }, true);
            c.draw_text(desc, pad + c.dp(52.0), ry + c.dp(37.0), c.dp(11.6), pal.text_secondary, false);
            self.hitboxes.push(HitBox {
                x: pad,
                y: ry,
                w: cw,
                h: row_h,
                action: Action::ToggleAdvWipe((*name).into()),
            });
        }
        y += row_h * items.len() as f32 + c.dp(18.0);

        let btn_h = c.dp(50.0);
        let btn_r = if self.is_hyperos() { c.dp(16.0) } else { btn_h * 0.5 };
        let has_sel = !self.adv_wipe_selected.is_empty();
        let bg = if has_sel { pal.danger } else { pal.card_alt };
        let fg = if has_sel { Color::WHITE } else { pal.text_secondary };
        self.fill_surface(c, pad, y, cw, btn_h, btn_r, bg);
        c.draw_text_centered(
            &format!("清除已选分区 ({})", self.adv_wipe_selected.len()),
            pad + cw * 0.5,
            y + c.dp(15.0),
            c.dp(15.0),
            fg,
            true,
        );
        self.hitboxes.push(HitBox { x: pad, y, w: cw, h: btn_h, action: Action::ExecuteAdvWipe });

        self.finish_scroll_bounds(c, y + btn_h + c.dp(20.0));
        self.render_sub_header_overlay(c, pal, "高级清除");
    }

    fn render_fsck(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend) {
        let mut y = self.sub_content_y(c);
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        let parts = self.c_partitions(backend);
        let targets = [
            ("/data", "Data 分区 (userdata)", "fsck.f2fs / e2fsck"),
            ("/cache", "Cache 分区 (cache)", "e2fsck / fsck.f2fs"),
            ("/metadata", "Metadata 分区", "e2fsck / fsck.f2fs"),
        ];

        // Hint card
        let hint_h = c.dp(54.0);
        self.fill_surface(c, pad, y, cw, hint_h, r, pal.card);
        c.draw_text("执行文件系统检查前，需先卸载对应分区以保证数据一致性。", pad + c.dp(16.0), y + c.dp(18.0), c.dp(12.2), pal.text_secondary, false);
        y += hint_h + c.dp(12.0);

        let row_h = c.dp(74.0);
        self.fill_surface(c, pad, y, cw, row_h * targets.len() as f32, r, pal.card);
        for (i, (mp, label, tool)) in targets.iter().enumerate() {
            let ry = y + i as f32 * row_h;
            if i > 0 && !self.is_hyperos() {
                c.fill_round_rect(pad + c.dp(18.0), ry, cw - c.dp(36.0), 1.0, 0.0, pal.divider);
            }
            let mounted = parts.iter().find(|p| p.mount_point == *mp).map(|p| p.mounted).unwrap_or(false);
            c.draw_text(label, pad + c.dp(18.0), ry + c.dp(14.0), c.dp(15.0), pal.text_primary, true);
            let status_txt = format!("{} · {} · {}", mp, tool, if mounted { "已挂载" } else { "未挂载" });
            c.draw_text(&status_txt, pad + c.dp(18.0), ry + c.dp(39.0), c.dp(11.8), pal.text_secondary, false);

            let btn_w = c.dp(74.0);
            let btn_h = c.dp(32.0);
            let bx = pad + cw - btn_w - c.dp(14.0);
            let by = ry + (row_h - btn_h) * 0.5;
            if mounted {
                self.fill_surface(c, bx, by, btn_w, btn_h, btn_h * 0.5, pal.card_alt);
                c.draw_text_centered("先卸载", bx + btn_w * 0.5, by + c.dp(8.0), c.dp(11.8), pal.text_primary, true);
                self.hitboxes.push(HitBox { x: bx, y: ry, w: btn_w + c.dp(14.0), h: row_h, action: Action::ToggleMount((*mp).into()) });
            } else {
                self.fill_surface(c, bx, by, btn_w, btn_h, btn_h * 0.5, pal.accent);
                c.draw_text_centered("立即检查", bx + btn_w * 0.5, by + c.dp(8.0), c.dp(11.8), Color::WHITE, true);
                self.hitboxes.push(HitBox { x: bx, y: ry, w: btn_w + c.dp(14.0), h: row_h, action: Action::FsckPartition((*mp).into()) });
            }
        }
        y += row_h * targets.len() as f32 + c.dp(16.0);

        if !self.fsck_results.is_empty() {
            c.draw_text("检查输出记录", pad + c.dp(12.0), y, c.dp(12.5), pal.text_muted, true);
            y += c.dp(22.0);
            let lh = c.dp(20.0);
            let rh = c.dp(24.0) + self.fsck_results.len() as f32 * lh;
            self.fill_surface(c, pad, y, cw, rh, r, pal.card);
            for (i, line) in self.fsck_results.iter().enumerate() {
                let col = if line.starts_with("[ERR]") { pal.danger } else { Color::from_rgba8(16, 185, 129, 255) };
                c.draw_text(line, pad + c.dp(16.0), y + c.dp(12.0) + i as f32 * lh, c.dp(12.0), col, false);
            }
            y += rh + c.dp(20.0);
        }

        self.finish_scroll_bounds(c, y);
        self.render_sub_header_overlay(c, pal, "文件系统检测");
    }

    fn render_mount(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend) {
        let mut y = self.sub_content_y(c);
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        if !backend.device_info().data_decrypted {
            let dec_h = c.dp(66.0);
            self.fill_surface(c, pad, y, cw, dec_h, r, pal.card);
            let icx = pad + c.dp(30.0);
            let icy = y + dec_h * 0.5;
            c.fill_circle(icx, icy, c.dp(17.0), pal.accent_soft);
            draw_icon(c, IconKind::Lock, icx, icy, c.dp(17.0), pal.accent);
            c.draw_text("Data 处于加密锁定状态", pad + c.dp(58.0), y + c.dp(14.0), c.dp(15.5), pal.text_primary, true);
            c.draw_text("点击输入锁屏凭据解密（FBEv2）", pad + c.dp(58.0), y + c.dp(37.0), c.dp(12.2), pal.text_secondary, false);
            draw_icon(c, IconKind::ChevronRight, pad + cw - c.dp(20.0), icy, c.dp(14.0), pal.text_muted);
            self.hitboxes.push(HitBox { x: pad, y, w: cw, h: dec_h, action: Action::OpenDecryptPage });
            y += dec_h + c.dp(12.0);
        }

        // Read-Only / Read-Write remount switch
        let ro_h = c.dp(58.0);
        c.fill_round_rect(pad, y, cw, ro_h, r, pal.card);
        c.draw_text("只读挂载 /data", pad + c.dp(20.0), y + ro_h * 0.5 - c.dp(9.5), c.dp(16.0), pal.text_primary, false);
        self.draw_oneui_switch(c, pal, pad + cw - c.dp(18.0), y + ro_h * 0.5, self.mount_read_only);
        self.hitboxes.push(HitBox { x: pad, y, w: cw, h: ro_h, action: Action::ToggleMountRoMode });
        y += ro_h + c.dp(14.0);

        let parts = self.c_partitions(backend);
        let row_h = c.dp(68.0);
        c.fill_round_rect(pad, y, cw, row_h * parts.len() as f32, r, pal.card);

        for (i, p) in parts.iter().enumerate() {
            let ry = y + i as f32 * row_h;
            if i > 0 {
                c.fill_round_rect(pad + c.dp(18.0), ry, cw - c.dp(36.0), 1.0, 0.0, pal.divider);
            }
            c.draw_text(&p.name, pad + c.dp(18.0), ry + c.dp(14.0), c.dp(15.5), pal.text_primary, false);
            c.draw_text(
                &format!("{} · {} · {}", p.mount_point, p.fs_type, p.size_label),
                pad + c.dp(18.0),
                ry + c.dp(38.0),
                c.dp(12.0),
                pal.text_secondary,
                false,
            );
            self.draw_oneui_switch(c, pal, pad + cw - c.dp(18.0), ry + row_h * 0.5, p.mounted);
            self.hitboxes.push(HitBox {
                x: pad,
                y: ry,
                w: cw,
                h: row_h,
                action: Action::ToggleMount(p.mount_point.clone()),
            });
        }
        let fy = y + row_h * parts.len() as f32 + c.dp(16.0);
        c.draw_text("文件系统修复", pad + c.dp(14.0), fy, c.dp(12.5), pal.text_muted, false);
        let mut end_y = self.render_settings_group(
            c,
            pal,
            pad,
            fy + c.dp(22.0),
            cw,
            &[
                (IconKind::Tools, Color::from_rgba8(14, 165, 233, 255), "修复 /data", "", Action::FsckPartition("/data".into())),
                (IconKind::Tools, Color::from_rgba8(245, 158, 11, 255), "修复 /cache", "", Action::FsckPartition("/cache".into())),
            ],
        );

        // Super Dynamic Partition Layout Card (parsed from LP metadata)
        if let Some(sup) = self.c_super_layout(backend) {
            let sy = end_y + c.dp(6.0);
            c.draw_text("Super 动态分区布局", pad + c.dp(14.0), sy, c.dp(12.5), pal.text_muted, false);
            let cy = sy + c.dp(22.0);
            let hdr_h = c.dp(74.0);
            let item_h = c.dp(42.0);
            let card_h = hdr_h + item_h * sup.partitions.len() as f32 + c.dp(8.0);
            c.fill_round_rect(pad, cy, cw, card_h, r, pal.card);

            let total_gb = sup.total_bytes as f64 / 1_073_741_824.0;
            let used_gb = sup.used_bytes as f64 / 1_073_741_824.0;
            let free_gb = sup.total_bytes.saturating_sub(sup.used_bytes) as f64 / 1_073_741_824.0;
            let pct = if sup.total_bytes > 0 {
                (sup.used_bytes as f32 / sup.total_bytes as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            c.draw_text(
                &format!("已分配 {:.2} GB / {:.2} GB", used_gb, total_gb),
                pad + c.dp(18.0),
                cy + c.dp(15.0),
                c.dp(14.5),
                pal.text_primary,
                true,
            );
            c.draw_text_right(
                &format!("剩余 {:.2} GB · {} 槽", free_gb, sup.slot_count),
                pad + cw - c.dp(18.0),
                cy + c.dp(16.0),
                c.dp(12.0),
                pal.text_secondary,
                false,
            );

            let bar_x = pad + c.dp(18.0);
            let bar_y = cy + c.dp(44.0);
            let bar_w = cw - c.dp(36.0);
            let bar_h = c.dp(8.0);
            c.fill_round_rect(bar_x, bar_y, bar_w, bar_h, bar_h * 0.5, pal.card_alt);
            let fw = (bar_w * pct).max(if pct > 0.0 { bar_h } else { 0.0 });
            if fw > 0.5 {
                c.fill_round_rect(bar_x, bar_y, fw, bar_h, bar_h * 0.5, pal.accent);
            }

            for (i, lp) in sup.partitions.iter().enumerate() {
                let ry = cy + hdr_h + i as f32 * item_h;
                c.fill_round_rect(pad + c.dp(18.0), ry, cw - c.dp(36.0), 1.0, 0.0, pal.divider);
                c.draw_text(
                    &lp.name,
                    pad + c.dp(18.0),
                    ry + c.dp(12.0),
                    c.dp(13.5),
                    pal.text_primary,
                    false,
                );
                let sz_lbl = if lp.size_bytes >= 1_073_741_824 {
                    format!("{:.2} GB", lp.size_bytes as f64 / 1_073_741_824.0)
                } else {
                    format!("{:.0} MB", lp.size_bytes as f64 / 1_048_576.0)
                };
                c.draw_text_right(
                    &sz_lbl,
                    pad + cw - c.dp(18.0),
                    ry + c.dp(12.5),
                    c.dp(12.5),
                    pal.text_secondary,
                    false,
                );
                if lp.mapped {
                    let nw = c.measure_text(&lp.name, c.dp(13.5), false);
                    let bx = pad + c.dp(26.0) + nw;
                    let bw = c.dp(46.0);
                    let bh = c.dp(19.0);
                    c.fill_round_rect(
                        bx,
                        ry + c.dp(11.0),
                        bw,
                        bh,
                        c.dp(9.5),
                        Color::from_rgba8(16, 185, 129, 32),
                    );
                    c.draw_text_centered(
                        "已映射",
                        bx + bw * 0.5,
                        ry + c.dp(14.5),
                        c.dp(10.0),
                        Color::from_rgba8(16, 185, 129, 255),
                        true,
                    );
                }
            }
            end_y = cy + card_h + c.dp(16.0);
        }

        self.finish_scroll_bounds(c, end_y);
        self.render_sub_header_overlay(c, pal, "分区挂载");
    }

    fn render_reboot(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend) {
        let mut y = self.sub_content_y(c);
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        // A/B Slot Card (shows live slot switcher + Recovery preservation on A/B devices)
        let (is_ab_dev, slot_now) = self.c_ab(backend);
        if is_ab_dev {
            let cur = slot_now.unwrap_or_else(|| "_a".into());
            let other_lbl = if cur == "_b" { "Slot A" } else { "Slot B" };
            let card_h = c.dp(138.0);
            c.fill_round_rect(pad, y, cw, card_h, r, pal.card);
            c.draw_text(
                &format!("A/B 活动槽位：Slot {}", if cur == "_b" { "B" } else { "A" }),
                pad + c.dp(18.0),
                y + c.dp(14.0),
                c.dp(15.0),
                pal.text_primary,
                true,
            );
            let bw = (cw - c.dp(48.0)) * 0.5;
            let bh = c.dp(34.0);
            let by = y + c.dp(46.0);
            for (i, (lbl, val)) in [("切换 Slot A", "_a"), ("切换 Slot B", "_b")].iter().enumerate() {
                let bx = pad + c.dp(18.0) + i as f32 * (bw + c.dp(12.0));
                let active = cur == *val;
                c.fill_round_rect(bx, by, bw, bh, bh * 0.5, if active { pal.accent } else { pal.card_alt });
                c.draw_text_centered(
                    lbl,
                    bx + bw * 0.5,
                    by + c.dp(9.0),
                    c.dp(12.5),
                    if active { Color::WHITE } else { pal.text_primary },
                    true,
                );
                self.hitboxes.push(HitBox { x: bx, y: by, w: bw, h: bh, action: Action::SwitchSlot((*val).into()) });
            }
            let sync_y = by + bh + c.dp(10.0);
            let sync_w = cw - c.dp(36.0);
            c.fill_round_rect(pad + c.dp(18.0), sync_y, sync_w, bh, bh * 0.5, pal.card_alt);
            c.draw_text_centered(
                &format!("保留 Meridian Recovery 到 {other_lbl}"),
                pad + c.dp(18.0) + sync_w * 0.5,
                sync_y + c.dp(9.0),
                c.dp(12.5),
                pal.accent,
                true,
            );
            self.hitboxes.push(HitBox {
                x: pad + c.dp(18.0),
                y: sync_y,
                w: sync_w,
                h: bh,
                action: Action::SyncRecoveryToInactiveSlot,
            });
            y += card_h + c.dp(14.0);
        }

        let is_samsung = self.skin == SkinStyle::OneUi && self.c_samsung(backend);
        let (bl_label, bl_action) = if is_samsung {
            ("Download 模式", Action::Reboot(RebootTarget::Download))
        } else {
            ("Bootloader (Fastboot)", Action::Reboot(RebootTarget::Bootloader))
        };

        let end_y = self.render_settings_group(
            c,
            pal,
            pad,
            y,
            cw,
            &[
                (IconKind::Reboot, Color::from_rgba8(52, 184, 101, 255), "重启系统", "", Action::Reboot(RebootTarget::System)),
                (IconKind::Reboot, Color::from_rgba8(59, 130, 246, 255), "重启至 Recovery", "", Action::Reboot(RebootTarget::Recovery)),
                (IconKind::Reboot, Color::from_rgba8(24, 184, 153, 255), bl_label, "", bl_action),
                (IconKind::Tools, Color::from_rgba8(123, 97, 255, 255), "Fastbootd 模式", "", Action::EnterFastbootd),
                (IconKind::Shield, Color::from_rgba8(245, 158, 11, 255), "EDL 9008 模式", "", Action::Reboot(RebootTarget::Edl)),
                (IconKind::Reboot, Color::from_rgba8(239, 83, 80, 255), "关机", "", Action::Reboot(RebootTarget::PowerOff)),
            ],
        );
        self.finish_scroll_bounds(c, end_y);
        self.render_sub_header_overlay(c, pal, "电源与重启");
    }

    fn render_fastbootd(&mut self, c: &mut Canvas, pal: &Palette, info: &DeviceInfo, backend: &dyn PlatformBackend) {
        let mut y = self.sub_content_y(c);
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);
        let running = backend.fastbootd_running();

        // Hero One UI 9 Fastbootd Status Card
        let hero_h = c.dp(186.0);
        c.fill_round_rect(pad, y, cw, hero_h, r, pal.card);
        let cx = pad + cw * 0.5;
        let cy = y + c.dp(52.0);
        c.fill_circle(cx, cy, c.dp(32.0), Color::from_rgba8(99, 102, 241, 34));
        c.fill_circle(cx, cy, c.dp(24.0), Color::from_rgba8(99, 102, 241, 255));
        draw_icon(c, IconKind::Tools, cx, cy, c.dp(22.0), Color::WHITE);
        c.draw_text_centered("Fastbootd", cx, y + c.dp(96.0), c.dp(22.0), pal.text_primary, true);
        let pill_w = c.dp(166.0);
        let pill_h = c.dp(28.0);
        let pill_y = y + c.dp(134.0);
        let pill_bg = if running {
            Color::from_rgba8(16, 185, 129, 32)
        } else {
            Color::from_rgba8(245, 158, 11, 32)
        };
        let pill_fg = if running {
            Color::from_rgba8(16, 185, 129, 255)
        } else {
            Color::from_rgba8(245, 158, 11, 255)
        };
        c.fill_round_rect(cx - pill_w * 0.5, pill_y, pill_w, pill_h, pill_h * 0.5, pill_bg);
        c.draw_text_centered(
            if running { "USB Fastbootd 已就绪" } else { "等待 Fastbootd 服务" },
            cx,
            pill_y + c.dp(7.0),
            c.dp(12.0),
            pill_fg,
            true,
        );
        y += hero_h + c.dp(14.0);

        // Device & Dynamic Partitions Detail Card
        let rows = [
            ("设备型号", format!("{} ({})", info.model, info.codename)),
            ("分区架构", info.slot_info.clone()),
            ("校验状态", info.avb_status.clone()),
        ];
        let rh = c.dp(54.0);
        c.fill_round_rect(pad, y, cw, rh * rows.len() as f32, r, pal.card);
        for (i, (k, v)) in rows.iter().enumerate() {
            let ry = y + i as f32 * rh;
            if i > 0 {
                c.fill_round_rect(pad + c.dp(18.0), ry, cw - c.dp(36.0), 1.0, 0.0, pal.divider);
            }
            c.draw_text(k, pad + c.dp(18.0), ry + c.dp(10.0), c.dp(12.0), pal.text_secondary, false);
            c.draw_text(v, pad + c.dp(18.0), ry + c.dp(28.0), c.dp(14.0), pal.text_primary, true);
        }
        y += rh * rows.len() as f32 + c.dp(18.0);

        // Primary Exit Fastbootd button + Reboot Bootloader + Reboot System
        let bh = c.dp(50.0);
        c.fill_round_rect(pad, y, cw, bh, bh * 0.5, pal.accent);
        c.draw_text_centered("退出 Fastbootd 返回 Recovery", pad + cw * 0.5, y + c.dp(15.0), c.dp(15.0), Color::WHITE, true);
        self.hitboxes.push(HitBox { x: pad, y, w: cw, h: bh, action: Action::ExitFastbootd });
        y += bh + c.dp(10.0);

        let gap = c.dp(10.0);
        let half_w = (cw - gap) * 0.5;
        c.fill_round_rect(pad, y, half_w, bh, bh * 0.5, pal.card);
        c.draw_text_centered("重启至 Bootloader", pad + half_w * 0.5, y + c.dp(15.0), c.dp(14.0), pal.text_primary, true);
        self.hitboxes.push(HitBox { x: pad, y, w: half_w, h: bh, action: Action::Reboot(RebootTarget::Bootloader) });

        c.fill_round_rect(pad + half_w + gap, y, half_w, bh, bh * 0.5, pal.card);
        c.draw_text_centered("重启系统", pad + half_w + gap + half_w * 0.5, y + c.dp(15.0), c.dp(14.0), pal.text_primary, true);
        self.hitboxes.push(HitBox { x: pad + half_w + gap, y, w: half_w, h: bh, action: Action::Reboot(RebootTarget::System) });
        self.finish_scroll_bounds(c, y + bh);
        self.render_sub_header_overlay(c, pal, "Fastbootd");
    }

    fn render_wifi(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend) {
        let mut y = self.sub_content_y(c);
        let pad = c.dp(14.0);
        let screen_w = c.pixmap.width() as f32;
        let screen_h = c.pixmap.height() as f32;
        let cw = screen_w - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        // Non-blocking cached snapshots (<0.01ms -> locked 120Hz!)
        let st = backend.wifi_status();
        let nets = backend.wifi_cached_networks();
        let busy = backend.wifi_busy_label();
        self.wifi_is_busy = busy.is_some();

        // 1. Authentic One UI 9 Master Toggle Capsule Bar ("开" / "关", cool gray #E5E7EB, real ON/OFF switch)
        let bar_h = c.dp(58.0);
        let bar_bg = if pal.is_dark {
            Color::from_rgba8(38, 38, 44, 255)
        } else {
            Color::from_rgba8(229, 231, 235, 255)
        };
        c.fill_round_rect(pad, y, cw, bar_h, c.dp(28.0), bar_bg);
        let master_lbl = if st.available { "开" } else { "关" };
        c.draw_text(
            master_lbl,
            pad + c.dp(22.0),
            y + c.dp(18.0),
            c.dp(17.0),
            if st.available { pal.accent } else { pal.text_secondary },
            true,
        );
        if st.available && busy.is_some() {
            // Samsung 4-dot blue/green orbiting spinner immediately left of the switch
            self.draw_samsung_4dot_spinner(c, pad + cw - c.dp(84.0), y + bar_h * 0.5, self.wifi_spin_phase);
        }
        self.draw_oneui_switch(c, pal, pad + cw - c.dp(20.0), y + bar_h * 0.5, st.available);
        if self.wifi_selected_ssid.is_none() {
            self.hitboxes.push(HitBox {
                x: pad,
                y,
                w: cw,
                h: bar_h,
                action: Action::WifiToggle,
            });
        }
        y += bar_h + c.dp(20.0);

        if !st.available {
            if !st.detail.is_empty() && st.detail != "已关闭" {
                c.draw_text(&st.detail, pad + c.dp(16.0), y, c.dp(13.0), pal.text_secondary, false);
                y += c.dp(24.0);
            }
            self.finish_scroll_bounds(c, y);
            self.render_sub_header_overlay(c, pal, if self.is_hyperos() { "WLAN" } else { "Wi-Fi" });
            return;
        }

        // 2. If connected, show clean One UI 9 "当前网络" card + LAN HTTP File Server card
        if st.connected && !st.ssid.is_empty() {
            c.draw_text("当前网络", pad + c.dp(18.0), y, c.dp(13.0), pal.text_muted, false);
            y += c.dp(24.0);
            let ch = c.dp(68.0);
            c.fill_round_rect(pad, y, cw, ch, r, pal.card);
            self.draw_oneui_wifi_icon(c, pad + c.dp(32.0), y + ch * 0.5, -45, true, pal.accent, pal.divider);
            c.draw_text(&st.ssid, pad + c.dp(62.0), y + c.dp(14.0), c.dp(16.5), pal.accent, true);
            let sub = if !st.ip.is_empty() {
                format!("已连接 · {}", st.ip)
            } else {
                "已连接".to_string()
            };
            c.draw_text(&sub, pad + c.dp(62.0), y + c.dp(40.0), c.dp(12.5), pal.accent, false);
            y += ch + c.dp(14.0);

            // LAN HTTP File Server Card (zero-driver Wi-Fi ROM & backup transfer)
            let ws = self.c_web(backend);
            let wh = c.dp(if ws.running { 96.0 } else { 74.0 });
            c.fill_round_rect(pad, y, cw, wh, r, pal.card);
            let wtitle = if ws.running {
                ws.url.as_str()
            } else {
                "无线文件传输 (HTTP)"
            };
            let wsub = if self.pending_web_toggle {
                "正在切换服务…".to_string()
            } else if ws.running {
                format!("用户 meridian · 密码 {}", ws.password)
            } else {
                "共享内置存储 · 明文传输，仅限可信 Wi-Fi".to_string()
            };
            c.draw_text(
                wtitle,
                pad + c.dp(20.0),
                y + c.dp(15.0),
                c.dp(15.5),
                if ws.running { pal.accent } else { pal.text_primary },
                true,
            );
            c.draw_text(
                &Self::truncate_with_ellipsis(c, &wsub, cw - c.dp(100.0), c.dp(12.0), false),
                pad + c.dp(20.0),
                y + c.dp(42.0),
                c.dp(12.0),
                pal.text_secondary,
                false,
            );
            if ws.running {
                let stats = format!("内置存储 · 上传 {} / 下载 {} · HTTP 明文", ws.uploads, ws.downloads);
                c.draw_text(&stats, pad + c.dp(20.0), y + c.dp(64.0), c.dp(11.5), pal.text_secondary, false);
            }
            self.draw_oneui_switch(c, pal, pad + cw - c.dp(20.0), y + wh * 0.5, ws.running);
            if self.wifi_selected_ssid.is_none() {
                self.hitboxes.push(HitBox {
                    x: pad,
                    y,
                    w: cw,
                    h: wh,
                    action: Action::ToggleWebServer,
                });
            }
            y += wh + c.dp(18.0);
        }

        // 3. Authentic One UI 9 "可用的网络" card (with smooth Pull-to-Refresh offset + floating white circular 4-dot spinner!)
        let ptr_px = c.dp(56.0) * self.wifi_ptr_pull.clamp(0.0, 1.0);
        if self.wifi_ptr_pull > 0.04 {
            let badge_r = c.dp(19.0);
            let bcx = screen_w * 0.5;
            let bcy = y + ptr_px * 0.5 - c.dp(4.0);
            let alpha = (self.wifi_ptr_pull * 1.4).clamp(0.0, 1.0);
            c.fill_circle(bcx, bcy + c.dp(2.0), badge_r + c.dp(1.5), Color::from_rgba8(0, 0, 0, (24.0 * alpha) as u8));
            let badge_bg = if pal.is_dark {
                Color::from_rgba8(44, 44, 52, (255.0 * alpha) as u8)
            } else {
                Color::from_rgba8(255, 255, 255, (255.0 * alpha) as u8)
            };
            c.fill_circle(bcx, bcy, badge_r, badge_bg);
            let spin_ang = if self.wifi_ptr_dragging {
                self.wifi_ptr_pull * std::f32::consts::TAU * 1.2
            } else {
                self.wifi_spin_phase
            };
            self.draw_samsung_4dot_spinner(c, bcx, bcy, spin_ang);
        }
        y += ptr_px;

        c.draw_text("可用的网络", pad + c.dp(18.0), y, c.dp(13.0), pal.text_muted, false);
        y += c.dp(24.0);

        let row_h = c.dp(58.0);
        let visible_nets: Vec<_> = nets
            .iter()
            .filter(|n| !(st.connected && n.ssid == st.ssid))
            .collect();
        let total_rows = visible_nets.len() + 1; // +1 for bottom green '+' rescan row
        c.fill_round_rect(pad, y, cw, row_h * total_rows as f32, r, pal.card);

        for (i, n) in visible_nets.iter().enumerate() {
            let ry = y + i as f32 * row_h;
            self.draw_oneui_wifi_icon(
                c,
                pad + c.dp(32.0),
                ry + row_h * 0.5,
                n.rssi,
                n.secured,
                pal.accent,
                pal.divider,
            );
            c.draw_text(
                &n.ssid,
                pad + c.dp(62.0),
                ry + c.dp(18.0),
                c.dp(16.5),
                pal.text_primary,
                false,
            );
            if self.wifi_selected_ssid.is_none() {
                self.hitboxes.push(HitBox {
                    x: pad,
                    y: ry,
                    w: cw,
                    h: row_h,
                    action: Action::WifiSelect(n.ssid.clone()),
                });
            }
        }

        // Bottom row inside the same white card: Samsung green '+' + 重新扫描
        let add_y = y + visible_nets.len() as f32 * row_h;
        let pcx = pad + c.dp(32.0);
        let pcy = add_y + row_h * 0.5;
        let arm = c.dp(7.0);
        let green = Color::from_rgba8(40, 184, 106, 255);
        c.stroke_line(pcx - arm, pcy, pcx + arm, pcy, c.dp(1.8), green);
        c.stroke_line(pcx, pcy - arm, pcx, pcy + arm, c.dp(1.8), green);
        let scan_row_lbl = if busy.is_some() { "正在扫描附近网络..." } else { "重新扫描网络" };
        c.draw_text(
            scan_row_lbl,
            pad + c.dp(62.0),
            add_y + c.dp(18.0),
            c.dp(16.5),
            pal.text_primary,
            false,
        );
        if self.wifi_selected_ssid.is_none() {
            self.hitboxes.push(HitBox {
                x: pad,
                y: add_y,
                w: cw,
                h: row_h,
                action: Action::WifiScan,
            });
        }
        y += row_h * total_rows as f32 + c.dp(20.0);

        self.finish_scroll_bounds(c, y);
        self.render_sub_header_overlay(c, pal, if self.is_hyperos() { "WLAN" } else { "Wi-Fi" });

        // Bottom-Docked Password Sheet + Unified Multi-Page Soft Keyboard Overlay
        if let Some(sel_ssid) = self.wifi_selected_ssid.clone() {
            // Dim background & prevent clicks from passing through to network list
            self.hitboxes.clear();
            c.fill_round_rect(0.0, 0.0, screen_w, screen_h, 0.0, Color::from_rgba8(0, 0, 0, 120));
            self.hitboxes.push(HitBox {
                x: 0.0,
                y: 0.0,
                w: screen_w,
                h: screen_h,
                action: Action::WifiCancelSelect,
            });

            let kb_top = render_soft_keyboard(
                c,
                pal,
                self.skin,
                &self.kb,
                "连接",
                &mut self.hitboxes,
                Action::WifiConnect,
            );

            // Password Sheet floating cleanly right above the bottom keyboard
            let sheet_h = c.dp(154.0);
            let sheet_y = kb_top - sheet_h - c.dp(10.0);
            self.fill_surface(c, pad, sheet_y, cw, sheet_h, c.dp(24.0), pal.card);
            self.hitboxes.push(HitBox {
                x: pad,
                y: sheet_y,
                w: cw,
                h: sheet_h,
                action: Action::Noop,
            });
            c.draw_text(
                &sel_ssid,
                pad + c.dp(20.0),
                sheet_y + c.dp(16.0),
                c.dp(16.5),
                pal.text_primary,
                true,
            );
            let box_y = sheet_y + c.dp(48.0);
            let box_h = c.dp(42.0);
            self.fill_surface(c, pad + c.dp(18.0), box_y, cw - c.dp(36.0), box_h, c.dp(12.0), pal.card_alt);
            let shown = if self.wifi_password.is_empty() {
                "输入密码".to_string()
            } else {
                format!("{}|", self.wifi_password)
            };
            c.draw_text(
                &shown,
                pad + c.dp(30.0),
                box_y + c.dp(11.5),
                c.dp(14.5),
                if self.wifi_password.is_empty() { pal.text_muted } else { pal.text_primary },
                false,
            );
            let btn_y = box_y + box_h + c.dp(12.0);
            let btn_h = c.dp(38.0);
            let half = (cw - c.dp(48.0)) * 0.5;
            let btn_r = if self.is_hyperos() { c.dp(14.0) } else { btn_h * 0.5 };
            self.fill_surface(c, pad + c.dp(18.0), btn_y, half, btn_h, btn_r, pal.card_alt);
            c.draw_text_centered("取消", pad + c.dp(18.0) + half * 0.5, btn_y + c.dp(9.5), c.dp(14.0), pal.text_primary, false);
            self.hitboxes.push(HitBox {
                x: pad + c.dp(18.0),
                y: btn_y,
                w: half,
                h: btn_h,
                action: Action::WifiCancelSelect,
            });
            let cx = pad + c.dp(30.0) + half;
            self.fill_surface(c, cx, btn_y, half, btn_h, btn_r, pal.accent);
            c.draw_text_centered("连接", cx + half * 0.5, btn_y + c.dp(9.5), c.dp(14.0), Color::WHITE, true);
            self.hitboxes.push(HitBox {
                x: cx,
                y: btn_y,
                w: half,
                h: btn_h,
                action: Action::WifiConnect,
            });
        }
    }

    fn render_img_picker(&mut self, c: &mut Canvas, pal: &Palette, pk: &ImgPickerState, backend: &dyn PlatformBackend) {
        let w = c.pixmap.width() as f32;
        let h = c.pixmap.height() as f32;
        self.hitboxes.clear();
        c.fill_round_rect(0.0, 0.0, w, h, 0.0, Color::from_rgba8(0, 0, 0, 145));
        self.hitboxes.push(HitBox { x: 0.0, y: 0.0, w, h, action: Action::ImgPickerCancel });

        let parts = self.c_flashable(backend);
        let is_ab = self.c_ab(backend).0;
        let sel_is_slotted = parts
            .iter()
            .find(|p| p.name == pk.selected_part)
            .map(|p| p.is_slotted)
            .unwrap_or(is_ab);
        let show_slots = is_ab && sel_is_slotted;

        let cw = (w - c.dp(28.0)).min(c.dp(500.0));
        let pad = (w - cw) * 0.5;
        let cols = 2usize;
        let rows = (parts.len().max(1) + 1) / cols;
        let btn_h = c.dp(40.0);
        let gap = c.dp(8.0);
        let slot_h = if show_slots { c.dp(68.0) } else { 0.0 };
        let sheet_h = (c.dp(146.0) + rows as f32 * (btn_h + gap) + slot_h).min(h - c.dp(80.0));
        let sy = h - sheet_h - c.dp(18.0);
        let r = c.dp(pal.card_radius_dp);

        self.fill_surface(c, pad, sy, cw, sheet_h, r, pal.card);
        self.hitboxes.push(HitBox { x: pad, y: sy, w: cw, h: sheet_h, action: Action::Noop });

        let fname = pk.path.file_name().unwrap_or_default().to_string_lossy();
        let short_name: String = fname.chars().take(28).collect();
        c.draw_text("选择刷入目标分区", pad + c.dp(20.0), sy + c.dp(18.0), c.dp(17.0), pal.text_primary, true);
        c.draw_text(&format!("镜像文件：{short_name}"), pad + c.dp(20.0), sy + c.dp(44.0), c.dp(12.0), pal.text_secondary, false);

        let bw = (cw - c.dp(40.0) - gap) * 0.5;
        let grid_y = sy + c.dp(70.0);
        for (i, p) in parts.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let bx = pad + c.dp(20.0) + col as f32 * (bw + gap);
            let by = grid_y + row as f32 * (btn_h + gap);
            let selected = pk.selected_part == p.name;
            let bg = if selected { pal.accent } else { pal.card_alt };
            let fg = if selected { Color::WHITE } else { pal.text_primary };
            self.fill_surface(c, bx, by, bw, btn_h, c.dp(12.0), bg);
            c.draw_text_centered(&p.name, bx + bw * 0.5, by + c.dp(12.0), c.dp(13.0), fg, selected);
            self.hitboxes.push(HitBox { x: bx, y: by, w: bw, h: btn_h, action: Action::ImgPickerSelectPart(p.name.clone()) });
        }

        let mut cur_y = grid_y + rows as f32 * (btn_h + gap) + c.dp(6.0);
        if show_slots {
            c.draw_text("A/B 目标槽位", pad + c.dp(20.0), cur_y, c.dp(12.2), pal.text_secondary, true);
            cur_y += c.dp(22.0);
            let slot_opts = [
                ("当前槽位", "current"),
                ("A 槽", "_a"),
                ("B 槽", "_b"),
                ("A+B 双槽", "both"),
            ];
            let sgap = c.dp(6.0);
            let sw = (cw - c.dp(40.0) - sgap * 3.0) / 4.0;
            let sh = c.dp(34.0);
            for (i, (lbl, val)) in slot_opts.iter().enumerate() {
                let sx = pad + c.dp(20.0) + i as f32 * (sw + sgap);
                let active = pk.slot_mode == *val;
                self.fill_surface(c, sx, cur_y, sw, sh, sh * 0.5, if active { pal.accent } else { pal.card_alt });
                c.draw_text_centered(lbl, sx + sw * 0.5, cur_y + c.dp(9.0), c.dp(11.2), if active { Color::WHITE } else { pal.text_primary }, active);
                self.hitboxes.push(HitBox { x: sx, y: cur_y, w: sw, h: sh, action: Action::ImgPickerSelectSlot((*val).into()) });
            }
        }

        let act_y = sy + sheet_h - c.dp(58.0);
        let act_h = c.dp(42.0);
        let half = (cw - c.dp(40.0) - gap) * 0.5;
        let ar = if self.is_hyperos() { c.dp(14.0) } else { act_h * 0.5 };
        self.fill_surface(c, pad + c.dp(20.0), act_y, half, act_h, ar, pal.card_alt);
        c.draw_text_centered("取消", pad + c.dp(20.0) + half * 0.5, act_y + c.dp(11.5), c.dp(14.5), pal.text_primary, false);
        self.hitboxes.push(HitBox { x: pad + c.dp(20.0), y: act_y, w: half, h: act_h, action: Action::ImgPickerCancel });

        let cx = pad + c.dp(20.0) + half + gap;
        self.fill_surface(c, cx, act_y, half, act_h, ar, pal.accent);
        c.draw_text_centered("下一步刷入", cx + half * 0.5, act_y + c.dp(11.5), c.dp(14.5), Color::WHITE, true);
        self.hitboxes.push(HitBox { x: cx, y: act_y, w: half, h: act_h, action: Action::ImgPickerConfirm });
    }

    fn render_restore_picker(&mut self, c: &mut Canvas, pal: &Palette, rp: &RestorePickerState) {
        let w = c.pixmap.width() as f32;
        let h = c.pixmap.height() as f32;
        self.hitboxes.clear();
        c.fill_round_rect(0.0, 0.0, w, h, 0.0, Color::from_rgba8(0, 0, 0, 145));
        self.hitboxes.push(HitBox { x: 0.0, y: 0.0, w, h, action: Action::RestorePickerCancel });

        let cw = (w - c.dp(28.0)).min(c.dp(500.0));
        let pad = (w - cw) * 0.5;
        let count = rp.snapshot.partitions.len().max(1);
        let row_h = c.dp(50.0).min((h - c.dp(210.0)) / count as f32);
        let list_h = count as f32 * row_h;
        let sheet_h = c.dp(150.0) + list_h;
        let sy = h - sheet_h - c.dp(18.0);
        let r = c.dp(pal.card_radius_dp);

        self.fill_surface(c, pad, sy, cw, sheet_h, r, pal.card);
        self.hitboxes.push(HitBox { x: pad, y: sy, w: cw, h: sheet_h, action: Action::Noop });

        let title = Self::truncate_with_ellipsis(c, &rp.snapshot.name, cw - c.dp(106.0), c.dp(16.5), true);
        c.draw_text(&title, pad + c.dp(20.0), sy + c.dp(18.0), c.dp(16.5), pal.text_primary, true);
        if rp.snapshot.has_sha256 {
            let bw = c.dp(66.0);
            let bx = pad + cw - bw - c.dp(18.0);
            let by = sy + c.dp(16.0);
            c.fill_round_rect(bx, by, bw, c.dp(22.0), c.dp(11.0), Color::from_rgba8(16, 185, 129, 36));
            c.draw_text_centered("SHA256", bx + bw * 0.5, by + c.dp(4.0), c.dp(10.8), Color::from_rgba8(16, 185, 129, 255), true);
        }
        c.draw_text("勾选需要恢复的分区（支持单分区恢复）", pad + c.dp(20.0), sy + c.dp(44.0), c.dp(12.0), pal.text_secondary, false);

        let list_y = sy + c.dp(70.0);
        for (i, (pname, size_mb)) in rp.snapshot.partitions.iter().enumerate() {
            let ry = list_y + i as f32 * row_h;
            if i > 0 {
                c.fill_round_rect(pad + c.dp(52.0), ry, cw - c.dp(72.0), 1.0, 0.0, pal.divider);
            }
            let checked = rp.selected_parts.iter().any(|s| s == pname);
            let cx = pad + c.dp(32.0);
            let cy = ry + row_h * 0.5;
            c.fill_circle(cx, cy, c.dp(11.0), if checked { pal.accent } else { pal.card_alt });
            if checked {
                c.stroke_line(cx - c.dp(4.2), cy + c.dp(0.5), cx - c.dp(1.0), cy + c.dp(3.5), c.dp(1.9), Color::WHITE);
                c.stroke_line(cx - c.dp(1.0), cy + c.dp(3.5), cx + c.dp(4.8), cy - c.dp(3.2), c.dp(1.9), Color::WHITE);
            }
            c.draw_text(if pname == "data" { "Data · 文件恢复" } else { pname }, pad + c.dp(54.0), cy - c.dp(10.0), c.dp(15.0), pal.text_primary, checked);
            c.draw_text_right(&format!("{size_mb} MB"), pad + cw - c.dp(20.0), cy - c.dp(8.5), c.dp(12.5), pal.text_secondary, false);
            self.hitboxes.push(HitBox {
                x: pad,
                y: ry,
                w: cw,
                h: row_h,
                action: Action::RestorePickerTogglePart(pname.clone()),
            });
        }

        let act_y = sy + sheet_h - c.dp(58.0);
        let act_h = c.dp(42.0);
        let gap = c.dp(10.0);
        let half = (cw - c.dp(40.0) - gap) * 0.5;
        let ar = if self.is_hyperos() { c.dp(14.0) } else { act_h * 0.5 };
        self.fill_surface(c, pad + c.dp(20.0), act_y, half, act_h, ar, pal.card_alt);
        c.draw_text_centered("取消", pad + c.dp(20.0) + half * 0.5, act_y + c.dp(11.5), c.dp(14.5), pal.text_primary, false);
        self.hitboxes.push(HitBox { x: pad + c.dp(20.0), y: act_y, w: half, h: act_h, action: Action::RestorePickerCancel });

        let has_sel = !rp.selected_parts.is_empty();
        let cx = pad + c.dp(20.0) + half + gap;
        self.fill_surface(c, cx, act_y, half, act_h, ar, if has_sel { pal.danger } else { pal.card_alt });
        c.draw_text_centered(
            &format!("恢复已选 ({})", rp.selected_parts.len()),
            cx + half * 0.5,
            act_y + c.dp(11.5),
            c.dp(14.5),
            if has_sel { Color::WHITE } else { pal.text_muted },
            true,
        );
        self.hitboxes.push(HitBox { x: cx, y: act_y, w: half, h: act_h, action: Action::RestorePickerConfirm });
    }

    fn render_text_input_modal(&mut self, c: &mut Canvas, pal: &Palette, modal: &TextInputModal) {
        let w = c.pixmap.width() as f32;
        let h = c.pixmap.height() as f32;
        self.hitboxes.clear();
        c.fill_round_rect(0.0, 0.0, w, h, 0.0, Color::from_rgba8(0, 0, 0, 140));
        self.hitboxes.push(HitBox { x: 0.0, y: 0.0, w, h, action: Action::CancelTextModal });

        let kb_top = render_soft_keyboard(
            c,
            pal,
            self.skin,
            &self.kb,
            "完成",
            &mut self.hitboxes,
            Action::SubmitTextModal,
        );

        let cw = (w - c.dp(28.0)).min(c.dp(500.0));
        let pad = (w - cw) * 0.5;
        let sub_lines = c.wrap_text(&modal.subtitle, cw - c.dp(40.0), c.dp(12.5), false);
        let sub_h = (sub_lines.len().max(1) as f32) * c.dp(17.5);
        let sheet_h = c.dp(142.0) + sub_h;
        let sheet_y = kb_top - sheet_h - c.dp(10.0);

        self.fill_surface(c, pad, sheet_y, cw, sheet_h, c.dp(24.0), pal.card);
        self.hitboxes.push(HitBox { x: pad, y: sheet_y, w: cw, h: sheet_h, action: Action::Noop });

        let title_col = if modal.destructive { pal.danger } else { pal.text_primary };
        c.draw_text(&modal.title, pad + c.dp(20.0), sheet_y + c.dp(16.0), c.dp(17.0), title_col, true);
        for (i, sl) in sub_lines.iter().enumerate() {
            c.draw_text(sl, pad + c.dp(20.0), sheet_y + c.dp(42.0) + i as f32 * c.dp(17.5), c.dp(12.5), pal.text_secondary, false);
        }

        let box_y = sheet_y + c.dp(48.0) + sub_h;
        let box_h = c.dp(42.0);
        self.fill_surface(c, pad + c.dp(18.0), box_y, cw - c.dp(36.0), box_h, c.dp(12.0), pal.card_alt);
        let shown = if modal.text.is_empty() {
            modal.placeholder.clone()
        } else {
            format!("{}|", modal.text)
        };
        c.draw_text(
            &shown,
            pad + c.dp(30.0),
            box_y + c.dp(11.5),
            c.dp(14.5),
            if modal.text.is_empty() { pal.text_muted } else { pal.text_primary },
            false,
        );

        let btn_y = box_y + box_h + c.dp(12.0);
        let btn_h = c.dp(38.0);
        let half = (cw - c.dp(48.0)) * 0.5;
        let btn_r = if self.is_hyperos() { c.dp(14.0) } else { btn_h * 0.5 };
        self.fill_surface(c, pad + c.dp(18.0), btn_y, half, btn_h, btn_r, pal.card_alt);
        c.draw_text_centered("取消", pad + c.dp(18.0) + half * 0.5, btn_y + c.dp(9.5), c.dp(14.0), pal.text_primary, false);
        self.hitboxes.push(HitBox { x: pad + c.dp(18.0), y: btn_y, w: half, h: btn_h, action: Action::CancelTextModal });

        let cx = pad + c.dp(30.0) + half;
        let confirm_ready = match modal.kind {
            TextModalKind::RestoreData(..) => modal.text.trim() == "restore",
            TextModalKind::FormatDataConfirm => modal.text.trim().eq_ignore_ascii_case("yes"),
            _ => !modal.text.trim().is_empty(),
        };
        let ok_bg = if !confirm_ready {
            pal.card_alt
        } else if modal.destructive {
            pal.danger
        } else {
            pal.accent
        };
        let ok_fg = if confirm_ready { Color::WHITE } else { pal.text_muted };
        self.fill_surface(c, cx, btn_y, half, btn_h, btn_r, ok_bg);
        c.draw_text_centered(&modal.confirm_label, cx + half * 0.5, btn_y + c.dp(9.5), c.dp(14.0), ok_fg, true);
        self.hitboxes.push(HitBox { x: cx, y: btn_y, w: half, h: btn_h, action: Action::SubmitTextModal });
    }

    fn render_info_dialog(&mut self, c: &mut Canvas, pal: &Palette, dlg: &InfoDialog) {
        let w = c.pixmap.width() as f32;
        let h = c.pixmap.height() as f32;
        self.hitboxes.clear();
        c.fill_round_rect(0.0, 0.0, w, h, 0.0, Color::from_rgba8(0, 0, 0, 140));
        self.hitboxes.push(HitBox { x: 0.0, y: 0.0, w, h, action: Action::CloseInfoDialog });

        let pad = c.dp(16.0);
        let cw = w - pad * 2.0;
        let max_val_w = cw - c.dp(40.0);
        let mut blocks: Vec<(String, Vec<String>)> = Vec::new();
        let mut body_h = 0.0f32;
        for (k, v) in &dlg.rows {
            let lines = c.wrap_text(v, max_val_w, c.dp(12.0), false);
            body_h += c.dp(22.0) + lines.len() as f32 * c.dp(17.0) + c.dp(10.0);
            blocks.push((k.clone(), lines));
        }

        let btn_h = c.dp(44.0);
        let sheet_h = c.dp(74.0) + body_h + btn_h + c.dp(20.0);
        let sy = h - sheet_h - c.dp(20.0);
        self.fill_surface(c, pad, sy, cw, sheet_h, c.dp(24.0), pal.card);
        self.hitboxes.push(HitBox { x: pad, y: sy, w: cw, h: sheet_h, action: Action::Noop });

        let short_t = Self::truncate_with_ellipsis(c, &dlg.title, max_val_w, c.dp(16.5), true);
        c.draw_text(&short_t, pad + c.dp(20.0), sy + c.dp(20.0), c.dp(16.5), pal.text_primary, true);
        let mut cy = sy + c.dp(54.0);
        for (k, lines) in blocks {
            c.draw_text(&k, pad + c.dp(20.0), cy, c.dp(12.2), pal.accent, true);
            cy += c.dp(20.0);
            for l in lines {
                c.draw_text(&l, pad + c.dp(20.0), cy, c.dp(12.0), pal.text_primary, false);
                cy += c.dp(17.0);
            }
            cy += c.dp(10.0);
        }

        let by = sy + sheet_h - btn_h - c.dp(16.0);
        let br = if self.is_hyperos() { c.dp(14.0) } else { btn_h * 0.5 };
        self.fill_surface(c, pad + c.dp(20.0), by, cw - c.dp(40.0), btn_h, br, pal.accent);
        c.draw_text_centered("关闭", pad + cw * 0.5, by + c.dp(12.5), c.dp(14.5), Color::WHITE, true);
        self.hitboxes.push(HitBox { x: pad + c.dp(20.0), y: by, w: cw - c.dp(40.0), h: btn_h, action: Action::CloseInfoDialog });
    }

    fn render_settings(&mut self, c: &mut Canvas, pal: &Palette, _info: &DeviceInfo) {
        let mut y = self.sub_content_y(c);
        let r = c.dp(pal.card_radius_dp);

        if self.is_hyperos() {
            // Authentic HyperOS / Miuix Settings Screen:
            // 1. Side-by-side sky-blue gradient Light/Dark preview cards directly on canvas
            // 2. Cool-slate SmallTitle headers outside flat zero-divider cards
            // 3. 31dp chunky capsule sliders with embedded white thumb + 50x30dp HyperOS switches
            let pad = c.dp(12.0);
            let cw = c.pixmap.width() as f32 - pad * 2.0;
            let section_col = if pal.is_dark {
                Color::from_rgba8(129, 136, 161, 255) // #8188A1 cool periwinkle-slate
            } else {
                Color::from_rgba8(122, 128, 148, 255)
            };

            let tile_gap = c.dp(14.0);
            let tile_w = (cw - tile_gap - c.dp(8.0)) * 0.5;
            let tile_h = tile_w * 0.94;
            let tx_l = pad + c.dp(4.0);
            let tx_r = tx_l + tile_w + tile_gap;
            let tile_r = c.dp(17.5);
            let grad_top = Color::from_rgba8(79, 117, 246, 255); // #4F75F6
            let grad_bot = Color::from_rgba8(113, 180, 249, 255); // #71B4F9

            for (tx, is_dark_tile, label, mode_val) in [
                (tx_l, false, "浅色模式", ColorMode::Light),
                (tx_r, true, "深色模式", ColorMode::Dark),
            ] {
                let active = pal.is_dark == is_dark_tile;
                if active {
                    // Detached outer HyperOS blue selection ring with crisp 3dp canvas gap
                    let ring_gap = c.dp(3.2);
                    c.stroke_squircle(
                        tx - ring_gap,
                        y - ring_gap,
                        tile_w + ring_gap * 2.0,
                        tile_h + ring_gap * 2.0,
                        tile_r + c.dp(3.0),
                        c.dp(2.4),
                        Color::from_rgba8(85, 137, 250, 255),
                    );
                }
                c.fill_squircle_vgrad(tx, y, tile_w, tile_h, tile_r, grad_top, grad_bot);

                // Delicate frosted translucent mini-card wireframes so the blue gradient glows softly through!
                let mini_pad = c.dp(13.0);
                let mw = tile_w - mini_pad * 2.0;
                let mc_bg = if is_dark_tile {
                    Color::from_rgba8(20, 38, 78, 86)
                } else {
                    Color::from_rgba8(255, 255, 255, 92)
                };
                let bar_c1 = if is_dark_tile {
                    Color::from_rgba8(210, 228, 255, 112)
                } else {
                    Color::from_rgba8(255, 255, 255, 160)
                };
                let bar_c2 = if is_dark_tile {
                    Color::from_rgba8(210, 228, 255, 58)
                } else {
                    Color::from_rgba8(255, 255, 255, 95)
                };

                let m1_y = y + c.dp(22.0);
                let m1_h = c.dp(44.0);
                c.fill_squircle(tx + mini_pad, m1_y, mw, m1_h, c.dp(9.0), mc_bg);
                c.fill_round_rect(tx + mini_pad + c.dp(10.0), m1_y + c.dp(12.0), mw * 0.46, c.dp(6.0), c.dp(3.0), bar_c1);
                c.fill_round_rect(tx + mini_pad + c.dp(10.0), m1_y + c.dp(25.0), mw * 0.72, c.dp(5.0), c.dp(2.5), bar_c2);

                let m2_y = m1_y + m1_h + c.dp(9.0);
                let m2_h = c.dp(44.0);
                c.fill_squircle(tx + mini_pad, m2_y, mw, m2_h, c.dp(9.0), mc_bg);
                c.fill_round_rect(tx + mini_pad + c.dp(10.0), m2_y + c.dp(12.0), mw * 0.54, c.dp(6.0), c.dp(3.0), bar_c1);
                c.fill_round_rect(tx + mini_pad + c.dp(10.0), m2_y + c.dp(25.0), mw * 0.36, c.dp(5.0), c.dp(2.5), bar_c2);

                let lbl_col = if active {
                    if pal.is_dark { Color::from_rgba8(103, 166, 255, 255) } else { pal.accent }
                } else {
                    pal.text_primary
                };
                c.draw_text_centered(label, tx + tile_w * 0.5, y + tile_h + c.dp(11.0), c.dp(14.5), lbl_col, false);
                self.hitboxes.push(HitBox {
                    x: tx - c.dp(4.0),
                    y: y - c.dp(4.0),
                    w: tile_w + c.dp(8.0),
                    h: tile_h + c.dp(36.0),
                    action: Action::SetColorMode(mode_val),
                });
            }
            y += tile_h + c.dp(46.0);

            // Section 1: 亮度 (Unified zero-divider card: capsule slider + 息屏时间)
            c.draw_text("亮度", pad + c.dp(14.0), y, c.dp(13.5), section_col, false);
            y += c.dp(22.0);
            let card1_h = c.dp(144.0);
            c.fill_squircle(pad, y, cw, card1_h, r, pal.card);
            let icon_gray = Color::from_rgba8(119, 119, 119, 255);
            draw_icon(c, IconKind::Sun, pad + c.dp(26.0), y + c.dp(26.0), c.dp(19.0), icon_gray);
            c.draw_text("屏幕亮度", pad + c.dp(46.0), y + c.dp(16.5), c.dp(16.2), pal.text_primary, false);

            let sl_x = pad + c.dp(16.0);
            let sl_w = cw - c.dp(32.0);
            let sl_h = c.dp(31.0);
            let bsl_y = y + c.dp(48.0);
            self.draw_hyperos_capsule_slider(c, pal, sl_x, bsl_y, sl_w, sl_h, self.brightness_pct);
            self.brightness_slider = Some(SliderRect { x: sl_x, y: bsl_y, w: sl_w, h: sl_h });

            let r_to_y = y + c.dp(90.0);
            let sub_h = c.dp(54.0);
            c.draw_text("息屏时间", pad + c.dp(16.0), r_to_y + c.dp(17.5), c.dp(16.2), pal.text_primary, false);
            c.draw_text_right(Self::timeout_label(self.screen_timeout_secs), pad + cw - c.dp(32.0), r_to_y + c.dp(18.5), c.dp(14.5), pal.text_secondary, false);
            draw_icon(c, IconKind::ChevronRight, pad + cw - c.dp(20.0), r_to_y + sub_h * 0.5, c.dp(14.0), pal.text_muted);
            self.hitboxes.push(HitBox { x: pad, y: r_to_y, w: cw, h: sub_h, action: Action::Navigate(Page::ScreenTimeout) });
            y += card1_h + c.dp(18.0);

            // Section 2: 振动 (Unified zero-divider card: capsule slider + 触摸振动 switch)
            c.draw_text("振动", pad + c.dp(14.0), y, c.dp(13.5), section_col, false);
            y += c.dp(22.0);
            let card2_h = c.dp(144.0);
            c.fill_squircle(pad, y, cw, card2_h, r, pal.card);
            draw_icon(c, IconKind::Vibrate, pad + c.dp(26.0), y + c.dp(26.0), c.dp(19.0), icon_gray);
            c.draw_text("振动强度", pad + c.dp(46.0), y + c.dp(16.5), c.dp(16.2), pal.text_primary, false);

            let hsl_y = y + c.dp(48.0);
            self.draw_hyperos_capsule_slider(c, pal, sl_x, hsl_y, sl_w, sl_h, self.haptic_pct);
            self.haptic_slider = Some(SliderRect { x: sl_x, y: hsl_y, w: sl_w, h: sl_h });

            let r_hb_y = y + c.dp(90.0);
            c.draw_text("触摸振动", pad + c.dp(16.0), r_hb_y + c.dp(17.5), c.dp(16.2), pal.text_primary, false);
            self.draw_oneui_switch(c, pal, pad + cw - c.dp(16.0), r_hb_y + sub_h * 0.5, self.haptic_enabled);
            self.hitboxes.push(HitBox { x: pad, y: r_hb_y, w: cw, h: sub_h, action: Action::ToggleHaptic });
            y += card2_h + c.dp(18.0);

            // Section 3: 通用 (Unified zero-divider card: 唤醒锁屏 + 时区)
            c.draw_text("通用", pad + c.dp(14.0), y, c.dp(13.5), section_col, false);
            y += c.dp(22.0);
            let card3_h = sub_h * 2.0;
            c.fill_squircle(pad, y, cw, card3_h, r, pal.card);

            c.draw_text("唤醒后锁定屏幕", pad + c.dp(16.0), y + c.dp(17.5), c.dp(16.2), pal.text_primary, false);
            self.draw_oneui_switch(c, pal, pad + cw - c.dp(16.0), y + sub_h * 0.5, self.lockscreen_enabled);
            self.hitboxes.push(HitBox { x: pad, y, w: cw, h: sub_h, action: Action::ToggleLockscreen });

            let tz_y = y + sub_h;
            c.draw_text("时区", pad + c.dp(16.0), tz_y + c.dp(17.5), c.dp(16.2), pal.text_primary, false);
            c.draw_text_right(&Self::timezone_short_label(self.tz_hours), pad + cw - c.dp(32.0), tz_y + c.dp(18.5), c.dp(14.5), pal.text_secondary, false);
            draw_icon(c, IconKind::ChevronRight, pad + cw - c.dp(20.0), tz_y + sub_h * 0.5, c.dp(14.0), pal.text_muted);
            self.hitboxes.push(HitBox { x: pad, y: tz_y, w: cw, h: sub_h, action: Action::Navigate(Page::Timezone) });

            self.finish_scroll_bounds(c, y + card3_h);
            self.render_sub_header_overlay(c, pal, "设置");
            return;
        }

        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;

        // Authentic Samsung One UI 9 Settings Card 1: 显示
        c.draw_text("显示", pad + c.dp(14.0), y, c.dp(12.5), pal.text_muted, true);
        y += c.dp(22.0);
        let row_h = c.dp(66.0);
        c.fill_round_rect(pad, y, cw, row_h * 3.0, r, pal.card);

        // Row 1: 深色模式 (native One UI 9 toggle switch)
        c.draw_text("深色模式", pad + c.dp(20.0), y + c.dp(23.0), c.dp(15.5), pal.text_primary, false);
        self.draw_oneui_switch(c, pal, pad + cw - c.dp(18.0), y + row_h * 0.5, pal.is_dark);
        self.hitboxes.push(HitBox { x: pad, y, w: cw, h: row_h, action: Action::ToggleColorMode });

        // Row 2: 屏幕自动熄灭 (opens authentic Samsung radio-button sub-page)
        let r2 = y + row_h;
        c.fill_round_rect(pad + c.dp(20.0), r2, cw - c.dp(40.0), 1.0, 0.0, pal.divider);
        c.draw_text("屏幕自动熄灭", pad + c.dp(20.0), r2 + c.dp(13.0), c.dp(15.5), pal.text_primary, false);
        c.draw_text(Self::timeout_label(self.screen_timeout_secs), pad + c.dp(20.0), r2 + c.dp(37.0), c.dp(12.5), pal.accent, false);
        draw_icon(c, IconKind::ChevronRight, pad + cw - c.dp(22.0), r2 + row_h * 0.5, c.dp(13.0), pal.text_muted);
        self.hitboxes.push(HitBox { x: pad, y: r2, w: cw, h: row_h, action: Action::Navigate(Page::ScreenTimeout) });

        // Row 3: 时区 (opens authentic Samsung radio-button sub-page)
        let r3 = y + row_h * 2.0;
        c.fill_round_rect(pad + c.dp(20.0), r3, cw - c.dp(40.0), 1.0, 0.0, pal.divider);
        c.draw_text("时区", pad + c.dp(20.0), r3 + c.dp(13.0), c.dp(15.5), pal.text_primary, false);
        c.draw_text(&Self::timezone_short_label(self.tz_hours), pad + c.dp(20.0), r3 + c.dp(37.0), c.dp(12.5), pal.accent, false);
        draw_icon(c, IconKind::ChevronRight, pad + cw - c.dp(22.0), r3 + row_h * 0.5, c.dp(13.0), pal.text_muted);
        self.hitboxes.push(HitBox { x: pad, y: r3, w: cw, h: row_h, action: Action::Navigate(Page::Timezone) });
        y += row_h * 3.0 + c.dp(18.0);

        // Authentic Samsung One UI 9 Settings Card 2: 锁定屏幕
        c.draw_text("锁定屏幕", pad + c.dp(14.0), y, c.dp(12.5), pal.text_muted, true);
        y += c.dp(22.0);
        c.fill_round_rect(pad, y, cw, row_h, r, pal.card);
        c.draw_text("唤醒后锁定屏幕", pad + c.dp(20.0), y + c.dp(23.0), c.dp(15.5), pal.text_primary, false);
        self.draw_oneui_switch(c, pal, pad + cw - c.dp(18.0), y + row_h * 0.5, self.lockscreen_enabled);
        self.hitboxes.push(HitBox { x: pad, y, w: cw, h: row_h, action: Action::ToggleLockscreen });

        self.finish_scroll_bounds(c, y + row_h);
        self.render_sub_header_overlay(c, pal, "设置");
    }

    fn render_screen_timeout(&mut self, c: &mut Canvas, pal: &Palette) {
        let y = self.sub_content_y(c);
        let is_hyper = self.is_hyperos();
        let pad = c.dp(if is_hyper { 12.0 } else { 16.0 });
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);
        let opts: &[(u64, &str)] = &[
            (30, "30 秒"),
            (60, "1 分钟"),
            (120, "2 分钟"),
            (300, "5 分钟"),
            (0, "常亮"),
        ];
        let row_h = c.dp(60.0);
        self.fill_surface(c, pad, y, cw, row_h * opts.len() as f32, r, pal.card);
        for (i, &(secs, label)) in opts.iter().enumerate() {
            let ry = y + i as f32 * row_h;
            let selected = self.screen_timeout_secs == secs;
            let cy = ry + row_h * 0.5;
            if is_hyper {
                if selected {
                    let tint = if pal.is_dark { Color::from_rgba8(38, 38, 40, 255) } else { Color::from_rgba8(242, 242, 242, 255) };
                    let rt = if i == 0 { r } else { 0.0 };
                    let rb = if i + 1 == opts.len() { r } else { 0.0 };
                    c.fill_card_row(pad, ry, cw, row_h, rt, rb, tint);
                }
                c.draw_text(label, pad + c.dp(16.0), ry + c.dp(20.0), c.dp(16.2), pal.text_primary, false);
                let cx = pad + cw - c.dp(28.0);
                if selected {
                    c.fill_circle(cx, cy, c.dp(13.0), Color::from_rgba8(85, 135, 248, 255));
                    draw_icon(c, IconKind::Check, cx, cy, c.dp(15.0), Color::WHITE);
                } else {
                    let ring = if pal.is_dark { Color::from_rgba8(62, 62, 66, 255) } else { Color::from_rgba8(227, 227, 227, 255) };
                    c.fill_circle(cx, cy, c.dp(12.2), ring);
                    c.fill_circle(cx, cy, c.dp(10.7), pal.card);
                }
            } else {
                if i > 0 {
                    c.fill_round_rect(pad + c.dp(56.0), ry, cw - c.dp(74.0), 1.0, 0.0, pal.divider);
                }
                let cx = pad + c.dp(30.0);
                if selected {
                    c.fill_circle(cx, cy, c.dp(10.5), pal.accent);
                    c.fill_circle(cx, cy, c.dp(4.2), Color::WHITE);
                } else {
                    c.fill_circle(cx, cy, c.dp(10.5), pal.text_muted);
                    c.fill_circle(cx, cy, c.dp(8.5), pal.card);
                }
                c.draw_text(label, pad + c.dp(56.0), ry + c.dp(20.5), c.dp(15.5), pal.text_primary, false);
            }
            self.hitboxes.push(HitBox {
                x: pad,
                y: ry,
                w: cw,
                h: row_h,
                action: Action::SetScreenTimeout(secs),
            });
        }
        let end_y = y + row_h * opts.len() as f32;
        if is_hyper {
            c.draw_text("无触摸操作达到设定时长后自动关闭屏幕。", pad + c.dp(14.0), end_y + c.dp(10.0), c.dp(12.5), pal.text_secondary, false);
        }
        self.finish_scroll_bounds(c, end_y + c.dp(24.0));
        self.render_sub_header_overlay(c, pal, if is_hyper { "息屏时间" } else { "屏幕自动熄灭" });
    }

    fn render_timezone(&mut self, c: &mut Canvas, pal: &Palette) {
        let y = self.sub_content_y(c);
        let is_hyper = self.is_hyperos();
        let pad = c.dp(if is_hyper { 12.0 } else { 16.0 });
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);
        let opts: &[(i32, &str, &str)] = &[
            (8, "中国标准时间", "北京、上海、香港、台北"),
            (9, "日本/韩国标准时间", "东京、首尔"),
            (7, "印度支那时间", "曼谷、河内、雅加达"),
            (10, "澳大利亚东部时间", "悉尼、墨尔本"),
            (4, "海湾标准时间", "迪拜、阿布扎比"),
            (1, "中欧时间", "巴黎、柏林、罗马"),
            (0, "格林尼治标准时间", "伦敦、世界协调时"),
            (-5, "美国东部时间", "纽约、多伦多"),
            (-8, "美国太平洋时间", "洛杉矶、温哥华"),
        ];
        let row_h = c.dp(if is_hyper { 62.0 } else { 66.0 });
        self.fill_surface(c, pad, y, cw, row_h * opts.len() as f32, r, pal.card);
        for (i, &(tz, title, cities)) in opts.iter().enumerate() {
            let ry = y + i as f32 * row_h;
            let selected = self.tz_hours == tz;
            let cy = ry + row_h * 0.5;
            if is_hyper {
                if selected {
                    let tint = if pal.is_dark { Color::from_rgba8(38, 38, 40, 255) } else { Color::from_rgba8(242, 242, 242, 255) };
                    let rt = if i == 0 { r } else { 0.0 };
                    let rb = if i + 1 == opts.len() { r } else { 0.0 };
                    c.fill_card_row(pad, ry, cw, row_h, rt, rb, tint);
                }
                c.draw_text(title, pad + c.dp(16.0), ry + c.dp(12.0), c.dp(16.0), pal.text_primary, false);
                c.draw_text(cities, pad + c.dp(16.0), ry + c.dp(36.0), c.dp(13.0), pal.text_secondary, false);
                let cx = pad + cw - c.dp(28.0);
                if selected {
                    c.fill_circle(cx, cy, c.dp(13.0), Color::from_rgba8(85, 135, 248, 255));
                    draw_icon(c, IconKind::Check, cx, cy, c.dp(15.0), Color::WHITE);
                } else {
                    let ring = if pal.is_dark { Color::from_rgba8(62, 62, 66, 255) } else { Color::from_rgba8(227, 227, 227, 255) };
                    c.fill_circle(cx, cy, c.dp(12.2), ring);
                    c.fill_circle(cx, cy, c.dp(10.7), pal.card);
                }
            } else {
                if i > 0 {
                    c.fill_round_rect(pad + c.dp(56.0), ry, cw - c.dp(74.0), 1.0, 0.0, pal.divider);
                }
                let cx = pad + c.dp(30.0);
                if selected {
                    c.fill_circle(cx, cy, c.dp(10.5), pal.accent);
                    c.fill_circle(cx, cy, c.dp(4.2), Color::WHITE);
                } else {
                    c.fill_circle(cx, cy, c.dp(10.5), pal.text_muted);
                    c.fill_circle(cx, cy, c.dp(8.5), pal.card);
                }
                let full_title = format!("UTC{tz:+} · {title}");
                c.draw_text(&full_title, pad + c.dp(56.0), ry + c.dp(13.0), c.dp(15.0), pal.text_primary, selected);
                c.draw_text(cities, pad + c.dp(56.0), ry + c.dp(37.0), c.dp(12.0), pal.text_secondary, false);
            }
            self.hitboxes.push(HitBox {
                x: pad,
                y: ry,
                w: cw,
                h: row_h,
                action: Action::SetTimezone(tz),
            });
        }
        let end_y = y + row_h * opts.len() as f32;
        if is_hyper {
            c.draw_text("状态栏和各页面中的时间按所选时区显示。", pad + c.dp(14.0), end_y + c.dp(10.0), c.dp(12.5), pal.text_secondary, false);
        }
        self.finish_scroll_bounds(c, end_y + c.dp(24.0));
        self.render_sub_header_overlay(c, pal, "时区");
    }

    fn render_modules(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend) {
        let mut y = self.sub_content_y(c);
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);
        let mods = self.c_modules(backend);

        if mods.is_empty() {
            self.fill_surface(c, pad, y, cw, c.dp(88.0), r, pal.card);
            c.draw_text("未检测到已安装模块", pad + c.dp(18.0), y + c.dp(20.0), c.dp(15.5), pal.text_primary, true);
            c.draw_text("扫描路径：/data/adb/modules（兼容 Magisk / KernelSU / APatch）", pad + c.dp(18.0), y + c.dp(46.0), c.dp(12.0), pal.text_secondary, false);
        } else {
            // Safe Mode Rescue Card (One-tap disable all modules to recover from bootloops)
            let enabled_cnt = mods.iter().filter(|m| m.enabled).count();
            let card_h = c.dp(98.0);
            self.fill_surface(c, pad, y, cw, card_h, r, pal.card);
            c.draw_text("防卡米急救 · 模块全局控制", pad + c.dp(18.0), y + c.dp(14.0), c.dp(14.5), pal.text_primary, true);
            c.draw_text_right(
                &format!("已启用 {enabled_cnt} / {}", mods.len()),
                pad + cw - c.dp(18.0),
                y + c.dp(15.5),
                c.dp(12.0),
                pal.text_secondary,
                false,
            );
            let btn_y = y + c.dp(46.0);
            let btn_h = c.dp(38.0);
            let gap = c.dp(10.0);
            let safe_w = (cw - c.dp(36.0) - gap) * 0.64;
            let en_w = (cw - c.dp(36.0) - gap) - safe_w;
            let br = if self.is_hyperos() { c.dp(12.0) } else { btn_h * 0.5 };

            self.fill_surface(c, pad + c.dp(18.0), btn_y, safe_w, btn_h, br, pal.danger);
            c.draw_text_centered("一键安全模式（全禁）", pad + c.dp(18.0) + safe_w * 0.5, btn_y + c.dp(10.5), c.dp(13.0), Color::WHITE, true);
            self.hitboxes.push(HitBox { x: pad + c.dp(18.0), y: btn_y, w: safe_w, h: btn_h, action: Action::ModulesSafeMode });

            let ex = pad + c.dp(18.0) + safe_w + gap;
            self.fill_surface(c, ex, btn_y, en_w, btn_h, br, pal.card_alt);
            c.draw_text_centered("全部启用", ex + en_w * 0.5, btn_y + c.dp(10.5), c.dp(13.0), pal.text_primary, true);
            self.hitboxes.push(HitBox { x: ex, y: btn_y, w: en_w, h: btn_h, action: Action::ModulesEnableAll });
            y += card_h + c.dp(14.0);

            let row_h = c.dp(74.0);
            self.fill_surface(c, pad, y, cw, row_h * mods.len() as f32, r, pal.card);
            for (i, m) in mods.iter().enumerate() {
                let ry = y + i as f32 * row_h;
                if i > 0 && !self.is_hyperos() {
                    c.fill_round_rect(pad + c.dp(18.0), ry, cw - c.dp(36.0), 1.0, 0.0, pal.divider);
                }
                let title = Self::truncate_with_ellipsis(c, &m.name, cw - c.dp(150.0), c.dp(15.0), true);
                let sub = format!("{} · {}", m.version, if m.pending_remove { "待卸载" } else if m.author.is_empty() { &m.id } else { &m.author });
                c.draw_text(&title, pad + c.dp(18.0), ry + c.dp(15.0), c.dp(15.0), pal.text_primary, true);
                c.draw_text(&sub, pad + c.dp(18.0), ry + c.dp(41.0), c.dp(12.0), pal.text_secondary, false);

                // Unified Switch for Enable/Disable
                let sw_right = pad + cw - c.dp(68.0);
                self.draw_oneui_switch(c, pal, sw_right, ry + row_h * 0.5, m.enabled);
                self.hitboxes.push(HitBox {
                    x: sw_right - c.dp(50.0),
                    y: ry + c.dp(10.0),
                    w: c.dp(54.0),
                    h: row_h - c.dp(20.0),
                    action: Action::ToggleModule(m.id.clone()),
                });

                // Compact circular trash / remove pill
                let rx = pad + cw - c.dp(54.0);
                let pill_h = c.dp(28.0);
                let py = ry + (row_h - pill_h) * 0.5;
                let rbg = if m.pending_remove { pal.danger } else { pal.card_alt };
                let rfg = if m.pending_remove { Color::WHITE } else { pal.danger };
                self.fill_surface(c, rx, py, c.dp(40.0), pill_h, pill_h * 0.5, rbg);
                c.draw_text_centered("删", rx + c.dp(20.0), py + c.dp(7.0), c.dp(11.5), rfg, true);
                self.hitboxes.push(HitBox { x: rx, y: py, w: c.dp(40.0), h: pill_h, action: Action::RemoveModule(m.id.clone()) });
            }
            y += row_h * mods.len() as f32 + c.dp(14.0);
            self.finish_scroll_bounds(c, y);
        }
        self.render_sub_header_overlay(c, pal, "模块管理");
    }

    fn render_backup(&mut self, c: &mut Canvas, pal: &Palette, backend: &dyn PlatformBackend) {
        let mut y = self.sub_content_y(c);
        let pad = c.dp(16.0);
        let cw = c.pixmap.width() as f32 - pad * 2.0;
        let r = c.dp(pal.card_radius_dp);

        // Section 0: Backup Options (gzip compression + USB-OTG destination)
        let opt_h = c.dp(60.0);
        self.fill_surface(c, pad, y, cw, opt_h * 2.0, r, pal.card);
        c.draw_text("启用 gzip 压缩", pad + c.dp(18.0), y + c.dp(11.0), c.dp(14.5), pal.text_primary, false);
        c.draw_text("所有备份均生成 SHA-256 校验值", pad + c.dp(18.0), y + c.dp(33.0), c.dp(11.5), pal.text_secondary, false);
        self.draw_oneui_switch(c, pal, pad + cw - c.dp(18.0), y + opt_h * 0.5, self.backup_compress);
        self.hitboxes.push(HitBox { x: pad, y, w: cw, h: opt_h, action: Action::ToggleBackupCompress });

        let oy2 = y + opt_h;
        if !self.is_hyperos() {
            c.fill_round_rect(pad + c.dp(18.0), oy2, cw - c.dp(36.0), 1.0, 0.0, pal.divider);
        }
        c.draw_text("备份到 USB-OTG 外接存储", pad + c.dp(18.0), oy2 + c.dp(11.0), c.dp(14.5), pal.text_primary, false);
        c.draw_text(
            if self.backup_to_otg { "当前目标：/usb_otg/Meridian/Backups" } else { "当前目标：/sdcard/Meridian/Backups" },
            pad + c.dp(18.0),
            oy2 + c.dp(33.0),
            c.dp(11.5),
            pal.text_secondary,
            false,
        );
        self.draw_oneui_switch(c, pal, pad + cw - c.dp(18.0), oy2 + opt_h * 0.5, self.backup_to_otg);
        self.hitboxes.push(HitBox { x: pad, y: oy2, w: cw, h: opt_h, action: Action::ToggleBackupToOtg });
        y += opt_h * 2.0 + c.dp(14.0);

        // Primary Create Backup button (opens custom backup name modal with unified keyboard)
        let btn_h = c.dp(50.0);
        let btn_r = if self.is_hyperos() { c.dp(16.0) } else { c.dp(25.0) };
        self.fill_surface(c, pad, y, cw, btn_h, btn_r, pal.accent);
        c.draw_text_centered(
            &format!("命名并开始备份已选分区 ({})", self.backup_selected.len()),
            pad + cw * 0.5,
            y + c.dp(15.0),
            c.dp(15.0),
            Color::WHITE,
            true,
        );
        self.hitboxes.push(HitBox { x: pad, y, w: cw, h: btn_h, action: Action::OpenBackupNameModal });
        y += btn_h + c.dp(14.0);

        // Section 1: Existing Backup Snapshots (moved up above partition list for faster restore/delete!)
        let snaps = self.c_backups(backend);
        c.draw_text("已有备份（点击选择恢复分区 · 右侧删除）", pad + c.dp(12.0), y, c.dp(12.5), pal.text_muted, true);
        y += c.dp(22.0);
        if snaps.is_empty() {
            self.fill_surface(c, pad, y, cw, c.dp(62.0), r, pal.card);
            c.draw_text("暂无本地备份快照（将保存在 /sdcard/Meridian/Backups）", pad + c.dp(18.0), y + c.dp(21.0), c.dp(12.2), pal.text_secondary, false);
            y += c.dp(76.0);
        } else {
            let sh = c.dp(66.0);
            self.fill_surface(c, pad, y, cw, sh * snaps.len() as f32, r, pal.card);
            for (i, s) in snaps.iter().enumerate() {
                let ry = y + i as f32 * sh;
                if i > 0 && !self.is_hyperos() {
                    c.fill_round_rect(pad + c.dp(18.0), ry, cw - c.dp(36.0), 1.0, 0.0, pal.divider);
                }
                let sname = Self::truncate_with_ellipsis(c, &s.name, cw - c.dp(92.0), c.dp(14.5), true);
                let ssum = Self::truncate_with_ellipsis(c, &s.summary, cw - c.dp(92.0), c.dp(11.8), false);
                c.draw_text(&sname, pad + c.dp(18.0), ry + c.dp(12.0), c.dp(14.5), pal.text_primary, true);
                c.draw_text(&ssum, pad + c.dp(18.0), ry + c.dp(36.0), c.dp(11.8), pal.text_secondary, false);
                self.hitboxes.push(HitBox {
                    x: pad,
                    y: ry,
                    w: cw - c.dp(56.0),
                    h: sh,
                    action: Action::OpenRestorePicker(s.clone()),
                });

                // Delete backup trash button on right
                let dx = pad + cw - c.dp(46.0);
                let dy = ry + (sh - c.dp(30.0)) * 0.5;
                self.fill_surface(c, dx, dy, c.dp(32.0), c.dp(30.0), c.dp(15.0), pal.card_alt);
                draw_icon(c, IconKind::Wipe, dx + c.dp(16.0), dy + c.dp(15.0), c.dp(13.5), pal.danger);
                self.hitboxes.push(HitBox {
                    x: dx - c.dp(6.0),
                    y: ry,
                    w: c.dp(52.0),
                    h: sh,
                    action: Action::DeleteBackup(s.path.clone()),
                });
            }
            y += sh * snaps.len() as f32 + c.dp(18.0);
        }

        // Section 2: Selectable Partitions to Backup
        let parts = self.c_backup_parts(backend);
        c.draw_text("选择要备份的分区", pad + c.dp(12.0), y, c.dp(12.5), pal.text_muted, true);
        y += c.dp(22.0);
        let row_h = c.dp(62.0);
        if !parts.is_empty() {
            self.fill_surface(c, pad, y, cw, row_h * parts.len() as f32, r, pal.card);
            for (i, p) in parts.iter().enumerate() {
                let ry = y + i as f32 * row_h;
                if i > 0 && !self.is_hyperos() {
                    c.fill_round_rect(pad + c.dp(18.0), ry, cw - c.dp(36.0), 1.0, 0.0, pal.divider);
                }
                let selected = self.backup_selected.iter().any(|s| s == &p.name);
                c.draw_text(&p.label, pad + c.dp(18.0), ry + c.dp(12.0), c.dp(15.0), pal.text_primary, false);
                let subtitle = if p.name == "data" {
                    "不含媒体和缓存 · 备份未加密".into()
                } else {
                    format!("{} · {} MB", p.name, p.size_mb)
                };
                c.draw_text(&subtitle, pad + c.dp(18.0), ry + c.dp(35.0), c.dp(12.0), pal.text_secondary, false);
                self.draw_oneui_switch(c, pal, pad + cw - c.dp(18.0), ry + row_h * 0.5, selected);
                self.hitboxes.push(HitBox { x: pad, y: ry, w: cw, h: row_h, action: Action::ToggleBackupPart(p.name.clone()) });
            }
            y += row_h * parts.len() as f32 + c.dp(24.0);
        }
        self.finish_scroll_bounds(c, y);
        self.render_sub_header_overlay(c, pal, "备份与恢复");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meridian_core::MockBackend;

    #[test]
    fn terminal_cd_pwd_history_and_tab_completion() {
        let mut app = App::default();
        let mut backend = MockBackend::default();
        app.page = Page::Terminal;

        // cd relative + parent + tilde
        app.exec_terminal_command("cd Download", &mut backend);
        assert_eq!(app.term_cwd, PathBuf::from("/sdcard/Download"));
        app.exec_terminal_command("cd ..", &mut backend);
        assert_eq!(app.term_cwd, PathBuf::from("/sdcard"));
        app.exec_terminal_command("cd /", &mut backend);
        assert_eq!(app.term_cwd, PathBuf::from("/"));
        app.exec_terminal_command("cd ~", &mut backend);
        assert_eq!(app.term_cwd, PathBuf::from("/sdcard"));

        // Tab completion on MockBackend entry `KernelSU_Next_v3.3.1.zip` and `Download/`
        app.term_input = "ls Ker".into();
        app.term_tab_complete(&backend);
        assert_eq!(app.term_input, "ls KernelSU_Next_v3.3.1.zip");

        app.term_input = "cd Dow".into();
        app.term_tab_complete(&backend);
        assert_eq!(app.term_input, "cd Download/");

        // History up/down navigation
        app.term_input = "echo first".into();
        app.execute_action(Action::TermExec, &mut backend);
        app.term_input = "echo second".into();
        app.execute_action(Action::TermExec, &mut backend);
        app.execute_action(Action::TermHistoryPrev, &mut backend);
        assert_eq!(app.term_input, "echo second");
        app.execute_action(Action::TermHistoryPrev, &mut backend);
        assert_eq!(app.term_input, "echo first");
        app.execute_action(Action::TermHistoryNext, &mut backend);
        assert_eq!(app.term_input, "echo second");
        app.execute_action(Action::TermHistoryNext, &mut backend);
        assert!(app.term_input.is_empty());
    }

    #[test]
    fn format_data_modal_requires_exact_yes() {
        let mut app = App::default();
        let mut backend = MockBackend::default();
        app.execute_action(Action::OpenFormatDataModal, &mut backend);
        assert!(app.text_modal.is_some());

        // Typing "no" must NOT close modal or wipe
        app.execute_action(Action::KbChar("n"), &mut backend);
        app.execute_action(Action::KbChar("o"), &mut backend);
        app.execute_action(Action::SubmitTextModal, &mut backend);
        assert!(app.text_modal.is_some());

        // Backspace + type "yes" must succeed and close modal
        app.execute_action(Action::KbBackspace, &mut backend);
        app.execute_action(Action::KbBackspace, &mut backend);
        app.execute_action(Action::KbChar("y"), &mut backend);
        app.execute_action(Action::KbChar("e"), &mut backend);
        app.execute_action(Action::KbChar("s"), &mut backend);
        app.execute_action(Action::SubmitTextModal, &mut backend);
        assert!(app.text_modal.is_none());
        assert!(app.toast.as_deref().unwrap_or("").contains("格式化 Data"));
    }

    #[test]
    fn file_manager_batch_copy_and_move() {
        let mut app = App::default();
        let mut backend = MockBackend::default();
        app.execute_action(Action::ToggleFileMultiSelect, &mut backend);
        app.execute_action(Action::ToggleFileChecked(PathBuf::from("/sdcard/a.zip")), &mut backend);
        app.execute_action(Action::ToggleFileChecked(PathBuf::from("/sdcard/b.zip")), &mut backend);
        app.execute_action(Action::CopyCheckedFiles, &mut backend);
        assert_eq!(app.file_clipboard.len(), 2);
        assert!(!app.file_clipboard_move);
        assert!(!app.file_multi_select);

        app.execute_action(Action::PasteFile, &mut backend);
        assert_eq!(app.file_clipboard.len(), 2); // Copy retains clipboard

        app.execute_action(Action::ToggleFileMultiSelect, &mut backend);
        app.execute_action(Action::ToggleFileChecked(PathBuf::from("/sdcard/a.zip")), &mut backend);
        app.execute_action(Action::MoveCheckedFiles, &mut backend);
        assert!(app.file_clipboard_move);
        app.execute_action(Action::PasteFile, &mut backend);
        assert!(app.file_clipboard.is_empty()); // Move clears clipboard after paste
    }

    #[test]
    fn p1_backup_custom_name_selective_restore_safemode_and_avb_patch() {
        let mut app = App::default();
        let mut backend = MockBackend::default();

        // 1. Custom backup name modal -> FlashConsole + pending_backup
        app.execute_action(Action::OpenBackupNameModal, &mut backend);
        let modal = app.text_modal.as_mut().expect("backup name modal should open");
        modal.text = "MyCustomBackup".into();
        app.execute_action(Action::SubmitTextModal, &mut backend);
        assert_eq!(app.page, Page::FlashConsole);
        let (parts, name) = app.pending_backup.take().expect("pending_backup set");
        assert_eq!(name, "MyCustomBackup");
        assert!(!parts.is_empty());

        // 2. Selective restore picker: uncheck one partition, confirm -> pending_restore
        let snaps = backend.list_backups();
        app.execute_action(Action::OpenRestorePicker(snaps[0].clone()), &mut backend);
        let orig_len = app.restore_picker.as_ref().unwrap().selected_parts.len();
        assert_eq!(orig_len, 4);
        app.execute_action(Action::RestorePickerTogglePart("efs".into()), &mut backend);
        assert_eq!(app.restore_picker.as_ref().unwrap().selected_parts.len(), 3);
        app.execute_action(Action::RestorePickerConfirm, &mut backend);
        let (_dir, sel) = app.pending_restore.take().expect("pending_restore set");
        assert_eq!(sel.len(), 3);
        assert!(!sel.iter().any(|s| s == "efs"));

        // 3. Module safe mode & AVB VBMeta flags patch
        app.execute_action(Action::ModulesSafeMode, &mut backend);
        assert!(app.toast.as_deref().unwrap_or("").contains("安全模式"));
        app.execute_action(Action::PatchVbmetaFlags(3), &mut backend);
        assert!(app.toast.as_deref().unwrap_or("").contains("0x03"));
    }

    #[test]
    fn switch_slot_queues_worker_without_post_flash_actions() {
        let mut app = App { page: Page::Reboot, async_jobs: true, ..App::default() };
        app.execute_action(Action::SwitchSlot("_b".into()), &mut MockBackend::default());
        assert_eq!(app.page, Page::FlashConsole);
        assert!(matches!(app.pending_job, Some(BgJob::SwitchSlot(ref slot)) if slot == "_b"));
        assert!(!app.flash_post_actions);
    }

    #[test]
    fn async_jobs_and_shell_never_block_ui_thread() {
        let mut app = App::default();
        let mut backend = MockBackend::default();
        app.async_jobs = true;
        app.async_shell = true;

        app.execute_action(Action::ComputeFileHash(PathBuf::from("/sdcard/recovery.img")), &mut backend);
        assert_eq!(app.page, Page::FlashConsole);
        assert!(matches!(app.pending_job, Some(BgJob::Hash(_))));
        assert!(!app.flash_post_actions);

        app.pending_job = None;
        app.execute_action(Action::FsckPartition("/cache".into()), &mut backend);
        assert!(matches!(app.pending_job, Some(BgJob::Fsck(_))));

        app.page = Page::Terminal;
        app.exec_terminal_command("logcat", &mut backend);
        assert!(app.term_running);
        assert_eq!(app.pending_term_cmd.as_ref().map(|(_, c)| c.as_str()), Some("logcat"));
        app.exec_terminal_command("ls", &mut backend);
        assert!(app.term_lines.last().unwrap().contains("^C"));
        app.execute_action(Action::TermInterrupt, &mut backend);
        assert!(app.term_interrupt_requested);
    }

    #[test]
    fn restore_data_requires_typed_confirmation() {
        let mut app = App { page: Page::Backup, async_jobs: true, ..App::default() };
        let mut b = MockBackend::default();
        let mut snap = b.list_backups().remove(0);
        snap.partitions = vec![("data".into(), 50)];
        app.execute_action(Action::OpenRestorePicker(snap.clone()), &mut b);
        app.execute_action(Action::RestorePickerConfirm, &mut b);
        assert!(app.pending_restore.is_none());
        app.text_modal.as_mut().unwrap().text = "yes".into();
        app.execute_action(Action::SubmitTextModal, &mut b);
        assert!(app.pending_restore.is_none());
        app.text_modal.as_mut().unwrap().text = "restore".into();
        app.execute_action(Action::SubmitTextModal, &mut b);
        assert_eq!(app.pending_restore, Some((snap.path, vec!["data".into()])));
        assert_eq!(app.page, Page::FlashConsole);
    }

    #[test]
    fn folder_actions_and_viewer_queue_background_work() {
        let mut b = MockBackend::default();
        let mut app = App { async_jobs: true, page: Page::Files, ..App::default() };
        let dir = PathBuf::from("/sdcard/Download");
        app.execute_action(Action::DirectoryActions(dir.clone()), &mut b);
        assert!(app.selected_directory);
        assert_eq!(app.file_selected.as_ref(), Some(&dir));
        app.execute_action(Action::Properties(dir.clone()), &mut b);
        assert_eq!(app.pending_inspect.take(), Some((dir.clone(), true)));
        app.execute_action(Action::CloseInfoDialog, &mut b);
        app.execute_action(Action::ViewTextFile(dir.join("test")), &mut b);
        assert_eq!(app.page, Page::TextViewer);
        assert_eq!(app.pending_inspect.take(), Some((dir.join("test"), false)));
        app.execute_action(Action::Back, &mut b);
        app.execute_action(Action::DeleteFile(dir.clone()), &mut b);
        assert!(matches!(app.pending_job, Some(BgJob::Delete(paths)) if paths == [dir]));
    }

    #[test]
    fn render_cache_reuses_dir_listing_until_invalidated() {
        let mut app = App::default();
        let backend = MockBackend::default();
        let a = app.c_sorted_dir(&backend);
        let b = app.c_sorted_dir(&backend);
        assert!(Rc::ptr_eq(&a, &b));
        assert!(a[0].is_dir); // directories sorted first
        app.invalidate_caches();
        let c = app.c_sorted_dir(&backend);
        assert!(!Rc::ptr_eq(&a, &c));
    }

    #[test]
    fn web_server_toggle_and_sync_recovery_slot_actions() {
        let mut b = MockBackend::default();
        let mut app = App { async_jobs: true, ..App::default() };

        app.execute_action(Action::ToggleWebServer, &mut b);
        assert!(app.pending_web_toggle);
        assert!(app.toast.is_none());

        app.execute_action(Action::SyncRecoveryToInactiveSlot, &mut b);
        assert_eq!(app.page, Page::FlashConsole);
        assert!(matches!(app.pending_job, Some(BgJob::SyncRecoverySlot)));

        assert!(app.c_super_layout(&b).is_some());
    }

    #[test]
    fn decrypt_pin_wrong_throttle_and_unlock() {
        let mut b = MockBackend::default();
        b.info.data_decrypted = false;
        b.fbe_override = Some(meridian_core::fbe::FbeState::LockedNeedsCredential(
            meridian_core::fbe::UnlockPrompt::default(),
        ));
        let mut app = App::default();
        app.sync_fbe_from_backend(&b);
        assert_eq!(app.page, Page::Decrypt);

        // Wrong PIN clears input, sets error & shake animation
        for d in ["0", "0", "0", "0"] {
            app.execute_action(Action::DecryptPinDigit(d), &mut b);
        }
        app.execute_action(Action::DecryptSubmit, &mut b);
        assert_eq!(app.page, Page::Decrypt);
        assert!(app.decrypt.input.is_empty());
        assert!(app.decrypt.error_msg.is_some());
        assert!(app.decrypt.shake_phase > 0.5);

        // Correct PIN (123456) unlocks and routes to Home
        for d in ["1", "2", "3", "4", "5", "6"] {
            app.execute_action(Action::DecryptPinDigit(d), &mut b);
        }
        app.execute_action(Action::DecryptSubmit, &mut b);
        assert_eq!(app.page, Page::Home);
        assert!(b.info.data_decrypted);
        assert!(app.decrypt.input.is_empty());
    }

    #[test]
    fn decrypt_pattern_bridges_collinear_nodes_and_unlocks() {
        let mut b = MockBackend::default();
        b.info.data_decrypted = false;
        b.mock_pattern = vec![0, 3, 6, 7]; // L-shape: top-left -> mid-left -> bottom-left -> bottom-mid
        let mut app = App { page: Page::Decrypt, ..App::default() };
        app.decrypt.mode = meridian_core::fbe::CredentialType::Pattern { grid_size: 3 };
        app.decrypt.pattern_grid_rect = Some((0.0, 0.0, 300.0, 300.0));

        // Drag directly from node 0 (50,50) to node 6 (50,250) -> must auto-bridge node 3!
        assert!(app.decrypt.hit_pattern_point(50.0, 50.0));
        assert!(app.decrypt.hit_pattern_point(50.0, 250.0));
        assert_eq!(app.decrypt.pattern_nodes, vec![0, 3, 6]);
        assert!(app.decrypt.hit_pattern_point(150.0, 250.0));
        assert_eq!(app.decrypt.pattern_nodes, vec![0, 3, 6, 7]);

        app.execute_action(Action::DecryptSubmit, &mut b);
        assert_eq!(app.page, Page::Home);
        assert!(b.info.data_decrypted);
    }

    #[test]
    fn decrypt_failure_and_navigation_reset_visibility() {
        let mut b = MockBackend::default();
        let mut app = App { page: Page::Decrypt, ..App::default() };
        app.decrypt.mode = meridian_core::fbe::CredentialType::Password;
        app.decrypt.input = "example".into();
        app.decrypt.show_plaintext = true;
        app.decrypt.verifying = true;
        app.apply_decrypt_result(meridian_core::fbe::UnlockResult::Error("服务断开".into()), &mut b);
        assert_eq!(app.decrypt.error_msg.as_deref(), Some("服务断开"));
        assert!(!app.decrypt.verifying && !app.decrypt.show_plaintext);
        assert!(app.decrypt.input.is_empty());
        for action in [Action::Back, Action::DecryptSkip, Action::Navigate(Page::Home)] {
            app.page = Page::Decrypt;
            app.decrypt.show_plaintext = true;
            app.decrypt.input = "example".into();
            app.execute_action(action, &mut b);
            assert!(app.decrypt.input.is_empty());
            assert!(!app.decrypt.show_plaintext);
        }
    }

    #[test]
    fn pending_decrypt_ignores_edits_and_late_result_preserves_console() {
        let mut b = MockBackend::default();
        let mut app = App { page: Page::Decrypt, ..App::default() };
        app.decrypt.verifying = true;
        app.execute_action(Action::KbChar("x"), &mut b);
        app.execute_action(Action::DecryptTogglePlaintext, &mut b);
        assert!(app.decrypt.input.is_empty() && !app.decrypt.show_plaintext);
        app.execute_action(Action::DecryptSkip, &mut b);
        app.page = Page::FlashConsole;
        app.page_stack.push(Page::Files);
        app.apply_decrypt_result(meridian_core::fbe::UnlockResult::Success, &mut b);
        assert_eq!(app.page, Page::FlashConsole);
        assert_eq!(app.page_stack, vec![Page::Files]);
        assert!(!app.decrypt.verifying);
    }

    #[test]
    fn decrypt_password_keyboard_and_skip_flow() {
        let mut b = MockBackend::default();
        b.info.data_decrypted = false;
        let mut app = App { page: Page::Decrypt, ..App::default() };
        app.execute_action(
            Action::DecryptSetMode(meridian_core::fbe::CredentialType::Password),
            &mut b,
        );
        for ch in ["m", "e", "r", "i", "d", "i", "a", "n"] {
            app.execute_action(Action::KbChar(ch), &mut b);
        }
        assert_eq!(app.decrypt.input, "meridian");
        app.execute_action(Action::DecryptSkip, &mut b);
        assert_eq!(app.page, Page::Home);
        assert!(app.decrypt.skipped);
        assert!(app.decrypt.input.is_empty());

        // Skipping keeps sync_fbe_from_backend from re-forcing Decrypt, while manual OpenDecryptPage still works
        app.sync_fbe_from_backend(&b);
        assert_eq!(app.page, Page::Home);
        app.execute_action(Action::OpenDecryptPage, &mut b);
        assert_eq!(app.page, Page::Decrypt);

        // Built-in terminal `fbe-diag` outputs FBE diagnostic summary without touching shell
        app.exec_terminal_command("fbe-diag", &mut b);
        assert!(app.term_lines.iter().any(|l| l.contains("FBE State")));
    }

    #[test]
    fn foldable_responsive_dp_scale_keeps_quick_panel_operable() {
        // Candybar phones stay bit-for-bit identical to width / 360.0
        assert!((dp_scale_for(1440.0, 3088.0) - 4.0).abs() < 1e-4);
        assert!((dp_scale_for(1080.0, 2316.0) - 3.0).abs() < 1e-4);
        assert!((dp_scale_for(968.0, 2376.0) - (968.0 / 360.0)).abs() < 1e-4);

        // Galaxy Z Fold6 unfolded (both 2160x1856 landscape and 1856x2160 portrait)
        // must clamp height >= 720dp so Quick Panel never clips sliders or traps user
        let s_land = dp_scale_for(2160.0, 1856.0);
        assert!((1856.0 / s_land - 720.0).abs() < 0.5);
        let s_port = dp_scale_for(1856.0, 2160.0);
        assert!((2160.0 / s_port - 720.0).abs() < 0.5);

        // Quick Panel height on Fold6 2160x1856 must fit well within screen height
        // leaving >= 25% dimmed dismiss area at bottom
        let sheet_h = (468.0 * s_land).min(1856.0 * 0.82);
        assert!(sheet_h < 1856.0 * 0.70, "Quick Panel sheet_h={sheet_h} too tall for Fold6");
    }
}
