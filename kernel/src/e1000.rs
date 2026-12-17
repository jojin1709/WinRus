//! Intel 82540EM (QEMU `e1000`) NIC driver: MMIO register access,
//! EEPROM MAC read, polled RX/TX descriptor rings (no interrupts;
//! the kernel main loop polls). All waits are TSC-bounded.

use alloc::vec::Vec;
use core::ptr::{addr_of_mut, read_volatile, write_volatile};

use crate::{memory, pci, serial_println};

const REG_CTRL: usize = 0x0000;
const REG_STATUS: usize = 0x0008;
const REG_EERD: usize = 0x0014;
const REG_IMC: usize = 0x00D8;
const REG_RCTL: usize = 0x0100;
const REG_TCTL: usize = 0x0400;
const REG_TIPG: usize = 0x0410;
const REG_RDBAL: usize = 0x2800;
const REG_RDBAH: usize = 0x2804;
const REG_RDLEN: usize = 0x2808;
const REG_RDH: usize = 0x2810;
const REG_RDT: usize = 0x2818;
const REG_TDBAL: usize = 0x3800;
const REG_TDBAH: usize = 0x3804;
const REG_TDLEN: usize = 0x3808;
const REG_TDH: usize = 0x3810;
const REG_TDT: usize = 0x3818;
const REG_RAL0: usize = 0x5400;
const REG_RAH0: usize = 0x5404;
const REG_MTA: usize = 0x5200;

// Register bits verified against QEMU hw/net/e1000x_regs.h:
// CTRL: FD=bit0, ASDE=bit5 (0x20), SLU=bit6 (0x40), RST=bit26 (0x04000000)
// TCTL: EN=bit1 (0x02), BCE=bit2, PSP=bit3 (0x08), CT bits4-7, COLD bits12-21
// RCTL: EN=bit1, BAM=bit15 (0x8000), SECRC=bit26; BSIZE=0 => 2048-byte buffers
// EERD: START=bit0, DONE=bit4 (0x10), DATA at bits 16..31

const NUM_RX: usize = 32;
const NUM_TX: usize = 32;
const BUF_SIZE: usize = 2048;

pub struct Nic {
    mmio: u64, // identity VA (via memory::map_mmio)
    pub mac: [u8; 6],
    rx_ring_phys: u64,
    tx_ring_phys: u64,
    rx_bufs: [u64; NUM_RX], // physical buffer addresses
    tx_bufs: [u64; NUM_TX],
    rx_head: usize,
    tx_tail: usize,
}

static mut NIC: Option<Nic> = None;

fn tsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

impl Nic {
    fn reg(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.mmio + off as u64) as *const u32) }
    }
    fn set_reg(&mut self, off: usize, val: u32) {
        unsafe { write_volatile((self.mmio + off as u64) as *mut u32, val) }
    }
}

fn alloc_zeroed_frame() -> Option<u64> {
    let f = memory::alloc_frame()?;
    let phys = f.start_address().as_u64();
    let ptr = memory::phys_ptr::<u8>(phys);
    for i in 0..4096 {
        unsafe { write_volatile(ptr.add(i), 0) };
    }
    Some(phys)
}

/// Read one EEPROM word via EERD (start bit 0, done bit 4).
fn eeprom_read(nic: &mut Nic, addr: u16) -> u16 {
    nic.set_reg(REG_EERD, ((addr as u32) << 8) | 1);
    let deadline = tsc().wrapping_add(200_000_000);
    loop {
        let v = nic.reg(REG_EERD);
        if v & 0x10 != 0 {
            return (v >> 16) as u16;
        }
        if tsc() > deadline {
            return 0;
        }
    }
}

