//! UV operations: `uv.mark_seam`, `uv.unwrap`, `uv.project`, `uv.transform`, `uv.pack`, `uv.check`.
//! See `docs/uv.md`.
pub mod check;
pub mod islands;
pub mod math;
pub mod pack;
pub mod project;
pub mod unwrap;

use crate::selection::{InlineSelector, SelectorInput, resolve_selector};
use formora_core::error::{Code, Error, quoted};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{AttributeType, Domain, Edge, Face, Mesh, Value as Attr};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::{SelectionDomain, unknown_mesh};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use std::f64::consts::PI;

/// Default corner UV layer name.
pub const DEFAULT_UV_LAYER: &str = "uv";
/// Default packing margin in UV units.
pub const DEFAULT_MARGIN: f64 = 0.005;
/// Maximum allowed UV coordinate, offset, or scale magnitude to avoid downstream f64 overflow.
pub const MAX_UV_MAGNITUDE: f64 = 1e9;

fn default_layer() -> String {
    DEFAULT_UV_LAYER.to_owned()
}

fn default_margin() -> f64 {
    DEFAULT_MARGIN
}

fn default_true() -> bool {
    true
}

fn default_smart_angle() -> f64 {
    project::DEFAULT_SMART_ANGLE_DEGREES
}

fn default_scale() -> [f64; 2] {
    [1.0, 1.0]
}

fn default_offset() -> [f64; 2] {
    [0.0, 0.0]
}

