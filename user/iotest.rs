//! Stage 16.5 item 4 probe: open must fail for missing files,
//! reads honor a per-fd offset, and /.config/* is denied.
//! Each result is emitted as ONE write syscall so the serial log
//! shows complete "IOCHK key=value" lines.
#![no_std]
#![no_main]

#[path = "sdk.rs"]
mod sdk;

use sdk::{close, exit, open, read};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

struct LineBuf {
    buf: [u8; 96],
    len: usize,
}

impl LineBuf {
    fn new() -> Self {
        LineBuf { buf: [0u8; 96], len: 0 }
    }
    fn push_str(&mut self, s: &str) {
        for &b in s.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
    }
    fn push_i64(&mut self, mut n: i64) {
        if n < 0 {
            self.push_str("-");
            n = -n;
        }
        let mut tmp = [0u8; 20];
        let mut i = 20;
        let mut v = n as u64;
        if v == 0 {
            self.push_str("0");
            return;
        }
        while v > 0 {
            i -= 1;
            tmp[i] = b'0' + (v % 10) as u8;
            v /= 10;
        }
        for &b in &tmp[i..] {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
    }
    fn flush(&mut self) {
        self.push_str("\n");
        sdk::write_bytes(&self.buf[..self.len]);
        self.len = 0;
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let mut line = LineBuf::new();
    line.push_str("IOCHK start");
    line.flush();

    let miss = open("/no-such-file-xyz");
    line.push_str("IOCHK open-missing=");
    line.push_i64(miss);
    line.flush();

    let denied = open("/.config/user.cfg");
    line.push_str("IOCHK open-config=");
    line.push_i64(denied);
    line.flush();

    let fd = open("/apps/hello.elf");
    line.push_str("IOCHK open-hello=");
    line.push_i64(fd);
    line.flush();

    // Kernel-pointer probes: a user program must never be able to make
    // the kernel dereference a kernel address through a syscall. All
    // must return -1 (range check), and with SMAP enabled a bug here
    // would fault instead - so surviving to "IOCHK done" matters.
    let kptr: u64 = 0xFFFF_9000_0000_0000; // kernel heap (high half)
    let w = sdk::syscall3(1, 1, kptr, 4); // write(1, kernel ptr, 4)
    line.push_str("IOCHK write-kptr=");
    line.push_i64(w);
    line.flush();
    let o = sdk::syscall3(2, kptr, 8, 0); // open(kernel ptr, 8)
    line.push_str("IOCHK open-kptr=");
    line.push_i64(o);
    line.flush();

    if fd >= 0 {
        let r = sdk::syscall3(3, fd as u64, kptr, 4); // read(fd, kernel ptr, 4)
        line.push_str("IOCHK read-kptr=");
        line.push_i64(r);
        line.flush();
        let mut a = [0u8; 2];
        let mut b = [0u8; 2];
        let n1 = read(fd, &mut a);
        line.push_str("IOCHK read1=");
        line.push_i64(n1);
        line.push_str(" bytes=");
        line.push_i64(a[0] as i64);
        line.push_str(",");
        line.push_i64(a[1] as i64);
        line.flush();
        let n2 = read(fd, &mut b);
        line.push_str("IOCHK read2=");
        line.push_i64(n2);
        line.push_str(" bytes=");
        line.push_i64(b[0] as i64);
        line.push_str(",");
        line.push_i64(b[1] as i64);
        line.flush();
        line.push_str("IOCHK reads=");
        line.push_i64(n1);
        line.push_str(",");
        line.push_i64(n2);
        line.flush();
        close(fd);
    }
    line.push_str("IOCHK done");
    line.flush();
    exit(3);
}
