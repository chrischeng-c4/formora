//! Catmull-Clark multiresolution subdivision and tangent-space displacement hierarchy.
use super::brushes::{add, compute_vertex_normals, cross, dot, normalize, scale, sub};
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Domain, Mesh};
use formora_core::sculpt::{
    MultiresBaseHandle, MultiresDispEntry, MultiresDispHandle, MultiresHierarchy, MultiresLevel,
    is_zero_delta, normalize_zero, topology_sha256,
};

const MAX_FACES: usize = 2_000_000;
const MAX_ELEMENTS: usize = 8_000_000;

/// Orthonormal tangent frame `(tangent, bitangent, normal)` at a vertex.
#[derive(Debug, Clone, Copy)]
pub struct TangentFrame {
    pub t: [f64; 3],
    pub b: [f64; 3],
    pub n: [f64; 3],
}

/// Computes deterministic orthonormal tangent frames for every vertex in `mesh` creation order.
pub fn tangent_frames(mesh: &Mesh) -> Vec<TangentFrame> {
    let normals = compute_vertex_normals(mesh);
    let verts: Vec<_> = mesh.vertices().collect();
    let v_places = mesh.places(Domain::Vertex);
    let mut v_order = vec![usize::MAX; v_places];
    for (i, &v) in verts.iter().enumerate() {
        v_order[v.index()] = i;
    }

    // Pick the incident edge whose opposite vertex has the smallest creation index.
    let mut best_nbr = vec![usize::MAX; v_places];
    for e in mesh.edges() {
        let [a, b] = mesh.edge_vertices(e);
        let oa = v_order[a.index()];
        let ob = v_order[b.index()];
        if ob < best_nbr[a.index()] {
            best_nbr[a.index()] = ob;
        }
        if oa < best_nbr[b.index()] {
            best_nbr[b.index()] = oa;
        }
    }

    let mut frames = Vec::with_capacity(verts.len());
    for &v in &verts {
        let vi = v.index();
        let n = normalize(normals[vi]).unwrap_or([0.0, 0.0, 1.0]);
        let mut t_opt = None;
        let nbr_ord = best_nbr[vi];
        if nbr_ord != usize::MAX {
            let d = sub(mesh.position(verts[nbr_ord]), mesh.position(v));
            let proj = sub(d, scale(n, dot(d, n)));
            t_opt = normalize(proj);
        }
        let t = t_opt.unwrap_or_else(|| {
            let axis = if n[0].abs() < 0.9 {
                [1.0, 0.0, 0.0]
            } else {
                [0.0, 1.0, 0.0]
            };
            normalize(cross(axis, n)).unwrap_or([1.0, 0.0, 0.0])
        });
        let b = normalize(cross(n, t)).unwrap_or([0.0, 1.0, 0.0]);
        frames.push(TangentFrame { t, b, n });
    }
    frames
}

