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

/// Precomputed triangle from a target mesh, ready for repeated closest-point queries.
#[derive(Debug, Clone)]
pub struct SnapTriangle {
    pub id: String,
    pub a: DVec3,
    pub b: DVec3,
    pub c: DVec3,
}

/// Precomputes target vertices transformed by `xform`.
pub fn collect_snap_vertices(target: &Mesh, xform: glam::DMat4) -> Vec<(String, DVec3)> {
    target
        .vertices()
        .map(|v| {
            let p = xform.transform_point3(DVec3::from_array(target.position(v)));
            (target.id(v), p)
        })
        .collect()
}

/// Precomputes target edges transformed by `xform`.
pub fn collect_snap_edges(target: &Mesh, xform: glam::DMat4) -> Vec<(String, DVec3, DVec3)> {
    target
        .edges()
        .map(|e| {
            let [a, b] = target.edge_vertices(e);
            let qa = xform.transform_point3(DVec3::from_array(target.position(a)));
            let qb = xform.transform_point3(DVec3::from_array(target.position(b)));
            (target.id(e), qa, qb)
        })
        .collect()
}

/// Precomputes triangulated target faces transformed by `xform` once before snapping.
pub fn collect_snap_triangles(target: &Mesh, xform: glam::DMat4) -> Vec<SnapTriangle> {
    let tri = triangulate(target);
    tri.triangles
        .into_iter()
        .map(|corners| {
            let face = target.corner_face(corners[0]);
            let a = xform.transform_point3(DVec3::from_array(
                target.position(target.corner_vertex(corners[0])),
            ));
            let b = xform.transform_point3(DVec3::from_array(
                target.position(target.corner_vertex(corners[1])),
            ));
            let c = xform.transform_point3(DVec3::from_array(
                target.position(target.corner_vertex(corners[2])),
            ));
            SnapTriangle {
                id: target.id(face),
                a,
                b,
                c,
            }
        })
        .collect()
}

/// Finds the nearest vertex in a precomputed list, tie-breaking by smallest ID (byte order).
pub fn nearest_vertex_in(p: DVec3, vertices: &[(String, DVec3)]) -> Option<(DVec3, f64)> {
    let mut best: Option<(&str, DVec3, f64)> = None;
    for (id, q) in vertices {
        let d = (p - *q).length();
        let replace = match best {
            None => true,
            Some((best_id, _, best_d)) => {
                d < best_d || ((d - best_d).abs() == 0.0 && id.as_str() < best_id)
            }
        };
        if replace {
            best = Some((id.as_str(), *q, d));
        }
    }
    best.map(|(_, q, d)| (q, d))
}

/// Finds the nearest point on any precomputed edge segment, tie-breaking by smallest ID.
pub fn nearest_edge_in(p: DVec3, edges: &[(String, DVec3, DVec3)]) -> Option<(DVec3, f64)> {
    let mut best: Option<(&str, DVec3, f64)> = None;
    for (id, qa, qb) in edges {
        let q = closest_point_on_segment(p, *qa, *qb);
        let d = (p - q).length();
        let replace = match best {
            None => true,
            Some((best_id, _, best_d)) => {
                d < best_d || ((d - best_d).abs() == 0.0 && id.as_str() < best_id)
            }
        };
        if replace {
            best = Some((id.as_str(), q, d));
        }
    }
    best.map(|(_, q, d)| (q, d))
}

/// Finds the nearest point on any precomputed triangle, tie-breaking by smallest face ID.
pub fn nearest_face_in(p: DVec3, triangles: &[SnapTriangle]) -> Option<(DVec3, f64)> {
    let mut best: Option<(&str, DVec3, f64)> = None;
    for tri in triangles {
        let q = closest_point_on_triangle(p, tri.a, tri.b, tri.c);
        let d = (p - q).length();
        let replace = match best {
            None => true,
            Some((best_id, _, best_d)) => {
                d < best_d || ((d - best_d).abs() == 0.0 && tri.id.as_str() < best_id)
            }
        };
        if replace {
            best = Some((tri.id.as_str(), q, d));
        }
    }
    best.map(|(_, q, d)| (q, d))
}

/// Finds the nearest vertex in `target`, tie-breaking by smallest vertex ID (byte order).
pub fn nearest_vertex(p: DVec3, target: &Mesh) -> Option<(DVec3, f64)> {
    let verts = collect_snap_vertices(target, glam::DMat4::IDENTITY);
    nearest_vertex_in(p, &verts)
}

/// Finds the nearest point on any edge segment of `target`, tie-breaking by smallest edge ID.
pub fn nearest_edge_point(p: DVec3, target: &Mesh) -> Option<(DVec3, f64)> {
    let edges = collect_snap_edges(target, glam::DMat4::IDENTITY);
    nearest_edge_in(p, &edges)
}

/// Finds the nearest point on any triangulated face of `target`, tie-breaking by smallest face ID.
pub fn nearest_face_point(p: DVec3, target: &Mesh) -> Option<(DVec3, f64)> {
    let tris = collect_snap_triangles(target, glam::DMat4::IDENTITY);
    nearest_face_in(p, &tris)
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