/// Registers the six UV operations in `registry`.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = || {
        (
            "mesh.primitive_cube",
            json!({"mesh": "seat", "size": [1, 1, 1]}),
        )
    };
    let seams = || {
        (
            "uv.mark_seam",
            json!({"mesh": "seat", "select": "hard_edges"}),
        )
    };
    for operation in [
        Operation::edit(
            "uv.mark_seam",
            "Set or clear UV seam flags on selected mesh edges",
            mark_seam_op,
        )
        .example_after([cube()], json!({"mesh": "seat", "select": "hard_edges"})),
        Operation::edit(
            "uv.unwrap",
            "Unwrap seam-cut islands into a UV layer using LSCM or SLIM",
            unwrap_op,
        )
        .example_after(
            [cube(), seams()],
            json!({"mesh": "seat", "method": "lscm", "layer": "uv"}),
        ),
        Operation::edit(
            "uv.project",
            "Project mesh faces into UVs using planar, box, cylinder, sphere, or smart",
            project_op,
        )
        .example_after([cube()], json!({"mesh": "seat", "method": "smart"})),
        Operation::edit(
            "uv.transform",
            "Offset, rotate, and scale a UV island or selected faces",
            transform_op,
        )
        .example_after(
            [cube()],
            json!({"mesh": "seat", "island": 0, "scale": [0.5, 0.5]}),
        ),
        Operation::edit(
            "uv.pack",
            "Pack UV islands into [0, 1]^2 with deterministic margin",
            pack_op,
        )
        .example_after(
            [cube()],
            json!({"mesh": "seat", "margin": 0.005, "rotate": false}),
        ),
        Operation::query(
            "uv.check",
            "Report UV islands, overlaps, bounds, distortion, density, and degenerate faces",
            check_op,
        )
        .example_after(
            [
                cube(),
                ("uv.pack", json!({"mesh": "seat", "margin": 0.005})),
            ],
            json!({"mesh": "seat", "layer": "uv"}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- shared helpers ----

fn find_mesh<'a>(scene: &'a formora_core::scene::Scene, id: &str) -> Result<&'a MeshHandle> {
    scene
        .mesh_assets
        .get(id)
        .ok_or_else(|| unknown_mesh("/mesh", id))
}

fn ensure_uv_layer(mesh: &mut Mesh, layer: &str, path: &str) -> Result<()> {
    if let Some(existing) = mesh.layers().into_iter().find(|l| l.name == layer) {
        if existing.domain != Domain::Corner || existing.kind != AttributeType::Vec2 {
            return Err(Error::new(
                Code::MeshAttributeMismatch,
                path,
                format!(
                    "layer {} already exists with domain {:?} and type {:?}",
                    quoted(layer),
                    existing.domain,
                    existing.kind
                ),
            ));
        }
        return Ok(());
    }
    mesh.add_layer(layer, Domain::Corner, AttributeType::Vec2)
        .map_err(|e| Error::new(e.code.as_code(), path, e.message))
}

fn write_uv_layer(mesh: &mut Mesh, layer: &str, uvs: &[[f64; 2]], path: &str) -> Result<()> {
    ensure_uv_layer(mesh, layer, path)?;
    for face in mesh.faces().collect::<Vec<_>>() {
        for corner in mesh.face_corners(face).collect::<Vec<_>>() {
            let uv = uvs[corner.index()];
            mesh.set_value(layer, corner, Attr::Vec2(uv))
                .map_err(|e| Error::new(e.code.as_code(), path, e.message))?;
        }
    }
    Ok(())
}

// ---- 1. uv.mark_seam ----

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SeamSelector {
    /// Built-in shorthand (`"hard_edges"` or `"all"`) or saved edge selection name.
    Name(String),
    /// Explicit list of edge IDs (for example `["e0", "e1"]`).
    Ids(Vec<String>),
    /// Explicit list of 0-based edge creation indices.
    Indices(Vec<u32>),
    /// Inline edge selector condition `{ "domain": "edge", "where": ... }`.
    Inline(InlineSelector),
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MarkSeamInput {
    /// Mesh asset ID.
    mesh: String,
    /// Edges to mark or clear: `"hard_edges"`, `"all"`, saved selection name, edge IDs, indices, or inline selector.
    select: SeamSelector,
    /// Dihedral angle threshold in degrees for `"hard_edges"` (finite in [0, 180]).
    #[serde(default = "default_smart_angle")]
    angle_degrees: f64,
    /// If true, clear the seam flag instead of setting it.
    #[serde(default)]
    clear: bool,
}

#[derive(Serialize, JsonSchema)]
struct MarkSeamResult {
    mesh: String,
    asset: String,
    selected: usize,
    changed: usize,
    total_seams: usize,
}

fn resolve_seam_edges(
    scene: &formora_core::scene::Scene,
    mesh_id: &str,
    mesh: &Mesh,
    selector: &SeamSelector,
    angle_degrees: f64,
) -> Result<Vec<Edge>> {
    if !angle_degrees.is_finite() || !(0.0..=180.0).contains(&angle_degrees) {
        return Err(Error::new(
            Code::InputInvalid,
            "/angle_degrees",
            "angle_degrees must be finite and in [0, 180]",
        ));
    }
    match selector {
        SeamSelector::Name(name) if name == "hard_edges" => {
            let normals = math::compute_face_normals(mesh);
            let mut edges = Vec::new();
            for e in mesh.edges() {
                if let Some(angle) = math::edge_dihedral_degrees(mesh, e, &normals) {
                    if angle >= angle_degrees - math::ANGLE_EPS_DEGREES {
                        edges.push(e);
                    }
                }
            }
            Ok(edges)
        }
        SeamSelector::Name(name) if name == "all" => Ok(mesh.edges().collect()),
        SeamSelector::Name(name) => {
            let resolved = resolve_selector(
                scene,
                mesh_id,
                mesh,
                &SelectorInput::Name(name.clone()),
                Some(SelectionDomain::Edge),
                "/select",
            )?;
            resolved
                .ids
                .into_iter()
                .map(|id| {
                    mesh.edge(&id)
                        .map_err(|e| Error::new(e.code.as_code(), "/select", e.message))
                })
                .collect()
        }
        SeamSelector::Ids(ids) => ids
            .iter()
            .map(|id| {
                mesh.edge(id)
                    .map_err(|e| Error::new(e.code.as_code(), "/select", e.message))
            })
            .collect(),
        SeamSelector::Indices(indices) => {
            let all_edges: Vec<Edge> = mesh.edges().collect();
            indices
                .iter()
                .map(|&idx| {
                    all_edges.get(idx as usize).copied().ok_or_else(|| {
                        Error::new(
                            Code::MeshInvalidReference,
                            "/select",
                            format!(
                                "edge index {idx} is out of range (count {})",
                                all_edges.len()
                            ),
                        )
                    })
                })
                .collect()
        }
        SeamSelector::Inline(inline) => {
            let resolved = resolve_selector(
                scene,
                mesh_id,
                mesh,
                &SelectorInput::Inline(inline.clone()),
                Some(SelectionDomain::Edge),
                "/select",
            )?;
            resolved
                .ids
                .into_iter()
                .map(|id| {
                    mesh.edge(&id)
                        .map_err(|e| Error::new(e.code.as_code(), "/select", e.message))
                })
                .collect()
        }
    }
}

fn mark_seam_op(cx: &mut EditContext, input: MarkSeamInput) -> Result<MarkSeamResult> {
    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let edges = resolve_seam_edges(
        cx.scene(),
        &input.mesh,
        &mesh,
        &input.select,
        input.angle_degrees,
    )?;

    let existing = mesh.layers().into_iter().find(|l| l.name == "seam");
    let has_seam = match existing {
        Some(layer) => {
            if layer.domain != Domain::Edge || layer.kind != AttributeType::Bool {
                return Err(Error::new(
                    Code::MeshAttributeMismatch,
                    "/mesh",
                    "existing layer \"seam\" is not an edge bool layer",
                ));
            }
            true
        }
        None => false,
    };

    if !has_seam && !input.clear {
        mesh.add_layer("seam", Domain::Edge, AttributeType::Bool)
            .map_err(|e| Error::new(e.code.as_code(), "/mesh", e.message))?;
    }

    let mut changed = 0usize;
    let target_val = !input.clear;
    if has_seam || !input.clear {
        for &e in &edges {
            let prev = matches!(mesh.value("seam", e), Ok(Attr::Bool(true)));
            if prev != target_val {
                mesh.set_value("seam", e, Attr::Bool(target_val))
                    .map_err(|e| Error::new(e.code.as_code(), "/select", e.message))?;
                changed += 1;
            }
        }
    }

    let total_seams = if has_seam || !input.clear {
        mesh.edges()
            .filter(|&e| matches!(mesh.value("seam", e), Ok(Attr::Bool(true))))
            .count()
    } else {
        0
    };

    let handle = MeshHandle::from_topology(mesh, rest);
    let asset = handle.id().to_string();
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);
    Ok(MarkSeamResult {
        mesh: input.mesh,
        asset,
        selected: edges.len(),
        changed,
        total_seams,
    })
}

// ---- 2. uv.unwrap ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UnwrapInput {
    /// Mesh asset ID.
    mesh: String,
    /// Unwrapping method: `lscm` (conformal, default) or `slim` (symmetric Dirichlet).
    #[serde(default)]
    method: unwrap::UnwrapMethod,
    /// Target corner Vec2 UV layer name.
    #[serde(default = "default_layer")]
    layer: String,
    /// Minimum UV margin between packed islands in `[0, 1)`.
    #[serde(default = "default_margin")]
    margin: f64,
    /// Pack unwrapped islands into `[0, 1]^2` while preserving relative scale.
    #[serde(default = "default_true")]
    pack: bool,
    /// Allow 90-degree rotation when packing islands.
    #[serde(default)]
    rotate: bool,
}

