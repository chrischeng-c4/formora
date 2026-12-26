//! Clean-room deterministic volumetric XPBD soft-body solver (Müller et al., 2007;
//! Macklin et al., 2016; Müller et al., 2020). Uses an alternating 5-tetrahedra voxel lattice
//! coupled to a closed manifold triangle surface, reusing `#168` graph coloring, distance
//! constraint solving, turbulence, and external collider projection.
use crate::cloth::collision::{ColliderObstacle, resolve_external_colliders};
use crate::cloth::xpbd::{
    DistanceConstraint, color_constraints, signed_volume, solve_distance_colors, turbulence_sample,
};
use crate::{Field, FieldKind};
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::softbody::{MAX_SOFTBODY_VERTICES, SoftBodyConfig};
use glam::{DMat3, DVec3};
use std::collections::{BTreeMap, BTreeSet};

const CONSTRAINT_ITERS: usize = 3;
const DIRECT_BIND_EPS: f64 = 1e-10;
const EDGE_MAX_COMPLIANCE: f64 = 1e-3;
const VOL_MAX_COMPLIANCE: f64 = 1e-2;

/// Tetrahedral volume constraint storing 4 lattice node indices and exact rest signed volume.
#[derive(Clone, Copy)]
pub struct TetVolumeConstraint {
    pub nodes: [usize; 4],
    pub rest_volume: f64,
    pub compliance: f64,
}

/// Coupling from a closed surface vertex to the internal tetrahedral lattice.
#[derive(Clone, Copy)]
pub enum SurfaceBinding {
    Direct(usize),
    Bary {
        nodes: [usize; 4],
        weights: [f64; 4],
    },
}

/// Signed volume of a single tetrahedron `(p0, p1, p2, p3)`.
#[inline]
pub fn tet_signed_volume(p0: DVec3, p1: DVec3, p2: DVec3, p3: DVec3) -> f64 {
    (p1 - p0).dot((p2 - p0).cross(p3 - p0)) / 6.0
}

/// Verifies that `(vertices, triangles)` defines a closed, orientable, non-degenerate
/// 2-manifold surface with nonzero enclosed volume.
pub fn check_closed_manifold(
    vertices: &[DVec3],
    triangles: &[[usize; 3]],
    path: &str,
) -> Result<()> {
    let err = |msg: String| {
        Error::new(Code::SoftbodyNonManifold, path, msg)
            .hint("provide a closed, orientable, manifold triangle mesh with nonzero volume")
    };
    if vertices.is_empty() || triangles.is_empty() {
        return Err(err("mesh has no vertices or triangles".into()));
    }

    let mut undirected: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut directed: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut vertex_links: BTreeMap<usize, Vec<(usize, usize)>> = BTreeMap::new();

    for (ti, &[a, b, c]) in triangles.iter().enumerate() {
        if a >= vertices.len() || b >= vertices.len() || c >= vertices.len() {
            return Err(err(format!(
                "triangle {ti} references out-of-bounds vertex"
            )));
        }
        if a == b || b == c || c == a {
            return Err(err(format!("triangle {ti} is degenerate")));
        }
        let area2 = (vertices[b] - vertices[a])
            .cross(vertices[c] - vertices[a])
            .length();
        if !area2.is_finite() || area2 <= 1e-18 {
            return Err(err(format!("triangle {ti} has zero area")));
        }
        for (u, v, opp_a, opp_b) in [(a, b, b, c), (b, c, c, a), (c, a, a, b)] {
            let key = if u < v { (u, v) } else { (v, u) };
            *undirected.entry(key).or_insert(0) += 1;
            *directed.entry((u, v)).or_insert(0) += 1;
            vertex_links.entry(u).or_default().push((opp_a, opp_b));
        }
    }

    for (&(u, v), &count) in &undirected {
        if count == 1 {
            return Err(err(format!("mesh has open boundary edge ({u}, {v})")));
        }
        if count != 2 {
            return Err(err(format!(
                "mesh has non-manifold edge ({u}, {v}) shared by {count} triangles"
            )));
        }
    }
    for (&(u, v), &count) in &directed {
        if count != 1 {
            return Err(err(format!(
                "mesh has inconsistent winding along directed edge ({u}, {v})"
            )));
        }
        if directed.get(&(v, u)).copied() != Some(1) {
            return Err(err(format!(
                "mesh edge ({u}, {v}) lacks matching opposite half-edge"
            )));
        }
    }

    // Check every vertex link forms a single simple cycle (catches pinched bow-tie vertices).
    for (&v, edges) in &vertex_links {
        let mut next: BTreeMap<usize, usize> = BTreeMap::new();
        for &(from, to) in edges {
            if next.insert(from, to).is_some() {
                return Err(err(format!("vertex {v} is non-manifold (pinched fan)")));
            }
        }
        let Some(&start) = next.keys().next() else {
            continue;
        };
        let mut visited = 0usize;
        let mut cur = start;
        while visited <= next.len() {
            visited += 1;
            match next.get(&cur) {
                Some(&n) if n == start => break,
                Some(&n) => cur = n,
                None => {
                    return Err(err(format!("vertex {v} has open fan")));
                }
            }
        }
        if visited != next.len() {
            return Err(err(format!(
                "vertex {v} is non-manifold (disconnected incident fans)"
            )));
        }
    }

    let vol = signed_volume(vertices, triangles);
    if !vol.is_finite() || vol.abs() <= 1e-12 {
        return Err(err("mesh has zero or non-finite enclosed volume".into()));
    }
    Ok(())
}

