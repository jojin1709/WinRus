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
- Nothing else. PIC, PS/2 controller/keyboard/mouse, and the console are
  hand-written Rust (+ port I/O via the `x86_64` crate).

## Milestones

1. **Boot and print "WinRus"** — ✅ done (see below)
2. **Interrupts, keyboard, mouse** — ✅ done (see below)
3. Memory management — not started
4. Framebuffer graphics — not started
5. Window manager, taskbar, start menu — not started
6. Filesystem, file explorer, notepad, terminal — not started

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
