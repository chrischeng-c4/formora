//! Cloth simulation operations (`cloth.set`, `cloth.inspect`), mesh extraction, and exact
//! `FCPK` checkpoint encoding/decoding. See `docs/cloth.md`.
pub mod collision;
pub mod xpbd;

pub use collision::{ColliderObstacle, measure_self_collision};
pub use xpbd::{ClothSolver, signed_volume};

use crate::Settings;
use crate::operations::build_world_desc;
use formora_core::cloth::{
    ClothConfig, ClothPins, ClothPreset, DEFAULT_CLOTH_SUBSTEPS, DEFAULT_CLOTH_THICKNESS,
    MAX_CLOTH_COMPLIANCE, MAX_CLOTH_DENSITY, MAX_CLOTH_PRESSURE, MAX_CLOTH_SUBSTEPS,
    MAX_CLOTH_THICKNESS, MAX_CLOTH_VERTICES, MIN_CLOTH_DENSITY, MIN_CLOTH_THICKNESS,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::evaluated::EvaluatedScene;
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::{EntityKind, Geometry, Scene, check_vertex_group_id};
use formora_core::sim_cache::{
    ChannelData, ChannelKind, cache_not_found, cache_stale, check_cache_id, decode_channel,
    frame_missing, is_manifest_stale, map_corrupt, parse_cache_asset_id,
};
use formora_mesh::tessellate_valid;
use glam::{DMat4, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Extracted cloth rest-pose mesh data in deterministic sorted vertex ID order.
pub struct ClothMeshData {
    pub vertex_ids: Vec<String>,
    pub rest_world: Vec<DVec3>,
    pub triangles: Vec<[usize; 3]>,
    pub pinned_mask: Vec<bool>,
}

/// Registers `cloth.set` and `cloth.inspect` on `registry`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let plane = || {
        (
            "scene.create",
            json!({"id": "flag", "kind": "plane", "size": [1.0, 1.0]}),
        )
    };
    for operation in [
        Operation::edit(
            "cloth.set",
            "Attach, update or remove a cloth simulation component on a mesh entity",
            cloth_set,
        )
        .example_after(
            [plane()],
            json!({"entity": "flag", "preset": "cotton", "thickness": 0.005}),
        ),
        Operation::query(
            "cloth.inspect",
            "Inspect baked cloth stretch, pin drift, collisions, kinetic energy and volume",
            cloth_inspect,
        )
        .example_after(
            [
                plane(),
                ("cloth.set", json!({"entity": "flag", "preset": "cotton"})),
                (
                    "sim.bake",
                    json!({"ids": ["flag"], "start": 1, "end": 2, "seed": 1}),
                ),
            ],
            json!({"entity": "flag", "frame": 2}),
        ),
    ] {
        registry.add(operation)?;
    }
    Ok(())
}

