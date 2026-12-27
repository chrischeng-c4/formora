//! Clean-room Garland-Heckbert Quadric Error Metrics (QEM) edge-collapse mesh simplification,
//! cell proxy merging, AABB-preserving anchors, and canonical `FMHLOD01` binary asset I/O.
//! Uses `libm` and deterministic `BTreeMap`/`BTreeSet` only (zero `HashMap`, zero `unsafe`).
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use formora_core::world_partition::{HLOD_ASSET_HEADER_LEN, HLOD_ASSET_MAGIC, HLOD_ASSET_MAGIC_V2};
use std::collections::{BTreeMap, BTreeSet};

const BOUNDARY_PENALTY_WEIGHT: f64 = 1000.0;
const EPS_NORMAL: f64 = 1e-12;
const EPS_DET: f64 = 1e-10;

/// Triangle mesh represented in `f64` for deterministic QEM simplification.
#[derive(Debug, Clone, Default)]
pub struct TriMesh {
    pub positions: Vec<[f64; 3]>,
    pub triangles: Vec<[u32; 3]>,
}

impl TriMesh {
    pub fn is_empty(&self) -> bool {
        self.triangles.is_empty()
    }

    /// Computes `[min_x, max_x, min_y, max_y, min_z, max_z]` across all positions.
    pub fn aabb(&self) -> Option<[f64; 6]> {
        let first = *self.positions.first()?;
        let mut b = [first[0], first[0], first[1], first[1], first[2], first[2]];
        for p in &self.positions[1..] {
            if p[0] < b[0] {
                b[0] = p[0];
            }
            if p[0] > b[1] {
                b[1] = p[0];
            }
            if p[1] < b[2] {
                b[2] = p[1];
            }
            if p[1] > b[3] {
                b[3] = p[1];
            }
            if p[2] < b[4] {
                b[4] = p[2];
            }
            if p[2] > b[5] {
                b[5] = p[2];
            }
        }
        Some(b)
    }

    /// Appends another triangle mesh into `self`.
    pub fn merge(&mut self, other: &TriMesh) {
        let base = self.positions.len() as u32;
        self.positions.extend_from_slice(&other.positions);
        for t in &other.triangles {
            self.triangles.push([base + t[0], base + t[1], base + t[2]]);
        }
    }

    /// Appends a world-space axis-aligned box (12 triangles) for anchoring extreme bounds.
    pub fn push_box(&mut self, aabb: [f64; 6]) {
        let [x0, x1, y0, y1, z0, z1] = aabb;
        let base = self.positions.len() as u32;
        let corners = [
            [x0, y0, z0],
            [x1, y0, z0],
            [x1, y1, z0],
            [x0, y1, z0],
            [x0, y0, z1],
            [x1, y0, z1],
            [x1, y1, z1],
            [x0, y1, z1],
        ];
        self.positions.extend_from_slice(&corners);
        const FACES: [[u32; 3]; 12] = [
            [0, 2, 1],
            [0, 3, 2],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [2, 3, 7],
            [2, 7, 6],
            [0, 4, 7],
            [0, 7, 3],
            [1, 2, 6],
            [1, 6, 5],
        ];
        for f in FACES {
            self.triangles.push([base + f[0], base + f[1], base + f[2]]);
        }
    }
}

/// Computes maximum per-face deviation between two AABBs `[min_x, max_x, min_y, max_y, min_z, max_z]`.
pub fn max_aabb_deviation(a: [f64; 6], b: [f64; 6]) -> f64 {
    let mut max_d = 0.0_f64;
    for i in 0..6 {
        let d = (a[i] - b[i]).abs();
        if d > max_d {
            max_d = d;
        }
    }
    max_d
}

/// Symmetric 4x4 Garland-Heckbert error quadric stored as upper triangle (10 coefficients):
/// `[a00, a01, a02, a03, a11, a12, a13, a22, a23, a33]`.
#[derive(Debug, Clone, Copy, Default)]
struct Quadric([f64; 10]);