#[derive(Serialize, JsonSchema)]
struct UnwrapResult {
    mesh: String,
    layer: String,
    asset: String,
    method: unwrap::UnwrapMethod,
    islands: usize,
    margin: f64,
    scale: f64,
    coverage: f64,
}

fn unwrap_op(cx: &mut EditContext, input: UnwrapInput) -> Result<UnwrapResult> {
    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    if !input.margin.is_finite() || !(0.0..1.0).contains(&input.margin) {
        return Err(Error::new(
            Code::InputInvalid,
            "/margin",
            "margin must be finite and in [0, 1)",
        ));
    }

    let seam_islands = islands::build_seam_islands(&mesh)?;
    let mut uvs = vec![[0.0; 2]; mesh.places(Domain::Corner)];
    let mut uv_islands = Vec::with_capacity(seam_islands.len());

    for isl in &seam_islands {
        let local_uvs = unwrap::unwrap_island(isl, input.method)?;
        let mut corners = Vec::new();
        let mut min_u = f64::INFINITY;
        let mut min_v = f64::INFINITY;
        let mut max_u = f64::NEG_INFINITY;
        let mut max_v = f64::NEG_INFINITY;
        for &face in &isl.faces {
            for corner in mesh.face_corners(face) {
                let uv = local_uvs[isl.corner_uv[&corner.index()]];
                uvs[corner.index()] = uv;
                min_u = min_u.min(uv[0]);
                min_v = min_v.min(uv[1]);
                max_u = max_u.max(uv[0]);
                max_v = max_v.max(uv[1]);
                corners.push(corner);
            }
        }
        uv_islands.push(islands::UvIsland {
            faces: isl.faces.clone(),
            corners,
            bounds: [min_u, min_v, max_u, max_v],
        });
    }

    let (scale, coverage) = if input.pack {
        let summary = pack::pack_islands(&mesh, &uv_islands, &mut uvs, input.margin, input.rotate)?;
        (summary.scale, summary.coverage)
    } else {
        (1.0, pack::total_uv_area(&mesh, &uvs))
    };

    write_uv_layer(&mut mesh, &input.layer, &uvs, "/layer")?;
    let handle = MeshHandle::from_topology(mesh, rest);
    let asset = handle.id().to_string();
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);
    Ok(UnwrapResult {
        mesh: input.mesh,
        layer: input.layer,
        asset,
        method: input.method,
        islands: seam_islands.len(),
        margin: input.margin,
        scale,
        coverage,
    })
}

