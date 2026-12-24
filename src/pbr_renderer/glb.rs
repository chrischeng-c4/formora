//! Pure-Rust spec-compliant glTF 2.0 binary (`.glb`) loader with mipmap synthesis.
//!
//! Converts glTF's right-handed Y-up coordinate space to Formora/Blender right-handed Z-up
//! via `(x, y, z) -> (x, -z, y)` (determinant `+1`), expands non-RGBA PNGs cleanly, computes
//! tangent vectors for normal mapping, and generates gamma-aware / renormalized mipmap pyramids.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;

use bytemuck::{Pod, Zeroable};
use glam::{DMat4, DQuat, DVec3, Vec2, Vec3, Vec4};
use serde_json::Value;

const GLB_MAGIC: u32 = 0x4654_6C67;
const GLB_VERSION: u32 = 2;
const CHUNK_JSON: u32 = 0x4E4F_534A;
const CHUNK_BIN: u32 = 0x004E_4942;

/// Packed PBR vertex uploaded to the GPU (`64 bytes`, 16-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct PbrVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub tangent: [f32; 4],
    pub color: [f32; 4],
}

/// Texture sampling modes mapped from glTF 2.0 sampler descriptors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WrapMode {
    Repeat,
    ClampToEdge,
    MirroredRepeat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureSamplerSpec {
    pub wrap_u: WrapMode,
    pub wrap_v: WrapMode,
    pub linear: bool,
}

impl Default for TextureSamplerSpec {
    fn default() -> Self {
        Self {
            wrap_u: WrapMode::Repeat,
            wrap_v: WrapMode::Repeat,
            linear: true,
        }
    }
}

/// Decoded 8-bit image with generated mipmap levels (`level 0 = full res` down to `1x1`).
#[derive(Debug, Clone)]
pub struct DecodedTexture {
    pub width: u32,
    pub height: u32,
    pub is_srgb: bool,
    pub sampler: TextureSamplerSpec,
    pub mips: Vec<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureSemantic {
    AlbedoSrgb,
    NormalMap,
    LinearData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlphaMode {
    Opaque,
    Mask,
    Blend,
}

/// Resolved glTF 2.0 metallic-roughness PBR material.
#[derive(Debug, Clone)]
pub struct PbrMaterial {
    pub name: String,
    pub base_color_factor: [f32; 4],
    pub metallic_factor: f32,
    pub roughness_factor: f32,
    pub normal_scale: f32,
    pub emissive_factor: [f32; 3],
    pub alpha_mode: AlphaMode,
    pub alpha_cutoff: f32,
    pub double_sided: bool,
    pub base_color_tex: Option<usize>,
    pub normal_tex: Option<usize>,
    pub metallic_roughness_tex: Option<usize>,
    pub occlusion_tex: Option<usize>,
}

impl Default for PbrMaterial {
    fn default() -> Self {
        Self {
            name: "default".to_string(),
            base_color_factor: [1.0, 1.0, 1.0, 1.0],
            metallic_factor: 1.0,
            roughness_factor: 1.0,
            normal_scale: 1.0,
            emissive_factor: [0.0, 0.0, 0.0],
            alpha_mode: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
            base_color_tex: None,
            normal_tex: None,
            metallic_roughness_tex: None,
            occlusion_tex: None,
        }
    }
}

/// One draw batch corresponding to a glTF mesh primitive placed in world Z-up space.
#[derive(Debug, Clone)]
pub struct PbrPrimitive {
    pub name: String,
    pub material_index: usize,
    pub vertices: Vec<PbrVertex>,
    pub indices: Vec<u32>,
    pub bbox_min: [f32; 3],
    pub bbox_max: [f32; 3],
    pub is_backdrop_like: bool,
}

/// Complete decoded `.glb` scene ready for GPU upload.
#[derive(Debug, Clone)]
pub struct LoadedGlbScene {
    pub primitives: Vec<PbrPrimitive>,
    pub materials: Vec<PbrMaterial>,
    pub textures: Vec<DecodedTexture>,
    pub full_bbox_min: [f32; 3],
    pub full_bbox_max: [f32; 3],
    pub core_bbox_min: [f32; 3],
    pub core_bbox_max: [f32; 3],
    pub mesh_count: usize,
    pub triangle_count: usize,
}

/// Convert glTF Y-up `(x, y, z)` to Formora/Blender Z-up `(x, -z, y)` (determinant `+1`).
#[inline]
pub fn y_up_to_z_up_matrix() -> DMat4 {
    DMat4::from_cols_array(&[
        1.0, 0.0, 0.0, 0.0, // col 0: X -> +X
        0.0, 0.0, 1.0, 0.0, // col 1: Y -> +Z
        0.0, -1.0, 0.0, 0.0, // col 2: Z -> -Y
        0.0, 0.0, 0.0, 1.0,
    ])
}

pub fn load_glb_file(path: &Path) -> Result<LoadedGlbScene, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("Failed reading GLB {}: {e}", path.display()))?;
    load_glb_bytes(&bytes)
}

