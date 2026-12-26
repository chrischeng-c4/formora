//! Tiling math, content-addressed `f32` tile I/O, grayscale PNG decoding, and bilinear sampling.
use core::f64::consts::PI;
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::project::AssetId;
use formora_core::terrain::{ALLOWED_TILE_SAMPLES, MAX_TOTAL_SAMPLES, TerrainData, tile_key};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

/// Maximum permitted PNG heightmap dimension along either axis.
pub const MAX_PNG_DIM: u32 = 16_385;
/// Maximum permitted decoded PNG byte buffer size (512 MiB).
pub const MAX_PNG_BYTES: usize = 512 * 1024 * 1024;

/// Validated grid layout computed before any tile buffer allocation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridLayout {
    pub center: [f64; 2],
    pub size_m: f64,
    pub spacing_m: f64,
    pub tile_samples: u32,
    pub tiles_per_side: u32,
    pub total_samples: u32,
}

impl GridLayout {
    /// Minimum world `(x, y)` corner in meters.
    pub fn origin(&self) -> [f64; 2] {
        let half = self.size_m * 0.5;
        [self.center[0] - half, self.center[1] - half]
    }

    pub fn tile_quads(&self) -> u32 {
        self.tile_samples - 1
    }

    pub fn samples_per_tile(&self) -> usize {
        (self.tile_samples as usize) * (self.tile_samples as usize)
    }
}

/// Helper to build a `terrain.invalid_parameter` error.
pub fn invalid(path: impl Into<String>, message: impl Into<String>) -> Error {
    Error::new(Code::TerrainInvalidParameter, path, message)
}

/// Validates terrain dimensions and computes tile layout strictly before allocation.
pub fn plan_layout(
    size_m: f64,
    spacing_m: f64,
    tile_samples: u32,
    center: [f64; 2],
) -> Result<GridLayout> {
    if !center[0].is_finite() || !center[1].is_finite() {
        return Err(invalid("/center", "center coordinates must be finite"));
    }
    if !size_m.is_finite() || size_m <= 0.0 {
        return Err(invalid("/size_m", "size_m must be finite and positive"));
    }
    if !spacing_m.is_finite() || spacing_m <= 0.0 {
        return Err(invalid(
            "/spacing_m",
            "spacing_m must be finite and positive",
        ));
    }
    if !ALLOWED_TILE_SAMPLES.contains(&tile_samples) {
        return Err(invalid(
            "/tile_samples",
            format!("tile_samples must be 65, 129, or 257 (got {tile_samples})"),
        )
        .hint("use --tile-samples 65, 129, or 257"));
    }

    let desired_quads = libm::ceil(size_m / spacing_m);
    if !desired_quads.is_finite() || desired_quads < 1.0 {
        return Err(invalid(
            "/size_m",
            "size_m / spacing_m must produce a finite positive quad count",
        ));
    }
    let max_quads = MAX_TOTAL_SAMPLES - 1;
    if desired_quads > (max_quads as f64) {
        let est_samples = if desired_quads <= (u64::MAX as f64) {
            (desired_quads as u64).saturating_add(1)
        } else {
            u64::MAX
        };
        return Err(Error::new(
            Code::TerrainTooLarge,
            "/size_m",
            format!(
                "requested terrain requires ~{est_samples} samples per side, exceeding limit {MAX_TOTAL_SAMPLES}"
            ),
        )
        .hint("reduce size_m or increase spacing_m so total samples per side <= 16385"));
    }

    let tile_quads = u64::from(tile_samples - 1);
    let desired_quads_u64 = desired_quads as u64;
    let tiles_per_side = desired_quads_u64.div_ceil(tile_quads);
    let total_samples = tiles_per_side
        .checked_mul(tile_quads)
        .and_then(|q| q.checked_add(1))
        .ok_or_else(|| {
            Error::new(
                Code::TerrainTooLarge,
                "/size_m",
                "terrain grid sample count overflows u64",
            )
        })?;
    if total_samples > MAX_TOTAL_SAMPLES {
        return Err(Error::new(
            Code::TerrainTooLarge,
            "/size_m",
            format!(
                "rounded tiled grid requires {total_samples} samples per side, exceeding limit {MAX_TOTAL_SAMPLES}"
            ),
        )
        .hint("reduce size_m or increase spacing_m, or choose a smaller tile_samples"));
    }

    let actual_size_m = ((total_samples - 1) as f64) * spacing_m;
    Ok(GridLayout {
        center,
        size_m: actual_size_m,
        spacing_m,
        tile_samples,
        tiles_per_side: tiles_per_side as u32,
        total_samples: total_samples as u32,
    })
}

