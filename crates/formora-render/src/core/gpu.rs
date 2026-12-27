//! Layers 2 & 3 of the unified rendering core: GPU resources, centralized pipeline creation,
//! adapter discovery, and the `Rgba16Float` HDR pass graph.
#[cfg(feature = "preview")]
use super::extract::{ExtractedLight, ExtractedScene, ExtractedVertex, split_vertex_ranges};
#[cfg(feature = "preview")]
use super::{HDR_BLIT_SHADER, UNIFIED_SHADER};
use super::{INTERNAL_HDR_FORMAT_NAME, SUPPORTED_PASSES};
use crate::cpu_raster::MAX_IMAGE_SIDE;
#[cfg(feature = "preview")]
use crate::cpu_raster::{RasterBuffer, RenderCamera, RenderPass, RenderScene};
use bytemuck::{Pod, Zeroable};
#[cfg(feature = "preview")]
use formora_core::error::{Code, Error};
#[cfg(feature = "preview")]
use formora_core::operation::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
#[cfg(feature = "preview")]
use wgpu::util::DeviceExt;

/// Internal HDR render-target format used by the unified pass graph.
pub const INTERNAL_HDR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// Single centralized entry point for creating `wgpu::RenderPipeline` across `formora-render`.
pub fn create_render_pipeline(
    device: &wgpu::Device,
    desc: &wgpu::RenderPipelineDescriptor<'_>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(desc)
}

/// Summary of a GPU adapter's key limits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterLimitsReport {
    pub max_texture_dimension_2d: u32,
    pub max_buffer_size: u64,
    pub max_storage_buffer_binding_size: u32,
    pub max_vertex_buffers: u32,
    pub max_bind_groups: u32,
}

/// Summary of a single discovered GPU adapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AdapterReport {
    pub name: String,
    pub vendor: u32,
    pub device: u32,
    pub device_type: String,
    pub backend: String,
    pub is_software: bool,
    pub driver: String,
    pub driver_info: String,
    pub limits: AdapterLimitsReport,
    pub features: Vec<String>,
}

/// Report returned by `render.info`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RenderInfoReport {
    pub adapters: Vec<AdapterReport>,
    pub default_engine: String,
    pub max_image_side: u32,
    pub hdr_format: String,
    pub passes: Vec<String>,
}

/// Enumerate available GPU adapters using default primary backends.
pub fn inspect_adapters() -> RenderInfoReport {
    let instance = crate::adapter::primary_instance();
    inspect_adapters_with_instance(&instance)
}

/// Enumerate adapters from a caller-supplied [`wgpu::Instance`].
pub fn inspect_adapters_with_instance(instance: &wgpu::Instance) -> RenderInfoReport {
    let raw = instance.enumerate_adapters(wgpu::Backends::all());
    let mut adapters = Vec::with_capacity(raw.len());
    for adapter in raw {
        let info = adapter.get_info();
        let limits = adapter.limits();
        let mut features: Vec<String> = adapter
            .features()
            .iter_names()
            .map(|(name, _)| name.to_owned())
            .collect();
        features.sort();
        let is_software = crate::adapter::is_software_adapter(&info);
        adapters.push(AdapterReport {
            name: info.name,
            vendor: info.vendor,
            device: info.device,
            device_type: format!("{:?}", info.device_type),
            backend: format!("{:?}", info.backend),
            is_software,
            driver: info.driver,
            driver_info: info.driver_info,
            limits: AdapterLimitsReport {
                max_texture_dimension_2d: limits.max_texture_dimension_2d,
                max_buffer_size: limits.max_buffer_size,
                max_storage_buffer_binding_size: limits.max_storage_buffer_binding_size,
                max_vertex_buffers: limits.max_vertex_buffers,
                max_bind_groups: limits.max_bind_groups,
            },
            features,
        });
    }
    adapters.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.backend.cmp(&b.backend)));
    let default_engine = if adapters.is_empty() { "cpu" } else { "gpu" };
    RenderInfoReport {
        adapters,
        default_engine: default_engine.into(),
        max_image_side: MAX_IMAGE_SIDE,
        hdr_format: INTERNAL_HDR_FORMAT_NAME.into(),
        passes: SUPPORTED_PASSES.iter().map(|s| (*s).to_owned()).collect(),
    }
}

