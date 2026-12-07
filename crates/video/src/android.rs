//! Android video decoding via the NDK MediaCodec APIs (V9).
//!
//! `FfmpegCliDecoder` compiles into the APK but can never run there (no
//! ffmpeg on `PATH`). This module is the Android backend behind the same
//! [`VideoDecoder`](super::VideoDecoder) trait: an `AMediaExtractor`
//! demuxes the file, an `AMediaCodec` video decoder produces YUV420
//! frames, and [`yuv420_to_rgba`] converts them to the RGBA
//! [`VideoFrame`](super::VideoFrame) the rest of the engine consumes.
//!
//! # Status — honest
//!
//! * Code + `cargo check` for `aarch64-linux-android` (see below).
//! * Unit tests run on the host against [`ScriptedPipeline`], a scripted
//!   [`CodecPipeline`] that feeds synthetic YUV samples through the same
//!   decoder state machine (open / seek / EOS / frame order) and the
//!   same YUV→RGBA conversion the real pipeline uses.
//! * **Not verified on a phone.** No APK run, no real MediaCodec
//!   session, no real-device frame has ever flowed through this code.
//!   Do not claim Android video playback works until it does.
//! * The output colour format is read from the codec's output format
//!   when it changes; I420 (planar), NV12 (semi-planar) and
//!   YUV420Flexible (treated as planar with the reported stride) are
//!   converted. Any other format is a clean error, never a mis-decoded
//!   frame.
//!
//! # Checking the Android build
//!
//! ```sh
//! export PATH="$HOME/.cargo/bin:$PATH"
//! export NDK="$HOME/Android/Sdk/ndk/26.3.11579264"
//! export CC="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android21-clang"
//! export AR="$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-ar"
//! export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC"
//! CARGO_BUILD_JOBS=2 cargo check -p video --target aarch64-linux-android
//! ```

use super::{VideoDecoder, VideoError, VideoFrame};

#[cfg(target_os = "android")]
use std::time::Duration;

/// Colour formats [`yuv420_to_rgba`] converts. Values are the Android
/// `COLOR_Format*` constants.
pub const COLOR_FORMAT_YUV420_PLANAR: i32 = 19;
pub const COLOR_FORMAT_YUV420_SEMI_PLANAR: i32 = 21;
/// `COLOR_FormatYUV420Flexible` (0x7F420888): layout is planar with the
/// strides reported by the output format.
pub const COLOR_FORMAT_YUV420_FLEXIBLE: i32 = 0x7F42_0888;

/// One decoded video frame still in YUV420, as produced by a codec
/// pipeline. The decoder converts it to RGBA.
#[derive(Debug, Clone)]
pub struct DecodedSample {
    pub yuv: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub color_format: i32,
    /// Luma row stride in bytes (0 = `width`).
    pub stride: u32,
    /// Luma plane height in rows (0 = `height`).
    pub slice_height: u32,
    pub timestamp_secs: f32,
}

/// Stream information reported when a pipeline opens a file.
#[derive(Debug, Clone)]
pub struct VideoStreamInfo {
    pub width: u32,
    pub height: u32,
    pub duration_secs: f32,
    pub mime_type: String,
}

/// The platform side of [`MediaCodecDecoder`]: demux + decode one file,
/// yielding YUV samples in presentation order. The real implementation
/// ([`NdkPipeline`], Android only) drives `AMediaExtractor` +
/// `AMediaCodec`; tests use [`ScriptedPipeline`].
pub trait CodecPipeline {
    fn open(&mut self, path: &str) -> Result<VideoStreamInfo, VideoError>;
    /// Next decoded sample in presentation order, or `None` at
    /// end of stream. May block briefly while the codec works.
    fn decode_next(&mut self) -> Result<Option<DecodedSample>, VideoError>;
    fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError>;
    fn duration_secs(&self) -> f32;
    fn is_open(&self) -> bool;
    fn close(&mut self);
}

fn checked_yuv_frame_len(y_plane: usize, uv_plane: usize, interleaved: bool) -> Option<usize> {
    let chroma_len = if interleaved {
        uv_plane
    } else {
        uv_plane.checked_mul(2)?
    };
    y_plane.checked_add(chroma_len)
}

fn checked_rgba_len(width: u32, height: u32) -> Option<usize> {
    (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)
}

