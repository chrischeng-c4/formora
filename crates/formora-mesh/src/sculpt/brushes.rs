//! Sculpt brushes, falloff, symmetry, dab resampling, and normal computation.
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Domain, Mesh, Value as Attr};
use formora_core::sculpt::SCULPT_MASK_LAYER;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Maximum input points allowed in a single stroke.
pub const MAX_STROKE_POINTS: usize = 10_000;
/// Maximum resampled dabs allowed in a single stroke after applying `spacing`.
pub const MAX_DABS_PER_STROKE: usize = 100_000;
/// Maximum allowed brush strength magnitude.
pub const MAX_STRENGTH: f64 = 100.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Brush {
    /// Displaces vertices along the dab's weighted average surface normal.
    Draw,
    /// Pulls vertices toward a plane offset along the average surface normal.
    Clay,
    /// Displaces each vertex along its own unit normal.
    Inflate,
    /// Moves vertices captured around the first point by the stroke delta.
    Grab,
    /// Laplacian smoothing toward 1-ring edge neighbor mean.
    Smooth,
    /// Projects vertices onto the dab's weighted average plane.
    Flatten,
    /// Pulls vertices toward the dab center.
    Pinch,
    /// Combines inward pinch with carving along the negative average normal.
    Crease,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SymmetryAxis {
    X,
    Y,
    Z,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StrokePoint {
    /// Object-space sample position `[x, y, z]` in metres.
    pub position: [f64; 3],
    /// Stylus pressure in `[0.0, 1.0]`. Defaults to `1.0`.
    #[serde(default = "default_pressure")]
    pub pressure: f64,
}

fn default_pressure() -> f64 {
    1.0
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DyntopoSpec {
    /// Target edge detail size in metres (finite, `> 0.0`).
    /// Edges inside the brush target `[0.4 * detail_size, 1.5 * detail_size]`.
    pub detail_size: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StrokeSpec {
    /// Brush algorithm to apply.
    pub brush: Brush,
    /// Ordered object-space stroke samples (1 to 10,000 points).
    pub points: Vec<StrokePoint>,
    /// Brush influence radius in metres (finite, `> 0.0`).
    pub radius: f64,
    /// Brush displacement strength (finite, in `[-100.0, 100.0]`).
    pub strength: f64,
    /// Optional dab spacing as a fraction of `radius` (finite, `> 0.0`).
    /// When omitted, each input point is applied directly as one dab.
    #[serde(default)]
    pub spacing: Option<f64>,
    /// Optional symmetry mirror axes (`x`, `y`, `z`).
    #[serde(default)]
    pub symmetry: Vec<SymmetryAxis>,
    /// Optional dynamic topology refinement settings.
    #[serde(default)]
    pub dyntopo: Option<DyntopoSpec>,
}

#[inline]
pub fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
pub fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

#[inline]
pub fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
pub fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
pub fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
pub fn length(a: [f64; 3]) -> f64 {
    libm::sqrt(dot(a, a))
}

#[inline]
pub fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    length(sub(a, b))
}

#[inline]
pub fn normalize(a: [f64; 3]) -> Option<[f64; 3]> {
    let l = length(a);
    if l > 1e-15 && l.is_finite() {
        Some([a[0] / l, a[1] / l, a[2] / l])
    } else {
        None
    }
}

/// Fixed sculpt radial falloff: `(1 - (d / r)^2)^2` for `d < r`, `0.0` for `d >= r`.
#[inline]
pub fn falloff(dist: f64, radius: f64) -> f64 {
    if !dist.is_finite() || !radius.is_finite() || radius <= 0.0 || dist >= radius {
        return 0.0;
    }
    let q = dist / radius;
    let t = 1.0 - q * q;
    t * t
}

/// Validates a `StrokeSpec` before touching the mesh.
pub fn validate_stroke(spec: &StrokeSpec, path: &str) -> Result<(), Error> {
    if spec.points.is_empty() {
        return Err(Error::new(
            Code::SculptInvalidValue,
            format!("{path}/points"),
            "stroke must contain at least one point",
        ));
    }
    if spec.points.len() > MAX_STROKE_POINTS {
        return Err(Error::new(
            Code::SculptLimitExceeded,
            format!("{path}/points"),
            format!(
                "stroke has {} points, exceeding maximum {MAX_STROKE_POINTS}",
                spec.points.len()
            ),
        ));
    }
    if !spec.radius.is_finite() || spec.radius <= 0.0 {
        return Err(Error::new(
            Code::SculptInvalidValue,
            format!("{path}/radius"),
            "brush radius must be finite and greater than 0",
        ));
    }
    if !spec.strength.is_finite() || spec.strength.abs() > MAX_STRENGTH {
        return Err(Error::new(
            Code::SculptInvalidValue,
            format!("{path}/strength"),
            format!("brush strength must be finite and in [-{MAX_STRENGTH}, {MAX_STRENGTH}]"),
        ));
    }
    if let Some(spacing) = spec.spacing {
        if !spacing.is_finite() || spacing <= 0.0 {
            return Err(Error::new(
                Code::SculptInvalidValue,
                format!("{path}/spacing"),
                "stroke spacing must be finite and greater than 0",
            ));
        }
    }
    if let Some(dyn_spec) = spec.dyntopo {
        if !dyn_spec.detail_size.is_finite() || dyn_spec.detail_size <= 0.0 {
            return Err(Error::new(
                Code::SculptInvalidValue,
                format!("{path}/dyntopo/detail_size"),
                "dyntopo detail_size must be finite and greater than 0",
            ));
        }
    }
    for (i, pt) in spec.points.iter().enumerate() {
        if !pt.position.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::SculptInvalidValue,
                format!("{path}/points/{i}/position"),
                "stroke point position must be finite",
            ));
        }
        if !pt.pressure.is_finite() || !(0.0..=1.0).contains(&pt.pressure) {
            return Err(Error::new(
                Code::SculptInvalidValue,
                format!("{path}/points/{i}/pressure"),
                "stroke point pressure must be finite and in [0.0, 1.0]",
            ));
        }
    }
    Ok(())
}

