//! Deterministic Baran & Popović (2007) heat-diffusion automatic weighting and weight editing
//! (`smooth` / `mirror`). Operates directly on `#145` `weight:<bone>` vertex group layers.
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{
    Mesh, Vertex, remove_vertex_group, set_vertex_group_weight, vertex_group_weight, vertex_groups,
};
use formora_core::motion::RigData;
use glam::DVec3;
use std::collections::{BTreeMap, BTreeSet};

const PCG_MAX_ITERS: usize = 2000;
const PCG_TOL: f64 = 1e-10;
const COT_MAX: f64 = 1e6;
const DIST_TIE_EPS: f64 = 1e-9;
const RAY_EPS: f64 = 1e-6;
const WEIGHT_ZERO_EPS: f64 = 1e-12;

fn norm_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Closest point distance from `p` to line segment `[a, b]`.
fn point_segment_distance(p: DVec3, a: DVec3, b: DVec3) -> f64 {
    let ab = b - a;
    let denom = ab.dot(ab);
    let t = if denom <= 1e-24 {
        0.0
    } else {
        ((p - a).dot(ab) / denom).clamp(0.0, 1.0)
    };
    let c = a + ab * t;
    let d = p - c;
    libm::sqrt(d.x * d.x + d.y * d.y + d.z * d.z)
}

/// Closest point on line segment `[a, b]` to `p`.
fn closest_point_on_segment(p: DVec3, a: DVec3, b: DVec3) -> DVec3 {
    let ab = b - a;
    let denom = ab.dot(ab);
    let t = if denom <= 1e-24 {
        0.0
    } else {
        ((p - a).dot(ab) / denom).clamp(0.0, 1.0)
    };
    a + ab * t
}

/// Möller–Trumbore ray-segment intersection test on parameter interval `(RAY_EPS, 1.0 - RAY_EPS)`.
fn segment_hits_triangle(origin: DVec3, delta: DVec3, a: DVec3, b: DVec3, c: DVec3) -> bool {
    let e1 = b - a;
    let e2 = c - a;
    let h = delta.cross(e2);
    let det = e1.dot(h);
    if libm::fabs(det) < 1e-15 {
        return false;
    }
    let inv_det = 1.0 / det;
    let s = origin - a;
    let u = inv_det * s.dot(h);
    if !(0.0..=1.0).contains(&u) {
        return false;
    }
    let q = s.cross(e1);
    let v = inv_det * delta.dot(q);
    if v < 0.0 || u + v > 1.0 {
        return false;
    }
    let t = inv_det * e2.dot(q);
    t > RAY_EPS && t < 1.0 - RAY_EPS
}

/// Fan-triangulates every face of `mesh` into vertex-index triples `(a, b, c)`.
fn extract_triangles(mesh: &Mesh, v_to_idx: &BTreeMap<Vertex, usize>) -> Vec<[usize; 3]> {
    let mut tris = Vec::new();
    for face in mesh.faces() {
        let verts: Vec<usize> = mesh
            .face_corners(face)
            .filter_map(|c| v_to_idx.get(&mesh.corner_vertex(c)).copied())
            .collect();
        if verts.len() >= 3 {
            for i in 1..verts.len() - 1 {
                tris.push([verts[0], verts[i], verts[i + 1]]);
            }
        }
    }
    tris
}

/// Deterministic connected components over vertex adjacency (edges + face loops).
fn connected_components(num_verts: usize, tris: &[[usize; 3]]) -> Vec<Vec<usize>> {
    let mut adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); num_verts];
    for &[a, b, c] in tris {
        adj[a].insert(b);
        adj[a].insert(c);
        adj[b].insert(a);
        adj[b].insert(c);
        adj[c].insert(a);
        adj[c].insert(b);
    }
    let mut visited = vec![false; num_verts];
    let mut comps = Vec::new();
    for start in 0..num_verts {
        if visited[start] {
            continue;
        }
        let mut comp = Vec::new();
        let mut stack = vec![start];
        visited[start] = true;
        while let Some(u) = stack.pop() {
            comp.push(u);
            for &v in &adj[u] {
                if !visited[v] {
                    visited[v] = true;
                    stack.push(v);
                }
            }
        }
        comp.sort_unstable();
        comps.push(comp);
    }
    comps
}

