//! Deterministic counter-based CPU particle simulation.
//!
//! Uses pure 32-bit integer mixing (mirrored identically in the WGSL compute shader) and `libm`
//! transcendental math so results are independent of thread count and OS math libraries.
use formora_core::evaluated::EvaluatedScene;
use formora_core::particles::{
    ColorKey, EmitterShape, EvaluatedParticle, EventSource, ForceFieldKind, MAX_PARTICLES,
    ParticleEmitter, ParticleModule, ParticleSystem, ScalarKey,
};
use formora_core::physics::PhysicsShape;
use formora_core::scene::Scene;
use formora_mesh::surfaces::Surfaces;
use glam::{DMat4, DQuat, DVec3};
use std::collections::{BTreeMap, VecDeque};
use std::f64::consts::TAU;

/// Usage slots for the counter-based RNG key `(seed, emitter_idx, particle_seq, usage)`.
pub const USAGE_LIFETIME: u32 = 0;
pub const USAGE_POS_X: u32 = 1;
pub const USAGE_POS_Y: u32 = 2;
pub const USAGE_POS_Z: u32 = 3;
pub const USAGE_VEL_X: u32 = 4;
pub const USAGE_VEL_Y: u32 = 5;
pub const USAGE_VEL_Z: u32 = 6;
pub const USAGE_SPEED: u32 = 7;
pub const USAGE_TRI: u32 = 8;
pub const USAGE_BARY_U: u32 = 9;
pub const USAGE_BARY_V: u32 = 10;

/// Pure 32-bit mixing helper (shared bit-for-bit with WGSL compute shader).
#[inline]
fn mix32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    x
}

/// Deterministic counter-based RNG returning a uniform `u32`.
/// Keyed strictly on `(seed, emitter_idx, particle_seq, usage)`.
#[inline]
pub fn rng_u32(seed: u64, emitter_idx: u32, particle_seq: u64, usage: u32) -> u32 {
    let mut h = mix32((seed as u32) ^ 0xA511_E9B3);
    h = mix32(h ^ ((seed >> 32) as u32).wrapping_mul(0x63D8_3595));
    h = mix32(h ^ emitter_idx.wrapping_mul(0x9E37_79B9));
    h = mix32(h ^ (particle_seq as u32).wrapping_mul(0x85EB_CA6B));
    h = mix32(h ^ ((particle_seq >> 32) as u32).wrapping_mul(0xC2B2_AE35));
    h = mix32(h ^ usage.wrapping_mul(0x27D4_EB2F));
    h
}

/// Deterministic uniform float in `[0.0, 1.0)`.
#[inline]
pub fn rng_f64(seed: u64, emitter_idx: u32, particle_seq: u64, usage: u32) -> f64 {
    let bits = rng_u32(seed, emitter_idx, particle_seq, usage) >> 8; // 24 bits exact in f32 & f64
    (bits as f64) * (1.0 / 16_777_216.0)
}

/// Deterministic uniform float in `[min, max]`.
#[inline]
fn rng_range(
    seed: u64,
    emitter_idx: u32,
    particle_seq: u64,
    usage: u32,
    min: f64,
    max: f64,
) -> f64 {
    min + (max - min) * rng_f64(seed, emitter_idx, particle_seq, usage)
}

/// Scene rigid-body collider converted into world space for particle collision.
#[derive(Debug, Clone)]
pub struct SceneCollider {
    world_to_local: DMat4,
    local_to_world: DMat4,
    shape: SceneColliderShape,
}

#[derive(Debug, Clone)]
enum SceneColliderShape {
    Sphere { radius: f64 },
    Box { half_extents: [f64; 3] },
    Capsule { radius: f64, half_height: f64 },
    Cylinder { radius: f64, half_height: f64 },
}

/// Extracts supported primitive colliders (`0.5-01`) from `scene` using `evaluated` world poses.
pub fn extract_scene_colliders(scene: &Scene, evaluated: &EvaluatedScene) -> Vec<SceneCollider> {
    let mut out = Vec::new();
    for (id, col) in &scene.physics_colliders {
        if col.sensor {
            continue;
        }
        let shape = match &col.shape {
            PhysicsShape::Sphere { radius } => SceneColliderShape::Sphere { radius: *radius },
            PhysicsShape::Box { half_extents } => SceneColliderShape::Box {
                half_extents: *half_extents,
            },
            PhysicsShape::Capsule {
                radius,
                half_height,
            } => SceneColliderShape::Capsule {
                radius: *radius,
                half_height: *half_height,
            },
            PhysicsShape::Cylinder {
                radius,
                half_height,
            } => SceneColliderShape::Cylinder {
                radius: *radius,
                half_height: *half_height,
            },
            PhysicsShape::ConvexHull { .. } | PhysicsShape::Trimesh { .. } => continue,
        };
        let Some(element) = evaluated.elements.get(id) else {
            continue;
        };
        let local_rot = DQuat::from_xyzw(
            col.rotation[0],
            col.rotation[1],
            col.rotation[2],
            col.rotation[3],
        );
        let norm_rot = if local_rot.is_finite() && local_rot.length_squared() > 0.0 {
            local_rot.normalize()
        } else {
            DQuat::IDENTITY
        };
        let col_local = DMat4::from_rotation_translation(norm_rot, DVec3::from_array(col.position));
        let local_to_world = element.world_matrix() * col_local;
        let det = local_to_world.determinant();
        if !det.is_finite() || det.abs() < 1e-12 {
            continue;
        }
        out.push(SceneCollider {
            world_to_local: local_to_world.inverse(),
            local_to_world,
            shape,
        });
    }
    out
}

