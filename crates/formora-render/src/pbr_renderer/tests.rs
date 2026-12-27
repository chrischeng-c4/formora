use super::RenderGlbOptions;
use super::camera::{CameraState, eight_corners, reversed_z_perspective_rh};
use super::glb::{TextureSemantic, generate_mipmap_pyramid, load_glb_bytes, y_up_to_z_up_matrix};
use super::gpu::{
    GBUFFER_SHADER, PBR_SHADER, POST_SHADER, SHADOW_SHADER, SKY_SHADER, SSAO_BLUR_SHADER,
    SSAO_SHADER, render_glb_png,
};
use super::test_dir::TestDir;

use glam::{DMat4, DVec3, DVec4};
use serde_json::json;

#[test]
fn all_pbr_wgsl_shaders_validate_with_naga() {
    let shaders = [
        ("shadow", SHADOW_SHADER, 2),
        ("gbuffer", GBUFFER_SHADER, 2),
        ("ssao", SSAO_SHADER, 2),
        ("ssao_blur", SSAO_BLUR_SHADER, 2),
        ("sky", SKY_SHADER, 2),
        ("pbr", PBR_SHADER, 2),
        ("post", POST_SHADER, 2),
    ];
    for (name, src, expected_eps) in shaders {
        let module = naga::front::wgsl::parse_str(src)
            .unwrap_or_else(|e| panic!("WGSL parse failed in {name}: {e}"));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("WGSL validate failed in {name}: {e}"));
        assert_eq!(
            module.entry_points.len(),
            expected_eps,
            "unexpected entry points in {name}"
        );
    }
}

#[test]
fn reversed_z_perspective_maps_near_to_one_and_far_to_zero() {
    let near = 2.0;
    let far = 500_000.0;
    let proj = reversed_z_perspective_rh(60f64.to_radians(), 16.0 / 9.0, near, far);
    let c_near = proj * DVec4::new(0.0, 0.0, -near, 1.0);
    let c_far = proj * DVec4::new(0.0, 0.0, -far, 1.0);
    assert!((c_near.z / c_near.w - 1.0).abs() < 1e-9);
    assert!((c_far.z / c_far.w - 0.0).abs() < 1e-9);
}

#[test]
fn y_up_to_z_up_matrix_preserves_handedness_and_inverts_a_z_up_export() {
    let m = y_up_to_z_up_matrix();
    assert!((m.determinant() - 1.0).abs() < 1e-12);
    // A Z-up (X, Y, Z) scene exported to glTF Y-up is (X, Z, -Y).
    let x = 123.0;
    let y = -456.0;
    let z = 789.0;
    let gltf_p = DVec3::new(x, z, -y);
    let z_up = m.transform_point3(gltf_p);
    assert!((z_up - DVec3::new(x, y, z)).length() < 1e-12);
}

#[test]
fn camera_8corner_auto_fit_never_clips_across_aspect_ratios() {
    let bmin = [-500.0f32, -800.0, -32.0];
    let bmax = [500.0f32, 800.0, 508.0];
    let opts = RenderGlbOptions {
        width: 1920,
        height: 1080,
        azimuth_deg: 38.0,
        elevation_deg: 34.0,
        dist_scale: 1.0,
        ..Default::default()
    };
    let cam = CameraState::fit_from_options(bmin, bmax, &opts);
    let mats = cam.build_matrices(1920, 1080, 135.0, 24.0, 4096);
    assert!(
        mats.max_ndc_fill <= 0.89 && mats.max_ndc_fill >= 0.55,
        "unexpected NDC fill {}",
        mats.max_ndc_fill
    );

    // Every AABB corner must also project inside light shadow frustum [0,1] Z & [-1,1] XY
    let lvp = DMat4::from_cols_array(&mats.light_view_proj.to_cols_array().map(f64::from));
    for c in eight_corners(cam.bbox_min, cam.bbox_max) {
        let lc = lvp * DVec4::new(c.x, c.y, c.z, 1.0);
        let ndc = lc.truncate() / lc.w;
        assert!(ndc.x.abs() <= 1.0 && ndc.y.abs() <= 1.0);
        assert!(ndc.z >= 0.0 && ndc.z <= 1.0);
    }
}

