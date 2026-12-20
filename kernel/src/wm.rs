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

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::ptr::addr_of_mut;

use crate::display::{Color, Display, BLACK, RED, WHITE};
use crate::{memory, rtc, serial_println};

pub const TASKBAR_H: i32 = 40;
const TITLE_H: i32 = 30;
const MIN_W: i32 = 280;
const MIN_H: i32 = 180;
/// Text grid pitch: column width is the REAL 15px JetBrains Mono
/// advance (9.0px) rounded up to 10; row height fits the 15px font.
const CELL_W: i32 = 10;
const CELL_H: i32 = 16;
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
const MENU_W: i32 = 480;
const MENU_H: i32 = 544;
const MENU_X: i32 = 8;
// Start-menu interior layout (Stage 8, two columns + search box).
const MENU_SEARCH_Y: i32 = 56; // offset from menu top, height 30
const MENU_COLS_Y: i32 = 116; // first entry row offset from menu top
const MENU_ROW_PITCH: i32 = 38;
const MENU_ROW_H: i32 = 34;
const MENU_LEFT_X: i32 = 12; // offset from menu left
const MENU_LEFT_W: i32 = 252;
const MENU_SIDE_X: i32 = 288;
const MENU_SIDE_W: i32 = 180;
// Taskbar right edge: [tray/clock zone][show-desktop strip 16px].
const TRAY_W: i32 = 214;
const SHOW_DESKTOP_W: i32 = 16;
const ICON_TEXT: (i32, i32, i32, i32) = (24, 24, 64, 100);
const ICON_ABOUT: (i32, i32, i32, i32) = (24, 132, 64, 100);
const ICON_FILES: (i32, i32, i32, i32) = (24, 240, 64, 100);
/// Desktop icons in order: (kind, label). Positions live in the WM
/// (`icon_pos`) so icons can be dragged within the session.
const DESKTOP_ICONS: [(WinKind, &str); 3] = [
    (WinKind::Text, "Text"),
    (WinKind::About, "About"),
    (WinKind::Explorer, "Files"),
];
const ICON_W: i32 = 64;
const ICON_H: i32 = 100;

/// Wallpaper colour themes (Stage 9): full-screen translucent tint
/// over the embedded artwork. Session-only (persisting them is a
/// Stage 11 feature).
const WALLPAPER_THEMES: [(&str, Option<(Color, u8)>); 4] = [
    ("Original", None),
    ("Dusk", Some(((88, 44, 150), 64))),
    ("Emerald", Some(((20, 110, 80), 58))),
    ("Sunset", Some(((170, 74, 30), 54))),
];

/// Right-click context menu geometry.
const CTX_W: i32 = 288;
const CTX_ROW_H: i32 = 34;
const CTX_PAD: i32 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CtxAction {
    OpenFiles,
    OpenTerminal,
    CycleTheme,
    About,
    Calculator,
    Paint,
    Minesweeper,
}

const CTX_ITEMS: [CtxAction; 7] = [
    CtxAction::OpenFiles,
    CtxAction::OpenTerminal,
    CtxAction::CycleTheme,
    CtxAction::About,
    CtxAction::Calculator,
    CtxAction::Paint,
    CtxAction::Minesweeper,
];

fn ctx_height() -> i32 {
    CTX_PAD * 2 + (CTX_ITEMS.len() as i32) * CTX_ROW_H
}

fn ctx_item_rect(at: (i32, i32), i: usize) -> (i32, i32, i32, i32) {
    (at.0 + 4, at.1 + CTX_PAD + (i as i32) * CTX_ROW_H, CTX_W - 8, CTX_ROW_H - 4)
}

fn icon_rect(wm: &WindowManager, idx: usize) -> (i32, i32, i32, i32) {
    let (x, y) = wm.icon_pos[idx];
    (x, y, ICON_W, ICON_H)
}

fn menu_y(screen_h: i32) -> i32 {
    screen_h - TASKBAR_H - MENU_H - 8
}
fn left_entry_rect(vis_row: usize, screen_h: i32) -> (i32, i32, i32, i32) {
    (
        MENU_X + MENU_LEFT_X,
        menu_y(screen_h) + MENU_COLS_Y + (vis_row as i32) * MENU_ROW_PITCH,
        MENU_LEFT_W,
        MENU_ROW_H,
    )
}
fn right_entry_rect(i: usize, screen_h: i32) -> (i32, i32, i32, i32) {
    (
        MENU_X + MENU_SIDE_X,
        menu_y(screen_h) + MENU_COLS_Y + (i as i32) * MENU_ROW_PITCH,
        MENU_SIDE_W,
        MENU_ROW_H,
    )
}
fn tray_clock_rect(screen_w: i32, screen_h: i32) -> (i32, i32, i32, i32) {
    (screen_w - SHOW_DESKTOP_W - TRAY_W, taskbar_y(screen_h), TRAY_W, TASKBAR_H)
}
fn show_desktop_rect(screen_w: i32, screen_h: i32) -> (i32, i32, i32, i32) {
    (screen_w - SHOW_DESKTOP_W, taskbar_y(screen_h), SHOW_DESKTOP_W, TASKBAR_H)
}
fn calendar_rect(screen_w: i32, screen_h: i32) -> (i32, i32, i32, i32) {
    (screen_w - 252 - 12, screen_h - TASKBAR_H - 258 - 8, 252, 258)
}
fn taskbar_y(screen_h: i32) -> i32 {
    screen_h - TASKBAR_H
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WinKind {
    Text,
    About,
    Clock,
    Explorer,
    Notepad,
    Terminal,
    ControlPanel,
    TaskManager,
    Calculator,
    Paint,
    ImageViewer,
    Minesweeper,
    UserApp,
    Browser,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MenuAction {
    OpenText,
    OpenTerminal,
    OpenExplorer,
    OpenAbout,
    OpenClock,
    OpenControlPanel,
    OpenTaskManager,
    OpenCalculator,
    OpenPaint,
    OpenMinesweeper,
    OpenBrowser,
    Separator,
    Restart,
    Shutdown,
}

/// Left column ("Pinned"): launch entries, filtered by the search box.
const PINNED_ITEMS: [(&str, MenuAction); 11] = [
    ("Text Window", MenuAction::OpenText),
    ("Terminal", MenuAction::OpenTerminal),
    ("Files", MenuAction::OpenExplorer),
    ("About WinRus", MenuAction::OpenAbout),
    ("Clock", MenuAction::OpenClock),
    ("Control Panel", MenuAction::OpenControlPanel),
    ("Task Manager", MenuAction::OpenTaskManager),
    ("Calculator", MenuAction::OpenCalculator),
    ("Paint", MenuAction::OpenPaint),
    ("Minesweeper", MenuAction::OpenMinesweeper),
    ("Browser", MenuAction::OpenBrowser),
];

/// Right column: places first, then system actions (always visible).
const SIDE_ITEMS: [(&str, MenuAction); 5] = [
    ("Files", MenuAction::OpenExplorer),
    ("About WinRus", MenuAction::OpenAbout),
    ("", MenuAction::Separator),
    ("Restart", MenuAction::Restart),
    ("Shut Down", MenuAction::Shutdown),
];

/// Which start-menu entry (by item index in its column) is hit/hovered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MenuTarget {
    Pinned(usize),
    Side(usize),
}

fn pinned_matches(wm: &WindowManager, idx: usize) -> bool {
    if wm.start_query.is_empty() {
        return true;
    }
    let label = PINNED_ITEMS[idx].0.to_ascii_lowercase();
    label.contains(&wm.start_query.to_ascii_lowercase())
}

/// Indices of pinned entries passing the current search filter.
fn pinned_visible(wm: &WindowManager) -> Vec<usize> {
    (0..PINNED_ITEMS.len()).filter(|&i| pinned_matches(wm, i)).collect()
}

fn set_start_open(wm: &mut WindowManager, open: bool) {
    wm.start_open = open;
    wm.start_query.clear();
    wm.hover_menu = None;
}

fn action_kind(action: MenuAction) -> Option<WinKind> {
    match action {
        MenuAction::OpenText => Some(WinKind::Text),
        MenuAction::OpenTerminal => Some(WinKind::Terminal),
        MenuAction::OpenExplorer => Some(WinKind::Explorer),
        MenuAction::OpenAbout => Some(WinKind::About),
        MenuAction::OpenClock => Some(WinKind::Clock),
        MenuAction::OpenControlPanel => Some(WinKind::ControlPanel),
        MenuAction::OpenTaskManager => Some(WinKind::TaskManager),
        MenuAction::OpenCalculator => Some(WinKind::Calculator),
        MenuAction::OpenPaint => Some(WinKind::Paint),
        MenuAction::OpenMinesweeper => Some(WinKind::Minesweeper),
        MenuAction::OpenBrowser => Some(WinKind::Browser),
        _ => None,
    }
}

#[derive(Clone)]
pub struct Window {
    id: u32,
    title: String,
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
            WinKind::Explorer => ("Files", 140, 90, 620, 440),
            WinKind::Notepad => ("Notepad", 240, 110, 640, 420),
            WinKind::Terminal => ("Terminal", 180, 120, 680, 420),
            WinKind::ControlPanel => ("Control Panel", 220, 110, 640, 420),
            WinKind::TaskManager => ("Task Manager", 260, 130, 620, 420),
            WinKind::Calculator => ("Calculator", 300, 150, 340, 380),
            WinKind::Paint => ("Paint", 180, 100, 640, 440),
            WinKind::ImageViewer => ("Image Viewer", 240, 110, 640, 440),
            WinKind::Minesweeper => ("Minesweeper", 330, 140, 380, 420),
            WinKind::UserApp => ("User App", 300, 140, 560, 360),
            WinKind::Browser => ("Browser", 140, 80, 760, 520),
        };
        Window {
            id,
            title: String::from(title),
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

#[derive(Clone, Copy, PartialEq, Debug)]
enum SnapKind {
    Left,
    Right,
    Max,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    Move {
        id: u32,
        off_x: i32,
        off_y: i32,
        /// Rect to restore when dragging away from a snapped edge
        /// (the window's pre-snap rect; None while freely floating).
        pre_snap: Option<(i32, i32, i32, i32)>,
    },
    Resize { id: u32, east: bool, south: bool, start_rect: (i32, i32, i32, i32), start_cx: i32, start_cy: i32 },
    Icon { idx: usize, off_x: i32, off_y: i32, start_cx: i32, start_cy: i32, moved: bool },
}

#[derive(Clone, Copy, PartialEq)]
enum TitleBtn {
    Min,
    Max,
    Close,
}

#[derive(Clone, Copy, PartialEq)]
enum TaskHover {
    Start,
    Win(usize),
    Tray,
    ShowDesktop,
}

pub struct WindowManager {
    windows: Vec<Window>,
    focused: Option<u32>,
    next_id: u32,
    start_open: bool,
    start_query: String,
    calendar_open: bool,
    show_desktop_saved: Vec<u32>,
    hover_menu: Option<MenuTarget>,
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
    hover_title: Option<(u32, TitleBtn)>,
    hover_task: Option<TaskHover>,
    // Explorer state.
    explorer_dir: usize,
    explorer_sel: Option<usize>,
    explorer_multi: Vec<usize>,
    explorer_view_icons: bool,
    clipboard: Vec<usize>,
    clipboard_cut: bool,
    confirm_empty: bool,
    mods_shift: bool,
    mods_ctrl: bool,
    explorer_scroll: usize,
    explorer_prompt: Option<PromptKind>,
    prompt_buf: Vec<char>,
    confirm_delete: Option<usize>,
    explorer_msg: String,
    last_list_click: Option<(usize, u32)>, // (entry idx, tick count)
    tick_count: u32,
    // Notepad state.
    notepad_path: Option<usize>,
    notepad_path_str: String,
    notepad_buf: Vec<char>,
    notepad_caret: usize,
    notepad_scroll_row: usize,
    notepad_msg: String,
    // Terminal state (own grid).
    term_grid: Vec<char>,
    term_cols: usize,
    term_rows: usize,
    term_col: usize,
    term_row: usize,
    term_client_w: i32,
    term_client_h: i32,
    term_cwd: usize,
    term_cmd: Vec<char>,
    term_caret: usize,
    term_prompt_row: usize,
    term_prompt_col: usize,
    term_history: Vec<String>,
    term_hist_idx: Option<usize>,
    term_started: bool,
    // Stage 9: desktop icons, context menu, wallpaper themes, Alt+Tab.
    icon_pos: [(i32, i32); 3],
    icon_selected: Option<usize>,
    icon_hover: Option<usize>,
    icon_last_click: Option<(usize, u32)>,
    packet_count: u32,
    ctx_menu: Option<(i32, i32)>,
    ctx_hover: Option<usize>,
    wallpaper_theme: u8,
    alt_tab_sel: Option<usize>,
    cp_section: u8,
    // Stage 12: calculator (scaled-decimal i64, 4 decimal places).
    calc_entry: String,
    calc_acc: i64,
    calc_op: Option<u8>,
    calc_fresh: bool,
    calc_error: bool,
    // Stage 12: paint canvas (RGB565, PAINT_W x PAINT_H).
    paint_buf: Vec<u8>,
    paint_color: Color,
    paint_drawing: bool,
    paint_last: Option<(i32, i32)>,
    // Stage 12: image viewer (decoded paint file).
    img_buf: Vec<u8>,
    img_w: u16,
    img_h: u16,
    img_msg: String,
    // Stage 12: minesweeper.
    mine_cells: Vec<bool>,
    mine_revealed: Vec<bool>,
    mine_flagged: Vec<bool>,
    mine_started: bool,
    mine_over: bool,
    mine_won: bool,
    mine_revealed_count: usize,
    // Stage 12: login screen + CP account fields.
    login_active: bool,
    login_account: String,
    login_user_buf: String,
    login_pass_buf: String,
    login_field: u8,
    login_msg: String,
    login_reset_armed: bool,
    cp_field: Option<usize>, // 0=user, 1=new password, 2=current password
    cp_user_buf: String,
    cp_pass_buf: String,
    cp_cur_buf: String,
    cp_msg: String,
    // Stage 16.5 item 8: growing login backoff.
    login_failures: u32,
    login_blocked_until: u32, // unix seconds
    // Browser state (Stage 16): single window, plain HTTP only.
    browser_url: String,
    browser_lines: Vec<String>,
    browser_links: Vec<(String, String)>,
    browser_scroll: usize,
    browser_status: String,
    browser_addr_focus: bool,
    browser_addr_sel: bool,
    // Deferred work for the main loop (never block in IRQ context):
    // terminal commands queued on Enter, browser loads queued on
    // Go/link click. Drained by service_pending().
    term_pending: Vec<String>,
    browser_pending: Option<String>,
    in_service_pending: bool,
    // Output of reaped user processes, kept for their windows after
    // the process slot/page tables/stack have been freed (Stage 16.5).
    exited_outputs: Vec<(u32, Vec<String>)>,
    // Stage 17: user-app framebuffer surfaces (id, owning window,
    // size, ARGB pixels) drawn inside the window's client area.
    surfaces: Vec<Surface>,
    next_surface: u32,
}

pub struct Surface {
    id: u32,
    window_id: u32,
    w: i32,
    h: i32,
    px: Vec<u32>,
}

#[derive(Clone, Copy, PartialEq)]
enum PromptKind {
    NewFolder,
    NewFile,
    Rename(usize),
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
            start_query: String::new(),
            calendar_open: false,
            show_desktop_saved: Vec::new(),
            hover_menu: None,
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
            hover_title: None,
            hover_task: None,
            explorer_dir: 0,
            explorer_sel: None,
            explorer_multi: Vec::new(),
            explorer_view_icons: false,
            clipboard: Vec::new(),
            clipboard_cut: false,
            confirm_empty: false,
            mods_shift: false,
            mods_ctrl: false,
            explorer_scroll: 0,
            explorer_prompt: None,
            prompt_buf: Vec::new(),
            confirm_delete: None,
            explorer_msg: String::new(),
            last_list_click: None,
            tick_count: 0,
            notepad_path: None,
            notepad_path_str: String::new(),
            notepad_buf: Vec::new(),
            notepad_caret: 0,
            notepad_scroll_row: 0,
            notepad_msg: String::new(),
            term_grid: alloc::vec![' '; 42 * 24],
            term_cols: 42,
            term_rows: 24,
            term_col: 0,
            term_row: 0,
            term_client_w: 680,
            term_client_h: 420 - TITLE_H,
            term_cwd: 0,
            term_cmd: Vec::new(),
            term_caret: 0,
            term_prompt_row: 0,
            term_prompt_col: 0,
            term_history: Vec::new(),
            term_hist_idx: None,
            term_started: false,
            icon_pos: [(ICON_TEXT.0, ICON_TEXT.1), (ICON_ABOUT.0, ICON_ABOUT.1), (ICON_FILES.0, ICON_FILES.1)],
            icon_selected: None,
            icon_hover: None,
            icon_last_click: None,
            packet_count: 0,
            ctx_menu: None,
            ctx_hover: None,
            wallpaper_theme: 0,
            alt_tab_sel: None,
            cp_section: 0,
            calc_entry: String::from("0"),
            calc_acc: 0,
            calc_op: None,
            calc_fresh: true,
            calc_error: false,
            paint_buf: Vec::new(),
            paint_color: (20, 20, 24),
            paint_drawing: false,
            paint_last: None,
            img_buf: Vec::new(),
            img_w: 0,
            img_h: 0,
            img_msg: String::new(),
            mine_cells: Vec::new(),
            mine_revealed: Vec::new(),
            mine_flagged: Vec::new(),
            mine_started: false,
            mine_over: false,
            mine_won: false,
            mine_revealed_count: 0,
            login_active: false,
            login_account: String::new(),
            login_user_buf: String::new(),
            login_pass_buf: String::new(),
            login_field: 1,
            login_msg: String::new(),
            login_reset_armed: false,
            cp_field: None,
            cp_user_buf: String::new(),
            cp_pass_buf: String::new(),
            cp_cur_buf: String::new(),
            login_failures: 0,
            login_blocked_until: 0,
            cp_msg: String::new(),
            browser_url: String::new(),
            browser_lines: alloc::vec![
                String::from("Type a URL in the address bar and press Enter."),
                String::from("Plain HTTP only - HTTPS is not supported yet."),
                String::from("Click the address bar to edit; click a link below a page to follow it."),
            ],
            browser_links: Vec::new(),
            browser_scroll: 0,
            browser_status: String::from("Ready (plain HTTP only, no HTTPS yet)"),
            browser_addr_focus: true,
            browser_addr_sel: false,
            term_pending: Vec::new(),
            browser_pending: None,
            in_service_pending: false,
            exited_outputs: Vec::new(),
            surfaces: Vec::new(),
            next_surface: 1,
        };
        // Load the persisted wallpaper theme (Stage 11): written by
        // set_wallpaper_theme to /.config/theme.cfg ("theme=N").
        if let Some(idx) = crate::fs::resolve("/.config/theme.cfg", 0) {
            let mut buf: Vec<u8> = Vec::new();
            if crate::fs::read_file(idx, &mut buf).is_ok() {
                let text = String::from_utf8_lossy(&buf).into_owned();
                if let Some(eq) = text.find('=') {
                    if let Ok(n) = text[eq + 1..].trim().parse::<u8>() {
                        if (n as usize) < WALLPAPER_THEMES.len() {
                            wm.wallpaper_theme = n;
                            serial_println!(
                                "WM wallpaper theme loaded {}",
                                WALLPAPER_THEMES[n as usize].0
                            );
                        }
                    }
                }
            }
        }
        // Stage 12: if an account file exists, boot into the login
        // screen (input is routed there until sign-in succeeds).
        if let Some(acct) = load_account() {
            wm.login_active = true;
            wm.login_account = acct.user.clone();
            wm.login_user_buf = acct.user.clone();
            serial_println!("WM login shown (account '{}')", acct.user);
        }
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
        self.windows.iter().find(|w| w.kind == WinKind::Text).cloned()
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
        let cols = ((cw.max(CELL_W)) / CELL_W).max(1) as usize;
        let rows = ((ch.max(CELL_H)) / CELL_H).max(1) as usize;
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
    wm.write_grid_str("WinRus Text Window\n");
    wm.write_grid_str("Type here. Backspace + Enter work.\n");
    wm.write_grid_str("Open About / Clock from Start menu.\n");
    serial_println!("WM init: Text window id=1 open, focused");
}

// ------------------------------------------------------------ drawing helpers

fn draw_logo(d: &mut Display, x: i32, y: i32, size: i32) {
    // Four rounded diamonds (red, amber, green, blue) around a white
    // centre - matching assets/branding/winrus-icon.png.
    let off = size / 4;
    let r = (size / 4).max(2);
    let cx = x + size / 2;
    let cy = y + size / 2;
    let parts: [(i32, i32, Color); 4] = [
        (cx - off, cy - off, (255, 59, 48)),
        (cx + off, cy - off, (255, 176, 66)),
        (cx - off, cy + off, (0, 230, 140)),
        (cx + off, cy + off, (45, 127, 249)),
    ];
    for (qx, qy, color) in parts {
        for dy in -r..=r {
            let ady = dy.abs();
            let mut hw = r - ady;
            if ady > r - 3 {
                hw = hw.min((r - 2).max(1));
            }
            if hw >= 0 {
                d.fill_rect(
                    (qx - hw).max(0) as usize,
                    (qy + dy).max(0) as usize,
                    (2 * hw + 1) as usize,
                    1,
                    color,
                );
            }
        }
    }
    d.disc(cx, cy, (size / 5).max(1), PAPER);
}

fn draw_desktop_icons(d: &mut Display, wm: &WindowManager) {
    for idx in 0..DESKTOP_ICONS.len() {
        let label = DESKTOP_ICONS[idx].1;
        let (x, y, _, _) = icon_rect(wm, idx);
        // Selection: rounded accent frame around tile + label.
        if wm.icon_selected == Some(idx) {
            d.fill_rounded_rect((x - 3).max(0) as usize, y.max(0) as usize, 70, 92, 10, ACCENT);
            d.fill_rounded_rect((x - 1).max(0) as usize, (y + 2).max(0) as usize, 66, 88, 8, (14, 20, 32));
        }
        // Glass tile.
        d.blend_rounded_rect_glass((x + 4) as usize, y as usize, 56, 56, (24, 30, 46), 185, 10, true, true);
        d.blend_rounded_rect((x + 4) as usize, y as usize, 56, 56, WHITE, 26, 10);
        if wm.icon_hover == Some(idx) {
            d.blend_rounded_rect((x + 4) as usize, y as usize, 56, 56, WHITE, 42, 10);
        }
        match label {
            "Text" => {
                // White page with folded corner and text lines.
                let (px, py) = (x + 20, y + 9);
                d.fill_rounded_rect(px as usize, py as usize, 24, 38, 3, PAPER);
                d.fill_rect((px + 15) as usize, py as usize, 9, 9, (150, 160, 185));
                d.line(px + 15, py + 9, px + 24, py, (110, 120, 145));
                for i in 0..3 {
                    d.fill_rect((px + 5) as usize, (py + 15 + i * 7) as usize, 14, 3, (90, 104, 130));
                }
            }
            "Files" => {
                let (fx, fy) = (x + 10, y + 14);
                d.fill_rect((fx + 4) as usize, fy as usize, 20, 8, (255, 176, 66));
                d.gradient_rect_v(fx as usize, (fy + 6) as usize, 44, 30, (255, 190, 90), (230, 130, 40));
                d.outline_rect(fx as usize, (fy + 6) as usize, 44, 30, (160, 96, 24), 1);
                d.fill_rect((fx + 5) as usize, (fy + 14) as usize, 34, 3, (120, 76, 20));
                d.fill_rect((fx + 5) as usize, (fy + 23) as usize, 34, 3, (120, 76, 20));
            }
            _ => {
                d.disc(x + 32, y + 28, 15, (120, 255, 190));
                d.disc(x + 30, y + 25, 9, (170, 255, 215));
                d.draw_text_bold((x + 29) as usize, (y + 18) as usize, "i", (10, 26, 20), 2);
            }
        }
        // Label with a soft shadow pass for readability over artwork.
        let label_w = (label.len() * 7) as i32;
        let lx = (x + 32 - label_w / 2).max(0) as usize;
        d.draw_text_bold(lx + 1, (y + 64) as usize, label, (6, 8, 16), 1);
        d.draw_text_bold(lx, (y + 63) as usize, label, PAPER, 1);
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
        (cx as usize) + col * CELL_W as usize,
        (cy as usize) + row * CELL_H as usize,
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
    *y += match scale {
        3 => 44,
        2 => 28,
        _ => 20,
    };
}

fn draw_about_content(d: &mut Display, wm: &mut WindowManager, win: &Window) {
    let (cx, cy, cw, _) = win.client_rect();
    let mut y = cy + 14;
    about_line(d, cx, &mut y, "WinRus OS", PAPER, 3);
    about_line(d, cx, &mut y, "A desktop OS written from scratch in Rust", (120, 255, 190), 2);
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
    let mut buf4 = [0u8; 64];
    let mut wtr4 = BufWriter { buf: &mut buf4, pos: 0 };
    let _ = write!(wtr4, "Heap: {} MiB at {:#x}", memory::HEAP_PAGES * 4 / 1024, memory::HEAP_START);
    let s4 = core::str::from_utf8(&wtr4.buf[..wtr4.pos]).unwrap_or("");
    about_line(d, cx, &mut y, s4, DIM, 2);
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

fn draw_taskbar_clock(d: &mut Display, wm: &WindowManager) {
    let (sw, sh) = d.dimensions();
    let (swi, shi) = (sw as i32, sh as i32);
    let y0 = (shi - TASKBAR_H) as usize;
    let (tx, _, tw_full, _) = tray_clock_rect(swi, shi);
    let x0 = tx.max(0) as usize;
    let zone_w = (tw_full + SHOW_DESKTOP_W).max(0) as usize; // tray + strip
    d.blend_rect_glass(x0, y0, zone_w, TASKBAR_H as usize, TASKBAR_COLOR, 232);
    d.blend_rect(x0, y0, zone_w, 2, WHITE, 60);
    if wm.hover_task == Some(TaskHover::Tray) {
        d.blend_rect(x0, y0, tw_full.max(0) as usize, TASKBAR_H as usize, WHITE, 45);
    }
    // Tray icon 1: disk state (real: WinRusFS mounted or not).
    let mounted = crate::fs::is_mounted();
    let disk_col = if mounted { (120, 255, 190) } else { (110, 116, 130) };
    d.outline_rect(x0 + 8, y0 + 11, 18, 16, disk_col, 1);
    d.fill_rect(x0 + 11, y0 + 14, 12, 3, disk_col);
    d.disc(x0 as i32 + 22, y0 as i32 + 22, 2, disk_col);
    // Tray icon 2: open-window count (real state), larger digits.
    let mut nbuf = [0u8; 4];
    let nwin = wm.windows.len().min(99);
    nbuf[0] = b'0' + (nwin / 10) as u8;
    nbuf[1] = b'0' + (nwin % 10) as u8;
    let nstr = core::str::from_utf8(&nbuf[..2]).unwrap_or("0");
    d.draw_text_bold(x0 + 30, y0 + 12, nstr, PAPER, 1);
    // Clock text (hardware RTC), right-aligned inside the tray zone,
    // with a soft shadow for readability over bright wallpaper.
    let dt = rtc::read();
    let mut buf = [0u8; 16];
    let n = rtc::format_time(&mut buf, &dt);
    let s = core::str::from_utf8(&buf[..n]).unwrap_or("00:00:00");
    let tw = n * 16;
    let clock_right = swi - SHOW_DESKTOP_W - 10;
    let clock_x = (clock_right - tw as i32).max(0) as usize;
    d.draw_text(clock_x + 1, y0 + 11, s, (6, 8, 16), 2);
    d.draw_text(clock_x, y0 + 10, s, PAPER, 2);
    // Show-desktop strip at the far right edge.
    let sx = (swi - SHOW_DESKTOP_W).max(0) as usize;
    if wm.hover_task == Some(TaskHover::ShowDesktop) || !wm.show_desktop_saved.is_empty() {
        d.blend_rect(sx, y0, SHOW_DESKTOP_W as usize, TASKBAR_H as usize, WHITE, 70);
    }
    d.fill_rect(sx, y0 + 4, 1, (TASKBAR_H - 8) as usize, (140, 150, 175));
}

// ---------------------------------------------------------- calendar popup

fn days_in_month_wm(year: i32, month: i32) -> i32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 { 29 } else { 28 }
        }
        _ => 30,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's days_from_civil).
fn days_from_civil(y_in: i32, m: i32, d: i32) -> i32 {
    let y = if m <= 2 { y_in - 1 } else { y_in };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Weekday with Sunday = 0.
fn weekday_sun0(year: i32, month: i32, day: i32) -> i32 {
    let days = days_from_civil(year, month, day);
    ((days % 7) + 7 + 4) % 7 // 1970-01-01 was a Thursday (=4)
}

fn draw_calendar(d: &mut Display, _wm: &WindowManager) {
    let (sw, sh) = d.dimensions();
    let (cx, cy, cw, ch) = calendar_rect(sw as i32, sh as i32);
    let (x, y) = (cx.max(0) as usize, cy.max(0) as usize);
    d.blend_rounded_rect(x + 8, y + 10, cw as usize, ch as usize, BLACK, 90, 10);
    d.fill_rounded_rect(x, y, cw as usize, ch as usize, 10, (90, 140, 220));
    d.blend_rounded_rect_glass(x + 1, y + 1, (cw - 2) as usize, (ch - 2) as usize, (20, 26, 40), 238, 9, true, true);
    let dt = rtc::read();
    let year = dt.year as i32;
    let month = dt.month as i32;
    const MONTHS: [&str; 12] = [
        "January", "February", "March", "April", "May", "June", "July",
        "August", "September", "October", "November", "December",
    ];
    let mut title = String::from(MONTHS[(month.clamp(1, 12) - 1) as usize]);
    title.push(' ');
    let mut ybuf = [0u8; 4];
    ybuf[0] = b'0' + ((year / 1000) % 10) as u8;
    ybuf[1] = b'0' + ((year / 100) % 10) as u8;
    ybuf[2] = b'0' + ((year / 10) % 10) as u8;
    ybuf[3] = b'0' + (year % 10) as u8;
    title.push_str(core::str::from_utf8(&ybuf).unwrap_or(""));
    d.draw_text_bold(x + 14, y + 12, &title, PAPER, 2);
    // Weekday header (Sunday first).
    let heads = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
    let cell_w = 32i32;
    let grid_x = cx + 14;
    let grid_y = cy + 48;
    for (i, h) in heads.iter().enumerate() {
        d.draw_text((grid_x + (i as i32) * cell_w + 6).max(0) as usize, grid_y as usize, h, DIM, 1);
    }
    let first = weekday_sun0(year, month, 1);
    let dim = days_in_month_wm(year, month);
    let today = dt.day as i32;
    for day in 1..=dim {
        let pos = first + day - 1;
        let col = pos % 7;
        let row = pos / 7;
        let dx = grid_x + col * cell_w;
        let dy = grid_y + 22 + row * 26;
        if day == today {
            d.fill_rounded_rect(dx.max(0) as usize, dy.max(0) as usize, 28, 22, 6, ACCENT);
        }
        let mut dbuf = [0u8; 2];
        dbuf[0] = b'0' + ((day / 10) % 10) as u8;
        dbuf[1] = b'0' + (day % 10) as u8;
        let ds = if day >= 10 {
            core::str::from_utf8(&dbuf).unwrap_or("")
        } else {
            core::str::from_utf8(&dbuf[1..2]).unwrap_or("")
        };
        let colr = if day == today { (20, 16, 8) } else { PAPER };
        d.draw_text((dx + 6).max(0) as usize, (dy + 4).max(0) as usize, ds, colr, 1);
    }
    // Today line at the bottom (real RTC date).
    let mut fbuf = [0u8; 16];
    let fn2 = rtc::format_date(&mut fbuf, &dt);
    let fstr = core::str::from_utf8(&fbuf[..fn2]).unwrap_or("");
    d.draw_text(x + 14, y + ch as usize - 26, fstr, DIM, 1);
}

// --------------------------------------- Control Panel / Task Manager

fn fmt_hms(secs: u32) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    alloc::format!("{h:02}:{m:02}:{s:02}")
}

fn cp_section_rect(win: &Window, i: i32) -> (i32, i32, i32, i32) {
    let (cx, cy, _, _) = win.client_rect();
    (cx + 8, cy + 32 + i * 28, 140, 26)
}
fn cp_theme_rect(win: &Window, i: i32) -> (i32, i32, i32, i32) {
    let (cx, cy, _, _) = win.client_rect();
    (cx + 156, cy + 124 + i * 36, 320, 30)
}

/// Volume slider rect inside the Control Panel Sound section.
fn cp_volume_rect(win: &Window) -> (i32, i32, i32, i32) {
    let (cx, cy, _, _) = win.client_rect();
    (cx + 156, cy + 120, 320, 26)
}

fn draw_control_panel(d: &mut Display, wm: &WindowManager, win: &Window) {
    let (cx, cy, _cw, _ch) = win.client_rect();
    let labels = ["Date & Time", "Display", "System", "Account", "Sound"];
    for (i, label) in labels.iter().enumerate() {
        let r = cp_section_rect(win, i as i32);
        if wm.cp_section as usize == i {
            d.blend_rounded_rect(r.0.max(0) as usize, r.1.max(0) as usize, r.2 as usize, r.3 as usize, WHITE, 55, 6);
        }
        d.draw_text((r.0 + 10).max(0) as usize, (r.1 + 6).max(0) as usize, label, PAPER, 1);
    }
    let mx = cx + 156;
    match wm.cp_section {
        0 => {
            let dt = rtc::read();
            let mut buf = [0u8; 16];
            let n = rtc::format_time(&mut buf, &dt);
            let t = core::str::from_utf8(&buf[..n]).unwrap_or("00:00:00");
            d.draw_text(mx.max(0) as usize, (cy + 36).max(0) as usize, t, PAPER, 3);
            let mut buf2 = [0u8; 16];
            let n2 = rtc::format_date(&mut buf2, &dt);
            let ds = core::str::from_utf8(&buf2[..n2]).unwrap_or("0000-00-00");
            d.draw_text(mx.max(0) as usize, (cy + 100).max(0) as usize, ds, ACCENT, 2);
            d.draw_text(mx.max(0) as usize, (cy + 140).max(0) as usize, "Hardware clock (CMOS RTC), IST (UTC+05:30)", DIM, 1);
            d.draw_text(mx.max(0) as usize, (cy + 158).max(0) as usize, "Taskbar clock and calendar use this time.", DIM, 1);
        }
        1 => {
            let (lw, lh) = d.dimensions();
            let (rw, rh) = d.real_dimensions();
            d.draw_text(mx.max(0) as usize, (cy + 32).max(0) as usize, &alloc::format!("Resolution (logical): {lw} x {lh}"), PAPER, 2);
            d.draw_text(mx.max(0) as usize, (cy + 64).max(0) as usize, &alloc::format!("Framebuffer (real):   {rw} x {rh}"), PAPER, 2);
            d.draw_text(mx.max(0) as usize, (cy + 100).max(0) as usize, "Wallpaper theme:", DIM, 1);
            for (i, (name, _tint)) in WALLPAPER_THEMES.iter().enumerate() {
                let r = cp_theme_rect(win, i as i32);
                let selected = wm.wallpaper_theme as usize == i;
                if selected {
                    d.fill_rounded_rect(r.0.max(0) as usize, r.1.max(0) as usize, r.2 as usize, r.3 as usize, 8, ACCENT);
                    d.fill_rounded_rect((r.0 + 2).max(0) as usize, (r.1 + 2).max(0) as usize, (r.2 - 4) as usize, (r.3 - 4) as usize, 6, (40, 48, 70));
                } else {
                    d.fill_rounded_rect(r.0.max(0) as usize, r.1.max(0) as usize, r.2 as usize, r.3 as usize, 8, (52, 60, 80));
                }
                d.draw_text((r.0 + 14).max(0) as usize, (r.1 + 7).max(0) as usize, name, PAPER, 2);
                if selected {
                    d.disc(r.0 + r.2 - 18, r.1 + 15, 5, ACCENT);
                }
            }
            d.draw_text(mx.max(0) as usize, (cy + 124 + 4 * 36 + 8).max(0) as usize, "Saved to /.config/theme.cfg - survives reboot.", DIM, 1);
        }
        2 => {
            let frames = memory::total_frames();
            let (used_e, total_e, used_s, total_s) = crate::fs::stats();
            let lines: [String; 6] = [
                String::from("WinRus - Rust x86_64 kernel"),
                alloc::format!("Total RAM: {frames} frames ({} MiB)", frames * 4 / 1024),
                String::from("Kernel heap: 64 MiB"),
                alloc::format!("Uptime: {}", fmt_hms(wm.tick_count)),
                alloc::format!("Filesystem entries: {used_e}/{total_e} in use"),
                alloc::format!("Data: {used_s}/{total_s} sectors, {} free (FSv{})", total_s.saturating_sub(used_s), crate::fs::version()),
            ];
            for (i, line) in lines.iter().enumerate() {
                d.draw_text(mx.max(0) as usize, (cy + 40 + (i as i32) * 34).max(0) as usize, line, PAPER, 2);
            }
        }
        4 => {
            // Stage 18: Sound - volume slider (clickable) + info.
            let vol = crate::ac97::volume();
            d.draw_text(mx.max(0) as usize, (cy + 40).max(0) as usize, "Volume", PAPER, 2);
            let vr = cp_volume_rect(win);
            d.fill_rounded_rect(vr.0.max(0) as usize, vr.1.max(0) as usize, vr.2 as usize, vr.3 as usize, 7, (12, 16, 26));
            let fillw = (vr.2 as u32 * vol / 100) as i32;
            d.fill_rounded_rect(vr.0.max(0) as usize, vr.1.max(0) as usize, fillw.max(2) as usize, vr.3 as usize, 7, ACCENT);
            let knob_x = vr.0 + fillw;
            d.fill_rect(knob_x.max(0) as usize, (vr.1 - 4).max(0) as usize, 4, (vr.3 + 8) as usize, WHITE);
            d.draw_text((mx + vr.2 + 8).max(0) as usize, (cy + 124).max(0) as usize, &alloc::format!("{vol}%"), PAPER, 2);
            let dev = if crate::ac97::present() { "AC'97 (48 kHz stereo i16)" } else { "no audio device" };
            d.draw_text(mx.max(0) as usize, (cy + 170).max(0) as usize, dev, DIM, 1);
            d.draw_text(mx.max(0) as usize, (cy + 190).max(0) as usize, "Terminal: beep <Hz> <ms> - play <file.wav> - volume <0-100>", DIM, 1);
        }
        _ => {
            // Account (section 3): create/change the login password.
            // Stored as salt + iterated SHA-256 hash in
            // /.config/user.cfg - never the plain password.
            let has_acct = !wm.login_account.is_empty();
            let status = if has_acct {
                alloc::format!("Account: {} (login required at boot)", wm.login_account)
            } else {
                String::from("No password set - desktop opens directly")
            };
            d.draw_text(mx.max(0) as usize, (cy + 32).max(0) as usize, &status, PAPER, 2);
            d.draw_text(mx.max(0) as usize, (cy + 80).max(0) as usize, "User name", DIM, 1);
            let ur = cp_acct_user_rect(win);
            d.fill_rounded_rect(ur.0.max(0) as usize, ur.1.max(0) as usize, ur.2 as usize, ur.3 as usize, 7, if wm.cp_field == Some(0) { (30, 44, 74) } else { (12, 16, 26) });
            if wm.cp_field == Some(0) {
                d.outline_rect(ur.0.max(0) as usize, ur.1.max(0) as usize, ur.2 as usize, ur.3 as usize, ACCENT, 1);
            }
            if wm.cp_user_buf.is_empty() {
                d.draw_text((ur.0 + 12).max(0) as usize, (ur.1 + 8).max(0) as usize, "user name", DIM, 1);
            } else {
                d.draw_text((ur.0 + 12).max(0) as usize, (ur.1 + 7).max(0) as usize, &wm.cp_user_buf, PAPER, 2);
            }
            let pass_label = if has_acct { "New password" } else { "Password (min 4 chars)" };
            d.draw_text(mx.max(0) as usize, (cy + 140).max(0) as usize, pass_label, DIM, 1);
            let pr = cp_acct_pass_rect(win);
            d.fill_rounded_rect(pr.0.max(0) as usize, pr.1.max(0) as usize, pr.2 as usize, pr.3 as usize, 7, if wm.cp_field == Some(1) { (30, 44, 74) } else { (12, 16, 26) });
            if wm.cp_field == Some(1) {
                d.outline_rect(pr.0.max(0) as usize, pr.1.max(0) as usize, pr.2 as usize, pr.3 as usize, ACCENT, 1);
            }
            let masked: String = "*".repeat(wm.cp_pass_buf.chars().count());
            if masked.is_empty() {
                d.draw_text((pr.0 + 12).max(0) as usize, (pr.1 + 8).max(0) as usize, "password", DIM, 1);
            } else {
                d.draw_text((pr.0 + 12).max(0) as usize, (pr.1 + 7).max(0) as usize, &masked, PAPER, 2);
            }
            if has_acct {
                // Stage 16.5 item 8: current password required to
                // change it (field 2).
                d.draw_text(mx.max(0) as usize, (cy + 196).max(0) as usize, "Current password", DIM, 1);
                let cr = cp_acct_cur_rect(win);
                d.fill_rounded_rect(cr.0.max(0) as usize, cr.1.max(0) as usize, cr.2 as usize, cr.3 as usize, 7, if wm.cp_field == Some(2) { (30, 44, 74) } else { (12, 16, 26) });
                if wm.cp_field == Some(2) {
                    d.outline_rect(cr.0.max(0) as usize, cr.1.max(0) as usize, cr.2 as usize, cr.3 as usize, ACCENT, 1);
                }
                let cur_masked: String = "*".repeat(wm.cp_cur_buf.chars().count());
                if cur_masked.is_empty() {
                    d.draw_text((cr.0 + 12).max(0) as usize, (cr.1 + 8).max(0) as usize, "current password", DIM, 1);
                } else {
                    d.draw_text((cr.0 + 12).max(0) as usize, (cr.1 + 7).max(0) as usize, &cur_masked, PAPER, 2);
                }
            }
            let br = cp_acct_btn_rect(win, has_acct);
            d.fill_rounded_rect(br.0.max(0) as usize, br.1.max(0) as usize, br.2 as usize, br.3 as usize, 8, ACCENT);
            let blabel = if has_acct { "Change password" } else { "Create account" };
            let btw = (blabel.len() * 13) as i32;
            d.draw_text((br.0 + (br.2 - btw) / 2).max(0) as usize, (br.1 + 9).max(0) as usize, blabel, (24, 18, 6), 2);
            if !wm.cp_msg.is_empty() {
                let my = if has_acct { cy + 316 } else { cy + 252 };
                d.draw_text(mx.max(0) as usize, my.max(0) as usize, &wm.cp_msg, DIM, 1);
            }
        }
    }
}

fn cp_acct_user_rect(win: &Window) -> (i32, i32, i32, i32) {
    let (cx, cy, _, _) = win.client_rect();
    (cx + 156, cy + 96, 320, 32)
}
fn cp_acct_pass_rect(win: &Window) -> (i32, i32, i32, i32) {
    let (cx, cy, _, _) = win.client_rect();
    (cx + 156, cy + 156, 320, 32)
}
fn cp_acct_cur_rect(win: &Window) -> (i32, i32, i32, i32) {
    let (cx, cy, _, _) = win.client_rect();
    (cx + 156, cy + 212, 320, 32)
}
fn cp_acct_btn_rect(win: &Window, has_acct: bool) -> (i32, i32, i32, i32) {
    let (cx, cy, _, _) = win.client_rect();
    let y = if has_acct { cy + 260 } else { cy + 204 };
    (cx + 156, y, 220, 36)
}

fn cp_account_submit(d: &mut Display, wm: &mut WindowManager) {
    if wm.login_account.is_empty() {
        let user = wm.cp_user_buf.trim().to_string();
        if user.is_empty() || user.chars().count() > 20 || user.contains('=') || user.contains(' ') {
            wm.cp_msg = String::from("User name: 1-20 chars, no spaces or '='");
            compose(d, wm);
            return;
        }
        if wm.cp_pass_buf.chars().count() < 4 {
            wm.cp_msg = String::from("Password must be at least 4 characters");
            compose(d, wm);
            return;
        }
        let salt = make_salt();
        let hash = crate::sha256::pbkdf2_hmac_sha256(wm.cp_pass_buf.as_bytes(), &salt, LOGIN_ROUNDS);
        match save_account(&user, &salt, &hash) {
            Ok(()) => {
                wm.login_account = user.clone();
                wm.cp_pass_buf.clear();
                wm.cp_field = None;
                wm.cp_msg = alloc::format!("Account '{user}' created - login required after restart");
                serial_println!("WM account created '{user}'");
            }
            Err(e) => wm.cp_msg = alloc::string::String::from(e),
        }
    } else {
        if wm.cp_pass_buf.chars().count() < 4 {
            wm.cp_msg = String::from("Password must be at least 4 characters");
            compose(d, wm);
            return;
        }
        let Some(acct) = load_account() else {
            wm.cp_msg = String::from("Account file missing on disk");
            compose(d, wm);
            return;
        };
        // Stage 16.5 item 8: changing the password requires the
        // CURRENT password (verified before anything is saved).
        if !acct_password_ok(&acct, wm.cp_cur_buf.as_bytes()) {
            wm.cp_msg = String::from("Current password incorrect");
            wm.cp_cur_buf.clear();
            serial_println!("WM account change denied (bad current password)");
            compose(d, wm);
            return;
        }
        let salt = make_salt();
        let hash = crate::sha256::pbkdf2_hmac_sha256(wm.cp_pass_buf.as_bytes(), &salt, LOGIN_ROUNDS);
        match save_account(&acct.user, &salt, &hash) {
            Ok(()) => {
                wm.cp_pass_buf.clear();
                wm.cp_cur_buf.clear();
                wm.cp_field = None;
                wm.cp_msg = String::from("Password changed");
                serial_println!("WM account password changed");
            }
            Err(e) => wm.cp_msg = alloc::string::String::from(e),
        }
    }
    compose(d, wm);
}

fn cp_client_click(d: &mut Display, wm: &mut WindowManager, x: i32, y: i32) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::ControlPanel).cloned() else { return };
    for i in 0..5i32 {
        if in_rect(x, y, cp_section_rect(&win, i)) {
            wm.cp_section = i as u8;
            wm.cp_field = None;
            let name = ["Date & Time", "Display", "System", "Account", "Sound"][i as usize];
            serial_println!("WM cp section {name}");
            compose(d, wm);
            return;
        }
    }
    if wm.cp_section == 3 {
        if wm.login_account.is_empty() && in_rect(x, y, cp_acct_user_rect(&win)) {
            wm.cp_field = Some(0);
            compose(d, wm);
            return;
        }
        if in_rect(x, y, cp_acct_pass_rect(&win)) {
            wm.cp_field = Some(1);
            compose(d, wm);
            return;
        }
        if !wm.login_account.is_empty() && in_rect(x, y, cp_acct_cur_rect(&win)) {
            wm.cp_field = Some(2);
            compose(d, wm);
            return;
        }
        if in_rect(x, y, cp_acct_btn_rect(&win, !wm.login_account.is_empty())) {
            cp_account_submit(d, wm);
            return;
        }
    }
    if wm.cp_section == 4 {
        // Stage 18: click/drag the volume slider (0..100 along its width).
        let vr = cp_volume_rect(&win);
        if in_rect(x, y, (vr.0, vr.1 - 6, vr.2, vr.3 + 12)) {
            let level = (((x - vr.0).max(0) as u32) * 100 / vr.2.max(1) as u32).min(100);
            crate::ac97::set_volume_persisted(level);
            serial_println!("WM volume set to {level}%");
            compose(d, wm);
            return;
        }
    }
    if wm.cp_section == 1 {
        for i in 0..WALLPAPER_THEMES.len() as i32 {
            if in_rect(x, y, cp_theme_rect(&win, i)) {
                set_wallpaper_theme(d, wm, i as u8);
                compose(d, wm);
                return;
            }
        }
    }
    compose(d, wm);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TmBtn {
    Focus,
    Min,
    Close,
}

fn tm_row_rect(win: &Window, i: i32) -> (i32, i32, i32, i32) {
    let (cx, cy, cw, _) = win.client_rect();
    (cx + 8, cy + 44 + i * 36, cw - 16, 32)
}
fn tm_btn_rect(win: &Window, i: i32, btn: TmBtn) -> (i32, i32, i32, i32) {
    let (cx, _cy, cw, _) = win.client_rect();
    let r = tm_row_rect(win, i);
    let bx = match btn {
        TmBtn::Focus => cx + cw - 240,
        TmBtn::Min => cx + cw - 168,
        TmBtn::Close => cx + cw - 96,
    };
    (bx, r.1 + 4, 64, 24)
}

fn draw_task_manager(d: &mut Display, wm: &WindowManager, win: &Window) {
    let (cx, cy, _cw, ch) = win.client_rect();
    d.draw_text((cx + 12).max(0) as usize, (cy + 14).max(0) as usize, "Window", DIM, 1);
    d.draw_text((cx + 300).max(0) as usize, (cy + 14).max(0) as usize, "State", DIM, 1);
    for (i, w) in wm.windows.iter().enumerate() {
        let r = tm_row_rect(win, i as i32);
        if wm.focused == Some(w.id) && !w.minimized {
            d.blend_rounded_rect(r.0.max(0) as usize, r.1.max(0) as usize, r.2 as usize, r.3 as usize, WHITE, 36, 7);
        }
        draw_kind_icon(d, w.kind, cx + 14, r.1 + 10);
        d.draw_text((cx + 36).max(0) as usize, (r.1 + 8).max(0) as usize, &w.title, PAPER, 2);
        let state = if wm.focused == Some(w.id) && !w.minimized {
            "Focused"
        } else if w.minimized {
            "Minimized"
        } else {
            "Open"
        };
        d.draw_text((cx + 300).max(0) as usize, (r.1 + 10).max(0) as usize, state, DIM, 1);
        for (btn, label) in [
            (TmBtn::Focus, "Focus"),
            (TmBtn::Min, if w.minimized { "Restore" } else { "Min" }),
            (TmBtn::Close, "Close"),
        ] {
            let br = tm_btn_rect(win, i as i32, btn);
            let col = if btn == TmBtn::Close { (150, 50, 44) } else { (52, 60, 80) };
            d.fill_rounded_rect(br.0.max(0) as usize, br.1.max(0) as usize, br.2 as usize, br.3 as usize, 6, col);
            let tw = (label.len() * 8) as i32;
            d.draw_text((br.0 + (br.2 - tw) / 2).max(0) as usize, (br.1 + 7).max(0) as usize, label, PAPER, 1);
        }
    }
    if wm.windows.is_empty() {
        d.draw_text((cx + 12).max(0) as usize, (cy + 60).max(0) as usize, "(no windows open)", DIM, 2);
    }
    let frames = memory::total_frames();
    let foot = alloc::format!(
        "Memory: {frames} frames ({} MiB) | heap 64 MiB | {} windows | uptime {}",
        frames * 4 / 1024,
        wm.windows.len(),
        fmt_hms(wm.tick_count)
    );
    d.draw_text((cx + 12).max(0) as usize, (cy + ch - 30).max(0) as usize, &foot, DIM, 1);
}

fn tm_client_click(d: &mut Display, wm: &mut WindowManager, x: i32, y: i32) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::TaskManager).cloned() else { return };
    for i in 0..wm.windows.len() {
        for btn in [TmBtn::Focus, TmBtn::Min, TmBtn::Close] {
            if in_rect(x, y, tm_btn_rect(&win, i as i32, btn)) {
                let id = wm.windows[i].id;
                match btn {
                    TmBtn::Focus => {
                        if wm.windows[i].minimized {
                            wm.windows[i].minimized = false;
                        }
                        wm.focus_window(i);
                        serial_println!("WM taskmgr focus id={id}");
                    }
                    TmBtn::Min => {
                        if wm.windows[i].minimized {
                            wm.windows[i].minimized = false;
                            wm.focus_window(i);
                            serial_println!("WM taskmgr restore id={id}");
                        } else {
                            wm.windows[i].minimized = true;
                            serial_println!("WM minimize id={id}");
                            if wm.focused == Some(id) {
                                wm.focused = wm.windows.iter().rev().find(|w| !w.minimized).map(|w| w.id);
                            }
                        }
                    }
                    TmBtn::Close => {
                        close_window(wm, id);
                    }
                }
                compose(d, wm);
                return;
            }
        }
    }
    compose(d, wm);
}

