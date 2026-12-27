//! Clean-room pure safe-Rust Baseline DCT JPEG (`SOF0`) encoder and decoder.
//!
//! Uses `libm` for deterministic DCT/IDCT math, ISO/IEC 10918-1 Annex K quantization
//! and Huffman tables, YCbCr 4:4:4 encoding for high PSNR, and bounds-checked decoding
//! supporting grayscale, 4:4:4, 4:2:2, and 4:2:0 without panicking on corrupt input.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use std::f64::consts::PI;
use std::sync::OnceLock;

/// Maximum decoded or encoded image side in pixels.
pub const MAX_JPEG_SIDE: u32 = 8192;
/// Maximum total decoded pixels (64 megapixels).
pub const MAX_JPEG_PIXELS: u64 = 64 * 1024 * 1024;

/// Zigzag scan order mapping zigzag index `0..64` to row-major 8x8 index.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Standard Annex K.1 luminance quantization table (natural row-major order).
const STD_LUMA_QUANT: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

/// Standard Annex K.2 chrominance quantization table (natural row-major order).
const STD_CHROMA_QUANT: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

// Standard Annex K.3 Huffman tables.
const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_LUMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_CHROMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const AC_LUMA_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
const AC_CHROMA_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

fn dct_cos_table() -> &'static [[f64; 8]; 8] {
    static TABLE: OnceLock<[[f64; 8]; 8]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [[0.0_f64; 8]; 8];
        for (u, row) in t.iter_mut().enumerate() {
            let cu = if u == 0 { 1.0 / libm::sqrt(2.0) } else { 1.0 };
            for (x, cell) in row.iter_mut().enumerate() {
                *cell = 0.5 * cu * libm::cos(((2 * x + 1) * u) as f64 * PI / 16.0);
            }
        }
        t
    })
}

fn fdct_8x8(block: &[f64; 64], out: &mut [f64; 64]) {
    let c = dct_cos_table();
    let mut tmp = [0.0_f64; 64];
    // Transform rows: tmp[y][u] = sum_x block[y][x] * c[u][x]
    for y in 0..8 {
        for u in 0..8 {
            let mut sum = 0.0;
            for x in 0..8 {
                sum += block[y * 8 + x] * c[u][x];
            }
            tmp[y * 8 + u] = sum;
        }
    }
    // Transform columns: out[v][u] = sum_y tmp[y][u] * c[v][y]
    for v in 0..8 {
        for u in 0..8 {
            let mut sum = 0.0;
            for y in 0..8 {
                sum += tmp[y * 8 + u] * c[v][y];
            }
            out[v * 8 + u] = sum;
        }
    }
}

fn idct_8x8(coeffs: &[f64; 64], out: &mut [f64; 64]) {
    let c = dct_cos_table();
    let mut tmp = [0.0_f64; 64];
    // Transform rows: tmp[v][x] = sum_u coeffs[v][u] * c[u][x]
    for v in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0;
            for u in 0..8 {
                sum += coeffs[v * 8 + u] * c[u][x];
            }
            tmp[v * 8 + x] = sum;
        }
    }
    // Transform columns: out[y][x] = sum_v tmp[v][x] * c[v][y]
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0;
            for v in 0..8 {
                sum += tmp[v * 8 + x] * c[v][y];
            }
            out[y * 8 + x] = sum;
        }
    }
}

fn scale_quant_table(base: &[u16; 64], quality: u8) -> [u8; 64] {
    let q = u32::from(quality.clamp(1, 100));
    let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
    let mut out = [1u8; 64];
    for i in 0..64 {
        let v = (u32::from(base[i]) * scale + 50) / 100;
        out[i] = v.clamp(1, 255) as u8;
    }
    out
}

#[derive(Clone, Copy)]
struct HuffCode {
    code: u16,
    len: u8,
}

fn build_encode_table(bits: &[u8; 16], vals: &[u8]) -> [HuffCode; 256] {
    let mut table = [HuffCode { code: 0, len: 0 }; 256];
    let mut code: u16 = 0;
    let mut idx = 0usize;
    for (len_idx, &count) in bits.iter().enumerate() {
        let len = (len_idx + 1) as u8;
        for _ in 0..count {
            if let Some(&sym) = vals.get(idx) {
                table[usize::from(sym)] = HuffCode { code, len };
            }
            code = code.wrapping_add(1);
            idx += 1;
        }
        code = code.wrapping_shl(1);
    }
    table
}

