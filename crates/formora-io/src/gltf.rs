//! Pure safe Rust glTF 2.0 (`.gltf` and `.glb`) reader and writer.
use crate::{
    Format, IoAnimChannel, IoAnimEvent, IoAnimInterp, IoAnimPath, IoAnimation, IoMaterial, IoMesh,
    IoMorphTarget, IoNode, IoScene, IoSkin, MAX_FILE_BYTES, MAX_JSON_BYTES, MAX_NODE_DEPTH,
    contain_path, norm_f32, norm_f64, normalize_vec3, pos_key_f64, read_file_bounded,
    triangulate_io_mesh,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::mesh::topology::{MAX_FACES, MAX_VERTICES};
use glam::{DMat4, DQuat};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

const GLB_MAGIC: u32 = 0x4654_6C67;
const GLB_VERSION: u32 = 2;
const CHUNK_JSON: u32 = 0x4E4F_534A;
const CHUNK_BIN: u32 = 0x004E_4942;
const SUPPORTED_EXTENSIONS: &[&str] = &["KHR_mesh_quantization"];

fn invalid(msg: impl Into<String>) -> Error {
    Error::new(Code::IoInvalidFile, "/file", msg)
}

fn read_u16_le(slice: &[u8], offset: usize) -> Result<u16, Error> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| invalid("u16 offset overflow"))?;
    let b = slice
        .get(offset..end)
        .ok_or_else(|| invalid("u16 out of bounds"))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(slice: &[u8], offset: usize) -> Result<u32, Error> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| invalid("u32 offset overflow"))?;
    let b = slice
        .get(offset..end)
        .ok_or_else(|| invalid("u32 out of bounds"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_f32_le(slice: &[u8], offset: usize) -> Result<f32, Error> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| invalid("f32 offset overflow"))?;
    let b = slice
        .get(offset..end)
        .ok_or_else(|| invalid("f32 out of bounds"))?;
    Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_data_uri(uri: &str) -> Result<Vec<u8>, Error> {
    let Some(comma) = uri.find(',') else {
        return Err(invalid("malformed data URI: missing comma"));
    };
    let header = &uri[..comma];
    let payload = &uri[comma + 1..];
    if !header.ends_with(";base64") {
        return Err(Error::new(
            Code::IoUnsupportedFeature,
            "/file",
            "only base64 data URIs are supported",
        ));
    }
    let clean: Vec<u8> = payload
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if clean.len() % 4 != 0 {
        return Err(invalid("base64 data URI has invalid length"));
    }
    let max_out = (clean.len() / 4) * 3;
    if max_out as u64 > MAX_FILE_BYTES {
        return Err(invalid("base64 data URI exceeds 1 GiB limit"));
    }
    let mut out = Vec::with_capacity(max_out);
    for (ci, chunk) in clean.chunks_exact(4).enumerate() {
        let is_last = ci + 1 == clean.len() / 4;
        let a = b64_val(chunk[0]).ok_or_else(|| invalid("invalid base64 byte"))?;
        let b = b64_val(chunk[1]).ok_or_else(|| invalid("invalid base64 byte"))?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return Err(invalid("invalid base64 padding"));
            }
            break;
        }
        let c = b64_val(chunk[2]).ok_or_else(|| invalid("invalid base64 byte"))?;
        out.push((b << 4) | (c >> 2));
        if chunk[3] == b'=' {
            if !is_last {
                return Err(invalid("invalid base64 padding"));
            }
            break;
        }
        let d = b64_val(chunk[3]).ok_or_else(|| invalid("invalid base64 byte"))?;
        out.push((c << 6) | d);
    }
    Ok(out)
}

