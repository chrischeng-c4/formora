//! Garland-Heckbert quadric error metrics (QEM) edge-collapse decimation.
use crate::triangulate;
use formora_core::error::Error;
use formora_core::mesh::topology::Mesh;
use formora_core::modifier::DecimateParams;
use formora_core::operation::Result;
use glam::{DMat3, DVec3};
use std::collections::{BTreeMap, BTreeSet};

/// Symmetric 4x4 quadric stored as 10 upper-triangular coefficients:
/// `[a00, a01, a02, a03, a11, a12, a13, a22, a23, a33]`.
#[derive(Clone, Copy, Default)]
struct Quadric([f64; 10]);

impl Quadric {
    fn from_plane(n: DVec3, d: f64, weight: f64) -> Self {
        let (a, b, c) = (n.x, n.y, n.z);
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

    fn add(self, other: Self) -> Self {
        let mut out = [0.0; 10];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = self.0[i] + other.0[i];
        }
        Self(out)
    }

    fn evaluate(&self, p: DVec3) -> f64 {
        let m = &self.0;
        let (x, y, z) = (p.x, p.y, p.z);
        (m[0] * x * x
            + 2.0 * m[1] * x * y
            + 2.0 * m[2] * x * z
            + 2.0 * m[3] * x
            + m[4] * y * y
            + 2.0 * m[5] * y * z
            + 2.0 * m[6] * y
            + m[7] * z * z
            + 2.0 * m[8] * z
            + m[9])
            .max(0.0)
    }

    fn optimal_position(&self, p0: DVec3, p1: DVec3) -> (DVec3, f64) {
        let m = &self.0;
        let mat = DMat3::from_cols(
            DVec3::new(m[0], m[1], m[2]),
            DVec3::new(m[1], m[4], m[5]),
            DVec3::new(m[2], m[5], m[7]),
        );
        let det = mat.determinant();
        let rhs = DVec3::new(-m[3], -m[6], -m[8]);
        let mid = (p0 + p1) * 0.5;
        let edge_len = (p1 - p0).length();

        let mut best_p = mid;
        let mut best_e = self.evaluate(mid);
        for cand in [p0, p1] {
            let e = self.evaluate(cand);
            if e < best_e {
                best_e = e;
                best_p = cand;
            }
        }
        if det.abs() > 1e-12 {
            let solved = mat.inverse() * rhs;
            if solved.is_finite() && (solved - mid).length() <= edge_len * 2.0 + 1e-6 {
                let e = self.evaluate(solved);
                if e <= best_e {
                    best_e = e;
                    best_p = solved;
                }
            }
        }
        (best_p, best_e)
    }
}

fn edge_key(a: usize, b: usize) -> (usize, usize) {
    if a < b { (a, b) } else { (b, a) }
}

fn tri_normal(p0: DVec3, p1: DVec3, p2: DVec3) -> DVec3 {
    (p1 - p0).cross(p2 - p0)
}

fn extract_triangles(mesh: &Mesh) -> (Vec<DVec3>, Vec<[usize; 3]>) {
    let v_idx: BTreeMap<_, usize> = mesh.vertices().enumerate().map(|(i, v)| (v, i)).collect();
    let positions: Vec<DVec3> = mesh
        .vertices()
        .map(|v| DVec3::from_array(mesh.position(v)))
        .collect();
    let tri_out = triangulate(mesh);
    let tris: Vec<[usize; 3]> = tri_out
        .triangles
        .into_iter()
        .map(|t| t.map(|c| v_idx[&mesh.corner_vertex(c)]))
        .collect();
    (positions, tris)
}

