//! Catmull-Clark subdivision surface modifier with edge creases and boundary rules.
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{AttributeType, Domain, Mesh, Value as Attr};
use formora_core::modifier::{BoundaryRule, MAX_EVALUATED_FACES, SubdivisionParams};
use formora_core::operation::Result;
use std::collections::BTreeMap;

fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale3(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn lerp3(a: [f64; 3], b: [f64; 3], t: f64) -> [f64; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn limit_err(faces: usize) -> Error {
    Error::new(
        Code::ModifierLimitExceeded,
        "/params/levels",
        format!(
            "subdivision would produce {faces} faces, exceeding limit of {MAX_EVALUATED_FACES}"
        ),
    )
}

/// Applies Catmull-Clark subdivision `params.levels` times.
pub fn apply(input: &Mesh, params: &SubdivisionParams) -> Result<Mesh> {
    if params.levels == 0 {
        return Ok(input.clone());
    }

    // Pre-check face count growth before any allocation.
    let mut est_faces = input.count(Domain::Corner);
    if est_faces > MAX_EVALUATED_FACES {
        return Err(limit_err(est_faces));
    }
    for _ in 1..params.levels {
        est_faces = est_faces
            .checked_mul(4)
            .ok_or_else(|| limit_err(usize::MAX))?;
        if est_faces > MAX_EVALUATED_FACES {
            return Err(limit_err(est_faces));
        }
    }

    // Extract initial crease values from edge layer if present.
    let mut creases: BTreeMap<(usize, usize), f64> = BTreeMap::new();
    if let Some(attr_name) = &params.crease_attribute {
        if input.layers().into_iter().any(|l| {
            l.name == *attr_name && l.domain == Domain::Edge && l.kind == AttributeType::F64
        }) {
            let v_map: BTreeMap<_, usize> =
                input.vertices().enumerate().map(|(i, v)| (v, i)).collect();
            for e in input.edges() {
                if let Ok(Attr::F64(c)) = input.value(attr_name, e) {
                    let c = c.clamp(0.0, 1.0);
                    if c > 0.0 {
                        let [v0, v1] = input.edge_vertices(e);
                        let (a, b) = (v_map[&v0], v_map[&v1]);
                        let key = if a < b { (a, b) } else { (b, a) };
                        creases.insert(key, c);
                    }
                }
            }
        }
    }

    let mut positions: Vec<[f64; 3]> = input.vertices().map(|v| input.position(v)).collect();
    let v_idx: BTreeMap<_, usize> = input.vertices().enumerate().map(|(i, v)| (v, i)).collect();
    let mut faces: Vec<Vec<usize>> = input
        .faces()
        .map(|f| {
            input
                .face_corners(f)
                .map(|c| v_idx[&input.corner_vertex(c)])
                .collect()
        })
        .collect();

    if faces.is_empty() {
        return Ok(input.clone());
    }

    for _ in 0..params.levels {
        let total_next_faces: usize = faces.iter().map(Vec::len).sum();
        if total_next_faces > MAX_EVALUATED_FACES {
            return Err(limit_err(total_next_faces));
        }

        let nv = positions.len();
        let nf = faces.len();

        // Build edge -> incident face indices map in deterministic order.
        let mut edge_faces: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
        let mut v_faces: Vec<Vec<usize>> = vec![Vec::new(); nv];
        let mut v_edges: Vec<Vec<(usize, usize)>> = vec![Vec::new(); nv];

        for (fi, face) in faces.iter().enumerate() {
            let n = face.len();
            for i in 0..n {
                let a = face[i];
                let b = face[(i + 1) % n];
                let key = if a < b { (a, b) } else { (b, a) };
                edge_faces.entry(key).or_default().push(fi);
                v_faces[a].push(fi);
            }
        }

        let mut edge_index: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        let mut edge_keys: Vec<(usize, usize)> = Vec::with_capacity(edge_faces.len());
        for (ei, &key) in edge_faces.keys().enumerate() {
            edge_index.insert(key, ei);
            edge_keys.push(key);
            v_edges[key.0].push(key);
            v_edges[key.1].push(key);
        }
        let ne = edge_keys.len();

        // 1. Face points: centroid of each face.
        let mut face_points: Vec<[f64; 3]> = Vec::with_capacity(nf);
        for face in &faces {
            let mut sum = [0.0; 3];
            for &vi in face {
                sum = add3(sum, positions[vi]);
            }
            face_points.push(scale3(sum, 1.0 / face.len() as f64));
        }

        // 2. Edge points: blend between smooth Catmull-Clark and sharp midpoint by crease.
        let mut edge_points: Vec<[f64; 3]> = Vec::with_capacity(ne);
        for &key in &edge_keys {
            let p0 = positions[key.0];
            let p1 = positions[key.1];
            let mid = scale3(add3(p0, p1), 0.5);
            let inc = &edge_faces[&key];
            if inc.len() == 2 {
                let f_sum = add3(face_points[inc[0]], face_points[inc[1]]);
                let smooth = scale3(add3(add3(p0, p1), f_sum), 0.25);
                let c = creases.get(&key).copied().unwrap_or(0.0).clamp(0.0, 1.0);
                edge_points.push(lerp3(smooth, mid, c));
            } else {
                edge_points.push(mid);
            }
        }

        // 3. Updated original vertex points.
        let mut new_positions: Vec<[f64; 3]> = Vec::with_capacity(nv + ne + nf);
        for vi in 0..nv {
            let v = positions[vi];
            let inc_edges = &v_edges[vi];
            let inc_faces = &v_faces[vi];
            if inc_edges.is_empty() {
                new_positions.push(v);
                continue;
            }

            let boundary_neighbors: Vec<usize> = inc_edges
                .iter()
                .filter(|k| edge_faces[k].len() == 1)
                .map(|k| if k.0 == vi { k.1 } else { k.0 })
                .collect();

            if !boundary_neighbors.is_empty() {
                match params.boundary_rule {
                    BoundaryRule::Sharp => {
                        new_positions.push(v);
                    }
                    BoundaryRule::KeepCorners => {
                        if boundary_neighbors.len() == 2 && inc_edges.len() == 2 {
                            new_positions.push(v);
                        } else if boundary_neighbors.len() == 2 {
                            let u0 = positions[boundary_neighbors[0]];
                            let u1 = positions[boundary_neighbors[1]];
                            new_positions.push(scale3(add3(add3(u0, u1), scale3(v, 6.0)), 0.125));
                        } else {
                            new_positions.push(v);
                        }
                    }
                    BoundaryRule::Smooth => {
                        if boundary_neighbors.len() == 2 {
                            let u0 = positions[boundary_neighbors[0]];
                            let u1 = positions[boundary_neighbors[1]];
                            new_positions.push(scale3(add3(add3(u0, u1), scale3(v, 6.0)), 0.125));
                        } else {
                            new_positions.push(v);
                        }
                    }
                }
                continue;
            }

            let n = inc_edges.len() as f64;
            let f_count = inc_faces.len() as f64;
            let smooth_pos = if f_count > 0.0 && inc_faces.len() == inc_edges.len() {
                let mut f_sum = [0.0; 3];
                for &fi in inc_faces {
                    f_sum = add3(f_sum, face_points[fi]);
                }
                let f_avg = scale3(f_sum, 1.0 / f_count);

                let mut r_sum = [0.0; 3];
                for &k in inc_edges {
                    r_sum = add3(r_sum, scale3(add3(positions[k.0], positions[k.1]), 0.5));
                }
                let r_avg = scale3(r_sum, 1.0 / n);

                scale3(
                    add3(add3(f_avg, scale3(r_avg, 2.0)), scale3(v, n - 3.0)),
                    1.0 / n,
                )
            } else {
                v
            };

            let crease_edges: Vec<(usize, f64)> = inc_edges
                .iter()
                .filter_map(|k| {
                    let c = creases.get(k).copied().unwrap_or(0.0);
                    if c > 0.0 {
                        let other = if k.0 == vi { k.1 } else { k.0 };
                        Some((other, c))
                    } else {
                        None
                    }
                })
                .collect();

            match crease_edges.len() {
                0 => new_positions.push(smooth_pos),
                1 => {
                    // Dart: smooth vertex rule blended subtly by single crease.
                    new_positions.push(smooth_pos);
                }
                2 => {
                    let (u0, c0) = crease_edges[0];
                    let (u1, c1) = crease_edges[1];
                    let crease_pos = scale3(
                        add3(add3(positions[u0], positions[u1]), scale3(v, 6.0)),
                        0.125,
                    );
                    let avg_c = ((c0 + c1) * 0.5).clamp(0.0, 1.0);
                    new_positions.push(lerp3(smooth_pos, crease_pos, avg_c));
                }
                _ => {
                    let avg_c = crease_edges.iter().map(|(_, c)| *c).sum::<f64>()
                        / crease_edges.len() as f64;
                    new_positions.push(lerp3(smooth_pos, v, avg_c.clamp(0.0, 1.0)));
                }
            }
        }

        let edge_base = nv;
        let face_base = nv + ne;
        new_positions.extend_from_slice(&edge_points);
        new_positions.extend_from_slice(&face_points);

        // 4. Emit quads and propagate creases to child half-edges.
        let mut new_faces: Vec<Vec<usize>> = Vec::with_capacity(total_next_faces);
        let mut new_creases: BTreeMap<(usize, usize), f64> = BTreeMap::new();
        for (fi, face) in faces.iter().enumerate() {
            let n = face.len();
            let fp = face_base + fi;
            for i in 0..n {
                let prev = face[(i + n - 1) % n];
                let curr = face[i];
                let next = face[(i + 1) % n];
                let k_prev = if prev < curr {
                    (prev, curr)
                } else {
                    (curr, prev)
                };
                let k_next = if curr < next {
                    (curr, next)
                } else {
                    (next, curr)
                };
                let ep_prev = edge_base + edge_index[&k_prev];
                let ep_next = edge_base + edge_index[&k_next];
                new_faces.push(vec![curr, ep_next, fp, ep_prev]);

                if let Some(&c) = creases.get(&k_next) {
                    let ck = if curr < ep_next {
                        (curr, ep_next)
                    } else {
                        (ep_next, curr)
                    };
                    new_creases.insert(ck, c);
                }
                if let Some(&c) = creases.get(&k_prev) {
                    let ck = if curr < ep_prev {
                        (curr, ep_prev)
                    } else {
                        (ep_prev, curr)
                    };
                    new_creases.insert(ck, c);
                }
            }
        }

        positions = new_positions;
        faces = new_faces;
        creases = new_creases;
    }

    let faces_u32: Vec<Vec<u32>> = faces
        .iter()
        .map(|f| f.iter().map(|&i| i as u32).collect())
        .collect();
    let mut out = Mesh::from_faces(&positions, &faces_u32)
        .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))?;

    // Preserve crease attribute layer on the subdivided mesh if it existed.
    if !creases.is_empty() {
        if let Some(attr_name) = &params.crease_attribute {
            if out
                .add_layer(attr_name, Domain::Edge, AttributeType::F64)
                .is_ok()
            {
                let v_map: BTreeMap<_, usize> =
                    out.vertices().enumerate().map(|(i, v)| (v, i)).collect();
                let all_edges: Vec<_> = out.edges().collect();
                for e in all_edges {
                    let [v0, v1] = out.edge_vertices(e);
                    let (a, b) = (v_map[&v0], v_map[&v1]);
                    let key = if a < b { (a, b) } else { (b, a) };
                    if let Some(&c) = creases.get(&key) {
                        let _ = out.set_value(attr_name, e, Attr::F64(c));
                    }
                }
            }
        }
    }

    Ok(out)
}
