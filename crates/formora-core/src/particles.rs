//! Authored particle system graph schema, validation, cycle detection, max-particle estimation,
//! GPU-compatibility classification, and evaluated particle types. See `docs/particles.md`.
use crate::error::{Code, Error};
use crate::operation::Result;
use crate::references::{Named, Referrer};
use crate::scene::Scene;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Hard cap on active/estimated particles per system.
pub const MAX_PARTICLES: u64 = 1_000_000;
/// Maximum emitters per particle system.
pub const MAX_EMITTERS: usize = 256;
/// Maximum modules per emitter.
pub const MAX_MODULES: usize = 128;
/// Maximum length of a particle system or emitter ID in bytes.
pub const MAX_PARTICLE_ID_BYTES: usize = 128;
/// Default simulation frame rate in Hz.
pub const DEFAULT_PARTICLE_FPS: f64 = 60.0;
/// Default gravity acceleration in m/s².
pub const DEFAULT_PARTICLE_GRAVITY: [f64; 3] = [0.0, 0.0, -9.81];
/// Default particle radius in metres.
pub const DEFAULT_PARTICLE_SIZE: f64 = 0.05;
/// Default particle linear RGBA color.
pub const DEFAULT_PARTICLE_COLOR: [f64; 4] = [1.0, 1.0, 1.0, 1.0];

fn default_true() -> bool {
    true
}
fn default_one_u64() -> u64 {
    1
}
fn default_one_f64() -> f64 {
    1.0
}
fn default_gravity() -> [f64; 3] {
    DEFAULT_PARTICLE_GRAVITY
}
fn default_ground_plane_z() -> Option<f64> {
    Some(0.0)
}
fn default_particle_size() -> f64 {
    DEFAULT_PARTICLE_SIZE
}
fn default_particle_color() -> [f64; 4] {
    DEFAULT_PARTICLE_COLOR
}

/// How particles are drawn by `formora-render`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParticleRenderMode {
    Point,
    #[default]
    Billboard,
    Mesh,
}

/// Render settings attached to a particle system.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParticleRenderSettings {
    #[serde(default)]
    pub mode: ParticleRenderMode,
    /// Mesh asset ID used when `mode` is `"mesh"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_asset: Option<String>,
}

/// Lifetime range in seconds. Accepts either a single scalar (`2.0`) or `[min, max]`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, JsonSchema)]
pub struct LifetimeRange {
    pub min: f64,
    pub max: f64,
}

impl Default for LifetimeRange {
    fn default() -> Self {
        Self { min: 1.0, max: 1.0 }
    }
}

impl<'de> Deserialize<'de> for LifetimeRange {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Scalar(f64),
            Pair([f64; 2]),
            Obj { min: f64, max: f64 },
        }
        match Raw::deserialize(deserializer)? {
            Raw::Scalar(v) => Ok(Self { min: v, max: v }),
            Raw::Pair([min, max]) => Ok(Self { min, max }),
            Raw::Obj { min, max } => Ok(Self { min, max }),
        }
    }
}

/// Emission schedule for a particle emitter.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnSpec {
    /// Continuous spawn rate in particles per second (`>= 0`).
    #[serde(default)]
    pub rate: f64,
    /// One-shot particle count emitted at `burst_time`.
    #[serde(default)]
    pub burst: u64,
    /// Start time in seconds for rate emission.
    #[serde(default)]
    pub start_time: f64,
    /// Optional duration in seconds for rate emission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// Time in seconds at which the burst fires.
    #[serde(default)]
    pub burst_time: f64,
    /// Optional external event channel shorthand that triggers emission on each event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_event: Option<String>,
    /// Particle count spawned per `on_event` trigger (default `1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
}

/// Emitter geometric spawn distribution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum EmitterShape {
    Point {
        #[serde(default)]
        offset: [f64; 3],
    },
    Box {
        #[serde(default)]
        center: [f64; 3],
        half_extents: [f64; 3],
        #[serde(default)]
        surface_only: bool,
    },
    Sphere {
        #[serde(default)]
        center: [f64; 3],
        radius: f64,
        #[serde(default = "default_true")]
        surface_only: bool,
    },
    MeshSurface {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entity: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mesh: Option<String>,
    },
}

impl Default for EmitterShape {
    fn default() -> Self {
        Self::Point { offset: [0.0; 3] }
    }
}

/// Event trigger that spawns particles into an emitter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum EventSource {
    Collision {
        source_emitter: String,
        #[serde(default = "default_one_u64")]
        count: u64,
    },
    Death {
        source_emitter: String,
        #[serde(default = "default_one_u64")]
        count: u64,
    },
    External {
        channel: String,
        #[serde(default = "default_one_u64")]
        count: u64,
    },
}

/// Force field variants usable inside a particle `force_field` module.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ForceFieldKind {
    Uniform {
        force: [f64; 3],
    },
    Point {
        position: [f64; 3],
        strength: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f64>,
    },
    Vortex {
        position: [f64; 3],
        axis: [f64; 3],
        strength: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<f64>,
    },
}

/// Scalar keyframe for `size_over_life` (`t` in `0.0..=1.0`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScalarKey {
    pub t: f64,
    pub value: f64,
}

/// Color keyframe for `color_over_life` (`t` in `0.0..=1.0`, linear RGBA).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ColorKey {
    pub t: f64,
    pub color: [f64; 4],
}