/// Exact signed solid-angle winding number of a closed mesh around query point `p`
/// (van Oosterom & Strackee, 1983). Returns `~ ±1.0` inside and `~ 0.0` outside.
fn solid_angle_winding(p: DVec3, vertices: &[DVec3], triangles: &[[usize; 3]]) -> f64 {
    let mut sum = 0.0;
    for &[ia, ib, ic] in triangles {
        let a = vertices[ia] - p;
        let b = vertices[ib] - p;
        let c = vertices[ic] - p;
        let la = a.length();
        let lb = b.length();
        let lc = c.length();
        if la <= 1e-12 || lb <= 1e-12 || lc <= 1e-12 {
            return 1.0;
        }
        let num = a.dot(b.cross(c));
        let den = la * lb * lc + a.dot(b) * lc + b.dot(c) * la + c.dot(a) * lb;
        sum += 2.0 * libm::atan2(num, den);
    }
    sum / (4.0 * std::f64::consts::PI)
}

/// Conservative triangle-vs-AABB overlap test via Separating Axis Theorem.
fn tri_overlaps_box(a: DVec3, b: DVec3, c: DVec3, box_min: DVec3, box_max: DVec3) -> bool {
    let center = (box_min + box_max) * 0.5;
    let half = (box_max - box_min) * 0.5 + DVec3::splat(1e-9);
    let v0 = a - center;
    let v1 = b - center;
    let v2 = c - center;

    // 3 box face axes.
    if v0.x.min(v1.x.min(v2.x)) > half.x || v0.x.max(v1.x.max(v2.x)) < -half.x {
        return false;
    }
    if v0.y.min(v1.y.min(v2.y)) > half.y || v0.y.max(v1.y.max(v2.y)) < -half.y {
        return false;
    }
    if v0.z.min(v1.z.min(v2.z)) > half.z || v0.z.max(v1.z.max(v2.z)) < -half.z {
        return false;
    }

    let e0 = v1 - v0;
    let e1 = v2 - v1;
    let e2 = v0 - v2;

    // Triangle normal axis.
    let normal = e0.cross(e1);
    let r = half.x * normal.x.abs() + half.y * normal.y.abs() + half.z * normal.z.abs();
    let d = normal.dot(v0);
    if d.abs() > r {
        return false;
    }

    // 9 edge cross-product axes.
    for axis in [
        DVec3::new(0.0, -e0.z, e0.y),
        DVec3::new(0.0, -e1.z, e1.y),
        DVec3::new(0.0, -e2.z, e2.y),
        DVec3::new(e0.z, 0.0, -e0.x),
        DVec3::new(e1.z, 0.0, -e1.x),
        DVec3::new(e2.z, 0.0, -e2.x),
        DVec3::new(-e0.y, e0.x, 0.0),
        DVec3::new(-e1.y, e1.x, 0.0),
        DVec3::new(-e2.y, e2.x, 0.0),
    ] {
        let p0 = axis.dot(v0);
        let p1 = axis.dot(v1);
        let p2 = axis.dot(v2);
        let rad = half.x * axis.x.abs() + half.y * axis.y.abs() + half.z * axis.z.abs();
        if p0.min(p1.min(p2)) > rad || p0.max(p1.max(p2)) < -rad {
            return false;
        }
    }
    true
}

/// Checks the grid node count limit BEFORE allocating any lattice buffers.
pub fn check_lattice_node_limit(
    vertices: &[DVec3],
    resolution: u32,
) -> Result<(DVec3, DVec3, [usize; 3])> {
    let mut min_p = DVec3::splat(f64::INFINITY);
    let mut max_p = DVec3::splat(f64::NEG_INFINITY);
    for &p in vertices {
        min_p = min_p.min(p);
        max_p = max_p.max(p);
    }
    let ext = max_p - min_p;
    let max_ext = ext.x.max(ext.y.max(ext.z));
    if !max_ext.is_finite() || max_ext <= 1e-12 {
        return Err(Error::new(
            Code::SoftbodyNonManifold,
            "/entity",
            "mesh bounding box has zero extent",
        ));
    }
    let h = max_ext / (resolution as f64);
    let dim = |e: f64| -> usize {
        let raw = libm::ceil((e / h) - 1e-9);
        if raw.is_finite() && raw >= 1.0 {
            raw as usize
        } else {
            1
        }
    };
    let nx = dim(ext.x);
    let ny = dim(ext.y);
    let nz = dim(ext.z);
    let total = (nx + 1)
        .checked_mul(ny + 1)
        .and_then(|v| v.checked_mul(nz + 1));
    match total {
        Some(n) if n <= MAX_SOFTBODY_VERTICES => Ok((min_p, max_p, [nx, ny, nz])),
        Some(n) => Err(
            Error::new(
                Code::SoftbodyLimitExceeded,
                "/resolution",
                format!(
                    "soft-body lattice requires {n} internal vertices ({}x{}x{}), exceeding limit of {MAX_SOFTBODY_VERTICES}",
                    nx + 1,
                    ny + 1,
                    nz + 1
                ),
            )
            .hint("reduce resolution so the internal lattice stays within 100,000 vertices"),
        ),
        None => Err(
            Error::new(
                Code::SoftbodyLimitExceeded,
                "/resolution",
                "soft-body lattice vertex count overflows usize",
            )
            .hint("reduce resolution"),
        ),
    }
}

