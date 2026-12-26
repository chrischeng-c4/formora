//! Deterministic PRNG and 3D gradient noise (fBM) using `libm` and explicit seeds.

/// Deterministic SplitMix64 mixing function.
#[inline]
pub fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Maps `(seed, id, index, channel)` to a uniform `f64` in `[0.0, 1.0)`.
#[inline]
pub fn random_unit_f64(seed: u64, id: u64, index: u64, channel: u64) -> f64 {
    let mut h = splitmix64(seed);
    h = splitmix64(h ^ id.wrapping_mul(0xd6e8_feb8_6659_fd93));
    h = splitmix64(h ^ index.wrapping_mul(0xa24b_aed4_963e_e407));
    h = splitmix64(h ^ channel.wrapping_mul(0x9fb2_1c65_1e98_df25));
    // Upper 53 bits for exact uniform IEEE-754 f64 in [0, 1).
    (h >> 11) as f64 * (1.0 / ((1_u64 << 53) as f64))
}

#[inline]
fn hash_grid(ix: i64, iy: i64, iz: i64, seed: u64) -> u64 {
    let mut h = splitmix64(seed);
    h = splitmix64(h ^ (ix as u64).wrapping_mul(0x9e37_79b1_85eb_ca87));
    h = splitmix64(h ^ (iy as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f));
    h = splitmix64(h ^ (iz as u64).wrapping_mul(0x1656_67b1_9e37_79f9));
    h
}

/// 12 canonical edge gradients of a cube (standard gradient noise lattice).
const GRADIENTS: [[f64; 3]; 12] = [
    [1.0, 1.0, 0.0],
    [-1.0, 1.0, 0.0],
    [1.0, -1.0, 0.0],
    [-1.0, -1.0, 0.0],
    [1.0, 0.0, 1.0],
    [-1.0, 0.0, 1.0],
    [1.0, 0.0, -1.0],
    [-1.0, 0.0, -1.0],
    [0.0, 1.0, 1.0],
    [0.0, -1.0, 1.0],
    [0.0, 1.0, -1.0],
    [0.0, -1.0, -1.0],
];

#[inline]
fn fade(t: f64) -> f64 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

#[inline]
fn grad_dot(ix: i64, iy: i64, iz: i64, dx: f64, dy: f64, dz: f64, seed: u64) -> f64 {
    let idx = (hash_grid(ix, iy, iz, seed) % 12) as usize;
    let g = GRADIENTS[idx];
    g[0] * dx + g[1] * dy + g[2] * dz
}

/// Single-octave deterministic 3D gradient noise normalized approximately to `[0.0, 1.0]`.
pub fn gradient_noise_3d(p: [f64; 3], seed: u64) -> f64 {
    if !p.iter().all(|c| c.is_finite()) {
        return 0.5;
    }
    let fx = libm::floor(p[0]);
    let fy = libm::floor(p[1]);
    let fz = libm::floor(p[2]);
    let ix = fx as i64;
    let iy = fy as i64;
    let iz = fz as i64;
    let ix1 = ix.wrapping_add(1);
    let iy1 = iy.wrapping_add(1);
    let iz1 = iz.wrapping_add(1);
    let x = p[0] - fx;
    let y = p[1] - fy;
    let z = p[2] - fz;
    let u = fade(x);
    let v = fade(y);
    let w = fade(z);

    let n000 = grad_dot(ix, iy, iz, x, y, z, seed);
    let n100 = grad_dot(ix1, iy, iz, x - 1.0, y, z, seed);
    let n010 = grad_dot(ix, iy1, iz, x, y - 1.0, z, seed);
    let n110 = grad_dot(ix1, iy1, iz, x - 1.0, y - 1.0, z, seed);
    let n001 = grad_dot(ix, iy, iz1, x, y, z - 1.0, seed);
    let n101 = grad_dot(ix1, iy, iz1, x - 1.0, y, z - 1.0, seed);
    let n011 = grad_dot(ix, iy1, iz1, x, y - 1.0, z - 1.0, seed);
    let n111 = grad_dot(ix1, iy1, iz1, x - 1.0, y - 1.0, z - 1.0, seed);

    let nx00 = lerp(n000, n100, u);
    let nx10 = lerp(n010, n110, u);
    let nx01 = lerp(n001, n101, u);
    let nx11 = lerp(n011, n111, u);
    let nxy0 = lerp(nx00, nx10, v);
    let nxy1 = lerp(nx01, nx11, v);
    let raw = lerp(nxy0, nxy1, w);
    let val = 0.5 + 0.5 * raw;
    if val.is_finite() {
        val.clamp(0.0, 1.0)
    } else {
        0.5
    }
}

/// Multi-octave deterministic fBM 3D gradient noise in `[0.0, 1.0]`.
pub fn fbm_noise_3d(p: [f64; 3], scale: f64, detail: u32, seed: u64) -> f64 {
    if !p.iter().all(|c| c.is_finite()) {
        return 0.5;
    }
    let octaves = detail.clamp(1, 16);
    let mut freq = if scale.is_finite() { scale } else { 1.0 };
    let mut amp = 1.0;
    let mut sum = 0.0;
    let mut norm = 0.0;
    for oct in 0..octaves {
        if !freq.is_finite() {
            break;
        }
        let sp = [p[0] * freq, p[1] * freq, p[2] * freq];
        if !sp.iter().all(|c| c.is_finite()) {
            break;
        }
        let oct_seed = splitmix64(seed ^ u64::from(oct).wrapping_mul(0x517c_c1b7_2722_0a95));
        sum += amp * gradient_noise_3d(sp, oct_seed);
        norm += amp;
        freq *= 2.0;
        amp *= 0.5;
    }
    if norm > 0.0 {
        let out = sum / norm;
        if out.is_finite() {
            out.clamp(0.0, 1.0)
        } else {
            0.5
        }
    } else {
        0.5
    }
}