// ---- 3. uv.project ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProjectInput {
    /// Mesh asset ID.
    mesh: String,
    /// Projection method: `planar`, `box`, `cylinder`, `sphere`, or `smart`.
    method: project::ProjectMethod,
    /// Target corner Vec2 UV layer name.
    #[serde(default = "default_layer")]
    layer: String,
    /// Projection axis for `planar`, `cylinder`, and `sphere`.
    #[serde(default)]
    axis: project::ProjectAxis,
    /// Angular threshold in degrees for `smart` projection (default 66.0).
    #[serde(default = "default_smart_angle")]
    angle_degrees: f64,
    /// Margin in UV units used when `smart` packs islands.
    #[serde(default = "default_margin")]
    margin: f64,
    /// Optional face selector limiting projected faces.
    select: Option<SelectorInput>,
}

#[derive(Serialize, JsonSchema)]
struct ProjectResult {
    mesh: String,
    layer: String,
    asset: String,
    method: project::ProjectMethod,
    islands: usize,
    corners_modified: usize,
}

fn project_op(cx: &mut EditContext, input: ProjectInput) -> Result<ProjectResult> {
    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let target_faces: Vec<Face> = match &input.select {
        Some(sel) => {
            let resolved = resolve_selector(
                cx.scene(),
                &input.mesh,
                &mesh,
                sel,
                Some(SelectionDomain::Face),
                "/select",
            )?;
            resolved
                .ids
                .into_iter()
                .map(|id| {
                    mesh.face(&id)
                        .map_err(|e| Error::new(e.code.as_code(), "/select", e.message))
                })
                .collect::<Result<Vec<_>>>()?
        }
        None => mesh.faces().collect(),
    };

    // Preserve existing UVs on unselected faces when the layer already exists.
    let mut uvs = if mesh.layers().iter().any(|l| {
        l.name == input.layer && l.domain == Domain::Corner && l.kind == AttributeType::Vec2
    }) {
        islands::read_uv_layer(&mesh, &input.layer, "/layer")?
    } else {
        vec![[0.0; 2]; mesh.places(Domain::Corner)]
    };

    let (corners_modified, island_count) = project::project_faces(
        &mesh,
        &target_faces,
        input.method,
        input.axis,
        input.angle_degrees,
        input.margin,
        &mut uvs,
    )?;

    write_uv_layer(&mut mesh, &input.layer, &uvs, "/layer")?;
    let handle = MeshHandle::from_topology(mesh, rest);
    let asset = handle.id().to_string();
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);
    Ok(ProjectResult {
        mesh: input.mesh,
        layer: input.layer,
        asset,
        method: input.method,
        islands: island_count,
        corners_modified,
    })
}

