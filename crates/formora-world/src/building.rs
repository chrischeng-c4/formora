//! Procedural watertight closed manifold building generation with flat and gable roofs
//! and optional recessed modular door/window bays.
//! See `docs/water-road-building.md`.
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Domain, Mesh};
use formora_core::operation::Result;
use formora_core::water_road::{MAX_BUILDING_FLOORS, MIN_BUILDING_FLOORS};
use formora_mesh::check::FindingKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maximum permitted vertices in a building footprint polygon.
pub const MAX_FOOTPRINT_VERTICES: usize = 1024;
/// Maximum permitted recessed window bays per wall segment per floor.
pub const MAX_WINDOWS_PER_WALL: u32 = 64;

/// Roof style for procedural buildings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoofKind {
    #[default]
    Flat,
    Gable,
}

/// Optional modular door/window opening bay specification.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpeningsSpec {
    /// Add a recessed entrance door on the ground floor of the front wall. Defaults to false.
    #[serde(default)]
    pub door: bool,
    /// Recessed window bays per eligible wall segment per floor. Defaults to 0.
    #[serde(default)]
    pub windows_per_wall: u32,
    /// Door width in meters. Defaults to 1.2.
    pub door_width_m: Option<f64>,
    /// Door height in meters. Defaults to 2.2.
    pub door_height_m: Option<f64>,
    /// Window width in meters. Defaults to 1.2.
    pub window_width_m: Option<f64>,
    /// Window height in meters. Defaults to 1.2.
    pub window_height_m: Option<f64>,
    /// Window sill height above each floor slab in meters. Defaults to 0.9.
    pub window_sill_m: Option<f64>,
}

/// Result metrics computed from the generated closed manifold building mesh.
#[derive(Debug, Clone)]
pub struct BuiltBuilding {
    pub mesh: Mesh,
    pub volume_m3: f64,
    pub euler_characteristic: i64,
    pub non_manifold_edges: usize,
    pub vertex_count: usize,
    pub edge_count: usize,
    pub face_count: usize,
}

fn fp_err(path: impl Into<String>, message: impl Into<String>) -> Error {
    Error::new(Code::BuildingInvalidFootprint, path, message)
        .hint("provide a simple closed 2D polygon with at least 3 distinct non-collinear vertices")
}

fn param_err(path: impl Into<String>, message: impl Into<String>) -> Error {
    Error::new(Code::BuildingInvalidParameter, path, message)
}

fn signed_area_2d(poly: &[[f64; 2]]) -> f64 {
    let mut sum = 0.0_f64;
    let n = poly.len();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum
}

