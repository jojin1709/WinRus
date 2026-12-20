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

const RATE: u32 = crate::wav::RATE;
/// Descriptors in the ring (each one 4 KiB frame = 1024 stereo samples).
/// QEMU's AC'97 wraps CIV/PIV at 32, so the ring is 32 (~0.67 s of
/// audio at 48 kHz stereo).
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
/// Same volume, persisted to /.config/sound.cfg for the next boot.
pub fn set_volume_persisted(level: u32) -> u32 {
    let v = set_volume(level);
    save_volume(v);
    v
}

/// Write the volume to /.config/sound.cfg (like the theme is saved).
pub fn save_volume(level: u32) {
    if !crate::fs::is_mounted() {
        return;
    }
    let cfg = match crate::fs::find_child(0, ".config") {
        Some(i) => i,
        None => match crate::fs::create(0, ".config", true) {
            Ok(i) => i,
            Err(_) => return,
        },
    };
    let file = match crate::fs::find_child(cfg, "sound.cfg") {
        Some(i) => i,
        None => match crate::fs::create(cfg, "sound.cfg", false) {
            Ok(i) => i,
            Err(_) => return,
        },
    };
    let _ = crate::fs::write_file(file, alloc::format!("volume={level}\n").as_bytes());
}

/// Boot: restore the saved volume, logging what was restored.
pub fn load_volume() {
    let Some(idx) = crate::fs::resolve("/.config/sound.cfg", 0) else {
        return;
    };
    let mut buf: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    if crate::fs::read_file(idx, &mut buf).is_err() {
        return;
    }
    let text = alloc::string::String::from_utf8_lossy(&buf).into_owned();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("volume=") {
            if let Ok(level) = v.trim().parse::<u32>() {
                set_volume(level.min(100));
                crate::serial_println!("SND: volume restored {}% (from /.config/sound.cfg)", level.min(100));
                return;
            }
        }
    }
}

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

// Background playback (Stage 18 follow-up): a queued PCM stream is fed
// to the DMA ring from the main loop AND the timer tick, always kept
// several descriptors ahead of the hardware so it never underruns.
// Nothing here blocks, and nothing holds interrupts off for long: a
// refill copies at most a few frames (memory only) plus a handful of
// port writes.
struct Player {
    data: alloc::vec::Vec<i16>,
    read_pos: usize, // bytes handed to descriptors
    wr: u64,         // descriptors written (monotonic)
    hw: u64,         // descriptors consumed by the hardware
    last_civ: u8,
    underruns: u32,
}

static mut PLAYER: Option<Player> = None;

/// Descriptors kept queued ahead of the hardware (~0.5 s of audio).
const LEAD: u64 = 24;

/// Queue interleaved stereo i16 samples (appends to whatever is still
/// playing). Returns the number of i16 samples queued.
pub fn queue_pcm(samples: &[i16]) -> usize {
    if !present() || samples.is_empty() {
        return 0;
    }
    crate::serial::with_disabled(|| unsafe {
        match (*core::ptr::addr_of_mut!(PLAYER)).as_mut() {
            Some(pl) => pl.data.extend_from_slice(samples),
            None => {
                *core::ptr::addr_of_mut!(PLAYER) = Some(Player {
                    data: samples.to_vec(),
                    read_pos: 0,
                    wr: 0,
                    hw: 0,
                    last_civ: 0,
                    underruns: 0,
                })
            }
        }
    });
    samples.len()
}

/// True while queued audio is still playing.
pub fn playing() -> bool {
    unsafe { (*core::ptr::addr_of_mut!(PLAYER)).is_some() }
}

/// Refill from the main loop (interrupts off only for the short refill).
pub fn service() {
    crate::serial::with_disabled(service_inner);
}

/// Refill from the timer tick (already in IRQ context, IF=0).
pub fn service_tick() {
    service_inner();
}

