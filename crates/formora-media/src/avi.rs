//! Clean-room pure safe-Rust RIFF `AVI ` muxer and demuxer.
//!
//! Supports `MJPG` (Baseline DCT JPEG) and `MPNG` (lossless PNG) video streams plus
//! optional uncompressed PCM `s16le` audio (`WAVEFORMATEX` format tag `0x0001`).
//! Enforces `< 2 GiB` output size (`video.too_large`) and strictly bounds-checks all
//! chunk sizes on read (`video.corrupt`, never allocates from unchecked chunk lengths).
use crate::jpeg::{decode_jpeg_rgb8, encode_jpeg_rgb8};
use formora_audio::wav::SoundBuffer;
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use png::{ColorType, Decoder, Encoder};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::io::Cursor;

/// Maximum AVI container size (strictly less than 2 GiB).
pub const MAX_AVI_BYTES: u64 = 2_147_483_648;
/// AVIF_HASINDEX header flag.
const AVIF_HASINDEX: u32 = 0x0000_0010;
/// AVIIF_KEYFRAME index entry flag.
const AVIIF_KEYFRAME: u32 = 0x0000_0010;

/// Supported AVI video codecs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    #[default]
    Mjpeg,
    Png,
}

impl VideoCodec {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mjpeg => "mjpeg",
            Self::Png => "png",
        }
    }

    pub const fn fourcc(self) -> [u8; 4] {
        match self {
            Self::Mjpeg => *b"MJPG",
            Self::Png => *b"MPNG",
        }
    }

    pub fn from_fourcc(fourcc: [u8; 4]) -> Result<Self> {
        match &fourcc {
            b"MJPG" | b"mjpg" => Ok(Self::Mjpeg),
            b"MPNG" | b"mpng" | b"PNG " => Ok(Self::Png),
            _ => Err(Error::new(
                Code::VideoUnsupportedCodec,
                "",
                format!(
                    "unsupported AVI video codec {:?}",
                    String::from_utf8_lossy(&fourcc)
                ),
            )
            .hint("use mjpeg or png")),
        }
    }
}

/// Decoded video metadata returned by `video.probe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct VideoProbe {
    pub container: String,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub frames: u64,
    pub fps_num: u64,
    pub fps_den: u64,
    pub duration: f64,
    pub has_audio: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples: Option<u64>,
}

/// Parsed audio payload extracted from an AVI file.
#[derive(Debug, Clone)]
pub struct ExtractedAudio {
    pub sample_rate: u32,
    pub channels: u16,
    pub pcm_s16le: Vec<u8>,
}

/// Result of demuxing an AVI container.
#[derive(Debug, Clone)]
pub struct DemuxedAvi {
    pub probe: VideoProbe,
    pub video_chunks: Vec<Vec<u8>>,
    pub audio: Option<ExtractedAudio>,
}

