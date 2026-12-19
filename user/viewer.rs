//! Stage 17 sample app: a text viewer. Opens /vtest.txt (or
//! /note.txt), prints its size and first lines using the file
//! syscalls (open/read/close/list).
#![no_std]
#![no_main]

#[path = "sdk.rs"]
mod sdk;

use sdk::{close, exit, list, open, read, write_bytes, write_str};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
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
    let mut names = [0u8; 256];
    let n = list("/", &mut names);
    write_str("VIEWER list=");
    write_i64(n);
    write_str("\n");
    let mut path: &[u8] = b"/vtest.txt";
    let mut fd = open("/vtest.txt");
    if fd < 0 {
        fd = open("/note.txt");
        path = b"/note.txt";
    }
    // One write = one serial line.
    let mut line = [0u8; 96];
    let mut n = 0usize;
    for &b in b"VIEWER open=" {
        line[n] = b;
        n += 1;
    }
    let mut tmp = [0u8; 20];
    let mut i = 20;
    let mut u = fd as u64;
    if fd < 0 {
        line[n] = b'-';
        n += 1;
        u = (-fd) as u64;
    }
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
    for &b in b" path=" {
        line[n] = b;
        n += 1;
    }
    for &b in path {
        line[n] = b;
        n += 1;
    }
    line[n] = b'\n';
    n += 1;
    write_bytes(&line[..n]);
    if fd >= 0 {
        let mut buf = [0u8; 300];
        let n = read(fd, &mut buf);
        // One write = one serial line: "VIEWER read=<n> data=<bytes>".
        let mut line = [0u8; 384];
        let mut w = 0usize;
        for &b in b"VIEWER read=" {
            line[w] = b;
            w += 1;
        }
        let mut tmp = [0u8; 20];
        let mut i = 20;
        let mut u = n as u64;
        if n < 0 {
            line[w] = b'-';
            w += 1;
            u = (-n) as u64;
        }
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
            line[w] = b;
            w += 1;
        }
        for &b in b" data=" {
            line[w] = b;
            w += 1;
        }
        if n > 0 {
            for &b in &buf[..n as usize] {
                line[w] = b;
                w += 1;
            }
        }
        line[w] = b'\n';
        w += 1;
        write_bytes(&line[..w]);
        close(fd);
    }
    write_str("VIEWER done\n");
    exit(0);
}
