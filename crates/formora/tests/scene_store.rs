//! Atomic updates, stamps, and the same results as the raw scene.
use formora::geometry::{self, GeometryCache, Vertex};
use formora::mesh::{MeshAsset, Triangle};
use formora::scene::{
    Annotation, Collection, Entity, EntityKind, Geometry, Material, Scene, SceneError, Transform,
};
use formora::scene_store::{SceneStore, SceneUpdate, ValueStamp};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
        asset.triangles.insert(
            format!("t{i}"),
            Triangle {
                vertices: ids,
                uv_layers: BTreeMap::new(),
                corner_normals: Some([[0., 0., 1.]; 3]),
                corner_colors: None,
                material_slot: Some(0),
            },
        );
    }
    asset
}

fn instance(asset: &str) -> Entity {
    Entity {
        name: "Object".into(),
        parent: None,
        transform: Transform::default(),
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
            base_color: [1.; 4],
            roughness: 0.5,
            metallic: 0.,
        },
    );
    scene.mesh_assets.insert("mesh".into(), strip(1).into());
    scene.entities.insert("object".into(), instance("mesh"));
    scene
}

fn moved(x: f64) -> SceneUpdate {
    SceneUpdate {
        transforms: BTreeMap::from([(
            "object".into(),
            Transform {
                translation: [x, 2., 3.],
                ..Default::default()
            },
        )]),
        ..Default::default()
    }
}

fn text(store: &SceneStore) -> String {
    format!("{:?}", store.scene())
}

/// Where a mesh value lives. A copy of the mesh would move it.
fn address(store: &SceneStore) -> *const [f64; 3] {
    &store.scene().mesh_assets["mesh"].get().unwrap().vertices["a0"]
}

type Stamps = (
    ValueStamp,
    ValueStamp,
    Option<ValueStamp>,
    Option<ValueStamp>,
    Option<ValueStamp>,
);

fn stamps(store: &SceneStore) -> Stamps {
    (
        store.stamp(),
        store.settings_stamp(),
        store.entity_stamp("object"),
        store.mesh_stamp("mesh"),
        store.material_stamp("paint"),
    )
}

#[test]
fn new_and_replace_all_validate_and_a_failed_replace_keeps_everything() {
    let mut bad = scene();
    bad.materials.clear();
    let expected = bad.validate().unwrap_err();
    assert_eq!(SceneStore::new(bad.clone()).err(), Some(expected.clone()));
    let mut store = SceneStore::new(scene()).unwrap();
    let before = stamps(&store);
    assert_eq!(store.replace_all(bad), Err(expected));
    assert_eq!(stamps(&store), before);
    assert_eq!(store.scene(), &scene());
    store.replace_all(scene()).unwrap();
    assert_ne!(stamps(&store), before);
    assert!(store.entity_stamp("missing").is_none());
    assert!(store.mesh_stamp("missing").is_none());
    assert!(store.material_stamp("missing").is_none());
    // Equal content in two stores is still not the same value.
    let other = SceneStore::new(scene()).unwrap();
    assert_ne!(other.mesh_stamp("mesh"), store.mesh_stamp("mesh"));
}

#[test]
fn a_transform_update_changes_only_the_stamps_of_what_it_submits() {
    let mut store = SceneStore::new(scene()).unwrap();
    let (mesh, material, entity, settings, all) = (
        store.mesh_stamp("mesh"),
        store.material_stamp("paint"),
        store.entity_stamp("object"),
        store.settings_stamp(),
        store.stamp(),
    );
    let at = address(&store);
    assert_eq!(store.apply(SceneUpdate::default()), Ok(false));
    assert_eq!(store.stamp(), all);
    assert_eq!(store.apply(moved(-0.0)), Ok(true));
    assert_eq!(address(&store), at);
    assert_eq!(store.mesh_stamp("mesh"), mesh);
    assert_eq!(store.material_stamp("paint"), material);
    assert_eq!(store.settings_stamp(), settings);
    assert_ne!(store.entity_stamp("object"), entity);
    assert_ne!(store.stamp(), all);
    assert_eq!(store.scene().revision, 0);
    let x = store.scene().entities["object"].transform.translation[0];
    assert_eq!(x.to_bits(), (-0.0_f64).to_bits());
    // An equal value that is submitted again is a new value.
    let entity = store.entity_stamp("object");
    store.apply(moved(-0.0)).unwrap();
    assert_ne!(store.entity_stamp("object"), entity);
}