fn corrupt(message: impl Into<String>) -> Error {
    Error::new(Code::VideoCorrupt, "", message)
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Result<u16> {
    let s = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| corrupt("truncated AVI u16"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32> {
    let s = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| corrupt("truncated AVI u32"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn push_chunk(out: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(id);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
}

fn make_list(list_type: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + body.len());
    out.extend_from_slice(b"LIST");
    out.extend_from_slice(&((4 + body.len()) as u32).to_le_bytes());
    out.extend_from_slice(list_type);
    out.extend_from_slice(body);
    out
}

/// Converts a [`SoundBuffer`] into interleaved PCM `s16le` bytes.
pub fn sound_buffer_to_pcm_s16le(buf: &SoundBuffer) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.samples.len() * 2);
    for &sample in &buf.samples {
        let s = if sample.is_finite() { sample } else { 0.0 };
        let pcm = libm::round(f64::from(s).clamp(-1.0, 1.0) * 32_767.0) as i16;
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    out
}

/// Wraps raw PCM `s16le` bytes into a standard canonical RIFF/WAVE file.
pub fn encode_pcm_s16le_wav(sample_rate: u32, channels: u16, pcm_s16le: &[u8]) -> Result<Vec<u8>> {
    let block_align = channels
        .checked_mul(2)
        .ok_or_else(|| corrupt("WAV block_align overflow"))?;
    let byte_rate = sample_rate
        .checked_mul(u32::from(block_align))
        .ok_or_else(|| corrupt("WAV byte_rate overflow"))?;
    let data_len = u32::try_from(pcm_s16le.len())
        .map_err(|_| Error::new(Code::VideoTooLarge, "", "extracted WAV exceeds 4 GiB"))?;
    let riff_size = 36u32
        .checked_add(data_len)
        .ok_or_else(|| Error::new(Code::VideoTooLarge, "", "extracted WAV exceeds 4 GiB"))?;
    let mut out = Vec::with_capacity(44 + pcm_s16le.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm_s16le);
    Ok(out)
}

/// Encodes RGB8 bytes into lossless 8-bit RGB PNG bytes.
pub fn encode_png_rgb8(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = Encoder::new(&mut out, width, height);
        encoder.set_color(ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| corrupt(format!("PNG header encode failed: {e}")))?;
        writer
            .write_image_data(rgb)
            .map_err(|e| corrupt(format!("PNG data encode failed: {e}")))?;
    }
    Ok(out)
}

/// Decodes PNG bytes into `(width, height, rgb8)` without panicking.
pub fn decode_png_rgb8(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let decoder = Decoder::new(Cursor::new(bytes));
    let mut reader = decoder
        .read_info()
        .map_err(|e| corrupt(format!("invalid PNG frame: {e}")))?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| corrupt("PNG frame size overflows"))?;
    if buf_size > 256 * 1024 * 1024 {
        return Err(corrupt("PNG frame exceeds 256 MiB decoded limit"));
    }
    let mut buf = vec![0u8; buf_size];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| corrupt(format!("PNG decode failed: {e}")))?;
    let raw = &buf[..info.buffer_size()];
    let rgb = match info.color_type {
        ColorType::Rgb => raw.to_vec(),
        ColorType::Rgba => raw
            .chunks_exact(4)
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect(),
        ColorType::Grayscale => raw.iter().flat_map(|&g| [g, g, g]).collect(),
        ColorType::GrayscaleAlpha => raw
            .chunks_exact(2)
            .flat_map(|p| [p[0], p[0], p[0]])
            .collect(),
        ColorType::Indexed => {
            return Err(corrupt("indexed PNG frame is not supported"));
        }
    };
    Ok((info.width, info.height, rgb))
}

/// Encodes one raw RGB8 frame using the requested [`VideoCodec`].
pub fn encode_video_frame(
    codec: VideoCodec,
    width: u32,
    height: u32,
    rgb: &[u8],
    quality: u8,
) -> Result<Vec<u8>> {
    match codec {
        VideoCodec::Mjpeg => encode_jpeg_rgb8(width, height, rgb, quality),
        VideoCodec::Png => encode_png_rgb8(width, height, rgb),
    }
}

/// Decodes one video chunk using `codec` into `(width, height, rgb8)`.
pub fn decode_video_frame(codec: VideoCodec, payload: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    match codec {
        VideoCodec::Mjpeg => decode_jpeg_rgb8(payload),
        VideoCodec::Png => decode_png_rgb8(payload),
    }
}

fn check_avi_size(estimated_total: u64) -> Result<()> {
    if estimated_total >= MAX_AVI_BYTES {
        return Err(Error::new(
            Code::VideoTooLarge,
            "/output",
            format!(
                "AVI output size (~{estimated_total} bytes) exceeds 2 GiB limit ({MAX_AVI_BYTES} bytes)"
            ),
        )
        .hint("reduce resolution, frame count, or MJPEG quality"));
    }
    Ok(())
}

