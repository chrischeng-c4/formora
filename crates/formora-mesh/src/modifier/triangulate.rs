//! Triangulate modifier: splits polygons with >3 corners into triangles.
use crate::triangulate;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Domain, Mesh};
use formora_core::modifier::{MAX_EVALUATED_FACES, TriangulateMethod, TriangulateParams};
use formora_core::operation::Result;
use std::collections::BTreeMap;

/// Applies triangulation to all faces of `input`.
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

    let v_idx: BTreeMap<_, u32> = input
        .vertices()
        .enumerate()
        .map(|(i, v)| (v, i as u32))
        .collect();
    let positions: Vec<[f64; 3]> = input.vertices().map(|v| input.position(v)).collect();

    let faces: Vec<[u32; 3]> = match params.method {
        TriangulateMethod::EarClip => {
            let tri_out = triangulate(input);
            tri_out
                .triangles
                .into_iter()
                .map(|t| t.map(|c| v_idx[&input.corner_vertex(c)]))
                .collect()
        }
        TriangulateMethod::Fan => {
            let mut out = Vec::with_capacity(est_tris);
            for f in input.faces() {
                let vs: Vec<u32> = input
                    .face_corners(f)
                    .map(|c| v_idx[&input.corner_vertex(c)])
                    .collect();
                for i in 1..(vs.len().saturating_sub(1)) {
                    out.push([vs[0], vs[i], vs[i + 1]]);
                }
            }
            out
        }
    };

    Mesh::from_faces(&positions, &faces)
        .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))
}
