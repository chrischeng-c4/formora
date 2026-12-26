//! Pure safe-Rust TrueType (`.ttf`) outline parser, hole bridging, ear-clipping
//! triangulation, and closed manifold text extrusion.
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::Mesh;
use std::collections::BTreeMap;

const MAX_COMPOSITE_DEPTH: u32 = 8;
pub const MAX_FONT_BYTES: usize = 64 * 1024 * 1024;
const MAX_CONTOUR_POINTS: usize = 65_536;

struct TableRange {
    offset: usize,
    length: usize,
}

enum CmapSubtable {
    Format4(usize),
    Format12(usize),
}

struct Font<'a> {
    units_per_em: u16,
    index_to_loc_format: i16,
    num_glyphs: u16,
    num_h_metrics: u16,
    hmtx: &'a [u8],
    loca: &'a [u8],
    glyf: &'a [u8],
    cmap_bytes: &'a [u8],
    cmap_subtable: CmapSubtable,
}

fn read_u16(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off.checked_add(2)?)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

fn read_i16(b: &[u8], off: usize) -> Option<i16> {
    Some(read_u16(b, off)? as i16)
}

fn read_u32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn font_err(msg: impl Into<String>) -> Error {
    Error::new(Code::TextInvalidFont, "/font", msg)
}

impl<'a> Font<'a> {
    fn parse(data: &'a [u8]) -> Result<Self, Error> {
        if data.len() > MAX_FONT_BYTES {
            return Err(font_err("font file exceeds 64 MiB limit"));
        }
        let sfnt = read_u32(data, 0).ok_or_else(|| font_err("truncated sfnt header"))?;
        if sfnt != 0x0001_0000 && sfnt != 0x7472_7565 {
            return Err(font_err(
                "unsupported font sfnt version (expected TrueType .ttf)",
            ));
        }
        let num_tables =
            read_u16(data, 4).ok_or_else(|| font_err("truncated table count"))? as usize;
        let mut tables: BTreeMap<[u8; 4], TableRange> = BTreeMap::new();
        for i in 0..num_tables {
            let rec = 12usize
                .checked_add(
                    i.checked_mul(16)
                        .ok_or_else(|| font_err("table overflow"))?,
                )
                .ok_or_else(|| font_err("table overflow"))?;
            let tag_slice = data
                .get(rec..rec + 4)
                .ok_or_else(|| font_err("truncated table directory"))?;
            let tag = [tag_slice[0], tag_slice[1], tag_slice[2], tag_slice[3]];
            let offset =
                read_u32(data, rec + 8).ok_or_else(|| font_err("truncated table offset"))? as usize;
            let length = read_u32(data, rec + 12)
                .ok_or_else(|| font_err("truncated table length"))?
                as usize;
            let end = offset
                .checked_add(length)
                .ok_or_else(|| font_err("table range overflow"))?;
            if end > data.len() {
                return Err(font_err("table extends past end of font file"));
            }
            tables.insert(tag, TableRange { offset, length });
        }
        let slice_of = |tag: &[u8; 4]| -> Result<&'a [u8], Error> {
            let r = tables.get(tag).ok_or_else(|| {
                font_err(format!(
                    "missing required table {:?}",
                    std::str::from_utf8(tag).unwrap_or("?")
                ))
            })?;
            Ok(&data[r.offset..r.offset + r.length])
        };
        let head = slice_of(b"head")?;
        let hhea = slice_of(b"hhea")?;
        let maxp = slice_of(b"maxp")?;
        let hmtx = slice_of(b"hmtx")?;
        let loca = slice_of(b"loca")?;
        let glyf = slice_of(b"glyf")?;
        let cmap_bytes = slice_of(b"cmap")?;

