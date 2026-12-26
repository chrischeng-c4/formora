//! Pure safe Rust ASCII and `binary_little_endian 1.0` PLY reader and writer.
use crate::{IoMesh, IoNode, IoScene, norm_f32, norm_f64};
use formora_core::error::{Code, Error, quoted};
use formora_core::mesh::topology::{MAX_FACE_CORNERS, MAX_FACES, MAX_VERTICES};
use glam::{DMat4, DQuat, DVec3};
use std::fmt::Write as _;

fn invalid(msg: impl Into<String>) -> Error {
    Error::new(Code::IoInvalidFile, "/file", msg)
}

#[derive(Clone, Copy)]
enum PlyFormat {
    Ascii,
    BinaryLe,
}

#[derive(Clone, Copy)]
enum Scalar {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Scalar {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "char" | "int8" => Some(Self::I8),
            "uchar" | "uint8" => Some(Self::U8),
            "short" | "int16" => Some(Self::I16),
            "ushort" | "uint16" => Some(Self::U16),
            "int" | "int32" => Some(Self::I32),
            "uint" | "uint32" => Some(Self::U32),
            "float" | "float32" => Some(Self::F32),
            "double" | "float64" => Some(Self::F64),
            _ => None,
        }
    }

    const fn byte_size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    const fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    fn read_le(self, data: &[u8], off: &mut usize) -> Result<f64, Error> {
        let size = self.byte_size();
        let end = off
            .checked_add(size)
            .ok_or_else(|| invalid("PLY offset overflow"))?;
        let slice = data
            .get(*off..end)
            .ok_or_else(|| invalid("PLY data truncated"))?;
        *off = end;
        let v = match self {
            Self::I8 => f64::from(slice[0] as i8),
            Self::U8 => f64::from(slice[0]),
            Self::I16 => f64::from(i16::from_le_bytes([slice[0], slice[1]])),
            Self::U16 => f64::from(u16::from_le_bytes([slice[0], slice[1]])),
            Self::I32 => f64::from(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])),
            Self::U32 => f64::from(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])),
            Self::F32 => f64::from(f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])),
            Self::F64 => f64::from_le_bytes([
                slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
            ]),
        };
        if !v.is_finite() {
            return Err(invalid("PLY contains non-finite value"));
        }
        Ok(norm_f64(v))
    }

    fn read_ascii(self, tok: &str) -> Result<f64, Error> {
        let v: f64 = tok
            .parse()
            .map_err(|_| invalid(format!("invalid PLY value {}", quoted(tok))))?;
        if !v.is_finite() {
            return Err(invalid(format!("non-finite PLY value {}", quoted(tok))));
        }
        Ok(norm_f64(v))
    }
}

enum PropKind {
    Scalar(Scalar),
    List(Scalar, Scalar),
}

struct Property {
    name: String,
    kind: PropKind,
}

struct Element {
    name: String,
    count: usize,
    props: Vec<Property>,
}

fn elem_min_row_bytes(elem: &Element) -> usize {
    elem.props
        .iter()
        .map(|p| match p.kind {
            PropKind::Scalar(s) => s.byte_size(),
            PropKind::List(c, _) => c.byte_size(),
        })
        .sum()
}

fn check_non_neg_int(val: f64, what: &str) -> Result<usize, Error> {
    if !val.is_finite() || val < 0.0 || val.fract() != 0.0 || val > usize::MAX as f64 {
        return Err(invalid(format!("{what} must be a non-negative integer")));
    }
    Ok(val as usize)
}

fn check_binary_elem_bytes(elem: &Element, remaining: usize, label: &str) -> Result<(), Error> {
    let row_bytes = elem_min_row_bytes(elem);
    if row_bytes == 0 && elem.count > 0 {
        return Err(invalid(format!("PLY {label} element has zero-byte rows")));
    }
    let min_needed = elem
        .count
        .checked_mul(row_bytes)
        .ok_or_else(|| invalid(format!("PLY {label} byte count overflow")))?;
    if min_needed > remaining {
        return Err(invalid(format!("PLY binary {label} data truncated")));
    }
    Ok(())
}

