//! WinRus kernel.
//!
//! Milestone 1 (kept working): boots via the `bootloader` crate and prints
//! "WinRus" into the BootInfo framebuffer.
//! Milestone 2 (this file): GDT/TSS + full IDT (double-fault on a dedicated
//! IST stack, all exceptions report and halt — no silent reboots), remapped
//! PIC, PS/2 keyboard typed echo with backspace/enter, PS/2 mouse cursor
//! with left/right click detection. Memory management owned by the kernel,
//! windows and a filesystem are the later milestones and are not started.

#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]

extern crate alloc;

mod console;
mod gdt;
mod interrupts;
mod keyboard;
mod memory;
mod mouse;
mod ps2;
mod serial;

use bootloader_api::config::Mapping;
use bootloader_api::{entry_point, BootInfo, BootloaderConfig};
use x86_64::instructions::interrupts as cpu_interrupts;

/// Virtual address where physical address 0 is mapped (bootloader
/// `physical_memory` mapping). Lets the kernel walk/edit page tables.
const PHYS_MEMORY_OFFSET: u64 = 0xFFFF_8000_0000_0000;

static BOOTLOADER_CONFIG: BootloaderConfig = {
    let mut config = BootloaderConfig::new_default();
    config.kernel_stack_size = 256 * 1024;
    config.mappings.physical_memory = Some(Mapping::FixedAddress(PHYS_MEMORY_OFFSET));
    config
};

entry_point!(kernel_main, config = &BOOTLOADER_CONFIG);

fn kernel_main(boot_info: &'static mut BootInfo) -> ! {
    cpu_interrupts::disable();
    serial::init();
    serial_println!("WinRus");
    serial_println!("Milestone 3: memory management (frame allocator + heap)");

    // Framebuffer console first, so even early failures can be displayed.
    let Some(framebuffer) = boot_info.framebuffer.take() else {
        serial_println!("ERROR: BootInfo contains no framebuffer - halting (not faking success)");
        halt_forever();
    };
    let fb_info = framebuffer.info();
    let fb_buffer = framebuffer.into_buffer();
    console::init(fb_buffer, fb_info);
    console::with_console(|con| {
        let (w, h) = con.dimensions();
        con.clear_screen();
        con.write_str("WinRus\n");
        con.write_str("Milestone 3: memory management\n");
        con.write_str("Type here. Backspace + Enter work. Move mouse, watch clicks below.\n");
        serial_println!("console: framebuffer {w}x{h}, text ready");
        con.mouse_draw();
    });

    // Load GDT/IDT *before* memory init so any early fault is reported
    // by our handlers instead of silently triple-faulting.
    gdt::init();
    serial_println!("GDT/TSS loaded (double-fault IST stack)");
    interrupts::init_idt();

    // Milestone 3: physical frames from the BootInfo map + heap paging.
    memory::init_frame_allocator(&boot_info.memory_regions);
    match boot_info.physical_memory_offset.take() {
        Some(offset) => {
            match memory::init_heap(offset) {
                Ok(()) => {
                    serial_println!("heap ready: 1 MiB at 0xFFFF900000000000");
                    if memory::run_memory_tests() {
                        console::status("HEAP OK: alloc/free/reuse tests pass", console::GREEN);
                    } else {
                        serial_println!("ERROR: heap self-tests FAILED - halting");
                        console::banner("HEAP TESTS FAILED");
                        halt_forever();
                    }
                }
                Err(e) => {
                    serial_println!("ERROR: heap init failed: {e} - halting");
                    console::banner("HEAP INIT FAILED");
                    halt_forever();
                }
            }
        }
        None => {
            serial_println!("ERROR: BootInfo has no physical_memory_offset (bootloader config) - halting");
            console::banner("NO PHYS MEM OFFSET");
            halt_forever();
        }
    }

    interrupts::pic::remap_all_masked();
    ps2::init();

    interrupts::pic::set_irq_enabled(interrupts::KEYBOARD_IRQ, true);
    interrupts::pic::set_irq_enabled(interrupts::MOUSE_IRQ, true);
    cpu_interrupts::enable();
    let (master_mask, slave_mask) = interrupts::pic::masks();
    serial_println!(
        "PIC masks: master=0x{master_mask:02X} slave=0x{slave_mask:02X} (expect master 0xF9 = IRQ1+cascade on, slave 0xEF = IRQ12 on)"
    );
    serial_println!("READY: interrupts on (IRQ1 keyboard, IRQ12 mouse). Type / move mouse / click!");
    console::status("READY: type, move mouse, click", console::GREEN);

    loop {
        x86_64::instructions::hlt();
    }
}

fn halt_forever() -> ! {
    cpu_interrupts::disable();
    loop {
        x86_64::instructions::hlt();
    }
}

#[panic_handler]
#[cfg(not(test))]
fn panic(info: &core::panic::PanicInfo) -> ! {
    cpu_interrupts::disable();
    serial::init();
    serial_println!("PANIC: {info}");
    console::banner("PANIC - see serial log");
    halt_forever()
}
