//! PS/2 keyboard handling for scancode set 2 (controller translation OFF,
//! see ps2.rs). Set 2: a key press is one make code; a release is the
//! prefix 0xF0 followed by the same make code. Extended keys are prefixed
//! with 0xE0 (ignored in Milestone 2, but consumed correctly).
//! Only make (press) events echo to the screen; held-key auto-repeat
//! arrives as repeated make codes from the device.

use crate::{serial_println, wm};

static mut SHIFT: bool = false;
static mut CAPS: bool = false;
static mut CTRL: bool = false;
static mut ALT: bool = false;

fn push_mods() {
    let s = unsafe { *core::ptr::addr_of!(SHIFT) };
    let c = unsafe { *core::ptr::addr_of!(CTRL) };
    wm::set_mods(s, c);
}
static mut EXTENDED: bool = false;
static mut BREAK_NEXT: bool = false;

enum KeyAction {
    Char(char),
    Backspace,
    Enter,
    None,
}

fn map_make(code: u8, shift: bool, caps: bool) -> KeyAction {
    let c = match code {
        // Digit row + minus/backslash codes verified against QEMU's
        // set2->set1 translate_table (hw/input/ps2.c): e.g. set2 0x4E is
        // the '-' key (set1 0x0C), set2 0x45 is '0', set2 0x5D is '\\'.
        0x16 => if shift { '!' } else { '1' },
        0x1E => if shift { '@' } else { '2' },
        0x26 => if shift { '#' } else { '3' },
        0x25 => if shift { '$' } else { '4' },
        0x2E => if shift { '%' } else { '5' },
        0x36 => if shift { '^' } else { '6' },
        0x3D => if shift { '&' } else { '7' },
        0x3E => if shift { '*' } else { '8' },
        0x46 => if shift { '(' } else { '9' },
        0x45 => if shift { ')' } else { '0' },
        0x4E => if shift { '_' } else { '-' },
        0x55 => if shift { '+' } else { '=' },
        0x5D => if shift { '|' } else { '\\' },
        0x66 => return KeyAction::Backspace,
        0x0D => ' ',
        0x15 => 'q', 0x1D => 'w', 0x24 => 'e', 0x2D => 'r', 0x2C => 't',
        0x35 => 'y', 0x3C => 'u', 0x43 => 'i', 0x44 => 'o', 0x4D => 'p',
        0x54 => if shift { '{' } else { '[' },
        0x5B => if shift { '}' } else { ']' },
        0x5A => return KeyAction::Enter,
        0x1C => 'a', 0x1B => 's', 0x23 => 'd', 0x2B => 'f', 0x34 => 'g',
        0x33 => 'h', 0x3B => 'j', 0x42 => 'k', 0x4B => 'l',
        0x4C => if shift { ':' } else { ';' },
        0x52 => if shift { '"' } else { '\'' },
        0x0E => if shift { '~' } else { '`' },
        0x1A => 'z', 0x22 => 'x', 0x21 => 'c', 0x2A => 'v', 0x32 => 'b',
        0x31 => 'n', 0x3A => 'm',
        0x41 => if shift { '<' } else { ',' },
        0x49 => if shift { '>' } else { '.' },
        0x4A => if shift { '?' } else { '/' },
        0x29 => ' ',
        _ => return KeyAction::None,
    };
    if (shift ^ caps) && c.is_ascii_lowercase() {
        KeyAction::Char(c.to_ascii_uppercase())
    } else {
        KeyAction::Char(c)
    }
}