/// Symmetric sparse matrix in deterministic sorted-neighbor representation.
struct SymCsr {
    diag: Vec<f64>,
    rows: Vec<Vec<(usize, f64)>>,
}

impl SymCsr {
    fn mul(&self, x: &[f64], out: &mut [f64]) {
        for i in 0..self.diag.len() {
            let mut acc = self.diag[i] * x[i];
            for &(j, w) in &self.rows[i] {
                acc += w * x[j];
            }
            out[i] = acc;
        }
    }
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    let mut acc = 0.0;
    for (x, y) in a.iter().zip(b.iter()) {
        acc += x * y;
    }
    acc
}

/// Deterministic `f64` Jacobi-preconditioned Conjugate Gradient solver for SPD `A x = b`.
fn solve_jacobi_pcg(a: &SymCsr, b: &[f64], x: &mut [f64]) {
    let n = b.len();
    x.fill(0.0);
    let b_norm_sq = dot(b, b);
    if b_norm_sq <= 1e-30 {
        return;
    }
    let inv_diag: Vec<f64> = a
        .diag
        .iter()
        .map(|&d| if d > 1e-24 { 1.0 / d } else { 1.0 })
        .collect();
    let mut r = b.to_vec();
    let mut z: Vec<f64> = r.iter().zip(&inv_diag).map(|(ri, di)| ri * di).collect();
    let mut p = z.clone();
    let mut ap = vec![0.0; n];
    let mut rz_old = dot(&r, &z);
    let tol_sq = PCG_TOL * PCG_TOL * b_norm_sq;

    for _ in 0..PCG_MAX_ITERS {
        if dot(&r, &r) <= tol_sq {
            break;
        }
        a.mul(&p, &mut ap);
        let p_ap = dot(&p, &ap);
        if p_ap <= 1e-30 {
            break;
        }
        let alpha = rz_old / p_ap;
        for i in 0..n {
            x[i] += alpha * p[i];
            r[i] -= alpha * ap[i];
        }
        for i in 0..n {
            z[i] = r[i] * inv_diag[i];
        }
        let rz_new = dot(&r, &z);
        if rz_old <= 1e-30 {
            break;
        }
        let beta = rz_new / rz_old;
        for i in 0..n {
            p[i] = z[i] + beta * p[i];
        }
        rz_old = rz_new;
    }
}

/// Computes cotangent of angle at `a` in triangle `(a, b, c)`, clamped to `[0.0, COT_MAX]`.
fn clamped_cot(a: DVec3, b: DVec3, c: DVec3) -> f64 {
    let u = b - a;
    let v = c - a;
    let cos_num = u.dot(v);
    let cross = u.cross(v);
    let sin_den = libm::sqrt(cross.x * cross.x + cross.y * cross.y + cross.z * cross.z);
    if sin_den <= 1e-18 {
        return 0.0;
    }
    (cos_num / sin_den).clamp(0.0, COT_MAX)
}

/// Result summary from automatic heat-diffusion weighting.
pub struct AutoWeightOutcome {
    pub vertices_weighted: usize,
    pub bones_used: Vec<String>,
    pub fallback_components: Vec<usize>,
}