fn solve_tet_volume_one(
    c: TetVolumeConstraint,
    lambda_prev: f64,
    positions: &[DVec3],
    inv_masses: &[f64],
    alpha_scale: f64,
) -> ([DVec3; 4], f64) {
    let [i0, i1, i2, i3] = c.nodes;
    let w0 = inv_masses[i0];
    let w1 = inv_masses[i1];
    let w2 = inv_masses[i2];
    let w3 = inv_masses[i3];
    if w0 + w1 + w2 + w3 <= 0.0 {
        return ([DVec3::ZERO; 4], lambda_prev);
    }
    let p0 = positions[i0];
    let e1 = positions[i1] - p0;
    let e2 = positions[i2] - p0;
    let e3 = positions[i3] - p0;
    let g1 = e2.cross(e3) * (1.0 / 6.0);
    let g2 = e3.cross(e1) * (1.0 / 6.0);
    let g3 = e1.cross(e2) * (1.0 / 6.0);
    let g0 = -(g1 + g2 + g3);

    let current_vol = e1.dot(g1);
    let constraint = current_vol - c.rest_volume;
    if constraint == 0.0 && lambda_prev == 0.0 {
        return ([DVec3::ZERO; 4], 0.0);
    }
    let w_sum = w0 * g0.length_squared()
        + w1 * g1.length_squared()
        + w2 * g2.length_squared()
        + w3 * g3.length_squared();
    let alpha_tilde = c.compliance * alpha_scale;
    let denom = w_sum + alpha_tilde;
    if denom <= 1e-24 {
        return ([DVec3::ZERO; 4], lambda_prev);
    }
    let dlambda = (-constraint - alpha_tilde * lambda_prev) / denom;
    (
        [
            g0 * (w0 * dlambda),
            g1 * (w1 * dlambda),
            g2 * (w2 * dlambda),
            g3 * (w3 * dlambda),
        ],
        lambda_prev + dlambda,
    )
}

