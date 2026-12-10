//! Milestone 5: window manager, taskbar, start menu.
//!
//! Windows can be dragged (title bar), resized (right/bottom edges),
//! minimized, maximized/restored and closed; clicking raises a window
//! to the front (z-order = Vec order, focused window is last drawn).
//! Look: original Win7-*style* glass (alpha-blended title bars/taskbar
//! over the wallpaper) with our own indigo/teal/amber theme, icons and
//! logo — no Microsoft assets. Every visible button works: title-bar
//! min/max/close, taskbar window buttons, start button + menu items
//! (Text Window, About, Clock, Restart, Shut Down), desktop icons.
//!
//! Drawing model: structural changes (move/resize/min/max/close/raise/
//! menu) recompose the desktop into the back buffer (wallpaper cache
//! memcpy + windows in z-order + taskbar + menu + cursor) and present;
//! per-keystroke text updates redraw only the affected cells; the clock
//! redraws only its own rectangle once per second.

use alloc::vec::Vec;
use core::fmt::Write as _;
use core::ptr::addr_of_mut;

use crate::display::{Color, Display, BLACK, WHITE};
use crate::{memory, rtc, serial_println};

pub const TASKBAR_H: i32 = 40;
const TITLE_H: i32 = 30;
const MIN_W: i32 = 280;
const MIN_H: i32 = 180;
const CELL: i32 = 16; // text cell px (scale 2, smaller window font since M6-fix)
const TEXT_BG: Color = (16, 18, 24);
const CLIENT_BG: Color = (24, 28, 38);
const GLASS_ACTIVE: Color = (32, 52, 96);
const GLASS_INACTIVE: Color = (52, 56, 66);
const TASKBAR_COLOR: Color = (16, 22, 34);
const ACCENT: Color = (255, 176, 66);
const PAPER: Color = (240, 244, 255);
const DIM: Color = (170, 182, 205);
const BORDER_ACTIVE: Color = (90, 140, 220);
const BORDER_INACTIVE: Color = (70, 74, 84);

// Layout constants shared with the host test harness (src/main.rs test5).
const START_BTN: (i32, i32, i32, i32) = (8, 6, 112, 28); // x, y-offset in taskbar, w, h
const TASKBTN_X0: i32 = 132;
const TASKBTN_STRIDE: i32 = 176;
const TASKBTN_W: i32 = 168;
const MENU_W: i32 = 300;
const MENU_H: i32 = 272;
const MENU_X: i32 = 8;
const ICON_TEXT: (i32, i32, i32, i32) = (24, 24, 64, 100);
const ICON_ABOUT: (i32, i32, i32, i32) = (24, 132, 64, 100);

