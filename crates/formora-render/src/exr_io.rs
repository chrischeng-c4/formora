//! Pure-Rust uncompressed scanline OpenEXR 2.0 (FLOAT/HALF) and normalized PNG loader/writer.
//!
//! No external dependencies and no `unsafe` code. Supports linear RGBA/RGB float comparisons
//! for `image.compare` and `render.suite`.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use png::{ColorType, Decoder, Encoder, Transformations};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

/// Maximum image file size read from disk (64 MiB).
pub const MAX_IMAGE_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum decoded pixel count (64 megapixels).
pub const MAX_IMAGE_PIXELS: u64 = 64 * 1024 * 1024;

/// OpenEXR magic bytes (little-endian `0x0131_2f76`).
const EXR_MAGIC: [u8; 4] = [0x76, 0x2f, 0x31, 0x01];
const EXR_PIXEL_HALF: i32 = 1;
const EXR_PIXEL_FLOAT: i32 = 2;
const EXR_COMPRESSION_NONE: u8 = 0;

/// Detected image container format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Exr,
}

impl ImageFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Exr => "exr",
        }
    }
}

/// Decoded linear/normalized RGBA image stored row-major top-to-bottom.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearImage {
    pub width: u32,
    pub height: u32,
    /// Interleaved `[r, g, b, a]` values (`width * height * 4`).
    pub data: Vec<f32>,
}

/// Optional auxiliary guide AOVs stored alongside an EXR image (`albedo.{R,G,B}`, `normal.{X,Y,Z}`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExrAovs {
    /// Linear RGB albedo guide per pixel (`width * height`), if present.
    pub albedo: Option<Vec<[f32; 3]>>,
    /// World-space normal guide per pixel (`width * height`), if present.
    pub normal: Option<Vec<[f32; 3]>>,
}

/// A single 32-bit float channel inside an [`ExrLayer`].
#[derive(Debug, Clone, PartialEq)]
pub struct ExrChannelData {
    pub name: String,
    pub data: Vec<f32>,
}

/// A named layer containing one or more 32-bit float channels in a [`MultiLayerExr`].
#[derive(Debug, Clone, PartialEq)]
pub struct ExrLayer {
    pub name: String,
    pub channels: Vec<ExrChannelData>,
}

/// Multi-layer uncompressed scanline OpenEXR 2.0 image (32-bit IEEE float, Rec.709 primaries).
#[derive(Debug, Clone, PartialEq)]
pub struct MultiLayerExr {
    pub width: u32,
    pub height: u32,
    pub layers: Vec<ExrLayer>,
}

/// Rec.709 chromaticities header payload (`R, G, B, W` xy pairs as little-endian `f32`).
fn rec709_chromaticities_bytes() -> [u8; 32] {
    let vals: [f32; 8] = [0.64, 0.33, 0.30, 0.60, 0.15, 0.06, 0.3127, 0.3290];
    let mut out = [0u8; 32];
    for (i, v) in vals.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out
}

/// Writes a multi-layer uncompressed scanline OpenEXR 2.0 `FLOAT` file to disk.
pub fn write_multilayer_exr(path: &Path, img: &MultiLayerExr) -> Result<()> {
    let bytes = encode_multilayer_exr(img)?;
    let mut file = File::create(path).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("cannot create {}: {e}", path.display()),
        )
    })?;
    file.write_all(&bytes).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("cannot write {}: {e}", path.display()),
        )
    })
}

/// Reads a multi-layer uncompressed scanline OpenEXR 2.0 file from disk.
pub fn read_multilayer_exr(path: &Path, field: &str) -> Result<MultiLayerExr> {
    let bytes = read_file_bounded(path, field, MAX_IMAGE_FILE_BYTES)?;
    decode_multilayer_exr(&bytes, path, field, MAX_IMAGE_PIXELS)
}

/// Encodes a [`MultiLayerExr`] into uncompressed scanline OpenEXR 2.0 `FLOAT` bytes.
/// Preserves exact `f32` bit patterns and stores logical layer order in `formora.layerOrder`.
pub fn encode_multilayer_exr(img: &MultiLayerExr) -> Result<Vec<u8>> {
    let w = img.width;
    let h = img.height;
    let pixels = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| Error::new(Code::RenderSizeLimit, "", "EXR image dimensions overflow"))?;
    if w == 0 || h == 0 || img.layers.is_empty() {
        return Err(Error::new(
            Code::ImageInvalid,
            "",
            "multi-layer EXR requires non-zero dimensions and at least one layer",
        ));
    }

    // Collect full channel names (`<layer>.<channel>`) and sort in ASCII order per OpenEXR spec.
    let mut entries: Vec<(String, &[f32])> = Vec::new();
    let mut layer_order = Vec::with_capacity(img.layers.len());
    for layer in &img.layers {
        layer_order.push(layer.name.as_str());
        for ch in &layer.channels {
            if ch.data.len() != pixels {
                return Err(Error::new(
                    Code::ImageInvalid,
                    "",
                    format!(
                        "EXR channel {}.{} length {} does not match {w}x{h}",
                        layer.name,
                        ch.name,
                        ch.data.len()
                    ),
                ));
            }
            let full_name = if layer.name.is_empty() {
                ch.name.clone()
            } else {
                format!("{}.{}", layer.name, ch.name)
            };
            entries.push((full_name, &ch.data));
        }
    }
    if entries.is_empty() {
        return Err(Error::new(
            Code::ImageInvalid,
            "",
            "multi-layer EXR has no channels",
        ));
    }
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let mut out = Vec::new();
    out.extend_from_slice(&EXR_MAGIC);
    out.extend_from_slice(&2u32.to_le_bytes());

    let mut chlist = Vec::new();
    for (name, _) in &entries {
        chlist.extend_from_slice(name.as_bytes());
        chlist.push(0);
        chlist.extend_from_slice(&EXR_PIXEL_FLOAT.to_le_bytes());
        chlist.push(0);
        chlist.extend_from_slice(&[0, 0, 0]);
        chlist.extend_from_slice(&1i32.to_le_bytes());
        chlist.extend_from_slice(&1i32.to_le_bytes());
    }
    chlist.push(0);
    write_attr(&mut out, "channels", "chlist", &chlist);
    write_attr(
        &mut out,
        "chromaticities",
        "chromaticities",
        &rec709_chromaticities_bytes(),
    );
    write_attr(
        &mut out,
        "compression",
        "compression",
        &[EXR_COMPRESSION_NONE],
    );

    let mut box2i = Vec::with_capacity(16);
    box2i.extend_from_slice(&0i32.to_le_bytes());
    box2i.extend_from_slice(&0i32.to_le_bytes());
    box2i.extend_from_slice(&((w - 1) as i32).to_le_bytes());
    box2i.extend_from_slice(&((h - 1) as i32).to_le_bytes());
    write_attr(&mut out, "dataWindow", "box2i", &box2i);
    write_attr(&mut out, "displayWindow", "box2i", &box2i);

    let order_str = layer_order.join(",");
    write_attr(
        &mut out,
        "formora.layerOrder",
        "string",
        order_str.as_bytes(),
    );
    write_attr(&mut out, "lineOrder", "lineOrder", &[0]);
    write_attr(&mut out, "pixelAspectRatio", "float", &1.0f32.to_le_bytes());
    write_attr(&mut out, "screenWindowCenter", "v2f", &[0u8; 8]);
    write_attr(
        &mut out,
        "screenWindowWidth",
        "float",
        &1.0f32.to_le_bytes(),
    );
    out.push(0);

    let row_data_bytes = (w as u64) * (entries.len() as u64) * 4;
    let chunk_size = 8u64 + row_data_bytes;
    let offset_table_pos = out.len();
    let first_chunk_offset = (offset_table_pos + (h as usize) * 8) as u64;
    for y in 0..h {
        let off = first_chunk_offset + u64::from(y) * chunk_size;
        out.extend_from_slice(&off.to_le_bytes());
    }

    let wu = w as usize;
    for y in 0..h {
        let row_px = (y as usize) * wu;
        out.extend_from_slice(&(y as i32).to_le_bytes());
        out.extend_from_slice(&(row_data_bytes as i32).to_le_bytes());
        for (_, data) in &entries {
            for &val in &data[row_px..row_px + wu] {
                out.extend_from_slice(&val.to_le_bytes());
            }
        }
    }
    Ok(out)
}

