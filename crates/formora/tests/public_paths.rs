//! Rust hosts use these paths. They stay valid wherever the code behind them moves.
use formora::scene::{Scene, room_demo};

fn has_type<T>() {}

#[test]
fn modules_without_a_feature_keep_their_paths() {
    use formora::runtime::{motion, planar, strike, surface, visibility, weather};
    let _ = formora::agent::tools;
    let _ = formora::baseline::check;
    let _ = formora::headless::diagnose;
    {
        use formora::material_project::*;
        let _ = (import, inspect, load, sample, schemas, validate_bytes);
        let _ = (validator_revision, VALIDATOR_INPUTS, render_data::PROTOCOL);
    }
    {
        use formora::model_package::*;
        let _ = (import, schemas, sha256, validate_bytes, validator_revision);
    }
    let _ = formora::operations::registry;
    let _ = formora::parity::operations;
    let _ = formora::schema::check;
    has_type::<formora::error::Code>();
    has_type::<formora::evaluated::EvaluatedScene>();
    has_type::<formora::operation::Registry>();
    let _ = formora::scene_store::SceneStore::new;
    let _ = formora::session::Session::open;
    let _ = formora::transforms::world_matrices;
    let _ = formora::usd::document;
    let _ = formora::mesh::MAX_POLYGON_CORNERS;
    has_type::<formora::mesh::editing::Editing>();
    has_type::<formora::mesh::Tessellation>();
    has_type::<formora::mesh::TessellationDiagnostic>();
    has_type::<formora::mesh::PolygonTriangle>();
    has_type::<formora::mesh::DiagnosticCode>();
    has_type::<formora::model_package::Flag<true>>();
    has_type::<motion::Gait>();
    has_type::<planar::Hinge>();
    has_type::<strike::ArcStrike>();
    has_type::<surface::Surface>();
    has_type::<visibility::Clusters>();
    has_type::<weather::Emitter>();
}

/// The runtime, the CPU geometry and the diagnostics read the same scene value.
#[test]
fn one_scene_value_goes_through_every_layer() {
    let scene: Scene = room_demo().unwrap();
    let prepared = formora::runtime::PreparedScene::new(&scene).unwrap();
    assert!(prepared.meshes().contains_key("door_panel"));
    let vertices = formora::geometry::vertices(&scene).unwrap();
    // Eight cubes of twelve triangles.
    assert_eq!(vertices.len(), 8 * 12 * 3);
    let store = formora::scene_store::SceneStore::new(scene).unwrap();
    let stored = formora::geometry::GeometryCache::default()
        .vertices_store(&store)
        .unwrap();
    assert_eq!(stored.len(), vertices.len());
}

#[cfg(feature = "render")]
#[test]
fn the_material_renderer_keeps_its_paths() {
    let _ = formora::material_renderer::SHADER;
    has_type::<formora::material_renderer::Renderer>();
    has_type::<formora::material_renderer::GpuScene>();
    has_type::<formora::material_renderer::wgpu::Device>();
}

#[cfg(feature = "preview")]
#[test]
fn the_preview_and_the_pbr_renderer_keep_their_paths() {
    use formora::{pbr_renderer, preview};
    let _ = (preview::Playback::new, preview::render_png, preview::run);
    let _ = (pbr_renderer::render_glb_png, pbr_renderer::preview_glb);
    let _ = pbr_renderer::window_glb::preview_glb;
    let _ = pbr_renderer::validate_render_paths;
    let _ = pbr_renderer::glb::load_glb_file;
    let _ = pbr_renderer::gpu::PBR_SHADER;
    has_type::<preview::PreparedLighting>();
    has_type::<preview::PreparedScene>();
    has_type::<preview::Renderer>();
    has_type::<pbr_renderer::RenderGlbOptions>();
    has_type::<pbr_renderer::RenderGlbReport>();
    has_type::<pbr_renderer::BackdropMode>();
    has_type::<pbr_renderer::camera::CameraState>();
    // Compiles only while both paths name one type.
    let _: fn(preview::math::Vertex) -> formora::geometry::Vertex = |vertex| vertex;
    let _: fn(preview::math::Camera) -> formora::geometry::Camera = |camera| camera;
}
