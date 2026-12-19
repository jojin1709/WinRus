//! Stage 17 sample app: a clock. Prints the wall time (UTC) once a
//! second using time() + sleep(); runs until its window is closed.
#![no_std]
#![no_main]

#[path = "sdk.rs"]
mod sdk;

use sdk::{sleep, time, write_bytes, write_str};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

fn two(buf: &mut [u8; 8], off: usize, v: u64) {
    buf[off] = b'0' + (v / 10 % 10) as u8;
    buf[off + 1] = b'0' + (v % 10) as u8;
}

fn write_i64(mut n: i64) {
    if n < 0 {
        write_str("-");
        n = -n;
    }
    let mut tmp = [0u8; 20];
    let mut i = 20;
    let mut v = n as u64;
    if v == 0 {
        write_str("0");
        return;
    }
    while v > 0 {
        i -= 1;
        tmp[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    write_bytes(&tmp[i..]);
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    write_str("CLOCK start\n");
    let mut last = -1i64;
    loop {
        let t = time();
        if t != last {
            last = t;
            let s = (t % 86400) as u64;
            let mut hms = [b'0'; 8];
            two(&mut hms, 0, s / 3600);
            hms[2] = b':';
            two(&mut hms, 3, (s / 60) % 60);
            hms[5] = b':';
            two(&mut hms, 6, s % 60);
            // One write = one serial line.
            let mut line = [0u8; 48];
            let mut n = 0usize;
            for &b in b"CLOCK t=" {
                line[n] = b;
                n += 1;
            }
            let mut tmp = [0u8; 20];
            let mut i = 20;
            let mut u = t as u64;
            if u == 0 {
                i -= 1;
                tmp[i] = b'0';
            }
            while u > 0 {
                i -= 1;
                tmp[i] = b'0' + (u % 10) as u8;
                u /= 10;
            }
            for &b in &tmp[i..] {
                line[n] = b;
                n += 1;
            }
            for &b in b" utc=" {
                line[n] = b;
                n += 1;
            }
            for &b in &hms {
                line[n] = b;
                n += 1;
            }
            line[n] = b'\n';
            n += 1;
            write_bytes(&line[..n]);
        }
        sleep(250);
    }
}