/// Convert a YUV420 frame (I420 planar, NV12 semi-planar, or flexible
/// treated as planar) to tightly packed RGBA, BT.601 limited range.
/// `stride`/`slice_height` of 0 mean `width`/`height`. Returns an error
/// for unknown colour formats or short buffers — never a mis-decoded
/// frame.
pub fn yuv420_to_rgba(
    yuv: &[u8],
    width: u32,
    height: u32,
    color_format: i32,
    stride: u32,
    slice_height: u32,
) -> Result<Vec<u8>, VideoError> {
    let invalid = |message: &str| VideoError::Decoder(format!("YUV420 conversion {message}"));
    if width == 0 || height == 0 {
        return Err(invalid("frame has zero width or height"));
    }
    if width % 2 != 0 || height % 2 != 0 {
        return Err(invalid("odd YUV420 dimensions are not supported"));
    }
    let stride = if stride == 0 { width } else { stride };
    let slice_height = if slice_height == 0 {
        height
    } else {
        slice_height
    };
    if stride < width || slice_height < height {
        return Err(invalid("stride/slice-height smaller than the frame"));
    }
    let y_plane = (stride as usize)
        .checked_mul(slice_height as usize)
        .ok_or_else(|| invalid("Y plane size overflows"))?;
    let uv_height = slice_height as usize / 2;
    // Chroma geometry differs by format. Planar YUV420 subsamples
    // chroma in both dimensions, so each of the U and V planes is
    // (stride/2) x (slice_height/2). NV12 interleaves U/V pairs in a
    // single plane with the full luma stride and half the height.
    let (uv_plane, uv_stride, interleaved) = match color_format {
        COLOR_FORMAT_YUV420_PLANAR | COLOR_FORMAT_YUV420_FLEXIBLE => {
            let uv_stride = stride as usize / 2;
            let plane = uv_stride
                .checked_mul(uv_height)
                .ok_or_else(|| invalid("chroma plane size overflows"))?;
            (plane, uv_stride, false)
        }
        COLOR_FORMAT_YUV420_SEMI_PLANAR => {
            let plane = (stride as usize)
                .checked_mul(uv_height)
                .ok_or_else(|| invalid("chroma plane size overflows"))?;
            (plane, stride as usize, true)
        }
        other => {
            return Err(invalid(&format!(
                "unsupported output colour format {other:#x}"
            )));
        }
    };
    let needed = checked_yuv_frame_len(y_plane, uv_plane, interleaved)
        .ok_or_else(|| invalid("frame size overflows"))?;
    if yuv.len() < needed {
        return Err(invalid(&format!(
            "short YUV buffer: {} bytes for a {}x{} frame",
            yuv.len(),
            width,
            height
        )));
    }
    let rgba_len =
        checked_rgba_len(width, height).ok_or_else(|| invalid("RGBA output size overflows"))?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(rgba_len)
        .map_err(|_| invalid("RGBA output allocation failed"))?;
    rgba.resize(rgba_len, 0);
    let u_plane = &yuv[y_plane..y_plane + uv_plane];
    let v_plane = if interleaved {
        &[][..]
    } else {
        let v_start = y_plane
            .checked_add(uv_plane)
            .ok_or_else(|| invalid("chroma offset overflows"))?;
        let v_end = v_start
            .checked_add(uv_plane)
            .ok_or_else(|| invalid("chroma offset overflows"))?;
        &yuv[v_start..v_end]
    };
    for row in 0..height as usize {
        for col in 0..width as usize {
            let y = yuv[row * stride as usize + col] as i32;
            let uv_row = row / 2;
            let uv_col = col / 2;
            let (u, v) = if interleaved {
                let offset = uv_row * uv_stride + uv_col * 2;
                (u_plane[offset] as i32, u_plane[offset + 1] as i32)
            } else {
                (
                    u_plane[uv_row * uv_stride + uv_col] as i32,
                    v_plane[uv_row * uv_stride + uv_col] as i32,
                )
            };
            // BT.601 limited-range, integer arithmetic.
            let c = y - 16;
            let d = u - 128;
            let e = v - 128;
            let r = (298 * c + 409 * e + 128) >> 8;
            let g = (298 * c - 100 * d - 208 * e + 128) >> 8;
            let b = (298 * c + 516 * d + 128) >> 8;
            let out = (row * width as usize + col) * 4;
            rgba[out] = r.clamp(0, 255) as u8;
            rgba[out + 1] = g.clamp(0, 255) as u8;
            rgba[out + 2] = b.clamp(0, 255) as u8;
            rgba[out + 3] = 255;
        }
    }
    Ok(rgba)
}