// ---- 4. uv.transform ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TransformInput {
    /// Mesh asset ID.
    mesh: String,
    /// Corner Vec2 UV layer name.
    #[serde(default = "default_layer")]
    layer: String,
    /// Deterministic 0-based UV island index. Cannot be combined with `select`.
    island: Option<usize>,
    /// Optional face selector. Cannot be combined with `island`.
    select: Option<SelectorInput>,
    /// UV translation `[du, dv]`.
    #[serde(default = "default_offset")]
    offset: [f64; 2],
    /// Counterclockwise rotation in degrees around `pivot`.
    #[serde(default)]
    rotate_degrees: f64,
    /// UV scale `[su, sv]` around `pivot`.
    #[serde(default = "default_scale")]
    scale: [f64; 2],
    /// Optional pivot `[u, v]`. Defaults to the bounding-box center of the targeted corners.
    pivot: Option<[f64; 2]>,
}

#[derive(Serialize, JsonSchema)]
struct TransformResult {
    mesh: String,
    layer: String,
    asset: String,
    islands: usize,
    corners_modified: usize,
}

fn transform_op(cx: &mut EditContext, input: TransformInput) -> Result<TransformResult> {
    if input.island.is_some() && input.select.is_some() {
        return Err(Error::new(
            Code::InputInvalid,
            "/island",
            "specify either island or select, not both",
        ));
    }
    let check_vec = |v: [f64; 2], path: &str, name: &str| -> Result<()> {
        if v.iter()
            .any(|x| !x.is_finite() || x.abs() > MAX_UV_MAGNITUDE)
        {
            return Err(Error::new(
                Code::InputInvalid,
                path,
                format!(
                    "{name} components must be finite and within [-{MAX_UV_MAGNITUDE}, {MAX_UV_MAGNITUDE}]"
                ),
            ));
        }
        Ok(())
    };
    check_vec(input.offset, "/offset", "offset")?;
    check_vec(input.scale, "/scale", "scale")?;
    if !input.rotate_degrees.is_finite() {
        return Err(Error::new(
            Code::InputInvalid,
            "/rotate_degrees",
            "rotate_degrees must be finite",
        ));
    }
    if let Some(pivot) = input.pivot {
        check_vec(pivot, "/pivot", "pivot")?;
    }

    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let mut uvs = islands::read_uv_layer(&mesh, &input.layer, "/layer")?;
    let uv_islands = islands::build_uv_islands(&mesh, &uvs);

    let corners: Vec<_> = if let Some(idx) = input.island {
        let isl = uv_islands.get(idx).ok_or_else(|| {
            Error::new(
                Code::UvIslandNotFound,
                "/island",
                format!(
                    "island {idx} does not exist (mesh has {} islands)",
                    uv_islands.len()
                ),
            )
        })?;
        isl.corners.clone()
    } else if let Some(sel) = &input.select {
        let resolved = resolve_selector(
            cx.scene(),
            &input.mesh,
            &mesh,
            sel,
            Some(SelectionDomain::Face),
            "/select",
        )?;
        let face_set: BTreeSet<String> = resolved.ids.into_iter().collect();
        let mut out = Vec::new();
        for f in mesh.faces() {
            if face_set.contains(&mesh.id(f)) {
                out.extend(mesh.face_corners(f));
            }
        }
        out
    } else {
        mesh.faces().flat_map(|f| mesh.face_corners(f)).collect()
    };

    if !corners.is_empty() {
        let pivot = input.pivot.unwrap_or_else(|| {
            let mut min_u = f64::INFINITY;
            let mut min_v = f64::INFINITY;
            let mut max_u = f64::NEG_INFINITY;
            let mut max_v = f64::NEG_INFINITY;
            for &c in &corners {
                let [u, v] = uvs[c.index()];
                min_u = min_u.min(u);
                min_v = min_v.min(v);
                max_u = max_u.max(u);
                max_v = max_v.max(v);
            }
            [0.5 * (min_u + max_u), 0.5 * (min_v + max_v)]
        });
        let rad = input.rotate_degrees * (PI / 180.0);
        let cos_r = libm::cos(rad);
        let sin_r = libm::sin(rad);
        for &c in &corners {
            let old = uvs[c.index()];
            let sx = (old[0] - pivot[0]) * input.scale[0];
            let sy = (old[1] - pivot[1]) * input.scale[1];
            let rx = cos_r * sx - sin_r * sy;
            let ry = sin_r * sx + cos_r * sy;
            let nu = rx + pivot[0] + input.offset[0];
            let nv = ry + pivot[1] + input.offset[1];
            if !nu.is_finite()
                || !nv.is_finite()
                || nu.abs() > MAX_UV_MAGNITUDE
                || nv.abs() > MAX_UV_MAGNITUDE
            {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/offset",
                    format!(
                        "transform produced out-of-range UV coordinates for corner {}",
                        mesh.id(c)
                    ),
                )
                .hint("reduce scale or offset magnitudes"));
            }
            uvs[c.index()] = [nu, nv];
        }
    }

    write_uv_layer(&mut mesh, &input.layer, &uvs, "/layer")?;
    let handle = MeshHandle::from_topology(mesh, rest);
    let asset = handle.id().to_string();
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);
    Ok(TransformResult {
        mesh: input.mesh,
        layer: input.layer,
        asset,
        islands: uv_islands.len(),
        corners_modified: corners.len(),
    })
}