/// Shared uniform layout used by [`UNIFIED_SHADER`].
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct UnifiedUniforms {
    pub view_projection: [[f32; 4]; 4],
    pub view: [[f32; 4]; 4],
    pub eye: [f32; 4],
    pub params: [f32; 4],
    pub light_dir: [f32; 4],
}

#[cfg(feature = "preview")]
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlitParams {
    flags: [f32; 4],
}

/// Unified offscreen GPU renderer with internal `Rgba16Float` HDR pass graph and automatic
/// triangle-aligned vertex buffer batching.
#[cfg(feature = "preview")]
pub struct UnifiedRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    hdr_pipeline: wgpu::RenderPipeline,
    raw_pipeline: wgpu::RenderPipeline,
    blit_pipeline: wgpu::RenderPipeline,
    blit_sampler: wgpu::Sampler,
    adapter_name: String,
    buffer_chunk_limit: u64,
}

#[cfg(feature = "preview")]
impl UnifiedRenderer {
    /// Acquire a GPU adapter honoring `FORMORA_ADAPTER` (default `auto`).
    /// Returns `Code::RenderNoAdapter` if no matching adapter is available.
    pub fn new() -> Result<Self> {
        let request = crate::adapter::resolve_adapter_request(None);
        Self::new_with_adapter(&request)
    }

    /// Acquire a GPU adapter matching `request` from primary backends.
    /// Returns `Code::RenderNoAdapter` if no matching adapter is available.
    pub fn new_with_adapter(request: &crate::adapter::AdapterRequest) -> Result<Self> {
        let instance = crate::adapter::primary_instance();
        Self::with_instance_and_adapter(instance, request)
    }

    /// Initialize using a caller-supplied [`wgpu::Instance`] and default `auto` selection.
    pub fn with_instance(instance: wgpu::Instance) -> Result<Self> {
        Self::with_instance_and_adapter(instance, &crate::adapter::AdapterRequest::Auto)
    }

    /// Initialize using a caller-supplied [`wgpu::Instance`] and explicit adapter request.
    pub fn with_instance_and_adapter(
        instance: wgpu::Instance,
        request: &crate::adapter::AdapterRequest,
    ) -> Result<Self> {
        pollster::block_on(Self::with_instance_async(instance, request))
    }

