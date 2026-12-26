//! Image header prechecks and pure safe Rust decoders for PNG, JPEG, Radiance HDR, and OpenEXR.
//!
//! Every decoder inspects the format header and calls [`check_texture_dimensions`] **before**
//! allocating any pixel buffer. Oversized images immediately return `texture.size_limit`;
//! corrupt or truncated files return `texture.decode_failed`.
use super::{DecodedTexture, FloatImage, srgb_byte_to_linear_f32};
use formora_core::error::{Code, Error};
use formora_core::image::srgb_to_linear;
use formora_core::texture::{TextureColorSpace, TextureFormat, check_texture_dimensions};
use std::io::Cursor;

/// Detects image format from magic bytes and decodes to linear RGBA `FloatImage`.
pub fn decode_image(
    bytes: &[u8],
    color_space: TextureColorSpace,
    path: &str,
) -> Result<DecodedTexture, Error> {
    let format = detect_format(bytes).ok_or_else(|| {
        Error::new(
            Code::TextureDecodeFailed,
            path,
            "unrecognized or corrupt image file header",
        )
        .hint("supported formats are PNG, baseline JPEG, Radiance HDR, and uncompressed OpenEXR")
    })?;
    let image = match format {
        TextureFormat::Png => decode_png(bytes, color_space, path)?,
        TextureFormat::Jpeg => decode_jpeg(bytes, color_space, path)?,
        TextureFormat::Hdr => decode_hdr(bytes, path)?,
        TextureFormat::Exr => decode_exr(bytes, path)?,
    };
    Ok(DecodedTexture { format, image })
}

/// Detects format strictly from magic bytes without allocating.
pub fn detect_format(bytes: &[u8]) -> Option<TextureFormat> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some(TextureFormat::Png)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(TextureFormat::Jpeg)
    } else if bytes.starts_with(b"#?RADIANCE") || bytes.starts_with(b"#?RGBE") {
        Some(TextureFormat::Hdr)
    } else if bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01]) {
        Some(TextureFormat::Exr)
    } else {
        None
    }
}

fn decode_err(path: &str, msg: impl Into<String>) -> Error {
    Error::new(Code::TextureDecodeFailed, path, msg)
}

#[inline]
fn apply_color_space_rgb(v: f32, color_space: TextureColorSpace) -> f32 {
    if color_space == TextureColorSpace::Srgb {
        srgb_to_linear(f64::from(v)) as f32
    } else {
        v
    }
}

// ---------------------------------------------------------------------------
// PNG (8-bit and 16-bit) via existing `png` crate
// ---------------------------------------------------------------------------

