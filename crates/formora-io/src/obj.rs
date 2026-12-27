//! Pure safe Rust Wavefront OBJ + MTL reader and writer preserving quads and n-gons.
use crate::{IoMaterial, IoMesh, IoNode, IoScene, contain_path, norm_f64, read_file_bounded};
use formora_core::error::{Code, Error, quoted};
use formora_core::mesh::topology::{MAX_FACE_CORNERS, MAX_FACES, MAX_VERTICES};
use glam::{DMat4, DQuat, DVec3};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

fn invalid(msg: impl Into<String>) -> Error {
    Error::new(Code::IoInvalidFile, "/file", msg)
}

fn parse_f64(token: &str, what: &str) -> Result<f64, Error> {
    let v: f64 = token
        .parse()
        .map_err(|_| invalid(format!("invalid {what} number {}", quoted(token))))?;
    if !v.is_finite() {
        return Err(invalid(format!(
            "non-finite {what} number {}",
            quoted(token)
        )));
    }
    Ok(norm_f64(v))
}

fn resolve_obj_index(token: &str, len: usize, what: &str) -> Result<usize, Error> {
    let idx: isize = token
        .parse()
        .map_err(|_| invalid(format!("invalid OBJ {what} index {}", quoted(token))))?;
    let resolved = match idx.cmp(&0) {
        std::cmp::Ordering::Greater => idx - 1,
        std::cmp::Ordering::Less => len as isize + idx,
        std::cmp::Ordering::Equal => {
            return Err(invalid(format!("OBJ {what} index cannot be 0")));
        }
    };
    if resolved < 0 || resolved as usize >= len {
        return Err(invalid(format!("OBJ {what} index {idx} out of bounds")));
    }
    Ok(resolved as usize)
}

