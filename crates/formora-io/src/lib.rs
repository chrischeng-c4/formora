//! Pure safe Rust interchange for glTF 2.0 (`.gltf`, `.glb`), OBJ+MTL, STL and PLY.
//! See `docs/io.md`.
use formora_core::error::{Code, Error};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::Path;

pub mod operations;

/// Maximum input file size allowed for import and inspection (1 GiB).
pub const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;

/// Supported interchange formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Gltf,
    Glb,
    Obj,
    Stl,
    Ply,
}

impl Format {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gltf => "gltf",
            Self::Glb => "glb",
            Self::Obj => "obj",
            Self::Stl => "stl",
            Self::Ply => "ply",
        }
    }

    pub fn from_extension(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "gltf" => Some(Self::Gltf),
            "glb" => Some(Self::Glb),
            "obj" => Some(Self::Obj),
            "stl" => Some(Self::Stl),
            "ply" => Some(Self::Ply),
            _ => None,
        }
    }
}

/// Format selector for operation inputs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FormatArg {
    #[default]
    Auto,
    Gltf,
    Glb,
    Obj,
    Stl,
    Ply,
}

/// Up-axis selector for coordinate conversion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpAxisArg {
    #[default]
    Auto,
    Y,
    Z,
}

/// Resolved up-axis for an interchange file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpAxis {
    Y,
    Z,
}

/// One feature, property, or conversion detail that may lose fidelity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LossItem {
    /// Category of the loss or conversion notice.
    pub kind: String,
    /// Affected element or feature name.
    pub target: String,
    /// Human-readable description of what changed or was omitted.
    pub message: String,
}

/// Summary returned by `io.inspect`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct InspectResult {
    /// Detected or selected format.
    pub format: String,
    /// Number of scene nodes / objects / entities.
    pub entities: usize,
    /// Number of meshes.
    pub meshes: usize,
    /// Total vertices across meshes.
    pub vertices: usize,
    /// Total faces across meshes.
    pub faces: usize,
    /// Number of materials.
    pub materials: usize,
    /// glTF extensionsUsed entries, empty for other formats.
    pub extensions_used: Vec<String>,
    /// glTF extensionsRequired entries, empty for other formats.
    pub extensions_required: Vec<String>,
    /// Features or details that are dropped or converted on import.
    pub loss_report: Vec<LossItem>,
}

/// Summary returned by `io.import`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ImportResult {
    /// Detected or selected format.
    pub format: String,
    /// IDs of imported entities.
    pub entities: Vec<String>,
    /// IDs of imported mesh assets.
    pub meshes: Vec<String>,
    /// IDs of imported materials.
    pub materials: Vec<String>,
    /// Features or details that were dropped or converted during import.
    pub loss_report: Vec<LossItem>,
}

/// Summary returned by `io.export`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExportResult {
    /// Selected or inferred format.
    pub format: String,
    /// Path of the primary written output file.
    pub output: String,
    /// Total bytes written across the primary file and any companion file.
    pub bytes: u64,
    /// Number of exported entities.
    pub entities: usize,
    /// Total exported triangles (after triangulation for formats that require it).
    pub triangles: usize,
    /// Total exported faces (before triangulation for quad/n-gon formats).
    pub faces: usize,
    /// Features or details that were dropped or converted during export.
    pub loss_report: Vec<LossItem>,
}

/// Convert a Formora Z-up position/normal `(x, y, z)` to glTF Y-up `(x, z, -y)` (`det = +1`).
#[inline]
pub fn z_up_to_y_up_vec3(v: [f64; 3]) -> [f64; 3] {
    [v[0], v[2], -v[1]]
}

/// Convert a glTF Y-up position/normal `(x, y, z)` to Formora Z-up `(x, -z, y)` (`det = +1`).
#[inline]
pub fn y_up_to_z_up_vec3(v: [f64; 3]) -> [f64; 3] {
    [v[0], -v[2], v[1]]
}

/// Inspect an external interchange file without modifying any project.
pub fn inspect_file(
    _path: &Path,
    _format: FormatArg,
    _up_axis: UpAxisArg,
    _scale: f64,
) -> Result<InspectResult, Error> {
    Err(Error::new(
        Code::IoUnsupportedFeature,
        "/file",
        "io.inspect is not implemented yet",
    ))
}