pub(crate) fn parse(bytes: &[u8]) -> Result<IoScene, Error> {
    let header_end_mark = b"end_header";
    let mut header_end = None;
    let mut body_start = 0usize;
    let mut pos = 0usize;
    while pos < bytes.len() {
        let nl = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|i| pos + i)
            .unwrap_or(bytes.len());
        let line = bytes[pos..nl]
            .strip_suffix(b"\r")
            .unwrap_or(&bytes[pos..nl]);
        if line == header_end_mark {
            header_end = Some(pos);
            body_start = (nl + 1).min(bytes.len());
            break;
        }
        pos = nl + 1;
    }
    let header_end = header_end.ok_or_else(|| invalid("PLY missing end_header"))?;
    let header = std::str::from_utf8(&bytes[..header_end])
        .map_err(|_| invalid("PLY header is not valid UTF-8"))?;
    let mut lines = header.lines();
    if lines.next().map(str::trim) != Some("ply") {
        return Err(invalid("PLY missing magic header line"));
    }

    let mut format: Option<PlyFormat> = None;
    let mut elements: Vec<Element> = Vec::new();
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("comment ") || line == "comment" {
            continue;
        }
        let toks: Vec<_> = line.split_whitespace().collect();
        match toks.first().copied() {
            Some("format") => {
                if toks.len() < 3 || toks[2] != "1.0" {
                    return Err(invalid(format!(
                        "unsupported PLY format line {}",
                        quoted(line)
                    )));
                }
                format = match toks[1] {
                    "ascii" => Some(PlyFormat::Ascii),
                    "binary_little_endian" => Some(PlyFormat::BinaryLe),
                    other => {
                        return Err(Error::new(
                            Code::IoUnsupportedFeature,
                            "/file",
                            format!("unsupported PLY format {}", quoted(other)),
                        ));
                    }
                };
            }
            Some("element") => {
                if toks.len() < 3 {
                    return Err(invalid("PLY element line missing name or count"));
                }
                let count: usize = toks[2].parse().map_err(|_| {
                    invalid(format!("invalid PLY element count {}", quoted(toks[2])))
                })?;
                if toks[1] == "vertex" && count > MAX_VERTICES {
                    return Err(invalid(format!("PLY exceeds vertex limit {MAX_VERTICES}")));
                }
                if toks[1] == "face" && count > MAX_FACES {
                    return Err(invalid(format!("PLY exceeds face limit {MAX_FACES}")));
                }
                elements.push(Element {
                    name: toks[1].to_owned(),
                    count,
                    props: Vec::new(),
                });
            }
            Some("property") => {
                let elem = elements
                    .last_mut()
                    .ok_or_else(|| invalid("PLY property before element"))?;
                if toks.get(1) == Some(&"list") {
                    if toks.len() < 5 {
                        return Err(invalid("PLY list property malformed"));
                    }
                    let count_t = Scalar::parse(toks[2]).ok_or_else(|| {
                        invalid(format!("unknown PLY scalar {}", quoted(toks[2])))
                    })?;
                    let item_t = Scalar::parse(toks[3]).ok_or_else(|| {
                        invalid(format!("unknown PLY scalar {}", quoted(toks[3])))
                    })?;
                    elem.props.push(Property {
                        name: toks[4].to_owned(),
                        kind: PropKind::List(count_t, item_t),
                    });
                } else {
                    if toks.len() < 3 {
                        return Err(invalid("PLY scalar property malformed"));
                    }
                    let sc = Scalar::parse(toks[1]).ok_or_else(|| {
                        invalid(format!("unknown PLY scalar {}", quoted(toks[1])))
                    })?;
                    elem.props.push(Property {
                        name: toks[2].to_owned(),
                        kind: PropKind::Scalar(sc),
                    });
                }
            }
            _ => {}
        }
    }

    let format = format.ok_or_else(|| invalid("PLY missing format line"))?;
    let body = &bytes[body_start..];

    let mut positions: Vec<[f64; 3]> = Vec::new();
    let mut vert_normals: Vec<[f64; 3]> = Vec::new();
    let mut vert_uvs: Vec<[f64; 2]> = Vec::new();
    let mut vert_colors: Vec<[f64; 4]> = Vec::new();
    let mut has_vn = false;
    let mut has_uv = false;
    let mut has_col = false;
    let mut faces: Vec<Vec<u32>> = Vec::new();

    match format {
        PlyFormat::BinaryLe => {
            // Check minimum byte size of fixed vertex element before allocating!
            let mut off = 0usize;
            for elem in &elements {
                if elem.name == "vertex" {
                    check_binary_elem_bytes(elem, body.len().saturating_sub(off), "vertex")?;
                    positions.reserve(elem.count);
                    let prop_names: Vec<_> = elem.props.iter().map(|p| p.name.as_str()).collect();
                    has_vn = prop_names.contains(&"nx")
                        && prop_names.contains(&"ny")
                        && prop_names.contains(&"nz");
                    has_uv = (prop_names.contains(&"s") && prop_names.contains(&"t"))
                        || (prop_names.contains(&"u") && prop_names.contains(&"v"));
                    has_col = prop_names.contains(&"red")
                        && prop_names.contains(&"green")
                        && prop_names.contains(&"blue");
                    for _ in 0..elem.count {
                        let mut p = [0.0; 3];
                        let mut n = [0.0; 3];
                        let mut uv = [0.0; 2];
                        let mut col = [1.0; 4];
                        for prop in &elem.props {
                            match &prop.kind {
                                PropKind::Scalar(sc) => {
                                    let val = sc.read_le(body, &mut off)?;
                                    apply_vertex_prop(
                                        prop.name.as_str(),
                                        *sc,
                                        val,
                                        &mut p,
                                        &mut n,
                                        &mut uv,
                                        &mut col,
                                    );
                                }
                                PropKind::List(c, it) => {
                                    let len = check_non_neg_int(
                                        c.read_le(body, &mut off)?,
                                        "PLY list length",
                                    )?;
                                    let skip = len
                                        .checked_mul(it.byte_size())
                                        .ok_or_else(|| invalid("PLY list overflow"))?;
                                    off = off
                                        .checked_add(skip)
                                        .filter(|&e| e <= body.len())
                                        .ok_or_else(|| invalid("PLY list truncated"))?;
                                }
                            }
                        }
                        positions.push(p);
                        if has_vn {
                            vert_normals.push(n);
                        }
                        if has_uv {
                            vert_uvs.push(uv);
                        }
                        if has_col {
                            vert_colors.push(col);
                        }
                    }
                } else if elem.name == "face" {
                    check_binary_elem_bytes(elem, body.len().saturating_sub(off), "face")?;
                    faces.reserve(elem.count);
                    for _ in 0..elem.count {
                        let mut face_idx = None;
                        for prop in &elem.props {
                            match &prop.kind {
                                PropKind::List(c, it) => {
                                    let len = check_non_neg_int(
                                        c.read_le(body, &mut off)?,
                                        "PLY face list length",
                                    )?;
                                    if len > MAX_FACE_CORNERS
                                        || len.saturating_mul(it.byte_size())
                                            > body.len().saturating_sub(off)
                                    {
                                        return Err(invalid("PLY face list invalid or truncated"));
                                    }
                                    let mut list = Vec::with_capacity(len);
                                    for _ in 0..len {
                                        let v = check_non_neg_int(
                                            it.read_le(body, &mut off)?,
                                            "PLY face vertex index",
                                        )?;
                                        if v >= positions.len() {
                                            return Err(invalid(
                                                "PLY face vertex index out of bounds",
                                            ));
                                        }
                                        list.push(v as u32);
                                    }
                                    if prop.name == "vertex_indices" || prop.name == "vertex_index"
                                    {
                                        face_idx = Some(list);
                                    }
                                }
                                PropKind::Scalar(sc) => {
                                    let _ = sc.read_le(body, &mut off)?;
                                }
                            }
                        }
                        if let Some(f) = face_idx {
                            if f.len() < 3 {
                                return Err(invalid("PLY face must have at least 3 vertices"));
                            }
                            faces.push(f);
                        }
                    }
                } else {
                    check_binary_elem_bytes(elem, body.len().saturating_sub(off), &elem.name)?;
                    for _ in 0..elem.count {
                        for prop in &elem.props {
                            match &prop.kind {
                                PropKind::Scalar(sc) => {
                                    let _ = sc.read_le(body, &mut off)?;
                                }
                                PropKind::List(c, it) => {
                                    let len = check_non_neg_int(
                                        c.read_le(body, &mut off)?,
                                        "PLY list length",
                                    )?;
                                    let skip = len
                                        .checked_mul(it.byte_size())
                                        .ok_or_else(|| invalid("PLY list overflow"))?;
                                    off = off
                                        .checked_add(skip)
                                        .filter(|&e| e <= body.len())
                                        .ok_or_else(|| invalid("PLY list truncated"))?;
                                }
                            }
                        }
                    }
                }
            }
        }
        PlyFormat::Ascii => {
            let text = std::str::from_utf8(body)
                .map_err(|_| invalid("PLY ASCII body is not valid UTF-8"))?;
            let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
            for elem in &elements {
                if elem.name == "vertex" {
                    let prop_names: Vec<_> = elem.props.iter().map(|p| p.name.as_str()).collect();
                    has_vn = prop_names.contains(&"nx")
                        && prop_names.contains(&"ny")
                        && prop_names.contains(&"nz");
                    has_uv = (prop_names.contains(&"s") && prop_names.contains(&"t"))
                        || (prop_names.contains(&"u") && prop_names.contains(&"v"));
                    has_col = prop_names.contains(&"red")
                        && prop_names.contains(&"green")
                        && prop_names.contains(&"blue");
                    for _ in 0..elem.count {
                        let line = lines
                            .next()
                            .ok_or_else(|| invalid("PLY ASCII vertex data truncated"))?;
                        let toks: Vec<_> = line.split_whitespace().collect();
                        let mut ti = 0usize;
                        let mut p = [0.0; 3];
                        let mut n = [0.0; 3];
                        let mut uv = [0.0; 2];
                        let mut col = [1.0; 4];
                        for prop in &elem.props {
                            match &prop.kind {
                                PropKind::Scalar(sc) => {
                                    let tok = toks
                                        .get(ti)
                                        .ok_or_else(|| invalid("PLY vertex line too short"))?;
                                    ti += 1;
                                    let val = sc.read_ascii(tok)?;
                                    apply_vertex_prop(
                                        prop.name.as_str(),
                                        *sc,
                                        val,
                                        &mut p,
                                        &mut n,
                                        &mut uv,
                                        &mut col,
                                    );
                                }
                                PropKind::List(c, _) => {
                                    let tok = toks
                                        .get(ti)
                                        .ok_or_else(|| invalid("PLY vertex list missing count"))?;
                                    ti += 1;
                                    let len = c.read_ascii(tok)? as usize;
                                    ti = ti
                                        .checked_add(len)
                                        .ok_or_else(|| invalid("PLY list overflow"))?;
                                }
                            }
                        }
                        positions.push(p);
                        if has_vn {
                            vert_normals.push(n);
                        }
                        if has_uv {
                            vert_uvs.push(uv);
                        }
                        if has_col {
                            vert_colors.push(col);
                        }
                    }
                } else if elem.name == "face" {
                    for _ in 0..elem.count {
                        let line = lines
                            .next()
                            .ok_or_else(|| invalid("PLY ASCII face data truncated"))?;
                        let toks: Vec<_> = line.split_whitespace().collect();
                        let mut ti = 0usize;
                        let mut face_idx = None;
                        for prop in &elem.props {
                            match &prop.kind {
                                PropKind::List(c, it) => {
                                    let tok = toks
                                        .get(ti)
                                        .ok_or_else(|| invalid("PLY face line too short"))?;
                                    ti += 1;
                                    let len = c.read_ascii(tok)? as usize;
                                    if !(3..=MAX_FACE_CORNERS).contains(&len) {
                                        return Err(invalid(format!(
                                            "PLY face must have 3 to {MAX_FACE_CORNERS} corners"
                                        )));
                                    }
                                    let mut list = Vec::with_capacity(len);
                                    for _ in 0..len {
                                        let vt = toks
                                            .get(ti)
                                            .ok_or_else(|| invalid("PLY face index missing"))?;
                                        ti += 1;
                                        let v = it.read_ascii(vt)?;
                                        if v < 0.0 || v as usize >= positions.len() {
                                            return Err(invalid(
                                                "PLY face vertex index out of bounds",
                                            ));
                                        }
                                        list.push(v as u32);
                                    }
                                    if prop.name == "vertex_indices" || prop.name == "vertex_index"
                                    {
                                        face_idx = Some(list);
                                    }
                                }
                                PropKind::Scalar(_) => {
                                    ti += 1;
                                }
                            }
                        }
                        if let Some(f) = face_idx {
                            faces.push(f);
                        }
                    }
                } else {
                    for _ in 0..elem.count {
                        let _ = lines
                            .next()
                            .ok_or_else(|| invalid("PLY ASCII element truncated"))?;
                    }
                }
            }
        }
    }

    let corner_normals = has_vn.then(|| {
        faces
            .iter()
            .map(|f| f.iter().map(|&i| vert_normals[i as usize]).collect())
            .collect()
    });
    let corner_uvs = has_uv.then(|| {
        faces
            .iter()
            .map(|f| f.iter().map(|&i| vert_uvs[i as usize]).collect())
            .collect()
    });
    let corner_colors = has_col.then(|| {
        faces
            .iter()
            .map(|f| f.iter().map(|&i| vert_colors[i as usize]).collect())
            .collect()
    });

    Ok(IoScene {
        nodes: vec![IoNode {
            name: "ply_mesh".into(),
            parent: None,
            mesh: Some(0),
            skin: None,
            translation: [0.0, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
        }],
        meshes: vec![IoMesh {
            name: "ply_mesh".into(),
            positions,
            faces,
            corner_uvs,
            corner_normals,
            corner_colors,
            face_materials: None,
            ..IoMesh::default()
        }],
        ..IoScene::default()
    })
}

