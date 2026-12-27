//! Pure safe-Rust OpenUSD ASCII (`.usda`) and uncompressed `.usdz` import and inspection.
//! See `docs/usd.md`.
pub mod usda;
pub mod usdz;

use formora_core::error::{Code, Error, quoted};
use formora_core::material_graph::{GraphNode, MaterialDef, MaterialGraph, MaterialOutputs};
use formora_core::mesh::{MeshAsset, MeshHandle, Polygon, UvLayout};
use formora_core::operation::Warning;
use formora_core::scene::{Entity, EntityKind, Geometry, Material, Scene, Transform};
use formora_core::transforms::TransformRotation;
use glam::{DMat3, DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::Path;

use self::usda::{UsdAttribute, UsdPrim, UsdStage, UsdValue};

/// Maximum input file size allowed for `.usda` / `.usdz` import and inspection (256 MiB).
pub const MAX_INPUT_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum total expanded bytes allowed inside a `.usdz` archive (1 GiB).
pub const MAX_EXPANDED_BYTES: u64 = usdz::MAX_EXPANDED_BYTES;
/// Maximum prim hierarchy depth.
pub const MAX_DEPTH: usize = usda::MAX_DEPTH;
/// Maximum total vertices across a stage.
pub const MAX_VERTICES: usize = usda::MAX_VERTICES;

/// One unsupported prim, attribute, or metadata entry discovered in a USD stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnsupportedItem {
    /// Prim path where the item was found.
    pub prim_path: String,
    /// Kind of item (`prim`, `attribute`, or `metadata`).
    pub kind: String,
    /// Prim type or attribute name.
    pub name: String,
    /// Human-readable reason it is not imported.
    pub reason: String,
}

/// Summary returned by `usd.inspect`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsdInspectResult {
    /// Detected file format (`usda` or `usdz`).
    pub format: String,
    /// Stage `metersPerUnit` (defaults to `0.01` when omitted).
    pub meters_per_unit: f64,
    /// Stage `upAxis` (defaults to `"Y"` when omitted).
    pub up_axis: String,
    /// Optional stage `defaultPrim`.
    pub default_prim: Option<String>,
    /// Total prims visited (including root/material/shader prims).
    pub prims: usize,
    /// Number of `Xform` prims.
    pub xforms: usize,
    /// Number of `Mesh` prims.
    pub meshes: usize,
    /// Total vertex count across all meshes.
    pub vertices: usize,
    /// Total face count across all meshes.
    pub faces: usize,
    /// Number of `GeomSubset` prims.
    pub geom_subsets: usize,
    /// Number of `Material` prims.
    pub materials: usize,
    /// Number of `Camera` prims.
    pub cameras: usize,
    /// Total number of supported light prims.
    pub lights: usize,
    /// Breakdown of light prims by USD type name.
    pub lights_by_type: BTreeMap<String, usize>,
    /// Unsupported prims, attributes, or metadata items.
    pub unsupported: Vec<UnsupportedItem>,
}

/// Summary returned by `usd.import`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UsdImportResult {
    /// Detected file format (`usda` or `usdz`).
    pub format: String,
    /// Stage `metersPerUnit` used for scaling (defaults to `0.01` when omitted).
    pub meters_per_unit: f64,
    /// Stage `upAxis` converted from (defaults to `"Y"` when omitted).
    pub up_axis: String,
    /// IDs of imported entities.
    pub entities: Vec<String>,
    /// IDs of imported mesh assets.
    pub meshes: Vec<String>,
    /// IDs of imported materials.
    pub materials: Vec<String>,
    /// Number of cameras imported.
    pub cameras: usize,
    /// Number of lights imported.
    pub lights: usize,
}

fn is_supported_light(kind: &str) -> bool {
    matches!(
        kind,
        "DistantLight" | "SphereLight" | "RectLight" | "DomeLight"
    )
}

fn read_usd_file_bounded(path: &Path, err_path: &str) -> Result<Vec<u8>, Error> {
    let name = quoted(&path.to_string_lossy());
    let meta = fs::metadata(path).map_err(|e| {
        Error::new(
            Code::UsdParseError,
            err_path,
            format!("cannot read {name}: {e}"),
        )
    })?;
    if !meta.is_file() {
        return Err(Error::new(
            Code::UsdParseError,
            err_path,
            format!("{name} is not a regular file"),
        ));
    }
    if meta.len() > MAX_INPUT_BYTES {
        return Err(Error::new(
            Code::LimitExceeded,
            err_path,
            format!(
                "file {name} is {} bytes; limit is {MAX_INPUT_BYTES} bytes",
                meta.len()
            ),
        ));
    }
    let file = fs::File::open(path).map_err(|e| {
        Error::new(
            Code::UsdParseError,
            err_path,
            format!("cannot open {name}: {e}"),
        )
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            Error::new(
                Code::UsdParseError,
                err_path,
                format!("failed reading {name}: {e}"),
            )
        })?;
    if bytes.len() as u64 > MAX_INPUT_BYTES {
        return Err(Error::new(
            Code::LimitExceeded,
            err_path,
            format!("file {name} grew past the {MAX_INPUT_BYTES}-byte limit"),
        ));
    }
    Ok(bytes)
}