pub(crate) fn parse(path: &Path, bytes: &[u8], format: Format) -> Result<IoScene, Error> {
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let (root, embedded_bin): (Value, Option<&[u8]>) = match format {
        Format::Glb => {
            if bytes.len() < 12 {
                return Err(invalid("GLB truncated: shorter than 12-byte header"));
            }
            let magic = read_u32_le(bytes, 0)?;
            let version = read_u32_le(bytes, 4)?;
            let total_len = read_u32_le(bytes, 8)? as usize;
            if magic != GLB_MAGIC {
                return Err(invalid(format!("invalid GLB magic 0x{magic:08x}")));
            }
            if version != GLB_VERSION {
                return Err(invalid(format!("unsupported GLB version {version}")));
            }
            if total_len < 12 || total_len > bytes.len() {
                return Err(invalid(format!(
                    "GLB truncated: header declares {total_len} bytes, file has {}",
                    bytes.len()
                )));
            }
            let mut offset = 12usize;
            let mut json_slice = None;
            let mut bin_slice: Option<&[u8]> = None;
            while offset < total_len {
                if total_len - offset < 8 {
                    return Err(invalid("GLB truncated: incomplete chunk header"));
                }
                let chunk_len = read_u32_le(bytes, offset)? as usize;
                let chunk_type = read_u32_le(bytes, offset + 4)?;
                let data_start = offset + 8;
                if chunk_len > total_len - data_start {
                    return Err(invalid("GLB chunk length extends past end of file"));
                }
                let data_end = data_start + chunk_len;
                match chunk_type {
                    CHUNK_JSON if json_slice.is_none() => {
                        json_slice = Some(&bytes[data_start..data_end])
                    }
                    CHUNK_BIN if bin_slice.is_none() => {
                        bin_slice = Some(&bytes[data_start..data_end])
                    }
                    _ => {}
                }
                offset = data_end;
            }
            let json_bytes = json_slice.ok_or_else(|| invalid("GLB missing JSON chunk"))?;
            if json_bytes.len() > MAX_JSON_BYTES {
                return Err(invalid("GLB JSON chunk exceeds 256 MiB limit"));
            }
            let root: Value = serde_json::from_slice(json_bytes)
                .map_err(|e| invalid(format!("invalid GLB JSON: {e}")))?;
            (root, bin_slice)
        }
        Format::Gltf => {
            if bytes.len() > MAX_JSON_BYTES {
                return Err(invalid("glTF JSON exceeds 256 MiB limit"));
            }
            let root: Value = serde_json::from_slice(bytes)
                .map_err(|e| invalid(format!("invalid glTF JSON: {e}")))?;
            (root, None)
        }
        _ => return Err(invalid("internal error: unexpected format in gltf::parse")),
    };

    if !root.is_object() {
        return Err(invalid("glTF root must be a JSON object"));
    }

    let mut scene = IoScene::default();

    // Inspect extensionsUsed and extensionsRequired before loading buffers.
    if let Some(used) = root.get("extensionsUsed").and_then(Value::as_array) {
        for ext in used {
            if let Some(name) = ext.as_str() {
                scene.extensions_used.push(name.to_owned());
                if !SUPPORTED_EXTENSIONS.contains(&name) {
                    scene.loss(
                        "extension_used",
                        name,
                        format!(
                            "extension {} is not implemented and may be ignored",
                            quoted(name)
                        ),
                    );
                }
            }
        }
    }
    if let Some(req) = root.get("extensionsRequired") {
        let list = req
            .as_array()
            .ok_or_else(|| invalid("extensionsRequired must be an array"))?;
        for ext in list {
            let name = ext
                .as_str()
                .ok_or_else(|| invalid("extensionsRequired entries must be strings"))?;
            scene.extensions_required.push(name.to_owned());
            if !SUPPORTED_EXTENSIONS.contains(&name) {
                return Err(Error::new(
                    Code::IoUnsupportedFeature,
                    "/file",
                    format!("glTF requires unsupported extension {}", quoted(name)),
                ));
            }
        }
    }

    // Record unsupported glTF features in loss_report.
    for (key, kind, msg) in [("cameras", "camera_omitted", "glTF cameras were omitted")] {
        if let Some(arr) = root.get(key).and_then(Value::as_array) {
            if !arr.is_empty() {
                scene.loss(kind, key, format!("{msg} ({})", arr.len()));
            }
        }
    }

    // Resolve all buffers (with strict containment for external URIs).
    let buffers_json = root
        .get("buffers")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut buffers: Vec<Vec<u8>> = Vec::with_capacity(buffers_json.len());
    for (bi, buf) in buffers_json.iter().enumerate() {
        let declared_len = optional_uint(buf, "byteLength")?
            .ok_or_else(|| invalid(format!("buffer {bi} missing byteLength")))?;
        if declared_len as u64 > MAX_FILE_BYTES {
            return Err(invalid(format!("buffer {bi} exceeds 1 GiB limit")));
        }
        let mut data = match buf.get("uri").and_then(Value::as_str) {
            Some(uri) if uri.starts_with("data:") => decode_data_uri(uri)?,
            Some(uri) => {
                let target = contain_path(base_dir, uri, "/file")?;
                read_file_bounded(&target, "/file")?
            }
            None => {
                if bi == 0 {
                    embedded_bin.unwrap_or(&[]).to_vec()
                } else {
                    return Err(invalid(format!(
                        "buffer {bi} has no URI and is not the GLB BIN chunk"
                    )));
                }
            }
        };
        if data.len() < declared_len {
            return Err(invalid(format!(
                "buffer {bi} is truncated: declared {declared_len} bytes, got {}",
                data.len()
            )));
        }
        data.truncate(declared_len);
        buffers.push(data);
    }

    // Validate external image URIs for containment even when images are metadata-only.
    if let Some(images) = root.get("images").and_then(Value::as_array) {
        for (ii, img) in images.iter().enumerate() {
            if let Some(uri) = img.get("uri").and_then(Value::as_str) {
                if !uri.starts_with("data:") {
                    let _ = contain_path(base_dir, uri, "/file")?;
                }
            }
            scene.loss(
                "texture_metadata_only",
                img.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&format!("image_{ii}")),
                "image texture bytes are not imported into scene materials",
            );
        }
    }

    let buffer_views = root
        .get("bufferViews")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let accessors = root
        .get("accessors")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let materials_json = root
        .get("materials")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let meshes_json = root
        .get("meshes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let nodes_json = root
        .get("nodes")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    // Materials.
    for (mi, m) in materials_json.iter().enumerate() {
        let name = m
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("material_{mi}"));
        let pbr = m.get("pbrMetallicRoughness").unwrap_or(&Value::Null);
        let base_color = read_f64_array::<4>(pbr.get("baseColorFactor"), [1.0, 1.0, 1.0, 1.0]);
        let metallic = pbr
            .get("metallicFactor")
            .and_then(Value::as_f64)
            .unwrap_or(1.0);
        let roughness = pbr
            .get("roughnessFactor")
            .and_then(Value::as_f64)
            .unwrap_or(1.0);
        if !base_color
            .iter()
            .chain([&metallic, &roughness])
            .all(|v| v.is_finite())
        {
            return Err(invalid(format!("material {mi} has a non-finite factor")));
        }
        scene.materials.push(IoMaterial {
            name,
            base_color,
            roughness,
            metallic,
        });
    }

    // Meshes: combine primitives of each glTF mesh into one IoMesh with exact position welding.
    for (mesh_idx, mesh_obj) in meshes_json.iter().enumerate() {
        let name = mesh_obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("mesh_{mesh_idx}"));
        let prims = mesh_obj
            .get("primitives")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut positions: Vec<[f64; 3]> = Vec::new();
        let mut weld_map: BTreeMap<[u64; 3], u32> = BTreeMap::new();
        let mut faces: Vec<Vec<u32>> = Vec::new();
        let mut corner_uvs: Vec<Vec<[f64; 2]>> = Vec::new();
        let mut corner_normals: Vec<Vec<[f64; 3]>> = Vec::new();
        let mut corner_colors: Vec<Vec<[f64; 4]>> = Vec::new();
        let mut face_materials: Vec<Option<usize>> = Vec::new();
        let mut any_uv = false;
        let mut any_normal = false;
        let mut any_color = false;
        let mut any_mat = false;

        let mut skin_weights: Vec<Vec<(u16, f64)>> = Vec::new();
        let mut any_skin = false;
        let target_names: Vec<String> = mesh_obj
            .get("extras")
            .and_then(|e| e.get("targetNames"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .enumerate()
                    .map(|(i, v)| {
                        v.as_str()
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .unwrap_or_else(|| format!("morph_{i}"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let default_weights: Vec<f64> = mesh_obj
            .get("weights")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(|v| v.as_f64().unwrap_or(0.0)).collect())
            .unwrap_or_default();
        let mut morph_deltas_per_target: Vec<Vec<[f64; 3]>> = Vec::new();

        for (pi, prim) in prims.iter().enumerate() {
            let mode = prim.get("mode").and_then(Value::as_u64).unwrap_or(4);
            if mode != 4 {
                scene.loss(
                    "primitive_mode_skipped",
                    format!("{name}#{pi}"),
                    format!("skipped non-triangle primitive mode {mode}"),
                );
                continue;
            }
            let attrs = prim
                .get("attributes")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    invalid(format!("mesh {mesh_idx} primitive {pi} missing attributes"))
                })?;
            let pos_idx = attr_index(attrs, "POSITION")?.ok_or_else(|| {
                invalid(format!("mesh {mesh_idx} primitive {pi} missing POSITION"))
            })?;
            let prim_pos =
                accessor(accessors, buffer_views, &buffers, pos_idx)?.vec_f64::<3>("POSITION")?;
            let count = prim_pos.len();
            if count == 0 {
                continue;
            }
            let prim_norm = match attr_index(attrs, "NORMAL")? {
                Some(idx) => {
                    let acc = accessor(accessors, buffer_views, &buffers, idx)?;
                    if acc.count != count {
                        return Err(invalid("NORMAL count does not match POSITION count"));
                    }
                    any_normal = true;
                    Some(acc.vec_f64::<3>("NORMAL")?)
                }
                None => None,
            };
            let prim_uv = match attr_index(attrs, "TEXCOORD_0")? {
                Some(idx) => {
                    let acc = accessor(accessors, buffer_views, &buffers, idx)?;
                    if acc.count != count {
                        return Err(invalid("TEXCOORD_0 count does not match POSITION count"));
                    }
                    any_uv = true;
                    Some(acc.vec_f64::<2>("TEXCOORD_0")?)
                }
                None => None,
            };
            let prim_color = match attr_index(attrs, "COLOR_0")? {
                Some(idx) => {
                    let acc = accessor(accessors, buffer_views, &buffers, idx)?;
                    if acc.count != count {
                        return Err(invalid("COLOR_0 count does not match POSITION count"));
                    }
                    any_color = true;
                    Some(acc.colors()?)
                }
                None => None,
            };
            let prim_j0 = match attr_index(attrs, "JOINTS_0")? {
                Some(idx) => {
                    let acc = accessor(accessors, buffer_views, &buffers, idx)?;
                    if acc.count != count {
                        return Err(invalid("JOINTS_0 count does not match POSITION count"));
                    }
                    Some(acc.joints_vec4("JOINTS_0")?)
                }
                None => None,
            };
            let prim_w0 = match attr_index(attrs, "WEIGHTS_0")? {
                Some(idx) => {
                    let acc = accessor(accessors, buffer_views, &buffers, idx)?;
                    if acc.count != count {
                        return Err(invalid("WEIGHTS_0 count does not match POSITION count"));
                    }
                    Some(acc.vec_f64::<4>("WEIGHTS_0")?)
                }
                None => None,
            };
            let prim_j1 = match attr_index(attrs, "JOINTS_1")? {
                Some(idx) => {
                    let acc = accessor(accessors, buffer_views, &buffers, idx)?;
                    if acc.count != count {
                        return Err(invalid("JOINTS_1 count does not match POSITION count"));
                    }
                    Some(acc.joints_vec4("JOINTS_1")?)
                }
                None => None,
            };
            let prim_w1 = match attr_index(attrs, "WEIGHTS_1")? {
                Some(idx) => {
                    let acc = accessor(accessors, buffer_views, &buffers, idx)?;
                    if acc.count != count {
                        return Err(invalid("WEIGHTS_1 count does not match POSITION count"));
                    }
                    Some(acc.vec_f64::<4>("WEIGHTS_1")?)
                }
                None => None,
            };
            let prim_skin: Option<Vec<Vec<(u16, f64)>>> = match (&prim_j0, &prim_w0) {
                (Some(j0), Some(w0)) => {
                    any_skin = true;
                    if skin_weights.len() < positions.len() {
                        skin_weights.resize(positions.len(), Vec::new());
                    }
                    let mut rows = Vec::with_capacity(count);
                    for vi in 0..count {
                        let mut inf = Vec::with_capacity(8);
                        for k in 0..4 {
                            if w0[vi][k] > 0.0 {
                                inf.push((j0[vi][k], w0[vi][k]));
                            }
                        }
                        if let (Some(j1), Some(w1)) = (&prim_j1, &prim_w1) {
                            for k in 0..4 {
                                if w1[vi][k] > 0.0 {
                                    inf.push((j1[vi][k], w1[vi][k]));
                                }
                            }
                        }
                        rows.push(inf);
                    }
                    Some(rows)
                }
                _ => None,
            };
            let mut prim_targets: Vec<Vec<[f64; 3]>> = Vec::new();
            if let Some(targets_arr) = prim.get("targets").and_then(Value::as_array) {
                for (ti, tobj) in targets_arr.iter().enumerate() {
                    if let Some(pos_t_idx) = tobj
                        .as_object()
                        .and_then(|m| attr_index(m, "POSITION").transpose())
                        .transpose()?
                    {
                        let acc = accessor(accessors, buffer_views, &buffers, pos_t_idx)?;
                        if acc.count != count {
                            return Err(invalid(format!(
                                "morph target {ti} POSITION count does not match mesh POSITION count"
                            )));
                        }
                        prim_targets.push(acc.vec_f64::<3>("target.POSITION")?);
                    } else {
                        scene.loss(
                            "morph_targets_omitted",
                            format!("{name}#{pi}"),
                            format!("morph target {ti} has no POSITION deltas and was omitted"),
                        );
                        prim_targets.push(vec![[0.0, 0.0, 0.0]; count]);
                    }
                }
                if morph_deltas_per_target.len() < prim_targets.len() {
                    morph_deltas_per_target
                        .resize(prim_targets.len(), vec![[0.0; 3]; positions.len()]);
                }
            }

            let indices = match optional_uint(prim, "indices")? {
                Some(idx) => accessor(accessors, buffer_views, &buffers, idx)?.indices()?,
                None => (0..count as u32).collect(),
            };
            if indices.len() / 3 + faces.len() > MAX_FACES {
                return Err(invalid(format!(
                    "mesh {name} exceeds face limit {MAX_FACES}"
                )));
            }
            let mat_idx = match optional_uint(prim, "material")? {
                Some(mi) if mi < scene.materials.len() => {
                    any_mat = true;
                    Some(mi)
                }
                Some(mi) => return Err(invalid(format!("material index {mi} out of bounds"))),
                None => None,
            };

            // Weld identical positions for static meshes; preserve exact vertex indexing for
            // skinned or morph-target meshes so attributes and accessor deltas match 1:1.
            let mut local_to_welded = Vec::with_capacity(count);
            let keep_unwelded = prim_skin.is_some() || !prim_targets.is_empty();
            for (vi, p) in prim_pos.iter().enumerate() {
                let wi = if keep_unwelded {
                    if positions.len() >= MAX_VERTICES {
                        return Err(invalid(format!(
                            "mesh {name} exceeds vertex limit {MAX_VERTICES}"
                        )));
                    }
                    let id = positions.len() as u32;
                    positions.push([norm_f64(p[0]), norm_f64(p[1]), norm_f64(p[2])]);
                    if any_skin {
                        skin_weights.push(
                            prim_skin
                                .as_ref()
                                .and_then(|s| s.get(vi).cloned())
                                .unwrap_or_default(),
                        );
                    }
                    for (ti, td) in morph_deltas_per_target.iter_mut().enumerate() {
                        td.push(
                            prim_targets
                                .get(ti)
                                .and_then(|rows| rows.get(vi).copied())
                                .unwrap_or([0.0, 0.0, 0.0]),
                        );
                    }
                    id
                } else {
                    let key = pos_key_f64(*p);
                    match weld_map.get(&key) {
                        Some(&existing) => existing,
                        None => {
                            if positions.len() >= MAX_VERTICES {
                                return Err(invalid(format!(
                                    "mesh {name} exceeds vertex limit {MAX_VERTICES}"
                                )));
                            }
                            let id = positions.len() as u32;
                            positions.push([norm_f64(p[0]), norm_f64(p[1]), norm_f64(p[2])]);
                            weld_map.insert(key, id);
                            if any_skin {
                                skin_weights.push(Vec::new());
                            }
                            for td in &mut morph_deltas_per_target {
                                td.push([0.0, 0.0, 0.0]);
                            }
                            id
                        }
                    }
                };
                local_to_welded.push(wi);
            }

            for tri in indices.chunks_exact(3) {
                let raw = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
                if raw.iter().any(|&i| i >= count) {
                    return Err(invalid("glTF triangle index out of bounds"));
                }
                let w = [
                    local_to_welded[raw[0]],
                    local_to_welded[raw[1]],
                    local_to_welded[raw[2]],
                ];
                if w[0] == w[1] || w[1] == w[2] || w[2] == w[0] {
                    scene.loss(
                        "degenerate_triangle_skipped",
                        &name,
                        "skipped degenerate triangle after position welding",
                    );
                    continue;
                }
                faces.push(w.to_vec());
                corner_uvs.push(match &prim_uv {
                    Some(uv) => vec![uv[raw[0]], uv[raw[1]], uv[raw[2]]],
                    None => vec![[0.0, 0.0]; 3],
                });
                corner_normals.push(match &prim_norm {
                    Some(n) => vec![n[raw[0]], n[raw[1]], n[raw[2]]],
                    None => vec![[0.0, 0.0, 0.0]; 3],
                });
                corner_colors.push(match &prim_color {
                    Some(c) => vec![c[raw[0]], c[raw[1]], c[raw[2]]],
                    None => vec![[1.0, 1.0, 1.0, 1.0]; 3],
                });
                face_materials.push(mat_idx);
            }
        }

        let morph_targets: Vec<IoMorphTarget> = morph_deltas_per_target
            .into_iter()
            .enumerate()
            .map(|(ti, deltas)| IoMorphTarget {
                name: target_names
                    .get(ti)
                    .cloned()
                    .unwrap_or_else(|| format!("morph_{ti}")),
                deltas,
                weight: default_weights.get(ti).copied().unwrap_or(0.0),
            })
            .collect();

        scene.meshes.push(IoMesh {
            name,
            positions,
            faces,
            corner_uvs: any_uv.then_some(corner_uvs),
            corner_normals: any_normal.then_some(corner_normals),
            corner_colors: any_color.then_some(corner_colors),
            face_materials: any_mat.then_some(face_materials),
            skin_weights: any_skin.then_some(skin_weights),
            morph_targets,
        });
    }

    // Node hierarchy validation (forest check + depth limit).
    let mut parent_of = vec![None::<usize>; nodes_json.len()];
    let mut children_of: Vec<Vec<usize>> = Vec::with_capacity(nodes_json.len());
    for (ni, node) in nodes_json.iter().enumerate() {
        let children = index_list(node, "children")?;
        for &ch in &children {
            if ch >= nodes_json.len() {
                return Err(invalid(format!("node child index {ch} out of bounds")));
            }
            if parent_of[ch].replace(ni).is_some() {
                return Err(invalid(format!("node {ch} has multiple parents")));
            }
        }
        children_of.push(children);
    }
    let roots: Vec<usize> = (0..nodes_json.len())
        .filter(|&i| parent_of[i].is_none())
        .collect();
    let mut reached = 0usize;
    let mut stack: Vec<(usize, usize)> = roots.iter().map(|&r| (r, 1)).collect();
    while let Some((ni, depth)) = stack.pop() {
        if depth > MAX_NODE_DEPTH {
            return Err(invalid(format!(
                "node hierarchy exceeds depth limit {MAX_NODE_DEPTH}"
            )));
        }
        reached += 1;
        for &ch in &children_of[ni] {
            stack.push((ch, depth + 1));
        }
    }
    if reached != nodes_json.len() {
        return Err(invalid("glTF node hierarchy contains a cycle"));
    }

    for (ni, node) in nodes_json.iter().enumerate() {
        let name = node
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("node_{ni}"));
        let mesh = match optional_uint(node, "mesh")? {
            Some(mi) if mi < scene.meshes.len() => Some(mi),
            Some(mi) => return Err(invalid(format!("node {ni} mesh index {mi} out of bounds"))),
            None => None,
        };
        let skin = optional_uint(node, "skin")?;
        let (translation, rotation, scale) = parse_node_trs(node, ni)?;
        scene.nodes.push(IoNode {
            name,
            parent: parent_of[ni],
            mesh,
            skin,
            translation,
            rotation,
            scale,
        });
    }

    if scene.nodes.is_empty() && !scene.meshes.is_empty() {
        for (mi, mesh) in scene.meshes.iter().enumerate() {
            scene.nodes.push(IoNode {
                name: mesh.name.clone(),
                parent: None,
                mesh: Some(mi),
                skin: None,
                translation: [0.0, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
            });
        }
    }

    // Parse skins.
    let mut skin_index_map: Vec<Option<usize>> = Vec::new();
    if let Some(skins_json) = root.get("skins").and_then(Value::as_array) {
        skin_index_map.reserve(skins_json.len());
        for (si, skin_obj) in skins_json.iter().enumerate() {
            let name = skin_obj
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("skin_{si}"));
            let joints = index_list(skin_obj, "joints")?;
            if joints.is_empty() {
                scene.loss(
                    "skin_omitted",
                    &name,
                    format!("skin {si} has empty joints array and was omitted"),
                );
                skin_index_map.push(None);
                continue;
            }
            for &j in &joints {
                if j >= scene.nodes.len() {
                    return Err(invalid(format!("skin {si} joint index {j} out of bounds")));
                }
            }
            let inverse_bind = match optional_uint(skin_obj, "inverseBindMatrices")? {
                Some(idx) => {
                    let acc = accessor(accessors, buffer_views, &buffers, idx)?;
                    if acc.count != joints.len() {
                        return Err(invalid(format!(
                            "skin {si} inverseBindMatrices count {} does not match joints count {}",
                            acc.count,
                            joints.len()
                        )));
                    }
                    acc.mat4_f64("inverseBindMatrices")?
                }
                None => vec![DMat4::IDENTITY.to_cols_array_2d(); joints.len()],
            };
            let new_idx = scene.skins.len();
            scene.skins.push(IoSkin {
                name,
                joints,
                inverse_bind,
            });
            skin_index_map.push(Some(new_idx));
        }
    }
    for (ni, node) in scene.nodes.iter_mut().enumerate() {
        if let Some(si) = node.skin {
            let &mapped = skin_index_map
                .get(si)
                .ok_or_else(|| invalid(format!("node {ni} skin index {si} out of bounds")))?;
            node.skin = mapped;
        }
    }

    // Parse animations (`LINEAR`, `STEP`, `CUBICSPLINE`).
    if let Some(anims_json) = root.get("animations").and_then(Value::as_array) {
        for (ai, anim_obj) in anims_json.iter().enumerate() {
            let name = anim_obj
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("anim_{ai}"));
            let samplers = anim_obj
                .get("samplers")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let channels_json = anim_obj
                .get("channels")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut channels = Vec::with_capacity(channels_json.len());
            for (ci, ch_obj) in channels_json.iter().enumerate() {
                let sampler_idx = optional_uint(ch_obj, "sampler")?.ok_or_else(|| {
                    invalid(format!("animation {ai} channel {ci} missing sampler"))
                })?;
                let sampler = samplers.get(sampler_idx).ok_or_else(|| {
                    invalid(format!(
                        "animation {ai} channel {ci} sampler {sampler_idx} out of bounds"
                    ))
                })?;
                let target = ch_obj
                    .get("target")
                    .and_then(Value::as_object)
                    .ok_or_else(|| {
                        invalid(format!("animation {ai} channel {ci} missing target"))
                    })?;
                let target_node = match target.get("node").and_then(Value::as_u64) {
                    Some(n) => {
                        let ni = usize::try_from(n).map_err(|_| invalid("node index overflow"))?;
                        if ni >= scene.nodes.len() {
                            return Err(invalid(format!(
                                "animation {ai} channel {ci} target node {ni} out of bounds"
                            )));
                        }
                        ni
                    }
                    None => continue,
                };
                let path = match target.get("path").and_then(Value::as_str) {
                    Some("translation") => IoAnimPath::Translation,
                    Some("rotation") => IoAnimPath::Rotation,
                    Some("scale") => IoAnimPath::Scale,
                    Some("weights") => IoAnimPath::Weights,
                    other => {
                        return Err(invalid(format!(
                            "animation {ai} channel {ci} unsupported path {:?}",
                            other
                        )));
                    }
                };
                let interpolation = match sampler
                    .get("interpolation")
                    .and_then(Value::as_str)
                    .unwrap_or("LINEAR")
                {
                    "LINEAR" => IoAnimInterp::Linear,
                    "STEP" => IoAnimInterp::Step,
                    "CUBICSPLINE" => IoAnimInterp::CubicSpline,
                    other => {
                        return Err(invalid(format!(
                            "animation {ai} sampler {sampler_idx} unsupported interpolation {other}"
                        )));
                    }
                };
                let in_idx = optional_uint(sampler, "input")?.ok_or_else(|| {
                    invalid(format!(
                        "animation {ai} sampler {sampler_idx} missing input"
                    ))
                })?;
                let out_idx = optional_uint(sampler, "output")?.ok_or_else(|| {
                    invalid(format!(
                        "animation {ai} sampler {sampler_idx} missing output"
                    ))
                })?;
                let in_acc = accessor(accessors, buffer_views, &buffers, in_idx)?;
                let times = in_acc.scalars_f64("animation.input")?;
                for w in times.windows(2) {
                    if w[1] < w[0] {
                        return Err(invalid(format!(
                            "animation {ai} sampler {sampler_idx} input times are not sorted"
                        )));
                    }
                }
                let out_acc = accessor(accessors, buffer_views, &buffers, out_idx)?;
                let (values, _value_stride) = match path {
                    IoAnimPath::Translation | IoAnimPath::Scale => {
                        let expected = if interpolation == IoAnimInterp::CubicSpline {
                            times.len() * 3
                        } else {
                            times.len()
                        };
                        if out_acc.count != expected {
                            return Err(invalid(format!(
                                "animation {ai} sampler {sampler_idx} output count {} != expected {expected}",
                                out_acc.count
                            )));
                        }
                        let flat: Vec<f64> = out_acc
                            .vec_f64::<3>("animation.output")?
                            .into_iter()
                            .flatten()
                            .collect();
                        (flat, 3)
                    }
                    IoAnimPath::Rotation => {
                        let expected = if interpolation == IoAnimInterp::CubicSpline {
                            times.len() * 3
                        } else {
                            times.len()
                        };
                        if out_acc.count != expected {
                            return Err(invalid(format!(
                                "animation {ai} sampler {sampler_idx} output count {} != expected {expected}",
                                out_acc.count
                            )));
                        }
                        let flat: Vec<f64> = out_acc
                            .vec_f64::<4>("animation.output")?
                            .into_iter()
                            .flatten()
                            .collect();
                        (flat, 4)
                    }
                    IoAnimPath::Weights => {
                        let vals = out_acc.scalars_f64("animation.weights")?;
                        let mult = if interpolation == IoAnimInterp::CubicSpline {
                            3usize
                        } else {
                            1usize
                        };
                        let mesh_idx = scene.nodes[target_node].mesh.ok_or_else(|| {
                            invalid(format!(
                                "animation {ai} channel {ci} weights target node {target_node} has no mesh"
                            ))
                        })?;
                        let target_count = scene.meshes[mesh_idx].morph_targets.len();
                        let expected = times
                            .len()
                            .checked_mul(mult)
                            .and_then(|n| n.checked_mul(target_count))
                            .ok_or_else(|| {
                                invalid(format!(
                                    "animation {ai} sampler {sampler_idx} weights count overflow"
                                ))
                            })?;
                        if target_count == 0 || vals.len() != expected {
                            return Err(invalid(format!(
                                "animation {ai} sampler {sampler_idx} weights count {} != expected {expected} ({} keys x {mult} x {target_count} targets)",
                                vals.len(),
                                times.len()
                            )));
                        }
                        (vals, target_count)
                    }
                };
                channels.push(IoAnimChannel {
                    target_node,
                    path,
                    interpolation,
                    times,
                    values,
                });
            }
            let mut events = Vec::new();
            if let Some(ev_arr) = anim_obj
                .get("extras")
                .and_then(|e| e.get("formora_events"))
                .and_then(Value::as_array)
            {
                if ev_arr.len() > 100_000 {
                    return Err(invalid(format!(
                        "animation {ai} has too many formora_events ({})",
                        ev_arr.len()
                    )));
                }
                for (ei, ev_obj) in ev_arr.iter().enumerate() {
                    let ev_name = ev_obj
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            invalid(format!(
                                "animation {ai} formora_events[{ei}] missing non-empty name"
                            ))
                        })?;
                    let from = ev_obj.get("from").and_then(Value::as_f64).ok_or_else(|| {
                        invalid(format!("animation {ai} formora_events[{ei}] missing from"))
                    })?;
                    let to = ev_obj.get("to").and_then(Value::as_f64).ok_or_else(|| {
                        invalid(format!("animation {ai} formora_events[{ei}] missing to"))
                    })?;
                    if !from.is_finite() || !to.is_finite() || from < 0.0 || to < from {
                        return Err(invalid(format!(
                            "animation {ai} formora_events[{ei}] has invalid interval [{from}, {to}]"
                        )));
                    }
                    events.push(IoAnimEvent {
                        name: ev_name.to_owned(),
                        from: norm_f64(from),
                        to: norm_f64(to),
                    });
                }
            }
            if channels.is_empty() {
                scene.loss(
                    "animation_omitted",
                    &name,
                    format!("animation {ai} has no channels and was omitted"),
                );
                continue;
            }
            scene.animations.push(IoAnimation {
                name,
                channels,
                events,
            });
        }
    }

    Ok(scene)
}