        let units_per_em = read_u16(head, 18).ok_or_else(|| font_err("truncated head table"))?;
        if units_per_em == 0 {
            return Err(font_err("head.unitsPerEm must be > 0"));
        }
        let index_to_loc_format =
            read_i16(head, 50).ok_or_else(|| font_err("truncated head table"))?;
        let num_glyphs = read_u16(maxp, 4).ok_or_else(|| font_err("truncated maxp table"))?;
        let num_h_metrics = read_u16(hhea, 34).ok_or_else(|| font_err("truncated hhea table"))?;
        if num_h_metrics == 0 {
            return Err(font_err("hhea.numberOfHMetrics must be > 0"));
        }
        let cmap_subtable = select_cmap_subtable(cmap_bytes)?;
        Ok(Self {
            units_per_em,
            index_to_loc_format,
            num_glyphs,
            num_h_metrics,
            hmtx,
            loca,
            glyf,
            cmap_bytes,
            cmap_subtable,
        })
    }

    fn glyph_advance(&self, gid: u16) -> f64 {
        let idx = (gid as usize).min(self.num_h_metrics as usize - 1);
        read_u16(self.hmtx, idx * 4).unwrap_or(0) as f64
    }

    fn lookup_glyph(&self, cp: u32) -> Result<Option<u16>, Error> {
        match self.cmap_subtable {
            CmapSubtable::Format12(off) => lookup_cmap_format12(self.cmap_bytes, off, cp),
            CmapSubtable::Format4(off) => lookup_cmap_format4(self.cmap_bytes, off, cp),
        }
    }

    fn glyph_slice(&self, gid: u16) -> Result<&'a [u8], Error> {
        if gid >= self.num_glyphs {
            return Err(font_err("glyph id out of range"));
        }
        let (start, end) = match self.index_to_loc_format {
            0 => {
                let s = read_u16(self.loca, gid as usize * 2)
                    .ok_or_else(|| font_err("truncated loca table"))?
                    as usize
                    * 2;
                let e = read_u16(self.loca, (gid as usize + 1) * 2)
                    .ok_or_else(|| font_err("truncated loca table"))?
                    as usize
                    * 2;
                (s, e)
            }
            1 => {
                let s = read_u32(self.loca, gid as usize * 4)
                    .ok_or_else(|| font_err("truncated loca table"))?
                    as usize;
                let e = read_u32(self.loca, (gid as usize + 1) * 4)
                    .ok_or_else(|| font_err("truncated loca table"))?
                    as usize;
                (s, e)
            }
            _ => return Err(font_err("invalid head.indexToLocFormat")),
        };
        if end < start || end > self.glyf.len() {
            return Err(font_err("invalid glyph offset range in loca"));
        }
        Ok(&self.glyf[start..end])
    }

    fn glyph_contours(
        &self,
        gid: u16,
        tolerance_font_units: f64,
        depth: u32,
    ) -> Result<Vec<Vec<[f64; 2]>>, Error> {
        if depth > MAX_COMPOSITE_DEPTH {
            return Err(font_err("composite glyph nesting limit exceeded"));
        }
        let g = self.glyph_slice(gid)?;
        if g.is_empty() {
            return Ok(Vec::new());
        }
        let n_contours = read_i16(g, 0).ok_or_else(|| font_err("truncated glyph header"))?;
        if n_contours == 0 {
            return Ok(Vec::new());
        }
        if n_contours > 0 {
            parse_simple_glyph(g, n_contours as usize, tolerance_font_units)
        } else {
            self.parse_composite_glyph(g, tolerance_font_units, depth)
        }
    }

    fn parse_composite_glyph(
        &self,
        g: &[u8],
        tolerance_font_units: f64,
        depth: u32,
    ) -> Result<Vec<Vec<[f64; 2]>>, Error> {
        let mut pos = 10usize;
        let mut out = Vec::new();
        loop {
            let flags = read_u16(g, pos).ok_or_else(|| font_err("truncated composite glyph"))?;
            let sub_gid =
                read_u16(g, pos + 2).ok_or_else(|| font_err("truncated composite glyph"))?;
            pos += 4;
            let (dx, dy) = if flags & 0x0002 != 0 {
                // ARGS_ARE_XY_VALUES
                if flags & 0x0001 != 0 {
                    let x = read_i16(g, pos).ok_or_else(|| font_err("truncated composite args"))?
                        as f64;
                    let y = read_i16(g, pos + 2)
                        .ok_or_else(|| font_err("truncated composite args"))?
                        as f64;
                    pos += 4;
                    (x, y)
                } else {
                    let x = *g
                        .get(pos)
                        .ok_or_else(|| font_err("truncated composite args"))?
                        as i8 as f64;
                    let y = *g
                        .get(pos + 1)
                        .ok_or_else(|| font_err("truncated composite args"))?
                        as i8 as f64;
                    pos += 2;
                    (x, y)
                }
            } else {
                // Point matching offset not supported; advance past args
                pos += if flags & 0x0001 != 0 { 4 } else { 2 };
                (0.0, 0.0)
            };
            let (mut a, mut b, mut c, mut d) = (1.0, 0.0, 0.0, 1.0);
            if flags & 0x0008 != 0 {
                let s = read_i16(g, pos).ok_or_else(|| font_err("truncated composite scale"))?
                    as f64
                    / 16384.0;
                pos += 2;
                a = s;
                d = s;
            } else if flags & 0x0040 != 0 {
                a = read_i16(g, pos).ok_or_else(|| font_err("truncated composite xy scale"))?
                    as f64
                    / 16384.0;
                d = read_i16(g, pos + 2).ok_or_else(|| font_err("truncated composite xy scale"))?
                    as f64
                    / 16384.0;
                pos += 4;
            } else if flags & 0x0080 != 0 {
                a = read_i16(g, pos).ok_or_else(|| font_err("truncated composite matrix"))? as f64
                    / 16384.0;
                b = read_i16(g, pos + 2).ok_or_else(|| font_err("truncated composite matrix"))?
                    as f64
                    / 16384.0;
                c = read_i16(g, pos + 4).ok_or_else(|| font_err("truncated composite matrix"))?
                    as f64
                    / 16384.0;
                d = read_i16(g, pos + 6).ok_or_else(|| font_err("truncated composite matrix"))?
                    as f64
                    / 16384.0;
                pos += 8;
            }
            for contour in self.glyph_contours(sub_gid, tolerance_font_units, depth + 1)? {
                let transformed = contour
                    .into_iter()
                    .map(|p| [a * p[0] + c * p[1] + dx, b * p[0] + d * p[1] + dy])
                    .collect();
                out.push(transformed);
            }
            if flags & 0x0020 == 0 {
                break;
            }
        }
        Ok(out)
    }
}

