//! Minimal 16-bit mono WAV writer + header parser.
//!
//! The writer produces a standard 44-byte-header WAV (RIFF / WAVE /
//! fmt PCM / data) that any player or audio backend accepts. The
//! parser reads that header back — the tests use it to prove the
//! writer's output is a valid WAV instead of trusting the bytes.

use std::convert::TryInto;

/// Header fields parsed back from a WAV file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WavInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    /// Number of PCM frames (samples per channel).
    pub frames: usize,
    /// Bytes of PCM data.
    pub data_len: usize,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum WavError {
    #[error("file too short for a WAV header ({0} bytes)")]
    TooShort(usize),
    #[error("not a RIFF/WAVE file")]
    BadMagic,
    #[error("unsupported WAV format (only 16-bit mono PCM is written here)")]
    UnsupportedFormat,
    #[error("PCM data is too large for classic RIFF/WAV size fields")]
    SizeOverflow,
    #[error("WAV output buffer could not be allocated")]
    AllocationFailed,
    #[error("sample rate is too high for a 16-bit mono WAV byte rate")]
    ByteRateOverflow,
}

fn wav_header_sizes(sample_count: usize) -> Result<(u32, u32), WavError> {
    let data_len = sample_count.checked_mul(2).ok_or(WavError::SizeOverflow)?;
    let riff_size = data_len.checked_add(36).ok_or(WavError::SizeOverflow)?;
    Ok((
        u32::try_from(data_len).map_err(|_| WavError::SizeOverflow)?,
        u32::try_from(riff_size).map_err(|_| WavError::SizeOverflow)?,
    ))
}

/// Write mono `f32` samples (clamped to [-1, 1]) as 16-bit PCM WAV bytes.
///
/// Panics if the samples cannot fit classic RIFF size fields or the output
/// allocation fails. Use [`try_write_wav`] when those failures must be handled.
pub fn write_wav(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    try_write_wav(samples, sample_rate).expect("cannot encode samples as a classic RIFF/WAV file")
}

