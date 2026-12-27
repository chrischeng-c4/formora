//! Boundary-locked Garland-Heckbert QEM simplifier for a single cluster group.
//!
//! Only collapses strictly interior edges where both endpoints are unlocked (neither on a
//! group boundary nor on a UV/normal/material seam) and enforces the topological link
//! condition plus non-flipping triangle checks so every cut remains watertight and manifold.
use formora_core::lod::{LodTriangle, LodVertex, norm_f32, norm_f64};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// Symmetric 4x4 plane error quadric stored as 10 `f64` values:
/// `[a00, a01, a02, a03, a11, a12, a13, a22, a23, a33]`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Quadric(pub [f64; 10]);

impl Quadric {
    /// Builds an area-weighted plane quadric from a triangle's three positions.
    /// Returns `(quadric, area)`.
    pub fn from_triangle(p0: [f64; 3], p1: [f64; 3], p2: [f64; 3]) -> (Self, f64) {
        let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
        let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
        let nx = e1[1] * e2[2] - e1[2] * e2[1];
        let ny = e1[2] * e2[0] - e1[0] * e2[2];
        let nz = e1[0] * e2[1] - e1[1] * e2[0];
        let norm2 = nx * nx + ny * ny + nz * nz;
        let len = libm::sqrt(norm2);
        if !len.is_finite() || len <= 1e-30 {
            return (Self::default(), 0.0);
        }
        let area = 0.5 * len;
        let inv = 1.0 / len;
        let a = nx * inv;
        let b = ny * inv;
        let c = nz * inv;
        let d = -(a * p0[0] + b * p0[1] + c * p0[2]);
        let w = area;
        (
            Self([
                w * a * a,
                w * a * b,
                w * a * c,
                w * a * d,
                w * b * b,
                w * b * c,
                w * b * d,
                w * c * c,
                w * c * d,
                w * d * d,
            ]),
            w,
        )
    }

    #[inline]
    pub fn add(self, other: Self) -> Self {
        let mut out = [0.0; 10];
        for (o, (a, b)) in out.iter_mut().zip(self.0.iter().zip(other.0.iter())) {
            *o = a + b;
        }
        Self(out)
    }

    #[inline]
    pub fn eval(&self, p: [f64; 3]) -> f64 {
        let q = &self.0;
        let (x, y, z) = (p[0], p[1], p[2]);
        q[0] * x * x
            + 2.0 * q[1] * x * y
            + 2.0 * q[2] * x * z
            + 2.0 * q[3] * x
            + q[4] * y * y
            + 2.0 * q[5] * y * z
            + 2.0 * q[6] * y
            + q[7] * z * z
            + 2.0 * q[8] * z
            + q[9]
    }

    /// Computes optimal collapse position minimizing `eval(p)`, falling back to the best of
    /// `{p0, p1, midpoint}` if the 3x3 system is ill-conditioned or strays far from the edge.
    pub fn optimal_position(&self, p0: [f64; 3], p1: [f64; 3]) -> ([f64; 3], f64) {
        let mid = [
            0.5 * (p0[0] + p1[0]),
            0.5 * (p0[1] + p1[1]),
            0.5 * (p0[2] + p1[2]),
        ];
        let edge_len = dist(p0, p1);
        let q = &self.0;
        let a00 = q[0];
        let a01 = q[1];
        let a02 = q[2];
        let a11 = q[4];
        let a12 = q[5];
        let a22 = q[7];
        let b0 = -q[3];
        let b1 = -q[6];
        let b2 = -q[8];

        let c00 = a11 * a22 - a12 * a12;
        let c01 = a02 * a12 - a01 * a22;
        let c02 = a01 * a12 - a02 * a11;
        let det = a00 * c00 + a01 * c01 + a02 * c02;
        let scale = (a00.abs() + a11.abs() + a22.abs()).max(1e-30);
        let det_thresh = 1e-12 * scale * scale * scale;

        let mut best_p = mid;
        let mut best_val = self.eval(mid).max(0.0);

        for cand in [p0, p1] {
            let v = self.eval(cand).max(0.0);
            if v < best_val {
                best_val = v;
                best_p = cand;
            }
        }

        if det.is_finite() && det.abs() > det_thresh {
            let inv_det = 1.0 / det;
            let c11 = a00 * a22 - a02 * a02;
            let c12 = a01 * a02 - a00 * a12;
            let c22 = a00 * a11 - a01 * a01;
            let px = (c00 * b0 + c01 * b1 + c02 * b2) * inv_det;
            let py = (c01 * b0 + c11 * b1 + c12 * b2) * inv_det;
            let pz = (c02 * b0 + c12 * b1 + c22 * b2) * inv_det;
            let solved = [px, py, pz];
            if solved.iter().all(|c| c.is_finite()) && dist(solved, mid) <= 1.5 * edge_len.max(1e-6)
            {
                let v = self.eval(solved).max(0.0);
                if v < best_val {
                    best_val = v;
                    best_p = solved;
                }
            }
        }

        (best_p, best_val)
    }
}