/// Simulation module applied to particles of an emitter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ParticleModule {
    InitialVelocity {
        #[serde(default)]
        velocity: [f64; 3],
        #[serde(default)]
        spread: [f64; 3],
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speed_range: Option<[f64; 2]>,
    },
    Gravity {
        #[serde(default = "default_gravity")]
        acceleration: [f64; 3],
    },
    Drag {
        coefficient: f64,
    },
    ForceField {
        field: ForceFieldKind,
    },
    Noise {
        strength: f64,
        #[serde(default = "default_one_f64")]
        frequency: f64,
        #[serde(default)]
        scroll_speed: f64,
    },
    Collision {
        #[serde(default = "default_ground_plane_z")]
        plane_z: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plane_point: Option<[f64; 3]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plane_normal: Option<[f64; 3]>,
        #[serde(default)]
        restitution: f64,
        #[serde(default)]
        friction: f64,
        #[serde(default)]
        use_scene_colliders: bool,
    },
    SizeOverLife {
        keys: Vec<ScalarKey>,
    },
    ColorOverLife {
        keys: Vec<ColorKey>,
    },
    Kill {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_z: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_z: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        box_min: Option<[f64; 3]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        box_max: Option<[f64; 3]>,
        #[serde(default)]
        on_collision: bool,
    },
}

/// Known module type tags for error reporting and hints.
pub const KNOWN_MODULE_TYPES: &[&str] = &[
    "initial_velocity",
    "gravity",
    "drag",
    "force_field",
    "noise",
    "collision",
    "size_over_life",
    "color_over_life",
    "kill",
];

/// One emitter inside a particle system graph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParticleEmitter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub spawn: SpawnSpec,
    #[serde(default)]
    pub shape: EmitterShape,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<EventSource>,
    #[serde(default)]
    pub lifetime: LifetimeRange,
    #[serde(default = "default_particle_size")]
    pub size: f64,
    #[serde(default = "default_particle_color")]
    pub color: [f64; 4],
    #[serde(default)]
    pub modules: Vec<ParticleModule>,
}

impl ParticleEmitter {
    /// Stable emitter ID, defaulting to `emitter_<index>` when omitted.
    pub fn effective_id(&self, index: usize) -> String {
        self.id
            .clone()
            .unwrap_or_else(|| format!("emitter_{index}"))
    }
}

/// Complete authored particle system graph stored in `Scene::particle_systems`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParticleSystem {
    pub emitters: Vec<ParticleEmitter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_particles: Option<u64>,
    #[serde(default)]
    pub render: ParticleRenderSettings,
}

/// Evaluated state of a single particle at a frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvaluatedParticle {
    pub emitter: String,
    pub seq: u64,
    pub position: [f64; 3],
    pub velocity: [f64; 3],
    pub age: f64,
    pub lifetime: f64,
    pub size: f64,
    pub color: [f32; 4],
}

/// Single diagnostic issue returned by `particle.validate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParticleValidationIssue {
    pub code: String,
    pub path: String,
    pub message: String,
}

/// Validation report returned by `particle.validate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ParticleValidationReport {
    pub passed: bool,
    pub estimated_max_particles: u64,
    pub max_particles: u64,
    pub emitter_count: usize,
    pub gpu_supported: bool,
    pub issues: Vec<ParticleValidationIssue>,
}

// ---- GPU Compute Interchange (keeps `formora-physics` free of `wgpu`) ----

/// Parameters for one GPU-supported emitter dispatched via `wgpu` compute.
#[derive(Debug, Clone)]
pub struct ParticleGpuEmitter {
    pub emitter_idx: u32,
    pub particle_count: u32,
    pub spawn_start_time: f32,
    pub spawn_rate: f32,
    pub burst_time: f32,
    pub is_burst: bool,
    pub life_min: f32,
    pub life_max: f32,
    /// 0 = point, 1 = box, 2 = sphere
    pub shape_kind: u32,
    pub shape_surface_only: bool,
    pub shape_center: [f32; 3],
    pub shape_extents: [f32; 3],
    pub base_velocity: [f32; 3],
    pub velocity_spread: [f32; 3],
    pub gravity: [f32; 3],
    pub drag: f32,
    pub has_plane_collision: bool,
    pub plane_point: [f32; 3],
    pub plane_normal: [f32; 3],
    pub restitution: f32,
    pub friction: f32,
    pub base_size: f32,
    pub base_color: [f32; 4],
    pub size_over_life: Vec<[f32; 2]>,
    pub color_over_life: Vec<(f32, [f32; 4])>,
}

/// Job passed from `sim.bake --backend gpu` to the registered GPU compute runner.
#[derive(Debug, Clone)]
pub struct ParticleGpuJob {
    pub seed: u64,
    pub frame: u32,
    pub fps: f64,
    pub emitters: Vec<ParticleGpuEmitter>,
}

/// Per-particle output returned by the GPU compute runner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParticleGpuParticle {
    pub emitter_idx: u32,
    pub seq: u32,
    pub alive: bool,
    pub position: [f32; 3],
    pub velocity: [f32; 3],
    pub age: f32,
    pub lifetime: f32,
    pub size: f32,
    pub color: [f32; 4],
}

/// Function pointer type registered by `formora` (when built with `--features render`).
pub type ParticleGpuRunner = fn(&ParticleGpuJob) -> Result<Vec<ParticleGpuParticle>>;

// ---- Validation & Parsing ----

/// Validate a particle system or emitter ID.
pub fn check_particle_id(id: &str, path: &str) -> Result<()> {
    if id.is_empty() || id.len() > MAX_PARTICLE_ID_BYTES {
        return Err(Error::new(
            Code::InputInvalid,
            path,
            format!("particle ID must be 1 to {MAX_PARTICLE_ID_BYTES} bytes"),
        ));
    }
    Ok(())
}

