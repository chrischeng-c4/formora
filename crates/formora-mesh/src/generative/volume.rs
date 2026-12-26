//! Implicit volume (SDF / CSG / metaballs) extraction to watertight manifold meshes.
//! Uses 6-tetrahedra Kuhn decomposition (Marching Tetrahedra) for guaranteed
//! crack-free, consistent, manifold isosurface extraction.
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::Mesh;
use glam::DVec3;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maximum total voxel count permitted before refusing allocation (`512^3`).
pub const MAX_VOXELS: u64 = 512 * 512 * 512;

/// Axis-aligned bounding box for implicit volume evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VolumeBounds {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

/// One metaball center and radius.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Metaball {
    pub center: [f64; 3],
    pub radius: f64,
}

/// Declarative SDF / CSG / metaball expression node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VolumeNode {
    Sphere {
        #[serde(default)]
        center: [f64; 3],
        radius: f64,
    },
    Box {
        #[serde(default)]
        center: [f64; 3],
        half_extents: [f64; 3],
    },
    Capsule {
        a: [f64; 3],
        b: [f64; 3],
        radius: f64,
    },
    Torus {
        #[serde(default)]
        center: [f64; 3],
        major_radius: f64,
        minor_radius: f64,
    },
    Union {
        items: Vec<VolumeNode>,
    },
    Subtract {
        a: Box<VolumeNode>,
        b: Box<VolumeNode>,
    },
    SmoothUnion {
        k: f64,
        items: Vec<VolumeNode>,
    },
    Metaballs {
        #[serde(default = "default_threshold")]
        threshold: f64,
        balls: Vec<Metaball>,
    },
}

fn default_threshold() -> f64 {
    1.0
}

fn invalid(path: &str, msg: impl Into<String>) -> Error {
    Error::new(Code::VolumeInvalid, path, msg)
}

