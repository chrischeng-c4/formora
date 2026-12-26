//! Weld modifier: merges vertices within a distance threshold deterministically.
use formora_core::error::Error;
use formora_core::mesh::topology::{Domain, Mesh};
use formora_core::modifier::WeldParams;
use formora_core::operation::Result;
use std::collections::BTreeMap;

fn find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn union(parent: &mut [usize], a: usize, b: usize) {
    let ra = find(parent, a);
    let rb = find(parent, b);
    if ra == rb {
        return;
    }
    if ra < rb {
        parent[rb] = ra;
    } else {
        parent[ra] = rb;
    }
}

/// Merges vertices within `params.distance` metres using a deterministic `BTreeMap` spatial grid.
pub fn apply(input: &Mesh, params: &WeldParams) -> Result<Mesh> {
    let nv = input.count(Domain::Vertex);
    if nv == 0 || params.distance <= 0.0 {
        return Ok(input.clone());
    }

    let d = params.distance;
    let d_sq = d * d;
    let positions: Vec<[f64; 3]> = input.vertices().map(|v| input.position(v)).collect();
    let v_idx: BTreeMap<_, usize> = input.vertices().enumerate().map(|(i, v)| (v, i)).collect();

    let mut parent: Vec<usize> = (0..nv).collect();
    let mut grid: BTreeMap<(i64, i64, i64), Vec<usize>> = BTreeMap::new();

    for (i, &p) in positions.iter().enumerate() {
        let cx = libm::floor(p[0] / d) as i64;
        let cy = libm::floor(p[1] / d) as i64;
        let cz = libm::floor(p[2] / d) as i64;

        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(bucket) = grid.get(&(cx + dx, cy + dy, cz + dz)) {
                        for &j in bucket {
                            let q = positions[j];
                            let dist_sq = (p[0] - q[0]) * (p[0] - q[0])
                                + (p[1] - q[1]) * (p[1] - q[1])
                                + (p[2] - q[2]) * (p[2] - q[2]);
                            if dist_sq <= d_sq {
                                union(&mut parent, i, j);
                            }
                        }
                    }
                }
            }
        }
        grid.entry((cx, cy, cz)).or_default().push(i);
    }

    // Compact surviving vertices keeping smallest-index representative position.
    let mut root_to_new: BTreeMap<usize, u32> = BTreeMap::new();
    let mut out_pos: Vec<[f64; 3]> = Vec::new();
    let mut v_remap: Vec<u32> = Vec::with_capacity(nv);
    for i in 0..nv {
        let root = find(&mut parent, i);
        let next_id = out_pos.len() as u32;
        let new_i = *root_to_new.entry(root).or_insert_with(|| {
            out_pos.push(positions[root]);
            next_id
        });
        v_remap.push(new_i);
    }

    let mut out_faces: Vec<Vec<u32>> = Vec::new();
    for f in input.faces() {
        let mut loop_vs: Vec<u32> = Vec::new();
        for c in input.face_corners(f) {
            let vi = v_remap[v_idx[&input.corner_vertex(c)]];
            if loop_vs.last() != Some(&vi) {
                loop_vs.push(vi);
            }
        }
        if loop_vs.len() >= 2 && loop_vs.first() == loop_vs.last() {
            loop_vs.pop();
        }
        if loop_vs.len() >= 3 {
            out_faces.push(loop_vs);
        }
    }

    Mesh::from_faces(&out_pos, &out_faces)
        .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))
}
