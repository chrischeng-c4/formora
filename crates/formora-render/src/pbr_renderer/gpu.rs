//! Multi-pass `wgpu` Metal/Vulkan/DX12 PBR renderer for `.glb` scenes:
//! `Shadow (4096)` -> `GBuffer (1x View Normal + Reversed-Z Depth)` -> `SSAO` -> `Bilateral Blur`
//! -> `Sky/Ocean + 4x MSAA HDR PBR (Rgba16Float)` -> `AgX Tone Map (sRGB)`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;
use winit::window::Window;

use super::camera::{CameraState, FrameMatrices};
use super::glb::{
    AlphaMode, DecodedTexture, LoadedGlbScene, MAX_TEXTURE_DIMENSION, PbrVertex, TextureRef,
    TextureSamplerSpec, WrapMode, load_glb_file,
};
use super::{BackdropMode, RenderGlbOptions, RenderGlbReport, validate_render_paths};

/// World height of the `--ocean-horizon` water plane, in metres.
const WATER_Z: f64 = -0.08;

pub const SHADOW_SHADER: &str = include_str!("shadow.wgsl");
pub const GBUFFER_SHADER: &str = include_str!("gbuffer.wgsl");
pub const SSAO_SHADER: &str = include_str!("ssao.wgsl");
pub const SSAO_BLUR_SHADER: &str = include_str!("ssao_blur.wgsl");
pub const SKY_SHADER: &str = include_str!("sky.wgsl");
pub const PBR_SHADER: &str = include_str!("pbr.wgsl");
pub const POST_SHADER: &str = include_str!("post.wgsl");

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ShadowFrameUniform {
    light_view_proj: [[f32; 4]; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ShadowMatUniform {
    alpha_cutoff: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GBufferFrameUniform {
    view_proj: [[f32; 4]; 4],
    view: [[f32; 4]; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SsaoParamsUniform {
    proj: [[f32; 4]; 4],
    inv_proj: [[f32; 4]; 4],
    viewport_and_radius: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SkyUniform {
    inv_view_proj: [[f32; 4]; 4],
    eye_and_horizon: [f32; 4],
    sun_and_flags: [f32; 4],
    scene_center_and_span: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PbrFrameUniform {
    view_proj: [[f32; 4]; 4],
    light_view_proj: [[f32; 4]; 4],
    eye_and_span: [f32; 4],
    sun_and_intensity: [f32; 4],
    viewport_and_ssao: [f32; 4],
    center_and_flags: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PbrMatUniform {
    base_color: [f32; 4],
    factors: [f32; 4],
    emissive: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PostUniform {
    exposure_and_flags: [f32; 4],
}

struct GpuMesh {
    vertex_buf: wgpu::Buffer,
    index_buf: wgpu::Buffer,
    index_count: u32,
    material_index: usize,
    is_water_fade_pass: bool,
}

struct GpuMaterialBatch {
    pbr_group: wgpu::BindGroup,
    shadow_group: wgpu::BindGroup,
    double_sided: bool,
    is_blend: bool,
    _pbr_uniform: wgpu::Buffer,
    _shadow_uniform: wgpu::Buffer,
}

struct GpuTargets {
    _g_normal: wgpu::Texture,
    g_normal_view: wgpu::TextureView,
    _g_depth: wgpu::Texture,
    g_depth_view: wgpu::TextureView,
    _ssao_raw: wgpu::Texture,
    ssao_raw_view: wgpu::TextureView,
    _ssao_blur: wgpu::Texture,
    ssao_blur_view: wgpu::TextureView,
    _hdr_msaa: Option<wgpu::Texture>,
    hdr_msaa_view: Option<wgpu::TextureView>,
    _hdr_resolve: wgpu::Texture,
    hdr_resolve_view: wgpu::TextureView,
    _hdr_depth: wgpu::Texture,
    hdr_depth_view: wgpu::TextureView,
}

pub struct PbrGpuRenderer {
    _instance: wgpu::Instance,
    surface: Option<wgpu::Surface<'static>>,
    config: Option<wgpu::SurfaceConfiguration>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    target_format: wgpu::TextureFormat,
    msaa_samples: u32,
    shadow_res: u32,
    /// Height of the `--ocean-horizon` water, relative to the scene origin.
    water_z: f32,
    pub width: u32,
    pub height: u32,
    pub adapter: String,
    /// First error the device reported; wgpu would otherwise panic.
    device_error: Arc<Mutex<Option<String>>>,

    // Pipelines
    shadow_pipe: wgpu::RenderPipeline,
    shadow_cull_pipe: wgpu::RenderPipeline,
    gbuffer_pipe: wgpu::RenderPipeline,
    gbuffer_cull_pipe: wgpu::RenderPipeline,
    ssao_pipe: wgpu::RenderPipeline,
    ssao_blur_pipe: wgpu::RenderPipeline,
    sky_pipe: wgpu::RenderPipeline,
    pbr_opaque_pipe: wgpu::RenderPipeline,
    pbr_opaque_cull_pipe: wgpu::RenderPipeline,
    pbr_blend_pipe: wgpu::RenderPipeline,
    post_pipe: wgpu::RenderPipeline,

    // Layouts & samplers
    pbr_mat_layout: wgpu::BindGroupLayout,
    shadow_mat_layout: wgpu::BindGroupLayout,
    linear_clamp_sampler: wgpu::Sampler,
    linear_repeat_sampler: wgpu::Sampler,

    // Frame uniform buffers & groups
    shadow_frame_buf: wgpu::Buffer,
    shadow_frame_group: wgpu::BindGroup,
    gbuffer_frame_buf: wgpu::Buffer,
    gbuffer_frame_group: wgpu::BindGroup,
    ssao_params_buf: wgpu::Buffer,
    ssao_group: wgpu::BindGroup,
    ssao_blur_group: wgpu::BindGroup,
    sky_buf: wgpu::Buffer,
    sky_group: wgpu::BindGroup,
    pbr_frame_buf: wgpu::Buffer,
    pbr_frame_group: wgpu::BindGroup,
    post_buf: wgpu::Buffer,
    post_group: wgpu::BindGroup,

    // Layouts needed to rebuild resize-dependent groups
    ssao_layout: wgpu::BindGroupLayout,
    ssao_blur_layout: wgpu::BindGroupLayout,
    pbr_frame_layout: wgpu::BindGroupLayout,
    post_layout: wgpu::BindGroupLayout,

    // Render targets
    _shadow_tex: wgpu::Texture,
    shadow_view: wgpu::TextureView,
    shadow_sampler: wgpu::Sampler,
    targets: GpuTargets,

    // Uploaded GLB scene state
    meshes: Vec<GpuMesh>,
    materials: Vec<GpuMaterialBatch>,
    _gpu_textures: Vec<wgpu::Texture>,
}

/// The start of the message when there is no adapter. The operation `render.glb` has a
/// code for it.
pub(crate) const NO_ADAPTER: &str = "Failed acquiring GPU adapter";

impl PbrGpuRenderer {
    pub async fn new(
        window: Option<Arc<Window>>,
        width: u32,
        height: u32,
        requested_msaa: u32,
    ) -> Result<Self, String> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        });
        Self::new_with_instance(instance, window, width, height, requested_msaa).await
    }

    pub(crate) async fn new_with_instance(
        instance: wgpu::Instance,
        window: Option<Arc<Window>>,
        width: u32,
        height: u32,
        requested_msaa: u32,
    ) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("render dimensions must be non-zero".to_string());
        }
        let surface = window
            .map(|w| instance.create_surface(w))
            .transpose()
            .map_err(|e| format!("Failed creating GPU surface: {e}"))?;
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: surface.as_ref(),
            })
            .await
            .map_err(|e| format!("{NO_ADAPTER}: {e}"))?;
        let info = adapter.get_info();
        let adapter_name = format!("{} ({:?}, {:?})", info.name, info.backend, info.device_type);

        let adapter_limits = adapter.limits();
        let limits = wgpu::Limits {
            max_texture_dimension_2d: adapter_limits
                .max_texture_dimension_2d
                .min(MAX_TEXTURE_DIMENSION),
            max_buffer_size: adapter_limits.max_buffer_size.max(256 * 1024 * 1024),
            ..wgpu::Limits::default()
        };
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("Formora PBR GPU"),
                required_features: wgpu::Features::empty(),
                required_limits: limits,
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            })
            .await
            .map_err(|e| format!("Failed requesting GPU device: {e}"))?;

        let device_error = Arc::new(Mutex::new(None));
        let sink = device_error.clone();
        device.on_uncaptured_error(Box::new(move |error: wgpu::Error| {
            if let Ok(mut first) = sink.lock() {
                first.get_or_insert(error.to_string());
            }
        }));
        let max_side = device.limits().max_texture_dimension_2d;
        if width > max_side || height > max_side {
            return Err(format!(
                "render size {width}x{height} exceeds GPU limit {max_side}"
            ));
        }

        let config = surface.as_ref().map(|surf| {
            let caps = surf.get_capabilities(&adapter);
            let format = caps
                .formats
                .iter()
                .copied()
                .find(wgpu::TextureFormat::is_srgb)
                .unwrap_or(caps.formats[0]);
            wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format,
                width,
                height,
                present_mode: wgpu::PresentMode::AutoVsync,
                desired_maximum_frame_latency: 2,
                alpha_mode: caps.alpha_modes[0],
                view_formats: vec![],
            }
        });
        if let (Some(surf), Some(cfg)) = (&surface, &config) {
            surf.configure(&device, cfg);
        }
        let target_format = config
            .as_ref()
            .map_or(wgpu::TextureFormat::Rgba8UnormSrgb, |c| c.format);

        let msaa_samples = if requested_msaa >= 4 { 4 } else { 1 };
        let shadow_res = device.limits().max_texture_dimension_2d.min(4096);

        let linear_clamp_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pbr_linear_clamp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let linear_repeat_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pbr_aniso_repeat"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            anisotropy_clamp: 16,
            ..Default::default()
        });
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pbr_shadow_cmp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });

        let shadow_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pbr_shadow_depth"),
            size: wgpu::Extent3d {
                width: shadow_res,
                height: shadow_res,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let shadow_view = shadow_tex.create_view(&Default::default());

        let targets = create_screen_targets(&device, width, height, msaa_samples);

        // Layouts
        let shadow_frame_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("shadow_frame_layout"),
                entries: &[uniform_entry(
                    0,
                    wgpu::ShaderStages::VERTEX,
                    size_of_u64::<ShadowFrameUniform>(),
                )],
            });
        let shadow_mat_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shadow_mat_layout"),
            entries: &[
                tex2d_entry(0, wgpu::ShaderStages::FRAGMENT, false),
                sampler_entry(1, wgpu::ShaderStages::FRAGMENT),
                uniform_entry(
                    2,
                    wgpu::ShaderStages::FRAGMENT,
                    size_of_u64::<ShadowMatUniform>(),
                ),
            ],
        });

        let gbuffer_frame_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("gbuffer_frame_layout"),
                entries: &[uniform_entry(
                    0,
                    wgpu::ShaderStages::VERTEX,
                    size_of_u64::<GBufferFrameUniform>(),
                )],
            });

        let ssao_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ssao_layout"),
            entries: &[
                depth_tex_entry(0, wgpu::ShaderStages::FRAGMENT),
                tex2d_entry(1, wgpu::ShaderStages::FRAGMENT, false),
                sampler_entry(2, wgpu::ShaderStages::FRAGMENT),
                uniform_entry(
                    3,
                    wgpu::ShaderStages::FRAGMENT,
                    size_of_u64::<SsaoParamsUniform>(),
                ),
            ],
        });
        let ssao_blur_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ssao_blur_layout"),
            entries: &[
                tex2d_entry(0, wgpu::ShaderStages::FRAGMENT, false),
                depth_tex_entry(1, wgpu::ShaderStages::FRAGMENT),
            ],
        });

        let sky_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sky_layout"),
            entries: &[uniform_entry(
                0,
                wgpu::ShaderStages::FRAGMENT,
                size_of_u64::<SkyUniform>(),
            )],
        });

        let pbr_frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr_frame_layout"),
            entries: &[
                uniform_entry(
                    0,
                    wgpu::ShaderStages::VERTEX_FRAGMENT,
                    size_of_u64::<PbrFrameUniform>(),
                ),
                depth_tex_entry(1, wgpu::ShaderStages::FRAGMENT),
                cmp_sampler_entry(2, wgpu::ShaderStages::FRAGMENT),
                tex2d_entry(3, wgpu::ShaderStages::FRAGMENT, false),
                sampler_entry(4, wgpu::ShaderStages::FRAGMENT),
            ],
        });
        let pbr_mat_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pbr_mat_layout"),
            entries: &[
                tex2d_entry(0, wgpu::ShaderStages::FRAGMENT, false),
                sampler_entry(1, wgpu::ShaderStages::FRAGMENT),
                tex2d_entry(2, wgpu::ShaderStages::FRAGMENT, false),
                tex2d_entry(3, wgpu::ShaderStages::FRAGMENT, false),
                uniform_entry(
                    4,
                    wgpu::ShaderStages::FRAGMENT,
                    size_of_u64::<PbrMatUniform>(),
                ),
                sampler_entry(5, wgpu::ShaderStages::FRAGMENT),
                sampler_entry(6, wgpu::ShaderStages::FRAGMENT),
            ],
        });

        let post_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("post_layout"),
            entries: &[
                tex2d_entry(0, wgpu::ShaderStages::FRAGMENT, false),
                sampler_entry(1, wgpu::ShaderStages::FRAGMENT),
                uniform_entry(
                    2,
                    wgpu::ShaderStages::FRAGMENT,
                    size_of_u64::<PostUniform>(),
                ),
            ],
        });

        // Uniform buffers + bind groups
        let shadow_frame_buf =
            zero_uniform(&device, "shadow_frame", size_of_u64::<ShadowFrameUniform>());
        let shadow_frame_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shadow_frame_group"),
            layout: &shadow_frame_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: shadow_frame_buf.as_entire_binding(),
            }],
        });

        let gbuffer_frame_buf = zero_uniform(
            &device,
            "gbuffer_frame",
            size_of_u64::<GBufferFrameUniform>(),
        );
        let gbuffer_frame_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gbuffer_frame_group"),
            layout: &gbuffer_frame_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: gbuffer_frame_buf.as_entire_binding(),
            }],
        });

        let ssao_params_buf =
            zero_uniform(&device, "ssao_params", size_of_u64::<SsaoParamsUniform>());
        let ssao_group = build_ssao_group(
            &device,
            &ssao_layout,
            &targets,
            &linear_clamp_sampler,
            &ssao_params_buf,
        );
        let ssao_blur_group = build_ssao_blur_group(&device, &ssao_blur_layout, &targets);

        let sky_buf = zero_uniform(&device, "sky_uniform", size_of_u64::<SkyUniform>());
        let sky_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sky_group"),
            layout: &sky_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: sky_buf.as_entire_binding(),
            }],
        });

        let pbr_frame_buf = zero_uniform(&device, "pbr_frame", size_of_u64::<PbrFrameUniform>());
        let pbr_frame_group = build_pbr_frame_group(
            &device,
            &pbr_frame_layout,
            &pbr_frame_buf,
            &shadow_view,
            &shadow_sampler,
            &targets.ssao_blur_view,
            &linear_clamp_sampler,
        );

        let post_buf = zero_uniform(&device, "post_uniform", size_of_u64::<PostUniform>());
        let post_group = build_post_group(
            &device,
            &post_layout,
            &targets.hdr_resolve_view,
            &linear_clamp_sampler,
            &post_buf,
        );

        // Compile shaders & pipelines
        let shadow_mod = shader_mod(&device, "shadow_shader", SHADOW_SHADER);
        let gbuf_mod = shader_mod(&device, "gbuffer_shader", GBUFFER_SHADER);
        let ssao_mod = shader_mod(&device, "ssao_shader", SSAO_SHADER);
        let ssao_blur_mod = shader_mod(&device, "ssao_blur_shader", SSAO_BLUR_SHADER);
        let sky_mod = shader_mod(&device, "sky_shader", SKY_SHADER);
        let pbr_mod = shader_mod(&device, "pbr_shader", PBR_SHADER);
        let post_mod = shader_mod(&device, "post_shader", POST_SHADER);

        let v_stride = std::mem::size_of::<PbrVertex>() as u64;

        let shadow_pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow_pipe_layout"),
            bind_group_layouts: &[&shadow_frame_layout, &shadow_mat_layout],
            push_constant_ranges: &[],
        });
        let make_shadow_pipe = |cull: Option<wgpu::Face>| {
            crate::core::gpu::create_render_pipeline(
                &device,
                &wgpu::RenderPipelineDescriptor {
                    label: Some("shadow_pipe"),
                    layout: Some(&shadow_pipe_layout),
                    vertex: wgpu::VertexState {
                        module: &shadow_mod,
                        entry_point: Some("vs"),
                        compilation_options: Default::default(),
                        buffers: &[wgpu::VertexBufferLayout {
                            array_stride: v_stride,
                            step_mode: wgpu::VertexStepMode::Vertex,
                            attributes: &[
                                wgpu::VertexAttribute {
                                    offset: 0,
                                    shader_location: 0,
                                    format: wgpu::VertexFormat::Float32x3,
                                },
                                wgpu::VertexAttribute {
                                    offset: 24,
                                    shader_location: 1,
                                    format: wgpu::VertexFormat::Float32x2,
                                },
                            ],
                        }],
                    },
                    primitive: wgpu::PrimitiveState {
                        cull_mode: cull,
                        front_face: wgpu::FrontFace::Ccw,
                        ..Default::default()
                    },
                    depth_stencil: Some(wgpu::DepthStencilState {
                        format: wgpu::TextureFormat::Depth32Float,
                        depth_write_enabled: true,
                        depth_compare: wgpu::CompareFunction::LessEqual,
                        stencil: Default::default(),
                        bias: wgpu::DepthBiasState {
                            constant: 2,
                            slope_scale: 1.5,
                            clamp: 0.0,
                        },
                    }),
                    multisample: Default::default(),
                    fragment: Some(wgpu::FragmentState {
                        module: &shadow_mod,
                        entry_point: Some("fs"),
                        compilation_options: Default::default(),
                        targets: &[],
                    }),
                    multiview: None,
                    cache: None,
                },
            )
        };
        let shadow_pipe = make_shadow_pipe(None);
        let shadow_cull_pipe = make_shadow_pipe(Some(wgpu::Face::Back));

        let gbuf_pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gbuffer_pipe_layout"),
            bind_group_layouts: &[&gbuffer_frame_layout],
            push_constant_ranges: &[],
        });
        let make_gbuf_pipe = |cull: Option<wgpu::Face>| {
            crate::core::gpu::create_render_pipeline(
                &device,
                &wgpu::RenderPipelineDescriptor {
                    label: Some("gbuffer_pipe"),
                    layout: Some(&gbuf_pipe_layout),
                    vertex: wgpu::VertexState {
                        module: &gbuf_mod,
                        entry_point: Some("vs"),
                        compilation_options: Default::default(),
                        buffers: &[wgpu::VertexBufferLayout {
                            array_stride: v_stride,
                            step_mode: wgpu::VertexStepMode::Vertex,
                            attributes: &[
                                wgpu::VertexAttribute {
                                    offset: 0,
                                    shader_location: 0,
                                    format: wgpu::VertexFormat::Float32x3,
                                },
                                wgpu::VertexAttribute {
                                    offset: 12,
                                    shader_location: 1,
                                    format: wgpu::VertexFormat::Float32x3,
                                },
                            ],
                        }],
                    },
                    primitive: wgpu::PrimitiveState {
                        cull_mode: cull,
                        front_face: wgpu::FrontFace::Ccw,
                        ..Default::default()
                    },
                    depth_stencil: Some(wgpu::DepthStencilState {
                        format: wgpu::TextureFormat::Depth32Float,
                        depth_write_enabled: true,
                        depth_compare: wgpu::CompareFunction::Greater,
                        stencil: Default::default(),
                        bias: Default::default(),
                    }),
                    multisample: Default::default(),
                    fragment: Some(wgpu::FragmentState {
                        module: &gbuf_mod,
                        entry_point: Some("fs"),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: wgpu::TextureFormat::Rgba16Float,
                            blend: None,
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                    }),
                    multiview: None,
                    cache: None,
                },
            )
        };
        let gbuffer_pipe = make_gbuf_pipe(None);
        let gbuffer_cull_pipe = make_gbuf_pipe(Some(wgpu::Face::Back));

        let ssao_pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ssao_pipe_layout"),
            bind_group_layouts: &[&ssao_layout],
            push_constant_ranges: &[],
        });
        let ssao_pipe = fullscreen_pipe(
            &device,
            "ssao_pipe",
            &ssao_pipe_layout,
            &ssao_mod,
            wgpu::TextureFormat::R8Unorm,
            1,
            None,
        );

        let ssao_blur_pipe_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("ssao_blur_pipe_layout"),
                bind_group_layouts: &[&ssao_blur_layout],
                push_constant_ranges: &[],
            });
        let ssao_blur_pipe = fullscreen_pipe(
            &device,
            "ssao_blur_pipe",
            &ssao_blur_pipe_layout,
            &ssao_blur_mod,
            wgpu::TextureFormat::R8Unorm,
            1,
            None,
        );

        let sky_pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sky_pipe_layout"),
            bind_group_layouts: &[&sky_layout],
            push_constant_ranges: &[],
        });
        let sky_pipe = fullscreen_pipe(
            &device,
            "sky_pipe",
            &sky_pipe_layout,
            &sky_mod,
            wgpu::TextureFormat::Rgba16Float,
            msaa_samples,
            Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: Default::default(),
                bias: Default::default(),
            }),
        );

        let pbr_pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pbr_pipe_layout"),
            bind_group_layouts: &[&pbr_frame_layout, &pbr_mat_layout],
            push_constant_ranges: &[],
        });
        let pbr_attrs = wgpu::vertex_attr_array![
            0 => Float32x3,
            1 => Float32x3,
            2 => Float32x2,
            3 => Float32x4,
            4 => Float32x4
        ];
        let make_pbr_pipe = |cull: Option<wgpu::Face>, blend: bool| {
            crate::core::gpu::create_render_pipeline(
                &device,
                &wgpu::RenderPipelineDescriptor {
                    label: Some("pbr_pipe"),
                    layout: Some(&pbr_pipe_layout),
                    vertex: wgpu::VertexState {
                        module: &pbr_mod,
                        entry_point: Some("vs"),
                        compilation_options: Default::default(),
                        buffers: &[wgpu::VertexBufferLayout {
                            array_stride: v_stride,
                            step_mode: wgpu::VertexStepMode::Vertex,
                            attributes: &pbr_attrs,
                        }],
                    },
                    primitive: wgpu::PrimitiveState {
                        cull_mode: cull,
                        front_face: wgpu::FrontFace::Ccw,
                        ..Default::default()
                    },
                    depth_stencil: Some(wgpu::DepthStencilState {
                        format: wgpu::TextureFormat::Depth32Float,
                        depth_write_enabled: !blend,
                        depth_compare: if blend {
                            wgpu::CompareFunction::GreaterEqual
                        } else {
                            wgpu::CompareFunction::Greater
                        },
                        stencil: Default::default(),
                        bias: Default::default(),
                    }),
                    multisample: wgpu::MultisampleState {
                        count: msaa_samples,
                        mask: !0,
                        alpha_to_coverage_enabled: false,
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &pbr_mod,
                        entry_point: Some("fs"),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: wgpu::TextureFormat::Rgba16Float,
                            blend: if blend {
                                Some(wgpu::BlendState::ALPHA_BLENDING)
                            } else {
                                None
                            },
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                    }),
                    multiview: None,
                    cache: None,
                },
            )
        };
        let pbr_opaque_pipe = make_pbr_pipe(None, false);
        let pbr_opaque_cull_pipe = make_pbr_pipe(Some(wgpu::Face::Back), false);
        let pbr_blend_pipe = make_pbr_pipe(None, true);

        let post_pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("post_pipe_layout"),
            bind_group_layouts: &[&post_layout],
            push_constant_ranges: &[],
        });
        let post_pipe = fullscreen_pipe(
            &device,
            "post_pipe",
            &post_pipe_layout,
            &post_mod,
            target_format,
            1,
            None,
        );

        Ok(Self {
            _instance: instance,
            surface,
            config,
            device,
            queue,
            target_format,
            msaa_samples,
            shadow_res,
            water_z: WATER_Z as f32,
            width,
            height,
            adapter: adapter_name,
            device_error,
            shadow_pipe,
            shadow_cull_pipe,
            gbuffer_pipe,
            gbuffer_cull_pipe,
            ssao_pipe,
            ssao_blur_pipe,
            sky_pipe,
            pbr_opaque_pipe,
            pbr_opaque_cull_pipe,
            pbr_blend_pipe,
            post_pipe,
            pbr_mat_layout,
            shadow_mat_layout,
            linear_clamp_sampler,
            linear_repeat_sampler,
            shadow_frame_buf,
            shadow_frame_group,
            gbuffer_frame_buf,
            gbuffer_frame_group,
            ssao_params_buf,
            ssao_group,
            ssao_blur_group,
            sky_buf,
            sky_group,
            pbr_frame_buf,
            pbr_frame_group,
            post_buf,
            post_group,
            ssao_layout,
            ssao_blur_layout,
            pbr_frame_layout,
            post_layout,
            _shadow_tex: shadow_tex,
            shadow_view,
            shadow_sampler,
            targets,
            meshes: Vec::new(),
            materials: Vec::new(),
            _gpu_textures: Vec::new(),
        })
    }

    fn check_device(&self) -> Result<(), String> {
        match self.device_error.lock() {
            Ok(first) => match first.as_ref() {
                Some(error) => Err(format!("GPU error: {error}")),
                None => Ok(()),
            },
            Err(_) => Err("GPU error state is poisoned".to_string()),
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 || (self.width == width && self.height == height) {
            return;
        }
        self.width = width;
        self.height = height;
        if let (Some(surf), Some(cfg)) = (&self.surface, &mut self.config) {
            cfg.width = width;
            cfg.height = height;
            surf.configure(&self.device, cfg);
        }
        self.targets = create_screen_targets(&self.device, width, height, self.msaa_samples);
        self.ssao_group = build_ssao_group(
            &self.device,
            &self.ssao_layout,
            &self.targets,
            &self.linear_clamp_sampler,
            &self.ssao_params_buf,
        );
        self.ssao_blur_group =
            build_ssao_blur_group(&self.device, &self.ssao_blur_layout, &self.targets);
        self.pbr_frame_group = build_pbr_frame_group(
            &self.device,
            &self.pbr_frame_layout,
            &self.pbr_frame_buf,
            &self.shadow_view,
            &self.shadow_sampler,
            &self.targets.ssao_blur_view,
            &self.linear_clamp_sampler,
        );
        self.post_group = build_post_group(
            &self.device,
            &self.post_layout,
            &self.targets.hdr_resolve_view,
            &self.linear_clamp_sampler,
            &self.post_buf,
        );
    }

    pub fn upload_scene(&mut self, scene: &LoadedGlbScene) -> Result<(), String> {
        self.meshes.clear();
        self.materials.clear();
        self._gpu_textures.clear();
        self.water_z = (WATER_Z - scene.origin[2]) as f32;

        let limits = self.device.limits();

        // Fallback default PBR textures
        let white_tex = upload_mip_texture(
            &self.device,
            &self.queue,
            &DecodedTexture {
                width: 1,
                height: 1,
                is_srgb: false,
                mips: vec![vec![255, 255, 255, 255]],
            },
        );
        let flat_normal_tex = upload_mip_texture(
            &self.device,
            &self.queue,
            &DecodedTexture {
                width: 1,
                height: 1,
                is_srgb: false,
                mips: vec![vec![128, 128, 255, 255]],
            },
        );
        let white_view = white_tex.create_view(&Default::default());
        let flat_normal_view = flat_normal_tex.create_view(&Default::default());
        self._gpu_textures.push(white_tex);
        self._gpu_textures.push(flat_normal_tex);

        let mut tex_views: Vec<wgpu::TextureView> = Vec::with_capacity(scene.textures.len());

        for tex in &scene.textures {
            if tex.width > limits.max_texture_dimension_2d
                || tex.height > limits.max_texture_dimension_2d
            {
                return Err(format!(
                    "Texture {}x{} exceeds GPU limit {}",
                    tex.width, tex.height, limits.max_texture_dimension_2d
                ));
            }
            let gpu_tex = upload_mip_texture(&self.device, &self.queue, tex);
            tex_views.push(gpu_tex.create_view(&Default::default()));
            self._gpu_textures.push(gpu_tex);
        }

        let mut samplers: HashMap<TextureSamplerSpec, wgpu::Sampler> = HashMap::new();
        for mat in &scene.materials {
            for slot in [
                mat.base_color_tex,
                mat.normal_tex,
                mat.metallic_roughness_tex,
            ]
            .into_iter()
            .flatten()
            {
                samplers
                    .entry(slot.sampler)
                    .or_insert_with(|| create_gltf_sampler(&self.device, slot.sampler));
            }
        }

        let mut water_flags = vec![false; scene.materials.len()];
        for (idx, mat) in scene.materials.iter().enumerate() {
            let name_l = mat.name.to_ascii_lowercase();
            let is_water = ["water", "ocean", "sea", "river", "lake", "harbor", "canal"]
                .iter()
                .any(|k| name_l.contains(k));
            let is_glass = ["glass", "tower", "landmark"]
                .iter()
                .any(|k| name_l.contains(k));
            let is_terrain = ["terrain", "ground", "ortho", "dem", "park", "forest"]
                .iter()
                .any(|k| name_l.contains(k));
            water_flags[idx] = is_water;

            let bind = |slot: Option<TextureRef>, fallback| match slot {
                Some(t) => (&tex_views[t.index], &samplers[&t.sampler]),
                None => (fallback, &self.linear_repeat_sampler),
            };
            let (base_view, base_samp) = bind(mat.base_color_tex, &white_view);
            let (normal_view, normal_samp) = bind(mat.normal_tex, &flat_normal_view);
            let (mr_view, mr_samp) = bind(mat.metallic_roughness_tex, &white_view);

            let mut m_flags: u32 = 0;
            if mat.alpha_mode == AlphaMode::Mask {
                m_flags |= 1;
            }
            if mat.double_sided {
                m_flags |= 2;
            }
            if is_water {
                m_flags |= 4;
            }
            if is_glass {
                m_flags |= 8;
            }
            if is_terrain {
                m_flags |= 16;
            }

            let pbr_u = PbrMatUniform {
                base_color: mat.base_color_factor,
                factors: [
                    mat.metallic_factor,
                    mat.roughness_factor,
                    mat.normal_scale,
                    mat.alpha_cutoff,
                ],
                emissive: [
                    mat.emissive_factor[0],
                    mat.emissive_factor[1],
                    mat.emissive_factor[2],
                    m_flags as f32,
                ],
            };
            let pbr_u_buf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("pbr_mat_u"),
                    contents: bytemuck::bytes_of(&pbr_u),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
            let pbr_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("pbr_mat_group"),
                layout: &self.pbr_mat_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(base_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(base_samp),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(normal_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(mr_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: pbr_u_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::Sampler(normal_samp),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::Sampler(mr_samp),
                    },
                ],
            });

            let shadow_u = ShadowMatUniform {
                alpha_cutoff: [
                    mat.base_color_factor[3],
                    if mat.alpha_mode == AlphaMode::Mask {
                        1.0
                    } else {
                        0.0
                    },
                    mat.alpha_cutoff,
                    0.0,
                ],
            };
            let shadow_u_buf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("shadow_mat_u"),
                    contents: bytemuck::bytes_of(&shadow_u),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
            let shadow_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("shadow_mat_group"),
                layout: &self.shadow_mat_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(base_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(base_samp),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: shadow_u_buf.as_entire_binding(),
                    },
                ],
            });

            self.materials.push(GpuMaterialBatch {
                pbr_group,
                shadow_group,
                double_sided: mat.double_sided,
                is_blend: mat.alpha_mode == AlphaMode::Blend,
                _pbr_uniform: pbr_u_buf,
                _shadow_uniform: shadow_u_buf,
            });
        }

        for prim in &scene.primitives {
            // A failed mapped-at-creation buffer panics, so check first.
            let largest = (std::mem::size_of_val(prim.vertices.as_slice()))
                .max(std::mem::size_of_val(prim.indices.as_slice()));
            if largest as u64 > limits.max_buffer_size {
                return Err(format!(
                    "mesh '{}' needs a {largest}-byte buffer; the GPU limit is {}",
                    prim.name, limits.max_buffer_size
                ));
            }
            let v_buf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("pbr_vertices"),
                    contents: bytemuck::cast_slice(&prim.vertices),
                    usage: wgpu::BufferUsages::VERTEX,
                });
            let i_buf = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("pbr_indices"),
                    contents: bytemuck::cast_slice(&prim.indices),
                    usage: wgpu::BufferUsages::INDEX,
                });
            self.meshes.push(GpuMesh {
                vertex_buf: v_buf,
                index_buf: i_buf,
                index_count: prim.indices.len() as u32,
                material_index: prim.material_index,
                is_water_fade_pass: water_flags[prim.material_index] && prim.is_backdrop_like,
            });
        }

        Ok(())
    }

    pub fn encode_frame(
        &self,
        cam: &CameraState,
        opts: &RenderGlbOptions,
        final_target_view: &wgpu::TextureView,
    ) -> FrameMatrices {
        let mats = cam.build_matrices(
            self.width,
            self.height,
            opts.sun_azim_deg,
            opts.sun_elev_deg,
            self.shadow_res,
        );
        let center = ((cam.bbox_min + cam.bbox_max) * 0.5).as_vec3();

        let shadow_u = ShadowFrameUniform {
            light_view_proj: mats.light_view_proj.to_cols_array_2d(),
        };
        self.queue
            .write_buffer(&self.shadow_frame_buf, 0, bytemuck::bytes_of(&shadow_u));

        let gbuf_u = GBufferFrameUniform {
            view_proj: mats.view_proj.to_cols_array_2d(),
            view: mats.view.to_cols_array_2d(),
        };
        self.queue
            .write_buffer(&self.gbuffer_frame_buf, 0, bytemuck::bytes_of(&gbuf_u));

        let ssao_u = SsaoParamsUniform {
            proj: mats.proj.to_cols_array_2d(),
            inv_proj: mats.inv_proj.to_cols_array_2d(),
            viewport_and_radius: [
                self.width as f32,
                self.height as f32,
                // Smallest and largest occlusion radius.
                (mats.scene_diag * 0.06).min(0.2),
                (mats.scene_diag * 0.08).max(mats.scene_diag.min(2.0)),
            ],
        };
        self.queue
            .write_buffer(&self.ssao_params_buf, 0, bytemuck::bytes_of(&ssao_u));

        let mut sky_flags: u32 = 0;
        if opts.backdrop == BackdropMode::Studio {
            sky_flags |= 1;
        }
        if opts.ocean_horizon {
            sky_flags |= 2;
        }
        let sky_u = SkyUniform {
            inv_view_proj: mats.inv_view_proj.to_cols_array_2d(),
            eye_and_horizon: [mats.eye.x, mats.eye.y, mats.eye.z, self.water_z],
            sun_and_flags: [
                mats.sun_dir.x,
                mats.sun_dir.y,
                mats.sun_dir.z,
                sky_flags as f32,
            ],
            scene_center_and_span: [center.x, center.y, center.z, mats.scene_diag],
        };
        self.queue
            .write_buffer(&self.sky_buf, 0, bytemuck::bytes_of(&sky_u));

        let pbr_flags: u32 = u32::from(opts.ocean_horizon);
        let pbr_u = PbrFrameUniform {
            view_proj: mats.view_proj.to_cols_array_2d(),
            light_view_proj: mats.light_view_proj.to_cols_array_2d(),
            eye_and_span: [mats.eye.x, mats.eye.y, mats.eye.z, mats.scene_diag],
            sun_and_intensity: [
                mats.sun_dir.x,
                mats.sun_dir.y,
                mats.sun_dir.z,
                opts.sun_intensity,
            ],
            viewport_and_ssao: [
                self.width as f32,
                self.height as f32,
                if opts.ssao { 0.85 } else { 0.0 },
                opts.sky_strength,
            ],
            center_and_flags: [center.x, center.y, center.z, pbr_flags as f32],
        };
        self.queue
            .write_buffer(&self.pbr_frame_buf, 0, bytemuck::bytes_of(&pbr_u));

        let post_u = PostUniform {
            exposure_and_flags: [opts.exposure, 0.0, 0.0, 0.0],
        };
        self.queue
            .write_buffer(&self.post_buf, 0, bytemuck::bytes_of(&post_u));

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pbr_frame_encoder"),
            });

        // 1. Directional sun shadow depth pass (4096x4096)
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pbr_shadow_pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_bind_group(0, &self.shadow_frame_group, &[]);
            for mesh in &self.meshes {
                let mat = &self.materials[mesh.material_index];
                if mat.double_sided {
                    pass.set_pipeline(&self.shadow_pipe);
                } else {
                    pass.set_pipeline(&self.shadow_cull_pipe);
                }
                pass.set_bind_group(1, &mat.shadow_group, &[]);
                pass.set_vertex_buffer(0, mesh.vertex_buf.slice(..));
                pass.set_index_buffer(mesh.index_buf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..mesh.index_count, 0, 0..1);
            }
        }

        // 2 & 3. GBuffer + SSAO + Bilateral blur (when enabled)
        if opts.ssao {
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("pbr_gbuffer_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.targets.g_normal_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.5,
                                g: 0.5,
                                b: 1.0,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &self.targets.g_depth_view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(0.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                pass.set_bind_group(0, &self.gbuffer_frame_group, &[]);
                for mesh in &self.meshes {
                    let mat = &self.materials[mesh.material_index];
                    if mat.double_sided {
                        pass.set_pipeline(&self.gbuffer_pipe);
                    } else {
                        pass.set_pipeline(&self.gbuffer_cull_pipe);
                    }
                    pass.set_vertex_buffer(0, mesh.vertex_buf.slice(..));
                    pass.set_index_buffer(mesh.index_buf.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..mesh.index_count, 0, 0..1);
                }
            }
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("pbr_ssao_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.targets.ssao_raw_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                pass.set_pipeline(&self.ssao_pipe);
                pass.set_bind_group(0, &self.ssao_group, &[]);
                pass.draw(0..3, 0..1);
            }
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("pbr_ssao_blur_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.targets.ssao_blur_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                pass.set_pipeline(&self.ssao_blur_pipe);
                pass.set_bind_group(0, &self.ssao_blur_group, &[]);
                pass.draw(0..3, 0..1);
            }
        }

        // 4. HDR Sky + 4x MSAA PBR Forward Pass -> resolves to hdr_resolve
        {
            let (hdr_view, resolve_target) = match &self.targets.hdr_msaa_view {
                Some(msaa_v) => (msaa_v, Some(&self.targets.hdr_resolve_view)),
                None => (&self.targets.hdr_resolve_view, None),
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pbr_hdr_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: hdr_view,
                    depth_slice: None,
                    resolve_target,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.targets.hdr_depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            // Background sky / studio / horizon ocean
            pass.set_pipeline(&self.sky_pipe);
            pass.set_bind_group(0, &self.sky_group, &[]);
            pass.draw(0..3, 0..1);

            // Opaque & alpha-mask meshes
            pass.set_bind_group(0, &self.pbr_frame_group, &[]);
            for mesh in &self.meshes {
                let mat = &self.materials[mesh.material_index];
                if mat.is_blend || (opts.ocean_horizon && mesh.is_water_fade_pass) {
                    continue;
                }
                if mat.double_sided {
                    pass.set_pipeline(&self.pbr_opaque_pipe);
                } else {
                    pass.set_pipeline(&self.pbr_opaque_cull_pipe);
                }
                pass.set_bind_group(1, &mat.pbr_group, &[]);
                pass.set_vertex_buffer(0, mesh.vertex_buf.slice(..));
                pass.set_index_buffer(mesh.index_buf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..mesh.index_count, 0, 0..1);
            }

            // Blended meshes (when ocean_horizon is active, the continuous sky.wgsl ocean renders seam-free)
            pass.set_pipeline(&self.pbr_blend_pipe);
            pass.set_bind_group(0, &self.pbr_frame_group, &[]);
            for mesh in &self.meshes {
                let mat = &self.materials[mesh.material_index];
                if !mat.is_blend || (opts.ocean_horizon && mesh.is_water_fade_pass) {
                    continue;
                }
                pass.set_bind_group(1, &mat.pbr_group, &[]);
                pass.set_vertex_buffer(0, mesh.vertex_buf.slice(..));
                pass.set_index_buffer(mesh.index_buf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..mesh.index_count, 0, 0..1);
            }
        }

        // 5. AgX Post Tone Mapping -> sRGB Target
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pbr_post_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: final_target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.post_pipe);
            pass.set_bind_group(0, &self.post_group, &[]);
            pass.draw(0..3, 0..1);
        }

        self.queue.submit([encoder.finish()]);
        mats
    }

    pub fn draw_window(
        &mut self,
        cam: &CameraState,
        opts: &RenderGlbOptions,
    ) -> Result<(), String> {
        let Some(surf) = &self.surface else {
            return Err("renderer has no window surface".to_string());
        };
        let frame = match surf.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                if let Some(cfg) = &self.config {
                    surf.configure(&self.device, cfg);
                }
                return Ok(());
            }
            Err(wgpu::SurfaceError::Timeout | wgpu::SurfaceError::Other) => return Ok(()),
            Err(e) => return Err(format!("Surface error: {e}")),
        };
        let view = frame.texture.create_view(&Default::default());
        self.encode_frame(cam, opts, &view);
        frame.present();
        self.check_device()
    }

    pub fn capture_png(
        &self,
        cam: &CameraState,
        opts: &RenderGlbOptions,
        out_path: &Path,
    ) -> Result<(FrameMatrices, f64), String> {
        let t_gpu0 = Instant::now();
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pbr_capture_target"),
            size: wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let target_view = target.create_view(&Default::default());
        let mats = self.encode_frame(cam, opts, &target_view);

        let row = (self.width * 4).div_ceil(256) * 256;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pbr_capture_readback"),
            size: row as u64 * self.height as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut copy_enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pbr_copy_readback"),
            });
        copy_enc.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(self.height),
                },
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit([copy_enc.finish()]);

        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.device
            .poll(wgpu::PollType::Wait)
            .map_err(|e| format!("GPU poll failed: {e}"))?;
        rx.recv()
            .map_err(|e| format!("GPU map recv failed: {e}"))?
            .map_err(|e| format!("GPU map failed: {e}"))?;

        let gpu_ms = t_gpu0.elapsed().as_secs_f64() * 1000.0;

        let mapped = buffer.slice(..).get_mapped_range();
        let mut rgba = Vec::with_capacity((self.width * self.height * 4) as usize);
        for line in mapped.chunks(row as usize) {
            rgba.extend_from_slice(&line[..self.width as usize * 4]);
        }
        let rgba = swap_bgra_if_needed(self.target_format, rgba);
        drop(mapped);
        buffer.unmap();

        self.check_device()?;
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    format!("Failed creating output directory {}: {e}", parent.display())
                })?;
            }
        }

        write_png(out_path, self.width, self.height, &rgba)?;

        Ok((mats, gpu_ms))
    }
}

