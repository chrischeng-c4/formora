//! Soft-body simulation operation (`softbody.set`), closed-mesh extraction, and
//! `cloth.inspect` extension. See `docs/softbody.md`.
pub mod solver;

pub use solver::{SoftBodySolver, check_closed_manifold, check_lattice_node_limit};

use crate::Settings;
use crate::cloth::{ColliderObstacle, signed_volume};
use crate::operations::build_world_desc;
use formora_core::error::{Code, Error, quoted};
use formora_core::evaluated::EvaluatedScene;
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::{EntityKind, Geometry, Scene};
use formora_core::sim_cache::{
    ChannelData, ChannelKind, cache_not_found, cache_stale, decode_channel, frame_missing,
    is_manifest_stale, map_corrupt, parse_cache_asset_id,
};
use formora_core::softbody::{
    DEFAULT_SOFTBODY_RESOLUTION, DEFAULT_SOFTBODY_STIFFNESS, DEFAULT_SOFTBODY_SUBSTEPS,
    DEFAULT_SOFTBODY_VOLUME_PRESERVATION, MAX_SOFTBODY_MASS, MAX_SOFTBODY_RESOLUTION,
    MAX_SOFTBODY_SUBSTEPS, MAX_SOFTBODY_THICKNESS, MIN_SOFTBODY_MASS, MIN_SOFTBODY_RESOLUTION,
    SoftBodyConfig,
};
use formora_mesh::tessellate_valid;
use glam::{DMat4, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// Extracted closed-manifold surface mesh in deterministic sorted vertex ID order.
pub struct SoftBodyMeshData {
    pub vertex_ids: Vec<String>,
    pub rest_world: Vec<DVec3>,
    pub triangles: Vec<[usize; 3]>,
}

/// Registers `softbody.set` on `registry`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cube = || ("scene.create", json!({"id": "jelly", "kind": "cube"}));
    registry.add(
        Operation::edit(
            "softbody.set",
            "Attach, update or remove a volumetric soft-body simulation component on a closed manifold mesh entity",
            softbody_set,
        )
        .example_after(
            [cube()],
            json!({
                "entity": "jelly",
                "stiffness": 0.5,
                "volume_preservation": 1.0,
                "resolution": 8
            }),
        ),
    )?;
    Ok(())
}

/// Extracts world-space surface vertices and triangles for a soft-body entity, validating
/// that the entity exists, is a mesh, and is a closed orientable 2-manifold.
pub fn extract_softbody_mesh(
    scene: &Scene,
    evaluated: &EvaluatedScene,
    entity_id: &str,
) -> Result<SoftBodyMeshData> {
    let entity = scene.entities.get(entity_id).ok_or_else(|| {
        Error::new(
            Code::SoftbodyInvalidValue,
            "/entity",
            format!("entity {} does not exist", quoted(entity_id)),
        )
    })?;
    let EntityKind::Mesh { geometry, .. } = &entity.content else {
        return Err(Error::new(
            Code::SoftbodyInvalidValue,
            "/entity",
            format!("entity {} must be a mesh entity", quoted(entity_id)),
        ));
    };
    let world_mat: DMat4 = evaluated
        .elements
        .get(entity_id)
        .map_or(DMat4::IDENTITY, |e| e.world_matrix());

    let (vertex_ids, local_verts, triangles) = match geometry {
        Geometry::Plane { .. } => {
            return Err(Error::new(
                Code::SoftbodyNonManifold,
                "/entity",
                format!(
                    "entity {} is an open plane; soft bodies require a closed manifold mesh",
                    quoted(entity_id)
                ),
            )
            .hint("use a closed mesh such as a cube or watertight mesh asset"));
        }
        Geometry::Cube { .. } => {
            let corners = geometry.corners();
            let ids: Vec<String> = (0..corners.len()).map(|i| format!("v{i}")).collect();
            let tris = vec![
                [0, 2, 3],
                [0, 3, 1],
                [4, 5, 7],
                [4, 7, 6],
                [0, 1, 5],
                [0, 5, 4],
                [2, 6, 7],
                [2, 7, 3],
                [0, 4, 6],
                [0, 6, 2],
                [1, 3, 7],
                [1, 7, 5],
            ];
            (ids, corners, tris)
        }
        Geometry::Asset { id: mesh_id } => {
            let asset = scene.mesh(mesh_id)?;
            let mut vertex_ids = Vec::with_capacity(asset.vertices.len());
            let mut local_verts = Vec::with_capacity(asset.vertices.len());
            let mut indices = BTreeMap::new();
            for (vid, pos) in &asset.vertices {
                indices.insert(vid.as_str(), vertex_ids.len());
                vertex_ids.push(vid.clone());
                local_verts.push(*pos);
            }
            let mut triangles = Vec::with_capacity(asset.triangles.len());
            for tri in asset.triangles.values() {
                triangles.push(tri.vertices.each_ref().map(|v| indices[v.as_str()]));
            }
            for poly_tri in tessellate_valid(asset).triangles {
                let poly = &asset.polygons[&poly_tri.polygon];
                triangles.push(poly_tri.corners.map(|c| indices[poly.vertices[c].as_str()]));
            }
            (vertex_ids, local_verts, triangles)
        }
    };

    let rest_world: Vec<DVec3> = local_verts
        .into_iter()
        .map(|p| world_mat.transform_point3(DVec3::from_array(p)))
        .collect();
    check_closed_manifold(&rest_world, &triangles, "/entity")?;

    Ok(SoftBodyMeshData {
        vertex_ids,
        rest_world,
        triangles,
    })
}

