//! Every operation of this binary, and the reference that is generated from them.
use crate::error::{Code, Error};
use crate::json::pointer;
use crate::model_package::{self, Failure, Imported, Receipt, Stage};
use crate::operation::{
    Effect, ExternalContext, Operation, ProjectUse, QueryContext, RegistrationError, Registry,
    Result, Warning,
};
use crate::scene::{EntityKind, Geometry, Scene, unknown_entity, unknown_mesh};
use crate::session::InspectRequest;
use crate::usd::{self, ExportRequest, Exported};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Calls the registration function of each crate.
pub fn registry() -> std::result::Result<Registry, RegistrationError> {
    let mut registry = Registry::new();
    formora_core::operations::register(&mut registry)?;
    formora_audio::operations::register(&mut registry)?;
    formora_game::operations::register(&mut registry)?;
    formora_mesh::operations::register(&mut registry)?;
    formora_io::operations::register(&mut registry)?;
    formora_physics::operations::register(&mut registry)?;
    formora_plugin::operations::register(&mut registry)?;
    formora_render::operations::register(&mut registry)?;
    formora_world::operations::register(&mut registry)?;
    formora_anim::operations::register(&mut registry)?;
    crate::bench::register(&mut registry)?;
    crate::profile::register(&mut registry)?;
    #[cfg(feature = "render")]
    registry.set_particle_gpu_runner(formora_render::particles_gpu::run_particles_gpu);
    formora_media::operations::register(&mut registry)?;
    crate::guide::register(&mut registry)?;
    crate::system_info::register(&mut registry)?;
    register(&mut registry)?;
    Ok(registry)
}

/// The operations of this crate.
fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    registry.alias("play", "play.window")?;
    let cube = || ("scene.create", json!({"id": "box", "kind": "cube"}));
    for operation in [
        Operation::query(
            "scene.inspect",
            "Show the whole scene, one entity or one mesh asset",
            inspect,
        )
        .example(json!({}))
        .example_after([cube()], json!({"id": "box", "world": true})),
        Operation::external(
            "usd.export",
            "Write the scene or some entities as a USD ASCII (.usda) or USDZ (.usdz) file",
            export_usd,
        )
        .example_after([cube()], json!({"output": "box.usda", "ids": ["box"]})),
        Operation::query(
            "model.schema",
            "Show the JSON Schemas of model packages and their receipts",
            model_schema,
        )
        .without_project()
        .example(json!({})),
        Operation::external(
            "model.import",
            "Check a static model package and copy it to a new folder",
            import_model,
        )
        .without_project()
        .example(json!({
            "manifest": "model/manifest.json",
            "expected_manifest_sha256":
                "ba111f68d1d1e064c575d973d36bd0eb6be70575cce7cef87d0cc1fc7b4b0a31",
            "output": "imported"
        })),
        Operation::external(
            "play.window",
            "Open a read-only play window reading keyboard, mouse, and gamepad input",
            play_window_op,
        )
        .example_after([cube()], json!({"window": true})),
        Operation::external(
            "package.run",
            "Verify and run a packaged game headlessly for fixed ticks with optional PNG captures",
            package_run_op,
        )
        .without_project()
        .example(json!({"dir": "pkg", "ticks": 10, "seed": 0})),
        Operation::external(
            "view.open",
            "Open a read-only inspection window over a project with 250 ms live reload",
            view_open_op,
        )
        .example_after([cube()], json!({"width": 1280, "height": 800})),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

// ---- scene.inspect ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Inspect {
    /// Only this entity.
    id: Option<String>,
    /// With id: add its world matrix as rows, and the world position of its vertices, in metres.
    #[serde(default)]
    world: bool,
    /// Only this mesh asset. Not together with id.
    mesh: Option<String>,
    /// With mesh: add the triangles of its polygons, and the polygons that have none.
    #[serde(default)]
    tessellate: bool,
}

/// The revision and the part of the scene document that was asked for. See docs/scene.md.
#[derive(Serialize, JsonSchema)]
struct Inspection(Value);

