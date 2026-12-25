//! Images, diagnostics and material projects as operations. See `docs/operations.md`.
use crate::geometry;
use crate::headless::{DiagnoseRequest, diagnose_with};
use crate::material_project::{self as project, Failure, Query, Receipt, Success};
use crate::scene::{EntityKind, Geometry, Scene};
use formora_core::error::{Code, Error};
use formora_core::operation::{
    ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use glam::DMat4;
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
            "Render the scene from its active camera to a PNG file",
            render_image,
        )
        .example_after(
            [
                ("scene.create", json!({"id": "box", "kind": "cube"})),
                (
                    "scene.create",
                    json!({"id": "eye", "kind": "camera", "translation": [0, 0, 5]}),
                ),
                ("scene.set_active_camera", json!({"id": "eye"})),
            ],
            json!({"output": "box.png", "width": 256, "height": 256}),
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
        Operation::external(
            "material.import",
            "Check a material project and copy it to a new folder",
            material_import,
        )
        .without_project()
        .example(json!({
            "file": file, "expected_project_sha256": hash, "output": "imported"
        })),
    ] {
        registry.add(operation)?;
    }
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

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderImage {
    /// The PNG file to write.
    #[schemars(length(min = 1))]
    output: PathBuf,
    /// Replace an existing output. Nothing in the project folder is ever replaced.
    #[serde(default)]
    overwrite: bool,
    /// Pixels, from 16 to 4096.
    #[serde(default = "image_side")]
    width: u32,
    /// Pixels, from 16 to 4096.
    #[serde(default = "image_side")]
    height: u32,
}

#[derive(Serialize, JsonSchema)]
struct Image {
    /// The PNG file.
    output: PathBuf,
    /// Pixels.
    width: u32,
    /// Pixels.
    height: u32,
    /// The graphics adapter that drew the image.
    gpu: String,
}

fn render_image(cx: &mut ExternalContext, input: RenderImage) -> Result<Image> {
    check_size([("width", input.width), ("height", input.height)], 16, 4096)?;
    if cx.is_in_project(&input.output) {
        let message = "the output is in the project folder, where nothing else is written";
        return Err(Error::new(Code::InputInvalid, "/output", message)
            .hint("choose a place outside the project"));
    }
    check_output(&input.output, input.overwrite)?;
    // The parent of a plain file name is empty and means the current folder.
    let folder = input.output.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(folder) = folder.filter(|folder| !folder.is_dir()) {
        let message = format!(
            "cannot write {:?}: there is no folder {folder:?}",
            input.output
        );
        return Err(
            Error::new(Code::RenderFailed, "/output", message).hint("make the folder first")
        );
    }
    let (scene, world) = geometry::drawn(&cx.registry().evaluate(cx.scene()?)?);
    // The renderer has no code for a damaged asset.
    for entity in scene.entities.values() {
        if let EntityKind::Mesh {
            geometry: Geometry::Asset { id },
            ..
        } = &entity.content
        {
            scene.mesh(id)?;
        }
    }
    let triangles = geometry::drawn_triangles(&scene)
        .map_err(|error| Error::new(Code::SceneInvalid, "", error.0))?;
    if triangles > geometry::MAX_DRAWN_TRIANGLES {
        let message = format!(
            "the scene has {triangles} triangles and the limit is {}",
            geometry::MAX_DRAWN_TRIANGLES
        );
        return Err(Error::new(Code::LimitExceeded, "", message)
            .hint("reduce the meshes or the number of copies"));
    }
    let gpu = draw_scene(&scene, &world, &input)?;
    Ok(Image {
        output: input.output,
        width: input.width,
        height: input.height,
        gpu,
    })
}

#[cfg(feature = "preview")]
fn draw_scene(
    scene: &Scene,
    world: &BTreeMap<String, DMat4>,
    input: &RenderImage,
) -> Result<String> {
    let RenderImage {
        output,
        width,
        height,
        ..
    } = input;
    crate::preview::render_placed_png(scene, world, output, *width, *height)
        .map_err(|error| render_error(error.0, crate::preview::NO_ADAPTER))
}

#[cfg(not(feature = "preview"))]
fn draw_scene(_: &Scene, _: &BTreeMap<String, DMat4>, _: &RenderImage) -> Result<String> {
    unavailable()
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
}