/// Extracts world-space vertices, triangles, and pin mask for a cloth entity.
pub fn extract_cloth_mesh(
    scene: &Scene,
    evaluated: &EvaluatedScene,
    entity_id: &str,
    config: &ClothConfig,
) -> Result<ClothMeshData> {
    let entity = scene.entities.get(entity_id).ok_or_else(|| {
        Error::new(
            Code::ClothInvalidValue,
            "/entity",
            format!("entity {} does not exist", quoted(entity_id)),
        )
    })?;
    let EntityKind::Mesh { geometry, .. } = &entity.content else {
        return Err(Error::new(
            Code::ClothInvalidValue,
            "/entity",
            format!("entity {} must be a mesh entity", quoted(entity_id)),
        ));
    };
    let world_mat: DMat4 = evaluated
        .elements
        .get(entity_id)
        .map_or(DMat4::IDENTITY, |e| e.world_matrix());

    let (vertex_ids, local_verts, triangles, pinned_mask) = match geometry {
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
            if let Some(pins) = &config.pins {
                return Err(group_not_found(entity_id, &pins.vertex_group));
            }
            let pinned = vec![false; corners.len()];
            (ids, corners, tris, pinned)
        }
        Geometry::Plane { .. } => {
            let corners = geometry.corners();
            let ids: Vec<String> = (0..corners.len()).map(|i| format!("v{i}")).collect();
            let tris = vec![[0, 1, 3], [0, 3, 2]];
            if let Some(pins) = &config.pins {
                return Err(group_not_found(entity_id, &pins.vertex_group));
            }
            let pinned = vec![false; corners.len()];
            (ids, corners, tris, pinned)
        }
        Geometry::Asset { id: mesh_id } => {
            let asset = scene.mesh(mesh_id)?;
            if asset.vertices.len() > MAX_CLOTH_VERTICES {
                return Err(Error::new(
                    Code::ClothLimitExceeded,
                    "/entity",
                    format!(
                        "cloth mesh {} has {} vertices, exceeding limit of {MAX_CLOTH_VERTICES}",
                        quoted(mesh_id),
                        asset.vertices.len()
                    ),
                ));
            }
            if let Some(pins) = &config.pins {
                let exists = asset.vertex_groups.iter().any(|g| g == &pins.vertex_group);
                if !exists {
                    return Err(group_not_found(entity_id, &pins.vertex_group));
                }
            }
            let mut vertex_ids = Vec::with_capacity(asset.vertices.len());
            let mut local_verts = Vec::with_capacity(asset.vertices.len());
            let mut pinned_mask = Vec::with_capacity(asset.vertices.len());
            let mut indices = BTreeMap::new();
            let pin_name = config.pins.as_ref().map(|p| p.vertex_group.as_str());
            for (vid, pos) in &asset.vertices {
                indices.insert(vid.as_str(), vertex_ids.len());
                vertex_ids.push(vid.clone());
                local_verts.push(*pos);
                let is_pinned = match (pin_name, &asset.vertex_weights) {
                    (Some(group), Some(weights)) => weights
                        .0
                        .get(vid)
                        .and_then(|map| map.0.get(group))
                        .is_some_and(|w| *w > 0.0),
                    _ => false,
                };
                pinned_mask.push(is_pinned);
            }
            let mut triangles = Vec::with_capacity(asset.triangles.len());
            for tri in asset.triangles.values() {
                triangles.push(tri.vertices.each_ref().map(|v| indices[v.as_str()]));
            }
            for poly_tri in tessellate_valid(asset).triangles {
                let poly = &asset.polygons[&poly_tri.polygon];
                triangles.push(poly_tri.corners.map(|c| indices[poly.vertices[c].as_str()]));
            }
            (vertex_ids, local_verts, triangles, pinned_mask)
        }
    };

    if vertex_ids.len() > MAX_CLOTH_VERTICES {
        return Err(Error::new(
            Code::ClothLimitExceeded,
            "/entity",
            format!(
                "cloth entity {} has {} vertices, exceeding limit of {MAX_CLOTH_VERTICES}",
                quoted(entity_id),
                vertex_ids.len()
            ),
        ));
    }

    let rest_world = local_verts
        .into_iter()
        .map(|p| world_mat.transform_point3(DVec3::from_array(p)))
        .collect();

    Ok(ClothMeshData {
        vertex_ids,
        rest_world,
        triangles,
        pinned_mask,
    })
}

fn group_not_found(entity_id: &str, group: &str) -> Error {
    Error::new(
        Code::ClothGroupNotFound,
        "/pins/vertex_group",
        format!(
            "vertex group {} does not exist on cloth entity {}",
            quoted(group),
            quoted(entity_id)
        ),
    )
    .hint("create the vertex group on the mesh or omit pins")
}

// ---- cloth.set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ClothSetInput {
    /// Mesh entity ID to attach, update, or remove cloth simulation on.
    entity: String,
    /// True removes the cloth component from the entity.
    #[serde(default)]
    remove: bool,
    /// Material preset: cotton, silk, leather, or rubber (default cotton).
    #[serde(default)]
    preset: Option<ClothPreset>,
    /// Override surface area density in kg/m² (`1e-6..=1e6`).
    area_density: Option<f64>,
    /// Override edge stretch compliance in m/N (`0.0..=1e6`).
    stretch_compliance: Option<f64>,
    /// Override opposite-diagonal shear compliance in m/N (`0.0..=1e6`).
    shear_compliance: Option<f64>,
    /// Override dihedral bending compliance in m/N (`0.0..=1e6`).
    bending_compliance: Option<f64>,
    /// Override linear velocity damping (`0.0..=1.0`).
    damping: Option<f64>,
    /// Pin vertex group specification (`{ "vertex_group": "<name>" }`).
    pins: Option<ClothPins>,
    /// Enable spatial-hashed non-adjacent self-collision (default false).
    self_collision: Option<bool>,
    /// Shell thickness in metres (default 0.005).
    thickness: Option<f64>,
    /// Optional closed-mesh target volume multiplier for internal pressure (`0.0..=10.0`).
    pressure: Option<f64>,
    /// Optional XPBD compliance for pressure constraint in m/N (`0.0..=1e6`).
    pressure_compliance: Option<f64>,
    /// Number of XPBD substeps per frame (`1..=64`, default 10).
    substeps: Option<u32>,
}

