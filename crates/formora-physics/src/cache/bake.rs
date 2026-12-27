//! Rigid-body simulation baking with atomic per-frame checkpoint writes and exact resume.
use crate::operations::build_world_desc;
use crate::{EventKind, Settings, World};
use formora_core::error::{Code, Error};
use formora_core::operation::{EditContext, Result, Warning};
use formora_core::physics::{DEFAULT_FPS, DEFAULT_GRAVITY, MAX_SIMULATE_FRAMES};
use formora_core::sim_cache::{
    ChannelData, ChannelKind, DEFAULT_MAX_BYTES, MANIFEST_VERSION, RigidBodySample,
    SimCacheManifest, SimEventSample, check_cache_id, encode_channel, map_corrupt,
    parse_cache_asset_id, physics_input_hash,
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
    }
}
