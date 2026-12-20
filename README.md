<p align="center"><img src="assets/branding/winrus-icon-transparent.png" width="128" alt="WinRus logo"></p>
<h1 align="center">WinRus</h1>
<p align="center"><strong>An operating system written in Rust</strong><br>A hobby x86_64 OS with its own kernel, window manager and apps — booting in QEMU.</p>
<p align="center">Developer: JOJIN JOHN (<a href="https://github.com/jojin1709">github.com/jojin1709</a>)</p>
<p align="center"><a href="https://jojin1709.github.io/WinRus/">Website</a> · <a href="https://jojin1709.github.io/WinRus/developer-guide/">Docs</a> · <a href="ROADMAP.md">Roadmap</a> · <a href="https://github.com/jojin1709/WinRus/releases">Releases</a> · <a href="LICENSE">Licence</a></p>

WinRus is an independent hobby operating system for x86_64 PCs, written from scratch in Rust. It has its own kernel, drivers, window manager and applications, booting via a Rust bootloader into a glass desktop with a persistent filesystem on its own virtual disk. It is built with open-source crates and fonts (credited below) and owner-supplied artwork. Details, version history and measured numbers live on the [website](https://jojin1709.github.io/WinRus/) — this README only carries the essentials.

![The WinRus desktop: night-lake wallpaper, glass taskbar with a live clock, desktop icons and a Text window](website/public/screenshots/desktop.png)

## Quick start (Windows)

Requirements: Windows 10/11 x64, [Rust via rustup](https://www.rust-lang.org/tools/install) (the pinned nightly toolchain and targets in `rust-toolchain.toml` install automatically), and QEMU:

```powershell
winget install -e --id SoftwareFreedomConservancy.QEMU
git clone https://github.com/jojin1709/WinRus.git
cd WinRus
cargo run
```

`cargo run` opens the desktop in a QEMU window (BIOS boot, 1280×720, native size). Full setup, options and troubleshooting: [Getting started](https://jojin1709.github.io/WinRus/getting-started/).

Prebuilt images (raw boot disk, UEFI disk, VirtualBox `.vdi`, VMware `.vmdk`, ISO container) are attached to each [GitHub release](https://github.com/jojin1709/WinRus/releases) by the release workflow.

## Status

Works today:

- **Desktop & window manager** — movable/resizable windows, edge snapping, taskbar with tray and hardware clock, two-column Start menu with live search, calendar popup, Show-desktop strip, right-click desktop menu, and an Alt+Tab switcher.
- **Files & apps** — persistent WinRusFS disk (Explorer with sidebar, list/icon views, copy/cut/paste, multi-select and a working Recycle Bin), Text editor, Terminal, Calculator, Paint + Image Viewer, Minesweeper, Clock, Control Panel and Task Manager. FSv2 adds fragmented file extents, per-file timestamps, free-space accounting and a boot-time `fsck` (report-only); v1 disks migrate in place. The data disk works over IDE or SATA/AHCI (`QEMU_DISK=sata`).
- **User mode** — real Ring-3 ELF programs with private page tables, `int 0x80` syscalls, a preemptive 100 Hz scheduler, and one window per program; a crashed program is terminated without taking the OS down. Try `run hello` in the Terminal.
- **Sound (Stage 18)** — AC'97 driver with bus-master DMA playback (background, never blocks the desktop), `beep`/`play` terminal commands, WAV playback from disk and a volume slider in Control Panel (volume persists across reboots).
- **App SDK (Stage 17)** — user apps get keyboard/mouse input (`read_key`, `read_mouse`), their own window framebuffer (`fb_create`/`fb_blit`/`fb_present`), file write/seek/list/mkdir, time and blocking sleep, `mmap` heaps and exit status. Sample apps: `clock`, `snake`, `viewer` (see `user/README.md`).
- **Hardening (Stage 16.5)** — checked ELF loading with rollback, exited processes fully reaped (slots/page tables/stacks freed), crash-safe file writes, per-fd syscall file offsets with `/.config` denied to user programs, interrupts on during syscall disk work, NX on user data/stack pages (NXE when the CPU supports it), and a full-screen panic display (message, RIP/registers, recent serial lines).
- **Networking (QEMU user-net)** — e1000 NIC driver with ARP/IPv4/ICMP/UDP/TCP, DHCP, DNS, and a text web Browser for plain `http://` pages (no HTTPS/TLS yet): try `ping 10.0.2.2` or open the Browser and visit a site.
- **Optional login** — accounts created in Control Panel store only a PBKDF2-HMAC-SHA256 hash (10000 rounds, random salt); wrong attempts back off (5s→60s) and changing the password requires the current one. Sign-in is enforced at boot when an account exists. This is hobby-grade single-user protection, **not a security boundary**.
- **Smooth text & glass UI** — TrueType fonts (cached glyphs), blurred-wallpaper glass, rounded windows, hover highlights, dirty-rectangle presents.

Not yet / known limits:

- Tested **only in QEMU**; real hardware is untested.
- **Sound is QEMU-only**: the AC'97 driver is tested against QEMU's emulation (no real audio hardware has been tried), and it is output-only (no microphone). **No USB yet**; input is PS/2 keyboard and mouse. Networking is QEMU user-mode only (DHCP/NAT/DNS at 10.0.2.x, plain HTTP — no TLS).
- **UEFI + WHPX warm reset hangs** in firmware, so Restart freezes on that combo — the default BIOS boot restarts correctly (see the website FAQ).
- WinRusFS limits: 128 entries, 23-char names, at most 4 extents per file, no journal or permissions.
- The kernel is single-core; user processes are isolated, kernel apps share one address space.

## Project layout

- `kernel/src/` — the OS: `main.rs` (boot), `memory.rs` (frames + heap), `interrupts.rs` + `gdt.rs` (IDT/PIC/GDT/TSS), `ps2.rs`/`keyboard.rs`/`mouse.rs` (input), `rtc.rs` (hardware clock), `ata.rs` (IDE PIO + block dispatch) + `fs.rs` (WinRusFS FSv2), `pci.rs`/`ahci.rs` (PCI scan + SATA), `display.rs` (framebuffer graphics, wallpaper, fonts), `wm.rs` (window manager + all apps + login + Browser), `process.rs` (Ring-3 processes, syscalls, scheduler) + `elfload.rs` (checked ELF parser), `e1000.rs` + `net.rs` + `netproto.rs` (NIC, network stack, pure packet codec), `ac97.rs` + `wav.rs` (sound driver, pure WAV decoder), `sha256.rs` (SHA-256/HMAC/PBKDF2 password hashing), `sysargs.rs` (syscall argument validation), `serial.rs`.
- `user/` - Ring-3 SDK (`sdk.rs`), example apps (`hello`, `echo`, `iotest`, `apitest`, `clock`, `snake`, `viewer`, `sound`), linker script and ABI documentation.
- `src/main.rs` — host runner: QEMU spawn (BIOS/UEFI, WHPX/TCG) and the headless test harness.
- `build.rs`, `kernel/build.rs` — boot images and example-program builds.
- `website/` — the documentation site (Astro Starlight, deployed by GitHub Actions).
- `docs/` - legacy single-page site assets superseded by `website/` (the old `index.html` was removed).

## Testing

Headless proof modes (boot QEMU, inject input, assert on the serial log, screendump):

```powershell
cargo run -- screenshot   # headless boot + screendump
cargo run -- test2        # keyboard, mouse, boot memory tests
cargo run -- test5        # window manager operations + restart/shutdown
cargo run -- test6        # filesystem persistence across reboot
cargo run -- test7        # boot time, resolution fit, hover effect
cargo run -- test8        # Start-menu search, calendar, Show Desktop
cargo run -- test9        # right-click menu, icons, snapping, Alt+Tab
cargo run -- test10       # Explorer views, copy/paste, Recycle Bin
cargo run -- test11       # Control Panel, persisted theme, Task Manager
cargo run -- test12       # Calculator, Paint, Viewer, Minesweeper, login
cargo run -- test13       # Ring-3 spawn/interleave/crash isolation
cargo run -- test14       # apps from disk: install, launch, terminate, reboot
cargo run -- test15       # FSv2 migration + extents/fsck on IDE and SATA/AHCI
cargo run -- test16       # networking: DHCP, ping, DNS, HTTP, Browser (needs python on PATH)
cargo run -- test165      # hardening: process reaping (7 spawns) + syscall rules (iotest)
cargo run -- testiop      # minimal iotest probe (for QEMU_CPU=max QEMU_ACCEL=tcg, SMEP/SMAP on)
cargo run -- test17       # App SDK: apitest (all syscalls) + clock/viewer/snake apps
cargo run -- test18       # sound: AC'97 beep + WAV app verified from the recorded audio
cargo run -- testfix      # punctuation keys + cursor-over-text proof
cargo run -- testexc      # deliberate page fault + double fault handlers
cargo run -- testwrap     # word-wrap proof
```

Tests 6, 10, 11, 12, 14 and 165 need a clean disk (delete `winrus-disk.img` first). Verification is these QEMU harness modes plus the kernel's boot-time memory self-tests, and host unit tests (`cargo test` — network packets over golden captures in `src/golden_packets.rs`, ELF parser rejection cases, and PBKDF2-HMAC-SHA256 vectors). Inline assembly is used only where the CPU requires it: port I/O and `hlt`, the GDT/IDT changes, and the Ring-3 entry/syscall/context-switch stubs in `process.rs`.

## Performance

Boot is measured in two phases by `test7` (BIOS + WHPX, 1280x720):

- **QEMU start to first kernel serial line** - QEMU process
  startup, SeaBIOS and the bootloader. This depends on the host,
  not on WinRus (measured 7-21 s on a loaded dev PC, ~4-5 s when
  quiet). It is printed on every run with a warning above 30 s,
  but it is not asserted.
- **First kernel line to READY** - the kernel's own boot work
  (memory init + self-tests, disk mount, font parsing, desktop
  compose). This is the pass/fail assertion: under 10 s
  (measured ~2.5 s).

Kernel boot work was profiled with rdtsc marks: font parsing is its
largest part, so the mono font is parsed lazily on first Terminal
use and the "bold" font shares the UI font. The harness also runs
QEMU at above-normal priority so background host load cannot starve
the guest. Pre-kernel boot time depends on the host machine.

`QEMU_CPU=<model>` overrides the CPU model (e.g. `host` under WHPX,
`max` under TCG). The default QEMU CPU model reports neither SMEP
nor SMAP; with `QEMU_CPU=max QEMU_ACCEL=tcg` the kernel enables both
(logged as `paging hardening: NXE=on SMEP=on SMAP=on`) and
`testiop` proves user copies still work while kernel-pointer
arguments are rejected.

## Roadmap

Built stage by stage, each on its own branch, merged to `master`
after the full suite passes — see the [roadmap](ROADMAP.md) for the
checklists and the [website roadmap page](https://jojin1709.github.io/WinRus/roadmap/)
for the generated progress list. Stages 1-18 are done; next up are
USB, the UEFI installer and real-hardware support (Stage 19), then a
word processor and spreadsheet.

## Credits

- Rust crates: `bootloader`/`bootloader_api` (MIT OR Apache-2.0),
  `x86_64` (MIT/Apache-2.0), `fontdue` (MIT OR Apache-2.0 OR Zlib),
  `linked_list_allocator` (Apache-2.0/MIT) — full list in
  `THIRD-PARTY-LICENSES.md`.
- Fonts: Noto Sans and JetBrains Mono (SIL Open Font License 1.1).
- Logo and desktop wallpaper: original artwork supplied by the
  project owner; all in-OS art is drawn by the kernel itself.
- Design skills used to build the website: `frontend-design`
  (Apache-2.0) and `ui-ux-pro-max` (MIT) — see `SKILLS-SOURCES.md`.
- Development and testing use QEMU.

## Licence

Copyright © 2026 JOJIN JOHN. WinRus is licensed under the
**PolyForm Strict License 1.0.0** (see [`LICENSE`](LICENSE)): you
may use it for noncommercial purposes; you may not modify or
redistribute it. Third-party crates and fonts keep their own
licences (see above). **Pull requests are not accepted** — WinRus
is developed on branches that the maintainer merges to `master`
directly; issues and feedback are welcome.

## Disclaimer

WinRus is an independent hobby project and is not affiliated with
or endorsed by Microsoft. Windows is a trademark of the Microsoft
group of companies. No Microsoft code or assets are used.