/// Parse a raw JSON module object, returning `particle.unknown_module` for unrecognized `type` tags.
pub fn parse_module_value(value: &Value, path: &str) -> Result<ParticleModule> {
    let Some(obj) = value.as_object() else {
        return Err(Error::new(
            Code::InputInvalid,
            path,
            "particle module must be a JSON object",
        ));
    };
    let Some(kind) = obj.get("type").and_then(Value::as_str) else {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{path}/type"),
            "particle module requires a string \"type\" field",
        ));
    };
    if !KNOWN_MODULE_TYPES.contains(&kind) {
        return Err(Error::new(
            Code::ParticleUnknownModule,
            format!("{path}/type"),
            format!("unknown particle module \"{kind}\""),
        )
        .hint(format!("known modules: {}", KNOWN_MODULE_TYPES.join(", "))));
    }
    serde_json::from_value(value.clone()).map_err(|err| {
        Error::new(
            Code::InputInvalid,
            path,
            format!("invalid module \"{kind}\": {err}"),
        )
    })
}

/// Parse a raw JSON particle system object (strict mode for `particle.system_set`),
/// preserving `particle.unknown_module` errors.
pub fn parse_system_value(value: &Value, path: &str) -> Result<ParticleSystem> {
    let Some(obj) = value.as_object() else {
        return Err(Error::new(
            Code::InputInvalid,
            path,
            "particle system must be a JSON object",
        ));
    };
    // Reject unknown top-level keys cleanly.
    for key in obj.keys() {
        if !matches!(key.as_str(), "emitters" | "max_particles" | "render") {
            return Err(Error::new(
                Code::InputUnknownField,
                format!("{path}/{key}"),
                format!("unknown particle system field \"{key}\""),
            ));
        }
    }
    let emitters_val = obj
        .get("emitters")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            Error::new(
                Code::InputInvalid,
                format!("{path}/emitters"),
                "particle system requires an \"emitters\" array",
            )
        })?;
    let mut emitters = Vec::with_capacity(emitters_val.len());
    for (ei, ev) in emitters_val.iter().enumerate() {
        let epath = format!("{path}/emitters/{ei}");
        let eobj = ev.as_object().ok_or_else(|| {
            Error::new(Code::InputInvalid, &epath, "emitter must be a JSON object")
        })?;
        let mut sanitized = eobj.clone();
        let raw_modules = sanitized.remove("modules");
        // Parse non-module fields strictly with serde.
        let mut emitter: ParticleEmitter = serde_json::from_value(Value::Object(sanitized))
            .map_err(|err| {
                Error::new(
                    Code::InputInvalid,
                    &epath,
                    format!("invalid emitter: {err}"),
                )
            })?;
        if let Some(mods) = raw_modules {
            let arr = mods.as_array().ok_or_else(|| {
                Error::new(
                    Code::InputInvalid,
                    format!("{epath}/modules"),
                    "emitter \"modules\" must be an array",
                )
            })?;
            let mut parsed = Vec::with_capacity(arr.len());
            for (mi, mv) in arr.iter().enumerate() {
                parsed.push(parse_module_value(mv, &format!("{epath}/modules/{mi}"))?);
            }
            emitter.modules = parsed;
        }
        emitters.push(emitter);
    }
    let max_particles = match obj.get("max_particles") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| {
            Error::new(
                Code::InputInvalid,
                format!("{path}/max_particles"),
                "max_particles must be a non-negative integer",
            )
        })?),
    };
    let render = match obj.get("render") {
        None | Some(Value::Null) => ParticleRenderSettings::default(),
        Some(v) => serde_json::from_value(v.clone()).map_err(|err| {
            Error::new(
                Code::InputInvalid,
                format!("{path}/render"),
                format!("invalid render settings: {err}"),
            )
        })?,
    };
    Ok(ParticleSystem {
        emitters,
        max_particles,
        render,
    })
}

