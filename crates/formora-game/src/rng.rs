//! Deterministic PRNG derived strictly from an explicit seed and stream ID.
//! Uses SplitMix64 (public domain / standard mixing constants) and FNV-1a stream hashing.

const FNV_OFFSET: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;

/// Stable 64-bit hash of a stream identifier (FNV-1a).
pub fn stream_hash(stream_id: &str) -> u64 {
    let mut hash = FNV_OFFSET;
    for byte in stream_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Deterministic SplitMix64 pseudo-random number generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    /// Creates a generator seeded from `seed` and an explicit `stream_id`.
    pub fn from_stream(seed: u64, stream_id: &str) -> Self {
        Self::new(seed ^ stream_hash(stream_id))
    }

    /// Creates a generator seeded for a specific entity stream and tick.
    pub fn for_tick(seed: u64, stream_id: &str, entity_id: &str, tick: u64) -> Self {
        let mixed = seed
            ^ stream_hash(stream_id).rotate_left(17)
            ^ stream_hash(entity_id).rotate_left(33)
            ^ tick.wrapping_mul(0x9e3779b97f4a7c15);
        Self::new(mixed)
    }

    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Returns the next uniformly distributed `u64`.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }

    /// Returns a value in `[0.0, 1.0)`.
    pub fn next_unit_f64(&mut self) -> f64 {
        // Use the top 53 bits for exact IEEE 754 f64 mantissa spacing.
        ((self.next_u64() >> 11) as f64) * (1.0 / ((1_u64 << 53) as f64))
    }

    /// Returns a value in `[min, max]` (when `min <= max`).
    pub fn next_range_f64(&mut self, min: f64, max: f64) -> f64 {
        let t = self.next_unit_f64();
        let value = min + (max - min) * t;
        if value == 0.0 { 0.0 } else { value }
    }
}
