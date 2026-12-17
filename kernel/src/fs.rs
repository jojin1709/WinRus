//! WinRusFS: a small persistent filesystem on the data disk
//! (IDE PIO slave by default, SATA/AHCI when attached that way).
//!
//! Layout:
//! - sector 0: superblock ("WINRUSFS", version 2, totals, features)
//! - sectors 1..17: directory table, 128 entries x 64 bytes (entry 0 = root)
//! - sectors 17..25: FSv2 extent table, 128 slots x 32 bytes
//!   (4 extents per file: start u32 LE + length u32 LE in sectors)
//! - sectors 32..end: file data, fragmented across up to 4 extents
//!
//! Directory entries: name[24] (NUL-terminated), kind (0 free / 1 file /
//! 2 dir) at 24, parent entry index (u16 LE) at 28, first start sector
//! (u32 LE) at 32, size bytes (u32 LE) at 36, in-use flag at 40,
//! extent count at 45 (0 = legacy single extent at 32), ctime (u32 unix)
//! at 46, mtime (u32 unix) at 50.
//! The directory + extent tables are cached in RAM and written back on
//! every change. v1 disks are migrated in place at mount (their single
//! extent becomes a one-extent list; timestamps start at 0). A boot-time
//! fsck reports inconsistencies on serial but never repairs silently.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ptr::addr_of_mut;

use crate::{ata, serial_println};

pub const TOTAL_SECTORS: u32 = 65536; // fallback when IDENTIFY fails
const ENTRY_COUNT: usize = 128;
const ENTRY_SIZE: usize = 64;
const DIR_FIRST_SECTOR: u32 = 1;
const DIR_SECTORS: u32 = 16;
const EXT_FIRST_SECTOR: u32 = 17;
const EXT_SECTORS: u32 = 8; // 128 slots x 32 bytes = 8 sectors
const EXT_PER_FILE: usize = 4;
const EXT_SLOT_SIZE: usize = 32;
const DATA_START: u32 = 32;
const MAGIC: &[u8; 8] = b"WINRUSFS";
const VERSION: u32 = 2;
pub const MAX_FILE_SIZE: usize = 16 * 1024 * 1024; // 16 MiB per file
// Superblock feature bits (offset 24).
const FEAT_EXTENTS: u32 = 1;
const FEAT_TIMESTAMPS: u32 = 2;

const NAME_OFF: usize = 0;
const NAME_LEN: usize = 24;
const KIND_OFF: usize = 24;
const PARENT_OFF: usize = 28;
const START_OFF: usize = 32;
const SIZE_OFF: usize = 36;
const USED_OFF: usize = 40;
// Stage 10 recycle-bin metadata, stored in spare entry bytes:
// original parent entry index (u16) and "name had a ~N suffix" flag.
const ORIG_PARENT_OFF: usize = 42;
const TRASH_SUFFIX_FLAG_OFF: usize = 44;
const EXT_COUNT_OFF: usize = 45;
const CTIME_OFF: usize = 46;
const MTIME_OFF: usize = 50;
pub const RECYCLE_NAME: &str = ".recycle";

const KIND_FILE: u8 = 1;
const KIND_DIR: u8 = 2;

pub struct Fs {
    mounted: bool,
    dir: [u8; ENTRY_COUNT * ENTRY_SIZE],
    ext: [u8; ENTRY_COUNT * EXT_SLOT_SIZE],
    total_sectors: u32,
    version: u32,
    fsck_problems: u32,
}

static mut FS: Option<Fs> = None;

static FS_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Serialize Fs access between main-loop and syscall contexts with a
/// spinlock held with interrupts ENABLED (only the test-and-set runs
/// with interrupts off). The previous implementation disabled
/// interrupts for entire filesystem operations (disk copies took
/// seconds), stalling the timer heartbeat and all input. Called
/// only from main-loop and syscall contexts - never from IRQ
/// handlers - so IF-on spinning cannot self-deadlock: the holder
/// always gets scheduled back by the round-robin timer.
static FS_OWNER_RSP: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn current_rsp() -> u64 {
    let rsp: u64;
    unsafe {
        core::arch::asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack));
    }
    rsp
}

fn with_fs<R>(f: impl FnOnce(&mut Fs) -> R) -> Option<R> {
    use core::sync::atomic::Ordering;
    // Re-entrancy guard: a nested with_fs from the SAME stack would
    // spin forever on FS_LOCK (the holder is this very call stack).
    // Detect it by comparing stack pointers: if the lock is held and
    // our RSP sits just below the owner's RSP on the same stack
    // (< 1 MiB deeper), return None (callers map that to Err/default).
    // A caller on a DIFFERENT stack (e.g. a user process's kernel
    // stack while the main loop holds the lock) spins normally and
    // is scheduled back by the timer round-robin.
    if FS_LOCK.load(Ordering::Acquire) {
        let owner = FS_OWNER_RSP.load(Ordering::Relaxed);
        let mine = current_rsp();
        if owner != 0 && mine <= owner && owner - mine < 1024 * 1024 {
            serial_println!("FS REENTRANT with_fs blocked (owner rsp={owner:#x})");
            return None;
        }
    }
    loop {
        let mut got = false;
        crate::serial::with_disabled(|| {
            if !FS_LOCK.swap(true, Ordering::Acquire) {
                got = true;
            }
        });
        if got {
            break;
        }
        core::hint::spin_loop();
    }
    FS_OWNER_RSP.store(current_rsp(), Ordering::Relaxed);
    let r = unsafe { (*addr_of_mut!(FS)).as_mut().map(f) };
    FS_OWNER_RSP.store(0, Ordering::Relaxed);
    FS_LOCK.store(false, Ordering::Release);
    r
}

