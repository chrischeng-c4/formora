//! Pure safe-Rust RIFF/WAVE reader and writer supporting PCM16, PCM24, IEEE float32,
//! and WAVE_FORMAT_EXTENSIBLE (mono or stereo).
use formora_core::audio::{MAX_AUDIO_FILE_BYTES, MAX_AUDIO_SAMPLE_RATE, OUTPUT_CHANNELS};
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

const KSDATAFORMAT_SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Output WAV sample encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WavOutputFormat {
    #[default]
    Pcm16,
    Float32,
}

impl WavOutputFormat {
    pub fn bytes_per_sample(self) -> usize {
        match self {
            Self::Pcm16 => 2,
            Self::Float32 => 4,
        }
    }

    pub fn bytes_per_stereo_frame(self) -> usize {
        self.bytes_per_sample() * usize::from(OUTPUT_CHANNELS)
    }
}

/// Decoded linear audio buffer normalized to `[-1.0, 1.0]` full-scale.
#[derive(Debug, Clone)]
pub struct SoundBuffer {
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: usize,
    /// Interleaved samples (`frames * channels`).
    pub samples: Vec<f32>,
}

impl SoundBuffer {
    /// Returns the sample at `(frame, channel)` as `f64` (0.0 if out of range).
    pub fn sample(&self, frame: usize, channel: usize) -> f64 {
        let ch = usize::from(self.channels);
        if frame >= self.frames || channel >= ch {
            return 0.0;
        }
        self.samples
            .get(frame * ch + channel)
            .map_or(0.0, |s| f64::from(*s))
    }

    /// Returns a mono downmix sample at `frame` as `f64`.
    pub fn mono_sample(&self, frame: usize) -> f64 {
        if frame >= self.frames {
            return 0.0;
        }
        if self.channels == 1 {
            self.samples.get(frame).map_or(0.0, |s| f64::from(*s))
        } else {
            let l = self.sample(frame, 0);
            let r = self.sample(frame, 1);
            0.5 * (l + r)
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum SampleEncoding {
    Pcm16,
    Pcm24,
    Float32,
}

#[derive(Debug, Clone, Copy)]
struct WavFormat {
    encoding: SampleEncoding,
    channels: u16,
    sample_rate: u32,
    block_align: usize,
}

/// Reads and validates a WAV file from disk, returning `(buffer, raw_bytes)`.
/// Enforces `MAX_AUDIO_FILE_BYTES` via metadata before reading/allocating.
pub fn read_wav_file_with_bytes(path: &Path, json_path: &str) -> Result<(SoundBuffer, Vec<u8>)> {
    let file = std::fs::File::open(path).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            json_path,
            format!(
                "cannot open audio file {}: {e}",
                quoted(&path.to_string_lossy())
            ),
        )
    })?;
    let meta = file.metadata().map_err(|e| {
        Error::new(
            Code::InputInvalid,
            json_path,
            format!(
                "cannot stat audio file {}: {e}",
                quoted(&path.to_string_lossy())
            ),
        )
    })?;
    if meta.len() > MAX_AUDIO_FILE_BYTES {
        return Err(Error::new(
            Code::AudioTooLarge,
            json_path,
            format!(
                "audio file {} is {} bytes, exceeding limit of {MAX_AUDIO_FILE_BYTES} bytes (256 MiB)",
                quoted(&path.to_string_lossy()),
                meta.len()
            ),
        )
        .hint("trim or downsample the WAV file to 256 MiB or less"));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_AUDIO_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            Error::new(
                Code::InputInvalid,
                json_path,
                format!(
                    "cannot read audio file {}: {e}",
                    quoted(&path.to_string_lossy())
                ),
            )
        })?;
    if bytes.len() as u64 > MAX_AUDIO_FILE_BYTES {
        return Err(Error::new(
            Code::AudioTooLarge,
            json_path,
            format!("audio file exceeds limit of {MAX_AUDIO_FILE_BYTES} bytes (256 MiB)"),
        ));
    }
    let buf = decode_wav(&bytes, json_path)?;
    Ok((buf, bytes))
}

