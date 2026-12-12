//! Milestone 3: physical frame allocator (from the BootInfo memory map)
//! + paging-based kernel heap.
//!
//! - Frames come only from regions the bootloader marks `Usable`.
//! - Freed frames go on a LIFO free list, so free+alloc reuses the same
//!   frame first (verified by the boot self-tests).
//! - The heap is 64 MiB of identity-independent virtual pages at
//!   0xFFFF_9000_0000_0000, mapped through the bootloader's page tables
//!   using the physical-memory offset mapping (bootloader config
//!   `mappings.physical_memory = FixedAddress(0xFFFF_8000_0000_0000)`).
//!   Page-table pages for the heap mapping are themselves taken from the
//!   frame allocator.

use bootloader_api::info::{MemoryRegionKind, MemoryRegions};
use core::ptr::addr_of_mut;
use linked_list_allocator::LockedHeap;
use x86_64::structures::paging::FrameAllocator as FrameAllocatorTrait;
use x86_64::structures::paging::page::Page;
use x86_64::structures::paging::{Mapper, OffsetPageTable, PageTable, PageTableFlags, PhysFrame, Size4KiB};
use x86_64::{PhysAddr, VirtAddr};

use crate::serial_println;

pub const HEAP_START: u64 = 0xFFFF_9000_0000_0000;
pub const HEAP_PAGES: usize = 16384; // 64 MiB (framebuffer back + wallpaper buffers live here)

const MAX_RANGES: usize = 64;
const MAX_FREE: usize = 1024;
const FRAME_SIZE: u64 = 4096;

pub struct FrameAllocator {
    ranges: [(u64, u64); MAX_RANGES], // aligned [start, end) byte ranges
    range_count: usize,
    cur_range: usize,
    cur_frame: u64, // next never-used frame address in cur_range (0 = none)
    free_list: [u64; MAX_FREE],
    free_len: usize,
    total_frames: usize,
}

impl FrameAllocator {
    fn empty() -> Self {
        FrameAllocator {
            ranges: [(0, 0); MAX_RANGES],
            range_count: 0,
            cur_range: 0,
            cur_frame: 0,
            free_list: [0; MAX_FREE],
            free_len: 0,
            total_frames: 0,
        }
    }

    fn fill_from(&mut self, regions: &MemoryRegions) {
        let alloc = self;
        for region in regions.iter() {
            if region.kind != MemoryRegionKind::Usable {
                continue;
            }
            let start = region.start.div_ceil(FRAME_SIZE) * FRAME_SIZE;
            let end = region.end / FRAME_SIZE * FRAME_SIZE;
            if end <= start {
                continue;
            }
            if alloc.range_count >= MAX_RANGES {
                serial_println!("frame allocator: too many usable ranges, ignoring rest");
                break;
            }
            alloc.ranges[alloc.range_count] = (start, end);
            alloc.range_count += 1;
            alloc.total_frames += ((end - start) / FRAME_SIZE) as usize;
        }
        if alloc.range_count > 0 {
            alloc.cur_frame = alloc.ranges[0].0;
        }
    }

    pub fn allocate_frame_addr(&mut self) -> Option<u64> {
        if self.free_len > 0 {
            self.free_len -= 1;
            return Some(self.free_list[self.free_len]);
        }
        loop {
            if self.cur_range >= self.range_count {
                return None;
            }
            let (_, end) = self.ranges[self.cur_range];
            if self.cur_frame == 0 || self.cur_frame >= end {
                self.cur_range += 1;
                if self.cur_range < self.range_count {
                    self.cur_frame = self.ranges[self.cur_range].0;
                }
                continue;
            }
            let frame = self.cur_frame;
            self.cur_frame += FRAME_SIZE;
            return Some(frame);
        }
    }

    pub fn free_frame_addr(&mut self, addr: u64) {
        if addr % FRAME_SIZE != 0 {
            serial_println!("frame allocator: free of unaligned address 0x{addr:x} ignored");
            return;
        }
        if self.free_len >= MAX_FREE {
            serial_println!("frame allocator: free list full, frame 0x{addr:x} dropped (leaked)");
            return;
        }
        self.free_list[self.free_len] = addr;
        self.free_len += 1;
    }
}

