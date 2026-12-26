//! Mirror modifier: reflects geometry across local planes, welds symmetry seam,
//! and removes duplicate opposite-winding cap faces lying on the symmetry plane.
use super::weld;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Domain, Mesh};
use formora_core::modifier::{MAX_EVALUATED_FACES, MirrorParams, WeldParams};
use formora_core::operation::Result;
use std::collections::BTreeMap;

/// Applies the mirror modifier across each enabled axis in `[X, Y, Z]` order.
pub fn apply(input: &Mesh, params: &MirrorParams) -> Result<Mesh> {
    let mut current = input.clone();
    for axis in 0..3 {
        if !params.axes[axis] {
            continue;
        }
        current = mirror_one_axis(
            &current,
            axis,
            params.offset[axis],
            params.merge_threshold,
            params.clip,
        )?;
    }
    Ok(current)
}

fn mirror_one_axis(
    input: &Mesh,
    axis: usize,
    plane: f64,
    merge_threshold: f64,
    clip: bool,
) -> Result<Mesh> {
    let nf = input.count(Domain::Face);
    let est_faces = nf.checked_mul(2).ok_or_else(|| {
        Error::new(
            Code::ModifierLimitExceeded,
            "/params/axes",
            "mirror face count overflow",
        )
    })?;
    if est_faces > MAX_EVALUATED_FACES {
        return Err(Error::new(
            Code::ModifierLimitExceeded,
            "/params/axes",
            format!(
                "mirror would produce {est_faces} faces, exceeding limit of {MAX_EVALUATED_FACES}"
            ),
        ));
    }

    let v_idx: BTreeMap<_, u32> = input
        .vertices()
        .enumerate()
        .map(|(i, v)| (v, i as u32))
        .collect();
    let mut positions: Vec<[f64; 3]> = input.vertices().map(|v| input.position(v)).collect();
    if clip {
        let clip_tol = merge_threshold.max(1e-12);
        for p in &mut positions {
            if (p[axis] - plane).abs() <= clip_tol {
                p[axis] = plane;
            }
        }
    }
    let mut faces: Vec<Vec<u32>> = input
        .faces()
        .map(|f| {
            input
                .face_corners(f)
                .map(|c| v_idx[&input.corner_vertex(c)])
                .collect()
        })
        .collect();

    // Identify faces lying wholly on the mirror plane (interior caps on closed halves).
    let tol = merge_threshold.max(1e-12);
    let on_plane: Vec<bool> = faces
        .iter()
        .map(|face| {
            face.iter()
                .all(|&vi| (positions[vi as usize][axis] - plane).abs() <= tol)
        })
        .collect();

    // Keep non-plane faces from both sides; drop coplanar cap faces that would cancel inside.
    let mut kept_orig: Vec<Vec<u32>> = Vec::with_capacity(faces.len());
    for (fi, face) in faces.drain(..).enumerate() {
        if !on_plane[fi] {
            kept_orig.push(face);
        }
    }

    let mut mirrored_pos: Vec<[f64; 3]> = positions
        .iter()
        .map(|&p| {
            let mut mp = p;
            mp[axis] = 2.0 * plane - p[axis];
            mp
        })
        .collect();
    let offset = positions.len() as u32;
    positions.append(&mut mirrored_pos);

    let mut out_faces = Vec::with_capacity(kept_orig.len() * 2);
    for face in &kept_orig {
        out_faces.push(face.clone());
    }
    for face in &kept_orig {
        // Reverse winding so reflected face keeps outward normal.
        out_faces.push(face.iter().rev().map(|&vi| vi + offset).collect());
    }

    let combined = Mesh::from_faces(&positions, &out_faces)
        .map_err(|e| Error::new(e.code.as_code(), "/entity", e.message))?;

    if merge_threshold > 0.0 {
        weld::apply(
            &combined,
            &WeldParams {
                distance: merge_threshold,
            },
        )
    } else {
        Ok(combined)
    }
}
