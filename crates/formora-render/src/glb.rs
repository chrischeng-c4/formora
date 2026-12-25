//! Pure-Rust spec-compliant glTF 2.0 binary (`.glb`) loader with mipmap synthesis.
//!
//! Converts glTF's right-handed Y-up coordinate space to Formora right-handed Z-up
//! via `(x, y, z) -> (x, -z, y)` (determinant `+1`), expands non-RGBA PNGs cleanly, computes
//! tangent vectors for normal mapping, and generates gamma-aware / renormalized mipmap pyramids.

use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::Path;

use bytemuck::{Pod, Zeroable};
use glam::{DMat4, DQuat, DVec3, Vec2, Vec3, Vec4};
use serde_json::Value;

const GLB_MAGIC: u32 = 0x4654_6C67;
const GLB_VERSION: u32 = 2;
const CHUNK_JSON: u32 = 0x4E4F_534A;
const CHUNK_BIN: u32 = 0x004E_4942;

// A GLB is untrusted input. These limits are far above real assets; they only
// stop a small or hostile file from asking for unbounded memory or time.
// `docs/pbr-renderer.md` lists them.
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Parsed JSON takes several times its size in memory.
pub const MAX_JSON_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_TEXTURE_DIMENSION: u32 = 16_384;
/// Decoded RGBA8 bytes of all textures. Mipmaps add a third on top.
pub const MAX_TEXTURE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const MAX_NODE_DEPTH: usize = 1024;
/// The next three count every instance, because each node that draws a mesh
/// copies its geometry.
pub const MAX_PRIMITIVE_INSTANCES: usize = 1_000_000;
pub const MAX_VERTICES: usize = 40_000_000;
pub const MAX_INDICES: usize = 200_000_000;
/// Largest absolute world coordinate, in metres.
pub const MAX_COORDINATE: f32 = 1e12;
/// Names are copied for every instance, so long ones are cut.
const MAX_NAME_CHARS: usize = 256;
/// Deflate cannot expand data by more than this factor.
const MAX_DEFLATE_RATIO: u64 = 1032;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// Extensions that this loader reads correctly. glTF forbids loading a file
/// that requires any other.
const SUPPORTED_EXTENSIONS: &[&str] = &["KHR_mesh_quantization"];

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
    pub mips: Vec<Vec<u8>>,
}

/// A material's use of a texture. Two uses can share the decoded pixels and
/// still sample them differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureRef {
    pub index: usize,
    pub sampler: TextureSamplerSpec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
    pub base_color_tex: Option<TextureRef>,
    pub normal_tex: Option<TextureRef>,
    pub metallic_roughness_tex: Option<TextureRef>,
    pub occlusion_tex: Option<TextureRef>,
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
    /// World position that vertices and bounding boxes are relative to.
    pub origin: [f64; 3],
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

/// Convert glTF Y-up `(x, y, z)` to Formora Z-up `(x, -z, y)` (determinant `+1`).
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
    let fail = |e: std::io::Error| format!("Failed reading GLB {}: {e}", path.display());
    // Checked before opening: opening a FIFO would block.
    let metadata = std::fs::metadata(path).map_err(fail)?;
    if !metadata.is_file() {
        return Err(format!("GLB {} is not a regular file", path.display()));
    }
    check_file_size(metadata.len())?;
    let mut bytes = Vec::new();
    // `take` holds the limit if the file grows after the check.
    std::fs::File::open(path)
        .map_err(fail)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(fail)?;
    load_glb_bytes(&bytes)
}

fn check_file_size(len: u64) -> Result<(), String> {
    if len > MAX_FILE_BYTES {
        return Err(format!(
            "GLB is {len} bytes; the limit is 2 GiB ({MAX_FILE_BYTES} bytes)"
        ));
    }
    Ok(())
}

