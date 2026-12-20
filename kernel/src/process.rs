//! Stage 13: user-mode processes.
//!
//! Each process gets its own page tables (kernel half shared, user
//! half private), a ring-3 context saved in a `UserContext`, and a
//! kernel stack (TSS RSP0 while it runs). Entry to ring 3 is via the
//! `user_trampoline` asm stub (iretq); leaving ring 3 happens via:
//!   - `int 0x80` syscall gate (DPL 3) -> `syscall_stub` saves the
//!     context and jumps to `scheduler_resume`, which dispatches.
//!   - PIT timer IRQ0 -> `timer_stub` saves the context and calls
//!     `scheduler_on_timer` (100ms slices, round-robin preemption).
//!   - #PF while in user mode -> `fault_stub` saves the context and
//!     the process is terminated (reported, never a kernel panic).
//! When no process is runnable, `scheduler_resume` returns on the
//! saved kernel stack to the main loop (CR3 restored to kernel).
//!
//! Syscall ABI (numbers in rax, args rdi/rsi/rdx, result in rax):
//!   0 exit(code) · 1 write(fd=1, ptr, len) · 2 open(path,len)->fd
//!   3 read(fd, buf, cap)->n · 4 close(fd) · 5 yield · 6 getpid
//!   7 spawn_count()->total spawned so far
//! Pointers are validated against the process's mapped ranges.

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::global_asm;
use core::ptr::addr_of_mut;
use x86_64::registers::control::{Cr2, Cr3};
use x86_64::structures::paging::frame::PhysFrame;
use x86_64::PhysAddr;

use crate::{serial_println, PHYS_MEMORY_OFFSET};

static HELLO_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/hello.elf"));
static ECHO_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/echo.elf"));
static IOTEST_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/iotest.elf"));
static APITEST_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/apitest.elf"));
static CLOCK_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/clock.elf"));
static SNAKE_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/snake.elf"));
static VIEWER_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/viewer.elf"));
static SOUND_ELF: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sound.elf"));

pub const USER_BASE: u64 = 0x4000_0000;
pub const USER_END: u64 = 0x6000_0000;
const STACK_TOP: u64 = 0x5000_0000;
const STACK_PAGES: u64 = 64; // 256 KiB user stack
const USER_HEAP_BASE: u64 = 0x4400_0000; // mmap bump region (below the stack)
const MAX_PROCS: usize = 4;
const SLICE_TICKS: u32 = 10; // 100 ms at 100 Hz

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UserContext {
    pub regs: [u64; 15], // rax rbx rcx rdx rsi rdi rbp r8..r15
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
    pub cr3: u64,
    pub err: u64,
    pub cr2: u64,
}

impl UserContext {
    const fn zeroed() -> Self {
        UserContext {
            regs: [0; 15],
            rip: 0,
            cs: 0,
            rflags: 0,
            rsp: 0,
            ss: 0,
            cr3: 0,
            err: 0,
            cr2: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ProcState {
    Ready,
    Running,
    /// Waiting (sleep deadline or other event): not runnable until woken.
    Blocked,
    Exited,
}

impl core::fmt::Debug for ProcState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            ProcState::Ready => "Ready",
            ProcState::Running => "Running",
            ProcState::Blocked => "Blocked",
            ProcState::Exited => "Exited",
        };
        f.write_str(s)
    }
}

/// One open file descriptor (Stage 17): path, byte offset and mode.
#[derive(Clone)]
pub struct Fd {
    path: String,
    offset: usize,
    write: bool,
    // Writes are buffered and flushed once on close: a tiny write would
    // otherwise reallocate the whole file every time (and fragment it
    // past the 4-extent limit). Capped by MAX_IO.
    buf: alloc::vec::Vec<u8>,
}

pub struct Process {
    pid: u32,
    name: String,
    ctx: UserContext,
    state: ProcState,
    exit_code: i64,
    crashed: bool,
    kernel_stack_top: u64,
    // Owned kernel stack (freed when the slot is reaped; was leaked).
    kstack: alloc::boxed::Box<[u8]>,
    ranges: Vec<(u64, u64)>,
    fds: [Option<Fd>; 4],
    out_lines: Vec<String>,
    window_id: u32,
    timeslice: u32,
    slices: u32,
    // Stage 17 additions.
    keyq: alloc::collections::VecDeque<i64>, // keys typed into its window
    wake_at: u64,                           // PIT tick deadline for Blocked
    heap_next: u64,                         // next mmap VA (bump)
    heap_used: u64,                         // total mmap bytes
}

static mut PROCS: [Option<Process>; MAX_PROCS] = [None, None, None, None];
static mut CURRENT_IDX: i32 = -1;
static mut NEXT_PID: u32 = 1;
static mut PIT_TICKS: u64 = 0;
static mut RESUME_COUNT: u64 = 0;
static mut KERNEL_CR3: u64 = 0;

// Globals touched by the asm stubs (must keep these exact names).
#[no_mangle]
pub static mut CUR_CTX: *mut UserContext = core::ptr::null_mut();
#[no_mangle]
pub static mut SCHED_RSP: u64 = 0;
#[no_mangle]
pub static mut SWITCH_REASON: u64 = 0;
#[no_mangle]
pub static mut IN_USER: u64 = 0;
#[no_mangle]
pub static mut FAULT_ERR: u64 = 0;
#[no_mangle]
pub static mut FAULT_RIP: u64 = 0;
#[no_mangle]
pub static mut FAULT_RSP: u64 = 0;
/// Callee-saved kernel registers parked by the asm resume wrapper
/// (order: r15, r14, r13, r12, rbp, rbx — stack order in the trampoline).
#[no_mangle]
pub static mut SAVED_REGS: [u64; 6] = [0; 6];
/// Decision from scheduler_resume_inner: -2 = return to kernel,
/// otherwise the process index to enter next.
#[no_mangle]
pub static mut NEXT_PROC: i64 = -2;
#[no_mangle]
pub static mut NEXT_CTX: u64 = 0;
#[no_mangle]
pub static mut NEXT_CR3: u64 = 0;

extern "C" {
    // Typed as returning on purpose: the asm never returns by `ret`
    // (it iretq's away and control comes back via scheduler_resume's
    // ret), but typing it as returning prevents sibling-call
    // optimization from dropping the return address we rely on.
    fn user_trampoline(ctx: *mut UserContext, cr3: u64);
    fn timer_stub();
    fn syscall_stub();
    fn fault_stub();
}

pub fn stub_addrs() -> (u64, u64, u64) {
    (
        timer_stub as *const () as usize as u64,
        syscall_stub as *const () as usize as u64,
        fault_stub as *const () as usize as u64,
    )
}

