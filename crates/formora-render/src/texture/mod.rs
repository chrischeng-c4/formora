//! Texture asset decoding, linear-space mip generation, UV sampling, and procedural generators.
//! See `docs/textures.md`.
pub mod codecs;
pub mod mip;
pub mod procedural;
pub mod sample;

#[cfg(test)]
mod tests;

use formora_core::error::{Code, Error};
use formora_core::image::{linear_to_srgb, srgb_to_linear};
use formora_core::texture::{
    MAX_TEXTURE_DIM, TextureAsset, TextureColorSpace, TextureFormat, check_texture_dimensions,
};
use std::collections::BTreeMap;

/// Decoded linear-space RGBA float32 texture level.
///
/// Row `0` is the **top** row of the image (matching PNG/JPEG/HDR/EXR file order).
/// Bottom-left UV origin mapping (`v = 0` at bottom row, `v = 1` at top row) is
/// applied during sampling in [`sample`].
#[derive(Debug, Clone, PartialEq)]
pub struct FloatImage {
    pub width: u32,
    pub height: u32,
    /// Interleaved RGBA f32 pixels in row-major order, length `width * height * 4`.
    pub pixels: Vec<f32>,
}

impl FloatImage {
    /// Creates a new image after checking dimensions and memory budget.
    pub fn filled(width: u32, height: u32, color: [f32; 4], path: &str) -> Result<Self, Error> {
        check_texture_dimensions(width, height, 16, path)?;
        let count = (width as usize) * (height as usize);
        let mut pixels = Vec::with_capacity(count * 4);
        for _ in 0..count {
            pixels.extend_from_slice(&color);
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    #[inline]
    pub fn get_pixel(&self, x: u32, y: u32) -> [f32; 4] {
        let cx = x.min(self.width.saturating_sub(1)) as usize;
        let cy = y.min(self.height.saturating_sub(1)) as usize;
        let i = (cy * (self.width as usize) + cx) * 4;
        [
            self.pixels[i],
            self.pixels[i + 1],
            self.pixels[i + 2],
            self.pixels[i + 3],
        ]
    }
}

/// Decoded image together with its detected file format.
#[derive(Debug, Clone)]
pub struct DecodedTexture {
    pub format: TextureFormat,
    pub image: FloatImage,
}

/// Linear RGBA mip chain for a single texture tile.
#[derive(Debug, Clone)]
pub struct MipChain {
    pub color_space: TextureColorSpace,
    pub levels: Vec<FloatImage>,
}

impl MipChain {
    pub fn from_image(base: FloatImage, color_space: TextureColorSpace) -> Self {
        let levels = mip::build_mip_chain(base, color_space);
        Self {
            color_space,
            levels,
        }
    }

    pub fn level_count(&self) -> u32 {
        self.levels.len() as u32
    }
}

/// Convert a single linear RGB channel value to an 8-bit sRGB byte.
#[inline]
pub fn linear_channel_to_srgb_u8(v: f64) -> u8 {
    libm::round(linear_to_srgb(v).clamp(0.0, 1.0) * 255.0) as u8
}

/// Convert a linear RGBA pixel to 8-bit bytes according to the texture's color space.
#[inline]
pub fn linear_to_output_bytes(rgba: [f64; 4], color_space: TextureColorSpace) -> [u8; 4] {
    match color_space {
        TextureColorSpace::Srgb => [
            linear_channel_to_srgb_u8(rgba[0]),
            linear_channel_to_srgb_u8(rgba[1]),
            linear_channel_to_srgb_u8(rgba[2]),
            libm::round(rgba[3].clamp(0.0, 1.0) * 255.0) as u8,
        ],
        TextureColorSpace::Linear | TextureColorSpace::Normal => [
            libm::round(rgba[0].clamp(0.0, 1.0) * 255.0) as u8,
            libm::round(rgba[1].clamp(0.0, 1.0) * 255.0) as u8,
            libm::round(rgba[2].clamp(0.0, 1.0) * 255.0) as u8,
            libm::round(rgba[3].clamp(0.0, 1.0) * 255.0) as u8,
        ],
    }
}

/// Convert an sRGB byte value `[0, 255]` to linear `[0.0, 1.0]`.
#[inline]
pub fn srgb_byte_to_linear_f32(b: u8) -> f32 {
    srgb_to_linear(f64::from(b) / 255.0) as f32
}

/// Encodes an 8-bit RGBA buffer to deterministic PNG bytes.
pub fn encode_rgba8_png(width: u32, height: u32, pixels: &[u8]) -> Result<Vec<u8>, Error> {
    if width == 0 || height == 0 || width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
        return Err(Error::new(
            Code::TextureSizeLimit,
            "/size",
            format!("texture dimensions {width}x{height} out of range 1..={MAX_TEXTURE_DIM}"),
        ));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| Error::new(Code::TextureSizeLimit, "/size", "texture size overflow"))?;
    if pixels.len() != expected {
        return Err(Error::new(
            Code::TextureInvalidValue,
            "/size",
            format!(
                "pixel buffer length {} does not match {expected}",
                pixels.len()
            ),
        ));
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(|e| {
            Error::new(
                Code::TextureDecodeFailed,
                "",
                format!("PNG encode header failed: {e}"),
            )
        })?;
        writer.write_image_data(pixels).map_err(|e| {
            Error::new(
                Code::TextureDecodeFailed,
                "",
                format!("PNG encode failed: {e}"),
            )
        })?;
    }
    Ok(out)
}

/// Decodes all UDIM tiles of a `TextureAsset` into cached mip chains keyed by tile index.
pub fn decode_texture_tiles(
    asset: &TextureAsset,
    path: &str,
) -> Result<BTreeMap<u32, MipChain>, Error> {
    let mut tiles = BTreeMap::new();
    for (&udim, handle) in &asset.tiles {
        let bytes = handle.bytes()?;
        let decoded = codecs::decode_image(&bytes, asset.color_space, path)?;
        tiles.insert(udim, MipChain::from_image(decoded.image, asset.color_space));
    }
    Ok(tiles)
}
