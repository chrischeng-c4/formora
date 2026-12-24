//! Read-only CPU diagnostics. No window, GPU, session, file access or scene edit.
use crate::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// The report of `scene diagnose`. See `docs/scene-diagnose.md`.
pub fn diagnose(scene: &Scene, request: &DiagnoseRequest) -> Value {
    let _ = (scene, request);
    todo!("scene diagnostics")
}
