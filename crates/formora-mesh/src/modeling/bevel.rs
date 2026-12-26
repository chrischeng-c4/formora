//! `mesh.bevel`: bevel selected edges or vertices with configurable width, segments, profile,
//! and overlap clamping.
use super::{
    CreatedTracker, ElementSelector, ModelingResult, centroid3, check_edge_manifold,
    check_vertex_manifold, copy_vertex_attrs, face_normal_or_fallback, find_mesh, mesh_err,
    miter_offset_in_plane, resolve_element_selector, save_mesh, scale3,
};
use crate::queries::vertex_fan;
use crate::uv::math::{add3, dot3, norm3, normalize3, sub3};
use formora_core::error::{Code, Error};
use formora_core::mesh::topology::{Domain, Edge, Face, Mesh, Value as Attr, Vertex};
use formora_core::operation::{EditContext, Result, Warning};
use formora_core::scene::SelectionDomain;
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

fn default_segments() -> u32 {
    1
}

fn default_profile() -> f64 {
    0.5
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BevelInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// Edges or vertices to bevel (default domain: `edge`).
    pub select: ElementSelector,
    /// Offset width in metres along adjacent faces (`> 0`).
    pub width: f64,
    /// Number of bevel profile segments, from 1 to 32 (default `1`).
    #[serde(default = "default_segments")]
    #[schemars(range(min = 1, max = 32))]
    pub segments: u32,
    /// Profile curvature in `[0.0, 1.0]` (default `0.5` circular arc).
    #[serde(default = "default_profile")]
    pub profile: f64,
    /// When true, clamp width to the maximum non-overlapping width and emit a warning.
    #[serde(default)]
    pub clamp: bool,
}

pub fn bevel_op(cx: &mut EditContext, input: BevelInput) -> Result<ModelingResult> {
    if !input.width.is_finite() || input.width <= 0.0 {
        return Err(Error::new(
            Code::MeshInvalidParameter,
            "/width",
            "width must be finite and > 0",
        ));
    }
    if !(1..=32).contains(&input.segments) {
        return Err(Error::new(
            Code::InputInvalid,
            "/segments",
            "segments must be between 1 and 32",
        ));
    }
    if !input.profile.is_finite() || !(0.0..=1.0).contains(&input.profile) {
        return Err(Error::new(
            Code::MeshInvalidParameter,
            "/profile",
            "profile must be finite and in [0.0, 1.0]",
        ));
    }

    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let resolved = resolve_element_selector(
        cx.scene(),
        &input.mesh,
        &mesh,
        &input.select,
        SelectionDomain::Edge,
        &[SelectionDomain::Edge, SelectionDomain::Vertex],
        "/select",
    )?;
    let tracker = CreatedTracker::start(&mesh);

    let warn = match resolved.domain {
        SelectionDomain::Edge => {
            let edges: Vec<Edge> = resolved
                .ids
                .iter()
                .map(|id| mesh.edge(id).map_err(|e| mesh_err("/select", e)))
                .collect::<Result<_>>()?;
            bevel_edges(
                &mut mesh,
                &edges,
                input.width,
                input.segments as usize,
                input.profile,
                input.clamp,
            )?
        }
        SelectionDomain::Vertex => {
            let verts: Vec<Vertex> = resolved
                .ids
                .iter()
                .map(|id| mesh.vertex(id).map_err(|e| mesh_err("/select", e)))
                .collect::<Result<_>>()?;
            bevel_vertices(&mut mesh, &verts, input.width, input.clamp)?
        }
        SelectionDomain::Face => unreachable!("filtered by allowed_domains"),
    };

    if let Some(warning) = warn {
        cx.warn(warning);
    }

    Ok(save_mesh(cx, &input.mesh, mesh, rest, &tracker))
}

fn check_width_or_clamp(
    requested: f64,
    max_safe: f64,
    clamp: bool,
) -> Result<(f64, Option<Warning>)> {
    if max_safe <= 1e-12 {
        return Err(Error::new(
            Code::MeshBevelOverlap,
            "/width",
            "selected geometry cannot be beveled without overlap",
        ));
    }
    if requested >= max_safe - 1e-12 {
        if clamp {
            let effective = max_safe * (1.0 - 1e-3);
            let warning = Warning {
                code: Code::MeshBevelOverlap,
                path: "/width".into(),
                message: format!(
                    "bevel width {requested} overlapped adjacent geometry; clamped to {effective:.6}"
                ),
            };
            Ok((effective, Some(warning)))
        } else {
            Err(Error::new(
                Code::MeshBevelOverlap,
                "/width",
                format!(
                    "bevel width {requested} exceeds maximum safe width {max_safe:.6} and would overlap"
                ),
            ))
        }
    } else {
        Ok((requested, None))
    }
}

