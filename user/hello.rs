//! Example Stage 13/14 user program: writes via syscall, yields,
//! does a small computation, waits for echo to exist, ticks, exits 7.
#![no_std]
#![no_main]

#[path = "sdk.rs"]
mod sdk;

use sdk::{exit, spawn_count, write_str, yield_cpu};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

fn write_num(mut n: u64) {
    if n == 0 {
        write_str("0");
        return;
    }
    let mut buf = [0u8; 20];
    let mut i = 20;
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    sdk::write_bytes(&buf[i..]);
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    write_str("Hello from user mode!\n");
    let mut sum: u64 = 0;
    for i in 1..1000u64 {
        sum += i;
    }
    write_str("sum=1..999=");
    write_num(sum);
    write_str("\n");
    for i in 1..=60u64 {
        if i < 10 {
            sdk::write_bytes(&[b'H', b'0' + i as u8, b'\n']);
        } else {
            sdk::write_bytes(&[b'H', b'0' + (i / 10) as u8, b'0' + (i % 10) as u8, b'\n']);
        }
        if i == 1 {
            // Wait until a second process exists (the harness spawns
            // echo next); yielding hands it the CPU to write E1 first.
            let mut waits: u64 = 0;
            while spawn_count() < 2 && waits < 100_000 {
                yield_cpu();
                waits += 1;
            }
        }
        // Busy spin so the harness can spawn echo mid-flight.
        let mut spin: u64 = 0;
        while spin < 30_000_000 {
            spin = core::hint::black_box(spin.wrapping_add(1));
        }
        yield_cpu();
    }
    exit(7);
}
