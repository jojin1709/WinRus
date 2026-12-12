//! Example Stage 13 user program: writes via syscall, yields,
//! does a small computation, writes again, exits with code 7.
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

fn write_num(mut n: u64) {
    if n == 0 {
        write(b"0");
        return;
    }
    let mut buf = [0u8; 20];
    let mut i = 20;
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    write(&buf[i..]);
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    write(b"Hello from user mode!\n");
    let mut sum: u64 = 0;
    for i in 1..1000u64 {
        sum += i;
    }
    write(b"sum=1..999=");
    write_num(sum);
    write(b"\n");
    for i in 1..=60u64 {
        if i < 10 {
            write(&[b'H', b'0' + i as u8, b'\n']);
        } else {
            write(&[b'H', b'0' + (i / 10) as u8, b'0' + (i % 10) as u8, b'\n']);
        }
        if i == 1 {
            // Wait until a second process exists (the harness spawns
            // echo next); yielding hands it the CPU to write E1 first.
            let mut waits: u64 = 0;
            while syscall1(7, 0) < 2 && waits < 100_000 {
                syscall1(5, 0);
                waits += 1;
            }
        }
        // Busy spin so the harness can spawn echo mid-flight.
        let mut spin: u64 = 0;
        while spin < 30_000_000 {
            spin = core::hint::black_box(spin.wrapping_add(1));
        }
        syscall1(5, 0); // yield
    }
    syscall1(0, 7); // exit(7)
    loop {}
}