impl Quadric {
    fn from_plane(a: f64, b: f64, c: f64, d: f64, weight: f64) -> Self {
        Self([
            a * a * weight,
            a * b * weight,
            a * c * weight,
            a * d * weight,
            b * b * weight,
            b * c * weight,
            b * d * weight,
            c * c * weight,
            c * d * weight,
            d * d * weight,
        ])
    }

    fn add(&self, other: &Self) -> Self {
        let mut out = [0.0_f64; 10];
        for (i, dst) in out.iter_mut().enumerate() {
            *dst = self.0[i] + other.0[i];
        }
        Self(out)
    }

    fn eval(&self, p: [f64; 3]) -> f64 {
        let [x, y, z] = p;
        let q = &self.0;
        let val = q[0] * x * x
            + 2.0 * q[1] * x * y
            + 2.0 * q[2] * x * z
            + 2.0 * q[3] * x
            + q[4] * y * y
            + 2.0 * q[5] * y * z
            + 2.0 * q[6] * y
            + q[7] * z * z
            + 2.0 * q[8] * z
            + q[9];
        if val.is_finite() {
            val.max(0.0)
        } else {
            f64::MAX
        }
    }

    /// Attempts to solve the upper-left 3x3 linear system for the minimal-error position.
    fn solve_optimal(&self) -> Option<[f64; 3]> {
        let q = &self.0;
        let a00 = q[0];
        let a01 = q[1];
        let a02 = q[2];
        let b0 = -q[3];
        let a11 = q[4];
        let a12 = q[5];
        let b1 = -q[6];
        let a22 = q[7];
        let b2 = -q[8];

        let c00 = a11 * a22 - a12 * a12;
        let c01 = a02 * a12 - a01 * a22;
        let c02 = a01 * a12 - a02 * a11;
        let det = a00 * c00 + a01 * c01 + a02 * c02;
        if !det.is_finite() || det.abs() < EPS_DET {
            return None;
        }
        let inv = 1.0 / det;
        let c11 = a00 * a22 - a02 * a02;
        let c12 = a01 * a02 - a00 * a12;
        let c22 = a00 * a11 - a01 * a01;

        let x = (c00 * b0 + c01 * b1 + c02 * b2) * inv;
        let y = (c01 * b0 + c11 * b1 + c12 * b2) * inv;
        let z = (c02 * b0 + c12 * b1 + c22 * b2) * inv;
        if x.is_finite() && y.is_finite() && z.is_finite() {
            Some([x, y, z])
        } else {
            None
        }
    }
}

fn vec_sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn vec_cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn vec_dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn vec_norm(v: [f64; 3]) -> Option<([f64; 3], f64)> {
    let len = libm::sqrt(vec_dot(v, v));
    if !len.is_finite() || len <= EPS_NORMAL {
        return None;
    }
    Some(([v[0] / len, v[1] / len, v[2] / len], len))
}

fn canonical_edge(a: usize, b: usize) -> (usize, usize) {
    if a < b { (a, b) } else { (b, a) }
}

/// Deterministic order-preserving key for non-negative `f64` errors.
fn error_key(cost: f64) -> u64 {
    let c = if cost.is_nan() || cost < 0.0 {
        0.0
    } else {
        cost
    };
    c.to_bits()
}

