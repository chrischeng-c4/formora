//! Adaptive curve sampling, parallel-transport sweeping, and rotational spin.
use formora_core::curve::{Curve, CurveKind, CurvePoint};
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{MAX_CORNERS, MAX_FACES, MAX_VERTICES, Mesh};
use glam::DVec3;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

const MAX_CURVE_SAMPLES: usize = 100_000;
const MAX_SUBDIV_DEPTH: u32 = 12;

/// One sampled point along a curve with interpolated radius, tilt, and unit tangent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CurveSample {
    /// Sample position in metres.
    pub position: [f64; 3],
    /// Interpolated radius multiplier.
    pub radius: f64,
    /// Interpolated roll angle in radians.
    pub tilt: f64,
    /// Unit tangent vector along the curve.
    pub tangent: [f64; 3],
}

/// Rotational spin parameters for `curve.to_mesh`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpinOptions {
    /// Revolution axis (must be non-zero). Defaults to `[0, 0, 1]`.
    #[serde(default = "default_z_axis")]
    pub axis: [f64; 3],
    /// Origin point on the revolution axis. Defaults to `[0, 0, 0]`.
    #[serde(default)]
    pub origin: [f64; 3],
    /// Revolution angle in degrees, in `(0, 360]`. Defaults to `360.0`.
    #[serde(default = "default_full_turn")]
    pub angle_degrees: f64,
    /// Number of angular steps (`3..=4096`). Defaults to `32`.
    #[serde(default = "default_spin_steps")]
    pub steps: u32,
}

fn default_z_axis() -> [f64; 3] {
    [0.0, 0.0, 1.0]
}

fn default_full_turn() -> f64 {
    360.0
}

fn default_spin_steps() -> u32 {
    32
}

/// Sample a [`Curve`] adaptively using chord-error `tolerance` (in metres).
pub fn sample_curve(curve: &Curve, tolerance: f64) -> Result<Vec<CurveSample>, Error> {
    if !tolerance.is_finite() || tolerance <= 0.0 {
        return Err(Error::new(
            Code::CurveInvalid,
            "/tolerance",
            "curve tolerance must be finite and > 0",
        ));
    }
    let n = curve.points.len();
    if n < 2 {
        return Err(Error::new(
            Code::CurveInvalid,
            "/points",
            "curve must have at least 2 control points",
        ));
    }
    let seg_count = if curve.closed { n } else { n - 1 };
    let mut raw: Vec<(DVec3, f64, f64)> = Vec::new();
    for s in 0..seg_count {
        let p0 = &curve.points[s];
        let p1 = &curve.points[(s + 1) % n];
        if s == 0 {
            raw.push((DVec3::from_array(p0.position), p0.radius, p0.tilt));
        }
        match curve.kind {
            CurveKind::Poly => {
                if !curve.closed || s + 1 < seg_count {
                    raw.push((DVec3::from_array(p1.position), p1.radius, p1.tilt));
                }
            }
            CurveKind::Bezier => {
                let (c1, c2) = segment_handles(p0, p1);
                subdivide_cubic(
                    DVec3::from_array(p0.position),
                    c1,
                    c2,
                    DVec3::from_array(p1.position),
                    p0.radius,
                    p1.radius,
                    p0.tilt,
                    p1.tilt,
                    tolerance,
                    0,
                    &mut raw,
                )?;
                if curve.closed && s + 1 == seg_count {
                    // Drop final duplicate equal to p0.
                    if raw.len() > 1 {
                        raw.pop();
                    }
                }
            }
        }
        if raw.len() > MAX_CURVE_SAMPLES {
            return Err(Error::new(
                Code::CurveInvalid,
                "/tolerance",
                format!("curve sampling exceeded {MAX_CURVE_SAMPLES} samples"),
            ));
        }
    }
    let m = raw.len();
    let mut samples = Vec::with_capacity(m);
    for i in 0..m {
        let tangent = if m == 1 {
            DVec3::Z
        } else if curve.closed {
            let prev = raw[(i + m - 1) % m].0;
            let next = raw[(i + 1) % m].0;
            normalize_or(next - prev, raw[(i + 1) % m].0 - raw[i].0, DVec3::Z)
        } else if i == 0 {
            normalize_or(raw[1].0 - raw[0].0, DVec3::Z, DVec3::Z)
        } else if i == m - 1 {
            normalize_or(raw[m - 1].0 - raw[m - 2].0, DVec3::Z, DVec3::Z)
        } else {
            normalize_or(
                raw[i + 1].0 - raw[i - 1].0,
                raw[i + 1].0 - raw[i].0,
                DVec3::Z,
            )
        };
        samples.push(CurveSample {
            position: raw[i].0.to_array(),
            radius: raw[i].1,
            tilt: raw[i].2,
            tangent: tangent.to_array(),
        });
    }
    Ok(samples)
}