/// Reads and validates a WAV file from disk, enforcing `MAX_AUDIO_FILE_BYTES` before reading.
pub fn read_wav_file(path: &Path, json_path: &str) -> Result<SoundBuffer> {
    read_wav_file_with_bytes(path, json_path).map(|(buf, _)| buf)
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn parse_fmt_chunk(chunk: &[u8], json_path: &str) -> Result<WavFormat> {
    if chunk.len() < 16 {
        return Err(Error::new(
            Code::AudioTruncated,
            json_path,
            format!(
                "WAV fmt chunk is truncated ({} bytes, need at least 16)",
                chunk.len()
            ),
        ));
    }
    let audio_format = read_u16_le(chunk, 0).unwrap_or(0);
    let channels = read_u16_le(chunk, 2).unwrap_or(0);
    let sample_rate = read_u32_le(chunk, 4).unwrap_or(0);
    let block_align = usize::from(read_u16_le(chunk, 12).unwrap_or(0));
    let bits_per_sample = read_u16_le(chunk, 14).unwrap_or(0);

    if !matches!(channels, 1 | 2) {
        return Err(Error::new(
            Code::AudioUnsupportedFormat,
            json_path,
            format!("unsupported WAV channel count {channels}; expected 1 (mono) or 2 (stereo)"),
        ));
    }
    if !(1..=MAX_AUDIO_SAMPLE_RATE).contains(&sample_rate) {
        return Err(Error::new(
            Code::AudioUnsupportedFormat,
            json_path,
            format!(
                "unsupported WAV sample rate {sample_rate} Hz; expected 1..={MAX_AUDIO_SAMPLE_RATE}"
            ),
        ));
    }

    let encoding = match (audio_format, bits_per_sample) {
        (1, 16) => SampleEncoding::Pcm16,
        (1, 24) => SampleEncoding::Pcm24,
        (3, 32) => SampleEncoding::Float32,
        (0xFFFE, bits) => {
            let Some(subformat) = chunk.get(24..40) else {
                return Err(Error::new(
                    Code::AudioTruncated,
                    json_path,
                    "WAV extensible fmt chunk is truncated (need at least 40 bytes)",
                ));
            };
            if subformat == KSDATAFORMAT_SUBTYPE_PCM && bits == 16 {
                SampleEncoding::Pcm16
            } else if subformat == KSDATAFORMAT_SUBTYPE_PCM && bits == 24 {
                SampleEncoding::Pcm24
            } else if subformat == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
                SampleEncoding::Float32
            } else {
                return Err(Error::new(
                    Code::AudioUnsupportedFormat,
                    json_path,
                    format!(
                        "unsupported extensible WAV subformat with {bits}-bit samples; expected PCM16, PCM24, or IEEE float32"
                    ),
                ));
            }
        }
        (fmt, bits) => {
            return Err(Error::new(
                Code::AudioUnsupportedFormat,
                json_path,
                format!(
                    "unsupported WAV format tag {fmt} with {bits}-bit samples; expected PCM16, PCM24, or IEEE float32"
                ),
            ));
        }
    };

    let expected_align = usize::from(channels) * usize::from(bits_per_sample / 8);
    if expected_align == 0 || block_align != expected_align {
        return Err(Error::new(
            Code::AudioUnsupportedFormat,
            json_path,
            format!("invalid WAV block_align {block_align} (expected {expected_align})"),
        ));
    }

    Ok(WavFormat {
        encoding,
        channels,
        sample_rate,
        block_align,
    })
}

