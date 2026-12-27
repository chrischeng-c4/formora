//! Clean-room pure-safe-Rust TrueType (`.ttf`) outline parser and scanline rasterizer (#180).
//!
//! Supports `cmap` formats 4 (BMP) and 12 (full Unicode), `head`, `maxp`, `hhea`, `hmtx`, `loca`,
//! and simple glyphs in `glyf` (quadratic Bezier contours flattened with fixed subdivision).
//! All reads are strictly bounds-checked and return `input.invalid` on malformed input.
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use std::collections::BTreeMap;

/// Maximum permitted `.ttf` font file size (32 MiB).
pub const MAX_TTF_BYTES: usize = 32 * 1024 * 1024;
const MAX_GLYPH_POINTS: usize = 16_384;
const BEZIER_STEPS: usize = 8;

/// Parsed TrueType font supporting glyph lookup and scanline alpha rasterization.
#[derive(Debug, Clone)]
pub struct TtfFont {
    data: Vec<u8>,
    units_per_em: f64,
    ascent: f64,
    descent: f64,
    num_glyphs: u16,
    num_h_metrics: u16,
    index_to_loc_format: i16,
    loca_offset: usize,
    loca_len: usize,
    glyf_offset: usize,
    glyf_len: usize,
    hmtx_offset: usize,
    hmtx_len: usize,
    cmap_subtable_offset: usize,
    cmap_format: u16,
}

/// Rasterized alpha bitmap for one glyph.
#[derive(Debug, Clone)]
pub struct RasterGlyph {
    pub width: usize,
    pub height: usize,
    pub offset_x: f64,
    pub offset_y: f64,
    pub advance: f64,
    /// Row-major alpha coverage values in `0..=255`.
    pub alpha: Vec<u8>,
}