/// Canonicalizes and deduplicates symmetry axes into deterministic `[X, Y, Z]` order.
pub fn canonical_symmetry(axes: &[SymmetryAxis]) -> Vec<SymmetryAxis> {
    let set: BTreeSet<SymmetryAxis> = axes.iter().copied().collect();
    set.into_iter().collect()
}

/// Generates mirrored dab positions (and optional mirrored direction vectors) without duplicates.
pub fn mirror_signs(axes: &[SymmetryAxis]) -> Vec<[f64; 3]> {
    let mut signs = vec![[1.0, 1.0, 1.0]];
    for axis in canonical_symmetry(axes) {
        let idx = match axis {
            SymmetryAxis::X => 0,
            SymmetryAxis::Y => 1,
            SymmetryAxis::Z => 2,
        };
        let len_now = signs.len();
        for i in 0..len_now {
            let mut s = signs[i];
            s[idx] = -s[idx];
            signs.push(s);
        }
    }
    signs
}

/// Applies elementwise sign reflection.
#[inline]
pub fn apply_sign(v: [f64; 3], s: [f64; 3]) -> [f64; 3] {
    [v[0] * s[0], v[1] * s[1], v[2] * s[2]]
}

/// Returns mirrored `(center, sign)` pairs with duplicate centers removed (e.g. point on plane).
pub fn mirrored_dabs(center: [f64; 3], axes: &[SymmetryAxis]) -> Vec<([f64; 3], [f64; 3])> {
    let mut out: Vec<([f64; 3], [f64; 3])> = Vec::new();
    for s in mirror_signs(axes) {
        let c = apply_sign(center, s);
        let c_canon = [
            if c[0] == 0.0 { 0.0 } else { c[0] },
            if c[1] == 0.0 { 0.0 } else { c[1] },
            if c[2] == 0.0 { 0.0 } else { c[2] },
        ];
        if !out.iter().any(|(existing, _)| {
            existing[0].to_bits() == c_canon[0].to_bits()
                && existing[1].to_bits() == c_canon[1].to_bits()
                && existing[2].to_bits() == c_canon[2].to_bits()
        }) {
            out.push((c_canon, s));
        }
    }
    out
}

