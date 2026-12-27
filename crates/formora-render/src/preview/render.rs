use super::buffers::{VertexBuffers, draw_order, triangle_ranges};
use super::math::{self, GeometryCache, Vertex};
use crate::geometry::{self, MeshRanges};
use crate::scene::{EntityKind, Result, Scene, SceneError, fail};
use crate::scene_store::SceneStore;
use crate::transforms::world_matrices_validated;
use glam::DMat4;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use wgpu::util::DeviceExt;
use winit::window::Window;

use crate::core::gpu::UnifiedUniforms as Uniform;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Light {
    position: [f32; 4],
    color: [f32; 4],
}

/// Immutable GPU data of one scene, tied to the renderer that prepared it.
pub struct PreparedScene {
    owner: Arc<()>,
    /// The CPU data that a later snapshot can start from.
    cache: GeometryCache,
    vertices: Arc<VertexBuffers>,
    meshes: MeshRanges,
    annotations: Range<u32>,
}

impl PreparedScene {
    pub fn vertex_count(&self) -> u32 {
        // The annotations end the stream.
        self.annotations.end
    }

    pub fn vertex_buffer_count(&self) -> usize {
        self.vertices.count()
    }
}

/// Immutable light data, tied to the renderer that prepared it.
pub struct PreparedLighting {
    owner: Arc<()>,
    lights: wgpu::Buffer,
    count: u32,
}

pub struct Renderer {
    _instance: wgpu::Instance,
    surface: Option<wgpu::Surface<'static>>,
    config: Option<wgpu::SurfaceConfiguration>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    depth: wgpu::TextureView,
    format: wgpu::TextureFormat,
    /// Ties snapshots to this renderer.
    owner: Arc<()>,
    vertex_buffer_chunk_limit: u64,
    /// What `prepare`, `draw` and `capture` reuse on their next call.
    last: Mutex<Reuse>,
    pub width: u32,
    pub height: u32,
    pub adapter: String,
}

#[derive(Default)]
struct Reuse {
    cache: GeometryCache,
    vertices: Option<Arc<VertexBuffers>>,
}

fn error(e: impl std::fmt::Display) -> SceneError {
    SceneError(e.to_string())
}

/// The start of the message when there is no adapter. The operation `render.image` has a
/// code for it.
pub(crate) const NO_ADAPTER: &str = "no GPU adapter";

fn check_size(width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 {
        return fail("render size must be nonzero");
    }
    Ok(())
}

/// wgpu panics on a larger texture, so the limit is checked before any is made.
fn check_limit(device: &wgpu::Device, width: u32, height: u32) -> Result<()> {
    let limit = device.limits().max_texture_dimension_2d;
    if width > limit || height > limit {
        return fail(format!(
            "render size exceeds the GPU limit of {limit}: {width}x{height}"
        ));
    }
    Ok(())
}

fn check_camera(camera: &math::Camera) -> Result<()> {
    if !camera.position.as_vec3().is_finite() || !camera.view_projection.as_mat4().is_finite() {
        return fail("camera exceeds preview range");
    }
    Ok(())
}

/// The lights and their ancestors alone, so that broken mesh data does not matter.
fn lights_only(scene: &Scene) -> Scene {
    let mut view = Scene {
        schema_version: scene.schema_version,
        object_context: scene.object_context.clone(),
        ..Scene::default()
    };
    for (id, entity) in &scene.entities {
        if !matches!(entity.content, EntityKind::Light { .. }) {
            continue;
        }
        view.entities.insert(id.clone(), entity.clone());
        let mut parent = entity.parent.as_ref();
        // A known ID ends the walk, also in a parent cycle.
        while let Some((id, entity)) = parent.and_then(|id| scene.entities.get_key_value(id)) {
            if view.entities.contains_key(id) {
                break;
            }
            let mut ancestor = entity.clone();
            if !matches!(ancestor.content, EntityKind::Light { .. }) {
                ancestor.content = EntityKind::Empty;
            }
            view.entities.insert(id.clone(), ancestor);
            parent = entity.parent.as_ref();
        }
    }
    view
}

