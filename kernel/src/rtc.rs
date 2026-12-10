//! Hardware real-time clock (MC146818 CMOS, ports 0x70/0x71).
//! Reads date/time from the hardware clock; a once-per-second
//! update-ended interrupt (IRQ8) drives the taskbar clock refresh.

use x86_64::instructions::port::Port;
use crate::serial_println;

#[derive(Clone, Copy, Debug)]
pub struct DateTime {
    pub sec: u8,
    pub min: u8,
    pub hour: u8,
    pub day: u8,
    pub month: u8,
    pub year: u16,
}

fn cmos_read(reg: u8) -> u8 {
    unsafe {
        Port::<u8>::new(0x70).write(0x80 | reg); // bit7: disable NMI while accessing
        Port::<u8>::new(0x71).read()
    }
}

fn cmos_write(reg: u8, val: u8) {
    unsafe {
        Port::<u8>::new(0x70).write(0x80 | reg);
        Port::<u8>::new(0x71).write(val);
    }
}

pub fn read_reg(reg: u8) -> u8 {
    cmos_read(reg)
}

/// Configure: binary data mode + 24-hour format + update-ended interrupt
/// (fires once per second). Periodic interrupt stays off.
pub fn init() {
    let old_b = cmos_read(0x0B);
    let new_b = (old_b | 0x16) & !0x20; // DM | 24H | UEI, PIE off
    cmos_write(0x0B, new_b);
    let dt = read();
    serial_println!(
        "RTC IST: {:04}-{:02}-{:02} {:02}:{:02}:{:02} (UTC+05:30, regB 0x{old_b:02X} -> 0x{new_b:02X}, update-ended IRQ8 on)",
        dt.year, dt.month, dt.day, dt.hour, dt.min, dt.sec
    );
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            if leap { 29 } else { 28 }
        }
        _ => 30,
    }
}

fn bcd_to_bin(v: u8) -> u8 {
    ((v >> 4) * 10) + (v & 0x0F)
}

pub fn read() -> DateTime {
    // Read until two consecutive register-B values agree (no update in flight).
    let mut b = cmos_read(0x0B);
    loop {
        let sec = cmos_read(0x00);
        let min = cmos_read(0x02);
        let hour_raw = cmos_read(0x04);
        let day = cmos_read(0x07);
        let month = cmos_read(0x08);
        let year = cmos_read(0x09);
        let century = cmos_read(0x32);
        let b2 = cmos_read(0x0B);
        if b == b2 {
            b = b2;
            let binary = b & 0x04 != 0;
            let conv = |v: u8| if binary { v } else { bcd_to_bin(v) };
            let mut hour = conv(hour_raw & 0x7F);
            let pm_flag = hour_raw & 0x80 != 0;
            if b & 0x02 == 0 {
                // 12-hour format
                if pm_flag && hour < 12 {
                    hour += 12;
                } else if !pm_flag && hour == 12 {
                    hour = 0;
                }
            }
            let mut full_year = conv(year) as u16;
            let cen = conv(century) as u16;
            if (2000..=2099).contains(&cen) || cen == 20 {
                full_year += cen * 100;
            } else if cen == 19 {
                full_year += 1900;
            } else {
                full_year += 2000;
            }
            let mut dt = DateTime {
                sec: conv(sec),
                min: conv(min),
                hour,
                day: conv(day),
                month: conv(month),
                year: full_year,
            };
            // The CMOS clock holds UTC. Convert to India Standard Time
            // (UTC+05:30), rolling the date forward past midnight when
            // needed (correct across month/year/leap boundaries).
            let total = dt.hour as u32 * 60 + dt.min as u32 + 330;
            dt.hour = ((total / 60) % 24) as u8;
            dt.min = (total % 60) as u8;
            if total >= 1440 {
                dt.day += 1;
                if dt.day > days_in_month(dt.year, dt.month) {
                    dt.day = 1;
                    dt.month += 1;
                    if dt.month > 12 {
                        dt.month = 1;
                        dt.year += 1;
                    }
                }
            }
            return dt;
        }
        b = b2;
    }
}

fn put2(buf: &mut [u8], pos: &mut usize, v: u8) {
    buf[*pos] = b'0' + (v / 10) % 10;
    *pos += 1;
    buf[*pos] = b'0' + v % 10;
    *pos += 1;
}

fn put4(buf: &mut [u8], pos: &mut usize, v: u16) {
    buf[*pos] = b'0' + ((v / 1000) % 10) as u8;
    *pos += 1;
    buf[*pos] = b'0' + ((v / 100) % 10) as u8;
    *pos += 1;
    buf[*pos] = b'0' + ((v / 10) % 10) as u8;
    *pos += 1;
    buf[*pos] = b'0' + (v % 10) as u8;
    *pos += 1;
}

/// "HH:MM:SS" into buf, returns length (8).
pub fn format_time(buf: &mut [u8], dt: &DateTime) -> usize {
    let mut p = 0;
    put2(buf, &mut p, dt.hour);
    buf[p] = b':';
    p += 1;
    put2(buf, &mut p, dt.min);
    buf[p] = b':';
    p += 1;
    put2(buf, &mut p, dt.sec);
    p
}

/// "YYYY-MM-DD" into buf, returns length (10).
pub fn format_date(buf: &mut [u8], dt: &DateTime) -> usize {
    let mut p = 0;
    put4(buf, &mut p, dt.year);
    buf[p] = b'-';
    p += 1;
    put2(buf, &mut p, dt.month);
    buf[p] = b'-';
    p += 1;
    put2(buf, &mut p, dt.day);
    p
}
