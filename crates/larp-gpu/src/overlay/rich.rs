//! Crisp proportional TrueType (`Segoe UI`) 3-column AAA settings menu renderer
//! using native Windows GDI DIBSection (zero external crates, zero GPU shader cost).
//!
//! Layout mirrors a modern PC game settings screen (left vertical category sidebar,
//! center spaced settings rows with hairline dividers & toggle switches, right detail
//! & metadata pane, top live telemetry header, bottom keycap footer), with zero
//! branding and our MISTY dark-indigo + periwinkle-violet (`#8A7CFF`) palette.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;

use super::{Band, Panel, Picture, Tone};

/// One category in the left vertical sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RichCategory {
    pub name: String,
    pub subtitle: String,
    pub active: bool,
}

/// One setting row in the center list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RichRow {
    pub label: String,
    pub value: String,
    pub selected: bool,
    pub locked: bool,
    pub modified: bool,
    /// True while the user is previewing an unconfirmed change with Left/Right (awaiting Enter).
    pub pending: bool,
    /// When `Some(on)`, draws a sleek rounded toggle switch pill instead of `< value >`.
    pub toggle: Option<bool>,
}

/// Apply-mode badge tone in the right detail pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyKind {
    Live,
    NextStart,
    Locked,
}

/// Complete state of the 3-column F10 settings screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RichMenu {
    pub fps: String,
    pub ms: String,
    pub vram: String,
    pub pipeline_left: String,
    pub pipeline_mid: String,
    pub pipeline_right: String,
    pub categories: Vec<RichCategory>,
    pub section_title: String,
    pub section_subtitle: String,
    pub counter: String,
    pub rows: Vec<RichRow>,
    pub detail_title: String,
    pub detail_about: String,
    pub detail_in_use: String,
    pub detail_default: String,
    pub detail_status: String,
    pub detail_apply: String,
    pub detail_apply_kind: ApplyKind,
}

const BASE_W: u32 = 1180;
const BASE_H: u32 = 688;

/// Computes the best crisp scale for `RichMenu` on a backbuffer of `(out_w, out_h)`.
pub(super) fn menu_scale(out_w: u32, out_h: u32) -> Option<f32> {
    for &s in &[2.0_f32, 1.75, 1.5, 1.25, 1.0, 0.85] {
        let w = (BASE_W as f32 * s).round() as u32;
        let h = (BASE_H as f32 * s).round() as u32;
        if w <= out_w.saturating_sub(32) && h <= out_h.saturating_sub(32) {
            return Some(s);
        }
    }
    None
}

// ---- MISTY Dark-Indigo + Periwinkle-Violet (#8A7CFF) Palette ----
const BG_MAIN: [u8; 3] = [17, 17, 23];
const BG_HEADER: [u8; 3] = [15, 15, 21];
const BG_SIDEBAR: [u8; 3] = [20, 20, 27];
const BG_RIGHT: [u8; 3] = [19, 19, 26];
const BG_FOOTER: [u8; 3] = [14, 14, 20];
const BG_SELECTED: [u8; 3] = [33, 31, 52];
const BG_KEYCAP: [u8; 3] = [30, 30, 42];
const BORDER_OUTER: [u8; 3] = [44, 44, 62];
const DIVIDER: [u8; 3] = [36, 36, 50];
const ROW_LINE: [u8; 3] = [29, 29, 41];

const ACCENT: [u8; 3] = [138, 124, 255]; // #8A7CFF periwinkle-violet
const MINT: [u8; 3] = [110, 231, 160];
const AMBER: [u8; 3] = [242, 174, 88];
const CORAL: [u8; 3] = [242, 108, 108];

const TXT_WHITE: [u8; 3] = [246, 246, 252];
const TXT_MAIN: [u8; 3] = [214, 216, 228];
const TXT_MUTED: [u8; 3] = [136, 138, 158];

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct GdiSize {
    cx: i32,
    cy: i32,
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(
        hdc: *mut c_void,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    #[allow(clippy::too_many_arguments)]
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, count: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, count: i32, size: *mut GdiSize) -> i32;
    fn GdiFlush() -> i32;
}

const TRANSPARENT: i32 = 1;
const CLEARTYPE_QUALITY: u32 = 5;
const FW_NORMAL: i32 = 400;
const FW_SEMIBOLD: i32 = 600;
const FW_BOLD: i32 = 700;

