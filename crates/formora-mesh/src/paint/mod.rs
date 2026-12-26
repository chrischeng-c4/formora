//! Paint operations: `paint.vertex_color`, `paint.weight`, `paint.weight_normalize`,
//! `paint.image_create`, `paint.texture`, and `paint.image_export`.
//! See `docs/paint.md`.
pub mod blend;
pub mod raster;

use crate::selection::{SelectorInput, resolve_selector};
use crate::uv::islands::read_uv_layer;
use blend::{
    BlendMode, Falloff, GradientMode, blend_channel, blend_rgba, check_color, check_points,
    check_radius, check_unit_scalar, evaluate_gradient, falloff_weight, point_to_stroke_distance,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::image::{
    ImageAsset, ImageColorSpace, ImageHandle, check_dimensions, decode_rgba8_png,
    linear_rgba_to_srgb_u8,
};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::topology::{
    AttributeType, Corner, Domain, Mesh, Value as Attr, Vertex, ensure_vertex_group,
    set_vertex_group_weight, vertex_group_weight, vertex_groups,
};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, RegistrationError, Registry, Result,
};
use formora_core::scene::{SelectionDomain, check_new_id, unknown_mesh};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

/// Default corner `Vec4` vertex color layer name.
pub const DEFAULT_COLOR_LAYER: &str = "color";
/// Default corner `Vec2` UV layer name for texture painting.
pub const DEFAULT_UV_LAYER: &str = "uv";
/// Default seam bleed dilation radius in pixels.
pub const DEFAULT_BLEED: u32 = 4;
/// Maximum allowed seam bleed dilation radius in pixels.
pub const MAX_BLEED: u32 = 64;
/// Default maximum bone/group influences kept by `paint.weight_normalize`.
pub const DEFAULT_MAX_INFLUENCES: usize = 4;

fn default_color_layer() -> String {
    DEFAULT_COLOR_LAYER.to_owned()
}

fn default_uv_layer() -> String {
    DEFAULT_UV_LAYER.to_owned()
}

fn default_strength() -> f64 {
    1.0
}

fn default_white() -> [f64; 4] {
    [1.0, 1.0, 1.0, 1.0]
}

fn default_bleed() -> u32 {
    DEFAULT_BLEED
}

fn default_max_influences() -> usize {
    DEFAULT_MAX_INFLUENCES
}

fn default_one() -> f64 {
    1.0
}