impl Fs {
    fn entry_off(idx: usize) -> usize {
        idx * ENTRY_SIZE
    }
    fn in_use(&self, idx: usize) -> bool {
        self.dir[Self::entry_off(idx) + USED_OFF] != 0
    }
    fn kind(&self, idx: usize) -> u8 {
        self.dir[Self::entry_off(idx) + KIND_OFF]
    }
    fn parent(&self, idx: usize) -> usize {
        let o = Self::entry_off(idx) + PARENT_OFF;
        u16::from_le_bytes([self.dir[o], self.dir[o + 1]]) as usize
    }
    fn start_sector(&self, idx: usize) -> u32 {
        let o = Self::entry_off(idx) + START_OFF;
        u32::from_le_bytes([self.dir[o], self.dir[o + 1], self.dir[o + 2], self.dir[o + 3]])
    }
    fn size(&self, idx: usize) -> u32 {
        let o = Self::entry_off(idx) + SIZE_OFF;
        u32::from_le_bytes([self.dir[o], self.dir[o + 1], self.dir[o + 2], self.dir[o + 3]])
    }
    fn name(&self, idx: usize) -> String {
        let o = Self::entry_off(idx) + NAME_OFF;
        let bytes = &self.dir[o..o + NAME_LEN];
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(NAME_LEN);
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    }
    fn set_name(&mut self, idx: usize, name: &str) {
        let o = Self::entry_off(idx) + NAME_OFF;
        for b in &mut self.dir[o..o + NAME_LEN] {
            *b = 0;
        }
        let bytes = name.as_bytes();
        let n = bytes.len().min(NAME_LEN - 1);
        self.dir[o..o + n].copy_from_slice(&bytes[..n]);
    }
    fn set_fields(&mut self, idx: usize, kind: u8, parent: usize, start: u32, size: u32) {
        let o = Self::entry_off(idx);
        self.dir[o + KIND_OFF] = kind;
        self.dir[o + USED_OFF] = 1;
        self.dir[o + PARENT_OFF..o + PARENT_OFF + 2].copy_from_slice(&(parent as u16).to_le_bytes());
        self.dir[o + START_OFF..o + START_OFF + 4].copy_from_slice(&start.to_le_bytes());
        self.dir[o + SIZE_OFF..o + SIZE_OFF + 4].copy_from_slice(&size.to_le_bytes());
    }
    fn ctime(&self, idx: usize) -> u32 {
        let o = Self::entry_off(idx) + CTIME_OFF;
        u32::from_le_bytes([self.dir[o], self.dir[o + 1], self.dir[o + 2], self.dir[o + 3]])
    }
    fn mtime(&self, idx: usize) -> u32 {
        let o = Self::entry_off(idx) + MTIME_OFF;
        u32::from_le_bytes([self.dir[o], self.dir[o + 1], self.dir[o + 2], self.dir[o + 3]])
    }
    fn set_times(&mut self, idx: usize, ct: u32, mt: u32) {
        let o = Self::entry_off(idx);
        self.dir[o + CTIME_OFF..o + CTIME_OFF + 4].copy_from_slice(&ct.to_le_bytes());
        self.dir[o + MTIME_OFF..o + MTIME_OFF + 4].copy_from_slice(&mt.to_le_bytes());
    }
    /// Stamp mtime now (and ctime too when `create`).
    fn stamp(&mut self, idx: usize, create: bool) {
        let now = crate::rtc::unix_seconds();
        let ct = if create { now } else { self.ctime(idx) };
        self.set_times(idx, ct, now);
    }
    /// ctime = now, mtime unchanged (rename/move/trash/restore).
    fn stamp_change(&mut self, idx: usize) {
        let now = crate::rtc::unix_seconds();
        let o = Self::entry_off(idx);
        self.dir[o + CTIME_OFF..o + CTIME_OFF + 4].copy_from_slice(&now.to_le_bytes());
    }
    /// Extent list (start sector, length in sectors) for a file.
    /// Legacy v1 entries (count 0) read as one extent at START_OFF.
    fn extents(&self, idx: usize) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        if self.kind(idx) != KIND_FILE {
            return out;
        }
        let o = Self::entry_off(idx);
        let count = self.dir[o + EXT_COUNT_OFF] as usize;
        if count == 0 {
            let sz = self.size(idx);
            if sz > 0 {
                out.push((self.start_sector(idx), sz.div_ceil(512)));
            }
            return out;
        }
        let eo = idx * EXT_SLOT_SIZE;
        for i in 0..count.min(EXT_PER_FILE) {
            let s = eo + i * 8;
            let start = u32::from_le_bytes([self.ext[s], self.ext[s + 1], self.ext[s + 2], self.ext[s + 3]]);
            let len = u32::from_le_bytes([self.ext[s + 4], self.ext[s + 5], self.ext[s + 6], self.ext[s + 7]]);
            if len > 0 {
                out.push((start, len));
            }
        }
        out
    }
    fn set_extents(&mut self, idx: usize, frags: &[(u32, u32)]) {
        let eo = idx * EXT_SLOT_SIZE;
        for b in &mut self.ext[eo..eo + EXT_SLOT_SIZE] {
            *b = 0;
        }
        for (i, &(start, len)) in frags.iter().enumerate().take(EXT_PER_FILE) {
            let s = eo + i * 8;
            self.ext[s..s + 4].copy_from_slice(&start.to_le_bytes());
            self.ext[s + 4..s + 8].copy_from_slice(&len.to_le_bytes());
        }
        let o = Self::entry_off(idx);
        self.dir[o + EXT_COUNT_OFF] = frags.len().min(EXT_PER_FILE) as u8;
        // Keep START_OFF = first extent start (v1-compatible view).
        let first = frags.first().map(|f| f.0).unwrap_or(0);
        self.dir[o + START_OFF..o + START_OFF + 4].copy_from_slice(&first.to_le_bytes());
    }
    fn save_ext_table(&mut self) -> bool {
        let mut ok = true;
        for i in 0..EXT_SECTORS {
            let mut sector = [0u8; 512];
            let src = (i as usize) * 512;
            sector.copy_from_slice(&self.ext[src..src + 512]);
            if !ata::write_sector(EXT_FIRST_SECTOR + i, &sector) {
                ok = false;
                break;
            }
        }
        ok
    }
    fn orig_parent(&self, idx: usize) -> usize {
        let o = Self::entry_off(idx) + ORIG_PARENT_OFF;
        u16::from_le_bytes([self.dir[o], self.dir[o + 1]]) as usize
    }
    fn set_orig_parent(&mut self, idx: usize, parent: usize) {
        let o = Self::entry_off(idx) + ORIG_PARENT_OFF;
        self.dir[o..o + 2].copy_from_slice(&(parent as u16).to_le_bytes());
    }
    fn set_parent(&mut self, idx: usize, parent: usize) {
        let o = Self::entry_off(idx) + PARENT_OFF;
        self.dir[o..o + 2].copy_from_slice(&(parent as u16).to_le_bytes());
    }
    fn clear_trash_meta(&mut self, idx: usize) {
        let o = Self::entry_off(idx);
        self.dir[o + ORIG_PARENT_OFF] = 0;
        self.dir[o + ORIG_PARENT_OFF + 1] = 0;
        self.dir[o + TRASH_SUFFIX_FLAG_OFF] = 0;
    }
    /// Allocate a fresh entry (name forced unique by caller checks).
    /// Does not save; caller saves after any follow-up field writes
    /// that must be atomic with the allocation... except `create`,
    /// which saves immediately. Zeroes spare bytes so no stale
    /// recycle metadata leaks from a previous occupant.
    fn alloc_entry(&mut self, parent: usize, name: &str, is_dir_entry: bool) -> Result<usize, &'static str> {
        if self.kind(parent) != KIND_DIR {
            return Err("parent is not a folder");
        }
        let Some(idx) = (1..ENTRY_COUNT).find(|&i| !self.in_use(i)) else {
            return Err("directory table full");
        };
        let o = Self::entry_off(idx);
        for b in &mut self.dir[o + USED_OFF + 1..o + ENTRY_SIZE] {
            *b = 0;
        }
        self.set_name(idx, name);
        self.set_fields(idx, if is_dir_entry { KIND_DIR } else { KIND_FILE }, parent, 0, 0);
        self.set_extents(idx, &[]);
        self.stamp(idx, true);
        Ok(idx)
    }
    fn recycle_idx(&self) -> Option<usize> {
        self.find_child(0, RECYCLE_NAME).filter(|&i| self.kind(i) == KIND_DIR)
    }
    fn ensure_recycle(&mut self) -> Result<usize, &'static str> {
        if let Some(i) = self.recycle_idx() {
            return Ok(i);
        }
        let idx = self.alloc_entry(0, RECYCLE_NAME, true)?;
        if !self.save_dir() {
            return Err("disk write failed");
        }
        serial_println!("FS recycle bin created /.recycle");
        Ok(idx)
    }
    /// First free name for `desired` in `parent`: the name itself, or
    /// with a " (copy)" / " (copy N)" suffix (base truncated to fit).
    fn unique_name(&self, parent: usize, desired: &str) -> String {
        if self.find_child(parent, desired).is_none() {
            return String::from(desired);
        }
        for n in 1..100u32 {
            let suffix = if n == 1 {
                String::from(" (copy)")
            } else {
                let mut s = String::from(" (copy ");
                s.push_str(&n.to_string());
                s.push(')');
                s
            };
            let keep = (NAME_LEN - 1).saturating_sub(suffix.len());
            let mut cand: String = desired.chars().take(keep).collect();
            cand.push_str(&suffix);
            if self.find_child(parent, &cand).is_none() {
                return cand;
            }
        }
        String::from(desired)
    }
    fn is_descendant_of(&self, mut idx: usize, ancestor: usize) -> bool {
        loop {
            if idx == ancestor {
                return true;
            }
            if idx == 0 {
                return false;
            }
            idx = self.parent(idx);
        }
    }
    fn copy_inner(&mut self, src: usize, dest_parent: usize, depth: usize) -> Result<usize, &'static str> {
        if depth > 8 {
            return Err("folders nested too deeply to copy");
        }
        if src == 0 || !self.in_use(src) {
            return Err("entry not found");
        }
        if self.kind(dest_parent) != KIND_DIR {
            return Err("destination is not a folder");
        }
        if self.is_descendant_of(dest_parent, src) {
            return Err("cannot copy a folder into itself");
        }
        let src_name = self.name(src);
        let new_name = self.unique_name(dest_parent, &src_name);
        let is_dir_entry = self.kind(src) == KIND_DIR;
        let new_idx = self.alloc_entry(dest_parent, &new_name, is_dir_entry)?;
        if is_dir_entry {
            let children: Vec<usize> = (1..ENTRY_COUNT)
                .filter(|&i| self.in_use(i) && self.parent(i) == src)
                .collect();
            for child in children {
                self.copy_inner(child, new_idx, depth + 1)?;
            }
            return Ok(new_idx);
        }
        let size = self.size(src);
        let needed = size.div_ceil(512);
        let Some(frags) = self.alloc_fragments(needed, None) else {
            return Err("disk full");
        };
        // Stream sector-by-sector from src extents to dst fragments.
        let src_exts = self.extents(src);
        let mut sector = [0u8; 512];
        let mut logical: u32 = 0;
        for &(ss, sl) in src_exts.iter() {
            for j in 0..sl {
                if !ata::read_sector(ss + j, &mut sector) {
                    return Err("disk read failed");
                }
                let rem = size - logical * 512;
                if rem < 512 {
                    for b in &mut sector[rem as usize..] {
                        *b = 0;
                    }
                }
                // Map destination logical sector through frags.
                let mut acc = 0u32;
                let mut dst = 0u32;
                for &(ds, dl) in frags.iter() {
                    if logical < acc + dl {
                        dst = ds + (logical - acc);
                        break;
                    }
                    acc += dl;
                }
                if !ata::write_sector(dst, &sector) {
                    return Err("disk write failed");
                }
                logical += 1;
            }
        }
        let first = frags.first().map(|f| f.0).unwrap_or(0);
        self.set_fields(new_idx, KIND_FILE, dest_parent, first, size);
        self.set_extents(new_idx, &frags);
        self.stamp(new_idx, true);
        Ok(new_idx)
    }
    fn delete_recursive(&mut self, idx: usize, count: &mut u32) {
        let children: Vec<usize> = (1..ENTRY_COUNT)
            .filter(|&i| self.in_use(i) && self.parent(i) == idx)
            .collect();
        for child in children {
            self.delete_recursive(child, count);
        }
        let o = Self::entry_off(idx);
        for b in &mut self.dir[o..o + ENTRY_SIZE] {
            *b = 0;
        }
        *count += 1;
    }

    fn save_dir(&mut self) -> bool {
        let mut ok = true;
        for i in 0..DIR_SECTORS {
            let mut sector = [0u8; 512];
            let src = (i as usize) * 512;
            sector.copy_from_slice(&self.dir[src..src + 512]);
            if !ata::write_sector(DIR_FIRST_SECTOR + i, &sector) {
                ok = false;
                break;
            }
        }
        ok
    }

    fn find_child(&self, parent: usize, name: &str) -> Option<usize> {
        (1..ENTRY_COUNT).find(|&i| {
            self.in_use(i) && self.parent(i) == parent && self.name(i) == name
        })
    }

    /// Allocate `needed` sectors as up to EXT_PER_FILE fragments from
    /// the free gaps (first-fit in address order, so an unfragmented
    /// disk allocates exactly like v1 did). None = full / too fragmented.
    fn alloc_fragments(&self, needed: u32, exclude: Option<usize>) -> Option<Vec<(u32, u32)>> {
        if needed == 0 {
            return Some(Vec::new());
        }
        // Occupied intervals from every file's extent list, sorted.
        let mut iv: [(u32, u32); ENTRY_COUNT * EXT_PER_FILE] = [(0, 0); ENTRY_COUNT * EXT_PER_FILE];
        let mut n = 0usize;
        for i in 1..ENTRY_COUNT {
            if !self.in_use(i) || self.kind(i) != KIND_FILE || Some(i) == exclude {
                continue;
            }
            for (s, l) in self.extents(i) {
                if l > 0 && n < iv.len() {
                    iv[n] = (s, s + l);
                    n += 1;
                }
            }
        }
        for a in 1..n {
            let mut b = a;
            while b > 0 && iv[b - 1].0 > iv[b].0 {
                iv.swap(b - 1, b);
                b -= 1;
            }
        }
        let total = if self.total_sectors > DATA_START { self.total_sectors } else { TOTAL_SECTORS };
        let mut frags: Vec<(u32, u32)> = Vec::new();
        let mut remaining = needed;
        let mut cursor = DATA_START;
        for &(s, e) in iv[..n].iter() {
            if s > cursor {
                let take = remaining.min(s - cursor);
                if take > 0 {
                    if frags.len() >= EXT_PER_FILE {
                        return None;
                    }
                    frags.push((cursor, take));
                    remaining -= take;
                    if remaining == 0 {
                        return Some(frags);
                    }
                }
            }
            if e > cursor {
                cursor = e;
            }
        }
        if remaining > 0 && cursor + remaining <= total {
            if frags.len() >= EXT_PER_FILE {
                return None;
            }
            frags.push((cursor, remaining));
            remaining = 0;
        }
        if remaining == 0 { Some(frags) } else { None }
    }

    fn path_of_inner(&self, mut idx: usize) -> String {
        if idx == 0 {
            return String::from("/");
        }
        let mut parts: Vec<String> = Vec::new();
        loop {
            if idx >= ENTRY_COUNT {
                break;
            }
            parts.push(self.name(idx));
            let p = self.parent(idx);
            if p == idx || p == 0 {
                break;
            }
            idx = p;
            if parts.len() > 32 {
                break;
            }
        }
        parts.reverse();
        let mut out = String::from("/");
        out.push_str(&parts.join("/"));
        out
    }

    fn resolve_inner(&self, path: &str, cwd: usize) -> Option<usize> {
        let mut cur = if path.starts_with('/') { 0 } else { cwd };
        for comp in path.split('/').filter(|c| !c.is_empty() && *c != ".") {
            if comp == ".." {
                if cur != 0 {
                    cur = self.parent(cur);
                }
                continue;
            }
            if self.kind(cur) != KIND_DIR {
                return None;
            }
            cur = self.find_child(cur, comp)?;
        }
        Some(cur)
    }
}