#[derive(Serialize, JsonSchema)]
struct ClothSetOutput {
    entity: String,
    removed: bool,
    preset: Option<ClothPreset>,
    vertex_count: usize,
    pinned_count: usize,
    thickness: f64,
    self_collision: bool,
    substeps: u32,
}

fn check_range(val: f64, min: f64, max: f64, path: &str) -> Result<()> {
    if !val.is_finite() || !(min..=max).contains(&val) {
        return Err(Error::new(
            Code::ClothInvalidValue,
            path,
            format!("value must be finite and in {min}..={max}"),
        ));
    }
    Ok(())
}

fn cloth_set(cx: &mut EditContext, input: ClothSetInput) -> Result<ClothSetOutput> {
    if input.remove {
        if cx.scene_mut().cloth.remove(&input.entity).is_none() {
            return Err(Error::new(
                Code::ClothNotFound,
                "/entity",
                format!("entity {} has no cloth component", quoted(&input.entity)),
            ));
        }
        return Ok(ClothSetOutput {
            entity: input.entity,
            removed: true,
            preset: None,
            vertex_count: 0,
            pinned_count: 0,
            thickness: DEFAULT_CLOTH_THICKNESS,
            self_collision: false,
            substeps: DEFAULT_CLOTH_SUBSTEPS,
        });
    }

    let mut cfg = match (input.preset, cx.scene().cloth.get(&input.entity)) {
        (Some(preset), _) => ClothConfig::from_preset(preset),
        (None, Some(existing)) => existing.clone(),
        (None, None) => ClothConfig::default(),
    };
    if let Some(v) = input.area_density {
        check_range(v, MIN_CLOTH_DENSITY, MAX_CLOTH_DENSITY, "/area_density")?;
        cfg.area_density = v;
    }
    if let Some(v) = input.stretch_compliance {
        check_range(v, 0.0, MAX_CLOTH_COMPLIANCE, "/stretch_compliance")?;
        cfg.stretch_compliance = v;
    }
    if let Some(v) = input.shear_compliance {
        check_range(v, 0.0, MAX_CLOTH_COMPLIANCE, "/shear_compliance")?;
        cfg.shear_compliance = v;
    }
    if let Some(v) = input.bending_compliance {
        check_range(v, 0.0, MAX_CLOTH_COMPLIANCE, "/bending_compliance")?;
        cfg.bending_compliance = v;
    }
    if let Some(v) = input.damping {
        check_range(v, 0.0, 1.0, "/damping")?;
        cfg.damping = v;
    }
    if let Some(v) = input.thickness {
        check_range(v, MIN_CLOTH_THICKNESS, MAX_CLOTH_THICKNESS, "/thickness")?;
        cfg.thickness = v;
    }
    if let Some(v) = input.pressure {
        check_range(v, 0.0, MAX_CLOTH_PRESSURE, "/pressure")?;
        cfg.pressure = Some(v);
    }
    if let Some(v) = input.pressure_compliance {
        check_range(v, 0.0, MAX_CLOTH_COMPLIANCE, "/pressure_compliance")?;
        cfg.pressure_compliance = Some(v);
    }
    if let Some(v) = input.substeps {
        if !(1..=MAX_CLOTH_SUBSTEPS).contains(&v) {
            return Err(Error::new(
                Code::ClothInvalidValue,
                "/substeps",
                format!("substeps must be in 1..={MAX_CLOTH_SUBSTEPS}"),
            ));
        }
        cfg.substeps = v;
    }
    if let Some(v) = input.self_collision {
        cfg.self_collision = v;
    }
    if let Some(pins) = input.pins {
        check_vertex_group_id("/pins/vertex_group", &pins.vertex_group)?;
        cfg.pins = Some(pins);
    }

    // Validate entity, mesh vertex count limit, and pin vertex group existence before mutating.
    let (vertex_count, pinned_count) = {
        let scene = cx.scene();
        let evaluated = cx.registry().evaluate(scene)?;
        let data = extract_cloth_mesh(scene, &evaluated, &input.entity, &cfg)?;
        let pinned = data.pinned_mask.iter().filter(|&&p| p).count();
        (data.vertex_ids.len(), pinned)
    };

    let output = ClothSetOutput {
        entity: input.entity.clone(),
        removed: false,
        preset: Some(cfg.preset),
        vertex_count,
        pinned_count,
        thickness: cfg.thickness,
        self_collision: cfg.self_collision,
        substeps: cfg.substeps,
    };
    cx.scene_mut().cloth.insert(input.entity, cfg);
    Ok(output)
}