/// Registers all six `paint.*` operations in `registry`.
pub(crate) fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let plane = || {
        (
            "mesh.primitive_plane",
            json!({"mesh": "seat", "size": [1, 1]}),
        )
    };
    let uv = || {
        (
            "uv.project",
            json!({"mesh": "seat", "method": "planar", "axis": "z"}),
        )
    };
    let img = || {
        (
            "paint.image_create",
            json!({"image": "wood", "width": 16, "height": 16, "color": [1, 1, 1, 1]}),
        )
    };
    for operation in [
        Operation::edit(
            "paint.vertex_color",
            "Fill or brush linear RGBA colors onto a mesh corner Vec4 layer",
            vertex_color_op,
        )
        .example_after(
            [plane()],
            json!({"mesh": "seat", "layer": "color", "color": [0.4, 0.2, 0.1, 1.0]}),
        ),
        Operation::edit(
            "paint.weight",
            "Set or blend vertex group weights by fill, explicit map, 3D gradient, or strokes",
            weight_op,
        )
        .example_after(
            [plane()],
            json!({"mesh": "seat", "group": "bend", "weights": {"v0": 1.0, "v1": 0.5}}),
        ),
        Operation::edit(
            "paint.weight_normalize",
            "Cap vertex group influences per vertex and normalize positive sums to 1.0",
            weight_normalize_op,
        )
        .example_after(
            [
                plane(),
                (
                    "paint.weight",
                    json!({"mesh": "seat", "group": "bend", "weights": {"v0": 0.5}}),
                ),
            ],
            json!({"mesh": "seat", "max_influences": 4}),
        ),
        Operation::edit(
            "paint.image_create",
            "Create a deterministic 8-bit sRGB RGBA PNG image asset (max 8192x8192)",
            image_create_op,
        )
        .example(json!({"image": "wood", "width": 16, "height": 16, "color": [1, 1, 1, 1]})),
        Operation::edit(
            "paint.texture",
            "Fill or paint 3D object-space strokes onto a project image through a UV layer",
            texture_op,
        )
        .example_after(
            [plane(), uv(), img()],
            json!({"mesh": "seat", "image": "wood", "layer": "uv", "color": [1, 0, 0, 1]}),
        ),
        Operation::external(
            "paint.image_export",
            "Export a stored project image asset to a PNG file",
            image_export_op,
        )
        .example_after(
            [img()],
            json!({"image": "wood", "output": "wood.png", "overwrite": true}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- shared input types and helpers ----

/// One 3D object-space color brush stroke (single dab or polyline).
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColorStroke {
    /// Non-empty list of 3D object-space points `[x, y, z]` in metres.
    pub points: Vec<[f64; 3]>,
    /// Brush radius in metres (`> 0.0`).
    pub radius: f64,
    /// Linear RGBA brush color `[0.0, 1.0]`.
    pub color: [f64; 4],
    /// Distance falloff curve (default `linear`).
    #[serde(default)]
    pub falloff: Falloff,
    /// Blending mode (default `mix`).
    #[serde(default)]
    pub blend: BlendMode,
    /// Brush strength in `[0.0, 1.0]` (default `1.0`).
    #[serde(default = "default_strength")]
    pub strength: f64,
}

/// One 3D object-space weight brush stroke (single dab or polyline).
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WeightStroke {
    /// Non-empty list of 3D object-space points `[x, y, z]` in metres.
    pub points: Vec<[f64; 3]>,
    /// Brush radius in metres (`> 0.0`).
    pub radius: f64,
    /// Target weight in `[0.0, 1.0]`.
    pub weight: f64,
    /// Distance falloff curve (default `linear`).
    #[serde(default)]
    pub falloff: Falloff,
    /// Blending mode (default `mix`).
    #[serde(default)]
    pub blend: BlendMode,
    /// Brush strength in `[0.0, 1.0]` (default `1.0`).
    #[serde(default = "default_strength")]
    pub strength: f64,
}

/// Linear or radial 3D weight gradient.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WeightGradient {
    /// Start point `[x, y, z]` in metres (center for radial mode).
    pub from: [f64; 3],
    /// End point `[x, y, z]` in metres (outer radius point for radial mode).
    pub to: [f64; 3],
    /// Weight at `from` in `[0.0, 1.0]` (default `0.0`).
    #[serde(default)]
    pub start_weight: f64,
    /// Weight at `to` in `[0.0, 1.0]` (default `1.0`).
    #[serde(default = "default_one")]
    pub end_weight: f64,
    /// Gradient geometry mode (default `linear`).
    #[serde(default)]
    pub mode: GradientMode,
}

fn find_mesh<'a>(scene: &'a formora_core::scene::Scene, id: &str) -> Result<&'a MeshHandle> {
    scene
        .mesh_assets
        .get(id)
        .ok_or_else(|| unknown_mesh("/mesh", id))
}

fn find_image<'a>(scene: &'a formora_core::scene::Scene, id: &str) -> Result<&'a ImageAsset> {
    scene.images.get(id).ok_or_else(|| {
        Error::new(
            Code::PaintImageNotFound,
            "/image",
            format!("no image named {} exists in the project", quoted(id)),
        )
        .hint("create one with paint.image_create")
    })
}

fn validate_color_strokes(strokes: &[ColorStroke]) -> Result<()> {
    for (i, s) in strokes.iter().enumerate() {
        let base = format!("/strokes/{i}");
        check_points(&s.points, &format!("{base}/points"))?;
        check_radius(s.radius, &format!("{base}/radius"))?;
        check_color(s.color, &format!("{base}/color"))?;
        check_unit_scalar(s.strength, &format!("{base}/strength"), "strength")?;
    }
    Ok(())
}