/// Expands raw stroke points into resampled dabs respecting `spacing` and `MAX_DABS_PER_STROKE`.
pub fn expand_dabs(
    points: &[StrokePoint],
    radius: f64,
    spacing: Option<f64>,
    path: &str,
) -> Result<Vec<StrokePoint>, Error> {
    let Some(s) = spacing else {
        return Ok(points.to_vec());
    };
    let step = s * radius;
    if !step.is_finite() || step <= 0.0 {
        return Err(Error::new(
            Code::SculptInvalidValue,
            format!("{path}/spacing"),
            "spacing * radius must be finite and greater than 0",
        ));
    }
    let mut dabs = Vec::new();
    dabs.push(points[0]);
    let mut carry = 0.0;
    for pair in points.windows(2) {
        let a = pair[0];
        let b = pair[1];
        let seg = distance(a.position, b.position);
        if seg <= 1e-15 {
            continue;
        }
        let mut t_dist = step - carry;
        while t_dist <= seg {
            if dabs.len() >= MAX_DABS_PER_STROKE {
                return Err(Error::new(
                    Code::SculptLimitExceeded,
                    format!("{path}/spacing"),
                    format!("resampled stroke exceeds maximum {MAX_DABS_PER_STROKE} dabs"),
                ));
            }
            let u = t_dist / seg;
            let pos = [
                a.position[0] + (b.position[0] - a.position[0]) * u,
                a.position[1] + (b.position[1] - a.position[1]) * u,
                a.position[2] + (b.position[2] - a.position[2]) * u,
            ];
            let pressure = a.pressure + (b.pressure - a.pressure) * u;
            dabs.push(StrokePoint {
                position: pos,
                pressure,
            });
            t_dist += step;
        }
        carry = seg - (t_dist - step);
    }
    if dabs.len() == 1 && points.len() > 1 {
        let last = points[points.len() - 1];
        if distance(dabs[0].position, last.position) > 1e-15 {
            dabs.push(last);
        }
    }
    Ok(dabs)
}

/// Computes Newell's area-weighted face normal for each face (unnormalized, deterministic).
pub fn face_normal_newell(mesh: &Mesh, face: formora_core::mesh::topology::Face) -> [f64; 3] {
    let corners: Vec<_> = mesh.face_corners(face).collect();
    if corners.len() < 3 {
        return [0.0, 0.0, 0.0];
    }
    let mut n = [0.0; 3];
    for i in 0..corners.len() {
        let a = mesh.position(mesh.corner_vertex(corners[i]));
        let b = mesh.position(mesh.corner_vertex(corners[(i + 1) % corners.len()]));
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    n
}

/// Computes deterministic area-weighted unit vertex normals indexed by `v.index()`.
pub fn compute_vertex_normals(mesh: &Mesh) -> Vec<[f64; 3]> {
    let places = mesh.places(Domain::Vertex);
    let mut accum = vec![[0.0; 3]; places];
    for face in mesh.faces() {
        let fn_vec = face_normal_newell(mesh, face);
        for c in mesh.face_corners(face) {
            let vi = mesh.corner_vertex(c).index();
            accum[vi] = add(accum[vi], fn_vec);
        }
    }
    let mut out = vec![[0.0, 0.0, 1.0]; places];
    for v in mesh.vertices() {
        let vi = v.index();
        if let Some(n) = normalize(accum[vi]) {
            out[vi] = n;
        } else {
            out[vi] = [0.0, 0.0, 0.0];
        }
    }
    out
}

/// Reads per-vertex sculpt masks clamped to `[0.0, 1.0]`, indexed by `v.index()`.
pub fn read_masks(mesh: &Mesh) -> Vec<f64> {
    let places = mesh.places(Domain::Vertex);
    let has_layer = mesh
        .layers()
        .iter()
        .any(|l| l.name == SCULPT_MASK_LAYER && l.domain == Domain::Vertex);
    let mut out = vec![0.0; places];
    if !has_layer {
        return out;
    }
    for v in mesh.vertices() {
        if let Ok(Attr::F64(val)) = mesh.value(SCULPT_MASK_LAYER, v) {
            if val.is_finite() {
                out[v.index()] = val.clamp(0.0, 1.0);
            }
        }
    }
    out
}

/// Builds deterministic sorted 1-ring vertex neighbor lists indexed by `v.index()`.
fn vertex_neighbors(mesh: &Mesh) -> Vec<Vec<usize>> {
    let places = mesh.places(Domain::Vertex);
    let mut sets: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); places];
    for e in mesh.edges() {
        let [a, b] = mesh.edge_vertices(e);
        sets[a.index()].insert(b.index());
        sets[b.index()].insert(a.index());
    }
    sets.into_iter().map(|s| s.into_iter().collect()).collect()
}