fn menu_y(screen_h: i32) -> i32 {
    screen_h - TASKBAR_H - MENU_H - 8
}
fn menu_item_rect(i: usize, screen_h: i32) -> (i32, i32, i32, i32) {
    (MENU_X + 8, menu_y(screen_h) + 56 + (i as i32) * 34, MENU_W - 16, 32)
}
fn taskbar_y(screen_h: i32) -> i32 {
    screen_h - TASKBAR_H
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WinKind {
    Text,
    About,
    Clock,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MenuAction {
    OpenText,
    OpenAbout,
    OpenClock,
    Separator,
    Restart,
    Shutdown,
}

const MENU_ITEMS: [(&str, MenuAction); 6] = [
    ("Text Window", MenuAction::OpenText),
    ("About WinRus", MenuAction::OpenAbout),
    ("Clock", MenuAction::OpenClock),
    ("", MenuAction::Separator),
    ("Restart", MenuAction::Restart),
    ("Shut Down", MenuAction::Shutdown),
];

#[derive(Clone, Copy)]
pub struct Window {
    id: u32,
    title: &'static str,
    kind: WinKind,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    saved: Option<(i32, i32, i32, i32)>,
    maximized: bool,
    minimized: bool,
}

impl Window {
    fn new(id: u32, kind: WinKind) -> Self {
        let (title, x, y, w, h) = match kind {
            WinKind::Text => ("Text Window", 96, 72, 640, 420),
            WinKind::About => ("About WinRus", 420, 140, 520, 360),
            WinKind::Clock => ("Clock", 470, 170, 460, 260),
        };
        Window {
            id,
            title,
            kind,
            x,
            y,
            w,
            h,
            saved: None,
            maximized: false,
            minimized: false,
        }
    }
    fn client_rect(&self) -> (i32, i32, i32, i32) {
        (self.x, self.y + TITLE_H, self.w, self.h - TITLE_H)
    }
    fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    Move { id: u32, off_x: i32, off_y: i32 },
    Resize { id: u32, east: bool, south: bool, start_rect: (i32, i32, i32, i32), start_cx: i32, start_cy: i32 },
}

pub struct WindowManager {
    windows: Vec<Window>,
    focused: Option<u32>,
    next_id: u32,
    start_open: bool,
    hover: Option<usize>,
    drag: Drag,
    prev_buttons: u8,
    // Text window grid (character cells).
    grid: Vec<char>,
    grid_cols: usize,
    grid_rows: usize,
    grid_client_w: i32,
    grid_client_h: i32,
    text_col: usize,
    text_row: usize,
    caret_visible: bool,
}

static mut WM: Option<WindowManager> = None;

/// Caller must hold interrupts disabled (event handlers already do;
/// init/compose run before `sti` or inside `with_display`).
unsafe fn wm_mut() -> &'static mut WindowManager {
    unsafe { (*addr_of_mut!(WM)).as_mut().expect("WM not initialized") }
}

impl WindowManager {
    fn new() -> Self {
        // Default text window client is 640 x (420-30); grid 26x16 cells.
        let mut wm = WindowManager {
            windows: Vec::new(),
            focused: None,
            next_id: 1,
            start_open: false,
            hover: None,
            drag: Drag::None,
            prev_buttons: 0,
            grid: alloc::vec![' '; 39 * 24],
            grid_cols: 39,
            grid_rows: 24,
            grid_client_w: 640 - 8,
            grid_client_h: 420 - TITLE_H,
            text_col: 0,
            text_row: 0,
            caret_visible: true,
        };
        let text = Window::new(wm.next_id, WinKind::Text);
        wm.next_id += 1;
        wm.focused = Some(text.id);
        wm.windows.push(text);
        wm
    }

    fn find_pos(&self, id: u32) -> Option<usize> {
        self.windows.iter().position(|w| w.id == id)
    }
    fn text_window(&self) -> Option<Window> {
        self.windows.iter().find(|w| w.kind == WinKind::Text).copied()
    }
    fn raise(&mut self, idx: usize) {
        let win = self.windows.remove(idx);
        self.windows.push(win);
    }
    fn focus_window(&mut self, idx: usize) {
        let was = self.focused;
        self.raise(idx);
        let id = self.windows.last().unwrap().id;
        self.focused = Some(id);
        if was != Some(id) {
            serial_println!("WM focus id={id}");
        }
    }

    fn write_grid_str(&mut self, s: &str) {
        for c in s.chars() {
            if c == '\n' {
                self.text_col = 0;
                self.text_row += 1;
                if self.text_row >= self.grid_rows {
                    self.scroll_grid();
                    self.text_row = self.grid_rows - 1;
                }
                continue;
            }
            if self.text_col >= self.grid_cols {
                self.text_col = 0;
                self.text_row += 1;
                if self.text_row >= self.grid_rows {
                    self.scroll_grid();
                    self.text_row = self.grid_rows - 1;
                }
            }
            if self.text_row < self.grid_rows {
                self.grid[self.text_row * self.grid_cols + self.text_col] = c;
            }
            self.text_col += 1;
        }
    }

    fn scroll_grid(&mut self) {
        let (cols, rows) = (self.grid_cols, self.grid_rows);
        if rows == 0 || cols == 0 {
            return;
        }
        for r in 1..rows {
            for c in 0..cols {
                self.grid[(r - 1) * cols + c] = self.grid[r * cols + c];
            }
        }
        for c in 0..cols {
            self.grid[(rows - 1) * cols + c] = ' ';
        }
    }

    fn sync_text_grid(&mut self, d: &Display) {
        let Some(win) = self.text_window() else { return };
        let (_, _, cw, ch) = win.client_rect();
        if cw == self.grid_client_w && ch == self.grid_client_h && !self.grid.is_empty() {
            return;
        }
        let cols = ((cw.max(CELL)) / CELL).max(1) as usize;
        let rows = ((ch.max(CELL)) / CELL).max(1) as usize;
        let mut new_grid = alloc::vec![' '; cols * rows];
        for r in 0..rows.min(self.grid_rows) {
            for c in 0..cols.min(self.grid_cols) {
                new_grid[r * cols + c] = self.grid[r * self.grid_cols + c];
            }
        }
        self.grid = new_grid;
        self.grid_cols = cols;
        self.grid_rows = rows;
        self.grid_client_w = cw;
        self.grid_client_h = ch;
        self.text_col = self.text_col.min(cols - 1);
        self.text_row = self.text_row.min(rows - 1);
        let _ = d;
    }
}

pub fn init() {
    crate::serial::with_disabled(|| unsafe {
        *addr_of_mut!(WM) = Some(WindowManager::new());
    });
    let wm = unsafe { wm_mut() };
    wm.write_grid_str("WinRus terminal - Milestone 5\n");
    wm.write_grid_str("Type here. Backspace + Enter work.\n");
    wm.write_grid_str("Open About / Clock from Start menu.\n");
    serial_println!("WM init: Text window id=1 open, focused");
}

// ------------------------------------------------------------ drawing helpers

fn draw_logo(d: &mut Display, x: i32, y: i32, size: i32) {
    let r = (size / 5).max(2);
    let q = size / 4;
    let centers = [
        (x + q, y + q, (255, 110, 90)),
        (x + 3 * q, y + q, (255, 176, 66)),
        (x + q, y + 3 * q, (120, 255, 190)),
        (x + 3 * q, y + 3 * q, (80, 180, 255)),
    ];
    for (cx, cy, color) in centers {
        d.disc(cx, cy, r, color);
    }
    d.disc(x + size / 2, y + size / 2, (size / 8).max(1), PAPER);
}

fn draw_desktop_icons(d: &mut Display) {
    for (icon, label) in [(ICON_TEXT, "Text"), (ICON_ABOUT, "About")] {
        let (x, y, _, _) = icon;
        d.blend_rect(x as usize + 4, y as usize, 56, 56, (24, 30, 46), 190);
        d.outline_rect(x as usize + 4, y as usize, 56, 56, (188, 198, 220), 1);
        match label {
            "Text" => {
                let (px, py) = (x + 22, y + 12);
                d.outline_rect(px as usize, py as usize, 20, 30, PAPER, 1);
                for i in 0..3 {
                    d.fill_rect((px + 4) as usize, (py + 8 + i * 7) as usize, 12, 2, DIM);
                }
            }
            _ => {
                d.disc(x + 32, y + 28, 12, (120, 255, 190));
                d.draw_text((x + 29) as usize, (y + 19) as usize, "i", (10, 26, 20), 2);
            }
        }
        let label_w = (label.len() * 8) as i32;
        d.draw_text((x + 32 - label_w / 2) as usize, (y + 62) as usize, label, PAPER, 1);
    }
}

fn draw_cell_at(d: &mut Display, wm: &WindowManager, win: &Window, col: usize, row: usize, caret: bool) {
    if col >= wm.grid_cols || row >= wm.grid_rows {
        return;
    }
    let (cx, cy, _, _) = win.client_rect();
    let ch = wm.grid[row * wm.grid_cols + col];
    let bg = if caret && wm.caret_visible {
        Color::from((84, 64, 24))
    } else {
        TEXT_BG
    };
    d.draw_cell_px(
        (cx as usize) + col * CELL as usize,
        (cy as usize) + row * CELL as usize,
        ch,
        PAPER,
        2,
        Some(bg),
    );
}

fn draw_text_client(d: &mut Display, wm: &WindowManager, win: &Window) {
    for r in 0..wm.grid_rows {
        for c in 0..wm.grid_cols {
            draw_cell_at(d, wm, win, c, r, false);
        }
    }
    if wm.caret_visible {
        draw_cell_at(d, wm, win, wm.text_col, wm.text_row, true);
    }
}

struct BufWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}
impl core::fmt::Write for BufWriter<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.bytes() {
            if self.pos < self.buf.len() {
                self.buf[self.pos] = b;
                self.pos += 1;
            }
        }
        Ok(())
    }
}

