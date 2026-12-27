//! Unit and acceptance tests for material graph compiler, CPU/GPU parity, and layered PBR BRDF.
use super::*;
use formora_core::material_graph::{
    GraphNode, MaterialDef, MaterialGraph, MaterialModel, MaterialOutputs,
};
use serde_json::json;
use std::collections::BTreeMap;

fn validate_wgsl(wgsl: &str) {
    let module = naga::front::wgsl::parse_str(wgsl).unwrap_or_else(|err| {
        panic!(
            "WGSL parse failed:\n{}\n\nSource:\n{wgsl}",
            err.emit_to_string(wgsl)
        )
    });
    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    );
    validator
        .validate(&module)
        .unwrap_or_else(|err| panic!("WGSL validation failed: {err:?}\n\nSource:\n{wgsl}"));
}

#[test]
fn white_furnace_energy_conservation_across_roughness_and_metallic() {
    for metallic in [0.0, 1.0] {
        for roughness in [0.1, 0.5, 1.0] {
            let params = BrdfParams {
                base_color: [1.0, 1.0, 1.0],
                metallic,
                roughness,
                ior: 1.5,
                coat: 0.0,
                coat_roughness: 0.04,
                sheen: 0.0,
                transmission: 0.0,
            };
            for ndotv in [0.2, 0.5, 0.85, 1.0] {
                let albedo = directional_hemispherical_albedo(&params, ndotv);
                for (c, &val) in albedo.iter().enumerate() {
                    assert!(
                        (val - 1.0).abs() <= 0.03,
                        "white-furnace failed: metallic={metallic} roughness={roughness} ndotv={ndotv} ch={c} albedo={val}"
                    );
                }
            }
        }
    }
}

#[test]
fn clearcoat_over_white_base_never_exceeds_energy_bound_at_any_angle() {
    for coat_roughness in [0.04, 0.25, 0.6, 1.0] {
        for metallic in [0.0, 1.0] {
            let params = BrdfParams {
                base_color: [1.0, 1.0, 1.0],
                metallic,
                roughness: 0.4,
                ior: 1.5,
                coat: 1.0,
                coat_roughness,
                sheen: 0.0,
                transmission: 0.0,
            };
            for ndotv in [0.05, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0] {
                let albedo = directional_hemispherical_albedo(&params, ndotv);
                for (c, &val) in albedo.iter().enumerate() {
                    assert!(
                        val <= 1.01,
                        "coat energy exceeded: coat_r={coat_roughness} metallic={metallic} ndotv={ndotv} ch={c} albedo={val}"
                    );
                }
            }
        }
    }
}

/// Deterministic xorshift64 PRNG.
struct Rng(u64);
impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
    }
    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

