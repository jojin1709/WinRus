# Writing WinRus user programs

WinRus user programs are 64-bit ELF binaries for
`x86_64-unknown-none` that run in Ring 3 with their own page
tables. The supported interface is the syscall ABI below,
wrapped by the helpers in [`sdk.rs`](sdk.rs).

## Build

```sh
rustc --edition 2021 --target x86_64-unknown-none \
  -C panic=abort -C opt-level=2 \
  myapp.rs -o myapp.elf -C "link-arg=-Tlink.ld"
```

Include the SDK from your source file (keep `sdk.rs` and
`link.ld` next to your app, or adjust the paths):

```rust
#[path = "sdk.rs"]
mod sdk;

#[no_mangle]
pub extern "C" fn _start() -> ! {
    sdk::write_str("hello from my app\n");
    sdk::exit(0);
}
```

Requirements: `#![no_std]`, `#![no_main]`, a panic handler, and an
exported `_start`. The linker script loads everything at
`0x40000000`. There is no libc and no allocator (bring your own on
top of `mmap`), and no threads - one stack (top `0x50000000`,
256 KiB) per process. The loader applies PIE `R_X86_64_RELATIVE`
relocations, so position-independent output from the default
toolchain works.

## Install and launch

Copy the `.elf` onto the WinRusFS disk (e.g. with the host tools
you use to prepare `winrus-disk.img`, or use the preinstalled
examples), then either:

- Terminal: `run /path/to/myapp.elf` (or `run <name>` for an
  embedded example)
- Files: double-click the `.elf` entry.

Each program gets its own window showing its stdout and (if it
creates one) its framebuffer surface. Closing that window
terminates the program. Exiting (normally or by crashing) is
reported in the window title and in the Terminal.

The example apps `hello`, `echo`, `iotest`, `apitest`, `clock`,
`snake`, `viewer` and `sound` are embedded in the kernel. `hello`,
`echo` and `iotest` are also auto-installed to `/apps/*.elf` on
first run (launchable from Files); the Stage 17/18 samples
(`apitest`, `clock`, `snake`, `viewer`, `sound`) are embedded-only
and started by name.

## Syscall ABI (`int 0x80`)

Number in `rax`, up to six arguments in `rdi`, `rsi`, `rdx`,
`rcx`, `r8`, `r9`, result in `rax`. Every pointer must lie inside
the process's mapped ranges (its ELF segments, stack or `mmap`
heap) and every length is capped by the kernel - a bad pointer or
oversized length returns −1, it never faults the kernel.

| # | Name | Args | Returns |
|---|---|---|---|
| 0 | exit | code | never returns |
| 1 | write | fd, ptr, len | bytes written, or −1 (fd 1 = window stdout) |
| 2 | open | path ptr, len, flags | fd, or −1 (flags: 0 read, 1 write, 2 create) |
| 3 | read | fd, buf, cap | bytes read at the fd offset, or −1 |
| 4 | close | fd | 0, or −1 |
| 5 | yield | — | 0; hands the slice to the scheduler |
| 6 | getpid | — | pid |
| 7 | spawn_count | — | processes ever spawned this boot |
| 8 | read_key | — | next key for this window or −1 (see below) |
| 9 | read_mouse | — | x \| y<<16 \| buttons<<32 |
| 10 | fb_create | w, h | surface id, or −1 (max 512×512) |
| 11 | fb_blit | id, x, y, w, h, src | 0, or −1 (0xAARRGGBB pixels) |
| 12 | fb_present | id | 0, or −1 (draws the surface in the window) |
| 13 | seek | fd, offset | new offset, or −1 |
| 14 | list | path ptr, len, buf ptr, cap | bytes written ("name" or "name/" per line), or −1 |
| 15 | mkdir | path ptr, len | 0, or −1 |
| 16 | time | — | Unix seconds |
| 17 | sleep | ms | 0; other processes keep running |
| 18 | mmap | size | base address of zeroed RW/NX pages, or −1 |
| 19 | status | pid | last exit code, or i64::MIN if unknown |
| 20 | beep | freq Hz, ms | PCM bytes sent to the device |
| 21 | play_wav | path ptr, len | PCM bytes played, or −1 |
| 22 | volume | level 0..100 | applied level |

Key codes from `read_key`: printable keys are their ASCII value;
Enter = 10, Backspace = 8, Esc = 27, arrows = 0x100 (up), 0x101
(down), 0x102 (left), 0x103 (right), Delete = 0x104. Keys are
queued only while the app's window is focused (64-entry queue).

File descriptors: fd 1 is reserved for stdout; files get 0, 2, 3.
User programs are denied `/.config/*`.

Scheduling is preemptive (100 Hz PIT, 100 ms slices) *and*
cooperative: `yield` returns immediately if you are the only
runnable process. `sleep` blocks the process (the timer wakes
it). A fault (bad pointer, divide by zero, stack overflow)
terminates only your process: the kernel logs
`USER CRASH pid=… cr2=… rip=… err=…` and carries on.
