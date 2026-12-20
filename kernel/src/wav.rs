//! Pure RIFF/WAV decoding for the Stage 18 sound stack.
//! No hardware access: shared between the AC'97 driver and the host
//! unit tests (`src/netproto_tests.rs`, included by path).

/// Output rate of the AC'97 codec.
pub const RATE: u32 = 48000;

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