// ---------------------------------------------- calculator (Stage 12)

const CALC_SCALE: i64 = 10000;
const CALC_GRID: [[&str; 4]; 5] = [
    ["C", "CE", "/", "*"],
    ["7", "8", "9", "-"],
    ["4", "5", "6", "+"],
    ["1", "2", "3", "="],
    ["0", ".", "Del", "="],
];

fn calc_parse(entry: &str) -> i64 {
    let (neg, s) = if let Some(rest) = entry.strip_prefix('-') {
        (true, rest)
    } else {
        (false, entry)
    };
    let (int_part, frac_part) = match s.split_once('.') {
        Some((a, b)) => (a, b),
        None => (s, ""),
    };
    let int_v: i64 = if int_part.is_empty() { 0 } else { int_part.parse().unwrap_or(0) };
    let mut frac_v: i64 = 0;
    let mut mult = CALC_SCALE / 10;
    for c in frac_part.chars().take(4) {
        if let Some(d) = c.to_digit(10) {
            frac_v += (d as i64) * mult;
            mult /= 10;
        }
    }
    let v = int_v * CALC_SCALE + frac_v;
    if neg { -v } else { v }
}

fn calc_format(v: i64) -> String {
    let neg = v < 0;
    let a = v.unsigned_abs();
    let int_part = a / CALC_SCALE as u64;
    let frac = a % CALC_SCALE as u64;
    let mut s = String::new();
    if neg {
        s.push('-');
    }
    s.push_str(&int_part.to_string());
    if frac != 0 {
        let mut f = alloc::format!("{frac:04}");
        while f.ends_with('0') {
            f.pop();
        }
        s.push('.');
        s.push_str(&f);
    }
    s
}

fn calc_apply(acc: i64, op: u8, val: i64) -> Option<i64> {
    match op {
        b'+' => Some(acc + val),
        b'-' => Some(acc - val),
        b'*' => Some((acc as i128 * val as i128 / CALC_SCALE as i128) as i64),
        b'/' => {
            if val == 0 {
                None
            } else {
                Some((acc as i128 * CALC_SCALE as i128 / val as i128) as i64)
            }
        }
        _ => Some(val),
    }
}

fn calc_reset(wm: &mut WindowManager) {
    wm.calc_entry = String::from("0");
    wm.calc_acc = 0;
    wm.calc_op = None;
    wm.calc_fresh = true;
    wm.calc_error = false;
}

fn calc_press(wm: &mut WindowManager, key: u8) {
    if wm.calc_error && (key.is_ascii_digit() || key == b'.' || key == b'C') {
        calc_reset(wm);
        if key == b'C' {
            return;
        }
    }
    match key {
        b'C' => calc_reset(wm),
        b'E' => {
            // Clear entry only.
            wm.calc_entry = String::from("0");
            wm.calc_fresh = true;
            wm.calc_error = false;
        }
        b'D' => {
            if !wm.calc_fresh {
                wm.calc_entry.pop();
                if wm.calc_entry.is_empty() || wm.calc_entry == "-" {
                    wm.calc_entry = String::from("0");
                    wm.calc_fresh = true;
                }
            }
        }
        b'0'..=b'9' => {
            if wm.calc_fresh {
                wm.calc_entry = String::from(key as char);
                wm.calc_fresh = false;
            } else if wm.calc_entry == "0" {
                wm.calc_entry = String::from(key as char);
            } else if wm.calc_entry.len() < 14 {
                wm.calc_entry.push(key as char);
            }
        }
        b'.' => {
            if wm.calc_fresh {
                wm.calc_entry = String::from("0.");
                wm.calc_fresh = false;
            } else if !wm.calc_entry.contains('.') && wm.calc_entry.len() < 14 {
                wm.calc_entry.push('.');
            }
        }
        b'+' | b'-' | b'*' | b'/' => {
            if !wm.calc_fresh {
                let val = calc_parse(&wm.calc_entry);
                let result = match wm.calc_op {
                    Some(p) => calc_apply(wm.calc_acc, p, val),
                    None => Some(val),
                };
                match result {
                    Some(r) => wm.calc_acc = r,
                    None => {
                        wm.calc_error = true;
                        wm.calc_entry = String::from("Error");
                        wm.calc_op = None;
                        wm.calc_fresh = true;
                        return;
                    }
                }
            } else if wm.calc_op.is_none() && wm.calc_entry != "Error" {
                wm.calc_acc = calc_parse(&wm.calc_entry);
            }
            wm.calc_op = Some(key);
            wm.calc_fresh = true;
        }
        b'=' => {
            if let Some(p) = wm.calc_op.take() {
                let val = if wm.calc_fresh { wm.calc_acc } else { calc_parse(&wm.calc_entry) };
                match calc_apply(wm.calc_acc, p, val) {
                    Some(r) => {
                        wm.calc_acc = r;
                        wm.calc_entry = calc_format(r);
                        wm.calc_fresh = true;
                        serial_println!("WM calc result {}", wm.calc_entry);
                    }
                    None => {
                        wm.calc_error = true;
                        wm.calc_entry = String::from("Error");
                        wm.calc_fresh = true;
                    }
                }
            }
        }
        _ => {}
    }
}

fn calc_display_text(wm: &WindowManager) -> String {
    if wm.calc_error {
        return String::from("Error");
    }
    if wm.calc_fresh && wm.calc_op.is_some() {
        calc_format(wm.calc_acc)
    } else {
        wm.calc_entry.clone()
    }
}

fn calc_btn_rect(win: &Window, row: i32, col: i32) -> (i32, i32, i32, i32) {
    let (cx, cy, cw, _) = win.client_rect();
    let bw = (cw - 32 - 3 * 8) / 4;
    (cx + 16 + col * (bw + 8), cy + 84 + row * 52, bw, 44)
}

fn draw_calculator(d: &mut Display, wm: &WindowManager, win: &Window) {
    let (cx, cy, cw, _ch) = win.client_rect();
    d.fill_rounded_rect((cx + 16).max(0) as usize, (cy + 16).max(0) as usize, (cw - 32).max(0) as usize, 52, 8, (10, 14, 24));
    let text = calc_display_text(wm);
    let tl = text.len() as i32;
    let (tx, scale) = if tl > 10 {
        (cx + cw - 24 - tl * 13, 2)
    } else {
        (cx + cw - 24 - tl * 20, 3)
    };
    d.draw_text(tx.max(0) as usize, (cy + 28) as usize, &text, PAPER, scale);
    if let Some(op) = wm.calc_op {
        let opl = alloc::format!("acc {} {}", calc_format(wm.calc_acc), op as char);
        d.draw_text((cx + 24).max(0) as usize, (cy + 24) as usize, &opl, DIM, 1);
    }
    for (r, row) in CALC_GRID.iter().enumerate() {
        for (c, label) in row.iter().enumerate() {
            let (bx, by, bw, bh) = calc_btn_rect(win, r as i32, c as i32);
            let is_op = matches!(*label, "+" | "-" | "*" | "/" | "=");
            let col = if *label == "C" || *label == "CE" {
                (150, 50, 44)
            } else if is_op {
                (255, 140, 40)
            } else {
                (52, 60, 80)
            };
            d.fill_rounded_rect(bx.max(0) as usize, by.max(0) as usize, bw as usize, bh as usize, 8, col);
            d.blend_rounded_rect(bx.max(0) as usize, by.max(0) as usize, bw as usize, 12, WHITE, 30, 8);
            let tw = (label.len() * 13) as i32;
            d.draw_text((bx + (bw - tw) / 2).max(0) as usize, (by + 13) as usize, label, PAPER, 2);
        }
    }
}

