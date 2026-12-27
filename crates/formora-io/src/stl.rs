//! Pure safe Rust binary LE and ASCII STL reader and writer.
use crate::{
    IoMesh, IoNode, IoScene, face_normal, norm_f32, norm_f64, pos_key_f32, pos_key_f64,
    triangulate_io_mesh,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::mesh::topology::{MAX_FACES, MAX_VERTICES};
use glam::{DMat4, DQuat, DVec3};
use std::collections::BTreeMap;
use std::fmt::Write as _;

fn invalid(msg: impl Into<String>) -> Error {
    Error::new(Code::IoInvalidFile, "/file", msg)
}

fn read_f32_le(bytes: &[u8], off: usize) -> f32 {
    norm_f32(f32::from_le_bytes([
        bytes[off],
        bytes[off + 1],
        bytes[off + 2],
        bytes[off + 3],
    ]))
}

pub(crate) fn parse(bytes: &[u8]) -> Result<IoScene, Error> {
    if bytes.is_empty() {
        return Err(invalid("STL file is empty"));
    }
    // Check binary STL exact length BEFORE allocating anything.
    if bytes.len() >= 84 {
        let tri_count = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]);
        let expected_len = 84u64 + u64::from(tri_count) * 50u64;
        if expected_len == bytes.len() as u64 {
            return parse_binary(bytes, tri_count as usize);
        }
    }
    let trimmed = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map(|i| &bytes[i..])
        .unwrap_or(&[]);
    if trimmed.starts_with(b"solid") {
        let text = std::str::from_utf8(bytes).map_err(|_| {
            invalid("STL file is neither valid binary STL nor valid UTF-8 ASCII STL")
        })?;
        if text.contains("facet") && text.contains("vertex") {
            return parse_ascii(text);
        }
    }
    Err(invalid(
        "STL file length does not match binary header (84 + 50 * triangles) and is not valid ASCII STL",
    ))
}

fn parse_binary(bytes: &[u8], tri_count: usize) -> Result<IoScene, Error> {
    if tri_count > MAX_FACES {
        return Err(invalid(format!("STL exceeds face limit {MAX_FACES}")));
    }
    let mut positions: Vec<[f64; 3]> = Vec::new();
    let mut weld_map: BTreeMap<[u32; 3], u32> = BTreeMap::new();
    let mut faces: Vec<Vec<u32>> = Vec::with_capacity(tri_count);
    let mut corner_normals: Vec<Vec<[f64; 3]>> = Vec::with_capacity(tri_count);
    let mut scene = IoScene::default();

    for i in 0..tri_count {
        let base = 84 + i * 50;
        let nx = f64::from(read_f32_le(bytes, base));
        let ny = f64::from(read_f32_le(bytes, base + 4));
        let nz = f64::from(read_f32_le(bytes, base + 8));
        if !nx.is_finite() || !ny.is_finite() || !nz.is_finite() {
            return Err(invalid(format!("STL triangle {i} has a non-finite normal")));
        }
        let mut tri_idx = [0u32; 3];
        for (v, slot) in tri_idx.iter_mut().enumerate() {
            let off = base + 12 + v * 12;
            let pf = [
                read_f32_le(bytes, off),
                read_f32_le(bytes, off + 4),
                read_f32_le(bytes, off + 8),
            ];
            if !pf.iter().all(|c| c.is_finite()) {
                return Err(invalid(format!(
                    "STL triangle {i} vertex {v} is not finite"
                )));
            }
            let key = pos_key_f32(pf);
            let idx = match weld_map.get(&key) {
                Some(&existing) => existing,
                None => {
                    if positions.len() >= MAX_VERTICES {
                        return Err(invalid(format!("STL exceeds vertex limit {MAX_VERTICES}")));
                    }
                    let id = positions.len() as u32;
                    positions.push([f64::from(pf[0]), f64::from(pf[1]), f64::from(pf[2])]);
                    weld_map.insert(key, id);
                    id
                }
            };
            *slot = idx;
        }
        if tri_idx[0] == tri_idx[1] || tri_idx[1] == tri_idx[2] || tri_idx[2] == tri_idx[0] {
            scene.loss(
                "degenerate_triangle_skipped",
                "stl",
                "skipped degenerate STL triangle",
            );
            continue;
        }
        faces.push(tri_idx.to_vec());
        corner_normals.push(vec![[nx, ny, nz]; 3]);
    }

    scene.meshes.push(IoMesh {
        name: "stl_mesh".into(),
        positions,
        faces,
        corner_uvs: None,
        corner_normals: Some(corner_normals),
        corner_colors: None,
        face_materials: None,
        ..IoMesh::default()
    });
    scene.nodes.push(IoNode {
        name: "stl_mesh".into(),
        parent: None,
        mesh: Some(0),
        skin: None,
        translation: [0.0, 0.0, 0.0],
        rotation: [0.0, 0.0, 0.0, 1.0],
        scale: [1.0, 1.0, 1.0],
    });
    Ok(scene)
}

