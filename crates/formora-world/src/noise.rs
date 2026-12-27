//! Deterministic 2D gradient fBm noise evaluated from world coordinates using integer hashing
//! and `libm` so tiles share bit-identical boundaries across runs and platforms.
use core::f64::consts::TAU;

/// Default base frequency in cycles per meter.
pub const DEFAULT_FREQUENCY: f64 = 0.002;
/// Default number of fBm octaves.
pub const DEFAULT_OCTAVES: u32 = 6;
/// Maximum permitted number of fBm octaves.
pub const MAX_OCTAVES: u32 = 16;

const LACUNARITY: f64 = 2.0;
const PERSISTENCE: f64 = 0.5;

/// Deterministic SplitMix64 mixer.
#[inline]
pub fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn hash_lattice(ix: i64, iy: i64, seed: u64) -> u64 {
    let hx = splitmix64((ix as u64).wrapping_add(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)));
    splitmix64((iy as u64) ^ hx.rotate_left(17))
}

#[inline]
fn fade(t: f64) -> f64 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// Evaluates the dot product between a deterministic unit gradient at `(ix, iy)` and `(dx, dy)`.
#[inline]
fn grad_dot(ix: i64, iy: i64, dx: f64, dy: f64, seed: u64) -> f64 {
    let h = hash_lattice(ix, iy, seed);
    let angle = ((h >> 11) as f64) * (1.0 / ((1_u64 << 53) as f64)) * TAU;
    let gx = libm::cos(angle);
    let gy = libm::sin(angle);
    gx * dx + gy * dy
}

/// Single-octave 2D gradient noise in approximately `[-1.0, 1.0]`.
pub fn gradient_noise_2d(x: f64, y: f64, seed: u64) -> f64 {
    let fx = libm::floor(x);
    let fy = libm::floor(y);
    let ix = fx as i64;
    let iy = fy as i64;
    let dx = x - fx;
    let dy = y - fy;
    let u = fade(dx);
    let v = fade(dy);

    let n00 = grad_dot(ix, iy, dx, dy, seed);
    let n10 = grad_dot(ix.wrapping_add(1), iy, dx - 1.0, dy, seed);
    let n01 = grad_dot(ix, iy.wrapping_add(1), dx, dy - 1.0, seed);
    let n11 = grad_dot(
        ix.wrapping_add(1),
        iy.wrapping_add(1),
        dx - 1.0,
        dy - 1.0,
        seed,
    );

    lerp(lerp(n00, n10, u), lerp(n01, n11, u), v)
}

/// Evaluates normalized multi-octave 2D fBm noise at world coordinates `(wx, wy)` in meters.
pub fn fbm_2d(wx: f64, wy: f64, frequency: f64, octaves: u32, amplitude_m: f64, seed: u64) -> f64 {
    let mut sum = 0.0_f64;
    let mut norm = 0.0_f64;
    let mut freq = frequency;
    let mut amp = 1.0_f64;
    for octave in 0..octaves {
        let octave_seed =
            splitmix64(seed.wrapping_add(u64::from(octave).wrapping_mul(0x517c_c1b7_2722_0a95)));
        sum += gradient_noise_2d(wx * freq, wy * freq, octave_seed) * amp;
        norm += amp;
        freq *= LACUNARITY;
        amp *= PERSISTENCE;
    }
    if norm > 0.0 {
        (sum / norm) * amplitude_m
    } else {
        0.0
    }
}

/// Simple deterministic PRNG based on SplitMix64.
#[derive(Debug, Clone)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        splitmix64(self.state)
    }

    /// Uniform `f64` in `[0.0, 1.0)`.
    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1_u64 << 53) as f64))
    }
}