fn calc_client_click(d: &mut Display, wm: &mut WindowManager, x: i32, y: i32) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Calculator).cloned() else { return };
    for r in 0..5i32 {
        for c in 0..4i32 {
            if in_rect(x, y, calc_btn_rect(&win, r, c)) {
                let label = CALC_GRID[r as usize][c as usize];
                let key = match label {
                    "Del" => b'D',
                    "CE" => b'E',
                    s if s.len() == 1 => s.as_bytes()[0],
                    _ => b'?',
                };
                calc_press(wm, key);
                compose(d, wm);
                return;
            }
        }
    }
}

// ------------------------------------------------- paint (Stage 12)

const PAINT_W: usize = 500;
const PAINT_H: usize = 280;
const PAINT_BG: Color = (242, 242, 238);
const PAINT_COLORS: [Color; 8] = [
    (20, 20, 24),
    (255, 59, 48),
    (255, 140, 0),
    (255, 214, 64),
    (0, 200, 120),
    (45, 127, 249),
    (150, 90, 255),
    (255, 105, 180),
];

fn rgb565(c: Color) -> u16 {
    let r5 = (c.0 >> 3) as u16;
    let g6 = (c.1 >> 2) as u16;
    let b5 = (c.2 >> 3) as u16;
    (r5 << 11) | (g6 << 5) | b5
}
fn from565(v: u16) -> Color {
    let r5 = ((v >> 11) & 0x1F) as u8;
    let g6 = ((v >> 5) & 0x3F) as u8;
    let b5 = (v & 0x1F) as u8;
    ((r5 << 3) | (r5 >> 2), (g6 << 2) | (g6 >> 4), (b5 << 3) | (b5 >> 2))
}

fn ensure_paint_canvas(wm: &mut WindowManager) {
    if wm.paint_buf.len() != PAINT_W * PAINT_H * 2 {
        let bg = rgb565(PAINT_BG).to_le_bytes();
        wm.paint_buf = alloc::vec![0u8; PAINT_W * PAINT_H * 2];
        for px in wm.paint_buf.chunks_exact_mut(2) {
            px.copy_from_slice(&bg);
        }
    }
}

fn paint_canvas_rect(win: &Window) -> (i32, i32, i32, i32) {
    let (cx, cy, _, _) = win.client_rect();
    (cx + 16, cy + 56, PAINT_W as i32, PAINT_H as i32)
}
fn paint_swatch_rect(win: &Window, i: i32) -> (i32, i32, i32, i32) {
    let (cx, cy, _, _) = win.client_rect();
    (cx + 16 + i * 30, cy + 14, 24, 24)
}
fn paint_btn_rect(win: &Window, which: u8) -> (i32, i32, i32, i32) {
    let (cx, cy, cw, _) = win.client_rect();
    let x = match which {
        0 => cx + 16 + 8 * 30 + 12, // Erase
        1 => cx + cw - 176,          // Save
        _ => cx + cw - 88,           // Clear
    };
    (x, cy + 12, 80, 28)
}

fn paint_plot(wm: &mut WindowManager, x: i32, y: i32) {
    if x < 0 || y < 0 || x as usize >= PAINT_W || y as usize >= PAINT_H {
        return;
    }
    let v = rgb565(wm.paint_color).to_le_bytes();
    for dy in -2..=2i32 {
        for dx in -2..=2i32 {
            if dx * dx + dy * dy > 5 {
                continue;
            }
            let (px, py) = (x + dx, y + dy);
            if px >= 0 && py >= 0 && (px as usize) < PAINT_W && (py as usize) < PAINT_H {
                let o = ((py as usize) * PAINT_W + px as usize) * 2;
                if o + 1 < wm.paint_buf.len() {
                    wm.paint_buf[o..o + 2].copy_from_slice(&v);
                }
            }
        }
    }
}

fn paint_stroke(wm: &mut WindowManager, x0: i32, y0: i32, x1: i32, y1: i32) {
    let steps = ((x1 - x0).abs()).max((y1 - y0).abs()).max(1);
    for i in 0..=steps {
        let x = x0 + (x1 - x0) * i / steps;
        let y = y0 + (y1 - y0) * i / steps;
        paint_plot(wm, x, y);
    }
}

fn draw_paint_canvas_pixels(d: &mut Display, wm: &WindowManager, win: &Window) {
    let (ox, oy, _, _) = paint_canvas_rect(win);
    if wm.paint_buf.len() != PAINT_W * PAINT_H * 2 {
        return;
    }
    for y in 0..PAINT_H {
        let row = y * PAINT_W * 2;
        for x in 0..PAINT_W {
            let o = row + x * 2;
            let v = u16::from_le_bytes([wm.paint_buf[o], wm.paint_buf[o + 1]]);
            d.put_pixel((ox as usize) + x, (oy as usize) + y, from565(v));
        }
    }
}

fn draw_paint(d: &mut Display, wm: &WindowManager, win: &Window) {
    let (cx, cy, cw, _) = win.client_rect();
    for i in 0..PAINT_COLORS.len() {
        let r = paint_swatch_rect(win, i as i32);
        d.fill_rounded_rect(r.0.max(0) as usize, r.1.max(0) as usize, r.2 as usize, r.3 as usize, 5, PAINT_COLORS[i]);
        if wm.paint_color == PAINT_COLORS[i] {
            d.outline_rect(r.0.max(0) as usize, r.1.max(0) as usize, r.2 as usize, r.3 as usize, ACCENT, 2);
        }
    }
    for (which, label) in [(0u8, "Erase"), (1, "Save"), (2, "Clear")] {
        let r = paint_btn_rect(win, which);
        let col = if which == 1 { (40, 110, 70) } else { (52, 60, 80) };
        d.fill_rounded_rect(r.0.max(0) as usize, r.1.max(0) as usize, r.2 as usize, r.3 as usize, 7, col);
        let tw = (label.len() * 8) as i32;
        d.draw_text((r.0 + (r.2 - tw) / 2).max(0) as usize, (r.1 + 8).max(0) as usize, label, PAPER, 1);
    }
    let (ox, oy, ow, oh) = paint_canvas_rect(win);
    d.outline_rect(ox.max(0) as usize, oy.max(0) as usize, ow as usize, oh as usize, (140, 150, 175), 1);
    draw_paint_canvas_pixels(d, wm, win);
    d.draw_text((cx + 16).max(0) as usize, (cy + 48).max(0) as usize, "Canvas saves to /drawing.rgb565", DIM, 1);
    let _ = cw;
}

fn paint_save(wm: &mut WindowManager) {
    ensure_paint_canvas(wm);
    let mut data: Vec<u8> = Vec::new();
    data.extend_from_slice(alloc::format!("WINPAINT1 {PAINT_W} {PAINT_H}\n").as_bytes());
    data.extend_from_slice(&wm.paint_buf);
    let idx = match crate::fs::find_child(0, "drawing.rgb565") {
        Some(i) => i,
        None => match crate::fs::create(0, "drawing.rgb565", false) {
            Ok(i) => i,
            Err(e) => {
                serial_println!("WM paint save FAILED: {e}");
                return;
            }
        },
    };
    match crate::fs::write_file(idx, &data) {
        Ok(()) => {
            serial_println!("WM paint saved /drawing.rgb565 ({} bytes)", data.len());
        }
        Err(e) => {
            serial_println!("WM paint save FAILED: {e}");
        }
    }
}

fn paint_client_click(d: &mut Display, wm: &mut WindowManager, x: i32, y: i32) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Paint).cloned() else { return };
    ensure_paint_canvas(wm);
    for i in 0..PAINT_COLORS.len() {
        if in_rect(x, y, paint_swatch_rect(&win, i as i32)) {
            wm.paint_color = PAINT_COLORS[i];
            compose(d, wm);
            return;
        }
    }
    for which in 0..3u8 {
        if in_rect(x, y, paint_btn_rect(&win, which)) {
            match which {
                0 => wm.paint_color = PAINT_BG,
                1 => paint_save(wm),
                _ => {
                    let bg = rgb565(PAINT_BG).to_le_bytes();
                    for px in wm.paint_buf.chunks_exact_mut(2) {
                        px.copy_from_slice(&bg);
                    }
                    serial_println!("WM paint cleared");
                }
            }
            compose(d, wm);
            return;
        }
    }
    let (ox, oy, ow, oh) = paint_canvas_rect(&win);
    if in_rect(x, y, (ox, oy, ow, oh)) {
        let (rx, ry) = (x - ox, y - oy);
        wm.paint_drawing = true;
        wm.paint_last = Some((rx, ry));
        paint_plot(wm, rx, ry);
    }
    compose(d, wm);
}

// ---------------------------------------------- image viewer (Stage 12)

fn open_image_viewer(wm: &mut WindowManager, idx: usize) {
    let name = crate::fs::entry_name(idx);
    let mut buf: Vec<u8> = Vec::new();
    let parsed = crate::fs::read_file(idx, &mut buf).map(|_| {
        let text = String::from_utf8_lossy(&buf).into_owned();
        let nl = text.find('\n').ok_or("bad paint file header")?;
        let head = &text[..nl];
        let mut parts = head.split_whitespace();
        if parts.next() != Some("WINPAINT1") {
            return Err("not a Paint file");
        }
        let w: usize = parts.next().and_then(|s| s.parse().ok()).ok_or("bad width")?;
        let h: usize = parts.next().and_then(|s| s.parse().ok()).ok_or("bad height")?;
        let data_start = nl + 1;
        if buf.len() < data_start + w * h * 2 {
            return Err("paint file truncated");
        }
        Ok((w as u16, h as u16, buf[data_start..].to_vec()))
    });
    match parsed {
        Ok(Ok((w, h, data))) => {
            wm.img_buf = data;
            wm.img_w = w;
            wm.img_h = h;
            wm.img_msg.clear();
            serial_println!("WM imageviewer {} ({}x{})", crate::fs::path_of(idx), w, h);
        }
        Ok(Err(e)) => {
            wm.img_buf.clear();
            wm.img_w = 0;
            wm.img_h = 0;
            wm.img_msg = alloc::format!("{e}: {name}");
            serial_println!("WM imageviewer FAILED {e}");
        }
        Err(e) => {
            wm.img_buf.clear();
            wm.img_msg = alloc::string::String::from(e);
        }
    }
    let id = open_or_focus(wm, WinKind::ImageViewer);
    if let Some(pos) = wm.find_pos(id) {
        wm.windows[pos].title = alloc::format!("Image Viewer - {name}");
    }
}

fn draw_image_viewer(d: &mut Display, wm: &WindowManager, win: &Window) {
    let (cx, cy, cw, ch) = win.client_rect();
    if !wm.img_msg.is_empty() {
        d.draw_text((cx + 16).max(0) as usize, (cy + 16).max(0) as usize, &wm.img_msg, RED, 2);
        return;
    }
    if wm.img_buf.is_empty() || wm.img_w == 0 || wm.img_h == 0 {
        d.draw_text((cx + 16).max(0) as usize, (cy + 16).max(0) as usize, "No image loaded", DIM, 2);
        return;
    }
    let (iw, ih) = (wm.img_w as i32, wm.img_h as i32);
    let avail_w = (cw - 24).max(1);
    let avail_h = (ch - 24).max(1);
    let mut dw = avail_w;
    let mut dh = dw * ih / iw.max(1);
    if dh > avail_h {
        dh = avail_h;
        dw = dh * iw / ih.max(1);
    }
    let ox = cx + (cw - dw) / 2;
    let oy = cy + (ch - dh) / 2;
    for dy in 0..dh.max(0) {
        let sy = (dy * ih / dh.max(1)).min(ih - 1).max(0) as usize;
        for dx in 0..dw.max(0) {
            let sx = (dx * iw / dw.max(1)).min(iw - 1).max(0) as usize;
            let o = (sy * iw as usize + sx) * 2;
            if o + 1 < wm.img_buf.len() {
                let v = u16::from_le_bytes([wm.img_buf[o], wm.img_buf[o + 1]]);
                d.put_pixel((ox + dx).max(0) as usize, (oy + dy).max(0) as usize, from565(v));
            }
        }
    }
}

// ---------------------------------------------- minesweeper (Stage 12)

const MINE_W: usize = 9;
const MINE_H: usize = 9;
const MINE_COUNT: usize = 10;
const MINE_CELL: i32 = 34;

fn ensure_minesweeper(wm: &mut WindowManager) {
    if wm.mine_cells.is_empty() {
        reset_minesweeper(wm);
    }
}
fn reset_minesweeper(wm: &mut WindowManager) {
    wm.mine_cells = alloc::vec![false; MINE_W * MINE_H];
    wm.mine_revealed = alloc::vec![false; MINE_W * MINE_H];
    wm.mine_flagged = alloc::vec![false; MINE_W * MINE_H];
    wm.mine_started = false;
    wm.mine_over = false;
    wm.mine_won = false;
    wm.mine_revealed_count = 0;
    serial_println!("WM minesweeper new-game");
}
fn mine_place(wm: &mut WindowManager, safe: usize) {
    let dt = rtc::read();
    let mut state = (dt.sec as u32)
        .wrapping_add((dt.min as u32) << 8)
        .wrapping_add((dt.hour as u32) << 16)
        .wrapping_add((dt.day as u32) << 24)
        .wrapping_add(wm.tick_count.wrapping_mul(0x9E3779B1))
        .wrapping_add(0x2545F491);
    let mut rnd = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    let (sx, sy) = ((safe % MINE_W) as i32, (safe / MINE_W) as i32);
    let mut cand: Vec<usize> = Vec::new();
    for i in 0..MINE_W * MINE_H {
        let (x, y) = ((i % MINE_W) as i32, (i / MINE_W) as i32);
        if (x - sx).abs() <= 1 && (y - sy).abs() <= 1 {
            continue;
        }
        cand.push(i);
    }
    for i in (1..cand.len()).rev() {
        let j = (rnd() as usize) % (i + 1);
        cand.swap(i, j);
    }
    for &c in cand.iter().take(MINE_COUNT) {
        wm.mine_cells[c] = true;
    }
    wm.mine_started = true;
}
fn mine_neighbors(wm: &WindowManager, idx: usize) -> usize {
    let (x, y) = ((idx % MINE_W) as i32, (idx / MINE_W) as i32);
    let mut n = 0;
    for dy in -1..=1i32 {
        for dx in -1..=1i32 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let (nx, ny) = (x + dx, y + dy);
            if nx >= 0 && ny >= 0 && (nx as usize) < MINE_W && (ny as usize) < MINE_H {
                if wm.mine_cells[ny as usize * MINE_W + nx as usize] {
                    n += 1;
                }
            }
        }
    }
    n
}
fn mine_reveal(wm: &mut WindowManager, idx: usize) {
    if wm.mine_over || wm.mine_revealed[idx] || wm.mine_flagged[idx] {
        return;
    }
    if !wm.mine_started {
        mine_place(wm, idx);
    }
    if wm.mine_cells[idx] {
        wm.mine_over = true;
        wm.mine_revealed[idx] = true;
        serial_println!("WM minesweeper boom idx={idx}");
        return;
    }
    let mut stack: Vec<usize> = alloc::vec![idx];
    while let Some(cur) = stack.pop() {
        if wm.mine_revealed[cur] || wm.mine_flagged[cur] {
            continue;
        }
        wm.mine_revealed[cur] = true;
        wm.mine_revealed_count += 1;
        if mine_neighbors(wm, cur) == 0 {
            let (x, y) = ((cur % MINE_W) as i32, (cur / MINE_W) as i32);
            for dy in -1..=1i32 {
                for dx in -1..=1i32 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let (nx, ny) = (x + dx, y + dy);
                    if nx >= 0 && ny >= 0 && (nx as usize) < MINE_W && (ny as usize) < MINE_H {
                        let n = ny as usize * MINE_W + nx as usize;
                        if !wm.mine_revealed[n] && !wm.mine_flagged[n] {
                            stack.push(n);
                        }
                    }
                }
            }
        }
    }
    serial_println!("WM minesweeper reveal idx={idx} opened={}", wm.mine_revealed_count);
    if wm.mine_revealed_count >= MINE_W * MINE_H - MINE_COUNT {
        wm.mine_won = true;
        wm.mine_over = true;
        serial_println!("WM minesweeper won");
    }
}
fn mine_flag_toggle(wm: &mut WindowManager, idx: usize) {
    if wm.mine_over || wm.mine_revealed[idx] {
        return;
    }
    wm.mine_flagged[idx] = !wm.mine_flagged[idx];
    serial_println!(
        "WM minesweeper flag idx={idx} {}",
        if wm.mine_flagged[idx] { "on" } else { "off" }
    );
}
fn mine_grid_origin(win: &Window) -> (i32, i32) {
    let (cx, cy, cw, _) = win.client_rect();
    let gw = (MINE_W as i32) * MINE_CELL;
    (cx + (cw - gw) / 2, cy + 64)
}
fn mine_newgame_rect(win: &Window) -> (i32, i32, i32, i32) {
    let (cx, cy, cw, _) = win.client_rect();
    (cx + cw - 118, cy + 12, 102, 28)
}
fn mine_cell_at(win: &Window, x: i32, y: i32) -> Option<usize> {
    let (gx, gy) = mine_grid_origin(win);
    if x < gx || y < gy {
        return None;
    }
    let col = (x - gx) / MINE_CELL;
    let row = (y - gy) / MINE_CELL;
    if col < 0 || row < 0 || col as usize >= MINE_W || row as usize >= MINE_H {
        return None;
    }
    Some(row as usize * MINE_W + col as usize)
}
fn draw_minesweeper(d: &mut Display, wm: &WindowManager, win: &Window) {
    let (cx, cy, cw, _) = win.client_rect();
    let flags = wm.mine_flagged.iter().filter(|&&f| f).count();
    let status = if wm.mine_won {
        String::from("You win! Click New Game.")
    } else if wm.mine_over {
        String::from("Boom! Click New Game to retry.")
    } else if !wm.mine_started {
        String::from("Click a square to start (first click is safe)")
    } else {
        alloc::format!("{} mines left", MINE_COUNT - flags.min(MINE_COUNT))
    };
    d.draw_text((cx + 16).max(0) as usize, (cy + 18).max(0) as usize, &status, PAPER, 1);
    let nr = mine_newgame_rect(win);
    d.fill_rounded_rect(nr.0.max(0) as usize, nr.1.max(0) as usize, nr.2 as usize, nr.3 as usize, 7, (52, 60, 80));
    d.draw_text((nr.0 + 14).max(0) as usize, (nr.1 + 8).max(0) as usize, "New Game", PAPER, 1);
    let (gx, gy) = mine_grid_origin(win);
    for row in 0..MINE_H {
        for col in 0..MINE_W {
            let idx = row * MINE_W + col;
            let x = gx + (col as i32) * MINE_CELL;
            let y = gy + (row as i32) * MINE_CELL;
            let (xu, yu) = (x.max(0) as usize, y.max(0) as usize);
            let revealed = wm.mine_revealed[idx] || (wm.mine_over && wm.mine_cells[idx]);
            if !revealed {
                d.fill_rounded_rect(xu, yu, (MINE_CELL - 3) as usize, (MINE_CELL - 3) as usize, 5, (86, 98, 128));
                d.blend_rounded_rect(xu, yu, (MINE_CELL - 3) as usize, 8, WHITE, 46, 5);
                if wm.mine_flagged[idx] {
                    d.draw_text(xu + 10, yu + 8, "F", RED, 2);
                }
            } else if wm.mine_cells[idx] {
                d.fill_rounded_rect(xu, yu, (MINE_CELL - 3) as usize, (MINE_CELL - 3) as usize, 5, (70, 36, 36));
                d.disc(x + 15, y + 15, 8, (18, 20, 28));
                d.disc(x + 12, y + 12, 2, WHITE);
            } else {
                d.fill_rounded_rect(xu, yu, (MINE_CELL - 3) as usize, (MINE_CELL - 3) as usize, 5, (30, 34, 48));
                let n = mine_neighbors(wm, idx);
                if n > 0 {
                    let colr = match n {
                        1 => (110, 170, 255),
                        2 => (120, 255, 190),
                        3 => (255, 120, 110),
                        4 => (190, 140, 255),
                        _ => (255, 210, 120),
                    };
                    let mut sbuf = [0u8; 1];
                    sbuf[0] = b'0' + n as u8;
                    let s = core::str::from_utf8(&sbuf).unwrap_or("");
                    d.draw_text(xu + 11, yu + 8, s, colr, 2);
                }
            }
        }
    }
    let _ = cw;
}
fn mine_client_click(d: &mut Display, wm: &mut WindowManager, x: i32, y: i32) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Minesweeper).cloned() else { return };
    ensure_minesweeper(wm);
    if in_rect(x, y, mine_newgame_rect(&win)) {
        reset_minesweeper(wm);
        compose(d, wm);
        return;
    }
    if let Some(idx) = mine_cell_at(&win, x, y) {
        mine_reveal(wm, idx);
    }
    compose(d, wm);
}

// ---------------------------------------------- login screen (Stage 12)

// Stage 16.5 item 8: PBKDF2-HMAC-SHA256 with >= 10000 rounds for
// new/changed passwords. Legacy user.cfg files (no rounds= line)
// were hashed with the old iterated SHA-256 KDF at 1000 rounds and
// are still verified that way (load_account marks them legacy).
const LOGIN_ROUNDS: usize = 10000;
const LEGACY_ROUNDS: usize = 1000;

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::new();
    for b in bytes {
        s.push_str(&alloc::format!("{b:02x}"));
    }
    s
}
fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let hi = (b[i] as char).to_digit(16)? as u8;
        let lo = (b[i + 1] as char).to_digit(16)? as u8;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

struct Account {
    user: String,
    salt: Vec<u8>,
    hash: [u8; 32],
    rounds: usize,
    pbkdf2: bool, // false = legacy pre-16.5 iterated-SHA256 KDF
}

/// Constant-time password verification against a loaded account
/// (PBKDF2 for current files, legacy KDF for old ones).
fn acct_password_ok(acct: &Account, password: &[u8]) -> bool {
    let digest = if acct.pbkdf2 {
        crate::sha256::pbkdf2_hmac_sha256(password, &acct.salt, acct.rounds)
    } else {
        crate::sha256::kdf(&acct.salt, password, acct.rounds)
    };
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= digest[i] ^ acct.hash[i];
    }
    diff == 0
}

fn load_account() -> Option<Account> {
    let idx = crate::fs::resolve("/.config/user.cfg", 0)?;
    let mut buf: Vec<u8> = Vec::new();
    crate::fs::read_file(idx, &mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let mut user = String::new();
    let mut salt: Vec<u8> = Vec::new();
    let mut hash: Option<Vec<u8>> = None;
    let mut rounds: Option<usize> = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("user=") {
            user = String::from(v.trim());
        } else if let Some(v) = line.strip_prefix("salt=") {
            salt = hex_decode(v.trim())?;
        } else if let Some(v) = line.strip_prefix("hash=") {
            hash = hex_decode(v.trim());
        } else if let Some(v) = line.strip_prefix("rounds=") {
            rounds = v.trim().parse().ok();
        }
    }
    let hv = hash?;
    if hv.len() != 32 || user.is_empty() {
        return None;
    }
    let mut h = [0u8; 32];
    h.copy_from_slice(&hv);
    // No rounds= line: legacy iterated-SHA256 file (1000 rounds).
    let (rounds, pbkdf2) = match rounds {
        Some(r) if r > 0 => (r, true),
        _ => (LEGACY_ROUNDS, false),
    };
    Some(Account { user, salt, hash: h, rounds, pbkdf2 })
}

fn save_account(user: &str, salt: &[u8], hash: &[u8; 32]) -> Result<(), &'static str> {
    let cfg = match crate::fs::find_child(0, ".config") {
        Some(i) => i,
        None => crate::fs::create(0, ".config", true)?,
    };
    let file = match crate::fs::find_child(cfg, "user.cfg") {
        Some(i) => i,
        None => crate::fs::create(cfg, "user.cfg", false)?,
    };
    let content = alloc::format!(
        "user={user}\nsalt={}\nhash={}\nrounds={LOGIN_ROUNDS}\n",
        hex_encode(salt),
        hex_encode(hash)
    );
    crate::fs::write_file(file, content.as_bytes())
}

fn make_salt() -> Vec<u8> {
    // Stage 16.5 item 8: salt entropy from TSC mixed with RTC
    // date/time (the previous RTC-only xorshift was predictable
    // within a second's resolution).
    let tsc: u64;
    unsafe {
        let lo: u64;
        let hi: u64;
        core::arch::asm!("rdtsc", out("rax") lo, out("rdx") hi, options(nomem, nostack));
        tsc = (hi << 32) | lo;
    }
    let dt = rtc::read();
    let rtc_mix = ((rtc::unix_seconds() as u64) << 32)
        ^ ((dt.year as u64) << 40)
        ^ ((dt.month as u64) << 44)
        ^ ((dt.day as u64) << 48)
        ^ ((dt.hour as u64) << 52)
        ^ ((dt.min as u64) << 56)
        ^ (dt.sec as u64);
    let mut state = tsc ^ rtc_mix.rotate_left(17) ^ 0x9E37_79B9_7F4A_7C15;
    let mut out: Vec<u8> = Vec::new();
    while out.len() < 16 {
        // xorshift64*
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let v = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.truncate(16);
    out
}

fn login_rects(sw: i32, sh: i32) -> ((i32, i32, i32, i32), (i32, i32, i32, i32), (i32, i32, i32, i32), (i32, i32, i32, i32), (i32, i32, i32, i32)) {
    let pw = 380;
    let ph = 320;
    let px = (sw - pw) / 2;
    let py = (sh - TASKBAR_H - ph) / 2;
    let panel = (px, py, pw, ph);
    let user_r = (px + 40, py + 108, pw - 80, 34);
    let pass_r = (px + 40, py + 168, pw - 80, 34);
    let btn_r = (px + 40, py + 218, pw - 80, 36);
    let reset_r = (px + 40, py + ph - 36, pw - 80, 24);
    (panel, user_r, pass_r, btn_r, reset_r)
}

fn draw_login(d: &mut Display, wm: &WindowManager) {
    if !wm.login_active {
        return;
    }
    let (sw, sh) = (d.dimensions().0 as i32, d.dimensions().1 as i32);
    d.blend_rect(0, 0, sw as usize, sh as usize, (8, 10, 18), 175);
    let (panel, user_r, pass_r, btn_r, reset_r) = login_rects(sw, sh);
    let (px, py, pw, ph) = panel;
    d.blend_rounded_rect((px + 10).max(0) as usize, (py + 12).max(0) as usize, pw as usize, ph as usize, BLACK, 110, 14);
    d.fill_rounded_rect(px.max(0) as usize, py.max(0) as usize, pw as usize, ph as usize, 14, (90, 140, 220));
    d.blend_rounded_rect_glass((px + 1).max(0) as usize, (py + 1).max(0) as usize, (pw - 2) as usize, (ph - 2) as usize, (20, 26, 40), 232, 13, true, true);
    draw_logo(d, px + pw / 2 - 20, py + 18, 40);
    d.draw_text_bold((px + pw / 2 - 52).max(0) as usize, (py + 64).max(0) as usize, "WinRus", PAPER, 3);
    d.draw_text((px + 40).max(0) as usize, (py + 92).max(0) as usize, "User name", DIM, 1);
    d.draw_text((px + 40).max(0) as usize, (py + 152).max(0) as usize, "Password", DIM, 1);
    let field = |d: &mut Display, r: (i32, i32, i32, i32), focused: bool, text: &str, placeholder: &str| {
        d.fill_rounded_rect(r.0.max(0) as usize, r.1.max(0) as usize, r.2 as usize, r.3 as usize, 7, if focused { (30, 44, 74) } else { (12, 16, 26) });
        if focused {
            d.outline_rect(r.0.max(0) as usize, r.1.max(0) as usize, r.2 as usize, r.3 as usize, ACCENT, 1);
        }
        if text.is_empty() {
            d.draw_text((r.0 + 12).max(0) as usize, (r.1 + 9).max(0) as usize, placeholder, DIM, 1);
        } else {
            d.draw_text((r.0 + 12).max(0) as usize, (r.1 + 8).max(0) as usize, text, PAPER, 2);
        }
    };
    field(d, user_r, wm.login_field == 0, &wm.login_user_buf, "user name");
    let masked: String = "*".repeat(wm.login_pass_buf.chars().count());
    field(d, pass_r, wm.login_field == 1, &masked, "password (Enter to sign in)");
    d.fill_rounded_rect(btn_r.0.max(0) as usize, btn_r.1.max(0) as usize, btn_r.2 as usize, btn_r.3 as usize, 8, ACCENT);
    let btw = 9 * 13;
    d.draw_text((btn_r.0 + (btn_r.2 - btw) / 2).max(0) as usize, (btn_r.1 + 9).max(0) as usize, "Sign in", (24, 18, 6), 2);
    if !wm.login_msg.is_empty() {
        d.draw_text((px + 40).max(0) as usize, (py + 262).max(0) as usize, &wm.login_msg, RED, 1);
    }
    let reset_label = if wm.login_reset_armed {
        "Click again to delete the account file"
    } else {
        "Forgot password? Reset account"
    };
    let rtw = (reset_label.len() * 8) as i32;
    d.draw_text((reset_r.0 + (reset_r.2 - rtw) / 2).max(0) as usize, reset_r.1.max(0) as usize, reset_label, DIM, 1);
}

fn attempt_login(d: &mut Display, wm: &mut WindowManager) {
    // Stage 16.5 item 8: growing delay after wrong attempts.
    // Failures #1,#2,#3... block for 5s,10s,20s,40s, then 60s cap.
    let now = rtc::unix_seconds();
    if now < wm.login_blocked_until {
        let wait = wm.login_blocked_until - now;
        wm.login_pass_buf.clear();
        wm.login_msg = alloc::format!("Too many wrong attempts - wait {wait}s");
        serial_println!("WM login blocked ({wait}s remaining)");
        compose(d, wm);
        return;
    }
    let Some(acct) = load_account() else {
        // No account on disk: nothing to verify against.
        wm.login_active = false;
        serial_println!("WM login skipped (no account)");
        compose(d, wm);
        return;
    };
    let user_ok = wm.login_user_buf == acct.user;
    let pass_ok = acct_password_ok(&acct, wm.login_pass_buf.as_bytes());
    if user_ok && pass_ok {
        wm.login_active = false;
        wm.login_pass_buf.clear();
        wm.login_msg.clear();
        wm.login_failures = 0;
        wm.login_blocked_until = 0;
        serial_println!("WM login success '{}'", acct.user);
    } else {
        wm.login_pass_buf.clear();
        wm.login_failures += 1;
        let shift = (wm.login_failures - 1).min(3);
        let delay = (5u32 << shift).min(60);
        wm.login_blocked_until = now + delay;
        wm.login_msg = alloc::format!(
            "Incorrect user name or password (wait {delay}s)"
        );
        serial_println!("WM login failed (attempt {}, delay {delay}s)", wm.login_failures);
    }
    compose(d, wm);
}

fn login_press(d: &mut Display, wm: &mut WindowManager, x: i32, y: i32) {
    let (sw, sh) = (d.dimensions().0 as i32, d.dimensions().1 as i32);
    let (_panel, user_r, pass_r, btn_r, reset_r) = login_rects(sw, sh);
    if in_rect(x, y, reset_r) {
        if wm.login_reset_armed {
            if let Some(idx) = crate::fs::resolve("/.config/user.cfg", 0) {
                let _ = crate::fs::delete(idx);
            }
            wm.login_active = false;
            wm.login_account.clear();
            wm.login_reset_armed = false;
            wm.login_pass_buf.clear();
            serial_println!("WM account reset (user.cfg deleted)");
        } else {
            wm.login_reset_armed = true;
            wm.login_msg = String::from("Owner recovery: deletes the password file");
            serial_println!("WM login reset armed");
        }
        compose(d, wm);
        return;
    }
    if in_rect(x, y, btn_r) {
        attempt_login(d, wm);
        return;
    }
    if in_rect(x, y, user_r) {
        wm.login_field = 0;
    } else if in_rect(x, y, pass_r) {
        wm.login_field = 1;
    }
    compose(d, wm);
}

// ---------------------------------------------- wallpaper themes (Stage 9)

fn apply_wallpaper_theme(d: &mut Display, wm: &WindowManager) {
    d.draw_wallpaper_scene();
    if let Some((color, alpha)) = WALLPAPER_THEMES[wm.wallpaper_theme as usize].1 {
        let (sw, sh) = d.dimensions();
        d.blend_rect(0, 0, sw, sh, color, alpha);
    }
    d.cache_wallpaper();
    d.compute_blurred_wallpaper();
}

fn cycle_wallpaper_theme(d: &mut Display, wm: &mut WindowManager) {
    let next = (wm.wallpaper_theme + 1) % WALLPAPER_THEMES.len() as u8;
    set_wallpaper_theme(d, wm, next);
}

/// Apply a wallpaper theme and persist it to /.config/theme.cfg so
/// it survives reboots (loaded again in WindowManager::new).
fn set_wallpaper_theme(d: &mut Display, wm: &mut WindowManager, idx: u8) {
    if (idx as usize) >= WALLPAPER_THEMES.len() {
        return;
    }
    wm.wallpaper_theme = idx;
    let name = WALLPAPER_THEMES[idx as usize].0;
    serial_println!("WM wallpaper theme {name}");
    apply_wallpaper_theme(d, wm);
    match save_theme(idx) {
        Ok(()) => {
            serial_println!("WM theme saved {name}");
        }
        Err(e) => {
            serial_println!("WM theme save FAILED: {e}");
        }
    }
}

fn save_theme(idx: u8) -> Result<(), &'static str> {
    let cfg = match crate::fs::find_child(0, ".config") {
        Some(i) => i,
        None => crate::fs::create(0, ".config", true)?,
    };
    let file = match crate::fs::find_child(cfg, "theme.cfg") {
        Some(i) => i,
        None => crate::fs::create(cfg, "theme.cfg", false)?,
    };
    let content = alloc::format!("theme={idx}\n");
    crate::fs::write_file(file, content.as_bytes())
}

