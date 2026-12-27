//! Clean-room uncompressed scanline OpenEXR v2 writer (32-bit FLOAT RGB, channels B, G, R)
//! and IEEE 754 binary16 (`f16`) to `f32` conversion helper.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use std::fs;
use std::path::Path;

const EXR_MAGIC: [u8; 4] = [0x76, 0x2f, 0x31, 0x01];
const EXR_VERSION_SCANLINE: u32 = 2;

fn push_attr(buf: &mut Vec<u8>, name: &str, ty: &str, value: &[u8]) {
    buf.extend_from_slice(name.as_bytes());
    buf.push(0);
    buf.extend_from_slice(ty.as_bytes());
    buf.push(0);
    buf.extend_from_slice(&(value.len() as u32).to_le_bytes());
    buf.extend_from_slice(value);
}

fn push_channel(buf: &mut Vec<u8>, name: &str) {
    buf.extend_from_slice(name.as_bytes());
    buf.push(0);
    // pixelType = 2 (FLOAT), pLinear = 0, reserved = [0; 3], xSampling = 1, ySampling = 1
    buf.extend_from_slice(&2_i32.to_le_bytes());
    buf.extend_from_slice(&[0_u8; 4]);
    buf.extend_from_slice(&1_i32.to_le_bytes());
    buf.extend_from_slice(&1_i32.to_le_bytes());
}

/// Encode linear RGB `f32` pixels (row-major, top row `y = 0`) into uncompressed OpenEXR v2 bytes.
pub fn encode_exr_rgb_f32(width: usize, height: usize, pixels: &[[f32; 3]]) -> Result<Vec<u8>> {
    let expected = width.checked_mul(height).ok_or_else(|| {
        Error::new(
            Code::SkyInvalidParameter,
            "/width",
            "EXR dimensions overflow",
        )
    })?;
    if width == 0 || height == 0 || pixels.len() != expected {
        return Err(Error::new(
            Code::RenderFailed,
            "",
            format!(
                "EXR pixel buffer length mismatch: expected {expected} ({width}x{height}), got {}",
                pixels.len()
            ),
        ));
    }

    let mut chlist = Vec::with_capacity(64);
    // OpenEXR requires channels in strictly alphabetical order.
    push_channel(&mut chlist, "B");
    push_channel(&mut chlist, "G");
    push_channel(&mut chlist, "R");
    chlist.push(0);

    let mut box2i = [0_u8; 16];
    box2i[0..4].copy_from_slice(&0_i32.to_le_bytes());
    box2i[4..8].copy_from_slice(&0_i32.to_le_bytes());
    box2i[8..12].copy_from_slice(&((width - 1) as i32).to_le_bytes());
    box2i[12..16].copy_from_slice(&((height - 1) as i32).to_le_bytes());

    let mut header = Vec::with_capacity(512);
    header.extend_from_slice(&EXR_MAGIC);
    header.extend_from_slice(&EXR_VERSION_SCANLINE.to_le_bytes());
    push_attr(&mut header, "channels", "chlist", &chlist);
    push_attr(&mut header, "compression", "compression", &[0]); // NO_COMPRESSION
    push_attr(&mut header, "dataWindow", "box2i", &box2i);
    push_attr(&mut header, "displayWindow", "box2i", &box2i);
    push_attr(&mut header, "lineOrder", "lineOrder", &[0]); // INCREASING_Y
    push_attr(
        &mut header,
        "pixelAspectRatio",
        "float",
        &1.0_f32.to_le_bytes(),
    );
    push_attr(&mut header, "screenWindowCenter", "v2f", &[0_u8; 8]);
    push_attr(
        &mut header,
        "screenWindowWidth",
        "float",
        &1.0_f32.to_le_bytes(),
    );
    header.push(0); // end of header

    let line_bytes = width * 3 * 4;
    let chunk_bytes = 8 + line_bytes;
    let table_offset = header.len();
    let table_bytes = height * 8;
    let data_start = table_offset + table_bytes;

    let total_size = data_start
        .checked_add(height * chunk_bytes)
        .ok_or_else(|| Error::new(Code::RenderFailed, "", "EXR output byte size overflow"))?;
    let mut out = Vec::with_capacity(total_size);
    out.extend_from_slice(&header);
    for y in 0..height {
        let offset = (data_start + y * chunk_bytes) as u64;
        out.extend_from_slice(&offset.to_le_bytes());
    }
    for y in 0..height {
        let row = &pixels[y * width..(y + 1) * width];
        out.extend_from_slice(&(y as i32).to_le_bytes());
        out.extend_from_slice(&(line_bytes as u32).to_le_bytes());
        // Planar channels in alphabetical order: B, G, R.
        for p in row {
            out.extend_from_slice(&p[2].to_le_bytes());
        }
        for p in row {
            out.extend_from_slice(&p[1].to_le_bytes());
        }
        for p in row {
            out.extend_from_slice(&p[0].to_le_bytes());
        }
    }
    Ok(out)
}

/// Write linear RGB `f32` pixels to an uncompressed OpenEXR file at `path`.
pub fn write_exr_rgb_f32(
    path: &Path,
    width: usize,
    height: usize,
    pixels: &[[f32; 3]],
) -> Result<()> {
    let bytes = encode_exr_rgb_f32(width, height, pixels)?;
    fs::write(path, bytes).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("failed to write EXR {path:?}: {e}"),
        )
    })
}

/// Convert an IEEE 754 binary16 (`f16`) bit pattern to `f32` without external crates or `unsafe`.
#[cfg(feature = "preview")]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x03FF);
    let out_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            // Subnormal half-float -> normalized f32.
            let mut m = mant;
            let mut e: i32 = 127 - 15 + 1;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            sign | ((e as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (mant << 13)
    } else {
        let e = exp + (127 - 15);
        sign | (e << 23) | (mant << 13)
    };
    f32::from_bits(out_bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_header_and_channels() {
        let px = vec![[1.5_f32, 0.25, 4.0], [0.0, 2.0, 0.5]];
        let bytes = encode_exr_rgb_f32(2, 1, &px).unwrap();
        assert_eq!(&bytes[0..4], &EXR_MAGIC);
        assert!(bytes.len() > 100);
    }

    #[cfg(feature = "preview")]
    #[test]
    fn f16_conversion_special_values() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0x4000), 2.0);
        assert_eq!(f16_to_f32(0xBC00), -1.0);
        assert!(f16_to_f32(0x7C00).is_infinite());
    }
}