fn segment_handles(p0: &CurvePoint, p1: &CurvePoint) -> (DVec3, DVec3) {
    let a = DVec3::from_array(p0.position);
    let b = DVec3::from_array(p1.position);
    match (p0.handle_right, p1.handle_left) {
        (Some(hr), Some(hl)) => (DVec3::from_array(hr), DVec3::from_array(hl)),
        (Some(hr), None) => {
            // Promote quadratic Bezier (a, q, b) to exact cubic.
            let q = DVec3::from_array(hr);
            (a + (q - a) * (2.0 / 3.0), b + (q - b) * (2.0 / 3.0))
        }
        (None, Some(hl)) => {
            let q = DVec3::from_array(hl);
            (a + (q - a) * (2.0 / 3.0), b + (q - b) * (2.0 / 3.0))
        }
        (None, None) => (a.lerp(b, 1.0 / 3.0), a.lerp(b, 2.0 / 3.0)),
    }
}

#[allow(clippy::too_many_arguments)]
fn subdivide_cubic(
    p0: DVec3,
    p1: DVec3,
    p2: DVec3,
    p3: DVec3,
    r0: f64,
    r1: f64,
    t0: f64,
    t1: f64,
    tol: f64,
    depth: u32,
    out: &mut Vec<(DVec3, f64, f64)>,
) -> Result<(), Error> {
    if out.len() > MAX_CURVE_SAMPLES {
        return Err(Error::new(
            Code::CurveInvalid,
            "/tolerance",
            format!("curve sampling exceeded {MAX_CURVE_SAMPLES} samples"),
        ));
    }
    let d1 = point_to_line_dist(p1, p0, p3);
    let d2 = point_to_line_dist(p2, p0, p3);
    if (d1.max(d2) <= tol) || depth >= MAX_SUBDIV_DEPTH {
        out.push((p3, r1, t1));
        return Ok(());
    }
    // de Casteljau split at t = 0.5
    let p01 = (p0 + p1) * 0.5;
    let p12 = (p1 + p2) * 0.5;
    let p23 = (p2 + p3) * 0.5;
    let p012 = (p01 + p12) * 0.5;
    let p123 = (p12 + p23) * 0.5;
    let mid = (p012 + p123) * 0.5;
    let r_mid = (r0 + r1) * 0.5;
    let t_mid = (t0 + t1) * 0.5;
    subdivide_cubic(
        p0,
        p01,
        p012,
        mid,
        r0,
        r_mid,
        t0,
        t_mid,
        tol,
        depth + 1,
        out,
    )?;
    subdivide_cubic(
        mid,
        p123,
        p23,
        p3,
        r_mid,
        r1,
        t_mid,
        t1,
        tol,
        depth + 1,
        out,
    )?;
    Ok(())
}

fn point_to_line_dist(p: DVec3, a: DVec3, b: DVec3) -> f64 {
    let ab = b - a;
    let len_sq = ab.length_squared();
    if len_sq <= 1e-24 {
        return (p - a).length();
    }
    ab.cross(p - a).length() / libm::sqrt(len_sq)
}

fn normalize_or(v: DVec3, fallback1: DVec3, fallback2: DVec3) -> DVec3 {
    let l = v.length();
    if l > 1e-12 {
        v / l
    } else {
        let l1 = fallback1.length();
        if l1 > 1e-12 {
            fallback1 / l1
        } else {
            fallback2
        }
    }
}

fn rodrigues(v: DVec3, axis: DVec3, angle: f64) -> DVec3 {
    let c = libm::cos(angle);
    let s = libm::sin(angle);
    v * c + axis.cross(v) * s + axis * (axis.dot(v) * (1.0 - c))
}

