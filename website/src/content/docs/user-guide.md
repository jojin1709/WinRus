---
title: User guide
description: The WinRus desktop, Start menu, Files, apps, shortcuts, accounts and user programs.
---

## The desktop

- **Windows** drag by their title bars, resize from the right and
  bottom edges, and snap: drag to the left/right edge for halves,
  to the top edge to maximize. Drag a snapped window away from the
  edge to restore it.
- **Desktop icons** — single-click selects, double-click opens,
  drag to rearrange (for the session).
- **Right-click the desktop** for a menu: Open Files, Open
  Terminal, wallpaper colour theme, About.
- **Taskbar** — Start button (left), one button per window, tray
  (disk state, open-window count, hardware clock) at the right,
  and a **Show desktop** strip at the far-right edge: click to
  minimize everything, click again to restore.
- **Alt+Tab** — hold Alt and tap Tab to cycle windows; release Alt
  to jump. The switcher strip shows while Alt is held.

## Start menu

Two columns: **Pinned** apps on the left (Text Window, Terminal,
Files, About, Clock, Control Panel, Task Manager, Calculator,
Paint, Minesweeper) and **Places / System** on the right (Files,
About, Restart, Shut Down). Type in the **search box** to filter
the pinned list live — Enter opens the first match, Esc closes.

Clicking the tray clock opens a **calendar** for the current month
(from the hardware RTC, IST) with today highlighted.

## Files (Explorer)

- Sidebar: **Home** (root), **Recycle Bin** with item count,
  folders in the current path, and a disk-usage summary.
- Toolbar: Open, Folder, File, Rename, Delete — plus Copy, Paste,
  Cut and a list/icon **View** toggle.
- **Multi-select**: Ctrl+click toggles items, Shift+click selects
  a range, Ctrl+A selects all.
- **Delete** moves items to the Recycle Bin (with a confirming
  second click). Inside the bin, **Restore** puts items back where
  they came from and **Empty** deletes them permanently — both
  survive reboots.
- Double-click `.rgb565` files to open them in the Image Viewer;
  double-click `.elf` files to run them as user programs.

## Apps

- **Text Window** — type here; Backspace and Enter work, long lines
  wrap at word boundaries.
- **Terminal** — `help`, `ls`, `cd`, `mkdir`, `cat`, `rm`, `echo`,
  `clear`, `reboot`, `shutdown`, and `run`:
  `run hello` and `run echo` start the example Ring-3 programs;
  `run /apps/hello.elf` runs the on-disk copies. User programs get
  their own windows; closing the window ends the program, and an
  `exited (code)` line is reported back in the Terminal.
- **Notepad** — opens files from Explorer; Ctrl+S saves. Files over
  64 KiB open read-only with a notice.
- **Calculator** — buttons or keyboard (digits, `+ - * /`, Enter
  for equals, Backspace deletes, C clears all).
- **Paint** — palette + eraser, freehand drawing with the mouse,
  Clear, and Save to `/drawing.rgb565`.
- **Image Viewer** — opens Paint files fitted to the window.
- **Minesweeper** — left-click reveals (first click is always
  safe), right-click flags, New Game restarts.
- **Clock** — big hardware-clock readout (RTC, IST).
- **Control Panel** — Date & Time; Display (resolution + wallpaper
  themes — saved to disk, survive reboots); System (RAM frames,
  heap, uptime); Account (create/change the login password).
- **Task Manager** — every open window with Focus / Minimize /
  Close actions, plus memory stats.

## Accounts and sign-in

With no account set, WinRus boots straight to the desktop. Create
one in **Control Panel → Account** (user name + password, minimum
4 characters) and the next boot shows a sign-in screen. Passwords
are stored only as a salted, iterated SHA-256 hash — never in
plain text. Wrong passwords are rejected with a message. Forgot
yours? The sign-in screen's **Reset account** deletes the account
file (two-click confirm) — an owner-recovery path for a
single-user personal OS, not enterprise security.

## Shortcuts

| Keys | Action |
|---|---|
| Alt+Tab | Cycle windows (release Alt to switch) |
| Ctrl+A (in Files) | Select all items |
| Ctrl+click / Shift+click (in Files) | Toggle / range multi-select |
| Ctrl+S (in Notepad) | Save file |
| Esc | Close Start menu / calendar / context menu |
| Enter (in Start menu search) | Open first match |
