//! Data-driven sculpting, dynamic topology, voxel remesh, masking, and multiresolution.
//! See `docs/sculpt.md`.
pub mod brushes;
pub mod dyntopo;
pub mod multires;
pub mod remesh;

use self::brushes::{
    Brush, StrokePoint, StrokeSpec, SymmetryAxis, apply_dab, apply_grab, distance, expand_dabs,
    falloff, mirrored_dabs, validate_stroke,
};
use crate::selection::{SelectorInput, resolve_selector};
use formora_core::error::{Code, Error};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{AttributeType, Domain, Mesh, Value as Attr};
use formora_core::operation::{
    EditContext, Operation, RegistrationError, Registry, Result, Warning,
};
use formora_core::scene::{SelectionDomain, unknown_mesh};
use formora_core::sculpt::{MAX_MULTIRES_LEVELS, SCULPT_MASK_LAYER};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;

/// Registers the five `sculpt.*` operations.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = json!({"mesh": "organic", "size": [1.0, 1.0, 1.0]});
    let plane = json!({"mesh": "organic", "size": [2.0, 2.0], "cuts": [4, 4]});
    for op in [
        Operation::edit(
            "sculpt.stroke",
            "Apply one or more data-driven sculpt strokes to a mesh",
            stroke_op,
        )
        .example_after(
            [("mesh.primitive_plane", plane.clone())],
            json!({
                "mesh": "organic",
                "strokes": [{
                    "brush": "draw",
                    "radius": 0.6,
                    "strength": 0.1,
                    "points": [{"position": [0.0, 0.0, 0.0], "pressure": 1.0}]
                }]
            }),
        ),
        Operation::edit(
            "sculpt.remesh",
            "Rebuild a mesh as a watertight manifold quad mesh via voxel remeshing",
            remesh_op,
        )
        .example_after(
            [("mesh.primitive_cube", cube.clone())],
            json!({"mesh": "organic", "voxel_size": 0.25}),
        ),
        Operation::edit(
            "sculpt.mask",
            "Set, clear, or invert the sculpt mask layer by selection or brush stroke",
            mask_op,
        )
        .example_after(
            [("mesh.primitive_plane", plane)],
            json!({
                "mesh": "organic",
                "mode": "set",
                "value": 1.0,
                "select": {"domain": "vertex", "where": {"sphere": {"center": [0.0, 0.0, 0.0], "radius": 0.6}}}
            }),
        ),
        Operation::edit(
            "sculpt.multires_subdivide",
            "Add one Catmull-Clark multiresolution subdivision level (max 6)",
            multires_subdivide_op,
        )
        .example_after(
            [("mesh.primitive_cube", cube.clone())],
            json!({"mesh": "organic"}),
        ),
        Operation::edit(
            "sculpt.multires_set_level",
            "Switch the active multiresolution subdivision level",
            multires_set_level_op,
        )
        .example_after(
            [
                ("mesh.primitive_cube", cube),
                ("sculpt.multires_subdivide", json!({"mesh": "organic"})),
            ],
            json!({"mesh": "organic", "level": 0}),
        ),
    ] {
        registry.add(op)?;
    }
    Ok(())
}

// ---- sculpt.stroke ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StrokeInput {
    /// Mesh asset ID to sculpt.
    mesh: String,
    /// Ordered list of sculpt strokes to apply.
    strokes: Vec<StrokeSpec>,
}

#[derive(Serialize, JsonSchema)]
struct StrokeResult {
    /// Mesh asset ID.
    mesh: String,
    /// SHA-256 hex digest of the updated binary mesh asset.
    asset: String,
    /// Number of strokes processed.
    strokes_applied: usize,
    /// Number of vertices whose coordinates changed.
    vertices_moved: usize,
    /// Whether dynamic topology altered edges or faces.
    topology_changed: bool,
    /// Vertex count after the call.
    vertices: usize,
    /// Face count after the call.
    faces: usize,
    /// Euler characteristic (`V - E + F`) after the call.
    euler_characteristic: i64,
}

