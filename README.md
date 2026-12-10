# WinRus

My own operating system, written from scratch in Rust — a new OS, not a
rewrite of Microsoft's Windows. No Microsoft code, icons, wallpapers or
logos; everything original.

- Language: Rust everywhere (bootloader setup, kernel, drivers, GUI, apps).
  Inline assembly only where the CPU requires it (`in`/`out`/`hlt`).
  No C, no C++, no C libraries, no JavaScript/web UI.
- Target: x86_64, tested in QEMU on Windows.
- Work happens only inside this folder.

## Toolchain setup (one-time, on this PC)

Already present: rustup + stable Rust. Missing and needed:

```bat
:: Nightly Rust (the bootloader crate requires nightly) + kernel targets.
:: This project uses the windows-gnu nightly variant on purpose: the MSVC
:: variant needs Visual Studio's link.exe, which is not installed here.
rustup toolchain install nightly-x86_64-pc-windows-gnu --profile minimal ^
  --target x86_64-unknown-none --target x86_64-unknown-uefi ^
  --component llvm-tools --component rust-src

:: QEMU emulator (fresh machine):
winget install -e --id SoftwareFreedomConservancy.QEMU
```

(`rust-toolchain.toml` in this folder also pins nightly-x86_64-pc-windows-gnu
+ targets, so cargo invocations self-install them if missing.)

