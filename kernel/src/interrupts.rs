//! CPU IDT (all exceptions, incl. double-fault on its IST stack) and the
//! remapped 8259 PIC. Exception handlers report to serial + the screen
//! status line and halt — errors never silently reboot (no triple fault
//! from a missing gate, and no silent restart).

use core::ptr::{addr_of, addr_of_mut};
use x86_64::instructions::interrupts;
use x86_64::instructions::port::Port;
use x86_64::registers::control::Cr2;
use x86_64::structures::idt::{InterruptDescriptorTable, InterruptStackFrame, PageFaultErrorCode};

use crate::gdt::DOUBLE_FAULT_IST_INDEX;
use crate::{display, keyboard, mouse, ps2, serial_println};

static mut IDT: InterruptDescriptorTable = InterruptDescriptorTable::new();

fn report(name: &str, frame: InterruptStackFrame, code: Option<u64>) -> ! {
    interrupts::disable();
    serial_println!(
        "EXCEPTION {name} rip={:#x} rsp={:#x} error_code={code:?}",
        frame.instruction_pointer.as_u64(),
        frame.stack_pointer.as_u64()
    );
    display::banner(name);
    loop {
        x86_64::instructions::hlt();
    }
}

macro_rules! exc {
    ($fnname:ident, $label:literal) => {
        extern "x86-interrupt" fn $fnname(frame: InterruptStackFrame) {
            report($label, frame, None)
        }
    };
}
macro_rules! exc_err {
    ($fnname:ident, $label:literal) => {
        extern "x86-interrupt" fn $fnname(frame: InterruptStackFrame, code: u64) {
            report($label, frame, Some(code))
        }
    };
}

exc!(divide_error_handler, "DIVIDE ERROR");
exc!(debug_handler, "DEBUG");
exc!(non_maskable_handler, "NMI");
exc!(breakpoint_handler, "BREAKPOINT");
exc!(overflow_handler, "OVERFLOW");
exc!(bound_handler, "BOUND RANGE");
exc!(invalid_opcode_handler, "INVALID OPCODE");
exc!(device_not_available_handler, "DEVICE NOT AVAILABLE");
exc_err!(invalid_tss_handler, "INVALID TSS");
exc_err!(segment_not_present_handler, "SEGMENT NOT PRESENT");
exc_err!(stack_segment_handler, "STACK SEGMENT FAULT");
exc_err!(protection_handler, "GENERAL PROTECTION FAULT");
exc!(x87_handler, "X87 FLOATING POINT");
exc_err!(alignment_handler, "ALIGNMENT CHECK");
extern "x86-interrupt" fn machine_check_handler(frame: InterruptStackFrame) -> ! {
    report("MACHINE CHECK", frame, None)
}
exc!(simd_handler, "SIMD FLOATING POINT");
exc!(virtualization_handler, "VIRTUALIZATION");
exc_err!(cp_protection_handler, "CP PROTECTION");
exc!(hv_injection_handler, "HV INJECTION");
exc_err!(vmm_handler, "VMM COMMUNICATION");
exc_err!(security_handler, "SECURITY EXCEPTION");

extern "x86-interrupt" fn double_fault_handler(frame: InterruptStackFrame, code: u64) -> ! {
    // IST stack: this must never fault again. Print CR2 + error code
    // first (plain serial only), then the full report.
    let cr2 = Cr2::read().map(|a| a.as_u64()).unwrap_or(0);
    serial_println!(
        "DOUBLE FAULT DETAIL cr2={cr2:#x} err={code:#x} rip={:#x} rsp={:#x}",
        frame.instruction_pointer.as_u64(),
        frame.stack_pointer.as_u64()
    );
    report("DOUBLE FAULT", frame, Some(code))
}