#[test]
fn camera_auto_fit_frames_small_scenes_like_large_ones() {
    for side in [0.001f32, 0.01, 0.1, 2.0, 1000.0] {
        let half = side * 0.5;
        let opts = RenderGlbOptions {
            width: 640,
            height: 400,
            ..Default::default()
        };
        let cam = CameraState::fit_from_options([-half; 3], [half; 3], &opts);
        let mats = cam.build_matrices(640, 400, 135.0, 24.0, 4096);
        assert!(
            (0.8..=0.89).contains(&mats.max_ndc_fill),
            "side {side}: fill {}",
            mats.max_ndc_fill
        );

        // The whole box is between the camera planes and inside the shadow map,
        // and the shadow map is not much larger than the box.
        let lvp = DMat4::from_cols_array(&mats.light_view_proj.to_cols_array().map(f64::from));
        let vp = DMat4::from_cols_array(&mats.view_proj.to_cols_array().map(f64::from));
        let mut widest = 0.0f64;
        for c in eight_corners(cam.bbox_min, cam.bbox_max) {
            let clip = vp * DVec4::new(c.x, c.y, c.z, 1.0);
            assert!((0.0..=1.0).contains(&(clip.z / clip.w)), "side {side}");
            let lc = lvp * DVec4::new(c.x, c.y, c.z, 1.0);
            assert!(lc.x.abs() <= 1.0 && lc.y.abs() <= 1.0, "side {side}");
            assert!((0.0..=1.0).contains(&lc.z), "side {side}");
            widest = widest.max(lc.x.abs()).max(lc.y.abs());
        }
        assert!(widest > 0.6, "side {side}: shadow map uses only {widest}");
    }
}

#[test]
fn normal_mipmap_generator_renormalizes_levels() {
    let level0 = vec![
        128, 128, 255, 255, 200, 128, 230, 255, // row 0
        128, 200, 230, 255, 160, 160, 245, 255, // row 1
    ];
    let mips = generate_mipmap_pyramid(2, 2, level0, TextureSemantic::NormalMap);
    assert_eq!(mips.len(), 2);
    assert_eq!(mips[1].len(), 4);
    let nx = (mips[1][0] as f32 / 255.0) * 2.0 - 1.0;
    let ny = (mips[1][1] as f32 / 255.0) * 2.0 - 1.0;
    let nz = (mips[1][2] as f32 / 255.0) * 2.0 - 1.0;
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    assert!((len - 1.0).abs() < 0.05, "expected unit normal, len={len}");
}

fn build_test_glb_bytes() -> Vec<u8> {
    // Minimal 1-triangle cube/pyramid glTF 2.0 binary with COLOR_0 and embedded 2x2 PNG
    let mut png_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_bytes, 2, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&[
            210, 175, 110, 255, 190, 150, 90, 255, // row 0
            170, 130, 80, 255, 230, 195, 130, 255, // row 1
        ])
        .unwrap();
    }

    let positions: [[f32; 3]; 4] = [
        [-1.0, 0.0, 1.0],
        [1.0, 0.0, 1.0],
        [1.0, 0.0, -1.0],
        [-1.0, 0.0, -1.0],
    ];
    let uvs: [[f32; 2]; 4] = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let indices: [u32; 6] = [0, 1, 2, 0, 2, 3];

    let mut bin = Vec::new();
    let pos_off = 0usize;
    for p in &positions {
        for f in p {
            bin.extend_from_slice(&f.to_le_bytes());
        }
    }
    let uv_off = bin.len();
    for u in &uvs {
        for f in u {
            bin.extend_from_slice(&f.to_le_bytes());
        }
    }
    let idx_off = bin.len();
    for i in &indices {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    let png_off = bin.len();
    bin.extend_from_slice(&png_bytes);
    while bin.len() % 4 != 0 {
        bin.push(0);
    }

    let gltf = json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0] }],
        "nodes": [{ "name": "quad", "mesh": 0 }],
        "meshes": [{
            "primitives": [{
                "attributes": { "POSITION": 0, "TEXCOORD_0": 1 },
                "indices": 2,
                "material": 0
            }]
        }],
        "materials": [{
            "name": "test_pbr_mat",
            "pbrMetallicRoughness": {
                "baseColorTexture": { "index": 0 },
                "metallicFactor": 0.1,
                "roughnessFactor": 0.65
            }
        }],
        "textures": [{ "source": 0 }],
        "images": [{ "bufferView": 3, "mimeType": "image/png" }],
        "bufferViews": [
            { "buffer": 0, "byteOffset": pos_off, "byteLength": 48 },
            { "buffer": 0, "byteOffset": uv_off, "byteLength": 32 },
            { "buffer": 0, "byteOffset": idx_off, "byteLength": 24 },
            { "buffer": 0, "byteOffset": png_off, "byteLength": png_bytes.len() }
        ],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5126, "count": 4, "type": "VEC2" },
            { "bufferView": 2, "componentType": 5125, "count": 6, "type": "SCALAR" }
        ],
        "buffers": [{ "byteLength": bin.len() }]
    });
    let mut json_bytes = serde_json::to_vec(&gltf).unwrap();
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
    }

    let total_len = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total_len);
    glb.extend_from_slice(&0x4654_6C67u32.to_le_bytes());
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total_len as u32).to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
    glb.extend_from_slice(&bin);
    glb
}

