//! External collider projection and deterministic spatial-hashed cloth self-collision.
use crate::{Body, Shape};
use glam::{DQuat, DVec3};
use rapier3d_f64::na::{Isometry3, Point3};
use rapier3d_f64::parry::query::PointQuery;
use rapier3d_f64::parry::shape::{ConvexPolyhedron, TriMesh};
use std::collections::BTreeMap;

/// Closest point and barycentric coordinates `[u, v, w]` on triangle `(a, b, c)` to point `p`.
pub fn closest_point_triangle(p: DVec3, a: DVec3, b: DVec3, c: DVec3) -> (DVec3, [f64; 3]) {
    let ab = b - a;
    let ac = c - a;
    let ap = p - a;
    let d1 = ab.dot(ap);
    let d2 = ac.dot(ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return (a, [1.0, 0.0, 0.0]);
    }

    let bp = p - b;
    let d3 = ab.dot(bp);
    let d4 = ac.dot(bp);
    if d3 >= 0.0 && d4 <= d3 {
        return (b, [0.0, 1.0, 0.0]);
    }

    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let denom = d1 - d3;
        let v = if denom.abs() > 1e-30 { d1 / denom } else { 0.0 };
        return (a + ab * v, [1.0 - v, v, 0.0]);
    }

    let cp = p - c;
    let d5 = ab.dot(cp);
    let d6 = ac.dot(cp);
    if d6 >= 0.0 && d5 <= d6 {
        return (c, [0.0, 0.0, 1.0]);
    }

    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let denom = d2 - d6;
        let w = if denom.abs() > 1e-30 { d2 / denom } else { 0.0 };
        return (a + ac * w, [1.0 - w, 0.0, w]);
    }

    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let denom = (d4 - d3) + (d5 - d6);
        let w = if denom.abs() > 1e-30 {
            (d4 - d3) / denom
        } else {
            0.0
        };
        return (b + (c - b) * w, [0.0, 1.0 - w, w]);
    }

    let sum = va + vb + vc;
    if sum.abs() <= 1e-30 {
        return (a, [1.0, 0.0, 0.0]);
    }
    let inv = 1.0 / sum;
    let v = vb * inv;
    let w = vc * inv;
    let u = 1.0 - v - w;
    (a + ab * v + ac * w, [u, v, w])
}

/// Prepared external collider obstacle transformed into world space.
pub struct ColliderObstacle {
    pub id: String,
    pub position: DVec3,
    pub rotation: DQuat,
    pub inv_rotation: DQuat,
    local_position: DVec3,
    local_rotation: DQuat,
    friction: f64,
    shape: ObstacleShape,
}

enum ObstacleShape {
    Sphere { radius: f64 },
    Box { half_extents: DVec3 },
    Capsule { radius: f64, half_height: f64 },
    Cylinder { radius: f64, half_height: f64 },
    Convex(Box<ConvexPolyhedron>),
    Trimesh(Box<TriMesh>),
}