fn stroke_op(cx: &mut EditContext, input: StrokeInput) -> Result<StrokeResult> {
    if input.strokes.is_empty() {
        return Err(Error::new(
            Code::SculptInvalidValue,
            "/strokes",
            "strokes must contain at least one stroke",
        ));
    }
    for (i, s) in input.strokes.iter().enumerate() {
        validate_stroke(s, &format!("/strokes/{i}"))?;
    }
    let has_dyntopo = input.strokes.iter().any(|s| s.dyntopo.is_some());
    let has_multires = cx.scene().multires.contains_key(&input.mesh);
    if has_dyntopo && has_multires {
        return Err(Error::new(
            Code::SculptMultiresConflict,
            "/strokes",
            "cannot use dyntopo on a mesh that has multiresolution levels",
        )
        .hint("remove multires or disable dyntopo"));
    }

    let handle = cx
        .scene()
        .mesh_assets
        .get(&input.mesh)
        .ok_or_else(|| unknown_mesh("/mesh", &input.mesh))?;
    let (mut mesh, rest) = handle.topology()?.clone();
    let before_positions: Vec<[u64; 3]> = if has_dyntopo {
        Vec::new()
    } else {
        mesh.vertices()
            .map(|v| {
                let p = mesh.position(v);
                [p[0].to_bits(), p[1].to_bits(), p[2].to_bits()]
            })
            .collect()
    };

    let mut moved_ids: BTreeSet<String> = BTreeSet::new();
    let mut topology_changed = false;

    for (i, spec) in input.strokes.iter().enumerate() {
        let path = format!("/strokes/{i}");
        if spec.brush == Brush::Grab {
            moved_ids.extend(apply_grab(
                &mut mesh,
                &spec.points,
                spec.radius,
                spec.strength,
                &spec.symmetry,
            )?);
            continue;
        }
        let dabs = expand_dabs(&spec.points, spec.radius, spec.spacing, &path)?;
        for dab in dabs {
            if let Some(dyn_spec) = spec.dyntopo {
                for (c, _) in mirrored_dabs(dab.position, &spec.symmetry) {
                    topology_changed |=
                        dyntopo::refine(&mut mesh, c, spec.radius, dyn_spec.detail_size)?;
                }
            }
            moved_ids.extend(apply_dab(
                &mut mesh,
                spec.brush,
                dab.position,
                spec.radius,
                spec.strength,
                dab.pressure,
                &spec.symmetry,
            )?);
            if let Some(dyn_spec) = spec.dyntopo {
                for (c, _) in mirrored_dabs(dab.position, &spec.symmetry) {
                    topology_changed |=
                        dyntopo::refine(&mut mesh, c, spec.radius, dyn_spec.detail_size)?;
                }
            }
        }
    }

    let any_moved = !moved_ids.is_empty();
    let vertices_moved = if has_dyntopo {
        moved_ids.len()
    } else {
        mesh.vertices()
            .zip(before_positions.iter())
            .filter(|&(v, prev)| {
                let p = mesh.position(v);
                p[0].to_bits() != prev[0] || p[1].to_bits() != prev[1] || p[2].to_bits() != prev[2]
            })
            .count()
    };

    if has_multires {
        let mut hierarchy = cx
            .scene()
            .multires
            .get(&input.mesh)
            .cloned()
            .expect("checked contains_key");
        multires::flush_active_level(&mut hierarchy, &mesh)?;
        cx.scene_mut()
            .multires
            .insert(input.mesh.clone(), hierarchy);
    }

    let vertices = mesh.count(Domain::Vertex);
    let edges = mesh.count(Domain::Edge);
    let faces = mesh.count(Domain::Face);
    let euler_characteristic = vertices as i64 - edges as i64 + faces as i64;
    let new_handle = MeshHandle::from_topology(mesh, rest);
    let asset = new_handle.id().to_string();
    if topology_changed {
        if let Ok((topo, _)) = new_handle.topology() {
            cx.scene_mut().prune_mesh_selections(&input.mesh, topo);
        }
    }
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), new_handle);

    if !any_moved && !topology_changed {
        cx.warn(Warning {
            code: Code::SculptNoEffect,
            message: "stroke did not affect any vertices".into(),
            path: "/strokes".into(),
        });
    }

    Ok(StrokeResult {
        mesh: input.mesh,
        asset,
        strokes_applied: input.strokes.len(),
        vertices_moved,
        topology_changed,
        vertices,
        faces,
        euler_characteristic,
    })
}