/// Encodes a slice of `f32` tile samples as little-endian bytes.
pub fn encode_tile(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for &v in samples {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes
}

/// Decodes a content-addressed tile asset into `expected_len` `f32` samples.
pub fn decode_tile(bytes: &[u8], expected_len: usize, label: &str) -> Result<Vec<f32>> {
    let expected_bytes = expected_len.checked_mul(4).ok_or_else(|| {
        Error::new(
            Code::ProjectCorrupt,
            "",
            format!("{label}: tile size overflow"),
        )
    })?;
    if bytes.len() != expected_bytes {
        return Err(Error::new(
            Code::ProjectCorrupt,
            "",
            format!(
                "{label}: expected {expected_bytes} bytes, got {}",
                bytes.len()
            ),
        ));
    }
    let mut out = Vec::with_capacity(expected_len);
    for chunk in bytes.chunks_exact(4) {
        let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        if !v.is_finite() {
            return Err(Error::new(
                Code::ProjectCorrupt,
                "",
                format!("{label}: tile contains non-finite value"),
            ));
        }
        out.push(v);
    }
    Ok(out)
}

/// Reads a tile from `map` using `read_asset`, or returns zeros if the tile key is omitted.
pub fn read_tile_or_zero(
    map: &BTreeMap<String, String>,
    key: &str,
    expected_len: usize,
    read_asset: &impl Fn(&AssetId) -> Result<std::sync::Arc<[u8]>>,
) -> Result<Vec<f32>> {
    let Some(hash) = map.get(key) else {
        return Ok(vec![0.0_f32; expected_len]);
    };
    let id: AssetId = hash.parse()?;
    let bytes = read_asset(&id)?;
    decode_tile(&bytes, expected_len, key)
}

/// Reads a required tile from `map` using `read_asset`.
pub fn read_tile_required(
    map: &BTreeMap<String, String>,
    key: &str,
    expected_len: usize,
    read_asset: &impl Fn(&AssetId) -> Result<std::sync::Arc<[u8]>>,
) -> Result<Vec<f32>> {
    let Some(hash) = map.get(key) else {
        return Err(Error::new(
            Code::ProjectCorrupt,
            "",
            format!("missing composite terrain tile {key}"),
        ));
    };
    let id: AssetId = hash.parse()?;
    let bytes = read_asset(&id)?;
    decode_tile(&bytes, expected_len, key)
}

/// Extracts one tile `(tx, ty)` from a flat global `f64` grid (`total × total`), casting to `f32`.
pub fn extract_tile_f32_from_f64(
    grid: &[f64],
    total: usize,
    tx: u32,
    ty: u32,
    tile_samples: u32,
) -> Vec<f32> {
    let ts = tile_samples as usize;
    let tq = ts - 1;
    let gx0 = (tx as usize) * tq;
    let gy0 = (ty as usize) * tq;
    let mut tile = Vec::with_capacity(ts * ts);
    for ly in 0..ts {
        let row = (gy0 + ly) * total + gx0;
        for lx in 0..ts {
            tile.push(grid[row + lx] as f32);
        }
    }
    tile
}

/// Recomputes one composite tile `(tx, ty)` by summing all height layers in `f64` and rounding once to `f32`.
pub fn sum_height_layers_tile(
    terrain: &TerrainData,
    key: &str,
    read_asset: &impl Fn(&AssetId) -> Result<std::sync::Arc<[u8]>>,
) -> Result<Vec<f32>> {
    let n = terrain.samples_per_tile();
    let mut acc = vec![0.0_f64; n];
    for layer in &terrain.height_layers {
        let Some(hash) = layer.tiles.get(key) else {
            continue;
        };
        let id: AssetId = hash.parse()?;
        let bytes = read_asset(&id)?;
        let vals = decode_tile(&bytes, n, &format!("{}/{key}", layer.name))?;
        for (dst, &src) in acc.iter_mut().zip(&vals) {
            *dst += f64::from(src);
        }
    }
    Ok(acc.into_iter().map(|v| v as f32).collect())
}

/// Loads all composite tiles of `terrain` into a flat `total × total` `f64` buffer.
pub fn load_composite_grid(
    terrain: &TerrainData,
    read_asset: &impl Fn(&AssetId) -> Result<std::sync::Arc<[u8]>>,
) -> Result<Vec<f64>> {
    let total = terrain.total_samples as usize;
    let ts = terrain.tile_samples as usize;
    let tq = ts - 1;
    let tps = terrain.tiles_per_side;
    let total_cells = total.checked_mul(total).ok_or_else(|| {
        Error::new(
            Code::TerrainTooLarge,
            "",
            "terrain composite buffer size overflows usize",
        )
    })?;
    let mut grid = vec![0.0_f64; total_cells];
    for ty in 0..tps {
        for tx in 0..tps {
            let key = tile_key(tx, ty);
            let tile = read_tile_required(&terrain.composite_tiles, &key, ts * ts, read_asset)?;
            let gx0 = (tx as usize) * tq;
            let gy0 = (ty as usize) * tq;
            for ly in 0..ts {
                let dst = (gy0 + ly) * total + gx0;
                let src = ly * ts;
                for lx in 0..ts {
                    grid[dst + lx] = f64::from(tile[src + lx]);
                }
            }
        }
    }
    Ok(grid)
}

/// Computes `(min_h, max_h)` across all composite tiles of a terrain.
pub fn compute_height_range(
    terrain: &TerrainData,
    read_asset: &impl Fn(&AssetId) -> Result<std::sync::Arc<[u8]>>,
) -> Result<(f64, f64)> {
    let n = terrain.samples_per_tile();
    let mut min_h = f64::INFINITY;
    let mut max_h = f64::NEG_INFINITY;
    for key in terrain.composite_tiles.keys() {
        let tile = read_tile_required(&terrain.composite_tiles, key, n, read_asset)?;
        for &v in &tile {
            let vf = f64::from(v);
            if vf < min_h {
                min_h = vf;
            }
            if vf > max_h {
                max_h = vf;
            }
        }
    }
    if !min_h.is_finite() || !max_h.is_finite() {
        return Err(Error::new(
            Code::ProjectCorrupt,
            "",
            "terrain has no finite height values",
        ));
    }
    Ok((min_h, max_h))
}

/// Decoded grayscale heightmap normalized to `[0.0, 1.0]`, row-major (`row 0` is `+Y` / north).
pub struct HeightmapImage {
    pub width: u32,
    pub height: u32,
    pub samples: Vec<f64>,
}

impl HeightmapImage {
    /// Reads a 16-bit or 8-bit grayscale PNG from `path`.
    pub fn load_png(path: &Path) -> Result<Self> {
        let file = File::open(path)
            .map_err(|e| invalid("/heightmap", format!("cannot open heightmap PNG: {e}")))?;
        let mut decoder = png::Decoder::new(BufReader::new(file));
        decoder.set_transformations(png::Transformations::IDENTITY);
        let mut reader = decoder
            .read_info()
            .map_err(|e| invalid("/heightmap", format!("failed to read PNG header: {e}")))?;
        let info = reader.info();
        let width = info.width;
        let height = info.height;
        if width == 0 || height == 0 {
            return Err(invalid("/heightmap", "PNG dimensions must be positive"));
        }
        if width > MAX_PNG_DIM || height > MAX_PNG_DIM {
            return Err(Error::new(
                Code::TerrainTooLarge,
                "/heightmap",
                format!("PNG dimensions {width}x{height} exceed {MAX_PNG_DIM}"),
            ));
        }
        if info.color_type != png::ColorType::Grayscale {
            return Err(invalid(
                "/heightmap",
                format!(
                    "heightmap PNG must be grayscale (got {:?})",
                    info.color_type
                ),
            )
            .hint("export an 8-bit or 16-bit single-channel grayscale PNG"));
        }
        let depth = info.bit_depth;
        if !matches!(depth, png::BitDepth::Eight | png::BitDepth::Sixteen) {
            return Err(invalid(
                "/heightmap",
                format!("heightmap PNG bit depth must be 8 or 16 (got {depth:?})"),
            ));
        }
        let buf_size = reader
            .output_buffer_size()
            .ok_or_else(|| invalid("/heightmap", "PNG output buffer size overflow"))?;
        if buf_size > MAX_PNG_BYTES {
            return Err(Error::new(
                Code::TerrainTooLarge,
                "/heightmap",
                format!("PNG decoded buffer {buf_size} bytes exceeds limit {MAX_PNG_BYTES}"),
            ));
        }
        let mut buf = vec![0_u8; buf_size];
        let frame = reader
            .next_frame(&mut buf)
            .map_err(|e| invalid("/heightmap", format!("failed to decode PNG frame: {e}")))?;
        let data = &buf[..frame.buffer_size()];
        let pixel_count = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| invalid("/heightmap", "PNG pixel count overflow"))?;
        let mut samples = Vec::with_capacity(pixel_count);
        match depth {
            png::BitDepth::Sixteen => {
                if data.len() < pixel_count * 2 {
                    return Err(invalid("/heightmap", "truncated 16-bit PNG frame data"));
                }
                for chunk in data[..pixel_count * 2].chunks_exact(2) {
                    let v = u16::from_be_bytes([chunk[0], chunk[1]]);
                    samples.push(f64::from(v) / 65_535.0);
                }
            }
            png::BitDepth::Eight => {
                if data.len() < pixel_count {
                    return Err(invalid("/heightmap", "truncated 8-bit PNG frame data"));
                }
                for &v in &data[..pixel_count] {
                    samples.push(f64::from(v) / 255.0);
                }
            }
            _ => unreachable!("depth validated above"),
        }
        Ok(Self {
            width,
            height,
            samples,
        })
    }

    /// Bilinearly samples normalized height for grid coordinates `(gx, gy)` where `gy = 0` is `-Y`
    /// (south) and `gy = total - 1` is `+Y` (north / PNG row 0).
    pub fn sample_grid(&self, gx: u32, gy: u32, total_samples: u32) -> f64 {
        let denom = (total_samples - 1) as f64;
        let u = (gx as f64) / denom;
        let v = (gy as f64) / denom;
        let px_f = u * ((self.width - 1) as f64);
        let py_f = (1.0 - v) * ((self.height - 1) as f64);

        let x0 = (libm::floor(px_f) as u32).min(self.width - 1);
        let y0 = (libm::floor(py_f) as u32).min(self.height - 1);
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = (px_f - (x0 as f64)).clamp(0.0, 1.0);
        let ty = (py_f - (y0 as f64)).clamp(0.0, 1.0);

        let w = self.width as usize;
        let s00 = self.samples[(y0 as usize) * w + (x0 as usize)];
        let s10 = self.samples[(y0 as usize) * w + (x1 as usize)];
        let s01 = self.samples[(y1 as usize) * w + (x0 as usize)];
        let s11 = self.samples[(y1 as usize) * w + (x1 as usize)];

        let a = s00 + (s10 - s00) * tx;
        let b = s01 + (s11 - s01) * tx;
        a + (b - a) * ty
    }
}