/// Validates a raw JSON graph value and returns all discovered issues without failing early.
pub fn validate_graph_value(value: &Value) -> ParticleValidationReport {
    let mut issues = Vec::new();
    let Some(obj) = value.as_object() else {
        issues.push(ParticleValidationIssue {
            code: Code::InputInvalid.as_str().into(),
            path: "".into(),
            message: "particle graph must be a JSON object".into(),
        });
        return ParticleValidationReport {
            passed: false,
            estimated_max_particles: 0,
            max_particles: MAX_PARTICLES,
            emitter_count: 0,
            gpu_supported: false,
            issues,
        };
    };

    for key in obj.keys() {
        if !matches!(key.as_str(), "emitters" | "max_particles" | "render") {
            issues.push(ParticleValidationIssue {
                code: Code::InputUnknownField.as_str().into(),
                path: format!("/{key}"),
                message: format!("unknown particle system field \"{key}\""),
            });
        }
    }

    let configured_max = obj.get("max_particles").and_then(Value::as_u64);
    let effective_cap = configured_max.unwrap_or(MAX_PARTICLES).min(MAX_PARTICLES);
    if let Some(m) = configured_max {
        if m > MAX_PARTICLES {
            issues.push(ParticleValidationIssue {
                code: Code::ParticleLimitExceeded.as_str().into(),
                path: "/max_particles".into(),
                message: format!("max_particles ({m}) exceeds hard limit of {MAX_PARTICLES}"),
            });
        }
    }

    let Some(emitters_val) = obj.get("emitters").and_then(Value::as_array) else {
        issues.push(ParticleValidationIssue {
            code: Code::InputInvalid.as_str().into(),
            path: "/emitters".into(),
            message: "particle graph requires an \"emitters\" array".into(),
        });
        return ParticleValidationReport {
            passed: false,
            estimated_max_particles: 0,
            max_particles: effective_cap,
            emitter_count: 0,
            gpu_supported: false,
            issues,
        };
    };

    // Collect valid emitters while recording unknown module errors.
    let mut valid_emitters = Vec::new();
    for (ei, ev) in emitters_val.iter().enumerate() {
        let epath = format!("/emitters/{ei}");
        let Some(eobj) = ev.as_object() else {
            issues.push(ParticleValidationIssue {
                code: Code::InputInvalid.as_str().into(),
                path: epath,
                message: "emitter must be a JSON object".into(),
            });
            continue;
        };
        let mut sanitized = eobj.clone();
        let raw_modules = sanitized.remove("modules");
        let mut emitter = match serde_json::from_value::<ParticleEmitter>(Value::Object(sanitized))
        {
            Ok(em) => em,
            Err(err) => {
                issues.push(ParticleValidationIssue {
                    code: Code::InputInvalid.as_str().into(),
                    path: epath,
                    message: format!("invalid emitter: {err}"),
                });
                continue;
            }
        };
        if let Some(mods) = raw_modules {
            if let Some(arr) = mods.as_array() {
                for (mi, mv) in arr.iter().enumerate() {
                    let mpath = format!("{epath}/modules/{mi}");
                    match parse_module_value(mv, &mpath) {
                        Ok(m) => emitter.modules.push(m),
                        Err(err) => issues.push(ParticleValidationIssue {
                            code: err.code.as_str().into(),
                            path: err.path,
                            message: err.message,
                        }),
                    }
                }
            } else {
                issues.push(ParticleValidationIssue {
                    code: Code::InputInvalid.as_str().into(),
                    path: format!("{epath}/modules"),
                    message: "emitter \"modules\" must be an array".into(),
                });
            }
        }
        valid_emitters.push(emitter);
    }

    let render = match obj.get("render") {
        None | Some(Value::Null) => ParticleRenderSettings::default(),
        Some(v) => match serde_json::from_value::<ParticleRenderSettings>(v.clone()) {
            Ok(r) => r,
            Err(err) => {
                issues.push(ParticleValidationIssue {
                    code: Code::InputInvalid.as_str().into(),
                    path: "/render".into(),
                    message: format!("invalid render settings: {err}"),
                });
                ParticleRenderSettings::default()
            }
        },
    };
    let system = ParticleSystem {
        emitters: valid_emitters,
        max_particles: configured_max,
        render,
    };
    let mut sub = validate_system(&system, None);
    issues.append(&mut sub.issues);

    ParticleValidationReport {
        passed: issues.is_empty(),
        estimated_max_particles: sub.estimated_max_particles,
        max_particles: effective_cap,
        emitter_count: emitters_val.len(),
        gpu_supported: sub.gpu_supported && issues.is_empty(),
        issues,
    }
}

