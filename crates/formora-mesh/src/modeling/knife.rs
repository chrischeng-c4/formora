//! `mesh.knife`: cut mesh faces by a plane or by a 3D polyline projected along an explicit direction.
use super::{
    CreatedTracker, ElementSelector, GEOM_EPS, ModelingResult, face_corner_at, find_mesh,
    is_finite3, mesh_err, resolve_element_selector, save_mesh, signed_distance_plane,
};
use crate::uv::math::{cross3, dot3, norm3, normalize3, sub3};
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Edge, Face, Mesh, Vertex};
use formora_core::operation::{EditContext, Result};
use formora_core::scene::SelectionDomain;
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlaneCut {
    /// Point on the cutting plane `[x, y, z]` in metres.
    pub point: [f64; 3],
    /// Non-zero normal vector of the cutting plane `[x, y, z]`.
    pub normal: [f64; 3],
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolylineCut {
    /// Ordered 3D polyline points in metres (at least 2 points).
    pub points: Vec<[f64; 3]>,
    /// Explicit non-zero projection direction vector (never depends on a camera).
    pub direction: [f64; 3],
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KnifeInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// Infinite cutting plane `{ point, normal }`. Mutually exclusive with `polyline`.
    pub plane: Option<PlaneCut>,
    /// 3D polyline with explicit projection direction. Mutually exclusive with `plane`.
    pub polyline: Option<PolylineCut>,
    /// Optional face selector limiting which faces are cut (defaults to all faces).
    pub select: Option<ElementSelector>,
}

pub fn knife_op(cx: &mut EditContext, input: KnifeInput) -> Result<ModelingResult> {
    if input.plane.is_some() == input.polyline.is_some() {
        return Err(Error::new(
            Code::MeshInvalidParameter,
            "",
            "provide exactly one of plane or polyline",
        ));
    }

    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let target_faces: BTreeSet<Face> = match &input.select {
        Some(sel) => {
            let resolved = resolve_element_selector(
                cx.scene(),
                &input.mesh,
                &mesh,
                sel,
                SelectionDomain::Face,
                &[SelectionDomain::Face],
                "/select",
            )?;
            resolved
                .ids
                .iter()
                .map(|id| mesh.face(id).map_err(|e| mesh_err("/select", e)))
                .collect::<Result<_>>()?
        }
        None => mesh.faces().collect(),
    };

    let tracker = CreatedTracker::start(&mesh);

    if let Some(plane) = &input.plane {
        if !is_finite3(plane.point) {
            return Err(Error::new(
                Code::MeshInvalidParameter,
                "/plane/point",
                "plane point must be finite",
            ));
        }
        if !is_finite3(plane.normal) {
            return Err(Error::new(
                Code::MeshInvalidParameter,
                "/plane/normal",
                "plane normal must be finite",
            ));
        }
        let Some(unit_n) = normalize3(plane.normal) else {
            return Err(Error::new(
                Code::MeshInvalidParameter,
                "/plane/normal",
                "plane normal must be non-zero",
            ));
        };
        cut_by_plane(&mut mesh, &target_faces, plane.point, unit_n, None)?;
    } else if let Some(poly) = &input.polyline {
        if poly.points.len() < 2 {
            return Err(Error::new(
                Code::MeshInvalidParameter,
                "/polyline/points",
                "polyline requires at least 2 points",
            ));
        }
        for (i, p) in poly.points.iter().enumerate() {
            if !is_finite3(*p) {
                return Err(Error::new(
                    Code::MeshInvalidParameter,
                    format!("/polyline/points/{i}"),
                    "polyline point must be finite",
                ));
            }
        }
        if !is_finite3(poly.direction) {
            return Err(Error::new(
                Code::MeshInvalidParameter,
                "/polyline/direction",
                "projection direction must be finite",
            ));
        }
        let Some(dir_unit) = normalize3(poly.direction) else {
            return Err(Error::new(
                Code::MeshInvalidParameter,
                "/polyline/direction",
                "projection direction must be non-zero",
            ));
        };

        let mut active_faces = target_faces;
        for i in 0..poly.points.len() - 1 {
            let p0 = poly.points[i];
            let p1 = poly.points[i + 1];
            let seg = sub3(p1, p0);
            let seg_len = norm3(seg);
            if seg_len <= 1e-12 {
                return Err(Error::new(
                    Code::MeshInvalidParameter,
                    format!("/polyline/points/{i}"),
                    "consecutive polyline points must differ",
                ));
            }
            let raw_n = cross3(seg, dir_unit);
            let Some(unit_n) = normalize3(raw_n) else {
                return Err(Error::new(
                    Code::MeshInvalidParameter,
                    "/polyline/direction",
                    "projection direction must not be parallel to a polyline segment",
                ));
            };
            let seg_unit = super::scale3(seg, 1.0 / seg_len);
            let span = RibbonSpan {
                p0,
                seg_unit,
                seg_len,
                dir_unit,
            };
            let new_faces = cut_by_plane(&mut mesh, &active_faces, p0, unit_n, Some(span))?;
            active_faces.extend(new_faces);
        }
    }

    Ok(save_mesh(cx, &input.mesh, mesh, rest, &tracker))
}

struct RibbonSpan {
    p0: [f64; 3],
    seg_unit: [f64; 3],
    seg_len: f64,
    dir_unit: [f64; 3],
}

/// Cuts faces in `target_faces` by plane `(point, unit_n)`.
/// When `span` is `Some`, only edge crossings whose projection perpendicular to `dir_unit`
/// falls within `[0, seg_len]` along `seg_unit` are split.
/// Returns any newly created faces so subsequent polyline segments can cut them too.
fn cut_by_plane(
    mesh: &mut Mesh,
    target_faces: &BTreeSet<Face>,
    point: [f64; 3],
    unit_n: [f64; 3],
    span: Option<RibbonSpan>,
) -> Result<Vec<Face>> {
    let mut candidate_edges: BTreeSet<Edge> = BTreeSet::new();
    for &f in target_faces {
        if !mesh.contains(f) {
            continue;
        }
        for c in mesh.face_corners(f) {
            candidate_edges.insert(mesh.corner_edge(c));
        }
    }

    let in_span = |pos: [f64; 3]| -> bool {
        let Some(ref s) = span else {
            return true;
        };
        // Project (pos - p0) onto plane perpendicular to dir_unit, then measure along seg_unit.
        let rel = sub3(pos, s.p0);
        let seg_perp = sub3(
            s.seg_unit,
            super::scale3(s.dir_unit, dot3(s.seg_unit, s.dir_unit)),
        );
        let denom = dot3(seg_perp, seg_perp);
        if denom <= 1e-15 {
            return false;
        }
        let dist = dot3(rel, seg_perp) / denom;
        dist >= -1e-9 && dist <= s.seg_len + 1e-9
    };

    // Split crossing edges.
    let mut cut_verts: BTreeSet<Vertex> = BTreeSet::new();
    for &e in &candidate_edges {
        let [va, vb] = mesh.edge_vertices(e);
        let pa = mesh.position(va);
        let pb = mesh.position(vb);
        let da = signed_distance_plane(pa, point, unit_n);
        let db = signed_distance_plane(pb, point, unit_n);
        if da.abs() <= GEOM_EPS && in_span(pa) {
            cut_verts.insert(va);
        }
        if db.abs() <= GEOM_EPS && in_span(pb) {
            cut_verts.insert(vb);
        }
        if (da > GEOM_EPS && db < -GEOM_EPS) || (da < -GEOM_EPS && db > GEOM_EPS) {
            let t = (da / (da - db)).clamp(1e-12, 1.0 - 1e-12);
            let hit = [
                pa[0] + t * (pb[0] - pa[0]),
                pa[1] + t * (pb[1] - pa[1]),
                pa[2] + t * (pb[2] - pa[2]),
            ];
            if in_span(hit) {
                let (nv, _) = mesh
                    .split_edge(e, t)
                    .map_err(|err| mesh_err("/plane", err))?;
                cut_verts.insert(nv);
            }
        }
    }

    // Split each target face that has at least 2 non-adjacent cut vertices separating positive/negative sides.
    let mut new_faces = Vec::new();
    let face_list: Vec<Face> = target_faces.iter().copied().collect();
    for f in face_list {
        if !mesh.contains(f) {
            continue;
        }
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let mut on_plane: Vec<(usize, Vertex)> = Vec::new();
        let mut has_pos = false;
        let mut has_neg = false;
        for (i, &c) in corners.iter().enumerate() {
            let v = mesh.corner_vertex(c);
            let d = signed_distance_plane(mesh.position(v), point, unit_n);
            if d > GEOM_EPS {
                has_pos = true;
            } else if d < -GEOM_EPS {
                has_neg = true;
            }
            if cut_verts.contains(&v) {
                on_plane.push((i, v));
            }
        }
        if !has_pos || !has_neg || on_plane.len() < 2 {
            continue;
        }
        // Order crossing vertices along a tangent direction in the plane so we pair consecutive crossings.
        let mut axis = cross3(unit_n, [0.0, 0.0, 1.0]);
        if norm3(axis) <= 1e-6 {
            axis = cross3(unit_n, [1.0, 0.0, 0.0]);
        }
        let axis = normalize3(axis).unwrap_or([1.0, 0.0, 0.0]);
        let line_dir = normalize3(cross3(unit_n, axis)).unwrap_or([0.0, 1.0, 0.0]);
        on_plane.sort_by(|a, b| {
            let pa = mesh.position(a.1);
            let pb = mesh.position(b.1);
            let ka = dot3(pa, line_dir);
            let kb = dot3(pb, line_dir);
            ka.total_cmp(&kb)
                .then_with(|| dot3(pa, axis).total_cmp(&dot3(pb, axis)))
        });

        let mut work_face = f;
        for pair in on_plane.chunks(2) {
            if pair.len() < 2 {
                break;
            }
            let va = pair[0].1;
            let vb = pair[1].1;
            // Find whichever face from this split chain currently contains both va and vb.
            let target = find_face_with_both(mesh, work_face, &new_faces, va, vb);
            let Some(cur_f) = target else {
                continue;
            };
            let Some(ca) = face_corner_at(mesh, cur_f, va) else {
                continue;
            };
            let Some(cb) = face_corner_at(mesh, cur_f, vb) else {
                continue;
            };
            if ca == cb || mesh.next_corner(ca) == cb || mesh.next_corner(cb) == ca {
                continue;
            }
            if let Ok((_, nf)) = mesh.split_face(ca, cb) {
                new_faces.push(nf);
                work_face = nf;
            }
        }
    }

    Ok(new_faces)
}

fn find_face_with_both(
    mesh: &Mesh,
    primary: Face,
    created: &[Face],
    va: Vertex,
    vb: Vertex,
) -> Option<Face> {
    if mesh.contains(primary)
        && face_corner_at(mesh, primary, va).is_some()
        && face_corner_at(mesh, primary, vb).is_some()
    {
        return Some(primary);
    }
    created
        .iter()
        .rev()
        .find(|&&f| {
            mesh.contains(f)
                && face_corner_at(mesh, f, va).is_some()
                && face_corner_at(mesh, f, vb).is_some()
        })
        .copied()
}