#[allow(dead_code)] // superseded by kernel_fault_report via fault_stub; kept for reference
extern "x86-interrupt" fn page_fault_handler(
    frame: InterruptStackFrame,
    err: PageFaultErrorCode,
) {
    interrupts::disable();
    let cr2 = Cr2::read().unwrap_or(x86_64::VirtAddr::zero()).as_u64();
    serial_println!(
        "EXCEPTION PAGE FAULT cr2={cr2:#x} err={err:?} rip={:#x} rsp={:#x}",
        frame.instruction_pointer.as_u64(),
        frame.stack_pointer.as_u64()
    );
    display::banner("PAGE FAULT");
    loop {
        x86_64::instructions::hlt();
    }
}

/// Kernel-mode #PF entry used by process::fault_stub (the stub
/// stashes err/rip/rsp into process::FAULT_* globals first).
/// Same reporting behaviour as page_fault_handler above.
#[no_mangle]
pub extern "C" fn kernel_fault_report() -> ! {
    interrupts::disable();
    let cr2 = Cr2::read().unwrap_or(x86_64::VirtAddr::zero()).as_u64();
    let (err_raw, frip, frsp) = unsafe {
        (
            *addr_of!(crate::process::FAULT_ERR),
            *addr_of!(crate::process::FAULT_RIP),
            *addr_of!(crate::process::FAULT_RSP),
        )
    };
    let err = PageFaultErrorCode::from_bits_truncate(err_raw);
    serial_println!(
        "EXCEPTION PAGE FAULT cr2={cr2:#x} err={err:?} rip={frip:#x} rsp={frsp:#x}"
    );
    display::banner("PAGE FAULT");
    loop {
        x86_64::instructions::hlt();
    }
}

// ------------------------------------------------------- fault test hooks

/// Deliberate page-fault trigger (F10): reads a canonical but certainly
/// unmapped address. The #PF handler must print EXCEPTION PAGE FAULT with
/// the CR2 value and halt (never silently reboot).
pub fn trigger_page_fault_test() -> ! {
    serial_println!("TEST: reading unmapped address 0x00007FFFFFFFFFF000 on purpose");
    let addr = 0x0000_7fff_ffff_f000u64;
    let byte = unsafe { core::ptr::read_volatile(addr as *const u8) };
    serial_println!("TEST INCONCLUSIVE: read returned {byte} (address was mapped)");
    loop {
        x86_64::instructions::hlt();
    }
}

#[inline(never)]
#[allow(unconditional_recursion)] // deliberate: this IS the stack-overflow test
fn overflow_frame(depth: u32) -> u32 {
    let mut buf = [0u8; 4096];
    unsafe {
        core::ptr::write_volatile(buf.as_mut_ptr(), (depth & 0xFF) as u8);
        core::ptr::write_volatile(buf.as_mut_ptr().add(2048), 1);
        core::ptr::write_volatile(buf.as_mut_ptr().add(4095), 2);
    }
    let below = overflow_frame(depth + 1);
    let here = unsafe { core::ptr::read_volatile(buf.as_ptr()) } as u32;
    here.wrapping_add(below)
}

/// Deliberate stack-overflow trigger (F11): 4 KiB frames until the stack
/// runs into unmapped memory; the #PF on an exhausted stack escalates to
/// a double fault, which must be taken on the IST stack and reported.
pub fn trigger_stack_overflow_test() -> ! {
    serial_println!("TEST: overflowing the stack on purpose (expect DOUBLE FAULT on IST stack)");
    let _ = overflow_frame(0);
    loop {
        x86_64::instructions::hlt();
    }
}

// -------------------------------------------------------------------- IRQs

pub const KEYBOARD_IRQ: u8 = 1;
pub const MOUSE_IRQ: u8 = 12;
pub const KEYBOARD_VECTOR: u8 = 32 + KEYBOARD_IRQ; // 33
pub const MOUSE_VECTOR: u8 = 40 + (MOUSE_IRQ - 8); // 44