type NodeTrs = ([f64; 3], [f64; 4], [f64; 3]);

fn parse_node_trs(node: &Value, index: usize) -> Result<NodeTrs, Error> {
    if let Some(arr) = node.get("matrix").and_then(Value::as_array) {
        if arr.len() != 16 {
            return Err(invalid(format!(
                "node {index} matrix must have 16 elements"
            )));
        }
        let mut m = [0.0f64; 16];
        for (i, v) in arr.iter().enumerate() {
            let val = v
                .as_f64()
                .ok_or_else(|| invalid(format!("node {index} matrix[{i}] must be numeric")))?;
            if !val.is_finite() {
                return Err(invalid(format!("node {index} matrix[{i}] is not finite")));
            }
            m[i] = val;
        }
        let mat = DMat4::from_cols_array(&m);
        let det = mat.determinant();
        let col_lens_ok = [
            mat.x_axis.truncate(),
            mat.y_axis.truncate(),
            mat.z_axis.truncate(),
        ]
        .iter()
        .all(|v| v.length_squared().is_finite() && v.length_squared() > 1e-24);
        if !det.is_finite() || det.abs() <= 1e-12 || !col_lens_ok {
            return Err(invalid(format!(
                "node {index} matrix is singular or degenerate"
            )));
        }
        let (s, q, t) = mat.to_scale_rotation_translation();
        if !s.is_finite() || !q.is_finite() || !t.is_finite() {
            return Err(invalid(format!("node {index} matrix cannot be decomposed")));
        }
        return Ok((t.to_array(), q.normalize().to_array(), s.to_array()));
    }
    let t = read_f64_array::<3>(node.get("translation"), [0.0, 0.0, 0.0]);
    let r = read_f64_array::<4>(node.get("rotation"), [0.0, 0.0, 0.0, 1.0]);
    let s = read_f64_array::<3>(node.get("scale"), [1.0, 1.0, 1.0]);
    if !t.iter().chain(&r).chain(&s).all(|v| v.is_finite()) {
        return Err(invalid(format!(
            "node {index} transform has a non-finite value"
        )));
    }
    let q = DQuat::from_xyzw(r[0], r[1], r[2], r[3]);
    let r = if q.length_squared() > 1e-12 {
        q.normalize().to_array()
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    Ok((t, r, s))
}

fn optional_uint(obj: &Value, key: &str) -> Result<Option<usize>, Error> {
    obj.get(key)
        .map(|v| {
            v.as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| invalid(format!("{key} must be a non-negative integer")))
        })
        .transpose()
}

