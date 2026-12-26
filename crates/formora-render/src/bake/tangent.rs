//! Clean-room MikkTSpace-compatible per-corner tangent/bitangent basis computation.
//!
//! Follows the public algorithm from Morten Mikkelsen's 2008 master's thesis
//! (*Simulation of Wrinkled Surfaces Revisited*): compute per-triangle surface gradients
//! `dP/du` and `dP/dv`, orthogonalize against each corner's normal via Gram-Schmidt,
//! weight by corner interior angle, group corners that share identical `(position, normal, uv)`
//! and orientation sign, and normalize the averaged tangent vector.
//!
//! Pure safe Rust using `libm` and deterministic ordering (zero `unsafe`, zero hash maps).
use glam::DVec3;
use std::collections::BTreeMap;

/// Orthonormal tangent-space frame at a triangle corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TangentFrame {
    pub tangent: DVec3,
    pub bitangent: DVec3,
    pub normal: DVec3,
    /// Handedness sign (`+1.0` or `-1.0`) such that `bitangent = sign * (normal × tangent)`.
    pub sign: f64,
}

impl TangentFrame {
    /// Fallback orthonormal frame aligned to `normal` when UV gradients are degenerate.
    pub fn from_normal(normal: DVec3) -> Self {
        let n = normalize_or_default(normal, DVec3::Z);
        let up = if n.z.abs() < 0.999 {
            DVec3::Z
        } else {
            DVec3::X
        };
        let t = normalize_or_default(up.cross(n), DVec3::X);
        let b = n.cross(t);
        Self {
            tangent: t,
            bitangent: b,
            normal: n,
            sign: 1.0,
        }
    }

    /// Transform a world-space normal into tangent space (`+X` right, `+Y` up, `+Z` out).
    #[inline]
    pub fn world_to_tangent(&self, world_n: DVec3) -> DVec3 {
        let v = DVec3::new(
            world_n.dot(self.tangent),
            world_n.dot(self.bitangent),
            world_n.dot(self.normal),
        );
        normalize_or_default(v, DVec3::Z)
    }
}

/// Input triangle data for tangent basis generation.
#[derive(Debug, Clone, Copy)]
pub struct TangentTriangle {
    pub positions: [DVec3; 3],
    pub normals: [DVec3; 3],
    pub uvs: [[f64; 2]; 3],
}

#[inline]
fn normalize_or_default(v: DVec3, fallback: DVec3) -> DVec3 {
    let len_sq = v.length_squared();
    if len_sq > 1e-24 && len_sq.is_finite() {
        v / libm::sqrt(len_sq)
    } else {
        fallback
    }
}

