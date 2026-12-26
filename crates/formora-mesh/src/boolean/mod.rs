//! Exact deterministic CSG boolean operations (`mesh.boolean`, `mesh.self_union`).
//! See `docs/mesh-boolean.md`.

pub mod arrangement;
pub mod classify;
pub mod predicates;

use crate::check::{FindingKind, validate as validate_mesh};
use crate::triangulate;
#[cfg(test)]
use arrangement::MAX_INPUT_FACES;
use arrangement::{VertexPool, build_arrangement, collect_input_tris, validate_input_mesh};
use classify::{BooleanOp, EmittedTri, classify, collect_merged_layers, transfer_attributes};
use formora_core::error::{Code, Error};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{Domain, Mesh};
use formora_core::operation::{
    EditContext, Operation, RegistrationError, Registry, Result, Warning,
};
use formora_core::scene::{EntityKind, Geometry, Scene, unknown_mesh};
use formora_core::transforms::world_matrices_validated;
use glam::{DMat3, DMat4, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// CSG boolean mode between target (`mesh`) and tool (`tool`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Union,
    Difference,
    Intersect,
}

impl From<Mode> for BooleanOp {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::Union => Self::Union,
            Mode::Difference => Self::Difference,
            Mode::Intersect => Self::Intersect,
        }
    }
}

/// Output of a boolean or self-union evaluation.
#[derive(Debug, Clone)]
pub struct BooleanOutput {
    pub mesh: Mesh,
    pub volume: f64,
    pub euler_characteristic: i64,
    pub non_manifold_edges: usize,
    pub non_manifold_vertices: usize,
    pub is_empty: bool,
}

/// Runs a boolean operation on two closed, orientable meshes in the same coordinate space.
pub fn boolean(target: &Mesh, tool: &Mesh, mode: Mode) -> Result<BooleanOutput> {
    boolean_with_transforms(target, tool, mode, None)
}

/// Runs a boolean operation, optionally transforming `tool` into `target`'s local space.
pub fn boolean_with_transforms(
    target: &Mesh,
    tool: &Mesh,
    mode: Mode,
    tool_to_target: Option<DMat4>,
) -> Result<BooleanOutput> {
    validate_input_mesh(target, "/mesh")?;
    validate_input_mesh(tool, "/tool")?;

    let mut pool = VertexPool::default();
    let mut input_tris = Vec::new();
    collect_input_tris(target, 0, None, &mut pool, &mut input_tris)?;
    collect_input_tris(tool, 1, tool_to_target, &mut pool, &mut input_tris)?;

    let arr = build_arrangement(pool, input_tris, false);
    let emitted = classify(&arr, mode.into());
    build_output_mesh(target, Some(tool), &arr, emitted)
}

/// Resolves self-intersections of a single closed, orientable mesh.
pub fn self_union(mesh: &Mesh) -> Result<BooleanOutput> {
    validate_input_mesh(mesh, "/mesh")?;

    let mut pool = VertexPool::default();
    let mut input_tris = Vec::new();
    collect_input_tris(mesh, 0, None, &mut pool, &mut input_tris)?;

    let arr = build_arrangement(pool, input_tris, true);
    let emitted = classify(&arr, BooleanOp::SelfUnion);
    build_output_mesh(mesh, None, &arr, emitted)
}

