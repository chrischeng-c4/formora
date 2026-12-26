//! Optional `wgpu` compute backend for GPU-supported particle graphs.
//!
//! The WGSL shader is always compiled into the binary as a string and validated unconditionally by
//! `naga` in unit tests even when no GPU adapter is present. Actual `wgpu` dispatch is gated on
//! `#[cfg(feature = "render")]`.
#[cfg(feature = "render")]
use formora_core::error::{Code, Error};
#[cfg(feature = "render")]
use formora_core::operation::Result;
#[cfg(feature = "render")]
use formora_core::particles::{ParticleGpuEmitter, ParticleGpuJob, ParticleGpuParticle};

/// WGSL compute shader mirroring the deterministic CPU particle solver (`f32` precision).
pub const PARTICLE_COMPUTE_WGSL: &str = r#"
struct EmitterParams {
    seed_lo: u32,
    seed_hi: u32,
    emitter_idx: u32,
    particle_count: u32,

    target_time: f32,
    dt: f32,
    spawn_start_time: f32,
    spawn_rate: f32,

    burst_time: f32,
    is_burst: u32,
    life_min: f32,
    life_max: f32,

    shape_kind: u32,
    shape_surface_only: u32,
    has_plane_collision: u32,
    drag: f32,

    shape_center: vec4<f32>,
    shape_extents: vec4<f32>,
    base_velocity: vec4<f32>,
    velocity_spread: vec4<f32>,
    gravity: vec4<f32>,
    plane_point: vec4<f32>,
    plane_normal: vec4<f32>,
    collision_params: vec4<f32>, // x = restitution, y = friction, z = base_size
    base_color: vec4<f32>,
};

struct ParticleOut {
    pos_age: vec4<f32>,   // xyz = pos, w = age
    vel_life: vec4<f32>,  // xyz = vel, w = lifetime
    color: vec4<f32>,     // rgba
    info: vec4<u32>,      // x = emitter_idx, y = seq, z = alive, w = bitcast size
};

@group(0) @binding(0) var<uniform> params: EmitterParams;
@group(0) @binding(1) var<storage, read_write> out_particles: array<ParticleOut>;

const TAU: f32 = 6.283185307179586;

fn mix32(x_in: u32) -> u32 {
    var x = x_in;
    x = x ^ (x >> 16u);
    x = x * 0x7FEB352Du;
    x = x ^ (x >> 15u);
    x = x * 0x846CA68Bu;
    x = x ^ (x >> 16u);
    return x;
}

fn rng_u32(seed_lo: u32, seed_hi: u32, emitter_idx: u32, seq: u32, usage: u32) -> u32 {
    var h = mix32(seed_lo ^ 0xA511E9B3u);
    h = mix32(h ^ (seed_hi * 0x63D83595u));
    h = mix32(h ^ (emitter_idx * 0x9E3779B9u));
    h = mix32(h ^ (seq * 0x85EBCA6Bu));
    h = mix32(h ^ 0u);
    h = mix32(h ^ (usage * 0x27D4EB2Fu));
    return h;
}

fn rng_f32(seq: u32, usage: u32) -> f32 {
    let bits = rng_u32(params.seed_lo, params.seed_hi, params.emitter_idx, seq, usage) >> 8u;
    return f32(bits) * (1.0 / 16777216.0);
}

