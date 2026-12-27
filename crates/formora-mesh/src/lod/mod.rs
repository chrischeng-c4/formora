//! Deterministic cluster LOD DAG construction with boundary-locked QEM simplification.
//! See `docs/lod.md`.
mod simplify;

use formora_core::error::{Code, Error};
use formora_core::lod::{
    DEFAULT_CLUSTER_TRIANGLES, LOD_FLAG_HAS_NORMALS, LOD_FLAG_HAS_UVS, LodCluster, LodData,
    LodGroup, LodSphere, LodTriangle, LodVertex, MAX_CLUSTER_TRIANGLES, MAX_LOD_THREADS,
    MAX_LOD_TRIANGLES, MIN_CLUSTER_TRIANGLES, NO_INDEX, norm_f32, norm_f64,
};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{AttributeType, Domain, Mesh, Value as Attr};
use formora_core::operation::Result;
use formora_core::project::AssetId;
use simplify::{GroupInput, NEW_VERT_FLAG, Quadric, simplify_group};

/// Maximum clusters merged into one simplification group.
const TARGET_GROUP_SIZE: usize = 4;
/// Safety bound on total DAG levels to prevent degenerate non-terminating loops.
const MAX_DAG_LEVELS: usize = 32;

/// Checks `cluster_triangles` and `threads` inputs.
pub fn check_params(cluster_triangles: usize, threads: u32) -> Result<()> {
    if !(MIN_CLUSTER_TRIANGLES..=MAX_CLUSTER_TRIANGLES).contains(&cluster_triangles) {
        return Err(Error::new(
            Code::InputInvalid,
            "/cluster_triangles",
            format!(
                "cluster_triangles must be within {MIN_CLUSTER_TRIANGLES}..={MAX_CLUSTER_TRIANGLES}, got {cluster_triangles}"
            ),
        )
        .hint(format!(
            "use a value in {MIN_CLUSTER_TRIANGLES}..={MAX_CLUSTER_TRIANGLES} (default {DEFAULT_CLUSTER_TRIANGLES})"
        )));
    }
    if threads == 0 || threads > MAX_LOD_THREADS {
        return Err(Error::new(
            Code::InputInvalid,
            "/threads",
            format!("threads must be within 1..={MAX_LOD_THREADS}, got {threads}"),
        ));
    }
    Ok(())
}

/// Checks the upfront triangle limit before allocating cluster buffers.
pub fn check_triangle_limit(triangle_count: usize) -> Result<()> {
    if triangle_count > MAX_LOD_TRIANGLES {
        return Err(Error::new(
            Code::LodTriangleLimit,
            "/mesh",
            format!(
                "mesh has {triangle_count} triangles, exceeding the cluster LOD limit of {MAX_LOD_TRIANGLES}"
            ),
        )
        .hint("reduce the mesh triangle count before building a cluster LOD"));
    }
    Ok(())
}

/// Builds a [`LodData`] DAG from a project [`MeshHandle`].
pub fn build_lod_from_handle(
    handle: &MeshHandle,
    cluster_triangles: usize,
    threads: u32,
) -> Result<LodData> {
    check_params(cluster_triangles, threads)?;
    let source_id = handle.id();
    let (mesh, _rest) = handle.topology()?;
    let (positions, tris, uvs, normals, material_slots, flags) = extract_mesh_arrays(mesh)?;
    build_lod_from_raw(
        source_id,
        &positions,
        &tris,
        uvs.as_deref(),
        normals.as_deref(),
        material_slots.as_deref(),
        flags,
        cluster_triangles,
        threads,
    )
}

type ExtractedMesh = (
    Vec<[f64; 3]>,
    Vec<[u32; 3]>,
    Option<Vec<[[f64; 2]; 3]>>,
    Option<Vec<[[f64; 3]; 3]>>,
    Option<Vec<u32>>,
    u32,
);

