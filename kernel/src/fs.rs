//! WinRusFS: a small persistent filesystem on the IDE disk.
//!
//! Layout (16 MiB disk, 65536 sectors):
//! - sector 0: superblock ("WINRUSFS", version, totals)
//! - sectors 1..17: directory table, 128 entries x 64 bytes (entry 0 = root)
//! - sectors 32..end: file data, each file one contiguous extent (first-fit)
//!
//! Directory entries: name[24] (NUL-terminated), kind (0 free / 1 file /
//! 2 dir) at 24, parent entry index (u16 LE) at 28, start sector (u32 LE)
//! at 32, size bytes (u32 LE) at 36, in-use flag at 40.
//! The directory table is cached in RAM and written back on every change.

use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::addr_of_mut;

use crate::{ata, serial_println};

pub const TOTAL_SECTORS: u32 = 65536; // 16 MiB
const ENTRY_COUNT: usize = 128;
const ENTRY_SIZE: usize = 64;
const DIR_FIRST_SECTOR: u32 = 1;
const DIR_SECTORS: u32 = 16;
const DATA_START: u32 = 32;
const MAGIC: &[u8; 8] = b"WINRUSFS";
const VERSION: u32 = 1;

const NAME_OFF: usize = 0;
const NAME_LEN: usize = 24;
const KIND_OFF: usize = 24;
const PARENT_OFF: usize = 28;
const START_OFF: usize = 32;
const SIZE_OFF: usize = 36;
const USED_OFF: usize = 40;

const KIND_FILE: u8 = 1;
const KIND_DIR: u8 = 2;

pub struct Fs {
    mounted: bool,
    dir: [u8; ENTRY_COUNT * ENTRY_SIZE],
}

static mut FS: Option<Fs> = None;