fn parse_ascii(text: &str) -> Result<IoScene, Error> {
    let mut positions: Vec<[f64; 3]> = Vec::new();
    let mut weld_map: BTreeMap<[u64; 3], u32> = BTreeMap::new();
    let mut faces: Vec<Vec<u32>> = Vec::new();
    let mut corner_normals: Vec<Vec<[f64; 3]>> = Vec::new();
    let mut scene = IoScene::default();
    let mut cur_normal = [0.0, 0.0, 0.0];
    let mut cur_verts: Vec<u32> = Vec::with_capacity(3);
    let mut name = String::from("stl_mesh");

    for raw in text.lines() {
        let line = raw.trim();
        let mut parts = line.split_whitespace();
        let Some(cmd) = parts.next() else {
            continue;
        };
        match cmd {
            "solid" => {
                let n = parts.collect::<Vec<_>>().join("_");
                if !n.is_empty() {
                    name = n;
                }
            }
            "facet" => {
                if parts.next() == Some("normal") {
                    let t: Vec<_> = parts.collect();
                    if t.len() >= 3 {
                        cur_normal = [
                            parse_ascii_f64(t[0])?,
                            parse_ascii_f64(t[1])?,
                            parse_ascii_f64(t[2])?,
                        ];
                    }
                }
                cur_verts.clear();
            }
            "vertex" => {
                let t: Vec<_> = parts.collect();
                if t.len() < 3 {
                    return Err(invalid("ASCII STL vertex requires 3 coordinates"));
                }
                let p = [
                    parse_ascii_f64(t[0])?,
                    parse_ascii_f64(t[1])?,
                    parse_ascii_f64(t[2])?,
                ];
                let key = pos_key_f64(p);
                let idx = match weld_map.get(&key) {
                    Some(&existing) => existing,
                    None => {
                        if positions.len() >= MAX_VERTICES {
                            return Err(invalid(format!(
                                "STL exceeds vertex limit {MAX_VERTICES}"
                            )));
                        }
                        let id = positions.len() as u32;
                        positions.push(p);
                        weld_map.insert(key, id);
                        id
                    }
                };
                cur_verts.push(idx);
            }
            "endfacet" => {
                if cur_verts.len() != 3 {
                    return Err(invalid("ASCII STL facet must contain exactly 3 vertices"));
                }
                if faces.len() >= MAX_FACES {
                    return Err(invalid(format!("STL exceeds face limit {MAX_FACES}")));
                }
                if cur_verts[0] == cur_verts[1]
                    || cur_verts[1] == cur_verts[2]
                    || cur_verts[2] == cur_verts[0]
                {
                    scene.loss(
                        "degenerate_triangle_skipped",
                        &name,
                        "skipped degenerate STL triangle",
                    );
                } else {
                    faces.push(cur_verts.clone());
                    corner_normals.push(vec![cur_normal; 3]);
                }
                cur_verts.clear();
            }
            _ => {}
        }
    }

    scene.meshes.push(IoMesh {
        name: name.clone(),
        positions,
        faces,
        corner_uvs: None,
        corner_normals: Some(corner_normals),
        corner_colors: None,
        face_materials: None,
        ..IoMesh::default()
    });
    scene.nodes.push(IoNode {
        name,
        parent: None,
        mesh: Some(0),
        skin: None,
        translation: [0.0, 0.0, 0.0],
        rotation: [0.0, 0.0, 0.0, 1.0],
        scale: [1.0, 1.0, 1.0],
    });
    Ok(scene)
}