fn inspect(cx: &mut QueryContext, input: Inspect) -> Result<Inspection> {
    let scene = cx.scene()?;
    let invalid = |path, message| Err(Error::new(Code::InputInvalid, path, message));
    if input.id.is_some() && input.mesh.is_some() {
        return invalid("/mesh", "give either id or mesh");
    }
    if input.world && input.id.is_none() {
        return invalid("/world", "world needs the field id");
    }
    if input.tessellate && input.mesh.is_none() {
        return invalid("/tessellate", "tessellate needs the field mesh");
    }
    if let Some(id) = input
        .id
        .as_ref()
        .filter(|id| !scene.entities.contains_key(*id))
    {
        return Err(unknown_entity(scene, "/id", id));
    }
    if let Some(id) = input
        .mesh
        .as_ref()
        .filter(|id| !scene.mesh_assets.contains_key(*id))
    {
        return Err(unknown_mesh("/mesh", id));
    }
    let request = InspectRequest {
        entity: input.id,
        mesh_asset: input.mesh,
        world: input.world,
        tessellate: input.tessellate,
    };
    // The answer of the request has no place for the code of a damaged asset.
    match (&request.entity, &request.mesh_asset) {
        // This also checks each mesh. The registry passed over those that nobody had read.
        (None, None) => scene
            .mesh_assets
            .keys()
            .try_for_each(|id| scene.mesh(id).map(drop))?,
        (None, Some(id)) => drop(scene.mesh(id)?),
        (Some(id), _) if request.world => read_mesh_of(scene, id)?,
        (Some(_), _) => {}
    }
    // What is left is a placement that is too large for a number.
    let document = request
        .inspect(scene)
        .map_err(|error| Error::new(Code::SceneInvalid, "", error.0))?;
    Ok(Inspection(document))
}

fn read_mesh_of(scene: &Scene, entity: &str) -> Result<()> {
    if let EntityKind::Mesh {
        geometry: Geometry::Asset { id },
        ..
    } = &scene.entities[entity].content
    {
        scene.mesh(id)?;
    }
    Ok(())
}

// ---- usd.export ----

fn export_usd(cx: &mut ExternalContext, input: ExportRequest) -> Result<Exported> {
    if cx.is_in_project(Path::new(&input.output)) {
        let message = "the output is in the project folder, where nothing else is written";
        return Err(Error::new(Code::UsdOutputIsSource, "/output", message)
            .hint("choose a place outside the project"));
    }
    let written = usd::write(cx.registry(), cx.scene()?, None, &input);
    let (exported, warnings) = written.map_err(|e| {
        let code = Code::from_name(e.code).expect("the export makes its errors from codes");
        // These paths lead into the scene, not into the input.
        let in_scene = matches!(code, Code::SceneInvalid | Code::UsdValueOutOfRange);
        let (path, message) = if in_scene {
            (String::new(), format!("{} (at {})", e.message, e.path))
        } else {
            (e.path, e.message)
        };
        Error::new(code, path, message).hint(e.hint)
    })?;
    for warning in warnings {
        cx.warn(Warning {
            code: Code::from_name(warning.code).expect("the export makes its warnings from codes"),
            path: warning_path(&warning),
            message: match &warning.id {
                Some(id) => format!("{id}: {}", warning.message),
                None => warning.message,
            },
        });
    }
    Ok(exported)
}

/// The place in the scene document that a warning of the export is about.
fn warning_path(warning: &usd::Warning) -> String {
    match (&warning.id, warning.field) {
        (None, field) | (_, field @ ("active_camera" | "annotations")) => format!("/{field}"),
        (Some(id), "name" | "door") => pointer("/entities", id),
        (Some(id), _) => pointer("/mesh_assets", id),
    }
}

// ---- model packages ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

/// One JSON Schema for each document of a model package.
#[derive(Serialize, JsonSchema)]
struct Schemas(Value);

