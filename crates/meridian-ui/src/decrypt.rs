//! Brand-native FBEv2 Data Decryption UI (`Page::Decrypt`) supporting:
//! - Numeric PIN keypad (One UI 9 circular keys / HyperOS Squircle keys)
//! - N×N Pattern grid (3×3..6×6) with collinear node auto-bridging & live drag line
//! - Full Alphanumeric Password reusing `crate::keyboard::render_soft_keyboard`
//! - Hardware anti-brute-force throttling countdown + error shake animation

use crate::canvas::Canvas;
use crate::icons::{draw_icon, IconKind};
use crate::keyboard::render_soft_keyboard;
use crate::theme::{Palette, SkinStyle};
use crate::{Action, App, HitBox};
use meridian_core::fbe::{CredentialType, UnlockPrompt, UserCredential};
use std::time::{Duration, Instant};
use tiny_skia::Color;

#[derive(Clone)]
pub struct DecryptUiState {
    pub mode: CredentialType,
    pub input: String,
    pub show_plaintext: bool,
    pub pattern_nodes: Vec<u8>,
    pub pattern_dragging: bool,
    pub pattern_cursor: (f32, f32),
    pub pattern_grid_rect: Option<(f32, f32, f32, f32)>,
    pub summary: String,
    pub error_msg: Option<String>,
    pub failed_attempts: u32,
    pub throttle_until: Option<Instant>,
    pub shake_phase: f32,
    pub verifying: bool,
    pub verify_spin_phase: f32,
    pub skipped: bool,
}

impl Default for DecryptUiState {
    fn default() -> Self {
        Self {
            mode: CredentialType::Pin { expected_len: Some(6) },
            input: String::new(),
            show_plaintext: false,
            pattern_nodes: Vec::new(),
            pattern_dragging: false,
            pattern_cursor: (0.0, 0.0),
            pattern_grid_rect: None,
            summary: "FBEv2 · KeyMint / Weaver".into(),
            error_msg: None,
            failed_attempts: 0,
            throttle_until: None,
            shake_phase: 0.0,
            verifying: false,
            verify_spin_phase: 0.0,
            skipped: false,
        }
    }
}

impl DecryptUiState {
    pub fn apply_prompt(&mut self, prompt: &UnlockPrompt) {
        self.mode = match prompt.credential_type {
            CredentialType::None => CredentialType::Pin { expected_len: None },
            other => other,
        };
        if !prompt.encryption_summary.is_empty() {
            self.summary = prompt.encryption_summary.clone();
        }
        self.failed_attempts = prompt.failed_attempts;
        if prompt.throttle_remaining_ms > 0 {
            self.throttle_until =
                Some(Instant::now() + Duration::from_millis(prompt.throttle_remaining_ms));
        }
    }

    pub fn clear_secret(&mut self) {
        self.show_plaintext = false;
        // Overwrite string bytes before clearing to minimize memory residue
        unsafe {
            for b in self.input.as_bytes_mut() {
                std::ptr::write_volatile(b, 0);
            }
        }
        self.input.clear();
        for n in &mut self.pattern_nodes {
            *n = 0;
        }
        self.pattern_nodes.clear();
        self.pattern_dragging = false;
    }

    pub fn throttle_remaining_secs(&self) -> u64 {
        let Some(until) = self.throttle_until else {
            return 0;
        };
        let now = Instant::now();
        if until <= now {
            0
        } else {
            until.saturating_duration_since(now).as_secs() + 1
        }
    }

    pub fn is_throttled(&self) -> bool {
        self.throttle_remaining_secs() > 0
    }

    pub fn trigger_error(&mut self, msg: String, throttle_ms: u64) {
        self.error_msg = Some(msg);
        self.shake_phase = 1.0;
        if throttle_ms > 0 {
            self.throttle_until = Some(Instant::now() + Duration::from_millis(throttle_ms));
        }
        self.clear_secret();
    }