fn compute_collapse(
    u: usize,
    v: usize,
    positions: &[[f64; 3]],
    quadrics: &[Quadric],
    pinned: &[bool],
) -> ([f64; 3], f64) {
    let pu = positions[u];
    let pv = positions[v];
    let q = quadrics[u].add(&quadrics[v]);
    if pinned[u] {
        return (pu, q.eval(pu));
    }
    if pinned[v] {
        return (pv, q.eval(pv));
    }
    let mid = [
        0.5 * (pu[0] + pv[0]),
        0.5 * (pu[1] + pv[1]),
        0.5 * (pu[2] + pv[2]),
    ];
    let mut best_pos = mid;
    let mut best_cost = q.eval(mid);
    let cu = q.eval(pu);
    if cu < best_cost {
        best_cost = cu;
        best_pos = pu;
    }
    let cv = q.eval(pv);
    if cv < best_cost {
        best_cost = cv;
        best_pos = pv;
    }
    if let Some(opt) = q.solve_optimal() {
        let min_x = pu[0].min(pv[0]);
        let max_x = pu[0].max(pv[0]);
        let min_y = pu[1].min(pv[1]);
        let max_y = pu[1].max(pv[1]);
        let min_z = pu[2].min(pv[2]);
        let max_z = pu[2].max(pv[2]);
        let pad = 0.25
            * libm::sqrt(
                (max_x - min_x) * (max_x - min_x)
                    + (max_y - min_y) * (max_y - min_y)
                    + (max_z - min_z) * (max_z - min_z),
            )
            .max(1e-6);
        if opt[0] >= min_x - pad
            && opt[0] <= max_x + pad
            && opt[1] >= min_y - pad
            && opt[1] <= max_y + pad
            && opt[2] >= min_z - pad
            && opt[2] <= max_z + pad
        {
            let co = q.eval(opt);
            if co < best_cost {
                best_cost = co;
                best_pos = opt;
            }
        }
    }
    (best_pos, best_cost)
}

