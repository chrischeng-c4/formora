//! Pure safe Rust binary FBX 7.4 / 7.5 reader and FBX 7.4 writer.
//! See `docs/fbx-alembic.md`.
use crate::anim_bridge::{decompose_mat4, import_skins_morphs_anims, sample_scalar_channel};
use crate::{
    IoAnimChannel, IoAnimInterp, IoAnimPath, IoAnimation, IoMaterial, IoMesh, IoNode, IoScene,
    IoSkin, MAX_FILE_BYTES, MAX_NODE_DEPTH, ensure_writable, norm_f64, normalize_vec3,
    read_file_bounded, sanitize_id, unique_id, write_bytes,
};
use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use formora_core::anim::{Action, PropertyTarget, parse_target};
use formora_core::error::{Code, Error, quoted};
use formora_core::geom_cache::{MAX_CACHE_FRAMES, MAX_CACHE_VERTICES};
use formora_core::mesh::topology::{AssetRest, Domain, Mesh, Value as Attr};
use formora_core::mesh::{MeshHandle, UvLayout};
use formora_core::motion::Rig;
use formora_core::operation::{
    EditContext, ExternalContext, Operation, RegistrationError, Registry, Result as OpResult,
    Warning,
};
use formora_core::scene::{Entity, EntityKind, Geometry, Material, Scene, Transform};
use formora_core::transforms::TransformRotation;
use glam::{DMat3, DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::Path;

const FBX_MAGIC: &[u8; 23] = b"Kaydara FBX Binary  \x00\x1a\x00";
const FBX_FOOTER: [u8; 16] = [
    0xfa, 0xbc, 0xab, 0x09, 0xd0, 0xc8, 0xd4, 0x66, 0xb1, 0x76, 0xfb, 0x83, 0x1c, 0xf7, 0x26, 0x7e,
];
/// FBX `KTime` ticks per second.
pub const KTIME_PER_SECOND: f64 = 46_186_158_000.0;
const MAX_NODES: usize = 2_000_000;
const MAX_ARRAY_BYTES: usize = 256 * 1024 * 1024;
const MAX_ARRAY_ELEMENTS: usize = 32_000_000;

fn parse_err(path: &str, msg: impl Into<String>) -> Error {
    Error::new(Code::FbxParseError, path, msg)
}

fn unsup_err(path: &str, msg: impl Into<String>) -> Error {
    Error::new(Code::FbxUnsupportedFormat, path, msg)
        .hint("export as binary FBX 7.4 or 7.5 (ASCII and 6.x are not supported)")
}

fn limit_err(path: &str, msg: impl Into<String>) -> Error {
    Error::new(Code::LimitExceeded, path, msg)
}

fn ignored_warn(target: &str, msg: impl Into<String>) -> Warning {
    Warning {
        code: Code::FbxIgnored,
        path: String::new(),
        message: format!("{target}: {}", msg.into()),
    }
}

// ---- Low-level binary FBX AST ----

#[derive(Debug, Clone)]
enum Prop {
    I16(i16),
    Bool(bool),
    I32(i32),
    F32(f32),
    F64(f64),
    I64(i64),
    Str(String),
    Raw,
    F32Arr(Vec<f32>),
    F64Arr(Vec<f64>),
    I64Arr(Vec<i64>),
    I32Arr(Vec<i32>),
    BoolArr,
}

impl Prop {
    fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::I16(v) => Some(i64::from(v)),
            Self::I32(v) => Some(i64::from(v)),
            Self::I64(v) => Some(v),
            Self::Bool(b) => Some(i64::from(b)),
            _ => None,
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::F32(v) => Some(f64::from(v)),
            Self::F64(v) => Some(v),
            Self::I16(v) => Some(f64::from(v)),
            Self::I32(v) => Some(f64::from(v)),
            Self::I64(v) => Some(v as f64),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_f64_vec(&self) -> Option<Vec<f64>> {
        match self {
            Self::F64Arr(v) => Some(v.clone()),
            Self::F32Arr(v) => Some(v.iter().map(|&x| f64::from(x)).collect()),
            _ => None,
        }
    }

    fn as_i32_vec(&self) -> Option<Vec<i32>> {
        match self {
            Self::I32Arr(v) => Some(v.clone()),
            Self::I64Arr(v) => Some(v.iter().map(|&x| x as i32).collect()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct Node {
    name: String,
    props: Vec<Prop>,
    children: Vec<Node>,
}

impl Node {
    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.children.iter().filter(move |c| c.name == name)
    }
}

fn read_u8(buf: &[u8], pos: &mut usize) -> OpResult<u8> {
    let b = *buf
        .get(*pos)
        .ok_or_else(|| parse_err("/file", "unexpected end of FBX file"))?;
    *pos += 1;
    Ok(b)
}

fn read_u32(buf: &[u8], pos: &mut usize) -> OpResult<u32> {
    let s = buf
        .get(*pos..pos.checked_add(4).unwrap_or(usize::MAX))
        .ok_or_else(|| parse_err("/file", "truncated u32 in FBX file"))?;
    let a: [u8; 4] = s
        .try_into()
        .map_err(|_| parse_err("/file", "truncated u32"))?;
    *pos += 4;
    Ok(u32::from_le_bytes(a))
}

fn read_u64(buf: &[u8], pos: &mut usize) -> OpResult<u64> {
    let s = buf
        .get(*pos..pos.checked_add(8).unwrap_or(usize::MAX))
        .ok_or_else(|| parse_err("/file", "truncated u64 in FBX file"))?;
    let a: [u8; 8] = s
        .try_into()
        .map_err(|_| parse_err("/file", "truncated u64"))?;
    *pos += 8;
    Ok(u64::from_le_bytes(a))
}

fn read_i16(buf: &[u8], pos: &mut usize) -> OpResult<i16> {
    let s = buf
        .get(*pos..pos.checked_add(2).unwrap_or(usize::MAX))
        .ok_or_else(|| parse_err("/file", "truncated i16 in FBX file"))?;
    let a: [u8; 2] = s
        .try_into()
        .map_err(|_| parse_err("/file", "truncated i16"))?;
    *pos += 2;
    Ok(i16::from_le_bytes(a))
}

fn read_i32(buf: &[u8], pos: &mut usize) -> OpResult<i32> {
    Ok(read_u32(buf, pos)? as i32)
}

fn read_i64(buf: &[u8], pos: &mut usize) -> OpResult<i64> {
    Ok(read_u64(buf, pos)? as i64)
}

fn read_f32(buf: &[u8], pos: &mut usize) -> OpResult<f32> {
    Ok(f32::from_bits(read_u32(buf, pos)?))
}

fn read_f64(buf: &[u8], pos: &mut usize) -> OpResult<f64> {
    Ok(f64::from_bits(read_u64(buf, pos)?))
}

fn read_array_bytes(buf: &[u8], pos: &mut usize, elem_size: usize) -> OpResult<(usize, Vec<u8>)> {
    let array_len = read_u32(buf, pos)? as usize;
    let encoding = read_u32(buf, pos)?;
    let comp_len = read_u32(buf, pos)? as usize;

    if array_len > MAX_ARRAY_ELEMENTS {
        return Err(limit_err(
            "/file",
            format!("FBX array length {array_len} exceeds limit {MAX_ARRAY_ELEMENTS}"),
        ));
    }
    let expected_bytes = array_len
        .checked_mul(elem_size)
        .ok_or_else(|| parse_err("/file", "FBX array byte size overflow"))?;
    if expected_bytes > MAX_ARRAY_BYTES {
        return Err(limit_err(
            "/file",
            format!("FBX array byte size {expected_bytes} exceeds limit {MAX_ARRAY_BYTES}"),
        ));
    }
    let end = pos
        .checked_add(comp_len)
        .ok_or_else(|| parse_err("/file", "FBX array offset overflow"))?;
    let raw = buf
        .get(*pos..end)
        .ok_or_else(|| parse_err("/file", "truncated FBX array payload"))?;
    *pos = end;

    match encoding {
        0 => {
            if raw.len() != expected_bytes {
                return Err(parse_err(
                    "/file",
                    format!(
                        "raw FBX array has {} bytes, expected {expected_bytes}",
                        raw.len()
                    ),
                ));
            }
            Ok((array_len, raw.to_vec()))
        }
        1 => {
            let mut decoded = Vec::new();
            let cap = expected_bytes.min(raw.len().saturating_mul(16).max(64));
            decoded.reserve_exact(0);
            let _ = cap;
            let mut decoder = ZlibDecoder::new(raw).take((expected_bytes as u64).saturating_add(1));
            decoder
                .read_to_end(&mut decoded)
                .map_err(|e| parse_err("/file", format!("invalid zlib FBX array: {e}")))?;
            if decoded.len() != expected_bytes {
                return Err(parse_err(
                    "/file",
                    format!(
                        "decompressed FBX array has {} bytes, expected {expected_bytes}",
                        decoded.len()
                    ),
                ));
            }
            Ok((array_len, decoded))
        }
        other => Err(parse_err(
            "/file",
            format!("unknown FBX array encoding {other}"),
        )),
    }
}

fn read_prop(buf: &[u8], pos: &mut usize) -> OpResult<Prop> {
    let tc = read_u8(buf, pos)?;
    match tc {
        b'Y' => Ok(Prop::I16(read_i16(buf, pos)?)),
        b'C' => Ok(Prop::Bool(read_u8(buf, pos)? != 0)),
        b'I' => Ok(Prop::I32(read_i32(buf, pos)?)),
        b'F' => Ok(Prop::F32(read_f32(buf, pos)?)),
        b'D' => Ok(Prop::F64(read_f64(buf, pos)?)),
        b'L' => Ok(Prop::I64(read_i64(buf, pos)?)),
        b'S' => {
            let len = read_u32(buf, pos)? as usize;
            let end = pos
                .checked_add(len)
                .ok_or_else(|| parse_err("/file", "FBX string length overflow"))?;
            let slice = buf
                .get(*pos..end)
                .ok_or_else(|| parse_err("/file", "truncated FBX string"))?;
            *pos = end;
            Ok(Prop::Str(String::from_utf8_lossy(slice).into_owned()))
        }
        b'R' => {
            let len = read_u32(buf, pos)? as usize;
            let end = pos
                .checked_add(len)
                .ok_or_else(|| parse_err("/file", "FBX raw length overflow"))?;
            let slice = buf
                .get(*pos..end)
                .ok_or_else(|| parse_err("/file", "truncated FBX raw bytes"))?;
            let _ = slice;
            *pos = end;
            Ok(Prop::Raw)
        }
        b'f' => {
            let (n, bytes) = read_array_bytes(buf, pos, 4)?;
            let mut out = Vec::with_capacity(n);
            for chunk in bytes.chunks_exact(4) {
                let a: [u8; 4] = chunk
                    .try_into()
                    .map_err(|_| parse_err("/file", "f32 chunk"))?;
                out.push(f32::from_le_bytes(a));
            }
            Ok(Prop::F32Arr(out))
        }
        b'd' => {
            let (n, bytes) = read_array_bytes(buf, pos, 8)?;
            let mut out = Vec::with_capacity(n);
            for chunk in bytes.chunks_exact(8) {
                let a: [u8; 8] = chunk
                    .try_into()
                    .map_err(|_| parse_err("/file", "f64 chunk"))?;
                out.push(f64::from_le_bytes(a));
            }
            Ok(Prop::F64Arr(out))
        }
        b'l' => {
            let (n, bytes) = read_array_bytes(buf, pos, 8)?;
            let mut out = Vec::with_capacity(n);
            for chunk in bytes.chunks_exact(8) {
                let a: [u8; 8] = chunk
                    .try_into()
                    .map_err(|_| parse_err("/file", "i64 chunk"))?;
                out.push(i64::from_le_bytes(a));
            }
            Ok(Prop::I64Arr(out))
        }
        b'i' => {
            let (n, bytes) = read_array_bytes(buf, pos, 4)?;
            let mut out = Vec::with_capacity(n);
            for chunk in bytes.chunks_exact(4) {
                let a: [u8; 4] = chunk
                    .try_into()
                    .map_err(|_| parse_err("/file", "i32 chunk"))?;
                out.push(i32::from_le_bytes(a));
            }
            Ok(Prop::I32Arr(out))
        }
        b'b' => {
            let (_n, _bytes) = read_array_bytes(buf, pos, 1)?;
            Ok(Prop::BoolArr)
        }
        other => Err(parse_err(
            "/file",
            format!("unknown FBX property type byte 0x{other:02x}"),
        )),
    }
}

fn looks_like_ascii_fbx(bytes: &[u8]) -> bool {
    let prefix = &bytes[..bytes.len().min(2048)];
    if prefix.is_empty() {
        return false;
    }
    let text = String::from_utf8_lossy(prefix);
    let trimmed = text.trim_start();
    trimmed.starts_with(';')
        || trimmed.starts_with("FBXHeaderExtension")
        || trimmed.starts_with("FBXVersion")
        || (text.contains("FBXHeaderExtension:") && prefix.iter().all(|&b| b.is_ascii()))
}

fn parse_node_list(
    buf: &[u8],
    pos: &mut usize,
    limit_end: usize,
    is_64bit: bool,
    depth: usize,
    node_count: &mut usize,
) -> OpResult<Vec<Node>> {
    if depth > MAX_NODE_DEPTH {
        return Err(parse_err("/file", "FBX node nesting exceeds limit"));
    }
    let hdr_size = if is_64bit { 25usize } else { 13usize };
    let mut nodes = Vec::new();
    while *pos < limit_end {
        if *pos + hdr_size > limit_end {
            return Err(parse_err("/file", "truncated FBX node header"));
        }
        let (end_offset, num_props, prop_list_len, name_len) = if is_64bit {
            let eo = usize::try_from(read_u64(buf, pos)?)
                .map_err(|_| parse_err("/file", "FBX end_offset overflow"))?;
            let np = usize::try_from(read_u64(buf, pos)?)
                .map_err(|_| parse_err("/file", "FBX num_props overflow"))?;
            let pl = usize::try_from(read_u64(buf, pos)?)
                .map_err(|_| parse_err("/file", "FBX prop_list_len overflow"))?;
            let nl = read_u8(buf, pos)? as usize;
            (eo, np, pl, nl)
        } else {
            let eo = read_u32(buf, pos)? as usize;
            let np = read_u32(buf, pos)? as usize;
            let pl = read_u32(buf, pos)? as usize;
            let nl = read_u8(buf, pos)? as usize;
            (eo, np, pl, nl)
        };
        // Null sentinel ends this child list.
        if end_offset == 0 && num_props == 0 && prop_list_len == 0 && name_len == 0 {
            return Ok(nodes);
        }
        *node_count += 1;
        if *node_count > MAX_NODES {
            return Err(limit_err("/file", "FBX file exceeds maximum node count"));
        }
        if end_offset > limit_end || end_offset < *pos {
            return Err(parse_err("/file", "invalid FBX node end_offset"));
        }
        let name_end = pos
            .checked_add(name_len)
            .ok_or_else(|| parse_err("/file", "FBX node name length overflow"))?;
        if name_end > end_offset {
            return Err(parse_err("/file", "FBX node name exceeds node bounds"));
        }
        let name = String::from_utf8_lossy(&buf[*pos..name_end]).into_owned();
        *pos = name_end;

        let props_end = pos
            .checked_add(prop_list_len)
            .ok_or_else(|| parse_err("/file", "FBX prop_list_len overflow"))?;
        if props_end > end_offset {
            return Err(parse_err("/file", "FBX properties exceed node bounds"));
        }
        // Guard pre-allocation against forged num_props.
        let mut props = Vec::with_capacity(num_props.min(prop_list_len).min(1024));
        for _ in 0..num_props {
            if *pos >= props_end {
                return Err(parse_err("/file", "truncated FBX property list"));
            }
            props.push(read_prop(buf, pos)?);
        }
        *pos = props_end;

        let children = if *pos < end_offset {
            parse_node_list(buf, pos, end_offset, is_64bit, depth + 1, node_count)?
        } else {
            Vec::new()
        };
        *pos = end_offset;
        nodes.push(Node {
            name,
            props,
            children,
        });
    }
    Ok(nodes)
}

fn parse_fbx_document(bytes: &[u8]) -> OpResult<(u32, Vec<Node>)> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(limit_err(
            "/file",
            format!("FBX file exceeds {MAX_FILE_BYTES} bytes"),
        ));
    }
    if bytes.len() < 27 {
        if looks_like_ascii_fbx(bytes) {
            return Err(unsup_err("/file", "ASCII FBX is not supported"));
        }
        return Err(parse_err("/file", "FBX file is truncated (< 27 bytes)"));
    }
    if &bytes[..23] != FBX_MAGIC {
        if looks_like_ascii_fbx(bytes) {
            return Err(unsup_err("/file", "ASCII FBX is not supported"));
        }
        return Err(unsup_err("/file", "not a binary FBX 7.4/7.5 file"));
    }
    let mut pos = 23usize;
    let version = read_u32(bytes, &mut pos)?;
    if !(7000..8000).contains(&version) {
        return Err(unsup_err(
            "/file",
            format!("FBX binary version {version} is not supported (requires 7.4/7.5)"),
        ));
    }
    let is_64bit = version >= 7500;
    let mut node_count = 0usize;
    let nodes = parse_node_list(bytes, &mut pos, bytes.len(), is_64bit, 0, &mut node_count)?;
    Ok((version, nodes))
}

// ---- Properties70 helpers ----

#[derive(Debug, Clone, Default)]
struct PropMap(BTreeMap<String, Vec<Prop>>);

impl PropMap {
    fn from_node(node: &Node) -> Self {
        let mut map = BTreeMap::new();
        if let Some(p70) = node.child("Properties70") {
            for p in p70.children_named("P") {
                if let Some(key) = p.props.first().and_then(Prop::as_str) {
                    let vals = if p.props.len() > 4 {
                        p.props[4..].to_vec()
                    } else {
                        Vec::new()
                    };
                    map.insert(key.to_owned(), vals);
                }
            }
        }
        Self(map)
    }

    fn get_f64(&self, key: &str, default: f64) -> f64 {
        self.0
            .get(key)
            .and_then(|v| v.first())
            .and_then(Prop::as_f64)
            .filter(|x| x.is_finite())
            .unwrap_or(default)
    }

    fn get_i32(&self, key: &str, default: i32) -> i32 {
        self.0
            .get(key)
            .and_then(|v| v.first())
            .and_then(Prop::as_i64)
            .map(|x| x as i32)
            .unwrap_or(default)
    }

    fn get_vec3(&self, key: &str, default: [f64; 3]) -> [f64; 3] {
        let Some(vals) = self.0.get(key) else {
            return default;
        };
        if vals.len() < 3 {
            return default;
        }
        let x = vals[0].as_f64().unwrap_or(default[0]);
        let y = vals[1].as_f64().unwrap_or(default[1]);
        let z = vals[2].as_f64().unwrap_or(default[2]);
        if x.is_finite() && y.is_finite() && z.is_finite() {
            [x, y, z]
        } else {
            default
        }
    }
}

fn clean_fbx_name(raw: &str) -> String {
    let head = raw.split("\x00\x01").next().unwrap_or(raw);
    head.split("::").next().unwrap_or(head).to_owned()
}

// ---- Math helpers (deterministic via libm) ----

/// FBX default Euler XYZ (`R = Rz(rz) * Ry(ry) * Rx(rx)`) from degrees, deterministic via `libm`.
fn fbx_euler_deg_to_mat3(deg: [f64; 3]) -> DMat3 {
    let (sx, cx) = libm::sincos(deg[0].to_radians());
    let (sy, cy) = libm::sincos(deg[1].to_radians());
    let (sz, cz) = libm::sincos(deg[2].to_radians());
    let mx = DMat3::from_cols(
        DVec3::new(1.0, 0.0, 0.0),
        DVec3::new(0.0, cx, sx),
        DVec3::new(0.0, -sx, cx),
    );
    let my = DMat3::from_cols(
        DVec3::new(cy, 0.0, -sy),
        DVec3::new(0.0, 1.0, 0.0),
        DVec3::new(sy, 0.0, cy),
    );
    let mz = DMat3::from_cols(
        DVec3::new(cz, sz, 0.0),
        DVec3::new(-sz, cz, 0.0),
        DVec3::new(0.0, 0.0, 1.0),
    );
    mz * my * mx
}

/// Exact deterministic extraction of extrinsic XYZ Euler degrees (`R = Rz * Ry * Rx`) from unit quat.
fn quat_to_fbx_euler_deg(q: DQuat) -> [f64; 3] {
    let q = if q.is_finite() && q.length_squared() > 1e-12 {
        q.normalize()
    } else {
        DQuat::IDENTITY
    };
    let m = DMat3::from_quat(q);
    // For R = Rz(z) * Ry(y) * Rx(x):
    // m.x_axis.z = -sin(y)
    let sin_y = (-m.x_axis.z).clamp(-1.0, 1.0);
    let ry = libm::asin(sin_y);
    let (rx, rz) = if libm::fabs(m.x_axis.z) < 0.999999 {
        (
            libm::atan2(m.y_axis.z, m.z_axis.z),
            libm::atan2(m.x_axis.y, m.x_axis.x),
        )
    } else {
        (libm::atan2(-m.z_axis.y, m.y_axis.y), 0.0)
    };
    [
        norm_f64(rx.to_degrees()),
        norm_f64(ry.to_degrees()),
        norm_f64(rz.to_degrees()),
    ]
}

fn mat4_from_slice(vals: &[f64]) -> Option<DMat4> {
    if vals.len() < 16 {
        return None;
    }
    let mut arr = [0.0_f64; 16];
    for (dst, &src) in arr.iter_mut().zip(vals.iter()) {
        if !src.is_finite() {
            return None;
        }
        *dst = src;
    }
    Some(DMat4::from_cols_array(&arr))
}

fn build_axis_matrix(props: &PropMap) -> DMat3 {
    let up_axis = props.get_i32("UpAxis", 1);
    let up_sign = if props.get_i32("UpAxisSign", 1) >= 0 {
        1.0
    } else {
        -1.0
    };
    let front_axis = props.get_i32("FrontAxis", 2);
    let front_sign = if props.get_i32("FrontAxisSign", 1) >= 0 {
        1.0
    } else {
        -1.0
    };
    let coord_axis = props.get_i32("CoordAxis", 0);
    let coord_sign = if props.get_i32("CoordAxisSign", 1) >= 0 {
        1.0
    } else {
        -1.0
    };

    let mut cols = [DVec3::ZERO; 3];
    let assign = |cols: &mut [DVec3; 3], axis: i32, sign: f64, target: DVec3| {
        if (0..3).contains(&axis) {
            cols[axis as usize] = target * sign;
        }
    };
    // Formora right-handed Z-up: coord -> +X, up -> +Z, front -> -Y.
    assign(&mut cols, coord_axis, coord_sign, DVec3::X);
    assign(&mut cols, up_axis, up_sign, DVec3::Z);
    assign(&mut cols, front_axis, front_sign, -DVec3::Y);

    let m = DMat3::from_cols(cols[0], cols[1], cols[2]);
    let det = m.determinant();
    if det.is_finite() && (det - 1.0).abs() < 1e-3 {
        m
    } else if det.is_finite() && (det + 1.0).abs() < 1e-3 {
        // Flip front sign to stay right-handed if producer emitted left-handed metadata.
        DMat3::from_cols(cols[0], -cols[1], cols[2])
    } else {
        // Fallback: standard Y-up -> Z-up.
        DMat3::from_cols(DVec3::X, DVec3::Z, -DVec3::Y)
    }
}

fn transform_mat4_basis(m: DMat4, basis: DMat3, scale: f64) -> DMat4 {
    let c4 = DMat4::from_mat3(basis);
    let mut out = c4 * m * c4.transpose();
    out.w_axis.x *= scale;
    out.w_axis.y *= scale;
    out.w_axis.z *= scale;
    out
}

fn transform_vec3_basis(v: [f64; 3], basis: DMat3, scale: f64) -> [f64; 3] {
    let r = basis * DVec3::from_array(v) * scale;
    [norm_f64(r.x), norm_f64(r.y), norm_f64(r.z)]
}

fn transform_dir_basis(v: [f64; 3], basis: DMat3) -> [f64; 3] {
    let r = basis * DVec3::from_array(v);
    normalize_vec3([r.x, r.y, r.z])
}

fn transform_scale_basis(s: [f64; 3], basis: DMat3) -> [f64; 3] {
    // Map positive scale magnitudes along the orthogonal basis columns.
    let col_mag = |row: usize| -> f64 {
        let mut val = 0.0;
        for (c, &sc) in s.iter().enumerate() {
            val += basis.col(c)[row].abs() * sc;
        }
        norm_f64(val)
    };
    [col_mag(0), col_mag(1), col_mag(2)]
}

fn model_local_matrix(props: &PropMap) -> DMat4 {
    let t = DVec3::from_array(props.get_vec3("Lcl Translation", [0.0, 0.0, 0.0]));
    let r_off = DVec3::from_array(props.get_vec3("RotationOffset", [0.0, 0.0, 0.0]));
    let r_piv = DVec3::from_array(props.get_vec3("RotationPivot", [0.0, 0.0, 0.0]));
    let r_pre = fbx_euler_deg_to_mat3(props.get_vec3("PreRotation", [0.0, 0.0, 0.0]));
    let r = fbx_euler_deg_to_mat3(props.get_vec3("Lcl Rotation", [0.0, 0.0, 0.0]));
    let r_post = fbx_euler_deg_to_mat3(props.get_vec3("PostRotation", [0.0, 0.0, 0.0]));
    let s_off = DVec3::from_array(props.get_vec3("ScalingOffset", [0.0, 0.0, 0.0]));
    let s_piv = DVec3::from_array(props.get_vec3("ScalingPivot", [0.0, 0.0, 0.0]));
    let s = DVec3::from_array(props.get_vec3("Lcl Scaling", [1.0, 1.0, 1.0]));

    DMat4::from_translation(t)
        * DMat4::from_translation(r_off)
        * DMat4::from_translation(r_piv)
        * DMat4::from_mat3(r_pre)
        * DMat4::from_mat3(r)
        * DMat4::from_mat3(r_post.transpose())
        * DMat4::from_translation(-r_piv)
        * DMat4::from_translation(s_off)
        * DMat4::from_translation(s_piv)
        * DMat4::from_scale(s)
        * DMat4::from_translation(-s_piv)
}

// ---- Animation curve sampling ----

struct FbxCurve {
    times: Vec<f64>,
    values: Vec<f64>,
}

impl FbxCurve {
    fn sample(&self, t: f64) -> f64 {
        if self.times.is_empty() {
            return 0.0;
        }
        if self.times.len() == 1 || t <= self.times[0] {
            return self.values[0];
        }
        let last = self.times.len() - 1;
        if t >= self.times[last] {
            return self.values[last];
        }
        let ri = self.times.partition_point(|&kt| kt <= t);
        if ri == 0 {
            return self.values[0];
        }
        if ri >= self.times.len() {
            return self.values[last];
        }
        let t0 = self.times[ri - 1];
        let t1 = self.times[ri];
        let dt = t1 - t0;
        if !dt.is_finite() || dt <= 1e-12 {
            return self.values[ri - 1];
        }
        let u = (t - t0) / dt;
        let v0 = self.values[ri - 1];
        let v1 = self.values[ri];
        let blended = v0 * (1.0 - u) + v1 * u;
        if blended.is_finite() { blended } else { v0 }
    }
}

struct FbxCurveNode {
    default_xyz: [f64; 3],
    curves: [Option<i64>; 3],
}

// ---- Layer element decoding ----

fn decode_layer_normals(geom: &Node, faces: &[Vec<u32>]) -> Option<Vec<Vec<[f64; 3]>>> {
    let elem = geom.child("LayerElementNormal")?;
    let mapping = elem
        .child("MappingInformationType")
        .and_then(|n| n.props.first())
        .and_then(Prop::as_str)?;
    let reference = elem
        .child("ReferenceInformationType")
        .and_then(|n| n.props.first())
        .and_then(Prop::as_str)
        .unwrap_or("Direct");
    let raw = elem
        .child("Normals")
        .and_then(|n| n.props.first())
        .and_then(Prop::as_f64_vec)?;
    if raw.len() < 3 || raw.len() % 3 != 0 {
        return None;
    }
    let vecs: Vec<[f64; 3]> = raw.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
    let idx_opt = if reference == "IndexToDirect" {
        elem.child("NormalsIndex")
            .and_then(|n| n.props.first())
            .and_then(Prop::as_i32_vec)
    } else {
        None
    };

    let fetch = |pos: usize| -> [f64; 3] {
        let i = if let Some(ref idx) = idx_opt {
            match idx.get(pos).copied() {
                Some(k) if k >= 0 => k as usize,
                _ => return [0.0, 0.0, 1.0],
            }
        } else {
            pos
        };
        vecs.get(i).copied().unwrap_or([0.0, 0.0, 1.0])
    };

    let mut out = Vec::with_capacity(faces.len());
    let mut corner_cursor = 0usize;
    for (fi, face) in faces.iter().enumerate() {
        let mut fn_list = Vec::with_capacity(face.len());
        for &vi in face {
            let n = match mapping {
                "ByPolygonVertex" => fetch(corner_cursor),
                "ByVertice" | "ByControlPoint" => fetch(vi as usize),
                "ByPolygon" => fetch(fi),
                "AllSame" => fetch(0),
                _ => [0.0, 0.0, 1.0],
            };
            fn_list.push(n);
            corner_cursor += 1;
        }
        out.push(fn_list);
    }
    Some(out)
}

fn decode_layer_uvs(geom: &Node, faces: &[Vec<u32>]) -> Option<Vec<Vec<[f64; 2]>>> {
    let elem = geom.child("LayerElementUV")?;
    let mapping = elem
        .child("MappingInformationType")
        .and_then(|n| n.props.first())
        .and_then(Prop::as_str)?;
    let reference = elem
        .child("ReferenceInformationType")
        .and_then(|n| n.props.first())
        .and_then(Prop::as_str)
        .unwrap_or("Direct");
    let raw = elem
        .child("UV")
        .and_then(|n| n.props.first())
        .and_then(Prop::as_f64_vec)?;
    if raw.len() < 2 || raw.len() % 2 != 0 {
        return None;
    }
    let vecs: Vec<[f64; 2]> = raw.chunks_exact(2).map(|c| [c[0], c[1]]).collect();
    let idx_opt = if reference == "IndexToDirect" {
        elem.child("UVIndex")
            .and_then(|n| n.props.first())
            .and_then(Prop::as_i32_vec)
    } else {
        None
    };

    let fetch = |pos: usize| -> [f64; 2] {
        let i = if let Some(ref idx) = idx_opt {
            match idx.get(pos).copied() {
                Some(k) if k >= 0 => k as usize,
                _ => return [0.0, 0.0],
            }
        } else {
            pos
        };
        vecs.get(i).copied().unwrap_or([0.0, 0.0])
    };

    let mut out = Vec::with_capacity(faces.len());
    let mut corner_cursor = 0usize;
    for (fi, face) in faces.iter().enumerate() {
        let mut fuv_list = Vec::with_capacity(face.len());
        for &vi in face {
            let uv = match mapping {
                "ByPolygonVertex" => fetch(corner_cursor),
                "ByVertice" | "ByControlPoint" => fetch(vi as usize),
                "ByPolygon" => fetch(fi),
                "AllSame" => fetch(0),
                _ => [0.0, 0.0],
            };
            fuv_list.push(uv);
            corner_cursor += 1;
        }
        out.push(fuv_list);
    }
    Some(out)
}

// ---- FBX -> IoScene conversion ----

struct FbxParsedScene {
    io: IoScene,
    warnings: Vec<Warning>,
}

fn fbx_bytes_to_io_scene(bytes: &[u8]) -> OpResult<FbxParsedScene> {
    let (_version, root_nodes) = parse_fbx_document(bytes)?;
    let mut warnings = Vec::new();
    let mut io = IoScene::default();

    let global_props = root_nodes
        .iter()
        .find(|n| n.name == "GlobalSettings")
        .map(PropMap::from_node)
        .unwrap_or_default();
    let unit_scale = global_props.get_f64("UnitScaleFactor", 1.0);
    if !unit_scale.is_finite() || unit_scale <= 0.0 {
        return Err(parse_err(
            "/file",
            format!("invalid FBX UnitScaleFactor {unit_scale}"),
        ));
    }
    let meters_per_unit = unit_scale / 100.0;
    let basis = build_axis_matrix(&global_props);

    let Some(objects_node) = root_nodes.iter().find(|n| n.name == "Objects") else {
        return Err(parse_err("/file", "FBX file is missing Objects node"));
    };

    // Index connections.
    let mut oo_children: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut oo_parents: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut op_links: BTreeMap<i64, Vec<(i64, String)>> = BTreeMap::new(); // src -> [(dst, prop)]
    if let Some(conns) = root_nodes.iter().find(|n| n.name == "Connections") {
        for c in conns.children_named("C") {
            let kind = c.props.first().and_then(Prop::as_str).unwrap_or("");
            let (Some(src), Some(dst)) = (
                c.props.get(1).and_then(Prop::as_i64),
                c.props.get(2).and_then(Prop::as_i64),
            ) else {
                continue;
            };
            match kind {
                "OO" => {
                    oo_children.entry(dst).or_default().push(src);
                    oo_parents.entry(src).or_default().push(dst);
                }
                "OP" => {
                    if let Some(prop_name) = c.props.get(3).and_then(Prop::as_str) {
                        op_links
                            .entry(src)
                            .or_default()
                            .push((dst, prop_name.to_owned()));
                    }
                }
                _ => {}
            }
        }
    }

    // Collect objects by FBX ID.
    let mut geom_nodes: BTreeMap<i64, (&Node, String)> = BTreeMap::new();
    let mut model_nodes: BTreeMap<i64, (&Node, String, String)> = BTreeMap::new();
    let mut mat_nodes: BTreeMap<i64, (&Node, String)> = BTreeMap::new();
    let mut skin_deformers: BTreeMap<i64, String> = BTreeMap::new();
    let mut cluster_deformers: BTreeMap<i64, &Node> = BTreeMap::new();
    let mut anim_stacks: BTreeMap<i64, String> = BTreeMap::new();
    let mut anim_layers: BTreeSet<i64> = BTreeSet::new();
    let mut anim_curve_nodes: BTreeMap<i64, FbxCurveNode> = BTreeMap::new();
    let mut anim_curves: BTreeMap<i64, FbxCurve> = BTreeMap::new();

    for obj in &objects_node.children {
        let Some(id) = obj.props.first().and_then(Prop::as_i64) else {
            continue;
        };
        let name = obj
            .props
            .get(1)
            .and_then(Prop::as_str)
            .map(clean_fbx_name)
            .unwrap_or_default();
        let subtype = obj
            .props
            .get(2)
            .and_then(Prop::as_str)
            .unwrap_or("")
            .to_owned();

        match obj.name.as_str() {
            "Geometry" => {
                if subtype == "Mesh" || subtype.is_empty() {
                    geom_nodes.insert(id, (obj, name));
                } else {
                    warnings.push(ignored_warn(
                        &name,
                        format!("unsupported FBX geometry type {subtype}"),
                    ));
                }
            }
            "Model" => {
                model_nodes.insert(id, (obj, name, subtype));
            }
            "Material" => {
                mat_nodes.insert(id, (obj, name));
            }
            "Deformer" => match subtype.as_str() {
                "Skin" => {
                    skin_deformers.insert(id, name);
                }
                "Cluster" => {
                    cluster_deformers.insert(id, obj);
                }
                other => {
                    warnings.push(ignored_warn(
                        &name,
                        format!("unsupported FBX deformer type {other}"),
                    ));
                }
            },
            "AnimationStack" => {
                anim_stacks.insert(id, name);
            }
            "AnimationLayer" => {
                anim_layers.insert(id);
            }
            "AnimationCurveNode" => {
                let props = PropMap::from_node(obj);
                let default_xyz = [
                    props.get_f64("d|X", 0.0),
                    props.get_f64("d|Y", 0.0),
                    props.get_f64("d|Z", 0.0),
                ];
                anim_curve_nodes.insert(
                    id,
                    FbxCurveNode {
                        default_xyz,
                        curves: [None, None, None],
                    },
                );
            }
            "AnimationCurve" => {
                let times_raw = obj
                    .child("KeyTime")
                    .and_then(|n| n.props.first())
                    .and_then(|p| match p {
                        Prop::I64Arr(v) => Some(v.clone()),
                        _ => None,
                    });
                let vals_raw = obj
                    .child("KeyValueFloat")
                    .and_then(|n| n.props.first())
                    .and_then(Prop::as_f64_vec);
                if let (Some(kt), Some(kv)) = (times_raw, vals_raw) {
                    let count = kt.len().min(kv.len());
                    let mut pairs = Vec::with_capacity(count);
                    for i in 0..count {
                        let t = kt[i] as f64 / KTIME_PER_SECOND;
                        let v = kv[i];
                        if t.is_finite() && v.is_finite() {
                            pairs.push((norm_f64(t), norm_f64(v)));
                        }
                    }
                    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let mut times = Vec::with_capacity(pairs.len());
                    let mut values = Vec::with_capacity(pairs.len());
                    for (t, v) in pairs {
                        times.push(t);
                        values.push(v);
                    }
                    anim_curves.insert(id, FbxCurve { times, values });
                }
            }
            "NodeAttribute" | "Pose" | "Video" | "Texture" => {}
            other => {
                warnings.push(ignored_warn(
                    &name,
                    format!("unsupported FBX object {other}"),
                ));
            }
        }
    }

    // Link AnimationCurve -> AnimationCurveNode via OP links.
    for (&curve_id, links) in &op_links {
        if !anim_curves.contains_key(&curve_id) {
            continue;
        }
        for (dst_id, prop_name) in links {
            if let Some(cn) = anim_curve_nodes.get_mut(dst_id) {
                match prop_name.as_str() {
                    "d|X" => cn.curves[0] = Some(curve_id),
                    "d|Y" => cn.curves[1] = Some(curve_id),
                    "d|Z" => cn.curves[2] = Some(curve_id),
                    _ => {}
                }
            }
        }
    }

    // Convert materials.
    let mut mat_id_to_idx: BTreeMap<i64, usize> = BTreeMap::new();
    for (&mat_fbx_id, (mnode, mname)) in &mat_nodes {
        let props = PropMap::from_node(mnode);
        let rgb = props.get_vec3("DiffuseColor", [0.8, 0.8, 0.8]);
        let idx = io.materials.len();
        io.materials.push(IoMaterial {
            name: mname.clone(),
            base_color: [
                rgb[0].clamp(0.0, 1.0),
                rgb[1].clamp(0.0, 1.0),
                rgb[2].clamp(0.0, 1.0),
                1.0,
            ],
            roughness: 0.8,
            metallic: 0.0,
        });
        mat_id_to_idx.insert(mat_fbx_id, idx);
    }

    // Convert geometries.
    let mut geom_id_to_mesh_idx: BTreeMap<i64, usize> = BTreeMap::new();
    let mut geom_vert_counts: BTreeMap<i64, usize> = BTreeMap::new();
    for (&gid, (gnode, gname)) in &geom_nodes {
        let Some(verts_raw) = gnode
            .child("Vertices")
            .and_then(|n| n.props.first())
            .and_then(Prop::as_f64_vec)
        else {
            continue;
        };
        if verts_raw.len() % 3 != 0 {
            return Err(parse_err(
                "/file",
                format!("FBX geometry {gname} has invalid vertex coordinate count"),
            ));
        }
        let vcount = verts_raw.len() / 3;
        if vcount > MAX_CACHE_VERTICES {
            return Err(limit_err(
                "/file",
                format!("FBX mesh {gname} has {vcount} vertices; limit is {MAX_CACHE_VERTICES}"),
            ));
        }
        let mut positions = Vec::with_capacity(vcount);
        for chunk in verts_raw.chunks_exact(3) {
            if !chunk[0].is_finite() || !chunk[1].is_finite() || !chunk[2].is_finite() {
                return Err(parse_err(
                    "/file",
                    format!("FBX mesh {gname} contains non-finite vertex position"),
                ));
            }
            positions.push(transform_vec3_basis(
                [chunk[0], chunk[1], chunk[2]],
                basis,
                meters_per_unit,
            ));
        }

        let pvi = gnode
            .child("PolygonVertexIndex")
            .and_then(|n| n.props.first())
            .and_then(Prop::as_i32_vec)
            .ok_or_else(|| {
                parse_err(
                    "/file",
                    format!("FBX geometry {gname} missing PolygonVertexIndex"),
                )
            })?;
        let mut faces = Vec::new();
        let mut current = Vec::new();
        for raw_idx in pvi {
            let (is_end, idx) = if raw_idx < 0 {
                (true, (-i64::from(raw_idx)) - 1)
            } else {
                (false, i64::from(raw_idx))
            };
            if idx < 0 || idx as usize >= vcount {
                return Err(parse_err(
                    "/file",
                    format!("FBX face index {idx} out of bounds for {vcount} vertices"),
                ));
            }
            current.push(idx as u32);
            if is_end {
                if current.len() >= 3 {
                    faces.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
            }
        }
        let corner_normals = decode_layer_normals(gnode, &faces).map(|mut fn_all| {
            for fn_list in &mut fn_all {
                for n in fn_list {
                    *n = transform_dir_basis(*n, basis);
                }
            }
            fn_all
        });
        let corner_uvs = decode_layer_uvs(gnode, &faces);

        // Apply any geometric offset stored on the parent mesh model.
        let mut geom_mat_ids = None;
        if let Some(parents) = oo_parents.get(&gid) {
            for &pid in parents {
                if let Some((mnode, _, msub)) = model_nodes.get(&pid) {
                    if msub == "Mesh" {
                        let mprops = PropMap::from_node(mnode);
                        let gt = mprops.get_vec3("GeometricTranslation", [0.0, 0.0, 0.0]);
                        let gr = mprops.get_vec3("GeometricRotation", [0.0, 0.0, 0.0]);
                        let gs = mprops.get_vec3("GeometricScaling", [1.0, 1.0, 1.0]);
                        if gt != [0.0; 3] || gr != [0.0; 3] || gs != [1.0; 3] {
                            let gmat = DMat4::from_translation(DVec3::from_array(gt))
                                * DMat4::from_mat3(fbx_euler_deg_to_mat3(gr))
                                * DMat4::from_scale(DVec3::from_array(gs));
                            let gmat_f = transform_mat4_basis(gmat, basis, meters_per_unit);
                            for p in &mut positions {
                                let tp = gmat_f.transform_point3(DVec3::from_array(*p));
                                *p = [norm_f64(tp.x), norm_f64(tp.y), norm_f64(tp.z)];
                            }
                        }
                        if let Some(children) = oo_children.get(&pid) {
                            for &cid in children {
                                if let Some(&midx) = mat_id_to_idx.get(&cid) {
                                    geom_mat_ids = Some(midx);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        let face_materials = geom_mat_ids.map(|midx| vec![Some(midx); faces.len()]);

        let mesh_idx = io.meshes.len();
        io.meshes.push(IoMesh {
            name: gname.clone(),
            positions,
            faces,
            corner_uvs,
            corner_normals,
            corner_colors: None,
            face_materials,
            skin_weights: None,
            morph_targets: Vec::new(),
        });
        geom_id_to_mesh_idx.insert(gid, mesh_idx);
        geom_vert_counts.insert(gid, vcount);
    }

    // Build IoNodes for all Model nodes in deterministic FBX-ID order.
    let mut model_id_to_node_idx: BTreeMap<i64, usize> = BTreeMap::new();
    let mut model_props_map: BTreeMap<i64, PropMap> = BTreeMap::new();
    for (&mid, (mnode, mname, msub)) in &model_nodes {
        let props = PropMap::from_node(mnode);
        let local_fbx = model_local_matrix(&props);
        let local_f = transform_mat4_basis(local_fbx, basis, meters_per_unit);
        let (t, r, s) = decompose_mat4(local_f);
        let node_idx = io.nodes.len();
        let mesh = oo_children.get(&mid).and_then(|kids| {
            kids.iter()
                .find_map(|k| geom_id_to_mesh_idx.get(k).copied())
        });
        if !matches!(msub.as_str(), "Mesh" | "Null" | "LimbNode" | "Root" | "") {
            warnings.push(ignored_warn(
                mname,
                format!("unsupported FBX model type {msub}"),
            ));
        }
        io.nodes.push(IoNode {
            name: mname.clone(),
            parent: None,
            mesh,
            skin: None,
            translation: [norm_f64(t.x), norm_f64(t.y), norm_f64(t.z)],
            rotation: [norm_f64(r.x), norm_f64(r.y), norm_f64(r.z), norm_f64(r.w)],
            scale: [norm_f64(s.x), norm_f64(s.y), norm_f64(s.z)],
        });
        model_id_to_node_idx.insert(mid, node_idx);
        model_props_map.insert(mid, props);
    }

    // Wire parent indices between Model nodes.
    for (&mid, &node_idx) in &model_id_to_node_idx {
        if let Some(parents) = oo_parents.get(&mid) {
            for &pid in parents {
                if let Some(&p_idx) = model_id_to_node_idx.get(&pid) {
                    if p_idx != node_idx {
                        io.nodes[node_idx].parent = Some(p_idx);
                        break;
                    }
                }
            }
        }
    }

    // Convert Skins & Clusters.
    let mut node_to_model_id: BTreeMap<usize, i64> = BTreeMap::new();
    for (&mid, &nidx) in &model_id_to_node_idx {
        node_to_model_id.insert(nidx, mid);
    }
    for (&skin_id, skin_name) in &skin_deformers {
        let Some(gid) = oo_parents.get(&skin_id).and_then(|ps| {
            ps.iter()
                .find(|p| geom_id_to_mesh_idx.contains_key(p))
                .copied()
        }) else {
            continue;
        };
        let mesh_idx = geom_id_to_mesh_idx[&gid];
        let vcount = geom_vert_counts[&gid];
        let mut joints = Vec::new();
        let mut inverse_bind = Vec::new();
        let mut per_vert: Vec<Vec<(u16, f64)>> = vec![Vec::new(); vcount];

        if let Some(children) = oo_children.get(&skin_id) {
            for &cid in children {
                let Some(cnode) = cluster_deformers.get(&cid) else {
                    continue;
                };
                let Some(bone_mid) = oo_children.get(&cid).and_then(|kids| {
                    kids.iter()
                        .find(|k| model_id_to_node_idx.contains_key(k))
                        .copied()
                }) else {
                    continue;
                };
                let bone_node_idx = model_id_to_node_idx[&bone_mid];
                let joint_idx = joints.len();
                if joint_idx > u16::MAX as usize {
                    break;
                }
                let mesh_bind = cnode
                    .child("Transform")
                    .and_then(|n| n.props.first())
                    .and_then(Prop::as_f64_vec)
                    .and_then(|v| mat4_from_slice(&v))
                    .unwrap_or(DMat4::IDENTITY);
                let bone_bind = cnode
                    .child("TransformLink")
                    .and_then(|n| n.props.first())
                    .and_then(Prop::as_f64_vec)
                    .and_then(|v| mat4_from_slice(&v))
                    .unwrap_or(DMat4::IDENTITY);
                let det = bone_bind.determinant();
                if !det.is_finite() || det.abs() <= 1e-12 {
                    return Err(parse_err(
                        "/file",
                        "FBX cluster TransformLink matrix is singular or non-finite",
                    ));
                }
                let ibm_fbx = bone_bind.inverse() * mesh_bind;
                let ibm_f = transform_mat4_basis(ibm_fbx, basis, meters_per_unit);
                joints.push(bone_node_idx);
                inverse_bind.push(ibm_f.to_cols_array_2d().map(|col| col.map(norm_f64)));

                let idxs = cnode
                    .child("Indexes")
                    .and_then(|n| n.props.first())
                    .and_then(Prop::as_i32_vec)
                    .unwrap_or_default();
                let weights = cnode
                    .child("Weights")
                    .and_then(|n| n.props.first())
                    .and_then(Prop::as_f64_vec)
                    .unwrap_or_default();
                for (&vi, &w) in idxs.iter().zip(weights.iter()) {
                    if vi >= 0 && (vi as usize) < vcount && w.is_finite() && w > 0.0 {
                        per_vert[vi as usize].push((joint_idx as u16, w));
                    }
                }
            }
        }

        if !joints.is_empty() {
            let skin_idx = io.skins.len();
            io.skins.push(IoSkin {
                name: skin_name.clone(),
                joints,
                inverse_bind,
            });
            io.meshes[mesh_idx].skin_weights = Some(per_vert);
            // Attach skin to any node referencing this mesh.
            for node in &mut io.nodes {
                if node.mesh == Some(mesh_idx) {
                    node.skin = Some(skin_idx);
                }
            }
        }
    }

    // Convert Animations.
    for (&stack_id, stack_name) in &anim_stacks {
        let mut target_props: BTreeMap<(i64, String), Vec<i64>> = BTreeMap::new();
        if let Some(layers) = oo_children.get(&stack_id) {
            for &layer_id in layers {
                if !anim_layers.contains(&layer_id) {
                    continue;
                }
                if let Some(cn_ids) = oo_children.get(&layer_id) {
                    for &cn_id in cn_ids {
                        if !anim_curve_nodes.contains_key(&cn_id) {
                            continue;
                        }
                        if let Some(links) = op_links.get(&cn_id) {
                            for (dst_id, prop_name) in links {
                                if model_id_to_node_idx.contains_key(dst_id)
                                    && matches!(
                                        prop_name.as_str(),
                                        "Lcl Translation" | "Lcl Rotation" | "Lcl Scaling"
                                    )
                                {
                                    target_props
                                        .entry((*dst_id, prop_name.clone()))
                                        .or_default()
                                        .push(cn_id);
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut channels = Vec::new();
        for ((mid, prop_name), cn_ids) in target_props {
            let Some(&node_idx) = model_id_to_node_idx.get(&mid) else {
                continue;
            };
            let Some(cn_id) = cn_ids.first() else {
                continue;
            };
            let cn = &anim_curve_nodes[cn_id];
            let mut times: Vec<f64> = Vec::new();
            for curve_id in cn.curves.iter().flatten() {
                if let Some(c) = anim_curves.get(curve_id) {
                    for &t in &c.times {
                        if t.is_finite() {
                            times.push(norm_f64(t));
                        }
                    }
                }
            }
            if times.is_empty() {
                continue;
            }
            times.sort_by(f64::total_cmp);
            times.dedup_by(|a, b| a.total_cmp(b).is_eq());
            let base_props = model_props_map.get(&mid);
            let sample_xyz = |t: f64, fallback: [f64; 3]| -> [f64; 3] {
                let mut out = fallback;
                for (axis, slot) in out.iter_mut().enumerate() {
                    if let Some(cid) = cn.curves[axis] {
                        if let Some(c) = anim_curves.get(&cid) {
                            if !c.times.is_empty() {
                                *slot = c.sample(t);
                                continue;
                            }
                        }
                    }
                    *slot = cn.default_xyz[axis];
                }
                out
            };

            match prop_name.as_str() {
                "Lcl Translation" => {
                    let fb = base_props
                        .map(|p| p.get_vec3("Lcl Translation", [0.0; 3]))
                        .unwrap_or([0.0; 3]);
                    let mut values = Vec::with_capacity(times.len() * 3);
                    for &t in &times {
                        let v = transform_vec3_basis(sample_xyz(t, fb), basis, meters_per_unit);
                        values.extend_from_slice(&v);
                    }
                    channels.push(IoAnimChannel {
                        target_node: node_idx,
                        path: IoAnimPath::Translation,
                        interpolation: IoAnimInterp::Linear,
                        times,
                        values,
                    });
                }
                "Lcl Rotation" => {
                    let fb = base_props
                        .map(|p| p.get_vec3("Lcl Rotation", [0.0; 3]))
                        .unwrap_or([0.0; 3]);
                    let mut values = Vec::with_capacity(times.len() * 4);
                    let mut prev_q: Option<DQuat> = None;
                    for &t in &times {
                        let deg = sample_xyz(t, fb);
                        let r_fbx = DMat4::from_mat3(fbx_euler_deg_to_mat3(deg));
                        let r_f = transform_mat4_basis(r_fbx, basis, 1.0);
                        let raw_q = DQuat::from_mat4(&r_f);
                        let mut q = if raw_q.is_finite() && raw_q.length_squared() > 1e-12 {
                            raw_q.normalize()
                        } else {
                            DQuat::IDENTITY
                        };
                        if let Some(pq) = prev_q {
                            if pq.dot(q) < 0.0 {
                                q = -q;
                            }
                        }
                        prev_q = Some(q);
                        values.extend_from_slice(&[
                            norm_f64(q.x),
                            norm_f64(q.y),
                            norm_f64(q.z),
                            norm_f64(q.w),
                        ]);
                    }
                    channels.push(IoAnimChannel {
                        target_node: node_idx,
                        path: IoAnimPath::Rotation,
                        interpolation: IoAnimInterp::Linear,
                        times,
                        values,
                    });
                }
                "Lcl Scaling" => {
                    let fb = base_props
                        .map(|p| p.get_vec3("Lcl Scaling", [1.0; 3]))
                        .unwrap_or([1.0; 3]);
                    let mut values = Vec::with_capacity(times.len() * 3);
                    for &t in &times {
                        let s = transform_scale_basis(sample_xyz(t, fb), basis);
                        values.extend_from_slice(&s);
                    }
                    channels.push(IoAnimChannel {
                        target_node: node_idx,
                        path: IoAnimPath::Scale,
                        interpolation: IoAnimInterp::Linear,
                        times,
                        values,
                    });
                }
                _ => {}
            }
        }

        if !channels.is_empty() {
            io.animations.push(IoAnimation {
                name: stack_name.clone(),
                channels,
                events: Vec::new(),
            });
        }
    }

    Ok(FbxParsedScene { io, warnings })
}

// ---- IoScene -> Scene import ----

struct ImportedFbxIds {
    entities: Vec<String>,
    meshes: Vec<String>,
    materials: Vec<String>,
    rigs: Vec<String>,
    actions: Vec<String>,
}

fn commit_io_scene(scene: &mut Scene, io: &IoScene, prefix: &str) -> OpResult<ImportedFbxIds> {
    let mut used_entities: BTreeSet<String> = scene.entities.keys().cloned().collect();
    let mut used_meshes: BTreeSet<String> = scene.mesh_assets.keys().cloned().collect();
    let mut used_mats: BTreeSet<String> = scene.materials.keys().cloned().collect();
    let mut used_rigs: BTreeSet<String> = scene.rigs.keys().cloned().collect();
    let mut used_actions: BTreeSet<String> = scene.actions.keys().cloned().collect();

    let mut mat_ids = Vec::with_capacity(io.materials.len());
    for (i, mat) in io.materials.iter().enumerate() {
        let base = sanitize_id(
            &format!("{prefix}{}", mat.name),
            &format!("{prefix}mat_{i}"),
        );
        let id = unique_id(&base, &mut used_mats);
        scene.materials.insert(
            id.clone(),
            Material {
                base_color: mat.base_color,
                roughness: mat.roughness,
                metallic: mat.metallic,
            },
        );
        mat_ids.push(id);
    }

    let mut mesh_ids = Vec::with_capacity(io.meshes.len());
    for (i, io_mesh) in io.meshes.iter().enumerate() {
        let base = sanitize_id(
            &format!("{prefix}{}", io_mesh.name),
            &format!("{prefix}mesh_{i}"),
        );
        let id = unique_id(&base, &mut used_meshes);
        let mut topo = Mesh::from_faces(&io_mesh.positions, &io_mesh.faces)
            .map_err(|e| parse_err("/file", e.message))?;

        let mut rest = AssetRest::default();
        if let Some(ref fuvs) = io_mesh.corner_uvs {
            topo.add_layer(
                "uv",
                Domain::Corner,
                formora_core::mesh::topology::AttributeType::Vec2,
            )
            .map_err(|e| parse_err("/file", e.message))?;
            let faces_vec: Vec<_> = topo.faces().collect();
            for (fi, fh) in faces_vec.into_iter().enumerate() {
                if let Some(uvs) = fuvs.get(fi) {
                    let corners: Vec<_> = topo.face_corners(fh).collect();
                    for (ci, ch) in corners.into_iter().enumerate() {
                        if let Some(&uv) = uvs.get(ci) {
                            let _ = topo.set_value("uv", ch, Attr::Vec2(uv));
                        }
                    }
                }
            }
            rest.uv_layout = Some(UvLayout {
                layers: vec!["uv".into()],
                active: Some("uv".into()),
            });
        }
        if let Some(ref fnrms) = io_mesh.corner_normals {
            topo.add_layer(
                "normal",
                Domain::Corner,
                formora_core::mesh::topology::AttributeType::Vec3,
            )
            .map_err(|e| parse_err("/file", e.message))?;
            let faces_vec: Vec<_> = topo.faces().collect();
            for (fi, fh) in faces_vec.into_iter().enumerate() {
                if let Some(nrms) = fnrms.get(fi) {
                    let corners: Vec<_> = topo.face_corners(fh).collect();
                    for (ci, ch) in corners.into_iter().enumerate() {
                        if let Some(&n) = nrms.get(ci) {
                            let _ = topo.set_value("normal", ch, Attr::Vec3(n));
                        }
                    }
                }
            }
        }
        if let Some(ref fmats) = io_mesh.face_materials {
            let mut slot_map: BTreeMap<usize, u32> = BTreeMap::new();
            let mut slots = Vec::new();
            let faces_vec: Vec<_> = topo.faces().collect();
            for (fi, fh) in faces_vec.into_iter().enumerate() {
                if let Some(Some(mi)) = fmats.get(fi) {
                    if let Some(mid) = mat_ids.get(*mi) {
                        let slot = *slot_map.entry(*mi).or_insert_with(|| {
                            let s = slots.len() as u32;
                            slots.push(Some(mid.clone()));
                            s
                        });
                        if topo.layers().iter().all(|l| l.name != "material_slot") {
                            let _ = topo.add_layer(
                                "material_slot",
                                Domain::Face,
                                formora_core::mesh::topology::AttributeType::I64,
                            );
                        }
                        let _ = topo.set_value("material_slot", fh, Attr::I64(i64::from(slot)));
                    }
                }
            }
            rest.material_slots = slots;
        }

        scene
            .mesh_assets
            .insert(id.clone(), MeshHandle::from_topology(topo, Some(rest)));
        mesh_ids.push(id);
    }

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
        let parent = node.parent.and_then(|pi| entity_ids.get(pi).cloned());
        let content = match node.mesh {
            Some(mi) => {
                let mesh_id = mesh_ids[mi].clone();
                let mat = io.meshes[mi]
                    .face_materials
                    .as_ref()
                    .and_then(|fm| fm.iter().flatten().copied().next())
                    .and_then(|m| mat_ids.get(m).cloned());
                EntityKind::Mesh {
                    geometry: Geometry::Asset { id: mesh_id },
                    material: mat,
                }
            }
            None => EntityKind::Empty,
        };
        let q = DQuat::from_array(node.rotation);
        let rot = if q.is_finite() && q.length_squared() > 1e-12 {
            q.normalize().to_array()
        } else {
            [0.0, 0.0, 0.0, 1.0]
        };
        scene.entities.insert(
            id.clone(),
            Entity {
                name: node.name.clone(),
                parent,
                transform: Transform {
                    translation: node.translation,
                    rotation: TransformRotation::from(rot),
                    scale: node.scale,
                    ..Transform::default()
                },
                content,
            },
        );
    }

    let (rigs, actions, _shape_keys) = import_skins_morphs_anims(
        scene,
        io,
        &entity_ids,
        &mesh_ids,
        prefix,
        &mut used_rigs,
        &mut used_actions,
    )?;

    Ok(ImportedFbxIds {
        entities: entity_ids,
        meshes: mesh_ids,
        materials: mat_ids,
        rigs,
        actions,
    })
}

// ---- Binary FBX 7.4 Writer ----

struct FbxWriter {
    buf: Vec<u8>,
}

impl FbxWriter {
    fn new() -> Self {
        let mut buf = Vec::with_capacity(4096);
        buf.extend_from_slice(FBX_MAGIC);
        buf.extend_from_slice(&7400u32.to_le_bytes());
        Self { buf }
    }

    fn push_str(out: &mut Vec<u8>, s: &str) {
        out.push(b'S');
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }

    fn push_i32(out: &mut Vec<u8>, v: i32) {
        out.push(b'I');
        out.extend_from_slice(&v.to_le_bytes());
    }

    fn push_i64(out: &mut Vec<u8>, v: i64) {
        out.push(b'L');
        out.extend_from_slice(&v.to_le_bytes());
    }

    fn push_f64(out: &mut Vec<u8>, v: f64) {
        out.push(b'D');
        out.extend_from_slice(&v.to_le_bytes());
    }

    fn push_f32_arr(out: &mut Vec<u8>, vals: &[f32]) {
        out.push(b'f');
        out.extend_from_slice(&(vals.len() as u32).to_le_bytes());
        let mut raw = Vec::with_capacity(vals.len() * 4);
        for &v in vals {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        Self::push_compressed_or_raw(out, &raw);
    }

    fn push_f64_arr(out: &mut Vec<u8>, vals: &[f64]) {
        out.push(b'd');
        out.extend_from_slice(&(vals.len() as u32).to_le_bytes());
        let mut raw = Vec::with_capacity(vals.len() * 8);
        for &v in vals {
            raw.extend_from_slice(&norm_f64(v).to_le_bytes());
        }
        Self::push_compressed_or_raw(out, &raw);
    }

    fn push_i32_arr(out: &mut Vec<u8>, vals: &[i32]) {
        out.push(b'i');
        out.extend_from_slice(&(vals.len() as u32).to_le_bytes());
        let mut raw = Vec::with_capacity(vals.len() * 4);
        for &v in vals {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        Self::push_compressed_or_raw(out, &raw);
    }

    fn push_i64_arr(out: &mut Vec<u8>, vals: &[i64]) {
        out.push(b'l');
        out.extend_from_slice(&(vals.len() as u32).to_le_bytes());
        let mut raw = Vec::with_capacity(vals.len() * 8);
        for &v in vals {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        Self::push_compressed_or_raw(out, &raw);
    }

    fn push_compressed_or_raw(out: &mut Vec<u8>, raw: &[u8]) {
        if raw.len() >= 128 {
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
            if enc.write_all(raw).is_ok() {
                if let Ok(comp) = enc.finish() {
                    if comp.len() < raw.len() {
                        out.extend_from_slice(&1u32.to_le_bytes());
                        out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
                        out.extend_from_slice(&comp);
                        return;
                    }
                }
            }
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        out.extend_from_slice(raw);
    }

    fn node(
        &mut self,
        name: &str,
        num_props: u32,
        props: &[u8],
        has_children: bool,
        children: impl FnOnce(&mut Self),
    ) {
        let start = self.buf.len();
        self.buf.extend_from_slice(&0u32.to_le_bytes());
        self.buf.extend_from_slice(&num_props.to_le_bytes());
        self.buf
            .extend_from_slice(&(props.len() as u32).to_le_bytes());
        self.buf.push(name.len() as u8);
        self.buf.extend_from_slice(name.as_bytes());
        self.buf.extend_from_slice(props);
        if has_children {
            children(self);
            self.buf.extend_from_slice(&[0u8; 13]);
        }
        let end = self.buf.len() as u32;
        self.buf[start..start + 4].copy_from_slice(&end.to_le_bytes());
    }

    fn prop_i32(&mut self, key: &str, val: i32) {
        let mut pr = Vec::new();
        Self::push_str(&mut pr, key);
        Self::push_str(&mut pr, "int");
        Self::push_str(&mut pr, "Integer");
        Self::push_str(&mut pr, "");
        Self::push_i32(&mut pr, val);
        self.node("P", 5, &pr, false, |_| {});
    }

    fn prop_f64(&mut self, key: &str, kind: &str, val: f64) {
        let mut pr = Vec::new();
        Self::push_str(&mut pr, key);
        Self::push_str(&mut pr, kind);
        Self::push_str(&mut pr, "Number");
        Self::push_str(&mut pr, "");
        Self::push_f64(&mut pr, val);
        self.node("P", 5, &pr, false, |_| {});
    }

    fn prop_vec3(&mut self, key: &str, kind: &str, flags: &str, v: [f64; 3]) {
        let mut pr = Vec::new();
        Self::push_str(&mut pr, key);
        Self::push_str(&mut pr, kind);
        Self::push_str(&mut pr, "");
        Self::push_str(&mut pr, flags);
        Self::push_f64(&mut pr, v[0]);
        Self::push_f64(&mut pr, v[1]);
        Self::push_f64(&mut pr, v[2]);
        self.node("P", 7, &pr, false, |_| {});
    }

    fn finish(mut self) -> Vec<u8> {
        self.buf.extend_from_slice(&[0u8; 13]);
        while self.buf.len() % 16 != 0 {
            self.buf.push(0);
        }
        self.buf.extend_from_slice(&FBX_FOOTER);
        self.buf
    }
}

fn export_scene_to_fbx_bytes(
    scene: &Scene,
    animation_id: Option<&str>,
    ids_filter: Option<&[String]>,
) -> OpResult<(Vec<u8>, usize, usize)> {
    let mut next_id = 1_000_i64;
    let mut alloc_id = || {
        let id = next_id;
        next_id += 1;
        id
    };

    let selected: BTreeSet<String> = match ids_filter {
        Some(list) => list.iter().cloned().collect(),
        None => scene.entities.keys().cloned().collect(),
    };

    // Collect exported entities, meshes, materials.
    let mut entity_fbx_ids: BTreeMap<String, i64> = BTreeMap::new();
    let mut mesh_fbx_ids: BTreeMap<String, i64> = BTreeMap::new();
    let mut mat_fbx_ids: BTreeMap<String, i64> = BTreeMap::new();
    let mut bone_fbx_ids: BTreeMap<(String, String), i64> = BTreeMap::new();
    let mut exported_meshes = Vec::new();

    for eid in &selected {
        let Some(entity) = scene.entities.get(eid) else {
            continue;
        };
        entity_fbx_ids.insert(eid.clone(), alloc_id());
        if let EntityKind::Mesh {
            geometry: Geometry::Asset { id: mid },
            material,
        } = &entity.content
        {
            if !mesh_fbx_ids.contains_key(mid) && scene.mesh_assets.contains_key(mid) {
                mesh_fbx_ids.insert(mid.clone(), alloc_id());
                exported_meshes.push(mid.clone());
            }
            if let Some(mat_id) = material {
                if !mat_fbx_ids.contains_key(mat_id) && scene.materials.contains_key(mat_id) {
                    mat_fbx_ids.insert(mat_id.clone(), alloc_id());
                }
            }
        }
    }

    // Export rigs & bones.
    let mut rig_bone_rest_locals: BTreeMap<(String, String), DMat4> = BTreeMap::new();
    let mut rig_bone_names: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (rid, rdata) in &scene.rigs {
        let (compiled, names) = Rig::from_bones(&rdata.bones)?;
        let locals = compiled.rest_local_matrices();
        for (i, bname) in names.iter().enumerate() {
            bone_fbx_ids.insert((rid.clone(), bname.clone()), alloc_id());
            rig_bone_rest_locals.insert((rid.clone(), bname.clone()), locals[i]);
        }
        rig_bone_names.insert(rid.clone(), names);
    }

    // Export action check.
    let export_action: Option<(&str, &Action)> = match animation_id {
        Some(aid) => {
            let act = scene.actions.get(aid).ok_or_else(|| {
                Error::new(
                    Code::AnimActionNotFound,
                    "/animation",
                    format!("animation action {} does not exist", quoted(aid)),
                )
            })?;
            Some((aid, act))
        }
        None => None,
    };

    let mut w = FbxWriter::new();
    let mut conns: Vec<(&str, i64, i64, Option<&str>)> = Vec::new();

    // FBXHeaderExtension
    w.node("FBXHeaderExtension", 0, &[], true, |w| {
        let mut p = Vec::new();
        FbxWriter::push_i32(&mut p, 1003);
        w.node("FBXHeaderVersion", 1, &p, false, |_| {});
        let mut v = Vec::new();
        FbxWriter::push_i32(&mut v, 7400);
        w.node("FBXVersion", 1, &v, false, |_| {});
        let mut c = Vec::new();
        FbxWriter::push_str(&mut c, "Formora FBX Writer 1.0");
        w.node("Creator", 1, &c, false, |_| {});
    });

    // GlobalSettings: Formora right-handed Z-up, 1 unit = 1 m (UnitScaleFactor = 100 cm).
    w.node("GlobalSettings", 0, &[], true, |w| {
        let mut v = Vec::new();
        FbxWriter::push_i32(&mut v, 1000);
        w.node("Version", 1, &v, false, |_| {});
        w.node("Properties70", 0, &[], true, |w| {
            w.prop_i32("UpAxis", 2);
            w.prop_i32("UpAxisSign", 1);
            w.prop_i32("FrontAxis", 1);
            w.prop_i32("FrontAxisSign", -1);
            w.prop_i32("CoordAxis", 0);
            w.prop_i32("CoordAxisSign", 1);
            w.prop_f64("UnitScaleFactor", "double", 100.0);
            w.prop_f64("OriginalUnitScaleFactor", "double", 100.0);
            w.prop_f64("CustomFrameRate", "double", 24.0);
        });
    });

    // Objects
    let mut total_faces = 0usize;
    let mut skin_deformer_records = Vec::new();
    let mut anim_records = Vec::new();

    w.node("Objects", 0, &[], true, |w| {
        // Materials
        for (mat_id, &mat_fid) in &mat_fbx_ids {
            let mat = &scene.materials[mat_id];
            let mut mp = Vec::new();
            FbxWriter::push_i64(&mut mp, mat_fid);
            FbxWriter::push_str(&mut mp, &format!("{mat_id}\x00\x01Material"));
            FbxWriter::push_str(&mut mp, "");
            w.node("Material", 3, &mp, true, |w| {
                let mut v = Vec::new();
                FbxWriter::push_i32(&mut v, 102);
                w.node("Version", 1, &v, false, |_| {});
                w.node("Properties70", 0, &[], true, |w| {
                    w.prop_vec3(
                        "DiffuseColor",
                        "Color",
                        "A",
                        [mat.base_color[0], mat.base_color[1], mat.base_color[2]],
                    );
                });
            });
        }

        // Geometries (meshes)
        for mid in &exported_meshes {
            let gfid = mesh_fbx_ids[mid];
            let Ok((topo, _)) = scene.mesh_assets[mid].topology() else {
                continue;
            };
            let verts: Vec<_> = topo.vertices().collect();
            let v_idx: BTreeMap<_, i32> = verts
                .iter()
                .enumerate()
                .map(|(i, &v)| (v, i as i32))
                .collect();
            let mut v_coords = Vec::with_capacity(verts.len() * 3);
            for &vh in &verts {
                let p = topo.position(vh);
                v_coords.extend_from_slice(&p);
            }
            let mut pvi = Vec::new();
            let mut uv_data = Vec::new();
            let has_uv = topo
                .layers()
                .iter()
                .any(|l| l.name == "uv" && l.domain == Domain::Corner);
            let mut nrm_data = Vec::new();
            let has_nrm = topo
                .layers()
                .iter()
                .any(|l| l.name == "normal" && l.domain == Domain::Corner);

            for fh in topo.faces() {
                total_faces += 1;
                let corners: Vec<_> = topo.face_corners(fh).collect();
                for (ci, &ch) in corners.iter().enumerate() {
                    let vi = v_idx[&topo.corner_vertex(ch)];
                    let enc = if ci + 1 == corners.len() {
                        -(vi + 1)
                    } else {
                        vi
                    };
                    pvi.push(enc);
                    if has_uv {
                        let uv = match topo.value("uv", ch) {
                            Ok(Attr::Vec2(u)) => u,
                            _ => [0.0, 0.0],
                        };
                        uv_data.extend_from_slice(&uv);
                    }
                    if has_nrm {
                        let n = match topo.value("normal", ch) {
                            Ok(Attr::Vec3(nv)) => nv,
                            _ => [0.0, 0.0, 1.0],
                        };
                        nrm_data.extend_from_slice(&n);
                    }
                }
            }

            let mut gp = Vec::new();
            FbxWriter::push_i64(&mut gp, gfid);
            FbxWriter::push_str(&mut gp, &format!("{mid}\x00\x01Geometry"));
            FbxWriter::push_str(&mut gp, "Mesh");
            w.node("Geometry", 3, &gp, true, |w| {
                let mut vp = Vec::new();
                FbxWriter::push_f64_arr(&mut vp, &v_coords);
                w.node("Vertices", 1, &vp, false, |_| {});
                let mut ip = Vec::new();
                FbxWriter::push_i32_arr(&mut ip, &pvi);
                w.node("PolygonVertexIndex", 1, &ip, false, |_| {});
                if has_nrm {
                    let mut np = Vec::new();
                    FbxWriter::push_i32(&mut np, 0);
                    w.node("LayerElementNormal", 1, &np, true, |w| {
                        let mut mp = Vec::new();
                        FbxWriter::push_str(&mut mp, "ByPolygonVertex");
                        w.node("MappingInformationType", 1, &mp, false, |_| {});
                        let mut rp = Vec::new();
                        FbxWriter::push_str(&mut rp, "Direct");
                        w.node("ReferenceInformationType", 1, &rp, false, |_| {});
                        let mut ap = Vec::new();
                        FbxWriter::push_f64_arr(&mut ap, &nrm_data);
                        w.node("Normals", 1, &ap, false, |_| {});
                    });
                }
                if has_uv {
                    let mut up = Vec::new();
                    FbxWriter::push_i32(&mut up, 0);
                    w.node("LayerElementUV", 1, &up, true, |w| {
                        let mut mp = Vec::new();
                        FbxWriter::push_str(&mut mp, "ByPolygonVertex");
                        w.node("MappingInformationType", 1, &mp, false, |_| {});
                        let mut rp = Vec::new();
                        FbxWriter::push_str(&mut rp, "Direct");
                        w.node("ReferenceInformationType", 1, &rp, false, |_| {});
                        let mut ap = Vec::new();
                        FbxWriter::push_f64_arr(&mut ap, &uv_data);
                        w.node("UV", 1, &ap, false, |_| {});
                    });
                }
            });

            // Collect skin deformer records if bound.
            if let Some(binding) = scene.skin_bindings.get(mid) {
                if let Some(bnames) = rig_bone_names.get(&binding.rig) {
                    let skin_fid = alloc_id();
                    let mut clusters = Vec::new();
                    for bname in bnames {
                        let layer_name = format!("weight:{bname}");
                        let mut idxs = Vec::new();
                        let mut weights = Vec::new();
                        if topo
                            .layers()
                            .iter()
                            .any(|l| l.name == layer_name && l.domain == Domain::Vertex)
                        {
                            for (vi, &vh) in verts.iter().enumerate() {
                                if let Ok(Attr::F64(wt)) = topo.value(&layer_name, vh) {
                                    if wt > 0.0 && wt.is_finite() {
                                        idxs.push(vi as i32);
                                        weights.push(wt);
                                    }
                                }
                            }
                        }
                        if let Some(&bone_fid) =
                            bone_fbx_ids.get(&(binding.rig.clone(), bname.clone()))
                        {
                            let ibm = binding
                                .inverse_bind
                                .get(bname)
                                .map(DMat4::from_cols_array_2d)
                                .unwrap_or(DMat4::IDENTITY);
                            let det = ibm.determinant();
                            let transform_link = if det.is_finite() && det.abs() > 1e-12 {
                                ibm.inverse()
                            } else {
                                DMat4::IDENTITY
                            };
                            clusters.push((
                                alloc_id(),
                                bone_fid,
                                bname.clone(),
                                idxs,
                                weights,
                                transform_link,
                            ));
                        }
                    }
                    skin_deformer_records.push((skin_fid, gfid, binding.rig.clone(), clusters));
                }
            }
        }

        // Entity Models
        for (eid, &efid) in &entity_fbx_ids {
            let entity = &scene.entities[eid];
            let subtype = match entity.content {
                EntityKind::Mesh { .. } => "Mesh",
                _ => "Null",
            };
            let mut mp = Vec::new();
            FbxWriter::push_i64(&mut mp, efid);
            FbxWriter::push_str(&mut mp, &format!("{eid}\x00\x01Model"));
            FbxWriter::push_str(&mut mp, subtype);
            w.node("Model", 3, &mp, true, |w| {
                w.node("Properties70", 0, &[], true, |w| {
                    w.prop_vec3(
                        "Lcl Translation",
                        "Lcl Translation",
                        "A",
                        entity.transform.translation,
                    );
                    let deg = quat_to_fbx_euler_deg(entity.transform.rotation.quaternion());
                    w.prop_vec3("Lcl Rotation", "Lcl Rotation", "A", deg);
                    w.prop_vec3("Lcl Scaling", "Lcl Scaling", "A", entity.transform.scale);
                });
            });
            match &entity.parent {
                Some(pid) if entity_fbx_ids.contains_key(pid) => {
                    conns.push(("OO", efid, entity_fbx_ids[pid], None));
                }
                _ => conns.push(("OO", efid, 0, None)),
            }
            if let EntityKind::Mesh {
                geometry: Geometry::Asset { id: mid },
                material,
            } = &entity.content
            {
                if let Some(&gfid) = mesh_fbx_ids.get(mid) {
                    conns.push(("OO", gfid, efid, None));
                }
                if let Some(mat_id) = material {
                    if let Some(&mat_fid) = mat_fbx_ids.get(mat_id) {
                        conns.push(("OO", mat_fid, efid, None));
                    }
                }
            }
        }

        // Bone Models
        for (rid, rdata) in &scene.rigs {
            let Some(bnames) = rig_bone_names.get(rid) else {
                continue;
            };
            for bname in bnames {
                let bfid = bone_fbx_ids[&(rid.clone(), bname.clone())];
                let bone = &rdata.bones[bname];
                let l_rest = rig_bone_rest_locals[&(rid.clone(), bname.clone())];
                let (t, r, s) = decompose_mat4(l_rest);
                let mut mp = Vec::new();
                FbxWriter::push_i64(&mut mp, bfid);
                FbxWriter::push_str(&mut mp, &format!("{bname}\x00\x01Model"));
                FbxWriter::push_str(&mut mp, "LimbNode");
                w.node("Model", 3, &mp, true, |w| {
                    w.node("Properties70", 0, &[], true, |w| {
                        w.prop_vec3("Lcl Translation", "Lcl Translation", "A", t.to_array());
                        w.prop_vec3(
                            "Lcl Rotation",
                            "Lcl Rotation",
                            "A",
                            quat_to_fbx_euler_deg(r),
                        );
                        w.prop_vec3("Lcl Scaling", "Lcl Scaling", "A", s.to_array());
                    });
                });
                match &bone.parent {
                    Some(pb) if bone_fbx_ids.contains_key(&(rid.clone(), pb.clone())) => {
                        conns.push(("OO", bfid, bone_fbx_ids[&(rid.clone(), pb.clone())], None));
                    }
                    _ => conns.push(("OO", bfid, 0, None)),
                }
            }
        }

        // Skin & Cluster Deformers
        for (skin_fid, gfid, skin_name, clusters) in &skin_deformer_records {
            let mut sp = Vec::new();
            FbxWriter::push_i64(&mut sp, *skin_fid);
            FbxWriter::push_str(&mut sp, &format!("{skin_name}\x00\x01Deformer"));
            FbxWriter::push_str(&mut sp, "Skin");
            w.node("Deformer", 3, &sp, true, |w| {
                let mut vp = Vec::new();
                FbxWriter::push_i32(&mut vp, 101);
                w.node("Version", 1, &vp, false, |_| {});
            });
            conns.push(("OO", *skin_fid, *gfid, None));

            for (cfid, bone_fid, cname, idxs, weights, transform_link) in clusters {
                let mut cp = Vec::new();
                FbxWriter::push_i64(&mut cp, *cfid);
                FbxWriter::push_str(&mut cp, &format!("{cname}\x00\x01SubDeformer"));
                FbxWriter::push_str(&mut cp, "Cluster");
                w.node("Deformer", 3, &cp, true, |w| {
                    let mut vp = Vec::new();
                    FbxWriter::push_i32(&mut vp, 100);
                    w.node("Version", 1, &vp, false, |_| {});
                    if !idxs.is_empty() {
                        let mut ip = Vec::new();
                        FbxWriter::push_i32_arr(&mut ip, idxs);
                        w.node("Indexes", 1, &ip, false, |_| {});
                        let mut wp = Vec::new();
                        FbxWriter::push_f64_arr(&mut wp, weights);
                        w.node("Weights", 1, &wp, false, |_| {});
                    }
                    let mut tp = Vec::new();
                    FbxWriter::push_f64_arr(&mut tp, &DMat4::IDENTITY.to_cols_array());
                    w.node("Transform", 1, &tp, false, |_| {});
                    let mut lp = Vec::new();
                    FbxWriter::push_f64_arr(&mut lp, &transform_link.to_cols_array());
                    w.node("TransformLink", 1, &lp, false, |_| {});
                });
                conns.push(("OO", *cfid, *skin_fid, None));
                conns.push(("OO", *bone_fid, *cfid, None));
            }
        }

        // AnimationStack, AnimationLayer, AnimationCurveNode, AnimationCurve
        if let Some((aid, act)) = export_action {
            let stack_id = alloc_id();
            let layer_id = alloc_id();
            let mut sp = Vec::new();
            FbxWriter::push_i64(&mut sp, stack_id);
            FbxWriter::push_str(&mut sp, &format!("{aid}\x00\x01AnimStack"));
            FbxWriter::push_str(&mut sp, "");
            w.node("AnimationStack", 3, &sp, true, |w| {
                w.node("Properties70", 0, &[], true, |_| {});
            });
            let mut lp = Vec::new();
            FbxWriter::push_i64(&mut lp, layer_id);
            FbxWriter::push_str(&mut lp, "BaseLayer\x00\x01AnimLayer");
            FbxWriter::push_str(&mut lp, "");
            w.node("AnimationLayer", 3, &lp, false, |_| {});
            conns.push(("OO", layer_id, stack_id, None));

            let fps = if act.fps.is_finite() && act.fps > 0.0 {
                act.fps
            } else {
                24.0
            };
            let start = act.start;
            let end = act.end.max(start);
            let frame_count = (libm::ceil((end - start) * fps) as usize)
                .min(MAX_CACHE_FRAMES.saturating_sub(1))
                + 1;
            let mut sample_times = Vec::with_capacity(frame_count);
            for f in 0..frame_count {
                let t = (start + f as f64 / fps).min(end);
                sample_times.push(t);
            }
            if sample_times.is_empty() {
                sample_times.push(start);
            }
            let ktimes: Vec<i64> = sample_times
                .iter()
                .map(|&t| libm::round(t * KTIME_PER_SECOND) as i64)
                .collect();

            // Group channels by (target_fbx_id, prop_kind, optional_rest_local).
            #[derive(PartialEq, Eq, PartialOrd, Ord)]
            enum PropKind {
                Translation,
                Rotation,
                Scale,
            }
            type ChannelGroup<'a> = (Option<DMat4>, Vec<(usize, &'a formora_core::anim::Channel)>);
            let mut grouped: BTreeMap<(i64, PropKind), ChannelGroup<'_>> = BTreeMap::new();
            for (ptr, ch) in &act.channels {
                let Some(target) = parse_target(ptr) else {
                    continue;
                };
                match target {
                    PropertyTarget::RigBoneTranslation { rig, bone, axis } => {
                        if let Some(&bfid) = bone_fbx_ids.get(&(rig.clone(), bone.clone())) {
                            let rest = rig_bone_rest_locals.get(&(rig, bone)).copied();
                            grouped
                                .entry((bfid, PropKind::Translation))
                                .or_insert((rest, Vec::new()))
                                .1
                                .push((axis, ch));
                        }
                    }
                    PropertyTarget::RigBoneRotationQuat {
                        rig,
                        bone,
                        component,
                    } => {
                        if let Some(&bfid) = bone_fbx_ids.get(&(rig.clone(), bone.clone())) {
                            let rest = rig_bone_rest_locals.get(&(rig, bone)).copied();
                            grouped
                                .entry((bfid, PropKind::Rotation))
                                .or_insert((rest, Vec::new()))
                                .1
                                .push((component, ch));
                        }
                    }
                    PropertyTarget::RigBoneScale { rig, bone, axis } => {
                        if let Some(&bfid) = bone_fbx_ids.get(&(rig.clone(), bone.clone())) {
                            let rest = rig_bone_rest_locals.get(&(rig, bone)).copied();
                            grouped
                                .entry((bfid, PropKind::Scale))
                                .or_insert((rest, Vec::new()))
                                .1
                                .push((axis, ch));
                        }
                    }
                    PropertyTarget::EntityTranslation { id, axis } => {
                        if let Some(&efid) = entity_fbx_ids.get(&id) {
                            grouped
                                .entry((efid, PropKind::Translation))
                                .or_insert((None, Vec::new()))
                                .1
                                .push((axis, ch));
                        }
                    }
                    PropertyTarget::EntityRotationQuat { id, component } => {
                        if let Some(&efid) = entity_fbx_ids.get(&id) {
                            grouped
                                .entry((efid, PropKind::Rotation))
                                .or_insert((None, Vec::new()))
                                .1
                                .push((component, ch));
                        }
                    }
                    PropertyTarget::EntityScale { id, axis } => {
                        if let Some(&efid) = entity_fbx_ids.get(&id) {
                            grouped
                                .entry((efid, PropKind::Scale))
                                .or_insert((None, Vec::new()))
                                .1
                                .push((axis, ch));
                        }
                    }
                    _ => {}
                }
            }

            for ((target_fid, kind), (rest_opt, chs)) in grouped {
                let (cn_name, op_prop) = match kind {
                    PropKind::Translation => ("T", "Lcl Translation"),
                    PropKind::Rotation => ("R", "Lcl Rotation"),
                    PropKind::Scale => ("S", "Lcl Scaling"),
                };
                let mut xyz_samples: [Vec<f32>; 3] = [
                    Vec::with_capacity(sample_times.len()),
                    Vec::with_capacity(sample_times.len()),
                    Vec::with_capacity(sample_times.len()),
                ];
                let mut defaults = [0.0_f64; 3];
                if let Some(l_rest) = rest_opt {
                    let (rt, rr, rs) = decompose_mat4(l_rest);
                    defaults = match kind {
                        PropKind::Translation => rt.to_array(),
                        PropKind::Rotation => quat_to_fbx_euler_deg(rr),
                        PropKind::Scale => rs.to_array(),
                    };
                } else if matches!(kind, PropKind::Scale) {
                    defaults = [1.0; 3];
                }

                for &t in &sample_times {
                    let v = match kind {
                        PropKind::Translation => {
                            let mut d = [0.0; 3];
                            for (axis, ch) in &chs {
                                if *axis < 3 {
                                    d[*axis] = sample_scalar_channel(ch, t);
                                }
                            }
                            if let Some(l_rest) = rest_opt {
                                let (res, _, _) = decompose_mat4(
                                    l_rest * DMat4::from_translation(DVec3::from_array(d)),
                                );
                                res.to_array()
                            } else {
                                d
                            }
                        }
                        PropKind::Scale => {
                            let mut d = [1.0; 3];
                            for (axis, ch) in &chs {
                                if *axis < 3 {
                                    d[*axis] = sample_scalar_channel(ch, t);
                                }
                            }
                            if let Some(l_rest) = rest_opt {
                                let (_, _, res) = decompose_mat4(
                                    l_rest * DMat4::from_scale(DVec3::from_array(d)),
                                );
                                res.to_array()
                            } else {
                                d
                            }
                        }
                        PropKind::Rotation => {
                            let mut qc = [0.0, 0.0, 0.0, 1.0];
                            for (comp, ch) in &chs {
                                if *comp < 4 {
                                    qc[*comp] = sample_scalar_channel(ch, t);
                                }
                            }
                            let q = DQuat::from_array(qc);
                            let q = if q.is_finite() && q.length_squared() > 1e-12 {
                                q.normalize()
                            } else {
                                DQuat::IDENTITY
                            };
                            let eff_q = if let Some(l_rest) = rest_opt {
                                let (_, r_rest, _) = decompose_mat4(l_rest);
                                (r_rest * q).normalize()
                            } else {
                                q
                            };
                            quat_to_fbx_euler_deg(eff_q)
                        }
                    };
                    for a in 0..3 {
                        xyz_samples[a].push(v[a] as f32);
                    }
                }

                let cn_id = alloc_id();
                let mut cnp = Vec::new();
                FbxWriter::push_i64(&mut cnp, cn_id);
                FbxWriter::push_str(&mut cnp, &format!("{cn_name}\x00\x01AnimCurveNode"));
                FbxWriter::push_str(&mut cnp, "");
                w.node("AnimationCurveNode", 3, &cnp, true, |w| {
                    w.node("Properties70", 0, &[], true, |w| {
                        w.prop_f64("d|X", "Number", defaults[0]);
                        w.prop_f64("d|Y", "Number", defaults[1]);
                        w.prop_f64("d|Z", "Number", defaults[2]);
                    });
                });
                anim_records.push((cn_id, target_fid, op_prop, layer_id));

                for (axis, axis_prop) in ["d|X", "d|Y", "d|Z"].into_iter().enumerate() {
                    let cid = alloc_id();
                    let mut cp = Vec::new();
                    FbxWriter::push_i64(&mut cp, cid);
                    FbxWriter::push_str(&mut cp, "\x00\x01AnimCurve");
                    FbxWriter::push_str(&mut cp, "");
                    w.node("AnimationCurve", 3, &cp, true, |w| {
                        let mut kt_p = Vec::new();
                        FbxWriter::push_i64_arr(&mut kt_p, &ktimes);
                        w.node("KeyTime", 1, &kt_p, false, |_| {});
                        let mut kv_p = Vec::new();
                        FbxWriter::push_f32_arr(&mut kv_p, &xyz_samples[axis]);
                        w.node("KeyValueFloat", 1, &kv_p, false, |_| {});
                    });
                    conns.push(("OP", cid, cn_id, Some(axis_prop)));
                }
            }
        }
    });

    for (cn_id, target_fid, op_prop, layer_id) in anim_records {
        conns.push(("OO", cn_id, layer_id, None));
        conns.push(("OP", cn_id, target_fid, Some(op_prop)));
    }

    // Connections
    w.node("Connections", 0, &[], true, |w| {
        for (kind, src, dst, prop) in conns {
            let mut cp = Vec::new();
            FbxWriter::push_str(&mut cp, kind);
            FbxWriter::push_i64(&mut cp, src);
            FbxWriter::push_i64(&mut cp, dst);
            if let Some(p) = prop {
                FbxWriter::push_str(&mut cp, p);
                w.node("C", 4, &cp, false, |_| {});
            } else {
                w.node("C", 3, &cp, false, |_| {});
            }
        }
    });

    Ok((w.finish(), entity_fbx_ids.len(), total_faces))
}

// ---- Operations ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FbxImportInput {
    /// Path to binary FBX 7.4/7.5 file. Max size 512 MiB.
    #[schemars(length(min = 1))]
    file: String,
    /// Optional ID prefix for imported entities, meshes, materials, rigs, and actions.
    prefix: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct FbxImportResult {
    entities: Vec<String>,
    meshes: Vec<String>,
    materials: Vec<String>,
    rigs: Vec<String>,
    actions: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FbxExportInput {
    /// Destination `.fbx` file path outside the project folder.
    #[schemars(length(min = 1))]
    output: String,
    /// Optional animation action ID to export as an FBX AnimationStack.
    animation: Option<String>,
    /// Optional entity IDs to export. Omit to export the whole scene.
    ids: Option<Vec<String>>,
    /// Allow overwriting an existing output file.
    #[serde(default)]
    overwrite: bool,
}

#[derive(Serialize, JsonSchema)]
struct FbxExportResult {
    output: String,
    bytes: u64,
    entities: usize,
    faces: usize,
}

fn fbx_import_op(cx: &mut EditContext, input: FbxImportInput) -> OpResult<FbxImportResult> {
    let bytes = read_file_bounded(Path::new(&input.file), "/file")?;
    let parsed = fbx_bytes_to_io_scene(&bytes)?;
    for w in parsed.warnings {
        cx.warn(w);
    }
    let prefix = input.prefix.as_deref().unwrap_or("");
    let ids = commit_io_scene(cx.scene_mut(), &parsed.io, prefix)?;
    Ok(FbxImportResult {
        entities: ids.entities,
        meshes: ids.meshes,
        materials: ids.materials,
        rigs: ids.rigs,
        actions: ids.actions,
    })
}

fn fbx_export_op(cx: &mut ExternalContext, input: FbxExportInput) -> OpResult<FbxExportResult> {
    let out_path = Path::new(&input.output);
    if cx.is_in_project(out_path) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "cannot export inside the project folder",
        )
        .hint("choose an output path outside the project folder"));
    }
    ensure_writable(out_path, input.overwrite, "/output")?;
    let (bytes, entities, faces) = export_scene_to_fbx_bytes(
        cx.scene()?,
        input.animation.as_deref(),
        input.ids.as_deref(),
    )?;
    write_bytes(out_path, &bytes, "/output")?;
    Ok(FbxExportResult {
        output: input.output,
        bytes: bytes.len() as u64,
        entities,
        faces,
    })
}

/// Registers `fbx.import` and `fbx.export`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    for operation in [
        Operation::edit(
            "fbx.import",
            "Import binary FBX 7.4/7.5 meshes, materials, rigs, skin weights and TRS keyframes",
            fbx_import_op,
        )
        .example(json!({"file": "fbx/blender_cube.fbx"})),
        Operation::external(
            "fbx.export",
            "Export entities, rigs, skin weights and animation to binary FBX 7.4",
            fbx_export_op,
        )
        .example_after(
            [("scene.create", json!({"id": "box", "kind": "cube"}))],
            json!({"output": "box.fbx"}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fbx_75_u64_header_and_unsupported_warnings() {
        let mut buf = Vec::new();
        buf.extend_from_slice(FBX_MAGIC);
        buf.extend_from_slice(&7500u32.to_le_bytes());

        fn write_node_64(
            buf: &mut Vec<u8>,
            name: &str,
            num_props: u64,
            props: &[u8],
            has_children: bool,
            children: impl FnOnce(&mut Vec<u8>),
        ) {
            let start = buf.len();
            buf.extend_from_slice(&0u64.to_le_bytes());
            buf.extend_from_slice(&num_props.to_le_bytes());
            buf.extend_from_slice(&(props.len() as u64).to_le_bytes());
            buf.push(name.len() as u8);
            buf.extend_from_slice(name.as_bytes());
            buf.extend_from_slice(props);
            if has_children {
                children(buf);
                buf.extend_from_slice(&[0u8; 25]);
            }
            let end = buf.len() as u64;
            buf[start..start + 8].copy_from_slice(&end.to_le_bytes());
        }

        write_node_64(&mut buf, "Objects", 0, &[], true, |b| {
            let mut pr = Vec::new();
            FbxWriter::push_i64(&mut pr, 1);
            FbxWriter::push_str(&mut pr, "Curve\x00\x01Geometry");
            FbxWriter::push_str(&mut pr, "NurbsCurve");
            write_node_64(b, "Geometry", 3, &pr, false, |_| {});
        });
        buf.extend_from_slice(&[0u8; 25]);

        let parsed = fbx_bytes_to_io_scene(&buf).unwrap();
        assert_eq!(parsed.warnings.len(), 1);
        assert_eq!(parsed.warnings[0].code, Code::FbxIgnored);
    }

    #[test]
    fn fbx_zlib_bomb_and_excessive_array_len_are_rejected() {
        let mut buf = Vec::new();
        buf.extend_from_slice(FBX_MAGIC);
        buf.extend_from_slice(&7400u32.to_le_bytes());
        let mut pr = Vec::new();
        pr.push(b'd');
        pr.extend_from_slice(&(MAX_ARRAY_ELEMENTS as u32 + 1).to_le_bytes());
        pr.extend_from_slice(&1u32.to_le_bytes());
        pr.extend_from_slice(&0u32.to_le_bytes());
        let start = buf.len();
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&(pr.len() as u32).to_le_bytes());
        buf.push(4);
        buf.extend_from_slice(b"Huge");
        buf.extend_from_slice(&pr);
        let end = buf.len() as u32;
        buf[start..start + 4].copy_from_slice(&end.to_le_bytes());
        buf.extend_from_slice(&[0u8; 13]);

        let err = parse_fbx_document(&buf).unwrap_err();
        assert_eq!(err.code, Code::LimitExceeded);
    }

    #[test]
    fn regression_362_pvi_i32_min_returns_parse_error_not_panic() {
        let mut buf = Vec::new();
        buf.extend_from_slice(FBX_MAGIC);
        buf.extend_from_slice(&7400u32.to_le_bytes());

        fn write_node(
            buf: &mut Vec<u8>,
            name: &str,
            num_props: u32,
            props: &[u8],
            has_children: bool,
            children: impl FnOnce(&mut Vec<u8>),
        ) {
            let start = buf.len();
            buf.extend_from_slice(&0u32.to_le_bytes());
            buf.extend_from_slice(&num_props.to_le_bytes());
            buf.extend_from_slice(&(props.len() as u32).to_le_bytes());
            buf.push(name.len() as u8);
            buf.extend_from_slice(name.as_bytes());
            buf.extend_from_slice(props);
            if has_children {
                children(buf);
                buf.extend_from_slice(&[0u8; 13]);
            }
            let end = buf.len() as u32;
            buf[start..start + 4].copy_from_slice(&end.to_le_bytes());
        }

        write_node(&mut buf, "Objects", 0, &[], true, |b| {
            let mut gp = Vec::new();
            FbxWriter::push_i64(&mut gp, 1);
            FbxWriter::push_str(&mut gp, "Bad\x00\x01Geometry");
            FbxWriter::push_str(&mut gp, "Mesh");
            write_node(b, "Geometry", 3, &gp, true, |g| {
                let mut vp = Vec::new();
                FbxWriter::push_f64_arr(&mut vp, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
                write_node(g, "Vertices", 1, &vp, false, |_| {});
                let mut ip = Vec::new();
                FbxWriter::push_i32_arr(&mut ip, &[0, 1, i32::MIN]);
                write_node(g, "PolygonVertexIndex", 1, &ip, false, |_| {});
            });
        });
        buf.extend_from_slice(&[0u8; 13]);

        let err = fbx_bytes_to_io_scene(&buf).err().expect("must fail");
        assert_eq!(err.code, Code::FbxParseError);
    }

    #[test]
    fn regression_362_singular_transform_link_returns_parse_error() {
        let mut buf = Vec::new();
        buf.extend_from_slice(FBX_MAGIC);
        buf.extend_from_slice(&7400u32.to_le_bytes());

        fn write_node(
            buf: &mut Vec<u8>,
            name: &str,
            num_props: u32,
            props: &[u8],
            has_children: bool,
            children: impl FnOnce(&mut Vec<u8>),
        ) {
            let start = buf.len();
            buf.extend_from_slice(&0u32.to_le_bytes());
            buf.extend_from_slice(&num_props.to_le_bytes());
            buf.extend_from_slice(&(props.len() as u32).to_le_bytes());
            buf.push(name.len() as u8);
            buf.extend_from_slice(name.as_bytes());
            buf.extend_from_slice(props);
            if has_children {
                children(buf);
                buf.extend_from_slice(&[0u8; 13]);
            }
            let end = buf.len() as u32;
            buf[start..start + 4].copy_from_slice(&end.to_le_bytes());
        }

        write_node(&mut buf, "Objects", 0, &[], true, |b| {
            let mut gp = Vec::new();
            FbxWriter::push_i64(&mut gp, 1);
            FbxWriter::push_str(&mut gp, "M\x00\x01Geometry");
            FbxWriter::push_str(&mut gp, "Mesh");
            write_node(b, "Geometry", 3, &gp, true, |g| {
                let mut vp = Vec::new();
                FbxWriter::push_f64_arr(&mut vp, &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
                write_node(g, "Vertices", 1, &vp, false, |_| {});
                let mut ip = Vec::new();
                FbxWriter::push_i32_arr(&mut ip, &[0, 1, -3]);
                write_node(g, "PolygonVertexIndex", 1, &ip, false, |_| {});
            });
            let mut bp = Vec::new();
            FbxWriter::push_i64(&mut bp, 2);
            FbxWriter::push_str(&mut bp, "Bone\x00\x01Model");
            FbxWriter::push_str(&mut bp, "LimbNode");
            write_node(b, "Model", 3, &bp, false, |_| {});
            let mut sp = Vec::new();
            FbxWriter::push_i64(&mut sp, 3);
            FbxWriter::push_str(&mut sp, "Skin\x00\x01Deformer");
            FbxWriter::push_str(&mut sp, "Skin");
            write_node(b, "Deformer", 3, &sp, false, |_| {});
            let mut cp = Vec::new();
            FbxWriter::push_i64(&mut cp, 4);
            FbxWriter::push_str(&mut cp, "Cluster\x00\x01SubDeformer");
            FbxWriter::push_str(&mut cp, "Cluster");
            write_node(b, "Deformer", 3, &cp, true, |c| {
                let mut tl = Vec::new();
                FbxWriter::push_f64_arr(&mut tl, &[0.0; 16]); // singular all-zero!
                write_node(c, "TransformLink", 1, &tl, false, |_| {});
            });
        });
        write_node(&mut buf, "Connections", 0, &[], true, |b| {
            for (src, dst) in [(3i64, 1i64), (4, 3), (2, 4)] {
                let mut c = Vec::new();
                FbxWriter::push_str(&mut c, "OO");
                FbxWriter::push_i64(&mut c, src);
                FbxWriter::push_i64(&mut c, dst);
                write_node(b, "C", 3, &c, false, |_| {});
            }
        });
        buf.extend_from_slice(&[0u8; 13]);

        let err = fbx_bytes_to_io_scene(&buf).err().expect("must fail");
        assert_eq!(err.code, Code::FbxParseError);
    }

    #[test]
    fn regression_362_negative_and_unsorted_key_times_are_sorted() {
        let mut buf = Vec::new();
        buf.extend_from_slice(FBX_MAGIC);
        buf.extend_from_slice(&7400u32.to_le_bytes());

        fn write_node(
            buf: &mut Vec<u8>,
            name: &str,
            num_props: u32,
            props: &[u8],
            has_children: bool,
            children: impl FnOnce(&mut Vec<u8>),
        ) {
            let start = buf.len();
            buf.extend_from_slice(&0u32.to_le_bytes());
            buf.extend_from_slice(&num_props.to_le_bytes());
            buf.extend_from_slice(&(props.len() as u32).to_le_bytes());
            buf.push(name.len() as u8);
            buf.extend_from_slice(name.as_bytes());
            buf.extend_from_slice(props);
            if has_children {
                children(buf);
                buf.extend_from_slice(&[0u8; 13]);
            }
            let end = buf.len() as u32;
            buf[start..start + 4].copy_from_slice(&end.to_le_bytes());
        }

        let t_neg1 = (-1.0 * KTIME_PER_SECOND) as i64;
        let t_zero = 0i64;
        let t_pos1 = KTIME_PER_SECOND as i64;

        write_node(&mut buf, "Objects", 0, &[], true, |b| {
            let mut mp = Vec::new();
            FbxWriter::push_i64(&mut mp, 1);
            FbxWriter::push_str(&mut mp, "Mover\x00\x01Model");
            FbxWriter::push_str(&mut mp, "Null");
            write_node(b, "Model", 3, &mp, false, |_| {});

            let mut sp = Vec::new();
            FbxWriter::push_i64(&mut sp, 10);
            FbxWriter::push_str(&mut sp, "PreRoll\x00\x01AnimStack");
            FbxWriter::push_str(&mut sp, "");
            write_node(b, "AnimationStack", 3, &sp, false, |_| {});

            let mut lp = Vec::new();
            FbxWriter::push_i64(&mut lp, 11);
            FbxWriter::push_str(&mut lp, "Layer\x00\x01AnimLayer");
            FbxWriter::push_str(&mut lp, "");
            write_node(b, "AnimationLayer", 3, &lp, false, |_| {});

            let mut cnp = Vec::new();
            FbxWriter::push_i64(&mut cnp, 12);
            FbxWriter::push_str(&mut cnp, "T\x00\x01AnimCurveNode");
            FbxWriter::push_str(&mut cnp, "");
            write_node(b, "AnimationCurveNode", 3, &cnp, false, |_| {});

            let mut cp = Vec::new();
            FbxWriter::push_i64(&mut cp, 13);
            FbxWriter::push_str(&mut cp, "\x00\x01AnimCurve");
            FbxWriter::push_str(&mut cp, "");
            write_node(b, "AnimationCurve", 3, &cp, true, |c| {
                // Intentionally unsorted with negative pre-roll timestamp!
                let mut kt = Vec::new();
                FbxWriter::push_i64_arr(&mut kt, &[t_pos1, t_neg1, t_zero]);
                write_node(c, "KeyTime", 1, &kt, false, |_| {});
                let mut kv = Vec::new();
                FbxWriter::push_f32_arr(&mut kv, &[100.0, -100.0, 0.0]);
                write_node(c, "KeyValueFloat", 1, &kv, false, |_| {});
            });
        });
        write_node(&mut buf, "Connections", 0, &[], true, |b| {
            for (src, dst) in [(11i64, 10i64), (12, 11)] {
                let mut c = Vec::new();
                FbxWriter::push_str(&mut c, "OO");
                FbxWriter::push_i64(&mut c, src);
                FbxWriter::push_i64(&mut c, dst);
                write_node(b, "C", 3, &c, false, |_| {});
            }
            for (src, dst, prop) in [(12i64, 1i64, "Lcl Translation"), (13, 12, "d|X")] {
                let mut c = Vec::new();
                FbxWriter::push_str(&mut c, "OP");
                FbxWriter::push_i64(&mut c, src);
                FbxWriter::push_i64(&mut c, dst);
                FbxWriter::push_str(&mut c, prop);
                write_node(b, "C", 4, &c, false, |_| {});
            }
        });
        buf.extend_from_slice(&[0u8; 13]);

        let parsed = fbx_bytes_to_io_scene(&buf).unwrap();
        let ch = &parsed.io.animations[0].channels[0];
        assert_eq!(ch.times.len(), 3);
        assert!((ch.times[0] - (-1.0)).abs() < 1e-6, "{:?}", ch.times);
        assert!((ch.times[1] - 0.0).abs() < 1e-6, "{:?}", ch.times);
        assert!((ch.times[2] - 1.0).abs() < 1e-6, "{:?}", ch.times);
        assert!((ch.values[0] - (-1.0)).abs() < 1e-6, "{:?}", ch.values);
        assert!((ch.values[3] - 0.0).abs() < 1e-6, "{:?}", ch.values);
        assert!((ch.values[6] - 1.0).abs() < 1e-6, "{:?}", ch.values);
    }

    #[test]
    fn regression_362_curve_sample_overflow_returns_finite() {
        let curve = FbxCurve {
            times: vec![0.0, 1.0],
            values: vec![-f64::MAX, f64::MAX],
        };
        assert!(curve.sample(0.5).is_finite());
    }
}