pub fn init() -> bool {
    unsafe {
        if (*addr_of_mut!(NIC)).is_some() {
            return true;
        }
    }
    // QEMU e1000: 8086:100E (82540EM). Any class-0200 NIC with that
    // vendor/device pair is treated as e1000-family; others ignored.
    let mut found = None;
    pci::scan(|d| {
        if d.vendor == 0x8086 && (d.device == 0x100E || d.device == 0x100F || d.device == 0x1010) {
            found = Some(*d);
            return true;
        }
        false
    });
    let Some(dev) = found else {
        serial_println!("NET: no e1000 NIC found (networking unavailable)");
        return false;
    };
    pci::enable_mem_dma(dev.bus, dev.dev, dev.func);
    let bar0 = (dev.bar[0] & 0xFFFF_FFF0) as u64;
    let mmio = memory::map_mmio(bar0, 32); // 128 KiB register space (identity VA)
    serial_println!("NET: e1000 at PCI {}:{}.{} BAR0=0x{bar0:x}", dev.bus, dev.dev, dev.func);

    let ring_rx = alloc_zeroed_frame();
    let ring_tx = alloc_zeroed_frame();
    let (Some(ring_rx), Some(ring_tx)) = (ring_rx, ring_tx) else {
        serial_println!("NET: out of frames for descriptor rings");
        return false;
    };
    let mut rx_bufs = [0u64; NUM_RX];
    let mut tx_bufs = [0u64; NUM_TX];
    for b in rx_bufs.iter_mut().chain(tx_bufs.iter_mut()) {
        match alloc_zeroed_frame() {
            Some(p) => *b = p,
            None => {
                serial_println!("NET: out of frames for packet buffers");
                return false;
            }
        }
    }
    let mut nic = Nic {
        mmio,
        mac: [0; 6],
        rx_ring_phys: ring_rx,
        tx_ring_phys: ring_tx,
        rx_bufs,
        tx_bufs,
        rx_head: 0,
        tx_tail: 0,
    };
    // Reset (CTRL.RST = bit26, self-clearing), mask interrupts, clear
    // the multicast table, then set link up.
    nic.set_reg(REG_CTRL, nic.reg(REG_CTRL) | 0x0400_0000);
    let deadline = tsc().wrapping_add(300_000_000);
    while nic.reg(REG_CTRL) & 0x0400_0000 != 0 && tsc() < deadline {}
    nic.set_reg(REG_IMC, 0xFFFF_FFFF); // mask all interrupts (polling)
    for i in 0..128 {
        nic.set_reg(REG_MTA + i * 4, 0);
    }
    // MAC: RAL0/RAH0 are loaded from EEPROM by the hardware at reset.
    // Fall back to direct EEPROM words 0..2 (read twice: the first
    // read right after reset can race the EEPROM sequencer).
    let lo = nic.reg(REG_RAL0);
    let hi = nic.reg(REG_RAH0);
    nic.mac = [
        (lo & 0xFF) as u8, ((lo >> 8) & 0xFF) as u8, ((lo >> 16) & 0xFF) as u8, (lo >> 24) as u8,
        (hi & 0xFF) as u8, ((hi >> 8) & 0xFF) as u8,
    ];
    if nic.mac == [0; 6] || nic.mac == [0xFF; 6] {
        let mut w = [0u16; 3];
        for i in 0..3 {
            let _ = eeprom_read(&mut nic, i as u16);
            w[i] = eeprom_read(&mut nic, i as u16);
        }
        nic.mac = [
            (w[0] & 0xFF) as u8, (w[0] >> 8) as u8,
            (w[1] & 0xFF) as u8, (w[1] >> 8) as u8,
            (w[2] & 0xFF) as u8, (w[2] >> 8) as u8,
        ];
    }
    // Program receive address filters with our MAC.
    nic.set_reg(REG_RAL0, u32::from_le_bytes([nic.mac[0], nic.mac[1], nic.mac[2], nic.mac[3]]));
    nic.set_reg(REG_RAH0, (1u32 << 31) | ((nic.mac[5] as u32) << 8) | nic.mac[4] as u32);
    // CTRL: FD(0x01) | ASDE(0x20) | SLU(0x40), preserving reset defaults.
    nic.set_reg(REG_CTRL, nic.reg(REG_CTRL) | 0x01 | 0x20 | 0x40);

    // RX ring descriptors: buffer address per entry.
    for i in 0..NUM_RX {
        let d = memory::phys_ptr::<u64>(ring_rx + (i * 16) as u64);
        unsafe { write_volatile(d, rx_bufs[i]) };
    }
    nic.set_reg(REG_RDBAL, ring_rx as u32);
    nic.set_reg(REG_RDBAH, (ring_rx >> 32) as u32);
    nic.set_reg(REG_RDLEN, (NUM_RX * 16) as u32);
    nic.set_reg(REG_RDH, 0);
    nic.set_reg(REG_RDT, (NUM_RX - 1) as u32);
    // RCTL: EN(0x02) | BAM(0x8000) | SECRC(0x04000000), BSIZE=0 => 2048.
    nic.set_reg(REG_RCTL, 0x0400_8002);

    // TX ring descriptors (status cleared by zeroed frames).
    for i in 0..NUM_TX {
        let d = memory::phys_ptr::<u64>(ring_tx + (i * 16) as u64);
        unsafe { write_volatile(d, tx_bufs[i]) };
    }
    nic.set_reg(REG_TDBAL, ring_tx as u32);
    nic.set_reg(REG_TDBAH, (ring_tx >> 32) as u32);
    nic.set_reg(REG_TDLEN, (NUM_TX * 16) as u32);
    nic.set_reg(REG_TDH, 0);
    nic.set_reg(REG_TDT, 0);
    nic.set_reg(REG_TIPG, 0x0060_200A);
    // TCTL: EN(0x02) | PSP(0x08) | CT=0x0F<<4 | COLD=0x40<<12 = 0x000400FA.
    // (Verified in QEMU e1000x_regs.h: EN is bit1, PSP is bit3.)
    nic.set_reg(REG_TCTL, 0x0004_00FA);

    let status = nic.reg(REG_STATUS);
    let link_up = status & (1 << 1) != 0;
    let pci_cmd = pci::read16(dev.bus, dev.dev, dev.func, 0x04);
    serial_println!(
        "NET: e1000 ready mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} link={} STATUS=0x{status:x} PCIcmd=0x{pci_cmd:x} RCTL=0x{:x} TCTL=0x{:x}",
        nic.mac[0], nic.mac[1], nic.mac[2], nic.mac[3], nic.mac[4], nic.mac[5],
        if link_up { "up" } else { "down" },
        nic.reg(REG_RCTL), nic.reg(REG_TCTL)
    );
    unsafe {
        *addr_of_mut!(NIC) = Some(nic);
    }
    true
}