impl Renderer {
    pub async fn new(window: Option<Arc<Window>>, width: u32, height: u32) -> Result<Self> {
        check_size(width, height)?;
        let instance = crate::adapter::primary_instance();
        let surface = window
            .map(|window| instance.create_surface(window))
            .transpose()
            .map_err(error)?;
        let adapter = crate::adapter::select_adapter(
            &instance,
            &crate::adapter::resolve_adapter_request(None),
            surface.as_ref(),
        )
        .map_err(|e| error(format!("{NO_ADAPTER}: {}", e.message)))?;
        let info = adapter.get_info();
        let adapter_name = format!("{} ({:?}, {:?})", info.name, info.backend, info.device_type);
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("Formora preview"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            })
            .await
            .map_err(error)?;
        check_limit(&device, width, height)?;
        let config = surface.as_ref().map(|surface| {
            let capabilities = surface.get_capabilities(&adapter);
            let format = capabilities
                .formats
                .iter()
                .copied()
                .find(wgpu::TextureFormat::is_srgb)
                .unwrap_or(capabilities.formats[0]);
            wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format,
                width,
                height,
                present_mode: wgpu::PresentMode::AutoVsync,
                desired_maximum_frame_latency: 2,
                alpha_mode: capabilities.alpha_modes[0],
                view_formats: vec![],
            }
        });
        if let (Some(surface), Some(config)) = (&surface, &config) {
            surface.configure(&device, config);
        }
        let format = config
            .as_ref()
            .map_or(wgpu::TextureFormat::Rgba8UnormSrgb, |c| c.format);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Formora unified shader"),
            source: wgpu::ShaderSource::Wgsl(crate::core::UNIFIED_SHADER.into()),
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Preview camera"),
            size: std::mem::size_of::<Uniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let pipeline = crate::core::gpu::create_render_pipeline(
            &device,
            &wgpu::RenderPipelineDescriptor {
                label: Some("Formora scene"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_preview"),
                    compilation_options: Default::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0=>Float32x3,1=>Float32x3,2=>Float32x4,3=>Float32x2],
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
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_preview"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview: None,
                cache: None,
            },
        );
        let depth = Self::depth(&device, width, height);
        let vertex_buffer_chunk_limit = device.limits().max_buffer_size;
        Ok(Self {
            _instance: instance,
            surface,
            config,
            device,
            queue,
            pipeline,
            uniform,
            depth,
            format,
            owner: Arc::new(()),
            vertex_buffer_chunk_limit,
            last: Mutex::default(),
            width,
            height,
            adapter: adapter_name,
        })
    }

    fn depth(device: &wgpu::Device, width: u32, height: u32) -> wgpu::TextureView {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("Preview depth"),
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
            })
            .create_view(&Default::default())
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        check_size(width, height)?;
        check_limit(&self.device, width, height)?;
        self.width = width;
        self.height = height;
        self.depth = Self::depth(&self.device, width, height);
        if let (Some(surface), Some(config)) = (&self.surface, &mut self.config) {
            config.width = width;
            config.height = height;
            surface.configure(&self.device, config);
        }
        Ok(())
    }

    /// Reuses the unchanged data of the call before.
    pub fn prepare(&self, scene: &Scene) -> Result<PreparedScene> {
        let mut last = self.last();
        let mut cache = last.cache.clone();
        let vertices = cache.vertices(scene)?;
        self.keep(&mut last, cache, vertices)
    }

    pub fn prepare_from(&self, previous: &PreparedScene, scene: &Scene) -> Result<PreparedScene> {
        self.check_owner(previous)?;
        let mut cache = previous.cache.clone();
        let vertices = cache.vertices(scene)?;
        self.upload(cache, vertices, Some(&previous.vertices))
    }

    pub fn prepare_store(&self, store: &SceneStore) -> Result<PreparedScene> {
        let mut last = self.last();
        let mut cache = last.cache.clone();
        let vertices = cache.vertices_store(store)?;
        self.keep(&mut last, cache, vertices)
    }

    pub fn prepare_store_from(
        &self,
        previous: &PreparedScene,
        store: &SceneStore,
    ) -> Result<PreparedScene> {
        self.check_owner(previous)?;
        let mut cache = previous.cache.clone();
        let vertices = cache.vertices_store(store)?;
        self.upload(cache, vertices, Some(&previous.vertices))
    }

    fn last(&self) -> MutexGuard<'_, Reuse> {
        // It is replaced only after a success, so a panic elsewhere cannot spoil it.
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn keep(
        &self,
        last: &mut Reuse,
        cache: GeometryCache,
        vertices: Arc<Vec<Vertex>>,
    ) -> Result<PreparedScene> {
        let snapshot = self.upload(cache, vertices, last.vertices.as_ref())?;
        last.cache = snapshot.cache.clone();
        last.vertices = Some(Arc::clone(&snapshot.vertices));
        Ok(snapshot)
    }

    fn check_owner(&self, snapshot: &PreparedScene) -> Result<()> {
        if !Arc::ptr_eq(&self.owner, &snapshot.owner) {
            return fail("prepared scene belongs to another renderer");
        }
        Ok(())
    }

    fn upload(
        &self,
        cache: GeometryCache,
        vertices: Arc<Vec<Vertex>>,
        previous: Option<&Arc<VertexBuffers>>,
    ) -> Result<PreparedScene> {
        let (meshes, annotations) = cache.ranges()?;
        let limit = self.vertex_buffer_chunk_limit;
        let vertices = match previous.filter(|old| old.matches(&vertices, limit)) {
            Some(old) => Arc::clone(old),
            None => Arc::new(VertexBuffers::new(&self.device, vertices, limit)?),
        };
        Ok(PreparedScene {
            owner: Arc::clone(&self.owner),
            cache,
            vertices,
            meshes,
            annotations,
        })
    }

    pub fn prepare_lighting(&self, scene: &Scene) -> Result<PreparedLighting> {
        let view = lights_only(scene);
        let world = math::world_transforms(&view)?;
        self.upload_lights(&view, &world)
    }

    fn upload_lights(
        &self,
        scene: &Scene,
        world: &BTreeMap<String, DMat4>,
    ) -> Result<PreparedLighting> {
        let mut lights = Vec::new();
        for (id, entity) in &scene.entities {
            if let EntityKind::Light { color, intensity } = &entity.content {
                let p = world[id].transform_point3(glam::DVec3::ZERO).as_vec3();
                let color = [
                    color[0] as f32,
                    color[1] as f32,
                    color[2] as f32,
                    (*intensity / 100.0) as f32,
                ];
                if !p.is_finite() || !color.iter().all(|n| n.is_finite()) {
                    return fail("light exceeds preview range");
                }
                lights.push(Light {
                    position: [p.x, p.y, p.z, 1.0],
                    color,
                });
            }
        }
        let count = u32::try_from(lights.len()).map_err(error)?;
        if lights.is_empty() {
            lights.push(Light::zeroed());
        }
        let lights = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Scene lights"),
                contents: bytemuck::cast_slice(&lights),
                usage: wgpu::BufferUsages::STORAGE,
            });
        Ok(PreparedLighting {
            owner: Arc::clone(&self.owner),
            lights,
            count,
        })
    }

    pub fn draw_layers(
        &mut self,
        layers: &[&PreparedScene],
        camera: &math::Camera,
        lighting: &PreparedLighting,
    ) -> Result<()> {
        let order = self.check_layers(layers, camera, lighting)?;
        self.present(|view| self.encode(layers, &order, camera, lighting, view))
    }

    pub fn capture_layers(
        &self,
        layers: &[&PreparedScene],
        camera: &math::Camera,
        lighting: &PreparedLighting,
        path: &Path,
    ) -> Result<()> {
        let order = self.check_layers(layers, camera, lighting)?;
        self.capture_frame(path, |view| {
            self.encode(layers, &order, camera, lighting, view)
        })
    }

    pub fn vertex_buffer_chunk_limit(&self) -> u64 {
        self.vertex_buffer_chunk_limit
    }

    /// A smaller buffer size, for debugging the split. `None` restores the device limit.
    pub fn set_vertex_buffer_chunk_limit(&mut self, bytes: Option<u64>) -> Result<()> {
        let device_limit = self.device.limits().max_buffer_size;
        let limit = bytes.unwrap_or(device_limit);
        if limit > device_limit {
            return fail(format!(
                "vertex buffer limit exceeds the device limit of {device_limit} bytes"
            ));
        }
        triangle_ranges(0, limit)?;
        self.vertex_buffer_chunk_limit = limit;
        Ok(())
    }

    /// Everything that can be wrong with the input, checked before any output.
    fn check_layers(
        &self,
        layers: &[&PreparedScene],
        camera: &math::Camera,
        lighting: &PreparedLighting,
    ) -> Result<Vec<(usize, Range<u32>)>> {
        check_camera(camera)?;
        if !Arc::ptr_eq(&self.owner, &lighting.owner) {
            return fail("prepared lighting belongs to another renderer");
        }
        for layer in layers {
            self.check_owner(layer)?;
        }
        let ranges: Vec<_> = layers
            .iter()
            .map(|layer| (&layer.meshes, &layer.annotations))
            .collect();
        draw_order(&ranges)
    }

    fn encode(
        &self,
        layers: &[&PreparedScene],
        order: &[(usize, Range<u32>)],
        camera: &math::Camera,
        lighting: &PreparedLighting,
        view: &wgpu::TextureView,
    ) -> Result<wgpu::CommandEncoder> {
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Preview bindings"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: lighting.lights.as_entire_binding(),
                },
            ],
        });
        let eye = camera.position.as_vec3();
        let uniform = Uniform {
            view_projection: camera.view_projection.as_mat4().to_cols_array_2d(),
            view: glam::Mat4::IDENTITY.to_cols_array_2d(),
            eye: [eye.x, eye.y, eye.z, 1.0],
            params: [0.0, 1.0, 0.0, lighting.count as f32],
            light_dir: [0.4, -0.6, 0.7, 0.0],
        };
        self.queue
            .write_buffer(&self.uniform, 0, bytemuck::bytes_of(&uniform));
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Scene preview"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Scene preview"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.025,
                            g: 0.035,
                            b: 0.055,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            for (layer, range) in order {
                layers[*layer].vertices.draw(&mut pass, range.clone());
            }
        }
        Ok(encoder)
    }

    /// The whole scene as one layer with its own camera and lights.
    fn encode_scene(
        &self,
        scene: &Scene,
        view: &wgpu::TextureView,
    ) -> Result<wgpu::CommandEncoder> {
        // One validation and one set of world matrices serve the whole frame.
        scene.validate()?;
        self.encode_placed(scene, &world_matrices_validated(scene)?, view)
    }

    /// [`Renderer::encode_scene`] for entities whose world matrices the caller made.
    fn encode_placed(
        &self,
        scene: &Scene,
        world: &BTreeMap<String, DMat4>,
        view: &wgpu::TextureView,
    ) -> Result<wgpu::CommandEncoder> {
        let snapshot = {
            let mut last = self.last();
            let mut cache = last.cache.clone();
            let vertices = cache.placed(scene, world)?;
            self.keep(&mut last, cache, vertices)?
        };
        let camera = geometry::camera_in(scene, world, self.width, self.height)?;
        let lighting = self.upload_lights(scene, world)?;
        let layers = [&snapshot];
        let order = self.check_layers(&layers, &camera, &lighting)?;
        self.encode(&layers, &order, &camera, &lighting, view)
    }

    fn present(
        &self,
        encode: impl FnOnce(&wgpu::TextureView) -> Result<wgpu::CommandEncoder>,
    ) -> Result<()> {
        let Some(surface) = &self.surface else {
            return fail("renderer has no window");
        };
        let frame = match surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                surface.configure(
                    &self.device,
                    self.config.as_ref().expect("window configuration"),
                );
                return Ok(());
            }
            Err(wgpu::SurfaceError::Timeout | wgpu::SurfaceError::Other) => return Ok(()),
            Err(e) => return Err(error(e)),
        };
        let view = frame.texture.create_view(&Default::default());
        self.queue.submit([encode(&view)?.finish()]);
        frame.present();
        Ok(())
    }

    pub fn draw(&mut self, scene: &Scene) -> Result<()> {
        self.present(|view| self.encode_scene(scene, view))
    }

    pub fn capture(&self, scene: &Scene, path: &Path) -> Result<()> {
        self.capture_frame(path, |view| self.encode_scene(scene, view))
    }

    fn capture_frame(
        &self,
        path: &Path,
        encode: impl FnOnce(&wgpu::TextureView) -> Result<wgpu::CommandEncoder>,
    ) -> Result<()> {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Scene capture"),
            size: wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let mut encoder = encode(&view)?;
        let row = (self.width * 4).div_ceil(256) * 256;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Capture readback"),
            size: row as u64 * self.height as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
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
        self.queue.submit([encoder.finish()]);
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = send.send(result);
            });
        self.device.poll(wgpu::PollType::Wait).map_err(error)?;
        receive.recv().map_err(error)?.map_err(error)?;
        let data = buffer.slice(..).get_mapped_range();
        let mut rgba = Vec::with_capacity((self.width * self.height * 4) as usize);
        for line in data.chunks(row as usize) {
            rgba.extend_from_slice(&line[..self.width as usize * 4]);
        }
        if matches!(
            self.format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        ) {
            for pixel in rgba.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
        }
        let file = std::fs::File::create(path)
            .map_err(|e| error(format!("cannot write {}: {e}", path.display())))?;
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(error)?;
        writer.write_image_data(&rgba).map_err(error)?;
        writer.finish().map_err(error)?;
        drop(data);
        buffer.unmap();
        Ok(())
    }
}

