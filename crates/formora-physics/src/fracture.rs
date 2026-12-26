//! Fracture operations (`fracture.create`, `fracture.damage_set`, `fracture.apply`,
//! `fracture.inspect`) and deterministic rigid-cluster fracture simulation.
//! See `docs/fracture.md`.
use crate::particles::sim::ExternalParticleEvent;
use crate::{Body, BodyKind, Collider, Shape, World};
use formora_core::error::{Code, Error, quoted};
use formora_core::fracture::{
    AnchorSpec, DEFAULT_FRACTURE_DENSITY, FractureData, FractureDistribution, FractureImpulse,
    FractureSet, decode_fracture_data,
};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::{EntityKind, Geometry, Scene};
use formora_core::sim_cache::{
    ChannelData, ChannelKind, RigidBodySample, SimEventSample, VariableMeshSample, cache_not_found,
    cache_stale, check_cache_id, decode_channel, frame_missing, is_manifest_stale, map_corrupt,
    parse_cache_asset_id,
};
use formora_core::transforms::world_matrices_validated;
use formora_mesh::fracture::voronoi_fracture;
use glam::{DMat4, DQuat, DVec3};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Magic header bytes for a combined rigid-body + fracture checkpoint snapshot.
pub const FRACTURE_CHECKPOINT_MAGIC: &[u8; 4] = b"FFCK";
/// Format version for combined fracture checkpoints.
pub const FRACTURE_CHECKPOINT_VERSION: u32 = 1;
/// Header size in bytes (magic 4 + version 4 + payload_len 8 + sha256 32).
pub const FRACTURE_CHECKPOINT_HEADER_BYTES: usize = 48;

/// Registers `fracture.create`, `fracture.damage_set`, `fracture.apply`, and `fracture.inspect`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let wall = (
        "mesh.primitive_cube",
        json!({"mesh": "wall", "size": [4.0, 0.2, 3.0], "translation": [0.0, 0.0, 1.5]}),
    );
    let frac = (
        "fracture.create",
        json!({"entity": "wall", "pieces": 12, "seed": 11}),
    );
    for op in [
        Operation::edit(
            "fracture.create",
            "Split a closed manifold entity mesh into convex Voronoi pieces and breakable links",
            create,
        )
        .example_after(
            [wall.clone()],
            json!({"entity": "wall", "pieces": 12, "seed": 11}),
        ),
        Operation::edit(
            "fracture.damage_set",
            "Set break strength (N*s), anchor policy, and break event channel on a fractured entity",
            damage_set,
        )
        .example_after(
            [wall.clone(), frac.clone()],
            json!({"entity": "wall", "strength": 500.0, "anchors": "bottom", "emit_events": "wall_break"}),
        ),
        Operation::edit(
            "fracture.apply",
            "Schedule a radial-falloff impulse (N*s) on a fractured entity at a given frame",
            apply,
        )
        .example_after(
            [wall.clone(), frac.clone()],
            json!({"entity": "wall", "frame": 10, "point": [0.0, 0.0, 1.5], "radius": 0.6, "impulse": 2000.0}),
        ),
        Operation::query(
            "fracture.inspect",
            "Inspect piece count, volumes, hash, broken links, active clusters, and displacements",
            inspect,
        )
        .example_after([wall, frac], json!({"entity": "wall"})),
    ] {
        registry.add(op)?;
    }
    Ok(())
}

// ---- fracture.create ----

fn default_distribution() -> String {
    "uniform".into()
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FractureCreate {
    /// Target mesh entity ID.
    entity: String,
    /// Number of Voronoi pieces (`2..=5000`).
    pieces: usize,
    /// Seed distribution: `"uniform"` (default) or `"radial"`.
    #[serde(default = "default_distribution")]
    distribution: String,
    /// World/local center `[x, y, z]` required when `distribution` is `"radial"`.
    #[serde(default)]
    center: Option<[f64; 3]>,
    /// Required explicit deterministic seed.
    seed: u64,
    /// Optional material ID for interior cut faces.
    #[serde(default)]
    inner_material: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct FractureCreateOutput {
    entity: String,
    source_mesh: String,
    pieces: usize,
    links: usize,
    total_volume: f64,
    source_volume: f64,
    volume_relative_error: f64,
    euler_all_two: bool,
    all_closed_manifold: bool,
    data_hash: String,
    data_asset: String,
}

fn mat_to_rows(m: DMat4) -> [[f64; 4]; 4] {
    m.transpose().to_cols_array_2d()
}

fn rows_to_mat(r: &[[f64; 4]; 4]) -> DMat4 {
    DMat4::from_cols_array_2d(r).transpose()
}

fn create(cx: &mut EditContext, input: FractureCreate) -> Result<FractureCreateOutput> {
    let distribution = match input.distribution.as_str() {
        "uniform" => FractureDistribution::Uniform,
        "radial" => {
            let center = input.center.ok_or_else(|| {
                Error::new(
                    Code::InputInvalid,
                    "/center",
                    "distribution \"radial\" requires a \"center\" [x, y, z] point",
                )
            })?;
            FractureDistribution::Radial { center }
        }
        other => {
            return Err(Error::new(
                Code::InputInvalid,
                "/distribution",
                format!("unknown distribution \"{other}\"; expected \"uniform\" or \"radial\""),
            ));
        }
    };

    if let Some(mat_id) = input.inner_material.as_deref() {
        if !cx.scene().materials.contains_key(mat_id) {
            return Err(Error::new(
                Code::MaterialNotFound,
                "/inner_material",
                format!("material {} does not exist", quoted(mat_id)),
            ));
        }
    }

    let (source_mesh, asset, source_world) = {
        let scene = cx.scene();
        let entity = scene.entities.get(&input.entity).ok_or_else(|| {
            Error::new(
                Code::EntityNotFound,
                "/entity",
                format!("entity {} does not exist", quoted(&input.entity)),
            )
        })?;
        let mesh_id = match &entity.content {
            EntityKind::Mesh {
                geometry: Geometry::Asset { id },
                ..
            } => id.clone(),
            _ => {
                return Err(Error::new(
                    Code::FractureNonManifold,
                    "/entity",
                    format!(
                        "entity {} does not reference a closed manifold mesh asset",
                        quoted(&input.entity)
                    ),
                ));
            }
        };
        let mesh_asset = scene.mesh(&mesh_id)?.clone();
        let worlds =
            world_matrices_validated(scene).map_err(|e| Error::new(Code::SceneInvalid, "", e.0))?;
        let world = worlds
            .get(&input.entity)
            .copied()
            .unwrap_or(DMat4::IDENTITY);
        (mesh_id, mesh_asset, mat_to_rows(world))
    };

    // Transform distribution center from world space into source-mesh local space.
    let local_dist = match distribution {
        FractureDistribution::Uniform => FractureDistribution::Uniform,
        FractureDistribution::Radial { center } => {
            let w_mat = rows_to_mat(&source_world);
            let inv = w_mat.inverse();
            let local_c = inv.transform_point3(DVec3::from_array(center));
            FractureDistribution::Radial {
                center: local_c.to_array(),
            }
        }
    };

    let result = voronoi_fracture(&asset, input.pieces, &local_dist, input.seed)?;
    let data_asset_id = cx.write_asset_atomic(result.encoded.clone())?;
    let data_asset = data_asset_id.to_string();

    let rel_err = if result.source_volume > 0.0 {
        (result.total_volume - result.source_volume).abs() / result.source_volume
    } else {
        0.0
    };
    let link_count = result.data.links.len();
    let piece_count = result.data.pieces.len();

    let prev = cx.scene().fractures.get(&input.entity);
    let damage = prev.map(|p| p.damage.clone()).unwrap_or_default();
    let impulses = prev.map(|p| p.impulses.clone()).unwrap_or_default();

    let set = FractureSet {
        entity: input.entity.clone(),
        source_mesh: source_mesh.clone(),
        source_world,
        pieces: piece_count,
        distribution,
        seed: input.seed,
        inner_material: input.inner_material,
        data_asset: data_asset.clone(),
        data_hash: result.data_hash.clone(),
        total_volume: result.total_volume,
        source_volume: result.source_volume,
        link_count,
        damage,
        impulses,
    };

    cx.scene_mut().fractures.insert(input.entity.clone(), set);

    Ok(FractureCreateOutput {
        entity: input.entity,
        source_mesh,
        pieces: piece_count,
        links: link_count,
        total_volume: result.total_volume,
        source_volume: result.source_volume,
        volume_relative_error: rel_err,
        euler_all_two: result.euler_all_two,
        all_closed_manifold: result.all_closed_manifold,
        data_hash: result.data_hash,
        data_asset,
    })
}

// ---- fracture.damage_set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FractureDamageSet {
    /// Fractured entity ID.
    entity: String,
    /// Link bond strength in N·s (`>= 0`).
    strength: f64,
    /// Anchors: `"bottom"`, `"top"`, `"none"`, `[piece_idx, ...]`, or `{"min":[...],"max":[...]}`.
    #[serde(default)]
    anchors: AnchorSpec,
    /// Optional event channel emitted when links break.
    #[serde(default)]
    emit_events: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct FractureDamageSetOutput {
    entity: String,
    strength: f64,
    anchors: AnchorSpec,
    emit_events: Option<String>,
    anchored_pieces: usize,
}

fn fracture_not_found(entity: &str) -> Error {
    Error::new(
        Code::FractureNotFound,
        "/entity",
        format!("entity {} has no fracture setup", quoted(entity)),
    )
    .hint("run fracture.create first")
}

fn damage_set(cx: &mut EditContext, input: FractureDamageSet) -> Result<FractureDamageSetOutput> {
    if !input.strength.is_finite() || input.strength < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/strength",
            "strength must be finite and >= 0",
        ));
    }
    if let AnchorSpec::Bounds { min, max } = &input.anchors {
        if !min.iter().all(|v| v.is_finite())
            || !max.iter().all(|v| v.is_finite())
            || min[0] > max[0]
            || min[1] > max[1]
            || min[2] > max[2]
        {
            return Err(Error::new(
                Code::InputInvalid,
                "/anchors",
                "anchor bounds must be finite with min <= max on every axis",
            ));
        }
    }
    if let Some(ch) = &input.emit_events {
        if ch.is_empty() || ch.len() > 128 {
            return Err(Error::new(
                Code::InputInvalid,
                "/emit_events",
                "emit_events channel name must be 1 to 128 bytes",
            ));
        }
    }

    let (data_asset_str, source_world, pieces_len) = {
        let fs = cx
            .scene()
            .fractures
            .get(&input.entity)
            .ok_or_else(|| fracture_not_found(&input.entity))?;
        (fs.data_asset.clone(), fs.source_world, fs.pieces)
    };
    if let AnchorSpec::Indices(list) = &input.anchors {
        for (i, &idx) in list.iter().enumerate() {
            if idx as usize >= pieces_len {
                return Err(Error::new(
                    Code::InputInvalid,
                    format!("/anchors/{i}"),
                    format!("piece index {idx} is out of range (0..{pieces_len})"),
                ));
            }
        }
    }

    let asset_id = parse_cache_asset_id(&data_asset_str, "/data_asset")?;
    let raw = cx
        .asset(&asset_id)
        .map_err(|e| map_corrupt("/data_asset", e))?;
    let data = decode_fracture_data(&raw, "/data_asset")?;
    let anchored = compute_anchored_mask(&data, &rows_to_mat(&source_world), &input.anchors);
    let anchored_pieces = anchored.iter().filter(|&&a| a).count();

    let fs = cx
        .scene_mut()
        .fractures
        .get_mut(&input.entity)
        .ok_or_else(|| fracture_not_found(&input.entity))?;
    fs.damage.strength = input.strength;
    fs.damage.anchors = input.anchors.clone();
    fs.damage.emit_events = input.emit_events.clone();

    Ok(FractureDamageSetOutput {
        entity: input.entity,
        strength: input.strength,
        anchors: input.anchors,
        emit_events: input.emit_events,
        anchored_pieces,
    })
}