struct BitWriter {
    out: Vec<u8>,
    acc: u32,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            acc: 0,
            bits: 0,
        }
    }

    fn write_bits(&mut self, value: u16, len: u8) {
        if len == 0 {
            return;
        }
        let mask = (1u32 << len) - 1;
        self.acc = (self.acc << len) | (u32::from(value) & mask);
        self.bits += len;
        while self.bits >= 8 {
            self.bits -= 8;
            let byte = ((self.acc >> self.bits) & 0xFF) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0x00);
            }
        }
    }

    fn flush_ones(&mut self) {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.write_bits((1u16 << pad) - 1, pad);
        }
    }
}

fn magnitude_bits(val: i32) -> (u8, u16) {
    if val == 0 {
        return (0, 0);
    }
    let abs = val.unsigned_abs();
    let cat = (32 - abs.leading_zeros()) as u8;
    let bits = if val > 0 {
        val as u16
    } else {
        (val + (1i32 << cat) - 1) as u16
    };
    (cat, bits)
}

fn encode_block(
    bw: &mut BitWriter,
    samples: &[f64; 64],
    quant: &[u8; 64],
    dc_table: &[HuffCode; 256],
    ac_table: &[HuffCode; 256],
    prev_dc: &mut i32,
) {
    let mut coeffs = [0.0_f64; 64];
    fdct_8x8(samples, &mut coeffs);
    let mut qblock = [0i32; 64];
    for i in 0..64 {
        let q = f64::from(quant[i]);
        qblock[i] = libm::round(coeffs[i] / q) as i32;
    }

    let dc = qblock[0];
    let diff = dc - *prev_dc;
    *prev_dc = dc;
    let (cat, bits) = magnitude_bits(diff);
    let hc = dc_table[usize::from(cat)];
    bw.write_bits(hc.code, hc.len);
    bw.write_bits(bits, cat);

    let mut zero_run = 0u8;
    for &natural in &ZIGZAG[1..] {
        let v = qblock[natural];
        if v == 0 {
            zero_run += 1;
        } else {
            while zero_run >= 16 {
                let zrl = ac_table[0xF0];
                bw.write_bits(zrl.code, zrl.len);
                zero_run -= 16;
            }
            let (cat, bits) = magnitude_bits(v);
            let sym = (zero_run << 4) | cat;
            let hc = ac_table[usize::from(sym)];
            bw.write_bits(hc.code, hc.len);
            bw.write_bits(bits, cat);
            zero_run = 0;
        }
    }
    if zero_run > 0 {
        let eob = ac_table[0x00];
        bw.write_bits(eob.code, eob.len);
    }
}

fn write_dqt(out: &mut Vec<u8>, id: u8, quant: &[u8; 64]) {
    out.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, id]);
    for &natural in &ZIGZAG {
        out.push(quant[natural]);
    }
}

fn write_dht(out: &mut Vec<u8>, class_and_id: u8, bits: &[u8; 16], vals: &[u8]) {
    let len = (2 + 1 + 16 + vals.len()) as u16;
    out.extend_from_slice(&[0xFF, 0xC4]);
    out.extend_from_slice(&len.to_be_bytes());
    out.push(class_and_id);
    out.extend_from_slice(bits);
    out.extend_from_slice(vals);
}

