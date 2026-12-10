# WinRus

Developer: JOJIN JOHN (github.com/jojin1709)

WinRus is a hobby x86_64 operating system written from scratch in Rust.
It boots in QEMU to a Windows 7-style glass desktop — with original
artwork, colours and logo — and includes a window manager, taskbar with
a hardware-clock, a persistent filesystem on a virtual disk, a file
explorer, a notepad and a terminal. Everything in the kernel, drivers,
GUI and applications is original Rust code (inline assembly only for
CPU port I/O and `hlt`); the only external Rust crates are the
bootloader, architecture types, a bitmap font and a heap allocator
(see `THIRD-PARTY-LICENSES.md`).

WinRus is a hobby project tested only in QEMU. It is not affiliated
with or endorsed by Microsoft. "Windows 7 style" refers only to the
general visual layout (glass title bars and taskbar); no Microsoft
code, icons, wallpapers or logos are used.

![WinRus desktop with an open Clock window and the taskbar](docs/desktop.png)

![WinRus after a reboot: Terminal showing files read back from the persistent disk](docs/screenshot.png)

## Features

What works today (all verified in QEMU by the automated test modes
listed under [Test commands](#test-commands)):

- BIOS boot to a double-buffered framebuffer desktop (dirty-rectangle
  presents, no flicker), original procedural wallpaper and theme.
- Full interrupt handling: GDT/TSS with a dedicated IST stack for
  double faults, a complete IDT where every exception reports to the
  serial log and screen and halts — errors never silently reboot.
- Remapped 8259 PIC; PS/2 keyboard (scancode set 2, Shift, Caps Lock
  with LED packets, Ctrl combos, arrow/Delete/Esc keys) and PS/2 mouse
  (fixed-point sub-pixel movement, click detection).
- Physical frame allocator built from the bootloader memory map and a
  paged 8 MiB kernel heap — `Box`, `Vec` and `String` work, with boot
  self-tests for allocating, freeing and reusing memory.
- Window manager: drag, resize (edges), minimize, maximize/restore,
  close, click-to-raise z-order, focus-based keyboard routing.
- Taskbar with start button, per-window buttons and a live clock read
  from the CMOS hardware clock, shown in India Standard Time
  (UTC+05:30) including correct date rollover after midnight.
- Start menu with working entries: Text window, Terminal, Files,
  About, Clock, Restart (really reboots) and Shut Down (really powers
  off QEMU via ACPI, with a debug-exit fallback).
- Persistent filesystem (WinRusFS) on a separate virtual disk image:
  folders, create/rename/delete (with confirmation), files that survive
  Restart, Shut Down and rebuilds.
- File explorer, Notepad (open/edit/save, Ctrl+S) and a Terminal
  (`help`, `ls`, `cd`, `cat`, `mkdir`, `rm`, `echo`, `clear`,
  `reboot`, `shutdown`) sharing the same files.
- Boot-time memory self-tests and a serial log of kernel, filesystem
  and window-manager events.

## Architecture overview

Boot flow: the `bootloader` crate loads the kernel ELF and jumps to
`kernel_main` with a `BootInfo` (memory map, framebuffer, physical
memory offset). The kernel then, in order: disables interrupts;
initialises serial and the framebuffer; loads GDT/TSS and the IDT;
builds the frame allocator from `Usable` memory regions and maps the
kernel heap; brings up the double-buffered display; remaps the PIC and
initialises the PS/2 controller and RTC; and finally enables
interrupts and idles in `hlt`. Keyboard, mouse and RTC update
interrupts drive all interaction from IRQ handlers.

Main kernel modules (`kernel/src/`):

- `main.rs` — boot sequence and panic handler.
- `memory.rs` — frame allocator (LIFO free list) and heap paging.
- `display.rs` — back/front framebuffer, dirty-rect presents,
  drawing primitives (rectangles, gradients, lines, discs, blends,
  transparent text, sprites), wallpaper cache, mouse cursor.
- `wm.rs` — window manager, taskbar, start menu, desktop icons,
  Text/About/Clock/Explorer/Notepad/Terminal window contents and
  focus-routed input handling.
- `interrupts.rs` — IDT (all exceptions, IRQ1/IRQ8/IRQ12), PIC driver.
- `gdt.rs` — GDT/TSS with the double-fault IST stack.
- `keyboard.rs`, `mouse.rs`, `ps2.rs` — PS/2 input stack.
- `rtc.rs` — CMOS hardware clock (UTC read, converted to IST).
- `ata.rs`, `fs.rs` — IDE PIO disk driver and WinRusFS.
- `serial.rs` — COM1 serial logging.

Storage layout: the boot image is the primary IDE master; the data
disk (`winrus-disk.img`, created on first run) is the primary IDE
slave. WinRusFS layout: sector 0 superblock, sectors 1–16 directory
table (128 entries × 64 bytes, entry 0 is `/`), file data from
sector 32, each file in one contiguous extent.

## Folder structure

```text
Cargo.toml            workspace + host runner crate ("winrus")
build.rs              creates BIOS/UEFI boot images via the bootloader crate
rust-toolchain.toml   pins nightly-x86_64-pc-windows-gnu + kernel targets
src/main.rs           host runner: builds are in build.rs; this launches QEMU and test modes
kernel/               the operating system kernel
  Cargo.toml
  src/main.rs         boot sequence
  src/display.rs      double-buffered framebuffer, primitives, cursor, wallpaper
  src/wm.rs           window manager, taskbar, start menu, apps
  src/memory.rs       frame allocator + heap
  src/interrupts.rs   IDT, PIC, RTC IRQ
  src/gdt.rs          GDT/TSS + IST stack
  src/keyboard.rs     PS/2 keyboard (set 2, Caps/Ctrl/arrows)
  src/mouse.rs        PS/2 mouse packets
  src/ps2.rs          8042 controller init, LEDs
  src/rtc.rs          CMOS clock (UTC -> IST)
  src/ata.rs          IDE PIO sectors
  src/fs.rs           WinRusFS
  src/serial.rs       COM1 logging
docs/                 screenshots used in this README
LICENSE               PolyForm Strict License 1.0.0 (see below)
THIRD-PARTY-LICENSES.md  licences of the Rust crates WinRus uses
```

Generated and local-only (never committed): `target/` (build output),
`tools/` (local QEMU copy and test helpers), `winrus-disk.img` (your
virtual hard disk — delete it to start with an empty filesystem),
`*.log` serial/QEMU logs and `proof*.ppm` screendumps.

## Requirements

- Windows 10/11 (developed and tested on Windows).
- Rust via rustup. The project pins a nightly GNU toolchain plus the
  `x86_64-unknown-none` and `x86_64-unknown-uefi` targets in
  `rust-toolchain.toml`; rustup installs them automatically on the
  first cargo command in this folder. (The GNU host variant is pinned
  deliberately so no Visual Studio C++ build tools are required; if
  you have them, switching the channel to the MSVC nightly variant in
  `rust-toolchain.toml` also works in principle but is untested.)
- QEMU (`qemu-system-x86_64`). Install with:

  ```bat
  winget install -e --id SoftwareFreedomConservancy.QEMU
  ```

  The runner looks for QEMU in `C:\Program Files\qemu`, on `PATH`, in
  a project-local `tools\qemu` folder, or at the path given by the
  `QEMU_BIN` environment variable.

## Build, run and test commands (Windows)

```bat
cargo build              :: build kernel + BIOS/UEFI disk images
cargo run                :: boot WinRus in a QEMU window (interactive desktop)
cargo run -- test2       :: automated proof: typing, mouse, clicks, boot MEMTESTs
cargo run -- test5       :: automated proof: window drag/max/min/close, menu, Clock, Restart, Shutdown
cargo run -- test6       :: automated proof: mkdir, Notepad save, Restart, cat after reboot, Shutdown, disk-image check
cargo run -- testfix     :: punctuation keys + cursor-over-text proof
cargo run -- testexc     :: F10 page fault and F11 stack overflow (double fault) handlers
cargo run -- testwrap    :: word-wrap-at-spaces proof
cargo run -- screenshot  :: headless boot + screendump to proof.ppm
```

Notes:

- Close any other QEMU window using the same boot image before
  starting another instance (the image file is locked while in use).
- On first run the runner creates `winrus-disk.img` (16 MiB blank) in
  the project folder; the kernel formats it on first boot. Deleting
  the file resets the filesystem to empty.
- Kernel output goes to the serial log file `winrus-serial.log` in
  interactive runs (and to the terminal in headless test modes).
- There is no `cargo test` suite: verification is done by the QEMU
  harness modes above plus the kernel's boot-time memory self-tests
  (`MEMTEST … PASS` in the serial log).

## Milestones

1. Boot and print "WinRus" — done.
2. Interrupts, keyboard, mouse — done.
3. Memory management (frame allocator, paging, heap) — done.
4. Framebuffer graphics (double buffering, primitives, wallpaper) — done.
5. Window manager, taskbar, start menu — done.
6. Filesystem, file explorer, notepad, terminal — done.

## Known limitations

Stated plainly so expectations match reality:

- Tested only in QEMU on Windows. The UEFI boot image is built but
  has not been run (no OVMF firmware in the test setup); BIOS boot is
  the tested path.
- Single-core, single address space, cooperative event loop: there are
  no processes, threads, users or memory protection between
  applications yet.
- Input is PS/2 only (keyboard and mouse). No USB, touch or serial
  console input. Keyboard layout is US-oriented; extended keys other
  than arrows/Delete/Ctrl are logged but not acted on.
- Storage is IDE PIO (LBA28) only — no AHCI/SATA/NVMe, no DMA.
- WinRusFS limits: 128 directory entries total, names up to 23
  characters, files stored in single contiguous extents (heavy
  delete/recreate churn can report "disk full" before the disk is
  truly full), no permissions, trash, journaling or timestamps.
  Notepad refuses files over 64 KiB (with an on-screen message);
  `cat` likewise refuses files over 64 KiB instead of truncating.
- No networking, no audio, no USB.
- The display is whatever framebuffer the bootloader/QEMU provides
  (1280×720 in the test setup); other resolutions are untested.
- Shut Down uses the ACPI S5 PM1a_CNT request with a QEMU
  debug-exit fallback, verified in QEMU; behaviour on other
  firmware/hardware is untested. Restart uses the keyboard-controller
  reset pulse.
- Desktop icons open on single click; there is no double-click
  behaviour. Right-click intentionally has no menu.
- Notepad does not horizontally scroll very long lines (they are
  clipped at the window edge), and the terminal echoes very long
  command lines with hard wrapping rather than word wrapping.

## Roadmap

Possible future work (not implemented — listed as ideas only):
processes with separate address spaces, USB keyboard/mouse, audio,
networking, SATA/AHCI storage, more display resolutions, and a
proper installer image. None of this exists yet.

## License

WinRus is licensed under the **PolyForm Strict License 1.0.0**
(see `LICENSE`, Copyright (c) 2026 JOJIN JOHN). In short: you may
use the software for noncommercial purposes (including personal,
hobby, research and educational use), but you may not modify it or
redistribute it. Third-party Rust crates used by WinRus keep their
own licenses — see `THIRD-PARTY-LICENSES.md` for the full list.

## Disclaimer

WinRus is a hobby operating system, tested only in QEMU. It is not
affiliated with or endorsed by Microsoft, and it contains no
Microsoft code or assets.