/// Computes unit upward normal (`Z > 0`) and slope in degrees from partial derivatives `(dz_dx, dz_dy)`.
pub fn normal_and_slope(dz_dx: f64, dz_dy: f64) -> ([f64; 3], f64) {
    let grad_mag = libm::hypot(dz_dx, dz_dy);
    let slope_degrees = libm::atan(grad_mag) * (180.0 / PI);
    let inv_len = 1.0 / libm::sqrt(dz_dx * dz_dx + dz_dy * dz_dy + 1.0);
    ([-dz_dx * inv_len, -dz_dy * inv_len, inv_len], slope_degrees)
}

/// Reads one composite height sample at global grid coordinate `(gx, gy)` using `fetch_tile`.
pub fn sample_global_height(
    terrain: &TerrainData,
    gx: u32,
    gy: u32,
    fetch_tile: &mut impl FnMut(u32, u32) -> Result<Vec<f32>>,
) -> Result<f64> {
    let tq = terrain.tile_quads();
    let tx = (gx / tq).min(terrain.tiles_per_side - 1);
    let ty = (gy / tq).min(terrain.tiles_per_side - 1);
    let lx = (gx - tx * tq) as usize;
    let ly = (gy - ty * tq) as usize;
    let ts = terrain.tile_samples as usize;
    let tile = fetch_tile(tx, ty)?;
    Ok(f64::from(tile[ly * ts + lx]))
}

