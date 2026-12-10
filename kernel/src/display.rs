//! Milestone 4/5: framebuffer graphics device.
//!
//! Double buffering: everything draws into a heap-allocated back buffer;
//! `present()` copies only the dirty rectangle to the real BootInfo
//! framebuffer (no flicker, only changed rows copied). A cached copy of
//! the wallpaper lives in `wallpaper` so the window manager can
//! recompose the desktop by memcpy + window drawing.
//!
//! Primitives: filled/outlined rectangles, alpha-blended rectangles and
//! pixels, vertical/horizontal gradients, Bresenham lines, discs,
//! font8x8 text with transparent background, palette sprites with
//! '.' = transparent. The mouse cursor (fixed-point position with
//! save/restore on the back buffer) also lives here; the window manager
//! (`wm.rs`) owns windows, taskbar and start menu.

use alloc::vec::Vec;
use bootloader_api::info::{FrameBufferInfo, PixelFormat};
use core::ptr::addr_of_mut;

use crate::serial_println;

pub type Color = (u8, u8, u8);
pub const WHITE: Color = (255, 255, 255);
pub const BLACK: Color = (0, 0, 0);
pub const RED: Color = (255, 96, 96);

// Original WinRus theme (no Microsoft assets anywhere).
const THEME_SKY_TOP: Color = (18, 12, 54);
const THEME_SKY_MID: Color = (16, 92, 110);
const THEME_GROUND: Color = (5, 14, 24);
const THEME_SUN: Color = (255, 176, 66);
const THEME_MOUNT_FAR: Color = (28, 52, 84);
const THEME_MOUNT_MID: Color = (18, 38, 62);
const THEME_MOUNT_NEAR: Color = (10, 24, 40);

const CURSOR_W: usize = 13;
const CURSOR_H: usize = 13;
const CURSOR_BITMAP: [&str; CURSOR_H] = [
    "#............",
    "##...........",
    "#.#..........",
    "#..#.........",
    "#...#........",
    "#....#.......",
    "#.....#......",
    "#......#.....",
    "#.....#......",
    "#.#..#.......",
    "#..#.#.......",
    "##...#.......",
    "#............",
];

pub fn glyph_for(c: char) -> [u8; 8] {
    font8x8::BASIC_UNICODE
        .iter()
        .find(|entry| entry.0 == c)
        .map(|entry| entry.1)
        .unwrap_or([0; 8])
}

fn lerp(a: u8, b: u8, num: i32, den: i32) -> u8 {
    if den <= 0 {
        return b;
    }
    (a as i32 + (b as i32 - a as i32) * num / den) as u8
}

fn isqrt(n: u32) -> u32 {
    let mut r = 0u32;
    let mut bit = 1u32 << 30;
    let mut v = n;
    while bit != 0 {
        if v >= r + bit {
            v -= r + bit;
            r = (r >> 1) + bit;
        } else {
            r >>= 1;
        }
        bit >>= 2;
    }
    r
}

pub struct Display {
    front: &'static mut [u8],
    back: Vec<u8>,
    wallpaper: Vec<u8>,
    width: usize,
    height: usize,
    stride: usize,
    bpp: usize,
    format: PixelFormat,
    dirty: Option<(usize, usize, usize, usize)>, // x, y, w, h
    mouse_x_e8: i32, // fixed-point cursor position (8.8)
    mouse_y_e8: i32,
    cursor_saved: [u8; CURSOR_H * CURSOR_W * 4],
    cursor_drawn: bool,
}

static mut DISPLAY: Option<Display> = None;

impl Display {
    pub fn new(front: &'static mut [u8], info: FrameBufferInfo) -> Self {
        Display {
            front,
            back: alloc::vec![0u8; info.byte_len],
            wallpaper: Vec::new(),
            width: info.width,
            height: info.height,
            stride: info.stride,
            bpp: info.bytes_per_pixel,
            format: info.pixel_format,
            dirty: None,
            mouse_x_e8: (info.width as i32 / 2) << 8,
            mouse_y_e8: (info.height as i32 / 2) << 8,
            cursor_saved: [0; CURSOR_H * CURSOR_W * 4],
            cursor_drawn: false,
        }
    }

