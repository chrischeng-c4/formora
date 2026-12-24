//! Shared, locked, persist-on-success operations for agent interfaces.
use crate::mesh::{Tessellate, TessellationDiagnostic};
use crate::scene::{
    Command, Editor, EntityKind, Geometry, Result, Scene, SceneError, fail, unknown_entity,
};
use crate::transforms::world_matrix;
use formora_core::files::FileLock;
use formora_mesh::tessellate_valid;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplyRequest {
    pub expected_revision: u64,
    pub commands: Vec<Command>,
}

#[derive(Debug, Serialize)]
pub struct AssetDiagnostic {
    pub mesh_asset: String,
    #[serde(flatten)]
    pub diagnostic: TessellationDiagnostic,
}

/// What agent interfaces answer after a successful apply.
#[derive(Debug, Serialize)]
pub struct ApplyReply {
    pub revision: u64,
    /// Problems in the mesh assets that this batch added or changed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<AssetDiagnostic>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UndoRequest {
    pub expected_revision: u64,
}

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InspectRequest {
    pub entity: Option<String>,
    pub mesh_asset: Option<String>,
    /// With an entity: add its world matrix and the world position of its vertices.
    #[serde(default)]
    pub world: bool,
    /// With a mesh asset: add the triangles of its polygons and diagnostics.
    #[serde(default)]
    pub tessellate: bool,
}

/// Vertices of the geometry before the entity transform. Cubes and planes have no
/// stored vertices, so they get names here.
fn local_vertices(scene: &Scene, geometry: &Geometry) -> Result<BTreeMap<String, [f64; 3]>> {
    let (count, size) = match geometry {
        Geometry::Asset { id } => return Ok(scene.mesh(id)?.vertices.clone()),
        Geometry::Cube { size } => (8, *size),
        Geometry::Plane { size: [x, y] } => (4, [*x, *y, 0.0]),
    };
    let vertices = (0..count).map(|i| {
        let corner =
            std::array::from_fn(|axis| size[axis] * if (i >> axis) & 1 == 0 { -0.5 } else { 0.5 });
        (format!("builtin_v{i}"), corner)
    });
    Ok(vertices.collect())
}

impl InspectRequest {
    /// The CLI can inspect a saved scene without taking the writer lock.
    pub fn inspect(&self, scene: &Scene) -> Result<Value> {
        let revision = scene.revision;
        if self.world && self.entity.is_none() {
            return fail("world needs an entity");
        }
        if self.tessellate && self.mesh_asset.is_none() {
            return fail("tessellate needs a mesh_asset");
        }
        match (&self.entity, &self.mesh_asset) {
            (Some(_), Some(_)) => fail("inspect accepts either entity or mesh_asset"),
            (None, None) => Ok(json!({"revision":revision,"scene":scene})),
            (Some(id), None) => {
                let entity = scene
                    .entities
                    .get(id)
                    .ok_or_else(|| unknown_entity("/entity", id))?;
                let mut result = json!({"revision":revision,"id":id,"entity":entity});
                if self.world {
                    let matrix = world_matrix(scene, id)?;
                    // Rows, so that it reads like the matrix on paper.
                    result["world_matrix"] = json!(matrix.transpose().to_cols_array_2d());
                    if let EntityKind::Mesh { geometry, .. } = &entity.content {
                        let vertices: BTreeMap<_, _> = local_vertices(scene, geometry)?
                            .into_iter()
                            .map(|(id, p)| (id, matrix.transform_point3(p.into()).to_array()))
                            .collect();
                        result["world_vertices"] = json!(vertices);
                    }
                }
                Ok(result)
            }
            (None, Some(id)) => {
                let asset = scene.mesh(id)?;
                let mut result = json!({"revision":revision,"id":id,"mesh_asset":asset});
                if self.tessellate {
                    result["tessellation"] = json!(asset.tessellate()?);
                }
                Ok(result)
            }
        }
    }
}

/// Locks one scene file for writing. Also gives the resolved path, which stays the same if
/// the scene is a link.
fn lock(path: &Path) -> Result<(PathBuf, FileLock)> {
    let failed = |error: std::io::Error| SceneError(error.to_string());
    let nameless = || SceneError("scene path needs a filename".into());
    let path = if path.exists() {
        path.canonicalize().map_err(failed)?
    } else {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        parent
            .canonicalize()
            .map_err(failed)?
            .join(path.file_name().ok_or_else(nameless)?)
    };
    let name = path.file_name().ok_or_else(nameless)?.to_string_lossy();
    let lock = FileLock::take(&path.with_file_name(format!(".{name}.formora.lock")))?;
    Ok((path, lock))
}

pub struct Session {
    editor: Editor,
    path: PathBuf,
    _lock: FileLock,
}

impl Session {
    pub fn open(path: &Path) -> Result<Self> {
        let (path, lock) = lock(path)?;
        let editor = Editor::new(Scene::load(&path)?)?;
        Ok(Self {
            editor,
            path,
            _lock: lock,
        })
    }

    pub fn create(path: &Path, scene: Scene) -> Result<Self> {
        let (path, lock) = lock(path)?;
        if path.exists() {
            return Err(SceneError(
                "scene already exists; initialization never overwrites a scene".into(),
            ));
        }
        let editor = Editor::new(scene)?;
        editor.scene().save(&path)?;
        Ok(Self {
            editor,
            path,
            _lock: lock,
        })
    }

    pub fn scene(&self) -> &Scene {
        self.editor.scene()
    }

    /// The scene file that this session writes.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn inspect(&self, request: InspectRequest) -> Result<Value> {
        request.inspect(self.scene())
    }

    pub fn apply(&mut self, request: ApplyRequest) -> Result<u64> {
        let mut candidate = self.editor.clone();
        let revision = candidate.apply(&request.commands, Some(request.expected_revision))?;
        candidate.scene().save(&self.path)?;
        self.editor = candidate;
        Ok(revision)
    }

    /// Apply, and report what the caller would otherwise only learn at the next render.
    pub fn apply_reply(&mut self, request: ApplyRequest) -> Result<ApplyReply> {
        let before = self.scene().mesh_assets.clone();
        let revision = self.apply(request)?;
        let diagnostics = self
            .scene()
            .loaded_meshes()
            .filter(|(id, _)| before.get(*id) != self.scene().mesh_assets.get(*id))
            .flat_map(|(id, asset)| {
                let found = tessellate_valid(asset).diagnostics;
                found.into_iter().map(|diagnostic| AssetDiagnostic {
                    mesh_asset: id.clone(),
                    diagnostic,
                })
            })
            .collect();
        Ok(ApplyReply {
            revision,
            diagnostics,
        })
    }

    pub fn undo(&mut self, request: UndoRequest) -> Result<u64> {
        let mut candidate = self.editor.clone();
        let revision = candidate.undo(Some(request.expected_revision))?;
        candidate.scene().save(&self.path)?;
        self.editor = candidate;
        Ok(revision)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn closing_session_releases_lock_even_if_a_child_inherited_its_descriptor() {
        let root = std::env::temp_dir().join(format!(
            "formora-inherited-lock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("scene.json");
        let session = Session::create(&path, Scene::default()).unwrap();
        // dup shares an open-file description, just as the fork/exec window does.
        let inherited = session._lock.0.try_clone().unwrap();
        drop(session);
        let next =
            Session::open(&path).expect("the ended session must release ownership immediately");
        drop(next);
        drop(inherited);
        std::fs::remove_dir_all(root).unwrap();
    }
}