/// Load and parse a `.usda` or `.usdz` stage from disk without modifying any project.
pub fn load_stage(path: &Path, err_path: &str) -> Result<(String, UsdStage), Error> {
    let bytes = read_usd_file_bounded(path, err_path)?;
    if bytes.starts_with(usdz::USDC_MAGIC) {
        return Err(Error::new(
            Code::UsdUnsupportedFormat,
            err_path,
            "binary USD crate format (PXR-USDC) is not supported",
        )
        .hint("convert the file to ASCII .usda or uncompressed .usdz"));
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "usda" => {
            let stage = usda::parse_usda_bytes(&bytes, err_path)?;
            Ok(("usda".to_owned(), stage))
        }
        "usdz" => {
            let entries = usdz::read_usdz(&bytes, err_path)?;
            let root = entries
                .iter()
                .find(|e| {
                    let lower = e.name.to_ascii_lowercase();
                    lower.ends_with(".usda") || lower.ends_with(".usdc") || lower.ends_with(".usd")
                })
                .ok_or_else(|| {
                    Error::new(
                        Code::UsdParseError,
                        err_path,
                        "USDZ archive does not contain a root USD layer",
                    )
                })?;
            if root.name.to_ascii_lowercase().ends_with(".usdc")
                || root.data.starts_with(usdz::USDC_MAGIC)
            {
                return Err(Error::new(
                    Code::UsdUnsupportedFormat,
                    err_path,
                    format!(
                        "USDZ root layer {} uses binary crate format (PXR-USDC), which is not supported",
                        quoted(&root.name)
                    ),
                ));
            }
            let stage = usda::parse_usda_bytes(&root.data, err_path)?;
            Ok(("usdz".to_owned(), stage))
        }
        "usdc" => Err(Error::new(
            Code::UsdUnsupportedFormat,
            err_path,
            "binary USD crate format (.usdc) is not supported",
        )
        .hint("use .usda or uncompressed .usdz")),
        _ => Err(Error::new(
            Code::UsdUnsupportedFormat,
            err_path,
            format!(
                "unsupported USD extension for {}",
                quoted(&path.to_string_lossy())
            ),
        )
        .hint("use a .usda or .usdz file")),
    }
}

fn collect_unsupported_for_prim(prim: &UsdPrim, out: &mut Vec<UnsupportedItem>) {
    for key in ["references", "payload", "variantSets", "variants"] {
        if prim.metadata.contains_key(key) {
            out.push(UnsupportedItem {
                prim_path: prim.path.clone(),
                kind: "metadata".to_owned(),
                name: key.to_owned(),
                reason: format!("{key} composition is not supported on {}", prim.path),
            });
        }
    }
    let known = matches!(
        prim.kind.as_str(),
        "" | "Xform"
            | "Scope"
            | "Mesh"
            | "GeomSubset"
            | "Material"
            | "Shader"
            | "Camera"
            | "DistantLight"
            | "SphereLight"
            | "RectLight"
            | "DomeLight"
    );
    if !known {
        out.push(UnsupportedItem {
            prim_path: prim.path.clone(),
            kind: "prim".to_owned(),
            name: prim.kind.clone(),
            reason: format!("unsupported prim type {} at {}", prim.kind, prim.path),
        });
    }
    for attr in &prim.attributes {
        if attr.name == "skel:joints" || attr.name == "timeSamples" {
            out.push(UnsupportedItem {
                prim_path: prim.path.clone(),
                kind: "attribute".to_owned(),
                name: attr.name.clone(),
                reason: format!("unsupported attribute {} at {}", attr.name, prim.path),
            });
        }
    }
}

/// Inspect a `.usda` or `.usdz` file without modifying any project.
pub fn inspect_file(path: &Path) -> Result<UsdInspectResult, Error> {
    let (format, stage) = load_stage(path, "/file")?;
    let mut result = UsdInspectResult {
        format,
        meters_per_unit: stage.meters_per_unit,
        up_axis: stage.up_axis.clone(),
        default_prim: stage.default_prim.clone(),
        prims: 0,
        xforms: 0,
        meshes: 0,
        vertices: 0,
        faces: 0,
        geom_subsets: 0,
        materials: 0,
        cameras: 0,
        lights: 0,
        lights_by_type: BTreeMap::new(),
        unsupported: Vec::new(),
    };

    let mut stack: Vec<&UsdPrim> = stage.prims.iter().rev().collect();
    while let Some(prim) = stack.pop() {
        result.prims += 1;
        collect_unsupported_for_prim(prim, &mut result.unsupported);
        match prim.kind.as_str() {
            "Xform" => result.xforms += 1,
            "Mesh" => {
                result.meshes += 1;
                if let Some(arr) =
                    find_attr(prim, "points").and_then(|a| a.value.as_ref()?.as_array())
                {
                    result.vertices += arr.len();
                }
                if let Some(arr) =
                    find_attr(prim, "faceVertexCounts").and_then(|a| a.value.as_ref()?.as_array())
                {
                    result.faces += arr.len();
                }
            }
            "GeomSubset" => result.geom_subsets += 1,
            "Material" => result.materials += 1,
            "Camera" => result.cameras += 1,
            k if is_supported_light(k) => {
                result.lights += 1;
                *result.lights_by_type.entry(k.to_owned()).or_insert(0) += 1;
            }
            _ => {}
        }
        for child in prim.children.iter().rev() {
            stack.push(child);
        }
    }

    Ok(result)
}

fn find_attr<'a>(prim: &'a UsdPrim, name: &str) -> Option<&'a UsdAttribute> {
    prim.attributes.iter().find(|a| a.name == name)
}

fn find_rel<'a>(prim: &'a UsdPrim, name: &str) -> Option<&'a str> {
    prim.relationships
        .iter()
        .find(|r| r.name == name)
        .and_then(|r| r.targets.first().map(String::as_str))
}