/// Decodes an uncompressed scanline OpenEXR 2.0 image preserving all named layers,
/// logical layer order, and exact `f32` bit patterns.
pub fn decode_multilayer_exr(
    bytes: &[u8],
    path: &Path,
    field: &str,
    max_pixels: u64,
) -> Result<MultiLayerExr> {
    let invalid = |msg: String| Error::new(Code::ImageInvalid, field, msg);
    if bytes.len() < 9 || bytes[0..4] != EXR_MAGIC {
        return Err(invalid(format!(
            "{} is not a valid OpenEXR file",
            path.display()
        )));
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if (version & 0xff) != 2 {
        return Err(invalid(format!(
            "{} uses unsupported OpenEXR version {}",
            path.display(),
            version & 0xff
        )));
    }
    if (version & (0x200 | 0x800 | 0x1000)) != 0 {
        return Err(invalid(format!(
            "{} uses unsupported OpenEXR features (tiled/deep/multipart)",
            path.display()
        )));
    }

    let mut pos = 8usize;
    let mut channels: Option<Vec<ExrChannel>> = None;
    let mut compression: Option<u8> = None;
    let mut data_window: Option<(i32, i32, i32, i32)> = None;
    let mut layer_order_attr: Option<String> = None;

    while pos < bytes.len() {
        let name = read_cstr(bytes, &mut pos, path, field)?;
        if name.is_empty() {
            break;
        }
        let ty = read_cstr(bytes, &mut pos, path, field)?;
        if pos + 4 > bytes.len() {
            return Err(invalid(format!(
                "{} has truncated EXR attribute size",
                path.display()
            )));
        }
        let size = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        pos += 4;
        if pos.checked_add(size).is_none_or(|end| end > bytes.len()) {
            return Err(invalid(format!(
                "{} has truncated EXR attribute value",
                path.display()
            )));
        }
        let val = &bytes[pos..pos + size];
        pos += size;

        match (name.as_str(), ty.as_str()) {
            ("channels", "chlist") => channels = Some(parse_chlist(val, path, field)?),
            ("compression", "compression") if val.len() == 1 => compression = Some(val[0]),
            ("dataWindow", "box2i") if val.len() == 16 => {
                let x_min = i32::from_le_bytes([val[0], val[1], val[2], val[3]]);
                let y_min = i32::from_le_bytes([val[4], val[5], val[6], val[7]]);
                let x_max = i32::from_le_bytes([val[8], val[9], val[10], val[11]]);
                let y_max = i32::from_le_bytes([val[12], val[13], val[14], val[15]]);
                data_window = Some((x_min, y_min, x_max, y_max));
            }
            ("formora.layerOrder", "string") => {
                if let Ok(s) = std::str::from_utf8(val) {
                    layer_order_attr = Some(s.to_owned());
                }
            }
            _ => {}
        }
    }

    if compression != Some(EXR_COMPRESSION_NONE) {
        return Err(invalid(format!(
            "{} uses unsupported OpenEXR compression {:?} (only uncompressed scanline is supported)",
            path.display(),
            compression
        )));
    }
    let channels = channels.ok_or_else(|| {
        invalid(format!(
            "{} is missing EXR channels attribute",
            path.display()
        ))
    })?;
    let (x_min, y_min, x_max, y_max) = data_window.ok_or_else(|| {
        invalid(format!(
            "{} is missing EXR dataWindow attribute",
            path.display()
        ))
    })?;
    if x_max < x_min || y_max < y_min {
        return Err(invalid(format!(
            "{} has invalid EXR dataWindow",
            path.display()
        )));
    }
    let width_i = i64::from(x_max) - i64::from(x_min) + 1;
    let height_i = i64::from(y_max) - i64::from(y_min) + 1;
    let total_pixels = (width_i as u64).saturating_mul(height_i as u64);
    if width_i <= 0 || height_i <= 0 || total_pixels > max_pixels {
        return Err(Error::new(
            Code::LimitExceeded,
            field,
            format!(
                "{} has {width_i}x{height_i} pixels; limit is {max_pixels}",
                path.display()
            ),
        ));
    }
    let width = width_i as u32;
    let height = height_i as u32;
    let w = width as usize;
    let pixels_usize = total_pixels as usize;

    let mut row_bytes = 0usize;
    for ch in &channels {
        let sz = match ch.pixel_type {
            EXR_PIXEL_HALF => 2usize,
            EXR_PIXEL_FLOAT => 4usize,
            other => {
                return Err(invalid(format!(
                    "{} has unsupported EXR channel type {other} for {}",
                    path.display(),
                    ch.name
                )));
            }
        };
        row_bytes =
            row_bytes
                .checked_add(w.checked_mul(sz).ok_or_else(|| {
                    Error::new(Code::LimitExceeded, field, "EXR row size overflow")
                })?)
                .ok_or_else(|| Error::new(Code::LimitExceeded, field, "EXR row size overflow"))?;
    }

    let offset_count = height as usize;
    let table_bytes = offset_count
        .checked_mul(8)
        .ok_or_else(|| Error::new(Code::LimitExceeded, field, "EXR offset table overflow"))?;
    let table_end = pos
        .checked_add(table_bytes)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| invalid(format!("{} has truncated EXR offset table", path.display())))?;
    let chunk_min_bytes = 8usize
        .checked_add(row_bytes)
        .and_then(|c| c.checked_mul(offset_count))
        .ok_or_else(|| Error::new(Code::LimitExceeded, field, "EXR scanline size overflow"))?;
    if bytes.len() - table_end < chunk_min_bytes {
        return Err(invalid(format!(
            "{} is truncated: expected at least {chunk_min_bytes} bytes of scanline data",
            path.display()
        )));
    }

    let mut offsets = Vec::with_capacity(offset_count);
    for i in 0..offset_count {
        let o = pos + i * 8;
        let off_u64 = u64::from_le_bytes([
            bytes[o],
            bytes[o + 1],
            bytes[o + 2],
            bytes[o + 3],
            bytes[o + 4],
            bytes[o + 5],
            bytes[o + 6],
            bytes[o + 7],
        ]);
        let off = usize::try_from(off_u64).map_err(|_| {
            invalid(format!(
                "{} has out-of-bounds EXR scanline offset",
                path.display()
            ))
        })?;
        offsets.push(off);
    }

    let mut ch_buffers: Vec<Vec<f32>> = vec![vec![0.0f32; pixels_usize]; channels.len()];
    for off in offsets {
        if off.checked_add(8).is_none_or(|end| end > bytes.len()) {
            return Err(invalid(format!(
                "{} has out-of-bounds EXR scanline offset",
                path.display()
            )));
        }
        let y = i32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        let data_size_i = i32::from_le_bytes([
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ]);
        if data_size_i < 0 {
            return Err(invalid(format!(
                "{} has negative EXR scanline size",
                path.display()
            )));
        }
        let data_size = data_size_i as usize;
        if y < y_min || y > y_max || data_size != row_bytes {
            return Err(invalid(format!(
                "{} has invalid EXR scanline chunk",
                path.display()
            )));
        }
        let start = off + 8;
        if start
            .checked_add(data_size)
            .is_none_or(|end| end > bytes.len())
        {
            return Err(invalid(format!(
                "{} has truncated EXR scanline data",
                path.display()
            )));
        }
        let row_idx = (y - y_min) as usize;
        let row_px = row_idx * w;
        let mut cur = start;
        for (ci, ch) in channels.iter().enumerate() {
            match ch.pixel_type {
                EXR_PIXEL_HALF => {
                    for x in 0..w {
                        let hbits =
                            u16::from_le_bytes([bytes[cur + x * 2], bytes[cur + x * 2 + 1]]);
                        ch_buffers[ci][row_px + x] = f16_to_f32(hbits);
                    }
                    cur += w * 2;
                }
                EXR_PIXEL_FLOAT => {
                    for x in 0..w {
                        let o = cur + x * 4;
                        let val = f32::from_le_bytes([
                            bytes[o],
                            bytes[o + 1],
                            bytes[o + 2],
                            bytes[o + 3],
                        ]);
                        ch_buffers[ci][row_px + x] = val;
                    }
                    cur += w * 4;
                }
                _ => unreachable!(),
            }
        }
    }

    // Group channels into layers using BTreeMap for deterministic ordering.
    let mut layer_map: std::collections::BTreeMap<String, Vec<ExrChannelData>> =
        std::collections::BTreeMap::new();
    for (ch, data) in channels.into_iter().zip(ch_buffers.into_iter()) {
        let (layer_name, ch_name) = match ch.name.rsplit_once('.') {
            Some((l, c)) => (l.to_owned(), c.to_owned()),
            None => ("color".to_owned(), ch.name),
        };
        layer_map
            .entry(layer_name)
            .or_default()
            .push(ExrChannelData {
                name: ch_name,
                data,
            });
    }

    let mut layers = Vec::with_capacity(layer_map.len());
    if let Some(order) = layer_order_attr {
        for name in order.split(',') {
            if let Some(chs) = layer_map.remove(name) {
                layers.push(ExrLayer {
                    name: name.to_owned(),
                    channels: chs,
                });
            }
        }
    }
    for (name, chs) in layer_map {
        layers.push(ExrLayer {
            name,
            channels: chs,
        });
    }

    Ok(MultiLayerExr {
        width,
        height,
        layers,
    })
}

