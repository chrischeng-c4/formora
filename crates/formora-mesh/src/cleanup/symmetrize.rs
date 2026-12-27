//! `mesh.symmetrize`: mirror one half of a mesh across `x=0`, `y=0`, or `z=0`.
use super::{
    DEFAULT_TOLERANCE, MeshCounts, ensure_layer, get_attr, invalid_param, lerp_attr, load_topology,
    mesh_err, store_topology,
};
use formora_core::mesh::topology::{Domain, Layer, Mesh, Value as Attr, Vertex};
use formora_core::operation::{EditContext, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Object-space symmetry plane axis (`axis = 0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    fn index(self) -> usize {
        match self {
            Self::X => 0,
            Self::Y => 1,
            Self::Z => 2,
        }
    }
}

/// Which half of the symmetry plane to keep and mirror.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeepSide {
    Positive,
    Negative,
}

impl KeepSide {
    fn sign(self) -> f64 {
        match self {
            Self::Positive => 1.0,
            Self::Negative => -1.0,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SymmetrizeInput {
    /// Mesh asset ID.
    pub mesh: String,
    /// Object-space plane axis (`x`, `y`, or `z`, plane coordinate = 0).
    pub axis: Axis,
    /// Which side to keep and mirror across the plane (`positive` or `negative`).
    pub keep: KeepSide,
    /// Seam weld tolerance in metres (default 0.0001).
    pub tolerance: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct SymmetrizeResult {
    pub mesh: String,
    pub asset: String,
    pub welded_seam_vertices: usize,
    pub clipped_faces: usize,
    pub vertices: usize,
    pub edges: usize,
    pub faces: usize,
    pub corners: usize,
    pub euler_characteristic: i64,
}

#[derive(Clone)]
struct PolyVert {
    pos: [f64; 3],
    on_seam: bool,
    orig: Option<Vertex>,
    corner_attrs: Vec<(String, Attr)>,
}

fn norm_zero(x: f64) -> f64 {
    if x == 0.0 { 0.0 } else { x }
}

fn clip_polygon_halfspace(
    input: Vec<PolyVert>,
    axis: usize,
    sign: f64,
    tol: f64,
) -> (Vec<PolyVert>, bool) {
    if input.is_empty() {
        return (Vec::new(), false);
    }
    let signed_dist = |p: [f64; 3]| {
        let d = sign * p[axis];
        if d.abs() <= tol { 0.0 } else { d }
    };
    let mut clipped = false;
    let mut out = Vec::with_capacity(input.len() + 1);
    let n = input.len();
    for i in 0..n {
        let a = &input[i];
        let b = &input[(i + 1) % n];
        let da = signed_dist(a.pos);
        let db = signed_dist(b.pos);
        let a_in = da >= 0.0;
        let b_in = db >= 0.0;

        if a_in {
            let mut v = a.clone();
            if da == 0.0 {
                v.pos[axis] = 0.0;
                v.on_seam = true;
            }
            out.push(v);
        } else {
            clipped = true;
        }

        if a_in != b_in {
            clipped = true;
            // Canonicalize edge endpoint order so adjacent faces produce bit-identical seam points.
            let pos_key = |p: [f64; 3]| {
                (
                    norm_zero(p[0]).to_bits(),
                    norm_zero(p[1]).to_bits(),
                    norm_zero(p[2]).to_bits(),
                )
            };
            let (p0, p1, attr0, attr1) = if pos_key(a.pos) <= pos_key(b.pos) {
                (a.pos, b.pos, &a.corner_attrs, &b.corner_attrs)
            } else {
                (b.pos, a.pos, &b.corner_attrs, &a.corner_attrs)
            };
            let d0 = sign * p0[axis];
            let d1 = sign * p1[axis];
            let denom = d0 - d1;
            let t = if denom.abs() > 1e-30 {
                (d0 / denom).clamp(0.0, 1.0)
            } else {
                0.5
            };
            let s = 1.0 - t;
            let mut pos = [
                p0[0] * s + p1[0] * t,
                p0[1] * s + p1[1] * t,
                p0[2] * s + p1[2] * t,
            ];
            pos[axis] = 0.0;
            let corner_attrs = attr0
                .iter()
                .zip(attr1.iter())
                .map(|((name, va), (_, vb))| (name.clone(), lerp_attr(va, vb, t)))
                .collect();
            out.push(PolyVert {
                pos,
                on_seam: true,
                orig: None,
                corner_attrs,
            });
        }
    }
    (out, clipped)
}

pub(crate) fn symmetrize_op(
    cx: &mut EditContext,
    input: SymmetrizeInput,
) -> Result<SymmetrizeResult> {
    let tol = input.tolerance.unwrap_or(DEFAULT_TOLERANCE);
    if !tol.is_finite() || tol < 0.0 {
        return Err(invalid_param(
            "/tolerance",
            "tolerance must be finite and >= 0",
        ));
    }
    let axis = input.axis.index();
    let sign = input.keep.sign();

    let (src, rest) = load_topology(cx.scene(), &input.mesh)?;
    let layers: Vec<Layer> = src.layers();
    let corner_layers: Vec<&Layer> = layers
        .iter()
        .filter(|l| l.domain == Domain::Corner)
        .collect();
    let face_layers: Vec<&Layer> = layers.iter().filter(|l| l.domain == Domain::Face).collect();
    let vert_layers: Vec<&Layer> = layers
        .iter()
        .filter(|l| l.domain == Domain::Vertex)
        .collect();

    let mut dst = Mesh::default();
    for layer in &layers {
        if matches!(layer.domain, Domain::Vertex | Domain::Face | Domain::Corner) {
            ensure_layer(&mut dst, &layer.name, layer.domain, layer.kind)?;
        }
    }

    // Track kept original vertices and seam vertices (shared between kept & mirrored halves).
    let mut kept_vert_map: BTreeMap<Vertex, Vertex> = BTreeMap::new();
    let mut mirror_vert_map: BTreeMap<Vertex, Vertex> = BTreeMap::new();
    let mut seam_vert_map: BTreeMap<(u64, u64, u64), Vertex> = BTreeMap::new();
    let mut seam_positions: Vec<([f64; 3], Vertex)> = Vec::new();
    let mut welded_seam_vertices = 0usize;
    let mut clipped_faces = 0usize;

    let quantize_seam = |p: [f64; 3]| -> (u64, u64, u64) {
        let key = |x: f64| {
            let v = norm_zero(x);
            v.to_bits()
        };
        (key(p[0]), key(p[1]), key(p[2]))
    };
    let tol_sq = tol * tol;
    let find_existing_seam = |seam_map: &BTreeMap<(u64, u64, u64), Vertex>,
                              seam_pos: &[([f64; 3], Vertex)],
                              pos: [f64; 3]|
     -> Option<Vertex> {
        let sk = quantize_seam(pos);
        if let Some(&v) = seam_map.get(&sk) {
            return Some(v);
        }
        if tol > 0.0 {
            for &(sp, sv) in seam_pos {
                let dx = sp[0] - pos[0];
                let dy = sp[1] - pos[1];
                let dz = sp[2] - pos[2];
                if dx * dx + dy * dy + dz * dz <= tol_sq {
                    return Some(sv);
                }
            }
        }
        None
    };

    let mut get_or_add_kept = |dst: &mut Mesh, pv: &PolyVert| -> Result<Vertex> {
        if let Some(orig) = pv.orig {
            if let Some(&v) = kept_vert_map.get(&orig) {
                return Ok(v);
            }
            let pos = if pv.on_seam {
                let mut p = pv.pos;
                p[axis] = 0.0;
                p
            } else {
                pv.pos
            };
            if pv.on_seam {
                if let Some(existing) = find_existing_seam(&seam_vert_map, &seam_positions, pos) {
                    kept_vert_map.insert(orig, existing);
                    welded_seam_vertices += 1;
                    return Ok(existing);
                }
                let nv = dst.add_vertex(pos).map_err(|e| mesh_err("/mesh", e))?;
                for l in &vert_layers {
                    if let Some(val) = get_attr(&src, &l.name, orig) {
                        dst.set_value(&l.name, nv, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
                seam_vert_map.insert(quantize_seam(pos), nv);
                seam_positions.push((pos, nv));
                kept_vert_map.insert(orig, nv);
                return Ok(nv);
            }
            let nv = dst.add_vertex(pos).map_err(|e| mesh_err("/mesh", e))?;
            for l in &vert_layers {
                if let Some(val) = get_attr(&src, &l.name, orig) {
                    dst.set_value(&l.name, nv, val)
                        .map_err(|e| mesh_err("/mesh", e))?;
                }
            }
            kept_vert_map.insert(orig, nv);
            return Ok(nv);
        }
        // New vertex created by clipping onto the symmetry plane.
        let mut pos = pv.pos;
        pos[axis] = 0.0;
        if let Some(existing) = find_existing_seam(&seam_vert_map, &seam_positions, pos) {
            welded_seam_vertices += 1;
            return Ok(existing);
        }
        let nv = dst.add_vertex(pos).map_err(|e| mesh_err("/mesh", e))?;
        seam_vert_map.insert(quantize_seam(pos), nv);
        seam_positions.push((pos, nv));
        Ok(nv)
    };

    struct KeptPoly {
        verts: Vec<Vertex>,
        pvs: Vec<PolyVert>,
        face_attrs: Vec<(String, Attr)>,
    }

    // Pass 1: clip faces and record kept polygons.
    let mut kept_polys: Vec<KeptPoly> = Vec::new();
    for f in src.faces() {
        let mut poly: Vec<PolyVert> = Vec::new();
        for c in src.face_corners(f) {
            let v = src.corner_vertex(c);
            let mut pos = src.position(v);
            let on_seam = pos[axis].abs() <= tol;
            if on_seam {
                pos[axis] = 0.0;
            }
            let corner_attrs = corner_layers
                .iter()
                .filter_map(|l| get_attr(&src, &l.name, c).map(|val| (l.name.clone(), val)))
                .collect();
            poly.push(PolyVert {
                pos,
                on_seam,
                orig: Some(v),
                corner_attrs,
            });
        }
        let (clipped_poly, was_clipped) = clip_polygon_halfspace(poly, axis, sign, tol);
        // Drop faces that lie entirely on the symmetry plane (e.g. a closed half-mesh cap)
        // so mirroring does not leave an internal non-manifold wall.
        if !clipped_poly.is_empty() && clipped_poly.iter().all(|pv| pv.on_seam) {
            continue;
        }
        if was_clipped && clipped_poly.len() >= 3 {
            clipped_faces += 1;
        }
        // Deduplicate consecutive identical seam vertices that may occur on tangent clips.
        let mut kept_verts: Vec<Vertex> = Vec::with_capacity(clipped_poly.len());
        let mut kept_pvs: Vec<PolyVert> = Vec::with_capacity(clipped_poly.len());
        for pv in clipped_poly {
            let nv = get_or_add_kept(&mut dst, &pv)?;
            if kept_verts.last() != Some(&nv) {
                kept_verts.push(nv);
                kept_pvs.push(pv);
            }
        }
        if kept_verts.len() >= 2 && kept_verts.first() == kept_verts.last() {
            kept_verts.pop();
            kept_pvs.pop();
        }
        if kept_verts.len() < 3 {
            continue;
        }
        let f_attrs: Vec<(String, Attr)> = face_layers
            .iter()
            .filter_map(|l| get_attr(&src, &l.name, f).map(|val| (l.name.clone(), val)))
            .collect();
        kept_polys.push(KeptPoly {
            verts: kept_verts,
            pvs: kept_pvs,
            face_attrs: f_attrs,
        });
    }

    // Build a lookup from kept vertex -> seam flag.
    let seam_set: std::collections::BTreeSet<Vertex> = seam_vert_map.values().copied().collect();

    // Pass 2: add kept faces and their mirrored counterparts (with reversed winding).
    for poly in kept_polys {
        let KeptPoly {
            verts: kept_verts,
            pvs: kept_pvs,
            face_attrs: f_attrs,
        } = poly;
        let nf = dst
            .add_face(&kept_verts)
            .map_err(|e| mesh_err("/mesh", e))?;
        for (name, val) in &f_attrs {
            dst.set_value(name, nf, val.clone())
                .map_err(|e| mesh_err("/mesh", e))?;
        }
        let new_corners: Vec<_> = dst.face_corners(nf).collect();
        for (c, pv) in new_corners.into_iter().zip(&kept_pvs) {
            for (name, val) in &pv.corner_attrs {
                dst.set_value(name, c, val.clone())
                    .map_err(|e| mesh_err("/mesh", e))?;
            }
        }

        // Mirrored face: seam vertices stay shared, off-plane vertices get exact negated mirror.
        let mut m_verts: Vec<Vertex> = Vec::with_capacity(kept_verts.len());
        let mut m_pvs: Vec<&PolyVert> = Vec::with_capacity(kept_verts.len());
        for (&kv, pv) in kept_verts.iter().zip(&kept_pvs).rev() {
            let mv = if seam_set.contains(&kv) {
                kv
            } else if let Some(&existing) = mirror_vert_map.get(&kv) {
                existing
            } else {
                let mut mp = dst.position(kv);
                mp[axis] = norm_zero(-mp[axis]);
                let nv = dst.add_vertex(mp).map_err(|e| mesh_err("/mesh", e))?;
                for l in &vert_layers {
                    if let Ok(val) = dst.value(&l.name, kv) {
                        dst.set_value(&l.name, nv, val)
                            .map_err(|e| mesh_err("/mesh", e))?;
                    }
                }
                mirror_vert_map.insert(kv, nv);
                nv
            };
            m_verts.push(mv);
            m_pvs.push(pv);
        }
        let mf = dst.add_face(&m_verts).map_err(|e| mesh_err("/mesh", e))?;
        for (name, val) in &f_attrs {
            dst.set_value(name, mf, val.clone())
                .map_err(|e| mesh_err("/mesh", e))?;
        }
        let m_corners: Vec<_> = dst.face_corners(mf).collect();
        for (c, pv) in m_corners.into_iter().zip(m_pvs) {
            for (name, val) in &pv.corner_attrs {
                dst.set_value(name, c, val.clone())
                    .map_err(|e| mesh_err("/mesh", e))?;
            }
        }
    }

    let counts = MeshCounts::of(&dst);
    let asset = store_topology(cx, &input.mesh, dst, rest);
    Ok(SymmetrizeResult {
        mesh: input.mesh,
        asset,
        welded_seam_vertices,
        clipped_faces,
        vertices: counts.vertices,
        edges: counts.edges,
        faces: counts.faces,
        corners: counts.corners,
        euler_characteristic: counts.euler_characteristic,
    })
}