impl ColliderObstacle {
    /// Extracts sorted enabled non-sensor obstacles from scene rigid bodies.
    pub fn from_bodies(bodies: &[Body]) -> Vec<Self> {
        let mut out = Vec::new();
        for body in bodies {
            if !body.enabled {
                continue;
            }
            let body_pos = DVec3::from_array(body.position);
            let body_rot = DQuat::from_xyzw(
                body.rotation[0],
                body.rotation[1],
                body.rotation[2],
                body.rotation[3],
            );
            let body_rot = if body_rot.is_finite() && body_rot.length_squared() > 0.0 {
                body_rot.normalize()
            } else {
                DQuat::IDENTITY
            };
            for col in &body.colliders {
                if col.sensor {
                    continue;
                }
                let local_pos = DVec3::from_array(col.position);
                let local_rot = DQuat::from_xyzw(
                    col.rotation[0],
                    col.rotation[1],
                    col.rotation[2],
                    col.rotation[3],
                );
                let local_rot = if local_rot.is_finite() && local_rot.length_squared() > 0.0 {
                    local_rot.normalize()
                } else {
                    DQuat::IDENTITY
                };
                let world_pos = body_pos + body_rot * local_pos;
                let world_rot = (body_rot * local_rot).normalize();
                let shape = match &col.shape {
                    Shape::Sphere { radius } => ObstacleShape::Sphere { radius: *radius },
                    Shape::Box { half_extents } => ObstacleShape::Box {
                        half_extents: DVec3::from_array(*half_extents),
                    },
                    Shape::Capsule {
                        radius,
                        half_height,
                    } => ObstacleShape::Capsule {
                        radius: *radius,
                        half_height: *half_height,
                    },
                    Shape::Cylinder {
                        radius,
                        half_height,
                    } => ObstacleShape::Cylinder {
                        radius: *radius,
                        half_height: *half_height,
                    },
                    Shape::ConvexHull { points } => {
                        let pts: Vec<Point3<f64>> = points
                            .iter()
                            .map(|p| Point3::new(p[0], p[1], p[2]))
                            .collect();
                        match ConvexPolyhedron::from_convex_hull(&pts) {
                            Some(hull) => ObstacleShape::Convex(Box::new(hull)),
                            None => continue,
                        }
                    }
                    Shape::Trimesh {
                        vertices,
                        triangles,
                    } => {
                        let pts: Vec<Point3<f64>> = vertices
                            .iter()
                            .map(|p| Point3::new(p[0], p[1], p[2]))
                            .collect();
                        if pts.is_empty() || triangles.is_empty() {
                            continue;
                        }
                        match TriMesh::new(pts, triangles.clone()) {
                            Ok(mesh) => ObstacleShape::Trimesh(Box::new(mesh)),
                            Err(_) => continue,
                        }
                    }
                };
                out.push(Self {
                    id: body.id.clone(),
                    position: world_pos,
                    rotation: world_rot,
                    inv_rotation: world_rot.inverse(),
                    local_position: local_pos,
                    local_rotation: local_rot,
                    friction: col.friction.max(0.0),
                    shape,
                });
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Updates this obstacle's world-space pose from its parent rigid body's new pose.
    pub fn update_body_pose(&mut self, body_position: [f64; 3], body_rotation: [f64; 4]) {
        let body_pos = DVec3::from_array(body_position);
        let body_rot = DQuat::from_xyzw(
            body_rotation[0],
            body_rotation[1],
            body_rotation[2],
            body_rotation[3],
        );
        let body_rot = if body_rot.is_finite() && body_rot.length_squared() > 0.0 {
            body_rot.normalize()
        } else {
            DQuat::IDENTITY
        };
        let world_pos = body_pos + body_rot * self.local_position;
        let world_rot = (body_rot * self.local_rotation).normalize();
        self.position = world_pos;
        self.rotation = world_rot;
        self.inv_rotation = world_rot.inverse();
    }

    /// Returns `(signed_distance_to_surface, outward_unit_normal_in_world)` for `world_point`.
    /// Negative distance means inside the collider.
    pub fn signed_distance_and_normal(&self, world_point: DVec3) -> (f64, DVec3) {
        let local = self.inv_rotation * (world_point - self.position);
        let (dist, local_n) = match &self.shape {
            ObstacleShape::Sphere { radius } => {
                let len = local.length();
                if len > 1e-12 {
                    (len - *radius, local / len)
                } else {
                    (-*radius, DVec3::Z)
                }
            }
            ObstacleShape::Box { half_extents } => {
                let q = local.abs() - *half_extents;
                let outside = DVec3::new(q.x.max(0.0), q.y.max(0.0), q.z.max(0.0));
                let out_len = outside.length();
                if out_len > 1e-12 {
                    let n_local = DVec3::new(
                        outside.x * sign_nonzero(local.x),
                        outside.y * sign_nonzero(local.y),
                        outside.z * sign_nonzero(local.z),
                    ) / out_len;
                    (out_len, n_local)
                } else {
                    // Inside the box: push out through the nearest face.
                    let max_axis = q.x.max(q.y.max(q.z));
                    let n_local = if (q.x - max_axis).abs() <= 1e-15 {
                        DVec3::new(sign_nonzero(local.x), 0.0, 0.0)
                    } else if (q.y - max_axis).abs() <= 1e-15 {
                        DVec3::new(0.0, sign_nonzero(local.y), 0.0)
                    } else {
                        DVec3::new(0.0, 0.0, sign_nonzero(local.z))
                    };
                    (max_axis, n_local)
                }
            }
            ObstacleShape::Capsule {
                radius,
                half_height,
            } => {
                let clamped_z = local.z.clamp(-*half_height, *half_height);
                let delta = local - DVec3::new(0.0, 0.0, clamped_z);
                let len = delta.length();
                if len > 1e-12 {
                    (len - *radius, delta / len)
                } else {
                    (-*radius, DVec3::Z)
                }
            }
            ObstacleShape::Cylinder {
                radius,
                half_height,
            } => {
                let r = libm::hypot(local.x, local.y);
                let dr = r - *radius;
                let dz = local.z.abs() - *half_height;
                if dr > 0.0 && dz > 0.0 {
                    let out_len = libm::hypot(dr, dz);
                    let radial = if r > 1e-12 {
                        DVec3::new(local.x / r, local.y / r, 0.0)
                    } else {
                        DVec3::X
                    };
                    let n =
                        (radial * dr + DVec3::new(0.0, 0.0, dz * sign_nonzero(local.z))) / out_len;
                    (out_len, n)
                } else if dr > dz {
                    let radial = if r > 1e-12 {
                        DVec3::new(local.x / r, local.y / r, 0.0)
                    } else {
                        DVec3::X
                    };
                    (dr, radial)
                } else {
                    (dz, DVec3::new(0.0, 0.0, sign_nonzero(local.z)))
                }
            }
            ObstacleShape::Convex(hull) => {
                let pt = Point3::new(local.x, local.y, local.z);
                let proj = hull.project_local_point(&pt, true);
                let q = DVec3::new(proj.point.x, proj.point.y, proj.point.z);
                let diff = local - q;
                let len = diff.length();
                if proj.is_inside {
                    let n = if len > 1e-12 { -diff / len } else { DVec3::Z };
                    (-len, n)
                } else {
                    let n = if len > 1e-12 { diff / len } else { DVec3::Z };
                    (len, n)
                }
            }
            ObstacleShape::Trimesh(mesh) => {
                let pt = Point3::new(local.x, local.y, local.z);
                let proj = mesh.project_point(&Isometry3::identity(), &pt, true);
                let q = DVec3::new(proj.point.x, proj.point.y, proj.point.z);
                let diff = local - q;
                let len = diff.length();
                let n = if len > 1e-12 { diff / len } else { DVec3::Z };
                (len, n)
            }
        };
        let world_n = (self.rotation * local_n).normalize_or_zero();
        let world_n = if world_n.length_squared() > 0.5 {
            world_n
        } else {
            DVec3::Z
        };
        (dist, world_n)
    }

    /// Distance metric reported by `cloth.inspect`.
    /// For spheres, returns Euclidean distance from sphere center (matching AC3).
    /// For other shapes, returns surface signed distance.
    pub fn inspect_distance(&self, world_point: DVec3) -> f64 {
        match &self.shape {
            ObstacleShape::Sphere { .. } => (world_point - self.position).length(),
            _ => self.signed_distance_and_normal(world_point).0,
        }
    }
}

fn sign_nonzero(x: f64) -> f64 {
    if x < 0.0 { -1.0 } else { 1.0 }
}

/// Projects all unpinned vertices outside every external collider with offset `margin`,
/// applying tangential Coulomb friction relative to `prev_positions`.
pub fn resolve_external_colliders(
    positions: &mut [DVec3],
    prev_positions: &[DVec3],
    inv_masses: &[f64],
    obstacles: &[ColliderObstacle],
    margin: f64,
    contact_normals: &mut [Option<DVec3>],
) {
    for n in contact_normals.iter_mut() {
        *n = None;
    }
    if obstacles.is_empty() {
        return;
    }
    for i in 0..positions.len() {
        if inv_masses[i] == 0.0 {
            continue;
        }
        let mut p = positions[i];
        let mut best_normal: Option<DVec3> = None;
        for obs in obstacles {
            let (dist, normal) = obs.signed_distance_and_normal(p);
            if dist < margin {
                let pen = margin - dist;
                p += normal * pen;
                // Tangential friction on displacement during this substep.
                let disp = p - prev_positions[i];
                let disp_n = disp.dot(normal);
                let disp_t = disp - normal * disp_n;
                let t_len = disp_t.length();
                if t_len > 1e-12 && obs.friction > 0.0 {
                    let max_fric = pen * obs.friction;
                    let scale = if max_fric >= t_len {
                        0.0
                    } else {
                        (t_len - max_fric) / t_len
                    };
                    p = prev_positions[i] + normal * disp_n + disp_t * scale;
                }
                best_normal = Some(normal);
            }
        }
        positions[i] = p;
        contact_normals[i] = best_normal;
    }
}

/// Candidate non-adjacent vertex-to-triangle self-collision contact.
#[derive(Clone, Copy)]
struct SelfContact {
    vertex: usize,
    tri: usize,
}

const MAX_CELLS_PER_TRI: i64 = 512;

fn cell_coords(p: DVec3, inv_cell: f64) -> (i32, i32, i32) {
    let clamp = |v: f64| -> i32 {
        let f = libm::floor(v * inv_cell);
        f.clamp(-100_000.0, 100_000.0) as i32
    };
    (clamp(p.x), clamp(p.y), clamp(p.z))
}

/// Deterministic spatial hash over cloth triangles keyed by integer grid cell.
struct SpatialHash {
    inv_cell: f64,
    cells: BTreeMap<(i32, i32, i32), Vec<usize>>,
    large_tris: Vec<usize>,
}

impl SpatialHash {
    fn build(positions: &[DVec3], triangles: &[[usize; 3]], margin: f64) -> Self {
        let cell_size = (margin * 3.0).max(1e-3);
        let inv_cell = 1.0 / cell_size;
        let mut cells: BTreeMap<(i32, i32, i32), Vec<usize>> = BTreeMap::new();
        let mut large_tris = Vec::new();
        for (ti, &[a, b, c]) in triangles.iter().enumerate() {
            let pa = positions[a];
            let pb = positions[b];
            let pc = positions[c];
            let min = pa.min(pb).min(pc) - DVec3::splat(margin);
            let max = pa.max(pb).max(pc) + DVec3::splat(margin);
            let (ix0, iy0, iz0) = cell_coords(min, inv_cell);
            let (ix1, iy1, iz1) = cell_coords(max, inv_cell);
            let count = i64::from(ix1 - ix0 + 1)
                .saturating_mul(i64::from(iy1 - iy0 + 1))
                .saturating_mul(i64::from(iz1 - iz0 + 1));
            if count <= 0 || count > MAX_CELLS_PER_TRI {
                large_tris.push(ti);
                continue;
            }
            for ix in ix0..=ix1 {
                for iy in iy0..=iy1 {
                    for iz in iz0..=iz1 {
                        cells.entry((ix, iy, iz)).or_default().push(ti);
                    }
                }
            }
        }
        Self {
            inv_cell,
            cells,
            large_tris,
        }
    }

    fn query(&self, p: DVec3, out: &mut Vec<usize>) {
        out.clear();
        let key = cell_coords(p, self.inv_cell);
        if let Some(list) = self.cells.get(&key) {
            out.extend_from_slice(list);
        }
        if !self.large_tris.is_empty() {
            out.extend_from_slice(&self.large_tris);
        }
        out.sort_unstable();
        out.dedup();
    }
}

fn find_contacts_range(
    range: std::ops::Range<usize>,
    positions: &[DVec3],
    rest_positions: &[DVec3],
    triangles: &[[usize; 3]],
    hash: &SpatialHash,
    target_sep: f64,
    rest_skip_dist: f64,
) -> Vec<SelfContact> {
    let mut out = Vec::new();
    let mut candidates = Vec::new();
    let sep_sq = target_sep * target_sep;
    for v in range {
        let pv = positions[v];
        hash.query(pv, &mut candidates);
        for &ti in &candidates {
            let [a, b, c] = triangles[ti];
            if v == a || v == b || v == c {
                continue;
            }
            let (q, _) = closest_point_triangle(pv, positions[a], positions[b], positions[c]);
            if (pv - q).length_squared() >= sep_sq {
                continue;
            }
            // Skip triangles that were already within `rest_skip_dist` of `v` in the rest pose.
            let (rq, _) = closest_point_triangle(
                rest_positions[v],
                rest_positions[a],
                rest_positions[b],
                rest_positions[c],
            );
            if (rest_positions[v] - rq).length() < rest_skip_dist {
                continue;
            }
            out.push(SelfContact { vertex: v, tri: ti });
        }
    }
    out
}

/// Settings controlling self-collision separation passes and parallelism.
#[derive(Clone, Copy)]
pub struct SelfCollisionOptions {
    pub target_sep: f64,
    pub passes: usize,
    pub threads: usize,
}

/// Resolves non-adjacent vertex-to-triangle self-collision deterministically.
/// Thread count never changes the resulting floating-point values.
pub fn resolve_self_collision(
    positions: &mut [DVec3],
    rest_positions: &[DVec3],
    inv_masses: &[f64],
    triangles: &[[usize; 3]],
    contact_normals: &[Option<DVec3>],
    options: SelfCollisionOptions,
) {
    let SelfCollisionOptions {
        target_sep,
        passes,
        threads,
    } = options;
    if triangles.is_empty() || positions.is_empty() || target_sep <= 0.0 {
        return;
    }
    let rest_skip_dist = target_sep * 0.99;
    let hash = SpatialHash::build(positions, triangles, target_sep * 1.5);
    let n_verts = positions.len();
    let contacts: Vec<SelfContact> = if threads > 1 && n_verts >= 64 {
        let chunk_count = threads.min(n_verts);
        let chunk_size = n_verts.div_ceil(chunk_count);
        let pos_ref: &[DVec3] = positions;
        let hash_ref = &hash;
        let parts: Vec<Vec<SelfContact>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..chunk_count)
                .filter_map(|ci| {
                    let start = ci * chunk_size;
                    if start >= n_verts {
                        return None;
                    }
                    let end = (start + chunk_size).min(n_verts);
                    Some(scope.spawn(move || {
                        find_contacts_range(
                            start..end,
                            pos_ref,
                            rest_positions,
                            triangles,
                            hash_ref,
                            target_sep,
                            rest_skip_dist,
                        )
                    }))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_default())
                .collect()
        });
        let total: usize = parts.iter().map(Vec::len).sum();
        let mut flat = Vec::with_capacity(total);
        for part in parts {
            flat.extend(part);
        }
        flat
    } else {
        find_contacts_range(
            0..n_verts,
            positions,
            rest_positions,
            triangles,
            &hash,
            target_sep,
            rest_skip_dist,
        )
    };

    if contacts.is_empty() {
        return;
    }

    for _ in 0..passes {
        for sc in &contacts {
            let v = sc.vertex;
            let [a, b, c] = triangles[sc.tri];
            let pv = positions[v];
            let pa = positions[a];
            let pb = positions[b];
            let pc = positions[c];
            let (q, [u, bv, w]) = closest_point_triangle(pv, pa, pb, pc);
            let diff = pv - q;
            let dist = diff.length();
            if dist >= target_sep {
                continue;
            }
            let normal = if dist > 1e-12 {
                diff / dist
            } else {
                let tri_n = (pb - pa).cross(pc - pa).normalize_or_zero();
                if tri_n.length_squared() > 0.5 {
                    // Push away from collider floor if vertex rests on one.
                    if let Some(cn) = contact_normals[v] {
                        if tri_n.dot(cn) >= 0.0 { tri_n } else { -tri_n }
                    } else {
                        tri_n
                    }
                } else {
                    DVec3::Z
                }
            };
            let pen = target_sep - dist;
            let wv = inv_masses[v];
            let wa = inv_masses[a];
            let wb = inv_masses[b];
            let wc = inv_masses[c];
            let denom = wv + u * u * wa + bv * bv * wb + w * w * wc;
            if denom <= 1e-30 {
                continue;
            }
            let s = pen / denom;
            let mut dv = normal * (s * wv);
            let mut da = -normal * (s * wa * u);
            let mut db = -normal * (s * wb * bv);
            let mut dc = -normal * (s * wc * w);
            // Prevent pushing any vertex currently resting on an external collider back into it.
            if let Some(cn) = contact_normals[v] {
                let inward = dv.dot(cn);
                if inward < 0.0 {
                    dv -= cn * inward;
                }
            }
            if let Some(cn) = contact_normals[a] {
                let inward = da.dot(cn);
                if inward < 0.0 {
                    da -= cn * inward;
                }
            }
            if let Some(cn) = contact_normals[b] {
                let inward = db.dot(cn);
                if inward < 0.0 {
                    db -= cn * inward;
                }
            }
            if let Some(cn) = contact_normals[c] {
                let inward = dc.dot(cn);
                if inward < 0.0 {
                    dc -= cn * inward;
                }
            }
            positions[v] += dv;
            positions[a] += da;
            positions[b] += db;
            positions[c] += dc;
        }
    }
}

/// Measures `(min_non_adjacent_distance, pairs_below_half_thickness)` for `cloth.inspect`.
pub fn measure_self_collision(
    positions: &[DVec3],
    rest_positions: &[DVec3],
    triangles: &[[usize; 3]],
    thickness: f64,
) -> (Option<f64>, usize) {
    if triangles.is_empty() || positions.is_empty() {
        return (None, 0);
    }
    let threshold = 0.5 * thickness;
    let rest_skip_dist = thickness * 0.99;
    let mut min_dist: Option<f64> = None;
    let mut intersections = 0usize;

    // For meshes up to ~1200 vertices, direct check is fast and exact;
    // for larger meshes use spatial hash over `2 * thickness`.
    if positions.len() <= 1200 {
        for v in 0..positions.len() {
            let pv = positions[v];
            let rv = rest_positions[v];
            for &[a, b, c] in triangles {
                if v == a || v == b || v == c {
                    continue;
                }
                let (rq, _) = closest_point_triangle(
                    rv,
                    rest_positions[a],
                    rest_positions[b],
                    rest_positions[c],
                );
                if (rv - rq).length() < rest_skip_dist {
                    continue;
                }
                let (q, _) = closest_point_triangle(pv, positions[a], positions[b], positions[c]);
                let d = (pv - q).length();
                min_dist = Some(min_dist.map_or(d, |m| m.min(d)));
                if d < threshold {
                    intersections += 1;
                }
            }
        }
    } else {
        let hash = SpatialHash::build(positions, triangles, thickness * 2.0);
        let mut candidates = Vec::new();
        for v in 0..positions.len() {
            let pv = positions[v];
            let rv = rest_positions[v];
            hash.query(pv, &mut candidates);
            for &ti in &candidates {
                let [a, b, c] = triangles[ti];
                if v == a || v == b || v == c {
                    continue;
                }
                let (rq, _) = closest_point_triangle(
                    rv,
                    rest_positions[a],
                    rest_positions[b],
                    rest_positions[c],
                );
                if (rv - rq).length() < rest_skip_dist {
                    continue;
                }
                let (q, _) = closest_point_triangle(pv, positions[a], positions[b], positions[c]);
                let d = (pv - q).length();
                min_dist = Some(min_dist.map_or(d, |m| m.min(d)));
                if d < threshold {
                    intersections += 1;
                }
            }
        }
    }
    (min_dist, intersections)
}