global_asm!(r#"
    .global user_trampoline
    .global syscall_stub
    .global timer_stub
    .global fault_stub

user_trampoline:
    cli
    jmp user_trampoline_body
    .global user_trampoline_body
user_trampoline_body:
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    mov qword ptr [rip + SCHED_RSP], rsp
    mov qword ptr [rip + IN_USER], 1
    mov r10, rdi
    mov rax, rsi
    mov cr3, rax
    push qword ptr [r10 + 152]
    push qword ptr [r10 + 144]
    push qword ptr [r10 + 136]
    push qword ptr [r10 + 128]
    push qword ptr [r10 + 120]
    mov rax, [r10 + 0]
    mov rbx, [r10 + 8]
    mov rcx, [r10 + 16]
    mov rdx, [r10 + 24]
    mov rsi, [r10 + 32]
    mov rdi, [r10 + 40]
    mov rbp, [r10 + 48]
    mov r8, [r10 + 56]
    mov r9, [r10 + 64]
    mov r11, [r10 + 80]
    mov r12, [r10 + 88]
    mov r13, [r10 + 96]
    mov r14, [r10 + 104]
    mov r15, [r10 + 112]
    mov r10, [r10 + 72]
    iretq

syscall_stub:
    push r10
    mov r10, qword ptr [rip + CUR_CTX]
    mov [r10 + 0], rax
    mov [r10 + 8], rbx
    mov [r10 + 16], rcx
    mov [r10 + 24], rdx
    mov [r10 + 32], rsi
    mov [r10 + 40], rdi
    mov [r10 + 48], rbp
    mov [r10 + 56], r8
    mov [r10 + 64], r9
    mov [r10 + 80], r11
    mov [r10 + 88], r12
    mov [r10 + 96], r13
    mov [r10 + 104], r14
    mov [r10 + 112], r15
    mov rax, qword ptr [rsp]
    mov [r10 + 72], rax
    mov rax, qword ptr [rsp + 8]
    mov [r10 + 120], rax
    mov rax, qword ptr [rsp + 16]
    mov [r10 + 128], rax
    mov rax, qword ptr [rsp + 24]
    mov [r10 + 136], rax
    mov rax, qword ptr [rsp + 32]
    mov [r10 + 144], rax
    mov rax, qword ptr [rsp + 40]
    mov [r10 + 152], rax
    mov qword ptr [rip + SWITCH_REASON], 0
    mov qword ptr [rip + IN_USER], 0
    mov rsp, qword ptr [rip + SCHED_RSP]
    jmp scheduler_resume

    .global scheduler_resume
scheduler_resume:
    mov rax, qword ptr [rsp]
    mov qword ptr [rip + SAVED_REGS], rax
    mov rax, qword ptr [rsp + 8]
    mov qword ptr [rip + SAVED_REGS + 8], rax
    mov rax, qword ptr [rsp + 16]
    mov qword ptr [rip + SAVED_REGS + 16], rax
    mov rax, qword ptr [rsp + 24]
    mov qword ptr [rip + SAVED_REGS + 24], rax
    mov rax, qword ptr [rsp + 32]
    mov qword ptr [rip + SAVED_REGS + 32], rax
    mov rax, qword ptr [rsp + 40]
    mov qword ptr [rip + SAVED_REGS + 40], rax
    add rsp, 48
    call scheduler_resume_inner
    mov rax, qword ptr [rip + SAVED_REGS]
    mov r15, rax
    mov rax, qword ptr [rip + SAVED_REGS + 8]
    mov r14, rax
    mov rax, qword ptr [rip + SAVED_REGS + 16]
    mov r13, rax
    mov rax, qword ptr [rip + SAVED_REGS + 24]
    mov r12, rax
    mov rax, qword ptr [rip + SAVED_REGS + 32]
    mov rbp, rax
    mov rax, qword ptr [rip + SAVED_REGS + 40]
    mov rbx, rax
    cmp qword ptr [rip + NEXT_PROC], -2
    je .Lresume_ret
    mov rdi, qword ptr [rip + NEXT_CTX]
    mov rsi, qword ptr [rip + NEXT_CR3]
    jmp user_trampoline_body
.Lresume_ret:
    sti
    ret

timer_stub:
    cmp qword ptr [rip + IN_USER], 0
    je .Ltimer_kernel
    push r10
    mov r10, qword ptr [rip + CUR_CTX]
    mov [r10 + 0], rax
    mov [r10 + 8], rbx
    mov [r10 + 16], rcx
    mov [r10 + 24], rdx
    mov [r10 + 32], rsi
    mov [r10 + 40], rdi
    mov [r10 + 48], rbp
    mov [r10 + 56], r8
    mov [r10 + 64], r9
    mov [r10 + 80], r11
    mov [r10 + 88], r12
    mov [r10 + 96], r13
    mov [r10 + 104], r14
    mov [r10 + 112], r15
    mov rax, qword ptr [rsp]
    mov [r10 + 72], rax
    mov rax, qword ptr [rsp + 8]
    mov [r10 + 120], rax
    mov rax, qword ptr [rsp + 16]
    mov [r10 + 128], rax
    mov rax, qword ptr [rsp + 24]
    mov [r10 + 136], rax
    mov rax, qword ptr [rsp + 32]
    mov [r10 + 144], rax
    mov rax, qword ptr [rsp + 40]
    mov [r10 + 152], rax
    mov rdi, r10
    call scheduler_on_timer
    test rax, rax
    je .Ltimer_to_kernel
    mov r10, rax
    push qword ptr [r10 + 152]
    push qword ptr [r10 + 144]
    push qword ptr [r10 + 136]
    push qword ptr [r10 + 128]
    push qword ptr [r10 + 120]
    mov rax, [r10 + 160]
    mov cr3, rax
    mov rax, [r10 + 0]
    mov rbx, [r10 + 8]
    mov rcx, [r10 + 16]
    mov rdx, [r10 + 24]
    mov rsi, [r10 + 32]
    mov rdi, [r10 + 40]
    mov rbp, [r10 + 48]
    mov r8, [r10 + 56]
    mov r9, [r10 + 64]
    mov r11, [r10 + 80]
    mov r12, [r10 + 88]
    mov r13, [r10 + 96]
    mov r14, [r10 + 104]
    mov r15, [r10 + 112]
    mov r10, [r10 + 72]
    iretq
.Ltimer_to_kernel:
    mov qword ptr [rip + SWITCH_REASON], 4
    mov qword ptr [rip + IN_USER], 0
    mov rsp, qword ptr [rip + SCHED_RSP]
    jmp scheduler_resume
.Ltimer_kernel:
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov rdi, rsp
    call pit_kernel_tick
    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    pop rax
    iretq

fault_stub:
    cmp qword ptr [rip + IN_USER], 0
    je .Lfault_kernel
    push r10
    mov r10, qword ptr [rip + CUR_CTX]
    mov [r10 + 0], rax
    mov [r10 + 8], rbx
    mov [r10 + 16], rcx
    mov [r10 + 24], rdx
    mov [r10 + 32], rsi
    mov [r10 + 40], rdi
    mov [r10 + 48], rbp
    mov [r10 + 56], r8
    mov [r10 + 64], r9
    mov [r10 + 80], r11
    mov [r10 + 88], r12
    mov [r10 + 96], r13
    mov [r10 + 104], r14
    mov [r10 + 112], r15
    mov rax, qword ptr [rsp]
    mov [r10 + 72], rax
    mov rax, qword ptr [rsp + 8]
    mov [r10 + 168], rax
    mov rax, qword ptr [rsp + 16]
    mov [r10 + 120], rax
    mov rax, qword ptr [rsp + 24]
    mov [r10 + 128], rax
    mov rax, qword ptr [rsp + 32]
    mov [r10 + 136], rax
    mov rax, qword ptr [rsp + 40]
    mov [r10 + 144], rax
    mov rax, qword ptr [rsp + 48]
    mov [r10 + 152], rax
    mov qword ptr [rip + SWITCH_REASON], 2
    mov qword ptr [rip + IN_USER], 0
    mov rsp, qword ptr [rip + SCHED_RSP]
    jmp scheduler_resume
.Lfault_kernel:
    mov r10, qword ptr [rsp]
    mov qword ptr [rip + FAULT_ERR], r10
    mov r10, qword ptr [rsp + 8]
    mov qword ptr [rip + FAULT_RIP], r10
    mov r10, qword ptr [rsp + 32]
    mov qword ptr [rip + FAULT_RSP], r10
    call kernel_fault_report
    iretq
"#);

// ------------------------------------------------------------------ helpers

fn proc_mut(idx: usize) -> &'static mut Process {
    unsafe {
        let arr = &mut *addr_of_mut!(PROCS);
        arr[idx].as_mut().expect("process slot occupied")
    }
}
fn proc_ref(idx: usize) -> &'static Process {
    unsafe {
        let arr = &*addr_of_mut!(PROCS);
        arr[idx].as_ref().expect("process slot occupied")
    }
}
fn proc_slot(idx: usize) -> Option<&'static Process> {
    unsafe { (*addr_of_mut!(PROCS))[idx].as_ref() }
}
fn ctx_ptr(idx: usize) -> *mut UserContext {
    let p = proc_mut(idx);
    core::ptr::addr_of_mut!((*p).ctx)
}
fn current_idx() -> i32 {
    unsafe { *addr_of_mut!(CURRENT_IDX) }
}
fn set_current(idx: i32) {
    unsafe {
        *addr_of_mut!(CURRENT_IDX) = idx;
        *addr_of_mut!(CUR_CTX) = if idx >= 0 {
            ctx_ptr(idx as usize)
        } else {
            core::ptr::null_mut()
        };
    }
}
fn pick_any_ready() -> Option<usize> {
    (0..MAX_PROCS).find(|&i| matches!(proc_slot(i).map(|p| p.state), Some(ProcState::Ready)))
}
fn pick_next_from(from: i32) -> Option<usize> {
    if from >= 0 {
        for k in 1..=MAX_PROCS {
            let i = ((from as usize) + k) % MAX_PROCS;
            if matches!(proc_slot(i).map(|p| p.state), Some(ProcState::Ready)) {
                return Some(i);
            }
        }
        None
    } else {
        pick_any_ready()
    }
}
fn prepare_enter(idx: usize) {
    set_current(idx as i32);
    let (cr3, kstack) = {
        let p = proc_mut(idx);
        p.state = ProcState::Running;
        p.timeslice = 0;
        (p.ctx.cr3, p.kernel_stack_top)
    };
    crate::gdt::set_rsp0(kstack);
    unsafe {
        *addr_of_mut!(NEXT_CTX) = ctx_ptr(idx) as u64;
        *addr_of_mut!(NEXT_CR3) = cr3;
        *addr_of_mut!(NEXT_PROC) = idx as i64;
    }
}

#[inline(never)]
fn enter_and_run(idx: usize) {
    prepare_enter(idx);
    let cr3 = proc_ref(idx).ctx.cr3;
    let ctx = ctx_ptr(idx);
    unsafe { user_trampoline(ctx, cr3) }
    // Reached only via scheduler_resume's ret back to the call above.
    core::hint::black_box(());
}