fn parse_ascii_f64(tok: &str) -> Result<f64, Error> {
    let v: f64 = tok
        .parse()
        .map_err(|_| invalid(format!("invalid STL number {}", quoted(tok))))?;
    if !v.is_finite() {
        return Err(invalid(format!("non-finite STL number {}", quoted(tok))));
    }
    Ok(norm_f64(v))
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

type WorldTriangle = ([f64; 3], [[f64; 3]; 3]);

fn collect_world_triangles(io: &mut IoScene) -> Result<Vec<WorldTriangle>, Error> {
    let mut out = Vec::new();
    let mut loss = std::mem::take(&mut io.loss_report);
    for (ni, node) in io.nodes.iter().enumerate() {
        let Some(mi) = node.mesh else {
            continue;
        };
        let xf = world_matrix(io, ni);
        let (positions, tris, _, _, _, _) = triangulate_io_mesh(&io.meshes[mi], &mut loss)?;
        for tri in tris {
            let p0 = xf
                .transform_point3(DVec3::from_array(positions[tri[0] as usize]))
                .to_array();
            let p1 = xf
                .transform_point3(DVec3::from_array(positions[tri[1] as usize]))
                .to_array();
            let p2 = xf
                .transform_point3(DVec3::from_array(positions[tri[2] as usize]))
                .to_array();
            let n = face_normal(p0, p1, p2);
            out.push((n, [p0, p1, p2]));
        }
    }
    if !io.materials.is_empty() {
        loss.push(crate::LossItem {
            kind: "materials_omitted".into(),
            target: "stl".into(),
            message: "STL does not store materials, UVs or vertex colors".into(),
        });
    }
    io.loss_report = loss;
    Ok(out)
}

pub(crate) fn write_binary(io: &mut IoScene) -> Result<(Vec<u8>, usize), Error> {
    let tris = collect_world_triangles(io)?;
    let count = u32::try_from(tris.len()).map_err(|_| {
        Error::new(
            Code::IoInvalidFile,
            "/output",
            "STL triangle count exceeds u32",
        )
    })?;
    let mut out = Vec::with_capacity(84 + tris.len() * 50);
    out.resize(80, 0);
    out.extend_from_slice(&count.to_le_bytes());
    for (n, verts) in &tris {
        for c in n {
            out.extend_from_slice(&norm_f32(*c as f32).to_le_bytes());
        }
        for v in verts {
            for c in v {
                out.extend_from_slice(&norm_f32(*c as f32).to_le_bytes());
            }
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    Ok((out, tris.len()))
}

pub(crate) fn write_ascii(io: &mut IoScene) -> Result<(Vec<u8>, usize), Error> {
    let tris = collect_world_triangles(io)?;
    let mut text = String::from("solid formora\n");
    for (n, verts) in &tris {
        let _ = writeln!(
            text,
            "  facet normal {} {} {}",
            norm_f64(n[0]),
            norm_f64(n[1]),
            norm_f64(n[2])
        );
        text.push_str("    outer loop\n");
        for v in verts {
            let _ = writeln!(
                text,
                "      vertex {} {} {}",
                norm_f64(v[0]),
                norm_f64(v[1]),
                norm_f64(v[2])
            );
        }
        text.push_str("    endloop\n  endfacet\n");
    }
    text.push_str("endsolid formora\n");
    Ok((text.into_bytes(), tris.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stl_error_and_degenerate_branches() {
        assert!(parse(b"").is_err());
        assert!(parse(b"not an stl file").is_err());
        assert!(parse(b"solid x\nfacet normal 0 0 1\nvertex 0 0\nendfacet\nendsolid\n").is_err());
        assert!(
            parse(b"solid x\nfacet normal 0 0 1\nvertex 0 0 nan\nendfacet\nendsolid\n").is_err()
        );
        assert!(parse(b"solid x\nfacet normal 0 0 1\nvertex 0 0 0\nendfacet\nendsolid\n").is_err());
        let degen_ascii = b"solid d\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 0 0 0\nvertex 1 0 0\nendloop\nendfacet\nendsolid\n";
        let s = parse(degen_ascii).unwrap();
        assert!(s.meshes[0].faces.is_empty());
        assert!(!s.loss_report.is_empty());

        // Binary STL with degenerate triangle and non-finite normal.
        let mut bin = vec![0u8; 84 + 50];
        bin[80..84].copy_from_slice(&1u32.to_le_bytes());
        let s = parse(&bin).unwrap();
        assert!(s.meshes[0].faces.is_empty());
        bin[84..88].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(parse(&bin).is_err());

        // Binary export with materials records loss item and walks parent transform.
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
                    translation: [0.0, 0.0, 0.0],
                    rotation: [0.0, 0.0, 0.0, 1.0],
                    scale: [1.0, 1.0, 1.0],
                },
            ],
            meshes: vec![IoMesh {
                name: "tri".into(),
                positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                faces: vec![vec![0, 1, 2]],
                ..IoMesh::default()
            }],
            materials: vec![crate::IoMaterial::default()],
            ..IoScene::default()
        };
        let (b, n) = write_binary(&mut io).unwrap();
        assert_eq!(n, 1);
        assert_eq!(b.len(), 134);
        assert!(io.loss_report.iter().any(|l| l.kind == "materials_omitted"));

        // Non-finite binary vertex and solid-prefixed non-ASCII data.
        let mut bad_v = vec![0u8; 84 + 50];
        bad_v[80..84].copy_from_slice(&1u32.to_le_bytes());
        bad_v[96..100].copy_from_slice(&f32::INFINITY.to_le_bytes());
        assert!(parse(&bad_v).is_err());
        assert!(parse(b"solid header without facets").is_err());
        assert!(
            parse(b"solid x\nfacet normal 0 0 bad\nvertex 0 0 0\nendfacet\nendsolid\n").is_err()
        );
        assert!(parse(b"solid \xff\xfe").is_err());
        let mut empty_bin = vec![0u8; 84];
        empty_bin[80..84].copy_from_slice(&0u32.to_le_bytes());
        assert!(parse(&empty_bin).unwrap().meshes[0].faces.is_empty());
        assert!(parse(b"solid a\n\nfacet\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid\n").unwrap().meshes[0].faces.len() == 1);
    }
}
