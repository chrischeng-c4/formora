//! Deterministic procedural texture generators shared identically with WGSL (`mg_proc_*`).
//!
//! Uses integer hashing and `libm` math so CPU evaluation and generated WGSL match
//! within `<= 2/255` across arbitrary UVs and platforms.
use formora_core::error::{Code, Error};
use formora_core::texture::{ProceduralKind, ProceduralSpec, check_texture_dimensions};

/// Deterministic 32-bit integer hash matching WGSL `mg_hash2u`.
#[inline]
pub fn hash2u(ix: i32, iy: i32, seed: u32) -> f64 {
    let mut h = (ix as u32)
        .wrapping_mul(374_761_393)
        .wrapping_add((iy as u32).wrapping_mul(668_265_263))
        .wrapping_add(seed.wrapping_mul(2_246_822_519));
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    h ^= h >> 16;
    f64::from(h & 0x00ff_ffff) / 16_777_215.0
}

#[inline]
fn smoothstep(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

/// 2D value noise in `[0, 1]`. Matches WGSL `mg_noise2`.
pub fn noise2(uv: [f64; 2], scale: f64, seed: u64) -> f64 {
    if !uv[0].is_finite() || !uv[1].is_finite() || !scale.is_finite() {
        return 0.0;
    }
    let s = (seed & 0xffff_ffff) as u32;
    let px = uv[0] * scale;
    let py = uv[1] * scale;
    if !px.is_finite() || !py.is_finite() {
        return 0.0;
    }
    let ix = libm::floor(px) as i32;
    let iy = libm::floor(py) as i32;
    let fx = smoothstep(px - libm::floor(px));
    let fy = smoothstep(py - libm::floor(py));

    let ix1 = ix.wrapping_add(1);
    let iy1 = iy.wrapping_add(1);
    let a = hash2u(ix, iy, s);
    let b = hash2u(ix1, iy, s);
    let c = hash2u(ix, iy1, s);
    let d = hash2u(ix1, iy1, s);

    let ab = a + (b - a) * fx;
    let cd = c + (d - c) * fx;
    ab + (cd - ab) * fy
}

/// Fractal Brownian motion in `[0, 1]`. Matches WGSL `mg_fbm2`.
pub fn fbm2(uv: [f64; 2], scale: f64, octaves: u32, lacunarity: f64, gain: f64, seed: u64) -> f64 {
    let oct = octaves.clamp(1, 16);
    let mut sum = 0.0_f64;
    let mut amp = 0.5_f64;
    let mut norm = 0.0_f64;
    let mut freq = 1.0_f64;
    for i in 0..oct {
        let n = noise2(
            [uv[0] * freq, uv[1] * freq],
            scale,
            seed.wrapping_add(u64::from(i) * 1013),
        );
        sum += amp * n;
        norm += amp;
        freq *= lacunarity;
        amp *= gain;
    }
    if norm > 1e-12 {
        (sum / norm).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// 2D Voronoi cellular distance (F1) in `[0, 1]`. Matches WGSL `mg_voronoi2`.
pub fn voronoi2(uv: [f64; 2], scale: f64, seed: u64) -> f64 {
    if !uv[0].is_finite() || !uv[1].is_finite() || !scale.is_finite() {
        return 0.0;
    }
    let s = (seed & 0xffff_ffff) as u32;
    let px = uv[0] * scale;
    let py = uv[1] * scale;
    if !px.is_finite() || !py.is_finite() {
        return 0.0;
    }
    let ix = libm::floor(px) as i32;
    let iy = libm::floor(py) as i32;
    let fx = px - libm::floor(px);
    let fy = py - libm::floor(py);

    let mut min_d = 10.0_f64;
    for oy in -1..=1 {
        for ox in -1..=1 {
            let hx = ix.wrapping_add(ox);
            let hy = iy.wrapping_add(oy);
            let rx = hash2u(hx, hy, s);
            let ry = hash2u(hx, hy, s.wrapping_add(13_371));
            let dx = f64::from(ox) + rx - fx;
            let dy = f64::from(oy) + ry - fy;
            let d = libm::sqrt(dx * dx + dy * dy);
            if d < min_d {
                min_d = d;
            }
        }
    }
    min_d.clamp(0.0, 1.0)
}

/// 2D checkerboard mask in `{0.0, 1.0}`. Matches WGSL `mg_checker2`.
///
/// For `scale = 4` on a `512x512` image, `[0, 1)^2` is partitioned into a `4x4` grid
/// of `128x128` cells, producing exactly `131_072` white and `131_072` black pixels.
pub fn checker2(uv: [f64; 2], scale: f64) -> f64 {
    if !uv[0].is_finite() || !uv[1].is_finite() || !scale.is_finite() {
        return 0.0;
    }
    let px = uv[0] * scale;
    let py = uv[1] * scale;
    if !px.is_finite() || !py.is_finite() {
        return 0.0;
    }
    let cx = libm::floor(px) as i64;
    let cy = libm::floor(py) as i64;
    if cx.wrapping_add(cy).rem_euclid(2) == 0 {
        0.0
    } else {
        1.0
    }
}

/// Horizontal linear gradient in `[0, 1]`. Matches WGSL `mg_gradient2`.
pub fn gradient2(uv: [f64; 2], scale: f64) -> f64 {
    if !uv[0].is_finite() || !scale.is_finite() {
        return 0.0;
    }
    let t = uv[0] * scale;
    if !t.is_finite() {
        return 0.0;
    }
    (t - libm::floor(t)).clamp(0.0, 1.0)
}

/// Evaluate a procedural node specification at `uv` returning linear RGBA.
#[allow(clippy::too_many_arguments)]
pub fn eval_procedural(
    kind: ProceduralKind,
    uv: [f64; 2],
    scale: f64,
    octaves: u32,
    lacunarity: f64,
    gain: f64,
    seed: u64,
    color_a: [f64; 4],
    color_b: [f64; 4],
) -> [f64; 4] {
    match kind {
        ProceduralKind::Noise => {
            let v = noise2(uv, scale, seed);
            [v, v, v, 1.0]
        }
        ProceduralKind::Fbm => {
            let v = fbm2(uv, scale, octaves, lacunarity, gain, seed);
            [v, v, v, 1.0]
        }
        ProceduralKind::Voronoi => {
            let v = voronoi2(uv, scale, seed);
            [v, v, v, 1.0]
        }
        ProceduralKind::Checker => {
            let t = checker2(uv, scale);
            [
                color_a[0] + (color_b[0] - color_a[0]) * t,
                color_a[1] + (color_b[1] - color_a[1]) * t,
                color_a[2] + (color_b[2] - color_a[2]) * t,
                color_a[3] + (color_b[3] - color_a[3]) * t,
            ]
        }
        ProceduralKind::Gradient => {
            let t = gradient2(uv, scale);
            [
                color_a[0] + (color_b[0] - color_a[0]) * t,
                color_a[1] + (color_b[1] - color_a[1]) * t,
                color_a[2] + (color_b[2] - color_a[2]) * t,
                color_a[3] + (color_b[3] - color_a[3]) * t,
            ]
        }
    }
}

/// Generates an 8-bit RGBA PNG buffer from a validated `ProceduralSpec`.
pub fn generate_rgba8_png(spec: &ProceduralSpec) -> Result<Vec<u8>, Error> {
    let [w, h] = spec.size;
    // Match the 16 bpp decoded linear RGBA f32 budget enforced by `codecs` and `FloatImage`.
    check_texture_dimensions(w, h, 16, "/size")?;
    if !spec.color_a.iter().all(|c| c.is_finite()) {
        return Err(Error::new(
            Code::TextureInvalidValue,
            "/color_a",
            "color_a components must be finite",
        ));
    }
    if !spec.color_b.iter().all(|c| c.is_finite()) {
        return Err(Error::new(
            Code::TextureInvalidValue,
            "/color_b",
            "color_b components must be finite",
        ));
    }
    if !spec.scale.is_finite() || spec.scale <= 0.0 {
        return Err(Error::new(
            Code::TextureInvalidValue,
            "/scale",
            "scale must be finite and > 0",
        ));
    }
    if !(1..=16).contains(&spec.octaves) {
        return Err(Error::new(
            Code::TextureInvalidValue,
            "/octaves",
            "octaves must be in 1..=16",
        ));
    }
    if !spec.lacunarity.is_finite() || spec.lacunarity <= 0.0 {
        return Err(Error::new(
            Code::TextureInvalidValue,
            "/lacunarity",
            "lacunarity must be finite and > 0",
        ));
    }
    if !spec.gain.is_finite() || !(0.0..=1.0).contains(&spec.gain) {
        return Err(Error::new(
            Code::TextureInvalidValue,
            "/gain",
            "gain must be finite and in 0.0..=1.0",
        ));
    }

    let mut pixels = vec![0u8; (w as usize) * (h as usize) * 4];
    let wf = f64::from(w);
    let hf = f64::from(h);
    for y in 0..h {
        // Bottom-left UV origin: image row 0 is top (v -> 1), row h-1 is bottom (v -> 0).
        let v = (f64::from(h - 1 - y) + 0.5) / hf;
        for x in 0..w {
            let u = (f64::from(x) + 0.5) / wf;
            let rgba = eval_procedural(
                spec.kind,
                [u, v],
                spec.scale,
                spec.octaves,
                spec.lacunarity,
                spec.gain,
                spec.seed,
                spec.color_a,
                spec.color_b,
            );
            let dst = ((y as usize) * (w as usize) + (x as usize)) * 4;
            pixels[dst] = libm::round(rgba[0].clamp(0.0, 1.0) * 255.0) as u8;
            pixels[dst + 1] = libm::round(rgba[1].clamp(0.0, 1.0) * 255.0) as u8;
            pixels[dst + 2] = libm::round(rgba[2].clamp(0.0, 1.0) * 255.0) as u8;
            pixels[dst + 3] = libm::round(rgba[3].clamp(0.0, 1.0) * 255.0) as u8;
        }
    }

    super::encode_rgba8_png(w, h, &pixels)
}
