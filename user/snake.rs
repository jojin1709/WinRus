//! Stage 17 sample app: Snake on a framebuffer surface.
//! Proves keys (arrows), fb_create/blit/present, mmap and sleep.
//! Runs until it crashes into a wall/itself (or 300 ticks).
#![no_std]
#![no_main]

#[path = "sdk.rs"]
mod sdk;

use sdk::{exit, fb_blit, fb_create, fb_present, mmap, read_key, sleep, time, write_bytes, write_str};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

const GRID: i32 = 20; // cells
const CELL: i32 = 10; // px
const W: i32 = GRID * CELL;
const H: i32 = GRID * CELL;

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

fn log_kv(k: &str, v: i64) {
    // One write = one serial line (multi-write lines get split by the
    // per-write logging and are hard for the test harness to parse).
    let mut buf = [0u8; 48];
    let mut n = 0usize;
    for &b in b"SNAKE " {
        buf[n] = b;
        n += 1;
    }
    for &b in k.as_bytes() {
        if n < buf.len() - 24 {
            buf[n] = b;
            n += 1;
        }
    }
    buf[n] = b'=';
    n += 1;
    let mut neg = false;
    let mut u = v as u64;
    if v < 0 {
        neg = true;
        u = (-(v as i128)) as u64;
    }
    let mut tmp = [0u8; 20];
    let mut i = 20;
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
        buf[n] = b'-';
        n += 1;
    }
    for &b in &tmp[i..] {
        buf[n] = b;
        n += 1;
    }
    buf[n] = b'\n';
    n += 1;
    write_bytes(&buf[..n]);
}

struct Canvas {
    px: &'static mut [u32],
}

impl Canvas {
    fn clear(&mut self, c: u32) {
        for p in self.px.iter_mut() {
            *p = c;
        }
    }
    fn cell(&mut self, x: i32, y: i32, c: u32) {
        if x < 0 || y < 0 || x >= GRID || y >= GRID {
            return;
        }
        for dy in 0..CELL {
            for dx in 0..CELL {
                let px = (y * CELL + dy) * W + x * CELL + dx;
                self.px[px as usize] = c;
            }
        }
    }
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let sid = fb_create(W as u32, H as u32);
    log_kv("surface", sid);
    if sid < 0 {
        exit(1);
    }
    let heap = mmap((W * H * 4) as usize);
    log_kv("heap", heap);
    if heap < 0 {
        exit(1);
    }
    let mut cv = Canvas {
        px: unsafe { core::slice::from_raw_parts_mut(heap as *mut u32, (W * H) as usize) },
    };
    let mut sx = [10i32; 200];
    let mut sy = [10i32; 200];
    let mut len = 3usize;
    let mut dir = -1i32; // waits for the first arrow key
    let mut score = 0i64;
    let mut food = (time() % (GRID * GRID) as i64) as i32;
    for tick in 0..300i64 {
        // keys (non-blocking)
        loop {
            let k = read_key();
            if k < 0 {
                break;
            }
            log_kv("key", k);
            match k {
                0x100 => dir = 3,
                0x101 => dir = 1,
                0x102 => dir = 2,
                0x103 => dir = 0,
                _ => {}
            }
        }
        if dir < 0 {
            // idle until the player presses an arrow
            cv.clear(0x0010_1820);
            for i in 0..len {
                cv.cell(sx[i], sy[i], 0x0040_FF80);
            }
            let _ = fb_blit(sid, 0, 0, W as u32, H as u32, cv.px);
            let _ = fb_present(sid);
            sleep(100);
            continue;
        }
        // move
        let (hx, hy) = (sx[0], sy[0]);
        let (nx, ny) = match dir {
            0 => (hx + 1, hy),
            1 => (hx, hy + 1),
            2 => (hx - 1, hy),
            _ => (hx, hy - 1),
        };
        if nx < 0 || ny < 0 || nx >= GRID || ny >= GRID {
            log_kv("over", score);
            break;
        }
        for i in 0..len {
            if sx[i] == nx && sy[i] == ny {
                log_kv("over", score);
                exit(0);
            }
        }
        if ny * GRID + nx == food {
            score += 1;
            len = (len + 1).min(199);
            food = (food + 7) % (GRID * GRID);
            log_kv("score", score);
        } else {
            // shift body
            for i in (1..len).rev() {
                sx[i] = sx[i - 1];
                sy[i] = sy[i - 1];
            }
        }
        sx[0] = nx;
        sy[0] = ny;
        // draw
        cv.clear(0x0010_1820);
        cv.cell(food % GRID, food / GRID, 0x00FF_4040);
        for i in 0..len {
            cv.cell(sx[i], sy[i], if i == 0 { 0x0040_FF80 } else { 0x0020_A060 });
        }
        let _ = fb_blit(sid, 0, 0, W as u32, H as u32, cv.px);
        let _ = fb_present(sid);
        if tick % 10 == 0 {
            log_kv("tick", tick);
        }
        sleep(120);
    }
    log_kv("done", score);
    exit(0);
}