pub fn load_glb_bytes(bytes: &[u8]) -> Result<LoadedGlbScene, String> {
    if bytes.len() < 12 {
        return Err("GLB truncated: shorter than 12-byte header".to_string());
    }
    let magic = read_u32_le(bytes, 0)?;
    let version = read_u32_le(bytes, 4)?;
    let total_len = read_u32_le(bytes, 8)? as usize;
    if magic != GLB_MAGIC {
        return Err(format!("Invalid GLB magic: 0x{magic:08x}"));
    }
    if version != GLB_VERSION {
        return Err(format!("Unsupported GLB version: {version}"));
    }
    if total_len > bytes.len() || total_len < 12 {
        return Err(format!(
            "Invalid GLB length header {total_len} for {} bytes",
            bytes.len()
        ));
    }

    let mut offset = 12usize;
    let mut json_slice: Option<&[u8]> = None;
    let mut bin_slice: &[u8] = &[];

    while offset + 8 <= total_len {
        let chunk_len = read_u32_le(bytes, offset)? as usize;
        let chunk_type = read_u32_le(bytes, offset + 4)?;
        let data_start = offset + 8;
        let data_end = data_start
            .checked_add(chunk_len)
            .ok_or_else(|| "GLB chunk length overflow".to_string())?;
        if data_end > total_len {
            return Err("GLB chunk extends past declared file length".to_string());
        }
        match chunk_type {
            CHUNK_JSON if json_slice.is_none() => json_slice = Some(&bytes[data_start..data_end]),
            CHUNK_BIN if bin_slice.is_empty() => bin_slice = &bytes[data_start..data_end],
            _ => {}
        }
        offset = data_end;
    }

    let json_bytes = json_slice.ok_or_else(|| "GLB missing JSON chunk".to_string())?;
    let root: Value =
        serde_json::from_slice(json_bytes).map_err(|e| format!("Invalid GLB JSON: {e}"))?;

    parse_gltf_scene(&root, bin_slice)
}