#[test]
fn loads_synthetic_glb_and_renders_png_on_gpu() {
    let glb_bytes = build_test_glb_bytes();
    let parsed = load_glb_bytes(&glb_bytes).unwrap();
    assert_eq!(parsed.primitives.len(), 1);
    assert_eq!(parsed.triangle_count, 2);
    assert_eq!(parsed.textures.len(), 1);
    assert!((parsed.full_bbox_max[0] - 1.0).abs() < 1e-4);

    let dir = TestDir::new("render");
    let glb_path = dir.path("test_quad.glb");
    let png_path = dir.path("test_quad.png");
    std::fs::write(&glb_path, &glb_bytes).unwrap();

    let report = render_glb_png(
        &glb_path,
        &png_path,
        &RenderGlbOptions {
            width: 320,
            height: 240,
            ocean_horizon: true,
            ..Default::default()
        },
    );
    let report = match report {
        Err(e) if e.contains("GPU adapter") => {
            if crate::adapter::require_gpu_enabled() {
                panic!("render.no_adapter: FORMORA_REQUIRE_GPU=1 forbids skipping GPU test: {e}");
            }
            eprintln!("skipped GPU render: no adapter ({e})");
            return;
        }
        other => other.unwrap(),
    };
    assert_eq!(report.width, 320);
    assert_eq!(report.height, 240);
    assert_eq!(report.triangles, 2);
    let png_data = std::fs::read(&png_path).unwrap();
    assert!(png_data.len() > 200);
}

fn noop_instance() -> wgpu::Instance {
    wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::NOOP,
        backend_options: wgpu::BackendOptions {
            noop: wgpu::NoopBackendOptions { enable: true },
            ..Default::default()
        },
        ..Default::default()
    })
}