/// Performs one deterministic Catmull-Clark subdivision step on `mesh`.
///
/// Works on quads, triangles, and n-gons. Vertex creation order is:
/// `[0..V]` original vertices, `[V..V+E]` edge points, `[V+E..V+E+F]` face points.
pub fn catmull_clark_subdivide(mesh: &Mesh) -> Result<Mesh, Error> {
    let v_count = mesh.count(Domain::Vertex);
    let e_count = mesh.count(Domain::Edge);
    let f_count = mesh.count(Domain::Face);
    let c_count = mesh.count(Domain::Corner);

    if v_count == 0 || f_count == 0 {
        return Err(Error::new(
            Code::SculptInvalidValue,
            "/mesh",
            "cannot subdivide an empty or face-less mesh",
        ));
    }

    let new_v = v_count
        .checked_add(e_count)
        .and_then(|s| s.checked_add(f_count))
        .ok_or_else(|| {
            Error::new(
                Code::SculptLimitExceeded,
                "/multires",
                "vertex count overflow",
            )
        })?;
    let new_e = e_count
        .checked_mul(2)
        .and_then(|s| s.checked_add(c_count))
        .ok_or_else(|| {
            Error::new(
                Code::SculptLimitExceeded,
                "/multires",
                "edge count overflow",
            )
        })?;
    let new_f = c_count;
    let new_c = c_count.checked_mul(4).ok_or_else(|| {
        Error::new(
            Code::SculptLimitExceeded,
            "/multires",
            "corner count overflow",
        )
    })?;

    if new_f > MAX_FACES || new_v > MAX_ELEMENTS || new_e > MAX_ELEMENTS || new_c > MAX_ELEMENTS {
        return Err(Error::new(
            Code::SculptLimitExceeded,
            "/multires",
            "subdivided mesh would exceed mesh element limits",
        ));
    }

    let verts: Vec<_> = mesh.vertices().collect();
    let edges: Vec<_> = mesh.edges().collect();
    let faces: Vec<_> = mesh.faces().collect();

    let mut v_idx = vec![u32::MAX; mesh.places(Domain::Vertex)];
    for (i, &v) in verts.iter().enumerate() {
        v_idx[v.index()] = i as u32;
    }
    let mut e_idx = vec![u32::MAX; mesh.places(Domain::Edge)];
    for (i, &e) in edges.iter().enumerate() {
        e_idx[e.index()] = i as u32;
    }
    let mut f_idx = vec![u32::MAX; mesh.places(Domain::Face)];
    for (i, &f) in faces.iter().enumerate() {
        f_idx[f.index()] = i as u32;
    }

    // 1. Face points
    let mut face_pts = Vec::with_capacity(f_count);
    for &f in &faces {
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let mut sum = [0.0; 3];
        for c in &corners {
            sum = add(sum, mesh.position(mesh.corner_vertex(*c)));
        }
        face_pts.push(scale(sum, 1.0 / (corners.len() as f64)));
    }

    // 2. Edge points and midpoints
    let mut edge_pts = Vec::with_capacity(e_count);
    let mut edge_mids = Vec::with_capacity(e_count);
    let mut is_boundary_edge = Vec::with_capacity(e_count);
    for &e in &edges {
        let [a, b] = mesh.edge_vertices(e);
        let pa = mesh.position(a);
        let pb = mesh.position(b);
        let mid = scale(add(pa, pb), 0.5);
        edge_mids.push(mid);
        let inc_faces = mesh.edge_faces(e);
        if inc_faces.len() == 2 {
            let fp0 = face_pts[f_idx[inc_faces[0].index()] as usize];
            let fp1 = face_pts[f_idx[inc_faces[1].index()] as usize];
            edge_pts.push(scale(add(add(pa, pb), add(fp0, fp1)), 0.25));
            is_boundary_edge.push(false);
        } else {
            edge_pts.push(mid);
            is_boundary_edge.push(inc_faces.len() == 1);
        }
    }

    // 3. Smoothed original vertex positions
    let mut new_positions = Vec::with_capacity(new_v);
    for &v in &verts {
        let p = mesh.position(v);
        let ve = mesh.vertex_edges(v);
        let mut boundary_nbrs = Vec::new();
        let mut mid_sum = [0.0; 3];
        let mut face_sum = [0.0; 3];
        let mut face_n = 0usize;
        let mut non_manifold = false;
        let mut seen_faces = Vec::new();
        for &e in &ve {
            let ei = e_idx[e.index()] as usize;
            let inc_f = mesh.edge_faces(e);
            if inc_f.len() > 2 || inc_f.is_empty() {
                non_manifold = true;
            }
            if is_boundary_edge[ei] {
                let [a, b] = mesh.edge_vertices(e);
                let other = if a == v { b } else { a };
                boundary_nbrs.push(mesh.position(other));
            }
            mid_sum = add(mid_sum, edge_mids[ei]);
            for f in inc_f {
                if !seen_faces.contains(&f) {
                    seen_faces.push(f);
                    face_sum = add(face_sum, face_pts[f_idx[f.index()] as usize]);
                    face_n += 1;
                }
            }
        }
        let smoothed = if non_manifold || ve.len() < 3 {
            p
        } else if !boundary_nbrs.is_empty() {
            if boundary_nbrs.len() == 2 {
                scale(
                    add(scale(p, 6.0), add(boundary_nbrs[0], boundary_nbrs[1])),
                    1.0 / 8.0,
                )
            } else {
                p
            }
        } else if face_n == ve.len() {
            let n = ve.len() as f64;
            let f_avg = scale(face_sum, 1.0 / n);
            let r_avg = scale(mid_sum, 1.0 / n);
            scale(
                add(add(f_avg, scale(r_avg, 2.0)), scale(p, n - 3.0)),
                1.0 / n,
            )
        } else {
            p
        };
        new_positions.push(smoothed);
    }
    new_positions.extend(edge_pts);
    new_positions.extend(face_pts);

    // 4. Quad faces: one quad per original corner.
    let e_offset = v_count as u32;
    let f_offset = (v_count + e_count) as u32;
    let mut new_faces: Vec<[u32; 4]> = Vec::with_capacity(new_f);
    for (fi, &f) in faces.iter().enumerate() {
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let fp_v = f_offset + fi as u32;
        for i in 0..corners.len() {
            let c_cur = corners[i];
            let c_prev = corners[(i + corners.len() - 1) % corners.len()];
            let vv = v_idx[mesh.corner_vertex(c_cur).index()];
            let e_next = e_offset + e_idx[mesh.corner_edge(c_cur).index()];
            let e_prev = e_offset + e_idx[mesh.corner_edge(c_prev).index()];
            new_faces.push([vv, e_next, fp_v, e_prev]);
        }
    }

    Mesh::from_faces(&new_positions, &new_faces)
        .map_err(|e| Error::new(e.code.as_code(), "/multires", e.message))
}