/// Converts an IEEE 754 binary16 bit pattern to `f32` without `unsafe`.
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from((bits >> 15) & 1) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x03ff);
    let out_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            // Subnormal half -> normalized f32.
            let mut m = mant;
            let mut e: i32 = -14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            let exp32 = (e + 127) as u32;
            sign | (exp32 << 23) | (m << 13)
        }
    } else if exp == 31 {
        // Inf or NaN.
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        let exp32 = exp + 112; // 127 - 15
        sign | (exp32 << 23) | (mant << 13)
    };
    f32::from_bits(out_bits)
}

/// Converts an `f32` to IEEE 754 binary16 bits (round-to-nearest-even) without `unsafe`.
pub fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 255 {
        return if mant != 0 {
            sign | 0x7e00
        } else {
            sign | 0x7c00
        };
    }
    let e = exp - 127 + 15;
    if e >= 31 {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - e);
        let rounded = (m + 0x0000_1000) >> 13;
        return sign | (rounded as u16);
    }
    let round_bit = mant & 0x0000_1000;
    let sticky = mant & 0x0000_0fff;
    let mut h_mant = (mant >> 13) as u16;
    let mut h_exp = e as u16;
    if round_bit != 0 && (sticky != 0 || (h_mant & 1) != 0) {
        h_mant += 1;
        if h_mant >= 1024 {
            h_mant = 0;
            h_exp += 1;
            if h_exp >= 31 {
                return sign | 0x7c00;
            }
        }
    }
    sign | (h_exp << 10) | h_mant
}

