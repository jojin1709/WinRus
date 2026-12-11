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

use alloc::string::{String, ToString};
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
// Stage 10 recycle-bin metadata, stored in spare entry bytes:
// original parent entry index (u16) and "name had a ~N suffix" flag.
const ORIG_PARENT_OFF: usize = 42;
const TRASH_SUFFIX_FLAG_OFF: usize = 44;
pub const RECYCLE_NAME: &str = ".recycle";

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
        let Some(start) = self.find_extent(needed, None) else {
            return Err("disk full");
        };
        let src_start = self.start_sector(src);
        let mut sector = [0u8; 512];
        for i in 0..needed {
            if !ata::read_sector(src_start + i, &mut sector) {
                return Err("disk read failed");
            }
            let rem = size - i * 512;
            if rem < 512 {
                for b in &mut sector[rem as usize..] {
                    *b = 0;
                }
            }
            if !ata::write_sector(start + i, &sector) {
                return Err("disk write failed");
            }
        }
        self.set_fields(new_idx, KIND_FILE, dest_parent, start, size);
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

pub fn parent_of(idx: usize) -> usize {
    with_fs(|fs| fs.parent(idx)).unwrap_or(0)
}

/// Permanently delete an entry and its whole subtree (used by the
/// Recycle Bin view's Delete; normal Delete trashes instead).
pub fn delete_permanent(idx: usize) -> Result<(), &'static str> {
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
    with_fs(|fs| {
        if !fs.mounted {
            return Err("no disk mounted");
        }
        let from = fs.path_of_inner(src);
        let new_idx = fs.copy_inner(src, dest_parent, 0)?;
        serial_println!("FS copy {from} -> {}", fs.path_of_inner(new_idx));
        Ok(new_idx)
    })
    .unwrap_or_else(|| Err("filesystem unavailable"))
}

/// Move an entry to another folder (cut/paste). Name collisions in
/// the destination get " (copy)" suffixes. Clears recycle metadata.
pub fn move_entry(idx: usize, dest_parent: usize) -> Result<usize, &'static str> {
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
                    used_sectors += fs.size(i).div_ceil(512);
                }
            }
        }
        (used_entries, ENTRY_COUNT as u32, used_sectors, TOTAL_SECTORS - DATA_START)
    })
    .unwrap_or((0, ENTRY_COUNT as u32, 0, TOTAL_SECTORS - DATA_START))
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
