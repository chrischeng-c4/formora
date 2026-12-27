//! Images, diagnostics and material projects as operations. See `docs/operations.md`.
use crate::cpu_raster::{
    MAX_CONTACT_SHEET_VIEWS, MAX_IMAGE_SIDE, MIN_IMAGE_SIDE, RasterBuffer, RenderCamera,
    RenderEngine, RenderPass, RenderScene, ViewSpec, build_camera, prepare_scene, rasterize_cpu,
};
use crate::exr_io::{
    self, ExrAovs, MAX_IMAGE_FILE_BYTES, write_exr_f32_with_aovs, write_rgba8_png,
};
use crate::headless::{DiagnoseRequest, diagnose_with};
use crate::image_diff::{self, DiffImages, ImageDiff};
use crate::material_graph::{self, CompiledMaterial, EvalContext};
use crate::material_project::{self as project, Failure, Query, Receipt, Success};
use crate::pathtracer::{
    self, DenoiseOptions, PathRenderSettings, PathTracerScene, denoise_image, image_to_rgb_guide,
};
use crate::suite::{self, ImageCompareInput, ImageCompareResult, RenderSuiteInput, SuiteReport};
use crate::view::{
    DEFAULT_VIEW_HEIGHT, DEFAULT_VIEW_WIDTH, ViewCamera, ViewMode, ViewStateInput,
    materialize_view_state, render_view_frame_with, resolve_view_state_input,
};
use formora_core::error::{Code, Error};
use formora_core::material_graph::{
    GraphFunction, GraphNode, MaterialDef, MaterialGraph, MaterialModel, MaterialOutputs,
    ParamValue, default_layered_graph, legacy_summary, resolve_material, validate_graph,
};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
    Warning,
};
use formora_core::postfx::{CameraLens, DofSettings, MotionBlurSettings};
use formora_core::scene::{EntityKind, RenderQuality, RenderSettings, check_new_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Calls [`Registry::add`] for each operation of this crate.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    // The material project in tests/fixtures.
    let hash = "21ed6a4ded954936347102b1b9d44c2c990aab7aaf0d21ebe1ea1ee911065f0e";
    let file = "texture/project.json";
    for operation in [
        Operation::query(
            "scene.diagnose",
            "Check a scene as the renderer prepares it, on the CPU, also a broken one",
            diagnose_scene,
        )
        .unchecked()
        .example(json!({"geometry": true})),
        Operation::external(
            "render.image",
            "Render one view and pass of the scene to a PNG file",
            render_image,
        )
        .example_after(
            [("scene.create", json!({"id": "box", "kind": "cube"}))],
            json!({"output": "box.png", "view": "front", "width": 256, "height": 256, "engine": "cpu"}),
        ),
        Operation::external(
            "view.snapshot",
            "Render the inspection viewer layout and HUD offscreen to a PNG file",
            view_snapshot,
        )
        .example_after(
            [("scene.create", json!({"id": "box", "kind": "cube"}))],
            json!({"output": "view.png", "width": 1280, "height": 800}),
        ),
        Operation::external(
            "render.contact_sheet",
            "Render multiple views of the scene into a grid PNG contact sheet",
            render_contact_sheet,
        )
        .example_after(
            [("scene.create", json!({"id": "box", "kind": "cube"}))],
            json!({"output": "sheet.png", "views": ["front", "right", "top", "iso"], "cell_size": 128, "engine": "cpu"}),
        ),
        Operation::query(
            "render.info",
            "Report available GPU adapters, device limits, HDR format, and supported passes",
            render_info,
        )
        .without_project()
        .example(json!({})),
        Operation::edit(
            "render.settings",
            "Store real-time render settings in the project",
            render_settings,
        )
        .example(json!({"quality": "high", "exposure": -0.5, "ssao": true, "shadows": true})),
        Operation::edit(
            "camera.set",
            "Set physical lens and shutter parameters on a camera entity",
            camera_set,
        )
        .example_after(
            [("scene.create", json!({"id": "main", "kind": "camera"}))],
            json!({"id": "main", "focal_mm": 50.0, "f_stop": 2.0, "focus_m": 2.0, "shutter_degrees": 180.0}),
        ),
        Operation::external(
            "render.glb",
            "Render a GLB file with sun, sky and shadows to a PNG file",
            render_glb,
        )
        .without_project()
        .example(json!({
            "file": "triangle.glb", "output": "triangle.png", "width": 320, "height": 180
        })),
        Operation::query(
            "material.schema",
            "Show the JSON Schemas of material projects and their receipts",
            material_schema,
        )
        .without_project()
        .example(json!({})),
        Operation::query(
            "material.inspect",
            "Check a material project and the hashes of its files",
            material_inspect,
        )
        .without_project()
        .example(json!({"file": file, "expected_project_sha256": hash})),
        Operation::query(
            "material.sample",
            "Read texture colors at UV points of a material project",
            material_sample,
        )
        .without_project()
        .example(
            json!({"file": file, "expected_project_sha256": hash, "samples": [
                {"entity": "mesh", "face": {"kind": "polygon", "id": "p0001"}, "uv": [0.25, 0.25]}
            ]}),
        ),
        Operation::query(
            "diff.images",
            "Compare two PNG images pixel by pixel with a channel tolerance",
            diff_images,
        )
        .without_project()
        .example(json!({
            "a": "texture/four-colors.png",
            "b": "texture/four-colors.png",
            "tolerance": 2
        })),
        Operation::external(
            "image.compare",
            "Compare two PNG or linear EXR images using rmse, mean_rel, max_abs, or ssim",
            image_compare,
        )
        .without_project()
        .example(json!({
            "a": "texture/four-colors.png",
            "b": "texture/four-colors.png",
            "metric": "rmse",
            "max": 0.0
        })),
        Operation::external(
            "image.denoise",
            "Denoise a linear EXR or PNG image with an edge-avoiding a-trous filter guided by albedo and normals",
            image_denoise,
        )
        .without_project()
        .example(json!({
            "file": "texture/four-colors.png",
            "output": "clean.png",
            "overwrite": true
        })),
        Operation::external(
            "render.suite",
            "Run a render regression test suite manifest and report metric results",
            render_suite,
        )
        .without_project()
        .example(json!({
            "manifest": "render_suite.json"
        })),
        Operation::external(
            "material.import",
            "Check a material project and copy it to a new folder",
            material_import,
        )
        .without_project()
        .example(json!({
            "file": file, "expected_project_sha256": hash, "output": "imported"
        })),
        Operation::edit(
            "material.create",
            "Create a layered PBR material with a default constant node graph",
            material_create,
        )
        .example(json!({"id": "paint", "model": "layered"})),
        Operation::edit(
            "material.set_graph",
            "Validate and replace the JSON node graph of a material",
            material_set_graph,
        )
        .example_after(
            [("material.create", json!({"id": "paint", "model": "layered"}))],
            json!({
                "id": "paint",
                "nodes": {
                    "base": {"type": "constant", "params": {"value": [0.2, 0.5, 0.8]}},
                    "rough": {"type": "constant", "params": {"value": 0.4}}
                },
                "outputs": {"base_color": "base", "roughness": "rough"}
            }),
        ),
        Operation::edit(
            "material.instance",
            "Create a material instance that overrides declared parameters of a parent material",
            material_instance,
        )
        .example_after(
            [
                ("material.create", json!({"id": "paint", "model": "layered"})),
                (
                    "material.set_graph",
                    json!({
                        "id": "paint",
                        "nodes": {
                            "tint": {"type": "param", "params": {"name": "tint", "default": [0.2, 0.4, 0.8]}}
                        },
                        "outputs": {"base_color": "tint"}
                    }),
                ),
            ],
            json!({"id": "paint_red", "parent": "paint", "params": {"tint": [0.8, 0.05, 0.05]}}),
        ),
        Operation::query(
            "material.compile",
            "Compile a material graph or instance into deterministic WGSL and node stats",
            material_compile,
        )
        .example_after(
            [("material.create", json!({"id": "paint", "model": "layered"}))],
            json!({"id": "paint"}),
        ),
        Operation::query(
            "material.evaluate",
            "Evaluate all layered PBR output channels of a material on the CPU at a UV point",
            material_evaluate,
        )
        .example_after(
            [("material.create", json!({"id": "paint", "model": "layered"}))],
            json!({"id": "paint", "uv": [0.5, 0.5]}),
        ),
        Operation::edit(
            "light.add",
            "Add a physical light (directional, point, spot, or area) to the scene",
            light_add,
        )
        .example(json!({
            "id": "key", "type": "spot", "power": 100.0, "spot_angle_degrees": 45.0
        })),
        Operation::edit(
            "light.set",
            "Update parameters of an existing physical light",
            light_set,
        )
        .example_after(
            [(
                "light.add",
                json!({"id": "key", "type": "point", "power": 100.0}),
            )],
            json!({"id": "key", "power": 200.0}),
        ),
        Operation::edit(
            "environment.set",
            "Set the scene environment to an HDRI texture or solid linear color",
            environment_set,
        )
        .example(json!({
            "color": [1.0, 1.0, 1.0], "rotation_degrees": 90.0, "strength": 1.0
        })),
        Operation::edit(
            "texture.import",
            "Import a PNG, JPEG, Radiance HDR, or OpenEXR image (or {udim} tile set) as a content-addressed texture asset",
            texture_import,
        )
        .example(json!({
            "id": "wood",
            "file": "texture/four-colors.png",
            "color_space": "srgb"
        })),
        Operation::edit(
            "texture.generate",
            "Generate a deterministic procedural texture asset (noise, fbm, voronoi, checker, or gradient)",
            texture_generate,
        )
        .example(json!({
            "id": "n1",
            "type": "noise",
            "size": [64, 64],
            "scale": 8.0,
            "seed": 42
        })),
        Operation::query(
            "texture.info",
            "Inspect metadata, mip count, sampler settings, UDIM tiles, and content SHA-256 of a texture asset",
            texture_info,
        )
        .example_after(
            [("texture.generate", json!({"id": "n1", "type": "checker", "size": [16, 16], "scale": 2.0}))],
            json!({"id": "n1"}),
        ),
        Operation::query(
            "texture.sample",
            "Sample a texture asset at UV coordinates (bottom-left origin) and mip level or trilinear LOD",
            texture_sample,
        )
        .example_after(
            [("texture.generate", json!({"id": "n1", "type": "checker", "size": [16, 16], "scale": 2.0}))],
            json!({"id": "n1", "uv": [0.25, 0.75], "mip": 0}),
        ),
        Operation::edit(
            "bake.run",
            "Bake normal, AO, curvature, or position maps onto a target UV layout into a texture asset",
            bake_run,
        )
        .example_after(
            [
                ("mesh.create", json!({"mesh": "low_m", "positions": [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [1.0, 1.0, 0.0], [-1.0, 1.0, 0.0]], "faces": [[0, 1, 2, 3]]})),
                ("uv.project", json!({"mesh": "low_m", "method": "planar", "axis": "z", "layer": "uv"})),
                ("scene.create", json!({"id": "low", "kind": "mesh", "mesh": "low_m"})),
            ],
            json!({"target": "low", "type": "normal", "size": 16, "output_texture": "low_n"}),
        ),
        Operation::edit(
            "bake.lightmap",
            "Bake direct and indirect irradiance into linear HDR EXR lightmaps bound on static entities",
            bake_lightmap,
        )
        .example_after(
            [
                ("mesh.create", json!({"mesh": "floor_m", "positions": [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [1.0, 1.0, 0.0], [-1.0, 1.0, 0.0]], "faces": [[0, 1, 2, 3]]})),
                ("uv.project", json!({"mesh": "floor_m", "method": "planar", "axis": "z", "layer": "uv:lightmap"})),
                ("scene.create", json!({"id": "floor", "kind": "mesh", "mesh": "floor_m"})),
            ],
            json!({"ids": ["floor"], "size": 16, "spp": 16, "seed": 1, "uv_layer": "uv:lightmap"}),
        ),
        Operation::edit(
            "color.set_view",
            "Set color management view transform, exposure (EV), and white balance (Kelvin)",
            color_set_view,
        )
        .example(json!({
            "transform": "standard", "exposure": 0.0, "white_balance_kelvin": 6500.0
        })),
        Operation::external(
            "image.convert",
            "Convert an EXR or PNG image layer to PNG or EXR with a view transform and exposure",
            image_convert,
        )
        .without_project()
        .example(json!({
            "file": "texture/four-colors.png",
            "layer": "color",
            "transform": "standard",
            "output": "out.png",
            "overwrite": true
        })),
        Operation::query(
            "image.info",
            "Report image format, dimensions, layers, channels, and per-channel statistics",
            image_info,
        )
        .without_project()
        .example(json!({
            "file": "texture/four-colors.png"
        })),
    ] {
        registry.add(operation)?;
    }
    crate::lod::operations::register(registry)?;
    crate::sky::register(registry)?;
    Ok(())
}

// ---- scene.diagnose ----

/// The report that docs/scene-diagnose.md describes.
#[derive(Serialize, JsonSchema)]
struct Diagnosis(Value);

fn diagnose_scene(cx: &mut QueryContext, input: DiagnoseRequest) -> Result<Diagnosis> {
    let scene = cx.scene()?;
    // A damaged file is not a finding about the scene, so it has its own error.
    scene.read_meshes()?;
    Ok(Diagnosis(diagnose_with(cx.registry(), scene, &input)))
}

// ---- images ----

fn check_size(sides: [(&str, u32); 2], min: u32, max: u32) -> Result<()> {
    for (field, side) in sides {
        if !(min..=max).contains(&side) {
            let message = format!("{field} needs {min} to {max} pixels, not {side}");
            return Err(Error::new(
                Code::RenderSizeLimit,
                format!("/{field}"),
                message,
            ));
        }
    }
    Ok(())
}

fn check_output(output: &Path, overwrite: bool) -> Result<()> {
    // A link to nothing also counts: something would be replaced.
    if !overwrite && output.symlink_metadata().is_ok() {
        let message = format!("the output {output:?} exists");
        return Err(Error::new(Code::RenderOutputExists, "/output", message)
            .hint("choose another name, or set overwrite to true"));
    }
    if output.metadata().is_ok_and(|m| !m.is_file()) {
        let message = format!("the output {output:?} is not a regular file");
        return Err(Error::new(Code::InputInvalid, "/output", message));
    }
    Ok(())
}

/// The renderers report text. Only the absence of an adapter needs its own code.
#[cfg(feature = "preview")]
fn render_error(message: String, no_adapter: &str) -> Error {
    if message.starts_with(no_adapter) {
        Error::new(Code::RenderNoAdapter, "", message)
    } else {
        Error::new(Code::RenderFailed, "", message)
    }
}

#[cfg(not(feature = "preview"))]
fn unavailable<T>() -> Result<T> {
    Err(
        Error::new(Code::RenderUnavailable, "", "this build has no renderer")
            .hint("build formora with --features preview"),
    )
}

fn image_side() -> u32 {
    1024
}

fn default_cell_size() -> u32 {
    512
}

fn default_passes() -> Vec<RenderPass> {
    vec![RenderPass::Color]
}

fn default_pixel_error() -> f64 {
    1.0
}

fn default_true() -> bool {
    true
}

fn default_contact_views() -> Vec<String> {
    vec!["front".into(), "right".into(), "top".into(), "iso".into()]
}

fn single_pass(passes: &[RenderPass]) -> Result<RenderPass> {
    match passes {
        [] => Err(Error::new(
            Code::InputInvalid,
            "/passes",
            "passes must list at least one render pass",
        )),
        [pass] => Ok(*pass),
        _ => Err(Error::new(
            Code::RenderPassUnsupported,
            "/passes",
            "version 0.1 writes only one render pass per call",
        )
        .hint("pass a single value, for example --passes depth")),
    }
}

fn check_output_folder(cx: &ExternalContext, output: &Path, overwrite: bool) -> Result<()> {
    if cx.is_in_project(output) {
        let message = "the output is in the project folder, where nothing else is written";
        return Err(Error::new(Code::InputInvalid, "/output", message)
            .hint("choose a place outside the project"));
    }
    check_output(output, overwrite)?;
    // The parent of a plain file name is empty and means the current folder.
    let folder = output.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(folder) = folder.filter(|folder| !folder.is_dir()) {
        let message = format!("cannot write {output:?}: there is no folder {folder:?}");
        return Err(
            Error::new(Code::RenderFailed, "/output", message).hint("make the folder first")
        );
    }
    Ok(())
}

enum ResolvedBackend {
    Cpu,
    #[cfg(feature = "preview")]
    Gpu(crate::core::gpu::UnifiedRenderer),
}

impl ResolvedBackend {
    fn acquire(engine: RenderEngine, adapter: Option<&str>) -> Result<Self> {
        match engine {
            RenderEngine::Cpu => {
                if let Some(raw) = adapter {
                    let request = crate::adapter::AdapterRequest::parse(raw);
                    if !request.is_auto() {
                        validate_adapter_exists(&request)?;
                    }
                }
                Ok(Self::Cpu)
            }
            RenderEngine::Path => Err(Error::new(
                Code::RenderInvalidSetting,
                "/engine",
                "engine \"path\" is only supported by render.image",
            )
            .hint("use --engine cpu, gpu, or auto for this operation")),
            RenderEngine::Gpu => {
                let request = crate::adapter::resolve_adapter_request(adapter);
                #[cfg(feature = "preview")]
                {
                    Ok(Self::Gpu(
                        crate::core::gpu::UnifiedRenderer::new_with_adapter(&request)?,
                    ))
                }
                #[cfg(not(feature = "preview"))]
                {
                    Err(crate::adapter::no_adapter_error(&request, &[]).hint(
                        "use --engine cpu or --engine auto, or build with --features preview",
                    ))
                }
            }
            RenderEngine::Auto => {
                let request = crate::adapter::resolve_adapter_request(adapter);
                #[cfg(feature = "preview")]
                {
                    match crate::core::gpu::UnifiedRenderer::new_with_adapter(&request) {
                        Ok(gpu) => Ok(Self::Gpu(gpu)),
                        Err(_) if request.is_auto() => Ok(Self::Cpu),
                        Err(err) => Err(err),
                    }
                }
                #[cfg(not(feature = "preview"))]
                {
                    if request.is_auto() {
                        Ok(Self::Cpu)
                    } else {
                        Err(crate::adapter::no_adapter_error(&request, &[]).hint(
                            "use --engine cpu or --adapter auto, or build with --features preview",
                        ))
                    }
                }
            }
        }
    }