fn colorref(rgb: [u8; 3]) -> u32 {
    u32::from(rgb[0]) | (u32::from(rgb[1]) << 8) | (u32::from(rgb[2]) << 16)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

struct Canvas {
    w: u32,
    h: u32,
    dc: *mut c_void,
    bmp: *mut c_void,
    old_bmp: *mut c_void,
    bits: *mut u8,
    fonts: HashMap<(i32, i32), *mut c_void>,
}

thread_local! {
    static CACHED_CANVAS: RefCell<Option<Canvas>> = const { RefCell::new(None) };
}

impl Canvas {
    fn new(w: u32, h: u32) -> Option<Self> {
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                width: w as i32,
                height: -(h as i32), // top-down BGRA
                planes: 1,
                bit_count: 32,
                compression: 0,
                size_image: 0,
                x_pels_per_meter: 0,
                y_pels_per_meter: 0,
                clr_used: 0,
                clr_important: 0,
            },
            colors: [0],
        };
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut raw_bits: *mut c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(dc, &info, 0, &mut raw_bits, std::ptr::null_mut(), 0);
            if bmp.is_null() || raw_bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old_bmp = SelectObject(dc, bmp);
            SetBkMode(dc, TRANSPARENT);
            Some(Self {
                w,
                h,
                dc,
                bmp,
                old_bmp,
                bits: raw_bits.cast(),
                fonts: HashMap::new(),
            })
        }
    }

    /// Reuses a thread-local GDI DC, DIBSection, and font table when `(w, h)` matches,
    /// eliminating per-refresh Win32 GDI object creation/destruction overhead.
    fn with_cached(w: u32, h: u32, draw: impl FnOnce(&mut Canvas)) -> Picture {
        CACHED_CANVAS.with(|cell| {
            let mut slot = cell.borrow_mut();
            let needs_new = slot.as_ref().is_none_or(|c| c.w != w || c.h != h);
            if needs_new {
                *slot = Canvas::new(w, h);
            }
            let Some(c) = slot.as_mut() else {
                return Picture {
                    width: 1,
                    height: 1,
                    pixels: vec![BG_MAIN],
                };
            };
            draw(c);
            c.snapshot()
        })
    }

    fn make_font(&mut self, px_h: i32, weight: i32) -> *mut c_void {
        let key = (px_h.max(8), weight);
        if let Some(&f) = self.fonts.get(&key) {
            return f;
        }
        let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let f = unsafe {
            CreateFontW(
                -key.0,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                1,
                0,
                0,
                CLEARTYPE_QUALITY,
                0,
                face.as_ptr(),
            )
        };
        if !f.is_null() {
            self.fonts.insert(key, f);
        }
        f
    }

    #[inline]
    fn put_px(&mut self, x: i32, y: i32, rgb: [u8; 3]) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let off = ((y as u32 * self.w + x as u32) * 4) as usize;
        unsafe {
            *self.bits.add(off) = rgb[2];
            *self.bits.add(off + 1) = rgb[1];
            *self.bits.add(off + 2) = rgb[0];
            *self.bits.add(off + 3) = 255;
        }
    }

    fn fill_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, rgb: [u8; 3]) {
        let x0 = x0.max(0).min(self.w as i32);
        let x1 = x1.max(0).min(self.w as i32);
        let y0 = y0.max(0).min(self.h as i32);
        let y1 = y1.max(0).min(self.h as i32);
        for y in y0..y1 {
            for x in x0..x1 {
                self.put_px(x, y, rgb);
            }
        }
    }

    fn stroke_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, t: i32, rgb: [u8; 3]) {
        let t = t.max(1);
        self.fill_rect(x0, y0, x1, y0 + t, rgb);
        self.fill_rect(x0, y1 - t, x1, y1, rgb);
        self.fill_rect(x0, y0, x0 + t, y1, rgb);
        self.fill_rect(x1 - t, y0, x1, y1, rgb);
    }

    fn fill_rounded(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, r: i32, rgb: [u8; 3]) {
        let r = r.min((x1 - x0) / 2).min((y1 - y0) / 2).max(0);
        let r2 = r * r;
        for y in y0..y1 {
            for x in x0..x1 {
                let dx = if x < x0 + r {
                    x0 + r - x
                } else if x >= x1 - r {
                    x - (x1 - r - 1)
                } else {
                    0
                };
                let dy = if y < y0 + r {
                    y0 + r - y
                } else if y >= y1 - r {
                    y - (y1 - r - 1)
                } else {
                    0
                };
                if dx * dx + dy * dy <= r2 {
                    self.put_px(x, y, rgb);
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: i32, cy: i32, r: i32, rgb: [u8; 3]) {
        let r2 = r * r;
        for y in (cy - r)..=(cy + r) {
            for x in (cx - r)..=(cx + r) {
                let dx = x - cx;
                let dy = y - cy;
                if dx * dx + dy * dy <= r2 {
                    self.put_px(x, y, rgb);
                }
            }
        }
    }

    fn measure(&self, font: *mut c_void, text: &str) -> (i32, i32) {
        if text.is_empty() {
            return (0, 0);
        }
        let u16s = wide(text);
        let mut sz = GdiSize { cx: 0, cy: 0 };
        unsafe {
            let old = SelectObject(self.dc, font);
            GetTextExtentPoint32W(self.dc, u16s.as_ptr(), u16s.len() as i32, &mut sz);
            SelectObject(self.dc, old);
        }
        (sz.cx, sz.cy)
    }

    fn draw_text(&mut self, font: *mut c_void, x: i32, y: i32, text: &str, rgb: [u8; 3]) {
        if text.is_empty() {
            return;
        }
        let u16s = wide(text);
        unsafe {
            let old = SelectObject(self.dc, font);
            SetTextColor(self.dc, colorref(rgb));
            TextOutW(self.dc, x, y, u16s.as_ptr(), u16s.len() as i32);
            SelectObject(self.dc, old);
        }
    }

    fn wrap_text(&self, font: *mut c_void, text: &str, max_w: i32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut cur = String::new();
        for word in text.split_whitespace() {
            let candidate = if cur.is_empty() {
                word.to_owned()
            } else {
                format!("{cur} {word}")
            };
            if self.measure(font, &candidate).0 <= max_w || cur.is_empty() {
                cur = candidate;
            } else {
                lines.push(cur);
                cur = word.to_owned();
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
        lines
    }

    fn snapshot(&self) -> Picture {
        unsafe { GdiFlush() };
        let count = (self.w * self.h) as usize;
        let mut pixels = vec![[0u8; 3]; count];
        for (i, px) in pixels.iter_mut().enumerate() {
            let off = i * 4;
            unsafe {
                let b = *self.bits.add(off);
                let g = *self.bits.add(off + 1);
                let r = *self.bits.add(off + 2);
                *px = [r, g, b];
            }
        }
        Picture {
            width: self.w,
            height: self.h,
            pixels,
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_bmp);
            for &f in self.fonts.values() {
                DeleteObject(f);
            }
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

/// Renders `menu` at `scale` into a crisp proportional `Segoe UI` `Picture`.
pub(super) fn raster(menu: &RichMenu, scale: f32) -> Picture {
    let s = |v: i32| ((v as f32) * scale).round() as i32;
    let w = s(BASE_W as i32).max(1) as u32;
    let h = s(BASE_H as i32).max(1) as u32;
    Canvas::with_cached(w, h, |c| {

    let f_title = c.make_font(s(22), FW_BOLD);
    let f_sec = c.make_font(s(22), FW_SEMIBOLD);
    let f_detail_h = c.make_font(s(19), FW_SEMIBOLD);
    let f_row = c.make_font(s(15), FW_NORMAL);
    let f_row_b = c.make_font(s(15), FW_SEMIBOLD);
    let f_body = c.make_font(s(14), FW_NORMAL);
    let f_small = c.make_font(s(12), FW_NORMAL);
    let f_small_b = c.make_font(s(12), FW_SEMIBOLD);

    let one = s(1).max(1);
    let bar_w = s(3).max(2);
    let header_h = s(72);
    let footer_h = s(44);
    let left_w = s(226);
    let right_x = w as i32 - s(374);
    let body_top = header_h;
    let body_bot = h as i32 - footer_h;

    // 1. Base column backgrounds
    c.fill_rect(0, 0, w as i32, h as i32, BG_MAIN);
    c.fill_rect(0, 0, w as i32, header_h, BG_HEADER);
    c.fill_rect(0, body_top, left_w, body_bot, BG_SIDEBAR);
    c.fill_rect(right_x, body_top, w as i32, body_bot, BG_RIGHT);
    c.fill_rect(0, body_bot, w as i32, h as i32, BG_FOOTER);

    // 2. Crisp borders & column dividers
    c.stroke_rect(0, 0, w as i32, h as i32, one, BORDER_OUTER);
    c.fill_rect(one, one, w as i32 - one, one + s(2).max(2), ACCENT); // top accent bar
    c.fill_rect(0, header_h - one, w as i32, header_h, DIVIDER);
    c.fill_rect(left_w, body_top, left_w + one, body_bot, DIVIDER);
    c.fill_rect(right_x, body_top, right_x + one, body_bot, DIVIDER);
    c.fill_rect(0, body_bot, w as i32, body_bot + one, DIVIDER);

    // 3. Top Header Bar (zero branding — clean "SETTINGS" + live telemetry right)
    c.draw_text(f_title, s(26), s(16), "SETTINGS", TXT_WHITE);
    c.draw_text(f_small, s(26), s(44), "Display, upscaling, controls & cheats", TXT_MUTED);

    // Top-right live telemetry line 1: FPS / ms / VRAM
    let pad_r = w as i32 - s(24);
    let vram_val_w = c.measure(f_row_b, &menu.vram).0;
    let vram_lbl_w = c.measure(f_small, "VRAM ").0;
    let ms_val_w = c.measure(f_row_b, &menu.ms).0;
    let ms_lbl_w = c.measure(f_small, "ms ").0;
    let fps_val_w = c.measure(f_row_b, &menu.fps).0;
    let fps_lbl_w = c.measure(f_small, "FPS ").0;
    let gap = s(18);

    let mut rx = pad_r - vram_val_w;
    c.draw_text(f_row_b, rx, s(16), &menu.vram, AMBER);
    rx -= vram_lbl_w;
    c.draw_text(f_small, rx, s(19), "VRAM ", TXT_MUTED);

    rx -= gap + ms_val_w;
    c.draw_text(f_row_b, rx, s(16), &menu.ms, TXT_WHITE);
    rx -= ms_lbl_w;
    c.draw_text(f_small, rx, s(19), "ms ", TXT_MUTED);

    rx -= gap + fps_val_w;
    c.draw_text(f_row_b, rx, s(16), &menu.fps, TXT_WHITE);
    rx -= fps_lbl_w;
    c.draw_text(f_small, rx, s(19), "FPS ", TXT_MUTED);

    // Top-right live telemetry line 2: render -> upscaler -> output
    let p_r_w = c.measure(f_small_b, &menu.pipeline_right).0;
    let p_m_w = c.measure(f_small_b, &menu.pipeline_mid).0;
    let p_l_w = c.measure(f_small, &menu.pipeline_left).0;
    let mut px2 = pad_r - p_r_w;
    c.draw_text(f_small_b, px2, s(43), &menu.pipeline_right, TXT_MAIN);
    px2 -= p_m_w;
    c.draw_text(f_small_b, px2, s(43), &menu.pipeline_mid, ACCENT);
    px2 -= p_l_w;
    c.draw_text(f_small, px2, s(43), &menu.pipeline_left, TXT_MUTED);

    // 4. Left Vertical Category Sidebar
    let mut cat_y = body_top + s(18);
    let cat_h = s(44);
    for (idx, cat) in menu.categories.iter().enumerate() {
        if cat.active {
            c.fill_rect(one, cat_y, left_w, cat_y + cat_h, BG_SELECTED);
            c.fill_rect(one, cat_y, one + bar_w, cat_y + cat_h, ACCENT);
        }
        // Minimalist geometric category icon
        let ix = s(22);
        let iy = cat_y + cat_h / 2;
        let ic = if cat.active { ACCENT } else { TXT_MUTED };
        match idx {
            0 => c.stroke_rect(ix, iy - s(6), ix + s(14), iy + s(5), one, ic),
            1 => {
                c.fill_circle(ix + s(7), iy, s(6), ic);
                c.fill_circle(ix + s(7), iy, s(3), if cat.active { BG_SELECTED } else { BG_SIDEBAR });
            }
            2 => {
                c.fill_rect(ix + s(1), iy - s(1), ix + s(4), iy + s(6), ic);
                c.fill_rect(ix + s(6), iy - s(6), ix + s(9), iy + s(6), ic);
                c.fill_rect(ix + s(11), iy - s(3), ix + s(14), iy + s(6), ic);
            }
            6 => {
                // Crisp 4-point spark / star icon for Cheats
                c.fill_rect(ix + s(6), iy - s(6), ix + s(8), iy + s(6), ic);
                c.fill_rect(ix + s(1), iy - s(1), ix + s(13), iy + s(1), ic);
                c.fill_rect(ix + s(4), iy - s(3), ix + s(10), iy + s(3), ic);
            }
            _ => {
                c.fill_rect(ix + s(1), iy - s(6), ix + s(6), iy - s(1), ic);
                c.fill_rect(ix + s(8), iy - s(6), ix + s(13), iy - s(1), ic);
                c.fill_rect(ix + s(1), iy + s(1), ix + s(6), iy + s(6), ic);
                c.fill_rect(ix + s(8), iy + s(1), ix + s(13), iy + s(6), ic);
            }
        }
        c.draw_text(
            if cat.active { f_row_b } else { f_row },
            s(46),
            cat_y + s(12),
            &cat.name,
            if cat.active { TXT_WHITE } else { TXT_MAIN },
        );
        cat_y += cat_h + s(4);
    }

    // 5. Center Settings Column
    let cx0 = left_w + s(24);
    let cx1 = right_x - s(24);
    c.draw_text(f_sec, cx0, body_top + s(18), &menu.section_title, TXT_WHITE);
    let cnt_w = c.measure(f_small, &menu.counter).0;
    c.draw_text(f_small, cx1 - cnt_w, body_top + s(24), &menu.counter, TXT_MUTED);
    c.draw_text(f_small, cx0, body_top + s(48), &menu.section_subtitle, TXT_MUTED);

    let list_y0 = body_top + s(78);
    let row_h = s(40);
    let val_center = cx0 + ((cx1 - cx0) * 62) / 100;

    for (i, row) in menu.rows.iter().enumerate() {
        let ry = list_y0 + (i as i32) * row_h;
        if ry + row_h > body_bot - s(6) {
            break;
        }
        if row.selected {
            c.fill_rect(left_w + one, ry, right_x, ry + row_h, BG_SELECTED);
            c.fill_rect(left_w + one, ry, left_w + one + bar_w, ry + row_h, ACCENT);
        } else {
            c.fill_rect(cx0, ry + row_h - one, cx1, ry + row_h, ROW_LINE);
        }

        c.draw_text(
            if row.selected { f_row_b } else { f_row },
            cx0,
            ry + s(10),
            &row.label,
            if row.selected { TXT_WHITE } else { TXT_MAIN },
        );

        if row.locked {
            let vw = c.measure(f_row, &row.value).0;
            c.draw_text(f_row, val_center - vw / 2, ry + s(10), &row.value, TXT_MUTED);
            let lw = c.measure(f_small, "Locked").0;
            c.fill_rect(cx1 - lw - s(14), ry + s(16), cx1 - lw - s(7), ry + s(23), TXT_MUTED);
            c.draw_text(f_small, cx1 - lw, ry + s(12), "Locked", TXT_MUTED);
        } else if let Some(is_on) = row.toggle {
            // Sleek rounded toggle switch pill (amber when previewing unconfirmed change, purple when ON)
            let pill_w = s(36);
            let pill_h = s(18);
            let px0 = val_center - s(30);
            let py0 = ry + (row_h - pill_h) / 2;
            let pill_col = if row.pending {
                AMBER
            } else if is_on {
                ACCENT
            } else {
                [46, 46, 62]
            };
            c.fill_rounded(px0, py0, px0 + pill_w, py0 + pill_h, pill_h / 2, pill_col);
            let knob_r = s(6);
            let knob_cx = if is_on { px0 + pill_w - s(9) } else { px0 + s(9) };
            c.fill_circle(knob_cx, py0 + pill_h / 2, knob_r, TXT_WHITE);
            let state_txt = if row.pending {
                if is_on { "On *" } else { "Off *" }
            } else if is_on {
                "On"
            } else {
                "Off"
            };
            c.draw_text(
                if row.selected { f_row_b } else { f_row },
                px0 + pill_w + s(10),
                ry + s(10),
                state_txt,
                if row.pending {
                    AMBER
                } else if is_on {
                    TXT_WHITE
                } else {
                    TXT_MUTED
                },
            );
        } else {
            let vf = if row.selected || row.modified || row.pending { f_row_b } else { f_row };
            let vc = if row.pending {
                AMBER
            } else if row.selected || row.modified {
                TXT_WHITE
            } else {
                TXT_MUTED
            };
            let display_val = if row.pending {
                format!("{} *", row.value)
            } else {
                row.value.clone()
            };
            let vw = c.measure(vf, &display_val).0;
            c.draw_text(vf, val_center - vw / 2, ry + s(10), &display_val, vc);
            if row.selected {
                let arrow_span = s(118).max(vw / 2 + s(22));
                let arrow_col = if row.pending { AMBER } else { ACCENT };
                c.draw_text(f_row_b, val_center - arrow_span, ry + s(10), "<", arrow_col);
                c.draw_text(f_row_b, val_center + arrow_span - s(8), ry + s(10), ">", arrow_col);
            }
        }
    }

    // 6. Right Detail & Metadata Column (full description for EVERY setting)
    let dx0 = right_x + s(24);
    let dx1 = w as i32 - s(24);
    let dw = dx1 - dx0;
    c.draw_text(f_detail_h, dx0, body_top + s(22), &menu.detail_title, TXT_WHITE);

    let mut dy = body_top + s(58);
    let line_h = s(22);
    for line in c.wrap_text(f_body, &menu.detail_about, dw).into_iter().take(8) {
        c.draw_text(f_body, dx0, dy, &line, TXT_MAIN);
        dy += line_h;
    }

    let meta_y = body_top + s(256);
    c.fill_rect(dx0, meta_y, dx1, meta_y + one, DIVIDER);

    let mut my = meta_y + s(18);
    c.draw_text(f_small, dx0, my, "In use", TXT_MUTED);
    let in_w = c.measure(f_small_b, &menu.detail_in_use).0;
    c.draw_text(f_small_b, dx1 - in_w, my, &menu.detail_in_use, TXT_WHITE);

    my += s(26);
    c.draw_text(f_small, dx0, my, "Default", TXT_MUTED);
    let def_w = c.measure(f_small, &menu.detail_default).0;
    c.draw_text(f_small, dx1 - def_w, my, &menu.detail_default, TXT_MAIN);

    if !menu.detail_status.is_empty() {
        my += s(26);
        c.draw_text(f_small, dx0, my, "Status", TXT_MUTED);
        let st_w = c.measure(f_small_b, &menu.detail_status).0;
        c.draw_text(f_small_b, dx1 - st_w, my, &menu.detail_status, ACCENT);
    }

    let badge_y = my + s(38);
    let sq_col = match menu.detail_apply_kind {
        ApplyKind::Live => MINT,
        ApplyKind::NextStart => AMBER,
        ApplyKind::Locked => CORAL,
    };
    c.fill_rect(dx0, badge_y + s(5), dx0 + s(7), badge_y + s(12), sq_col);
    let mut ay = badge_y;
    for line in c.wrap_text(f_small, &menu.detail_apply, dw - s(18)).into_iter().take(3) {
        c.draw_text(f_small, dx0 + s(16), ay, &line, TXT_MAIN);
        ay += s(20);
    }

    // 7. Bottom Keybind Bar with Bordered Keycaps
    let hints = [
        ("Up / Down", "move"),
        ("Left / Right", "preview"),
        ("Enter", "apply"),
        ("Esc", "cancel / close"),
        ("Tab", "category"),
    ];
    let mut hx = s(22);
    let ky = body_bot + s(10);
    let kh = s(24);
    for (key, desc) in hints {
        let kw = c.measure(f_small_b, key).0 + s(16);
        c.fill_rounded(hx, ky, hx + kw, ky + kh, s(5), BG_KEYCAP);
        c.stroke_rect(hx, ky, hx + kw, ky + kh, one, BORDER_OUTER);
        c.draw_text(f_small_b, hx + s(8), ky + s(4), key, TXT_WHITE);
        hx += kw + s(8);
        c.draw_text(f_small, hx, ky + s(4), desc, TXT_MUTED);
        hx += c.measure(f_small, desc).0 + s(20);
    }
    })
}

fn tone_rgb(t: Tone) -> [u8; 3] {
    match t {
        Tone::Heading => TXT_WHITE,
        Tone::Text => TXT_MAIN,
        Tone::Dim => TXT_MUTED,
        Tone::Value => ACCENT,
        Tone::Fixed => CORAL,
        Tone::Now => MINT,
        Tone::Later => AMBER,
        Tone::Rgb(rgb) => rgb,
    }
}

/// Renders the F9 Stats corner HUD using the exact same proportional `Segoe UI`
/// ClearType engine and MISTY dark-indigo + periwinkle-violet (`#8A7CFF`) styling
/// as the F10 settings menu.
pub(super) fn raster_corner(panel: &Panel, scale: f32) -> Picture {
    let s = |v: i32| ((v as f32) * scale).round() as i32;
    let w_logical: i32 = 316;
    let pad_x = s(14);
    let pad_y = s(12);
    let row_h = s(20);
    let head_h = s(36);
    let bars_h = s(40);

    let mut total_h = pad_y * 2 + s(3);
    for row in &panel.rows {
        total_h += match &row.band {
            Band::Head => head_h,
            Band::Bars(_) => bars_h,
            Band::Meter { thick, .. } => s(i32::from(*thick) + 6),
            Band::Rule => s(8),
            _ => row_h,
        };
    }

    let w = s(w_logical).max(1) as u32;
    let h = total_h.max(1) as u32;
    Canvas::with_cached(w, h, |c| {

    let f_head = c.make_font(s(26), FW_BOLD);
    let f_head_sub = c.make_font(s(14), FW_SEMIBOLD);
    let f_row = c.make_font(s(12), FW_NORMAL);
    let f_row_b = c.make_font(s(12), FW_SEMIBOLD);

    let one = s(1).max(1);
    c.fill_rect(0, 0, w as i32, h as i32, BG_MAIN);
    c.stroke_rect(0, 0, w as i32, h as i32, one, BORDER_OUTER);
    c.fill_rect(one, one, w as i32 - one, one + s(2).max(2), ACCENT);

    let x_left = pad_x;
    let x_right = w as i32 - pad_x;
    let mut y = pad_y + s(2);

    for row in &panel.rows {
        match &row.band {
            Band::Head => {
                // First span = big bold FPS, middle spans = (gen) / fps, last span = right-aligned ms.
                let mut cx = x_left;
                let n = row.spans.len();
                for (i, sp) in row.spans.iter().enumerate() {
                    let is_last_right = n >= 2 && i + 1 == n && sp.column > 16;
                    let col = tone_rgb(sp.tone);
                    if i == 0 {
                        c.draw_text(f_head, cx, y + s(2), &sp.text, col);
                        cx += c.measure(f_head, &sp.text).0 + s(6);
                    } else if is_last_right {
                        let tw = c.measure(f_head_sub, &sp.text).0;
                        c.draw_text(f_head_sub, x_right - tw, y + s(12), &sp.text, col);
                    } else {
                        c.draw_text(f_head_sub, cx, y + s(12), &sp.text, col);
                        cx += c.measure(f_head_sub, &sp.text).0 + s(5);
                    }
                }
                y += head_h;
            }
            Band::Bars(bars) => {
                let top_y = y + s(2);
                let bot_y = y + bars_h - s(4);
                c.fill_rect(x_left, top_y, x_right, bot_y, [22, 22, 31]);
                c.fill_rect(x_left, bot_y - one, x_right, bot_y, DIVIDER);
                let bar_step = s(3).max(2);
                let bar_w = s(2).max(1);
                let avail_w = (x_right - x_left - s(4)).max(1);
                let max_bars = (avail_w / bar_step) as usize;
                let shown = bars.len().min(max_bars);
                let mut bx = x_right - s(2) - (shown as i32) * bar_step;
                let max_h = (bot_y - top_y - s(3)).max(1);
                for &(tall, t) in &bars[bars.len().saturating_sub(shown)..] {
                    let bh = ((i32::from(tall) * max_h) / 255).max(i32::from(tall > 0));
                    let col = match t {
                        Tone::Value | Tone::Text => ACCENT,
                        other => tone_rgb(other),
                    };
                    c.fill_rect(bx, bot_y - one - bh, bx + bar_w, bot_y - one, col);
                    bx += bar_step;
                }
                y += bars_h;
            }
            Band::Meter { parts, mark, thick } => {
                let th = s(i32::from(*thick)).max(2);
                let my0 = y + s(2);
                let my1 = my0 + th;
                c.fill_rect(x_left, my0, x_right, my1, [32, 32, 46]);
                let track_w = (x_right - x_left).max(1) as u64;
                let along = |at: u64| x_left + ((at * track_w) / u64::from(u16::MAX)) as i32;
                let mut at = 0u64;
                for &(len, rgb) in parts {
                    let next = (at + u64::from(len)).min(u64::from(u16::MAX));
                    c.fill_rect(along(at), my0, along(next), my1, rgb);
                    at = next;
                }
                if let Some(m) = mark {
                    let mx = along(u64::from(*m)).min(x_right - one);
                    c.fill_rect(mx, my0 - one, mx + one, my1 + one, TXT_WHITE);
                }
                y += s(i32::from(*thick) + 6);
            }
            Band::Rule => {
                c.fill_rect(x_left, y + s(3), x_right, y + s(3) + one, DIVIDER);
                y += s(8);
            }
            _ => {
                if row.spans.len() == 2 {
                    let left = &row.spans[0];
                    let right = &row.spans[1];
                    c.draw_text(f_row, x_left, y + s(2), &left.text, tone_rgb(left.tone));
                    let rf = if matches!(right.tone, Tone::Dim) { f_row } else { f_row_b };
                    let rw = c.measure(rf, &right.text).0;
                    c.draw_text(rf, x_right - rw, y + s(2), &right.text, tone_rgb(right.tone));
                } else {
                    for sp in &row.spans {
                        let tx = x_left + s(i32::from(sp.column) * 7);
                        c.draw_text(f_row, tx, y + s(2), &sp.text, tone_rgb(sp.tone));
                    }
                }
                y += row_h;
            }
        }
    }
    })
}

/// Renders the top pipeline-compilation progress banner in crisp proportional
/// `Segoe UI` ClearType matching the MISTY dark-indigo + periwinkle-violet
/// (`#8A7CFF`) F9 HUD and F10 settings menu.
pub(super) fn raster_top(panel: &Panel, scale: f32) -> Picture {
    let s = |v: i32| ((v as f32) * scale).round() as i32;
    let holding = crate::pipeline::holding_input();
    let w_logical: i32 = 430;
    let pad_x = s(18);
    let pad_y = s(14);
    let head_h = s(24);
    let row_h = s(20);
    let meter_h = s(16);
    let hint_h = s(24);

    let mut total_h = pad_y * 2 + s(3);
    for (idx, row) in panel.rows.iter().enumerate() {
        total_h += match &row.band {
            Band::Meter { .. } => meter_h,
            Band::Rule => s(8),
            _ if idx == 0 => head_h,
            _ => row_h,
        };
    }
    if holding {
        total_h += hint_h;
    }

    let w = s(w_logical).max(1) as u32;
    let h = total_h.max(1) as u32;
    Canvas::with_cached(w, h, |c| {
        let f_title = c.make_font(s(15), FW_BOLD);
        let f_row = c.make_font(s(12), FW_NORMAL);
        let f_row_b = c.make_font(s(12), FW_SEMIBOLD);
        let f_hint = c.make_font(s(11), FW_NORMAL);

        let one = s(1).max(1);
        let pal = super::palette();
        c.fill_rect(0, 0, w as i32, h as i32, pal.bg);
        c.stroke_rect(0, 0, w as i32, h as i32, one, pal.border);
        c.fill_rect(one, one, w as i32 - one, one + s(2).max(2), pal.accent);

        let x_left = pad_x;
        let x_right = w as i32 - pad_x;
        let mut y = pad_y + s(2);

        for (idx, row) in panel.rows.iter().enumerate() {
            match &row.band {
                Band::Meter { parts, mark, .. } => {
                    let th = s(6).max(4);
                    let my0 = y + s(4);
                    let my1 = my0 + th;
                    let radius = (th / 2).max(2);
                    c.fill_rounded(x_left, my0, x_right, my1, radius, [32, 32, 46]);
                    let track_w = (x_right - x_left).max(1) as u64;
                    let along = |at: u64| x_left + ((at * track_w) / u64::from(u16::MAX)) as i32;
                    let mut at = 0u64;
                    for &(len, rgb) in parts {
                        let next = (at + u64::from(len)).min(u64::from(u16::MAX));
                        let fx0 = along(at);
                        let fx1 = along(next);
                        if fx1 > fx0 {
                            c.fill_rounded(fx0, my0, fx1, my1, radius, rgb);
                        }
                        at = next;
                    }
                    if let Some(m) = mark {
                        let mx = along(u64::from(*m)).min(x_right - one);
                        c.fill_rect(mx, my0 - one, mx + one, my1 + one, pal.fg);
                    }
                    y += meter_h;
                }
                Band::Rule => {
                    c.fill_rect(x_left, y + s(3), x_right, y + s(3) + one, DIVIDER);
                    y += s(8);
                }
                _ => {
                    if idx == 0 && row.spans.len() == 1 {
                        c.draw_text(f_title, x_left, y + s(1), &row.spans[0].text, pal.fg);
                        y += head_h;
                    } else if row.spans.len() == 2 {
                        let left = &row.spans[0];
                        let right = &row.spans[1];
                        c.draw_text(f_row, x_left, y + s(2), &left.text, pal.fg_muted);
                        let rw = c.measure(f_row_b, &right.text).0;
                        c.draw_text(f_row_b, x_right - rw, y + s(2), &right.text, pal.accent);
                        y += row_h;
                    } else {
                        for sp in &row.spans {
                            let col = match sp.tone {
                                Tone::Value => pal.warn,
                                Tone::Dim => pal.fg_muted,
                                Tone::Heading => pal.fg,
                                Tone::Now => pal.ok,
                                Tone::Fixed | Tone::Later => pal.warn,
                                Tone::Text => pal.fg_muted,
                                Tone::Rgb(rgb) => rgb,
                            };
                            c.draw_text(f_row, x_left, y + s(2), &sp.text, col);
                        }
                        y += row_h;
                    }
                }
            }
        }

        if holding {
            c.fill_rect(x_left, y + s(3), x_right, y + s(3) + one, DIVIDER);
            c.draw_text(
                f_hint,
                x_left,
                y + s(9),
                "You can continue once pipeline compilation finishes.",
                pal.fg_muted,
            );
        }
    })
}
