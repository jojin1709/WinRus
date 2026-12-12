---
title: Getting started
description: Install Rust nightly and QEMU on Windows, clone WinRus, run it, and use the automated test modes.
---

## Prerequisites (Windows)

1. **Rust via rustup** — install from <https://rustup.rs>, then let
   the repo's `rust-toolchain.toml` select the pinned nightly
   toolchain (`nightly-x86_64-pc-windows-gnu`) with the
   `x86_64-unknown-none` and `x86_64-unknown-uefi` targets. Running
   any `cargo` command inside the repo triggers this automatically.
2. **QEMU** — install with winget:

   ```powershell
   winget install -e --id SoftwareFreedomConservancy.QEMU
   ```

   If QEMU
   lives elsewhere, point `QEMU_BIN` at `qemu-system-x86_64.exe`.
   The runner also looks in `C:\Program Files\qemu`, your `PATH`,
   and a project-local `tools\qemu\` copy if present.

## Run WinRus

```powershell
git clone https://github.com/jojin1709/WinRus.git
cd WinRus
cargo run
```

This builds the BIOS and UEFI boot images, creates `winrus-disk.img`
(your persistent WinRusFS disk) on first run, and opens the desktop
in a QEMU window at native size. Close the QEMU window or press
Ctrl+C in the terminal to stop. Your files stay on the disk image.

Useful environment overrides:

| Variable | Effect |
|---|---|
| `QEMU_BOOT=uefi` | Boot the UEFI image at 1600×900 (EDID-forced GOP mode) instead of BIOS 1280×720 |
| `QEMU_ACCEL=tcg` | Force software emulation (default: WHPX when available) |
| `QEMU_BIN=<path>` | Use a specific `qemu-system-x86_64.exe` |

## Automated test modes

Every feature stage ships with a headless proof mode that boots
QEMU, injects keyboard/mouse input, asserts on the serial log, and
takes screendumps:

```powershell
cargo run -- test7    # boot time, resolution fit, hover effect
cargo run -- test5    # window manager: drag/resize/restart/shutdown
cargo run -- test6    # filesystem persistence across reboot
cargo run -- test8    # Start-menu search, calendar, Show Desktop
cargo run -- test9    # right-click menu, icons, snapping, Alt+Tab
cargo run -- test10   # Explorer views, copy/paste, Recycle Bin
cargo run -- test11   # Control Panel, persisted theme, Task Manager
cargo run -- test12   # Calculator, Paint, Viewer, Minesweeper, login
cargo run -- test13   # Ring-3 programs: interleave, crash isolation
```

Disk-wiping tests (6, 10, 11, 12) expect a fresh disk: delete
`winrus-disk.img` before running them.

## Troubleshooting

- **Window looks soft/blurry** — the runner installs a
  PerMonitorV2 DPI manifest next to the QEMU executable on first
  run so Windows renders it 1:1 instead of bitmap-upscaling. If
  your QEMU lives in `C:\Program Files\qemu`, that folder must be
  writable (or use a project-local QEMU copy).
- **Restart freezes under UEFI+WHPX** — known firmware issue:
  OVMF warm reset hangs under WHPX acceleration, so the default
  boot is BIOS. Use the default, or `QEMU_ACCEL=tcg` with UEFI
  (slower). See [Limitations & FAQ](../limitations/).
- **Boot is slow** — that's TCG software emulation. Default WHPX
  boots in seconds on supported hardware.
- **"image locked" / stale window** — a previous QEMU instance may
  still hold `winrus-disk.img`. Close old QEMU windows first.
- **Nothing happens after `cargo run`** — check that QEMU was
  found (the runner prints the path it uses) and try
  `cargo run -- screenshot` for a headless boot + screendump.
