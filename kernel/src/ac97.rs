//! Stage 18: Intel 82801AA AC'97 audio driver for QEMU `-device AC97`.
//!
//! Two I/O BARs: NAM (mixer registers) and NABM (bus-master DMA).
//! Output is the fixed AC'97 format: 48 kHz, 16-bit signed
//! little-endian stereo. Audio data lives in a DMA buffer made of
//! physical frames (we know their physical addresses) described by a
//! bus-master descriptor list; playback is chunked through the
//! descriptor ring and polled (no audio interrupts).
//!
//! Verified without listening: the test harness runs QEMU with
//! `-audiodev wav` and analyzes the recorded WAV (frequency via zero
//! crossings).

use crate::{serial_println, PHYS_MEMORY_OFFSET};
use x86_64::instructions::port::Port;

const RATE: u32 = 48000;
/// Descriptors in the ring (each one 4 KiB frame = 1024 stereo samples).
const DESC_COUNT: usize = 32;
const FRAME_BYTES: usize = 4096;
const BYTES_PER_SAMPLE: usize = 4; // stereo i16

// NAM mixer registers
const NAM_RESET: u8 = 0x00;
const NAM_MASTER_VOL: u8 = 0x02;
const NAM_PCM_OUT_VOL: u8 = 0x18;
const NAM_POWERDOWN: u8 = 0x26;
const NAM_EXT_AUDIO_ID: u8 = 0x28;
const NAM_PCM_DAC_RATE: u8 = 0x2A;

// NABM bus-master registers (PCM Out box at 0x10)
const PO_BDBAR: u8 = 0x10;
const PO_CIV: u8 = 0x14;
const PO_LVI: u8 = 0x15;
const PO_SR: u8 = 0x16;
const PO_PICB: u8 = 0x18;
const PO_CR: u8 = 0x1B;

struct Ac97 {
    nam: u16,
    nabm: u16,
    desc_phys: u64,
    desc_virt: u64,
    frames_phys: [u64; DESC_COUNT],
    frames_virt: [u64; DESC_COUNT],
    volume: u32, // 0..100
}

static mut AC97: Option<Ac97> = None;

// The mixer registers are accessed DIRECTLY at their offset (QEMU's
// AC'97 maps the NAM BAR flat: offset = register). Do NOT write an
// index to offset 0 first - offset 0 is the Reset register, and
// writing there re-mutes the whole codec.
fn nam_read(nam: u16, reg: u8) -> u16 {
    unsafe { Port::<u16>::new(nam + reg as u16).read() }
}
fn nam_write(nam: u16, reg: u8, v: u16) {
    unsafe { Port::<u16>::new(nam + reg as u16).write(v) }
}
fn nabm_r8(nabm: u16, reg: u8) -> u8 {
    unsafe { Port::<u8>::new(nabm + reg as u16).read() }
}
fn nabm_w8(nabm: u16, reg: u8, v: u8) {
    unsafe { Port::<u8>::new(nabm + reg as u16).write(v) }
}
fn nabm_r16(nabm: u16, reg: u8) -> u16 {
    unsafe { Port::<u16>::new(nabm + reg as u16).read() }
}
fn nabm_w16(nabm: u16, reg: u8, v: u16) {
    unsafe { Port::<u16>::new(nabm + reg as u16).write(v) }
}
fn nabm_r32(nabm: u16, reg: u8) -> u32 {
    unsafe { Port::<u32>::new(nabm + reg as u16).read() }
}
fn nabm_w32(nabm: u16, reg: u8, v: u32) {
    unsafe { Port::<u32>::new(nabm + reg as u16).write(v) }
}

fn virt(phys: u64) -> *mut u8 {
    (PHYS_MEMORY_OFFSET + phys) as *mut u8
}

/// Mixer volume from a 0..100 level (0 = muted, 100 = full).
fn mixer_volume(level: u32) -> u16 {
    if level == 0 {
        return 0x8000; // mute bit
    }
    let gain = ((100 - level.min(100)) * 31 / 100) as u16; // 31 = -46.5 dB
    (gain << 8) | gain
}

pub fn present() -> bool {
    unsafe { (*core::ptr::addr_of_mut!(AC97)).is_some() }
}