fn rng_range(seq: u32, usage: u32, lo: f32, hi: f32) -> f32 {
    return lo + (hi - lo) * rng_f32(seq, usage);
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let seq = gid.x;
    if (seq >= params.particle_count) {
        return;
    }

    var spawn_time = params.burst_time;
    if (params.is_burst == 0u) {
        if (params.spawn_rate <= 0.0) {
            out_particles[seq].info = vec4<u32>(params.emitter_idx, seq, 0u, bitcast<u32>(params.collision_params.z));
            return;
        }
        spawn_time = params.spawn_start_time + f32(seq) / params.spawn_rate;
    }

    let lifetime = rng_range(seq, 0u, params.life_min, params.life_max);
    let age_at_target = params.target_time - spawn_time;
    if (age_at_target < 0.0 || age_at_target > lifetime) {
        out_particles[seq].pos_age = vec4<f32>(0.0, 0.0, 0.0, age_at_target);
        out_particles[seq].vel_life = vec4<f32>(0.0, 0.0, 0.0, lifetime);
        out_particles[seq].color = params.base_color;
        out_particles[seq].info = vec4<u32>(params.emitter_idx, seq, 0u, bitcast<u32>(params.collision_params.z));
        return;
    }

    var pos = params.shape_center.xyz;
    if (params.shape_kind == 1u) {
        var rx = rng_range(seq, 1u, -params.shape_extents.x, params.shape_extents.x);
        var ry = rng_range(seq, 2u, -params.shape_extents.y, params.shape_extents.y);
        var rz = rng_range(seq, 3u, -params.shape_extents.z, params.shape_extents.z);
        if (params.shape_surface_only != 0u) {
            let face = rng_u32(params.seed_lo, params.seed_hi, params.emitter_idx, seq, 8u) % 6u;
            if (face == 0u) { rx = -params.shape_extents.x; }
            else if (face == 1u) { rx = params.shape_extents.x; }
            else if (face == 2u) { ry = -params.shape_extents.y; }
            else if (face == 3u) { ry = params.shape_extents.y; }
            else if (face == 4u) { rz = -params.shape_extents.z; }
            else { rz = params.shape_extents.z; }
        }
        pos = pos + vec3<f32>(rx, ry, rz);
    } else if (params.shape_kind == 2u) {
        let u = rng_f32(seq, 1u);
        let v = rng_f32(seq, 2u);
        let z = 2.0 * u - 1.0;
        let phi = TAU * v;
        let r_xy = sqrt(max(1.0 - z * z, 0.0));
        let dir = vec3<f32>(r_xy * cos(phi), r_xy * sin(phi), z);
        var r = params.shape_extents.x;
        if (params.shape_surface_only == 0u) {
            let w = rng_f32(seq, 3u);
            r = r * pow(max(w, 0.0), 1.0 / 3.0);
        }
        pos = pos + dir * r;
    }

    let vx = params.base_velocity.x + rng_range(seq, 4u, -params.velocity_spread.x, params.velocity_spread.x);
    let vy = params.base_velocity.y + rng_range(seq, 5u, -params.velocity_spread.y, params.velocity_spread.y);
    let vz = params.base_velocity.z + rng_range(seq, 6u, -params.velocity_spread.z, params.velocity_spread.z);
    var vel = vec3<f32>(vx, vy, vz);

    let acc = params.gravity.xyz;
    let restitution = params.collision_params.x;
    let friction = params.collision_params.y;
    let base_size = params.collision_params.z;

    let end_time = min(params.target_time, spawn_time + lifetime);
    var cur_t = spawn_time;
    let max_steps = 100000u;
    var step = 0u;
    loop {
        if (cur_t >= end_time - 1e-6 || step >= max_steps) {
            break;
        }
        let h = min(end_time - cur_t, params.dt);
        let half_h2 = 0.5 * h * h;
        pos = pos + vel * h + acc * half_h2;
        vel = vel + acc * h;
        if (params.drag > 0.0) {
            vel = vel * exp(-params.drag * h);
        }
        if (params.has_plane_collision != 0u) {
            let n = params.plane_normal.xyz;
            let d = dot(pos - params.plane_point.xyz, n);
            if (d < 0.0) {
                pos = pos - n * d;
                let vn = dot(vel, n);
                if (vn < 0.0) {
                    let keep = clamp(1.0 - friction, 0.0, 1.0);
                    let vt = (vel - n * vn) * keep;
                    vel = vt + n * (-vn * restitution);
                }
            }
        }
        cur_t = cur_t + h;
        step = step + 1u;
    }

    out_particles[seq].pos_age = vec4<f32>(pos, age_at_target);
    out_particles[seq].vel_life = vec4<f32>(vel, lifetime);
    out_particles[seq].color = params.base_color;
    out_particles[seq].info = vec4<u32>(params.emitter_idx, seq, 1u, bitcast<u32>(base_size));
}
"#;

#[cfg(feature = "render")]
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuEmitterParams {
    seed_lo: u32,
    seed_hi: u32,
    emitter_idx: u32,
    particle_count: u32,

    target_time: f32,
    dt: f32,
    spawn_start_time: f32,
    spawn_rate: f32,

    burst_time: f32,
    is_burst: u32,
    life_min: f32,
    life_max: f32,

    shape_kind: u32,
    shape_surface_only: u32,
    has_plane_collision: u32,
    drag: f32,

    shape_center: [f32; 4],
    shape_extents: [f32; 4],
    base_velocity: [f32; 4],
    velocity_spread: [f32; 4],
    gravity: [f32; 4],
    plane_point: [f32; 4],
    plane_normal: [f32; 4],
    collision_params: [f32; 4],
    base_color: [f32; 4],
}

#[cfg(feature = "render")]
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuParticleOut {
    pos_age: [f32; 4],
    vel_life: [f32; 4],
    color: [f32; 4],
    meta: [u32; 4],
}