// ---- cloth.inspect ----

fn default_cache() -> String {
    "main".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ClothInspectInput {
    /// Entity ID with a cloth component.
    entity: String,
    /// Frame number to inspect (`0` for rest pose, `>= 1` for baked cache frame).
    frame: u32,
    /// Simulation cache identifier (default `"main"`).
    #[serde(default = "default_cache")]
    cache: String,
    /// Allow inspecting a stale cache.
    #[serde(default)]
    allow_stale: bool,
}

#[derive(Serialize, JsonSchema)]
pub(crate) struct ClothInspectOutput {
    pub(crate) entity: String,
    pub(crate) frame: u32,
    pub(crate) cache: String,
    pub(crate) vertex_count: usize,
    /// Maximum relative edge elongation: `max((len - rest_len) / rest_len)`.
    pub(crate) max_stretch_ratio: f64,
    /// Maximum Euclidean displacement of pinned vertices from their rest positions (m).
    pub(crate) max_pin_displacement: f64,
    /// Count of vertices penetrating an external collider within `0.5 * thickness`.
    pub(crate) penetrations: usize,
    /// Minimum distance from any vertex to the nearest external collider (sphere center distance for spheres).
    pub(crate) min_collider_distance: Option<f64>,
    /// Count of non-adjacent vertex-triangle pairs closer than `0.5 * thickness`.
    pub(crate) self_intersections: usize,
    /// Minimum non-adjacent vertex-to-triangle distance in metres.
    pub(crate) min_self_distance: Option<f64>,
    /// Total kinetic energy in joules (estimated from finite difference against previous frame).
    pub(crate) kinetic_energy: f64,
    /// Enclosed unsigned mesh volume in m³.
    pub(crate) volume: f64,
    /// SHA-256 hash of the frame's `vertex_positions` cache channel asset (empty for frame 0).
    pub(crate) vertex_positions_hash: String,
}

fn load_vertex_positions(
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
                    Code::ClothNotFound,
                    "/entity",
                    format!(
                        "frame {frame} has no cloth vertex positions for {}",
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

fn cloth_inspect(cx: &mut QueryContext, input: ClothInspectInput) -> Result<ClothInspectOutput> {
    check_cache_id(&input.cache, "/cache")?;
    let scene = cx.scene()?;
    let cfg = match scene.cloth.get(&input.entity) {
        Some(c) => c.clone(),
        None => {
            if let Some(sb_cfg) = scene.softbodies.get(&input.entity).cloned() {
                return crate::softbody::inspect_softbody(
                    cx,
                    input.entity,
                    input.frame,
                    input.cache,
                    input.allow_stale,
                    sb_cfg,
                );
            }
            return Err(Error::new(
                Code::ClothNotFound,
                "/entity",
                format!(
                    "entity {} has no cloth or soft-body component",
                    quoted(&input.entity)
                ),
            ));
        }
    };
    let evaluated = cx.registry().evaluate(scene)?;
    let mesh = extract_cloth_mesh(scene, &evaluated, &input.entity, &cfg)?;
    let desc = build_world_desc(scene, &evaluated, Settings::default())?;
    let mut obstacles = ColliderObstacle::from_bodies(&desc.bodies);

    let (positions, prev_positions, fps, vp_hash) = if input.frame == 0 {
        (mesh.rest_world.clone(), None, 60.0, String::new())
    } else {
        let manifest = scene
            .sim_caches
            .get(&input.cache)
            .ok_or_else(|| cache_not_found(&input.cache, "/cache"))?;
        if is_manifest_stale(scene, manifest) && !input.allow_stale {
            return Err(cache_stale(&input.cache, "/cache"));
        }
        if let Some(rb_hash) = manifest
            .frames
            .get(&input.frame)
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
        let (pos, hash) =
            load_vertex_positions(cx, manifest, &input.cache, input.frame, &input.entity)?;
        if pos.len() != mesh.rest_world.len() {
            return Err(Error::new(
                Code::SimCacheCorrupt,
                "/cache",
                "cached vertex count does not match cloth mesh topology",
            ));
        }
        let prev = if input.frame == 1 {
            Some(mesh.rest_world.clone())
        } else if manifest.frames.contains_key(&(input.frame - 1)) {
            load_vertex_positions(cx, manifest, &input.cache, input.frame - 1, &input.entity)
                .ok()
                .map(|(p, _)| p)
                .filter(|p| p.len() == pos.len())
        } else {
            None
        };
        (pos, prev, manifest.fps, hash)
    };

    // Stretch and solver masses.
    let solver = ClothSolver::new(
        cfg.clone(),
        mesh.rest_world.clone(),
        mesh.triangles.clone(),
        &mesh.pinned_mask,
    );
    let mut max_stretch_ratio = 0.0_f64;
    for c in &solver.stretch {
        let len = (positions[c.b] - positions[c.a]).length();
        let ratio = (len - c.rest_length) / c.rest_length;
        if ratio > max_stretch_ratio {
            max_stretch_ratio = ratio;
        }
    }

    let mut max_pin_displacement = 0.0_f64;
    for (i, pin) in solver.pinned_positions.iter().enumerate() {
        if let Some(pin_pos) = pin {
            let disp = (positions[i] - *pin_pos).length();
            if disp > max_pin_displacement {
                max_pin_displacement = disp;
            }
        }
    }

    let mut penetrations = 0usize;
    let mut min_collider_distance: Option<f64> = None;
    let pen_threshold = 0.5 * cfg.thickness;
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

    let (min_self_distance, self_intersections) = if cfg.self_collision {
        measure_self_collision(&positions, &mesh.rest_world, &mesh.triangles, cfg.thickness)
    } else {
        (None, 0)
    };

    let kinetic_energy = match prev_positions {
        Some(prev) => {
            let mut ke = 0.0;
            for i in 0..positions.len() {
                if solver.inv_masses[i] == 0.0 {
                    continue;
                }
                let v = (positions[i] - prev[i]) * fps;
                ke += 0.5 * solver.masses[i] * v.length_squared();
            }
            ke
        }
        None => 0.0,
    };

    let volume = signed_volume(&positions, &mesh.triangles).abs();

    Ok(ClothInspectOutput {
        entity: input.entity,
        frame: input.frame,
        cache: input.cache,
        vertex_count: positions.len(),
        max_stretch_ratio,
        max_pin_displacement,
        penetrations,
        min_collider_distance,
        self_intersections,
        min_self_distance,
        kinetic_energy,
        volume,
        vertex_positions_hash: vp_hash,
    })
}

// ---- Exact FCPK checkpoint format for combined rigid-body + cloth resume ----

pub const COMBINED_CP_MAGIC: &[u8; 4] = b"FCPK";
const COMBINED_CP_VERSION: u32 = 1;
const COMBINED_CP_VERSION_V2: u32 = 2;
const COMBINED_CP_HEADER: usize = 48;

/// Encodes optional rigid-body snapshot bytes and sorted cloth solver states into `FCPK` v1.
pub fn encode_combined_checkpoint(
    rigid_snapshot: Option<&[u8]>,
    cloth_solvers: &BTreeMap<String, ClothSolver>,
) -> Result<Vec<u8>> {
    encode_combined_checkpoint_v2(rigid_snapshot, cloth_solvers, &BTreeMap::new())
}

/// Encodes optional rigid-body snapshot bytes, sorted cloth solver states, and optional sorted
/// soft-body solver states into `FCPK` (v1 when no soft bodies, v2 otherwise).
pub fn encode_combined_checkpoint_v2(
    rigid_snapshot: Option<&[u8]>,
    cloth_solvers: &BTreeMap<String, ClothSolver>,
    softbody_solvers: &BTreeMap<String, crate::softbody::SoftBodySolver>,
) -> Result<Vec<u8>> {
    let mut payload = Vec::new();
    match rigid_snapshot {
        Some(bytes) => {
            payload.push(1);
            payload.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            payload.extend_from_slice(bytes);
        }
        None => {
            payload.push(0);
        }
    }
    payload.extend_from_slice(&(cloth_solvers.len() as u32).to_le_bytes());
    for (id, solver) in cloth_solvers {
        payload.extend_from_slice(&(id.len() as u32).to_le_bytes());
        payload.extend_from_slice(id.as_bytes());
        payload.extend_from_slice(&(solver.positions.len() as u32).to_le_bytes());
        payload.extend_from_slice(&solver.sim_time.to_le_bytes());
        for p in &solver.positions {
            for c in p.to_array() {
                payload.extend_from_slice(&c.to_le_bytes());
            }
        }
        for v in &solver.velocities {
            for c in v.to_array() {
                payload.extend_from_slice(&c.to_le_bytes());
            }
        }
    }
    let version = if softbody_solvers.is_empty() {
        COMBINED_CP_VERSION
    } else {
        payload.extend_from_slice(&(softbody_solvers.len() as u32).to_le_bytes());
        for (id, solver) in softbody_solvers {
            payload.extend_from_slice(&(id.len() as u32).to_le_bytes());
            payload.extend_from_slice(id.as_bytes());
            payload.extend_from_slice(&(solver.positions.len() as u32).to_le_bytes());
            payload.extend_from_slice(&solver.sim_time.to_le_bytes());
            for p in &solver.positions {
                for c in p.to_array() {
                    payload.extend_from_slice(&c.to_le_bytes());
                }
            }
            for v in &solver.velocities {
                for c in v.to_array() {
                    payload.extend_from_slice(&c.to_le_bytes());
                }
            }
        }
        COMBINED_CP_VERSION_V2
    };
    let hash = Sha256::digest(&payload);
    let mut out = Vec::with_capacity(COMBINED_CP_HEADER + payload.len());
    out.extend_from_slice(COMBINED_CP_MAGIC);
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&hash);
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decoded cloth state stored inside an `FCPK` checkpoint.
#[derive(Debug)]
pub struct ClothCheckpointState {
    pub sim_time: f64,
    pub positions: Vec<DVec3>,
    pub velocities: Vec<DVec3>,
}

/// Decoded combined checkpoint containing optional rigid-body snapshot, cloth states,
/// and soft-body lattice states.
#[derive(Debug)]
pub struct CombinedCheckpoint {
    pub rigid_snapshot: Option<Vec<u8>>,
    pub cloth_states: BTreeMap<String, ClothCheckpointState>,
    pub softbody_states: BTreeMap<String, ClothCheckpointState>,
}

/// Validates and decodes an `FCPK` combined checkpoint (v1 or v2) with bounds checking before allocations.
pub fn decode_combined_checkpoint(bytes: &[u8]) -> Result<CombinedCheckpoint> {
    let bad = |msg: &str| {
        Error::new(Code::SimCacheCorrupt, "/checkpoint", msg.to_owned())
            .hint("re-bake the simulation cache with sim.bake --overwrite true")
    };
    if bytes.len() < COMBINED_CP_HEADER {
        return Err(bad("combined checkpoint truncated before header"));
    }
    if &bytes[0..4] != COMBINED_CP_MAGIC {
        return Err(bad("invalid combined checkpoint magic"));
    }
    let ver = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if ver != COMBINED_CP_VERSION && ver != COMBINED_CP_VERSION_V2 {
        return Err(bad("unsupported combined checkpoint version"));
    }
    let len = u64::from_le_bytes([
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ]);
    let payload = &bytes[COMBINED_CP_HEADER..];
    if len != payload.len() as u64 {
        return Err(bad("combined checkpoint payload length mismatch"));
    }
    if Sha256::digest(payload).as_slice() != &bytes[16..48] {
        return Err(bad("combined checkpoint SHA-256 mismatch"));
    }
    let mut pos = 0usize;
    let take = |pos: &mut usize, n: usize| -> Result<&[u8]> {
        if n > payload.len().saturating_sub(*pos) {
            return Err(bad("unexpected end of combined checkpoint payload"));
        }
        let s = &payload[*pos..*pos + n];
        *pos += n;
        Ok(s)
    };
    let read_u32 = |pos: &mut usize| -> Result<u32> {
        let b = take(pos, 4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let read_f64 = |pos: &mut usize| -> Result<f64> {
        let b = take(pos, 8)?;
        let v = f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        if !v.is_finite() {
            return Err(bad("non-finite value in combined checkpoint"));
        }
        Ok(v)
    };
    let read_state_map = |pos: &mut usize,
                          max_verts: usize,
                          label: &str|
     -> Result<BTreeMap<String, ClothCheckpointState>> {
        let count = read_u32(pos)? as usize;
        if count > payload.len().saturating_sub(*pos) / 16 {
            return Err(bad(&format!(
                "invalid {label} count in combined checkpoint"
            )));
        }
        let mut states = BTreeMap::new();
        for _ in 0..count {
            let id_len = read_u32(pos)? as usize;
            let id_raw = take(pos, id_len)?;
            let id = std::str::from_utf8(id_raw)
                .map_err(|_| bad("invalid UTF-8 entity ID in combined checkpoint"))?
                .to_owned();
            let vc = read_u32(pos)? as usize;
            if vc > max_verts {
                return Err(bad(&format!(
                    "{label} vertex count exceeds limit in checkpoint"
                )));
            }
            let needed = vc
                .checked_mul(48)
                .ok_or_else(|| bad("checkpoint byte count overflows"))?;
            if needed > payload.len().saturating_sub(*pos) {
                return Err(bad(&format!("truncated {label} checkpoint vertex buffers")));
            }
            let sim_time = read_f64(pos)?;
            let mut positions = Vec::with_capacity(vc);
            for _ in 0..vc {
                positions.push(DVec3::new(read_f64(pos)?, read_f64(pos)?, read_f64(pos)?));
            }
            let mut velocities = Vec::with_capacity(vc);
            for _ in 0..vc {
                velocities.push(DVec3::new(read_f64(pos)?, read_f64(pos)?, read_f64(pos)?));
            }
            states.insert(
                id,
                ClothCheckpointState {
                    sim_time,
                    positions,
                    velocities,
                },
            );
        }
        Ok(states)
    };
    let has_rigid = take(&mut pos, 1)?[0];
    let rigid_snapshot = match has_rigid {
        0 => None,
        1 => {
            let rlen = read_u32(&mut pos)? as usize;
            Some(take(&mut pos, rlen)?.to_vec())
        }
        _ => return Err(bad("invalid rigid snapshot flag in combined checkpoint")),
    };
    let cloth_states = read_state_map(&mut pos, MAX_CLOTH_VERTICES, "cloth")?;
    let softbody_states = if ver == COMBINED_CP_VERSION_V2 {
        read_state_map(
            &mut pos,
            formora_core::softbody::MAX_SOFTBODY_VERTICES,
            "softbody",
        )?
    } else {
        BTreeMap::new()
    };
    if pos != payload.len() {
        return Err(bad("trailing bytes in combined checkpoint payload"));
    }
    Ok(CombinedCheckpoint {
        rigid_snapshot,
        cloth_states,
        softbody_states,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fcpk_checkpoint_round_trip_and_corruption_checks() {
        let cfg = ClothConfig::from_preset(ClothPreset::Cotton);
        let rest = vec![
            DVec3::new(0.0, 0.0, 0.0),
            DVec3::new(1.0, 0.0, 0.0),
            DVec3::new(0.0, 1.0, 0.0),
        ];
        let mut solver = ClothSolver::new(cfg, rest, vec![[0, 1, 2]], &[true, false, false]);
        solver.positions[1] = DVec3::new(1.0, 0.0, -0.123_456_789);
        solver.velocities[1] = DVec3::new(0.1, -0.2, 0.3);
        solver.sim_time = 0.5;
        let mut map = BTreeMap::new();
        map.insert("flag".into(), solver);

        let encoded = encode_combined_checkpoint(Some(b"fake-fphy"), &map).unwrap();
        let decoded = decode_combined_checkpoint(&encoded).unwrap();
        assert_eq!(decoded.rigid_snapshot.as_deref(), Some(&b"fake-fphy"[..]));
        let st = &decoded.cloth_states["flag"];
        assert_eq!(st.sim_time, 0.5);
        assert_eq!(st.positions[1], DVec3::new(1.0, 0.0, -0.123_456_789));
        assert_eq!(st.velocities[1], DVec3::new(0.1, -0.2, 0.3));

        // Truncated
        assert_eq!(
            decode_combined_checkpoint(&encoded[..10]).unwrap_err().code,
            Code::SimCacheCorrupt
        );
        // Bad magic
        let mut bad = encoded.clone();
        bad[0] = b'X';
        assert_eq!(
            decode_combined_checkpoint(&bad).unwrap_err().code,
            Code::SimCacheCorrupt
        );
        // Checksum mismatch
        let mut flipped = encoded;
        let last = flipped.len() - 1;
        flipped[last] ^= 0xff;
        assert_eq!(
            decode_combined_checkpoint(&flipped).unwrap_err().code,
            Code::SimCacheCorrupt
        );

        // V2 checkpoint with soft-body state round-trips bit-identically.
        let sb_verts = vec![
            DVec3::new(-0.5, -0.5, -0.5),
            DVec3::new(0.5, -0.5, -0.5),
            DVec3::new(-0.5, 0.5, -0.5),
            DVec3::new(0.5, 0.5, -0.5),
            DVec3::new(-0.5, -0.5, 0.5),
            DVec3::new(0.5, -0.5, 0.5),
            DVec3::new(-0.5, 0.5, 0.5),
            DVec3::new(0.5, 0.5, 0.5),
        ];
        let sb_tris = vec![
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
        let mut sb_solver = crate::softbody::SoftBodySolver::new(
            formora_core::softbody::SoftBodyConfig {
                resolution: 2,
                ..formora_core::softbody::SoftBodyConfig::default()
            },
            sb_verts,
            sb_tris,
        )
        .unwrap();
        sb_solver.positions[0] = DVec3::new(-0.51, -0.5, -0.49);
        sb_solver.velocities[0] = DVec3::new(0.0, 0.0, -1.2345);
        sb_solver.sim_time = 0.25;
        let mut sb_map = BTreeMap::new();
        sb_map.insert("jelly".into(), sb_solver);
        let encoded_v2 = encode_combined_checkpoint_v2(Some(b"rb-v2"), &map, &sb_map).unwrap();
        assert_eq!(
            u32::from_le_bytes([encoded_v2[4], encoded_v2[5], encoded_v2[6], encoded_v2[7]]),
            2
        );
        let decoded_v2 = decode_combined_checkpoint(&encoded_v2).unwrap();
        assert_eq!(decoded_v2.rigid_snapshot.as_deref(), Some(&b"rb-v2"[..]));
        assert!(decoded_v2.cloth_states.contains_key("flag"));
        let sb_st = &decoded_v2.softbody_states["jelly"];
        assert_eq!(sb_st.sim_time, 0.25);
        assert_eq!(sb_st.positions[0], DVec3::new(-0.51, -0.5, -0.49));
        assert_eq!(sb_st.velocities[0], DVec3::new(0.0, 0.0, -1.2345));
    }

    #[test]
    fn bending_constraint_reduces_dihedral_error_toward_rest() {
        let mut cfg = ClothConfig::from_preset(ClothPreset::Leather);
        cfg.bending_compliance = 0.0;
        cfg.stretch_compliance = 1e6;
        cfg.shear_compliance = 1e6;
        let rest = vec![
            DVec3::new(0.0, 0.0, 0.0),
            DVec3::new(0.0, 1.0, 0.0),
            DVec3::new(1.0, 0.0, 0.0),
            DVec3::new(-1.0, 0.0, 0.0),
        ];
        let tris = vec![[0, 1, 2], [1, 0, 3]];
        let mut solver = ClothSolver::new(cfg, rest, tris, &[false, false, false, false]);
        // Fold wing vertices upward to +Z.
        solver.positions[2] = DVec3::new(0.7, 0.0, 0.7);
        solver.positions[3] = DVec3::new(-0.7, 0.0, 0.7);
        let initial_z = solver.positions[2].z + solver.positions[3].z;
        solver
            .step_frame(1.0 / 60.0, DVec3::ZERO, &[], &[], 0, 1)
            .unwrap();
        let after_z = solver.positions[2].z + solver.positions[3].z;
        assert!(
            after_z < initial_z * 0.5,
            "bending should flatten fold: initial_z={initial_z}, after_z={after_z}"
        );
    }

    #[test]
    fn presets_expose_expected_distinct_parameters() {
        let cotton = ClothPreset::Cotton.params();
        let silk = ClothPreset::Silk.params();
        let leather = ClothPreset::Leather.params();
        let rubber = ClothPreset::Rubber.params();
        assert!(silk.area_density < cotton.area_density);
        assert!(cotton.area_density < leather.area_density);
        assert!(leather.bending_compliance < silk.bending_compliance);
        assert!(rubber.stretch_compliance > cotton.stretch_compliance);
    }
}
