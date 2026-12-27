//! Registered operations for `formora-io`: `io.import`, `io.export`, `io.inspect`.
use crate::{
    ExportResult, FormatArg, ImportResult, InspectResult, UpAxisArg,
    export_from_scene_with_options, import_into_scene, inspect_file,
};
use formora_core::error::{Code, Error};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use std::path::Path;

fn default_scale() -> f64 {
    1.0
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ImportInput {
    /// Path to the input file (.gltf, .glb, .obj, .stl, .ply). Max size 1 GiB.
    #[schemars(length(min = 1))]
    file: String,
    /// Input format; auto infers from extension.
    #[serde(default)]
    format: FormatArg,
    /// Source up axis; auto uses y for glTF/GLB and z for OBJ/STL/PLY.
    #[serde(default)]
    up_axis: UpAxisArg,
    /// Uniform scale factor applied to imported positions and translations. Must be finite and > 0.
    #[serde(default = "default_scale")]
    #[schemars(extend("exclusiveMinimum" = 0.0))]
    scale: f64,
    /// Optional ID prefix for imported entities, meshes, and materials.
    prefix: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExportInput {
    /// Destination file path outside the project folder.
    #[schemars(length(min = 1))]
    output: String,
    /// Output format; auto infers from output extension.
    #[serde(default)]
    format: FormatArg,
    /// Optional entity IDs to export (includes descendants and referenced meshes). Omit for whole scene.
    ids: Option<Vec<String>>,
    /// Optional animation action IDs to export into glTF/GLB.
    actions: Option<Vec<String>>,
    /// Frame rate (1..=240, default 30) used when baking non-glTF drivers, constraints, or state machines.
    bake_fps: Option<f64>,
    /// Target up axis; auto uses y for glTF/GLB and z for OBJ/STL/PLY.
    #[serde(default)]
    up_axis: UpAxisArg,
    /// Uniform scale factor applied to exported positions and translations. Must be finite and > 0.
    #[serde(default = "default_scale")]
    #[schemars(extend("exclusiveMinimum" = 0.0))]
    scale: f64,
    /// Write ASCII instead of binary little-endian (STL and PLY only).
    #[serde(default)]
    ascii: bool,
    /// Allow overwriting an existing output file (and companion .bin/.mtl file).
    #[serde(default)]
    overwrite: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct InspectInput {
    /// Path to the file to inspect (.gltf, .glb, .obj, .stl, .ply). Max size 1 GiB.
    #[schemars(length(min = 1))]
    file: String,
    /// Input format; auto infers from extension.
    #[serde(default)]
    format: FormatArg,
    /// Source up axis; auto uses y for glTF/GLB and z for OBJ/STL/PLY.
    #[serde(default)]
    up_axis: UpAxisArg,
    /// Uniform scale factor for inspection. Must be finite and > 0.
    #[serde(default = "default_scale")]
    #[schemars(extend("exclusiveMinimum" = 0.0))]
    scale: f64,
}

fn import_op(cx: &mut EditContext, input: ImportInput) -> Result<ImportResult> {
    import_into_scene(
        cx.scene_mut(),
        Path::new(&input.file),
        input.format,
        input.up_axis,
        input.scale,
        input.prefix.as_deref(),
    )
}

fn export_op(cx: &mut ExternalContext, input: ExportInput) -> Result<ExportResult> {
    let out_path = Path::new(&input.output);
    if cx.is_in_project(out_path) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "cannot export inside the project folder",
        )
        .hint("choose an output path outside the project folder"));
    }
    let (result, warnings) = export_from_scene_with_options(
        cx.scene()?,
        out_path,
        input.format,
        input.ids.as_deref(),
        input.actions.as_deref(),
        input.bake_fps,
        input.up_axis,
        input.scale,
        input.ascii,
        input.overwrite,
    )?;
    for w in warnings {
        cx.warn(w);
    }
    Ok(result)
}

fn inspect_op(_cx: &mut QueryContext, input: InspectInput) -> Result<InspectResult> {
    inspect_file(
        Path::new(&input.file),
        input.format,
        input.up_axis,
        input.scale,
    )
}

/// Registers `io.import`, `io.export`, and `io.inspect`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = json!({"id": "box", "kind": "cube"});
    for operation in [
        Operation::edit(
            "io.import",
            "Import glTF, GLB, OBJ, STL or PLY meshes, materials and hierarchy",
            import_op,
        )
        .example(json!({"file": "triangle.glb"})),
        Operation::external(
            "io.export",
            "Export the scene or selected entities to glTF, GLB, OBJ, STL or PLY",
            export_op,
        )
        .example_after(
            [("scene.create", cube)],
            json!({"output": "box.glb", "ids": ["box"]}),
        ),
        Operation::query(
            "io.inspect",
            "Inspect a glTF, GLB, OBJ, STL or PLY file and report lossy features",
            inspect_op,
        )
        .without_project()
        .example(json!({"file": "triangle.glb"})),
    ] {
        registry.add(operation)?;
    }
    crate::fbx::register(registry)?;
    crate::alembic::register(registry)?;
    Ok(())
}
