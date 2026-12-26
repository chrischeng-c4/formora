//! Rigid-body simulation baking with atomic per-frame checkpoint writes and exact resume.
use crate::gas::{GasSolver, extract_obstacles};
use crate::liquid::LiquidSolver;
use crate::operations::build_world_desc;
use crate::{EventKind, Settings, World};
use formora_core::error::{Code, Error};
use formora_core::gas::{GasFrameStats, MAX_GAS_THREADS};
use formora_core::liquid::LiquidFrameStats;
use formora_core::operation::{EditContext, Result, Warning};
use formora_core::physics::{DEFAULT_FPS, DEFAULT_GRAVITY, MAX_SIMULATE_FRAMES};
use formora_core::sim_cache::{
    ChannelData, ChannelKind, DEFAULT_MAX_BYTES, MANIFEST_VERSION, RigidBodySample,
    SimCacheManifest, SimEventSample, check_cache_id, encode_channel, gas_input_hash,
    liquid_input_hash, map_corrupt, parse_cache_asset_id, physics_input_hash,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SOLVER_VERSION: &str = "formora-physics/1";

fn default_cache() -> String {
    "main".into()
}
fn default_start() -> u32 {
    1
}
fn default_fps() -> f64 {
    DEFAULT_FPS
}
fn default_substeps() -> u32 {
    1
}
fn default_gravity() -> [f64; 3] {
    DEFAULT_GRAVITY
}
fn default_max_bytes() -> u64 {
    DEFAULT_MAX_BYTES
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SimBake {
    /// Cache identifier (default `"main"`).
    #[serde(default = "default_cache")]
    pub cache: String,
    /// First frame to bake (1-indexed, default `1`).
    #[serde(default = "default_start")]
    pub start: u32,
    /// Last frame to bake (inclusive, up to 100,000).
    pub end: u32,
    /// Explicit simulation seed.
    #[serde(default)]
    pub seed: u64,
    /// Simulation frame rate in Hz (default `60.0`).
    #[serde(default = "default_fps")]
    pub fps: f64,
    /// Solver substeps per frame (1 to 32, default `1`).
    #[serde(default = "default_substeps")]
    pub substeps: u32,
    /// Gravity vector in m/s² (default `[0, 0, -9.81]`).
    #[serde(default = "default_gravity")]
    pub gravity: [f64; 3],
    /// Maximum cache size in bytes (default 4 GiB).
    #[serde(default = "default_max_bytes")]
    pub max_bytes: u64,
    /// Replace any existing cache and start from frame 1.
    #[serde(default)]
    pub overwrite: bool,
    /// Optional gas or liquid domain IDs to bake.
    #[serde(default)]
    pub ids: Option<Vec<String>>,
    /// Worker threads for deterministic gas/liquid simulation (1 to 64, default `1`).
    /// Excluded from `input_hash` so `1` vs `8` thread caches compare identically.
    #[serde(default)]
    pub threads: Option<u32>,
}

#[derive(Serialize, JsonSchema)]
pub struct SimBakeOutput {
    pub cache: String,
    pub start_frame: u32,
    pub end_frame: u32,
    pub resumed_from: Option<u32>,
    pub frames_baked: u32,
    pub total_bytes: u64,
    pub seed: u64,
    pub input_hash: String,
    pub solver_version: String,
}

pub fn run(cx: &mut EditContext, input: SimBake) -> Result<SimBakeOutput> {
    check_cache_id(&input.cache, "/cache")?;
    if input.start == 0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/start",
            "start frame must be at least 1",
        ));
    }
    if input.end < input.start {
        return Err(Error::new(
            Code::InputInvalid,
            "/end",
            format!(
                "end frame {} is before start frame {}",
                input.end, input.start
            ),
        ));
    }
    if u64::from(input.end) > MAX_SIMULATE_FRAMES {
        return Err(Error::new(
            Code::PhysicsLimitExceeded,
            "/end",
            format!("end frame exceeds limit of {MAX_SIMULATE_FRAMES}"),
        ));
    }
    if !input.fps.is_finite() || input.fps <= 0.0 || input.fps > 1000.0 {
        return Err(Error::new(
            Code::PhysicsInvalidValue,
            "/fps",
            "fps must be finite and in (0, 1000]",
        ));
    }
    let step_seconds = 1.0 / input.fps;
    if !(0.001..=1.0).contains(&step_seconds) {
        return Err(Error::new(
            Code::PhysicsInvalidValue,
            "/fps",
            "step duration (1 / fps) must be in 0.001..=1.0 seconds",
        ));
    }
    if !(1..=32).contains(&input.substeps) {
        return Err(Error::new(
            Code::PhysicsInvalidValue,
            "/substeps",
            "substeps must be in 1..=32",
        ));
    }
    if !input.gravity.iter().all(|v| v.is_finite()) {
        return Err(Error::new(
            Code::PhysicsInvalidValue,
            "/gravity",
            "gravity components must be finite",
        ));
    }

    if let Some(threads) = input.threads {
        if threads == 0 || threads > MAX_GAS_THREADS {
            return Err(Error::new(
                Code::InputInvalid,
                "/threads",
                format!("threads must be in 1..={MAX_GAS_THREADS}"),
            ));
        }
    }

    if let Some(ids) = input.ids.as_ref().filter(|v| !v.is_empty()) {
        let mut sorted_ids = ids.clone();
        sorted_ids.sort();
        sorted_ids.dedup();
        let all_gas = sorted_ids
            .iter()
            .all(|id| cx.scene().gas_domains.contains_key(id));
        if all_gas {
            return run_gas(cx, input, sorted_ids);
        }
        let all_liquid = sorted_ids
            .iter()
            .all(|id| cx.scene().liquid_domains.contains_key(id));
        if all_liquid {
            return run_liquid(cx, input, sorted_ids);
        }
        let any_gas = sorted_ids
            .iter()
            .any(|id| cx.scene().gas_domains.contains_key(id));
        let any_liquid = sorted_ids
            .iter()
            .any(|id| cx.scene().liquid_domains.contains_key(id));
        if any_gas || any_liquid {
            return Err(Error::new(
                Code::InputInvalid,
                "/ids",
                "ids cannot mix gas, liquid, or unknown domain IDs",
            ));
        }
    }

    let input_hash = physics_input_hash(
        cx.scene(),
        input.fps,
        input.substeps,
        input.gravity,
        input.seed,
        SOLVER_VERSION,
    )?;

    // Check for resumable checkpoint.
    let existing = (!input.overwrite)
        .then(|| cx.scene().sim_caches.get(&input.cache).cloned())
        .flatten();

    let mut resumed_from: Option<u32> = None;
    let mut world_opt: Option<World> = None;
    let mut manifest = if let Some(prev) = existing {
        if prev.input_hash == input_hash && prev.solver_version == SOLVER_VERSION {
            if let Some((&cp_frame, cp_id_str)) = prev.checkpoints.last_key_value() {
                if cp_frame < input.end
                    && (cp_frame + 1 == input.start || prev.frames.contains_key(&input.start))
                {
                    let cp_id = parse_cache_asset_id(cp_id_str, "/checkpoint")?;
                    match cx.asset(&cp_id).map_err(|e| map_corrupt("/checkpoint", e)) {
                        Ok(bytes) => match World::restore(&bytes) {
                            Ok(restored) => {
                                resumed_from = Some(cp_frame);
                                world_opt = Some(restored);
                                prev
                            }
                            Err(_) => {
                                cx.warn(Warning {
                                    code: Code::SimCacheCorrupt,
                                    path: "/checkpoint".into(),
                                    message: format!("checkpoint at frame {cp_frame} could not be restored; restarting from frame 1"),
                                });
                                fresh_manifest(&input, &input_hash)
                            }
                        },
                        Err(_) => {
                            cx.warn(Warning {
                                code: Code::SimCacheCorrupt,
                                path: "/checkpoint".into(),
                                message: format!("checkpoint asset at frame {cp_frame} is missing or corrupt; restarting from frame 1"),
                            });
                            fresh_manifest(&input, &input_hash)
                        }
                    }
                } else {
                    fresh_manifest(&input, &input_hash)
                }
            } else {
                cx.warn(Warning {
                    code: Code::SimCacheCorrupt,
                    path: "/checkpoint".into(),
                    message: "no solver checkpoint found; restarting from frame 1".into(),
                });
                fresh_manifest(&input, &input_hash)
            }
        } else {
            fresh_manifest(&input, &input_hash)
        }
    } else {
        fresh_manifest(&input, &input_hash)
    };

    let mut world = match world_opt {
        Some(w) => w,
        None => {
            let evaluated = cx.registry().evaluate(cx.scene())?;
            let settings = Settings {
                gravity: input.gravity,
                step_seconds,
                substeps: input.substeps,
                seed: input.seed,
            };
            let desc = build_world_desc(cx.scene(), &evaluated, settings)?;
            World::new(&desc).map_err(super::to_core_error)?
        }
    };

    let first_step_frame = resumed_from.map_or(1, |f| f + 1);
    let mut frames_baked: u32 = 0;

    // Keep track of unique frame asset byte sizes for accurate budget accounting.
    let mut asset_sizes: BTreeMap<String, u64> = BTreeMap::new();
    for frame_map in manifest.frames.values() {
        for id_str in frame_map.values() {
            if !asset_sizes.contains_key(id_str) {
                if let Ok(id) = parse_cache_asset_id(id_str, "/assets") {
                    if let Ok(bytes) = cx.asset(&id) {
                        asset_sizes.insert(id_str.clone(), bytes.len() as u64);
                    }
                }
            }
        }
    }
    let mut frame_bytes_total: u64 = asset_sizes.values().sum();

    for frame in first_step_frame..=input.end {
        let events = world.step().map_err(super::to_core_error)?;
        if frame < input.start && resumed_from.is_none() {
            continue;
        }

        // Build rigid bodies channel.
        let states = world.states();
        let mut rb_map = BTreeMap::new();
        for (id, st) in states {
            rb_map.insert(
                id.to_owned(),
                RigidBodySample {
                    position: st.position,
                    rotation: st.rotation,
                    linear_velocity: st.linear_velocity,
                    angular_velocity: st.angular_velocity,
                    asleep: st.asleep,
                },
            );
        }
        let rb_bytes = encode_channel(&ChannelData::RigidBodies(rb_map))?;

        // Build events channel (only store if non-empty to keep small caches compact).
        let ev_bytes = if events.is_empty() {
            None
        } else {
            let ev_list = events
                .into_iter()
                .map(|e| SimEventSample {
                    kind: match e.kind {
                        EventKind::ContactStarted => "contact_started",
                        EventKind::ContactEnded => "contact_ended",
                        EventKind::SensorEntered => "sensor_entered",
                        EventKind::SensorExited => "sensor_exited",
                    }
                    .into(),
                    a: e.a,
                    b: e.b,
                    detail: String::new(),
                })
                .collect();
            Some(encode_channel(&ChannelData::Events(ev_list))?)
        };

        // Snapshot solver state for exact resume.
        let cp_bytes = world.snapshot().map_err(super::to_core_error)?;

        let added_bytes =
            (rb_bytes.len() as u64).saturating_add(ev_bytes.as_ref().map_or(0, |b| b.len() as u64));
        let candidate_total = frame_bytes_total
            .saturating_add(added_bytes)
            .saturating_add(cp_bytes.len() as u64);

        if candidate_total > input.max_bytes {
            return Err(Error::new(
                Code::SimCacheBudgetExceeded,
                "/max_bytes",
                format!(
                    "baking frame {frame} requires {candidate_total} bytes, exceeding max_bytes ({})",
                    input.max_bytes
                ),
            )
            .hint("increase max_bytes or bake a shorter frame range; completed frames remain saved"));
        }

        // Atomically write frame channels and checkpoint asset.
        let rb_id = cx.write_asset_atomic(rb_bytes.clone())?;
        let rb_id_str = rb_id.to_string();
        if asset_sizes
            .insert(rb_id_str.clone(), rb_bytes.len() as u64)
            .is_none()
        {
            frame_bytes_total = frame_bytes_total.saturating_add(rb_bytes.len() as u64);
        }

        let mut frame_channels = BTreeMap::new();
        frame_channels.insert(ChannelKind::RigidBodies.as_str().into(), rb_id_str);

        if let Some(ev_data) = ev_bytes {
            let ev_id = cx.write_asset_atomic(ev_data.clone())?;
            let ev_id_str = ev_id.to_string();
            if asset_sizes
                .insert(ev_id_str.clone(), ev_data.len() as u64)
                .is_none()
            {
                frame_bytes_total = frame_bytes_total.saturating_add(ev_data.len() as u64);
            }
            frame_channels.insert(ChannelKind::Events.as_str().into(), ev_id_str);
        }

        let cp_id = cx.write_asset_atomic(cp_bytes.clone())?;
        let cp_id_str = cp_id.to_string();

        // Update manifest keeping only the latest checkpoint handle to stay compact.
        manifest.frames.insert(frame, frame_channels);
        manifest.checkpoints.clear();
        manifest.checkpoints.insert(frame, cp_id_str);
        manifest.start_frame = *manifest.frames.keys().next().unwrap_or(&input.start);
        manifest.end_frame = *manifest.frames.keys().last().unwrap_or(&frame);
        manifest.total_bytes = frame_bytes_total.saturating_add(cp_bytes.len() as u64);

        cx.scene_mut()
            .sim_caches
            .insert(input.cache.clone(), manifest.clone());
        cx.flush_scene()?;

        frames_baked += 1;
    }

    Ok(SimBakeOutput {
        cache: input.cache,
        start_frame: manifest.start_frame,
        end_frame: manifest.end_frame,
        resumed_from,
        frames_baked,
        total_bytes: manifest.total_bytes,
        seed: input.seed,
        input_hash,
        solver_version: SOLVER_VERSION.into(),
    })
}