fn disk_total() -> u32 {
    let t = ata::total_sectors();
    if t > DATA_START { t } else { TOTAL_SECTORS }
}

fn used_data_sectors(fs: &Fs) -> u32 {
    (1..ENTRY_COUNT)
        .filter(|&i| fs.in_use(i) && fs.kind(i) == KIND_FILE)
        .flat_map(|i| fs.extents(i))
        .map(|(_, l)| l)
        .sum()
}

fn write_superblock(fs: &Fs) -> bool {
    let mut superblock = [0u8; 512];
    superblock[0..8].copy_from_slice(MAGIC);
    superblock[8..12].copy_from_slice(&VERSION.to_le_bytes());
    superblock[12..16].copy_from_slice(&fs.total_sectors.to_le_bytes());
    superblock[16..20].copy_from_slice(&(ENTRY_COUNT as u32).to_le_bytes());
    superblock[20..24].copy_from_slice(&DATA_START.to_le_bytes());
    superblock[24..28].copy_from_slice(&(FEAT_EXTENTS | FEAT_TIMESTAMPS).to_le_bytes());
    let free = fs.total_sectors.saturating_sub(DATA_START).saturating_sub(used_data_sectors(fs));
    superblock[28..32].copy_from_slice(&free.to_le_bytes());
    ata::write_sector(0, &superblock)
}