fn apply_vertex_prop(
    name: &str,
    sc: Scalar,
    val: f64,
    p: &mut [f64; 3],
    n: &mut [f64; 3],
    uv: &mut [f64; 2],
    col: &mut [f64; 4],
) {
    let color_val = || {
        if sc.is_float() {
            val.clamp(0.0, 1.0)
        } else {
            (val / 255.0).clamp(0.0, 1.0)
        }
    };
    match name {
        "x" => p[0] = val,
        "y" => p[1] = val,
        "z" => p[2] = val,
        "nx" => n[0] = val,
        "ny" => n[1] = val,
        "nz" => n[2] = val,
        "s" | "u" => uv[0] = val,
        "t" | "v" => uv[1] = val,
        "red" => col[0] = color_val(),
        "green" => col[1] = color_val(),
        "blue" => col[2] = color_val(),
        "alpha" => col[3] = color_val(),
        _ => {}
    }
}

struct PlyExportData {
    positions: Vec<[f64; 3]>,
    normals: Option<Vec<[f64; 3]>>,
    uvs: Option<Vec<[f64; 2]>>,
    colors: Option<Vec<[u8; 4]>>,
    faces: Vec<Vec<u32>>,
    triangles: usize,
}

fn world_matrix(io: &IoScene, node_idx: usize) -> DMat4 {
    let mut chain = Vec::new();
    let mut cur = Some(node_idx);
    while let Some(i) = cur {
        chain.push(i);
        cur = io.nodes[i].parent;
    }
    let mut m = DMat4::IDENTITY;
    for i in chain.into_iter().rev() {
        let n = &io.nodes[i];
        let q = DQuat::from_xyzw(n.rotation[0], n.rotation[1], n.rotation[2], n.rotation[3])
            .normalize();
        m *= DMat4::from_scale_rotation_translation(
            DVec3::from_array(n.scale),
            q,
            DVec3::from_array(n.translation),
        );
    }
    m
}

