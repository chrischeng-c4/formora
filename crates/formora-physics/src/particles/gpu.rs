//! Pure-Rust GPU job builder for particle systems (zero `wgpu` dependency).
//!
//! Actual `wgpu` compute dispatch lives in `formora-render::particles_gpu` and is registered on
//! `formora_core::operation::Registry` when `formora` is built with `--features render`.
use formora_core::operation::Result;
use formora_core::particles::{
    EmitterShape, ParticleEmitter, ParticleGpuEmitter, ParticleGpuJob, ParticleModule,
    ParticleSystem, check_gpu_supported,
};
use formora_core::sim_cache::PointCloudSample;
use std::collections::BTreeMap;

/// Build a GPU compute job for `system` at `frame` (`fps`, `seed`).
/// Returns `particle.gpu_unsupported` if any emitter uses CPU-only features.
pub fn build_gpu_job(
    system: &ParticleSystem,
    frame: u32,
    fps: f64,
    seed: u64,
) -> Result<ParticleGpuJob> {
    check_gpu_supported(system)?;
    let t = (frame as f64) / fps;
    let mut emitters = Vec::new();
    for (ei, em) in system.emitters.iter().enumerate() {
        if em.spawn.burst > 0 {
            let count = em.spawn.burst.min(u32::MAX as u64) as u32;
            emitters.push(pack_emitter(ei as u32, em, count, true));
        }
        if em.spawn.rate > 0.0 && t >= em.spawn.start_time {
            let elapsed = match em.spawn.duration {
                Some(dur) => (t - em.spawn.start_time).min(dur),
                None => t - em.spawn.start_time,
            };
            let count = libm::floor(em.spawn.rate * elapsed).max(0.0);
            let count = count.min(u32::MAX as f64) as u32;
            if count > 0 {
                emitters.push(pack_emitter(ei as u32, em, count, false));
            }
        }
    }
    Ok(ParticleGpuJob {
        seed,
        frame,
        fps,
        emitters,
    })
}

