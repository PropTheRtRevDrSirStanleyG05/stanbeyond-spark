//! PNG export: a hand-written encoder (zero dependencies) and a
//! verifying decoder for the files it produces.
//!
//! Why hand-written: the only permissive PNG crates (`png` + `flate2`)
//! pull a compression dependency tree into the engine; a PNG with
//! uncompressed (stored) DEFLATE blocks is fully valid — larger than a
//! compressed one, but pixel art is small and correctness matters more
//! than size here. The encoder writes colour type 6 (RGBA, 8-bit),
//! filter 0 (None) on every scanline. `decode_png` reverses exactly
//! that format so tests (and the editor preview) can prove the bytes
//! round-trip; it is NOT a general PNG reader — it rejects compressed
//! DEFLATE blocks and non-zero filters with a clear error instead of
//! silently mis-decoding them.

use crate::animation::SpriteAnimation;
use crate::canvas::{PixelCanvas, Rgba};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PngError {
    #[error("not a PNG file (bad signature)")]
    BadSignature,
    #[error("truncated PNG: {0}")]
    Truncated(&'static str),
    #[error("unsupported PNG: {0}")]
    Unsupported(&'static str),
    #[error("corrupt PNG: {0}")]
    Corrupt(&'static str),
    #[error("CRC mismatch in chunk {0}")]
    CrcMismatch(String),
}

/// CRC-32 (IEEE, polynomial 0xEDB88320), as PNG requires.
fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Adler-32, as the zlib wrapper requires.
fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
    }
    (b << 16) | a
}

fn write_chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(data);
    let mut crc_data = Vec::with_capacity(4 + data.len());
    crc_data.extend_from_slice(name);
    crc_data.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
}

/// zlib stream holding the raw scanlines as stored (uncompressed)
/// DEFLATE blocks. Valid per RFC 1950/1951; any PNG reader accepts it.
fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x78, 0x01]); // zlib header: deflate, fastest
    let mut offset = 0usize;
    loop {
        let remaining = raw.len() - offset;
        let take = remaining.min(65535);
        let last = take == remaining;
        out.push(if last { 1 } else { 0 }); // BFINAL + BTYPE=00 (stored)
        out.extend_from_slice(&(take as u16).to_le_bytes());
        out.extend_from_slice(&(!(take as u16)).to_le_bytes());
        out.extend_from_slice(&raw[offset..offset + take]);
        offset += take;
        if last {
            break;
        }
    }
    out.extend_from_slice(&adler32(raw).to_be_bytes());
    out
}

/// Encode one canvas as a valid PNG (RGBA8, filter 0). Returns the
/// complete file bytes.
pub fn export_png(canvas: &PixelCanvas) -> Vec<u8> {
    // Deserialized canvases need not satisfy the constructor's invariants.
    if !canvas.has_valid_storage() {
        return Vec::new();
    }
    let mut out = Vec::new();
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]); // signature
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&canvas.width.to_be_bytes());
    ihdr.extend_from_slice(&canvas.height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit, RGBA, no interlace
    write_chunk(&mut out, b"IHDR", &ihdr);
    // Raw image: one filter byte (0) + RGBA bytes per scanline.
    let mut raw = Vec::with_capacity((canvas.width as usize * 4 + 1) * canvas.height as usize);
    for y in 0..canvas.height {
        raw.push(0);
        for x in 0..canvas.width {
            let p = canvas.pixels[(y * canvas.width + x) as usize];
            raw.extend_from_slice(&[p.r, p.g, p.b, p.a]);
        }
    }
    write_chunk(&mut out, b"IDAT", &zlib_stored(&raw));
    write_chunk(&mut out, b"IEND", &[]);
    out
}

/// Encode one frame of an animation as PNG. `None` out of range.
pub fn export_frame_png(animation: &SpriteAnimation, frame_index: usize) -> Option<Vec<u8>> {
    animation
        .frames
        .get(frame_index)
        .map(|f| export_png(&f.canvas))
}

