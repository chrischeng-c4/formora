//! Export cached simulation frames to OBJ, PLY, or raw voxel files.
use formora_core::error::{Code, Error};
use formora_core::operation::{ExternalContext, Result};
use formora_core::scene::{EntityKind, Geometry};
use formora_core::sim_cache::{
    ChannelData, ChannelKind, cache_not_found, cache_stale, check_cache_id, decode_channel,
    frame_missing, is_manifest_stale, map_corrupt, parse_cache_asset_id,
};
use formora_mesh::tessellate_valid;
use glam::{DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

fn default_cache() -> String {
    "main".into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Obj,
    Ply,
    Voxel,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SimExport {
    /// Cache identifier (default `"main"`).
    #[serde(default = "default_cache")]
    pub cache: String,
    /// Frame number to export.
    pub frame: u32,
    /// Export format: `obj`, `ply`, or `voxel`.
    pub format: ExportFormat,
    /// Output file or directory path.
    pub output: PathBuf,
    /// Optional entity filter.
    #[serde(default)]
    pub entity: Option<String>,
    /// Allow exporting a stale cache.
    #[serde(default)]
    pub allow_stale: bool,
    /// Replace existing output files.
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct SimExportOutput {
    pub cache: String,
    pub frame: u32,
    pub format: ExportFormat,
    pub files: Vec<PathBuf>,
}

pub fn run(cx: &mut ExternalContext, input: SimExport) -> Result<SimExportOutput> {
    check_cache_id(&input.cache, "/cache")?;
    let scene = cx.scene()?;
    let manifest = scene
        .sim_caches
        .get(&input.cache)
        .ok_or_else(|| cache_not_found(&input.cache, "/cache"))?;
    if is_manifest_stale(scene, manifest) && !input.allow_stale {
        return Err(cache_stale(&input.cache, "/cache"));
    }
    let frame_map = manifest
        .frames
        .get(&input.frame)
        .ok_or_else(|| frame_missing(&input.cache, input.frame, "/frame"))?;

    let mut files = Vec::new();
    match input.format {
        ExportFormat::Obj => {
            let treat_as_dir = input.output.is_dir()
                || input
                    .output
                    .to_str()
                    .is_some_and(|s| s.ends_with('/') || s.ends_with('\\'));
            if treat_as_dir {
                fs::create_dir_all(&input.output).map_err(|e| {
                    Error::new(
                        Code::ProjectIo,
                        "/output",
                        format!("cannot create output directory: {e}"),
                    )
                })?;
            }
            if let Some(vm_id_str) = frame_map.get(ChannelKind::VariableMesh.as_str()) {
                let vm_id = parse_cache_asset_id(vm_id_str, "/frame/variable_mesh")?;
                let raw = cx
                    .asset(&vm_id)
                    .map_err(|e| map_corrupt("/frame/variable_mesh", e))?;
                let ChannelData::VariableMesh(meshes) =
                    decode_channel(&raw, "/frame/variable_mesh")?
                else {
                    return Err(Error::new(
                        Code::SimCacheCorrupt,
                        "/frame/variable_mesh",
                        "unexpected channel kind",
                    ));
                };
                for (entity_id, sample) in &meshes {
                    if let Some(filter) = &input.entity {
                        if entity_id != filter {
                            continue;
                        }
                    }
                    let mut text = String::new();
                    let _ = writeln!(
                        text,
                        "# Formora sim.export cache={} frame={} entity={}",
                        input.cache, input.frame, entity_id
                    );
                    for p in &sample.positions {
                        let _ = writeln!(text, "v {:.17} {:.17} {:.17}", p[0], p[1], p[2]);
                    }
                    for t in &sample.triangles {
                        let _ = writeln!(text, "f {} {} {}", t[0] + 1, t[1] + 1, t[2] + 1);
                    }
                    let out_path = if treat_as_dir {
                        input.output.join(format!("{entity_id}.obj"))
                    } else {
                        input.output.clone()
                    };
                    write_file(&out_path, text.as_bytes(), input.overwrite)?;
                    files.push(out_path);
                    if !treat_as_dir {
                        break;
                    }
                }
            } else {
                let rb_id_str = frame_map
                    .get(ChannelKind::RigidBodies.as_str())
                    .ok_or_else(|| {
                        Error::new(
                            Code::SimFrameMissing,
                            "/frame",
                            "frame has no rigid_bodies or variable_mesh channel to export as OBJ",
                        )
                    })?;
                let rb_id = parse_cache_asset_id(rb_id_str, "/frame/rigid_bodies")?;
                let raw = cx
                    .asset(&rb_id)
                    .map_err(|e| map_corrupt("/frame/rigid_bodies", e))?;
                let ChannelData::RigidBodies(bodies) = decode_channel(&raw, "/frame/rigid_bodies")?
                else {
                    return Err(Error::new(
                        Code::SimCacheCorrupt,
                        "/frame/rigid_bodies",
                        "unexpected channel kind",
                    ));
                };
                let evaluated = cx.registry().evaluate(scene)?;
                for (entity_id, sample) in &bodies {
                    if let Some(filter) = &input.entity {
                        if entity_id != filter {
                            continue;
                        }
                    }
                    let Some(element) = evaluated.elements.get(entity_id) else {
                        continue;
                    };
                    let EntityKind::Mesh { geometry, .. } = &element.content else {
                        continue;
                    };
                    let (verts, tris) = extract_geometry(scene, geometry)?;
                    let (scale, _, _) = element.world_matrix().to_scale_rotation_translation();
                    let rot = DQuat::from_xyzw(
                        sample.rotation[0],
                        sample.rotation[1],
                        sample.rotation[2],
                        sample.rotation[3],
                    )
                    .normalize();
                    let xform = DMat4::from_scale_rotation_translation(
                        scale,
                        rot,
                        DVec3::from_array(sample.position),
                    );
                    let mut text = String::new();
                    let _ = writeln!(
                        text,
                        "# Formora sim.export cache={} frame={} entity={}",
                        input.cache, input.frame, entity_id
                    );
                    for v in &verts {
                        let p = xform.transform_point3(DVec3::from_array(*v));
                        let _ = writeln!(text, "v {:.17} {:.17} {:.17}", p.x, p.y, p.z);
                    }
                    for t in &tris {
                        let _ = writeln!(text, "f {} {} {}", t[0] + 1, t[1] + 1, t[2] + 1);
                    }
                    let out_path = if treat_as_dir {
                        input.output.join(format!("{entity_id}.obj"))
                    } else {
                        input.output.clone()
                    };
                    write_file(&out_path, text.as_bytes(), input.overwrite)?;
                    files.push(out_path);
                    if !treat_as_dir {
                        break;
                    }
                }
            }
            if files.is_empty() {
                if let Some(filter) = &input.entity {
                    return Err(Error::new(
                        Code::EntityNotFound,
                        "/entity",
                        format!("entity \"{filter}\" was not found in frame {}", input.frame),
                    ));
                }
            }
        }
        ExportFormat::Ply => {
            let mut text = String::from("ply\nformat ascii 1.0\n");
            let mut pts: Vec<[f64; 3]> = Vec::new();
            if let Some(pid_str) = frame_map.get(ChannelKind::Points.as_str()) {
                let pid = parse_cache_asset_id(pid_str, "/frame/points")?;
                let raw = cx
                    .asset(&pid)
                    .map_err(|e| map_corrupt("/frame/points", e))?;
                if let ChannelData::Points(clouds) = decode_channel(&raw, "/frame/points")? {
                    for (id, c) in clouds {
                        if input.entity.as_ref().is_none_or(|f| f == &id) {
                            pts.extend(c.positions);
                        }
                    }
                }
            } else if let Some(rb_id_str) = frame_map.get(ChannelKind::RigidBodies.as_str()) {
                let rb_id = parse_cache_asset_id(rb_id_str, "/frame/rigid_bodies")?;
                let raw = cx
                    .asset(&rb_id)
                    .map_err(|e| map_corrupt("/frame/rigid_bodies", e))?;
                if let ChannelData::RigidBodies(bodies) =
                    decode_channel(&raw, "/frame/rigid_bodies")?
                {
                    for (id, s) in bodies {
                        if input.entity.as_ref().is_none_or(|f| f == &id) {
                            pts.push(s.position);
                        }
                    }
                }
            }
            let _ = writeln!(text, "element vertex {}", pts.len());
            text.push_str("property double x\nproperty double y\nproperty double z\nend_header\n");
            for p in pts {
                let _ = writeln!(text, "{:.17} {:.17} {:.17}", p[0], p[1], p[2]);
            }
            write_file(&input.output, text.as_bytes(), input.overwrite)?;
            files.push(input.output);
        }
        ExportFormat::Voxel => {
            let vid_str = frame_map.get(ChannelKind::Voxels.as_str()).ok_or_else(|| {
                Error::new(
                    Code::SimFrameMissing,
                    "/frame",
                    "frame has no voxels channel to export",
                )
            })?;
            let vid = parse_cache_asset_id(vid_str, "/frame/voxels")?;
            let raw = cx
                .asset(&vid)
                .map_err(|e| map_corrupt("/frame/voxels", e))?;
            write_file(&input.output, &raw, input.overwrite)?;
            files.push(input.output);
        }
    }

    Ok(SimExportOutput {
        cache: input.cache,
        frame: input.frame,
        format: input.format,
        files,
    })
}

fn write_file(path: &Path, bytes: &[u8], overwrite: bool) -> Result<()> {
    if !overwrite && path.symlink_metadata().is_ok() {
        return Err(Error::new(
            Code::IoOutputExists,
            "/output",
            format!("output file {} already exists", path.display()),
        )
        .hint("pass overwrite: true or choose another path"));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                Error::new(
                    Code::ProjectIo,
                    "/output",
                    format!("cannot create parent folder: {e}"),
                )
            })?;
        }
    }
    fs::write(path, bytes).map_err(|e| {
        Error::new(
            Code::ProjectIo,
            "/output",
            format!("cannot write output file: {e}"),
        )
    })
}

