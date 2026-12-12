//! AHCI/SATA driver (Stage 15): PCI discovery, one port (slot 0,
//! polled), READ/WRITE DMA EXT sector transfers and IDENTIFY.
//! Buffers are allocator frames (physical) reached through the
//! physical-memory offset mapping; the ABAR MMIO range is
//! identity-mapped by `memory::map_mmio`. All waits are bounded.

use core::ptr::{addr_of_mut, read_volatile, write_volatile};

use crate::{memory, pci, serial_println};

const REG_GHC: usize = 0x04;
const REG_PI: usize = 0x0C;
const PORT_BASE: usize = 0x100;
const PORT_STRIDE: usize = 0x80;

const P_CLB: usize = 0x00;
const P_CLBU: usize = 0x04;
const P_FB: usize = 0x08;
const P_FBU: usize = 0x0C;
const P_IS: usize = 0x10;
const P_IE: usize = 0x14;
const P_CMD: usize = 0x18;
const P_TFD: usize = 0x20;
const P_SIG: usize = 0x24;
const P_SSTS: usize = 0x28;
const P_SCTL: usize = 0x2C;
const PR_SERR: usize = 0x30;
const PR_CI: usize = 0x38;

const GHC_AE: u32 = 1 << 31;
const CMD_ST: u32 = 1 << 0;
const CMD_FRE: u32 = 1 << 4;
const TFD_BSY: u32 = 1 << 7;
const TFD_DRQ: u32 = 1 << 3;
const TFD_ERR: u32 = 1 << 30;
const IS_TFES: u32 = 1 << 30;
const SIG_SATA: u32 = 0x0000_0101;

const CMD_READ_DMA_EXT: u8 = 0x25;
const CMD_WRITE_DMA_EXT: u8 = 0x35;
const CMD_IDENTIFY: u8 = 0xEC;

const MAX_POLLS: u32 = 400_000; // bounded waits (~0.4M MMIO reads)

/// TSC cycles. MMIO reads are slow under WHPX, so long waits are
/// TSC-deadline based (assuming >= 1 GHz TSC: 1e9 cycles ~= 0.3-1 s)
/// with MMIO polls only as fast-exit checks.
fn tsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}
fn tsc_delay(cycles: u64) {
    let end = tsc().wrapping_add(cycles);
    while tsc() < end {}
}

struct PortState {
    abar_virt: u64, // identity VA of ABAR (after map_mmio)
    port: usize,
    // Physical addresses of DMA structures (one frame each).
    cmdlist_phys: u64,
    cmdtable_phys: u64,
    data_phys: u64,
    rfis_phys: u64,
    total_sectors: u32,
}

static mut AHCI: Option<PortState> = None;

fn reg32(base: u64, off: usize) -> u32 {
    unsafe { read_volatile((base + off as u64) as *const u32) }
}
fn set32(base: u64, off: usize, v: u32) {
    unsafe { write_volatile((base + off as u64) as *mut u32, v) }
}
fn port_reg(state: &PortState, off: usize) -> u32 {
    reg32(state.abar_virt, PORT_BASE + state.port * PORT_STRIDE + off)
}
fn set_port(state: &PortState, off: usize, v: u32) {
    set32(state.abar_virt, PORT_BASE + state.port * PORT_STRIDE + off, v);
}

fn alloc_zeroed_frame() -> Option<u64> {
    let f = memory::alloc_frame()?;
    let phys = f.start_address().as_u64();
    let ptr = memory::phys_ptr::<u8>(phys);
    for i in 0..4096 {
        unsafe { *ptr.add(i) = 0 };
    }
    Some(phys)
}

unsafe fn wait_port_idle(base: u64, port: usize) -> bool {
    for _ in 0..MAX_POLLS {
        let cmd = reg32(base, PORT_BASE + port * PORT_STRIDE + P_CMD);
        if cmd & (CMD_ST | CMD_FRE) == 0 {
            return true;
        }
    }
    false
}