extern "x86-interrupt" fn keyboard_irq_handler(_frame: InterruptStackFrame) {
    // Tiny handler: read one byte, queue it. Decoding and all WM work
    // happen in the main loop (wm::drain_input).
    if let Some(byte) = ps2::read_data_if_available() {
        crate::wm::push_scancode(byte);
    }
    pic::end_of_interrupt(KEYBOARD_IRQ);
}

extern "x86-interrupt" fn spurious7_handler(_frame: InterruptStackFrame) {
    // Classic spurious IRQ7: per PIC spec, do NOT send EOI (no interrupt
    // was actually accepted). Log it so it is visible, never silent.
    serial_println!("SPURIOUS IRQ7 (no EOI sent)");
}

extern "x86-interrupt" fn spurious15_handler(_frame: InterruptStackFrame) {
    serial_println!("SPURIOUS IRQ15");
    pic::end_of_interrupt(15);
}

extern "x86-interrupt" fn mouse_irq_handler(_frame: InterruptStackFrame) {
    // One packet is 3 bytes delivered over up to 3 IRQs; drain what's here.
    for _ in 0..3 {
        match ps2::read_mouse_data_if_available() {
            Some(byte) => mouse::on_byte(byte),
            None => break,
        }
    }
    pic::end_of_interrupt(MOUSE_IRQ);
}

pub static mut RTC_PENDING: bool = false;

extern "x86-interrupt" fn rtc_irq_handler(_frame: InterruptStackFrame) {
    let _ = crate::rtc::read_reg(0x0C); // reading Reg C acknowledges the interrupt
    unsafe {
        *core::ptr::addr_of_mut!(RTC_PENDING) = true;
    }
    pic::end_of_interrupt(8);
}

pub fn take_rtc_tick() -> bool {
    crate::serial::with_disabled(|| unsafe {
        let v = *core::ptr::addr_of!(RTC_PENDING);
        *core::ptr::addr_of_mut!(RTC_PENDING) = false;
        v
    })
}

pub fn init_idt() {
    unsafe {
        let idt = &mut *addr_of_mut!(IDT);
        idt.divide_error.set_handler_fn(divide_error_handler);
        idt.debug.set_handler_fn(debug_handler);
        idt.non_maskable_interrupt.set_handler_fn(non_maskable_handler);
        idt.breakpoint.set_handler_fn(breakpoint_handler);
        idt.overflow.set_handler_fn(overflow_handler);
        idt.bound_range_exceeded.set_handler_fn(bound_handler);
        idt.invalid_opcode.set_handler_fn(invalid_opcode_handler);
        idt.device_not_available.set_handler_fn(device_not_available_handler);
        idt.double_fault
            .set_handler_fn(double_fault_handler)
            .set_stack_index(DOUBLE_FAULT_IST_INDEX);
        idt.invalid_tss.set_handler_fn(invalid_tss_handler);
        idt.segment_not_present.set_handler_fn(segment_not_present_handler);
        idt.stack_segment_fault.set_handler_fn(stack_segment_handler);
        idt.general_protection_fault.set_handler_fn(protection_handler);
        // Stage 13: #PF goes through the fault stub (user faults are
        // turned into process crashes by the scheduler; kernel faults
        // fall back to kernel_fault_report above).
        let (timer_addr, syscall_addr, fault_addr) = crate::process::stub_addrs();
        idt.page_fault
            .set_handler_addr(x86_64::VirtAddr::new(fault_addr));
        // IRQ0 (PIT scheduler tick) -> asm timer stub.
        idt[32].set_handler_addr(x86_64::VirtAddr::new(timer_addr));
        // int 0x80 syscall gate, callable from ring 3.
        idt[0x80]
            .set_handler_addr(x86_64::VirtAddr::new(syscall_addr))
            .set_privilege_level(x86_64::PrivilegeLevel::Ring3);
        idt.x87_floating_point.set_handler_fn(x87_handler);
        idt.alignment_check.set_handler_fn(alignment_handler);
        idt.machine_check.set_handler_fn(machine_check_handler);
        idt.simd_floating_point.set_handler_fn(simd_handler);
        idt.virtualization.set_handler_fn(virtualization_handler);
        idt.cp_protection_exception.set_handler_fn(cp_protection_handler);
        idt.hv_injection_exception.set_handler_fn(hv_injection_handler);
        idt.vmm_communication_exception.set_handler_fn(vmm_handler);
        idt.security_exception.set_handler_fn(security_handler);
        idt[KEYBOARD_VECTOR].set_handler_fn(keyboard_irq_handler);
        idt[MOUSE_VECTOR].set_handler_fn(mouse_irq_handler);
        idt[39].set_handler_fn(spurious7_handler); // IRQ7 spurious
        idt[47].set_handler_fn(spurious15_handler); // IRQ15 spurious
        idt[40].set_handler_fn(rtc_irq_handler); // IRQ8 = RTC update interrupt

        let idt_static: &'static InterruptDescriptorTable = &*addr_of!(IDT);
        idt_static.load();
    }
    serial_println!("IDT loaded: all exceptions (double-fault on IST) + IRQ0 PIT + IRQ1 keyboard + IRQ12 mouse + int80 syscall");
}