#[test]
fn settings_entities_meshes_and_materials_can_all_change() {
    let mut store = SceneStore::new(scene()).unwrap();
    let settings = store.settings_stamp();
    let note = Annotation {
        entity: Some("second".into()),
        position: [1.; 3],
        text: "mark".into(),
    };
    let mut camera = instance("mesh");
    camera.content = EntityKind::Camera {
        vertical_fov_degrees: 50.,
        near: 0.1,
        far: 10.,
    };
    store
        .apply(SceneUpdate {
            entities: BTreeMap::from([
                ("camera".into(), Some(camera)),
                ("second".into(), Some(instance("more"))),
            ]),
            transforms: moved(1.)
                .transforms
                .into_values()
                .map(|t| ("second".to_owned(), t))
                .collect(),
            mesh_assets: BTreeMap::from([("more".into(), Some(strip(2).into()))]),
            materials: BTreeMap::from([(
                "glass".into(),
                Some(store.scene().materials["paint"].clone()),
            )]),
            revision: Some(4),
            time_seconds: Some(2.),
            doors: Some(BTreeMap::new()),
            active_camera: Some(Some("camera".into())),
            annotations: Some(vec![note.clone()]),
            authoring_context: Some(Some(json!({"tool": "move"}))),
            object_context: Some(Some(json!({"states": {}}))),
        })
        .unwrap();
    let scene = store.scene();
    scene.validate().unwrap();
    assert_eq!(scene.entities["second"].transform.translation, [1., 2., 3.]);
    assert_eq!(scene.revision, 4);
    assert_eq!(scene.time_seconds, 2.);
    assert_eq!(scene.active_camera.as_deref(), Some("camera"));
    assert_eq!(scene.annotations, [note]);
    assert_eq!(scene.authoring_context, Some(json!({"tool": "move"})));
    assert_ne!(store.settings_stamp(), settings);
    assert!(store.material_stamp("glass").is_some());
    store
        .apply(SceneUpdate {
            entities: BTreeMap::from([("second".into(), None)]),
            mesh_assets: BTreeMap::from([("more".into(), None)]),
            materials: BTreeMap::from([("glass".into(), None)]),
            annotations: Some(Vec::new()),
            authoring_context: Some(None),
            ..Default::default()
        })
        .unwrap();
    assert!(store.entity_stamp("second").is_none());
    assert!(store.mesh_stamp("more").is_none());
    assert!(store.material_stamp("glass").is_none());
    assert!(store.scene().authoring_context.is_none());
}

#[test]
fn a_rejected_update_restores_values_and_stamps_without_copying_meshes() {
    let mut store = SceneStore::new(scene()).unwrap();
    let before = (text(&store), stamps(&store), address(&store));
    let mut broken = strip(1);
    broken.vertices.get_mut("a0").unwrap()[0] = f64::NAN;
    let mut candidate = store.scene().clone();
    candidate
        .mesh_assets
        .insert("unused".into(), broken.clone().into());
    let unused_alone = candidate.validate().unwrap_err();
    let mut update = moved(5.);
    update
        .mesh_assets
        .insert("unused".into(), Some(broken.into()));
    update.materials.insert("paint".into(), None);
    update.revision = Some(9);
    update.annotations = Some(vec![Annotation {
        entity: None,
        position: [0.; 3],
        text: "x".into(),
    }]);
    // Scene::validate reports the missing material of "mesh" before the broken "unused".
    candidate.materials.remove("paint");
    let expected = candidate.validate().unwrap_err();
    assert_ne!(expected, unused_alone);
    assert_eq!(store.apply(update), Err(expected));
    assert_eq!((text(&store), stamps(&store), address(&store)), before);
}

