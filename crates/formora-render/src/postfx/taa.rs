//! Stateless Halton (2, 3) sub-pixel jitter and TAA accumulation.

/// Compute the 1-based radical inverse of `index` in the given `base`.
pub fn halton(index: u32, base: u32) -> f64 {
    let mut f = 1.0_f64;
    let mut r = 0.0_f64;
    let mut i = index;
    let base_f = f64::from(base);
    while i > 0 {
        f /= base_f;
        r += f * f64::from(i % base);
        i /= base;
    }
    r
}

/// Deterministic sub-pixel jitter offset in `(-0.5, 0.5)` pixels for sample index `sample_idx`.
/// Uses Halton `(2, 3)` shifted by `+1` so index `0` is `(0.0, -1/6)` rather than `(0, 0)`.
pub fn halton_jitter(sample_idx: u32) -> (f64, f64) {
    let i = sample_idx.saturating_add(1);
    (halton(i, 2) - 0.5, halton(i, 3) - 0.5)
}

/// Accumulate equally weighted linear HDR sample buffers into one frame.
/// Samples with mismatched lengths are skipped defensively to avoid panicking.
pub fn accumulate_taa(samples: &[Vec<[f32; 4]>]) -> Vec<[f32; 4]> {
    let Some(first) = samples.first() else {
        return Vec::new();
    };
    let len = first.len();
    let valid_count = samples.iter().filter(|s| s.len() == len).count();
    if valid_count == 0 {
        return Vec::new();
    }
    let inv_n = 1.0_f64 / valid_count as f64;
    let mut out = vec![[0.0_f32; 4]; len];
    for (px_idx, dst) in out.iter_mut().enumerate() {
        let mut r = 0.0_f64;
        let mut g = 0.0_f64;
        let mut b = 0.0_f64;
        let mut a = 0.0_f64;
        for sample in samples {
            if let Some(p) = sample.get(px_idx) {
                if sample.len() == len {
                    r += f64::from(p[0]);
                    g += f64::from(p[1]);
                    b += f64::from(p[2]);
                    a += f64::from(p[3]);
                }
            }
        }
        *dst = [
            (r * inv_n) as f32,
            (g * inv_n) as f32,
            (b * inv_n) as f32,
            (a * inv_n) as f32,
        ];
    }
    out
}