fn select_cmap_subtable(cmap: &[u8]) -> Result<CmapSubtable, Error> {
    let num_tables = read_u16(cmap, 2).ok_or_else(|| font_err("truncated cmap header"))? as usize;
    let mut best_format4 = None;
    let mut best_format12 = None;
    for i in 0..num_tables {
        let rec = 4usize
            .checked_add(i.checked_mul(8).ok_or_else(|| font_err("cmap overflow"))?)
            .ok_or_else(|| font_err("cmap overflow"))?;
        let platform = read_u16(cmap, rec).ok_or_else(|| font_err("truncated cmap record"))?;
        let encoding = read_u16(cmap, rec + 2).ok_or_else(|| font_err("truncated cmap record"))?;
        let off =
            read_u32(cmap, rec + 4).ok_or_else(|| font_err("truncated cmap record"))? as usize;
        let fmt = read_u16(cmap, off).ok_or_else(|| font_err("truncated cmap subtable"))?;
        let is_unicode = (platform == 3 && (encoding == 1 || encoding == 10)) || platform == 0;
        if is_unicode && fmt == 12 {
            best_format12 = Some(off);
        } else if is_unicode && fmt == 4 {
            best_format4 = Some(off);
        }
    }
    if let Some(off) = best_format12 {
        return Ok(CmapSubtable::Format12(off));
    }
    if let Some(off) = best_format4 {
        return Ok(CmapSubtable::Format4(off));
    }
    Err(font_err(
        "cmap has no supported Unicode subtable (format 4 or 12)",
    ))
}

fn lookup_cmap_format12(cmap: &[u8], off: usize, cp: u32) -> Result<Option<u16>, Error> {
    let count_off = off
        .checked_add(12)
        .ok_or_else(|| font_err("cmap12 overflow"))?;
    let num_groups =
        read_u32(cmap, count_off).ok_or_else(|| font_err("truncated cmap format 12"))? as usize;
    let groups_base = off
        .checked_add(16)
        .ok_or_else(|| font_err("cmap12 overflow"))?;
    for i in 0..num_groups {
        let g = groups_base
            .checked_add(
                i.checked_mul(12)
                    .ok_or_else(|| font_err("cmap12 overflow"))?,
            )
            .ok_or_else(|| font_err("cmap12 overflow"))?;
        let start = read_u32(cmap, g).ok_or_else(|| font_err("truncated cmap12 group"))?;
        let end = read_u32(cmap, g + 4).ok_or_else(|| font_err("truncated cmap12 group"))?;
        let gid0 = read_u32(cmap, g + 8).ok_or_else(|| font_err("truncated cmap12 group"))?;
        if cp >= start && cp <= end {
            let gid = gid0.wrapping_add(cp - start);
            return Ok(u16::try_from(gid).ok().filter(|&v| v != 0));
        }
    }
    Ok(None)
}