fn validate_weight_strokes(strokes: &[WeightStroke]) -> Result<()> {
    for (i, s) in strokes.iter().enumerate() {
        let base = format!("/strokes/{i}");
        check_points(&s.points, &format!("{base}/points"))?;
        check_radius(s.radius, &format!("{base}/radius"))?;
        check_unit_scalar(s.weight, &format!("{base}/weight"), "weight")?;
        check_unit_scalar(s.strength, &format!("{base}/strength"), "strength")?;
    }
    Ok(())
}

fn validate_gradient(g: &WeightGradient) -> Result<()> {
    if !g.from.iter().all(|c| c.is_finite()) {
        return Err(Error::new(
            Code::PaintInvalidValue,
            "/gradient/from",
            "gradient start point must be finite",
        ));
    }
    if !g.to.iter().all(|c| c.is_finite()) {
        return Err(Error::new(
            Code::PaintInvalidValue,
            "/gradient/to",
            "gradient end point must be finite",
        ));
    }
    let dx = g.to[0] - g.from[0];
    let dy = g.to[1] - g.from[1];
    let dz = g.to[2] - g.from[2];
    if dx * dx + dy * dy + dz * dz <= 1e-30 {
        return Err(Error::new(
            Code::PaintInvalidValue,
            "/gradient/to",
            "gradient from and to points must be distinct",
        ));
    }
    check_unit_scalar(g.start_weight, "/gradient/start_weight", "start_weight")?;
    check_unit_scalar(g.end_weight, "/gradient/end_weight", "end_weight")?;
    Ok(())
}

fn read_corner_color(mesh: &Mesh, layer: &str, corner: Corner) -> [f64; 4] {
    match mesh.value(layer, corner) {
        Ok(Attr::Vec4(v)) => v,
        _ => [0.0; 4],
    }
}