pub fn init() -> bool {
    let Some(dev) = crate::pci::find_by_class(0x04, 0x01) else {
        serial_println!("SND: no AC'97 audio device on PCI");
        return false;
    };
    // BAR0 = mixer (NAM), BAR1 = bus master (NABM); both I/O ports.
    let nam = (dev.bar[0] & 0xFFFC) as u16;
    let nabm = (dev.bar[1] & 0xFFFC) as u16;
    if nam == 0 || nabm == 0 {
        serial_println!("SND: AC'97 BARs missing (nam={nam:#x} nabm={nabm:#x})");
        return false;
    }
    // Enable I/O space + bus mastering (DMA).
    let cmd = crate::pci::read16(dev.bus, dev.dev, dev.func, 0x04);
    crate::pci::write16(dev.bus, dev.dev, dev.func, 0x04, cmd | 0x0005);
    // Warm up the codec: reset the mixer, full volume, power up.
    nam_write(nam, NAM_RESET, 0);
    nam_write(nam, NAM_MASTER_VOL, 0x0000);
    nam_write(nam, NAM_PCM_OUT_VOL, 0x0000);
    nam_write(nam, NAM_POWERDOWN, 0x0000);
    let ext = nam_read(nam, NAM_EXT_AUDIO_ID);
    if ext & 1 != 0 {
        // Variable Rate Audio supported: request exactly 48 kHz.
        nam_write(nam, NAM_PCM_DAC_RATE, RATE as u16);
    }
    // Bus-master reset of the PCM Out stream.
    nabm_w8(nabm, PO_CR, 0x02);
    let mut guard = 0u32;
    while nabm_r8(nabm, PO_CR) & 0x02 != 0 && guard < 1000 {
        guard += 1;
    }
    // Descriptor list: one physical frame of 32 x 8-byte entries.
    let desc_frame = match crate::memory::alloc_frame() {
        Some(f) => f,
        None => {
            serial_println!("SND: no frame for descriptor list");
            return false;
        }
    };
    let desc_phys = x86_64::PhysAddr::from(desc_frame.start_address()).as_u64();
    let mut frames_phys = [0u64; DESC_COUNT];
    let mut frames_virt = [0u64; DESC_COUNT];
    for i in 0..DESC_COUNT {
        let Some(f) = crate::memory::alloc_frame() else {
            serial_println!("SND: no frame for audio buffer {i}");
            return false;
        };
        let phys = x86_64::PhysAddr::from(f.start_address()).as_u64();
        frames_phys[i] = phys;
        frames_virt[i] = virt(phys) as u64;
        unsafe {
            core::ptr::write_bytes(virt(phys), 0, FRAME_BYTES);
        }
    }
    unsafe {
        *core::ptr::addr_of_mut!(AC97) = Some(Ac97 {
            nam,
            nabm,
            desc_phys,
            desc_virt: virt(desc_phys) as u64,
            frames_phys,
            frames_virt,
            volume: 100,
        });
    }
    set_volume(100);
    serial_log(nam, nabm);
    true
}

fn serial_log(nam: u16, nabm: u16) {
    let ext = nam_read(nam, NAM_EXT_AUDIO_ID);
    let v = if ext & 1 != 0 { "var-rate" } else { "fixed-48k" };
    serial_println!(
        "SND: AC'97 ready nam={nam:#x} nabm={nabm:#x} extid={ext:#x} ({v}) {RATE} Hz stereo i16"
    );
}

pub fn volume() -> u32 {
    unsafe { (*core::ptr::addr_of_mut!(AC97)).as_ref().map(|a| a.volume).unwrap_or(0) }
}

/// Set the master/PCM volume, 0..100. Returns the applied level.
pub fn set_volume(level: u32) -> u32 {
    let level = level.min(100);
    unsafe {
        if let Some(a) = (*core::ptr::addr_of_mut!(AC97)).as_mut() {
            let reg = mixer_volume(level);
            nam_write(a.nam, NAM_MASTER_VOL, reg);
            nam_write(a.nam, NAM_PCM_OUT_VOL, reg);
            a.volume = level;
        }
    }
    level
}

/// Program the descriptor ring from the audio frames and start it.
/// `skip_frames` frames already played (for chunked playback).
fn program_and_run(skip_frames: usize, valid: usize) {
    unsafe {
        let Some(a) = (*core::ptr::addr_of_mut!(AC97)).as_mut() else {
            return;
        };
        let d = a.desc_virt as *mut u32;
        for i in 0..valid {
            let src = skip_frames + i;
            let entry = d.add(i * 2);
            core::ptr::write_volatile(entry, a.frames_phys[src] as u32);
            // Descriptor word 2: LOW 16 bits = length in 16-bit samples
            // (QEMU: picb = ctl_len & 0xffff, bytes = picb << 1),
            // HIGH 16 bits = flags (bit15 IOC, bit14 BUP).
            let len = (FRAME_BYTES / 2) as u32; // 16-bit words in one frame
            let mut flags: u32 = 0;
            if i + 1 == valid {
                flags |= 1 << 15; // interrupt on completion of the last one
            }
            core::ptr::write_volatile(entry.add(1), (flags << 16) | len);
        }
        nabm_w16(a.nabm, PO_SR, 0x001F); // clear status
        nabm_w32(a.nabm, PO_BDBAR, a.desc_phys as u32);
        nabm_w8(a.nabm, PO_LVI, (valid - 1) as u8);
        nabm_w8(a.nabm, PO_CR, 0x01); // RPBM: run
    }
}