fn parallel_transport_frames(samples: &[CurveSample], closed: bool) -> Vec<(DVec3, DVec3, DVec3)> {
    let m = samples.len();
    let mut normals = Vec::with_capacity(m);
    let t0 = DVec3::from_array(samples[0].tangent);
    let ref_up = if libm::fabs(t0.dot(DVec3::Z)) > 0.9 {
        DVec3::X
    } else {
        DVec3::Z
    };
    let mut n = ref_up.cross(t0).normalize();
    normals.push(n);
    for i in 1..m {
        let prev_t = DVec3::from_array(samples[i - 1].tangent);
        let curr_t = DVec3::from_array(samples[i].tangent);
        let axis = prev_t.cross(curr_t);
        let axis_len = axis.length();
        if axis_len > 1e-12 {
            let angle = libm::atan2(axis_len, prev_t.dot(curr_t).clamp(-1.0, 1.0));
            n = rodrigues(n, axis / axis_len, angle);
        }
        // Re-orthogonalize against current tangent.
        n = (n - curr_t * n.dot(curr_t)).normalize();
        normals.push(n);
    }
    if closed && m > 2 {
        let prev_t = DVec3::from_array(samples[m - 1].tangent);
        let axis = prev_t.cross(t0);
        let axis_len = axis.length();
        let mut n_wrap = n;
        if axis_len > 1e-12 {
            let angle = libm::atan2(axis_len, prev_t.dot(t0).clamp(-1.0, 1.0));
            n_wrap = rodrigues(n_wrap, axis / axis_len, angle);
        }
        n_wrap = (n_wrap - t0 * n_wrap.dot(t0)).normalize();
        let twist = libm::atan2(t0.dot(n_wrap.cross(normals[0])), n_wrap.dot(normals[0]));
        for (i, n_i) in normals.iter_mut().enumerate() {
            let frac = i as f64 / m as f64;
            let t_i = DVec3::from_array(samples[i].tangent);
            *n_i = rodrigues(*n_i, t_i, twist * frac).normalize();
        }
    }
    normals
        .into_iter()
        .enumerate()
        .map(|(i, n_base)| {
            let t = DVec3::from_array(samples[i].tangent);
            let tilt = samples[i].tilt;
            let n_tilted = if tilt != 0.0 {
                rodrigues(n_base, t, tilt).normalize()
            } else {
                n_base
            };
            let b = t.cross(n_tilted).normalize();
            (n_tilted, b, t)
        })
        .collect()
}

fn check_grid_limits(vertices: u64, faces: u64, corners: u64) -> Result<(), Error> {
    if vertices > MAX_VERTICES as u64 {
        return Err(Error::new(
            Code::MeshLimitExceeded,
            "/mesh",
            format!("generated vertex count {vertices} exceeds limit {MAX_VERTICES}"),
        ));
    }
    if faces > MAX_FACES as u64 {
        return Err(Error::new(
            Code::MeshLimitExceeded,
            "/mesh",
            format!("generated face count {faces} exceeds limit {MAX_FACES}"),
        ));
    }
    if corners > MAX_CORNERS as u64 {
        return Err(Error::new(
            Code::MeshLimitExceeded,
            "/mesh",
            format!("generated corner count {corners} exceeds limit {MAX_CORNERS}"),
        ));
    }
    Ok(())
}

