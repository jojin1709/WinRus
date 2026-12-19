//! Pure validation of syscall arguments (Stage 17).
//! No hardware access: the kernel and the host unit tests
//! (`src/netproto_tests.rs`, included by path) share this exact code.
//!
//! Rules for every pointer argument:
//!   - the length is capped per call type (never trust the app),
//!   - ptr+len is computed with checked arithmetic (no wrap),
//!   - the WHOLE [ptr, ptr+len) range must sit inside ONE of the
//!     process's mapped ranges (its ELF segments, stack or heap).

pub const MAX_STR: u64 = 4096; // path/name strings
pub const MAX_IO: u64 = 1 << 20; // read/write buffers (1 MiB)
pub const MAX_MMAP: u64 = 4 << 20; // one mmap call (4 MiB)
pub const MAX_HEAP: u64 = 16 << 20; // mmap total per process
pub const MAX_SURFACE_DIM: u32 = 512; // fb_create width/height cap
pub const MAX_SURFACE_BYTES: u64 = 1 << 20; // fb_create/blit byte cap

/// Range check: `len` within `cap`, no overflow, and [ptr, ptr+len)
/// fully inside one mapped range.
pub fn range_ok(ranges: &[(u64, u64)], ptr: u64, len: u64, cap: u64) -> bool {
    if len > cap {
        return false;
    }
    let end = match ptr.checked_add(len) {
        Some(e) => e,
        None => return false,
    };
    ranges.iter().any(|&(lo, hi)| ptr >= lo && end <= hi)
}

/// WinRusFS path rules for user-supplied strings: absolute, no
/// traversal, bounded length, printable ASCII (NUL ends it earlier
/// in the kernel read; embedded NULs are rejected here).
pub fn path_ok(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > MAX_STR as usize {
        return false;
    }
    if bytes[0] != b'/' {
        return false;
    }
    if bytes.contains(&0) {
        return false;
    }
    let s = match core::str::from_utf8(bytes) {
        Ok(s) => s,
        Err(_) => return false,
    };
    for comp in s.split('/') {
        if comp == ".." {
            return false;
        }
    }
    true
}

/// Surface dimensions: non-zero, per-axis cap, byte cap.
pub fn surface_dims_ok(w: u32, h: u32) -> bool {
    if w == 0 || h == 0 || w > MAX_SURFACE_DIM || h > MAX_SURFACE_DIM {
        return false;
    }
    (w as u64) * (h as u64) * 4 <= MAX_SURFACE_BYTES
}

/// Blit source size in bytes for a w x h u32 region, or None when
/// the region is invalid (overflow / caps).
pub fn blit_len(w: u32, h: u32) -> Option<u64> {
    if !surface_dims_ok(w.max(1), h.max(1)) {
        return None;
    }
    (w as u64).checked_mul(h as u64)?.checked_mul(4)
}

/// mmap size: page-aligned result, non-zero, per-call and total caps.
pub fn mmap_len_ok(size: u64, already: u64) -> Option<u64> {
    if size == 0 || size > MAX_MMAP {
        return None;
    }
    let pages = (size + 0xFFF) / 0x1000;
    let rounded = pages * 0x1000;
    if already.saturating_add(rounded) > MAX_HEAP {
        return None;
    }
    Some(rounded)
}
