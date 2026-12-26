//! UV quality checker: islands, overlaps, bounds, distortion, density, and degenerate faces.
use super::islands::build_uv_islands;
use super::math::{
    AREA_EPS, OVERLAP_AREA_EPS, angle_distortion_deg, local_tri_frame, svd2_singular_values,
    tri_area_3d, tri_jacobian, tri_overlap_area_2d, tri_signed_area_2d,
};
use formora_core::mesh::topology::Mesh;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::BTreeSet;

const BOUNDS_EPS: f64 = 1e-9;

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct IslandStat {
    /// Deterministic 0-based UV island index sorted by minimum face index.
    pub index: usize,
    /// Number of faces in this island.
    pub faces: usize,
    /// Sum of unsigned UV triangle areas in this island.
    pub uv_area: f64,
    /// Sum of 3D triangle areas in m² in this island.
    pub area_3d: f64,
    /// Texel density in UV units per metre (`sqrt(uv_area / area_3d)`).
    pub density: f64,
    /// UV axis-aligned bounds `[min_u, min_v, max_u, max_v]`.
    pub bounds: [f64; 4],
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct UvCheckReport {
    /// Mesh asset ID.
    pub mesh: String,
    /// Checked UV layer name.
    pub layer: String,
    /// True when `overlap_pairs == 0` and `out_of_bounds == 0`.
    pub passed: bool,
    /// Number of UV islands.
    pub islands: usize,
    /// Total number of triangulated faces.
    pub triangles: usize,
    /// Sum of unsigned UV triangle areas.
    pub coverage: f64,
    /// Count of triangle pairs with intersection area > 1e-12.
    pub overlap_pairs: usize,
    /// Sum of pairwise intersection areas across all overlapping triangle pairs.
    pub overlap_area: f64,
    /// Count of corners outside `[0, 1]^2` beyond tolerance 1e-9.
    pub out_of_bounds: usize,
    /// Face IDs with triangles whose signed UV Jacobian determinant is negative.
    pub flipped_faces: Vec<String>,
    /// Face IDs with zero/degenerate 3D or UV triangle area.
    pub degenerate_faces: Vec<String>,
    /// Area-weighted mean scale-invariant area distortion `|s1_norm * s2_norm - 1|`.
    pub area_distortion: f64,
    /// Maximum per-triangle scale-invariant area distortion.
    pub max_area_distortion: f64,
    /// Area-weighted mean quasi-conformal angular distortion in degrees.
    pub angle_distortion_degrees: f64,
    /// Maximum per-triangle quasi-conformal angular distortion in degrees.
    pub max_angle_distortion_degrees: f64,
    /// Global texel density `sqrt(total_uv_area / total_3d_area)` in UV units per metre.
    pub density_mean: f64,
    /// Minimum per-island texel density.
    pub density_min: f64,
    /// Maximum per-island texel density.
    pub density_max: f64,
    /// Ratio `density_min / density_max` (1.0 when empty or uniform).
    pub density_ratio: f64,
    /// Per-island statistics sorted by island index.
    pub island_stats: Vec<IslandStat>,
}

struct TriRec {
    min_u: f64,
    max_u: f64,
    min_v: f64,
    max_v: f64,
    uv: [[f64; 2]; 3],
}

pub fn check_uvs(mesh: &Mesh, mesh_id: &str, layer: &str, uvs: &[[f64; 2]]) -> UvCheckReport {
    let islands = build_uv_islands(mesh, uvs);
    let mut face_to_island = vec![0usize; mesh.places(formora_core::mesh::topology::Domain::Face)];
    for (idx, isl) in islands.iter().enumerate() {
        for &f in &isl.faces {
            face_to_island[f.index()] = idx;
        }
    }

    let tri = crate::triangulate(mesh);
    let mut degenerate_set: BTreeSet<String> = BTreeSet::new();
    let mut flipped_set: BTreeSet<String> = BTreeSet::new();
    for diag in &tri.diagnostics {
        if diag.code == crate::DiagnosticCode::DegeneratePolygon {
            degenerate_set.insert(mesh.id(diag.face));
        }
    }

    let mut out_of_bounds = 0usize;
    for face in mesh.faces() {
        for corner in mesh.face_corners(face) {
            let [u, v] = uvs[corner.index()];
            let valid = (-BOUNDS_EPS..=1.0 + BOUNDS_EPS).contains(&u)
                && (-BOUNDS_EPS..=1.0 + BOUNDS_EPS).contains(&v);
            if !valid {
                out_of_bounds += 1;
            }
        }
    }

    let mut total_3d = 0.0;
    let mut total_uv = 0.0;
    let mut island_3d = vec![0.0; islands.len()];
    let mut island_uv = vec![0.0; islands.len()];
    let mut tri_recs: Vec<TriRec> = Vec::with_capacity(tri.triangles.len());
    let mut valid_samples: Vec<(f64, f64, f64, f64)> = Vec::new(); // (area3d, area_uv, s1, s2)

    for t in &tri.triangles {
        let face = mesh.corner_face(t[0]);
        let isl_idx = face_to_island[face.index()];
        let p0 = mesh.position(mesh.corner_vertex(t[0]));
        let p1 = mesh.position(mesh.corner_vertex(t[1]));
        let p2 = mesh.position(mesh.corner_vertex(t[2]));
        let uv0 = uvs[t[0].index()];
        let uv1 = uvs[t[1].index()];
        let uv2 = uvs[t[2].index()];

        let a3 = tri_area_3d(p0, p1, p2);
        let auv_signed = tri_signed_area_2d(uv0, uv1, uv2);
        let auv = auv_signed.abs();
        let finite = a3.is_finite() && auv.is_finite();
        if a3.is_finite() {
            island_3d[isl_idx] += a3;
            total_3d += a3;
        }
        if auv.is_finite() {
            island_uv[isl_idx] += auv;
            total_uv += auv;
        }

        if !finite || a3 <= AREA_EPS || auv <= AREA_EPS {
            degenerate_set.insert(mesh.id(face));
        } else {
            if let Some((x1, x2, y2)) = local_tri_frame(p0, p1, p2) {
                let jac = tri_jacobian(x1, x2, y2, uv0, uv1, uv2);
                let (s1, s2, det) = svd2_singular_values(jac);
                if det.is_finite() && det < -AREA_EPS {
                    flipped_set.insert(mesh.id(face));
                }
                if s1.is_finite() && s2.is_finite() {
                    valid_samples.push((a3, auv, s1, s2));
                }
            }
            let min_u = uv0[0].min(uv1[0]).min(uv2[0]);
            let max_u = uv0[0].max(uv1[0]).max(uv2[0]);
            let min_v = uv0[1].min(uv1[1]).min(uv2[1]);
            let max_v = uv0[1].max(uv1[1]).max(uv2[1]);
            tri_recs.push(TriRec {
                min_u,
                max_u,
                min_v,
                max_v,
                uv: [uv0, uv1, uv2],
            });
        }
    }

    // Sweep-and-prune exact triangle-triangle overlap area.
    tri_recs.sort_unstable_by(|a, b| {
        a.min_u
            .total_cmp(&b.min_u)
            .then_with(|| a.min_v.total_cmp(&b.min_v))
    });
    let mut overlap_pairs = 0usize;
    let mut overlap_area = 0.0;
    for i in 0..tri_recs.len() {
        let a = &tri_recs[i];
        for b in &tri_recs[(i + 1)..] {
            if b.min_u >= a.max_u {
                break;
            }
            if b.min_v >= a.max_v || a.min_v >= b.max_v {
                continue;
            }
            let area = tri_overlap_area_2d(a.uv, b.uv);
            if area > OVERLAP_AREA_EPS {
                overlap_pairs += 1;
                overlap_area += area;
            }
        }
    }

    // Scale-invariant distortion metrics normalized by global density `sqrt(total_uv / total_3d)`.
    let global_ratio = if total_3d > AREA_EPS && total_uv > AREA_EPS {
        total_uv / total_3d
    } else {
        1.0
    };
    let mut area_dist_sum = 0.0;
    let mut max_area_distortion = 0.0_f64;
    let mut angle_dist_sum = 0.0;
    let mut max_angle_distortion_degrees = 0.0_f64;
    let mut weight_sum = 0.0;

    for (a3, auv, s1, s2) in valid_samples {
        let ad = ((auv / a3) / global_ratio - 1.0).abs();
        let ang = angle_distortion_deg(s1, s2);
        area_dist_sum += ad * a3;
        angle_dist_sum += ang * a3;
        weight_sum += a3;
        max_area_distortion = max_area_distortion.max(ad);
        max_angle_distortion_degrees = max_angle_distortion_degrees.max(ang);
    }

    let finite_or_zero = |v: f64| if v.is_finite() { v } else { 0.0 };
    let total_uv = finite_or_zero(total_uv);
    let area_distortion = if weight_sum > AREA_EPS {
        finite_or_zero(area_dist_sum / weight_sum)
    } else {
        0.0
    };
    let max_area_distortion = finite_or_zero(max_area_distortion);
    let angle_distortion_degrees = if weight_sum > AREA_EPS {
        finite_or_zero(angle_dist_sum / weight_sum)
    } else {
        0.0
    };
    let max_angle_distortion_degrees = finite_or_zero(max_angle_distortion_degrees);

    let density_mean = if total_3d > AREA_EPS && total_uv > 0.0 {
        finite_or_zero(libm::sqrt(total_uv / total_3d))
    } else {
        0.0
    };
    let mut density_min = f64::INFINITY;
    let mut density_max = 0.0_f64;
    let mut island_stats = Vec::with_capacity(islands.len());
    for (idx, isl) in islands.iter().enumerate() {
        let i_uv = finite_or_zero(island_uv[idx]);
        let i_3d = finite_or_zero(island_3d[idx]);
        let d = if i_3d > AREA_EPS && i_uv > 0.0 {
            finite_or_zero(libm::sqrt(i_uv / i_3d))
        } else {
            0.0
        };
        if i_3d > AREA_EPS {
            density_min = density_min.min(d);
            density_max = density_max.max(d);
        }
        island_stats.push(IslandStat {
            index: idx,
            faces: isl.faces.len(),
            uv_area: i_uv,
            area_3d: i_3d,
            density: d,
            bounds: isl.bounds.map(finite_or_zero),
        });
    }
    if !density_min.is_finite() {
        density_min = 0.0;
    }
    let density_ratio = if density_max > AREA_EPS {
        density_min / density_max
    } else {
        1.0
    };

    let passed = overlap_pairs == 0 && out_of_bounds == 0;
    UvCheckReport {
        mesh: mesh_id.to_owned(),
        layer: layer.to_owned(),
        passed,
        islands: islands.len(),
        triangles: tri.triangles.len(),
        coverage: total_uv,
        overlap_pairs,
        overlap_area,
        out_of_bounds,
        flipped_faces: flipped_set.into_iter().collect(),
        degenerate_faces: degenerate_set.into_iter().collect(),
        area_distortion,
        max_area_distortion,
        angle_distortion_degrees,
        max_angle_distortion_degrees,
        density_mean,
        density_min,
        density_max,
        density_ratio,
        island_stats,
    }
}
