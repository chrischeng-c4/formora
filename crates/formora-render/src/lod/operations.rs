//! Registered CLI/MCP operations for cluster LOD: `lod.build`, `lod.info`, `lod.cut`.
use crate::cpu_raster::{MAX_IMAGE_SIDE, MIN_IMAGE_SIDE, ViewSpec, build_camera};
use crate::lod::{LodRasterComparison, check_cut_topology, compare_cut_vs_full, select_cut};
use crate::scene::{EntityKind, Geometry, unknown_mesh};
use formora_core::error::{Code, Error, quoted};
use formora_core::lod::{
    DEFAULT_CLUSTER_TRIANGLES, LodEntry, LodHandle, LodLevelSummary, check_not_stale,
};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_mesh::lod::build_lod_from_handle;
use glam::{DMat4, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// Registers `lod.build`, `lod.info`, and `lod.cut`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let ico = || {
        (
            "mesh.primitive_ico_sphere",
            json!({"mesh": "statue", "radius": 1.0, "level": 3}),
        )
    };
    let built = || {
        (
            "lod.build",
            json!({"mesh": "statue", "cluster_triangles": 64}),
        )
    };
    for operation in [
        Operation::edit(
            "lod.build",
            "Build a crack-free cluster LOD DAG asset for a mesh without modifying the mesh",
            lod_build,
        )
        .example_after([ico()], json!({"mesh": "statue", "cluster_triangles": 64})),
        Operation::query(
            "lod.info",
            "Report per-level cluster counts, triangle counts, error bounds, and monotonicity",
            lod_info,
        )
        .example_after([ico(), built()], json!({"mesh": "statue"})),
        Operation::query(
            "lod.cut",
            "Select a view-dependent cluster LOD cut and report topology and optional raster diff",
            lod_cut,
        )
        .example_after(
            [ico(), built()],
            json!({"mesh": "statue", "view": "front", "pixel_error": 1.0}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

fn default_cluster_triangles() -> usize {
    DEFAULT_CLUSTER_TRIANGLES
}

fn default_threads() -> u32 {
    1
}

fn default_pixel_error() -> f64 {
    1.0
}

fn default_viewport_side() -> u32 {
    1024
}

// ---- lod.build ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LodBuildInput {
    /// Existing mesh asset ID (base mesh is never modified).
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// Maximum triangles per cluster (32..=256). Defaults to 128.
    #[serde(default = "default_cluster_triangles")]
    cluster_triangles: usize,
    /// Deterministic worker count hint (1..=64). Output SHA-256 is identical for any value.
    #[serde(default = "default_threads")]
    threads: u32,
}

#[derive(Serialize, JsonSchema)]
struct LodBuildOutput {
    mesh: String,
    asset: String,
    source_mesh_asset: String,
    cluster_triangles: usize,
    threads: u32,
    levels: usize,
    clusters: usize,
    base_triangles: usize,
    max_cluster_triangles: usize,
    monotonic_violations: usize,
    level_summaries: Vec<LodLevelSummary>,
}

fn lod_build(cx: &mut EditContext, input: LodBuildInput) -> Result<LodBuildOutput> {
    formora_mesh::lod::check_params(input.cluster_triangles, input.threads)?;
    let handle = cx
        .scene()
        .mesh_assets
        .get(&input.mesh)
        .ok_or_else(|| unknown_mesh("/mesh", &input.mesh))?
        .clone();

    let source_id = handle.id();
    let source_mesh_asset = source_id.to_string();
    let data = build_lod_from_handle(&handle, input.cluster_triangles, input.threads)?;

    let levels = data.level_count as usize;
    let clusters = data.clusters.len();
    let base_triangles = data.base_triangles();
    let max_cluster_triangles = data.max_cluster_triangles();
    let monotonic_violations = data.monotonic_violations();
    let level_summaries = data.level_summaries();

    let lod_handle = LodHandle::from_data(data)?;
    let asset = lod_handle.id().to_string();

    let entry = LodEntry {
        source_mesh_asset: source_mesh_asset.clone(),
        cluster_triangles: input.cluster_triangles as u32,
        levels: levels as u32,
        clusters: clusters as u32,
        base_triangles: base_triangles as u64,
        asset: lod_handle,
    };
    cx.scene_mut().lod_assets.insert(input.mesh.clone(), entry);

    Ok(LodBuildOutput {
        mesh: input.mesh,
        asset,
        source_mesh_asset,
        cluster_triangles: input.cluster_triangles,
        threads: input.threads,
        levels,
        clusters,
        base_triangles,
        max_cluster_triangles,
        monotonic_violations,
        level_summaries,
    })
}

// ---- lod.info ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LodInfoInput {
    /// Mesh asset ID with an existing cluster LOD asset.
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
}

#[derive(Serialize, JsonSchema)]
struct LodInfoOutput {
    mesh: String,
    asset: String,
    source_mesh_asset: String,
    cluster_triangles: usize,
    levels: usize,
    clusters: usize,
    base_triangles: usize,
    max_cluster_triangles: usize,
    monotonic_violations: usize,
    bounds: [[f64; 3]; 2],
    level_summaries: Vec<LodLevelSummary>,
}

fn load_valid_lod<'a>(
    cx: &'a QueryContext,
    mesh_id: &str,
) -> Result<(&'a LodEntry, &'a formora_core::lod::LodData)> {
    let scene = cx.scene()?;
    let mesh_handle = scene
        .mesh_assets
        .get(mesh_id)
        .ok_or_else(|| unknown_mesh("/mesh", mesh_id))?;
    let entry = scene.lod_assets.get(mesh_id).ok_or_else(|| {
        Error::new(
            Code::LodNotFound,
            "/mesh",
            format!("no cluster LOD asset exists for mesh {}", quoted(mesh_id)),
        )
        .hint("run lod.build first")
    })?;
    check_not_stale(mesh_id, &mesh_handle.id(), entry)?;
    let data = entry.asset.get()?;
    Ok((entry, data))
}