/// Re-apply the theme loaded from disk (called once at boot).
pub fn apply_saved_theme() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        if wm.wallpaper_theme != 0 {
            apply_wallpaper_theme(d, wm);
        }
    });
}

// ------------------------------------------------- context menu (Stage 9)

fn ctx_item_label(wm: &WindowManager, action: CtxAction) -> String {
    match action {
        CtxAction::OpenFiles => String::from("Open Files"),
        CtxAction::OpenTerminal => String::from("Open Terminal"),
        CtxAction::CycleTheme => {
            let name = WALLPAPER_THEMES[wm.wallpaper_theme as usize].0;
            let mut s = String::from("Wallpaper theme: ");
            s.push_str(name);
            s
        }
        CtxAction::About => String::from("About WinRus"),
        CtxAction::Calculator => String::from("Calculator"),
        CtxAction::Paint => String::from("Paint"),
        CtxAction::Minesweeper => String::from("Minesweeper"),
    }
}

fn ctx_item_at(wm: &WindowManager, x: i32, y: i32) -> Option<usize> {
    let at = wm.ctx_menu?;
    for i in 0..CTX_ITEMS.len() {
        if in_rect(x, y, ctx_item_rect(at, i)) {
            return Some(i);
        }
    }
    None
}

fn draw_ctx_menu(d: &mut Display, wm: &WindowManager) {
    let Some((cx, cy)) = wm.ctx_menu else { return };
    let (x, y) = (cx.max(0) as usize, cy.max(0) as usize);
    let h = ctx_height() as usize;
    d.blend_rounded_rect(x + 8, y + 10, CTX_W as usize, h, BLACK, 90, 10);
    d.fill_rounded_rect(x, y, CTX_W as usize, h, 10, (90, 140, 220));
    d.blend_rounded_rect_glass(x + 1, y + 1, (CTX_W - 2) as usize, h - 2, (20, 26, 40), 238, 9, true, true);
    for (i, &action) in CTX_ITEMS.iter().enumerate() {
        let (ix, iy, iw, ih) = ctx_item_rect((cx, cy), i);
        if wm.ctx_hover == Some(i) {
            d.blend_rounded_rect(ix as usize, iy as usize, iw as usize, ih as usize, WHITE, 55, 8);
        }
        let label = ctx_item_label(wm, action);
        d.draw_text((ix + 14) as usize, (iy + 8) as usize, &label, PAPER, 2);
    }
}

fn do_ctx_action(d: &mut Display, wm: &mut WindowManager, action: CtxAction) {
    match action {
        CtxAction::OpenFiles => {
            open_or_focus(wm, WinKind::Explorer);
        }
        CtxAction::OpenTerminal => {
            open_or_focus(wm, WinKind::Terminal);
            ensure_term_started(wm);
        }
        CtxAction::CycleTheme => cycle_wallpaper_theme(d, wm),
        CtxAction::About => {
            open_or_focus(wm, WinKind::About);
        }
        CtxAction::Calculator => {
            open_or_focus(wm, WinKind::Calculator);
        }
        CtxAction::Paint => {
            ensure_paint_canvas(wm);
            open_or_focus(wm, WinKind::Paint);
        }
        CtxAction::Minesweeper => {
            ensure_minesweeper(wm);
            open_or_focus(wm, WinKind::Minesweeper);
        }
    }
}

fn handle_right_press(d: &mut Display, wm: &mut WindowManager, x: i32, y: i32) {
    if wm.login_active {
        return;
    }
    let (sw, sh) = (d.dimensions().0 as i32, d.dimensions().1 as i32);
    // Minesweeper: right-click flags a square instead of the menu.
    if let Some(ms) = wm.windows.iter().find(|w| w.kind == WinKind::Minesweeper && !w.minimized && w.contains(x, y)).cloned() {
        ensure_minesweeper(wm);
        if let Some(idx) = mine_cell_at(&ms, x, y) {
            mine_flag_toggle(wm, idx);
            compose(d, wm);
        }
        return;
    }
    if y >= taskbar_y(sh) && wm.ctx_menu.is_none() {
        return; // taskbar right-clicks do nothing (no dead entries shown)
    }
    let mx = x.clamp(2, (sw - CTX_W - 4).max(2));
    let my = y.clamp(2, (sh - TASKBAR_H - ctx_height() - 4).max(2));
    // Opening the desktop menu dismisses the other popups.
    set_start_open(wm, false);
    wm.calendar_open = false;
    wm.ctx_menu = Some((mx, my));
    wm.ctx_hover = None;
    serial_println!("WM ctx-menu open @{mx},{my}");
    compose(d, wm);
}

// --------------------------------------------------- Alt+Tab switcher

fn draw_alt_tab_switcher(d: &mut Display, wm: &WindowManager) {
    let Some(sel) = wm.alt_tab_sel else { return };
    let (sw, sh) = (d.dimensions().0 as i32, d.dimensions().1 as i32);
    let n = wm.windows.len();
    if n == 0 {
        return;
    }
    let bw = 320i32;
    let bh = 52 + (n as i32) * 36 + 12;
    let bx = ((sw - bw) / 2).max(0);
    let by = ((sh - TASKBAR_H - bh) / 2).max(20);
    d.blend_rounded_rect((bx + 8) as usize, (by + 10) as usize, bw as usize, bh as usize, BLACK, 100, 12);
    d.fill_rounded_rect(bx as usize, by as usize, bw as usize, bh as usize, 12, (90, 140, 220));
    d.blend_rounded_rect_glass((bx + 1) as usize, (by + 1) as usize, (bw - 2) as usize, (bh - 2) as usize, (20, 26, 40), 230, 11, true, true);
    d.draw_text((bx + 16) as usize, (by + 14) as usize, "Alt+Tab - release Alt to switch", DIM, 1);
    for (i, win) in wm.windows.iter().enumerate() {
        let ry = by + 44 + (i as i32) * 36;
        if i == sel {
            d.blend_rounded_rect((bx + 8) as usize, ry as usize, (bw - 16) as usize, 32, ACCENT, 190, 8);
        }
        draw_kind_icon(d, win.kind, bx + 16, ry + 8);
        let colr = if i == sel { (20, 16, 8) } else { PAPER };
        d.draw_text((bx + 40) as usize, (ry + 9) as usize, &win.title, colr, 2);
    }
}

pub fn on_alt_tab() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        let n = wm.windows.len();
        if n == 0 {
            return;
        }
        if wm.alt_tab_sel.is_none() {
            // First press of the chord: dismiss other popups and start
            // from the focused (most recent) window.
            set_start_open(wm, false);
            wm.calendar_open = false;
            wm.ctx_menu = None;
            wm.ctx_hover = None;
            let start = wm
                .focused
                .and_then(|id| wm.windows.iter().position(|w| w.id == id))
                .unwrap_or(n - 1);
            wm.alt_tab_sel = Some(start);
        }
        let cur = wm.alt_tab_sel.unwrap_or(n - 1);
        let next = (cur + n - 1) % n;
        wm.alt_tab_sel = Some(next);
        let win = &wm.windows[next];
        serial_println!("WM alt-tab select id={} '{}'", win.id, win.title);
        compose(d, wm);
    });
}

pub fn on_alt_release() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        let Some(sel) = wm.alt_tab_sel.take() else { return };
        if sel < wm.windows.len() {
            if wm.windows[sel].minimized {
                wm.windows[sel].minimized = false;
            }
            let id = wm.windows[sel].id;
            wm.focus_window(sel);
            serial_println!("WM alt-tab activate id={id}");
        }
        compose(d, wm);
    });
}

// ------------------------------------------------------------ Browser
// Plain-HTTP text browser (Stage 16): stripped text + clickable
// numbered links. No TLS - https:// URLs are refused with a clear
// message (never a dead button: Go/Enter report the failure).

const BROWSER_BODY_Y: i32 = 64; // body text starts this far below client top
const BROWSER_LINE_H: i32 = 19;

fn resolve_url(base: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.to_string();
    }
    let after = base.strip_prefix("http://").unwrap_or(base);
    let authority = after.split('/').next().unwrap_or("");
    if let Some(rest) = href.strip_prefix('/') {
        return alloc::format!("http://{authority}/{rest}");
    }
    match base.rfind('/') {
        Some(i) => alloc::format!("{}{href}", &base[..=i]),
        None => alloc::format!("http://{authority}/{href}"),
    }
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if let Some(stripped) = tail.strip_prefix("&amp;") {
            out.push('&');
            rest = stripped;
        } else if let Some(stripped) = tail.strip_prefix("&lt;") {
            out.push('<');
            rest = stripped;
        } else if let Some(stripped) = tail.strip_prefix("&gt;") {
            out.push('>');
            rest = stripped;
        } else if let Some(stripped) = tail.strip_prefix("&quot;") {
            out.push('"');
            rest = stripped;
        } else if let Some(stripped) = tail.strip_prefix("&#39;") {
            out.push('\'');
            rest = stripped;
        } else if let Some(stripped) = tail.strip_prefix("&nbsp;") {
            out.push(' ');
            rest = stripped;
        } else {
            out.push('&');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

fn html_to_lines(html: &str, base_url: &str) -> (Vec<String>, Vec<(String, String)>) {
    // Links first: <a href="...">text</a> (simple scan, case-sensitive
    // on lowercase tag names as served by typical test servers).
    let mut links: Vec<(String, String)> = Vec::new();
    let lower = html.to_ascii_lowercase();
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find("<a") {
        let lt = search + rel;
        let Some(gt_rel) = lower[lt..].find('>') else { break };
        let gt = lt + gt_rel;
        let tag = &lower[lt..gt];
        if let Some(hrel) = tag.find("href") {
            let after = &html[lt..gt][hrel + 4..];
            let after = after.trim_start_matches([' ', '=']);
            let (href, _consumed) = if let Some(stripped) = after.strip_prefix('"') {
                match stripped.find('"') {
                    Some(e) => (&stripped[..e], e + 1),
                    None => ("", 0),
                }
            } else if let Some(stripped) = after.strip_prefix('\'') {
                match stripped.find('\'') {
                    Some(e) => (&stripped[..e], e + 1),
                    None => ("", 0),
                }
            } else {
                (after.split_whitespace().next().unwrap_or(""), 0)
            };
            if !href.is_empty() {
                // Link text: up to the next '<'.
                let text_start = gt + 1;
                let text_end = html[text_start..].find('<').map(|p| text_start + p).unwrap_or(html.len());
                let raw_text = &html[text_start..text_end];
                let label = decode_entities(raw_text).split_whitespace().collect::<Vec<_>>().join(" ");
                let label = if label.is_empty() { href.to_string() } else { label };
                links.push((label, resolve_url(base_url, href)));
            }
        }
        search = gt + 1;
    }
    // Text: strip tags, block tags become line breaks, and the
    // contents of <style>/<script> are skipped entirely.
    let mut text = String::with_capacity(html.len());
    let bytes = html.as_bytes();
    let lower = html.to_ascii_lowercase();
    let mut i = 0usize;
    let mut skip_tag: Option<&str> = None;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let name_start = i + 1;
            let mut j = name_start;
            while j < bytes.len() && bytes[j] != b'>' {
                j += 1;
            }
            let tag_inner = &lower[name_start..j.min(lower.len())];
            let closing = tag_inner.starts_with('/');
            let tag_name = tag_inner.trim_start_matches('/').split_whitespace().next().unwrap_or("");
            if closing {
                if skip_tag == Some(tag_name) {
                    skip_tag = None;
                }
            } else if tag_name == "style" || tag_name == "script" {
                skip_tag = Some(if tag_name == "style" { "style" } else { "script" });
            }
            if skip_tag.is_none()
                && matches!(tag_name, "p" | "div" | "br" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "tr" | "blockquote" | "title")
            {
                text.push('\n');
            }
            i = if j < bytes.len() { j + 1 } else { bytes.len() };
        } else if skip_tag.is_some() {
            i += 1;
        } else {
            // Copy one UTF-8 char.
            let ch_len = utf8_len(bytes[i]);
            let end = (i + ch_len).min(bytes.len());
            text.push_str(&html[i..end]);
            i = end;
        }
    }
    let text = decode_entities(&text);
    // Split + collapse whitespace + word-wrap to ~84 columns.
    let mut lines: Vec<String> = Vec::new();
    for raw_line in text.lines() {
        let collapsed = raw_line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            continue;
        }
        let mut cur = String::new();
        for word in collapsed.split(' ') {
            if cur.is_empty() {
                cur = word.to_string();
            } else if cur.chars().count() + 1 + word.chars().count() <= 84 {
                cur.push(' ');
                cur.push_str(word);
            } else {
                lines.push(core::mem::take(&mut cur));
                cur = word.to_string();
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    if lines.is_empty() {
        lines.push(String::from("(empty page)"));
    }
    (lines, links)
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >> 5 == 0b110 {
        2
    } else if first >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

/// Queue a browser load for the main loop (never block in IRQ).
fn queue_browser_load(wm: &mut WindowManager, url: String) {
    wm.browser_status = alloc::format!("Loading {url} ...");
    wm.browser_pending = Some(url);
}

fn browser_load(wm: &mut WindowManager, raw: &str) {
    let mut url = raw.trim().to_string();
    if url.is_empty() {
        return;
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        url = alloc::format!("http://{url}");
    }
    if url.starts_with("https://") {
        wm.browser_status = String::from("HTTPS is not supported yet (plain HTTP only)");
        wm.browser_lines = alloc::vec![
            alloc::format!("Cannot open {url}:"),
            String::from("WinRus has no TLS support yet - try an http:// address instead."),
        ];
        wm.browser_links.clear();
        wm.browser_scroll = 0;
        serial_println!("BROWSER: https unsupported {url}");
        return;
    }
    wm.browser_status = alloc::format!("Loading {url} ...");
    let mut cur = url;
    for _ in 0..5 {
        match crate::net::http_get(&cur) {
            Ok(resp) => {
                if (300..400).contains(&(resp.status as i32)) {
                    if let Some(loc) = resp.location.clone() {
                        cur = resolve_url(&cur, &loc);
                        continue;
                    }
                }
                let (lines, links) = html_to_lines(&String::from_utf8_lossy(&resp.body), &cur);
                let nlines = lines.len();
                let nlinks = links.len();
                wm.browser_lines = lines;
                wm.browser_links = links;
                wm.browser_scroll = 0;
                wm.browser_url = cur.clone();
                wm.browser_status = alloc::format!("{} - {} bytes (plain HTTP)", resp.status, resp.body.len());
                serial_println!("BROWSER: loaded {cur} status={} lines={nlines} links={nlinks}", resp.status);
                return;
            }
            Err(e) => {
                wm.browser_lines = alloc::vec![
                    alloc::format!("Failed to load {cur}"),
                    alloc::format!("{e}"),
                ];
                wm.browser_links.clear();
                wm.browser_scroll = 0;
                wm.browser_status = String::from("Load failed");
                serial_println!("BROWSER: failed {cur} ({e})");
                return;
            }
        }
    }
    wm.browser_status = String::from("Too many redirects");
    wm.browser_lines = alloc::vec![String::from("Too many redirects (gave up after 5).")];
    wm.browser_links.clear();
    wm.browser_scroll = 0;
}

fn draw_browser_content(d: &mut Display, wm: &mut WindowManager, win: &Window) {
    let (cx, cy, cw, ch) = win.client_rect();
    d.fill_rect(cx as usize, cy as usize, cw as usize, ch as usize, (242, 245, 250));
    let ink_dim = (90, 100, 120);
    // Address bar + Go button.
    let bar_w = (cw - 104).max(40) as usize;
    let border = if wm.browser_addr_focus { BORDER_ACTIVE } else { (170, 178, 190) };
    d.fill_rounded_rect((cx + 7) as usize, (cy + 7) as usize, bar_w + 2, 30, 6, border);
    d.fill_rounded_rect((cx + 8) as usize, (cy + 8) as usize, bar_w, 28, 6, WHITE);
    let mut shown = wm.browser_url.clone();
    if shown.is_empty() {
        d.draw_text((cx + 16) as usize, (cy + 14) as usize, "http://example.com", ink_dim, 1);
    } else {
        if wm.browser_addr_focus {
            shown.push('_');
        }
        d.draw_text((cx + 16) as usize, (cy + 14) as usize, &shown, (20, 24, 32), 1);
    }
    let go_x = cx + cw - 88;
    d.fill_rounded_rect(go_x as usize, (cy + 8) as usize, 80, 28, 6, ACCENT);
    d.draw_text((go_x + 28) as usize, (cy + 13) as usize, "Go", PAPER, 2);
    d.draw_text((cx + 10) as usize, (cy + 42) as usize, &wm.browser_status, ink_dim, 1);
    // Body rows: text lines, then an optional Links section.
    let body_top = cy + BROWSER_BODY_Y;
    let max_rows = (((cy + ch) - body_top) / BROWSER_LINE_H).max(0) as usize;
    let total_rows = wm.browser_lines.len() + if wm.browser_links.is_empty() { 0 } else { 1 + wm.browser_links.len() };
    let scroll = wm.browser_scroll.min(total_rows.saturating_sub(1));
    for i in 0..max_rows {
        let row = scroll + i;
        if row >= total_rows {
            break;
        }
        let y = body_top + (i as i32) * BROWSER_LINE_H;
        if row < wm.browser_lines.len() {
            d.draw_text((cx + 10) as usize, y as usize, &wm.browser_lines[row], (20, 24, 32), 1);
        } else if row == wm.browser_lines.len() {
            d.draw_text((cx + 10) as usize, y as usize, "Links:", (30, 90, 200), 1);
        } else {
            let li = row - wm.browser_lines.len() - 1;
            if li < wm.browser_links.len() {
                let label = alloc::format!("[{}] {}", li + 1, wm.browser_links[li].0);
                d.draw_text((cx + 10) as usize, y as usize, &label, (30, 90, 200), 1);
            }
        }
    }
}

fn browser_client_click(d: &mut Display, wm: &mut WindowManager, x: i32, y: i32) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Browser).cloned() else { return };
    let (cx, cy, cw, _ch) = win.client_rect();
    let go_x = cx + cw - 88;
    if x >= go_x && x < go_x + 80 && y >= cy + 8 && y < cy + 36 {
        let url = wm.browser_url.clone();
        queue_browser_load(wm, url);
        compose(d, wm);
        return;
    }
    if y >= cy + 8 && y < cy + 36 && x < go_x {
        wm.browser_addr_focus = true;
        wm.browser_addr_sel = true;
        compose(d, wm);
        return;
    }
    wm.browser_addr_focus = false;
    wm.browser_addr_sel = false;
    let body_top = cy + BROWSER_BODY_Y;
    if y >= body_top && !wm.browser_links.is_empty() {
        let row = wm.browser_scroll + ((y - body_top) / BROWSER_LINE_H) as usize;
        if row > wm.browser_lines.len() {
            let li = row - wm.browser_lines.len() - 1;
            if li < wm.browser_links.len() {
                let url = wm.browser_links[li].1.clone();
                wm.browser_url = url.clone();
                queue_browser_load(wm, url);
            }
        }
    }
    compose(d, wm);
}

fn draw_kind_icon(d: &mut Display, kind: WinKind, x: i32, y: i32) {
    match kind {
        WinKind::Text => {
            d.outline_rect((x + 1) as usize, y as usize, 10, 12, PAPER, 1);
            d.fill_rect((x + 3) as usize, (y + 3) as usize, 6, 1, (120, 255, 190));
            d.fill_rect((x + 3) as usize, (y + 6) as usize, 6, 1, (120, 255, 190));
            d.fill_rect((x + 3) as usize, (y + 9) as usize, 4, 1, (120, 255, 190));
        }
        WinKind::About => {
            d.disc(x + 6, y + 6, 6, (120, 255, 190));
            d.draw_text((x + 5) as usize, (y + 2) as usize, "i", (10, 26, 20), 1);
        }
        WinKind::Clock => {
            d.disc(x + 6, y + 6, 6, PAPER);
            d.disc(x + 6, y + 6, 5, (16, 22, 34));
            const DIRS: [(i32, i32); 12] = [
                (0, -4), (2, -4), (4, -2), (4, 0), (4, 2), (2, 4),
                (0, 4), (-2, 4), (-4, 2), (-4, 0), (-4, -2), (-2, -4),
            ];
            let dt = rtc::read();
            let (hx, hy) = DIRS[(dt.hour % 12) as usize];
            let (mx, my) = DIRS[((dt.min / 5) % 12) as usize];
            d.line(x + 6, y + 6, x + 6 + hx, y + 6 + hy, PAPER);
            d.line(x + 6, y + 6, x + 6 + mx * 5 / 4, y + 6 + my * 5 / 4, (255, 176, 66));
        }
        WinKind::Explorer => {
            d.fill_rect(x as usize, (y + 2) as usize, 6, 3, (255, 176, 66));
            d.fill_rect(x as usize, (y + 4) as usize, 12, 8, (255, 190, 90));
            d.fill_rect(x as usize, (y + 9) as usize, 12, 3, (230, 130, 40));
        }
        WinKind::Notepad => {
            d.outline_rect((x + 1) as usize, y as usize, 10, 12, PAPER, 1);
            d.line(x + 2, y + 10, x + 9, y + 3, (120, 255, 190));
        }
        WinKind::Terminal => {
            d.fill_rect(x as usize, y as usize, 12, 12, (24, 28, 38));
            d.outline_rect(x as usize, y as usize, 12, 12, (120, 255, 190), 1);
            d.draw_text((x + 2) as usize, (y + 2) as usize, ">_", (120, 255, 190), 1);
        }
        WinKind::Browser => {
            // Globe: disc with equator + meridian lines.
            d.disc(x + 6, y + 6, 6, PAPER);
            d.disc(x + 6, y + 6, 5, (16, 22, 34));
            d.line(x, y + 6, x + 12, y + 6, PAPER);
            d.line(x + 6, y + 1, x + 6, y + 11, PAPER);
            d.line(x + 3, y + 3, x + 9, y + 9, PAPER);
            d.line(x + 9, y + 3, x + 3, y + 9, PAPER);
        }
        WinKind::ControlPanel => {
            // Sliders: three tracks with knobs.
            for i in 0..3 {
                let ry = y + 2 + i * 4;
                d.fill_rect(x as usize, ry as usize, 12, 1, PAPER);
                d.disc(x + 3 + i * 3, ry, 2, (255, 176, 66));
            }
        }
        WinKind::TaskManager => {
            // Activity pulse line.
            d.line(x, y + 6, x + 3, y + 6, (120, 255, 190));
            d.line(x + 3, y + 6, x + 5, y + 1, (120, 255, 190));
            d.line(x + 5, y + 1, x + 7, y + 11, (120, 255, 190));
            d.line(x + 7, y + 11, x + 9, y + 6, (120, 255, 190));
            d.line(x + 9, y + 6, x + 12, y + 6, (120, 255, 190));
        }
        WinKind::Calculator => {
            d.outline_rect(x as usize, y as usize, 12, 12, PAPER, 1);
            d.fill_rect((x + 2) as usize, (y + 2) as usize, 8, 3, (255, 176, 66));
            for r in 0..2 {
                for c in 0..3 {
                    d.fill_rect((x + 2 + c * 3) as usize, (y + 7 + r * 3) as usize, 2, 2, PAPER);
                }
            }
        }
        WinKind::Paint => {
            d.disc(x + 3, y + 8, 3, (255, 59, 48));
            d.disc(x + 8, y + 3, 3, (45, 127, 249));
            d.disc(x + 9, y + 9, 3, (255, 176, 66));
            d.line(x + 8, y + 7, x + 12, y + 1, PAPER);
        }
        WinKind::ImageViewer => {
            d.outline_rect(x as usize, y as usize, 12, 12, PAPER, 1);
            d.disc(x + 3, y + 4, 2, (255, 176, 66));
            d.line(x + 1, y + 11, x + 5, y + 7, (120, 255, 190));
            d.line(x + 5, y + 7, x + 8, y + 10, (120, 255, 190));
            d.line(x + 8, y + 10, x + 11, y + 8, (120, 255, 190));
        }
        WinKind::UserApp => {
            d.outline_rect((x + 1) as usize, y as usize, 10, 12, (120, 255, 190), 1);
            d.draw_text((x + 3) as usize, (y + 3) as usize, ">", (120, 255, 190), 1);
        }
        WinKind::Minesweeper => {
            d.disc(x + 6, y + 6, 5, (40, 44, 58));
            for a in 0..8 {
                let (dx, dy) = MINE_DIRS[a];
                d.line(x + 6 + dx * 5, y + 6 + dy * 5, x + 6 + dx * 7, y + 6 + dy * 7, PAPER);
            }
            d.disc(x + 4, y + 4, 1, WHITE);
        }
    }
}

const MINE_DIRS: [(i32, i32); 8] = [(1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1), (0, -1), (1, -1)];

fn draw_start_button(d: &mut Display, wm: &WindowManager) {
    let (_, sh) = d.dimensions();
    let y0 = (sh as i32 - TASKBAR_H) as usize;
    let (bx, by, bw, bh) = (
        START_BTN.0 as usize,
        y0 + START_BTN.1 as usize,
        START_BTN.2 as usize,
        START_BTN.3 as usize,
    );
    d.blend_rect_glass(bx, by, bw, bh, TASKBAR_COLOR, 232);
    let hovered = wm.hover_task == Some(TaskHover::Start);
    let base = if wm.start_open { ACCENT } else { (70, 90, 140) };
    d.fill_rounded_rect(bx, by, bw, bh, 8, base);
    d.blend_rounded_rect(bx, by, bw, 12, WHITE, if wm.start_open { 70 } else { 34 }, 8);
    if hovered && !wm.start_open {
        d.blend_rounded_rect(bx, by, bw, bh, WHITE, 40, 8);
    }
    draw_logo(d, (bx + 9) as i32, (by + 4) as i32, 20);
    d.draw_text_bold(bx + 36, by + 7, "Start", PAPER, 2);
}