    async fn with_instance_async(
        instance: wgpu::Instance,
        request: &crate::adapter::AdapterRequest,
    ) -> Result<Self> {
        let adapter = crate::adapter::select_adapter(&instance, request, None)?;
        let info = adapter.get_info();
        let adapter_name = format!("{} ({:?}, {:?})", info.name, info.backend, info.device_type);
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("Formora unified renderer"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            })
            .await
            .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Formora unified shader"),
            source: wgpu::ShaderSource::Wgsl(UNIFIED_SHADER.into()),
        });
        let make_scene_pipe = |label: &str, format: wgpu::TextureFormat| {
            create_render_pipeline(
                &device,
                &wgpu::RenderPipelineDescriptor {
                    label: Some(label),
                    layout: None,
                    vertex: wgpu::VertexState {
                        module: &shader,
                        entry_point: Some("vs"),
                        compilation_options: Default::default(),
                        buffers: &[wgpu::VertexBufferLayout {
                            array_stride: std::mem::size_of::<ExtractedVertex>() as u64,
                            step_mode: wgpu::VertexStepMode::Vertex,
                            attributes: &wgpu::vertex_attr_array![
                                0 => Float32x3,
                                1 => Float32x3,
                                2 => Float32x4,
                                3 => Float32x3,
                                4 => Float32x3,
                                5 => Float32x2,
                                6 => Float32x2
                            ],
                        }],
                    },
                    primitive: wgpu::PrimitiveState {
                        cull_mode: None,
                        ..Default::default()
                    },
                    depth_stencil: Some(wgpu::DepthStencilState {
                        format: wgpu::TextureFormat::Depth32Float,
                        depth_write_enabled: true,
                        depth_compare: wgpu::CompareFunction::Less,
                        stencil: Default::default(),
                        bias: Default::default(),
                    }),
                    multisample: wgpu::MultisampleState::default(),
                    fragment: Some(wgpu::FragmentState {
                        module: &shader,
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
        };
        let hdr_pipeline = make_scene_pipe("Formora unified HDR pipeline", INTERNAL_HDR_FORMAT);
        let raw_pipeline = make_scene_pipe(
            "Formora unified raw pipeline",
            wgpu::TextureFormat::Rgba8Unorm,
        );

        let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Formora HDR blit shader"),
            source: wgpu::ShaderSource::Wgsl(HDR_BLIT_SHADER.into()),
        });
        let blit_pipeline = create_render_pipeline(
            &device,
            &wgpu::RenderPipelineDescriptor {
                label: Some("Formora HDR blit pipeline"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &blit_shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &blit_shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview: None,
                cache: None,
            },
        );
        let blit_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Formora HDR blit sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let buffer_chunk_limit = device.limits().max_buffer_size;

        Ok(Self {
            device,
            queue,
            hdr_pipeline,
            raw_pipeline,
            blit_pipeline,
            blit_sampler,
            adapter_name,
            buffer_chunk_limit,
        })
    }

    /// Adapter description string.
    pub fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    /// Override the maximum vertex buffer batch size (used by tests to force multi-batch uploads).
    pub fn set_buffer_chunk_limit(&mut self, bytes: Option<u64>) -> Result<()> {
        let device_limit = self.device.limits().max_buffer_size;
        let limit = bytes.unwrap_or(device_limit);
        if limit > device_limit {
            return Err(Error::new(
                Code::RenderFailed,
                "",
                format!("buffer chunk limit {limit} exceeds device limit {device_limit}"),
            ));
        }
        split_vertex_ranges(0, limit, std::mem::size_of::<ExtractedVertex>())?;
        self.buffer_chunk_limit = limit;
        Ok(())
    }

    /// Render a prepared [`RenderScene`] through the unified pipeline using camera-relative `f64 -> f32` coordinates.
    pub fn render(
        &self,
        scene: &RenderScene,
        camera: &RenderCamera,
        width: u32,
        height: u32,
        pass: RenderPass,
    ) -> Result<RasterBuffer> {
        let extracted = ExtractedScene::from_render_scene_relative(scene, camera.position);
        let rel_cam = camera.relative();
        self.render_extracted(&extracted, &rel_cam, width, height, pass)
    }

    /// Render a pre-extracted [`ExtractedScene`] through the unified pass graph.
    pub fn render_extracted(
        &self,
        extracted: &ExtractedScene,
        camera: &RenderCamera,
        width: u32,
        height: u32,
        pass: RenderPass,
    ) -> Result<RasterBuffer> {
        let limit = self.device.limits().max_texture_dimension_2d;
        if width > limit || height > limit {
            return Err(Error::new(
                Code::RenderSizeLimit,
                "",
                format!("render size {width}x{height} exceeds GPU limit {limit}"),
            ));
        }

        // Layer 2: split vertex uploads automatically when exceeding device buffer limit.
        let ranges = split_vertex_ranges(
            extracted.vertices.len(),
            self.buffer_chunk_limit,
            std::mem::size_of::<ExtractedVertex>(),
        )?;
        let vbufs: Vec<(wgpu::Buffer, u32)> = ranges
            .iter()
            .map(|r| {
                let slice = &extracted.vertices[r.start as usize..r.end as usize];
                let buf = self
                    .device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("Unified vertices batch"),
                        contents: bytemuck::cast_slice(slice),
                        usage: wgpu::BufferUsages::VERTEX,
                    });
                (buf, r.end - r.start)
            })
            .collect();

        let mut gpu_lights = extracted.lights.clone();
        let light_count = gpu_lights.len() as f32;
        if gpu_lights.is_empty() {
            gpu_lights.push(ExtractedLight {
                position: [0.0; 4],
                color: [0.0; 4],
            });
        }
        let light_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Unified lights"),
                contents: bytemuck::cast_slice(&gpu_lights),
                usage: wgpu::BufferUsages::STORAGE,
            });

        let (mode, use_hdr, apply_srgb) = match pass {
            RenderPass::Color => (0.0, true, true),
            RenderPass::Unlit => (1.0, true, true),
            RenderPass::Depth => (2.0, false, false),
            RenderPass::Normal => (3.0, true, false),
            RenderPass::ObjectId => (4.0, false, false),
            RenderPass::Wireframe => (5.0, true, false),
            RenderPass::Albedo
            | RenderPass::Position
            | RenderPass::Direct
            | RenderPass::Indirect
            | RenderPass::Emission => {
                return Err(Error::new(
                    Code::RenderPassUnsupported,
                    "/passes",
                    format!(
                        "GPU raster pass \"{}\" is not supported directly",
                        pass.as_str()
                    ),
                )
                .hint("use --output *.exr for multi-layer AOV passes"));
            }
        };
        let eye = camera.position.as_vec3();
        let uniforms = UnifiedUniforms {
            view_projection: camera.view_projection.as_mat4().to_cols_array_2d(),
            view: camera.view.as_mat4().to_cols_array_2d(),
            eye: [eye.x, eye.y, eye.z, 1.0],
            params: [camera.near as f32, camera.far as f32, mode, light_count],
            light_dir: [0.4, -0.6, 0.7, 0.0],
        };
        let uniform_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Unified uniforms"),
                contents: bytemuck::bytes_of(&uniforms),
                usage: wgpu::BufferUsages::UNIFORM,
            });

        let scene_pipe = if use_hdr {
            &self.hdr_pipeline
        } else {
            &self.raw_pipeline
        };
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Unified bind group"),
            layout: &scene_pipe.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: light_buf.as_entire_binding(),
                },
            ],
        });

        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let depth_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Unified depth"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth_tex.create_view(&Default::default());

        let out_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Unified output"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let out_view = out_tex.create_view(&Default::default());

        let clear = match pass {
            RenderPass::Color | RenderPass::Unlit => {
                // Store linear equivalents of [30, 34, 42] when clearing HDR target so blit matches CPU.
                let srgb_to_lin = |v: f64| {
                    let c = v / 255.0;
                    if c <= 0.04045 {
                        c / 12.92
                    } else {
                        ((c + 0.055) / 1.055).powf(2.4)
                    }
                };
                wgpu::Color {
                    r: srgb_to_lin(30.0),
                    g: srgb_to_lin(34.0),
                    b: srgb_to_lin(42.0),
                    a: 1.0,
                }
            }
            RenderPass::Wireframe => wgpu::Color {
                r: 18.0 / 255.0,
                g: 20.0 / 255.0,
                b: 26.0 / 255.0,
                a: 1.0,
            },
            RenderPass::Depth => wgpu::Color {
                r: 1.0,
                g: 1.0,
                b: 0.0,
                a: 1.0,
            },
            RenderPass::Normal
            | RenderPass::ObjectId
            | RenderPass::Albedo
            | RenderPass::Position
            | RenderPass::Direct
            | RenderPass::Indirect
            | RenderPass::Emission => wgpu::Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
        };

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Unified pass graph"),
            });

        // Layer 3: Pass graph (HDR Rgba16Float -> output blit for color/unlit/normal/wireframe;
        // direct Rgba8Unorm for exact un-quantized object_id & 16-bit packed depth).
        let hdr_tex = use_hdr.then(|| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Unified HDR target"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: INTERNAL_HDR_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        });
        let hdr_view = hdr_tex.as_ref().map(|t| t.create_view(&Default::default()));
        {
            let target_view = hdr_view.as_ref().unwrap_or(&out_view);
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Unified scene pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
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
            rpass.set_pipeline(scene_pipe);
            rpass.set_bind_group(0, &bind_group, &[]);
            for (vbuf, count) in &vbufs {
                rpass.set_vertex_buffer(0, vbuf.slice(..));
                rpass.draw(0..*count, 0..1);
            }
        }

        if let Some(hdr_v) = &hdr_view {
            let blit_params = self
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Unified blit params"),
                    contents: bytemuck::bytes_of(&BlitParams {
                        flags: [if apply_srgb { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
                    }),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
            let blit_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Unified blit bind group"),
                layout: &self.blit_pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(hdr_v),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.blit_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: blit_params.as_entire_binding(),
                    },
                ],
            });
            let mut bpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Unified HDR blit pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &out_view,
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
            bpass.set_pipeline(&self.blit_pipeline);
            bpass.set_bind_group(0, &blit_bg, &[]);
            bpass.draw(0..3, 0..1);
        }

        let row_bytes = (width * 4).div_ceil(256) * 256;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Unified readback"),
            size: u64::from(row_bytes) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            out_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(height),
                },
            },
            extent,
        );
        self.queue.submit([encoder.finish()]);

        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
        self.device
            .poll(wgpu::PollType::Wait)
            .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?;
        rx.recv()
            .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?
            .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?;

        let mapped = readback.slice(..).get_mapped_range();
        let buffer = match pass {
            RenderPass::Depth => {
                let mut data = Vec::with_capacity((width as usize) * (height as usize));
                for row in mapped.chunks(row_bytes as usize).take(height as usize) {
                    for px in row[..(width as usize) * 4].chunks_exact(4) {
                        data.push(u16::from_be_bytes([px[0], px[1]]));
                    }
                }
                RasterBuffer::Gray16 {
                    width,
                    height,
                    data,
                }
            }
            _ => {
                let mut data = Vec::with_capacity((width as usize) * (height as usize) * 4);
                for row in mapped.chunks(row_bytes as usize).take(height as usize) {
                    data.extend_from_slice(&row[..(width as usize) * 4]);
                }
                RasterBuffer::Rgba8 {
                    width,
                    height,
                    data,
                }
            }
        };
        drop(mapped);
        readback.unmap();
        Ok(buffer)
    }
}