fn generate_random_graph(seed: u64) -> MaterialGraph {
    let mut rng = Rng(seed);
    let mut nodes = BTreeMap::new();
    nodes.insert(
        "uv".to_owned(),
        GraphNode {
            node_type: "uv".to_owned(),
            params: BTreeMap::new(),
            inputs: BTreeMap::new(),
        },
    );
    nodes.insert(
        "u".to_owned(),
        GraphNode {
            node_type: "separate".to_owned(),
            params: BTreeMap::from([("channel".into(), json!("x"))]),
            inputs: BTreeMap::from([("value".into(), "uv".into())]),
        },
    );
    nodes.insert(
        "v".to_owned(),
        GraphNode {
            node_type: "separate".to_owned(),
            params: BTreeMap::from([("channel".into(), json!("y"))]),
            inputs: BTreeMap::from([("value".into(), "uv".into())]),
        },
    );
    nodes.insert(
        "zero".to_owned(),
        GraphNode {
            node_type: "constant".to_owned(),
            params: BTreeMap::from([("value".into(), json!(0.0))]),
            inputs: BTreeMap::new(),
        },
    );
    nodes.insert(
        "one".to_owned(),
        GraphNode {
            node_type: "constant".to_owned(),
            params: BTreeMap::from([("value".into(), json!(1.0))]),
            inputs: BTreeMap::new(),
        },
    );

    let mut scalar_pool = vec!["u".to_owned(), "v".to_owned()];
    for i in 0..8 {
        let id = format!("s{i}");
        let op = rng.next_u64() % 6;
        let a = scalar_pool[(rng.next_u64() as usize) % scalar_pool.len()].clone();
        let b = scalar_pool[(rng.next_u64() as usize) % scalar_pool.len()].clone();
        let node = match op {
            0 => GraphNode {
                node_type: "constant".to_owned(),
                params: BTreeMap::from([("value".into(), json!(rng.range(0.05, 0.95)))]),
                inputs: BTreeMap::new(),
            },
            1 => GraphNode {
                node_type: "add".to_owned(),
                params: BTreeMap::new(),
                inputs: BTreeMap::from([("a".into(), a), ("b".into(), b)]),
            },
            2 => GraphNode {
                node_type: "mul".to_owned(),
                params: BTreeMap::new(),
                inputs: BTreeMap::from([("a".into(), a), ("b".into(), b)]),
            },
            3 => {
                let t = scalar_pool[(rng.next_u64() as usize) % scalar_pool.len()].clone();
                GraphNode {
                    node_type: "mix".to_owned(),
                    params: BTreeMap::new(),
                    inputs: BTreeMap::from([("a".into(), a), ("b".into(), b), ("t".into(), t)]),
                }
            }
            4 => GraphNode {
                node_type: "pow".to_owned(),
                params: BTreeMap::new(),
                inputs: BTreeMap::from([("base".into(), a), ("exp".into(), b)]),
            },
            _ => GraphNode {
                node_type: "clamp".to_owned(),
                params: BTreeMap::new(),
                inputs: BTreeMap::from([
                    ("value".into(), a),
                    ("min".into(), "zero".into()),
                    ("max".into(), "one".into()),
                ]),
            },
        };
        nodes.insert(id.clone(), node);
        scalar_pool.push(id);
    }

    let pick =
        |rng: &mut Rng, pool: &[String]| pool[(rng.next_u64() as usize) % pool.len()].clone();
    let r = pick(&mut rng, &scalar_pool);
    let g = pick(&mut rng, &scalar_pool);
    let b = pick(&mut rng, &scalar_pool);
    nodes.insert(
        "rgb_raw".to_owned(),
        GraphNode {
            node_type: "combine".to_owned(),
            params: BTreeMap::new(),
            inputs: BTreeMap::from([("x".into(), r), ("y".into(), g), ("z".into(), b)]),
        },
    );
    nodes.insert(
        "rgb".to_owned(),
        GraphNode {
            node_type: "clamp".to_owned(),
            params: BTreeMap::new(),
            inputs: BTreeMap::from([
                ("value".into(), "rgb_raw".into()),
                ("min".into(), "zero".into()),
                ("max".into(), "one".into()),
            ]),
        },
    );
    let rough = pick(&mut rng, &scalar_pool);
    let metal = pick(&mut rng, &scalar_pool);

    MaterialGraph {
        nodes,
        outputs: MaterialOutputs {
            base_color: Some("rgb".to_owned()),
            roughness: Some(rough),
            metallic: Some(metal),
            ..MaterialOutputs::default()
        },
        functions: BTreeMap::new(),
    }
}

#[test]
fn hundred_random_graphs_match_cpu_and_gpu_within_two_255ths() {
    // Prepare 64 deterministic UVs on an 8x8 grid.
    let mut uvs = Vec::with_capacity(64);
    for iy in 0..8 {
        for ix in 0..8 {
            uvs.push([(ix as f64 + 0.5) / 8.0, (iy as f64 + 0.5) / 8.0]);
        }
    }

    // Attempt to acquire a real GPU adapter via wgpu (never panic if headless CI has none).
    let gpu = try_init_gpu();
    if gpu.is_none() {
        eprintln!("SKIP GPU parity half: no wgpu graphics adapter available on this host");
    }

    for i in 0..100u64 {
        let graph = generate_random_graph(0x148_0001 + i * 7919);
        let mats = BTreeMap::new();
        let graphs = BTreeMap::from([(
            "rnd".to_owned(),
            MaterialDef::Graph {
                model: MaterialModel::Layered,
                graph,
            },
        )]);
        let compiled = compile_material(&mats, &graphs, "rnd").expect("compile random graph");
        validate_wgsl(&compiled.wgsl);

        let mut cpu_samples = Vec::with_capacity(64);
        for &uv in &uvs {
            let ctx = EvalContext {
                uv,
                ..EvalContext::default()
            };
            let eval = evaluate_material(&mats, &graphs, "rnd", &ctx).expect("eval random graph");
            cpu_samples.push([
                eval.base_color[0].clamp(0.0, 1.0),
                eval.base_color[1].clamp(0.0, 1.0),
                eval.base_color[2].clamp(0.0, 1.0),
                eval.roughness,
            ]);
        }

        if let Some((ref instance, ref device, ref queue)) = gpu {
            let _ = instance;
            let gpu_samples = run_wgsl_on_gpu(device, queue, &compiled.wgsl, &uvs);
            let tol = 2.0 / 255.0;
            for (u_idx, (c, g)) in cpu_samples.iter().zip(gpu_samples.iter()).enumerate() {
                for ch in 0..4 {
                    let diff = (c[ch] - g[ch] as f64).abs();
                    assert!(
                        diff <= tol,
                        "CPU/GPU mismatch graph={i} uv_idx={u_idx} ch={ch}: cpu={} gpu={} diff={diff} > {tol}",
                        c[ch],
                        g[ch]
                    );
                }
            }
        }
    }
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::pin::pin;
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};
    struct NoopWake;
    impl Wake for NoopWake {
        fn wake(self: Arc<Self>) {}
    }
    let waker = Waker::from(Arc::new(NoopWake));
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(future);
    loop {
        if let Poll::Ready(val) = fut.as_mut().poll(&mut cx) {
            return val;
        }
        std::thread::yield_now();
    }
}