// ---- softbody.set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SoftBodySetInput {
    /// Closed manifold mesh entity ID to attach, update, or remove soft-body simulation on.
    entity: String,
    /// True removes the soft-body component from the entity.
    #[serde(default)]
    remove: bool,
    /// Normalized edge stiffness (`0.0..=1.0`, default `0.5`).
    stiffness: Option<f64>,
    /// Volume preservation strength (`0.0..=1.0`, default `1.0`).
    volume_preservation: Option<f64>,
    /// Voxel grid cells along longest bounding-box axis (`2..=64`, default `8`).
    resolution: Option<u32>,
    /// Total mass in kilograms (`1e-6..=1e6`, default `1.0`).
    mass: Option<f64>,
    /// Linear velocity damping per frame (`0.0..=1.0`, default `0.02`).
    damping: Option<f64>,
    /// Optional collision offset margin in metres (`0.0..=1.0`, default `0.0`).
    thickness: Option<f64>,
    /// Number of XPBD substeps per frame (`1..=64`, default `10`).
    substeps: Option<u32>,
}

#[derive(Serialize, JsonSchema)]
struct SoftBodySetOutput {
    entity: String,
    removed: bool,
    stiffness: f64,
    volume_preservation: f64,
    resolution: u32,
    substeps: u32,
    surface_vertex_count: usize,
    internal_vertex_count: usize,
    tet_count: usize,
}

fn check_range(val: f64, min: f64, max: f64, path: &str) -> Result<()> {
    if !val.is_finite() || !(min..=max).contains(&val) {
        return Err(Error::new(
            Code::SoftbodyInvalidValue,
            path,
            format!("value must be finite and in {min}..={max}"),
        ));
    }
    Ok(())
}