/// Applies one logical brush dab (with all mirrored symmetry dabs computed from the same snapshot).
/// Returns the IDs of vertices whose coordinates changed.
pub fn apply_dab(
    mesh: &mut Mesh,
    brush: Brush,
    center: [f64; 3],
    radius: f64,
    strength: f64,
    pressure: f64,
    symmetry: &[SymmetryAxis],
) -> Result<Vec<String>, Error> {
    if strength == 0.0 || pressure == 0.0 {
        return Ok(Vec::new());
    }
    let places = mesh.places(Domain::Vertex);
    let verts: Vec<_> = mesh.vertices().collect();
    let positions: Vec<[f64; 3]> = {
        let mut p = vec![[0.0; 3]; places];
        for &v in &verts {
            p[v.index()] = mesh.position(v);
        }
        p
    };
    let normals = compute_vertex_normals(mesh);
    let masks = read_masks(mesh);
    let neighbors = if brush == Brush::Smooth {
        vertex_neighbors(mesh)
    } else {
        Vec::new()
    };

    let dabs = mirrored_dabs(center, symmetry);
    let mut accum = vec![[0.0; 3]; places];
    let mut touched = vec![false; places];

    for (dab_center, _sign) in dabs {
        // Compute weighted average position and normal over unmasked vertices within radius.
        let mut w_sum = 0.0;
        let mut avg_pos = [0.0; 3];
        let mut avg_norm = [0.0; 3];
        let mut hits: Vec<(usize, f64)> = Vec::new();
        for &v in &verts {
            let vi = v.index();
            let d = distance(positions[vi], dab_center);
            if d >= radius {
                continue;
            }
            let m = masks[vi];
            if m >= 1.0 {
                continue;
            }
            let f = falloff(d, radius);
            if f <= 0.0 {
                continue;
            }
            let eff = f * (1.0 - m);
            if eff <= 0.0 {
                continue;
            }
            hits.push((vi, eff));
            w_sum += eff;
            avg_pos = add(avg_pos, scale(positions[vi], eff));
            avg_norm = add(avg_norm, scale(normals[vi], eff));
        }
        if hits.is_empty() || w_sum <= 0.0 {
            continue;
        }
        avg_pos = scale(avg_pos, 1.0 / w_sum);
        let avg_n = normalize(avg_norm).unwrap_or([0.0, 0.0, 1.0]);

        for (vi, eff) in hits {
            let p = positions[vi];
            let delta = match brush {
                Brush::Draw => scale(avg_n, eff * strength * pressure),
                Brush::Clay => {
                    let signed_dist = dot(sub(p, avg_pos), avg_n);
                    scale(avg_n, (strength * pressure - signed_dist) * eff)
                }
                Brush::Inflate => scale(normals[vi], eff * strength * pressure),
                Brush::Grab => [0.0, 0.0, 0.0], // handled by apply_grab
                Brush::Smooth => {
                    let nbrs = &neighbors[vi];
                    if nbrs.is_empty() {
                        [0.0, 0.0, 0.0]
                    } else {
                        let mut mean = [0.0; 3];
                        for &ni in nbrs {
                            mean = add(mean, positions[ni]);
                        }
                        mean = scale(mean, 1.0 / (nbrs.len() as f64));
                        let factor = (eff * strength * pressure).clamp(-1.0, 1.0);
                        scale(sub(mean, p), factor)
                    }
                }
                Brush::Flatten => {
                    let signed_dist = dot(sub(p, avg_pos), avg_n);
                    let factor = (eff * strength * pressure).clamp(0.0, 2.0);
                    scale(avg_n, -signed_dist * factor)
                }
                Brush::Pinch => scale(sub(dab_center, p), eff * strength * pressure),
                Brush::Crease => {
                    let s = eff * strength * pressure;
                    let pinch = scale(sub(dab_center, p), 0.5 * s);
                    let carve = scale(avg_n, -s);
                    add(pinch, carve)
                }
            };
            if delta[0] != 0.0 || delta[1] != 0.0 || delta[2] != 0.0 {
                accum[vi] = add(accum[vi], delta);
                touched[vi] = true;
            }
        }
    }

    let mut moved_ids = Vec::new();
    for &v in &verts {
        let vi = v.index();
        if !touched[vi] {
            continue;
        }
        let next = add(positions[vi], accum[vi]);
        if !next.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::SculptInvalidValue,
                "/strokes",
                "brush displacement produced a non-finite vertex position",
            ));
        }
        if next[0].to_bits() != positions[vi][0].to_bits()
            || next[1].to_bits() != positions[vi][1].to_bits()
            || next[2].to_bits() != positions[vi][2].to_bits()
        {
            mesh.set_position(v, next)
                .map_err(|e| Error::new(e.code.as_code(), "/strokes", e.message))?;
            moved_ids.push(mesh.id(v));
        }
    }
    Ok(moved_ids)
}