fn extract_mesh_arrays(mesh: &Mesh) -> Result<ExtractedMesh> {
    let vert_count = mesh.count(Domain::Vertex);
    let face_count = mesh.count(Domain::Face);
    if vert_count == 0 || face_count == 0 {
        return Err(Error::new(
            Code::LodUnsupportedMesh,
            "/mesh",
            "cannot build cluster LOD from an empty mesh",
        )
        .hint("provide a non-empty closed or open manifold triangle mesh"));
    }
    // Check rough upfront triangulated count before allocating triangle buffers.
    let est_tris = mesh
        .count(Domain::Corner)
        .saturating_sub(2usize.saturating_mul(face_count))
        .max(face_count);
    check_triangle_limit(est_tris)?;

    let layers = mesh.layers();
    let has_uv = layers
        .iter()
        .any(|l| l.name == "uv" && l.domain == Domain::Corner && l.kind == AttributeType::Vec2);
    let has_normal = layers.iter().any(|l| {
        (l.name == "normal" || l.name == "corner_normal")
            && l.domain == Domain::Corner
            && l.kind == AttributeType::Vec3
    });
    let normal_layer_name = layers
        .iter()
        .find(|l| {
            (l.name == "normal" || l.name == "corner_normal")
                && l.domain == Domain::Corner
                && l.kind == AttributeType::Vec3
        })
        .map(|l| l.name.as_str());
    let has_mat = layers.iter().any(|l| {
        l.name == "material_slot" && l.domain == Domain::Face && l.kind == AttributeType::I64
    });

    // Map topology vertex handles to dense 0..vert_count indices in deterministic order.
    let mut vert_handles: Vec<_> = mesh.vertices().collect();
    vert_handles.sort_unstable();
    let mut positions = Vec::with_capacity(vert_count);
    for vh in &vert_handles {
        positions.push(mesh.position(*vh));
    }
    let find_vert = |vh| -> u32 {
        vert_handles
            .binary_search(&vh)
            .expect("face vertex belongs to mesh") as u32
    };

    let has_ngon = mesh.count(Domain::Corner) > 3usize.saturating_mul(face_count);
    let mut tris = Vec::with_capacity(est_tris);
    let mut tri_uvs = has_uv.then(|| Vec::with_capacity(est_tris));
    let mut tri_normals = has_normal.then(|| Vec::with_capacity(est_tris));
    let mut tri_mats = has_mat.then(|| Vec::with_capacity(est_tris));

    let read_uv = |corner| -> [f64; 2] {
        match mesh.value("uv", corner) {
            Ok(Attr::Vec2(uv)) => uv,
            _ => [0.0, 0.0],
        }
    };
    let read_normal = |name: &str, corner| -> [f64; 3] {
        match mesh.value(name, corner) {
            Ok(Attr::Vec3(n)) => n,
            _ => [0.0, 0.0, 0.0],
        }
    };
    let read_mat = |face| -> u32 {
        if has_mat {
            match mesh.value("material_slot", face) {
                Ok(Attr::I64(v)) if v >= 0 => v as u32,
                _ => NO_INDEX,
            }
        } else {
            NO_INDEX
        }
    };

    if has_ngon {
        let triangulated = crate::triangulate(mesh);
        check_triangle_limit(triangulated.triangles.len())?;
        for cs in triangulated.triangles {
            let face = mesh.corner_face(cs[0]);
            tris.push(cs.map(|c| find_vert(mesh.corner_vertex(c))));
            if let Some(uvs) = tri_uvs.as_mut() {
                uvs.push(cs.map(read_uv));
            }
            if let (Some(ns), Some(name)) = (tri_normals.as_mut(), normal_layer_name) {
                ns.push(cs.map(|c| read_normal(name, c)));
            }
            if let Some(ms) = tri_mats.as_mut() {
                ms.push(read_mat(face));
            }
        }
    } else {
        let mut corners_buf = Vec::with_capacity(3);
        for face in mesh.faces() {
            corners_buf.clear();
            corners_buf.extend(mesh.face_corners(face));
            if corners_buf.len() != 3 {
                return Err(Error::new(
                    Code::LodUnsupportedMesh,
                    "/mesh",
                    "mesh contains a face with fewer than 3 corners",
                ));
            }
            let cs = [corners_buf[0], corners_buf[1], corners_buf[2]];
            tris.push(cs.map(|c| find_vert(mesh.corner_vertex(c))));
            if let Some(uvs) = tri_uvs.as_mut() {
                uvs.push(cs.map(read_uv));
            }
            if let (Some(ns), Some(name)) = (tri_normals.as_mut(), normal_layer_name) {
                ns.push(cs.map(|c| read_normal(name, c)));
            }
            if let Some(ms) = tri_mats.as_mut() {
                ms.push(read_mat(face));
            }
        }
    }
    check_triangle_limit(tris.len())?;

    let mut flags = 0u32;
    if has_uv {
        flags |= LOD_FLAG_HAS_UVS;
    }
    if has_normal {
        flags |= LOD_FLAG_HAS_NORMALS;
    }
    Ok((positions, tris, tri_uvs, tri_normals, tri_mats, flags))
}