fn lod_info(cx: &mut QueryContext, input: LodInfoInput) -> Result<LodInfoOutput> {
    let (entry, data) = load_valid_lod(cx, &input.mesh)?;
    Ok(LodInfoOutput {
        mesh: input.mesh,
        asset: entry.asset.id().to_string(),
        source_mesh_asset: entry.source_mesh_asset.clone(),
        cluster_triangles: data.cluster_triangles as usize,
        levels: data.level_count as usize,
        clusters: data.clusters.len(),
        base_triangles: data.base_triangles(),
        max_cluster_triangles: data.max_cluster_triangles(),
        monotonic_violations: data.monotonic_violations(),
        bounds: data.bounds,
        level_summaries: data.level_summaries(),
    })
}

// ---- lod.cut ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LodCutInput {
    /// Mesh asset ID with an existing cluster LOD asset.
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// View specification: `front`, `back`, `left`, `right`, `top`, `bottom`, `iso`, or `camera:<id>`.
    view: Option<String>,
    /// Maximum allowed projected screen-space error in pixels (>= 0, finite). Defaults to 1.0.
    #[serde(default = "default_pixel_error")]
    pixel_error: f64,
    /// Viewport width in pixels (16..=8192). Defaults to 1024.
    #[serde(default = "default_viewport_side")]
    width: u32,
    /// Viewport height in pixels (16..=8192). Defaults to 1024.
    #[serde(default = "default_viewport_side")]
    height: u32,
    /// Optional entity ID whose world transform positions the mesh.
    entity: Option<String>,
    /// Rasterize both the selected cut and level 0 in memory to compare silhouette and normals.
    #[serde(default)]
    compare_full_res: bool,
}

#[derive(Serialize, JsonSchema)]
struct LodCutOutput {
    mesh: String,
    view: String,
    pixel_error: f64,
    width: u32,
    height: u32,
    selected_clusters: usize,
    cluster_ids: Vec<u32>,
    total_triangles: usize,
    base_triangles: usize,
    triangle_ratio: f64,
    vertices: usize,
    edges: usize,
    faces: usize,
    boundary_edges: usize,
    non_manifold_edges: usize,
    euler_characteristic: i64,
    levels_used: BTreeMap<String, usize>,
    projected_span_px: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    comparison: Option<LodRasterComparison>,
}