/// Muxes pre-encoded video frame chunks and optional PCM `s16le` audio into a RIFF `AVI ` file.
#[allow(clippy::too_many_arguments)]
pub fn mux_avi(
    width: u32,
    height: u32,
    fps_num: u64,
    fps_den: u64,
    codec: VideoCodec,
    quality: u8,
    video_chunks: &[Vec<u8>],
    audio: Option<&SoundBuffer>,
) -> Result<Vec<u8>> {
    if video_chunks.is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "",
            "cannot encode AVI with zero video frames",
        ));
    }
    if fps_num == 0 || fps_den == 0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/fps_num",
            "fps_num and fps_den must both be >= 1",
        ));
    }
    let fps_num_u32 = u32::try_from(fps_num).map_err(|_| {
        Error::new(
            Code::InputInvalid,
            "/fps_num",
            format!("fps_num {fps_num} exceeds AVI 32-bit header limit"),
        )
    })?;
    let fps_den_u32 = u32::try_from(fps_den).map_err(|_| {
        Error::new(
            Code::InputInvalid,
            "/fps_den",
            format!("fps_den {fps_den} exceeds AVI 32-bit header limit"),
        )
    })?;

    let pcm_bytes = audio.map(sound_buffer_to_pcm_s16le);
    let audio_bytes_len = pcm_bytes.as_ref().map_or(0u64, |b| b.len() as u64);
    let video_bytes_len: u64 = video_chunks
        .iter()
        .map(|c| 8u64 + c.len() as u64 + (c.len() % 2) as u64)
        .sum();
    let idx_bytes: u64 = (video_chunks.len() as u64
        + if audio.is_some() {
            video_chunks.len() as u64
        } else {
            0
        })
        * 16
        + 8;
    let estimated_total = 4096u64
        .saturating_add(video_bytes_len)
        .saturating_add(audio_bytes_len)
        .saturating_add(video_chunks.len() as u64 * 10)
        .saturating_add(idx_bytes);
    check_avi_size(estimated_total)?;

    let frame_count = video_chunks.len() as u32;
    let max_video_chunk = video_chunks
        .iter()
        .map(|c| c.len() as u32)
        .max()
        .unwrap_or(0);
    let us_per_frame = ((u128::from(fps_den) * 1_000_000u128) / u128::from(fps_num))
        .min(u128::from(u32::MAX)) as u32;
    let streams: u32 = if audio.is_some() { 2 } else { 1 };
    let max_bytes_per_sec = ((u128::from(max_video_chunk) * u128::from(fps_num))
        / u128::from(fps_den))
    .min(u128::from(u32::MAX)) as u32;

    // avih (56 bytes)
    let mut avih = Vec::with_capacity(56);
    avih.extend_from_slice(&us_per_frame.to_le_bytes()); // dwMicroSecPerFrame
    avih.extend_from_slice(&max_bytes_per_sec.to_le_bytes()); // dwMaxBytesPerSec
    avih.extend_from_slice(&0u32.to_le_bytes()); // dwPaddingGranularity
    avih.extend_from_slice(&AVIF_HASINDEX.to_le_bytes()); // dwFlags
    avih.extend_from_slice(&frame_count.to_le_bytes()); // dwTotalFrames
    avih.extend_from_slice(&0u32.to_le_bytes()); // dwInitialFrames
    avih.extend_from_slice(&streams.to_le_bytes()); // dwStreams
    avih.extend_from_slice(&max_video_chunk.to_le_bytes()); // dwSuggestedBufferSize
    avih.extend_from_slice(&width.to_le_bytes()); // dwWidth
    avih.extend_from_slice(&height.to_le_bytes()); // dwHeight
    avih.extend_from_slice(&[0u8; 16]); // dwReserved[4]

    // Video strh (56 bytes)
    let mut v_strh = Vec::with_capacity(56);
    v_strh.extend_from_slice(b"vids");
    v_strh.extend_from_slice(&codec.fourcc());
    v_strh.extend_from_slice(&0u32.to_le_bytes()); // dwFlags
    v_strh.extend_from_slice(&0u16.to_le_bytes()); // wPriority
    v_strh.extend_from_slice(&0u16.to_le_bytes()); // wLanguage
    v_strh.extend_from_slice(&0u32.to_le_bytes()); // dwInitialFrames
    v_strh.extend_from_slice(&fps_den_u32.to_le_bytes()); // dwScale
    v_strh.extend_from_slice(&fps_num_u32.to_le_bytes()); // dwRate
    v_strh.extend_from_slice(&0u32.to_le_bytes()); // dwStart
    v_strh.extend_from_slice(&frame_count.to_le_bytes()); // dwLength
    v_strh.extend_from_slice(&max_video_chunk.to_le_bytes()); // dwSuggestedBufferSize
    let dw_quality = u32::from(quality.clamp(1, 100)) * 100;
    v_strh.extend_from_slice(&dw_quality.to_le_bytes()); // dwQuality
    v_strh.extend_from_slice(&0u32.to_le_bytes()); // dwSampleSize
    v_strh.extend_from_slice(&0i16.to_le_bytes()); // rcFrame.left
    v_strh.extend_from_slice(&0i16.to_le_bytes()); // rcFrame.top
    v_strh.extend_from_slice(&(width as i16).to_le_bytes()); // rcFrame.right
    v_strh.extend_from_slice(&(height as i16).to_le_bytes()); // rcFrame.bottom

    // Video strf (BITMAPINFOHEADER, 40 bytes)
    let mut v_strf = Vec::with_capacity(40);
    v_strf.extend_from_slice(&40u32.to_le_bytes()); // biSize
    v_strf.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
    v_strf.extend_from_slice(&(height as i32).to_le_bytes()); // biHeight
    v_strf.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    v_strf.extend_from_slice(&24u16.to_le_bytes()); // biBitCount
    v_strf.extend_from_slice(&codec.fourcc()); // biCompression
    v_strf.extend_from_slice(&max_video_chunk.to_le_bytes()); // biSizeImage
    v_strf.extend_from_slice(&[0u8; 16]); // XPels, YPels, ClrUsed, ClrImportant

    let mut v_strl_body = Vec::new();
    push_chunk(&mut v_strl_body, b"strh", &v_strh);
    push_chunk(&mut v_strl_body, b"strf", &v_strf);

    let mut hdrl_body = Vec::new();
    push_chunk(&mut hdrl_body, b"avih", &avih);
    hdrl_body.extend_from_slice(&make_list(b"strl", &v_strl_body));

    if let Some(buf) = audio {
        let block_align = buf.channels.saturating_mul(2);
        let byte_rate = buf.sample_rate.saturating_mul(u32::from(block_align));
        let total_samples = buf.frames as u32;
        let mut a_strh = Vec::with_capacity(56);
        a_strh.extend_from_slice(b"auds");
        a_strh.extend_from_slice(&0u32.to_le_bytes()); // fccHandler
        a_strh.extend_from_slice(&0u32.to_le_bytes()); // dwFlags
        a_strh.extend_from_slice(&0u16.to_le_bytes()); // wPriority
        a_strh.extend_from_slice(&0u16.to_le_bytes()); // wLanguage
        a_strh.extend_from_slice(&0u32.to_le_bytes()); // dwInitialFrames
        a_strh.extend_from_slice(&1u32.to_le_bytes()); // dwScale
        a_strh.extend_from_slice(&buf.sample_rate.to_le_bytes()); // dwRate
        a_strh.extend_from_slice(&0u32.to_le_bytes()); // dwStart
        a_strh.extend_from_slice(&total_samples.to_le_bytes()); // dwLength (samples per channel)
        a_strh.extend_from_slice(&byte_rate.to_le_bytes()); // dwSuggestedBufferSize
        a_strh.extend_from_slice(&0u32.to_le_bytes()); // dwQuality
        a_strh.extend_from_slice(&u32::from(block_align).to_le_bytes()); // dwSampleSize
        a_strh.extend_from_slice(&[0u8; 8]); // rcFrame

        // Audio strf (WAVEFORMATEX, 18 bytes)
        let mut a_strf = Vec::with_capacity(18);
        a_strf.extend_from_slice(&1u16.to_le_bytes()); // wFormatTag = PCM
        a_strf.extend_from_slice(&buf.channels.to_le_bytes()); // nChannels
        a_strf.extend_from_slice(&buf.sample_rate.to_le_bytes()); // nSamplesPerSec
        a_strf.extend_from_slice(&byte_rate.to_le_bytes()); // nAvgBytesPerSec
        a_strf.extend_from_slice(&block_align.to_le_bytes()); // nBlockAlign
        a_strf.extend_from_slice(&16u16.to_le_bytes()); // wBitsPerSample
        a_strf.extend_from_slice(&0u16.to_le_bytes()); // cbSize

        let mut a_strl_body = Vec::new();
        push_chunk(&mut a_strl_body, b"strh", &a_strh);
        push_chunk(&mut a_strl_body, b"strf", &a_strf);
        hdrl_body.extend_from_slice(&make_list(b"strl", &a_strl_body));
    }

    // Build `movi` body and `idx1` entries simultaneously.
    let mut movi_body = Vec::new();
    let mut idx1 = Vec::new();
    let total_audio_frames = audio.map_or(0usize, |b| b.frames);
    let block_align = audio.map_or(0usize, |b| usize::from(b.channels) * 2);
    let n_vframes = video_chunks.len();

    for (i, frame) in video_chunks.iter().enumerate() {
        let offset = (4 + movi_body.len()) as u32;
        push_chunk(&mut movi_body, b"00dc", frame);
        idx1.extend_from_slice(b"00dc");
        idx1.extend_from_slice(&AVIIF_KEYFRAME.to_le_bytes());
        idx1.extend_from_slice(&offset.to_le_bytes());
        idx1.extend_from_slice(&(frame.len() as u32).to_le_bytes());

        if let Some(pcm) = &pcm_bytes {
            let s0 = (i * total_audio_frames) / n_vframes;
            let s1 = ((i + 1) * total_audio_frames) / n_vframes;
            if s1 > s0 {
                let slice = &pcm[s0 * block_align..s1 * block_align];
                let a_offset = (4 + movi_body.len()) as u32;
                push_chunk(&mut movi_body, b"01wb", slice);
                idx1.extend_from_slice(b"01wb");
                idx1.extend_from_slice(&AVIIF_KEYFRAME.to_le_bytes());
                idx1.extend_from_slice(&a_offset.to_le_bytes());
                idx1.extend_from_slice(&(slice.len() as u32).to_le_bytes());
            }
        }
    }

    let hdrl = make_list(b"hdrl", &hdrl_body);
    let movi = make_list(b"movi", &movi_body);
    let total_body = 4u64 + hdrl.len() as u64 + movi.len() as u64 + 8 + idx1.len() as u64;
    let total_size = 8u64.saturating_add(total_body);
    if total_size >= MAX_AVI_BYTES {
        return Err(Error::new(
            Code::VideoTooLarge,
            "/output",
            format!("AVI output size ({total_size} bytes) exceeds 2 GiB limit"),
        ));
    }

    let mut out = Vec::with_capacity(total_size as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(total_body as u32).to_le_bytes());
    out.extend_from_slice(b"AVI ");
    out.extend_from_slice(&hdrl);
    out.extend_from_slice(&movi);
    push_chunk(&mut out, b"idx1", &idx1);
    Ok(out)
}