/// Precomputed world-space triangles + CDF for area-weighted `mesh_surface` emission.
#[derive(Debug, Clone)]
pub struct MeshSampler {
    tris: Vec<[DVec3; 3]>,
    cdf: Vec<f64>,
    total_area: f64,
}

impl MeshSampler {
    fn from_scene(
        scene: &Scene,
        evaluated: &EvaluatedScene,
        entity_id: Option<&str>,
        mesh_id: Option<&str>,
    ) -> Option<Self> {
        let mut surfaces = Surfaces::new(scene);
        let mut tris = Vec::new();
        let mut cdf = Vec::new();
        let mut total = 0.0;

        let (geom, xform) = if let Some(eid) = entity_id {
            let elem = evaluated.elements.get(eid)?;
            let formora_core::scene::EntityKind::Mesh { geometry, .. } = &elem.content else {
                return None;
            };
            (geometry.clone(), elem.world_matrix())
        } else if let Some(mid) = mesh_id {
            (
                formora_core::scene::Geometry::Asset { id: mid.to_owned() },
                DMat4::IDENTITY,
            )
        } else {
            return None;
        };

        let raw_tris = surfaces.triangles(&geom).ok()?;
        for t in raw_tris.iter() {
            let p0 = xform.transform_point3(t.points[0]);
            let p1 = xform.transform_point3(t.points[1]);
            let p2 = xform.transform_point3(t.points[2]);
            let area = 0.5 * (p1 - p0).cross(p2 - p0).length();
            if area > 1e-15 && area.is_finite() {
                total += area;
                tris.push([p0, p1, p2]);
                cdf.push(total);
            }
        }
        if tris.is_empty() || total <= 0.0 {
            return None;
        }
        Some(Self {
            tris,
            cdf,
            total_area: total,
        })
    }

    fn sample(&self, u_tri: f64, u_bary: f64, v_bary: f64) -> [f64; 3] {
        let target = u_tri * self.total_area;
        let idx = self
            .cdf
            .partition_point(|&c| c < target)
            .min(self.tris.len() - 1);
        let tri = self.tris[idx];
        let sq = libm::sqrt(u_bary.max(0.0));
        let b0 = 1.0 - sq;
        let b1 = sq * (1.0 - v_bary);
        let b2 = sq * v_bary;
        let p = tri[0] * b0 + tri[1] * b1 + tri[2] * b2;
        p.to_array()
    }
}

/// Recorded particle lifecycle event emitted during simulation (used to trigger child emitters).
#[derive(Debug, Clone)]
struct SimEvent {
    position: [f64; 3],
    time: f64,
}

/// Spawn task describing one particle to integrate.
#[derive(Debug, Clone)]
struct SpawnTask {
    seq: u64,
    spawn_time: f64,
    origin_override: Option<[f64; 3]>,
}

/// Output of simulating one particle over its lifetime up to `target_time`.
#[derive(Debug, Clone)]
struct SimulatedOutcome {
    alive: Option<EvaluatedParticle>,
    collisions: Vec<SimEvent>,
    death: Option<SimEvent>,
}

/// Timed external event forwarded from another simulation solver (e.g. fracture breaks).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExternalParticleEvent {
    pub position: [f64; 3],
    pub time: f64,
}

/// Options controlling deterministic CPU particle simulation.
#[derive(Debug, Clone)]
pub struct ParticleSimOptions {
    pub seed: u64,
    pub frame: u32,
    pub fps: f64,
    pub threads: usize,
    pub external_events: BTreeMap<String, Vec<[f64; 3]>>,
    pub timed_external_events: BTreeMap<String, Vec<ExternalParticleEvent>>,
}

impl Default for ParticleSimOptions {
    fn default() -> Self {
        Self {
            seed: 0,
            frame: 0,
            fps: 60.0,
            threads: 1,
            external_events: BTreeMap::new(),
            timed_external_events: BTreeMap::new(),
        }
    }
}