/// Write beside the output, then rename over it. Writing into an existing file
/// would change every hard link to it, and a failure would leave half a PNG.
fn write_png(out_path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    let name = out_path
        .file_name()
        .ok_or_else(|| format!("{} is not a file name", out_path.display()))?;
    let mut temporary_name = std::ffi::OsString::from(".");
    temporary_name.push(name);
    temporary_name.push(format!(".{}.tmp", std::process::id()));
    let temporary = out_path.with_file_name(temporary_name);

    let fail = |e: String| format!("Failed writing PNG {}: {e}", out_path.display());
    let file = std::fs::File::create_new(&temporary).map_err(|e| fail(e.to_string()))?;
    let written = (|| -> Result<(), String> {
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| e.to_string())?;
        writer.write_image_data(rgba).map_err(|e| e.to_string())?;
        writer.finish().map_err(|e| e.to_string())?;
        std::fs::rename(&temporary, out_path).map_err(|e| e.to_string())
    })();
    written.map_err(|e| {
        // Best effort: the first error is the one to report.
        let _ = std::fs::remove_file(&temporary);
        fail(e)
    })
}

/// High-level one-shot headless PNG render of any glTF 2.0 `.glb` file.
pub fn render_glb_png(
    glb_path: &Path,
    out_path: &Path,
    opts: &RenderGlbOptions,
) -> Result<RenderGlbReport, String> {
    let t0 = Instant::now();
    opts.validate()?;
    validate_render_paths(glb_path, out_path)?;
    let scene = load_glb_file(glb_path)?;
    draw_glb_png(&scene, out_path, opts, t0)
}