fn draw_taskbar_button(d: &mut Display, wm: &WindowManager, i: usize) {
    let Some(win) = wm.windows.get(i).cloned() else { return };
    let (_, sh) = d.dimensions();
    let y0 = (sh as i32 - TASKBAR_H) as usize;
    let bx = (TASKBTN_X0 + (i as i32) * TASKBTN_STRIDE) as usize;
    let by = y0 + 6;
    d.blend_rect_glass(bx, by, TASKBTN_W as usize, 28, TASKBAR_COLOR, 232);
    let mut alpha = if win.minimized {
        40
    } else if wm.focused == Some(win.id) {
        95
    } else {
        55
    };
    if wm.hover_task == Some(TaskHover::Win(i)) {
        alpha = (alpha + 35).min(180);
    }
    d.blend_rounded_rect(bx, by, TASKBTN_W as usize, 28, WHITE, alpha, 7);
    d.blend_rounded_rect(bx, by, TASKBTN_W as usize, 10, WHITE, 30, 7);
    if wm.focused == Some(win.id) && !win.minimized {
        d.fill_rect(bx, by + 28, TASKBTN_W as usize, 3, ACCENT);
    }
    draw_kind_icon(d, win.kind, (bx + 8) as i32, (by + 8) as i32);
    let mut tbuf = [0u8; 16];
    let title = win.title.as_bytes();
    let take = title.len().min(16);
    tbuf[..take].copy_from_slice(&title[..take]);
    let tstr = core::str::from_utf8(&tbuf[..take]).unwrap_or("");
    if wm.focused == Some(win.id) && !win.minimized {
        d.draw_text_bold(bx + 26, by + 10, tstr, PAPER, 1);
    } else {
        d.draw_text(bx + 26, by + 10, tstr, PAPER, 1);
    }
}

fn draw_taskbar(d: &mut Display, wm: &WindowManager) {
    let (sw, sh) = d.dimensions();
    let y0 = (sh as i32 - TASKBAR_H) as usize;
    d.blend_rect_glass(0, y0, sw, TASKBAR_H as usize, TASKBAR_COLOR, 232);
    d.blend_rect(0, y0, sw, 2, WHITE, 60);
    draw_start_button(d, wm);
    for i in 0..wm.windows.len() {
        draw_taskbar_button(d, wm, i);
    }
    draw_taskbar_clock(d, wm);
    let _ = sh;
}

fn draw_start_menu(d: &mut Display, wm: &WindowManager) {
    let (sw, sh) = d.dimensions();
    let shi = sh as i32;
    let mx = MENU_X as usize;
    let my = menu_y(shi) as usize;
    d.blend_rounded_rect(mx + 10, my + 12, MENU_W as usize, MENU_H as usize, BLACK, 90, 12);
    d.fill_rounded_rect(mx, my, MENU_W as usize, MENU_H as usize, 12, (90, 140, 220));
    d.blend_rounded_rect_glass(mx + 1, my + 1, (MENU_W - 2) as usize, (MENU_H - 2) as usize, (20, 26, 40), 235, 11, true, true);
    // Header: user avatar + name.
    d.disc((mx + 26) as i32, (my + 26) as i32, 16, (70, 90, 140));
    d.disc((mx + 26) as i32, (my + 26) as i32, 13, (96, 120, 180));
    d.draw_text_bold(mx + 22, my + 18, "G", PAPER, 2);
    d.draw_text_bold(mx + 52, my + 10, "Guest", PAPER, 2);
    d.draw_text(mx + 52, my + 34, "WinRus user", DIM, 1);
    draw_logo(d, (mx + MENU_W as usize - 46) as i32, (my + 12) as i32, 28);
    // Search box (keyboard focus while the menu is open).
    let (sx, sy, swd, shh) = (mx + 12, my + MENU_SEARCH_Y as usize, (MENU_W - 24) as usize, 30usize);
    d.fill_rounded_rect(sx, sy, swd, shh, 8, (90, 140, 220));
    d.fill_rounded_rect(sx + 1, sy + 1, swd - 2, shh - 2, 7, (10, 14, 24));
    d.outline_rect(sx + 11, sy + 11, 8, 8, DIM, 1);
    d.line((sx + 18) as i32, (sy + 18) as i32, (sx + 23) as i32, (sy + 23) as i32, DIM);
    if wm.start_query.is_empty() {
        d.draw_text(sx + 30, sy + 8, "Search apps...", DIM, 1);
    } else {
        let mut shown = wm.start_query.clone();
        shown.push('_');
        d.draw_text(sx + 30, sy + 8, &shown, PAPER, 2);
    }
    // Column labels + divider.
    let label_y = my + 98;
    d.draw_text(mx + MENU_LEFT_X as usize + 2, label_y, "Pinned", DIM, 1);
    d.draw_text(mx + MENU_SIDE_X as usize + 2, label_y, "Places / System", DIM, 1);
    let div_x = mx + 276;
    let div_top = my + MENU_COLS_Y as usize - 18;
    d.fill_rect(div_x, div_top, 1, (MENU_H - 116) as usize, (90, 100, 120));
    // Left column: pinned entries filtered by the search query.
    let visible = pinned_visible(wm);
    if visible.is_empty() {
        let (ix, iy, _, _) = left_entry_rect(0, shi);
        d.draw_text((ix + 6) as usize, (iy + 10) as usize, "No matches", DIM, 1);
    }
    for (vis, &idx) in visible.iter().enumerate() {
        let (label, action) = PINNED_ITEMS[idx];
        let (ix, iy, iw, ih) = left_entry_rect(vis, shi);
        if wm.hover_menu == Some(MenuTarget::Pinned(idx)) {
            d.blend_rounded_rect(ix as usize, iy as usize, iw as usize, ih as usize, WHITE, 55, 8);
        }
        if let Some(kind) = action_kind(action) {
            d.blend_rounded_rect((ix + 5) as usize, (iy + 5) as usize, 27, 24, WHITE, 26, 6);
            draw_kind_icon(d, kind, ix + 12, iy + 11);
        }
        d.draw_text((ix + 40) as usize, (iy + 9) as usize, label, PAPER, 2);
    }
    // Right column: places + system (always visible).
    for (i, (label, action)) in SIDE_ITEMS.iter().enumerate() {
        let (ix, iy, iw, ih) = right_entry_rect(i, shi);
        if *action == MenuAction::Separator {
            d.fill_rect((ix + 6) as usize, (iy + 15) as usize, (iw - 12) as usize, 1, (90, 100, 120));
            continue;
        }
        if wm.hover_menu == Some(MenuTarget::Side(i)) {
            d.blend_rounded_rect(ix as usize, iy as usize, iw as usize, ih as usize, WHITE, 55, 8);
        }
        if let Some(kind) = action_kind(*action) {
            d.blend_rounded_rect((ix + 5) as usize, (iy + 5) as usize, 27, 24, WHITE, 26, 6);
            draw_kind_icon(d, kind, ix + 12, iy + 11);
        }
        d.draw_text((ix + 40) as usize, (iy + 9) as usize, label, PAPER, 2);
    }
    let _ = sw;
}

fn draw_one_title_button(d: &mut Display, win: &Window, btn: TitleBtn, hovered: bool) {
    let bx = match btn {
        TitleBtn::Min => win.x + win.w - 112,
        TitleBtn::Max => win.x + win.w - 76,
        TitleBtn::Close => win.x + win.w - 40,
    };
    let (bxu, byu) = (bx as usize, (win.y + 5) as usize);
    let (bg, alpha) = match btn {
        TitleBtn::Close => ((200, 84, 72), if hovered { 245 } else { 215 }),
        _ => ((255, 255, 255), if hovered { 130 } else { 40 }),
    };
    d.blend_rounded_rect(bxu, byu, 34, 20, bg, alpha, 6);
    match btn {
        TitleBtn::Min => {
            d.fill_rect(bxu + 8, byu + 10, 18, 3, WHITE);
        }
        TitleBtn::Max => {
            if win.maximized {
                d.outline_rect(bxu + 6, byu + 8, 16, 11, WHITE, 2);
                d.outline_rect(bxu + 12, byu + 3, 16, 11, WHITE, 2);
            } else {
                d.outline_rect(bxu + 8, byu + 5, 18, 12, WHITE, 2);
            }
        }
        TitleBtn::Close => {
            for dy in 0..2 {
                d.line((bxu + 10) as i32, (byu + 5 + dy) as i32, (bxu + 24) as i32, (byu + 15 + dy) as i32, WHITE);
                d.line((bxu + 24) as i32, (byu + 5 + dy) as i32, (bxu + 10) as i32, (byu + 15 + dy) as i32, WHITE);
            }
        }
    }
}

fn draw_title_buttons(d: &mut Display, win: &Window, hover: Option<TitleBtn>) {
    for btn in [TitleBtn::Min, TitleBtn::Max, TitleBtn::Close] {
        draw_one_title_button(d, win, btn, hover == Some(btn));
    }
}

fn redraw_title_buttons_region(d: &mut Display, win: &Window, hover: Option<TitleBtn>, focused: bool) {
    let bx = (win.x + win.w - 118).max(0) as usize;
    let by = (win.y + 2).max(0) as usize;
    d.blend_rect_glass(
        bx,
        by,
        116,
        (TITLE_H - 4) as usize,
        if focused { GLASS_ACTIVE } else { GLASS_INACTIVE },
        if focused { 200 } else { 165 },
    );
    draw_title_buttons(d, win, hover);
}

fn title_button_at(wm: &WindowManager, x: i32, y: i32) -> Option<(u32, TitleBtn)> {
    for win in wm.windows.iter().rev() {
        if win.minimized || !win.contains(x, y) {
            continue;
        }
        // Only the topmost window under the cursor can be hovered.
        if y < win.y || y >= win.y + TITLE_H {
            return None;
        }
        let by = win.y + 5;
        if y < by || y >= by + 20 {
            return None;
        }
        for btn in [TitleBtn::Min, TitleBtn::Max, TitleBtn::Close] {
            let bx = match btn {
                TitleBtn::Min => win.x + win.w - 112,
                TitleBtn::Max => win.x + win.w - 76,
                TitleBtn::Close => win.x + win.w - 40,
            };
            if x >= bx && x < bx + 34 {
                return Some((win.id, btn));
            }
        }
        return None;
    }
    None
}

fn taskbar_hover_at(wm: &WindowManager, x: i32, y: i32, screen_w: i32, screen_h: i32) -> Option<TaskHover> {
    let ty = taskbar_y(screen_h);
    if y < ty {
        return None;
    }
    if in_rect(x, y, show_desktop_rect(screen_w, screen_h)) {
        return Some(TaskHover::ShowDesktop);
    }
    if in_rect(x, y, tray_clock_rect(screen_w, screen_h)) {
        return Some(TaskHover::Tray);
    }
    if in_rect(x, y, (START_BTN.0, ty + START_BTN.1, START_BTN.2, START_BTN.3)) {
        return Some(TaskHover::Start);
    }
    for i in 0..wm.windows.len() {
        let bx = TASKBTN_X0 + (i as i32) * TASKBTN_STRIDE;
        if in_rect(x, y, (bx, ty + 6, TASKBTN_W, 28)) {
            return Some(TaskHover::Win(i));
        }
    }
    None
}

fn draw_window(d: &mut Display, wm: &mut WindowManager, win: &Window) {
    let focused = wm.focused == Some(win.id);
    let (x, y, w, h) = (win.x, win.y, win.w, win.h);
    // Soft rounded shadow + rounded frame.
    d.blend_rounded_rect(
        (x + 10).max(0) as usize,
        (y + 12).max(0) as usize,
        w as usize,
        h as usize,
        BLACK,
        80,
        10,
    );
    d.fill_rounded_rect(
        x.max(0) as usize,
        y.max(0) as usize,
        w as usize,
        h as usize,
        10,
        if focused { BORDER_ACTIVE } else { BORDER_INACTIVE },
    );
    // Glass title bar (top corners rounded with the frame, blurred wallpaper behind).
    let (tx, ty, tw) = (x + 2, y + 2, w - 4);
    d.blend_rounded_rect_glass(
        tx.max(0) as usize,
        ty.max(0) as usize,
        tw as usize,
        (TITLE_H - 4) as usize,
        if focused { GLASS_ACTIVE } else { GLASS_INACTIVE },
        if focused { 200 } else { 165 },
        8,
        true,
        false,
    );
    d.blend_rect((tx + 8).max(0) as usize, ty.max(0) as usize, (tw - 16).max(0) as usize, 2, WHITE, 70);
    d.draw_text_bold((win.x + 12) as usize, (win.y + 7) as usize, &win.title, if focused { WHITE } else { (175, 180, 195) }, 2);
    let hover = wm.hover_title.filter(|(id, _)| *id == win.id).map(|(_, b)| b);
    draw_title_buttons(d, win, hover);
    // Client area (rounded corners showing the frame colour beneath).
    let (cx, cy, cw, ch) = win.client_rect();
    d.fill_rounded_rect(
        cx.max(0) as usize,
        cy.max(0) as usize,
        cw.max(0) as usize,
        ch.max(0) as usize,
        8,
        CLIENT_BG,
    );
    match win.kind {
        WinKind::Text => draw_text_client(d, wm, win),
        WinKind::About => draw_about_content(d, wm, win),
        WinKind::Clock => draw_clock_content(d, win),
        WinKind::Explorer => draw_explorer_content(d, wm, win),
        WinKind::Notepad => draw_notepad_content(d, wm, win),
        WinKind::Terminal => draw_term_grid(d, wm, win),
        WinKind::ControlPanel => draw_control_panel(d, wm, win),
        WinKind::TaskManager => draw_task_manager(d, wm, win),
        WinKind::Calculator => draw_calculator(d, wm, win),
        WinKind::Paint => draw_paint(d, wm, win),
        WinKind::ImageViewer => draw_image_viewer(d, wm, win),
        WinKind::Minesweeper => draw_minesweeper(d, wm, win),
        WinKind::UserApp => draw_user_app(d, wm, win),
        WinKind::Browser => draw_browser_content(d, wm, win),
    }
}

fn compose(d: &mut Display, wm: &mut WindowManager) {
    wm.hover_title = None;
    wm.hover_task = None;
    d.restore_wallpaper();
    draw_desktop_icons(d, wm);
    let order: Vec<Window> = wm.windows.iter().filter(|w| !w.minimized).cloned().collect();
    for win in order.iter() {
        draw_window(d, wm, win);
    }
    draw_taskbar(d, wm);
    if wm.calendar_open {
        draw_calendar(d, wm);
    }
    if wm.start_open {
        draw_start_menu(d, wm);
    }
    if wm.ctx_menu.is_some() {
        draw_ctx_menu(d, wm);
    }
    if wm.alt_tab_sel.is_some() {
        draw_alt_tab_switcher(d, wm);
    }
    if wm.login_active {
        draw_login(d, wm);
    }
    d.mouse_draw();
    d.present();
}

pub fn compose_all() {
    let _ = crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        wm.sync_text_grid(d);
        if let Some(tw) = wm.windows.iter().find(|w| w.kind == WinKind::Terminal).cloned() {
            sync_term_grid(wm, &tw);
            ensure_term_started(wm);
        }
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
        // Closing a user-app window terminates its process (Stage 14).
        if wm.windows[pos].kind == WinKind::UserApp {
            crate::process::terminate_by_window(id);
            wm.exited_outputs.retain(|(wid, _)| *wid != id);
            wm.surfaces.retain(|s| s.window_id != id);
        }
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
        MenuAction::OpenTerminal => {
            let id = open_or_focus(wm, WinKind::Terminal);
            let _ = id;
            ensure_term_started(wm);
        }
        MenuAction::OpenExplorer => {
            open_or_focus(wm, WinKind::Explorer);
        }
        MenuAction::OpenAbout => {
            open_or_focus(wm, WinKind::About);
        }
        MenuAction::OpenClock => {
            open_or_focus(wm, WinKind::Clock);
        }
        MenuAction::OpenControlPanel => {
            open_or_focus(wm, WinKind::ControlPanel);
        }
        MenuAction::OpenTaskManager => {
            open_or_focus(wm, WinKind::TaskManager);
        }
        MenuAction::OpenCalculator => {
            open_or_focus(wm, WinKind::Calculator);
        }
        MenuAction::OpenPaint => {
            ensure_paint_canvas(wm);
            open_or_focus(wm, WinKind::Paint);
        }
        MenuAction::OpenBrowser => {
            open_or_focus(wm, WinKind::Browser);
        }
        MenuAction::OpenMinesweeper => {
            ensure_minesweeper(wm);
            open_or_focus(wm, WinKind::Minesweeper);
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

fn menu_target_at(wm: &WindowManager, px: i32, py: i32, screen_h: i32) -> Option<MenuTarget> {
    for (vis, &idx) in pinned_visible(wm).iter().enumerate() {
        if in_rect(px, py, left_entry_rect(vis, screen_h)) {
            return Some(MenuTarget::Pinned(idx));
        }
    }
    for i in 0..SIDE_ITEMS.len() {
        if SIDE_ITEMS[i].1 != MenuAction::Separator && in_rect(px, py, right_entry_rect(i, screen_h)) {
            return Some(MenuTarget::Side(i));
        }
    }
    None
}

fn menu_action_of(target: MenuTarget) -> MenuAction {
    match target {
        MenuTarget::Pinned(i) => PINNED_ITEMS[i].1,
        MenuTarget::Side(i) => SIDE_ITEMS[i].1,
    }
}

/// Minimize-all toggle behind the far-right taskbar strip. Clicking
/// again restores exactly the windows it minimized.
fn toggle_show_desktop(wm: &mut WindowManager) {
    if wm.show_desktop_saved.is_empty() {
        let mut saved = Vec::new();
        for win in wm.windows.iter_mut() {
            if !win.minimized {
                win.minimized = true;
                saved.push(win.id);
            }
        }
        wm.focused = None;
        serial_println!("WM show-desktop on ({} windows minimized)", saved.len());
        wm.show_desktop_saved = saved;
    } else {
        let saved = core::mem::take(&mut wm.show_desktop_saved);
        let mut last_restored: Option<u32> = None;
        for win in wm.windows.iter_mut() {
            if saved.contains(&win.id) {
                win.minimized = false;
                last_restored = Some(win.id);
            }
        }
        if let Some(id) = last_restored {
            wm.focused = Some(id);
        }
        serial_println!("WM show-desktop off ({} windows restored)", saved.len());
    }
}

/// Desktop icon click decided on release: first click selects,
/// second click within a short packet window opens the app.
fn icon_click(d: &mut Display, wm: &mut WindowManager, idx: usize) {
    if idx >= DESKTOP_ICONS.len() {
        return;
    }
    let (kind, label) = DESKTOP_ICONS[idx];
    let now = wm.packet_count;
    let is_double = wm
        .icon_last_click
        .map(|(i, t)| i == idx && now.wrapping_sub(t) <= 800)
        .unwrap_or(false);
    wm.icon_last_click = Some((idx, now));
    wm.icon_selected = Some(idx);
    if is_double {
        wm.icon_last_click = None;
        serial_println!("WM icon-dblclick {label}");
        open_or_focus(wm, kind);
    } else {
        serial_println!("WM icon-select {label}");
    }
    compose(d, wm);
}

fn handle_press(d: &mut Display, wm: &mut WindowManager, x: i32, y: i32) {
    let (sw, sh) = (d.dimensions().0 as i32, d.dimensions().1 as i32);
    // Login screen blocks everything else until signed in.
    if wm.login_active {
        login_press(d, wm, x, y);
        return;
    }
    // Context menu is topmost: item click runs it, any other left
    // click just dismisses the menu (consumed).
    if wm.ctx_menu.is_some() {
        if let Some(i) = ctx_item_at(wm, x, y) {
            let action = CTX_ITEMS[i];
            wm.ctx_menu = None;
            wm.ctx_hover = None;
            serial_println!("WM ctx-menu closed");
            do_ctx_action(d, wm, action);
        } else {
            wm.ctx_menu = None;
            wm.ctx_hover = None;
            serial_println!("WM ctx-menu closed");
        }
        compose(d, wm);
        return;
    }
    if wm.start_open {
        if let Some(target) = menu_target_at(wm, x, y, sh) {
            let action = menu_action_of(target);
            set_start_open(wm, false);
            serial_println!("WM start-menu closed");
            do_menu_action(d, wm, action);
            compose(d, wm);
            return;
        }
        if !start_btn_hit(x, y, sh) {
            let in_menu = in_rect(x, y, (MENU_X, menu_y(sh), MENU_W, MENU_H));
            if !in_menu {
                set_start_open(wm, false);
                serial_println!("WM start-menu closed");
                compose(d, wm);
            }
            return;
        }
    }
    if start_btn_hit(x, y, sh) {
        let opening = !wm.start_open;
        set_start_open(wm, opening);
        serial_println!(
            "WM start-menu {}",
            if wm.start_open { "open" } else { "closed" }
        );
        compose(d, wm);
        return;
    }
    // Show-desktop strip (far right edge of the taskbar).
    if in_rect(x, y, show_desktop_rect(sw, sh)) {
        toggle_show_desktop(wm);
        compose(d, wm);
        return;
    }
    // Tray clock toggles the calendar popup.
    if in_rect(x, y, tray_clock_rect(sw, sh)) {
        wm.calendar_open = !wm.calendar_open;
        serial_println!(
            "WM calendar {}",
            if wm.calendar_open { "open" } else { "closed" }
        );
        compose(d, wm);
        return;
    }
    if wm.calendar_open {
        if in_rect(x, y, calendar_rect(sw, sh)) {
            return; // clicks inside the calendar are consumed
        }
        wm.calendar_open = false;
        serial_println!("WM calendar closed");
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
    // Desktop icons: press starts a potential drag; the click
    // (select / double-click open) is decided on release.
    for idx in 0..DESKTOP_ICONS.len() {
        let r = icon_rect(wm, idx);
        if in_rect(x, y, r) {
            wm.drag = Drag::Icon {
                idx,
                off_x: x - r.0,
                off_y: y - r.1,
                start_cx: x,
                start_cy: y,
                moved: false,
            };
            return;
        }
    }
    // Windows, topmost first.
    for idx in (0..wm.windows.len()).rev() {
        let win = wm.windows[idx].clone();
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
                if let Some(p) = wm.find_pos(id) {
                    wm.windows[p].minimized = true;
                }
                serial_println!("WM minimize id={id}");
                wm.focused = wm.windows.iter().rev().find(|w| !w.minimized).map(|w| w.id);
                compose(d, wm);
                return;
            }
            wm.drag = Drag::Move {
                id,
                off_x: x - x0,
                off_y: y - y0,
                pre_snap: win.saved,
            };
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
        if win.kind == WinKind::Explorer {
            explorer_client_click(d, wm, id, x, y);
            return;
        }
        if win.kind == WinKind::Notepad {
            notepad_client_click(d, wm, x, y);
            return;
        }
        if win.kind == WinKind::ControlPanel {
            cp_client_click(d, wm, x, y);
            return;
        }
        if win.kind == WinKind::TaskManager {
            tm_client_click(d, wm, x, y);
            return;
        }
        if win.kind == WinKind::Calculator {
            calc_client_click(d, wm, x, y);
            return;
        }
        if win.kind == WinKind::Browser {
            browser_client_click(d, wm, x, y);
            return;
        }
        if win.kind == WinKind::Paint {
            paint_client_click(d, wm, x, y);
            return;
        }
        if win.kind == WinKind::Minesweeper {
            mine_client_click(d, wm, x, y);
            return;
        }
        // Client area: focus only (already raised above).
        compose(d, wm);
        return;
    }
    // Click on empty desktop: clear the icon selection.
    if wm.icon_selected.is_some() {
        wm.icon_selected = None;
        serial_println!("WM icon-deselect");
        compose(d, wm);
    }
}

// -------------------------------------------------------------------- events

pub fn on_mouse_packet(dx: i32, dy: i32, buttons: u8) -> (usize, usize) {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        let (cx, cy) = d.mouse_move_rel(dx, dy);
        wm.packet_count = wm.packet_count.wrapping_add(1);
        let (cx_i, cy_i) = (cx as i32, cy as i32);
        let pressed = buttons & !wm.prev_buttons;
        let released = wm.prev_buttons & !buttons;
        wm.prev_buttons = buttons;

        // Continue an active drag/resize (also on the release packet,
        // so the final position is applied before logging the end).
        let drag = wm.drag;
        match drag {
            Drag::Move { id, off_x, off_y, pre_snap } => {
                let (sw, sh) = (d.dimensions().0 as i32, d.dimensions().1 as i32);
                let avail_h = sh - TASKBAR_H;
                let mut changed = false;
                let mut new_pre_snap = pre_snap;
                // Edge snapping (Stage 9): top edge maximizes, left/
                // right edges halve the window. Dragging away from
                // the edge restores the pre-snap rect at the cursor.
                let edge = if cy_i <= 1 {
                    Some(SnapKind::Max)
                } else if cx_i <= 1 {
                    Some(SnapKind::Left)
                } else if cx_i >= sw - 2 {
                    Some(SnapKind::Right)
                } else {
                    None
                };
                if let Some(pos) = wm.find_pos(id) {
                    let free_x = (cx_i - off_x).clamp(0, (sw - 60).max(0));
                    let free_y = (cy_i - off_y).clamp(0, (avail_h - TITLE_H).max(0));
                    if let Some(kind) = edge {
                        if new_pre_snap.is_none() {
                            let w = &wm.windows[pos];
                            new_pre_snap = Some((w.x, w.y, w.w, w.h));
                        }
                        let target = match kind {
                            SnapKind::Left => (0, 0, sw / 2, avail_h),
                            SnapKind::Right => (sw / 2, 0, sw - sw / 2, avail_h),
                            SnapKind::Max => (0, 0, sw, avail_h),
                        };
                        let win = &mut wm.windows[pos];
                        if (win.x, win.y, win.w, win.h) != target {
                            win.x = target.0;
                            win.y = target.1;
                            win.w = target.2;
                            win.h = target.3;
                            win.saved = new_pre_snap;
                            win.maximized = true;
                            changed = true;
                            serial_println!("WM snap {kind:?} id={id}");
                        }
                    } else if let Some(pre) = new_pre_snap {
                        let win = &mut wm.windows[pos];
                        win.x = free_x.clamp(0, (sw - pre.2).max(0));
                        win.y = free_y.clamp(0, (avail_h - pre.3).max(0));
                        win.w = pre.2;
                        win.h = pre.3;
                        win.maximized = false;
                        win.saved = None;
                        new_pre_snap = None;
                        changed = true;
                        serial_println!("WM unsnap id={id}");
                    } else {
                        let win = &mut wm.windows[pos];
                        // Coalesce free-drag recomposes (>=3px or release).
                        if released & 1 != 0
                            || (free_x - win.x).abs() >= 3
                            || (free_y - win.y).abs() >= 3
                        {
                            win.x = free_x;
                            win.y = free_y;
                            changed = true;
                        }
                    }
                }
                if released & 1 != 0 {
                    wm.drag = Drag::None;
                    serial_println!("WM drag-end id={id}");
                    log_rect(wm, id);
                } else {
                    wm.drag = Drag::Move { id, off_x, off_y, pre_snap: new_pre_snap };
                }
                if changed || released & 1 != 0 {
                    compose(d, wm);
                } else {
                    d.present();
                }
                return (cx, cy);
            }
            Drag::Icon { idx, off_x, off_y, start_cx, start_cy, moved } => {
                let (sw, sh) = (d.dimensions().0 as i32, d.dimensions().1 as i32);
                let now_moved = moved
                    || (cx_i - start_cx).abs() > 6
                    || (cy_i - start_cy).abs() > 6;
                let mut changed = false;
                if now_moved && idx < wm.icon_pos.len() {
                    let nx = (cx_i - off_x).clamp(0, (sw - ICON_W).max(0));
                    let ny = (cy_i - off_y).clamp(0, (sh - TASKBAR_H - ICON_H).max(0));
                    let (ox, oy) = wm.icon_pos[idx];
                    if released & 1 != 0
                        || (nx - ox).abs() >= 3
                        || (ny - oy).abs() >= 3
                    {
                        wm.icon_pos[idx] = (nx, ny);
                        changed = true;
                    }
                }
                if released & 1 != 0 {
                    wm.drag = Drag::None;
                    if now_moved {
                        if idx < wm.icon_pos.len() {
                            let (ix, iy) = wm.icon_pos[idx];
                            serial_println!("WM icon-drag-end idx={idx} @{ix},{iy}");
                        }
                        if changed {
                            compose(d, wm);
                        } else {
                            d.present();
                        }
                    } else {
                        icon_click(d, wm, idx);
                    }
                } else {
                    wm.drag = Drag::Icon {
                        idx,
                        off_x,
                        off_y,
                        start_cx,
                        start_cy,
                        moved: now_moved,
                    };
                    if changed {
                        compose(d, wm);
                    } else {
                        d.present();
                    }
                }
                return (cx, cy);
            }
            Drag::Resize { id, east, south, start_rect, start_cx, start_cy } => {
                let mut changed = false;
                if let Some(pos) = wm.find_pos(id) {
                    let win = &mut wm.windows[pos];
                    let new_w = if east {
                        (start_rect.2 + (cx_i - start_cx)).clamp(MIN_W, d.dimensions().0 as i32 - win.x)
                    } else {
                        win.w
                    };
                    let new_h = if south {
                        (start_rect.3 + (cy_i - start_cy)).clamp(MIN_H, d.dimensions().1 as i32 - TASKBAR_H - win.y)
                    } else {
                        win.h
                    };
                    // Same coalescing as move-drag (see above): >=4px
                    // change or release recomposes, otherwise cursor only.
                    if released & 1 != 0 || (new_w - win.w).abs() >= 4 || (new_h - win.h).abs() >= 4 {
                        win.w = new_w;
                        win.h = new_h;
                        changed = true;
                    }
                }
                if released & 1 != 0 {
                    wm.drag = Drag::None;
                    serial_println!("WM resize-end id={id}");
                    log_rect(wm, id);
                }
                if changed || released & 1 != 0 {
                    compose(d, wm);
                } else {
                    d.present();
                }
                return (cx, cy);
            }
            Drag::None => {}
        }

        // Paint freehand stroke while the left button is held.
        if wm.paint_drawing {
            if released & 1 != 0 {
                wm.paint_drawing = false;
                wm.paint_last = None;
            } else if buttons & 1 != 0 {
                if let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Paint).cloned() {
                    let (ox, oy, ow, oh) = paint_canvas_rect(&win);
                    let (rx, ry) = (cx_i - ox, cy_i - oy);
                    if rx >= 0 && ry >= 0 && rx < ow && ry < oh {
                        let was = d.hide_cursor();
                        match wm.paint_last {
                            Some((lx, ly)) => paint_stroke(wm, lx, ly, rx, ry),
                            None => paint_plot(wm, rx, ry),
                        }
                        wm.paint_last = Some((rx, ry));
                        draw_paint_canvas_pixels(d, wm, &win);
                        d.show_cursor(was);
                    }
                    d.present();
                    return (cx, cy);
                }
            }
        }
        if pressed & 2 != 0 {
            handle_right_press(d, wm, cx_i, cy_i);
            return (cx, cy);
        }
        if pressed & 1 != 0 {
            handle_press(d, wm, cx_i, cy_i);
            return (cx, cy);
        }

        if wm.login_active {
            d.present();
            return (cx, cy);
        }
        // Hover tracking: context menu, start menu items, title-bar
        // buttons, taskbar buttons. Redraw only affected elements.
        if wm.ctx_menu.is_some() {
            let hov = ctx_item_at(wm, cx_i, cy_i);
            if hov != wm.ctx_hover {
                wm.ctx_hover = hov;
                compose(d, wm);
                return (cx, cy);
            }
        } else if wm.start_open {
            let hov = menu_target_at(wm, cx_i, cy_i, d.dimensions().1 as i32);
            if hov != wm.hover_menu {
                wm.hover_menu = hov;
                compose(d, wm);
                return (cx, cy);
            }
        } else {
            let new_icon_hover = (0..DESKTOP_ICONS.len()).find(|&i| in_rect(cx_i, cy_i, icon_rect(wm, i)));
            if new_icon_hover != wm.icon_hover {
                wm.icon_hover = new_icon_hover;
                compose(d, wm);
                return (cx, cy);
            }
            let new_title = title_button_at(wm, cx_i, cy_i);
            let new_task = taskbar_hover_at(wm, cx_i, cy_i, d.dimensions().0 as i32, d.dimensions().1 as i32);
            if new_title != wm.hover_title || new_task != wm.hover_task {
                let old_title = wm.hover_title;
                let old_task = wm.hover_task;
                wm.hover_title = new_title;
                wm.hover_task = new_task;
                let was = d.hide_cursor();
                // Title buttons of affected windows.
                let mut ids: Vec<u32> = Vec::new();
                if let Some((id, _)) = old_title {
                    ids.push(id);
                }
                if let Some((id, _)) = new_title {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
                for wid in ids {
                    if let Some(win) = wm.windows.iter().find(|w| w.id == wid).cloned() {
                        let hov = wm.hover_title.filter(|(i2, _)| *i2 == wid).map(|(_, b)| b);
                        redraw_title_buttons_region(d, &win, hov, wm.focused == Some(wid));
                    }
                }
                // Taskbar buttons.
                if old_task == Some(TaskHover::Start) || new_task == Some(TaskHover::Start) {
                    draw_start_button(d, wm);
                }
                if let Some(TaskHover::Win(i)) = old_task {
                    draw_taskbar_button(d, wm, i);
                }
                if let Some(TaskHover::Win(i)) = new_task {
                    if Some(TaskHover::Win(i)) != old_task {
                        draw_taskbar_button(d, wm, i);
                    }
                }
                if matches!(old_task, Some(TaskHover::Tray) | Some(TaskHover::ShowDesktop))
                    || matches!(new_task, Some(TaskHover::Tray) | Some(TaskHover::ShowDesktop))
                {
                    draw_taskbar_clock(d, wm);
                }
                d.show_cursor(was);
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
    let win = wm.windows[pos].clone();
    if wm.focused != Some(win.id) || win.minimized {
        wm.windows[pos].minimized = false;
        wm.focus_window(pos);
        compose(d, wm);
        Some(wm.windows.iter().find(|w| w.kind == WinKind::Text).cloned().unwrap())
    } else {
        Some(win)
    }
}

fn focused_kind(wm: &WindowManager) -> Option<WinKind> {
    wm.focused
        .and_then(|id| wm.windows.iter().find(|w| w.id == id).map(|w| w.kind))
}

// ------------------------------------------------------- input rings
// IRQ handlers (keyboard IRQ1, mouse IRQ12) only read the device and
// push events here; ALL window-manager/display work happens in the
// main loop (drain_input), never inside an interrupt handler. This
// removes the freeze class where seconds of compose/font work ran
// with interrupts off inside IRQ1/IRQ12. Single producer (IRQ) /
// single consumer (main loop); indices are monotonic so the full
// check is a wrapping subtraction. Overflow drops newest + counts.

// ONE ring for both devices, in arrival order. Separate keyboard and
// mouse rings drained keyboard-first reordered fast click-then-type
// sequences (the click's packet could still be queued while later key
// bytes were already drained), so typed text went to the previously
// focused field - the root cause of "misclick/mistype" flakes.
const INPUT_RING_SIZE: usize = 1024;
const INPUT_KEY: u8 = 0;
const INPUT_MOUSE: u8 = 1;

#[derive(Clone, Copy)]
struct InputEvent {
    kind: u8,
    a: i32, // key: scancode byte | mouse: dx
    b: i32, // mouse: dy
    c: u8,  // mouse: buttons
}

static mut INPUT_RING: [InputEvent; INPUT_RING_SIZE] =
    [InputEvent { kind: 0, a: 0, b: 0, c: 0 }; INPUT_RING_SIZE];
static mut INPUT_HEAD: usize = 0;
static mut INPUT_TAIL: usize = 0;
static mut INPUT_DROPS: u64 = 0;
static mut INPUT_DROPS_LOGGED: u64 = 0;

fn push_input(ev: InputEvent) {
    unsafe {
        let head = *core::ptr::addr_of!(INPUT_HEAD);
        let tail = *core::ptr::addr_of!(INPUT_TAIL);
        if head.wrapping_sub(tail) >= INPUT_RING_SIZE {
            *core::ptr::addr_of_mut!(INPUT_DROPS) += 1;
            return;
        }
        (*core::ptr::addr_of_mut!(INPUT_RING))[head % INPUT_RING_SIZE] = ev;
        *core::ptr::addr_of_mut!(INPUT_HEAD) = head + 1;
    }
}

pub fn push_scancode(byte: u8) {
    push_input(InputEvent { kind: INPUT_KEY, a: byte as i32, b: 0, c: 0 });
}

pub fn push_mouse_packet(dx: i32, dy: i32, buttons: u8) {
    push_input(InputEvent { kind: INPUT_MOUSE, a: dx, b: dy, c: buttons });
}

/// Drain queued input events in main-loop context (called from
/// service_main_duties). Keyboard decoding, WM and display work all
/// happen here, with interrupts enabled.
pub fn drain_input() {
    unsafe {
        let drops = *core::ptr::addr_of!(INPUT_DROPS);
        if drops != *core::ptr::addr_of!(INPUT_DROPS_LOGGED) {
            *core::ptr::addr_of_mut!(INPUT_DROPS_LOGGED) = drops;
            serial_println!("INPUT: {drops} events dropped (ring full)");
        }
    }
    // Strict arrival order across BOTH devices.
    loop {
        let ev = unsafe {
            let tail = *core::ptr::addr_of!(INPUT_TAIL);
            let head = *core::ptr::addr_of!(INPUT_HEAD);
            if tail == head {
                None
            } else {
                let e = (*core::ptr::addr_of!(INPUT_RING))[tail % INPUT_RING_SIZE];
                *core::ptr::addr_of_mut!(INPUT_TAIL) = tail + 1;
                Some(e)
            }
        };
        match ev {
            Some(e) if e.kind == INPUT_KEY => crate::keyboard::on_scancode(e.a as u8),
            Some(e) => crate::mouse::dispatch_packet(e.a, e.b, e.c),
            None => break,
        }
    }
    // Closed-loop input feedback (test reliability): while packets are
    // arriving, log the real cursor position at most every ~200ms so
    // the harness can verify where the guest cursor actually is
    // instead of trusting its own relative-delta model (dropped
    // packets under load used to desync clicks). Rate-limited: no
    // logs when idle.
    unsafe {
        static mut LAST_LOG_TSC: u64 = 0;
        static mut LOGGED_PKTS: u64 = 0;
        let pkts = crate::mouse::pkt_count();
        let pos = crate::mouse::last_pos();
        let lo: u64;
        let hi: u64;
        core::arch::asm!("rdtsc", out("rax") lo, out("rdx") hi, options(nomem, nostack));
        let now = (hi << 32) | lo;
        if pkts != *core::ptr::addr_of!(LOGGED_PKTS)
            && now.wrapping_sub(*core::ptr::addr_of!(LAST_LOG_TSC)) > 600_000_000
        {
            *core::ptr::addr_of_mut!(LAST_LOG_TSC) = now;
            *core::ptr::addr_of_mut!(LOGGED_PKTS) = pkts;
            serial_println!("cursor=({},{})", pos.0, pos.1);
        }
    }
}

/// Stage 17: route a decoded key to the focused user-app process.
/// Returns true when consumed (the window belongs to a user program).
fn route_user_key(wm: &WindowManager, code: i64) -> bool {
    if let Some(fid) = wm.focused {
        if let Some(w) = wm.windows.iter().find(|w| w.id == fid) {
            if w.kind == WinKind::UserApp {
                crate::process::push_key_for_window(fid, code);
                return true;
            }
        }
    }
    false
}

/// Stage 19: absolute pointer input from the USB tablet (0..32767
/// range). Converts to logical coordinates and feeds the SAME mouse
/// path as PS/2 packets (relative delta), so drag/click handling and
/// the cursor feedback log are shared.
pub fn on_tablet_absolute(x: i32, y: i32, buttons: u8) {
    let pos = crate::display::with_display(|d| {
        let (w, h) = d.dimensions();
        let (cx, cy) = d.cursor_pos();
        (
            x.max(0) as i64 * (w as i64 - 1) / 32767,
            y.max(0) as i64 * (h as i64 - 1) / 32767,
            cx as i64,
            cy as i64,
        )
    });
    if let Some((tx, ty, cx, cy)) = pos {
        crate::mouse::dispatch_packet((tx - cx) as i32, (ty - cy) as i32, buttons);
    }
}

pub fn on_key_char(ch: char, ctrl: bool) {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        let kind = focused_kind(wm);
        if wm.login_active {
            if wm.login_field == 0 {
                if wm.login_user_buf.chars().count() < 20 {
                    wm.login_user_buf.push(ch);
                }
            } else if wm.login_pass_buf.chars().count() < 32 {
                wm.login_pass_buf.push(ch);
            }
            wm.login_reset_armed = false;
            compose(d, wm);
            return;
        }
        // Stage 17: focused user-app windows own their keys.
        if route_user_key(wm, ch as i64) {
            return;
        }
        if ctrl {
            if ch == 's' && kind == Some(WinKind::Notepad) {
                save_notepad(wm);
                compose(d, wm);
            } else if ch == 'c' && kind == Some(WinKind::Terminal) {
                wm.term_cmd.clear();
                wm.term_caret = 0;
                if let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Terminal).cloned() {
                    redraw_term_cmdline(d, wm, &win);
                    d.present();
                }
            } else if ch == 'a' && kind == Some(WinKind::Explorer) {
                let entries = explorer_entries(wm);
                wm.explorer_multi = entries.iter().map(|e| e.0).collect();
                wm.explorer_sel = entries.first().map(|e| e.0);
                wm.explorer_msg = alloc::format!("Selected {} item(s)", wm.explorer_multi.len());
                serial_println!("WM explorer select-all {}", wm.explorer_multi.len());
                compose(d, wm);
            }
            return;
        }
        // Control Panel account fields take printable keys while focused.
        if kind == Some(WinKind::ControlPanel) && wm.cp_section == 3 {
            if let Some(f) = wm.cp_field {
                if f == 0 && wm.login_account.is_empty() && wm.cp_user_buf.chars().count() < 20 {
                    wm.cp_user_buf.push(ch);
                }
                if f == 1 && wm.cp_pass_buf.chars().count() < 32 {
                    wm.cp_pass_buf.push(ch);
                }
                if f == 2 && wm.cp_cur_buf.chars().count() < 32 {
                    wm.cp_cur_buf.push(ch);
                }
                compose(d, wm);
                return;
            }
        }
        if kind == Some(WinKind::Calculator) {
            let key = match ch {
                '0'..='9' | '.' | '+' | '-' | '*' | '/' => ch as u8,
                'c' | 'C' => b'C',
                _ => b'?',
            };
            if key != b'?' {
                calc_press(wm, key);
                compose(d, wm);
            }
            return;
        }
        // Stage 8: while the Start menu is open, printable keys go to
        // its search box (filtering the pinned entries), not windows.
        if wm.start_open {
            if wm.start_query.chars().count() < 24 {
                wm.start_query.push(ch);
            }
            wm.hover_menu = None;
            serial_println!("WM start-search '{}'", wm.start_query);
            compose(d, wm);
            return;
        }
        match kind {
            Some(WinKind::Explorer) => {
                if wm.explorer_prompt.is_some() {
                    let was = d.hide_cursor();
                    wm.prompt_buf.push(ch);
                    if let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Explorer).cloned() {
                        draw_explorer_prompt_bar(d, wm, &win);
                    }
                    d.show_cursor(was);
                    d.present();
                }
            }
            Some(WinKind::Notepad) => {
                let was = d.hide_cursor();
                notepad_insert_char(d, wm, ch);
                d.show_cursor(was);
                d.present();
            }
            Some(WinKind::Terminal) => {
                let was = d.hide_cursor();
                term_insert_char(d, wm, ch);
                d.show_cursor(was);
                d.present();
            }
            Some(WinKind::Browser) => {
                if wm.browser_addr_focus {
                    if wm.browser_addr_sel {
                        wm.browser_url.clear();
                        wm.browser_addr_sel = false;
                    }
                    if wm.browser_url.chars().count() < 512 {
                        wm.browser_url.push(ch);
                    }
                } else {
                    match ch {
                        'j' => wm.browser_scroll = wm.browser_scroll.saturating_add(1),
                        'k' => wm.browser_scroll = wm.browser_scroll.saturating_sub(1),
                        ' ' => wm.browser_scroll = wm.browser_scroll.saturating_add(10),
                        _ => {}
                    }
                }
                compose(d, wm);
            }
            Some(WinKind::Text) | None => {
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
            }
            _ => {}
        }
    });
}