fn run_finished() -> bool {
    unsafe {
        let Some(a) = (*core::ptr::addr_of_mut!(AC97)).as_mut() else {
            return true;
        };
        // PO_SR: bit0 = DMA controller halted, bit3 = last valid
        // buffer completion - either means the ring is done.
        let sr = nabm_r16(a.nabm, PO_SR);
        sr & 0x0009 != 0
    }
}

fn stop() {
    unsafe {
        if let Some(a) = (*core::ptr::addr_of_mut!(AC97)).as_mut() {
            nabm_w8(a.nabm, PO_CR, 0x00);
            nabm_w16(a.nabm, PO_SR, 0x001F);
        }
    }
}

/// Play interleaved stereo i16 samples at 48 kHz, chunked through the
/// descriptor ring. Bounded by a TSC timeout so a stuck device can
/// never hang the guest.
pub fn play_pcm(samples: &[i16]) -> usize {
    if !present() || samples.is_empty() {
        return 0;
    }
    let verb = crate::serial::VERBOSE;
    let total_bytes = samples.len() * 2;
    let mut done_bytes = 0usize;
    let t0 = tsc();
    // ~60 s wall-clock cap at a generous 1 GHz TSC assumption.
    let timeout = 60u64 * 1_000_000_000;
    stop();
    while done_bytes < total_bytes {
        if tsc().wrapping_sub(t0) > timeout {
            crate::serial_println!("SND: playback timeout after {done_bytes} bytes");
            break;
        }
        // Fill the whole ring with the next chunk (one frame per desc).
        for i in 0..DESC_COUNT {
            unsafe {
                let Some(a) = (*core::ptr::addr_of_mut!(AC97)).as_mut() else {
                    return done_bytes;
                };
                let dst = a.frames_virt[i] as *mut u8;
                for b in 0..FRAME_BYTES {
                    let src_byte = done_bytes + i * FRAME_BYTES + b;
                    let v = if src_byte + 1 < total_bytes {
                        let s = samples[src_byte / 2];
                        s.to_le_bytes()[(src_byte & 1) as usize]
                    } else {
                        0
                    };
                    core::ptr::write_volatile(dst.add(b), v);
                }
            }
        }
        program_and_run(0, DESC_COUNT);
        let chunk_bytes = (DESC_COUNT * FRAME_BYTES).min(total_bytes - done_bytes);
        done_bytes += chunk_bytes;
        // Wait for the ring to drain (polling; the device runs in
        // real time regardless of guest speed).
        let wait0 = tsc();
        while !run_finished() {
            if tsc().wrapping_sub(wait0) > timeout {
                break;
            }
            core::hint::spin_loop();
        }
        if verb {
            crate::serial_println!("SND: chunk done ({done_bytes}/{total_bytes} bytes)");
        }
    }
    stop();
    done_bytes
}

fn tsc() -> u64 {
    let lo: u64;
    let hi: u64;
    unsafe {
        core::arch::asm!("rdtsc", out("rax") lo, out("rdx") hi, options(nomem, nostack));
    }
    (hi << 32) | lo
}

/// Generate and play a triangle-wave tone (fundamental at `freq`).
pub fn beep(freq: u32, ms: u32) -> usize {
    let freq = freq.clamp(40, 8000);
    let ms = ms.clamp(20, 4000);
    let count = (RATE as u64 * ms as u64 / 1000) as usize;
    let mut samples: alloc::vec::Vec<i16> = alloc::vec::Vec::with_capacity(count * 2);
    let period = (RATE / freq).max(2) as u64;
    let half = period / 2;
    let amp: i32 = 9000;
    for n in 0..count as u64 {
        let phase = n % period;
        let tri = if phase < half { phase as i32 } else { (period - phase) as i32 };
        // Signed triangle centred on zero: -amp .. +amp .. -amp
        // (an all-positive ramp has no zero crossings and no DC-free
        // fundamental for the recording analysis).
        let v = (((tri * 2) - half as i32) * amp / (half.max(1) as i32)) as i16;
        samples.push(v);
        samples.push(v);
    }
    play_pcm(&samples)
}