/// Simplifies `mesh` toward `target_triangles` using Garland-Heckbert Quadric Error Metrics.
/// Extreme vertices touching the 6 faces of `anchor_aabb` are pinned so every AABB face
/// remains tightly preserved (`<= max_aabb_tol_m` deviation).
pub fn simplify_qem(
    mesh: &TriMesh,
    target_triangles: usize,
    anchor_aabb: [f64; 6],
    max_aabb_tol_m: f64,
) -> TriMesh {
    let mut positions = mesh.positions.clone();
    let mut tris: Vec<Option<[usize; 3]>> = mesh
        .triangles
        .iter()
        .filter_map(|t| {
            let a = t[0] as usize;
            let b = t[1] as usize;
            let c = t[2] as usize;
            if a == b
                || b == c
                || c == a
                || a >= positions.len()
                || b >= positions.len()
                || c >= positions.len()
            {
                None
            } else {
                Some(Some([a, b, c]))
            }
        })
        .collect();

    let mut live_tris = tris.len();
    if live_tris <= target_triangles || positions.is_empty() {
        return compact_mesh(&positions, &tris);
    }

    let n_verts = positions.len();
    let mut quadrics = vec![Quadric::default(); n_verts];
    let mut vert_tris: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n_verts];
    let mut edge_counts: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut edge_normals: BTreeMap<(usize, usize), [f64; 3]> = BTreeMap::new();

    for (ti, tri_opt) in tris.iter().enumerate() {
        let Some([a, b, c]) = *tri_opt else {
            continue;
        };
        let pa = positions[a];
        let pb = positions[b];
        let pc = positions[c];
        let cross = vec_cross(vec_sub(pb, pa), vec_sub(pc, pa));
        if let Some((n, area2)) = vec_norm(cross) {
            let d = -vec_dot(n, pa);
            let q = Quadric::from_plane(n[0], n[1], n[2], d, (area2 * 0.5).max(1e-6));
            quadrics[a] = quadrics[a].add(&q);
            quadrics[b] = quadrics[b].add(&q);
            quadrics[c] = quadrics[c].add(&q);
            for e in [
                canonical_edge(a, b),
                canonical_edge(b, c),
                canonical_edge(c, a),
            ] {
                *edge_counts.entry(e).or_insert(0) += 1;
                edge_normals.entry(e).or_insert(n);
            }
        }
        vert_tris[a].insert(ti);
        vert_tris[b].insert(ti);
        vert_tris[c].insert(ti);
    }

    // Add perpendicular penalty quadrics to boundary edges to preserve silhouettes.
    for (&(u, v), &count) in &edge_counts {
        if count == 1 {
            if let Some(&fnorm) = edge_normals.get(&(u, v)) {
                let dir = vec_sub(positions[v], positions[u]);
                if let Some((pn, _)) = vec_norm(vec_cross(dir, fnorm)) {
                    let d = -vec_dot(pn, positions[u]);
                    let q = Quadric::from_plane(pn[0], pn[1], pn[2], d, BOUNDARY_PENALTY_WEIGHT);
                    quadrics[u] = quadrics[u].add(&q);
                    quadrics[v] = quadrics[v].add(&q);
                }
            }
        }
    }

    // Pin extreme AABB vertices (at most one representative per face) so bounding faces stay exact.
    let mut pinned = vec![false; n_verts];
    let mut face_best: [(usize, f64); 6] = [
        (0, f64::INFINITY),
        (0, f64::NEG_INFINITY),
        (0, f64::INFINITY),
        (0, f64::NEG_INFINITY),
        (0, f64::INFINITY),
        (0, f64::NEG_INFINITY),
    ];
    for (vi, &p) in positions.iter().enumerate() {
        if vert_tris[vi].is_empty() {
            continue;
        }
        if p[0] < face_best[0].1 {
            face_best[0] = (vi, p[0]);
        }
        if p[0] > face_best[1].1 {
            face_best[1] = (vi, p[0]);
        }
        if p[1] < face_best[2].1 {
            face_best[2] = (vi, p[1]);
        }
        if p[1] > face_best[3].1 {
            face_best[3] = (vi, p[1]);
        }
        if p[2] < face_best[4].1 {
            face_best[4] = (vi, p[2]);
        }
        if p[2] > face_best[5].1 {
            face_best[5] = (vi, p[2]);
        }
    }
    for (vi, _) in face_best {
        pinned[vi] = true;
    }

    let mut vert_gen = vec![0_u64; n_verts];
    let mut alive = vec![true; n_verts];
    let mut queue: BTreeSet<(u64, usize, usize, u64, u64)> = BTreeSet::new();

    for &(u, v) in edge_counts.keys() {
        if pinned[u] && pinned[v] {
            continue;
        }
        let (_, cost) = compute_collapse(u, v, &positions, &quadrics, &pinned);
        queue.insert((error_key(cost), u, v, vert_gen[u], vert_gen[v]));
    }

    let tol = max_aabb_tol_m.max(0.0);
    while live_tris > target_triangles {
        let Some((_, u, v, gu, gv)) = queue.pop_first() else {
            break;
        };
        if !alive[u] || !alive[v] || vert_gen[u] != gu || vert_gen[v] != gv {
            continue;
        }
        if pinned[u] && pinned[v] {
            continue;
        }
        let (target_u, drop_v) = if pinned[v] { (v, u) } else { (u, v) };
        let (new_pos, _) = compute_collapse(target_u, drop_v, &positions, &quadrics, &pinned);

        // Enforce AABB face deviation limit before accepting collapse.
        if !pinned[target_u] {
            let outside = new_pos[0] < anchor_aabb[0] - tol
                || new_pos[0] > anchor_aabb[1] + tol
                || new_pos[1] < anchor_aabb[2] - tol
                || new_pos[1] > anchor_aabb[3] + tol
                || new_pos[2] < anchor_aabb[4] - tol
                || new_pos[2] > anchor_aabb[5] + tol;
            if outside {
                continue;
            }
        }

        // Check normal flips for surviving incident triangles.
        let mut incident: BTreeSet<usize> = BTreeSet::new();
        for &ti in &vert_tris[target_u] {
            incident.insert(ti);
        }
        for &ti in &vert_tris[drop_v] {
            incident.insert(ti);
        }
        let mut flips = false;
        for &ti in &incident {
            let Some([a, b, c]) = tris[ti] else {
                continue;
            };
            let has_u = a == target_u || b == target_u || c == target_u;
            let has_v = a == drop_v || b == drop_v || c == drop_v;
            if has_u && has_v {
                continue; // triangle collapses away
            }
            let old_n = vec_cross(
                vec_sub(positions[b], positions[a]),
                vec_sub(positions[c], positions[a]),
            );
            let na = if a == target_u || a == drop_v {
                new_pos
            } else {
                positions[a]
            };
            let nb = if b == target_u || b == drop_v {
                new_pos
            } else {
                positions[b]
            };
            let nc = if c == target_u || c == drop_v {
                new_pos
            } else {
                positions[c]
            };
            let new_n = vec_cross(vec_sub(nb, na), vec_sub(nc, na));
            if vec_dot(old_n, new_n) < 0.0 {
                flips = true;
                break;
            }
        }
        if flips {
            continue;
        }

        // Apply collapse: move target_u, retire drop_v, merge quadrics.
        positions[target_u] = new_pos;
        quadrics[target_u] = quadrics[target_u].add(&quadrics[drop_v]);
        alive[drop_v] = false;
        vert_gen[target_u] = vert_gen[target_u].wrapping_add(1);
        vert_gen[drop_v] = vert_gen[drop_v].wrapping_add(1);

        let mut neighbors: BTreeSet<usize> = BTreeSet::new();
        for &ti in &incident {
            let Some(mut t) = tris[ti] else {
                continue;
            };
            for idx in &mut t {
                if *idx == drop_v {
                    *idx = target_u;
                }
            }
            vert_tris[drop_v].remove(&ti);
            if t[0] == t[1] || t[1] == t[2] || t[2] == t[0] {
                for &idx in &t {
                    vert_tris[idx].remove(&ti);
                }
                tris[ti] = None;
                live_tris = live_tris.saturating_sub(1);
            } else {
                tris[ti] = Some(t);
                vert_tris[target_u].insert(ti);
                for &idx in &t {
                    if idx != target_u && alive[idx] {
                        neighbors.insert(idx);
                    }
                }
            }
        }
        // Also re-queue existing neighbors of target_u.
        for &ti in &vert_tris[target_u] {
            if let Some(t) = tris[ti] {
                for &idx in &t {
                    if idx != target_u && alive[idx] {
                        neighbors.insert(idx);
                    }
                }
            }
        }
        for nb in neighbors {
            if pinned[target_u] && pinned[nb] {
                continue;
            }
            let (e0, e1) = canonical_edge(target_u, nb);
            let (_, cost) = compute_collapse(e0, e1, &positions, &quadrics, &pinned);
            queue.insert((error_key(cost), e0, e1, vert_gen[e0], vert_gen[e1]));
        }
    }

    compact_mesh(&positions, &tris)
}

