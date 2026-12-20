//! Stage 18 sample app: write a small PCM WAV to disk, then play it
//! back through the sound syscalls (proves file write + WAV decode +
//! resampling + AC'97 playback).
#![no_std]
#![no_main]

#[path = "sdk.rs"]
mod sdk;

use sdk::{close, exit, open_create, play_wav, write_fd, write_str};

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
    sdk::write_bytes(&tmp[i..]);
}

fn put_u16(buf: &mut [u8], o: usize, v: u16) {
    buf[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put_u32(buf: &mut [u8], o: usize, v: u32) {
    buf[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    // 1 second of a 660 Hz triangle at 8 kHz mono 16-bit.
    const RATE: u32 = 8000;
    const FREQ: u32 = 660;
    let frames = RATE as usize;
    let data_len = (frames * 2) as u32;
    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    put_u32(&mut hdr, 4, 36 + data_len);
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    put_u32(&mut hdr, 16, 16);
    put_u16(&mut hdr, 20, 1); // PCM
    put_u16(&mut hdr, 22, 1); // mono
    put_u32(&mut hdr, 24, RATE);
    put_u32(&mut hdr, 28, RATE * 2); // byte rate
    put_u16(&mut hdr, 32, 2); // block align
    put_u16(&mut hdr, 34, 16); // bits
    hdr[36..40].copy_from_slice(b"data");
    put_u32(&mut hdr, 40, data_len);

    let fd = open_create("/tone.wav");
    write_str("SNDAPP create=");
    write_i64(fd);
    write_str("\n");
    if fd < 0 {
        exit(1);
    }
    let mut written = write_fd(fd, &hdr).max(0) as usize;
    let period = (RATE / FREQ).max(2) as i32;
    let half = period / 2;
    let mut chunk = [0u8; 128]; // 64 samples per write
    let mut n = 0usize;
    while n < frames {
        let mut w = 0usize;
        while w + 2 <= chunk.len() && n < frames {
            let phase = (n as i32) % period;
            let tri = if phase < half { phase } else { period - phase };
            // Signed triangle centred on zero (-12000..=12000).
            let v = (((tri * 2) - half) * 12000 / half.max(1)) as i16;
            chunk[w..w + 2].copy_from_slice(&v.to_le_bytes());
            w += 2;
            n += 1;
        }
        written += write_fd(fd, &chunk[..w]).max(0) as usize;
    }
    close(fd);
    // One line: proves the whole WAV reached the disk (16044 bytes).
    let mut l = [0u8; 48];
    let mut li = 0usize;
    for &b in b"SNDAPP wrote /tone.wav bytes=" {
        l[li] = b;
        li += 1;
    }
    let mut tmp = [0u8; 20];
    let mut ti = 20;
    let mut u = written as u64;
    if u == 0 {
        ti -= 1;
        tmp[ti] = b'0';
    }
    while u > 0 {
        ti -= 1;
        tmp[ti] = b'0' + (u % 10) as u8;
        u /= 10;
    }
    for &b in &tmp[ti..] {
        l[li] = b;
        li += 1;
    }
    l[li] = b'\n';
    li += 1;
    sdk::write_bytes(&l[..li]);
    let played = play_wav("/tone.wav");
    // One write = one serial line (the harness parses this line).
    let mut line = [0u8; 48];
    let mut n = 0usize;
    for &b in b"SNDAPP played=" {
        line[n] = b;
        n += 1;
    }
    let mut tmp = [0u8; 20];
    let mut i = 20;
    let mut neg = false;
    let mut u = played as u64;
    if played < 0 {
        neg = true;
        u = (-(played as i128)) as u64;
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
    if neg {
        line[n] = b'-';
        n += 1;
    }
    for &b in &tmp[i..] {
        line[n] = b;
        n += 1;
    }
    line[n] = b'\n';
    n += 1;
    sdk::write_bytes(&line[..n]);
    exit(0);
}
