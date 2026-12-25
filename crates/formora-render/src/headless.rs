//! Read-only CPU diagnostics. No window, GPU, session, file access or scene edit.
use crate::geometry;
use crate::scene::{EntityKind, Result, Scene, SceneError, fail};
use crate::transforms::world_matrices_validated;
use formora_core::error::Code;
use formora_core::operation::Registry;
use formora_mesh::surfaces::Surfaces;
use glam::DMat4;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn default_width() -> u32 {
    1280
}
fn default_height() -> u32 {
    800
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiagnoseRequest {
    /// Build the f32 vertices of the preview, without a GPU.
    #[serde(default)]
    pub geometry: bool,
    /// Add the row-major world matrices. Their digest is always reported.
    #[serde(default)]
    pub world: bool,
    /// Image width in pixels, for the camera.
    #[serde(default = "default_width")]
    pub width: u32,
    /// Image height in pixels, for the camera.
    #[serde(default = "default_height")]
    pub height: u32,
}

impl Default for DiagnoseRequest {
    fn default() -> Self {
        Self {
            geometry: false,
            world: false,
            width: default_width(),
            height: default_height(),
        }
    }
}

/// A triangle takes 144 bytes in the vertex stream, so this is 576 MB. Entities that share
/// a mesh repeat it in the stream, so the size of the scene file does not bound it.
const MAX_TRIANGLES: usize = 4_000_000;

const CHECKS: [&str; 5] = ["request", "validation", "transforms", "camera", "geometry"];

/// The checks that ran, in the order of `CHECKS`.
struct Checks(Vec<Value>);

impl Checks {
    fn run<T>(&mut self, code: &str, operation: impl FnOnce() -> Result<T>) -> Option<T> {
        let name = CHECKS[self.0.len()];
        match operation() {
            Ok(value) => {
                self.0.push(json!({"name":name,"status":"passed"}));
                Some(value)
            }
            Err(error) => {
                self.0.push(json!({"name":name,"status":"failed",
                    "error":{"code":code,"message":error.0}}));
                None
            }
        }
    }
}

fn hex(digest: Sha256) -> String {
    format!("{:x}", digest.finalize())
}

/// The report of `scene diagnose`. See `docs/scene-diagnose.md`.
pub fn diagnose(scene: &Scene, request: &DiagnoseRequest) -> Value {
    diagnose_with(&Registry::new(), scene, request)
}

/// [`diagnose`] with the evaluators of `registry` in the geometry.
pub(crate) fn diagnose_with(
    registry: &Registry,
    scene: &Scene,
    request: &DiagnoseRequest,
) -> Value {
    let mut report = json!({"schema_version":1,"passed":false,"revision":scene.revision,
        "counts":{"entities":scene.entities.len(),"mesh_assets":scene.mesh_assets.len(),
            "materials":scene.materials.len(),"annotations":scene.annotations.len()},
        "checks":null,"world_sha256":null,"world_matrices":null,"camera":null,"geometry":null});
    let mut checks = Checks(Vec::new());
    report["passed"] = json!(run(registry, scene, request, &mut report, &mut checks).is_some());
    for name in &CHECKS[checks.0.len()..] {
        let status = if *name == "geometry" && !request.geometry {
            "not_requested"
        } else {
            "skipped"
        };
        checks.0.push(json!({"name":name,"status":status}));
    }
    report["checks"] = Value::Array(checks.0);
    report
}

/// Fills the report until the first check fails.
fn run(
    registry: &Registry,
    scene: &Scene,
    request: &DiagnoseRequest,
    report: &mut Value,
    checks: &mut Checks,
) -> Option<()> {
    checks.run("diagnose.invalid_size", || {
        if request.width == 0 || request.height == 0 {
            fail("width and height must be at least 1")
        } else {
            Ok(())
        }
    })?;
    checks.run("diagnose.invalid_scene", || scene.validate())?;
    let world = checks.run("diagnose.transform_range", || {
        world_matrices_validated(scene)
    })?;
    let mut digest = Sha256::new();
    let mut matrices = serde_json::Map::new();
    for (id, matrix) in &world {
        let rows = matrix.transpose();
        digest.update(id.as_bytes());
        digest.update([0]);
        for value in rows.to_cols_array() {
            digest.update(value.to_le_bytes());
        }
        if request.world {
            matrices.insert(id.clone(), json!(rows.to_cols_array_2d()));
        }
    }
    report["world_sha256"] = json!(hex(digest));
    if request.world {
        report["world_matrices"] = Value::Object(matrices);
    }
    let camera = checks.run("diagnose.camera_range", || {
        geometry::camera(scene, request.width, request.height)
    })?;
    report["camera"] = json!({"position":camera.position.to_array(),
        "view_projection":camera.view_projection.transpose().to_cols_array_2d()});
    if request.geometry {
        let (code, drawn) = match registry.evaluate(scene) {
            Ok(evaluated) => prepare(geometry::drawn(&evaluated)),
            Err(error) => {
                let code = match error.code {
                    Code::LimitExceeded => "diagnose.geometry_limit",
                    _ => "diagnose.geometry_range",
                };
                (code, Err(SceneError::from(error)))
            }
        };
        let vertices = checks.run(code, || {
            let (scene, world) = drawn?;
            geometry::vertices_placed(&scene, &world)
        })?;
        let bounds = vertices.first().map(|first| {
            let start = (first.position, first.position);
            let (min, max) = vertices.iter().fold(start, |(min, max), vertex| {
                (
                    std::array::from_fn(|i| f32::min(min[i], vertex.position[i])),
                    std::array::from_fn(|i| f32::max(max[i], vertex.position[i])),
                )
            });
            json!({"min":min,"max":max})
        });
        report["geometry"] = json!({"precision":"f32_preview","vertices":vertices.len(),
            "triangles":vertices.len() / 3,"bounds":bounds,
            "sha256":hex(Sha256::new_with_prefix(bytemuck::cast_slice::<_, u8>(&vertices)))});
    }
    Some(())
}

/// What the renderer draws, and the matrix of each part.
type Drawn = (Scene, BTreeMap<String, DMat4>);

/// The code of the geometry check for what is drawn, and the reason to fail before any
/// vertex is made.
fn prepare((scene, world): Drawn) -> (&'static str, Result<Drawn>) {
    // A polygon that crosses itself passes validation and has its own correction.
    let mut surfaces = Surfaces::new(&scene);
    // Each annotation is a cube.
    let mut triangles = scene.annotations.len().saturating_mul(12);
    let surface = scene.entities.values().try_for_each(|entity| {
        if let EntityKind::Mesh { geometry, .. } = &entity.content {
            triangles = triangles.saturating_add(surfaces.triangles(geometry)?.len());
        }
        Ok(())
    });
    drop(surfaces);
    match surface {
        Err(error) => ("diagnose.invalid_surface", Err(error)),
        Ok(()) if triangles > MAX_TRIANGLES => (
            "diagnose.geometry_limit",
            fail(format!(
                "the scene has {triangles} triangles and the limit is {MAX_TRIANGLES}"
            )),
        ),
        Ok(()) => ("diagnose.geometry_range", Ok((scene, world))),
    }
}