fn collect_ply_data(io: &IoScene) -> PlyExportData {
    let any_n = io
        .nodes
        .iter()
        .filter_map(|n| n.mesh)
        .any(|mi| io.meshes[mi].corner_normals.is_some());
    let any_uv = io
        .nodes
        .iter()
        .filter_map(|n| n.mesh)
        .any(|mi| io.meshes[mi].corner_uvs.is_some());
    let any_col = io
        .nodes
        .iter()
        .filter_map(|n| n.mesh)
        .any(|mi| io.meshes[mi].corner_colors.is_some());

    let mut positions = Vec::new();
    let mut normals = any_n.then(Vec::new);
    let mut uvs = any_uv.then(Vec::new);
    let mut colors = any_col.then(Vec::new);
    let mut faces = Vec::new();
    let mut triangles = 0usize;

    for (ni, node) in io.nodes.iter().enumerate() {
        let Some(mi) = node.mesh else {
            continue;
        };
        let mesh = &io.meshes[mi];
        let xf = world_matrix(io, ni);
        let norm_xf = xf.inverse().transpose();
        let base = positions.len() as u32;
        let vcount = mesh.positions.len();

        let mut n_acc = vec![[0.0f64; 3]; vcount];
        let mut uv_acc = vec![[0.0f64; 2]; vcount];
        let mut c_acc = vec![[0.0f64; 4]; vcount];
        let mut counts = vec![0usize; vcount];

        for (fi, face) in mesh.faces.iter().enumerate() {
            if face.len() >= 3 {
                triangles += face.len() - 2;
            }
            faces.push(face.iter().map(|&i| base + i).collect());
            for (ci, &vi) in face.iter().enumerate() {
                let v = vi as usize;
                counts[v] += 1;
                if let Some(ns) = mesh
                    .corner_normals
                    .as_ref()
                    .and_then(|r| r.get(fi))
                    .and_then(|r| r.get(ci))
                {
                    let wn = norm_xf
                        .transform_vector3(DVec3::from_array(*ns))
                        .normalize_or_zero();
                    n_acc[v][0] += wn.x;
                    n_acc[v][1] += wn.y;
                    n_acc[v][2] += wn.z;
                }
                if let Some(us) = mesh
                    .corner_uvs
                    .as_ref()
                    .and_then(|r| r.get(fi))
                    .and_then(|r| r.get(ci))
                {
                    uv_acc[v][0] += us[0];
                    uv_acc[v][1] += us[1];
                }
                if let Some(cs) = mesh
                    .corner_colors
                    .as_ref()
                    .and_then(|r| r.get(fi))
                    .and_then(|r| r.get(ci))
                {
                    c_acc[v][0] += cs[0];
                    c_acc[v][1] += cs[1];
                    c_acc[v][2] += cs[2];
                    c_acc[v][3] += cs[3];
                }
            }
        }

        for (v, p) in mesh.positions.iter().enumerate() {
            let wp = xf.transform_point3(DVec3::from_array(*p));
            positions.push([norm_f64(wp.x), norm_f64(wp.y), norm_f64(wp.z)]);
            let denom = counts[v].max(1) as f64;
            if let Some(out) = &mut normals {
                let n = DVec3::new(n_acc[v][0], n_acc[v][1], n_acc[v][2]).normalize_or_zero();
                out.push([norm_f64(n.x), norm_f64(n.y), norm_f64(n.z)]);
            }
            if let Some(out) = &mut uvs {
                out.push([
                    norm_f64(uv_acc[v][0] / denom),
                    norm_f64(uv_acc[v][1] / denom),
                ]);
            }
            if let Some(out) = &mut colors {
                let bytes = if counts[v] == 0 {
                    [255, 255, 255, 255]
                } else {
                    [
                        ((c_acc[v][0] / denom).clamp(0.0, 1.0) * 255.0).round() as u8,
                        ((c_acc[v][1] / denom).clamp(0.0, 1.0) * 255.0).round() as u8,
                        ((c_acc[v][2] / denom).clamp(0.0, 1.0) * 255.0).round() as u8,
                        ((c_acc[v][3] / denom).clamp(0.0, 1.0) * 255.0).round() as u8,
                    ]
                };
                out.push(bytes);
            }
        }
    }

    PlyExportData {
        positions,
        normals,
        uvs,
        colors,
        faces,
        triangles,
    }
}