// ---- fracture.apply ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FractureApply {
    /// Fractured entity ID.
    entity: String,
    /// 1-indexed frame at which to apply the impulse.
    frame: u32,
    /// World-space application point `[x, y, z]` in metres.
    point: [f64; 3],
    /// Linear falloff radius in metres (`> 0`).
    radius: f64,
    /// Peak impulse magnitude in N·s (`>= 0`).
    impulse: f64,
    /// Optional impulse direction vector (defaults to outward from `point`).
    #[serde(default)]
    direction: Option<[f64; 3]>,
}

#[derive(Serialize, JsonSchema)]
struct FractureApplyOutput {
    entity: String,
    frame: u32,
    scheduled_impulses: usize,
}

fn apply(cx: &mut EditContext, input: FractureApply) -> Result<FractureApplyOutput> {
    if input.frame == 0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/frame",
            "frame must be at least 1",
        ));
    }
    if !input.point.iter().all(|v| v.is_finite()) {
        return Err(Error::new(
            Code::InputInvalid,
            "/point",
            "point coordinates must be finite",
        ));
    }
    if !input.radius.is_finite() || input.radius <= 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/radius",
            "radius must be finite and > 0",
        ));
    }
    if !input.impulse.is_finite() || input.impulse < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/impulse",
            "impulse must be finite and >= 0",
        ));
    }
    if let Some(dir) = input.direction {
        let len2 = dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2];
        if !dir.iter().all(|v| v.is_finite()) || len2 <= 1e-12 {
            return Err(Error::new(
                Code::InputInvalid,
                "/direction",
                "direction must be finite and non-zero",
            ));
        }
    }

    let fs = cx
        .scene_mut()
        .fractures
        .get_mut(&input.entity)
        .ok_or_else(|| fracture_not_found(&input.entity))?;
    fs.impulses.push(FractureImpulse {
        frame: input.frame,
        point: input.point,
        radius: input.radius,
        impulse: input.impulse,
        direction: input.direction,
    });
    let scheduled_impulses = fs.impulses.len();

    Ok(FractureApplyOutput {
        entity: input.entity,
        frame: input.frame,
        scheduled_impulses,
    })
}

// ---- fracture.inspect ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FractureInspect {
    /// Fractured entity ID.
    entity: String,
    /// Optional simulation cache ID (defaults to `"main"` when `frame` is specified).
    #[serde(default)]
    cache: Option<String>,
    /// Optional 1-indexed frame to inspect inside the cache.
    #[serde(default)]
    frame: Option<u32>,
}

#[derive(Serialize, JsonSchema)]
struct PieceDisplacement {
    id: u32,
    anchored: bool,
    displacement: f64,
    vertical_drop: f64,
    position: [f64; 3],
}

#[derive(Serialize, JsonSchema)]
struct FractureInspectOutput {
    entity: String,
    source_mesh: String,
    pieces: usize,
    links: usize,
    total_volume: f64,
    source_volume: f64,
    volume_relative_error: f64,
    data_hash: String,
    seed: u64,
    distribution: String,
    anchored_pieces: usize,
    strength: f64,
    emit_events: Option<String>,
    scheduled_impulses: usize,
    cache: Option<String>,
    frame: Option<u32>,
    broken_links: usize,
    intact_links: usize,
    active_clusters: usize,
    max_displacement: f64,
    anchored_max_displacement: f64,
    pieces_fallen_over_half_metre: usize,
    break_event_count: usize,
    piece_displacements: Vec<PieceDisplacement>,
}

