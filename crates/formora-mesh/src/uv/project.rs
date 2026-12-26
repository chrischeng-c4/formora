//! UV projection methods: planar, box, cylinder, sphere, and smart.
use super::islands::UvIsland;
use super::math::{
    UnionFind, compute_face_normals, dot3, normalize3, tangent_basis, tri_overlap_area_2d,
};
use super::pack::pack_islands;
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Corner, Domain, Face, Mesh};
use formora_core::operation::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;

pub const DEFAULT_SMART_ANGLE_DEGREES: f64 = 66.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectMethod {
    Planar,
    Box,
    Cylinder,
    Sphere,
    Smart,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectAxis {
    X,
    Y,
    #[default]
    Z,
}

/// Projects `target_faces` into `uvs`. Returns number of corners modified and resulting island count.
pub fn project_faces(
    mesh: &Mesh,
    target_faces: &[Face],
    method: ProjectMethod,
    axis: ProjectAxis,
    angle_degrees: f64,
    margin: f64,
    uvs: &mut [[f64; 2]],
) -> Result<(usize, usize)> {
    if !angle_degrees.is_finite() || !(0.0..=180.0).contains(&angle_degrees) {
        return Err(Error::new(
            Code::InputInvalid,
            "/angle_degrees",
            "angle_degrees must be finite and in [0, 180]",
        ));
    }
    if !margin.is_finite() || !(0.0..1.0).contains(&margin) {
        return Err(Error::new(
            Code::InputInvalid,
            "/margin",
            "margin must be finite and in [0, 1)",
        ));
    }
    if target_faces.is_empty() {
        return Ok((0, 0));
    }
    let (modified, _) = match method {
        ProjectMethod::Planar => project_planar(mesh, target_faces, axis, uvs),
        ProjectMethod::Box => project_box(mesh, target_faces, uvs),
        ProjectMethod::Cylinder => project_cylinder(mesh, target_faces, axis, uvs),
        ProjectMethod::Sphere => project_sphere(mesh, target_faces, axis, uvs),
        ProjectMethod::Smart => project_smart(mesh, target_faces, angle_degrees, margin, uvs)?,
    };
    let island_count = super::islands::build_uv_islands(mesh, uvs).len();
    Ok((modified, island_count))
}

fn project_axis_coords(p: [f64; 3], axis: ProjectAxis) -> [f64; 2] {
    match axis {
        ProjectAxis::X => [p[1], p[2]],
        ProjectAxis::Y => [p[2], p[0]],
        ProjectAxis::Z => [p[0], p[1]],
    }
}

fn normalize_unit_square(corners: &[Corner], uvs: &mut [[f64; 2]]) {
    let mut min_u = f64::INFINITY;
    let mut min_v = f64::INFINITY;
    let mut max_u = f64::NEG_INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    for &c in corners {
        let [u, v] = uvs[c.index()];
        min_u = min_u.min(u);
        min_v = min_v.min(v);
        max_u = max_u.max(u);
        max_v = max_v.max(v);
    }
    let span = (max_u - min_u).max(max_v - min_v);
    if span > 1e-15 {
        let inv = 1.0 / span;
        for &c in corners {
            let uv = &mut uvs[c.index()];
            uv[0] = ((uv[0] - min_u) * inv).clamp(0.0, 1.0);
            uv[1] = ((uv[1] - min_v) * inv).clamp(0.0, 1.0);
        }
    } else {
        for &c in corners {
            uvs[c.index()] = [0.0, 0.0];
        }
    }
}

fn project_planar(
    mesh: &Mesh,
    target_faces: &[Face],
    axis: ProjectAxis,
    uvs: &mut [[f64; 2]],
) -> (usize, usize) {
    let mut corners = Vec::new();
    for &face in target_faces {
        for corner in mesh.face_corners(face) {
            let p = mesh.position(mesh.corner_vertex(corner));
            uvs[corner.index()] = project_axis_coords(p, axis);
            corners.push(corner);
        }
    }
    normalize_unit_square(&corners, uvs);
    (corners.len(), 1)
}

fn project_box(mesh: &Mesh, target_faces: &[Face], uvs: &mut [[f64; 2]]) -> (usize, usize) {
    let normals = compute_face_normals(mesh);
    let mut corners = Vec::new();
    for &face in target_faces {
        let n = normals[face.index()].unwrap_or([0.0, 0.0, 1.0]);
        let (ax, ay, az) = (n[0].abs(), n[1].abs(), n[2].abs());
        let project = |p: [f64; 3]| -> [f64; 2] {
            if az >= ay && az >= ax {
                if n[2] >= 0.0 {
                    [p[0], p[1]]
                } else {
                    [-p[0], p[1]]
                }
            } else if ay >= ax {
                if n[1] >= 0.0 {
                    [-p[0], p[2]]
                } else {
                    [p[0], p[2]]
                }
            } else if n[0] >= 0.0 {
                [p[1], p[2]]
            } else {
                [-p[1], p[2]]
            }
        };
        for corner in mesh.face_corners(face) {
            let p = mesh.position(mesh.corner_vertex(corner));
            uvs[corner.index()] = project(p);
            corners.push(corner);
        }
    }
    normalize_unit_square(&corners, uvs);
    (corners.len(), 6.min(target_faces.len()))
}

fn axis_frame(p: [f64; 3], center: [f64; 3], axis: ProjectAxis) -> [f64; 3] {
    let d = [p[0] - center[0], p[1] - center[1], p[2] - center[2]];
    match axis {
        ProjectAxis::Z => d,
        ProjectAxis::X => [d[1], d[2], d[0]],
        ProjectAxis::Y => [d[2], d[0], d[1]],
    }
}

fn bbox_center(mesh: &Mesh, target_faces: &[Face]) -> [f64; 3] {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for &face in target_faces {
        for corner in mesh.face_corners(face) {
            let p = mesh.position(mesh.corner_vertex(corner));
            for i in 0..3 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
    }
    [
        0.5 * (lo[0] + hi[0]),
        0.5 * (lo[1] + hi[1]),
        0.5 * (lo[2] + hi[2]),
    ]
}

fn unwrap_face_seam_u(face_corners: &[Corner], uvs: &mut [[f64; 2]]) {
    let mut min_u = f64::INFINITY;
    let mut max_u = f64::NEG_INFINITY;
    for &c in face_corners {
        let u = uvs[c.index()][0];
        min_u = min_u.min(u);
        max_u = max_u.max(u);
    }
    if max_u - min_u > 0.5 {
        for &c in face_corners {
            if uvs[c.index()][0] < 0.5 {
                uvs[c.index()][0] += 1.0;
            }
        }
    }
}

fn project_cylinder(
    mesh: &Mesh,
    target_faces: &[Face],
    axis: ProjectAxis,
    uvs: &mut [[f64; 2]],
) -> (usize, usize) {
    let center = bbox_center(mesh, target_faces);
    let mut min_h = f64::INFINITY;
    let mut max_h = f64::NEG_INFINITY;
    for &face in target_faces {
        for corner in mesh.face_corners(face) {
            let local = axis_frame(mesh.position(mesh.corner_vertex(corner)), center, axis);
            min_h = min_h.min(local[2]);
            max_h = max_h.max(local[2]);
        }
    }
    let span_h = max_h - min_h;
    let mut modified = 0usize;
    let mut all_corners = Vec::new();
    for &face in target_faces {
        let fc: Vec<Corner> = mesh.face_corners(face).collect();
        for &corner in &fc {
            let local = axis_frame(mesh.position(mesh.corner_vertex(corner)), center, axis);
            let u = libm::atan2(local[1], local[0]) / (2.0 * PI) + 0.5;
            let v = if span_h > 1e-15 {
                (local[2] - min_h) / span_h
            } else {
                0.5
            };
            uvs[corner.index()] = [u, v];
            modified += 1;
        }
        unwrap_face_seam_u(&fc, uvs);
        all_corners.extend(fc);
    }
    normalize_unit_square(&all_corners, uvs);
    (modified, 1)
}

fn project_sphere(
    mesh: &Mesh,
    target_faces: &[Face],
    axis: ProjectAxis,
    uvs: &mut [[f64; 2]],
) -> (usize, usize) {
    let center = bbox_center(mesh, target_faces);
    let mut modified = 0usize;
    let mut all_corners = Vec::new();
    for &face in target_faces {
        let fc: Vec<Corner> = mesh.face_corners(face).collect();
        for &corner in &fc {
            let local = axis_frame(mesh.position(mesh.corner_vertex(corner)), center, axis);
            let d = normalize3(local).unwrap_or([0.0, 0.0, 1.0]);
            let u = libm::atan2(d[1], d[0]) / (2.0 * PI) + 0.5;
            let v = 0.5 + libm::asin(d[2].clamp(-1.0, 1.0)) / PI;
            uvs[corner.index()] = [u, v];
            modified += 1;
        }
        unwrap_face_seam_u(&fc, uvs);
        all_corners.extend(fc);
    }
    normalize_unit_square(&all_corners, uvs);
    (modified, 1)
}

fn project_island_tangent(
    mesh: &Mesh,
    faces: &[Face],
    normal: [f64; 3],
    uvs: &mut [[f64; 2]],
) -> UvIsland {
    let (t, b) = tangent_basis(normal);
    let mut corners = Vec::new();
    let mut min_u = f64::INFINITY;
    let mut min_v = f64::INFINITY;
    let mut max_u = f64::NEG_INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    for &face in faces {
        for corner in mesh.face_corners(face) {
            let p = mesh.position(mesh.corner_vertex(corner));
            let u = dot3(p, t);
            let v = dot3(p, b);
            uvs[corner.index()] = [u, v];
            min_u = min_u.min(u);
            min_v = min_v.min(v);
            max_u = max_u.max(u);
            max_v = max_v.max(v);
            corners.push(corner);
        }
    }
    UvIsland {
        faces: faces.to_vec(),
        corners,
        bounds: [min_u, min_v, max_u, max_v],
    }
}

fn island_has_self_overlap(
    island_faces: &[Face],
    face_tris: &BTreeMap<usize, Vec<[Corner; 3]>>,
    uvs: &[[f64; 2]],
) -> bool {
    let mut tris = Vec::new();
    for &f in island_faces {
        if let Some(ft) = face_tris.get(&f.index()) {
            for t in ft {
                tris.push([uvs[t[0].index()], uvs[t[1].index()], uvs[t[2].index()]]);
            }
        }
    }
    for i in 0..tris.len() {
        for j in (i + 1)..tris.len() {
            if tri_overlap_area_2d(tris[i], tris[j]) > 1e-12 {
                return true;
            }
        }
    }
    false
}

fn project_smart(
    mesh: &Mesh,
    target_faces: &[Face],
    angle_degrees: f64,
    margin: f64,
    uvs: &mut [[f64; 2]],
) -> Result<(usize, usize)> {
    let normals = compute_face_normals(mesh);
    let target_set: BTreeSet<usize> = target_faces.iter().map(|f| f.index()).collect();
    let cos_thresh = libm::cos(angle_degrees * (PI / 180.0)).max(1e-6);

    // Compute approximate face areas for deterministic largest-first cluster seeding.
    let tri = crate::triangulate(mesh);
    let mut face_tris: BTreeMap<usize, Vec<[Corner; 3]>> = BTreeMap::new();
    for t in tri.triangles {
        let f = mesh.corner_face(t[0]);
        if target_set.contains(&f.index()) {
            face_tris.entry(f.index()).or_default().push(t);
        }
    }
    let mut face_area: BTreeMap<usize, f64> = BTreeMap::new();
    for &f in target_faces {
        let a = face_tris.get(&f.index()).map_or(0.0, |ts| {
            ts.iter()
                .map(|t| {
                    super::math::tri_area_3d(
                        mesh.position(mesh.corner_vertex(t[0])),
                        mesh.position(mesh.corner_vertex(t[1])),
                        mesh.position(mesh.corner_vertex(t[2])),
                    )
                })
                .sum()
        });
        face_area.insert(f.index(), a);
    }

    // Order unassigned seeds: largest area first, tie-break by face creation index.
    let mut order: Vec<Face> = target_faces.to_vec();
    order.sort_unstable_by(|a, b| {
        let aa = face_area[&a.index()];
        let ab = face_area[&b.index()];
        ab.total_cmp(&aa).then_with(|| a.index().cmp(&b.index()))
    });

    // Assign each face to a normal cluster whose axis satisfies dot(n, axis) >= cos_thresh > 0.
    let mut assigned = BTreeSet::new();
    let mut raw_clusters: Vec<(Vec<Face>, [f64; 3])> = Vec::new();
    for &seed in &order {
        if assigned.contains(&seed.index()) {
            continue;
        }
        let seed_normal = normals[seed.index()].unwrap_or([0.0, 0.0, 1.0]);
        let mut cluster = vec![seed];
        assigned.insert(seed.index());
        for &cand in &order {
            if assigned.contains(&cand.index()) {
                continue;
            }
            let cn = normals[cand.index()].unwrap_or([0.0, 0.0, 1.0]);
            if dot3(cn, seed_normal) >= cos_thresh - 1e-12 {
                cluster.push(cand);
                assigned.insert(cand.index());
            }
        }
        raw_clusters.push((cluster, seed_normal));
    }

    // Split each cluster into edge-connected components so disjoint patches become separate islands.
    let mut islands: Vec<UvIsland> = Vec::new();
    for (cluster, axis_normal) in raw_clusters {
        let in_cluster: BTreeSet<usize> = cluster.iter().map(|f| f.index()).collect();
        let mut uf = UnionFind::new(mesh.places(Domain::Face));
        for &f in &cluster {
            for c in mesh.face_corners(f) {
                let e = mesh.corner_edge(c);
                let ec = mesh.edge_corners(e);
                if ec.len() == 2 && mesh.corner_vertex(ec[0]) != mesh.corner_vertex(ec[1]) {
                    let f0 = mesh.corner_face(ec[0]);
                    let f1 = mesh.corner_face(ec[1]);
                    if in_cluster.contains(&f0.index()) && in_cluster.contains(&f1.index()) {
                        uf.union(f0.index(), f1.index());
                    }
                }
            }
        }
        let mut comps: BTreeMap<usize, Vec<Face>> = BTreeMap::new();
        for f in cluster {
            comps.entry(uf.find(f.index())).or_default().push(f);
        }
        for (_, mut comp) in comps {
            comp.sort_unstable_by_key(|f| f.index());
            let isl = project_island_tangent(mesh, &comp, axis_normal, uvs);
            // Guarantee zero self-overlap inside concave patches by falling back to per-face islands.
            if comp.len() > 1 && island_has_self_overlap(&comp, &face_tris, uvs) {
                for f in comp {
                    let fnrm = normals[f.index()].unwrap_or([0.0, 0.0, 1.0]);
                    islands.push(project_island_tangent(mesh, &[f], fnrm, uvs));
                }
            } else {
                islands.push(isl);
            }
        }
    }

    islands.sort_unstable_by_key(|isl| isl.faces[0].index());
    let modified: usize = islands.iter().map(|isl| isl.corners.len()).sum();
    let summary = pack_islands(mesh, &islands, uvs, margin, false)?;
    Ok((modified, summary.islands))
}