fn lookup_cmap_format4(cmap: &[u8], off: usize, cp: u32) -> Result<Option<u16>, Error> {
    let Ok(cp16) = u16::try_from(cp) else {
        return Ok(None);
    };
    let seg_off = off
        .checked_add(6)
        .ok_or_else(|| font_err("cmap4 overflow"))?;
    let seg_count_x2 =
        read_u16(cmap, seg_off).ok_or_else(|| font_err("truncated cmap format 4"))? as usize;
    if seg_count_x2 == 0 || seg_count_x2 % 2 != 0 {
        return Err(font_err("invalid cmap format 4 segCountX2"));
    }
    let seg_count = seg_count_x2 / 2;
    let end_base = off
        .checked_add(14)
        .ok_or_else(|| font_err("cmap4 overflow"))?;
    let start_base = end_base
        .checked_add(seg_count_x2 + 2)
        .ok_or_else(|| font_err("cmap4 overflow"))?;
    let delta_base = start_base
        .checked_add(seg_count_x2)
        .ok_or_else(|| font_err("cmap4 overflow"))?;
    let range_base = delta_base
        .checked_add(seg_count_x2)
        .ok_or_else(|| font_err("cmap4 overflow"))?;
    for i in 0..seg_count {
        let step = i.checked_mul(2).ok_or_else(|| font_err("cmap4 overflow"))?;
        let end_code = read_u16(
            cmap,
            end_base
                .checked_add(step)
                .ok_or_else(|| font_err("cmap4 overflow"))?,
        )
        .ok_or_else(|| font_err("truncated cmap4"))?;
        let start_code = read_u16(
            cmap,
            start_base
                .checked_add(step)
                .ok_or_else(|| font_err("cmap4 overflow"))?,
        )
        .ok_or_else(|| font_err("truncated cmap4"))?;
        let id_delta = read_i16(
            cmap,
            delta_base
                .checked_add(step)
                .ok_or_else(|| font_err("cmap4 overflow"))?,
        )
        .ok_or_else(|| font_err("truncated cmap4"))?;
        let id_range_pos = range_base
            .checked_add(step)
            .ok_or_else(|| font_err("cmap4 overflow"))?;
        let id_range_off =
            read_u16(cmap, id_range_pos).ok_or_else(|| font_err("truncated cmap4"))? as usize;
        if start_code == 0xFFFF && end_code == 0xFFFF {
            break;
        }
        if cp16 >= start_code && cp16 <= end_code {
            let gid = if id_range_off == 0 {
                (cp16 as i32).wrapping_add(id_delta as i32) as u16
            } else {
                let rel = (cp16 - start_code) as usize;
                let gpos = id_range_pos
                    .checked_add(id_range_off)
                    .and_then(|v| v.checked_add(rel * 2))
                    .ok_or_else(|| font_err("cmap4 overflow"))?;
                let raw = read_u16(cmap, gpos).unwrap_or(0);
                if raw == 0 {
                    0
                } else {
                    (raw as i32).wrapping_add(id_delta as i32) as u16
                }
            };
            return Ok((gid != 0).then_some(gid));
        }
    }
    Ok(None)
}