/// [`render_glb_png`] of a file that is loaded and with options that are valid.
/// `started` is when the work began, for the report.
pub(crate) fn draw_glb_png(
    scene: &LoadedGlbScene,
    out_path: &Path,
    opts: &RenderGlbOptions,
    started: Instant,
) -> Result<RenderGlbReport, String> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        ..Default::default()
    });
    draw_glb_png_with_instance(instance, scene, out_path, opts, started)
}

pub(crate) fn draw_glb_png_with_instance(
    instance: wgpu::Instance,
    scene: &LoadedGlbScene,
    out_path: &Path,
    opts: &RenderGlbOptions,
    started: Instant,
) -> Result<RenderGlbReport, String> {
    let (bmin, bmax) = if opts.focus_core {
        (scene.core_bbox_min, scene.core_bbox_max)
    } else {
        (scene.full_bbox_min, scene.full_bbox_max)
    };
    let cam = CameraState::fit_from_options(bmin, bmax, opts);
    let mut renderer = pollster::block_on(PbrGpuRenderer::new_with_instance(
        instance,
        None,
        opts.width,
        opts.height,
        opts.msaa_samples,
    ))?;
    renderer.upload_scene(scene)?;
    let (mats, gpu_ms) = renderer.capture_png(&cam, opts, out_path)?;
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;

    Ok(RenderGlbReport {
        output: out_path.display().to_string(),
        width: opts.width,
        height: opts.height,
        gpu: renderer.adapter,
        meshes: scene.mesh_count,
        primitives: scene.primitives.len(),
        triangles: scene.triangle_count,
        textures: scene.textures.len(),
        total_ms,
        gpu_render_ms: gpu_ms,
        camera_distance: mats.camera_distance,
        max_ndc_fill: mats.max_ndc_fill,
    })
}