#[inline]
fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    libm::sqrt(dx * dx + dy * dy + dz * dz)
}

#[inline]
fn tri_normal_area(p0: [f64; 3], p1: [f64; 3], p2: [f64; 3]) -> Option<([f64; 3], f64)> {
    let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
    let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
    let nx = e1[1] * e2[2] - e1[2] * e2[1];
    let ny = e1[2] * e2[0] - e1[0] * e2[2];
    let nz = e1[0] * e2[1] - e1[1] * e2[0];
    let len = libm::sqrt(nx * nx + ny * ny + nz * nz);
    if !len.is_finite() || len <= 1e-18 {
        return None;
    }
    let inv = 1.0 / len;
    Some(([nx * inv, ny * inv, nz * inv], 0.5 * len))
}

#[inline]
fn normalize_f32_3(v: [f32; 3]) -> [f32; 3] {
    let len = libm::sqrt((v[0] * v[0] + v[1] * v[1] + v[2] * v[2]) as f64);
    if len > 1e-12 && len.is_finite() {
        let inv = (1.0 / len) as f32;
        [
            norm_f32(v[0] * inv),
            norm_f32(v[1] * inv),
            norm_f32(v[2] * inv),
        ]
    } else {
        [0.0, 0.0, 1.0]
    }
}

/// Deterministic min-heap entry (tie-broken strictly by `(a, b)`).
#[derive(Debug, Clone, Copy)]
struct CollapseCandidate {
    cost_bits: u64,
    cost: f64,
    a: u32,
    b: u32,
    gen_a: u32,
    gen_b: u32,
    pos: [f64; 3],
    step_err: f64,
}

impl PartialEq for CollapseCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.cost_bits == other.cost_bits && self.a == other.a && self.b == other.b
    }
}

impl Eq for CollapseCandidate {}

impl PartialOrd for CollapseCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CollapseCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse ordering for min-heap via BinaryHeap.
        other
            .cost
            .total_cmp(&self.cost)
            .then_with(|| other.a.cmp(&self.a))
            .then_with(|| other.b.cmp(&self.b))
    }
}

/// Input data for one independent cluster group simplification.
pub(crate) struct GroupInput {
    pub tris: Vec<LodTriangle>,
    /// Global vertex data for all unique vertices referenced by `tris`, paired with global ID.
    pub global_vertices: Vec<(u32, LodVertex, Quadric, f64, f64, bool)>,
    pub target_tris: usize,
}

/// Output produced by simplifying one group. Completely independent of all other groups.
pub(crate) struct GroupOutput {
    /// New vertices created by interior collapses (must be appended to global vertex table).
    pub new_vertices: Vec<(LodVertex, Quadric, f64, f64)>,
    /// Triangles where `v[i]` is either:
    /// - an existing global vertex ID (if bit 31 is 0), or
    /// - `(1u32 << 31) | new_vertex_local_index` (if bit 31 is 1).
    pub tris: Vec<LodTriangle>,
    /// Maximum vertex error observed among all collapses performed in this group.
    pub max_collapse_error: f64,
    /// Number of triangles removed by collapses.
    pub removed_tris: usize,
}

pub(crate) const NEW_VERT_FLAG: u32 = 1u32 << 31;

