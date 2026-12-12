---
title: Limitations & FAQ
description: Known limits of WinRus today, workarounds, and answers to common questions.
---

## Known limitations

- **Tested only in QEMU** (BIOS via SeaBIOS default; UEFI via OVMF
  on request, see below). Real-hardware booting is a later stage.
- **UEFI + WHPX warm reset hangs** inside OVMF firmware (measured:
  no second boot within 75 s), so the in-OS **Restart** freezes
  under UEFI+WHPX. The default BIOS boot restarts correctly.
  Workarounds: use the default BIOS boot, or run UEFI with
  `QEMU_ACCEL=tcg` (reset works, boot ~36 s). A fix is planned
  for the USB/UEFI stage.
- **Display**: BIOS gives 1280×720; UEFI gives 1280×800 by default
  or 1600×900 with the runner's EDID device (`QEMU_BOOT=uefi`).
  1920×1080 works as a firmware mode but the window overflows the
  dev monitor's working area, so it is not the default.
- **TCG is slow**: software emulation boots in ~36 s and drags lag.
  WHPX (default when available) boots in ~6–10 s.
- **Single-core, single address space for the kernel** — user
  processes are isolated, but there are no threads, permissions,
  or memory protection between kernel apps.
- **WinRusFS limits**: 128 directory entries total, names up to 23
  characters, one contiguous extent per file (heavy
  delete/recreate churn can report "disk full" early), no journal,
  timestamps or permissions. Explorer's Delete moves items to the
  Recycle Bin; the Terminal's `rm` erases immediately.
- **Keyboard** layout is US-oriented; a handful of extended keys
  are logged but not acted on.
- **No networking, audio or USB yet** — those are later roadmap
  stages. Input is PS/2 keyboard and mouse (+ USB in a later stage).
- **Window titles** use the regular font weight (no separate bold
  font file is shipped, to keep boot time down).
- **Process table** holds at most 4 user processes; exited
  processes' page tables/stacks are reclaimed only on reboot
  (hobby-scale leaks, documented).

## FAQ

**Is WinRus a Windows clone?**
No. It is an original OS that borrows the general idea of a
glassy, Windows-7-era desktop. All code, icons, colours and the
wallpaper are original or properly credited open source — no
Microsoft code or assets are used anywhere.

**Why does the login screen only sometimes appear?**
By design: it appears only when an account file exists
(`/.config/user.cfg`, created in Control Panel → Account).
Without an account the desktop opens directly.

**I forgot my password.**
On the sign-in screen, click "Forgot password? Reset account"
twice. That deletes the account file so the desktop opens again.
This is owner recovery for a personal machine, not a security
boundary.

**The QEMU window looks soft/blurry.**
The stock QEMU build has no DPI-awareness manifest, so Windows
bitmap-upscales it on scaled displays. The WinRus runner installs
a PerMonitorV2 side-by-side manifest next to the QEMU executable
on first run, after which the window renders 1:1 physical pixels.
If your QEMU is in `C:\Program Files\qemu` and that folder is not
writable, use a project-local copy (`tools\qemu\`) or set
`QEMU_BIN` to a writable location.

**Where do my files live?**
On the virtual disk image `winrus-disk.img` next to the repo
(WinRusFS). They survive restarts, shutdowns and rebuilds. Back
the image up to keep them.

**Can WinRus run Windows .exe files or drivers?**
No — that is explicitly not a goal. WinRus runs its own Rust
user programs via the documented syscall ABI.
