//! Physical sky equirectangular HDR baking (`sky.bake`) with WGSL GPU shader and matching CPU path.
//! See `docs/sky.md`.
pub mod exr;

use crate::cpu_raster::{MAX_IMAGE_SIDE, RenderEngine};
use formora_core::error::{Code, Error};
use formora_core::operation::{ExternalContext, Operation, RegistrationError, Registry, Result};
use formora_core::sky::{SkyData, equirect_pixel_dir, sample_sky, solar_position};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;

/// WGSL single-scattering physical sky + 3D noise cloud shader.
#[cfg(feature = "render")]
pub const SKY_SHADER: &str = include_str!("sky.wgsl");

/// Registers `sky.bake`.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    registry.add(
        Operation::external(
            "sky.bake",
            "Bake the scene sky to an equirectangular HDR OpenEXR (.exr) environment map",
            sky_bake,
        )
        .example(json!({
            "width": 64,
            "engine": "cpu",
            "output": "sky.exr"
        })),
    )?;
    Ok(())
}

fn default_bake_width() -> u32 {
    1024
}

fn default_engine() -> RenderEngine {
    RenderEngine::Auto
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkyBakeInput {
    /// Output OpenEXR path (must end in `.exr` and lie outside the project folder).
    pub output: PathBuf,
    /// Equirectangular width in pixels (even integer `16..=8192`, default `1024`).
    #[serde(default = "default_bake_width")]
    pub width: u32,
    /// Optional equirectangular height in pixels (defaults to `width / 2`, `8..=4096`).
    pub height: Option<u32>,
    /// Elapsed seconds into weather transition and cloud wind motion (default `0`).
    #[serde(default)]
    pub at_s: f64,
    /// Baking backend: `auto`, `gpu`, or `cpu` (default `auto`).
    #[serde(default = "default_engine")]
    pub engine: RenderEngine,
    /// Overwrite an existing file at `output` (default `false`).
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SkyBakeOutput {
    pub output: String,
    pub width: u32,
    pub height: u32,
    pub engine: String,
    pub gpu_adapter: Option<String>,
    pub solar_azimuth_degrees: f64,
    pub solar_elevation_degrees: f64,
}

/// CPU equirectangular sky baker using `formora_core::sky::sample_sky`.
pub fn bake_sky_cpu(
    sky: &SkyData,
    width: usize,
    height: usize,
    at_s: f64,
) -> Result<Vec<[f32; 3]>> {
    let total = width.checked_mul(height).ok_or_else(|| {
        Error::new(
            Code::SkyInvalidParameter,
            "/width",
            "bake dimensions overflow",
        )
    })?;
    let mut pixels = Vec::with_capacity(total);
    for y in 0..height {
        for x in 0..width {
            let dir = equirect_pixel_dir(x, y, width, height);
            let s = sample_sky(sky, dir, 0.0, at_s)?;
            pixels.push([
                s.radiance[0].clamp(0.0, 65_000.0) as f32,
                s.radiance[1].clamp(0.0, 65_000.0) as f32,
                s.radiance[2].clamp(0.0, 65_000.0) as f32,
            ]);
        }
    }
    Ok(pixels)
}

#[cfg(feature = "preview")]
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SkyUniformsGpu {
    rayleigh: [f32; 4],
    mie: [f32; 4],
    ozone: [f32; 4],
    planet: [f32; 4],
    sun_and_coverage: [f32; 4],
    cloud: [f32; 4],
    wind_and_fog: [f32; 4],
}

/// Headless GPU equirectangular sky baker using `sky.wgsl` and `Rgba16Float` HDR target.
#[cfg(feature = "preview")]
pub fn bake_sky_gpu(
    sky: &SkyData,
    width: u32,
    height: u32,
    at_s: f64,
) -> Result<(Vec<[f32; 3]>, String)> {
    use wgpu::util::DeviceExt;

    let solar = solar_position(&sky.time)?;
    let weather = if sky.weather.active {
        sky.weather.values_at(at_s)
    } else {
        formora_core::sky::WeatherValues {
            cloud_coverage: sky.cloud.coverage,
            fog_density: sky.fog.density,
            precipitation: 0.0,
            wetness: 0.0,
            sun_visibility: 1.0,
            wind_speed_mps: sky.cloud.wind_speed_mps,
        }
    };
    let wind_rad = sky.cloud.wind_degrees * (std::f64::consts::PI / 180.0);
    let wind_x = (libm::sin(wind_rad) * weather.wind_speed_mps * at_s) as f32;
    let wind_y = (libm::cos(wind_rad) * weather.wind_speed_mps * at_s) as f32;
    let seed_u32 = (sky.cloud.seed as u32) ^ ((sky.cloud.seed >> 32) as u32);
    let uniforms = SkyUniformsGpu {
        rayleigh: [
            sky.atmosphere.rayleigh_scattering[0] as f32,
            sky.atmosphere.rayleigh_scattering[1] as f32,
            sky.atmosphere.rayleigh_scattering[2] as f32,
            sky.atmosphere.rayleigh_scale_height_m as f32,
        ],
        mie: [
            sky.atmosphere.mie_scattering as f32,
            sky.atmosphere.mie_absorption as f32,
            sky.atmosphere.mie_scale_height_m as f32,
            sky.atmosphere.mie_g as f32,
        ],
        ozone: [
            sky.atmosphere.ozone_absorption[0] as f32,
            sky.atmosphere.ozone_absorption[1] as f32,
            sky.atmosphere.ozone_absorption[2] as f32,
            sky.atmosphere.turbidity as f32,
        ],
        planet: [
            sky.atmosphere.earth_radius_m as f32,
            sky.atmosphere.atmosphere_radius_m as f32,
            sky.atmosphere.sun_intensity as f32,
            weather.sun_visibility as f32,
        ],
        sun_and_coverage: [
            solar.direction[0] as f32,
            solar.direction[1] as f32,
            solar.direction[2] as f32,
            weather.cloud_coverage as f32,
        ],
        cloud: [
            sky.cloud.altitude_m as f32,
            sky.cloud.thickness_m as f32,
            sky.cloud.density as f32,
            f32::from_bits(seed_u32),
        ],
        wind_and_fog: [wind_x, wind_y, weather.fog_density as f32, at_s as f32],
    };

    pollster::block_on(async move {
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        });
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
                label: Some("Formora sky bake"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
            })
            .await
            .map_err(|e| Error::new(Code::RenderFailed, "", e.to_string()))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Formora sky bake shader"),
            source: wgpu::ShaderSource::Wgsl(SKY_SHADER.into()),
        });
        let ubo = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Sky uniforms"),
            contents: bytemuck::bytes_of(&uniforms),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Sky bake bind group layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Sky bake bind group"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: ubo.as_entire_binding(),
            }],
        });
        let pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Sky bake pipeline layout"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });
        let pipeline = crate::core::gpu::create_render_pipeline(
            &device,
            &wgpu::RenderPipelineDescriptor {
                label: Some("Sky bake pipeline"),
                layout: Some(&pipe_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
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
        );

        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Sky bake HDR target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());

        let bytes_per_pixel = 8_u32; // Rgba16Float = 4 * 2 bytes
        let unpadded_bpr = width * bytes_per_pixel;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = unpadded_bpr.div_ceil(align) * align;
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Sky bake readback"),
            size: u64::from(padded_bpr) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Sky bake encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Sky bake pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(Some(encoder.finish()));

        let slice = readback.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = device.poll(wgpu::PollType::Wait);
        match rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                return Err(Error::new(
                    Code::RenderFailed,
                    "",
                    format!("map failed: {e}"),
                ));
            }
            Err(e) => {
                return Err(Error::new(
                    Code::RenderFailed,
                    "",
                    format!("map channel closed: {e}"),
                ));
            }
        }

        let mapped = slice.get_mapped_range();
        let mut pixels = Vec::with_capacity((width as usize) * (height as usize));
        for y in 0..height as usize {
            let row_start = y * padded_bpr as usize;
            for x in 0..width as usize {
                let off = row_start + x * 8;
                let r = exr::f16_to_f32(u16::from_le_bytes([mapped[off], mapped[off + 1]]));
                let g = exr::f16_to_f32(u16::from_le_bytes([mapped[off + 2], mapped[off + 3]]));
                let b = exr::f16_to_f32(u16::from_le_bytes([mapped[off + 4], mapped[off + 5]]));
                pixels.push([r.max(0.0), g.max(0.0), b.max(0.0)]);
            }
        }
        drop(mapped);
        readback.unmap();
        Ok((pixels, adapter_name))
    })
}