fn pack_emitter(
    emitter_idx: u32,
    em: &ParticleEmitter,
    particle_count: u32,
    is_burst: bool,
) -> ParticleGpuEmitter {
    let (shape_kind, shape_surface_only, shape_center, shape_extents) = match &em.shape {
        EmitterShape::Point { offset } => (0, false, to_f32_3(*offset), [0.0; 3]),
        EmitterShape::Box {
            center,
            half_extents,
            surface_only,
        } => (1, *surface_only, to_f32_3(*center), to_f32_3(*half_extents)),
        EmitterShape::Sphere {
            center,
            radius,
            surface_only,
        } => (
            2,
            *surface_only,
            to_f32_3(*center),
            [*radius as f32, 0.0, 0.0],
        ),
        EmitterShape::MeshSurface { .. } => (0, false, [0.0; 3], [0.0; 3]),
    };

    let mut base_velocity = [0.0_f32; 3];
    let mut velocity_spread = [0.0_f32; 3];
    let mut gravity = [0.0_f32; 3];
    let mut drag = 0.0_f32;
    let mut has_plane_collision = false;
    let mut plane_point = [0.0_f32; 3];
    let mut plane_normal = [0.0_f32, 0.0, 1.0];
    let mut restitution = 0.0_f32;
    let mut friction = 0.0_f32;
    let mut size_over_life = Vec::new();
    let mut color_over_life = Vec::new();

    for module in &em.modules {
        match module {
            ParticleModule::InitialVelocity {
                velocity, spread, ..
            } => {
                base_velocity = [
                    base_velocity[0] + velocity[0] as f32,
                    base_velocity[1] + velocity[1] as f32,
                    base_velocity[2] + velocity[2] as f32,
                ];
                velocity_spread = [
                    velocity_spread[0] + spread[0] as f32,
                    velocity_spread[1] + spread[1] as f32,
                    velocity_spread[2] + spread[2] as f32,
                ];
            }
            ParticleModule::Gravity { acceleration } => {
                gravity = [
                    gravity[0] + acceleration[0] as f32,
                    gravity[1] + acceleration[1] as f32,
                    gravity[2] + acceleration[2] as f32,
                ];
            }
            ParticleModule::Drag { coefficient } => {
                drag += *coefficient as f32;
            }
            ParticleModule::Collision {
                plane_z,
                plane_point: pp,
                plane_normal: pn,
                restitution: rest,
                friction: fric,
                ..
            } => {
                has_plane_collision = true;
                if let (Some(p), Some(n)) = (pp, pn) {
                    let len = libm::sqrt(n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).max(1e-12);
                    plane_point = to_f32_3(*p);
                    plane_normal = [
                        (n[0] / len) as f32,
                        (n[1] / len) as f32,
                        (n[2] / len) as f32,
                    ];
                } else {
                    let z = plane_z.unwrap_or(0.0);
                    plane_point = [0.0, 0.0, z as f32];
                    plane_normal = [0.0, 0.0, 1.0];
                }
                restitution = *rest as f32;
                friction = *fric as f32;
            }
            ParticleModule::SizeOverLife { keys } => {
                size_over_life = keys.iter().map(|k| [k.t as f32, k.value as f32]).collect();
                size_over_life.sort_by(|a, b| a[0].total_cmp(&b[0]));
            }
            ParticleModule::ColorOverLife { keys } => {
                color_over_life = keys
                    .iter()
                    .map(|k| {
                        (
                            k.t as f32,
                            [
                                k.color[0] as f32,
                                k.color[1] as f32,
                                k.color[2] as f32,
                                k.color[3] as f32,
                            ],
                        )
                    })
                    .collect();
                color_over_life.sort_by(|a, b| a.0.total_cmp(&b.0));
            }
            ParticleModule::ForceField { .. }
            | ParticleModule::Noise { .. }
            | ParticleModule::Kill { .. } => {}
        }
    }

    ParticleGpuEmitter {
        emitter_idx,
        particle_count,
        spawn_start_time: em.spawn.start_time as f32,
        spawn_rate: em.spawn.rate as f32,
        burst_time: em.spawn.burst_time as f32,
        is_burst,
        life_min: em.lifetime.min as f32,
        life_max: em.lifetime.max as f32,
        shape_kind,
        shape_surface_only,
        shape_center,
        shape_extents,
        base_velocity,
        velocity_spread,
        gravity,
        drag,
        has_plane_collision,
        plane_point,
        plane_normal,
        restitution,
        friction,
        base_size: em.size as f32,
        base_color: [
            em.color[0] as f32,
            em.color[1] as f32,
            em.color[2] as f32,
            em.color[3] as f32,
        ],
        size_over_life,
        color_over_life,
    }
}

fn to_f32_3(v: [f64; 3]) -> [f32; 3] {
    [v[0] as f32, v[1] as f32, v[2] as f32]
}

/// Evaluates `system` on the registered GPU runner and converts output into a [`PointCloudSample`].
pub fn run_gpu_frame(
    system_id: &str,
    system: &ParticleSystem,
    frame: u32,
    fps: f64,
    seed: u64,
    runner: formora_core::particles::ParticleGpuRunner,
) -> Result<(String, PointCloudSample)> {
    let job = build_gpu_job(system, frame, fps, seed)?;
    let out = runner(&job)?;
    let mut positions = Vec::with_capacity(out.len());
    let mut velocities = Vec::with_capacity(out.len());
    let mut radii = Vec::with_capacity(out.len());
    for p in out {
        if !p.alive {
            continue;
        }
        positions.push([
            p.position[0] as f64,
            p.position[1] as f64,
            p.position[2] as f64,
        ]);
        velocities.push([
            p.velocity[0] as f64,
            p.velocity[1] as f64,
            p.velocity[2] as f64,
        ]);
        radii.push(p.size as f64);
    }
    Ok((
        system_id.to_owned(),
        PointCloudSample {
            positions,
            velocities: Some(velocities),
            radii: Some(radii),
        },
    ))
}

/// Evaluates multiple particle systems on the GPU runner for a single frame.
pub fn run_gpu_systems_frame(
    systems: &BTreeMap<String, ParticleSystem>,
    frame: u32,
    fps: f64,
    seed: u64,
    runner: formora_core::particles::ParticleGpuRunner,
) -> Result<BTreeMap<String, PointCloudSample>> {
    let mut clouds = BTreeMap::new();
    for (id, sys) in systems {
        let (k, sample) = run_gpu_frame(id, sys, frame, fps, seed, runner)?;
        clouds.insert(k, sample);
    }
    Ok(clouds)
}