    fn engine_name(&self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            #[cfg(feature = "preview")]
            Self::Gpu(_) => "gpu",
        }
    }

    fn gpu_name(&self) -> Option<String> {
        match self {
            Self::Cpu => None,
            #[cfg(feature = "preview")]
            Self::Gpu(gpu) => Some(gpu.adapter_name().to_owned()),
        }
    }

    fn render(
        &self,
        scene: &RenderScene,
        camera: &RenderCamera,
        width: u32,
        height: u32,
        pass: RenderPass,
    ) -> Result<RasterBuffer> {
        match self {
            Self::Cpu => Ok(rasterize_cpu(scene, camera, width, height, pass)),
            #[cfg(feature = "preview")]
            Self::Gpu(gpu) => gpu.render(scene, camera, width, height, pass),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderImage {
    /// The output file to write (.png, or linear HDR .exr when engine is "path").
    #[schemars(length(min = 1))]
    output: PathBuf,
    /// Replace an existing output. Nothing in the project folder is ever replaced.
    #[serde(default)]
    overwrite: bool,
    /// Pixels, from 16 to 8192.
    #[serde(default = "image_side")]
    width: u32,
    /// Pixels, from 16 to 8192.
    #[serde(default = "image_side")]
    height: u32,
    /// Viewpoint: front, back, left, right, top, bottom, iso, or camera:<id>. Defaults to active camera or front.
    #[serde(default)]
    view: Option<String>,
    /// Render passes to output. Writes one pass per call.
    #[serde(default = "default_passes")]
    passes: Vec<RenderPass>,
    /// Rendering backend: auto (GPU if available, else CPU), cpu, gpu, or path (offline CPU path tracer).
    #[serde(default)]
    engine: RenderEngine,
    /// Optional simulation cache ID to evaluate at `frame`.
    #[serde(default)]
    cache: Option<String>,
    /// Simulation frame number to render from `cache` (requires `cache`).
    #[serde(default)]
    frame: Option<u32>,
    /// Allow rendering from a stale simulation cache.
    #[serde(default)]
    allow_stale: bool,
    /// Samples per pixel for engine="path" (1..=65536, default 128).
    #[serde(default)]
    spp: Option<u32>,
    /// Maximum indirect bounce vertices for engine="path" (0..=64, default 8).
    #[serde(default)]
    max_bounces: Option<u32>,
    /// Deterministic RNG seed for engine="path" (default 0).
    #[serde(default)]
    seed: Option<u64>,
    /// Worker thread count for engine="path" (1..=256). Output is bit-identical across thread counts.
    #[serde(default)]
    threads: Option<u32>,
    /// Apply the non-neural feature-guided denoiser when engine="path".
    #[serde(default)]
    denoise: bool,
    /// Optional indirect luminance clamp for engine="path" (finite >= 0, disabled by default).
    #[serde(default)]
    clamp_indirect: Option<f64>,
    /// Optional wall-clock time limit in seconds for engine="path" (finite > 0, disabled by default).
    #[serde(default)]
    time_limit: Option<f64>,
    /// Enable cluster-LOD culling and rendering for visible meshes with a built FORLOD asset.
    #[serde(default)]
    cluster_lod: bool,
    /// Maximum allowed projected screen-space error in pixels (>= 0, finite) when cluster_lod is true.
    #[serde(default = "default_pixel_error")]
    pixel_error: f64,
    /// Enable two-phase Hi-Z occlusion culling when cluster_lod is true.
    #[serde(default = "default_true")]
    occlusion_culling: bool,
    /// GPU adapter selector: auto, software, hardware, or an enumerated adapter name substring. Defaults to FORMORA_ADAPTER or auto.
    #[serde(default)]
    adapter: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct Image {
    /// The output file.
    output: PathBuf,
    /// Pixels.
    width: u32,
    /// Pixels.
    height: u32,
    /// Resolved view name.
    view: String,
    /// Rendered pass.
    pass: RenderPass,
    /// Engine that rendered the image: "cpu", "gpu", or "path".
    engine: String,
    /// Graphics adapter name when rendered on GPU.
    #[serde(skip_serializing_if = "Option::is_none")]
    gpu: Option<String>,
    /// Camera near distance in metres (present for depth pass).
    #[serde(skip_serializing_if = "Option::is_none")]
    near: Option<f64>,
    /// Camera far distance in metres (present for depth pass).
    #[serde(skip_serializing_if = "Option::is_none")]
    far: Option<f64>,
    /// Map from "#rrggbb" color to EvaluatedScene element ID (present for object_id pass).
    #[serde(skip_serializing_if = "Option::is_none")]
    object_ids: Option<BTreeMap<String, String>>,
    /// Samples per pixel (present when engine is "path").
    #[serde(skip_serializing_if = "Option::is_none")]
    spp: Option<u32>,
    /// Maximum indirect bounce vertices (present when engine is "path").
    #[serde(skip_serializing_if = "Option::is_none")]
    max_bounces: Option<u32>,
    /// Deterministic RNG seed (present when engine is "path").
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
    /// Whether denoising ran (present when engine is "path").
    #[serde(skip_serializing_if = "Option::is_none")]
    denoised: Option<bool>,
    /// Count of discarded NaN or Inf path samples (present when engine is "path").
    #[serde(skip_serializing_if = "Option::is_none")]
    discarded_samples: Option<u64>,
    /// Total DAG clusters across all visible cluster-LOD mesh instances (when cluster_lod is true).
    #[serde(skip_serializing_if = "Option::is_none")]
    clusters_total: Option<u64>,
    /// Clusters surviving frustum culling, LOD cut selection, and Hi-Z occlusion (when cluster_lod is true).
    #[serde(skip_serializing_if = "Option::is_none")]
    clusters_drawn: Option<u64>,
    /// Sum of triangles in the drawn clusters (when cluster_lod is true).
    #[serde(skip_serializing_if = "Option::is_none")]
    triangles_drawn: Option<u64>,
}

/// An in-memory rendered PNG paired with its JSON summary.
pub struct RenderedBytes {
    pub png: Vec<u8>,
    pub summary: Value,
}

/// Parameters for rendering a single view in memory (shared by CLI and MCP).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageBytesRequest {
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default = "default_passes")]
    pub passes: Vec<RenderPass>,
    #[serde(default)]
    pub engine: RenderEngine,
    #[serde(default)]
    pub cluster_lod: bool,
    #[serde(default = "default_pixel_error")]
    pub pixel_error: f64,
    #[serde(default = "default_true")]
    pub occlusion_culling: bool,
    pub adapter: Option<String>,
}

/// Parameters for rendering a contact sheet in memory (shared by CLI and MCP).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactSheetBytesRequest {
    #[serde(default = "default_contact_views")]
    pub views: Vec<String>,
    #[serde(default)]
    pub cell_size: Option<u32>,
    #[serde(default = "default_passes")]
    pub passes: Vec<RenderPass>,
    #[serde(default)]
    pub engine: RenderEngine,
    #[serde(default)]
    pub adapter: Option<String>,
}

/// Render one view and pass into PNG bytes using the same pipeline as `render.image`.
pub fn render_image_bytes(
    registry: &Registry,
    scene: &formora_core::scene::Scene,
    req: &ImageBytesRequest,
    default_side: u32,
    max_side: u32,
) -> Result<RenderedBytes> {
    let width = req.width.unwrap_or(default_side);
    let height = req.height.unwrap_or(default_side);
    let (buffer, meta) = render_image_buffer(
        registry,
        scene,
        width,
        height,
        req.view.as_deref(),
        &req.passes,
        req.engine,
        req.adapter.as_deref(),
        max_side,
        req.cluster_lod,
        req.pixel_error,
        req.occlusion_culling,
    )?;
    let png = buffer.encode_png()?;
    let mut summary = json!({
        "width": width,
        "height": height,
        "view": meta.view,
        "pass": meta.pass,
        "engine": meta.engine,
        "png_bytes": png.len(),
    });
    if let Some(gpu) = meta.gpu {
        summary["gpu"] = json!(gpu);
    }
    if let Some(near) = meta.near {
        summary["near"] = json!(near);
    }
    if let Some(far) = meta.far {
        summary["far"] = json!(far);
    }
    if let Some(object_ids) = meta.object_ids {
        summary["object_ids"] = json!(object_ids);
    }
    if let Some(stats) = meta.cluster_stats {
        summary["clusters_total"] = json!(stats.clusters_total);
        summary["clusters_drawn"] = json!(stats.clusters_drawn);
        summary["triangles_drawn"] = json!(stats.triangles_drawn);
    }
    Ok(RenderedBytes { png, summary })
}

/// Render a contact sheet into PNG bytes using the same pipeline as `render.contact_sheet`.
pub fn render_contact_sheet_bytes(
    registry: &Registry,
    scene: &formora_core::scene::Scene,
    req: &ContactSheetBytesRequest,
    default_max_side: u32,
    max_side: u32,
) -> Result<RenderedBytes> {
    let (columns, rows) = grid_dimensions(req.views.len().max(1));
    let cell_size = req
        .cell_size
        .unwrap_or_else(|| default_max_side / columns.max(rows));
    let (sheet, meta) = render_contact_sheet_buffer(
        registry,
        scene,
        &req.views,
        cell_size,
        &req.passes,
        req.engine,
        req.adapter.as_deref(),
        max_side,
        None,
    )?;
    let png = sheet.encode_png()?;
    let mut summary = json!({
        "width": meta.width,
        "height": meta.height,
        "cell_size": meta.cell_size,
        "columns": meta.columns,
        "rows": meta.rows,
        "views": meta.views,
        "pass": meta.pass,
        "engine": meta.engine,
        "png_bytes": png.len(),
    });
    if let Some(gpu) = meta.gpu {
        summary["gpu"] = json!(gpu);
    }
    if let Some(object_ids) = meta.object_ids {
        summary["object_ids"] = json!(object_ids);
    }
    Ok(RenderedBytes { png, summary })
}

struct ImageMeta {
    view: String,
    pass: RenderPass,
    engine: String,
    gpu: Option<String>,
    near: Option<f64>,
    far: Option<f64>,
    object_ids: Option<BTreeMap<String, String>>,
    cluster_stats: Option<crate::lod::gpu::ClusterLodStats>,
    warnings: Vec<Warning>,
}

#[allow(clippy::too_many_arguments)]
fn render_image_buffer(
    registry: &Registry,
    scene: &formora_core::scene::Scene,
    width: u32,
    height: u32,
    view: Option<&str>,
    passes: &[RenderPass],
    engine: RenderEngine,
    adapter: Option<&str>,
    max_side: u32,
    cluster_lod: bool,
    pixel_error: f64,
    occlusion_culling: bool,
) -> Result<(RasterBuffer, ImageMeta)> {
    check_size(
        [("width", width), ("height", height)],
        MIN_IMAGE_SIDE,
        max_side,
    )?;
    let pass = single_pass(passes)?;
    if cluster_lod {
        crate::lod::gpu::check_pixel_error(pixel_error)?;
    }
    let evaluated = registry.evaluate(scene)?;
    let view_spec = match view {
        Some(text) => ViewSpec::parse(text, "/view")?,
        None => match &evaluated.active_camera {
            Some(id) => ViewSpec::Camera(id.clone()),
            None => ViewSpec::Front,
        },
    };
    if cluster_lod {
        let lod_scene = crate::lod::gpu::prepare_cluster_lod_scene(&evaluated, scene)?;
        let camera = build_camera(
            &evaluated,
            lod_scene.bounds,
            &view_spec,
            width,
            height,
            "/view",
        )?;
        #[cfg_attr(not(feature = "preview"), allow(unused_mut))]
        let mut warnings = Vec::new();
        let (buffer, stats, used_engine, gpu_name) = match engine {
            RenderEngine::Cpu => {
                let (buf, st) = crate::lod::gpu::render_cluster_lod_cpu(
                    &lod_scene,
                    &camera,
                    width,
                    height,
                    pass,
                    pixel_error,
                    occlusion_culling,
                )?;
                (buf, st, "cpu", None)
            }
            RenderEngine::Gpu => {
                #[cfg(feature = "preview")]
                {
                    let (buf, st, name, fallback_warn) = crate::lod::gpu::render_cluster_lod_gpu(
                        &lod_scene,
                        &camera,
                        width,
                        height,
                        pass,
                        pixel_error,
                        occlusion_culling,
                    )?;
                    if fallback_warn {
                        warnings.push(Warning {
                            code: Code::RenderGpuCullingUnsupported,
                            message: "adapter lacks compute or indirect draw support for cluster culling; fell back to CPU selection".into(),
                            path: String::new(),
                        });
                    }
                    (buf, st, "gpu", Some(name))
                }
                #[cfg(not(feature = "preview"))]
                {
                    return Err(Error::new(
                        Code::RenderNoAdapter,
                        "",
                        "no GPU adapter is available in this build",
                    )
                    .hint("use --engine cpu or --engine auto, or build with --features preview"));
                }
            }
            RenderEngine::Auto => {
                #[cfg(feature = "preview")]
                {
                    match crate::lod::gpu::render_cluster_lod_gpu(
                        &lod_scene,
                        &camera,
                        width,
                        height,
                        pass,
                        pixel_error,
                        occlusion_culling,
                    ) {
                        Ok((buf, st, name, fallback_warn)) => {
                            if fallback_warn {
                                warnings.push(Warning {
                                    code: Code::RenderGpuCullingUnsupported,
                                    message: "adapter lacks compute or indirect draw support for cluster culling; fell back to CPU selection".into(),
                                    path: String::new(),
                                });
                            }
                            (buf, st, "gpu", Some(name))
                        }
                        Err(err) if err.code == Code::RenderNoAdapter => {
                            let (buf, st) = crate::lod::gpu::render_cluster_lod_cpu(
                                &lod_scene,
                                &camera,
                                width,
                                height,
                                pass,
                                pixel_error,
                                occlusion_culling,
                            )?;
                            (buf, st, "cpu", None)
                        }
                        Err(err) => return Err(err),
                    }
                }
                #[cfg(not(feature = "preview"))]
                {
                    let (buf, st) = crate::lod::gpu::render_cluster_lod_cpu(
                        &lod_scene,
                        &camera,
                        width,
                        height,
                        pass,
                        pixel_error,
                        occlusion_culling,
                    )?;
                    (buf, st, "cpu", None)
                }
            }
            RenderEngine::Path => {
                return Err(Error::new(
                    Code::RenderInvalidSetting,
                    "/cluster_lod",
                    "cluster_lod is not supported with engine=\"path\"",
                )
                .hint("use --engine auto, cpu, or gpu when --cluster-lod is enabled"));
            }
        };
        return Ok((
            buffer,
            ImageMeta {
                view: view_spec.canonical_name(),
                pass,
                engine: used_engine.into(),
                gpu: gpu_name,
                near: (pass == RenderPass::Depth).then_some(camera.near),
                far: (pass == RenderPass::Depth).then_some(camera.far),
                object_ids: (pass == RenderPass::ObjectId).then_some(lod_scene.object_ids),
                cluster_stats: Some(stats),
                warnings,
            },
        ));
    }
    render_evaluated_buffer(&evaluated, width, height, view, pass, engine, adapter)
}

fn render_evaluated_buffer(
    evaluated: &formora_core::evaluated::EvaluatedScene,
    width: u32,
    height: u32,
    view: Option<&str>,
    pass: RenderPass,
    engine: RenderEngine,
    adapter: Option<&str>,
) -> Result<(RasterBuffer, ImageMeta)> {
    let view_spec = match view {
        Some(text) => ViewSpec::parse(text, "/view")?,
        None => match &evaluated.active_camera {
            Some(id) => ViewSpec::Camera(id.clone()),
            None => ViewSpec::Front,
        },
    };
    let render_scene = prepare_scene(evaluated)?;
    let camera = build_camera(
        evaluated,
        render_scene.bounds,
        &view_spec,
        width,
        height,
        "/view",
    )?;
    let (gi_cfg, refl_cfg, fog_cfg) = crate::gi::active_effects(&render_scene);
    let any_effect = gi_cfg.is_some() || refl_cfg.is_some() || fog_cfg.is_some();
    if pass == RenderPass::Color && any_effect && engine != RenderEngine::Gpu {
        let hdr = crate::gi::render_linear_hdr_image(&render_scene, &camera, width, height)?;
        let data = linear_image_to_rgba8_srgb(&hdr);
        return Ok((
            RasterBuffer::Rgba8 {
                width,
                height,
                data,
            },
            ImageMeta {
                view: view_spec.canonical_name(),
                pass,
                engine: "cpu".into(),
                gpu: None,
                near: None,
                far: None,
                object_ids: None,
                cluster_stats: None,
                warnings: Vec::new(),
            },
        ));
    }

    let backend = ResolvedBackend::acquire(engine, adapter)?;
    let lens = match &view_spec {
        ViewSpec::Camera(id) => evaluated.camera_lens.get(id),
        _ => None,
    };
    let postfx_cfg =
        crate::postfx::PostFxConfig::from_settings(evaluated.render_settings.as_ref(), lens, false);
    let any_active = pass == RenderPass::Color
        && (postfx_cfg.taa.enabled
            || postfx_cfg.dof.enabled
            || (postfx_cfg.motion_blur.enabled && !postfx_cfg.subframe_accumulation)
            || (postfx_cfg.bloom.enabled && postfx_cfg.bloom.intensity > 0.0));
    let (buffer, engine_name, gpu_name) = if any_active {
        let mut frame = if postfx_cfg.taa.enabled {
            let n = postfx_cfg.taa.samples.max(1);
            let mut samples = Vec::with_capacity(n as usize);
            let mut base_frame: Option<crate::postfx::HdrFrame> = None;
            for i in 0..n {
                let jitter = crate::postfx::taa::halton_jitter(i);
                let f = crate::cpu_raster::rasterize_hdr_cpu(
                    &render_scene,
                    &camera,
                    width,
                    height,
                    jitter,
                );
                samples.push(f.color.clone());
                if base_frame.is_none() {
                    base_frame = Some(f);
                }
            }
            let mut combined = base_frame.expect("at least 1 TAA sample");
            combined.color = crate::postfx::taa::accumulate_taa(&samples);
            combined
        } else {
            crate::cpu_raster::rasterize_hdr_cpu(&render_scene, &camera, width, height, (0.0, 0.0))
        };
        let modified = crate::postfx::apply_pixel_postfx(&frame, &postfx_cfg);
        let only_bloom = !postfx_cfg.taa.enabled
            && !postfx_cfg.dof.enabled
            && (!postfx_cfg.motion_blur.enabled || postfx_cfg.subframe_accumulation);
        if only_bloom && modified.is_none() {
            // Bloom was a no-op (intensity == 0 or threshold >= max HDR value):
            // return the untouched backend render for byte-identical AC4 compliance.
            let buf = backend.render(&render_scene, &camera, width, height, pass)?;
            (buf, backend.engine_name().into(), backend.gpu_name())
        } else {
            if let Some(m) = modified {
                frame.color = m;
            }
            let data = crate::postfx::encode_srgb_rgba8(&frame.color);
            (
                RasterBuffer::Rgba8 {
                    width,
                    height,
                    data,
                },
                "cpu".into(),
                None,
            )
        }
    } else {
        let buf = backend.render(&render_scene, &camera, width, height, pass)?;
        (buf, backend.engine_name().into(), backend.gpu_name())
    };
    Ok((
        buffer,
        ImageMeta {
            view: view_spec.canonical_name(),
            pass,
            engine: engine_name,
            gpu: gpu_name,
            near: (pass == RenderPass::Depth).then_some(camera.near),
            far: (pass == RenderPass::Depth).then_some(camera.far),
            object_ids: (pass == RenderPass::ObjectId).then_some(render_scene.object_ids),
            cluster_stats: None,
            warnings: Vec::new(),
        },
    ))
}