#[test]
fn every_scene_rule_still_applies_to_updates() {
    let cases: [fn(&mut Scene, &mut SceneUpdate); 5] = [
        |s, u| {
            s.time_seconds = -1.;
            u.time_seconds = Some(-1.);
        },
        |s, u| {
            s.active_camera = Some("object".into());
            u.active_camera = Some(Some("object".into()));
        },
        |s, u| {
            s.mesh_assets.remove("mesh");
            u.mesh_assets.insert("mesh".into(), None);
        },
        |s, u| {
            s.entities.get_mut("object").unwrap().parent = Some("object".into());
            u.entities
                .insert("object".into(), Some(s.entities["object"].clone()));
        },
        |s, u| {
            let asset = s.mesh_assets.get_mut("mesh").unwrap().make_mut().unwrap();
            asset.recipe = Some(
                serde_json::from_value(
                    json!({"primitive": {}, "max_components": 8, "edited": false}),
                )
                .unwrap(),
            );
            u.mesh_assets
                .insert("mesh".into(), Some(asset.clone().into()));
        },
    ];
    for case in cases {
        let mut store = SceneStore::new(scene()).unwrap();
        let mut candidate = scene();
        let mut update = SceneUpdate::default();
        case(&mut candidate, &mut update);
        let expected = candidate.validate().unwrap_err();
        assert_eq!(store.apply(update), Err(expected));
        assert_eq!(store.scene(), &scene());
    }
}

#[test]
fn unknown_ids_are_errors_that_name_them() {
    let mut store = SceneStore::new(scene()).unwrap();
    let before = stamps(&store);
    let mut both = moved(1.);
    both.entities.insert("object".into(), None);
    for update in [
        SceneUpdate {
            entities: BTreeMap::from([("ghost".into(), None)]),
            ..Default::default()
        },
        SceneUpdate {
            mesh_assets: BTreeMap::from([("ghost".into(), None)]),
            ..Default::default()
        },
        SceneUpdate {
            materials: BTreeMap::from([("ghost".into(), None)]),
            ..Default::default()
        },
        SceneUpdate {
            transforms: BTreeMap::from([("ghost".into(), Transform::default())]),
            ..Default::default()
        },
    ] {
        let SceneError(message) = store.apply(update).unwrap_err();
        assert!(message.contains("ghost"), "{message}");
    }
    let SceneError(message) = store.apply(both).unwrap_err();
    assert!(message.contains("object"), "{message}");
    assert_eq!(stamps(&store), before);
    assert_eq!(store.scene(), &scene());
}