// ---- sculpt.remesh ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RemeshInput {
    /// Mesh asset ID to remesh.
    mesh: String,
    /// Voxel grid cell size in metres (finite, `> 0.0`).
    voxel_size: f64,
}

#[derive(Serialize, JsonSchema)]
struct RemeshResult {
    /// Mesh asset ID.
    mesh: String,
    /// SHA-256 hex digest of the remeshed binary mesh asset.
    asset: String,
    /// Output vertex count.
    vertices: usize,
    /// Output edge count.
    edges: usize,
    /// Output face count.
    faces: usize,
    /// Euler characteristic (`V - E + F`).
    euler_characteristic: i64,
}

fn remesh_op(cx: &mut EditContext, input: RemeshInput) -> Result<RemeshResult> {
    if cx.scene().multires.contains_key(&input.mesh) {
        return Err(Error::new(
            Code::SculptMultiresConflict,
            "/mesh",
            "cannot remesh a mesh that has multiresolution levels",
        ));
    }
    let handle = cx
        .scene()
        .mesh_assets
        .get(&input.mesh)
        .ok_or_else(|| unknown_mesh("/mesh", &input.mesh))?;
    let (mesh, _rest) = handle.topology()?;
    let remeshed = remesh::remesh(mesh, input.voxel_size)?;
    let vertices = remeshed.count(Domain::Vertex);
    let edges = remeshed.count(Domain::Edge);
    let faces = remeshed.count(Domain::Face);
    let euler_characteristic = vertices as i64 - edges as i64 + faces as i64;
    let new_handle = MeshHandle::from_topology(remeshed, None);
    let asset = new_handle.id().to_string();
    if let Ok((topo, _)) = new_handle.topology() {
        cx.scene_mut().prune_mesh_selections(&input.mesh, topo);
    }
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), new_handle);
    Ok(RemeshResult {
        mesh: input.mesh,
        asset,
        vertices,
        edges,
        faces,
        euler_characteristic,
    })
}

// ---- sculpt.mask ----

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum MaskMode {
    #[default]
    Set,
    Clear,
    Invert,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MaskStrokeSpec {
    /// Ordered object-space stroke samples (1 to 10,000 points).
    points: Vec<StrokePoint>,
    /// Brush radius in metres (finite, `> 0.0`).
    radius: f64,
    /// Mask strength in `[0.0, 1.0]`. Defaults to `1.0`.
    #[serde(default = "default_one")]
    strength: f64,
    /// Optional symmetry mirror axes (`x`, `y`, `z`).
    #[serde(default)]
    symmetry: Vec<SymmetryAxis>,
}

fn default_one() -> f64 {
    1.0
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MaskInput {
    /// Mesh asset ID.
    mesh: String,
    /// Mask operation mode: `set` (default), `clear`, or `invert`.
    #[serde(default)]
    mode: MaskMode,
    /// Mask value in `[0.0, 1.0]` for `set` mode (default `1.0`).
    #[serde(default)]
    value: Option<f64>,
    /// Optional selection specifying which elements to update.
    #[serde(default)]
    select: Option<SelectorInput>,
    /// Optional brush stroke to paint mask weights.
    #[serde(default)]
    stroke: Option<MaskStrokeSpec>,
}

#[derive(Serialize, JsonSchema)]
struct MaskResult {
    /// Mesh asset ID.
    mesh: String,
    /// SHA-256 hex digest of the updated binary mesh asset.
    asset: String,
    /// Number of vertices modified.
    vertices_affected: usize,
}

fn ensure_mask_layer(mesh: &mut Mesh) -> Result<()> {
    if let Some(existing) = mesh
        .layers()
        .into_iter()
        .find(|l| l.name == SCULPT_MASK_LAYER)
    {
        if existing.domain != Domain::Vertex || existing.kind != AttributeType::F64 {
            return Err(Error::new(
                Code::MeshAttributeMismatch,
                "/mesh",
                "existing sculpt_mask layer must be vertex f64",
            ));
        }
        return Ok(());
    }
    mesh.add_layer(SCULPT_MASK_LAYER, Domain::Vertex, AttributeType::F64)
        .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))
}