fn about_line(d: &mut Display, cx: i32, y: &mut i32, text: &str, color: Color, scale: usize) {
    d.draw_text((cx + 18) as usize, *y as usize, text, color, scale);
    *y += (30 * scale / 2 + 8) as i32;
}

fn draw_about_content(d: &mut Display, wm: &mut WindowManager, win: &Window) {
    let (cx, cy, cw, _) = win.client_rect();
    let mut y = cy + 20;
    about_line(d, cx, &mut y, "WinRus OS", PAPER, 3);
    about_line(d, cx, &mut y, "Window Manager - Milestone 5", (120, 255, 190), 2);
    y += 6;
    about_line(d, cx, &mut y, "Drag the title bar to move a window.", DIM, 2);
    about_line(d, cx, &mut y, "Drag right/bottom edges to resize.", DIM, 2);
    about_line(d, cx, &mut y, "Buttons: minimize, maximize, close.", DIM, 2);
    about_line(d, cx, &mut y, "Taskbar buttons switch windows.", DIM, 2);
    d.fill_rect((cx + 18) as usize, y as usize, (cw - 36).max(0) as usize, 2, (70, 80, 100));
    y += 14;
    // Hardware clock line (real RTC data).
    let dt = rtc::read();
    let mut buf = [0u8; 64];
    let mut wtr = BufWriter { buf: &mut buf, pos: 0 };
    let _ = write!(wtr, "Clock: {:04}-{:02}-{:02} {:02}:{:02}:{:02}", dt.year, dt.month, dt.day, dt.hour, dt.min, dt.sec);
    let s = core::str::from_utf8(&wtr.buf[..wtr.pos]).unwrap_or("");
    let s_owned: &[u8] = &wtr.buf[..wtr.pos];
    let _ = s;
    let s2 = core::str::from_utf8(s_owned).unwrap_or("");
    about_line(d, cx, &mut y, s2, PAPER, 2);
    // Memory stats (real allocator numbers).
    let mut buf2 = [0u8; 64];
    let mut wtr2 = BufWriter { buf: &mut buf2, pos: 0 };
    let total = memory::total_frames();
    let _ = write!(wtr2, "Frames: {} ({} MiB usable RAM)", total, total * 4 / 1024);
    let s3 = core::str::from_utf8(&wtr2.buf[..wtr2.pos]).unwrap_or("");
    about_line(d, cx, &mut y, s3, PAPER, 2);
    about_line(d, cx, &mut y, "Heap: 8 MiB at 0xFFFF900000000000", DIM, 2);
    let _ = wm;
    // Rocket sprite (transparent pixels) bottom-right of the client area.
    const ROCKET: [&str; 13] = [
        ".......RR",
        "......RWWR",
        ".....RWWBWR",
        "....RWWBBWWR",
        "....RWWBBWWR",
        "....RWWWWWR",
        "...RRWWWWRR",
        "..RR.WW.OWO.RR",
        "..R...OWO...R",
        ".....OOO...",
        "......O.O..",
        ".......O...",
        "...........",
    ];
    d.blit_sprite((cx + cw - 150).max(cx) as usize, (win.y + win.h - 120).max(cy) as usize, &ROCKET, 3);
}