fn lod_cut(cx: &mut QueryContext, input: LodCutInput) -> Result<LodCutOutput> {
    if !input.pixel_error.is_finite() || input.pixel_error < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/pixel_error",
            format!(
                "pixel_error must be finite and >= 0, got {}",
                input.pixel_error
            ),
        ));
    }
    if !(MIN_IMAGE_SIDE..=MAX_IMAGE_SIDE).contains(&input.width) {
        return Err(Error::new(
            Code::RenderSizeLimit,
            "/width",
            format!(
                "width must be within {MIN_IMAGE_SIDE}..={MAX_IMAGE_SIDE}, got {}",
                input.width
            ),
        ));
    }
    if !(MIN_IMAGE_SIDE..=MAX_IMAGE_SIDE).contains(&input.height) {
        return Err(Error::new(
            Code::RenderSizeLimit,
            "/height",
            format!(
                "height must be within {MIN_IMAGE_SIDE}..={MAX_IMAGE_SIDE}, got {}",
                input.height
            ),
        ));
    }

    let (_, data) = load_valid_lod(cx, &input.mesh)?;
    let scene = cx.scene()?;
    let evaluated = cx.registry().evaluate(scene)?;

    let world = if let Some(eid) = input.entity.as_deref() {
        let el = evaluated.elements.get(eid).ok_or_else(|| {
            Error::new(
                Code::EntityNotFound,
                "/entity",
                format!("entity {} does not exist", quoted(eid)),
            )
        })?;
        el.world_matrix()
    } else {
        evaluated
            .elements
            .values()
            .find(|el| {
                el.visible
                    && matches!(
                        &el.content,
                        EntityKind::Mesh {
                            geometry: Geometry::Asset { id },
                            ..
                        } if id == &input.mesh
                    )
            })
            .map_or(DMat4::IDENTITY, |el| el.world_matrix())
    };

    let view_text = match &input.view {
        Some(v) => v.clone(),
        None => match &scene.active_camera {
            Some(cam) => format!("camera:{cam}"),
            None => "front".to_owned(),
        },
    };
    let view_spec = ViewSpec::parse(&view_text, "/view")?;

    let bmin = world.transform_point3(DVec3::from_array(data.bounds[0]));
    let bmax = world.transform_point3(DVec3::from_array(data.bounds[1]));
    let bounds = [bmin.min(bmax), bmin.max(bmax)];
    let camera = build_camera(
        &evaluated,
        bounds,
        &view_spec,
        input.width,
        input.height,
        "/view",
    )?;

    let cut = select_cut(data, &camera, world, input.height, input.pixel_error);
    let topo = check_cut_topology(data, &cut.cluster_ids);
    let base_triangles = data.base_triangles();
    let triangle_ratio = if base_triangles > 0 {
        cut.total_triangles as f64 / base_triangles as f64
    } else {
        0.0
    };

    let comparison = input.compare_full_res.then(|| {
        compare_cut_vs_full(
            data,
            &cut.cluster_ids,
            &camera,
            world,
            input.width,
            input.height,
        )
    });

    Ok(LodCutOutput {
        mesh: input.mesh,
        view: view_spec.canonical_name(),
        pixel_error: input.pixel_error,
        width: input.width,
        height: input.height,
        selected_clusters: cut.cluster_ids.len(),
        cluster_ids: cut.cluster_ids,
        total_triangles: cut.total_triangles,
        base_triangles,
        triangle_ratio,
        vertices: topo.vertices,
        edges: topo.edges,
        faces: topo.faces,
        boundary_edges: topo.boundary_edges,
        non_manifold_edges: topo.non_manifold_edges,
        euler_characteristic: topo.euler_characteristic,
        levels_used: cut.levels_used,
        projected_span_px: cut.projected_span_px,
        comparison,
    })
}