fn fresh_manifest(input: &SimBake, input_hash: &str) -> SimCacheManifest {
    SimCacheManifest {
        version: MANIFEST_VERSION,
        input_hash: input_hash.into(),
        seed: input.seed,
        fps: input.fps,
        substeps: input.substeps,
        solver_version: SOLVER_VERSION.into(),
        gravity: input.gravity,
        start_frame: input.start,
        end_frame: input.end,
        max_bytes: input.max_bytes,
        total_bytes: 0,
        frames: BTreeMap::new(),
        checkpoints: BTreeMap::new(),
        gas_domains: Vec::new(),
        gas_stats: BTreeMap::new(),
        liquid_domains: Vec::new(),
        liquid_stats: BTreeMap::new(),
    }
}

fn run_gas(cx: &mut EditContext, input: SimBake, domain_ids: Vec<String>) -> Result<SimBakeOutput> {
    let step_seconds = 1.0 / input.fps;
    let threads = input.threads.unwrap_or(1) as usize;
    let input_hash = gas_input_hash(
        cx.scene(),
        &domain_ids,
        input.fps,
        input.substeps,
        input.gravity,
        input.seed,
        SOLVER_VERSION,
    )?;

    // Validate all domain dimensions BEFORE allocating any grid memory.
    for id in &domain_ids {
        let domain = &cx.scene().gas_domains[id];
        domain.validate_checked("")?;
    }

    // Extract static/kinematic obstacles from 0.5-01.
    let evaluated = cx.registry().evaluate(cx.scene())?;
    let settings = Settings {
        gravity: input.gravity,
        step_seconds,
        substeps: 1,
        seed: input.seed,
    };
    let desc = build_world_desc(cx.scene(), &evaluated, settings)?;
    let (obstacles, complex_world) = extract_obstacles(&desc)?;

    // Check for resumable FGAS checkpoint bundle (serialized as JSON map of id -> base64? No: use single FSMC? Even simpler: per-domain checkpoint bytes inside a length-prefixed bundle).
    let existing = (!input.overwrite)
        .then(|| cx.scene().sim_caches.get(&input.cache).cloned())
        .flatten();
    let mut resumed_from: Option<u32> = None;
    let mut solvers_opt: Option<Vec<GasSolver>> = None;
    let mut manifest = if let Some(prev) = existing {
        if prev.input_hash == input_hash
            && prev.solver_version == SOLVER_VERSION
            && prev.gas_domains == domain_ids
        {
            if let Some((&cp_frame, cp_id_str)) = prev.checkpoints.last_key_value() {
                if cp_frame < input.end
                    && (cp_frame + 1 == input.start || prev.frames.contains_key(&input.start))
                {
                    let cp_id = parse_cache_asset_id(cp_id_str, "/checkpoint")?;
                    if let Ok(bytes) = cx.asset(&cp_id) {
                        if let Ok(restored) = restore_gas_bundle(cx.scene(), &domain_ids, &bytes) {
                            resumed_from = Some(cp_frame);
                            solvers_opt = Some(restored);
                            prev
                        } else {
                            cx.warn(Warning {
                                code: Code::SimCacheCorrupt,
                                path: "/checkpoint".into(),
                                message: format!("gas checkpoint at frame {cp_frame} could not be restored; restarting from frame 1"),
                            });
                            fresh_gas_manifest(&input, &input_hash, &domain_ids)
                        }
                    } else {
                        fresh_gas_manifest(&input, &input_hash, &domain_ids)
                    }
                } else {
                    fresh_gas_manifest(&input, &input_hash, &domain_ids)
                }
            } else {
                fresh_gas_manifest(&input, &input_hash, &domain_ids)
            }
        } else {
            fresh_gas_manifest(&input, &input_hash, &domain_ids)
        }
    } else {
        fresh_gas_manifest(&input, &input_hash, &domain_ids)
    };

    let mut solvers = match solvers_opt {
        Some(s) => s,
        None => {
            let mut list = Vec::with_capacity(domain_ids.len());
            for id in &domain_ids {
                let domain = cx.scene().gas_domains[id].clone();
                list.push(GasSolver::new(id.clone(), domain)?);
            }
            list
        }
    };

    let first_step_frame = resumed_from.map_or(1, |f| f + 1);
    let mut frames_baked: u32 = 0;

    let mut asset_sizes: BTreeMap<String, u64> = BTreeMap::new();
    for frame_map in manifest.frames.values() {
        for id_str in frame_map.values() {
            if !asset_sizes.contains_key(id_str) {
                if let Ok(id) = parse_cache_asset_id(id_str, "/assets") {
                    if let Ok(bytes) = cx.asset(&id) {
                        asset_sizes.insert(id_str.clone(), bytes.len() as u64);
                    }
                }
            }
        }
    }
    let mut frame_bytes_total: u64 = asset_sizes.values().sum();

    for frame in first_step_frame..=input.end {
        let mut frame_stats: BTreeMap<String, GasFrameStats> = BTreeMap::new();
        for solver in &mut solvers {
            let stats =
                solver.step_frame(step_seconds, &obstacles, complex_world.as_ref(), threads)?;
            frame_stats.insert(solver.id.clone(), stats);
        }
        if frame < input.start && resumed_from.is_none() {
            continue;
        }

        let mut dens_map = BTreeMap::new();
        let mut temp_map = BTreeMap::new();
        let mut flame_map = BTreeMap::new();
        for solver in &solvers {
            dens_map.insert(solver.id.clone(), solver.export_channel("density"));
            temp_map.insert(solver.id.clone(), solver.export_channel("temperature"));
            flame_map.insert(solver.id.clone(), solver.export_channel("flame"));
        }

        let dens_bytes = encode_channel(&ChannelData::Voxels(dens_map))?;
        let temp_bytes = encode_channel(&ChannelData::Voxels(temp_map))?;
        let flame_bytes = encode_channel(&ChannelData::Voxels(flame_map))?;
        let cp_bytes = encode_gas_bundle(&solvers)?;

        let added_bytes = (dens_bytes.len() as u64)
            .saturating_add(temp_bytes.len() as u64)
            .saturating_add(flame_bytes.len() as u64);
        let candidate_total = frame_bytes_total
            .saturating_add(added_bytes)
            .saturating_add(cp_bytes.len() as u64);
        if candidate_total > input.max_bytes {
            return Err(Error::new(
                Code::SimCacheBudgetExceeded,
                "/max_bytes",
                format!(
                    "baking frame {frame} requires {candidate_total} bytes, exceeding max_bytes ({})",
                    input.max_bytes
                ),
            )
            .hint("increase max_bytes or bake a shorter frame range; completed frames remain saved"));
        }

        let mut frame_channels = BTreeMap::new();
        for (ch_name, data) in [
            (ChannelKind::Voxels.as_str(), dens_bytes),
            ("voxels_temperature", temp_bytes),
            ("voxels_flame", flame_bytes),
        ] {
            let asset_id = cx.write_asset_atomic(data.clone())?;
            let id_str = asset_id.to_string();
            if asset_sizes
                .insert(id_str.clone(), data.len() as u64)
                .is_none()
            {
                frame_bytes_total = frame_bytes_total.saturating_add(data.len() as u64);
            }
            frame_channels.insert(ch_name.to_owned(), id_str);
        }

        let cp_id = cx.write_asset_atomic(cp_bytes.clone())?;
        let cp_id_str = cp_id.to_string();

        manifest.frames.insert(frame, frame_channels);
        manifest.gas_stats.insert(frame, frame_stats);
        manifest.checkpoints.clear();
        manifest.checkpoints.insert(frame, cp_id_str);
        manifest.start_frame = *manifest.frames.keys().next().unwrap_or(&input.start);
        manifest.end_frame = *manifest.frames.keys().last().unwrap_or(&frame);
        manifest.total_bytes = frame_bytes_total.saturating_add(cp_bytes.len() as u64);

        cx.scene_mut()
            .sim_caches
            .insert(input.cache.clone(), manifest.clone());
        cx.flush_scene()?;

        frames_baked += 1;
    }

    Ok(SimBakeOutput {
        cache: input.cache,
        start_frame: manifest.start_frame,
        end_frame: manifest.end_frame,
        resumed_from,
        frames_baked,
        total_bytes: manifest.total_bytes,
        seed: input.seed,
        input_hash,
        solver_version: SOLVER_VERSION.into(),
    })
}

