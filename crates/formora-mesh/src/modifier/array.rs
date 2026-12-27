//! Array modifier: repeats a mesh along constant and relative offsets.
use super::weld;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Domain, Mesh};
use formora_core::modifier::{ArrayParams, MAX_EVALUATED_FACES, WeldParams};
use formora_core::operation::Result;
use std::collections::BTreeMap;

/// Applies the array modifier to `input`.
pub fn apply(input: &Mesh, params: &ArrayParams) -> Result<Mesh> {
    if params.count == 1 {
        return Ok(input.clone());
    }
    let nf = input.count(Domain::Face);
    let est_faces = nf.checked_mul(params.count).ok_or_else(|| {
        Error::new(
            Code::ModifierLimitExceeded,
            "/params/count",
            "array face count overflow",
        )
    })?;
    if est_faces > MAX_EVALUATED_FACES {
        return Err(Error::new(
            Code::ModifierLimitExceeded,
            "/params/count",
            format!(
                "array would produce {est_faces} faces, exceeding limit of {MAX_EVALUATED_FACES}"
            ),
        ));
    }

    let nv = input.count(Domain::Vertex);
    if nv == 0 {
        return Ok(input.clone());
    }

    let base_pos: Vec<[f64; 3]> = input.vertices().map(|v| input.position(v)).collect();
    let v_idx: BTreeMap<_, u32> = input
        .vertices()
        .enumerate()
        .map(|(i, v)| (v, i as u32))
        .collect();
    let base_faces: Vec<Vec<u32>> = input
        .faces()
        .map(|f| {
            input
                .face_corners(f)
                .map(|c| v_idx[&input.corner_vertex(c)])
                .collect()
        })
        .collect();

    let mut min_p = base_pos[0];
    let mut max_p = base_pos[0];
    for &p in &base_pos {
        for a in 0..3 {
            min_p[a] = min_p[a].min(p[a]);
            max_p[a] = max_p[a].max(p[a]);
        }
    }
    let step = [
        params.offset[0] + params.relative_offset[0] * (max_p[0] - min_p[0]),
        params.offset[1] + params.relative_offset[1] * (max_p[1] - min_p[1]),
        params.offset[2] + params.relative_offset[2] * (max_p[2] - min_p[2]),
    ];

    let total_verts = nv.checked_mul(params.count).ok_or_else(|| {
        Error::new(
            Code::ModifierLimitExceeded,
            "/params/count",
            "array vertex count overflow",
        )
    })?;
    let mut positions = Vec::with_capacity(total_verts);
    let mut faces: Vec<Vec<u32>> = Vec::with_capacity(est_faces);

    for i in 0..params.count {
        let s = i as f64;
        let base_v = (i * nv) as u32;
        for &p in &base_pos {
            positions.push([p[0] + step[0] * s, p[1] + step[1] * s, p[2] + step[2] * s]);
        }
        for face in &base_faces {
            faces.push(face.iter().map(|&vi| vi + base_v).collect());
        }
    }

    let combined = Mesh::from_faces(&positions, &faces)
        .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))?;

    if params.merge && params.merge_threshold > 0.0 {
        weld::apply(
            &combined,
            &WeldParams {
                distance: params.merge_threshold,
            },
        )
    } else {
        Ok(combined)
    }
}