fn mask_op(cx: &mut EditContext, input: MaskInput) -> Result<MaskResult> {
    if input.select.is_some() && input.stroke.is_some() {
        return Err(Error::new(
            Code::SculptInvalidValue,
            "/select",
            "select and stroke cannot be specified together",
        ));
    }
    let val = input.value.unwrap_or(1.0);
    if !val.is_finite() || !(0.0..=1.0).contains(&val) {
        return Err(Error::new(
            Code::SculptInvalidValue,
            "/value",
            "mask value must be finite and in [0.0, 1.0]",
        ));
    }

    let handle = cx
        .scene()
        .mesh_assets
        .get(&input.mesh)
        .ok_or_else(|| unknown_mesh("/mesh", &input.mesh))?;
    let (mut mesh, rest) = handle.topology()?.clone();
    ensure_mask_layer(&mut mesh)?;

    let mut affected: BTreeSet<String> = BTreeSet::new();
    if let Some(stroke) = &input.stroke {
        if stroke.points.is_empty() {
            return Err(Error::new(
                Code::SculptInvalidValue,
                "/stroke/points",
                "mask stroke must contain at least one point",
            ));
        }
        if stroke.points.len() > brushes::MAX_STROKE_POINTS {
            return Err(Error::new(
                Code::SculptLimitExceeded,
                "/stroke/points",
                format!(
                    "mask stroke exceeds maximum {} points",
                    brushes::MAX_STROKE_POINTS
                ),
            ));
        }
        if !stroke.radius.is_finite() || stroke.radius <= 0.0 {
            return Err(Error::new(
                Code::SculptInvalidValue,
                "/stroke/radius",
                "mask brush radius must be finite and greater than 0",
            ));
        }
        if !stroke.strength.is_finite() || !(0.0..=1.0).contains(&stroke.strength) {
            return Err(Error::new(
                Code::SculptInvalidValue,
                "/stroke/strength",
                "mask brush strength must be finite and in [0.0, 1.0]",
            ));
        }
        let verts: Vec<_> = mesh.vertices().collect();
        for pt in &stroke.points {
            if !pt.position.iter().all(|c| c.is_finite())
                || !pt.pressure.is_finite()
                || !(0.0..=1.0).contains(&pt.pressure)
            {
                return Err(Error::new(
                    Code::SculptInvalidValue,
                    "/stroke/points",
                    "mask stroke point position must be finite and pressure in [0.0, 1.0]",
                ));
            }
            for (center, _) in mirrored_dabs(pt.position, &stroke.symmetry) {
                for &v in &verts {
                    let d = distance(mesh.position(v), center);
                    if d >= stroke.radius {
                        continue;
                    }
                    let w = falloff(d, stroke.radius) * stroke.strength * pt.pressure;
                    if w <= 0.0 {
                        continue;
                    }
                    let cur = match mesh.value(SCULPT_MASK_LAYER, v) {
                        Ok(Attr::F64(x)) if x.is_finite() => x.clamp(0.0, 1.0),
                        _ => 0.0,
                    };
                    let next = match input.mode {
                        MaskMode::Set => (cur + (val - cur) * w).clamp(0.0, 1.0),
                        MaskMode::Clear => (cur * (1.0 - w)).clamp(0.0, 1.0),
                        MaskMode::Invert => (cur + ((1.0 - cur) - cur) * w).clamp(0.0, 1.0),
                    };
                    if next.to_bits() != cur.to_bits() {
                        mesh.set_value(SCULPT_MASK_LAYER, v, Attr::F64(next))
                            .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
                        affected.insert(mesh.id(v));
                    }
                }
            }
        }
    } else {
        let target_verts: Vec<_> = if let Some(sel) = &input.select {
            let resolved = resolve_selector(cx.scene(), &input.mesh, &mesh, sel, None, "/select")?;
            let mut set = BTreeSet::new();
            match resolved.domain {
                SelectionDomain::Vertex => {
                    for id in resolved.ids {
                        if let Ok(v) = mesh.vertex(&id) {
                            set.insert(v);
                        }
                    }
                }
                SelectionDomain::Edge => {
                    for id in resolved.ids {
                        if let Ok(e) = mesh.edge(&id) {
                            let [a, b] = mesh.edge_vertices(e);
                            set.insert(a);
                            set.insert(b);
                        }
                    }
                }
                SelectionDomain::Face => {
                    for id in resolved.ids {
                        if let Ok(f) = mesh.face(&id) {
                            for c in mesh.face_corners(f) {
                                set.insert(mesh.corner_vertex(c));
                            }
                        }
                    }
                }
            }
            set.into_iter().collect()
        } else {
            mesh.vertices().collect()
        };
        for v in target_verts {
            let cur = match mesh.value(SCULPT_MASK_LAYER, v) {
                Ok(Attr::F64(x)) if x.is_finite() => x.clamp(0.0, 1.0),
                _ => 0.0,
            };
            let next = match input.mode {
                MaskMode::Set => val,
                MaskMode::Clear => 0.0,
                MaskMode::Invert => 1.0 - cur,
            };
            if next.to_bits() != cur.to_bits() {
                mesh.set_value(SCULPT_MASK_LAYER, v, Attr::F64(next))
                    .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
                affected.insert(mesh.id(v));
            }
        }
    }

    let new_handle = MeshHandle::from_topology(mesh, rest);
    let asset = new_handle.id().to_string();
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), new_handle);
    Ok(MaskResult {
        mesh: input.mesh,
        asset,
        vertices_affected: affected.len(),
    })
}