#[inline]
fn quantize_f64(v: f64) -> i64 {
    if !v.is_finite() {
        0
    } else {
        libm::round(v * 1_000_000.0).clamp(-9e15, 9e15) as i64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CornerKey {
    pos: [i64; 3],
    nrm: [i64; 3],
    uv: [i64; 2],
    orient: i8,
}

/// Compute MikkTSpace-compatible tangent frames for every corner of every triangle.
///
/// Returns a `Vec<[TangentFrame; 3]>` of the exact same length as `triangles`.
pub fn compute_tangents(triangles: &[TangentTriangle]) -> Vec<[TangentFrame; 3]> {
    let mut raw: Vec<[(DVec3, DVec3, f64, f64); 3]> = Vec::with_capacity(triangles.len());
    let mut groups: BTreeMap<CornerKey, (DVec3, f64)> = BTreeMap::new();

    for tri in triangles {
        let p0 = tri.positions[0];
        let p1 = tri.positions[1];
        let p2 = tri.positions[2];
        let e1 = p1 - p0;
        let e2 = p2 - p0;

        let du1 = tri.uvs[1][0] - tri.uvs[0][0];
        let dv1 = tri.uvs[1][1] - tri.uvs[0][1];
        let du2 = tri.uvs[2][0] - tri.uvs[0][0];
        let dv2 = tri.uvs[2][1] - tri.uvs[0][1];
        let det = du1 * dv2 - du2 * dv1;

        let (raw_t, raw_b) = if det.abs() > 1e-18 && det.is_finite() {
            let inv = 1.0 / det;
            let t = (e1 * dv2 - e2 * dv1) * inv;
            let b = (e2 * du1 - e1 * du2) * inv;
            (t, b)
        } else {
            (DVec3::ZERO, DVec3::ZERO)
        };

        let mut corners = [(DVec3::ZERO, DVec3::Z, 1.0, 0.0); 3];
        for (c, corner_slot) in corners.iter_mut().enumerate() {
            let n = normalize_or_default(tri.normals[c], DVec3::Z);
            // Corner angle weight for order/tessellation-independent averaging.
            let prev = tri.positions[(c + 2) % 3] - tri.positions[c];
            let next = tri.positions[(c + 1) % 3] - tri.positions[c];
            let prev_n = normalize_or_default(prev, DVec3::X);
            let next_n = normalize_or_default(next, DVec3::Y);
            let angle = libm::acos(prev_n.dot(next_n).clamp(-1.0, 1.0));
            let w = if angle.is_finite() && angle > 1e-12 {
                angle
            } else {
                1.0
            };

            let t_ortho = raw_t - n * n.dot(raw_t);
            let t_len_sq = t_ortho.length_squared();
            let (t_unit, b_unit, sign) = if t_len_sq > 1e-24 && t_len_sq.is_finite() {
                let tu = t_ortho / libm::sqrt(t_len_sq);
                let b_ortho = raw_b - n * n.dot(raw_b);
                let s = if n.cross(tu).dot(b_ortho) < 0.0 {
                    -1.0
                } else {
                    1.0
                };
                (tu, n.cross(tu) * s, s)
            } else {
                let fb = TangentFrame::from_normal(n);
                (fb.tangent, fb.bitangent, fb.sign)
            };

            *corner_slot = (t_unit, n, sign, w);

            let key = CornerKey {
                pos: [
                    quantize_f64(tri.positions[c].x),
                    quantize_f64(tri.positions[c].y),
                    quantize_f64(tri.positions[c].z),
                ],
                nrm: [quantize_f64(n.x), quantize_f64(n.y), quantize_f64(n.z)],
                uv: [quantize_f64(tri.uvs[c][0]), quantize_f64(tri.uvs[c][1])],
                orient: if sign < 0.0 { -1 } else { 1 },
            };
            let entry = groups.entry(key).or_insert((DVec3::ZERO, 0.0));
            entry.0 += t_unit * w;
            entry.1 += w;
            let _ = b_unit;
        }
        raw.push(corners);
    }

    let mut out = Vec::with_capacity(triangles.len());
    for (ti, tri) in triangles.iter().enumerate() {
        let mut frames = [TangentFrame::from_normal(DVec3::Z); 3];
        for (c, frame_slot) in frames.iter_mut().enumerate() {
            let (_t_raw, n, sign, _w) = raw[ti][c];
            let key = CornerKey {
                pos: [
                    quantize_f64(tri.positions[c].x),
                    quantize_f64(tri.positions[c].y),
                    quantize_f64(tri.positions[c].z),
                ],
                nrm: [quantize_f64(n.x), quantize_f64(n.y), quantize_f64(n.z)],
                uv: [quantize_f64(tri.uvs[c][0]), quantize_f64(tri.uvs[c][1])],
                orient: if sign < 0.0 { -1 } else { 1 },
            };
            let acc_t = groups.get(&key).map(|e| e.0).unwrap_or(DVec3::ZERO);
            let t_ortho = acc_t - n * n.dot(acc_t);
            let t = normalize_or_default(t_ortho, TangentFrame::from_normal(n).tangent);
            let b = normalize_or_default(n.cross(t) * sign, TangentFrame::from_normal(n).bitangent);
            *frame_slot = TangentFrame {
                tangent: t,
                bitangent: b,
                normal: n,
                sign,
            };
        }
        out.push(frames);
    }
    out
}

/// Interpolate a tangent frame across a triangle using barycentric coordinates `(w, u, v)`.
pub fn interpolate_tangent_frame(
    frames: &[TangentFrame; 3],
    w: f64,
    u: f64,
    v: f64,
) -> TangentFrame {
    let n = normalize_or_default(
        frames[0].normal * w + frames[1].normal * u + frames[2].normal * v,
        DVec3::Z,
    );
    let t_raw = frames[0].tangent * w + frames[1].tangent * u + frames[2].tangent * v;
    let t_ortho = t_raw - n * n.dot(t_raw);
    let t = normalize_or_default(t_ortho, TangentFrame::from_normal(n).tangent);
    let sign = if frames[0].sign * w + frames[1].sign * u + frames[2].sign * v < 0.0 {
        -1.0
    } else {
        1.0
    };
    let b = normalize_or_default(n.cross(t) * sign, TangentFrame::from_normal(n).bitangent);
    TangentFrame {
        tangent: t,
        bitangent: b,
        normal: n,
        sign,
    }
}