fn decode_png(
    bytes: &[u8],
    color_space: TextureColorSpace,
    path: &str,
) -> Result<FloatImage, Error> {
    // Precheck raw IHDR chunk before even handing bytes to the decoder.
    if bytes.len() < 33 {
        return Err(decode_err(path, "PNG file is truncated before IHDR"));
    }
    let ihdr_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if ihdr_len < 13 || &bytes[12..16] != b"IHDR" {
        return Err(decode_err(path, "PNG missing valid IHDR chunk"));
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    let bit_depth = bytes[24];
    // Decoded linear RGBA f32 buffer is 16 bytes/pixel; also check raw 8-byte/pixel RGBA16 limit.
    let raw_bpp: u64 = if bit_depth == 16 { 8 } else { 4 };
    check_texture_dimensions(width, height, raw_bpp, path)?;
    check_texture_dimensions(width, height, 16, path)?;

    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    if bit_depth == 16 {
        decoder.set_transformations(png::Transformations::EXPAND);
    }
    let mut reader = decoder
        .read_info()
        .map_err(|e| decode_err(path, format!("PNG header error: {e}")))?;
    let info = reader.info();
    check_texture_dimensions(info.width, info.height, 16, path)?;

    let out_size = reader
        .output_buffer_size()
        .ok_or_else(|| decode_err(path, "PNG output buffer size overflow"))?;
    let mut buf = vec![0u8; out_size];
    let frame = reader
        .next_frame(&mut buf)
        .map_err(|e| decode_err(path, format!("PNG decode error: {e}")))?;
    let data = &buf[..frame.buffer_size()];
    let pixel_count = (frame.width as usize) * (frame.height as usize);
    let mut pixels = vec![0.0_f32; pixel_count * 4];

    match frame.bit_depth {
        png::BitDepth::Eight => match frame.color_type {
            png::ColorType::Rgba => {
                for (i, px) in data.chunks_exact(4).enumerate().take(pixel_count) {
                    let o = i * 4;
                    pixels[o] = if color_space == TextureColorSpace::Srgb {
                        srgb_byte_to_linear_f32(px[0])
                    } else {
                        f32::from(px[0]) / 255.0
                    };
                    pixels[o + 1] = if color_space == TextureColorSpace::Srgb {
                        srgb_byte_to_linear_f32(px[1])
                    } else {
                        f32::from(px[1]) / 255.0
                    };
                    pixels[o + 2] = if color_space == TextureColorSpace::Srgb {
                        srgb_byte_to_linear_f32(px[2])
                    } else {
                        f32::from(px[2]) / 255.0
                    };
                    pixels[o + 3] = f32::from(px[3]) / 255.0;
                }
            }
            png::ColorType::Rgb => {
                for (i, px) in data.chunks_exact(3).enumerate().take(pixel_count) {
                    let o = i * 4;
                    pixels[o] = if color_space == TextureColorSpace::Srgb {
                        srgb_byte_to_linear_f32(px[0])
                    } else {
                        f32::from(px[0]) / 255.0
                    };
                    pixels[o + 1] = if color_space == TextureColorSpace::Srgb {
                        srgb_byte_to_linear_f32(px[1])
                    } else {
                        f32::from(px[1]) / 255.0
                    };
                    pixels[o + 2] = if color_space == TextureColorSpace::Srgb {
                        srgb_byte_to_linear_f32(px[2])
                    } else {
                        f32::from(px[2]) / 255.0
                    };
                    pixels[o + 3] = 1.0;
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for (i, px) in data.chunks_exact(2).enumerate().take(pixel_count) {
                    let o = i * 4;
                    let g = if color_space == TextureColorSpace::Srgb {
                        srgb_byte_to_linear_f32(px[0])
                    } else {
                        f32::from(px[0]) / 255.0
                    };
                    pixels[o] = g;
                    pixels[o + 1] = g;
                    pixels[o + 2] = g;
                    pixels[o + 3] = f32::from(px[1]) / 255.0;
                }
            }
            png::ColorType::Grayscale => {
                for (i, &g_u8) in data.iter().enumerate().take(pixel_count) {
                    let o = i * 4;
                    let g = if color_space == TextureColorSpace::Srgb {
                        srgb_byte_to_linear_f32(g_u8)
                    } else {
                        f32::from(g_u8) / 255.0
                    };
                    pixels[o] = g;
                    pixels[o + 1] = g;
                    pixels[o + 2] = g;
                    pixels[o + 3] = 1.0;
                }
            }
            other => {
                return Err(decode_err(
                    path,
                    format!("unsupported expanded PNG color type {other:?}"),
                ));
            }
        },
        png::BitDepth::Sixteen => {
            let sample_f32 =
                |s: &[u8]| -> f32 { f32::from(u16::from_be_bytes([s[0], s[1]])) / 65535.0 };
            match frame.color_type {
                png::ColorType::Rgba => {
                    for (i, px) in data.chunks_exact(8).enumerate().take(pixel_count) {
                        let o = i * 4;
                        pixels[o] = apply_color_space_rgb(sample_f32(&px[0..2]), color_space);
                        pixels[o + 1] = apply_color_space_rgb(sample_f32(&px[2..4]), color_space);
                        pixels[o + 2] = apply_color_space_rgb(sample_f32(&px[4..6]), color_space);
                        pixels[o + 3] = sample_f32(&px[6..8]);
                    }
                }
                png::ColorType::Rgb => {
                    for (i, px) in data.chunks_exact(6).enumerate().take(pixel_count) {
                        let o = i * 4;
                        pixels[o] = apply_color_space_rgb(sample_f32(&px[0..2]), color_space);
                        pixels[o + 1] = apply_color_space_rgb(sample_f32(&px[2..4]), color_space);
                        pixels[o + 2] = apply_color_space_rgb(sample_f32(&px[4..6]), color_space);
                        pixels[o + 3] = 1.0;
                    }
                }
                png::ColorType::GrayscaleAlpha => {
                    for (i, px) in data.chunks_exact(4).enumerate().take(pixel_count) {
                        let o = i * 4;
                        let g = apply_color_space_rgb(sample_f32(&px[0..2]), color_space);
                        pixels[o] = g;
                        pixels[o + 1] = g;
                        pixels[o + 2] = g;
                        pixels[o + 3] = sample_f32(&px[2..4]);
                    }
                }
                png::ColorType::Grayscale => {
                    for (i, px) in data.chunks_exact(2).enumerate().take(pixel_count) {
                        let o = i * 4;
                        let g = apply_color_space_rgb(sample_f32(&px[0..2]), color_space);
                        pixels[o] = g;
                        pixels[o + 1] = g;
                        pixels[o + 2] = g;
                        pixels[o + 3] = 1.0;
                    }
                }
                other => {
                    return Err(decode_err(
                        path,
                        format!("unsupported 16-bit PNG color type {other:?}"),
                    ));
                }
            }
        }
        other => {
            return Err(decode_err(
                path,
                format!("unsupported PNG bit depth {other:?}"),
            ));
        }
    }

    Ok(FloatImage {
        width: frame.width,
        height: frame.height,
        pixels,
    })
}

// ---------------------------------------------------------------------------
// Clean-room Baseline DCT JPEG decoder (SOF0, DQT, DHT, SOS)
// ---------------------------------------------------------------------------

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[derive(Default)]
struct HuffTable {
    codes: Vec<(u32, u8, u8)>, // (code, bit_len, symbol)
}

impl HuffTable {
    fn from_counts(counts: &[u8; 16], symbols: &[u8]) -> Self {
        let mut codes = Vec::with_capacity(symbols.len());
        let mut code = 0u32;
        let mut idx = 0usize;
        for (len_idx, &count) in counts.iter().enumerate() {
            let bit_len = (len_idx + 1) as u8;
            for _ in 0..count {
                if idx < symbols.len() {
                    codes.push((code, bit_len, symbols[idx]));
                    idx += 1;
                }
                code += 1;
            }
            code <<= 1;
        }
        Self { codes }
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Option<u8> {
        let mut code = 0u32;
        for len in 1..=16u8 {
            code = (code << 1) | u32::from(br.read_bit()?);
            for &(c, l, sym) in &self.codes {
                if l == len && c == code {
                    return Some(sym);
                }
            }
        }
        None
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    bits: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8], start: usize) -> Self {
        Self {
            data,
            pos: start,
            buf: 0,
            bits: 0,
        }
    }

    fn read_bit(&mut self) -> Option<u8> {
        if self.bits == 0 {
            if self.pos >= self.data.len() {
                return None;
            }
            let b = self.data[self.pos];
            self.pos += 1;
            if b == 0xff {
                if self.pos < self.data.len() && self.data[self.pos] == 0x00 {
                    self.pos += 1;
                } else {
                    // Encountered marker (e.g. EOI / RST)
                    self.pos -= 1;
                    return None;
                }
            }
            self.buf = u32::from(b);
            self.bits = 8;
        }
        self.bits -= 1;
        Some(((self.buf >> self.bits) & 1) as u8)
    }

    fn read_bits(&mut self, n: u8) -> Option<i32> {
        let mut val = 0i32;
        for _ in 0..n {
            val = (val << 1) | i32::from(self.read_bit()?);
        }
        Some(val)
    }

    fn receive_extend(&mut self, n: u8) -> Option<i32> {
        if n == 0 {
            return Some(0);
        }
        let v = self.read_bits(n)?;
        let half = 1i32 << (n - 1);
        if v < half {
            Some(v - (2 * half - 1))
        } else {
            Some(v)
        }
    }
}

fn idct_8x8(block: &[f64; 64], out: &mut [f64; 64]) {
    let pi_16 = std::f64::consts::PI / 16.0;
    let inv_sqrt2 = std::f64::consts::FRAC_1_SQRT_2;
    let mut tmp = [0.0_f64; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0;
            for u in 0..8 {
                let cu = if u == 0 { inv_sqrt2 } else { 1.0 };
                let cos_x = libm::cos(((2 * x + 1) * u) as f64 * pi_16);
                sum += cu * block[y * 8 + u] * cos_x;
            }
            tmp[y * 8 + x] = 0.5 * sum;
        }
    }
    for x in 0..8 {
        for y in 0..8 {
            let mut sum = 0.0;
            for v in 0..8 {
                let cv = if v == 0 { inv_sqrt2 } else { 1.0 };
                let cos_y = libm::cos(((2 * y + 1) * v) as f64 * pi_16);
                sum += cv * tmp[v * 8 + x] * cos_y;
            }
            out[y * 8 + x] = (0.5 * sum + 128.0).clamp(0.0, 255.0);
        }
    }
}

#[derive(Clone, Copy)]
struct JpegComp {
    id: u8,
    h_samp: u8,
    v_samp: u8,
    qtable: usize,
    dc_table: usize,
    ac_table: usize,
}

fn decode_jpeg(
    bytes: &[u8],
    color_space: TextureColorSpace,
    path: &str,
) -> Result<FloatImage, Error> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return Err(decode_err(path, "JPEG missing SOI marker"));
    }
    let mut qtables = [[1u16; 64]; 4];
    let mut dc_tables: [Option<HuffTable>; 4] = Default::default();
    let mut ac_tables: [Option<HuffTable>; 4] = Default::default();
    let mut width = 0u32;
    let mut height = 0u32;
    let mut comps: Vec<JpegComp> = Vec::new();
    let mut pos = 2usize;
    let mut sos_start = None;

    while pos + 1 < bytes.len() {
        if bytes[pos] != 0xff {
            pos += 1;
            continue;
        }
        while pos < bytes.len() && bytes[pos] == 0xff {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xd9 {
            break;
        }
        if marker == 0x00 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        if pos + 2 > bytes.len() {
            return Err(decode_err(path, "JPEG truncated segment length"));
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[pos], bytes[pos + 1]]));
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return Err(decode_err(path, "JPEG invalid segment length"));
        }
        let seg = &bytes[pos + 2..pos + seg_len];
        pos += seg_len;

        match marker {
            0xdb => {
                // DQT
                let mut i = 0;
                while i < seg.len() {
                    let info = seg[i];
                    i += 1;
                    let prec = info >> 4;
                    let id = usize::from(info & 0x0f);
                    if id >= 4 {
                        return Err(decode_err(path, "JPEG DQT table index out of range"));
                    }
                    if prec == 0 {
                        if i + 64 > seg.len() {
                            return Err(decode_err(path, "JPEG truncated DQT"));
                        }
                        for (k, &zz) in ZIGZAG.iter().enumerate() {
                            qtables[id][zz] = u16::from(seg[i + k]);
                        }
                        i += 64;
                    } else if prec == 1 {
                        if i + 128 > seg.len() {
                            return Err(decode_err(path, "JPEG truncated 16-bit DQT"));
                        }
                        for (k, &zz) in ZIGZAG.iter().enumerate() {
                            qtables[id][zz] =
                                u16::from_be_bytes([seg[i + k * 2], seg[i + k * 2 + 1]]);
                        }
                        i += 128;
                    } else {
                        return Err(decode_err(path, "JPEG unsupported DQT precision"));
                    }
                }
            }
            0xc4 => {
                // DHT
                let mut i = 0;
                while i < seg.len() {
                    if i + 17 > seg.len() {
                        return Err(decode_err(path, "JPEG truncated DHT"));
                    }
                    let info = seg[i];
                    let class = info >> 4;
                    let id = usize::from(info & 0x0f);
                    if id >= 4 {
                        return Err(decode_err(path, "JPEG DHT table index out of range"));
                    }
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(&seg[i + 1..i + 17]);
                    let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
                    i += 17;
                    if i + total > seg.len() {
                        return Err(decode_err(path, "JPEG truncated DHT symbols"));
                    }
                    let table = HuffTable::from_counts(&counts, &seg[i..i + total]);
                    i += total;
                    if class == 0 {
                        dc_tables[id] = Some(table);
                    } else {
                        ac_tables[id] = Some(table);
                    }
                }
            }
            0xc0 => {
                // SOF0 baseline DCT
                if seg.len() < 6 {
                    return Err(decode_err(path, "JPEG truncated SOF0"));
                }
                let prec = seg[0];
                if prec != 8 {
                    return Err(decode_err(path, "JPEG only supports 8-bit baseline DCT"));
                }
                height = u32::from(u16::from_be_bytes([seg[1], seg[2]]));
                width = u32::from(u16::from_be_bytes([seg[3], seg[4]]));
                check_texture_dimensions(width, height, 16, path)?;
                let ncomp = usize::from(seg[5]);
                if (ncomp != 1 && ncomp != 3) || seg.len() < 6 + ncomp * 3 {
                    return Err(decode_err(path, "JPEG unsupported component count"));
                }
                comps.clear();
                for c in 0..ncomp {
                    let base = 6 + c * 3;
                    let samp = seg[base + 1];
                    let qt = usize::from(seg[base + 2]);
                    if qt >= 4 {
                        return Err(decode_err(
                            path,
                            "JPEG quantization table index out of range",
                        ));
                    }
                    comps.push(JpegComp {
                        id: seg[base],
                        h_samp: (samp >> 4).max(1),
                        v_samp: (samp & 0x0f).max(1),
                        qtable: qt,
                        dc_table: 0,
                        ac_table: 0,
                    });
                }
            }
            0xc1..=0xc3 | 0xc5..=0xcf => {
                return Err(decode_err(
                    path,
                    "JPEG only baseline DCT (SOF0) is supported",
                ));
            }
            0xda => {
                // SOS
                if seg.is_empty() {
                    return Err(decode_err(path, "JPEG truncated SOS"));
                }
                let n = usize::from(seg[0]);
                if seg.len() < 1 + n * 2 + 3 {
                    return Err(decode_err(path, "JPEG invalid SOS length"));
                }
                for s in 0..n {
                    let cid = seg[1 + s * 2];
                    let tbl = seg[2 + s * 2];
                    let dc_id = usize::from(tbl >> 4);
                    let ac_id = usize::from(tbl & 0x0f);
                    if dc_id >= 4 || ac_id >= 4 {
                        return Err(decode_err(path, "JPEG Huffman table index out of range"));
                    }
                    if let Some(comp) = comps.iter_mut().find(|c| c.id == cid) {
                        comp.dc_table = dc_id;
                        comp.ac_table = ac_id;
                    }
                }
                sos_start = Some(pos);
                break;
            }
            _ => {}
        }
    }

    let scan_start = sos_start.ok_or_else(|| decode_err(path, "JPEG missing SOS segment"))?;
    if width == 0 || height == 0 || comps.is_empty() {
        return Err(decode_err(path, "JPEG missing SOF0 header"));
    }
    // Validate Huffman tables exist BEFORE allocating pixel buffer.
    for comp in &comps {
        if dc_tables[comp.dc_table].is_none() || ac_tables[comp.ac_table].is_none() {
            return Err(decode_err(path, "JPEG missing required Huffman table"));
        }
    }
    let max_h = comps
        .iter()
        .map(|c| usize::from(c.h_samp))
        .max()
        .unwrap_or(1);
    let max_v = comps
        .iter()
        .map(|c| usize::from(c.v_samp))
        .max()
        .unwrap_or(1);
    let mcu_w = max_h * 8;
    let mcu_h = max_v * 8;
    let mcus_x = (width as usize).div_ceil(mcu_w);
    let mcus_y = (height as usize).div_ceil(mcu_h);

    let mut pixels = vec![0.0_f32; (width as usize) * (height as usize) * 4];
    for p in pixels.chunks_exact_mut(4) {
        p[3] = 1.0;
    }

    let mut br = BitReader::new(bytes, scan_start);
    let mut dc_pred = vec![0i32; comps.len()];

    for my in 0..mcus_y {
        for mx in 0..mcus_x {
            let mut mcu_planes: Vec<Vec<f64>> = Vec::with_capacity(comps.len());
            for (ci, comp) in comps.iter().enumerate() {
                let dc_t = dc_tables[comp.dc_table]
                    .as_ref()
                    .ok_or_else(|| decode_err(path, "JPEG missing DC Huffman table"))?;
                let ac_t = ac_tables[comp.ac_table]
                    .as_ref()
                    .ok_or_else(|| decode_err(path, "JPEG missing AC Huffman table"))?;
                let qt = &qtables[comp.qtable];
                let pw = usize::from(comp.h_samp) * 8;
                let ph = usize::from(comp.v_samp) * 8;
                let mut plane = vec![0.0_f64; pw * ph];

                for bv in 0..usize::from(comp.v_samp) {
                    for bh in 0..usize::from(comp.h_samp) {
                        let mut coeffs = [0.0_f64; 64];
                        let s = dc_t
                            .decode(&mut br)
                            .ok_or_else(|| decode_err(path, "JPEG invalid DC Huffman code"))?;
                        let diff_bits = s & 0x0f;
                        if diff_bits > 11 {
                            return Err(decode_err(path, "JPEG DC category out of range"));
                        }
                        let diff = br
                            .receive_extend(diff_bits)
                            .ok_or_else(|| decode_err(path, "JPEG truncated DC value"))?;
                        dc_pred[ci] = dc_pred[ci].wrapping_add(diff);
                        coeffs[0] = f64::from(dc_pred[ci]) * f64::from(qt[0]);

                        let mut k = 1usize;
                        while k < 64 {
                            let rs = ac_t
                                .decode(&mut br)
                                .ok_or_else(|| decode_err(path, "JPEG invalid AC Huffman code"))?;
                            let run = usize::from(rs >> 4);
                            let size = rs & 0x0f;
                            if size == 0 {
                                if run == 15 {
                                    k += 16;
                                } else {
                                    break;
                                }
                            } else {
                                k += run;
                                if k >= 64 {
                                    break;
                                }
                                let val = br
                                    .receive_extend(size)
                                    .ok_or_else(|| decode_err(path, "JPEG truncated AC value"))?;
                                let zz = ZIGZAG[k];
                                coeffs[zz] = f64::from(val) * f64::from(qt[zz]);
                                k += 1;
                            }
                        }

                        let mut spatial = [0.0_f64; 64];
                        idct_8x8(&coeffs, &mut spatial);
                        for y in 0..8 {
                            for x in 0..8 {
                                plane[(bv * 8 + y) * pw + (bh * 8 + x)] = spatial[y * 8 + x];
                            }
                        }
                    }
                }
                mcu_planes.push(plane);
            }

            for py in 0..mcu_h {
                let gy = my * mcu_h + py;
                if gy >= height as usize {
                    break;
                }
                for px in 0..mcu_w {
                    let gx = mx * mcu_w + px;
                    if gx >= width as usize {
                        break;
                    }
                    let (r, g, b) = if comps.len() == 1 {
                        let pw = usize::from(comps[0].h_samp) * 8;
                        let yv = mcu_planes[0][py * pw + px] / 255.0;
                        (yv as f32, yv as f32, yv as f32)
                    } else {
                        let sample_c = |ci: usize| -> f64 {
                            let c = &comps[ci];
                            let pw = usize::from(c.h_samp) * 8;
                            let cx = (px * usize::from(c.h_samp)) / max_h;
                            let cy = (py * usize::from(c.v_samp)) / max_v;
                            mcu_planes[ci][cy * pw + cx]
                        };
                        let y = sample_c(0);
                        let cb = sample_c(1) - 128.0;
                        let cr = sample_c(2) - 128.0;
                        let r = ((y + 1.402 * cr) / 255.0).clamp(0.0, 1.0) as f32;
                        let g =
                            ((y - 0.344_136 * cb - 0.714_136 * cr) / 255.0).clamp(0.0, 1.0) as f32;
                        let b = ((y + 1.772 * cb) / 255.0).clamp(0.0, 1.0) as f32;
                        (r, g, b)
                    };
                    let dst = (gy * (width as usize) + gx) * 4;
                    pixels[dst] = apply_color_space_rgb(r, color_space);
                    pixels[dst + 1] = apply_color_space_rgb(g, color_space);
                    pixels[dst + 2] = apply_color_space_rgb(b, color_space);
                    pixels[dst + 3] = 1.0;
                }
            }
        }
    }

    Ok(FloatImage {
        width,
        height,
        pixels,
    })
}