fn format_disk(fs: &mut Fs) -> bool {
    fs.total_sectors = disk_total();
    fs.version = VERSION;
    if !write_superblock(fs) {
        return false;
    }
    for b in fs.dir.iter_mut() {
        *b = 0;
    }
    for b in fs.ext.iter_mut() {
        *b = 0;
    }
    fs.set_name(0, "/");
    fs.set_fields(0, KIND_DIR, 0, 0, 0);
    fs.save_dir() && fs.save_ext_table()
}

/// Read-only consistency check. Returns (problems, files, extents).
/// Logs every problem found; never modifies the disk.
fn fsck_check(fs: &Fs) -> (u32, u32, u32) {
    let mut problems = 0u32;
    let mut files = 0u32;
    let mut ext_total = 0u32;
    let mut intervals: Vec<(u32, u32, usize)> = Vec::new();
    if !fs.in_use(0) || fs.kind(0) != KIND_DIR {
        serial_println!("FSCK problem: root entry missing or not a folder");
        problems += 1;
    }
    for i in 0..ENTRY_COUNT {
        if !fs.in_use(i) {
            continue;
        }
        let kind = fs.kind(i);
        if kind != KIND_FILE && kind != KIND_DIR {
            serial_println!("FSCK problem entry {i}: bad kind {kind}");
            problems += 1;
            continue;
        }
        if i > 0 {
            let p = fs.parent(i);
            if p >= ENTRY_COUNT || !fs.in_use(p) || fs.kind(p) != KIND_DIR {
                serial_println!("FSCK problem entry {i} '{}': bad parent {p}", fs.name(i));
                problems += 1;
            }
            if fs.name(i).is_empty() {
                serial_println!("FSCK problem entry {i}: empty name");
                problems += 1;
            }
        }
        if kind == KIND_FILE {
            files += 1;
            let exts = fs.extents(i);
            ext_total += exts.len() as u32;
            let want = fs.size(i).div_ceil(512);
            let have: u32 = exts.iter().map(|e| e.1).sum();
            if have != want {
                serial_println!("FSCK problem entry {i} '{}': extents cover {have} sectors, size needs {want}", fs.name(i));
                problems += 1;
            }
            for &(s, l) in exts.iter() {
                if s < DATA_START || s + l > fs.total_sectors {
                    serial_println!("FSCK problem entry {i} '{}': extent {s}+{l} outside disk", fs.name(i));
                    problems += 1;
                }
                intervals.push((s, s + l, i));
            }
        }
    }
    // Duplicate names within a folder.
    for i in 1..ENTRY_COUNT {
        if !fs.in_use(i) {
            continue;
        }
        for j in (i + 1)..ENTRY_COUNT {
            if fs.in_use(j) && fs.parent(j) == fs.parent(i) && fs.name(j) == fs.name(i) {
                serial_println!("FSCK problem: duplicate name '{}' in folder {}", fs.name(i), fs.parent(i));
                problems += 1;
            }
        }
    }
    intervals.sort_unstable();
    for w in intervals.windows(2) {
        if w[1].0 < w[0].1 {
            serial_println!("FSCK problem: entries {} and {} overlap at sector {}", w[0].2, w[1].2, w[1].0);
            problems += 1;
        }
    }
    (problems, files, ext_total)
}

