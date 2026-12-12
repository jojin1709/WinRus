# Writing WinRus user programs

WinRus user programs are 64-bit ELF binaries for
`x86_64-unknown-none` that run in Ring 3 with their own page
tables. The supported interface is the small syscall ABI below,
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
`0x40000000`. There is no libc, no allocator guarantee (bring your
own if needed), and no threads — one stack (top `0x50000000`,
256 KiB) per process.

## Install and launch

Copy the `.elf` onto the WinRusFS disk (e.g. with the host tools
you use to prepare `winrus-disk.img`, or use the preinstalled
examples), then either:

- Terminal: `run /path/to/myapp.elf`
- Files: double-click the `.elf` entry.

Each program gets its own window showing its stdout. Closing that
window terminates the program. Exiting (normally or by crashing)
is reported in the window title and in the Terminal.

The example apps `hello` and `echo` are embedded in the kernel
and auto-installed to `/apps/hello.elf` / `/apps/echo.elf` on
first boot.

## Syscall ABI (`int 0x80`)

Number in `rax`, arguments in `rdi`, `rsi`, `rdx`, result in
`rax`. Pointers must lie inside the process's mapped ranges
(its ELF segments and stack) or the call returns −1.

| # | Name | Args | Returns |
|---|---|---|---|
| 0 | exit | code (rdi) | never returns |
| 1 | write | fd=1, ptr, len | bytes written, or −1 |
| 2 | open | path ptr, len | fd 0..3, or −1 |
| 3 | read | fd, buf, cap | bytes read, or −1 |
| 4 | close | fd | 0, or −1 |
| 5 | yield | — | 0; hands the slice to the scheduler |
| 6 | getpid | — | pid |
| 7 | spawn_count | — | processes ever spawned this boot |

Scheduling is preemptive (100 Hz PIT, 100 ms slices) *and*
cooperative: `yield` returns immediately if you are the only
runnable process. A fault (bad pointer, divide by zero via
`#DE` is unhandled, stack overflow) terminates only your process:
the kernel logs `USER CRASH pid=… cr2=… rip=… err=…` and carries
on. There is no shared memory between processes; use files
(open/read/write via fd 1 is stdout only — file *writing* from
user programs is not in the ABI yet).