/// Encodes an RGB8 image (`width * height * 3` bytes) as a Baseline DCT YCbCr 4:4:4 JPEG.
pub fn encode_jpeg_rgb8(width: u32, height: u32, rgb: &[u8], quality: u8) -> Result<Vec<u8>> {
    if width == 0 || height == 0 || width > MAX_JPEG_SIDE || height > MAX_JPEG_SIDE {
        return Err(Error::new(
            Code::VideoCorrupt,
            "",
            format!("JPEG dimensions {width}x{height} must be in 1..={MAX_JPEG_SIDE}"),
        ));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| Error::new(Code::VideoTooLarge, "", "JPEG buffer size overflows"))?;
    if rgb.len() != expected {
        return Err(Error::new(
            Code::VideoCorrupt,
            "",
            format!(
                "JPEG RGB buffer length {} does not match {width}x{height}x3 ({expected})",
                rgb.len()
            ),
        ));
    }

    let q_luma = scale_quant_table(&STD_LUMA_QUANT, quality);
    let q_chroma = scale_quant_table(&STD_CHROMA_QUANT, quality);

    let dc_luma = build_encode_table(&DC_LUMA_BITS, &DC_LUMA_VALS);
    let dc_chroma = build_encode_table(&DC_CHROMA_BITS, &DC_CHROMA_VALS);
    let ac_luma = build_encode_table(&AC_LUMA_BITS, &AC_LUMA_VALS);
    let ac_chroma = build_encode_table(&AC_CHROMA_BITS, &AC_CHROMA_VALS);

    let mut out = Vec::with_capacity(expected / 4 + 1024);
    // SOI
    out.extend_from_slice(&[0xFF, 0xD8]);
    // APP0 (JFIF 1.01)
    out.extend_from_slice(&[
        0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00,
        0x01, 0x00, 0x00,
    ]);
    // DQT
    write_dqt(&mut out, 0, &q_luma);
    write_dqt(&mut out, 1, &q_chroma);
    // SOF0 (Baseline DCT, 8-bit, 3 components 4:4:4)
    out.extend_from_slice(&[0xFF, 0xC0, 0x00, 17, 8]);
    out.extend_from_slice(&(height as u16).to_be_bytes());
    out.extend_from_slice(&(width as u16).to_be_bytes());
    out.extend_from_slice(&[
        3, // components
        1, 0x11, 0, // Y: 1x1, quant 0
        2, 0x11, 1, // Cb: 1x1, quant 1
        3, 0x11, 1, // Cr: 1x1, quant 1
    ]);
    // DHT
    write_dht(&mut out, 0x00, &DC_LUMA_BITS, &DC_LUMA_VALS);
    write_dht(&mut out, 0x10, &AC_LUMA_BITS, &AC_LUMA_VALS);
    write_dht(&mut out, 0x01, &DC_CHROMA_BITS, &DC_CHROMA_VALS);
    write_dht(&mut out, 0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALS);
    // SOS
    out.extend_from_slice(&[0xFF, 0xDA, 0x00, 12, 3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

    let mut bw = BitWriter::new();
    let mut prev_dc = [0i32; 3];
    let w = width as usize;
    let h = height as usize;
    let mcu_x = (w + 7) / 8;
    let mcu_y = (h + 7) / 8;

    let mut y_blk = [0.0_f64; 64];
    let mut cb_blk = [0.0_f64; 64];
    let mut cr_blk = [0.0_f64; 64];

    for by in 0..mcu_y {
        for bx in 0..mcu_x {
            for dy in 0..8 {
                let py = (by * 8 + dy).min(h - 1);
                for dx in 0..8 {
                    let px = (bx * 8 + dx).min(w - 1);
                    let p = (py * w + px) * 3;
                    let r = f64::from(rgb[p]);
                    let g = f64::from(rgb[p + 1]);
                    let b = f64::from(rgb[p + 2]);
                    let idx = dy * 8 + dx;
                    y_blk[idx] = (0.299 * r + 0.587 * g + 0.114 * b) - 128.0;
                    cb_blk[idx] = -0.168_736 * r - 0.331_264 * g + 0.5 * b;
                    cr_blk[idx] = 0.5 * r - 0.418_688 * g - 0.081_312 * b;
                }
            }
            encode_block(
                &mut bw,
                &y_blk,
                &q_luma,
                &dc_luma,
                &ac_luma,
                &mut prev_dc[0],
            );
            encode_block(
                &mut bw,
                &cb_blk,
                &q_chroma,
                &dc_chroma,
                &ac_chroma,
                &mut prev_dc[1],
            );
            encode_block(
                &mut bw,
                &cr_blk,
                &q_chroma,
                &dc_chroma,
                &ac_chroma,
                &mut prev_dc[2],
            );
        }
    }
    bw.flush_ones();
    out.extend_from_slice(&bw.out);
    // EOI
    out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(out)
}

// ---- Baseline DCT JPEG Decoder ----

#[derive(Clone)]
struct HuffDecode {
    counts: [u8; 16],
    vals: Vec<u8>,
    min_code: [i32; 17],
    max_code: [i32; 17],
    val_offset: [usize; 17],
}

impl HuffDecode {
    fn from_table(counts: [u8; 16], vals: Vec<u8>) -> Result<Self> {
        let mut total = 0usize;
        let mut code = 0i32;
        let mut min_code = [0i32; 17];
        let mut max_code = [-1i32; 17];
        let mut val_offset = [0usize; 17];
        for len in 1..=16usize {
            let c = usize::from(counts[len - 1]);
            val_offset[len] = total;
            if c > 0 {
                min_code[len] = code;
                max_code[len] = code + c as i32 - 1;
                code += c as i32;
                total += c;
            }
            code <<= 1;
        }
        if total != vals.len() {
            return Err(corrupt("JPEG DHT symbol count mismatch"));
        }
        Ok(Self {
            counts,
            vals,
            min_code,
            max_code,
            val_offset,
        })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u8> {
        let mut code = 0i32;
        for len in 1..=16usize {
            let bit = i32::from(br.read_bit()?);
            code = (code << 1) | bit;
            if self.counts[len - 1] > 0 && code <= self.max_code[len] {
                let idx = self.val_offset[len] + (code - self.min_code[len]) as usize;
                return self
                    .vals
                    .get(idx)
                    .copied()
                    .ok_or_else(|| corrupt("JPEG Huffman symbol index out of range"));
            }
        }
        Err(corrupt("invalid JPEG Huffman code"))
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u32,
    bits: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            acc: 0,
            bits: 0,
        }
    }

    fn next_stuffed_byte(&mut self) -> Result<u8> {
        let Some(&b) = self.data.get(self.pos) else {
            return Err(corrupt("unexpected end of JPEG entropy stream"));
        };
        self.pos += 1;
        if b == 0xFF {
            let Some(&next) = self.data.get(self.pos) else {
                return Err(corrupt("truncated JPEG marker inside entropy stream"));
            };
            if next == 0x00 {
                self.pos += 1;
                return Ok(0xFF);
            }
            return Err(corrupt("unexpected marker inside JPEG entropy stream"));
        }
        Ok(b)
    }

    fn read_bit(&mut self) -> Result<u8> {
        if self.bits == 0 {
            let b = self.next_stuffed_byte()?;
            self.acc = u32::from(b);
            self.bits = 8;
        }
        self.bits -= 1;
        Ok(((self.acc >> self.bits) & 1) as u8)
    }

    fn read_bits(&mut self, count: u8) -> Result<u16> {
        let mut out = 0u16;
        for _ in 0..count {
            out = (out << 1) | u16::from(self.read_bit()?);
        }
        Ok(out)
    }

    fn skip_to_next_restart(&mut self) -> Result<()> {
        self.bits = 0;
        self.acc = 0;
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF {
                let m = self.data[self.pos + 1];
                if (0xD0..=0xD7).contains(&m) {
                    self.pos += 2;
                    return Ok(());
                }
            }
            self.pos += 1;
        }
        Err(corrupt("missing JPEG restart marker"))
    }
}

fn extend_sign(raw: u16, cat: u8) -> i32 {
    if cat == 0 {
        return 0;
    }
    let threshold = 1i32 << (cat - 1);
    let val = i32::from(raw);
    if val < threshold {
        val - ((1i32 << cat) - 1)
    } else {
        val
    }
}

#[derive(Clone, Copy)]
struct FrameComponent {
    id: u8,
    h_samp: u8,
    v_samp: u8,
    qt_id: usize,
}

#[derive(Clone, Copy)]
struct ScanComponent {
    frame_idx: usize,
    dc_id: usize,
    ac_id: usize,
}

fn corrupt(message: impl Into<String>) -> Error {
    Error::new(Code::VideoCorrupt, "", message)
}

fn read_u16_be(bytes: &[u8], offset: usize) -> Result<u16> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| corrupt("truncated JPEG segment"))?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