#[cfg(feature = "render")]
fn sample_scalar_curve_f32(keys: &[[f32; 2]], t: f32, default_val: f32) -> f32 {
    if keys.is_empty() {
        return default_val;
    }
    if t <= keys[0][0] {
        return keys[0][1];
    }
    let last = keys[keys.len() - 1];
    if t >= last[0] {
        return last[1];
    }
    for w in keys.windows(2) {
        if t >= w[0][0] && t <= w[1][0] {
            let span = w[1][0] - w[0][0];
            let f = if span > 1e-6 {
                (t - w[0][0]) / span
            } else {
                0.0
            };
            return w[0][1] + (w[1][1] - w[0][1]) * f;
        }
    }
    last[1]
}

#[cfg(feature = "render")]
fn sample_color_curve_f32(keys: &[(f32, [f32; 4])], t: f32, default_val: [f32; 4]) -> [f32; 4] {
    if keys.is_empty() {
        return default_val;
    }
    if t <= keys[0].0 {
        return keys[0].1;
    }
    let last = keys[keys.len() - 1];
    if t >= last.0 {
        return last.1;
    }
    for w in keys.windows(2) {
        if t >= w[0].0 && t <= w[1].0 {
            let span = w[1].0 - w[0].0;
            let f = if span > 1e-6 {
                (t - w[0].0) / span
            } else {
                0.0
            };
            return [
                w[0].1[0] + (w[1].1[0] - w[0].1[0]) * f,
                w[0].1[1] + (w[1].1[1] - w[0].1[1]) * f,
                w[0].1[2] + (w[1].1[2] - w[0].1[2]) * f,
                w[0].1[3] + (w[1].1[3] - w[0].1[3]) * f,
            ];
        }
    }
    last.1
}

#[cfg(feature = "render")]
fn request_adapter_and_device() -> Result<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..Default::default()
    });
    let adapter = block_on_future(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
    }))
    .map_err(|err| {
        Error::new(
            Code::GpuUnavailable,
            "/backend",
            format!("no GPU compute adapter available: {err}"),
        )
        .hint("re-run with --backend cpu")
    })?;
    let (device, queue) = block_on_future(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("formora-particles-compute"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
    }))
    .map_err(|err| {
        Error::new(
            Code::GpuUnavailable,
            "/backend",
            format!("failed to create GPU device: {err}"),
        )
    })?;
    Ok((device, queue))
}

#[cfg(feature = "render")]
fn block_on_future<F: std::future::Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    // Avoid pulling pollster when only `render` feature is active (zero unsafe).
    struct NoopWake;
    impl std::task::Wake for NoopWake {
        fn wake(self: std::sync::Arc<Self>) {}
    }
    let waker = Waker::from(std::sync::Arc::new(NoopWake));
    let mut cx = Context::from_waker(&waker);
    let mut pinned = std::pin::pin!(future);
    loop {
        match pinned.as_mut().poll(&mut cx) {
            Poll::Ready(val) => return val,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

/// Dispatch all emitters of `job` on a `wgpu` compute pipeline and read back particle states.
/// Returns `gpu.unavailable` if no GPU adapter is present.
#[cfg(feature = "render")]
pub fn run_particles_gpu(job: &ParticleGpuJob) -> Result<Vec<ParticleGpuParticle>> {
    use wgpu::util::DeviceExt;
    let (device, queue) = request_adapter_and_device()?;
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("particles-compute-wgsl"),
        source: wgpu::ShaderSource::Wgsl(PARTICLE_COMPUTE_WGSL.into()),
    });
    let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("particles-bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: false },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("particles-pl"),
        bind_group_layouts: &[&bind_group_layout],
        push_constant_ranges: &[],
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("particles-pipeline"),
        layout: Some(&pipeline_layout),
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });

    let target_time = (job.frame as f64 / job.fps) as f32;
    let dt = (1.0 / job.fps) as f32;
    let mut results = Vec::new();

    for em in &job.emitters {
        if em.particle_count == 0 {
            continue;
        }
        let params = pack_uniform(job.seed, target_time, dt, em);
        let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("particles-uniform"),
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let byte_size =
            (em.particle_count as u64).saturating_mul(std::mem::size_of::<GpuParticleOut>() as u64);
        let storage_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("particles-storage"),
            size: byte_size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let readback_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("particles-readback"),
            size: byte_size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("particles-bg"),
            layout: &bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: storage_buf.as_entire_binding(),
                },
            ],
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("particles-encoder"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("particles-pass"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            let groups = em.particle_count.div_ceil(64);
            pass.dispatch_workgroups(groups, 1, 1);
        }
        encoder.copy_buffer_to_buffer(&storage_buf, 0, &readback_buf, 0, byte_size);
        queue.submit(Some(encoder.finish()));

        let slice = readback_buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = device.poll(wgpu::PollType::Wait);
        rx.recv()
            .map_err(|e| {
                Error::new(
                    Code::GpuUnavailable,
                    "/backend",
                    format!("GPU readback channel failed: {e}"),
                )
            })?
            .map_err(|e| {
                Error::new(
                    Code::GpuUnavailable,
                    "/backend",
                    format!("GPU readback map failed: {e}"),
                )
            })?;

        let data = slice.get_mapped_range();
        let raw_particles: &[GpuParticleOut] = bytemuck::cast_slice(&data);
        for rp in raw_particles {
            let alive = rp.meta[2] != 0;
            let age = rp.pos_age[3];
            let life = rp.vel_life[3];
            let life_norm = if life > 1e-6 {
                (age / life).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let size = sample_scalar_curve_f32(&em.size_over_life, life_norm, em.base_size);
            let color = sample_color_curve_f32(&em.color_over_life, life_norm, em.base_color);
            results.push(ParticleGpuParticle {
                emitter_idx: rp.meta[0],
                seq: rp.meta[1],
                alive,
                position: [rp.pos_age[0], rp.pos_age[1], rp.pos_age[2]],
                velocity: [rp.vel_life[0], rp.vel_life[1], rp.vel_life[2]],
                age,
                lifetime: life,
                size,
                color,
            });
        }
        drop(data);
        readback_buf.unmap();
    }
    Ok(results)
}