/// Applies a `grab` brush stroke from the first point to the last point (with symmetry).
/// Returns the IDs of vertices whose coordinates changed.
pub fn apply_grab(
    mesh: &mut Mesh,
    points: &[StrokePoint],
    radius: f64,
    strength: f64,
    symmetry: &[SymmetryAxis],
) -> Result<Vec<String>, Error> {
    if points.len() < 2 || strength == 0.0 {
        return Ok(Vec::new());
    }
    let start = points[0];
    let end = points[points.len() - 1];
    let drag = sub(end.position, start.position);
    if drag[0] == 0.0 && drag[1] == 0.0 && drag[2] == 0.0 {
        return Ok(Vec::new());
    }
    let pressure = end.pressure;
    if pressure == 0.0 {
        return Ok(Vec::new());
    }

    let places = mesh.places(Domain::Vertex);
    let verts: Vec<_> = mesh.vertices().collect();
    let positions: Vec<[f64; 3]> = {
        let mut p = vec![[0.0; 3]; places];
        for &v in &verts {
            p[v.index()] = mesh.position(v);
        }
        p
    };
    let masks = read_masks(mesh);
    let dabs = mirrored_dabs(start.position, symmetry);
    let mut accum = vec![[0.0; 3]; places];
    let mut touched = vec![false; places];

    for (dab_center, sign) in dabs {
        let mirrored_drag = apply_sign(drag, sign);
        for &v in &verts {
            let vi = v.index();
            let d = distance(positions[vi], dab_center);
            if d >= radius {
                continue;
            }
            let m = masks[vi];
            if m >= 1.0 {
                continue;
            }
            let f = falloff(d, radius);
            if f <= 0.0 {
                continue;
            }
            let w = f * (1.0 - m) * strength * pressure;
            if w != 0.0 {
                accum[vi] = add(accum[vi], scale(mirrored_drag, w));
                touched[vi] = true;
            }
        }
    }

    let mut moved_ids = Vec::new();
    for &v in &verts {
        let vi = v.index();
        if !touched[vi] {
            continue;
        }
        let next = add(positions[vi], accum[vi]);
        if !next.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::SculptInvalidValue,
                "/strokes",
                "grab displacement produced a non-finite vertex position",
            ));
        }
        if next[0].to_bits() != positions[vi][0].to_bits()
            || next[1].to_bits() != positions[vi][1].to_bits()
            || next[2].to_bits() != positions[vi][2].to_bits()
        {
            mesh.set_position(v, next)
                .map_err(|e| Error::new(e.code.as_code(), "/strokes", e.message))?;
            moved_ids.push(mesh.id(v));
        }
    }
    Ok(moved_ids)
}
