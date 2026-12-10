//! PS/2 mouse packets (3 bytes, IRQ12): byte0 = buttons + sync bit,
//! byte1 = X movement (signed), byte2 = Y movement (signed, device Y is
//! up so screen dy is negated). Moves the framebuffer cursor and logs
//! movement + button transitions to serial and the status line.

use crate::{display, serial_println};

static mut PACKET: [u8; 3] = [0; 3];
static mut PACKET_LEN: usize = 0;
static mut BUTTONS: u8 = 0;

fn handle_packet(b0: u8, b1: u8, b2: u8) {
    let dx = b1 as i8 as i32;
    // PS/2 reports positive Y as "up"; the framebuffer grows downwards.
    let dy = -(b2 as i8 as i32);
    let buttons = b0 & 0x07;

    let prev = unsafe { *core::ptr::addr_of!(BUTTONS) };
    unsafe { *core::ptr::addr_of_mut!(BUTTONS) = buttons };

    if dx != 0 || dy != 0 {
        let (x, y) = display::with_display(|d| d.mouse_move_rel(dx, dy))
            .unwrap_or((0, 0));
        serial_println!("MOUSE dx={dx} dy={dy} buttons=0b{buttons:03b} cursor=({x},{y})");
    }

    if buttons != prev {
        let names: [(u8, &str, &'static str, &'static str); 3] = [
            (0x01, "LEFT", "LEFT CLICK PRESS", "LEFT CLICK RELEASE"),
            (0x02, "RIGHT", "RIGHT CLICK PRESS", "RIGHT CLICK RELEASE"),
            (0x04, "MIDDLE", "MIDDLE CLICK PRESS", "MIDDLE CLICK RELEASE"),
        ];
        for (bit, long, press_text, release_text) in names {
            let now = buttons & bit != 0;
            let was = prev & bit != 0;
            if now && !was {
                serial_println!("MOUSE CLICK {long} press");
                display::banner(press_text);
            } else if !now && was {
                serial_println!("MOUSE CLICK {long} release");
                display::banner(release_text);
            }
        }
    }
}

pub fn on_byte(byte: u8) {
    let len = unsafe { *core::ptr::addr_of!(PACKET_LEN) };
    if len == 0 && byte & 0x08 == 0 {
        // Lost sync: first byte of a packet always has bit3 set.
        return;
    }
    unsafe {
        (*core::ptr::addr_of_mut!(PACKET))[len] = byte;
        *core::ptr::addr_of_mut!(PACKET_LEN) = len + 1;
    }
    if len + 1 == 3 {
        let p = unsafe { *core::ptr::addr_of!(PACKET) };
        unsafe { *core::ptr::addr_of_mut!(PACKET_LEN) = 0 };
        handle_packet(p[0], p[1], p[2]);
        display::present();
    }
}