fn orient_2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn on_segment_2d(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> bool {
    let eps = 1e-9;
    p[0] >= a[0].min(b[0]) - eps
        && p[0] <= a[0].max(b[0]) + eps
        && p[1] >= a[1].min(b[1]) - eps
        && p[1] <= a[1].max(b[1]) + eps
}

fn segments_intersect_2d(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let eps = 1e-10;
    let o1 = orient_2d(a, b, c);
    let o2 = orient_2d(a, b, d);
    let o3 = orient_2d(c, d, a);
    let o4 = orient_2d(c, d, b);

    if ((o1 > eps && o2 < -eps) || (o1 < -eps && o2 > eps))
        && ((o3 > eps && o4 < -eps) || (o3 < -eps && o4 > eps))
    {
        return true;
    }
    if o1.abs() <= eps && on_segment_2d(a, b, c) {
        return true;
    }
    if o2.abs() <= eps && on_segment_2d(a, b, d) {
        return true;
    }
    if o3.abs() <= eps && on_segment_2d(c, d, a) {
        return true;
    }
    if o4.abs() <= eps && on_segment_2d(c, d, b) {
        return true;
    }
    false
}

/// Validates a 2D simple polygon footprint and normalizes winding to counter-clockwise (CCW).
pub fn validate_and_normalize_footprint(points: &[[f64; 2]]) -> Result<Vec<[f64; 2]>> {
    if points.len() < 3 {
        return Err(fp_err(
            "/footprint",
            format!("footprint has {} vertices, need at least 3", points.len()),
        ));
    }
    if points.len() > MAX_FOOTPRINT_VERTICES {
        return Err(fp_err(
            "/footprint",
            format!(
                "footprint has {} vertices, exceeding maximum {MAX_FOOTPRINT_VERTICES}",
                points.len()
            ),
        ));
    }
    for (i, p) in points.iter().enumerate() {
        if !p[0].is_finite() || !p[1].is_finite() {
            return Err(fp_err(
                format!("/footprint/{i}"),
                "footprint vertex coordinates must be finite",
            ));
        }
    }
    let n = points.len();
    for i in 0..n {
        let j = (i + 1) % n;
        let d = libm::hypot(points[j][0] - points[i][0], points[j][1] - points[i][1]);
        if d <= 1e-9 {
            return Err(fp_err(
                format!("/footprint/{j}"),
                format!("duplicate consecutive footprint vertex at index {j}"),
            ));
        }
    }
    for i in 0..n {
        for j in (i + 1)..n {
            let d = libm::hypot(points[j][0] - points[i][0], points[j][1] - points[i][1]);
            if d <= 1e-9 {
                return Err(fp_err(
                    format!("/footprint/{j}"),
                    format!("duplicate footprint vertex at indices {i} and {j}"),
                ));
            }
        }
    }
    let area = signed_area_2d(points);
    if area.abs() <= 1e-9 {
        return Err(fp_err(
            "/footprint",
            "footprint polygon is collinear or has zero area",
        ));
    }

    // Check every pair of non-adjacent edges for intersection or overlap.
    for i in 0..n {
        let a = points[i];
        let b = points[(i + 1) % n];
        for j in (i + 1)..n {
            let adjacent = j == i || j == (i + 1) % n || (j + 1) % n == i;
            if adjacent {
                continue;
            }
            let c = points[j];
            let d = points[(j + 1) % n];
            if segments_intersect_2d(a, b, c, d) {
                return Err(fp_err(
                    "/footprint",
                    format!(
                        "footprint edges {i}-{} and {j}-{} self-intersect",
                        (i + 1) % n,
                        (j + 1) % n
                    ),
                ));
            }
        }
    }

    let mut poly = points.to_vec();
    if area < 0.0 {
        poly.reverse();
    }
    Ok(poly)
}

#[derive(Debug, Clone, Copy)]
struct BayPlan {
    u0: f64,
    u1: f64,
    v0: f64,
    v1: f64,
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Computes signed enclosed volume of a consistently oriented closed mesh using exact triangulation.
pub fn mesh_signed_volume(mesh: &Mesh) -> f64 {
    let tri = formora_mesh::triangulate(mesh);
    let mut vol6 = 0.0_f64;
    for t in &tri.triangles {
        let p0 = mesh.position(mesh.corner_vertex(t[0]));
        let p1 = mesh.position(mesh.corner_vertex(t[1]));
        let p2 = mesh.position(mesh.corner_vertex(t[2]));
        vol6 += dot3(p0, cross3(p1, p2));
    }
    vol6 / 6.0
}

/// Builds a closed watertight manifold building mesh.
#[allow(clippy::too_many_arguments)]
pub fn build_building(
    footprint_raw: &[[f64; 2]],
    floors: u32,
    floor_height_m: f64,
    base_z: f64,
    roof: RoofKind,
    ridge_height_m: Option<f64>,
    wall_thickness_m: f64,
    openings: Option<&OpeningsSpec>,
    _seed: u64,
) -> Result<BuiltBuilding> {
    let fp = validate_and_normalize_footprint(footprint_raw)?;
    if !(MIN_BUILDING_FLOORS..=MAX_BUILDING_FLOORS).contains(&floors) {
        return Err(param_err(
            "/floors",
            format!(
                "floors must be in {MIN_BUILDING_FLOORS}..={MAX_BUILDING_FLOORS} (got {floors})"
            ),
        ));
    }
    if !floor_height_m.is_finite() || floor_height_m <= 0.0 {
        return Err(param_err(
            "/floor_height_m",
            "floor_height_m must be finite and positive",
        ));
    }
    if !base_z.is_finite() {
        return Err(param_err("/base_z", "base_z must be finite"));
    }
    if !wall_thickness_m.is_finite() || wall_thickness_m <= 0.0 {
        return Err(param_err(
            "/wall_thickness_m",
            "wall_thickness_m must be finite and positive",
        ));
    }

    let n = fp.len();
    let total_h = (floors as f64) * floor_height_m;
    let top_z = base_z + total_h;
    if !total_h.is_finite() || !top_z.is_finite() {
        return Err(param_err(
            "/floor_height_m",
            "total building height or top elevation overflows finite f64",
        ));
    }

    let ridge_h = match roof {
        RoofKind::Flat => 0.0,
        RoofKind::Gable => {
            let rh = if let Some(rh) = ridge_height_m {
                if !rh.is_finite() || rh <= 0.0 {
                    return Err(param_err(
                        "/ridge_height_m",
                        "ridge_height_m must be finite and positive for gable roofs",
                    ));
                }
                rh
            } else {
                let mut min_x = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_y = f64::NEG_INFINITY;
                for p in &fp {
                    min_x = min_x.min(p[0]);
                    max_x = max_x.max(p[0]);
                    min_y = min_y.min(p[1]);
                    max_y = max_y.max(p[1]);
                }
                let short_side = (max_x - min_x).min(max_y - min_y);
                (short_side * 0.35).max(0.5)
            };
            if !(top_z + rh).is_finite() {
                return Err(param_err(
                    "/ridge_height_m",
                    "gable ridge elevation overflows finite f64",
                ));
            }
            rh
        }
    };

    // Resolve optional openings per wall edge.
    let spec = openings.cloned().unwrap_or_default();
    if spec.windows_per_wall > MAX_WINDOWS_PER_WALL {
        return Err(param_err(
            "/openings/windows_per_wall",
            format!(
                "windows_per_wall {} exceeds maximum {MAX_WINDOWS_PER_WALL}",
                spec.windows_per_wall
            ),
        ));
    }
    let door_w = spec.door_width_m.unwrap_or(1.2);
    let door_h = spec.door_height_m.unwrap_or(2.2);
    let win_w = spec.window_width_m.unwrap_or(1.2);
    let win_h = spec.window_height_m.unwrap_or(1.2);
    let win_sill = spec.window_sill_m.unwrap_or(0.9);
    if !door_w.is_finite()
        || door_w <= 0.0
        || !door_h.is_finite()
        || door_h <= 0.0
        || !win_w.is_finite()
        || win_w <= 0.0
        || !win_h.is_finite()
        || win_h <= 0.0
        || !win_sill.is_finite()
        || win_sill < 0.0
    {
        return Err(param_err(
            "/openings",
            "opening dimensions must be finite and positive (window_sill_m >= 0)",
        ));
    }

    let has_openings = spec.door || spec.windows_per_wall > 0;

    // For each wall edge `i`, compute horizontal column intervals `[s0, s1]` in `[0, 1]`
    // shared across ALL floors so there are never any T-junctions.
    let mut edge_stations: Vec<Vec<f64>> = vec![vec![0.0, 1.0]; n];
    // Map `(edge_i, floor_f, col_k)` -> optional recessed bay inside `[0, 1]` of that column.
    let mut bays: BTreeMap<(usize, u32, usize), BayPlan> = BTreeMap::new();

    if has_openings {
        for i in 0..n {
            let a = fp[i];
            let b = fp[(i + 1) % n];
            let seg_len = libm::hypot(b[0] - a[0], b[1] - a[1]);
            let want_door =
                spec.door && i == 0 && seg_len >= door_w + 0.6 && floor_height_m >= door_h + 0.2;
            let want_wins = spec.windows_per_wall;
            let max_cols = if want_door {
                want_wins.max(1) as usize
            } else {
                want_wins as usize
            };
            if max_cols == 0 {
                continue;
            }
            let col_w = seg_len / (max_cols as f64);
            let mut stations = Vec::with_capacity(max_cols + 1);
            for k in 0..=max_cols {
                stations.push((k as f64) / (max_cols as f64));
            }
            edge_stations[i] = stations;

            for f in 0..floors {
                for k in 0..max_cols {
                    if want_door && f == 0 && k == 0 {
                        let margin_u = ((col_w - door_w) * 0.5).max(0.15) / col_w;
                        let u0 = margin_u.clamp(0.08, 0.4);
                        let u1 = (1.0 - margin_u).clamp(0.6, 0.92);
                        let v0 = 0.04;
                        let v1 = (door_h / floor_height_m).clamp(0.2, 0.9);
                        if u1 > u0 + 0.05 && v1 > v0 + 0.05 {
                            bays.insert((i, f, k), BayPlan { u0, u1, v0, v1 });
                        }
                    } else if want_wins > 0
                        && col_w >= win_w + 0.4
                        && floor_height_m >= win_sill + win_h + 0.2
                    {
                        let margin_u = ((col_w - win_w) * 0.5).max(0.15) / col_w;
                        let u0 = margin_u.clamp(0.08, 0.4);
                        let u1 = (1.0 - margin_u).clamp(0.6, 0.92);
                        let v0 = (win_sill / floor_height_m).clamp(0.08, 0.6);
                        let v1 = ((win_sill + win_h) / floor_height_m).clamp(v0 + 0.1, 0.92);
                        if u1 > u0 + 0.05 && v1 > v0 + 0.05 {
                            bays.insert((i, f, k), BayPlan { u0, u1, v0, v1 });
                        }
                    }
                }
            }
        }
    }

    // Build shared perimeter ring template `ring_xy` (preserving corner indices for gable roof).
    let mut ring_xy: Vec<[f64; 2]> = Vec::new();
    let mut corner_ring_idx: Vec<usize> = Vec::with_capacity(n);
    let mut edge_col_indices: Vec<Vec<(usize, usize)>> = Vec::with_capacity(n);
    for i in 0..n {
        let a = fp[i];
        let b = fp[(i + 1) % n];
        let start_idx = ring_xy.len();
        corner_ring_idx.push(start_idx);
        let stations = &edge_stations[i];
        let mut cols = Vec::with_capacity(stations.len() - 1);
        for &s in stations.iter().take(stations.len() - 1) {
            ring_xy.push([a[0] + (b[0] - a[0]) * s, a[1] + (b[1] - a[1]) * s]);
        }
        for k in 0..stations.len() - 1 {
            let i0 = start_idx + k;
            let i1 = if k + 1 < stations.len() - 1 {
                start_idx + k + 1
            } else if i + 1 < n {
                // next corner index will be ring_xy.len()
                ring_xy.len()
            } else {
                0
            };
            cols.push((i0, i1));
        }
        edge_col_indices.push(cols);
    }

    let ring_len = ring_xy.len();
    let mut positions: Vec<[f64; 3]> = Vec::with_capacity(ring_len * (floors as usize + 1));
    for f in 0..=floors {
        let z = base_z + (f as f64) * floor_height_m;
        for p in &ring_xy {
            positions.push([p[0], p[1], z]);
        }
    }
    let ring_v = |f: u32, idx: usize| -> u32 { ((f as usize) * ring_len + idx) as u32 };

    let mut faces: Vec<Vec<u32>> = Vec::new();

    // Bottom face (normal -Z): reversed CCW ring.
    faces.push((0..ring_len).rev().map(|i| ring_v(0, i)).collect());

    // Side walls (with optional recessed door/window bays).
    let safe_depth = wall_thickness_m.min(0.45);
    for f in 0..floors {
        for (i, cols) in edge_col_indices.iter().enumerate() {
            let a = fp[i];
            let b = fp[(i + 1) % n];
            let ex = b[0] - a[0];
            let ey = b[1] - a[1];
            let elen = libm::hypot(ex, ey).max(1e-12);
            // CCW outward normal points right of edge `(ex, ey)`: `(ey, -ex, 0)`.
            let nx = ey / elen;
            let ny = -ex / elen;

            for (k, &(r0, r1)) in cols.iter().enumerate() {
                let bl = ring_v(f, r0);
                let br = ring_v(f, r1);
                let tr = ring_v(f + 1, r1);
                let tl = ring_v(f + 1, r0);

                if let Some(bay) = bays.get(&(i, f, k)) {
                    let p_bl = positions[bl as usize];
                    let p_br = positions[br as usize];
                    let p_tr = positions[tr as usize];
                    let p_tl = positions[tl as usize];
                    let bilerp = |u: f64, v: f64| -> [f64; 3] {
                        let w00 = (1.0 - u) * (1.0 - v);
                        let w10 = u * (1.0 - v);
                        let w11 = u * v;
                        let w01 = (1.0 - u) * v;
                        [
                            w00 * p_bl[0] + w10 * p_br[0] + w11 * p_tr[0] + w01 * p_tl[0],
                            w00 * p_bl[1] + w10 * p_br[1] + w11 * p_tr[1] + w01 * p_tl[1],
                            w00 * p_bl[2] + w10 * p_br[2] + w11 * p_tr[2] + w01 * p_tl[2],
                        ]
                    };
                    let inset = |p: [f64; 3]| -> [f64; 3] {
                        [p[0] - nx * safe_depth, p[1] - ny * safe_depth, p[2]]
                    };
                    let base_idx = positions.len() as u32;
                    let q0 = bilerp(bay.u0, bay.v0);
                    let q1 = bilerp(bay.u1, bay.v0);
                    let q2 = bilerp(bay.u1, bay.v1);
                    let q3 = bilerp(bay.u0, bay.v1);
                    positions.push(q0);
                    positions.push(q1);
                    positions.push(q2);
                    positions.push(q3);
                    positions.push(inset(q0));
                    positions.push(inset(q1));
                    positions.push(inset(q2));
                    positions.push(inset(q3));
                    let i0 = base_idx;
                    let i1 = base_idx + 1;
                    let i2 = base_idx + 2;
                    let i3 = base_idx + 3;
                    let r_0 = base_idx + 4;
                    let r_1 = base_idx + 5;
                    let r_2 = base_idx + 6;
                    let r_3 = base_idx + 7;

                    // 4 outer frame quads.
                    faces.push(vec![bl, br, i1, i0]);
                    faces.push(vec![br, tr, i2, i1]);
                    faces.push(vec![tr, tl, i3, i2]);
                    faces.push(vec![tl, bl, i0, i3]);
                    // 4 reveal quads.
                    faces.push(vec![i0, i1, r_1, r_0]);
                    faces.push(vec![i1, i2, r_2, r_1]);
                    faces.push(vec![i2, i3, r_3, r_2]);
                    faces.push(vec![i3, i0, r_0, r_3]);
                    // Recessed back quad.
                    faces.push(vec![r_0, r_1, r_2, r_3]);
                } else {
                    faces.push(vec![bl, br, tr, tl]);
                }
            }
        }
    }

    // Roof cap (matching the exact top ring vertices so there are no T-junctions).
    match roof {
        RoofKind::Flat => {
            faces.push((0..ring_len).map(|i| ring_v(floors, i)).collect());
        }
        RoofKind::Gable if n == 4 => {
            // Identify the shorter pair of opposite edges as gable ends.
            let len01 = libm::hypot(fp[1][0] - fp[0][0], fp[1][1] - fp[0][1]);
            let len12 = libm::hypot(fp[2][0] - fp[1][0], fp[2][1] - fp[1][1]);
            let (e_a, e_b) = if len01 <= len12 { (0, 2) } else { (1, 3) };

            let ridge_mid = |edge_i: usize| -> [f64; 3] {
                let p0 = fp[edge_i];
                let p1 = fp[(edge_i + 1) % 4];
                [
                    0.5 * (p0[0] + p1[0]),
                    0.5 * (p0[1] + p1[1]),
                    top_z + ridge_h,
                ]
            };
            let ra = positions.len() as u32;
            positions.push(ridge_mid(e_a));
            let rb = positions.len() as u32;
            positions.push(ridge_mid(e_b));

            // Collect top-ring chain vertices for each of the 4 sides.
            let chain = |edge_i: usize| -> Vec<u32> {
                let mut v = Vec::new();
                let cols = &edge_col_indices[edge_i];
                for (k, &(r0, r1)) in cols.iter().enumerate() {
                    if k == 0 {
                        v.push(ring_v(floors, r0));
                    }
                    v.push(ring_v(floors, r1));
                }
                v
            };

            let c_a = chain(e_a);
            let c_eave1 = chain((e_a + 1) % 4);
            let c_b = chain(e_b);
            let c_eave2 = chain((e_b + 1) % 4);

            // Gable end triangles/fans.
            let mut gable_a = c_a;
            gable_a.push(ra);
            faces.push(gable_a);

            let mut gable_b = c_b;
            gable_b.push(rb);
            faces.push(gable_b);

            // Roof slope faces connecting each eave chain to the ridge edge [ra, rb].
            let mut slope1 = c_eave1;
            slope1.push(rb);
            slope1.push(ra);
            faces.push(slope1);

            let mut slope2 = c_eave2;
            slope2.push(ra);
            slope2.push(rb);
            faces.push(slope2);
        }
        RoofKind::Gable => {
            // General N-gon: check star-convexity around centroid for a hip/tent peak fan.
            let mut cx = 0.0_f64;
            let mut cy = 0.0_f64;
            for p in &fp {
                cx += p[0];
                cy += p[1];
            }
            cx /= n as f64;
            cy /= n as f64;
            let star_convex = (0..n).all(|i| orient_2d(fp[i], fp[(i + 1) % n], [cx, cy]) > 1e-6);
            if star_convex {
                let peak = positions.len() as u32;
                positions.push([cx, cy, top_z + ridge_h]);
                for i in 0..ring_len {
                    let j = (i + 1) % ring_len;
                    faces.push(vec![ring_v(floors, i), ring_v(floors, j), peak]);
                }
            } else {
                // Non-star-convex fallback preserves closed watertight manifold topology.
                faces.push((0..ring_len).map(|i| ring_v(floors, i)).collect());
            }
        }
    }

    let mesh = Mesh::from_faces(&positions, &faces)
        .map_err(|e| param_err("", format!("failed to build building mesh: {e}")))?;
    let vertex_count = mesh.count(Domain::Vertex);
    let edge_count = mesh.count(Domain::Edge);
    let face_count = mesh.count(Domain::Face);
    let euler_characteristic = vertex_count as i64 - edge_count as i64 + face_count as i64;
    let report = formora_mesh::check::validate(&mesh, 64);
    let non_manifold_edges = report
        .findings
        .iter()
        .filter(|f| f.kind == FindingKind::NonManifoldEdge)
        .count();
    let volume_m3 = mesh_signed_volume(&mesh);

    Ok(BuiltBuilding {
        mesh,
        volume_m3,
        euler_characteristic,
        non_manifold_edges,
        vertex_count,
        edge_count,
        face_count,
    })
}