/// Decodes raw WAV bytes into a normalized [`SoundBuffer`].
pub fn decode_wav(bytes: &[u8], json_path: &str) -> Result<SoundBuffer> {
    if bytes.len() as u64 > MAX_AUDIO_FILE_BYTES {
        return Err(Error::new(
            Code::AudioTooLarge,
            json_path,
            format!("WAV payload exceeds limit of {MAX_AUDIO_FILE_BYTES} bytes (256 MiB)"),
        ));
    }
    if bytes.is_empty() {
        return Err(Error::new(
            Code::AudioTruncated,
            json_path,
            "WAV file is empty",
        ));
    }
    if bytes.len() >= 4 && &bytes[0..4] != b"RIFF" {
        return Err(Error::new(
            Code::AudioUnsupportedFormat,
            json_path,
            "file is not a RIFF/WAVE audio file",
        )
        .hint("convert the audio to uncompressed PCM16, PCM24, or float32 WAV"));
    }
    if bytes.len() < 12 {
        return Err(Error::new(
            Code::AudioTruncated,
            json_path,
            format!("WAV header is truncated ({} bytes, need 12)", bytes.len()),
        ));
    }
    if &bytes[8..12] != b"WAVE" {
        return Err(Error::new(
            Code::AudioUnsupportedFormat,
            json_path,
            "RIFF container is not WAVE",
        ));
    }

    let riff_size = read_u32_le(bytes, 4).unwrap_or(0) as u64;
    if riff_size < 4 {
        return Err(Error::new(
            Code::AudioTruncated,
            json_path,
            "WAV RIFF chunk size is smaller than 4 bytes",
        ));
    }
    let expected_end = 8u64.saturating_add(riff_size);
    if expected_end > bytes.len() as u64 {
        return Err(Error::new(
            Code::AudioTruncated,
            json_path,
            format!(
                "WAV file is truncated: header declares {expected_end} bytes, got {}",
                bytes.len()
            ),
        ));
    }
    let limit = expected_end as usize;

    let mut fmt: Option<WavFormat> = None;
    let mut data: Option<&[u8]> = None;
    let mut offset = 12usize;

    while offset < limit {
        if limit - offset < 8 {
            return Err(Error::new(
                Code::AudioTruncated,
                json_path,
                "WAV chunk header is truncated",
            ));
        }
        let id = &bytes[offset..offset + 4];
        let chunk_size = read_u32_le(bytes, offset + 4).unwrap_or(0) as usize;
        offset += 8;
        let Some(chunk_end) = offset.checked_add(chunk_size) else {
            return Err(Error::new(
                Code::AudioTruncated,
                json_path,
                "WAV chunk size overflows file length",
            ));
        };
        if chunk_end > limit {
            return Err(Error::new(
                Code::AudioTruncated,
                json_path,
                format!("WAV chunk exceeds declared size (ends at {chunk_end}, limit {limit})"),
            ));
        }
        let chunk = &bytes[offset..chunk_end];
        if id == b"fmt " {
            fmt = Some(parse_fmt_chunk(chunk, json_path)?);
        } else if id == b"data" {
            data = Some(chunk);
        }
        offset = chunk_end;
        if chunk_size % 2 == 1 && offset < limit {
            offset += 1;
        }
    }

    let Some(fmt) = fmt else {
        return Err(Error::new(
            Code::AudioTruncated,
            json_path,
            "WAV file is missing a fmt chunk",
        ));
    };
    let Some(data) = data else {
        return Err(Error::new(
            Code::AudioTruncated,
            json_path,
            "WAV file is missing a data chunk",
        ));
    };
    if data.len() % fmt.block_align != 0 {
        return Err(Error::new(
            Code::AudioTruncated,
            json_path,
            format!(
                "WAV data chunk length ({} bytes) is not a multiple of block_align ({})",
                data.len(),
                fmt.block_align
            ),
        ));
    }

    let frames = data.len() / fmt.block_align;
    let total_samples = frames
        .checked_mul(usize::from(fmt.channels))
        .ok_or_else(|| Error::new(Code::AudioTooLarge, json_path, "WAV sample count overflows"))?;
    let mut samples = Vec::with_capacity(total_samples);

    match fmt.encoding {
        SampleEncoding::Pcm16 => {
            for chunk in data.chunks_exact(2) {
                let raw = i16::from_le_bytes([chunk[0], chunk[1]]);
                samples.push(f32::from(raw) / 32_768.0);
            }
        }
        SampleEncoding::Pcm24 => {
            for chunk in data.chunks_exact(3) {
                let raw = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], 0]);
                // Sign-extend 24-bit two's complement value.
                let signed = if (raw & 0x0080_0000) != 0 {
                    raw | !0x00FF_FFFF
                } else {
                    raw
                };
                samples.push(((signed as f64) / 8_388_608.0) as f32);
            }
        }
        SampleEncoding::Float32 => {
            for chunk in data.chunks_exact(4) {
                let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                if !v.is_finite() {
                    return Err(Error::new(
                        Code::AudioUnsupportedFormat,
                        json_path,
                        "WAV float32 stream contains non-finite samples (NaN or Inf)",
                    ));
                }
                samples.push(v);
            }
        }
    }

    Ok(SoundBuffer {
        sample_rate: fmt.sample_rate,
        channels: fmt.channels,
        frames,
        samples,
    })
}

