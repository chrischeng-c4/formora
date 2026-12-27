//! Pure safe Rust interchange for glTF 2.0 (`.gltf`, `.glb`), OBJ+MTL, STL and PLY.
//! See `docs/io.md`.
use formora_core::error::{Code, Error, quoted};
use formora_core::mesh::MeshHandle;
use formora_core::mesh::UvLayout;
use formora_core::mesh::topology::{
    AssetRest, AttributeType, Domain, MAX_FACE_CORNERS, MAX_FACES, MAX_VERTICES, Mesh,
    Value as Attr,
};
use formora_core::operation::Warning;
use formora_core::scene::{Entity, EntityKind, Geometry, Material, Scene, Transform};
use formora_core::transforms::TransformRotation;
use glam::{DMat4, DQuat};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub mod alembic;
mod anim_bridge;
pub mod fbx;
mod gltf;
mod obj;
pub mod operations;
mod ply;
mod stl;
pub mod usd;

/// Maximum input file size allowed for import and inspection (512 MiB).
pub const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum JSON payload size for glTF files and GLB JSON chunks (256 MiB).
pub(crate) const MAX_JSON_BYTES: usize = 256 * 1024 * 1024;
/// Maximum node hierarchy depth.
pub(crate) const MAX_NODE_DEPTH: usize = 1024;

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
    /// IDs of imported rigs.
    #[serde(default)]
    pub rigs: Vec<String>,
    /// IDs of imported animation actions.
    #[serde(default)]
    pub actions: Vec<String>,
    /// IDs of imported shape keys (`<mesh>/<key>`).
    #[serde(default)]
    pub shape_keys: Vec<String>,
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

// ---- Intermediate representation ----

#[derive(Debug, Clone, Default)]
pub(crate) struct IoScene {
    pub nodes: Vec<IoNode>,
    pub meshes: Vec<IoMesh>,
    pub materials: Vec<IoMaterial>,
    pub skins: Vec<IoSkin>,
    pub animations: Vec<IoAnimation>,
    pub extensions_used: Vec<String>,
    pub extensions_required: Vec<String>,
    pub loss_report: Vec<LossItem>,
}

#[derive(Debug, Clone)]
pub(crate) struct IoNode {
    pub name: String,
    pub parent: Option<usize>,
    pub mesh: Option<usize>,
    pub skin: Option<usize>,
    pub translation: [f64; 3],
    pub rotation: [f64; 4],
    pub scale: [f64; 3],
}

#[derive(Debug, Clone)]
pub(crate) struct IoSkin {
    pub name: String,
    /// Node indices in `IoScene::nodes`.
    pub joints: Vec<usize>,
    /// Column-major 4x4 inverse bind matrices corresponding to `joints`.
    pub inverse_bind: Vec<[[f64; 4]; 4]>,
}

