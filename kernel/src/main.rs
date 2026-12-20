//! WinRus kernel.
//!
//! Milestones, all kept working and regression-tested each step:
//! 1. Boot via the `bootloader` crate, print "WinRus" into the framebuffer.
//! 2. GDT/TSS + full IDT (double-fault on IST, exceptions report + halt),
//!    remapped PIC, PS/2 keyboard echo, PS/2 mouse cursor + clicks.
//! 3. Frame allocator from BootInfo + paged kernel heap (Box/Vec/String).
//! 4. Double-buffered framebuffer graphics: dirty-rect presents only,
//!    rectangles/gradients/lines/images/transparent text, smooth cursor,
//!    original procedural wallpaper + theme (see display.rs).
//! Windows and a filesystem are later milestones and are not started.

#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]

extern crate alloc;

mod ahci;
mod ata;
mod display;
mod e1000;
mod ac97;
mod elfload;
mod usb;
mod fs;
mod sysargs;
mod wav;
mod gdt;
mod interrupts;
mod keyboard;
mod memory;
mod mouse;
mod net;
mod netproto;
mod pci;
mod process;
mod ps2;
mod rtc;
mod serial;
mod sha256;
mod wm;

use bootloader_api::config::Mapping;
use bootloader_api::{entry_point, BootInfo, BootloaderConfig};
use x86_64::instructions::interrupts as cpu_interrupts;

/// Virtual address where physical address 0 is mapped (bootloader
/// `physical_memory` mapping). Lets the kernel walk/edit page tables.
const PHYS_MEMORY_OFFSET: u64 = 0xFFFF_8000_0000_0000;

static BOOTLOADER_CONFIG: BootloaderConfig = {
    let mut config = BootloaderConfig::new_default();
    config.kernel_stack_size = 256 * 1024;
    // Framebuffer resolution (1920x1080 minimum request) is configured
    // host-side via bootloader::BootConfig in build.rs.
    config.mappings.physical_memory = Some(Mapping::FixedAddress(PHYS_MEMORY_OFFSET));
    config
};

entry_point!(kernel_main, config = &BOOTLOADER_CONFIG);

fn kernel_main(boot_info: &'static mut BootInfo) -> ! {
    cpu_interrupts::disable();
    serial::init();
    // Stage 16.5 item 7: NXE/SMEP/SMAP when CPUID supports them
    // (paging is already on, enabled by the bootloader).
    process::paging_hardening_init();
    serial_println!("WinRus");
    serial_println!("WinRus desktop: window manager, user mode, scheduler");

    let Some(framebuffer) = boot_info.framebuffer.take() else {
        serial_println!("ERROR: BootInfo contains no framebuffer - halting (not faking success)");
        halt_forever();
    };
    let fb_info = framebuffer.info();
    let fb_buffer = framebuffer.into_buffer();
    serial_println!(
        "framebuffer: {}x{} (display init after heap; logical size, capped at {}x{})",
        fb_info.width.min(display::MAX_LOGICAL_W),
        fb_info.height.min(display::MAX_LOGICAL_H),
        display::MAX_LOGICAL_W,
        display::MAX_LOGICAL_H
    );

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
                    serial_println!(
                        "heap ready: {} MiB at 0xFFFF900000000000",
                        memory::HEAP_PAGES * 4 / 1024
                    );
                    if !memory::run_memory_tests() {
                        serial_println!("ERROR: heap self-tests FAILED - halting");
                        halt_forever();
                    }
                }
                Err(e) => {
                    serial_println!("ERROR: heap init failed: {e} - halting");
                    halt_forever();
                }
            }
        }
        None => {
            serial_println!("ERROR: BootInfo has no physical_memory_offset (bootloader config) - halting");
            halt_forever();
        }
    }

    fs::init();
    net::init();
    ac97::init(); // Stage 18: AC'97 audio if QEMU provides it
    ac97::load_volume(); // restore the saved volume from /.config
    usb::init(); // Stage 19: xHCI USB host controller (HID keyboard/tablet)

    // Display (Milestone 4): the back buffer is heap-allocated, so this
    // comes after heap init. Wallpaper + welcome text draw into the back
    // buffer, then one full present puts the scene on screen.
    display::init(fb_buffer, fb_info);
    display::with_display(|d| {
        d.draw_wallpaper_scene();
        d.cache_wallpaper();
        d.compute_blurred_wallpaper();
    });
    wm::init();
    wm::apply_saved_theme();
    wm::compose_all();
    display::with_display(|d| d.present_full());

    interrupts::pic::remap_all_masked();
    ps2::init();
    rtc::init();

    process::init_pit();
    interrupts::pic::set_irq_enabled(0, true); // PIT scheduler tick (IRQ0)
    interrupts::pic::set_irq_enabled(interrupts::KEYBOARD_IRQ, true);
    interrupts::pic::set_irq_enabled(interrupts::MOUSE_IRQ, true);
    interrupts::pic::set_irq_enabled(8, true); // RTC update interrupt
    cpu_interrupts::enable();
    let (master_mask, slave_mask) = interrupts::pic::masks();
    serial_println!(
        "PIC masks: master=0x{master_mask:02X} slave=0x{slave_mask:02X} (expect master 0xF8 = IRQ0+IRQ1+cascade on, slave 0xEF = IRQ12 on)"
    );
    serial_println!("READY: interrupts on (IRQ1 keyboard, IRQ12 mouse, RTC clock). Type / move mouse / click!");

    unsafe {
        *core::ptr::addr_of_mut!(LAST_MINUTE) = rtc::read().min;
    }
    loop {
        service_main_duties();
        net::poll();
        x86_64::instructions::hlt();
    }
}