fn solve_tet_volume_colors(
    constraints: &[TetVolumeConstraint],
    colors: &[Vec<usize>],
    lambdas: &mut [f64],
    positions: &mut [DVec3],
    inv_masses: &[f64],
    alpha_scale: f64,
    threads: usize,
) {
    for color in colors {
        if color.is_empty() {
            continue;
        }
        if threads > 1 && color.len() >= 32 {
            let chunk_count = threads.min(color.len());
            let chunk_size = color.len().div_ceil(chunk_count);
            let pos_ref: &[DVec3] = positions;
            let lam_ref: &[f64] = lambdas;
            let results: Vec<Vec<(usize, [DVec3; 4], f64)>> = std::thread::scope(|scope| {
                let handles: Vec<_> = color
                    .chunks(chunk_size)
                    .map(|chunk| {
                        scope.spawn(move || {
                            let mut out = Vec::with_capacity(chunk.len());
                            for &ci in chunk {
                                let (deltas, new_lam) = solve_tet_volume_one(
                                    constraints[ci],
                                    lam_ref[ci],
                                    pos_ref,
                                    inv_masses,
                                    alpha_scale,
                                );
                                out.push((ci, deltas, new_lam));
                            }
                            out
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_default())
                    .collect()
            });
            for chunk in results {
                for (ci, deltas, new_lam) in chunk {
                    let nodes = constraints[ci].nodes;
                    for k in 0..4 {
                        positions[nodes[k]] += deltas[k];
                    }
                    lambdas[ci] = new_lam;
                }
            }
        } else {
            for &ci in color {
                let nodes = constraints[ci].nodes;
                let (deltas, new_lam) = solve_tet_volume_one(
                    constraints[ci],
                    lambdas[ci],
                    positions,
                    inv_masses,
                    alpha_scale,
                );
                for k in 0..4 {
                    positions[nodes[k]] += deltas[k];
                }
                lambdas[ci] = new_lam;
            }
        }
    }
}

/// Barycentric coordinates of point `p` with respect to tetrahedron `(p0, p1, p2, p3)`.
fn tet_barycentric(p: DVec3, p0: DVec3, p1: DVec3, p2: DVec3, p3: DVec3) -> Option<[f64; 4]> {
    let m = DMat3::from_cols(p1 - p0, p2 - p0, p3 - p0);
    let det = m.determinant();
    if det.abs() <= 1e-18 {
        return None;
    }
    let w123 = m.inverse() * (p - p0);
    let w0 = 1.0 - w123.x - w123.y - w123.z;
    Some([w0, w123.x, w123.y, w123.z])
}

/// Stateful deterministic volumetric XPBD soft-body solver.
pub struct SoftBodySolver {
    pub config: SoftBodyConfig,
    pub surface_rest: Vec<DVec3>,
    pub surface_triangles: Vec<[usize; 3]>,
    pub initial_signed_volume: f64,
    pub surface_bindings: Vec<SurfaceBinding>,
    pub positions: Vec<DVec3>,
    pub velocities: Vec<DVec3>,
    pub masses: Vec<f64>,
    pub inv_masses: Vec<f64>,
    pub total_mass: f64,
    pub edges: Vec<DistanceConstraint>,
    pub edge_colors: Vec<Vec<usize>>,
    pub tets: Vec<TetVolumeConstraint>,
    pub tet_colors: Vec<Vec<usize>>,
    pub sim_time: f64,
    contact_normals: Vec<Option<DVec3>>,
}

impl SoftBodySolver {
    /// Builds a deterministic volumetric XPBD soft-body solver from a closed manifold surface mesh.
    pub fn new(
        config: SoftBodyConfig,
        surface_rest: Vec<DVec3>,
        surface_triangles: Vec<[usize; 3]>,
    ) -> Result<Self> {
        check_closed_manifold(&surface_rest, &surface_triangles, "/entity")?;
        let (min_p, max_p, [nx, ny, nz]) =
            check_lattice_node_limit(&surface_rest, config.resolution)?;
        let ext = max_p - min_p;
        let hx = ext.x / (nx as f64);
        let hy = ext.y / (ny as f64);
        let hz = ext.z / (nz as f64);

        let grid_pos = |ix: usize, iy: usize, iz: usize| -> DVec3 {
            DVec3::new(
                min_p.x + (ix as f64) * hx,
                min_p.y + (iy as f64) * hy,
                min_p.z + (iz as f64) * hz,
            )
        };
        let grid_idx =
            |ix: usize, iy: usize, iz: usize| -> usize { (iz * (ny + 1) + iy) * (nx + 1) + ix };

        // Precompute triangle AABBs for fast surface intersection checks.
        let tri_aabbs: Vec<(DVec3, DVec3, DVec3, DVec3, DVec3)> = surface_triangles
            .iter()
            .map(|&[a, b, c]| {
                let pa = surface_rest[a];
                let pb = surface_rest[b];
                let pc = surface_rest[c];
                let tmin = pa.min(pb.min(pc));
                let tmax = pa.max(pb.max(pc));
                (pa, pb, pc, tmin, tmax)
            })
            .collect();

        // Collect active voxel cells and subdivide each into 5 alternating-parity tetrahedra.
        let mut raw_tets: Vec<[usize; 4]> = Vec::new();
        let mut active_grid: BTreeSet<usize> = BTreeSet::new();

        for iz in 0..nz {
            for iy in 0..ny {
                for ix in 0..nx {
                    let bmin = grid_pos(ix, iy, iz);
                    let bmax = grid_pos(ix + 1, iy + 1, iz + 1);
                    let center = (bmin + bmax) * 0.5;
                    let touches_surface = tri_aabbs.iter().any(|&(pa, pb, pc, tmin, tmax)| {
                        tmin.x <= bmax.x + 1e-9
                            && tmax.x >= bmin.x - 1e-9
                            && tmin.y <= bmax.y + 1e-9
                            && tmax.y >= bmin.y - 1e-9
                            && tmin.z <= bmax.z + 1e-9
                            && tmax.z >= bmin.z - 1e-9
                            && tri_overlaps_box(pa, pb, pc, bmin, bmax)
                    });
                    let inside = if touches_surface {
                        true
                    } else {
                        solid_angle_winding(center, &surface_rest, &surface_triangles).abs() > 0.5
                    };
                    if !inside {
                        continue;
                    }

                    let c000 = grid_idx(ix, iy, iz);
                    let c100 = grid_idx(ix + 1, iy, iz);
                    let c010 = grid_idx(ix, iy + 1, iz);
                    let c110 = grid_idx(ix + 1, iy + 1, iz);
                    let c001 = grid_idx(ix, iy, iz + 1);
                    let c101 = grid_idx(ix + 1, iy, iz + 1);
                    let c011 = grid_idx(ix, iy + 1, iz + 1);
                    let c111 = grid_idx(ix + 1, iy + 1, iz + 1);

                    // Alternating 5-tet decomposition ensures neighboring faces share exact diagonals.
                    let cell_tets = if (ix + iy + iz) % 2 == 0 {
                        [
                            [c000, c100, c010, c001],
                            [c100, c110, c010, c111],
                            [c100, c001, c101, c111],
                            [c010, c111, c011, c001],
                            [c100, c010, c001, c111],
                        ]
                    } else {
                        [
                            [c100, c110, c000, c101],
                            [c000, c110, c010, c011],
                            [c000, c001, c101, c011],
                            [c110, c101, c111, c011],
                            [c000, c101, c110, c011],
                        ]
                    };

                    for tet in cell_tets {
                        for &g in &tet {
                            active_grid.insert(g);
                        }
                        raw_tets.push(tet);
                    }
                }
            }
        }

        if raw_tets.is_empty() || active_grid.is_empty() {
            return Err(Error::new(
                Code::SoftbodyNonManifold,
                "/entity",
                "could not generate interior tetrahedral lattice for mesh",
            ));
        }

        // Compact active lattice nodes in deterministic sorted grid order.
        let mut grid_to_local: BTreeMap<usize, usize> = BTreeMap::new();
        let mut positions: Vec<DVec3> = Vec::with_capacity(active_grid.len());
        let mut coord_to_node: BTreeMap<(usize, usize, usize), usize> = BTreeMap::new();
        let stride_z = (nx + 1) * (ny + 1);
        for g in active_grid {
            let iz = g / stride_z;
            let rem = g % stride_z;
            let iy = rem / (nx + 1);
            let ix = rem % (nx + 1);
            let local_idx = positions.len();
            grid_to_local.insert(g, local_idx);
            coord_to_node.insert((ix, iy, iz), local_idx);
            positions.push(grid_pos(ix, iy, iz));
        }
        let n = positions.len();
        let velocities = vec![DVec3::ZERO; n];

        let edge_compliance =
            (1.0 - config.stiffness) * (1.0 - config.stiffness) * EDGE_MAX_COMPLIANCE;
        let tet_compliance = if config.volume_preservation >= 1.0 {
            0.0
        } else {
            (1.0 - config.volume_preservation)
                * (1.0 - config.volume_preservation)
                * VOL_MAX_COMPLIANCE
        };

        let mut tets = Vec::with_capacity(raw_tets.len());
        let mut edge_set: BTreeSet<(usize, usize)> = BTreeSet::new();
        let mut node_volumes = vec![0.0; n];
        let mut total_tet_vol = 0.0;

        for raw in raw_tets {
            let mut nodes = raw.map(|g| grid_to_local[&g]);
            let mut vol = tet_signed_volume(
                positions[nodes[0]],
                positions[nodes[1]],
                positions[nodes[2]],
                positions[nodes[3]],
            );
            if vol < 0.0 {
                nodes.swap(2, 3);
                vol = -vol;
            }
            if !vol.is_finite() || vol <= 1e-18 {
                continue;
            }
            total_tet_vol += vol;
            let quarter = vol * 0.25;
            for &ni in &nodes {
                node_volumes[ni] += quarter;
            }
            for i in 0..4 {
                for j in (i + 1)..4 {
                    let a = nodes[i];
                    let b = nodes[j];
                    let key = if a < b { (a, b) } else { (b, a) };
                    edge_set.insert(key);
                }
            }
            tets.push(TetVolumeConstraint {
                nodes,
                rest_volume: vol,
                compliance: tet_compliance,
            });
        }

        tets.sort_by_key(|t| t.nodes);
        if tets.is_empty() || total_tet_vol <= 1e-18 {
            return Err(Error::new(
                Code::SoftbodyNonManifold,
                "/entity",
                "generated tetrahedral lattice has zero volume",
            ));
        }

        let mass_per_vol = config.mass / total_tet_vol;
        let min_mass = 1e-10;
        let mut masses = vec![0.0; n];
        let mut inv_masses = vec![0.0; n];
        let mut total_mass = 0.0;
        for i in 0..n {
            let m = (node_volumes[i] * mass_per_vol).max(min_mass);
            masses[i] = m;
            inv_masses[i] = 1.0 / m;
            total_mass += m;
        }

        let mut edges = Vec::with_capacity(edge_set.len());
        for (a, b) in edge_set {
            let rest_length = (positions[b] - positions[a]).length();
            if rest_length > 1e-12 {
                edges.push(DistanceConstraint {
                    a,
                    b,
                    rest_length,
                    compliance: edge_compliance,
                });
            }
        }

        let edge_colors = color_constraints(n, edges.iter().map(|c| [c.a, c.b]));
        let tet_colors = color_constraints(n, tets.iter().map(|c| c.nodes));

        // Couple closed surface vertices to exact lattice nodes or containing/nearest tetrahedra.
        let mut surface_bindings = Vec::with_capacity(surface_rest.len());
        for &sp in &surface_rest {
            // Fast check for exact grid corner hit.
            let ix = ((sp.x - min_p.x) / hx).round() as isize;
            let iy = ((sp.y - min_p.y) / hy).round() as isize;
            let iz = ((sp.z - min_p.z) / hz).round() as isize;
            let mut bound: Option<SurfaceBinding> = None;
            if ix >= 0
                && iy >= 0
                && iz >= 0
                && ix <= nx as isize
                && iy <= ny as isize
                && iz <= nz as isize
            {
                if let Some(&node) = coord_to_node.get(&(ix as usize, iy as usize, iz as usize)) {
                    if (positions[node] - sp).length() <= DIRECT_BIND_EPS {
                        bound = Some(SurfaceBinding::Direct(node));
                    }
                }
            }
            if bound.is_none() {
                // Search all tetrahedra for the best barycentric coordinate (max min-component).
                let mut best_score = f64::NEG_INFINITY;
                let mut best_binding = None;
                for tet in &tets {
                    let [i0, i1, i2, i3] = tet.nodes;
                    let p0 = positions[i0];
                    let p1 = positions[i1];
                    let p2 = positions[i2];
                    let p3 = positions[i3];
                    let tmin = p0.min(p1.min(p2.min(p3)));
                    let tmax = p0.max(p1.max(p2.max(p3)));
                    // Skip distant tetrahedra quickly once we already found an interior match.
                    if best_score >= -1e-6
                        && (sp.x < tmin.x - 1e-6
                            || sp.x > tmax.x + 1e-6
                            || sp.y < tmin.y - 1e-6
                            || sp.y > tmax.y + 1e-6
                            || sp.z < tmin.z - 1e-6
                            || sp.z > tmax.z + 1e-6)
                    {
                        continue;
                    }
                    if let Some(w) = tet_barycentric(sp, p0, p1, p2, p3) {
                        let min_w = w[0].min(w[1].min(w[2].min(w[3])));
                        if min_w > best_score {
                            best_score = min_w;
                            best_binding = Some(SurfaceBinding::Bary {
                                nodes: tet.nodes,
                                weights: w,
                            });
                            if min_w >= 0.0 {
                                break;
                            }
                        }
                    }
                }
                bound = best_binding;
            }
            let final_binding = bound.ok_or_else(|| {
                Error::new(
                    Code::SoftbodyNonManifold,
                    "/entity",
                    "failed to bind surface vertex to tetrahedral lattice",
                )
            })?;
            surface_bindings.push(final_binding);
        }

        let initial_signed_volume = signed_volume(&surface_rest, &surface_triangles);
        let contact_normals = vec![None; n];

        Ok(Self {
            config,
            surface_rest,
            surface_triangles,
            initial_signed_volume,
            surface_bindings,
            positions,
            velocities,
            masses,
            inv_masses,
            total_mass: total_mass.max(1e-8),
            edges,
            edge_colors,
            tets,
            tet_colors,
            sim_time: 0.0,
            contact_normals,
        })
    }

    /// Evaluates current closed-surface vertex positions in world space from the lattice.
    pub fn surface_positions(&self) -> Vec<DVec3> {
        self.surface_bindings
            .iter()
            .map(|b| match *b {
                SurfaceBinding::Direct(ni) => self.positions[ni],
                SurfaceBinding::Bary { nodes, weights } => {
                    self.positions[nodes[0]] * weights[0]
                        + self.positions[nodes[1]] * weights[1]
                        + self.positions[nodes[2]] * weights[2]
                        + self.positions[nodes[3]] * weights[3]
                }
            })
            .collect()
    }

    /// Exports current surface vertex positions as `[f64; 3]` array slice for cache output.
    pub fn surface_positions_array(&self) -> Vec<[f64; 3]> {
        self.surface_bindings
            .iter()
            .map(|b| match *b {
                SurfaceBinding::Direct(ni) => self.positions[ni].to_array(),
                SurfaceBinding::Bary { nodes, weights } => (self.positions[nodes[0]] * weights[0]
                    + self.positions[nodes[1]] * weights[1]
                    + self.positions[nodes[2]] * weights[2]
                    + self.positions[nodes[3]] * weights[3])
                    .to_array(),
            })
            .collect()
    }

    /// Advances the soft body by one frame (`step_seconds`) in `config.substeps` equal XPBD
    /// substeps. Produces bit-identical results for any `threads >= 1`.
    pub fn step_frame(
        &mut self,
        step_seconds: f64,
        gravity: DVec3,
        obstacles: &[ColliderObstacle],
        fields: &[Field],
        seed: u64,
        threads: usize,
    ) -> Result<()> {
        let substeps = self.config.substeps.max(1);
        let dt = step_seconds / (substeps as f64);
        let alpha_scale = 1.0 / (dt * dt);
        let frame_damp = (1.0 - self.config.damping).clamp(0.0, 1.0);
        let substep_damp = libm::pow(frame_damp, 1.0 / (substeps as f64));
        let n = self.positions.len();
        let mut prev_positions = vec![DVec3::ZERO; n];
        let mut forces = vec![DVec3::ZERO; n];
        let mut edge_lambdas = vec![0.0; self.edges.len()];
        let mut tet_lambdas = vec![0.0; self.tets.len()];
        let mut sorted_fields: Vec<&Field> = fields.iter().collect();
        sorted_fields.sort_by(|a, b| a.id.cmp(&b.id));
        let use_threads = threads.max(1);
        let margin = self.config.thickness;
        let use_volume = self.config.volume_preservation > 0.0;
        let global_vol_compliance = if self.config.volume_preservation >= 1.0 {
            0.0
        } else {
            (1.0 - self.config.volume_preservation)
                * (1.0 - self.config.volume_preservation)
                * VOL_MAX_COMPLIANCE
        };
        let has_bary_bindings = self
            .surface_bindings
            .iter()
            .any(|b| matches!(b, SurfaceBinding::Bary { .. }));

        for _ in 0..substeps {
            // 1. Accumulate deterministic gravity + force fields.
            for f in &mut forces {
                *f = DVec3::ZERO;
            }
            let mut total_drag = 0.0;
            for field in &sorted_fields {
                match field.kind {
                    FieldKind::Uniform { force } => {
                        let fvec = DVec3::from_array(force);
                        for (i, acc) in forces.iter_mut().enumerate() {
                            *acc += fvec * (self.masses[i] / self.total_mass);
                        }
                    }
                    FieldKind::Point {
                        position,
                        strength,
                        radius,
                    } => {
                        let origin = DVec3::from_array(position);
                        for (i, acc) in forces.iter_mut().enumerate() {
                            let d = self.positions[i] - origin;
                            let dist = d.length();
                            if dist <= 1e-12 || radius.is_some_and(|r| dist > r) {
                                continue;
                            }
                            *acc += (d / dist) * (strength * (self.masses[i] / self.total_mass));
                        }
                    }
                    FieldKind::Vortex {
                        position,
                        axis,
                        strength,
                        radius,
                    } => {
                        let origin = DVec3::from_array(position);
                        let axis_dir = DVec3::from_array(axis).normalize_or_zero();
                        if axis_dir.length_squared() > 0.5 {
                            for (i, acc) in forces.iter_mut().enumerate() {
                                let d = self.positions[i] - origin;
                                if radius.is_some_and(|r| d.length() > r) {
                                    continue;
                                }
                                let tan = axis_dir.cross(d);
                                let tlen = tan.length();
                                if tlen > 1e-12 {
                                    *acc += (tan / tlen)
                                        * (strength * (self.masses[i] / self.total_mass));
                                }
                            }
                        }
                    }
                    FieldKind::Turbulence {
                        strength,
                        size,
                        period,
                    } => {
                        for (i, acc) in forces.iter_mut().enumerate() {
                            let sample = turbulence_sample(
                                self.positions[i],
                                self.sim_time,
                                size,
                                period,
                                seed,
                            );
                            *acc += sample * (strength * (self.masses[i] / self.total_mass));
                        }
                    }
                    FieldKind::Drag { coefficient } => {
                        total_drag += coefficient.max(0.0);
                    }
                }
            }

            // 2. Predict positions (semi-implicit Euler).
            for i in 0..n {
                prev_positions[i] = self.positions[i];
                let mut vel = self.velocities[i] + (gravity + forces[i] * self.inv_masses[i]) * dt;
                if total_drag > 0.0 {
                    let k = total_drag * (self.masses[i] / self.total_mass) * self.inv_masses[i];
                    vel /= 1.0 + k * dt;
                }
                self.velocities[i] = vel;
                self.positions[i] += vel * dt;
            }

            // 3. Solve graph-colored XPBD edge + tetrahedral volume constraints.
            edge_lambdas.fill(0.0);
            tet_lambdas.fill(0.0);
            for _ in 0..CONSTRAINT_ITERS {
                solve_distance_colors(
                    &self.edges,
                    &self.edge_colors,
                    &mut edge_lambdas,
                    &mut self.positions,
                    &self.inv_masses,
                    alpha_scale,
                    use_threads,
                );
                if use_volume {
                    solve_tet_volume_colors(
                        &self.tets,
                        &self.tet_colors,
                        &mut tet_lambdas,
                        &mut self.positions,
                        &self.inv_masses,
                        alpha_scale,
                        use_threads,
                    );
                }
            }

            // 4. Project lattice nodes against external colliders.
            resolve_external_colliders(
                &mut self.positions,
                &prev_positions,
                &self.inv_masses,
                obstacles,
                margin,
                &mut self.contact_normals,
            );
            if has_bary_bindings {
                self.resolve_embedded_surface_colliders(obstacles, margin);
            }

            // 5. Global closed-surface volume projection holding grounded nodes fixed.
            if use_volume && self.initial_signed_volume.abs() > 1e-12 {
                self.solve_global_surface_volume(global_vol_compliance * alpha_scale);
            }

            // 6. Final non-penetration pass so no vertex drops below any collider.
            if !obstacles.is_empty() {
                resolve_external_colliders(
                    &mut self.positions,
                    &prev_positions,
                    &self.inv_masses,
                    obstacles,
                    margin,
                    &mut self.contact_normals,
                );
                if has_bary_bindings {
                    self.resolve_embedded_surface_colliders(obstacles, margin);
                }
            }

            // 7. Update velocities and apply linear damping.
            for (i, &prev_p) in prev_positions.iter().enumerate() {
                let p = self.positions[i];
                if !p.is_finite() {
                    return Err(Error::new(
                        Code::SoftbodyInvalidValue,
                        "",
                        format!("soft-body solver diverged to non-finite position at node {i}"),
                    ));
                }
                self.velocities[i] = ((p - prev_p) / dt) * substep_damp;
            }
            self.sim_time += dt;
        }
        Ok(())
    }

    fn resolve_embedded_surface_colliders(&mut self, obstacles: &[ColliderObstacle], margin: f64) {
        if obstacles.is_empty() {
            return;
        }
        for _ in 0..2 {
            for b in &self.surface_bindings {
                let SurfaceBinding::Bary { nodes, weights } = *b else {
                    continue;
                };
                let p = self.positions[nodes[0]] * weights[0]
                    + self.positions[nodes[1]] * weights[1]
                    + self.positions[nodes[2]] * weights[2]
                    + self.positions[nodes[3]] * weights[3];
                let mut push = DVec3::ZERO;
                let mut hit = false;
                for obs in obstacles {
                    let (signed_d, normal) = obs.signed_distance_and_normal(p + push);
                    if signed_d < margin {
                        push += normal * (margin - signed_d);
                        hit = true;
                    }
                }
                if hit {
                    let w_sq = weights[0] * weights[0]
                        + weights[1] * weights[1]
                        + weights[2] * weights[2]
                        + weights[3] * weights[3];
                    if w_sq > 1e-12 {
                        for k in 0..4 {
                            self.positions[nodes[k]] += push * (weights[k] / w_sq);
                            self.contact_normals[nodes[k]] = self.contact_normals[nodes[k]]
                                .or_else(|| {
                                    let n = push.normalize_or_zero();
                                    (n.length_squared() > 0.5).then_some(n)
                                });
                        }
                    }
                }
            }
        }
    }

    fn solve_global_surface_volume(&mut self, alpha_tilde: f64) {
        let sign = if self.initial_signed_volume >= 0.0 {
            1.0
        } else {
            -1.0
        };
        let target_vol = self.initial_signed_volume.abs();
        let surf_pos = self.surface_positions();
        let current_vol = sign * signed_volume(&surf_pos, &self.surface_triangles);
        let constraint = current_vol - target_vol;
        if constraint.abs() <= 1e-13 {
            return;
        }
        let mut surf_grads = vec![DVec3::ZERO; surf_pos.len()];
        let scale = sign / 6.0;
        for &[a, b, c] in &self.surface_triangles {
            let pa = surf_pos[a];
            let pb = surf_pos[b];
            let pc = surf_pos[c];
            surf_grads[a] += pb.cross(pc) * scale;
            surf_grads[b] += pc.cross(pa) * scale;
            surf_grads[c] += pa.cross(pb) * scale;
        }
        let mut node_grads = vec![DVec3::ZERO; self.positions.len()];
        for (si, binding) in self.surface_bindings.iter().enumerate() {
            let g = surf_grads[si];
            match *binding {
                SurfaceBinding::Direct(ni) => node_grads[ni] += g,
                SurfaceBinding::Bary { nodes, weights } => {
                    for k in 0..4 {
                        node_grads[nodes[k]] += g * weights[k];
                    }
                }
            }
        }
        let mut w_sum = 0.0;
        for (i, g) in node_grads.iter().enumerate() {
            if self.contact_normals[i].is_none() {
                w_sum += self.inv_masses[i] * g.length_squared();
            }
        }
        let denom = w_sum + alpha_tilde;
        if denom <= 1e-18 {
            return;
        }
        let dlambda = -constraint / denom;
        for (i, g) in node_grads.iter().enumerate() {
            if self.contact_normals[i].is_none() && self.inv_masses[i] > 0.0 {
                self.positions[i] += *g * (self.inv_masses[i] * dlambda);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit_cube() -> (Vec<DVec3>, Vec<[usize; 3]>) {
        let v = vec![
            DVec3::new(-0.5, -0.5, -0.5),
            DVec3::new(0.5, -0.5, -0.5),
            DVec3::new(-0.5, 0.5, -0.5),
            DVec3::new(0.5, 0.5, -0.5),
            DVec3::new(-0.5, -0.5, 0.5),
            DVec3::new(0.5, -0.5, 0.5),
            DVec3::new(-0.5, 0.5, 0.5),
            DVec3::new(0.5, 0.5, 0.5),
        ];
        let t = vec![
            [0, 2, 3],
            [0, 3, 1],
            [4, 5, 7],
            [4, 7, 6],
            [0, 1, 5],
            [0, 5, 4],
            [2, 6, 7],
            [2, 7, 3],
            [0, 4, 6],
            [0, 6, 2],
            [1, 3, 7],
            [1, 7, 5],
        ];
        (v, t)
    }

    #[test]
    fn alternating_five_tet_cube_has_exact_unit_volume() {
        let (v, t) = unit_cube();
        let cfg = SoftBodyConfig {
            resolution: 4,
            ..SoftBodyConfig::default()
        };
        let solver = SoftBodySolver::new(cfg, v, t).unwrap();
        let total_tet_vol: f64 = solver.tets.iter().map(|tet| tet.rest_volume).sum();
        assert!(
            (total_tet_vol - 1.0).abs() < 1e-12,
            "expected exact unit volume, got {total_tet_vol}"
        );
        assert_eq!(solver.positions.len(), 5 * 5 * 5);
        assert_eq!(solver.tets.len(), 4 * 4 * 4 * 5);
    }

    #[test]
    fn zero_gravity_rest_pose_has_exact_zero_drift() {
        let (v, t) = unit_cube();
        let rest = v.clone();
        let cfg = SoftBodyConfig::default();
        let mut solver = SoftBodySolver::new(cfg, v, t).unwrap();
        for _ in 0..120 {
            solver
                .step_frame(1.0 / 60.0, DVec3::ZERO, &[], &[], 0, 1)
                .unwrap();
        }
        let after = solver.surface_positions();
        for (i, (a, b)) in after.iter().zip(&rest).enumerate() {
            let d = (*a - *b).length();
            assert!(d < 1e-9, "vertex {i} drifted by {d}");
        }
    }

    #[test]
    fn limit_check_rejects_oversized_lattice_before_allocation() {
        let (v, _) = unit_cube();
        let err = check_lattice_node_limit(&v, 64).unwrap_err();
        assert_eq!(err.code, Code::SoftbodyLimitExceeded);
    }
}