/// Builds a cluster LOD DAG directly from raw indexed triangle arrays.
#[allow(clippy::too_many_arguments)]
pub fn build_lod_from_raw(
    source_mesh_asset: AssetId,
    positions: &[[f64; 3]],
    tris: &[[u32; 3]],
    tri_uvs: Option<&[[[f64; 2]; 3]]>,
    tri_normals: Option<&[[[f64; 3]; 3]]>,
    tri_mats: Option<&[u32]>,
    flags: u32,
    cluster_triangles: usize,
    threads: u32,
) -> Result<LodData> {
    check_params(cluster_triangles, threads)?;
    check_triangle_limit(tris.len())?;
    if positions.is_empty() || tris.is_empty() {
        return Err(Error::new(
            Code::LodUnsupportedMesh,
            "/mesh",
            "cannot build cluster LOD from an empty mesh",
        ));
    }

    // Validate vertex indices, non-finite coordinates, degenerate faces, and 2-manifoldness.
    for p in positions {
        if !p.iter().all(|c| c.is_finite()) {
            return Err(Error::new(
                Code::LodUnsupportedMesh,
                "/mesh",
                "mesh contains non-finite vertex positions",
            ));
        }
    }
    let n_verts = positions.len();
    let n_tris = tris.len();
    let mut directed_edges: Vec<(u32, u32, u32, u32)> = Vec::with_capacity(n_tris * 3);
    for (ti, &[a, b, c]) in tris.iter().enumerate() {
        if (a as usize) >= n_verts || (b as usize) >= n_verts || (c as usize) >= n_verts {
            return Err(Error::new(
                Code::LodUnsupportedMesh,
                "/mesh",
                "mesh contains out-of-bounds triangle vertex index",
            ));
        }
        if a == b || b == c || c == a {
            return Err(Error::new(
                Code::LodUnsupportedMesh,
                "/mesh",
                "mesh contains a degenerate triangle with repeated vertex indices",
            ));
        }
        let ti_u = ti as u32;
        for (u, v) in [(a, b), (b, c), (c, a)] {
            directed_edges.push((u.min(v), u.max(v), u, ti_u));
        }
    }
    directed_edges.sort_unstable_by_key(|&(lo, hi, _, _)| (lo, hi));

    // Check manifoldness (<= 2 incident triangles per undirected edge, opposite winding)
    // and mark material-slot boundary vertices as seam-locked.
    let mut seam_locked = vec![false; n_verts];
    let mut i = 0usize;
    while i < directed_edges.len() {
        let (lo, hi, dir0, t0) = directed_edges[i];
        let mut j = i + 1;
        while j < directed_edges.len() && directed_edges[j].0 == lo && directed_edges[j].1 == hi {
            j += 1;
        }
        let count = j - i;
        if count > 2 {
            return Err(Error::new(
                Code::LodUnsupportedMesh,
                "/mesh",
                format!("non-manifold edge ({lo}, {hi}) shared by {count} triangles"),
            )
            .hint("ensure every mesh edge has at most two incident triangles"));
        }
        if count == 1 {
            // Lock open-mesh border vertices so interior QEM collapses cannot deform/pinch borders.
            seam_locked[lo as usize] = true;
            seam_locked[hi as usize] = true;
        }
        if count == 2 {
            let (_, _, dir1, t1) = directed_edges[i + 1];
            if dir0 == dir1 {
                return Err(Error::new(
                    Code::LodUnsupportedMesh,
                    "/mesh",
                    format!("inconsistent triangle winding across edge ({lo}, {hi})"),
                )
                .hint("recalculate consistent face winding before building LOD"));
            }
            if let Some(mats) = tri_mats {
                if mats[t0 as usize] != mats[t1 as usize] {
                    seam_locked[lo as usize] = true;
                    seam_locked[hi as usize] = true;
                }
            }
        }
        i = j;
    }

    // Compute mesh AABB, initial vertex quadrics, smooth normals, UVs, and seam locks.
    let mut bmin = positions[0];
    let mut bmax = positions[0];
    for p in positions.iter().skip(1) {
        for axis in 0..3 {
            bmin[axis] = bmin[axis].min(p[axis]);
            bmax[axis] = bmax[axis].max(p[axis]);
        }
    }

    let mut vert_quadrics = vec![Quadric::default(); n_verts];
    let mut vert_areas = vec![0.0_f64; n_verts];
    let mut vert_normals_acc = vec![[0.0_f64; 3]; n_verts];
    let mut vert_uv: Vec<Option<[f64; 2]>> = vec![None; n_verts];
    let mut vert_norm_first: Vec<Option<[f64; 3]>> = vec![None; n_verts];

    for (ti, &[a, b, c]) in tris.iter().enumerate() {
        let (pa, pb, pc) = (
            positions[a as usize],
            positions[b as usize],
            positions[c as usize],
        );
        let (q, area) = Quadric::from_triangle(pa, pb, pc);
        let e1 = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
        let e2 = [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]];
        let fnx = e1[1] * e2[2] - e1[2] * e2[1];
        let fny = e1[2] * e2[0] - e1[0] * e2[2];
        let fnz = e1[0] * e2[1] - e1[1] * e2[0];
        for (ci, &vi) in [a, b, c].iter().enumerate() {
            let vi_u = vi as usize;
            vert_quadrics[vi_u] = vert_quadrics[vi_u].add(q);
            vert_areas[vi_u] += area;
            vert_normals_acc[vi_u][0] += fnx;
            vert_normals_acc[vi_u][1] += fny;
            vert_normals_acc[vi_u][2] += fnz;
            if let Some(uvs) = tri_uvs {
                let cuv = uvs[ti][ci];
                if let Some(prev) = vert_uv[vi_u] {
                    let du = cuv[0] - prev[0];
                    let dv = cuv[1] - prev[1];
                    if du * du + dv * dv > 1e-10 {
                        seam_locked[vi_u] = true;
                    }
                } else {
                    vert_uv[vi_u] = Some(cuv);
                }
            }
            if let Some(ns) = tri_normals {
                let cn = ns[ti][ci];
                let len = libm::sqrt(cn[0] * cn[0] + cn[1] * cn[1] + cn[2] * cn[2]);
                if len > 1e-12 {
                    let un = [cn[0] / len, cn[1] / len, cn[2] / len];
                    if let Some(prev) = vert_norm_first[vi_u] {
                        let dot = un[0] * prev[0] + un[1] * prev[1] + un[2] * prev[2];
                        if dot < 0.999 {
                            seam_locked[vi_u] = true;
                        }
                    } else {
                        vert_norm_first[vi_u] = Some(un);
                    }
                }
            }
        }
    }

    let mut vertices: Vec<LodVertex> = Vec::with_capacity(n_verts);
    let mut vert_err: Vec<f64> = vec![0.0; n_verts];
    for vi in 0..n_verts {
        let n_src = vert_norm_first[vi].unwrap_or(vert_normals_acc[vi]);
        let len = libm::sqrt(n_src[0] * n_src[0] + n_src[1] * n_src[1] + n_src[2] * n_src[2]);
        let normal = if len > 1e-30 && len.is_finite() {
            [
                norm_f32((n_src[0] / len) as f32),
                norm_f32((n_src[1] / len) as f32),
                norm_f32((n_src[2] / len) as f32),
            ]
        } else {
            [0.0, 0.0, 1.0]
        };
        let uv = vert_uv[vi].map_or([0.0, 0.0], |u| {
            [norm_f32(u[0] as f32), norm_f32(u[1] as f32)]
        });
        vertices.push(LodVertex {
            position: positions[vi].map(norm_f64),
            normal,
            uv,
        });
    }

    // Build level-0 triangles sorted by 63-bit Z-order Morton code for spatially compact clusters.
    let mut tri_order: Vec<(u64, u32)> = (0..n_tris)
        .map(|ti| {
            let [a, b, c] = tris[ti];
            let (pa, pb, pc) = (
                vertices[a as usize].position,
                vertices[b as usize].position,
                vertices[c as usize].position,
            );
            let centroid = [
                (pa[0] + pb[0] + pc[0]) / 3.0,
                (pa[1] + pb[1] + pc[1]) / 3.0,
                (pa[2] + pb[2] + pc[2]) / 3.0,
            ];
            (morton63(centroid, bmin, bmax, 0), ti as u32)
        })
        .collect();
    tri_order.sort_unstable();

    struct WorkingCluster {
        self_error: f64,
        self_sphere: LodSphere,
        tris: Vec<LodTriangle>,
        cluster_idx: usize,
    }

    impl ClusterView for WorkingCluster {
        fn tris(&self) -> &[LodTriangle] {
            &self.tris
        }
        fn sphere(&self) -> LodSphere {
            self.self_sphere
        }
    }

    let mut all_clusters: Vec<LodCluster> = Vec::new();
    let mut all_groups: Vec<LodGroup> = Vec::new();
    let mut all_tris: Vec<LodTriangle> = Vec::new();
    let mut current_level: Vec<WorkingCluster> = Vec::new();

    for chunk in tri_order.chunks(cluster_triangles) {
        let mut ctris = Vec::with_capacity(chunk.len());
        for &(_, ti) in chunk {
            let mat = tri_mats.map_or(NO_INDEX, |m| m[ti as usize]);
            ctris.push(LodTriangle {
                v: tris[ti as usize],
                material_slot: mat,
            });
        }
        let sphere = sphere_of_tris(&ctris, &vertices);
        let tri_offset = all_tris.len() as u32;
        let tri_count = ctris.len() as u32;
        all_tris.extend_from_slice(&ctris);
        let cluster_idx = all_clusters.len();
        all_clusters.push(LodCluster {
            level: 0,
            self_group: NO_INDEX,
            parent_group: NO_INDEX,
            self_error: 0.0,
            self_sphere: sphere,
            parent_error: f64::INFINITY,
            parent_sphere: sphere,
            tri_offset,
            tri_count,
        });
        current_level.push(WorkingCluster {
            self_error: 0.0,
            self_sphere: sphere,
            tris: ctris,
            cluster_idx,
        });
    }

    let mut level: u32 = 0;
    let mut stalled_levels = 0usize;

    while current_level.len() > 1 && (level as usize) + 1 < MAX_DAG_LEVELS {
        let groups = group_clusters(&current_level, &vertices, bmin, bmax, level);

        // Identify group boundary vertices in O(total triangle refs) with zero hash maps.
        let total_v = vertices.len();
        let mut last_group = vec![NO_INDEX; total_v];
        let mut is_group_boundary = vec![false; total_v];
        for (gi, g) in groups.iter().enumerate() {
            let gi_u = gi as u32;
            for &ci in g {
                for t in &current_level[ci].tris {
                    for &vid in &t.v {
                        let vu = vid as usize;
                        let prev = last_group[vu];
                        if prev == NO_INDEX {
                            last_group[vu] = gi_u;
                        } else if prev != gi_u {
                            is_group_boundary[vu] = true;
                        }
                    }
                }
            }
        }

        // Build completely independent GroupInput payloads in deterministic group order.
        let mut inputs: Vec<GroupInput> = Vec::with_capacity(groups.len());
        let mut group_child_tris = Vec::with_capacity(groups.len());
        let mut group_base_err = Vec::with_capacity(groups.len());
        let mut group_spheres = Vec::with_capacity(groups.len());
        let mut seen_vert = vec![NO_INDEX; total_v];

        for (gi, g) in groups.iter().enumerate() {
            let gi_u = gi as u32;
            let mut gtris = Vec::new();
            let mut base_err = 0.0_f64;
            let mut gsphere = current_level[g[0]].self_sphere;
            for &ci in g {
                let c = &current_level[ci];
                gtris.extend_from_slice(&c.tris);
                if c.self_error > base_err {
                    base_err = c.self_error;
                }
                gsphere = LodSphere::merge(gsphere, c.self_sphere);
            }
            group_child_tris.push(gtris.len());
            group_base_err.push(base_err);
            group_spheres.push(gsphere);

            let mut gverts = Vec::new();
            for t in &gtris {
                for &vid in &t.v {
                    let vu = vid as usize;
                    if seen_vert[vu] != gi_u {
                        seen_vert[vu] = gi_u;
                        let locked = is_group_boundary[vu] || seam_locked[vu];
                        gverts.push((
                            vid,
                            vertices[vu],
                            vert_quadrics[vu],
                            vert_areas[vu],
                            vert_err[vu],
                            locked,
                        ));
                    }
                }
            }
            gverts.sort_unstable_by_key(|&(vid, ..)| vid);

            // Target 50% reduction per level (or half a cluster for the final single group).
            let target_tris = if groups.len() == 1 {
                (gtris.len() / 2).max(4)
            } else {
                ((gtris.len() + 1) / 2).max(4)
            };
            inputs.push(GroupInput {
                tris: gtris,
                global_vertices: gverts,
                target_tris,
            });
        }

        // Simplify all groups deterministically (parallel chunks if threads > 1).
        let outputs = run_groups_deterministic(inputs, threads);

        let total_removed: usize = outputs.iter().map(|o| o.removed_tris).sum();
        if total_removed == 0 {
            stalled_levels += 1;
            if stalled_levels >= 2 {
                // No further simplification possible even after axis-shifted regrouping.
                break;
            }
        } else {
            stalled_levels = 0;
        }

        let next_lvl = level + 1;
        let mut next_level: Vec<WorkingCluster> = Vec::new();

        // Merge group outputs in strict ascending group index order for bit-identical SHA-256.
        for ((g, output), (base_err, gsphere)) in groups
            .into_iter()
            .zip(outputs)
            .zip(group_base_err.into_iter().zip(group_spheres))
        {
            let group_id = all_groups.len() as u32;
            let group_err = base_err.max(output.max_collapse_error);
            all_groups.push(LodGroup {
                level,
                error: norm_f64(group_err),
                sphere: gsphere,
            });

            // Link all child clusters in this group to the shared parent group.
            for ci in g {
                let c_idx = current_level[ci].cluster_idx;
                all_clusters[c_idx].parent_group = group_id;
                all_clusters[c_idx].parent_error = norm_f64(group_err);
                all_clusters[c_idx].parent_sphere = gsphere;
            }

            // Append newly collapsed vertices and remap flagged indices.
            let vert_base = vertices.len() as u32;
            for (v, q, area, err) in output.new_vertices {
                vertices.push(v);
                vert_quadrics.push(q);
                vert_areas.push(area);
                vert_err.push(err);
                seam_locked.push(false);
            }

            let mut remapped: Vec<(u64, LodTriangle)> = Vec::with_capacity(output.tris.len());
            for mut t in output.tris {
                for vid in &mut t.v {
                    if *vid & NEW_VERT_FLAG != 0 {
                        *vid = vert_base + (*vid & !NEW_VERT_FLAG);
                    }
                }
                let p0 = vertices[t.v[0] as usize].position;
                let p1 = vertices[t.v[1] as usize].position;
                let p2 = vertices[t.v[2] as usize].position;
                let centroid = [
                    (p0[0] + p1[0] + p2[0]) / 3.0,
                    (p0[1] + p1[1] + p2[1]) / 3.0,
                    (p0[2] + p1[2] + p2[2]) / 3.0,
                ];
                remapped.push((morton63(centroid, bmin, bmax, next_lvl), t));
            }
            remapped.sort_unstable_by_key(|&(code, t)| (code, t.v[0], t.v[1], t.v[2]));

            // Split into parent clusters of <= cluster_triangles.
            let tris_only: Vec<LodTriangle> = remapped.into_iter().map(|(_, t)| t).collect();
            for chunk in tris_only.chunks(cluster_triangles) {
                let ctris = chunk.to_vec();
                let tri_offset = all_tris.len() as u32;
                let tri_count = ctris.len() as u32;
                all_tris.extend_from_slice(&ctris);
                let cluster_idx = all_clusters.len();
                all_clusters.push(LodCluster {
                    level: next_lvl,
                    self_group: group_id,
                    parent_group: NO_INDEX,
                    self_error: norm_f64(group_err),
                    self_sphere: gsphere,
                    parent_error: f64::INFINITY,
                    parent_sphere: gsphere,
                    tri_offset,
                    tri_count,
                });
                next_level.push(WorkingCluster {
                    self_error: norm_f64(group_err),
                    self_sphere: gsphere,
                    tris: ctris,
                    cluster_idx,
                });
            }
        }

        current_level = next_level;
        level = next_lvl;
        let _ = group_child_tris;
    }

    let level_count = level + 1;
    let data = LodData {
        cluster_triangles: cluster_triangles as u32,
        source_mesh_asset,
        bounds: [bmin.map(norm_f64), bmax.map(norm_f64)],
        flags,
        level_count,
        vertices,
        groups: all_groups,
        clusters: all_clusters,
        triangles: all_tris,
    };
    let _ = current_level;
    debug_assert_eq!(data.monotonic_violations(), 0);
    Ok(data)
}

