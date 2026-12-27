//! An external Rust host of the renderer. It draws offscreen and opens no window.
//! Each test that needs a GPU is skipped when there is no adapter.
#![cfg(feature = "preview")]
use formora::geometry::{self, Camera};
use formora::preview::{PreparedScene, Renderer};
use formora::scene::{
    Annotation, Entity, EntityKind, Geometry, Material, Scene, SceneError, Transform, room_demo,
};
use formora::scene_store::{SceneStore, SceneUpdate};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const WIDTH: u32 = 101;
const HEIGHT: u32 = 64;

/// Compiles the calls of a host with its own window. Tests never open one.
#[allow(dead_code)]
async fn windowed_host(
    window: Arc<winit::window::Window>,
    scene: &Scene,
) -> Result<(), SceneError> {
    let mut renderer = Renderer::new(Some(window), WIDTH, HEIGHT).await?;
    renderer.resize(WIDTH, HEIGHT)?;
    renderer.draw(scene)?;
    let layer = renderer.prepare(scene)?;
    let camera = geometry::camera(scene, WIDTH, HEIGHT)?;
    let lighting = renderer.prepare_lighting(scene)?;
    renderer.draw_layers(&[&layer], &camera, &lighting)
}

fn renderer() -> Option<Renderer> {
    match pollster::block_on(Renderer::new(None, WIDTH, HEIGHT)) {
        Ok(renderer) => Some(renderer),
        Err(error) if error.0.starts_with("no GPU adapter") => {
            if formora::adapter::require_gpu_enabled() {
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

struct Output(PathBuf);
impl Output {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(std::env::temp_dir().join(format!(
            "formora-renderer-{}-{}.png",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }
    /// Width, height and RGBA bytes.
    fn pixels(&self) -> (u32, u32, Vec<u8>) {
        let file = std::io::BufReader::new(std::fs::File::open(&self.0).unwrap());
        let mut reader = png::Decoder::new(file).read_info().unwrap();
        let mut data = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut data).unwrap();
        (info.width, info.height, data)
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn full(renderer: &Renderer, scene: &Scene) -> (u32, u32, Vec<u8>) {
    let output = Output::new();
    renderer.capture(scene, &output.0).unwrap();
    output.pixels()
}

/// Capture of the layers with the camera and lights of `whole`.
fn layered(renderer: &Renderer, layers: &[&PreparedScene], whole: &Scene) -> (u32, u32, Vec<u8>) {
    let camera = geometry::camera(whole, renderer.width, renderer.height).unwrap();
    let lighting = renderer.prepare_lighting(whole).unwrap();
    let output = Output::new();
    renderer
        .capture_layers(layers, &camera, &lighting, &output.0)
        .unwrap();
    output.pixels()
}

fn material(color: [f64; 4]) -> Material {
    Material {
        base_color: color,
        roughness: 0.7,
        metallic: 0.,
    }
}

fn entity(translation: [f64; 3], content: EntityKind) -> Entity {
    Entity {
        name: "Entity".into(),
        parent: None,
        transform: Transform {
            translation,
            ..Default::default()
        },
        content,
    }
}

/// One cube with its own material `paint`, and a lamp.
fn cube(id: &str, x: f64, color: [f64; 4]) -> Scene {
    let mut scene = Scene::default();
    scene.materials.insert("paint".into(), material(color));
    scene.entities.insert(
        id.into(),
        entity(
            [x, 0., 0.],
            EntityKind::Mesh {
                geometry: Geometry::Cube { size: [2.; 3] },
                material: Some("paint".into()),
            },
        ),
    );
    scene.entities.insert(
        "lamp".into(),
        entity(
            [2., -3., 5.],
            EntityKind::Light {
                color: [1.; 3],
                intensity: 100.,
            },
        ),
    );
    scene
}

const RED: [f64; 4] = [1., 0., 0., 1.];
const BLUE: [f64; 4] = [0., 0., 1., 1.];

/// The same entities in one scene. Material IDs must differ there.
fn union(a: &Scene, b: &Scene) -> Scene {
    let mut whole = a.clone();
    whole
        .materials
        .insert("paint2".into(), b.materials["paint"].clone());
    for (id, mut entity) in b.entities.clone() {
        if let EntityKind::Mesh { material, .. } = &mut entity.content {
            *material = Some("paint2".into());
        }
        whole.entities.insert(id, entity);
    }
    whole.annotations.extend(b.annotations.clone());
    whole
}

fn message<T>(result: Result<T, SceneError>) -> String {
    match result {
        Ok(_) => panic!("the call must fail"),
        Err(error) => error.0,
    }
}

#[test]
fn invalid_sizes_are_errors_and_resize_keeps_the_old_size() {
    for (width, height) in [(0, 10), (10, 0)] {
        let error = message(pollster::block_on(Renderer::new(None, width, height)));
        assert!(error.starts_with("render size must be nonzero"), "{error}");
    }
    let Some(mut renderer) = renderer() else {
        return;
    };
    for (width, height) in [(8193, 1), (1, 100_000)] {
        let error = message(pollster::block_on(Renderer::new(None, width, height)));
        assert!(
            error.starts_with("render size exceeds the GPU limit"),
            "{error}"
        );
        let error = message(renderer.resize(width, height));
        assert!(
            error.starts_with("render size exceeds the GPU limit"),
            "{error}"
        );
    }
    for (width, height) in [(0, 0), (0, 5), (5, 0)] {
        let error = message(renderer.resize(width, height));
        assert!(error.starts_with("render size must be nonzero"), "{error}");
    }
    assert_eq!((renderer.width, renderer.height), (WIDTH, HEIGHT));
}

#[test]
fn capture_follows_the_data_and_a_failure_keeps_the_old_file() {
    let Some(mut renderer) = renderer() else {
        return;
    };
    let mut scene = cube("a", 0., RED);
    let first = full(&renderer, &scene);
    assert_eq!((first.0, first.1), (WIDTH, HEIGHT));
    assert_eq!(first, full(&renderer, &scene));
    scene.materials.insert("paint".into(), material(BLUE));
    assert_ne!(first, full(&renderer, &scene));
    renderer.resize(65, 33).unwrap();
    let resized = full(&renderer, &scene);
    assert_eq!((resized.0, resized.1), (65, 33));
    assert!(message(renderer.draw(&scene)).starts_with("renderer has no window"));
    let output = Output::new();
    std::fs::write(&output.0, b"old").unwrap();
    scene.materials.clear();
    assert!(renderer.capture(&scene, &output.0).is_err());
    assert_eq!(std::fs::read(&output.0).unwrap(), b"old");
}

#[test]
fn layers_equal_the_full_scene_in_entity_id_order() {
    let Some(renderer) = renderer() else {
        return;
    };
    // Two cubes in the same place: the lower ID wins at equal depth.
    let mut high = cube("b", 0., BLUE);
    high.annotations.push(Annotation {
        entity: None,
        position: [0., -1.5, 1.],
        text: "mark".into(),
    });
    let low = cube("a", 0., RED);
    let whole = union(&low, &high);
    let expected = full(&renderer, &whole);
    let low_layer = renderer.prepare(&low).unwrap();
    let high_layer = renderer.prepare(&high).unwrap();
    assert_eq!(low_layer.vertex_count(), 36);
    assert_eq!(high_layer.vertex_count(), 72);
    for layers in [[&low_layer, &high_layer], [&high_layer, &low_layer]] {
        assert_eq!(layered(&renderer, &layers, &whole), expected);
    }
    assert_ne!(layered(&renderer, &[&high_layer], &high), expected);
    // Separate places, and IDs that interleave between the layers.
    let mut odd = cube("a", -2.5, RED);
    odd.entities.insert("c".into(), odd.entities["a"].clone());
    odd.entities.get_mut("c").unwrap().transform.translation[0] = 2.5;
    let even = cube("b", -1.5, BLUE);
    let whole = union(&odd, &even);
    let layers = [
        &renderer.prepare(&odd).unwrap(),
        &renderer.prepare(&even).unwrap(),
    ];
    assert_eq!(layered(&renderer, &layers, &whole), full(&renderer, &whole));
    let empty = Scene::default();
    assert_eq!(layered(&renderer, &[], &empty), full(&renderer, &empty));
}

#[test]
fn snapshots_are_immutable_and_branch_without_interference() {
    let Some(renderer) = renderer() else {
        return;
    };
    let base_scene = cube("a", 0., RED);
    let base = renderer.prepare(&base_scene).unwrap();
    let base_pixels = full(&renderer, &base_scene);
    let mut moved = base_scene.clone();
    moved.entities.get_mut("a").unwrap().transform.translation[0] = 2.;
    let mut painted = base_scene.clone();
    painted.materials.insert("paint".into(), material(BLUE));
    renderer.prepare(&room_demo().unwrap()).unwrap();
    let moved_layer = renderer.prepare_from(&base, &moved).unwrap();
    let painted_layer = renderer.prepare_from(&base, &painted).unwrap();
    assert_eq!(
        layered(&renderer, &[&moved_layer], &moved),
        full(&renderer, &moved)
    );
    assert_eq!(
        layered(&renderer, &[&painted_layer], &painted),
        full(&renderer, &painted)
    );
    assert_eq!(layered(&renderer, &[&base], &base_scene), base_pixels);
    let mut invalid = base_scene.clone();
    invalid.materials.clear();
    assert_eq!(
        message(renderer.prepare_from(&base, &invalid)),
        invalid.validate().unwrap_err().0
    );
    assert!(renderer.prepare(&invalid).is_err());
    assert_eq!(layered(&renderer, &[&base], &base_scene), base_pixels);
}

#[test]
fn store_preparation_equals_the_raw_scene() {
    let Some(renderer) = renderer() else {
        return;
    };
    let mut store = SceneStore::new(cube("a", 0., RED)).unwrap();
    let first = renderer.prepare_store(&store).unwrap();
    let before = store.scene().clone();
    assert_eq!(
        layered(&renderer, &[&first], &before),
        full(&renderer, &before)
    );
    let mut transform = store.scene().entities["a"].transform.clone();
    transform.translation[0] = 2.;
    store
        .apply(SceneUpdate {
            transforms: [("a".to_owned(), transform.clone())].into(),
            ..Default::default()
        })
        .unwrap();
    let next = renderer.prepare_store_from(&first, &store).unwrap();
    assert_eq!(
        layered(&renderer, &[&next], store.scene()),
        full(&renderer, store.scene())
    );
    assert_eq!(
        layered(&renderer, &[&first], &before),
        full(&renderer, &before)
    );
    transform.translation[0] = f64::MAX / 8.;
    store
        .apply(SceneUpdate {
            transforms: [("a".to_owned(), transform.clone())].into(),
            ..Default::default()
        })
        .unwrap();
    assert!(renderer.prepare_store_from(&next, &store).is_err());
    transform.translation[0] = 1.;
    store
        .apply(SceneUpdate {
            transforms: [("a".to_owned(), transform)].into(),
            ..Default::default()
        })
        .unwrap();
    let repaired = renderer.prepare_store(&store).unwrap();
    assert_eq!(
        layered(&renderer, &[&repaired], store.scene()),
        full(&renderer, store.scene())
    );
}

#[test]
fn lighting_checks_only_lights_and_their_parents() {
    let Some(renderer) = renderer() else {
        return;
    };
    let good = cube("a", 0., RED);
    let layer = renderer.prepare(&good).unwrap();
    let mut meshes_broken = good.clone();
    meshes_broken.materials.clear();
    let camera = geometry::camera(&good, WIDTH, HEIGHT).unwrap();
    let lighting = renderer.prepare_lighting(&meshes_broken).unwrap();
    let output = Output::new();
    renderer
        .capture_layers(&[&layer], &camera, &lighting, &output.0)
        .unwrap();
    assert_eq!(output.pixels(), full(&renderer, &good));
    // A parent places the light.
    let mut parented = good.clone();
    parented
        .entities
        .insert("rig".into(), entity([-6., 0., 0.], EntityKind::Empty));
    parented.entities.get_mut("lamp").unwrap().parent = Some("rig".into());
    assert_eq!(
        layered(&renderer, &[&layer], &parented),
        full(&renderer, &parented)
    );
    assert_ne!(full(&renderer, &parented), full(&renderer, &good));
    let breaks: [fn(&mut Scene); 3] = [
        |s| s.entities.get_mut("lamp").unwrap().parent = Some("missing".into()),
        |s| s.entities.get_mut("lamp").unwrap().parent = Some("lamp".into()),
        |s| {
            s.entities.get_mut("lamp").unwrap().content = EntityKind::Light {
                color: [1.; 3],
                intensity: f64::NAN,
            }
        },
    ];
    for change in breaks {
        let mut bad = good.clone();
        change(&mut bad);
        assert!(renderer.prepare_lighting(&bad).is_err());
    }
}

#[test]
fn foreign_duplicate_and_bad_camera_input_keeps_the_output() {
    let (Some(mut renderer), Some(other)) = (renderer(), renderer()) else {
        return;
    };
    let scene = cube("a", 0., RED);
    let layer = renderer.prepare(&scene).unwrap();
    let foreign = other.prepare(&scene).unwrap();
    let lighting = renderer.prepare_lighting(&scene).unwrap();
    let foreign_lighting = other.prepare_lighting(&scene).unwrap();
    let camera = geometry::camera(&scene, WIDTH, HEIGHT).unwrap();
    let broken = Camera {
        view_projection: glam::DMat4::NAN,
        position: camera.position,
    };
    let output = Output::new();
    std::fs::write(&output.0, b"old").unwrap();
    for (layers, camera, lighting, expected) in [
        (
            vec![&foreign],
            &camera,
            &lighting,
            "prepared scene belongs to another renderer",
        ),
        (
            vec![&layer],
            &camera,
            &foreign_lighting,
            "prepared lighting belongs to another renderer",
        ),
        (
            vec![&layer, &layer],
            &camera,
            &lighting,
            "duplicate prepared mesh entity",
        ),
        (
            vec![&layer],
            &broken,
            &lighting,
            "camera exceeds preview range",
        ),
        (vec![&layer], &camera, &lighting, "renderer has no window"),
    ] {
        let error = message(renderer.draw_layers(&layers, camera, lighting));
        assert!(error.starts_with(expected), "{error}");
        if expected != "renderer has no window" {
            let error = message(renderer.capture_layers(&layers, camera, lighting, &output.0));
            assert!(error.starts_with(expected), "{error}");
        }
    }
    assert!(message(renderer.prepare_from(&foreign, &scene)).contains("another renderer"));
    let store = SceneStore::new(scene).unwrap();
    assert!(message(renderer.prepare_store_from(&foreign, &store)).contains("another renderer"));
    assert_eq!(std::fs::read(&output.0).unwrap(), b"old");
}

#[test]
fn split_vertex_buffers_draw_the_same_picture() {
    let Some(mut renderer) = renderer() else {
        return;
    };
    let low = cube("a", -1.5, RED);
    let mut high = cube("b", 1.5, BLUE);
    high.annotations.push(Annotation {
        entity: None,
        position: [0., -1.5, 1.],
        text: "mark".into(),
    });
    let whole = union(&low, &high);
    let expected = full(&renderer, &whole);
    let device_limit = renderer.vertex_buffer_chunk_limit();
    assert!(device_limit >= 1 << 28);
    let single = renderer.prepare(&whole).unwrap();
    assert_eq!(single.vertex_count(), 108);
    assert_eq!(single.vertex_buffer_count(), 1);
    // One triangle for each buffer.
    renderer.set_vertex_buffer_chunk_limit(Some(144)).unwrap();
    let split = renderer.prepare_from(&single, &whole).unwrap();
    assert_eq!(split.vertex_count(), 108);
    assert_eq!(split.vertex_buffer_count(), 36);
    assert_eq!(single.vertex_buffer_count(), 1);
    assert_eq!(full(&renderer, &whole), expected);
    assert_eq!(layered(&renderer, &[&single], &whole), expected);
    assert_eq!(layered(&renderer, &[&split], &whole), expected);
    let layers = [
        &renderer.prepare(&high).unwrap(),
        &renderer.prepare(&low).unwrap(),
    ];
    assert_eq!(layered(&renderer, &layers, &whole), expected);
    for bytes in [0, 143, device_limit + 1, u64::MAX] {
        let error = message(renderer.set_vertex_buffer_chunk_limit(Some(bytes)));
        assert!(error.starts_with("vertex buffer"), "{error}");
        assert_eq!(renderer.vertex_buffer_chunk_limit(), 144);
    }
    renderer.set_vertex_buffer_chunk_limit(None).unwrap();
    assert_eq!(renderer.vertex_buffer_chunk_limit(), device_limit);
    assert_eq!(renderer.prepare(&whole).unwrap().vertex_buffer_count(), 1);
    assert_eq!(
        renderer
            .prepare(&Scene::default())
            .unwrap()
            .vertex_buffer_count(),
        0
    );
}

#[test]
fn a_face_with_authored_normals_reaches_the_screen() {
    let Some(renderer) = renderer() else {
        return;
    };
    const TINY: f64 = 1.0 / (1_u64 << 60) as f64;
    let scene: Scene = serde_json::from_value(serde_json::json!({
        "schema_version": 1, "revision": 0, "time_seconds": 0.0, "materials": {}, "doors": {},
        "annotations": [], "active_camera": "camera",
        "mesh_assets": {"mesh": {
            "vertices": {"a": [1, 1, 0], "b": [0, 0, 0], "c": [TINY, 0, 0]},
            "triangles": {"face": {"vertices": ["a", "b", "c"], "uv_layers": {},
                "corner_normals": [[0, 0, 1], [0, 0, 1], [0, 0, 1]], "material_slot": null}},
            "material_slots": []}},
        "entities": {
            "object": {"name": "Face", "parent": null,
                "transform": {"translation": [0,0,0], "rotation": [0,0,0,1], "scale": [1,1,1]},
                "content": {"kind": "mesh", "geometry": {"kind": "asset", "id": "mesh"}, "material": null}},
            "rig": {"name": "Rig", "parent": null,
                "transform": {"translation": [0,0,0], "rotation": [0,0,0,1], "scale": [1,1,1]},
                "content": {"kind": "empty"}},
            "camera": {"name": "Camera", "parent": "rig",
                "transform": {"translation": [0,0,6], "rotation": [0,0,0,1], "scale": [1,1,1]},
                "content": {"kind": "camera", "vertical_fov_degrees": 50.0, "near": 0.1, "far": 100.0}}},
        "object_context": {"states": {"camera": {"parent_inverse":
            [[TINY, 2, 0, 0], [0, 2, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]]}}}
    }))
    .unwrap();
    let mut without = scene.clone();
    without.entities.remove("object");
    let background = full(&renderer, &without).2;
    let pixels = full(&renderer, &scene);
    let drawn = pixels
        .2
        .chunks_exact(4)
        .zip(background.chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    assert!(drawn >= 16, "{drawn} pixels");
    let layer = renderer.prepare(&scene).unwrap();
    assert_eq!(layered(&renderer, &[&layer], &scene), pixels);
}