fn softbody_set(cx: &mut EditContext, input: SoftBodySetInput) -> Result<SoftBodySetOutput> {
    if input.remove {
        if cx.scene_mut().softbodies.remove(&input.entity).is_none() {
            return Err(Error::new(
                Code::SoftbodyNotFound,
                "/entity",
                format!(
                    "entity {} has no soft-body component",
                    quoted(&input.entity)
                ),
            ));
        }
        return Ok(SoftBodySetOutput {
            entity: input.entity,
            removed: true,
            stiffness: DEFAULT_SOFTBODY_STIFFNESS,
            volume_preservation: DEFAULT_SOFTBODY_VOLUME_PRESERVATION,
            resolution: DEFAULT_SOFTBODY_RESOLUTION,
            substeps: DEFAULT_SOFTBODY_SUBSTEPS,
            surface_vertex_count: 0,
            internal_vertex_count: 0,
            tet_count: 0,
        });
    }

    let mut cfg = cx
        .scene()
        .softbodies
        .get(&input.entity)
        .cloned()
        .unwrap_or_default();
    if let Some(v) = input.stiffness {
        check_range(v, 0.0, 1.0, "/stiffness")?;
        cfg.stiffness = v;
    }
    if let Some(v) = input.volume_preservation {
        check_range(v, 0.0, 1.0, "/volume_preservation")?;
        cfg.volume_preservation = v;
    }
    if let Some(v) = input.resolution {
        if !(MIN_SOFTBODY_RESOLUTION..=MAX_SOFTBODY_RESOLUTION).contains(&v) {
            return Err(Error::new(
                Code::SoftbodyInvalidValue,
                "/resolution",
                format!(
                    "resolution must be in {MIN_SOFTBODY_RESOLUTION}..={MAX_SOFTBODY_RESOLUTION}"
                ),
            ));
        }
        cfg.resolution = v;
    }
    if let Some(v) = input.mass {
        check_range(v, MIN_SOFTBODY_MASS, MAX_SOFTBODY_MASS, "/mass")?;
        cfg.mass = v;
    }
    if let Some(v) = input.damping {
        check_range(v, 0.0, 1.0, "/damping")?;
        cfg.damping = v;
    }
    if let Some(v) = input.thickness {
        check_range(v, 0.0, MAX_SOFTBODY_THICKNESS, "/thickness")?;
        cfg.thickness = v;
    }
    if let Some(v) = input.substeps {
        if !(1..=MAX_SOFTBODY_SUBSTEPS).contains(&v) {
            return Err(Error::new(
                Code::SoftbodyInvalidValue,
                "/substeps",
                format!("substeps must be in 1..={MAX_SOFTBODY_SUBSTEPS}"),
            ));
        }
        cfg.substeps = v;
    }

    // Validate entity, closed manifoldness, internal vertex limit, and lattice generation before mutating.
    let (surface_vertex_count, internal_vertex_count, tet_count) = {
        let scene = cx.scene();
        let evaluated = cx.registry().evaluate(scene)?;
        let mesh = extract_softbody_mesh(scene, &evaluated, &input.entity)?;
        let solver = SoftBodySolver::new(cfg.clone(), mesh.rest_world, mesh.triangles)?;
        (
            solver.surface_rest.len(),
            solver.positions.len(),
            solver.tets.len(),
        )
    };

    let output = SoftBodySetOutput {
        entity: input.entity.clone(),
        removed: false,
        stiffness: cfg.stiffness,
        volume_preservation: cfg.volume_preservation,
        resolution: cfg.resolution,
        substeps: cfg.substeps,
        surface_vertex_count,
        internal_vertex_count,
        tet_count,
    };
    cx.scene_mut().softbodies.insert(input.entity, cfg);
    Ok(output)
}

// ---- cloth.inspect extension for soft bodies ----

fn load_vp(
    cx: &QueryContext,
    manifest: &formora_core::sim_cache::SimCacheManifest,
    cache_name: &str,
    frame: u32,
    entity: &str,
) -> Result<(Vec<DVec3>, String)> {
    let frame_map = manifest
        .frames
        .get(&frame)
        .ok_or_else(|| frame_missing(cache_name, frame, "/frame"))?;
    let hash_str = frame_map
        .get(ChannelKind::VertexPositions.as_str())
        .ok_or_else(|| {
            Error::new(
                Code::SimFrameMissing,
                "/frame",
                format!("frame {frame} has no vertex_positions channel"),
            )
        })?;
    let asset_id = parse_cache_asset_id(hash_str, "/cache")?;
    let raw = cx.asset(&asset_id).map_err(|e| map_corrupt("/cache", e))?;
    let decoded = decode_channel(&raw, "/cache")?;
    match decoded {
        ChannelData::VertexPositions(map) => {
            let verts = map.get(entity).ok_or_else(|| {
                Error::new(
                    Code::SoftbodyNotFound,
                    "/entity",
                    format!(
                        "frame {frame} has no soft-body vertex positions for {}",
                        quoted(entity)
                    ),
                )
            })?;
            Ok((
                verts.iter().map(|p| DVec3::from_array(*p)).collect(),
                hash_str.clone(),
            ))
        }
        _ => Err(Error::new(
            Code::SimCacheCorrupt,
            "/cache",
            "expected vertex_positions channel payload",
        )),
    }
}