const FRAME_MASK: u64 = 0x000F_FFFF_FFFF_F000;

fn free_frame_phys(phys: u64) {
    if phys != 0 {
        crate::memory::free_frame(PhysFrame::containing_address(PhysAddr::new(phys)));
    }
}

/// Free a dead process's private page-table subtree: leaf frames,
/// PT frames, the PD frame, the cloned PDPT frame and the PML4
/// frame. Only PDPT[1] (VA 0x40000000..0x80000000, the user range)
/// is walked - every other entry in the cloned tables points at
/// shared kernel tables that must NOT be freed.
fn free_user_tables(cr3: u64) {
    unsafe {
        let pml4 = phys_to_virt(cr3) as *const u64;
        let e0 = *pml4;
        if e0 & 1 != 0 {
            let pdpt_phys = e0 & FRAME_MASK;
            let pdpt = phys_to_virt(pdpt_phys) as *const u64;
            let e1 = *pdpt.add(1);
            if e1 & 1 != 0 {
                let pd_phys = e1 & FRAME_MASK;
                let pd = phys_to_virt(pd_phys) as *const u64;
                for di in 0..512 {
                    let de = *pd.add(di);
                    if de & 1 == 0 {
                        continue;
                    }
                    if de & 0x80 != 0 {
                        // 2 MiB huge page (never created by map_page,
                        // but free defensively if present).
                        free_frame_phys(de & FRAME_MASK);
                        continue;
                    }
                    let pt_phys = de & FRAME_MASK;
                    let pt = phys_to_virt(pt_phys) as *const u64;
                    for ti in 0..512 {
                        let le = *pt.add(ti);
                        if le & 1 != 0 {
                            free_frame_phys(le & FRAME_MASK);
                        }
                    }
                    free_frame_phys(pt_phys);
                }
                free_frame_phys(pd_phys);
            }
            free_frame_phys(pdpt_phys);
        }
        free_frame_phys(cr3);
    }
}

/// Free every Exited process slot: cache its output for its window,
/// free user frames/page tables (via the PDPT[1] walk) and drop the
/// Process (freeing its kernel stack, name, ranges and output vec).
/// Without this, boots died after 4 spawns (MAX_PROCS slots leaked).
fn reap_exited() {
    let cur = current_idx();
    for i in 0..MAX_PROCS {
        if cur == i as i32 {
            continue;
        }
        let exited = matches!(proc_slot(i).map(|p| p.state), Some(ProcState::Exited));
        if !exited {
            continue;
        }
        let proc = unsafe { (*addr_of_mut!(PROCS))[i].take() };
        if let Some(p) = proc {
            crate::wm::cache_user_app_output(p.window_id, &p.out_lines);
            let pid = p.pid;
            let name = p.name.clone();
            free_user_tables(p.ctx.cr3);
            serial_println!("USER REAPED pid={pid} '{name}' (slot, frames, tables, kstack freed)");
            serial_println!("SLOT free idx={i} pid={pid} '{name}'");
            // p drops here: kstack Box, name, ranges, out_lines freed.
        }
    }
}

/// Called from the kernel main loop: run user processes while any
/// are runnable. Returns when all have exited (or every 50 syscalls,
/// so the main loop keeps servicing the clock/input-driven redraws).
pub fn maybe_run_user() {
    reap_exited();
    if current_idx() >= 0 {
        return;
    }
    if let Some(next) = pick_any_ready() {
        enter_and_run(next);
    }
}

fn restore_kernel_cr3() {
    let k = unsafe { *addr_of_mut!(KERNEL_CR3) };
    if k != 0 {
        unsafe {
            Cr3::write(
                PhysFrame::containing_address(PhysAddr::new(k)),
                x86_64::registers::control::Cr3Flags::empty(),
            );
        }
    }
}

// ------------------------------------------------------------------ PIT

pub fn init_pit() {
    unsafe {
        *addr_of_mut!(KERNEL_CR3) = Cr3::read().0.start_address().as_u64();
    }
    unsafe {
        use x86_64::instructions::port::Port;
        Port::<u8>::new(0x43).write(0x36);
        Port::<u8>::new(0x40).write((11932u32 & 0xFF) as u8);
        Port::<u8>::new(0x40).write(((11932u32 >> 8) & 0xFF) as u8);
    }
    serial_println!("PIT0 init: 100 Hz scheduler tick (IRQ0)");
}

/// Incremented by the kernel main loop (and by network waits while
/// they service events). The timer IRQ compares it against its last
/// seen value: if it stops changing for 5 s of ticks, the main loop
/// is stalled even though the guest is still taking interrupts.
static mut MAIN_PROGRESS: u64 = 0;
static mut HB_LAST_PROGRESS: u64 = 0;
static mut HB_LAST_TICK: u64 = 0;
static mut HB_WARNED: bool = false;

pub fn main_progress_inc() {
    unsafe {
        *addr_of_mut!(MAIN_PROGRESS) = MAIN_PROGRESS.wrapping_add(1);
    }
}

/// Called on every PIT tick (100 Hz) from both timer paths.
/// Prints "HB n" once per second, independent of the main loop, and
/// reports a main-loop stall once per episode with the interrupted
/// code's RIP/RSP. This distinguishes "guest stalled" (HB keeps
/// coming, WATCHDOG fires) from "guest slow/dead" (no HB at all).
fn heartbeat_tick(rip_rsp: Option<(u64, u64)>) {
    let now = unsafe { *addr_of_mut!(PIT_TICKS) };
    // Stage 17: wake sleep()ing processes whose deadline passed.
    wake_sleepers(now);
    // Stage 18: keep the audio DMA ring filled from the timer too
    // (the main loop services it as well); every 10 ms is plenty.
    if now % 10 == 0 {
        crate::ac97::service_tick();
    }
    if now % 100 == 0 {
        crate::serial_println!("HB {}", now / 100);
    }
    if now % 1000 == 0 {
        crate::serial_println!("MAXOFF {} cycles", crate::serial::take_max_disabled_cycles());
    }
    let prog = unsafe { *addr_of_mut!(MAIN_PROGRESS) };
    unsafe {
        if prog != *addr_of_mut!(HB_LAST_PROGRESS) {
            *addr_of_mut!(HB_LAST_PROGRESS) = prog;
            *addr_of_mut!(HB_LAST_TICK) = now;
            *addr_of_mut!(HB_WARNED) = false;
        } else if !*addr_of_mut!(HB_WARNED) && now.wrapping_sub(*addr_of_mut!(HB_LAST_TICK)) >= 500 {
            *addr_of_mut!(HB_WARNED) = true;
            let (rip, rsp) = rip_rsp.unwrap_or((0, 0));
            crate::serial_println!(
                "WATCHDOG: main loop stalled RIP=0x{rip:x} RSP=0x{rsp:x} (no progress for {} ticks)",
                now.wrapping_sub(*addr_of_mut!(HB_LAST_TICK))
            );
        }
    }
}

#[no_mangle]
pub extern "C" fn pit_kernel_tick(frame: *const u64) {
    crate::interrupts::pic::end_of_interrupt(0);
    unsafe {
        *addr_of_mut!(PIT_TICKS) = PIT_TICKS.wrapping_add(1);
        // frame points at the saved r15 slot (pre-call rsp): qwords
        // 15 = interrupted RIP, 18 = interrupted RSP (see timer_stub).
        let rip = if frame.is_null() { 0 } else { *frame.add(15) };
        let rsp = if frame.is_null() { 0 } else { *frame.add(18) };
        heartbeat_tick(Some((rip, rsp)));
    }
}

#[no_mangle]
pub extern "C" fn scheduler_on_timer(cur: *mut UserContext) -> *mut UserContext {
    crate::interrupts::pic::end_of_interrupt(0);
    unsafe {
        *addr_of_mut!(PIT_TICKS) = PIT_TICKS.wrapping_add(1);
        let (rip, rsp) = if cur.is_null() { (0, 0) } else { ((*cur).rip, (*cur).rsp) };
        heartbeat_tick(Some((rip, rsp)));
    }
    let idx = current_idx();
    if idx < 0 {
        return cur;
    }
    let (expired, only_one) = {
        let p = proc_mut(idx as usize);
        p.timeslice += 1;
        p.slices += 1;
        (
            p.timeslice >= SLICE_TICKS,
            pick_next_from(idx).is_none(),
        )
    };
    if !expired {
        return cur;
    }
    // Single runnable process for a long stretch: hand the CPU back
    // to the kernel main loop periodically (reason 4).
    let slices = proc_ref(idx as usize).slices;
    if only_one && slices % 50 == 0 {
        proc_mut(idx as usize).timeslice = 0;
        return core::ptr::null_mut();
    }
    match pick_next_from(idx) {
        Some(next) if next != idx as usize => {
            proc_mut(idx as usize).state = ProcState::Ready;
            {
                let np = proc_mut(next);
                np.state = ProcState::Running;
                np.timeslice = 0;
                crate::gdt::set_rsp0(np.kernel_stack_top);
            }
            set_current(next as i32);
            ctx_ptr(next)
        }
        _ => {
            proc_mut(idx as usize).timeslice = 0;
            cur
        }
    }
}