    pub fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    pub fn cache_wallpaper(&mut self) {
        self.wallpaper = self.back.clone();
    }

    pub fn restore_wallpaper_rect(&mut self, x: usize, y: usize, w: usize, h: usize) {
        if self.wallpaper.len() != self.back.len() {
            return;
        }
        let x_end = (x + w).min(self.width);
        let y_end = (y + h).min(self.height);
        if x >= self.width || y >= self.height {
            return;
        }
        let row_bytes = (x_end - x) * self.bpp;
        for row in y..y_end {
            let off = (row * self.stride + x) * self.bpp;
            if off + row_bytes <= self.back.len() {
                self.back[off..off + row_bytes].copy_from_slice(&self.wallpaper[off..off + row_bytes]);
            }
        }
        self.mark_dirty(x, y, x_end - x, y_end - y);
    }

    pub fn restore_wallpaper(&mut self) {
        if self.wallpaper.len() == self.back.len() {
            self.back.copy_from_slice(&self.wallpaper);
            self.mark_dirty(0, 0, self.width, self.height);
        }
        self.cursor_drawn = false;
    }

    fn mark_dirty(&mut self, x: usize, y: usize, w: usize, h: usize) {
        if w == 0 || h == 0 || x >= self.width || y >= self.height {
            return;
        }
        let rect = (x, y, w.min(self.width - x), h.min(self.height - y));
        self.dirty = Some(match self.dirty {
            None => rect,
            Some((dx, dy, dw, dh)) => {
                let x0 = dx.min(rect.0);
                let y0 = dy.min(rect.1);
                let x1 = (dx + dw).max(rect.0 + rect.2);
                let y1 = (dy + dh).max(rect.1 + rect.3);
                (x0, y0, x1 - x0, y1 - y0)
            }
        });
    }

    /// Copy only the dirty rectangle from back to front buffer.
    pub fn present(&mut self) {
        let Some((x, y, w, h)) = self.dirty.take() else {
            return;
        };
        let row_bytes = w * self.bpp;
        for row in y..y + h {
            let off = (row * self.stride + x) * self.bpp;
            if off + row_bytes <= self.back.len() && off + row_bytes <= self.front.len() {
                let copy_len = row_bytes.min(self.back.len() - off).min(self.front.len() - off);
                self.front[off..off + copy_len].copy_from_slice(&self.back[off..off + copy_len]);
            }
        }
    }

