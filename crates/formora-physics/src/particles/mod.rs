//! Particle system operations (`particle.system_set`, `particle.validate`, `particle.query`)
//! and simulation/cache integration. See `docs/particles.md`.
pub mod gpu;
pub mod sim;

use formora_core::error::{Code, Error};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::particles::{
    DEFAULT_PARTICLE_FPS, EvaluatedParticle, ParticleSystem, ParticleValidationReport,
    check_particle_id, check_system, parse_system_value, validate_graph_value, validate_system,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Register `particle.system_set`, `particle.validate`, and `particle.query`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let sample_sys = (
        "particle.system_set",
        json!({
            "id": "dust",
            "emitters": [{
                "spawn": { "burst": 100 },
                "shape": { "type": "sphere", "radius": 0.5 },
                "lifetime": [1.0, 3.0],
                "modules": [{ "type": "gravity" }]
            }]
        }),
    );

    for op in [
        Operation::edit(
            "particle.system_set",
            "Create, replace, or remove a particle system JSON graph",
            system_set,
        )
        .example(json!({
            "id": "dust",
            "emitters": [{
                "spawn": { "burst": 500 },
                "shape": { "type": "sphere", "radius": 0.5 },
                "lifetime": [1.0, 3.0],
                "modules": [
                    { "type": "gravity" },
                    { "type": "drag", "coefficient": 1.5 }
                ]
            }]
        })),
        Operation::query(
            "particle.validate",
            "Validate a particle system graph and report issues and estimated max particles",
            validate,
        )
        .example_after([sample_sys.clone()], json!({ "system": "dust" })),
        Operation::query(
            "particle.query",
            "Query particle count, bounds, mean velocity, and paged samples at a frame and seed",
            query,
        )
        .example_after(
            [sample_sys],
            json!({ "system": "dust", "frame": 10, "seed": 7 }),
        ),
    ] {
        registry.add(op)?;
    }
    Ok(())
}

// ---- particle.system_set ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ParticleSystemSet {
    /// Particle system identifier.
    id: String,
    /// Emitters in this particle system (omit when `remove` is true).
    #[serde(default)]
    emitters: Option<Value>,
    /// Optional cap on particles per system (at most 1,000,000).
    #[serde(default)]
    max_particles: Option<u64>,
    /// Optional render settings (`mode`: point | billboard | mesh, optional `mesh_asset`).
    #[serde(default)]
    render: Option<Value>,
    /// Set true to delete the particle system.
    #[serde(default)]
    remove: bool,
}

#[derive(Serialize, JsonSchema)]
struct ParticleSystemSetOutput {
    id: String,
    removed: bool,
    emitter_count: usize,
    estimated_max_particles: u64,
    gpu_supported: bool,
}

fn system_set(cx: &mut EditContext, input: ParticleSystemSet) -> Result<ParticleSystemSetOutput> {
    check_particle_id(&input.id, "/id")?;
    if input.remove {
        cx.scene_mut()
            .particle_systems
            .remove(&input.id)
            .ok_or_else(|| {
                Error::new(
                    Code::ParticleNotFound,
                    "/id",
                    format!("particle system \"{}\" does not exist", input.id),
                )
            })?;
        return Ok(ParticleSystemSetOutput {
            id: input.id,
            removed: true,
            emitter_count: 0,
            estimated_max_particles: 0,
            gpu_supported: true,
        });
    }

    let mut raw = serde_json::Map::new();
    let emitters = input.emitters.ok_or_else(|| {
        Error::new(
            Code::InputInvalid,
            "/emitters",
            "emitters array is required unless remove is true",
        )
    })?;
    raw.insert("emitters".into(), emitters);
    if let Some(m) = input.max_particles {
        raw.insert("max_particles".into(), json!(m));
    }
    if let Some(r) = input.render {
        raw.insert("render".into(), r);
    }

    let system: ParticleSystem = parse_system_value(&Value::Object(raw), "")?;
    check_system(&system, Some(cx.scene()))?;
    let report = validate_system(&system, Some(cx.scene()));

    cx.scene_mut()
        .particle_systems
        .insert(input.id.clone(), system);

    Ok(ParticleSystemSetOutput {
        id: input.id,
        removed: false,
        emitter_count: report.emitter_count,
        estimated_max_particles: report.estimated_max_particles,
        gpu_supported: report.gpu_supported,
    })
}

// ---- particle.validate ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ParticleValidate {
    /// Stored particle system ID to validate.
    #[serde(default)]
    system: Option<String>,
    /// Optional inline particle graph JSON to validate without storing it.
    #[serde(default)]
    graph: Option<Value>,
}

