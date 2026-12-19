//! PS/2 mouse packets (3 bytes, IRQ12): byte0 = buttons + sync bit,
//! byte1 = X movement (signed), byte2 = Y movement (signed, device Y is
//! up so screen dy is negated). Forwards packets to the window manager
//! (cursor, drag/resize, clicks) and logs movement + button transitions.

use crate::serial_println;

static mut PACKET: [u8; 3] = [0; 3];
static mut PACKET_LEN: usize = 0;
static mut BUTTONS: u8 = 0;
/// Last cursor position reported by the WM and a monotonic count of
/// packets dispatched - read by the main loop to log a rate-limited
/// "cursor=(x,y)" feedback line (the test harness's closed loop).
static mut LAST_POS: (usize, usize) = (0, 0);
static mut PKT_COUNT: u64 = 0;

pub fn last_pos() -> (usize, usize) {
    unsafe { *core::ptr::addr_of!(LAST_POS) }
}
pub fn last_buttons() -> u8 {
    unsafe { *core::ptr::addr_of!(BUTTONS) }
}
pub fn pkt_count() -> u64 {
    unsafe { *core::ptr::addr_of!(PKT_COUNT) }
}

/// Called from the IRQ12 handler via on_byte: translate the raw
/// packet and queue it for the main loop. No WM/display work here.
fn handle_packet(b0: u8, b1: u8, b2: u8) {
    let dx = b1 as i8 as i32;
    // PS/2 reports positive Y as "up"; the framebuffer grows downwards.
    let dy = -(b2 as i8 as i32);
    let buttons = b0 & 0x07;
    crate::wm::push_mouse_packet(dx, dy, buttons);
}

/// Main-loop dispatch of one queued packet: WM handling + logging.
pub fn dispatch_packet(dx: i32, dy: i32, buttons: u8) {
    let prev = unsafe { *core::ptr::addr_of!(BUTTONS) };
    unsafe { *core::ptr::addr_of_mut!(BUTTONS) = buttons };

    let (x, y) = crate::wm::on_mouse_packet(dx, dy, buttons);
    unsafe {
        *core::ptr::addr_of_mut!(LAST_POS) = (x, y);
        *core::ptr::addr_of_mut!(PKT_COUNT) += 1;
    }
    if crate::serial::VERBOSE && (dx != 0 || dy != 0) {
        serial_println!("MOUSE dx={dx} dy={dy} buttons=0b{buttons:03b} cursor=({x},{y})");
    }

    if crate::serial::VERBOSE && buttons != prev {
        let names: [(u8, &str, &'static str, &'static str); 3] = [
            (0x01, "LEFT", "LEFT CLICK PRESS", "LEFT CLICK RELEASE"),
            (0x02, "RIGHT", "RIGHT CLICK PRESS", "RIGHT CLICK RELEASE"),
            (0x04, "MIDDLE", "MIDDLE CLICK PRESS", "MIDDLE CLICK RELEASE"),
        ];
        for (bit, long, _press_text, _release_text) in names {
            let now = buttons & bit != 0;
            let was = prev & bit != 0;
            if now && !was {
                serial_println!("MOUSE CLICK {long} press");
            } else if !now && was {
                serial_println!("MOUSE CLICK {long} release");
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
    }
}
