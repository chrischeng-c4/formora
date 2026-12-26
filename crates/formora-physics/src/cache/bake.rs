//! Simulation baking (rigid bodies, fracture, particles, cloth, soft bodies, gas, and liquids) with atomic per-frame checkpoint writes and exact resume.
use crate::cloth::{
    ClothSolver, ColliderObstacle, decode_combined_checkpoint, encode_combined_checkpoint_v2,
    extract_cloth_mesh,
};
use crate::fracture::{FractureRuntime, decode_checkpoint, encode_checkpoint};
use crate::gas::{GasSolver, extract_obstacles};
use crate::liquid::LiquidSolver;
use crate::operations::build_world_desc;
use crate::particles::sim::ExternalParticleEvent;
use crate::softbody::{SoftBodySolver, extract_softbody_mesh};
use crate::{EventKind, Settings, World};
use formora_core::cloth::{DEFAULT_CLOTH_THREADS, MAX_CLOTH_THREADS};
use formora_core::error::{Code, Error, quoted};
use formora_core::gas::GasFrameStats;
use formora_core::liquid::LiquidFrameStats;
use formora_core::operation::{EditContext, Result, Warning};
use formora_core::physics::{DEFAULT_FPS, DEFAULT_GRAVITY, MAX_SIMULATE_FRAMES};
use formora_core::sim_cache::{
    ChannelData, ChannelKind, DEFAULT_MAX_BYTES, MANIFEST_VERSION, PointCloudSample,
    RigidBodySample, SimCacheManifest, SimEventSample, check_cache_id, encode_channel,
    gas_input_hash, liquid_input_hash, map_corrupt, parse_cache_asset_id, physics_input_hash,
};
use glam::DVec3;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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
fn default_threads() -> u32 {
    DEFAULT_CLOTH_THREADS
}