QEMU on this PC, plainly: `winget list` shows "QEMU 11.1.93", but that
registry entry points at another app's bundled copy under
`AppData\Local\darwinite\runtime\qemu\` — that folder is not ours, is not
used and was not modified. `C:\Program Files\qemu\qemu-system-x86_64.exe`
does **not** exist here. Instead the official installer was downloaded
with `winget download` into `tools\winget-download\` and silent-installed
(NSIS `/S /D=...`) into `tools\qemu\` inside this folder:
`tools\qemu\qemu-system-x86_64.exe` (QEMU 11.1.0). The runner also checks
`C:\Program Files\qemu\` first and `PATH`, and honors `QEMU_BIN`.

## Crates used (and why)

- `bootloader` (host build only) — creates BIOS/UEFI bootable disk images
  from the kernel ELF. Writing a bootloader from scratch is its own project;
  this crate is Rust and is the standard choice.
- `bootloader_api` (kernel) — entry-point macro + `BootInfo` passed by the
  bootloader. Comes from the same project as `bootloader`.
- `x86_64` (kernel, added Milestone 2, approved) — IDT/GDT/TSS structures,
  segment loading, port I/O, interrupt enable/disable primitives.
- `font8x8` (kernel, added Milestone 2, approved; `default-features=false`
  + `unicode` so it stays `no_std`) — 8x8 bitmap font for the framebuffer
  text console. Milestone 1 used embedded glyphs; general text now uses it.
- `linked_list_allocator` 0.10 (kernel, added Milestone 3, announced before
  adding) — `LockedHeap` global allocator for the kernel heap. (0.5 was
  tried first and fails on current nightly: its `spin 0.4` dependency uses
  the removed `const_fn` feature, hence 0.10.)
- Nothing else. PIC, PS/2 controller/keyboard/mouse, and the console are
  hand-written Rust (+ port I/O via the `x86_64` crate).

## Milestones

1. **Boot and print "WinRus"** — ✅ done (see below)
2. **Interrupts, keyboard, mouse** — ✅ done (see below)
3. **Memory management** — ✅ done (see below)
4. **Framebuffer graphics** — ✅ done (see below)
5. **Window manager, taskbar, start menu** — ✅ done (see below)
6. **Filesystem, file explorer, notepad, terminal** — ✅ done (see below)

## Milestone 1: proof

```bat
cargo run -- bios        :: serial proof + clean QEMU exit
cargo run -- screenshot :: framebuffer screendump -> proof.ppm
```

The kernel `kernel/src/main.rs` prints `WinRus` to COM1 serial and draws
it into the **BootInfo framebuffer** (no VGA text mode; `0xb8000` is never
touched). Drawing uses `FramebufferInfo` (width/height/stride/
bytes_per_pixel/pixel_format: Rgb/Bgr/U8/Unknown) and original embedded
8x8 glyphs for `WinRus`, scaled ×12 and centered. Then it writes QEMU's
debug-exit port `0xf4` with `0x10`; QEMU exits with process code 33,
reported as success by the runner. A kernel panic exits with 35 instead,
and a missing framebuffer is reported as failure (not faked as success).

Verified on this PC (QEMU 11.1.0, BIOS boot):

```
WinRus
framebuffer: 1280x720 stride=1280 bytes_per_pixel=3 pixel_format=Bgr byte_len=2764800
drew "WinRus" into the BootInfo framebuffer
RESULT: success (debug-exit 0x10 -> process 33)
```

`proof.ppm` (1280×720 screendump): 14,544 lit pixels, text bbox
x=352..903 y=312..407 — renders as "WinRus" (see `proof.ppm` /
`winrus-serial.log` in this folder). Build artifacts:
`target/.../build/winrus-*/out/bios.img` (+ `uefi.img`, built but not yet
run — UEFI needs OVMF firmware, not installed here; the darwinite QEMU
copy was not used for this).

## Milestone 2: proof

```bat
cargo run              :: interactive QEMU window (stays open); type, move mouse, click
cargo run -- test2     :: automated proof (headless): injects input, dumps proof2.ppm
```

Kernel: GDT+TSS (double-fault IST stack), full IDT (every exception reports
to serial + screen and halts — no silent reboots), 8259 PIC remapped to
vectors 32–47, PS/2 keyboard (scancode set 2, translation off; typed echo,
backspace, enter, shift) and PS/2 mouse (3-byte packets, cursor with
save/restore, left/right/middle click detection on the status line).

Verified (`cargo run -- test2`, QEMU 11.1.0 headless, HMP injection after
the kernel READY line): typed `hello` ⏎ `wi` `x` ⌫ `n` → screen `hello` /
`win`; mouse `MOUSE dx=127 dy=120 cursor=(767,480)`, `CLICK LEFT press/
release`, `CLICK RIGHT press/release`, final cursor `(740,430)`,
`KEY 'z'` after mouse input. Screendump: `proof2.ppm`.

Hard-won details (verified against QEMU `hw/input/pckbd.c` source):
controller config is `0x07` — bit1 is `KBD_MODE_MOUSE_INT`, bit4/5 are
*disable* keyboard/mouse port, bit6 is translation. Mouse data-ready is
status **bit 5**, keyboard is bit 0. Slave-PIC IRQs also need the master
cascade (IRQ2) unmasked.

Known limits (plainly): extended keys (arrows/F-keys) are consumed and
logged but not acted on; the set-2 `-` key is unmapped; typing under the
mouse cursor can be partially overwritten when the cursor next moves
(no damage model beyond save/restore yet); no heap before Milestone 3.

Layout additions (Milestone 2): `kernel/src/{console,gdt,interrupts,
keyboard,mouse,ps2,serial}.rs`. Host-only test harness:
`tools/mouse_window_test.ps1` (gitignored, like `tools/` itself).

## Pre-M3 fixes + Milestone 3: proof

```bat
cargo run              :: interactive window (M3 kernel; heap tests run at boot)
cargo run -- test2     :: keyboard/mouse regression + boot MEMTEST lines in serial log
cargo run -- testfix   :: punctuation keys + cursor-over-text proof -> proof-fix.ppm
cargo run -- testexc   :: F10 page fault + F11 stack overflow -> proof-pf.ppm / proof-df.ppm
```

Fixes verified before M3:
- **Punctuation/digits**: full set-2 map checked against QEMU's
  `translate_table` (`hw/input/ps2.c`) and by injection — `- _ = + [ ] { }
  ; : ' " \ | , . / ?` and digits `0-9` with shifted `! @ # $ % ^ & * ( )`
  all produce the right characters (serial `KEY` lines + screendump). Note:
  set-2 digit codes are 16 1E 26 25 2E 36 3D 3E 46 45 for 1-0, minus is
  `0x4E`, backslash `0x5D`. HMP `sendkey grave` emits no guest event in
  QEMU 11.1 (harness quirk); the kernel maps `0x0E` to grave/`~` per the
  QEMU table, so a physical grave key works in the window.
