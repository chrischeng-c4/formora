//! Camera tracking: clip ingestion, Shi-Tomasi detection, pyramidal LK optical flow,
//! and deterministic SfM camera motion solver.
//! See `docs/tracking-masks.md`.
pub mod detect;
pub mod lk;
pub mod operations;
pub mod solve;

use crate::avi::{VideoCodec, decode_video_frame, demux_avi};
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::project::AssetId;
use formora_core::tracking_mask::{ClipSource, FrameImageFormat, MAX_MEDIA_DIM};
use formora_render::exr_io::{MAX_IMAGE_FILE_BYTES, decode_multilayer_exr};
use png::{ColorType, Decoder};
use std::io::Cursor;
use std::path::Path;

/// Upper bound on decoded PNG scratch buffer size (8192×8192 RGBA16 = 512 MiB).
pub const MAX_PNG_BUFFER_BYTES: usize = 512 * 1024 * 1024;

/// Normalized grayscale image (`0.0..=1.0`, row-major top-to-bottom).
#[derive(Debug, Clone)]
pub struct GrayImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<f64>,
}

impl GrayImage {
    pub fn new(width: u32, height: u32, data: Vec<f64>) -> Self {
        Self {
            width,
            height,
            data,
        }
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> f64 {
        self.data[y * self.width as usize + x]
    }

    #[inline]
    pub fn get_clamped(&self, x: isize, y: isize) -> f64 {
        let cx = x.clamp(0, self.width as isize - 1) as usize;
        let cy = y.clamp(0, self.height as isize - 1) as usize;
        self.data[cy * self.width as usize + cx]
    }

    /// Bilinear interpolation at floating-point pixel coordinates `(x, y)`.
    #[inline]
    pub fn sample_bilinear(&self, x: f64, y: f64) -> f64 {
        let max_x = f64::from(self.width.saturating_sub(1));
        let max_y = f64::from(self.height.saturating_sub(1));
        let cx = x.clamp(0.0, max_x);
        let cy = y.clamp(0.0, max_y);
        let x0 = libm::floor(cx) as usize;
        let y0 = libm::floor(cy) as usize;
        let x1 = (x0 + 1).min(self.width as usize - 1);
        let y1 = (y0 + 1).min(self.height as usize - 1);
        let fx = cx - x0 as f64;
        let fy = cy - y0 as f64;
        let v00 = self.get(x0, y0);
        let v10 = self.get(x1, y0);
        let v01 = self.get(x0, y1);
        let v11 = self.get(x1, y1);
        let top = v00 + (v10 - v00) * fx;
        let bot = v01 + (v11 - v01) * fx;
        top + (bot - top) * fy
    }
}

fn check_dims(width: u32, height: u32, path: &str) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(Error::new(
            Code::TrackingInvalidParameter,
            path,
            "clip frame dimensions must be >= 1x1",
        ));
    }
    if width > MAX_MEDIA_DIM || height > MAX_MEDIA_DIM {
        return Err(Error::new(
            Code::LimitExceeded,
            path,
            format!("clip frame dimensions {width}x{height} exceed maximum {MAX_MEDIA_DIM}"),
        ));
    }
    Ok(())
}

/// Decodes a PNG byte slice into a normalized `GrayImage` (supports Grayscale, GrayAlpha, RGB, RGBA).
pub fn decode_png_gray(bytes: &[u8], path: &str) -> Result<GrayImage> {
    let dec = Decoder::new(Cursor::new(bytes));
    let mut reader = dec.read_info().map_err(|e| {
        Error::new(
            Code::ImageInvalid,
            path,
            format!("failed to decode PNG frame: {e}"),
        )
    })?;
    let info = reader.info();
    check_dims(info.width, info.height, path)?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| Error::new(Code::ImageInvalid, path, "PNG frame buffer size overflowed"))?;
    if buf_size > MAX_PNG_BUFFER_BYTES {
        return Err(Error::new(
            Code::LimitExceeded,
            path,
            format!("PNG frame buffer size {buf_size} exceeds maximum {MAX_PNG_BUFFER_BYTES}"),
        ));
    }
    let mut buf = vec![0u8; buf_size];
    let frame_info = reader.next_frame(&mut buf).map_err(|e| {
        Error::new(
            Code::ImageInvalid,
            path,
            format!("failed to read PNG frame pixels: {e}"),
        )
    })?;
    buf.truncate(frame_info.buffer_size());
    let w = frame_info.width;
    let h = frame_info.height;
    let pixels = (w as usize) * (h as usize);
    let is_16 = frame_info.bit_depth == png::BitDepth::Sixteen;
    let read_chan = |byte_idx: usize| -> f64 {
        if is_16 {
            let hi = u16::from(buf.get(byte_idx).copied().unwrap_or(0));
            let lo = u16::from(buf.get(byte_idx + 1).copied().unwrap_or(0));
            f64::from((hi << 8) | lo) / 65535.0
        } else {
            f64::from(buf.get(byte_idx).copied().unwrap_or(0)) / 255.0
        }
    };
    let step = if is_16 { 2 } else { 1 };
    let mut data = Vec::with_capacity(pixels);
    match frame_info.color_type {
        ColorType::Grayscale => {
            for i in 0..pixels {
                data.push(read_chan(i * step));
            }
        }
        ColorType::GrayscaleAlpha => {
            for i in 0..pixels {
                data.push(read_chan(i * 2 * step));
            }
        }
        ColorType::Rgb => {
            for i in 0..pixels {
                let r = read_chan(i * 3 * step);
                let g = read_chan((i * 3 + 1) * step);
                let b = read_chan((i * 3 + 2) * step);
                data.push(0.2126 * r + 0.7152 * g + 0.0722 * b);
            }
        }
        ColorType::Rgba => {
            for i in 0..pixels {
                let r = read_chan(i * 4 * step);
                let g = read_chan((i * 4 + 1) * step);
                let b = read_chan((i * 4 + 2) * step);
                data.push(0.2126 * r + 0.7152 * g + 0.0722 * b);
            }
        }
        other => {
            return Err(Error::new(
                Code::ImageInvalid,
                path,
                format!("unsupported PNG color type {other:?} for tracking"),
            ));
        }
    }
    Ok(GrayImage::new(w, h, data))
}