fn swap_bgra_if_needed(format: wgpu::TextureFormat, mut rgba: Vec<u8>) -> Vec<u8> {
    if matches!(
        format,
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
    ) {
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
    }
    rgba
}

fn size_of_u64<T>() -> u64 {
    std::mem::size_of::<T>() as u64
}

fn uniform_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    min_bytes: u64,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: wgpu::BufferSize::new(min_bytes),
        },
        count: None,
    }
}

fn tex2d_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    multisampled: bool,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float {
                filterable: !multisampled,
            },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled,
        },
        count: None,
    }
}

fn depth_tex_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Depth,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn sampler_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

fn cmp_sampler_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
        count: None,
    }
}

fn zero_uniform(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn shader_mod(device: &wgpu::Device, label: &str, src: &str) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(src.into()),
    })
}

fn fullscreen_pipe(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    sample_count: u32,
    depth_stencil: Option<wgpu::DepthStencilState>,
) -> wgpu::RenderPipeline {
    crate::core::gpu::create_render_pipeline(
        device,
        &wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil,
            multisample: wgpu::MultisampleState {
                count: sample_count,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        },
    )
}

fn create_screen_targets(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    msaa_samples: u32,
) -> GpuTargets {
    let make_tex =
        |label: &str, format: wgpu::TextureFormat, samples: u32, usage: wgpu::TextureUsages| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
    let g_normal = make_tex(
        "pbr_g_normal",
        wgpu::TextureFormat::Rgba16Float,
        1,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let g_normal_view = g_normal.create_view(&Default::default());
    let g_depth = make_tex(
        "pbr_g_depth",
        wgpu::TextureFormat::Depth32Float,
        1,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let g_depth_view = g_depth.create_view(&Default::default());

    let ssao_raw = make_tex(
        "pbr_ssao_raw",
        wgpu::TextureFormat::R8Unorm,
        1,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let ssao_raw_view = ssao_raw.create_view(&Default::default());
    let ssao_blur = make_tex(
        "pbr_ssao_blur",
        wgpu::TextureFormat::R8Unorm,
        1,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let ssao_blur_view = ssao_blur.create_view(&Default::default());

    let hdr_resolve = make_tex(
        "pbr_hdr_resolve",
        wgpu::TextureFormat::Rgba16Float,
        1,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let hdr_resolve_view = hdr_resolve.create_view(&Default::default());

    let hdr_msaa = if msaa_samples > 1 {
        Some(make_tex(
            "pbr_hdr_msaa",
            wgpu::TextureFormat::Rgba16Float,
            msaa_samples,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        ))
    } else {
        None
    };
    let hdr_msaa_view = hdr_msaa
        .as_ref()
        .map(|t| t.create_view(&Default::default()));

    let hdr_depth = make_tex(
        "pbr_hdr_depth",
        wgpu::TextureFormat::Depth32Float,
        msaa_samples,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let hdr_depth_view = hdr_depth.create_view(&Default::default());

    GpuTargets {
        _g_normal: g_normal,
        g_normal_view,
        _g_depth: g_depth,
        g_depth_view,
        _ssao_raw: ssao_raw,
        ssao_raw_view,
        _ssao_blur: ssao_blur,
        ssao_blur_view,
        _hdr_msaa: hdr_msaa,
        hdr_msaa_view,
        _hdr_resolve: hdr_resolve,
        hdr_resolve_view,
        _hdr_depth: hdr_depth,
        hdr_depth_view,
    }
}

fn build_ssao_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    targets: &GpuTargets,
    sampler: &wgpu::Sampler,
    params: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("ssao_group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&targets.g_depth_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&targets.g_normal_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: params.as_entire_binding(),
            },
        ],
    })
}

fn build_ssao_blur_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    targets: &GpuTargets,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("ssao_blur_group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&targets.ssao_raw_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&targets.g_depth_view),
            },
        ],
    })
}

