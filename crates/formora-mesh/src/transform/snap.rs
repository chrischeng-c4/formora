//! Deterministic snapping to grid, vertex, edge, or face targets.
use crate::triangulate;
use formora_core::mesh::topology::Mesh;
use glam::DVec3;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Default grid spacing in metres for `mesh.snap --to grid`.
pub const DEFAULT_GRID_SIZE: f64 = 0.1;

/// Snap target mode for `mesh.snap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SnapTarget {
    /// Snap each axis to the nearest multiple of `grid_size` (default `0.1` m).
    Grid,
    /// Snap to the nearest vertex in `target`.
    Vertex,
    /// Snap to the closest point on any edge segment in `target`.
    Edge,
    /// Snap to the closest point on any triangulated face in `target`.
    Face,
}

/// Snaps `p` to the nearest grid point with spacing `grid_size` on each axis.
pub fn snap_to_grid(p: DVec3, grid_size: f64) -> DVec3 {
    DVec3::new(
        libm::round(p.x / grid_size) * grid_size,
        libm::round(p.y / grid_size) * grid_size,
        libm::round(p.z / grid_size) * grid_size,
    )
}

/// Closest point on segment `[a, b]` to `p`.
pub fn closest_point_on_segment(p: DVec3, a: DVec3, b: DVec3) -> DVec3 {
    let ab = b - a;
    let denom = ab.length_squared();
    if denom <= 1e-30 {
        return a;
    }
    let t = (p - a).dot(ab) / denom;
    let t_clamped = t.clamp(0.0, 1.0);
    a + ab * t_clamped
}

/// Closest point on triangle `(a, b, c)` to `p`.
pub fn closest_point_on_triangle(p: DVec3, a: DVec3, b: DVec3, c: DVec3) -> DVec3 {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;

    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }

    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }

    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return a + ab * v;
    }

    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }

    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return a + ac * w;
    }

    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return b + (c - b) * w;
    }

    let denom = va + vb + vc;
    if denom.abs() <= 1e-30 {
        return a;
    }
    let inv = 1.0 / denom;
    let v = vb * inv;
    let w = vc * inv;
    a + ab * v + ac * w
}

/// Finds the nearest vertex in `target`, tie-breaking by smallest vertex ID (byte order).
pub fn nearest_vertex(p: DVec3, target: &Mesh) -> Option<(DVec3, f64)> {
    let mut best: Option<(String, DVec3, f64)> = None;
    for v in target.vertices() {
        let q = DVec3::from_array(target.position(v));
        let d = (p - q).length();
        let id = target.id(v);
        let replace = match &best {
            None => true,
            Some((best_id, _, best_d)) => {
                d < *best_d || ((d - *best_d).abs() == 0.0 && id < *best_id)
            }
        };
        if replace {
            best = Some((id, q, d));
        }
    }
    best.map(|(_, q, d)| (q, d))
}

/// Finds the nearest point on any edge segment of `target`, tie-breaking by smallest edge ID.
pub fn nearest_edge_point(p: DVec3, target: &Mesh) -> Option<(DVec3, f64)> {
    let mut best: Option<(String, DVec3, f64)> = None;
    for e in target.edges() {
        let [a, b] = target.edge_vertices(e);
        let qa = DVec3::from_array(target.position(a));
        let qb = DVec3::from_array(target.position(b));
        let q = closest_point_on_segment(p, qa, qb);
        let d = (p - q).length();
        let id = target.id(e);
        let replace = match &best {
            None => true,
            Some((best_id, _, best_d)) => {
                d < *best_d || ((d - *best_d).abs() == 0.0 && id < *best_id)
            }
        };
        if replace {
            best = Some((id, q, d));
        }
    }
    best.map(|(_, q, d)| (q, d))
}

/// Finds the nearest point on any triangulated face of `target`, tie-breaking by smallest face ID.
pub fn nearest_face_point(p: DVec3, target: &Mesh) -> Option<(DVec3, f64)> {
    let tri = triangulate(target);
    let mut best: Option<(String, DVec3, f64)> = None;
    for corners in tri.triangles {
        let face = target.corner_face(corners[0]);
        let a = DVec3::from_array(target.position(target.corner_vertex(corners[0])));
        let b = DVec3::from_array(target.position(target.corner_vertex(corners[1])));
        let c = DVec3::from_array(target.position(target.corner_vertex(corners[2])));
        let q = closest_point_on_triangle(p, a, b, c);
        let d = (p - q).length();
        let id = target.id(face);
        let replace = match &best {
            None => true,
            Some((best_id, _, best_d)) => {
                d < *best_d || ((d - *best_d).abs() == 0.0 && id < *best_id)
            }
        };
        if replace {
            best = Some((id, q, d));
        }
    }
    best.map(|(_, q, d)| (q, d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_snap_rounds_deterministically() {
        let s = snap_to_grid(DVec3::new(0.14, 0.26, -0.34), 0.1);
        assert!((s - DVec3::new(0.1, 0.3, -0.3)).length() < 1e-12);
    }

    #[test]
    fn closest_triangle_handles_interior_and_edge() {
        let a = DVec3::new(0.0, 0.0, 0.0);
        let b = DVec3::new(2.0, 0.0, 0.0);
        let c = DVec3::new(0.0, 2.0, 0.0);
        let inside = closest_point_on_triangle(DVec3::new(0.5, 0.5, 1.0), a, b, c);
        assert!((inside - DVec3::new(0.5, 0.5, 0.0)).length() < 1e-12);
        let outside = closest_point_on_triangle(DVec3::new(1.0, -1.0, 0.0), a, b, c);
        assert!((outside - DVec3::new(1.0, 0.0, 0.0)).length() < 1e-12);
    }
}
