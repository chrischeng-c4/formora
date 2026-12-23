//! Portable procedural surface fields and local emitter profiles.

/// Maximum supported side length of a packed weathering texture.
pub const MAX_PATINA_SIZE: u32 = 4096;

/// Make a repeatable, periodic RGBA8 texture for linear sampling.
///
/// Red: broad irregular deposits. Green: chips and rust islands.
/// Blue: small pits and grain. Alpha: elongated vertical runoff.
/// All channels contain independent scalar weights, not color or opacity.
pub fn patina_map(size: u32, seed: u32) -> Result<Vec<u8>, String> {
    if !(1..=MAX_PATINA_SIZE).contains(&size) {
        return Err(format!("patina size must be 1..={MAX_PATINA_SIZE}"));
    }
    let side = size as usize;
    let mut pixels = vec![0; side * side * 4];
    // The lattice wraps in both axes. More cells across than down produce
    // runoff streaks; finer square lattices give isotropic surface grain.
    let fields = [
        [(5, 5, 0.65), (11, 11, 0.25), (23, 23, 0.10)],
        [(23, 23, 0.58), (49, 49, 0.29), (97, 97, 0.13)],
        [(111, 111, 0.60), (217, 217, 0.27), (397, 397, 0.13)],
        [(47, 4, 0.65), (101, 13, 0.25), (61, 29, 0.10)],
    ];
    let mut field = vec![0.0; side * side];
    for (channel, bands) in fields.into_iter().enumerate() {
        field.fill(0.0);
        for (band, (width, height, weight)) in bands.into_iter().enumerate() {
            let key = seed.wrapping_add(((channel * 3 + band) as u32 + 1).wrapping_mul(0x9e3779b9));
            add_band(&mut field, side, width, height, key, weight);
        }
        for (pixel, value) in pixels.chunks_exact_mut(4).zip(&field) {
            // Mild contrast expansion restores variation lost to interpolation
            // and octave blending. Clamp at encoding rather than wrapping.
            pixel[channel] = ((0.5 + (value - 0.5) * 1.65).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }
    Ok(pixels)
}

#[derive(Clone, Copy)]
struct Sample {
    first: usize,
    second: usize,
    blend: f32,
}

fn samples(side: usize, cells: usize) -> Vec<Sample> {
    (0..side)
        .map(|index| {
            // Sample texel centers. Repeating filter taps straddle the same
            // lattice interval on either side of the texture's boundary.
            let position = (index as f32 + 0.5) * cells as f32 / side as f32;
            let first = position as usize % cells;
            let t = position.fract();
            Sample {
                first,
                second: (first + 1) % cells,
                blend: t * t * (3.0 - 2.0 * t),
            }
        })
        .collect()
}

fn hash(mut value: u32) -> u32 {
    value ^= value >> 16;
    value = value.wrapping_mul(0x7feb352d);
    value ^= value >> 15;
    value = value.wrapping_mul(0x846ca68b);
    value ^ (value >> 16)
}

fn add_band(field: &mut [f32], side: usize, width: usize, height: usize, seed: u32, weight: f32) {
    let grid: Vec<f32> = (0..width * height)
        .map(|i| (hash(seed ^ i as u32) >> 8) as f32 / 16_777_215.0)
        .collect();
    let columns = samples(side, width);
    let rows = samples(side, height);
    // Interpolate the lattice in Y once per column of each row.
    let mut row = vec![0.0; width];
    for (output, y) in field.chunks_exact_mut(side).zip(rows) {
        let top = &grid[y.first * width..][..width];
        let bottom = &grid[y.second * width..][..width];
        for ((value, a), b) in row.iter_mut().zip(top).zip(bottom) {
            *value = a + (b - a) * y.blend;
        }
        for (value, x) in output.iter_mut().zip(&columns) {
            let a = row[x.first];
            let b = row[x.second];
            *value += (a + (b - a) * x.blend) * weight;
        }
    }
}

/// Stable shader selector. The shader receives this as a floating-point code.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Emitter {
    Point = 0,
    Down = 1,
    AgingDown = 2,
    Lantern = 3,
    TubeX = 4,
    TubeZ = 5,
    PanelX = 6,
    PanelZ = 7,
    Shelf = 8,
}

impl Emitter {
    pub fn code(self) -> f32 {
        self as u8 as f32
    }
}

fn smooth(lo: f32, hi: f32, x: f32) -> f32 {
    let t = ((x - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// CPU reference for the shader's local power profile. Displacement is light
/// position minus fragment position in metres. Clock is elapsed seconds.
/// The positive radius bounds the influence. Light RGB and surface response
/// remain the caller's responsibility. The aging oscillator reduces elapsed
/// time to a repeating 256-second period, with each trigonometric phase
/// reduced to one turn.
pub fn emitter_power(kind: Emitter, d: [f32; 3], radius: f32, clock: f32) -> f32 {
    let [x, y, z] = d;
    let ds = x * x + y * y + z * z;
    let r2 = radius * radius;
    if !ds.is_finite()
        || !r2.is_finite()
        || radius <= 0.0
        || r2 == 0.0
        || ds >= r2
        || !clock.is_finite()
    {
        return 0.0;
    }
    let fade = 1.0 - ds / r2;
    let down = smooth(-0.24, 0.6, y);
    let mut distance = ds;
    let spread = match kind {
        Emitter::Point | Emitter::Lantern => 1.0,
        Emitter::Down => down,
        Emitter::AgingDown => {
            let period = clock / 256.0;
            let phase = period - period.floor();
            let wave = phase * 46.0;
            let overtone = phase * 82.0;
            down * (0.88
                + 0.08 * ((wave - wave.floor()) * std::f32::consts::TAU).sin()
                + 0.04 * ((overtone - overtone.floor()) * std::f32::consts::TAU).cos())
        }
        Emitter::TubeX | Emitter::TubeZ => {
            let axis = if kind == Emitter::TubeX { x } else { z };
            distance -= 0.55 * axis * axis;
            0.18 + 0.82 * down
        }
        Emitter::PanelX | Emitter::PanelZ => {
            let axis = if kind == Emitter::PanelX { x } else { z };
            distance -= 0.25 * (ds - axis * axis);
            0.12 + 0.88 * axis.abs() / (ds + 0.04).sqrt()
        }
        Emitter::Shelf => {
            distance -= 0.55 * z * z;
            0.08 + 0.92 * smooth(-0.24, 0.60, 0.8 * y - 0.6 * x)
        }
    };
    fade * fade * spread / (distance + 0.26)
}

/// WGSL counterpart of [emitter_power]. Supply finite arguments and a valid
/// emitter code. Insert the function into a shader module before use.
pub const EMITTER_WGSL: &str = r#"
fn fm_power(kind: f32, d: vec3f, radius: f32, clock: f32) -> f32 {
    let ds = dot(d, d);
    let r2 = radius * radius;
    let finite_max = bitcast<f32>(0x7f7fffffu);
    if !(radius > 0.0 && r2 > 0.0 && r2 <= finite_max && ds < r2 && abs(clock) <= finite_max) {
        return 0.0;
    }
    let fade = 1.0 - ds / r2;
    let down = smoothstep(-0.24, 0.6, d.y);
    var distance = ds;
    var spread = 1.0;
    switch u32(kind) {
        case 1u: { spread = down; }
        case 2u: {
            let phase = fract(clock / 256.0);
            let wave = fract(phase * 46.0);
            let overtone = fract(phase * 82.0);
            spread = down * (0.88 + 0.08 * sin(wave * 6.283185307179586) + 0.04 * cos(overtone * 6.283185307179586));
        }
        case 4u, 5u: {
            let axis = select(d.z, d.x, kind == 4.0);
            distance -= 0.55 * axis * axis;
            spread = 0.18 + 0.82 * down;
        }
        case 6u, 7u: {
            let axis = select(d.z, d.x, kind == 6.0);
            distance -= 0.25 * (ds - axis * axis);
            spread = 0.12 + 0.88 * abs(axis) / sqrt(ds + 0.04);
        }
        case 8u: {
            distance -= 0.55 * d.z * d.z;
            spread = 0.08 + 0.92 * smoothstep(-0.24, 0.60, 0.8 * d.y - 0.6 * d.x);
        }
        default: {}
    }
    return fade * fade * spread / (distance + 0.26);
}
"#;