fn inspect(cx: &mut QueryContext, input: FractureInspect) -> Result<FractureInspectOutput> {
    let scene = cx.scene()?;
    let fs = scene
        .fractures
        .get(&input.entity)
        .ok_or_else(|| fracture_not_found(&input.entity))?;
    let data_asset_id = parse_cache_asset_id(&fs.data_asset, "/data_asset")?;
    let raw_data = cx
        .asset(&data_asset_id)
        .map_err(|e| map_corrupt("/data_asset", e))?;
    let data = decode_fracture_data(&raw_data, "/data_asset")?;
    let source_world = rows_to_mat(&fs.source_world);
    let anchored = compute_anchored_mask(&data, &source_world, &fs.damage.anchors);
    let anchored_pieces = anchored.iter().filter(|&&a| a).count();
    let initial_centroids: Vec<DVec3> = data
        .pieces
        .iter()
        .map(|p| source_world.transform_point3(DVec3::from_array(p.centroid)))
        .collect();

    let rel_err = if fs.source_volume > 0.0 {
        (fs.total_volume - fs.source_volume).abs() / fs.source_volume
    } else {
        0.0
    };

    let (
        used_cache,
        used_frame,
        broken_links,
        active_clusters,
        max_displacement,
        anchored_max_displacement,
        pieces_fallen_over_half_metre,
        break_event_count,
        piece_displacements,
    ) = if let Some(frame) = input.frame {
        let cache_id = input.cache.clone().unwrap_or_else(|| "main".into());
        check_cache_id(&cache_id, "/cache")?;
        let manifest = scene
            .sim_caches
            .get(&cache_id)
            .ok_or_else(|| cache_not_found(&cache_id, "/cache"))?;
        if is_manifest_stale(scene, manifest) {
            return Err(cache_stale(&cache_id, "/cache"));
        }
        let frame_map = manifest
            .frames
            .get(&frame)
            .ok_or_else(|| frame_missing(&cache_id, frame, "/frame"))?;

        // Collect all broken links for this entity across frames `1..=frame`.
        let mut broken_pairs: BTreeSet<(u32, u32)> = BTreeSet::new();
        let mut ev_count = 0usize;
        for (&f_num, f_channels) in manifest.frames.range(..=frame) {
            let _ = f_num;
            if let Some(ev_id_str) = f_channels.get(ChannelKind::Events.as_str()) {
                let ev_id = parse_cache_asset_id(ev_id_str, "/events")?;
                let ev_bytes = cx.asset(&ev_id).map_err(|e| map_corrupt("/events", e))?;
                if let ChannelData::Events(events) = decode_channel(&ev_bytes, "/events")? {
                    for ev in events {
                        if ev.kind == "fracture_break" && ev.a == input.entity {
                            ev_count += 1;
                            if let Some((a_s, b_s)) = ev.b.split_once(':') {
                                if let (Ok(a), Ok(b)) = (a_s.parse::<u32>(), b_s.parse::<u32>()) {
                                    broken_pairs.insert((a.min(b), a.max(b)));
                                }
                            }
                        }
                    }
                }
            }
        }

        let intact_links: Vec<(u32, u32)> = data
            .links
            .iter()
            .map(|l| (l.a, l.b))
            .filter(|pair| !broken_pairs.contains(pair))
            .collect();
        let comps = connected_components(data.pieces.len(), &intact_links);
        let active_clusters = comps.len();

        // Decode rigid-body poses at `frame`.
        let mut rb_map = BTreeMap::new();
        if let Some(rb_id_str) = frame_map.get(ChannelKind::RigidBodies.as_str()) {
            let rb_id = parse_cache_asset_id(rb_id_str, "/rigid_bodies")?;
            let rb_bytes = cx
                .asset(&rb_id)
                .map_err(|e| map_corrupt("/rigid_bodies", e))?;
            if let ChannelData::RigidBodies(m) = decode_channel(&rb_bytes, "/rigid_bodies")? {
                rb_map = m;
            }
        }

        let mut max_disp = 0.0_f64;
        let mut anchored_max = 0.0_f64;
        let mut fallen = 0usize;
        let mut disps = Vec::with_capacity(data.pieces.len());
        for (i, piece) in data.pieces.iter().enumerate() {
            let init = initial_centroids[i];
            let key = piece_body_key(&input.entity, piece.id);
            let pos = rb_map
                .get(&key)
                .map(|s| DVec3::from_array(s.position))
                .unwrap_or(init);
            let disp = pos.distance(init);
            let drop = init.z - pos.z;
            if disp > max_disp {
                max_disp = disp;
            }
            if anchored[i] && disp > anchored_max {
                anchored_max = disp;
            }
            if drop > 0.5 {
                fallen += 1;
            }
            disps.push(PieceDisplacement {
                id: piece.id,
                anchored: anchored[i],
                displacement: disp,
                vertical_drop: drop,
                position: pos.to_array(),
            });
        }

        (
            Some(cache_id),
            Some(frame),
            broken_pairs.len(),
            active_clusters,
            max_disp,
            anchored_max,
            fallen,
            ev_count,
            disps,
        )
    } else {
        let disps = data
            .pieces
            .iter()
            .enumerate()
            .map(|(i, p)| PieceDisplacement {
                id: p.id,
                anchored: anchored[i],
                displacement: 0.0,
                vertical_drop: 0.0,
                position: initial_centroids[i].to_array(),
            })
            .collect();
        let links: Vec<(u32, u32)> = data.links.iter().map(|l| (l.a, l.b)).collect();
        let comps = connected_components(data.pieces.len(), &links);
        (None, None, 0, comps.len(), 0.0, 0.0, 0, 0, disps)
    };

    Ok(FractureInspectOutput {
        entity: fs.entity.clone(),
        source_mesh: fs.source_mesh.clone(),
        pieces: fs.pieces,
        links: fs.link_count,
        total_volume: fs.total_volume,
        source_volume: fs.source_volume,
        volume_relative_error: rel_err,
        data_hash: fs.data_hash.clone(),
        seed: fs.seed,
        distribution: fs.distribution.kind_name().into(),
        anchored_pieces,
        strength: fs.damage.strength,
        emit_events: fs.damage.emit_events.clone(),
        scheduled_impulses: fs.impulses.len(),
        cache: used_cache,
        frame: used_frame,
        broken_links,
        intact_links: fs.link_count.saturating_sub(broken_links),
        active_clusters,
        max_displacement,
        anchored_max_displacement,
        pieces_fallen_over_half_metre,
        break_event_count,
        piece_displacements,
    })
}

// ---- Shared topology helpers ----

/// Key used in `ChannelData::RigidBodies` for individual fracture piece samples.
pub fn piece_body_key(entity: &str, piece_id: u32) -> String {
    format!("{entity}__p{piece_id:04}")
}

/// Computes the boolean anchor mask over all pieces for the given [`AnchorSpec`].
pub fn compute_anchored_mask(
    data: &FractureData,
    source_world: &DMat4,
    anchors: &AnchorSpec,
) -> Vec<bool> {
    let n = data.pieces.len();
    let mut mask = vec![false; n];
    if n == 0 {
        return mask;
    }
    match anchors {
        AnchorSpec::None => {}
        AnchorSpec::Indices(list) => {
            for &idx in list {
                if let Some(slot) = mask.get_mut(idx as usize) {
                    *slot = true;
                }
            }
        }
        AnchorSpec::Bounds { min, max } => {
            for (i, p) in data.pieces.iter().enumerate() {
                let c = source_world.transform_point3(DVec3::from_array(p.centroid));
                if c.x >= min[0]
                    && c.x <= max[0]
                    && c.y >= min[1]
                    && c.y <= max[1]
                    && c.z >= min[2]
                    && c.z <= max[2]
                {
                    mask[i] = true;
                }
            }
        }
        AnchorSpec::Bottom | AnchorSpec::Top => {
            let mut global_min_z = f64::INFINITY;
            let mut global_max_z = f64::NEG_INFINITY;
            let mut piece_min_z = Vec::with_capacity(n);
            let mut piece_max_z = Vec::with_capacity(n);
            for p in &data.pieces {
                let mut lo = f64::INFINITY;
                let mut hi = f64::NEG_INFINITY;
                for &v in &p.positions {
                    let w = source_world.transform_point3(DVec3::from_array(v));
                    lo = lo.min(w.z);
                    hi = hi.max(w.z);
                }
                global_min_z = global_min_z.min(lo);
                global_max_z = global_max_z.max(hi);
                piece_min_z.push(lo);
                piece_max_z.push(hi);
            }
            let height = (global_max_z - global_min_z).max(0.0);
            let band = (height * 0.04).max(0.02);
            for i in 0..n {
                mask[i] = match anchors {
                    AnchorSpec::Bottom => piece_min_z[i] <= global_min_z + band,
                    AnchorSpec::Top => piece_max_z[i] >= global_max_z - band,
                    _ => false,
                };
            }
        }
    }
    mask
}

fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn connected_components(n: usize, edges: &[(u32, u32)]) -> Vec<Vec<usize>> {
    let mut parent: Vec<usize> = (0..n).collect();
    for &(a, b) in edges {
        let ra = uf_find(&mut parent, a as usize);
        let rb = uf_find(&mut parent, b as usize);
        if ra != rb {
            let lo = ra.min(rb);
            let hi = ra.max(rb);
            parent[hi] = lo;
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        let r = uf_find(&mut parent, i);
        groups.entry(r).or_default().push(i);
    }
    groups.into_values().collect()
}

// ---- Simulation runtime ----

/// Serializable state of one fractured entity for exact checkpoint resume.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FractureEntitySnapshot {
    pub broken: Vec<bool>,
    pub accum_impulse: Vec<f64>,
    pub piece_positions: Vec<[f64; 3]>,
    pub piece_rotations: Vec<[f64; 4]>,
    pub piece_linvels: Vec<[f64; 3]>,
    pub piece_angvels: Vec<[f64; 3]>,
    /// Map of active Rapier body ID -> `(is_static, cluster_com_world, member_piece_indices)`.
    pub clusters: BTreeMap<String, (bool, [f64; 3], Vec<usize>)>,
}

/// Serializable envelope for combined rigid-body + fracture + event checkpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FractureBakeCheckpoint {
    pub world_snapshot: Vec<u8>,
    pub entities: BTreeMap<String, FractureEntitySnapshot>,
    /// Map of `channel -> Vec<(position, time)>`.
    pub timed_events: BTreeMap<String, Vec<([f64; 3], f64)>>,
}

pub fn encode_checkpoint(cp: &FractureBakeCheckpoint) -> Result<Vec<u8>> {
    let payload = rmp_serde::to_vec(cp).map_err(|e| {
        Error::new(
            Code::SimCacheCorrupt,
            "/checkpoint",
            format!("cannot serialize fracture checkpoint: {e}"),
        )
    })?;
    let digest = Sha256::digest(&payload);
    let mut out = Vec::with_capacity(FRACTURE_CHECKPOINT_HEADER_BYTES + payload.len());
    out.extend_from_slice(FRACTURE_CHECKPOINT_MAGIC);
    out.extend_from_slice(&FRACTURE_CHECKPOINT_VERSION.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&digest);
    out.extend_from_slice(&payload);
    Ok(out)
}