pub fn render_png(scene: &Scene, path: &Path, width: u32, height: u32) -> Result<String> {
    let renderer = pollster::block_on(Renderer::new(None, width, height))?;
    renderer.capture(scene, path)?;
    Ok(renderer.adapter)
}

use bytemuck::Zeroable;

/// Reuse is invisible in the pictures, so the shared buffers are compared here.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::room_demo;

    fn renderer() -> Option<Renderer> {
        match pollster::block_on(Renderer::new(None, 16, 16)) {
            Ok(renderer) => Some(renderer),
            Err(error) if error.0.starts_with("no GPU adapter") => {
                if crate::adapter::require_gpu_enabled() {
                    panic!(
                        "render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping GPU test: {error}"
                    );
                }
                eprintln!("skipped GPU test: {error}");
                None
            }
            Err(error) => panic!("{error}"),
        }
    }

    fn shared(a: &PreparedScene, b: &PreparedScene) -> bool {
        Arc::ptr_eq(&a.vertices, &b.vertices)
    }

    #[test]
    fn prepare_reuses_the_unchanged_data_of_the_call_before() {
        let Some(renderer) = renderer() else {
            return;
        };
        let scene = room_demo().unwrap();
        let first = renderer.prepare(&scene).unwrap();
        assert!(shared(&first, &renderer.prepare(&scene).unwrap()));
        let mut invalid = scene.clone();
        invalid.materials.clear();
        assert!(renderer.prepare(&invalid).is_err());
        assert!(shared(&first, &renderer.prepare(&scene).unwrap()));
        let store = SceneStore::new(scene).unwrap();
        let stored = renderer.prepare_store(&store).unwrap();
        assert!(shared(&stored, &renderer.prepare_store(&store).unwrap()));
    }

    #[test]
    fn capture_keeps_what_it_prepared() {
        let Some(renderer) = renderer() else {
            return;
        };
        let scene = room_demo().unwrap();
        let path = std::env::temp_dir().join(format!("formora-reuse-{}.png", std::process::id()));
        renderer.capture(&scene, &path).unwrap();
        let kept = renderer.last().vertices.clone().unwrap();
        renderer.capture(&scene, &path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(Arc::ptr_eq(
            &kept,
            &renderer.prepare(&scene).unwrap().vertices
        ));
    }

    #[test]
    fn a_branch_keeps_its_data_when_another_scene_is_prepared() {
        let Some(renderer) = renderer() else {
            return;
        };
        let scene = room_demo().unwrap();
        let base = renderer.prepare(&scene).unwrap();
        renderer.prepare(&Scene::default()).unwrap();
        let next = renderer.prepare_from(&base, &scene).unwrap();
        assert!(shared(&base, &next));
        let store = SceneStore::new(scene).unwrap();
        let base = renderer.prepare_store(&store).unwrap();
        renderer.prepare(&Scene::default()).unwrap();
        let next = renderer.prepare_store_from(&base, &store).unwrap();
        assert!(shared(&base, &next));
    }
}