#[cfg(feature = "render")]
fn pack_uniform(seed: u64, target_time: f32, dt: f32, em: &ParticleGpuEmitter) -> GpuEmitterParams {
    GpuEmitterParams {
        seed_lo: seed as u32,
        seed_hi: (seed >> 32) as u32,
        emitter_idx: em.emitter_idx,
        particle_count: em.particle_count,
        target_time,
        dt,
        spawn_start_time: em.spawn_start_time,
        spawn_rate: em.spawn_rate,
        burst_time: em.burst_time,
        is_burst: u32::from(em.is_burst),
        life_min: em.life_min,
        life_max: em.life_max,
        shape_kind: em.shape_kind,
        shape_surface_only: u32::from(em.shape_surface_only),
        has_plane_collision: u32::from(em.has_plane_collision),
        drag: em.drag,
        shape_center: [
            em.shape_center[0],
            em.shape_center[1],
            em.shape_center[2],
            0.0,
        ],
        shape_extents: [
            em.shape_extents[0],
            em.shape_extents[1],
            em.shape_extents[2],
            0.0,
        ],
        base_velocity: [
            em.base_velocity[0],
            em.base_velocity[1],
            em.base_velocity[2],
            0.0,
        ],
        velocity_spread: [
            em.velocity_spread[0],
            em.velocity_spread[1],
            em.velocity_spread[2],
            0.0,
        ],
        gravity: [em.gravity[0], em.gravity[1], em.gravity[2], 0.0],
        plane_point: [em.plane_point[0], em.plane_point[1], em.plane_point[2], 0.0],
        plane_normal: [
            em.plane_normal[0],
            em.plane_normal[1],
            em.plane_normal[2],
            0.0,
        ],
        collision_params: [em.restitution, em.friction, em.base_size, 0.0],
        base_color: em.base_color,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wgsl_compute_shader_validates_with_naga() {
        let module = naga::front::wgsl::parse_str(PARTICLE_COMPUTE_WGSL)
            .expect("PARTICLE_COMPUTE_WGSL must parse cleanly");
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        );
        validator
            .validate(&module)
            .expect("PARTICLE_COMPUTE_WGSL must validate cleanly with naga");
    }

    #[cfg(feature = "render")]
    #[test]
    fn ac7_gpu_10000_particles_matches_cpu_mean_position() {
        let job = ParticleGpuJob {
            seed: 42,
            frame: 60,
            fps: 60.0,
            emitters: vec![ParticleGpuEmitter {
                emitter_idx: 0,
                particle_count: 10_000,
                spawn_start_time: 0.0,
                spawn_rate: 0.0,
                burst_time: 0.0,
                is_burst: true,
                life_min: 5.0,
                life_max: 5.0,
                shape_kind: 2,
                shape_surface_only: true,
                shape_center: [0.0, 0.0, 2.0],
                shape_extents: [0.5, 0.0, 0.0],
                base_velocity: [0.0, 0.0, 5.0],
                velocity_spread: [0.5, 0.5, 0.5],
                gravity: [0.0, 0.0, -9.81],
                drag: 0.3,
                has_plane_collision: true,
                plane_point: [0.0, 0.0, 0.0],
                plane_normal: [0.0, 0.0, 1.0],
                restitution: 0.2,
                friction: 0.1,
                base_size: 0.05,
                base_color: [1.0, 1.0, 1.0, 1.0],
                size_over_life: Vec::new(),
                color_over_life: Vec::new(),
            }],
        };
        let gpu_out = match run_particles_gpu(&job) {
            Ok(out) => out,
            Err(err) if err.code == Code::GpuUnavailable => {
                eprintln!("SKIPPED ac7_gpu_10000_particles_matches_cpu_mean_position: {err}");
                return;
            }
            Err(err) => panic!("unexpected GPU error: {err}"),
        };
        let alive: Vec<_> = gpu_out.into_iter().filter(|p| p.alive).collect();
        assert_eq!(alive.len(), 10_000);
        let mut gpu_mean = [0.0_f64; 3];
        for p in &alive {
            gpu_mean[0] += p.position[0] as f64;
            gpu_mean[1] += p.position[1] as f64;
            gpu_mean[2] += p.position[2] as f64;
        }
        gpu_mean.iter_mut().for_each(|v| *v /= 10_000.0);

        // Compute matching analytical/CPU reference using identical 32-bit RNG & Velocity Verlet.
        fn mix32(mut x: u32) -> u32 {
            x ^= x >> 16;
            x = x.wrapping_mul(0x7FEB_352D);
            x ^= x >> 15;
            x = x.wrapping_mul(0x846C_A68B);
            x ^= x >> 16;
            x
        }
        fn rng_f64(seed: u64, seq: u32, usage: u32) -> f64 {
            let mut h = mix32((seed as u32) ^ 0xA511_E9B3);
            h = mix32(h ^ ((seed >> 32) as u32).wrapping_mul(0x63D8_3595));
            h = mix32(h);
            h = mix32(h ^ seq.wrapping_mul(0x85EB_CA6B));
            h = mix32(h);
            h = mix32(h ^ usage.wrapping_mul(0x27D4_EB2F));
            ((h >> 8) as f64) * (1.0 / 16_777_216.0)
        }
        let mut cpu_mean = [0.0_f64; 3];
        let dt = 1.0 / 60.0;
        for seq in 0..10_000_u32 {
            let u = rng_f64(42, seq, 1);
            let v = rng_f64(42, seq, 2);
            let z = 2.0 * u - 1.0;
            let phi = std::f64::consts::TAU * v;
            let r_xy = libm::sqrt((1.0 - z * z).max(0.0));
            let mut pos = [
                r_xy * libm::cos(phi) * 0.5,
                r_xy * libm::sin(phi) * 0.5,
                2.0 + z * 0.5,
            ];
            let mut vel = [
                -0.5 + rng_f64(42, seq, 4),
                -0.5 + rng_f64(42, seq, 5),
                5.0 - 0.5 + rng_f64(42, seq, 6),
            ];
            let mut cur_t = 0.0_f64;
            while cur_t < 1.0 - 1e-12 {
                let h = (1.0 - cur_t).min(dt);
                pos[0] += vel[0] * h;
                pos[1] += vel[1] * h;
                pos[2] += vel[2] * h - 0.5 * 9.81 * h * h;
                vel[2] -= 9.81 * h;
                let damp = libm::exp(-0.3 * h);
                vel[0] *= damp;
                vel[1] *= damp;
                vel[2] *= damp;
                if pos[2] < 0.0 {
                    pos[2] = 0.0;
                    if vel[2] < 0.0 {
                        vel[2] = -vel[2] * 0.2;
                        vel[0] *= 0.9;
                        vel[1] *= 0.9;
                    }
                }
                cur_t += h;
            }
            cpu_mean[0] += pos[0];
            cpu_mean[1] += pos[1];
            cpu_mean[2] += pos[2];
        }
        cpu_mean.iter_mut().for_each(|v| *v /= 10_000.0);
        let err = libm::sqrt(
            (gpu_mean[0] - cpu_mean[0]).powi(2)
                + (gpu_mean[1] - cpu_mean[1]).powi(2)
                + (gpu_mean[2] - cpu_mean[2]).powi(2),
        );
        assert!(
            err < 0.001,
            "GPU mean {gpu_mean:?} differs from CPU mean {cpu_mean:?} by {err} m (>= 0.001 m)"
        );
    }
}