#[cfg(all(test, feature = "preview"))]
mod tests {
    use super::*;
    use crate::core::extract::build_ortho_camera;
    use crate::cpu_raster::{ViewSpec, build_camera, prepare_scene};
    use crate::scene::{Entity, EntityKind, Geometry, Scene, Transform};
    use formora_core::operation::Registry;
    use glam::DVec3;

    fn noop_instance(enable: bool) -> wgpu::Instance {
        wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::NOOP,
            backend_options: wgpu::BackendOptions {
                noop: wgpu::NoopBackendOptions { enable },
                ..Default::default()
            },
            ..Default::default()
        })
    }

    fn cube_scene() -> Scene {
        let mut s = Scene::default();
        s.entities.insert(
            "cube".into(),
            Entity {
                name: "cube".into(),
                parent: None,
                transform: Transform::default(),
                content: EntityKind::Mesh {
                    geometry: Geometry::Cube {
                        size: [1.0, 1.0, 1.0],
                    },
                    material: None,
                },
            },
        );
        s
    }

    #[test]
    fn unified_shaders_parse_and_validate_with_naga() {
        for (name, src, expected_eps) in [
            ("unified.wgsl", UNIFIED_SHADER, 4),
            ("unlit.wgsl", crate::core::UNLIT_SHADER, 2),
            ("hdr_blit.wgsl", HDR_BLIT_SHADER, 2),
        ] {
            let module = naga::front::wgsl::parse_str(src)
                .unwrap_or_else(|e| panic!("WGSL parse failed in {name}: {e}"));
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap_or_else(|e| panic!("WGSL validate failed in {name}: {e}"));
            assert_eq!(module.entry_points.len(), expected_eps, "{name}");
        }
    }

    #[test]
    fn inspect_adapters_reports_metadata_for_noop_and_empty_instances() {
        let empty = inspect_adapters_with_instance(&noop_instance(false));
        assert!(empty.adapters.is_empty());
        assert_eq!(empty.default_engine, "cpu");
        assert_eq!(empty.max_image_side, 8192);
        assert_eq!(empty.hdr_format, "Rgba16Float");
        assert!(empty.passes.contains(&"unlit".to_owned()));

        let noop = inspect_adapters_with_instance(&noop_instance(true));
        assert!(!noop.adapters.is_empty());
        assert_eq!(noop.default_engine, "gpu");
        assert!(noop.adapters[0].limits.max_texture_dimension_2d > 0);
    }

    #[test]
    fn disabled_noop_backend_returns_no_adapter() {
        let err = match UnifiedRenderer::with_instance(noop_instance(false)) {
            Ok(_) => panic!("expected render.no_adapter"),
            Err(err) => err,
        };
        assert_eq!(err.code, Code::RenderNoAdapter);
    }

    #[test]
    fn noop_unified_renderer_exercises_all_passes_hdr_blit_batch_split_and_limits() {
        let mut renderer =
            UnifiedRenderer::with_instance(noop_instance(true)).expect("noop adapter");
        assert!(!renderer.adapter_name().is_empty());

        let evaluated = Registry::new().evaluate(&cube_scene()).unwrap();
        let render_scene = prepare_scene(&evaluated).unwrap();
        let mut extracted = ExtractedScene::from_render_scene(&render_scene);
        let camera = build_camera(
            &evaluated,
            render_scene.bounds,
            &ViewSpec::Iso,
            32,
            32,
            "/view",
        )
        .unwrap();

        // Size limit check before allocation.
        let too_big = renderer.device.limits().max_texture_dimension_2d + 1;
        let err = match renderer.render(&render_scene, &camera, too_big, 32, RenderPass::Color) {
            Ok(_) => panic!("expected render.size_limit"),
            Err(err) => err,
        };
        assert_eq!(err.code, Code::RenderSizeLimit);

        // Buffer chunk limit validation + forced multi-batch splitting (2 tris = 480 bytes per batch).
        assert!(renderer.set_buffer_chunk_limit(Some(100)).is_err());
        let dev_limit = renderer.device.limits().max_buffer_size;
        assert!(
            renderer
                .set_buffer_chunk_limit(Some(dev_limit + 1))
                .is_err()
        );
        renderer.set_buffer_chunk_limit(Some(480)).unwrap();

        for pass in [
            RenderPass::Color,
            RenderPass::Unlit,
            RenderPass::Depth,
            RenderPass::Normal,
            RenderPass::ObjectId,
            RenderPass::Wireframe,
        ] {
            let buf = renderer
                .render_extracted(&extracted, &camera, 32, 32, pass)
                .expect("noop render succeeds");
            match (pass, buf) {
                (
                    RenderPass::Depth,
                    RasterBuffer::Gray16 {
                        width,
                        height,
                        data,
                    },
                ) => {
                    assert_eq!((width, height, data.len()), (32, 32, 32 * 32));
                }
                (
                    _,
                    RasterBuffer::Rgba8 {
                        width,
                        height,
                        data,
                    },
                ) => {
                    assert_eq!((width, height, data.len()), (32, 32, 32 * 32 * 4));
                }
                _ => panic!("unexpected buffer format for pass {pass:?}"),
            }
        }

        // Restore device limit and exercise non-empty lights upload path.
        renderer.set_buffer_chunk_limit(None).unwrap();
        extracted.lights.push(ExtractedLight {
            position: [2.0, -2.0, 3.0, 1.0],
            color: [1.0, 0.9, 0.8, 1.5],
        });
        assert!(matches!(
            renderer
                .render_extracted(&extracted, &camera, 32, 32, RenderPass::Color)
                .unwrap(),
            RasterBuffer::Rgba8 { .. }
        ));
    }

    #[test]
    fn gpu_ac1_ac3_ac4_ac5_on_real_adapter_or_skip() {
        let renderer = match UnifiedRenderer::new() {
            Ok(r) => r,
            Err(e) if e.code == Code::RenderNoAdapter => {
                if crate::adapter::require_gpu_enabled() {
                    panic!(
                        "render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping GPU test: {e}"
                    );
                }
                eprintln!("skipped GPU test: {e}");
                return;
            }
            Err(e) => panic!("{e}"),
        };

        // AC3 & AC4: 1x1x1 cube, ortho view width 2m, 256x256.
        let evaluated = Registry::new().evaluate(&cube_scene()).unwrap();
        let scene = prepare_scene(&evaluated).unwrap();
        let cam_dist = 5.0_f64;
        let cam = build_ortho_camera(
            DVec3::new(0.0, -cam_dist, 0.0),
            DVec3::ZERO,
            DVec3::Z,
            2.0,
            2.0,
            0.1,
            10.0,
        );
        let id_buf = renderer
            .render(&scene, &cam, 256, 256, RenderPass::ObjectId)
            .unwrap();
        if let RasterBuffer::Rgba8 { data, .. } = &id_buf {
            let count = data
                .chunks_exact(4)
                .filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0)
                .count();
            assert!(
                (count as isize - 16_384).abs() <= 256,
                "GPU AC3 expected 16384 +- 256, got {count}"
            );
        } else {
            panic!("expected Rgba8");
        }
        let depth_buf = renderer
            .render(&scene, &cam, 256, 256, RenderPass::Depth)
            .unwrap();
        if let RasterBuffer::Gray16 {
            width,
            height,
            data,
        } = &depth_buf
        {
            let px = data[((height / 2) * width + (width / 2)) as usize];
            let decoded = cam.near + (px as f64 / 65535.0) * (cam.far - cam.near);
            assert!(
                (decoded - (cam_dist - 0.5)).abs() <= 1e-3,
                "GPU AC4 decoded={decoded}, expected={}",
                cam_dist - 0.5
            );
        } else {
            panic!("expected Gray16");
        }

        // AC5: byte-identical RGBA8 output across two consecutive runs on same adapter.
        let r1 = renderer
            .render(&scene, &cam, 128, 128, RenderPass::Color)
            .unwrap();
        let r2 = renderer
            .render(&scene, &cam, 128, 128, RenderPass::Color)
            .unwrap();
        match (r1, r2) {
            (RasterBuffer::Rgba8 { data: a, .. }, RasterBuffer::Rgba8 { data: b, .. }) => {
                assert_eq!(a, b, "GPU AC5 output must be byte-identical");
            }
            _ => panic!("expected Rgba8"),
        }

        // AC1: protocols/material-render-v1.json 4 probe pixels via unified core/unlit.wgsl.
        let source = include_bytes!("../../../../tests/fixtures/texture/uv_panel.scene.json");
        let png_bytes = include_bytes!("../../../../tests/fixtures/texture/four-colors.png");
        let project = include_bytes!("../../../../tests/fixtures/texture/project.json");
        let prepared = crate::material_project::validate_bytes(
            project,
            &crate::material_project::sha256(project),
            &std::collections::BTreeMap::from([
                ("uv_panel.scene.json".into(), source.to_vec()),
                ("four-colors.png".into(), png_bytes.to_vec()),
            ]),
        )
        .unwrap();
        let mat_scene =
            crate::material_project::render_data::RenderScene::from_project(&prepared).unwrap();
        let mat_renderer = crate::material_renderer::Renderer::new(
            &renderer.device,
            wgpu::TextureFormat::Rgba8UnormSrgb,
        )
        .unwrap();
        let mut gpu_scene = mat_renderer
            .upload(&renderer.device, &renderer.queue, &mat_scene)
            .unwrap();
        let frame = crate::material_project::render_data::Frame::diagnostic_panel();
        gpu_scene.set_frame(&renderer.queue, &frame).unwrap();
        let extent = wgpu::Extent3d {
            width: 128,
            height: 128,
            depth_or_array_layers: 1,
        };
        let color_tex = renderer.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("AC1 color"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let depth_tex = renderer.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("AC1 depth"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let color_view = color_tex.create_view(&Default::default());
        let depth_view = depth_tex.create_view(&Default::default());
        let mut enc = renderer
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut rpass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("AC1 pass"),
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
            mat_renderer.draw(&gpu_scene, &mut rpass).unwrap();
        }
        let readback = renderer.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("AC1 readback"),
            size: 128 * 128 * 4,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        enc.copy_texture_to_buffer(
            color_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(512),
                    rows_per_image: Some(128),
                },
            },
            extent,
        );
        renderer.queue.submit([enc.finish()]);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        readback.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        renderer.device.poll(wgpu::PollType::Wait).unwrap();
        rx.recv().unwrap().unwrap();
        let rgba = readback.slice(..).get_mapped_range().to_vec();
        readback.unmap();

        let probes = [
            ([35u32, 40], [255u8, 0, 0, 255]),
            ([84, 38], [0, 255, 0, 255]),
            ([38, 82], [0, 0, 255, 255]),
            ([88, 83], [255, 255, 0, 255]),
        ];
        for (xy, golden) in probes {
            let off = ((xy[1] * 128 + xy[0]) * 4) as usize;
            let actual = &rgba[off..off + 4];
            for c in 0..4 {
                assert!(
                    actual[c].abs_diff(golden[c]) <= 1,
                    "AC1 probe {xy:?} ch {c}: actual={actual:?} golden={golden:?}"
                );
            }
        }
    }

    #[test]
    fn gpu_ac2_large_world_cube_at_origin_and_1e7_or_skip() {
        let renderer = match UnifiedRenderer::new() {
            Ok(r) => r,
            Err(e) if e.code == Code::RenderNoAdapter => {
                eprintln!("skipped GPU test: {e}");
                return;
            }
            Err(e) => panic!("{e}"),
        };

        let make_scene = |offset: f64| {
            let mut s = Scene::default();
            s.entities.insert(
                "cube".into(),
                Entity {
                    name: "cube".into(),
                    parent: None,
                    transform: Transform {
                        translation: [offset, 0.0, 0.0],
                        ..Transform::default()
                    },
                    content: EntityKind::Mesh {
                        geometry: Geometry::Cube {
                            size: [1.0, 1.0, 1.0],
                        },
                        material: None,
                    },
                },
            );
            let eval = Registry::new().evaluate(&s).unwrap();
            prepare_scene(&eval).unwrap()
        };

        let s0 = make_scene(0.0);
        let s1 = make_scene(10_000_000.0);
        let c0 = build_ortho_camera(
            DVec3::new(0.0, -5.0, 0.0),
            DVec3::ZERO,
            DVec3::Z,
            2.0,
            2.0,
            0.1,
            10.0,
        );
        let c1 = build_ortho_camera(
            DVec3::new(10_000_000.0, -5.0, 0.0),
            DVec3::new(10_000_000.0, 0.0, 0.0),
            DVec3::Z,
            2.0,
            2.0,
            0.1,
            10.0,
        );

        let id0 = renderer
            .render(&s0, &c0, 128, 128, RenderPass::ObjectId)
            .unwrap();
        let id1 = renderer
            .render(&s1, &c1, 128, 128, RenderPass::ObjectId)
            .unwrap();
        if let (RasterBuffer::Rgba8 { data: a, .. }, RasterBuffer::Rgba8 { data: b, .. }) =
            (id0, id1)
        {
            let diff = a
                .chunks_exact(4)
                .zip(b.chunks_exact(4))
                .filter(|(p, q)| p != q)
                .count();
            let frac = diff as f64 / (128.0 * 128.0);
            assert!(
                frac <= 0.001,
                "GPU AC2 object_id diff fraction {frac:.6} > 0.1%"
            );
        }

        let d0 = renderer
            .render(&s0, &c0, 128, 128, RenderPass::Depth)
            .unwrap();
        let d1 = renderer
            .render(&s1, &c1, 128, 128, RenderPass::Depth)
            .unwrap();
        if let (RasterBuffer::Gray16 { data: a, .. }, RasterBuffer::Gray16 { data: b, .. }) =
            (d0, d1)
        {
            let diff = a.iter().zip(b.iter()).filter(|(p, q)| p != q).count();
            let frac = diff as f64 / (128.0 * 128.0);
            assert!(
                frac <= 0.001,
                "GPU AC2 depth diff fraction {frac:.6} > 0.1%"
            );
        }
    }
}