fn fresh_gas_manifest(
    input: &SimBake,
    input_hash: &str,
    domain_ids: &[String],
) -> SimCacheManifest {
    let mut m = fresh_manifest(input, input_hash);
    m.gas_domains = domain_ids.to_vec();
    m
}

fn encode_gas_bundle(solvers: &[GasSolver]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(b"FGSB");
    out.extend_from_slice(&(solvers.len() as u32).to_le_bytes());
    for solver in solvers {
        let snap = solver.snapshot()?;
        out.extend_from_slice(&(snap.len() as u64).to_le_bytes());
        out.extend_from_slice(&snap);
    }
    Ok(out)
}

fn restore_gas_bundle(
    scene: &formora_core::scene::Scene,
    domain_ids: &[String],
    bytes: &[u8],
) -> Result<Vec<GasSolver>> {
    let corrupt = |msg: &str| Error::new(Code::SimCacheCorrupt, "/checkpoint", msg);
    if bytes.len() < 8 || &bytes[0..4] != b"FGSB" {
        return Err(corrupt("invalid gas checkpoint bundle magic"));
    }
    let count = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if count != domain_ids.len() {
        return Err(corrupt("gas checkpoint bundle count mismatch"));
    }
    let mut pos = 8usize;
    let mut solvers = Vec::with_capacity(count);
    for id in domain_ids {
        if pos + 8 > bytes.len() {
            return Err(corrupt("truncated gas checkpoint bundle entry"));
        }
        let len = u64::from_le_bytes([
            bytes[pos],
            bytes[pos + 1],
            bytes[pos + 2],
            bytes[pos + 3],
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        if len > bytes.len().saturating_sub(pos) {
            return Err(corrupt("truncated gas checkpoint bundle payload"));
        }
        let domain = scene.gas_domains[id].clone();
        let solver = GasSolver::restore(id.clone(), domain, &bytes[pos..pos + len])?;
        pos += len;
        solvers.push(solver);
    }
    if pos != bytes.len() {
        return Err(corrupt("trailing bytes in gas checkpoint bundle"));
    }
    Ok(solvers)
}

fn run_liquid(
    cx: &mut EditContext,
    input: SimBake,
    domain_ids: Vec<String>,
) -> Result<SimBakeOutput> {
    let step_seconds = 1.0 / input.fps;
    let threads = input.threads.unwrap_or(1) as usize;
    let input_hash = liquid_input_hash(
        cx.scene(),
        &domain_ids,
        input.fps,
        input.substeps,
        input.gravity,
        input.seed,
        SOLVER_VERSION,
    )?;

    // Validate all domain dimensions BEFORE allocating any grid memory.
    for id in &domain_ids {
        let domain = &cx.scene().liquid_domains[id];
        domain.validate_checked("")?;
    }

    // Extract static/kinematic obstacles from 0.5-01.
    let evaluated = cx.registry().evaluate(cx.scene())?;
    let settings = Settings {
        gravity: input.gravity,
        step_seconds,
        substeps: 1,
        seed: input.seed,
    };
    let desc = build_world_desc(cx.scene(), &evaluated, settings)?;
    let (obstacles, complex_world) = extract_obstacles(&desc)?;

    let existing = (!input.overwrite)
        .then(|| cx.scene().sim_caches.get(&input.cache).cloned())
        .flatten();
    let mut resumed_from: Option<u32> = None;
    let mut solvers_opt: Option<Vec<LiquidSolver>> = None;
    let mut manifest = if let Some(prev) = existing {
        if prev.input_hash == input_hash
            && prev.solver_version == SOLVER_VERSION
            && prev.liquid_domains == domain_ids
        {
            if let Some((&cp_frame, cp_id_str)) = prev.checkpoints.last_key_value() {
                if cp_frame < input.end
                    && (cp_frame + 1 == input.start || prev.frames.contains_key(&input.start))
                {
                    let cp_id = parse_cache_asset_id(cp_id_str, "/checkpoint")?;
                    if let Ok(bytes) = cx.asset(&cp_id) {
                        if let Ok(restored) = restore_liquid_bundle(cx.scene(), &domain_ids, &bytes)
                        {
                            resumed_from = Some(cp_frame);
                            solvers_opt = Some(restored);
                            prev
                        } else {
                            cx.warn(Warning {
                                code: Code::SimCacheCorrupt,
                                path: "/checkpoint".into(),
                                message: format!("liquid checkpoint at frame {cp_frame} could not be restored; restarting from frame 1"),
                            });
                            fresh_liquid_manifest(&input, &input_hash, &domain_ids)
                        }
                    } else {
                        fresh_liquid_manifest(&input, &input_hash, &domain_ids)
                    }
                } else {
                    fresh_liquid_manifest(&input, &input_hash, &domain_ids)
                }
            } else {
                fresh_liquid_manifest(&input, &input_hash, &domain_ids)
            }
        } else {
            fresh_liquid_manifest(&input, &input_hash, &domain_ids)
        }
    } else {
        fresh_liquid_manifest(&input, &input_hash, &domain_ids)
    };

    let mut solvers = match solvers_opt {
        Some(s) => s,
        None => {
            let mut list = Vec::with_capacity(domain_ids.len());
            for id in &domain_ids {
                let domain = cx.scene().liquid_domains[id].clone();
                list.push(LiquidSolver::new(id.clone(), domain)?);
            }
            list
        }
    };

    let first_step_frame = resumed_from.map_or(1, |f| f + 1);
    let mut frames_baked: u32 = 0;

    let mut asset_sizes: BTreeMap<String, u64> = BTreeMap::new();
    for frame_map in manifest.frames.values() {
        for id_str in frame_map.values() {
            if !asset_sizes.contains_key(id_str) {
                if let Ok(id) = parse_cache_asset_id(id_str, "/assets") {
                    if let Ok(bytes) = cx.asset(&id) {
                        asset_sizes.insert(id_str.clone(), bytes.len() as u64);
                    }
                }
            }
        }
    }
    let mut frame_bytes_total: u64 = asset_sizes.values().sum();

    for frame in first_step_frame..=input.end {
        let mut frame_stats: BTreeMap<String, LiquidFrameStats> = BTreeMap::new();
        let mut mesh_map = BTreeMap::new();
        let mut points_map = BTreeMap::new();
        for solver in &mut solvers {
            let out = solver.step_frame(
                step_seconds,
                input.gravity,
                &obstacles,
                complex_world.as_ref(),
                threads,
            )?;
            frame_stats.insert(solver.id.clone(), out.stats);
            if frame >= input.start || resumed_from.is_some() {
                mesh_map.insert(solver.id.clone(), out.mesh);
                points_map.insert(solver.id.clone(), out.points);
            }
        }
        if frame < input.start && resumed_from.is_none() {
            continue;
        }

        let mesh_bytes = encode_channel(&ChannelData::VariableMesh(mesh_map))?;
        let pts_bytes = encode_channel(&ChannelData::Points(points_map))?;
        let cp_bytes = encode_liquid_bundle(&solvers)?;

        let added_bytes = (mesh_bytes.len() as u64).saturating_add(pts_bytes.len() as u64);
        let candidate_total = frame_bytes_total
            .saturating_add(added_bytes)
            .saturating_add(cp_bytes.len() as u64);
        if candidate_total > input.max_bytes {
            return Err(Error::new(
                Code::SimCacheBudgetExceeded,
                "/max_bytes",
                format!(
                    "baking frame {frame} requires {candidate_total} bytes, exceeding max_bytes ({})",
                    input.max_bytes
                ),
            )
            .hint("increase max_bytes or bake a shorter frame range; completed frames remain saved"));
        }

        let mut frame_channels = BTreeMap::new();
        for (ch_name, data) in [
            (ChannelKind::VariableMesh.as_str(), mesh_bytes),
            (ChannelKind::Points.as_str(), pts_bytes),
        ] {
            let asset_id = cx.write_asset_atomic(data.clone())?;
            let id_str = asset_id.to_string();
            if asset_sizes
                .insert(id_str.clone(), data.len() as u64)
                .is_none()
            {
                frame_bytes_total = frame_bytes_total.saturating_add(data.len() as u64);
            }
            frame_channels.insert(ch_name.to_owned(), id_str);
        }

        let cp_id = cx.write_asset_atomic(cp_bytes.clone())?;
        let cp_id_str = cp_id.to_string();

        manifest.frames.insert(frame, frame_channels);
        manifest.liquid_stats.insert(frame, frame_stats);
        manifest.checkpoints.clear();
        manifest.checkpoints.insert(frame, cp_id_str);
        manifest.start_frame = *manifest.frames.keys().next().unwrap_or(&input.start);
        manifest.end_frame = *manifest.frames.keys().last().unwrap_or(&frame);
        manifest.total_bytes = frame_bytes_total.saturating_add(cp_bytes.len() as u64);

        cx.scene_mut()
            .sim_caches
            .insert(input.cache.clone(), manifest.clone());
        cx.flush_scene()?;

        frames_baked += 1;
    }

    Ok(SimBakeOutput {
        cache: input.cache,
        start_frame: manifest.start_frame,
        end_frame: manifest.end_frame,
        resumed_from,
        frames_baked,
        total_bytes: manifest.total_bytes,
        seed: input.seed,
        input_hash,
        solver_version: SOLVER_VERSION.into(),
    })
}

fn fresh_liquid_manifest(
    input: &SimBake,
    input_hash: &str,
    domain_ids: &[String],
) -> SimCacheManifest {
    let mut m = fresh_manifest(input, input_hash);
    m.liquid_domains = domain_ids.to_vec();
    m
}

fn encode_liquid_bundle(solvers: &[LiquidSolver]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(b"FLQB");
    out.extend_from_slice(&(solvers.len() as u32).to_le_bytes());
    for solver in solvers {
        let snap = solver.snapshot()?;
        out.extend_from_slice(&(snap.len() as u64).to_le_bytes());
        out.extend_from_slice(&snap);
    }
    Ok(out)
}

fn restore_liquid_bundle(
    scene: &formora_core::scene::Scene,
    domain_ids: &[String],
    bytes: &[u8],
) -> Result<Vec<LiquidSolver>> {
    let corrupt = |msg: &str| Error::new(Code::SimCacheCorrupt, "/checkpoint", msg);
    if bytes.len() < 8 || &bytes[0..4] != b"FLQB" {
        return Err(corrupt("invalid liquid checkpoint bundle magic"));
    }
    let count = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if count != domain_ids.len() {
        return Err(corrupt("liquid checkpoint bundle count mismatch"));
    }
    let mut pos = 8usize;
    let mut solvers = Vec::with_capacity(count);
    for id in domain_ids {
        if pos + 8 > bytes.len() {
            return Err(corrupt("truncated liquid checkpoint bundle entry"));
        }
        let len = u64::from_le_bytes([
            bytes[pos],
            bytes[pos + 1],
            bytes[pos + 2],
            bytes[pos + 3],
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        pos += 8;
        if len > bytes.len().saturating_sub(pos) {
            return Err(corrupt("truncated liquid checkpoint bundle payload"));
        }
        let domain = scene.liquid_domains[id].clone();
        let solver = LiquidSolver::restore(id.clone(), domain, &bytes[pos..pos + len])?;
        pos += len;
        solvers.push(solver);
    }
    if pos != bytes.len() {
        return Err(corrupt("trailing bytes in liquid checkpoint bundle"));
    }
    Ok(solvers)
}
