//! Displace modifier: constant, vertex attribute, and deterministic seeded 3D noise.
use super::solidify::vertex_normals;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{AttributeType, Domain, Mesh, Value as Attr};
use formora_core::modifier::{DisplaceDirection, DisplaceMode, DisplaceParams};
use formora_core::operation::Result;
use glam::DVec3;

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn lattice_hash(ix: i64, iy: i64, iz: i64, seed: u64) -> f64 {
    let mut h = seed;
    h = splitmix64(h ^ (ix as u64));
    h = splitmix64(h ^ (iy as u64).rotate_left(21));
    h = splitmix64(h ^ (iz as u64).rotate_left(42));
    // Map upper 53 bits to [0.0, 1.0].
    (h >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
}

fn fade(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// Deterministic 3D smooth value noise in `[0.0, 1.0]`.
fn value_noise_3d(x: f64, y: f64, z: f64, seed: u64) -> f64 {
    if !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return 0.5;
    }
    let fx = libm::floor(x);
    let fy = libm::floor(y);
    let fz = libm::floor(z);
    if !fx.is_finite() || !fy.is_finite() || !fz.is_finite() {
        return 0.5;
    }
    let ix = fx as i64;
    let iy = fy as i64;
    let iz = fz as i64;
    let ix1 = ix.wrapping_add(1);
    let iy1 = iy.wrapping_add(1);
    let iz1 = iz.wrapping_add(1);

    let tx = fade((x - fx).clamp(0.0, 1.0));
    let ty = fade((y - fy).clamp(0.0, 1.0));
    let tz = fade((z - fz).clamp(0.0, 1.0));

    let c000 = lattice_hash(ix, iy, iz, seed);
    let c100 = lattice_hash(ix1, iy, iz, seed);
    let c010 = lattice_hash(ix, iy1, iz, seed);
    let c110 = lattice_hash(ix1, iy1, iz, seed);
    let c001 = lattice_hash(ix, iy, iz1, seed);
    let c101 = lattice_hash(ix1, iy, iz1, seed);
    let c011 = lattice_hash(ix, iy1, iz1, seed);
    let c111 = lattice_hash(ix1, iy1, iz1, seed);

    let x00 = lerp(c000, c100, tx);
    let x10 = lerp(c010, c110, tx);
    let x01 = lerp(c001, c101, tx);
    let x11 = lerp(c011, c111, tx);
    let y0 = lerp(x00, x10, ty);
    let y1 = lerp(x01, x11, ty);
    lerp(y0, y1, tz)
}

/// Applies the displace modifier to `input`.
pub fn apply(input: &Mesh, params: &DisplaceParams) -> Result<Mesh> {
    if params.mode == DisplaceMode::Attribute {
        let attr_name = params.attribute.as_deref().unwrap_or("");
        let has_layer = input.layers().into_iter().any(|l| {
            l.name == attr_name && l.domain == Domain::Vertex && l.kind == AttributeType::F64
        });
        if !has_layer {
            return Err(Error::new(
                Code::ModifierInvalidParameter,
                "/params/attribute",
                format!("vertex f64 attribute layer \"{attr_name}\" not found on mesh"),
            ));
        }
    }

    let normals = if params.direction == DisplaceDirection::Normal {
        vertex_normals(input)
    } else {
        Vec::new()
    };

    let mut out = input.clone();
    for (i, v) in input.vertices().enumerate() {
        let p = DVec3::from_array(input.position(v));
        let sample = match params.mode {
            DisplaceMode::Constant => 1.0,
            DisplaceMode::Attribute => {
                let attr_name = params.attribute.as_deref().unwrap_or("");
                match input.value(attr_name, v) {
                    Ok(Attr::F64(val)) => val,
                    _ => 0.0,
                }
            }
            DisplaceMode::Noise => value_noise_3d(
                p.x * params.frequency,
                p.y * params.frequency,
                p.z * params.frequency,
                params.seed,
            ),
        };
        let dir = match params.direction {
            DisplaceDirection::Normal => normals[i],
            DisplaceDirection::X => DVec3::X,
            DisplaceDirection::Y => DVec3::Y,
            DisplaceDirection::Z => DVec3::Z,
        };
        let displaced = p + dir * (params.strength * (sample - params.midlevel));
        if !displaced.is_finite() {
            return Err(Error::new(
                Code::ModifierInvalidParameter,
                "/params/strength",
                "displacement produced non-finite vertex coordinate",
            ));
        }
        out.set_position(v, displaced.to_array())
            .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))?;
    }
    Ok(out)
}