/// Issue one ATA command (slot 0) with a single-sector PRDT.
fn issue(state: &PortState, write: bool, command: u8, lba: u32, count: u16) -> bool {
    let clb = memory::phys_ptr::<u32>(state.cmdlist_phys);
    let ctb = memory::phys_ptr::<u32>(state.cmdtable_phys);
    unsafe {
        // Zero command-list entry 0 and the command table.
        for i in 0..8 { write_volatile(clb.add(i), 0); }
        for i in 0..64 { write_volatile(ctb.add(i), 0); }
        // Command header: CFL=5 FIS dwords, W=write, PRDTL=1.
        let mut dw0: u32 = 5 | (1 << 16);
        if write { dw0 |= 1 << 6; } else { dw0 |= 1 << 8; } // R: host receives data
        write_volatile(clb, dw0);
        write_volatile(clb.add(2), (state.cmdtable_phys & 0xFFFF_FFFF) as u32);
        write_volatile(clb.add(3), (state.cmdtable_phys >> 32) as u32);
        // Command FIS (host-to-device register FIS, type 0x27).
        let fis = ctb as *mut u8;
        for i in 0..64 { write_volatile(fis.add(i), 0); }
        write_volatile(fis.add(0), 0x27);
        write_volatile(fis.add(1), 0x80); // C=1
        write_volatile(fis.add(2), command);
        write_volatile(fis.add(4), (lba & 0xFF) as u8);
        write_volatile(fis.add(5), ((lba >> 8) & 0xFF) as u8);
        write_volatile(fis.add(6), ((lba >> 16) & 0xFF) as u8);
        write_volatile(fis.add(7), 0x40); // LBA mode
        write_volatile(fis.add(8), ((lba >> 24) & 0xFF) as u8);
        write_volatile(fis.add(9), 0); // LBA API is 32-bit (disk <= 16 MiB here)
        write_volatile(fis.add(10), 0);
        write_volatile(fis.add(12), (count & 0xFF) as u8);
        write_volatile(fis.add(13), ((count >> 8) & 0xFF) as u8);
        // PRDT at byte 128 of the command table: one 512-byte entry.
        let prdt = ctb.add(32) as *mut u32; // 128 bytes in
        write_volatile(prdt, (state.data_phys & 0xFFFF_FFFF) as u32);
        write_volatile(prdt.add(1), (state.data_phys >> 32) as u32);
        write_volatile(prdt.add(2), 0);
        write_volatile(prdt.add(3), 511); // byte count - 1
    }
    // Clear old errors, then issue on slot 0.
    set_port(state, PR_SERR, 0xFFFF_FFFF);
    set_port(state, P_IS, u32::MAX);
    set_port(state, PR_CI, 1);
    for _ in 0..MAX_POLLS {
        if port_reg(state, PR_CI) & 1 == 0 {
            let is = port_reg(state, P_IS);
            let tfd = port_reg(state, P_TFD);
            return is & IS_TFES == 0 && tfd & TFD_ERR == 0;
        }
    }
    false
}