/// Applies deterministic QEM edge-collapse decimation.
pub fn apply(input: &Mesh, params: &DecimateParams) -> Result<Mesh> {
    let (mut positions, mut tris) = extract_triangles(input);
    let initial_faces = tris.len();
    if initial_faces == 0 {
        return Ok(input.clone());
    }

    let target_faces = match params.target_faces {
        Some(tf) => tf.min(initial_faces),
        None => libm::round(initial_faces as f64 * params.ratio).max(4.0) as usize,
    };
    if target_faces >= initial_faces {
        return Ok(input.clone());
    }

    let nv = positions.len();
    let nt = tris.len();
    let mut v_alive = vec![true; nv];
    let mut f_alive = vec![true; nt];
    let mut v_faces: Vec<Vec<usize>> = vec![Vec::new(); nv];
    let mut edge_counts: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut quadrics = vec![Quadric::default(); nv];

    for (fi, t) in tris.iter().enumerate() {
        let (p0, p1, p2) = (positions[t[0]], positions[t[1]], positions[t[2]]);
        let cross = tri_normal(p0, p1, p2);
        let len = cross.length();
        if len > 1e-18 {
            let n = cross / len;
            let d = -n.dot(p0);
            let q = Quadric::from_plane(n, d, len * 0.5);
            for &vi in t {
                quadrics[vi] = quadrics[vi].add(q);
            }
        }
        for i in 0..3 {
            v_faces[t[i]].push(fi);
            *edge_counts
                .entry(edge_key(t[i], t[(i + 1) % 3]))
                .or_insert(0) += 1;
        }
    }

    // Add perpendicular penalty planes on boundary edges to keep open borders intact.
    for (&(u, v), &count) in &edge_counts {
        if count == 1 {
            let p0 = positions[u];
            let p1 = positions[v];
            let edge_dir = p1 - p0;
            // Find the single incident face normal.
            let mut fn_dir = DVec3::Z;
            for &fi in &v_faces[u] {
                let t = tris[fi];
                if t.contains(&v) {
                    let cross = tri_normal(positions[t[0]], positions[t[1]], positions[t[2]]);
                    if cross.length_squared() > 1e-24 {
                        fn_dir = cross.normalize();
                    }
                    break;
                }
            }
            let pen = edge_dir.cross(fn_dir);
            let plen = pen.length();
            if plen > 1e-18 {
                let n = pen / plen;
                let d = -n.dot(p0);
                let q = Quadric::from_plane(n, d, edge_dir.length() * 100.0);
                quadrics[u] = quadrics[u].add(q);
                quadrics[v] = quadrics[v].add(q);
            }
        }
    }

    // Ordered queue: (error_bits, u, v, version_u, version_v, target_pos).
    let mut v_ver = vec![0u64; nv];
    let mut queue: BTreeSet<(u64, usize, usize, u64, u64)> = BTreeSet::new();
    let mut edge_best: BTreeMap<(usize, usize), (f64, DVec3)> = BTreeMap::new();

    let push_edge = |u: usize,
                     v: usize,
                     positions: &[DVec3],
                     quadrics: &[Quadric],
                     v_ver: &[u64],
                     queue: &mut BTreeSet<(u64, usize, usize, u64, u64)>,
                     edge_best: &mut BTreeMap<(usize, usize), (f64, DVec3)>| {
        let k = edge_key(u, v);
        let q = quadrics[k.0].add(quadrics[k.1]);
        let (pos, err) = q.optimal_position(positions[k.0], positions[k.1]);
        let bits = err.to_bits();
        edge_best.insert(k, (err, pos));
        queue.insert((bits, k.0, k.1, v_ver[k.0], v_ver[k.1]));
    };

    for &(u, v) in edge_counts.keys() {
        push_edge(
            u,
            v,
            &positions,
            &quadrics,
            &v_ver,
            &mut queue,
            &mut edge_best,
        );
    }

    let mut live_faces = initial_faces;

    while live_faces > target_faces {
        let Some(&(err_bits, u, v, vu, vv)) = queue.iter().next() else {
            break;
        };
        queue.remove(&(err_bits, u, v, vu, vv));
        if !v_alive[u] || !v_alive[v] || vu != v_ver[u] || vv != v_ver[v] {
            continue;
        }
        let Some(&(_, new_pos)) = edge_best.get(&(u, v)) else {
            continue;
        };

        // Collect neighbors of u and v for link condition & flip checks.
        let mut adj_u: BTreeSet<usize> = BTreeSet::new();
        for &fi in &v_faces[u] {
            if f_alive[fi] {
                for &w in &tris[fi] {
                    if w != u {
                        adj_u.insert(w);
                    }
                }
            }
        }
        let mut adj_v: BTreeSet<usize> = BTreeSet::new();
        for &fi in &v_faces[v] {
            if f_alive[fi] {
                for &w in &tris[fi] {
                    if w != v {
                        adj_v.insert(w);
                    }
                }
            }
        }
        // Reject if edge is no longer present.
        if !adj_u.contains(&v) {
            continue;
        }

        // Count faces shared by (u, v).
        let mut shared_faces = 0usize;
        for &fi in &v_faces[u] {
            if f_alive[fi] && tris[fi].contains(&v) {
                shared_faces += 1;
            }
        }
        // Link condition: common neighbors should equal shared faces count.
        let common_count = adj_u.intersection(&adj_v).count();
        if shared_faces == 0 || common_count != shared_faces {
            continue;
        }

        // Prevent normal flips on surviving incident triangles.
        let mut flips = false;
        for &fi in v_faces[u].iter().chain(v_faces[v].iter()) {
            if !f_alive[fi] {
                continue;
            }
            let t = tris[fi];
            if t.contains(&u) && t.contains(&v) {
                continue;
            }
            let old_n = tri_normal(positions[t[0]], positions[t[1]], positions[t[2]]);
            let np = t.map(|w| {
                if w == u || w == v {
                    new_pos
                } else {
                    positions[w]
                }
            });
            let new_n = tri_normal(np[0], np[1], np[2]);
            if new_n.length_squared() < 1e-24 || old_n.dot(new_n) <= 0.0 {
                flips = true;
                break;
            }
        }
        if flips {
            continue;
        }

        // Collapse v into u.
        positions[u] = new_pos;
        quadrics[u] = quadrics[u].add(quadrics[v]);
        v_alive[v] = false;
        v_ver[u] += 1;
        v_ver[v] += 1;

        let v_inc = std::mem::take(&mut v_faces[v]);
        let mut touched_neighbors: BTreeSet<usize> = BTreeSet::new();

        for &fi in &v_faces[u] {
            if !f_alive[fi] {
                continue;
            }
            if tris[fi].contains(&v) {
                f_alive[fi] = false;
                live_faces -= 1;
            } else {
                for &w in &tris[fi] {
                    if w != u {
                        touched_neighbors.insert(w);
                    }
                }
            }
        }
        for fi in v_inc {
            if !f_alive[fi] {
                continue;
            }
            if tris[fi].contains(&u) {
                f_alive[fi] = false;
                live_faces -= 1;
                continue;
            }
            for w in &mut tris[fi] {
                if *w == v {
                    *w = u;
                } else {
                    touched_neighbors.insert(*w);
                }
            }
            v_faces[u].push(fi);
        }
        v_faces[u].retain(|&fi| f_alive[fi]);

        for &w in &touched_neighbors {
            if v_alive[w] {
                push_edge(
                    u,
                    w,
                    &positions,
                    &quadrics,
                    &v_ver,
                    &mut queue,
                    &mut edge_best,
                );
            }
        }
    }

    // Compact surviving vertices and faces deterministically.
    let mut remap: BTreeMap<usize, u32> = BTreeMap::new();
    let mut out_pos: Vec<[f64; 3]> = Vec::new();
    let mut out_faces: Vec<[u32; 3]> = Vec::new();
    for (fi, &alive) in f_alive.iter().enumerate() {
        if !alive {
            continue;
        }
        let t = tris[fi];
        let mut f = [0u32; 3];
        for (i, &vi) in t.iter().enumerate() {
            let next_id = out_pos.len() as u32;
            let mapped = *remap.entry(vi).or_insert_with(|| {
                out_pos.push(positions[vi].to_array());
                next_id
            });
            f[i] = mapped;
        }
        if f[0] != f[1] && f[1] != f[2] && f[2] != f[0] {
            out_faces.push(f);
        }
    }

    Mesh::from_faces(&out_pos, &out_faces)
        .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))
}