/// Decode a PNG produced by [`export_png`] back into a canvas.
/// Rejects anything else (other colour types, compressed DEFLATE
/// blocks, filtered scanlines) with [`PngError::Unsupported`] — this
/// is a verifier for our own output, not a general reader.
pub fn decode_png(bytes: &[u8]) -> Result<PixelCanvas, PngError> {
    if bytes.len() < 8 || bytes[..8] != [137, 80, 78, 71, 13, 10, 26, 10] {
        return Err(PngError::BadSignature);
    }
    let mut pos = 8usize;
    let (mut width, mut height) = (0u32, 0u32);
    let mut idat: Vec<u8> = Vec::new();
    let mut saw_ihdr = false;
    let mut saw_iend = false;
    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let name = &bytes[pos + 4..pos + 8];
        let name_str = std::str::from_utf8(name).unwrap_or("????").to_string();
        let data_start = pos + 8;
        let data_end = data_start + len;
        if data_end + 4 > bytes.len() {
            return Err(PngError::Truncated("chunk overruns file"));
        }
        let data = &bytes[data_start..data_end];
        let stored_crc = u32::from_be_bytes(bytes[data_end..data_end + 4].try_into().unwrap());
        let mut crc_data = Vec::with_capacity(4 + len);
        crc_data.extend_from_slice(name);
        crc_data.extend_from_slice(data);
        if crc32(&crc_data) != stored_crc {
            return Err(PngError::CrcMismatch(name_str));
        }
        match name {
            b"IHDR" => {
                if len != 13 {
                    return Err(PngError::Corrupt("IHDR must be 13 bytes"));
                }
                width = u32::from_be_bytes(data[0..4].try_into().unwrap());
                height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                if width == 0
                    || height == 0
                    || width > crate::MAX_SPRITE_SIZE
                    || height > crate::MAX_SPRITE_SIZE
                {
                    return Err(PngError::Unsupported(
                        "dimensions must be within 1..=MAX_SPRITE_SIZE",
                    ));
                }
                if data[8] != 8 || data[9] != 6 {
                    return Err(PngError::Unsupported(
                        "only 8-bit RGBA (colour type 6) is supported",
                    ));
                }
                if data[10] != 0 {
                    return Err(PngError::Unsupported(
                        "only PNG compression method 0 is supported",
                    ));
                }
                if data[11] != 0 {
                    return Err(PngError::Unsupported(
                        "only PNG filter method 0 is supported",
                    ));
                }
                if data[12] != 0 {
                    return Err(PngError::Unsupported("interlaced PNGs are not supported"));
                }
                saw_ihdr = true;
            }
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => {
                if len != 0 {
                    return Err(PngError::Corrupt("IEND must be empty"));
                }
                if data_end + 4 != bytes.len() {
                    return Err(PngError::Corrupt("data after IEND"));
                }
                saw_iend = true;
                break;
            }
            _ => {}
        }
        pos = data_end + 4;
    }
    if !saw_ihdr {
        return Err(PngError::Truncated("missing IHDR"));
    }
    if !saw_iend {
        return Err(PngError::Truncated("missing IEND"));
    }
    if idat.len() < 2 {
        return Err(PngError::Truncated("missing zlib stream"));
    }
    // Inflate stored blocks only.
    let mut raw: Vec<u8> = Vec::new();
    let mut p = 2usize; // skip zlib header
    loop {
        if p >= idat.len() {
            return Err(PngError::Truncated("zlib stream ends mid-block"));
        }
        let header = idat[p];
        p += 1;
        let last = header & 1 != 0;
        let btype = (header >> 1) & 0b11;
        if btype != 0 {
            return Err(PngError::Unsupported(
                "only stored (uncompressed) DEFLATE blocks are supported",
            ));
        }
        if p + 4 > idat.len() {
            return Err(PngError::Truncated("stored block header overruns stream"));
        }
        let len = u16::from_le_bytes(idat[p..p + 2].try_into().unwrap()) as usize;
        let nlen = u16::from_le_bytes(idat[p + 2..p + 4].try_into().unwrap()) as usize;
        if len != (!nlen as u16 as usize) && len + nlen != 0xFFFF {
            return Err(PngError::Corrupt("stored block LEN/NLEN mismatch"));
        }
        p += 4;
        if p + len > idat.len() {
            return Err(PngError::Truncated("stored block data overruns stream"));
        }
        raw.extend_from_slice(&idat[p..p + len]);
        p += len;
        if last {
            break;
        }
    }
    if p + 4 != idat.len() {
        return Err(PngError::Corrupt("invalid zlib Adler-32 trailer"));
    }
    let stored_adler = u32::from_be_bytes(idat[p..p + 4].try_into().unwrap());
    if stored_adler != adler32(&raw) {
        return Err(PngError::Corrupt("zlib Adler-32 mismatch"));
    }
    let stride = width as usize * 4 + 1;
    if raw.len() < stride * height as usize {
        return Err(PngError::Truncated("not enough scanline data"));
    }
    let mut canvas = PixelCanvas::transparent(width, height);
    for y in 0..height as usize {
        let row = &raw[y * stride..(y + 1) * stride];
        if row[0] != 0 {
            return Err(PngError::Unsupported(
                "only filter 0 (None) scanlines are supported",
            ));
        }
        for x in 0..width as usize {
            let o = 1 + x * 4;
            canvas.pixels[y * width as usize + x] =
                Rgba::new(row[o], row[o + 1], row[o + 2], row[o + 3]);
        }
    }
    Ok(canvas)
}