fn parse_gltf_scene(root: &Value, bin: &[u8]) -> Result<LoadedGlbScene, String> {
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
    let images_json = root
        .get("images")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let samplers_json = root
        .get("samplers")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let textures_json = root
        .get("textures")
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

    // Decode each raw image bytes once, then build semantic mipmaps cleanly (normal vs sRGB vs linear).
    let mut raw_rgba_cache: HashMap<usize, (u32, u32, Vec<u8>)> = HashMap::new();
    let mut semantic_tex_cache: HashMap<(usize, u8), usize> = HashMap::new();
    let mut decoded_textures: Vec<DecodedTexture> = Vec::new();

    let mut resolve_texture =
        |tex_idx_val: Option<usize>, semantic: TextureSemantic| -> Result<Option<usize>, String> {
            let Some(gltf_tex_idx) = tex_idx_val else {
                return Ok(None);
            };
            let tex_obj = textures_json
                .get(gltf_tex_idx)
                .ok_or_else(|| format!("Texture index {gltf_tex_idx} out of bounds"))?;
            let Some(img_idx) = tex_obj
                .get("source")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
            else {
                return Ok(None);
            };
            let sampler_spec = tex_obj
                .get("sampler")
                .and_then(Value::as_u64)
                .and_then(|s| samplers_json.get(s as usize))
                .map(parse_sampler)
                .unwrap_or_default();

            let sem_tag = match semantic {
                TextureSemantic::AlbedoSrgb => 0u8,
                TextureSemantic::NormalMap => 1u8,
                TextureSemantic::LinearData => 2u8,
            };
            let key = (img_idx, sem_tag);
            if let Some(&existing) = semantic_tex_cache.get(&key) {
                return Ok(Some(existing));
            }

            if let std::collections::hash_map::Entry::Vacant(e) = raw_rgba_cache.entry(img_idx) {
                let img_obj = images_json
                    .get(img_idx)
                    .ok_or_else(|| format!("Image index {img_idx} out of bounds"))?;
                let decoded = decode_gltf_image(img_obj, buffer_views, bin)?;
                e.insert(decoded);
            }
            let (w, h, rgba) = raw_rgba_cache
                .get(&img_idx)
                .expect("inserted above")
                .clone();
            let mips = generate_mipmap_pyramid(w, h, rgba, semantic);
            let out_idx = decoded_textures.len();
            decoded_textures.push(DecodedTexture {
                width: w,
                height: h,
                is_srgb: semantic == TextureSemantic::AlbedoSrgb,
                sampler: sampler_spec,
                mips,
            });
            semantic_tex_cache.insert(key, out_idx);
            Ok(Some(out_idx))
        };

    let mut materials = Vec::with_capacity(materials_json.len().max(1));
    for (idx, m) in materials_json.iter().enumerate() {
        let name = m
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("material_{idx}"));
        let pbr = m.get("pbrMetallicRoughness").unwrap_or(&Value::Null);
        let base_color_factor =
            read_f32_array::<4>(pbr.get("baseColorFactor"), [1.0, 1.0, 1.0, 1.0]);
        let metallic_factor = pbr
            .get("metallicFactor")
            .and_then(Value::as_f64)
            .unwrap_or(1.0) as f32;
        let roughness_factor = pbr
            .get("roughnessFactor")
            .and_then(Value::as_f64)
            .unwrap_or(1.0) as f32;
        let normal_scale = m
            .get("normalTexture")
            .and_then(|v| v.get("scale"))
            .and_then(Value::as_f64)
            .unwrap_or(1.0) as f32;
        let emissive_factor = read_f32_array::<3>(m.get("emissiveFactor"), [0.0, 0.0, 0.0]);
        let double_sided = m
            .get("doubleSided")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let alpha_mode = match m.get("alphaMode").and_then(Value::as_str) {
            Some("MASK") => AlphaMode::Mask,
            Some("BLEND") => AlphaMode::Blend,
            _ => AlphaMode::Opaque,
        };
        let alpha_cutoff = m.get("alphaCutoff").and_then(Value::as_f64).unwrap_or(0.5) as f32;

        let base_tex_id = pbr
            .get("baseColorTexture")
            .and_then(|v| v.get("index"))
            .and_then(Value::as_u64)
            .map(|v| v as usize);
        let normal_tex_id = m
            .get("normalTexture")
            .and_then(|v| v.get("index"))
            .and_then(Value::as_u64)
            .map(|v| v as usize);
        let mr_tex_id = pbr
            .get("metallicRoughnessTexture")
            .and_then(|v| v.get("index"))
            .and_then(Value::as_u64)
            .map(|v| v as usize);
        let occ_tex_id = m
            .get("occlusionTexture")
            .and_then(|v| v.get("index"))
            .and_then(Value::as_u64)
            .map(|v| v as usize);

        materials.push(PbrMaterial {
            name,
            base_color_factor,
            metallic_factor,
            roughness_factor,
            normal_scale,
            emissive_factor,
            alpha_mode,
            alpha_cutoff,
            double_sided,
            base_color_tex: resolve_texture(base_tex_id, TextureSemantic::AlbedoSrgb)?,
            normal_tex: resolve_texture(normal_tex_id, TextureSemantic::NormalMap)?,
            metallic_roughness_tex: resolve_texture(mr_tex_id, TextureSemantic::LinearData)?,
            occlusion_tex: resolve_texture(occ_tex_id, TextureSemantic::LinearData)?,
        });
    }
    if materials.is_empty() {
        materials.push(PbrMaterial::default());
    }

    // Collect `(mesh_idx, world_transform_z_up, node_name)` by traversing scene root nodes.
    let mut placements: Vec<(usize, DMat4, String)> = Vec::new();
    let root_nodes = scene_root_nodes(root, nodes_json);
    let y_to_z = y_up_to_z_up_matrix();
    for node_idx in root_nodes {
        collect_node_placements(node_idx, DMat4::IDENTITY, nodes_json, &mut placements)?;
    }
    if placements.is_empty() && !meshes_json.is_empty() {
        for (idx, mesh) in meshes_json.iter().enumerate() {
            let name = mesh
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("mesh")
                .to_string();
            placements.push((idx, DMat4::IDENTITY, name));
        }
    }

    let mut primitives = Vec::new();
    let mut triangle_count = 0usize;

    for (mesh_idx, world_y_up, node_name) in &placements {
        let mesh_obj = meshes_json
            .get(*mesh_idx)
            .ok_or_else(|| format!("Mesh index {mesh_idx} out of bounds"))?;
        let world_z_up = y_to_z * *world_y_up;
        let prims = mesh_obj
            .get("primitives")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        for (p_idx, prim) in prims.iter().enumerate() {
            let mode = prim.get("mode").and_then(Value::as_u64).unwrap_or(4);
            if mode != 4 {
                continue; // Non-triangle primitive modes skipped cleanly
            }
            let attrs = prim
                .get("attributes")
                .and_then(Value::as_object)
                .ok_or_else(|| "glTF primitive missing attributes".to_string())?;
            let pos_acc = attrs
                .get("POSITION")
                .and_then(Value::as_u64)
                .ok_or_else(|| "glTF primitive missing POSITION attribute".to_string())?
                as usize;
            let positions = read_vec3_accessor(accessors, buffer_views, bin, pos_acc)?;
            if positions.is_empty() {
                continue;
            }

            let normals = match attrs.get("NORMAL").and_then(Value::as_u64) {
                Some(acc) => Some(read_vec3_accessor(
                    accessors,
                    buffer_views,
                    bin,
                    acc as usize,
                )?),
                None => None,
            };
            let uvs = match attrs.get("TEXCOORD_0").and_then(Value::as_u64) {
                Some(acc) => read_vec2_accessor(accessors, buffer_views, bin, acc as usize)?,
                None => vec![[0.0, 0.0]; positions.len()],
            };
            let colors = match attrs.get("COLOR_0").and_then(Value::as_u64) {
                Some(acc) => read_color_accessor(accessors, buffer_views, bin, acc as usize)?,
                None => vec![[1.0, 1.0, 1.0, 1.0]; positions.len()],
            };
            let tangents_attr = match attrs.get("TANGENT").and_then(Value::as_u64) {
                Some(acc) => Some(read_vec4_accessor(
                    accessors,
                    buffer_views,
                    bin,
                    acc as usize,
                )?),
                None => None,
            };

            let mut indices = match prim.get("indices").and_then(Value::as_u64) {
                Some(acc) => read_index_accessor(accessors, buffer_views, bin, acc as usize)?,
                None => (0..positions.len() as u32).collect(),
            };
            if indices.len() < 3 {
                continue;
            }
            indices.truncate((indices.len() / 3) * 3);

            // Transform vertices into Z-up world coordinates.
            let norm_mat = world_z_up.inverse().transpose();
            let det = world_z_up.determinant();
            if det < 0.0 {
                for tri in indices.chunks_exact_mut(3) {
                    tri.swap(1, 2);
                }
            }

            let mut world_pos = Vec::with_capacity(positions.len());
            let mut bmin = [f32::INFINITY; 3];
            let mut bmax = [f32::NEG_INFINITY; 3];
            for p in &positions {
                let wp = world_z_up
                    .transform_point3(DVec3::new(p[0] as f64, p[1] as f64, p[2] as f64))
                    .as_vec3();
                for k in 0..3 {
                    bmin[k] = bmin[k].min(wp[k]);
                    bmax[k] = bmax[k].max(wp[k]);
                }
                world_pos.push(wp.to_array());
            }

            let mut world_normals = if let Some(ns) = &normals {
                ns.iter()
                    .map(|n| {
                        let wn = norm_mat
                            .transform_vector3(DVec3::new(n[0] as f64, n[1] as f64, n[2] as f64))
                            .normalize_or_zero()
                            .as_vec3();
                        if wn.length_squared() > 1e-6 {
                            wn.to_array()
                        } else {
                            [0.0, 0.0, 1.0]
                        }
                    })
                    .collect::<Vec<_>>()
            } else {
                compute_vertex_normals(&world_pos, &indices)
            };
            if world_normals.len() != world_pos.len() {
                world_normals = compute_vertex_normals(&world_pos, &indices);
            }

            let world_tangents = if let Some(ts) = &tangents_attr {
                ts.iter()
                    .enumerate()
                    .map(|(vi, t)| {
                        let n = Vec3::from_array(world_normals[vi]);
                        let tv = world_z_up
                            .transform_vector3(DVec3::new(t[0] as f64, t[1] as f64, t[2] as f64))
                            .as_vec3();
                        let ortho = (tv - n * n.dot(tv)).normalize_or_zero();
                        let t_dir = if ortho.length_squared() > 1e-6 {
                            ortho
                        } else {
                            fallback_tangent(n)
                        };
                        let sign = if det < 0.0 { -t[3] } else { t[3] };
                        [
                            t_dir.x,
                            t_dir.y,
                            t_dir.z,
                            if sign < 0.0 { -1.0 } else { 1.0 },
                        ]
                    })
                    .collect::<Vec<_>>()
            } else {
                compute_vertex_tangents(&world_pos, &world_normals, &uvs, &indices)
            };

            let mut vertices = Vec::with_capacity(world_pos.len());
            for i in 0..world_pos.len() {
                vertices.push(PbrVertex {
                    position: world_pos[i],
                    normal: world_normals[i],
                    uv: uvs.get(i).copied().unwrap_or([0.0, 0.0]),
                    tangent: world_tangents[i],
                    color: colors.get(i).copied().unwrap_or([1.0, 1.0, 1.0, 1.0]),
                });
            }

            let material_index = prim
                .get("material")
                .and_then(Value::as_u64)
                .map(|m| (m as usize).min(materials.len() - 1))
                .unwrap_or(0);
            let mat_name_l = materials[material_index].name.to_ascii_lowercase();
            let node_l = node_name.to_ascii_lowercase();
            let is_backdrop_like = ["ocean", "sea_plane", "seaextension", "backdrop"]
                .iter()
                .any(|kw| node_l.contains(kw) || mat_name_l.contains(kw));

            triangle_count += indices.len() / 3;
            let prim_name = if prims.len() > 1 {
                format!("{node_name}#{p_idx}")
            } else {
                node_name.clone()
            };
            primitives.push(PbrPrimitive {
                name: prim_name,
                material_index,
                vertices,
                indices,
                bbox_min: bmin,
                bbox_max: bmax,
                is_backdrop_like,
            });
        }
    }

    if primitives.is_empty() {
        return Err("GLB contains no renderable triangle primitives".to_string());
    }

    let (full_min, full_max) = combine_bboxes(primitives.iter().map(|p| (p.bbox_min, p.bbox_max)));
    let non_backdrop: Vec<_> = primitives
        .iter()
        .filter(|p| !p.is_backdrop_like)
        .map(|p| (p.bbox_min, p.bbox_max))
        .collect();
    let (core_min, core_max) = if non_backdrop.is_empty() {
        (full_min, full_max)
    } else {
        combine_bboxes(non_backdrop.into_iter())
    };

    Ok(LoadedGlbScene {
        primitives,
        materials,
        textures: decoded_textures,
        full_bbox_min: full_min,
        full_bbox_max: full_max,
        core_bbox_min: core_min,
        core_bbox_max: core_max,
        mesh_count: placements.len(),
        triangle_count,
    })
}