/// The actual refill. Runs with interrupts off (main loop wrapper) or in
/// IRQ context (timer) - never concurrently with itself.
fn service_inner() {
    if !present() {
        return;
    }
    unsafe {
        let Some(pl) = (*core::ptr::addr_of_mut!(PLAYER)).as_mut() else {
            return;
        };
        let Some(a) = (*core::ptr::addr_of_mut!(AC97)).as_mut() else {
            return;
        };
        let total_bytes = pl.data.len() * 2;
        // How far the hardware got (CIV moves one descriptor at a time,
        // wrapping at DESC_COUNT).
        let civ = nabm_r8(a.nabm, PO_CIV);
        if civ != pl.last_civ {
            let delta = (civ as u64 + DESC_COUNT as u64 - pl.last_civ as u64)
                % DESC_COUNT as u64;
            pl.hw += delta.max(1);
            pl.last_civ = civ;
        }
        // CIV from a previous tone can make the hardware counter appear
        // ahead of what we wrote: never let wr - hw wrap.
        if pl.hw > pl.wr {
            pl.hw = pl.wr;
        }
        let mut queued = pl.wr - pl.hw;
        // An underrun is the hardware having eaten everything we wrote
        // while more audio is still waiting.
        if queued == 0 && pl.wr > 0 && pl.read_pos < total_bytes && run_finished() {
            pl.underruns += 1;
            crate::serial_println!("SND: underrun #{} at {} bytes", pl.underruns, pl.read_pos);
        }
        // Keep LEAD descriptors queued ahead.
        while queued < LEAD && pl.read_pos < total_bytes {
            let slot = (pl.wr % DESC_COUNT as u64) as usize;
            let dst = a.frames_virt[slot] as *mut u8;
            let n = (total_bytes - pl.read_pos).min(FRAME_BYTES);
            core::ptr::copy_nonoverlapping(
                (pl.data.as_ptr() as *const u8).add(pl.read_pos),
                dst,
                n,
            );
            core::ptr::write_bytes(dst.add(n), 0, FRAME_BYTES - n);
            let d = (a.desc_virt as *mut u32).add(slot * 2);
            core::ptr::write_volatile(d, a.frames_phys[slot] as u32);
            // word 2: low 16 = length in 16-bit samples, high 16 = flags.
            core::ptr::write_volatile(d.add(1), (FRAME_BYTES / 2) as u32);
            pl.wr += 1;
            pl.read_pos += n;
            queued += 1;
        }
        if pl.wr > pl.hw {
            // LVI = last written descriptor; kick the DMA if it halted.
            nabm_w8(a.nabm, PO_LVI, ((pl.wr - 1) % DESC_COUNT as u64) as u8);
            let sr = nabm_r16(a.nabm, PO_SR);
            let cr = nabm_r8(a.nabm, PO_CR);
            if cr & 0x01 == 0 || sr & 0x0001 != 0 {
                nabm_w32(a.nabm, PO_BDBAR, a.desc_phys as u32);
                nabm_w16(a.nabm, PO_SR, 0x001F); // clear DCH/LVBCI
                nabm_w8(a.nabm, PO_CR, 0x01); // RPBM: run
            }
        }
        // Done only when every byte was queued AND the hardware drained
        // the ring (otherwise the tail is still playing and a following
        // reboot would cut it off).
        if pl.read_pos >= total_bytes && pl.wr == pl.hw && run_finished() {
            // Do NOT clear CR here: deactivating the voice also stops
            // host-side audio backends (the wav recorder would capture
            // only the first tone). The DMA has already halted itself.
            crate::serial_println!(
                "SND: playback done (underruns={})",
                pl.underruns
            );
            *core::ptr::addr_of_mut!(PLAYER) = None;
        }
    }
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
    let ms = ms.clamp(20, 8000); // playback is non-blocking, long tones are cheap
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
    queue_pcm(&samples) * 2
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
    match crate::wav::wav_to_pcm48(data) {
        Ok(pcm) => {
            let n = queue_pcm(&pcm);
            (n * 2) as i64
        }
        Err(e) => {
            crate::serial_println!("SND: WAV rejected: {e}");
            -1
        }
    }
}