/// Encodes interleaved stereo `f64` frames to canonical WAV bytes and returns `(bytes, clipped_samples)`.
pub fn encode_wav_stereo(
    frames: &[[f64; 2]],
    sample_rate: u32,
    format: WavOutputFormat,
) -> Result<(Vec<u8>, u64)> {
    let bytes_per_frame = format.bytes_per_stereo_frame();
    let data_bytes_u64 = (frames.len() as u64).saturating_mul(bytes_per_frame as u64);
    let total_bytes_u64 = 44u64.saturating_add(data_bytes_u64);
    if total_bytes_u64 > MAX_AUDIO_FILE_BYTES || data_bytes_u64 > u64::from(u32::MAX - 36) {
        return Err(Error::new(
            Code::AudioTooLarge,
            "",
            format!(
                "rendered WAV output ({total_bytes_u64} bytes) exceeds limit of {MAX_AUDIO_FILE_BYTES} bytes (256 MiB)"
            ),
        ));
    }
    let data_bytes = data_bytes_u64 as u32;
    let riff_size = 36 + data_bytes;
    let channels = OUTPUT_CHANNELS;
    let (audio_format, bits_per_sample): (u16, u16) = match format {
        WavOutputFormat::Pcm16 => (1, 16),
        WavOutputFormat::Float32 => (3, 32),
    };
    let block_align = bytes_per_frame as u16;
    let byte_rate = sample_rate.saturating_mul(u32::from(block_align));

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&audio_format.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());

    let mut clipped_samples = 0u64;
    match format {
        WavOutputFormat::Pcm16 => {
            for frame in frames {
                for &raw in frame {
                    let s = if raw.is_finite() { raw } else { 0.0 };
                    if !(-1.0..=1.0).contains(&s) {
                        clipped_samples += 1;
                    }
                    let clamped = s.clamp(-1.0, 1.0);
                    let pcm = libm::round(clamped * 32_767.0) as i16;
                    out.extend_from_slice(&pcm.to_le_bytes());
                }
            }
        }
        WavOutputFormat::Float32 => {
            for frame in frames {
                for &raw in frame {
                    let s = if raw.is_finite() { raw } else { 0.0 };
                    if !(-1.0..=1.0).contains(&s) {
                        clipped_samples += 1;
                    }
                    out.extend_from_slice(&(s as f32).to_le_bytes());
                }
            }
        }
    }
    Ok((out, clipped_samples))
}

/// Atomically writes `bytes` to `output`, refusing to overwrite unless `overwrite` is true.
pub fn write_file_atomic(output: &Path, bytes: &[u8], overwrite: bool) -> Result<()> {
    if output.exists() && !overwrite {
        return Err(Error::new(
            Code::IoOutputExists,
            "/output",
            format!(
                "output file {} already exists",
                quoted(&output.to_string_lossy())
            ),
        )
        .hint("pass overwrite: true to replace the existing file"));
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                Error::new(
                    Code::InputInvalid,
                    "/output",
                    format!(
                        "cannot create output directory {}: {e}",
                        quoted(&parent.to_string_lossy())
                    ),
                )
            })?;
        }
    }
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".formora-audio-{}-{seq}.tmp", std::process::id());
    let tmp_path = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(
            || std::path::PathBuf::from(&tmp_name),
            |p| p.join(&tmp_name),
        );
    let mut file = std::fs::File::create(&tmp_path).map_err(|e| {
        Error::new(
            Code::InputInvalid,
            "/output",
            format!("cannot create temporary output file: {e}"),
        )
    })?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            format!("cannot write output file: {e}"),
        ));
    }
    drop(file);
    std::fs::rename(&tmp_path, output).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        Error::new(
            Code::InputInvalid,
            "/output",
            format!("cannot finalize output file: {e}"),
        )
    })?;
    Ok(())
}

/// Synthesizes a deterministic mono PCM16 sine wave WAV file using `libm::sin`.
pub fn synth_sine_wav_pcm16(
    freq_hz: f64,
    duration_s: f64,
    sample_rate: u32,
    amplitude: f64,
) -> Vec<u8> {
    let frames = libm::round(duration_s.max(0.0) * f64::from(sample_rate)) as usize;
    let data_bytes = (frames * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    let amp = amplitude.clamp(0.0, 1.0);
    for i in 0..frames {
        let t = (i as f64) / f64::from(sample_rate);
        let sample = libm::sin(2.0 * PI * freq_hz * t) * amp;
        let pcm = libm::round(sample.clamp(-1.0, 1.0) * 32_767.0) as i16;
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    out
}