pub fn on_key_backspace() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        if !wm.login_active && route_user_key(wm, 8) {
            return;
        }
        if wm.login_active {
            if wm.login_field == 0 {
                wm.login_user_buf.pop();
            } else {
                wm.login_pass_buf.pop();
            }
            compose(d, wm);
            return;
        }
        if focused_kind(wm) == Some(WinKind::ControlPanel) && wm.cp_section == 3 {
            if let Some(f) = wm.cp_field {
                if f == 0 {
                    wm.cp_user_buf.pop();
                } else if f == 2 {
                    wm.cp_cur_buf.pop();
                } else {
                    wm.cp_pass_buf.pop();
                }
                compose(d, wm);
                return;
            }
        }
        if focused_kind(wm) == Some(WinKind::Calculator) {
            calc_press(wm, b'D');
            compose(d, wm);
            return;
        }
        if wm.start_open {
            wm.start_query.pop();
            wm.hover_menu = None;
            serial_println!("WM start-search '{}'", wm.start_query);
            compose(d, wm);
            return;
        }
        match focused_kind(wm) {
            Some(WinKind::Explorer) => {
                if wm.explorer_prompt.is_some() {
                    let was = d.hide_cursor();
                    wm.prompt_buf.pop();
                    if let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Explorer).cloned() {
                        draw_explorer_prompt_bar(d, wm, &win);
                    }
                    d.show_cursor(was);
                    d.present();
                }
            }
            Some(WinKind::Notepad) => {
                let was = d.hide_cursor();
                notepad_backspace(d, wm);
                d.show_cursor(was);
                d.present();
            }
            Some(WinKind::Terminal) => {
                let was = d.hide_cursor();
                term_backspace(d, wm);
                d.show_cursor(was);
                d.present();
            }
            Some(WinKind::Browser) => {
                if wm.browser_addr_focus {
                    if wm.browser_addr_sel {
                        wm.browser_url.clear();
                        wm.browser_addr_sel = false;
                    } else {
                        wm.browser_url.pop();
                    }
                    compose(d, wm);
                }
            }
            Some(WinKind::Text) | None => {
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
            }
            _ => {}
        }
    });
}

pub fn on_key_enter() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        if wm.login_active {
            if wm.login_field == 0 {
                wm.login_field = 1;
                compose(d, wm);
            } else {
                attempt_login(d, wm);
            }
            return;
        }
        if route_user_key(wm, 10) {
            return;
        }
        if focused_kind(wm) == Some(WinKind::ControlPanel) && wm.cp_section == 3 && wm.cp_field.is_some() {
            cp_account_submit(d, wm);
            return;
        }
        if focused_kind(wm) == Some(WinKind::Calculator) {
            calc_press(wm, b'=');
            compose(d, wm);
            return;
        }
        if focused_kind(wm) == Some(WinKind::Browser) && wm.browser_addr_focus {
            let url = wm.browser_url.clone();
            queue_browser_load(wm, url);
            compose(d, wm);
            return;
        }
        if wm.start_open {
            // Enter opens the first pinned entry matching the search.
            if let Some(&first) = pinned_visible(wm).first() {
                let action = PINNED_ITEMS[first].1;
                set_start_open(wm, false);
                serial_println!("WM start-menu closed (Enter)");
                do_menu_action(d, wm, action);
                compose(d, wm);
            }
            return;
        }
        match focused_kind(wm) {
            Some(WinKind::Explorer) => {
                if wm.explorer_prompt.is_some() {
                    explorer_prompt_confirm(d, wm);
                }
            }
            Some(WinKind::Notepad) => {
                let was = d.hide_cursor();
                notepad_insert_char(d, wm, '\n');
                d.show_cursor(was);
                d.present();
            }
            Some(WinKind::Terminal) => {
                term_execute_enter(d, wm);
            }
            Some(WinKind::Text) | None => {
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
            }
            _ => {}
        }
    });
}

#[derive(Clone, Copy, PartialEq)]
pub enum Arrow {
    Up,
    Down,
    Left,
    Right,
}

pub fn on_arrow(dir: Arrow) {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        let code = match dir {
            Arrow::Up => 0x100,
            Arrow::Down => 0x101,
            Arrow::Left => 0x102,
            Arrow::Right => 0x103,
        };
        if route_user_key(wm, code) {
            return;
        }
        match focused_kind(wm) {
            Some(WinKind::Text) | None => {
                let Some(win) = wm.text_window() else { return };
                if win.minimized {
                    return;
                }
                let was = d.hide_cursor();
                let (oc, or) = (wm.text_col, wm.text_row);
                match dir {
                    Arrow::Left => {
                        if wm.text_col > 0 {
                            wm.text_col -= 1;
                        } else if wm.text_row > 0 {
                            wm.text_row -= 1;
                            wm.text_col = wm.grid_cols - 1;
                        }
                    }
                    Arrow::Right => {
                        if wm.text_col + 1 < wm.grid_cols {
                            wm.text_col += 1;
                        } else if wm.text_row + 1 < wm.grid_rows {
                            wm.text_row += 1;
                            wm.text_col = 0;
                        }
                    }
                    Arrow::Up => wm.text_row = wm.text_row.saturating_sub(1),
                    Arrow::Down => {
                        if wm.text_row + 1 < wm.grid_rows {
                            wm.text_row += 1;
                        }
                    }
                }
                draw_cell_at(d, wm, &win, oc, or, false);
                draw_caret_cell(d, wm, &win);
                d.show_cursor(was);
                d.present();
            }
            Some(WinKind::Notepad) => {
                let was = d.hide_cursor();
                notepad_arrow(d, wm, dir);
                d.show_cursor(was);
                d.present();
            }
            Some(WinKind::Terminal) => {
                let was = d.hide_cursor();
                match dir {
                    Arrow::Left => {
                        if wm.term_caret > 0 {
                            wm.term_caret -= 1;
                        }
                    }
                    Arrow::Right => {
                        if wm.term_caret < wm.term_cmd.len() {
                            wm.term_caret += 1;
                        }
                    }
                    Arrow::Up | Arrow::Down => {
                        if !wm.term_history.is_empty() {
                            let len = wm.term_history.len();
                            let idx = match (dir, wm.term_hist_idx) {
                                (Arrow::Up, None) => len - 1,
                                (Arrow::Up, Some(i)) => i.saturating_sub(1),
                                (Arrow::Down, None) => len - 1,
                                (Arrow::Down, Some(i)) => i + 1,
                                _ => 0,
                            };
                            if idx >= len {
                                wm.term_hist_idx = None;
                                wm.term_cmd.clear();
                                wm.term_caret = 0;
                            } else {
                                wm.term_hist_idx = Some(idx);
                                wm.term_cmd = wm.term_history[idx].chars().collect();
                                wm.term_caret = wm.term_cmd.len();
                            }
                        }
                    }
                }
                if let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Terminal).cloned() {
                    redraw_term_cmdline(d, wm, &win);
                }
                d.show_cursor(was);
                d.present();
            }
            Some(WinKind::Explorer) => {
                let n = crate::fs::list(wm.explorer_dir).len();
                let max_scroll = n.saturating_sub(1);
                match dir {
                    Arrow::Up => wm.explorer_scroll = wm.explorer_scroll.saturating_sub(1),
                    Arrow::Down => {
                        if wm.explorer_scroll < max_scroll {
                            wm.explorer_scroll += 1;
                        }
                    }
                    _ => {}
                }
                compose(d, wm);
            }
            _ => {}
        }
    });
}

pub fn on_delete_key() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        if route_user_key(wm, 0x104) {
            return;
        }
        match focused_kind(wm) {
            Some(WinKind::Text) | None => {
                let Some(win) = wm.text_window() else { return };
                let (col, row) = (wm.text_col, wm.text_row);
                let cols = wm.grid_cols;
                let start = row * cols + col;
                let row_end = ((row + 1) * cols).min(wm.grid.len());
                if start + 1 < row_end {
                    for i in start..row_end - 1 {
                        wm.grid[i] = wm.grid[i + 1];
                    }
                    wm.grid[row_end - 1] = ' ';
                    let was = d.hide_cursor();
                    for c in col..cols {
                        draw_cell_at(d, wm, &win, c, row, false);
                    }
                    draw_caret_cell(d, wm, &win);
                    d.show_cursor(was);
                    d.present();
                }
            }
            Some(WinKind::Notepad) => {
                let was = d.hide_cursor();
                notepad_delete(d, wm);
                d.show_cursor(was);
                d.present();
            }
            Some(WinKind::Terminal) => {
                let was = d.hide_cursor();
                term_delete(d, wm);
                d.show_cursor(was);
                d.present();
            }
            _ => {}
        }
    });
}

pub fn on_escape() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        if !wm.login_active && wm.ctx_menu.is_none() && wm.calendar_open == false && route_user_key(wm, 27) {
            return;
        }
        if wm.explorer_prompt.is_some() {
            wm.explorer_prompt = None;
            wm.prompt_buf.clear();
            wm.confirm_delete = None;
            compose(d, wm);
        } else if wm.calendar_open {
            wm.calendar_open = false;
            serial_println!("WM calendar closed (Esc)");
            compose(d, wm);
        } else if wm.ctx_menu.is_some() {
            wm.ctx_menu = None;
            wm.ctx_hover = None;
            serial_println!("WM ctx-menu closed (Esc)");
            compose(d, wm);
        } else if wm.start_open {
            set_start_open(wm, false);
            serial_println!("WM start-menu closed (Esc)");
            compose(d, wm);
        }
    });
}

// ------------------------------------------------------- Milestone 6: files

// Stage 10 layout: sidebar (140px) + main area. Toolbar two rows,
// prompt bar, message line, then the entry list / icon grid.
const EXP_SIDEBAR_W: i32 = 140;
const EXP_MAIN_X_OFF: i32 = 156;
const EXP_BTN_PITCH: i32 = 88;
const EXP_BTN_W: i32 = 82;
const EXP_BTN_H: i32 = 26;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ExpBtn {
    Open,
    NewFolder,
    NewFile,
    Rename,
    Delete,
    Copy,
    Paste,
    Cut,
    View,
    Restore,
    Empty,
}

fn explorer_in_trash(wm: &WindowManager) -> bool {
    crate::fs::path_of(wm.explorer_dir).starts_with("/.recycle")
}

fn explorer_entries(wm: &WindowManager) -> Vec<(usize, String, bool, u32)> {
    let recycle = crate::fs::recycle_dir().unwrap_or(usize::MAX);
    crate::fs::list(wm.explorer_dir)
        .into_iter()
        .filter(|(idx, _, _, _)| *idx != recycle)
        .collect()
}

fn explorer_navigate(wm: &mut WindowManager, dir: usize) {
    wm.explorer_dir = dir;
    wm.explorer_sel = None;
    wm.explorer_multi.clear();
    wm.explorer_scroll = 0;
    wm.confirm_delete = None;
    wm.confirm_empty = false;
    wm.explorer_prompt = None;
    wm.explorer_msg.clear();
    let p = crate::fs::path_of(dir);
    serial_println!("WM explorer cd {p}");
}

fn select_single(wm: &mut WindowManager, idx: usize) {
    wm.explorer_sel = Some(idx);
    wm.explorer_multi.clear();
    wm.explorer_multi.push(idx);
}

/// Entries the toolbar acts on: the multi-selection, else the anchor.
fn explorer_targets(wm: &WindowManager) -> Vec<usize> {
    if !wm.explorer_multi.is_empty() {
        wm.explorer_multi.clone()
    } else if let Some(sel) = wm.explorer_sel {
        alloc::vec![sel]
    } else {
        Vec::new()
    }
}

/// (x, y, w, h) per sidebar row: Home, Recycle Bin, then folder rows
/// (None = ".." parent row, shown when below root).
fn sidebar_layout(wm: &WindowManager, win: &Window) -> ((i32, i32, i32, i32), (i32, i32, i32, i32), Vec<(Option<usize>, (i32, i32, i32, i32))>) {
    let (cx, cy, _, _) = win.client_rect();
    let sx = cx + 8;
    let sy = cy + 32;
    let home = (sx, sy, EXP_SIDEBAR_W, 26);
    let recycle = (sx, sy + 28, EXP_SIDEBAR_W, 26);
    let mut rows: Vec<(Option<usize>, (i32, i32, i32, i32))> = Vec::new();
    let mut ry = sy + 84;
    if wm.explorer_dir != 0 {
        rows.push((None, (sx, ry, EXP_SIDEBAR_W, 24)));
        ry += 24;
    }
    let bin = crate::fs::recycle_dir().unwrap_or(usize::MAX);
    for (idx, _name, is_dir, _) in crate::fs::list(wm.explorer_dir) {
        if is_dir && idx != bin {
            rows.push((Some(idx), (sx, ry, EXP_SIDEBAR_W, 24)));
            ry += 24;
        }
    }
    (home, recycle, rows)
}

fn explorer_buttons(wm: &WindowManager, win: &Window) -> Vec<(i32, i32, i32, i32, ExpBtn, String)> {
    let (cx, cy, _, _) = win.client_rect();
    let x0 = cx + EXP_MAIN_X_OFF;
    let mut out: Vec<(i32, i32, i32, i32, ExpBtn, String)> = Vec::new();
    let row1: [(ExpBtn, &str); 5] = [
        (ExpBtn::Open, "Open"),
        (ExpBtn::NewFolder, "Folder"),
        (ExpBtn::NewFile, "File"),
        (ExpBtn::Rename, "Rename"),
        (ExpBtn::Delete, "Delete"),
    ];
    for (i, (btn, label)) in row1.iter().enumerate() {
        out.push((x0 + (i as i32) * EXP_BTN_PITCH, cy + 32, EXP_BTN_W, EXP_BTN_H, *btn, String::from(*label)));
    }
    let view_label = if wm.explorer_view_icons { "V: Icons" } else { "V: List" };
    if explorer_in_trash(wm) {
        let row2: [(ExpBtn, &str); 4] = [
            (ExpBtn::Restore, "Restore"),
            (ExpBtn::Empty, "Empty"),
            (ExpBtn::Copy, "Copy"),
            (ExpBtn::View, view_label),
        ];
        for (i, (btn, label)) in row2.iter().enumerate() {
            let l = if *btn == ExpBtn::View { String::from(view_label) } else { String::from(*label) };
            out.push((x0 + (i as i32) * EXP_BTN_PITCH, cy + 62, EXP_BTN_W, EXP_BTN_H, *btn, l));
        }
    } else {
        let row2: [(ExpBtn, &str); 4] = [
            (ExpBtn::Copy, "Copy"),
            (ExpBtn::Paste, "Paste"),
            (ExpBtn::Cut, "Cut"),
            (ExpBtn::View, view_label),
        ];
        for (i, (btn, label)) in row2.iter().enumerate() {
            let l = if *btn == ExpBtn::View { String::from(view_label) } else { String::from(*label) };
            out.push((x0 + (i as i32) * EXP_BTN_PITCH, cy + 62, EXP_BTN_W, EXP_BTN_H, *btn, l));
        }
    }
    out
}

fn explorer_list_top(win: &Window) -> i32 {
    win.client_rect().1 + 140
}

pub fn set_mods(shift: bool, ctrl: bool) {
    crate::display::with_display(|_| {
        let wm = unsafe { wm_mut() };
        wm.mods_shift = shift;
        wm.mods_ctrl = ctrl;
    });
}

