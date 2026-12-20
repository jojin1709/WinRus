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

/// Six-argument syscall (Stage 17 ABI): args in rdi rsi rdx rcx r8 r9.
pub fn syscall6(nr: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64, a6: u64) -> i64 {
    let mut ret: i64;
    unsafe {
        asm!("int 0x80",
            in("rax") nr,
            in("rdi") a1, in("rsi") a2, in("rdx") a3,
            in("rcx") a4, in("r8") a5, in("r9") a6,
            lateout("rax") ret,
            options(nostack));
    }
    ret
}

// ---- Stage 17: input ----

/// Next key typed into this app's window, or -1. Printable keys are
/// their ASCII value; Enter=10, Backspace=8, Esc=27, arrows=0x100
/// (up), 0x101 (down), 0x102 (left), 0x103 (right), Delete=0x104.
pub fn read_key() -> i64 {
    syscall1(8, 0)
}

/// Current mouse state as (x, y, buttons bitmask 1=left 2=right 4=middle).
pub fn read_mouse() -> (i32, i32, u8) {
    let v = syscall1(9, 0) as u64;
    (
        (v & 0xFFFF) as i32,
        ((v >> 16) & 0xFFFF) as i32,
        ((v >> 32) & 0xFF) as u8,
    )
}

// ---- Stage 17: window framebuffer ----

/// Create a w x h surface (0xAARRGGBB pixels, max 512x512) for this
/// window. Returns the surface id or -1.
pub fn fb_create(w: u32, h: u32) -> i64 {
    syscall3(10, w as u64, h as u64, 0)
}

/// Copy w x h pixels to (x, y) inside surface `id`. Returns 0 or -1.
pub fn fb_blit(id: i64, x: i32, y: i32, w: u32, h: u32, px: &[u32]) -> i64 {
    syscall6(11, id as u64, x as u64, y as u64, w as u64, h as u64, px.as_ptr() as u64)
}

/// Draw the surface into the app window and redraw. Returns 0 or -1.
pub fn fb_present(id: i64) -> i64 {
    syscall1(12, id as u64)
}

// ---- Stage 17: files ----

/// Open an existing file for writing (offset 0). fd or -1.
pub fn open_write(path: &str) -> i64 {
    syscall3(2, path.as_ptr() as u64, path.len() as u64, 1)
}

/// Open (creating if missing) a file for writing. fd or -1.
pub fn open_create(path: &str) -> i64 {
    syscall3(2, path.as_ptr() as u64, path.len() as u64, 2)
}

/// Move an fd's offset. Returns the new offset or -1.
pub fn seek(fd: i64, off: usize) -> i64 {
    syscall3(13, fd as u64, off as u64, 0)
}

/// List a directory as "name" or "name/" lines into buf. Returns the
/// number of bytes written, or -1.
pub fn list(path: &str, buf: &mut [u8]) -> i64 {
    syscall6(
        14,
        path.as_ptr() as u64,
        path.len() as u64,
        buf.as_mut_ptr() as u64,
        buf.len() as u64,
        0,
        0,
    )
}

/// Create a directory. Returns 0 or -1.
pub fn mkdir(path: &str) -> i64 {
    syscall3(15, path.as_ptr() as u64, path.len() as u64, 0)
}

// ---- Stage 17: time, heap, status ----

/// Unix time in seconds.
pub fn time() -> i64 {
    syscall1(16, 0)
}

/// Sleep for ms milliseconds (other processes keep running).
pub fn sleep(ms: u64) {
    let _ = syscall1(17, ms);
}

/// Allocate zeroed anonymous memory (RW, non-executable).
/// Returns the base address or -1.
pub fn mmap(size: usize) -> i64 {
    syscall1(18, size as u64)
}

/// Last exit code of process `pid`, or i64::MIN if unknown.
pub fn status(pid: i64) -> i64 {
    syscall1(19, pid as u64)
}

// ---- Stage 18: sound ----

/// Play a triangle-wave tone. Returns PCM bytes sent to the device.
pub fn beep(freq: u32, ms: u32) -> i64 {
    syscall3(20, freq as u64, ms as u64, 0)
}

/// Play a PCM WAV file from disk (any rate, 8/16-bit, mono/stereo).
/// Returns PCM bytes played, or -1.
pub fn play_wav(path: &str) -> i64 {
    syscall3(21, path.as_ptr() as u64, path.len() as u64, 0)
}

/// Set the output volume (0..100). Returns the applied level.
pub fn volume(level: u32) -> i64 {
    syscall1(22, level as u64)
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

/// Write bytes to any fd (1 = the app window, >1 = a writable file).
pub fn write_fd(fd: i64, s: &[u8]) -> i64 {
    syscall3(1, fd as u64, s.as_ptr() as u64, s.len() as u64)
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