pub fn init() -> bool {
    unsafe {
        if (*addr_of_mut!(AHCI)).is_some() {
            return true;
        }
    }
    let Some((bus, dev, func, bar5)) = pci::find_ahci() else {
        return false;
    };
    pci::enable_mem_dma(bus, dev, func);
    let abar = memory::map_mmio(bar5, 4);
    serial_println!("AHCI: controller at PCI {bus}:{dev}.{func} BAR5=0x{bar5:x} ABAR VA=0x{abar:x}");
    let cap = reg32(abar, 0x00);
    let np = (cap & 0x1F) as usize;
    serial_println!("AHCI: CAP=0x{cap:x} ports={} GHC=0x{:x}", np + 1, reg32(abar, REG_GHC));
    // HBA reset, then global AHCI enable, before touching ports.
    set32(abar, REG_GHC, 1);
    let deadline = tsc().wrapping_add(1_000_000_000);
    while reg32(abar, REG_GHC) & 1 != 0 && tsc() < deadline {}
    set32(abar, REG_GHC, GHC_AE);
    tsc_delay(10_000_000);
    let pi = reg32(abar, REG_PI);

    for port in 0..=np.min(31) {
        if pi != 0 && (pi >> port) & 1 == 0 {
            continue;
        }
        let pbase = abar + (PORT_BASE + port * PORT_STRIDE) as u64;
        serial_println!("AHCI: port {port} PI=0x{pi:x} SSTS=0x{:x} SIG=0x{:x} CMD=0x{:x}", reg32(pbase, P_SSTS), reg32(pbase, P_SIG), reg32(pbase, P_CMD));
        // CAP.SSS (staggered spin-up): the device stays unpowered until
        // PxCMD.SUD is set. Set it, let the link train, then COMRESET
        // if still down. Waits are TSC-deadline based (see tsc()).
        set32(pbase, P_CMD, reg32(pbase, P_CMD) | (1 << 5));
        let deadline = tsc().wrapping_add(1_000_000_000);
        while reg32(pbase, P_SSTS) & 0xF != 3 && tsc() < deadline {}
        if reg32(pbase, P_SSTS) & 0xF != 3 {
            set32(pbase, P_SCTL, 1);
            tsc_delay(20_000_000);
            set32(pbase, P_SCTL, 0);
            let deadline = tsc().wrapping_add(1_000_000_000);
            while reg32(pbase, P_SSTS) & 0xF != 3 && tsc() < deadline {}
            serial_println!("AHCI: port {port} after COMRESET SSTS=0x{:x} SIG=0x{:x}", reg32(pbase, P_SSTS), reg32(pbase, P_SIG));
        }
        // NOTE: PxSIG only becomes the SATA signature after the FIS
        // receive engine starts (the HBA sends the initial D2H FIS then).
        // So the signature check happens after engine start below.
        // Stop the port engine, attach DMA structures, restart.
        set32(pbase, P_CMD, reg32(pbase, P_CMD) & !(CMD_ST | CMD_FRE));
        if !unsafe { wait_port_idle(abar, port) } {
            serial_println!("AHCI: port {port} did not stop");
            continue;
        }
        let (Some(cmdlist), Some(cmdtable), Some(data), Some(rfis)) = (
            alloc_zeroed_frame(), alloc_zeroed_frame(), alloc_zeroed_frame(), alloc_zeroed_frame(),
        ) else {
            serial_println!("AHCI: out of frames for DMA structures");
            return false;
        };
        set32(pbase, P_CLB, cmdlist as u32);
        set32(pbase, P_CLBU, (cmdlist >> 32) as u32);
        set32(pbase, P_FB, rfis as u32);
        set32(pbase, P_FBU, (rfis >> 32) as u32);
        set32(pbase, P_IE, 0);
        set32(pbase, PR_SERR, 0xFFFF_FFFF);
        let state = PortState { abar_virt: abar, port, cmdlist_phys: cmdlist, cmdtable_phys: cmdtable, data_phys: data, rfis_phys: rfis, total_sectors: 0 };
        set32(pbase, P_CMD, reg32(pbase, P_CMD) | CMD_FRE | CMD_ST);
        let sig = reg32(pbase, P_SIG);
        serial_println!("AHCI: port {port} SIG after engine start: 0x{sig:x}");
        if sig != SIG_SATA {
            continue;
        }
        // IDENTIFY to size the disk.
        if !issue(&state, false, CMD_IDENTIFY, 0, 1) {
            serial_println!("AHCI: port {port} IDENTIFY failed");
            continue;
        }
        let id = memory::phys_ptr::<u16>(data);
        let word = |i: usize| unsafe { read_volatile(id.add(i)) };
        let lba28 = word(60) as u32 | ((word(61) as u32) << 16);
        let lba48 = word(100) as u64 | ((word(101) as u64) << 16) | ((word(102) as u64) << 32) | ((word(103) as u64) << 48);
        let total = if lba48 > lba28 as u64 && lba48 > 0 { lba48 as u32 } else { lba28 };
        serial_println!("AHCI: SATA disk on port {port}: {total} sectors ({} MiB)", (total as u64 * 512) / 1024 / 1024);
        let state = PortState { total_sectors: total, ..state };
        unsafe {
            *addr_of_mut!(AHCI) = Some(state);
        }
        return true;
    }
    serial_println!("AHCI: controller found but no SATA disk on any port");
    false
}

pub fn present() -> bool {
    unsafe { (*addr_of_mut!(AHCI)).is_some() }
}

pub fn total_sectors() -> u32 {
    unsafe { (*addr_of_mut!(AHCI)).as_ref().map(|s| s.total_sectors).unwrap_or(0) }
}

pub fn read_sector(lba: u32, buf: &mut [u8; 512]) -> bool {
    let ok = unsafe {
        let Some(s) = (*addr_of_mut!(AHCI)).as_ref() else { return false };
        issue(s, false, CMD_READ_DMA_EXT, lba, 1)
    };
    if !ok { return false; }
    let data = memory::phys_ptr::<u8>(unsafe { (*addr_of_mut!(AHCI)).as_ref().unwrap().data_phys });
    for i in 0..512 {
        buf[i] = unsafe { read_volatile(data.add(i)) };
    }
    true
}

pub fn write_sector(lba: u32, buf: &[u8; 512]) -> bool {
    let data_phys = unsafe {
        let Some(s) = (*addr_of_mut!(AHCI)).as_ref() else { return false };
        s.data_phys
    };
    let data = memory::phys_ptr::<u8>(data_phys);
    for i in 0..512 {
        unsafe { write_volatile(data.add(i), buf[i]) };
    }
    let ok = unsafe {
        let s = (*addr_of_mut!(AHCI)).as_ref().unwrap();
        issue(s, true, CMD_WRITE_DMA_EXT, lba, 1)
    };
    if ok {
        // Flush: a second no-data command is overkill; WRITE DMA EXT
        // completion on QEMU implies the data reached the device.
    }
    ok
}