fn build_output_mesh(
    target: &Mesh,
    tool: Option<&Mesh>,
    arr: &arrangement::Arrangement,
    mut emitted: Vec<EmittedTri>,
) -> Result<BooleanOutput> {
    if emitted.is_empty() {
        let mut empty = Mesh::from_faces::<[u32; 3]>(&[], &[])
            .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
        let layers = collect_merged_layers(target, tool);
        for layer in layers {
            let _ = empty.add_layer(&layer.name, layer.domain, layer.kind);
        }
        return Ok(BooleanOutput {
            mesh: empty,
            volume: 0.0,
            euler_characteristic: 0,
            non_manifold_edges: 0,
            non_manifold_vertices: 0,
            is_empty: true,
        });
    }

    // Collect referenced vertex IDs and sort canonically by exact 3D coordinate.
    let mut used_vids: Vec<u32> = emitted
        .iter()
        .flat_map(|e| e.verts.iter().copied())
        .collect();
    used_vids.sort_unstable();
    used_vids.dedup();
    used_vids.sort_by(|&a, &b| arr.pool.exact[a as usize].cmp(&arr.pool.exact[b as usize]));

    let mut vid_remap: BTreeMap<u32, u32> = BTreeMap::new();
    let mut positions: Vec<[f64; 3]> = Vec::with_capacity(used_vids.len());
    for (new_idx, &old_vid) in used_vids.iter().enumerate() {
        vid_remap.insert(old_vid, new_idx as u32);
        positions.push(arr.pool.pos_f64[old_vid as usize]);
    }

    // Sort emitted faces canonically by (plane, remapped vertex tuple).
    emitted.sort_by(|a, b| {
        let av = a.verts.map(|v| vid_remap[&v]);
        let bv = b.verts.map(|v| vid_remap[&v]);
        a.plane.cmp(&b.plane).then_with(|| av.cmp(&bv))
    });

    // Weld vertices separated only by f64 ULP noise across chained booleans / matrix multiplies,
    // dropping collapsed sliver faces and cancelling opposite-winding duplicate triples.
    let (positions, welded) = weld_ulp_vertices(positions, emitted, &vid_remap);
    if welded.is_empty() {
        let mut empty = Mesh::from_faces::<[u32; 3]>(&[], &[])
            .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
        let layers = collect_merged_layers(target, tool);
        for layer in layers {
            let _ = empty.add_layer(&layer.name, layer.domain, layer.kind);
        }
        return Ok(BooleanOutput {
            mesh: empty,
            volume: 0.0,
            euler_characteristic: 0,
            non_manifold_edges: 0,
            non_manifold_vertices: 0,
            is_empty: true,
        });
    }

    let faces: Vec<[u32; 3]> = welded.iter().map(|(_, fv)| *fv).collect();

    let mut out_mesh = Mesh::from_faces(&positions, &faces)
        .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;

    // Create merged face/corner attribute layers and transfer values.
    let layers = collect_merged_layers(target, tool);
    for layer in &layers {
        let _ = out_mesh.add_layer(&layer.name, layer.domain, layer.kind);
    }
    let out_faces: Vec<_> = out_mesh.faces().collect();
    for (fi, (e, _)) in welded.iter().enumerate() {
        let f = out_faces[fi];
        let cs_vec: Vec<_> = out_mesh.face_corners(f).collect();
        let cs = [cs_vec[0], cs_vec[1], cs_vec[2]];
        let src_tri = &arr.input_tris[e.source_tri];
        let source_mesh = if src_tri.operand == 0 {
            target
        } else {
            tool.expect("operand 1 requires tool mesh")
        };
        transfer_attributes(&mut out_mesh, f, &cs, e, arr, source_mesh, &layers);
    }

    let volume = signed_volume(&out_mesh).abs();
    let v_count = out_mesh.count(Domain::Vertex) as i64;
    let e_count = out_mesh.count(Domain::Edge) as i64;
    let f_count = out_mesh.count(Domain::Face) as i64;
    let euler_characteristic = v_count - e_count + f_count;

    let report = validate_mesh(&out_mesh, out_mesh.count(Domain::Edge).max(16));
    let mut non_manifold_edges = 0usize;
    let mut non_manifold_vertices = 0usize;
    for finding in report.findings {
        match finding.kind {
            FindingKind::NonManifoldEdge => non_manifold_edges += 1,
            FindingKind::NonManifoldVertex => non_manifold_vertices += 1,
            _ => {}
        }
    }

    Ok(BooleanOutput {
        mesh: out_mesh,
        volume,
        euler_characteristic,
        non_manifold_edges,
        non_manifold_vertices,
        is_empty: false,
    })
}

fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn canonical_tri_key(v: [u32; 3]) -> ([u32; 3], bool) {
    let mut sorted = v;
    sorted.sort_unstable();
    let inversions = u8::from(v[0] > v[1]) + u8::from(v[1] > v[2]) + u8::from(v[0] > v[2]);
    (sorted, inversions % 2 == 0)
}

type WeldedTri = (EmittedTri, [u32; 3]);
type WeldedMesh = (Vec<[f64; 3]>, Vec<WeldedTri>);