/// Probes an AVI file header/stream metadata without decoding frame pixels.
pub fn probe_avi(bytes: &[u8]) -> Result<VideoProbe> {
    let demux = parse_avi_internal(bytes, false)?;
    Ok(demux.probe)
}

/// Demuxes all video chunks and optional PCM `s16le` audio from an AVI buffer.
pub fn demux_avi(bytes: &[u8]) -> Result<DemuxedAvi> {
    parse_avi_internal(bytes, true)
}

fn parse_avi_internal(bytes: &[u8], keep_payloads: bool) -> Result<DemuxedAvi> {
    if bytes.len() < 12 {
        return Err(corrupt("AVI file is truncated (shorter than 12 bytes)"));
    }
    if &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"AVI " {
        return Err(corrupt("file is not a valid RIFF AVI container"));
    }
    let riff_size = u64::from(read_u32_le(bytes, 4)?);
    let expected_end = 8u64.saturating_add(riff_size);
    if expected_end > bytes.len() as u64 {
        return Err(corrupt(format!(
            "AVI file is truncated: header declares {expected_end} bytes, got {}",
            bytes.len()
        )));
    }
    let limit = expected_end as usize;

    let mut width = 0u32;
    let mut height = 0u32;
    let mut header_frames = 0u64;
    let mut codec: Option<VideoCodec> = None;
    let mut fps_num = 24u64;
    let mut fps_den = 1u64;
    let mut has_audio = false;
    let mut sample_rate: Option<u32> = None;
    let mut channels: Option<u16> = None;
    let mut header_audio_samples: Option<u64> = None;
    let mut block_align = 0u16;
    let mut video_chunks = Vec::new();
    let mut video_count = 0u64;
    let mut audio_pcm = Vec::new();
    let mut audio_bytes = 0u64;
    let mut saw_hdrl = false;
    let mut saw_movi = false;

    let mut pos = 12usize;
    while pos < limit {
        if limit - pos < 8 {
            return Err(corrupt("truncated AVI chunk header"));
        }
        let cid = &bytes[pos..pos + 4];
        let csize = read_u32_le(bytes, pos + 4)? as usize;
        pos += 8;
        let cend = pos
            .checked_add(csize)
            .ok_or_else(|| corrupt("AVI chunk size overflow"))?;
        if cend > limit {
            return Err(corrupt(format!(
                "AVI chunk {:?} exceeds container size ({cend} > {limit})",
                String::from_utf8_lossy(cid)
            )));
        }
        let chunk = &bytes[pos..cend];
        if cid == b"LIST" {
            if chunk.len() < 4 {
                return Err(corrupt("truncated AVI LIST chunk"));
            }
            let ltype = &chunk[0..4];
            let lbody = &chunk[4..];
            if ltype == b"hdrl" {
                saw_hdrl = true;
                parse_hdrl(
                    lbody,
                    &mut width,
                    &mut height,
                    &mut header_frames,
                    &mut codec,
                    &mut fps_num,
                    &mut fps_den,
                    &mut has_audio,
                    &mut sample_rate,
                    &mut channels,
                    &mut header_audio_samples,
                    &mut block_align,
                )?;
            } else if ltype == b"movi" {
                saw_movi = true;
                let mut mpos = 0usize;
                while mpos < lbody.len() {
                    if lbody.len() - mpos < 8 {
                        return Err(corrupt("truncated AVI movi subchunk header"));
                    }
                    let mid = &lbody[mpos..mpos + 4];
                    let msize = read_u32_le(lbody, mpos + 4)? as usize;
                    mpos += 8;
                    let mend = mpos
                        .checked_add(msize)
                        .ok_or_else(|| corrupt("AVI movi subchunk size overflow"))?;
                    if mend > lbody.len() {
                        return Err(corrupt("truncated AVI movi subchunk payload"));
                    }
                    let mdata = &lbody[mpos..mend];
                    if mid == b"00dc" || mid == b"00db" {
                        video_count += 1;
                        if keep_payloads {
                            video_chunks.push(mdata.to_vec());
                        }
                    } else if mid == b"01wb" {
                        audio_bytes += mdata.len() as u64;
                        if keep_payloads {
                            audio_pcm.extend_from_slice(mdata);
                        }
                    }
                    mpos = mend;
                    if msize % 2 == 1 && mpos < lbody.len() {
                        mpos += 1;
                    }
                }
            }
        }
        pos = cend;
        if csize % 2 == 1 && pos < limit {
            pos += 1;
        }
    }

    if !saw_hdrl || !saw_movi {
        return Err(corrupt("AVI file is missing required hdrl or movi LIST"));
    }
    let Some(codec) = codec else {
        return Err(corrupt("AVI file has no valid video stream"));
    };
    if width == 0 || height == 0 {
        return Err(corrupt("AVI video stream has zero dimensions"));
    }
    let frames = if video_count > 0 {
        video_count
    } else {
        header_frames
    };
    let duration = if fps_num > 0 {
        (frames as f64) * (fps_den as f64) / (fps_num as f64)
    } else {
        0.0
    };
    let samples = if has_audio {
        let ba = u64::from(block_align);
        if ba > 0 && audio_bytes > 0 {
            Some(audio_bytes / ba)
        } else {
            header_audio_samples
        }
    } else {
        None
    };

    let audio = if has_audio && keep_payloads {
        Some(ExtractedAudio {
            sample_rate: sample_rate.unwrap_or(48_000),
            channels: channels.unwrap_or(1),
            pcm_s16le: audio_pcm,
        })
    } else {
        None
    };

    Ok(DemuxedAvi {
        probe: VideoProbe {
            container: "avi".into(),
            codec: codec.as_str().into(),
            width,
            height,
            frames,
            fps_num,
            fps_den,
            duration,
            has_audio,
            sample_rate: has_audio.then_some(sample_rate).flatten(),
            channels: has_audio.then_some(channels).flatten(),
            samples,
        },
        video_chunks,
        audio,
    })
}