fn write_header(fmt: &str, data: &PlyExportData) -> String {
    let mut h = format!("ply\nformat {fmt} 1.0\ncomment exported by formora-io\n");
    let _ = writeln!(h, "element vertex {}", data.positions.len());
    h.push_str("property float x\nproperty float y\nproperty float z\n");
    if data.normals.is_some() {
        h.push_str("property float nx\nproperty float ny\nproperty float nz\n");
    }
    if data.uvs.is_some() {
        h.push_str("property float s\nproperty float t\n");
    }
    if data.colors.is_some() {
        h.push_str(
            "property uchar red\nproperty uchar green\nproperty uchar blue\nproperty uchar alpha\n",
        );
    }
    let _ = writeln!(h, "element face {}", data.faces.len());
    h.push_str("property list uchar uint vertex_indices\nend_header\n");
    h
}

pub(crate) fn write_binary(io: &mut IoScene) -> Result<(Vec<u8>, usize), Error> {
    let data = collect_ply_data(io);
    let mut out = write_header("binary_little_endian", &data).into_bytes();
    for i in 0..data.positions.len() {
        for c in data.positions[i] {
            out.extend_from_slice(&norm_f32(c as f32).to_le_bytes());
        }
        if let Some(ns) = &data.normals {
            for c in ns[i] {
                out.extend_from_slice(&norm_f32(c as f32).to_le_bytes());
            }
        }
        if let Some(us) = &data.uvs {
            for c in us[i] {
                out.extend_from_slice(&norm_f32(c as f32).to_le_bytes());
            }
        }
        if let Some(cs) = &data.colors {
            out.extend_from_slice(&cs[i]);
        }
    }
    for face in &data.faces {
        if face.len() > 255 {
            return Err(Error::new(
                Code::IoUnsupportedFeature,
                "/output",
                "PLY uchar face list supports at most 255 corners per face",
            ));
        }
        out.push(face.len() as u8);
        for &idx in face {
            out.extend_from_slice(&idx.to_le_bytes());
        }
    }
    Ok((out, data.triangles))
}