type IndexedMesh = (Vec<[f64; 3]>, Vec<[usize; 3]>);

/// Extracts local-space vertices and outward-wound triangles for a scene geometry.
fn extract_geometry(
    scene: &formora_core::scene::Scene,
    geometry: &Geometry,
) -> Result<IndexedMesh> {
    match geometry {
        Geometry::Cube { size } => {
            let hx = size[0] * 0.5;
            let hy = size[1] * 0.5;
            let hz = size[2] * 0.5;
            let verts = vec![
                [-hx, -hy, -hz], // 0
                [hx, -hy, -hz],  // 1
                [hx, hy, -hz],   // 2
                [-hx, hy, -hz],  // 3
                [-hx, -hy, hz],  // 4
                [hx, -hy, hz],   // 5
                [hx, hy, hz],    // 6
                [-hx, hy, hz],   // 7
            ];
            let tris = vec![
                [0, 2, 1],
                [0, 3, 2],
                [4, 5, 6],
                [4, 6, 7],
                [0, 1, 5],
                [0, 5, 4],
                [2, 3, 7],
                [2, 7, 6],
                [0, 4, 7],
                [0, 7, 3],
                [1, 2, 6],
                [1, 6, 5],
            ];
            Ok((verts, tris))
        }
        Geometry::Plane { .. } => {
            let verts = geometry.corners();
            Ok((verts, vec![[0, 1, 3], [0, 3, 2]]))
        }
        Geometry::Asset { id } => {
            let asset = scene.mesh(id)?;
            let mut indices = BTreeMap::new();
            let mut verts = Vec::with_capacity(asset.vertices.len());
            for (vid, pos) in &asset.vertices {
                indices.insert(vid.as_str(), verts.len());
                verts.push(*pos);
            }
            let mut tris = Vec::with_capacity(asset.triangles.len());
            for tri in asset.triangles.values() {
                tris.push(tri.vertices.each_ref().map(|v| indices[v.as_str()]));
            }
            for poly_tri in tessellate_valid(asset).triangles {
                let poly = &asset.polygons[&poly_tri.polygon];
                tris.push(poly_tri.corners.map(|c| indices[poly.vertices[c].as_str()]));
            }
            Ok((verts, tris))
        }
    }
}