fn parse_mtl(
    path: &Path,
    base_dir: &Path,
    scene: &mut IoScene,
    mat_map: &mut BTreeMap<String, usize>,
) -> Result<(), Error> {
    let bytes = read_file_bounded(path, "/file")?;
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid("MTL file is not valid UTF-8"))?;
    let mut current: Option<usize> = None;
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(cmd) = parts.next() else {
            continue;
        };
        match cmd {
            "newmtl" => {
                let name = parts.collect::<Vec<_>>().join(" ");
                if !name.is_empty() {
                    let idx = *mat_map.entry(name.clone()).or_insert_with(|| {
                        let i = scene.materials.len();
                        scene.materials.push(IoMaterial {
                            name: name.clone(),
                            base_color: [1.0, 1.0, 1.0, 1.0],
                            roughness: 0.8,
                            metallic: 0.0,
                        });
                        i
                    });
                    current = Some(idx);
                }
            }
            "Kd" => {
                if let Some(mi) = current {
                    let toks: Vec<_> = parts.collect();
                    if toks.len() >= 3 {
                        scene.materials[mi].base_color[0] =
                            parse_f64(toks[0], "Kd.r")?.clamp(0.0, 1.0);
                        scene.materials[mi].base_color[1] =
                            parse_f64(toks[1], "Kd.g")?.clamp(0.0, 1.0);
                        scene.materials[mi].base_color[2] =
                            parse_f64(toks[2], "Kd.b")?.clamp(0.0, 1.0);
                    }
                }
            }
            "d" => {
                if let Some(mi) = current {
                    if let Some(t) = parts.next() {
                        scene.materials[mi].base_color[3] = parse_f64(t, "d")?.clamp(0.0, 1.0);
                    }
                }
            }
            "map_Kd" => {
                let rest = parts.collect::<Vec<_>>().join(" ");
                if !rest.is_empty() {
                    let _ = contain_path(base_dir, &rest, "/file")?;
                    scene.loss(
                        "texture_metadata_only",
                        rest,
                        "OBJ map_Kd texture image is not imported into scene materials",
                    );
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn parse(path: &Path, bytes: &[u8]) -> Result<IoScene, Error> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid("OBJ file is not valid UTF-8"))?;
    let base_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    let mut scene = IoScene::default();
    let mut global_v: Vec<[f64; 3]> = Vec::new();
    let mut global_vt: Vec<[f64; 2]> = Vec::new();
    let mut global_vn: Vec<[f64; 3]> = Vec::new();
    let mut mat_map: BTreeMap<String, usize> = BTreeMap::new();

    struct Builder {
        name: String,
        positions: Vec<[f64; 3]>,
        vert_remap: BTreeMap<usize, u32>,
        faces: Vec<Vec<u32>>,
        uvs: Vec<Vec<[f64; 2]>>,
        normals: Vec<Vec<[f64; 3]>>,
        face_mats: Vec<Option<usize>>,
        any_uv: bool,
        any_vn: bool,
        any_mat: bool,
    }
    impl Builder {
        fn new(name: String) -> Self {
            Self {
                name,
                positions: Vec::new(),
                vert_remap: BTreeMap::new(),
                faces: Vec::new(),
                uvs: Vec::new(),
                normals: Vec::new(),
                face_mats: Vec::new(),
                any_uv: false,
                any_vn: false,
                any_mat: false,
            }
        }
        fn finish(self, scene: &mut IoScene) {
            if self.faces.is_empty() && self.positions.is_empty() {
                return;
            }
            let mi = scene.meshes.len();
            let name = self.name.clone();
            scene.meshes.push(IoMesh {
                name: self.name,
                positions: self.positions,
                faces: self.faces,
                corner_uvs: self.any_uv.then_some(self.uvs),
                corner_normals: self.any_vn.then_some(self.normals),
                corner_colors: None,
                face_materials: self.any_mat.then_some(self.face_mats),
                ..IoMesh::default()
            });
            scene.nodes.push(IoNode {
                name,
                parent: None,
                mesh: Some(mi),
                skin: None,
                translation: [0.0, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
            });
        }
    }

    let mut current: Option<Builder> = None;
    let mut current_mat: Option<usize> = None;

    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(cmd) = parts.next() else {
            continue;
        };
        match cmd {
            "v" => {
                if global_v.len() >= MAX_VERTICES {
                    return Err(invalid(format!("OBJ exceeds vertex limit {MAX_VERTICES}")));
                }
                let t: Vec<_> = parts.collect();
                if t.len() < 3 {
                    return Err(invalid("OBJ v line requires 3 coordinates"));
                }
                global_v.push([
                    parse_f64(t[0], "v.x")?,
                    parse_f64(t[1], "v.y")?,
                    parse_f64(t[2], "v.z")?,
                ]);
            }
            "vt" => {
                let t: Vec<_> = parts.collect();
                if t.len() < 2 {
                    return Err(invalid("OBJ vt line requires at least 2 coordinates"));
                }
                global_vt.push([parse_f64(t[0], "vt.u")?, parse_f64(t[1], "vt.v")?]);
            }
            "vn" => {
                let t: Vec<_> = parts.collect();
                if t.len() < 3 {
                    return Err(invalid("OBJ vn line requires 3 coordinates"));
                }
                global_vn.push([
                    parse_f64(t[0], "vn.x")?,
                    parse_f64(t[1], "vn.y")?,
                    parse_f64(t[2], "vn.z")?,
                ]);
            }
            "o" | "g" => {
                let name = parts.collect::<Vec<_>>().join("_");
                let name = if name.is_empty() {
                    format!("object_{}", scene.meshes.len())
                } else {
                    name
                };
                if let Some(prev) = current.take() {
                    if !prev.faces.is_empty() {
                        prev.finish(&mut scene);
                    }
                }
                current = Some(Builder::new(name));
            }
            "mtllib" => {
                let rest = parts.collect::<Vec<_>>().join(" ");
                if !rest.is_empty() {
                    let mtl_path = contain_path(base_dir, &rest, "/file")?;
                    if mtl_path.exists() {
                        parse_mtl(&mtl_path, base_dir, &mut scene, &mut mat_map)?;
                    } else {
                        scene.loss("mtl_missing", rest, "referenced MTL file was not found");
                    }
                }
            }
            "usemtl" => {
                let name = parts.collect::<Vec<_>>().join(" ");
                current_mat = if name.is_empty() {
                    None
                } else {
                    Some(*mat_map.entry(name.clone()).or_insert_with(|| {
                        let i = scene.materials.len();
                        scene.materials.push(IoMaterial {
                            name: name.clone(),
                            ..IoMaterial::default()
                        });
                        i
                    }))
                };
            }
            "f" => {
                let b = current.get_or_insert_with(|| Builder::new("object_0".into()));
                if b.faces.len() >= MAX_FACES {
                    return Err(invalid(format!("OBJ exceeds face limit {MAX_FACES}")));
                }
                let verts: Vec<_> = parts.collect();
                if verts.len() < 3 || verts.len() > MAX_FACE_CORNERS {
                    return Err(invalid(format!(
                        "OBJ face must have 3 to {MAX_FACE_CORNERS} corners, got {}",
                        verts.len()
                    )));
                }
                let mut f_idx = Vec::with_capacity(verts.len());
                let mut f_uv = Vec::with_capacity(verts.len());
                let mut f_vn = Vec::with_capacity(verts.len());
                for token in verts {
                    let mut segs = token.split('/');
                    let v_tok = segs.next().unwrap_or("");
                    let gv = resolve_obj_index(v_tok, global_v.len(), "vertex")?;
                    let lv = match b.vert_remap.get(&gv) {
                        Some(&existing) => existing,
                        None => {
                            let id = b.positions.len() as u32;
                            b.positions.push(global_v[gv]);
                            b.vert_remap.insert(gv, id);
                            id
                        }
                    };
                    f_idx.push(lv);
                    if let Some(vt_tok) = segs.next().filter(|s| !s.is_empty()) {
                        let gvt = resolve_obj_index(vt_tok, global_vt.len(), "texcoord")?;
                        f_uv.push(global_vt[gvt]);
                        b.any_uv = true;
                    } else {
                        f_uv.push([0.0, 0.0]);
                    }
                    if let Some(vn_tok) = segs.next().filter(|s| !s.is_empty()) {
                        let gvn = resolve_obj_index(vn_tok, global_vn.len(), "normal")?;
                        f_vn.push(global_vn[gvn]);
                        b.any_vn = true;
                    } else {
                        f_vn.push([0.0, 0.0, 0.0]);
                    }
                }
                if current_mat.is_some() {
                    b.any_mat = true;
                }
                b.faces.push(f_idx);
                b.uvs.push(f_uv);
                b.normals.push(f_vn);
                b.face_mats.push(current_mat);
            }
            _ => {}
        }
    }

    if let Some(prev) = current.take() {
        prev.finish(&mut scene);
    }
    Ok(scene)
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

pub(crate) type ObjOutput = (Vec<u8>, Option<Vec<u8>>, usize);

pub(crate) fn write(io: &mut IoScene, mtl_name: &str) -> Result<ObjOutput, Error> {
    let mut obj = String::from("# Exported by formora-io\n");
    let mtl_bytes = if !io.materials.is_empty() {
        let _ = writeln!(obj, "mtllib {mtl_name}");
        let mut mtl = String::from("# Exported by formora-io\n");
        for mat in &io.materials {
            let _ = writeln!(mtl, "newmtl {}", mat.name);
            let _ = writeln!(
                mtl,
                "Kd {} {} {}",
                norm_f64(mat.base_color[0]),
                norm_f64(mat.base_color[1]),
                norm_f64(mat.base_color[2])
            );
            let _ = writeln!(mtl, "d {}", norm_f64(mat.base_color[3]));
        }
        Some(mtl.into_bytes())
    } else {
        None
    };

    let mut v_offset = 1usize;
    let mut vt_map: BTreeMap<[u64; 2], usize> = BTreeMap::new();
    let mut vt_list: Vec<[f64; 2]> = Vec::new();
    let mut vn_map: BTreeMap<[u64; 3], usize> = BTreeMap::new();
    let mut vn_list: Vec<[f64; 3]> = Vec::new();
    let mut triangles = 0usize;

    // Collect geometry lines separately so vt/vn tables stay sorted cleanly before faces?
    // OBJ permits interleaved v/vt/vn before the faces that reference them, which is simpler
    // and standard across tools.
    for (ni, node) in io.nodes.iter().enumerate() {
        let Some(mi) = node.mesh else {
            continue;
        };
        let mesh = &io.meshes[mi];
        let xf = world_matrix(io, ni);
        let norm_xf = xf.inverse().transpose();
        let _ = writeln!(obj, "o {}", node.name);

        for p in &mesh.positions {
            let wp = xf.transform_point3(DVec3::from_array(*p));
            let _ = writeln!(
                obj,
                "v {} {} {}",
                norm_f64(wp.x),
                norm_f64(wp.y),
                norm_f64(wp.z)
            );
        }

        let mut face_lines = Vec::with_capacity(mesh.faces.len());
        let mut last_mat: Option<usize> = None;

        for (fi, face) in mesh.faces.iter().enumerate() {
            if face.len() >= 3 {
                triangles += face.len() - 2;
            }
            if let Some(mat_idx) = mesh
                .face_materials
                .as_ref()
                .and_then(|fm| fm.get(fi).copied().flatten())
            {
                if last_mat != Some(mat_idx) && mat_idx < io.materials.len() {
                    face_lines.push(format!("usemtl {}", io.materials[mat_idx].name));
                    last_mat = Some(mat_idx);
                }
            }
            let mut line = String::from("f");
            for (ci, &vi) in face.iter().enumerate() {
                let v_idx = v_offset + vi as usize;
                let vt_opt = mesh
                    .corner_uvs
                    .as_ref()
                    .and_then(|u| u.get(fi))
                    .and_then(|r| r.get(ci))
                    .map(|uv| {
                        let key = [norm_f64(uv[0]).to_bits(), norm_f64(uv[1]).to_bits()];
                        if let Some(&id) = vt_map.get(&key) {
                            id
                        } else {
                            let id = vt_list.len() + 1;
                            vt_list.push([norm_f64(uv[0]), norm_f64(uv[1])]);
                            let _ = writeln!(obj, "vt {} {}", norm_f64(uv[0]), norm_f64(uv[1]));
                            vt_map.insert(key, id);
                            id
                        }
                    });
                let vn_opt = mesh
                    .corner_normals
                    .as_ref()
                    .and_then(|n| n.get(fi))
                    .and_then(|r| r.get(ci))
                    .map(|n| {
                        let wn = norm_xf
                            .transform_vector3(DVec3::from_array(*n))
                            .normalize_or_zero();
                        let arr = [norm_f64(wn.x), norm_f64(wn.y), norm_f64(wn.z)];
                        let key = [arr[0].to_bits(), arr[1].to_bits(), arr[2].to_bits()];
                        if let Some(&id) = vn_map.get(&key) {
                            id
                        } else {
                            let id = vn_list.len() + 1;
                            vn_list.push(arr);
                            let _ = writeln!(obj, "vn {} {} {}", arr[0], arr[1], arr[2]);
                            vn_map.insert(key, id);
                            id
                        }
                    });
                match (vt_opt, vn_opt) {
                    (Some(vt), Some(vn)) => {
                        let _ = write!(line, " {v_idx}/{vt}/{vn}");
                    }
                    (Some(vt), None) => {
                        let _ = write!(line, " {v_idx}/{vt}");
                    }
                    (None, Some(vn)) => {
                        let _ = write!(line, " {v_idx}//{vn}");
                    }
                    (None, None) => {
                        let _ = write!(line, " {v_idx}");
                    }
                }
            }
            face_lines.push(line);
        }
        for fl in face_lines {
            let _ = writeln!(obj, "{fl}");
        }
        v_offset += mesh.positions.len();
    }

    Ok((obj.into_bytes(), mtl_bytes, triangles))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obj_error_branches_and_parent_transform() {
        let p = Path::new("t.obj");
        assert!(parse(p, &[0xff, 0xfe]).is_err());
        assert!(parse(p, b"v 1 2\n").is_err());
        assert!(parse(p, b"v 1 2 nan\n").is_err());
        assert!(parse(p, b"vt 1\n").is_err());
        assert!(parse(p, b"vn 1 2\n").is_err());
        assert!(parse(p, b"v 0 0 0\nf 0 1 1\n").is_err());
        assert!(parse(p, b"v 0 0 0\nf 1 2 3\n").is_err());
        assert!(parse(p, b"v 0 0 0\nf 1 1\n").is_err());
        assert!(parse(p, b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1/abc 2 3\n").is_err());

        // Missing MTL logs loss item instead of failing.
        let s = parse(
            p,
            b"mtllib no_such.mtl\no a\no b\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl m\nf 1 2 3\n",
        )
        .unwrap();
        assert!(s.loss_report.iter().any(|l| l.kind == "mtl_missing"));
        assert_eq!(s.meshes.len(), 1);

        // Parent/child world transform on export.
        let mut io = IoScene {
            nodes: vec![
                IoNode {
                    name: "p".into(),
                    parent: None,
                    mesh: None,
                    skin: None,
                    translation: [1.0, 0.0, 0.0],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0, 1.0, 1.0],
                },
                IoNode {
                    name: "c".into(),
                    parent: Some(0),
                    mesh: Some(0),
                    skin: None,
                    translation: [0.0, 2.0, 0.0],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0, 1.0, 1.0],
                },
            ],
            meshes: vec![IoMesh {
                name: "tri".into(),
                positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                faces: vec![vec![0, 1, 2]],
                corner_uvs: None,
                corner_normals: None,
                corner_colors: None,
                face_materials: Some(vec![Some(0)]),
                ..IoMesh::default()
            }],
            materials: vec![IoMaterial::default()],
            ..IoScene::default()
        };
        let (bytes, mtl, tris) = write(&mut io, "out.mtl").unwrap();
        assert_eq!(tris, 1);
        assert!(mtl.is_some());
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("v 1 2 0"), "{text}");

        // Empty object/usemtl names and MTL with local map_Kd metadata.
        let tmp = std::env::temp_dir().join(format!("formora-obj-cov-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        std::fs::write(
            tmp.join("m.mtl"),
            "# mtl\n\nnewmtl a\nKd 1 0 0\nNs 10\nmap_Kd tex.png\n",
        )
        .unwrap();
        let s = parse(
            &tmp.join("x.obj"),
            b"mtllib m.mtl\no\nv 0 0 0\nv 1 0 0\nv 0 1 0\nusemtl\nf 1 2 3\n",
        )
        .unwrap();
        assert!(
            s.loss_report
                .iter()
                .any(|l| l.kind == "texture_metadata_only")
        );
        let _ = std::fs::remove_dir_all(&tmp);

        // Bad MTL floats, bad vn/vt indices, and oversized face (>1024 corners).
        let mut big = String::from("v 0 0 0\nf");
        for _ in 0..1025 {
            big.push_str(" 1");
        }
        assert!(parse(p, big.as_bytes()).is_err());
        assert!(parse(p, b"v 0 0 0\nf 1//99 1 1\n").is_err());
        assert!(parse(p, b"v 0 0 0\nf 1/99 1 1\n").is_err());
        assert!(parse(p, b"v 0 0 0\nvt 0 0\nvn 0 0 1\nf 1/1/1 1/1/1 1/1/1\n").is_ok());

        // Comments, blank lines, empty object, unknown command, and export with normals only (v//vn).
        let s = parse(
            p,
            b"# hi\n\ns off\no empty\no full\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
        )
        .unwrap();
        assert_eq!(s.meshes.len(), 1);
        let mut vn_only = IoScene {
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
                name: "m".into(),
                positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                faces: vec![vec![0, 1, 2]],
                corner_uvs: None,
                corner_normals: Some(vec![vec![[0.0, 0.0, 1.0]; 3]]),
                corner_colors: None,
                face_materials: None,
                ..IoMesh::default()
            }],
            ..IoScene::default()
        };
        let (out, _, _) = write(&mut vn_only, "unused.mtl").unwrap();
        assert!(String::from_utf8(out).unwrap().contains("1//1"));
    }
}