fn parse_simple_glyph(g: &[u8], n_contours: usize, tol: f64) -> Result<Vec<Vec<[f64; 2]>>, Error> {
    let mut end_pts = Vec::with_capacity(n_contours);
    let mut pos = 10usize;
    for _ in 0..n_contours {
        end_pts.push(
            read_u16(g, pos).ok_or_else(|| font_err("truncated contour end points"))? as usize,
        );
        pos += 2;
    }
    let ins_len = read_u16(g, pos).ok_or_else(|| font_err("truncated instructionLength"))? as usize;
    pos = pos
        .checked_add(2 + ins_len)
        .ok_or_else(|| font_err("glyph overflow"))?;
    let n_pts = end_pts.last().copied().unwrap_or(0) + 1;
    if n_pts > MAX_CONTOUR_POINTS {
        return Err(font_err("glyph contour point count exceeds limit"));
    }
    let mut flags = Vec::with_capacity(n_pts);
    while flags.len() < n_pts {
        let f = *g
            .get(pos)
            .ok_or_else(|| font_err("truncated glyph flags"))?;
        pos += 1;
        flags.push(f);
        if f & 0x08 != 0 {
            let repeat =
                *g.get(pos)
                    .ok_or_else(|| font_err("truncated flag repeat"))? as usize;
            pos += 1;
            for _ in 0..repeat {
                if flags.len() >= n_pts {
                    break;
                }
                flags.push(f);
            }
        }
    }
    let mut xs = Vec::with_capacity(n_pts);
    let mut x = 0i32;
    for &f in &flags {
        let dx = if f & 0x02 != 0 {
            let v = *g.get(pos).ok_or_else(|| font_err("truncated x coord"))? as i32;
            pos += 1;
            if f & 0x10 != 0 { v } else { -v }
        } else if f & 0x10 != 0 {
            0
        } else {
            let v = read_i16(g, pos).ok_or_else(|| font_err("truncated x coord"))? as i32;
            pos += 2;
            v
        };
        x = x.wrapping_add(dx);
        xs.push(x as f64);
    }
    let mut ys = Vec::with_capacity(n_pts);
    let mut y = 0i32;
    for &f in &flags {
        let dy = if f & 0x04 != 0 {
            let v = *g.get(pos).ok_or_else(|| font_err("truncated y coord"))? as i32;
            pos += 1;
            if f & 0x20 != 0 { v } else { -v }
        } else if f & 0x20 != 0 {
            0
        } else {
            let v = read_i16(g, pos).ok_or_else(|| font_err("truncated y coord"))? as i32;
            pos += 2;
            v
        };
        y = y.wrapping_add(dy);
        ys.push(y as f64);
    }
    let mut contours = Vec::with_capacity(n_contours);
    let mut start = 0usize;
    for end in end_pts {
        if end < start || end >= n_pts {
            return Err(font_err("invalid contour endpoint index"));
        }
        let pts: Vec<([f64; 2], bool)> = (start..=end)
            .map(|i| ([xs[i], ys[i]], flags[i] & 0x01 != 0))
            .collect();
        contours.push(flatten_contour(&pts, tol));
        start = end + 1;
    }
    Ok(contours)
}