/// Samples bilinear height, upward unit normal (`Z > 0`), and slope in degrees at world `(wx, wy)`
/// using central finite differences across tile boundaries for continuous, quantization-resistant
/// slopes even at tile seams.
pub fn sample_world_surface(
    terrain: &TerrainData,
    wx: f64,
    wy: f64,
    fetch_tile: &mut impl FnMut(u32, u32) -> Result<Vec<f32>>,
) -> Result<Option<(f64, [f64; 3], f64)>> {
    let Some((tx, ty, lx_f, ly_f)) = world_to_tile_local(terrain, wx, wy) else {
        return Ok(None);
    };
    let tile = fetch_tile(tx, ty)?;
    let (height, _, _) =
        sample_bilinear_tile(&tile, terrain.tile_samples, terrain.spacing_m, lx_f, ly_f);

    let [min_x, _, min_y, _] = terrain.bounds();
    let max_g = terrain.total_samples - 1;
    let gx_f = ((wx - min_x) / terrain.spacing_m).clamp(0.0, max_g as f64);
    let gy_f = ((wy - min_y) / terrain.spacing_m).clamp(0.0, max_g as f64);
    let ix = (libm::floor(gx_f) as u32).min(max_g - 1);
    let iy = (libm::floor(gy_f) as u32).min(max_g - 1);
    let u = (gx_f - (ix as f64)).clamp(0.0, 1.0);
    let v = (gy_f - (iy as f64)).clamp(0.0, 1.0);

    // Central difference at one global grid vertex `(gx, gy)`, one-sided only at terrain edges.
    let mut grad_at = |gx: u32, gy: u32| -> Result<(f64, f64)> {
        let xm = gx.saturating_sub(1);
        let xp = (gx + 1).min(max_g);
        let ym = gy.saturating_sub(1);
        let yp = (gy + 1).min(max_g);
        let hxm = sample_global_height(terrain, xm, gy, fetch_tile)?;
        let hxp = sample_global_height(terrain, xp, gy, fetch_tile)?;
        let hym = sample_global_height(terrain, gx, ym, fetch_tile)?;
        let hyp = sample_global_height(terrain, gx, yp, fetch_tile)?;
        let dz_dx = (hxp - hxm) / (((xp - xm) as f64) * terrain.spacing_m);
        let dz_dy = (hyp - hym) / (((yp - ym) as f64) * terrain.spacing_m);
        Ok((dz_dx, dz_dy))
    };

    let (gx00, gy00) = grad_at(ix, iy)?;
    let (gx10, gy10) = grad_at(ix + 1, iy)?;
    let (gx01, gy01) = grad_at(ix, iy + 1)?;
    let (gx11, gy11) = grad_at(ix + 1, iy + 1)?;

    let dz_dx =
        (1.0 - u) * (1.0 - v) * gx00 + u * (1.0 - v) * gx10 + (1.0 - u) * v * gx01 + u * v * gx11;
    let dz_dy =
        (1.0 - u) * (1.0 - v) * gy00 + u * (1.0 - v) * gy10 + (1.0 - u) * v * gy01 + u * v * gy11;
    let (normal, slope) = normal_and_slope(dz_dx, dz_dy);
    Ok(Some((height, normal, slope)))
}