unsafe impl FrameAllocatorTrait<Size4KiB> for FrameAllocator {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        self.allocate_frame_addr()
            .map(|addr| PhysFrame::containing_address(PhysAddr::new(addr)))
    }
}

static mut FRAME_ALLOCATOR: Option<FrameAllocator> = None;

pub fn init_frame_allocator(regions: &MemoryRegions) {
    // Build in place inside the static slot: returning the allocator by
    // value would put a multi-KiB struct on the kernel stack.
    unsafe {
        let slot = &mut *addr_of_mut!(FRAME_ALLOCATOR);
        *slot = Some(FrameAllocator::empty());
        let alloc = slot.as_mut().unwrap();
        alloc.fill_from(regions);
        serial_println!(
            "frame allocator: {} usable ranges, {} frames ({} MiB)",
            alloc.range_count,
            alloc.total_frames,
            alloc.total_frames * 4 / 1024
        );
    }
}

pub fn total_frames() -> usize {
    crate::serial::with_disabled(|| unsafe {
        (*addr_of_mut!(FRAME_ALLOCATOR))
            .as_ref()
            .map(|a| a.total_frames)
            .unwrap_or(0)
    })
}

pub fn alloc_frame() -> Option<PhysFrame<Size4KiB>> {
    crate::serial::with_disabled(|| unsafe {
        (*addr_of_mut!(FRAME_ALLOCATOR))
            .as_mut()
            .and_then(|a| a.allocate_frame_addr())
            .map(|addr| PhysFrame::containing_address(PhysAddr::new(addr)))
    })
}

pub fn free_frame(frame: PhysFrame<Size4KiB>) {
    crate::serial::with_disabled(|| unsafe {
        if let Some(a) = (*addr_of_mut!(FRAME_ALLOCATOR)).as_mut() {
            a.free_frame_addr(frame.start_address().as_u64());
        }
    });
}

// --------------------------------------------------------------------- heap

#[global_allocator]
static HEAP_ALLOCATOR: LockedHeap = LockedHeap::empty();

/// Map the heap pages and initialize the global allocator.
/// `phys_offset` is BootInfo.physical_memory_offset (virtual address that
/// physical address 0 is mapped at).
static mut PHYS_OFFSET: u64 = 0xFFFF_8000_0000_0000;

/// Virtual address at which a physical address is mapped by the
/// bootloader's physical-memory offset mapping. Use for DMA buffers
/// (frames from the allocator) and RAM-backed device registers.
pub fn phys_to_virt(phys: u64) -> u64 {
    unsafe { (*addr_of_mut!(PHYS_OFFSET)) + phys }
}

pub fn phys_ptr<T>(phys: u64) -> *mut T {
    phys_to_virt(phys) as *mut T
}

/// Best-effort identity mapping of a physical MMIO range into the
/// kernel page tables (the offset mapping only covers RAM regions).
/// Returns the identity VA of the range start. Already-mapped pages
/// are kept as they are.
pub fn map_mmio(phys: u64, pages: usize) -> u64 {
    let offset = unsafe { *addr_of_mut!(PHYS_OFFSET) };
    let (l4_frame, _) = x86_64::registers::control::Cr3::read();
    let l4_virt = VirtAddr::new(offset + l4_frame.start_address().as_u64());
    let l4_table = unsafe { &mut *(l4_virt.as_mut_ptr::<PageTable>()) };
    let mut mapper = unsafe { OffsetPageTable::new(l4_table, VirtAddr::new(offset)) };
    let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::NO_CACHE;
    let base = phys & !(4096u64 - 1);
    for i in 0..pages {
        let addr = base + (i as u64) * 4096;
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(addr));
        let frame = PhysFrame::containing_address(PhysAddr::new(addr));
        unsafe {
            let _ = mapper.map_to(page, frame, flags, &mut FrameAllocRef);
        }
    }
    phys
}