/// Welds vertices within `max_coord.max(1.0) * 1e-12` m using a deterministic X-sorted sweep
/// and union-find (keeping the smallest canonical vertex index per cluster), drops collapsed
/// sliver faces, cancels opposite-winding duplicate triples, and compacts unused vertices.
fn weld_ulp_vertices(
    positions: Vec<[f64; 3]>,
    emitted: Vec<EmittedTri>,
    vid_remap: &BTreeMap<u32, u32>,
) -> WeldedMesh {
    let n = positions.len();
    if n == 0 || emitted.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let mut max_coord = 1.0f64;
    for p in &positions {
        for &c in p {
            max_coord = max_coord.max(c.abs());
        }
    }
    let tol = max_coord * 1e-12;
    let tol_sq = tol * tol;

    let mut x_order: Vec<usize> = (0..n).collect();
    x_order.sort_by(|&a, &b| {
        positions[a][0]
            .total_cmp(&positions[b][0])
            .then_with(|| a.cmp(&b))
    });

    let mut parent: Vec<usize> = (0..n).collect();
    for a in 0..n {
        let ia = x_order[a];
        let pa = positions[ia];
        for &ib in &x_order[(a + 1)..] {
            let pb = positions[ib];
            let dx = pb[0] - pa[0];
            if dx > tol {
                break;
            }
            let dy = pb[1] - pa[1];
            if dy.abs() > tol {
                continue;
            }
            let dz = pb[2] - pa[2];
            if dz.abs() > tol {
                continue;
            }
            if dx * dx + dy * dy + dz * dz <= tol_sq {
                let ra = uf_find(&mut parent, ia);
                let rb = uf_find(&mut parent, ib);
                if ra != rb {
                    parent[ra.max(rb)] = ra.min(rb);
                }
            }
        }
    }
    let roots: Vec<u32> = (0..n).map(|i| uf_find(&mut parent, i) as u32).collect();

    // Remap triangles, drop collapsed slivers, and group by sorted vertex triple.
    let mut groups: BTreeMap<[u32; 3], (Vec<WeldedTri>, Vec<WeldedTri>)> = BTreeMap::new();
    for e in emitted {
        let fv = e.verts.map(|v| roots[vid_remap[&v] as usize]);
        if fv[0] == fv[1] || fv[1] == fv[2] || fv[2] == fv[0] {
            continue;
        }
        let (key, even) = canonical_tri_key(fv);
        let entry = groups.entry(key).or_default();
        if even {
            entry.0.push((e, fv));
        } else {
            entry.1.push((e, fv));
        }
    }

    let mut surviving: Vec<(EmittedTri, [u32; 3])> = Vec::new();
    for (_, (pos, neg)) in groups {
        match pos.len().cmp(&neg.len()) {
            std::cmp::Ordering::Greater => {
                if let Some(item) = pos.into_iter().next() {
                    surviving.push(item);
                }
            }
            std::cmp::Ordering::Less => {
                if let Some(item) = neg.into_iter().next() {
                    surviving.push(item);
                }
            }
            std::cmp::Ordering::Equal => {}
        }
    }

    if surviving.is_empty() {
        return (Vec::new(), Vec::new());
    }

    // Remove collinear zero-area faces created when ULP welding moves a vertex onto an edge:
    // split the adjacent face sharing the longest edge at the middle vertex, keeping manifoldness.
    collapse_collinear_zero_area_faces(&positions, &mut surviving, tol);

    if surviving.is_empty() {
        return (Vec::new(), Vec::new());
    }

    // Compact referenced vertices in canonical order and re-sort surviving faces.
    let mut used: Vec<u32> = surviving
        .iter()
        .flat_map(|(_, fv)| fv.iter().copied())
        .collect();
    used.sort_unstable();
    used.dedup();

    let mut compact_map: BTreeMap<u32, u32> = BTreeMap::new();
    let mut out_positions = Vec::with_capacity(used.len());
    for (new_idx, old_idx) in used.into_iter().enumerate() {
        compact_map.insert(old_idx, new_idx as u32);
        out_positions.push(positions[old_idx as usize]);
    }

    let mut out_faces: Vec<(EmittedTri, [u32; 3])> = surviving
        .into_iter()
        .map(|(e, fv)| (e, fv.map(|v| compact_map[&v])))
        .collect();
    out_faces.sort_by(|a, b| a.0.plane.cmp(&b.0.plane).then_with(|| a.1.cmp(&b.1)));

    (out_positions, out_faces)
}

fn dist_sq_f64(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let dz = b[2] - a[2];
    dx * dx + dy * dy + dz * dz
}

