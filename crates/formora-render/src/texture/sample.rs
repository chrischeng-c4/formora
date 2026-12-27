//! Deterministic UV sampling with bottom-left UV origin, wrap modes, filtering, and UDIM routing.
use super::{FloatImage, MipChain};
use formora_core::texture::{TextureFilter, TextureWrap, UDIM_BASE, udim_tile_for_uv};
use std::collections::BTreeMap;

/// Wrap a single UV coordinate according to `wrap`.
#[inline]
pub fn wrap_coord(t: f64, wrap: TextureWrap) -> f64 {
    match wrap {
        TextureWrap::Repeat => {
            let f = t - libm::floor(t);
            if f >= 1.0 { 0.0 } else { f }
        }
        TextureWrap::Clamp => t.clamp(0.0, 1.0),
        TextureWrap::Mirror => {
            let m = libm::fmod(t, 2.0);
            let p = if m < 0.0 { m + 2.0 } else { m };
            if p > 1.0 { 2.0 - p } else { p }
        }
    }
}

/// Sample a single `FloatImage` level at wrapped UV coordinates (`v = 0` at bottom row).
pub fn sample_level(
    img: &FloatImage,
    uv: [f64; 2],
    filter: TextureFilter,
    wrap: TextureWrap,
) -> [f64; 4] {
    let u = wrap_coord(uv[0], wrap);
    let v = wrap_coord(uv[1], wrap);
    let w = f64::from(img.width);
    let h = f64::from(img.height);
    // Bottom-left UV origin: v = 0 maps to bottom row (y = h - 1), v = 1 maps to top row (y = 0).
    let v_top = 1.0 - v;

    match filter {
        TextureFilter::Nearest => {
            let ix = (libm::floor(u * w) as i64).clamp(0, i64::from(img.width) - 1) as u32;
            let iy = (libm::floor(v_top * h) as i64).clamp(0, i64::from(img.height) - 1) as u32;
            let p = img.get_pixel(ix, iy);
            [
                f64::from(p[0]),
                f64::from(p[1]),
                f64::from(p[2]),
                f64::from(p[3]),
            ]
        }
        TextureFilter::Linear | TextureFilter::Trilinear => {
            let fx = u * w - 0.5;
            let fy = v_top * h - 0.5;
            let x0 = libm::floor(fx) as i64;
            let y0 = libm::floor(fy) as i64;
            let tx = fx - libm::floor(fx);
            let ty = fy - libm::floor(fy);

            let wrap_idx = |idx: i64, size: u32| -> u32 {
                let s = i64::from(size);
                match wrap {
                    TextureWrap::Repeat => idx.rem_euclid(s) as u32,
                    TextureWrap::Clamp => idx.clamp(0, s - 1) as u32,
                    TextureWrap::Mirror => {
                        let period = 2 * s;
                        let m = idx.rem_euclid(period);
                        if m >= s {
                            (period - 1 - m) as u32
                        } else {
                            m as u32
                        }
                    }
                }
            };

            let ix0 = wrap_idx(x0, img.width);
            let ix1 = wrap_idx(x0 + 1, img.width);
            let iy0 = wrap_idx(y0, img.height);
            let iy1 = wrap_idx(y0 + 1, img.height);

            let p00 = img.get_pixel(ix0, iy0);
            let p10 = img.get_pixel(ix1, iy0);
            let p01 = img.get_pixel(ix0, iy1);
            let p11 = img.get_pixel(ix1, iy1);

            let mut out = [0.0_f64; 4];
            for c in 0..4 {
                let top = f64::from(p00[c]) * (1.0 - tx) + f64::from(p10[c]) * tx;
                let bot = f64::from(p01[c]) * (1.0 - tx) + f64::from(p11[c]) * tx;
                out[c] = top * (1.0 - ty) + bot * ty;
            }
            out
        }
    }
}

/// Sample a `MipChain` at explicit mip level or continuous `lod` (trilinear).
pub fn sample_mip_chain(
    chain: &MipChain,
    uv: [f64; 2],
    mip: u32,
    lod: Option<f64>,
    filter: TextureFilter,
    wrap: TextureWrap,
) -> [f64; 4] {
    let max_level = chain.levels.len().saturating_sub(1);
    if max_level == 0 {
        return sample_level(&chain.levels[0], uv, filter, wrap);
    }

    if let Some(lod_val) = lod.filter(|v| v.is_finite()) {
        if filter == TextureFilter::Trilinear {
            let clamped = lod_val.clamp(0.0, max_level as f64);
            let l0 = libm::floor(clamped) as usize;
            let l1 = (l0 + 1).min(max_level);
            let frac = clamped - (l0 as f64);
            let s0 = sample_level(&chain.levels[l0], uv, TextureFilter::Linear, wrap);
            let s1 = sample_level(&chain.levels[l1], uv, TextureFilter::Linear, wrap);
            return [
                s0[0] * (1.0 - frac) + s1[0] * frac,
                s0[1] * (1.0 - frac) + s1[1] * frac,
                s0[2] * (1.0 - frac) + s1[2] * frac,
                s0[3] * (1.0 - frac) + s1[3] * frac,
            ];
        }
    }

    let level = (mip as usize).min(max_level);
    sample_level(&chain.levels[level], uv, filter, wrap)
}

/// Sample a single-tile or UDIM texture tile map, returning `(selected_udim_tile, rgba)`.
pub fn sample_udim(
    tiles: &BTreeMap<u32, MipChain>,
    uv: [f64; 2],
    mip: u32,
    lod: Option<f64>,
    filter: TextureFilter,
    wrap: TextureWrap,
) -> (Option<u32>, [f64; 4]) {
    if tiles.len() > 1 {
        if let Some(tile_id) = udim_tile_for_uv(uv[0], uv[1]) {
            if let Some(chain) = tiles.get(&tile_id) {
                let local_uv = [uv[0] - libm::floor(uv[0]), uv[1] - libm::floor(uv[1])];
                let rgba = sample_mip_chain(chain, local_uv, mip, lod, filter, wrap);
                return (Some(tile_id), rgba);
            }
        }
    }
    let fallback_id = tiles.keys().next().copied().unwrap_or(UDIM_BASE);
    let Some(chain) = tiles.get(&fallback_id) else {
        return (None, [0.0, 0.0, 0.0, 1.0]);
    };
    let tile_report = if tiles.len() > 1 {
        Some(fallback_id)
    } else {
        None
    };
    (
        tile_report,
        sample_mip_chain(chain, uv, mip, lod, filter, wrap),
    )
}