fn combine_bboxes(iter: impl Iterator<Item = ([f32; 3], [f32; 3])>) -> ([f32; 3], [f32; 3]) {
    let mut bmin = [f32::INFINITY; 3];
    let mut bmax = [f32::NEG_INFINITY; 3];
    for (mn, mx) in iter {
        for k in 0..3 {
            bmin[k] = bmin[k].min(mn[k]);
            bmax[k] = bmax[k].max(mx[k]);
        }
    }
    (bmin, bmax)
}

fn scene_root_nodes(root: &Value, nodes: &[Value]) -> Vec<usize> {
    if let Some(scenes) = root.get("scenes").and_then(Value::as_array) {
        let scene_idx = root.get("scene").and_then(Value::as_u64).unwrap_or(0) as usize;
        if let Some(list) = scenes
            .get(scene_idx)
            .and_then(|s| s.get("nodes"))
            .and_then(Value::as_array)
        {
            return list
                .iter()
                .filter_map(Value::as_u64)
                .map(|v| v as usize)
                .collect();
        }
    }
    let mut has_parent = vec![false; nodes.len()];
    for node in nodes {
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            for c in children.iter().filter_map(Value::as_u64) {
                if (c as usize) < has_parent.len() {
                    has_parent[c as usize] = true;
                }
            }
        }
    }
    has_parent
        .into_iter()
        .enumerate()
        .filter_map(|(i, p)| if !p { Some(i) } else { None })
        .collect()
}