fn validate(cx: &mut QueryContext, input: ParticleValidate) -> Result<ParticleValidationReport> {
    if let Some(graph) = &input.graph {
        return Ok(validate_graph_value(graph));
    }
    let id = input.system.as_deref().ok_or_else(|| {
        Error::new(
            Code::InputInvalid,
            "/system",
            "provide either \"system\" or \"graph\"",
        )
    })?;
    check_particle_id(id, "/system")?;
    let scene = cx.scene()?;
    let system = scene.particle_systems.get(id).ok_or_else(|| {
        Error::new(
            Code::ParticleNotFound,
            "/system",
            format!("particle system \"{id}\" does not exist"),
        )
    })?;
    Ok(validate_system(system, Some(scene)))
}

// ---- particle.query ----

fn default_fps() -> f64 {
    DEFAULT_PARTICLE_FPS
}
fn default_limit() -> usize {
    100
}
fn default_threads() -> usize {
    1
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ParticleQuery {
    /// Particle system ID to evaluate.
    system: String,
    /// Frame number to evaluate (0-indexed; time = frame / fps).
    frame: u32,
    /// Explicit RNG seed (default `0`).
    #[serde(default)]
    seed: u64,
    /// Frame rate in Hz (default `60.0`).
    #[serde(default = "default_fps")]
    fps: f64,
    /// Pagination offset into the active particles list (default `0`).
    #[serde(default)]
    offset: usize,
    /// Maximum number of samples returned (default `100`).
    #[serde(default = "default_limit")]
    limit: usize,
    /// Worker thread count (`1..=64`, default `1`). Output is thread-count-independent.
    #[serde(default = "default_threads")]
    threads: usize,
    /// Optional external event channels mapping channel name to world-space trigger positions.
    #[serde(default)]
    external_events: BTreeMap<String, Vec<[f64; 3]>>,
}

#[derive(Serialize, JsonSchema)]
struct ParticleQueryOutput {
    system: String,
    frame: u32,
    time_seconds: f64,
    seed: u64,
    count: usize,
    bounds: Option<[[f64; 3]; 2]>,
    mean_position: Option<[f64; 3]>,
    mean_velocity: Option<[f64; 3]>,
    total: usize,
    offset: usize,
    limit: usize,
    samples: Vec<EvaluatedParticle>,
}

fn query(cx: &mut QueryContext, input: ParticleQuery) -> Result<ParticleQueryOutput> {
    check_particle_id(&input.system, "/system")?;
    if !input.fps.is_finite() || input.fps <= 0.0 || input.fps > 1000.0 {
        return Err(Error::new(
            Code::InputInvalid,
            "/fps",
            "fps must be finite and in (0, 1000]",
        ));
    }
    let scene = cx.scene()?;
    let system = scene.particle_systems.get(&input.system).ok_or_else(|| {
        Error::new(
            Code::ParticleNotFound,
            "/system",
            format!("particle system \"{}\" does not exist", input.system),
        )
    })?;
    let evaluated = cx.registry().evaluate(scene)?;
    let opts = sim::ParticleSimOptions {
        seed: input.seed,
        frame: input.frame,
        fps: input.fps,
        threads: input.threads.clamp(1, 64),
        external_events: input.external_events,
        timed_external_events: BTreeMap::new(),
    };
    let particles = sim::evaluate_system(system, &opts, Some(scene), Some(&evaluated));
    let count = particles.len();
    let (bounds, mean_position, mean_velocity) = summarize(&particles);
    let start = input.offset.min(count);
    let end = start.saturating_add(input.limit).min(count);

    Ok(ParticleQueryOutput {
        system: input.system,
        frame: input.frame,
        time_seconds: (input.frame as f64) / input.fps,
        seed: input.seed,
        count,
        bounds,
        mean_position,
        mean_velocity,
        total: count,
        offset: input.offset,
        limit: input.limit,
        samples: particles[start..end].to_vec(),
    })
}

#[allow(clippy::type_complexity)]
fn summarize(
    particles: &[EvaluatedParticle],
) -> (Option<[[f64; 3]; 2]>, Option<[f64; 3]>, Option<[f64; 3]>) {
    if particles.is_empty() {
        return (None, None, None);
    }
    let mut bmin = particles[0].position;
    let mut bmax = particles[0].position;
    let mut sum_p = [0.0_f64; 3];
    let mut sum_v = [0.0_f64; 3];
    for p in particles {
        for i in 0..3 {
            bmin[i] = bmin[i].min(p.position[i]);
            bmax[i] = bmax[i].max(p.position[i]);
            sum_p[i] += p.position[i];
            sum_v[i] += p.velocity[i];
        }
    }
    let inv = 1.0 / (particles.len() as f64);
    (
        Some([bmin, bmax]),
        Some([sum_p[0] * inv, sum_p[1] * inv, sum_p[2] * inv]),
        Some([sum_v[0] * inv, sum_v[1] * inv, sum_v[2] * inv]),
    )
}