fn is_collinear_zero_area(a: [f64; 3], b: [f64; 3], c: [f64; 3], tol: f64) -> bool {
    let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let cross = [
        ab[1] * ac[2] - ab[2] * ac[1],
        ab[2] * ac[0] - ab[0] * ac[2],
        ab[0] * ac[1] - ab[1] * ac[0],
    ];
    let area2_sq = cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2];
    let max_edge_sq = dist_sq_f64(a, b)
        .max(dist_sq_f64(b, c))
        .max(dist_sq_f64(c, a));
    if max_edge_sq == 0.0 {
        return true;
    }
    // Check perpendicular height <= tol (area2^2 / max_edge^2 <= tol^2).
    // This catches triangles reported as ZeroAreaFace by triangulation (cross == 0).
    let perp_sq = area2_sq / max_edge_sq;
    perp_sq <= tol * tol
}

/// For any zero-area collinear triangle `(u, mid, w)` whose longest edge is `(w, u)`,
/// finds the opposite face sharing directed edge `(u, w)` (if unique), splits it into
/// `(u, mid, d)` and `(mid, w, d)`, and drops the zero-area triangle.
fn collapse_collinear_zero_area_faces(
    positions: &[[f64; 3]],
    surviving: &mut Vec<WeldedTri>,
    tol: f64,
) {
    let max_iters = surviving.len().saturating_mul(2).max(16);
    for _ in 0..max_iters {
        let mut found: Option<(usize, u32, u32, u32)> = None;
        for (idx, &(_, fv)) in surviving.iter().enumerate() {
            let [a, b, c] = fv;
            if is_collinear_zero_area(
                positions[a as usize],
                positions[b as usize],
                positions[c as usize],
                tol,
            ) {
                // Find longest edge so the third vertex lies between its endpoints.
                let dab = dist_sq_f64(positions[a as usize], positions[b as usize]);
                let dbc = dist_sq_f64(positions[b as usize], positions[c as usize]);
                let dca = dist_sq_f64(positions[c as usize], positions[a as usize]);
                // Keep directed winding of the longest edge as (w, u) with opposite vertex mid:
                // face is cyclic (w, u, mid).
                let (w, u, mid) = if dab >= dbc && dab >= dca {
                    (a, b, c)
                } else if dbc >= dca {
                    (b, c, a)
                } else {
                    (c, a, b)
                };
                found = Some((idx, w, u, mid));
                break;
            }
        }
        let Some((sliver_idx, w, u, mid)) = found else {
            break;
        };

        // Find unique neighbor sharing opposite directed edge (u, w).
        let mut opp: Option<(usize, u32)> = None;
        let mut opp_count = 0usize;
        for (j, &(_, fv)) in surviving.iter().enumerate() {
            if j == sliver_idx {
                continue;
            }
            for k in 0..3 {
                if fv[k] == u && fv[(k + 1) % 3] == w {
                    opp = Some((j, fv[(k + 2) % 3]));
                    opp_count += 1;
                }
            }
        }

        if opp_count == 1 {
            let (opp_idx, d) = opp.expect("opp_count == 1");
            if d == mid || d == u || d == w {
                break;
            }
            let opp_meta = surviving[opp_idx].0.clone();
            // Replace opp = (u, w, d) with (u, mid, d) and (mid, w, d), and drop sliver.
            surviving[opp_idx] = (opp_meta.clone(), [u, mid, d]);
            surviving.push((opp_meta, [mid, w, d]));
            surviving.swap_remove(sliver_idx);
        } else {
            // Cannot split uniquely without breaking manifoldness; stop cleanly.
            break;
        }
    }
}

fn signed_volume(mesh: &Mesh) -> f64 {
    let tri = triangulate(mesh);
    let mut sum = 0.0;
    for [c0, c1, c2] in tri.triangles {
        let a = DVec3::from_array(mesh.position(mesh.corner_vertex(c0)));
        let b = DVec3::from_array(mesh.position(mesh.corner_vertex(c1)));
        let c = DVec3::from_array(mesh.position(mesh.corner_vertex(c2)));
        sum += a.dot(b.cross(c)) / 6.0;
    }
    sum
}