fn collect_node_placements(
    node_idx: usize,
    parent: DMat4,
    nodes: &[Value],
    out: &mut Vec<(usize, DMat4, String)>,
) -> Result<(), String> {
    let node = nodes
        .get(node_idx)
        .ok_or_else(|| format!("Node index {node_idx} out of bounds"))?;
    let local = parse_node_transform(node);
    let world = parent * local;
    let name = node
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("node_{node_idx}"));

    if let Some(mesh_idx) = node.get("mesh").and_then(Value::as_u64) {
        out.push((mesh_idx as usize, world, name));
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for c in children.iter().filter_map(Value::as_u64) {
            collect_node_placements(c as usize, world, nodes, out)?;
        }
    }
    Ok(())
}

fn parse_node_transform(node: &Value) -> DMat4 {
    if let Some(arr) = node.get("matrix").and_then(Value::as_array) {
        if arr.len() == 16 {
            let mut m = [0.0f64; 16];
            for (i, v) in arr.iter().enumerate() {
                m[i] = v.as_f64().unwrap_or(if i % 5 == 0 { 1.0 } else { 0.0 });
            }
            return DMat4::from_cols_array(&m);
        }
    }
    let t = read_f64_array::<3>(node.get("translation"), [0.0, 0.0, 0.0]);
    let r = read_f64_array::<4>(node.get("rotation"), [0.0, 0.0, 0.0, 1.0]);
    let s = read_f64_array::<3>(node.get("scale"), [1.0, 1.0, 1.0]);
    let q = DQuat::from_xyzw(r[0], r[1], r[2], r[3]).normalize();
    DMat4::from_scale_rotation_translation(DVec3::from_array(s), q, DVec3::from_array(t))
}

fn parse_sampler(sampler: &Value) -> TextureSamplerSpec {
    let wrap = |code: u64| -> WrapMode {
        match code {
            33071 => WrapMode::ClampToEdge,
            33648 => WrapMode::MirroredRepeat,
            _ => WrapMode::Repeat,
        }
    };
    let wrap_u = wrap(
        sampler
            .get("wrapS")
            .and_then(Value::as_u64)
            .unwrap_or(10497),
    );
    let wrap_v = wrap(
        sampler
            .get("wrapT")
            .and_then(Value::as_u64)
            .unwrap_or(10497),
    );
    let mag = sampler
        .get("magFilter")
        .and_then(Value::as_u64)
        .unwrap_or(9729);
    TextureSamplerSpec {
        wrap_u,
        wrap_v,
        linear: mag != 9728,
    }
}

fn decode_gltf_image(
    img_obj: &Value,
    buffer_views: &[Value],
    bin: &[u8],
) -> Result<(u32, u32, Vec<u8>), String> {
    let bv_idx = img_obj
        .get("bufferView")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            "External/URI glTF images are not supported; expected bufferView".to_string()
        })? as usize;
    let slice = buffer_view_slice(buffer_views, bin, bv_idx)?;

    let mut decoder = png::Decoder::new(Cursor::new(slice));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG decode error: {e}"))?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| "PNG buffer size overflow".to_string())?;
    let mut raw = vec![0u8; buf_size];
    let info = reader
        .next_frame(&mut raw)
        .map_err(|e| format!("PNG frame decode error: {e}"))?;
    raw.truncate(info.buffer_size());

    let rgba = match info.color_type {
        png::ColorType::Rgba => raw,
        png::ColorType::Rgb => raw
            .chunks_exact(3)
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        png::ColorType::Grayscale => raw.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => raw
            .chunks_exact(2)
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        other => {
            return Err(format!("Unsupported decoded PNG color type: {other:?}"));
        }
    };
    Ok((info.width.max(1), info.height.max(1), rgba))
}

