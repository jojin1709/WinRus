//! PS/2 controller (8042) initialization and port helpers.
//! Port 0x64 = command/status, 0x60 = data.
//! All waits are bounded: a missing/silent device is logged, never an
//! infinite hang.

use crate::serial_println;
use x86_64::instructions::port::Port;

const DATA_PORT: u16 = 0x60;
const CMD_PORT: u16 = 0x64;
const STATUS_PORT: u16 = 0x64;
const MAX_POLLS: u32 = 100_000;

unsafe fn read_status() -> u8 {
    Port::<u8>::new(STATUS_PORT).read()
}

unsafe fn wait_read() -> Option<u8> {
    for _ in 0..MAX_POLLS {
        if unsafe { read_status() } & 0x01 != 0 {
            return Some(unsafe { Port::<u8>::new(DATA_PORT).read() });
        }
    }
    None
}

unsafe fn wait_write() {
    for _ in 0..MAX_POLLS {
        if unsafe { read_status() } & 0x02 == 0 {
            return;
        }
    }
}

unsafe fn write_cmd(cmd: u8) {
    unsafe { wait_write() };
    unsafe { Port::<u8>::new(CMD_PORT).write(cmd) };
}

unsafe fn write_data(byte: u8) {
    unsafe { wait_write() };
    unsafe { Port::<u8>::new(DATA_PORT).write(byte) };
}

/// Read one byte if the controller says keyboard data is available
/// (status bit 0 = output buffer full), used in IRQ1.
pub fn read_data_if_available() -> Option<u8> {
    unsafe {
        if read_status() & 0x01 != 0 {
            Some(Port::<u8>::new(DATA_PORT).read())
        } else {
            None
        }
    }
}

/// Read one byte if mouse data is available. Mouse bytes are signalled
/// by status **bit 5** (mouse output buffer full), not bit 0 — checking
/// bit 0 here was why IRQ12 fired but read nothing.
pub fn read_mouse_data_if_available() -> Option<u8> {
    unsafe {
        if read_status() & 0x20 != 0 {
            Some(Port::<u8>::new(DATA_PORT).read())
        } else {
            None
        }
    }
}

unsafe fn flush() {
    while unsafe { read_status() } & 0x01 != 0 {
        let _ = unsafe { Port::<u8>::new(DATA_PORT).read() };
    }
}

unsafe fn expect(tag: &str, expected: u8) -> bool {
    match unsafe { wait_read() } {
        Some(v) if v == expected => true,
        Some(v) => {
            serial_println!("PS/2 {tag}: unexpected response 0x{v:02X}, expected 0x{expected:02X}");
            false
        }
        None => {
            serial_println!("PS/2 {tag}: timeout waiting for response");
            false
        }
    }
}

unsafe fn kb_write(byte: u8) -> bool {
    unsafe { write_data(byte) };
    unsafe { expect("keyboard", 0xFA) }
}

unsafe fn mouse_write(byte: u8) -> bool {
    unsafe { write_cmd(0xD4) };
    unsafe { write_data(byte) };
    unsafe { expect("mouse", 0xFA) }
}

/// Send keyboard LED state (bit2 = Caps Lock) via 0xED + data byte.
pub fn set_leds(caps: bool) {
    unsafe {
        kb_write(0xED);
        kb_write(if caps { 0x04 } else { 0x00 });
    }
}

pub fn init() {
    unsafe {
        // Disable both ports while configuring.
        write_cmd(0xAD); // disable keyboard clock
        write_cmd(0xA4); // disable mouse clock
        flush();

        // Read config and enable IRQ1 + IRQ12. Controller config bits
        // (verified against QEMU hw/input/pckbd.c):
        //   bit0 KBD_MODE_KBD_INT (IRQ1), bit1 KBD_MODE_MOUSE_INT (IRQ12),
        //   bit2 system flag, bit4 DISABLE_KBD, bit5 DISABLE_MOUSE,
        //   bit6 KBD_MODE_KCC (scancode translation).
        // Translation stays OFF (bit6 clear): the keyboard delivers
        // scancode set 2, which the kernel maps directly (see keyboard.rs).
        // Getting bit1 wrong was the Milestone 2 mouse bug: packets were
        // queued by the device but IRQ12 was never raised.
        write_cmd(0x20);
        let config = match wait_read() {
            Some(c) => c,
            None => {
                serial_println!("PS/2: timeout reading controller config");
                return;
            }
        };
        let new_config = (config & 0x80) | 0x07;
        write_cmd(0x60);
        write_data(new_config);
        serial_println!("PS/2 config: 0x{config:02X} -> 0x{new_config:02X} (IRQ1+IRQ12 on, translation off, set2)");

        // Keyboard: enable, reset (expect FA then AA = self-test passed).
        write_cmd(0xAE);
        let kb_ok = kb_write(0xFF) && expect("keyboard self-test", 0xAA);

        // Mouse: enable, reset (which also restores defaults), enable
        // reporting. (A separate 0xF6 defaults command desynced responses
        // on QEMU - an extra 0x00 byte - so it is not used.)
        write_cmd(0xA8);
        let mouse_reset = mouse_write(0xFF) && expect("mouse self-test", 0xAA);
        // QEMU's mouse queues a stray 0x00 packet byte right after reset;
        // drain one pending byte if present so the next ACK reads clean.
        if let Some(stray) = wait_read() {
            serial_println!("PS/2 mouse: drained stray byte 0x{stray:02X} after reset");
        }
        let mouse_on = mouse_write(0xF4);

        flush();
        serial_println!(
            "PS/2 init: keyboard={} mouse_reset={} mouse_reporting={}",
            if kb_ok { "OK" } else { "FAILED" },
            if mouse_reset { "OK" } else { "FAILED" },
            if mouse_on { "OK" } else { "FAILED" }
        );
    }
}