/// Finds the world transform for a mesh asset:
/// prefers entity whose ID matches `mesh_id`, otherwise the first entity in sorted ID order
/// referencing `mesh_id`, or `DMat4::IDENTITY` if none exist.
fn operand_world_matrix(scene: &Scene, world: &BTreeMap<String, DMat4>, mesh_id: &str) -> DMat4 {
    if let Some(m) = world.get(mesh_id) {
        if matches!(
            scene.entities.get(mesh_id).map(|e| &e.content),
            Some(EntityKind::Mesh {
                geometry: Geometry::Asset { id },
                ..
            }) if id == mesh_id
        ) {
            return *m;
        }
    }
    for (eid, entity) in &scene.entities {
        if let EntityKind::Mesh {
            geometry: Geometry::Asset { id },
            ..
        } = &entity.content
        {
            if id == mesh_id {
                if let Some(m) = world.get(eid) {
                    return *m;
                }
            }
        }
    }
    DMat4::IDENTITY
}

fn is_invertible(m: DMat4) -> bool {
    if !m.is_finite() {
        return false;
    }
    let m3 = DMat3::from_cols(
        m.x_axis.truncate(),
        m.y_axis.truncate(),
        m.z_axis.truncate(),
    );
    m3.determinant().is_finite() && m3.determinant().abs() > 0.0
}

// ============================================================================
// Operation registration
// ============================================================================

/// Registers `mesh.boolean` and `mesh.self_union` in the operation registry.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube_a = || {
        (
            "mesh.primitive_cube",
            json!({"mesh": "seat", "size": [1.0, 1.0, 1.0], "translation": [0.0, 0.0, 0.0]}),
        )
    };
    let cube_b = || {
        (
            "mesh.primitive_cube",
            json!({"mesh": "hole", "size": [1.0, 1.0, 1.0], "translation": [0.5, 0.0, 0.0]}),
        )
    };
    for op in [
        Operation::edit(
            "mesh.boolean",
            "Compute union, difference, or intersect of two closed orientable meshes",
            boolean_op,
        )
        .example_after(
            [cube_a(), cube_b()],
            json!({"mesh": "seat", "tool": "hole", "mode": "difference"}),
        ),
        Operation::edit(
            "mesh.self_union",
            "Resolve self-intersections inside a single closed orientable mesh",
            self_union_op,
        )
        .example_after([cube_a()], json!({"mesh": "seat"})),
    ] {
        registry.add(op)?;
    }
    Ok(())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BooleanInput {
    /// Target mesh asset ID. Result overwrites this mesh in target local space.
    mesh: String,
    /// Tool mesh asset ID. Left unchanged.
    tool: String,
    /// Boolean operation mode: union, difference, or intersect.
    mode: Mode,
}

