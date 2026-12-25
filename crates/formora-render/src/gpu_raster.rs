//! Offscreen GPU rasterizer supporting all 5 headless render passes (color, depth, normal,
//! object_id, wireframe) using the same camera and scene representation as `cpu_raster`.
use crate::cpu_raster::{RasterBuffer, RenderCamera, RenderPass, RenderScene};
use bytemuck::{Pod, Zeroable};
use formora_core::error::{Code, Error};
use formora_core::operation::Result;
use wgpu::util::DeviceExt;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuVertex {
    position: [f32; 3],
    normal: [f32; 3],
    color: [f32; 4],
    object_rgb: [f32; 3],
    bary: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuUniforms {
    view_projection: [[f32; 4]; 4],
    view: [[f32; 4]; 4],
    params: [f32; 4],
    light_dir: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuLight {
    position: [f32; 4],
    color: [f32; 4],
}

/// Offscreen GPU renderer for headless passes.
pub(crate) struct GpuPassRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    adapter_name: String,
}

impl GpuPassRenderer {
    /// Try to acquire a GPU adapter and initialize the headless pass pipeline.
    /// Returns `Code::RenderNoAdapter` if no adapter is available.
    pub(crate) fn new() -> Result<Self> {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        });
        Self::with_instance(instance)
    }

    /// Initialize using a caller-supplied [`wgpu::Instance`].
    pub(crate) fn with_instance(instance: wgpu::Instance) -> Result<Self> {
        pollster::block_on(Self::with_instance_async(instance))
    }

    async fn with_instance_async(instance: wgpu::Instance) -> Result<Self> {
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: None,
            })
            .await
            .map_err(|e| Error::new(Code::RenderNoAdapter, "", format!("no GPU adapter: {e}")))?;
        let info = adapter.get_info();
        let adapter_name = format!("{} ({:?}, {:?})", info.name, info.backend, info.device_type);
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("Formora headless passes"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            })
            .await
            .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Formora headless passes shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("headless_passes.wgsl").into()),
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Formora headless passes pipeline"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GpuVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x3,
                        1 => Float32x3,
                        2 => Float32x4,
                        3 => Float32x3,
                        4 => Float32x3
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
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });

        Ok(Self {
            device,
            queue,
            pipeline,
            adapter_name,
        })
    }

    pub(crate) fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    pub(crate) fn render(
        &self,
        scene: &RenderScene,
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

        let mut vertices = Vec::with_capacity(scene.triangles.len() * 3);
        let barys = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        for tri in &scene.triangles {
            let obj = [
                tri.object_rgb[0] as f32 / 255.0,
                tri.object_rgb[1] as f32 / 255.0,
                tri.object_rgb[2] as f32 / 255.0,
            ];
            for (i, &bary) in barys.iter().enumerate() {
                vertices.push(GpuVertex {
                    position: tri.positions[i].as_vec3().to_array(),
                    normal: tri.normals[i].as_vec3().to_array(),
                    color: tri.colors[i],
                    object_rgb: obj,
                    bary,
                });
            }
        }

        let vbuf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Headless vertices"),
                contents: bytemuck::cast_slice(&vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });

        let mut gpu_lights: Vec<GpuLight> = scene
            .lights
            .iter()
            .map(|l| {
                let p = l.position.as_vec3();
                GpuLight {
                    position: [p.x, p.y, p.z, 1.0],
                    color: [l.color[0], l.color[1], l.color[2], l.intensity],
                }
            })
            .collect();
        let light_count = gpu_lights.len() as f32;
        if gpu_lights.is_empty() {
            gpu_lights.push(GpuLight::zeroed());
        }
        let light_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Headless lights"),
                contents: bytemuck::cast_slice(&gpu_lights),
                usage: wgpu::BufferUsages::STORAGE,
            });

        let mode = match pass {
            RenderPass::Color => 0.0,
            RenderPass::Depth => 1.0,
            RenderPass::Normal => 2.0,
            RenderPass::ObjectId => 3.0,
            RenderPass::Wireframe => 4.0,
        };
        let uniforms = GpuUniforms {
            view_projection: camera.view_projection.as_mat4().to_cols_array_2d(),
            view: camera.view.as_mat4().to_cols_array_2d(),
            params: [camera.near as f32, camera.far as f32, mode, light_count],
            light_dir: [0.4, -0.6, 0.7, 0.0],
        };
        let uniform_buf = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Headless uniforms"),
                contents: bytemuck::bytes_of(&uniforms),
                usage: wgpu::BufferUsages::UNIFORM,
            });

        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Headless bind group"),
            layout: &self.pipeline.get_bind_group_layout(0),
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

        let color_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Headless color"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let depth_tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Headless depth"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });

        let clear = match pass {
            RenderPass::Color => wgpu::Color {
                r: 30.0 / 255.0,
                g: 34.0 / 255.0,
                b: 42.0 / 255.0,
                a: 1.0,
            },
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
            RenderPass::Normal | RenderPass::ObjectId => wgpu::Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
        };

        let color_view = color_tex.create_view(&Default::default());
        let depth_view = depth_tex.create_view(&Default::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Headless render"),
            });
        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Headless pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &color_view,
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
            rpass.set_pipeline(&self.pipeline);
            rpass.set_bind_group(0, &bind_group, &[]);
            rpass.set_vertex_buffer(0, vbuf.slice(..));
            rpass.draw(0..vertices.len() as u32, 0..1);
        }

        let row_bytes = (width * 4).div_ceil(256) * 256;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Headless readback"),
            size: u64::from(row_bytes) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            color_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu_raster::{RenderLight, ViewSpec, build_camera, prepare_scene};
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

    #[test]
    fn headless_passes_shader_is_valid_wgsl() {
        let src = include_str!("headless_passes.wgsl");
        let module = naga::front::wgsl::parse_str(src).expect("valid wgsl");
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        );
        validator.validate(&module).expect("valid wgsl module");
    }

    #[test]
    fn disabled_noop_backend_returns_no_adapter() {
        let err = match GpuPassRenderer::with_instance(noop_instance(false)) {
            Ok(_) => panic!("expected render.no_adapter"),
            Err(err) => err,
        };
        assert_eq!(err.code, Code::RenderNoAdapter);
    }

    #[test]
    fn noop_gpu_renderer_exercises_all_passes_and_size_limit() {
        let renderer = GpuPassRenderer::with_instance(noop_instance(true)).expect("noop adapter");
        assert!(!renderer.adapter_name().is_empty());

        let mut scene_doc = Scene::default();
        scene_doc.entities.insert(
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
        let evaluated = Registry::new().evaluate(&scene_doc).unwrap();
        let mut render_scene = prepare_scene(&evaluated).unwrap();
        let camera = build_camera(
            &evaluated,
            render_scene.bounds,
            &ViewSpec::Iso,
            32,
            32,
            "/view",
        )
        .unwrap();

        // Exceeding max_texture_dimension_2d returns RenderSizeLimit before allocating.
        let too_big = renderer.device.limits().max_texture_dimension_2d + 1;
        let err = match renderer.render(&render_scene, &camera, too_big, 32, RenderPass::Color) {
            Ok(_) => panic!("expected render.size_limit"),
            Err(err) => err,
        };
        assert_eq!(err.code, Code::RenderSizeLimit);

        // Render all 5 passes with no lights.
        for pass in [
            RenderPass::Color,
            RenderPass::Depth,
            RenderPass::Normal,
            RenderPass::ObjectId,
            RenderPass::Wireframe,
        ] {
            let buf = renderer
                .render(&render_scene, &camera, 32, 32, pass)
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

        // Also cover non-empty lights upload path.
        render_scene.lights.push(RenderLight {
            position: DVec3::new(2.0, -2.0, 3.0),
            color: [1.0, 0.9, 0.8],
            intensity: 1.5,
        });
        let lit = renderer
            .render(&render_scene, &camera, 32, 32, RenderPass::Color)
            .expect("noop lit render succeeds");
        assert!(matches!(lit, RasterBuffer::Rgba8 { .. }));
    }
}