    pub fn build_credential(&self) -> Option<UserCredential> {
        match self.mode {
            CredentialType::None => Some(UserCredential::None),
            CredentialType::Pin { .. } => {
                if self.input.is_empty() {
                    None
                } else {
                    Some(UserCredential::Pin(self.input.clone()))
                }
            }
            CredentialType::Password => {
                if self.input.is_empty() {
                    None
                } else {
                    Some(UserCredential::Password(self.input.clone()))
                }
            }
            CredentialType::Pattern { grid_size } => {
                if self.pattern_nodes.len() < 4 {
                    None
                } else {
                    Some(UserCredential::Pattern {
                        nodes: self.pattern_nodes.clone(),
                        grid_size,
                    })
                }
            }
        }
    }

    /// Connect a pattern node at `(x, y)` inside `pattern_grid_rect`, automatically bridging
    /// any unvisited collinear midpoint node (matching Android `LockPatternView`).
    /// Returns `true` if a new node was appended.
    pub fn hit_pattern_point(&mut self, x: f32, y: f32) -> bool {
        let CredentialType::Pattern { grid_size } = self.mode else {
            return false;
        };
        let Some((gx, gy, gw, gh)) = self.pattern_grid_rect else {
            return false;
        };
        let n = grid_size.clamp(3, 6) as usize;
        let cell_w = gw / n as f32;
        let cell_h = gh / n as f32;
        let hit_r = cell_w.min(cell_h) * 0.36;

        let mut hit_node: Option<u8> = None;
        for row in 0..n {
            for col in 0..n {
                let cx = gx + (col as f32 + 0.5) * cell_w;
                let cy = gy + (row as f32 + 0.5) * cell_h;
                let dx = x - cx;
                let dy = y - cy;
                if dx * dx + dy * dy <= hit_r * hit_r {
                    hit_node = Some((row * n + col) as u8);
                    break;
                }
            }
            if hit_node.is_some() {
                break;
            }
        }
        let Some(node) = hit_node else {
            return false;
        };
        if self.pattern_nodes.contains(&node) {
            return false;
        }

        // Bridge collinear midpoint if jumping across an unvisited center node
        if let Some(&prev) = self.pattern_nodes.last() {
            let pr = (prev as usize / n) as isize;
            let pc = (prev as usize % n) as isize;
            let nr = (node as usize / n) as isize;
            let nc = (node as usize % n) as isize;
            let dr = nr - pr;
            let dc = nc - pc;
            let steps = gcd_isize(dr.abs(), dc.abs());
            if steps > 1 {
                let sr = dr / steps;
                let sc = dc / steps;
                for k in 1..steps {
                    let mr = (pr + sr * k) as usize;
                    let mc = (pc + sc * k) as usize;
                    let mid = (mr * n + mc) as u8;
                    if !self.pattern_nodes.contains(&mid) {
                        self.pattern_nodes.push(mid);
                    }
                }
            }
        }
        self.pattern_nodes.push(node);
        true
    }
}

