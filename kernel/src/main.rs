//! WinRus kernel - Milestone 1: boot and print "WinRus" in the framebuffer.
//!
//! What this milestone is and is not:
//! - IS: a real no_std Rust kernel ELF loaded by the `bootloader` crate.
//!   It takes the framebuffer from `BootInfo` (physical address, dimensions,
//!   stride, bytes-per-pixel, pixel format), clears it, and draws the word
//!   "WinRus" scaled and centered by writing pixels into that buffer.
//!   It also writes the same word to COM1 serial and exits QEMU cleanly
//!   via the isa-debug-exit port (0x10 = success, 0x11 = panic).
//! - IS NOT: VGA text mode (0xb8000 is never touched), interrupts,
//!   keyboard/mouse, paging/memory management owned by the kernel, a
//!   general font engine, windows, or a filesystem. Those are Milestones
//!   2-6. The glyphs below are original 8x8 bitmaps for exactly the six
//!   characters of Milestone 1; a general font (proposed: `font8x8` crate)
//!   is a decision for the next step and has NOT been added.
//!
//! Inline assembly is used only where the CPU requires it: port I/O
//! (`in`/`out`) and `hlt`.

#![no_std]
#![no_main]

use bootloader_api::info::{BootInfo, PixelFormat};
use bootloader_api::entry_point;
use core::arch::asm;
use core::fmt::Write;

// ---------------------------------------------------------------- port I/O

unsafe fn outb(port: u16, val: u8) {
    asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags));
}

unsafe fn inb(port: u16) -> u8 {
    let val: u8;
    asm!("in al, dx", in("dx") port, out("al") val, options(nomem, nostack, preserves_flags));
    val
}

unsafe fn out32(port: u16, val: u32) {
    asm!("out dx, eax", in("dx") port, in("eax") val, options(nomem, nostack, preserves_flags));
}

