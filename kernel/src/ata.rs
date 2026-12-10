//! IDE/ATA PIO driver (primary bus, slave drive, LBA28 - the boot
//! drive is primary master, the WinRusFS disk is primary slave).
//! Sector-at-a-time polling transfers; bounded waits everywhere so a
//! missing disk is reported, never an infinite hang.

use x86_64::instructions::port::Port;

const BASE: u16 = 0x1F0;
const REG_DATA: u16 = BASE;
const REG_COUNT: u16 = BASE + 2;
const REG_LBA0: u16 = BASE + 3;
const REG_LBA1: u16 = BASE + 4;
const REG_LBA2: u16 = BASE + 5;
const REG_DRIVE: u16 = BASE + 6;
const REG_CMD: u16 = BASE + 7;
const REG_STATUS: u16 = BASE + 7;

const CMD_READ: u8 = 0x20;
const CMD_WRITE: u8 = 0x30;
const CMD_FLUSH: u8 = 0xE7;

const STATUS_BSY: u8 = 0x80;
const STATUS_DRDY: u8 = 0x40;
const STATUS_DRQ: u8 = 0x08;
const STATUS_ERR: u8 = 0x01;

const MAX_POLLS: u32 = 200_000;

unsafe fn out(reg: u16, val: u8) {
    unsafe { Port::<u8>::new(reg).write(val) }
}
unsafe fn inp(reg: u16) -> u8 {
    unsafe { Port::<u8>::new(reg).read() }
}

unsafe fn wait_bsy() -> bool {
    for _ in 0..MAX_POLLS {
        let s = unsafe { inp(REG_STATUS) };
        if s == 0xFF {
            return false; // no device on the bus
        }
        if s & STATUS_BSY == 0 {
            return true;
        }
    }
    false
}

unsafe fn wait_drq() -> bool {
    for _ in 0..MAX_POLLS {
        let s = unsafe { inp(REG_STATUS) };
        if s == 0xFF || s & STATUS_ERR != 0 {
            return false;
        }
        if s & STATUS_BSY == 0 && s & STATUS_DRQ != 0 {
            return true;
        }
    }
    false
}

unsafe fn select_slave() {
    unsafe { out(REG_DRIVE, 0xF0) };
    // 400ns delay: read status a few times.
    for _ in 0..4 {
        let _ = unsafe { inp(REG_STATUS) };
    }
}

pub fn probe() -> bool {
    unsafe {
        select_slave();
        if !wait_bsy() {
            return false;
        }
        let s = inp(REG_STATUS);
        s != 0xFF && s & STATUS_DRDY != 0
    }
}

fn setup_lba(lba: u32) {
    unsafe {
        out(REG_COUNT, 1);
        out(REG_LBA0, (lba & 0xFF) as u8);
        out(REG_LBA1, ((lba >> 8) & 0xFF) as u8);
        out(REG_LBA2, ((lba >> 16) & 0xFF) as u8);
        out(REG_DRIVE, 0xF0 | (((lba >> 24) & 0x0F) as u8));
    }
}

pub fn read_sector(lba: u32, buf: &mut [u8; 512]) -> bool {
    unsafe {
        select_slave();
        if !wait_bsy() {
            return false;
        }
        setup_lba(lba);
        out(REG_CMD, CMD_READ);
        if !wait_drq() {
            return false;
        }
        let mut data_port = Port::<u16>::new(REG_DATA);
        for i in 0..256 {
            let w = data_port.read();
            buf[i * 2] = (w & 0xFF) as u8;
            buf[i * 2 + 1] = (w >> 8) as u8;
        }
        true
    }
}

pub fn write_sector(lba: u32, data: &[u8; 512]) -> bool {
    unsafe {
        select_slave();
        if !wait_bsy() {
            return false;
        }
        setup_lba(lba);
        out(REG_CMD, CMD_WRITE);
        if !wait_drq() {
            return false;
        }
        let mut data_port = Port::<u16>::new(REG_DATA);
        for i in 0..256 {
            let w = (data[i * 2] as u16) | ((data[i * 2 + 1] as u16) << 8);
            data_port.write(w);
        }
        if !wait_bsy() {
            return false;
        }
        // Flush cache so data survives power-off.
        out(REG_CMD, CMD_FLUSH);
        wait_bsy()
    }
}