pub fn on_scancode(code: u8) {
    if code == 0xE0 {
        unsafe { *core::ptr::addr_of_mut!(EXTENDED) = true };
        return;
    }
    if code == 0xF0 {
        unsafe { *core::ptr::addr_of_mut!(BREAK_NEXT) = true };
        return;
    }
    let extended = unsafe { *core::ptr::addr_of!(EXTENDED) };
    let is_break = unsafe { *core::ptr::addr_of!(BREAK_NEXT) };
    unsafe {
        *core::ptr::addr_of_mut!(EXTENDED) = false;
        *core::ptr::addr_of_mut!(BREAK_NEXT) = false;
    }
    if extended {
        if code == 0x14 {
            // Extended (right) Ctrl make/break.
            unsafe { *core::ptr::addr_of_mut!(CTRL) = !is_break };
            push_mods();
            return;
        }
        if code == 0x11 {
            // Extended (right) Alt make/break.
            unsafe { *core::ptr::addr_of_mut!(ALT) = !is_break };
            if is_break {
                wm::on_alt_release();
            }
            return;
        }
        if !is_break {
            match code {
                0x75 => { if crate::serial::VERBOSE { serial_println!("KEY ARROW UP"); } wm::on_arrow(crate::wm::Arrow::Up); }
                0x72 => { if crate::serial::VERBOSE { serial_println!("KEY ARROW DOWN"); } wm::on_arrow(crate::wm::Arrow::Down); }
                0x6B => { if crate::serial::VERBOSE { serial_println!("KEY ARROW LEFT"); } wm::on_arrow(crate::wm::Arrow::Left); }
                0x74 => { if crate::serial::VERBOSE { serial_println!("KEY ARROW RIGHT"); } wm::on_arrow(crate::wm::Arrow::Right); }
                0x71 => { if crate::serial::VERBOSE { serial_println!("KEY DELETE"); } wm::on_delete_key(); }
                _ => { if crate::serial::VERBOSE { serial_println!("KEY extended code 0x{code:02X} (ignored)"); } }
            }
        }
        return;
    }
    if is_break {
        if code == 0x12 || code == 0x59 {
            unsafe { *core::ptr::addr_of_mut!(SHIFT) = false };
        }
        if code == 0x14 {
            unsafe { *core::ptr::addr_of_mut!(CTRL) = false };
        }
        push_mods();
        if code == 0x11 {
            unsafe { *core::ptr::addr_of_mut!(ALT) = false };
            wm::on_alt_release();
        }
        return;
    }
    if code == 0x12 || code == 0x59 {
        unsafe { *core::ptr::addr_of_mut!(SHIFT) = true };
        push_mods();
        return;
    }
    if code == 0x14 {
        unsafe { *core::ptr::addr_of_mut!(CTRL) = true };
        push_mods();
        return;
    }
    if code == 0x11 {
        unsafe { *core::ptr::addr_of_mut!(ALT) = true };
        return;
    }
    if code == 0x58 {
        let caps = unsafe { *core::ptr::addr_of!(CAPS) };
        let caps = !caps;
        unsafe { *core::ptr::addr_of_mut!(CAPS) = caps };
        crate::ps2::set_leds(caps);
        if crate::serial::VERBOSE { serial_println!("KEY CAPS {}", if caps { "on" } else { "off" }); }
        return;
    }
    if code == 0x76 {
        if crate::serial::VERBOSE { serial_println!("KEY ESC"); }
        wm::on_escape();
        return;
    }
    // Deliberate fault triggers for the exception-handler proof (F10/F11).
    if code == 0x09 {
        if crate::serial::VERBOSE { serial_println!("KEY F10 -> triggering deliberate PAGE FAULT test"); }
        crate::interrupts::trigger_page_fault_test();
    }
    if code == 0x78 {
        if crate::serial::VERBOSE { serial_println!("KEY F11 -> triggering deliberate STACK OVERFLOW test"); }
        crate::interrupts::trigger_stack_overflow_test();
    }
    // Alt held: Tab (set-2 0x0D) cycles the Alt+Tab switcher; other
    // keys are swallowed so nothing types into windows mid-chord.
    let alt = unsafe { *core::ptr::addr_of!(ALT) };
    if alt {
        if code == 0x0D {
            wm::on_alt_tab();
        }
        return;
    }
    let shift = unsafe { *core::ptr::addr_of!(SHIFT) };
    let caps = unsafe { *core::ptr::addr_of!(CAPS) };
    let ctrl = unsafe { *core::ptr::addr_of!(CTRL) };
    match map_make(code, shift, caps) {
        KeyAction::Char(ch) => {
            if crate::serial::VERBOSE { serial_println!("KEY '{ch}' (set2 make 0x{code:02X})"); }
            wm::on_key_char(ch, ctrl);
        }
        KeyAction::Backspace => {
            if crate::serial::VERBOSE { serial_println!("KEY BACKSPACE (set2 make 0x{code:02X})"); }
            wm::on_key_backspace();
        }
        KeyAction::Enter => {
            if crate::serial::VERBOSE { serial_println!("KEY ENTER (set2 make 0x{code:02X})"); }
            wm::on_key_enter();
        }
        KeyAction::None => {
            if crate::serial::VERBOSE { serial_println!("KEY UNMAPPED make=0x{code:02X}"); }
        }
    }
}