fn ensure_color_layer(mesh: &mut Mesh, layer: &str, path: &str) -> Result<()> {
    if let Some(existing) = mesh.layers().into_iter().find(|l| l.name == layer) {
        if existing.domain != Domain::Corner || existing.kind != AttributeType::Vec4 {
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
    mesh.add_layer(layer, Domain::Corner, AttributeType::Vec4)
        .map_err(|e| Error::new(e.code.as_code(), path, e.message))
}

fn resolve_target_corners(
    scene: &formora_core::scene::Scene,
    mesh_id: &str,
    mesh: &Mesh,
    select: Option<&SelectorInput>,
) -> Result<Vec<Corner>> {
    let Some(sel) = select else {
        return Ok(mesh.faces().flat_map(|f| mesh.face_corners(f)).collect());
    };
    let resolved = resolve_selector(scene, mesh_id, mesh, sel, None, "/select")?;
    let id_set: BTreeSet<String> = resolved.ids.into_iter().collect();
    let mut out = Vec::new();
    match resolved.domain {
        SelectionDomain::Face => {
            for f in mesh.faces() {
                if id_set.contains(&mesh.id(f)) {
                    out.extend(mesh.face_corners(f));
                }
            }
        }
        SelectionDomain::Vertex => {
            for f in mesh.faces() {
                for c in mesh.face_corners(f) {
                    if id_set.contains(&mesh.id(mesh.corner_vertex(c))) {
                        out.push(c);
                    }
                }
            }
        }
        SelectionDomain::Edge => {
            for f in mesh.faces() {
                for c in mesh.face_corners(f) {
                    if id_set.contains(&mesh.id(mesh.corner_edge(c))) {
                        out.push(c);
                    }
                }
            }
        }
    }
    Ok(out)
}

fn resolve_target_vertices(
    scene: &formora_core::scene::Scene,
    mesh_id: &str,
    mesh: &Mesh,
    select: Option<&SelectorInput>,
) -> Result<Vec<Vertex>> {
    let Some(sel) = select else {
        return Ok(mesh.vertices().collect());
    };
    let resolved = resolve_selector(scene, mesh_id, mesh, sel, None, "/select")?;
    let id_set: BTreeSet<String> = resolved.ids.into_iter().collect();
    let mut chosen = BTreeSet::new();
    match resolved.domain {
        SelectionDomain::Vertex => {
            for v in mesh.vertices() {
                if id_set.contains(&mesh.id(v)) {
                    chosen.insert(v);
                }
            }
        }
        SelectionDomain::Edge => {
            for e in mesh.edges() {
                if id_set.contains(&mesh.id(e)) {
                    for v in mesh.edge_vertices(e) {
                        chosen.insert(v);
                    }
                }
            }
        }
        SelectionDomain::Face => {
            for f in mesh.faces() {
                if id_set.contains(&mesh.id(f)) {
                    for c in mesh.face_corners(f) {
                        chosen.insert(mesh.corner_vertex(c));
                    }
                }
            }
        }
    }
    Ok(chosen.into_iter().collect())
}

// ---- 1. paint.vertex_color ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct VertexColorInput {
    /// Mesh asset ID.
    mesh: String,
    /// Target corner `Vec4` layer name (default `"color"`).
    #[serde(default = "default_color_layer")]
    layer: String,
    /// Optional vertex, edge, or face selector limiting painted corners.
    select: Option<SelectorInput>,
    /// Linear RGBA fill color `[r, g, b, a]` in `[0.0, 1.0]`.
    color: Option<[f64; 4]>,
    /// Blend mode for fill (default `mix`).
    #[serde(default)]
    blend: BlendMode,
    /// Blend strength for fill in `[0.0, 1.0]` (default `1.0`).
    #[serde(default = "default_strength")]
    strength: f64,
    /// Optional 3D object-space color strokes.
    strokes: Option<Vec<ColorStroke>>,
}

#[derive(Serialize, JsonSchema)]
struct VertexColorResult {
    mesh: String,
    layer: String,
    asset: String,
    corners_modified: usize,
}

fn vertex_color_op(cx: &mut EditContext, input: VertexColorInput) -> Result<VertexColorResult> {
    if input.color.is_none() && input.strokes.is_none() {
        return Err(Error::new(
            Code::PaintInvalidValue,
            "",
            "provide color, strokes, or both",
        ));
    }
    if let Some(color) = input.color {
        check_color(color, "/color")?;
    }
    check_unit_scalar(input.strength, "/strength", "strength")?;
    if let Some(strokes) = &input.strokes {
        validate_color_strokes(strokes)?;
    }

    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    ensure_color_layer(&mut mesh, &input.layer, "/layer")?;
    let corners = resolve_target_corners(cx.scene(), &input.mesh, &mesh, input.select.as_ref())?;
    let mut modified_set = BTreeSet::new();

    if let Some(color) = input.color {
        if input.strength > 0.0 {
            for &c in &corners {
                let dst = read_corner_color(&mesh, &input.layer, c);
                let next = blend_rgba(dst, color, input.blend, input.strength);
                mesh.set_value(&input.layer, c, Attr::Vec4(next))
                    .map_err(|e| Error::new(e.code.as_code(), "/layer", e.message))?;
                modified_set.insert(c);
            }
        }
    }

    if let Some(strokes) = &input.strokes {
        for stroke in strokes {
            if stroke.strength == 0.0 {
                continue;
            }
            for &c in &corners {
                let pos = mesh.position(mesh.corner_vertex(c));
                let d = point_to_stroke_distance(pos, &stroke.points);
                let w = falloff_weight(d, stroke.radius, stroke.falloff) * stroke.strength;
                if w > 0.0 {
                    let dst = read_corner_color(&mesh, &input.layer, c);
                    let next = blend_rgba(dst, stroke.color, stroke.blend, w);
                    mesh.set_value(&input.layer, c, Attr::Vec4(next))
                        .map_err(|e| Error::new(e.code.as_code(), "/layer", e.message))?;
                    modified_set.insert(c);
                }
            }
        }
    }

    let handle = MeshHandle::from_topology(mesh, rest);
    let asset = handle.id().to_string();
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);
    Ok(VertexColorResult {
        mesh: input.mesh,
        layer: input.layer,
        asset,
        corners_modified: modified_set.len(),
    })
}