fn run_groups_deterministic(inputs: Vec<GroupInput>, threads: u32) -> Vec<simplify::GroupOutput> {
    let n = inputs.len();
    let worker_count = (threads as usize).min(n).max(1);
    if worker_count == 1 || n < 4 {
        return inputs.into_iter().map(simplify_group).collect();
    }
    let chunk_size = n.div_ceil(worker_count);
    let mut indexed: Vec<(usize, GroupInput)> = inputs.into_iter().enumerate().collect();
    let mut slots: Vec<Vec<(usize, GroupInput)>> = Vec::with_capacity(worker_count);
    while !indexed.is_empty() {
        let take = chunk_size.min(indexed.len());
        let tail = indexed.split_off(indexed.len() - take);
        slots.push(tail);
    }

    let mut out_parts: Vec<Vec<(usize, simplify::GroupOutput)>> = std::thread::scope(|scope| {
        let handles: Vec<_> = slots
            .into_iter()
            .map(|part| {
                scope.spawn(move || {
                    part.into_iter()
                        .map(|(idx, inp)| (idx, simplify_group(inp)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("LOD worker thread panicked"))
            .collect()
    });

    let mut flat: Vec<(usize, simplify::GroupOutput)> = Vec::with_capacity(n);
    for mut part in out_parts.drain(..) {
        flat.append(&mut part);
    }
    flat.sort_unstable_by_key(|&(idx, _)| idx);
    flat.into_iter().map(|(_, out)| out).collect()
}

fn group_clusters<T>(
    clusters: &[T],
    vertices: &[LodVertex],
    bmin: [f64; 3],
    bmax: [f64; 3],
    level: u32,
) -> Vec<Vec<usize>>
where
    T: ClusterView,
{
    let n = clusters.len();
    if n <= TARGET_GROUP_SIZE {
        return vec![(0..n).collect()];
    }

    // Build shared-edge adjacency between clusters deterministically.
    let mut edge_refs: Vec<(u32, u32, u32)> = Vec::new();
    for (ci, c) in clusters.iter().enumerate() {
        let ci_u = ci as u32;
        for t in c.tris() {
            for (u, v) in [(t.v[0], t.v[1]), (t.v[1], t.v[2]), (t.v[2], t.v[0])] {
                edge_refs.push((u.min(v), u.max(v), ci_u));
            }
        }
    }
    edge_refs.sort_unstable();

    let mut pair_weights: Vec<(u32, u32)> = Vec::new();
    let mut idx = 0usize;
    while idx < edge_refs.len() {
        let (lo, hi, c0) = edge_refs[idx];
        let mut j = idx + 1;
        while j < edge_refs.len() && edge_refs[j].0 == lo && edge_refs[j].1 == hi {
            j += 1;
        }
        if j - idx == 2 {
            let c1 = edge_refs[idx + 1].2;
            if c0 != c1 {
                pair_weights.push((c0.min(c1), c0.max(c1)));
            }
        }
        idx = j;
    }
    pair_weights.sort_unstable();

    let mut adj: Vec<Vec<(usize, u32)>> = vec![Vec::new(); n];
    let mut pi = 0usize;
    while pi < pair_weights.len() {
        let (a, b) = pair_weights[pi];
        let mut pj = pi + 1;
        while pj < pair_weights.len() && pair_weights[pj] == (a, b) {
            pj += 1;
        }
        let w = (pj - pi) as u32;
        adj[a as usize].push((b as usize, w));
        adj[b as usize].push((a as usize, w));
        pi = pj;
    }

    // Seed order rotates Morton axis permutation every level so locked boundaries unlock.
    let mut seeds: Vec<(u64, usize)> = (0..n)
        .map(|ci| {
            let center = clusters[ci].sphere().center;
            (morton63(center, bmin, bmax, level), ci)
        })
        .collect();
    seeds.sort_unstable();

    let mut assigned = vec![false; n];
    let mut groups: Vec<Vec<usize>> = Vec::new();

    for &(_, seed) in &seeds {
        if assigned[seed] {
            continue;
        }
        assigned[seed] = true;
        let mut g = vec![seed];
        while g.len() < TARGET_GROUP_SIZE {
            // Find ungrouped neighbor with highest shared edge count to the current group.
            let mut candidates: Vec<(usize, u32)> = Vec::new();
            for &member in &g {
                for &(nbr, w) in &adj[member] {
                    if !assigned[nbr] {
                        candidates.push((nbr, w));
                    }
                }
            }
            if candidates.is_empty() {
                break;
            }
            candidates.sort_unstable_by_key(|&(nbr, _)| nbr);
            let mut best: Option<(u32, usize)> = None;
            let mut ci = 0usize;
            while ci < candidates.len() {
                let nbr = candidates[ci].0;
                let mut sum_w = 0u32;
                while ci < candidates.len() && candidates[ci].0 == nbr {
                    sum_w += candidates[ci].1;
                    ci += 1;
                }
                let pick = match best {
                    None => true,
                    Some((bw, bn)) => sum_w > bw || (sum_w == bw && nbr < bn),
                };
                if pick {
                    best = Some((sum_w, nbr));
                }
            }
            if let Some((_, nbr)) = best {
                assigned[nbr] = true;
                g.push(nbr);
            } else {
                break;
            }
        }
        g.sort_unstable();
        groups.push(g);
    }

    // Fold any singleton leftover group into an adjacent group if possible so it can simplify.
    let _ = vertices;
    let mut gi = 0usize;
    while gi < groups.len() {
        if groups[gi].len() == 1 && groups.len() > 1 {
            let solo = groups[gi][0];
            let mut target_g: Option<usize> = None;
            for (og, grp) in groups.iter().enumerate() {
                if og == gi || grp.len() > TARGET_GROUP_SIZE {
                    continue;
                }
                if adj[solo].iter().any(|&(nbr, _)| grp.contains(&nbr)) {
                    target_g = Some(og);
                    break;
                }
            }
            if let Some(tg) = target_g {
                groups[tg].push(solo);
                groups[tg].sort_unstable();
                groups.remove(gi);
                continue;
            }
        }
        gi += 1;
    }

    groups
}

trait ClusterView {
    fn tris(&self) -> &[LodTriangle];
    fn sphere(&self) -> LodSphere;
}

/// Computes an enclosing sphere for a triangle slice centered at its AABB center.
fn sphere_of_tris(tris: &[LodTriangle], vertices: &[LodVertex]) -> LodSphere {
    let first = vertices[tris[0].v[0] as usize].position;
    let mut bmin = first;
    let mut bmax = first;
    for t in tris {
        for &vid in &t.v {
            let p = vertices[vid as usize].position;
            for axis in 0..3 {
                bmin[axis] = bmin[axis].min(p[axis]);
                bmax[axis] = bmax[axis].max(p[axis]);
            }
        }
    }
    let center = [
        norm_f64(0.5 * (bmin[0] + bmax[0])),
        norm_f64(0.5 * (bmin[1] + bmax[1])),
        norm_f64(0.5 * (bmin[2] + bmax[2])),
    ];
    let mut max_r2 = 0.0_f64;
    for t in tris {
        for &vid in &t.v {
            let p = vertices[vid as usize].position;
            let dx = p[0] - center[0];
            let dy = p[1] - center[1];
            let dz = p[2] - center[2];
            let r2 = dx * dx + dy * dy + dz * dz;
            if r2 > max_r2 {
                max_r2 = r2;
            }
        }
    }
    let r = libm::sqrt(max_r2);
    LodSphere {
        center,
        radius: norm_f64(r + 1e-12 * (1.0 + r)),
    }
}

/// Computes a deterministic 63-bit Z-order Morton code with axis rotation by `phase % 3`.
fn morton63(p: [f64; 3], bmin: [f64; 3], bmax: [f64; 3], phase: u32) -> u64 {
    let mut q = [0u64; 3];
    for axis in 0..3 {
        let span = (bmax[axis] - bmin[axis]).max(1e-30);
        let t = ((p[axis] - bmin[axis]) / span).clamp(0.0, 1.0);
        q[axis] = libm::floor(t * ((1u64 << 21) - 1) as f64) as u64;
    }
    let shift = (phase % 3) as usize;
    let x = q[shift];
    let y = q[(shift + 1) % 3];
    let z = q[(shift + 2) % 3];
    split_by_3(x) | (split_by_3(y) << 1) | (split_by_3(z) << 2)
}

fn split_by_3(mut x: u64) -> u64 {
    x &= 0x1f_ffff;
    x = (x | (x << 32)) & 0x1f_0000_0000_ffff;
    x = (x | (x << 16)) & 0x1f_0000_ff00_00ff;
    x = (x | (x << 8)) & 0x100f_00f0_0f00_f00f;
    x = (x | (x << 4)) & 0x10c3_0c30_c30c_30c3;
    x = (x | (x << 2)) & 0x1249_2492_4924_9249;
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triangle_limit_and_params_are_checked_upfront() {
        assert_eq!(
            check_triangle_limit(MAX_LOD_TRIANGLES + 1)
                .unwrap_err()
                .code,
            Code::LodTriangleLimit
        );
        assert!(check_triangle_limit(MAX_LOD_TRIANGLES).is_ok());
        assert_eq!(check_params(31, 1).unwrap_err().code, Code::InputInvalid);
        assert_eq!(check_params(257, 1).unwrap_err().code, Code::InputInvalid);
        assert_eq!(check_params(128, 0).unwrap_err().code, Code::InputInvalid);
        assert_eq!(check_params(128, 65).unwrap_err().code, Code::InputInvalid);
    }

    #[test]
    fn rejects_empty_and_non_manifold_meshes() {
        let src = AssetId::of(b"test");
        assert_eq!(
            build_lod_from_raw(src, &[], &[], None, None, None, 0, 64, 1)
                .unwrap_err()
                .code,
            Code::LodUnsupportedMesh
        );
        let pts = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        let tris = [[0, 1, 2], [0, 1, 3], [0, 1, 4]];
        assert_eq!(
            build_lod_from_raw(src, &pts, &tris, None, None, None, 0, 64, 1)
                .unwrap_err()
                .code,
            Code::LodUnsupportedMesh
        );
    }

    #[test]
    fn review_open_mesh_boundary_edges_stay_locked_across_levels() {
        // 16x16 open grid = 289 verts, 512 tris, 64 boundary edges.
        let n = 16usize;
        let mut positions = Vec::with_capacity((n + 1) * (n + 1));
        for y in 0..=n {
            for x in 0..=n {
                positions.push([x as f64 / n as f64, y as f64 / n as f64, 0.0]);
            }
        }
        let mut tris = Vec::with_capacity(n * n * 2);
        let idx = |x: usize, y: usize| (y * (n + 1) + x) as u32;
        for y in 0..n {
            for x in 0..n {
                let a = idx(x, y);
                let b = idx(x + 1, y);
                let c = idx(x + 1, y + 1);
                let d = idx(x, y + 1);
                tris.push([a, b, c]);
                tris.push([a, c, d]);
            }
        }
        let lod = build_lod_from_raw(
            AssetId::of(b"open-grid"),
            &positions,
            &tris,
            None,
            None,
            None,
            0,
            32,
            1,
        )
        .unwrap();

        let edge_set_of = |level: u32| -> std::collections::BTreeSet<([u64; 3], [u64; 3])> {
            let mut counts: std::collections::BTreeMap<([u64; 3], [u64; 3]), usize> =
                std::collections::BTreeMap::new();
            let norm = |p: [f64; 3]| {
                [
                    (if p[0] == 0.0 { 0.0 } else { p[0] }).to_bits(),
                    (if p[1] == 0.0 { 0.0 } else { p[1] }).to_bits(),
                    (if p[2] == 0.0 { 0.0 } else { p[2] }).to_bits(),
                ]
            };
            for c in lod.clusters.iter().filter(|c| c.level == level) {
                let s = c.tri_offset as usize;
                for t in &lod.triangles[s..s + c.tri_count as usize] {
                    let ps = t.v.map(|vid| norm(lod.vertices[vid as usize].position));
                    for (u, v) in [(ps[0], ps[1]), (ps[1], ps[2]), (ps[2], ps[0])] {
                        let key = if u < v { (u, v) } else { (v, u) };
                        *counts.entry(key).or_insert(0) += 1;
                    }
                }
            }
            counts
                .into_iter()
                .filter_map(|(k, cnt)| (cnt == 1).then_some(k))
                .collect()
        };

        assert!(
            lod.level_count >= 2,
            "expected multi-level DAG for 16x16 open grid"
        );
        let b0 = edge_set_of(0);
        assert_eq!(b0.len(), 64);
        let b_last = edge_set_of(lod.level_count - 1);
        assert_eq!(
            b_last, b0,
            "open-mesh boundary edges must remain bit-exact at coarsest level"
        );
    }

    #[test]
    fn review_concave_ngon_uses_proper_triangulation() {
        // Concave arrow/chevron quad/pentagon in XY with CCW winding (+Z normal):
        // (0,0) -> (4,0) -> (2,1) -> (4,4) -> (0,4) -> wait:
        // Use a clear concave L-shape (6 verts, CCW, area = 8 + 4 = 12):
        let pts = [
            [0.0, 0.0, 0.0],
            [4.0, 0.0, 0.0],
            [4.0, 2.0, 0.0],
            [2.0, 2.0, 0.0],
            [2.0, 4.0, 0.0],
            [0.0, 4.0, 0.0],
        ];
        // Start fan from reflex corner index 3 so naive fan [3,4,5],[3,5,0],[3,0,1],[3,1,2]
        // emits inverted or outside triangles!
        let faces = [vec![3u32, 4, 5, 0, 1, 2]];
        // Actually check [2,3,4,5,0,1] where index 2 is (4,2) -> [2,3,4] has negative Z area!
        let _ = faces;
        let mesh = Mesh::from_faces(&pts, &[vec![2u32, 3, 4, 5, 0, 1]]).unwrap();
        let handle = MeshHandle::from_topology(mesh, None);
        let lod = build_lod_from_handle(&handle, 32, 1).unwrap();
        assert_eq!(lod.base_triangles(), 4);
        let mut area_sum = 0.0;
        for c in lod.clusters.iter().filter(|c| c.level == 0) {
            let s = c.tri_offset as usize;
            for t in &lod.triangles[s..s + c.tri_count as usize] {
                let [p0, p1, p2] = t.v.map(|vid| lod.vertices[vid as usize].position);
                let cross_z = (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p1[1] - p0[1]) * (p2[0] - p0[0]);
                assert!(
                    cross_z > 0.0,
                    "concave n-gon emitted inverted triangle with cross_z = {cross_z}: {p0:?} {p1:?} {p2:?}"
                );
                area_sum += 0.5 * cross_z;
            }
        }
        assert!(
            (area_sum - 12.0).abs() < 1e-9,
            "expected area 12, got {area_sum}"
        );
    }
}
