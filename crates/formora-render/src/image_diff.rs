//! PNG image comparison for `diff.images`. See `docs/feedback.md`.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use png::{ColorType, Decoder, Transformations};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Maximum PNG file size accepted by `diff.images` (64 MiB).
const MAX_PNG_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum decoded pixel count (64 megapixels) to prevent unbounded allocation.
const MAX_PIXELS: u64 = 64 * 1024 * 1024;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DiffImages {
    /// Path to the first PNG image.
    #[schemars(length(min = 1))]
    pub a: PathBuf,
    /// Path to the second PNG image.
    #[schemars(length(min = 1))]
    pub b: PathBuf,
    /// Maximum per-channel difference (0 to 255) that still counts as equal.
    #[serde(default)]
    pub tolerance: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ImageDiff {
    /// True when no pixel differs by more than `tolerance`.
    pub passed: bool,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Total number of pixels compared.
    pub total_pixels: u64,
    /// Number of pixels with at least one channel differing by more than `tolerance`.
    pub different_pixels: u64,
    /// Maximum per-channel absolute difference across all pixels (0 to 255).
    pub max_diff: u8,
    /// Per-channel tolerance used for the comparison.
    pub tolerance: u8,
}

#[derive(Debug)]
struct DecodedRgba {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

fn decode_png(path: &Path, field: &str) -> Result<DecodedRgba> {
    decode_png_with_limits(path, field, MAX_PNG_BYTES, MAX_PIXELS)
}

fn decode_png_with_limits(
    path: &Path,
    field: &str,
    max_bytes: u64,
    max_pixels: u64,
) -> Result<DecodedRgba> {
    let invalid = |msg: String| Error::new(Code::ImageInvalid, field, msg);
    let meta = std::fs::metadata(path)
        .map_err(|e| invalid(format!("cannot read {}: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(invalid(format!("{} is not a regular file", path.display())));
    }
    let file =
        File::open(path).map_err(|e| invalid(format!("cannot open {}: {e}", path.display())))?;
    let mut bytes = Vec::with_capacity(meta.len().min(max_bytes) as usize);
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| invalid(format!("cannot read {}: {e}", path.display())))?;
    if bytes.len() as u64 > max_bytes {
        return Err(Error::new(
            Code::LimitExceeded,
            field,
            format!("{} exceeds the {max_bytes}-byte limit", path.display()),
        ));
    }
    decode_png_bytes(&bytes, path, field, max_pixels)
}

fn decode_png_bytes(
    bytes: &[u8],
    path: &Path,
    field: &str,
    max_pixels: u64,
) -> Result<DecodedRgba> {
    let invalid = |msg: String| Error::new(Code::ImageInvalid, field, msg);
    let mut decoder = Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| invalid(format!("{} is not a valid PNG: {e}", path.display())))?;
    let info = reader.info();
    let (width, height) = (info.width, info.height);
    let total_pixels = u64::from(width) * u64::from(height);
    if total_pixels > max_pixels {
        return Err(Error::new(
            Code::LimitExceeded,
            field,
            format!(
                "{} has {total_pixels} pixels; limit is {max_pixels}",
                path.display()
            ),
        ));
    }
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| invalid(format!("{} has an invalid buffer size", path.display())))?;
    let mut raw = vec![0u8; buf_size];
    let frame = reader
        .next_frame(&mut raw)
        .map_err(|e| invalid(format!("cannot decode {}: {e}", path.display())))?;
    let data = &raw[..frame.buffer_size()];
    let rgba = to_rgba8(data, frame.color_type, total_pixels as usize, path, field)?;
    Ok(DecodedRgba {
        width,
        height,
        rgba,
    })
}

fn to_rgba8(
    data: &[u8],
    color_type: ColorType,
    pixels: usize,
    path: &Path,
    field: &str,
) -> Result<Vec<u8>> {
    match color_type {
        ColorType::Rgba => Ok(data.to_vec()),
        ColorType::Rgb => {
            let mut out = Vec::with_capacity(pixels * 4);
            for chunk in data.chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            Ok(out)
        }
        ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(pixels * 4);
            for chunk in data.chunks_exact(2) {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            Ok(out)
        }
        ColorType::Grayscale => {
            let mut out = Vec::with_capacity(pixels * 4);
            for &g in data {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            Ok(out)
        }
        _ => Err(Error::new(
            Code::ImageInvalid,
            field,
            format!("{} has an unsupported PNG color type", path.display()),
        )),
    }
}

/// Compares two PNG images on disk with a per-channel tolerance (0..=255).
pub fn compare_pngs(a: &Path, b: &Path, tolerance: u8) -> Result<ImageDiff> {
    let img_a = decode_png(a, "/a")?;
    let img_b = decode_png(b, "/b")?;
    if img_a.width != img_b.width || img_a.height != img_b.height {
        return Err(Error::new(
            Code::ImageSizeMismatch,
            "",
            format!(
                "image dimensions differ: {}x{} vs {}x{}",
                img_a.width, img_a.height, img_b.width, img_b.height
            ),
        ));
    }
    let total_pixels = u64::from(img_a.width) * u64::from(img_a.height);
    let mut different_pixels = 0_u64;
    let mut max_diff = 0_u8;
    for (pa, pb) in img_a.rgba.chunks_exact(4).zip(img_b.rgba.chunks_exact(4)) {
        let d = pa[0]
            .abs_diff(pb[0])
            .max(pa[1].abs_diff(pb[1]))
            .max(pa[2].abs_diff(pb[2]))
            .max(pa[3].abs_diff(pb[3]));
        if d > max_diff {
            max_diff = d;
        }
        if d > tolerance {
            different_pixels += 1;
        }
    }
    Ok(ImageDiff {
        passed: different_pixels == 0,
        width: img_a.width,
        height: img_a.height,
        total_pixels,
        different_pixels,
        max_diff,
        tolerance,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_png(color: ColorType, width: u32, height: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        drop(writer);
        out
    }

    #[test]
    fn decodes_all_standard_png_color_types() {
        let p = Path::new("test.png");
        let rgb = decode_png_bytes(
            &make_png(ColorType::Rgb, 1, 1, &[10, 20, 30]),
            p,
            "/a",
            MAX_PIXELS,
        )
        .unwrap();
        assert_eq!(rgb.rgba, vec![10, 20, 30, 255]);
        let ga = decode_png_bytes(
            &make_png(ColorType::GrayscaleAlpha, 1, 1, &[40, 50]),
            p,
            "/a",
            MAX_PIXELS,
        )
        .unwrap();
        assert_eq!(ga.rgba, vec![40, 40, 40, 50]);
        let g = decode_png_bytes(
            &make_png(ColorType::Grayscale, 1, 1, &[77]),
            p,
            "/a",
            MAX_PIXELS,
        )
        .unwrap();
        assert_eq!(g.rgba, vec![77, 77, 77, 255]);
        assert_eq!(
            to_rgba8(&[], ColorType::Indexed, 0, p, "/a")
                .unwrap_err()
                .code,
            Code::ImageInvalid
        );
    }

    #[test]
    fn rejects_invalid_missing_directory_and_oversized_pngs() {
        let err = compare_pngs(
            Path::new("/nonexistent/a.png"),
            Path::new("/nonexistent/b.png"),
            0,
        )
        .unwrap_err();
        assert_eq!(err.code, Code::ImageInvalid);
        let dir = std::env::temp_dir();
        let err = decode_png(&dir, "/a").unwrap_err();
        assert_eq!(err.code, Code::ImageInvalid);
        let err =
            decode_png_bytes(b"not a png", Path::new("bad.png"), "/a", MAX_PIXELS).unwrap_err();
        assert_eq!(err.code, Code::ImageInvalid);
        let two_by_two = make_png(ColorType::Rgba, 2, 2, &[0; 16]);
        let err = decode_png_bytes(&two_by_two, Path::new("big.png"), "/a", 2).unwrap_err();
        assert_eq!(err.code, Code::LimitExceeded);
        let tmp = dir.join(format!("formora-img-limit-{}.png", std::process::id()));
        std::fs::write(&tmp, &two_by_two).unwrap();
        let err = decode_png_with_limits(&tmp, "/a", 4, MAX_PIXELS).unwrap_err();
        assert_eq!(err.code, Code::LimitExceeded);
        // Truncated PNG (valid header, missing IDAT end) hits next_frame error path.
        let truncated = &two_by_two[..two_by_two.len() / 2];
        let err =
            decode_png_bytes(truncated, Path::new("trunc.png"), "/a", MAX_PIXELS).unwrap_err();
        assert_eq!(err.code, Code::ImageInvalid);
        // Exercise Debug, Clone, PartialEq/Eq derives on DecodedRgba and ImageDiff.
        let ok = decode_png_bytes(&two_by_two, Path::new("ok.png"), "/a", MAX_PIXELS).unwrap();
        assert!(!format!("{ok:?}").is_empty());
        let ok2 = compare_pngs(&tmp, &tmp, 0).unwrap();
        assert_eq!(ok2.clone(), ok2);
        assert!(!format!("{ok2:?}").is_empty());
        let _ = std::fs::remove_file(&tmp);
    }
}
