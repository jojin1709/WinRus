//! WinRus user-mode SDK: the Stage 13 syscall ABI wrappers.
//! Include from a user program with:
//!   #[path = "sdk.rs"] mod sdk;
//! (path relative to your source file; copy sdk.rs next to your app
//! or adjust the path). See user/README.md for the full ABI.

use core::arch::asm;

/// Raw syscall: nr in rax, args rdi/rsi/rdx, result in rax.
pub fn syscall3(nr: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let mut ret: i64;
    unsafe {
        asm!("int 0x80",
            in("rax") nr, in("rdi") a1, in("rsi") a2, in("rdx") a3,
            lateout("rax") ret, out("rcx") _, out("r11") _,
            options(nostack));
    }
    ret
}

pub fn syscall1(nr: u64, a1: u64) -> i64 {
    syscall3(nr, a1, 0, 0)
}

/// Terminate this process with an exit code (never returns).
pub fn exit(code: i64) -> ! {
    syscall1(0, code as u64);
    loop {}
}

/// Write bytes to stdout (fd 1), shown in the app's window.
pub fn write_bytes(s: &[u8]) -> i64 {
    syscall3(1, 1, s.as_ptr() as u64, s.len() as u64)
}

pub fn write_str(s: &str) {
    write_bytes(s.as_bytes());
}

/// Open a file by absolute WinRusFS path (e.g. "/apps/hello.elf").
/// Returns a small fd (>= 0) or -1.
pub fn open(path: &str) -> i64 {
    syscall3(2, path.as_ptr() as u64, path.len() as u64, 0)
}

/// Read up to buf.len() bytes from an open fd. Returns bytes read or -1.
pub fn read(fd: i64, buf: &mut [u8]) -> i64 {
    syscall3(3, fd as u64, buf.as_mut_ptr() as u64, buf.len() as u64)
}

pub fn close(fd: i64) -> i64 {
    syscall1(4, fd as u64)
}

/// Voluntarily hand the timeslice to the next runnable process.
pub fn yield_cpu() {
    syscall1(5, 0);
}

pub fn getpid() -> i64 {
    syscall1(6, 0)
}

/// Total processes spawned since boot (including this one).
pub fn spawn_count() -> i64 {
    syscall1(7, 0)
}