fn draw_clock_content(d: &mut Display, win: &Window) {
    let (cx, cy, cw, ch) = win.client_rect();
    let dt = rtc::read();
    let mut buf = [0u8; 16];
    let n = rtc::format_time(&mut buf, &dt);
    let time_str = core::str::from_utf8(&buf[..n]).unwrap_or("00:00:00");
    let tw = (n * 8 * 6) as i32;
    d.draw_text(((cx + (cw - tw) / 2).max(cx)) as usize, (cy + 56) as usize, time_str, PAPER, 6);
    let mut buf2 = [0u8; 16];
    let n2 = rtc::format_date(&mut buf2, &dt);
    let date_str = core::str::from_utf8(&buf2[..n2]).unwrap_or("0000-00-00");
    let dw = (n2 * 8 * 2) as i32;
    d.draw_text(((cx + (cw - dw) / 2).max(cx)) as usize, (cy + 130) as usize, date_str, DIM, 2);
    d.draw_text((cx + 16) as usize, (cy + ch - 36).max(cy) as usize, "Hardware clock (CMOS RTC)", DIM, 1);
}

fn draw_taskbar_clock(d: &mut Display) {
    let (sw, sh) = d.dimensions();
    let y0 = (sh as i32 - TASKBAR_H) as usize;
    let x0 = sw.saturating_sub(170);
    d.restore_wallpaper_rect(x0, y0, sw - x0, TASKBAR_H as usize);
    d.blend_rect(x0, y0, sw - x0, TASKBAR_H as usize, TASKBAR_COLOR, 205);
    d.blend_rect(x0, y0, sw - x0, 2, WHITE, 60);
    let dt = rtc::read();
    let mut buf = [0u8; 16];
    let n = rtc::format_time(&mut buf, &dt);
    let s = core::str::from_utf8(&buf[..n]).unwrap_or("00:00:00");
    let tw = n * 16;
    d.draw_text(sw - tw - 14, y0 + 10, s, PAPER, 2);
}

fn draw_taskbar(d: &mut Display, wm: &WindowManager) {
    let (sw, sh) = d.dimensions();
    let y0 = (sh as i32 - TASKBAR_H) as usize;
    d.blend_rect(0, y0, sw, TASKBAR_H as usize, TASKBAR_COLOR, 205);
    d.blend_rect(0, y0, sw, 2, WHITE, 60);
    // Start button.
    let (bx, by, bw, bh) = (START_BTN.0 as usize, y0 + START_BTN.1 as usize, START_BTN.2 as usize, START_BTN.3 as usize);
    d.blend_rect(bx, by, bw, bh, if wm.start_open { ACCENT } else { (70, 90, 140) }, if wm.start_open { 235 } else { 170 });
    d.outline_rect(bx, by, bw, bh, (160, 170, 200), 1);
    draw_logo(d, (bx + 10) as i32, (by + 5) as i32, 18);
    d.draw_text(bx + 34, by + 7, "Start", PAPER, 2);
    // Window buttons (creation order).
    for (i, win) in wm.windows.iter().enumerate() {
        let bx = (TASKBTN_X0 + (i as i32) * TASKBTN_STRIDE) as usize;
        let by = y0 + 6;
        let alpha = if win.minimized {
            40
        } else if wm.focused == Some(win.id) {
            95
        } else {
            55
        };
        d.blend_rect(bx, by, TASKBTN_W as usize, 28, WHITE, alpha);
        if wm.focused == Some(win.id) && !win.minimized {
            d.fill_rect(bx, by + 28, TASKBTN_W as usize, 2, ACCENT);
        }
        let icon_color: Color = match win.kind {
            WinKind::Text => (120, 255, 190),
            WinKind::About => (255, 176, 66),
            WinKind::Clock => (255, 110, 90),
        };
        d.fill_rect(bx + 8, by + 8, 12, 12, icon_color);
        let mut tbuf = [0u8; 16];
        let title = win.title.as_bytes();
        let take = title.len().min(16);
        tbuf[..take].copy_from_slice(&title[..take]);
        let tstr = core::str::from_utf8(&tbuf[..take]).unwrap_or("");
        d.draw_text(bx + 26, by + 10, tstr, PAPER, 1);
    }
    draw_taskbar_clock(d);
    let _ = sh;
}

fn draw_start_menu(d: &mut Display, wm: &WindowManager) {
    let (sw, sh) = d.dimensions();
    let mx = MENU_X as usize;
    let my = menu_y(sh as i32) as usize;
    d.blend_rect(mx + 10, my + 12, MENU_W as usize, MENU_H as usize, BLACK, 90);
    d.blend_rect(mx, my, MENU_W as usize, MENU_H as usize, (20, 26, 40), 218);
    d.outline_rect(mx, my, MENU_W as usize, MENU_H as usize, (90, 140, 220), 1);
    draw_logo(d, (mx + 14) as i32, (my + 12) as i32, 24);
    d.draw_text(mx + 54, my + 10, "WinRus", PAPER, 3);
    d.draw_text(mx + 54, my + 38, "Guest", DIM, 1);
    for (i, (label, action)) in MENU_ITEMS.iter().enumerate() {
        let (ix, iy, iw, ih) = menu_item_rect(i, sh as i32);
        if *action == MenuAction::Separator {
            d.fill_rect((ix + 6) as usize, (iy + 15) as usize, (iw - 12) as usize, 1, (90, 100, 120));
            continue;
        }
        if wm.hover == Some(i) {
            d.blend_rect(ix as usize, iy as usize, iw as usize, ih as usize, WHITE, 55);
        }
        d.draw_text((ix + 14) as usize, (iy + 8) as usize, label, PAPER, 2);
    }
    let _ = sw;
}