/// Validates a typed [`ParticleSystem`] and returns a detailed report.
pub fn validate_system(system: &ParticleSystem, scene: Option<&Scene>) -> ParticleValidationReport {
    let mut issues = Vec::new();
    let effective_cap = system
        .max_particles
        .unwrap_or(MAX_PARTICLES)
        .min(MAX_PARTICLES);

    if let Some(m) = system.max_particles {
        if m > MAX_PARTICLES {
            issues.push(ParticleValidationIssue {
                code: Code::ParticleLimitExceeded.as_str().into(),
                path: "/max_particles".into(),
                message: format!("max_particles ({m}) exceeds hard limit of {MAX_PARTICLES}"),
            });
        }
    }

    if system.emitters.len() > MAX_EMITTERS {
        issues.push(ParticleValidationIssue {
            code: Code::ParticleLimitExceeded.as_str().into(),
            path: "/emitters".into(),
            message: format!(
                "emitter count ({}) exceeds limit of {MAX_EMITTERS}",
                system.emitters.len()
            ),
        });
    }

    let mut seen_ids = BTreeSet::new();
    let mut emitter_ids = Vec::with_capacity(system.emitters.len());
    for (ei, em) in system.emitters.iter().enumerate() {
        let epath = format!("/emitters/{ei}");
        let eid = em.effective_id(ei);
        if eid.is_empty() || eid.len() > MAX_PARTICLE_ID_BYTES {
            issues.push(ParticleValidationIssue {
                code: Code::InputInvalid.as_str().into(),
                path: format!("{epath}/id"),
                message: format!("emitter ID must be 1 to {MAX_PARTICLE_ID_BYTES} bytes"),
            });
        }
        if !seen_ids.insert(eid.clone()) {
            issues.push(ParticleValidationIssue {
                code: Code::InputInvalid.as_str().into(),
                path: format!("{epath}/id"),
                message: format!("duplicate emitter ID \"{eid}\""),
            });
        }
        emitter_ids.push(eid);

        if em.modules.len() > MAX_MODULES {
            issues.push(ParticleValidationIssue {
                code: Code::ParticleLimitExceeded.as_str().into(),
                path: format!("{epath}/modules"),
                message: format!(
                    "module count ({}) exceeds limit of {MAX_MODULES}",
                    em.modules.len()
                ),
            });
        }
        if !em.spawn.rate.is_finite() || em.spawn.rate < 0.0 {
            issues.push(ParticleValidationIssue {
                code: Code::InputInvalid.as_str().into(),
                path: format!("{epath}/spawn/rate"),
                message: "spawn rate must be finite and >= 0".into(),
            });
        }
        if !em.spawn.start_time.is_finite() || em.spawn.start_time < 0.0 {
            issues.push(ParticleValidationIssue {
                code: Code::InputInvalid.as_str().into(),
                path: format!("{epath}/spawn/start_time"),
                message: "spawn start_time must be finite and >= 0".into(),
            });
        }
        if !em.spawn.burst_time.is_finite() || em.spawn.burst_time < 0.0 {
            issues.push(ParticleValidationIssue {
                code: Code::InputInvalid.as_str().into(),
                path: format!("{epath}/spawn/burst_time"),
                message: "spawn burst_time must be finite and >= 0".into(),
            });
        }
        if let Some(dur) = em.spawn.duration {
            if !dur.is_finite() || dur < 0.0 {
                issues.push(ParticleValidationIssue {
                    code: Code::InputInvalid.as_str().into(),
                    path: format!("{epath}/spawn/duration"),
                    message: "spawn duration must be finite and >= 0".into(),
                });
            }
        }
        if let Some(ch) = &em.spawn.on_event {
            if ch.is_empty() || ch.len() > MAX_PARTICLE_ID_BYTES {
                issues.push(ParticleValidationIssue {
                    code: Code::InputInvalid.as_str().into(),
                    path: format!("{epath}/spawn/on_event"),
                    message: format!("spawn on_event must be 1 to {MAX_PARTICLE_ID_BYTES} bytes"),
                });
            }
        } else if em.spawn.count.is_some() {
            issues.push(ParticleValidationIssue {
                code: Code::InputInvalid.as_str().into(),
                path: format!("{epath}/spawn/count"),
                message: "spawn count requires spawn.on_event".into(),
            });
        }
        if !em.lifetime.min.is_finite()
            || !em.lifetime.max.is_finite()
            || em.lifetime.min < 0.0
            || em.lifetime.max < em.lifetime.min
        {
            issues.push(ParticleValidationIssue {
                code: Code::InputInvalid.as_str().into(),
                path: format!("{epath}/lifetime"),
                message: "lifetime must be finite with 0 <= min <= max".into(),
            });
        }
        if !em.size.is_finite() || em.size <= 0.0 {
            issues.push(ParticleValidationIssue {
                code: Code::InputInvalid.as_str().into(),
                path: format!("{epath}/size"),
                message: "particle size must be finite and > 0".into(),
            });
        }
        if !em
            .color
            .iter()
            .all(|c| c.is_finite() && (0.0..=1.0).contains(c))
        {
            issues.push(ParticleValidationIssue {
                code: Code::InputInvalid.as_str().into(),
                path: format!("{epath}/color"),
                message: "particle color components must be finite and in 0..=1".into(),
            });
        }

        match &em.shape {
            EmitterShape::Point { offset } => {
                if !offset.iter().all(|v| v.is_finite()) {
                    issues.push(ParticleValidationIssue {
                        code: Code::InputInvalid.as_str().into(),
                        path: format!("{epath}/shape/offset"),
                        message: "point offset must be finite".into(),
                    });
                }
            }
            EmitterShape::Box {
                center,
                half_extents,
                ..
            } => {
                if !center.iter().all(|v| v.is_finite())
                    || !half_extents.iter().all(|v| v.is_finite() && *v >= 0.0)
                {
                    issues.push(ParticleValidationIssue {
                        code: Code::InputInvalid.as_str().into(),
                        path: format!("{epath}/shape"),
                        message: "box center must be finite and half_extents >= 0".into(),
                    });
                }
            }
            EmitterShape::Sphere { center, radius, .. } => {
                if !center.iter().all(|v| v.is_finite()) || !radius.is_finite() || *radius < 0.0 {
                    issues.push(ParticleValidationIssue {
                        code: Code::InputInvalid.as_str().into(),
                        path: format!("{epath}/shape"),
                        message: "sphere center must be finite and radius >= 0".into(),
                    });
                }
            }
            EmitterShape::MeshSurface { entity, mesh } => {
                if entity.is_none() && mesh.is_none() {
                    issues.push(ParticleValidationIssue {
                        code: Code::InputInvalid.as_str().into(),
                        path: format!("{epath}/shape"),
                        message: "mesh_surface shape requires either \"entity\" or \"mesh\"".into(),
                    });
                }
                if let Some(scene) = scene {
                    if let Some(ent) = entity {
                        if !scene.entities.contains_key(ent) {
                            issues.push(ParticleValidationIssue {
                                code: Code::EntityNotFound.as_str().into(),
                                path: format!("{epath}/shape/entity"),
                                message: format!("entity \"{ent}\" does not exist"),
                            });
                        }
                    }
                    if let Some(m) = mesh {
                        if !scene.mesh_assets.contains_key(m) {
                            issues.push(ParticleValidationIssue {
                                code: Code::MeshNotFound.as_str().into(),
                                path: format!("{epath}/shape/mesh"),
                                message: format!("mesh asset \"{m}\" does not exist"),
                            });
                        }
                    }
                }
            }
        }

        for (mi, module) in em.modules.iter().enumerate() {
            let mpath = format!("{epath}/modules/{mi}");
            match module {
                ParticleModule::InitialVelocity {
                    velocity,
                    spread,
                    speed_range,
                } => {
                    if !velocity.iter().all(|v| v.is_finite())
                        || !spread.iter().all(|v| v.is_finite() && *v >= 0.0)
                    {
                        issues.push(ParticleValidationIssue {
                            code: Code::InputInvalid.as_str().into(),
                            path: mpath.clone(),
                            message: "initial_velocity requires finite velocity and spread >= 0"
                                .into(),
                        });
                    }
                    if let Some([lo, hi]) = speed_range {
                        if !lo.is_finite() || !hi.is_finite() || *lo < 0.0 || *hi < *lo {
                            issues.push(ParticleValidationIssue {
                                code: Code::InputInvalid.as_str().into(),
                                path: format!("{mpath}/speed_range"),
                                message: "speed_range must satisfy 0 <= min <= max".into(),
                            });
                        }
                    }
                }
                ParticleModule::Gravity { acceleration } => {
                    if !acceleration.iter().all(|v| v.is_finite()) {
                        issues.push(ParticleValidationIssue {
                            code: Code::InputInvalid.as_str().into(),
                            path: format!("{mpath}/acceleration"),
                            message: "gravity acceleration must be finite".into(),
                        });
                    }
                }
                ParticleModule::Drag { coefficient } => {
                    if !coefficient.is_finite() || *coefficient < 0.0 {
                        issues.push(ParticleValidationIssue {
                            code: Code::InputInvalid.as_str().into(),
                            path: format!("{mpath}/coefficient"),
                            message: "drag coefficient must be finite and >= 0".into(),
                        });
                    }
                }
                ParticleModule::ForceField { field } => match field {
                    ForceFieldKind::Uniform { force } => {
                        if !force.iter().all(|v| v.is_finite()) {
                            issues.push(ParticleValidationIssue {
                                code: Code::InputInvalid.as_str().into(),
                                path: format!("{mpath}/field/force"),
                                message: "uniform force must be finite".into(),
                            });
                        }
                    }
                    ForceFieldKind::Point {
                        position,
                        strength,
                        radius,
                    } => {
                        if !position.iter().all(|v| v.is_finite())
                            || !strength.is_finite()
                            || radius.is_some_and(|r| !r.is_finite() || r <= 0.0)
                        {
                            issues.push(ParticleValidationIssue {
                                code: Code::InputInvalid.as_str().into(),
                                path: format!("{mpath}/field"),
                                message: "invalid point force field parameters".into(),
                            });
                        }
                    }
                    ForceFieldKind::Vortex {
                        position,
                        axis,
                        strength,
                        radius,
                    } => {
                        let len2 = axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2];
                        if !position.iter().all(|v| v.is_finite())
                            || !axis.iter().all(|v| v.is_finite())
                            || len2 <= 1e-12
                            || !strength.is_finite()
                            || radius.is_some_and(|r| !r.is_finite() || r <= 0.0)
                        {
                            issues.push(ParticleValidationIssue {
                                code: Code::InputInvalid.as_str().into(),
                                path: format!("{mpath}/field"),
                                message: "invalid vortex force field parameters".into(),
                            });
                        }
                    }
                },
                ParticleModule::Noise {
                    strength,
                    frequency,
                    scroll_speed,
                } => {
                    if !strength.is_finite()
                        || !frequency.is_finite()
                        || *frequency < 0.0
                        || !scroll_speed.is_finite()
                    {
                        issues.push(ParticleValidationIssue {
                            code: Code::InputInvalid.as_str().into(),
                            path: mpath,
                            message: "noise parameters must be finite with frequency >= 0".into(),
                        });
                    }
                }
                ParticleModule::Collision {
                    plane_z,
                    plane_point,
                    plane_normal,
                    restitution,
                    friction,
                    ..
                } => {
                    if plane_z.is_some_and(|z| !z.is_finite())
                        || !restitution.is_finite()
                        || !(0.0..=1.0).contains(restitution)
                        || !friction.is_finite()
                        || !(0.0..=1.0).contains(friction)
                    {
                        issues.push(ParticleValidationIssue {
                            code: Code::InputInvalid.as_str().into(),
                            path: mpath.clone(),
                            message: "collision requires finite plane_z and restitution/friction in 0..=1"
                                .into(),
                        });
                    }
                    if let Some(p) = plane_point {
                        if !p.iter().all(|v| v.is_finite()) {
                            issues.push(ParticleValidationIssue {
                                code: Code::InputInvalid.as_str().into(),
                                path: format!("{mpath}/plane_point"),
                                message: "plane_point must be finite".into(),
                            });
                        }
                    }
                    if let Some(n) = plane_normal {
                        let len2 = n[0] * n[0] + n[1] * n[1] + n[2] * n[2];
                        if !n.iter().all(|v| v.is_finite()) || len2 <= 1e-12 {
                            issues.push(ParticleValidationIssue {
                                code: Code::InputInvalid.as_str().into(),
                                path: format!("{mpath}/plane_normal"),
                                message: "plane_normal must be finite and non-zero".into(),
                            });
                        }
                    }
                }
                ParticleModule::SizeOverLife { keys } => {
                    for k in keys {
                        if !k.t.is_finite()
                            || !(0.0..=1.0).contains(&k.t)
                            || !k.value.is_finite()
                            || k.value < 0.0
                        {
                            issues.push(ParticleValidationIssue {
                                code: Code::InputInvalid.as_str().into(),
                                path: format!("{mpath}/keys"),
                                message: "size_over_life keys require t in 0..=1 and value >= 0"
                                    .into(),
                            });
                            break;
                        }
                    }
                }
                ParticleModule::ColorOverLife { keys } => {
                    for k in keys {
                        if !k.t.is_finite()
                            || !(0.0..=1.0).contains(&k.t)
                            || !k
                                .color
                                .iter()
                                .all(|c| c.is_finite() && (0.0..=1.0).contains(c))
                        {
                            issues.push(ParticleValidationIssue {
                                code: Code::InputInvalid.as_str().into(),
                                path: format!("{mpath}/keys"),
                                message:
                                    "color_over_life keys require t in 0..=1 and RGBA in 0..=1"
                                        .into(),
                            });
                            break;
                        }
                    }
                }
                ParticleModule::Kill {
                    min_z,
                    max_z,
                    box_min,
                    box_max,
                    ..
                } => {
                    if min_z.is_some_and(|v| !v.is_finite())
                        || max_z.is_some_and(|v| !v.is_finite())
                        || box_min.is_some_and(|b| !b.iter().all(|v| v.is_finite()))
                        || box_max.is_some_and(|b| !b.iter().all(|v| v.is_finite()))
                    {
                        issues.push(ParticleValidationIssue {
                            code: Code::InputInvalid.as_str().into(),
                            path: mpath,
                            message: "kill bounds must be finite".into(),
                        });
                    }
                }
            }
        }
    }

    // Check event cycles using Kahn's algorithm in deterministic BTreeMap order.
    let id_to_idx: BTreeMap<&str, usize> = emitter_ids
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i))
        .collect();
    let n = system.emitters.len();
    let mut adj: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    let mut indegree = vec![0usize; n];
    let mut self_cycle = false;

    for (target_idx, em) in system.emitters.iter().enumerate() {
        for (evi, ev) in em.events.iter().enumerate() {
            let source = match ev {
                EventSource::Collision { source_emitter, .. }
                | EventSource::Death { source_emitter, .. } => Some(source_emitter.as_str()),
                EventSource::External { .. } => None,
            };
            if let Some(src_name) = source {
                if let Some(&src_idx) = id_to_idx.get(src_name) {
                    if src_idx == target_idx {
                        self_cycle = true;
                    }
                    if adj[src_idx].insert(target_idx) {
                        indegree[target_idx] += 1;
                    }
                } else {
                    issues.push(ParticleValidationIssue {
                        code: Code::InputInvalid.as_str().into(),
                        path: format!("/emitters/{target_idx}/events/{evi}/source_emitter"),
                        message: format!(
                            "event source_emitter \"{src_name}\" does not exist in system"
                        ),
                    });
                }
            }
        }
    }

    let mut queue: VecDeque<usize> = indegree
        .iter()
        .enumerate()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(i, _)| i)
        .collect();
    let mut order = Vec::with_capacity(n);
    while let Some(u) = queue.pop_front() {
        order.push(u);
        for &v in &adj[u] {
            indegree[v] -= 1;
            if indegree[v] == 0 {
                queue.push_back(v);
            }
        }
    }

    let has_cycle = self_cycle || order.len() < n;
    if has_cycle {
        let mut cyc: Vec<&str> = indegree
            .iter()
            .enumerate()
            .filter(|&(_, &deg)| deg > 0)
            .map(|(i, _)| emitter_ids[i].as_str())
            .collect();
        if cyc.is_empty() && self_cycle {
            cyc.push("self");
        }
        issues.push(ParticleValidationIssue {
            code: Code::ParticleGraphCycle.as_str().into(),
            path: "/emitters".into(),
            message: format!(
                "particle emitter event cycle detected involving: {}",
                cyc.join(", ")
            ),
        });
    }

    // Estimate max active particles in topological order (saturating arithmetic).
    let mut per_emitter = vec![0_u64; n];
    let iter_order: Vec<usize> = if order.len() == n {
        order
    } else {
        (0..n).collect()
    };
    for &idx in &iter_order {
        let em = &system.emitters[idx];
        let active_window = match em.spawn.duration {
            Some(dur) if dur.is_finite() && dur >= 0.0 => dur.min(em.lifetime.max.max(0.0)),
            _ => em.lifetime.max.max(0.0),
        };
        let rate_est =
            if em.spawn.rate.is_finite() && em.spawn.rate > 0.0 && active_window.is_finite() {
                let prod = libm::ceil(em.spawn.rate * active_window);
                if prod >= u64::MAX as f64 {
                    u64::MAX
                } else {
                    prod.max(0.0) as u64
                }
            } else {
                0
            };
        let mut est = em.spawn.burst.saturating_add(rate_est);
        if em.spawn.on_event.is_some() {
            est = est.saturating_add(em.spawn.count.unwrap_or(1));
        }
        for ev in &em.events {
            match ev {
                EventSource::Collision {
                    source_emitter,
                    count,
                }
                | EventSource::Death {
                    source_emitter,
                    count,
                } => {
                    if let Some(&src_idx) = id_to_idx.get(source_emitter.as_str()) {
                        est = est.saturating_add(per_emitter[src_idx].saturating_mul(*count));
                    }
                }
                EventSource::External { count, .. } => {
                    est = est.saturating_add(*count);
                }
            }
        }
        per_emitter[idx] = est;
    }

    let estimated_max_particles = per_emitter.iter().copied().fold(0_u64, u64::saturating_add);
    if estimated_max_particles > effective_cap {
        issues.push(ParticleValidationIssue {
            code: Code::ParticleLimitExceeded.as_str().into(),
            path: "/emitters".into(),
            message: format!(
                "estimated max particles ({estimated_max_particles}) exceeds limit ({effective_cap})"
            ),
        });
    }

    if let Some(scene) = scene {
        if system.render.mode == ParticleRenderMode::Mesh {
            match &system.render.mesh_asset {
                None => issues.push(ParticleValidationIssue {
                    code: Code::InputInvalid.as_str().into(),
                    path: "/render/mesh_asset".into(),
                    message: "render mode \"mesh\" requires \"mesh_asset\"".into(),
                }),
                Some(mesh_id) if !scene.mesh_assets.contains_key(mesh_id) => {
                    issues.push(ParticleValidationIssue {
                        code: Code::MeshNotFound.as_str().into(),
                        path: "/render/mesh_asset".into(),
                        message: format!("render mesh asset \"{mesh_id}\" does not exist"),
                    });
                }
                Some(_) => {}
            }
        }
    }

    let gpu_supported = gpu_unsupported_reason(system).is_none();

    ParticleValidationReport {
        passed: issues.is_empty(),
        estimated_max_particles,
        max_particles: effective_cap,
        emitter_count: n,
        gpu_supported,
        issues,
    }
}

