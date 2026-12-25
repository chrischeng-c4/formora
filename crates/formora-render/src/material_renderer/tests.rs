use super::*;

#[test]
fn wgsl_parses_and_validates_without_creating_a_gpu_device() {
    let module = naga::front::wgsl::parse_str(SHADER).unwrap();
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap();
    assert_eq!(module.entry_points.len(), 2);
}

#[test]
fn gpu_buffer_layout_matches_the_declared_vertex_and_uniform_contract() {
    assert_eq!(std::mem::size_of::<Vertex>(), 20);
    assert_eq!(std::mem::size_of::<Frame>(), 128);
    assert!(SHADER.contains("textureSampleLevel"));
    assert!(SHADER.contains("return color * material.factor"));
}

struct NoopWake;
impl std::task::Wake for NoopWake {
    fn wake(self: std::sync::Arc<Self>) {}
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    let waker = std::task::Waker::from(std::sync::Arc::new(NoopWake));
    let mut cx = std::task::Context::from_waker(&waker);
    let mut pinned = std::pin::pin!(future);
    loop {
        match pinned.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(val) => return val,
            std::task::Poll::Pending => std::thread::yield_now(),
        }
    }
}

fn noop_adapter() -> wgpu::Adapter {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::NOOP,
        backend_options: wgpu::BackendOptions {
            noop: wgpu::NoopBackendOptions { enable: true },
            ..Default::default()
        },
        ..Default::default()
    });
    block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        .expect("noop adapter")
}

fn noop_device_and_queue(
    adapter: &wgpu::Adapter,
    limits: wgpu::Limits,
) -> (wgpu::Device, wgpu::Queue) {
    block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("material_renderer_noop_test"),
        required_features: wgpu::Features::empty(),
        required_limits: limits,
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
    }))
    .expect("noop device")
}

fn sample_project() -> crate::material_project::PreparedProject {
    let source = include_bytes!("../../../../tests/fixtures/texture/uv_panel.scene.json");
    let png = include_bytes!("../../../../tests/fixtures/texture/four-colors.png");
    let project = include_bytes!("../../../../tests/fixtures/texture/project.json");
    crate::material_project::validate_bytes(
        project,
        &crate::material_project::sha256(project),
        &BTreeMap::from([
            ("uv_panel.scene.json".into(), source.to_vec()),
            ("four-colors.png".into(), png.to_vec()),
        ]),
    )
    .unwrap()
}

#[test]
fn noop_device_exercises_renderer_upload_set_frame_draw_and_errors() {
    let adapter = noop_adapter();
    let (device, queue) = noop_device_and_queue(&adapter, wgpu::Limits::default());
    let (other_device, other_queue) = noop_device_and_queue(&adapter, wgpu::Limits::default());

    // Unsupported target format
    let err = Renderer::new(&device, wgpu::TextureFormat::Rgba8Unorm)
        .err()
        .unwrap();
    assert_eq!(err.code, "unsupported_target");

    let renderer = Renderer::new(&device, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    assert_eq!(
        renderer.target_format(),
        wgpu::TextureFormat::Rgba8UnormSrgb
    );
    let other_renderer = Renderer::new(&device, wgpu::TextureFormat::Bgra8UnormSrgb).unwrap();
    assert_eq!(
        other_renderer.target_format(),
        wgpu::TextureFormat::Bgra8UnormSrgb
    );

    let project = sample_project();
    let scene = RenderScene::from_project(&project).unwrap();

    // Wrong device on upload
    assert_eq!(
        renderer
            .upload(&other_device, &other_queue, &scene)
            .err()
            .unwrap()
            .code,
        "wrong_device"
    );

    // Texture dimension limit exceeded
    let (tiny_tex_dev, tiny_tex_queue) = noop_device_and_queue(
        &adapter,
        wgpu::Limits {
            max_texture_dimension_2d: 2,
            ..wgpu::Limits::default()
        },
    );
    let tiny_tex_renderer =
        Renderer::new(&tiny_tex_dev, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    assert_eq!(
        tiny_tex_renderer
            .upload(&tiny_tex_dev, &tiny_tex_queue, &scene)
            .err()
            .unwrap()
            .code,
        "gpu_limits"
    );

    // Vertex buffer limit exceeded
    let (tiny_buf_dev, tiny_buf_queue) = noop_device_and_queue(
        &adapter,
        wgpu::Limits {
            max_buffer_size: 16,
            ..wgpu::Limits::default()
        },
    );
    let tiny_buf_renderer =
        Renderer::new(&tiny_buf_dev, wgpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    assert_eq!(
        tiny_buf_renderer
            .upload(&tiny_buf_dev, &tiny_buf_queue, &scene)
            .err()
            .unwrap()
            .code,
        "gpu_limits"
    );

    // Successful upload, identity, set_frame, draw
    let mut gpu_scene = renderer.upload(&device, &queue, &scene).unwrap();
    assert_eq!(gpu_scene.identity().triangles, 12);

    assert_eq!(
        gpu_scene
            .set_frame(&other_queue, &Frame::default())
            .err()
            .unwrap()
            .code,
        "wrong_queue"
    );
    gpu_scene
        .set_frame(&queue, &Frame::diagnostic_panel())
        .unwrap();

    let color = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("noop_color"),
        size: wgpu::Extent3d {
            width: 16,
            height: 16,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let depth = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("noop_depth"),
        size: wgpu::Extent3d {
            width: 16,
            height: 16,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let color_view = color.create_view(&Default::default());
    let depth_view = depth.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("noop_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &color_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        assert_eq!(
            other_renderer
                .draw(&gpu_scene, &mut pass)
                .err()
                .unwrap()
                .code,
            "wrong_renderer"
        );
        renderer.draw(&gpu_scene, &mut pass).unwrap();
    }
    queue.submit([encoder.finish()]);
}