static mut LAST_MINUTE: u8 = 0;

/// Everything the main loop must keep doing while any long-running
/// work (network waits) is in progress: advance the watchdog
/// progress counter, run user processes, drain deferred terminal/
/// browser work, and service the 1-second RTC tick (clock/carets).
/// Called by the main loop and by every network pump iteration, so
/// the UI and clock keep running during DHCP/TCP/HTTP waits (which
/// now execute here in main-loop context, never inside an IRQ).
pub fn service_main_duties() {
    process::main_progress_inc();
    process::maybe_run_user();
    process::service_apps_install();
    // Stage 18: keep the audio DMA ring filled without ever blocking.
    ac97::service();
    // Stage 19: USB event ring (HID reports).
    usb::poll();
    wm::drain_input();
    wm::service_pending();
    if interrupts::take_rtc_tick() {
        let now = rtc::read();
        wm::tick_second();
        let lm = unsafe { *core::ptr::addr_of!(LAST_MINUTE) };
        if now.min != lm {
            unsafe {
                *core::ptr::addr_of_mut!(LAST_MINUTE) = now.min;
            }
            serial_println!("RTC {:02}:{:02}:{:02}", now.hour, now.min, now.sec);
        }
    }
}

fn halt_forever() -> ! {
    cpu_interrupts::disable();
    loop {
        x86_64::instructions::hlt();
    }
}

/// Best-effort register snapshot at panic entry: stores
/// rax rbx rcx rdx rsi rdi rbp r8..r15 rax(=rsp+8) into `out`
/// (16 qwords; slot 15 is the caller's return RIP, i.e. the
/// instruction in the panicking code that called the panic path).
fn panic_snapshot(out: &mut [u64; 16]) {
    unsafe {
        core::arch::asm!(
            "mov [rdi], rax",
            "mov [rdi + 8], rbx",
            "mov [rdi + 16], rcx",
            "mov [rdi + 24], rdx",
            "mov [rdi + 32], rsi",
            "mov [rdi + 40], rdi",
            "mov [rdi + 48], rbp",
            "mov [rdi + 56], r8",
            "mov [rdi + 64], r9",
            "mov [rdi + 72], r10",
            "mov [rdi + 80], r11",
            "mov [rdi + 88], r12",
            "mov [rdi + 96], r13",
            "mov [rdi + 104], r14",
            "mov [rdi + 112], r15",
            "mov rax, [rsp]",
            "mov [rdi + 120], rax",
            in("rdi") out.as_mut_ptr(),
            out("rax") _, out("rcx") _, out("rdx") _,
            out("rsi") _, out("r8") _, out("r9") _, out("r10") _,
            out("r11") _, out("r12") _, out("r13") _, out("r14") _,
            out("r15") _,
            options(nostack),
        );
    }
}

#[panic_handler]
#[cfg(not(test))]
fn panic(info: &core::panic::PanicInfo) -> ! {
    cpu_interrupts::disable();
    serial::init();
    let mut regs = [0u64; 16];
    panic_snapshot(&mut regs);
    let rip = regs[15]; // return address into the panicking caller
    let rsp_now: u64;
    unsafe {
        core::arch::asm!("mov {}, rsp", out(reg) rsp_now, options(nomem, nostack));
    }
    let cr2 = x86_64::registers::control::Cr2::read().map(|a| a.as_u64()).unwrap_or(0);
    let cr3 = x86_64::registers::control::Cr3::read().0.start_address().as_u64();
    serial_println!("PANIC: {info}");
    serial_println!("PANIC RIP={rip:#x} RSP={rsp_now:#x} CR2={cr2:#x} CR3={cr3:#x}");
    let names = ["rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15"];
    for (i, n) in names.iter().enumerate() {
        serial_println!("PANIC {n}={:#x}", regs[i]);
    }
    // Full crash screen (Stage 16.5 item 6).
    let mut lines: alloc::vec::Vec<alloc::string::String> = alloc::vec::Vec::new();
    lines.push(alloc::format!("PANIC: {info}"));
    lines.push(alloc::format!("RIP={rip:#018x} RSP={rsp_now:#018x}"));
    lines.push(alloc::format!("CR2={cr2:#018x} CR3={cr3:#018x}"));
    for row in 0..3 {
        let b = row * 5;
        lines.push(alloc::format!(
            "{}={:#014x} {}={:#014x} {}={:#014x} {}={:#014x} {}={:#014x}",
            names[b], regs[b], names[b + 1], regs[b + 1], names[b + 2], regs[b + 2],
            names[b + 3], regs[b + 3], names[b + 4], regs[b + 4]
        ));
    }
    lines.push(alloc::string::String::from("--- last serial lines ---"));
    for l in serial::last_lines(14) {
        lines.push(l);
    }
    display::crash_screen(&lines);
    halt_forever()
}