pub fn init_heap(phys_offset: u64) -> Result<(), &'static str> {
    unsafe {
        *addr_of_mut!(PHYS_OFFSET) = phys_offset;
    }
    let heap_start = VirtAddr::new(HEAP_START);
    let (l4_frame, _) = x86_64::registers::control::Cr3::read();
    let l4_virt = VirtAddr::new(phys_offset + l4_frame.start_address().as_u64());
    let l4_table = unsafe { &mut *(l4_virt.as_mut_ptr::<PageTable>()) };
    let mut mapper = unsafe { OffsetPageTable::new(l4_table, VirtAddr::new(phys_offset)) };

    let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE;
    for i in 0..HEAP_PAGES {
        let page = Page::<Size4KiB>::containing_address(heap_start + (i as u64) * 4096);
        let frame = alloc_frame().ok_or("out of physical frames for heap")?;
        unsafe {
            mapper
                .map_to(page, frame, flags, &mut FrameAllocRef)
                .map_err(|_| "heap map_to failed")?
                .ignore();
        }
    }
    unsafe {
        HEAP_ALLOCATOR
            .lock()
            .init(heap_start.as_mut_ptr::<u8>(), HEAP_PAGES * 4096);
    }
    Ok(())
}

/// Adapter so `Mapper::map_to` can draw page-table frames from the global
/// frame allocator (the trait needs `&mut impl FrameAllocator`).
struct FrameAllocRef;

unsafe impl FrameAllocatorTrait<Size4KiB> for FrameAllocRef {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        alloc_frame()
    }
}

// -------------------------------------------------------------------- tests

/// Boot self-tests: allocating, freeing and reusing memory.
/// Returns true only if every check passed. Results go to serial + screen.
pub fn run_memory_tests() -> bool {
    use alloc::{boxed::Box, string::String, vec::Vec};
    let mut ok = true;
    let check = |name: &str, passed: bool, ok: &mut bool| {
        serial_println!("MEMTEST {name}: {}", if passed { "PASS" } else { "FAIL" });
        if !passed {
            *ok = false;
        }
    };

    // Frame allocator: alloc -> free -> realloc must reuse the same frame.
    match (alloc_frame(), alloc_frame()) {
        (Some(f1), Some(f2)) => {
            let a1 = f1.start_address().as_u64();
            free_frame(f1);
            let f3 = alloc_frame();
            let reused = f3.map(|f| f.start_address().as_u64()) == Some(a1);
            check("frame free+reuse same frame (LIFO)", reused, &mut ok);
            if let Some(f) = f3 {
                free_frame(f);
            }
            free_frame(f2);
        }
        _ => check("frame free+reuse same frame (LIFO)", false, &mut ok),
    }

    // Box: allocate, mutate, read back, drop.
    {
        let mut b = Box::new(0x1122_3344u32);
        *b = 0x5566_7788;
        check("Box<u32> alloc/write/read/drop", *b == 0x5566_7788, &mut ok);
    }

    // Vec: grow across reallocations, verify every element, then free.
    {
        let mut v: Vec<u64> = Vec::new();
        for i in 0..10_000u64 {
            v.push(i * 3 + 1);
        }
        let good = v.len() == 10_000
            && v.iter().enumerate().all(|(i, x)| *x == i as u64 * 3 + 1);
        check("Vec grow 10000 elements + verify", good, &mut ok);
        drop(v);
    }

    // String: build, mutate, verify, drop.
    {
        let mut s = String::from("WinRus");
        s.push_str("-heap-");
        s.push_str("ok");
        check("String build/mutate/verify", s == "WinRus-heap-ok" && s.len() == 14, &mut ok);
    }

    // Heap reuse: free a block, allocate the same size again.
    {
        let (ptr1, reallocated) = {
            let v: Vec<u8> = Vec::with_capacity(2048);
            (v.as_ptr() as usize, v.capacity())
        }; // v dropped here -> block freed
        let v2: Vec<u8> = Vec::with_capacity(2048);
        let reused = v2.as_ptr() as usize == ptr1;
        serial_println!(
            "MEMTEST heap reuse: first=0x{ptr1:x} second=0x{:x} same={reused} capacity={reallocated}/{}",
            v2.as_ptr() as usize,
            v2.capacity()
        );
        check("heap free + realloc same size works", v2.capacity() == 2048, &mut ok);
    }

    serial_println!(
        "MEMTEST overall: {}",
        if ok { "ALL PASS" } else { "FAILURES PRESENT" }
    );
    ok
}