/// Reads an image file (`.exr` or `.png`) from disk into a [`LinearImage`].
pub fn read_image(path: &Path, field: &str) -> Result<(LinearImage, ImageFormat)> {
    let (img, fmt, _) = read_image_with_aovs(path, field)?;
    Ok((img, fmt))
}

/// Reads an image file (`.exr` or `.png`) from disk along with any embedded OpenEXR AOV guides.
pub fn read_image_with_aovs(
    path: &Path,
    field: &str,
) -> Result<(LinearImage, ImageFormat, ExrAovs)> {
    let bytes = read_file_bounded(path, field, MAX_IMAGE_FILE_BYTES)?;
    let is_exr = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exr"))
        || bytes.starts_with(&EXR_MAGIC);
    if is_exr {
        let (img, aovs) = decode_exr_with_aovs(&bytes, path, field, MAX_IMAGE_PIXELS)?;
        Ok((img, ImageFormat::Exr, aovs))
    } else {
        let img = decode_png_linear(&bytes, path, field, MAX_IMAGE_PIXELS)?;
        Ok((img, ImageFormat::Png, ExrAovs::default()))
    }
}

fn read_file_bounded(path: &Path, field: &str, max_bytes: u64) -> Result<Vec<u8>> {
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
    Ok(bytes)
}

/// Decodes a PNG into normalized `0.0..=1.0` RGBA `f32` values (preserving 16-bit precision).
pub fn decode_png_linear(
    bytes: &[u8],
    path: &Path,
    field: &str,
    max_pixels: u64,
) -> Result<LinearImage> {
    let invalid = |msg: String| Error::new(Code::ImageInvalid, field, msg);
    let mut decoder = Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(Transformations::EXPAND);
    let mut reader = decoder
        .read_info()
        .map_err(|e| invalid(format!("{} is not a valid PNG: {e}", path.display())))?;
    let info = reader.info();
    let (width, height) = (info.width, info.height);
    let total_pixels = u64::from(width) * u64::from(height);
    if total_pixels == 0 {
        return Err(invalid(format!("{} has zero pixels", path.display())));
    }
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
    let pixels = total_pixels as usize;
    let rgba = match frame.bit_depth {
        png::BitDepth::Eight => expand_u8_to_f32(data, frame.color_type, pixels, path, field)?,
        png::BitDepth::Sixteen => expand_u16_to_f32(data, frame.color_type, pixels, path, field)?,
        _ => {
            return Err(invalid(format!(
                "{} has unsupported PNG bit depth {:?}",
                path.display(),
                frame.bit_depth
            )));
        }
    };
    Ok(LinearImage {
        width,
        height,
        data: rgba,
    })
}

fn expand_u8_to_f32(
    data: &[u8],
    color_type: ColorType,
    pixels: usize,
    path: &Path,
    field: &str,
) -> Result<Vec<f32>> {
    let inv = 1.0 / 255.0;
    let mut out = Vec::with_capacity(pixels * 4);
    match color_type {
        ColorType::Rgba => {
            for c in data.chunks_exact(4) {
                out.extend_from_slice(&[
                    f32::from(c[0]) * inv,
                    f32::from(c[1]) * inv,
                    f32::from(c[2]) * inv,
                    f32::from(c[3]) * inv,
                ]);
            }
        }
        ColorType::Rgb => {
            for c in data.chunks_exact(3) {
                out.extend_from_slice(&[
                    f32::from(c[0]) * inv,
                    f32::from(c[1]) * inv,
                    f32::from(c[2]) * inv,
                    1.0,
                ]);
            }
        }
        ColorType::GrayscaleAlpha => {
            for c in data.chunks_exact(2) {
                let g = f32::from(c[0]) * inv;
                out.extend_from_slice(&[g, g, g, f32::from(c[1]) * inv]);
            }
        }
        ColorType::Grayscale => {
            for &g8 in data {
                let g = f32::from(g8) * inv;
                out.extend_from_slice(&[g, g, g, 1.0]);
            }
        }
        _ => {
            return Err(Error::new(
                Code::ImageInvalid,
                field,
                format!("{} has unsupported PNG color type", path.display()),
            ));
        }
    }
    Ok(out)
}

fn expand_u16_to_f32(
    data: &[u8],
    color_type: ColorType,
    pixels: usize,
    path: &Path,
    field: &str,
) -> Result<Vec<f32>> {
    let inv = 1.0 / 65535.0;
    let read_u16 = |b: &[u8]| f32::from(u16::from_be_bytes([b[0], b[1]])) * inv;
    let mut out = Vec::with_capacity(pixels * 4);
    match color_type {
        ColorType::Rgba => {
            for c in data.chunks_exact(8) {
                out.extend_from_slice(&[
                    read_u16(&c[0..2]),
                    read_u16(&c[2..4]),
                    read_u16(&c[4..6]),
                    read_u16(&c[6..8]),
                ]);
            }
        }
        ColorType::Rgb => {
            for c in data.chunks_exact(6) {
                out.extend_from_slice(&[
                    read_u16(&c[0..2]),
                    read_u16(&c[2..4]),
                    read_u16(&c[4..6]),
                    1.0,
                ]);
            }
        }
        ColorType::GrayscaleAlpha => {
            for c in data.chunks_exact(4) {
                let g = read_u16(&c[0..2]);
                out.extend_from_slice(&[g, g, g, read_u16(&c[2..4])]);
            }
        }
        ColorType::Grayscale => {
            for c in data.chunks_exact(2) {
                let g = read_u16(&c[0..2]);
                out.extend_from_slice(&[g, g, g, 1.0]);
            }
        }
        _ => {
            return Err(Error::new(
                Code::ImageInvalid,
                field,
                format!("{} has unsupported PNG color type", path.display()),
            ));
        }
    }
    Ok(out)
}

