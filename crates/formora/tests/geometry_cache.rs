//! The cache returns the bytes and errors of the uncached path, keyed by content.
use formora::geometry::{self, GeometryCache, Vertex};
use formora::mesh::{MeshAsset, Triangle};
use formora::scene::{
    Annotation, Entity, EntityKind, Geometry, Material, Scene, Transform, room_demo,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn face(vertices: [&str; 3]) -> Triangle {
    Triangle {
        vertices: vertices.map(str::to_owned),
        uv_layers: BTreeMap::from([("uv".into(), [[0., 0.], [1., 0.], [0., 1.]])]),
        corner_normals: None,
        corner_colors: None,
        material_slot: Some(0),
    }
}

/// A strip of `faces` separate triangles.
fn strip(faces: usize) -> MeshAsset {
    let mut asset = MeshAsset {
        material_slots: vec![Some("paint".into())],
        ..Default::default()
    };
    for i in 0..faces {
        let x = i as f64;
        let ids = [format!("a{i}"), format!("b{i}"), format!("c{i}")];
        for (id, p) in ids.iter().zip([[x, 0., 0.], [x + 1., 0., 0.], [x, 1., 0.]]) {
            asset.vertices.insert(id.clone(), p);
        }
        asset
            .triangles
            .insert(format!("t{i}"), face([&ids[0], &ids[1], &ids[2]]));
    }
    asset
}

fn instance(parent: Option<&str>, asset: &str, x: f64) -> Entity {
    Entity {
        name: "Instance".into(),
        parent: parent.map(str::to_owned),
        transform: Transform {
            translation: [x, 0., 0.],
            ..Default::default()
        },
        content: EntityKind::Mesh {
            geometry: Geometry::Asset { id: asset.into() },
            material: None,
        },
    }
}

fn scene() -> Scene {
    let mut scene = Scene::default();
    scene.materials.insert(
        "paint".into(),
        Material {
            base_color: [0.7, 0.2, 0.0, 1.0],
            roughness: 0.6,
            metallic: 0.0,
        },
    );
    scene.mesh_assets.insert("shape".into(), strip(2).into());
    scene.mesh_assets.insert("unused".into(), strip(1).into());
    scene.entities.insert(
        "parent".into(),
        Entity {
            name: "Parent".into(),
            parent: None,
            transform: Transform {
                translation: [3., 4., 5.],
                ..Default::default()
            },
            content: EntityKind::Empty,
        },
    );
    scene
        .entities
        .insert("child".into(), instance(Some("parent"), "shape", 1.));
    scene
        .entities
        .insert("other".into(), instance(None, "shape", -4.));
    scene
}

fn bytes(vertices: &[Vertex]) -> &[u8] {
    bytemuck::cast_slice(vertices)
}

/// The cache must equal the uncached path, in the result or in the error.
fn check(scene: &Scene, cache: &mut GeometryCache) -> Option<Arc<Vec<Vertex>>> {
    let before = scene.clone();
    let cached = cache.vertices(scene);
    // NaN is not equal to itself, so compare the text.
    assert_eq!(format!("{before:?}"), format!("{scene:?}"));
    match geometry::vertices(scene) {
        Ok(direct) => {
            let cached = cached.unwrap();
            assert_eq!(bytes(&direct), bytes(&cached));
            Some(cached)
        }
        Err(error) => {
            assert_eq!(cached.map(|v| v.len()), Err(error));
            None
        }
    }
}

fn shape(scene: &mut Scene) -> &mut MeshAsset {
    scene
        .mesh_assets
        .get_mut("shape")
        .unwrap()
        .make_mut()
        .unwrap()
}

#[test]
fn equal_content_is_reused_whatever_the_revision_camera_or_lights() {
    let mut scene = scene();
    let mut cache = GeometryCache::default();
    let first = check(&scene, &mut cache).unwrap();
    assert_eq!(first.len(), 12);
    scene.revision = 7;
    scene.entities.insert(
        "lamp".into(),
        Entity {
            name: "Lamp".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Light {
                color: [1.; 3],
                intensity: 10.,
            },
        },
    );
    assert!(Arc::ptr_eq(&first, &check(&scene, &mut cache).unwrap()));
    let rebuilt = check(&scene.clone(), &mut cache).unwrap();
    assert!(Arc::ptr_eq(&first, &rebuilt));
}

#[test]
fn changes_at_the_same_revision_are_seen() {
    let mut scene = scene();
    let mut cache = GeometryCache::default();
    let mut last = check(&scene, &mut cache).unwrap();
    let changes: [fn(&mut Scene); 10] = [
        |s| shape(s).vertices.get_mut("a0").unwrap()[2] = 2.5,
        |s| s.materials.get_mut("paint").unwrap().base_color = [0., 0.2, 0.7, 1.],
        |s| shape(s).triangles.get_mut("t0").unwrap().corner_normals = Some([[0., 1., 0.]; 3]),
        |s| shape(s).triangles.get_mut("t1").unwrap().corner_colors = Some([[0., 1., 0., 1.]; 3]),
        |s| s.entities.get_mut("parent").unwrap().transform.translation[0] = 9.,
        |s| s.entities.get_mut("child").unwrap().parent = None,
        |s| s.entities.get_mut("other").unwrap().transform.scale = [-2., 1., 1.],
        |s| {
            s.annotations.push(Annotation {
                entity: None,
                position: [1.; 3],
                text: "mark".into(),
            })
        },
        |s| {
            s.entities.remove("other");
        },
        |s| {
            let mut again = instance(None, "unused", 2.);
            again.name = "Reused ID".into();
            s.entities.insert("other".into(), again);
        },
    ];
    for change in changes {
        change(&mut scene);
        let next = check(&scene, &mut cache).unwrap();
        assert_ne!(bytes(&last), bytes(&next));
        last = next;
    }
    assert_eq!(scene.revision, 0);
}

#[test]
fn signed_zero_and_an_old_result_are_kept_apart() {
    let mut scene = scene();
    let mut cache = GeometryCache::default();
    let first = check(&scene, &mut cache).unwrap();
    let saved = bytes(&first).to_vec();
    shape(&mut scene).vertices.get_mut("a0").unwrap()[0] = -0.0;
    check(&scene, &mut cache).unwrap();
    scene.materials.get_mut("paint").unwrap().base_color[2] = -0.0;
    check(&scene, &mut cache).unwrap();
    assert_eq!(bytes(&first), saved);
}

#[test]
fn invalid_input_gives_the_error_of_validate_and_leaves_the_cache_usable() {
    let good = scene();
    let breaks: [fn(&mut Scene); 8] = [
        |s| shape(s).vertices.get_mut("a0").unwrap()[0] = f64::NAN,
        |s| {
            s.mesh_assets
                .get_mut("unused")
                .unwrap()
                .make_mut()
                .unwrap()
                .vertices
                .get_mut("a0")
                .unwrap()[0] = f64::INFINITY
        },
        |s| {
            shape(s)
                .triangles
                .get_mut("t0")
                .unwrap()
                .uv_layers
                .get_mut("uv")
                .unwrap()[0][0] = f64::NAN
        },
        |s| shape(s).triangles.get_mut("t0").unwrap().corner_normals = Some([[2.; 3]; 3]),
        |s| {
            s.materials.remove("paint");
        },
        |s| {
            s.mesh_assets.remove("shape");
        },
        |s| s.entities.get_mut("child").unwrap().parent = Some("child".into()),
        |s| s.entities.get_mut("parent").unwrap().transform.translation[2] = f64::MAX / 8.,
    ];
    let mut cache = GeometryCache::default();
    let first = check(&good, &mut cache).unwrap();
    for change in breaks {
        let mut bad = good.clone();
        change(&mut bad);
        assert!(check(&bad, &mut cache).is_none());
        assert!(Arc::ptr_eq(&first, &check(&good, &mut cache).unwrap()));
    }
}

#[test]
fn recipes_and_weights_are_validated_on_every_call() {
    let mut scene = scene();
    shape(&mut scene).recipe = Some(
        serde_json::from_value(serde_json::json!({
            "primitive": {"kind": "cube"}, "max_components": 8, "edited": false
        }))
        .unwrap(),
    );
    let mut cache = GeometryCache::default();
    check(&scene, &mut cache).unwrap();
    shape(&mut scene).recipe.as_mut().unwrap().primitive = serde_json::json!({});
    assert!(check(&scene, &mut cache).is_none());
    shape(&mut scene).recipe = None;
    shape(&mut scene).vertex_groups = vec!["group".into()];
    shape(&mut scene).vertex_weights =
        Some(serde_json::from_value(serde_json::json!({"a0": {"group": 1.0}})).unwrap());
    check(&scene, &mut cache).unwrap();
    shape(&mut scene)
        .vertex_weights
        .as_mut()
        .unwrap()
        .0
        .get_mut("a0")
        .unwrap()
        .0
        .insert("group".into(), 2.0);
    assert!(check(&scene, &mut cache).is_none());
}

#[test]
fn a_cloned_cache_is_an_independent_branch() {
    let base = scene();
    let mut cache = GeometryCache::default();
    let first = check(&base, &mut cache).unwrap();
    let mut branch = cache.clone();
    let mut moved = base.clone();
    moved
        .entities
        .get_mut("other")
        .unwrap()
        .transform
        .translation[0] = 20.;
    check(&moved, &mut branch).unwrap();
    assert!(Arc::ptr_eq(&first, &check(&base, &mut cache).unwrap()));
}

#[test]
fn the_cache_covers_built_in_shapes_and_an_empty_scene() {
    let mut cache = GeometryCache::default();
    check(&room_demo().unwrap(), &mut cache).unwrap();
    assert!(check(&Scene::default(), &mut cache).unwrap().is_empty());
}

fn median(mut run: impl FnMut()) -> Duration {
    let mut times: Vec<_> = (0..5)
        .map(|_| {
            let start = Instant::now();
            run();
            start.elapsed()
        })
        .collect();
    times.sort();
    times[2]
}

#[test]
fn a_warm_cache_is_much_faster_than_the_uncached_path() {
    let mut scene = scene();
    scene.mesh_assets.insert("shape".into(), strip(200).into());
    for i in 0..100 {
        scene
            .entities
            .insert(format!("i{i}"), instance(None, "shape", i as f64));
    }
    let mut cache = GeometryCache::default();
    check(&scene, &mut cache).unwrap();
    let direct = median(|| {
        std::hint::black_box(geometry::vertices(&scene).unwrap());
    });
    let warm = median(|| {
        std::hint::black_box(cache.vertices(&scene).unwrap());
    });
    assert!(warm * 3 < direct, "warm {warm:?}, direct {direct:?}");
}
