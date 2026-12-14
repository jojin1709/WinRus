//! Pure ELF64 validation/parsing for the user-program loader.
//! No hardware access; every offset/length computation is checked
//! (checked_add) and malformed files are rejected with `Err` -
//! never a panic. Shared between the kernel loader
//! (`process::spawn_elf`) and the host unit tests
//! (`src/netproto_tests.rs`, included there by path).

use alloc::vec::Vec;

pub const USER_BASE: u64 = 0x4000_0000;
pub const USER_END: u64 = 0x6000_0000;
pub const MAX_ELF_SIZE: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct Segment {
    pub offset: u64,
    pub vaddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    /// ELF p_flags (PF_X=1, PF_W=2, PF_R=4) - drives per-page
    /// permissions (Stage 16.5 item 7).
    pub flags: u32,
}

#[derive(Clone, Debug)]
pub struct ElfInfo {
    pub entry: u64,
    pub segments: Vec<Segment>,
}

fn rd_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
fn rd_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off], b[off + 1], b[off + 2], b[off + 3],
        b[off + 4], b[off + 5], b[off + 6], b[off + 7],
    ])
}

/// Validate an ELF64 x86_64 little-endian image and extract its
/// PT_LOAD segments. Rejects (never panics on): oversized files,
/// bad headers, entry outside the user range, phentsize < 56,
/// truncated/overflowing program headers, filesz > memsz, and
/// segments outside [USER_BASE, USER_END).
pub fn parse_elf(bytes: &[u8]) -> Result<ElfInfo, &'static str> {
    if bytes.len() > MAX_ELF_SIZE {
        return Err("ELF too large (max 4 MiB)");
    }
    if bytes.len() < 64 || &bytes[0..4] != b"\x7fELF" {
        return Err("not an ELF file");
    }
    if bytes[4] != 2 || bytes[5] != 1 {
        return Err("only 64-bit little-endian ELF supported");
    }
    if rd_u16(bytes, 18) != 62 {
        return Err("not an x86_64 ELF");
    }
    let entry = rd_u64(bytes, 24);
    if entry < USER_BASE || entry >= USER_END {
        return Err("entry point outside user range");
    }
    let phoff = rd_u64(bytes, 32);
    let phentsize = rd_u16(bytes, 54) as u64;
    let phnum = rd_u16(bytes, 56) as u64;
    if phentsize < 56 {
        return Err("program header entry size too small");
    }
    let mut segments: Vec<Segment> = Vec::new();
    for i in 0..phnum {
        let ph = phoff
            .checked_add(i.checked_mul(phentsize).ok_or("program header overflow")?)
            .ok_or("program header overflow")?;
        let ph_end = ph.checked_add(56).ok_or("program header overflow")?;
        if ph_end > bytes.len() as u64 {
            return Err("truncated program headers");
        }
        let ph = ph as usize;
        if rd_u32(bytes, ph) != 1 {
            continue; // PT_LOAD only
        }
        let p_flags = rd_u32(bytes, ph + 4);
        let p_offset = rd_u64(bytes, ph + 8);
        let p_vaddr = rd_u64(bytes, ph + 16);
        let p_filesz = rd_u64(bytes, ph + 32);
        let p_memsz = rd_u64(bytes, ph + 40);
        if p_filesz > p_memsz {
            return Err("segment filesz exceeds memsz");
        }
        if p_memsz == 0 || p_vaddr < USER_BASE {
            return Err("segment outside user range");
        }
        let seg_end = p_vaddr
            .checked_add(p_memsz)
            .ok_or("segment address overflow")?;
        if seg_end > USER_END {
            return Err("segment outside user range");
        }
        let file_end = p_offset
            .checked_add(p_filesz)
            .ok_or("segment offset overflow")?;
        if file_end > bytes.len() as u64 {
            return Err("truncated segment");
        }
        segments.push(Segment {
            offset: p_offset,
            vaddr: p_vaddr,
            filesz: p_filesz,
            memsz: p_memsz,
            flags: p_flags,
        });
    }
    if segments.is_empty() {
        return Err("ELF has no loadable segments");
    }
    Ok(ElfInfo { entry, segments })
}
