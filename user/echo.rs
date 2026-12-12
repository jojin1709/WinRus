//! Example Stage 13/14 user program: interleaves writes/yields with
//! hello, then deliberately crashes on a bad address to prove the
//! kernel terminates it without going down.
#![no_std]
#![no_main]

#[path = "sdk.rs"]
mod sdk;

use sdk::{exit, write_str, yield_cpu};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    write_str("echo ready\n");
    for i in 1..=3u8 {
        sdk::write_bytes(&[b'E', b'0' + i, b'\n']);
        let mut spin: u64 = 0;
        while spin < 30_000_000 {
            spin = core::hint::black_box(spin.wrapping_add(1));
        }
        yield_cpu();
    }
    // Deliberate crash: read from an unmapped address.
    let _bad = unsafe { core::ptr::read_volatile(0xDEAD_0000u64 as *const u8) };
    write_str("unreachable\n");
    exit(0);
}
