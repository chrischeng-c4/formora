//! Texture baking (`bake.run`) and lightmap baking (`bake.lightmap`).
//! See `docs/baking.md`.
pub mod lightmap;
pub mod maps;
pub mod raster_uv;
pub mod tangent;

use formora_core::error::{Code, Error};
use formora_core::mesh::MeshAsset;
use formora_core::mesh::topology::{AttributeType, Corner, Domain, Mesh, Value};
use formora_core::operation::Result;
use formora_core::scene::{EntityKind, Geometry, Scene};
use formora_mesh::Tessellate;
use glam::{DMat3, DMat4, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const MIN_BAKE_SIZE: u32 = 16;
pub const MAX_BAKE_SIZE: u32 = 8_192;
pub const MAX_BAKE_MARGIN: u32 = 512;
pub const MAX_BAKE_SAMPLES: u32 = 65_536;
pub const MAX_BAKE_BOUNCES: u32 = 64;

/// Supported map types for `bake.run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BakeMapType {
    Normal,
    Ao,
    Curvature,
    Position,
}

/// Extracted world-space triangle soup for a single mesh entity.
#[derive(Debug, Clone)]
pub struct BakeMeshData {
    pub positions: Vec<[DVec3; 3]>,
    pub normals: Vec<[DVec3; 3]>,
    pub geo_normals: Vec<DVec3>,
    pub uvs: Vec<[[f64; 2]; 3]>,
    pub face_ids: Vec<String>,
    /// Original vertex positions in world space (for discrete curvature Laplacian).
    pub unique_positions: Vec<DVec3>,
    /// Original vertex normals in world space.
    pub unique_normals: Vec<DVec3>,
    /// Triangle vertex indices into `unique_positions`.
    pub tri_vertex_indices: Vec<[usize; 3]>,
}

/// Validate square bake resolution in `16..=8192`.
pub fn validate_bake_size(size: u32, path: &str) -> Result<()> {
    if !(MIN_BAKE_SIZE..=MAX_BAKE_SIZE).contains(&size) {
        return Err(Error::new(
            Code::BakeInvalidValue,
            path,
            format!("bake size must be in {MIN_BAKE_SIZE}..={MAX_BAKE_SIZE}, got {size}"),
        ));
    }
    Ok(())
}

/// Validate edge dilation margin in `0..=512`.
pub fn validate_margin(margin: u32, path: &str) -> Result<()> {
    if margin > MAX_BAKE_MARGIN {
        return Err(Error::new(
            Code::BakeInvalidValue,
            path,
            format!("margin must be in 0..={MAX_BAKE_MARGIN}, got {margin}"),
        ));
    }
    Ok(())
}

#[inline]
pub(crate) fn normalize_or(v: DVec3, fallback: DVec3) -> DVec3 {
    let len_sq = v.length_squared();
    if len_sq > 1e-24 && len_sq.is_finite() {
        v / libm::sqrt(len_sq)
    } else {
        fallback
    }
}

/// Resolve an entity's mesh asset ID and world matrix.
pub fn resolve_entity_mesh(
    scene: &Scene,
    entity_id: &str,
    field_path: &str,
) -> Result<(String, DMat4)> {
    let entity = scene.entities.get(entity_id).ok_or_else(|| {
        Error::new(
            Code::BakeTargetNotFound,
            field_path,
            format!("entity \"{entity_id}\" does not exist"),
        )
        .hint("check the entity ID with scene.query")
    })?;
    let mesh_id = match &entity.content {
        EntityKind::Mesh {
            geometry: Geometry::Asset { id },
            ..
        } => id.clone(),
        _ => {
            return Err(Error::new(
                Code::BakeTargetNotFound,
                field_path,
                format!("entity \"{entity_id}\" is not a mesh asset entity"),
            )
            .hint("bake operations require a mesh asset entity with topology UVs"));
        }
    };
    let worlds = formora_core::transforms::world_matrices_validated(scene)
        .map_err(|e| Error::new(Code::SceneInvalid, field_path, e.0))?;
    let world = *worlds.get(entity_id).ok_or_else(|| {
        Error::new(
            Code::BakeTargetNotFound,
            field_path,
            format!("world transform missing for entity \"{entity_id}\""),
        )
    })?;
    Ok((mesh_id, world))
}

