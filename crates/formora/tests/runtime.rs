use formora::mesh::{MeshAsset, Triangle};
use formora::runtime::PreparedScene;
use formora::scene::*;
use std::collections::BTreeMap;

fn mesh(geometry: Geometry, translation: [f64; 3]) -> Entity {
    Entity {
        name: "mesh".into(),
        parent: None,
        transform: Transform {
            translation,
            ..Transform::default()
        },
        content: EntityKind::Mesh {
            geometry,
            material: None,
        },
    }
}

#[test]
fn prepared_scene_shares_assets_and_resolves_blockers() {
    let mut scene = Scene::default();
    scene.materials.insert(
        "wood".into(),
        Material {
            base_color: [0.2, 0.3, 0.4, 1.0],
            roughness: 0.8,
            metallic: 0.1,
        },
    );
    scene.mesh_assets.insert(
        "panel".into(),
        MeshAsset {
            vertices: BTreeMap::from([
                ("a".into(), [-1., -1., 0.]),
                ("b".into(), [1., -1., 0.]),
                ("c".into(), [0., 1., 0.]),
                ("d".into(), [0., 0., 0.]),
            ]),
            triangles: BTreeMap::from([
                (
                    "triangle".into(),
                    Triangle {
                        vertices: ["a".into(), "b".into(), "c".into()],
                        uv_layers: BTreeMap::from([("uv".into(), [[0., 0.], [1., 0.], [0.5, 1.]])]),
                        corner_normals: Some([[0., 0., 1.]; 3]),
                        corner_colors: None,
                        material_slot: Some(0),
                    },
                ),
                (
                    "degenerate".into(),
                    Triangle {
                        vertices: ["a".into(), "b".into(), "d".into()],
                        uv_layers: BTreeMap::new(),
                        corner_normals: None,
                        corner_colors: None,
                        material_slot: None,
                    },
                ),
            ]),
            material_slots: vec![Some("wood".into())],
            ..MeshAsset::default()
        }
        .into(),
    );
    scene
        .mesh_assets
        .get_mut("panel")
        .unwrap()
        .make_mut()
        .unwrap()
        .vertices
        .insert("d".into(), [0., -1., 0.]);
    scene.entities.insert(
        "upper".into(),
        mesh(Geometry::Asset { id: "panel".into() }, [0., 0., 2.]),
    );
    let mut lower = mesh(Geometry::Asset { id: "panel".into() }, [0., 0., 0.]);
    lower.parent = Some("parent".into());
    scene.entities.insert("lower".into(), lower);
    scene.entities.insert(
        "parent".into(),
        Entity {
            name: "parent".into(),
            parent: None,
            transform: Transform {
                translation: [0., 0., 1.],
                scale: [2., 1., 1.],
                ..Transform::default()
            },
            content: EntityKind::Empty,
        },
    );
    scene.entities.insert(
        "wall".into(),
        mesh(
            Geometry::Cube {
                size: [4., 4., 0.2],
            },
            [0., 0., 3.],
        ),
    );
    let prepared = PreparedScene::new(&scene).unwrap();
    assert_eq!(prepared.meshes()["lower"].triangles.len(), 1);
    let triangle = &prepared.meshes()["lower"].triangles[0];
    assert_eq!(triangle.positions[0], [-2., -1., 1.]);
    assert_eq!(triangle.normals[0], [0., 0., 1.]);
    assert_eq!(triangle.uvs.unwrap()[1], [1., 0.]);
    assert_eq!(triangle.material.id.as_deref(), Some("wood"));
    assert_eq!(triangle.material.roughness, 0.8);
    assert_eq!(triangle.material.base_color, [0.2, 0.3, 0.4, 1.0]);
    assert_eq!(triangle.material.metallic, 0.1);
    assert_eq!(triangle.uv_layers["uv"], triangle.uvs.unwrap());
    // The ray is inside the mesh bounds but outside its actual triangle.
    assert!(
        prepared
            .raycast([1.9, 0.9, 0.], [0., 0., 1.], 2.5)
            .unwrap()
            .is_none()
    );
    let hit = prepared
        .raycast([0., 0., 5.], [0., 0., -2.], 10.)
        .unwrap()
        .unwrap();
    assert_eq!(hit.entity, "wall");
    assert!((hit.distance - 1.9).abs() < 1e-10);
    assert_eq!(
        prepared
            .segment_hit([0., 0., 0.], [0., 0., 2.])
            .unwrap()
            .unwrap()
            .entity,
        "lower"
    );
    assert!(
        prepared
            .raycast([0., 0., 0.], [0., 0., 1.], 0.5)
            .unwrap()
            .is_none()
    );
    assert!(prepared.raycast([0., 0., 0.], [0., 0., 0.], 2.).is_err());
    assert!(
        prepared
            .raycast([0., 0., 0.], [0., 0., 1.], f64::NAN)
            .is_err()
    );
    scene
        .entities
        .get_mut("upper")
        .unwrap()
        .transform
        .translation[0] = 5.;
    let edited = PreparedScene::new(&scene).unwrap();
    assert_eq!(
        edited
            .raycast([5., 0., 3.], [0., 0., -1.], 2.)
            .unwrap()
            .unwrap()
            .entity,
        "upper"
    );
    assert!(
        prepared
            .raycast([5., 0., 3.], [0., 0., -1.], 2.)
            .unwrap()
            .is_none()
    );
    scene
        .mesh_assets
        .get_mut("panel")
        .unwrap()
        .make_mut()
        .unwrap()
        .vertices
        .insert("c".into(), [0., -0.5, 0.]);
    let geometry_edited = PreparedScene::new(&scene).unwrap();
    assert!(
        geometry_edited
            .raycast([5., 0., 3.], [0., 0., -1.], 2.)
            .unwrap()
            .is_none()
    );
    assert!(
        geometry_edited
            .raycast([0., 0., 0.], [0., 0., 1.], 1.5)
            .unwrap()
            .is_none()
    );
    scene.entities.get_mut("lower").unwrap().parent = Some("missing".into());
    assert!(PreparedScene::new(&scene).is_err());
}