pub fn init() {
    let mut fs = Fs {
        mounted: false,
        dir: [0; ENTRY_COUNT * ENTRY_SIZE],
        ext: [0; ENTRY_COUNT * EXT_SLOT_SIZE],
        total_sectors: TOTAL_SECTORS,
        version: 0,
        fsck_problems: 0,
    };
    if !ata::probe() {
        serial_println!("FS: no disk attached - files unavailable (attach winrus-disk.img)");
        unsafe {
            *addr_of_mut!(FS) = Some(fs);
        }
        return;
    }
    let mut sector0 = [0u8; 512];
    let has_magic = ata::read_sector(0, &mut sector0) && sector0[0..8] == *MAGIC;
    let mut sb_version = 0u32;
    let mut sb_total = 0u32;
    if has_magic {
        sb_version = u32::from_le_bytes([sector0[8], sector0[9], sector0[10], sector0[11]]);
        sb_total = u32::from_le_bytes([sector0[12], sector0[13], sector0[14], sector0[15]]);
    }
    if !has_magic {
        serial_println!("FS: no filesystem found - formatting new disk");
        if !format_disk(&mut fs) {
            serial_println!("FS: format FAILED (disk write error)");
            unsafe {
                *addr_of_mut!(FS) = Some(fs);
            }
            return;
        }
        serial_println!("FS: formatted ({} MiB, {} entries, FSv2)", (fs.total_sectors as u64 * 512) / 1024 / 1024, ENTRY_COUNT);
    }
    let mut ok = true;
    for i in 0..DIR_SECTORS {
        let mut sector = [0u8; 512];
        if !ata::read_sector(DIR_FIRST_SECTOR + i, &mut sector) {
            ok = false;
            break;
        }
        let dst = (i as usize) * 512;
        fs.dir[dst..dst + 512].copy_from_slice(&sector);
    }
    if ok {
        for i in 0..EXT_SECTORS {
            let mut sector = [0u8; 512];
            if !ata::read_sector(EXT_FIRST_SECTOR + i, &mut sector) {
                ok = false;
                break;
            }
            let dst = (i as usize) * 512;
            fs.ext[dst..dst + 512].copy_from_slice(&sector);
        }
    }
    if ok {
        // Trust IDENTIFY for the disk size (v1 superblocks recorded a
        // wrong 65536-sector total for the 16 MiB images).
        let actual = disk_total();
        fs.total_sectors = actual;
        if sb_version == 1 {
            // Migrate in place: single extent per file -> extent list.
            let mut migrated = 0u32;
            for i in 1..ENTRY_COUNT {
                if fs.in_use(i) && fs.kind(i) == KIND_FILE {
                    let sz = fs.size(i);
                    let frags: Vec<(u32, u32)> = if sz > 0 {
                        alloc::vec![(fs.start_sector(i), sz.div_ceil(512))]
                    } else {
                        Vec::new()
                    };
                    fs.set_extents(i, &frags);
                    migrated += 1;
                }
            }
            fs.version = VERSION;
            let saved = fs.save_ext_table() && fs.save_dir() && write_superblock(&fs);
            serial_println!("FS MIGRATED v1 -> v2 ({} file extents converted, saved={})", migrated, saved);
        } else {
            fs.version = if sb_version == 0 { VERSION } else { sb_version };
            if sb_total != actual && actual != TOTAL_SECTORS {
                serial_println!("FS: superblock total {} corrected to IDENTIFY {}", sb_total, actual);
                let _ = write_superblock(&fs);
            }
        }
        fs.mounted = true;
        let (problems, files, exts) = fsck_check(&fs);
        fs.fsck_problems = problems;
        serial_println!("FSCK: {} files, {} extents, {} problems (report only)", files, exts, problems);
        let used = (0..ENTRY_COUNT).filter(|&i| fs.in_use(i)).count();
        let free = fs.total_sectors.saturating_sub(DATA_START).saturating_sub(used_data_sectors(&fs));
        serial_println!("FS mounted: {} entries in use (root '/') (FSv{}, {} free sectors)", used, fs.version, free);
    } else {
        serial_println!("FS: failed to read directory table");
    }
    unsafe {
        *addr_of_mut!(FS) = Some(fs);
    }
}