// --------------------------------------------------------------------- PIC

pub mod pic {
    use super::*;
    const MASTER_CMD: u16 = 0x20;
    const MASTER_DATA: u16 = 0x21;
    const SLAVE_CMD: u16 = 0xA0;
    const SLAVE_DATA: u16 = 0xA1;
    const OFFSET_MASTER: u8 = 32;
    const OFFSET_SLAVE: u8 = 40;

    unsafe fn out(port: u16, val: u8) {
        unsafe { Port::<u8>::new(port).write(val) }
    }
    unsafe fn inp(port: u16) -> u8 {
        unsafe { Port::<u8>::new(port).read() }
    }
    unsafe fn io_wait() {
        unsafe { out(0x80, 0) };
    }

    pub fn remap_all_masked() {
        unsafe {
            let mask1 = inp(MASTER_DATA);
            let mask2 = inp(SLAVE_DATA);
            let _ = (mask1, mask2);
            out(MASTER_CMD, 0x11);
            io_wait();
            out(SLAVE_CMD, 0x11);
            io_wait();
            out(MASTER_DATA, OFFSET_MASTER);
            io_wait();
            out(SLAVE_DATA, OFFSET_SLAVE);
            io_wait();
            out(MASTER_DATA, 0x04); // slave cascade on IRQ2
            io_wait();
            out(SLAVE_DATA, 0x02); // slave identity
            io_wait();
            out(MASTER_DATA, 0x01);
            io_wait();
            out(SLAVE_DATA, 0x01);
            io_wait();
            out(MASTER_DATA, 0xFF); // mask everything for now
            out(SLAVE_DATA, 0xFF);
        }
        serial_println!("PIC remapped: master vectors 32..40, slave 40..48, all masked");
    }

    pub fn set_irq_enabled(irq: u8, enabled: bool) {
        interrupts::without_interrupts(|| unsafe {
            let (port, bit) = if irq < 8 {
                (MASTER_DATA, 1u8 << irq)
            } else {
                (SLAVE_DATA, 1u8 << (irq - 8))
            };
            let mut mask = inp(port);
            if enabled {
                mask &= !bit;
            } else {
                mask |= bit;
            }
            out(port, mask);
            if irq >= 8 && enabled {
                // Slave IRQs reach the CPU through the master's cascade
                // input (IRQ2), which must be unmasked too.
                let mut master = inp(MASTER_DATA);
                master &= !(1u8 << 2);
                out(MASTER_DATA, master);
            }
        });
    }

    pub fn masks() -> (u8, u8) {
        unsafe { (inp(MASTER_DATA), inp(SLAVE_DATA)) }
    }

    pub fn end_of_interrupt(irq: u8) {
        unsafe {
            if irq >= 8 {
                out(SLAVE_CMD, 0x20);
            }
            out(MASTER_CMD, 0x20);
        }
    }
}
