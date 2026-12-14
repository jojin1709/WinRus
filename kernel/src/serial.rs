//! COM1 serial output (16550), used for kernel logging and test proof.
//! Access is serialized by disabling interrupts around each write, so it is
//! safe to call from interrupt/exception handlers on this single CPU.

use alloc::string::String;
use core::fmt::{self, Write as FmtWrite};
use core::ptr::addr_of_mut;
use x86_64::instructions::interrupts;
use x86_64::instructions::port::Port;

const COM1: u16 = 0x3F8;

pub struct Serial;

impl Serial {
    pub fn init(&mut self) {
        unsafe {
            let mut line = Port::<u8>::new(COM1 + 1);
            line.write(0x00); // disable all interrupts
            let mut lcr = Port::<u8>::new(COM1 + 3);
            lcr.write(0x80); // DLAB on: set divisor
            let mut data = Port::<u8>::new(COM1);
            data.write(0x01); // divisor 1 -> 115200 baud
            let mut intr = Port::<u8>::new(COM1 + 1);
            intr.write(0x00); // divisor high
            lcr.write(0x03); // 8N1
            let mut fifo = Port::<u8>::new(COM1 + 2);
            fifo.write(0xC7); // FIFO on, cleared, 14-byte threshold
            let mut mcr = Port::<u8>::new(COM1 + 4);
            mcr.write(0x0B); // DTR + RTS + OUT2
        }
    }

    fn write_byte(&mut self, byte: u8) {
        unsafe {
            let mut status = Port::<u8>::new(COM1 + 5);
            while status.read() & 0x20 == 0 {}
            let mut data = Port::<u8>::new(COM1);
            data.write(byte);
        }
    }

    pub fn write_str_inner(&mut self, s: &str) {
        for b in s.bytes() {
            if b == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(b);
        }
    }
}

impl FmtWrite for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_str_inner(s);
        Ok(())
    }
}

static mut SERIAL: Serial = Serial;

/// Per-event logging (mouse packets, keystrokes) is off by default:
/// at input-flood rates it dominates serial output and masks real
/// events. Flip to true only for input debugging.
pub const VERBOSE: bool = false;

static mut MAX_OFF_CYCLES: u64 = 0;

/// Ring of the most recent serial lines (for the panic crash
/// screen). Updated on every write_fmt call; best-effort only.
const RING_LINES: usize = 16;
const RING_LINE_CAP: usize = 160;
static mut RING: [[u8; RING_LINE_CAP]; RING_LINES] = [[0; RING_LINE_CAP]; RING_LINES];
static mut RING_LEN: [usize; RING_LINES] = [0; RING_LINES];
static mut RING_HEAD: usize = 0; // next slot to overwrite
static mut RING_COUNT: usize = 0;

fn ring_push(bytes: &[u8]) {
    // Split on '\n'; each fragment becomes one ring entry (the
    // final fragment of a write_fmt call is line content too).
    let mut start = 0usize;
    for i in 0..=bytes.len() {
        if i == bytes.len() || bytes[i] == b'\n' {
            let frag = &bytes[start..i];
            if i < bytes.len() || !frag.is_empty() {
                unsafe {
                    let head = core::ptr::read(addr_of_mut!(RING_HEAD));
                    let n = frag.len().min(RING_LINE_CAP);
                    let dst = (addr_of_mut!(RING) as *mut u8).add(head * RING_LINE_CAP);
                    core::ptr::copy_nonoverlapping(frag.as_ptr(), dst, n);
                    core::ptr::write((addr_of_mut!(RING_LEN) as *mut usize).add(head), n);
                    core::ptr::write(addr_of_mut!(RING_HEAD), (head + 1) % RING_LINES);
                    let c = core::ptr::read(addr_of_mut!(RING_COUNT));
                    core::ptr::write(addr_of_mut!(RING_COUNT), (c + 1).min(RING_LINES));
                }
            }
            start = i + 1;
        }
    }
}

/// Most recent serial lines, oldest first (for the crash screen).
pub fn last_lines(max: usize) -> alloc::vec::Vec<String> {
    let mut out = alloc::vec::Vec::new();
    unsafe {
        let count = core::ptr::read(addr_of_mut!(RING_COUNT)).min(max);
        let head = core::ptr::read(addr_of_mut!(RING_HEAD));
        for k in 0..count {
            let slot = (head + RING_LINES - count + k) % RING_LINES;
            let len = core::ptr::read((addr_of_mut!(RING_LEN) as *mut usize).add(slot)).min(RING_LINE_CAP);
            let src = (addr_of_mut!(RING) as *const u8).add(slot * RING_LINE_CAP);
            let bytes = core::slice::from_raw_parts(src, len);
            out.push(String::from_utf8_lossy(bytes).into_owned());
        }
    }
    out
}

fn tsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Worst measured interrupt-disabled span (TSC cycles) across every
/// with_disabled section since the last call (print-and-reset, so
/// the heartbeat reports a sliding-window maximum, not boot noise).
pub fn take_max_disabled_cycles() -> u64 {
    unsafe {
        let m = core::ptr::addr_of_mut!(MAX_OFF_CYCLES);
        let v = *m;
        *m = 0;
        v
    }
}

/// Run `f` with interrupts disabled, restoring the *previous* state
/// afterwards (unlike a blind cli/sti pair, this is safe to call from
/// interrupt handlers, where interrupts are already off).
/// Every section is timed; the worst span is kept in MAX_OFF_CYCLES.
pub fn with_disabled<R>(f: impl FnOnce() -> R) -> R {
    let was_enabled = interrupts::are_enabled();
    if was_enabled {
        interrupts::disable();
    }
    let t0 = tsc();
    let result = f();
    let dt = tsc().wrapping_sub(t0);
    unsafe {
        let m = core::ptr::addr_of_mut!(MAX_OFF_CYCLES);
        if dt > *m {
            *m = dt;
        }
    }
    if was_enabled {
        interrupts::enable();
    }
    result
}

pub fn init() {
    with_disabled(|| unsafe {
        (*addr_of_mut!(SERIAL)).init();
    });
}

pub fn write_str(s: &str) {
    ring_push(s.as_bytes());
    with_disabled(|| unsafe {
        (*addr_of_mut!(SERIAL)).write_str_inner(s);
    });
}

struct StackBuf {
    buf: [u8; 512],
    len: usize,
}

impl fmt::Write for StackBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

/// Format into a stack buffer, then emit the whole line (plus CRLF)
/// inside ONE interrupt-disabled section: lines can never interleave
/// with IRQ-context prints. Overlong lines truncate at 512 bytes.
pub fn write_fmt(args: fmt::Arguments) {
    let mut sb = StackBuf { buf: [0; 512], len: 0 };
    let _ = sb.write_fmt(args);
    ring_push(&sb.buf[..sb.len]);
    with_disabled(|| unsafe {
        let s = &mut *addr_of_mut!(SERIAL);
        for &b in &sb.buf[..sb.len] {
            if b == b'\n' {
                s.write_byte(b'\r');
            }
            s.write_byte(b);
        }
        s.write_byte(b'\r');
        s.write_byte(b'\n');
    });
}

#[macro_export]
macro_rules! serial_println {
    () => {
        $crate::serial::write_str("\n")
    };
    ($($arg:tt)*) => {
        $crate::serial::write_fmt(format_args!($($arg)*))
    };
}