/// Bilinearly samples `(height, normal, slope_degrees)` from a tile `(tx, ty)` at local cell coordinates.
pub fn sample_bilinear_tile(
    tile: &[f32],
    tile_samples: u32,
    spacing_m: f64,
    lx_f: f64,
    ly_f: f64,
) -> (f64, [f64; 3], f64) {
    let max_idx = (tile_samples - 1) as f64;
    let lx_c = lx_f.clamp(0.0, max_idx);
    let ly_c = ly_f.clamp(0.0, max_idx);
    let ix = (libm::floor(lx_c) as usize).min((tile_samples - 2) as usize);
    let iy = (libm::floor(ly_c) as usize).min((tile_samples - 2) as usize);
    let u = (lx_c - (ix as f64)).clamp(0.0, 1.0);
    let v = (ly_c - (iy as f64)).clamp(0.0, 1.0);

    let ts = tile_samples as usize;
    let h00 = f64::from(tile[iy * ts + ix]);
    let h10 = f64::from(tile[iy * ts + ix + 1]);
    let h01 = f64::from(tile[(iy + 1) * ts + ix]);
    let h11 = f64::from(tile[(iy + 1) * ts + ix + 1]);

    let height =
        (1.0 - u) * (1.0 - v) * h00 + u * (1.0 - v) * h10 + (1.0 - u) * v * h01 + u * v * h11;
    let dz_dx = ((1.0 - v) * (h10 - h00) + v * (h11 - h01)) / spacing_m;
    let dz_dy = ((1.0 - u) * (h01 - h00) + u * (h11 - h10)) / spacing_m;
    let (normal, slope) = normal_and_slope(dz_dx, dz_dy);
    (height, normal, slope)
}