/// Parse and play a RIFF WAV file (PCM 8/16-bit, mono/stereo, any
/// rate - resampled to 48 kHz). Returns bytes of PCM played, or -1.
pub fn play_wav(path: &str) -> i64 {
    let Some(idx) = crate::fs::resolve(path, 0) else {
        return -1;
    };
    let mut data: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    if crate::fs::read_file(idx, &mut data).is_err() {
        return -1;
    }
    parse_and_play(&data)
}

/// Pure WAV validation + conversion + playback (called by play_wav;
/// the parsing half is host-testable).
pub fn parse_and_play(data: &[u8]) -> i64 {
    match wav_to_pcm48(data) {
        Ok(pcm) => {
            let n = play_pcm(&pcm);
            n as i64
        }
        Err(e) => {
            crate::serial_println!("SND: WAV rejected: {e}");
            -1
        }
    }
}

/// Convert a WAV file to 48 kHz stereo i16. Caps: file <= 16 MiB,
/// data <= 8 MiB, channels 1-2, bits 8 or 16, rate 8k..96k.
pub fn wav_to_pcm48(data: &[u8]) -> Result<alloc::vec::Vec<i16>, &'static str> {
    if data.len() < 44 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file");
    }
    let mut pos = 12usize;
    let mut fmt: Option<(u16, u16, u32, u16)> = None; // format, channels, rate, bits
    let mut pcm: Option<&[u8]> = None;
    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        let body = pos
            .checked_add(8)
            .ok_or("chunk overflow")?;
        let end = body.checked_add(size).ok_or("chunk overflow")?;
        if end > data.len() {
            // Truncated chunk: clamp to the file (streaming writers).
            if id == b"data" {
                pcm = Some(&data[body..]);
                break;
            }
            return Err("truncated chunk");
        }
        match id {
            b"fmt " => {
                if size < 16 {
                    return Err("short fmt chunk");
                }
                let format = u16::from_le_bytes([data[body], data[body + 1]]);
                let channels = u16::from_le_bytes([data[body + 2], data[body + 3]]);
                let rate = u32::from_le_bytes([data[body + 4], data[body + 5], data[body + 6], data[body + 7]]);
                let bits = u16::from_le_bytes([data[body + 14], data[body + 15]]);
                fmt = Some((format, channels, rate, bits));
            }
            b"data" => {
                pcm = Some(&data[body..end]);
            }
            _ => {}
        }
        pos = end + (size & 1); // chunks are word-aligned
    }
    let (format, channels, rate, bits) = fmt.ok_or("missing fmt chunk")?;
    let pcm = pcm.ok_or("missing data chunk")?;
    if format != 1 {
        return Err("only PCM WAV supported");
    }
    if channels != 1 && channels != 2 {
        return Err("channels must be 1 or 2");
    }
    if bits != 8 && bits != 16 {
        return Err("bits must be 8 or 16");
    }
    if !(8000..=96000).contains(&rate) {
        return Err("unsupported sample rate");
    }
    if pcm.len() > 8 * 1024 * 1024 {
        return Err("data too large");
    }
    let bytes_per_sample = (bits / 8) as usize;
    let frame = bytes_per_sample * channels as usize;
    let frames = pcm.len() / frame;
    if frames == 0 {
        return Err("no samples");
    }
    let mut out: alloc::vec::Vec<i16> = alloc::vec::Vec::with_capacity(frames * 2);
    for n in 0..frames {
        let o = n * frame;
        let mut l: i16 = 0;
        let mut r: i16 = 0;
        for ch in 0..channels as usize {
            let so = o + ch * bytes_per_sample;
            let v: i16 = if bits == 8 {
                ((pcm[so] as i16) - 128) << 8
            } else {
                i16::from_le_bytes([pcm[so], pcm[so + 1]])
            };
            if ch == 0 {
                l = v;
            } else {
                r = v;
            }
        }
        if channels == 1 {
            r = l;
        }
        out.push(l);
        out.push(r);
    }
    // Resample to 48 kHz by linear interpolation.
    if rate == RATE {
        return Ok(out);
    }
    let in_frames = out.len() / 2;
    let out_frames = ((in_frames as u64) * RATE as u64 / rate as u64) as usize;
    let mut res: alloc::vec::Vec<i16> = alloc::vec::Vec::with_capacity(out_frames * 2);
    for i in 0..out_frames {
        let src = (i as u64 * rate as u64) / RATE as u64;
        let s = (src as usize).min(in_frames - 1);
        res.push(out[s * 2]);
        res.push(out[s * 2 + 1]);
    }
    Ok(res)
}