/// Generate a full `[level_0 .. 1x1]` RGBA8 mipmap chain respecting sRGB/normal/linear semantics.
pub fn generate_mipmap_pyramid(
    width: u32,
    height: u32,
    level0: Vec<u8>,
    semantic: TextureSemantic,
) -> Vec<Vec<u8>> {
    let mut mips = vec![level0];
    let mut w = width;
    let mut h = height;
    while w > 1 || h > 1 {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let prev = mips.last().expect("at least one mip level");
        let mut next = vec![0u8; (nw * nh * 4) as usize];

        for ny in 0..nh {
            for nx in 0..nw {
                let sx0 = (nx * 2).min(w - 1);
                let sx1 = (nx * 2 + 1).min(w - 1);
                let sy0 = (ny * 2).min(h - 1);
                let sy1 = (ny * 2 + 1).min(h - 1);
                let coords = [(sx0, sy0), (sx1, sy0), (sx0, sy1), (sx1, sy1)];
                let dst = ((ny * nw + nx) * 4) as usize;

                match semantic {
                    TextureSemantic::AlbedoSrgb => {
                        let mut acc = [0.0f32; 4];
                        for (sx, sy) in coords {
                            let src = ((sy * w + sx) * 4) as usize;
                            acc[0] += srgb_u8_to_linear(prev[src]);
                            acc[1] += srgb_u8_to_linear(prev[src + 1]);
                            acc[2] += srgb_u8_to_linear(prev[src + 2]);
                            acc[3] += prev[src + 3] as f32 / 255.0;
                        }
                        next[dst] = linear_to_srgb_u8(acc[0] * 0.25);
                        next[dst + 1] = linear_to_srgb_u8(acc[1] * 0.25);
                        next[dst + 2] = linear_to_srgb_u8(acc[2] * 0.25);
                        next[dst + 3] = ((acc[3] * 0.25) * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                    TextureSemantic::NormalMap => {
                        let mut acc = Vec3::ZERO;
                        let mut a_sum = 0.0f32;
                        for (sx, sy) in coords {
                            let src = ((sy * w + sx) * 4) as usize;
                            let nx_v = (prev[src] as f32 / 255.0) * 2.0 - 1.0;
                            let ny_v = (prev[src + 1] as f32 / 255.0) * 2.0 - 1.0;
                            let nz_v = (prev[src + 2] as f32 / 255.0) * 2.0 - 1.0;
                            acc += Vec3::new(nx_v, ny_v, nz_v);
                            a_sum += prev[src + 3] as f32;
                        }
                        let nrm = acc.normalize_or_zero();
                        let nrm = if nrm.length_squared() < 1e-5 {
                            Vec3::Z
                        } else {
                            nrm
                        };
                        next[dst] = (((nrm.x * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0)) as u8;
                        next[dst + 1] =
                            (((nrm.y * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0)) as u8;
                        next[dst + 2] =
                            (((nrm.z * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0)) as u8;
                        next[dst + 3] = (a_sum * 0.25).round().clamp(0.0, 255.0) as u8;
                    }
                    TextureSemantic::LinearData => {
                        let mut acc = [0u32; 4];
                        for (sx, sy) in coords {
                            let src = ((sy * w + sx) * 4) as usize;
                            for c in 0..4 {
                                acc[c] += prev[src + c] as u32;
                            }
                        }
                        for c in 0..4 {
                            next[dst + c] = ((acc[c] + 2) / 4).min(255) as u8;
                        }
                    }
                }
            }
        }
        mips.push(next);
        w = nw;
        h = nh;
    }
    mips
}

#[inline]
fn srgb_u8_to_linear(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb_u8(v: f32) -> u8 {
    let c = v.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

fn compute_vertex_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut accum = vec![Vec3::ZERO; positions.len()];
    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
            continue;
        }
        let p0 = Vec3::from_array(positions[i0]);
        let p1 = Vec3::from_array(positions[i1]);
        let p2 = Vec3::from_array(positions[i2]);
        let face_n = (p1 - p0).cross(p2 - p0);
        accum[i0] += face_n;
        accum[i1] += face_n;
        accum[i2] += face_n;
    }
    accum
        .into_iter()
        .map(|n| {
            let u = n.normalize_or_zero();
            if u.length_squared() > 1e-6 {
                u.to_array()
            } else {
                [0.0, 0.0, 1.0]
            }
        })
        .collect()
}

fn compute_vertex_tangents(
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    uvs: &[[f32; 2]],
    indices: &[u32],
) -> Vec<[f32; 4]> {
    let mut tan1 = vec![Vec3::ZERO; positions.len()];
    let mut tan2 = vec![Vec3::ZERO; positions.len()];

    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
            continue;
        }
        let p0 = Vec3::from_array(positions[i0]);
        let p1 = Vec3::from_array(positions[i1]);
        let p2 = Vec3::from_array(positions[i2]);
        let w0 = Vec2::from_array(uvs.get(i0).copied().unwrap_or([0.0, 0.0]));
        let w1 = Vec2::from_array(uvs.get(i1).copied().unwrap_or([0.0, 0.0]));
        let w2 = Vec2::from_array(uvs.get(i2).copied().unwrap_or([0.0, 0.0]));

        let e1 = p1 - p0;
        let e2 = p2 - p0;
        let d1 = w1 - w0;
        let d2 = w2 - w0;
        let denom = d1.x * d2.y - d2.x * d1.y;
        if denom.abs() < 1e-10 {
            continue;
        }
        let inv = 1.0 / denom;
        let sdir = (e1 * d2.y - e2 * d1.y) * inv;
        let tdir = (e2 * d1.x - e1 * d2.x) * inv;
        if !sdir.is_finite() || !tdir.is_finite() {
            continue;
        }
        tan1[i0] += sdir;
        tan1[i1] += sdir;
        tan1[i2] += sdir;
        tan2[i0] += tdir;
        tan2[i1] += tdir;
        tan2[i2] += tdir;
    }

    normals
        .iter()
        .enumerate()
        .map(|(i, n_arr)| {
            let n = Vec3::from_array(*n_arr).normalize_or_zero();
            let t = tan1[i];
            let ortho = (t - n * n.dot(t)).normalize_or_zero();
            if ortho.length_squared() > 1e-6 {
                let sign = if n.cross(t).dot(tan2[i]) < 0.0 {
                    -1.0
                } else {
                    1.0
                };
                Vec4::new(ortho.x, ortho.y, ortho.z, sign).to_array()
            } else {
                let f = fallback_tangent(n);
                [f.x, f.y, f.z, 1.0]
            }
        })
        .collect()
}

fn fallback_tangent(n: Vec3) -> Vec3 {
    let ref_axis = if n.z.abs() < 0.9 { Vec3::Z } else { Vec3::X };
    ref_axis.cross(n).normalize_or_zero()
}

struct AccessorLayout<'a> {
    data: &'a [u8],
    count: usize,
    stride: usize,
    component_type: u64,
    normalized: bool,
}

fn accessor_layout<'a>(
    accessors: &[Value],
    buffer_views: &[Value],
    bin: &'a [u8],
    acc_idx: usize,
) -> Result<AccessorLayout<'a>, String> {
    let acc = accessors
        .get(acc_idx)
        .ok_or_else(|| format!("Accessor {acc_idx} out of bounds"))?;
    let bv_idx = acc
        .get("bufferView")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("Accessor {acc_idx} missing bufferView"))? as usize;
    let bv = buffer_views
        .get(bv_idx)
        .ok_or_else(|| format!("BufferView {bv_idx} out of bounds"))?;
    let bv_offset = bv.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let bv_len =
        bv.get("byteLength")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("BufferView {bv_idx} missing byteLength"))? as usize;
    let bv_end = bv_offset
        .checked_add(bv_len)
        .ok_or_else(|| "BufferView range overflow".to_string())?;
    if bv_end > bin.len() {
        return Err(format!("BufferView {bv_idx} out of BIN bounds"));
    }

    let acc_offset = acc.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let count = acc.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let component_type = acc
        .get("componentType")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("Accessor {acc_idx} missing componentType"))?;
    let type_str = acc.get("type").and_then(Value::as_str).unwrap_or("SCALAR");
    let elem_size = component_byte_size(component_type)? * type_component_count(type_str)?;
    let stride = bv
        .get("byteStride")
        .and_then(Value::as_u64)
        .map(|s| s as usize)
        .unwrap_or(elem_size);
    if acc_offset > bv_len {
        return Err(format!("Accessor {acc_idx} byteOffset exceeds bufferView"));
    }
    let normalized = acc
        .get("normalized")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    Ok(AccessorLayout {
        data: &bin[bv_offset + acc_offset..bv_end],
        count,
        stride,
        component_type,
        normalized,
    })
}