/// [`VideoDecoder`] over any [`CodecPipeline`]. On Android this is
/// `MediaCodecDecoder<NdkPipeline>`; on the host, tests drive it with
/// [`ScriptedPipeline`].
pub struct MediaCodecDecoder<P: CodecPipeline> {
    pipeline: P,
    info: Option<VideoStreamInfo>,
    pending_frame: Option<VideoFrame>,
}

impl<P: CodecPipeline> MediaCodecDecoder<P> {
    pub fn new(pipeline: P) -> Self {
        Self {
            pipeline,
            info: None,
            pending_frame: None,
        }
    }

    /// The stream the pipeline opened, if any.
    pub fn stream_info(&self) -> Option<&VideoStreamInfo> {
        self.info.as_ref()
    }
}

impl<P: CodecPipeline> VideoDecoder for MediaCodecDecoder<P> {
    fn open(&mut self, path: &str) -> Result<(), VideoError> {
        self.close();
        let info = self.pipeline.open(path)?;
        self.info = Some(info);
        Ok(())
    }

    fn next_frame(&mut self) -> Result<Option<VideoFrame>, VideoError> {
        if let Some(frame) = self.pending_frame.take() {
            return Ok(Some(frame));
        }
        let Some(sample) = self.pipeline.decode_next()? else {
            return Ok(None);
        };
        let rgba = yuv420_to_rgba(
            &sample.yuv,
            sample.width,
            sample.height,
            sample.color_format,
            sample.stride,
            sample.slice_height,
        )?;
        Ok(Some(VideoFrame {
            rgba,
            width: sample.width,
            height: sample.height,
            timestamp_secs: sample.timestamp_secs,
        }))
    }

    fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
        if !timestamp_secs.is_finite() {
            return Err(VideoError::Decoder(
                "seek timestamp must be finite".to_string(),
            ));
        }
        if self.info.is_none() {
            return Err(VideoError::Decoder(
                "MediaCodec decoder is not open".to_string(),
            ));
        }
        self.pending_frame = None;
        self.pipeline.seek(timestamp_secs)
    }

    fn close(&mut self) {
        self.pipeline.close();
        self.info = None;
        self.pending_frame = None;
    }

    fn duration_secs(&self) -> f32 {
        self.pipeline.duration_secs()
    }

    fn is_open(&self) -> bool {
        self.pipeline.is_open()
    }
}

/// A scripted [`CodecPipeline`] for host tests: yields caller-supplied
/// YUV samples in order, so the decoder state machine (open / seek /
/// EOS / frame order) and the YUV→RGBA conversion are exercised without
/// Android hardware.
#[cfg(test)]
#[derive(Debug, Default)]
pub struct ScriptedPipeline {
    samples: Vec<DecodedSample>,
    index: usize,
    duration_secs: f32,
    opened: bool,
}

#[cfg(test)]
impl ScriptedPipeline {
    pub fn with_samples(samples: Vec<DecodedSample>) -> Self {
        let duration = samples
            .last()
            .map(|sample| sample.timestamp_secs)
            .unwrap_or(0.0);
        Self {
            samples,
            index: 0,
            duration_secs: duration,
            opened: false,
        }
    }

    /// A solid-colour I420 frame: Y luma, U/V chroma for every pixel.
    pub fn solid_frame(
        width: u32,
        height: u32,
        y: u8,
        u: u8,
        v: u8,
        timestamp_secs: f32,
    ) -> DecodedSample {
        let pixels = width as usize * height as usize;
        let mut yuv = vec![y; pixels];
        yuv.extend(std::iter::repeat_n(u, pixels / 4));
        yuv.extend(std::iter::repeat_n(v, pixels / 4));
        DecodedSample {
            yuv,
            width,
            height,
            color_format: COLOR_FORMAT_YUV420_PLANAR,
            stride: width,
            slice_height: height,
            timestamp_secs,
        }
    }
}