/// Bilinearly samples a scalar weight tile at local coordinates `(lx_f, ly_f)`.
pub fn sample_bilinear_scalar(tile: &[f32], tile_samples: u32, lx_f: f64, ly_f: f64) -> f64 {
    let max_idx = (tile_samples - 1) as f64;
    let lx_c = lx_f.clamp(0.0, max_idx);
    let ly_c = ly_f.clamp(0.0, max_idx);
    let ix = (libm::floor(lx_c) as usize).min((tile_samples - 2) as usize);
    let iy = (libm::floor(ly_c) as usize).min((tile_samples - 2) as usize);
    let u = (lx_c - (ix as f64)).clamp(0.0, 1.0);
    let v = (ly_c - (iy as f64)).clamp(0.0, 1.0);

    let ts = tile_samples as usize;
    let w00 = f64::from(tile[iy * ts + ix]);
    let w10 = f64::from(tile[iy * ts + ix + 1]);
    let w01 = f64::from(tile[(iy + 1) * ts + ix]);
    let w11 = f64::from(tile[(iy + 1) * ts + ix + 1]);

    (1.0 - u) * (1.0 - v) * w00 + u * (1.0 - v) * w10 + (1.0 - u) * v * w01 + u * v * w11
}

/// Resolves a world point `(wx, wy)` inside `terrain` to `(tx, ty, lx_f, ly_f)`.
/// Returns `None` if the point lies outside terrain bounds.
pub fn world_to_tile_local(
    terrain: &TerrainData,
    wx: f64,
    wy: f64,
) -> Option<(u32, u32, f64, f64)> {
    let [min_x, max_x, min_y, max_y] = terrain.bounds();
    if wx < min_x || wx > max_x || wy < min_y || wy > max_y {
        return None;
    }
    let gx_f = ((wx - min_x) / terrain.spacing_m).clamp(0.0, (terrain.total_samples - 1) as f64);
    let gy_f = ((wy - min_y) / terrain.spacing_m).clamp(0.0, (terrain.total_samples - 1) as f64);
    let tq = terrain.tile_quads() as f64;
    let tx = (libm::floor(gx_f / tq) as u32).min(terrain.tiles_per_side - 1);
    let ty = (libm::floor(gy_f / tq) as u32).min(terrain.tiles_per_side - 1);
    let lx_f = gx_f - (tx as f64) * tq;
    let ly_f = gy_f - (ty as f64) * tq;
    Some((tx, ty, lx_f, ly_f))
}

/// Smooth cosine falloff in `[0.0, 1.0]` for normalized distance `d / radius`.
#[inline]
pub fn brush_falloff(distance_m: f64, radius_m: f64) -> f64 {
    if distance_m >= radius_m {
        return 0.0;
    }
    let t = (distance_m / radius_m).clamp(0.0, 1.0);
    0.5 * (1.0 + libm::cos(PI * t))
}