fn index_list(obj: &Value, key: &str) -> Result<Vec<usize>, Error> {
    let Some(arr) = obj.get(key).and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    arr.iter()
        .map(|v| {
            v.as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| invalid(format!("{key} entries must be non-negative integers")))
        })
        .collect()
}

fn attr_index(attrs: &serde_json::Map<String, Value>, name: &str) -> Result<Option<usize>, Error> {
    attrs
        .get(name)
        .map(|v| {
            v.as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| invalid(format!("{name} must be an accessor index")))
        })
        .transpose()
}

fn read_f64_array<const N: usize>(value: Option<&Value>, default: [f64; N]) -> [f64; N] {
    let Some(arr) = value.and_then(Value::as_array) else {
        return default;
    };
    if arr.len() < N {
        return default;
    }
    let mut out = default;
    for i in 0..N {
        if let Some(v) = arr[i].as_f64() {
            out[i] = v;
        }
    }
    out
}

struct Accessor<'a> {
    data: &'a [u8],
    count: usize,
    stride: usize,
    component_type: u64,
    components: usize,
    normalized: bool,
}

fn accessor<'a>(
    accessors: &[Value],
    buffer_views: &[Value],
    buffers: &'a [Vec<u8>],
    index: usize,
) -> Result<Accessor<'a>, Error> {
    let acc = accessors
        .get(index)
        .ok_or_else(|| invalid(format!("accessor {index} out of bounds")))?;
    if acc.get("sparse").is_some() {
        return Err(Error::new(
            Code::IoUnsupportedFeature,
            "/file",
            format!("sparse accessor {index} is not supported"),
        ));
    }
    let view_idx = optional_uint(acc, "bufferView")?
        .ok_or_else(|| invalid(format!("accessor {index} missing bufferView")))?;
    let view = buffer_views
        .get(view_idx)
        .ok_or_else(|| invalid(format!("bufferView {view_idx} out of bounds")))?;
    let buf_idx = optional_uint(view, "buffer")?.unwrap_or(0);
    let buf = buffers
        .get(buf_idx)
        .ok_or_else(|| invalid(format!("buffer {buf_idx} out of bounds")))?;
    let view_off = optional_uint(view, "byteOffset")?.unwrap_or(0);
    let view_len = optional_uint(view, "byteLength")?
        .ok_or_else(|| invalid(format!("bufferView {view_idx} missing byteLength")))?;
    let view_end = view_off
        .checked_add(view_len)
        .ok_or_else(|| invalid(format!("bufferView {view_idx} overflow")))?;
    let view_slice = buf
        .get(view_off..view_end)
        .ok_or_else(|| invalid(format!("bufferView {view_idx} exceeds buffer {buf_idx}")))?;

    let component_type = acc
        .get("componentType")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid(format!("accessor {index} missing componentType")))?;
    let comp_size = match component_type {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 | 5126 => 4,
        other => return Err(invalid(format!("unsupported componentType {other}"))),
    };
    let components = match acc.get("type").and_then(Value::as_str).unwrap_or("SCALAR") {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        "MAT4" => 16,
        other => return Err(invalid(format!("unsupported accessor type {other}"))),
    };
    let element = comp_size * components;
    let stride = optional_uint(view, "byteStride")?.unwrap_or(element);
    if stride < element {
        return Err(invalid(format!(
            "bufferView {view_idx} byteStride smaller than element"
        )));
    }
    let acc_off = optional_uint(acc, "byteOffset")?.unwrap_or(0);
    let count = optional_uint(acc, "count")?.unwrap_or(0);
    if count > MAX_VERTICES.saturating_mul(4) {
        return Err(invalid(format!(
            "accessor {index} count {count} exceeds limit"
        )));
    }
    let data = view_slice
        .get(acc_off..)
        .ok_or_else(|| invalid(format!("accessor {index} byteOffset exceeds bufferView")))?;
    if count > 0 {
        let needed = (count - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(element))
            .ok_or_else(|| invalid(format!("accessor {index} span overflow")))?;
        if needed > data.len() {
            return Err(invalid(format!("accessor {index} extends past bufferView")));
        }
    }
    Ok(Accessor {
        data,
        count,
        stride,
        component_type,
        components,
        normalized: acc
            .get("normalized")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

impl Accessor<'_> {
    fn vec_f64<const N: usize>(&self, name: &str) -> Result<Vec<[f64; N]>, Error> {
        if self.components != N {
            return Err(invalid(format!("{name} accessor must be VEC{N}")));
        }
        let size = match self.component_type {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            5125 | 5126 => 4,
            other => return Err(invalid(format!("unsupported componentType {other}"))),
        };
        let mut out = Vec::with_capacity(self.count);
        for i in 0..self.count {
            let mut val = [0.0f64; N];
            for (k, slot) in val.iter_mut().enumerate() {
                let off = i * self.stride + k * size;
                let v = match self.component_type {
                    5126 => f64::from(read_f32_le(self.data, off)?),
                    5121 => {
                        let b = f64::from(self.data[off]);
                        if self.normalized { b / 255.0 } else { b }
                    }
                    5120 => {
                        let b = f64::from(self.data[off] as i8);
                        if self.normalized {
                            (b / 127.0).max(-1.0)
                        } else {
                            b
                        }
                    }
                    5123 => {
                        let s = f64::from(read_u16_le(self.data, off)?);
                        if self.normalized { s / 65535.0 } else { s }
                    }
                    5122 => {
                        let s = f64::from(read_u16_le(self.data, off)? as i16);
                        if self.normalized {
                            (s / 32767.0).max(-1.0)
                        } else {
                            s
                        }
                    }
                    5125 => f64::from(read_u32_le(self.data, off)?),
                    other => return Err(invalid(format!("unsupported componentType {other}"))),
                };
                if !v.is_finite() {
                    return Err(invalid(format!("{name} contains non-finite value")));
                }
                *slot = norm_f64(v);
            }
            out.push(val);
        }
        Ok(out)
    }

    fn colors(&self) -> Result<Vec<[f64; 4]>, Error> {
        if self.components == 3 {
            Ok(self
                .vec_f64::<3>("COLOR_0")?
                .into_iter()
                .map(|c| [c[0], c[1], c[2], 1.0])
                .collect())
        } else {
            self.vec_f64::<4>("COLOR_0")
        }
    }

    fn indices(&self) -> Result<Vec<u32>, Error> {
        if self.components != 1 {
            return Err(invalid("index accessor must be SCALAR"));
        }
        let mut out = Vec::with_capacity(self.count);
        for i in 0..self.count {
            let off = i * self.stride;
            out.push(match self.component_type {
                5121 => u32::from(self.data[off]),
                5123 => u32::from(read_u16_le(self.data, off)?),
                5125 => read_u32_le(self.data, off)?,
                other => return Err(invalid(format!("unsupported index componentType {other}"))),
            });
        }
        Ok(out)
    }

    fn scalars_f64(&self, name: &str) -> Result<Vec<f64>, Error> {
        if self.components != 1 {
            return Err(invalid(format!("{name} accessor must be SCALAR")));
        }
        let mut out = Vec::with_capacity(self.count);
        for i in 0..self.count {
            let off = i * self.stride;
            let v = match self.component_type {
                5126 => f64::from(read_f32_le(self.data, off)?),
                5121 => {
                    let b = f64::from(self.data[off]);
                    if self.normalized { b / 255.0 } else { b }
                }
                5120 => {
                    let b = f64::from(self.data[off] as i8);
                    if self.normalized {
                        (b / 127.0).max(-1.0)
                    } else {
                        b
                    }
                }
                5123 => {
                    let s = f64::from(read_u16_le(self.data, off)?);
                    if self.normalized { s / 65535.0 } else { s }
                }
                5122 => {
                    let s = f64::from(read_u16_le(self.data, off)? as i16);
                    if self.normalized {
                        (s / 32767.0).max(-1.0)
                    } else {
                        s
                    }
                }
                other => return Err(invalid(format!("unsupported scalar componentType {other}"))),
            };
            if !v.is_finite() {
                return Err(invalid(format!("{name} contains non-finite value")));
            }
            out.push(norm_f64(v));
        }
        Ok(out)
    }

    fn joints_vec4(&self, name: &str) -> Result<Vec<[u16; 4]>, Error> {
        if self.components != 4 {
            return Err(invalid(format!("{name} accessor must be VEC4")));
        }
        let mut out = Vec::with_capacity(self.count);
        for i in 0..self.count {
            let mut j = [0u16; 4];
            for (k, slot) in j.iter_mut().enumerate() {
                *slot = match self.component_type {
                    5121 => u16::from(self.data[i * self.stride + k]),
                    5123 => read_u16_le(self.data, i * self.stride + k * 2)?,
                    other => {
                        return Err(invalid(format!("unsupported joint componentType {other}")));
                    }
                };
            }
            out.push(j);
        }
        Ok(out)
    }

    fn mat4_f64(&self, name: &str) -> Result<Vec<[[f64; 4]; 4]>, Error> {
        if self.components != 16 || self.component_type != 5126 {
            return Err(invalid(format!("{name} accessor must be MAT4 FLOAT")));
        }
        let mut out = Vec::with_capacity(self.count);
        for i in 0..self.count {
            let mut m = [[0.0_f64; 4]; 4];
            for (col, cslot) in m.iter_mut().enumerate() {
                for (row, rslot) in cslot.iter_mut().enumerate() {
                    let off = i * self.stride + (col * 4 + row) * 4;
                    let v = f64::from(read_f32_le(self.data, off)?);
                    if !v.is_finite() {
                        return Err(invalid(format!("{name} contains non-finite value")));
                    }
                    *rslot = norm_f64(v);
                }
            }
            out.push(m);
        }
        Ok(out)
    }
}

// ---- glTF 2.0 / GLB writer ----

fn pad4(buf: &mut Vec<u8>, byte: u8) {
    while buf.len() % 4 != 0 {
        buf.push(byte);
    }
}

fn push_f32(buf: &mut Vec<u8>, v: f64) {
    buf.extend_from_slice(&norm_f32(v as f32).to_le_bytes());
}

fn f32_key(v: f64) -> u32 {
    norm_f32(v as f32).to_bits()
}

fn build_gltf_document(
    io: &mut IoScene,
    bin_uri: Option<&str>,
) -> Result<(Value, Vec<u8>, usize), Error> {
    let mut bin: Vec<u8> = Vec::new();
    let mut buffer_views: Vec<Value> = Vec::new();
    let mut accessors: Vec<Value> = Vec::new();
    let mut meshes_json: Vec<Value> = Vec::new();
    let mut materials_json: Vec<Value> = Vec::new();
    let mut nodes_json: Vec<Value> = Vec::new();
    let mut total_triangles = 0usize;

    for mat in &io.materials {
        materials_json.push(json!({
            "name": mat.name,
            "pbrMetallicRoughness": {
                "baseColorFactor": mat.base_color.map(norm_f64),
                "metallicFactor": norm_f64(mat.metallic),
                "roughnessFactor": norm_f64(mat.roughness),
            }
        }));
    }

    let mut loss_items = std::mem::take(&mut io.loss_report);
    for mesh in &io.meshes {
        let (positions, tris, uvs, normals, colors, face_mats) =
            triangulate_io_mesh(mesh, &mut loss_items)?;
        total_triangles += tris.len();

        // Group triangles by material slot deterministically.
        let mut by_mat: BTreeMap<Option<usize>, Vec<usize>> = BTreeMap::new();
        for ti in 0..tris.len() {
            let m = face_mats
                .as_ref()
                .and_then(|fm| fm.get(ti).copied().flatten());
            by_mat.entry(m).or_default().push(ti);
        }
        if by_mat.is_empty() {
            by_mat.insert(None, Vec::new());
        }

        let has_skin = mesh.skin_weights.is_some();
        let has_morph = !mesh.morph_targets.is_empty();
        let any_gt4 = mesh
            .skin_weights
            .as_ref()
            .map(|rows| rows.iter().any(|r| r.len() > 4))
            .unwrap_or(false);

        let mut primitives = Vec::new();
        for (mat_opt, tri_indices) in by_mat {
            if tri_indices.is_empty() {
                continue;
            }
            type Key = (
                [u32; 3],
                Option<[u32; 3]>,
                Option<[u32; 2]>,
                Option<[u32; 4]>,
                Option<u32>,
            );
            let mut vert_map: BTreeMap<Key, u32> = BTreeMap::new();
            let mut out_pos: Vec<[f64; 3]> = Vec::new();
            let mut out_norm: Vec<[f64; 3]> = Vec::new();
            let mut out_uv: Vec<[f64; 2]> = Vec::new();
            let mut out_col: Vec<[f64; 4]> = Vec::new();
            let mut out_src_vi: Vec<u32> = Vec::new();
            let mut out_idx: Vec<u32> = Vec::with_capacity(tri_indices.len() * 3);

            for ti in tri_indices {
                let tri = tris[ti];
                for (c, &src_vi) in tri.iter().enumerate() {
                    let p = positions[src_vi as usize];
                    let n_opt = normals.as_ref().map(|ns| normalize_vec3(ns[ti][c]));
                    let u_opt = uvs.as_ref().map(|us| us[ti][c]);
                    let col_opt = colors.as_ref().map(|cs| cs[ti][c]);
                    let key: Key = (
                        [f32_key(p[0]), f32_key(p[1]), f32_key(p[2])],
                        n_opt.map(|n| [f32_key(n[0]), f32_key(n[1]), f32_key(n[2])]),
                        u_opt.map(|u| [f32_key(u[0]), f32_key(u[1])]),
                        col_opt.map(|col| {
                            [
                                f32_key(col[0]),
                                f32_key(col[1]),
                                f32_key(col[2]),
                                f32_key(col[3]),
                            ]
                        }),
                        (has_skin || has_morph).then_some(src_vi),
                    );
                    let idx = match vert_map.get(&key) {
                        Some(&existing) => existing,
                        None => {
                            let id = out_pos.len() as u32;
                            out_pos.push(p);
                            out_src_vi.push(src_vi);
                            if let Some(n) = n_opt {
                                out_norm.push(n);
                            }
                            if let Some(u) = u_opt {
                                out_uv.push(u);
                            }
                            if let Some(col) = col_opt {
                                out_col.push(col);
                            }
                            vert_map.insert(key, id);
                            id
                        }
                    };
                    out_idx.push(idx);
                }
            }

            // POSITION bufferView & accessor (with required min/max).
            pad4(&mut bin, 0);
            let pos_off = bin.len();
            let mut bmin = [f32::INFINITY; 3];
            let mut bmax = [f32::NEG_INFINITY; 3];
            for p in &out_pos {
                let pf = [
                    norm_f32(p[0] as f32),
                    norm_f32(p[1] as f32),
                    norm_f32(p[2] as f32),
                ];
                for k in 0..3 {
                    bmin[k] = bmin[k].min(pf[k]);
                    bmax[k] = bmax[k].max(pf[k]);
                    bin.extend_from_slice(&pf[k].to_le_bytes());
                }
            }
            let pos_bv = buffer_views.len();
            buffer_views.push(json!({
                "buffer": 0,
                "byteOffset": pos_off,
                "byteLength": out_pos.len() * 12,
                "target": 34962
            }));
            let pos_acc = accessors.len();
            accessors.push(json!({
                "bufferView": pos_bv,
                "componentType": 5126,
                "count": out_pos.len(),
                "type": "VEC3",
                "min": bmin.map(f64::from),
                "max": bmax.map(f64::from),
            }));
            let mut attrs = serde_json::Map::new();
            attrs.insert("POSITION".into(), json!(pos_acc));

            if !out_norm.is_empty() {
                pad4(&mut bin, 0);
                let off = bin.len();
                for n in &out_norm {
                    push_f32(&mut bin, n[0]);
                    push_f32(&mut bin, n[1]);
                    push_f32(&mut bin, n[2]);
                }
                let bv = buffer_views.len();
                buffer_views.push(json!({
                    "buffer": 0,
                    "byteOffset": off,
                    "byteLength": out_norm.len() * 12,
                    "target": 34962
                }));
                let acc = accessors.len();
                accessors.push(json!({
                    "bufferView": bv,
                    "componentType": 5126,
                    "count": out_norm.len(),
                    "type": "VEC3"
                }));
                attrs.insert("NORMAL".into(), json!(acc));
            }
            if !out_uv.is_empty() {
                pad4(&mut bin, 0);
                let off = bin.len();
                for u in &out_uv {
                    push_f32(&mut bin, u[0]);
                    push_f32(&mut bin, u[1]);
                }
                let bv = buffer_views.len();
                buffer_views.push(json!({
                    "buffer": 0,
                    "byteOffset": off,
                    "byteLength": out_uv.len() * 8,
                    "target": 34962
                }));
                let acc = accessors.len();
                accessors.push(json!({
                    "bufferView": bv,
                    "componentType": 5126,
                    "count": out_uv.len(),
                    "type": "VEC2"
                }));
                attrs.insert("TEXCOORD_0".into(), json!(acc));
            }
            if !out_col.is_empty() {
                pad4(&mut bin, 0);
                let off = bin.len();
                for col in &out_col {
                    push_f32(&mut bin, col[0]);
                    push_f32(&mut bin, col[1]);
                    push_f32(&mut bin, col[2]);
                    push_f32(&mut bin, col[3]);
                }
                let bv = buffer_views.len();
                buffer_views.push(json!({
                    "buffer": 0,
                    "byteOffset": off,
                    "byteLength": out_col.len() * 16,
                    "target": 34962
                }));
                let acc = accessors.len();
                accessors.push(json!({
                    "bufferView": bv,
                    "componentType": 5126,
                    "count": out_col.len(),
                    "type": "VEC4"
                }));
                attrs.insert("COLOR_0".into(), json!(acc));
            }

            if let Some(ref sw) = mesh.skin_weights {
                // JOINTS_0 (UNSIGNED_SHORT VEC4) and WEIGHTS_0 (FLOAT VEC4)
                pad4(&mut bin, 0);
                let j0_off = bin.len();
                for &src_vi in &out_src_vi {
                    let row = sw.get(src_vi as usize).map(Vec::as_slice).unwrap_or(&[]);
                    for k in 0..4 {
                        let ji = row.get(k).map_or(0u16, |&(j, _)| j);
                        bin.extend_from_slice(&ji.to_le_bytes());
                    }
                }
                let j0_bv = buffer_views.len();
                buffer_views.push(json!({
                    "buffer": 0,
                    "byteOffset": j0_off,
                    "byteLength": out_src_vi.len() * 8,
                    "target": 34962
                }));
                let j0_acc = accessors.len();
                accessors.push(json!({
                    "bufferView": j0_bv,
                    "componentType": 5123,
                    "count": out_src_vi.len(),
                    "type": "VEC4"
                }));
                attrs.insert("JOINTS_0".into(), json!(j0_acc));

                pad4(&mut bin, 0);
                let w0_off = bin.len();
                for &src_vi in &out_src_vi {
                    let row = sw.get(src_vi as usize).map(Vec::as_slice).unwrap_or(&[]);
                    for k in 0..4 {
                        let w = row.get(k).map_or(0.0, |&(_, w)| w);
                        push_f32(&mut bin, w);
                    }
                }
                let w0_bv = buffer_views.len();
                buffer_views.push(json!({
                    "buffer": 0,
                    "byteOffset": w0_off,
                    "byteLength": out_src_vi.len() * 16,
                    "target": 34962
                }));
                let w0_acc = accessors.len();
                accessors.push(json!({
                    "bufferView": w0_bv,
                    "componentType": 5126,
                    "count": out_src_vi.len(),
                    "type": "VEC4"
                }));
                attrs.insert("WEIGHTS_0".into(), json!(w0_acc));

                if any_gt4 {
                    pad4(&mut bin, 0);
                    let j1_off = bin.len();
                    for &src_vi in &out_src_vi {
                        let row = sw.get(src_vi as usize).map(Vec::as_slice).unwrap_or(&[]);
                        for k in 4..8 {
                            let ji = row.get(k).map_or(0u16, |&(j, _)| j);
                            bin.extend_from_slice(&ji.to_le_bytes());
                        }
                    }
                    let j1_bv = buffer_views.len();
                    buffer_views.push(json!({
                        "buffer": 0,
                        "byteOffset": j1_off,
                        "byteLength": out_src_vi.len() * 8,
                        "target": 34962
                    }));
                    let j1_acc = accessors.len();
                    accessors.push(json!({
                        "bufferView": j1_bv,
                        "componentType": 5123,
                        "count": out_src_vi.len(),
                        "type": "VEC4"
                    }));
                    attrs.insert("JOINTS_1".into(), json!(j1_acc));

                    pad4(&mut bin, 0);
                    let w1_off = bin.len();
                    for &src_vi in &out_src_vi {
                        let row = sw.get(src_vi as usize).map(Vec::as_slice).unwrap_or(&[]);
                        for k in 4..8 {
                            let w = row.get(k).map_or(0.0, |&(_, w)| w);
                            push_f32(&mut bin, w);
                        }
                    }
                    let w1_bv = buffer_views.len();
                    buffer_views.push(json!({
                        "buffer": 0,
                        "byteOffset": w1_off,
                        "byteLength": out_src_vi.len() * 16,
                        "target": 34962
                    }));
                    let w1_acc = accessors.len();
                    accessors.push(json!({
                        "bufferView": w1_bv,
                        "componentType": 5126,
                        "count": out_src_vi.len(),
                        "type": "VEC4"
                    }));
                    attrs.insert("WEIGHTS_1".into(), json!(w1_acc));
                }
            }

            // Indices bufferView & accessor (u32 LE).
            pad4(&mut bin, 0);
            let idx_off = bin.len();
            for &i in &out_idx {
                bin.extend_from_slice(&i.to_le_bytes());
            }
            let idx_bv = buffer_views.len();
            buffer_views.push(json!({
                "buffer": 0,
                "byteOffset": idx_off,
                "byteLength": out_idx.len() * 4,
                "target": 34963
            }));
            let idx_acc = accessors.len();
            accessors.push(json!({
                "bufferView": idx_bv,
                "componentType": 5125,
                "count": out_idx.len(),
                "type": "SCALAR"
            }));

            let mut prim = serde_json::Map::new();
            prim.insert("attributes".into(), Value::Object(attrs));
            prim.insert("indices".into(), json!(idx_acc));
            if let Some(mi) = mat_opt {
                prim.insert("material".into(), json!(mi));
            }
            if !mesh.morph_targets.is_empty() {
                let mut targets_arr = Vec::with_capacity(mesh.morph_targets.len());
                for mt in &mesh.morph_targets {
                    pad4(&mut bin, 0);
                    let off = bin.len();
                    let mut dmin = [f32::INFINITY; 3];
                    let mut dmax = [f32::NEG_INFINITY; 3];
                    for &src_vi in &out_src_vi {
                        let d = mt.deltas.get(src_vi as usize).copied().unwrap_or([0.0; 3]);
                        let df = [
                            norm_f32(d[0] as f32),
                            norm_f32(d[1] as f32),
                            norm_f32(d[2] as f32),
                        ];
                        for k in 0..3 {
                            dmin[k] = dmin[k].min(df[k]);
                            dmax[k] = dmax[k].max(df[k]);
                            bin.extend_from_slice(&df[k].to_le_bytes());
                        }
                    }
                    let bv = buffer_views.len();
                    buffer_views.push(json!({
                        "buffer": 0,
                        "byteOffset": off,
                        "byteLength": out_src_vi.len() * 12,
                        "target": 34962
                    }));
                    let acc = accessors.len();
                    accessors.push(json!({
                        "bufferView": bv,
                        "componentType": 5126,
                        "count": out_src_vi.len(),
                        "type": "VEC3",
                        "min": dmin.map(f64::from),
                        "max": dmax.map(f64::from),
                    }));
                    targets_arr.push(json!({"POSITION": acc}));
                }
                prim.insert("targets".into(), Value::Array(targets_arr));
            }
            primitives.push(Value::Object(prim));
        }

        let mut mesh_obj = serde_json::Map::new();
        mesh_obj.insert("name".into(), json!(mesh.name));
        mesh_obj.insert("primitives".into(), Value::Array(primitives));
        if !mesh.morph_targets.is_empty() {
            let weights: Vec<f64> = mesh
                .morph_targets
                .iter()
                .map(|t| norm_f64(t.weight))
                .collect();
            let tnames: Vec<&str> = mesh.morph_targets.iter().map(|t| t.name.as_str()).collect();
            mesh_obj.insert("weights".into(), json!(weights));
            mesh_obj.insert("extras".into(), json!({"targetNames": tnames}));
        }
        meshes_json.push(Value::Object(mesh_obj));
    }
    io.loss_report = loss_items;

    // Build node children lists deterministically.
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); io.nodes.len()];
    let mut roots: Vec<usize> = Vec::new();
    for (ni, node) in io.nodes.iter().enumerate() {
        match node.parent {
            Some(p) if p < io.nodes.len() => children[p].push(ni),
            _ => roots.push(ni),
        }
    }
    for (ni, node) in io.nodes.iter().enumerate() {
        let mut obj = serde_json::Map::new();
        obj.insert("name".into(), json!(node.name));
        if let Some(mi) = node.mesh {
            obj.insert("mesh".into(), json!(mi));
        }
        if let Some(si) = node.skin {
            obj.insert("skin".into(), json!(si));
        }
        if node.translation != [0.0, 0.0, 0.0] {
            obj.insert("translation".into(), json!(node.translation.map(norm_f64)));
        }
        let q = DQuat::from_xyzw(
            node.rotation[0],
            node.rotation[1],
            node.rotation[2],
            node.rotation[3],
        )
        .normalize();
        if (q.x != 0.0 || q.y != 0.0 || q.z != 0.0 || (q.w - 1.0).abs() > 1e-12) && q.is_finite() {
            obj.insert("rotation".into(), json!(q.to_array().map(norm_f64)));
        }
        if node.scale != [1.0, 1.0, 1.0] {
            obj.insert("scale".into(), json!(node.scale.map(norm_f64)));
        }
        if !children[ni].is_empty() {
            obj.insert("children".into(), json!(children[ni]));
        }
        nodes_json.push(Value::Object(obj));
    }

    // Write skins (joints + inverseBindMatrices).
    let mut skins_json: Vec<Value> = Vec::new();
    for skin in &io.skins {
        pad4(&mut bin, 0);
        let ibm_off = bin.len();
        for mat in &skin.inverse_bind {
            for col in mat {
                for &v in col {
                    push_f32(&mut bin, v);
                }
            }
        }
        let ibm_bv = buffer_views.len();
        buffer_views.push(json!({
            "buffer": 0,
            "byteOffset": ibm_off,
            "byteLength": skin.inverse_bind.len() * 64
        }));
        let ibm_acc = accessors.len();
        accessors.push(json!({
            "bufferView": ibm_bv,
            "componentType": 5126,
            "count": skin.inverse_bind.len(),
            "type": "MAT4"
        }));
        skins_json.push(json!({
            "name": skin.name,
            "inverseBindMatrices": ibm_acc,
            "joints": skin.joints
        }));
    }

    // Write animations (`LINEAR`, `STEP`, `CUBICSPLINE`).
    let mut animations_json: Vec<Value> = Vec::new();
    for anim in &io.animations {
        let mut samplers_json = Vec::with_capacity(anim.channels.len());
        let mut channels_json = Vec::with_capacity(anim.channels.len());
        for ch in &anim.channels {
            if ch.times.is_empty() {
                continue;
            }
            pad4(&mut bin, 0);
            let t_off = bin.len();
            let mut t_min = f32::INFINITY;
            let mut t_max = f32::NEG_INFINITY;
            for &t in &ch.times {
                let tf = norm_f32(t as f32);
                t_min = t_min.min(tf);
                t_max = t_max.max(tf);
                bin.extend_from_slice(&tf.to_le_bytes());
            }
            let t_bv = buffer_views.len();
            buffer_views.push(json!({
                "buffer": 0,
                "byteOffset": t_off,
                "byteLength": ch.times.len() * 4
            }));
            let t_acc = accessors.len();
            accessors.push(json!({
                "bufferView": t_bv,
                "componentType": 5126,
                "count": ch.times.len(),
                "type": "SCALAR",
                "min": [f64::from(t_min)],
                "max": [f64::from(t_max)]
            }));

            pad4(&mut bin, 0);
            let v_off = bin.len();
            for &v in &ch.values {
                push_f32(&mut bin, v);
            }
            let (out_type, out_count, path_str) = match ch.path {
                IoAnimPath::Translation => ("VEC3", ch.values.len() / 3, "translation"),
                IoAnimPath::Rotation => ("VEC4", ch.values.len() / 4, "rotation"),
                IoAnimPath::Scale => ("VEC3", ch.values.len() / 3, "scale"),
                IoAnimPath::Weights => ("SCALAR", ch.values.len(), "weights"),
            };
            let v_bv = buffer_views.len();
            buffer_views.push(json!({
                "buffer": 0,
                "byteOffset": v_off,
                "byteLength": ch.values.len() * 4
            }));
            let v_acc = accessors.len();
            accessors.push(json!({
                "bufferView": v_bv,
                "componentType": 5126,
                "count": out_count,
                "type": out_type
            }));
            let interp_str = match ch.interpolation {
                IoAnimInterp::Linear => "LINEAR",
                IoAnimInterp::Step => "STEP",
                IoAnimInterp::CubicSpline => "CUBICSPLINE",
            };
            let s_idx = samplers_json.len();
            samplers_json.push(json!({
                "input": t_acc,
                "interpolation": interp_str,
                "output": v_acc
            }));
            channels_json.push(json!({
                "sampler": s_idx,
                "target": {"node": ch.target_node, "path": path_str}
            }));
        }
        let mut anim_obj = serde_json::Map::new();
        anim_obj.insert("name".into(), json!(anim.name));
        anim_obj.insert("samplers".into(), Value::Array(samplers_json));
        anim_obj.insert("channels".into(), Value::Array(channels_json));
        if !anim.events.is_empty() {
            let ev_json: Vec<Value> = anim
                .events
                .iter()
                .map(|e| {
                    json!({
                        "name": e.name,
                        "from": norm_f64(e.from),
                        "to": norm_f64(e.to),
                    })
                })
                .collect();
            anim_obj.insert("extras".into(), json!({"formora_events": ev_json}));
        }
        animations_json.push(Value::Object(anim_obj));
    }

    pad4(&mut bin, 0);
    let mut buf_obj = serde_json::Map::new();
    buf_obj.insert("byteLength".into(), json!(bin.len()));
    if let Some(uri) = bin_uri {
        buf_obj.insert("uri".into(), json!(uri));
    }

    let mut root = serde_json::Map::new();
    root.insert(
        "asset".into(),
        json!({"version": "2.0", "generator": "formora-io"}),
    );
    root.insert("scene".into(), json!(0));
    root.insert("scenes".into(), json!([{"nodes": roots}]));
    root.insert("nodes".into(), Value::Array(nodes_json));
    if !meshes_json.is_empty() {
        root.insert("meshes".into(), Value::Array(meshes_json));
    }
    if !skins_json.is_empty() {
        root.insert("skins".into(), Value::Array(skins_json));
    }
    if !animations_json.is_empty() {
        root.insert("animations".into(), Value::Array(animations_json));
    }
    if !materials_json.is_empty() {
        root.insert("materials".into(), Value::Array(materials_json));
    }
    if !accessors.is_empty() {
        root.insert("accessors".into(), Value::Array(accessors));
    }
    if !buffer_views.is_empty() {
        root.insert("bufferViews".into(), Value::Array(buffer_views));
    }
    root.insert("buffers".into(), json!([Value::Object(buf_obj)]));

    Ok((Value::Object(root), bin, total_triangles))
}

