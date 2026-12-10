//! GDT + TSS setup. The double-fault handler runs on a dedicated IST
//! stack so a stack-related triple fault/reboot cannot happen silently:
//! if the normal stack is exhausted/corrupt, the CPU switches to the IST
//! stack and our double-fault handler reports and halts instead.

use core::ptr::addr_of;
use core::ptr::addr_of_mut;
use x86_64::instructions::segmentation::{Segment, CS, DS, SS};
use x86_64::instructions::tables::load_tss;
use x86_64::structures::gdt::{Descriptor, GlobalDescriptorTable};
use x86_64::structures::tss::TaskStateSegment;
use x86_64::VirtAddr;

/// IST index used by the double-fault gate (also indexes `TSS.ist[]`).
pub const DOUBLE_FAULT_IST_INDEX: u16 = 0;

static mut TSS: TaskStateSegment = TaskStateSegment::new();
static mut GDT: GlobalDescriptorTable = GlobalDescriptorTable::new();
static mut DOUBLE_FAULT_STACK: [u8; 4096 * 5] = [0; 4096 * 5];

pub fn init() {
    unsafe {
        let stack_top = addr_of!(DOUBLE_FAULT_STACK) as u64 + (4096 * 5) as u64;
        (*addr_of_mut!(TSS)).interrupt_stack_table[DOUBLE_FAULT_IST_INDEX as usize] =
            VirtAddr::new(stack_top);

        let tss: &'static TaskStateSegment = &*addr_of!(TSS);
        let gdt = &mut *addr_of_mut!(GDT);
        let code_selector = gdt.append(Descriptor::kernel_code_segment());
        let data_selector = gdt.append(Descriptor::kernel_data_segment());
        let tss_selector = gdt.append(Descriptor::tss_segment(tss));

        let gdt_static: &'static GlobalDescriptorTable = &*addr_of!(GDT);
        gdt_static.load();

        CS::set_reg(code_selector);
        DS::set_reg(data_selector);
        SS::set_reg(data_selector);
        load_tss(tss_selector);
    }
}