// ---- 5. uv.pack ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PackInput {
    /// Mesh asset ID.
    mesh: String,
    /// Corner Vec2 UV layer name.
    #[serde(default = "default_layer")]
    layer: String,
    /// Minimum Euclidean margin between any two islands in `[0, 1)`.
    #[serde(default = "default_margin")]
    margin: f64,
    /// Allow 90-degree island rotation during packing.
    #[serde(default)]
    rotate: bool,
}

#[derive(Serialize, JsonSchema)]
struct PackResult {
    mesh: String,
    layer: String,
    asset: String,
    islands: usize,
    margin: f64,
    scale: f64,
    coverage: f64,
    min_distance: Option<f64>,
}

fn pack_op(cx: &mut EditContext, input: PackInput) -> Result<PackResult> {
    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let mut uvs = islands::read_uv_layer(&mesh, &input.layer, "/layer")?;
    let uv_islands = islands::build_uv_islands(&mesh, &uvs);
    let summary = pack::pack_islands(&mesh, &uv_islands, &mut uvs, input.margin, input.rotate)?;
    write_uv_layer(&mut mesh, &input.layer, &uvs, "/layer")?;
    let handle = MeshHandle::from_topology(mesh, rest);
    let asset = handle.id().to_string();
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);
    Ok(PackResult {
        mesh: input.mesh,
        layer: input.layer,
        asset,
        islands: summary.islands,
        margin: input.margin,
        scale: summary.scale,
        coverage: summary.coverage,
        min_distance: summary.min_distance,
    })
}

// ---- 6. uv.check ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CheckInput {
    /// Mesh asset ID.
    mesh: String,
    /// Corner Vec2 UV layer name.
    #[serde(default = "default_layer")]
    layer: String,
}

fn check_op(cx: &mut QueryContext, input: CheckInput) -> Result<check::UvCheckReport> {
    let (mesh, _) = find_mesh(cx.scene()?, &input.mesh)?.topology()?;
    let uvs = islands::read_uv_layer(mesh, &input.layer, "/layer")?;
    Ok(check::check_uvs(mesh, &input.mesh, &input.layer, &uvs))
}

#[cfg(test)]
mod tests;