fn draw_explorer_prompt_bar(d: &mut Display, wm: &WindowManager, win: &Window) {
    let (cx, cy, cw, _) = win.client_rect();
    let mp = cx + EXP_MAIN_X_OFF;
    let (bx, by, bw) = (mp, cy + 94, (cw.max(0) - EXP_MAIN_X_OFF - 8).max(0));
    if let Some(kind) = wm.explorer_prompt {
        d.fill_rect(bx.max(0) as usize, by as usize, bw.max(0) as usize, 24, (40, 48, 70));
        let label = match kind {
            PromptKind::NewFolder => "New folder name: ",
            PromptKind::NewFile => "New file name: ",
            PromptKind::Rename(_) => "Rename to: ",
        };
        let mut s = alloc::string::String::from(label);
        s.extend(wm.prompt_buf.iter());
        s.push('_');
        d.draw_text((bx + 8) as usize, (by + 5) as usize, &s, PAPER, 2);
    } else if wm.confirm_empty {
        d.fill_rect(bx.max(0) as usize, by as usize, bw.max(0) as usize, 24, (90, 30, 26));
        let shown = "Empty the Recycle Bin permanently? Click Empty again to confirm.";
        d.draw_text((bx + 8) as usize, (by + 5) as usize, shown, (255, 210, 200), 1);
    } else if let Some(idx) = wm.confirm_delete {
        d.fill_rect(bx.max(0) as usize, by as usize, bw.max(0) as usize, 24, (90, 30, 26));
        let name = crate::fs::entry_name(idx);
        let msg = alloc::format!("Delete {}? Click Delete again to confirm.", name);
        let max_chars = ((bw - 16) / 8).max(0) as usize;
        let shown: String = msg.chars().take(max_chars).collect();
        d.draw_text((bx + 8) as usize, (by + 9) as usize, &shown, (255, 210, 200), 1);
    } else {
        d.fill_rect(bx.max(0) as usize, by as usize, bw.max(0) as usize, 24, CLIENT_BG);
    }
}

fn draw_explorer_content(d: &mut Display, wm: &mut WindowManager, win: &Window) {
    let (cx, cy, cw, ch) = win.client_rect();
    if !crate::fs::is_mounted() {
        d.draw_text((cx + 16) as usize, (cy + 16) as usize, "No disk attached (winrus-disk.img)", RED, 2);
        return;
    }
    let main_x = cx + EXP_MAIN_X_OFF;
    let main_w = (cw - EXP_MAIN_X_OFF - 8).max(0);
    // Path bar.
    d.fill_rect(cx.max(0) as usize, cy.max(0) as usize, cw.max(0) as usize, 26, (30, 36, 54));
    d.fill_rect((cx + 10) as usize, (cy + 8) as usize, 12, 4, (255, 176, 66));
    d.fill_rect((cx + 8) as usize, (cy + 11) as usize, 20, 10, (255, 190, 90));
    let path = crate::fs::path_of(wm.explorer_dir);
    d.draw_text((cx + 36) as usize, (cy + 5) as usize, &path, PAPER, 2);
    // Sidebar: Home / Recycle Bin / folders in current path.
    let (home_r, recycle_r, folder_rows) = sidebar_layout(wm, win);
    let sx = cx + 8;
    let storage_top = cy + ch - 78;
    d.fill_rect(sx.max(0) as usize, (cy + 32).max(0) as usize, EXP_SIDEBAR_W as usize, (ch - 40).max(0) as usize, (26, 32, 48));
    d.outline_rect(sx.max(0) as usize, (cy + 32).max(0) as usize, EXP_SIDEBAR_W as usize, (ch - 40).max(0) as usize, (70, 82, 110), 1);
    let side_row = |d: &mut Display, r: (i32, i32, i32, i32), label: &str, active: bool| {
        if active {
            d.blend_rounded_rect(r.0.max(0) as usize, r.1.max(0) as usize, r.2 as usize, r.3 as usize, WHITE, 55, 6);
        }
        d.draw_text((r.0 + 8).max(0) as usize, (r.1 + 5).max(0) as usize, label, PAPER, 1);
    };
    side_row(d, home_r, "Home", wm.explorer_dir == 0);
    let bin_count = crate::fs::recycle_dir().map(|b| crate::fs::list(b).len()).unwrap_or(0);
    let bin_label = alloc::format!("Recycle Bin ({bin_count})");
    side_row(d, recycle_r, &bin_label, explorer_in_trash(wm));
    d.fill_rect(sx.max(0) as usize, (cy + 90).max(0) as usize, EXP_SIDEBAR_W as usize, 1, (70, 82, 110));
    d.draw_text((sx + 8).max(0) as usize, (cy + 96).max(0) as usize, "Folders", DIM, 1);
    for (dir_idx, r) in folder_rows.iter() {
        if r.1 + r.3 > storage_top {
            break;
        }
        let label = match dir_idx {
            None => String::from(".."),
            Some(i) => crate::fs::entry_name(*i),
        };
        if dir_idx.is_some() {
            d.fill_rect(((r.0 + 8).max(0)) as usize, (r.1 + 6).max(0) as usize, 9, 3, (255, 176, 66));
            d.fill_rect(((r.0 + 6).max(0)) as usize, (r.1 + 9).max(0) as usize, 15, 9, (255, 190, 90));
            d.draw_text((r.0 + 26).max(0) as usize, (r.1 + 5).max(0) as usize, &label, PAPER, 1);
        } else {
            side_row(d, *r, &label, false);
        }
    }
    // Storage summary (real numbers from the filesystem).
    let (used_e, total_e, used_s, total_s) = crate::fs::stats();
    let pct = if total_s > 0 { (used_s * 100 / total_s) as i32 } else { 0 };
    d.draw_text(sx.max(0) as usize, storage_top.max(0) as usize, &alloc::format!("Disk {pct}% used"), DIM, 1);
    d.fill_rect(sx.max(0) as usize, (storage_top + 16).max(0) as usize, 124, 8, (52, 60, 80));
    let fill_w = (124 * pct / 100).max(0) as usize;
    if fill_w > 0 {
        d.fill_rect(sx.max(0) as usize, (storage_top + 16).max(0) as usize, fill_w, 8, (120, 255, 190));
    }
    d.draw_text(sx.max(0) as usize, (storage_top + 30).max(0) as usize, &alloc::format!("{used_e}/{total_e} entries"), DIM, 1);
    // Toolbar buttons (two rows, layout shared with click handling).
    for (bx, by, bw, bh, btn, label) in explorer_buttons(wm, win) {
        let armed = (btn == ExpBtn::Delete && wm.confirm_delete.is_some())
            || (btn == ExpBtn::Empty && wm.confirm_empty);
        d.fill_rounded_rect(bx as usize, by as usize, bw as usize, bh as usize, 7, if armed { (150, 50, 44) } else { (52, 60, 80) });
        d.blend_rounded_rect(bx as usize, by as usize, bw as usize, 9, WHITE, 30, 7);
        let tw = (label.len() * 8) as i32;
        d.draw_text((bx + (bw - tw) / 2).max(bx) as usize, (by + 9) as usize, &label, PAPER, 1);
    }
    draw_explorer_prompt_bar(d, wm, win);
    if !wm.explorer_msg.is_empty() {
        let max_chars = ((main_w - 8) / 8).max(0) as usize;
        let shown: String = wm.explorer_msg.chars().take(max_chars).collect();
        d.draw_text(main_x.max(0) as usize, (cy + 122) as usize, &shown, DIM, 1);
    }
    // Entries: details list or icon grid.
    let entries = explorer_entries(wm);
    let top = explorer_list_top(win);
    if entries.is_empty() {
        let msg = if explorer_in_trash(wm) { "(recycle bin is empty)" } else { "(empty folder)" };
        d.draw_text((main_x + 8).max(0) as usize, top as usize, msg, DIM, 2);
        return;
    }
    if wm.explorer_view_icons {
        let cols = (main_w / 88).max(1);
        for (vi, (idx, name, is_dir, _size)) in entries.iter().enumerate() {
            let col = (vi % cols as usize) as i32;
            let row = (vi / cols as usize) as i32;
            let tx = main_x + col * 88;
            let ty = top + row * 92;
            if ty + 88 > cy + ch - 4 {
                break;
            }
            if wm.explorer_multi.contains(idx) {
                d.blend_rounded_rect(tx.max(0) as usize, ty.max(0) as usize, 80, 84, WHITE, 45, 10);
            }
            if *is_dir {
                d.fill_rect((tx + 22) as usize, (ty + 12) as usize, 22, 8, (255, 176, 66));
                d.fill_rect((tx + 16) as usize, (ty + 20) as usize, 48, 30, (255, 190, 90));
                d.outline_rect((tx + 16) as usize, (ty + 20) as usize, 48, 30, (160, 96, 24), 1);
            } else {
                d.outline_rect((tx + 24) as usize, (ty + 10) as usize, 32, 42, (120, 255, 190), 1);
                d.fill_rect((tx + 30) as usize, (ty + 20) as usize, 20, 3, (120, 255, 190));
                d.fill_rect((tx + 30) as usize, (ty + 30) as usize, 20, 3, (120, 255, 190));
                d.fill_rect((tx + 30) as usize, (ty + 40) as usize, 14, 3, (120, 255, 190));
            }
            let label: String = name.chars().take(10).collect();
            let lw = (label.len() * 7) as i32;
            d.draw_text((tx + 40 - lw / 2).max(tx) as usize, (ty + 62) as usize, &label, PAPER, 1);
        }
        return;
    }
    let visible = (((cy + ch - 8) - top) / 22).max(0) as usize;
    let start = wm.explorer_scroll.min(entries.len());
    for (vi, (idx, name, is_dir, size)) in entries.iter().skip(start).take(visible.max(1)).enumerate() {
        let ry = top + (vi as i32) * 22;
        if wm.explorer_multi.contains(idx) {
            d.blend_rounded_rect(main_x.max(0) as usize, ry as usize, main_w.max(0) as usize, 20, WHITE, 45, 6);
        }
        if *is_dir {
            d.fill_rect((main_x + 4) as usize, (ry + 4) as usize, 18, 6, (255, 176, 66));
            d.fill_rect((main_x + 2) as usize, (ry + 8) as usize, 26, 10, (255, 176, 66));
        } else {
            d.outline_rect((main_x + 4) as usize, (ry + 2) as usize, 16, 18, (120, 255, 190), 1);
            d.fill_rect((main_x + 7) as usize, (ry + 6) as usize, 10, 2, (120, 255, 190));
            d.fill_rect((main_x + 7) as usize, (ry + 11) as usize, 10, 2, (120, 255, 190));
        }
        d.draw_text((main_x + 36) as usize, (ry + 2) as usize, name, PAPER, 2);
        if !*is_dir {
            let sz = alloc::format!("{} B", size);
            let tw = (sz.len() * 8) as i32;
            d.draw_text((main_x + main_w - 12 - tw).max(main_x) as usize, (ry + 6) as usize, &sz, DIM, 1);
        }
    }
}

/// Host window for a user-mode process (created by the loader).
pub fn open_user_app_window(title: &str) -> u32 {
    let wm = unsafe { wm_mut() };
    let id = wm.next_id;
    wm.next_id += 1;
    let off = (wm.windows.len() % 4) as i32 * 26;
    let win = Window {
        id,
        title: String::from(title),
        kind: WinKind::UserApp,
        x: 300 + off,
        y: 140 + off,
        w: 560,
        h: 360,
        saved: None,
        maximized: false,
        minimized: false,
    };
    wm.windows.push(win);
    wm.focused = Some(id);
    serial_println!(
        "WM open id={id} kind=UserApp rect={},{},{}x{}",
        300 + off, 140 + off, 560, 360
    );
    id
}

pub fn user_app_exited(window_id: u32, code: i64, crashed: bool) {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        if let Some(pos) = wm.find_pos(window_id) {
            if crashed {
                wm.windows[pos].title = alloc::format!("{} [crashed]", wm.windows[pos].title);
            } else {
                wm.windows[pos].title = alloc::format!("{} [exited {code}]", wm.windows[pos].title);
            }
        }
        // Report the exit status back in the Terminal (Stage 14).
        if wm.term_started {
            let line = if crashed {
                String::from("user process crashed (see its window)")
            } else {
                alloc::format!("user process exited ({code})")
            };
            term_print_line(wm, &line);
            serial_println!("TERM-OUT {line}");
        }
        compose(d, wm);
    });
}

/// Redraw after a user process appended output (called from the
/// syscall dispatcher in process.rs).
pub fn user_window_dirty() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        compose(d, wm);
    });
}

/// Cache a reaped process's output so its window keeps showing the
/// final lines (and exit status in the title) after the process
/// slot, page tables and stacks have been freed (Stage 16.5).
pub fn cache_user_app_output(window_id: u32, lines: &[String]) {
    let wm = unsafe { wm_mut() };
    wm.exited_outputs.retain(|(wid, _)| *wid != window_id);
    wm.exited_outputs.push((window_id, lines.to_vec()));
}

// ------------------------------------- Stage 17: user-app framebuffers

/// Create a surface for a user-app window (capped size). None = -1.
pub fn fb_create(window_id: u32, w: u32, h: u32) -> Option<u32> {
    if !crate::sysargs::surface_dims_ok(w, h) {
        return None;
    }
    let wm = unsafe { wm_mut() };
    let id = wm.next_surface;
    wm.next_surface += 1;
    wm.surfaces.push(Surface {
        id,
        window_id,
        w: w as i32,
        h: h as i32,
        px: alloc::vec![0u32; (w as usize) * (h as usize)],
    });
    Some(id)
}

/// Copy a w x h u32 block into surface `id` at (dst_x, dst_y), clipped.
pub fn fb_blit(window_id: u32, id: u32, dst_x: i32, dst_y: i32, w: u32, h: u32, src: &[u32]) -> bool {
    let wm = unsafe { wm_mut() };
    let Some(s) = wm.surfaces.iter_mut().find(|s| s.id == id && s.window_id == window_id) else {
        return false;
    };
    if (src.len() as u64) < (w as u64) * (h as u64) {
        return false;
    }
    for row in 0..h as i32 {
        let ty = dst_y + row;
        if ty < 0 || ty >= s.h {
            continue;
        }
        for col in 0..w as i32 {
            let tx = dst_x + col;
            if tx < 0 || tx >= s.w {
                continue;
            }
            s.px[(ty * s.w + tx) as usize] = src[(row as u32 * w + col as u32) as usize];
        }
    }
    true
}

/// Recompose the desktop so the surface is visible. False if the
/// surface does not belong to this window.
pub fn fb_present(window_id: u32, id: u32) -> bool {
    let owned = unsafe { wm_mut() }
        .surfaces
        .iter()
        .any(|s| s.id == id && s.window_id == window_id);
    if owned {
        crate::display::with_display(|d| {
            let wm = unsafe { wm_mut() };
            compose(d, wm);
        });
    }
    owned
}

fn draw_user_app(d: &mut Display, wm: &WindowManager, win: &Window) {
    let (cx, cy, cw, ch) = win.client_rect();
    // Stage 17: a user-app surface fills the client area first.
    if let Some(s) = wm.surfaces.iter().find(|s| s.window_id == win.id) {
        for y in 0..s.h.min(ch) {
            for x in 0..s.w.min(cw) {
                let p = s.px[(y * s.w + x) as usize];
                d.put_pixel(
                    (cx + x).max(0) as usize,
                    (cy + y).max(0) as usize,
                    ((p >> 16) as u8, (p >> 8) as u8, p as u8),
                );
            }
        }
    }
    match crate::process::output_for_window(win.id).or_else(|| {
        wm.exited_outputs
            .iter()
            .find(|(wid, _)| *wid == win.id)
            .map(|(_, lines)| (lines.clone(), true))
    }) {
        None => {
            d.draw_text((cx + 12).max(0) as usize, (cy + 12).max(0) as usize, "(no process)", DIM, 1);
        }
        Some((lines, exited)) => {
            let rows = (((ch - 16) / 16).max(0)) as usize;
            let start = lines.len().saturating_sub(rows);
            let max_chars = (((cw - 20) / 8).max(0)) as usize;
            for (i, line) in lines.iter().skip(start).enumerate() {
                let shown: String = line.chars().take(max_chars).collect();
                d.draw_text((cx + 10).max(0) as usize, (cy + 10 + (i as i32) * 16).max(0) as usize, &shown, PAPER, 1);
            }
            if exited {
                let y = cy + 10 + ((lines.len() - start) as i32) * 16;
                if y + 14 < cy + ch {
                    d.draw_text((cx + 10).max(0) as usize, y.max(0) as usize, "(process ended)", DIM, 1);
                }
            }
        }
    }
}

fn open_notepad_file(wm: &mut WindowManager, idx: usize) {
    let mut buf: Vec<u8> = Vec::new();
    match crate::fs::read_file(idx, &mut buf) {
        Ok(()) => {
            if buf.len() > 65536 {
                wm.notepad_path = Some(idx);
                wm.notepad_buf = Vec::new();
                wm.notepad_caret = 0;
                wm.notepad_scroll_row = 0;
                wm.notepad_msg = alloc::string::String::from("File too large to edit (>64KiB)");
            } else {
                wm.notepad_path = Some(idx);
                wm.notepad_buf = buf.iter().map(|&b| b as char).collect();
                wm.notepad_caret = 0;
                wm.notepad_scroll_row = 0;
                wm.notepad_msg = String::new();
            }
        }
        Err(e) => {
            wm.notepad_msg = alloc::string::String::from(e);
            return;
        }
    }
    wm.notepad_path_str = crate::fs::path_of(idx);
    let path_str = wm.notepad_path_str.clone();
    if let Some(pos) = wm.windows.iter().position(|w| w.kind == WinKind::Notepad) {
        wm.windows[pos].title = alloc::format!("Notepad - {}", path_str);
        wm.focus_window(pos);
    } else {
        let id = open_or_focus(wm, WinKind::Notepad);
        if let Some(pos) = wm.find_pos(id) {
            wm.windows[pos].title = alloc::format!("Notepad - {}", path_str);
        }
    }
    serial_println!("WM notepad open {}", path_str);
}

fn save_notepad(wm: &mut WindowManager) {
    let Some(idx) = wm.notepad_path else {
        wm.notepad_msg = alloc::string::String::from("No file open");
        return;
    };
    if wm.notepad_buf.len() > 65536 {
        wm.notepad_msg = alloc::string::String::from("Too large to save");
        return;
    }
    let data: Vec<u8> = wm.notepad_buf.iter().map(|&c| c as u8).collect();
    match crate::fs::write_file(idx, &data) {
        Ok(()) => {
            wm.notepad_msg = alloc::format!("Saved {} bytes", data.len());
        }
        Err(e) => {
            wm.notepad_msg = alloc::string::String::from(e);
        }
    }
}

fn notepad_caret_rowcol(wm: &WindowManager) -> (usize, usize) {
    let mut row = 0;
    let mut col = 0;
    for &c in wm.notepad_buf.iter().take(wm.notepad_caret.min(wm.notepad_buf.len())) {
        if c == '\n' {
            row += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    (row, col)
}

fn draw_notepad_text(d: &mut Display, wm: &WindowManager, win: &Window) {
    let (cx, cy, cw, ch) = win.client_rect();
    let y0 = cy + 50;
    d.fill_rect(cx.max(0) as usize, y0.max(0) as usize, cw.max(0) as usize, (ch - 50).max(0) as usize, CLIENT_BG);
    let maxcols = (((cw - 20).max(16)) / 16) as usize;
    let visible_rows = (((ch - 50) / 20).max(1)) as usize;
    let mut row: i32 = 0;
    let mut col: usize = 0;
    for &c in wm.notepad_buf.iter() {
        if c == '\n' {
            row += 1;
            col = 0;
            continue;
        }
        let vr = row - wm.notepad_scroll_row as i32;
        if vr >= 0 && (vr as usize) < visible_rows && col < maxcols {
            d.draw_cell_px(
                (cx + 10 + (col as i32) * 16) as usize,
                (y0 + vr * 20) as usize,
                c,
                PAPER,
                2,
                None,
            );
        }
        col += 1;
    }
    let (crow, ccol) = notepad_caret_rowcol(wm);
    let vr = crow as i32 - wm.notepad_scroll_row as i32;
    if vr >= 0 && (vr as usize) < visible_rows && ccol < maxcols {
        d.fill_rect(
            (cx + 10 + (ccol as i32) * 16) as usize,
            (y0 + vr * 20 + 17) as usize,
            14,
            2,
            ACCENT,
        );
    }
}

fn draw_notepad_content(d: &mut Display, wm: &mut WindowManager, win: &Window) {
    let (cx, cy, cw, _) = win.client_rect();
    d.fill_rect((cx + 8) as usize, (cy + 8) as usize, 80, 26, (52, 60, 80));
    d.outline_rect((cx + 8) as usize, (cy + 8) as usize, 80, 26, (130, 140, 170), 1);
    d.draw_text((cx + 24) as usize, (cy + 13) as usize, "Save", PAPER, 2);
    if !wm.notepad_path_str.is_empty() {
        d.draw_text((cx + 100) as usize, (cy + 16) as usize, &wm.notepad_path_str, DIM, 1);
    }
    if !wm.notepad_msg.is_empty() {
        let tw = (wm.notepad_msg.len() * 8) as i32;
        let max_chars = ((cw - 120) / 8).max(0) as usize;
        let shown: String = wm.notepad_msg.chars().take(max_chars).collect();
        let _ = tw;
        d.draw_text((cx + cw - 8 - (shown.len() * 8) as i32).max(cx) as usize, (cy + 16) as usize, &shown, (255, 150, 140), 1);
    }
    d.fill_rect((cx + 8) as usize, (cy + 42) as usize, (cw - 16).max(0) as usize, 1, (70, 80, 100));
    draw_notepad_text(d, wm, win);
}

fn notepad_ensure_visible(wm: &mut WindowManager, win: &Window) {
    let (_, _, _, ch) = win.client_rect();
    let visible = (((ch - 50) / 20).max(1)) as usize;
    let (crow, _) = notepad_caret_rowcol(wm);
    if crow < wm.notepad_scroll_row {
        wm.notepad_scroll_row = crow;
    } else if crow >= wm.notepad_scroll_row + visible {
        wm.notepad_scroll_row = crow - visible + 1;
    }
}

fn notepad_insert_char(d: &mut Display, wm: &mut WindowManager, ch: char) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Notepad).cloned() else { return };
    let caret = wm.notepad_caret.min(wm.notepad_buf.len());
    wm.notepad_buf.insert(caret, ch);
    wm.notepad_caret = caret + 1;
    notepad_ensure_visible(wm, &win);
    draw_notepad_text(d, wm, &win);
}

fn notepad_backspace(d: &mut Display, wm: &mut WindowManager) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Notepad).cloned() else { return };
    if wm.notepad_caret == 0 {
        return;
    }
    let caret = wm.notepad_caret.min(wm.notepad_buf.len());
    wm.notepad_buf.remove(caret - 1);
    wm.notepad_caret = caret - 1;
    notepad_ensure_visible(wm, &win);
    draw_notepad_text(d, wm, &win);
}

fn notepad_delete(d: &mut Display, wm: &mut WindowManager) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Notepad).cloned() else { return };
    if wm.notepad_caret < wm.notepad_buf.len() {
        wm.notepad_buf.remove(wm.notepad_caret);
        draw_notepad_text(d, wm, &win);
    }
}

fn notepad_arrow(d: &mut Display, wm: &mut WindowManager, dir: Arrow) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Notepad).cloned() else { return };
    let len = wm.notepad_buf.len();
    let caret = wm.notepad_caret.min(len);
    let (row, col) = notepad_caret_rowcol(wm);
    let new_caret = match dir {
        Arrow::Left => caret.saturating_sub(1),
        Arrow::Right => (caret + 1).min(len),
        Arrow::Up | Arrow::Down => {
            // Find line start of current row, then target row start + col.
            let mut line_start = caret;
            while line_start > 0 && wm.notepad_buf[line_start - 1] != '\n' {
                line_start -= 1;
            }
            if dir == Arrow::Up {
                if row == 0 {
                    caret
                } else {
                    // Previous line: scan back over its newline, then to its start.
                    let s = line_start - 1; // index of '\n'
                    let mut start = s;
                    while start > 0 && wm.notepad_buf[start - 1] != '\n' {
                        start -= 1;
                    }
                    let target_row_len = s - start;
                    start + col.min(target_row_len)
                }
            } else {
                // Next line start = first index after next '\n' from caret.
                let mut s = caret;
                while s < len {
                    if wm.notepad_buf[s] == '\n' {
                        s += 1;
                        break;
                    }
                    s += 1;
                }
                if s >= len {
                    caret
                } else {
                    let start = s;
                    let mut end = s;
                    while end < len && wm.notepad_buf[end] != '\n' {
                        end += 1;
                    }
                    start + col.min(end - start)
                }
            }
        }
    };
    wm.notepad_caret = new_caret;
    notepad_ensure_visible(wm, &win);
    draw_notepad_text(d, wm, &win);
}

fn notepad_client_click(d: &mut Display, wm: &mut WindowManager, x: i32, y: i32) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Notepad).cloned() else { return };
    let (cx, cy, _, _) = win.client_rect();
    if in_rect(x, y, (cx + 8, cy + 8, 80, 26)) {
        save_notepad(wm);
    }
    compose(d, wm);
}

// ------------------------------------------------------------- terminal grid

fn sync_term_grid(wm: &mut WindowManager, win: &Window) {
    let (_, _, cw, ch) = win.client_rect();
    if cw == wm.term_client_w && ch == wm.term_client_h && !wm.term_grid.is_empty() {
        return;
    }
    let cols = (((cw.max(CELL_W)) / CELL_W).max(1)) as usize;
    let rows = (((ch.max(CELL_H)) / CELL_H).max(1)) as usize;
    let mut new_grid = alloc::vec![' '; cols * rows];
    for r in 0..rows.min(wm.term_rows) {
        for c in 0..cols.min(wm.term_cols) {
            new_grid[r * cols + c] = wm.term_grid[r * wm.term_cols + c];
        }
    }
    wm.term_grid = new_grid;
    wm.term_cols = cols;
    wm.term_rows = rows;
    wm.term_client_w = cw;
    wm.term_client_h = ch;
    wm.term_col = wm.term_col.min(cols - 1);
    wm.term_row = wm.term_row.min(rows - 1);
    wm.term_prompt_row = wm.term_prompt_row.min(rows - 1);
    wm.term_prompt_col = wm.term_prompt_col.min(cols - 1);
}

fn term_scroll(wm: &mut WindowManager) {
    let (cols, rows) = (wm.term_cols, wm.term_rows);
    if rows == 0 || cols == 0 {
        return;
    }
    for r in 1..rows {
        for c in 0..cols {
            let v = wm.term_grid[r * cols + c];
            wm.term_grid[(r - 1) * cols + c] = v;
        }
    }
    for c in 0..cols {
        wm.term_grid[(rows - 1) * cols + c] = ' ';
    }
    wm.term_prompt_row = wm.term_prompt_row.saturating_sub(1);
}

fn term_newline(wm: &mut WindowManager) {
    wm.term_col = 0;
    wm.term_row += 1;
    if wm.term_row >= wm.term_rows {
        term_scroll(wm);
        wm.term_row = wm.term_rows - 1;
    }
}

fn term_putc(wm: &mut WindowManager, ch: char) {
    if ch == '\n' {
        term_newline(wm);
        return;
    }
    if wm.term_col >= wm.term_cols {
        term_newline(wm);
    }
    let idx = wm.term_row * wm.term_cols + wm.term_col;
    if idx < wm.term_grid.len() {
        wm.term_grid[idx] = ch;
    }
    wm.term_col += 1;
    if wm.term_col >= wm.term_cols {
        term_newline(wm);
    }
}

fn term_write_str(wm: &mut WindowManager, s: &str) {
    for c in s.chars() {
        term_putc(wm, c);
    }
}

fn term_print_line(wm: &mut WindowManager, line: &str) {
    term_write_str(wm, line);
    term_newline(wm);
}

fn term_prompt(wm: &mut WindowManager) {
    let path = crate::fs::path_of(wm.term_cwd);
    let prompt = alloc::format!("winrus@pc:{}$ ", path);
    wm.term_prompt_row = wm.term_row;
    wm.term_prompt_col = wm.term_col;
    term_write_str(wm, &prompt);
    wm.term_prompt_row = wm.term_row.min(wm.term_rows - 1);
    // prompt_col stays at the column where the prompt started; if the
    // prompt wrapped, recompute from the linear cursor minus its length.
    let prompt_len = prompt.chars().count();
    let total = wm.term_row * wm.term_cols + wm.term_col;
    let start = total.saturating_sub(prompt_len);
    wm.term_prompt_row = start / wm.term_cols;
    wm.term_prompt_col = start % wm.term_cols;
    wm.term_cmd.clear();
    wm.term_caret = 0;
}

fn ensure_term_started(wm: &mut WindowManager) {
    if wm.term_started {
        return;
    }
    wm.term_started = true;
    term_print_line(wm, "WinRus terminal - type 'help'");
    term_prompt(wm);
}

fn term_caret_pos(wm: &WindowManager) -> (usize, usize) {
    let total = wm.term_prompt_row * wm.term_cols + wm.term_prompt_col + wm.term_caret;
    (total / wm.term_cols, total % wm.term_cols)
}

fn draw_term_caret(d: &mut Display, wm: &WindowManager, win: &Window) {
    let (cx, cy, _, _) = win.client_rect();
    let (r, c) = term_caret_pos(wm);
    if r >= wm.term_rows || c >= wm.term_cols {
        return;
    }
    let idx = r * wm.term_cols + c;
    let ch = if idx < wm.term_grid.len() { wm.term_grid[idx] } else { ' ' };
    let bg = if wm.caret_visible { (84, 64, 24) } else { TEXT_BG };
    d.draw_cell_px(
        (cx as usize) + c * CELL_W as usize,
        (cy as usize) + r * CELL_H as usize,
        ch,
        PAPER,
        2,
        Some(bg),
    );
}

fn draw_term_grid(d: &mut Display, wm: &WindowManager, win: &Window) {
    let (cx, cy, _, _) = win.client_rect();
    for r in 0..wm.term_rows {
        for c in 0..wm.term_cols {
            let ch = wm.term_grid[r * wm.term_cols + c];
            d.draw_cell_px(
                (cx as usize) + c * CELL_W as usize,
                (cy as usize) + r * CELL_H as usize,
                ch,
                PAPER,
                2,
                Some(TEXT_BG),
            );
        }
    }
    draw_term_caret(d, wm, win);
}