/// Computes Baran & Popović (2007) heat-diffusion vertex weights for `rig_data` on `mesh` and
/// writes them canonically to `weight:<bone>` layers on `mesh`.
pub fn compute_auto_weights(
    mesh: &mut Mesh,
    rig_data: &RigData,
    max_influences: usize,
) -> Result<AutoWeightOutcome, Error> {
    if rig_data.bones.is_empty() {
        return Err(Error::new(
            Code::RigInvalidValue,
            "/rig",
            "rig has no bones for automatic weighting",
        ));
    }
    let bone_names: Vec<String> = rig_data.bones.keys().cloned().collect();
    let bone_segments: Vec<(DVec3, DVec3)> = bone_names
        .iter()
        .map(|name| {
            let b = &rig_data.bones[name];
            (DVec3::from_array(b.head), DVec3::from_array(b.tail))
        })
        .collect();
    let nb = bone_names.len();

    // Deterministic canonical vertex order sorted by vertex ID string.
    let mut vertices: Vec<(String, Vertex, DVec3)> = mesh
        .vertices()
        .map(|v| {
            let id = mesh.id(v).to_owned();
            let pos = DVec3::from_array(mesh.position(v));
            (id, v, pos)
        })
        .collect();
    vertices.sort_by(|a, b| a.0.cmp(&b.0));

    let nv = vertices.len();
    let v_to_idx: BTreeMap<Vertex, usize> = vertices
        .iter()
        .enumerate()
        .map(|(i, (_, v, _))| (*v, i))
        .collect();
    let positions: Vec<DVec3> = vertices.iter().map(|(_, _, p)| *p).collect();
    let tris = extract_triangles(mesh, &v_to_idx);
    let comps = connected_components(nv, &tris);

    // Map each triangle to its component index (all 3 corners lie in the same component).
    let mut v_comp = vec![0_usize; nv];
    let mut v_local = vec![0_usize; nv];
    for (ci, comp) in comps.iter().enumerate() {
        for (li, &gi) in comp.iter().enumerate() {
            v_comp[gi] = ci;
            v_local[gi] = li;
        }
    }
    let mut comp_tris: Vec<Vec<[usize; 3]>> = vec![Vec::new(); comps.len()];
    for tri in &tris {
        let ci = v_comp[tri[0]];
        comp_tris[ci].push([v_local[tri[0]], v_local[tri[1]], v_local[tri[2]]]);
    }

    // Output weights: per-vertex sparse list `(bone_idx, weight)`.
    let mut all_weights: Vec<Vec<(usize, f64)>> = vec![Vec::new(); nv];
    let mut fallback_components = Vec::new();

    for (ci, comp) in comps.iter().enumerate() {
        let cn = comp.len();
        let ctris = &comp_tris[ci];
        let cpos: Vec<DVec3> = comp.iter().map(|&gi| positions[gi]).collect();

        // Build per-vertex distances and ray visibility to bone segments.
        let mut dists = vec![vec![0.0_f64; nb]; cn];
        let mut vis = vec![vec![false; nb]; cn];
        let mut any_visible = false;

        for li in 0..cn {
            let p = cpos[li];
            for (bi, &(ba, bb)) in bone_segments.iter().enumerate() {
                dists[li][bi] = point_segment_distance(p, ba, bb);
                if !ctris.is_empty() {
                    let target = closest_point_on_segment(p, ba, bb);
                    let delta = target - p;
                    let len_sq = delta.dot(delta);
                    let mut blocked = false;
                    if len_sq > 1e-18 {
                        for &[ta, tb, tc] in ctris {
                            if ta == li || tb == li || tc == li {
                                continue;
                            }
                            if segment_hits_triangle(p, delta, cpos[ta], cpos[tb], cpos[tc]) {
                                blocked = true;
                                break;
                            }
                        }
                    }
                    if !blocked {
                        vis[li][bi] = true;
                        any_visible = true;
                    }
                }
            }
        }

        // Dense raw weights [cn][nb].
        let mut raw = vec![vec![0.0_f64; nb]; cn];

        if any_visible && !ctris.is_empty() {
            // Build symmetric positive semi-definite cotangent Laplacian + Voronoi area weights.
            let mut area = vec![0.0_f64; cn];
            let mut edge_weights: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); cn];
            let mut add_edge = |u: usize, v: usize, w: f64| {
                if u != v && w > 0.0 {
                    *edge_weights[u].entry(v).or_insert(0.0) += w;
                    *edge_weights[v].entry(u).or_insert(0.0) += w;
                }
            };
            for &[a, b, c] in ctris {
                let pa = cpos[a];
                let pb = cpos[b];
                let pc = cpos[c];
                let cross = (pb - pa).cross(pc - pa);
                let tri_area =
                    0.5 * libm::sqrt(cross.x * cross.x + cross.y * cross.y + cross.z * cross.z);
                let third = tri_area / 3.0;
                area[a] += third;
                area[b] += third;
                area[c] += third;
                let w_bc = 0.5 * clamped_cot(pa, pb, pc);
                let w_ca = 0.5 * clamped_cot(pb, pc, pa);
                let w_ab = 0.5 * clamped_cot(pc, pa, pb);
                add_edge(b, c, w_bc);
                add_edge(c, a, w_ca);
                add_edge(a, b, w_ab);
            }
            let avg_area = (area.iter().sum::<f64>() / cn.max(1) as f64).max(1e-8);

            // Compute heat diagonal H and prior p_b (Baran & Popović Eq. 1 & 2).
            let mut h_diag = vec![0.0_f64; cn];
            let mut prior = vec![vec![0.0_f64; cn]; nb];
            let mut active_bones = Vec::new();
            let mut bone_has_prior = vec![false; nb];

            for li in 0..cn {
                let mut d_min = f64::INFINITY;
                for bi in 0..nb {
                    if vis[li][bi] && dists[li][bi] < d_min {
                        d_min = dists[li][bi];
                    }
                }
                if !d_min.is_finite() {
                    continue;
                }
                let mut tied = Vec::new();
                for bi in 0..nb {
                    if vis[li][bi] && (dists[li][bi] - d_min).abs() <= DIST_TIE_EPS * d_min.max(1.0)
                    {
                        tied.push(bi);
                    }
                }
                if tied.is_empty() {
                    continue;
                }
                let ai = area[li].max(avg_area * 1e-3);
                h_diag[li] = ai / (d_min * d_min + 1e-6);
                let share = 1.0 / (tied.len() as f64);
                for bi in tied {
                    prior[bi][li] = share;
                    bone_has_prior[bi] = true;
                }
            }
            for (bi, &has) in bone_has_prior.iter().enumerate() {
                if has {
                    active_bones.push(bi);
                }
            }

            // Assemble SPD system matrix A = L + H.
            let mut diag = vec![0.0_f64; cn];
            let mut rows = vec![Vec::new(); cn];
            for li in 0..cn {
                let mut sum = h_diag[li];
                for (&lj, &w) in &edge_weights[li] {
                    rows[li].push((lj, -w));
                    sum += w;
                }
                diag[li] = sum.max(1e-12);
            }
            let sys = SymCsr { diag, rows };

            // Solve (L + H) w_b = H p_b for each bone with nonzero prior.
            let mut rhs = vec![0.0_f64; cn];
            let mut sol = vec![0.0_f64; cn];
            for bi in active_bones {
                for li in 0..cn {
                    rhs[li] = h_diag[li] * prior[bi][li];
                }
                solve_jacobi_pcg(&sys, &rhs, &mut sol);
                for li in 0..cn {
                    raw[li][bi] = sol[li].max(0.0);
                }
            }
        } else {
            // Disconnected component with zero visible bones: smooth inverse-distance fallback.
            fallback_components.push(ci);
            for li in 0..cn {
                for bi in 0..nb {
                    let d = dists[li][bi];
                    let denom = d * d + 1e-6;
                    raw[li][bi] = 1.0 / (denom * denom);
                }
            }
        }

        // Clamp, prune to max_influences, tie-break ascending by bone name, and normalize.
        for li in 0..cn {
            let gi = comp[li];
            let mut entries: Vec<(usize, f64)> = raw[li]
                .iter()
                .enumerate()
                .filter_map(|(bi, &w)| {
                    let w = norm_zero(w.max(0.0));
                    (w > WEIGHT_ZERO_EPS).then_some((bi, w))
                })
                .collect();
            if entries.is_empty() {
                // Guarantee every vertex has weight sum == 1.0 using nearest bone.
                let mut best_b = 0;
                let mut best_d = f64::INFINITY;
                for (bi, &d) in dists[li].iter().enumerate() {
                    if d < best_d {
                        best_d = d;
                        best_b = bi;
                    }
                }
                entries.push((best_b, 1.0));
            }
            entries.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            entries.truncate(max_influences);
            let sum: f64 = entries.iter().map(|(_, w)| *w).sum();
            if sum > 0.0 {
                for (_, w) in &mut entries {
                    *w = norm_zero((*w / sum).clamp(0.0, 1.0));
                }
            }
            all_weights[gi] = entries;
        }
    }

    // Remove existing rig bone layers so re-running weights_auto produces byte-identical layers.
    let existing: BTreeSet<String> = vertex_groups(mesh).into_iter().collect();
    for bone in &bone_names {
        if existing.contains(bone) {
            remove_vertex_group(mesh, bone)
                .map_err(|e| Error::new(Code::RigInvalidValue, "/mesh", e.message))?;
        }
    }

    // Collect bones that receive at least one positive weight (in deterministic sorted order).
    let mut used_bone_indices: BTreeSet<usize> = BTreeSet::new();
    for entries in &all_weights {
        for &(bi, w) in entries {
            if w > 0.0 {
                used_bone_indices.insert(bi);
            }
        }
    }

    let mut bones_used = Vec::with_capacity(used_bone_indices.len());
    for &bi in &used_bone_indices {
        bones_used.push(bone_names[bi].clone());
    }
    for (gi, (_, v, _)) in vertices.iter().enumerate() {
        for &(bi, w) in &all_weights[gi] {
            if w > 0.0 {
                set_vertex_group_weight(mesh, &bone_names[bi], *v, w)
                    .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
            }
        }
    }

    Ok(AutoWeightOutcome {
        vertices_weighted: nv,
        bones_used,
        fallback_components,
    })
}