fn sky_bake(cx: &mut ExternalContext, input: SkyBakeInput) -> Result<SkyBakeOutput> {
    if input.width < 16 || input.width > MAX_IMAGE_SIDE || input.width % 2 != 0 {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/width",
            format!(
                "width must be an even integer in 16..={MAX_IMAGE_SIDE}, got {}",
                input.width
            ),
        ));
    }
    let height = input.height.unwrap_or(input.width / 2);
    if !(8..=MAX_IMAGE_SIDE / 2).contains(&height) {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/height",
            format!("height must be in 8..={}, got {height}", MAX_IMAGE_SIDE / 2),
        ));
    }
    if !input.at_s.is_finite() || input.at_s < 0.0 {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/at_s",
            format!("at_s must be finite and >= 0, got {}", input.at_s),
        ));
    }
    let is_exr = input
        .output
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exr"));
    if !is_exr {
        return Err(Error::new(
            Code::SkyInvalidParameter,
            "/output",
            "sky.bake output must end in .exr",
        ));
    }
    if cx.is_in_project(&input.output) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            "the output is in the project folder, where nothing else is written",
        )
        .hint("choose a place outside the project"));
    }
    if input.output.exists() && !input.overwrite {
        return Err(Error::new(
            Code::RenderOutputExists,
            "/output",
            format!("the output {:?} exists", input.output),
        )
        .hint("choose another name, or set overwrite to true"));
    }
    if let Some(parent) = input.output.parent().filter(|p| !p.as_os_str().is_empty()) {
        if !parent.is_dir() {
            return Err(Error::new(
                Code::RenderFailed,
                "/output",
                format!(
                    "cannot write {:?}: there is no folder {parent:?}",
                    input.output
                ),
            )
            .hint("make the folder first"));
        }
    }

    let sky = cx.scene()?.sky.clone().unwrap_or_default();
    let solar = solar_position(&sky.time)?;

    let (pixels, engine_used, gpu_adapter) = match input.engine {
        RenderEngine::Cpu => (
            bake_sky_cpu(&sky, input.width as usize, height as usize, input.at_s)?,
            "cpu",
            None,
        ),
        RenderEngine::Gpu => {
            #[cfg(feature = "preview")]
            {
                let (px, name) = bake_sky_gpu(&sky, input.width, height, input.at_s)?;
                (px, "gpu", Some(name))
            }
            #[cfg(not(feature = "preview"))]
            {
                return Err(Error::new(
                    Code::RenderNoAdapter,
                    "",
                    "no GPU adapter is available in this build",
                )
                .hint("use --engine cpu or --engine auto, or build with --features preview"));
            }
        }
        RenderEngine::Auto => {
            #[cfg(feature = "preview")]
            {
                match bake_sky_gpu(&sky, input.width, height, input.at_s) {
                    Ok((px, name)) => (px, "gpu", Some(name)),
                    Err(_) => (
                        bake_sky_cpu(&sky, input.width as usize, height as usize, input.at_s)?,
                        "cpu",
                        None,
                    ),
                }
            }
            #[cfg(not(feature = "preview"))]
            {
                (
                    bake_sky_cpu(&sky, input.width as usize, height as usize, input.at_s)?,
                    "cpu",
                    None,
                )
            }
        }
        RenderEngine::Path => {
            return Err(Error::new(
                Code::RenderInvalidSetting,
                "/engine",
                "engine \"path\" is not supported for sky.bake",
            )
            .hint("use --engine cpu, gpu, or auto"));
        }
    };

    exr::write_exr_rgb_f32(
        &input.output,
        input.width as usize,
        height as usize,
        &pixels,
    )?;
    Ok(SkyBakeOutput {
        output: input.output.to_string_lossy().into_owned(),
        width: input.width,
        height,
        engine: engine_used.to_owned(),
        gpu_adapter,
        solar_azimuth_degrees: solar.azimuth_degrees,
        solar_elevation_degrees: solar.elevation_degrees,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_bake_noon_zenith_is_blue() {
        let sky = SkyData {
            cloud: formora_core::sky::CloudParams {
                coverage: 0.0,
                ..Default::default()
            },
            fog: formora_core::sky::FogParams {
                density: 0.0,
                ..Default::default()
            },
            time: formora_core::sky::SkyTime {
                latitude_degrees: 51.4778,
                longitude_degrees: 0.0,
                utc: "2026-06-21T12:00:00Z".to_owned(),
            },
            ..Default::default()
        };
        let px = bake_sky_cpu(&sky, 32, 16, 0.0).unwrap();
        assert_eq!(px.len(), 32 * 16);
        let zenith = px[16];
        assert!(
            zenith[2] > zenith[0],
            "expected blue zenith, got {zenith:?}"
        );
    }

    #[cfg(feature = "render")]
    #[test]
    fn sky_wgsl_validates_with_naga() {
        let module = naga::front::wgsl::parse_str(SKY_SHADER).expect("sky.wgsl must parse");
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        );
        validator.validate(&module).expect("sky.wgsl must validate");
    }
}