fn draw_title_buttons(d: &mut Display, win: &Window) {
    let by = (win.y + 5) as usize;
    let buttons: [(i32, char); 3] = [
        (win.x + win.w - 112, '-'),
        (win.x + win.w - 76, 'M'),
        (win.x + win.w - 40, 'X'),
    ];
    for (bx, kind) in buttons {
        let (bxu, byu) = (bx as usize, by);
        let bg = if kind == 'X' { (200, 84, 72) } else { (255, 255, 255) };
        let alpha = if kind == 'X' { 215 } else { 40 };
        d.blend_rect(bxu, byu, 34, 20, bg, alpha);
        match kind {
            '-' => {
                d.fill_rect(bxu + 8, byu + 10, 18, 3, WHITE);
            }
            'M' => {
                if win.maximized {
                    d.outline_rect(bxu + 6, byu + 8, 16, 11, WHITE, 2);
                    d.outline_rect(bxu + 12, byu + 3, 16, 11, WHITE, 2);
                } else {
                    d.outline_rect(bxu + 8, byu + 5, 18, 12, WHITE, 2);
                }
            }
            _ => {
                for dy in 0..2 {
                    d.line((bxu + 10) as i32, (byu + 5 + dy) as i32, (bxu + 24) as i32, (byu + 15 + dy) as i32, WHITE);
                    d.line((bxu + 24) as i32, (byu + 5 + dy) as i32, (bxu + 10) as i32, (byu + 15 + dy) as i32, WHITE);
                }
            }
        }
    }
}

fn draw_window(d: &mut Display, wm: &mut WindowManager, win: &Window) {
    let focused = wm.focused == Some(win.id);
    // Soft shadow + frame.
    d.blend_rect((win.x + 10).max(0) as usize, (win.y + 12).max(0) as usize, win.w as usize, win.h as usize, BLACK, 80);
    d.fill_rect(win.x.max(0) as usize, win.y.max(0) as usize, win.w as usize, win.h as usize, (40, 44, 54));
    d.outline_rect(
        win.x.max(0) as usize,
        win.y.max(0) as usize,
        win.w as usize,
        win.h as usize,
        if focused { BORDER_ACTIVE } else { BORDER_INACTIVE },
        2,
    );
    // Glass title bar.
    let (tx, ty, tw) = (win.x + 2, win.y + 2, win.w - 4);
    d.blend_rect(tx.max(0) as usize, ty.max(0) as usize, tw as usize, (TITLE_H - 4) as usize, if focused { GLASS_ACTIVE } else { GLASS_INACTIVE }, if focused { 200 } else { 165 });
    d.blend_rect(tx.max(0) as usize, ty.max(0) as usize, tw as usize, 2, WHITE, 70);
    d.draw_text((win.x + 12) as usize, (win.y + 7) as usize, win.title, if focused { WHITE } else { (175, 180, 195) }, 2);
    draw_title_buttons(d, win);
    // Client area.
    let (cx, cy, cw, ch) = win.client_rect();
    d.fill_rect(cx.max(0) as usize, cy.max(0) as usize, cw.max(0) as usize, ch.max(0) as usize, CLIENT_BG);
    match win.kind {
        WinKind::Text => draw_text_client(d, wm, win),
        WinKind::About => draw_about_content(d, wm, win),
        WinKind::Clock => draw_clock_content(d, win),
    }
}

fn compose(d: &mut Display, wm: &mut WindowManager) {
    d.restore_wallpaper();
    draw_desktop_icons(d);
    let order: Vec<Window> = wm.windows.iter().filter(|w| !w.minimized).copied().collect();
    for win in order.iter() {
        draw_window(d, wm, win);
    }
    draw_taskbar(d, wm);
    if wm.start_open {
        draw_start_menu(d, wm);
    }
    d.mouse_draw();
    d.present();
}

pub fn compose_all() {
    let _ = crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        wm.sync_text_grid(d);
        compose(d, wm);
    });
}

// ------------------------------------------------------------------ actions

fn log_rect(wm: &WindowManager, id: u32) {
    if let Some(pos) = wm.find_pos(id) {
        let w = &wm.windows[pos];
        serial_println!("WM rect id={} {}x{}@{},{}", id, w.w, w.h, w.x, w.y);
    }
}

fn open_or_focus(wm: &mut WindowManager, kind: WinKind) -> u32 {
    if let Some(pos) = wm.windows.iter().position(|w| w.kind == kind) {
        let was_min = wm.windows[pos].minimized;
        wm.windows[pos].minimized = false;
        wm.focus_window(pos);
        if was_min {
            serial_println!("WM unminimize id={}", wm.windows.last().unwrap().id);
        }
        return wm.windows.last().unwrap().id;
    }
    let win = Window::new(wm.next_id, kind);
    wm.next_id += 1;
    let id = win.id;
    serial_println!(
        "WM open id={} kind={:?} rect={},{},{}x{}",
        id, kind, win.x, win.y, win.w, win.h
    );
    wm.windows.push(win);
    wm.focused = Some(id);
    id
}

fn toggle_maximize(wm: &mut WindowManager, id: u32, screen_w: i32, screen_h: i32) {
    let Some(pos) = wm.find_pos(id) else { return };
    let win = &mut wm.windows[pos];
    if win.maximized {
        if let Some(r) = win.saved.take() {
            (win.x, win.y, win.w, win.h) = r;
        }
        win.maximized = false;
        serial_println!("WM restore id={id}");
    } else {
        win.saved = Some((win.x, win.y, win.w, win.h));
        win.x = 0;
        win.y = 0;
        win.w = screen_w;
        win.h = screen_h - TASKBAR_H;
        win.maximized = true;
        serial_println!("WM maximize id={id}");
    }
    log_rect(wm, id);
}