fn halt_loop() -> ! {
    loop {
        unsafe {
            asm!("hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

// ------------------------------------------------------------- serial COM1

const COM1: u16 = 0x3F8;

struct Serial;

impl Serial {
    fn init(&mut self) {
        unsafe {
            outb(COM1 + 1, 0x00); // disable all interrupts
            outb(COM1 + 3, 0x80); // enable DLAB (set baud rate divisor)
            outb(COM1, 0x01); // divisor low: 1 -> 115200 baud
            outb(COM1 + 1, 0x00); // divisor high
            outb(COM1 + 3, 0x03); // 8 bits, no parity, one stop bit
            outb(COM1 + 2, 0xC7); // enable FIFO, clear, 14-byte threshold
            outb(COM1 + 4, 0x0B); // DTR + RTS + OUT2
        }
    }

    fn write_byte(&mut self, byte: u8) {
        unsafe {
            while inb(COM1 + 5) & 0x20 == 0 {}
            outb(COM1, byte);
        }
    }

    fn write_str(&mut self, s: &str) {
        for b in s.bytes() {
            if b == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(b);
        }
    }
}

impl Write for Serial {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        Serial::write_str(self, s);
        Ok(())
    }
}

// ------------------------------------------------------------- framebuffer

/// Original 8x8 bitmaps ('#' = lit pixel) for the Milestone 1 characters.
/// General text rendering awaits the font decision for the next step.
fn glyph(c: u8) -> [&'static str; 8] {
    match c {
        b'W' => [
            "#......#",
            "#......#",
            "#......#",
            "#..##..#",
            "#..##..#",
            "#.#..#.#",
            "##....##",
            "........",
        ],
        b'i' => [
            "...#....",
            "........",
            "...#....",
            "...#....",
            "...#....",
            "...#....",
            "...#....",
            "...#....",
        ],
        b'n' => [
            "........",
            "........",
            "#######.",
            "#.....#.",
            "#.....#.",
            "#.....#.",
            "#.....#.",
            "#.....#.",
        ],
        b'R' => [
            "######..",
            "#.....#.",
            "#.....#.",
            "######..",
            "#.#.....",
            "#..#....",
            "#...#...",
            "#....#..",
        ],
        b'u' => [
            "........",
            "........",
            "#.....#.",
            "#.....#.",
            "#.....#.",
            "#.....#.",
            "#.....#.",
            ".#####..",
        ],
        b's' => [
            "........",
            "........",
            ".####...",
            "#.......",
            ".####...",
            ".....#..",
            "#....#..",
            ".####...",
        ],
        _ => ["........"; 8], // space and anything else: blank in Milestone 1
    }
}

fn write_pixel(
    buffer: &mut [u8],
    stride: usize,
    bpp: usize,
    format: PixelFormat,
    x: usize,
    y: usize,
    (r, g, b): (u8, u8, u8),
) {
    let idx = (y * stride + x) * bpp;
    if idx + bpp > buffer.len() {
        return;
    }
    let px = &mut buffer[idx..idx + bpp];
    match format {
        PixelFormat::Rgb => {
            px[0] = r;
            if bpp > 1 { px[1] = g; }
            if bpp > 2 { px[2] = b; }
        }
        PixelFormat::Bgr => {
            px[0] = b;
            if bpp > 1 { px[1] = g; }
            if bpp > 2 { px[2] = r; }
        }
        PixelFormat::U8 => {
            // Grayscale approximation.
            px[0] = ((r as u16 + g as u16 + b as u16) / 3) as u8;
        }
        PixelFormat::Unknown { red_position, green_position, blue_position } => {
            let mut v: u32 = ((r as u32) << red_position)
                | ((g as u32) << green_position)
                | ((b as u32) << blue_position);
            for byte in px.iter_mut() {
                *byte = (v & 0xFF) as u8;
                v >>= 8;
            }
        }
        _ => {}
    }
}

/// Draw `text` centered in the BootInfo framebuffer. Returns true on success.
fn draw_text_centered(boot_info: &mut BootInfo, text: &str) -> bool {
    let serial = &mut Serial;
    let Some(framebuffer) = boot_info.framebuffer.as_mut() else {
        let _ = writeln!(serial, "ERROR: BootInfo contains no framebuffer");
        return false;
    };
    let info = framebuffer.info();
    let _ = writeln!(
        serial,
        "framebuffer: {}x{} stride={} bytes_per_pixel={} pixel_format={:?} byte_len={}",
        info.width, info.height, info.stride, info.bytes_per_pixel, info.pixel_format, info.byte_len
    );
    if info.width == 0 || info.height == 0 || info.bytes_per_pixel == 0 {
        let _ = writeln!(serial, "ERROR: framebuffer has zero dimensions");
        return false;
    }

    let buffer = framebuffer.buffer_mut();
    // Black background (0 is black in Rgb/Bgr/U8 layouts).
    for byte in buffer.iter_mut() {
        *byte = 0;
    }

    const GLYPH_W: usize = 8;
    const GLYPH_H: usize = 8;
    let text_w_native = text.len() * GLYPH_W;
    // Integer scale that fits comfortably with margin; at least 1.
    let scale_x = info.width / (text_w_native + GLYPH_W);
    let scale_y = info.height / (GLYPH_H * 3);
    let scale = scale_x.min(scale_y).max(1).min(12);

    let text_w = text_w_native * scale;
    let text_h = GLYPH_H * scale;
    if info.width < text_w || info.height < text_h {
        let _ = writeln!(serial, "ERROR: framebuffer too small for text");
        return false;
    }
    let x0 = (info.width - text_w) / 2;
    let y0 = (info.height - text_h) / 2;

    for (ci, ch) in text.bytes().enumerate() {
        let rows = glyph(ch);
        for (gy, row) in rows.iter().enumerate() {
            for (gx, bit) in row.bytes().enumerate() {
                if bit != b'#' {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        write_pixel(
                            buffer,
                            info.stride,
                            info.bytes_per_pixel,
                            info.pixel_format,
                            x0 + ci * GLYPH_W * scale + gx * scale + dx,
                            y0 + gy * scale + dy,
                            (255, 255, 255),
                        );
                    }
                }
            }
        }
    }
    true
}

// --------------------------------------------------------------- QEMU exit

#[derive(Clone, Copy)]
#[repr(u32)]
enum QemuExitCode {
    Success = 0x10,
    Failed = 0x11,
}

fn exit_qemu(code: QemuExitCode) -> ! {
    unsafe {
        out32(0xf4, code as u32);
    }
    halt_loop()
}

// ------------------------------------------------------------------- entry

entry_point!(kernel_main);

fn kernel_main(boot_info: &'static mut BootInfo) -> ! {
    let mut serial = Serial;
    serial.init();

    serial.write_str("WinRus\n");
    let drew = draw_text_centered(boot_info, "WinRus");
    if drew {
        let _ = writeln!(serial, "drew \"WinRus\" into the BootInfo framebuffer");
        exit_qemu(QemuExitCode::Success);
    } else {
        let _ = writeln!(serial, "FAILED to draw into framebuffer");
        exit_qemu(QemuExitCode::Failed);
    }
}

/// Panic handler: report on serial, then exit QEMU with the failure code.
#[panic_handler]
#[cfg(not(test))]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut serial = Serial;
    serial.init();
    let _ = writeln!(serial, "PANIC: {info}");
    exit_qemu(QemuExitCode::Failed)
}
