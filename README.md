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
- Nothing else yet. The `x86_64` crate will be added at Milestone 2 for
  interrupts/port I/O wrappers. Serial/VGA/QEMU-exit in Milestone 1 are
  implemented directly (port I/O asm + volatile VGA writes).

## Milestones

1. **Boot and print "WinRus"** — ✅ done (see below)
2. Interrupts, keyboard, mouse — not started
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