fn close_window(wm: &mut WindowManager, id: u32) {
    if let Some(pos) = wm.find_pos(id) {
        wm.windows.remove(pos);
        serial_println!("WM close id={id}");
        if wm.focused == Some(id) {
            wm.focused = wm.windows.last().map(|w| w.id);
            if let Some(f) = wm.focused {
                serial_println!("WM focus id={f}");
            }
        }
    }
}

fn do_restart() -> ! {
    serial_println!("WM restart via keyboard controller reset pulse");
    unsafe {
        x86_64::instructions::port::Port::<u8>::new(0x64).write(0xFE);
    }
    loop {
        x86_64::instructions::hlt();
    }
}

fn do_shutdown() -> ! {
    serial_println!("WM shutdown via ACPI S5 (PM1a_CNT) + debug-exit fallback");
    unsafe {
        // QEMU piix4/Q35 PM1a_CNT defaults: SLP_EN (bit13) with S5 type.
        x86_64::instructions::port::Port::<u16>::new(0x604).write(0x2000);
        x86_64::instructions::port::Port::<u16>::new(0xB004).write(0x2000);
        x86_64::instructions::port::Port::<u16>::new(0x604).write(0x3C00);
        x86_64::instructions::port::Port::<u16>::new(0xB004).write(0x3C00);
        // Fallback that exits QEMU when isa-debug-exit is present.
        x86_64::instructions::port::Port::<u32>::new(0xF4).write(0x10);
    }
    loop {
        x86_64::instructions::hlt();
    }
}

fn do_menu_action(d: &mut Display, wm: &mut WindowManager, action: MenuAction) {
    match action {
        MenuAction::OpenText => {
            open_or_focus(wm, WinKind::Text);
        }
        MenuAction::OpenAbout => {
            open_or_focus(wm, WinKind::About);
        }
        MenuAction::OpenClock => {
            open_or_focus(wm, WinKind::Clock);
        }
        MenuAction::Separator => {}
        MenuAction::Restart => do_restart(),
        MenuAction::Shutdown => do_shutdown(),
    }
    let _ = d;
}

// ---------------------------------------------------------------- hit testing

fn in_rect(px: i32, py: i32, r: (i32, i32, i32, i32)) -> bool {
    px >= r.0 && px < r.0 + r.2 && py >= r.1 && py < r.1 + r.3
}

fn start_btn_hit(px: i32, py: i32, screen_h: i32) -> bool {
    in_rect(px, py, (START_BTN.0, taskbar_y(screen_h) + START_BTN.1, START_BTN.2, START_BTN.3))
}

fn menu_item_at(px: i32, py: i32, screen_h: i32) -> Option<usize> {
    for i in 0..MENU_ITEMS.len() {
        if in_rect(px, py, menu_item_rect(i, screen_h)) {
            return Some(i);
        }
    }
    None
}

fn handle_press(d: &mut Display, wm: &mut WindowManager, x: i32, y: i32) {
    let (sw, sh) = (d.dimensions().0 as i32, d.dimensions().1 as i32);
    if wm.start_open {
        if let Some(i) = menu_item_at(x, y, sh) {
            let action = MENU_ITEMS[i].1;
            if action != MenuAction::Separator {
                wm.start_open = false;
                serial_println!("WM start-menu closed");
                do_menu_action(d, wm, action);
                compose(d, wm);
            }
            return; // separator click: consumed, menu stays open
        }
        if !start_btn_hit(x, y, sh) {
            let in_menu = in_rect(x, y, (MENU_X, menu_y(sh), MENU_W, MENU_H));
            if !in_menu {
                wm.start_open = false;
                serial_println!("WM start-menu closed");
                compose(d, wm);
            }
            return;
        }
    }
    if start_btn_hit(x, y, sh) {
        wm.start_open = !wm.start_open;
        wm.hover = None;
        serial_println!(
            "WM start-menu {}",
            if wm.start_open { "open" } else { "closed" }
        );
        compose(d, wm);
        return;
    }
    // Taskbar window buttons.
    if y >= taskbar_y(sh) {
        for (i, win) in wm.windows.iter().enumerate() {
            let bx = TASKBTN_X0 + (i as i32) * TASKBTN_STRIDE;
            if in_rect(x, y, (bx, taskbar_y(sh) + 6, TASKBTN_W, 28)) {
                let id = win.id;
                if win.minimized {
                    wm.windows[i].minimized = false;
                    serial_println!("WM unminimize id={id}");
                    wm.focus_window(i);
                } else if wm.focused == Some(id) {
                    wm.windows[i].minimized = true;
                    serial_println!("WM minimize id={id}");
                    wm.focused = wm.windows.iter().rev().find(|w| !w.minimized).map(|w| w.id);
                } else {
                    wm.focus_window(i);
                }
                if wm.start_open {
                    wm.start_open = false;
                }
                compose(d, wm);
                return;
            }
        }
        return;
    }
    // Desktop icons.
    if in_rect(x, y, ICON_TEXT) {
        open_or_focus(wm, WinKind::Text);
        compose(d, wm);
        return;
    }
    if in_rect(x, y, ICON_ABOUT) {
        open_or_focus(wm, WinKind::About);
        compose(d, wm);
        return;
    }
    // Windows, topmost first.
    for idx in (0..wm.windows.len()).rev() {
        let win = wm.windows[idx];
        if win.minimized || !win.contains(x, y) {
            continue;
        }
        let id = win.id;
        wm.focus_window(idx);
        let (x0, y0, w0, h0) = (win.x, win.y, win.w, win.h);
        // Title-bar buttons (checked at the pre-raise rect; same coords).
        let by = y0 + 5;
        let btn_hit = |bx: i32| x >= bx && x < bx + 34 && y >= by && y < by + 20;
        if y >= y0 && y < y0 + TITLE_H {
            if btn_hit(x0 + w0 - 40) {
                close_window(wm, id);
                compose(d, wm);
                return;
            }
            if btn_hit(x0 + w0 - 76) {
                toggle_maximize(wm, id, sw, sh);
                compose(d, wm);
                return;
            }
            if btn_hit(x0 + w0 - 112) {
                wm.windows[idx].minimized = true;
                serial_println!("WM minimize id={id}");
                wm.focused = wm.windows.iter().rev().find(|w| !w.minimized).map(|w| w.id);
                compose(d, wm);
                return;
            }
            wm.drag = Drag::Move { id, off_x: x - x0, off_y: y - y0 };
            compose(d, wm);
            return;
        }
        // Resize zones (ignore while maximized).
        if !win.maximized {
            let east = x >= x0 + w0 - 8;
            let south = y >= y0 + h0 - 8;
            if east || south {
                wm.drag = Drag::Resize {
                    id,
                    east,
                    south,
                    start_rect: (x0, y0, w0, h0),
                    start_cx: x,
                    start_cy: y,
                };
                compose(d, wm);
                return;
            }
        }
        // Client area: focus only (already raised above).
        compose(d, wm);
        return;
    }
}

