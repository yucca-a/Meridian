//! Unified multi-page soft keyboard component shared across Terminal, Wi-Fi password,
//! File Rename, New Folder, and Format Data (`yes`) confirmation modals.
//!
//! Layers:
//! - Layer 0: Letters (lowercase + iOS 3-state Shift: off -> shift-once -> Caps Lock)
//! - Layer 1: Symbols 1 (`1-0` + `- / : ; ( ) $ & @ _` + punctuation)
//! - Layer 2: Symbols 2 (`[ ] { } # % ^ * + =` + `_ \ | ~ < > " ' ! ?`)

use crate::canvas::Canvas;
use crate::theme::{Palette, SkinStyle};
use crate::{Action, HitBox};
use std::time::{Duration, Instant};
use tiny_skia::Color;

#[derive(Debug, Clone)]
pub struct SoftKeyboardState {
    /// 0 = lowercase, 1 = shift once (auto-resets after 1 char), 2 = Caps Lock
    pub shift_mode: u8,
    pub shift_tap_at: Option<Instant>,
    /// 0 = letters, 1 = symbols page 1 (123), 2 = symbols page 2 (#+=)
    pub layer: u8,
}

impl Default for SoftKeyboardState {
    fn default() -> Self {
        Self {
            shift_mode: 0,
            shift_tap_at: None,
            layer: 0,
        }
    }
}

impl SoftKeyboardState {
    pub fn reset(&mut self) {
        self.shift_mode = 0;
        self.shift_tap_at = None;
        self.layer = 0;
    }

    /// Handle iOS-style 3-state Shift tap.
    pub fn tap_shift(&mut self) {
        self.tap_shift_at(Instant::now());
    }

    pub fn tap_shift_at(&mut self, now: Instant) {
        match self.shift_mode {
            0 => {
                self.shift_mode = 1;
                self.shift_tap_at = Some(now);
            }
            1 => {
                let is_double = self
                    .shift_tap_at
                    .map(|t| now.saturating_duration_since(t) <= Duration::from_millis(400))
                    .unwrap_or(false);
                if is_double {
                    self.shift_mode = 2; // Double-tap -> Caps Lock
                } else {
                    self.shift_mode = 0;
                }
                self.shift_tap_at = None;
            }
            _ => {
                self.shift_mode = 0;
                self.shift_tap_at = None;
            }
        }
    }

    /// Toggle between Letters (0) and Symbols 1 (1).
    pub fn toggle_symbols_main(&mut self) {
        if self.layer == 0 {
            self.layer = 1;
        } else {
            self.layer = 0;
        }
    }

    /// Toggle between Symbols 1 (1) and Symbols 2 (2).
    pub fn toggle_symbols_page(&mut self) {
        self.layer = if self.layer == 1 { 2 } else { 1 };
    }

    /// Called after inserting a character; clears one-shot Shift on letter layer.
    pub fn on_char_inserted(&mut self) {
        if self.layer == 0 && self.shift_mode == 1 {
            self.shift_mode = 0;
            self.shift_tap_at = None;
        }
    }
}

/// Height in pixels required by the docked 4-row soft keyboard (excluding optional accessory bar).
pub fn keyboard_height_px(c: &Canvas) -> f32 {
    let key_h = c.dp(42.0);
    let gap = c.dp(5.0);
    let pad_top = c.dp(10.0);
    let pad_bot = c.dp(20.0);
    pad_top + 4.0 * key_h + 3.0 * gap + pad_bot
}

