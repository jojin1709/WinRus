//! Framebuffer text console (font8x8, scaled) + PS/2 mouse cursor.
//!
//! The console owns the BootInfo framebuffer exclusively. All access goes
//! through `with_console`, which disables interrupts, so key/mouse IRQ
//! handlers and exception handlers can safely draw/log without races on
//! this single CPU. No heap is used (memory management is Milestone 3).

use bootloader_api::info::{FrameBufferInfo, PixelFormat};
use core::ptr::addr_of_mut;

pub type Color = (u8, u8, u8);
pub const WHITE: Color = (255, 255, 255);
pub const BLACK: Color = (0, 0, 0);
pub const RED: Color = (255, 90, 90);
pub const GREEN: Color = (120, 255, 140);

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

pub struct Console {
    buffer: &'static mut [u8],
    width: usize,
    height: usize,
    stride: usize,
    bpp: usize,
    format: PixelFormat,
    scale: usize,
    cols: usize,
    /// Usable text rows (total rows - 2 reserved status rows at the bottom).
    rows: usize,
    col: usize,
    row: usize,
    mouse_x: usize,
    mouse_y: usize,
    cursor_saved: [u8; CURSOR_H * CURSOR_W * 4],
    cursor_drawn: bool,
}

static mut CONSOLE: Option<Console> = None;

fn glyph_for(c: char) -> [u8; 8] {
    font8x8::BASIC_UNICODE
        .iter()
        .find(|entry| entry.0 == c)
        .map(|entry| entry.1)
        .unwrap_or([0; 8])
}

impl Console {
    pub fn new(buffer: &'static mut [u8], info: FrameBufferInfo) -> Self {
        let scale = if info.width >= 900 {
            3
        } else if info.width >= 480 {
            2
        } else {
            1
        };
        let cell = 8 * scale;
        let total_rows = (info.height / cell).max(3);
        Console {
            buffer,
            width: info.width,
            height: info.height,
            stride: info.stride,
            bpp: info.bytes_per_pixel,
            format: info.pixel_format,
            scale,
            cols: (info.width / cell).max(1),
            rows: total_rows - 2,
            col: 0,
            row: 0,
            mouse_x: info.width / 2,
            mouse_y: info.height / 2,
            cursor_saved: [0; CURSOR_H * CURSOR_W * 4],
            cursor_drawn: false,
        }
    }

    pub fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Clear the whole framebuffer (bootloader leftovers) and home cursor.
    pub fn clear_screen(&mut self) {
        for byte in self.buffer.iter_mut() {
            *byte = 0;
        }
        self.col = 0;
        self.row = 0;
        self.cursor_drawn = false;
    }