// ---------------------------------------------------------------------------
// Clean-room Radiance HDR (.hdr) RGBE decoder (uncompressed & RLE scanlines)
// ---------------------------------------------------------------------------

fn rgbe_to_rgb(r: u8, g: u8, b: u8, e: u8) -> [f32; 3] {
    if e == 0 {
        [0.0, 0.0, 0.0]
    } else {
        let scale = libm::ldexp(1.0, i32::from(e) - (128 + 8)) as f32;
        [
            f32::from(r) * scale,
            f32::from(g) * scale,
            f32::from(b) * scale,
        ]
    }
}

fn decode_hdr(bytes: &[u8], path: &str) -> Result<FloatImage, Error> {
    // Skip header lines until blank line.
    let mut pos = 0usize;
    loop {
        let nl = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .ok_or_else(|| decode_err(path, "HDR truncated header"))?;
        let line = &bytes[pos..pos + nl];
        pos += nl + 1;
        if line.is_empty() || line == b"\r" {
            break;
        }
    }
    let res_nl = bytes[pos..]
        .iter()
        .position(|&b| b == b'\n')
        .ok_or_else(|| decode_err(path, "HDR missing resolution line"))?;
    let res_line = std::str::from_utf8(&bytes[pos..pos + res_nl])
        .map_err(|_| decode_err(path, "HDR invalid UTF-8 resolution line"))?
        .trim();
    pos += res_nl + 1;

    let parts: Vec<&str> = res_line.split_whitespace().collect();
    if parts.len() != 4 || parts[0] != "-Y" || parts[2] != "+X" {
        return Err(decode_err(
            path,
            format!("HDR unsupported resolution spec \"{res_line}\""),
        ));
    }
    let height: u32 = parts[1]
        .parse()
        .map_err(|_| decode_err(path, "HDR invalid height"))?;
    let width: u32 = parts[3]
        .parse()
        .map_err(|_| decode_err(path, "HDR invalid width"))?;
    check_texture_dimensions(width, height, 16, path)?;

    let w = width as usize;
    let h = height as usize;
    // Reject tiny files claiming huge dimensions before allocating the pixel buffer.
    let remaining = bytes.len().saturating_sub(pos);
    let min_bytes = h.saturating_mul(4);
    if remaining < min_bytes {
        return Err(decode_err(
            path,
            "HDR file is too short for declared dimensions",
        ));
    }
    let mut pixels = vec![0.0_f32; w * h * 4];
    let mut scanline = vec![0u8; w * 4];

    for y in 0..h {
        if pos + 4 > bytes.len() {
            return Err(decode_err(path, "HDR truncated scanline"));
        }
        let is_new_rle = w >= 8
            && w <= 0x7fff
            && bytes[pos] == 2
            && bytes[pos + 1] == 2
            && bytes[pos + 2] & 0x80 == 0;
        if is_new_rle {
            let scan_w = (usize::from(bytes[pos + 2]) << 8) | usize::from(bytes[pos + 3]);
            if scan_w != w {
                return Err(decode_err(path, "HDR scanline width mismatch"));
            }
            pos += 4;
            for ch in 0..4 {
                let mut x = 0usize;
                while x < w {
                    if pos >= bytes.len() {
                        return Err(decode_err(path, "HDR truncated RLE stream"));
                    }
                    let code = bytes[pos];
                    pos += 1;
                    if code > 128 {
                        let count = usize::from(code - 128);
                        if pos >= bytes.len() || x + count > w {
                            return Err(decode_err(path, "HDR invalid RLE run"));
                        }
                        let val = bytes[pos];
                        pos += 1;
                        for k in 0..count {
                            scanline[(x + k) * 4 + ch] = val;
                        }
                        x += count;
                    } else {
                        let count = usize::from(code);
                        if count == 0 || pos + count > bytes.len() || x + count > w {
                            return Err(decode_err(path, "HDR invalid RLE literal"));
                        }
                        for k in 0..count {
                            scanline[(x + k) * 4 + ch] = bytes[pos + k];
                        }
                        pos += count;
                        x += count;
                    }
                }
            }
        } else {
            let need = w * 4;
            if pos + need > bytes.len() {
                return Err(decode_err(path, "HDR truncated uncompressed scanline"));
            }
            scanline.copy_from_slice(&bytes[pos..pos + need]);
            pos += need;
        }

        for x in 0..w {
            let s = x * 4;
            let rgb = rgbe_to_rgb(
                scanline[s],
                scanline[s + 1],
                scanline[s + 2],
                scanline[s + 3],
            );
            let dst = (y * w + x) * 4;
            pixels[dst] = rgb[0];
            pixels[dst + 1] = rgb[1];
            pixels[dst + 2] = rgb[2];
            pixels[dst + 3] = 1.0;
        }
    }

    Ok(FloatImage {
        width,
        height,
        pixels,
    })
}