// ---- 2. paint.weight ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WeightInput {
    /// Mesh asset ID.
    mesh: String,
    /// Vertex group name (stored canonically as `weight:<group>`).
    group: String,
    /// Optional vertex, edge, or face selector limiting affected vertices.
    select: Option<SelectorInput>,
    /// Direct fill weight in `[0.0, 1.0]`.
    weight: Option<f64>,
    /// Explicit per-vertex weights (`vertex_id -> weight` in `[0.0, 1.0]`).
    weights: Option<BTreeMap<String, f64>>,
    /// Linear or radial 3D weight gradient.
    gradient: Option<WeightGradient>,
    /// 3D object-space weight brush strokes.
    strokes: Option<Vec<WeightStroke>>,
    /// Blend mode for fill, explicit weights, and gradient (default `mix`).
    #[serde(default)]
    blend: BlendMode,
    /// Blend strength for fill, explicit weights, and gradient in `[0.0, 1.0]` (default `1.0`).
    #[serde(default = "default_strength")]
    strength: f64,
}

#[derive(Serialize, JsonSchema)]
struct WeightResult {
    mesh: String,
    group: String,
    layer: String,
    asset: String,
    vertices_modified: usize,
}

fn weight_op(cx: &mut EditContext, input: WeightInput) -> Result<WeightResult> {
    check_new_id("/group", &input.group)?;
    if input.weight.is_none()
        && input.weights.is_none()
        && input.gradient.is_none()
        && input.strokes.is_none()
    {
        return Err(Error::new(
            Code::PaintInvalidValue,
            "",
            "provide weight, weights, gradient, strokes, or a combination",
        ));
    }
    if let Some(w) = input.weight {
        check_unit_scalar(w, "/weight", "weight")?;
    }
    check_unit_scalar(input.strength, "/strength", "strength")?;
    if let Some(map) = &input.weights {
        for (vid, &w) in map {
            check_unit_scalar(w, &format!("/weights/{vid}"), "weight")?;
        }
    }
    if let Some(grad) = &input.gradient {
        validate_gradient(grad)?;
    }
    if let Some(strokes) = &input.strokes {
        validate_weight_strokes(strokes)?;
    }

    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let layer = ensure_vertex_group(&mut mesh, &input.group)
        .map_err(|e| Error::new(e.code.as_code(), "/group", e.message))?;
    let targets = resolve_target_vertices(cx.scene(), &input.mesh, &mesh, input.select.as_ref())?;
    let mut modified = BTreeSet::new();

    if let Some(fill_w) = input.weight {
        if input.strength > 0.0 {
            for &v in &targets {
                let dst = vertex_group_weight(&mesh, &input.group, v).unwrap_or(0.0);
                let next = blend_channel(dst, fill_w, input.blend, input.strength);
                set_vertex_group_weight(&mut mesh, &input.group, v, next)
                    .map_err(|e| Error::new(e.code.as_code(), "/weight", e.message))?;
                modified.insert(v);
            }
        }
    }

    if let Some(grad) = &input.gradient {
        if input.strength > 0.0 {
            for &v in &targets {
                let src = evaluate_gradient(
                    mesh.position(v),
                    grad.from,
                    grad.to,
                    grad.start_weight,
                    grad.end_weight,
                    grad.mode,
                );
                let dst = vertex_group_weight(&mesh, &input.group, v).unwrap_or(0.0);
                let next = blend_channel(dst, src, input.blend, input.strength);
                set_vertex_group_weight(&mut mesh, &input.group, v, next)
                    .map_err(|e| Error::new(e.code.as_code(), "/gradient", e.message))?;
                modified.insert(v);
            }
        }
    }

    if let Some(map) = &input.weights {
        for (vid, &src) in map {
            let v = mesh
                .vertex(vid)
                .map_err(|e| Error::new(e.code.as_code(), format!("/weights/{vid}"), e.message))?;
            if input.strength > 0.0 {
                let dst = vertex_group_weight(&mesh, &input.group, v).unwrap_or(0.0);
                let next = blend_channel(dst, src, input.blend, input.strength);
                set_vertex_group_weight(&mut mesh, &input.group, v, next).map_err(|e| {
                    Error::new(e.code.as_code(), format!("/weights/{vid}"), e.message)
                })?;
                modified.insert(v);
            }
        }
    }

    if let Some(strokes) = &input.strokes {
        for stroke in strokes {
            if stroke.strength == 0.0 {
                continue;
            }
            for &v in &targets {
                let d = point_to_stroke_distance(mesh.position(v), &stroke.points);
                let w = falloff_weight(d, stroke.radius, stroke.falloff) * stroke.strength;
                if w > 0.0 {
                    let dst = vertex_group_weight(&mesh, &input.group, v).unwrap_or(0.0);
                    let next = blend_channel(dst, stroke.weight, stroke.blend, w);
                    set_vertex_group_weight(&mut mesh, &input.group, v, next)
                        .map_err(|e| Error::new(e.code.as_code(), "/strokes", e.message))?;
                    modified.insert(v);
                }
            }
        }
    }

    let handle = MeshHandle::from_topology(mesh, rest);
    let asset = handle.id().to_string();
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);
    Ok(WeightResult {
        mesh: input.mesh,
        group: input.group,
        layer,
        asset,
        vertices_modified: modified.len(),
    })
}