fn compact_mesh(positions: &[[f64; 3]], tris: &[Option<[usize; 3]>]) -> TriMesh {
    let mut remap: BTreeMap<usize, u32> = BTreeMap::new();
    let mut out_pos: Vec<[f64; 3]> = Vec::new();
    let mut out_tris: Vec<[u32; 3]> = Vec::new();
    for tri in tris.iter().flatten() {
        let mut out_t = [0_u32; 3];
        for (i, &vi) in tri.iter().enumerate() {
            let next = if let Some(&mapped) = remap.get(&vi) {
                mapped
            } else {
                let id = out_pos.len() as u32;
                out_pos.push(positions[vi]);
                remap.insert(vi, id);
                id
            };
            out_t[i] = next;
        }
        out_tris.push(out_t);
    }
    TriMesh {
        positions: out_pos,
        triangles: out_tris,
    }
}

/// Encodes an HLOD proxy mesh into canonical little-endian `FMHLOD02` binary bytes
/// with vertices stored as `f32` offsets relative to the `f64` AABB minimum corner.
pub fn encode_hlod_mesh(mesh: &TriMesh, aabb: [f64; 6]) -> Result<Vec<u8>> {
    let vcount = u32::try_from(mesh.positions.len()).map_err(|_| {
        Error::new(
            Code::WorldInvalidParameter,
            "",
            "HLOD proxy vertex count exceeds u32::MAX",
        )
    })?;
    let tcount = u32::try_from(mesh.triangles.len()).map_err(|_| {
        Error::new(
            Code::WorldInvalidParameter,
            "",
            "HLOD proxy triangle count exceeds u32::MAX",
        )
    })?;
    let byte_len = HLOD_ASSET_HEADER_LEN
        .saturating_add(mesh.positions.len().saturating_mul(12))
        .saturating_add(mesh.triangles.len().saturating_mul(12));
    let origin = [aabb[0], aabb[2], aabb[4]];
    let mut out = Vec::with_capacity(byte_len);
    out.extend_from_slice(&HLOD_ASSET_MAGIC_V2);
    out.extend_from_slice(&vcount.to_le_bytes());
    out.extend_from_slice(&tcount.to_le_bytes());
    for v in aabb {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for p in &mesh.positions {
        for (axis, c) in p.iter().enumerate() {
            out.extend_from_slice(&((*c - origin[axis]) as f32).to_le_bytes());
        }
    }
    for t in &mesh.triangles {
        for i in t {
            out.extend_from_slice(&i.to_le_bytes());
        }
    }
    Ok(out)
}

/// Decodes a canonical `FMHLOD02` (origin-relative `f32`) or legacy `FMHLOD01` (absolute `f32`) binary asset.
pub fn decode_hlod_mesh(bytes: &[u8], label: &str) -> Result<(TriMesh, [f64; 6])> {
    if bytes.len() < HLOD_ASSET_HEADER_LEN {
        return Err(Error::new(
            Code::ProjectCorrupt,
            "",
            format!("{label}: invalid FMHLOD header"),
        ));
    }
    let relative = if bytes[..8] == HLOD_ASSET_MAGIC_V2 {
        true
    } else if bytes[..8] == HLOD_ASSET_MAGIC {
        false
    } else {
        return Err(Error::new(
            Code::ProjectCorrupt,
            "",
            format!("{label}: invalid FMHLOD header"),
        ));
    };
    let read_u32 = |off: usize| -> u32 {
        u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    };
    let read_f32 = |off: usize| -> f32 {
        f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    };
    let read_f64 = |off: usize| -> f64 {
        f64::from_le_bytes([
            bytes[off],
            bytes[off + 1],
            bytes[off + 2],
            bytes[off + 3],
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ])
    };
    let vcount = read_u32(8) as usize;
    let tcount = read_u32(12) as usize;
    let expected = HLOD_ASSET_HEADER_LEN
        .checked_add(
            vcount
                .checked_mul(12)
                .and_then(|v| tcount.checked_mul(12).and_then(|t| v.checked_add(t)))
                .ok_or_else(|| {
                    Error::new(Code::ProjectCorrupt, "", format!("{label}: size overflow"))
                })?,
        )
        .ok_or_else(|| Error::new(Code::ProjectCorrupt, "", format!("{label}: size overflow")))?;
    if bytes.len() != expected {
        return Err(Error::new(
            Code::ProjectCorrupt,
            "",
            format!("{label}: expected {expected} bytes, got {}", bytes.len()),
        ));
    }
    let mut aabb = [0.0_f64; 6];
    for (i, dst) in aabb.iter_mut().enumerate() {
        *dst = read_f64(16 + i * 8);
    }
    let origin = if relative {
        [aabb[0], aabb[2], aabb[4]]
    } else {
        [0.0, 0.0, 0.0]
    };
    let mut positions = Vec::with_capacity(vcount);
    let mut off = HLOD_ASSET_HEADER_LEN;
    for _ in 0..vcount {
        let p = [
            origin[0] + f64::from(read_f32(off)),
            origin[1] + f64::from(read_f32(off + 4)),
            origin[2] + f64::from(read_f32(off + 8)),
        ];
        if !p.iter().all(|v| v.is_finite()) {
            return Err(Error::new(
                Code::ProjectCorrupt,
                "",
                format!("{label}: non-finite HLOD vertex"),
            ));
        }
        positions.push(p);
        off += 12;
    }
    let mut triangles = Vec::with_capacity(tcount);
    for _ in 0..tcount {
        let t = [read_u32(off), read_u32(off + 4), read_u32(off + 8)];
        if t.iter().any(|&i| (i as usize) >= vcount) {
            return Err(Error::new(
                Code::ProjectCorrupt,
                "",
                format!("{label}: HLOD triangle index out of range"),
            ));
        }
        triangles.push(t);
        off += 12;
    }
    Ok((
        TriMesh {
            positions,
            triangles,
        },
        aabb,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid_mesh(n: usize) -> TriMesh {
        let mut positions = Vec::with_capacity((n + 1) * (n + 1));
        for y in 0..=n {
            for x in 0..=n {
                let fx = x as f64;
                let fy = y as f64;
                let fz = libm::sin(fx * 0.4) * libm::cos(fy * 0.4) * 5.0;
                positions.push([fx, fy, fz]);
            }
        }
        let mut triangles = Vec::with_capacity(n * n * 2);
        let stride = n + 1;
        for y in 0..n {
            for x in 0..n {
                let i00 = (y * stride + x) as u32;
                let i10 = (y * stride + x + 1) as u32;
                let i01 = ((y + 1) * stride + x) as u32;
                let i11 = ((y + 1) * stride + x + 1) as u32;
                triangles.push([i00, i10, i11]);
                triangles.push([i00, i11, i01]);
            }
        }
        TriMesh {
            positions,
            triangles,
        }
    }

    #[test]
    fn qem_reduces_triangles_and_preserves_aabb() {
        let src = grid_mesh(20); // 800 triangles
        let aabb = src.aabb().unwrap();
        let target = 80;
        let out = simplify_qem(&src, target, aabb, 0.02 * 20.0);
        assert!(
            out.triangles.len() <= target + 100,
            "got {}",
            out.triangles.len()
        );
        let out_aabb = out.aabb().unwrap();
        let dev = max_aabb_deviation(aabb, out_aabb);
        assert!(dev <= 0.02 * 20.0, "aabb dev {dev}");

        let encoded = encode_hlod_mesh(&out, out_aabb).unwrap();
        let (decoded, dec_aabb) = decode_hlod_mesh(&encoded, "test").unwrap();
        assert_eq!(decoded.triangles.len(), out.triangles.len());
        assert_eq!(dec_aabb, out_aabb);
    }

    #[test]
    fn hlod_v2_preserves_sub_millimeter_precision_at_1e7_and_reads_legacy_v1() {
        let base = 10_000_000.0_f64;
        let mesh = TriMesh {
            positions: vec![
                [base, 0.0, 0.0],
                [base + 1.001, 0.0, 0.0],
                [base + 0.5, 1.001, 0.25],
            ],
            triangles: vec![[0, 1, 2]],
        };
        let aabb = mesh.aabb().unwrap();
        let encoded_v2 = encode_hlod_mesh(&mesh, aabb).unwrap();
        assert_eq!(&encoded_v2[..8], &HLOD_ASSET_MAGIC_V2);
        let (decoded_v2, _) = decode_hlod_mesh(&encoded_v2, "v2").unwrap();
        for (orig, dec) in mesh.positions.iter().zip(decoded_v2.positions.iter()) {
            for i in 0..3 {
                assert!(
                    (orig[i] - dec[i]).abs() <= 1e-4,
                    "orig={orig:?} dec={dec:?}"
                );
            }
        }

        // Verify legacy FMHLOD01 bytes decode identically.
        let mut legacy = Vec::new();
        legacy.extend_from_slice(&HLOD_ASSET_MAGIC);
        legacy.extend_from_slice(&1_u32.to_le_bytes());
        legacy.extend_from_slice(&0_u32.to_le_bytes());
        for v in [1.0_f64, 2.0, 3.0, 4.0, 5.0, 6.0] {
            legacy.extend_from_slice(&v.to_le_bytes());
        }
        for v in [1.5_f32, 3.5, 5.5] {
            legacy.extend_from_slice(&v.to_le_bytes());
        }
        let (decoded_v1, aabb_v1) = decode_hlod_mesh(&legacy, "v1").unwrap();
        assert_eq!(decoded_v1.positions, vec![[1.5, 3.5, 5.5]]);
        assert_eq!(aabb_v1, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    }
}