#[derive(Debug, Clone)]
pub(crate) struct IoMorphTarget {
    pub name: String,
    /// Position deltas per vertex in `IoMesh::positions` order.
    pub deltas: Vec<[f64; 3]>,
    pub weight: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IoAnimInterp {
    Linear,
    Step,
    CubicSpline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IoAnimPath {
    Translation,
    Rotation,
    Scale,
    Weights,
}

#[derive(Debug, Clone)]
pub(crate) struct IoAnimChannel {
    pub target_node: usize,
    pub path: IoAnimPath,
    pub interpolation: IoAnimInterp,
    pub times: Vec<f64>,
    /// Flattened values:
    /// - Translation/Scale: `times.len()` entries of `[x, y, z]` (or `3 * times.len()` for CubicSpline `[in, val, out]`)
    /// - Rotation: `times.len()` entries of `[x, y, z, w]` (or `3 * times.len()` for CubicSpline)
    /// - Weights: `times.len() * target_count` scalars (or `3 * times.len() * target_count` for CubicSpline)
    pub values: Vec<f64>,
}

#[derive(Debug, Clone)]
pub(crate) struct IoAnimEvent {
    pub name: String,
    pub from: f64,
    pub to: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct IoAnimation {
    pub name: String,
    pub channels: Vec<IoAnimChannel>,
    pub events: Vec<IoAnimEvent>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct IoMesh {
    pub name: String,
    pub positions: Vec<[f64; 3]>,
    pub faces: Vec<Vec<u32>>,
    pub corner_uvs: Option<Vec<Vec<[f64; 2]>>>,
    pub corner_normals: Option<Vec<Vec<[f64; 3]>>>,
    pub corner_colors: Option<Vec<Vec<[f64; 4]>>>,
    pub face_materials: Option<Vec<Option<usize>>>,
    /// Up to 8 `(joint_index_in_skin, weight)` influences per vertex in `positions` order.
    pub skin_weights: Option<Vec<Vec<(u16, f64)>>>,
    /// Morph targets (relative position deltas) in deterministic order.
    pub morph_targets: Vec<IoMorphTarget>,
}

#[derive(Debug, Clone)]
pub(crate) struct IoMaterial {
    pub name: String,
    pub base_color: [f64; 4],
    pub roughness: f64,
    pub metallic: f64,
}

impl Default for IoMaterial {
    fn default() -> Self {
        Self {
            name: "material".into(),
            base_color: [1.0, 1.0, 1.0, 1.0],
            roughness: 1.0,
            metallic: 0.0,
        }
    }
}

impl IoScene {
    pub(crate) fn loss(
        &mut self,
        kind: &str,
        target: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.loss_report.push(LossItem {
            kind: kind.into(),
            target: target.into(),
            message: message.into(),
        });
    }
}

// ---- Coordinate transforms & numeric hygiene ----

#[inline]
pub(crate) fn norm_f64(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

#[inline]
pub(crate) fn norm_f32(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

#[inline]
pub(crate) fn pos_key_f64(p: [f64; 3]) -> [u64; 3] {
    [
        norm_f64(p[0]).to_bits(),
        norm_f64(p[1]).to_bits(),
        norm_f64(p[2]).to_bits(),
    ]
}

#[inline]
pub(crate) fn pos_key_f32(p: [f32; 3]) -> [u32; 3] {
    [
        norm_f32(p[0]).to_bits(),
        norm_f32(p[1]).to_bits(),
        norm_f32(p[2]).to_bits(),
    ]
}

#[inline]
pub(crate) fn normalize_vec3(v: [f64; 3]) -> [f64; 3] {
    let max_abs = v[0].abs().max(v[1].abs()).max(v[2].abs());
    if !max_abs.is_finite() || max_abs == 0.0 {
        return [0.0, 0.0, 0.0];
    }
    let sx = v[0] / max_abs;
    let sy = v[1] / max_abs;
    let sz = v[2] / max_abs;
    let len = libm::sqrt(sx * sx + sy * sy + sz * sz);
    [norm_f64(sx / len), norm_f64(sy / len), norm_f64(sz / len)]
}

#[inline]
pub(crate) fn face_normal(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> [f64; 3] {
    let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    normalize_vec3([
        ab[1] * ac[2] - ab[2] * ac[1],
        ab[2] * ac[0] - ab[0] * ac[2],
        ab[0] * ac[1] - ab[1] * ac[0],
    ])
}

/// Convert a Formora Z-up position/normal `(x, y, z)` to glTF Y-up `(x, z, -y)` (`det = +1`).
#[inline]
pub fn z_up_to_y_up_vec3(v: [f64; 3]) -> [f64; 3] {
    [norm_f64(v[0]), norm_f64(v[2]), norm_f64(-v[1])]
}

/// Convert a glTF Y-up position/normal `(x, y, z)` to Formora Z-up `(x, -z, y)` (`det = +1`).
#[inline]
pub fn y_up_to_z_up_vec3(v: [f64; 3]) -> [f64; 3] {
    [norm_f64(v[0]), norm_f64(-v[2]), norm_f64(v[1])]
}

/// Convert a Formora Z-up quaternion `[qx, qy, qz, qw]` to glTF Y-up `[qx, qz, -qy, qw]`.
#[inline]
pub fn z_up_to_y_up_quat(q: [f64; 4]) -> [f64; 4] {
    [
        norm_f64(q[0]),
        norm_f64(q[2]),
        norm_f64(-q[1]),
        norm_f64(q[3]),
    ]
}

/// Convert a glTF Y-up quaternion `[qx, qy, qz, qw]` to Formora Z-up `[qx, -qz, qy, qw]`.
#[inline]
pub fn y_up_to_z_up_quat(q: [f64; 4]) -> [f64; 4] {
    [
        norm_f64(q[0]),
        norm_f64(-q[2]),
        norm_f64(q[1]),
        norm_f64(q[3]),
    ]
}

/// Convert a Formora Z-up 4x4 column-major matrix to glTF Y-up via similarity transform `C * M * C^-1`.
#[inline]
pub fn z_up_to_y_up_mat4(m: [[f64; 4]; 4], scale: f64, is_inverse: bool) -> [[f64; 4]; 4] {
    // C maps (x, y, z) -> (x, z, -y); C^-1 maps (x, y, z) -> (x, -z, y).
    let c = DMat4::from_cols(
        glam::DVec4::new(1.0, 0.0, 0.0, 0.0),
        glam::DVec4::new(0.0, 0.0, -1.0, 0.0),
        glam::DVec4::new(0.0, 1.0, 0.0, 0.0),
        glam::DVec4::new(0.0, 0.0, 0.0, 1.0),
    );
    let mut out = c * DMat4::from_cols_array_2d(&m) * c.transpose();
    if scale != 1.0 {
        let s = if is_inverse { 1.0 / scale } else { scale };
        out.w_axis.x *= s;
        out.w_axis.y *= s;
        out.w_axis.z *= s;
    }
    out.to_cols_array_2d().map(|col| col.map(norm_f64))
}

/// Convert a glTF Y-up 4x4 column-major matrix to Formora Z-up via similarity transform `C^-1 * M * C`.
#[inline]
pub fn y_up_to_z_up_mat4(m: [[f64; 4]; 4], scale: f64, is_inverse: bool) -> [[f64; 4]; 4] {
    let c = DMat4::from_cols(
        glam::DVec4::new(1.0, 0.0, 0.0, 0.0),
        glam::DVec4::new(0.0, 0.0, -1.0, 0.0),
        glam::DVec4::new(0.0, 1.0, 0.0, 0.0),
        glam::DVec4::new(0.0, 0.0, 0.0, 1.0),
    );
    let mut out = c.transpose() * DMat4::from_cols_array_2d(&m) * c;
    if scale != 1.0 {
        let s = if is_inverse { 1.0 / scale } else { scale };
        out.w_axis.x *= s;
        out.w_axis.y *= s;
        out.w_axis.z *= s;
    }
    out.to_cols_array_2d().map(|col| col.map(norm_f64))
}

/// Swap Y and Z scale components when converting between Z-up and Y-up.
#[inline]
pub fn swap_yz_scale(s: [f64; 3]) -> [f64; 3] {
    [norm_f64(s[0]), norm_f64(s[2]), norm_f64(s[1])]
}

pub(crate) fn resolve_format(path: &Path, arg: FormatArg, err_path: &str) -> Result<Format, Error> {
    match arg {
        FormatArg::Auto => Format::from_extension(path).ok_or_else(|| {
            Error::new(
                Code::IoUnsupportedFeature,
                err_path,
                format!(
                    "cannot infer format from extension of {}",
                    quoted(&path.to_string_lossy())
                ),
            )
            .hint("use .gltf, .glb, .obj, .stl or .ply, or pass --format explicitly")
        }),
        FormatArg::Gltf => Ok(Format::Gltf),
        FormatArg::Glb => Ok(Format::Glb),
        FormatArg::Obj => Ok(Format::Obj),
        FormatArg::Stl => Ok(Format::Stl),
        FormatArg::Ply => Ok(Format::Ply),
    }
}

pub(crate) fn resolve_up_axis(format: Format, arg: UpAxisArg) -> UpAxis {
    match arg {
        UpAxisArg::Auto => match format {
            Format::Gltf | Format::Glb => UpAxis::Y,
            Format::Obj | Format::Stl | Format::Ply => UpAxis::Z,
        },
        UpAxisArg::Y => UpAxis::Y,
        UpAxisArg::Z => UpAxis::Z,
    }
}

pub(crate) fn check_scale(scale: f64, err_path: &str) -> Result<f64, Error> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            err_path,
            format!("scale must be finite and greater than 0, got {scale}"),
        ));
    }
    Ok(scale)
}

fn transform_scene(scene: &mut IoScene, src_axis: UpAxis, dst_axis: UpAxis, scale: f64) {
    let convert_pos: fn([f64; 3]) -> [f64; 3] = match (src_axis, dst_axis) {
        (UpAxis::Y, UpAxis::Z) => y_up_to_z_up_vec3,
        (UpAxis::Z, UpAxis::Y) => z_up_to_y_up_vec3,
        _ => |v| [norm_f64(v[0]), norm_f64(v[1]), norm_f64(v[2])],
    };
    let convert_quat: fn([f64; 4]) -> [f64; 4] = match (src_axis, dst_axis) {
        (UpAxis::Y, UpAxis::Z) => y_up_to_z_up_quat,
        (UpAxis::Z, UpAxis::Y) => z_up_to_y_up_quat,
        _ => |q| {
            [
                norm_f64(q[0]),
                norm_f64(q[1]),
                norm_f64(q[2]),
                norm_f64(q[3]),
            ]
        },
    };
    let convert_scale: fn([f64; 3]) -> [f64; 3] = match (src_axis, dst_axis) {
        (UpAxis::Y, UpAxis::Z) | (UpAxis::Z, UpAxis::Y) => swap_yz_scale,
        _ => |s| [norm_f64(s[0]), norm_f64(s[1]), norm_f64(s[2])],
    };

    if src_axis != dst_axis || scale != 1.0 {
        for mesh in &mut scene.meshes {
            for p in &mut mesh.positions {
                let c = convert_pos(*p);
                *p = [
                    norm_f64(c[0] * scale),
                    norm_f64(c[1] * scale),
                    norm_f64(c[2] * scale),
                ];
            }
            if let Some(normals) = &mut mesh.corner_normals {
                for face_n in normals {
                    for n in face_n {
                        *n = convert_pos(*n);
                    }
                }
            }
            for target in &mut mesh.morph_targets {
                for d in &mut target.deltas {
                    let c = convert_pos(*d);
                    *d = [
                        norm_f64(c[0] * scale),
                        norm_f64(c[1] * scale),
                        norm_f64(c[2] * scale),
                    ];
                }
            }
        }
        for skin in &mut scene.skins {
            for ibm in &mut skin.inverse_bind {
                *ibm = match (src_axis, dst_axis) {
                    (UpAxis::Y, UpAxis::Z) => y_up_to_z_up_mat4(*ibm, scale, true),
                    (UpAxis::Z, UpAxis::Y) => z_up_to_y_up_mat4(*ibm, scale, true),
                    _ => {
                        let mut m = *ibm;
                        if scale != 1.0 {
                            let inv = 1.0 / scale;
                            m[3][0] = norm_f64(m[3][0] * inv);
                            m[3][1] = norm_f64(m[3][1] * inv);
                            m[3][2] = norm_f64(m[3][2] * inv);
                        }
                        m
                    }
                };
            }
        }
        for anim in &mut scene.animations {
            for ch in &mut anim.channels {
                match ch.path {
                    IoAnimPath::Translation => {
                        for chunk in ch.values.chunks_exact_mut(3) {
                            let c = convert_pos([chunk[0], chunk[1], chunk[2]]);
                            chunk[0] = norm_f64(c[0] * scale);
                            chunk[1] = norm_f64(c[1] * scale);
                            chunk[2] = norm_f64(c[2] * scale);
                        }
                    }
                    IoAnimPath::Rotation => {
                        for chunk in ch.values.chunks_exact_mut(4) {
                            let q = convert_quat([chunk[0], chunk[1], chunk[2], chunk[3]]);
                            chunk[0] = q[0];
                            chunk[1] = q[1];
                            chunk[2] = q[2];
                            chunk[3] = q[3];
                        }
                    }
                    IoAnimPath::Scale => {
                        for chunk in ch.values.chunks_exact_mut(3) {
                            let s = convert_scale([chunk[0], chunk[1], chunk[2]]);
                            chunk[0] = s[0];
                            chunk[1] = s[1];
                            chunk[2] = s[2];
                        }
                    }
                    IoAnimPath::Weights => {}
                }
            }
        }
        for node in &mut scene.nodes {
            let t = convert_pos(node.translation);
            node.translation = [
                norm_f64(t[0] * scale),
                norm_f64(t[1] * scale),
                norm_f64(t[2] * scale),
            ];
            node.rotation = convert_quat(node.rotation);
            node.scale = convert_scale(node.scale);
        }
    }
}

// ---- Bounded file I/O and path containment ----

fn read_file_bounded_with_limit(
    path: &Path,
    max_bytes: u64,
    err_path: &str,
) -> Result<Vec<u8>, Error> {
    let fail = |msg: String| Error::new(Code::IoInvalidFile, err_path, msg);
    let name = quoted(&path.to_string_lossy());
    let meta = fs::metadata(path).map_err(|e| fail(format!("cannot read {name}: {e}")))?;
    if !meta.is_file() {
        return Err(fail(format!("{name} is not a regular file")));
    }
    if meta.len() > max_bytes {
        return Err(Error::new(
            Code::IoLimitExceeded,
            err_path,
            format!(
                "file {name} is {} bytes; limit is {max_bytes} bytes",
                meta.len()
            ),
        ));
    }
    let file = fs::File::open(path).map_err(|e| fail(format!("cannot open {name}: {e}")))?;
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| fail(format!("failed reading {name}: {e}")))?;
    if bytes.len() as u64 > max_bytes {
        return Err(Error::new(
            Code::IoLimitExceeded,
            err_path,
            format!("file {name} grew past the {max_bytes}-byte limit"),
        ));
    }
    Ok(bytes)
}

pub(crate) fn read_file_bounded(path: &Path, err_path: &str) -> Result<Vec<u8>, Error> {
    read_file_bounded_with_limit(path, MAX_FILE_BYTES, err_path)
}

fn percent_decode(input: &str, err_path: &str) -> Result<String, Error> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(Error::new(
                    Code::IoInvalidFile,
                    err_path,
                    format!("malformed percent-encoding in URI {}", quoted(input)),
                ));
            }
            let hi = hex_digit(bytes[i + 1]);
            let lo = hex_digit(bytes[i + 2]);
            match (hi, lo) {
                (Some(h), Some(l)) => {
                    out.push((h << 4) | l);
                    i += 3;
                }
                _ => {
                    return Err(Error::new(
                        Code::IoInvalidFile,
                        err_path,
                        format!("malformed percent-encoding in URI {}", quoted(input)),
                    ));
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| {
        Error::new(
            Code::IoInvalidFile,
            err_path,
            format!("non-UTF-8 URI {}", quoted(input)),
        )
    })
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Resolve a relative companion URI strictly inside `base_dir`.
/// Rejects parent traversal, absolute paths, schemes, Windows drive prefixes, and escaping symlinks.
pub(crate) fn contain_path(
    base_dir: &Path,
    raw_uri: &str,
    err_path: &str,
) -> Result<PathBuf, Error> {
    let decoded = percent_decode(raw_uri, err_path)?;
    if decoded.is_empty() || decoded.contains('\0') {
        return Err(Error::new(
            Code::IoPathEscape,
            err_path,
            format!("invalid companion URI {}", quoted(raw_uri)),
        ));
    }
    let lowered = decoded.to_ascii_lowercase();
    if lowered.contains("://")
        || lowered.starts_with("file:")
        || lowered.starts_with("http:")
        || lowered.starts_with("https:")
        || decoded.starts_with('/')
        || decoded.starts_with('\\')
    {
        return Err(Error::new(
            Code::IoPathEscape,
            err_path,
            format!("external URI {} leaves the source folder", quoted(raw_uri)),
        ));
    }
    // Reject Windows drive letter prefixes such as `C:\...` or `C:...`.
    let db = decoded.as_bytes();
    if db.len() >= 2 && db[0].is_ascii_alphabetic() && db[1] == b':' {
        return Err(Error::new(
            Code::IoPathEscape,
            err_path,
            format!("external URI {} uses a drive prefix", quoted(raw_uri)),
        ));
    }
    let normalized_rel = decoded.replace('\\', "/");
    let rel_path = Path::new(&normalized_rel);
    if rel_path.is_absolute() {
        return Err(Error::new(
            Code::IoPathEscape,
            err_path,
            format!("external URI {} is absolute", quoted(raw_uri)),
        ));
    }
    let mut clean = PathBuf::new();
    for comp in rel_path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => clean.push(part),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Error::new(
                    Code::IoPathEscape,
                    err_path,
                    format!("external URI {} leaves the source folder", quoted(raw_uri)),
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(Error::new(
            Code::IoPathEscape,
            err_path,
            format!("external URI {} resolves to no file", quoted(raw_uri)),
        ));
    }
    let candidate = base_dir.join(&clean);
    let canon_base = base_dir.canonicalize().map_err(|e| {
        Error::new(
            Code::IoInvalidFile,
            err_path,
            format!(
                "cannot resolve source folder {}: {e}",
                quoted(&base_dir.to_string_lossy())
            ),
        )
    })?;
    if candidate.exists() || candidate.symlink_metadata().is_ok() {
        let canon_target = candidate.canonicalize().map_err(|e| {
            Error::new(
                Code::IoPathEscape,
                err_path,
                format!("cannot resolve companion URI {}: {e}", quoted(raw_uri)),
            )
        })?;
        if !canon_target.starts_with(&canon_base) {
            return Err(Error::new(
                Code::IoPathEscape,
                err_path,
                format!("external URI {} escapes the source folder", quoted(raw_uri)),
            ));
        }
        Ok(canon_target)
    } else {
        Ok(canon_base.join(clean))
    }
}

pub(crate) fn ensure_writable(path: &Path, overwrite: bool, err_path: &str) -> Result<(), Error> {
    if let Ok(meta) = path.symlink_metadata() {
        if meta.is_dir() || path.is_dir() {
            return Err(Error::new(
                Code::IoInvalidFile,
                err_path,
                format!(
                    "output path {} is a directory",
                    quoted(&path.to_string_lossy())
                ),
            ));
        }
        if !overwrite {
            return Err(Error::new(
                Code::IoOutputExists,
                err_path,
                format!(
                    "output file {} already exists",
                    quoted(&path.to_string_lossy())
                ),
            )
            .hint("pass --overwrite true to replace it"));
        }
    }
    Ok(())
}

fn write_bytes(path: &Path, bytes: &[u8], err_path: &str) -> Result<(), Error> {
    fs::write(path, bytes).map_err(|e| {
        Error::new(
            Code::IoInvalidFile,
            err_path,
            format!("failed writing {}: {e}", quoted(&path.to_string_lossy())),
        )
    })
}

fn companion_path(primary: &Path, ext: &str) -> PathBuf {
    let stem = primary
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("output");
    let file_name = format!("{stem}.{ext}");
    match primary.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(file_name),
        _ => PathBuf::from(file_name),
    }
}

// ---- ID helpers ----

fn sanitize_id(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(96));
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
        if out.len() >= 96 {
            break;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Sanitize a bone name preserving `.` (allowed by `docs/rig.md`, e.g. `foot.L`, `foot.R`).
/// Rejects `"."` and `".."` by falling back to `fallback`.
fn sanitize_bone_name(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(96));
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.' {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
        if out.len() >= 96 {
            break;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn unique_id(base: &str, used: &mut BTreeSet<String>) -> String {
    let base: String = base.chars().take(120).collect();
    if used.insert(base.clone()) {
        return base;
    }
    for n in 2..=1_000_000usize {
        let suffix = format!("_{n}");
        let keep = 128usize.saturating_sub(suffix.len());
        let prefix: String = base.chars().take(keep).collect();
        let candidate = format!("{prefix}{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    base
}

// ---- Primitive generators ----

fn cube_io_mesh(name: &str, size: [f64; 3]) -> IoMesh {
    let (hx, hy, hz) = (size[0] * 0.5, size[1] * 0.5, size[2] * 0.5);
    let positions = vec![
        [-hx, -hy, -hz],
        [hx, -hy, -hz],
        [hx, hy, -hz],
        [-hx, hy, -hz],
        [-hx, -hy, hz],
        [hx, -hy, hz],
        [hx, hy, hz],
        [-hx, hy, hz],
    ];
    let faces = vec![
        vec![0, 3, 2, 1], // -Z
        vec![4, 5, 6, 7], // +Z
        vec![0, 1, 5, 4], // -Y
        vec![2, 3, 7, 6], // +Y
        vec![1, 2, 6, 5], // +X
        vec![3, 0, 4, 7], // -X
    ];
    let face_normals = [
        [0.0, 0.0, -1.0],
        [0.0, 0.0, 1.0],
        [0.0, -1.0, 0.0],
        [0.0, 1.0, 0.0],
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
    ];
    let corner_normals = face_normals.iter().map(|n| vec![*n; 4]).collect();
    let corner_uvs = vec![vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]; 6];
    IoMesh {
        name: name.to_owned(),
        positions,
        faces,
        corner_uvs: Some(corner_uvs),
        corner_normals: Some(corner_normals),
        corner_colors: None,
        face_materials: None,
        skin_weights: None,
        morph_targets: Vec::new(),
    }
}

fn plane_io_mesh(name: &str, size: [f64; 2]) -> IoMesh {
    let (hx, hy) = (size[0] * 0.5, size[1] * 0.5);
    IoMesh {
        name: name.to_owned(),
        positions: vec![
            [-hx, -hy, 0.0],
            [hx, -hy, 0.0],
            [hx, hy, 0.0],
            [-hx, hy, 0.0],
        ],
        faces: vec![vec![0, 1, 2, 3]],
        corner_uvs: Some(vec![vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]]),
        corner_normals: Some(vec![vec![[0.0, 0.0, 1.0]; 4]]),
        corner_colors: None,
        face_materials: None,
        skin_weights: None,
        morph_targets: Vec::new(),
    }
}

// ---- Conversion between Scene and IoScene ----

fn mesh_err(err_path: &str, e: formora_core::mesh::topology::MeshError) -> Error {
    Error::new(Code::IoInvalidFile, err_path, e.message)
}

fn io_mesh_to_handle(
    io: &IoMesh,
    material_ids: &[String],
    err_path: &str,
) -> Result<(MeshHandle, usize), Error> {
    if io.positions.len() > MAX_VERTICES || io.faces.len() > MAX_FACES {
        return Err(Error::new(
            Code::IoInvalidFile,
            err_path,
            format!("mesh {} exceeds topology limit", quoted(&io.name)),
        ));
    }
    let mut mesh = Mesh::from_faces(&io.positions, &io.faces).map_err(|e| mesh_err(err_path, e))?;
    let faces: Vec<_> = mesh.faces().collect();
    let face_corners: Vec<Vec<_>> = faces
        .iter()
        .map(|f| mesh.face_corners(*f).collect())
        .collect();
    let mut rest = AssetRest::default();

    if let Some(uvs) = &io.corner_uvs {
        mesh.add_layer("uv:uv", Domain::Corner, AttributeType::Vec2)
            .map_err(|e| mesh_err(err_path, e))?;
        for (fi, corners) in face_corners.iter().enumerate() {
            if let Some(face_uvs) = uvs.get(fi) {
                for (ci, &corner) in corners.iter().enumerate() {
                    if let Some(uv) = face_uvs
                        .get(ci)
                        .filter(|u| u[0].is_finite() && u[1].is_finite())
                    {
                        let val = Attr::Vec2([norm_f64(uv[0]), norm_f64(uv[1])]);
                        mesh.set_value("uv:uv", corner, val)
                            .map_err(|e| mesh_err(err_path, e))?;
                    }
                }
            }
        }
        rest.uv_layout = Some(UvLayout {
            layers: vec!["uv".into()],
            active: Some("uv".into()),
        });
    }

    if let Some(normals) = &io.corner_normals {
        mesh.add_layer("normal", Domain::Corner, AttributeType::Vec3)
            .map_err(|e| mesh_err(err_path, e))?;
        for (fi, corners) in face_corners.iter().enumerate() {
            if let Some(face_ns) = normals.get(fi) {
                for (ci, &corner) in corners.iter().enumerate() {
                    if let Some(n) = face_ns.get(ci) {
                        mesh.set_value("normal", corner, Attr::Vec3(normalize_vec3(*n)))
                            .map_err(|e| mesh_err(err_path, e))?;
                    }
                }
            }
        }
    }

    if let Some(colors) = &io.corner_colors {
        mesh.add_layer("color", Domain::Corner, AttributeType::Vec4)
            .map_err(|e| mesh_err(err_path, e))?;
        for (fi, corners) in face_corners.iter().enumerate() {
            if let Some(face_cs) = colors.get(fi) {
                for (ci, &corner) in corners.iter().enumerate() {
                    if let Some(c) = face_cs.get(ci).filter(|c| c.iter().all(|v| v.is_finite())) {
                        let val = Attr::Vec4(c.map(norm_f64));
                        mesh.set_value("color", corner, val)
                            .map_err(|e| mesh_err(err_path, e))?;
                    }
                }
            }
        }
    }

    if let Some(face_mats) = &io.face_materials {
        let mut slot_list: Vec<Option<String>> = Vec::new();
        let mut slot_map: BTreeMap<usize, i64> = BTreeMap::new();
        let mut any_slot = false;
        for mat_idx in face_mats.iter().flatten() {
            if *mat_idx < material_ids.len() {
                any_slot = true;
                slot_map.entry(*mat_idx).or_insert_with(|| {
                    let slot = slot_list.len() as i64;
                    slot_list.push(Some(material_ids[*mat_idx].clone()));
                    slot
                });
            }
        }
        if any_slot {
            mesh.add_layer("material_slot", Domain::Face, AttributeType::I64)
                .map_err(|e| mesh_err(err_path, e))?;
            for (fi, face) in faces.iter().enumerate() {
                let slot = face_mats
                    .get(fi)
                    .and_then(|o| *o)
                    .and_then(|idx| slot_map.get(&idx).copied())
                    .unwrap_or(-1);
                mesh.set_value("material_slot", *face, Attr::I64(slot))
                    .map_err(|e| mesh_err(err_path, e))?;
            }
            rest.material_slots = slot_list;
        }
    }

    let face_count = mesh.count(Domain::Face);
    let rest_opt = (rest != AssetRest::default()).then_some(rest);
    Ok((MeshHandle::from_topology(mesh, rest_opt), face_count))
}

fn handle_to_io_mesh(
    name: &str,
    handle: &MeshHandle,
    entity_material: Option<usize>,
    material_index_by_id: &BTreeMap<String, usize>,
) -> Result<IoMesh, Error> {
    let (mesh, rest) = handle.topology()?;
    let mut positions = Vec::with_capacity(mesh.count(Domain::Vertex));
    let mut vert_map = BTreeMap::new();
    for (idx, v) in mesh.vertices().enumerate() {
        let p = mesh.position(v);
        positions.push([norm_f64(p[0]), norm_f64(p[1]), norm_f64(p[2])]);
        vert_map.insert(v, idx as u32);
    }

    let layers = mesh.layers();
    let uv_layer_name = layers
        .iter()
        .find(|l| {
            (l.name == "uv:uv" || l.name == "uv")
                && l.domain == Domain::Corner
                && l.kind == AttributeType::Vec2
        })
        .or_else(|| {
            layers.iter().find(|l| {
                l.name.starts_with("uv:")
                    && l.domain == Domain::Corner
                    && l.kind == AttributeType::Vec2
            })
        })
        .map(|l| l.name.clone());
    let has_normal = layers
        .iter()
        .any(|l| l.name == "normal" && l.domain == Domain::Corner && l.kind == AttributeType::Vec3);
    let has_color = layers
        .iter()
        .any(|l| l.name == "color" && l.domain == Domain::Corner && l.kind == AttributeType::Vec4);
    let has_mat_slot = layers.iter().any(|l| {
        l.name == "material_slot" && l.domain == Domain::Face && l.kind == AttributeType::I64
    });

    let rest_slots = rest
        .as_ref()
        .map(|r| r.material_slots.as_slice())
        .unwrap_or(&[]);

    let mut faces = Vec::with_capacity(mesh.count(Domain::Face));
    let mut corner_uvs = uv_layer_name.as_ref().map(|_| Vec::new());
    let mut corner_normals = has_normal.then(Vec::new);
    let mut corner_colors = has_color.then(Vec::new);
    let mut face_materials = (has_mat_slot || entity_material.is_some()).then(Vec::new);

    for face in mesh.faces() {
        let corners: Vec<_> = mesh.face_corners(face).collect();
        if corners.len() < 3 || corners.len() > MAX_FACE_CORNERS {
            continue;
        }
        let face_indices: Vec<u32> = corners
            .iter()
            .map(|c| vert_map[&mesh.corner_vertex(*c)])
            .collect();
        faces.push(face_indices);

        if let (Some(uv_name), Some(out)) = (&uv_layer_name, &mut corner_uvs) {
            let mut uvs = Vec::with_capacity(corners.len());
            for c in &corners {
                let uv = match mesh.value(uv_name, *c) {
                    Ok(Attr::Vec2(v)) => [norm_f64(v[0]), norm_f64(v[1])],
                    _ => [0.0, 0.0],
                };
                uvs.push(uv);
            }
            out.push(uvs);
        }
        if let Some(out) = &mut corner_normals {
            let mut ns = Vec::with_capacity(corners.len());
            for c in &corners {
                let n = match mesh.value("normal", *c) {
                    Ok(Attr::Vec3(v)) => [norm_f64(v[0]), norm_f64(v[1]), norm_f64(v[2])],
                    _ => [0.0, 0.0, 0.0],
                };
                ns.push(n);
            }
            out.push(ns);
        }
        if let Some(out) = &mut corner_colors {
            let mut cs = Vec::with_capacity(corners.len());
            for c in &corners {
                let col = match mesh.value("color", *c) {
                    Ok(Attr::Vec4(v)) => [
                        norm_f64(v[0]),
                        norm_f64(v[1]),
                        norm_f64(v[2]),
                        norm_f64(v[3]),
                    ],
                    _ => [1.0, 1.0, 1.0, 1.0],
                };
                cs.push(col);
            }
            out.push(cs);
        }
        if let Some(out) = &mut face_materials {
            let slot_mat = if has_mat_slot {
                match mesh.value("material_slot", face) {
                    Ok(Attr::I64(slot)) if slot >= 0 => rest_slots
                        .get(slot as usize)
                        .and_then(|o| o.as_ref())
                        .and_then(|id| material_index_by_id.get(id).copied()),
                    _ => None,
                }
            } else {
                None
            };
            out.push(slot_mat.or(entity_material));
        }
    }

    Ok(IoMesh {
        name: name.to_owned(),
        positions,
        faces,
        corner_uvs,
        corner_normals,
        corner_colors,
        face_materials,
        skin_weights: None,
        morph_targets: Vec::new(),
    })
}

pub(crate) type TriangulatedMesh = (
    Vec<[f64; 3]>,
    Vec<[u32; 3]>,
    Option<Vec<[[f64; 2]; 3]>>,
    Option<Vec<[[f64; 3]; 3]>>,
    Option<Vec<[[f64; 4]; 3]>>,
    Option<Vec<Option<usize>>>,
);

/// Triangulate an `IoMesh` deterministically using `formora_mesh::triangulate` when needed.
pub(crate) fn triangulate_io_mesh(
    io: &IoMesh,
    loss: &mut Vec<LossItem>,
) -> Result<TriangulatedMesh, Error> {
    let all_tris = io.faces.iter().all(|f| f.len() == 3);
    if all_tris {
        let tris: Vec<[u32; 3]> = io.faces.iter().map(|f| [f[0], f[1], f[2]]).collect();
        let uvs = io
            .corner_uvs
            .as_ref()
            .map(|rows| rows.iter().map(|r| [r[0], r[1], r[2]]).collect());
        let normals = io
            .corner_normals
            .as_ref()
            .map(|rows| rows.iter().map(|r| [r[0], r[1], r[2]]).collect());
        let colors = io
            .corner_colors
            .as_ref()
            .map(|rows| rows.iter().map(|r| [r[0], r[1], r[2]]).collect());
        return Ok((
            io.positions.clone(),
            tris,
            uvs,
            normals,
            colors,
            io.face_materials.clone(),
        ));
    }

    let mesh = Mesh::from_faces(&io.positions, &io.faces).map_err(|e| {
        Error::new(
            Code::IoInvalidFile,
            "",
            format!(
                "cannot triangulate mesh {}: {}",
                quoted(&io.name),
                e.message
            ),
        )
    })?;
    let tri_out = formora_mesh::triangulate(&mesh);
    let mut corner_meta: BTreeMap<_, (usize, usize)> = BTreeMap::new();
    for (fi, face) in mesh.faces().enumerate() {
        for (ci, corner) in mesh.face_corners(face).enumerate() {
            corner_meta.insert(corner, (fi, ci));
        }
    }
    let ngons = io.faces.iter().filter(|f| f.len() > 3).count();
    if ngons > 0 {
        loss.push(LossItem {
            kind: "triangulated".into(),
            target: io.name.clone(),
            message: format!("triangulated {ngons} non-triangle face(s)"),
        });
    }
    let mut tris = Vec::with_capacity(tri_out.triangles.len());
    let mut uvs = io
        .corner_uvs
        .as_ref()
        .map(|_| Vec::with_capacity(tri_out.triangles.len()));
    let mut normals = io
        .corner_normals
        .as_ref()
        .map(|_| Vec::with_capacity(tri_out.triangles.len()));
    let mut colors = io
        .corner_colors
        .as_ref()
        .map(|_| Vec::with_capacity(tri_out.triangles.len()));
    let mut mats = io
        .face_materials
        .as_ref()
        .map(|_| Vec::with_capacity(tri_out.triangles.len()));

    for tri in tri_out.triangles {
        let mut idx = [0u32; 3];
        let mut meta = [(0usize, 0usize); 3];
        for k in 0..3 {
            let (fi, ci) = corner_meta[&tri[k]];
            idx[k] = io.faces[fi][ci];
            meta[k] = (fi, ci);
        }
        tris.push(idx);
        if let (Some(src), Some(dst)) = (&io.corner_uvs, &mut uvs) {
            dst.push([
                src[meta[0].0][meta[0].1],
                src[meta[1].0][meta[1].1],
                src[meta[2].0][meta[2].1],
            ]);
        }
        if let (Some(src), Some(dst)) = (&io.corner_normals, &mut normals) {
            dst.push([
                src[meta[0].0][meta[0].1],
                src[meta[1].0][meta[1].1],
                src[meta[2].0][meta[2].1],
            ]);
        }
        if let (Some(src), Some(dst)) = (&io.corner_colors, &mut colors) {
            dst.push([
                src[meta[0].0][meta[0].1],
                src[meta[1].0][meta[1].1],
                src[meta[2].0][meta[2].1],
            ]);
        }
        if let (Some(src), Some(dst)) = (&io.face_materials, &mut mats) {
            dst.push(src[meta[0].0]);
        }
    }
    Ok((io.positions.clone(), tris, uvs, normals, colors, mats))
}

type SceneToIoResult = (IoScene, BTreeMap<String, usize>, BTreeMap<String, usize>);

fn scene_to_io(scene: &Scene, ids: Option<&[String]>) -> Result<SceneToIoResult, Error> {
    let mut selected: BTreeSet<String> = BTreeSet::new();
    match ids {
        Some(list) => {
            if list.is_empty() {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/ids",
                    "ids must not be empty",
                ));
            }
            for (i, id) in list.iter().enumerate() {
                if !scene.entities.contains_key(id) {
                    return Err(Error::new(
                        Code::EntityNotFound,
                        format!("/ids/{i}"),
                        format!("entity {} does not exist", quoted(id)),
                    ));
                }
                selected.insert(id.clone());
            }
            // Include descendants of selected entities.
            let mut changed = true;
            while changed {
                changed = false;
                for (id, entity) in &scene.entities {
                    if let Some(parent) = &entity.parent {
                        if selected.contains(parent) && selected.insert(id.clone()) {
                            changed = true;
                        }
                    }
                }
            }
        }
        None => {
            selected.extend(scene.entities.keys().cloned());
        }
    }

    let mut io = IoScene::default();
    let mut mat_map: BTreeMap<String, usize> = BTreeMap::new();
    for (id, mat) in &scene.materials {
        let idx = io.materials.len();
        io.materials.push(IoMaterial {
            name: id.clone(),
            base_color: mat.base_color,
            roughness: mat.roughness,
            metallic: mat.metallic,
        });
        mat_map.insert(id.clone(), idx);
    }

    let mut node_index_by_id: BTreeMap<String, usize> = BTreeMap::new();
    let mut mesh_index_by_key: BTreeMap<(String, Option<usize>), usize> = BTreeMap::new();
    let mut asset_mesh_idx: BTreeMap<String, usize> = BTreeMap::new();

    for id in &selected {
        let entity = &scene.entities[id];
        let mesh_idx = match &entity.content {
            EntityKind::Mesh { geometry, material } => {
                let ent_mat = material.as_ref().and_then(|m| mat_map.get(m).copied());
                match geometry {
                    Geometry::Cube { size } => {
                        let mut mesh = cube_io_mesh(id, *size);
                        if ent_mat.is_some() {
                            mesh.face_materials = Some(vec![ent_mat; mesh.faces.len()]);
                        }
                        let idx = io.meshes.len();
                        io.meshes.push(mesh);
                        Some(idx)
                    }
                    Geometry::Plane { size } => {
                        let mut mesh = plane_io_mesh(id, *size);
                        if ent_mat.is_some() {
                            mesh.face_materials = Some(vec![ent_mat; mesh.faces.len()]);
                        }
                        let idx = io.meshes.len();
                        io.meshes.push(mesh);
                        Some(idx)
                    }
                    Geometry::Asset { id: mesh_id } => {
                        let key = (mesh_id.clone(), ent_mat);
                        if let Some(&existing) = mesh_index_by_key.get(&key) {
                            Some(existing)
                        } else {
                            let handle = scene.mesh_assets.get(mesh_id).ok_or_else(|| {
                                Error::new(
                                    Code::MeshNotFound,
                                    "",
                                    format!("mesh asset {} is missing", quoted(mesh_id)),
                                )
                            })?;
                            let mesh = handle_to_io_mesh(mesh_id, handle, ent_mat, &mat_map)?;
                            let idx = io.meshes.len();
                            io.meshes.push(mesh);
                            mesh_index_by_key.insert(key, idx);
                            asset_mesh_idx.entry(mesh_id.clone()).or_insert(idx);
                            Some(idx)
                        }
                    }
                }
            }
            EntityKind::Empty => None,
            EntityKind::Camera { .. } => {
                io.loss(
                    "camera_omitted",
                    id,
                    "camera entities are not exported as geometry",
                );
                None
            }
            EntityKind::Light { .. } => {
                io.loss(
                    "light_omitted",
                    id,
                    "light entities are not exported as geometry",
                );
                None
            }
            EntityKind::Instance { .. } => {
                io.loss(
                    "instance_omitted",
                    id,
                    "collection instances are not exported",
                );
                None
            }
        };

        let local_mat = formora_core::transforms::local_matrix(&entity.transform)
            .map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
        let (scale, quat, translation) = if local_mat.determinant().abs() > 1e-12 {
            let (s, q, t) = local_mat.to_scale_rotation_translation();
            (s.to_array(), q.normalize().to_array(), t.to_array())
        } else {
            (
                entity.transform.scale,
                entity
                    .transform
                    .rotation
                    .quaternion()
                    .normalize()
                    .to_array(),
                entity.transform.translation,
            )
        };
        let node_idx = io.nodes.len();
        io.nodes.push(IoNode {
            name: id.clone(),
            parent: None,
            mesh: mesh_idx,
            skin: None,
            translation,
            rotation: quat,
            scale,
        });
        node_index_by_id.insert(id.clone(), node_idx);
    }

    for (id, &node_idx) in &node_index_by_id {
        if let Some(parent_id) = &scene.entities[id].parent {
            io.nodes[node_idx].parent = node_index_by_id.get(parent_id).copied();
        }
    }

    Ok((io, node_index_by_id, asset_mesh_idx))
}

fn io_to_scene(
    scene: &mut Scene,
    io: &IoScene,
    prefix: Option<&str>,
    err_path: &str,
) -> Result<ImportResult, Error> {
    let prefix = prefix.unwrap_or("");
    let mut used_materials: BTreeSet<String> = scene.materials.keys().cloned().collect();
    let mut used_meshes: BTreeSet<String> = scene.mesh_assets.keys().cloned().collect();
    let mut used_entities: BTreeSet<String> = scene.entities.keys().cloned().collect();

    let mut material_ids = Vec::with_capacity(io.materials.len());
    for (i, mat) in io.materials.iter().enumerate() {
        let base = sanitize_id(
            &format!("{prefix}{}", mat.name),
            &format!("{prefix}mat_{i}"),
        );
        let id = unique_id(&base, &mut used_materials);
        scene.materials.insert(
            id.clone(),
            Material {
                base_color: mat.base_color.map(|v| v.clamp(0.0, 1.0)),
                roughness: mat.roughness.clamp(0.0, 1.0),
                metallic: mat.metallic.clamp(0.0, 1.0),
            },
        );
        material_ids.push(id);
    }

    let mut mesh_ids = Vec::with_capacity(io.meshes.len());
    for (i, mesh) in io.meshes.iter().enumerate() {
        let base = sanitize_id(
            &format!("{prefix}{}", mesh.name),
            &format!("{prefix}mesh_{i}"),
        );
        let id = unique_id(&base, &mut used_meshes);
        let (handle, _) = io_mesh_to_handle(mesh, &material_ids, err_path)?;
        scene.mesh_assets.insert(id.clone(), handle);
        mesh_ids.push(id);
    }

    // Reserve all entity IDs first so parent links resolve cleanly.
    let mut entity_ids = Vec::with_capacity(io.nodes.len());
    for (i, node) in io.nodes.iter().enumerate() {
        let base = sanitize_id(
            &format!("{prefix}{}", node.name),
            &format!("{prefix}node_{i}"),
        );
        let id = unique_id(&base, &mut used_entities);
        entity_ids.push(id);
    }

    for (i, node) in io.nodes.iter().enumerate() {
        let id = &entity_ids[i];
        let parent = node.parent.and_then(|p| entity_ids.get(p).cloned());
        let q = DQuat::from_xyzw(
            node.rotation[0],
            node.rotation[1],
            node.rotation[2],
            node.rotation[3],
        );
        let q = if q.is_finite() && q.length_squared() > 1e-12 {
            q.normalize().to_array()
        } else {
            [0.0, 0.0, 0.0, 1.0]
        };
        let scale = [
            if node.scale[0].is_finite() && node.scale[0] != 0.0 {
                norm_f64(node.scale[0])
            } else {
                1.0
            },
            if node.scale[1].is_finite() && node.scale[1] != 0.0 {
                norm_f64(node.scale[1])
            } else {
                1.0
            },
            if node.scale[2].is_finite() && node.scale[2] != 0.0 {
                norm_f64(node.scale[2])
            } else {
                1.0
            },
        ];
        let translation = [
            if node.translation[0].is_finite() {
                norm_f64(node.translation[0])
            } else {
                0.0
            },
            if node.translation[1].is_finite() {
                norm_f64(node.translation[1])
            } else {
                0.0
            },
            if node.translation[2].is_finite() {
                norm_f64(node.translation[2])
            } else {
                0.0
            },
        ];
        let content = match node.mesh {
            Some(mesh_idx) if mesh_idx < mesh_ids.len() => {
                let first_mat = io.meshes[mesh_idx]
                    .face_materials
                    .as_ref()
                    .and_then(|fm| fm.iter().copied().flatten().next())
                    .and_then(|mi| material_ids.get(mi).cloned());
                EntityKind::Mesh {
                    geometry: Geometry::Asset {
                        id: mesh_ids[mesh_idx].clone(),
                    },
                    material: first_mat,
                }
            }
            _ => EntityKind::Empty,
        };
        scene.entities.insert(
            id.clone(),
            Entity {
                name: node.name.clone(),
                parent,
                transform: Transform {
                    translation,
                    rotation: TransformRotation::Quaternion(q),
                    scale,
                    ..Transform::default()
                },
                content,
            },
        );
    }

    let mut used_rigs: BTreeSet<String> = scene.rigs.keys().cloned().collect();
    let mut used_actions: BTreeSet<String> = scene.actions.keys().cloned().collect();
    let (rigs, actions, shape_keys) = anim_bridge::import_skins_morphs_anims(
        scene,
        io,
        &entity_ids,
        &mesh_ids,
        prefix,
        &mut used_rigs,
        &mut used_actions,
    )?;

    Ok(ImportResult {
        format: String::new(),
        entities: entity_ids,
        meshes: mesh_ids,
        materials: material_ids,
        rigs,
        actions,
        shape_keys,
        loss_report: io.loss_report.clone(),
    })
}

fn load_io_scene(
    path: &Path,
    format_arg: FormatArg,
    up_axis_arg: UpAxisArg,
    scale: f64,
) -> Result<(Format, IoScene), Error> {
    let scale = check_scale(scale, "/scale")?;
    let format = resolve_format(path, format_arg, "/file")?;
    let src_axis = resolve_up_axis(format, up_axis_arg);
    let bytes = read_file_bounded(path, "/file")?;
    let mut io = match format {
        Format::Gltf | Format::Glb => gltf::parse(path, &bytes, format)?,
        Format::Obj => obj::parse(path, &bytes)?,
        Format::Stl => stl::parse(&bytes)?,
        Format::Ply => ply::parse(&bytes)?,
    };
    transform_scene(&mut io, src_axis, UpAxis::Z, scale);
    Ok((format, io))
}

/// Inspect an external interchange file without modifying any project.
pub fn inspect_file(
    path: &Path,
    format_arg: FormatArg,
    up_axis_arg: UpAxisArg,
    scale: f64,
) -> Result<InspectResult, Error> {
    let (format, io) = load_io_scene(path, format_arg, up_axis_arg, scale)?;
    let vertices: usize = io.meshes.iter().map(|m| m.positions.len()).sum();
    let faces: usize = io.meshes.iter().map(|m| m.faces.len()).sum();
    Ok(InspectResult {
        format: format.as_str().into(),
        entities: io.nodes.len(),
        meshes: io.meshes.len(),
        vertices,
        faces,
        materials: io.materials.len(),
        extensions_used: io.extensions_used,
        extensions_required: io.extensions_required,
        loss_report: io.loss_report,
    })
}

/// Import an external interchange file into `scene`.
pub fn import_into_scene(
    scene: &mut Scene,
    path: &Path,
    format_arg: FormatArg,
    up_axis_arg: UpAxisArg,
    scale: f64,
    prefix: Option<&str>,
) -> Result<ImportResult, Error> {
    let (format, io) = load_io_scene(path, format_arg, up_axis_arg, scale)?;
    let mut result = io_to_scene(scene, &io, prefix, "/file")?;
    result.format = format.as_str().into();
    Ok(result)
}

/// Export all or selected entities from `scene` to `output`.
#[allow(clippy::too_many_arguments)]
pub fn export_from_scene(
    scene: &Scene,
    output: &Path,
    format_arg: FormatArg,
    ids: Option<&[String]>,
    up_axis_arg: UpAxisArg,
    scale: f64,
    ascii: bool,
    overwrite: bool,
) -> Result<ExportResult, Error> {
    let (res, _) = export_from_scene_with_options(
        scene,
        output,
        format_arg,
        ids,
        None,
        None,
        up_axis_arg,
        scale,
        ascii,
        overwrite,
    )?;
    Ok(res)
}

/// Export all or selected entities (plus optional rigs, morphs, and actions) from `scene` to `output`.
#[allow(clippy::too_many_arguments)]
pub fn export_from_scene_with_options(
    scene: &Scene,
    output: &Path,
    format_arg: FormatArg,
    ids: Option<&[String]>,
    actions: Option<&[String]>,
    bake_fps: Option<f64>,
    up_axis_arg: UpAxisArg,
    scale: f64,
    ascii: bool,
    overwrite: bool,
) -> Result<(ExportResult, Vec<Warning>), Error> {
    let scale = check_scale(scale, "/scale")?;
    let fps = bake_fps.unwrap_or(30.0);
    if !fps.is_finite() || !(1.0..=240.0).contains(&fps) {
        return Err(Error::new(
            Code::InputInvalid,
            "/bake_fps",
            format!("bake_fps must be finite and in 1..=240, got {fps}"),
        ));
    }
    let format = resolve_format(output, format_arg, "/output")?;
    let dst_axis = resolve_up_axis(format, up_axis_arg);
    ensure_writable(output, overwrite, "/output")?;

    let (mut io, exported_entities, exported_meshes) = scene_to_io(scene, ids)?;
    let warnings = if matches!(format, Format::Glb | Format::Gltf) {
        anim_bridge::export_skins_morphs_anims(
            scene,
            &mut io,
            &exported_entities,
            &exported_meshes,
            actions,
            fps,
        )?
    } else {
        Vec::new()
    };
    transform_scene(&mut io, UpAxis::Z, dst_axis, scale);

    let entity_count = io.nodes.len();
    let face_count: usize = io.meshes.iter().map(|m| m.faces.len()).sum();

    let (primary_bytes, companion, triangles) = match format {
        Format::Glb => {
            let (bytes, tris) = gltf::write_glb(&mut io)?;
            (bytes, None, tris)
        }
        Format::Gltf => {
            let bin_path = companion_path(output, "bin");
            ensure_writable(&bin_path, overwrite, "/output")?;
            let bin_name = bin_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("output.bin")
                .to_owned();
            let (gltf_bytes, bin_bytes, tris) = gltf::write_gltf(&mut io, &bin_name)?;
            (gltf_bytes, Some((bin_path, bin_bytes)), tris)
        }
        Format::Obj => {
            let mtl_path = companion_path(output, "mtl");
            let mtl_name = mtl_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("output.mtl")
                .to_owned();
            let (obj_bytes, mtl_bytes, tris) = obj::write(&mut io, &mtl_name)?;
            let companion = if let Some(mb) = mtl_bytes {
                ensure_writable(&mtl_path, overwrite, "/output")?;
                Some((mtl_path, mb))
            } else {
                None
            };
            (obj_bytes, companion, tris)
        }
        Format::Stl => {
            let (bytes, tris) = if ascii {
                stl::write_ascii(&mut io)?
            } else {
                stl::write_binary(&mut io)?
            };
            (bytes, None, tris)
        }
        Format::Ply => {
            let (bytes, tris) = if ascii {
                ply::write_ascii(&mut io)?
            } else {
                ply::write_binary(&mut io)?
            };
            (bytes, None, tris)
        }
    };

    let mut total_bytes = primary_bytes.len() as u64;
    if let Some((ref cpath, ref cbytes)) = companion {
        write_bytes(cpath, cbytes, "/output")?;
        total_bytes += cbytes.len() as u64;
    }
    write_bytes(output, &primary_bytes, "/output")?;

    Ok((
        ExportResult {
            format: format.as_str().into(),
            output: output.to_string_lossy().into_owned(),
            bytes: total_bytes,
            entities: entity_count,
            triangles,
            faces: face_count,
            loss_report: io.loss_report,
        },
        warnings,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_ids_triangulation_and_error_paths() {
        assert_eq!(sanitize_id("a b/c!", "fb"), "a_b_c");
        assert_eq!(sanitize_id("!!!", "fb"), "fb");
        let mut used = BTreeSet::new();
        assert_eq!(unique_id("x", &mut used), "x");
        assert_eq!(unique_id("x", &mut used), "x_2");
        assert_eq!(unique_id("x", &mut used), "x_3");

        assert_eq!(
            companion_path(Path::new("a.gltf"), "bin"),
            PathBuf::from("a.bin")
        );
        assert_eq!(
            companion_path(Path::new("dir/a.gltf"), "bin"),
            PathBuf::from("dir/a.bin")
        );

        assert!(percent_decode("a%2", "/f").is_err());
        assert!(percent_decode("a%ZZ", "/f").is_err());
        assert!(percent_decode("%ff", "/f").is_err());
        assert_eq!(percent_decode("a%20b", "/f").unwrap(), "a b");

        // Directory rejected by read_file_bounded.
        assert!(read_file_bounded(Path::new("."), "/f").is_err());
        // Invalid scale rejected.
        assert!(check_scale(0.0, "/scale").is_err());
        assert!(check_scale(f64::NAN, "/scale").is_err());
        assert_eq!(check_scale(2.0, "/scale").unwrap(), 2.0);
        // Bad extension rejected.
        assert!(resolve_format(Path::new("noext"), FormatArg::Auto, "/file").is_err());
        assert_eq!(
            resolve_format(Path::new("a.glb"), FormatArg::Obj, "/file").unwrap(),
            Format::Obj
        );

        // scene_to_io errors: empty ids, unknown id, missing mesh asset.
        let scene = Scene::default();
        assert_eq!(
            scene_to_io(&scene, Some(&[])).unwrap_err().code,
            Code::InputInvalid
        );
        assert_eq!(
            scene_to_io(&scene, Some(&["missing".into()]))
                .unwrap_err()
                .code,
            Code::EntityNotFound
        );
        let mut broken = Scene::default();
        broken.entities.insert(
            "e".into(),
            Entity {
                name: "e".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Asset { id: "ghost".into() },
                    material: None,
                },
            },
        );
        assert_eq!(
            scene_to_io(&broken, None).unwrap_err().code,
            Code::MeshNotFound
        );

        // triangulate_io_mesh on a quad with uv/normals/colors/materials.
        let quad = IoMesh {
            name: "q".into(),
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            faces: vec![vec![0, 1, 2, 3]],
            corner_uvs: Some(vec![vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]]),
            corner_normals: Some(vec![vec![[0.0, 0.0, 1.0]; 4]]),
            corner_colors: Some(vec![vec![[1.0, 0.0, 0.0, 1.0]; 4]]),
            face_materials: Some(vec![Some(0)]),
            ..IoMesh::default()
        };
        let mut loss = Vec::new();
        let (_, tris, uvs, ns, cs, ms) = triangulate_io_mesh(&quad, &mut loss).unwrap();
        assert_eq!(tris.len(), 2);
        assert!(uvs.is_some() && ns.is_some() && cs.is_some() && ms.is_some());
        assert!(loss.iter().any(|l| l.kind == "triangulated"));

        // io_to_scene normalizes degenerate rotation/scale/translation cleanly.
        let io = IoScene {
            nodes: vec![IoNode {
                name: "weird".into(),
                parent: None,
                mesh: Some(0),
                skin: None,
                translation: [f64::NAN, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 0.0],
                scale: [0.0, f64::INFINITY, 1.0],
            }],
            meshes: vec![quad],
            materials: vec![IoMaterial::default()],
            ..IoScene::default()
        };
        let mut dst = Scene::default();
        let res = io_to_scene(&mut dst, &io, None, "/file").unwrap();
        assert_eq!(
            dst.entities[&res.entities[0]].transform.translation,
            [0.0, 0.0, 0.0]
        );
        assert_eq!(
            dst.entities[&res.entities[0]].transform.scale,
            [1.0, 1.0, 1.0]
        );
        assert_eq!(
            dst.entities[&res.entities[0]].transform.rotation,
            TransformRotation::Quaternion([0.0, 0.0, 0.0, 1.0])
        );

        // Cover read_file_bounded size cap, write_bytes error, invalid mesh, and material_slot round-trip.
        let tmp = std::env::temp_dir().join(format!("formora-io-cap-{}", std::process::id()));
        fs::write(&tmp, b"0123456789abcdef").unwrap();
        assert!(read_file_bounded_with_limit(&tmp, 4, "/file").is_err());
        let _ = fs::remove_file(&tmp);
        assert!(
            write_bytes(
                Path::new("/nonexistent-formora-dir/out.bin"),
                b"x",
                "/output"
            )
            .is_err()
        );
        let bad_mesh = IoMesh {
            name: "bad".into(),
            positions: vec![[0.0; 3]],
            faces: vec![vec![0, 0, 0]],
            ..IoMesh::default()
        };
        assert!(io_mesh_to_handle(&bad_mesh, &[], "/file").is_err());
        let mut loss = Vec::new();
        assert!(
            triangulate_io_mesh(
                &IoMesh {
                    faces: vec![vec![0, 0, 0, 0]],
                    ..bad_mesh
                },
                &mut loss
            )
            .is_err()
        );
        let mat_map = BTreeMap::from([("m0".to_owned(), 0usize)]);
        let io_back =
            handle_to_io_mesh("m", &dst.mesh_assets[&res.meshes[0]], None, &mat_map).unwrap();
        assert!(io_back.face_materials.is_some());

        // Custom UV layer fallback (uv:map0 when uv:uv is absent) and contain_path edge cases.
        let mut custom_uv = Mesh::from_faces(
            &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            &[[0, 1, 2]],
        )
        .unwrap();
        custom_uv
            .add_layer("uv:map0", Domain::Corner, AttributeType::Vec2)
            .unwrap();
        let h_custom = MeshHandle::from_topology(custom_uv, None);
        assert!(
            handle_to_io_mesh("c", &h_custom, None, &mat_map)
                .unwrap()
                .corner_uvs
                .is_some()
        );
        assert!(contain_path(Path::new("."), "a\0b", "/file").is_err());
        assert!(contain_path(Path::new("."), "./", "/file").is_err());
        assert!(contain_path(Path::new("/nonexistent-formora-base"), "a.bin", "/file").is_err());
        assert!(contain_path(Path::new("."), "sub/nonexistent.bin", "/file").is_ok());
        assert_eq!(normalize_vec3([0.0, 0.0, 0.0]), [0.0, 0.0, 0.0]);
        assert_eq!(normalize_vec3([1e200, 0.0, 0.0]), [1.0, 0.0, 0.0]);
        assert_eq!(normalize_vec3([0.0, -1e-200, 0.0]), [0.0, -1.0, 0.0]);
        assert_eq!(normalize_vec3([f64::NAN, 0.0, 0.0]), [0.0, 0.0, 0.0]);
        assert_eq!(resolve_up_axis(Format::Glb, UpAxisArg::Z), UpAxis::Z);
        assert_eq!(sanitize_id(&"a".repeat(120), "fb").len(), 96);

        // Plane entity with material exercises scene_to_io plane material assignment.
        let mut s_plane = Scene::default();
        s_plane.materials.insert(
            "pm".into(),
            Material {
                base_color: [1.0, 0.5, 0.25, 1.0],
                roughness: 0.5,
                metallic: 0.0,
            },
        );
        s_plane.entities.insert(
            "pl".into(),
            Entity {
                name: "pl".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Plane { size: [2.0, 2.0] },
                    material: Some("pm".into()),
                },
            },
        );
        let (io_pl, _, _) = scene_to_io(&s_plane, None).unwrap();
        assert!(io_pl.meshes[0].face_materials.is_some());

        // io_to_scene normalizes all non-finite translation axes cleanly.
        let mut dst2 = Scene::default();
        let io_nan = IoScene {
            nodes: vec![IoNode {
                name: "nan_node".into(),
                parent: None,
                mesh: None,
                skin: None,
                translation: [f64::NAN, f64::INFINITY, f64::NEG_INFINITY],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
            }],
            ..IoScene::default()
        };
        let r2 = io_to_scene(&mut dst2, &io_nan, None, "/file").unwrap();
        assert_eq!(
            dst2.entities[&r2.entities[0]].transform.translation,
            [0.0, 0.0, 0.0]
        );

        // Flat (zero-determinant) entity exercises scene_to_io singular fallback & io_to_scene Z scale fallback.
        let mut flat_scene = Scene::default();
        flat_scene.entities.insert(
            "flat".into(),
            Entity {
                name: "flat".into(),
                parent: None,
                transform: Transform {
                    translation: [1.0, 2.0, 3.0],
                    rotation: TransformRotation::Quaternion([0.0, 0.0, 0.0, 1.0]),
                    scale: [1.0, 1.0, 0.0],
                    ..Transform::default()
                },
                content: EntityKind::Empty,
            },
        );
        let (io_flat, _, _) = scene_to_io(&flat_scene, None).unwrap();
        assert_eq!(io_flat.nodes[0].scale, [1.0, 1.0, 0.0]);
        let mut dst3 = Scene::default();
        let r3 = io_to_scene(&mut dst3, &io_flat, None, "/file").unwrap();
        assert_eq!(
            dst3.entities[&r3.entities[0]].transform.scale,
            [1.0, 1.0, 1.0]
        );

        // Cover io_mesh_to_handle limit check (small inline helper? test io_mesh_to_handle with
        // invalid material slot, partial corner arrays, and handle_to_io_mesh with unmapped slot)
        // plus read_file_bounded_with_limit(0) and contain_path symlink-to-directory error.
        let mut partial = IoMesh {
            name: "p".into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            faces: vec![vec![0, 1, 2]],
            corner_uvs: Some(vec![]),
            corner_normals: Some(vec![]),
            corner_colors: Some(vec![]),
            face_materials: Some(vec![Some(99)]),
            ..IoMesh::default()
        };
        let (ph, fc) = io_mesh_to_handle(&partial, &[], "/file").unwrap();
        assert_eq!(fc, 1);
        assert!(
            handle_to_io_mesh("p", &ph, None, &BTreeMap::new())
                .unwrap()
                .face_materials
                .is_none()
        );
        partial.corner_uvs = Some(vec![vec![[f64::NAN, 0.0]]]);
        partial.corner_colors = Some(vec![vec![[f64::NAN, 0.0, 0.0, 1.0]]]);
        assert!(io_mesh_to_handle(&partial, &[], "/file").is_ok());

        // Test contain_path with absolute path after Windows-style backslash prefix and long name truncation.
        assert!(contain_path(Path::new("."), "\\abs\\x.bin", "/file").is_err());
        assert_eq!(unique_id(&"k".repeat(140), &mut BTreeSet::new()).len(), 120);
        let mut u_set = BTreeSet::new();
        assert_eq!(unique_id("dup", &mut u_set), "dup");
        assert_eq!(unique_id("dup", &mut u_set), "dup_2");

        // Test ensure_writable on existing file with overwrite=false and overwrite=true.
        let tmp_w = std::env::temp_dir().join(format!("formora-io-ew-{}", std::process::id()));
        fs::write(&tmp_w, b"x").unwrap();
        assert!(ensure_writable(&tmp_w, false, "/output").is_err());
        assert!(ensure_writable(&tmp_w, true, "/output").is_ok());
        let _ = fs::remove_file(&tmp_w);

        // Cover scene_to_io parent/child linking + transform_scene Z->Y->Z + handle_to_io_mesh empty material_slot.
        let mut s_hier = Scene::default();
        s_hier.entities.insert(
            "p".into(),
            Entity {
                name: "p".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Empty,
            },
        );
        s_hier.entities.insert(
            "c".into(),
            Entity {
                name: "c".into(),
                parent: Some("p".into()),
                transform: Transform {
                    translation: [1.0, 2.0, 3.0],
                    rotation: TransformRotation::Quaternion([0.0, 0.0, 0.0, 1.0]),
                    scale: [2.0, 3.0, 4.0],
                    ..Transform::default()
                },
                content: EntityKind::Mesh {
                    geometry: Geometry::Cube {
                        size: [1.0, 1.0, 1.0],
                    },
                    material: None,
                },
            },
        );
        let (mut io_h, _, _) = scene_to_io(&s_hier, Some(&["p".into()])).unwrap();
        assert_eq!(io_h.nodes.len(), 2);
        transform_scene(&mut io_h, UpAxis::Z, UpAxis::Y, 2.0);
        let c_idx = io_h.nodes.iter().position(|n| n.name == "c").unwrap();
        assert_eq!(io_h.nodes[c_idx].translation, [2.0, 6.0, -4.0]);
        assert_eq!(io_h.nodes[c_idx].scale, [2.0, 4.0, 3.0]);
        transform_scene(&mut io_h, UpAxis::Y, UpAxis::Z, 0.5);
        assert_eq!(io_h.nodes[c_idx].translation, [1.0, 2.0, 3.0]);
        assert_eq!(io_h.nodes[c_idx].scale, [2.0, 3.0, 4.0]);
        assert!(format_check_args());
    }

    fn format_check_args() -> bool {
        let mut empty = IoMesh {
            name: "e".into(),
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            faces: vec![vec![0, 1, 2]],
            ..IoMesh::default()
        };
        let _ = empty.corner_normals.insert(vec![vec![[0.0, 0.0, 1.0]; 3]]);
        let (h, _) = io_mesh_to_handle(&empty, &[], "/file").unwrap();
        assert!(
            handle_to_io_mesh("e", &h, None, &BTreeMap::new())
                .unwrap()
                .corner_normals
                .is_some()
        );
        true
    }
}
