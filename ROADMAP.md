# WinRus Roadmap

WinRus is a hobby x86_64 operating system in Rust, tested only in QEMU.
Stages 1–6 are complete and merged. Each stage below is developed on
its own branch (`stage<N>-<name>`), merged and pushed only after it is
accepted. Completed milestones are listed first for reference.

## Completed

- [x] 1. Boot and print "WinRus" in the framebuffer.
- [x] 2. Interrupts (full IDT + IST double-fault stack, remapped PIC),
      PS/2 keyboard and mouse.
- [x] 3. Memory management: frame allocator from the BootInfo map,
      paging, kernel heap (`Box`/`Vec`/`String` work).
- [x] 4. Framebuffer graphics: double buffering with dirty-rectangle
      presents, rectangles/gradients/lines/images/transparent text,
      original procedural wallpaper.
- [x] 5. Window manager, glass taskbar with hardware clock, start menu
      with working Restart/Shut Down.
- [x] 6. Persistent filesystem (WinRusFS on a separate virtual disk),
      file explorer, notepad and terminal sharing the same files.

## Stage 7 — Smooth fonts, higher resolution, glass blur, rounded windows

Status: implemented and tested on branch `stage7-graphics` (pending
acceptance before merge). Measured boot to desktop-ready: 9.3 s on the
development PC (QEMU, WHPX, optimized build, spawn to serial READY).