#[derive(Serialize, JsonSchema)]
struct BooleanResult {
    /// Target mesh asset ID.
    mesh: String,
    /// Tool mesh asset ID.
    tool: String,
    /// Boolean mode executed.
    mode: Mode,
    /// SHA-256 hex digest of the stored binary mesh asset.
    asset: String,
    /// Number of vertices in the result.
    vertices: usize,
    /// Number of edges in the result.
    edges: usize,
    /// Number of faces in the result.
    faces: usize,
    /// Number of corners in the result.
    corners: usize,
    /// Euler characteristic: vertices - edges + faces.
    euler_characteristic: i64,
    /// Absolute enclosed volume in cubic metres (0.0 when empty).
    volume: f64,
    /// Count of edges with more than two incident face sides.
    non_manifold_edges: usize,
    /// Count of vertices with disconnected incident face fans.
    non_manifold_vertices: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SelfUnionInput {
    /// Mesh asset ID to resolve self-intersections on.
    mesh: String,
}

#[derive(Serialize, JsonSchema)]
struct SelfUnionResult {
    /// Mesh asset ID.
    mesh: String,
    /// SHA-256 hex digest of the stored binary mesh asset.
    asset: String,
    /// Number of vertices in the result.
    vertices: usize,
    /// Number of edges in the result.
    edges: usize,
    /// Number of faces in the result.
    faces: usize,
    /// Number of corners in the result.
    corners: usize,
    /// Euler characteristic: vertices - edges + faces.
    euler_characteristic: i64,
    /// Absolute enclosed volume in cubic metres (0.0 when empty).
    volume: f64,
    /// Count of edges with more than two incident face sides.
    non_manifold_edges: usize,
    /// Count of vertices with disconnected incident face fans.
    non_manifold_vertices: usize,
}

fn emit_warnings(cx: &mut EditContext, mesh_id: &str, out: &BooleanOutput) {
    if out.is_empty {
        cx.warn(Warning {
            code: Code::MeshBooleanEmpty,
            message: format!("boolean result for mesh \"{mesh_id}\" is empty (0 faces)"),
            path: "/mesh".to_owned(),
        });
    } else if out.non_manifold_edges > 0 || out.non_manifold_vertices > 0 {
        cx.warn(Warning {
            code: Code::MeshNonManifold,
            message: format!(
                "boolean result for mesh \"{mesh_id}\" touches along {} non-manifold edge(s) and {} non-manifold vertex(es)",
                out.non_manifold_edges, out.non_manifold_vertices
            ),
            path: "/mesh".to_owned(),
        });
    }
}

fn boolean_op(cx: &mut EditContext, input: BooleanInput) -> Result<BooleanResult> {
    let scene = cx.scene();
    let target_handle = scene
        .mesh_assets
        .get(&input.mesh)
        .ok_or_else(|| unknown_mesh("/mesh", &input.mesh))?;
    let tool_handle = scene
        .mesh_assets
        .get(&input.tool)
        .ok_or_else(|| unknown_mesh("/tool", &input.tool))?;

    let (target_mesh, _) = target_handle.topology()?.clone();
    let (tool_mesh, _) = tool_handle.topology()?.clone();

    let world = world_matrices_validated(scene)
        .map_err(|e| Error::new(Code::MeshInvalidValue, "/mesh", e.0))?;
    let target_world = operand_world_matrix(scene, &world, &input.mesh);
    let tool_world = operand_world_matrix(scene, &world, &input.tool);
    if !is_invertible(target_world) {
        return Err(Error::new(
            Code::MeshInvalidValue,
            "/mesh",
            format!(
                "world transform of target \"{}\" is singular or non-finite",
                input.mesh
            ),
        )
        .hint("ensure target entity scale is nonzero and transform is finite"));
    }
    if !tool_world.is_finite() {
        return Err(Error::new(
            Code::MeshInvalidValue,
            "/tool",
            format!("world transform of tool \"{}\" is not finite", input.tool),
        ));
    }
    let tool_to_target = target_world.inverse() * tool_world;

    let out = boolean_with_transforms(&target_mesh, &tool_mesh, input.mode, Some(tool_to_target))?;
    emit_warnings(cx, &input.mesh, &out);

    let vertices = out.mesh.count(Domain::Vertex);
    let edges = out.mesh.count(Domain::Edge);
    let faces = out.mesh.count(Domain::Face);
    let corners = out.mesh.count(Domain::Corner);
    let handle = MeshHandle::from_topology(out.mesh, None);
    let asset = handle.id().to_string();
    if let Ok((topo, _)) = handle.topology() {
        cx.scene_mut().prune_mesh_selections(&input.mesh, topo);
    }
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);

    Ok(BooleanResult {
        mesh: input.mesh,
        tool: input.tool,
        mode: input.mode,
        asset,
        vertices,
        edges,
        faces,
        corners,
        euler_characteristic: out.euler_characteristic,
        volume: out.volume,
        non_manifold_edges: out.non_manifold_edges,
        non_manifold_vertices: out.non_manifold_vertices,
    })
}

fn self_union_op(cx: &mut EditContext, input: SelfUnionInput) -> Result<SelfUnionResult> {
    let scene = cx.scene();
    let mesh_handle = scene
        .mesh_assets
        .get(&input.mesh)
        .ok_or_else(|| unknown_mesh("/mesh", &input.mesh))?;
    let (mesh, _) = mesh_handle.topology()?.clone();

    let out = self_union(&mesh)?;
    emit_warnings(cx, &input.mesh, &out);

    let vertices = out.mesh.count(Domain::Vertex);
    let edges = out.mesh.count(Domain::Edge);
    let faces = out.mesh.count(Domain::Face);
    let corners = out.mesh.count(Domain::Corner);
    let handle = MeshHandle::from_topology(out.mesh, None);
    let asset = handle.id().to_string();
    if let Ok((topo, _)) = handle.topology() {
        cx.scene_mut().prune_mesh_selections(&input.mesh, topo);
    }
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);

    Ok(SelfUnionResult {
        mesh: input.mesh,
        asset,
        vertices,
        edges,
        faces,
        corners,
        euler_characteristic: out.euler_characteristic,
        volume: out.volume,
        non_manifold_edges: out.non_manifold_edges,
        non_manifold_vertices: out.non_manifold_vertices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_input_faces_constant_matches_spec() {
        assert_eq!(MAX_INPUT_FACES, 500_000);
    }
}