// ---- sculpt.multires_subdivide ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MultiresSubdivideInput {
    /// Mesh asset ID to subdivide.
    mesh: String,
}

#[derive(Serialize, JsonSchema)]
struct MultiresStateResult {
    /// Mesh asset ID.
    mesh: String,
    /// SHA-256 hex digest of the active mesh asset.
    asset: String,
    /// Currently active subdivision level (`0..=max_level`).
    active_level: u32,
    /// Highest subdivision level created (`1..=6`).
    max_level: u32,
    /// Vertex count of the active level.
    vertices: usize,
    /// Face count of the active level.
    faces: usize,
}

fn multires_subdivide_op(
    cx: &mut EditContext,
    input: MultiresSubdivideInput,
) -> Result<MultiresStateResult> {
    let handle = cx
        .scene()
        .mesh_assets
        .get(&input.mesh)
        .ok_or_else(|| unknown_mesh("/mesh", &input.mesh))?;
    let (active_mesh, _rest) = handle.topology()?;
    let active_mesh_clone = active_mesh.clone();

    let (hierarchy, next_mesh) =
        if let Some(mut existing) = cx.scene().multires.get(&input.mesh).cloned() {
            if existing.max_level >= MAX_MULTIRES_LEVELS {
                return Err(Error::new(
                    Code::SculptLimitExceeded,
                    "/mesh",
                    format!("multiresolution already at maximum {MAX_MULTIRES_LEVELS} levels"),
                ));
            }
            multires::flush_active_level(&mut existing, &active_mesh_clone)?;
            let (_smooth, top_mesh) = multires::reconstruct_level(&existing, existing.max_level)?;
            let subdivided = multires::catmull_clark_subdivide(&top_mesh)?;
            let new_level = existing.max_level + 1;
            let v_count = subdivided.count(Domain::Vertex) as u32;
            let disp = formora_core::sculpt::MultiresDispHandle::from_data(v_count, &[])?;
            existing.levels.push(formora_core::sculpt::MultiresLevel {
                level: new_level,
                vertex_count: v_count,
                displacements: disp,
            });
            existing.max_level = new_level;
            existing.active_level = new_level;
            (existing, subdivided)
        } else {
            multires::init_hierarchy(&active_mesh_clone)?
        };

    let vertices = next_mesh.count(Domain::Vertex);
    let faces = next_mesh.count(Domain::Face);
    let active_level = hierarchy.active_level;
    let max_level = hierarchy.max_level;
    let new_handle = MeshHandle::from_topology(next_mesh, None);
    let asset = new_handle.id().to_string();
    if let Ok((topo, _)) = new_handle.topology() {
        cx.scene_mut().prune_mesh_selections(&input.mesh, topo);
    }
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), new_handle);
    cx.scene_mut()
        .multires
        .insert(input.mesh.clone(), hierarchy);
    Ok(MultiresStateResult {
        mesh: input.mesh,
        asset,
        active_level,
        max_level,
        vertices,
        faces,
    })
}