fn with_fs<R>(f: impl FnOnce(&mut Fs) -> R) -> Option<R> {
    crate::serial::with_disabled(|| unsafe { (*addr_of_mut!(FS)).as_mut().map(f) })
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

    fn find_extent(&self, needed: u32, exclude: Option<usize>) -> Option<u32> {
        if needed == 0 {
            return Some(0);
        }
        // Collect occupied intervals, sort by start (insertion sort, <=128).
        let mut iv: [(u32, u32); ENTRY_COUNT] = [(0, 0); ENTRY_COUNT];
        let mut n = 0;
        for i in 1..ENTRY_COUNT {
            if !self.in_use(i) || self.kind(i) != KIND_FILE || Some(i) == exclude {
                continue;
            }
            let sz = self.size(i);
            if sz == 0 {
                continue;
            }
            let start = self.start_sector(i);
            let end = start + sz.div_ceil(512);
            iv[n] = (start, end);
            n += 1;
        }
        for a in 1..n {
            let mut b = a;
            while b > 0 && iv[b - 1].0 > iv[b].0 {
                iv.swap(b - 1, b);
                b -= 1;
            }
        }
        let mut cursor = DATA_START;
        for &(s, e) in iv[..n].iter() {
            if cursor + needed <= s {
                return Some(cursor);
            }
            if e > cursor {
                cursor = e;
            }
        }
        if cursor + needed <= TOTAL_SECTORS {
            Some(cursor)
        } else {
            None
        }
    }

    fn path_of_inner(&self, mut idx: usize) -> String {
        if idx == 0 {
            return String::from("/");
        }
        let mut parts: Vec<String> = Vec::new();
        loop {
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

fn format_disk(fs: &mut Fs) -> bool {
    let mut superblock = [0u8; 512];
    superblock[0..8].copy_from_slice(MAGIC);
    superblock[8..12].copy_from_slice(&VERSION.to_le_bytes());
    superblock[12..16].copy_from_slice(&TOTAL_SECTORS.to_le_bytes());
    superblock[16..20].copy_from_slice(&(ENTRY_COUNT as u32).to_le_bytes());
    superblock[20..24].copy_from_slice(&DATA_START.to_le_bytes());
    if !ata::write_sector(0, &superblock) {
        return false;
    }
    for b in fs.dir.iter_mut() {
        *b = 0;
    }
    fs.set_name(0, "/");
    fs.set_fields(0, KIND_DIR, 0, 0, 0);
    fs.save_dir()
}

pub fn init() {
    let mut fs = Fs {
        mounted: false,
        dir: [0; ENTRY_COUNT * ENTRY_SIZE],
    };
    if !ata::probe() {
        serial_println!("FS: no IDE disk attached - files unavailable (attach winrus-disk.img)");
        unsafe {
            *addr_of_mut!(FS) = Some(fs);
        }
        return;
    }
    let mut sector0 = [0u8; 512];
    let has_magic = ata::read_sector(0, &mut sector0) && sector0[0..8] == *MAGIC;
    if !has_magic {
        serial_println!("FS: no filesystem found - formatting new disk");
        if !format_disk(&mut fs) {
            serial_println!("FS: format FAILED (disk write error)");
            unsafe {
                *addr_of_mut!(FS) = Some(fs);
            }
            return;
        }
        serial_println!("FS: formatted (16 MiB, {} entries)", ENTRY_COUNT);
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
        fs.mounted = true;
        let used = (0..ENTRY_COUNT).filter(|&i| fs.in_use(i)).count();
        serial_println!("FS mounted: {} entries in use (root '/')", used);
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

/// List (entry index, name, is_dir, size) of a directory's children.
pub fn list(parent: usize) -> Vec<(usize, String, bool, u32)> {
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
    with_fs(|fs| {
        if !fs.mounted {
            return None;
        }
        fs.find_child(parent, name)
    })
    .flatten()
}

pub fn resolve(path: &str, cwd: usize) -> Option<usize> {
    with_fs(|fs| {
        if !fs.mounted {
            return None;
        }
        fs.resolve_inner(path, cwd)
    })
    .flatten()
}

pub fn path_of(idx: usize) -> String {
    with_fs(|fs| fs.path_of_inner(idx)).unwrap_or_else(|| String::from("/"))
}

pub fn is_dir(idx: usize) -> bool {
    with_fs(|fs| fs.kind(idx) == KIND_DIR).unwrap_or(false)
}

pub fn entry_name(idx: usize) -> String {
    with_fs(|fs| fs.name(idx)).unwrap_or_default()
}

pub fn entry_size(idx: usize) -> u32 {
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
        let Some(idx) = (1..ENTRY_COUNT).find(|&i| !fs.in_use(i)) else {
            return Err("directory table full");
        };
        fs.set_name(idx, name);
        fs.set_fields(idx, if is_dir_entry { KIND_DIR } else { KIND_FILE }, parent, 0, 0);
        if !fs.save_dir() {
            return Err("disk write failed");
        }
        serial_println!("FS create {}", fs.path_of_inner(idx));
        Ok(idx)
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

pub fn delete(idx: usize) -> Result<(), &'static str> {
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
        if !fs.save_dir() {
            return Err("disk write failed");
        }
        serial_println!("FS rename {old} -> {}", fs.path_of_inner(idx));
        Ok(())
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

pub fn read_file(idx: usize, out: &mut Vec<u8>) -> Result<(), &'static str> {
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        if fs.kind(idx) != KIND_FILE {
            return Err("not a file");
        }
        out.clear();
        let mut remaining = fs.size(idx) as usize;
        let mut sector_addr = fs.start_sector(idx);
        let mut sector = [0u8; 512];
        while remaining > 0 {
            if !ata::read_sector(sector_addr, &mut sector) {
                return Err("disk read failed");
            }
            let take = remaining.min(512);
            out.extend_from_slice(&sector[..take]);
            remaining -= take;
            sector_addr += 1;
        }
        Ok(())
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

pub fn write_file(idx: usize, data: &[u8]) -> Result<(), &'static str> {
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        if fs.kind(idx) != KIND_FILE {
            return Err("not a file");
        }
        let needed = data.len().div_ceil(512) as u32;
        let start = fs.find_extent(needed, Some(idx)).ok_or("disk full")?;
        let mut sector = [0u8; 512];
        for i in 0..needed {
            for b in sector.iter_mut() {
                *b = 0;
            }
            let src = (i as usize) * 512;
            let take = (data.len() - src).min(512);
            sector[..take].copy_from_slice(&data[src..src + take]);
            if !ata::write_sector(start + i, &sector) {
                return Err("disk write failed");
            }
        }
        fs.set_fields(idx, KIND_FILE, fs.parent(idx), start, data.len() as u32);
        if !fs.save_dir() {
            return Err("disk write failed");
        }
        serial_println!("FS write {} {} bytes", fs.path_of_inner(idx), data.len());
        Ok(())
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}