/// Extract triangles, smooth normals, unique vertex topology, and optional corner UVs from a mesh
/// using a precomputed world transform matrix.
pub(crate) fn extract_bake_mesh_with_world(
    scene: &Scene,
    entity_id: &str,
    world: DMat4,
    uv_layer: Option<&str>,
    field_path: &str,
) -> Result<BakeMeshData> {
    let entity = scene.entities.get(entity_id).ok_or_else(|| {
        Error::new(
            Code::BakeTargetNotFound,
            field_path,
            format!("entity \"{entity_id}\" does not exist"),
        )
        .hint("check the entity ID with scene.query")
    })?;
    let mesh_id = match &entity.content {
        EntityKind::Mesh {
            geometry: Geometry::Asset { id },
            ..
        } => id.clone(),
        _ => {
            return Err(Error::new(
                Code::BakeTargetNotFound,
                field_path,
                format!("entity \"{entity_id}\" is not a mesh asset entity"),
            )
            .hint("bake operations require a mesh asset entity with topology UVs"));
        }
    };
    let handle = scene.mesh_assets.get(&mesh_id).ok_or_else(|| {
        Error::new(
            Code::BakeTargetNotFound,
            field_path,
            format!("mesh asset \"{mesh_id}\" does not exist"),
        )
    })?;

    let normal_matrix = DMat3::from_mat4(world).inverse().transpose();

    if let Ok((poly_mesh, _)) = handle.topology() {
        extract_from_topology(poly_mesh, world, normal_matrix, uv_layer, field_path)
    } else {
        if let Some(layer) = uv_layer {
            return Err(Error::new(
                Code::BakeMissingUv,
                field_path,
                format!("entity \"{entity_id}\" (mesh \"{mesh_id}\") has no UV layer \"{layer}\""),
            )
            .hint("run uv.unwrap or uv.project to create the required UV layer"));
        }
        let asset = handle.get()?;
        extract_from_asset(asset, world, normal_matrix, field_path)
    }
}

/// Extract triangles, smooth normals, unique vertex topology, and optional corner UVs from a mesh.
pub fn extract_bake_mesh(
    scene: &Scene,
    entity_id: &str,
    uv_layer: Option<&str>,
    field_path: &str,
) -> Result<BakeMeshData> {
    let (_mesh_id, world) = resolve_entity_mesh(scene, entity_id, field_path)?;
    extract_bake_mesh_with_world(scene, entity_id, world, uv_layer, field_path)
}

