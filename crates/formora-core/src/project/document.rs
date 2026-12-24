//! `project.json`: the scene with the names of its meshes. Formora writes it in one form.
use super::{AssetId, MAX_DOCUMENT_BYTES, SCHEMA_VERSION};
use crate::error::{Code, Error};
use crate::json::{pointer, value_from_slice};
use crate::mesh::MeshHandle;
use crate::operation::Result;
use crate::scene::Scene;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

pub(crate) const NAME: &str = "project.json";
const MESHES: &str = "mesh_assets";

/// The scene as JSON without its meshes.
pub(crate) fn without_meshes(scene: &Scene) -> Value {
    let scene = Scene {
        mesh_assets: BTreeMap::new(),
        ..scene.clone()
    };
    // Every key of a scene is text.
    serde_json::to_value(scene).expect("a scene is JSON")
}

/// The document of a scene.
pub(super) fn of(scene: &Scene) -> Value {
    let mut document = without_meshes(scene);
    document["schema_version"] = json!(SCHEMA_VERSION);
    if !scene.mesh_assets.is_empty() {
        let name = |(id, mesh): (&String, &MeshHandle)| {
            (id.clone(), json!({ "asset": mesh.id().to_string() }))
        };
        let names: Map<_, _> = scene.mesh_assets.iter().map(name).collect();
        document[MESHES] = names.into();
    }
    // A feature of serde_json that any crate can turn on would keep another order.
    document.sort_all_objects();
    document
}

/// The one form of a document as text.
pub(super) fn to_bytes(document: &Value) -> Result<Vec<u8>> {
    // Neither JSON values nor a Vec can fail.
    let mut bytes = serde_json::to_vec_pretty(document).expect("a JSON value serializes");
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_DOCUMENT_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

pub(super) fn too_large() -> Error {
    let message = format!("{NAME} has at most {MAX_DOCUMENT_BYTES} bytes");
    Error::new(Code::LimitExceeded, "", message)
}

fn corrupt(path: impl Into<String>, message: impl Into<String>) -> Error {
    Error::new(Code::ProjectCorrupt, path, message)
}

/// The scene of a document that was read from the project at `folder`.
pub(super) fn from_bytes(bytes: &[u8], folder: &Arc<Path>) -> Result<Scene> {
    let document = value_from_slice(bytes)
        .map_err(|error| corrupt("", format!("{NAME} is not JSON: {error}")))?;
    to_scene(document, folder)
}

/// Accepts one schema version. Others can have any fields, so this comes before the rest.
pub(super) fn check_version(version: Option<&Value>, known: u32, path: &str) -> Result<()> {
    match version.map(Value::as_u64) {
        Some(Some(version)) if version == u64::from(known) => Ok(()),
        Some(Some(version)) => {
            let message = format!("the schema version is {version}, and this needs {known}");
            let error = Error::new(Code::SchemaUnsupportedVersion, path, message);
            if version > u64::from(SCHEMA_VERSION) {
                return Err(error.hint("a later version needs a later formora"));
            }
            Err(error)
        }
        _ => Err(corrupt(path, "schema_version is not a whole number")),
    }
}

/// The meshes are not read.
pub(super) fn to_scene(mut document: Value, folder: &Arc<Path>) -> Result<Scene> {
    let Some(fields) = document.as_object_mut() else {
        return Err(corrupt("", format!("{NAME} is not a JSON object")));
    };
    check_version(fields.get("schema_version"), SCHEMA_VERSION, "")?;
    let meshes = fields.remove(MESHES);
    // In memory a scene has the version of the form that stands alone.
    fields.insert(
        "schema_version".into(),
        json!(Scene::default().schema_version),
    );
    let mut scene: Scene = serde_json::from_value(document)
        .map_err(|error| corrupt("", format!("{NAME} is not a scene document: {error}")))?;
    let place = format!("/{MESHES}");
    let meshes = match meshes {
        None => Map::new(),
        Some(Value::Object(meshes)) => meshes,
        Some(_) => return Err(corrupt(place, "this is not an object")),
    };
    for (id, mesh) in meshes {
        let place = pointer(&place, &id);
        let asset = match &mesh {
            Value::Object(fields) if fields.keys().all(|name| name == "asset") => &mesh["asset"],
            _ => return Err(corrupt(place, "a mesh has only the field asset")),
        };
        let asset: AssetId = asset
            .as_str()
            .unwrap_or_default()
            .parse()
            .map_err(|error| {
                let path = format!("{place}/asset");
                Error { path, ..error }
            })?;
        let mesh = MeshHandle::stored(Arc::clone(folder), asset);
        scene.mesh_assets.insert(id, mesh);
    }
    Ok(scene)
}