#[cfg(test)]
impl CodecPipeline for ScriptedPipeline {
    fn open(&mut self, path: &str) -> Result<VideoStreamInfo, VideoError> {
        if path.is_empty() {
            return Err(VideoError::FileNotFound(path.to_string()));
        }
        self.index = 0;
        self.opened = true;
        let (width, height) = self
            .samples
            .first()
            .map(|sample| (sample.width, sample.height))
            .unwrap_or((0, 0));
        Ok(VideoStreamInfo {
            width,
            height,
            duration_secs: self.duration_secs,
            mime_type: "video/x-scripted".to_string(),
        })
    }

    fn decode_next(&mut self) -> Result<Option<DecodedSample>, VideoError> {
        if !self.opened {
            return Err(VideoError::Decoder(
                "scripted pipeline is not open".to_string(),
            ));
        }
        let sample = self.samples.get(self.index).cloned();
        if sample.is_some() {
            self.index += 1;
        }
        Ok(sample)
    }

    fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
        if !self.opened {
            return Err(VideoError::Decoder(
                "scripted pipeline is not open".to_string(),
            ));
        }
        self.index = self
            .samples
            .iter()
            .position(|sample| sample.timestamp_secs >= timestamp_secs)
            .unwrap_or(self.samples.len());
        Ok(())
    }

    fn duration_secs(&self) -> f32 {
        self.duration_secs
    }

    fn is_open(&self) -> bool {
        self.opened
    }

    fn close(&mut self) {
        self.opened = false;
        self.index = 0;
    }
}

/// The real Android pipeline: `AMediaExtractor` demux + `AMediaCodec`
/// decode. Android only — the `ndk` / `ndk-sys` media APIs do not exist
/// on other targets.
#[cfg(target_os = "android")]
pub struct NdkPipeline {
    extractor: *mut ndk_sys::AMediaExtractor,
    codec: Option<ndk::media::media_codec::MediaCodec>,
    mime_type: String,
    width: u32,
    height: u32,
    duration_secs: f32,
    /// Output format as last reported (defaults to the track format).
    output_width: u32,
    output_height: u32,
    output_color_format: i32,
    output_stride: u32,
    output_slice_height: u32,
    eos_input: bool,
    eos_output: bool,
    opened: bool,
}

#[cfg(target_os = "android")]
impl NdkPipeline {
    pub fn new() -> Self {
        Self {
            extractor: std::ptr::null_mut(),
            codec: None,
            mime_type: String::new(),
            width: 0,
            height: 0,
            duration_secs: 0.0,
            output_width: 0,
            output_height: 0,
            output_color_format: 0,
            output_stride: 0,
            output_slice_height: 0,
            eos_input: false,
            eos_output: false,
            opened: false,
        }
    }

    /// Refresh output dimensions/colour format from the codec's current
    /// output format (called on `OutputFormatChanged`).
    fn refresh_output_format(&mut self) {
        if let Some(codec) = self.codec.as_ref() {
            let format = codec.output_format();
            if let Some(width) = format.i32("width").filter(|value| *value > 0) {
                self.output_width = width as u32;
            }
            if let Some(height) = format.i32("height").filter(|value| *value > 0) {
                self.output_height = height as u32;
            }
            if let Some(color) = format.i32("color-format") {
                self.output_color_format = color;
            }
            if let Some(stride) = format.i32("stride").filter(|value| *value > 0) {
                self.output_stride = stride as u32;
            }
            if let Some(slice_height) = format
                .i32("slice-height")
                .filter(|value| *value > 0)
            {
                self.output_slice_height = slice_height as u32;
            }
        }
    }
}