/// Evaluates a quadratic rational Bézier profile between `a` and `b` around original corner `o`.
fn eval_profile_point(a: [f64; 3], o: [f64; 3], b: [f64; 3], t: f64, profile: f64) -> [f64; 3] {
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    // Compute exact circular arc weight `cos(half_angle)` for `profile == 0.5`.
    let va = sub3(a, o);
    let vb = sub3(b, o);
    let la = norm3(va);
    let lb = norm3(vb);
    let w_circle = if la > 1e-15 && lb > 1e-15 {
        let cos_alpha = dot3(scale3(va, 1.0 / la), scale3(vb, 1.0 / lb)).clamp(-0.9999, 0.9999);
        // For angle alpha between vectors from corner `o` to tangent points `a, b`,
        // the inscribed circular arc has Bézier weight sin(alpha / 2).
        libm::sqrt(((1.0 - cos_alpha) * 0.5).max(0.0))
    } else {
        libm::sqrt(0.5)
    };
    let weight = if profile <= 0.5 {
        w_circle * (profile * 2.0)
    } else {
        let u = (profile - 0.5) * 2.0;
        w_circle + u * u * (20.0 - w_circle)
    };
    let om = 1.0 - t;
    let w0 = om * om;
    let w1 = 2.0 * weight * om * t;
    let w2 = t * t;
    let denom = w0 + w1 + w2;
    if denom.abs() <= 1e-15 {
        return add3(scale3(a, om), scale3(b, t));
    }
    [
        (w0 * a[0] + w1 * o[0] + w2 * b[0]) / denom,
        (w0 * a[1] + w1 * o[1] + w2 * b[1]) / denom,
        (w0 * a[2] + w1 * o[2] + w2 * b[2]) / denom,
    ]
}