fn buffer_view_slice<'a>(
    buffer_views: &[Value],
    bin: &'a [u8],
    bv_idx: usize,
) -> Result<&'a [u8], String> {
    let bv = buffer_views
        .get(bv_idx)
        .ok_or_else(|| format!("BufferView {bv_idx} out of bounds"))?;
    let offset = bv.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let len = bv
        .get("byteLength")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("BufferView {bv_idx} missing byteLength"))? as usize;
    let end = offset
        .checked_add(len)
        .ok_or_else(|| "BufferView slice overflow".to_string())?;
    if end > bin.len() {
        return Err(format!("BufferView {bv_idx} out of BIN bounds"));
    }
    Ok(&bin[offset..end])
}

fn component_byte_size(comp: u64) -> Result<usize, String> {
    match comp {
        5120 | 5121 => Ok(1),
        5122 | 5123 => Ok(2),
        5125 | 5126 => Ok(4),
        other => Err(format!("Unsupported glTF componentType: {other}")),
    }
}

fn type_component_count(kind: &str) -> Result<usize, String> {
    match kind {
        "SCALAR" => Ok(1),
        "VEC2" => Ok(2),
        "VEC3" => Ok(3),
        "VEC4" => Ok(4),
        other => Err(format!("Unsupported glTF accessor type: {other}")),
    }
}

fn read_component_f32(
    slice: &[u8],
    offset: usize,
    comp: u64,
    normalized: bool,
) -> Result<f32, String> {
    match comp {
        5126 => read_f32_le(slice, offset),
        5121 => {
            let v = *slice.get(offset).ok_or_else(|| "u8 OOB".to_string())? as f32;
            Ok(if normalized { v / 255.0 } else { v })
        }
        5120 => {
            let v = (*slice.get(offset).ok_or_else(|| "i8 OOB".to_string())? as i8) as f32;
            Ok(if normalized { (v / 127.0).max(-1.0) } else { v })
        }
        5123 => {
            let v = read_u16_le(slice, offset)? as f32;
            Ok(if normalized { v / 65535.0 } else { v })
        }
        5122 => {
            let v = (read_u16_le(slice, offset)? as i16) as f32;
            Ok(if normalized {
                (v / 32767.0).max(-1.0)
            } else {
                v
            })
        }
        5125 => Ok(read_u32_le(slice, offset)? as f32),
        other => Err(format!("Unsupported componentType {other}")),
    }
}