// ---- 3. paint.weight_normalize ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WeightNormalizeInput {
    /// Mesh asset ID.
    mesh: String,
    /// Optional subset of vertex group names to normalize (default: all `weight:*` groups).
    groups: Option<Vec<String>>,
    /// Optional vertex, edge, or face selector limiting normalized vertices.
    select: Option<SelectorInput>,
    /// Maximum nonzero group influences kept per vertex (`>= 1`, default `4`).
    #[serde(default = "default_max_influences")]
    max_influences: usize,
}

#[derive(Serialize, JsonSchema)]
struct WeightNormalizeResult {
    mesh: String,
    asset: String,
    groups: Vec<String>,
    max_influences: usize,
    vertices_normalized: usize,
    weights_pruned: usize,
}

fn weight_normalize_op(
    cx: &mut EditContext,
    input: WeightNormalizeInput,
) -> Result<WeightNormalizeResult> {
    if input.max_influences == 0 {
        return Err(Error::new(
            Code::PaintInvalidValue,
            "/max_influences",
            "max_influences must be at least 1",
        ));
    }

    let (mut mesh, rest) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let target_groups: Vec<String> = match input.groups {
        Some(list) => {
            let mut set = BTreeSet::new();
            for g in list {
                check_new_id("/groups", &g)?;
                if vertex_groups(&mesh).iter().any(|existing| existing == &g) {
                    set.insert(g);
                }
            }
            set.into_iter().collect()
        }
        None => vertex_groups(&mesh),
    };

    let targets = resolve_target_vertices(cx.scene(), &input.mesh, &mesh, input.select.as_ref())?;
    let mut vertices_normalized = 0usize;
    let mut weights_pruned = 0usize;

    for v in targets {
        let mut entries: Vec<(String, f64)> = target_groups
            .iter()
            .filter_map(|g| {
                let w = vertex_group_weight(&mesh, g, v).ok()?;
                (w > 0.0).then(|| (g.clone(), w))
            })
            .collect();
        if entries.is_empty() {
            continue;
        }
        entries.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        if entries.len() > input.max_influences {
            for (pruned_group, _) in entries.drain(input.max_influences..) {
                set_vertex_group_weight(&mut mesh, &pruned_group, v, 0.0)
                    .map_err(|e| Error::new(e.code.as_code(), "/groups", e.message))?;
                weights_pruned += 1;
            }
        }

        let sum: f64 = entries.iter().map(|(_, w)| *w).sum();
        if sum > 0.0 {
            for (g, w) in entries {
                let normalized = (w / sum).clamp(0.0, 1.0);
                set_vertex_group_weight(&mut mesh, &g, v, normalized)
                    .map_err(|e| Error::new(e.code.as_code(), "/groups", e.message))?;
            }
            vertices_normalized += 1;
        }
    }

    let handle = MeshHandle::from_topology(mesh, rest);
    let asset = handle.id().to_string();
    cx.scene_mut()
        .mesh_assets
        .insert(input.mesh.clone(), handle);
    Ok(WeightNormalizeResult {
        mesh: input.mesh,
        asset,
        groups: target_groups,
        max_influences: input.max_influences,
        vertices_normalized,
        weights_pruned,
    })
}

