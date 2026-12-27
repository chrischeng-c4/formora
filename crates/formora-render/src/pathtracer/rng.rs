//! Stateless deterministic counter-based RNG for path tracing.
//!
//! Every random number is a pure function of `(seed, x, y, sample_idx, dimension)`, so output
//! is bit-identical regardless of thread count or scheduling order.

/// SplitMix64 mixing function (public domain, Sebastiano Vigna).
#[inline]
fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Deterministic per-pixel, per-sample random number stream.
#[derive(Debug, Clone, Copy)]
pub struct PathRng {
    base_state: u64,
    dim: u64,
}

impl PathRng {
    /// Construct a stream strictly determined by `(seed, x, y, sample_idx)`.
    #[inline]
    pub fn new(seed: u64, x: u32, y: u32, sample_idx: u32) -> Self {
        let h0 = mix64(seed ^ 0x9e37_79b9_7f4a_7c15);
        let xy = (u64::from(x) << 32) | u64::from(y);
        let h1 = mix64(h0 ^ xy.wrapping_mul(0xd6e8_feb8_6659_fd93));
        let base_state = mix64(h1 ^ u64::from(sample_idx).wrapping_mul(0xa076_1d64_78bd_642f));
        Self { base_state, dim: 0 }
    }

    /// Next raw 64-bit pseudorandom word.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let d = self.dim;
        self.dim = self.dim.wrapping_add(1);
        mix64(
            self.base_state
                .wrapping_add(d.wrapping_mul(0x9e37_79b9_7f4a_7c15)),
        )
    }

    /// Next uniform `f64` in `[0.0, 1.0)`.
    #[inline]
    pub fn next_f64(&mut self) -> f64 {
        // Use the upper 53 bits for an exact uniform dyadic rational in [0, 1).
        const INV_2_53: f64 = 1.0 / ((1u64 << 53) as f64);
        ((self.next_u64() >> 11) as f64) * INV_2_53
    }

    /// Next pair of uniform `f64` values in `[0.0, 1.0)^2`.
    #[inline]
    pub fn next_2d(&mut self) -> (f64, f64) {
        (self.next_f64(), self.next_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rng_is_stateless_and_in_unit_interval() {
        let mut a = PathRng::new(42, 7, 13, 5);
        let mut b = PathRng::new(42, 7, 13, 5);
        for _ in 0..64 {
            let va = a.next_f64();
            let vb = b.next_f64();
            assert_eq!(va.to_bits(), vb.to_bits());
            assert!((0.0..1.0).contains(&va));
        }
        let mut c = PathRng::new(42, 8, 13, 5);
        assert_ne!(PathRng::new(42, 7, 13, 5).next_u64(), c.next_u64());
    }
}