pub fn is_mounted() -> bool {
    with_fs(|fs| fs.mounted).unwrap_or(false)
}

/// On-disk format version (2 after migration/format, 0 if unmounted).
pub fn version() -> u32 {
    with_fs(|fs| if fs.mounted { fs.version } else { 0 }).unwrap_or(0)
}

/// Run the read-only consistency check now (also logs to serial).
/// Returns (problems, files, extents).
pub fn run_fsck() -> (u32, u32, u32) {
    with_fs(|fs| {
        if !fs.mounted {
            return (u32::MAX, 0, 0);
        }
        let r = fsck_check(fs);
        serial_println!("FSCK: {} files, {} extents, {} problems (report only)", r.1, r.2, r.0);
        r
    })
    .unwrap_or((u32::MAX, 0, 0))
}

fn valid_idx(idx: usize) -> bool {
    idx < ENTRY_COUNT
}

/// (created, modified) Unix timestamps for an entry; 0 = unknown (v1 file).
pub fn entry_times(idx: usize) -> (u32, u32) {
    if !valid_idx(idx) {
        return (0, 0);
    }
    with_fs(|fs| (fs.ctime(idx), fs.mtime(idx))).unwrap_or((0, 0))
}

/// "SATA (AHCI)" or "IDE (PIO slave)" - the attached data disk kind.
pub fn disk_kind() -> &'static str {
    if ata::use_ahci() { "SATA (AHCI)" } else { "IDE (PIO slave)" }
}

/// List (entry index, name, is_dir, size) of a directory's children.
pub fn list(parent: usize) -> Vec<(usize, String, bool, u32)> {
    if !valid_idx(parent) {
        return Vec::new();
    }
    with_fs(|fs| {
        if !fs.mounted {
            return Vec::new();
        }
        (1..ENTRY_COUNT)
            .filter(|&i| fs.in_use(i) && fs.parent(i) == parent)
            .map(|i| (i, fs.name(i), fs.kind(i) == KIND_DIR, fs.size(i)))
            .collect()
    })
    .unwrap_or_default()
}

#[allow(dead_code)] // kept as a small public lookup helper for later milestones
pub fn find_child(parent: usize, name: &str) -> Option<usize> {
    if !valid_idx(parent) {
        return None;
    }
    with_fs(|fs| {
        if !fs.mounted {
            return None;
        }
        fs.find_child(parent, name)
    })
    .flatten()
}

pub fn resolve(path: &str, cwd: usize) -> Option<usize> {
    if !valid_idx(cwd) {
        return None;
    }
    with_fs(|fs| {
        if !fs.mounted {
            return None;
        }
        fs.resolve_inner(path, cwd)
    })
    .flatten()
}

pub fn path_of(idx: usize) -> String {
    if !valid_idx(idx) {
        return String::from("/");
    }
    with_fs(|fs| fs.path_of_inner(idx)).unwrap_or_else(|| String::from("/"))
}

pub fn is_dir(idx: usize) -> bool {
    if !valid_idx(idx) {
        return false;
    }
    with_fs(|fs| fs.kind(idx) == KIND_DIR).unwrap_or(false)
}

pub fn entry_name(idx: usize) -> String {
    if !valid_idx(idx) {
        return String::new();
    }
    with_fs(|fs| fs.name(idx)).unwrap_or_default()
}

pub fn entry_size(idx: usize) -> u32 {
    if !valid_idx(idx) {
        return 0;
    }
    with_fs(|fs| fs.size(idx)).unwrap_or(0)
}

fn valid_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("empty name");
    }
    if name.len() >= NAME_LEN {
        return Err("name too long (max 23 chars)");
    }
    if name.contains('/') {
        return Err("name must not contain '/'");
    }
    if name == "." || name == ".." {
        return Err("reserved name");
    }
    Ok(())
}

pub fn create(parent: usize, name: &str, is_dir_entry: bool) -> Result<usize, &'static str> {
    if !valid_idx(parent) {
        return Err("invalid parent entry");
    }
    valid_name(name)?;
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        if fs.kind(parent) != KIND_DIR {
            return Err("parent is not a folder");
        }
        if fs.find_child(parent, name).is_some() {
            return Err("name already exists");
        }
        let idx = fs.alloc_entry(parent, name, is_dir_entry)?;
        if !fs.save_dir() {
            return Err("disk write failed");
        }
        serial_println!("FS create {}", fs.path_of_inner(idx));
        Ok(idx)
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

pub fn delete(idx: usize) -> Result<(), &'static str> {
    if !valid_idx(idx) {
        return Err("invalid entry");
    }
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        if idx == 0 {
            return Err("cannot delete root");
        }
        if fs.kind(idx) == KIND_DIR
            && (1..ENTRY_COUNT).any(|i| fs.in_use(i) && fs.parent(i) == idx)
        {
            return Err("folder not empty");
        }
        let path = fs.path_of_inner(idx);
        let o = Fs::entry_off(idx);
        for b in &mut fs.dir[o..o + ENTRY_SIZE] {
            *b = 0;
        }
        if !fs.save_dir() {
            return Err("disk write failed");
        }
        serial_println!("FS delete {path}");
        Ok(())
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