#[test]
fn removing_an_entity_removes_its_saved_placement_state() {
    let mut start = scene();
    start.object_context = Some(json!({"states": {"object": {"parent_inverse": null}}}));
    let mut store = SceneStore::new(start).unwrap();
    store
        .apply(SceneUpdate {
            entities: BTreeMap::from([("object".into(), None)]),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(store.scene().object_context, Some(json!({"states": {}})));
}

#[test]
fn dropping_a_saved_placement_changes_the_settings_and_a_failure_restores_it() {
    let mut start = scene();
    start.object_context = Some(json!({"states": {"object": {"parent_inverse": null}}}));
    let mut store = SceneStore::new(start.clone()).unwrap();
    let before = stamps(&store);
    let removal = SceneUpdate {
        entities: BTreeMap::from([("object".into(), None)]),
        time_seconds: Some(-1.),
        ..Default::default()
    };
    assert!(store.apply(removal).is_err());
    assert_eq!(store.scene(), &start);
    assert_eq!(stamps(&store), before);
    store
        .apply(SceneUpdate {
            entities: BTreeMap::from([("object".into(), None)]),
            ..Default::default()
        })
        .unwrap();
    assert_ne!(store.settings_stamp(), before.1);
}

#[test]
fn removing_an_entity_leaves_its_collections_and_a_failure_restores_them() {
    let mut start = scene();
    start.collections.insert(
        "set".into(),
        Collection {
            entities: BTreeSet::from(["object".into()]),
            visible: true,
        },
    );
    let mut store = SceneStore::new(start.clone()).unwrap();
    let before = stamps(&store);
    let failing = SceneUpdate {
        entities: BTreeMap::from([("object".into(), None)]),
        time_seconds: Some(-1.),
        ..Default::default()
    };
    assert!(store.apply(failing).is_err());
    assert_eq!(store.scene(), &start);
    assert_eq!(stamps(&store), before);
    store
        .apply(SceneUpdate {
            entities: BTreeMap::from([("object".into(), None)]),
            ..Default::default()
        })
        .unwrap();
    assert!(store.scene().collections["set"].entities.is_empty());
    assert_ne!(store.settings_stamp(), before.1);
}

#[test]
fn a_transform_applies_to_an_entity_of_the_same_update() {
    let mut store = SceneStore::new(scene()).unwrap();
    let mut update = moved(7.);
    let mut entity = instance("mesh");
    entity.name = "Replaced".into();
    update.entities.insert("object".into(), Some(entity));
    store.apply(update).unwrap();
    let object = &store.scene().entities["object"];
    assert_eq!(object.name, "Replaced");
    assert_eq!(object.transform.translation, [7., 2., 3.]);
}

fn bytes(vertices: &[Vertex]) -> &[u8] {
    bytemuck::cast_slice(vertices)
}

fn check(store: &SceneStore, cache: &mut GeometryCache) -> Arc<Vec<Vertex>> {
    let vertices = cache.vertices_store(store).unwrap();
    assert_eq!(
        bytes(&vertices),
        bytes(&geometry::vertices(store.scene()).unwrap())
    );
    let raw = geometry::world_transforms(store.scene()).unwrap();
    let owned = geometry::world_transforms_store(store).unwrap();
    let bits = |m: &BTreeMap<String, glam::DMat4>| {
        m.iter()
            .map(|(id, m)| (id.clone(), m.to_cols_array().map(f64::to_bits)))
            .collect::<Vec<_>>()
    };
    assert_eq!(bits(&owned), bits(&raw));
    vertices
}

#[test]
fn store_vertices_and_transforms_equal_the_raw_results_after_each_change() {
    let mut store = SceneStore::new(scene()).unwrap();
    let mut cache = GeometryCache::default();
    let first = check(&store, &mut cache);
    assert!(Arc::ptr_eq(&first, &check(&store, &mut cache)));
    store.apply(moved(4.)).unwrap();
    check(&store, &mut cache);
    store
        .apply(SceneUpdate {
            mesh_assets: BTreeMap::from([("mesh".into(), Some(strip(3).into()))]),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(check(&store, &mut cache).len(), 9);
    // Mixing raw and store calls on one cache must not reuse old data.
    let mut raw = store.scene().clone();
    raw.mesh_assets.insert("mesh".into(), strip(2).into());
    assert_eq!(cache.vertices(&raw).unwrap().len(), 6);
    assert_eq!(check(&store, &mut cache).len(), 9);
    let other = SceneStore::new(scene()).unwrap();
    assert_eq!(check(&other, &mut cache).len(), 3);
}

#[test]
fn a_value_beyond_f32_keeps_the_old_vertices_and_can_be_repaired() {
    let mut store = SceneStore::new(scene()).unwrap();
    let mut cache = GeometryCache::default();
    let first = check(&store, &mut cache);
    let saved = bytes(&first).to_vec();
    store.apply(moved(f64::MAX / 8.)).unwrap();
    assert_eq!(
        cache.vertices_store(&store).map(|v| v.len()),
        geometry::vertices(store.scene()).map(|v| v.len())
    );
    assert!(cache.vertices_store(&store).is_err());
    assert!(geometry::world_transforms_store(&store).is_ok());
    assert_eq!(bytes(&first), saved);
    store.apply(moved(1.)).unwrap();
    check(&store, &mut cache);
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
fn world_transforms_of_a_store_do_not_scan_the_meshes() {
    let mut big = scene();
    for i in 0..8 {
        big.mesh_assets.insert(format!("m{i}"), strip(500).into());
    }
    let store = SceneStore::new(big).unwrap();
    // A scene remembers which meshes it has checked. These are new each time.
    let mut unchecked: Vec<_> = (0..5).map(|_| store.scene().clone()).collect();
    for mesh in unchecked
        .iter_mut()
        .flat_map(|s| s.mesh_assets.values_mut())
    {
        mesh.make_mut().unwrap();
    }
    let raw = median(|| {
        let scene = unchecked.pop().unwrap();
        std::hint::black_box(geometry::world_transforms(&scene).unwrap());
    });
    let owned = median(|| {
        std::hint::black_box(geometry::world_transforms_store(&store).unwrap());
    });
    assert!(owned * 5 < raw, "owned {owned:?}, raw {raw:?}");
}