fn try_init_gpu() -> Option<(wgpu::Instance, wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..Default::default()
    });
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        force_fallback_adapter: false,
        compatible_surface: None,
    }))
    .ok()?;
    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("material-graph-parity"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::downlevel_defaults(),
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
    }))
    .ok()?;
    Some((instance, device, queue))
}

fn run_wgsl_on_gpu(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    material_wgsl: &str,
    uvs: &[[f64; 2]],
) -> Vec<[f32; 4]> {
    let mut full = material_wgsl.to_owned();
    full.push_str(
        r#"
@group(0) @binding(0) var<storage, read> in_uvs: array<vec2<f32>>;
@group(0) @binding(1) var<storage, read_write> out_vals: array<vec4<f32>>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let idx = gid.x;
    if (idx >= arrayLength(&in_uvs)) { return; }
    var mi: MaterialInput;
    mi.uv = in_uvs[idx];
    mi.position = vec3<f32>(0.0, 0.0, 0.0);
    mi.normal = vec3<f32>(0.0, 0.0, 1.0);
    mi.vertex_color = vec4<f32>(1.0, 1.0, 1.0, 1.0);
    let mo = evaluate_material(mi);
    out_vals[idx] = vec4<f32>(mo.base_color, mo.roughness);
}
"#,
    );

    let uv_f32: Vec<[f32; 2]> = uvs.iter().map(|u| [u[0] as f32, u[1] as f32]).collect();
    let uv_bytes = bytemuck::cast_slice(&uv_f32);
    let out_size = (uvs.len() * std::mem::size_of::<[f32; 4]>()) as u64;

    let in_buf = wgpu::util::DeviceExt::create_buffer_init(
        device,
        &wgpu::util::BufferInitDescriptor {
            label: Some("mg-uvs"),
            contents: uv_bytes,
            usage: wgpu::BufferUsages::STORAGE,
        },
    );
    let out_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("mg-out"),
        size: out_size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("mg-staging"),
        size: out_size,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("mg-parity"),
        source: wgpu::ShaderSource::Wgsl(full.into()),
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("mg-parity-pipe"),
        layout: None,
        module: &shader,
        entry_point: Some("main"),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    });
    let bgl = pipeline.get_bind_group_layout(0);
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("mg-bg"),
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: in_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: out_buf.as_entire_binding(),
            },
        ],
    });

    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("mg-enc"),
    });
    {
        let mut cpass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("mg-pass"),
            timestamp_writes: None,
        });
        cpass.set_pipeline(&pipeline);
        cpass.set_bind_group(0, &bg, &[]);
        cpass.dispatch_workgroups(1, 1, 1);
    }
    enc.copy_buffer_to_buffer(&out_buf, 0, &staging, 0, out_size);
    queue.submit(Some(enc.finish()));

    let slice = staging.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    let _ = device.poll(wgpu::PollType::Wait);
    rx.recv().expect("map recv").expect("map ok");
    let data = slice.get_mapped_range();
    let result: Vec<[f32; 4]> = bytemuck::cast_slice(&data).to_vec();
    drop(data);
    staging.unmap();
    result
}