#[test]
fn noop_pbr_renderer_exercises_pipeline_upload_resize_encode_and_capture() {
    use super::BackdropMode;
    use super::glb::{
        AlphaMode, DecodedTexture, LoadedGlbScene, PbrMaterial, PbrPrimitive, PbrVertex,
        TextureRef, TextureSamplerSpec, WrapMode,
    };
    use super::gpu::PbrGpuRenderer;

    // Zero dimensions & oversized dimensions
    assert!(
        pollster::block_on(PbrGpuRenderer::new_with_instance(
            noop_instance(),
            None,
            0,
            10,
            1
        ))
        .is_err()
    );
    assert!(
        pollster::block_on(PbrGpuRenderer::new_with_instance(
            noop_instance(),
            None,
            100_000,
            10,
            1
        ))
        .is_err()
    );

    let mut renderer = pollster::block_on(PbrGpuRenderer::new_with_instance(
        noop_instance(),
        None,
        64,
        48,
        4,
    ))
    .unwrap();
    assert!(renderer.adapter.to_lowercase().contains("noop"));

    // No-op resize branches + real resize
    renderer.resize(0, 48);
    renderer.resize(64, 48);
    renderer.resize(80, 60);
    assert_eq!((renderer.width, renderer.height), (80, 60));

    // Also verify non-MSAA path
    let r1 = pollster::block_on(PbrGpuRenderer::new_with_instance(
        noop_instance(),
        None,
        32,
        32,
        1,
    ))
    .unwrap();

    // Rich scene exercising water/glass/terrain flags, mask/blend/opaque, double-sided,
    // all 3 WrapModes, linear/nearest, sRGB + linear mipmap textures
    let tri_verts = vec![
        PbrVertex {
            position: [0.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
            color: [1.0; 4],
        },
        PbrVertex {
            position: [1.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [1.0, 0.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
            color: [1.0; 4],
        },
        PbrVertex {
            position: [0.0, 1.0, 0.0],
            normal: [0.0, 0.0, 1.0],
            uv: [0.0, 1.0],
            tangent: [1.0, 0.0, 0.0, 1.0],
            color: [1.0; 4],
        },
    ];
    let scene = LoadedGlbScene {
        origin: [0.0, 0.0, 0.0],
        textures: vec![
            DecodedTexture {
                width: 2,
                height: 2,
                is_srgb: true,
                mips: vec![vec![200; 16], vec![200; 4]],
            },
            DecodedTexture {
                width: 2,
                height: 2,
                is_srgb: false,
                mips: vec![vec![128; 16], vec![128; 4]],
            },
        ],
        materials: vec![
            PbrMaterial {
                name: "ocean_water".into(),
                alpha_mode: AlphaMode::Blend,
                double_sided: true,
                base_color_tex: Some(TextureRef {
                    index: 0,
                    sampler: TextureSamplerSpec {
                        wrap_u: WrapMode::ClampToEdge,
                        wrap_v: WrapMode::MirroredRepeat,
                        linear: false,
                    },
                }),
                normal_tex: Some(TextureRef {
                    index: 1,
                    sampler: TextureSamplerSpec {
                        wrap_u: WrapMode::Repeat,
                        wrap_v: WrapMode::Repeat,
                        linear: true,
                    },
                }),
                ..Default::default()
            },
            PbrMaterial {
                name: "glass_tower".into(),
                alpha_mode: AlphaMode::Mask,
                double_sided: false,
                ..Default::default()
            },
            PbrMaterial {
                name: "terrain_ground".into(),
                alpha_mode: AlphaMode::Opaque,
                double_sided: true,
                ..Default::default()
            },
        ],
        primitives: vec![
            PbrPrimitive {
                name: "sea".into(),
                material_index: 0,
                vertices: tri_verts.clone(),
                indices: vec![0, 1, 2],
                bbox_min: [0.0; 3],
                bbox_max: [1.0; 3],
                is_backdrop_like: true,
            },
            PbrPrimitive {
                name: "tower".into(),
                material_index: 1,
                vertices: tri_verts.clone(),
                indices: vec![0, 1, 2],
                bbox_min: [0.0; 3],
                bbox_max: [1.0; 3],
                is_backdrop_like: false,
            },
            PbrPrimitive {
                name: "ground".into(),
                material_index: 2,
                vertices: tri_verts,
                indices: vec![0, 1, 2],
                bbox_min: [0.0; 3],
                bbox_max: [1.0; 3],
                is_backdrop_like: false,
            },
        ],
        full_bbox_min: [0.0; 3],
        full_bbox_max: [1.0; 3],
        core_bbox_min: [0.0; 3],
        core_bbox_max: [1.0; 3],
        mesh_count: 3,
        triangle_count: 3,
    };

    renderer.upload_scene(&scene).unwrap();

    // draw_window without surface returns error
    let opts = RenderGlbOptions {
        width: 80,
        height: 60,
        ssao: true,
        backdrop: BackdropMode::Sky,
        ocean_horizon: true,
        ..Default::default()
    };
    let cam = CameraState::fit_from_options([0.0; 3], [1.0; 3], &opts);
    assert!(renderer.draw_window(&cam, &opts).is_err());

    // Capture PNG with SSAO + Sky + ocean_horizon
    let dir = TestDir::new("noop-capture");
    let out1 = dir.path("out/sky.png");
    let (mats, _ms) = renderer.capture_png(&cam, &opts, &out1).unwrap();
    assert!(mats.camera_distance > 0.0);
    assert!(out1.is_file());

    // Capture PNG with Studio, no SSAO, no ocean_horizon, MSAA 1x
    let opts_studio = RenderGlbOptions {
        width: 32,
        height: 32,
        ssao: false,
        backdrop: BackdropMode::Studio,
        ocean_horizon: false,
        msaa_samples: 1,
        ..Default::default()
    };
    let out2 = dir.path("studio.png");
    r1.capture_png(&cam, &opts_studio, &out2).unwrap();
    assert!(out2.is_file());

    // Also test non-ocean_horizon encode path with uploaded meshes (blend + opaque)
    let out3 = dir.path("all_meshes.png");
    renderer.capture_png(&cam, &opts_studio, &out3).unwrap();
    assert!(out3.is_file());

    // Oversized texture rejected before upload
    let mut bad_tex = scene.clone();
    bad_tex.textures[0].width = 100_000;
    assert!(renderer.upload_scene(&bad_tex).is_err());

    // write_png path without file name rejected
    assert!(
        renderer
            .capture_png(&cam, &opts, std::path::Path::new("/"))
            .is_err()
    );

    // write_png rename failure cleans up temp file when target is a directory
    let target_dir = dir.path("target_is_dir");
    std::fs::create_dir_all(&target_dir).unwrap();
    assert!(renderer.capture_png(&cam, &opts, &target_dir).is_err());

    // draw_glb_png_with_instance exercises both focus_core modes end-to-end
    let report = super::gpu::draw_glb_png_with_instance(
        noop_instance(),
        &scene,
        &dir.path("report_full.png"),
        &opts,
        std::time::Instant::now(),
    )
    .unwrap();
    assert_eq!(report.triangles, 3);
    let mut core_opts = opts.clone();
    core_opts.focus_core = true;
    let report_core = super::gpu::draw_glb_png_with_instance(
        noop_instance(),
        &scene,
        &dir.path("report_core.png"),
        &core_opts,
        std::time::Instant::now(),
    )
    .unwrap();
    assert_eq!(report_core.primitives, 3);
}
