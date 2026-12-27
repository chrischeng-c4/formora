//! `mesh.subdivide`: planar subdivision preserving exact geometry and volume.
use super::{
    AttrSnapshot, CreatedTracker, ElementSelector, ModelingResult, apply_corner_attrs,
    apply_face_attrs, blend_attr_snapshots, centroid3, find_mesh, mesh_err,
    resolve_element_selector, save_mesh, scale3, snapshot_corner_layers, snapshot_face_layers,
};
use crate::uv::math::add3;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{
    Domain, Edge, Face, MAX_CORNERS, MAX_EDGES, MAX_FACE_CORNERS, MAX_FACES, MAX_VERTICES, Vertex,
};
use formora_core::operation::{EditContext, Result};
use formora_core::scene::SelectionDomain;
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

fn default_cuts() -> u32 {
    1
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubdivideInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// Faces to subdivide (default domain: `face`).
    pub select: ElementSelector,
    /// Number of cuts per edge, from 1 to 16 (default `1`).
    #[serde(default = "default_cuts")]
    #[schemars(range(min = 1, max = 16))]
    pub cuts: u32,
}

pub fn subdivide_op(cx: &mut EditContext, input: SubdivideInput) -> Result<ModelingResult> {
    if !(1..=16).contains(&input.cuts) {
        return Err(Error::new(
            Code::InputInvalid,
            "/cuts",
            "cuts must be between 1 and 16",
        ));
    }

    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let resolved = resolve_element_selector(
        cx.scene(),
        &input.mesh,
        &mesh,
        &input.select,
        SelectionDomain::Face,
        &[SelectionDomain::Face],
        "/select",
    )?;
    let faces: Vec<Face> = resolved
        .ids
        .iter()
        .map(|id| mesh.face(id).map_err(|e| mesh_err("/select", e)))
        .collect::<Result<_>>()?;

    let cuts = input.cuts as usize;
    let n = cuts + 1;
    let selected: BTreeSet<Face> = faces.iter().copied().collect();

    // Collect edges of selected faces and estimate growth to enforce limits before mutating.
    let mut split_edges = BTreeSet::new();
    let mut est_new_faces = 0usize;
    let mut est_new_verts = 0usize;
    let mut est_new_corners = 0usize;
    for &f in &faces {
        let k = mesh.face_corners(f).count();
        for c in mesh.face_corners(f) {
            split_edges.insert(mesh.corner_edge(c));
        }
        match k {
            4 => {
                est_new_faces += n * n - 1;
                est_new_verts += cuts * cuts;
                est_new_corners += 4 * n * n;
            }
            3 => {
                est_new_faces += n * n - 1;
                est_new_verts += (cuts.saturating_sub(1)) * cuts / 2;
                est_new_corners += 3 * n * n;
            }
            _ => {
                est_new_faces += k * n - 1;
                est_new_verts += 1;
                est_new_corners += 3 * k * n;
            }
        }
    }
    est_new_verts += split_edges.len() * cuts;
    if mesh.count(Domain::Vertex).saturating_add(est_new_verts) > MAX_VERTICES
        || mesh.count(Domain::Face).saturating_add(est_new_faces) > MAX_FACES
        || mesh.count(Domain::Edge).saturating_add(est_new_corners) > MAX_EDGES
        || mesh.count(Domain::Corner).saturating_add(est_new_corners) > MAX_CORNERS
    {
        return Err(Error::new(
            Code::MeshLimitExceeded,
            "/cuts",
            "subdivision would exceed mesh element limits",
        ));
    }

    // Check unselected neighbor faces won't exceed MAX_FACE_CORNERS after boundary edge splits.
    let mut neighbor_added: BTreeMap<Face, usize> = BTreeMap::new();
    for &e in &split_edges {
        for nf in mesh.edge_faces(e) {
            if !selected.contains(&nf) {
                *neighbor_added.entry(nf).or_default() += cuts;
            }
        }
    }
    for (nf, extra) in neighbor_added {
        if mesh.face_corners(nf).count() + extra > MAX_FACE_CORNERS {
            return Err(Error::new(
                Code::MeshLimitExceeded,
                "/cuts",
                format!(
                    "subdividing adjacent edge would give face {} more than {MAX_FACE_CORNERS} corners",
                    mesh.id(nf)
                ),
            ));
        }
    }

    let tracker = CreatedTracker::start(&mesh);

    // Snapshot original face corners, edges, face layers, and corner layers BEFORE splitting edges.
    struct FaceSnapshot {
        face: Face,
        verts: Vec<Vertex>,
        edges: Vec<Edge>,
        f_vals: AttrSnapshot,
        c_vals: Vec<AttrSnapshot>,
    }
    let mut face_snapshots: Vec<FaceSnapshot> = Vec::with_capacity(faces.len());
    for &f in &faces {
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let verts: Vec<Vertex> = corners.iter().map(|c| mesh.corner_vertex(*c)).collect();
        let edges: Vec<Edge> = corners.iter().map(|c| mesh.corner_edge(*c)).collect();
        let f_vals = snapshot_face_layers(&mesh, f);
        let c_vals: Vec<AttrSnapshot> = corners
            .iter()
            .map(|c| snapshot_corner_layers(&mesh, *c))
            .collect();
        face_snapshots.push(FaceSnapshot {
            face: f,
            verts,
            edges,
            f_vals,
            c_vals,
        });
    }

    // Split every edge in `split_edges` into `n = cuts + 1` equal segments using `Mesh::split_edge`
    // so unselected neighbor faces automatically inherit the new vertices and attributes interpolate natively!
    // Map original edge -> `(orig_v0, orig_v1, interior_verts_from_v0_to_v1)`.
    let mut edge_splits: BTreeMap<Edge, (Vertex, Vertex, Vec<Vertex>)> = BTreeMap::new();
    for &e in &split_edges {
        let [v0, v1] = mesh.edge_vertices(e);
        let mut interior: Vec<Option<Vertex>> = vec![None; cuts];
        let mut remaining_end = 1.0;
        for idx in (0..cuts).rev() {
            let target_t = ((idx + 1) as f64) / (n as f64);
            let local_at = (target_t / remaining_end).clamp(1e-12, 1.0 - 1e-12);
            let (nv, _) = mesh
                .split_edge(e, local_at)
                .map_err(|err| mesh_err("/cuts", err))?;
            interior[idx] = Some(nv);
            remaining_end = target_t;
        }
        let interior_verts = interior.into_iter().map(|v| v.expect("filled")).collect();
        edge_splits.insert(e, (v0, v1, interior_verts));
    }

    // Helper: return the ordered chain of `n + 1` vertices along original edge `e` starting at `start_v`.
    let chain_from = |e: Edge, start_v: Vertex| -> Vec<Vertex> {
        let (v0, v1, ref mid) = edge_splits[&e];
        let mut out = Vec::with_capacity(n + 1);
        if start_v == v0 {
            out.push(v0);
            out.extend_from_slice(mid);
            out.push(v1);
        } else {
            out.push(v1);
            for &mv in mid.iter().rev() {
                out.push(mv);
            }
            out.push(v0);
        }
        out
    };

    // Subdivide each selected face planarly, interpolating face and corner attributes.
    for FaceSnapshot {
        face: orig_f,
        verts: orig_verts,
        edges: orig_edges,
        f_vals,
        c_vals,
    } in face_snapshots
    {
        let k = orig_verts.len();
        let has_corner_attrs = c_vals.iter().any(|c| !c.is_empty());

        if k == 4 {
            // Quad bilinear grid `(n + 1) x (n + 1)`.
            let bottom = chain_from(orig_edges[0], orig_verts[0]); // (0,0) -> (n,0)
            let right = chain_from(orig_edges[1], orig_verts[1]); // (n,0) -> (n,n)
            let top = chain_from(orig_edges[2], orig_verts[2]); // (n,n) -> (0,n)
            let left = chain_from(orig_edges[3], orig_verts[3]); // (0,n) -> (0,0)

            let mut grid: Vec<Vec<Vertex>> = vec![vec![orig_verts[0]; n + 1]; n + 1];
            let mut corner_grid: Vec<Vec<AttrSnapshot>> = if has_corner_attrs {
                (0..=n)
                    .map(|i| {
                        let u = (i as f64) / (n as f64);
                        (0..=n)
                            .map(|j| {
                                let v = (j as f64) / (n as f64);
                                blend_attr_snapshots(&[
                                    (&c_vals[0], (1.0 - u) * (1.0 - v)),
                                    (&c_vals[1], u * (1.0 - v)),
                                    (&c_vals[2], u * v),
                                    (&c_vals[3], (1.0 - u) * v),
                                ])
                            })
                            .collect()
                    })
                    .collect()
            } else {
                Vec::new()
            };
            for i in 0..=n {
                grid[i][0] = bottom[i];
                grid[i][n] = top[n - i];
            }
            for j in 0..=n {
                grid[n][j] = right[j];
                grid[0][j] = left[n - j];
            }
            let p00 = mesh.position(orig_verts[0]);
            let p10 = mesh.position(orig_verts[1]);
            let p11 = mesh.position(orig_verts[2]);
            let p01 = mesh.position(orig_verts[3]);

            for j in 1..n {
                let v = (j as f64) / (n as f64);
                for (i, col) in grid.iter_mut().enumerate().take(n).skip(1) {
                    let u = (i as f64) / (n as f64);
                    let w00 = (1.0 - u) * (1.0 - v);
                    let w10 = u * (1.0 - v);
                    let w11 = u * v;
                    let w01 = (1.0 - u) * v;
                    let pos = add3(
                        add3(scale3(p00, w00), scale3(p10, w10)),
                        add3(scale3(p11, w11), scale3(p01, w01)),
                    );
                    let nv = mesh.add_vertex(pos).map_err(|e| mesh_err("/cuts", e))?;
                    mesh.blend(
                        nv,
                        &[
                            (orig_verts[0], w00),
                            (orig_verts[1], w10),
                            (orig_verts[2], w11),
                            (orig_verts[3], w01),
                        ],
                    )
                    .map_err(|e| mesh_err("/cuts", e))?;
                    col[j] = nv;
                }
            }

            mesh.remove_face(orig_f).map_err(|e| mesh_err("/cuts", e))?;
            for j in 0..n {
                for i in 0..n {
                    let nf = mesh
                        .add_face(&[
                            grid[i][j],
                            grid[i + 1][j],
                            grid[i + 1][j + 1],
                            grid[i][j + 1],
                        ])
                        .map_err(|e| mesh_err("/cuts", e))?;
                    apply_face_attrs(&mut mesh, nf, &f_vals);
                    if has_corner_attrs {
                        let nc: Vec<_> = mesh.face_corners(nf).collect();
                        apply_corner_attrs(&mut mesh, nc[0], &corner_grid[i][j]);
                        apply_corner_attrs(&mut mesh, nc[1], &corner_grid[i + 1][j]);
                        apply_corner_attrs(&mut mesh, nc[2], &corner_grid[i + 1][j + 1]);
                        apply_corner_attrs(&mut mesh, nc[3], &corner_grid[i][j + 1]);
                    }
                }
            }
            corner_grid.clear();
        } else if k == 3 {
            // Triangle barycentric grid.
            let e01 = chain_from(orig_edges[0], orig_verts[0]);
            let e12 = chain_from(orig_edges[1], orig_verts[1]);
            let e20 = chain_from(orig_edges[2], orig_verts[2]);
            let p0 = mesh.position(orig_verts[0]);
            let p1 = mesh.position(orig_verts[1]);
            let p2 = mesh.position(orig_verts[2]);

            let mut rows: Vec<Vec<Vertex>> = Vec::with_capacity(n + 1);
            let mut corner_rows: Vec<Vec<AttrSnapshot>> = Vec::with_capacity(n + 1);
            for r in 0..=n {
                let row_len = n + 1 - r;
                let mut row = Vec::with_capacity(row_len);
                let mut crow = Vec::with_capacity(if has_corner_attrs { row_len } else { 0 });
                for (c, &e01_v) in e01.iter().enumerate().take(row_len) {
                    let w1 = (c as f64) / (n as f64);
                    let w2 = (r as f64) / (n as f64);
                    let w0 = (1.0 - w1 - w2).max(0.0);
                    let v = if r == 0 {
                        e01_v
                    } else if c == 0 {
                        e20[n - r]
                    } else if c == row_len - 1 {
                        e12[r]
                    } else {
                        let pos = add3(add3(scale3(p0, w0), scale3(p1, w1)), scale3(p2, w2));
                        let nv = mesh.add_vertex(pos).map_err(|e| mesh_err("/cuts", e))?;
                        mesh.blend(
                            nv,
                            &[
                                (orig_verts[0], w0),
                                (orig_verts[1], w1),
                                (orig_verts[2], w2),
                            ],
                        )
                        .map_err(|e| mesh_err("/cuts", e))?;
                        nv
                    };
                    row.push(v);
                    if has_corner_attrs {
                        crow.push(blend_attr_snapshots(&[
                            (&c_vals[0], w0),
                            (&c_vals[1], w1),
                            (&c_vals[2], w2),
                        ]));
                    }
                }
                rows.push(row);
                if has_corner_attrs {
                    corner_rows.push(crow);
                }
            }

            mesh.remove_face(orig_f).map_err(|e| mesh_err("/cuts", e))?;
            for r in 0..n {
                let row_len = rows[r].len();
                for c in 0..row_len - 1 {
                    let nf = mesh
                        .add_face(&[rows[r][c], rows[r][c + 1], rows[r + 1][c]])
                        .map_err(|e| mesh_err("/cuts", e))?;
                    apply_face_attrs(&mut mesh, nf, &f_vals);
                    if has_corner_attrs {
                        let nc: Vec<_> = mesh.face_corners(nf).collect();
                        apply_corner_attrs(&mut mesh, nc[0], &corner_rows[r][c]);
                        apply_corner_attrs(&mut mesh, nc[1], &corner_rows[r][c + 1]);
                        apply_corner_attrs(&mut mesh, nc[2], &corner_rows[r + 1][c]);
                    }
                    if c + 1 < rows[r + 1].len() {
                        let nf2 = mesh
                            .add_face(&[rows[r][c + 1], rows[r + 1][c + 1], rows[r + 1][c]])
                            .map_err(|e| mesh_err("/cuts", e))?;
                        apply_face_attrs(&mut mesh, nf2, &f_vals);
                        if has_corner_attrs {
                            let nc: Vec<_> = mesh.face_corners(nf2).collect();
                            apply_corner_attrs(&mut mesh, nc[0], &corner_rows[r][c + 1]);
                            apply_corner_attrs(&mut mesh, nc[1], &corner_rows[r + 1][c + 1]);
                            apply_corner_attrs(&mut mesh, nc[2], &corner_rows[r + 1][c]);
                        }
                    }
                }
            }
        } else {
            // N-gon fan from planar centroid to every split boundary edge segment.
            let pts: Vec<[f64; 3]> = orig_verts.iter().map(|v| mesh.position(*v)).collect();
            let center = centroid3(&pts);
            let cv = mesh.add_vertex(center).map_err(|e| mesh_err("/cuts", e))?;
            let w = 1.0 / (k as f64);
            let sources: Vec<(Vertex, f64)> = orig_verts.iter().map(|v| (*v, w)).collect();
            mesh.blend(cv, &sources).map_err(|e| mesh_err("/cuts", e))?;
            let center_corner_attrs = if has_corner_attrs {
                let c_sources: Vec<(&AttrSnapshot, f64)> = c_vals.iter().map(|s| (s, w)).collect();
                blend_attr_snapshots(&c_sources)
            } else {
                Vec::new()
            };
            let mut ring = Vec::with_capacity(k * n);
            let mut ring_corner_attrs: Vec<AttrSnapshot> =
                Vec::with_capacity(if has_corner_attrs { k * n } else { 0 });
            for i in 0..k {
                let j = (i + 1) % k;
                let chain = chain_from(orig_edges[i], orig_verts[i]);
                ring.extend_from_slice(&chain[..n]);
                if has_corner_attrs {
                    for s in 0..n {
                        let t = (s as f64) / (n as f64);
                        ring_corner_attrs.push(blend_attr_snapshots(&[
                            (&c_vals[i], 1.0 - t),
                            (&c_vals[j], t),
                        ]));
                    }
                }
            }
            mesh.remove_face(orig_f).map_err(|e| mesh_err("/cuts", e))?;
            let len = ring.len();
            for i in 0..len {
                let j = (i + 1) % len;
                let nf = mesh
                    .add_face(&[ring[i], ring[j], cv])
                    .map_err(|e| mesh_err("/cuts", e))?;
                apply_face_attrs(&mut mesh, nf, &f_vals);
                if has_corner_attrs {
                    let nc: Vec<_> = mesh.face_corners(nf).collect();
                    apply_corner_attrs(&mut mesh, nc[0], &ring_corner_attrs[i]);
                    apply_corner_attrs(&mut mesh, nc[1], &ring_corner_attrs[j]);
                    apply_corner_attrs(&mut mesh, nc[2], &center_corner_attrs);
                }
            }
        }
    }

    Ok(save_mesh(cx, &input.mesh, mesh, rest, &tracker))
}