    fn put_pixel(&mut self, x: usize, y: usize, (r, g, b): Color) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = (y * self.stride + x) * self.bpp;
        if idx + self.bpp > self.back.len() {
            return;
        }
        let px = &mut self.back[idx..idx + self.bpp];
        match self.format {
            PixelFormat::Rgb => {
                px[0] = r;
                if self.bpp > 1 { px[1] = g; }
                if self.bpp > 2 { px[2] = b; }
            }
            PixelFormat::Bgr => {
                px[0] = b;
                if self.bpp > 1 { px[1] = g; }
                if self.bpp > 2 { px[2] = r; }
            }
            PixelFormat::U8 => {
                px[0] = ((r as u16 + g as u16 + b as u16) / 3) as u8;
            }
            PixelFormat::Unknown { red_position, green_position, blue_position } => {
                let mut v: u32 = ((r as u32) << red_position)
                    | ((g as u32) << green_position)
                    | ((b as u32) << blue_position);
                for byte in px.iter_mut() {
                    *byte = (v & 0xFF) as u8;
                    v >>= 8;
                }
            }
            _ => {}
        }
        self.mark_dirty(x, y, 1, 1);
    }

    fn read_pixel(&self, x: usize, y: usize) -> Color {
        if x >= self.width || y >= self.height {
            return BLACK;
        }
        let idx = (y * self.stride + x) * self.bpp;
        if idx + self.bpp > self.back.len() {
            return BLACK;
        }
        let px = &self.back[idx..idx + self.bpp];
        match self.format {
            PixelFormat::Rgb => (px[0], if self.bpp > 1 { px[1] } else { 0 }, if self.bpp > 2 { px[2] } else { 0 }),
            PixelFormat::Bgr => (if self.bpp > 2 { px[2] } else { 0 }, if self.bpp > 1 { px[1] } else { 0 }, px[0]),
            PixelFormat::U8 => (px[0], px[0], px[0]),
            _ => BLACK,
        }
    }

    fn blend_pixel(&mut self, x: usize, y: usize, fg: Color, alpha: u8) {
        if alpha == 0 {
            return;
        }
        if alpha == 255 {
            self.put_pixel(x, y, fg);
            return;
        }
        let bg = self.read_pixel(x, y);
        let a = alpha as u32;
        let mix = |f: u8, b: u8| ((f as u32 * a + b as u32 * (255 - a)) / 255) as u8;
        self.put_pixel(x, y, (mix(fg.0, bg.0), mix(fg.1, bg.1), mix(fg.2, bg.2)));
    }

    // ------------------------------------------------------------ primitives

    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: Color) {
        let x_end = (x + w).min(self.width);
        let y_end = (y + h).min(self.height);
        if x >= self.width || y >= self.height || x_end <= x || y_end <= y {
            return;
        }
        let (r, g, b) = color;
        match self.format {
            PixelFormat::Bgr if self.bpp >= 3 => {
                for yy in y..y_end {
                    let mut idx = (yy * self.stride + x) * self.bpp;
                    let end = (yy * self.stride + x_end) * self.bpp;
                    while idx < end {
                        self.back[idx] = b;
                        self.back[idx + 1] = g;
                        self.back[idx + 2] = r;
                        idx += self.bpp;
                    }
                }
            }
            PixelFormat::Rgb if self.bpp >= 3 => {
                for yy in y..y_end {
                    let mut idx = (yy * self.stride + x) * self.bpp;
                    let end = (yy * self.stride + x_end) * self.bpp;
                    while idx < end {
                        self.back[idx] = r;
                        self.back[idx + 1] = g;
                        self.back[idx + 2] = b;
                        idx += self.bpp;
                    }
                }
            }
            PixelFormat::U8 => {
                let v = ((r as u16 + g as u16 + b as u16) / 3) as u8;
                for yy in y..y_end {
                    let s = (yy * self.stride + x) * self.bpp;
                    let e = (yy * self.stride + x_end) * self.bpp;
                    self.back[s..e].fill(v);
                }
            }
            _ => {
                for yy in y..y_end {
                    for xx in x..x_end {
                        self.put_pixel(xx, yy, color);
                    }
                }
            }
        }
        self.mark_dirty(x, y, x_end - x, y_end - y);
    }

    pub fn blend_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: Color, alpha: u8) {
        if alpha == 255 {
            self.fill_rect(x, y, w, h, color);
            return;
        }
        if alpha == 0 {
            return;
        }
        let x_end = (x + w).min(self.width);
        let y_end = (y + h).min(self.height);
        if x >= self.width || y >= self.height || x_end <= x || y_end <= y {
            return;
        }
        let (fr, fg, fb) = color;
        let a = alpha as u32;
        let ia = 255 - a;
        match self.format {
            PixelFormat::Bgr if self.bpp >= 3 => {
                for yy in y..y_end {
                    let mut idx = (yy * self.stride + x) * self.bpp;
                    let end = (yy * self.stride + x_end) * self.bpp;
                    while idx < end {
                        self.back[idx] = ((fb as u32 * a + self.back[idx] as u32 * ia) / 255) as u8;
                        self.back[idx + 1] = ((fg as u32 * a + self.back[idx + 1] as u32 * ia) / 255) as u8;
                        self.back[idx + 2] = ((fr as u32 * a + self.back[idx + 2] as u32 * ia) / 255) as u8;
                        idx += self.bpp;
                    }
                }
            }
            PixelFormat::Rgb if self.bpp >= 3 => {
                for yy in y..y_end {
                    let mut idx = (yy * self.stride + x) * self.bpp;
                    let end = (yy * self.stride + x_end) * self.bpp;
                    while idx < end {
                        self.back[idx] = ((fr as u32 * a + self.back[idx] as u32 * ia) / 255) as u8;
                        self.back[idx + 1] = ((fg as u32 * a + self.back[idx + 1] as u32 * ia) / 255) as u8;
                        self.back[idx + 2] = ((fb as u32 * a + self.back[idx + 2] as u32 * ia) / 255) as u8;
                        idx += self.bpp;
                    }
                }
            }
            PixelFormat::U8 => {
                let fv = ((fr as u16 + fg as u16 + fb as u16) / 3) as u8;
                for yy in y..y_end {
                    let s = (yy * self.stride + x) * self.bpp;
                    let e = (yy * self.stride + x_end) * self.bpp;
                    for byte in &mut self.back[s..e] {
                        *byte = ((fv as u32 * a + *byte as u32 * ia) / 255) as u8;
                    }
                }
            }
            _ => {
                for yy in y..y_end {
                    for xx in x..x_end {
                        self.blend_pixel(xx, yy, color, alpha);
                    }
                }
            }
        }
        self.mark_dirty(x, y, x_end - x, y_end - y);
    }

    pub fn gradient_rect_v(&mut self, x: usize, y: usize, w: usize, h: usize, top: Color, bottom: Color) {
        for dy in 0..h {
            let row_color = (
                lerp(top.0, bottom.0, dy as i32, h.saturating_sub(1).max(1) as i32),
                lerp(top.1, bottom.1, dy as i32, h.saturating_sub(1).max(1) as i32),
                lerp(top.2, bottom.2, dy as i32, h.saturating_sub(1).max(1) as i32),
            );
            self.fill_rect(x, y + dy, w, 1, row_color);
        }
    }

    #[allow(dead_code)] // primitive retained for later milestones (panel used it in M4)
    pub fn gradient_rect_h(&mut self, x: usize, y: usize, w: usize, h: usize, left: Color, right: Color) {
        for dx in 0..w {
            let col_color = (
                lerp(left.0, right.0, dx as i32, w.saturating_sub(1).max(1) as i32),
                lerp(left.1, right.1, dx as i32, w.saturating_sub(1).max(1) as i32),
                lerp(left.2, right.2, dx as i32, w.saturating_sub(1).max(1) as i32),
            );
            self.fill_rect(x + dx, y, 1, h, col_color);
        }
    }

    pub fn outline_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: Color, thickness: usize) {
        let t = thickness.max(1);
        self.fill_rect(x, y, w, t, color);
        self.fill_rect(x, y + h.saturating_sub(t), w, t, color);
        self.fill_rect(x, y, t, h, color);
        self.fill_rect(x + w.saturating_sub(t), y, t, h, color);
    }

    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Color) {
        let (mut x, mut y) = (x0, y0);
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            if x >= 0 && y >= 0 {
                self.put_pixel(x as usize, y as usize, color);
            }
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    pub fn disc(&mut self, cx: i32, cy: i32, r: i32, color: Color) {
        for dy in -r..=r {
            let dx = isqrt(((r * r - dy * dy).max(0)) as u32) as i32;
            self.fill_rect((cx - dx).max(0) as usize, (cy + dy).max(0) as usize, (2 * dx + 1) as usize, 1, color);
        }
    }

    /// Text with transparent background: only lit glyph pixels are painted.
    pub fn draw_text(&mut self, x: usize, y: usize, text: &str, color: Color, scale: usize) {
        let scale = scale.max(1);
        for (i, ch) in text.chars().enumerate() {
            let glyph = glyph_for(ch);
            for gy in 0..8usize {
                let row_bits = glyph[gy];
                for gx in 0..8usize {
                    if row_bits & (1 << gx) != 0 {
                        self.fill_rect(x + i * 8 * scale + gx * scale, y + gy * scale, scale, scale, color);
                    }
                }
            }
        }
    }

    /// One console-style glyph cell, optionally with an opaque background.
    pub fn draw_cell_px(&mut self, x: usize, y: usize, c: char, color: Color, scale: usize, bg: Option<Color>) {
        let scale = scale.max(1);
        if let Some(bg) = bg {
            self.fill_rect(x, y, 8 * scale, 8 * scale, bg);
        }
        let glyph = glyph_for(c);
        for gy in 0..8usize {
            let row_bits = glyph[gy];
            for gx in 0..8usize {
                if row_bits & (1 << gx) != 0 {
                    self.fill_rect(x + gx * scale, y + gy * scale, scale, scale, color);
                }
            }
        }
    }

    /// Palette sprite blit; '.' pixels are skipped (transparent).
    pub fn blit_sprite(&mut self, x: usize, y: usize, rows: &[&str], scale: usize) {
        let scale = scale.max(1);
        for (ry, row) in rows.iter().enumerate() {
            for (rx, ch) in row.bytes().enumerate() {
                let color: Color = match ch {
                    b'R' => (255, 110, 90),
                    b'W' => (240, 244, 255),
                    b'B' => (80, 180, 255),
                    b'O' => THEME_SUN,
                    b'G' => (150, 160, 175),
                    _ => continue, // '.' and anything else: transparent
                };
                self.fill_rect(x + rx * scale, y + ry * scale, scale, scale, color);
            }
        }
    }

    // ---------------------------------------------------------- mouse cursor

    pub fn cursor_pos(&self) -> (usize, usize) {
        ((self.mouse_x_e8 >> 8).max(0) as usize, (self.mouse_y_e8 >> 8).max(0) as usize)
    }

    pub fn hide_cursor(&mut self) -> bool {
        let was_drawn = self.cursor_drawn;
        if was_drawn {
            self.cursor_restore();
        }
        was_drawn
    }

    pub fn show_cursor(&mut self, was_drawn: bool) {
        if was_drawn {
            self.mouse_draw();
        }
    }

    fn cursor_save(&mut self) {
        if self.bpp > 4 {
            return;
        }
        let (mx, my) = self.cursor_pos();
        for row in 0..CURSOR_H {
            let y = my + row;
            if y >= self.height {
                break;
            }
            let src = (y * self.stride + mx) * self.bpp;
            let w = CURSOR_W * self.bpp;
            if src + w <= self.back.len() {
                let dst = row * CURSOR_W * self.bpp;
                self.cursor_saved[dst..dst + w].copy_from_slice(&self.back[src..src + w]);
            }
        }
    }

    fn cursor_restore(&mut self) {
        if self.bpp > 4 || !self.cursor_drawn {
            return;
        }
        let (mx, my) = self.cursor_pos();
        for row in 0..CURSOR_H {
            let y = my + row;
            if y >= self.height {
                break;
            }
            let dst = (y * self.stride + mx) * self.bpp;
            let w = CURSOR_W * self.bpp;
            let src = row * CURSOR_W * self.bpp;
            if dst + w <= self.back.len() {
                self.back[dst..dst + w].copy_from_slice(&self.cursor_saved[src..src + w]);
            }
        }
        self.mark_dirty(mx, my, CURSOR_W, CURSOR_H);
        self.cursor_drawn = false;
    }

    pub fn mouse_draw(&mut self) {
        if self.bpp > 4 {
            return;
        }
        let (mx, my) = self.cursor_pos();
        self.cursor_save();
        for (y, line) in CURSOR_BITMAP.iter().enumerate() {
            for (x, ch) in line.bytes().enumerate() {
                if ch == b'#' {
                    self.put_pixel(mx + x, my + y, WHITE);
                }
            }
        }
        self.cursor_drawn = true;
    }

    /// Move by a PS/2 relative delta with sub-pixel (8.8 fixed point)
    /// accumulation, so small deltas are not lost and motion is smooth.
    pub fn mouse_move_rel(&mut self, dx: i32, dy: i32) -> (usize, usize) {
        self.cursor_restore();
        let max_x = ((self.width.saturating_sub(CURSOR_W + 1)) as i32) << 8;
        let max_y = ((self.height.saturating_sub(CURSOR_H + 1)) as i32) << 8;
        self.mouse_x_e8 = (self.mouse_x_e8 + (dx << 8)).clamp(0, max_x);
        self.mouse_y_e8 = (self.mouse_y_e8 + (dy << 8)).clamp(0, max_y);
        self.mouse_draw();
        self.cursor_pos()
    }

    // ------------------------------------------------------------- wallpaper

    fn ridge_y(x: i32, peaks: &[(i32, i32)]) -> i32 {
        if x <= peaks[0].0 {
            return peaks[0].1;
        }
        for pair in peaks.windows(2) {
            let (x0, y0) = pair[0];
            let (x1, y1) = pair[1];
            if x >= x0 && x <= x1 {
                if x1 == x0 {
                    return y0;
                }
                return y0 + (y1 - y0) * (x - x0) / (x1 - x0);
            }
        }
        peaks[peaks.len() - 1].1
    }

    /// Original procedural wallpaper (no demo panel any more — the
    /// desktop is wallpaper + windows + taskbar). Cache it with
    /// `cache_wallpaper()` right after drawing.
    pub fn draw_wallpaper_scene(&mut self) {
        let w = self.width as i32;
        let h = self.height as i32;
        let horizon = h * 62 / 100;

        self.gradient_rect_v(0, 0, self.width, horizon as usize, THEME_SKY_TOP, THEME_SKY_MID);
        self.gradient_rect_v(0, horizon as usize, self.width, (h - horizon) as usize, THEME_SKY_MID, THEME_GROUND);

        // Stars (deterministic LCG, sky region only).
        let mut seed: u32 = 0x1234_5678;
        for _ in 0..150 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let x = (seed >> 9) % (w as u32);
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let y = (seed >> 9) % ((h * 34 / 100) as u32);
            let alpha = 90 + ((seed >> 4) % 160) as u8;
            self.blend_pixel(x as usize, y as usize, WHITE, alpha);
        }

        // Sun: soft glow (alpha falloff) + solid disc.
        let (sx, sy) = (w * 74 / 100, h * 30 / 100);
        for dy in -110..=110 {
            for dx in -110..=110 {
                let d2 = dx * dx + dy * dy;
                if d2 <= 110 * 110 {
                    let dist = isqrt(d2 as u32) as i32;
                    let alpha = if dist <= 58 {
                        255
                    } else {
                        ((110 - dist) * 160 / 52).clamp(0, 160) as u8
                    };
                    let (px, py) = (sx + dx, sy + dy);
                    if px >= 0 && py >= 0 {
                        self.blend_pixel(px as usize, py as usize, THEME_SUN, alpha);
                    }
                }
            }
        }
        self.disc(sx, sy, 58, THEME_SUN);

        // Mountain layers (ridgelines filled down to just below horizon).
        let layers: [(&[(i32, i32)], Color); 3] = [
            (
                &[(0, 360), (240, 250), (430, 340), (640, 235), (880, 330), (1080, 260), (1280, 320)],
                THEME_MOUNT_FAR,
            ),
            (
                &[(0, 430), (200, 330), (470, 425), (700, 315), (960, 420), (1150, 345), (1280, 400)],
                THEME_MOUNT_MID,
            ),
            (
                &[(0, 500), (260, 415), (540, 495), (820, 405), (1090, 490), (1280, 440)],
                THEME_MOUNT_NEAR,
            ),
        ];
        let fill_bottom = horizon + 46;
        for (peaks, color) in layers.iter() {
            for x in 0..w {
                let ry = Self::ridge_y(x, peaks);
                if ry < fill_bottom {
                    self.fill_rect(x as usize, ry as usize, 1, (fill_bottom - ry) as usize, *color);
                }
            }
        }
    }
}

// ------------------------------------------------------------------ globals

pub fn init(front: &'static mut [u8], info: FrameBufferInfo) {
    let (w, h, byte_len) = (info.width, info.height, info.byte_len);
    crate::serial::with_disabled(|| unsafe {
        *addr_of_mut!(DISPLAY) = Some(Display::new(front, info));
    });
    serial_println!("display: {w}x{h} double-buffered (back buffer {byte_len} bytes in heap)");
    let _ = with_display(|d| d.dimensions());
}

pub fn with_display<R>(f: impl FnOnce(&mut Display) -> R) -> Option<R> {
    crate::serial::with_disabled(|| unsafe { (*addr_of_mut!(DISPLAY)).as_mut().map(f) })
}

/// Exception/panic banner: opaque dark strip + red text, then present.
/// (Replaces the old bottom status rows, which the taskbar now owns.)
pub fn banner(msg: &str) {
    let _ = with_display(|d| {
        let w = (msg.len() * 16 + 32).min(d.width.saturating_sub(24));
        d.fill_rect(12, 12, w, 36, (26, 6, 8));
        d.draw_text(22, 22, msg, RED, 2);
        d.present();
    });
}