/// Fallible variant of [`write_wav`]. Returns an error instead of emitting
/// a WAV whose 32-bit RIFF/data lengths would wrap or whose output cannot be
/// reserved.
pub fn try_write_wav(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>, WavError> {
    let byte_rate = sample_rate
        .checked_mul(2)
        .ok_or(WavError::ByteRateOverflow)?;
    let (data_len, riff_size) = wav_header_sizes(samples.len())?;
    let capacity = 44usize
        .checked_add(data_len as usize)
        .ok_or(WavError::SizeOverflow)?;
    let mut out = Vec::new();
    out.try_reserve_exact(capacity)
        .map_err(|_| WavError::AllocationFailed)?;
    let push_u32 = |v: u32, out: &mut Vec<u8>| out.extend_from_slice(&v.to_le_bytes());
    let push_u16 = |v: u16, out: &mut Vec<u8>| out.extend_from_slice(&v.to_le_bytes());
    out.extend_from_slice(b"RIFF");
    push_u32(riff_size, &mut out);
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    push_u32(16, &mut out); // fmt chunk size
    push_u16(1, &mut out); // PCM
    push_u16(1, &mut out); // mono
    push_u32(sample_rate, &mut out);
    push_u32(byte_rate, &mut out); // byte rate
    push_u16(2, &mut out); // block align
    push_u16(16, &mut out); // bits per sample
    out.extend_from_slice(b"data");
    push_u32(data_len, &mut out);
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    Ok(out)
}

/// Parse the 44-byte header of a WAV written by [`write_wav`]
/// (strict: RIFF/WAVE magic, PCM format, 16-bit mono).
pub fn parse_wav_header(bytes: &[u8]) -> Result<WavInfo, WavError> {
    if bytes.len() < 44 {
        return Err(WavError::TooShort(bytes.len()));
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" || &bytes[12..16] != b"fmt " {
        return Err(WavError::BadMagic);
    }
    let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    let u16_at = |i: usize| u16::from_le_bytes(bytes[i..i + 2].try_into().unwrap());
    let format = u16_at(20);
    let channels = u16_at(22);
    let sample_rate = u32_at(24);
    let bits = u16_at(34);
    if format != 1 || channels != 1 || bits != 16 {
        return Err(WavError::UnsupportedFormat);
    }
    if &bytes[36..40] != b"data" {
        return Err(WavError::BadMagic);
    }
    let data_len = u32_at(40) as usize;
    Ok(WavInfo {
        sample_rate,
        channels,
        bits_per_sample: bits,
        frames: data_len / 2,
        data_len,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jump;
    use crate::synth::render;

    #[test]
    fn wav_header_round_trips_for_a_preset() {
        let samples = render(&jump(), 44100);
        let wav = write_wav(&samples, 44100);
        assert_eq!(wav.len(), 44 + samples.len() * 2);
        let info = parse_wav_header(&wav).expect("written WAV must parse back");
        assert_eq!(info.sample_rate, 44100);
        assert_eq!(info.channels, 1);
        assert_eq!(info.bits_per_sample, 16);
        assert_eq!(info.frames, samples.len());
        assert_eq!(info.data_len, samples.len() * 2);
    }

    #[test]
    fn wav_magic_and_chunks_are_exact() {
        let wav = write_wav(&[0.0, 0.5, -0.5], 22050);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        // RIFF chunk size = 36 + data bytes.
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 42);
        // Sample values: 0, +16383/+16384-ish, negative mirror.
        let s1 = i16::from_le_bytes(wav[44..46].try_into().unwrap());
        let s2 = i16::from_le_bytes(wav[46..48].try_into().unwrap());
        let s3 = i16::from_le_bytes(wav[48..50].try_into().unwrap());
        assert_eq!(s1, 0);
        assert!(s2 > 16000, "0.5 -> ~16384, got {s2}");
        assert_eq!(s3, -s2, "symmetric -0.5");
    }

    #[test]
    fn wav_byte_rate_matches_sample_rate_at_largest_supported_rate() {
        let sample_rate = u32::MAX / 2;
        let wav = write_wav(&[], sample_rate);
        let byte_rate = u32::from_le_bytes(wav[28..32].try_into().unwrap());
        assert_eq!(byte_rate, sample_rate * 2);
        assert_eq!(byte_rate as u64, sample_rate as u64 * 2);
    }

    #[test]
    fn wav_rejects_sample_rate_that_would_wrap_byte_rate() {
        let result = std::panic::catch_unwind(|| write_wav(&[], 2_147_483_648));
        assert!(
            result.is_err(),
            "unsupported byte rate must not wrap into the header"
        );
    }

    #[test]
    fn wav_rejects_payloads_that_exceed_riff_size_fields_without_allocating() {
        let largest_sample_count = usize::try_from((u64::from(u32::MAX) - 36) / 2).unwrap();
        let (data_len, riff_size) = wav_header_sizes(largest_sample_count).unwrap();
        assert_eq!(data_len, u32::MAX - 37);
        assert_eq!(riff_size, u32::MAX - 1);
        assert_eq!(
            wav_header_sizes(largest_sample_count + 1),
            Err(WavError::SizeOverflow)
        );
        assert_eq!(
            try_write_wav(&[], 2_147_483_648),
            Err(WavError::ByteRateOverflow)
        );
    }

    #[test]
    fn wav_parser_rejects_garbage() {
        assert_eq!(parse_wav_header(&[]), Err(WavError::TooShort(0)));
        // 46 bytes of garbage: long enough to pass the length check,
        // so the magic check is what rejects it.
        assert_eq!(
            parse_wav_header(b"not a wav file at all, definitely not a wav!!"),
            Err(WavError::BadMagic)
        );
        // Truncated but magic-correct header.
        let mut wav = write_wav(&[0.0; 10], 44100);
        wav.truncate(20);
        assert_eq!(parse_wav_header(&wav), Err(WavError::TooShort(20)));
    }
}