/// Execution backend for `sim.bake`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SimBackend {
    #[default]
    Cpu,
    Gpu,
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
    /// Rigid-body solver substeps per frame (1 to 32, default `1`). Cloth uses each entity's own `substeps`.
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
    /// Optional subset of entity IDs (particles, fracture, cloth, soft bodies, gas/liquid domains, and/or rigid bodies) to bake.
    #[serde(default)]
    pub ids: Option<Vec<String>>,
    /// Execution backend for particle baking (`cpu` or `gpu`).
    #[serde(default)]
    pub backend: SimBackend,
    /// Deterministic solver thread count (1 to 64, default `1`). Never changes cache hashes.
    #[serde(default = "default_threads")]
    pub threads: u32,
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
    if !(1..=MAX_CLOTH_THREADS).contains(&input.threads) {
        return Err(Error::new(
            Code::ClothInvalidValue,
            "/threads",
            format!("threads must be in 1..={MAX_CLOTH_THREADS}"),
        ));
    }
    if !input.gravity.iter().all(|v| v.is_finite()) {
        return Err(Error::new(
            Code::PhysicsInvalidValue,
            "/gravity",
            "gravity components must be finite",
        ));
    }
    if !(1..=64).contains(&input.threads) {
        return Err(Error::new(
            Code::InputInvalid,
            "/threads",
            "threads must be in 1..=64",
        ));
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

    // Partition requested `ids` (if any) into particle systems, fractures, cloth, soft bodies, and rigid bodies.
    let (bake_rigid, selected_particles, cloth_ids, softbody_ids, has_fractures): (
        bool,
        BTreeMap<String, formora_core::particles::ParticleSystem>,
        Vec<String>,
        Vec<String>,
        bool,
    ) = match &input.ids {
        None => (
            true,
            cx.scene().particle_systems.clone(),
            cx.scene().cloth.keys().cloned().collect(),
            cx.scene().softbodies.keys().cloned().collect(),
            !cx.scene().fractures.is_empty(),
        ),
        Some(list) if list.is_empty() => {
            return Err(Error::new(
                Code::InputInvalid,
                "/ids",
                "ids must not be empty; omit ids to bake all entities",
            ));
        }
        Some(list) => {
            let scene = cx.scene();
            let mut want_rigid = false;
            let mut want_fracture = false;
            let mut want_particles = BTreeMap::new();
            let mut want_cloth = BTreeSet::new();
            let mut want_soft = BTreeSet::new();
            for (i, id) in list.iter().enumerate() {
                let is_particle = scene.particle_systems.get(id);
                let is_cloth = scene.cloth.contains_key(id);
                let is_soft = scene.softbodies.contains_key(id);
                let is_rigid = scene.physics_bodies.contains_key(id);
                let is_fracture = scene.fractures.contains_key(id);
                if is_particle.is_none() && !is_cloth && !is_soft && !is_rigid && !is_fracture {
                    return Err(Error::new(
                        Code::ClothNotFound,
                        format!("/ids/{i}"),
                        format!(
                            "entity {} has no particle, fracture, cloth, soft-body or rigid body component",
                            quoted(id)
                        ),
                    ));
                }
                if let Some(sys) = is_particle {
                    want_particles.insert(id.clone(), sys.clone());
                }
                if is_cloth {
                    want_cloth.insert(id.clone());
                }
                if is_soft {
                    want_soft.insert(id.clone());
                }
                if is_rigid || is_fracture {
                    want_rigid = true;
                }
                if is_fracture {
                    want_fracture = true;
                }
            }
            (
                want_rigid,
                want_particles,
                want_cloth.into_iter().collect(),
                want_soft.into_iter().collect(),
                want_fracture,
            )
        }
    };
    let has_cloth = !cloth_ids.is_empty();
    let has_soft = !softbody_ids.is_empty();
    let has_deformable = has_cloth || has_soft;

    let bake_particles_only = !selected_particles.is_empty()
        && cx.scene().physics_bodies.is_empty()
        && !has_fractures
        && !has_deformable;

    if !selected_particles.is_empty() && input.backend == SimBackend::Gpu {
        for sys in selected_particles.values() {
            formora_core::particles::check_gpu_supported(sys)?;
        }
        if cx.registry().particle_gpu_runner().is_none() {
            return Err(Error::new(
                Code::GpuUnavailable,
                "/backend",
                "this build does not include the GPU compute backend (compile with --features render)",
            )
            .hint("re-run with --backend cpu"));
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

    if bake_particles_only {
        return bake_particles_only_cache(cx, &input, &selected_particles, input_hash);
    }

    // Always evaluate the scene once to extract cloth/softbody meshes, colliders, and force fields.
    let evaluated = cx.registry().evaluate(cx.scene())?;
    let settings = Settings {
        gravity: input.gravity,
        step_seconds,
        substeps: input.substeps,
        seed: input.seed,
    };
    let desc = build_world_desc(cx.scene(), &evaluated, settings)?;
    let mut obstacles = if has_deformable {
        ColliderObstacle::from_bodies(&desc.bodies)
    } else {
        Vec::new()
    };
    let fields = desc.fields.clone();

    let mut cloth_solvers: BTreeMap<String, ClothSolver> = BTreeMap::new();
    for cid in &cloth_ids {
        let cfg = cx.scene().cloth[cid].clone();
        let mesh = extract_cloth_mesh(cx.scene(), &evaluated, cid, &cfg)?;
        let solver = ClothSolver::new(cfg, mesh.rest_world, mesh.triangles, &mesh.pinned_mask);
        cloth_solvers.insert(cid.clone(), solver);
    }

    let mut softbody_solvers: BTreeMap<String, SoftBodySolver> = BTreeMap::new();
    for sid in &softbody_ids {
        let cfg = cx.scene().softbodies[sid].clone();
        let mesh = extract_softbody_mesh(cx.scene(), &evaluated, sid)?;
        let solver = SoftBodySolver::new(cfg, mesh.rest_world, mesh.triangles)?;
        softbody_solvers.insert(sid.clone(), solver);
    }

    // Check for resumable checkpoint.
    let existing = (!input.overwrite)
        .then(|| cx.scene().sim_caches.get(&input.cache).cloned())
        .flatten();

    let mut resumed_from: Option<u32> = None;
    let mut world_opt: Option<World> = None;
    let mut fracture_rt_opt: Option<FractureRuntime> = None;
    let mut manifest = if let Some(prev) = existing {
        if prev.input_hash == input_hash && prev.solver_version == SOLVER_VERSION {
            if let Some((&cp_frame, cp_id_str)) = prev.checkpoints.last_key_value() {
                if cp_frame < input.end
                    && (cp_frame + 1 == input.start || prev.frames.contains_key(&input.start))
                {
                    let cp_id = parse_cache_asset_id(cp_id_str, "/checkpoint")?;
                    match cx.asset(&cp_id).map_err(|e| map_corrupt("/checkpoint", e)) {
                        Ok(bytes) if has_fractures && !has_deformable => {
                            match decode_checkpoint(&bytes) {
                                Ok(fcp) => match World::restore(&fcp.world_snapshot) {
                                    Ok(restored) => {
                                        match FractureRuntime::restore(
                                            cx.scene(),
                                            |id| {
                                                let aid = parse_cache_asset_id(
                                                    id,
                                                    "/fracture/data_asset",
                                                )?;
                                                cx.asset(&aid).map(|b| b.to_vec()).map_err(|e| {
                                                    map_corrupt("/fracture/data_asset", e)
                                                })
                                            },
                                            fcp,
                                        ) {
                                            Ok(rt) => {
                                                resumed_from = Some(cp_frame);
                                                world_opt = Some(restored);
                                                fracture_rt_opt = Some(rt);
                                                prev
                                            }
                                            Err(_) => {
                                                cx.warn(Warning {
                                                    code: Code::SimCacheCorrupt,
                                                    path: "/checkpoint".into(),
                                                    message: format!("fracture checkpoint state at frame {cp_frame} could not be restored; restarting from frame 1"),
                                                });
                                                fresh_manifest(&input, &input_hash)
                                            }
                                        }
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
                                        message: format!("fracture checkpoint at frame {cp_frame} could not be decoded; restarting from frame 1"),
                                    });
                                    fresh_manifest(&input, &input_hash)
                                }
                            }
                        }
                        Ok(bytes) if has_deformable && !has_fractures => {
                            match decode_combined_checkpoint(&bytes) {
                                Ok(cp) => {
                                    let cloth_ok = cp.cloth_states.len() == cloth_ids.len()
                                        && cloth_ids.iter().all(|cid| {
                                            cp.cloth_states.get(cid).is_some_and(|st| {
                                                st.positions.len()
                                                    == cloth_solvers[cid].positions.len()
                                                    && st.velocities.len()
                                                        == cloth_solvers[cid].velocities.len()
                                            })
                                        });
                                    let soft_ok = cp.softbody_states.len() == softbody_ids.len()
                                        && softbody_ids.iter().all(|sid| {
                                            cp.softbody_states.get(sid).is_some_and(|st| {
                                                st.positions.len()
                                                    == softbody_solvers[sid].positions.len()
                                                    && st.velocities.len()
                                                        == softbody_solvers[sid].velocities.len()
                                            })
                                        });
                                    let rigid_restored = if bake_rigid {
                                        match &cp.rigid_snapshot {
                                            Some(rb_bytes) => World::restore(rb_bytes).ok(),
                                            None => None,
                                        }
                                    } else {
                                        None
                                    };
                                    let rigid_ok = (cp.rigid_snapshot.is_some() == bake_rigid)
                                        && (!bake_rigid || rigid_restored.is_some());
                                    if cloth_ok && soft_ok && rigid_ok {
                                        for cid in &cloth_ids {
                                            let st = &cp.cloth_states[cid];
                                            if let Some(solver) = cloth_solvers.get_mut(cid) {
                                                solver.sim_time = st.sim_time;
                                                solver.positions = st.positions.clone();
                                                solver.velocities = st.velocities.clone();
                                            }
                                        }
                                        for sid in &softbody_ids {
                                            let st = &cp.softbody_states[sid];
                                            if let Some(solver) = softbody_solvers.get_mut(sid) {
                                                solver.sim_time = st.sim_time;
                                                solver.positions = st.positions.clone();
                                                solver.velocities = st.velocities.clone();
                                            }
                                        }
                                        world_opt = rigid_restored;
                                        resumed_from = Some(cp_frame);
                                        prev
                                    } else {
                                        cx.warn(Warning {
                                            code: Code::SimCacheCorrupt,
                                            path: "/checkpoint".into(),
                                            message: format!("combined checkpoint at frame {cp_frame} did not match requested entities; restarting from frame 1"),
                                        });
                                        fresh_manifest(&input, &input_hash)
                                    }
                                }
                                Err(_) => {
                                    cx.warn(Warning {
                                        code: Code::SimCacheCorrupt,
                                        path: "/checkpoint".into(),
                                        message: format!("checkpoint at frame {cp_frame} could not be restored; restarting from frame 1"),
                                    });
                                    fresh_manifest(&input, &input_hash)
                                }
                            }
                        }
                        Ok(_bytes) if has_deformable && has_fractures => {
                            fresh_manifest(&input, &input_hash)
                        }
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

    let mut world = if bake_rigid {
        Some(match world_opt {
            Some(w) => w,
            None => World::new(&desc).map_err(super::to_core_error)?,
        })
    } else {
        None
    };

    let mut fracture_rt = match (has_fractures, fracture_rt_opt) {
        (true, Some(rt)) => Some(rt),
        (true, None) => match world.as_mut() {
            Some(w) => Some(FractureRuntime::init(
                cx.scene(),
                |id| {
                    let aid = parse_cache_asset_id(id, "/fracture/data_asset")?;
                    cx.asset(&aid)
                        .map(|b| b.to_vec())
                        .map_err(|e| map_corrupt("/fracture/data_asset", e))
                },
                w,
            )?),
            None => None,
        },
        (false, _) => None,
    };

    let first_step_frame = resumed_from.map_or(1, |f| f + 1);
    let mut frames_baked: u32 = 0;
    let evaluated_for_particles = if selected_particles.is_empty() {
        None
    } else {
        Some(cx.registry().evaluate(cx.scene())?)
    };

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
    let gravity_vec = DVec3::from_array(input.gravity);
    let threads = input.threads as usize;

    let empty_timed_events: BTreeMap<String, Vec<ExternalParticleEvent>> = BTreeMap::new();
    for frame in first_step_frame..=input.end {
        let mut break_events = if let Some(rt) = fracture_rt.as_mut() {
            if let Some(w) = world.as_mut() {
                rt.pre_step(frame, input.fps, w)?
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let events = if let Some(w) = world.as_mut() {
            w.step().map_err(super::to_core_error)?
        } else {
            Vec::new()
        };
        if let Some(rt) = fracture_rt.as_mut() {
            if let Some(w) = world.as_mut() {
                break_events.extend(rt.post_step(frame, input.fps, w)?);
            }
        }
        if has_deformable {
            if let Some(w) = world.as_ref() {
                let state_map: BTreeMap<&str, _> = w.states().collect();
                for obs in &mut obstacles {
                    if let Some(st) = state_map.get(obs.id.as_str()) {
                        obs.update_body_pose(st.position, st.rotation);
                    }
                }
            }
        }
        for solver in cloth_solvers.values_mut() {
            solver.step_frame(
                step_seconds,
                gravity_vec,
                &obstacles,
                &fields,
                input.seed,
                threads,
            )?;
        }
        for solver in softbody_solvers.values_mut() {
            solver.step_frame(
                step_seconds,
                gravity_vec,
                &obstacles,
                &fields,
                input.seed,
                threads,
            )?;
        }
        if frame < input.start && resumed_from.is_none() {
            continue;
        }

        let mut added_bytes = 0_u64;
        // Build rigid bodies channel.
        let rb_bytes = if let Some(w) = world.as_ref() {
            let states = w.states();
            let mut rb_map = BTreeMap::new();
            for (id, st) in states {
                if id.starts_with("__frac_") {
                    continue;
                }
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
            if let Some(rt) = fracture_rt.as_ref() {
                rt.write_rigid_body_samples(&mut rb_map);
            }
            let b = encode_channel(&ChannelData::RigidBodies(rb_map))?;
            added_bytes = added_bytes.saturating_add(b.len() as u64);
            Some(b)
        } else {
            None
        };

        // Build variable mesh channel for fractured entities.
        let vm_bytes = if let Some(rt) = fracture_rt.as_ref() {
            let meshes = rt.build_variable_meshes();
            let b = encode_channel(&ChannelData::VariableMesh(meshes))?;
            added_bytes = added_bytes.saturating_add(b.len() as u64);
            Some(b)
        } else {
            None
        };

        // Build particle points channel if any particle systems were selected.
        let timed_ref = fracture_rt
            .as_ref()
            .map_or(&empty_timed_events, |rt| &rt.timed_events);
        let pts_bytes = if selected_particles.is_empty() {
            None
        } else {
            let clouds = evaluate_particle_clouds(
                cx,
                &selected_particles,
                frame,
                input.fps,
                input.seed,
                input.backend,
                threads,
                evaluated_for_particles.as_ref(),
                timed_ref,
            )?;
            let b = encode_channel(&ChannelData::Points(clouds))?;
            added_bytes = added_bytes.saturating_add(b.len() as u64);
            Some(b)
        };

        // Build events channel (only store if non-empty to keep small caches compact).
        let ev_bytes = if events.is_empty() && break_events.is_empty() {
            None
        } else {
            let mut ev_list: Vec<SimEventSample> = events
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
            ev_list.extend(break_events);
            let b = encode_channel(&ChannelData::Events(ev_list))?;
            added_bytes = added_bytes.saturating_add(b.len() as u64);
            Some(b)
        };

        let vp_bytes = if has_deformable {
            let mut vp_map = BTreeMap::new();
            for (cid, solver) in &cloth_solvers {
                vp_map.insert(cid.clone(), solver.positions_array());
            }
            for (sid, solver) in &softbody_solvers {
                vp_map.insert(sid.clone(), solver.surface_positions_array());
            }
            let b = encode_channel(&ChannelData::VertexPositions(vp_map))?;
            added_bytes = added_bytes.saturating_add(b.len() as u64);
            Some(b)
        } else {
            None
        };

        // Snapshot solver state for exact resume.
        let cp_bytes = if let (Some(rt), Some(w)) = (fracture_rt.as_ref(), world.as_ref()) {
            let world_snap = w.snapshot().map_err(super::to_core_error)?;
            encode_checkpoint(&rt.snapshot(world_snap))?
        } else if has_deformable {
            let rigid_snap = match world.as_ref() {
                Some(w) => Some(w.snapshot().map_err(super::to_core_error)?),
                None => None,
            };
            encode_combined_checkpoint_v2(rigid_snap.as_deref(), &cloth_solvers, &softbody_solvers)?
        } else if let Some(w) = world.as_ref() {
            w.snapshot().map_err(super::to_core_error)?
        } else {
            return Err(Error::new(
                Code::ClothInvalidValue,
                "/ids",
                "no rigid body, fracture, cloth or soft-body entity selected for baking",
            ));
        };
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
        if let Some(rb_data) = rb_bytes {
            let rb_id = cx.write_asset_atomic(rb_data.clone())?;
            let rb_id_str = rb_id.to_string();
            if asset_sizes
                .insert(rb_id_str.clone(), rb_data.len() as u64)
                .is_none()
            {
                frame_bytes_total = frame_bytes_total.saturating_add(rb_data.len() as u64);
            }
            frame_channels.insert(ChannelKind::RigidBodies.as_str().into(), rb_id_str);
        }

        if let Some(vm_data) = vm_bytes {
            let vm_id = cx.write_asset_atomic(vm_data.clone())?;
            let vm_id_str = vm_id.to_string();
            if asset_sizes
                .insert(vm_id_str.clone(), vm_data.len() as u64)
                .is_none()
            {
                frame_bytes_total = frame_bytes_total.saturating_add(vm_data.len() as u64);
            }
            frame_channels.insert(ChannelKind::VariableMesh.as_str().into(), vm_id_str);
        }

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

        if let Some(pts_data) = pts_bytes {
            let pts_id = cx.write_asset_atomic(pts_data.clone())?;
            let pts_id_str = pts_id.to_string();
            if asset_sizes
                .insert(pts_id_str.clone(), pts_data.len() as u64)
                .is_none()
            {
                frame_bytes_total = frame_bytes_total.saturating_add(pts_data.len() as u64);
            }
            frame_channels.insert(ChannelKind::Points.as_str().into(), pts_id_str);
        }

        if let Some(vp_data) = vp_bytes {
            let vp_id = cx.write_asset_atomic(vp_data.clone())?;
            let vp_id_str = vp_id.to_string();
            if asset_sizes
                .insert(vp_id_str.clone(), vp_data.len() as u64)
                .is_none()
            {
                frame_bytes_total = frame_bytes_total.saturating_add(vp_data.len() as u64);
            }
            frame_channels.insert(ChannelKind::VertexPositions.as_str().into(), vp_id_str);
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

#[allow(clippy::too_many_arguments)]
fn evaluate_particle_clouds(
    cx: &EditContext,
    systems: &BTreeMap<String, formora_core::particles::ParticleSystem>,
    frame: u32,
    fps: f64,
    seed: u64,
    backend: SimBackend,
    threads: usize,
    evaluated: Option<&formora_core::evaluated::EvaluatedScene>,
    timed_external_events: &BTreeMap<String, Vec<ExternalParticleEvent>>,
) -> Result<BTreeMap<String, PointCloudSample>> {
    match backend {
        SimBackend::Cpu => {
            let mut clouds = BTreeMap::new();
            let opts = crate::particles::sim::ParticleSimOptions {
                seed,
                frame,
                fps,
                threads,
                external_events: BTreeMap::new(),
                timed_external_events: timed_external_events.clone(),
            };
            for (id, sys) in systems {
                let list =
                    crate::particles::sim::evaluate_system(sys, &opts, Some(cx.scene()), evaluated);
                let mut positions = Vec::with_capacity(list.len());
                let mut velocities = Vec::with_capacity(list.len());
                let mut radii = Vec::with_capacity(list.len());
                for p in list {
                    positions.push(p.position);
                    velocities.push(p.velocity);
                    radii.push(p.size);
                }
                clouds.insert(
                    id.clone(),
                    PointCloudSample {
                        positions,
                        velocities: Some(velocities),
                        radii: Some(radii),
                    },
                );
            }
            Ok(clouds)
        }
        SimBackend::Gpu => {
            let runner = cx.registry().particle_gpu_runner().ok_or_else(|| {
                Error::new(
                    Code::GpuUnavailable,
                    "/backend",
                    "this build does not include the GPU compute backend (compile with --features render)",
                )
            })?;
            crate::particles::gpu::run_gpu_systems_frame(systems, frame, fps, seed, runner)
        }
    }
}

fn bake_particles_only_cache(
    cx: &mut EditContext,
    input: &SimBake,
    systems: &BTreeMap<String, formora_core::particles::ParticleSystem>,
    input_hash: String,
) -> Result<SimBakeOutput> {
    let evaluated = cx.registry().evaluate(cx.scene())?;
    let existing = (!input.overwrite)
        .then(|| cx.scene().sim_caches.get(&input.cache).cloned())
        .flatten();
    let mut resumed_from: Option<u32> = None;
    let mut manifest = if let Some(prev) = existing {
        if prev.input_hash == input_hash && prev.solver_version == SOLVER_VERSION {
            resumed_from = prev
                .frames
                .keys()
                .last()
                .copied()
                .filter(|&f| f < input.end);
            prev
        } else {
            fresh_manifest(input, &input_hash)
        }
    } else {
        fresh_manifest(input, &input_hash)
    };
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
    let mut total_bytes: u64 = asset_sizes.values().sum();
    let mut frames_baked = 0_u32;

    let empty_timed: BTreeMap<String, Vec<ExternalParticleEvent>> = BTreeMap::new();
    for frame in input.start..=input.end {
        let clouds = evaluate_particle_clouds(
            cx,
            systems,
            frame,
            input.fps,
            input.seed,
            input.backend,
            input.threads as usize,
            Some(&evaluated),
            &empty_timed,
        )?;
        let pts_bytes = encode_channel(&ChannelData::Points(clouds))?;
        let candidate_total = total_bytes.saturating_add(pts_bytes.len() as u64);
        if candidate_total > input.max_bytes {
            return Err(Error::new(
                Code::SimCacheBudgetExceeded,
                "/max_bytes",
                format!(
                    "baking frame {frame} requires {candidate_total} bytes, exceeding max_bytes ({})",
                    input.max_bytes
                ),
            ));
        }
        let pts_id = cx.write_asset_atomic(pts_bytes.clone())?;
        let pts_id_str = pts_id.to_string();
        if asset_sizes
            .insert(pts_id_str.clone(), pts_bytes.len() as u64)
            .is_none()
        {
            total_bytes = total_bytes.saturating_add(pts_bytes.len() as u64);
        }
        let mut frame_channels = BTreeMap::new();
        frame_channels.insert(ChannelKind::Points.as_str().into(), pts_id_str);
        manifest.frames.insert(frame, frame_channels);
        manifest.start_frame = *manifest.frames.keys().next().unwrap_or(&input.start);
        manifest.end_frame = *manifest.frames.keys().last().unwrap_or(&frame);
        manifest.total_bytes = total_bytes;

        cx.scene_mut()
            .sim_caches
            .insert(input.cache.clone(), manifest.clone());
        cx.flush_scene()?;
        frames_baked += 1;
    }

    Ok(SimBakeOutput {
        cache: input.cache.clone(),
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

fn run_gas(cx: &mut EditContext, input: SimBake, domain_ids: Vec<String>) -> Result<SimBakeOutput> {
    let step_seconds = 1.0 / input.fps;
    let threads = input.threads as usize;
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

    // Check for resumable FGAS checkpoint bundle.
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
    let threads = input.threads as usize;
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