/// Simplifies one group strictly preserving locked boundary/seam vertices and 2-manifoldness.
pub(crate) fn simplify_group(input: GroupInput) -> GroupOutput {
    let n_verts = input.global_vertices.len();
    let n_tris = input.tris.len();
    if n_tris <= input.target_tris || n_verts < 4 {
        return GroupOutput {
            new_vertices: Vec::new(),
            tris: input.tris,
            max_collapse_error: 0.0,
            removed_tris: 0,
        };
    }

    // Build deterministic local vertex index table sorted by global ID.
    let mut g2l_pairs: Vec<(u32, u32)> = input
        .global_vertices
        .iter()
        .enumerate()
        .map(|(li, (gid, ..))| (*gid, li as u32))
        .collect();
    g2l_pairs.sort_unstable_by_key(|&(gid, _)| gid);

    let find_local = |gid: u32| -> u32 {
        let idx = g2l_pairs
            .binary_search_by_key(&gid, |&(g, _)| g)
            .expect("group vertex exists in local table");
        g2l_pairs[idx].1
    };

    let mut global_ids: Vec<u32> = Vec::with_capacity(n_verts);
    let mut pos: Vec<[f64; 3]> = Vec::with_capacity(n_verts);
    let mut normal: Vec<[f32; 3]> = Vec::with_capacity(n_verts);
    let mut uv: Vec<[f32; 2]> = Vec::with_capacity(n_verts);
    let mut quadrics: Vec<Quadric> = Vec::with_capacity(n_verts);
    let mut areas: Vec<f64> = Vec::with_capacity(n_verts);
    let mut errs: Vec<f64> = Vec::with_capacity(n_verts);
    let mut locked: Vec<bool> = Vec::with_capacity(n_verts);

    for &(gid, v, q, area, err, is_locked) in &input.global_vertices {
        global_ids.push(gid);
        pos.push(v.position);
        normal.push(v.normal);
        uv.push(v.uv);
        quadrics.push(q);
        areas.push(area);
        errs.push(err);
        locked.push(is_locked);
    }

    let mut alive_vert = vec![true; n_verts];
    let mut modified_vert = vec![false; n_verts];
    let mut ver = vec![0u32; n_verts];

    let mut tri_verts: Vec<[u32; 3]> = Vec::with_capacity(n_tris);
    let mut tri_mat: Vec<u32> = Vec::with_capacity(n_tris);
    let mut tri_alive = vec![true; n_tris];
    let mut vert_tris: Vec<Vec<u32>> = vec![Vec::new(); n_verts];

    for (ti, t) in input.tris.iter().enumerate() {
        let v = [find_local(t.v[0]), find_local(t.v[1]), find_local(t.v[2])];
        tri_verts.push(v);
        tri_mat.push(t.material_slot);
        let ti_u = ti as u32;
        vert_tris[v[0] as usize].push(ti_u);
        vert_tris[v[1] as usize].push(ti_u);
        vert_tris[v[2] as usize].push(ti_u);
    }

    let eval_edge = |a: u32,
                     b: u32,
                     pos: &[[f64; 3]],
                     quadrics: &[Quadric],
                     areas: &[f64],
                     errs: &[f64],
                     locked: &[bool],
                     ver: &[u32]|
     -> Option<CollapseCandidate> {
        let (u, v) = if a < b { (a, b) } else { (b, a) };
        if locked[u as usize] || locked[v as usize] {
            return None;
        }
        let q_sum = quadrics[u as usize].add(quadrics[v as usize]);
        let w_sum = areas[u as usize] + areas[v as usize];
        let (opt_p, q_val) = q_sum.optimal_position(pos[u as usize], pos[v as usize]);
        let step_err = libm::sqrt((q_val / w_sum.max(1e-30)).max(0.0));
        let cost = errs[u as usize].max(errs[v as usize]) + step_err;
        if !cost.is_finite() {
            return None;
        }
        Some(CollapseCandidate {
            cost_bits: cost.to_bits(),
            cost,
            a: u,
            b: v,
            gen_a: ver[u as usize],
            gen_b: ver[v as usize],
            pos: opt_p,
            step_err,
        })
    };

    // Collect initial unique undirected edges deterministically.
    let mut edges: Vec<(u32, u32)> = Vec::with_capacity(n_tris * 3);
    for &[v0, v1, v2] in &tri_verts {
        edges.push((v0.min(v1), v0.max(v1)));
        edges.push((v1.min(v2), v1.max(v2)));
        edges.push((v2.min(v0), v2.max(v0)));
    }
    edges.sort_unstable();
    edges.dedup();

    let mut heap = BinaryHeap::with_capacity(edges.len());
    for (u, v) in edges {
        if let Some(cand) = eval_edge(u, v, &pos, &quadrics, &areas, &errs, &locked, &ver) {
            heap.push(cand);
        }
    }

    let mut live_tris = n_tris;
    let mut max_collapse_error = 0.0_f64;

    let mut nb_a: Vec<u32> = Vec::with_capacity(24);
    let mut nb_b: Vec<u32> = Vec::with_capacity(24);
    let mut shared_tris: Vec<u32> = Vec::with_capacity(4);

    while live_tris > input.target_tris {
        let Some(cand) = heap.pop() else {
            break;
        };
        let a = cand.a as usize;
        let b = cand.b as usize;
        if !alive_vert[a]
            || !alive_vert[b]
            || locked[a]
            || locked[b]
            || ver[a] != cand.gen_a
            || ver[b] != cand.gen_b
        {
            continue;
        }

        // Find triangles sharing edge (cand.a, cand.b). Must be strictly 2 (interior edge).
        shared_tris.clear();
        for &ti in &vert_tris[a] {
            if !tri_alive[ti as usize] {
                continue;
            }
            let tv = tri_verts[ti as usize];
            if tv[0] == cand.b || tv[1] == cand.b || tv[2] == cand.b {
                shared_tris.push(ti);
            }
        }
        if shared_tris.len() != 2 {
            continue;
        }

        // Collect 1-ring neighbors of a and b and check link condition:
        // neighbors(a) ∩ neighbors(b) == {opp_0, opp_1} (size 2).
        nb_a.clear();
        for &ti in &vert_tris[a] {
            if !tri_alive[ti as usize] {
                continue;
            }
            for &vid in &tri_verts[ti as usize] {
                if vid != cand.a && vid != cand.b {
                    nb_a.push(vid);
                }
            }
        }
        nb_a.sort_unstable();
        nb_a.dedup();

        nb_b.clear();
        for &ti in &vert_tris[b] {
            if !tri_alive[ti as usize] {
                continue;
            }
            for &vid in &tri_verts[ti as usize] {
                if vid != cand.a && vid != cand.b {
                    nb_b.push(vid);
                }
            }
        }
        nb_b.sort_unstable();
        nb_b.dedup();

        let mut common_count = 0usize;
        let (mut ia, mut ib) = (0usize, 0usize);
        while ia < nb_a.len() && ib < nb_b.len() {
            match nb_a[ia].cmp(&nb_b[ib]) {
                Ordering::Less => ia += 1,
                Ordering::Greater => ib += 1,
                Ordering::Equal => {
                    common_count += 1;
                    ia += 1;
                    ib += 1;
                }
            }
        }
        if common_count != 2 {
            continue;
        }

        // Reject if either opposite vertex disappears or matches incorrectly.
        let t0 = tri_verts[shared_tris[0] as usize];
        let t1 = tri_verts[shared_tris[1] as usize];
        let opp0 = t0.into_iter().find(|&x| x != cand.a && x != cand.b);
        let opp1 = t1.into_iter().find(|&x| x != cand.a && x != cand.b);
        if opp0.is_none() || opp1.is_none() || opp0 == opp1 {
            continue;
        }

        // Reject if any surviving triangle incident to a or b flips normal or degenerates.
        let mut ok = true;
        for &vi in &[a, b] {
            for &ti in &vert_tris[vi] {
                if !tri_alive[ti as usize] {
                    continue;
                }
                if ti == shared_tris[0] || ti == shared_tris[1] {
                    continue;
                }
                let tv = tri_verts[ti as usize];
                let old_n = tri_normal_area(
                    pos[tv[0] as usize],
                    pos[tv[1] as usize],
                    pos[tv[2] as usize],
                );
                let new_pts = tv.map(|vid| {
                    if vid == cand.a || vid == cand.b {
                        cand.pos
                    } else {
                        pos[vid as usize]
                    }
                });
                let new_n = tri_normal_area(new_pts[0], new_pts[1], new_pts[2]);
                let (Some((on, _)), Some((nn, _))) = (old_n, new_n) else {
                    ok = false;
                    break;
                };
                let dot = on[0] * nn[0] + on[1] * nn[1] + on[2] * nn[2];
                if dot < 0.25 {
                    ok = false;
                    break;
                }
            }
            if !ok {
                break;
            }
        }
        if !ok {
            continue;
        }

        // Commit collapse: merge b into a at cand.pos.
        pos[a] = [
            norm_f64(cand.pos[0]),
            norm_f64(cand.pos[1]),
            norm_f64(cand.pos[2]),
        ];
        normal[a] = normalize_f32_3([
            normal[a][0] + normal[b][0],
            normal[a][1] + normal[b][1],
            normal[a][2] + normal[b][2],
        ]);
        uv[a] = [
            norm_f32(0.5 * (uv[a][0] + uv[b][0])),
            norm_f32(0.5 * (uv[a][1] + uv[b][1])),
        ];
        quadrics[a] = quadrics[a].add(quadrics[b]);
        areas[a] += areas[b];
        errs[a] = errs[a].max(errs[b]) + cand.step_err;
        if errs[a] > max_collapse_error {
            max_collapse_error = errs[a];
        }
        modified_vert[a] = true;
        alive_vert[b] = false;
        ver[a] = ver[a].wrapping_add(1);
        ver[b] = ver[b].wrapping_add(1);

        // Remove the two shared triangles.
        for &ti in &shared_tris {
            tri_alive[ti as usize] = false;
            live_tris -= 1;
        }

        // Redirect surviving triangles from b to a.
        let b_tris = std::mem::take(&mut vert_tris[b]);
        for ti in b_tris {
            if !tri_alive[ti as usize] {
                continue;
            }
            let tv = &mut tri_verts[ti as usize];
            for vid in tv.iter_mut() {
                if *vid == cand.b {
                    *vid = cand.a;
                }
            }
            vert_tris[a].push(ti);
        }
        // Compact dead triangles out of vert_tris[a].
        vert_tris[a].retain(|&ti| tri_alive[ti as usize]);

        // Re-evaluate all edges incident to a.
        nb_a.clear();
        for &ti in &vert_tris[a] {
            for &vid in &tri_verts[ti as usize] {
                if vid != cand.a && alive_vert[vid as usize] {
                    nb_a.push(vid);
                }
            }
        }
        nb_a.sort_unstable();
        nb_a.dedup();
        for &nbr in &nb_a {
            if let Some(next_cand) =
                eval_edge(cand.a, nbr, &pos, &quadrics, &areas, &errs, &locked, &ver)
            {
                heap.push(next_cand);
            }
        }
    }

    let removed_tris = n_tris - live_tris;
    if removed_tris == 0 {
        return GroupOutput {
            new_vertices: Vec::new(),
            tris: input.tris,
            max_collapse_error: 0.0,
            removed_tris: 0,
        };
    }

    // Allocate fresh global vertex entries only for vertices actually modified by collapses.
    let mut new_vertices = Vec::new();
    let mut local_out_id = vec![0u32; n_verts];
    for li in 0..n_verts {
        if !alive_vert[li] {
            continue;
        }
        if modified_vert[li] {
            let new_idx = new_vertices.len() as u32;
            new_vertices.push((
                LodVertex {
                    position: pos[li],
                    normal: normal[li],
                    uv: uv[li],
                },
                quadrics[li],
                areas[li],
                errs[li],
            ));
            local_out_id[li] = NEW_VERT_FLAG | new_idx;
        } else {
            local_out_id[li] = global_ids[li];
        }
    }

    let mut out_tris = Vec::with_capacity(live_tris);
    for ti in 0..n_tris {
        if !tri_alive[ti] {
            continue;
        }
        let tv = tri_verts[ti];
        out_tris.push(LodTriangle {
            v: [
                local_out_id[tv[0] as usize],
                local_out_id[tv[1] as usize],
                local_out_id[tv[2] as usize],
            ],
            material_slot: tri_mat[ti],
        });
    }

    GroupOutput {
        new_vertices,
        tris: out_tris,
        max_collapse_error,
        removed_tris,
    }
}