- **Cursor vs text**: text drawing hides the cursor (restores saved
  background), draws, then re-saves + redraws the cursor — typed text is
  intact after the cursor passes over it (screendump proof).
- **Fault handlers**: F10 triggers a deliberate page fault
  (`EXCEPTION PAGE FAULT cr2=0x7ffffffff000`, halts); F11 overflows the
  stack and the double fault is taken on the IST stack
  (`EXCEPTION DOUBLE FAULT`, halts). No silent reboots.

Milestone 3 (memory): physical frame allocator built from BootInfo
`Usable` regions (31,184 frames / 121 MiB in QEMU's 128 MiB), heap of
1 MiB at `0xFFFF_9000_0000_0000` mapped via an offset page table
(bootloader `physical_memory` mapping at `0xFFFF_8000_0000_0000`), global
allocator = `linked_list_allocator::LockedHeap`. Boot self-tests
(`MEMTEST ... PASS` on serial + `HEAP OK` status line): frame
free+reuse returns the same frame (LIFO), `Box` alloc/write/read/drop,
`Vec` grows to 10,000 verified elements, `String` build/mutate, heap
free+realloc reuses the same block address.
Note: kernel stack is 256 KiB and the allocator struct is built in-place
in its static (a by-value 66 KiB struct on an 80 KiB stack triple-faulted
silently in the first M3 attempt — caught by the reboot loop in serial
log, fixed, and GDT/IDT now load before memory init).

## Milestone 4: proof

```bat
cargo run              :: interactive window: wallpaper scene + typing + smooth cursor
cargo run -- screenshot :: clean wallpaper screendump -> proof.ppm
cargo run -- test2     :: full regression (heap tests at boot, keys, mouse, clicks)
```

`kernel/src/display.rs` owns the double buffer: everything draws into a
heap back buffer (2,764,800 bytes for 1280×720×3), and `present()` copies
only the dirty rectangle to the real framebuffer — no flicker, only
changed rows are copied. Primitives: filled/outlined rectangles,
vertical/horizontal gradients, Bresenham lines, discs, alpha-blended
pixels, font8x8 text with transparent background, palette sprites with
`.` transparent. The text console and mouse cursor draw into the same
back buffer; the cursor uses 8.8 fixed-point sub-pixel accumulation and
save/restore, so it never damages what is underneath. Scene: original
procedural wallpaper (gradient sky, stars, glowing sun, three mountain
ridges) plus a demo panel (gradient, nested rectangles, gradient swatch,
zigzag lines, rocket sprite, transparent-background labels) in an
original indigo/teal/amber theme — no Microsoft assets. Verified by
screendump pixel checks (exact theme colors, 930 distinct sampled
colors) and the full M2/M3 regression suites above.

## Milestone 5: proof

```bat
cargo run            :: interactive window: drag/resize/min/max/close windows,
                     :: start menu (Text/About/Clock/Restart/Shut Down), live clock
cargo run -- test5   :: automated proof: closed-loop mouse drives every WM action,
                     :: Restart reboots, Shut Down exits QEMU -> proof5.ppm
cargo run -- test2   :: M2/M3 regression (keys, mouse, clicks, MEMTEST at boot)
cargo run -- testexc :: F10 page fault / F11 double fault handlers still pass
```

`kernel/src/wm.rs`: z-ordered windows (drag by title bar, resize from
right/bottom edges, minimize/maximize/restore/close buttons, click to
raise+focus), glass title bars and taskbar (alpha-blended over the
wallpaper, original indigo/teal/amber theme + four-diamond logo).
Taskbar: Start button, one button per open window (click toggles
minimize/restore/focus), hardware-clock time (CMOS RTC, updated by the
once-per-second update-ended IRQ8; caret blink rides the same tick).
Start menu: Text Window / About / Clock / Restart / Shut Down — every
item works: Restart pulses the keyboard-controller reset, Shut Down
writes the ACPI PM1a_CNT S5 request (with QEMU debug-exit fallback).
The old top-left debug text and demo panel are gone; typing goes into
the Text window (grid + caret, redraws only changed cells), About shows
real RTC + frame-allocator stats, Clock shows live hardware time.
Structural changes recompose (wallpaper cache memcpy + windows +
taskbar + cursor); cursor/text/clock updates present only dirty rects.
Verified end-to-end by `test5` (13/13 steps): icon open, drag to
`(540,200)`, maximize `1280x680@0,0`, minimize, taskbar restore, close,
menu Clock, resize to `550x320@470,170`, Restart (second full boot in
serial log), Shut Down (QEMU process exits). No new crates in M5.

Known limits (plainly): desktop icons open on single click; no
double-click-to-maximize; right-click has no menu (by design, nothing
dead is shown); display lists are scanned linearly (fine at this scale).

## Milestone 6: proof

```bat
cargo run            :: interactive window (disk attached; files persist)
cargo run -- test6   :: persistence proof: mkdir, explorer+notepad save,
                     :: Restart, cat after reboot, Shutdown, host-side image check
```

Storage: `winrus-disk.img` (16 MiB, in this folder, gitignored) attached
as the primary IDE slave; the boot image stays primary master. The
runner creates the image only if missing (zero-filled) and never
truncates it; `cargo build` never touches it — files survive rebuilds,
Restart and Shut down. Hand-written ATA PIO driver (`ata.rs`) +
WinRusFS (`fs.rs`): superblock, 128-entry directory table (root `/`),
contiguous file extents, first-fit allocation, cached dir table written
back on every change (with ATA flush). No new crates in M6.

Apps (all share the same filesystem): **Files** explorer (path bar,
Open/New Folder/New File/Rename/Delete with click-Delete-twice-to-
confirm, double-click folders/files, arrow-key scrolling), **Notepad**
(open/edit/save with Save button or Ctrl+S, caret + arrow/history-free
line navigation), **Terminal** (`help ls cd cat mkdir rm echo clear
reboot shutdown`, prompt shows cwd, command history with ↑/↓).
Keyboard is focus-routed (Text grid / Explorer prompt / Notepad /
Terminal); Shift, Caps Lock (with real LED packets), Ctrl combos and
arrow/Delete/Esc keys all handled. Verified by `test6` 15/15 steps:
`mkdir docs`, explorer creates `/note.txt`, Notepad saves
`survives reboot`, Restart, `cat` after reboot still reads it, Shutdown
exits QEMU, and the host confirms `note.txt` + content inside
`winrus-disk.img`. Limits (plainly): names ≤23 chars, Notepad edits
files ≤64 KiB (larger files are refused with a message, `cat` streams
up to 64 KiB), contiguous extents (heavy delete fragmentation can
report "disk full" earlier than raw capacity).

## Layout

```
Cargo.toml            workspace + host runner crate "winrus"
build.rs              builds bios.img / uefi.img via the bootloader crate
src/main.rs           host runner: launches QEMU (BIOS mode, Milestone 1)
kernel/Cargo.toml     kernel crate ("kernel" binary)
kernel/src/main.rs    the WinRus kernel (no_std, entry_point!)
.cargo/config.toml    enables unstable artifact dependencies (nightly)
rust-toolchain.toml   pins nightly + x86_64-unknown-none/-uefi targets
```