/// Swaps a `.L` / `.R` suffix on a bone name; center bones stay unchanged.
pub fn mirror_bone_name(name: &str) -> String {
    if let Some(stem) = name.strip_suffix(".L") {
        format!("{stem}.R")
    } else if let Some(stem) = name.strip_suffix(".R") {
        format!("{stem}.L")
    } else {
        name.to_owned()
    }
}

/// Smooths vertex weights across mesh adjacency for `iterations` passes with blend `factor`.
pub fn smooth_weights(
    mesh: &mut Mesh,
    iterations: usize,
    factor: f64,
    select: Option<&[String]>,
) -> Result<usize, Error> {
    if !factor.is_finite() || !(0.0..=1.0).contains(&factor) {
        return Err(Error::new(
            Code::RigInvalidValue,
            "/factor",
            "smooth factor must be finite and in [0.0, 1.0]",
        ));
    }
    let groups = vertex_groups(mesh);
    if groups.is_empty() {
        return Ok(0);
    }
    let selected: Option<BTreeSet<String>> = select.map(|s| s.iter().cloned().collect());
    let mut verts: Vec<(String, Vertex)> = mesh
        .vertices()
        .map(|v| (mesh.id(v).to_owned(), v))
        .collect();
    verts.sort_by(|a, b| a.0.cmp(&b.0));
    let v_to_idx: BTreeMap<Vertex, usize> = verts
        .iter()
        .enumerate()
        .map(|(i, (_, v))| (*v, i))
        .collect();
    let tris = extract_triangles(mesh, &v_to_idx);
    let mut adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); verts.len()];
    for &[a, b, c] in &tris {
        adj[a].insert(b);
        adj[a].insert(c);
        adj[b].insert(a);
        adj[b].insert(c);
        adj[c].insert(a);
        adj[c].insert(b);
    }

    let mut matrix: Vec<Vec<f64>> = vec![vec![0.0; groups.len()]; verts.len()];
    for (gi, g) in groups.iter().enumerate() {
        for (vi, (_, v)) in verts.iter().enumerate() {
            matrix[vi][gi] = vertex_group_weight(mesh, g, *v).unwrap_or(0.0);
        }
    }

    let is_target = |id: &str| selected.as_ref().is_none_or(|s| s.contains(id));

    for _ in 0..iterations {
        let prev = matrix.clone();
        for (vi, (id, _)) in verts.iter().enumerate() {
            if !is_target(id) || adj[vi].is_empty() {
                continue;
            }
            let deg = adj[vi].len() as f64;
            let mut sum = 0.0;
            for gi in 0..groups.len() {
                let mut avg = 0.0;
                for &nj in &adj[vi] {
                    avg += prev[nj][gi];
                }
                avg /= deg;
                let w = norm_zero((prev[vi][gi] * (1.0 - factor) + avg * factor).max(0.0));
                matrix[vi][gi] = w;
                sum += w;
            }
            if sum > 0.0 {
                for gi in 0..groups.len() {
                    matrix[vi][gi] = norm_zero((matrix[vi][gi] / sum).clamp(0.0, 1.0));
                }
            }
        }
    }

    let mut modified = 0usize;
    for (vi, (id, v)) in verts.iter().enumerate() {
        if !is_target(id) {
            continue;
        }
        modified += 1;
        for (gi, g) in groups.iter().enumerate() {
            set_vertex_group_weight(mesh, g, *v, matrix[vi][gi])
                .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
        }
    }
    Ok(modified)
}