/// Applies tangent-space displacements onto `mesh` in place using `frames` computed on `mesh`.
pub fn apply_tangent_displacements(
    mesh: &mut Mesh,
    frames: &[TangentFrame],
    disps: &[[f64; 3]],
) -> Result<(), Error> {
    let verts: Vec<_> = mesh.vertices().collect();
    if verts.len() != frames.len() || verts.len() != disps.len() {
        return Err(Error::new(
            Code::SculptMultiresConflict,
            "/multires",
            "multires displacement vertex count does not match mesh",
        ));
    }
    for (i, &v) in verts.iter().enumerate() {
        let d = disps[i];
        if is_zero_delta(d) {
            continue;
        }
        let fr = frames[i];
        let world_delta = add(add(scale(fr.t, d[0]), scale(fr.b, d[1])), scale(fr.n, d[2]));
        let next = add(mesh.position(v), world_delta);
        if !next.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::SculptInvalidValue,
                "/multires",
                "multires reconstruction produced a non-finite position",
            ));
        }
        mesh.set_position(v, next)
            .map_err(|e| Error::new(e.code.as_code(), "/multires", e.message))?;
    }
    Ok(())
}

/// Extracts sparse non-zero tangent-space displacements from `deformed` relative to `smooth`.
pub fn extract_tangent_displacements(
    smooth: &Mesh,
    deformed: &Mesh,
) -> Result<MultiresDispHandle, Error> {
    let s_verts: Vec<_> = smooth.vertices().collect();
    let d_verts: Vec<_> = deformed.vertices().collect();
    if s_verts.len() != d_verts.len() {
        return Err(Error::new(
            Code::SculptMultiresConflict,
            "/multires",
            "active mesh vertex count does not match multires level",
        ));
    }
    let frames = tangent_frames(smooth);
    let mut entries = Vec::new();
    for i in 0..s_verts.len() {
        let diff = sub(deformed.position(d_verts[i]), smooth.position(s_verts[i]));
        if diff[0] == 0.0 && diff[1] == 0.0 && diff[2] == 0.0 {
            continue;
        }
        let fr = frames[i];
        let local = [
            normalize_zero(dot(diff, fr.t)),
            normalize_zero(dot(diff, fr.b)),
            normalize_zero(dot(diff, fr.n)),
        ];
        if !is_zero_delta(local) {
            entries.push(MultiresDispEntry {
                vertex: i as u32,
                delta: local,
            });
        }
    }
    MultiresDispHandle::from_data(s_verts.len() as u32, &entries)
}