/// Decodes an OpenEXR byte slice into a normalized `GrayImage` using its `color` (or first) layer.
pub fn decode_exr_gray(bytes: &[u8], path: &str) -> Result<GrayImage> {
    let exr = decode_multilayer_exr(bytes, Path::new(path), path, MAX_IMAGE_FILE_BYTES)?;
    check_dims(exr.width, exr.height, path)?;
    let layer = exr
        .layers
        .iter()
        .find(|l| l.name == "color")
        .or_else(|| exr.layers.first())
        .ok_or_else(|| Error::new(Code::ImageInvalid, path, "EXR frame has no layers"))?;
    let pixels = (exr.width as usize) * (exr.height as usize);
    let find_ch = |name: &str| {
        layer
            .channels
            .iter()
            .find(|c| c.name == name && c.data.len() == pixels)
    };
    let data = if let (Some(r), Some(g), Some(b)) = (find_ch("R"), find_ch("G"), find_ch("B")) {
        (0..pixels)
            .map(|i| {
                (0.2126 * f64::from(r.data[i])
                    + 0.7152 * f64::from(g.data[i])
                    + 0.0722 * f64::from(b.data[i]))
                .clamp(0.0, 1.0)
            })
            .collect()
    } else if let Some(ch) =
        find_ch("Y").or_else(|| layer.channels.iter().find(|c| c.data.len() == pixels))
    {
        (0..pixels)
            .map(|i| f64::from(ch.data[i]).clamp(0.0, 1.0))
            .collect()
    } else {
        return Err(Error::new(
            Code::ImageInvalid,
            path,
            "EXR frame layer has no readable R/G/B/Y float channels",
        ));
    };
    Ok(GrayImage::new(exr.width, exr.height, data))
}

/// Decodes an RGB8 buffer (from AVI video decoding) into luminance `GrayImage`.
pub fn rgb8_to_gray(width: u32, height: u32, rgb: &[u8]) -> GrayImage {
    let pixels = (width as usize) * (height as usize);
    let mut data = Vec::with_capacity(pixels);
    for i in 0..pixels {
        let r = f64::from(rgb.get(i * 3).copied().unwrap_or(0)) / 255.0;
        let g = f64::from(rgb.get(i * 3 + 1).copied().unwrap_or(0)) / 255.0;
        let b = f64::from(rgb.get(i * 3 + 2).copied().unwrap_or(0)) / 255.0;
        data.push(0.2126 * r + 0.7152 * g + 0.0722 * b);
    }
    GrayImage::new(width, height, data)
}

/// Loads a single grayscale frame from a clip's content-addressed assets.
pub fn load_clip_frame(
    source: &ClipSource,
    frame: u64,
    read_asset: &dyn Fn(&AssetId) -> Result<Vec<u8>>,
) -> Result<GrayImage> {
    match source {
        ClipSource::Avi { asset, .. } => {
            let id: AssetId = asset.parse()?;
            let bytes = read_asset(&id)?;
            let demux = demux_avi(&bytes)?;
            let chunk = demux.video_chunks.get(frame as usize).ok_or_else(|| {
                Error::new(
                    Code::TrackingInvalidParameter,
                    "/frame",
                    format!(
                        "frame {frame} out of range for AVI clip ({} frames)",
                        demux.video_chunks.len()
                    ),
                )
            })?;
            let codec = VideoCodec::from_fourcc(match demux.probe.codec.as_str() {
                "mjpeg" => *b"MJPG",
                "png" => *b"MPNG",
                _ => *b"XXXX",
            })?;
            let (w, h, rgb) = decode_video_frame(codec, chunk)?;
            Ok(rgb8_to_gray(w, h, &rgb))
        }
        ClipSource::FrameDir { frames, .. } => {
            let fref = frames.iter().find(|f| f.frame == frame).ok_or_else(|| {
                Error::new(
                    Code::TrackingInvalidParameter,
                    "/frame",
                    format!("frame {frame} not present in tracking clip"),
                )
            })?;
            let id: AssetId = fref.asset.parse()?;
            let bytes = read_asset(&id)?;
            match fref.format {
                FrameImageFormat::Png => decode_png_gray(&bytes, "/frame"),
                FrameImageFormat::Exr => decode_exr_gray(&bytes, "/frame"),
            }
        }
    }
}