// ---- 4. paint.image_create ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImageCreateInput {
    /// Image ID (1 to 128 of `A-Z a-z 0-9 _ -`).
    #[schemars(length(min = 1, max = 128))]
    image: String,
    /// Image width in pixels (`1..=8192`).
    width: u32,
    /// Image height in pixels (`1..=8192`).
    height: u32,
    /// Initial linear RGBA fill color (default opaque white `[1, 1, 1, 1]`).
    #[serde(default = "default_white")]
    color: [f64; 4],
    /// Replace an existing image with the same ID if true.
    #[serde(default)]
    overwrite: bool,
}

#[derive(Serialize, JsonSchema)]
struct ImageCreateResult {
    image: String,
    asset: String,
    width: u32,
    height: u32,
    color_space: ImageColorSpace,
}

fn image_create_op(cx: &mut EditContext, input: ImageCreateInput) -> Result<ImageCreateResult> {
    check_new_id("/image", &input.image)?;
    // MUST check dimensions before allocating any image buffer!
    check_dimensions(input.width, input.height, "/width", "/height")?;
    check_color(input.color, "/color")?;
    if !input.overwrite && cx.scene().images.contains_key(&input.image) {
        return Err(Error::new(
            Code::PaintImageExists,
            "/image",
            format!("image {} already exists", quoted(&input.image)),
        )
        .hint("pass overwrite: true or choose another image ID"));
    }

    let pixel = linear_rgba_to_srgb_u8(input.color);
    let total_pixels = (input.width as usize) * (input.height as usize);
    let mut pixels = Vec::with_capacity(total_pixels * 4);
    for _ in 0..total_pixels {
        pixels.extend_from_slice(&pixel);
    }
    let handle = ImageHandle::from_rgba8(input.width, input.height, &pixels)?;
    let asset = handle.id().to_string();
    cx.scene_mut().images.insert(
        input.image.clone(),
        ImageAsset {
            asset: handle,
            width: input.width,
            height: input.height,
            color_space: ImageColorSpace::Srgb,
        },
    );
    Ok(ImageCreateResult {
        image: input.image,
        asset,
        width: input.width,
        height: input.height,
        color_space: ImageColorSpace::Srgb,
    })
}

// ---- 5. paint.texture ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TextureInput {
    /// Mesh asset ID whose UV triangles guide painting.
    mesh: String,
    /// Target project image ID.
    image: String,
    /// Corner `Vec2` UV layer name (default `"uv"`).
    #[serde(default = "default_uv_layer")]
    layer: String,
    /// Optional linear RGBA fill color applied to all covered UV texels.
    color: Option<[f64; 4]>,
    /// Blend mode for fill (default `mix`).
    #[serde(default)]
    blend: BlendMode,
    /// Blend strength for fill in `[0.0, 1.0]` (default `1.0`).
    #[serde(default = "default_strength")]
    strength: f64,
    /// Seam/island bleed dilation in pixels (`0..=64`, default `4`).
    #[serde(default = "default_bleed")]
    bleed: u32,
    /// Optional 3D object-space color strokes projected onto UV triangles.
    strokes: Option<Vec<ColorStroke>>,
}

#[derive(Serialize, JsonSchema)]
struct TextureResult {
    mesh: String,
    image: String,
    layer: String,
    asset: String,
    width: u32,
    height: u32,
    pixels_modified: usize,
    bleed_pixels: usize,
}

