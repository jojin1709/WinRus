<p align="center"><img src="assets/branding/winrus-icon.png" width="128" alt="WinRus icon"></p>
<h1 align="center">WinRus</h1>
<p align="center"><strong>A hobby x86_64 operating system in Rust</strong><br>A glassy desktop, window manager and persistent filesystem — booting in QEMU.</p>
<p align="center">Developer: JOJIN JOHN (<a href="https://github.com/jojin1709">github.com/jojin1709</a>)</p>
<p align="center"><img src="assets/branding/milestone-badge.svg" alt="Milestone 6 complete"> <img src="assets/branding/platform-badge.svg" alt="Windows x64, QEMU tested"> <img src="assets/branding/stack-badge.svg" alt="Rust, x86_64, BIOS boot"></p>

WinRus is an operating system written from scratch in Rust — a new OS, not a rewrite of Microsoft's Windows. It boots via a Rust bootloader into a double-buffered framebuffer desktop with movable, resizable windows, a glass taskbar and start menu, and a small persistent filesystem on its own virtual disk. The kernel, drivers, window manager and applications are original Rust code (inline assembly only for CPU port I/O and `hlt`). The look borrows only the general idea of a Windows 7-era glass desktop; every colour, icon, logo and pixel of artwork is original.

> **Still in development:** WinRus is a hobby project, tested only in QEMU on Windows. It is not a finished product, it has bugs and limitations (see [Known limitations](#known-limitations)), and behaviour on real hardware is untested. Please keep that in mind when trying it.

Please search existing [issues](https://github.com/jojin1709/WinRus/issues) before opening a new one, and add useful details to an existing report when it matches your problem instead of posting duplicates. This project is developed in spare time: please give it room to be investigated, tested and improved, and keep reports clear and respectful.

[Features](#features) · [Screenshots](#screenshots) · [Getting started](#getting-started) · [How it works](#how-it-works) · [FAQ](#faq) · [Roadmap](#roadmap) · [Building from source](#building-from-source)

## See it running

![WinRus desktop with the Clock window open and the taskbar clock](assets/screenshots/desktop.png)

### Terminal on the persistent disk

![Terminal after a reboot, reading a saved file back with cat](assets/screenshots/terminal.png)

## Features

- **Window manager** — drag, resize, minimize, maximize/restore and close windows; clicking raises a window to the front. Glass-like translucent title bars and taskbar in an original indigo/teal/amber theme.
- **Two-column Start menu** — pinned apps (Text, Terminal, Files, About, Clock) on the left with a live search box that filters as you type (Enter opens the first match), places/system entries on the right, a system tray (disk state, open-window count, hardware clock) with a calendar popup, and a Show-desktop strip that minimizes/restores all windows.
- **Desktop interactions** — right-click menu (Open Files / Terminal, wallpaper colour theme, About), single-click to select and double-click to open desktop icons, draggable icons, Aero-style edge snapping (top maximizes, sides halve, drag away unsnaps), and a working Alt+Tab window switcher.
- **Control Panel & Task Manager** — Date & Time (hardware RTC, IST), Display (logical/real resolution + wallpaper theme picker), and System (RAM frames, heap, uptime) sections; the wallpaper theme (Original/Dusk/Emerald/Sunset) is saved to `/.config/theme.cfg` and survives reboots. Task Manager lists open windows with working Focus/Minimize/Close row actions and live memory stats.
- **Calculator, Paint, Image Viewer, Minesweeper** — a working decimal calculator (keyboard + buttons), a Paint canvas (palette, freehand strokes, saves `WINPAINT1` RGB565 files to disk), an Image Viewer that opens those files from Explorer, and a playable Minesweeper (9×9/10, first-click-safe, right-click flags).
- **Login screen (optional account)** — create a user in Control Panel → Account; the password is stored only as a salted, 1000-round SHA-256 hash in `/.config/user.cfg` (own in-kernel SHA-256). With an account set, boot shows a sign-in screen (wrong passwords rejected); without one, the desktop opens directly. Forgotten password: the login screen's reset deletes the account file for the machine's owner.
- **User mode & scheduler** — real Ring-3 processes with separate page tables (ELF loader, `int 0x80` syscalls: write/open/read/close/exit/yield/getpid), each hosted in its own window, preemptively scheduled by a 100 Hz PIT tick round-robin. A crashed user program is reported and terminated without taking the OS down. Try it: Terminal → `run hello` / `run echo` (embedded examples; echo crashes on purpose to prove isolation).
- **Taskbar and start menu** — start button with a working menu (Text window, Terminal, Files, About, Clock, Restart, Shut Down), one button per open window, and a live clock read from the hardware clock, shown in India Standard Time (UTC+05:30).
- **Real Restart and Shut Down** — Restart pulses the keyboard-controller reset; Shut Down requests ACPI S5 power-off (with a QEMU debug-exit fallback). Both were verified end-to-end in QEMU.
- **Persistent filesystem** — WinRusFS on a separate virtual disk (`winrus-disk.img`): folders, create/rename, copy/cut/paste, multi-select (Ctrl/Shift-click, Ctrl+A), and a working **Recycle Bin** (delete moves items to `/.recycle` with their original location recorded; Restore and Empty Bin really work, across reboots). Files survive Restarts, shutdowns and rebuilds. Explorer has a sidebar (Home, Recycle Bin, current folders, disk-usage summary) and list/icon views.
- **File explorer** — path bar, entry list, Open / New Folder / New File / Rename / Delete, double-click to open, arrow-key scrolling.
- **Notepad** — open, edit and save files (Save button or Ctrl+S), with caret and arrow-key navigation.
- **Terminal** — `help`, `ls`, `cd`, `cat`, `mkdir`, `rm`, `echo`, `clear`, `reboot`, `shutdown`, with command history. Explorer, Notepad and Terminal all see the same files.
- **Solid kernel basics** — full IDT with double-fault handling on a dedicated IST stack (exceptions report and halt, never silently reboot), frame allocator from the bootloader memory map, paged kernel heap with working `Box`/`Vec`/`String`, and boot-time memory self-tests.
- **Double-buffered graphics** — rectangles, gradients, lines, discs, alpha blending, transparent-background text and sprites, presented by copying only the dirty rectangle.
- **Smooth TrueType text** — Noto Sans for the UI and JetBrains Mono for console grids, rasterized once and cached; glass blur under title bars/taskbar/start menu (sampled from a blurred wallpaper cache), rounded window corners, and hover highlights on buttons and menu items.
- **Sharp native display** — the QEMU window renders the guest 1:1 physical pixels (the runner installs a PerMonitorV2 DPI manifest next to QEMU so Windows does not bitmap-upscale it on scaled displays). Default mode is BIOS 1280x720 (measured below); the wallpaper is embedded in full 24-bit colour at exactly that size and stretched over the whole framebuffer with no strips. Dragging windows coalesces redraws to cut lag.

## Getting started

### Requirements

- Windows 10 or Windows 11 on x64 (the development and test environment).
- [Rust via rustup](https://www.rust-lang.org/tools/install). No Visual Studio C++ build tools are needed: this project pins the `nightly-x86_64-pc-windows-gnu` toolchain plus the `x86_64-unknown-none` and `x86_64-unknown-uefi` targets in `rust-toolchain.toml`, and rustup installs them automatically on the first cargo command in the project folder.
- QEMU (`qemu-system-x86_64`):

  ```bat
  winget install -e --id SoftwareFreedomConservancy.QEMU
  ```

  The host runner looks for QEMU in `C:\Program Files\qemu`, on `PATH`, in a project-local `tools\qemu` folder, or at the path set in the `QEMU_BIN` environment variable.

### Installation

1. Clone this repository and open the project folder in a terminal.
2. Run `cargo run` (see [Building from source](#building-from-source)). On the first run the runner creates a blank 16 MiB `winrus-disk.img` next to the project — that file is your virtual hard disk. The kernel formats it on first boot; deleting the file later resets the filesystem to empty.
3. Use the desktop: type in the Text window, open **Files** to browse or create files, edit with **Notepad**, and drive everything from the **Terminal** or the Start menu.

## Screenshots

**Desktop with Clock window**

![WinRus desktop with the Clock window open](assets/screenshots/desktop.png)

**Terminal after a reboot, reading a saved file from disk**

![Terminal showing cat and ls output after a reboot](assets/screenshots/terminal.png)

## Performance

Example measurements from the development PC (QEMU, BIOS boot, WHPX, optimized build). These are observations from the test runs, not guarantees; timings vary by machine and load.

| Measurement | Result |
| --- | --- |
| Boot to desktop ready (serial `READY`, spawn to ready, BIOS + WHPX) | 5.7 seconds measured in `test7` (quality pass, this PC; varies 5–10s with load). Note: UEFI+WHPX warm reset currently hangs inside OVMF, so the runner defaults to BIOS boot (`QEMU_BOOT=uefi` selects UEFI at 1600x900 via EDID; `QEMU_ACCEL` overrides the accelerator) |
| Memory self-tests at boot (alloc/free/reuse, 10,000-element `Vec`) | Complete during boot, before `READY` |
| Display | 1280x720 (BIOS default; 1600x900 on UEFI via EDID, 1920x1080 also selectable there — both overflow or break Restart on the dev PC, see ROADMAP quality pass), kernel logical cap 1920x1080, dirty-rectangle presents, native-size SDL window with DPI manifest |

## How it works

WinRus uses the rust-osdev `bootloader` crate to load the kernel ELF and hand it a `BootInfo` block (memory map, framebuffer, physical-memory offset). The kernel then enables its own paging structures, heap, display, PIC/APIC-free interrupt stack (8259 PIC, PS/2 devices, CMOS RTC), window manager and filesystem, and idles with `hlt` between interrupts.

```text
QEMU (BIOS firmware)
        ↓
bootloader crate (loads kernel ELF, provides BootInfo)
        ↓
WinRus kernel (GDT/IDT, frame allocator, heap, display, WM, drivers)
        ↓
Desktop: windows + taskbar + apps (Files / Notepad / Terminal)
        ↓
WinRusFS on winrus-disk.img (separate virtual disk, persists)
```

Storage layout: the boot image is the primary IDE master; `winrus-disk.img` is the primary IDE slave. WinRusFS keeps a superblock in sector 0, a 128-entry directory table in sectors 1–16 (entry 0 is `/`), and file data in contiguous extents from sector 32.

## Project structure

- `kernel/src/main.rs` — boot sequence and panic handler.
- `kernel/src/display.rs` — double-buffered framebuffer, drawing primitives, cursor, wallpaper.
- `kernel/src/wm.rs` — window manager, taskbar, start menu and all app windows.
- `kernel/src/memory.rs` — frame allocator (BootInfo map) and heap paging.
- `kernel/src/interrupts.rs`, `gdt.rs` — IDT (all exceptions + IRQ1/IRQ8/IRQ12), PIC, GDT/TSS with IST stack.
- `kernel/src/keyboard.rs`, `mouse.rs`, `ps2.rs` — PS/2 keyboard (set 2, Shift/Caps/Ctrl/arrows), mouse packets, 8042 init and LEDs.
- `kernel/src/rtc.rs` — CMOS hardware clock, converted from UTC to IST.
- `kernel/src/ata.rs`, `fs.rs` — IDE PIO driver and WinRusFS.
- `kernel/src/serial.rs` — COM1 serial logging.
- `src/main.rs` — host runner: launches QEMU in interactive and automated test modes.
- `build.rs` — creates the bootable BIOS/UEFI disk images at build time.
- `assets/branding/`, `assets/screenshots/` — logo, badges and screenshots used above.

Generated and local-only (never committed): `target/` build output, `tools/` local QEMU copy and helpers, `winrus-disk.img` (your virtual disk), `*.log` serial/QEMU logs and `proof*.ppm` screendumps.

## FAQ

### Is WinRus a Windows emulator or a rewrite of Windows?

Neither. WinRus is a new, independent hobby operating system with its own kernel, drivers and applications, written from scratch in Rust. It only borrows the general visual idea of a glass desktop. No Microsoft code or assets are used.

### Will it run on real hardware?

That is untested. WinRus is developed and tested only in QEMU on Windows, using BIOS boot. A UEFI boot image is built but has not been run (the test setup has no OVMF firmware). Treat real-hardware behaviour as unknown.

### Do my files survive a restart?

Yes. Files live in `winrus-disk.img` in the project folder, which the build never overwrites and the runner only creates if missing. They survive Restart, Shut Down and rebuilds. Delete that file to start from an empty disk.

### Why Rust?

Memory safety without garbage collection, a strong type system for low-level code, and a good crate ecosystem for bootloaders and x86_64 types. The kernel is `no_std` Rust with inline assembly only where the CPU requires it (port I/O, `hlt`).

### Is there networking, audio or USB support?

Networking, audio and USB are not implemented. Input is PS/2 keyboard and mouse only.

## Known limitations

- Tested only in QEMU (BIOS boot via SeaBIOS and UEFI boot via OVMF, both on the development PC). The display is capped in-kernel at 1280×800 logical pixels so the QEMU window fits a typical laptop screen; if the firmware offers a larger mode the unused area is filled with the ground colour, and smaller firmware modes are used as-is. The desktop wallpaper is the owner-supplied original artwork in `kernel/assets/wallpaper-1280x800.rgb565` (converted from PNG, cover-cropped).
- Window titles use the regular font weight (no separate bold font file is shipped, to keep boot time down).
- Single-core, single address space: no processes, threads, users or inter-app memory protection yet.
- WinRusFS limits: 128 directory entries total, names up to 23 characters, one contiguous extent per file (heavy delete/recreate churn can report "disk full" before the disk is truly full), no permissions, journaling or timestamps. (Delete in Explorer moves items to the Recycle Bin rather than erasing them; the Terminal's `rm` still erases immediately.) Notepad refuses files over 64 KiB; `cat` refuses files over 64 KiB instead of truncating silently.
- The keyboard layout is US-oriented. Extended keys other than arrows/Delete/Ctrl are logged but not acted on.
- Notepad does not horizontally scroll very long lines (they are clipped at the window edge).
- Desktop icons open on single click; there is no double-click-to-maximize. Right-click intentionally has no menu.
- Shut Down relies on the ACPI PM1a_CNT S5 request with a QEMU debug-exit fallback — verified in QEMU, untested elsewhere.

## Roadmap

The staged plan lives in `ROADMAP.md` (Stages 7–18 with checklists):
two-column start menu with search/tray/calendar, richer desktop
interactions with snapping and Alt+Tab, explorer upgrades with a
Recycle Bin, Control Panel/themes/Task Manager, Calculator/Paint/
Minesweeper/login screen, user mode with processes and a scheduler,
running Rust apps from disk, SATA and a better filesystem, networking
with a text browser, sound, and finally USB/UEFI/installer/real
hardware. Stage 7 (smooth fonts, higher resolution, glass blur,
rounded windows, hover effects) is implemented on the
`stage7-graphics` branch, Stage 8 (two-column Start menu with
search, tray + calendar, Show desktop) on `stage8-start-menu`, and
Stage 9 (right-click menu, icon interactions, snapping, Alt+Tab) on
`stage9-desktop`, Stage 10 (Explorer sidebar/views, copy/paste,
multi-select, Recycle Bin) on `stage10-explorer`, the UI polish on
`stage10-ui-polish`, Stage 11 (Control Panel, persistent themes,
Task Manager) on `stage11-control-panel`, and Stage 12
(Calculator, Paint, Image Viewer, Minesweeper, login screen) on
`stage12-apps-login`, and Stage 13 (user mode, syscalls, separate
address spaces, preemptive scheduler) on `stage13-usermode`, all
pending acceptance; Stages 14–18 are not implemented yet.

## Building from source

```bat
cargo build              :: build kernel + BIOS/UEFI boot images
cargo run                :: boot WinRus in a QEMU window (interactive desktop)
cargo run -- test2       :: typing, mouse, clicks, boot memory tests
cargo run -- test5       :: window drag/resize/min/max/close, start menu, Restart, Shut Down
cargo run -- test6       :: filesystem persistence: mkdir, Explorer + Notepad save, reboot, cat, Shutdown
cargo run -- testfix     :: punctuation keys + cursor-over-text proof
cargo run -- testexc     :: F10 page fault and F11 stack-overflow (double fault) handlers
cargo run -- testwrap    :: word-wrap-at-spaces proof
cargo run -- screenshot  :: headless boot + screendump to proof.ppm
```

Close any other QEMU window using the same boot image before starting another instance (the image file is locked while in use). Kernel serial output goes to `winrus-serial.log` in interactive runs and to the terminal in the headless test modes. There is no `cargo test` suite; verification is done with the QEMU harness modes above plus the kernel's boot-time memory self-tests.

## Acknowledgments

WinRus builds on the Rust operating-systems ecosystem: the rust-osdev `bootloader` and `bootloader_api` crates, the `x86_64` crate, the `font8x8` crate (glyphs originate from the public-domain font8x8), and `linked_list_allocator`. Development and testing use QEMU and the Rust compiler. See `THIRD-PARTY-LICENSES.md` for the full list. Windows and related marks belong to Microsoft Corporation. WinRus is an independent hobby project and is not affiliated with or endorsed by Microsoft, and it contains no Microsoft code or assets.

## License

Copyright (c) 2026 JOJIN JOHN. WinRus is licensed under the **PolyForm Strict License 1.0.0** (see `LICENSE`). In short: you may use the software for noncommercial purposes, but you may not modify it or redistribute it. Third-party crates used by WinRus keep their own licenses — see `THIRD-PARTY-LICENSES.md`.
