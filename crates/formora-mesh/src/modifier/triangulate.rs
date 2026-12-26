//! Triangulate modifier: splits polygons with >3 corners into triangles while preserving attributes.
use crate::triangulate;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Corner, Domain, Face, Mesh};
use formora_core::modifier::{MAX_EVALUATED_FACES, TriangulateMethod, TriangulateParams};
use formora_core::operation::Result;
use std::collections::BTreeMap;

/// Applies triangulation to all faces of `input`, preserving vertex, edge, face, and corner layers.
pub fn apply(input: &Mesh, params: &TriangulateParams) -> Result<Mesh> {
    let nf = input.count(Domain::Face);
    let nc = input.count(Domain::Corner);
    let est_tris = nc.saturating_sub(nf.saturating_mul(2));
    if est_tris > MAX_EVALUATED_FACES {
        return Err(Error::new(
            Code::ModifierLimitExceeded,
            "/entity",
            format!(
                "triangulation would produce {est_tris} faces, exceeding limit of {MAX_EVALUATED_FACES}"
            ),
        ));
    }

    let orig_verts: Vec<_> = input.vertices().collect();
    let v_idx: BTreeMap<_, u32> = orig_verts
        .iter()
        .enumerate()
        .map(|(i, &v)| (v, i as u32))
        .collect();
    let positions: Vec<[f64; 3]> = orig_verts.iter().map(|&v| input.position(v)).collect();

    let mut tris: Vec<([u32; 3], Face, [Corner; 3])> = Vec::with_capacity(est_tris);
    match params.method {
        TriangulateMethod::EarClip => {
            let tri_out = triangulate(input);
            for t in tri_out.triangles {
                let face = input.corner_face(t[0]);
                let vs = t.map(|c| v_idx[&input.corner_vertex(c)]);
                tris.push((vs, face, t));
            }
        }
        TriangulateMethod::Fan => {
            for f in input.faces() {
                let cs: Vec<_> = input.face_corners(f).collect();
                for i in 1..(cs.len().saturating_sub(1)) {
                    let t = [cs[0], cs[i], cs[i + 1]];
                    let vs = t.map(|c| v_idx[&input.corner_vertex(c)]);
                    tris.push((vs, f, t));
                }
            }
        }
    }

    let faces: Vec<[u32; 3]> = tris.iter().map(|&(vs, _, _)| vs).collect();
    let mut out = Mesh::from_faces(&positions, &faces)
        .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))?;

    let layers = input.layers();
    if !layers.is_empty() {
        let out_verts: Vec<_> = out.vertices().collect();
        let out_faces: Vec<_> = out.faces().collect();
        let out_edges: Vec<_> = out.edges().collect();
        let orig_edges: BTreeMap<(u32, u32), _> = input
            .edges()
            .map(|e| {
                let [a, b] = input.edge_vertices(e);
                let (ia, ib) = (v_idx[&a], v_idx[&b]);
                let key = if ia < ib { (ia, ib) } else { (ib, ia) };
                (key, e)
            })
            .collect();
        let out_v_idx: BTreeMap<_, u32> = out_verts
            .iter()
            .enumerate()
            .map(|(i, &v)| (v, i as u32))
            .collect();

        for layer in &layers {
            if out
                .add_layer(&layer.name, layer.domain, layer.kind)
                .is_err()
            {
                continue;
            }
            match layer.domain {
                Domain::Vertex => {
                    for (i, &orig_v) in orig_verts.iter().enumerate() {
                        if let Ok(val) = input.value(&layer.name, orig_v) {
                            let _ = out.set_value(&layer.name, out_verts[i], val);
                        }
                    }
                }
                Domain::Edge => {
                    for &out_e in &out_edges {
                        let [a, b] = out.edge_vertices(out_e);
                        let (ia, ib) = (out_v_idx[&a], out_v_idx[&b]);
                        let key = if ia < ib { (ia, ib) } else { (ib, ia) };
                        if let Some(&orig_e) = orig_edges.get(&key) {
                            if let Ok(val) = input.value(&layer.name, orig_e) {
                                let _ = out.set_value(&layer.name, out_e, val);
                            }
                        }
                    }
                }
                Domain::Face => {
                    for (fi, &(_, src_f, _)) in tris.iter().enumerate() {
                        if let Ok(val) = input.value(&layer.name, src_f) {
                            let _ = out.set_value(&layer.name, out_faces[fi], val);
                        }
                    }
                }
                Domain::Corner => {
                    for (fi, &(_, _, src_cs)) in tris.iter().enumerate() {
                        let out_cs: Vec<_> = out.face_corners(out_faces[fi]).collect();
                        for (ci, &src_c) in src_cs.iter().enumerate() {
                            if let Ok(val) = input.value(&layer.name, src_c) {
                                let _ = out.set_value(&layer.name, out_cs[ci], val);
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(out)
}