// ------------------------------------------------------------- scheduler

#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Yield,
    /// The syscall cannot complete yet (sleep): the process is Blocked
    /// and the caller must switch away; the timer wake sets rax later.
    Block,
    Exit,
}

/// Called by the asm `scheduler_resume` wrapper after it parks the
/// kernel callee-saved registers. Decides the next process by
/// setting NEXT_PROC/NEXT_CTX/NEXT_CR3 (or -2 = back to kernel);
/// the asm wrapper then either re-enters user mode via the
/// trampoline body or returns cleanly to the main loop.
#[no_mangle]
pub extern "C" fn scheduler_resume_inner() {
    unsafe {
        *addr_of_mut!(NEXT_PROC) = -2;
    }
    let reason = unsafe { *addr_of_mut!(SWITCH_REASON) };
    let cur = current_idx();
    let mut continue_same = false;
    let mut force_kernel_return = false;
    match reason {
        2 => {
            // User page fault: terminate the process, keep going.
            let cr2 = Cr2::read().map(|a| a.as_u64()).unwrap_or(0);
            if cur >= 0 {
                let (pid, name, rip, err, win) = {
                    let p = proc_mut(cur as usize);
                    p.ctx.cr2 = cr2;
                    p.state = ProcState::Exited;
                    p.crashed = true;
                    p.exit_code = -1;
                    (p.pid, p.name.clone(), p.ctx.rip, p.ctx.err, p.window_id)
                };
                serial_println!(
                    "USER CRASH pid={pid} '{name}' cr2={cr2:#x} rip={rip:#x} err={err:#x}"
                );
                // Diagnostics go to the SERIAL log only (never into the
                // user program's window): its own saved registers - no
                // kernel memory or kernel addresses are dumped.
                {
                    let p = proc_ref(cur as usize);
                    serial_println!(
                        "USER CRASH regs rax={:#x} rbx={:#x} rcx={:#x} rdx={:#x} rsi={:#x} rdi={:#x} rbp={:#x} rsp={:#x}",
                        p.ctx.regs[0], p.ctx.regs[1], p.ctx.regs[2], p.ctx.regs[3],
                        p.ctx.regs[4], p.ctx.regs[5], p.ctx.regs[6], p.ctx.rsp
                    );
                }
                exit_log_push(pid, -1);
                crate::wm::user_app_exited(win, -1, true);
            }
            set_current(-1);
        }
        4 => {
            // Timer forced a return to the kernel main loop.
            if cur >= 0 {
                proc_mut(cur as usize).state = ProcState::Ready;
            }
            set_current(-1);
        }
        _ => {
            // Syscall.
            if cur >= 0 {
                match dispatch_syscall(cur as usize) {
                    Flow::Continue => {
                        let n = unsafe {
                            *addr_of_mut!(RESUME_COUNT) += 1;
                            *addr_of_mut!(RESUME_COUNT)
                        };
                        if n % 50 == 0 {
                            proc_mut(cur as usize).state = ProcState::Ready;
                            set_current(-1);
                            force_kernel_return = true;
                        } else {
                            continue_same = true;
                        }
                    }
                    Flow::Yield => {
                        let p = proc_mut(cur as usize);
                        if p.state == ProcState::Running {
                            p.state = ProcState::Ready;
                        }
                        p.timeslice = 0;
                    }
                    Flow::Block => {
                        // Already marked Blocked by the syscall; switch away.
                        set_current(-1);
                    }
                    Flow::Exit => {
                        set_current(-1);
                    }
                }
            }
        }
    }
    let next = if force_kernel_return {
        None
    } else if continue_same {
        Some(cur as usize)
    } else if current_idx() >= 0 {
        pick_next_from(current_idx()).or(Some(current_idx() as usize))
    } else {
        pick_any_ready()
    };
    match next {
        Some(n) => prepare_enter(n),
        None => restore_kernel_cr3(),
    }
}

// --------------------------------------------------------------- syscalls

/// True when SMAP was enabled at boot (CPUID-gated). STAC/CLAC are
/// only valid with SMAP on, so user-access wrapping checks this.
pub static mut SMAP_ENABLED: bool = false;

/// Stage 16.5 item 7: enable NXE (and NX on user data/stack pages),
/// SMEP and SMAP - each only when CPUID reports support - and log
/// exactly what was turned on. Kernel pages keep NX=0 (executable);
/// user pages get per-segment permissions in the ELF loader.
pub fn paging_hardening_init() {
    use core::arch::x86_64::{__cpuid, __cpuid_count};
    use x86_64::registers::control::{Cr4, Cr4Flags};
    use x86_64::registers::model_specific::{Efer, EferFlags};

    let mut nxe = "unsupported";
    let max_ext = unsafe { __cpuid(0x8000_0000).eax };
    if max_ext >= 0x8000_0001 {
        let ext1 = unsafe { __cpuid(0x8000_0001) };
        if ext1.edx & (1 << 20) != 0 {
            unsafe {
                Efer::update(|f| *f |= EferFlags::NO_EXECUTE_ENABLE);
            }
            nxe = "on";
        }
    }

    let mut smep = "unsupported";
    let mut smap = "unsupported";
    let basic = unsafe { __cpuid(0) };
    if basic.eax >= 7 {
        let leaf7 = unsafe { __cpuid_count(7, 0) };
        let mut bits = Cr4Flags::empty();
        if leaf7.ebx & (1 << 7) != 0 {
            bits |= Cr4Flags::SUPERVISOR_MODE_EXECUTION_PROTECTION;
            smep = "on";
        }
        if leaf7.ebx & (1 << 8) != 0 {
            bits |= Cr4Flags::SUPERVISOR_MODE_ACCESS_PREVENTION;
            smap = "on";
            unsafe {
                *addr_of_mut!(SMAP_ENABLED) = true;
            }
        }
        if !bits.is_empty() {
            unsafe {
                Cr4::update(|f| *f |= bits);
            }
        }
    }
    serial_println!("paging hardening: NXE={nxe} SMEP={smep} SMAP={smap} (CPUID-gated)");
}

/// Run `f` with supervisor user-page access allowed (STAC/CLAC)
/// when SMAP is on; a no-op otherwise. Required for the syscall
/// paths that dereference user pointers under the user CR3.
fn with_user_access<R>(f: impl FnOnce() -> R) -> R {
    let on = unsafe { *addr_of_mut!(SMAP_ENABLED) };
    if on {
        unsafe {
            core::arch::asm!("stac", options(nomem, nostack));
        }
    }
    let r = f();
    if on {
        unsafe {
            core::arch::asm!("clac", options(nomem, nostack));
        }
    }
    r
}

fn valid_range(p: &Process, ptr: u64, len: u64) -> bool {
    crate::sysargs::range_ok(&p.ranges, ptr, len, crate::sysargs::MAX_IO)
}

/// True when the canonical path is under the protected /.config.
fn is_config_path(canon: &str) -> bool {
    canon == "/.config" || canon.starts_with("/.config/")
}

/// Split "/a/b/c" into (parent path, name) for mkdir.
fn split_path(path: &str) -> Option<(String, String)> {
    let trimmed = path.trim_end_matches('/');
    let pos = trimmed.rfind('/')?;
    let parent = if pos == 0 { String::from("/") } else { String::from(&trimmed[..pos]) };
    let name = String::from(&trimmed[pos + 1..]);
    if name.is_empty() {
        return None;
    }
    Some((parent, name))
}

// ------------------------------------------- Stage 17: app syscall helpers

/// Recent exit codes by pid (ring), so apps can query a sibling's
/// status after its slot was reaped.
const EXIT_LOG_LEN: usize = 8;
static mut EXIT_LOG: [(u32, i64); EXIT_LOG_LEN] = [(0, 0); EXIT_LOG_LEN];
static mut EXIT_LOG_HEAD: usize = 0;

fn exit_log_push(pid: u32, code: i64) {
    unsafe {
        let head = *addr_of_mut!(EXIT_LOG_HEAD);
        (*addr_of_mut!(EXIT_LOG))[head % EXIT_LOG_LEN] = (pid, code);
        *addr_of_mut!(EXIT_LOG_HEAD) = head + 1;
    }
}

fn exit_log_get(pid: u32) -> i64 {
    unsafe {
        for (p, c) in (*addr_of_mut!(EXIT_LOG)).iter().rev() {
            if *p == pid && *p != 0 {
                return *c;
            }
        }
    }
    i64::MIN
}