/// Sweep a 2D cross-section profile along a sampled curve using parallel-transport frames.
pub fn sweep_profile(
    curve: &Curve,
    profile: &[[f64; 2]],
    profile_closed: bool,
    cap: bool,
    tolerance: f64,
) -> Result<Mesh, Error> {
    let min_pts = if profile_closed { 3 } else { 2 };
    if profile.len() < min_pts {
        return Err(Error::new(
            Code::CurveInvalid,
            "/profile",
            format!("profile must have at least {min_pts} points"),
        ));
    }
    for (i, p) in profile.iter().enumerate() {
        if !p[0].is_finite() || !p[1].is_finite() {
            return Err(Error::new(
                Code::CurveInvalid,
                format!("/profile/{i}"),
                "profile coordinates must be finite",
            ));
        }
    }
    let samples = sample_curve(curve, tolerance)?;
    if samples.len() < 2 {
        return Err(Error::new(
            Code::CurveInvalid,
            "/curve",
            "curve must sample to at least 2 points for sweeping",
        ));
    }
    let frames = parallel_transport_frames(&samples, curve.closed);
    let m = samples.len();
    let k = profile.len();
    let seg_along = if curve.closed { m } else { m - 1 };
    let seg_prof = if profile_closed { k } else { k - 1 };
    let est_verts = (m as u64)
        .checked_mul(k as u64)
        .ok_or_else(|| Error::new(Code::MeshLimitExceeded, "/mesh", "vertex count overflow"))?;
    let est_faces = (seg_along as u64)
        .checked_mul(seg_prof as u64)
        .ok_or_else(|| Error::new(Code::MeshLimitExceeded, "/mesh", "face count overflow"))?;
    let est_corners = est_faces
        .checked_mul(4)
        .ok_or_else(|| Error::new(Code::MeshLimitExceeded, "/mesh", "corner count overflow"))?;
    check_grid_limits(est_verts, est_faces, est_corners)?;
    let mut positions = Vec::with_capacity(m * k);
    for (i, s) in samples.iter().enumerate() {
        let (n, b, _) = frames[i];
        let p = DVec3::from_array(s.position);
        let r = s.radius;
        for q in profile {
            let v = p + n * (q[0] * r) + b * (q[1] * r);
            positions.push(v.to_array());
        }
    }
    let mut faces: Vec<Vec<u32>> = Vec::new();
    for i in 0..seg_along {
        let i_next = (i + 1) % m;
        for j in 0..seg_prof {
            let j_next = (j + 1) % k;
            let a = (i * k + j) as u32;
            let b = (i * k + j_next) as u32;
            let c = (i_next * k + j_next) as u32;
            let d = (i_next * k + j) as u32;
            faces.push(vec![a, b, c, d]);
        }
    }
    if cap && profile_closed && !curve.closed {
        // Start cap (normal -T)
        if k <= 1024 {
            faces.push((0..k).rev().map(|j| j as u32).collect());
        } else {
            let center = DVec3::from_array(samples[0].position).to_array();
            let ci = positions.len() as u32;
            positions.push(center);
            for j in 0..k {
                let j_next = (j + 1) % k;
                faces.push(vec![ci, j_next as u32, j as u32]);
            }
        }
        // End cap (normal +T)
        let base = (m - 1) * k;
        if k <= 1024 {
            faces.push((0..k).map(|j| (base + j) as u32).collect());
        } else {
            let center = DVec3::from_array(samples[m - 1].position).to_array();
            let ci = positions.len() as u32;
            positions.push(center);
            for j in 0..k {
                let j_next = (j + 1) % k;
                faces.push(vec![ci, (base + j) as u32, (base + j_next) as u32]);
            }
        }
    }
    let mut mesh = Mesh::from_faces(&positions, &faces)
        .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
    if profile_closed && (cap || curve.closed) {
        ensure_positive_volume(&mut mesh, &positions, &mut faces)?;
    }
    Ok(mesh)
}

/// Sweep a circular tube cross-section of radius `bevel_radius` and `segments` sides.
pub fn sweep_tube(
    curve: &Curve,
    bevel_radius: f64,
    segments: u32,
    cap: bool,
    tolerance: f64,
) -> Result<Mesh, Error> {
    if !bevel_radius.is_finite() || bevel_radius <= 0.0 {
        return Err(Error::new(
            Code::CurveInvalid,
            "/bevel_radius",
            "bevel_radius must be finite and > 0",
        ));
    }
    if !(3..=4096).contains(&segments) {
        return Err(Error::new(
            Code::CurveInvalid,
            "/segments",
            "segments must be in 3..=4096",
        ));
    }
    let mut profile = Vec::with_capacity(segments as usize);
    for i in 0..segments {
        let angle = 2.0 * PI * i as f64 / segments as f64;
        profile.push([
            bevel_radius * libm::cos(angle),
            bevel_radius * libm::sin(angle),
        ]);
    }
    sweep_profile(curve, &profile, true, cap, tolerance)
}