fn validate_node(node: &VolumeNode, path: &str) -> Result<(), Error> {
    match node {
        VolumeNode::Sphere { center, radius } => {
            if !DVec3::from_array(*center).is_finite() {
                return Err(invalid(path, "sphere center must be finite"));
            }
            if !radius.is_finite() || *radius <= 0.0 {
                return Err(invalid(path, "sphere radius must be finite and > 0"));
            }
        }
        VolumeNode::Box {
            center,
            half_extents,
        } => {
            if !DVec3::from_array(*center).is_finite()
                || !DVec3::from_array(*half_extents).is_finite()
            {
                return Err(invalid(path, "box center and half_extents must be finite"));
            }
            if half_extents.iter().any(|&v| v <= 0.0) {
                return Err(invalid(path, "box half_extents must be > 0"));
            }
        }
        VolumeNode::Capsule { a, b, radius } => {
            if !DVec3::from_array(*a).is_finite() || !DVec3::from_array(*b).is_finite() {
                return Err(invalid(path, "capsule endpoints must be finite"));
            }
            if !radius.is_finite() || *radius <= 0.0 {
                return Err(invalid(path, "capsule radius must be finite and > 0"));
            }
        }
        VolumeNode::Torus {
            center,
            major_radius,
            minor_radius,
        } => {
            if !DVec3::from_array(*center).is_finite() {
                return Err(invalid(path, "torus center must be finite"));
            }
            if !major_radius.is_finite()
                || *major_radius <= 0.0
                || !minor_radius.is_finite()
                || *minor_radius <= 0.0
            {
                return Err(invalid(path, "torus radii must be finite and > 0"));
            }
        }
        VolumeNode::Union { items } => {
            if items.is_empty() {
                return Err(invalid(path, "union items must not be empty"));
            }
            for (i, item) in items.iter().enumerate() {
                validate_node(item, &format!("{path}/items/{i}"))?;
            }
        }
        VolumeNode::Subtract { a, b } => {
            validate_node(a, &format!("{path}/a"))?;
            validate_node(b, &format!("{path}/b"))?;
        }
        VolumeNode::SmoothUnion { k, items } => {
            if !k.is_finite() || *k <= 0.0 {
                return Err(invalid(path, "smooth_union k must be finite and > 0"));
            }
            if items.is_empty() {
                return Err(invalid(path, "smooth_union items must not be empty"));
            }
            for (i, item) in items.iter().enumerate() {
                validate_node(item, &format!("{path}/items/{i}"))?;
            }
        }
        VolumeNode::Metaballs { threshold, balls } => {
            if !threshold.is_finite() || *threshold <= 0.0 {
                return Err(invalid(path, "metaballs threshold must be finite and > 0"));
            }
            if balls.is_empty() {
                return Err(invalid(path, "metaballs balls must not be empty"));
            }
            for (i, b) in balls.iter().enumerate() {
                if !DVec3::from_array(b.center).is_finite()
                    || !b.radius.is_finite()
                    || b.radius <= 0.0
                {
                    return Err(invalid(
                        &format!("{path}/balls/{i}"),
                        "metaball center must be finite and radius > 0",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn infer_bounds(node: &VolumeNode) -> (DVec3, DVec3) {
    match node {
        VolumeNode::Sphere { center, radius } => {
            let c = DVec3::from_array(*center);
            let r = DVec3::splat(*radius);
            (c - r, c + r)
        }
        VolumeNode::Box {
            center,
            half_extents,
        } => {
            let c = DVec3::from_array(*center);
            let h = DVec3::from_array(*half_extents);
            (c - h, c + h)
        }
        VolumeNode::Capsule { a, b, radius } => {
            let va = DVec3::from_array(*a);
            let vb = DVec3::from_array(*b);
            let r = DVec3::splat(*radius);
            (va.min(vb) - r, va.max(vb) + r)
        }
        VolumeNode::Torus {
            center,
            major_radius,
            minor_radius,
        } => {
            let c = DVec3::from_array(*center);
            let rxy = major_radius + minor_radius;
            let ext = DVec3::new(rxy, rxy, *minor_radius);
            (c - ext, c + ext)
        }
        VolumeNode::Union { items } => {
            let (mut mn, mut mx) = infer_bounds(&items[0]);
            for item in &items[1..] {
                let (a, b) = infer_bounds(item);
                mn = mn.min(a);
                mx = mx.max(b);
            }
            (mn, mx)
        }
        VolumeNode::Subtract { a, .. } => infer_bounds(a),
        VolumeNode::SmoothUnion { k, items } => {
            let (mut mn, mut mx) = infer_bounds(&items[0]);
            for item in &items[1..] {
                let (a, b) = infer_bounds(item);
                mn = mn.min(a);
                mx = mx.max(b);
            }
            let pad = DVec3::splat(*k);
            (mn - pad, mx + pad)
        }
        VolumeNode::Metaballs { threshold, balls } => {
            let scale = 1.0 / libm::sqrt(*threshold);
            let cluster = libm::sqrt(balls.len() as f64).max(1.5);
            let mut mn = DVec3::splat(f64::INFINITY);
            let mut mx = DVec3::splat(f64::NEG_INFINITY);
            for b in balls {
                let c = DVec3::from_array(b.center);
                let r = DVec3::splat(b.radius * scale * cluster);
                mn = mn.min(c - r);
                mx = mx.max(c + r);
            }
            (mn, mx)
        }
    }
}

fn smin_poly(a: f64, b: f64, k: f64) -> f64 {
    let h = (0.5 + 0.5 * (b - a) / k).clamp(0.0, 1.0);
    b * (1.0 - h) + a * h - k * h * (1.0 - h)
}

fn eval_sdf(node: &VolumeNode, p: DVec3) -> f64 {
    match node {
        VolumeNode::Sphere { center, radius } => (p - DVec3::from_array(*center)).length() - radius,
        VolumeNode::Box {
            center,
            half_extents,
        } => {
            let q = (p - DVec3::from_array(*center)).abs() - DVec3::from_array(*half_extents);
            let outside = q.max(DVec3::ZERO).length();
            let inside = q.x.max(q.y).max(q.z).min(0.0);
            outside + inside
        }
        VolumeNode::Capsule { a, b, radius } => {
            let va = DVec3::from_array(*a);
            let vb = DVec3::from_array(*b);
            let pa = p - va;
            let ba = vb - va;
            let denom = ba.dot(ba);
            let h = if denom > 1e-24 {
                (pa.dot(ba) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (pa - ba * h).length() - radius
        }
        VolumeNode::Torus {
            center,
            major_radius,
            minor_radius,
        } => {
            let local = p - DVec3::from_array(*center);
            let qx = libm::hypot(local.x, local.y) - major_radius;
            libm::hypot(qx, local.z) - minor_radius
        }
        VolumeNode::Union { items } => items
            .iter()
            .map(|n| eval_sdf(n, p))
            .fold(f64::INFINITY, f64::min),
        VolumeNode::Subtract { a, b } => eval_sdf(a, p).max(-eval_sdf(b, p)),
        VolumeNode::SmoothUnion { k, items } => {
            let mut d = eval_sdf(&items[0], p);
            for item in &items[1..] {
                d = smin_poly(d, eval_sdf(item, p), *k);
            }
            d
        }
        VolumeNode::Metaballs { threshold, balls } => {
            let mut field = 0.0;
            for b in balls {
                let d2 = (p - DVec3::from_array(b.center))
                    .length_squared()
                    .max(1e-12);
                field += (b.radius * b.radius) / d2;
            }
            // Positive outside, negative inside.
            threshold - field
        }
    }
}

/// Evaluate an implicit volume on a regular grid and extract a watertight triangle [`Mesh`].
pub fn volume_to_mesh(
    shape: &VolumeNode,
    voxel_size: f64,
    padding: Option<f64>,
    bounds: Option<VolumeBounds>,
) -> Result<(Mesh, [usize; 3]), Error> {
    if !voxel_size.is_finite() || voxel_size <= 0.0 {
        return Err(invalid("/voxel_size", "voxel_size must be finite and > 0"));
    }
    validate_node(shape, "/shape")?;
    let pad = padding.unwrap_or(2.0 * voxel_size);
    if !pad.is_finite() || pad < 0.0 {
        return Err(invalid("/padding", "padding must be finite and >= 0"));
    }
    let (min_pt, max_pt) = match bounds {
        Some(b) => {
            let mn = DVec3::from_array(b.min);
            let mx = DVec3::from_array(b.max);
            if !mn.is_finite() || !mx.is_finite() || mx.x <= mn.x || mx.y <= mn.y || mx.z <= mn.z {
                return Err(invalid("/bounds", "bounds must be finite with max > min"));
            }
            (mn, mx)
        }
        None => {
            let (mn, mx) = infer_bounds(shape);
            let p = DVec3::splat(pad);
            (mn - p, mx + p)
        }
    };
    let nx_f = libm::ceil((max_pt.x - min_pt.x) / voxel_size) + 1.0;
    let ny_f = libm::ceil((max_pt.y - min_pt.y) / voxel_size) + 1.0;
    let nz_f = libm::ceil((max_pt.z - min_pt.z) / voxel_size) + 1.0;
    let max_f = MAX_VOXELS as f64;
    if !nx_f.is_finite()
        || !ny_f.is_finite()
        || !nz_f.is_finite()
        || nx_f > max_f
        || ny_f > max_f
        || nz_f > max_f
        || nx_f * ny_f * nz_f > max_f
    {
        return Err(Error::new(
            Code::VolumeLimitExceeded,
            "/voxel_size",
            format!("implicit volume grid ({nx_f} x {ny_f} x {nz_f}) exceeds 512^3 voxel limit"),
        ));
    }
    let nx = nx_f.max(2.0) as usize;
    let ny = ny_f.max(2.0) as usize;
    let nz = nz_f.max(2.0) as usize;
    let total = (nx as u64)
        .checked_mul(ny as u64)
        .and_then(|v| v.checked_mul(nz as u64))
        .ok_or_else(|| {
            Error::new(
                Code::VolumeLimitExceeded,
                "/voxel_size",
                "implicit volume grid overflows voxel limit",
            )
        })?;
    if total > MAX_VOXELS {
        return Err(Error::new(
            Code::VolumeLimitExceeded,
            "/voxel_size",
            format!(
                "implicit volume grid ({nx} x {ny} x {nz} = {total}) exceeds 512^3 voxel limit"
            ),
        ));
    }

    // Stream two Z-slices at a time to keep memory small.
    let slice_len = nx * ny;
    let mut prev_slice = vec![0.0_f64; slice_len];
    let mut curr_slice = vec![0.0_f64; slice_len];
    for y in 0..ny {
        let py = min_pt.y + y as f64 * voxel_size;
        for x in 0..nx {
            let px = min_pt.x + x as f64 * voxel_size;
            prev_slice[y * nx + x] = eval_sdf(shape, DVec3::new(px, py, min_pt.z));
        }
    }

    type EdgeKey = ((usize, usize, usize), (usize, usize, usize));
    let mut positions: Vec<[f64; 3]> = Vec::new();
    let mut edge_map: BTreeMap<EdgeKey, usize> = BTreeMap::new();
    let mut faces: Vec<Vec<u32>> = Vec::new();

    // 6-tetrahedra Kuhn decomposition of cube [0..1]^3 along main diagonal 0=(0,0,0) -> 7=(1,1,1).
    const TETS: [[usize; 4]; 6] = [
        [0, 5, 1, 7],
        [0, 1, 3, 7],
        [0, 3, 2, 7],
        [0, 2, 6, 7],
        [0, 6, 4, 7],
        [0, 4, 5, 7],
    ];
    const OFFSETS: [(usize, usize, usize); 8] = [
        (0, 0, 0),
        (1, 0, 0),
        (0, 1, 0),
        (1, 1, 0),
        (0, 0, 1),
        (1, 0, 1),
        (0, 1, 1),
        (1, 1, 1),
    ];

    for z in 0..nz - 1 {
        let pz1 = min_pt.z + (z + 1) as f64 * voxel_size;
        for y in 0..ny {
            let py = min_pt.y + y as f64 * voxel_size;
            for x in 0..nx {
                let px = min_pt.x + x as f64 * voxel_size;
                curr_slice[y * nx + x] = eval_sdf(shape, DVec3::new(px, py, pz1));
            }
        }
        for y in 0..ny - 1 {
            for x in 0..nx - 1 {
                let vals = [
                    prev_slice[y * nx + x],
                    prev_slice[y * nx + (x + 1)],
                    prev_slice[(y + 1) * nx + x],
                    prev_slice[(y + 1) * nx + (x + 1)],
                    curr_slice[y * nx + x],
                    curr_slice[y * nx + (x + 1)],
                    curr_slice[(y + 1) * nx + x],
                    curr_slice[(y + 1) * nx + (x + 1)],
                ];
                let any_in = vals.iter().any(|&v| v < 0.0);
                let any_out = vals.iter().any(|&v| v >= 0.0);
                if !any_in || !any_out {
                    continue;
                }
                let coords = OFFSETS.map(|(ox, oy, oz)| (x + ox, y + oy, z + oz));
                let pos = coords.map(|(cx, cy, cz)| {
                    DVec3::new(
                        min_pt.x + cx as f64 * voxel_size,
                        min_pt.y + cy as f64 * voxel_size,
                        min_pt.z + cz as f64 * voxel_size,
                    )
                });
                let mut pending_tris: Vec<([usize; 3], DVec3)> = Vec::new();
                {
                    let mut edge_vertex = |ia: usize, ib: usize| -> usize {
                        let ca = coords[ia];
                        let cb = coords[ib];
                        let key = if ca <= cb { (ca, cb) } else { (cb, ca) };
                        if let Some(&idx) = edge_map.get(&key) {
                            return idx;
                        }
                        let va = vals[ia];
                        let vb = vals[ib];
                        let denom = vb - va;
                        let t = if denom.abs() > 1e-18 {
                            (-va / denom).clamp(1e-6, 1.0 - 1e-6)
                        } else {
                            0.5
                        };
                        let p = pos[ia].lerp(pos[ib], t);
                        let idx = positions.len();
                        positions.push(p.to_array());
                        edge_map.insert(key, idx);
                        idx
                    };
                    for tet in TETS {
                        let mut inside = Vec::with_capacity(4);
                        let mut outside = Vec::with_capacity(4);
                        for &c in &tet {
                            if vals[c] < 0.0 {
                                inside.push(c);
                            } else {
                                outside.push(c);
                            }
                        }
                        match inside.len() {
                            1 => {
                                let i0 = inside[0];
                                let (o0, o1, o2) = (outside[0], outside[1], outside[2]);
                                let v0 = edge_vertex(i0, o0);
                                let v1 = edge_vertex(i0, o1);
                                let v2 = edge_vertex(i0, o2);
                                pending_tris.push(([v0, v1, v2], pos[o0] - pos[i0]));
                            }
                            3 => {
                                let o0 = outside[0];
                                let (i0, i1, i2) = (inside[0], inside[1], inside[2]);
                                let v0 = edge_vertex(o0, i0);
                                let v1 = edge_vertex(o0, i1);
                                let v2 = edge_vertex(o0, i2);
                                pending_tris.push(([v0, v1, v2], pos[o0] - pos[i0]));
                            }
                            2 => {
                                let (i0, i1) = (inside[0], inside[1]);
                                let (o0, o1) = (outside[0], outside[1]);
                                let v00 = edge_vertex(i0, o0);
                                let v01 = edge_vertex(i0, o1);
                                let v10 = edge_vertex(i1, o0);
                                let v11 = edge_vertex(i1, o1);
                                let out_dir = (pos[o0] + pos[o1]) * 0.5 - (pos[i0] + pos[i1]) * 0.5;
                                pending_tris.push(([v00, v01, v11], out_dir));
                                pending_tris.push(([v00, v11, v10], out_dir));
                            }
                            _ => {}
                        }
                    }
                }
                for (tri, out_dir) in pending_tris {
                    faces.push(orient_outward(tri, &positions, out_dir).to_vec());
                }
            }
        }
        std::mem::swap(&mut prev_slice, &mut curr_slice);
    }

    let mesh = Mesh::from_faces(&positions, &faces)
        .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
    Ok((mesh, [nx, ny, nz]))
}

fn orient_outward(tri: [usize; 3], positions: &[[f64; 3]], out_dir: DVec3) -> [u32; 3] {
    let a = DVec3::from_array(positions[tri[0]]);
    let b = DVec3::from_array(positions[tri[1]]);
    let c = DVec3::from_array(positions[tri[2]]);
    if (b - a).cross(c - a).dot(out_dir) < 0.0 {
        [tri[0] as u32, tri[2] as u32, tri[1] as u32]
    } else {
        [tri[0] as u32, tri[1] as u32, tri[2] as u32]
    }
}