/// Encodes an RGBA8 slice as a PNG file on disk.
pub fn write_rgba8_png(
    path: &Path,
    field: &str,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<()> {
    let file = File::create(path).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            field,
            format!("cannot create {}: {e}", path.display()),
        )
    })?;
    let mut encoder = Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| {
        Error::new(
            Code::RenderFailed,
            field,
            format!("cannot write PNG header {}: {e}", path.display()),
        )
    })?;
    writer.write_image_data(rgba).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            field,
            format!("cannot write PNG data {}: {e}", path.display()),
        )
    })
}

/// Writes an uncompressed scanline OpenEXR 2.0 RGBA `FLOAT` file to disk.
pub fn write_exr_f32(path: &Path, img: &LinearImage) -> Result<()> {
    write_exr_f32_with_aovs(path, img, &ExrAovs::default())
}

/// Writes an uncompressed scanline OpenEXR 2.0 RGBA `FLOAT` file with optional embedded AOV channels.
pub fn write_exr_f32_with_aovs(path: &Path, img: &LinearImage, aovs: &ExrAovs) -> Result<()> {
    let bytes = encode_exr_f32_with_aovs(img, aovs)?;
    let mut file = File::create(path).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("cannot create {}: {e}", path.display()),
        )
    })?;
    file.write_all(&bytes).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("cannot write {}: {e}", path.display()),
        )
    })
}

/// Encodes a [`LinearImage`] into uncompressed scanline OpenEXR 2.0 RGBA `FLOAT` bytes.
pub fn encode_exr_f32(img: &LinearImage) -> Result<Vec<u8>> {
    encode_exr_f32_with_aovs(img, &ExrAovs::default())
}

/// Encodes a [`LinearImage`] and optional `albedo.{R,G,B}` / `normal.{X,Y,Z}` AOVs into
/// uncompressed scanline OpenEXR 2.0 `FLOAT` bytes.
pub fn encode_exr_f32_with_aovs(img: &LinearImage, aovs: &ExrAovs) -> Result<Vec<u8>> {
    let w = img.width;
    let h = img.height;
    let pixels = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| Error::new(Code::RenderSizeLimit, "", "EXR image dimensions overflow"))?;
    let expected = pixels
        .checked_mul(4)
        .ok_or_else(|| Error::new(Code::RenderSizeLimit, "", "EXR image dimensions overflow"))?;
    if img.data.len() != expected || w == 0 || h == 0 {
        return Err(Error::new(
            Code::ImageInvalid,
            "",
            format!(
                "EXR buffer length {} does not match {w}x{h}x4",
                img.data.len()
            ),
        ));
    }

    let albedo = aovs.albedo.as_deref().filter(|v| v.len() == pixels);
    let normal = aovs.normal.as_deref().filter(|v| v.len() == pixels);

    // OpenEXR requires channel names sorted alphabetically (ASCII order: A, B, G, R < albedo.* < normal.*).
    let mut channel_names: Vec<&str> = vec!["A", "B", "G", "R"];
    if albedo.is_some() {
        channel_names.extend_from_slice(&["albedo.B", "albedo.G", "albedo.R"]);
    }
    if normal.is_some() {
        channel_names.extend_from_slice(&["normal.X", "normal.Y", "normal.Z"]);
    }

    let mut out = Vec::new();
    out.extend_from_slice(&EXR_MAGIC);
    // Version 2, single-part scanline (flags = 0).
    out.extend_from_slice(&2u32.to_le_bytes());

    let mut chlist = Vec::new();
    for name in &channel_names {
        chlist.extend_from_slice(name.as_bytes());
        chlist.push(0); // null terminator
        chlist.extend_from_slice(&EXR_PIXEL_FLOAT.to_le_bytes());
        chlist.push(0); // pLinear
        chlist.extend_from_slice(&[0, 0, 0]); // reserved
        chlist.extend_from_slice(&1i32.to_le_bytes()); // xSampling
        chlist.extend_from_slice(&1i32.to_le_bytes()); // ySampling
    }
    chlist.push(0); // end of chlist
    write_attr(&mut out, "channels", "chlist", &chlist);

    write_attr(
        &mut out,
        "compression",
        "compression",
        &[EXR_COMPRESSION_NONE],
    );

    let mut box2i = Vec::with_capacity(16);
    box2i.extend_from_slice(&0i32.to_le_bytes());
    box2i.extend_from_slice(&0i32.to_le_bytes());
    box2i.extend_from_slice(&((w - 1) as i32).to_le_bytes());
    box2i.extend_from_slice(&((h - 1) as i32).to_le_bytes());
    write_attr(&mut out, "dataWindow", "box2i", &box2i);
    write_attr(&mut out, "displayWindow", "box2i", &box2i);

    write_attr(&mut out, "lineOrder", "lineOrder", &[0]); // INCREASING_Y
    write_attr(&mut out, "pixelAspectRatio", "float", &1.0f32.to_le_bytes());
    write_attr(&mut out, "screenWindowCenter", "v2f", &[0u8; 8]);
    write_attr(
        &mut out,
        "screenWindowWidth",
        "float",
        &1.0f32.to_le_bytes(),
    );
    out.push(0); // end of header

    let row_data_bytes = (w as u64) * (channel_names.len() as u64) * 4;
    let chunk_size = 8u64 + row_data_bytes;
    let offset_table_pos = out.len();
    let first_chunk_offset = (offset_table_pos + (h as usize) * 8) as u64;
    for y in 0..h {
        let off = first_chunk_offset + u64::from(y) * chunk_size;
        out.extend_from_slice(&off.to_le_bytes());
    }

    let stride = (w as usize) * 4;
    for y in 0..h {
        let row_px = (y as usize) * (w as usize);
        out.extend_from_slice(&(y as i32).to_le_bytes());
        out.extend_from_slice(&(row_data_bytes as i32).to_le_bytes());
        let row = &img.data[row_px * 4..row_px * 4 + stride];
        for name in &channel_names {
            match *name {
                "A" => {
                    for x in 0..(w as usize) {
                        out.extend_from_slice(&row[x * 4 + 3].to_le_bytes());
                    }
                }
                "B" => {
                    for x in 0..(w as usize) {
                        out.extend_from_slice(&row[x * 4 + 2].to_le_bytes());
                    }
                }
                "G" => {
                    for x in 0..(w as usize) {
                        out.extend_from_slice(&row[x * 4 + 1].to_le_bytes());
                    }
                }
                "R" => {
                    for x in 0..(w as usize) {
                        out.extend_from_slice(&row[x * 4].to_le_bytes());
                    }
                }
                "albedo.B" => {
                    let a = albedo.unwrap();
                    for x in 0..(w as usize) {
                        out.extend_from_slice(&a[row_px + x][2].to_le_bytes());
                    }
                }
                "albedo.G" => {
                    let a = albedo.unwrap();
                    for x in 0..(w as usize) {
                        out.extend_from_slice(&a[row_px + x][1].to_le_bytes());
                    }
                }
                "albedo.R" => {
                    let a = albedo.unwrap();
                    for x in 0..(w as usize) {
                        out.extend_from_slice(&a[row_px + x][0].to_le_bytes());
                    }
                }
                "normal.X" => {
                    let n = normal.unwrap();
                    for x in 0..(w as usize) {
                        out.extend_from_slice(&n[row_px + x][0].to_le_bytes());
                    }
                }
                "normal.Y" => {
                    let n = normal.unwrap();
                    for x in 0..(w as usize) {
                        out.extend_from_slice(&n[row_px + x][1].to_le_bytes());
                    }
                }
                "normal.Z" => {
                    let n = normal.unwrap();
                    for x in 0..(w as usize) {
                        out.extend_from_slice(&n[row_px + x][2].to_le_bytes());
                    }
                }
                _ => unreachable!(),
            }
        }
    }
    Ok(out)
}