// ---------------------------------------------------------------------------
// Clean-room OpenEXR scanline decoder (uncompressed half/float RGB/RGBA)
// ---------------------------------------------------------------------------

fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15);
    let exp = i32::from((bits >> 10) & 0x1f);
    let frac = u32::from(bits & 0x03ff);
    let out = if exp == 0 {
        if frac == 0 {
            sign << 31
        } else {
            let mut m = frac;
            let mut e = -14i32;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            (sign << 31) | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        (sign << 31) | (0xff << 23) | (frac << 13)
    } else {
        (sign << 31) | (((exp - 15 + 127) as u32) << 23) | (frac << 13)
    };
    f32::from_bits(out)
}

struct ExrChannel {
    name: String,
    pixel_type: u32, // 1 = HALF, 2 = FLOAT
}

fn read_cstr(data: &[u8], pos: &mut usize) -> Option<String> {
    let end = data[*pos..].iter().position(|&b| b == 0)?;
    let s = std::str::from_utf8(&data[*pos..*pos + end])
        .ok()?
        .to_owned();
    *pos += end + 1;
    Some(s)
}

fn decode_exr(bytes: &[u8], path: &str) -> Result<FloatImage, Error> {
    if bytes.len() < 8 {
        return Err(decode_err(path, "EXR file truncated"));
    }
    let version_field = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    // Version must be 2; reject tiled (0x200), long names (0x400 accepted or not), deep (0x800), multipart (0x1000).
    if (version_field & 0xff) != 2 || (version_field & (0x200 | 0x800 | 0x1000)) != 0 {
        return Err(decode_err(
            path,
            "EXR only single-part flat scanline v2 files are supported",
        ));
    }
    let mut pos = 8usize;
    let mut channels: Vec<ExrChannel> = Vec::new();
    let mut compression = 0u8;
    let mut data_window: Option<(i32, i32, i32, i32)> = None;

    loop {
        let name = read_cstr(bytes, &mut pos)
            .ok_or_else(|| decode_err(path, "EXR truncated attribute name"))?;
        if name.is_empty() {
            break;
        }
        let _attr_type = read_cstr(bytes, &mut pos)
            .ok_or_else(|| decode_err(path, "EXR truncated attribute type"))?;
        let size_end = pos
            .checked_add(4)
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| decode_err(path, "EXR truncated attribute size"))?;
        let size = usize::try_from(u32::from_le_bytes([
            bytes[pos],
            bytes[pos + 1],
            bytes[pos + 2],
            bytes[pos + 3],
        ]))
        .map_err(|_| decode_err(path, "EXR attribute size overflow"))?;
        pos = size_end;
        let payload_end = pos
            .checked_add(size)
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| decode_err(path, "EXR truncated attribute payload"))?;
        let payload = &bytes[pos..payload_end];
        pos = payload_end;

        match name.as_str() {
            "channels" => {
                let mut cp = 0usize;
                while cp < payload.len() && payload[cp] != 0 {
                    let ch_name = read_cstr(payload, &mut cp)
                        .ok_or_else(|| decode_err(path, "EXR invalid channel name"))?;
                    let entry_end = cp
                        .checked_add(16)
                        .filter(|&e| e <= payload.len())
                        .ok_or_else(|| decode_err(path, "EXR truncated channel entry"))?;
                    let pixel_type = u32::from_le_bytes([
                        payload[cp],
                        payload[cp + 1],
                        payload[cp + 2],
                        payload[cp + 3],
                    ]);
                    let x_samp = i32::from_le_bytes([
                        payload[cp + 8],
                        payload[cp + 9],
                        payload[cp + 10],
                        payload[cp + 11],
                    ]);
                    let y_samp = i32::from_le_bytes([
                        payload[cp + 12],
                        payload[cp + 13],
                        payload[cp + 14],
                        payload[cp + 15],
                    ]);
                    if x_samp != 1 || y_samp != 1 {
                        return Err(decode_err(
                            path,
                            "EXR subsampled channels (sampling != 1) are not supported",
                        ));
                    }
                    cp = entry_end;
                    channels.push(ExrChannel {
                        name: ch_name,
                        pixel_type,
                    });
                }
            }
            "compression" => {
                if !payload.is_empty() {
                    compression = payload[0];
                }
            }
            "dataWindow" => {
                if payload.len() == 16 {
                    let x0 = i32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
                    let y0 = i32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
                    let x1 = i32::from_le_bytes([payload[8], payload[9], payload[10], payload[11]]);
                    let y1 =
                        i32::from_le_bytes([payload[12], payload[13], payload[14], payload[15]]);
                    data_window = Some((x0, y0, x1, y1));
                }
            }
            _ => {}
        }
    }

    if compression != 0 {
        return Err(decode_err(
            path,
            format!("EXR only uncompressed (0) scanlines are supported, got {compression}"),
        ));
    }
    let (x0, y0, x1, y1) =
        data_window.ok_or_else(|| decode_err(path, "EXR missing dataWindow attribute"))?;
    if x1 < x0 || y1 < y0 {
        return Err(decode_err(path, "EXR invalid dataWindow bounds"));
    }
    let width = u32::try_from(i64::from(x1) - i64::from(x0) + 1)
        .map_err(|_| decode_err(path, "EXR width overflow"))?;
    let height = u32::try_from(i64::from(y1) - i64::from(y0) + 1)
        .map_err(|_| decode_err(path, "EXR height overflow"))?;
    check_texture_dimensions(width, height, 16, path)?;

    if channels.is_empty() {
        return Err(decode_err(path, "EXR missing channels attribute"));
    }

    // Validate minimum byte size for offset table + all uncompressed scanlines BEFORE allocating.
    let w = width as usize;
    let h = height as usize;
    let mut row_bytes = 0usize;
    for ch in &channels {
        let eb = match ch.pixel_type {
            1 => 2usize,
            2 => 4usize,
            other => {
                return Err(decode_err(
                    path,
                    format!("EXR unsupported pixel type {other}"),
                ));
            }
        };
        let cb = w
            .checked_mul(eb)
            .ok_or_else(|| decode_err(path, "EXR row size overflow"))?;
        row_bytes = row_bytes
            .checked_add(cb)
            .ok_or_else(|| decode_err(path, "EXR row size overflow"))?;
    }
    let table_bytes = h
        .checked_mul(8)
        .ok_or_else(|| decode_err(path, "EXR offset table size overflow"))?;
    let table_end = pos
        .checked_add(table_bytes)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| decode_err(path, "EXR truncated offset table"))?;
    let scanline_block_bytes = row_bytes
        .checked_add(8)
        .and_then(|b| b.checked_mul(h))
        .ok_or_else(|| decode_err(path, "EXR scanline size overflow"))?;
    let min_total = table_end
        .checked_add(scanline_block_bytes)
        .ok_or_else(|| decode_err(path, "EXR file size overflow"))?;
    if bytes.len() < min_total {
        return Err(decode_err(
            path,
            "EXR file is too short for declared uncompressed scanlines",
        ));
    }

    let mut offsets = Vec::with_capacity(h);
    for _ in 0..h {
        let chunk = &bytes[pos..pos + 8];
        let off_u64 = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        let off = usize::try_from(off_u64)
            .map_err(|_| decode_err(path, "EXR scanline offset overflow"))?;
        offsets.push(off);
        pos += 8;
    }

    let mut pixels = vec![0.0_f32; w * h * 4];
    for p in pixels.chunks_exact_mut(4) {
        p[3] = 1.0;
    }

    for &off in &offsets {
        let hdr_end = off
            .checked_add(8)
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| decode_err(path, "EXR truncated scanline header"))?;
        let scan_y =
            i32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        if scan_y < y0 || scan_y > y1 {
            return Err(decode_err(
                path,
                format!("EXR scanline y={scan_y} outside dataWindow [{y0}, {y1}]"),
            ));
        }
        let row_idx = (i64::from(scan_y) - i64::from(y0)) as usize;
        let data_size = u32::from_le_bytes([
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ]) as usize;
        let mut dp = hdr_end;
        let data_end = dp
            .checked_add(data_size)
            .filter(|&e| e <= bytes.len())
            .ok_or_else(|| decode_err(path, "EXR truncated scanline data"))?;
        if data_size < row_bytes {
            return Err(decode_err(path, "EXR scanline payload shorter than row"));
        }
        for ch in &channels {
            let lane = match ch.name.as_str() {
                "R" => Some(0usize),
                "G" => Some(1usize),
                "B" => Some(2usize),
                "A" => Some(3usize),
                _ => None,
            };
            let elem_bytes = match ch.pixel_type {
                1 => 2usize,
                _ => 4usize,
            };
            let ch_len = w
                .checked_mul(elem_bytes)
                .ok_or_else(|| decode_err(path, "EXR channel length overflow"))?;
            let ch_end = dp
                .checked_add(ch_len)
                .filter(|&e| e <= data_end)
                .ok_or_else(|| decode_err(path, "EXR truncated channel data"))?;
            for x in 0..w {
                let val = if ch.pixel_type == 1 {
                    f16_to_f32(u16::from_le_bytes([bytes[dp], bytes[dp + 1]]))
                } else {
                    f32::from_le_bytes([bytes[dp], bytes[dp + 1], bytes[dp + 2], bytes[dp + 3]])
                };
                dp += elem_bytes;
                if let Some(l) = lane {
                    pixels[(row_idx * w + x) * 4 + l] = val;
                }
            }
            debug_assert_eq!(dp, ch_end);
        }
    }

    Ok(FloatImage {
        width,
        height,
        pixels,
    })
}