fn bevel_vertices(
    mesh: &mut Mesh,
    verts: &[Vertex],
    width: f64,
    clamp: bool,
) -> Result<Option<Warning>> {
    let selected: BTreeSet<Vertex> = verts.iter().copied().collect();
    for &v in &selected {
        check_vertex_manifold(mesh, v, "/select")?;
    }

    let mut max_safe = f64::INFINITY;
    for e in mesh.edges() {
        let [a, b] = mesh.edge_vertices(e);
        let sa = selected.contains(&a);
        let sb = selected.contains(&b);
        if sa || sb {
            let len = norm3(sub3(mesh.position(b), mesh.position(a)));
            let limit = if sa && sb { len * 0.5 } else { len };
            if limit < max_safe {
                max_safe = limit;
            }
        }
    }
    let (eff_w, warning) = check_width_or_clamp(width, max_safe, clamp)?;

    // Create offset vertex along each incident edge of each selected vertex.
    let mut edge_off: BTreeMap<(Vertex, Edge), Vertex> = BTreeMap::new();
    for &v in &selected {
        let pv = mesh.position(v);
        for e in mesh.vertex_edges(v) {
            let [a, b] = mesh.edge_vertices(e);
            let other = if a == v { b } else { a };
            let dir = normalize3(sub3(mesh.position(other), pv)).ok_or_else(|| {
                Error::new(
                    Code::MeshInvalidEdit,
                    "/select",
                    format!("edge {} has zero length", mesh.id(e)),
                )
            })?;
            let pos = add3(pv, scale3(dir, eff_w));
            let nv = mesh.add_vertex(pos).map_err(|e| mesh_err("/select", e))?;
            copy_vertex_attrs(mesh, nv, v).map_err(|e| mesh_err("/select", e))?;
            edge_off.insert((v, e), nv);
        }
    }

    // Rewrite every face touching a selected vertex.
    let mut touched_faces = BTreeSet::new();
    for &v in &selected {
        for e in mesh.vertex_edges(v) {
            for f in mesh.edge_faces(e) {
                touched_faces.insert(f);
            }
        }
    }
    let mut face_rewrites = Vec::with_capacity(touched_faces.len());
    for &f in &touched_faces {
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let k = corners.len();
        let mut new_ring = Vec::with_capacity(k * 2);
        let f_vals = snap_face(mesh, f);
        for i in 0..k {
            let prev_c = corners[(i + k - 1) % k];
            let cur_c = corners[i];
            let v = mesh.corner_vertex(cur_c);
            if selected.contains(&v) {
                let e_in = mesh.corner_edge(prev_c);
                let e_out = mesh.corner_edge(cur_c);
                new_ring.push(edge_off[&(v, e_in)]);
                new_ring.push(edge_off[&(v, e_out)]);
            } else {
                new_ring.push(v);
            }
        }
        face_rewrites.push((f, new_ring, f_vals));
    }

    // Build cap faces around each selected vertex in reverse fan order (outward CCW).
    let mut cap_plans = Vec::with_capacity(selected.len());
    for &v in &selected {
        if let Some(fan) = vertex_fan(mesh, v) {
            let mut ring = Vec::with_capacity(fan.faces.len());
            for &f in &fan.faces {
                let corners: Vec<_> = mesh.face_corners(f).collect();
                let k = corners.len();
                if let Some(pos) = corners.iter().position(|c| mesh.corner_vertex(*c) == v) {
                    let e_out = mesh.corner_edge(corners[pos]);
                    let e_in = mesh.corner_edge(corners[(pos + k - 1) % k]);
                    let va = edge_off[&(v, e_out)];
                    let vb = edge_off[&(v, e_in)];
                    let _ = vb;
                    ring.push(va);
                }
            }
            if ring.len() >= 3 {
                cap_plans.push((ring, fan.faces[0]));
            }
        }
    }

    let mut old_edges = BTreeSet::new();
    for &v in &selected {
        for e in mesh.vertex_edges(v) {
            old_edges.insert(e);
        }
    }
    for (f, _, _) in &face_rewrites {
        mesh.remove_face(*f).map_err(|e| mesh_err("/select", e))?;
    }
    for (_, ring, f_vals) in face_rewrites {
        let nf = mesh.add_face(&ring).map_err(|e| mesh_err("/select", e))?;
        for (name, val) in &f_vals {
            let _ = mesh.set_value(name, nf, val.clone());
        }
    }
    for (ring, src_f) in cap_plans {
        let f_vals = snap_face(mesh, src_f);
        let nf = mesh.add_face(&ring).map_err(|e| mesh_err("/select", e))?;
        for (name, val) in &f_vals {
            let _ = mesh.set_value(name, nf, val.clone());
        }
    }
    prune_orphaned_elements(mesh, &old_edges, &selected);

    Ok(warning)
}

fn prune_orphaned_elements(
    mesh: &mut Mesh,
    candidate_edges: &BTreeSet<Edge>,
    candidate_verts: &BTreeSet<Vertex>,
) {
    for &e in candidate_edges {
        if mesh.contains(e) && mesh.edge_corners(e).is_empty() {
            let _ = mesh.remove_edge(e);
        }
    }
    for &v in candidate_verts {
        if mesh.contains(v) && mesh.vertex_edges(v).is_empty() {
            let _ = mesh.remove_vertex(v);
        }
    }
}

fn snap_face(mesh: &Mesh, f: Face) -> Vec<(String, Attr)> {
    let mut out = Vec::new();
    for layer in mesh.layers() {
        if layer.domain == Domain::Face {
            if let Ok(v) = mesh.value(&layer.name, f) {
                out.push((layer.name, v));
            }
        }
    }
    out
}