#[cfg(target_os = "android")]
impl CodecPipeline for NdkPipeline {
    fn open(&mut self, path: &str) -> Result<VideoStreamInfo, VideoError> {
        self.close();
        let c_path = std::ffi::CString::new(path)
            .map_err(|_| VideoError::Decoder("video path contains a NUL byte".to_string()))?;
        let extractor = unsafe { ndk_sys::AMediaExtractor_new() };
        if extractor.is_null() {
            return Err(VideoError::Decoder(
                "AMediaExtractor_new returned NULL".to_string(),
            ));
        }
        self.extractor = extractor;
        let status = unsafe { ndk_sys::AMediaExtractor_setDataSource(extractor, c_path.as_ptr()) };
        if status != ndk_sys::media_status_t::AMEDIA_OK {
            return Err(VideoError::Decoder(format!(
                "AMediaExtractor could not open '{path}' (status {status:?})"
            )));
        }
        let track_count = unsafe { ndk_sys::AMediaExtractor_getTrackCount(extractor) };
        let mut video_track: Option<usize> = None;
        let mut info: Option<VideoStreamInfo> = None;
        for track in 0..track_count {
            let format_ptr = unsafe { ndk_sys::AMediaExtractor_getTrackFormat(extractor, track) };
            if format_ptr.is_null() {
                continue;
            }
            // `MediaFormat::from_ptr` takes ownership (deletes on drop).
            let mut format = unsafe { ndk::media::media_format::MediaFormat::from_ptr(
                std::ptr::NonNull::new(format_ptr).expect("track format was checked non-null"),
            ) };
            let Some(mime) = format.str("mime").map(str::to_string) else {
                continue;
            };
            if !mime.starts_with("video/") {
                continue;
            }
            let width = format.i32("width").unwrap_or(0).max(0) as u32;
            let height = format.i32("height").unwrap_or(0).max(0) as u32;
            let duration_us = format.i64("duration-us").unwrap_or(0).max(0);
            if width == 0 || height == 0 {
                return Err(VideoError::Decoder(
                    "video track has invalid dimensions".to_string(),
                ));
            }
            video_track = Some(track);
            info = Some(VideoStreamInfo {
                width,
                height,
                duration_secs: duration_us as f32 / 1_000_000.0,
                mime_type: mime,
            });
            break;
        }
        let Some(track) = video_track else {
            return Err(VideoError::Decoder(
                "file has no video track".to_string(),
            ));
        };
        let info = info.expect("video track found implies stream info");
        let status = unsafe { ndk_sys::AMediaExtractor_selectTrack(extractor, track) };
        if status != ndk_sys::media_status_t::AMEDIA_OK {
            return Err(VideoError::Decoder(format!(
                "AMediaExtractor could not select video track {track} (status {status:?})"
            )));
        }
        let Some(codec) =
            ndk::media::media_codec::MediaCodec::from_decoder_type(&info.mime_type)
        else {
            return Err(VideoError::Decoder(format!(
                "no MediaCodec decoder for '{}'",
                info.mime_type
            )));
        };
        // Configure with the track format (input format). The codec
        // reports its real output format (dimensions / colour format /
        // stride) via OutputFormatChanged before the first frame.
        let format_ptr = unsafe { ndk_sys::AMediaExtractor_getTrackFormat(extractor, track) };
        if format_ptr.is_null() {
            return Err(VideoError::Decoder(
                "could not read the video track format".to_string(),
            ));
        }
        let track_format = unsafe { ndk::media::media_format::MediaFormat::from_ptr(
            std::ptr::NonNull::new(format_ptr).expect("track format was checked non-null"),
        ) };
        codec
            .configure(
                &track_format,
                None,
                ndk::media::media_codec::MediaCodecDirection::Decoder,
            )
            .map_err(|error| VideoError::Decoder(format!("MediaCodec configure: {error}")))?;
        codec
            .start()
            .map_err(|error| VideoError::Decoder(format!("MediaCodec start: {error}")))?;
        self.mime_type = info.mime_type.clone();
        self.width = info.width;
        self.height = info.height;
        self.duration_secs = info.duration_secs;
        self.output_width = info.width;
        self.output_height = info.height;
        self.output_color_format = track_format.i32("color-format").unwrap_or(0);
        self.output_stride = 0;
        self.output_slice_height = 0;
        self.eos_input = false;
        self.eos_output = false;
        self.opened = true;
        self.codec = Some(codec);
        Ok(info)
    }