/// Render the unified multi-page soft keyboard docked at `kb_top` to bottom of screen.
/// Returns the `kb_top` coordinate so callers can anchor input sheets/consoles directly above it.
pub fn render_soft_keyboard(
    c: &mut Canvas,
    pal: &Palette,
    skin: SkinStyle,
    state: &SoftKeyboardState,
    action_label: &str,
    hitboxes: &mut Vec<HitBox>,
    on_submit: Action,
) -> f32 {
    let screen_w = c.pixmap.width() as f32;
    let screen_h = c.pixmap.height() as f32;
    let is_hyper = skin == SkinStyle::HyperOs;
    let key_h = c.dp(42.0);
    let gap = c.dp(5.0);
    let kb_pad_x = c.dp(6.0);
    let kb_pad_top = c.dp(10.0);
    let kb_h = keyboard_height_px(c);
    let kb_top = screen_h - kb_h;

    let kb_bg = if pal.is_dark {
        Color::from_rgba8(24, 24, 28, 255)
    } else {
        Color::from_rgba8(226, 228, 234, 255)
    };
    let key_bg = if pal.is_dark {
        Color::from_rgba8(54, 54, 62, 255)
    } else {
        Color::WHITE
    };
    let key_fn_bg = if pal.is_dark {
        Color::from_rgba8(38, 38, 44, 255)
    } else {
        Color::from_rgba8(198, 202, 212, 255)
    };
    let key_r = c.dp(if is_hyper { 9.0 } else { 8.0 });

    let fill_key = |c: &mut Canvas, x: f32, y: f32, w: f32, h: f32, r: f32, col: Color| {
        if is_hyper {
            c.fill_squircle(x, y, w, h, r, col);
        } else {
            c.fill_round_rect(x, y, w, h, r, col);
        }
    };

    // Panel background flush to screen bottom
    fill_key(c, 0.0, kb_top, screen_w, kb_h + c.dp(18.0), c.dp(18.0), kb_bg);
    hitboxes.push(HitBox {
        x: 0.0,
        y: kb_top,
        w: screen_w,
        h: kb_h,
        action: Action::Noop,
    });

    let upper = state.shift_mode > 0;
    let (row0, row1, row2, row1_inset): (&[&'static str], &[&'static str], &[&'static str], f32) =
        match state.layer {
            1 => (
                &["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"],
                &["-", "/", ":", ";", "(", ")", "$", "&", "@", "_"],
                &["SYM2", ".", ",", "?", "!", "'", "\"", "*", "+", "DEL"],
                0.0,
            ),
            2 => (
                &["[", "]", "{", "}", "#", "%", "^", "*", "+", "="],
                &["_", "\\", "|", "~", "<", ">", "\"", "'", "!", "?"],
                &["SYM1", ".", ",", ":", ";", "/", "-", "@", "$", "DEL"],
                0.0,
            ),
            _ => {
                if upper {
                    (
                        &["Q", "W", "E", "R", "T", "Y", "U", "I", "O", "P"],
                        &["A", "S", "D", "F", "G", "H", "J", "K", "L"],
                        &["SHF", "Z", "X", "C", "V", "B", "N", "M", "DEL"],
                        c.dp(16.0),
                    )
                } else {
                    (
                        &["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"],
                        &["a", "s", "d", "f", "g", "h", "j", "k", "l"],
                        &["SHF", "z", "x", "c", "v", "b", "n", "m", "DEL"],
                        c.dp(16.0),
                    )
                }
            }
        };

    let kb_w = (screen_w - kb_pad_x * 2.0).min(c.dp(620.0));
    let kb_left = (screen_w - kb_w) * 0.5;
    let rows: [(&[&'static str], f32); 3] = [(row0, 0.0), (row1, row1_inset), (row2, 0.0)];

    for (r_idx, (row, inset)) in rows.iter().enumerate() {
        let ky = kb_top + kb_pad_top + r_idx as f32 * (key_h + gap);
        let rw = kb_w - inset * 2.0;
        let kw = (rw - gap * (row.len() as f32 - 1.0)) / row.len() as f32;
        for (c_idx, &key) in row.iter().enumerate() {
            let kx = kb_left + inset + c_idx as f32 * (kw + gap);
            match key {
                "DEL" => {
                    fill_key(c, kx, ky, kw, key_h, key_r, key_fn_bg);
                    draw_backspace_glyph(c, kx + kw * 0.5, ky + key_h * 0.5, pal.text_primary);
                    hitboxes.push(HitBox {
                        x: kx,
                        y: ky,
                        w: kw,
                        h: key_h,
                        action: Action::KbBackspace,
                    });
                }
                "SHF" => {
                    let active = state.shift_mode > 0;
                    let bg = if active { pal.accent } else { key_fn_bg };
                    let fg = if active { Color::WHITE } else { pal.text_primary };
                    fill_key(c, kx, ky, kw, key_h, key_r, bg);
                    let cx = kx + kw * 0.5;
                    let cy = ky + key_h * 0.5 - c.dp(1.0);
                    let st = c.dp(1.8);
                    c.stroke_line(cx, cy - c.dp(6.5), cx - c.dp(6.0), cy + c.dp(0.5), st, fg);
                    c.stroke_line(cx, cy - c.dp(6.5), cx + c.dp(6.0), cy + c.dp(0.5), st, fg);
                    c.stroke_line(cx, cy - c.dp(5.5), cx, cy + c.dp(5.5), st, fg);
                    if state.shift_mode == 2 {
                        c.stroke_line(
                            cx - c.dp(5.5),
                            cy + c.dp(8.5),
                            cx + c.dp(5.5),
                            cy + c.dp(8.5),
                            st,
                            fg,
                        );
                    }
                    hitboxes.push(HitBox {
                        x: kx,
                        y: ky,
                        w: kw,
                        h: key_h,
                        action: Action::KbShift,
                    });
                }
                "SYM2" => {
                    fill_key(c, kx, ky, kw, key_h, key_r, key_fn_bg);
                    c.draw_text_centered(
                        "#+=",
                        kx + kw * 0.5,
                        ky + c.dp(13.0),
                        c.dp(11.5),
                        pal.text_primary,
                        true,
                    );
                    hitboxes.push(HitBox {
                        x: kx,
                        y: ky,
                        w: kw,
                        h: key_h,
                        action: Action::KbToggleSymPage,
                    });
                }
                "SYM1" => {
                    fill_key(c, kx, ky, kw, key_h, key_r, key_fn_bg);
                    c.draw_text_centered(
                        "123",
                        kx + kw * 0.5,
                        ky + c.dp(13.0),
                        c.dp(11.5),
                        pal.text_primary,
                        true,
                    );
                    hitboxes.push(HitBox {
                        x: kx,
                        y: ky,
                        w: kw,
                        h: key_h,
                        action: Action::KbToggleSymPage,
                    });
                }
                _ => {
                    fill_key(c, kx, ky, kw, key_h, key_r, key_bg);
                    c.draw_text_centered(
                        key,
                        kx + kw * 0.5,
                        ky + c.dp(11.5),
                        c.dp(15.5),
                        pal.text_primary,
                        false,
                    );
                    hitboxes.push(HitBox {
                        x: kx,
                        y: ky,
                        w: kw,
                        h: key_h,
                        action: Action::KbChar(key),
                    });
                }
            }
        }
    }

    // Row 3: [123/ABC]  [   空格   ]  [./_]  [ Submit ]
    let r3_y = kb_top + kb_pad_top + 3.0 * (key_h + gap);
    let sym_w = kb_w * 0.19;
    let aux_w = kb_w * 0.12;
    let go_w = kb_w * 0.22;
    let sp_w = kb_w - sym_w - aux_w - go_w - gap * 3.0;

    let x0 = kb_left;
    fill_key(c, x0, r3_y, sym_w, key_h, key_r, key_fn_bg);
    c.draw_text_centered(
        if state.layer == 0 { "123" } else { "ABC" },
        x0 + sym_w * 0.5,
        r3_y + c.dp(12.0),
        c.dp(13.5),
        pal.text_primary,
        true,
    );
    hitboxes.push(HitBox {
        x: x0,
        y: r3_y,
        w: sym_w,
        h: key_h,
        action: Action::KbToggleSymMain,
    });

    let x1 = x0 + sym_w + gap;
    fill_key(c, x1, r3_y, sp_w, key_h, key_r, key_bg);
    c.draw_text_centered(
        "空格",
        x1 + sp_w * 0.5,
        r3_y + c.dp(12.0),
        c.dp(13.0),
        pal.text_secondary,
        false,
    );
    hitboxes.push(HitBox {
        x: x1,
        y: r3_y,
        w: sp_w,
        h: key_h,
        action: Action::KbChar(" "),
    });

    let aux_char: &'static str = match state.layer {
        0 => ".",
        1 => "_",
        _ => "/",
    };
    let x2 = x1 + sp_w + gap;
    fill_key(c, x2, r3_y, aux_w, key_h, key_r, key_bg);
    c.draw_text_centered(
        aux_char,
        x2 + aux_w * 0.5,
        r3_y + c.dp(11.0),
        c.dp(15.5),
        pal.text_primary,
        true,
    );
    hitboxes.push(HitBox {
        x: x2,
        y: r3_y,
        w: aux_w,
        h: key_h,
        action: Action::KbChar(aux_char),
    });

    let x3 = x2 + aux_w + gap;
    fill_key(c, x3, r3_y, go_w, key_h, key_r, pal.accent);
    c.draw_text_centered(
        action_label,
        x3 + go_w * 0.5,
        r3_y + c.dp(12.0),
        c.dp(13.5),
        Color::WHITE,
        true,
    );
    hitboxes.push(HitBox {
        x: x3,
        y: r3_y,
        w: go_w,
        h: key_h,
        action: on_submit,
    });

    kb_top
}

fn draw_backspace_glyph(c: &mut Canvas, cx: f32, cy: f32, col: Color) {
    let hw = c.dp(7.5);
    let hh = c.dp(5.2);
    let st = c.dp(1.6);
    c.stroke_line(cx - hw, cy, cx - hw * 0.35, cy - hh, st, col);
    c.stroke_line(cx - hw * 0.35, cy - hh, cx + hw, cy - hh, st, col);
    c.stroke_line(cx + hw, cy - hh, cx + hw, cy + hh, st, col);
    c.stroke_line(cx + hw, cy + hh, cx - hw * 0.35, cy + hh, st, col);
    c.stroke_line(cx - hw * 0.35, cy + hh, cx - hw, cy, st, col);
    let xoff = c.dp(2.3);
    let xcx = cx + c.dp(1.8);
    c.stroke_line(xcx - xoff, cy - xoff, xcx + xoff, cy + xoff, st, col);
    c.stroke_line(xcx + xoff, cy - xoff, xcx - xoff, cy + xoff, st, col);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ios_three_state_shift_and_symbol_layers() {
        let mut kb = SoftKeyboardState::default();
        let t0 = Instant::now();
        assert_eq!(kb.shift_mode, 0);

        // Single tap -> Shift once
        kb.tap_shift_at(t0);
        assert_eq!(kb.shift_mode, 1);
        // Typing 1 char resets Shift once -> lowercase
        kb.on_char_inserted();
        assert_eq!(kb.shift_mode, 0);

        // Double tap within 400ms -> Caps Lock (persists across typed chars)
        kb.tap_shift_at(t0);
        kb.tap_shift_at(t0 + Duration::from_millis(180));
        assert_eq!(kb.shift_mode, 2);
        kb.on_char_inserted();
        assert_eq!(kb.shift_mode, 2);

        // Next tap turns Caps Lock off
        kb.tap_shift_at(t0 + Duration::from_millis(600));
        assert_eq!(kb.shift_mode, 0);

        // Layer transitions: 0 -> 1 -> 2 -> 1 -> 0
        kb.toggle_symbols_main();
        assert_eq!(kb.layer, 1);
        kb.toggle_symbols_page();
        assert_eq!(kb.layer, 2);
        kb.toggle_symbols_page();
        assert_eq!(kb.layer, 1);
        kb.toggle_symbols_main();
        assert_eq!(kb.layer, 0);
    }
}