fn bad_font(msg: impl Into<String>) -> Error {
    Error::new(Code::InputInvalid, "/font", msg)
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16> {
    let slice = data
        .get(offset..offset + 2)
        .ok_or_else(|| bad_font("truncated TTF file"))?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_i16(data: &[u8], offset: usize) -> Result<i16> {
    Ok(read_u16(data, offset)? as i16)
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32> {
    let slice = data
        .get(offset..offset + 4)
        .ok_or_else(|| bad_font("truncated TTF file"))?;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u8(data: &[u8], offset: usize) -> Result<u8> {
    data.get(offset)
        .copied()
        .ok_or_else(|| bad_font("truncated TTF file"))
}

impl TtfFont {
    /// Parses a `.ttf` font byte buffer.
    pub fn parse(data: Vec<u8>) -> Result<Self> {
        if data.len() > MAX_TTF_BYTES {
            return Err(Error::new(
                Code::LimitExceeded,
                "/font",
                format!("font file exceeds {MAX_TTF_BYTES} byte limit"),
            ));
        }
        if data.len() < 12 {
            return Err(bad_font("font file is too short to be a valid TTF"));
        }
        let sfnt = read_u32(&data, 0)?;
        if sfnt != 0x0001_0000 && sfnt != u32::from_be_bytes(*b"true") {
            return Err(bad_font("unsupported font header (expected TrueType .ttf)"));
        }
        let num_tables = read_u16(&data, 4)? as usize;
        if num_tables == 0 || num_tables > 256 {
            return Err(bad_font("invalid TTF table count"));
        }
        let mut tables: BTreeMap<[u8; 4], (usize, usize)> = BTreeMap::new();
        for i in 0..num_tables {
            let entry = 12 + i * 16;
            let tag_bytes = data
                .get(entry..entry + 4)
                .ok_or_else(|| bad_font("truncated TTF table directory"))?;
            let tag = [tag_bytes[0], tag_bytes[1], tag_bytes[2], tag_bytes[3]];
            let offset = read_u32(&data, entry + 8)? as usize;
            let length = read_u32(&data, entry + 12)? as usize;
            let end = offset
                .checked_add(length)
                .ok_or_else(|| bad_font("TTF table offset overflow"))?;
            if end > data.len() {
                return Err(bad_font("TTF table extends past end of file"));
            }
            tables.insert(tag, (offset, length));
        }

        let req = |tag: &[u8; 4]| -> Result<(usize, usize)> {
            tables.get(tag).copied().ok_or_else(|| {
                bad_font(format!(
                    "TTF missing required table {:?}",
                    std::str::from_utf8(tag).unwrap_or("?")
                ))
            })
        };

        let (head_off, head_len) = req(b"head")?;
        if head_len < 54 {
            return Err(bad_font("TTF head table too short"));
        }
        let units_per_em = read_u16(&data, head_off + 18)?;
        if units_per_em == 0 {
            return Err(bad_font("TTF head unitsPerEm is zero"));
        }
        let index_to_loc_format = read_i16(&data, head_off + 50)?;
        if index_to_loc_format != 0 && index_to_loc_format != 1 {
            return Err(bad_font("TTF indexToLocFormat must be 0 or 1"));
        }

        let (maxp_off, maxp_len) = req(b"maxp")?;
        if maxp_len < 6 {
            return Err(bad_font("TTF maxp table too short"));
        }
        let num_glyphs = read_u16(&data, maxp_off + 4)?;

        let (hhea_off, hhea_len) = req(b"hhea")?;
        if hhea_len < 36 {
            return Err(bad_font("TTF hhea table too short"));
        }
        let ascent = f64::from(read_i16(&data, hhea_off + 4)?);
        let descent = f64::from(read_i16(&data, hhea_off + 6)?);
        let num_h_metrics = read_u16(&data, hhea_off + 34)?;

        let (hmtx_offset, hmtx_len) = req(b"hmtx")?;
        let (loca_offset, loca_len) = req(b"loca")?;
        let (glyf_offset, glyf_len) = req(b"glyf")?;
        let (cmap_off, cmap_len) = req(b"cmap")?;
        let (cmap_subtable_offset, cmap_format) = find_cmap_subtable(&data, cmap_off, cmap_len)?;

        Ok(Self {
            data,
            units_per_em: f64::from(units_per_em),
            ascent,
            descent,
            num_glyphs,
            num_h_metrics,
            index_to_loc_format,
            loca_offset,
            loca_len,
            glyf_offset,
            glyf_len,
            hmtx_offset,
            hmtx_len,
            cmap_subtable_offset,
            cmap_format,
        })
    }

    /// Maps a Unicode scalar value to a glyph ID, or `None` if absent.
    pub fn glyph_index(&self, ch: char) -> Option<u16> {
        let code = ch as u32;
        let gid = match self.cmap_format {
            4 => self.cmap_format4(code).ok().flatten(),
            12 => self.cmap_format12(code).ok().flatten(),
            _ => None,
        }?;
        if gid == 0 || gid >= self.num_glyphs {
            None
        } else {
            Some(gid)
        }
    }

    /// Returns true if the font contains a mapping for `ch`.
    pub fn has_glyph(&self, ch: char) -> bool {
        matches!(ch, '\n' | '\r' | '\t' | ' ') || self.glyph_index(ch).is_some()
    }

    /// Computes horizontal advance width in pixels for `ch` at `font_size_px`.
    pub fn advance_px(&self, ch: char, font_size_px: f64) -> f64 {
        let scale = font_size_px / self.units_per_em;
        let gid = if ch == ' ' {
            self.cmap_format4(b' ' as u32)
                .ok()
                .flatten()
                .or_else(|| self.cmap_format12(b' ' as u32).ok().flatten())
                .unwrap_or(0)
        } else {
            self.glyph_index(ch).unwrap_or(0)
        };
        self.raw_advance(gid) * scale
    }

    fn raw_advance(&self, gid: u16) -> f64 {
        if self.num_h_metrics == 0 || self.hmtx_len < 4 {
            return self.units_per_em * 0.5;
        }
        let idx = gid.min(self.num_h_metrics - 1) as usize;
        let off = self.hmtx_offset + idx * 4;
        if off + 2 <= self.hmtx_offset + self.hmtx_len {
            f64::from(read_u16(&self.data, off).unwrap_or(0))
        } else {
            self.units_per_em * 0.5
        }
    }

    /// Rasterizes `ch` at `font_size_px` using non-zero winding scanline coverage.
    pub fn rasterize(&self, ch: char, font_size_px: f64) -> Option<RasterGlyph> {
        let gid = self.glyph_index(ch)?;
        let scale = font_size_px / self.units_per_em;
        let advance = self.raw_advance(gid) * scale;
        let (start, end) = self.glyph_range(gid).ok()??;
        if start == end {
            return Some(RasterGlyph {
                width: 0,
                height: 0,
                offset_x: 0.0,
                offset_y: 0.0,
                advance,
                alpha: Vec::new(),
            });
        }
        let contours = self.parse_simple_glyph(start, end).ok()?;
        if contours.is_empty() {
            return Some(RasterGlyph {
                width: 0,
                height: 0,
                offset_x: 0.0,
                offset_y: 0.0,
                advance,
                alpha: Vec::new(),
            });
        }
        let baseline_y = self.ascent * scale;
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let mut edges: Vec<([f64; 2], [f64; 2])> = Vec::new();
        for contour in contours {
            let poly = flatten_contour(&contour, scale, baseline_y);
            if poly.len() < 2 {
                continue;
            }
            for i in 0..poly.len() {
                let a = poly[i];
                let b = poly[(i + 1) % poly.len()];
                min_x = min_x.min(a[0]).min(b[0]);
                max_x = max_x.max(a[0]).max(b[0]);
                min_y = min_y.min(a[1]).min(b[1]);
                max_y = max_y.max(a[1]).max(b[1]);
                if (a[1] - b[1]).abs() > 1e-9 {
                    edges.push((a, b));
                }
            }
        }
        if !min_x.is_finite() || edges.is_empty() {
            return Some(RasterGlyph {
                width: 0,
                height: 0,
                offset_x: 0.0,
                offset_y: 0.0,
                advance,
                alpha: Vec::new(),
            });
        }
        let x0 = libm::floor(min_x) as isize;
        let y0 = libm::floor(min_y) as isize;
        let x1 = libm::ceil(max_x) as isize;
        let y1 = libm::ceil(max_y) as isize;
        let width = (x1 - x0).max(0) as usize;
        let height = (y1 - y0).max(0) as usize;
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            return None;
        }
        let mut alpha = vec![0u8; width * height];
        // 4x4 deterministic sub-pixel scanline sampling for clean anti-aliased edges.
        let sub_offsets = [0.125, 0.375, 0.625, 0.875];
        for py in 0..height {
            let base_y = (y0 + py as isize) as f64;
            let mut row_counts = vec![0u8; width];
            for &sy in &sub_offsets {
                let y = base_y + sy;
                let mut hits: Vec<(f64, i32)> = Vec::new();
                for &(a, b) in &edges {
                    let (lo, hi, dir) = if a[1] < b[1] { (a, b, 1) } else { (b, a, -1) };
                    if y >= lo[1] && y < hi[1] {
                        let t = (y - lo[1]) / (hi[1] - lo[1]);
                        hits.push((lo[0] + t * (hi[0] - lo[0]), dir));
                    }
                }
                hits.sort_by(|p, q| p.0.total_cmp(&q.0));
                let mut winding = 0i32;
                let mut prev_x = 0.0;
                for (hx, dir) in hits {
                    if winding != 0 {
                        let start_x = prev_x - x0 as f64;
                        let end_x = hx - x0 as f64;
                        let c0 = libm::floor(start_x).max(0.0) as usize;
                        let c1 = libm::ceil(end_x).min(width as f64).max(0.0) as usize;
                        for (px, count) in row_counts.iter_mut().enumerate().take(c1).skip(c0) {
                            let cov = ((px as f64 + 1.0).min(end_x) - (px as f64).max(start_x))
                                .clamp(0.0, 1.0);
                            let add = libm::round(cov * 4.0) as u8;
                            *count = count.saturating_add(add);
                        }
                    }
                    winding += dir;
                    prev_x = hx;
                }
            }
            for (px, count) in row_counts.into_iter().enumerate() {
                alpha[py * width + px] = ((u32::from(count) * 255) / 16).min(255) as u8;
            }
        }
        Some(RasterGlyph {
            width,
            height,
            offset_x: x0 as f64,
            offset_y: y0 as f64,
            advance,
            alpha,
        })
    }

    /// Returns nominal font line height in pixels (positive downward).
    pub fn line_height_px(&self, font_size_px: f64) -> f64 {
        let h = (self.ascent - self.descent).max(self.units_per_em * 0.5);
        h * (font_size_px / self.units_per_em)
    }

    fn glyph_range(&self, gid: u16) -> Result<Option<(usize, usize)>> {
        let (a, b) = if self.index_to_loc_format == 0 {
            let off = self.loca_offset + (gid as usize) * 2;
            if off + 4 > self.loca_offset + self.loca_len {
                return Ok(None);
            }
            (
                (read_u16(&self.data, off)? as usize) * 2,
                (read_u16(&self.data, off + 2)? as usize) * 2,
            )
        } else {
            let off = self.loca_offset + (gid as usize) * 4;
            if off + 8 > self.loca_offset + self.loca_len {
                return Ok(None);
            }
            (
                read_u32(&self.data, off)? as usize,
                read_u32(&self.data, off + 4)? as usize,
            )
        };
        if a > b || b > self.glyf_len {
            return Err(bad_font("TTF loca entry out of range"));
        }
        Ok(Some((self.glyf_offset + a, self.glyf_offset + b)))
    }

    fn parse_simple_glyph(&self, start: usize, end: usize) -> Result<Vec<Vec<(f64, f64, bool)>>> {
        if end - start < 10 {
            return Ok(Vec::new());
        }
        let num_contours = read_i16(&self.data, start)?;
        if num_contours <= 0 {
            // Compound or empty glyphs are skipped cleanly.
            return Ok(Vec::new());
        }
        let nc = num_contours as usize;
        let mut pos = start + 10;
        let mut end_pts = Vec::with_capacity(nc);
        for _ in 0..nc {
            if pos + 2 > end {
                return Err(bad_font("truncated TTF glyph contours"));
            }
            end_pts.push(read_u16(&self.data, pos)? as usize);
            pos += 2;
        }
        let num_points = end_pts.last().copied().map_or(0, |v| v + 1);
        if num_points == 0 || num_points > MAX_GLYPH_POINTS {
            return Ok(Vec::new());
        }
        let instr_len = read_u16(&self.data, pos)? as usize;
        pos = pos
            .checked_add(2 + instr_len)
            .ok_or_else(|| bad_font("TTF instruction length overflow"))?;
        if pos > end {
            return Err(bad_font("truncated TTF glyph instructions"));
        }
        let mut flags = Vec::with_capacity(num_points);
        while flags.len() < num_points {
            let f = read_u8(&self.data, pos)?;
            pos += 1;
            flags.push(f);
            if f & 0x08 != 0 {
                let repeat = read_u8(&self.data, pos)? as usize;
                pos += 1;
                for _ in 0..repeat {
                    if flags.len() >= num_points {
                        break;
                    }
                    flags.push(f);
                }
            }
        }
        let mut xs = Vec::with_capacity(num_points);
        let mut cur_x = 0i32;
        for &f in &flags {
            let dx = if f & 0x02 != 0 {
                let b = i32::from(read_u8(&self.data, pos)?);
                pos += 1;
                if f & 0x10 != 0 { b } else { -b }
            } else if f & 0x10 != 0 {
                0
            } else {
                let v = i32::from(read_i16(&self.data, pos)?);
                pos += 2;
                v
            };
            cur_x += dx;
            xs.push(cur_x);
        }
        let mut ys = Vec::with_capacity(num_points);
        let mut cur_y = 0i32;
        for &f in &flags {
            let dy = if f & 0x04 != 0 {
                let b = i32::from(read_u8(&self.data, pos)?);
                pos += 1;
                if f & 0x20 != 0 { b } else { -b }
            } else if f & 0x20 != 0 {
                0
            } else {
                let v = i32::from(read_i16(&self.data, pos)?);
                pos += 2;
                v
            };
            cur_y += dy;
            ys.push(cur_y);
        }
        if pos > end {
            return Err(bad_font("truncated TTF glyph coordinates"));
        }
        let mut contours = Vec::with_capacity(nc);
        let mut start_pt = 0usize;
        for end_pt in end_pts {
            if end_pt < start_pt || end_pt >= num_points {
                break;
            }
            let mut pts = Vec::with_capacity(end_pt - start_pt + 1);
            for i in start_pt..=end_pt {
                pts.push((f64::from(xs[i]), f64::from(ys[i]), flags[i] & 0x01 != 0));
            }
            contours.push(pts);
            start_pt = end_pt + 1;
        }
        Ok(contours)
    }

    fn cmap_format4(&self, code: u32) -> Result<Option<u16>> {
        if code > 0xFFFF {
            return Ok(None);
        }
        let c = code as u16;
        let off = self.cmap_subtable_offset;
        let seg_count_x2 = read_u16(&self.data, off + 6)? as usize;
        let seg_count = seg_count_x2 / 2;
        let end_codes = off + 14;
        let start_codes = end_codes + seg_count_x2 + 2;
        let id_deltas = start_codes + seg_count_x2;
        let id_range_offsets = id_deltas + seg_count_x2;
        for i in 0..seg_count {
            let end_c = read_u16(&self.data, end_codes + i * 2)?;
            if c <= end_c {
                let start_c = read_u16(&self.data, start_codes + i * 2)?;
                if c < start_c {
                    return Ok(None);
                }
                let id_delta = read_i16(&self.data, id_deltas + i * 2)?;
                let range_off_pos = id_range_offsets + i * 2;
                let range_off = read_u16(&self.data, range_off_pos)? as usize;
                let gid = if range_off == 0 {
                    c.wrapping_add(id_delta as u16)
                } else {
                    let glyph_pos = range_off_pos + range_off + ((c - start_c) as usize) * 2;
                    let raw = read_u16(&self.data, glyph_pos)?;
                    if raw == 0 {
                        0
                    } else {
                        raw.wrapping_add(id_delta as u16)
                    }
                };
                return Ok(Some(gid));
            }
        }
        Ok(None)
    }

    fn cmap_format12(&self, code: u32) -> Result<Option<u16>> {
        let off = self.cmap_subtable_offset;
        let num_groups = read_u32(&self.data, off + 12)? as usize;
        let mut base = off + 16;
        for _ in 0..num_groups {
            let start = read_u32(&self.data, base)?;
            let end = read_u32(&self.data, base + 4)?;
            let start_gid = read_u32(&self.data, base + 8)?;
            if code >= start && code <= end {
                let gid = start_gid.saturating_add(code - start);
                return Ok(u16::try_from(gid).ok());
            }
            base += 12;
        }
        Ok(None)
    }
}

fn find_cmap_subtable(data: &[u8], cmap_off: usize, cmap_len: usize) -> Result<(usize, u16)> {
    if cmap_len < 4 {
        return Err(bad_font("TTF cmap table too short"));
    }
    let num_tables = read_u16(data, cmap_off + 2)? as usize;
    let mut best: Option<(usize, u16, u8)> = None;
    for i in 0..num_tables {
        let entry = cmap_off + 4 + i * 8;
        if entry + 8 > cmap_off + cmap_len {
            break;
        }
        let platform_id = read_u16(data, entry)?;
        let encoding_id = read_u16(data, entry + 2)?;
        let rel_off = read_u32(data, entry + 4)? as usize;
        let sub_off = cmap_off
            .checked_add(rel_off)
            .ok_or_else(|| bad_font("TTF cmap subtable offset overflow"))?;
        if sub_off + 4 > data.len() {
            continue;
        }
        let format = read_u16(data, sub_off)?;
        let rank = match (platform_id, encoding_id, format) {
            (3, 10, 12) | (0, 4, 12) => 4,
            (3, 1, 4) | (0, 3, 4) | (0, _, 4) => 3,
            (_, _, 12) => 2,
            (_, _, 4) => 1,
            _ => 0,
        };
        if rank > 0 && best.is_none_or(|b| rank > b.2) {
            best = Some((sub_off, format, rank));
        }
    }
    best.map(|(o, f, _)| (o, f))
        .ok_or_else(|| bad_font("TTF cmap has no supported format 4 or 12 subtable"))
}

fn flatten_contour(pts: &[(f64, f64, bool)], scale: f64, baseline_y: f64) -> Vec<[f64; 2]> {
    let to_px = |x: f64, y: f64| [x * scale, baseline_y - y * scale];
    let n = pts.len();
    if n < 2 {
        return Vec::new();
    }
    // Expand implicit on-curve midpoints between consecutive off-curve points.
    let mut expanded: Vec<(f64, f64, bool)> = Vec::with_capacity(n * 2);
    for i in 0..n {
        let cur = pts[i];
        let next = pts[(i + 1) % n];
        expanded.push(cur);
        if !cur.2 && !next.2 {
            expanded.push(((cur.0 + next.0) * 0.5, (cur.1 + next.1) * 0.5, true));
        }
    }
    // Rotate so index 0 is on-curve.
    let start_idx = expanded.iter().position(|p| p.2).unwrap_or(0);
    expanded.rotate_left(start_idx);
    if !expanded[0].2 {
        return Vec::new();
    }
    let m = expanded.len();
    let mut out = Vec::with_capacity(m * 2);
    let mut i = 0;
    let p0 = expanded[0];
    out.push(to_px(p0.0, p0.1));
    i += 1;
    while i < m {
        let cur = expanded[i];
        if cur.2 {
            out.push(to_px(cur.0, cur.1));
            i += 1;
        } else {
            let prev = expanded[i - 1];
            let next = expanded[(i + 1) % m];
            for step in 1..=BEZIER_STEPS {
                let t = (step as f64) / (BEZIER_STEPS as f64);
                let inv = 1.0 - t;
                let x = inv * inv * prev.0 + 2.0 * inv * t * cur.0 + t * t * next.0;
                let y = inv * inv * prev.1 + 2.0 * inv * t * cur.1 + t * t * next.1;
                out.push(to_px(x, y));
            }
            i += 2;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_and_truncated_bytes_without_panicking() {
        assert!(TtfFont::parse(Vec::new()).is_err());
        assert!(TtfFont::parse(b"not a ttf file".to_vec()).is_err());
        assert!(TtfFont::parse(vec![0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]).is_err());
    }
}