/// Evaluate a [`ParticleSystem`] deterministically at `opts.frame` (`t = frame / fps`).
/// Splitting across `1` vs `N` threads yields bit-identical particle lists.
pub fn evaluate_system(
    system: &ParticleSystem,
    opts: &ParticleSimOptions,
    scene: Option<&Scene>,
    evaluated: Option<&EvaluatedScene>,
) -> Vec<EvaluatedParticle> {
    let target_time = (opts.frame as f64) / opts.fps;
    let dt = 1.0 / opts.fps;
    let threads = opts.threads.clamp(1, 64);

    let scene_colliders = match (scene, evaluated) {
        (Some(s), Some(e)) => extract_scene_colliders(s, e),
        _ => Vec::new(),
    };

    let n = system.emitters.len();
    let emitter_ids: Vec<String> = system
        .emitters
        .iter()
        .enumerate()
        .map(|(i, em)| em.effective_id(i))
        .collect();
    let id_to_idx: BTreeMap<&str, usize> = emitter_ids
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i))
        .collect();

    // Precompute mesh samplers for mesh_surface emitters.
    let samplers: Vec<Option<MeshSampler>> = system
        .emitters
        .iter()
        .map(|em| match (&em.shape, scene, evaluated) {
            (EmitterShape::MeshSurface { entity, mesh }, Some(s), Some(e)) => {
                MeshSampler::from_scene(s, e, entity.as_deref(), mesh.as_deref())
            }
            _ => None,
        })
        .collect();

    // Topological order so event-triggered child emitters run after their parent emitters.
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    for (ti, em) in system.emitters.iter().enumerate() {
        for ev in &em.events {
            let src = match ev {
                EventSource::Collision { source_emitter, .. }
                | EventSource::Death { source_emitter, .. } => {
                    id_to_idx.get(source_emitter.as_str()).copied()
                }
                EventSource::External { .. } => None,
            };
            if let Some(si) = src {
                if si != ti && !adj[si].contains(&ti) {
                    adj[si].push(ti);
                    indeg[ti] += 1;
                }
            }
        }
    }
    let mut queue: VecDeque<usize> = indeg
        .iter()
        .enumerate()
        .filter(|&(_, &d)| d == 0)
        .map(|(i, _)| i)
        .collect();
    let mut topo = Vec::with_capacity(n);
    while let Some(u) = queue.pop_front() {
        topo.push(u);
        for &v in &adj[u] {
            indeg[v] -= 1;
            if indeg[v] == 0 {
                queue.push_back(v);
            }
        }
    }
    if topo.len() < n {
        topo = (0..n).collect();
    }

    let mut collisions_by_emitter: Vec<Vec<SimEvent>> = vec![Vec::new(); n];
    let mut deaths_by_emitter: Vec<Vec<SimEvent>> = vec![Vec::new(); n];
    let mut all_alive: Vec<EvaluatedParticle> = Vec::new();
    let max_cap = system
        .max_particles
        .unwrap_or(MAX_PARTICLES)
        .min(MAX_PARTICLES) as usize;

    for ei in topo {
        let em = &system.emitters[ei];
        let eid = &emitter_ids[ei];
        let has_col_listeners = !adj[ei].is_empty()
            && adj[ei].iter().any(|&ti| {
                system.emitters[ti].events.iter().any(|ev| {
                    matches!(ev, EventSource::Collision { source_emitter, .. } if source_emitter == eid)
                })
            });
        let has_death_listeners = !adj[ei].is_empty()
            && adj[ei].iter().any(|&ti| {
                system.emitters[ti].events.iter().any(|ev| {
                    matches!(ev, EventSource::Death { source_emitter, .. } if source_emitter == eid)
                })
            });

        let mut tasks = Vec::new();
        let mut seq_counter = 0_u64;

        // Burst particles.
        if em.spawn.burst > 0 && target_time >= em.spawn.burst_time {
            for _ in 0..em.spawn.burst {
                if tasks.len() >= max_cap {
                    break;
                }
                tasks.push(SpawnTask {
                    seq: seq_counter,
                    spawn_time: em.spawn.burst_time,
                    origin_override: None,
                });
                seq_counter += 1;
            }
        }

        // Rate particles.
        if em.spawn.rate > 0.0 && target_time >= em.spawn.start_time {
            let max_elapsed = match em.spawn.duration {
                Some(dur) => (target_time - em.spawn.start_time).min(dur),
                None => target_time - em.spawn.start_time,
            };
            let total_spawned = libm::floor(em.spawn.rate * max_elapsed).max(0.0) as u64;
            // Skip rate particles that are already guaranteed dead before target_time (when no event listeners).
            let first_live =
                if !has_col_listeners && !has_death_listeners && em.lifetime.max.is_finite() {
                    let oldest_time =
                        (target_time - em.lifetime.max - em.spawn.start_time).max(0.0);
                    libm::floor(em.spawn.rate * oldest_time).max(0.0) as u64
                } else {
                    0
                };
            let start_i = first_live.min(total_spawned);
            for i in start_i..total_spawned {
                if tasks.len() >= max_cap {
                    break;
                }
                let t_spawn = em.spawn.start_time + (i as f64) / em.spawn.rate;
                tasks.push(SpawnTask {
                    seq: seq_counter.wrapping_add(i),
                    spawn_time: t_spawn,
                    origin_override: None,
                });
            }
            seq_counter = seq_counter.saturating_add(total_spawned);
        }

        // Event-triggered particles (in deterministic parent order).
        for ev in &em.events {
            match ev {
                EventSource::Collision {
                    source_emitter,
                    count,
                } => {
                    if let Some(&si) = id_to_idx.get(source_emitter.as_str()) {
                        for src_ev in &collisions_by_emitter[si] {
                            for _ in 0..*count {
                                if tasks.len() >= max_cap {
                                    break;
                                }
                                tasks.push(SpawnTask {
                                    seq: seq_counter,
                                    spawn_time: src_ev.time,
                                    origin_override: Some(src_ev.position),
                                });
                                seq_counter += 1;
                            }
                        }
                    }
                }
                EventSource::Death {
                    source_emitter,
                    count,
                } => {
                    if let Some(&si) = id_to_idx.get(source_emitter.as_str()) {
                        for src_ev in &deaths_by_emitter[si] {
                            for _ in 0..*count {
                                if tasks.len() >= max_cap {
                                    break;
                                }
                                tasks.push(SpawnTask {
                                    seq: seq_counter,
                                    spawn_time: src_ev.time,
                                    origin_override: Some(src_ev.position),
                                });
                                seq_counter += 1;
                            }
                        }
                    }
                }
                EventSource::External { channel, count } => {
                    if let Some(positions) = opts.external_events.get(channel) {
                        for pos in positions {
                            for _ in 0..*count {
                                if tasks.len() >= max_cap {
                                    break;
                                }
                                tasks.push(SpawnTask {
                                    seq: seq_counter,
                                    spawn_time: em.spawn.start_time,
                                    origin_override: Some(*pos),
                                });
                                seq_counter += 1;
                            }
                        }
                    }
                    if let Some(events) = opts.timed_external_events.get(channel) {
                        for ev in events {
                            if ev.time <= target_time + 1e-12 {
                                for _ in 0..*count {
                                    if tasks.len() >= max_cap {
                                        break;
                                    }
                                    tasks.push(SpawnTask {
                                        seq: seq_counter,
                                        spawn_time: ev.time,
                                        origin_override: Some(ev.position),
                                    });
                                    seq_counter += 1;
                                }
                            }
                        }
                    }
                }
            }
        }

        // `spawn.on_event` shorthand (equivalent to `EventSource::External`).
        if let Some(channel) = &em.spawn.on_event {
            let count = em.spawn.count.unwrap_or(1);
            if let Some(positions) = opts.external_events.get(channel) {
                for pos in positions {
                    for _ in 0..count {
                        if tasks.len() >= max_cap {
                            break;
                        }
                        tasks.push(SpawnTask {
                            seq: seq_counter,
                            spawn_time: em.spawn.start_time,
                            origin_override: Some(*pos),
                        });
                        seq_counter += 1;
                    }
                }
            }
            if let Some(events) = opts.timed_external_events.get(channel) {
                for ev in events {
                    if ev.time <= target_time + 1e-12 {
                        for _ in 0..count {
                            if tasks.len() >= max_cap {
                                break;
                            }
                            tasks.push(SpawnTask {
                                seq: seq_counter,
                                spawn_time: ev.time,
                                origin_override: Some(ev.position),
                            });
                            seq_counter += 1;
                        }
                    }
                }
            }
        }

        if tasks.is_empty() {
            continue;
        }

        let sampler_ref = samplers[ei].as_ref();
        let outcomes: Vec<SimulatedOutcome> = if threads <= 1 || tasks.len() < 64 {
            tasks
                .iter()
                .map(|task| {
                    simulate_one(
                        opts.seed,
                        ei as u32,
                        eid,
                        em,
                        task,
                        target_time,
                        dt,
                        sampler_ref,
                        &scene_colliders,
                        has_col_listeners,
                        has_death_listeners,
                    )
                })
                .collect()
        } else {
            let chunk_size = tasks.len().div_ceil(threads);
            let mut results: Vec<Vec<SimulatedOutcome>> = Vec::new();
            std::thread::scope(|scope| {
                let handles: Vec<_> = tasks
                    .chunks(chunk_size)
                    .map(|chunk| {
                        let colliders_ref = &scene_colliders;
                        scope.spawn(move || {
                            chunk
                                .iter()
                                .map(|task| {
                                    simulate_one(
                                        opts.seed,
                                        ei as u32,
                                        eid,
                                        em,
                                        task,
                                        target_time,
                                        dt,
                                        sampler_ref,
                                        colliders_ref,
                                        has_col_listeners,
                                        has_death_listeners,
                                    )
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                for h in handles {
                    if let Ok(part) = h.join() {
                        results.push(part);
                    }
                }
            });
            results.into_iter().flatten().collect()
        };

        for out in outcomes {
            if let Some(p) = out.alive {
                if all_alive.len() < max_cap {
                    all_alive.push(p);
                }
            }
            if has_col_listeners {
                collisions_by_emitter[ei].extend(out.collisions);
            }
            if has_death_listeners {
                if let Some(d) = out.death {
                    deaths_by_emitter[ei].push(d);
                }
            }
        }
    }

    all_alive
}

#[allow(clippy::too_many_arguments)]
fn simulate_one(
    seed: u64,
    emitter_idx: u32,
    emitter_id: &str,
    em: &ParticleEmitter,
    task: &SpawnTask,
    target_time: f64,
    dt: f64,
    mesh_sampler: Option<&MeshSampler>,
    scene_colliders: &[SceneCollider],
    record_collisions: bool,
    record_death: bool,
) -> SimulatedOutcome {
    let lifetime = rng_range(
        seed,
        emitter_idx,
        task.seq,
        USAGE_LIFETIME,
        em.lifetime.min,
        em.lifetime.max,
    );
    let age_at_target = target_time - task.spawn_time;
    if age_at_target < 0.0 {
        return SimulatedOutcome {
            alive: None,
            collisions: Vec::new(),
            death: None,
        };
    }

    // Initial position from emitter shape (or event origin + local shape offset).
    let mut pos = match task.origin_override {
        Some(p) => match &em.shape {
            EmitterShape::MeshSurface { .. } => p,
            _ => {
                let offset = sample_shape(seed, emitter_idx, task.seq, &em.shape, mesh_sampler);
                [p[0] + offset[0], p[1] + offset[1], p[2] + offset[2]]
            }
        },
        None => sample_shape(seed, emitter_idx, task.seq, &em.shape, mesh_sampler),
    };

    // Initial velocity from InitialVelocity modules.
    let mut vel = [0.0_f64; 3];
    for module in &em.modules {
        if let ParticleModule::InitialVelocity {
            velocity,
            spread,
            speed_range,
        } = module
        {
            let rx = rng_range(
                seed,
                emitter_idx,
                task.seq,
                USAGE_VEL_X,
                -spread[0],
                spread[0],
            );
            let ry = rng_range(
                seed,
                emitter_idx,
                task.seq,
                USAGE_VEL_Y,
                -spread[1],
                spread[1],
            );
            let rz = rng_range(
                seed,
                emitter_idx,
                task.seq,
                USAGE_VEL_Z,
                -spread[2],
                spread[2],
            );
            let mut v = [velocity[0] + rx, velocity[1] + ry, velocity[2] + rz];
            if let Some([s_min, s_max]) = speed_range {
                let len = libm::sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
                let speed = rng_range(seed, emitter_idx, task.seq, USAGE_SPEED, *s_min, *s_max);
                if len > 1e-12 {
                    let s = speed / len;
                    v = [v[0] * s, v[1] * s, v[2] * s];
                }
            }
            vel = [vel[0] + v[0], vel[1] + v[1], vel[2] + v[2]];
        }
    }

    let mut collisions = Vec::new();
    let mut death = None;
    let mut alive = true;

    // Fast path: if particle has already expired and no event listeners need its trajectory.
    if age_at_target > lifetime && !record_collisions && !record_death {
        return SimulatedOutcome {
            alive: None,
            collisions,
            death,
        };
    }

    // Collect constant acceleration, drag, fields, noise, collision, kill, and curves.
    let mut gravity_acc = [0.0_f64; 3];
    let mut drag_coeff = 0.0_f64;
    let mut has_collision = false;
    let mut size_keys: Option<&[ScalarKey]> = None;
    let mut color_keys: Option<&[ColorKey]> = None;
    for module in &em.modules {
        match module {
            ParticleModule::Gravity { acceleration } => {
                gravity_acc[0] += acceleration[0];
                gravity_acc[1] += acceleration[1];
                gravity_acc[2] += acceleration[2];
            }
            ParticleModule::Drag { coefficient } => {
                drag_coeff += *coefficient;
            }
            ParticleModule::Collision { .. } => has_collision = true,
            ParticleModule::SizeOverLife { keys } => size_keys = Some(keys.as_slice()),
            ParticleModule::ColorOverLife { keys } => color_keys = Some(keys.as_slice()),
            _ => {}
        }
    }

    // Step forward from spawn_time to min(target_time, spawn_time + lifetime) in fixed `dt` steps.
    let end_time = target_time.min(task.spawn_time + lifetime);
    let mut cur_t = task.spawn_time;
    while cur_t < end_time - 1e-12 {
        let h = (end_time - cur_t).min(dt);
        let mut acc = gravity_acc;

        for module in &em.modules {
            match module {
                ParticleModule::ForceField { field } => {
                    let f = eval_force_field(field, pos);
                    acc[0] += f[0];
                    acc[1] += f[1];
                    acc[2] += f[2];
                }
                ParticleModule::Noise {
                    strength,
                    frequency,
                    scroll_speed,
                } => {
                    let n = eval_noise(pos, cur_t * scroll_speed, *frequency);
                    acc[0] += n[0] * strength;
                    acc[1] += n[1] * strength;
                    acc[2] += n[2] * strength;
                }
                _ => {}
            }
        }

        // Velocity Verlet / exact constant-acceleration position update:
        // p += v * h + 0.5 * a * h^2; v += a * h
        let half_h2 = 0.5 * h * h;
        pos[0] += vel[0] * h + acc[0] * half_h2;
        pos[1] += vel[1] * h + acc[1] * half_h2;
        pos[2] += vel[2] * h + acc[2] * half_h2;
        vel[0] += acc[0] * h;
        vel[1] += acc[1] * h;
        vel[2] += acc[2] * h;

        if drag_coeff > 0.0 {
            let damp = libm::exp(-drag_coeff * h);
            vel[0] *= damp;
            vel[1] *= damp;
            vel[2] *= damp;
        }

        let mut hit_this_step = false;
        if has_collision {
            for module in &em.modules {
                if let ParticleModule::Collision {
                    plane_z,
                    plane_point,
                    plane_normal,
                    restitution,
                    friction,
                    use_scene_colliders,
                } = module
                {
                    if let (Some(pp), Some(pn)) = (plane_point, plane_normal) {
                        if collide_plane(&mut pos, &mut vel, *pp, *pn, *restitution, *friction) {
                            hit_this_step = true;
                        }
                    } else if let Some(pz) = plane_z {
                        if collide_ground_z(&mut pos, &mut vel, *pz, *restitution, *friction) {
                            hit_this_step = true;
                        }
                    }
                    if *use_scene_colliders {
                        for col in scene_colliders {
                            if collide_scene_shape(&mut pos, &mut vel, col, *restitution, *friction)
                            {
                                hit_this_step = true;
                            }
                        }
                    }
                }
            }
        }

        if hit_this_step && record_collisions {
            collisions.push(SimEvent {
                position: pos,
                time: cur_t + h,
            });
        }

        let mut killed = false;
        for module in &em.modules {
            if let ParticleModule::Kill {
                min_z,
                max_z,
                box_min,
                box_max,
                on_collision,
            } = module
            {
                if min_z.is_some_and(|mz| pos[2] < mz)
                    || max_z.is_some_and(|mz| pos[2] > mz)
                    || (*on_collision && hit_this_step)
                {
                    killed = true;
                }
                if let (Some(bmin), Some(bmax)) = (box_min, box_max) {
                    if pos[0] >= bmin[0]
                        && pos[0] <= bmax[0]
                        && pos[1] >= bmin[1]
                        && pos[1] <= bmax[1]
                        && pos[2] >= bmin[2]
                        && pos[2] <= bmax[2]
                    {
                        killed = true;
                    }
                }
            }
        }

        cur_t += h;
        if killed {
            alive = false;
            if record_death {
                death = Some(SimEvent {
                    position: pos,
                    time: cur_t,
                });
            }
            break;
        }
    }

    if age_at_target > lifetime {
        alive = false;
        if record_death && death.is_none() {
            death = Some(SimEvent {
                position: pos,
                time: task.spawn_time + lifetime,
            });
        }
    }

    let evaluated = if alive {
        let life_norm = if lifetime > 1e-12 {
            (age_at_target / lifetime).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let size = size_keys
            .filter(|k| !k.is_empty())
            .map_or(em.size, |k| sample_scalar_curve(k, life_norm));
        let color_f64 = color_keys
            .filter(|k| !k.is_empty())
            .map_or(em.color, |k| sample_color_curve(k, life_norm));
        Some(EvaluatedParticle {
            emitter: emitter_id.to_owned(),
            seq: task.seq,
            position: pos,
            velocity: vel,
            age: age_at_target,
            lifetime,
            size,
            color: [
                color_f64[0] as f32,
                color_f64[1] as f32,
                color_f64[2] as f32,
                color_f64[3] as f32,
            ],
        })
    } else {
        None
    };

    SimulatedOutcome {
        alive: evaluated,
        collisions,
        death,
    }
}

fn sample_shape(
    seed: u64,
    emitter_idx: u32,
    seq: u64,
    shape: &EmitterShape,
    mesh_sampler: Option<&MeshSampler>,
) -> [f64; 3] {
    match shape {
        EmitterShape::Point { offset } => *offset,
        EmitterShape::Box {
            center,
            half_extents,
            surface_only,
        } => {
            let mut x = rng_range(
                seed,
                emitter_idx,
                seq,
                USAGE_POS_X,
                -half_extents[0],
                half_extents[0],
            );
            let mut y = rng_range(
                seed,
                emitter_idx,
                seq,
                USAGE_POS_Y,
                -half_extents[1],
                half_extents[1],
            );
            let mut z = rng_range(
                seed,
                emitter_idx,
                seq,
                USAGE_POS_Z,
                -half_extents[2],
                half_extents[2],
            );
            if *surface_only {
                let face = rng_u32(seed, emitter_idx, seq, USAGE_TRI) % 6;
                match face {
                    0 => x = -half_extents[0],
                    1 => x = half_extents[0],
                    2 => y = -half_extents[1],
                    3 => y = half_extents[1],
                    4 => z = -half_extents[2],
                    _ => z = half_extents[2],
                }
            }
            [center[0] + x, center[1] + y, center[2] + z]
        }
        EmitterShape::Sphere {
            center,
            radius,
            surface_only,
        } => {
            let u = rng_f64(seed, emitter_idx, seq, USAGE_POS_X);
            let v = rng_f64(seed, emitter_idx, seq, USAGE_POS_Y);
            let z = 2.0 * u - 1.0;
            let phi = TAU * v;
            let r_xy = libm::sqrt((1.0 - z * z).max(0.0));
            let dir = [r_xy * libm::cos(phi), r_xy * libm::sin(phi), z];
            let r = if *surface_only {
                *radius
            } else {
                let w = rng_f64(seed, emitter_idx, seq, USAGE_POS_Z);
                *radius * libm::cbrt(w)
            };
            [
                center[0] + dir[0] * r,
                center[1] + dir[1] * r,
                center[2] + dir[2] * r,
            ]
        }
        EmitterShape::MeshSurface { .. } => match mesh_sampler {
            Some(sampler) => {
                let u_tri = rng_f64(seed, emitter_idx, seq, USAGE_TRI);
                let u_b = rng_f64(seed, emitter_idx, seq, USAGE_BARY_U);
                let v_b = rng_f64(seed, emitter_idx, seq, USAGE_BARY_V);
                sampler.sample(u_tri, u_b, v_b)
            }
            None => [0.0; 3],
        },
    }
}

fn eval_force_field(field: &ForceFieldKind, pos: [f64; 3]) -> [f64; 3] {
    match field {
        ForceFieldKind::Uniform { force } => *force,
        ForceFieldKind::Point {
            position,
            strength,
            radius,
        } => {
            let dx = pos[0] - position[0];
            let dy = pos[1] - position[1];
            let dz = pos[2] - position[2];
            let dist = libm::sqrt(dx * dx + dy * dy + dz * dz);
            if dist < 1e-12 || radius.is_some_and(|r| dist > r) {
                return [0.0; 3];
            }
            let s = strength / dist;
            [dx * s, dy * s, dz * s]
        }
        ForceFieldKind::Vortex {
            position,
            axis,
            strength,
            radius,
        } => {
            let rel = DVec3::new(
                pos[0] - position[0],
                pos[1] - position[1],
                pos[2] - position[2],
            );
            let ax = DVec3::from_array(*axis);
            let ax_len = libm::sqrt(ax.length_squared());
            if ax_len < 1e-12 {
                return [0.0; 3];
            }
            let dir = ax / ax_len;
            let tangent = dir.cross(rel);
            let t_len = libm::sqrt(tangent.length_squared());
            if t_len < 1e-12 || radius.is_some_and(|r| t_len > r) {
                return [0.0; 3];
            }
            (tangent / t_len * *strength).to_array()
        }
    }
}

fn eval_noise(pos: [f64; 3], t: f64, freq: f64) -> [f64; 3] {
    let x = pos[0] * freq + t;
    let y = pos[1] * freq + t * 0.7;
    let z = pos[2] * freq + t * 1.3;
    [
        libm::sin(y * 1.7 + z * 0.9) * libm::cos(x * 1.1),
        libm::sin(z * 1.3 + x * 1.1) * libm::cos(y * 1.5),
        libm::sin(x * 1.9 + y * 0.7) * libm::cos(z * 1.2),
    ]
}

fn collide_ground_z(
    pos: &mut [f64; 3],
    vel: &mut [f64; 3],
    plane_z: f64,
    restitution: f64,
    friction: f64,
) -> bool {
    if pos[2] < plane_z {
        pos[2] = plane_z;
        if vel[2] < 0.0 {
            vel[2] = -vel[2] * restitution;
            let keep = (1.0 - friction).clamp(0.0, 1.0);
            vel[0] *= keep;
            vel[1] *= keep;
        }
        return true;
    }
    false
}

fn collide_plane(
    pos: &mut [f64; 3],
    vel: &mut [f64; 3],
    point: [f64; 3],
    normal: [f64; 3],
    restitution: f64,
    friction: f64,
) -> bool {
    let n_len = libm::sqrt(normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]);
    if n_len < 1e-12 {
        return false;
    }
    let n = [normal[0] / n_len, normal[1] / n_len, normal[2] / n_len];
    let d = (pos[0] - point[0]) * n[0] + (pos[1] - point[1]) * n[1] + (pos[2] - point[2]) * n[2];
    if d < 0.0 {
        pos[0] -= n[0] * d;
        pos[1] -= n[1] * d;
        pos[2] -= n[2] * d;
        let vn = vel[0] * n[0] + vel[1] * n[1] + vel[2] * n[2];
        if vn < 0.0 {
            let keep = (1.0 - friction).clamp(0.0, 1.0);
            let tx = (vel[0] - n[0] * vn) * keep;
            let ty = (vel[1] - n[1] * vn) * keep;
            let tz = (vel[2] - n[2] * vn) * keep;
            let vn_new = -vn * restitution;
            vel[0] = tx + n[0] * vn_new;
            vel[1] = ty + n[1] * vn_new;
            vel[2] = tz + n[2] * vn_new;
        }
        return true;
    }
    false
}

fn collide_scene_shape(
    pos: &mut [f64; 3],
    vel: &mut [f64; 3],
    col: &SceneCollider,
    restitution: f64,
    friction: f64,
) -> bool {
    let local = col.world_to_local.transform_point3(DVec3::from_array(*pos));
    let push = match col.shape {
        SceneColliderShape::Sphere { radius } => {
            let len = libm::sqrt(local.length_squared());
            if len < radius {
                let n = if len > 1e-12 { local / len } else { DVec3::Z };
                Some((n * radius, n))
            } else {
                None
            }
        }
        SceneColliderShape::Box { half_extents } => {
            let hx = half_extents[0];
            let hy = half_extents[1];
            let hz = half_extents[2];
            if local.x.abs() < hx && local.y.abs() < hy && local.z.abs() < hz {
                let dx = hx - local.x.abs();
                let dy = hy - local.y.abs();
                let dz = hz - local.z.abs();
                if dx <= dy && dx <= dz {
                    let s = if local.x >= 0.0 { 1.0 } else { -1.0 };
                    Some((
                        DVec3::new(s * hx, local.y, local.z),
                        DVec3::new(s, 0.0, 0.0),
                    ))
                } else if dy <= dz {
                    let s = if local.y >= 0.0 { 1.0 } else { -1.0 };
                    Some((
                        DVec3::new(local.x, s * hy, local.z),
                        DVec3::new(0.0, s, 0.0),
                    ))
                } else {
                    let s = if local.z >= 0.0 { 1.0 } else { -1.0 };
                    Some((
                        DVec3::new(local.x, local.y, s * hz),
                        DVec3::new(0.0, 0.0, s),
                    ))
                }
            } else {
                None
            }
        }
        SceneColliderShape::Capsule {
            radius,
            half_height,
        } => {
            let cz = local.z.clamp(-half_height, half_height);
            let rel = DVec3::new(local.x, local.y, local.z - cz);
            let len = libm::sqrt(rel.length_squared());
            if len < radius {
                let n = if len > 1e-12 { rel / len } else { DVec3::Z };
                Some((DVec3::new(0.0, 0.0, cz) + n * radius, n))
            } else {
                None
            }
        }
        SceneColliderShape::Cylinder {
            radius,
            half_height,
        } => {
            let r_xy = libm::sqrt(local.x * local.x + local.y * local.y);
            if r_xy < radius && local.z.abs() < half_height {
                let dr = radius - r_xy;
                let dz = half_height - local.z.abs();
                if dz < dr {
                    let s = if local.z >= 0.0 { 1.0 } else { -1.0 };
                    Some((
                        DVec3::new(local.x, local.y, s * half_height),
                        DVec3::new(0.0, 0.0, s),
                    ))
                } else {
                    let nx = if r_xy > 1e-12 { local.x / r_xy } else { 1.0 };
                    let ny = if r_xy > 1e-12 { local.y / r_xy } else { 0.0 };
                    Some((
                        DVec3::new(nx * radius, ny * radius, local.z),
                        DVec3::new(nx, ny, 0.0),
                    ))
                }
            } else {
                None
            }
        }
    };
    let Some((new_local, n_local)) = push else {
        return false;
    };
    let new_world = col.local_to_world.transform_point3(new_local);
    let n_world_raw = col.local_to_world.transform_vector3(n_local);
    let n_len = libm::sqrt(n_world_raw.length_squared());
    if n_len < 1e-12 {
        return false;
    }
    let n = n_world_raw / n_len;
    *pos = new_world.to_array();
    let v = DVec3::from_array(*vel);
    let vn = v.dot(n);
    if vn < 0.0 {
        let keep = (1.0 - friction).clamp(0.0, 1.0);
        let vt = (v - n * vn) * keep;
        *vel = (vt - n * (vn * restitution)).to_array();
    }
    true
}

fn sample_scalar_curve(keys: &[ScalarKey], t: f64) -> f64 {
    let mut sorted: Vec<ScalarKey> = keys.to_vec();
    sorted.sort_by(|a, b| a.t.total_cmp(&b.t));
    if t <= sorted[0].t {
        return sorted[0].value;
    }
    let last = sorted[sorted.len() - 1];
    if t >= last.t {
        return last.value;
    }
    for w in sorted.windows(2) {
        if t >= w[0].t && t <= w[1].t {
            let span = w[1].t - w[0].t;
            let f = if span > 1e-12 {
                (t - w[0].t) / span
            } else {
                0.0
            };
            return w[0].value + (w[1].value - w[0].value) * f;
        }
    }
    last.value
}

fn sample_color_curve(keys: &[ColorKey], t: f64) -> [f64; 4] {
    let mut sorted: Vec<ColorKey> = keys.to_vec();
    sorted.sort_by(|a, b| a.t.total_cmp(&b.t));
    if t <= sorted[0].t {
        return sorted[0].color;
    }
    let last = sorted[sorted.len() - 1];
    if t >= last.t {
        return last.color;
    }
    for w in sorted.windows(2) {
        if t >= w[0].t && t <= w[1].t {
            let span = w[1].t - w[0].t;
            let f = if span > 1e-12 {
                (t - w[0].t) / span
            } else {
                0.0
            };
            return [
                w[0].color[0] + (w[1].color[0] - w[0].color[0]) * f,
                w[0].color[1] + (w[1].color[1] - w[0].color[1]) * f,
                w[0].color[2] + (w[1].color[2] - w[0].color[2]) * f,
                w[0].color[3] + (w[1].color[3] - w[0].color[3]) * f,
            ];
        }
    }
    last.color
}