#[allow(clippy::too_many_arguments)]
fn parse_hdrl(
    body: &[u8],
    width: &mut u32,
    height: &mut u32,
    header_frames: &mut u64,
    codec: &mut Option<VideoCodec>,
    fps_num: &mut u64,
    fps_den: &mut u64,
    has_audio: &mut bool,
    sample_rate: &mut Option<u32>,
    channels: &mut Option<u16>,
    header_audio_samples: &mut Option<u64>,
    block_align: &mut u16,
) -> Result<()> {
    let mut pos = 0usize;
    while pos < body.len() {
        if body.len() - pos < 8 {
            return Err(corrupt("truncated AVI hdrl chunk"));
        }
        let cid = &body[pos..pos + 4];
        let csize = read_u32_le(body, pos + 4)? as usize;
        pos += 8;
        let cend = pos
            .checked_add(csize)
            .ok_or_else(|| corrupt("AVI hdrl chunk size overflow"))?;
        if cend > body.len() {
            return Err(corrupt("truncated AVI hdrl chunk payload"));
        }
        let chunk = &body[pos..cend];
        if cid == b"avih" {
            if chunk.len() < 40 {
                return Err(corrupt("truncated AVI avih header"));
            }
            *header_frames = u64::from(read_u32_le(chunk, 16)?);
            *width = read_u32_le(chunk, 32)?;
            *height = read_u32_le(chunk, 36)?;
        } else if cid == b"LIST" && chunk.len() >= 4 && &chunk[0..4] == b"strl" {
            parse_strl(
                &chunk[4..],
                codec,
                fps_num,
                fps_den,
                has_audio,
                sample_rate,
                channels,
                header_audio_samples,
                block_align,
            )?;
        }
        pos = cend;
        if csize % 2 == 1 && pos < body.len() {
            pos += 1;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_strl(
    body: &[u8],
    codec: &mut Option<VideoCodec>,
    fps_num: &mut u64,
    fps_den: &mut u64,
    has_audio: &mut bool,
    sample_rate: &mut Option<u32>,
    channels: &mut Option<u16>,
    header_audio_samples: &mut Option<u64>,
    block_align: &mut u16,
) -> Result<()> {
    let mut is_video = false;
    let mut is_audio = false;
    let mut pos = 0usize;
    while pos < body.len() {
        if body.len() - pos < 8 {
            return Err(corrupt("truncated AVI strl chunk"));
        }
        let cid = &body[pos..pos + 4];
        let csize = read_u32_le(body, pos + 4)? as usize;
        pos += 8;
        let cend = pos
            .checked_add(csize)
            .ok_or_else(|| corrupt("AVI strl chunk size overflow"))?;
        if cend > body.len() {
            return Err(corrupt("truncated AVI strl chunk payload"));
        }
        let chunk = &body[pos..cend];
        if cid == b"strh" {
            if chunk.len() < 48 {
                return Err(corrupt("truncated AVI strh header"));
            }
            let fcc_type = &chunk[0..4];
            if fcc_type == b"vids" {
                is_video = true;
                let handler = [chunk[4], chunk[5], chunk[6], chunk[7]];
                *codec = Some(VideoCodec::from_fourcc(handler)?);
                let scale = u64::from(read_u32_le(chunk, 20)?);
                let rate = u64::from(read_u32_le(chunk, 24)?);
                if scale > 0 && rate > 0 {
                    *fps_den = scale;
                    *fps_num = rate;
                }
            } else if fcc_type == b"auds" {
                is_audio = true;
                *has_audio = true;
                *header_audio_samples = Some(u64::from(read_u32_le(chunk, 32)?));
            }
        } else if cid == b"strf" {
            if is_video {
                if chunk.len() < 40 {
                    return Err(corrupt("truncated AVI video strf header"));
                }
                let comp = [chunk[16], chunk[17], chunk[18], chunk[19]];
                *codec = Some(VideoCodec::from_fourcc(comp)?);
            } else if is_audio {
                if chunk.len() < 16 {
                    return Err(corrupt("truncated AVI audio strf header"));
                }
                let format_tag = read_u16_le(chunk, 0)?;
                if format_tag != 1 {
                    return Err(corrupt(format!(
                        "unsupported AVI audio format tag {format_tag} (expected PCM 1)"
                    )));
                }
                *channels = Some(read_u16_le(chunk, 2)?);
                *sample_rate = Some(read_u32_le(chunk, 4)?);
                *block_align = read_u16_le(chunk, 12)?;
            }
        }
        pos = cend;
        if csize % 2 == 1 && pos < body.len() {
            pos += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avi_rejects_sizes_at_or_above_2gib() {
        assert!(check_avi_size(MAX_AVI_BYTES - 1).is_ok());
        assert_eq!(
            check_avi_size(MAX_AVI_BYTES).unwrap_err().code,
            Code::VideoTooLarge
        );
    }

    #[test]
    fn avi_rejects_corrupt_and_truncated_headers() {
        assert_eq!(probe_avi(b"").unwrap_err().code, Code::VideoCorrupt);
        assert_eq!(
            probe_avi(b"RIFF\xFF\xFF\xFF\xFFAVI ").unwrap_err().code,
            Code::VideoCorrupt
        );
        assert_eq!(
            probe_avi(b"NOTR\x04\x00\x00\x00AVI ").unwrap_err().code,
            Code::VideoCorrupt
        );
    }

    #[test]
    fn regression_347_mux_avi_rejects_fps_overflowing_u32() {
        let chunk = encode_png_rgb8(1, 1, &[0, 0, 0]).unwrap();
        let huge = u64::from(u32::MAX) + 1;
        let err = mux_avi(1, 1, huge, 1, VideoCodec::Png, 90, &[chunk], None).unwrap_err();
        assert_eq!(err.code, Code::InputInvalid);
    }
}