pub(crate) fn write_glb(io: &mut IoScene) -> Result<(Vec<u8>, usize), Error> {
    let (root, mut bin, tris) = build_gltf_document(io, None)?;
    let mut json_bytes = serde_json::to_vec(&root)
        .map_err(|e| Error::new(Code::IoInvalidFile, "/output", e.to_string()))?;
    pad4(&mut json_bytes, b' ');
    pad4(&mut bin, 0);

    let bin_chunk_len = if bin.is_empty() { 0 } else { 8 + bin.len() };
    let total_len = 12 + 8 + json_bytes.len() + bin_chunk_len;
    let total_u32 = u32::try_from(total_len)
        .map_err(|_| Error::new(Code::IoInvalidFile, "/output", "GLB exceeds 4 GiB limit"))?;

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
    out.extend_from_slice(&GLB_VERSION.to_le_bytes());
    out.extend_from_slice(&total_u32.to_le_bytes());
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&CHUNK_JSON.to_le_bytes());
    out.extend_from_slice(&json_bytes);
    if !bin.is_empty() {
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(&CHUNK_BIN.to_le_bytes());
        out.extend_from_slice(&bin);
    }
    Ok((out, tris))
}

pub(crate) fn write_gltf(
    io: &mut IoScene,
    bin_name: &str,
) -> Result<(Vec<u8>, Vec<u8>, usize), Error> {
    let (root, bin, tris) = build_gltf_document(io, Some(bin_name))?;
    let json_bytes = serde_json::to_vec_pretty(&root)
        .map_err(|e| Error::new(Code::IoInvalidFile, "/output", e.to_string()))?;
    Ok((json_bytes, bin, tris))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_glb(json_val: &Value, bin: &[u8]) -> Vec<u8> {
        let mut jb = serde_json::to_vec(json_val).unwrap();
        pad4(&mut jb, b' ');
        let mut bb = bin.to_vec();
        pad4(&mut bb, 0);
        let bin_len = if bb.is_empty() { 0 } else { 8 + bb.len() };
        let total = 12 + 8 + jb.len() + bin_len;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        out.extend_from_slice(&GLB_VERSION.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(jb.len() as u32).to_le_bytes());
        out.extend_from_slice(&CHUNK_JSON.to_le_bytes());
        out.extend_from_slice(&jb);
        if !bb.is_empty() {
            out.extend_from_slice(&(bb.len() as u32).to_le_bytes());
            out.extend_from_slice(&CHUNK_BIN.to_le_bytes());
            out.extend_from_slice(&bb);
        }
        out
    }

    #[test]
    fn base64_and_data_uri_edge_cases() {
        assert_eq!(
            decode_data_uri("data:application/octet-stream;base64,YQ==").unwrap(),
            b"a"
        );
        assert_eq!(
            decode_data_uri("data:application/octet-stream;base64,YWI=").unwrap(),
            b"ab"
        );
        assert_eq!(
            decode_data_uri("data:application/octet-stream;base64,YWJj").unwrap(),
            b"abc"
        );
        assert!(decode_data_uri("data:no-comma").is_err());
        assert!(decode_data_uri("data:text/plain,abc").is_err());
        assert!(decode_data_uri("data:a;base64,abc").is_err());
        assert!(decode_data_uri("data:a;base64,ab=c").is_err());
        assert!(decode_data_uri("data:a;base64,a==b").is_err());
        assert!(decode_data_uri("data:a;base64,@@@@").is_err());
        assert!(decode_data_uri("data:a;base64,AA@@").is_err());
        assert!(decode_data_uri("data:a;base64,AAA@").is_err());
        assert!(decode_data_uri("data:a;base64,AAA=AAAA").is_err());
        assert!(decode_data_uri("data:a;base64,AA==AAAA").is_err());
    }

    #[test]
    fn glb_header_and_chunk_validation() {
        let p = Path::new("t.glb");
        assert!(parse(p, &[0u8; 4], Format::Glb).is_err());
        assert!(parse(p, &[0u8; 12], Format::Glb).is_err());
        let mut bad_ver = vec![0u8; 12];
        bad_ver[0..4].copy_from_slice(&GLB_MAGIC.to_le_bytes());
        bad_ver[4..8].copy_from_slice(&1u32.to_le_bytes());
        bad_ver[8..12].copy_from_slice(&12u32.to_le_bytes());
        assert!(parse(p, &bad_ver, Format::Glb).is_err());

        let mut bad_len = bad_ver.clone();
        bad_len[4..8].copy_from_slice(&2u32.to_le_bytes());
        bad_len[8..12].copy_from_slice(&8u32.to_le_bytes());
        assert!(parse(p, &bad_len, Format::Glb).is_err());

        let mut bad_chunk_hdr = bad_ver.clone();
        bad_chunk_hdr[4..8].copy_from_slice(&2u32.to_le_bytes());
        bad_chunk_hdr[8..12].copy_from_slice(&16u32.to_le_bytes());
        bad_chunk_hdr.extend_from_slice(&[0u8; 4]);
        assert!(parse(p, &bad_chunk_hdr, Format::Glb).is_err());

        let mut bad_chunk_len = bad_ver.clone();
        bad_chunk_len[4..8].copy_from_slice(&2u32.to_le_bytes());
        bad_chunk_len[8..12].copy_from_slice(&24u32.to_le_bytes());
        bad_chunk_len.extend_from_slice(&100u32.to_le_bytes());
        bad_chunk_len.extend_from_slice(&CHUNK_JSON.to_le_bytes());
        bad_chunk_len.extend_from_slice(&[0u8; 4]);
        assert!(parse(p, &bad_chunk_len, Format::Glb).is_err());

        let mut no_json = bad_ver.clone();
        no_json[4..8].copy_from_slice(&2u32.to_le_bytes());
        no_json[8..12].copy_from_slice(&24u32.to_le_bytes());
        no_json.extend_from_slice(&4u32.to_le_bytes());
        no_json.extend_from_slice(&CHUNK_BIN.to_le_bytes());
        no_json.extend_from_slice(&[0u8; 4]);
        assert!(parse(p, &no_json, Format::Glb).is_err());

        assert!(parse(p, b"[]", Format::Gltf).is_err());
        assert!(parse(p, b"{bad", Format::Gltf).is_err());
        assert!(parse(p, b"{}", Format::Obj).is_err());
    }

    #[test]
    fn gltf_component_types_errors_and_hierarchy_validation() {
        let p = Path::new("t.glb");
        let mut bin = Vec::new();
        for v in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        bin.extend_from_slice(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0]);
        for idx in [0u16, 1, 2, 0] {
            bin.extend_from_slice(&idx.to_le_bytes());
        }
        bin.extend_from_slice(&[0u8, 1, 2, 0]);
        bin.extend_from_slice(&[0, 0, 127, 0, 0, 127, 0, 0, 127, 0, 0, 0]);
        for u in [0i16, 0, 32767, 0, 0, 32767] {
            bin.extend_from_slice(&u.to_le_bytes());
        }
        for u in [0u16, 0, 65535, 0, 0, 65535] {
            bin.extend_from_slice(&u.to_le_bytes());
        }
        for idx in [0u32, 1, 2] {
            bin.extend_from_slice(&idx.to_le_bytes());
        }
        let doc = json!({
            "asset": {"version": "2.0"},
            "buffers": [{"byteLength": bin.len()}],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 12},
                {"buffer": 0, "byteOffset": 48, "byteLength": 6},
                {"buffer": 0, "byteOffset": 56, "byteLength": 3},
                {"buffer": 0, "byteOffset": 60, "byteLength": 9},
                {"buffer": 0, "byteOffset": 72, "byteLength": 12},
                {"buffer": 0, "byteOffset": 84, "byteLength": 12},
                {"buffer": 0, "byteOffset": 96, "byteLength": 12}
            ],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5121, "normalized": true, "count": 3, "type": "VEC3"},
                {"bufferView": 2, "componentType": 5123, "count": 3, "type": "SCALAR"},
                {"bufferView": 3, "componentType": 5121, "count": 3, "type": "SCALAR"},
                {"bufferView": 4, "componentType": 5120, "normalized": true, "count": 3, "type": "VEC3"},
                {"bufferView": 5, "componentType": 5122, "normalized": true, "count": 3, "type": "VEC2"},
                {"bufferView": 6, "componentType": 5123, "normalized": true, "count": 3, "type": "VEC2"},
                {"bufferView": 7, "componentType": 5125, "count": 3, "type": "SCALAR"}
            ],
            "materials": [{"name": "m0", "pbrMetallicRoughness": {"baseColorFactor": [1,0,0,1], "metallicFactor": 0.5, "roughnessFactor": 0.5}}],
            "meshes": [{
                "name": "m",
                "primitives": [
                    {"mode": 1, "attributes": {"POSITION": 0}},
                    {"attributes": {"POSITION": 0, "NORMAL": 4, "TEXCOORD_0": 5, "COLOR_0": 1}, "indices": 2, "material": 0},
                    {"attributes": {"POSITION": 0, "TEXCOORD_0": 6}, "indices": 3}
                ]
            }]
        });
        let scene = parse(p, &make_glb(&doc, &bin), Format::Glb).unwrap();
        assert_eq!(scene.nodes.len(), 1);
        assert_eq!(scene.meshes[0].faces.len(), 2);

        for bad_doc in [
            json!({"extensionsRequired": "not-array"}),
            json!({"extensionsRequired": [123]}),
            json!({"buffers": [{}]}),
            json!({"buffers": [{"byteLength": 999}]}),
            json!({"buffers": [{"byteLength": 4}], "nodes": [{"children": [1]}, {"children": [0]}]}),
            json!({"nodes": [{"children": [2]}, {"children": [2]}, {}]}),
            json!({"nodes": [{"children": [9]}]}),
            json!({"nodes": [{"mesh": 9}]}),
            json!({"nodes": [{"matrix": [1, 2, 3]}]}),
            json!({"nodes": [{"matrix": ["bad",0,0,0,0,1,0,0,0,0,1,0,0,0,0,1]}]}),
            json!({"nodes": [{"matrix": [1e200,0,0,0,0,1e200,0,0,0,0,1e200,0,0,0,0,1]}]}),
            json!({"buffers": [{"byteLength": 4}], "bufferViews": [{"buffer": 0, "byteLength": 4}], "accessors": [{"bufferView": 0, "componentType": 5126, "count": 1, "type": "SCALAR", "sparse": {}}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]}),
            json!({"buffers": [{"byteLength": 4}], "bufferViews": [{"buffer": 0, "byteLength": 4, "byteStride": 1}], "accessors": [{"bufferView": 0, "componentType": 5126, "count": 1, "type": "VEC3"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]}),
            json!({"buffers": [{"byteLength": 12}], "bufferViews": [{"buffer": 0, "byteLength": 12}], "accessors": [{"bufferView": 0, "componentType": 5126, "count": 2, "type": "VEC3"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]}),
            json!({"buffers": [{"byteLength": 4}], "bufferViews": [{"buffer": 0, "byteLength": 4}], "accessors": [{"bufferView": 0, "componentType": 9999, "count": 1, "type": "VEC3"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]}),
            json!({"buffers": [{"byteLength": 4}], "bufferViews": [{"buffer": 0, "byteLength": 4}], "accessors": [{"bufferView": 0, "componentType": 5126, "count": 1, "type": "MAT4"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]}),
            json!({"meshes": [{"primitives": [{"attributes": {"POSITION": 9}}]}]}),
            json!({"meshes": [{"primitives": [{}]}]}),
        ] {
            assert!(
                parse(p, &make_glb(&bad_doc, &bin), Format::Glb).is_err(),
                "expected error for {bad_doc}"
            );
        }

        assert!(read_u16_le(&[0], 0).is_err());
        assert!(read_u32_le(&[0], 0).is_err());
        assert!(read_f32_le(&[0], 0).is_err());
        let acc = Accessor {
            data: &[0; 12],
            count: 1,
            stride: 12,
            component_type: 5125,
            components: 3,
            normalized: false,
        };
        assert_eq!(acc.vec_f64::<3>("T").unwrap(), vec![[0.0, 0.0, 0.0]]);
        assert!(acc.indices().is_err());
        let acc_s = Accessor {
            data: &[0; 4],
            count: 1,
            stride: 4,
            component_type: 5125,
            components: 1,
            normalized: false,
        };
        assert_eq!(acc_s.indices().unwrap(), vec![0]);

        // Second buffer without URI, material OOB, count mismatch, degenerate tri, empty POSITION, unknown chunk.
        let mut with_unknown = make_glb(&json!({"asset":{"version":"2.0"}}), &[]);
        let new_total = u32::from_le_bytes(with_unknown[8..12].try_into().unwrap()) + 12;
        with_unknown[8..12].copy_from_slice(&new_total.to_le_bytes());
        with_unknown.extend_from_slice(&4u32.to_le_bytes());
        with_unknown.extend_from_slice(&0x1234_5678u32.to_le_bytes());
        with_unknown.extend_from_slice(&[0u8; 4]);
        assert!(parse(p, &with_unknown, Format::Glb).is_ok());

        for bad_doc in [
            json!({"buffers": [{"byteLength": 0}, {"byteLength": 4}]}),
            json!({"buffers": [{"byteLength": 36}], "bufferViews": [{"buffer": 0, "byteLength": 36}], "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "material": 5}]}]}),
            json!({"buffers": [{"byteLength": 36}], "bufferViews": [{"buffer": 0, "byteLength": 36}], "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"}, {"bufferView": 0, "componentType": 5126, "count": 2, "type": "VEC3"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "NORMAL": 1}}]}]}),
            json!({"buffers": [{"byteLength": 36}], "bufferViews": [{"buffer": 0, "byteLength": 36}], "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"}, {"bufferView": 0, "componentType": 5126, "count": 2, "type": "VEC2"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "TEXCOORD_0": 1}}]}]}),
            json!({"buffers": [{"byteLength": 36}], "bufferViews": [{"buffer": 0, "byteLength": 36}], "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"}, {"bufferView": 0, "componentType": 5126, "count": 2, "type": "VEC4"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0, "COLOR_0": 1}}]}]}),
        ] {
            assert!(
                parse(p, &make_glb(&bad_doc, &bin), Format::Glb).is_err(),
                "{bad_doc}"
            );
        }
        // Degenerate triangle after welding identical vertices is skipped cleanly with loss item.
        let degen_doc = json!({
            "buffers": [{"byteLength": 36}],
            "bufferViews": [{"buffer": 0, "byteLength": 36}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                {"bufferView": 0, "componentType": 5126, "count": 0, "type": "VEC3"}
            ],
            "meshes": [
                {"primitives": [{"attributes": {"POSITION": 1}}]},
                {"primitives": [{"attributes": {"POSITION": 0}}]}
            ]
        });
        let degen_bin = [0u8; 36];
        let s = parse(p, &make_glb(&degen_doc, &degen_bin), Format::Glb).unwrap();
        assert!(
            s.loss_report
                .iter()
                .any(|l| l.kind == "degenerate_triangle_skipped")
        );

        // Supported required extension, missing names, escaping image URI, bad bufferView/accessor fields.
        let ok_ext = json!({
            "asset": {"version": "2.0"},
            "extensionsUsed": ["KHR_mesh_quantization"],
            "extensionsRequired": ["KHR_mesh_quantization"],
            "materials": [{}],
            "nodes": [{}]
        });
        let s = parse(p, &make_glb(&ok_ext, &[]), Format::Glb).unwrap();
        assert_eq!(s.materials[0].name, "material_0");
        assert_eq!(s.nodes[0].name, "node_0");
        assert!(s.loss_report.is_empty());

        for bad_doc in [
            json!({"images": [{"uri": "../evil.png"}]}),
            json!({"buffers": [{"byteLength": 0}], "bufferViews": [{"buffer": 5, "byteLength": 0}], "accessors": [{"bufferView": 0, "componentType": 5126, "count": 0, "type": "VEC3"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]}),
            json!({"buffers": [{"byteLength": 0}], "bufferViews": [{"buffer": 0}], "accessors": [{"bufferView": 0, "componentType": 5126, "count": 0, "type": "VEC3"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]}),
            json!({"buffers": [{"byteLength": 0}], "accessors": [{"componentType": 5126, "count": 0, "type": "VEC3"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]}),
            json!({"buffers": [{"byteLength": 0}], "bufferViews": [{"buffer": 0, "byteLength": 0}], "accessors": [{"bufferView": 0, "count": 0, "type": "VEC3"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]}),
            json!({"buffers": [{"byteLength": 0}], "bufferViews": [{"buffer": 0, "byteLength": 0}], "accessors": [{"bufferView": 0, "byteOffset": 9, "componentType": 5126, "count": 0, "type": "VEC3"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]}),
            json!({"buffers": [{"byteLength": 0}], "bufferViews": [{"buffer": 0, "byteLength": 0}], "accessors": [{"bufferView": 9, "componentType": 5126, "count": 0, "type": "VEC3"}], "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]}),
        ] {
            assert!(
                parse(p, &make_glb(&bad_doc, &[]), Format::Glb).is_err(),
                "{bad_doc}"
            );
        }

        // Node hierarchy depth > MAX_NODE_DEPTH (1024) fails cleanly.
        let deep_nodes: Vec<Value> = (0..=MAX_NODE_DEPTH)
            .map(|i| {
                if i < MAX_NODE_DEPTH {
                    json!({"children": [i + 1]})
                } else {
                    json!({"rotation": [0, 0, 0, 0]})
                }
            })
            .collect();
        assert!(
            parse(
                p,
                &make_glb(&json!({"nodes": deep_nodes}), &[]),
                Format::Glb
            )
            .is_err()
        );
        // Zero-length rotation quaternion normalizes to identity.
        let zq = parse(
            p,
            &make_glb(&json!({"nodes": [{"rotation": [0, 0, 0, 0]}]}), &[]),
            Format::Glb,
        )
        .unwrap();
        assert_eq!(zq.nodes[0].rotation, [0.0, 0.0, 0.0, 1.0]);

        // Cover base64 '+' and '/', read_f64_array short fallback, missing POSITION, OOB index,
        // accessor count limit, vec_f64 non-normalized/bad/NaN, bad index type, and empty mesh write.
        assert_eq!(decode_data_uri("data:a;base64,+/==").unwrap(), vec![0xfb]);
        assert_eq!(read_f64_array::<3>(Some(&json!([1.0])), [9.0; 3]), [9.0; 3]);
        assert!(
            parse(
                p,
                &make_glb(
                    &json!({"meshes": [{"primitives": [{"attributes": {}}]}]}),
                    &[]
                ),
                Format::Glb
            )
            .is_err()
        );
        let mut oob_buf = vec![0u8; 48];
        oob_buf[36..40].copy_from_slice(&9u32.to_le_bytes());
        let oob_doc = json!({
            "buffers": [{"byteLength": oob_buf.len()}],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 12}
            ],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5125, "count": 3, "type": "SCALAR"}
            ],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}]
        });
        assert!(parse(p, &make_glb(&oob_doc, &oob_buf), Format::Glb).is_err());
        let huge_count = json!({
            "buffers": [{"byteLength": 0}],
            "bufferViews": [{"buffer": 0, "byteLength": 0}],
            "accessors": [{"bufferView": 0, "componentType": 5126, "count": 40_000_000, "type": "VEC3"}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]
        });
        assert!(parse(p, &make_glb(&huge_count, &[]), Format::Glb).is_err());
        let acc_u8 = Accessor {
            data: &[5, 6],
            count: 1,
            stride: 2,
            component_type: 5121,
            components: 2,
            normalized: false,
        };
        assert_eq!(acc_u8.vec_f64::<2>("U").unwrap(), vec![[5.0, 6.0]]);
        assert!(acc_u8.vec_f64::<3>("U").is_err());
        let acc_u16 = Accessor {
            data: &[7, 0, 8, 0],
            count: 1,
            stride: 4,
            component_type: 5123,
            components: 2,
            normalized: false,
        };
        assert_eq!(acc_u16.vec_f64::<2>("U").unwrap(), vec![[7.0, 8.0]]);
        let acc_bad = Accessor {
            data: &[0; 4],
            count: 1,
            stride: 4,
            component_type: 9999,
            components: 1,
            normalized: false,
        };
        assert!(acc_bad.vec_f64::<1>("B").is_err());
        let nan_bytes = f32::NAN.to_le_bytes();
        let acc_nan = Accessor {
            data: &nan_bytes,
            count: 1,
            stride: 4,
            component_type: 5126,
            components: 1,
            normalized: false,
        };
        assert!(acc_nan.vec_f64::<1>("N").is_err());
        let acc_f32_idx = Accessor {
            data: &[0; 4],
            count: 1,
            stride: 4,
            component_type: 5126,
            components: 1,
            normalized: false,
        };
        assert!(acc_f32_idx.indices().is_err());
        let mut empty_scene = IoScene {
            meshes: vec![IoMesh::default()],
            ..IoScene::default()
        };
        assert!(write_glb(&mut empty_scene).is_ok());

        // Non-normalized i8 / i16 accessors, embedded image without URI, missing local .bin, singular matrix.
        let acc_i8 = Accessor {
            data: &[255],
            count: 1,
            stride: 1,
            component_type: 5120,
            components: 1,
            normalized: false,
        };
        assert_eq!(acc_i8.vec_f64::<1>("I8").unwrap(), vec![[-1.0]]);
        let acc_i16 = Accessor {
            data: &[0xfe, 0xff],
            count: 1,
            stride: 2,
            component_type: 5122,
            components: 1,
            normalized: false,
        };
        assert_eq!(acc_i16.vec_f64::<1>("I16").unwrap(), vec![[-2.0]]);
        let img_no_uri = json!({"asset": {"version": "2.0"}, "images": [{"name": "emb"}]});
        assert_eq!(
            parse(p, &make_glb(&img_no_uri, &[]), Format::Glb)
                .unwrap()
                .loss_report
                .len(),
            1
        );
        let miss_bin = json!({"asset": {"version": "2.0"}, "buffers": [{"uri": "absent_local.bin", "byteLength": 4}]});
        assert!(
            parse(
                Path::new("./t.gltf"),
                &serde_json::to_vec(&miss_bin).unwrap(),
                Format::Gltf
            )
            .is_err()
        );
        let zero_mat = json!({"nodes": [{"matrix": [0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1]}]});
        assert!(parse(p, &make_glb(&zero_mat, &[]), Format::Glb).is_err());
        assert!(
            parse(
                p,
                &make_glb(
                    &json!({"asset": {"version": "2.0"}, "extensionsUsed": [123]}),
                    &[]
                ),
                Format::Glb
            )
            .is_ok()
        );
    }

    #[test]
    fn omitted_empty_skin_remaps_node_skin_indices() {
        let p = Path::new("t.glb");
        let doc = json!({
            "asset": {"version": "2.0"},
            "nodes": [
                {"name": "joint_node"},
                {"name": "empty_skin_node", "skin": 0},
                {"name": "valid_skin_node", "skin": 1}
            ],
            "skins": [
                {"name": "empty_skin", "joints": []},
                {"name": "valid_skin", "joints": [0]}
            ]
        });
        let scene = parse(p, &make_glb(&doc, &[]), Format::Glb).unwrap();
        assert_eq!(scene.skins.len(), 1);
        assert_eq!(scene.skins[0].name, "valid_skin");
        assert_eq!(scene.nodes[1].skin, None);
        assert_eq!(scene.nodes[2].skin, Some(0));
    }
}
