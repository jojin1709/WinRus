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

/// Days since 1970-01-01 for a civil date (Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = ((m + 9) % 12) as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Inverse of days_from_civil.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Seconds since the Unix epoch (UTC) for the current RTC time.
/// The RTC is read in IST (UTC+05:30) by `read()`, so subtract the
/// offset back out. Used for FSv2 per-entry timestamps.
pub fn unix_seconds() -> u32 {
    let dt = read();
    let days = days_from_civil(dt.year as i64, dt.month as u32, dt.day as u32);
    let local = days * 86400 + dt.hour as i64 * 3600 + dt.min as i64 * 60 + dt.sec as i64;
    (local - 19800).max(0) as u32
}

/// Break a Unix timestamp back into an IST DateTime for display.
pub fn from_unix(ts: u32) -> DateTime {
    let local = ts as i64 + 19800;
    let days = local.div_euclid(86400);
    let secs = local.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    DateTime {
        sec: (secs % 60) as u8,
        min: ((secs / 60) % 60) as u8,
        hour: (secs / 3600) as u8,
        day: d as u8,
        month: m as u8,
        year: y as u16,
    }
}

/// "YYYY-MM-DD HH:MM" for a Unix timestamp into buf (16 bytes).
pub fn format_unix(buf: &mut [u8], ts: u32) -> usize {
    let dt = from_unix(ts);
    let mut p = 0;
    put4(buf, &mut p, dt.year);
    buf[p] = b'-'; p += 1;
    put2(buf, &mut p, dt.month);
    buf[p] = b'-'; p += 1;
    put2(buf, &mut p, dt.day);
    buf[p] = b' '; p += 1;
    put2(buf, &mut p, dt.hour);
    buf[p] = b':'; p += 1;
    put2(buf, &mut p, dt.min);
    p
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