pub fn rename(idx: usize, new_name: &str) -> Result<(), &'static str> {
    if !valid_idx(idx) {
        return Err("invalid entry");
    }
    valid_name(new_name)?;
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        if idx == 0 {
            return Err("cannot rename root");
        }
        let parent = fs.parent(idx);
        if let Some(other) = fs.find_child(parent, new_name) {
            if other != idx {
                return Err("name already exists");
            }
        }
        let old = fs.path_of_inner(idx);
        fs.set_name(idx, new_name);
        fs.stamp_change(idx);
        if !fs.save_dir() {
            return Err("disk write failed");
        }
        serial_println!("FS rename {old} -> {}", fs.path_of_inner(idx));
        Ok(())
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

pub fn parent_of(idx: usize) -> usize {
    if !valid_idx(idx) {
        return 0;
    }
    with_fs(|fs| fs.parent(idx)).unwrap_or(0)
}

/// Permanently delete an entry and its whole subtree (used by the
/// Recycle Bin view's Delete; normal Delete trashes instead).
pub fn delete_permanent(idx: usize) -> Result<(), &'static str> {
    if !valid_idx(idx) {
        return Err("invalid entry");
    }
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        if idx == 0 || !fs.in_use(idx) {
            return Err("entry not found");
        }
        let path = fs.path_of_inner(idx);
        let mut count = 0u32;
        fs.delete_recursive(idx, &mut count);
        if !fs.save_dir() {
            return Err("disk write failed");
        }
        serial_println!("FS delete-permanent {path} ({count} entries)");
        Ok(())
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

/// Entry index of the hidden `/.recycle` folder, if it exists yet.
pub fn recycle_dir() -> Option<usize> {
    with_fs(|fs| if fs.mounted { fs.recycle_idx() } else { None }).flatten()
}

/// Create `/.recycle` if needed and return its entry index.
pub fn ensure_recycle_dir() -> Result<usize, &'static str> {
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        fs.ensure_recycle()
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

/// Move an entry to the recycle bin (keeps data; records its original
/// parent and name so `restore` can put it back). Folders keep their
/// subtree. Name collisions in the bin get a `~N` suffix (recorded).
pub fn trash(idx: usize) -> Result<(), &'static str> {
    if !valid_idx(idx) {
        return Err("invalid entry");
    }
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        if idx == 0 || !fs.in_use(idx) {
            return Err("entry not found");
        }
        if idx == fs.recycle_idx().unwrap_or(usize::MAX) {
            return Err("cannot recycle the recycle bin");
        }
        let orig_parent = fs.parent(idx);
        if Some(orig_parent) == fs.recycle_idx() {
            return Err("already in recycle bin");
        }
        let bin = fs.ensure_recycle()?;
        let orig_name = fs.name(idx);
        let mut final_name = orig_name.clone();
        let mut suffixed = false;
        if fs.find_child(bin, &final_name).is_some() {
            suffixed = true;
            let mut placed = false;
            for n in 1..10u32 {
                let suffix = alloc::format!("~{n}");
                let keep = (NAME_LEN - 1).saturating_sub(suffix.len());
                let cand: String = orig_name.chars().take(keep).collect::<String>() + &suffix;
                if fs.find_child(bin, &cand).is_none() {
                    final_name = cand;
                    placed = true;
                    break;
                }
            }
            if !placed {
                return Err("recycle bin name collision");
            }
        }
        let old_path = fs.path_of_inner(idx);
        if suffixed {
            fs.set_name(idx, &final_name);
        }
        fs.set_orig_parent(idx, orig_parent);
        let o = Fs::entry_off(idx);
        fs.dir[o + TRASH_SUFFIX_FLAG_OFF] = if suffixed { 1 } else { 0 };
        fs.set_parent(idx, bin);
        fs.stamp_change(idx);
        if !fs.save_dir() {
            return Err("disk write failed");
        }
        serial_println!("FS trash {old_path} -> /.recycle/{final_name}");
        Ok(())
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

/// Restore a trashed entry to its original folder under its original
/// name. Fails if that folder is gone or the name is taken again.
pub fn restore(idx: usize) -> Result<(), &'static str> {
    if !valid_idx(idx) {
        return Err("invalid entry");
    }
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        let bin = fs.recycle_idx().ok_or("recycle bin is empty or missing")?;
        if !fs.in_use(idx) || fs.parent(idx) != bin {
            return Err("entry is not in the recycle bin");
        }
        let orig_parent = fs.orig_parent(idx);
        if !fs.in_use(orig_parent) || fs.kind(orig_parent) != KIND_DIR {
            return Err("original folder no longer exists");
        }
        let mut name = fs.name(idx);
        let o = Fs::entry_off(idx);
        if fs.dir[o + TRASH_SUFFIX_FLAG_OFF] != 0 {
            if let Some(pos) = name.rfind('~') {
                if name[pos + 1..].chars().all(|c| c.is_ascii_digit()) && pos > 0 {
                    name.truncate(pos);
                }
            }
        }
        if fs.find_child(orig_parent, &name).is_some() {
            return Err("name already exists at original location");
        }
        fs.set_name(idx, &name);
        fs.set_parent(idx, orig_parent);
        fs.clear_trash_meta(idx);
        fs.stamp_change(idx);
        if !fs.save_dir() {
            return Err("disk write failed");
        }
        serial_println!("FS restore -> {}", fs.path_of_inner(idx));
        Ok(())
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

/// Permanently delete everything in the recycle bin (recursive).
/// Returns the number of entries removed.
pub fn empty_trash() -> Result<u32, &'static str> {
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        let Some(bin) = fs.recycle_idx() else {
            return Ok(0);
        };
        let children: Vec<usize> = (1..ENTRY_COUNT)
            .filter(|&i| fs.in_use(i) && fs.parent(i) == bin)
            .collect();
        let mut count = 0u32;
        for child in children {
            fs.delete_recursive(child, &mut count);
        }
        if !fs.save_dir() {
            return Err("disk write failed");
        }
        serial_println!("FS empty-trash {count} entries");
        Ok(count)
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