fn redraw_term_cmdline(d: &mut Display, wm: &mut WindowManager, win: &Window) {
    // Ensure the prompt+cmdline segment fits in the grid (scroll if a
    // very long line pushed past the last row).
    while wm.term_prompt_row + (wm.term_prompt_col + wm.term_cmd.len()) / wm.term_cols >= wm.term_rows {
        term_scroll(wm);
    }
    let (cx, cy, _, _) = win.client_rect();
    let start_idx = wm.term_prompt_row * wm.term_cols + wm.term_prompt_col;
    // Redraw from prompt start to end-of-line of the last segment row.
    let end_total = wm.term_prompt_col + wm.term_cmd.len();
    let last_row = wm.term_prompt_row + end_total / wm.term_cols;
    let last_row = last_row.min(wm.term_rows - 1);
    for r in wm.term_prompt_row..=last_row {
        for c in 0..wm.term_cols {
            if r == wm.term_prompt_row && c < wm.term_prompt_col {
                continue;
            }
            let idx = r * wm.term_cols + c;
            let off = idx.saturating_sub(start_idx);
            let ch = if off < wm.term_cmd.len() {
                wm.term_cmd[off]
            } else if idx < wm.term_grid.len() {
                wm.term_grid[idx]
            } else {
                ' '
            };
            // Cells before the prompt keep the prompt text already in
            // the grid; cells from prompt on show cmdline or cleared.
            let draw_ch = if idx >= start_idx {
                ch
            } else if idx < wm.term_grid.len() {
                wm.term_grid[idx]
            } else {
                ' '
            };
            d.draw_cell_px(
                (cx as usize) + c * CELL_W as usize,
                (cy as usize) + r * CELL_H as usize,
                draw_ch,
                PAPER,
                2,
                Some(TEXT_BG),
            );
        }
    }
    draw_term_caret(d, wm, win);
}

fn term_insert_char(d: &mut Display, wm: &mut WindowManager, ch: char) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Terminal).cloned() else { return };
    let caret = wm.term_caret.min(wm.term_cmd.len());
    wm.term_cmd.insert(caret, ch);
    wm.term_caret = caret + 1;
    redraw_term_cmdline(d, wm, &win);
}

fn term_backspace(d: &mut Display, wm: &mut WindowManager) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Terminal).cloned() else { return };
    if wm.term_caret == 0 {
        return;
    }
    let caret = wm.term_caret.min(wm.term_cmd.len());
    wm.term_cmd.remove(caret - 1);
    wm.term_caret = caret - 1;
    redraw_term_cmdline(d, wm, &win);
}

fn term_delete(d: &mut Display, wm: &mut WindowManager) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Terminal).cloned() else { return };
    if wm.term_caret < wm.term_cmd.len() {
        wm.term_cmd.remove(wm.term_caret);
        redraw_term_cmdline(d, wm, &win);
    }
}

fn exec_command(wm: &mut WindowManager, cmd: &str) -> Vec<String> {
    let mut parts = cmd.splitn(2, ' ');
    let name = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();
    match name {
        "" => Vec::new(),
        "help" => alloc::vec!["Commands: help ls cd cat mkdir rm run fsck disk ip ping get fill echo beep play volume clear reboot shutdown".into()],
        "ip" => {
            if !crate::net::present() {
                alloc::vec!["ip: no network interface".into()]
            } else if crate::net::ensure_ip() {
                let mac = crate::e1000::mac();
                let (ip, mask, gw, dns) = crate::net::addrs();
                let (rx, tx) = crate::net::counters();
                alloc::vec![
                    alloc::format!("ip {} mask {}", crate::net::fmt_ip(ip), crate::net::fmt_ip(mask)),
                    alloc::format!("gateway {} dns {}", crate::net::fmt_ip(gw), crate::net::fmt_ip(dns)),
                    alloc::format!("mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]),
                    alloc::format!("frames: rx {rx}, tx {tx}"),
                ]
            } else {
                let (rx, tx) = crate::net::counters();
                serial_println!("NET: ip has no lease (rx={rx} tx={tx} RDH={})", crate::e1000::rx_rdh());
                alloc::vec![alloc::format!("ip: DHCP failed (rx {rx}, tx {tx})")]
            }
        }
        "ping" => {
            if arg.is_empty() {
                alloc::vec!["usage: ping <ip-or-hostname>".into()]
            } else if !crate::net::present() {
                alloc::vec!["ping: no network interface".into()]
            } else {
                match crate::net::ping(arg) {
                    Some(ms) => alloc::vec![alloc::format!("Reply from {arg}: time={ms}ms")],
                    None => alloc::vec![alloc::format!("ping: no reply from {arg}")],
                }
            }
        }
        "get" => {
            if arg.is_empty() {
                alloc::vec!["usage: get http://host/path".into()]
            } else if !crate::net::present() {
                alloc::vec!["get: no network interface".into()]
            } else {
                match crate::net::http_get(arg) {
                    Ok(resp) => {
                        let text = String::from_utf8_lossy(&resp.body).into_owned();
                        let mut lines: Vec<String> = alloc::vec![alloc::format!("HTTP {}", resp.status)];
                        for l in text.lines().take(40) {
                            lines.push(l.to_string());
                        }
                        lines
                    }
                    Err(e) => alloc::vec![alloc::format!("get: {e}")],
                }
            }
        }
        "fsck" => {
            let (p, f, e) = crate::fs::run_fsck();
            if p == u32::MAX {
                alloc::vec!["fsck: no disk mounted".into()]
            } else {
                alloc::vec![alloc::format!("fsck: {f} files, {e} extents, {p} problems")]
            }
        }
        "disk" => {
            let (ue, te, us, ts) = crate::fs::stats();
            alloc::vec![alloc::format!(
                "{} FSv{}: {} sectors used of {} ({} free), entries {}/{}",
                crate::fs::disk_kind(), crate::fs::version(), us, ts, ts.saturating_sub(us), ue, te
            )]
        }
        "ls" => {
            let target = if arg.is_empty() {
                wm.term_cwd
            } else {
                match crate::fs::resolve(arg, wm.term_cwd) {
                    Some(i) => i,
                    None => return alloc::vec![alloc::format!("ls: cannot access '{arg}'")],
                }
            };
            if crate::fs::is_dir(target) {
                crate::fs::list(target)
                    .iter()
                    .map(|(idx, n, is_dir, size)| {
                        if *is_dir {
                            alloc::format!("{n}/")
                        } else {
                            let (_, mt) = crate::fs::entry_times(*idx);
                            if mt > 0 {
                                let mut buf = [0u8; 16];
                                let len = crate::rtc::format_unix(&mut buf, mt);
                                let date = String::from_utf8_lossy(&buf[..len]).into_owned();
                                alloc::format!("{n} {size}b {date}")
                            } else {
                                alloc::format!("{n} {size}b")
                            }
                        }
                    })
                    .collect()
            } else {
                alloc::vec![alloc::format!("{} {}b", crate::fs::entry_name(target), crate::fs::entry_size(target))]
            }
        }
        "cd" => {
            if arg.is_empty() {
                wm.term_cwd = 0;
                Vec::new()
            } else {
                match crate::fs::resolve(arg, wm.term_cwd) {
                    Some(i) if crate::fs::is_dir(i) => {
                        wm.term_cwd = i;
                        Vec::new()
                    }
                    Some(_) => alloc::vec!["cd: not a directory".into()],
                    None => alloc::vec![alloc::format!("cd: no such directory: {arg}")],
                }
            }
        }
        "cat" => {
            if arg.is_empty() {
                return alloc::vec!["cat: missing operand".into()];
            }
            match crate::fs::resolve(arg, wm.term_cwd) {
                Some(i) => {
                    if crate::fs::is_dir(i) {
                        alloc::vec!["cat: is a directory".into()]
                    } else {
                        let mut buf: Vec<u8> = Vec::new();
                        match crate::fs::read_file(i, &mut buf) {
                            Ok(()) => {
                                if buf.len() > 65536 {
                                    alloc::vec!["cat: file too large".into()]
                                } else {
                                    let s = String::from_utf8_lossy(&buf).into_owned();
                                    let mut lines: Vec<String> = s.lines().map(|l| l.to_string()).collect();
                                    if lines.is_empty() {
                                        lines.push(String::new());
                                    }
                                    lines
                                }
                            }
                            Err(e) => alloc::vec![alloc::format!("cat: {e}")],
                        }
                    }
                }
                None => alloc::vec![alloc::format!("cat: no such file: {arg}")],
            }
        }
        "mkdir" => {
            if arg.is_empty() {
                alloc::vec!["mkdir: missing operand".into()]
            } else {
                match crate::fs::create(wm.term_cwd, arg, true) {
                    Ok(_) => Vec::new(),
                    Err(e) => alloc::vec![alloc::format!("mkdir: {e}")],
                }
            }
        }
        "rm" => match crate::fs::resolve(arg, wm.term_cwd) {
            Some(i) => match crate::fs::delete(i) {
                Ok(()) => Vec::new(),
                Err(e) => alloc::vec![alloc::format!("rm: {e}")],
            },
            None => alloc::vec![alloc::format!("rm: no such file: {arg}")],
        },
        "run" => {
            if arg.is_empty() {
                alloc::vec!["usage: run <hello|echo|iotest|apitest|clock|snake|viewer|/path/to/elf>".into()]
            } else {
                let r = if matches!(arg, "hello" | "echo" | "iotest" | "apitest" | "clock" | "snake" | "viewer" | "sound") {
                    crate::process::spawn_embedded(arg)
                } else {
                    crate::process::spawn_from_file(arg)
                };
                match r {
                    Ok(pid) => alloc::vec![alloc::format!("started '{arg}' as pid {pid}")],
                    Err(e) => alloc::vec![alloc::format!("run: {e}")],
                }
            }
        }
        "fill" => {
            // fill <name> <sectors> [char]: create/overwrite a file of
            // `sectors` 512-byte blocks filled with `char` (default x).
            let mut it = arg.splitn(3, ' ');
            let fname = it.next().unwrap_or("");
            let sectors: usize = it.next().unwrap_or("").trim().parse().unwrap_or(0);
            let ch = it.next().and_then(|s| s.trim().chars().next()).unwrap_or('x');
            if fname.is_empty() || sectors == 0 || sectors > 4096 {
                alloc::vec!["usage: fill <name> <sectors 1..4096> [char]".into()]
            } else {
                let idx = match crate::fs::resolve(fname, wm.term_cwd) {
                    Some(i) if !crate::fs::is_dir(i) => Ok(i),
                    Some(_) => Err("is a directory"),
                    None => crate::fs::create(wm.term_cwd, fname, false),
                };
                match idx {
                    Ok(i) => {
                        let data = alloc::vec![ch as u8; sectors * 512];
                        match crate::fs::write_file(i, &data) {
                            Ok(()) => alloc::vec![alloc::format!("wrote {fname} ({} bytes)", data.len())],
                            Err(e) => alloc::vec![alloc::format!("fill: {e}")],
                        }
                    }
                    Err(e) => alloc::vec![alloc::format!("fill: {e}")],
                }
            }
        }
        "echo" => alloc::vec![arg.to_string()],
        "beep" => {
            let mut it = arg.split_whitespace();
            let f: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(440);
            let ms: u32 = it.next().and_then(|x| x.parse().ok()).unwrap_or(300);
            let n = crate::ac97::beep(f, ms);
            alloc::vec![alloc::format!("beep {f} Hz {ms} ms -> {n} PCM bytes")]
        }
        "play" => {
            if arg.trim().is_empty() {
                alloc::vec!["usage: play <file.wav>".into()]
            } else {
                let n = crate::ac97::play_wav(arg.trim());
                alloc::vec![alloc::format!("play {} -> {n} PCM bytes", arg.trim())]
            }
        }
        "volume" => {
            if let Ok(v) = arg.trim().parse::<u32>() {
                crate::ac97::set_volume_persisted(v.min(100));
            }
            alloc::vec![alloc::format!("volume {}%", crate::ac97::volume())]
        }
        // Debug hook: exercises the Stage 16.5 panic crash screen.
        "panic" => panic!("deliberate panic from terminal (crash-screen test)"),
        "clear" | "reboot" | "shutdown" => Vec::new(), // handled by caller
        other => alloc::vec![alloc::format!("unknown command: {other} (try 'help')")],
    }
}

/// Enter pressed in the Terminal (IRQ context): echo handling and
/// instant commands (clear/reboot/shutdown) run now; everything else
/// is queued for the main loop (service_pending), so network/file
/// waits never block inside the keyboard IRQ.
fn term_execute_enter(d: &mut Display, wm: &mut WindowManager) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Terminal).cloned() else { return };
    let was = d.hide_cursor();
    term_newline(wm);
    let cmd: String = wm.term_cmd.iter().collect();
    serial_println!("TERM$ {}", cmd);
    let trimmed = cmd.trim().to_string();
    if !trimmed.is_empty() {
        wm.term_history.push(trimmed.clone());
    }
    wm.term_hist_idx = None;
    wm.term_cmd.clear();
    wm.term_caret = 0;
    if trimmed == "clear" {
        for c in wm.term_grid.iter_mut() {
            *c = ' ';
        }
        wm.term_col = 0;
        wm.term_row = 0;
    } else if trimmed == "reboot" {
        d.show_cursor(was);
        d.present();
        do_restart();
    } else if trimmed == "shutdown" {
        d.show_cursor(was);
        d.present();
        do_shutdown();
    } else if !trimmed.is_empty() {
        wm.term_pending.push(trimmed);
    }
    term_prompt(wm);
    draw_term_grid(d, wm, &win);
    d.show_cursor(was);
    d.present();
}

/// Run one queued terminal command (main-loop context).
fn term_exec_queued(d: &mut Display, wm: &mut WindowManager, trimmed: &str) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Terminal).cloned() else { return };
    let was = d.hide_cursor();
    let outs = exec_command(wm, trimmed);
    for line in &outs {
        serial_println!("TERM-OUT {}", line);
        term_print_line(wm, line);
    }
    term_prompt(wm);
    draw_term_grid(d, wm, &win);
    d.show_cursor(was);
    d.present();
}

/// Drain deferred terminal commands and browser loads. Called from
/// the main loop (directly and via network waits); the reentrancy
/// guard keeps nested calls (from a pump inside an exec) from
/// draining recursively - the outer drain picks the work up.
pub fn service_pending() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        if wm.in_service_pending {
            return;
        }
        wm.in_service_pending = true;
        while !wm.term_pending.is_empty() {
            let cmd = wm.term_pending.remove(0);
            term_exec_queued(d, wm, &cmd);
        }
        if let Some(url) = wm.browser_pending.take() {
            browser_load(wm, &url);
            compose(d, wm);
        }
        wm.in_service_pending = false;
    });
}

// ------------------------------------------------------------ explorer logic

fn explorer_open_selected(d: &mut Display, wm: &mut WindowManager) {
    let _ = d;
    let Some(sel) = wm.explorer_sel else {
        wm.explorer_msg = alloc::string::String::from("Nothing selected");
        return;
    };
    if crate::fs::is_dir(sel) {
        explorer_navigate(wm, sel);
    } else {
        let n = wm.explorer_multi.len();
        if crate::fs::entry_name(sel).ends_with(".rgb565") {
            open_image_viewer(wm, sel);
        } else if crate::fs::entry_name(sel).ends_with(".elf") {
            match crate::process::spawn_from_file(&crate::fs::path_of(sel)) {
                Ok(pid) => wm.explorer_msg = alloc::format!("Started as pid {pid}"),
                Err(e) => wm.explorer_msg = alloc::string::String::from(e),
            }
        } else {
            open_notepad_file(wm, sel);
        }
        if n > 1 {
            wm.explorer_msg = alloc::format!("Opened first of {n} selected items");
        }
    }
}

fn explorer_entry_click(d: &mut Display, wm: &mut WindowManager, eidx: usize, entries: &[(usize, String, bool, u32)]) {
    let _ = d;
    let now = wm.packet_count;
    let dbl = wm
        .last_list_click
        .map(|(li, lt)| li == eidx && now.wrapping_sub(lt) <= 800)
        .unwrap_or(false);
    wm.last_list_click = Some((eidx, now));
    wm.confirm_delete = None;
    wm.confirm_empty = false;
    if wm.mods_shift {
        let order: Vec<usize> = entries.iter().map(|e| e.0).collect();
        let anchor = wm.explorer_sel.unwrap_or(eidx);
        let a_pos = order.iter().position(|&i| i == anchor).unwrap_or(0);
        let b_pos = order.iter().position(|&i| i == eidx).unwrap_or(0);
        let (lo, hi) = (a_pos.min(b_pos), a_pos.max(b_pos));
        wm.explorer_multi = order[lo..=hi].to_vec();
        wm.explorer_sel = Some(eidx);
        serial_println!("WM explorer range-select {}", wm.explorer_multi.len());
    } else if wm.mods_ctrl {
        if wm.explorer_multi.contains(&eidx) {
            wm.explorer_multi.retain(|&i| i != eidx);
        } else {
            wm.explorer_multi.push(eidx);
        }
        wm.explorer_sel = Some(eidx);
        serial_println!("WM explorer multi-select {}", wm.explorer_multi.len());
    } else {
        select_single(wm, eidx);
        if dbl {
            if crate::fs::is_dir(eidx) {
                explorer_navigate(wm, eidx);
            } else if crate::fs::entry_name(eidx).ends_with(".rgb565") {
                open_image_viewer(wm, eidx);
            } else if crate::fs::entry_name(eidx).ends_with(".elf") {
                match crate::process::spawn_from_file(&crate::fs::path_of(eidx)) {
                    Ok(pid) => wm.explorer_msg = alloc::format!("Started as pid {pid}"),
                    Err(e) => wm.explorer_msg = alloc::string::String::from(e),
                }
            } else {
                open_notepad_file(wm, eidx);
            }
        }
    }
}

fn explorer_toolbar_click(d: &mut Display, wm: &mut WindowManager, btn: ExpBtn) {
    let in_trash = explorer_in_trash(wm);
    match btn {
        ExpBtn::Open => explorer_open_selected(d, wm),
        ExpBtn::NewFolder | ExpBtn::NewFile => {
            if in_trash {
                wm.explorer_msg = alloc::string::String::from("Cannot create items in the Recycle Bin");
            } else {
                wm.explorer_prompt = Some(if btn == ExpBtn::NewFolder {
                    PromptKind::NewFolder
                } else {
                    PromptKind::NewFile
                });
                wm.prompt_buf.clear();
                wm.confirm_delete = None;
                wm.confirm_empty = false;
            }
        }
        ExpBtn::Rename => {
            let targets = explorer_targets(wm);
            if targets.len() == 1 {
                wm.explorer_prompt = Some(PromptKind::Rename(targets[0]));
                wm.prompt_buf.clear();
                wm.confirm_delete = None;
                wm.confirm_empty = false;
            } else if targets.is_empty() {
                wm.explorer_msg = alloc::string::String::from("Nothing selected");
            } else {
                wm.explorer_msg = alloc::string::String::from("Select exactly one item to rename");
            }
        }
        ExpBtn::Delete => {
            let targets = explorer_targets(wm);
            if targets.is_empty() {
                wm.explorer_msg = alloc::string::String::from("Nothing selected");
            } else if wm.confirm_delete == wm.explorer_sel && wm.explorer_sel.is_some() {
                let mut ok = 0usize;
                let mut first_err = "";
                for t in &targets {
                    let r = if in_trash {
                        crate::fs::delete_permanent(*t)
                    } else {
                        crate::fs::trash(*t)
                    };
                    match r {
                        Ok(()) => ok += 1,
                        Err(e) => {
                            if first_err.is_empty() {
                                first_err = e;
                            }
                        }
                    }
                }
                serial_println!(
                    "WM explorer-delete {ok} items ({})",
                    if in_trash { "permanent" } else { "trashed" }
                );
                wm.explorer_msg = if ok == targets.len() {
                    if in_trash {
                        alloc::format!("Deleted {ok} item(s) permanently")
                    } else {
                        alloc::format!("Moved {ok} item(s) to Recycle Bin")
                    }
                } else if ok > 0 {
                    alloc::format!("Deleted {ok}/{} items ({first_err})", targets.len())
                } else {
                    alloc::string::String::from(first_err)
                };
                wm.explorer_sel = None;
                wm.explorer_multi.clear();
                wm.confirm_delete = None;
            } else {
                wm.confirm_delete = wm.explorer_sel;
                wm.confirm_empty = false;
                wm.explorer_msg = alloc::format!(
                    "Delete {} item(s)? Click Delete again to confirm.",
                    targets.len()
                );
            }
        }
        ExpBtn::Copy | ExpBtn::Cut => {
            let targets = explorer_targets(wm);
            if targets.is_empty() {
                wm.explorer_msg = alloc::string::String::from("Nothing selected");
            } else if btn == ExpBtn::Cut && in_trash {
                wm.explorer_msg = alloc::string::String::from("Use Restore in the Recycle Bin");
            } else {
                let n = targets.len();
                wm.clipboard = targets;
                wm.clipboard_cut = btn == ExpBtn::Cut;
                wm.explorer_msg = alloc::format!(
                    "{} {n} item(s)",
                    if wm.clipboard_cut { "Cut" } else { "Copied" }
                );
                serial_println!(
                    "WM explorer {} {n}",
                    if wm.clipboard_cut { "cut" } else { "copy" }
                );
            }
        }
        ExpBtn::Paste => {
            if in_trash {
                wm.explorer_msg = alloc::string::String::from("Cannot paste into the Recycle Bin");
            } else if wm.clipboard.is_empty() {
                wm.explorer_msg = alloc::string::String::from("Clipboard is empty");
            } else {
                let items = wm.clipboard.clone();
                let cut = wm.clipboard_cut;
                let mut ok = 0usize;
                let mut first_err = "";
                for t in &items {
                    let r = if cut {
                        crate::fs::move_entry(*t, wm.explorer_dir).map(|_| ())
                    } else {
                        crate::fs::copy_entry(*t, wm.explorer_dir).map(|_| ())
                    };
                    match r {
                        Ok(()) => ok += 1,
                        Err(e) => {
                            if first_err.is_empty() {
                                first_err = e;
                            }
                        }
                    }
                }
                serial_println!(
                    "WM explorer paste {ok} of {} ({})",
                    items.len(),
                    if cut { "cut" } else { "copy" }
                );
                wm.explorer_msg = if ok == items.len() {
                    alloc::format!("Pasted {ok} item(s)")
                } else if ok > 0 {
                    alloc::format!("Pasted {ok}/{} items ({first_err})", items.len())
                } else {
                    alloc::string::String::from(first_err)
                };
                if cut {
                    wm.clipboard.clear();
                    wm.clipboard_cut = false;
                }
                wm.explorer_multi.clear();
                wm.explorer_sel = None;
            }
        }
        ExpBtn::View => {
            wm.explorer_view_icons = !wm.explorer_view_icons;
            serial_println!(
                "WM explorer view {}",
                if wm.explorer_view_icons { "icons" } else { "list" }
            );
        }
        ExpBtn::Restore => {
            let targets = explorer_targets(wm);
            if targets.is_empty() {
                wm.explorer_msg = alloc::string::String::from("Nothing selected");
            } else {
                let mut ok = 0usize;
                let mut first_err = "";
                for t in &targets {
                    match crate::fs::restore(*t) {
                        Ok(()) => ok += 1,
                        Err(e) => {
                            if first_err.is_empty() {
                                first_err = e;
                            }
                        }
                    }
                }
                serial_println!("WM explorer restore {ok} of {}", targets.len());
                wm.explorer_msg = if ok == targets.len() {
                    alloc::format!("Restored {ok} item(s)")
                } else if ok > 0 {
                    alloc::format!("Restored {ok}/{} items ({first_err})", targets.len())
                } else {
                    alloc::string::String::from(first_err)
                };
                wm.explorer_sel = None;
                wm.explorer_multi.clear();
            }
        }
        ExpBtn::Empty => {
            if wm.confirm_empty {
                match crate::fs::empty_trash() {
                    Ok(n) => {
                        serial_println!("WM explorer empty-trash {n}");
                        wm.explorer_msg = alloc::format!("Recycle Bin emptied ({n} items)");
                    }
                    Err(e) => wm.explorer_msg = alloc::string::String::from(e),
                }
                wm.confirm_empty = false;
                wm.explorer_sel = None;
                wm.explorer_multi.clear();
            } else {
                wm.confirm_empty = true;
                wm.confirm_delete = None;
            }
        }
    }
    let _ = d;
}

fn explorer_client_click(d: &mut Display, wm: &mut WindowManager, _win_id: u32, x: i32, y: i32) {
    let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Explorer).cloned() else { return };
    let (cx, _cy, cw, _ch) = win.client_rect();
    // Sidebar navigation.
    let (home_r, recycle_r, folder_rows) = sidebar_layout(wm, &win);
    if in_rect(x, y, home_r) {
        explorer_navigate(wm, 0);
        compose(d, wm);
        return;
    }
    if in_rect(x, y, recycle_r) {
        match crate::fs::ensure_recycle_dir() {
            Ok(b) => explorer_navigate(wm, b),
            Err(e) => wm.explorer_msg = alloc::string::String::from(e),
        }
        compose(d, wm);
        return;
    }
    for (dir_idx, r) in folder_rows.iter() {
        if in_rect(x, y, *r) {
            let dest = match dir_idx {
                None => crate::fs::parent_of(wm.explorer_dir),
                Some(i) => *i,
            };
            explorer_navigate(wm, dest);
            compose(d, wm);
            return;
        }
    }
    // Toolbar buttons.
    for (bx, by, bw, bh, btn, _label) in explorer_buttons(wm, &win) {
        if in_rect(x, y, (bx, by, bw, bh)) {
            explorer_toolbar_click(d, wm, btn);
            compose(d, wm);
            return;
        }
    }
    // Entries (details rows or icon tiles).
    let top = explorer_list_top(&win);
    let main_x = cx + EXP_MAIN_X_OFF;
    let main_w = (cw - EXP_MAIN_X_OFF - 8).max(0);
    if x >= main_x && y >= top {
        let entries = explorer_entries(wm);
        let hit: Option<usize> = if wm.explorer_view_icons {
            let cols = (main_w / 88).max(1) as usize;
            let col = ((x - main_x) / 88).max(0) as usize;
            let row = ((y - top) / 92).max(0) as usize;
            entries.get(row * cols + col).map(|e| e.0)
        } else {
            let vi = ((y - top) / 22).max(0) as usize;
            entries.get(wm.explorer_scroll + vi).map(|e| e.0)
        };
        match hit {
            Some(eidx) => explorer_entry_click(d, wm, eidx, &entries),
            None => {
                wm.explorer_sel = None;
                wm.explorer_multi.clear();
                wm.confirm_delete = None;
            }
        }
    }
    compose(d, wm);
}

fn explorer_prompt_confirm(d: &mut Display, wm: &mut WindowManager) {
    let Some(kind) = wm.explorer_prompt.take() else { return };
    let name: String = wm.prompt_buf.iter().collect();
    wm.prompt_buf.clear();
    match kind {
        PromptKind::NewFolder => match crate::fs::create(wm.explorer_dir, &name, true) {
            Ok(idx) => {
                wm.explorer_msg = alloc::format!("Created folder {name}");
                select_single(wm, idx);
            }
            Err(e) => wm.explorer_msg = alloc::string::String::from(e),
        },
        PromptKind::NewFile => match crate::fs::create(wm.explorer_dir, &name, false) {
            Ok(idx) => {
                wm.explorer_msg = alloc::format!("Created {name}");
                open_notepad_file(wm, idx);
            }
            Err(e) => wm.explorer_msg = alloc::string::String::from(e),
        },
        PromptKind::Rename(idx) => match crate::fs::rename(idx, &name) {
            Ok(()) => wm.explorer_msg = alloc::format!("Renamed to {name}"),
            Err(e) => wm.explorer_msg = alloc::string::String::from(e),
        },
    }
    compose(d, wm);
    let _ = d;
}

/// Once-per-second RTC tick: blink the text caret, redraw taskbar clock
/// (and the Clock window if open). Only those rectangles are presented.
pub fn tick_second() {
    crate::display::with_display(|d| {
        let wm = unsafe { wm_mut() };
        let was = d.hide_cursor();
        wm.tick_count = wm.tick_count.wrapping_add(1);
        wm.caret_visible = !wm.caret_visible;
        // Caret/prompt redraws only when that window is topmost;
        // otherwise the blink would paint over windows above it
        // (e.g. Terminal prompt showing through the Browser).
        let topmost_kind = wm.windows.iter().rev().find(|w| !w.minimized).map(|w| w.kind);
        if topmost_kind == Some(WinKind::Text) {
            if let Some(win) = wm.text_window() {
                if !win.minimized {
                    draw_caret_cell(d, wm, &win);
                }
            }
        }
        if topmost_kind == Some(WinKind::Terminal) {
            if let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Terminal && !w.minimized).cloned() {
                redraw_term_cmdline(d, wm, &win);
            }
        }
        draw_taskbar_clock(d, wm);
        // Periodic full-window redraws obey the same occlusion rule:
        // only the topmost window redraws itself on the tick; buried
        // windows repaint on focus via compose().
        if topmost_kind == Some(WinKind::Clock) {
            if let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::Clock && !w.minimized).cloned() {
                let (cx, cy, cw, ch) = win.client_rect();
                d.fill_rect(cx.max(0) as usize, cy.max(0) as usize, cw.max(0) as usize, ch.max(0) as usize, CLIENT_BG);
                draw_clock_content(d, &win);
            }
        }
        if topmost_kind == Some(WinKind::ControlPanel) {
            if let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::ControlPanel && !w.minimized).cloned() {
                if wm.cp_section == 0 {
                    let (cx, cy, cw, ch) = win.client_rect();
                    d.fill_rect(cx.max(0) as usize, cy.max(0) as usize, cw.max(0) as usize, ch.max(0) as usize, CLIENT_BG);
                    draw_control_panel(d, wm, &win);
                }
            }
        }
        if topmost_kind == Some(WinKind::TaskManager) {
            if let Some(win) = wm.windows.iter().find(|w| w.kind == WinKind::TaskManager && !w.minimized).cloned() {
                let (cx, cy, cw, ch) = win.client_rect();
                d.fill_rect(cx.max(0) as usize, cy.max(0) as usize, cw.max(0) as usize, ch.max(0) as usize, CLIENT_BG);
                draw_task_manager(d, wm, &win);
            }
        }
        d.present();
        d.show_cursor(was);
        d.present();
    });
}