fn write_attr(out: &mut Vec<u8>, name: &str, ty: &str, value: &[u8]) {
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out.extend_from_slice(ty.as_bytes());
    out.push(0);
    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
    out.extend_from_slice(value);
}

#[derive(Debug)]
struct ExrChannel {
    name: String,
    pixel_type: i32,
}

/// Decodes an uncompressed scanline OpenEXR 2.0 image (HALF or FLOAT channels) into RGBA `f32`.
pub fn decode_exr(bytes: &[u8], path: &Path, field: &str, max_pixels: u64) -> Result<LinearImage> {
    let (img, _) = decode_exr_with_aovs(bytes, path, field, max_pixels)?;
    Ok(img)
}

/// Decodes an uncompressed scanline OpenEXR 2.0 image along with optional `albedo.*` / `normal.*` AOVs.
pub fn decode_exr_with_aovs(
    bytes: &[u8],
    path: &Path,
    field: &str,
    max_pixels: u64,
) -> Result<(LinearImage, ExrAovs)> {
    let invalid = |msg: String| Error::new(Code::ImageInvalid, field, msg);
    if bytes.len() < 9 || bytes[0..4] != EXR_MAGIC {
        return Err(invalid(format!(
            "{} is not a valid OpenEXR file",
            path.display()
        )));
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if (version & 0xff) != 2 {
        return Err(invalid(format!(
            "{} uses unsupported OpenEXR version {}",
            path.display(),
            version & 0xff
        )));
    }
    // Reject tiled (0x200), deep (0x800), and multipart (0x1000).
    if (version & (0x200 | 0x800 | 0x1000)) != 0 {
        return Err(invalid(format!(
            "{} uses unsupported OpenEXR features (tiled/deep/multipart)",
            path.display()
        )));
    }

    let mut pos = 8usize;
    let mut channels: Option<Vec<ExrChannel>> = None;
    let mut compression: Option<u8> = None;
    let mut data_window: Option<(i32, i32, i32, i32)> = None;

    while pos < bytes.len() {
        let name = read_cstr(bytes, &mut pos, path, field)?;
        if name.is_empty() {
            break;
        }
        let ty = read_cstr(bytes, &mut pos, path, field)?;
        if pos + 4 > bytes.len() {
            return Err(invalid(format!(
                "{} has truncated EXR attribute size",
                path.display()
            )));
        }
        let size = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        pos += 4;
        if pos.checked_add(size).is_none_or(|end| end > bytes.len()) {
            return Err(invalid(format!(
                "{} has truncated EXR attribute value",
                path.display()
            )));
        }
        let val = &bytes[pos..pos + size];
        pos += size;

        match (name.as_str(), ty.as_str()) {
            ("channels", "chlist") => channels = Some(parse_chlist(val, path, field)?),
            ("compression", "compression") if val.len() == 1 => compression = Some(val[0]),
            ("dataWindow", "box2i") if val.len() == 16 => {
                let x_min = i32::from_le_bytes([val[0], val[1], val[2], val[3]]);
                let y_min = i32::from_le_bytes([val[4], val[5], val[6], val[7]]);
                let x_max = i32::from_le_bytes([val[8], val[9], val[10], val[11]]);
                let y_max = i32::from_le_bytes([val[12], val[13], val[14], val[15]]);
                data_window = Some((x_min, y_min, x_max, y_max));
            }
            _ => {}
        }
    }

    if compression != Some(EXR_COMPRESSION_NONE) {
        return Err(invalid(format!(
            "{} uses unsupported OpenEXR compression {:?} (only uncompressed scanline is supported)",
            path.display(),
            compression
        )));
    }
    let channels = channels.ok_or_else(|| {
        invalid(format!(
            "{} is missing EXR channels attribute",
            path.display()
        ))
    })?;
    let (x_min, y_min, x_max, y_max) = data_window.ok_or_else(|| {
        invalid(format!(
            "{} is missing EXR dataWindow attribute",
            path.display()
        ))
    })?;
    if x_max < x_min || y_max < y_min {
        return Err(invalid(format!(
            "{} has invalid EXR dataWindow",
            path.display()
        )));
    }
    let width_i = i64::from(x_max) - i64::from(x_min) + 1;
    let height_i = i64::from(y_max) - i64::from(y_min) + 1;
    let total_pixels = (width_i as u64).saturating_mul(height_i as u64);
    if width_i <= 0 || height_i <= 0 || total_pixels > max_pixels {
        return Err(Error::new(
            Code::LimitExceeded,
            field,
            format!(
                "{} has {width_i}x{height_i} pixels; limit is {max_pixels}",
                path.display()
            ),
        ));
    }
    let width = width_i as u32;
    let height = height_i as u32;

    let mut row_bytes = 0usize;
    for ch in &channels {
        let sz = match ch.pixel_type {
            EXR_PIXEL_HALF => 2usize,
            EXR_PIXEL_FLOAT => 4usize,
            other => {
                return Err(invalid(format!(
                    "{} has unsupported EXR channel type {other} for {}",
                    path.display(),
                    ch.name
                )));
            }
        };
        row_bytes =
            row_bytes
                .checked_add((width as usize).checked_mul(sz).ok_or_else(|| {
                    Error::new(Code::LimitExceeded, field, "EXR row size overflow")
                })?)
                .ok_or_else(|| Error::new(Code::LimitExceeded, field, "EXR row size overflow"))?;
    }

    let offset_count = height as usize;
    let table_bytes = offset_count
        .checked_mul(8)
        .ok_or_else(|| Error::new(Code::LimitExceeded, field, "EXR offset table overflow"))?;
    let table_end = pos
        .checked_add(table_bytes)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| invalid(format!("{} has truncated EXR offset table", path.display())))?;

    // Check minimum scanline chunk bytes before allocating the output buffer.
    let chunk_min_bytes = 8usize
        .checked_add(row_bytes)
        .and_then(|c| c.checked_mul(offset_count))
        .ok_or_else(|| Error::new(Code::LimitExceeded, field, "EXR scanline size overflow"))?;
    if bytes.len() - table_end < chunk_min_bytes {
        return Err(invalid(format!(
            "{} is truncated: expected at least {chunk_min_bytes} bytes of scanline data",
            path.display()
        )));
    }

    let mut offsets = Vec::with_capacity(offset_count);
    for i in 0..offset_count {
        let o = pos + i * 8;
        let off_u64 = u64::from_le_bytes([
            bytes[o],
            bytes[o + 1],
            bytes[o + 2],
            bytes[o + 3],
            bytes[o + 4],
            bytes[o + 5],
            bytes[o + 6],
            bytes[o + 7],
        ]);
        let off = usize::try_from(off_u64).map_err(|_| {
            invalid(format!(
                "{} has out-of-bounds EXR scanline offset",
                path.display()
            ))
        })?;
        offsets.push(off);
    }

    let pixels_usize = total_pixels as usize;
    let mut out = vec![0.0f32; pixels_usize * 4];
    for px in out.chunks_exact_mut(4) {
        px[3] = 1.0;
    }

    let has_albedo = channels.iter().any(|c| c.name == "albedo.R")
        && channels.iter().any(|c| c.name == "albedo.G")
        && channels.iter().any(|c| c.name == "albedo.B");
    let has_normal = channels.iter().any(|c| c.name == "normal.X")
        && channels.iter().any(|c| c.name == "normal.Y")
        && channels.iter().any(|c| c.name == "normal.Z");
    let mut albedo_buf = has_albedo.then(|| vec![[0.0f32; 3]; pixels_usize]);
    let mut normal_buf = has_normal.then(|| vec![[0.0f32; 3]; pixels_usize]);

    let w = width as usize;
    let row_stride = w * 4;
    for off in offsets {
        if off.checked_add(8).is_none_or(|end| end > bytes.len()) {
            return Err(invalid(format!(
                "{} has out-of-bounds EXR scanline offset",
                path.display()
            )));
        }
        let y = i32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        let data_size_i = i32::from_le_bytes([
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ]);
        if data_size_i < 0 {
            return Err(invalid(format!(
                "{} has negative EXR scanline size",
                path.display()
            )));
        }
        let data_size = data_size_i as usize;
        if y < y_min || y > y_max || data_size != row_bytes {
            return Err(invalid(format!(
                "{} has invalid EXR scanline chunk",
                path.display()
            )));
        }
        let start = off + 8;
        if start
            .checked_add(data_size)
            .is_none_or(|end| end > bytes.len())
        {
            return Err(invalid(format!(
                "{} has truncated EXR scanline data",
                path.display()
            )));
        }
        let row_idx = (y - y_min) as usize;
        let row_px = row_idx * w;
        let mut cur = start;
        for ch in &channels {
            enum Target {
                Rgba(usize),
                Albedo(usize),
                Normal(usize),
                Skip,
            }
            let target = match ch.name.as_str() {
                "R" | "color.R" => Target::Rgba(0),
                "G" | "color.G" => Target::Rgba(1),
                "B" | "color.B" => Target::Rgba(2),
                "A" | "color.A" => Target::Rgba(3),
                "albedo.R" if has_albedo => Target::Albedo(0),
                "albedo.G" if has_albedo => Target::Albedo(1),
                "albedo.B" if has_albedo => Target::Albedo(2),
                "normal.X" if has_normal => Target::Normal(0),
                "normal.Y" if has_normal => Target::Normal(1),
                "normal.Z" if has_normal => Target::Normal(2),
                _ => Target::Skip,
            };
            let write_val = |out: &mut [f32],
                             albedo_buf: &mut Option<Vec<[f32; 3]>>,
                             normal_buf: &mut Option<Vec<[f32; 3]>>,
                             x: usize,
                             val: f32| match target {
                Target::Rgba(d) => out[row_idx * row_stride + x * 4 + d] = val,
                Target::Albedo(d) => {
                    if let Some(a) = albedo_buf.as_mut() {
                        a[row_px + x][d] = val;
                    }
                }
                Target::Normal(d) => {
                    if let Some(n) = normal_buf.as_mut() {
                        n[row_px + x][d] = val;
                    }
                }
                Target::Skip => {}
            };
            match ch.pixel_type {
                EXR_PIXEL_HALF => {
                    for x in 0..w {
                        let hbits =
                            u16::from_le_bytes([bytes[cur + x * 2], bytes[cur + x * 2 + 1]]);
                        write_val(
                            &mut out,
                            &mut albedo_buf,
                            &mut normal_buf,
                            x,
                            f16_to_f32(hbits),
                        );
                    }
                    cur += w * 2;
                }
                EXR_PIXEL_FLOAT => {
                    for x in 0..w {
                        let o = cur + x * 4;
                        let val = f32::from_le_bytes([
                            bytes[o],
                            bytes[o + 1],
                            bytes[o + 2],
                            bytes[o + 3],
                        ]);
                        write_val(&mut out, &mut albedo_buf, &mut normal_buf, x, val);
                    }
                    cur += w * 4;
                }
                _ => unreachable!(),
            }
        }
    }

    Ok((
        LinearImage {
            width,
            height,
            data: out,
        },
        ExrAovs {
            albedo: albedo_buf,
            normal: normal_buf,
        },
    ))
}