pub fn load_glb_bytes(bytes: &[u8]) -> Result<LoadedGlbScene, String> {
    check_file_size(bytes.len() as u64)?;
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
    if total_len > bytes.len() {
        return Err(format!(
            "GLB truncated: header declares {total_len} bytes, file has {}",
            bytes.len()
        ));
    }
    if total_len < 12 {
        return Err(format!("Invalid GLB length header {total_len}"));
    }

    let mut offset = 12usize;
    let mut json_slice: Option<&[u8]> = None;
    let mut bin_slice: &[u8] = &[];

    while offset < total_len {
        if total_len - offset < 8 {
            return Err("GLB truncated: incomplete chunk header".to_string());
        }
        let chunk_len = read_u32_le(bytes, offset)? as usize;
        let chunk_type = read_u32_le(bytes, offset + 4)?;
        let data_start = offset + 8;
        if chunk_len > total_len - data_start {
            return Err(format!(
                "GLB chunk length {chunk_len} extends past the end of the file"
            ));
        }
        let data_end = data_start + chunk_len;
        match chunk_type {
            CHUNK_JSON if json_slice.is_none() => json_slice = Some(&bytes[data_start..data_end]),
            CHUNK_BIN if bin_slice.is_empty() => bin_slice = &bytes[data_start..data_end],
            _ => {}
        }
        offset = data_end;
    }

    let json_bytes = json_slice.ok_or_else(|| "GLB missing JSON chunk".to_string())?;
    if json_bytes.len() > MAX_JSON_BYTES {
        return Err(format!(
            "GLB JSON chunk is {} bytes; the limit is {MAX_JSON_BYTES}",
            json_bytes.len()
        ));
    }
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

    check_required_extensions(root)?;

    if let Some(buffers) = root.get("buffers").and_then(Value::as_array) {
        if buffers.iter().any(|b| b.get("uri").is_some()) {
            return Err("external buffers (buffer uri) are not supported".to_string());
        }
    }

    // Everything that can be refused without allocating is refused first.
    let placements = node_placements(root, nodes_json, meshes_json)?;
    check_geometry_budget(&placements, meshes_json, accessors, buffer_views, bin)?;

    let origin = scene_origin(&placements, meshes_json, accessors, buffer_views, bin)?;

    // Keyed by the image bytes, not by the image index: a small file can name
    // the same bytes many times.
    let mut texture_cache: HashMap<(usize, usize, TextureSemantic), usize> = HashMap::new();
    let mut decoded_textures: Vec<DecodedTexture> = Vec::new();
    let mut texture_bytes = 0u64;

    let mut resolve_texture = |tex_idx_val: Option<usize>,
                               semantic: TextureSemantic|
     -> Result<Option<TextureRef>, String> {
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
        let sampler = tex_obj
            .get("sampler")
            .and_then(Value::as_u64)
            .and_then(|s| samplers_json.get(s as usize))
            .map(parse_sampler)
            .unwrap_or_default();

        let img_obj = images_json
            .get(img_idx)
            .ok_or_else(|| format!("Image index {img_idx} out of bounds"))?;
        let image = image_bytes(img_obj, buffer_views, bin)?;
        // One image used in two ways is decoded into two textures.
        let key = (image.as_ptr() as usize, image.len(), semantic);
        if let Some(&index) = texture_cache.get(&key) {
            return Ok(Some(TextureRef { index, sampler }));
        }

        let (width, height, rgba) = decode_png(image, texture_bytes)?;
        texture_bytes += rgba.len() as u64;
        let mips = generate_mipmap_pyramid(width, height, rgba, semantic);
        let index = decoded_textures.len();
        decoded_textures.push(DecodedTexture {
            width,
            height,
            is_srgb: semantic == TextureSemantic::AlbedoSrgb,
            mips,
        });
        texture_cache.insert(key, index);
        Ok(Some(TextureRef { index, sampler }))
    };

    let mut materials = Vec::with_capacity(materials_json.len().max(1));
    for (idx, m) in materials_json.iter().enumerate() {
        let name = m
            .get("name")
            .and_then(Value::as_str)
            .map(short_name)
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

        let factors = [
            metallic_factor,
            roughness_factor,
            normal_scale,
            alpha_cutoff,
        ];
        if !factors
            .iter()
            .chain(&base_color_factor)
            .chain(&emissive_factor)
            .all(|v| v.is_finite())
        {
            return Err(format!("Material {idx} has a factor that is not finite"));
        }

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
    // For primitives that name no material.
    let default_material = materials.len();
    materials.push(PbrMaterial::default());

    let y_to_z = y_up_to_z_up_matrix();
    let mut primitives = Vec::new();
    let mut triangle_count = 0usize;

    for Placement {
        mesh: mesh_idx,
        world: world_y_up,
        name: node_name,
    } in &placements
    {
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
            let pos_acc = attribute(attrs, "POSITION")?
                .ok_or_else(|| "glTF primitive missing POSITION attribute".to_string())?;
            let positions =
                accessor(accessors, buffer_views, bin, pos_acc)?.floats::<3>("POSITION")?;
            if positions.is_empty() {
                continue;
            }
            let count = positions.len();

            // Every other attribute holds one value per position.
            let find = |name: &str| -> Result<Option<Accessor>, String> {
                let Some(index) = attribute(attrs, name)? else {
                    return Ok(None);
                };
                let found = accessor(accessors, buffer_views, bin, index)?;
                if found.count != count {
                    return Err(format!(
                        "{name} has {} values for {count} positions",
                        found.count
                    ));
                }
                Ok(Some(found))
            };
            let normals = find("NORMAL")?
                .map(|a| a.floats::<3>("NORMAL"))
                .transpose()?;
            let uvs = match find("TEXCOORD_0")? {
                Some(a) => a.floats::<2>("TEXCOORD_0")?,
                None => vec![[0.0, 0.0]; count],
            };
            let colors = match find("COLOR_0")? {
                Some(a) => a.colors()?,
                None => vec![[1.0, 1.0, 1.0, 1.0]; count],
            };
            let tangents_attr = find("TANGENT")?
                .map(|a| a.floats::<4>("TANGENT"))
                .transpose()?;

            let mut indices = match optional_uint(prim, "indices")? {
                Some(i) => accessor(accessors, buffer_views, bin, i)?.indices()?,
                None => (0..count as u32).collect(),
            };
            if let Some(bad) = indices.iter().find(|&&i| i as usize >= count) {
                return Err(format!(
                    "index {bad} is outside the {count} vertex positions"
                ));
            }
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
                let wp =
                    world_z_up.transform_point3(DVec3::new(p[0] as f64, p[1] as f64, p[2] as f64));
                // Subtract in f64: the difference is what f32 has to hold.
                let wp = (wp - origin).as_vec3();
                for k in 0..3 {
                    bmin[k] = bmin[k].min(wp[k]);
                    bmax[k] = bmax[k].max(wp[k]);
                }
                world_pos.push(wp.to_array());
            }

            let world_normals = if let Some(ns) = &normals {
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

            let material_index = match optional_uint(prim, "material")? {
                Some(index) if index >= default_material => {
                    return Err(format!("Material index {index} out of bounds"));
                }
                Some(index) => index,
                None => default_material,
            };
            let mat_name_l = materials[material_index].name.to_ascii_lowercase();
            let node_l = node_name.to_ascii_lowercase();
            let is_backdrop_like = ["ocean", "sea_plane", "backdrop"]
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
        origin: origin.to_array(),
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

fn check_required_extensions(root: &Value) -> Result<(), String> {
    let Some(required) = root.get("extensionsRequired") else {
        return Ok(());
    };
    let invalid = || "extensionsRequired must be a list of names".to_string();
    for name in required.as_array().ok_or_else(invalid)? {
        let name = name.as_str().ok_or_else(invalid)?;
        if !SUPPORTED_EXTENSIONS.contains(&name) {
            return Err(format!(
                "the file requires the glTF extension '{}', which is not supported",
                short_name(name)
            ));
        }
    }
    Ok(())
}

/// Centre of the scene in Formora world coordinates. Vertices are stored
/// relative to it, because far from the world origin f32 cannot tell
/// neighbouring vertices apart (0.25 m steps at 4 000 km).
fn scene_origin(
    placements: &[Placement],
    meshes: &[Value],
    accessors: &[Value],
    buffer_views: &[Value],
    bin: &[u8],
) -> Result<DVec3, String> {
    let mut min = DVec3::INFINITY;
    let mut max = DVec3::NEG_INFINITY;
    for placement in placements {
        let world = y_up_to_z_up_matrix() * placement.world;
        let primitives = meshes
            .get(placement.mesh)
            .and_then(|m| m.get("primitives"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for primitive in primitives {
            if primitive.get("mode").and_then(Value::as_u64).unwrap_or(4) != 4 {
                continue;
            }
            let Some(attributes) = primitive.get("attributes").and_then(Value::as_object) else {
                continue;
            };
            let Some(position) = attribute(attributes, "POSITION")? else {
                continue;
            };
            let positions =
                accessor(accessors, buffer_views, bin, position)?.floats::<3>("POSITION")?;
            for p in positions {
                let point = world.transform_point3(DVec3::from_array(p.map(f64::from)));
                let limit = f64::from(MAX_COORDINATE);
                if !point.to_array().iter().all(|v| v.abs() <= limit) {
                    return Err(format!(
                        "mesh {} has a world position that is not finite \
                         or is beyond {MAX_COORDINATE} m",
                        placement.mesh
                    ));
                }
                min = min.min(point);
                max = max.max(point);
            }
        }
    }
    let centre = (min + max) * 0.5;
    // No positions at all: the caller reports that there is nothing to draw.
    Ok(if centre.is_finite() {
        centre
    } else {
        DVec3::ZERO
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

struct Placement {
    mesh: usize,
    world: DMat4,
    name: String,
}

fn short_name(name: &str) -> String {
    name.chars().take(MAX_NAME_CHARS).collect()
}

fn index_list(object: &Value, key: &str) -> Result<Vec<usize>, String> {
    let Some(list) = object.get(key).and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    list.iter()
        .map(|v| {
            v.as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| format!("{key} must hold non-negative integers"))
        })
        .collect()
}

/// glTF requires the nodes to form a forest. Checking that once keeps the
/// traversal linear and finite. Returns the children of every node and the
/// nodes without a parent.
fn node_forest(nodes: &[Value]) -> Result<(Vec<Vec<usize>>, Vec<usize>), String> {
    let mut children = Vec::with_capacity(nodes.len());
    let mut has_parent = vec![false; nodes.len()];
    for node in nodes {
        let list = index_list(node, "children")?;
        for &child in &list {
            let seen = has_parent
                .get_mut(child)
                .ok_or_else(|| format!("Node index {child} out of bounds"))?;
            if std::mem::replace(seen, true) {
                return Err(format!("Node {child} has more than one parent"));
            }
        }
        children.push(list);
    }
    let roots: Vec<usize> = (0..nodes.len()).filter(|&i| !has_parent[i]).collect();

    let mut reached = 0usize;
    let mut stack: Vec<(usize, usize)> = roots.iter().map(|&r| (r, 1)).collect();
    while let Some((node, depth)) = stack.pop() {
        if depth > MAX_NODE_DEPTH {
            return Err(format!(
                "node graph depth exceeds the limit of {MAX_NODE_DEPTH}"
            ));
        }
        reached += 1;
        stack.extend(children[node].iter().map(|&c| (c, depth + 1)));
    }
    // With one parent per node, only a cycle is unreachable from every root.
    if reached != nodes.len() {
        return Err("node graph contains a cycle".to_string());
    }
    Ok((children, roots))
}

/// The meshes to draw, in depth-first order, with their Y-up world transforms.
fn node_placements(
    root: &Value,
    nodes: &[Value],
    meshes: &[Value],
) -> Result<Vec<Placement>, String> {
    let (children, mut roots) = node_forest(nodes)?;
    if let Some(scenes) = root.get("scenes").and_then(Value::as_array) {
        let index = optional_uint(root, "scene")?.unwrap_or(0);
        match scenes.get(index) {
            Some(scene) if scene.get("nodes").is_some() => roots = index_list(scene, "nodes")?,
            None if root.get("scene").is_some() => {
                return Err(format!("Scene index {index} out of bounds"));
            }
            _ => {}
        }
    }

    let mut placements = Vec::new();
    let mut visited = vec![false; nodes.len()];
    let mut stack: Vec<(usize, DMat4)> =
        roots.iter().rev().map(|&r| (r, DMat4::IDENTITY)).collect();
    while let Some((index, parent)) = stack.pop() {
        let node = nodes
            .get(index)
            .ok_or_else(|| format!("Node index {index} out of bounds"))?;
        if std::mem::replace(&mut visited[index], true) {
            return Err(format!("Node {index} is in the scene more than once"));
        }
        let world = parent * parse_node_transform(node);
        if !world.is_finite() {
            return Err(format!("Node {index} has a transform that is not finite"));
        }
        if let Some(mesh) = optional_uint(node, "mesh")? {
            let name = node
                .get("name")
                .and_then(Value::as_str)
                .map(short_name)
                .unwrap_or_else(|| format!("node_{index}"));
            placements.push(Placement { mesh, world, name });
        }
        stack.extend(children[index].iter().rev().map(|&c| (c, world)));
    }

    // A file without a node that draws still shows its meshes.
    if placements.is_empty() {
        placements = meshes
            .iter()
            .enumerate()
            .map(|(mesh, m)| Placement {
                mesh,
                world: DMat4::IDENTITY,
                name: short_name(m.get("name").and_then(Value::as_str).unwrap_or("mesh")),
            })
            .collect();
    }
    Ok(placements)
}

fn attribute(
    attributes: &serde_json::Map<String, Value>,
    name: &str,
) -> Result<Option<usize>, String> {
    attributes
        .get(name)
        .map(|v| {
            v.as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| format!("{name} must be an accessor index"))
        })
        .transpose()
}

/// Sum what all instances would allocate, before any of it is allocated.
fn check_geometry_budget(
    placements: &[Placement],
    meshes: &[Value],
    accessors: &[Value],
    buffer_views: &[Value],
    bin: &[u8],
) -> Result<(), String> {
    let (mut primitives, mut vertices, mut indices) = (0usize, 0usize, 0usize);
    for placement in placements {
        let mesh = meshes
            .get(placement.mesh)
            .ok_or_else(|| format!("Mesh index {} out of bounds", placement.mesh))?;
        let list = mesh
            .get("primitives")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        primitives = primitives.saturating_add(list.len());
        if primitives > MAX_PRIMITIVE_INSTANCES {
            return Err(format!(
                "scene exceeds the primitive limit of {MAX_PRIMITIVE_INSTANCES}"
            ));
        }
        for primitive in list {
            if primitive.get("mode").and_then(Value::as_u64).unwrap_or(4) != 4 {
                continue;
            }
            let Some(attributes) = primitive.get("attributes").and_then(Value::as_object) else {
                continue;
            };
            let Some(position) = attribute(attributes, "POSITION")? else {
                continue;
            };
            let count = accessor(accessors, buffer_views, bin, position)?.count;
            vertices = vertices.saturating_add(count);
            if vertices > MAX_VERTICES {
                return Err(format!("scene exceeds the vertex limit of {MAX_VERTICES}"));
            }
            indices = indices.saturating_add(match optional_uint(primitive, "indices")? {
                Some(i) => accessor(accessors, buffer_views, bin, i)?.count,
                None => count,
            });
            if indices > MAX_INDICES {
                return Err(format!("scene exceeds the index limit of {MAX_INDICES}"));
            }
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

fn image_bytes<'a>(
    img_obj: &Value,
    buffer_views: &[Value],
    bin: &'a [u8],
) -> Result<&'a [u8], String> {
    let bv_idx = img_obj
        .get("bufferView")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            "External/URI glTF images are not supported; expected bufferView".to_string()
        })? as usize;
    buffer_view_slice(buffer_views, bin, bv_idx)
}

/// `used` is what earlier textures already take of the budget.
fn decode_png(slice: &[u8], used: u64) -> Result<(u32, u32, Vec<u8>), String> {
    if !slice.starts_with(PNG_SIGNATURE) {
        return Err("only PNG images are supported; the image is not a PNG".to_string());
    }

    let mut decoder = png::Decoder::new(Cursor::new(slice));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let header = decoder
        .read_header_info()
        .map_err(|e| format!("PNG decode error: {e}"))?;
    let (width, height) = (header.width, header.height);
    if width > MAX_TEXTURE_DIMENSION || height > MAX_TEXTURE_DIMENSION {
        return Err(format!(
            "PNG is {width}x{height}; the limit is {MAX_TEXTURE_DIMENSION} px per side"
        ));
    }
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG decode error: {e}"))?;
    let raw_len = reader.info().raw_row_length() as u64 * u64::from(height);
    if raw_len > (slice.len() as u64).saturating_mul(MAX_DEFLATE_RATIO) {
        return Err(format!(
            "PNG data is too short to hold {width}x{height} pixels"
        ));
    }
    check_texture_budget(used + u64::from(width) * u64::from(height) * 4)?;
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

fn check_texture_budget(bytes: u64) -> Result<(), String> {
    if bytes > MAX_TEXTURE_BYTES {
        return Err(format!(
            "textures exceed the texture limit of {MAX_TEXTURE_BYTES} decoded bytes"
        ));
    }
    Ok(())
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
                // glTF's bitangent points up the image, towards smaller V,
                // while `tan2` follows growing V.
                let sign = if n.cross(t).dot(tan2[i]) > 0.0 {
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

/// An accessor whose every element is known to lie inside its buffer view.
struct Accessor<'a> {
    index: usize,
    data: &'a [u8],
    count: usize,
    stride: usize,
    component_type: u64,
    components: usize,
    normalized: bool,
}

fn optional_uint(object: &Value, key: &str) -> Result<Option<usize>, String> {
    object
        .get(key)
        .map(|v| {
            v.as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| format!("{key} must be a non-negative integer"))
        })
        .transpose()
}

fn accessor<'a>(
    accessors: &[Value],
    buffer_views: &[Value],
    bin: &'a [u8],
    index: usize,
) -> Result<Accessor<'a>, String> {
    let acc = accessors
        .get(index)
        .ok_or_else(|| format!("Accessor {index} out of bounds"))?;
    if acc.get("sparse").is_some() {
        return Err(format!(
            "Accessor {index} is sparse; sparse accessors are not supported"
        ));
    }
    let view_index = optional_uint(acc, "bufferView")?
        .ok_or_else(|| format!("Accessor {index} missing bufferView"))?;
    let view = buffer_view_slice(buffer_views, bin, view_index)?;

    let component_type = acc
        .get("componentType")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("Accessor {index} missing componentType"))?;
    let components =
        type_component_count(acc.get("type").and_then(Value::as_str).unwrap_or("SCALAR"))?;
    let element = component_byte_size(component_type)? * components;
    let stride = optional_uint(&buffer_views[view_index], "byteStride")?.unwrap_or(element);
    if stride < element {
        return Err(format!(
            "BufferView {view_index} byteStride {stride} is smaller than its {element}-byte element"
        ));
    }
    let offset = optional_uint(acc, "byteOffset")?.unwrap_or(0);
    let count = optional_uint(acc, "count")?.unwrap_or(0);
    let exceeds = || format!("Accessor {index} exceeds its bufferView");
    let data = view.get(offset..).ok_or_else(exceeds)?;
    if count > 0 {
        let needed = (count - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(element))
            .ok_or_else(exceeds)?;
        if needed > data.len() {
            return Err(exceeds());
        }
    }

    Ok(Accessor {
        index,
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
    fn floats<const N: usize>(&self, name: &str) -> Result<Vec<[f32; N]>, String> {
        if self.components != N {
            return Err(format!("{name} must be VEC{N}"));
        }
        let size = component_byte_size(self.component_type)?;
        let mut out = Vec::with_capacity(self.count);
        for i in 0..self.count {
            let mut value = [0.0f32; N];
            for (k, slot) in value.iter_mut().enumerate() {
                *slot = read_component_f32(
                    self.data,
                    i * self.stride + k * size,
                    self.component_type,
                    self.normalized,
                )?;
                if !slot.is_finite() {
                    return Err(format!(
                        "Accessor {} ({name}) has a value that is not finite",
                        self.index
                    ));
                }
            }
            out.push(value);
        }
        Ok(out)
    }

    fn colors(&self) -> Result<Vec<[f32; 4]>, String> {
        if self.components == 3 {
            Ok(self
                .floats::<3>("COLOR_0")?
                .into_iter()
                .map(|c| [c[0], c[1], c[2], 1.0])
                .collect())
        } else {
            self.floats::<4>("COLOR_0")
        }
    }

    fn indices(&self) -> Result<Vec<u32>, String> {
        if self.components != 1 {
            return Err("index accessor must be SCALAR".to_string());
        }
        let mut out = Vec::with_capacity(self.count);
        for i in 0..self.count {
            let off = i * self.stride;
            out.push(match self.component_type {
                5121 => u32::from(self.data[off]),
                5123 => u32::from(read_u16_le(self.data, off)?),
                5125 => read_u32_le(self.data, off)?,
                other => return Err(format!("Unsupported index componentType: {other}")),
            });
        }
        Ok(out)
    }
}

fn buffer_view_slice<'a>(
    buffer_views: &[Value],
    bin: &'a [u8],
    index: usize,
) -> Result<&'a [u8], String> {
    let view = buffer_views
        .get(index)
        .ok_or_else(|| format!("BufferView {index} out of bounds"))?;
    if optional_uint(view, "buffer")?.unwrap_or(0) != 0 {
        return Err(format!(
            "BufferView {index} uses an external buffer; only the BIN chunk is supported"
        ));
    }
    let offset = optional_uint(view, "byteOffset")?.unwrap_or(0);
    let len = optional_uint(view, "byteLength")?
        .ok_or_else(|| format!("BufferView {index} missing byteLength"))?;
    offset
        .checked_add(len)
        .and_then(|end| bin.get(offset..end))
        .ok_or_else(|| format!("BufferView {index} exceeds the BIN chunk"))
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

#[cfg(test)]
mod unit_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn component_decoders_degenerate_geometry_and_mipmap_edge_cases() {
        assert!(check_texture_budget(MAX_TEXTURE_BYTES + 1).is_err());
        assert_eq!(type_component_count("VEC4").unwrap(), 4);
        assert!(type_component_count("MAT4").is_err());
        assert_eq!(read_f32_array::<3>(Some(&json!([1.0])), [9.0; 3]), [9.0; 3]);
        assert_eq!(read_f64_array::<3>(Some(&json!([1.0])), [9.0; 3]), [9.0; 3]);

        let bytes = [0x80u8, 0x00, 0xFF, 0x7F];
        assert_eq!(read_component_f32(&bytes, 0, 5120, true).unwrap(), -1.0);
        assert_eq!(read_component_f32(&bytes, 0, 5120, false).unwrap(), -128.0);
        assert!(
            (read_component_f32(&bytes, 0, 5123, true).unwrap() - (128.0 / 65535.0)).abs() < 1e-6
        );
        assert_eq!(read_component_f32(&bytes, 0, 5123, false).unwrap(), 128.0);
        assert!((read_component_f32(&bytes, 2, 5122, true).unwrap() - 1.0).abs() < 1e-6);
        assert_eq!(read_component_f32(&bytes, 2, 5122, false).unwrap(), 32767.0);
        assert_eq!(
            read_component_f32(&bytes, 0, 5125, false).unwrap(),
            u32::from_le_bytes(bytes) as f32
        );
        assert!(read_component_f32(&bytes, 0, 9999, false).is_err());
        assert!(read_u16_le(&[0], 0).is_err());

        // Opposing normals cancel to zero -> fallback Vec3::Z
        let opposing = vec![
            0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255,
        ];
        let n_mips = generate_mipmap_pyramid(2, 2, opposing, TextureSemantic::NormalMap);
        assert_eq!(n_mips[1], [128, 128, 255, 255]);

        // Dark sRGB linear branch
        let dark = vec![1, 2, 3, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255];
        let s_mips = generate_mipmap_pyramid(2, 2, dark, TextureSemantic::AlbedoSrgb);
        assert!(s_mips[1][0] <= 1);

        // Degenerate / out-of-range triangle normals & tangents
        let n = compute_vertex_normals(
            &[[0.0, 0.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]],
            &[0, 1, 2, 9, 0, 1],
        );
        assert_eq!(n[0], [0.0, 0.0, 1.0]);
        let t = compute_vertex_tangents(
            &[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            &[[0.0, 0.0, 1.0]; 3],
            &[[0.0, 0.0]; 3],
            &[0, 1, 2, 9, 0, 1],
        );
        assert_eq!(t.len(), 3);
    }
}