    fn decode_next(&mut self) -> Result<Option<DecodedSample>, VideoError> {
        if !self.opened {
            return Err(VideoError::Decoder(
                "MediaCodec pipeline is not open".to_string(),
            ));
        }
        if self.eos_output {
            return Ok(None);
        }
        // Pump: feed input, drain output, until a frame arrives, EOS is
        // reached, or the iteration cap trips (a decode that never
        // produces output is an error, not an infinite loop).
        for _ in 0..2000 {
            // Feed one input sample when the codec wants one.
            if !self.eos_input {
                if let Some(codec) = self.codec.as_ref() {
                    match codec.dequeue_input_buffer(Duration::from_millis(0)) {
                        Ok(ndk::media::media_codec::DequeuedInputBufferResult::Buffer(
                            mut input,
                        )) => {
                            // Recover the buffer index: the ndk wrapper
                            // queues by buffer, so use the buffer form.
                            let codec = self.codec.as_ref().expect("codec checked above");
                            let extractor = self.extractor;
                            if extractor.is_null() {
                                return Err(VideoError::Decoder(
                                    "MediaCodec extractor is not open".to_string(),
                                ));
                            }
                            let sample_size =
                                unsafe { ndk_sys::AMediaExtractor_getSampleSize(extractor) };
                            if sample_size < 0 {
                                codec
                                    .queue_input_buffer(
                                        input,
                                        0,
                                        0,
                                        0,
                                        ndk_sys::AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM,
                                    )
                                    .map_err(|error| {
                                        VideoError::Decoder(format!(
                                            "MediaCodec EOS queue: {error}"
                                        ))
                                    })?;
                                self.eos_input = true;
                            } else {
                                let buffer = input.buffer_mut();
                                if sample_size as usize > buffer.len() {
                                    return Err(VideoError::Decoder(format!(
                                        "MediaCodec input buffer too small for a {sample_size}-byte sample"
                                    )));
                                }
                                let read = unsafe {
                                    ndk_sys::AMediaExtractor_readSampleData(
                                        extractor,
                                        buffer.as_mut_ptr() as *mut u8,
                                        sample_size as usize,
                                    )
                                };
                                if read < 0 {
                                    codec
                                        .queue_input_buffer(
                                            input,
                                            0,
                                            0,
                                            0,
                                            ndk_sys::AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM,
                                        )
                                        .map_err(|error| {
                                            VideoError::Decoder(format!(
                                                "MediaCodec EOS queue: {error}"
                                            ))
                                        })?;
                                    self.eos_input = true;
                                } else {
                                    let flags = unsafe {
                                        ndk_sys::AMediaExtractor_getSampleFlags(extractor)
                                    };
                                    if flags
                                        & ndk_sys::AMEDIACODEC_BUFFER_FLAG_CODEC_CONFIG
                                        != 0
                                    {
                                        unsafe {
                                            ndk_sys::AMediaExtractor_advance(extractor)
                                        };
                                    } else {
                                        let pts_us = unsafe {
                                            ndk_sys::AMediaExtractor_getSampleTime(extractor)
                                        };
                                        codec
                                            .queue_input_buffer(
                                                input,
                                                0,
                                                read as usize,
                                                pts_us.max(0) as u64,
                                                0,
                                            )
                                            .map_err(|error| {
                                                VideoError::Decoder(format!(
                                                    "MediaCodec input queue: {error}"
                                                ))
                                            })?;
                                        unsafe {
                                            ndk_sys::AMediaExtractor_advance(extractor)
                                        };
                                    }
                                }
                            }
                        }
                        Ok(ndk::media::media_codec::DequeuedInputBufferResult::TryAgainLater) => {}
                        Err(error) => {
                            return Err(VideoError::Decoder(format!(
                                "MediaCodec dequeue input: {error}"
                            )));
                        }
                    }
                }
            }
            // Drain one output buffer.
            let Some(codec) = self.codec.as_ref() else {
                return Err(VideoError::Decoder(
                    "MediaCodec is not open".to_string(),
                ));
            };
            match codec.dequeue_output_buffer(Duration::from_millis(0)) {
                Ok(ndk::media::media_codec::DequeuedOutputBufferInfoResult::Buffer(output)) => {
                    let info = *output.info();
                    let bytes = if info.size() > 0 {
                        let buffer = output.buffer();
                        let start = info.offset().max(0) as usize;
                        let end = (start + info.size().max(0) as usize).min(buffer.len());
                        buffer[start..end].to_vec()
                    } else {
                        Vec::new()
                    };
                    let pts_secs = info.presentation_time_us() as f32 / 1_000_000.0;
                    let eos = info.flags() & ndk_sys::AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM != 0;
                    codec
                        .release_output_buffer(output, false)
                        .map_err(|error| {
                            VideoError::Decoder(format!("MediaCodec release output: {error}"))
                        })?;
                    if eos {
                        self.eos_output = true;
                        return Ok(None);
                    }
                    if bytes.is_empty() {
                        continue;
                    }
                    return Ok(Some(DecodedSample {
                        yuv: bytes,
                        width: self.output_width,
                        height: self.output_height,
                        color_format: self.output_color_format,
                        stride: self.output_stride,
                        slice_height: self.output_slice_height,
                        timestamp_secs: pts_secs,
                    }));
                }
                Ok(ndk::media::media_codec::DequeuedOutputBufferInfoResult::OutputFormatChanged) => {
                    self.refresh_output_format();
                }
                Ok(ndk::media::media_codec::DequeuedOutputBufferInfoResult::OutputBuffersChanged) => {
                    // Output buffer set changed; the next dequeue retries.
                }
                Ok(ndk::media::media_codec::DequeuedOutputBufferInfoResult::TryAgainLater) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => {
                    return Err(VideoError::Decoder(format!(
                        "MediaCodec dequeue output: {error}"
                    )));
                }
            }
        }
        Err(VideoError::Decoder(
            "MediaCodec produced no output frame in 2000 pump iterations".to_string(),
        ))
    }