fn build_pbr_frame_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    frame_buf: &wgpu::Buffer,
    shadow_view: &wgpu::TextureView,
    shadow_sampler: &wgpu::Sampler,
    ao_view: &wgpu::TextureView,
    linear_sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("pbr_frame_group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: frame_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(shadow_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(shadow_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(ao_view),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::Sampler(linear_sampler),
            },
        ],
    })
}

fn build_post_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    hdr_view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
    post_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("post_group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(hdr_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: post_buf.as_entire_binding(),
            },
        ],
    })
}

fn upload_mip_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    tex: &DecodedTexture,
) -> wgpu::Texture {
    let format = if tex.is_srgb {
        wgpu::TextureFormat::Rgba8UnormSrgb
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };
    let mip_level_count = tex.mips.len().max(1) as u32;
    let gpu_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pbr_glb_tex"),
        size: wgpu::Extent3d {
            width: tex.width,
            height: tex.height,
            depth_or_array_layers: 1,
        },
        mip_level_count,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });

    let mut w = tex.width;
    let mut h = tex.height;
    for (level, bytes) in tex.mips.iter().enumerate() {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &gpu_tex,
                mip_level: level as u32,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    gpu_tex
}

fn create_gltf_sampler(device: &wgpu::Device, spec: TextureSamplerSpec) -> wgpu::Sampler {
    let to_addr = |w: WrapMode| match w {
        WrapMode::Repeat => wgpu::AddressMode::Repeat,
        WrapMode::ClampToEdge => wgpu::AddressMode::ClampToEdge,
        WrapMode::MirroredRepeat => wgpu::AddressMode::MirrorRepeat,
    };
    let filter = if spec.linear {
        wgpu::FilterMode::Linear
    } else {
        wgpu::FilterMode::Nearest
    };
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("gltf_sampler"),
        address_mode_u: to_addr(spec.wrap_u),
        address_mode_v: to_addr(spec.wrap_v),
        address_mode_w: wgpu::AddressMode::Repeat,
        mag_filter: filter,
        min_filter: filter,
        mipmap_filter: wgpu::FilterMode::Linear,
        anisotropy_clamp: if spec.linear { 16 } else { 1 },
        ..Default::default()
    })
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn swap_bgra_swaps_red_and_blue_channels_only_for_bgra() {
        let px = vec![10, 20, 30, 255];
        assert_eq!(
            swap_bgra_if_needed(wgpu::TextureFormat::Bgra8UnormSrgb, px.clone()),
            vec![30, 20, 10, 255]
        );
        assert_eq!(
            swap_bgra_if_needed(wgpu::TextureFormat::Rgba8UnormSrgb, px.clone()),
            px
        );
    }
}