fn read_cstr(bytes: &[u8], pos: &mut usize, path: &Path, field: &str) -> Result<String> {
    let start = *pos;
    let end = bytes[start..]
        .iter()
        .position(|&b| b == 0)
        .map(|i| start + i)
        .ok_or_else(|| {
            Error::new(
                Code::ImageInvalid,
                field,
                format!("{} has unterminated EXR string", path.display()),
            )
        })?;
    *pos = end + 1;
    std::str::from_utf8(&bytes[start..end])
        .map(ToOwned::to_owned)
        .map_err(|_| {
            Error::new(
                Code::ImageInvalid,
                field,
                format!("{} has non-UTF8 EXR string", path.display()),
            )
        })
}

fn parse_chlist(val: &[u8], path: &Path, field: &str) -> Result<Vec<ExrChannel>> {
    let mut pos = 0usize;
    let mut channels = Vec::new();
    while pos < val.len() {
        let name = read_cstr(val, &mut pos, path, field)?;
        if name.is_empty() {
            break;
        }
        if pos + 16 > val.len() {
            return Err(Error::new(
                Code::ImageInvalid,
                field,
                format!("{} has truncated EXR channel entry", path.display()),
            ));
        }
        let pixel_type = i32::from_le_bytes([val[pos], val[pos + 1], val[pos + 2], val[pos + 3]]);
        let x_sampling =
            i32::from_le_bytes([val[pos + 8], val[pos + 9], val[pos + 10], val[pos + 11]]);
        let y_sampling =
            i32::from_le_bytes([val[pos + 12], val[pos + 13], val[pos + 14], val[pos + 15]]);
        if x_sampling != 1 || y_sampling != 1 {
            return Err(Error::new(
                Code::ImageInvalid,
                field,
                format!(
                    "{} has unsupported EXR channel sampling ({x_sampling}, {y_sampling}) for {name}",
                    path.display()
                ),
            ));
        }
        pos += 16;
        channels.push(ExrChannel { name, pixel_type });
    }
    if channels.is_empty() {
        return Err(Error::new(
            Code::ImageInvalid,
            field,
            format!("{} has empty EXR channel list", path.display()),
        ));
    }
    Ok(channels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_round_trips_common_values_and_specials() {
        for v in [0.0f32, -0.0, 0.5, 1.0, -2.5, 65504.0] {
            let back = f16_to_f32(f32_to_f16(v));
            assert!((back - v).abs() < 1e-3, "v={v} back={back}");
        }
        assert!(f16_to_f32(f32_to_f16(f32::INFINITY)).is_infinite());
        assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
        // Subnormal half.
        let sub = f16_to_f32(1);
        assert!(sub > 0.0 && sub < 1e-6);
    }

    #[test]
    fn exr_f32_round_trips_exact() {
        let img = LinearImage {
            width: 2,
            height: 2,
            data: vec![
                0.5, 0.25, 0.75, 1.0, 1.5, 0.0, 2.25, 0.5, 0.1, 0.2, 0.3, 1.0, 0.6, 0.6, 0.6, 1.0,
            ],
        };
        let bytes = encode_exr_f32(&img).unwrap();
        let decoded = decode_exr(&bytes, Path::new("t.exr"), "/a", MAX_IMAGE_PIXELS).unwrap();
        assert_eq!(decoded, img);
    }

    #[test]
    fn decode_exr_rejects_truncated_large_dimensions_and_subsampling() {
        // Craft a minimal valid header claiming 8192x8192 with no scanline payload.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&EXR_MAGIC);
        bytes.extend_from_slice(&2u32.to_le_bytes());
        let mut chlist = Vec::new();
        chlist.extend_from_slice(b"R\0");
        chlist.extend_from_slice(&EXR_PIXEL_FLOAT.to_le_bytes());
        chlist.extend_from_slice(&[0, 0, 0, 0]);
        chlist.extend_from_slice(&1i32.to_le_bytes());
        chlist.extend_from_slice(&1i32.to_le_bytes());
        chlist.push(0);
        write_attr(&mut bytes, "channels", "chlist", &chlist);
        write_attr(
            &mut bytes,
            "compression",
            "compression",
            &[EXR_COMPRESSION_NONE],
        );
        let mut box2i = Vec::new();
        box2i.extend_from_slice(&0i32.to_le_bytes());
        box2i.extend_from_slice(&0i32.to_le_bytes());
        box2i.extend_from_slice(&8191i32.to_le_bytes());
        box2i.extend_from_slice(&8191i32.to_le_bytes());
        write_attr(&mut bytes, "dataWindow", "box2i", &box2i);
        bytes.push(0);
        let err = decode_exr(&bytes, Path::new("bomb.exr"), "/a", MAX_IMAGE_PIXELS).unwrap_err();
        assert_eq!(err.code, Code::ImageInvalid);

        // Craft a 1x1 EXR with xSampling = 2 (unsupported subsampling).
        let mut sub_bytes = Vec::new();
        sub_bytes.extend_from_slice(&EXR_MAGIC);
        sub_bytes.extend_from_slice(&2u32.to_le_bytes());
        let mut sub_chlist = Vec::new();
        sub_chlist.extend_from_slice(b"R\0");
        sub_chlist.extend_from_slice(&EXR_PIXEL_FLOAT.to_le_bytes());
        sub_chlist.extend_from_slice(&[0, 0, 0, 0]);
        sub_chlist.extend_from_slice(&2i32.to_le_bytes());
        sub_chlist.extend_from_slice(&1i32.to_le_bytes());
        sub_chlist.push(0);
        write_attr(&mut sub_bytes, "channels", "chlist", &sub_chlist);
        write_attr(
            &mut sub_bytes,
            "compression",
            "compression",
            &[EXR_COMPRESSION_NONE],
        );
        let mut tiny_box = Vec::new();
        tiny_box.extend_from_slice(&0i32.to_le_bytes());
        tiny_box.extend_from_slice(&0i32.to_le_bytes());
        tiny_box.extend_from_slice(&0i32.to_le_bytes());
        tiny_box.extend_from_slice(&0i32.to_le_bytes());
        write_attr(&mut sub_bytes, "dataWindow", "box2i", &tiny_box);
        sub_bytes.push(0);
        let err = decode_exr(&sub_bytes, Path::new("sub.exr"), "/a", MAX_IMAGE_PIXELS).unwrap_err();
        assert_eq!(err.code, Code::ImageInvalid);
        assert!(
            err.message.contains("channel sampling"),
            "unexpected error: {err}"
        );
    }
}