#[test]
fn runtime_reads_during_an_edit_session_and_reload_tracks_changes() {
    let dir = std::env::temp_dir().join(format!("formora-runtime-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("scene.json");
    let mut scene = Scene::default();
    scene.entities.insert(
        "floor".into(),
        mesh(Geometry::Plane { size: [2., 2.] }, [0., 0., 0.]),
    );
    let mut writer = formora::session::Session::create(&path, scene).unwrap();
    let before = std::fs::read(&path).unwrap();
    let original = PreparedScene::load(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(formora::session::Session::open(&path).is_err());
    assert_eq!(original.meshes()["floor"].triangles.len(), 2);
    assert_eq!(
        original
            .segment_hit([0., 0., 1.], [0., 0., 0.])
            .unwrap()
            .unwrap()
            .distance,
        1.
    );
    writer
        .apply(formora::session::ApplyRequest {
            expected_revision: 0,
            commands: vec![Command::SetTransform {
                id: "floor".into(),
                transform: Transform {
                    translation: [2., 0., 0.],
                    ..Transform::default()
                },
            }],
        })
        .unwrap();
    let edited = PreparedScene::load(&path).unwrap();
    assert!(
        edited
            .segment_hit([0., 0., 1.], [0., 0., 0.])
            .unwrap()
            .is_none()
    );
    assert_eq!(
        edited
            .segment_hit([2., 0., 1.], [2., 0., 0.])
            .unwrap()
            .unwrap()
            .entity,
        "floor"
    );
    assert!(edited.segment_hit([2., 0., 1.], [2., 0., 1.]).is_err());
    assert!(
        edited
            .segment_hit([2., 0., 1.], [f64::INFINITY, 0., 1.])
            .is_err()
    );
    drop(writer);
    std::fs::write(&path, b"invalid json").unwrap();
    assert!(PreparedScene::load(&path).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn oblique_segment_includes_endpoint_and_excludes_beyond_range() {
    let mut scene = Scene::default();
    scene.entities.insert(
        "floor".into(),
        mesh(Geometry::Plane { size: [2., 2.] }, [0., 0., 0.]),
    );
    let runtime = PreparedScene::new(&scene).unwrap();
    let end = [0., 0., 0.];
    let start = [3., 0., 1.];
    let hit = runtime.segment_hit(start, end).unwrap().unwrap();
    assert_eq!(hit.position, end);
    assert!((hit.distance - 10_f64.sqrt()).abs() < 1e-14);
    let reverse = runtime.segment_hit(end, start).unwrap().unwrap();
    assert_eq!(reverse.position, end);
    assert_eq!(reverse.distance, 0.);
    assert!(
        runtime
            .segment_hit(start, [0., 0., 1e-14])
            .unwrap()
            .is_none()
    );
    assert!(runtime.segment_hit(start, start).is_err());
    assert!(runtime.segment_hit(start, [0., f64::NAN, 0.]).is_err());
    assert!(
        runtime
            .raycast([0., 0., 1.], [0., 0., -1.], 1. - f64::EPSILON)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        runtime
            .raycast([0., 0., 1.], [0., 0., -1.], 1.)
            .unwrap()
            .unwrap()
            .position,
        end
    );
}