fn texture_op(cx: &mut EditContext, input: TextureInput) -> Result<TextureResult> {
    if input.color.is_none() && input.strokes.is_none() {
        return Err(Error::new(
            Code::PaintInvalidValue,
            "",
            "provide color, strokes, or both",
        ));
    }
    if let Some(color) = input.color {
        check_color(color, "/color")?;
    }
    check_unit_scalar(input.strength, "/strength", "strength")?;
    if input.bleed > MAX_BLEED {
        return Err(Error::new(
            Code::PaintInvalidValue,
            "/bleed",
            format!("bleed {} exceeds maximum {MAX_BLEED}", input.bleed),
        ));
    }
    if let Some(strokes) = &input.strokes {
        validate_color_strokes(strokes)?;
    }

    let (mesh, _) = find_mesh(cx.scene(), &input.mesh)?.topology()?.clone();
    let existing = find_image(cx.scene(), &input.image)?.clone();
    let uvs = read_uv_layer(&mesh, &input.layer, "/layer")?;
    let png_bytes = cx.asset(&existing.asset.id())?;
    let (width, height, mut pixels) = decode_rgba8_png(&png_bytes, "/image")?;

    let stats = raster::paint_texture_rgba8(
        &mesh,
        &uvs,
        width,
        height,
        &mut pixels,
        input.color,
        input.blend,
        input.strength,
        input.strokes.as_deref().unwrap_or(&[]),
        input.bleed,
    );
    let handle = ImageHandle::from_rgba8(width, height, &pixels)?;
    let asset = handle.id().to_string();
    cx.scene_mut().images.insert(
        input.image.clone(),
        ImageAsset {
            asset: handle,
            width,
            height,
            color_space: existing.color_space,
        },
    );
    Ok(TextureResult {
        mesh: input.mesh,
        image: input.image,
        layer: input.layer,
        asset,
        width,
        height,
        pixels_modified: stats.pixels_modified,
        bleed_pixels: stats.bleed_pixels,
    })
}

// ---- 6. paint.image_export ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImageExportInput {
    /// Stored project image ID.
    image: String,
    /// Destination PNG file path.
    output: PathBuf,
    /// Replace an existing file if true (default `false`).
    #[serde(default)]
    overwrite: bool,
}

#[derive(Serialize, JsonSchema)]
struct ImageExportResult {
    image: String,
    output: String,
    bytes: usize,
    width: u32,
    height: u32,
    sha256: String,
}

fn image_export_op(cx: &mut ExternalContext, input: ImageExportInput) -> Result<ImageExportResult> {
    if cx.is_in_project(&input.output) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "cannot export an image into the project folder",
        ));
    }
    let img = find_image(cx.scene()?, &input.image)?;
    let sha256 = img.asset.id().to_string();
    let bytes = cx.asset(&img.asset.id())?;

    if input.output.symlink_metadata().is_ok() && !input.overwrite {
        return Err(Error::new(
            Code::IoOutputExists,
            "/output",
            format!(
                "output file {} already exists",
                quoted(&input.output.to_string_lossy())
            ),
        )
        .hint("pass overwrite: true or choose another output path"));
    }
    let io_err = |msg: String| Error::new(Code::ProjectIo, "/output", msg);
    let out_label = quoted(&input.output.to_string_lossy());
    if let Some(parent) = input.output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| io_err(format!("cannot create parent folder: {e}")))?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&input.output)
        .map_err(|e| io_err(format!("cannot write {out_label}: {e}")))?;
    file.write_all(&bytes)
        .map_err(|e| io_err(format!("cannot write {out_label}: {e}")))?;
    file.sync_all()
        .map_err(|e| io_err(format!("cannot sync {out_label}: {e}")))?;

    Ok(ImageExportResult {
        image: input.image,
        output: input.output.to_string_lossy().into_owned(),
        bytes: bytes.len(),
        width: img.width,
        height: img.height,
        sha256,
    })
}

#[cfg(test)]
mod tests;