// -------------------------------------------------------------------- events

pub fn on_mouse_packet(dx: i32, dy: i32, buttons: u8) -> (usize, usize) {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        let (cx, cy) = d.mouse_move_rel(dx, dy);
        let (cx_i, cy_i) = (cx as i32, cy as i32);
        let pressed = buttons & !wm.prev_buttons;
        let released = wm.prev_buttons & buttons;
        wm.prev_buttons = buttons;

        // Continue an active drag/resize (also on the release packet,
        // so the final position is applied before logging the end).
        let drag = wm.drag;
        match drag {
            Drag::Move { id, off_x, off_y } => {
                if let Some(pos) = wm.find_pos(id) {
                    let (sw, sh) = (d.dimensions().0 as i32, d.dimensions().1 as i32);
                    let win = &mut wm.windows[pos];
                    win.x = (cx_i - off_x).clamp(0, (sw - 60).max(0));
                    win.y = (cy_i - off_y).clamp(0, (sh - TASKBAR_H - TITLE_H).max(0));
                }
                if released & 1 != 0 {
                    wm.drag = Drag::None;
                    serial_println!("WM drag-end id={id}");
                    log_rect(wm, id);
                }
                compose(d, wm);
                return (cx, cy);
            }
            Drag::Resize { id, east, south, start_rect, start_cx, start_cy } => {
                if let Some(pos) = wm.find_pos(id) {
                    let win = &mut wm.windows[pos];
                    if east {
                        win.w = (start_rect.2 + (cx_i - start_cx)).clamp(MIN_W, d.dimensions().0 as i32 - win.x);
                    }
                    if south {
                        win.h = (start_rect.3 + (cy_i - start_cy)).clamp(MIN_H, d.dimensions().1 as i32 - TASKBAR_H - win.y);
                    }
                }
                if released & 1 != 0 {
                    wm.drag = Drag::None;
                    serial_println!("WM resize-end id={id}");
                    log_rect(wm, id);
                }
                compose(d, wm);
                return (cx, cy);
            }
            Drag::None => {}
        }

        if pressed & 1 != 0 {
            handle_press(d, wm, cx_i, cy_i);
            return (cx, cy);
        }

        // Start-menu hover tracking (redraw menu only on change).
        if wm.start_open {
            let hov = menu_item_at(cx_i, cy_i, d.dimensions().1 as i32);
            if hov != wm.hover {
                wm.hover = hov;
                compose(d, wm);
                return (cx, cy);
            }
        }
        d.present();
        (cx, cy)
    })
    .unwrap_or((0, 0))
}

fn draw_caret_cell(d: &mut Display, wm: &WindowManager, win: &Window) {
    draw_cell_at(d, wm, win, wm.text_col, wm.text_row, true);
}