fn extract_from_topology(
    mesh: &Mesh,
    world: DMat4,
    normal_matrix: DMat3,
    uv_layer: Option<&str>,
    field_path: &str,
) -> Result<BakeMeshData> {
    if let Some(layer_name) = uv_layer {
        let found = mesh.layers().into_iter().any(|l| {
            l.name == layer_name && l.domain == Domain::Corner && l.kind == AttributeType::Vec2
        });
        if !found {
            return Err(Error::new(
                Code::BakeMissingUv,
                field_path,
                format!("target mesh is missing corner Vec2 UV layer \"{layer_name}\""),
            )
            .hint(format!(
                "create layer \"{layer_name}\" with uv.unwrap or uv.project before baking"
            )));
        }
    }

    let vert_count = mesh.count(Domain::Vertex);
    let mut unique_positions = Vec::with_capacity(vert_count);
    let mut vert_slot = std::collections::BTreeMap::new();
    for (slot, v) in mesh.vertices().enumerate() {
        let p = world.transform_point3(DVec3::from_array(mesh.position(v)));
        unique_positions.push(p);
        vert_slot.insert(v.index(), slot);
    }

    let mut positions = Vec::new();
    let mut geo_normals = Vec::new();
    let mut uvs = Vec::new();
    let mut face_ids = Vec::new();
    let mut tri_vertex_indices = Vec::new();
    let mut vertex_normal_acc = vec![DVec3::ZERO; unique_positions.len()];

    let read_uv = |corner: Corner| -> [f64; 2] {
        let Some(layer_name) = uv_layer else {
            return [0.0, 0.0];
        };
        match mesh.value(layer_name, corner) {
            Ok(Value::Vec2(uv)) => uv,
            _ => [0.0, 0.0],
        }
    };

    for face in mesh.faces() {
        let corners: Vec<Corner> = mesh.face_corners(face).collect();
        if corners.len() < 3 {
            continue;
        }
        let face_id = mesh.id(face);
        // Fan triangulation matching formora-mesh conventions.
        let c0 = corners[0];
        let vi0 = vert_slot[&mesh.corner_vertex(c0).index()];
        let p0 = unique_positions[vi0];
        let uv0 = read_uv(c0);

        for i in 1..(corners.len() - 1) {
            let c1 = corners[i];
            let c2 = corners[i + 1];
            let vi1 = vert_slot[&mesh.corner_vertex(c1).index()];
            let vi2 = vert_slot[&mesh.corner_vertex(c2).index()];
            let p1 = unique_positions[vi1];
            let p2 = unique_positions[vi2];
            let uv1 = read_uv(c1);
            let uv2 = read_uv(c2);

            let cross = (p1 - p0).cross(p2 - p0);
            let gn = normalize_or(cross, DVec3::Z);
            vertex_normal_acc[vi0] += cross;
            vertex_normal_acc[vi1] += cross;
            vertex_normal_acc[vi2] += cross;

            positions.push([p0, p1, p2]);
            geo_normals.push(gn);
            uvs.push([uv0, uv1, uv2]);
            face_ids.push(face_id.clone());
            tri_vertex_indices.push([vi0, vi1, vi2]);
        }
    }

    let _ = normal_matrix;
    let unique_normals: Vec<DVec3> = vertex_normal_acc
        .into_iter()
        .map(|n| normalize_or(n, DVec3::Z))
        .collect();

    let mut normals = Vec::with_capacity(tri_vertex_indices.len());
    for (ti, &[i0, i1, i2]) in tri_vertex_indices.iter().enumerate() {
        let gn = geo_normals[ti];
        normals.push([
            normalize_or(unique_normals[i0], gn),
            normalize_or(unique_normals[i1], gn),
            normalize_or(unique_normals[i2], gn),
        ]);
    }

    Ok(BakeMeshData {
        positions,
        normals,
        geo_normals,
        uvs,
        face_ids,
        unique_positions,
        unique_normals,
        tri_vertex_indices,
    })
}

fn extract_from_asset(
    asset: &MeshAsset,
    world: DMat4,
    normal_matrix: DMat3,
    field_path: &str,
) -> Result<BakeMeshData> {
    let tess = asset
        .tessellate()
        .map_err(|e| Error::new(Code::SceneInvalid, field_path, e.0))?;
    let mut positions = Vec::with_capacity(tess.triangles.len());
    let mut normals = Vec::with_capacity(tess.triangles.len());
    let mut geo_normals = Vec::with_capacity(tess.triangles.len());
    let mut uvs = Vec::with_capacity(tess.triangles.len());
    let mut face_ids = Vec::with_capacity(tess.triangles.len());
    let mut tri_vertex_indices = Vec::with_capacity(tess.triangles.len());
    let mut unique_positions = Vec::new();
    let mut vert_n_acc = Vec::new();

    let _ = normal_matrix;
    for (ti, tri) in tess.triangles.iter().enumerate() {
        let Some(poly) = asset.polygons.get(&tri.polygon) else {
            continue;
        };
        let get_pos = |corner: usize| -> DVec3 {
            let vid = &poly.vertices[corner];
            world.transform_point3(DVec3::from_array(asset.vertices[vid]))
        };
        let p0 = get_pos(tri.corners[0]);
        let p1 = get_pos(tri.corners[1]);
        let p2 = get_pos(tri.corners[2]);
        let gn = normalize_or((p1 - p0).cross(p2 - p0), DVec3::Z);
        let base = unique_positions.len();
        unique_positions.push(p0);
        unique_positions.push(p1);
        unique_positions.push(p2);
        vert_n_acc.push(gn);
        vert_n_acc.push(gn);
        vert_n_acc.push(gn);
        positions.push([p0, p1, p2]);
        normals.push([gn, gn, gn]);
        geo_normals.push(gn);
        uvs.push([[0.0, 0.0]; 3]);
        face_ids.push(format!("t{ti}"));
        tri_vertex_indices.push([base, base + 1, base + 2]);
    }

    Ok(BakeMeshData {
        positions,
        normals,
        geo_normals,
        uvs,
        face_ids,
        unique_positions,
        unique_normals: vert_n_acc,
        tri_vertex_indices,
    })
}