fn gcd_isize(mut a: isize, mut b: isize) -> isize {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// Render `Page::Decrypt` in authentic One UI 9 or HyperOS visual styling.
pub fn render_decrypt(app: &mut App, c: &mut Canvas, pal: &Palette) {
    let w = c.pixmap.width() as f32;
    let h = c.pixmap.height() as f32;
    let is_hyper = app.skin == SkinStyle::HyperOs;
    app.decrypt.pattern_grid_rect = None;

    let shake_x = if app.decrypt.shake_phase > 0.005 {
        let p = app.decrypt.shake_phase;
        (p * std::f32::consts::TAU * 3.0).sin() * p * c.dp(12.0)
    } else {
        0.0
    };

    let fill_box = |c: &mut Canvas, x: f32, y: f32, bw: f32, bh: f32, r: f32, col: Color| {
        if is_hyper {
            c.fill_squircle(x, y, bw, bh, r, col);
        } else {
            c.fill_round_rect(x, y, bw, bh, r, col);
        }
    };

    // 1. Top emblem + title + encryption scheme pill
    let top_y = c.dp(if matches!(app.decrypt.mode, CredentialType::Password) {
        56.0
    } else {
        60.0
    });
    let emblem_r = c.dp(24.0);
    if is_hyper {
        c.fill_squircle(
            w * 0.5 - emblem_r,
            top_y,
            emblem_r * 2.0,
            emblem_r * 2.0,
            c.dp(14.0),
            pal.accent_soft,
        );
    } else {
        c.fill_circle(w * 0.5, top_y + emblem_r, emblem_r, pal.accent_soft);
    }
    draw_icon(
        c,
        IconKind::Lock,
        w * 0.5,
        top_y + emblem_r,
        c.dp(22.0),
        pal.accent,
    );

    let title_y = top_y + emblem_r * 2.0 + c.dp(14.0);
    c.draw_text_centered(
        "解锁 Data 加密存储",
        w * 0.5,
        title_y,
        c.dp(21.0),
        pal.text_primary,
        !is_hyper,
    );

    let pill_y = title_y + c.dp(30.0);
    let badge_text = &app.decrypt.summary;
    let badge_w = (c.measure_text(badge_text, c.dp(11.5), false) + c.dp(24.0)).min(w - c.dp(40.0));
    let badge_h = c.dp(24.0);
    fill_box(
        c,
        (w - badge_w) * 0.5,
        pill_y,
        badge_w,
        badge_h,
        badge_h * 0.5,
        pal.card,
    );
    c.draw_text_centered(
        badge_text,
        w * 0.5,
        pill_y + c.dp(5.5),
        c.dp(11.5),
        pal.text_secondary,
        false,
    );

    // 2. Credential Mode Selector Pills (PIN / 图案 / 密码)
    let seg_y = pill_y + badge_h + c.dp(14.0);
    let seg_w = c.dp(246.0);
    let seg_h = c.dp(34.0);
    let seg_x = (w - seg_w) * 0.5;
    fill_box(c, seg_x, seg_y, seg_w, seg_h, seg_h * 0.5, pal.card);

    let modes: [(&str, CredentialType); 3] = [
        ("PIN", CredentialType::Pin { expected_len: None }),
        ("图案", CredentialType::Pattern { grid_size: 3 }),
        ("密码", CredentialType::Password),
    ];
    let item_w = (seg_w - c.dp(6.0)) / 3.0;
    for (i, (label, target_mode)) in modes.into_iter().enumerate() {
        let active = std::mem::discriminant(&app.decrypt.mode) == std::mem::discriminant(&target_mode);
        let ix = seg_x + c.dp(3.0) + i as f32 * item_w;
        let iy = seg_y + c.dp(3.0);
        let ih = seg_h - c.dp(6.0);
        if active {
            fill_box(c, ix, iy, item_w, ih, ih * 0.5, pal.accent);
        }
        c.draw_text_centered(
            label,
            ix + item_w * 0.5,
            iy + c.dp(6.5),
            c.dp(12.5),
            if active { Color::WHITE } else { pal.text_secondary },
            active,
        );
        app.hitboxes.push(HitBox {
            x: ix,
            y: iy,
            w: item_w,
            h: ih,
            action: Action::DecryptSetMode(target_mode),
        });
    }

    // 3. Error / Hardware Throttle / Verifying status line
    let status_y = seg_y + seg_h + c.dp(14.0);
    let rem_secs = app.decrypt.throttle_remaining_secs();
    let disabled = rem_secs > 0 || app.decrypt.verifying;
    if app.decrypt.verifying {
        let banner_w = c.dp(200.0);
        let banner_h = c.dp(34.0);
        fill_box(
            c,
            (w - banner_w) * 0.5,
            status_y,
            banner_w,
            banner_h,
            banner_h * 0.5,
            pal.accent_soft,
        );
        // Animated 3-dot pulse indicator inside verifying pill
        let ph = app.decrypt.verify_spin_phase;
        let dot_base_x = (w - banner_w) * 0.5 + c.dp(22.0);
        let dot_y = status_y + banner_h * 0.5;
        for i in 0..3 {
            let s = ((ph - i as f32 * 0.7).sin() * 0.5 + 0.5).clamp(0.25, 1.0);
            let col = Color::from_rgba(
                pal.accent.red(),
                pal.accent.green(),
                pal.accent.blue(),
                s,
            )
            .unwrap_or(pal.accent);
            c.fill_circle(dot_base_x + i as f32 * c.dp(9.0), dot_y, c.dp(3.0), col);
        }
        c.draw_text(
            "正在验证凭据...",
            dot_base_x + c.dp(32.0),
            status_y + c.dp(9.5),
            c.dp(12.5),
            pal.accent,
            true,
        );
    } else if rem_secs > 0 {
        let banner_w = w - c.dp(48.0);
        let banner_h = c.dp(34.0);
        fill_box(
            c,
            c.dp(24.0),
            status_y,
            banner_w,
            banner_h,
            c.dp(12.0),
            Color::from_rgba8(239, 68, 68, if pal.is_dark { 46 } else { 28 }),
        );
        c.draw_text_centered(
            &format!("硬件防爆破冷却中 · 请等待 {rem_secs} 秒后重试"),
            w * 0.5,
            status_y + c.dp(9.5),
            c.dp(12.5),
            pal.danger,
            true,
        );
    } else if let Some(ref err) = app.decrypt.error_msg {
        c.draw_text_centered(
            err,
            w * 0.5 + shake_x,
            status_y + c.dp(8.0),
            c.dp(13.0),
            pal.danger,
            false,
        );
    } else {
        let hint = match app.decrypt.mode {
            CredentialType::Pin { .. } => "请输入系统锁屏数字密码 (PIN)",
            CredentialType::Pattern { grid_size } => {
                if grid_size == 3 {
                    "请绘制系统锁屏图案（至少 4 个点）"
                } else {
                    "请绘制自定义网格锁屏图案"
                }
            }
            CredentialType::Password => "请输入系统锁屏混合密码",
            CredentialType::None => "正在自动解锁...",
        };
        c.draw_text_centered(
            hint,
            w * 0.5,
            status_y + c.dp(8.0),
            c.dp(13.0),
            pal.text_secondary,
            false,
        );
    }

    // 4. Mode-specific input body
    let body_top = status_y + c.dp(42.0);
    match app.decrypt.mode {
        CredentialType::Pin { expected_len } => {
            render_pin_body(app, c, pal, is_hyper, body_top, shake_x, expected_len, disabled);
        }
        CredentialType::Pattern { grid_size } => {
            render_pattern_body(app, c, pal, is_hyper, body_top, shake_x, grid_size, disabled);
        }
        CredentialType::Password | CredentialType::None => {
            render_password_body(app, c, pal, is_hyper, body_top, shake_x, disabled);
        }
    }

    // 5. Bottom Skip button (PIN & Pattern views; Password view places Skip above keyboard)
    if !matches!(app.decrypt.mode, CredentialType::Password) {
        let skip_w = c.dp(196.0);
        let skip_h = c.dp(38.0);
        let skip_x = (w - skip_w) * 0.5;
        let skip_y = h - c.dp(54.0);
        c.draw_text_centered(
            "跳过（暂不解密 Data）",
            w * 0.5,
            skip_y + c.dp(10.0),
            c.dp(13.5),
            pal.text_secondary,
            false,
        );
        app.hitboxes.push(HitBox {
            x: skip_x,
            y: skip_y,
            w: skip_w,
            h: skip_h,
            action: Action::DecryptSkip,
        });
    }
}

fn render_pin_body(
    app: &mut App,
    c: &mut Canvas,
    pal: &Palette,
    is_hyper: bool,
    top_y: f32,
    shake_x: f32,
    expected_len: Option<u8>,
    throttled: bool,
) {
    let w = c.pixmap.width() as f32;
    let entered = app.decrypt.input.len();
    let dots = expected_len
        .map(|n| (n as usize).max(entered).clamp(4, 12))
        .unwrap_or_else(|| entered.clamp(4, 12));

    // PIN dot strip
    let dot_r = c.dp(6.5);
    let dot_gap = c.dp(18.0);
    let total_w = (dots.saturating_sub(1) as f32) * dot_gap;
    let start_x = (w - total_w) * 0.5 + shake_x;
    let dot_y = top_y + c.dp(14.0);
    for i in 0..dots {
        let cx = start_x + i as f32 * dot_gap;
        if i < entered {
            c.fill_circle(cx, dot_y, dot_r, pal.accent);
        } else {
            c.fill_circle(cx, dot_y, dot_r, pal.card_alt);
        }
    }

    // 3×4 Numeric Keypad
    let pad_y = top_y + c.dp(36.0);
    let key_d = c.dp(63.0);
    let hgap = c.dp(24.0);
    let vgap = c.dp(12.0);
    let grid_w = 3.0 * key_d + 2.0 * hgap;
    let gx = (w - grid_w) * 0.5;

    let keys: [(&str, Option<&'static str>); 12] = [
        ("1", Some("1")),
        ("2", Some("2")),
        ("3", Some("3")),
        ("4", Some("4")),
        ("5", Some("5")),
        ("6", Some("6")),
        ("7", Some("7")),
        ("8", Some("8")),
        ("9", Some("9")),
        ("清空", None),
        ("0", Some("0")),
        ("删除", None),
    ];

    for (idx, (label, digit)) in keys.into_iter().enumerate() {
        let row = idx / 3;
        let col = idx % 3;
        let kx = gx + col as f32 * (key_d + hgap);
        let ky = pad_y + row as f32 * (key_d + vgap);
        let bg = if digit.is_some() { pal.card } else { pal.card_alt };
        if is_hyper {
            c.fill_squircle(kx, ky, key_d, key_d, c.dp(22.0), bg);
        } else {
            c.fill_circle(kx + key_d * 0.5, ky + key_d * 0.5, key_d * 0.5, bg);
        }

        if let Some(d) = digit {
            c.draw_text_centered(
                label,
                kx + key_d * 0.5,
                ky + key_d * 0.5 - c.dp(13.0),
                c.dp(26.0),
                pal.text_primary,
                false,
            );
            if !throttled {
                app.hitboxes.push(HitBox {
                    x: kx,
                    y: ky,
                    w: key_d,
                    h: key_d,
                    action: Action::DecryptPinDigit(d),
                });
            }
        } else {
            c.draw_text_centered(
                label,
                kx + key_d * 0.5,
                ky + key_d * 0.5 - c.dp(7.5),
                c.dp(13.5),
                pal.text_secondary,
                true,
            );
            let act = if idx == 9 {
                Action::DecryptClear
            } else {
                Action::KbBackspace
            };
            app.hitboxes.push(HitBox {
                x: kx,
                y: ky,
                w: key_d,
                h: key_d,
                action: act,
            });
        }
    }

    // Submit CTA pill
    let btn_y = pad_y + 4.0 * key_d + 3.0 * vgap + c.dp(14.0);
    let btn_w = grid_w;
    let btn_h = c.dp(44.0);
    let can_submit = !throttled && entered >= 4;
    let btn_bg = if can_submit { pal.accent } else { pal.card_alt };
    let btn_fg = if can_submit { Color::WHITE } else { pal.text_muted };
    if is_hyper {
        c.fill_squircle(gx, btn_y, btn_w, btn_h, c.dp(16.0), btn_bg);
    } else {
        c.fill_round_rect(gx, btn_y, btn_w, btn_h, btn_h * 0.5, btn_bg);
    }
    c.draw_text_centered(
        if app.decrypt.verifying { "验证中…" } else if throttled { "冷却中..." } else { "确认解锁" },
        w * 0.5,
        btn_y + c.dp(13.0),
        c.dp(15.5),
        btn_fg,
        true,
    );
    if can_submit {
        app.hitboxes.push(HitBox {
            x: gx,
            y: btn_y,
            w: btn_w,
            h: btn_h,
            action: Action::DecryptSubmit,
        });
    }
}

fn render_pattern_body(
    app: &mut App,
    c: &mut Canvas,
    pal: &Palette,
    is_hyper: bool,
    top_y: f32,
    shake_x: f32,
    grid_size: u8,
    throttled: bool,
) {
    let w = c.pixmap.width() as f32;
    let n = grid_size.clamp(3, 6) as usize;
    let box_sz = (w - c.dp(64.0)).min(c.dp(296.0));
    let gx = (w - box_sz) * 0.5 + shake_x;
    let gy = top_y + c.dp(16.0);

    if is_hyper {
        c.fill_squircle(gx - c.dp(12.0), gy - c.dp(12.0), box_sz + c.dp(24.0), box_sz + c.dp(24.0), c.dp(24.0), pal.card);
    } else {
        c.fill_round_rect(gx - c.dp(12.0), gy - c.dp(12.0), box_sz + c.dp(24.0), box_sz + c.dp(24.0), c.dp(26.0), pal.card);
    }

    if !throttled {
        app.decrypt.pattern_grid_rect = Some((gx, gy, box_sz, box_sz));
    }

    let cell_w = box_sz / n as f32;
    let cell_h = box_sz / n as f32;
    let center_of = |node: u8| -> (f32, f32) {
        let r = (node as usize) / n;
        let col = (node as usize) % n;
        (
            gx + (col as f32 + 0.5) * cell_w,
            gy + (r as f32 + 0.5) * cell_h,
        )
    };

    // Draw connecting strokes between visited nodes
    let line_col = if app.decrypt.error_msg.is_some() && !app.decrypt.pattern_dragging {
        pal.danger
    } else {
        pal.accent
    };
    let stroke_w = c.dp(3.4);
    for pair in app.decrypt.pattern_nodes.windows(2) {
        let (x0, y0) = center_of(pair[0]);
        let (x1, y1) = center_of(pair[1]);
        c.stroke_line(x0, y0, x1, y1, stroke_w, line_col);
    }
    if app.decrypt.pattern_dragging {
        if let Some(&last) = app.decrypt.pattern_nodes.last() {
            let (x0, y0) = center_of(last);
            let (cx, cy) = app.decrypt.pattern_cursor;
            c.stroke_line(x0, y0, cx, cy, stroke_w * 0.85, pal.accent_soft);
        }
    }

    // Draw N×N dots
    let base_r = c.dp(if n <= 3 { 7.5 } else { 5.5 });
    let ring_r = c.dp(if n <= 3 { 20.0 } else { 14.0 });
    for idx in 0..(n * n) as u8 {
        let (cx, cy) = center_of(idx);
        let selected = app.decrypt.pattern_nodes.contains(&idx);
        if selected {
            c.fill_circle(cx, cy, ring_r, pal.accent_soft);
            c.fill_circle(cx, cy, base_r * 1.15, line_col);
        } else {
            c.fill_circle(cx, cy, base_r, pal.text_muted);
        }
    }

    // Grid size selector row (3x3 / 4x4 / 5x5) below card for custom ROM compatibility
    let gs_y = gy + box_sz + c.dp(26.0);
    let btn_w = c.dp(66.0);
    let btn_h = c.dp(30.0);
    let gap = c.dp(10.0);
    let total = 3.0 * btn_w + 2.0 * gap;
    let sx = (w - total) * 0.5;
    for (i, g) in [3u8, 4u8, 5u8].into_iter().enumerate() {
        let bx = sx + i as f32 * (btn_w + gap);
        let active = g == grid_size;
        let bg = if active { pal.accent_soft } else { pal.card };
        let fg = if active { pal.accent } else { pal.text_secondary };
        if is_hyper {
            c.fill_squircle(bx, gs_y, btn_w, btn_h, c.dp(10.0), bg);
        } else {
            c.fill_round_rect(bx, gs_y, btn_w, btn_h, btn_h * 0.5, bg);
        }
        c.draw_text_centered(
            &format!("{g}×{g}"),
            bx + btn_w * 0.5,
            gs_y + c.dp(7.5),
            c.dp(12.0),
            fg,
            active,
        );
        app.hitboxes.push(HitBox {
            x: bx,
            y: gs_y,
            w: btn_w,
            h: btn_h,
            action: Action::DecryptSetMode(CredentialType::Pattern { grid_size: g }),
        });
    }
}

fn render_password_body(
    app: &mut App,
    c: &mut Canvas,
    pal: &Palette,
    is_hyper: bool,
    top_y: f32,
    shake_x: f32,
    throttled: bool,
) {
    let w = c.pixmap.width() as f32;
    let kb_top = render_soft_keyboard(
        c,
        pal,
        app.skin,
        &app.kb,
        if app.decrypt.verifying { "验证中" } else if throttled { "冷却" } else { "解锁" },
        &mut app.hitboxes,
        if throttled {
            Action::Noop
        } else {
            Action::DecryptSubmit
        },
    );

    let pad = c.dp(20.0);
    let cw = w - pad * 2.0;
    let box_h = c.dp(50.0);
    let box_y = (top_y + c.dp(20.0)).min(kb_top - box_h - c.dp(58.0));

    if is_hyper {
        c.fill_squircle(pad + shake_x, box_y, cw, box_h, c.dp(16.0), pal.card);
    } else {
        c.fill_round_rect(pad + shake_x, box_y, cw, box_h, c.dp(18.0), pal.card);
    }

    let display = if app.decrypt.input.is_empty() {
        "输入系统锁屏密码".to_string()
    } else if app.decrypt.show_plaintext {
        format!("{}|", app.decrypt.input)
    } else {
        let bullets = "•".repeat(app.decrypt.input.chars().count().min(32));
        format!("{bullets}|")
    };
    c.draw_text(
        &display,
        pad + shake_x + c.dp(16.0),
        box_y + c.dp(15.0),
        c.dp(16.0),
        if app.decrypt.input.is_empty() {
            pal.text_muted
        } else {
            pal.text_primary
        },
        false,
    );

    // Plaintext visibility toggle pill on right edge of password box
    let vis_w = c.dp(54.0);
    let vis_h = c.dp(30.0);
    let vis_x = pad + shake_x + cw - vis_w - c.dp(10.0);
    let vis_y = box_y + (box_h - vis_h) * 0.5;
    if is_hyper {
        c.fill_squircle(vis_x, vis_y, vis_w, vis_h, c.dp(10.0), pal.card_alt);
    } else {
        c.fill_round_rect(vis_x, vis_y, vis_w, vis_h, vis_h * 0.5, pal.card_alt);
    }
    c.draw_text_centered(
        if app.decrypt.show_plaintext { "隐藏" } else { "显示" },
        vis_x + vis_w * 0.5,
        vis_y + c.dp(7.5),
        c.dp(12.0),
        pal.text_secondary,
        true,
    );
    app.hitboxes.push(HitBox {
        x: vis_x,
        y: vis_y,
        w: vis_w,
        h: vis_h,
        action: Action::DecryptTogglePlaintext,
    });

    // Skip link centered right above the soft keyboard
    let skip_y = box_y + box_h + c.dp(14.0);
    let skip_w = c.dp(190.0);
    let skip_h = c.dp(34.0);
    c.draw_text_centered(
        "跳过（暂不解密 Data）",
        w * 0.5,
        skip_y + c.dp(8.0),
        c.dp(13.0),
        pal.text_secondary,
        false,
    );
    app.hitboxes.push(HitBox {
        x: (w - skip_w) * 0.5,
        y: skip_y,
        w: skip_w,
        h: skip_h,
        action: Action::DecryptSkip,
    });
}