struct ContactSheetMeta {
    width: u32,
    height: u32,
    cell_size: u32,
    columns: u32,
    rows: u32,
    views: Vec<String>,
    pass: RenderPass,
    engine: String,
    gpu: Option<String>,
    object_ids: Option<BTreeMap<String, String>>,
}

#[allow(clippy::too_many_arguments)]
fn render_contact_sheet_buffer(
    registry: &Registry,
    scene: &formora_core::scene::Scene,
    views: &[String],
    cell_size: u32,
    passes: &[RenderPass],
    engine: RenderEngine,
    adapter: Option<&str>,
    max_side: u32,
    output_check: Option<(&ExternalContext, &Path, bool)>,
) -> Result<(RasterBuffer, ContactSheetMeta)> {
    if views.is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "/views",
            "contact sheet requires at least 1 view",
        ));
    }
    if views.len() > MAX_CONTACT_SHEET_VIEWS {
        return Err(Error::new(
            Code::LimitExceeded,
            "/views",
            format!(
                "contact sheet has {} views and the limit is {MAX_CONTACT_SHEET_VIEWS}",
                views.len()
            ),
        ));
    }
    check_size(
        [("cell_size", cell_size), ("cell_size", cell_size)],
        MIN_IMAGE_SIDE,
        max_side,
    )?;
    let (columns, rows) = grid_dimensions(views.len());
    let width = columns.saturating_mul(cell_size);
    let height = rows.saturating_mul(cell_size);
    if width > max_side || height > max_side {
        return Err(Error::new(
            Code::RenderSizeLimit,
            "/cell_size",
            format!(
                "contact sheet size {width}x{height} exceeds the {max_side}x{max_side} pixel limit"
            ),
        )
        .hint("reduce cell_size or the number of views"));
    }
    let pass = single_pass(passes)?;
    let mut specs = Vec::with_capacity(views.len());
    for (i, text) in views.iter().enumerate() {
        specs.push(ViewSpec::parse(text, &format!("/views/{i}"))?);
    }
    if let Some((cx, output, overwrite)) = output_check {
        check_output_folder(cx, output, overwrite)?;
    }
    let evaluated = registry.evaluate(scene)?;
    let render_scene = prepare_scene(&evaluated)?;
    let mut cameras = Vec::with_capacity(specs.len());
    for (i, spec) in specs.iter().enumerate() {
        cameras.push(build_camera(
            &evaluated,
            render_scene.bounds,
            spec,
            cell_size,
            cell_size,
            &format!("/views/{i}"),
        )?);
    }
    let backend = ResolvedBackend::acquire(engine, adapter)?;
    let mut sheet = RasterBuffer::blank(width, height, pass);
    for (idx, camera) in cameras.iter().enumerate() {
        let cell = backend.render(&render_scene, camera, cell_size, cell_size, pass)?;
        let col = (idx as u32) % columns;
        let row = (idx as u32) / columns;
        cell.blit_into(&mut sheet, col * cell_size, row * cell_size);
    }
    Ok((
        sheet,
        ContactSheetMeta {
            width,
            height,
            cell_size,
            columns,
            rows,
            views: specs.iter().map(ViewSpec::canonical_name).collect(),
            pass,
            engine: backend.engine_name().into(),
            gpu: backend.gpu_name(),
            object_ids: (pass == RenderPass::ObjectId).then_some(render_scene.object_ids),
        },
    ))
}

fn default_path_threads() -> u32 {
    std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1)
        .clamp(1, 64)
}

fn is_exr_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exr"))
}

fn linear_image_to_rgba8_srgb(img: &exr_io::LinearImage) -> Vec<u8> {
    let pixels = (img.width as usize) * (img.height as usize);
    let mut out = vec![0u8; pixels * 4];
    for i in 0..pixels {
        let s = i * 4;
        for c in 0..3 {
            let lin = f64::from(img.data[s + c]).clamp(0.0, 1.0);
            let srgb = formora_core::image::linear_to_srgb(lin).clamp(0.0, 1.0);
            out[s + c] = libm::round(srgb * 255.0) as u8;
        }
        out[s + 3] = libm::round(f64::from(img.data[s + 3]).clamp(0.0, 1.0) * 255.0) as u8;
    }
    out
}

fn is_png_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
}

fn check_image_output_format(path: &Path) -> Result<exr_io::ImageFormat> {
    if is_exr_path(path) {
        Ok(exr_io::ImageFormat::Exr)
    } else if is_png_path(path) {
        Ok(exr_io::ImageFormat::Png)
    } else {
        Err(Error::new(
            Code::RenderUnsupportedFormat,
            "/output",
            format!("unsupported image output format for {:?}", path),
        )
        .hint("use an .exr or .png output filename"))
    }
}