    fn seek(&mut self, timestamp_secs: f32) -> Result<(), VideoError> {
        if !self.opened {
            return Err(VideoError::Decoder(
                "MediaCodec pipeline is not open".to_string(),
            ));
        }
        if self.extractor.is_null() {
            return Err(VideoError::Decoder(
                "MediaCodec extractor is not open".to_string(),
            ));
        }
        let time_us = (timestamp_secs.max(0.0) * 1_000_000.0) as i64;
        let status = unsafe {
            ndk_sys::AMediaExtractor_seekTo(
                self.extractor,
                time_us,
                ndk_sys::SeekMode::AMEDIAEXTRACTOR_SEEK_CLOSEST_SYNC,
            )
        };
        if status != ndk_sys::media_status_t::AMEDIA_OK {
            return Err(VideoError::Decoder(format!(
                "AMediaExtractor seek failed (status {status:?})"
            )));
        }
        if let Some(codec) = self.codec.as_ref() {
            codec
                .flush()
                .map_err(|error| VideoError::Decoder(format!("MediaCodec flush: {error}")))?;
        }
        self.eos_input = false;
        self.eos_output = false;
        Ok(())
    }

    fn duration_secs(&self) -> f32 {
        self.duration_secs
    }

    fn is_open(&self) -> bool {
        self.opened
    }

    fn close(&mut self) {
        if let Some(codec) = self.codec.take() {
            let _ = codec.stop();
            // `MediaCodec` deletes the native codec on drop.
        }
        if !self.extractor.is_null() {
            unsafe { ndk_sys::AMediaExtractor_delete(self.extractor) };
            self.extractor = std::ptr::null_mut();
        }
        self.opened = false;
        self.eos_input = false;
        self.eos_output = false;
    }
}

#[cfg(target_os = "android")]
impl Default for NdkPipeline {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "android")]
impl Drop for NdkPipeline {
    fn drop(&mut self) {
        self.close();
    }
}