/// The engine's sprite file: one PNG per frame plus a JSON sidecar
/// (frame durations, palette name) the runtime loads alongside it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpriteFile {
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// Frame durations in milliseconds, in frame order.
    pub frame_durations_ms: Vec<u32>,
    pub palette_name: String,
    /// File names of the per-frame PNGs, in frame order.
    pub frame_files: Vec<String>,
}

impl SpriteFile {
    pub fn from_animation(name: &str, animation: &SpriteAnimation, palette_name: &str) -> Self {
        let frame_files = (0..animation.frames.len())
            .map(|i| format!("{name}_frame{i}.png"))
            .collect();
        Self {
            name: name.to_string(),
            width: animation
                .frames
                .first()
                .map(|f| f.canvas.width)
                .unwrap_or(0),
            height: animation
                .frames
                .first()
                .map(|f| f.canvas.height)
                .unwrap_or(0),
            frame_durations_ms: animation.frames.iter().map(|f| f.duration_ms).collect(),
            palette_name: palette_name.to_string(),
            frame_files,
        }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::{Frame, SpriteAnimation};

    fn canvas_4x3() -> PixelCanvas {
        let mut c = PixelCanvas::transparent(4, 3);
        c.set(0, 0, Rgba::rgb(255, 0, 0));
        c.set(3, 2, Rgba::new(1, 2, 3, 128));
        c
    }

    fn ihdr_dims(bytes: &[u8]) -> (u32, u32) {
        assert_eq!(&bytes[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&bytes[12..16], b"IHDR");
        (
            u32::from_be_bytes(bytes[16..20].try_into().unwrap()),
            u32::from_be_bytes(bytes[20..24].try_into().unwrap()),
        )
    }

    #[test]
    fn export_produces_valid_png_with_expected_dimensions() {
        let bytes = export_png(&canvas_4x3());
        assert_eq!(ihdr_dims(&bytes), (4, 3));
        assert_eq!(&bytes[bytes.len() - 12..], b"\0\0\0\0IEND\xaeB`\x82");
    }

    #[test]
    fn export_round_trips_pixels_exactly() {
        let canvas = canvas_4x3();
        let back = decode_png(&export_png(&canvas)).unwrap();
        assert_eq!(back, canvas);
    }

    #[test]
    fn decode_rejects_export_without_final_iend_chunk() {
        let mut bytes = export_png(&canvas_4x3());
        bytes.truncate(bytes.len() - 12);
        assert!(matches!(
            decode_png(&bytes),
            Err(PngError::Truncated("missing IEND"))
        ));
    }

    #[test]
    fn decode_rejects_bytes_after_iend() {
        let mut bytes = export_png(&canvas_4x3());
        bytes.extend_from_slice(b"trailing data");
        assert!(matches!(decode_png(&bytes), Err(PngError::Corrupt(_))));
    }

    #[test]
    fn decode_rejects_bad_adler_trailer_even_with_valid_idat_crc() {
        let mut bytes = export_png(&canvas_4x3());
        let idat_start = 33;
        let idat_len =
            u32::from_be_bytes(bytes[idat_start..idat_start + 4].try_into().unwrap()) as usize;
        let idat_data_start = idat_start + 8;
        let trailer_byte = idat_data_start + idat_len - 1;
        bytes[trailer_byte] ^= 1;
        let crc_start = idat_data_start + idat_len;
        let crc = crc32(&bytes[idat_start + 4..crc_start]);
        bytes[crc_start..crc_start + 4].copy_from_slice(&crc.to_be_bytes());
        assert!(matches!(
            decode_png(&bytes),
            Err(PngError::Corrupt("zlib Adler-32 mismatch"))
        ));
    }

    #[test]
    fn export_rejects_malformed_canvas_dimensions_and_pixel_storage() {
        let malformed = [
            PixelCanvas {
                width: 0,
                height: 1,
                pixels: Vec::new(),
            },
            PixelCanvas {
                width: 1,
                height: 0,
                pixels: Vec::new(),
            },
            PixelCanvas {
                width: crate::MAX_SPRITE_SIZE + 1,
                height: 1,
                pixels: Vec::new(),
            },
            PixelCanvas {
                width: 2,
                height: 2,
                pixels: vec![Rgba::BLACK; 3],
            },
            PixelCanvas {
                width: 1,
                height: 1,
                pixels: vec![Rgba::BLACK; 2],
            },
        ];
        for canvas in malformed {
            assert!(export_png(&canvas).is_empty());
        }
    }

    #[test]
    fn export_round_trips_a_large_canvas() {
        // 128x128 RGBA = 65,664 raw bytes > one 65,535-byte stored block.
        let mut c = PixelCanvas::transparent(128, 128);
        for y in 0..128 {
            for x in 0..128 {
                c.set(x, y, Rgba::new((x % 256) as u8, (y % 256) as u8, 7, 255));
            }
        }
        let back = decode_png(&export_png(&c)).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn export_frame_png_matches_each_frame() {
        let mut anim = SpriteAnimation::new("walk", Frame::new(canvas_4x3(), 100));
        let mut second = PixelCanvas::transparent(4, 3);
        second.set(1, 1, Rgba::rgb(0, 255, 0));
        anim.add_frame(Frame::new(second, 200));
        assert_eq!(ihdr_dims(&export_frame_png(&anim, 0).unwrap()), (4, 3));
        assert_eq!(
            decode_png(&export_frame_png(&anim, 1).unwrap())
                .unwrap()
                .get(1, 1),
            Some(Rgba::rgb(0, 255, 0))
        );
        assert!(export_frame_png(&anim, 2).is_none());
    }

    #[test]
    fn decode_rejects_invalid_dimensions_before_pixel_allocation() {
        for (width, height) in [(0u32, 1u32), (1, 0), (257, 1), (1, 257)] {
            let mut bytes = export_png(&PixelCanvas::transparent(1, 1));
            bytes[16..20].copy_from_slice(&width.to_be_bytes());
            bytes[20..24].copy_from_slice(&height.to_be_bytes());
            let crc = crc32(&bytes[12..29]);
            bytes[29..33].copy_from_slice(&crc.to_be_bytes());
            assert!(matches!(decode_png(&bytes), Err(PngError::Unsupported(_))));
        }
    }

    #[test]
    fn decode_rejects_unsupported_ihdr_compression_method() {
        let mut bytes = export_png(&canvas_4x3());
        bytes[26] = 1;
        let crc = crc32(&bytes[12..29]);
        bytes[29..33].copy_from_slice(&crc.to_be_bytes());
        assert!(matches!(decode_png(&bytes), Err(PngError::Unsupported(_))));
    }

    #[test]
    fn decode_rejects_unsupported_ihdr_filter_method() {
        let mut bytes = export_png(&canvas_4x3());
        bytes[27] = 1;
        let crc = crc32(&bytes[12..29]);
        bytes[29..33].copy_from_slice(&crc.to_be_bytes());
        assert!(matches!(decode_png(&bytes), Err(PngError::Unsupported(_))));
    }

    #[test]
    fn decode_rejects_garbage_and_non_png() {
        assert!(matches!(
            decode_png(b"hello world, not a png"),
            Err(PngError::BadSignature)
        ));
        assert!(matches!(decode_png(&[]), Err(PngError::BadSignature)));
    }

    #[test]
    fn sprite_file_sidecar_round_trips() {
        let mut anim = SpriteAnimation::new("walk", Frame::new(canvas_4x3(), 100));
        anim.add_frame(Frame::new(canvas_4x3(), 250));
        let file = SpriteFile::from_animation("walk", &anim, "Default 16");
        assert_eq!(file.frame_files, vec!["walk_frame0.png", "walk_frame1.png"]);
        assert_eq!(file.frame_durations_ms, vec![100, 250]);
        assert_eq!(file.width, 4);
        let back = SpriteFile::from_json(&file.to_json().unwrap()).unwrap();
        assert_eq!(back.frame_durations_ms, vec![100, 250]);
    }
}