fn model_schema(_: &mut QueryContext, _: Nothing) -> Result<Schemas> {
    Ok(Schemas(model_package::schemas()))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportModel {
    /// The manifest.json of the package. Its scene is the file model.scene.json beside it.
    #[schemars(length(min = 1))]
    manifest: PathBuf,
    /// SHA-256 of the exact bytes of the manifest: 64 lowercase hexadecimal digits.
    #[schemars(length(equal = 64))]
    expected_manifest_sha256: String,
    /// The folder to make. It must not exist.
    #[schemars(length(min = 1))]
    output: PathBuf,
}

fn import_model(_: &mut ExternalContext, input: ImportModel) -> Result<Imported> {
    let receipt = model_package::import(model_package::ImportRequest {
        manifest: input.manifest,
        expected_manifest_sha256: input.expected_manifest_sha256,
        output: input.output,
    });
    match receipt {
        Receipt::Imported(imported) => Ok(*imported),
        Receipt::Failed(failure) => Err(model_error(&failure)),
    }
}

/// The code of a receipt has its domain before it.
fn model_error(failure: &Failure) -> Error {
    let error = &failure.error;
    let path = match error.stage {
        // The schema has checked everything else about the request.
        Stage::Request | Stage::ManifestHash => "/expected_manifest_sha256",
        Stage::StageOutput | Stage::SaveModel => "/output",
        _ => "/manifest",
    };
    let stage = json!(error.stage);
    let mut message = format!("{}: {}", stage.as_str().unwrap_or_default(), error.message);
    for (name, digest) in [
        ("manifest", &failure.observed_manifest_sha256),
        ("scene", &failure.observed_scene_sha256),
    ] {
        if let Some(digest) = digest {
            write!(message, " (observed {name} SHA-256 {digest})").expect("a String accepts text");
        }
    }
    let mut details = Map::from_iter([("stage".into(), stage)]);
    for (name, digest) in [
        (
            "observed_manifest_sha256",
            &failure.observed_manifest_sha256,
        ),
        ("observed_scene_sha256", &failure.observed_scene_sha256),
    ] {
        if let Some(digest) = digest {
            details.insert(name.into(), json!(digest));
        }
    }
    Error::new(model_code(error.code), path, message).details(details)
}

fn model_code(code: model_package::ErrorCode) -> Code {
    let name = json!(code);
    let name = format!("model.{}", name.as_str().unwrap_or_default());
    Code::from_name(&name).expect("a test finds every code of a receipt")
}

// ---- play.window ----

fn default_tick_rate() -> u32 {
    formora_core::game::DEFAULT_TICK_RATE
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PlayWindowInput {
    /// Open the interactive play window (must be true; pass `--window`).
    window: formora_core::json::Flag<true>,
    /// Optional output path for the recorded input log JSON file (must be outside the project folder).
    #[schemars(length(min = 1))]
    record: Option<PathBuf>,
    /// Allow overwriting an existing recorded input log file. Defaults to false.
    #[serde(default)]
    overwrite: bool,
    /// Fixed simulation tick rate in Hz (1..=240). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Explicit PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
}

fn play_window_op(
    cx: &mut ExternalContext,
    input: PlayWindowInput,
) -> Result<formora_game::PlayWindowSummary> {
    let _ = input.window;
    if let Some(record_path) = &input.record {
        crate::play_window::validate_record_path(
            record_path,
            cx.is_in_project(record_path),
            input.overwrite,
        )?;
    }
    let scene = cx.scene()?;
    let script_assets = formora_game::operations::load_script_assets(scene, |id| cx.asset(id))?;
    let config = formora_game::PlayWindowConfig {
        tick_rate: input.tick_rate,
        seed: input.seed,
        ..formora_game::PlayWindowConfig::default()
    };
    crate::play_window::run_window(
        scene,
        &script_assets,
        config,
        input.record.as_deref(),
        input.overwrite,
    )
}

// ---- package.run ----

fn default_shot_width() -> u32 {
    320
}

fn default_shot_height() -> u32 {
    240
}

// ---- view.open ----

fn default_view_width() -> u32 {
    formora_render::view::DEFAULT_VIEW_WIDTH
}

fn default_view_height() -> u32 {
    formora_render::view::DEFAULT_VIEW_HEIGHT
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PackageRunInput {
    /// Package directory containing manifest.json. Defaults to "." or adjacent to the running executable.
    dir: Option<String>,
    /// Number of fixed ticks to execute (0..=1,000,000).
    ticks: u64,
    /// Fixed tick rate in Hz (1..=240). Defaults to 60.
    #[serde(default = "default_tick_rate")]
    tick_rate: u32,
    /// Explicit PRNG seed. Defaults to 0.
    #[serde(default)]
    seed: u64,
    /// Optional path to an input log or replay JSON file.
    inputs: Option<String>,
    /// Capture a headless PNG every N ticks (must be >= 1).
    render_every: Option<u64>,
    /// Output directory for captured PNGs. Defaults to `<dir>/shots`.
    output: Option<String>,
    /// Capture width in pixels (16..=8192). Defaults to 320.
    #[serde(default = "default_shot_width")]
    width: u32,
    /// Capture height in pixels (16..=8192). Defaults to 240.
    #[serde(default = "default_shot_height")]
    height: u32,
    /// Allow overwriting existing PNG captures in `--output`. Defaults to false.
    #[serde(default)]
    overwrite: bool,
}

fn package_run_op(
    cx: &mut ExternalContext,
    input: PackageRunInput,
) -> Result<formora_game::package::PackageRunSummary> {
    let dir = formora_game::package::resolve_package_dir(input.dir.as_deref());
    let shots_dir = input
        .output
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("shots"));
    let options = formora_game::package::PackageRunOptions {
        ticks: input.ticks,
        tick_rate: input.tick_rate,
        seed: input.seed,
        inputs: input.inputs.as_deref().map(PathBuf::from),
        render_every: input.render_every,
    };
    let registry = cx.registry();
    let width = input.width;
    let height = input.height;
    let overwrite = input.overwrite;
    formora_game::package::run_package(&dir, &options, |snap, tick| {
        std::fs::create_dir_all(&shots_dir).map_err(|err| {
            Error::new(
                Code::RenderFailed,
                "/output",
                format!(
                    "cannot create shots directory {}: {err}",
                    shots_dir.display()
                ),
            )
        })?;
        let filename = format!("{tick:06}.png");
        let path = shots_dir.join(&filename);
        if path.symlink_metadata().is_ok() && !overwrite {
            return Err(Error::new(
                Code::RenderOutputExists,
                "/output",
                format!("capture {} already exists", path.display()),
            )
            .hint("pass overwrite: true or choose a new output directory"));
        }
        let req = formora_render::operations::ImageBytesRequest {
            width: Some(width),
            height: Some(height),
            view: None,
            passes: vec![formora_render::cpu_raster::RenderPass::Color],
            engine: formora_render::cpu_raster::RenderEngine::Auto,
            adapter: None,
            cluster_lod: false,
            pixel_error: 1.0,
            occlusion_culling: true,
        };
        let rendered = formora_render::operations::render_image_bytes(
            registry,
            snap,
            &req,
            width,
            formora_render::cpu_raster::MAX_IMAGE_SIDE,
        )?;
        std::fs::write(&path, &rendered.png).map_err(|err| {
            Error::new(
                Code::RenderFailed,
                "/output",
                format!("cannot write capture {}: {err}", path.display()),
            )
        })?;
        Ok(Some(filename))
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ViewOpenInput {
    /// Optional view state JSON file path or inline object (camera, mode, selected, overlays).
    #[serde(default)]
    state: Option<formora_render::view::ViewStateInput>,
    /// Window width in pixels (16..=8192). Defaults to 1280.
    #[serde(default = "default_view_width")]
    width: u32,
    /// Window height in pixels (16..=8192). Defaults to 800.
    #[serde(default = "default_view_height")]
    height: u32,
}

fn view_open_op(
    cx: &mut ExternalContext,
    input: ViewOpenInput,
) -> Result<crate::view_window::ViewOpenSummary> {
    if !(formora_render::cpu_raster::MIN_IMAGE_SIDE..=formora_render::cpu_raster::MAX_IMAGE_SIDE)
        .contains(&input.width)
    {
        return Err(Error::new(
            Code::RenderSizeLimit,
            "/width",
            format!("width must be between 16 and 8192, not {}", input.width),
        ));
    }
    if !(formora_render::cpu_raster::MIN_IMAGE_SIDE..=formora_render::cpu_raster::MAX_IMAGE_SIDE)
        .contains(&input.height)
    {
        return Err(Error::new(
            Code::RenderSizeLimit,
            "/height",
            format!("height must be between 16 and 8192, not {}", input.height),
        ));
    }
    let (patch, _) =
        formora_render::view::resolve_view_state_input(input.state.as_ref(), "/state")?;
    let scene = cx.scene()?;
    let state =
        formora_render::view::materialize_view_state(cx.registry(), scene, patch, "/state")?;
    if !crate::view_window::has_display() {
        return Err(crate::view_window::no_display_error(
            "no display server is available to open the view window",
        ));
    }
    let project_path = cx.project_path().ok_or_else(|| {
        Error::new(
            Code::ProjectRequired,
            "",
            "view.open requires a project folder",
        )
    })?;
    crate::view_window::run_window(project_path, state, input.width, input.height)
}

// ---- the reference ----

/// The text of `docs/reference/operations.md`.
pub fn reference(registry: &Registry) -> String {
    let mut out = String::from(
        "<!-- Generated by `formora ops reference`. Change the registration in Rust, not this file. -->\n\n\
         # Operation reference\n\n\
         [Operations](../operations.md) says how to call an operation and how to write one.\n\
         `formora ops describe NAME` prints the complete JSON Schemas, also of nested values.\n\n\
         ## Overview\n\n\
         | Operation | Effect | Summary |\n|---|---|---|\n",
    );
    let mut line = |text: String| {
        out.push_str(&text);
        out.push('\n');
    };
    for operation in registry.iter() {
        line(format!(
            "| [`{name}`](#{anchor}) | {effect} | {summary} |",
            name = operation.name(),
            anchor = operation.name().replace('.', ""),
            effect = effect(operation),
            summary = cell(operation.summary()),
        ));
    }
    line(
        "\n## Aliases\n\nA shorter command for an operation.\n\n| Alias | Operation |\n|---|---|"
            .into(),
    );
    for (alias, target) in registry.aliases() {
        line(format!("| `{alias}` | `{target}` |"));
    }
    line("\n## Operations".into());
    for operation in registry.iter() {
        line(format!("\n### {}\n", operation.name()));
        line(format!("{}.\n", operation.summary()));
        let project = match operation.project() {
            ProjectUse::Required => "Needs `--project`.",
            ProjectUse::Unchecked => "Needs `--project`, which can break the rules of the format.",
            ProjectUse::New => "Makes the folder that `--project` names.",
            ProjectUse::None => "Works without a project.",
        };
        line(format!("Effect: {}. {project}\n", effect(operation)));
        fields(&mut line, "Input", &operation.input_schema());
        fields(&mut line, "Result", &operation.output_schema());
        line("```sh".into());
        for (i, example) in operation.examples().iter().enumerate() {
            let project = match operation.project() {
                ProjectUse::None => "",
                _ => " --project room.formora",
            };
            if i != 0 {
                line(String::new());
            }
            for step in &example.after {
                line(call(
                    &step.operation,
                    " --project room.formora",
                    &step.input,
                ));
            }
            line(call(operation.name(), project, &example.input));
        }
        line("```".into());
    }
    line("\n## Error and warning codes\n\n| Code | Meaning |\n|---|---|".into());
    for code in Code::ALL {
        line(format!("| `{code}` | {} |", cell(code.meaning())));
    }
    out
}

fn effect(operation: &Operation) -> &'static str {
    match operation.effect() {
        Effect::Query => "query",
        Effect::Edit => "edit",
        Effect::External => "external",
    }
}

fn call(name: &str, project: &str, input: &Value) -> String {
    // A quote inside a quoted text of a shell.
    let input = input.to_string().replace('\'', r"'\''");
    format!("formora ops run {name}{project} --input '{input}'")
}

/// Text in one cell of a table.
fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// The fields of an object as a table, or one line about something else.
fn fields(line: &mut impl FnMut(String), title: &str, schema: &Value) {
    let describe = |schema: &Value| cell(schema["description"].as_str().unwrap_or_default());
    let Some(properties) = schema["properties"].as_object() else {
        match (title, describe(schema)) {
            ("Input", _) => line("Input: no fields.\n".into()),
            (_, text) if text.is_empty() => {
                line(format!("{title}: {}.\n", type_of(schema, schema)))
            }
            (_, text) => line(format!("{title}: {text}\n")),
        }
        return;
    };
    let input = title == "Input";
    line(format!(
        "| {title} | Type |{}Meaning |",
        if input { " Default | " } else { " " }
    ));
    line(
        if input {
            "|---|---|---|---|"
        } else {
            "|---|---|---|"
        }
        .into(),
    );
    let required = schema["required"].as_array();
    for (name, property) in properties {
        let default = match property.get("default") {
            _ if required.is_some_and(|names| names.contains(&json!(name))) => "required".into(),
            None | Some(Value::Null) => "-".into(),
            Some(value) => format!("`{value}`"),
        };
        line(format!(
            "| `{name}` | {} |{}{} |",
            cell(&type_of(schema, property)),
            if input {
                format!(" {default} | ")
            } else {
                " ".into()
            },
            describe(property),
        ));
    }
    line(String::new());
}

/// A short name for the type of a value. The limits of an input are in its description.
pub fn type_of(root: &Value, schema: &Value) -> String {
    let schema = crate::schema::resolve(root, schema);
    for keyword in ["anyOf", "oneOf"] {
        if let Some(variants) = schema[keyword].as_array() {
            let mut names: Vec<_> = variants
                .iter()
                .filter(|variant| variant["type"] != "null")
                .map(|variant| type_of(root, variant))
                .collect();
            names.dedup();
            return names.join(" or ");
        }
    }
    if let Some(only) = schema.get("const") {
        return only.to_string();
    }
    if let Some(values) = schema["enum"].as_array() {
        let values: Vec<_> = values.iter().map(Value::to_string).collect();
        return values.join(" or ");
    }
    let names: Vec<_> = crate::schema::types(schema)
        .into_iter()
        .filter(|name| *name != "null")
        .map(|name| match name {
            "array" => {
                let mut item = type_of(root, schema.get("items").unwrap_or(&Value::Null));
                if ["string", "number", "integer", "boolean", "object"].contains(&item.as_str()) {
                    item.push('s');
                }
                match (schema["minItems"].as_u64(), schema["maxItems"].as_u64()) {
                    (Some(min), Some(max)) if min == max => format!("list of {min} {item}"),
                    _ => format!("list of {item}"),
                }
            }
            name => name.into(),
        })
        .collect();
    if names.is_empty() {
        "any JSON".into()
    } else {
        names.join(" or ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_of_a_receipt_is_an_operation_code() {
        let schema = json!(schemars::schema_for!(model_package::ErrorCode));
        let names = schema["enum"].as_array().unwrap();
        for name in names {
            let code: model_package::ErrorCode = serde_json::from_value(name.clone()).unwrap();
            let expected = format!("model.{}", name.as_str().unwrap());
            assert_eq!(model_code(code).as_str(), expected);
        }
        assert_eq!(names.len(), 16);
    }
}