/// Deep-copy an entry (file contents or folder subtree) into another
/// folder. Name collisions get " (copy)" suffixes. Returns new index.
pub fn copy_entry(src: usize, dest_parent: usize) -> Result<usize, &'static str> {
    if !valid_idx(src) || !valid_idx(dest_parent) {
        return Err("invalid entry");
    }
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        let from = fs.path_of_inner(src);
        let new_idx = fs.copy_inner(src, dest_parent, 0)?;
        if !fs.save_dir() || !fs.save_ext_table() {
            return Err("disk write failed");
        }
        serial_println!("FS copy {from} -> {}", fs.path_of_inner(new_idx));
        Ok(new_idx)
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

/// Move an entry to another folder (cut/paste). Name collisions in
/// the destination get " (copy)" suffixes. Clears recycle metadata.
pub fn move_entry(idx: usize, dest_parent: usize) -> Result<usize, &'static str> {
    if !valid_idx(idx) || !valid_idx(dest_parent) {
        return Err("invalid entry");
    }
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        if idx == 0 || !fs.in_use(idx) {
            return Err("entry not found");
        }
        if fs.kind(dest_parent) != KIND_DIR {
            return Err("destination is not a folder");
        }
        if idx == fs.recycle_idx().unwrap_or(usize::MAX) {
            return Err("cannot move the recycle bin");
        }
        if fs.is_descendant_of(dest_parent, idx) {
            return Err("cannot move a folder into itself");
        }
        let old_path = fs.path_of_inner(idx);
        let cur_name = fs.name(idx);
        let new_name = fs.unique_name(dest_parent, &cur_name);
        fs.set_name(idx, &new_name);
        fs.set_parent(idx, dest_parent);
        fs.clear_trash_meta(idx);
        fs.stamp_change(idx);
        if !fs.save_dir() {
            return Err("disk write failed");
        }
        serial_println!("FS move {old_path} -> {}", fs.path_of_inner(idx));
        Ok(idx)
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

/// (used entries, total entries, used data sectors, total data sectors)
pub fn stats() -> (u32, u32, u32, u32) {
    with_fs(|fs| {
        if !fs.mounted {
            return (0, ENTRY_COUNT as u32, 0, TOTAL_SECTORS - DATA_START);
        }
        let mut used_entries = 0u32;
        let mut used_sectors = 0u32;
        for i in 0..ENTRY_COUNT {
            if fs.in_use(i) {
                used_entries += 1;
                if fs.kind(i) == KIND_FILE {
                    used_sectors += fs.extents(i).iter().map(|e| e.1).sum::<u32>();
                }
            }
        }
        let total = fs.total_sectors.saturating_sub(DATA_START);
        (used_entries, ENTRY_COUNT as u32, used_sectors, total)
    })
    .unwrap_or((0, ENTRY_COUNT as u32, 0, TOTAL_SECTORS - DATA_START))
}

pub fn read_file(idx: usize, out: &mut Vec<u8>) -> Result<(), &'static str> {
    if !valid_idx(idx) {
        return Err("invalid entry");
    }
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        if fs.kind(idx) != KIND_FILE {
            return Err("not a file");
        }
        if fs.size(idx) as usize > MAX_FILE_SIZE {
            return Err("file too large");
        }
        out.clear();
        let mut remaining = fs.size(idx) as usize;
        let mut sector = [0u8; 512];
        for (start, len) in fs.extents(idx) {
            for j in 0..len {
                if remaining == 0 {
                    break;
                }
                if !ata::read_sector(start + j, &mut sector) {
                    return Err("disk read failed");
                }
                let take = remaining.min(512);
                out.extend_from_slice(&sector[..take]);
                remaining -= take;
            }
        }
        if remaining > 0 {
            return Err("disk read failed (short file)");
        }
        Ok(())
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

pub fn write_file(idx: usize, data: &[u8]) -> Result<(), &'static str> {
    if !valid_idx(idx) {
        return Err("invalid entry");
    }
    if data.len() > MAX_FILE_SIZE {
        return Err("file too large");
    }
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        if fs.kind(idx) != KIND_FILE {
            return Err("not a file");
        }
        let needed = data.len().div_ceil(512) as u32;
        // Crash-safe allocation: reserve space OUTSIDE the file's
        // current extents (exclude=None), so the old contents stay
        // intact until the new ones are fully written.
        let frags = fs.alloc_fragments(needed, None).ok_or("disk full")?;
        let mut sector = [0u8; 512];
        let mut logical: u32 = 0;
        for &(ds, dl) in frags.iter() {
            for j in 0..dl {
                for b in sector.iter_mut() {
                    *b = 0;
                }
                let src = (logical as usize) * 512;
                let take = (data.len() - src).min(512);
                sector[..take].copy_from_slice(&data[src..src + take]);
                if !ata::write_sector(ds + j, &sector) {
                    return Err("disk write failed");
                }
                logical += 1;
            }
        }
        // Crash-safe commit order: (1) new extents already written
        // above, (2) save the extent table, (3) save the directory
        // (size/start/count), (4) old extents are freed only now by
        // dropping the old extent list (set_extents overwrites it;
        // the sectors become allocatable free space from here on).
        let first = frags.first().map(|f| f.0).unwrap_or(0);
        let parent = fs.parent(idx);
        let old_extents = fs.extents(idx);
        fs.set_fields(idx, KIND_FILE, parent, first, data.len() as u32);
        fs.set_extents(idx, &frags);
        fs.stamp(idx, false);
        if !fs.save_ext_table() || !fs.save_dir() {
            return Err("disk write failed");
        }
        drop(old_extents);
        serial_println!("FS write {} {} bytes", fs.path_of_inner(idx), data.len());
        Ok(())
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}