/// Reconstructs `(smooth_at_target, displaced_at_target)` for `target_level` in `0..=max_level`.
pub fn reconstruct_level(
    hierarchy: &MultiresHierarchy,
    target_level: u32,
) -> Result<(Option<Mesh>, Mesh), Error> {
    if target_level > hierarchy.max_level {
        return Err(Error::new(
            Code::SculptInvalidValue,
            "/level",
            format!(
                "level {target_level} exceeds max_level {}",
                hierarchy.max_level
            ),
        ));
    }
    let base = hierarchy.base_asset.get()?.clone();
    if target_level == 0 {
        return Ok((None, base));
    }
    let mut current = base;
    for lvl in 1..=target_level {
        let smooth = catmull_clark_subdivide(&current)?;
        let record = &hierarchy.levels[(lvl - 1) as usize];
        let dense = record.displacements.to_dense()?;
        let frames = tangent_frames(&smooth);
        let mut displaced = smooth.clone();
        apply_tangent_displacements(&mut displaced, &frames, &dense)?;
        if lvl == target_level {
            return Ok((Some(smooth), displaced));
        }
        current = displaced;
    }
    unreachable!("loop returns at target_level")
}

/// Stores edits from `active_mesh` back into `hierarchy` at `hierarchy.active_level`.
pub fn flush_active_level(
    hierarchy: &mut MultiresHierarchy,
    active_mesh: &Mesh,
) -> Result<(), Error> {
    if hierarchy.active_level == 0 {
        let topo = topology_sha256(active_mesh);
        if topo != hierarchy.base_topology_sha256 {
            return Err(Error::new(
                Code::SculptMultiresConflict,
                "/mesh",
                "mesh topology changed and no longer matches multires base level",
            ));
        }
        hierarchy.base_asset = MultiresBaseHandle::from_mesh(active_mesh);
        return Ok(());
    }
    let (smooth_opt, _old_disp) = reconstruct_level(hierarchy, hierarchy.active_level)?;
    let smooth = smooth_opt.expect("active_level > 0 has smooth mesh");
    if topology_sha256(&smooth) != topology_sha256(active_mesh) {
        return Err(Error::new(
            Code::SculptMultiresConflict,
            "/mesh",
            "mesh topology changed and no longer matches active multires level",
        ));
    }
    let handle = extract_tangent_displacements(&smooth, active_mesh)?;
    let idx = (hierarchy.active_level - 1) as usize;
    hierarchy.levels[idx].displacements = handle;
    Ok(())
}

/// Initializes a new level-1 multires hierarchy from a level-0 base mesh, returning `(hierarchy, level1_mesh)`.
pub fn init_hierarchy(base: &Mesh) -> Result<(MultiresHierarchy, Mesh), Error> {
    let base_topo = topology_sha256(base);
    let base_handle = MultiresBaseHandle::from_mesh(base);
    let level1 = catmull_clark_subdivide(base)?;
    let v_count = level1.count(Domain::Vertex) as u32;
    let disp = MultiresDispHandle::from_data(v_count, &[])?;
    let hierarchy = MultiresHierarchy {
        active_level: 1,
        max_level: 1,
        base_topology_sha256: base_topo,
        base_asset: base_handle,
        levels: vec![MultiresLevel {
            level: 1,
            vertex_count: v_count,
            displacements: disp,
        }],
    };
    Ok((hierarchy, level1))
}
