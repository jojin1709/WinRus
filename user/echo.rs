//! Example Stage 13 user program: interleaves writes/yields with
//! hello, then deliberately crashes on a bad address to prove the
//! kernel terminates it without going down.
#![no_std]
#![no_main]

use core::arch::asm;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

fn syscall3(nr: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let mut ret: i64;
    unsafe {
        asm!("int 0x80",
            in("rax") nr, in("rdi") a1, in("rsi") a2, in("rdx") a3,
            lateout("rax") ret, out("rcx") _, out("r11") _,
            options(nostack));
    }
    ret
}
fn syscall1(nr: u64, a1: u64) -> i64 {
    syscall3(nr, a1, 0, 0)
}

fn write(s: &[u8]) {
    syscall3(1, 1, s.as_ptr() as u64, s.len() as u64);
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    write(b"echo ready\n");
    for i in 1..=3u8 {
        write(&[b'E', b'0' + i, b'\n']);
        let mut spin: u64 = 0;
        while spin < 30_000_000 {
            spin = core::hint::black_box(spin.wrapping_add(1));
        }
        syscall1(5, 0); // yield
    }
    // Deliberate crash: read from an unmapped address.
    let _bad = unsafe { core::ptr::read_volatile(0xDEAD_0000u64 as *const u8) };
    write(b"unreachable\n");
    syscall1(0, 0);
    loop {}
}