/// Decodes a Baseline DCT JPEG (`SOF0`) stream into packed RGB8 (`width * height * 3`).
pub fn decode_jpeg_rgb8(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err(corrupt("not a valid JPEG stream (missing SOI)"));
    }

    let mut pos = 2usize;
    let mut quants: [Option<[u16; 64]>; 4] = [None, None, None, None];
    let mut dc_huff: [Option<HuffDecode>; 4] = [None, None, None, None];
    let mut ac_huff: [Option<HuffDecode>; 4] = [None, None, None, None];
    let mut restart_interval: usize = 0;

    let mut width: u32 = 0;
    let mut height: u32 = 0;
    let mut components: Vec<FrameComponent> = Vec::new();
    let mut scan_components: Vec<ScanComponent> = Vec::new();
    let mut sos_data_start: Option<usize> = None;

    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos] != 0xFF {
            pos += 1;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        let Some(&marker) = bytes.get(pos) else {
            break;
        };
        pos += 1;
        if marker == 0xD9 {
            break;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }

        let seg_len = usize::from(read_u16_be(bytes, pos)?);
        if seg_len < 2 {
            return Err(corrupt("invalid JPEG segment length"));
        }
        let seg_end = pos
            .checked_add(seg_len)
            .ok_or_else(|| corrupt("JPEG segment length overflow"))?;
        let seg = bytes
            .get(pos + 2..seg_end)
            .ok_or_else(|| corrupt("truncated JPEG segment payload"))?;
        pos = seg_end;

        match marker {
            0xDB => {
                // DQT
                let mut i = 0usize;
                while i < seg.len() {
                    let info = seg[i];
                    i += 1;
                    let precision = info >> 4;
                    let id = usize::from(info & 0x0F);
                    if id >= 4 {
                        return Err(corrupt("JPEG quantization table ID out of range"));
                    }
                    let mut tbl = [0u16; 64];
                    if precision == 0 {
                        let vals = seg
                            .get(i..i + 64)
                            .ok_or_else(|| corrupt("truncated 8-bit JPEG DQT"))?;
                        for (k, &v) in vals.iter().enumerate() {
                            tbl[ZIGZAG[k]] = u16::from(v.max(1));
                        }
                        i += 64;
                    } else if precision == 1 {
                        let vals = seg
                            .get(i..i + 128)
                            .ok_or_else(|| corrupt("truncated 16-bit JPEG DQT"))?;
                        for k in 0..64 {
                            let v = u16::from_be_bytes([vals[k * 2], vals[k * 2 + 1]]);
                            tbl[ZIGZAG[k]] = v.max(1);
                        }
                        i += 128;
                    } else {
                        return Err(corrupt("unsupported JPEG DQT precision"));
                    }
                    quants[id] = Some(tbl);
                }
            }
            0xC4 => {
                // DHT
                let mut i = 0usize;
                while i < seg.len() {
                    let info = seg[i];
                    i += 1;
                    let class = info >> 4;
                    let id = usize::from(info & 0x0F);
                    if id >= 4 || class > 1 {
                        return Err(corrupt("JPEG Huffman table class or ID out of range"));
                    }
                    let count_slice = seg
                        .get(i..i + 16)
                        .ok_or_else(|| corrupt("truncated JPEG DHT counts"))?;
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(count_slice);
                    i += 16;
                    let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
                    let vals = seg
                        .get(i..i + total)
                        .ok_or_else(|| corrupt("truncated JPEG DHT symbols"))?
                        .to_vec();
                    i += total;
                    let tbl = HuffDecode::from_table(counts, vals)?;
                    if class == 0 {
                        dc_huff[id] = Some(tbl);
                    } else {
                        ac_huff[id] = Some(tbl);
                    }
                }
            }
            0xDD => {
                // DRI
                if seg.len() != 2 {
                    return Err(corrupt("invalid JPEG DRI length"));
                }
                restart_interval = usize::from(u16::from_be_bytes([seg[0], seg[1]]));
            }
            0xC0 => {
                // SOF0 Baseline DCT
                if seg.len() < 6 {
                    return Err(corrupt("truncated JPEG SOF0 header"));
                }
                if seg[0] != 8 {
                    return Err(corrupt("only 8-bit Baseline JPEG is supported"));
                }
                height = u32::from(u16::from_be_bytes([seg[1], seg[2]]));
                width = u32::from(u16::from_be_bytes([seg[3], seg[4]]));
                let num_comp = usize::from(seg[5]);
                if width == 0 || height == 0 || width > MAX_JPEG_SIDE || height > MAX_JPEG_SIDE {
                    return Err(corrupt(format!(
                        "JPEG dimensions {width}x{height} out of bounds"
                    )));
                }
                if u64::from(width) * u64::from(height) > MAX_JPEG_PIXELS {
                    return Err(corrupt("JPEG pixel count exceeds limit"));
                }
                if !matches!(num_comp, 1 | 3) || seg.len() != 6 + num_comp * 3 {
                    return Err(corrupt("unsupported JPEG component count"));
                }
                components.clear();
                for c in 0..num_comp {
                    let base = 6 + c * 3;
                    let id = seg[base];
                    let h_samp = seg[base + 1] >> 4;
                    let v_samp = seg[base + 1] & 0x0F;
                    let qt_id = usize::from(seg[base + 2]);
                    if !matches!(h_samp, 1 | 2) || !matches!(v_samp, 1 | 2) || qt_id >= 4 {
                        return Err(corrupt("unsupported JPEG sampling factor or quant table"));
                    }
                    if components.iter().any(|fc| fc.id == id) {
                        return Err(corrupt("duplicate JPEG component ID in SOF0"));
                    }
                    components.push(FrameComponent {
                        id,
                        h_samp,
                        v_samp,
                        qt_id,
                    });
                }
            }
            0xC1 | 0xC2 => {
                return Err(corrupt("only Baseline DCT (SOF0) JPEG is supported"));
            }
            0xDA => {
                // SOS
                if components.is_empty() || seg.is_empty() {
                    return Err(corrupt("JPEG SOS before SOF0"));
                }
                let ns = usize::from(seg[0]);
                if ns != components.len() || seg.len() != 1 + ns * 2 + 3 {
                    return Err(corrupt("unsupported JPEG scan header"));
                }
                scan_components.clear();
                for c in 0..ns {
                    let cid = seg[1 + c * 2];
                    let tsel = seg[2 + c * 2];
                    let dc_id = usize::from(tsel >> 4);
                    let ac_id = usize::from(tsel & 0x0F);
                    let frame_idx = components
                        .iter()
                        .position(|fc| fc.id == cid)
                        .ok_or_else(|| corrupt("JPEG SOS references unknown component"))?;
                    if dc_id >= 4 || ac_id >= 4 {
                        return Err(corrupt("JPEG SOS Huffman table ID out of range"));
                    }
                    if scan_components.iter().any(|sc| sc.frame_idx == frame_idx) {
                        return Err(corrupt("duplicate JPEG component ID in SOS"));
                    }
                    scan_components.push(ScanComponent {
                        frame_idx,
                        dc_id,
                        ac_id,
                    });
                }
                sos_data_start = Some(pos);
                break;
            }
            _ => {
                // Skip APPn, COM, etc.
            }
        }
    }

    let Some(data_start) = sos_data_start else {
        return Err(corrupt("JPEG missing SOS marker"));
    };
    let max_h = components
        .iter()
        .map(|c| usize::from(c.h_samp))
        .max()
        .unwrap_or(1);
    let max_v = components
        .iter()
        .map(|c| usize::from(c.v_samp))
        .max()
        .unwrap_or(1);
    let mcu_w = max_h * 8;
    let mcu_h = max_v * 8;
    let w = width as usize;
    let h = height as usize;
    let mcus_x = w.div_ceil(mcu_w);
    let mcus_y = h.div_ceil(mcu_h);

    let buf_w = mcus_x
        .checked_mul(mcu_w)
        .ok_or_else(|| corrupt("JPEG padded width overflow"))?;
    let buf_h = mcus_y
        .checked_mul(mcu_h)
        .ok_or_else(|| corrupt("JPEG padded height overflow"))?;

    let mut planes: Vec<Vec<f64>> = components
        .iter()
        .map(|c| {
            let pw = mcus_x * usize::from(c.h_samp) * 8;
            let ph = mcus_y * usize::from(c.v_samp) * 8;
            vec![0.0_f64; pw * ph]
        })
        .collect();
    let plane_widths: Vec<usize> = components
        .iter()
        .map(|c| mcus_x * usize::from(c.h_samp) * 8)
        .collect();

    let mut br = BitReader::new(&bytes[data_start..]);
    let mut prev_dc = [0i32; 4];
    let mut mcu_count = 0usize;
    let mut coeffs = [0.0_f64; 64];
    let mut spatial = [0.0_f64; 64];

    for my in 0..mcus_y {
        for mx in 0..mcus_x {
            if restart_interval > 0 && mcu_count > 0 && mcu_count % restart_interval == 0 {
                br.skip_to_next_restart()?;
                prev_dc = [0i32; 4];
            }
            for sc in &scan_components {
                let fc = components[sc.frame_idx];
                let qt = quants[fc.qt_id]
                    .as_ref()
                    .ok_or_else(|| corrupt("JPEG missing quantization table"))?;
                let dc_t = dc_huff[sc.dc_id]
                    .as_ref()
                    .ok_or_else(|| corrupt("JPEG missing DC Huffman table"))?;
                let ac_t = ac_huff[sc.ac_id]
                    .as_ref()
                    .ok_or_else(|| corrupt("JPEG missing AC Huffman table"))?;
                let pw = plane_widths[sc.frame_idx];

                for vy in 0..usize::from(fc.v_samp) {
                    for hx in 0..usize::from(fc.h_samp) {
                        coeffs.fill(0.0);
                        let dc_cat = dc_t.decode(&mut br)?;
                        if dc_cat > 11 {
                            return Err(corrupt("invalid JPEG DC category"));
                        }
                        let dc_raw = br.read_bits(dc_cat)?;
                        let dc_val =
                            prev_dc[sc.frame_idx].wrapping_add(extend_sign(dc_raw, dc_cat));
                        prev_dc[sc.frame_idx] = dc_val;
                        coeffs[0] = f64::from(dc_val) * f64::from(qt[0]);

                        let mut k = 1usize;
                        while k < 64 {
                            let sym = ac_t.decode(&mut br)?;
                            if sym == 0x00 {
                                break;
                            }
                            if sym == 0xF0 {
                                k += 16;
                                continue;
                            }
                            let run = usize::from(sym >> 4);
                            let cat = sym & 0x0F;
                            if cat > 10 {
                                return Err(corrupt("invalid JPEG AC category"));
                            }
                            k += run;
                            if k >= 64 {
                                return Err(corrupt("JPEG AC coefficient index out of bounds"));
                            }
                            let raw = br.read_bits(cat)?;
                            let val = extend_sign(raw, cat);
                            let nat = ZIGZAG[k];
                            coeffs[nat] = f64::from(val) * f64::from(qt[nat]);
                            k += 1;
                        }

                        idct_8x8(&coeffs, &mut spatial);
                        let base_x = (mx * usize::from(fc.h_samp) + hx) * 8;
                        let base_y = (my * usize::from(fc.v_samp) + vy) * 8;
                        let plane = &mut planes[sc.frame_idx];
                        for dy in 0..8 {
                            let row = (base_y + dy) * pw + base_x;
                            for dx in 0..8 {
                                plane[row + dx] = spatial[dy * 8 + dx] + 128.0;
                            }
                        }
                    }
                }
            }
            mcu_count += 1;
        }
    }

    let _ = (buf_w, buf_h);
    let mut rgb = vec![0u8; w * h * 3];
    if components.len() == 1 {
        let p0 = &planes[0];
        let pw0 = plane_widths[0];
        for y in 0..h {
            for x in 0..w {
                let v = libm::round(p0[y * pw0 + x].clamp(0.0, 255.0)) as u8;
                let dst = (y * w + x) * 3;
                rgb[dst] = v;
                rgb[dst + 1] = v;
                rgb[dst + 2] = v;
            }
        }
    } else {
        let (c0, c1, c2) = (components[0], components[1], components[2]);
        let (pw0, pw1, pw2) = (plane_widths[0], plane_widths[1], plane_widths[2]);
        let sx0 = max_h / usize::from(c0.h_samp);
        let sy0 = max_v / usize::from(c0.v_samp);
        let sx1 = max_h / usize::from(c1.h_samp);
        let sy1 = max_v / usize::from(c1.v_samp);
        let sx2 = max_h / usize::from(c2.h_samp);
        let sy2 = max_v / usize::from(c2.v_samp);
        for y in 0..h {
            for x in 0..w {
                let yv = planes[0][(y / sy0) * pw0 + (x / sx0)];
                let cb = planes[1][(y / sy1) * pw1 + (x / sx1)] - 128.0;
                let cr = planes[2][(y / sy2) * pw2 + (x / sx2)] - 128.0;
                let r = yv + 1.402 * cr;
                let g = yv - 0.344_136 * cb - 0.714_136 * cr;
                let b = yv + 1.772 * cb;
                let dst = (y * w + x) * 3;
                rgb[dst] = libm::round(r.clamp(0.0, 255.0)) as u8;
                rgb[dst + 1] = libm::round(g.clamp(0.0, 255.0)) as u8;
                rgb[dst + 2] = libm::round(b.clamp(0.0, 255.0)) as u8;
            }
        }
    }
    Ok((width, height, rgb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_q90_roundtrip_exceeds_35db_psnr() {
        let w = 64u32;
        let h = 48u32;
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                rgb.push((x * 4) as u8);
                rgb.push((y * 5) as u8);
                rgb.push((((x + y) * 2) % 256) as u8);
            }
        }
        let encoded = encode_jpeg_rgb8(w, h, &rgb, 90).unwrap();
        let (dw, dh, decoded) = decode_jpeg_rgb8(&encoded).unwrap();
        assert_eq!((dw, dh), (w, h));
        let mse: f64 = rgb
            .iter()
            .zip(&decoded)
            .map(|(&a, &b)| {
                let d = f64::from(a) - f64::from(b);
                d * d
            })
            .sum::<f64>()
            / (rgb.len() as f64);
        let psnr = 10.0 * libm::log10(255.0 * 255.0 / mse.max(1e-12));
        assert!(psnr >= 35.0, "PSNR {psnr:.2} dB < 35 dB");
    }

    #[test]
    fn jpeg_decoder_rejects_truncated_data_without_panic() {
        let err = decode_jpeg_rgb8(b"\xFF\xD8\xFF\xC0\x00\x05").unwrap_err();
        assert_eq!(err.code, Code::VideoCorrupt);
        let err2 = decode_jpeg_rgb8(b"not a jpeg").unwrap_err();
        assert_eq!(err2.code, Code::VideoCorrupt);
    }

    #[test]
    fn regression_347_jpeg_non_max_luma_sampling_and_duplicate_ids_do_not_panic() {
        // Take a valid 16x16 JPEG and craft SOF0 with c0=(1,1), c1=(2,2), c2=(1,1).
        let base = encode_jpeg_rgb8(16, 16, &vec![128u8; 16 * 16 * 3], 90).unwrap();
        let mut crafted = base.clone();
        // Locate SOF0 (0xFF 0xC0).
        let sof = crafted
            .windows(2)
            .position(|w| w == [0xFF, 0xC0])
            .expect("SOF0 present");
        // Component 2 sampling factor byte is at sof + 10 (id=1, samp=0x11, qt=0; id=2, samp=0x11, qt=1).
        // Make component 2 have 2x2 sampling while component 1 stays 1x1.
        crafted[sof + 14] = 0x22;
        // Must either decode cleanly with upsampled c0 or return VideoCorrupt — never panic!
        let _ = decode_jpeg_rgb8(&crafted);

        // Duplicate component ID in SOF0 must be rejected with VideoCorrupt.
        let mut dup = base;
        dup[sof + 13] = 1; // duplicate id=1
        assert_eq!(decode_jpeg_rgb8(&dup).unwrap_err().code, Code::VideoCorrupt);
    }
}