// ---- sculpt.multires_set_level ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MultiresSetLevelInput {
    /// Mesh asset ID.
    mesh: String,
    /// Target subdivision level (`0..=max_level`).
    level: u32,
}

fn multires_set_level_op(
    cx: &mut EditContext,
    input: MultiresSetLevelInput,
) -> Result<MultiresStateResult> {
    let mut hierarchy = cx
        .scene()
        .multires
        .get(&input.mesh)
        .cloned()
        .ok_or_else(|| {
            Error::new(
                Code::SculptInvalidValue,
                "/mesh",
                "mesh has no multiresolution hierarchy; run sculpt.multires_subdivide first",
            )
        })?;
    if input.level > hierarchy.max_level {
        return Err(Error::new(
            Code::SculptInvalidValue,
            "/level",
            format!(
                "level {} exceeds max_level {}",
                input.level, hierarchy.max_level
            ),
        ));
    }
    let handle = cx
        .scene()
        .mesh_assets
        .get(&input.mesh)
        .ok_or_else(|| unknown_mesh("/mesh", &input.mesh))?;
    let (active_mesh, _rest) = handle.topology()?;
    let active_mesh_clone = active_mesh.clone();

    multires::flush_active_level(&mut hierarchy, &active_mesh_clone)?;
    let (_smooth, target_mesh) = multires::reconstruct_level(&hierarchy, input.level)?;
    hierarchy.active_level = input.level;

    let vertices = target_mesh.count(Domain::Vertex);
    let faces = target_mesh.count(Domain::Face);
    let active_level = hierarchy.active_level;
    let max_level = hierarchy.max_level;
    let new_handle = MeshHandle::from_topology(target_mesh, None);
    let asset = new_handle.id().to_string();
    if let Ok((topo, _)) = new_handle.topology() {
        cx.scene_mut().prune_mesh_selections(&input.mesh, topo);
    }
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), new_handle);
    cx.scene_mut()
        .multires
        .insert(input.mesh.clone(), hierarchy);
    Ok(MultiresStateResult {
        mesh: input.mesh,
        asset,
        active_level,
        max_level,
        vertices,
        faces,
    })
}
