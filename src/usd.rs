//! Static USD ASCII export of a scene. See `docs/usd-export.md` for the profile.
use crate::scene::Scene;
use serde::Serialize;

pub const MAX_OUTPUT_BYTES: usize = 256 * 1024 * 1024;

/// What the file describes. An asset that two entities use counts twice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub entities: usize,
    pub meshes: usize,
    pub points: usize,
    pub faces: usize,
    pub materials: usize,
    pub cameras: usize,
    pub lights: usize,
}

/// Data of the scene that the file does not hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Warning {
    pub code: &'static str,
    /// An entity or mesh asset ID. `None` for the scene.
    pub id: Option<String>,
    pub field: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub path: String,
    pub hint: String,
}

#[derive(Debug)]
pub struct Document {
    pub text: String,
    pub counts: Counts,
    pub warnings: Vec<Warning>,
}

/// The USD text of the whole scene, or of the entities `ids` with their descendants.
pub fn document(
    scene: &Scene,
    ids: Option<&[String]>,
    max_bytes: usize,
) -> Result<Document, Error> {
    let _ = (scene, ids, max_bytes);
    todo!("usd.export is not implemented")
}
