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

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use bootloader_api::info::{FrameBufferInfo, PixelFormat};
use core::ptr::addr_of_mut;
use fontdue::{Font as TtfFont, FontSettings};

const NOTO_REGULAR: &[u8] = include_bytes!("../assets/fonts/NotoSans-Regular.ttf");
// Note: no separate bold font file is loaded (boot-time saving); the
// "bold" slot reuses the regular face (titles remain clearly readable).
const MONO_REGULAR: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");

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

#[derive(Clone)]
struct Glyph {
    w: u16,
    h: u16,
    xmin: i16,
    ymin: i16,
    advance: f32,
    alpha: Vec<u8>,
}

/// Map the historical integer text "scale" used by call sites to a
/// TrueType pixel size.
fn scale_to_px(scale: usize) -> u16 {
    match scale {
        1 => 14,
        2 => 18,
        3 => 24,
        4 => 30,
        6 => 54,
        _ => (scale * 8) as u16,
    }
}

fn load_font(bytes: &'static [u8]) -> TtfFont {
    crate::serial_println!("font: parsing {} bytes", bytes.len());
    let f = TtfFont::from_bytes(bytes, FontSettings::default()).expect("embedded TrueType font failed to load");
    crate::serial_println!("font: parsed ok");
    f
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

/// Corner inset for a rounded rect row `dy` pixels from the nearest
/// rounded edge (0 = top/left row of the corner band).
fn rounded_inset(dy: i32, r: i32) -> i32 {
    if r <= 0 || dy >= r {
        0
    } else {
        r - isqrt(((r * r - (r - dy) * (r - dy)).max(0)) as u32) as i32
    }
}

pub struct Display {
    front: &'static mut [u8],
    back: Vec<u8>,
    wallpaper: Vec<u8>,
    /// Logical drawing size (capped at 1920x1080).
    width: usize,
    height: usize,
    real_width: usize,
    real_height: usize,
    stride: usize,
    bpp: usize,
    format: PixelFormat,
    dirty: Option<(usize, usize, usize, usize)>, // x, y, w, h
    blurred: Vec<u8>,
    blurred_w: usize,
    blurred_h: usize,
    font_ui: TtfFont,
    font_bold: TtfFont,
    font_mono: TtfFont,
    glyph_cache: BTreeMap<(u8, char, u16), Glyph>,
    mouse_x_e8: i32, // fixed-point cursor position (8.8)
    mouse_y_e8: i32,
    cursor_saved: [u8; CURSOR_H * CURSOR_W * 4],
    cursor_drawn: bool,
}

static mut DISPLAY: Option<Display> = None;

impl Display {
    pub fn new(front: &'static mut [u8], info: FrameBufferInfo) -> Self {
        let font_ui = load_font(NOTO_REGULAR);
        let font_bold = font_ui.clone();
        let font_mono = load_font(MONO_REGULAR);
        let logical_w = info.width.min(1920);
        let logical_h = info.height.min(1080);
        Display {
            front,
            back: alloc::vec![0u8; info.byte_len],
            wallpaper: Vec::new(),
            width: logical_w,
            height: logical_h,
            real_width: info.width,
            real_height: info.height,
            stride: info.stride,
            bpp: info.bytes_per_pixel,
            format: info.pixel_format,
            dirty: None,
            blurred: Vec::new(),
            blurred_w: 0,
            blurred_h: 0,
            font_ui,
            font_bold,
            font_mono,
            glyph_cache: BTreeMap::new(),
            mouse_x_e8: (logical_w as i32 / 2) << 8,
            mouse_y_e8: (logical_h as i32 / 2) << 8,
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

    /// Fill a rectangle in the *real* framebuffer (including any area
    /// outside the logical 1920x1080-capped drawing area).
    fn fill_real_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: Color) {
        let (r, g, b) = color;
        for yy in y..(y + h).min(self.real_height) {
            let mut idx = (yy * self.stride + x) * self.bpp;
            for _ in x..(x + w).min(self.real_width) {
                if idx + self.bpp > self.back.len() {
                    return;
                }
                match self.format {
                    PixelFormat::Rgb => {
                        self.back[idx] = r;
                        if self.bpp > 1 { self.back[idx + 1] = g; }
                        if self.bpp > 2 { self.back[idx + 2] = b; }
                    }
                    PixelFormat::Bgr => {
                        self.back[idx] = b;
                        if self.bpp > 1 { self.back[idx + 1] = g; }
                        if self.bpp > 2 { self.back[idx + 2] = r; }
                    }
                    PixelFormat::U8 => {
                        self.back[idx] = ((r as u16 + g as u16 + b as u16) / 3) as u8;
                    }
                    _ => {}
                }
                idx += self.bpp;
            }
        }
    }

    /// Copy the entire back buffer to the front (used once at init so
    /// any capped-out strips show the filled ground colour).
    pub fn present_full(&mut self) {
        if self.front.len() == self.back.len() {
            self.front.copy_from_slice(&self.back);
        }
        self.dirty = None;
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

    /// Build the blurred wallpaper used for glass: 4x box-downscaled
    /// average of the cached wallpaper (1/16 the memory of a full-size
    /// blur buffer; glass sampling nearest-neighbour upscales it).
    pub fn compute_blurred_wallpaper(&mut self) {
        if self.wallpaper.len() != self.back.len() || self.wallpaper.is_empty() || self.bpp == 0 || self.bpp > 4 {
            return;
        }
        let bw = (self.width + 3) / 4;
        let bh = (self.height + 3) / 4;
        self.blurred = alloc::vec![0u8; bw * bh * self.bpp];
        self.blurred_w = bw;
        self.blurred_h = bh;
        for by in 0..bh {
            for bx in 0..bw {
                let mut sums = [0u32; 4];
                let mut count = 0u32;
                for dy in 0..4 {
                    let yy = (by * 4 + dy).min(self.height - 1);
                    for dx in 0..4 {
                        let xx = (bx * 4 + dx).min(self.width - 1);
                        let idx = (yy * self.stride + xx) * self.bpp;
                        for c in 0..self.bpp {
                            sums[c] += self.wallpaper[idx + c] as u32;
                        }
                        count += 1;
                    }
                }
                let out = (by * bw + bx) * self.bpp;
                for c in 0..self.bpp {
                    self.blurred[out + c] = (sums[c] / count) as u8;
                }
            }
        }
        serial_println!("display: blurred wallpaper {bw}x{bh} for glass");
    }

    fn glass_src_pixel(&self, x: usize, y: usize) -> Color {
        if self.blurred.is_empty() || self.blurred_w == 0 {
            return self.read_pixel(x, y);
        }
        let sx = (x / 4).min(self.blurred_w - 1);
        let sy = (y / 4).min(self.blurred_h - 1);
        let idx = (sy * self.blurred_w + sx) * self.bpp;
        if idx + self.bpp > self.blurred.len() {
            return BLACK;
        }
        let px = &self.blurred[idx..idx + self.bpp];
        match self.format {
            PixelFormat::Rgb => (px[0], if self.bpp > 1 { px[1] } else { 0 }, if self.bpp > 2 { px[2] } else { 0 }),
            PixelFormat::Bgr => (if self.bpp > 2 { px[2] } else { 0 }, if self.bpp > 1 { px[1] } else { 0 }, px[0]),
            PixelFormat::U8 => (px[0], px[0], px[0]),
            _ => BLACK,
        }
    }

    /// Translucent glass fill sampled from the blurred wallpaper cache.
    pub fn blend_rect_glass(&mut self, x: usize, y: usize, w: usize, h: usize, tint: Color, alpha: u8) {
        if self.blurred.is_empty() {
            self.blend_rect(x, y, w, h, tint, alpha);
            return;
        }
        if alpha == 255 {
            self.fill_rect(x, y, w, h, tint);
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
        let a = alpha as u32;
        let ia = 255 - a;
        let (tr, tg, tb) = tint;
        match self.format {
            PixelFormat::Bgr if self.bpp >= 3 => {
                for yy in y..y_end {
                    let sy = (yy / 4).min(self.blurred_h - 1);
                    let mut didx = (yy * self.stride + x) * self.bpp;
                    for xx in x..x_end {
                        let sx = (xx / 4).min(self.blurred_w - 1);
                        let sidx = (sy * self.blurred_w + sx) * self.bpp;
                        self.back[didx] = ((tb as u32 * a + self.blurred[sidx] as u32 * ia) / 255) as u8;
                        self.back[didx + 1] = ((tg as u32 * a + self.blurred[sidx + 1] as u32 * ia) / 255) as u8;
                        self.back[didx + 2] = ((tr as u32 * a + self.blurred[sidx + 2] as u32 * ia) / 255) as u8;
                        didx += self.bpp;
                    }
                }
            }
            PixelFormat::Rgb if self.bpp >= 3 => {
                for yy in y..y_end {
                    let sy = (yy / 4).min(self.blurred_h - 1);
                    let mut didx = (yy * self.stride + x) * self.bpp;
                    for xx in x..x_end {
                        let sx = (xx / 4).min(self.blurred_w - 1);
                        let sidx = (sy * self.blurred_w + sx) * self.bpp;
                        self.back[didx] = ((tr as u32 * a + self.blurred[sidx] as u32 * ia) / 255) as u8;
                        self.back[didx + 1] = ((tg as u32 * a + self.blurred[sidx + 1] as u32 * ia) / 255) as u8;
                        self.back[didx + 2] = ((tb as u32 * a + self.blurred[sidx + 2] as u32 * ia) / 255) as u8;
                        didx += self.bpp;
                    }
                }
            }
            PixelFormat::U8 => {
                let tv = ((tr as u16 + tg as u16 + tb as u16) / 3) as u8;
                for yy in y..y_end {
                    let sy = (yy / 4).min(self.blurred_h - 1);
                    let mut didx = (yy * self.stride + x) * self.bpp;
                    for xx in x..x_end {
                        let sx = (xx / 4).min(self.blurred_w - 1);
                        let sidx = (sy * self.blurred_w + sx) * self.bpp;
                        self.back[didx] = ((tv as u32 * a + self.blurred[sidx] as u32 * ia) / 255) as u8;
                        didx += self.bpp;
                    }
                }
            }
            _ => {
                for yy in y..y_end {
                    for xx in x..x_end {
                        let src = self.glass_src_pixel(xx, yy);
                        let mix = |t: u8, s: u8| ((t as u32 * a + s as u32 * ia) / 255) as u8;
                        self.put_pixel(xx, yy, (mix(tr, src.0), mix(tg, src.1), mix(tb, src.2)));
                    }
                }
            }
        }
        self.mark_dirty(x, y, x_end - x, y_end - y);
    }

    pub fn fill_rounded_rect(&mut self, x: usize, y: usize, w: usize, h: usize, r: i32, color: Color) {
        if r <= 0 {
            self.fill_rect(x, y, w, h, color);
            return;
        }
        for row in 0..h {
            let dy_top = row as i32;
            let dy_bot = (h - 1 - row) as i32;
            let inset = rounded_inset(dy_top, r).max(rounded_inset(dy_bot, r));
            let seg_x = x + inset.max(0) as usize;
            let seg_w = w.saturating_sub(2 * inset.max(0) as usize);
            if seg_w > 0 {
                self.fill_rect(seg_x, y + row, seg_w, 1, color);
            }
        }
    }

    pub fn blend_rounded_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: Color, alpha: u8, r: i32) {
        if r <= 0 {
            self.blend_rect(x, y, w, h, color, alpha);
            return;
        }
        for row in 0..h {
            let dy_top = row as i32;
            let dy_bot = (h - 1 - row) as i32;
            let inset = rounded_inset(dy_top, r).max(rounded_inset(dy_bot, r));
            let seg_x = x + inset.max(0) as usize;
            let seg_w = w.saturating_sub(2 * inset.max(0) as usize);
            if seg_w > 0 {
                self.blend_rect(seg_x, y + row, seg_w, 1, color, alpha);
            }
        }
    }

    /// Glass fill with rounded corners (optionally only top or bottom).
    pub fn blend_rounded_rect_glass(&mut self, x: usize, y: usize, w: usize, h: usize, tint: Color, alpha: u8, r: i32, round_top: bool, round_bottom: bool) {
        if r <= 0 {
            self.blend_rect_glass(x, y, w, h, tint, alpha);
            return;
        }
        for row in 0..h {
            let mut inset = 0i32;
            if round_top {
                inset = inset.max(rounded_inset(row as i32, r));
            }
            if round_bottom {
                inset = inset.max(rounded_inset((h - 1 - row) as i32, r));
            }
            let seg_x = x + inset.max(0) as usize;
            let seg_w = w.saturating_sub(2 * inset.max(0) as usize);
            if seg_w > 0 {
                self.blend_rect_glass(seg_x, y + row, seg_w, 1, tint, alpha);
            }
        }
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

    fn glyph(&mut self, font_id: u8, ch: char, px: u16) -> Glyph {
        let key = (font_id, ch, px);
        if let Some(g) = self.glyph_cache.get(&key) {
            return g.clone();
        }
        // Borrow the font only for the rasterize call (owned results),
        // never clone it: fontdue's Font carries an internal cache and
        // cloning it per glyph is quadratic.
        let (m, alpha) = {
            let font = match font_id {
                1 => &self.font_bold,
                2 => &self.font_mono,
                _ => &self.font_ui,
            };
            font.rasterize(ch, px as f32)
        };
        let g = Glyph {
            w: m.width as u16,
            h: m.height as u16,
            xmin: m.xmin as i16,
            ymin: m.ymin as i16,
            advance: m.advance_width,
            alpha,
        };
        self.glyph_cache.insert(key, g.clone());
        g
    }

    /// Text with transparent background: TrueType glyphs alpha-blended
    /// over whatever is already drawn in the back buffer.
    pub fn draw_text(&mut self, x: usize, y: usize, text: &str, color: Color, scale: usize) {
        self.draw_text_font(x, y, text, color, scale_to_px(scale.max(1)), 0);
    }

    pub fn draw_text_bold(&mut self, x: usize, y: usize, text: &str, color: Color, scale: usize) {
        self.draw_text_font(x, y, text, color, scale_to_px(scale.max(1)), 1);
    }

    /// Alpha-blend a cached glyph into the back buffer (fast row paths
    /// per pixel format; one dirty-mark for the whole glyph).
    fn blend_glyph(&mut self, gx0: i32, gy0: i32, g: &Glyph, color: Color) {
        let x0 = gx0.max(0);
        let y0 = gy0.max(0);
        let x1 = (gx0 + g.w as i32).min(self.width as i32);
        let y1 = (gy0 + g.h as i32).min(self.height as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let (r, gr, b) = color;
        match self.format {
            PixelFormat::Bgr if self.bpp >= 3 => {
                for yy in y0..y1 {
                    let arow = ((yy - gy0) as usize) * g.w as usize;
                    let mut idx = (yy as usize * self.stride + x0 as usize) * self.bpp;
                    for xx in x0..x1 {
                        let a = g.alpha[arow + (xx - gx0) as usize] as u32;
                        if a == 255 {
                            self.back[idx] = b;
                            self.back[idx + 1] = gr;
                            self.back[idx + 2] = r;
                        } else if a > 0 {
                            let ia = 255 - a;
                            self.back[idx] = ((b as u32 * a + self.back[idx] as u32 * ia) / 255) as u8;
                            self.back[idx + 1] = ((gr as u32 * a + self.back[idx + 1] as u32 * ia) / 255) as u8;
                            self.back[idx + 2] = ((r as u32 * a + self.back[idx + 2] as u32 * ia) / 255) as u8;
                        }
                        idx += self.bpp;
                    }
                }
            }
            PixelFormat::Rgb if self.bpp >= 3 => {
                for yy in y0..y1 {
                    let arow = ((yy - gy0) as usize) * g.w as usize;
                    let mut idx = (yy as usize * self.stride + x0 as usize) * self.bpp;
                    for xx in x0..x1 {
                        let a = g.alpha[arow + (xx - gx0) as usize] as u32;
                        if a == 255 {
                            self.back[idx] = r;
                            self.back[idx + 1] = gr;
                            self.back[idx + 2] = b;
                        } else if a > 0 {
                            let ia = 255 - a;
                            self.back[idx] = ((r as u32 * a + self.back[idx] as u32 * ia) / 255) as u8;
                            self.back[idx + 1] = ((gr as u32 * a + self.back[idx + 1] as u32 * ia) / 255) as u8;
                            self.back[idx + 2] = ((b as u32 * a + self.back[idx + 2] as u32 * ia) / 255) as u8;
                        }
                        idx += self.bpp;
                    }
                }
            }
            PixelFormat::U8 => {
                let v = ((r as u16 + gr as u16 + b as u16) / 3) as u8;
                for yy in y0..y1 {
                    let arow = ((yy - gy0) as usize) * g.w as usize;
                    let mut idx = (yy as usize * self.stride + x0 as usize) * self.bpp;
                    for xx in x0..x1 {
                        let a = g.alpha[arow + (xx - gx0) as usize] as u32;
                        if a == 255 {
                            self.back[idx] = v;
                        } else if a > 0 {
                            let ia = 255 - a;
                            self.back[idx] = ((v as u32 * a + self.back[idx] as u32 * ia) / 255) as u8;
                        }
                        idx += self.bpp;
                    }
                }
            }
            _ => {
                for yy in y0..y1 {
                    for xx in x0..x1 {
                        let a = g.alpha[((yy - gy0) as usize) * g.w as usize + (xx - gx0) as usize];
                        if a > 0 {
                            self.blend_pixel(xx as usize, yy as usize, color, a);
                        }
                    }
                }
            }
        }
        self.mark_dirty(x0 as usize, y0 as usize, (x1 - x0) as usize, (y1 - y0) as usize);
    }

    pub fn draw_text_font(&mut self, x: usize, y: usize, text: &str, color: Color, px: u16, font_id: u8) {
        let mut cx = x as f32;
        let baseline = y as i32 + (px as i32 * 4 / 5);
        for ch in text.chars() {
            if ch == '\n' {
                continue;
            }
            let g = self.glyph(font_id, ch, px);
            let gx0 = (cx + 0.5) as i32 + g.xmin as i32;
            let gy0 = baseline - (g.ymin as i32 + g.h as i32);
            self.blend_glyph(gx0, gy0, &g, color);
            cx += g.advance;
        }
    }

    /// One console-style glyph cell, optionally with an opaque background.
    pub fn draw_cell_px(&mut self, x: usize, y: usize, c: char, color: Color, scale: usize, bg: Option<Color>) {
        let scale = scale.max(1);
        let cell = (8 * scale) as i32;
        if let Some(bg) = bg {
            self.fill_rect(x, y, cell as usize, cell as usize, bg);
        }
        let px = ((cell * 15) / 16).max(6) as u16;
        let g = self.glyph(2, c, px);
        let gx0 = x as i32 + ((cell - (g.advance + 0.5) as i32) / 2).max(0) + g.xmin as i32;
        let baseline = y as i32 + cell * 3 / 4;
        let gy0 = baseline - (g.ymin as i32 + g.h as i32);
        self.blend_glyph(gx0, gy0, &g, color);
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

    /// Rasterize every glyph the UI can need, once, so redraws never
    /// rasterize again.
    pub fn prewarm_glyphs(&mut self) {
        // UI/bold full ASCII at the sizes the chrome actually uses,
        // clock digits at 54px, mono grid at 15px. Anything else
        // rasterizes once on first use and is cached thereafter.
        for px in [14u16, 18, 24] {
            for cp in 32u8..=126 {
                let _ = self.glyph(0, cp as char, px);
            }
        }
        for ch in "0123456789: ".chars() {
            let _ = self.glyph(0, ch, 54);
        }
        for cp in 32u8..=126 {
            let _ = self.glyph(2, cp as char, 15);
        }
        crate::serial_println!("display: glyph cache warmed ({} glyphs)", self.glyph_cache.len());
    }

    /// Radial alpha glow (fast row-wise blending over the back buffer).
    fn blend_disc_glow(&mut self, cx: i32, cy: i32, r_inner: i32, r_outer: i32, color: Color) {
        let (cr, cg, cb) = color;
        for yy in (cy - r_outer)..=(cy + r_outer) {
            if yy < 0 || yy >= self.height as i32 {
                continue;
            }
            let dy = yy - cy;
            let x_start = (cx - r_outer).max(0);
            let x_end = (cx + r_outer).min(self.width as i32 - 1);
            let mut idx = (yy as usize * self.stride + x_start as usize) * self.bpp;
            for xx in x_start..=x_end {
                let dx = xx - cx;
                let d2 = dx * dx + dy * dy;
                if d2 <= r_outer * r_outer && xx >= 0 && (xx as usize) < self.width && idx + self.bpp <= self.back.len() {
                    let dist = isqrt(d2 as u32) as i32;
                    let alpha: u32 = if dist <= r_inner {
                        255
                    } else {
                        (((r_outer - dist) * 160) / (r_outer - r_inner).max(1)).clamp(0, 160) as u32
                    };
                    if alpha == 255 {
                        match self.format {
                            PixelFormat::Rgb => {
                                self.back[idx] = cr;
                                if self.bpp > 1 { self.back[idx + 1] = cg; }
                                if self.bpp > 2 { self.back[idx + 2] = cb; }
                            }
                            PixelFormat::Bgr => {
                                self.back[idx] = cb;
                                if self.bpp > 1 { self.back[idx + 1] = cg; }
                                if self.bpp > 2 { self.back[idx + 2] = cr; }
                            }
                            _ => {}
                        }
                    } else if alpha > 0 {
                        let ia = 255 - alpha;
                        match self.format {
                            PixelFormat::Rgb => {
                                self.back[idx] = ((cr as u32 * alpha + self.back[idx] as u32 * ia) / 255) as u8;
                                if self.bpp > 1 { self.back[idx + 1] = ((cg as u32 * alpha + self.back[idx + 1] as u32 * ia) / 255) as u8; }
                                if self.bpp > 2 { self.back[idx + 2] = ((cb as u32 * alpha + self.back[idx + 2] as u32 * ia) / 255) as u8; }
                            }
                            PixelFormat::Bgr => {
                                self.back[idx] = ((cb as u32 * alpha + self.back[idx] as u32 * ia) / 255) as u8;
                                if self.bpp > 1 { self.back[idx + 1] = ((cg as u32 * alpha + self.back[idx + 1] as u32 * ia) / 255) as u8; }
                                if self.bpp > 2 { self.back[idx + 2] = ((cr as u32 * alpha + self.back[idx + 2] as u32 * ia) / 255) as u8; }
                            }
                            _ => {}
                        }
                    }
                }
                idx += self.bpp;
            }
        }
        self.mark_dirty(
            (cx - r_outer).max(0) as usize,
            (cy - r_outer).max(0) as usize,
            (2 * r_outer) as usize,
            (2 * r_outer) as usize,
        );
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
        self.blend_disc_glow(sx, sy, 58, 110, THEME_SUN);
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
        // Fill any real-framebuffer area outside the logical cap with
        // the ground colour so no bootloader leftovers show.
        if self.real_width > self.width {
            self.fill_real_rect(self.width, 0, self.real_width - self.width, self.real_height, THEME_GROUND);
        }
        if self.real_height > self.height {
            self.fill_real_rect(0, self.height, self.width, self.real_height - self.height, THEME_GROUND);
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
    let _ = with_display(|d| {
        d.prewarm_glyphs();
        d.dimensions()
    });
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