/// Returns a human-readable error if `system` uses any feature unsupported by the GPU backend.
pub fn gpu_unsupported_reason(system: &ParticleSystem) -> Option<(String, String)> {
    for (ei, em) in system.emitters.iter().enumerate() {
        if !em.events.is_empty() || em.spawn.on_event.is_some() {
            return Some((
                format!("/emitters/{ei}/events"),
                format!(
                    "emitter \"{}\" uses event triggers, which are CPU-only",
                    em.effective_id(ei)
                ),
            ));
        }
        if matches!(em.shape, EmitterShape::MeshSurface { .. }) {
            return Some((
                format!("/emitters/{ei}/shape"),
                format!(
                    "emitter \"{}\" uses mesh_surface emission, which is CPU-only",
                    em.effective_id(ei)
                ),
            ));
        }
        if em.spawn.burst > 0 && em.spawn.rate > 0.0 {
            return Some((
                format!("/emitters/{ei}/spawn"),
                format!(
                    "emitter \"{}\" combines burst and rate emission, which is CPU-only",
                    em.effective_id(ei)
                ),
            ));
        }
        let mut collision_count = 0usize;
        for (mi, module) in em.modules.iter().enumerate() {
            match module {
                ParticleModule::InitialVelocity {
                    speed_range: Some(_),
                    ..
                } => {
                    return Some((
                        format!("/emitters/{ei}/modules/{mi}/speed_range"),
                        "initial_velocity speed_range is not supported on the GPU backend".into(),
                    ));
                }
                ParticleModule::Noise { .. } => {
                    return Some((
                        format!("/emitters/{ei}/modules/{mi}"),
                        "module \"noise\" is not supported on the GPU backend".into(),
                    ));
                }
                ParticleModule::ForceField { .. } => {
                    return Some((
                        format!("/emitters/{ei}/modules/{mi}"),
                        "module \"force_field\" is not supported on the GPU backend".into(),
                    ));
                }
                ParticleModule::Kill { .. } => {
                    return Some((
                        format!("/emitters/{ei}/modules/{mi}"),
                        "module \"kill\" is not supported on the GPU backend".into(),
                    ));
                }
                ParticleModule::Collision {
                    use_scene_colliders: true,
                    ..
                } => {
                    return Some((
                        format!("/emitters/{ei}/modules/{mi}/use_scene_colliders"),
                        "scene collider collisions are not supported on the GPU backend".into(),
                    ));
                }
                ParticleModule::Collision { .. } => {
                    collision_count += 1;
                    if collision_count > 1 {
                        return Some((
                            format!("/emitters/{ei}/modules/{mi}"),
                            "multiple collision modules on one emitter are not supported on the GPU backend".into(),
                        ));
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Checks `gpu_unsupported_reason` and converts it into `Code::ParticleGpuUnsupported`.
pub fn check_gpu_supported(system: &ParticleSystem) -> Result<()> {
    if let Some((path, message)) = gpu_unsupported_reason(system) {
        return Err(Error::new(Code::ParticleGpuUnsupported, path, message)
            .hint("run sim.bake with --backend cpu, or remove CPU-only modules/shapes/events"));
    }
    Ok(())
}

/// Returns the first hard error from validating a system (used by `particle.system_set`).
pub fn check_system(system: &ParticleSystem, scene: Option<&Scene>) -> Result<()> {
    let report = validate_system(system, scene);
    if let Some(first) = report.issues.first() {
        let code = Code::from_name(&first.code).unwrap_or(Code::InputInvalid);
        return Err(Error::new(code, &first.path, &first.message));
    }
    Ok(())
}

/// Validates all authored particle systems in `scene`.
pub(crate) fn validate_scene(scene: &Scene) -> std::result::Result<(), crate::scene::SceneError> {
    for (id, system) in &scene.particle_systems {
        if id.is_empty() || id.len() > MAX_PARTICLE_ID_BYTES {
            return Err(crate::scene::SceneError(format!(
                "invalid particle system ID: {id}"
            )));
        }
        let report = validate_system(system, Some(scene));
        if let Some(issue) = report.issues.first() {
            return Err(crate::scene::SceneError(format!(
                "particle system {id}: {}",
                issue.message
            )));
        }
    }
    Ok(())
}

/// Visits entity and mesh references held by `scene.particle_systems`.
pub(crate) fn visit_references<'a>(
    scene: &'a Scene,
    mut visit: impl FnMut(Referrer<'a>, Named, &'a str),
) {
    for (id, system) in &scene.particle_systems {
        if let Some(mesh_id) = system.render.mesh_asset.as_deref() {
            visit(Referrer::ParticleSystem(id), Named::Mesh, mesh_id);
        }
        for em in &system.emitters {
            if let EmitterShape::MeshSurface { entity, mesh } = &em.shape {
                if let Some(ent_id) = entity.as_deref() {
                    visit(Referrer::ParticleSystem(id), Named::Entity, ent_id);
                }
                if let Some(mesh_id) = mesh.as_deref() {
                    visit(Referrer::ParticleSystem(id), Named::Mesh, mesh_id);
                }
            }
        }
    }
}

/// Updates entity references inside `scene.particle_systems` after entity ID renames.
pub(crate) fn rename_entity_targets(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    for system in scene.particle_systems.values_mut() {
        for em in &mut system.emitters {
            if let EmitterShape::MeshSurface {
                entity: Some(ent), ..
            } = &mut em.shape
            {
                if let Some(new_id) = renames.get(ent.as_str()) {
                    ent.clone_from(new_id);
                }
            }
        }
    }
}

/// Updates mesh references inside `scene.particle_systems` after mesh asset ID renames.
pub(crate) fn rename_mesh_targets(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    for system in scene.particle_systems.values_mut() {
        if let Some(mesh_id) = system.render.mesh_asset.as_mut() {
            if let Some(new_id) = renames.get(mesh_id.as_str()) {
                mesh_id.clone_from(new_id);
            }
        }
        for em in &mut system.emitters {
            if let EmitterShape::MeshSurface {
                mesh: Some(mesh_id),
                ..
            } = &mut em.shape
            {
                if let Some(new_id) = renames.get(mesh_id.as_str()) {
                    mesh_id.clone_from(new_id);
                }
            }
        }
    }
}