fn read_vec2_accessor(
    accessors: &[Value],
    buffer_views: &[Value],
    bin: &[u8],
    acc_idx: usize,
) -> Result<Vec<[f32; 2]>, String> {
    let layout = accessor_layout(accessors, buffer_views, bin, acc_idx)?;
    let csize = component_byte_size(layout.component_type)?;
    let mut out = Vec::with_capacity(layout.count);
    for i in 0..layout.count {
        let base = i * layout.stride;
        out.push([
            read_component_f32(layout.data, base, layout.component_type, layout.normalized)?,
            read_component_f32(
                layout.data,
                base + csize,
                layout.component_type,
                layout.normalized,
            )?,
        ]);
    }
    Ok(out)
}

fn read_vec3_accessor(
    accessors: &[Value],
    buffer_views: &[Value],
    bin: &[u8],
    acc_idx: usize,
) -> Result<Vec<[f32; 3]>, String> {
    let layout = accessor_layout(accessors, buffer_views, bin, acc_idx)?;
    let csize = component_byte_size(layout.component_type)?;
    let mut out = Vec::with_capacity(layout.count);
    for i in 0..layout.count {
        let base = i * layout.stride;
        out.push([
            read_component_f32(layout.data, base, layout.component_type, layout.normalized)?,
            read_component_f32(
                layout.data,
                base + csize,
                layout.component_type,
                layout.normalized,
            )?,
            read_component_f32(
                layout.data,
                base + 2 * csize,
                layout.component_type,
                layout.normalized,
            )?,
        ]);
    }
    Ok(out)
}

fn read_vec4_accessor(
    accessors: &[Value],
    buffer_views: &[Value],
    bin: &[u8],
    acc_idx: usize,
) -> Result<Vec<[f32; 4]>, String> {
    let layout = accessor_layout(accessors, buffer_views, bin, acc_idx)?;
    let csize = component_byte_size(layout.component_type)?;
    let mut out = Vec::with_capacity(layout.count);
    for i in 0..layout.count {
        let base = i * layout.stride;
        out.push([
            read_component_f32(layout.data, base, layout.component_type, layout.normalized)?,
            read_component_f32(
                layout.data,
                base + csize,
                layout.component_type,
                layout.normalized,
            )?,
            read_component_f32(
                layout.data,
                base + 2 * csize,
                layout.component_type,
                layout.normalized,
            )?,
            read_component_f32(
                layout.data,
                base + 3 * csize,
                layout.component_type,
                layout.normalized,
            )?,
        ]);
    }
    Ok(out)
}

fn read_color_accessor(
    accessors: &[Value],
    buffer_views: &[Value],
    bin: &[u8],
    acc_idx: usize,
) -> Result<Vec<[f32; 4]>, String> {
    let type_str = accessors
        .get(acc_idx)
        .and_then(|v| v.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("VEC4");
    if type_str == "VEC3" {
        Ok(read_vec3_accessor(accessors, buffer_views, bin, acc_idx)?
            .into_iter()
            .map(|c| [c[0], c[1], c[2], 1.0])
            .collect())
    } else {
        read_vec4_accessor(accessors, buffer_views, bin, acc_idx)
    }
}

fn read_index_accessor(
    accessors: &[Value],
    buffer_views: &[Value],
    bin: &[u8],
    acc_idx: usize,
) -> Result<Vec<u32>, String> {
    let layout = accessor_layout(accessors, buffer_views, bin, acc_idx)?;
    let mut out = Vec::with_capacity(layout.count);
    for i in 0..layout.count {
        let off = i * layout.stride;
        let idx = match layout.component_type {
            5121 => *layout
                .data
                .get(off)
                .ok_or_else(|| "u8 idx OOB".to_string())? as u32,
            5123 => read_u16_le(layout.data, off)? as u32,
            5125 => read_u32_le(layout.data, off)?,
            other => return Err(format!("Unsupported index componentType: {other}")),
        };
        out.push(idx);
    }
    Ok(out)
}

fn read_u16_le(slice: &[u8], offset: usize) -> Result<u16, String> {
    let b = slice
        .get(offset..offset + 2)
        .ok_or_else(|| "u16 out of bounds".to_string())?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(slice: &[u8], offset: usize) -> Result<u32, String> {
    let b = slice
        .get(offset..offset + 4)
        .ok_or_else(|| "u32 out of bounds".to_string())?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_f32_le(slice: &[u8], offset: usize) -> Result<f32, String> {
    let b = slice
        .get(offset..offset + 4)
        .ok_or_else(|| "f32 out of bounds".to_string())?;
    Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_f32_array<const N: usize>(value: Option<&Value>, default: [f32; N]) -> [f32; N] {
    let Some(arr) = value.and_then(Value::as_array) else {
        return default;
    };
    if arr.len() < N {
        return default;
    }
    let mut out = default;
    for i in 0..N {
        if let Some(v) = arr[i].as_f64() {
            out[i] = v as f32;
        }
    }
    out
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