pub fn present() -> bool {
    unsafe { (*addr_of_mut!(NIC)).is_some() }
}

pub fn mac() -> [u8; 6] {
    unsafe { (*addr_of_mut!(NIC)).as_ref().map(|n| n.mac).unwrap_or([0; 6]) }
}

/// Current RX descriptor head index (hardware write position).
pub fn rx_rdh() -> u32 {
    with_nic(|nic| nic.reg(REG_RDH)).unwrap_or(0)
}

pub fn link_up() -> bool {
    unsafe {
        (*addr_of_mut!(NIC)).as_ref().map(|n| {
            let s = unsafe { read_volatile((n.mmio + REG_STATUS as u64) as *const u32) };
            s & (1 << 1) != 0
        }).unwrap_or(false)
    }
}

fn with_nic<R>(f: impl FnOnce(&mut Nic) -> R) -> Option<R> {
    unsafe { (*addr_of_mut!(NIC)).as_mut().map(f) }
}

/// Transmit one Ethernet frame (<=1514 bytes; padded by hardware).
/// Returns false on timeout/error.
pub fn send_frame(data: &[u8]) -> bool {
    if data.len() > BUF_SIZE {
        return false;
    }
    with_nic(|nic| {
        let idx = nic.tx_tail;
        let buf = memory::phys_ptr::<u8>(nic.tx_bufs[idx]);
        for (i, &b) in data.iter().enumerate() {
            unsafe { write_volatile(buf.add(i), b) };
        }
        let base = nic.tx_ring_phys + (idx * 16) as u64;
        // desc: addr(8) length u16@8, csum u8@10, cmd u8@11, status u8@12, css u8@13, special u16@14
        let len_ptr = memory::phys_ptr::<u16>(base + 8);
        let cmd_ptr = memory::phys_ptr::<u8>(base + 11);
        let sta_ptr = memory::phys_ptr::<u8>(base + 12);
        unsafe {
            write_volatile(len_ptr, data.len() as u16);
            write_volatile(cmd_ptr, 0x01 | 0x02 | 0x08); // EOP | IFCS | RS
        }
        nic.tx_tail = (idx + 1) % NUM_TX;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        nic.set_reg(REG_TDT, nic.tx_tail as u32);
        let deadline = tsc().wrapping_add(600_000_000);
        loop {
            let st = unsafe { read_volatile(sta_ptr) };
            if st & 1 != 0 {
                return true;
            }
            if tsc() > deadline {
                return false;
            }
        }
    })
    .unwrap_or(false)
}

/// Poll one received frame (Ethernet, without FCS). None if empty.
pub fn recv_frame(out: &mut Vec<u8>) -> bool {
    with_nic(|nic| {
        let idx = nic.rx_head;
        let base = nic.rx_ring_phys + (idx * 16) as u64;
        let sta_ptr = memory::phys_ptr::<u8>(base + 12);
        let st = unsafe { read_volatile(sta_ptr) };
        if st & 1 == 0 {
            return false;
        }
        let len = unsafe { read_volatile(memory::phys_ptr::<u16>(base + 8)) } as usize;
        // SECRC is set in RCTL, so the descriptor length excludes the FCS.
        let len = len.min(BUF_SIZE);
        out.clear();
        let buf = memory::phys_ptr::<u8>(nic.rx_bufs[idx]);
        for i in 0..len {
            out.push(unsafe { read_volatile(buf.add(i)) });
        }
        unsafe { write_volatile(sta_ptr, 0) };
        nic.rx_head = (idx + 1) % NUM_RX;
        nic.set_reg(REG_RDT, idx as u32);
        true
    })
    .unwrap_or(false)
}