fn flatten_contour(raw: &[([f64; 2], bool)], tol: f64) -> Vec<[f64; 2]> {
    if raw.len() < 2 {
        return Vec::new();
    }
    // Expand implicit on-curve midpoints between consecutive off-curve points.
    let mut expanded: Vec<([f64; 2], bool)> = Vec::with_capacity(raw.len() * 2);
    for i in 0..raw.len() {
        let (p0, on0) = raw[i];
        let (p1, on1) = raw[(i + 1) % raw.len()];
        expanded.push((p0, on0));
        if !on0 && !on1 {
            expanded.push(([(p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5], true));
        }
    }
    // Rotate so index 0 is on-curve.
    let first_on = expanded.iter().position(|&(_, on)| on).unwrap_or(0);
    expanded.rotate_left(first_on);
    let mut out = Vec::new();
    let n = expanded.len();
    let mut i = 0;
    while i < n {
        let (p0, _) = expanded[i];
        out.push(p0);
        let next = (i + 1) % n;
        if expanded[next].1 {
            i += 1;
        } else {
            let ctrl = expanded[next].0;
            let p2 = expanded[(i + 2) % n].0;
            flatten_quad(p0, ctrl, p2, tol, 0, &mut out);
            i += 2;
        }
    }
    // Drop near-duplicate consecutive vertices.
    let mut clean: Vec<[f64; 2]> = Vec::with_capacity(out.len());
    for p in out {
        if let Some(last) = clean.last() {
            if (p[0] - last[0]).abs() < 1e-9 && (p[1] - last[1]).abs() < 1e-9 {
                continue;
            }
        }
        clean.push(p);
    }
    if clean.len() > 1 {
        let f = clean[0];
        let l = *clean.last().unwrap();
        if (f[0] - l[0]).abs() < 1e-9 && (f[1] - l[1]).abs() < 1e-9 {
            clean.pop();
        }
    }
    clean
}

fn flatten_quad(
    p0: [f64; 2],
    p1: [f64; 2],
    p2: [f64; 2],
    tol: f64,
    depth: u32,
    out: &mut Vec<[f64; 2]>,
) {
    let mid_chord = [(p0[0] + p2[0]) * 0.5, (p0[1] + p2[1]) * 0.5];
    let dx = p1[0] - mid_chord[0];
    let dy = p1[1] - mid_chord[1];
    if depth >= 10 || libm::hypot(dx, dy) <= tol {
        out.push(p2);
        return;
    }
    let p01 = [(p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5];
    let p12 = [(p1[0] + p2[0]) * 0.5, (p1[1] + p2[1]) * 0.5];
    let p012 = [(p01[0] + p12[0]) * 0.5, (p01[1] + p12[1]) * 0.5];
    flatten_quad(p0, p01, p012, tol, depth + 1, out);
    flatten_quad(p012, p12, p2, tol, depth + 1, out);
}

// ---- 2D Polygon-with-holes triangulation (bridge + ear clipping) ----

fn signed_area(poly: &[[f64; 2]]) -> f64 {
    let mut a = 0.0;
    let n = poly.len();
    for i in 0..n {
        let p = poly[i];
        let q = poly[(i + 1) % n];
        a += p[0] * q[1] - q[0] * p[1];
    }
    0.5 * a
}

fn point_in_poly(p: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let n = poly.len();
    let mut j = n - 1;
    for i in 0..n {
        let a = poly[i];
        let b = poly[j];
        let intersects = ((a[1] > p[1]) != (b[1] > p[1]))
            && (p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn cross2(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn point_in_tri(p: [f64; 2], a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    let c1 = cross2(a, b, p);
    let c2 = cross2(b, c, p);
    let c3 = cross2(c, a, p);
    c1 >= -1e-12 && c2 >= -1e-12 && c3 >= -1e-12
}

/// Triangulate a set of contours for one glyph, returning:
/// - `vertices`: exact unique boundary vertices (index == vertex ID on front/back)
/// - `contour_ranges`: `(start, len)` of each contour in `vertices` (outer CCW, holes CW)
/// - `triangles`: front-face CCW triangles indexing into `vertices`
type TriangulatedContours = (Vec<[f64; 2]>, Vec<(usize, usize)>, Vec<[usize; 3]>);

fn triangulate_contours(mut contours: Vec<Vec<[f64; 2]>>) -> TriangulatedContours {
    contours.retain(|c| c.len() >= 3 && signed_area(c).abs() > 1e-12);
    if contours.is_empty() {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    // Determine nesting depth for each contour.
    let n = contours.len();
    let mut parents: Vec<Option<usize>> = vec![None; n];
    let mut depths: Vec<usize> = vec![0; n];
    for i in 0..n {
        let p = contours[i][0];
        let area_i = signed_area(&contours[i]).abs();
        let mut best_parent: Option<(usize, f64)> = None;
        for (j, outer) in contours.iter().enumerate() {
            if i == j {
                continue;
            }
            let area_j = signed_area(outer).abs();
            if area_j > area_i
                && point_in_poly(p, outer)
                && best_parent.is_none_or(|(_, a)| area_j < a)
            {
                best_parent = Some((j, area_j));
            }
        }
        parents[i] = best_parent.map(|(j, _)| j);
    }
    for i in 0..n {
        let mut d = 0;
        let mut cur = parents[i];
        while let Some(p) = cur {
            d += 1;
            cur = parents[p];
        }
        depths[i] = d;
    }
    // Normalize winding: even depth = outer (CCW), odd depth = hole (CW).
    for (i, c) in contours.iter_mut().enumerate() {
        let is_outer = depths[i] % 2 == 0;
        let area = signed_area(c);
        if (is_outer && area < 0.0) || (!is_outer && area > 0.0) {
            c.reverse();
        }
    }
    let mut vertices = Vec::new();
    let mut ranges = Vec::with_capacity(n);
    for c in &contours {
        let start = vertices.len();
        vertices.extend_from_slice(c);
        ranges.push((start, c.len()));
    }
    let mut triangles = Vec::new();
    for i in 0..n {
        if depths[i] % 2 != 0 {
            continue;
        }
        let mut ring: Vec<usize> = (ranges[i].0..ranges[i].0 + ranges[i].1).collect();
        // Collect direct child holes sorted by max X descending.
        let mut holes: Vec<(f64, usize, usize)> = Vec::new();
        for h in 0..n {
            if parents[h] == Some(i) {
                let (hstart, hlen) = ranges[h];
                let (max_idx, max_x) = (0..hlen)
                    .map(|k| (k, vertices[hstart + k][0]))
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .unwrap();
                holes.push((max_x, h, max_idx));
            }
        }
        holes.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, h, m_local) in holes {
            let (hstart, hlen) = ranges[h];
            let m_idx = hstart + m_local;
            let bridge_pos = find_bridge_vertex(&ring, m_idx, &vertices);
            let mut merged = Vec::with_capacity(ring.len() + hlen + 2);
            merged.extend_from_slice(&ring[..=bridge_pos]);
            for k in 0..=hlen {
                merged.push(hstart + (m_local + k) % hlen);
            }
            merged.push(ring[bridge_pos]);
            merged.extend_from_slice(&ring[bridge_pos + 1..]);
            ring = merged;
        }
        ear_clip(&ring, &vertices, &mut triangles);
    }
    (vertices, ranges, triangles)
}

fn find_bridge_vertex(ring: &[usize], hole_idx: usize, verts: &[[f64; 2]]) -> usize {
    let m = verts[hole_idx];
    let mut best_x = f64::INFINITY;
    let mut best_pos = 0usize;
    let mut intersect_pt = m;
    let mut hit_edge = (0usize, 0usize);
    let mut found_hit = false;

    // Cast horizontal ray (+X) from m.
    for i in 0..ring.len() {
        let j = (i + 1) % ring.len();
        let a = verts[ring[i]];
        let b = verts[ring[j]];
        if (a[1] <= m[1] && b[1] > m[1]) || (b[1] <= m[1] && a[1] > m[1]) {
            let t = (m[1] - a[1]) / (b[1] - a[1]);
            let ix = a[0] + t * (b[0] - a[0]);
            if ix >= m[0] && ix < best_x {
                best_x = ix;
                intersect_pt = [ix, m[1]];
                hit_edge = (i, j);
                found_hit = true;
            }
        }
    }
    if found_hit {
        let p_pos = if verts[ring[hit_edge.0]][0] >= verts[ring[hit_edge.1]][0] {
            hit_edge.0
        } else {
            hit_edge.1
        };
        best_pos = p_pos;
        let p = verts[ring[p_pos]];
        let mut min_cos = f64::INFINITY;
        for (i, &vi) in ring.iter().enumerate() {
            if vi == ring[p_pos] {
                continue;
            }
            let r = verts[vi];
            if r[0] < m[0] {
                continue;
            }
            let tri = if p[1] >= m[1] {
                point_in_tri(r, m, intersect_pt, p)
            } else {
                point_in_tri(r, m, p, intersect_pt)
            };
            if tri {
                let dx = r[0] - m[0];
                let dy = (r[1] - m[1]).abs();
                let angle_ratio = if dx.abs() < 1e-12 {
                    f64::INFINITY
                } else {
                    dy / dx
                };
                if angle_ratio < min_cos {
                    min_cos = angle_ratio;
                    best_pos = i;
                }
            }
        }
        return best_pos;
    }
    // Fallback: closest vertex to m.
    let mut best_d = f64::INFINITY;
    for (i, &vi) in ring.iter().enumerate() {
        let v = verts[vi];
        let d = (v[0] - m[0]).powi(2) + (v[1] - m[1]).powi(2);
        if d < best_d {
            best_d = d;
            best_pos = i;
        }
    }
    best_pos
}

fn ear_clip(ring_in: &[usize], verts: &[[f64; 2]], out: &mut Vec<[usize; 3]>) {
    let mut ring = ring_in.to_vec();
    let mut guard = ring.len() * ring.len() + 16;
    while ring.len() > 3 && guard > 0 {
        guard -= 1;
        let n = ring.len();
        let mut clipped = false;
        for i in 0..n {
            let prev = ring[(i + n - 1) % n];
            let curr = ring[i];
            let next = ring[(i + 1) % n];
            let a = verts[prev];
            let b = verts[curr];
            let c = verts[next];
            if cross2(a, b, c) <= 1e-12 {
                continue;
            }
            let mut contains = false;
            for (k, &vk) in ring.iter().enumerate() {
                if k == (i + n - 1) % n || k == i || k == (i + 1) % n {
                    continue;
                }
                if vk == prev || vk == curr || vk == next {
                    continue;
                }
                if point_in_tri(verts[vk], a, b, c) {
                    contains = true;
                    break;
                }
            }
            if !contains {
                out.push([prev, curr, next]);
                ring.remove(i);
                clipped = true;
                break;
            }
        }
        if !clipped {
            break;
        }
    }
    if ring.len() == 3 {
        out.push([ring[0], ring[1], ring[2]]);
    }
}

/// Convert `text` rendered with TrueType bytes `font_bytes` into a closed manifold [`Mesh`].
pub fn text_to_mesh(
    text: &str,
    font_bytes: &[u8],
    size: f64,
    extrude: f64,
    tolerance: f64,
) -> Result<(Mesh, usize), Error> {
    if text.is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "/text",
            "text must not be empty",
        ));
    }
    if !size.is_finite() || size <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/size",
            "size must be finite and > 0",
        ));
    }
    if !extrude.is_finite() || extrude < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/extrude",
            "extrude must be finite and >= 0",
        ));
    }
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/tolerance",
            "tolerance must be finite and > 0",
        ));
    }
    let font = Font::parse(font_bytes)?;
    let scale = size / font.units_per_em as f64;
    let tol_units = tolerance / scale;

    let mut positions: Vec<[f64; 3]> = Vec::new();
    let mut faces: Vec<Vec<u32>> = Vec::new();
    let mut pen_x = 0.0;
    let mut glyph_count = 0usize;

    for ch in text.chars() {
        let cp = ch as u32;
        let gid = font.lookup_glyph(cp)?.ok_or_else(|| {
            Error::new(
                Code::TextMissingGlyph,
                "/text",
                format!("font is missing glyph for '{ch}' (U+{cp:04X})"),
            )
        })?;
        let raw_contours = font.glyph_contours(gid, tol_units, 0)?;
        let scaled_contours: Vec<Vec<[f64; 2]>> = raw_contours
            .into_iter()
            .map(|c| {
                c.into_iter()
                    .map(|p| [pen_x + p[0] * scale, p[1] * scale])
                    .collect()
            })
            .collect();
        let (verts_2d, ranges, tris) = triangulate_contours(scaled_contours);
        if !tris.is_empty() {
            glyph_count += 1;
            let front_base = positions.len();
            if extrude > 0.0 {
                // Back vertices (z = 0)
                let back_base = front_base;
                for v in &verts_2d {
                    positions.push([v[0], v[1], 0.0]);
                }
                // Front vertices (z = extrude)
                let top_base = positions.len();
                for v in &verts_2d {
                    positions.push([v[0], v[1], extrude]);
                }
                // Front faces (CCW looking from +Z)
                for t in &tris {
                    faces.push(vec![
                        (top_base + t[0]) as u32,
                        (top_base + t[1]) as u32,
                        (top_base + t[2]) as u32,
                    ]);
                }
                // Back faces (CW looking from +Z => outward -Z)
                for t in &tris {
                    faces.push(vec![
                        (back_base + t[0]) as u32,
                        (back_base + t[2]) as u32,
                        (back_base + t[1]) as u32,
                    ]);
                }
                // Side quads along each contour (outer CCW and holes CW both give outward normals!)
                for (start, len) in ranges {
                    for i in 0..len {
                        let a = start + i;
                        let b = start + (i + 1) % len;
                        faces.push(vec![
                            (back_base + a) as u32,
                            (back_base + b) as u32,
                            (top_base + b) as u32,
                            (top_base + a) as u32,
                        ]);
                    }
                }
            } else {
                for v in &verts_2d {
                    positions.push([v[0], v[1], 0.0]);
                }
                for t in &tris {
                    faces.push(vec![
                        (front_base + t[0]) as u32,
                        (front_base + t[1]) as u32,
                        (front_base + t[2]) as u32,
                    ]);
                }
            }
        }
        pen_x += font.glyph_advance(gid) * scale;
    }
    let mesh = Mesh::from_faces(&positions, &faces)
        .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
    Ok((mesh, glyph_count))
}
