//! The operations on mesh assets. See `docs/operations.md`.
use crate::{DiagnosticCode, Tessellate};
use formora_core::error::{Code, Error};
use formora_core::json::pointer;
use formora_core::mesh::MeshAsset;
use formora_core::operation::{
    EditContext, Operation, RegistrationError, Registry, Result, Warning,
};
use formora_core::scene::{Command, check_new_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// Calls [`Registry::add`] for each operation of this crate.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let triangle = json!({"mesh": "tri", "asset": {
        "vertices": {"a": [0, 0, 0], "b": [1, 0, 0], "c": [0, 1, 0]},
        "triangles": {"t": {
            "vertices": ["a", "b", "c"], "uv_layers": {}, "corner_normals": null, "material_slot": null
        }},
        "material_slots": []
    }});
    for operation in [
        Operation::edit(
            "mesh.set_asset",
            "Create or replace a mesh asset with its vertices, faces and attributes",
            set_asset,
        )
        .example(triangle.clone()),
        Operation::edit(
            "mesh.set_vertices",
            "Move vertices of a mesh asset by their IDs",
            set_vertices,
        )
        .example_after(
            [("mesh.set_asset", triangle.clone())],
            json!({"mesh": "tri", "positions": {"c": [0, 2, 0]}}),
        ),
        Operation::edit(
            "mesh.delete_asset",
            "Delete a mesh asset that no entity uses",
            delete_asset,
        )
        .example_after([("mesh.set_asset", triangle)], json!({"mesh": "tri"})),
    ] {
        registry.add(operation)?;
    }
    crate::feedback::register(registry)?;
    Ok(())
}

/// What an edit made or changed.
#[derive(Serialize, JsonSchema)]
struct Target {
    /// The ID from the input.
    mesh: String,
}

/// The commands of `scene apply` call the mesh `id`.
fn apply(cx: &mut EditContext, command: &Command) -> Result<()> {
    command.apply(cx.scene_mut()).map_err(|error| match error {
        Error { path, .. } if path == "/id" => Error {
            path: "/mesh".into(),
            ..error
        },
        error => error,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetAsset {
    /// The mesh asset. A new ID has 1 to 128 of A-Z a-z 0-9 _ -
    #[schemars(length(min = 1, max = 128))]
    mesh: String,
    /// The whole mesh. Positions are in metres, and faces are counterclockwise from the front.
    asset: MeshAsset,
}

fn set_asset(cx: &mut EditContext, input: SetAsset) -> Result<Target> {
    check_new_id("/mesh", &input.mesh)?;
    let mesh = input.mesh;
    let command = Command::SetMeshAsset {
        id: mesh.clone(),
        asset: input.asset,
    };
    apply(cx, &command)?;
    warn_about_polygons(cx, &mesh);
    Ok(Target { mesh })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetVertices {
    /// The mesh asset.
    mesh: String,
    /// The new position x, y, z in metres for each vertex ID. Other vertices stay.
    positions: BTreeMap<String, [f64; 3]>,
}

fn set_vertices(cx: &mut EditContext, input: SetVertices) -> Result<Target> {
    let mesh = input.mesh;
    let command = Command::SetMeshVertices {
        id: mesh.clone(),
        positions: input.positions,
    };
    apply(cx, &command)?;
    warn_about_polygons(cx, &mesh);
    Ok(Target { mesh })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeleteAsset {
    /// The mesh asset. No entity may use it.
    mesh: String,
}

fn delete_asset(cx: &mut EditContext, input: DeleteAsset) -> Result<Target> {
    let mesh = input.mesh;
    apply(cx, &Command::DeleteMeshAsset { id: mesh.clone() })?;
    Ok(Target { mesh })
}

/// Reports what the caller would otherwise only learn at the next image.
fn warn_about_polygons(cx: &mut EditContext, mesh: &str) {
    // The registry refuses an invalid mesh after the handler, with the reason.
    let Ok(Ok(tessellation)) = cx.scene().mesh(mesh).map(Tessellate::tessellate) else {
        return;
    };
    for diagnostic in tessellation.diagnostics {
        let code = match diagnostic.code {
            DiagnosticCode::DegeneratePolygon => Code::MeshDegeneratePolygon,
            DiagnosticCode::SelfIntersectingPolygon => Code::MeshSelfIntersectingPolygon,
            DiagnosticCode::CollapsedPolygonCorners => Code::MeshCollapsedPolygonCorners,
        };
        cx.warn(Warning {
            code,
            message: format!("polygon {:?}: {}", diagnostic.polygon, code.meaning()),
            path: pointer(
                &format!("/mesh_assets/{mesh}/polygons"),
                &diagnostic.polygon,
            ),
        });
    }
}
