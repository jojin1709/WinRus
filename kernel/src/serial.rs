//! COM1 serial output (16550), used for kernel logging and test proof.
//! Access is serialized by disabling interrupts around each write, so it is
//! safe to call from interrupt/exception handlers on this single CPU.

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

/// Run `f` with interrupts disabled, restoring the *previous* state
/// afterwards (unlike a blind cli/sti pair, this is safe to call from
/// interrupt handlers, where interrupts are already off).
pub fn with_disabled<R>(f: impl FnOnce() -> R) -> R {
    let was_enabled = interrupts::are_enabled();
    if was_enabled {
        interrupts::disable();
    }
    let result = f();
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
    with_disabled(|| unsafe {
        (*addr_of_mut!(SERIAL)).write_str_inner(s);
    });
}

pub fn write_fmt(args: fmt::Arguments) {
    with_disabled(|| unsafe {
        let _ = (*addr_of_mut!(SERIAL)).write_fmt(args);
    });
}

#[macro_export]
macro_rules! serial_println {
    () => {
        $crate::serial::write_str("\n")
    };
    ($($arg:tt)*) => {
        $crate::serial::write_fmt(format_args!($($arg)*));
        $crate::serial::write_str("\n")
    };
}