fn build_path_multilayer_exr(
    out: &pathtracer::PathRenderOutput,
    passes: &[RenderPass],
) -> exr_io::MultiLayerExr {
    let w = out.image.width;
    let h = out.image.height;
    let n = (w as usize) * (h as usize);
    let mut layers = Vec::with_capacity(passes.len());
    for &p in passes {
        let layer = match p {
            RenderPass::Color => exr_io::ExrLayer {
                name: "color".into(),
                channels: vec![
                    exr_io::ExrChannelData {
                        name: "R".into(),
                        data: (0..n).map(|i| out.image.data[i * 4]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "G".into(),
                        data: (0..n).map(|i| out.image.data[i * 4 + 1]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "B".into(),
                        data: (0..n).map(|i| out.image.data[i * 4 + 2]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "A".into(),
                        data: (0..n).map(|i| out.image.data[i * 4 + 3]).collect(),
                    },
                ],
            },
            RenderPass::Depth => exr_io::ExrLayer {
                name: "depth".into(),
                channels: vec![exr_io::ExrChannelData {
                    name: "Z".into(),
                    data: out.depth.clone(),
                }],
            },
            RenderPass::Normal => {
                let nrm = out.aovs.normal.as_deref().unwrap_or(&[]);
                exr_io::ExrLayer {
                    name: "normal".into(),
                    channels: vec![
                        exr_io::ExrChannelData {
                            name: "X".into(),
                            data: nrm.iter().map(|v| v[0]).collect(),
                        },
                        exr_io::ExrChannelData {
                            name: "Y".into(),
                            data: nrm.iter().map(|v| v[1]).collect(),
                        },
                        exr_io::ExrChannelData {
                            name: "Z".into(),
                            data: nrm.iter().map(|v| v[2]).collect(),
                        },
                    ],
                }
            }
            RenderPass::Albedo => {
                let alb = out.aovs.albedo.as_deref().unwrap_or(&[]);
                exr_io::ExrLayer {
                    name: "albedo".into(),
                    channels: vec![
                        exr_io::ExrChannelData {
                            name: "R".into(),
                            data: alb.iter().map(|v| v[0]).collect(),
                        },
                        exr_io::ExrChannelData {
                            name: "G".into(),
                            data: alb.iter().map(|v| v[1]).collect(),
                        },
                        exr_io::ExrChannelData {
                            name: "B".into(),
                            data: alb.iter().map(|v| v[2]).collect(),
                        },
                    ],
                }
            }
            RenderPass::ObjectId => exr_io::ExrLayer {
                name: "object_id".into(),
                channels: vec![exr_io::ExrChannelData {
                    name: "ID".into(),
                    data: out.object_id.iter().map(|&id| id as f32).collect(),
                }],
            },
            RenderPass::Position => exr_io::ExrLayer {
                name: "position".into(),
                channels: vec![
                    exr_io::ExrChannelData {
                        name: "X".into(),
                        data: out.position.iter().map(|v| v[0]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "Y".into(),
                        data: out.position.iter().map(|v| v[1]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "Z".into(),
                        data: out.position.iter().map(|v| v[2]).collect(),
                    },
                ],
            },
            RenderPass::Direct => exr_io::ExrLayer {
                name: "direct".into(),
                channels: vec![
                    exr_io::ExrChannelData {
                        name: "R".into(),
                        data: out.direct.iter().map(|v| v[0]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "G".into(),
                        data: out.direct.iter().map(|v| v[1]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "B".into(),
                        data: out.direct.iter().map(|v| v[2]).collect(),
                    },
                ],
            },
            RenderPass::Indirect => exr_io::ExrLayer {
                name: "indirect".into(),
                channels: vec![
                    exr_io::ExrChannelData {
                        name: "R".into(),
                        data: out.indirect.iter().map(|v| v[0]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "G".into(),
                        data: out.indirect.iter().map(|v| v[1]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "B".into(),
                        data: out.indirect.iter().map(|v| v[2]).collect(),
                    },
                ],
            },
            RenderPass::Emission => exr_io::ExrLayer {
                name: "emission".into(),
                channels: vec![
                    exr_io::ExrChannelData {
                        name: "R".into(),
                        data: out.emission.iter().map(|v| v[0]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "G".into(),
                        data: out.emission.iter().map(|v| v[1]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "B".into(),
                        data: out.emission.iter().map(|v| v[2]).collect(),
                    },
                ],
            },
            RenderPass::Unlit | RenderPass::Wireframe => unreachable!(),
        };
        layers.push(layer);
    }
    exr_io::MultiLayerExr {
        width: w,
        height: h,
        layers,
    }
}

fn render_image(cx: &mut ExternalContext, input: RenderImage) -> Result<Image> {
    check_size(
        [("width", input.width), ("height", input.height)],
        MIN_IMAGE_SIDE,
        MAX_IMAGE_SIDE,
    )?;
    if cx.is_in_project(&input.output) {
        let message = "the output is in the project folder, where nothing else is written";
        return Err(Error::new(Code::InputInvalid, "/output", message)
            .hint("choose a place outside the project"));
    }
    let out_fmt = check_image_output_format(&input.output)?;
    crate::passes::validate_passes_for_engine(&input.passes, input.engine)?;
    if out_fmt == exr_io::ImageFormat::Png && input.passes.len() > 1 {
        return Err(Error::new(
            Code::RenderPassUnsupported,
            "/passes",
            "PNG supports only one render pass per call; use .exr for multi-layer output",
        )
        .hint("change --output to *.exr or pass a single value to --passes"));
    }
    let primary_pass = input.passes[0];
    let color_view = cx.scene()?.color_view.clone().unwrap_or_default();

    if let Some(cache_id) = input.cache.as_deref() {
        let frame = input.frame.ok_or_else(|| {
            Error::new(
                Code::InputInvalid,
                "/frame",
                "frame is required when cache is specified",
            )
        })?;
        check_output_folder(cx, &input.output, input.overwrite)?;
        let scene = cx.scene()?;
        let evaluated = load_cached_evaluated_scene(cx, scene, cache_id, frame, input.allow_stale)?;
        let (buffer, meta) = render_evaluated_buffer(
            &evaluated,
            input.width,
            input.height,
            input.view.as_deref(),
            primary_pass,
            input.engine,
            input.adapter.as_deref(),
        )?;
        buffer.write_png(&input.output)?;
        for warning in meta.warnings {
            cx.warn(warning);
        }
        return Ok(Image {
            output: input.output,
            width: input.width,
            height: input.height,
            view: meta.view,
            pass: meta.pass,
            engine: meta.engine,
            gpu: meta.gpu,
            near: meta.near,
            far: meta.far,
            object_ids: meta.object_ids,
            spp: None,
            max_bounces: None,
            seed: None,
            denoised: None,
            discarded_samples: None,
            clusters_total: meta.cluster_stats.map(|s| s.clusters_total),
            clusters_drawn: meta.cluster_stats.map(|s| s.clusters_drawn),
            triangles_drawn: meta.cluster_stats.map(|s| s.triangles_drawn),
        });
    }
    if input.frame.is_some() {
        return Err(Error::new(
            Code::InputInvalid,
            "/frame",
            "frame requires cache to be specified",
        ));
    }

    if input.engine == RenderEngine::Path {
        let settings = PathRenderSettings {
            spp: input.spp.unwrap_or(128),
            max_bounces: input.max_bounces.unwrap_or(8),
            seed: input.seed.unwrap_or(0),
            threads: input.threads.unwrap_or_else(default_path_threads),
            clamp_indirect: input.clamp_indirect,
            time_limit: input.time_limit,
        };
        settings.validate()?;
        check_output_folder(cx, &input.output, input.overwrite)?;
        let evaluated = cx.registry().evaluate(cx.scene()?)?;
        let view_spec = match input.view.as_deref() {
            Some(text) => ViewSpec::parse(text, "/view")?,
            None => match &evaluated.active_camera {
                Some(id) => ViewSpec::Camera(id.clone()),
                None => ViewSpec::Front,
            },
        };
        let render_scene = prepare_scene(&evaluated)?;
        let camera = build_camera(
            &evaluated,
            render_scene.bounds,
            &view_spec,
            input.width,
            input.height,
            "/view",
        )?;
        let pt_scene = PathTracerScene::from_evaluated(&evaluated)?;
        let mut out =
            pathtracer::render_path(&pt_scene, &camera, input.width, input.height, &settings)?;
        if out.discarded_samples > 0 {
            cx.warn(Warning {
                code: Code::RenderNonFiniteSample,
                message: format!(
                    "discarded {} non-finite (NaN/Inf) path samples",
                    out.discarded_samples
                ),
                path: String::new(),
            });
        }
        let has_obj_id = input.passes.contains(&RenderPass::ObjectId);
        let obj_ids = has_obj_id.then(|| out.object_ids.clone());
        if input.denoise {
            let (clean, _) = denoise_image(
                &out.image,
                out.aovs.albedo.as_deref(),
                out.aovs.normal.as_deref(),
                &DenoiseOptions::default(),
            )?;
            out.image = clean;
        }
        if out_fmt == exr_io::ImageFormat::Exr {
            if input.passes.len() == 1 && primary_pass == RenderPass::Color {
                let pixel_bytes = u64::from(input.width) * u64::from(input.height) * 40;
                let aovs = if pixel_bytes <= MAX_IMAGE_FILE_BYTES {
                    std::mem::take(&mut out.aovs)
                } else {
                    ExrAovs::default()
                };
                write_exr_f32_with_aovs(&input.output, &out.image, &aovs)?;
            } else {
                let ml = build_path_multilayer_exr(&out, &input.passes);
                exr_io::write_multilayer_exr(&input.output, &ml)?;
            }
        } else {
            let rgba_lin;
            let src = if primary_pass == RenderPass::Color {
                &out.image.data[..]
            } else {
                let ml = build_path_multilayer_exr(&out, &[primary_pass]);
                rgba_lin = layer_to_linear_rgba(&ml.layers[0], input.width, input.height)?;
                &rgba_lin[..]
            };
            let rgba8 = crate::passes::color::linear_rgba_to_display_rgba8(src, &color_view);
            write_rgba8_png(&input.output, "/output", input.width, input.height, &rgba8)?;
        }
        return Ok(Image {
            output: input.output,
            width: input.width,
            height: input.height,
            view: view_spec.canonical_name(),
            pass: primary_pass,
            engine: "path".into(),
            gpu: None,
            near: input
                .passes
                .contains(&RenderPass::Depth)
                .then_some(camera.near),
            far: input
                .passes
                .contains(&RenderPass::Depth)
                .then_some(camera.far),
            object_ids: obj_ids,
            spp: Some(settings.spp),
            max_bounces: Some(settings.max_bounces),
            seed: Some(settings.seed),
            denoised: Some(input.denoise),
            discarded_samples: Some(out.discarded_samples),
            clusters_total: None,
            clusters_drawn: None,
            triangles_drawn: None,
        });
    }

    check_output_folder(cx, &input.output, input.overwrite)?;
    let needs_float_aovs = out_fmt == exr_io::ImageFormat::Exr
        || matches!(primary_pass, RenderPass::Albedo | RenderPass::Position)
        || (primary_pass == RenderPass::Color && !color_view.is_default_standard());
    if needs_float_aovs {
        let evaluated = cx.registry().evaluate(cx.scene()?)?;
        let view_spec = match input.view.as_deref() {
            Some(text) => ViewSpec::parse(text, "/view")?,
            None => match &evaluated.active_camera {
                Some(id) => ViewSpec::Camera(id.clone()),
                None => ViewSpec::Front,
            },
        };
        let render_scene = prepare_scene(&evaluated)?;
        let camera = build_camera(
            &evaluated,
            render_scene.bounds,
            &view_spec,
            input.width,
            input.height,
            "/view",
        )?;
        let id_table = if out_fmt == exr_io::ImageFormat::Exr
            && input.passes.len() == 1
            && primary_pass == RenderPass::Color
        {
            let hdr = crate::gi::render_linear_hdr_image(
                &render_scene,
                &camera,
                input.width,
                input.height,
            )?;
            write_exr_f32_with_aovs(&input.output, &hdr, &ExrAovs::default())?;
            BTreeMap::new()
        } else {
            let (ml, id_table) = crate::passes::rasterize_aovs_cpu(
                &render_scene,
                &camera,
                input.width,
                input.height,
                &input.passes,
            );
            if out_fmt == exr_io::ImageFormat::Exr {
                exr_io::write_multilayer_exr(&input.output, &ml)?;
            } else {
                let rgba_lin = layer_to_linear_rgba(&ml.layers[0], input.width, input.height)?;
                let rgba8 =
                    crate::passes::color::linear_rgba_to_display_rgba8(&rgba_lin, &color_view);
                write_rgba8_png(&input.output, "/output", input.width, input.height, &rgba8)?;
            }
            id_table
        };
        return Ok(Image {
            output: input.output,
            width: input.width,
            height: input.height,
            view: view_spec.canonical_name(),
            pass: primary_pass,
            engine: "cpu".into(),
            gpu: None,
            near: input
                .passes
                .contains(&RenderPass::Depth)
                .then_some(camera.near),
            far: input
                .passes
                .contains(&RenderPass::Depth)
                .then_some(camera.far),
            object_ids: input
                .passes
                .contains(&RenderPass::ObjectId)
                .then_some(id_table),
            spp: None,
            max_bounces: None,
            seed: None,
            denoised: None,
            discarded_samples: None,
            clusters_total: None,
            clusters_drawn: None,
            triangles_drawn: None,
        });
    }

    let (buffer, meta) = if let Some(cache_id) = input.cache.as_deref() {
        let frame = input.frame.ok_or_else(|| {
            Error::new(
                Code::InputInvalid,
                "/frame",
                "frame is required when cache is specified",
            )
        })?;
        let scene = cx.scene()?;
        let evaluated = load_cached_evaluated_scene(cx, scene, cache_id, frame, input.allow_stale)?;
        render_evaluated_buffer(
            &evaluated,
            input.width,
            input.height,
            input.view.as_deref(),
            primary_pass,
            input.engine,
            input.adapter.as_deref(),
        )?
    } else {
        if input.frame.is_some() {
            return Err(Error::new(
                Code::InputInvalid,
                "/frame",
                "frame requires cache to be specified",
            ));
        }
        render_image_buffer(
            cx.registry(),
            cx.scene()?,
            input.width,
            input.height,
            input.view.as_deref(),
            &input.passes,
            input.engine,
            input.adapter.as_deref(),
            MAX_IMAGE_SIDE,
            input.cluster_lod,
            input.pixel_error,
            input.occlusion_culling,
        )?
    };
    buffer.write_png(&input.output)?;
    for warning in meta.warnings {
        cx.warn(warning);
    }
    Ok(Image {
        output: input.output,
        width: input.width,
        height: input.height,
        view: meta.view,
        pass: meta.pass,
        engine: meta.engine,
        gpu: meta.gpu,
        near: meta.near,
        far: meta.far,
        object_ids: meta.object_ids,
        spp: None,
        max_bounces: None,
        seed: None,
        denoised: None,
        discarded_samples: None,
        clusters_total: meta.cluster_stats.map(|s| s.clusters_total),
        clusters_drawn: meta.cluster_stats.map(|s| s.clusters_drawn),
        triangles_drawn: meta.cluster_stats.map(|s| s.triangles_drawn),
    })
}

fn load_cached_evaluated_scene(
    cx: &ExternalContext,
    scene: &formora_core::scene::Scene,
    cache_id: &str,
    frame: u32,
    allow_stale: bool,
) -> Result<formora_core::evaluated::EvaluatedScene> {
    use formora_core::sim_cache::{
        apply_channels_to_evaluated, cache_not_found, cache_stale, check_cache_id, decode_channel,
        frame_missing, is_manifest_stale, map_corrupt, parse_cache_asset_id,
    };
    check_cache_id(cache_id, "/cache")?;
    let manifest = scene
        .sim_caches
        .get(cache_id)
        .ok_or_else(|| cache_not_found(cache_id, "/cache"))?;
    if is_manifest_stale(scene, manifest) && !allow_stale {
        return Err(cache_stale(cache_id, "/cache"));
    }
    let frame_map = manifest
        .frames
        .get(&frame)
        .ok_or_else(|| frame_missing(cache_id, frame, "/frame"))?;
    let mut channels = Vec::new();
    for (ch_name, id_str) in frame_map {
        let path = format!("/frame/{ch_name}");
        let asset_id = parse_cache_asset_id(id_str, &path)?;
        let raw = cx.asset(&asset_id).map_err(|e| map_corrupt(&path, e))?;
        channels.push(decode_channel(&raw, &path)?);
    }
    let prev_channels = if frame > 0 {
        if let Some(prev_map) = manifest.frames.get(&(frame - 1)) {
            let mut list = Vec::new();
            for (ch_name, id_str) in prev_map {
                let path = format!("/frame/{ch_name}");
                let asset_id = parse_cache_asset_id(id_str, &path)?;
                let raw = cx.asset(&asset_id).map_err(|e| map_corrupt(&path, e))?;
                list.push(decode_channel(&raw, &path)?);
            }
            Some(list)
        } else {
            None
        }
    } else {
        None
    };
    let mut evaluated = cx.registry().evaluate(scene)?;
    apply_channels_to_evaluated(&mut evaluated, &channels, prev_channels.as_deref())?;
    for (id, cloud) in &mut evaluated.particles {
        if let Some(sys) = scene.particle_systems.get(id) {
            cloud.render_mode = Some(sys.render.mode);
            cloud.mesh_asset = sys.render.mesh_asset.clone();
            if cloud.colors.is_none() {
                if let Some(first) = sys.emitters.first() {
                    let c = [
                        first.color[0] as f32,
                        first.color[1] as f32,
                        first.color[2] as f32,
                        first.color[3] as f32,
                    ];
                    cloud.colors = Some(vec![c; cloud.positions.len()]);
                }
            }
        }
    }
    Ok(evaluated)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderContactSheet {
    /// The PNG file to write.
    #[schemars(length(min = 1))]
    output: PathBuf,
    /// Replace an existing output. Nothing in the project folder is ever replaced.
    #[serde(default)]
    overwrite: bool,
    /// 1 to 16 views: front, back, left, right, top, bottom, iso, or camera:<id>.
    #[serde(default = "default_contact_views")]
    views: Vec<String>,
    /// Width and height of each cell in pixels, from 16 to 8192 (default 512).
    #[serde(default = "default_cell_size")]
    cell_size: u32,
    /// Render pass to output. Writes one pass per call.
    #[serde(default = "default_passes")]
    passes: Vec<RenderPass>,
    /// Rendering backend: auto (GPU if available, else CPU), cpu, or gpu.
    #[serde(default)]
    engine: RenderEngine,
    /// GPU adapter selector: auto, software, hardware, or an enumerated adapter name substring. Defaults to FORMORA_ADAPTER or auto.
    #[serde(default)]
    adapter: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct ContactSheet {
    /// The PNG file.
    output: PathBuf,
    /// Total sheet width in pixels.
    width: u32,
    /// Total sheet height in pixels.
    height: u32,
    /// Width and height of each cell in pixels.
    cell_size: u32,
    /// Number of columns in the grid.
    columns: u32,
    /// Number of rows in the grid.
    rows: u32,
    /// Resolved views in grid order (row-major).
    views: Vec<String>,
    /// Rendered pass.
    pass: RenderPass,
    /// Engine that rendered the sheet: "cpu" or "gpu".
    engine: String,
    /// Graphics adapter name when rendered on GPU.
    #[serde(skip_serializing_if = "Option::is_none")]
    gpu: Option<String>,
    /// Map from "#rrggbb" color to EvaluatedScene element ID (present for object_id pass).
    #[serde(skip_serializing_if = "Option::is_none")]
    object_ids: Option<BTreeMap<String, String>>,
}

fn grid_dimensions(count: usize) -> (u32, u32) {
    let n = count as u32;
    let mut cols = 1u32;
    while cols * cols < n {
        cols += 1;
    }
    let rows = n.div_ceil(cols);
    (cols, rows)
}

fn render_contact_sheet(
    cx: &mut ExternalContext,
    input: RenderContactSheet,
) -> Result<ContactSheet> {
    let (sheet, meta) = render_contact_sheet_buffer(
        cx.registry(),
        cx.scene()?,
        &input.views,
        input.cell_size,
        &input.passes,
        input.engine,
        input.adapter.as_deref(),
        MAX_IMAGE_SIDE,
        Some((cx, &input.output, input.overwrite)),
    )?;
    sheet.write_png(&input.output)?;
    Ok(ContactSheet {
        output: input.output,
        width: meta.width,
        height: meta.height,
        cell_size: meta.cell_size,
        columns: meta.columns,
        rows: meta.rows,
        views: meta.views,
        pass: meta.pass,
        engine: meta.engine,
        gpu: meta.gpu,
        object_ids: meta.object_ids,
    })
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Backdrop {
    /// A sky that fades into haze below the horizon
    #[default]
    Sky,
    /// A plain dark background, with the light of the sky on the model
    Studio,
}

// The same values as the old command `render-glb`.
fn glb_width() -> u32 {
    1920
}
fn glb_height() -> u32 {
    1080
}
fn azimuth() -> f64 {
    -132.0
}
fn elevation() -> f64 {
    32.0
}
fn one() -> f64 {
    1.0
}
fn focal() -> f64 {
    42.0
}
fn sun_azimuth() -> f64 {
    135.0
}
fn sun_elevation() -> f64 {
    24.0
}
fn exposure() -> f64 {
    -0.25
}
fn yes() -> bool {
    true
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[cfg_attr(not(feature = "preview"), expect(dead_code, reason = "nothing draws"))]
struct RenderGlb {
    /// The GLB file to draw.
    #[schemars(length(min = 1))]
    file: PathBuf,
    /// The PNG file to write.
    #[schemars(length(min = 1))]
    output: PathBuf,
    /// Replace an existing output.
    #[serde(default)]
    overwrite: bool,
    /// Pixels, from 1 to 8192.
    #[serde(default = "glb_width")]
    width: u32,
    /// Pixels, from 1 to 8192.
    #[serde(default = "glb_height")]
    height: u32,
    /// Direction from the model to the camera in degrees: 0 is +X, 90 is +Y.
    #[serde(default = "azimuth")]
    #[schemars(range(min = -1e6, max = 1e6))]
    azimuth_degrees: f64,
    /// Height of the camera above the horizon in degrees.
    #[serde(default = "elevation")]
    #[schemars(range(min = -1e6, max = 1e6))]
    elevation_degrees: f64,
    /// Factor on the distance at which the model fits the image.
    #[serde(default = "one")]
    #[schemars(range(min = -1e6, max = 1e6))]
    distance_scale: f64,
    /// Focal length in millimetres, for a sensor 36 mm wide.
    #[serde(default = "focal")]
    #[schemars(range(min = -1e6, max = 1e6))]
    focal_mm: f64,
    /// Compass direction of the sun in degrees: 0 is +Y, 90 is +X.
    #[serde(default = "sun_azimuth")]
    #[schemars(range(min = -1e6, max = 1e6))]
    sun_azimuth_degrees: f64,
    /// Height of the sun above the horizon in degrees.
    #[serde(default = "sun_elevation")]
    #[schemars(range(min = -1e6, max = 1e6))]
    sun_elevation_degrees: f64,
    /// Factor on the light of the sun.
    #[serde(default = "one")]
    #[schemars(range(min = -1e6, max = 1e6))]
    sun_intensity: f64,
    /// Factor on the light of the sky.
    #[serde(default = "one")]
    #[schemars(range(min = -1e6, max = 1e6))]
    sky_strength: f64,
    /// Brightness of the image in stops.
    #[serde(default = "exposure")]
    #[schemars(range(min = -1e6, max = 1e6))]
    exposure: f64,
    /// Draw a wide water plane at z = -0.08 m.
    #[serde(default)]
    ocean_horizon: bool,
    /// Ignore very large meshes when the camera is placed.
    #[serde(default)]
    focus_core: bool,
    /// Darken corners and gaps (ambient occlusion).
    #[serde(default = "yes")]
    ssao: bool,
    /// What is behind the model.
    #[serde(default)]
    backdrop: Backdrop,
}

#[derive(Serialize, JsonSchema)]
struct GlbImage {
    /// The PNG file.
    output: PathBuf,
    /// Pixels.
    width: u32,
    /// Pixels.
    height: u32,
    /// The graphics adapter that drew the image.
    gpu: String,
    meshes: usize,
    primitives: usize,
    triangles: usize,
    textures: usize,
    /// From the camera to the center of the model, in metres.
    camera_distance: f32,
    /// How much of the image the model fills: 1 touches the border.
    max_ndc_fill: f32,
}

fn render_glb(_: &mut ExternalContext, input: RenderGlb) -> Result<GlbImage> {
    check_size([("width", input.width), ("height", input.height)], 1, 8192)?;
    if formora_core::files::same_file(&input.file, &input.output) {
        let message = "the output is the file to draw, which is never replaced";
        return Err(Error::new(Code::InputInvalid, "/output", message));
    }
    check_output(&input.output, input.overwrite)?;
    draw_glb(input)
}

#[cfg(feature = "preview")]
fn draw_glb(input: RenderGlb) -> Result<GlbImage> {
    use crate::pbr_renderer::{BackdropMode, RenderGlbOptions, glb::load_glb_file, gpu};
    let started = std::time::Instant::now();
    let options = RenderGlbOptions {
        width: input.width,
        height: input.height,
        azimuth_deg: input.azimuth_degrees as f32,
        elevation_deg: input.elevation_degrees as f32,
        dist_scale: input.distance_scale as f32,
        lens_mm: input.focal_mm as f32,
        sun_azim_deg: input.sun_azimuth_degrees as f32,
        sun_elev_deg: input.sun_elevation_degrees as f32,
        sun_intensity: input.sun_intensity as f32,
        sky_strength: input.sky_strength as f32,
        exposure: input.exposure as f32,
        ocean_horizon: input.ocean_horizon,
        focus_core: input.focus_core,
        ssao: input.ssao,
        backdrop: match input.backdrop {
            Backdrop::Sky => BackdropMode::Sky,
            Backdrop::Studio => BackdropMode::Studio,
        },
        ..Default::default()
    };
    let scene = load_glb_file(&input.file)
        .map_err(|error| Error::new(Code::RenderInputInvalid, "/file", error))?;
    let report = gpu::draw_glb_png(&scene, &input.output, &options, started)
        .map_err(|error| render_error(error, gpu::NO_ADAPTER))?;
    Ok(GlbImage {
        output: input.output,
        width: report.width,
        height: report.height,
        gpu: report.gpu,
        meshes: report.meshes,
        primitives: report.primitives,
        triangles: report.triangles,
        textures: report.textures,
        camera_distance: report.camera_distance,
        max_ndc_fill: report.max_ndc_fill,
    })
}

#[cfg(not(feature = "preview"))]
fn draw_glb(_: RenderGlb) -> Result<GlbImage> {
    unavailable()
}

// ---- render.info & render.settings ----

fn validate_adapter_exists(request: &crate::adapter::AdapterRequest) -> Result<()> {
    #[cfg(feature = "render")]
    {
        let instance = crate::adapter::primary_instance();
        crate::adapter::select_adapter(&instance, request, None)?;
        Ok(())
    }
    #[cfg(not(feature = "render"))]
    {
        Err(crate::adapter::no_adapter_error(request, &[]))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderInfoInput {
    /// GPU adapter selector: auto, software, hardware, or an enumerated adapter name substring. Defaults to FORMORA_ADAPTER or auto.
    #[serde(default)]
    adapter: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct InfoReport {
    adapters: Vec<Value>,
    default_engine: String,
    max_image_side: u32,
    hdr_format: String,
    passes: Vec<String>,
    requested_adapter: String,
    selected_adapter: Option<crate::adapter::SelectedAdapterReport>,
    available_adapters: Vec<String>,
}

fn render_info(_: &mut QueryContext, input: RenderInfoInput) -> Result<InfoReport> {
    let request = crate::adapter::resolve_adapter_request(input.adapter.as_deref());
    #[cfg(feature = "render")]
    {
        let instance = crate::adapter::primary_instance();
        let report = crate::core::gpu::inspect_adapters_with_instance(&instance);
        let available_adapters = crate::adapter::available_adapter_names(&instance);
        let selected_adapter = match crate::adapter::select_adapter(&instance, &request, None) {
            Ok(adapter) => Some(crate::adapter::adapter_to_selected_report(&adapter)),
            Err(_) if request.is_auto() => None,
            Err(err) => return Err(err),
        };
        let mut adapters = Vec::with_capacity(report.adapters.len());
        for a in report.adapters {
            adapters.push(
                serde_json::to_value(a)
                    .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?,
            );
        }
        Ok(InfoReport {
            adapters,
            default_engine: report.default_engine,
            max_image_side: report.max_image_side,
            hdr_format: report.hdr_format,
            passes: report.passes,
            requested_adapter: request.as_str().to_owned(),
            selected_adapter,
            available_adapters,
        })
    }
    #[cfg(not(feature = "render"))]
    {
        if !request.is_auto() {
            return Err(crate::adapter::no_adapter_error(&request, &[]));
        }
        Ok(InfoReport {
            adapters: Vec::new(),
            default_engine: "cpu".into(),
            max_image_side: MAX_IMAGE_SIDE,
            hdr_format: crate::core::INTERNAL_HDR_FORMAT_NAME.into(),
            passes: crate::core::SUPPORTED_PASSES
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            requested_adapter: request.as_str().to_owned(),
            selected_adapter: None,
            available_adapters: Vec::new(),
        })
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TaaPatch {
    /// Enable TAA sub-pixel jitter accumulation. Defaults to true when this object is provided.
    #[serde(default)]
    enabled: Option<bool>,
    /// Number of Halton (2, 3) sub-pixel samples (1..=256).
    #[serde(default)]
    samples: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BloomPatch {
    /// Enable bright-pass bloom. Defaults to true when this object is provided.
    #[serde(default)]
    enabled: Option<bool>,
    /// Additive bloom intensity (finite, >= 0.0).
    #[serde(default)]
    intensity: Option<f64>,
    /// Linear HDR luminance threshold (finite, >= 0.0).
    #[serde(default)]
    threshold: Option<f64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TogglePatch {
    /// Enable or disable this effect. Defaults to true when this object is provided.
    #[serde(default)]
    enabled: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderSettingsInput {
    /// Quality preset: low, medium, high, or ultra.
    #[serde(default)]
    quality: Option<RenderQuality>,
    /// Exposure offset in EV stops (-20.0 to 20.0).
    #[serde(default)]
    exposure: Option<f64>,
    /// Enable screen-space ambient occlusion when supported.
    #[serde(default)]
    ssao: Option<bool>,
    /// Enable directional shadows when supported.
    #[serde(default)]
    shadows: Option<bool>,
    /// Real-time irradiance probe grid GI settings (partial update).
    #[serde(default)]
    gi: Option<formora_core::gi_settings::GiSettingsPatch>,
    /// Real-time screen-space reflection settings (partial update).
    #[serde(default)]
    reflections: Option<formora_core::gi_settings::ReflectionSettingsPatch>,
    /// Real-time exponential height and froxel volumetric fog settings (partial update).
    #[serde(default)]
    fog: Option<formora_core::gi_settings::FogSettingsPatch>,
    /// Temporal Anti-Aliasing settings.
    #[serde(default)]
    taa: Option<TaaPatch>,
    /// Bright-pass bloom settings.
    #[serde(default)]
    bloom: Option<BloomPatch>,
    /// Thin-lens depth-of-field settings.
    #[serde(default)]
    dof: Option<TogglePatch>,
    /// Velocity-based motion blur settings.
    #[serde(default)]
    motion_blur: Option<TogglePatch>,
}

fn render_settings(cx: &mut EditContext, input: RenderSettingsInput) -> Result<RenderSettings> {
    if let Some(exposure) = input.exposure {
        if !exposure.is_finite() || !(-20.0..=20.0).contains(&exposure) {
            return Err(Error::new(
                Code::InputInvalid,
                "/exposure",
                format!("exposure must be finite and between -20 and 20, not {exposure}"),
            ));
        }
    }
    let mut settings = cx.scene().render_settings.clone().unwrap_or_default();
    if let Some(q) = input.quality {
        settings.quality = q;
    }
    if let Some(e) = input.exposure {
        settings.exposure = e;
    }
    if let Some(s) = input.ssao {
        settings.ssao = s;
    }
    if let Some(sh) = input.shadows {
        settings.shadows = sh;
    }
    if let Some(patch) = &input.gi {
        let mut gi = settings.gi.clone().unwrap_or_default();
        gi.apply_patch(patch);
        gi.validate_error()?;
        settings.gi = Some(gi);
    }
    if let Some(patch) = &input.reflections {
        let mut refl = settings.reflections.clone().unwrap_or_default();
        refl.apply_patch(patch);
        refl.validate_error()?;
        settings.reflections = Some(refl);
    }
    if let Some(patch) = &input.fog {
        let mut fog = settings.fog.clone().unwrap_or_default();
        fog.apply_patch(patch);
        fog.validate_error()?;
        settings.fog = Some(fog);
    }
    if let Some(patch) = input.taa {
        let mut taa = settings.taa.clone().unwrap_or_default();
        taa.enabled = patch.enabled.unwrap_or(true);
        if let Some(samples) = patch.samples {
            taa.samples = samples;
        }
        taa.validate()?;
        settings.taa = Some(taa);
    }
    if let Some(patch) = input.bloom {
        let mut bloom = settings.bloom.clone().unwrap_or_default();
        bloom.enabled = patch.enabled.unwrap_or(true);
        if let Some(intensity) = patch.intensity {
            bloom.intensity = intensity;
        }
        if let Some(threshold) = patch.threshold {
            bloom.threshold = threshold;
        }
        bloom.validate()?;
        settings.bloom = Some(bloom);
    }
    if let Some(patch) = input.dof {
        settings.dof = Some(DofSettings {
            enabled: patch.enabled.unwrap_or(true),
        });
    }
    if let Some(patch) = input.motion_blur {
        settings.motion_blur = Some(MotionBlurSettings {
            enabled: patch.enabled.unwrap_or(true),
        });
    }
    cx.scene_mut().render_settings = Some(settings.clone());
    Ok(settings)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CameraSetInput {
    /// Existing camera entity ID.
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Lens focal length in millimetres (finite, > 0.0).
    #[serde(default)]
    focal_mm: Option<f64>,
    /// Relative aperture f-number (finite, > 0.0).
    #[serde(default)]
    f_stop: Option<f64>,
    /// Focus distance in metres (finite, > focal_mm / 1000.0).
    #[serde(default)]
    focus_m: Option<f64>,
    /// Shutter angle in degrees (finite, 0.0..=360.0).
    #[serde(default)]
    shutter_degrees: Option<f64>,
    /// Horizontal sensor width in millimetres (finite, > 0.0). Defaults to 36.0 mm.
    #[serde(default)]
    sensor_width_mm: Option<f64>,
}

fn camera_set(cx: &mut EditContext, input: CameraSetInput) -> Result<CameraLens> {
    let scene = cx.scene();
    match scene.entities.get(&input.id).map(|e| &e.content) {
        Some(EntityKind::Camera { .. }) => {}
        Some(_) => {
            return Err(Error::new(
                Code::InputInvalid,
                "/id",
                format!("entity \"{}\" is not a camera", input.id),
            )
            .hint("pass the ID of a camera entity"));
        }
        None => {
            return Err(Error::new(
                Code::CameraNotFound,
                "/id",
                format!("camera \"{}\" does not exist", input.id),
            )
            .hint("create the camera with scene.create before calling camera.set"));
        }
    }
    let mut lens = scene
        .camera_lens
        .get(&input.id)
        .cloned()
        .unwrap_or_default();
    if let Some(v) = input.focal_mm {
        lens.focal_mm = v;
    }
    if let Some(v) = input.f_stop {
        lens.f_stop = v;
    }
    if let Some(v) = input.focus_m {
        lens.focus_m = v;
    }
    if let Some(v) = input.shutter_degrees {
        lens.shutter_degrees = v;
    }
    if let Some(v) = input.sensor_width_mm {
        lens.sensor_width_mm = v;
    }
    lens.validate()?;
    cx.scene_mut().camera_lens.insert(input.id, lens.clone());
    Ok(lens)
}

// ---- material projects ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

/// One JSON Schema for each document of a material project.
#[derive(Serialize, JsonSchema)]
struct Schemas(Value);

fn material_schema(_: &mut QueryContext, _: Nothing) -> Result<Schemas> {
    Ok(Schemas(project::schemas()))
}

/// The code of a receipt has its domain before it.
fn receipt(receipt: Receipt) -> Result<Success> {
    let Failure {
        code,
        stage,
        message,
        observed_project_sha256,
        ..
    } = match receipt {
        Receipt::Success(success) => return Ok(*success),
        Receipt::Failure(failure) => failure,
    };
    let path = match stage.as_str() {
        // The schema has checked everything else about the request.
        "request" | "project_hash" => "/expected_project_sha256",
        "sample" => "/samples",
        "stage_output" | "save" => "/output",
        _ => "/file",
    };
    let observed = observed_project_sha256
        .map(|digest| format!(" (observed project SHA-256 {digest})"))
        .unwrap_or_default();
    let message = format!("{stage}: {message}{observed}");
    Err(Error::new(material_code(code), path, message))
}

fn material_code(code: project::ErrorCode) -> Code {
    let name = json!(code);
    let name = format!("material.{}", name.as_str().unwrap_or_default());
    Code::from_name(&name).expect("a test finds every code of a receipt")
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Inspect {
    /// The project.json of a material project.
    #[schemars(length(min = 1))]
    file: PathBuf,
    /// SHA-256 of the exact bytes of that file: 64 lowercase hexadecimal digits.
    #[schemars(length(equal = 64))]
    expected_project_sha256: String,
}

fn material_inspect(_: &mut QueryContext, input: Inspect) -> Result<Success> {
    receipt(project::inspect(project::InspectRequest {
        project: input.file,
        expected_project_sha256: input.expected_project_sha256,
    }))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Sample {
    /// The project.json of a material project.
    #[schemars(length(min = 1))]
    file: PathBuf,
    /// SHA-256 of the exact bytes of that file: 64 lowercase hexadecimal digits.
    #[schemars(length(equal = 64))]
    expected_project_sha256: String,
    /// The points: an entity, a face of its mesh, and u and v in texture space.
    #[schemars(length(min = 1))]
    samples: Vec<Query>,
}

fn material_sample(_: &mut QueryContext, input: Sample) -> Result<Success> {
    receipt(project::sample(project::SampleRequest {
        project: input.file,
        expected_project_sha256: input.expected_project_sha256,
        samples: input.samples,
    }))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Import {
    /// The project.json of a material project.
    #[schemars(length(min = 1))]
    file: PathBuf,
    /// SHA-256 of the exact bytes of that file: 64 lowercase hexadecimal digits.
    #[schemars(length(equal = 64))]
    expected_project_sha256: String,
    /// The folder to make. It must not exist.
    #[schemars(length(min = 1))]
    output: PathBuf,
}

fn material_import(_: &mut ExternalContext, input: Import) -> Result<Success> {
    receipt(project::import(project::ImportRequest {
        project: input.file,
        expected_project_sha256: input.expected_project_sha256,
        output: input.output,
    }))
}

// ---- diff.images ----

fn diff_images(_: &mut QueryContext, input: DiffImages) -> Result<ImageDiff> {
    image_diff::compare_pngs(&input.a, &input.b, input.tolerance)
}

// ---- material node graphs ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MaterialCreateInput {
    /// New material ID: 1 to 128 of A-Z a-z 0-9 _ -
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Shading model (`layered`).
    #[serde(default)]
    model: MaterialModel,
}

#[derive(Serialize, JsonSchema)]
struct MaterialTargetOutput {
    id: String,
    model: MaterialModel,
}

fn material_create(
    cx: &mut EditContext,
    input: MaterialCreateInput,
) -> Result<MaterialTargetOutput> {
    check_new_id("/id", &input.id)?;
    let scene = cx.scene();
    if scene.materials.contains_key(&input.id) || scene.material_graphs.contains_key(&input.id) {
        return Err(Error::new(
            Code::MaterialExists,
            "/id",
            format!("material \"{}\" already exists", input.id),
        ));
    }
    let graph = default_layered_graph();
    let def = MaterialDef::Graph {
        model: input.model,
        graph: graph.clone(),
    };
    let mut temp_graphs = BTreeMap::new();
    temp_graphs.insert(input.id.clone(), def.clone());
    let resolved = resolve_material(&BTreeMap::new(), &temp_graphs, &input.id)?;
    let summary = legacy_summary(&resolved);
    let scene = cx.scene_mut();
    scene.materials.insert(input.id.clone(), summary);
    scene.material_graphs.insert(input.id.clone(), def);
    Ok(MaterialTargetOutput {
        id: input.id,
        model: input.model,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MaterialSetGraphInput {
    /// Existing material ID whose graph will be replaced.
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Node definitions keyed by node ID (maximum 256 nodes).
    #[serde(default)]
    nodes: BTreeMap<String, GraphNode>,
    /// Output channel connections for layered PBR.
    #[serde(default)]
    outputs: MaterialOutputs,
    /// Reusable function subgraphs callable via `call` nodes (maximum call depth 8).
    #[serde(default)]
    functions: BTreeMap<String, GraphFunction>,
}

#[derive(Serialize, JsonSchema)]
struct MaterialSetGraphOutput {
    id: String,
    node_count: usize,
    function_count: usize,
    parameter_count: usize,
}

fn material_set_graph(
    cx: &mut EditContext,
    input: MaterialSetGraphInput,
) -> Result<MaterialSetGraphOutput> {
    let scene = cx.scene();
    if !scene.materials.contains_key(&input.id) && !scene.material_graphs.contains_key(&input.id) {
        return Err(Error::new(
            Code::MaterialNotFound,
            "/id",
            format!("material \"{}\" does not exist", input.id),
        )
        .hint("create it with material.create or material.set"));
    }
    let model = match scene.material_graphs.get(&input.id) {
        Some(MaterialDef::Graph { model, .. }) => *model,
        _ => MaterialModel::Layered,
    };
    let graph = MaterialGraph {
        nodes: input.nodes,
        outputs: input.outputs,
        functions: input.functions,
    };
    let validated = validate_graph(&graph)?;
    let node_count = graph.nodes.len()
        + graph
            .functions
            .values()
            .map(|f| f.nodes.len())
            .sum::<usize>();
    let function_count = graph.functions.len();
    let parameter_count = validated.parameters.len();
    let def = MaterialDef::Graph { model, graph };
    let mut trial_graphs = scene.material_graphs.clone();
    trial_graphs.insert(input.id.clone(), def.clone());
    let resolved = resolve_material(&scene.materials, &trial_graphs, &input.id)?;
    let summary = legacy_summary(&resolved);
    let mut updated_summaries = vec![(input.id.clone(), summary)];
    // Trial-resolve every instance before mutating the scene so breaking a child returns
    // `material.unknown_parameter` / `material.type_mismatch` instead of `scene.invalid`.
    for (other_id, other_def) in &trial_graphs {
        if other_id != &input.id && matches!(other_def, MaterialDef::Instance { .. }) {
            let child_resolved = resolve_material(&scene.materials, &trial_graphs, other_id)?;
            updated_summaries.push((other_id.clone(), legacy_summary(&child_resolved)));
        }
    }
    let scene = cx.scene_mut();
    for (mat_id, mat_summary) in updated_summaries {
        scene.materials.insert(mat_id, mat_summary);
    }
    scene.material_graphs.insert(input.id.clone(), def);
    Ok(MaterialSetGraphOutput {
        id: input.id,
        node_count,
        function_count,
        parameter_count,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MaterialInstanceInput {
    /// New material instance ID: 1 to 128 of A-Z a-z 0-9 _ -
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Parent material ID (graph, instance, or legacy material).
    #[schemars(length(min = 1, max = 128))]
    parent: String,
    /// Parameter overrides keyed by parameter name declared in the parent graph.
    #[serde(default)]
    params: BTreeMap<String, ParamValue>,
}

#[derive(Serialize, JsonSchema)]
struct MaterialInstanceOutput {
    id: String,
    parent: String,
    overridden: Vec<String>,
}

fn material_instance(
    cx: &mut EditContext,
    input: MaterialInstanceInput,
) -> Result<MaterialInstanceOutput> {
    check_new_id("/id", &input.id)?;
    let scene = cx.scene();
    if scene.materials.contains_key(&input.id) || scene.material_graphs.contains_key(&input.id) {
        return Err(Error::new(
            Code::MaterialExists,
            "/id",
            format!("material \"{}\" already exists", input.id),
        ));
    }
    if !scene.materials.contains_key(&input.parent)
        && !scene.material_graphs.contains_key(&input.parent)
    {
        return Err(Error::new(
            Code::MaterialNotFound,
            "/parent",
            format!("parent material \"{}\" does not exist", input.parent),
        ));
    }
    let def = MaterialDef::Instance {
        parent: input.parent.clone(),
        params: input.params.clone(),
    };
    let mut trial_graphs = scene.material_graphs.clone();
    trial_graphs.insert(input.id.clone(), def.clone());
    let resolved = resolve_material(&scene.materials, &trial_graphs, &input.id)?;
    let summary = legacy_summary(&resolved);
    let overridden: Vec<String> = input.params.keys().cloned().collect();
    let scene = cx.scene_mut();
    scene.materials.insert(input.id.clone(), summary);
    scene.material_graphs.insert(input.id.clone(), def);
    Ok(MaterialInstanceOutput {
        id: input.id,
        parent: input.parent,
        overridden,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MaterialCompileInput {
    /// Material ID to compile.
    #[schemars(length(min = 1, max = 128))]
    id: String,
}

fn material_compile(
    cx: &mut QueryContext,
    input: MaterialCompileInput,
) -> Result<CompiledMaterial> {
    let scene = cx.scene()?;
    material_graph::compile_material(&scene.materials, &scene.material_graphs, &input.id)
}

fn default_eval_normal() -> [f64; 3] {
    [0.0, 0.0, 1.0]
}

fn default_eval_vcol() -> [f64; 4] {
    [1.0, 1.0, 1.0, 1.0]
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MaterialEvaluateInput {
    /// Material ID to evaluate.
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Texture coordinates `[u, v]`.
    #[serde(default)]
    uv: [f64; 2],
    /// World-space surface position in metres (Z up).
    #[serde(default)]
    position: [f64; 3],
    /// Surface normal vector (Z up).
    #[serde(default = "default_eval_normal")]
    normal: [f64; 3],
    /// Linear RGBA vertex color.
    #[serde(default = "default_eval_vcol")]
    vertex_color: [f64; 4],
}

#[derive(Serialize, JsonSchema)]
struct MaterialEvaluateOutput {
    id: String,
    base_color: [f64; 3],
    metallic: f64,
    roughness: f64,
    ior: f64,
    normal: [f64; 3],
    emission: [f64; 3],
    opacity: f64,
    coat: f64,
    coat_roughness: f64,
    sheen: f64,
    transmission: f64,
}

fn material_evaluate(
    cx: &mut QueryContext,
    input: MaterialEvaluateInput,
) -> Result<MaterialEvaluateOutput> {
    let scene = cx.scene()?;
    let ctx = EvalContext {
        uv: input.uv,
        position: input.position,
        normal: input.normal,
        vertex_color: input.vertex_color,
    };
    let ev = material_graph::eval::evaluate_material_with_textures(
        &scene.materials,
        &scene.material_graphs,
        &scene.textures,
        &input.id,
        &ctx,
    )?;
    Ok(MaterialEvaluateOutput {
        id: input.id,
        base_color: ev.base_color,
        metallic: ev.metallic,
        roughness: ev.roughness,
        ior: ev.ior,
        normal: ev.normal,
        emission: ev.emission,
        opacity: ev.opacity,
        coat: ev.coat,
        coat_roughness: ev.coat_roughness,
        sheen: ev.sheen,
        transmission: ev.transmission,
    })
}

// ---- physical lights & environment (#150) ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum LightTypeParam {
    Directional,
    Point,
    Spot,
    Area,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LightAddInput {
    /// Unique light ID (1 to 128 of A-Z a-z 0-9 _ -).
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Light type: directional, point, spot, or area.
    #[serde(rename = "type")]
    light_type: LightTypeParam,
    /// Linear RGB color tint (each component >= 0). Defaults to [1, 1, 1].
    color: Option<[f64; 3]>,
    /// World-space position in metres (Z up; unused for directional).
    position: Option<[f64; 3]>,
    /// Travel direction vector for directional, spot, or area lights.
    direction: Option<[f64; 3]>,
    /// Surface irradiance at normal incidence in W/m^2 (directional only).
    irradiance: Option<f64>,
    /// Total radiant power in watts (point, spot, area).
    power: Option<f64>,
    /// Optional smooth cutoff distance in metres (> 0).
    range: Option<f64>,
    /// Full outer cone angle in degrees (spot only, 1..=179).
    spot_angle_degrees: Option<f64>,
    /// Optional full inner cone angle in degrees (spot only, 0..=spot_angle_degrees).
    inner_angle_degrees: Option<f64>,
    /// Area emitter shape (area only: rect or disk).
    shape: Option<formora_core::lighting::AreaShape>,
    /// Width (rect) or diameter (disk) in metres (area only, > 0).
    width: Option<f64>,
    /// Height (rect) in metres (area only, > 0).
    height: Option<f64>,
    /// Whether this light casts shadows (default true, max 16 per scene).
    cast_shadows: Option<bool>,
    /// Slope-scaled depth bias (default 0.002).
    shadow_bias: Option<f64>,
    /// Normal offset bias in metres (default 0.015).
    normal_bias: Option<f64>,
    /// PCF/PCSS filter radius in texels (default 1.5).
    shadow_softness: Option<f64>,
    /// Enable variable-penumbra soft shadows (PCSS-like).
    soft_shadows: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LightSetInput {
    /// Existing light ID to update.
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Optional new light type (`directional`, `point`, `spot`, or `area`).
    #[serde(rename = "type")]
    light_type: Option<LightTypeParam>,
    /// Linear RGB color tint (each component >= 0).
    color: Option<[f64; 3]>,
    /// World-space position in metres (Z up; unused for directional).
    position: Option<[f64; 3]>,
    /// Travel direction vector for directional, spot, or area lights.
    direction: Option<[f64; 3]>,
    /// Surface irradiance at normal incidence in W/m^2 (directional only).
    irradiance: Option<f64>,
    /// Total radiant power in watts (point, spot, area).
    power: Option<f64>,
    /// Optional smooth cutoff distance in metres (> 0).
    range: Option<f64>,
    /// Full outer cone angle in degrees (spot only, 1..=179).
    spot_angle_degrees: Option<f64>,
    /// Optional full inner cone angle in degrees (spot only, 0..=spot_angle_degrees).
    inner_angle_degrees: Option<f64>,
    /// Area emitter shape (area only: rect or disk).
    shape: Option<formora_core::lighting::AreaShape>,
    /// Width (rect) or diameter (disk) in metres (area only, > 0).
    width: Option<f64>,
    /// Height (rect) in metres (area only, > 0).
    height: Option<f64>,
    /// Whether this light casts shadows (max 16 shadow-casting lights per scene).
    cast_shadows: Option<bool>,
    /// Slope-scaled depth bias (>= 0).
    shadow_bias: Option<f64>,
    /// Normal offset bias in metres (>= 0).
    normal_bias: Option<f64>,
    /// PCF/PCSS filter radius in texels (>= 0).
    shadow_softness: Option<f64>,
    /// Enable variable-penumbra soft shadows (PCSS-like).
    soft_shadows: Option<bool>,
}

#[derive(Serialize, JsonSchema)]
struct LightOutput {
    id: String,
    light: formora_core::lighting::LightDef,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EnvironmentSetInput {
    /// Image asset ID in the project for HDRI equirectangular lighting.
    texture: Option<String>,
    /// Solid linear RGB radiance color.
    color: Option<[f64; 3]>,
    /// Azimuthal rotation around +Z in degrees.
    rotation_degrees: Option<f64>,
    /// Linear radiance multiplier (>= 0).
    strength: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
struct EnvironmentOutput {
    environment: formora_core::lighting::EnvironmentDef,
}

#[allow(clippy::too_many_arguments)]
fn check_light_type_fields(
    light_type: LightTypeParam,
    direction: bool,
    irradiance: bool,
    power: bool,
    range: bool,
    spot_angle_degrees: bool,
    inner_angle_degrees: bool,
    shape: bool,
    width: bool,
    height: bool,
) -> Result<()> {
    let bad = |field: &str, expected: &str| {
        Err(Error::new(
            Code::LightInvalidValue,
            format!("/{field}"),
            format!("field \"{field}\" is only valid for {expected} lights"),
        ))
    };
    match light_type {
        LightTypeParam::Directional => {
            if power {
                return bad("power", "point, spot, or area");
            }
            if range {
                return bad("range", "point, spot, or area");
            }
            if spot_angle_degrees {
                return bad("spot_angle_degrees", "spot");
            }
            if inner_angle_degrees {
                return bad("inner_angle_degrees", "spot");
            }
            if shape {
                return bad("shape", "area");
            }
            if width {
                return bad("width", "area");
            }
            if height {
                return bad("height", "area");
            }
        }
        LightTypeParam::Point => {
            if direction {
                return bad("direction", "directional, spot, or area");
            }
            if irradiance {
                return bad("irradiance", "directional");
            }
            if spot_angle_degrees {
                return bad("spot_angle_degrees", "spot");
            }
            if inner_angle_degrees {
                return bad("inner_angle_degrees", "spot");
            }
            if shape {
                return bad("shape", "area");
            }
            if width {
                return bad("width", "area");
            }
            if height {
                return bad("height", "area");
            }
        }
        LightTypeParam::Spot => {
            if irradiance {
                return bad("irradiance", "directional");
            }
            if shape {
                return bad("shape", "area");
            }
            if width {
                return bad("width", "area");
            }
            if height {
                return bad("height", "area");
            }
        }
        LightTypeParam::Area => {
            if irradiance {
                return bad("irradiance", "directional");
            }
            if spot_angle_degrees {
                return bad("spot_angle_degrees", "spot");
            }
            if inner_angle_degrees {
                return bad("inner_angle_degrees", "spot");
            }
        }
    }
    Ok(())
}

fn light_add(cx: &mut EditContext, input: LightAddInput) -> Result<LightOutput> {
    use formora_core::lighting::{
        AreaShape, LightDef, LightKind, MAX_LIGHTS, MAX_SHADOW_LIGHTS, validate_light,
    };
    check_new_id("/id", &input.id)?;
    check_light_type_fields(
        input.light_type,
        input.direction.is_some(),
        input.irradiance.is_some(),
        input.power.is_some(),
        input.range.is_some(),
        input.spot_angle_degrees.is_some(),
        input.inner_angle_degrees.is_some(),
        input.shape.is_some(),
        input.width.is_some(),
        input.height.is_some(),
    )?;
    let scene = cx.scene();
    if scene.lights.contains_key(&input.id) {
        return Err(Error::new(
            Code::InputInvalid,
            "/id",
            format!("light \"{}\" already exists", input.id),
        )
        .hint("use light.set to modify an existing light"));
    }
    if scene.lights.len() >= MAX_LIGHTS {
        return Err(Error::new(
            Code::LightLimitExceeded,
            "/id",
            format!("scene already has {MAX_LIGHTS} lights (maximum {MAX_LIGHTS})"),
        )
        .hint("remove an existing light before adding another"));
    }
    let cast_shadows = input.cast_shadows.unwrap_or(true);
    let shadow_count = scene.lights.values().filter(|l| l.cast_shadows).count();
    if cast_shadows && shadow_count >= MAX_SHADOW_LIGHTS {
        return Err(Error::new(
            Code::LightLimitExceeded,
            "/cast_shadows",
            format!("scene already has {MAX_SHADOW_LIGHTS} shadow-casting lights (maximum {MAX_SHADOW_LIGHTS})"),
        )
        .hint("set cast_shadows to false on this or another light"));
    }

    let kind = match input.light_type {
        LightTypeParam::Directional => LightKind::Directional {
            irradiance: input.irradiance.unwrap_or(1.0),
            direction: input.direction.unwrap_or([0.0, 0.0, -1.0]),
        },
        LightTypeParam::Point => LightKind::Point {
            power: input.power.unwrap_or(100.0),
            range: input.range,
        },
        LightTypeParam::Spot => LightKind::Spot {
            power: input.power.unwrap_or(100.0),
            direction: input.direction.unwrap_or([0.0, 0.0, -1.0]),
            spot_angle_degrees: input.spot_angle_degrees.unwrap_or(45.0),
            inner_angle_degrees: input.inner_angle_degrees,
            range: input.range,
        },
        LightTypeParam::Area => LightKind::Area {
            power: input.power.unwrap_or(100.0),
            direction: input.direction.unwrap_or([0.0, 0.0, -1.0]),
            shape: input.shape.unwrap_or(AreaShape::Rect),
            width: input.width.unwrap_or(1.0),
            height: input.height.unwrap_or(1.0),
            range: input.range,
        },
    };
    let light = LightDef {
        kind,
        color: input.color.unwrap_or([1.0, 1.0, 1.0]),
        position: input.position.unwrap_or([0.0, 0.0, 0.0]),
        cast_shadows,
        shadow_bias: input.shadow_bias.unwrap_or(0.002),
        normal_bias: input.normal_bias.unwrap_or(0.015),
        shadow_softness: input.shadow_softness.unwrap_or(1.5),
        soft_shadows: input.soft_shadows.unwrap_or(false),
    };
    validate_light(&light)?;
    cx.scene_mut()
        .lights
        .insert(input.id.clone(), light.clone());
    Ok(LightOutput {
        id: input.id,
        light,
    })
}

fn light_set(cx: &mut EditContext, input: LightSetInput) -> Result<LightOutput> {
    use formora_core::lighting::{AreaShape, LightKind, MAX_SHADOW_LIGHTS, validate_light};
    let scene = cx.scene();
    let Some(existing) = scene.lights.get(&input.id) else {
        return Err(Error::new(
            Code::LightNotFound,
            "/id",
            format!("no light \"{}\" exists", input.id),
        )
        .hint("add it first with light.add"));
    };
    let mut updated = existing.clone();
    if let Some(c) = input.color {
        updated.color = c;
    }
    if let Some(p) = input.position {
        updated.position = p;
    }
    if let Some(cs) = input.cast_shadows {
        if cs && !existing.cast_shadows {
            let shadow_count = scene.lights.values().filter(|l| l.cast_shadows).count();
            if shadow_count >= MAX_SHADOW_LIGHTS {
                return Err(Error::new(
                    Code::LightLimitExceeded,
                    "/cast_shadows",
                    format!("scene already has {MAX_SHADOW_LIGHTS} shadow-casting lights"),
                ));
            }
        }
        updated.cast_shadows = cs;
    }
    if let Some(b) = input.shadow_bias {
        updated.shadow_bias = b;
    }
    if let Some(b) = input.normal_bias {
        updated.normal_bias = b;
    }
    if let Some(s) = input.shadow_softness {
        updated.shadow_softness = s;
    }
    if let Some(s) = input.soft_shadows {
        updated.soft_shadows = s;
    }
    let effective_type = input.light_type.unwrap_or(match &existing.kind {
        LightKind::Directional { .. } => LightTypeParam::Directional,
        LightKind::Point { .. } => LightTypeParam::Point,
        LightKind::Spot { .. } => LightTypeParam::Spot,
        LightKind::Area { .. } => LightTypeParam::Area,
    });
    check_light_type_fields(
        effective_type,
        input.direction.is_some(),
        input.irradiance.is_some(),
        input.power.is_some(),
        input.range.is_some(),
        input.spot_angle_degrees.is_some(),
        input.inner_angle_degrees.is_some(),
        input.shape.is_some(),
        input.width.is_some(),
        input.height.is_some(),
    )?;
    if let Some(target_type) = input.light_type {
        updated.kind = match target_type {
            LightTypeParam::Directional => LightKind::Directional {
                irradiance: input.irradiance.unwrap_or(1.0),
                direction: input.direction.unwrap_or([0.0, 0.0, -1.0]),
            },
            LightTypeParam::Point => LightKind::Point {
                power: input.power.unwrap_or(100.0),
                range: input.range,
            },
            LightTypeParam::Spot => LightKind::Spot {
                power: input.power.unwrap_or(100.0),
                direction: input.direction.unwrap_or([0.0, 0.0, -1.0]),
                spot_angle_degrees: input.spot_angle_degrees.unwrap_or(45.0),
                inner_angle_degrees: input.inner_angle_degrees,
                range: input.range,
            },
            LightTypeParam::Area => LightKind::Area {
                power: input.power.unwrap_or(100.0),
                direction: input.direction.unwrap_or([0.0, 0.0, -1.0]),
                shape: input.shape.unwrap_or(AreaShape::Rect),
                width: input.width.unwrap_or(1.0),
                height: input.height.unwrap_or(1.0),
                range: input.range,
            },
        };
    } else {
        match &mut updated.kind {
            LightKind::Directional {
                irradiance,
                direction,
            } => {
                if let Some(v) = input.irradiance {
                    *irradiance = v;
                }
                if let Some(v) = input.direction {
                    *direction = v;
                }
            }
            LightKind::Point { power, range } => {
                if let Some(v) = input.power {
                    *power = v;
                }
                if let Some(v) = input.range {
                    *range = Some(v);
                }
            }
            LightKind::Spot {
                power,
                direction,
                spot_angle_degrees,
                inner_angle_degrees,
                range,
            } => {
                if let Some(v) = input.power {
                    *power = v;
                }
                if let Some(v) = input.direction {
                    *direction = v;
                }
                if let Some(v) = input.spot_angle_degrees {
                    *spot_angle_degrees = v;
                }
                if let Some(v) = input.inner_angle_degrees {
                    *inner_angle_degrees = Some(v);
                }
                if let Some(v) = input.range {
                    *range = Some(v);
                }
            }
            LightKind::Area {
                power,
                direction,
                shape,
                width,
                height,
                range,
            } => {
                if let Some(v) = input.power {
                    *power = v;
                }
                if let Some(v) = input.direction {
                    *direction = v;
                }
                if let Some(v) = input.shape {
                    *shape = v;
                }
                if let Some(v) = input.width {
                    *width = v;
                }
                if let Some(v) = input.height {
                    *height = v;
                }
                if let Some(v) = input.range {
                    *range = Some(v);
                }
            }
        }
    }
    validate_light(&updated)?;
    cx.scene_mut()
        .lights
        .insert(input.id.clone(), updated.clone());
    Ok(LightOutput {
        id: input.id,
        light: updated,
    })
}

fn environment_set(cx: &mut EditContext, input: EnvironmentSetInput) -> Result<EnvironmentOutput> {
    use formora_core::lighting::{EnvironmentDef, validate_environment};
    if input.texture.is_none() && input.color.is_none() {
        return Err(Error::new(
            Code::LightInvalidValue,
            "",
            "environment.set requires either \"texture\" or \"color\"",
        )
        .hint("pass --color R,G,B or --texture <image_id>"));
    }
    if let Some(tex) = &input.texture {
        if !cx.scene().images.contains_key(tex) {
            return Err(Error::new(
                Code::InputInvalid,
                "/texture",
                format!("no image asset \"{tex}\" exists in the project"),
            )
            .hint("create or import the image asset first, or pass --color"));
        }
    }
    let env = EnvironmentDef {
        texture: input.texture,
        color: input.color,
        rotation_degrees: input.rotation_degrees.unwrap_or(0.0),
        strength: input.strength.unwrap_or(1.0),
    };
    validate_environment(&env)?;
    cx.scene_mut().environment = Some(env.clone());
    Ok(EnvironmentOutput { environment: env })
}

// ---- image.compare & render.suite ----

fn image_compare(_: &mut ExternalContext, input: ImageCompareInput) -> Result<ImageCompareResult> {
    suite::compare_images(
        &input.a,
        &input.b,
        input.metric,
        input.max,
        input.min,
        input.diff.as_deref(),
    )
}

fn render_suite(cx: &mut ExternalContext, input: RenderSuiteInput) -> Result<SuiteReport> {
    suite::run_suite(
        cx.registry(),
        &input.manifest,
        input.report.as_deref(),
        input.update_reference,
    )
}

// ---- image.denoise ----

fn default_denoise_iterations() -> u32 {
    3
}

fn default_sigma_normal() -> f64 {
    0.25
}

fn default_sigma_albedo() -> f64 {
    0.15
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImageDenoiseInput {
    /// Input noisy image (.exr or .png).
    #[schemars(length(min = 1))]
    file: PathBuf,
    /// Output denoised image (.exr or .png).
    #[schemars(length(min = 1))]
    output: PathBuf,
    /// Optional explicit albedo guide image (.exr or .png).
    #[serde(default)]
    albedo: Option<PathBuf>,
    /// Optional explicit world-normal guide image (.exr or .png).
    #[serde(default)]
    normal: Option<PathBuf>,
    /// Replace an existing output file.
    #[serde(default)]
    overwrite: bool,
    /// Number of a-trous wavelet passes (1..=8, default 3).
    #[serde(default = "default_denoise_iterations")]
    iterations: u32,
    /// Optional color/luminance edge-stopping scale (> 0; auto-estimated when omitted).
    #[serde(default)]
    sigma_color: Option<f64>,
    /// Normal edge-stopping scale (> 0, default 0.25).
    #[serde(default = "default_sigma_normal")]
    sigma_normal: f64,
    /// Albedo edge-stopping scale (> 0, default 0.15).
    #[serde(default = "default_sigma_albedo")]
    sigma_albedo: f64,
}

#[derive(Serialize, JsonSchema)]
struct ImageDenoiseOutput {
    output: PathBuf,
    width: u32,
    height: u32,
    used_albedo_guide: bool,
    used_normal_guide: bool,
    iterations: u32,
    mean_luminance_before: f64,
    mean_luminance_after: f64,
    luminance_change_rel: f64,
}

fn image_denoise(cx: &mut ExternalContext, input: ImageDenoiseInput) -> Result<ImageDenoiseOutput> {
    let options = DenoiseOptions {
        iterations: input.iterations,
        sigma_color: input.sigma_color,
        sigma_normal: input.sigma_normal,
        sigma_albedo: input.sigma_albedo,
    };
    options.validate()?;
    check_output_folder(cx, &input.output, input.overwrite)?;

    let (noisy, _fmt, embedded_aovs) = exr_io::read_image_with_aovs(&input.file, "/file")?;
    let albedo_guide = match &input.albedo {
        Some(path) => {
            let (img, _) = exr_io::read_image(path, "/albedo")?;
            if img.width != noisy.width || img.height != noisy.height {
                return Err(Error::new(
                    Code::ImageSizeMismatch,
                    "",
                    format!(
                        "albedo guide {}x{} does not match input {}x{}",
                        img.width, img.height, noisy.width, noisy.height
                    ),
                ));
            }
            Some(image_to_rgb_guide(&img))
        }
        None => embedded_aovs.albedo,
    };
    let normal_guide = match &input.normal {
        Some(path) => {
            let (img, _) = exr_io::read_image(path, "/normal")?;
            if img.width != noisy.width || img.height != noisy.height {
                return Err(Error::new(
                    Code::ImageSizeMismatch,
                    "",
                    format!(
                        "normal guide {}x{} does not match input {}x{}",
                        img.width, img.height, noisy.width, noisy.height
                    ),
                ));
            }
            Some(image_to_rgb_guide(&img))
        }
        None => embedded_aovs.normal,
    };

    let (clean, stats) = denoise_image(
        &noisy,
        albedo_guide.as_deref(),
        normal_guide.as_deref(),
        &options,
    )?;

    if is_exr_path(&input.output) {
        write_exr_f32_with_aovs(&input.output, &clean, &ExrAovs::default())?;
    } else {
        let rgba8 = linear_image_to_rgba8_srgb(&clean);
        write_rgba8_png(&input.output, "/output", clean.width, clean.height, &rgba8)?;
    }

    Ok(ImageDenoiseOutput {
        output: input.output,
        width: clean.width,
        height: clean.height,
        used_albedo_guide: albedo_guide.is_some(),
        used_normal_guide: normal_guide.is_some(),
        iterations: options.iterations,
        mean_luminance_before: stats.mean_luminance_before,
        mean_luminance_after: stats.mean_luminance_after,
        luminance_change_rel: stats.luminance_change_rel,
    })
}

// ---------------------------------------------------------------------------
// Texture asset operations (`texture.import`, `texture.generate`, `texture.info`, `texture.sample`)
// ---------------------------------------------------------------------------

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TextureImportInput {
    /// Texture asset ID.
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// File path or `{udim}` pattern (starting at 1001).
    file: String,
    /// Color space interpretation (`srgb`, `linear`, or `normal`).
    #[serde(default)]
    color_space: formora_core::texture::TextureColorSpace,
    /// Sampling filter (`nearest`, `linear`, or `trilinear`).
    #[serde(default)]
    filter: formora_core::texture::TextureFilter,
    /// Wrap mode (`repeat`, `clamp`, or `mirror`).
    #[serde(default)]
    wrap: formora_core::texture::TextureWrap,
}

#[derive(Serialize, JsonSchema)]
struct TextureMetaOutput {
    id: String,
    format: formora_core::texture::TextureFormat,
    color_space: formora_core::texture::TextureColorSpace,
    filter: formora_core::texture::TextureFilter,
    wrap: formora_core::texture::TextureWrap,
    width: u32,
    height: u32,
    mip_count: u32,
    tile_count: usize,
    udim_tiles: Vec<u32>,
    sha256: String,
    source: formora_core::texture::TextureSourceKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<u64>,
}

fn meta_output(id: String, asset: &formora_core::texture::TextureAsset) -> TextureMetaOutput {
    let udim_tiles: Vec<u32> = asset.tiles.keys().copied().collect();
    let sha256 = asset
        .primary_tile()
        .map(|h| h.id().to_string())
        .unwrap_or_default();
    TextureMetaOutput {
        id,
        format: asset.format,
        color_space: asset.color_space,
        filter: asset.filter,
        wrap: asset.wrap,
        width: asset.width,
        height: asset.height,
        mip_count: asset.mip_count,
        tile_count: asset.tiles.len(),
        udim_tiles,
        sha256,
        source: asset.source,
        seed: asset.procedural.as_ref().map(|p| p.seed),
    }
}

fn discover_udim_files(pattern: &str) -> Result<Vec<(u32, PathBuf)>> {
    let base_path = Path::new(pattern);
    let parent = base_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_pattern = base_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| {
            Error::new(
                Code::TextureInvalidValue,
                "/file",
                "UDIM pattern must contain valid UTF-8 filename with {udim}",
            )
        })?;
    let (prefix, suffix) = file_pattern.split_once("{udim}").ok_or_else(|| {
        Error::new(
            Code::TextureInvalidValue,
            "/file",
            "UDIM pattern must include {udim} placeholder",
        )
    })?;

    let mut found = Vec::new();
    let entries = std::fs::read_dir(parent).map_err(|e| {
        Error::new(
            Code::TextureUdimMissing,
            "/file",
            format!("cannot read UDIM directory {}: {e}", parent.display()),
        )
    })?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(mid) = name_str
            .strip_prefix(prefix)
            .and_then(|s| s.strip_suffix(suffix))
        {
            if mid.len() == 4 && mid.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(tile) = mid.parse::<u32>() {
                    if tile >= formora_core::texture::UDIM_BASE {
                        found.push((tile, entry.path()));
                    }
                }
            }
        }
    }
    found.sort_by_key(|(tile, _)| *tile);
    if found.is_empty() || found[0].0 != formora_core::texture::UDIM_BASE {
        return Err(Error::new(
            Code::TextureUdimMissing,
            "/file",
            format!("UDIM pattern \"{pattern}\" is missing base tile 1001"),
        )
        .hint("ensure tile 1001 exists alongside additional tiles"));
    }

    // Group by row (decade) and check no gaps in any row or missing intermediate rows.
    let min_row = (found[0].0 - formora_core::texture::UDIM_BASE) / 10;
    let max_row = (found.last().unwrap().0 - formora_core::texture::UDIM_BASE) / 10;
    for row in min_row..=max_row {
        let row_base = formora_core::texture::UDIM_BASE + row * 10;
        let row_tiles: Vec<u32> = found
            .iter()
            .map(|(t, _)| *t)
            .filter(|t| *t >= row_base && *t < row_base + 10)
            .collect();
        if row_tiles.is_empty() {
            return Err(Error::new(
                Code::TextureUdimMissing,
                "/file",
                format!("UDIM row starting at {row_base} is missing"),
            ));
        }
        let max_col = row_tiles.last().unwrap() - row_base;
        for col in 0..=max_col {
            let expected = row_base + col;
            if !row_tiles.contains(&expected) {
                return Err(Error::new(
                    Code::TextureUdimMissing,
                    "/file",
                    format!("UDIM tile {expected} is missing (gap in sequence)"),
                )
                .hint(format!(
                    "add the missing tile {expected} or remove higher tiles in that row"
                )));
            }
        }
    }

    Ok(found)
}

fn texture_import(cx: &mut EditContext, input: TextureImportInput) -> Result<TextureMetaOutput> {
    if !formora_core::texture::is_valid_texture_id(&input.id) {
        return Err(Error::new(
            Code::TextureInvalidValue,
            "/id",
            format!("invalid texture ID \"{}\"", input.id),
        ));
    }
    if cx.scene().textures.contains_key(&input.id) {
        return Err(Error::new(
            Code::TextureExists,
            "/id",
            format!("texture \"{}\" already exists", input.id),
        ));
    }

    let tile_paths = if input.file.contains("{udim}") {
        discover_udim_files(&input.file)?
    } else {
        vec![(formora_core::texture::UDIM_BASE, PathBuf::from(&input.file))]
    };

    let mut tiles = BTreeMap::new();
    let mut primary_format = None;
    let mut primary_w = 0u32;
    let mut primary_h = 0u32;

    for (udim, path) in tile_paths {
        let max_bytes = formora_core::project::MAX_ASSET_BYTES;
        let meta = std::fs::metadata(&path).map_err(|e| {
            Error::new(
                Code::TextureDecodeFailed,
                "/file",
                format!("cannot stat texture file {}: {e}", path.display()),
            )
        })?;
        if meta.len() > max_bytes {
            return Err(Error::new(
                Code::TextureSizeLimit,
                "/file",
                format!(
                    "texture file size ({} bytes) exceeds maximum {max_bytes} bytes",
                    meta.len()
                ),
            ));
        }
        let file = std::fs::File::open(&path).map_err(|e| {
            Error::new(
                Code::TextureDecodeFailed,
                "/file",
                format!("cannot read texture file {}: {e}", path.display()),
            )
        })?;
        let mut raw = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(file, max_bytes + 1), &mut raw)
            .map_err(|e| {
                Error::new(
                    Code::TextureDecodeFailed,
                    "/file",
                    format!("cannot read texture file {}: {e}", path.display()),
                )
            })?;
        if raw.len() as u64 > max_bytes {
            return Err(Error::new(
                Code::TextureSizeLimit,
                "/file",
                format!("texture file exceeds maximum {max_bytes} bytes"),
            ));
        }
        // Precheck header & decode to validate format and size limits before storing.
        let decoded = crate::texture::codecs::decode_image(&raw, input.color_space, "/file")?;
        if primary_format.is_none() {
            primary_format = Some(decoded.format);
            primary_w = decoded.image.width;
            primary_h = decoded.image.height;
        }
        let handle = formora_core::texture::TextureBlobHandle::from_bytes(raw);
        tiles.insert(udim, handle);
    }

    let asset = formora_core::texture::TextureAsset {
        format: primary_format.unwrap_or(formora_core::texture::TextureFormat::Png),
        color_space: input.color_space,
        filter: input.filter,
        wrap: input.wrap,
        width: primary_w,
        height: primary_h,
        mip_count: formora_core::texture::mip_count_for(primary_w, primary_h),
        tiles,
        source: formora_core::texture::TextureSourceKind::Imported,
        procedural: None,
    };
    let out = meta_output(input.id.clone(), &asset);
    cx.scene_mut().textures.insert(input.id, asset);
    Ok(out)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TextureGenerateInput {
    /// Texture asset ID.
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Procedural generator type.
    #[serde(rename = "type")]
    kind: formora_core::texture::ProceduralKind,
    /// Output dimensions `[width, height]`.
    #[serde(default = "default_gen_size")]
    size: [u32; 2],
    /// Pattern scale (default `1.0` for `gradient`, `4.0` otherwise).
    #[serde(default)]
    scale: Option<f64>,
    /// Number of fBM octaves (`1..=16`, default `4`).
    #[serde(default = "default_gen_octaves")]
    octaves: u32,
    /// fBM frequency multiplier per octave (default `2.0`).
    #[serde(default = "default_gen_lacunarity")]
    lacunarity: f64,
    /// fBM amplitude multiplier per octave (default `0.5`).
    #[serde(default = "default_gen_gain")]
    gain: f64,
    /// Deterministic PRNG seed (default `0`).
    #[serde(default)]
    seed: u64,
    /// First color for `checker`/`gradient` (default opaque black).
    #[serde(default = "default_gen_color_a")]
    color_a: [f64; 4],
    /// Second color for `checker`/`gradient` (default opaque white).
    #[serde(default = "default_gen_color_b")]
    color_b: [f64; 4],
    /// Color space interpretation (default `linear`).
    #[serde(default = "default_gen_color_space")]
    color_space: formora_core::texture::TextureColorSpace,
    /// Sampling filter.
    #[serde(default)]
    filter: formora_core::texture::TextureFilter,
    /// Wrap mode.
    #[serde(default)]
    wrap: formora_core::texture::TextureWrap,
}

fn default_gen_size() -> [u32; 2] {
    [256, 256]
}
fn default_gen_octaves() -> u32 {
    4
}
fn default_gen_lacunarity() -> f64 {
    2.0
}
fn default_gen_gain() -> f64 {
    0.5
}
fn default_gen_color_a() -> [f64; 4] {
    [0.0, 0.0, 0.0, 1.0]
}
fn default_gen_color_b() -> [f64; 4] {
    [1.0, 1.0, 1.0, 1.0]
}
fn default_gen_color_space() -> formora_core::texture::TextureColorSpace {
    formora_core::texture::TextureColorSpace::Linear
}

fn texture_generate(
    cx: &mut EditContext,
    input: TextureGenerateInput,
) -> Result<TextureMetaOutput> {
    if !formora_core::texture::is_valid_texture_id(&input.id) {
        return Err(Error::new(
            Code::TextureInvalidValue,
            "/id",
            format!("invalid texture ID \"{}\"", input.id),
        ));
    }
    if cx.scene().textures.contains_key(&input.id) {
        return Err(Error::new(
            Code::TextureExists,
            "/id",
            format!("texture \"{}\" already exists", input.id),
        ));
    }
    let scale = input.scale.unwrap_or(match input.kind {
        formora_core::texture::ProceduralKind::Gradient => 1.0,
        _ => 4.0,
    });
    let spec = formora_core::texture::ProceduralSpec {
        kind: input.kind,
        size: input.size,
        scale,
        octaves: input.octaves,
        lacunarity: input.lacunarity,
        gain: input.gain,
        seed: input.seed,
        color_a: input.color_a,
        color_b: input.color_b,
    };
    let png_bytes = crate::texture::procedural::generate_rgba8_png(&spec)?;
    let handle = formora_core::texture::TextureBlobHandle::from_bytes(png_bytes);
    let mut tiles = BTreeMap::new();
    tiles.insert(formora_core::texture::UDIM_BASE, handle);

    let asset = formora_core::texture::TextureAsset {
        format: formora_core::texture::TextureFormat::Png,
        color_space: input.color_space,
        filter: input.filter,
        wrap: input.wrap,
        width: input.size[0],
        height: input.size[1],
        mip_count: formora_core::texture::mip_count_for(input.size[0], input.size[1]),
        tiles,
        source: formora_core::texture::TextureSourceKind::Procedural,
        procedural: Some(spec),
    };
    let out = meta_output(input.id.clone(), &asset);
    cx.scene_mut().textures.insert(input.id, asset);
    Ok(out)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TextureInfoInput {
    /// Texture asset ID.
    #[schemars(length(min = 1, max = 128))]
    id: String,
}

fn texture_info(cx: &mut QueryContext, input: TextureInfoInput) -> Result<TextureMetaOutput> {
    let scene = cx.scene()?;
    let asset = scene.textures.get(&input.id).ok_or_else(|| {
        Error::new(
            Code::TextureNotFound,
            "/id",
            format!("texture \"{}\" does not exist", input.id),
        )
    })?;
    Ok(meta_output(input.id, asset))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TextureSampleInput {
    /// Texture asset ID.
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// UV coordinates `[u, v]` (bottom-left origin).
    #[serde(default)]
    uv: [f64; 2],
    /// Explicit mip level (default `0`).
    #[serde(default)]
    mip: u32,
    /// Optional continuous LOD for trilinear filtering.
    #[serde(default)]
    lod: Option<f64>,
}

#[derive(Serialize, JsonSchema)]
struct TextureSampleOutput {
    id: String,
    uv: [f64; 2],
    mip: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    udim_tile: Option<u32>,
    color_space: formora_core::texture::TextureColorSpace,
    linear: [f64; 4],
    srgb: [u8; 4],
}

fn texture_sample(cx: &mut QueryContext, input: TextureSampleInput) -> Result<TextureSampleOutput> {
    if !input.uv[0].is_finite() || !input.uv[1].is_finite() {
        return Err(Error::new(
            Code::TextureInvalidValue,
            "/uv",
            "UV coordinates must be finite",
        ));
    }
    let scene = cx.scene()?;
    let asset = scene.textures.get(&input.id).ok_or_else(|| {
        Error::new(
            Code::TextureNotFound,
            "/id",
            format!("texture \"{}\" does not exist", input.id),
        )
    })?;
    if input.mip >= asset.mip_count {
        return Err(Error::new(
            Code::TextureInvalidValue,
            "/mip",
            format!(
                "mip level {} out of range for texture \"{}\" (0..{})",
                input.mip, input.id, asset.mip_count
            ),
        ));
    }
    if let Some(lod) = input.lod {
        if !lod.is_finite() || lod < 0.0 {
            return Err(Error::new(
                Code::TextureInvalidValue,
                "/lod",
                format!("lod must be finite and >= 0.0, got {lod}"),
            ));
        }
    }
    let tiles = crate::texture::decode_texture_tiles(asset, "/id")?;
    let (udim_tile, linear) = crate::texture::sample::sample_udim(
        &tiles,
        input.uv,
        input.mip,
        input.lod,
        asset.filter,
        asset.wrap,
    );
    let srgb = crate::texture::linear_to_output_bytes(linear, asset.color_space);
    Ok(TextureSampleOutput {
        id: input.id,
        uv: input.uv,
        mip: input.mip,
        udim_tile,
        color_space: asset.color_space,
        linear,
        srgb,
    })
}

// ---------------------------------------------------------------------------
// Baking operations (`bake.run`, `bake.lightmap`)
// ---------------------------------------------------------------------------

fn default_bake_margin() -> u32 {
    8
}

fn default_bake_max_distance() -> f64 {
    1.0
}

fn default_bake_uv_layer() -> String {
    "uv".to_owned()
}

fn default_bake_samples() -> u32 {
    128
}

fn default_lightmap_uv_layer() -> String {
    "lightmap".to_owned()
}

fn default_lightmap_spp() -> u32 {
    256
}

fn default_lightmap_bounces() -> u32 {
    4
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BakeRunInput {
    /// Target (low-poly) mesh entity ID.
    target: String,
    /// Optional high-poly source mesh entity ID for ray-cast baking.
    #[serde(default)]
    source: Option<String>,
    /// Map type to bake: normal, ao, curvature, or position.
    #[serde(rename = "type")]
    map_type: crate::bake::BakeMapType,
    /// Output square texture resolution in pixels (16..=8192).
    size: u32,
    /// Outward ray-origin cage offset in metres (>= 0).
    #[serde(default)]
    cage: f64,
    /// Maximum ray-cast distance in metres (> 0).
    #[serde(default = "default_bake_max_distance")]
    max_distance: f64,
    /// Edge dilation margin in pixels outside UV islands (default 8).
    #[serde(default = "default_bake_margin")]
    margin: u32,
    /// Destination texture asset ID in Scene.textures.
    output_texture: String,
    /// Corner Vec2 UV layer name on the target mesh (default "uv").
    #[serde(default = "default_bake_uv_layer")]
    uv_layer: String,
    /// Hemisphere ray samples per texel for ao (default 128).
    #[serde(default = "default_bake_samples")]
    samples: u32,
    /// Deterministic RNG seed for ao (default 0).
    #[serde(default)]
    seed: u64,
}

#[derive(Serialize, JsonSchema)]
struct BakeRunOutput {
    output_texture: String,
    format: formora_core::texture::TextureFormat,
    sha256: String,
    size: u32,
    covered_texels: u64,
    missed_texels: u64,
    warnings: Vec<String>,
}

fn bake_run(cx: &mut EditContext, input: BakeRunInput) -> Result<BakeRunOutput> {
    if !formora_core::texture::is_valid_texture_id(&input.output_texture) {
        return Err(Error::new(
            Code::BakeInvalidValue,
            "/output_texture",
            format!("invalid texture ID \"{}\"", input.output_texture),
        ));
    }
    let opts = crate::bake::maps::BakeMapOptions {
        target: input.target,
        source: input.source,
        map_type: input.map_type,
        size: input.size,
        cage: input.cage,
        max_distance: input.max_distance,
        margin: input.margin,
        uv_layer: input.uv_layer,
        samples: input.samples,
        seed: input.seed,
    };
    let baked = crate::bake::maps::bake_map(cx.scene(), &opts)?;
    let handle = formora_core::texture::TextureBlobHandle::from_bytes(baked.bytes);
    let sha256 = handle.id().to_string();
    let mut tiles = BTreeMap::new();
    tiles.insert(formora_core::texture::UDIM_BASE, handle);

    let asset = formora_core::texture::TextureAsset {
        format: baked.format,
        color_space: baked.color_space,
        filter: formora_core::texture::TextureFilter::Linear,
        wrap: formora_core::texture::TextureWrap::Clamp,
        width: baked.size,
        height: baked.size,
        mip_count: formora_core::texture::mip_count_for(baked.size, baked.size),
        tiles,
        source: formora_core::texture::TextureSourceKind::Procedural,
        procedural: None,
    };
    cx.scene_mut()
        .textures
        .insert(input.output_texture.clone(), asset);
    for w in &baked.warnings {
        cx.warn(formora_core::operation::Warning {
            code: Code::BakeMissedTexels,
            message: w.clone(),
            path: String::new(),
        });
    }
    Ok(BakeRunOutput {
        output_texture: input.output_texture,
        format: baked.format,
        sha256,
        size: baked.size,
        covered_texels: baked.covered_texels,
        missed_texels: baked.missed_texels,
        warnings: baked.warnings,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BakeLightmapInput {
    /// Static mesh entity IDs to bake.
    ids: Vec<String>,
    /// Output square lightmap resolution per entity in pixels (16..=8192).
    size: u32,
    /// Cosine-weighted hemisphere indirect GI samples per texel (default 256).
    #[serde(default = "default_lightmap_spp")]
    spp: u32,
    /// Deterministic RNG seed (default 0).
    #[serde(default)]
    seed: u64,
    /// Secondary corner Vec2 UV layer name (default "lightmap").
    #[serde(default = "default_lightmap_uv_layer")]
    uv_layer: String,
    /// Edge dilation margin in pixels (default 8).
    #[serde(default = "default_bake_margin")]
    margin: u32,
    /// Maximum indirect bounce depth (default 4).
    #[serde(default = "default_lightmap_bounces")]
    max_bounces: u32,
}

#[derive(Serialize, JsonSchema)]
struct BakedLightmapInfo {
    entity_id: String,
    texture_id: String,
    sha256: String,
    size: u32,
    covered_texels: u64,
}

#[derive(Serialize, JsonSchema)]
struct BakeLightmapOutput {
    textures: Vec<BakedLightmapInfo>,
    uv_layer: String,
    spp: u32,
    seed: u64,
}

fn bake_lightmap(cx: &mut EditContext, input: BakeLightmapInput) -> Result<BakeLightmapOutput> {
    let opts = crate::bake::lightmap::BakeLightmapOptions {
        ids: input.ids,
        size: input.size,
        spp: input.spp,
        seed: input.seed,
        uv_layer: input.uv_layer.clone(),
        margin: input.margin,
        max_bounces: input.max_bounces,
    };
    let entries = crate::bake::lightmap::bake_lightmaps(cx.scene(), &opts)?;
    let mut textures = Vec::with_capacity(entries.len());
    for entry in entries {
        let handle = formora_core::texture::TextureBlobHandle::from_bytes(entry.bytes);
        let sha256 = handle.id().to_string();
        let mut tiles = BTreeMap::new();
        tiles.insert(formora_core::texture::UDIM_BASE, handle);

        let asset = formora_core::texture::TextureAsset {
            format: formora_core::texture::TextureFormat::Exr,
            color_space: formora_core::texture::TextureColorSpace::Linear,
            filter: formora_core::texture::TextureFilter::Linear,
            wrap: formora_core::texture::TextureWrap::Clamp,
            width: entry.size,
            height: entry.size,
            mip_count: formora_core::texture::mip_count_for(entry.size, entry.size),
            tiles,
            source: formora_core::texture::TextureSourceKind::Procedural,
            procedural: None,
        };
        cx.scene_mut()
            .textures
            .insert(entry.texture_id.clone(), asset);
        cx.scene_mut().lightmaps.insert(
            entry.entity_id.clone(),
            formora_core::scene::LightmapBinding {
                texture: entry.texture_id.clone(),
                uv_layer: input.uv_layer.clone(),
            },
        );
        textures.push(BakedLightmapInfo {
            entity_id: entry.entity_id,
            texture_id: entry.texture_id,
            sha256,
            size: entry.size,
            covered_texels: entry.covered_texels,
        });
    }
    Ok(BakeLightmapOutput {
        textures,
        uv_layer: input.uv_layer,
        spp: input.spp,
        seed: input.seed,
    })
}

// ---- color management and image conversion/info ----

fn layer_to_linear_rgba(layer: &exr_io::ExrLayer, width: u32, height: u32) -> Result<Vec<f32>> {
    let n = (width as usize) * (height as usize);
    let find = |name: &str| {
        layer
            .channels
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.data.as_slice())
    };
    let mut out = vec![0.0_f32; n * 4];
    if let (Some(r), Some(g), Some(b)) = (find("R"), find("G"), find("B")) {
        let a = find("A");
        for i in 0..n {
            out[i * 4] = r[i];
            out[i * 4 + 1] = g[i];
            out[i * 4 + 2] = b[i];
            out[i * 4 + 3] = a.map_or(1.0, |av| av[i]);
        }
        return Ok(out);
    }
    if let (Some(x), Some(y), Some(z)) = (find("X"), find("Y"), find("Z")) {
        for i in 0..n {
            out[i * 4] = x[i];
            out[i * 4 + 1] = y[i];
            out[i * 4 + 2] = z[i];
            out[i * 4 + 3] = 1.0;
        }
        return Ok(out);
    }
    if let Some(ch) = layer.channels.first() {
        for i in 0..n {
            let v = ch.data[i];
            out[i * 4] = v;
            out[i * 4 + 1] = v;
            out[i * 4 + 2] = v;
            out[i * 4 + 3] = 1.0;
        }
        return Ok(out);
    }
    Err(Error::new(
        Code::ImageInvalid,
        "/layer",
        format!("layer {:?} has no channels", layer.name),
    ))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ColorSetViewInput {
    /// View transform: standard (sRGB), agx, or raw.
    #[serde(default)]
    transform: Option<formora_core::color_mgmt::ViewTransform>,
    /// Exposure offset in EV stops (-32.0..=32.0).
    #[serde(default)]
    exposure: Option<f64>,
    /// White balance correlated color temperature in Kelvin (1000.0..=40000.0, default 6500.0).
    #[serde(default)]
    white_balance_kelvin: Option<f64>,
}

fn color_set_view(
    cx: &mut EditContext,
    input: ColorSetViewInput,
) -> Result<formora_core::color_mgmt::ColorViewSettings> {
    let mut settings = cx.scene().color_view.clone().unwrap_or_default();
    if let Some(t) = input.transform {
        settings.transform = t;
    }
    if let Some(e) = input.exposure {
        settings.exposure = e;
    }
    if let Some(wb) = input.white_balance_kelvin {
        settings.white_balance_kelvin = wb;
    }
    formora_core::color_mgmt::validate_color_view(&settings)?;
    cx.scene_mut().color_view = Some(settings.clone());
    Ok(settings)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImageConvertInput {
    /// Source image path (.exr or .png).
    #[schemars(length(min = 1))]
    file: PathBuf,
    /// Destination image path (.png or .exr).
    #[schemars(length(min = 1))]
    output: PathBuf,
    /// Layer name to extract from a multi-layer EXR (default "color").
    #[serde(default)]
    layer: Option<String>,
    /// View transform applied when writing .png (standard, agx, or raw).
    #[serde(default)]
    transform: Option<formora_core::color_mgmt::ViewTransform>,
    /// Exposure offset in EV stops (-32.0..=32.0, default 0.0).
    #[serde(default)]
    exposure: Option<f64>,
    /// White balance color temperature in Kelvin (1000.0..=40000.0, default 6500.0).
    #[serde(default)]
    white_balance_kelvin: Option<f64>,
    /// Replace an existing output file.
    #[serde(default)]
    overwrite: bool,
}

#[derive(Serialize, JsonSchema)]
struct ImageConvertResult {
    output: PathBuf,
    width: u32,
    height: u32,
    layer: String,
    transform: formora_core::color_mgmt::ViewTransform,
    exposure: f64,
}

fn image_convert(cx: &mut ExternalContext, input: ImageConvertInput) -> Result<ImageConvertResult> {
    if cx.is_in_project(&input.output) {
        let message = "the output is in the project folder, where nothing else is written";
        return Err(Error::new(Code::InputInvalid, "/output", message)
            .hint("choose a place outside the project"));
    }
    let out_fmt = check_image_output_format(&input.output)?;
    let view = formora_core::color_mgmt::ColorViewSettings {
        transform: input.transform.unwrap_or_default(),
        exposure: input.exposure.unwrap_or(0.0),
        white_balance_kelvin: input
            .white_balance_kelvin
            .unwrap_or(formora_core::color_mgmt::DEFAULT_WHITE_BALANCE_KELVIN),
    };
    formora_core::color_mgmt::validate_color_view(&view)?;
    check_output_folder(cx, &input.output, input.overwrite)?;

    let layer_name = input.layer.as_deref().unwrap_or("color");
    let is_exr_in = is_exr_path(&input.file);
    let (width, height, linear_rgba, resolved_layer) = if is_exr_in {
        let ml = exr_io::read_multilayer_exr(&input.file, "/file")?;
        let layer = ml
            .layers
            .iter()
            .find(|l| l.name == layer_name)
            .ok_or_else(|| {
                Error::new(
                    Code::ImageInvalid,
                    "/layer",
                    format!("layer {:?} not found in {:?}", layer_name, input.file),
                )
            })?;
        let rgba = layer_to_linear_rgba(layer, ml.width, ml.height)?;
        (ml.width, ml.height, rgba, layer.name.clone())
    } else {
        let (img, _) = exr_io::read_image(&input.file, "/file")?;
        (img.width, img.height, img.data, "color".to_owned())
    };

    if out_fmt == exr_io::ImageFormat::Exr {
        let n = (width as usize) * (height as usize);
        let ml = exr_io::MultiLayerExr {
            width,
            height,
            layers: vec![exr_io::ExrLayer {
                name: resolved_layer.clone(),
                channels: vec![
                    exr_io::ExrChannelData {
                        name: "R".into(),
                        data: (0..n).map(|i| linear_rgba[i * 4]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "G".into(),
                        data: (0..n).map(|i| linear_rgba[i * 4 + 1]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "B".into(),
                        data: (0..n).map(|i| linear_rgba[i * 4 + 2]).collect(),
                    },
                    exr_io::ExrChannelData {
                        name: "A".into(),
                        data: (0..n).map(|i| linear_rgba[i * 4 + 3]).collect(),
                    },
                ],
            }],
        };
        exr_io::write_multilayer_exr(&input.output, &ml)?;
    } else {
        let rgba8 = crate::passes::color::linear_rgba_to_display_rgba8(&linear_rgba, &view);
        write_rgba8_png(&input.output, "/output", width, height, &rgba8)?;
    }

    Ok(ImageConvertResult {
        output: input.output,
        width,
        height,
        layer: resolved_layer,
        transform: view.transform,
        exposure: view.exposure,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImageInfoInput {
    /// Image path (.exr or .png).
    #[schemars(length(min = 1))]
    file: PathBuf,
}

#[derive(Serialize, JsonSchema)]
struct ChannelStats {
    name: String,
    min: Option<f64>,
    max: Option<f64>,
    mean: Option<f64>,
    finite_count: u64,
    non_finite_count: u64,
}

#[derive(Serialize, JsonSchema)]
struct LayerInfo {
    name: String,
    channels: Vec<ChannelStats>,
}

#[derive(Serialize, JsonSchema)]
struct ImageInfoResult {
    file: PathBuf,
    format: String,
    width: u32,
    height: u32,
    channel_count: usize,
    layers: Vec<LayerInfo>,
}

fn channel_stats(name: String, data: &[f32]) -> ChannelStats {
    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    let mut sum = 0.0_f64;
    let mut finite = 0u64;
    let mut non_finite = 0u64;
    for &raw in data {
        let v = f64::from(raw);
        if v.is_finite() {
            if v < min_v {
                min_v = v;
            }
            if v > max_v {
                max_v = v;
            }
            sum += v;
            finite += 1;
        } else {
            non_finite += 1;
        }
    }
    ChannelStats {
        name,
        min: (finite > 0).then_some(min_v),
        max: (finite > 0).then_some(max_v),
        mean: (finite > 0).then_some(sum / (finite as f64)),
        finite_count: finite,
        non_finite_count: non_finite,
    }
}

fn image_info(_cx: &mut QueryContext, input: ImageInfoInput) -> Result<ImageInfoResult> {
    if is_exr_path(&input.file) {
        let ml = exr_io::read_multilayer_exr(&input.file, "/file")?;
        let mut channel_count = 0usize;
        let layers = ml
            .layers
            .iter()
            .map(|l| {
                channel_count += l.channels.len();
                LayerInfo {
                    name: l.name.clone(),
                    channels: l
                        .channels
                        .iter()
                        .map(|c| channel_stats(c.name.clone(), &c.data))
                        .collect(),
                }
            })
            .collect();
        return Ok(ImageInfoResult {
            file: input.file,
            format: "exr".into(),
            width: ml.width,
            height: ml.height,
            channel_count,
            layers,
        });
    }
    let (img, fmt) = exr_io::read_image(&input.file, "/file")?;
    let n = (img.width as usize) * (img.height as usize);
    let r: Vec<f32> = (0..n).map(|i| img.data[i * 4]).collect();
    let g: Vec<f32> = (0..n).map(|i| img.data[i * 4 + 1]).collect();
    let b: Vec<f32> = (0..n).map(|i| img.data[i * 4 + 2]).collect();
    let a: Vec<f32> = (0..n).map(|i| img.data[i * 4 + 3]).collect();
    Ok(ImageInfoResult {
        file: input.file,
        format: fmt.as_str().into(),
        width: img.width,
        height: img.height,
        channel_count: 4,
        layers: vec![LayerInfo {
            name: "color".into(),
            channels: vec![
                channel_stats("R".into(), &r),
                channel_stats("G".into(), &g),
                channel_stats("B".into(), &b),
                channel_stats("A".into(), &a),
            ],
        }],
    })
}

// ---- view.snapshot ----

fn default_view_width() -> u32 {
    DEFAULT_VIEW_WIDTH
}

fn default_view_height() -> u32 {
    DEFAULT_VIEW_HEIGHT
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ViewSnapshotInput {
    /// Optional view state JSON file path or inline object (camera, mode, selected, overlays).
    #[serde(default)]
    state: Option<ViewStateInput>,
    /// Output image width in pixels (16..=8192). Defaults to 1280.
    #[serde(default = "default_view_width")]
    width: u32,
    /// Output image height in pixels (16..=8192). Defaults to 800.
    #[serde(default = "default_view_height")]
    height: u32,
    /// Destination PNG file path (must be outside the project folder).
    #[schemars(length(min = 1))]
    output: PathBuf,
    /// Replace an existing output file. Defaults to false.
    #[serde(default)]
    overwrite: bool,
    /// Rendering backend: auto (default), cpu, or gpu.
    #[serde(default)]
    engine: RenderEngine,
}

#[derive(Serialize, JsonSchema)]
struct ViewSnapshotOutput {
    /// Written PNG file path.
    output: PathBuf,
    /// Image width in pixels.
    width: u32,
    /// Image height in pixels.
    height: u32,
    /// Project revision that was rendered.
    revision: u64,
    /// Active display mode.
    mode: ViewMode,
    /// Engine used (`cpu` or `gpu`).
    engine: String,
    /// Graphics adapter name when rendered with `gpu`.
    #[serde(skip_serializing_if = "Option::is_none")]
    gpu: Option<String>,
    /// Resolved camera state.
    camera: ViewCamera,
    /// Selected entity ID, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    selected: Option<String>,
    /// World-space bounding dimensions `[dx, dy, dz]` in metres for the selected entity.
    #[serde(skip_serializing_if = "Option::is_none")]
    selected_dimensions: Option<[f64; 3]>,
    /// Number of entities in the scene.
    entity_count: usize,
    /// Number of annotations in the scene.
    annotation_count: usize,
    /// Map from `"#rrggbb"` pixel color to entity ID (present in `object_id` mode).
    #[serde(skip_serializing_if = "Option::is_none")]
    object_id_map: Option<BTreeMap<String, String>>,
}

fn view_snapshot(cx: &mut ExternalContext, input: ViewSnapshotInput) -> Result<ViewSnapshotOutput> {
    check_size(
        [("width", input.width), ("height", input.height)],
        MIN_IMAGE_SIDE,
        MAX_IMAGE_SIDE,
    )?;
    check_output_folder(cx, &input.output, input.overwrite)?;
    let (patch, _) = resolve_view_state_input(input.state.as_ref(), "/state")?;
    let scene = cx.scene()?;
    let state = materialize_view_state(cx.registry(), scene, patch, "/state")?;
    let backend = ResolvedBackend::acquire(input.engine, None)?;
    let title = "project.formora";
    let frame = render_view_frame_with(
        cx.registry(),
        title,
        scene,
        &state,
        input.width,
        input.height,
        false,
    )?;
    frame.buffer.write_png(&input.output)?;
    Ok(ViewSnapshotOutput {
        output: input.output,
        width: input.width,
        height: input.height,
        revision: scene.revision,
        mode: state.mode,
        engine: backend.engine_name().into(),
        gpu: backend.gpu_name(),
        camera: frame.camera,
        selected: state.selected,
        selected_dimensions: frame.selected_dimensions,
        entity_count: scene.entities.len(),
        annotation_count: scene.annotations.len(),
        object_id_map: frame.object_id_map,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_of_a_receipt_is_an_operation_code() {
        let schema = json!(schemars::schema_for!(project::ErrorCode));
        let names = schema["enum"].as_array().unwrap();
        for name in names {
            let code: project::ErrorCode = serde_json::from_value(name.clone()).unwrap();
            assert_eq!(
                material_code(code).as_str(),
                format!("material.{}", name.as_str().unwrap())
            );
        }
        assert_eq!(names.len(), 20);
    }

    #[cfg(feature = "preview")]
    #[test]
    fn render_helpers_report_expected_codes() {
        assert_eq!(
            render_error("other failure".into(), crate::pbr_renderer::gpu::NO_ADAPTER).code,
            Code::RenderFailed
        );
        let glb = RenderGlb {
            file: PathBuf::from("/nonexistent_dir_129/model.glb"),
            output: PathBuf::from("/nonexistent_dir_129/out.png"),
            overwrite: true,
            width: 32,
            height: 32,
            azimuth_degrees: 0.0,
            elevation_degrees: 0.0,
            distance_scale: 1.0,
            focal_mm: 42.0,
            sun_azimuth_degrees: 0.0,
            sun_elevation_degrees: 45.0,
            sun_intensity: 1.0,
            sky_strength: 1.0,
            exposure: 0.0,
            ocean_horizon: false,
            focus_core: false,
            ssao: false,
            backdrop: Backdrop::Studio,
        };
        let err = draw_glb(glb).err().expect("missing glb fails");
        assert_eq!(err.code, Code::RenderInputInvalid);
    }
}