/// Mirrors vertex group weights from `from` (`.L` or `.R`) to the opposite side across `axis`.
pub fn mirror_weights(
    mesh: &mut Mesh,
    from: &str,
    axis: usize,
    select: Option<&[String]>,
) -> Result<usize, Error> {
    if from != ".L" && from != ".R" {
        return Err(Error::new(
            Code::RigInvalidValue,
            "/from",
            "mirror source side must be \".L\" or \".R\"",
        ));
    }
    let groups = vertex_groups(mesh);
    if groups.is_empty() {
        return Ok(0);
    }
    let sign = if from == ".L" { 1.0 } else { -1.0 };
    let selected: Option<BTreeSet<String>> = select.map(|s| s.iter().cloned().collect());

    let mut verts: Vec<(String, Vertex, [f64; 3])> = mesh
        .vertices()
        .map(|v| (mesh.id(v).to_owned(), v, mesh.position(v)))
        .collect();
    verts.sort_by(|a, b| a.0.cmp(&b.0));

    // Snapshot all current weights before mutating.
    let mut weights: Vec<BTreeMap<String, f64>> = Vec::with_capacity(verts.len());
    for (_, v, _) in &verts {
        let mut map = BTreeMap::new();
        for g in &groups {
            let w = vertex_group_weight(mesh, g, *v).unwrap_or(0.0);
            if w > 0.0 {
                map.insert(g.clone(), w);
            }
        }
        weights.push(map);
    }

    let mut target_groups: BTreeSet<String> = groups.iter().cloned().collect();
    for g in &groups {
        target_groups.insert(mirror_bone_name(g));
    }

    let mut mirrored = 0usize;
    let mut updates: Vec<(Vertex, BTreeMap<String, f64>)> = Vec::new();
    for (vi, (id, v, pos)) in verts.iter().enumerate() {
        if let Some(sel) = &selected {
            if !sel.contains(id) {
                continue;
            }
        }
        let coord = pos[axis];
        if coord * sign > 1e-6 {
            // Find closest vertex matching the mirrored position.
            let mut mpos = *pos;
            mpos[axis] = -coord;
            let mut best_j = None;
            let mut best_d2 = f64::INFINITY;
            for (vj, (_, _, other_pos)) in verts.iter().enumerate() {
                let dx = other_pos[0] - mpos[0];
                let dy = other_pos[1] - mpos[1];
                let dz = other_pos[2] - mpos[2];
                let d2 = dx * dx + dy * dy + dz * dz;
                if d2 < best_d2 {
                    best_d2 = d2;
                    best_j = Some(vj);
                }
            }
            if let Some(vj) = best_j {
                let mut new_map = BTreeMap::new();
                for (bone, &w) in &weights[vi] {
                    let mb = mirror_bone_name(bone);
                    *new_map.entry(mb).or_insert(0.0) += w;
                }
                updates.push((verts[vj].1, new_map));
                mirrored += 1;
            }
        } else if coord.abs() <= 1e-6 {
            // Center plane vertex: symmetrize paired `.L`/`.R` weights by averaging.
            let mut new_map = BTreeMap::new();
            for g in &target_groups {
                let mg = mirror_bone_name(g);
                if mg == *g {
                    if let Some(&w) = weights[vi].get(g) {
                        new_map.insert(g.clone(), w);
                    }
                } else {
                    let wa = weights[vi].get(g).copied().unwrap_or(0.0);
                    let wb = weights[vi].get(&mg).copied().unwrap_or(0.0);
                    let avg = 0.5 * (wa + wb);
                    if avg > 0.0 {
                        new_map.insert(g.clone(), avg);
                    }
                }
            }
            updates.push((*v, new_map));
            mirrored += 1;
        }
    }

    for (v, map) in updates {
        for g in &target_groups {
            let w = norm_zero(map.get(g).copied().unwrap_or(0.0).clamp(0.0, 1.0));
            set_vertex_group_weight(mesh, g, v, w)
                .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
        }
    }
    Ok(mirrored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcg_zero_rhs_and_early_exit() {
        let sys = SymCsr {
            diag: vec![1.0, 0.0],
            rows: vec![vec![], vec![]],
        };
        let mut x = vec![1.0, 1.0];
        solve_jacobi_pcg(&sys, &[0.0, 0.0], &mut x);
        assert_eq!(x, vec![0.0, 0.0]);
        solve_jacobi_pcg(&sys, &[0.0, 1.0], &mut x);
        assert_eq!(x, vec![0.0, 0.0]);
    }
}
