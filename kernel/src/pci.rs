//! Minimal PCI configuration-space access (ports 0xCF8/0xCFC) and
//! device scan. Enough to find the SATA AHCI controller (Stage 15)
//! and QEMU's e1000 NIC (Stage 16).

use x86_64::instructions::port::Port;

const CONFIG_ADDRESS: u16 = 0xCF8;
const CONFIG_DATA: u16 = 0xCFC;

#[derive(Clone, Copy, Debug)]
pub struct PciDevice {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub bar: [u32; 6],
}

fn addr(bus: u8, dev: u8, func: u8, off: u8) -> u32 {
    0x8000_0000
        | ((bus as u32) << 16)
        | (((dev & 31) as u32) << 11)
        | (((func & 7) as u32) << 8)
        | ((off & 0xFC) as u32)
}

pub fn read32(bus: u8, dev: u8, func: u8, off: u8) -> u32 {
    unsafe {
        Port::<u32>::new(CONFIG_ADDRESS).write(addr(bus, dev, func, off));
        Port::<u32>::new(CONFIG_DATA).read()
    }
}

#[allow(dead_code)] // used by later device drivers (Stage 16 NIC)
pub fn write32(bus: u8, dev: u8, func: u8, off: u8, val: u32) {
    unsafe {
        Port::<u32>::new(CONFIG_ADDRESS).write(addr(bus, dev, func, off));
        Port::<u32>::new(CONFIG_DATA).write(val);
    }
}

pub fn read16(bus: u8, dev: u8, func: u8, off: u8) -> u16 {
    (read32(bus, dev, func, off & 0xFC) >> (8 * (off & 2))) as u16
}

pub fn write16(bus: u8, dev: u8, func: u8, off: u8, val: u16) {
    let shift = 8 * (off & 2);
    let a = addr(bus, dev, func, off & 0xFC);
    unsafe {
        Port::<u32>::new(CONFIG_ADDRESS).write(a);
        let cur = Port::<u32>::new(CONFIG_DATA).read();
        let mask = !(0xFFFFu32 << shift);
        Port::<u32>::new(CONFIG_ADDRESS).write(a);
        Port::<u32>::new(CONFIG_DATA).write((cur & mask) | ((val as u32) << shift));
    }
}

/// Enable memory-space access and bus mastering (DMA) for a device.
pub fn enable_mem_dma(bus: u8, dev: u8, func: u8) {
    let cmd = read16(bus, dev, func, 0x04);
    write16(bus, dev, func, 0x04, cmd | 0x0006);
}

fn probe(bus: u8, dev: u8, func: u8) -> Option<PciDevice> {
    let v = read32(bus, dev, func, 0x00);
    let vendor = (v & 0xFFFF) as u16;
    if vendor == 0xFFFF {
        return None;
    }
    let class_prog = read32(bus, dev, func, 0x08);
    let mut bar = [0u32; 6];
    for i in 0..6 {
        bar[i] = read32(bus, dev, func, 0x10 + 4 * i as u8);
    }
    Some(PciDevice {
        bus,
        dev,
        func,
        vendor,
        device: (v >> 16) as u16,
        class: ((class_prog >> 24) & 0xFF) as u8,
        subclass: ((class_prog >> 16) & 0xFF) as u8,
        prog_if: ((class_prog >> 8) & 0xFF) as u8,
        bar,
    })
}

/// Scan all buses/functions; call `f` for each present device and stop
/// (returning true) when `f` returns true.
pub fn scan<F: FnMut(&PciDevice) -> bool>(mut f: F) -> bool {
    // Port-I/O config reads are slow under WHPX, so stop after the
    // first empty bus beyond bus 0 (bridges enumerate contiguously
    // from bus 0; QEMU's pc machine has just bus 0 populated).
    for bus in 0u16..=255 {
        let mut bus_devices = 0u32;
        for dev in 0u8..32 {
            let Some(d0) = probe(bus as u8, dev, 0) else { continue };
            let header = (read32(d0.bus, d0.dev, 0, 0x0C) >> 16) & 0xFF;
            let max_func = if header & 0x80 != 0 { 8 } else { 1 };
            for func in 0..max_func {
                let d = if func == 0 { d0 } else {
                    match probe(d0.bus, d0.dev, func) { Some(x) => x, None => continue }
                };
                bus_devices += 1;
                if f(&d) {
                    return true;
                }
            }
        }
        if bus >= 1 && bus_devices == 0 {
            break;
        }
    }
    false
}

/// Find the first SATA AHCI controller (class 01, subclass 06, prog-if 01).
/// Returns (bus, dev, func, BAR5 physical base).
pub fn find_ahci() -> Option<(u8, u8, u8, u64)> {
    let mut found = None;
    scan(|d| {
        if d.class == 0x01 && d.subclass == 0x06 {
            found = Some((d.bus, d.dev, d.func, (d.bar[5] & 0xFFFF_FFF0) as u64));
            return true;
        }
        false
    });
    found
}

/// Find the first device by class/subclass (e.g. Ethernet 02/00).
#[allow(dead_code)] // used by the Stage 16 NIC driver
pub fn find_by_class(class: u8, subclass: u8) -> Option<PciDevice> {
    let mut found = None;
    scan(|d| {
        if d.class == class && d.subclass == subclass {
            found = Some(*d);
            return true;
        }
        false
    });
    found
}