/// Computes unit-width corner offset vector in face plane for corner `i` of `face`.
fn corner_unit_offset(
    mesh: &Mesh,
    face: Face,
    i: usize,
    corners: &[formora_core::mesh::topology::Corner],
    beveled: &BTreeSet<Edge>,
) -> Result<[f64; 3]> {
    let k = corners.len();
    let e_prev = mesh.corner_edge(corners[(i + k - 1) % k]);
    let e_next = mesh.corner_edge(corners[i]);
    let b_prev = beveled.contains(&e_prev);
    let b_next = beveled.contains(&e_next);
    if !b_prev && !b_next {
        return Ok([0.0; 3]);
    }
    let p_prev = mesh.position(mesh.corner_vertex(corners[(i + k - 1) % k]));
    let p_cur = mesh.position(mesh.corner_vertex(corners[i]));
    let p_next = mesh.position(mesh.corner_vertex(corners[(i + 1) % k]));
    let d_prev = normalize3(sub3(p_cur, p_prev)).ok_or_else(|| {
        Error::new(
            Code::MeshInvalidEdit,
            "/select",
            format!("face {} has a degenerate edge", mesh.id(face)),
        )
    })?;
    let d_next = normalize3(sub3(p_next, p_cur)).ok_or_else(|| {
        Error::new(
            Code::MeshInvalidEdit,
            "/select",
            format!("face {} has a degenerate edge", mesh.id(face)),
        )
    })?;
    let n = face_normal_or_fallback(mesh, face);

    if b_prev && b_next {
        miter_offset_in_plane(d_prev, d_next, n, 1.0).ok_or_else(|| {
            Error::new(
                Code::MeshBevelOverlap,
                "/width",
                format!(
                    "sharp corner in face {} prevents bevel offset",
                    mesh.id(face)
                ),
            )
        })
    } else if b_prev {
        // Slide along `d_next` so perpendicular distance to `e_prev` is 1.0.
        let sin_theta = norm3(super::cross3(d_prev, d_next)).max(1e-6);
        Ok(scale3(d_next, 1.0 / sin_theta))
    } else {
        // Slide along `-d_prev` so perpendicular distance to `e_next` is 1.0.
        let sin_theta = norm3(super::cross3(d_prev, d_next)).max(1e-6);
        Ok(scale3(d_prev, -1.0 / sin_theta))
    }
}