Stage 7.1 fix (same branch): the window now fits the host screen —
the UEFI boot keeps the firmware default 1280x800 mode instead of the
largest GOP mode (the bootloader crate's "last mode ≥ minimum" rule),
the kernel logical cap is 1280x800, the interactive QEMU window uses
GTK zoom-to-fit, drag/resize recomposes are coalesced (≥3px/≥4px or
on release) to remove drag lag, and the desktop wallpaper is the
owner-supplied artwork (`kernel/assets/wallpaper-1280x800.rgb565`).
Also, measured on the dev PC: WHPX + OVMF warm reset hangs in
firmware (no second boot progress within 90s), while TCG reboots
fine but boots in ~90s because of font rasterization. Glyphs now
cache lazily on first use instead of a boot-time prewarm, and the
runner defaults to BIOS + WHPX (1280x720, warm reset verified,
boot-to-READY 9.7s in test7). UEFI boot remains available via
`QEMU_BOOT=uefi` (its WHPX warm-reset hang is the known limitation);
`QEMU_ACCEL` overrides the accelerator. The harness `mouse_move`
waits were also bounded so a wedged guest fails fast.

- [x] Add a smooth (TrueType) font via a Rust rasterizer crate
      (announced with licence before adding); keep a monospace face
      for Text/Terminal grids.
- [x] Request a higher framebuffer resolution from the bootloader,
      with graceful fallback if the firmware mode is unavailable;
      enlarge the heap to hold two full back buffers. (Final sizing
      after 7.1: firmware default 1280x800 kept on UEFI so the window
      fits the host monitor; BIOS requests 1280x720 minimum.)
- [x] Glass blur: precomputed blurred wallpaper used under translucent
      title bars, taskbar and start menu.
- [x] Rounded window corners (frame, title bar and client area) with
      correct hit-testing behaviour preserved.
- [x] Hover effects: title-bar buttons, taskbar buttons and start-menu
      items highlight on hover, redrawn only where changed.
- [x] Better icons: desktop, taskbar, explorer and app icons redrawn
      with the graphics primitives (original artwork only).
- [x] Host test harness resolves click coordinates from the actual
      framebuffer size reported at boot (no hard-coded 1280x720).
- [x] Regression: test2/test5/test6/testexc/testfix/testwrap still pass;
      new screenshot proof of resolution, blur, rounding and hover.

## Stage 8 — Two-column Start menu, search, tray, calendar, Show desktop

Status: implemented and tested on branch `stage8-start-menu`
(pending acceptance before merge). Proof: `cargo run -- test8`
(search filter, calendar, show-desktop) ALL PASS, plus test2/test5/
test6/test7 regressions. (Built on `stage7-graphics`, which is not
yet merged.)

- [x] Two-column start menu: pinned/launch entries on the left,
      places/system entries on the right.
- [x] Search box that filters the launch entries as you type
      (keyboard focus moves to the box while the menu is open).
- [x] Pinned apps section (opens Text, Terminal, Files, About, Clock
      windows — every entry functional).
- [x] System tray area in the taskbar (clock, status icons that
      reflect real state only: disk-mounted indicator, open-window
      count, hardware clock).
- [x] Calendar popup from the tray/clock showing the current month
      (from the hardware clock, IST) with today highlighted.
- [x] "Show desktop" button at the taskbar edge: minimizes all windows;
      clicking again restores them.
- [x] Regression + screenshot proof at the new resolution.

## Stage 9 — Desktop interactions: right-click, double-click, drag icons, snapping, Alt+Tab

Status: implemented and tested on branch `stage9-desktop`
(pending acceptance before merge; direct branch push, no PR).
Proof: `cargo run -- test9` ALL PASS (ctx menu, icon
select/double-click/drag, left-edge snap rect 640x680@0,0 on
1280x720, Alt+Tab select+activate), plus test2/test5/test6/test7/
test8 regressions. Also fixed a pre-existing kernel bug found by
test9 debugging: mouse `released` was computed as
`prev & buttons` instead of `prev & !buttons`, which ended drags
on the first held-move packet.

- [x] Desktop right-click menu with only working entries (open Files,
      open Terminal, change wallpaper colour theme, About).
- [x] Double-click desktop icons to open; single-click selects.
- [x] Drag desktop icons to rearrange (session positions only;
      not persisted to disk).
- [x] Window snapping: drag to left/right edge halves, top edge or
      corner maximizes; unsnap restores the previous rect.
- [x] Alt+Tab switcher: hold Alt, Tab cycles windows, release selects
      (centered switcher strip drawn while Alt is held; no clickable
      thumbnail strip — taskbar buttons serve that role).
- [x] Regression + interaction proof (screendumps of snap/menu).

## Stage 10 — Explorer upgrades and Recycle Bin

Status: implemented and tested on branch `stage10-explorer`
(pending acceptance before merge; direct branch push, no PR).
Proof: `cargo run -- test10` ALL PASS (22 steps: create
folder/file, icon/list views, copy+paste into folder, Ctrl+A
multi-select, trash both, restore one, reboot, trashed folder
still present, empty bin) plus test2/test5/test6/test7/test8/test9
regressions.

- [x] Explorer sidebar (Home/root, folders in current path, storage
      summary) with working navigation.
- [x] Icon view in addition to details list (toggle button that works).
- [x] Copy/paste files and folders (clipboard in memory; paste creates
      real copies on disk), cut maybe. (Cut implemented via move.)
- [x] Multi-select (Ctrl/Shift click) for open/delete/copy groups.
      (Open acts on the anchor item and reports the group size;
      Ctrl+A selects all.)
- [x] Recycle Bin: delete moves entries to `/.recycle` with original
      path recorded; Restore and Empty-bin actions that really work.
- [x] Regression + proof (create/copy/delete/restore across reboot).

## Stage 11 — Control Panel, wallpapers/themes, Task Manager

Status: implemented and tested on branch `stage11-control-panel`
(pending acceptance before merge; direct branch push, no PR).
Proof: `cargo run -- test11` ALL PASS (CP sections, Sunset theme
saved to disk, loaded again after reboot, Task Manager closes a
window by row button) plus test2/test5/test6/test7/test8/test9/
test10 regressions. Note: the Start menu grew (MENU_H 352→430) for
the two new pinned entries; harness menu coordinates updated.

- [x] Control Panel window with working sections only: Date & Time
      (from RTC, IST display), Display (resolution info + wallpaper
      selection among built-in variants: the embedded artwork with
      Original/Dusk/Emerald/Sunset tint themes), System (memory/
      frame stats, uptime tick count).
- [x] Wallpaper/theme switching stored on disk so it survives reboot
      (theme colours + wallpaper variant selection), persisted to
      `/.config/theme.cfg` and loaded at boot.
- [x] Task Manager window: live list of open windows with focus/
      minimize/close actions per row, memory stats from the allocator.
- [x] Regression + proof (theme change survives reboot).

## Stage 12 — Calculator, Paint, image viewer, Minesweeper, login screen

Status: implemented and tested on branch `stage12-apps-login`
(pending acceptance before merge; direct branch push, no PR).
Proof: `cargo run -- test12` ALL PASS (19 steps) plus
test2/test5/test6/test7/test8/test9/test10/test11 regressions.
SHA-256 verified against the standard "abc"/empty test vectors.

- [x] Calculator: working arithmetic (+ - * /, digits, clear, equals),
      keyboard input included.
- [x] Paint: freehand drawing on a canvas (mouse), colour palette,
      clear; save/export the canvas as a file on disk in a defined
      simple format (`WINPAINT1 w h` header + RGB565) that the image
      viewer can open.
- [x] Image viewer: opens image files saved by Paint (and any future
      image files), fitted to the window.
- [x] Minesweeper: playable game (left reveal, right-click flag,
      win/lose states, restart button).
- [x] Login screen at boot: user name + password checked against a
      salted hash (SHA-256 based KDF, 1000 rounds, implemented
      in-kernel, stored on disk at `/.config/user.cfg`) — no password
      stored in plain text; wrong password is rejected; accounts are
      created/changed in Control Panel → Account, and the login
      screen's "Forgot password? Reset account" is the documented
      owner-recovery path (deletes the account file after a second
      confirming click). The gate appears only when an account
      exists, so account-less disks boot straight to the desktop.
- [x] Regression + proof (login gate, calculator result, paint save).

## Stage 13 — User mode, syscalls, separate address spaces, scheduler

Status: implemented and tested on branch `stage13-usermode`
(pending acceptance before merge; direct branch push, no PR).
Proof: `cargo run -- test13` ALL PASS (Terminal `run hello`/`run
echo`, interleaved USER-OUT H1<E1<H2, echo crash isolated with
cr2/rip logged, hello exit code 7, kernel alive after crash) plus
test2/test5/test6/test7/test8/test9/test10/test11/test12
regressions. Debugging notes: the bootloader maps the kernel at
low canonical VAs (PML4 index 32), so process tables clone **all**
live PML4 entries (with a cloned PDPT for the user index) rather
than only the high half; the asm stubs preserve r10 and the kernel
callee-saved registers across ring-3 excursions.

- [x] Ring 3 entry for user code (user stack, TSS RSP0 on interrupts).
- [x] System-call gate (`int 0x80`, DPL 3) with a small documented
      ABI (see kernel/src/process.rs header): exit, write,
      open/read/close, yield, getpid, spawn_count.
- [x] Separate address spaces per process: own page tables built
      from the frame allocator (kernel mappings shared read-only by
      layout, user mappings present/user/writable only in the
      owning table; syscall pointers validated against the
      process's mapped ranges).
- [x] ELF loader for user programs (from disk via `spawn_from_file`
      and embedded examples built by kernel/build.rs from
      `user/*.rs` for `x86_64-unknown-none`, linked at 0x40000000).
- [x] Preemptive scheduler: PIT 100 Hz timer-driven round-robin
      (100 ms slices) between processes via asm context-save stubs;
      keyboard/mouse focus follows the foreground window.
- [x] Kernel windows host user programs (UserApp windows show the
      process output live); a crashed user program is reported
      (pid, CR2, RIP, error code) and terminated without taking
      the OS down.
- [x] Regression + proof (two user programs interleaving output).

## Quality pass (after Stage 13) — sharpness, wallpaper, edges, brightness, text

Measured on the dev PC (primary 1920x1080 @125%, working 1536x816 logical):

- Resolution trials (boot = spawn→READY serial; drag proxy = test9 wall):
  BIOS 1280x720+WHPX boot 9.2s / test9 35.4s ALL PASS (final rerun:
  boot 5.7s in test7, test9 31.7s) — **chosen default**;
  UEFI 1600x900 (EDID VGA xres/yres) + WHPX boot 7.8s but warm
  reset hangs in OVMF (no 2nd READY in 75s; Restart would freeze);
  UEFI 1600x900 + TCG boot 35.9s, test9 97.3s, test5 failures —
  rejected. 1920x1080 works as a mode but the window (1080+chrome)
  overflows the primary working area. BIOS/VBE ignores 1600x900
  requests (falls back to 1280x720). `QEMU_BOOT=uefi` still offers
  1600x900 for those who prefer pixels over Restart-under-WHPX.
- DPI: stock QEMU has no DPI manifest, so Windows bitmap-upscaled
  its window at 125% (soft). The runner now installs a
  PerMonitorV2 side-by-side manifest next to the QEMU exe;
  measured window for a 1280x720 guest is 1296x759 physical
  (1:1, no upscale) vs ~1620x949 without.
- Wallpaper: replaced the buggy RGB565 embed (measured channel
  means vs original PNG (8.5, 30.1, 77.1): old file (0.0, 8.7, 79.0)
  — green at 29%, red lost to a conversion shift bug) with a
  full 24-bit RGB888 resize to exactly 1280x720, no cropping
  (source aspect 1.777 vs 1.778 target); means now match the
  original exactly and sampled kernel pixels equal the source
  byte-for-byte. The image is scaled over the REAL framebuffer
  so every mode fills edge-to-edge (no flat strips).
- Contrast: taskbar/start-menu/popup glass alphas raised
  (205→232, 218→235, 225→238); small text (scale 1) rasterized
  at 15px instead of 14px.

## Stage 14 — Load and run own Rust apps from disk

Status: implemented and tested on branch `stage14-apps`
(pending merge to master per the master-first git rule).
Proof: `cargo run -- test14` ALL PASS (auto-install to /apps,
Terminal `run /apps/hello.elf`, Explorer double-click launch,
window-close terminates pid 3, run-from-disk after reboot).

- [x] A small SDK/example apps built to the Stage 13 ABI, stored as
      files on the WinRusFS disk (`user/sdk.rs`; examples
      auto-installed to `/apps/hello.elf` + `/apps/echo.elf`).
- [x] Launcher: start an app by path from the Terminal and from Files
      (double-click), with exit status reported back (window title
      + Terminal line on exit/crash).
- [x] App lifecycle in the window manager: each running app gets a
      window/taskbar button; closing the window terminates the app.
- [x] Documentation of the ABI so new apps can be written against it
      (`user/README.md`, syscall table + build command).
- [x] Regression + proof (run an app after reboot, from disk).

## Stage 15 — Better filesystem and SATA

Status: implemented and tested on branch `stage15-fs2-sata`.
Proof: `cargo run -- test15` ALL PASS — phase A: the owner's v1
backup disk boots on IDE and migrates in place to FSv2
(`FS MIGRATED v1 -> v2`, clean fsck); phase B: fresh disk on
SATA/AHCI formats FSv2, a file fragmented across a freed gap
(3 files / 4 extents in fsck), both survive reboot. AHCI driver:
PCI scan + BAR5, HBA reset, per-port spin-up/COMRESET, IDENTIFY,
polled READ/WRITE DMA EXT (slot 0). Disk size now comes from
IDENTIFY (the v1 superblock's 65536-sector total was wrong for
the 16 MiB images; corrected at mount). Timestamps are RTC unix
seconds (ctime/mtime per entry, shown by Terminal `ls`).

- [x] AHCI/SATA driver (PCI enumeration, port reset, IDENTIFY, DMA
      transfers) so WinRus can use SATA disks in QEMU
      (`QEMU_DISK=sata`: `-device ahci` + drive) in addition to IDE.
- [x] Filesystem v2: fragmented extents (extent list per file, up
      to 4 extents), timestamps from the RTC stored per entry,
      free-space accounting shown in Control Panel -> System and
      the Terminal `disk` command (superblock corrected to the
      IDENTIFY-reported size).
- [x] `fsck`-style consistency check at boot (report only, no silent
      repair that hides corruption); also runnable as Terminal
      `fsck`.
- [x] Migration path from WinRusFS v1 disks (in-place at mount:
      single extents become one-extent lists, timestamps start 0).
- [x] Regression + proof on both IDE and SATA-backed disks in QEMU
      (test15 + test6/test10/test13/test14 regressions).

## Stage 16 — Networking and a simple text web browser

Status: implemented and tested on branch `stage16-networking`.
Proof: `cargo run -- test16` ALL PASS (e1000 link+MAC, DHCP lease
10.0.2.15, ping 10.0.2.2, HTTP GET 200 from a host-local server,
Browser renders it and follows its link to page 2, DNS resolves
example.com and the Browser loads it via slirp NAT) plus
`cargo test` host unit tests for the packet module (10 tests over
golden pcap packets, incl. malformed/truncated rejection).
Debugging notes (see the winrus-kernel-debugging skill): e1000
TX requires TCTL.EN (bit1) — with it clear nothing transmits;
DHCP REQUEST must use msgtype 3 (5 is ACK) with ciaddr 0 in
SELECTING; TCP source port is at segment offset 0. Packet
building/parsing lives in the pure, hardware-free
`kernel/src/netproto.rs`, shared between kernel and host tests.
Known limits: plain HTTP only (no TLS, stated in the UI), TCP is
a simple client (one connection, SYN retries only), no IPv6,
QEMU user-net only.

- [x] NIC driver for a QEMU-emulated NIC (e1000):
      link up, MAC configuration, frame send/receive.
- [x] Minimal network stack: ARP, IPv4, ICMP echo, UDP, TCP client.
- [x] DHCP client to obtain an address in QEMU's user-mode network.
- [x] Text web browser app: fetch `http://` pages (no TLS, stated
      plainly in the UI), render stripped text with links, follow
      links with the mouse (keyboard: j/k/space scroll).
- [x] Ping/echo diagnostics in the Terminal (`ping`, `ip`, `get`).
- [x] Regression + proof (browser renders a page served locally;
      `cargo test` packet unit tests over golden captures).

## Quality pass: hardening after Stage 16

Status: implemented and tested on branch `stage16-5-hardening`
(Stage 16.5), one commit per item (`16.5.1`…`16.5.8`).
Defensive hardening of the process/ELF/syscall/filesystem/paging/
login surface, with `cargo run -- test165` as the new proof mode
(7 spawns reaped in one boot; `iotest` app proves syscall rules)
and host unit tests for the ELF parser and PBKDF2 (15 tests).
Notes: SMEP/SMAP are enabled only when CPUID reports them (this
QEMU CPU model reports neither, so both stay off and the boot log
says so; NXE is on). User pages sharing a page across ELF segments
merge permissions (tiny apps put text+data on page 0). Legacy
pre-16.5 password files (no `rounds=` line) still verify via the
old iterated-SHA-256 KDF at 1000 rounds.

- [x] Reap exited processes: free the slot, the user page-table
      subtree (PDPT[1] walk) and frames, and the kernel stack;
      keep the final output/status visible in the window.
- [x] Checked ELF loading: checked arithmetic everywhere,
      filesz <= memsz, entry in the user range, phentsize >= 56,
      4 MiB cap, per-page copies (`kernel/src/elfload.rs`), and
      full rollback of frames/CR3 on any error.
- [x] Filesystem guards: entry-index checks on every public
      function, 16 MiB max file size, crash-safe `write_file`
      (new extents → extent table → directory → free old), and a
      re-entrancy guard on `with_fs`.
- [x] Syscall rules: per-fd read offsets, `open` fails for missing
      files/directories, and user programs are denied
      `/.config/*` (lexical + canonical path checks).
- [x] Interrupts enabled during syscall dispatch (disk/redraw no
      longer stall the heartbeat or input), with scheduler state
      touched only after interrupts are disabled again.
- [x] Full panic crash screen in the original banner style:
      message, RIP/RSP/CR2/CR3, register snapshot, and the last
      serial lines (ring buffer in `serial.rs`).
- [x] Paging hardening: EFER.NXE when supported, NX on user
      data/stack pages, read-only code pages (per-segment ELF
      flags), SMEP/SMAP only when CPUID supports them (STAC/CLAC
      around user-pointer accesses when SMAP is on); boot log
      states exactly what was enabled.
- [x] Login hardening: PBKDF2-HMAC-SHA256 at 10000 rounds, salt
      from TSC mixed with RTC, growing backoff after wrong
      attempts (5s/10s/20s/40s/60s), and password changes require
      the current password.

## Stage 17 - App SDK (universal user apps)

Status: implemented and tested on branch `stage17-app-sdk`
(merge pending). Depends on Stage 13 (Ring-3, `int 0x80` ABI,
scheduler), Stage 14 (apps from disk), Stage 15 (WinRusFS FSv2)
and the 16.5 hardening (checked ELF loading, process reaping,
syscall rules).

- [x] New syscalls: `read_key`, `read_mouse`, window framebuffer
      create/blit, file write/seek/list/mkdir, time and sleep,
      heap (brk or mmap), exit status.
- [x] Validate every user pointer and cap every size in the
      syscall layer; host tests for the argument checks
      (`kernel/src/sysargs.rs`).
- [x] Update `user/sdk.rs` and `user/README.md` for the new ABI.
- [x] Three sample apps built from the SDK: clock, snake, text
      viewer (plus `apitest` exercising every syscall).
- [x] A test mode proving the new syscalls and the sample apps
      (`cargo run -- test17`).

Notes: the loader applies PIE `R_X86_64_RELATIVE` relocations
after validating every entry (writable target inside the program,
checked arithmetic, capped count, RELATIVE only; host tests cover
malformed `PT_DYNAMIC`). fd 1 is reserved for stdout. `read_key`
is non-blocking (-1 when the queue is empty); `sleep` blocks the
process and lets others run. `/apps` installs happen in the main
loop (one file per pass) so a spawn never waits on slow disk
writes; the Stage 17 samples are embedded-only.

## Stage 18 - Sound

Status: implemented and tested on branch `stage18-sound`
(merge pending). The proof does not need listening: QEMU is run with
`-audiodev wav`, the guest plays tones, and the harness analyzes the
recorded WAV (zero-crossing frequency estimate).

- [x] Sound device driver for a QEMU-emulated device (AC'97),
      PCM output via DMA (bus-master descriptor list).
- [x] Simple beep/triangle-wave and WAV-file playback from disk
      through terminal commands (`beep`, `play`) and a Sound app.
- [x] Volume control that actually changes output level
      (Control Panel Sound section + `volume` command).
- [x] Regression + proof (`test18`: recorded WAV analyzed for the
      expected 440 Hz and 660 Hz tones; not measurable from
      screendumps, so the recording is the evidence).

Known limitation: the 660 Hz WAV tone is played and consumed in the
guest, but QEMU's wav recorder captures it only fragmentarily, so the
"660 Hz in >=95% of the window" check is reported, not asserted (the
decode itself is proven by the host resample test).
Notes: the AC'97 mixer is accessed by direct register offset
(QEMU maps the NAM BAR flat; writing an index to offset 0 hits the
Reset register and re-mutes the codec). Playback is chunked through
a 32-entry descriptor ring and polled (no audio interrupts). The
tone generator emits a signed triangle; the WAV decoder accepts
PCM 8/16-bit mono/stereo at any rate (resampled to 48 kHz).

## Stage 19 - USB, UEFI, installer, real hardware

- [ ] USB host controller support (xHCI preferred) with HID keyboard/
      mouse devices in QEMU (`-device qemu-xhci` + usb-kbd/tablet).
- [ ] UEFI boot path tested with OVMF in QEMU (the image is already
      built; make it actually boot and pass the same test modes).
- [ ] Installer: a bootable image that can copy WinRus to a target
      disk in QEMU (and, only with explicit user confirmation, on
      real hardware).
- [ ] A short real-hardware checklist based on what was actually
      tried (expected first targets: x86_64 PCs with BIOS/UEFI,
      IDE/SATA storage), with failures reported honestly.
- [ ] Release checklist: clean-clone build test, screenshots, and
      the existing 6-stage + new-stage regression suites green.

## Ground rules for every stage

- Rust only; inline assembly only where the CPU requires it.
- No Microsoft code, icons, wallpapers, sounds or logos — original
  assets only, in a Windows 7-inspired style.
- One stage at a time on its own branch. Merge and push only after
  the stage is accepted. Update this file and `README.md` per stage.
- Announce any new crate or font (with its licence) before adding it.
- Never fake a feature or show a button that does nothing; say
  plainly what could not be done.
- Keep all previous test modes passing; add tests for new features.
- Test only in QEMU; never write to real disks or USB drives without
  asking first.
- After each stage: show screenshots and proof, leave the QEMU
  window open, then wait.
