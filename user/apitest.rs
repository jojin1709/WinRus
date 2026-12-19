//! Stage 17 probe: exercises every App SDK syscall once and prints
//! "APICHK key=value" lines the test harness asserts on.
#![no_std]
#![no_main]

#[path = "sdk.rs"]
mod sdk;

use sdk::*;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

struct Line {
    buf: [u8; 96],
    len: usize,
}

impl Line {
    fn new() -> Self {
        Line { buf: [0; 96], len: 0 }
    }
    fn s(&mut self, t: &str) {
        for &b in t.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
    }
    fn n(&mut self, mut v: i64) {
        if v < 0 {
            self.s("-");
            v = -v;
        }
        let mut tmp = [0u8; 20];
        let mut i = 20;
        let mut u = v as u64;
        if u == 0 {
            self.s("0");
            return;
        }
        while u > 0 {
            i -= 1;
            tmp[i] = b'0' + (u % 10) as u8;
            u /= 10;
        }
        for &b in &tmp[i..] {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
    }
    fn flush(&mut self) {
        self.s("\n");
        write_bytes(&self.buf[..self.len]);
        self.len = 0;
    }
    fn end(&mut self, k: &str, v: i64) {
        self.s("APICHK ");
        self.s(k);
        self.s("=");
        self.n(v);
        self.s("\n");
        write_bytes(&self.buf[..self.len]);
        self.len = 0;
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let mut l = Line::new();
    l.end("key-empty", read_key()); // -1: nothing queued
    let (mx, my, _b) = read_mouse();
    l.end("mouse-in-screen", ((mx >= 0 && my >= 0) as i64).min(1)); // 1
    let sid = fb_create(64, 64);
    l.end("fb-create", sid); // >= 1
    let px = [0xFF00_00FFu32; 8 * 8];
    l.end("fb-blit", fb_blit(sid, 4, 4, 8, 8, &px)); // 0
    l.end("fb-present", fb_present(sid)); // 0
    l.end("mkdir", mkdir("/sdkdir")); // 0
    let fd = open_create("/sdkdir/f.bin");
    l.end("create", fd); // >= 2 (fd 0/1 may be in use)
    l.end("write", write_fd(fd, b"hello-sdk")); // 9
    l.end("seek", seek(fd, 0)); // 0
    close(fd);
    let fd = open("/sdkdir/f.bin");
    l.end("reopen", fd);
    let mut buf = [0u8; 9];
    l.end("readn", read(fd, &mut buf)); // 9
    l.s("APICHK data=");
    l.s(core::str::from_utf8(&buf).unwrap_or("?"));
    l.flush();
    close(fd);
    let mut dbuf = [0u8; 128];
    l.end("list", list("/sdkdir", &mut dbuf)); // > 0
    l.end("time>0", (time() > 0) as i64);
    let t0 = time();
    sleep(1100);
    l.end("slept>=1s", (time() - t0 >= 1) as i64);
    let h = mmap(8192);
    l.end("mmap", (h > 0) as i64);
    if h > 0 {
        unsafe {
            let p = h as *mut u8;
            *p = 42;
            *p.add(8191) = 7;
            l.end("heap-read", (*p as i64) + (*p.add(8191) as i64)); // 49
        }
    }
    l.end("status-unknown", (status(4242) == i64::MIN) as i64);
    l.end("bad-ptr", write_fd(1, unsafe { core::slice::from_raw_parts(0xFFFF_9000_0000_0000 as *const u8, 4) })); // -1
    write_str("APICHK done\n");
    exit(0);
}