pub(crate) fn inspect_softbody(
    cx: &mut QueryContext,
    entity: String,
    frame: u32,
    cache: String,
    allow_stale: bool,
    cfg: SoftBodyConfig,
) -> Result<crate::cloth::ClothInspectOutput> {
    let scene = cx.scene()?;
    let evaluated = cx.registry().evaluate(scene)?;
    let mesh = extract_softbody_mesh(scene, &evaluated, &entity)?;
    let desc = build_world_desc(scene, &evaluated, Settings::default())?;
    let mut obstacles = ColliderObstacle::from_bodies(&desc.bodies);

    let (positions, prev_positions, fps, vp_hash) = if frame == 0 {
        (mesh.rest_world.clone(), None, 60.0, String::new())
    } else {
        let manifest = scene
            .sim_caches
            .get(&cache)
            .ok_or_else(|| cache_not_found(&cache, "/cache"))?;
        if is_manifest_stale(scene, manifest) && !allow_stale {
            return Err(cache_stale(&cache, "/cache"));
        }
        if let Some(rb_hash) = manifest
            .frames
            .get(&frame)
            .and_then(|fm| fm.get(ChannelKind::RigidBodies.as_str()))
        {
            if let Ok(rb_id) = parse_cache_asset_id(rb_hash, "/cache") {
                if let Ok(raw_rb) = cx.asset(&rb_id) {
                    if let Ok(ChannelData::RigidBodies(rb_map)) = decode_channel(&raw_rb, "/cache")
                    {
                        for obs in &mut obstacles {
                            if let Some(sample) = rb_map.get(&obs.id) {
                                obs.update_body_pose(sample.position, sample.rotation);
                            }
                        }
                    }
                }
            }
        }
        let (pos, hash) = load_vp(cx, manifest, &cache, frame, &entity)?;
        if pos.len() != mesh.rest_world.len() {
            return Err(Error::new(
                Code::SimCacheCorrupt,
                "/cache",
                "cached vertex count does not match soft-body mesh topology",
            ));
        }
        let prev = if frame == 1 {
            Some(mesh.rest_world.clone())
        } else if manifest.frames.contains_key(&(frame - 1)) {
            load_vp(cx, manifest, &cache, frame - 1, &entity)
                .ok()
                .map(|(p, _)| p)
                .filter(|p| p.len() == pos.len())
        } else {
            None
        };
        (pos, prev, manifest.fps, hash)
    };

    // Unique surface edges for max_stretch_ratio.
    let mut edge_set: BTreeSet<(usize, usize)> = BTreeSet::new();
    for &[a, b, c] in &mesh.triangles {
        for (u, v) in [(a, b), (b, c), (c, a)] {
            edge_set.insert(if u < v { (u, v) } else { (v, u) });
        }
    }
    let mut max_stretch_ratio = 0.0_f64;
    for (a, b) in edge_set {
        let rest_len = (mesh.rest_world[b] - mesh.rest_world[a]).length();
        if rest_len > 1e-12 {
            let len = (positions[b] - positions[a]).length();
            let ratio = (len - rest_len) / rest_len;
            if ratio > max_stretch_ratio {
                max_stretch_ratio = ratio;
            }
        }
    }

    let mut penetrations = 0usize;
    let mut min_collider_distance: Option<f64> = None;
    let pen_threshold = if cfg.thickness > 0.0 {
        0.5 * cfg.thickness
    } else {
        -1e-6
    };
    for &p in &positions {
        for obs in &obstacles {
            let (signed_d, _) = obs.signed_distance_and_normal(p);
            if signed_d < pen_threshold {
                penetrations += 1;
            }
            let report_d = obs.inspect_distance(p);
            min_collider_distance =
                Some(min_collider_distance.map_or(report_d, |m| m.min(report_d)));
        }
    }

    // Approximate kinetic energy from surface vertex velocities weighted by incident triangle area.
    let kinetic_energy = match prev_positions {
        Some(prev) => {
            let mut area_weights = vec![0.0_f64; positions.len()];
            let mut total_area = 0.0_f64;
            for &[a, b, c] in &mesh.triangles {
                let area = 0.5
                    * (mesh.rest_world[b] - mesh.rest_world[a])
                        .cross(mesh.rest_world[c] - mesh.rest_world[a])
                        .length();
                total_area += area;
                let third = area / 3.0;
                area_weights[a] += third;
                area_weights[b] += third;
                area_weights[c] += third;
            }
            let mut ke = 0.0;
            let n = positions.len().max(1) as f64;
            for i in 0..positions.len() {
                let m = if total_area > 1e-12 {
                    cfg.mass * (area_weights[i] / total_area)
                } else {
                    cfg.mass / n
                };
                let v = (positions[i] - prev[i]) * fps;
                ke += 0.5 * m * v.length_squared();
            }
            ke
        }
        None => 0.0,
    };

    let volume = signed_volume(&positions, &mesh.triangles).abs();

    Ok(crate::cloth::ClothInspectOutput {
        entity,
        frame,
        cache,
        vertex_count: positions.len(),
        max_stretch_ratio,
        max_pin_displacement: 0.0,
        penetrations,
        min_collider_distance,
        self_intersections: 0,
        min_self_distance: None,
        kinetic_energy,
        volume,
        vertex_positions_hash: vp_hash,
    })
}