pub fn decode_checkpoint(bytes: &[u8]) -> Result<FractureBakeCheckpoint> {
    if bytes.len() < FRACTURE_CHECKPOINT_HEADER_BYTES || &bytes[0..4] != FRACTURE_CHECKPOINT_MAGIC {
        return Err(Error::new(
            Code::SimCacheCorrupt,
            "/checkpoint",
            "invalid fracture checkpoint header",
        ));
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != FRACTURE_CHECKPOINT_VERSION {
        return Err(Error::new(
            Code::SimCacheCorrupt,
            "/checkpoint",
            format!("unsupported fracture checkpoint version {version}"),
        ));
    }
    let payload_len = u64::from_le_bytes([
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ]);
    let payload = &bytes[FRACTURE_CHECKPOINT_HEADER_BYTES..];
    if payload_len != payload.len() as u64 {
        return Err(Error::new(
            Code::SimCacheCorrupt,
            "/checkpoint",
            "fracture checkpoint payload length mismatch",
        ));
    }
    let expected = &bytes[16..48];
    let actual = Sha256::digest(payload);
    if actual.as_slice() != expected {
        return Err(Error::new(
            Code::SimCacheCorrupt,
            "/checkpoint",
            "fracture checkpoint SHA-256 checksum mismatch",
        ));
    }
    rmp_serde::from_slice(payload).map_err(|e| {
        Error::new(
            Code::SimCacheCorrupt,
            "/checkpoint",
            format!("corrupt fracture checkpoint payload: {e}"),
        )
    })
}

/// Precomputed immutable geometry for one fractured entity during baking.
struct EntityGeometry {
    set: FractureSet,
    data: FractureData,
    source_world_inv: DMat4,
    anchored: Vec<bool>,
    init_centroids_world: Vec<DVec3>,
    init_verts_world: Vec<Vec<DVec3>>,
    piece_masses: Vec<f64>,
    link_centroids_world: Vec<DVec3>,
    /// Adjacent link indices for each piece (deterministic ascending order).
    piece_links: Vec<Vec<usize>>,
}

/// Active fracture simulation state synchronized with a Rapier [`World`].
pub struct FractureRuntime {
    geoms: BTreeMap<String, EntityGeometry>,
    states: BTreeMap<String, FractureEntitySnapshot>,
    pub timed_events: BTreeMap<String, Vec<ExternalParticleEvent>>,
    /// Reverse lookup: Rapier body ID -> `(entity_id, member_pieces)` for contact impulse attribution.
    body_to_entity: BTreeMap<String, (String, Vec<usize>)>,
}

impl FractureRuntime {
    /// Initializes fracture geometries and registers initial cluster bodies into `world`.
    pub fn init(
        scene: &Scene,
        load_asset: impl Fn(&str) -> Result<Vec<u8>>,
        world: &mut World,
    ) -> Result<Self> {
        let mut geoms = BTreeMap::new();
        let mut states = BTreeMap::new();
        let mut body_to_entity = BTreeMap::new();

        for (id, fs) in &scene.fractures {
            let geom = build_geometry(fs, &load_asset)?;
            let n = geom.data.pieces.len();
            let l = geom.data.links.len();
            let mut snap = FractureEntitySnapshot {
                broken: vec![false; l],
                accum_impulse: vec![0.0; l],
                piece_positions: geom
                    .init_centroids_world
                    .iter()
                    .map(|p| p.to_array())
                    .collect(),
                piece_rotations: vec![[0.0, 0.0, 0.0, 1.0]; n],
                piece_linvels: vec![[0.0; 3]; n],
                piece_angvels: vec![[0.0; 3]; n],
                clusters: BTreeMap::new(),
            };
            let all_edges: Vec<(u32, u32)> =
                geom.data.links.iter().map(|lk| (lk.a, lk.b)).collect();
            let comps = connected_components(n, &all_edges);
            for comp in comps {
                let is_static = comp.iter().any(|&pi| geom.anchored[pi]);
                let (body_id, com, body) = build_cluster_body(id, &geom, &snap, &comp, is_static);
                world.add_body(&body).map_err(crate::cache::to_core_error)?;
                snap.clusters
                    .insert(body_id.clone(), (is_static, com.to_array(), comp.clone()));
                body_to_entity.insert(body_id, (id.clone(), comp));
            }
            geoms.insert(id.clone(), geom);
            states.insert(id.clone(), snap);
        }

        Ok(Self {
            geoms,
            states,
            timed_events: BTreeMap::new(),
            body_to_entity,
        })
    }

    /// Restores geometry from `scene` and state from a saved [`FractureBakeCheckpoint`].
    pub fn restore(
        scene: &Scene,
        load_asset: impl Fn(&str) -> Result<Vec<u8>>,
        cp: FractureBakeCheckpoint,
    ) -> Result<Self> {
        let corrupt = |msg: &str| Error::new(Code::SimCacheCorrupt, "/checkpoint", msg);
        if cp.entities.len() != scene.fractures.len() {
            return Err(corrupt(
                "fracture checkpoint entity count does not match scene",
            ));
        }
        let mut geoms = BTreeMap::new();
        let mut body_to_entity = BTreeMap::new();
        for (id, fs) in &scene.fractures {
            let geom = build_geometry(fs, &load_asset)?;
            let st = cp
                .entities
                .get(id)
                .ok_or_else(|| corrupt("fracture checkpoint is missing entity state"))?;
            let n_pieces = geom.data.pieces.len();
            let n_links = geom.data.links.len();
            if st.broken.len() != n_links
                || st.accum_impulse.len() != n_links
                || st.piece_positions.len() != n_pieces
                || st.piece_rotations.len() != n_pieces
                || st.piece_linvels.len() != n_pieces
                || st.piece_angvels.len() != n_pieces
            {
                return Err(corrupt("fracture checkpoint state array length mismatch"));
            }
            if !st.accum_impulse.iter().all(|v| v.is_finite())
                || !st
                    .piece_positions
                    .iter()
                    .all(|v| v.iter().all(|c| c.is_finite()))
                || !st
                    .piece_rotations
                    .iter()
                    .all(|v| v.iter().all(|c| c.is_finite()))
                || !st
                    .piece_linvels
                    .iter()
                    .all(|v| v.iter().all(|c| c.is_finite()))
                || !st
                    .piece_angvels
                    .iter()
                    .all(|v| v.iter().all(|c| c.is_finite()))
            {
                return Err(corrupt("fracture checkpoint contains non-finite values"));
            }
            for (bid, (_, com, members)) in &st.clusters {
                if !com.iter().all(|c| c.is_finite())
                    || members.is_empty()
                    || members.iter().any(|&mi| mi >= n_pieces)
                {
                    return Err(corrupt(
                        "fracture checkpoint contains invalid cluster entry",
                    ));
                }
                body_to_entity.insert(bid.clone(), (id.clone(), members.clone()));
            }
            geoms.insert(id.clone(), geom);
        }
        let mut timed_events = BTreeMap::new();
        for (ch, list) in cp.timed_events {
            let mut out = Vec::with_capacity(list.len());
            for (position, time) in list {
                if !position.iter().all(|c| c.is_finite()) || !time.is_finite() {
                    return Err(corrupt(
                        "fracture checkpoint contains non-finite timed event",
                    ));
                }
                out.push(ExternalParticleEvent { position, time });
            }
            timed_events.insert(ch, out);
        }
        Ok(Self {
            geoms,
            states: cp.entities,
            timed_events,
            body_to_entity,
        })
    }

    /// Produces a serializable checkpoint combining `world_snapshot` with fracture state.
    pub fn snapshot(&self, world_snapshot: Vec<u8>) -> FractureBakeCheckpoint {
        let timed_events = self
            .timed_events
            .iter()
            .map(|(ch, list)| {
                (
                    ch.clone(),
                    list.iter().map(|e| (e.position, e.time)).collect(),
                )
            })
            .collect();
        FractureBakeCheckpoint {
            world_snapshot,
            entities: self.states.clone(),
            timed_events,
        }
    }

    /// Applies scheduled impulses for `frame`, breaks links exceeding strength, rebuilds
    /// split clusters in `world`, and returns recorded break events.
    pub fn pre_step(
        &mut self,
        frame: u32,
        fps: f64,
        world: &mut World,
    ) -> Result<Vec<SimEventSample>> {
        let mut out_events = Vec::new();
        let entity_ids: Vec<String> = self.geoms.keys().cloned().collect();

        for ent_id in entity_ids {
            let Some(geom) = self.geoms.get(&ent_id) else {
                continue;
            };
            let impulses: Vec<FractureImpulse> = geom
                .set
                .impulses
                .iter()
                .filter(|imp| imp.frame == frame)
                .cloned()
                .collect();
            if impulses.is_empty() {
                continue;
            }

            let Some(state) = self.states.get_mut(&ent_id) else {
                continue;
            };
            let mut newly_broken: Vec<usize> = Vec::new();
            let mut piece_impulses: BTreeMap<usize, DVec3> = BTreeMap::new();

            for imp in &impulses {
                let p = DVec3::from_array(imp.point);
                let strength = geom.set.damage.strength;
                for (li, link) in geom.data.links.iter().enumerate() {
                    if state.broken[li] {
                        continue;
                    }
                    // Current world position of link centroid.
                    let ca = DVec3::from_array(state.piece_positions[link.a as usize]);
                    let cb = DVec3::from_array(state.piece_positions[link.b as usize]);
                    let link_pos = 0.5 * (ca + cb);
                    let d = p
                        .distance(link_pos)
                        .min(p.distance(geom.link_centroids_world[li]));
                    if d < imp.radius {
                        let falloff = (1.0 - d / imp.radius).max(0.0);
                        let delta_j = imp.impulse * falloff;
                        state.accum_impulse[li] += delta_j;
                        if state.accum_impulse[li] > strength {
                            state.broken[li] = true;
                            newly_broken.push(li);
                        }
                    }
                }
                // Record outward launch impulse per piece within blast zone (for detached clusters).
                let blast_r = imp.radius * 2.5;
                for pi in 0..geom.data.pieces.len() {
                    let pc = DVec3::from_array(state.piece_positions[pi]);
                    let d = p.distance(pc);
                    if d < blast_r {
                        let falloff = (1.0 - d / blast_r).max(0.0);
                        let dir = if let Some(dvec) = imp.direction {
                            let v = DVec3::from_array(dvec).normalize_or_zero();
                            if v.length_squared() > 0.0 {
                                v
                            } else {
                                DVec3::Y
                            }
                        } else {
                            let v = pc - p;
                            let radial = if v.length_squared() > 1e-8 {
                                v.normalize()
                            } else {
                                DVec3::Y
                            };
                            // Add an outward component along Y (normal to thin walls) so pieces
                            // clear adjacent static faces instead of wedging in-plane.
                            let sign_y = if pi % 2 == 0 { 1.0 } else { -1.0 };
                            (radial * 0.5 + DVec3::new(0.0, sign_y * 0.866, 0.0)).normalize()
                        };
                        let entry = piece_impulses.entry(pi).or_insert(DVec3::ZERO);
                        *entry += dir * (imp.impulse * falloff * 0.14);
                    }
                }
            }

            if !newly_broken.is_empty() {
                // Bounded brittle crack propagation: redistribute excess impulse from broken links
                // to adjacent intact links so high-energy impacts propagate naturally.
                propagate_breaks(geom, state, &mut newly_broken, 8);
                record_break_events(
                    &ent_id,
                    geom,
                    state,
                    &newly_broken,
                    frame,
                    fps,
                    &mut self.timed_events,
                    &mut out_events,
                );
                rebuild_clusters(
                    &ent_id,
                    geom,
                    state,
                    world,
                    &mut self.body_to_entity,
                    &piece_impulses,
                )?;
            }
        }

        Ok(out_events)
    }

    /// Reads post-step body transforms from `world` into piece poses and accumulates
    /// rigid-body contact impulses against intact fracture links.
    pub fn post_step(
        &mut self,
        frame: u32,
        fps: f64,
        world: &mut World,
    ) -> Result<Vec<SimEventSample>> {
        let mut out_events = Vec::new();
        // 1. Sync piece world transforms from active cluster bodies.
        let entity_ids: Vec<String> = self.geoms.keys().cloned().collect();
        for ent_id in &entity_ids {
            let Some(geom) = self.geoms.get(ent_id) else {
                continue;
            };
            let Some(state) = self.states.get_mut(ent_id) else {
                continue;
            };
            for (body_id, &(is_static, com_arr, ref members)) in &state.clusters {
                if is_static {
                    continue;
                }
                let Ok(bs) = world.state(body_id) else {
                    continue;
                };
                let body_pos = DVec3::from_array(bs.position);
                let body_rot = DQuat::from_xyzw(
                    bs.rotation[0],
                    bs.rotation[1],
                    bs.rotation[2],
                    bs.rotation[3],
                )
                .normalize();
                let linvel = DVec3::from_array(bs.linear_velocity);
                let angvel = DVec3::from_array(bs.angular_velocity);
                let com = DVec3::from_array(com_arr);
                for &pi in members {
                    let offset = geom.init_centroids_world[pi] - com;
                    let r_world = body_rot * offset;
                    let p_world = body_pos + r_world;
                    let v_world = linvel + angvel.cross(r_world);
                    state.piece_positions[pi] = p_world.to_array();
                    state.piece_rotations[pi] = [body_rot.x, body_rot.y, body_rot.z, body_rot.w];
                    state.piece_linvels[pi] = v_world.to_array();
                    state.piece_angvels[pi] = angvel.to_array();
                }
            }
        }

        // 2. Accumulate rigid-body contact impulses against intact links.
        let impulses = world.contact_impulses();
        let mut pending_breaks: BTreeMap<String, (Vec<usize>, BTreeMap<usize, DVec3>)> =
            BTreeMap::new();
        for ci in impulses {
            let hit_a = self.body_to_entity.get(&ci.a).cloned();
            let hit_b = self.body_to_entity.get(&ci.b).cloned();
            let pt = DVec3::from_array(ci.point);
            let nrm = DVec3::from_array(ci.normal);

            for (maybe_hit, impulse_dir) in [(hit_a, -nrm), (hit_b, nrm)] {
                let Some((ent_id, members)) = maybe_hit else {
                    continue;
                };
                // Skip self-contacts inside the same fractured entity unless dynamic rubble slams hard.
                let other_is_same = match (
                    self.body_to_entity.get(&ci.a),
                    self.body_to_entity.get(&ci.b),
                ) {
                    (Some((ea, _)), Some((eb, _))) => ea == eb,
                    _ => false,
                };
                if other_is_same {
                    continue;
                }
                let Some(geom) = self.geoms.get(&ent_id) else {
                    continue;
                };
                let Some(state) = self.states.get_mut(&ent_id) else {
                    continue;
                };
                let Some(&first_member) = members.first() else {
                    continue;
                };
                let strength = geom.set.damage.strength;

                // Find closest member piece to contact point.
                let mut best_pi = first_member;
                let mut best_d2 = f64::INFINITY;
                for &pi in &members {
                    let d2 = DVec3::from_array(state.piece_positions[pi]).distance_squared(pt);
                    if d2 < best_d2 {
                        best_d2 = d2;
                        best_pi = pi;
                    }
                }
                // Accumulate impulse onto intact links touching the hit piece.
                let mut broke_here = Vec::new();
                for &li in &geom.piece_links[best_pi] {
                    if state.broken[li] {
                        continue;
                    }
                    state.accum_impulse[li] += ci.impulse;
                    if state.accum_impulse[li] > strength {
                        state.broken[li] = true;
                        broke_here.push(li);
                    }
                }
                if !broke_here.is_empty() {
                    let entry = pending_breaks
                        .entry(ent_id)
                        .or_insert_with(|| (Vec::new(), BTreeMap::new()));
                    entry.0.extend(broke_here);
                    let pv = entry.1.entry(best_pi).or_insert(DVec3::ZERO);
                    *pv += impulse_dir * (ci.impulse * 0.2);
                }
            }
        }

        for (ent_id, (mut newly_broken, piece_impulses)) in pending_breaks {
            let Some(geom) = self.geoms.get(&ent_id) else {
                continue;
            };
            let Some(state) = self.states.get_mut(&ent_id) else {
                continue;
            };
            newly_broken.sort_unstable();
            newly_broken.dedup();
            propagate_breaks(geom, state, &mut newly_broken, 4);
            record_break_events(
                &ent_id,
                geom,
                state,
                &newly_broken,
                frame,
                fps,
                &mut self.timed_events,
                &mut out_events,
            );
            rebuild_clusters(
                &ent_id,
                geom,
                state,
                world,
                &mut self.body_to_entity,
                &piece_impulses,
            )?;
        }

        Ok(out_events)
    }

    /// Writes per-piece rigid body samples (`{entity}__p{i:04}`) into `rb_map`.
    pub fn write_rigid_body_samples(&self, rb_map: &mut BTreeMap<String, RigidBodySample>) {
        for (ent_id, state) in &self.states {
            for i in 0..state.piece_positions.len() {
                rb_map.insert(
                    piece_body_key(ent_id, i as u32),
                    RigidBodySample {
                        position: state.piece_positions[i],
                        rotation: state.piece_rotations[i],
                        linear_velocity: state.piece_linvels[i],
                        angular_velocity: state.piece_angvels[i],
                        asleep: false,
                    },
                );
            }
        }
    }

    /// Builds combined entity-local `VariableMeshSample`s for every fractured entity so
    /// `render.image --cache <id> --frame <n>` renders the exact fractured pieces.
    pub fn build_variable_meshes(&self) -> BTreeMap<String, VariableMeshSample> {
        let mut out = BTreeMap::new();
        for (ent_id, geom) in &self.geoms {
            let Some(state) = self.states.get(ent_id) else {
                continue;
            };
            let mut positions = Vec::new();
            let mut triangles = Vec::new();
            for (i, piece) in geom.data.pieces.iter().enumerate() {
                let p_pos = DVec3::from_array(state.piece_positions[i]);
                let p_rot = DQuat::from_xyzw(
                    state.piece_rotations[i][0],
                    state.piece_rotations[i][1],
                    state.piece_rotations[i][2],
                    state.piece_rotations[i][3],
                )
                .normalize();
                let init_c = geom.init_centroids_world[i];
                let base_idx = positions.len() as u32;
                for &wv in &geom.init_verts_world[i] {
                    let cur_world = p_pos + p_rot * (wv - init_c);
                    let cur_local = geom.source_world_inv.transform_point3(cur_world);
                    positions.push(cur_local.to_array());
                }
                for face in &piece.faces {
                    if face.vertices.len() < 3 {
                        continue;
                    }
                    let v0 = base_idx + face.vertices[0];
                    for k in 1..face.vertices.len() - 1 {
                        triangles.push([
                            v0,
                            base_idx + face.vertices[k],
                            base_idx + face.vertices[k + 1],
                        ]);
                    }
                }
            }
            out.insert(
                ent_id.clone(),
                VariableMeshSample {
                    positions,
                    triangles,
                },
            );
        }
        out
    }
}

fn build_geometry(
    fs: &FractureSet,
    load_asset: &impl Fn(&str) -> Result<Vec<u8>>,
) -> Result<EntityGeometry> {
    let raw = load_asset(&fs.data_asset)?;
    let data = decode_fracture_data(&raw, "/fracture/data_asset")?;
    let source_world = rows_to_mat(&fs.source_world);
    let source_world_inv = source_world.inverse();
    let anchored = compute_anchored_mask(&data, &source_world, &fs.damage.anchors);
    let init_centroids_world: Vec<DVec3> = data
        .pieces
        .iter()
        .map(|p| source_world.transform_point3(DVec3::from_array(p.centroid)))
        .collect();
    let init_verts_world: Vec<Vec<DVec3>> = data
        .pieces
        .iter()
        .map(|p| {
            p.positions
                .iter()
                .map(|v| source_world.transform_point3(DVec3::from_array(*v)))
                .collect()
        })
        .collect();
    let piece_masses: Vec<f64> = data
        .pieces
        .iter()
        .map(|p| (p.volume * DEFAULT_FRACTURE_DENSITY).max(0.05))
        .collect();
    let link_centroids_world: Vec<DVec3> = data
        .links
        .iter()
        .map(|l| source_world.transform_point3(DVec3::from_array(l.centroid)))
        .collect();
    let mut piece_links = vec![Vec::new(); data.pieces.len()];
    for (li, l) in data.links.iter().enumerate() {
        piece_links[l.a as usize].push(li);
        piece_links[l.b as usize].push(li);
    }
    Ok(EntityGeometry {
        set: fs.clone(),
        data,
        source_world_inv,
        anchored,
        init_centroids_world,
        init_verts_world,
        piece_masses,
        link_centroids_world,
        piece_links,
    })
}

fn build_cluster_body(
    ent_id: &str,
    geom: &EntityGeometry,
    snap: &FractureEntitySnapshot,
    members: &[usize],
    is_static: bool,
) -> (String, DVec3, Body) {
    let min_id = members[0];
    let body_id = if is_static {
        format!("__frac_{ent_id}_s_{min_id}")
    } else {
        format!("__frac_{ent_id}_d_{min_id}")
    };

    // Mass-weighted center of mass in initial world coordinates (reference frame of the cluster).
    let mut mass_sum = 0.0_f64;
    let mut com_init = DVec3::ZERO;
    let mut linvel_sum = DVec3::ZERO;
    let mut pos_sum = DVec3::ZERO;
    for &pi in members {
        let m = geom.piece_masses[pi];
        mass_sum += m;
        com_init += geom.init_centroids_world[pi] * m;
        pos_sum += DVec3::from_array(snap.piece_positions[pi]) * m;
        linvel_sum += DVec3::from_array(snap.piece_linvels[pi]) * m;
    }
    let com_init = com_init / mass_sum;
    let cur_pos = if is_static {
        com_init
    } else {
        pos_sum / mass_sum
    };
    let cur_rot = if is_static {
        [0.0, 0.0, 0.0, 1.0]
    } else {
        snap.piece_rotations[min_id]
    };

    let mut body = Body::new(
        body_id.clone(),
        if is_static {
            BodyKind::Static
        } else {
            BodyKind::Dynamic
        },
    );
    body.position = cur_pos.to_array();
    body.rotation = cur_rot;
    if !is_static {
        body.linear_velocity = (linvel_sum / mass_sum).to_array();
        body.mass = Some(mass_sum);
        body.can_sleep = true;
    }

    // Add one collider per piece (respecting MAX_COLLIDERS = 64 by falling back to compound AABB
    // boxes when a single cluster holds more than 64 pieces).
    if members.len() <= crate::MAX_COLLIDERS {
        for &pi in members {
            // Shrink dynamic piece hulls slightly toward their centroid to avoid exact-face
            // jamming against neighboring intact static clusters on the break frame.
            let shrink = if is_static { 1.0 } else { 0.96 };
            let pc = geom.init_centroids_world[pi];
            let local_pts: Vec<[f64; 3]> = geom.init_verts_world[pi]
                .iter()
                .map(|v| (pc + (*v - pc) * shrink - com_init).to_array())
                .collect();
            let shape = if local_pts.len() >= 4 {
                Shape::ConvexHull { points: local_pts }
            } else {
                Shape::Box {
                    half_extents: [0.05, 0.05, 0.05],
                }
            };
            let mut col = Collider::new(shape);
            col.density = DEFAULT_FRACTURE_DENSITY;
            col.friction = 0.25;
            col.restitution = 0.1;
            body.colliders.push(col);
        }
    } else {
        // Large intact cluster (>64 pieces): single tight bounding box collider.
        let mut lo = DVec3::splat(f64::INFINITY);
        let mut hi = DVec3::splat(f64::NEG_INFINITY);
        for &pi in members {
            for &v in &geom.init_verts_world[pi] {
                let rel = v - com_init;
                lo = lo.min(rel);
                hi = hi.max(rel);
            }
        }
        let center = 0.5 * (lo + hi);
        let half = (0.5 * (hi - lo)).max(DVec3::splat(0.01));
        let mut col = Collider::new(Shape::Box {
            half_extents: half.to_array(),
        });
        col.position = center.to_array();
        col.density = DEFAULT_FRACTURE_DENSITY;
        col.friction = 0.6;
        col.restitution = 0.1;
        body.colliders.push(col);
    }

    (body_id, com_init, body)
}

fn propagate_breaks(
    geom: &EntityGeometry,
    state: &mut FractureEntitySnapshot,
    newly_broken: &mut Vec<usize>,
    max_rounds: usize,
) {
    let strength = geom.set.damage.strength;
    let mut frontier = newly_broken.clone();
    for _ in 0..max_rounds {
        if frontier.is_empty() {
            break;
        }
        let mut next_frontier = Vec::new();
        let mut redist: BTreeMap<usize, f64> = BTreeMap::new();
        for &li in &frontier {
            let excess = (state.accum_impulse[li] - strength).max(0.0);
            if excess <= 0.0 {
                continue;
            }
            let link = &geom.data.links[li];
            let mut adj: Vec<usize> = Vec::new();
            for &pi in &[link.a as usize, link.b as usize] {
                for &ni in &geom.piece_links[pi] {
                    if !state.broken[ni] && ni != li {
                        adj.push(ni);
                    }
                }
            }
            adj.sort_unstable();
            adj.dedup();
            if adj.is_empty() {
                continue;
            }
            let share = (excess * 0.9) / 2.0;
            for ni in adj {
                *redist.entry(ni).or_insert(0.0) += share;
            }
        }
        for (ni, added) in redist {
            if state.broken[ni] {
                continue;
            }
            state.accum_impulse[ni] += added;
            if state.accum_impulse[ni] > strength {
                state.broken[ni] = true;
                newly_broken.push(ni);
                next_frontier.push(ni);
            }
        }
        frontier = next_frontier;
    }
    newly_broken.sort_unstable();
    newly_broken.dedup();
}

#[allow(clippy::too_many_arguments)]
fn record_break_events(
    ent_id: &str,
    geom: &EntityGeometry,
    state: &FractureEntitySnapshot,
    broken_links: &[usize],
    frame: u32,
    fps: f64,
    timed_events: &mut BTreeMap<String, Vec<ExternalParticleEvent>>,
    out_events: &mut Vec<SimEventSample>,
) {
    let time = (frame as f64) / fps;
    let channel = geom.set.damage.emit_events.as_deref();
    for &li in broken_links {
        let link = &geom.data.links[li];
        let ca = DVec3::from_array(state.piece_positions[link.a as usize]);
        let cb = DVec3::from_array(state.piece_positions[link.b as usize]);
        let pos = (0.5 * (ca + cb)).to_array();
        let detail = json!({
            "frame": frame,
            "channel": channel,
            "position": pos,
            "impulse": state.accum_impulse[li],
            "area": link.area,
        })
        .to_string();
        out_events.push(SimEventSample {
            kind: "fracture_break".into(),
            a: ent_id.to_owned(),
            b: format!("{}:{}", link.a, link.b),
            detail,
        });
        if let Some(ch) = channel {
            timed_events
                .entry(ch.to_owned())
                .or_default()
                .push(ExternalParticleEvent {
                    position: pos,
                    time,
                });
        }
    }
}

fn rebuild_clusters(
    ent_id: &str,
    geom: &EntityGeometry,
    state: &mut FractureEntitySnapshot,
    world: &mut World,
    body_to_entity: &mut BTreeMap<String, (String, Vec<usize>)>,
    piece_impulses: &BTreeMap<usize, DVec3>,
) -> Result<()> {
    // Remove previous cluster bodies for this entity.
    let old_ids: Vec<String> = state.clusters.keys().cloned().collect();
    for bid in old_ids {
        let _ = world.remove_body(&bid);
        body_to_entity.remove(&bid);
    }
    state.clusters.clear();

    let intact: Vec<(u32, u32)> = geom
        .data
        .links
        .iter()
        .enumerate()
        .filter(|(li, _)| !state.broken[*li])
        .map(|(_, l)| (l.a, l.b))
        .collect();
    let comps = connected_components(geom.data.pieces.len(), &intact);

    for comp in comps {
        let is_static = comp.iter().any(|&pi| geom.anchored[pi]);
        let (body_id, com, body) = build_cluster_body(ent_id, geom, state, &comp, is_static);
        world.add_body(&body).map_err(crate::cache::to_core_error)?;
        if !is_static {
            let mut total_imp = DVec3::ZERO;
            for &pi in &comp {
                if let Some(imp) = piece_impulses.get(&pi) {
                    total_imp += *imp;
                }
            }
            if total_imp.length_squared() > 1e-12 {
                world
                    .apply_impulse(&body_id, total_imp.to_array(), None)
                    .map_err(crate::cache::to_core_error)?;
            }
        }
        state
            .clusters
            .insert(body_id.clone(), (is_static, com.to_array(), comp.clone()));
        body_to_entity.insert(body_id, (ent_id.to_owned(), comp));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use formora_core::fracture::{
        FractureDamage, FractureFaceData, FractureLink, FracturePieceData, encode_fracture_data,
    };

    fn sample_scene_and_asset() -> (Scene, Vec<u8>) {
        let piece = |id: u32, x0: f64| FracturePieceData {
            id,
            positions: vec![
                [x0, 0.0, 0.0],
                [x0 + 1.0, 0.0, 0.0],
                [x0, 1.0, 0.0],
                [x0, 0.0, 1.0],
            ],
            faces: vec![
                FractureFaceData {
                    vertices: vec![0, 2, 1],
                    is_inner: false,
                },
                FractureFaceData {
                    vertices: vec![0, 1, 3],
                    is_inner: false,
                },
                FractureFaceData {
                    vertices: vec![1, 2, 3],
                    is_inner: false,
                },
                FractureFaceData {
                    vertices: vec![2, 0, 3],
                    is_inner: false,
                },
            ],
            centroid: [x0 + 0.25, 0.25, 0.25],
            volume: 1.0 / 6.0,
            euler: 2,
            closed_manifold: true,
        };
        let data = FractureData {
            pieces: vec![piece(0, 0.0), piece(1, 1.0)],
            links: vec![FractureLink {
                a: 0,
                b: 1,
                area: 0.5,
                centroid: [1.0, 0.25, 0.25],
                normal: [1.0, 0.0, 0.0],
            }],
        };
        let encoded = encode_fracture_data(&data).unwrap();
        let mut scene = Scene::default();
        scene.fractures.insert(
            "wall".into(),
            FractureSet {
                entity: "wall".into(),
                source_mesh: "wall".into(),
                source_world: mat_to_rows(DMat4::IDENTITY),
                pieces: 2,
                distribution: FractureDistribution::Uniform,
                seed: 1,
                inner_material: None,
                data_asset: "0".repeat(64),
                data_hash: "0".repeat(64),
                total_volume: 1.0 / 3.0,
                source_volume: 1.0 / 3.0,
                link_count: 1,
                damage: FractureDamage::default(),
                impulses: Vec::new(),
            },
        );
        (scene, encoded)
    }

    #[test]
    fn regression_ffck_checksum_and_restore_validation() {
        let (scene, asset_bytes) = sample_scene_and_asset();
        let mut clusters = BTreeMap::new();
        clusters.insert(
            "__frac_wall_s_0".into(),
            (true, [0.5, 0.25, 0.25], vec![0, 1]),
        );
        let mut entities = BTreeMap::new();
        entities.insert(
            "wall".into(),
            FractureEntitySnapshot {
                broken: vec![false],
                accum_impulse: vec![0.0],
                piece_positions: vec![[0.25, 0.25, 0.25], [1.25, 0.25, 0.25]],
                piece_rotations: vec![[0.0, 0.0, 0.0, 1.0]; 2],
                piece_linvels: vec![[0.0; 3]; 2],
                piece_angvels: vec![[0.0; 3]; 2],
                clusters,
            },
        );
        let cp = FractureBakeCheckpoint {
            world_snapshot: Vec::new(),
            entities: entities.clone(),
            timed_events: BTreeMap::new(),
        };
        let encoded = encode_checkpoint(&cp).unwrap();
        assert!(
            encoded.len() >= 48,
            "FFCK header must include length and SHA-256"
        );

        // Flip a payload byte -> must fail with SimCacheCorrupt.
        let mut flipped = encoded.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0xff;
        assert_eq!(
            decode_checkpoint(&flipped).unwrap_err().code,
            Code::SimCacheCorrupt
        );

        // Truncated header -> SimCacheCorrupt.
        assert_eq!(
            decode_checkpoint(&encoded[..20]).unwrap_err().code,
            Code::SimCacheCorrupt
        );

        // Valid roundtrip passes restore.
        let decoded = decode_checkpoint(&encoded).unwrap();
        assert!(FractureRuntime::restore(&scene, |_| Ok(asset_bytes.clone()), decoded).is_ok());

        // Missing entity snapshot -> SimCacheCorrupt.
        let missing = FractureBakeCheckpoint {
            world_snapshot: Vec::new(),
            entities: BTreeMap::new(),
            timed_events: BTreeMap::new(),
        };
        assert_eq!(
            FractureRuntime::restore(&scene, |_| Ok(asset_bytes.clone()), missing)
                .err()
                .map(|e| e.code),
            Some(Code::SimCacheCorrupt)
        );

        // Mismatched broken length -> SimCacheCorrupt.
        let mut bad_links = entities.clone();
        bad_links.get_mut("wall").unwrap().broken.clear();
        assert_eq!(
            FractureRuntime::restore(
                &scene,
                |_| Ok(asset_bytes.clone()),
                FractureBakeCheckpoint {
                    world_snapshot: Vec::new(),
                    entities: bad_links,
                    timed_events: BTreeMap::new(),
                }
            )
            .err()
            .map(|e| e.code),
            Some(Code::SimCacheCorrupt)
        );

        // Empty cluster members -> SimCacheCorrupt.
        let mut empty_cluster = entities.clone();
        empty_cluster
            .get_mut("wall")
            .unwrap()
            .clusters
            .insert("__frac_wall_d_0".into(), (false, [0.0; 3], Vec::new()));
        assert_eq!(
            FractureRuntime::restore(
                &scene,
                |_| Ok(asset_bytes.clone()),
                FractureBakeCheckpoint {
                    world_snapshot: Vec::new(),
                    entities: empty_cluster,
                    timed_events: BTreeMap::new(),
                }
            )
            .err()
            .map(|e| e.code),
            Some(Code::SimCacheCorrupt)
        );

        // Out-of-bounds member index -> SimCacheCorrupt.
        let mut oob_cluster = entities.clone();
        oob_cluster
            .get_mut("wall")
            .unwrap()
            .clusters
            .insert("__frac_wall_d_0".into(), (false, [0.0; 3], vec![99]));
        assert_eq!(
            FractureRuntime::restore(
                &scene,
                |_| Ok(asset_bytes.clone()),
                FractureBakeCheckpoint {
                    world_snapshot: Vec::new(),
                    entities: oob_cluster,
                    timed_events: BTreeMap::new(),
                }
            )
            .err()
            .map(|e| e.code),
            Some(Code::SimCacheCorrupt)
        );

        // Non-finite piece position -> SimCacheCorrupt.
        let mut nan_pos = entities;
        nan_pos.get_mut("wall").unwrap().piece_positions[0][0] = f64::NAN;
        assert_eq!(
            FractureRuntime::restore(
                &scene,
                |_| Ok(asset_bytes.clone()),
                FractureBakeCheckpoint {
                    world_snapshot: Vec::new(),
                    entities: nan_pos,
                    timed_events: BTreeMap::new(),
                }
            )
            .err()
            .map(|e| e.code),
            Some(Code::SimCacheCorrupt)
        );
    }
}