/// Queue a decoded key for the process owning `window_id` (the focused
/// UserApp window). Called from WM key handlers in main-loop context.
pub fn push_key_for_window(window_id: u32, code: i64) {
    for i in 0..MAX_PROCS {
        let hit = matches!(proc_slot(i).map(|p| p.window_id), Some(w) if w == window_id);
        if hit {
            let p = proc_mut(i);
            if p.keyq.len() >= 64 {
                p.keyq.pop_front(); // drop oldest, keep newest
            }
            p.keyq.push_back(code);
            return;
        }
    }
}

/// Wake Blocked processes whose sleep deadline passed (timer IRQ).
fn wake_sleepers(now: u64) {
    for i in 0..MAX_PROCS {
        let due = matches!(
            proc_slot(i),
            Some(p) if p.state == ProcState::Blocked && p.wake_at != 0 && p.wake_at <= now
        );
        if due {
            let p = proc_mut(i);
            p.wake_at = 0;
            p.state = ProcState::Ready;
            p.ctx.regs[0] = 0; // sleep() returns 0
        }
    }
}

/// Copy a user string in (range-capped, NUL-free, lossy UTF-8).
fn user_string(idx: usize, ptr: u64, len: u64) -> Option<String> {
    if !crate::sysargs::range_ok(&proc_ref(idx).ranges, ptr, len, crate::sysargs::MAX_STR) {
        return None;
    }
    let bytes = with_user_access(|| unsafe {
        core::slice::from_raw_parts(ptr as *const u8, len as usize).to_vec()
    });
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Anonymous user heap: allocate + map RW/NX pages at the process's
/// bump pointer and record the range. Returns the base VA or -1.
fn user_mmap(idx: usize, size: u64) -> i64 {
    let (cr3, heap_next, heap_used) = {
        let p = proc_ref(idx);
        (p.ctx.cr3, p.heap_next, p.heap_used)
    };
    let Some(rounded) = crate::sysargs::mmap_len_ok(size, heap_used) else {
        return -1;
    };
    let heap_limit = STACK_TOP - STACK_PAGES * 4096;
    if heap_next.checked_add(rounded).map_or(true, |e| e > heap_limit) {
        return -1;
    }
    let mut va = heap_next;
    while va < heap_next + rounded {
        let Some(frame) = alloc_zeroed_frame() else {
            // Roll back the pages mapped so far.
            let mut back = heap_next;
            while back < va {
                if let Some(phys) = lookup_phys(cr3, back) {
                    free_frame_phys(phys);
                }
                back += 4096;
            }
            return -1;
        };
        if let Err(_e) = map_page_ex(cr3, va, frame, true, false) {
            free_frame_phys(frame);
            let mut back = heap_next;
            while back < va {
                if let Some(phys) = lookup_phys(cr3, back) {
                    free_frame_phys(phys);
                }
                back += 4096;
            }
            return -1;
        }
        va += 4096;
    }
    let p = proc_mut(idx);
    if let Some(last) = p.ranges.last_mut() {
        if last.1 == heap_next {
            last.1 = heap_next + rounded;
        } else {
            p.ranges.push((heap_next, heap_next + rounded));
        }
    } else {
        p.ranges.push((heap_next, heap_next + rounded));
    }
    p.heap_next = heap_next + rounded;
    p.heap_used += rounded;
    heap_next as i64
}

fn proc_append_text(p: &mut Process, text: &str) {
    for (i, part) in text.split('\n').enumerate() {
        if i == 0 {
            if let Some(last) = p.out_lines.last_mut() {
                last.push_str(part);
            } else {
                p.out_lines.push(String::from(part));
            }
        } else {
            p.out_lines.push(String::from(part));
        }
    }
    while p.out_lines.len() > 200 {
        p.out_lines.remove(0);
    }
}

fn dispatch_syscall(idx: usize) -> Flow {
    // Stage 16.5 item 5: the int 0x80 gate cleared IF, so syscalls
    // used to run disk I/O and window redraws with interrupts off
    // (heartbeat/watchdog/input all stalled for the duration).
    // Re-enable interrupts for the body of the syscall: we are in
    // kernel context with IN_USER=0, so the timer IRQ takes the
    // pit_kernel_tick path (EOI + counters + heartbeat only, no
    // preemption, no scheduler/PROCS access), and IRQ1/IRQ12 only
    // push scancodes/mouse packets to rings. Scheduler state below
    // (proc_mut etc.) is only touched here and in scheduler_resume,
    // which runs after we cli again at the end.
    x86_64::instructions::interrupts::enable();
    // regs order: rax rbx rcx rdx rsi rdi rbp r8..r15
    // 6-argument ABI (Stage 17): rdi rsi rdx rcx r8 r9.
    let (nr, a1, a2, a3, a4, a5, a6, pid, win) = {
        let p = proc_ref(idx);
        (
            p.ctx.regs[0], // rax = number
            p.ctx.regs[5], // rdi
            p.ctx.regs[4], // rsi
            p.ctx.regs[3], // rdx
            p.ctx.regs[2], // rcx
            p.ctx.regs[7], // r8
            p.ctx.regs[8], // r9
            p.pid,
            p.window_id,
        )
    };
    let mut ret: i64 = -1;
    let mut flow = Flow::Continue;
    match nr {
        0 => {
            // exit(code)
            exit_log_push(pid, a1 as i64);
            let p = proc_mut(idx);
            p.state = ProcState::Exited;
            p.exit_code = a1 as i64;
            serial_println!("USER EXIT pid={pid} code={}", a1 as i64);
            crate::wm::user_app_exited(win, a1 as i64, false);
            flow = Flow::Exit;
        }
        1 => {
            // write(fd, ptr, len): fd 1 = stdout (window text),
            // fd > 1 = a file opened for writing at its offset.
            if valid_range(proc_ref(idx), a2, a3) {
                if a1 == 1 {
                    let text = with_user_access(|| unsafe {
                        let s = core::slice::from_raw_parts(a2 as *const u8, a3 as usize);
                        String::from_utf8_lossy(s).into_owned()
                    });
                    let shown: String = text.trim_end_matches('\n').chars().take(110).collect();
                    serial_println!("USER-OUT pid={pid} {shown}");
                    proc_append_text(proc_mut(idx), &text);
                    crate::wm::user_window_dirty();
                    ret = a3 as i64;
                } else {
                    // File write: append to the fd's buffer (flushed on
                    // close - one FS rewrite instead of one per call).
                    let fd = a1 as usize;
                    let cur = proc_ref(idx).fds.get(fd).cloned().flatten();
                    if let Some(mut f) = cur.filter(|f| f.write) {
                        let data = with_user_access(|| unsafe {
                            core::slice::from_raw_parts(a2 as *const u8, a3 as usize).to_vec()
                        });
                        if f.buf.len() + data.len() <= crate::sysargs::MAX_IO as usize {
                            f.buf.extend_from_slice(&data);
                            proc_mut(idx).fds[fd] = Some(f);
                            ret = a3 as i64;
                        }
                    }
                }
            } else {
                serial_println!("USER BADWRITE pid={pid} fd={a1} ptr={a2:#x} len={a3}");
            }
        }
        2 => {
            // open(path_ptr, len, flags) -> fd, or -1. flags: 0 read
            // (default), 1 write (must exist), 2 write (create if
            // missing). User programs may not open /.config/*.
            if valid_range(proc_ref(idx), a1, a2) {
                let path = with_user_access(|| unsafe {
                    let s = core::slice::from_raw_parts(a1 as *const u8, a2 as usize);
                    String::from_utf8_lossy(s).into_owned()
                });
                let write_mode = a3 != 0;
                let lexical_deny = path == "/.config"
                    || path.starts_with("/.config/")
                    || path == ".config"
                    || path.starts_with(".config/");
                if lexical_deny {
                    serial_println!("USER DENIED-OPEN pid={pid} '{path}' (/.config)");
                } else {
                    let mut fidx = crate::fs::resolve(&path, 0);
                    if fidx.is_none() && a3 == 2 {
                        if let Some((parent, name)) = split_path(&path) {
                            if let Some(pi) = crate::fs::resolve(&parent, 0) {
                                if let Ok(ni) = crate::fs::create(pi, &name, false) {
                                    fidx = Some(ni);
                                }
                            }
                        }
                    }
                    match fidx {
                        Some(fi) if is_config_path(&crate::fs::path_of(fi)) => {
                            serial_println!("USER DENIED-OPEN pid={pid} '{}' (/.config)", crate::fs::path_of(fi));
                        }
                        Some(fi) if crate::fs::is_dir(fi) => {
                            serial_println!("USER OPEN-DIR pid={pid} '{path}'");
                        }
                        Some(_) => {
                            let p = proc_mut(idx);
                            // fd 1 is reserved for stdout: files never take it.
                            for (fd, slot) in p.fds.iter_mut().enumerate().filter(|(fd, _)| *fd != 1) {
                                if slot.is_none() {
                                    *slot = Some(Fd {
                                        path: path.clone(),
                                        offset: 0,
                                        write: write_mode,
                                        buf: Vec::new(),
                                    });
                                    ret = fd as i64;
                                    break;
                                }
                            }
                        }
                        None => {
                            serial_println!("USER OPEN-FAIL pid={pid} '{path}' (missing)");
                        }
                    }
                }
            }
        }
        3 => {
            // read(fd, buf, cap) -> n at the fd offset; 0 at EOF,
            // -1 on bad fd/denied/missing.
            let fd = a1 as usize;
            let cur = proc_ref(idx).fds.get(fd).cloned().flatten();
            if let Some(f) = cur {
                if valid_range(proc_ref(idx), a2, a3) {
                    if let Some(fidx) = crate::fs::resolve(&f.path, 0) {
                        let canon = crate::fs::path_of(fidx);
                        if is_config_path(&canon) {
                            serial_println!("USER DENIED-READ pid={pid} '{canon}' (/.config)");
                        } else if !crate::fs::is_dir(fidx) {
                            let mut buf: Vec<u8> = Vec::new();
                            if crate::fs::read_file(fidx, &mut buf).is_ok() {
                                let avail = buf.len().saturating_sub(f.offset);
                                let n = (avail as u64).min(a3) as usize;
                                if n > 0 {
                                    with_user_access(|| unsafe {
                                        core::ptr::copy_nonoverlapping(
                                            buf.as_ptr().add(f.offset),
                                            a2 as *mut u8,
                                            n,
                                        );
                                    });
                                    let p = proc_mut(idx);
                                    if let Some(slot) = p.fds.get_mut(fd) {
                                        if let Some(s) = slot {
                                            s.offset += n;
                                        }
                                    }
                                }
                                ret = n as i64;
                            }
                        }
                    }
                }
            }
        }
        4 => {
            // close(fd): flush buffered writes first (read-modify-write
            // of the file at the fd offset; the FS caps files at 16 MiB).
            let fd = a1 as usize;
            let cur = proc_ref(idx).fds.get(fd).cloned().flatten();
            if let Some(f) = cur {
                let mut ok = true;
                if f.write && !f.buf.is_empty() {
                    ok = false;
                    if let Some(fidx) = crate::fs::resolve(&f.path, 0) {
                        let mut file: Vec<u8> = Vec::new();
                        if crate::fs::read_file(fidx, &mut file).is_ok()
                            || crate::fs::entry_size(fidx) == 0
                        {
                            let off = f.offset.min(file.len());
                            let end = off + f.buf.len();
                            if file.len() < end {
                                file.resize(end, 0);
                            }
                            file[off..end].copy_from_slice(&f.buf);
                            if crate::fs::write_file(fidx, &file).is_ok() {
                                ok = true;
                            }
                        }
                    }
                }
                if ok {
                    proc_mut(idx).fds[fd] = None;
                    ret = 0;
                }
            }
        }
        5 => {
            flow = Flow::Yield;
            ret = 0;
        }
        6 => {
            ret = pid as i64;
        }
        7 => {
            // spawn_count(): total processes ever spawned (lets a
            // program wait until a sibling exists, via yield loop).
            ret = (unsafe { *addr_of_mut!(NEXT_PID) } - 1) as i64;
        }
        8 => {
            // read_key() -> next key for this window, or -1.
            let p = proc_mut(idx);
            ret = p.keyq.pop_front().unwrap_or(-1);
        }
        9 => {
            // read_mouse() -> x | y<<16 | buttons<<32 (current state).
            let (mx, my) = crate::mouse::last_pos();
            let b = crate::mouse::last_buttons() as i64;
            ret = (mx as i64 & 0xFFFF) | ((my as i64 & 0xFFFF) << 16) | (b << 32);
        }
        10 => {
            // fb_create(w, h) -> surface id, or -1.
            if let Some(id) = crate::wm::fb_create(win, a1 as u32, a2 as u32) {
                ret = id as i64;
            }
        }
        11 => {
            // fb_blit(id, x, y, w, h, src_ptr): 6 args.
            let (id, bx, by, bw, bh, src) = (a1 as u32, a2 as i32, a3 as i32, a4 as u32, a5 as u32, a6);
            if let Some(len) = crate::sysargs::blit_len(bw, bh) {
                if crate::sysargs::range_ok(
                    &proc_ref(idx).ranges,
                    src,
                    len,
                    crate::sysargs::MAX_SURFACE_BYTES,
                ) {
                    let pixels = with_user_access(|| unsafe {
                        core::slice::from_raw_parts(src as *const u32, (bw as usize) * (bh as usize)).to_vec()
                    });
                    if crate::wm::fb_blit(win, id, bx, by, bw, bh, &pixels) {
                        ret = 0;
                    }
                }
            }
        }
        12 => {
            // fb_present(id): draw the surface into the window.
            if crate::wm::fb_present(win, a1 as u32) {
                ret = 0;
            }
        }
        13 => {
            // seek(fd, offset) -> new offset or -1.
            let fd = a1 as usize;
            let p = proc_mut(idx);
            if let Some(slot) = p.fds.get_mut(fd) {
                if let Some(f) = slot {
                    f.offset = a2 as usize;
                    ret = f.offset as i64;
                }
            }
        }
        14 => {
            // list(path, len, buf, cap) -> bytes written ("name\n" per
            // entry) or -1.
            let path = user_string(idx, a1, a2);
            match path {
                Some(path) if crate::sysargs::path_ok(path.as_bytes()) => {
                    if valid_range(proc_ref(idx), a3, a4) {
                        if let Some(di) = crate::fs::resolve(&path, 0) {
                            if !is_config_path(&crate::fs::path_of(di)) {
                                let mut text = String::new();
                                for (_i, name, is_dir, _sz) in crate::fs::list(di) {
                                    text.push_str(&name);
                                    if is_dir {
                                        text.push('/');
                                    }
                                    text.push('\n');
                                }
                                let bytes = text.as_bytes();
                                let n = bytes.len().min(a4 as usize);
                                with_user_access(|| unsafe {
                                    core::ptr::copy_nonoverlapping(bytes.as_ptr(), a3 as *mut u8, n);
                                });
                                ret = n as i64;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        15 => {
            // mkdir(path, len) -> 0 or -1.
            let path = user_string(idx, a1, a2);
            match path {
                Some(path) if crate::sysargs::path_ok(path.as_bytes()) => {
                    if let Some((parent, name)) = split_path(&path) {
                        if let Some(pi) = crate::fs::resolve(&parent, 0) {
                            if !is_config_path(&crate::fs::path_of(pi))
                                && crate::fs::create(pi, &name, true).is_ok()
                            {
                                ret = 0;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        16 => {
            // time() -> unix seconds.
            ret = crate::rtc::unix_seconds() as i64;
        }
        17 => {
            // sleep(ms): block until the PIT deadline (timer wakes us).
            if a1 == 0 {
                ret = 0;
            } else {
                let p = proc_mut(idx);
                p.wake_at = unsafe { *addr_of_mut!(PIT_TICKS) } + (a1 / 10).max(1);
                p.state = ProcState::Blocked;
                flow = Flow::Block;
            }
        }
        18 => {
            // mmap(size) -> base VA of zeroed RW/NX pages, or -1.
            ret = user_mmap(idx, a1);
        }
        19 => {
            // status(pid) -> last exit code, or i64::MIN if unknown.
            ret = exit_log_get(a1 as u32);
        }
        20 => {
            // beep(freq Hz, ms) -> PCM bytes sent to the device.
            ret = crate::ac97::beep(a1 as u32, a2 as u32) as i64;
        }
        21 => {
            // play_wav(path, len) -> PCM bytes played, or -1.
            if let Some(path) = user_string(idx, a1, a2) {
                if crate::sysargs::path_ok(path.as_bytes()) {
                    ret = crate::ac97::play_wav(&path);
                }
            }
        }
        22 => {
            // volume(level 0..100) -> applied level.
            if a1 <= 100 {
                crate::ac97::set_volume_persisted(a1 as u32);
            }
            ret = crate::ac97::volume() as i64;
        }
        _ => {
            serial_println!("USER BAD-SYSCALL pid={pid} nr={nr}");
        }
    }
    // Back to interrupt-disabled scheduler bookkeeping.
    x86_64::instructions::interrupts::disable();
    proc_mut(idx).ctx.regs[0] = ret as u64;
    let _ = a3;
    flow
}

// ------------------------------------------------------------ ELF loader

fn phys_to_virt(p: u64) -> *mut u8 {
    (PHYS_MEMORY_OFFSET + p) as *mut u8
}
fn alloc_zeroed_frame() -> Option<u64> {
    let f = crate::memory::alloc_frame()?;
    let phys = f.start_address().as_u64();
    unsafe {
        core::ptr::write_bytes(phys_to_virt(phys), 0, 4096);
    }
    Some(phys)
}
const PAGE_FLAGS_TABLE: u64 = 0x7; // present | writable | user (intermediate entries)
const PAGE_NX: u64 = 1 << 63;

/// Map one user page with explicit permissions (Stage 16.5 item 7):
/// data pages get NX, code pages lose W. When several ELF segments
/// share a page (tiny apps put text+data on page 0), permissions
/// merge: W is OR-ed in by any writable segment, and NX is cleared
/// if any segment is executable.
fn map_page_ex(
    cr3: u64,
    va: u64,
    phys: u64,
    writable: bool,
    executable: bool,
) -> Result<(), &'static str> {
    let pml4_i = ((va >> 39) & 0x1FF) as usize;
    let pdpt_i = ((va >> 30) & 0x1FF) as usize;
    let pd_i = ((va >> 21) & 0x1FF) as usize;
    let pt_i = ((va >> 12) & 0x1FF) as usize;
    unsafe {
        let pml4 = phys_to_virt(cr3) as *mut u64;
        let e = &mut *pml4.add(pml4_i);
        if *e & 1 == 0 {
            let f = alloc_zeroed_frame().ok_or("out of frames (pml4)")?;
            *e = f | PAGE_FLAGS_TABLE;
        }
        let pdpt = phys_to_virt(*e & 0x000F_FFFF_FFFF_F000) as *mut u64;
        let e = &mut *pdpt.add(pdpt_i);
        if *e & 1 == 0 {
            let f = alloc_zeroed_frame().ok_or("out of frames (pdpt)")?;
            *e = f | PAGE_FLAGS_TABLE;
        }
        let pd = phys_to_virt(*e & 0x000F_FFFF_FFFF_F000) as *mut u64;
        let e = &mut *pd.add(pd_i);
        if *e & 1 == 0 {
            let f = alloc_zeroed_frame().ok_or("out of frames (pd)")?;
            *e = f | PAGE_FLAGS_TABLE;
        }
        let pt = phys_to_virt(*e & 0x000F_FFFF_FFFF_F000) as *mut u64;
        // ELFs routinely place several LOAD segments on one page;
        // keep the existing frame for an already-mapped page
        // instead of replacing it with a fresh zeroed one.
        let leaf = pt.add(pt_i);
        let mut flags: u64 = 0x5; // present | user
        if writable {
            flags |= 0x2;
        }
        if !executable {
            flags |= PAGE_NX;
        }
        if *leaf & 1 == 0 {
            *leaf = phys | flags;
        } else {
            // Merge with the existing mapping for this page.
            let mut merged = *leaf | 0x5;
            if writable {
                merged |= 0x2;
            }
            if executable {
                merged &= !PAGE_NX;
            }
            *leaf = merged;
        }
    }
    Ok(())
}

fn map_page(cr3: u64, va: u64, phys: u64) -> Result<(), &'static str> {
    map_page_ex(cr3, va, phys, true, true)
}
/// Write one u64 into a user address space (via the physmap), used
/// for PIE relocation processing before the program runs.
fn write_user_u64(cr3: u64, va: u64, v: u64) -> bool {
    match lookup_phys(cr3, va & !0xFFF) {
        Some(phys) => {
            unsafe {
                core::ptr::write_volatile(phys_to_virt(phys + (va & 0xFFF)) as *mut u64, v);
            }
            true
        }
        None => false,
    }
}

fn lookup_phys(cr3: u64, va: u64) -> Option<u64> {
    let pml4_i = ((va >> 39) & 0x1FF) as usize;
    let pdpt_i = ((va >> 30) & 0x1FF) as usize;
    let pd_i = ((va >> 21) & 0x1FF) as usize;
    let pt_i = ((va >> 12) & 0x1FF) as usize;
    unsafe {
        let get = |table_phys: u64, i: usize| -> Option<u64> {
            let e = *(phys_to_virt(table_phys) as *const u64).add(i);
            if e & 1 == 0 {
                None
            } else {
                Some(e & 0x000F_FFFF_FFFF_F000)
            }
        };
        let pdpt = get(cr3, pml4_i)?;
        let pd = get(pdpt, pdpt_i)?;
        let pt = get(pd, pd_i)?;
        let leaf = *(phys_to_virt(pt) as *const u64).add(pt_i);
        if leaf & 1 == 0 {
            None
        } else {
            Some(leaf & 0x000F_FFFF_FFFF_F000)
        }
    }
}

fn spawn_elf(bytes: &[u8], display_name: &str) -> Result<u32, &'static str> {
    // Full validation up front (checked arithmetic, entry/range/size
    // rules) in the pure parser shared with host unit tests.
    let info = crate::elfload::parse_elf(bytes)?;
    let entry = info.entry;
    let slot = match (0..MAX_PROCS).find(|&i| proc_slot(i).is_none()) {
        Some(i) => i,
        None => {
            // Dump every occupant so a table-full failure shows who
            // held the slots and in which state (reaping investigation).
            for i in 0..MAX_PROCS {
                if let Some(p) = proc_slot(i) {
                    serial_println!(
                        "SLOT full idx={i} pid={} state={:?} win={} keyq={} wake_at={}",
                        p.pid, p.state, p.window_id, p.keyq.len(), p.wake_at
                    );
                }
            }
            return Err("process table full (4)");
        }
    };
    // New page table: clone EVERY live PML4 entry from the current
    // CR3. (The bootloader maps the kernel image/stack/GDT/IDT/TSS
    // at low canonical VAs around 0x00000100_00000000 — PML4 index
    // 32 — and the heap/physmap in the high half, so copying only
    // entries 256..512 left the trampoline itself unmapped after
    // the CR3 switch.) The user mappings live under PML4 index 0:
    // clone its PDPT so user entries neither share nor mutate the
    // kernel's PDPT frame, then clear the user slot (PDPT[1] =
    // VA 0x40000000..0x80000000, unused by the kernel itself).
    let new_cr3 = alloc_zeroed_frame().ok_or("out of frames (pml4)")?;
    // Clone failure before the new PDPT is installed: only the PML4
    // frame itself needs freeing (free_user_tables would wrongly
    // walk the shared kernel PDPT at this stage).
    let clone_ok = unsafe {
        let cur = Cr3::read().0.start_address().as_u64();
        let dst = phys_to_virt(new_cr3) as *mut u64;
        let src = phys_to_virt(cur) as *const u64;
        core::ptr::copy_nonoverlapping(src, dst, 512);
        let e0 = *src;
        if e0 & 1 != 0 {
            match alloc_zeroed_frame() {
                Some(new_pdpt) => {
                    core::ptr::copy_nonoverlapping(
                        phys_to_virt(e0 & 0x000F_FFFF_FFFF_F000) as *const u64,
                        phys_to_virt(new_pdpt) as *mut u64,
                        512,
                    );
                    // Ring-3 access requires USER (and here WRITABLE) at
                    // every level; the kernel's own PML4[0] entry lacks USER.
                    *dst = new_pdpt | (e0 & 0xFFF) | 0x6;
                    *(phys_to_virt(new_pdpt) as *mut u64).add(1) = 0;
                    true
                }
                None => false,
            }
        } else {
            true
        }
    };
    if !clone_ok {
        crate::memory::free_frame(PhysFrame::containing_address(PhysAddr::new(new_cr3)));
        return Err("out of frames (pdpt clone)");
    }
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    // Load all segments + stack; on ANY error, free the whole new
    // address space (frames, tables, cloned PDPT, PML4) so a failed
    // spawn leaks nothing. Segment fields were validated by
    // elfload::parse_elf with checked arithmetic.
    let load_result: Result<(), &'static str> = (|| {
        for seg in &info.segments {
            let start_page = seg.vaddr & !0xFFF;
            let seg_end = seg
                .vaddr
                .checked_add(seg.memsz)
                .ok_or("segment address overflow")?;
            let end_page = seg_end
                .checked_add(0xFFF)
                .ok_or("segment address overflow")?
                & !0xFFF;
            let seg_w = seg.flags & 2 != 0; // PF_W
            let seg_x = seg.flags & 1 != 0; // PF_X
            let mut va = start_page;
            while va < end_page {
                let frame = alloc_zeroed_frame().ok_or("out of frames (segment)")?;
                map_page_ex(new_cr3, va, frame, seg_w, seg_x)?;
                va += 4096;
            }
            ranges.push((start_page, end_page));
            // Copy file bytes page-by-page (never byte-at-a-time).
            let mut done: u64 = 0;
            while done < seg.filesz {
                let dest_va = seg.vaddr + done;
                let page = dest_va & !0xFFF;
                let phys = lookup_phys(new_cr3, page).ok_or("segment mapping lost")?;
                let in_page = dest_va - page;
                let chunk = (4096 - in_page).min(seg.filesz - done);
                let src_off = seg
                    .offset
                    .checked_add(done)
                    .ok_or("segment offset overflow")? as usize;
                if src_off.checked_add(chunk as usize).map_or(true, |e| e > bytes.len()) {
                    return Err("truncated segment");
                }
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        bytes.as_ptr().add(src_off),
                        phys_to_virt(phys + in_page) as *mut u8,
                        chunk as usize,
                    );
                }
                done += chunk;
            }
        }
        // User stack.
        let stack_lo = STACK_TOP - STACK_PAGES * 4096;
        for i in 0..STACK_PAGES {
            let frame = alloc_zeroed_frame().ok_or("out of frames (stack)")?;
            // User stack: writable, never executable (NX).
            map_page_ex(new_cr3, stack_lo + i * 4096, frame, true, false)?;
        }
        ranges.push((stack_lo, STACK_TOP));
        Ok(())
    })();
    if let Err(e) = load_result {
        free_user_tables(new_cr3);
        return Err(e);
    }
    // Apply PIE RELATIVE relocations (Stage 17): the user programs are
    // linked position-independent, so GOT slots (e.g. core::str::
    // from_utf8) contain R_X86_64_RELATIVE entries that must be written
    // before the program runs - otherwise an indirect call jumps to 0.
    // The pure parser validates every entry (target inside our own
    // writable segments, checked arithmetic, capped count, RELATIVE
    // only) and returns the writes to perform.
    match crate::elfload::plan_relocations(bytes, &info) {
        Ok(plan) => {
            let mut applied = 0u32;
            for (target, value) in plan {
                if write_user_u64(new_cr3, target, value) {
                    applied += 1;
                }
            }
            if applied > 0 {
                serial_println!("ELF relocations: {applied} applied");
            }
        }
        Err(e) => {
            serial_println!("ELF relocations rejected: {e:?}");
            free_user_tables(new_cr3);
            return Err("bad dynamic relocations");
        }
    }
    // Kernel stack for this process (fault/syscall entry via TSS).
    // Owned by the Process and freed on reap (was Box::leak'ed).
    let kstack: alloc::boxed::Box<[u8]> = alloc::vec![0u8; 64 * 1024].into_boxed_slice();
    let kstack_top = {
        let base = kstack.as_ptr() as u64 + kstack.len() as u64;
        base & !0xF
    };
    let pid = unsafe {
        let p = *addr_of_mut!(NEXT_PID);
        *addr_of_mut!(NEXT_PID) = p + 1;
        p
    };
    let title = alloc::format!("{display_name} (user)");
    let window_id = crate::wm::open_user_app_window(&title);
    let mut ctx = UserContext::zeroed();
    ctx.rip = entry;
    ctx.cs = crate::gdt::user_code_selector() as u64;
    ctx.ss = crate::gdt::user_data_selector() as u64;
    ctx.rsp = STACK_TOP;
    ctx.rflags = 0x202;
    ctx.cr3 = new_cr3;
    let proc = Process {
        pid,
        name: String::from(display_name),
        ctx,
        state: ProcState::Ready,
        exit_code: 0,
        crashed: false,
        kernel_stack_top: kstack_top,
        kstack,
        ranges,
        fds: [None, None, None, None],
        out_lines: Vec::new(),
        window_id,
        timeslice: 0,
        slices: 0,
        keyq: alloc::collections::VecDeque::new(),
        wake_at: 0,
        heap_next: USER_HEAP_BASE,
        heap_used: 0,
    };
    unsafe {
        (*addr_of_mut!(PROCS))[slot] = Some(proc);
    }
    serial_println!("USER SPAWN pid={pid} '{display_name}' entry={entry:#x}");
    serial_println!("SLOT use idx={slot} pid={pid} '{display_name}'");
    Ok(pid)
}

// Apps with a disk copy under /apps (the classic examples, launched from
// Explorer / by path). The Stage 17 samples (apitest, clock, snake,
// viewer) are embedded-only and started by name - copying them too made
// the one-time install slow enough to stall tests on a fresh disk.
const EMBEDDED_APPS: [(&str, &[u8]); 3] = [
    ("hello.elf", HELLO_ELF),
    ("echo.elf", ECHO_ELF),
    ("iotest.elf", IOTEST_ELF),
];

static mut APPS_INSTALL_ACTIVE: bool = false;
static mut APPS_INSTALL_NEXT: usize = 0;

/// Ask for the /apps install. The actual disk writes happen in the
/// main loop, one app per pass: a 720 KiB PIO write takes seconds
/// under host load, and the spawn that triggered the install must
/// not wait for it (it used to stall every test that ran an embedded
/// app on a fresh disk).
pub fn request_apps_install() {
    unsafe {
        *addr_of_mut!(APPS_INSTALL_ACTIVE) = true;
    }
}

/// Main-loop: install at most ONE missing embedded app per call.
pub fn service_apps_install() {
    let active = unsafe { *addr_of_mut!(APPS_INSTALL_ACTIVE) };
    if !active || !crate::fs::is_mounted() {
        return;
    }
    let apps = match crate::fs::find_child(0, "apps") {
        Some(i) => i,
        None => match crate::fs::create(0, "apps", true) {
            Ok(i) => i,
            Err(_) => return,
        },
    };
    unsafe {
        while *addr_of_mut!(APPS_INSTALL_NEXT) < EMBEDDED_APPS.len() {
            let n = *addr_of_mut!(APPS_INSTALL_NEXT);
            *addr_of_mut!(APPS_INSTALL_NEXT) = n + 1;
            let (name, bytes) = EMBEDDED_APPS[n];
            if crate::fs::find_child(apps, name).is_none() {
                if let Ok(idx) = crate::fs::create(apps, name, false) {
                    let _ = crate::fs::write_file(idx, bytes);
                }
                return; // one file per main-loop pass
            }
        }
        *addr_of_mut!(APPS_INSTALL_ACTIVE) = false;
        serial_println!("APPS: all embedded apps installed under /apps");
    }
}

/// Stage 14: install the embedded example apps as real files under
/// /apps on the WinRusFS disk (once; existing files are kept). Kept
/// for callers that want it done synchronously; normal boots use
/// request_apps_install + service_apps_install instead.
pub fn ensure_apps_installed() {
    request_apps_install();
    service_apps_install();
}

/// Terminate the process hosting window `window_id` (window closed
/// by the user). The scheduler simply never picks it again.
pub fn terminate_by_window(window_id: u32) -> bool {
    for i in 0..MAX_PROCS {
        let mut hit = false;
        if let Some(p) = proc_slot(i) {
            if p.window_id == window_id && p.state != ProcState::Exited {
                hit = true;
            }
        }
        if hit {
            let p = proc_mut(i);
            p.state = ProcState::Exited;
            p.exit_code = -2;
            serial_println!("USER TERMINATED pid={} '{}' (window closed)", p.pid, p.name);
            exit_log_push(p.pid, -2);
            return true;
        }
    }
    false
}

pub fn spawn_embedded(name: &str) -> Result<u32, &'static str> {
    // First embedded run also installs /apps/*.elf onto the disk
    // (lazy: boot alone never mutates the owner's disk; the writes are
    // done by the main loop so this spawn never waits for them).
    request_apps_install();
    match name {
        "hello" => spawn_elf(HELLO_ELF, "hello"),
        "echo" => spawn_elf(ECHO_ELF, "echo"),
        "iotest" => spawn_elf(IOTEST_ELF, "iotest"),
        "apitest" => spawn_elf(APITEST_ELF, "apitest"),
        "clock" => spawn_elf(CLOCK_ELF, "clock"),
        "snake" => spawn_elf(SNAKE_ELF, "snake"),
        "viewer" => spawn_elf(VIEWER_ELF, "viewer"),
        "sound" => spawn_elf(SOUND_ELF, "sound"),
        _ => Err("unknown embedded program (try hello/echo)"),
    }
}

pub fn spawn_from_file(path: &str) -> Result<u32, &'static str> {
    let idx = crate::fs::resolve(path, 0).ok_or("no such file")?;
    if crate::fs::is_dir(idx) {
        return Err("is a directory");
    }
    let mut buf: Vec<u8> = Vec::new();
    crate::fs::read_file(idx, &mut buf)?;
    let base = path.rsplit('/').next().unwrap_or(path);
    spawn_elf(&buf, base)
}

/// (output lines, exited?) for a process window.
pub fn output_for_window(window_id: u32) -> Option<(Vec<String>, bool)> {
    for i in 0..MAX_PROCS {
        if let Some(p) = proc_slot(i) {
            if p.window_id == window_id {
                return Some((p.out_lines.clone(), p.state == ProcState::Exited));
            }
        }
    }
    None
}
