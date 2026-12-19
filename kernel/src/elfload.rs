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
/// Maximum dynamic relocations applied to one program.
pub const MAX_RELOCS: usize = 4096;

/// Why a program's dynamic relocations were rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelocError {
    /// DT_RELA table outside the image, misaligned size/entry, or
    /// truncated entries.
    BadTable,
    /// A relocation type other than R_X86_64_RELATIVE (8), or a
    /// DT_REL table (unsupported).
    UnsupportedType(u32),
    /// The relocation target is not inside this process's own
    /// writable PT_LOAD segment.
    TargetOutside,
    /// The addend is not a plausible in-image address (overflow/garbage).
    AddendOverflow,
    /// More than MAX_RELOCS entries.
    TooMany,
}

fn va_in_segments(info: &ElfInfo, va: u64, len: u64) -> bool {
    let Some(end) = va.checked_add(len) else {
        return false;
    };
    info.segments.iter().any(|s| {
        s.vaddr
            .checked_add(s.memsz)
            .map_or(false, |seg_end| va >= s.vaddr && end <= seg_end)
    })
}

fn va_to_file_offset(info: &ElfInfo, va: u64) -> Option<u64> {
    for s in &info.segments {
        let end = s.vaddr.checked_add(s.memsz)?;
        if va >= s.vaddr && va < end {
            let delta = va - s.vaddr;
            if delta < s.filesz {
                return s.offset.checked_add(delta);
            }
        }
    }
    None
}

/// Validate the PIE dynamic relocations of a user program and return
/// the (target VA, value) writes to apply. Every target must lie in a
/// writable PT_LOAD segment of this same image; offsets/addends use
/// checked arithmetic; the count is capped; only R_X86_64_RELATIVE is
/// accepted. The program is linked at USER_BASE and loaded there, so
/// the load bias is 0 and the written value is the addend.
pub fn plan_relocations(bytes: &[u8], info: &ElfInfo) -> Result<Vec<(u64, u64)>, RelocError> {
    let (mut rela, mut relasz, mut relaent) = (0u64, 0u64, 24u64);
    let mut has_rel = false;
    for (tag, val) in &info.dynamic {
        match *tag {
            7 => rela = *val,   // DT_RELA
            8 => relasz = *val, // DT_RELASZ
            9 => relaent = *val, // DT_RELAENT
            17 | 18 | 19 => has_rel = true, // DT_REL / DT_RELSZ / DT_RELENT
            _ => {}
        }
    }
    let mut out: Vec<(u64, u64)> = Vec::new();
    if has_rel {
        return Err(RelocError::UnsupportedType(17)); // DT_REL tables
    }
    if rela == 0 || relasz == 0 {
        return Ok(out);
    }
    if relaent == 0 {
        relaent = 24;
    }
    if relaent != 24 || relasz % 24 != 0 {
        return Err(RelocError::BadTable);
    }
    let count = (relasz / 24) as usize;
    if count > MAX_RELOCS {
        return Err(RelocError::TooMany);
    }
    if !va_in_segments(info, rela, relasz) {
        return Err(RelocError::BadTable);
    }
    let table_off = va_to_file_offset(info, rela).ok_or(RelocError::BadTable)?;
    for i in 0..count {
        let off = table_off
            .checked_add((i * 24) as u64)
            .ok_or(RelocError::BadTable)? as usize;
        if off.checked_add(24).map_or(true, |e| e > bytes.len()) {
            return Err(RelocError::BadTable);
        }
        let r_offset = rd_u64(bytes, off);
        let r_info = rd_u64(bytes, off + 8);
        let r_addend = rd_u64(bytes, off + 16);
        let r_type = (r_info & 0xFFFF_FFFF) as u32;
        if r_type != 8 {
            // R_X86_64_RELATIVE only.
            return Err(RelocError::UnsupportedType(r_type));
        }
        let target_end = r_offset.checked_add(8).ok_or(RelocError::TargetOutside)?;
        let writable = info.segments.iter().any(|s| {
            s.flags & 2 != 0
                && s.vaddr
                    .checked_add(s.memsz)
                    .map_or(false, |e| r_offset >= s.vaddr && target_end <= e)
        });
        if !writable || r_offset < USER_BASE || target_end > USER_END {
            return Err(RelocError::TargetOutside);
        }
        // The value is an address in this program (or null); anything
        // else means the addend overflowed or is garbage.
        if r_addend != 0 && (r_addend < USER_BASE || r_addend >= USER_END) {
            return Err(RelocError::AddendOverflow);
        }
        out.push((r_offset, r_addend));
    }
    Ok(out)
}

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
    /// (tag, value) pairs from PT_DYNAMIC, for applying RELATIVE
    /// relocations of PIE-linked user programs (Stage 17).
    pub dynamic: Vec<(u64, u64)>,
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
    let mut dynamic: Vec<(u64, u64)> = Vec::new();
    for i in 0..phnum {
        let ph = phoff
            .checked_add(i.checked_mul(phentsize).ok_or("program header overflow")?)
            .ok_or("program header overflow")?;
        let ph_end = ph.checked_add(56).ok_or("program header overflow")?;
        if ph_end > bytes.len() as u64 {
            return Err("truncated program headers");
        }
        let ph = ph as usize;
        let p_type = rd_u32(bytes, ph);
        if p_type == 2 {
            // PT_DYNAMIC: (tag, value) entries until DT_NULL.
            let d_off = rd_u64(bytes, ph + 8);
            let d_size = rd_u64(bytes, ph + 32);
            let d_end = d_off
                .checked_add(d_size)
                .ok_or("dynamic segment overflow")?;
            if d_end > bytes.len() as u64 {
                return Err("truncated dynamic segment");
            }
            let mut o = d_off as usize;
            while o + 16 <= d_end as usize && dynamic.len() < 32 {
                let tag = rd_u64(bytes, o);
                let val = rd_u64(bytes, o + 8);
                if tag == 0 {
                    break; // DT_NULL
                }
                dynamic.push((tag, val));
                o += 16;
            }
            continue;
        }
        if p_type != 1 {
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
    Ok(ElfInfo { entry, segments, dynamic })
}
