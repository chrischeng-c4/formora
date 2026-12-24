//! A face whose flat cross product is zero stays when its corner normals are valid.
use formora::geometry::{self, GeometryCache, Vertex};
use formora::mesh::{MeshAsset, Triangle};
use formora::scene::{Entity, EntityKind, Geometry, Scene, Transform};
use serde_json::json;
use std::collections::BTreeMap;

const TINY: f64 = 1.0 / (1_u64 << 60) as f64;
const COLORS: [[f64; 4]; 3] = [[1., 0., 0., 1.], [0., 1., 0., 1.], [0., 0., 1., 1.]];

fn scene() -> Scene {
    let mut scene = Scene::default();
    scene.mesh_assets.insert(
        "mesh".into(),
        MeshAsset {
            vertices: BTreeMap::from([
                ("a".into(), [1., 1., 0.]),
                ("b".into(), [0., 0., 0.]),
                ("c".into(), [TINY, 0., 0.]),
            ]),
            triangles: BTreeMap::from([(
                "face".into(),
                Triangle {
                    vertices: ["a", "b", "c"].map(str::to_owned),
                    uv_layers: BTreeMap::new(),
                    corner_normals: Some([[0., 0., 1.]; 3]),
                    corner_colors: Some(COLORS),
                    material_slot: None,
                },
            )]),
            material_slots: Vec::new(),
            ..Default::default()
        }
        .into(),
    );
    scene.entities.insert(
        "object".into(),
        Entity {
            name: "Object".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Mesh {
                geometry: Geometry::Asset { id: "mesh".into() },
                material: None,
            },
        },
    );
    scene
}

fn triangle(scene: &mut Scene) -> &mut Triangle {
    let asset = scene
        .mesh_assets
        .get_mut("mesh")
        .unwrap()
        .make_mut()
        .unwrap();
    asset.triangles.get_mut("face").unwrap()
}

fn check(scene: &Scene, cache: &mut GeometryCache) -> Vec<Vertex> {
    let direct = geometry::vertices(scene).unwrap();
    assert_eq!(
        bytemuck::cast_slice::<Vertex, u8>(&direct),
        bytemuck::cast_slice::<Vertex, u8>(&cache.vertices(scene).unwrap())
    );
    direct
}

#[test]
fn the_face_whose_edges_round_to_the_same_value_keeps_its_corners() {
    let scene = scene();
    // B - A and C - A both round to (-1, -1), but the exact area is not zero.
    assert_eq!(0.0 - 1.0, TINY - 1.0);
    let vertices = geometry::vertices(&scene).unwrap();
    assert_eq!(vertices.len(), 3);
    let positions = [[1., 1., 0.], [0., 0., 0.], [TINY as f32, 0., 0.]];
    for (i, vertex) in vertices.iter().enumerate() {
        assert_eq!(vertex.position, positions[i]);
        assert_eq!(vertex.normal, [0., 0., 1.]);
        assert_eq!(vertex.color, COLORS[i].map(|n| n as f32));
    }
}

#[test]
fn a_face_without_three_valid_normals_and_without_area_is_left_out() {
    let mut scene = scene();
    let asset = scene
        .mesh_assets
        .get_mut("mesh")
        .unwrap()
        .make_mut()
        .unwrap();
    asset.vertices.insert("c".into(), [0., 0., 0.]);
    assert_eq!(geometry::vertices(&scene).unwrap().len(), 3);
    triangle(&mut scene).corner_normals = None;
    assert!(geometry::vertices(&scene).unwrap().is_empty());
    triangle(&mut scene).corner_normals = Some([[0., 0., 1.], [0.; 3], [0., 0., 1.]]);
    assert!(geometry::vertices(&scene).unwrap().is_empty());
    triangle(&mut scene).corner_normals = Some([[0., 0., 1.]; 3]);
    // A zero scale has no normal transform, so nothing may be invented.
    scene.entities.get_mut("object").unwrap().transform.scale = [0.; 3];
    assert!(geometry::vertices(&scene).unwrap().is_empty());
}

#[test]
fn the_cache_agrees_through_changes_of_the_normals() {
    let mut scene = scene();
    let mut cache = GeometryCache::default();
    assert_eq!(check(&scene, &mut cache).len(), 3);
    triangle(&mut scene).corner_normals = Some([[0.; 3]; 3]);
    assert!(check(&scene, &mut cache).is_empty());
    triangle(&mut scene).corner_normals = Some([[0., 0., 1.]; 3]);
    assert_eq!(check(&scene, &mut cache).len(), 3);
}

#[test]
fn a_face_with_area_still_falls_back_to_the_flat_normal() {
    let mut scene = scene();
    let asset = scene
        .mesh_assets
        .get_mut("mesh")
        .unwrap()
        .make_mut()
        .unwrap();
    asset.vertices.insert("a".into(), [1., 0., 0.]);
    asset.vertices.insert("b".into(), [0., 1., 0.]);
    asset.vertices.insert("c".into(), [0., 0., 0.]);
    triangle(&mut scene).corner_normals = None;
    let vertices = geometry::vertices(&scene).unwrap();
    assert_eq!(vertices.len(), 3);
    assert!(vertices.iter().all(|v| v.normal == [0., 0., 1.]));
}

#[test]
fn a_camera_can_show_the_area_of_the_retained_face() {
    let mut scene = scene();
    scene.entities.insert(
        "rig".into(),
        Entity {
            name: "Rig".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Empty,
        },
    );
    scene.entities.insert(
        "camera".into(),
        Entity {
            name: "Camera".into(),
            parent: Some("rig".into()),
            transform: Transform {
                translation: [0., 0., 6.],
                ..Default::default()
            },
            content: EntityKind::Camera {
                vertical_fov_degrees: 50.,
                near: 0.1,
                far: 100.,
            },
        },
    );
    scene.active_camera = Some("camera".into());
    // The view maps (x - y) * 2^60 to the horizontal axis and y / 2 to the vertical one.
    scene.object_context = Some(json!({"states": {"camera": {"parent_inverse": [
        [TINY, 2., 0., 0.], [0., 2., 0., 0.], [0., 0., 1., 0.], [0., 0., 0., 1.]
    ]}}}));
    let camera = geometry::camera(&scene, 320, 240).unwrap();
    let points: Vec<_> = geometry::vertices(&scene)
        .unwrap()
        .iter()
        .map(|v| {
            let clip =
                camera.view_projection.as_mat4() * glam::Vec3::from_array(v.position).extend(1.);
            clip.truncate() / clip.w
        })
        .collect();
    assert_eq!(points.len(), 3);
    assert!(
        points
            .iter()
            .all(|p| p.x.abs() <= 1. && p.y.abs() <= 1. && (0. ..=1.).contains(&p.z))
    );
    assert!((points[1] - points[0]).cross(points[2] - points[0]).z.abs() > 0.01);
}