pub(crate) fn write_ascii(io: &mut IoScene) -> Result<(Vec<u8>, usize), Error> {
    let data = collect_ply_data(io);
    let mut out = write_header("ascii", &data);
    for i in 0..data.positions.len() {
        let p = data.positions[i];
        let _ = write!(
            out,
            "{} {} {}",
            norm_f64(p[0]),
            norm_f64(p[1]),
            norm_f64(p[2])
        );
        if let Some(ns) = &data.normals {
            let n = ns[i];
            let _ = write!(
                out,
                " {} {} {}",
                norm_f64(n[0]),
                norm_f64(n[1]),
                norm_f64(n[2])
            );
        }
        if let Some(us) = &data.uvs {
            let u = us[i];
            let _ = write!(out, " {} {}", norm_f64(u[0]), norm_f64(u[1]));
        }
        if let Some(cs) = &data.colors {
            let c = cs[i];
            let _ = write!(out, " {} {} {} {}", c[0], c[1], c[2], c[3]);
        }
        out.push('\n');
    }
    for face in &data.faces {
        let _ = write!(out, "{}", face.len());
        for &idx in face {
            let _ = write!(out, " {idx}");
        }
        out.push('\n');
    }
    Ok((out.into_bytes(), data.triangles))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ply_scalars_errors_and_extra_elements() {
        assert!(parse(b"ply\nno end").is_err());
        assert!(parse(b"notply\nend_header\n").is_err());
        assert!(parse(b"ply\nformat ascii 2.0\nend_header\n").is_err());
        assert!(parse(b"ply\nformat ascii 1.0\nproperty float x\nend_header\n").is_err());
        assert!(parse(b"ply\nformat ascii 1.0\nelement vertex nope\nend_header\n").is_err());
        assert!(
            parse(b"ply\nformat ascii 1.0\nelement vertex 1\nproperty bogustype x\nend_header\n")
                .is_err()
        );
        assert!(parse(b"ply\nformat ascii 1.0\nelement face 1\nproperty list bogustype int vi\nend_header\n").is_err());
        assert!(
            parse(b"ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nend_header\n")
                .is_err()
        );
        assert!(parse(b"ply\nend_header\n").is_err());
        assert!(parse(b"ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n3 0 1 2\n").is_err());
        assert!(parse(b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n2 0 1\n").is_err());

        // Exercise all scalar types in binary_little_endian.
        let mut buf = b"ply\nformat binary_little_endian 1.0\nelement vertex 1\nproperty char a\nproperty uchar b\nproperty short c\nproperty ushort d\nproperty int e\nproperty uint f\nproperty float x\nproperty double y\nproperty float z\nproperty float red\nproperty float green\nproperty float blue\nproperty float alpha\nelement extra 1\nproperty uchar k\nelement face 0\nproperty list uchar uint vertex_indices\nend_header\n".to_vec();
        buf.extend_from_slice(&(-1i8).to_le_bytes());
        buf.push(2u8);
        buf.extend_from_slice(&(-3i16).to_le_bytes());
        buf.extend_from_slice(&4u16.to_le_bytes());
        buf.extend_from_slice(&(-5i32).to_le_bytes());
        buf.extend_from_slice(&6u32.to_le_bytes());
        buf.extend_from_slice(&1.0f32.to_le_bytes());
        buf.extend_from_slice(&2.0f64.to_le_bytes());
        buf.extend_from_slice(&3.0f32.to_le_bytes());
        buf.extend_from_slice(&0.5f32.to_le_bytes());
        buf.extend_from_slice(&0.5f32.to_le_bytes());
        buf.extend_from_slice(&0.5f32.to_le_bytes());
        buf.extend_from_slice(&1.0f32.to_le_bytes());
        buf.push(7u8);
        let s = parse(&buf).unwrap();
        assert_eq!(s.meshes[0].positions[0], [1.0, 2.0, 3.0]);

        // Binary PLY with >255-corner face fails cleanly on write_binary.
        let mut big = IoScene {
            nodes: vec![IoNode {
                name: "n".into(),
                parent: None,
                mesh: Some(0),
                skin: None,
                translation: [0.0; 3],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
            }],
            meshes: vec![IoMesh {
                name: "ngon".into(),
                positions: (0..256).map(|i| [i as f64, 0.0, 0.0]).collect(),
                faces: vec![(0..256).collect()],
                ..IoMesh::default()
            }],
            ..IoScene::default()
        };
        assert!(write_binary(&mut big).is_err());

        // Truncated binary face section.
        let trunc_face = b"ply\nformat binary_little_endian 1.0\nelement vertex 0\nproperty float x\nelement face 5\nproperty list uchar int vertex_indices\nend_header\n";
        assert!(parse(trunc_face).is_err());

        // Binary face with scalar property, list property on extra element, list on vertex, OOB index, <3 corners.
        let mut extra_bin = b"ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nproperty list uchar uchar pad\nelement extra 1\nproperty list uchar uchar data\nelement face 1\nproperty uchar flag\nproperty list uchar uint vertex_indices\nend_header\n".to_vec();
        for _ in 0..3 {
            extra_bin.extend_from_slice(&0.0f32.to_le_bytes());
            extra_bin.extend_from_slice(&0.0f32.to_le_bytes());
            extra_bin.extend_from_slice(&0.0f32.to_le_bytes());
            extra_bin.push(1);
            extra_bin.push(9);
        }
        extra_bin.push(2);
        extra_bin.extend_from_slice(&[7, 8]);
        extra_bin.push(0); // face scalar flag
        extra_bin.push(2); // < 3 corners -> error
        extra_bin.extend_from_slice(&0u32.to_le_bytes());
        extra_bin.extend_from_slice(&1u32.to_le_bytes());
        assert!(parse(&extra_bin).is_err());

        // Fix face corner count to 3 with OOB index -> error.
        let mut oob_bin = b"ply\nformat binary_little_endian 1.0\nelement vertex 2\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar uint vertex_indices\nend_header\n".to_vec();
        oob_bin.extend_from_slice(&[0u8; 24]);
        oob_bin.push(3);
        oob_bin.extend_from_slice(&0u32.to_le_bytes());
        oob_bin.extend_from_slice(&1u32.to_le_bytes());
        oob_bin.extend_from_slice(&99u32.to_le_bytes());
        assert!(parse(&oob_bin).is_err());

        // ASCII vertex list, face scalar, extra element, short vertex/face errors.
        let ascii_extra = b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nproperty list uchar int pad\nelement extra 1\nproperty float q\nelement face 1\nproperty uchar f\nproperty list uchar int vertex_index\nend_header\n0 0 0 1 7\n1 0 0 0\n0 1 0 0\n9\n0 3 0 1 2\n";
        assert_eq!(parse(ascii_extra).unwrap().meshes[0].faces.len(), 1);
        assert!(parse(b"ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nproperty float y\nend_header\n0\n").is_err());
        assert!(parse(b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n3 0 1\n").is_err());
        assert!(
            parse(b"ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nend_header\nnan\n")
                .is_err()
        );
        assert!(parse(b"ply\n\xff\xfe\nend_header\n").is_err());
        assert!(parse(b"ply\nformat ascii 1.0\nelement\nend_header\n").is_err());
        assert!(parse(b"ply\nformat ascii 1.0\nelement vertex 99999999\nend_header\n").is_err());
        assert!(parse(b"ply\nformat ascii 1.0\nelement face 99999999\nend_header\n").is_err());
        assert!(
            parse(b"ply\nformat ascii 1.0\nelement vertex 1\nproperty float\nend_header\n")
                .is_err()
        );
        assert!(
            parse(b"ply\nformat ascii 1.0\nelement face 1\nproperty list uchar\nend_header\n")
                .is_err()
        );
        assert!(parse(b"ply\nformat ascii 1.0\nelement vertex 1\nproperty float x\nelement face 1\nproperty list uchar int other\nend_header\n0\n3 0 0 0\n").is_ok());

        // Non-finite binary scalar, unknown list item scalar, obj_info header line, truncated binary face list.
        let mut nan_bin = b"ply\nformat binary_little_endian 1.0\nobj_info test\nelement vertex 1\nproperty float x\nend_header\n".to_vec();
        nan_bin.extend_from_slice(&f32::NAN.to_le_bytes());
        assert!(parse(&nan_bin).is_err());
        assert!(parse(b"ply\nformat ascii 1.0\nelement face 1\nproperty list uchar bogus vi\nend_header\n").is_err());
        let mut trunc_list = b"ply\nformat binary_little_endian 1.0\nelement vertex 0\nproperty float x\nelement face 1\nproperty list uchar uint vertex_indices\nend_header\n".to_vec();
        trunc_list.push(255);
        assert!(parse(&trunc_list).is_err());
        assert!(check_non_neg_int(-1.0, "x").is_err());
        assert!(check_non_neg_int(1.5, "x").is_err());
        assert!(
            check_binary_elem_bytes(
                &Element {
                    name: "e".into(),
                    count: 1,
                    props: vec![]
                },
                0,
                "e"
            )
            .is_err()
        );
        // Binary list with overflowed skip count on vertex & unknown element.
        let mut bad_vlist = b"ply\nformat binary_little_endian 1.0\nelement vertex 1\nproperty list float uchar p\nend_header\n".to_vec();
        bad_vlist.extend_from_slice(&(-1.0f32).to_le_bytes());
        assert!(parse(&bad_vlist).is_err());
        let mut bad_elist = b"ply\nformat binary_little_endian 1.0\nelement extra 1\nproperty list float uchar p\nend_header\n".to_vec();
        bad_elist.extend_from_slice(&(-1.0f32).to_le_bytes());
        assert!(parse(&bad_elist).is_err());
        let mut bad_fidx = b"ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar float vertex_indices\nend_header\n".to_vec();
        bad_fidx.extend_from_slice(&[0u8; 36]);
        bad_fidx.push(3);
        bad_fidx.extend_from_slice(&(-1.0f32).to_le_bytes());
        bad_fidx.extend_from_slice(&[0u8; 8]);
        assert!(parse(&bad_fidx).is_err());

        // Mesh-less node + unreferenced colored vertex on PLY export.
        let mut io_unused = IoScene {
            nodes: vec![
                IoNode {
                    name: "e".into(),
                    parent: None,
                    mesh: None,
                    skin: None,
                    translation: [0.0; 3],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0; 3],
                },
                IoNode {
                    name: "m".into(),
                    parent: None,
                    mesh: Some(0),
                    skin: None,
                    translation: [0.0; 3],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0; 3],
                },
            ],
            meshes: vec![IoMesh {
                name: "m".into(),
                positions: vec![
                    [0.0, 0.0, 0.0],
                    [1.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0],
                    [9.0, 9.0, 9.0],
                ],
                faces: vec![vec![0, 1, 2]],
                corner_colors: Some(vec![vec![[1.0, 0.0, 0.0, 1.0]; 3]]),
                ..IoMesh::default()
            }],
            ..IoScene::default()
        };
        let (asc, tris) = write_ascii(&mut io_unused).unwrap();
        assert_eq!(tris, 1);
        assert!(String::from_utf8(asc).unwrap().contains("255 255 255 255"));
    }
}