/// Revolve a curve around an axis by `angle_degrees` in `steps` (`3..=4096`).
pub fn spin_curve(curve: &Curve, spin: &SpinOptions, tolerance: f64) -> Result<Mesh, Error> {
    if !(3..=4096).contains(&spin.steps) {
        return Err(Error::new(
            Code::CurveInvalid,
            "/spin/steps",
            "spin.steps must be in 3..=4096",
        ));
    }
    if !spin.angle_degrees.is_finite() || spin.angle_degrees <= 0.0 || spin.angle_degrees > 360.0 {
        return Err(Error::new(
            Code::CurveInvalid,
            "/spin/angle_degrees",
            "spin.angle_degrees must be finite and in (0, 360]",
        ));
    }
    let axis_raw = DVec3::from_array(spin.axis);
    if !axis_raw.is_finite() || axis_raw.length() <= 1e-12 {
        return Err(Error::new(
            Code::CurveInvalid,
            "/spin/axis",
            "spin.axis must be a finite non-zero vector",
        ));
    }
    let origin = DVec3::from_array(spin.origin);
    if !origin.is_finite() {
        return Err(Error::new(
            Code::CurveInvalid,
            "/spin/origin",
            "spin.origin must be finite",
        ));
    }
    let axis = axis_raw.normalize();
    let samples = sample_curve(curve, tolerance)?;
    let k = samples.len();
    if k < 2 {
        return Err(Error::new(
            Code::CurveInvalid,
            "/curve",
            "curve must sample to at least 2 points for spin",
        ));
    }
    let full_turn = libm::fabs(spin.angle_degrees - 360.0) < 1e-9;
    let steps = spin.steps as usize;
    let ring_count = if full_turn { steps } else { steps + 1 };
    let seg_prof = if curve.closed { k } else { k - 1 };
    let est_verts = (ring_count as u64)
        .checked_mul(k as u64)
        .ok_or_else(|| Error::new(Code::MeshLimitExceeded, "/mesh", "vertex count overflow"))?;
    let est_faces = (steps as u64)
        .checked_mul(seg_prof as u64)
        .ok_or_else(|| Error::new(Code::MeshLimitExceeded, "/mesh", "face count overflow"))?;
    let est_corners = est_faces
        .checked_mul(4)
        .ok_or_else(|| Error::new(Code::MeshLimitExceeded, "/mesh", "corner count overflow"))?;
    check_grid_limits(est_verts, est_faces, est_corners)?;
    let angle_rad = spin.angle_degrees * PI / 180.0;
    let mut positions = Vec::with_capacity(ring_count * k);
    for i in 0..ring_count {
        let theta = angle_rad * i as f64 / steps as f64;
        for s in &samples {
            let p = DVec3::from_array(s.position) - origin;
            let rotated = origin + rodrigues(p, axis, theta);
            positions.push(rotated.to_array());
        }
    }
    let mut faces: Vec<Vec<u32>> = Vec::new();
    for i in 0..steps {
        let i_next = if full_turn { (i + 1) % steps } else { i + 1 };
        for j in 0..seg_prof {
            let j_next = (j + 1) % k;
            let a = (i * k + j) as u32;
            let b = (i_next * k + j) as u32;
            let c = (i_next * k + j_next) as u32;
            let d = (i * k + j_next) as u32;
            faces.push(vec![a, b, c, d]);
        }
    }
    let mut mesh = Mesh::from_faces(&positions, &faces)
        .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
    if full_turn && curve.closed {
        ensure_positive_volume(&mut mesh, &positions, &mut faces)?;
    }
    Ok(mesh)
}

fn ensure_positive_volume(
    mesh: &mut Mesh,
    positions: &[[f64; 3]],
    faces: &mut [Vec<u32>],
) -> Result<(), Error> {
    let tri = crate::triangulate(mesh);
    let mut vol6 = 0.0;
    for t in &tri.triangles {
        let a = DVec3::from_array(mesh.position(mesh.corner_vertex(t[0])));
        let b = DVec3::from_array(mesh.position(mesh.corner_vertex(t[1])));
        let c = DVec3::from_array(mesh.position(mesh.corner_vertex(t[2])));
        vol6 += a.dot(b.cross(c));
    }
    if vol6 < 0.0 {
        for f in faces.iter_mut() {
            f.reverse();
        }
        *mesh = Mesh::from_faces(positions, faces)
            .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
    }
    Ok(())
}