/// Space handling with word wrap: if the word just typed crosses the
/// right edge, reflow the whole word to the next line first (words are
/// never split at the edge unless longer than a full line), then write
/// the space itself via the normal single-char path.
fn apply_space(d: &mut Display, wm: &mut WindowManager) {
    let Some(win) = wm.text_window() else { return };
    let cols = wm.grid_cols;
    let end_idx = wm.text_row * cols + wm.text_col;
    let mut start = end_idx;
    while start > 0 && wm.grid[start - 1] != ' ' {
        start -= 1;
    }
    let wlen = end_idx - start;
    if wlen > 0 && wlen < cols {
        let scol = start % cols;
        let srow = start / cols;
        if scol + wlen > cols {
            let mut word = [' '; 128];
            let n = wlen.min(128);
            word[..n].copy_from_slice(&wm.grid[start..start + n]);
            for i in start..end_idx {
                wm.grid[i] = ' ';
            }
            let mut insert_idx = (srow + 1) * cols;
            let mut scrolled = false;
            if insert_idx >= wm.grid.len() {
                wm.scroll_grid();
                scrolled = true;
                insert_idx -= cols;
            }
            for i in 0..wlen {
                wm.grid[insert_idx + i] = word[i];
            }
            let cursor_idx = insert_idx + wlen;
            wm.text_row = cursor_idx / cols;
            wm.text_col = cursor_idx % cols;
            if scrolled {
                draw_text_client(d, wm, &win);
            } else {
                for r in srow..=wm.text_row {
                    for c in 0..cols {
                        draw_cell_at(d, wm, &win, c, r, false);
                    }
                }
            }
            draw_caret_cell(d, wm, &win);
            apply_char(d, wm, ' ');
            return;
        }
    }
    apply_char(d, wm, ' ');
}

fn apply_char(d: &mut Display, wm: &mut WindowManager, ch: char) {
    let Some(win) = wm.text_window() else { return };
    // Erase caret at old position (redraw normal cell).
    draw_cell_at(d, wm, &win, wm.text_col, wm.text_row, false);
    if wm.text_col >= wm.grid_cols {
        let scrolled = grid_newline(wm);
        if scrolled {
            draw_text_client(d, wm, &win);
            d.present();
            return;
        }
    }
    let idx = wm.text_row * wm.grid_cols + wm.text_col;
    if idx < wm.grid.len() {
        wm.grid[idx] = ch;
    }
    draw_cell_at(d, wm, &win, wm.text_col, wm.text_row, false);
    wm.text_col += 1;
    if wm.text_col >= wm.grid_cols {
        let scrolled = grid_newline(wm);
        if scrolled {
            draw_text_client(d, wm, &win);
        }
    }
    draw_caret_cell(d, wm, &win);
    d.present();
}

fn grid_newline(wm: &mut WindowManager) -> bool {
    wm.text_col = 0;
    wm.text_row += 1;
    if wm.text_row >= wm.grid_rows {
        wm.scroll_grid();
        wm.text_row = wm.grid_rows - 1;
        true
    } else {
        false
    }
}

fn ensure_text_focused(d: &mut Display, wm: &mut WindowManager) -> Option<Window> {
    let pos = wm.windows.iter().position(|w| w.kind == WinKind::Text)?;
    let win = wm.windows[pos];
    if wm.focused != Some(win.id) || win.minimized {
        wm.windows[pos].minimized = false;
        wm.focus_window(pos);
        compose(d, wm);
        Some(wm.windows.iter().find(|w| w.kind == WinKind::Text).copied().unwrap())
    } else {
        Some(win)
    }
}

pub fn on_key_char(ch: char) {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        if wm.text_window().is_none() {
            serial_println!("KEY dropped: no text window open");
            return;
        }
        let _ = ensure_text_focused(d, wm);
        let was = d.hide_cursor();
        if ch == ' ' {
            apply_space(d, wm);
        } else {
            apply_char(d, wm, ch);
        }
        d.show_cursor(was);
        d.present();
    });
}

pub fn on_key_backspace() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        let Some(win) = ensure_text_focused(d, wm) else {
            serial_println!("KEY dropped: no text window open");
            return;
        };
        let was = d.hide_cursor();
        let (old_col, old_row) = (wm.text_col, wm.text_row);
        let moved = if wm.text_col > 0 {
            wm.text_col -= 1;
            true
        } else if wm.text_row > 0 {
            wm.text_row -= 1;
            wm.text_col = wm.grid_cols - 1;
            true
        } else {
            false
        };
        if moved {
            let idx = wm.text_row * wm.grid_cols + wm.text_col;
            if idx < wm.grid.len() {
                wm.grid[idx] = ' ';
            }
            draw_cell_at(d, wm, &win, old_col, old_row, false);
            draw_cell_at(d, wm, &win, wm.text_col, wm.text_row, false);
        }
        draw_caret_cell(d, wm, &win);
        d.show_cursor(was);
        d.present();
    });
}

pub fn on_key_enter() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        let Some(win) = ensure_text_focused(d, wm) else {
            serial_println!("KEY dropped: no text window open");
            return;
        };
        let was = d.hide_cursor();
        draw_cell_at(d, wm, &win, wm.text_col, wm.text_row, false);
        let scrolled = grid_newline(wm);
        if scrolled {
            draw_text_client(d, wm, &win);
        }
        draw_caret_cell(d, wm, &win);
        d.show_cursor(was);
        d.present();
    });
}

/// Once-per-second RTC tick: blink the text caret, redraw taskbar clock
/// (and the Clock window if open). Only those rectangles are presented.
pub fn tick_second() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        let was = d.hide_cursor();
        wm.caret_visible = !wm.caret_visible;
        if let Some(win) = wm.text_window() {
            if !win.minimized {
                draw_caret_cell(d, wm, &win);
            }
        }
        draw_taskbar_clock(d);
        if let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Clock && !w.minimized).copied() {
            let (cx, cy, cw, ch) = win.client_rect();
            d.fill_rect(cx.max(0) as usize, cy.max(0) as usize, cw.max(0) as usize, ch.max(0) as usize, CLIENT_BG);
            draw_clock_content(d, &win);
        }
        d.present();
        d.show_cursor(was);
        d.present();
    });
}