    fn put_pixel(&mut self, x: usize, y: usize, (r, g, b): Color) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = (y * self.stride + x) * self.bpp;
        if idx + self.bpp > self.buffer.len() {
            return;
        }
        let px = &mut self.buffer[idx..idx + self.bpp];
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
    }

    fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: Color) {
        for yy in y..y + h {
            for xx in x..x + w {
                self.put_pixel(xx, yy, color);
            }
        }
    }

    fn draw_cell(&mut self, col: usize, row: usize, c: char, color: Color) {
        let cell = 8 * self.scale;
        let x0 = col * cell;
        let y0 = row * cell;
        self.fill_rect(x0, y0, cell, cell, BLACK);
        let glyph = glyph_for(c);
        // font8x8 layout: byte = row, LSB = leftmost pixel.
        for gy in 0..8usize {
            let row_bits = glyph[gy];
            for gx in 0..8usize {
                if row_bits & (1 << gx) != 0 {
                    for dy in 0..self.scale {
                        for dx in 0..self.scale {
                            self.put_pixel(x0 + gx * self.scale + dx, y0 + gy * self.scale + dy, color);
                        }
                    }
                }
            }
        }
    }

    fn scroll_up(&mut self) {
        // Shift only the text area; the two reserved status rows at the
        // bottom are never scrolled over.
        let cell = 8 * self.scale;
        let shift = cell * self.stride * self.bpp;
        let text_bytes = self.rows * shift;
        if shift < text_bytes && text_bytes <= self.buffer.len() {
            self.buffer.copy_within(shift..text_bytes, 0);
            for byte in &mut self.buffer[text_bytes - shift..text_bytes] {
                *byte = 0;
            }
        }
        self.row = self.rows.saturating_sub(1);
    }

    fn newline(&mut self) {
        self.col = 0;
        self.row += 1;
        if self.row >= self.rows {
            self.scroll_up();
        }
    }

    pub fn write_char(&mut self, c: char) {
        // Hide the cursor first: text is drawn over the restored
        // background, then the cursor is re-saved and redrawn on top.
        // This keeps typed text intact when the cursor sits over it.
        let was_drawn = self.hide_cursor();
        self.write_char_raw(c);
        self.show_cursor(was_drawn);
    }

    fn write_char_raw(&mut self, c: char) {
        match c {
            '\n' => self.newline(),
            '\r' => {}
            _ => {
                if self.col >= self.cols {
                    self.newline();
                }
                // Redraw cell first if the mouse cursor is hiding it; the
                // restored background is underneath, and draw_cell then
                // paints over the cell area with the new character.
                self.draw_cell(self.col, self.row, c, WHITE);
                self.col += 1;
                if self.col >= self.cols {
                    self.newline();
                }
            }
        }
    }

    pub fn write_str(&mut self, s: &str) {
        let was_drawn = self.hide_cursor();
        for c in s.chars() {
            self.write_char_raw(c);
        }
        self.show_cursor(was_drawn);
    }

    pub fn backspace(&mut self) {
        let was_drawn = self.hide_cursor();
        self.backspace_raw();
        self.show_cursor(was_drawn);
    }

    fn backspace_raw(&mut self) {
        if self.col > 0 {
            self.col -= 1;
        } else if self.row > 0 {
            self.row -= 1;
            self.col = self.cols - 1;
        } else {
            return;
        }
        self.draw_cell(self.col, self.row, ' ', WHITE);
    }

    /// Write the persistent status line (first reserved row at the
    /// bottom). The whole line is cleared first, so no remnants of any
    /// previous message can show through.
    pub fn write_status(&mut self, msg: &str, color: Color) {
        let was_drawn = self.hide_cursor();
        self.write_status_raw(self.rows, msg, color);
        self.show_cursor(was_drawn);
    }

    /// Write the transient event line (second reserved row, for clicks
    /// and alerts). Also cleared first; never touches the status line.
    pub fn write_event(&mut self, msg: &str, color: Color) {
        let was_drawn = self.hide_cursor();
        self.write_status_raw(self.rows + 1, msg, color);
        self.show_cursor(was_drawn);
    }

    fn write_status_raw(&mut self, row: usize, msg: &str, color: Color) {
        let cell = 8 * self.scale;
        self.fill_rect(0, row * cell, self.width, cell, BLACK);
        for (i, c) in msg.chars().enumerate() {
            if i >= self.cols {
                break;
            }
            self.draw_cell(i, row, c, color);
        }
    }

    // ---------------------------------------------------------- mouse cursor

    fn hide_cursor(&mut self) -> bool {
        let was_drawn = self.cursor_drawn;
        if was_drawn {
            self.cursor_restore();
        }
        was_drawn
    }

    fn show_cursor(&mut self, was_drawn: bool) {
        if was_drawn {
            self.mouse_draw();
        }
    }

    fn cursor_save(&mut self) {
        if self.bpp > 4 {
            return;
        }
        for row in 0..CURSOR_H {
            let y = self.mouse_y + row;
            if y >= self.height {
                break;
            }
            let src = (y * self.stride + self.mouse_x) * self.bpp;
            let w = CURSOR_W * self.bpp;
            if src + w <= self.buffer.len() {
                let dst = row * CURSOR_W * self.bpp;
                self.cursor_saved[dst..dst + w].copy_from_slice(&self.buffer[src..src + w]);
            }
        }
    }

    fn cursor_restore(&mut self) {
        if self.bpp > 4 || !self.cursor_drawn {
            return;
        }
        for row in 0..CURSOR_H {
            let y = self.mouse_y + row;
            if y >= self.height {
                break;
            }
            let dst = (y * self.stride + self.mouse_x) * self.bpp;
            let w = CURSOR_W * self.bpp;
            let src = row * CURSOR_W * self.bpp;
            if dst + w <= self.buffer.len() {
                self.buffer[dst..dst + w].copy_from_slice(&self.cursor_saved[src..src + w]);
            }
        }
        self.cursor_drawn = false;
    }

    pub fn mouse_draw(&mut self) {
        if self.bpp > 4 {
            return;
        }
        self.cursor_save();
        for (y, line) in CURSOR_BITMAP.iter().enumerate() {
            for (x, ch) in line.bytes().enumerate() {
                if ch == b'#' {
                    self.put_pixel(self.mouse_x + x, self.mouse_y + y, WHITE);
                }
            }
        }
        self.cursor_drawn = true;
    }

    /// Move the mouse cursor by a PS/2 relative delta. Returns new (x, y).
    pub fn mouse_move_rel(&mut self, dx: i32, dy: i32) -> (usize, usize) {
        self.cursor_restore();
        let max_x = self.width.saturating_sub(CURSOR_W + 1);
        let max_y = self.height.saturating_sub(CURSOR_H + 1);
        let nx = (self.mouse_x as i64 + dx as i64).clamp(0, max_x as i64) as usize;
        let ny = (self.mouse_y as i64 + dy as i64).clamp(0, max_y as i64) as usize;
        self.mouse_x = nx;
        self.mouse_y = ny;
        self.mouse_draw();
        (self.mouse_x, self.mouse_y)
    }

}

pub fn init(buffer: &'static mut [u8], info: FrameBufferInfo) {
    crate::serial::with_disabled(|| unsafe {
        *addr_of_mut!(CONSOLE) = Some(Console::new(buffer, info));
    });
}

pub fn with_console<R>(f: impl FnOnce(&mut Console) -> R) -> Option<R> {
    crate::serial::with_disabled(|| unsafe {
        (*addr_of_mut!(CONSOLE)).as_mut().map(f)
    })
}

pub fn banner(msg: &str) {
    let _ = with_console(|c| c.write_event(msg, RED));
}

pub fn status(msg: &str, color: Color) {
    let _ = with_console(|c| c.write_status(msg, color));
}