/// The Android decoder type hosts construct: `MediaCodecDecoder` over
/// the NDK pipeline.
#[cfg(target_os = "android")]
pub type AndroidDecoder = MediaCodecDecoder<NdkPipeline>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yuv420_planar_white_and_black_convert_exactly() {
        // 2x2, Y=235 (white) / Y=16 (black), neutral chroma U=V=128.
        let white = yuv420_to_rgba(
            &ScriptedPipeline::solid_frame(2, 2, 235, 128, 128, 0.0).yuv,
            2,
            2,
            COLOR_FORMAT_YUV420_PLANAR,
            2,
            2,
        )
        .unwrap();
        assert_eq!(
            white,
            vec![255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255]
        );
        let black = yuv420_to_rgba(
            &ScriptedPipeline::solid_frame(2, 2, 16, 128, 128, 0.0).yuv,
            2,
            2,
            COLOR_FORMAT_YUV420_PLANAR,
            2,
            2,
        )
        .unwrap();
        assert_eq!(
            black,
            vec![0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255]
        );
    }

    #[test]
    fn yuv420_nv12_and_strided_planar_convert() {
        // NV12 2x2: Y plane, then interleaved U/V pairs.
        let nv12 = vec![
            235, 235, 235, 235, // Y
            128, 128, // U/V pair for the single 2x2 chroma sample
        ];
        let rgba = yuv420_to_rgba(&nv12, 2, 2, COLOR_FORMAT_YUV420_SEMI_PLANAR, 2, 2).unwrap();
        assert_eq!(rgba[0..4], [255, 255, 255, 255]);
        // Strided planar: stride 4, slice-height 4, 2x2 frame in the
        // corner. Chroma planes are subsampled in both dimensions:
        // (stride/2) x (slice-height/2) = 2x2 each, so the buffer is
        // 16 (Y) + 4 (U) + 4 (V) = 24 bytes.
        let mut strided = vec![0u8; 4 * 4 + 2 * 2 + 2 * 2];
        for row in 0..2 {
            for col in 0..2 {
                strided[row * 4 + col] = 235;
            }
        }
        for row in 0..1 {
            for col in 0..1 {
                strided[16 + row * 2 + col] = 128;
                strided[16 + 4 + row * 2 + col] = 128;
            }
        }
        let rgba = yuv420_to_rgba(&strided, 2, 2, COLOR_FORMAT_YUV420_PLANAR, 4, 4).unwrap();
        assert_eq!(rgba[0..4], [255, 255, 255, 255]);
    }

    #[test]
    fn yuv420_rejects_unknown_formats_and_short_buffers() {
        assert!(yuv420_to_rgba(&[0u8; 6], 2, 2, 0x99, 2, 2).is_err());
        assert!(yuv420_to_rgba(&[0u8; 3], 2, 2, COLOR_FORMAT_YUV420_PLANAR, 2, 2).is_err());
        assert!(yuv420_to_rgba(&[0u8; 6], 0, 2, COLOR_FORMAT_YUV420_PLANAR, 2, 2).is_err());
        assert!(yuv420_to_rgba(&[0u8; 6], 3, 2, COLOR_FORMAT_YUV420_PLANAR, 3, 2).is_err());
    }

    #[test]
    fn yuv420_rejects_size_overflow_before_allocation() {
        assert_eq!(checked_rgba_len(u32::MAX, u32::MAX), None);
        assert_eq!(checked_yuv_frame_len(0, usize::MAX, false), None);
        assert_eq!(checked_yuv_frame_len(usize::MAX, 1, false), None);
        assert!(matches!(
            yuv420_to_rgba(
                &[],
                u32::MAX - 1,
                u32::MAX - 1,
                COLOR_FORMAT_YUV420_PLANAR,
                0,
                0
            ),
            Err(VideoError::Decoder(_))
        ));
    }

    #[test]
    fn mediacodec_decoder_drives_a_scripted_pipeline_in_order() {
        let samples = vec![
            ScriptedPipeline::solid_frame(2, 2, 235, 128, 128, 0.0),
            ScriptedPipeline::solid_frame(2, 2, 16, 128, 128, 0.5),
            ScriptedPipeline::solid_frame(2, 2, 128, 128, 128, 1.0),
        ];
        let mut decoder = MediaCodecDecoder::new(ScriptedPipeline::with_samples(samples));
        decoder.open("cutscenes/intro.mp4").unwrap();
        assert!(decoder.is_open());
        assert!((decoder.duration_secs() - 1.0).abs() < 1e-6);
        let first = decoder.next_frame().unwrap().unwrap();
        assert_eq!(first.rgba[0], 255);
        assert_eq!(first.timestamp_secs, 0.0);
        let second = decoder.next_frame().unwrap().unwrap();
        assert_eq!(second.rgba[0], 0);
        assert_eq!(second.timestamp_secs, 0.5);
        decoder.seek(0.9).unwrap();
        let after_seek = decoder.next_frame().unwrap().unwrap();
        assert_eq!(after_seek.timestamp_secs, 1.0);
        assert!(decoder.next_frame().unwrap().is_none(), "end of stream");
        decoder.close();
        assert!(!decoder.is_open());
    }
}