fn bevel_edges(
    mesh: &mut Mesh,
    edges: &[Edge],
    width: f64,
    segments: usize,
    profile: f64,
    clamp: bool,
) -> Result<Option<Warning>> {
    let beveled: BTreeSet<Edge> = edges.iter().copied().collect();
    let mut touched_verts = BTreeSet::new();
    let mut touched_faces = BTreeSet::new();
    for &e in &beveled {
        check_edge_manifold(mesh, e, "/select")?;
        if mesh.edge_corners(e).len() != 2 {
            return Err(Error::new(
                Code::MeshNonManifold,
                "/select",
                format!(
                    "edge {} must have exactly 2 incident faces for bevel",
                    mesh.id(e)
                ),
            ));
        }
        for v in mesh.edge_vertices(e) {
            touched_verts.insert(v);
        }
        for f in mesh.edge_faces(e) {
            touched_faces.insert(f);
        }
    }
    for &v in &touched_verts {
        check_vertex_manifold(mesh, v, "/select")?;
        for e in mesh.vertex_edges(v) {
            for f in mesh.edge_faces(e) {
                touched_faces.insert(f);
            }
        }
    }

    // Compute unit-width corner offsets for every face touching any beveled edge/vertex.
    let mut unit_offsets: BTreeMap<(Face, Vertex), [f64; 3]> = BTreeMap::new();
    let mut max_safe = f64::INFINITY;
    for &f in &touched_faces {
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let k = corners.len();
        let mut offs = Vec::with_capacity(k);
        for i in 0..k {
            let off = corner_unit_offset(mesh, f, i, &corners, &beveled)?;
            let v = mesh.corner_vertex(corners[i]);
            unit_offsets.insert((f, v), off);
            offs.push(off);
        }
        for i in 0..k {
            let j = (i + 1) % k;
            let pa = mesh.position(mesh.corner_vertex(corners[i]));
            let pb = mesh.position(mesh.corner_vertex(corners[j]));
            let dv = sub3(pb, pa);
            let len = norm3(dv);
            if len <= 1e-15 {
                continue;
            }
            let u = scale3(dv, 1.0 / len);
            let da = dot3(offs[i], u);
            let db = -dot3(offs[j], u);
            let rate = da + db;
            if rate > 1e-12 {
                let lim = len / rate;
                if lim < max_safe {
                    max_safe = lim;
                }
            }
        }
    }

    let (eff_w, warning) = check_width_or_clamp(width, max_safe, clamp)?;

    // For each vertex `v` touched by beveled edges, create offset vertex per `(face, v)` that needs one.
    // Specifically: if a face `f` incident to `v` has at least one beveled edge at `v`, it gets a new
    // offset vertex `face_vert[(f, v)]`. Adjacent faces sharing a non-beveled edge meeting `v` reuse
    // the same vertex when their computed offset positions match (within 1e-10).
    let mut face_vert: BTreeMap<(Face, Vertex), Vertex> = BTreeMap::new();
    let mut created_at_vert: BTreeMap<Vertex, Vec<([f64; 3], Vertex)>> = BTreeMap::new();

    for &v in &touched_verts {
        let pv = mesh.position(v);
        let fan = vertex_fan(mesh, v).expect("validated manifold");
        for &f in &fan.faces {
            let off = unit_offsets.get(&(f, v)).copied().unwrap_or([0.0; 3]);
            if norm3(off) <= 1e-15 {
                continue;
            }
            let target_pos = add3(pv, scale3(off, eff_w));
            let bucket = created_at_vert.entry(v).or_default();
            let existing = bucket
                .iter()
                .find(|(pos, _)| norm3(sub3(*pos, target_pos)) <= 1e-10)
                .map(|(_, hv)| *hv);
            let hv = match existing {
                Some(hv) => hv,
                None => {
                    let nv = mesh
                        .add_vertex(target_pos)
                        .map_err(|e| mesh_err("/select", e))?;
                    copy_vertex_attrs(mesh, nv, v).map_err(|e| mesh_err("/select", e))?;
                    bucket.push((target_pos, nv));
                    nv
                }
            };
            face_vert.insert((f, v), hv);
        }
    }

    // Collect original face data (rewritten ring + snapshot of face attribute layers) before removal.
    let mut face_plans = Vec::with_capacity(touched_faces.len());
    for &f in &touched_faces {
        let corners: Vec<_> = mesh.face_corners(f).collect();
        let f_vals = snap_face(mesh, f);
        let mut new_ring = Vec::with_capacity(corners.len() + 2);
        for c in &corners {
            let v = mesh.corner_vertex(*c);
            if let Some(&nv) = face_vert.get(&(f, v)) {
                new_ring.push(nv);
            } else if touched_verts.contains(&v) {
                // Non-beveled face touching a beveled vertex: replace `v` with the ordered
                // sequence of beveled offset vertices across its corner fan span at `v`.
                let fan = vertex_fan(mesh, v).expect("validated manifold");
                let k = fan.faces.len();
                let pos = fan.faces.iter().position(|ff| *ff == f).expect("in fan");
                // Walk forward from `f` until hitting a face with a beveled edge, and backward similarly.
                let mut prev_nv = None;
                for step in 1..k {
                    let ff = fan.faces[(pos + k - step) % k];
                    if let Some(&nv) = face_vert.get(&(ff, v)) {
                        prev_nv = Some(nv);
                        break;
                    }
                }
                let mut next_nv = None;
                for step in 1..k {
                    let ff = fan.faces[(pos + step) % k];
                    if let Some(&nv) = face_vert.get(&(ff, v)) {
                        next_nv = Some(nv);
                        break;
                    }
                }
                match (next_nv, prev_nv) {
                    (Some(a), Some(b)) if a != b => {
                        new_ring.push(a);
                        new_ring.push(b);
                    }
                    (Some(a), _) | (_, Some(a)) => {
                        new_ring.push(a);
                    }
                    _ => {
                        new_ring.push(v);
                    }
                }
            } else {
                new_ring.push(v);
            }
        }
        // Deduplicate consecutive identical vertices that can arise when two adjacent faces merge corners.
        let mut clean = Vec::with_capacity(new_ring.len());
        for v in new_ring {
            if clean.last() != Some(&v) {
                clean.push(v);
            }
        }
        if clean.len() > 1 && clean.first() == clean.last() {
            clean.pop();
        }
        face_plans.push((f, clean, f_vals));
    }

    // Prepare bevel edge strips: for each beveled edge `e`, find its two directed half-edges.
    // Half-edge `c0` in face `f0` goes `v0 -> v1` (`f0` is on the left of `v0 -> v1`),
    // half-edge `c1` in face `f1` goes `v1 -> v0`.
    // The strip between `f0` and `f1` connects:
    //   end v0: f0_v0 -> f1_v0
    //   end v1: f0_v1 -> f1_v1
    // With outward CCW winding: `[f0_v1, f0_v0, f1_v0, f1_v1]`.
    struct EdgeStrip {
        v0: Vertex,
        v1: Vertex,
        a0: Vertex, // (f0, v0)
        b0: Vertex, // (f1, v0)
        a1: Vertex, // (f0, v1)
        b1: Vertex, // (f1, v1)
        src_vals: Vec<(String, Attr)>,
        arc0: Vec<Vertex>, // len = segments + 1, from a0 to b0
        arc1: Vec<Vertex>, // len = segments + 1, from a1 to b1
    }

    let mut strips: Vec<EdgeStrip> = Vec::with_capacity(beveled.len());
    let mut edge_end_arc: BTreeMap<(Edge, Vertex), Vec<Vertex>> = BTreeMap::new();
    // Map `(vertex, ordered_pair_of_faces_across_edge)` -> arc vertices for corner patch building.
    let mut vert_arc_by_edge: BTreeMap<(Vertex, Edge), Vec<Vertex>> = BTreeMap::new();

    for &e in &beveled {
        let corners = mesh.edge_corners(e);
        let c0 = corners[0];
        let c1 = corners[1];
        let f0 = mesh.corner_face(c0);
        let f1 = mesh.corner_face(c1);
        let v0 = mesh.corner_vertex(c0);
        let v1 = mesh.corner_vertex(c1);
        let a0 = face_vert[&(f0, v0)];
        let b0 = face_vert[&(f1, v0)];
        let a1 = face_vert[&(f0, v1)];
        let b1 = face_vert[&(f1, v1)];

        let build_arc =
            |m: &mut Mesh, end_v: Vertex, va: Vertex, vb: Vertex| -> Result<Vec<Vertex>> {
                let mut arc = Vec::with_capacity(segments + 1);
                arc.push(va);
                if segments > 1 {
                    let pa = m.position(va);
                    let pb = m.position(vb);
                    let po = m.position(end_v);
                    for s in 1..segments {
                        let t = (s as f64) / (segments as f64);
                        let pos = eval_profile_point(pa, po, pb, t, profile);
                        let nv = m.add_vertex(pos).map_err(|err| mesh_err("/select", err))?;
                        copy_vertex_attrs(m, nv, end_v).map_err(|err| mesh_err("/select", err))?;
                        arc.push(nv);
                    }
                }
                arc.push(vb);
                Ok(arc)
            };

        let arc0 = build_arc(mesh, v0, a0, b0)?;
        let arc1 = build_arc(mesh, v1, a1, b1)?;
        edge_end_arc.insert((e, v0), arc0.clone());
        edge_end_arc.insert((e, v1), arc1.clone());
        vert_arc_by_edge.insert((v0, e), arc0.clone());
        vert_arc_by_edge.insert((v1, e), arc1.clone());

        strips.push(EdgeStrip {
            v0,
            v1,
            a0,
            b0,
            a1,
            b1,
            src_vals: snap_face(mesh, f0),
            arc0,
            arc1,
        });
    }
    let _ = edge_end_arc;

    // Collect corner patches for vertices with >= 3 beveled incident edges.
    struct CornerPatch {
        /// Ordered outward-CCW boundary loop of arcs (each arc ordered along the loop).
        arcs: Vec<Vec<Vertex>>,
        orig_v: Vertex,
        src_vals: Vec<(String, Attr)>,
    }
    let mut corner_patches: Vec<CornerPatch> = Vec::new();
    for &v in &touched_verts {
        let fan = vertex_fan(mesh, v).expect("validated manifold");
        let inc_beveled: Vec<Edge> = mesh
            .vertex_edges(v)
            .into_iter()
            .filter(|e| beveled.contains(e))
            .collect();
        if inc_beveled.len() < 3 {
            continue;
        }
        // Order the beveled edges around `v` according to the CCW face fan.
        // Between `fan.faces[i]` and `fan.faces[(i+1)%m]` is the edge leaving `v` in `fan.faces[(i+1)%m]`.
        let mut arcs = Vec::with_capacity(inc_beveled.len());
        let m = fan.faces.len();
        for i in 0..m {
            let f_prev = fan.faces[i];
            let f_next = fan.faces[(i + 1) % m];
            // Shared edge between f_prev and f_next at v.
            let c_next = mesh
                .face_corners(f_next)
                .find(|c| mesh.corner_vertex(*c) == v)
                .expect("vertex in fan face");
            let e = mesh.corner_edge(c_next);
            if !beveled.contains(&e) {
                continue;
            }
            let raw_arc = &vert_arc_by_edge[&(v, e)];
            let target_start = face_vert[&(f_prev, v)];
            let ordered_arc = if raw_arc[0] == target_start {
                raw_arc.clone()
            } else {
                let mut rev = raw_arc.clone();
                rev.reverse();
                rev
            };
            arcs.push(ordered_arc);
            let _ = f_next;
        }
        if arcs.len() >= 3 {
            // Check winding against vector from center to original vertex `v`.
            let boundary_starts: Vec<[f64; 3]> = arcs.iter().map(|a| mesh.position(a[0])).collect();
            let c_pt = centroid3(&boundary_starts);
            let out_dir = sub3(mesh.position(v), c_pt);
            let raw_n = super::polygon_newell_raw(&boundary_starts);
            if dot3(raw_n, out_dir) < 0.0 {
                arcs.reverse();
                for arc in &mut arcs {
                    arc.reverse();
                }
            }
            corner_patches.push(CornerPatch {
                arcs,
                orig_v: v,
                src_vals: snap_face(mesh, fan.faces[0]),
            });
        }
    }

    // Collect candidate original edges before removing rewritten faces so unused ones are pruned.
    let mut old_edges = beveled.clone();
    for &v in &touched_verts {
        for e in mesh.vertex_edges(v) {
            old_edges.insert(e);
        }
    }

    // Remove rewritten original faces.
    for (f, _, _) in &face_plans {
        mesh.remove_face(*f).map_err(|e| mesh_err("/select", e))?;
    }

    // Re-add shrunk/modified original faces.
    for (_, ring, f_vals) in face_plans {
        if ring.len() >= 3 {
            let nf = mesh.add_face(&ring).map_err(|e| mesh_err("/select", e))?;
            for (name, val) in &f_vals {
                let _ = mesh.set_value(name, nf, val.clone());
            }
        }
    }

    // Add bevel edge strips.
    for strip in strips {
        let _ = (strip.v0, strip.v1, strip.a0, strip.b0, strip.a1, strip.b1);
        for s in 0..segments {
            let q = [
                strip.arc1[s],
                strip.arc0[s],
                strip.arc0[s + 1],
                strip.arc1[s + 1],
            ];
            let nf = mesh.add_face(&q).map_err(|e| mesh_err("/select", e))?;
            for (name, val) in &strip.src_vals {
                let _ = mesh.set_value(name, nf, val.clone());
            }
        }
    }

    // Add corner patches.
    for patch in corner_patches {
        if segments == 1 {
            let ring: Vec<Vertex> = patch.arcs.iter().map(|a| a[0]).collect();
            let nf = mesh.add_face(&ring).map_err(|e| mesh_err("/select", e))?;
            for (name, val) in &patch.src_vals {
                let _ = mesh.set_value(name, nf, val.clone());
            }
        } else {
            // Collect full ordered boundary ring of vertices from consecutive arcs.
            let mut ring = Vec::with_capacity(patch.arcs.len() * segments);
            for arc in &patch.arcs {
                for &v in &arc[..segments] {
                    ring.push(v);
                }
            }
            let pts: Vec<[f64; 3]> = ring.iter().map(|v| mesh.position(*v)).collect();
            let c_base = centroid3(&pts);
            let po = mesh.position(patch.orig_v);
            let center_pos = if profile <= 0.5 {
                let factor = profile * 2.0 * (1.0 - 1.0 / libm::sqrt(3.0));
                add3(c_base, scale3(sub3(po, c_base), factor))
            } else {
                let u = (profile - 0.5) * 2.0;
                let base_factor = 1.0 - 1.0 / libm::sqrt(3.0);
                add3(
                    c_base,
                    scale3(sub3(po, c_base), base_factor + u * (1.0 - base_factor)),
                )
            };
            let cv = mesh
                .add_vertex(center_pos)
                .map_err(|e| mesh_err("/select", e))?;
            copy_vertex_attrs(mesh, cv, patch.orig_v).map_err(|e| mesh_err("/select", e))?;
            let m = ring.len();
            for i in 0..m {
                let j = (i + 1) % m;
                let nf = mesh
                    .add_face(&[ring[i], ring[j], cv])
                    .map_err(|e| mesh_err("/select", e))?;
                for (name, val) in &patch.src_vals {
                    let _ = mesh.set_value(name, nf, val.clone());
                }
            }
        }
    }

    prune_orphaned_elements(mesh, &old_edges, &touched_verts);

    Ok(warning)
}