fn norm_f64(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

/// Right-handed `+90°` X rotation: `(x, y, z)_Yup -> (x, -z, y)_Zup` (`det = +1`).
fn yup_to_zup_vec3(v: [f64; 3]) -> [f64; 3] {
    [norm_f64(v[0]), norm_f64(-v[2]), norm_f64(v[1])]
}

fn rot_yup_to_zup() -> DMat3 {
    // Columns are images of basis vectors: X->(1,0,0), Y->(0,0,1), Z->(0,-1,0).
    DMat3::from_cols(
        DVec3::new(1.0, 0.0, 0.0),
        DVec3::new(0.0, 0.0, 1.0),
        DVec3::new(0.0, -1.0, 0.0),
    )
}

fn convert_point(p: [f64; 3], scale: f64, y_up: bool) -> [f64; 3] {
    let v = if y_up { yup_to_zup_vec3(p) } else { p };
    [
        norm_f64(v[0] * scale),
        norm_f64(v[1] * scale),
        norm_f64(v[2] * scale),
    ]
}

fn convert_normal(n: [f64; 3], y_up: bool) -> [f64; 3] {
    let v = if y_up { yup_to_zup_vec3(n) } else { n };
    let len = libm::sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
    if !len.is_finite() || len == 0.0 {
        [0.0, 0.0, 0.0]
    } else {
        [
            norm_f64(v[0] / len),
            norm_f64(v[1] / len),
            norm_f64(v[2] / len),
        ]
    }
}

fn euler_xyz_mat(order: &str, deg: [f64; 3]) -> DMat3 {
    let rx = DMat3::from_rotation_x(deg[0].to_radians());
    let ry = DMat3::from_rotation_y(deg[1].to_radians());
    let rz = DMat3::from_rotation_z(deg[2].to_radians());
    match order {
        "XYZ" => rz * ry * rx,
        "XZY" => ry * rz * rx,
        "YXZ" => rz * rx * ry,
        "YZX" => rx * rz * ry,
        "ZXY" => ry * rx * rz,
        "ZYX" => rx * ry * rz,
        _ => rz * ry * rx,
    }
}

fn try_normalize_quat(x: f64, y: f64, z: f64, w: f64) -> Option<DQuat> {
    if ![x, y, z, w].iter().all(|v| v.is_finite()) {
        return None;
    }
    let len = libm::sqrt(x * x + y * y + z * z + w * w);
    if !len.is_finite() || len <= 1e-18 {
        return None;
    }
    Some(DQuat::from_xyzw(x / len, y / len, z / len, w / len))
}

fn prim_local_matrix(prim: &UsdPrim, err_path: &str) -> Result<DMat4, Error> {
    let bad_xform = |msg: String| {
        Error::new(
            Code::UsdParseError,
            err_path,
            format!(
                "line {}, column {}: invalid transform on {}: {msg}",
                prim.line, prim.column, prim.path
            ),
        )
    };
    let order = find_attr(prim, "xformOpOrder")
        .and_then(|a| a.value.as_ref()?.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(UsdValue::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let eval_op = |op_name: &str| -> Result<Option<DMat4>, Error> {
        let Some(val) = find_attr(prim, op_name).and_then(|a| a.value.as_ref()) else {
            return Ok(None);
        };
        if op_name == "xformOp:transform" || op_name.starts_with("xformOp:transform:") {
            let Some(rows) = val.as_tuple() else {
                return Ok(None);
            };
            if rows.len() != 4 {
                return Err(bad_xform(format!("{op_name} must have 4 rows")));
            }
            let mut cols = [0.0f64; 16];
            for (c, row) in rows.iter().enumerate() {
                let Some(r) = row.as_vec4() else {
                    return Ok(None);
                };
                if !r.iter().all(|v| v.is_finite()) {
                    return Err(bad_xform(format!("{op_name} contains non-finite value")));
                }
                for k in 0..4 {
                    cols[c * 4 + k] = r[k];
                }
            }
            // USD row-vector matrix rows equal column-vector matrix columns.
            return Ok(Some(DMat4::from_cols_slice(&cols)));
        }
        if op_name == "xformOp:translate" || op_name.starts_with("xformOp:translate:") {
            let Some(t) = val.as_vec3() else {
                return Ok(None);
            };
            if !t.iter().all(|v| v.is_finite()) {
                return Err(bad_xform(format!("{op_name} contains non-finite value")));
            }
            return Ok(Some(DMat4::from_translation(DVec3::from_array(t))));
        }
        if op_name == "xformOp:scale" || op_name.starts_with("xformOp:scale:") {
            let Some(s) = val.as_vec3() else {
                return Ok(None);
            };
            if !s.iter().all(|v| v.is_finite()) {
                return Err(bad_xform(format!("{op_name} contains non-finite value")));
            }
            return Ok(Some(DMat4::from_scale(DVec3::from_array(s))));
        }
        if op_name == "xformOp:rotateX" || op_name.starts_with("xformOp:rotateX:") {
            let Some(deg) = val.as_f64() else {
                return Ok(None);
            };
            if !deg.is_finite() {
                return Err(bad_xform(format!("{op_name} contains non-finite angle")));
            }
            return Ok(Some(DMat4::from_rotation_x(deg.to_radians())));
        }
        if op_name == "xformOp:rotateY" || op_name.starts_with("xformOp:rotateY:") {
            let Some(deg) = val.as_f64() else {
                return Ok(None);
            };
            if !deg.is_finite() {
                return Err(bad_xform(format!("{op_name} contains non-finite angle")));
            }
            return Ok(Some(DMat4::from_rotation_y(deg.to_radians())));
        }
        if op_name == "xformOp:rotateZ" || op_name.starts_with("xformOp:rotateZ:") {
            let Some(deg) = val.as_f64() else {
                return Ok(None);
            };
            if !deg.is_finite() {
                return Err(bad_xform(format!("{op_name} contains non-finite angle")));
            }
            return Ok(Some(DMat4::from_rotation_z(deg.to_radians())));
        }
        for axis_order in ["XYZ", "XZY", "YXZ", "YZX", "ZXY", "ZYX"] {
            let prefix = format!("xformOp:rotate{axis_order}");
            if op_name == prefix || op_name.starts_with(&format!("{prefix}:")) {
                let Some(deg) = val.as_vec3() else {
                    return Ok(None);
                };
                if !deg.iter().all(|v| v.is_finite()) {
                    return Err(bad_xform(format!("{op_name} contains non-finite angle")));
                }
                return Ok(Some(DMat4::from_mat3(euler_xyz_mat(axis_order, deg))));
            }
        }
        if op_name == "xformOp:orient" || op_name.starts_with("xformOp:orient:") {
            let Some(q) = val.as_vec4() else {
                return Ok(None);
            };
            if !q.iter().all(|v| v.is_finite()) {
                return Err(bad_xform(format!("{op_name} contains non-finite value")));
            }
            // USD quat is (real, i, j, k).
            let Some(quat) = try_normalize_quat(q[1], q[2], q[3], q[0]) else {
                return Err(bad_xform(format!("{op_name} quaternion has zero length")));
            };
            return Ok(Some(DMat4::from_quat(quat)));
        }
        Ok(None)
    };

    if order.is_empty() {
        return Ok(eval_op("xformOp:transform")?.unwrap_or(DMat4::IDENTITY));
    }

    let mut mat = DMat4::IDENTITY;
    for entry in &order {
        let (invert, name) = match entry.strip_prefix("!invert!") {
            Some(rest) => (true, rest),
            None => (false, entry.as_str()),
        };
        if let Some(op_mat) = eval_op(name)? {
            let m = if invert {
                let det = op_mat.determinant();
                if !det.is_finite() || det.abs() <= 1e-18 {
                    return Err(bad_xform(format!(
                        "!invert!{name} is singular and cannot be inverted"
                    )));
                }
                let inv = op_mat.inverse();
                if !inv.is_finite() {
                    return Err(bad_xform(format!(
                        "!invert!{name} produced non-finite inverse"
                    )));
                }
                inv
            } else {
                op_mat
            };
            mat *= m;
            if !mat.is_finite() {
                return Err(bad_xform("composed matrix became non-finite".to_owned()));
            }
        }
    }
    Ok(mat)
}

fn convert_matrix_to_transform(
    local: DMat4,
    scale: f64,
    y_up: bool,
    prim: &UsdPrim,
    err_path: &str,
) -> Result<Transform, Error> {
    let bad_xform = |msg: &str| {
        Error::new(
            Code::UsdParseError,
            err_path,
            format!(
                "line {}, column {}: invalid transform on {}: {msg}",
                prim.line, prim.column, prim.path
            ),
        )
    };
    if !local.is_finite() {
        return Err(bad_xform("matrix contains non-finite value"));
    }
    let m3 = DMat3::from_mat4(local);
    let t_raw = local.w_axis.truncate().to_array();
    let (lin, trans) = if y_up {
        let r = rot_yup_to_zup();
        (r * m3 * r.transpose(), convert_point(t_raw, scale, true))
    } else {
        (m3, convert_point(t_raw, scale, false))
    };
    if !lin.is_finite() || !trans.iter().all(|v| v.is_finite()) {
        return Err(bad_xform("converted transform is non-finite"));
    }

    let sx = lin.x_axis.length();
    let sy = lin.y_axis.length();
    let sz = lin.z_axis.length();
    let mut s = [
        if sx > 0.0 && sx.is_finite() { sx } else { 1.0 },
        if sy > 0.0 && sy.is_finite() { sy } else { 1.0 },
        if sz > 0.0 && sz.is_finite() { sz } else { 1.0 },
    ];
    let det = lin.determinant();
    if !det.is_finite() {
        return Err(bad_xform("transform determinant is non-finite"));
    }
    if det < 0.0 {
        s[0] = -s[0];
    }
    let rot_mat = DMat3::from_cols(lin.x_axis / s[0], lin.y_axis / s[1], lin.z_axis / s[2]);
    if !rot_mat.is_finite() {
        return Err(bad_xform("rotation basis is non-finite"));
    }
    let raw_q = DQuat::from_mat3(&rot_mat);
    let mut q = try_normalize_quat(raw_q.x, raw_q.y, raw_q.z, raw_q.w)
        .ok_or_else(|| bad_xform("rotation quaternion cannot be normalized"))?;
    if !q.is_finite() {
        return Err(bad_xform("rotation quaternion is non-finite"));
    }
    if q.w < 0.0 {
        q = -q;
    }
    Ok(Transform {
        translation: trans,
        rotation: TransformRotation::Quaternion([
            norm_f64(q.x),
            norm_f64(q.y),
            norm_f64(q.z),
            norm_f64(q.w),
        ]),
        scale: [norm_f64(s[0]), norm_f64(s[1]), norm_f64(s[2])],
        ..Transform::default()
    })
}

fn is_identity_matrix(m: DMat4) -> bool {
    let diff = (m - DMat4::IDENTITY).to_cols_array();
    diff.iter().all(|v| v.abs() <= 1e-12)
}

fn sanitize_usd_id(raw: &str, fallback: &str) -> String {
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

fn const_node(value: serde_json::Value) -> GraphNode {
    let mut params = BTreeMap::new();
    params.insert("value".to_owned(), value);
    GraphNode {
        node_type: "constant".to_owned(),
        params,
        inputs: BTreeMap::new(),
    }
}

struct ParsedMaterial {
    id: String,
    legacy: Material,
    graph: Option<MaterialDef>,
}

fn parse_material_prim(prim: &UsdPrim, used_mats: &mut BTreeSet<String>) -> ParsedMaterial {
    let authored_id = find_attr(prim, "formora:id")
        .and_then(|a| a.value.as_ref()?.as_str())
        .map(str::to_owned);
    let base_id = authored_id
        .as_deref()
        .map(|s| sanitize_usd_id(s, "material"))
        .unwrap_or_else(|| sanitize_usd_id(&prim.name, "material"));
    let id = unique_id(&base_id, used_mats);

    let mut diffuse = [0.18, 0.18, 0.18];
    let mut metallic = 0.0f64;
    let mut roughness = 0.5f64;
    let mut opacity = 1.0f64;
    let mut ior: Option<f64> = None;
    let mut emissive: Option<[f64; 3]> = None;

    if let Some(shader) = prim.children.iter().find(|c| {
        c.kind == "Shader"
            && find_attr(c, "info:id")
                .and_then(|a| a.value.as_ref()?.as_str())
                .is_none_or(|id| id == "UsdPreviewSurface")
    }) {
        if let Some(rgb) =
            find_attr(shader, "inputs:diffuseColor").and_then(|a| a.value.as_ref()?.as_vec3())
        {
            if rgb.iter().all(|v| v.is_finite()) {
                diffuse = rgb.map(|v| v.clamp(0.0, 1.0));
            }
        }
        if let Some(m) =
            find_attr(shader, "inputs:metallic").and_then(|a| a.value.as_ref()?.as_f64())
        {
            if m.is_finite() {
                metallic = m.clamp(0.0, 1.0);
            }
        }
        if let Some(r) =
            find_attr(shader, "inputs:roughness").and_then(|a| a.value.as_ref()?.as_f64())
        {
            if r.is_finite() {
                roughness = r.clamp(0.0, 1.0);
            }
        }
        if let Some(o) =
            find_attr(shader, "inputs:opacity").and_then(|a| a.value.as_ref()?.as_f64())
        {
            if o.is_finite() {
                opacity = o.clamp(0.0, 1.0);
            }
        }
        if let Some(v) = find_attr(shader, "inputs:ior").and_then(|a| a.value.as_ref()?.as_f64()) {
            if v.is_finite() && v > 0.0 {
                ior = Some(v);
            }
        }
        if let Some(e) =
            find_attr(shader, "inputs:emissiveColor").and_then(|a| a.value.as_ref()?.as_vec3())
        {
            if e.iter().all(|v| v.is_finite()) {
                emissive = Some(e);
            }
        }
    }

    let legacy = Material {
        base_color: [diffuse[0], diffuse[1], diffuse[2], opacity],
        roughness,
        metallic,
    };

    let graph = if ior.is_some() || emissive.is_some() {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "base_color".to_owned(),
            const_node(serde_json::json!(diffuse)),
        );
        nodes.insert("opacity".to_owned(), const_node(serde_json::json!(opacity)));
        nodes.insert(
            "roughness".to_owned(),
            const_node(serde_json::json!(roughness)),
        );
        nodes.insert(
            "metallic".to_owned(),
            const_node(serde_json::json!(metallic)),
        );
        let ior_val = ior.unwrap_or(1.5);
        nodes.insert("ior".to_owned(), const_node(serde_json::json!(ior_val)));
        let emission = emissive.map(|rgb| {
            nodes.insert("emission".to_owned(), const_node(serde_json::json!(rgb)));
            "emission".to_owned()
        });
        Some(MaterialDef::Graph {
            model: formora_core::material_graph::MaterialModel::Layered,
            graph: MaterialGraph {
                nodes,
                outputs: MaterialOutputs {
                    base_color: Some("base_color".to_owned()),
                    opacity: Some("opacity".to_owned()),
                    roughness: Some("roughness".to_owned()),
                    metallic: Some("metallic".to_owned()),
                    ior: Some("ior".to_owned()),
                    emission,
                    ..MaterialOutputs::default()
                },
                functions: BTreeMap::new(),
            },
        })
    } else {
        None
    };

    ParsedMaterial { id, legacy, graph }
}

fn build_mesh_asset(
    prim: &UsdPrim,
    mat_by_path: &BTreeMap<String, String>,
    scale: f64,
    y_up: bool,
    err_path: &str,
) -> Result<(MeshAsset, Option<String>), Error> {
    let raw_points = find_attr(prim, "points")
        .and_then(|a| a.value.as_ref()?.as_array())
        .ok_or_else(|| {
            Error::new(
                Code::UsdParseError,
                err_path,
                format!(
                    "line {}, column {}: mesh {} is missing points",
                    prim.line, prim.column, prim.path
                ),
            )
        })?;
    if raw_points.len() > MAX_VERTICES {
        return Err(Error::new(
            Code::LimitExceeded,
            err_path,
            format!(
                "mesh {} has {} vertices; limit is {MAX_VERTICES}",
                prim.path,
                raw_points.len()
            ),
        ));
    }

    let mut vertices = BTreeMap::new();
    let mut vert_ids = Vec::with_capacity(raw_points.len());
    for (i, item) in raw_points.iter().enumerate() {
        let p = item.as_vec3().ok_or_else(|| {
            Error::new(
                Code::UsdParseError,
                err_path,
                format!(
                    "line {}, column {}: invalid point at index {i} on {}",
                    prim.line, prim.column, prim.path
                ),
            )
        })?;
        if !p.iter().all(|v| v.is_finite()) {
            return Err(Error::new(
                Code::UsdParseError,
                err_path,
                format!(
                    "line {}, column {}: non-finite point at index {i} on {}",
                    prim.line, prim.column, prim.path
                ),
            ));
        }
        let id = format!("v{i:07}");
        vertices.insert(id.clone(), convert_point(p, scale, y_up));
        vert_ids.push(id);
    }

    let raw_counts = find_attr(prim, "faceVertexCounts")
        .and_then(|a| a.value.as_ref()?.as_array())
        .unwrap_or(&[]);
    let raw_indices = find_attr(prim, "faceVertexIndices")
        .and_then(|a| a.value.as_ref()?.as_array())
        .unwrap_or(&[]);

    let mut counts = Vec::with_capacity(raw_counts.len());
    let mut expected_indices = 0usize;
    for (fi, item) in raw_counts.iter().enumerate() {
        let c = item.as_f64().ok_or_else(|| {
            Error::new(
                Code::UsdParseError,
                err_path,
                format!(
                    "line {}, column {}: invalid faceVertexCounts[{fi}] on {}",
                    prim.line, prim.column, prim.path
                ),
            )
        })?;
        if !c.is_finite() || c < 3.0 || c.fract() != 0.0 {
            return Err(Error::new(
                Code::UsdParseError,
                err_path,
                format!(
                    "line {}, column {}: faceVertexCounts[{fi}] must be an integer >= 3 on {}",
                    prim.line, prim.column, prim.path
                ),
            ));
        }
        let cu = c as usize;
        if cu > formora_core::mesh::MAX_POLYGON_CORNERS {
            return Err(Error::new(
                Code::LimitExceeded,
                err_path,
                format!(
                    "face {fi} on {} has {cu} corners; limit is {}",
                    prim.path,
                    formora_core::mesh::MAX_POLYGON_CORNERS
                ),
            ));
        }
        expected_indices = expected_indices.checked_add(cu).ok_or_else(|| {
            Error::new(Code::LimitExceeded, err_path, "face index count overflow")
        })?;
        counts.push(cu);
    }
    if expected_indices != raw_indices.len() {
        return Err(Error::new(
            Code::UsdParseError,
            err_path,
            format!(
                "line {}, column {}: faceVertexCounts sum ({expected_indices}) does not match faceVertexIndices length ({}) on {}",
                prim.line,
                prim.column,
                raw_indices.len(),
                prim.path
            ),
        ));
    }

    let mut indices = Vec::with_capacity(raw_indices.len());
    for (ii, item) in raw_indices.iter().enumerate() {
        let idx = item.as_f64().ok_or_else(|| {
            Error::new(
                Code::UsdParseError,
                err_path,
                format!(
                    "line {}, column {}: invalid faceVertexIndices[{ii}] on {}",
                    prim.line, prim.column, prim.path
                ),
            )
        })?;
        if !idx.is_finite() || idx < 0.0 || idx.fract() != 0.0 || (idx as usize) >= vert_ids.len() {
            return Err(Error::new(
                Code::UsdParseError,
                err_path,
                format!(
                    "line {}, column {}: faceVertexIndices[{ii}] out of range on {}",
                    prim.line, prim.column, prim.path
                ),
            ));
        }
        indices.push(idx as usize);
    }

    // Optional normals attribute (`faceVarying`, `vertex`, or `uniform`).
    let normals_attr = find_attr(prim, "normals");
    let normals_interp = normals_attr
        .and_then(|a| a.metadata.get("interpolation")?.as_str())
        .unwrap_or("faceVarying");
    let normals_vals: Option<Vec<[f64; 3]>> = normals_attr
        .and_then(|a| a.value.as_ref()?.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_vec3().map(|n| convert_normal(n, y_up)))
                .collect()
        });

    // Optional UV primvars (`texCoord2f[] primvars:*`).
    let mut uv_primvars: Vec<(String, String, Vec<[f64; 2]>)> = Vec::new();
    for attr in &prim.attributes {
        if let Some(layer_name) = attr.name.strip_prefix("primvars:") {
            if attr.type_name.contains("texCoord2f") || layer_name == "st" {
                if let Some(arr) = attr.value.as_ref().and_then(UsdValue::as_array) {
                    let interp = attr
                        .metadata
                        .get("interpolation")
                        .and_then(UsdValue::as_str)
                        .unwrap_or("faceVarying");
                    let vals: Vec<[f64; 2]> = arr
                        .iter()
                        .filter_map(UsdValue::as_vec2)
                        .map(|[u, v]| [norm_f64(u), norm_f64(v)])
                        .collect();
                    if !vals.is_empty() {
                        uv_primvars.push((layer_name.to_owned(), interp.to_owned(), vals));
                    }
                }
            }
        }
    }

    // Optional GeomSubset material slots.
    let mut material_slots: Vec<Option<String>> = Vec::new();
    let mut face_slot: BTreeMap<usize, usize> = BTreeMap::new();
    for child in &prim.children {
        if child.kind != "GeomSubset" {
            continue;
        }
        let Some(target) = find_rel(child, "material:binding") else {
            continue;
        };
        let Some(mat_id) = mat_by_path.get(target) else {
            continue;
        };
        let slot_idx = material_slots.len();
        material_slots.push(Some(mat_id.clone()));
        if let Some(arr) = find_attr(child, "indices").and_then(|a| a.value.as_ref()?.as_array()) {
            for item in arr {
                if let Some(fi) = item.as_f64() {
                    if fi.is_finite() && fi >= 0.0 && fi.fract() == 0.0 {
                        let f = fi as usize;
                        if f < counts.len() {
                            face_slot.insert(f, slot_idx);
                        }
                    }
                }
            }
        }
    }

    let entity_material =
        find_rel(prim, "material:binding").and_then(|t| mat_by_path.get(t).cloned());

    let mut edges: BTreeMap<String, [String; 2]> = BTreeMap::new();
    let mut edge_set: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut polygons = BTreeMap::new();
    let mut corner_offset = 0usize;

    for (fi, &face_len) in counts.iter().enumerate() {
        let face_indices = &indices[corner_offset..corner_offset + face_len];
        let mut f_verts = Vec::with_capacity(face_len);
        for &vi in face_indices {
            f_verts.push(vert_ids[vi].clone());
        }
        for k in 0..face_len {
            let a = face_indices[k];
            let b = face_indices[(k + 1) % face_len];
            let key = if a < b { (a, b) } else { (b, a) };
            if edge_set.insert(key) {
                edges.insert(
                    format!("e{:07}", edges.len()),
                    [vert_ids[key.0].clone(), vert_ids[key.1].clone()],
                );
            }
        }

        let corner_normals = normals_vals.as_ref().and_then(|ns| match normals_interp {
            "faceVarying" if ns.len() == indices.len() => {
                Some(ns[corner_offset..corner_offset + face_len].to_vec())
            }
            "vertex" if ns.len() == vert_ids.len() => {
                Some(face_indices.iter().map(|&vi| ns[vi]).collect())
            }
            "uniform" if ns.len() == counts.len() => Some(vec![ns[fi]; face_len]),
            _ => None,
        });

        let mut uv_layers = BTreeMap::new();
        for (layer_name, interp, vals) in &uv_primvars {
            let face_uvs = match interp.as_str() {
                "faceVarying" if vals.len() == indices.len() => {
                    Some(vals[corner_offset..corner_offset + face_len].to_vec())
                }
                "vertex" if vals.len() == vert_ids.len() => {
                    Some(face_indices.iter().map(|&vi| vals[vi]).collect())
                }
                _ => None,
            };
            if let Some(uvs) = face_uvs {
                uv_layers.insert(layer_name.clone(), uvs);
            }
        }

        polygons.insert(
            format!("p{fi:07}"),
            Polygon {
                vertices: f_verts,
                uv_layers,
                corner_normals,
                corner_colors: None,
                normal: None,
                smooth: false,
                material_slot: face_slot.get(&fi).copied(),
            },
        );
        corner_offset += face_len;
    }

    let uv_layout = if !uv_primvars.is_empty() {
        let mut layers: Vec<String> = uv_primvars.iter().map(|(n, _, _)| n.clone()).collect();
        layers.sort();
        layers.dedup();
        let active = if layers.iter().any(|l| l == "st") {
            Some("st".to_owned())
        } else {
            layers.first().cloned()
        };
        Some(UvLayout { layers, active })
    } else {
        None
    };

    let asset = MeshAsset {
        vertices,
        edges,
        polygons,
        material_slots,
        uv_layout,
        ..MeshAsset::default()
    };
    Ok((asset, entity_material))
}

fn check_unsupported(
    prim: &UsdPrim,
    strict: bool,
    warnings: &mut Vec<Warning>,
    err_path: &str,
) -> Result<(), Error> {
    let mut items = Vec::new();
    collect_unsupported_for_prim(prim, &mut items);
    for item in items {
        if strict {
            return Err(Error::new(
                Code::UsdUnsupportedFeature,
                err_path,
                item.reason,
            ));
        }
        warnings.push(Warning {
            code: Code::UsdIgnored,
            message: item.reason,
            path: item.prim_path,
        });
    }
    Ok(())
}

/// Import a `.usda` or `.usdz` stage into `scene`.
pub fn import_into_scene(
    scene: &mut Scene,
    path: &Path,
    strict: bool,
) -> Result<(UsdImportResult, Vec<Warning>), Error> {
    let (format, stage) = load_stage(path, "/file")?;
    let scale = stage.meters_per_unit;
    let y_up = stage.up_axis == "Y";

    let mut used_entities: BTreeSet<String> = scene.entities.keys().cloned().collect();
    let mut used_meshes: BTreeSet<String> = scene.mesh_assets.keys().cloned().collect();
    let mut used_mats: BTreeSet<String> = scene
        .materials
        .keys()
        .chain(scene.material_graphs.keys())
        .cloned()
        .collect();

    let mut new_entities: BTreeMap<String, Entity> = BTreeMap::new();
    let mut new_meshes: BTreeMap<String, MeshHandle> = BTreeMap::new();
    let mut new_mats: BTreeMap<String, Material> = BTreeMap::new();
    let mut new_graphs: BTreeMap<String, MaterialDef> = BTreeMap::new();
    let mut mat_by_path: BTreeMap<String, String> = BTreeMap::new();
    let mut warnings: Vec<Warning> = Vec::new();
    let mut cameras = 0usize;
    let mut lights = 0usize;

    // Pass 1: collect all Material prims so forward bindings resolve cleanly.
    let mut mat_stack: Vec<&UsdPrim> = stage.prims.iter().rev().collect();
    while let Some(prim) = mat_stack.pop() {
        if prim.kind == "Material" {
            let parsed = parse_material_prim(prim, &mut used_mats);
            mat_by_path.insert(prim.path.clone(), parsed.id.clone());
            new_mats.insert(parsed.id.clone(), parsed.legacy);
            if let Some(graph) = parsed.graph {
                new_graphs.insert(parsed.id, graph);
            }
        }
        for child in prim.children.iter().rev() {
            mat_stack.push(child);
        }
    }

    // Pass 2: traverse hierarchy, unwrap Formora defaultPrim wrapper, merge content prims.
    let mut work: Vec<(&UsdPrim, Option<String>)> = Vec::new();
    for prim in stage.prims.iter().rev() {
        let is_formora_root = stage.default_prim.as_deref() == Some("Formora")
            && prim.name == "Formora"
            && prim.kind == "Xform"
            && find_attr(prim, "formora:id").is_none()
            && is_identity_matrix(prim_local_matrix(prim, "/file")?);
        if is_formora_root {
            for child in prim.children.iter().rev() {
                work.push((child, None));
            }
        } else {
            work.push((prim, None));
        }
    }

    let mut total_vertices = 0usize;
    while let Some((prim, parent_id)) = work.pop() {
        // Material scopes/definitions were handled in pass 1.
        if prim.kind == "Material" || prim.kind == "Shader" || prim.kind == "GeomSubset" {
            check_unsupported(prim, strict, &mut warnings, "/file")?;
            continue;
        }
        if prim.kind == "Scope" && prim.name == "Materials" {
            continue;
        }

        check_unsupported(prim, strict, &mut warnings, "/file")?;

        let authored_id = find_attr(prim, "formora:id")
            .and_then(|a| a.value.as_ref()?.as_str())
            .map(str::to_owned);
        let authored_name = find_attr(prim, "formora:name")
            .and_then(|a| a.value.as_ref()?.as_str())
            .map(str::to_owned);
        let base_id = authored_id
            .as_deref()
            .map(|s| sanitize_usd_id(s, "entity"))
            .unwrap_or_else(|| sanitize_usd_id(&prim.name, "entity"));
        let display_name = authored_name.unwrap_or_else(|| prim.name.clone());
        let local_mat = prim_local_matrix(prim, "/file")?;
        let transform = convert_matrix_to_transform(local_mat, scale, y_up, prim, "/file")?;

        match prim.kind.as_str() {
            "Xform" | "Scope" => {
                // Check if this Xform wraps a single Formora content prim (`Geometry`, `Camera`, `Light`).
                let mut content_child = None;
                for c in &prim.children {
                    if (matches!(c.kind.as_str(), "Mesh" | "Camera") || is_supported_light(&c.kind))
                        && matches!(c.name.as_str(), "Geometry" | "Camera" | "Light")
                        && is_identity_matrix(prim_local_matrix(c, "/file")?)
                    {
                        content_child = Some(c);
                        break;
                    }
                }

                if let Some(cc) = content_child {
                    check_unsupported(cc, strict, &mut warnings, "/file")?;
                    let entity_id = unique_id(&base_id, &mut used_entities);
                    let content = match cc.kind.as_str() {
                        "Mesh" => {
                            let (asset, mat) =
                                build_mesh_asset(cc, &mat_by_path, scale, y_up, "/file")?;
                            total_vertices = total_vertices.saturating_add(asset.vertices.len());
                            if total_vertices > MAX_VERTICES {
                                return Err(Error::new(
                                    Code::LimitExceeded,
                                    "/file",
                                    format!("total vertex count exceeds limit of {MAX_VERTICES}"),
                                ));
                            }
                            let mesh_base = find_attr(cc, "formora:meshId")
                                .and_then(|a| a.value.as_ref()?.as_str())
                                .map(|s| sanitize_usd_id(s, "mesh"))
                                .unwrap_or_else(|| sanitize_usd_id(&entity_id, "mesh"));
                            let mesh_id = unique_id(&mesh_base, &mut used_meshes);
                            new_meshes.insert(mesh_id.clone(), MeshHandle::from(asset));
                            EntityKind::Mesh {
                                geometry: Geometry::Asset { id: mesh_id },
                                material: mat,
                            }
                        }
                        "Camera" => {
                            cameras += 1;
                            parse_camera_prim(cc)
                        }
                        _ => {
                            lights += 1;
                            parse_light_prim(cc)
                        }
                    };
                    new_entities.insert(
                        entity_id.clone(),
                        Entity {
                            name: display_name,
                            parent: parent_id,
                            transform,
                            content,
                        },
                    );
                    for child in prim.children.iter().rev() {
                        if std::ptr::eq(child, cc) {
                            continue;
                        }
                        work.push((child, Some(entity_id.clone())));
                    }
                } else {
                    let entity_id = unique_id(&base_id, &mut used_entities);
                    new_entities.insert(
                        entity_id.clone(),
                        Entity {
                            name: display_name,
                            parent: parent_id,
                            transform,
                            content: EntityKind::Empty,
                        },
                    );
                    for child in prim.children.iter().rev() {
                        work.push((child, Some(entity_id.clone())));
                    }
                }
            }
            "Mesh" => {
                let entity_id = unique_id(&base_id, &mut used_entities);
                let (asset, mat) = build_mesh_asset(prim, &mat_by_path, scale, y_up, "/file")?;
                total_vertices = total_vertices.saturating_add(asset.vertices.len());
                if total_vertices > MAX_VERTICES {
                    return Err(Error::new(
                        Code::LimitExceeded,
                        "/file",
                        format!("total vertex count exceeds limit of {MAX_VERTICES}"),
                    ));
                }
                let mesh_base = find_attr(prim, "formora:meshId")
                    .and_then(|a| a.value.as_ref()?.as_str())
                    .map(|s| sanitize_usd_id(s, "mesh"))
                    .unwrap_or_else(|| sanitize_usd_id(&entity_id, "mesh"));
                let mesh_id = unique_id(&mesh_base, &mut used_meshes);
                new_meshes.insert(mesh_id.clone(), MeshHandle::from(asset));
                new_entities.insert(
                    entity_id.clone(),
                    Entity {
                        name: display_name,
                        parent: parent_id,
                        transform,
                        content: EntityKind::Mesh {
                            geometry: Geometry::Asset { id: mesh_id },
                            material: mat,
                        },
                    },
                );
                for child in prim.children.iter().rev() {
                    if child.kind != "GeomSubset" {
                        work.push((child, Some(entity_id.clone())));
                    }
                }
            }
            "Camera" => {
                cameras += 1;
                let entity_id = unique_id(&base_id, &mut used_entities);
                new_entities.insert(
                    entity_id.clone(),
                    Entity {
                        name: display_name,
                        parent: parent_id,
                        transform,
                        content: parse_camera_prim(prim),
                    },
                );
                for child in prim.children.iter().rev() {
                    work.push((child, Some(entity_id.clone())));
                }
            }
            k if is_supported_light(k) => {
                lights += 1;
                let entity_id = unique_id(&base_id, &mut used_entities);
                new_entities.insert(
                    entity_id.clone(),
                    Entity {
                        name: display_name,
                        parent: parent_id,
                        transform,
                        content: parse_light_prim(prim),
                    },
                );
                for child in prim.children.iter().rev() {
                    work.push((child, Some(entity_id.clone())));
                }
            }
            _ => {
                // Already emitted `usd.ignored` warning above when !strict.
                for child in prim.children.iter().rev() {
                    work.push((child, parent_id.clone()));
                }
            }
        }
    }

    let entity_ids: Vec<String> = new_entities.keys().cloned().collect();
    let mesh_ids: Vec<String> = new_meshes.keys().cloned().collect();
    let mat_ids: Vec<String> = new_mats.keys().cloned().collect();

    scene.materials.extend(new_mats);
    scene.material_graphs.extend(new_graphs);
    scene.mesh_assets.extend(new_meshes);
    scene.entities.extend(new_entities);

    Ok((
        UsdImportResult {
            format,
            meters_per_unit: scale,
            up_axis: stage.up_axis,
            entities: entity_ids,
            meshes: mesh_ids,
            materials: mat_ids,
            cameras,
            lights,
        },
        warnings,
    ))
}

fn parse_camera_prim(prim: &UsdPrim) -> EntityKind {
    let v_aperture = find_attr(prim, "verticalAperture")
        .and_then(|a| a.value.as_ref()?.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(24.0);
    let focal = find_attr(prim, "focalLength")
        .and_then(|a| a.value.as_ref()?.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(50.0);
    let fov = (2.0 * libm::atan(v_aperture / (2.0 * focal)))
        .to_degrees()
        .clamp(1.0, 179.0);
    let (near, far) = find_attr(prim, "clippingRange")
        .and_then(|a| a.value.as_ref()?.as_vec2())
        .filter(|[n, f]| n.is_finite() && f.is_finite() && *n > 0.0 && *f > *n)
        .map(|[n, f]| (n, f))
        .unwrap_or((0.1, 1000.0));
    EntityKind::Camera {
        vertical_fov_degrees: fov,
        near,
        far,
    }
}

fn parse_light_prim(prim: &UsdPrim) -> EntityKind {
    let color = find_attr(prim, "inputs:color")
        .or_else(|| find_attr(prim, "color"))
        .and_then(|a| a.value.as_ref()?.as_vec3())
        .filter(|c| c.iter().all(|v| v.is_finite()))
        .map(|c| c.map(|v| v.clamp(0.0, 1.0)))
        .unwrap_or([1.0, 1.0, 1.0]);
    let intensity = find_attr(prim, "inputs:intensity")
        .or_else(|| find_attr(prim, "intensity"))
        .and_then(|a| a.value.as_ref()?.as_f64())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(1.0);
    EntityKind::Light { color, intensity }
}
