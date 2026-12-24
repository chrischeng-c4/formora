//! Polygon assets in the scene: format, validation, commands, queries and runtime.
use formora::mesh::{DiagnosticCode, MeshAsset, Polygon, Tessellate};
use formora::runtime::PreparedScene;
use formora::scene::*;
use formora::session::{ApplyRequest, InspectRequest, Session, UndoRequest};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const SCENE: &str = include_str!("../../../tests/fixtures/polygon-scene.json");

fn asset() -> MeshAsset {
    serde_json::from_str(include_str!("../../../tests/fixtures/polygon-asset.json")).unwrap()
}
fn full() -> Value {
    serde_json::from_str(SCENE).unwrap()
}
fn instance(asset: &str) -> Entity {
    Entity {
        name: "Instance".into(),
        parent: None,
        transform: Transform::default(),
        content: EntityKind::Mesh {
            geometry: Geometry::Asset { id: asset.into() },
            material: None,
        },
    }
}
fn scene_with(asset: MeshAsset) -> Scene {
    let mut scene = Scene::default();
    scene.mesh_assets.insert("u".into(), asset.into());
    scene.entities.insert("surface".into(), instance("u"));
    scene
}
fn inspect(scene: &Scene, request: Value) -> Result<Value> {
    serde_json::from_value::<InspectRequest>(request)
        .unwrap()
        .inspect(scene)
}

#[test]
fn polygon_scenes_round_trip_without_losing_a_field() {
    for text in [
        SCENE,
        include_str!("../../../tests/fixtures/texture/uv_panel.scene.json"),
        include_str!("../../../tests/fixtures/texture/two_bone_limb.scene.json"),
        include_str!("../../../tests/fixtures/texture/palette/crate.scene.json"),
        include_str!("../../../tests/fixtures/texture/palette/survivor.scene.json"),
    ] {
        let raw: Value = serde_json::from_str(text).unwrap();
        let scene: Scene = serde_json::from_str(text).unwrap();
        scene.validate().unwrap();
        assert_eq!(serde_json::to_value(&scene).unwrap(), raw);
        for asset in scene.mesh_assets.values() {
            let asset = asset.get().unwrap();
            assert!(asset.tessellate().unwrap().diagnostics.is_empty());
        }
        PreparedScene::new(&scene).unwrap();
    }
}

#[test]
fn old_scenes_do_not_gain_fields() {
    let mut scene = room_demo().unwrap();
    scene.mesh_assets.insert(
        "shared".into(),
        serde_json::from_str(include_str!("../../../tests/fixtures/triangle-asset.json")).unwrap(),
    );
    let value = serde_json::to_value(&scene).unwrap();
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(
        keys(&value),
        [
            "active_camera",
            "annotations",
            "doors",
            "entities",
            "materials",
            "mesh_assets",
            "revision",
            "schema_version",
            "time_seconds"
        ]
    );
    let shared = &value["mesh_assets"]["shared"];
    assert_eq!(keys(shared), ["material_slots", "triangles", "vertices"]);
    assert_eq!(
        keys(&shared["triangles"]["lower"]),
        ["corner_normals", "material_slot", "uv_layers", "vertices"]
    );
    for entity in value["entities"].as_object().unwrap().values() {
        assert_eq!(
            keys(&entity["transform"]),
            ["rotation", "scale", "translation"]
        );
        assert!(entity["transform"]["rotation"].is_array());
    }
}

#[test]
fn every_broken_reference_is_named_in_the_error() {
    let shape = "/mesh_assets/shape";
    let cases: Vec<(&str, Value, &[&str])> = vec![
        ("/edges/ab", json!(["a", "ghost"]), &["edge ab", "ghost"]),
        ("/edges/ab", json!(["a", "a"]), &["edge ab", "a"]),
        ("/edges/loose", json!(["b", "a"]), &["edge loose", "ab"]),
        (
            "/polygons/quad/vertices/1",
            json!("ghost"),
            &["polygon quad", "ghost"],
        ),
        (
            "/polygons/quad/vertices/1",
            json!("b"),
            &["polygon quad", "b"],
        ),
        (
            "/polygons/quad/vertices/1",
            json!("h"),
            &["polygon quad", "edge", "h"],
        ),
        (
            "/polygons/quad/vertices",
            json!(["b", "f"]),
            &["polygon quad", "3"],
        ),
        (
            "/polygons/quad/material_slot",
            json!(2),
            &["polygon quad", "slot 2"],
        ),
        (
            "/polygons/quad/normal",
            json!([2.0, 0.0, 0.0]),
            &["polygon quad", "normal"],
        ),
        (
            "/polygons/notch/corner_normals",
            json!([[0.0, 0.0, 1.0]]),
            &["polygon notch", "corner_normals"],
        ),
        (
            "/polygons/notch/corner_normals/2",
            json!([0.0, 0.0, 9.0]),
            &["polygon notch", "corner_normals"],
        ),
        (
            "/polygons/quad/corner_colors",
            json!([[1.0, 0.0, 0.0, 1.0]]),
            &["polygon quad", "corner_colors"],
        ),
        (
            "/polygons/quad/uv_layers/base",
            json!([[0.0, 0.0]]),
            &["polygon quad", "base"],
        ),
        (
            "/polygons/quad/uv_layers",
            json!({"base": [[0.0,0.0],[0.0,0.0],[0.0,0.0],[0.0,0.0]]}),
            &["polygon quad", "light"],
        ),
        (
            "/triangles/tri/vertices/0",
            json!("ghost"),
            &["triangle tri", "ghost"],
        ),
        (
            "/triangles/tri/vertices/0",
            json!("h"),
            &["triangle tri", "h"],
        ),
        (
            "/triangles/tri/material_slot",
            json!(9),
            &["triangle tri", "slot 9"],
        ),
        (
            "/triangles/tri/corner_colors",
            json!([
                [1.0, 0.0, 0.0, 2.0],
                [1.0, 0.0, 0.0, 1.0],
                [1.0, 0.0, 0.0, 1.0]
            ]),
            &["triangle tri", "corner_colors"],
        ),
        (
            "/triangles/tri/uv_layers",
            json!({}),
            &["triangle tri", "uv_layout"],
        ),
        ("/uv_layout/active", json!("ghost"), &["uv_layout", "ghost"]),
        (
            "/uv_layout/layers",
            json!(["base", "base"]),
            &["uv_layout", "base"],
        ),
        ("/material_slots/1", json!("ghost"), &["slot 1", "ghost"]),
        (
            "/active_material_index",
            json!(5),
            &["active_material_index", "5"],
        ),
        (
            "/vertex_groups",
            json!(["body", "body"]),
            &["vertex group", "body"],
        ),
        (
            "/vertex_weights/a/ghost",
            json!(1.0),
            &["vertex a", "ghost"],
        ),
        ("/vertex_weights/a/tip", json!(1.5), &["vertex a", "tip"]),
        (
            "/vertex_weights/ghost",
            json!({"body": 1.0}),
            &["vertex_weights", "ghost"],
        ),
        ("/edge_seams", json!(["ghost"]), &["edge_seams", "ghost"]),
        (
            "/smooth_triangles",
            json!(["ghost"]),
            &["smooth_triangles", "ghost"],
        ),
        (
            "/integer_attributes/vertices/level",
            json!({"a": 1}),
            &["level", "vertex b"],
        ),
        (
            "/integer_attributes/polygons/part/ghost",
            json!(1),
            &["part", "ghost"],
        ),
        ("/editing/mode", json!([]), &["editing", "mode"]),
        (
            "/editing/selected/vertices",
            json!(["ghost"]),
            &["editing", "vertex ghost"],
        ),
        (
            "/editing/hidden/edges",
            json!(["ab"]),
            &["editing", "edge ab"],
        ),
        (
            "/editing/history",
            json!([{"domain":"edge","id":"ghost"}]),
            &["editing", "edge ghost"],
        ),
        (
            "/editing/active_face",
            json!({"kind":"polygon","id":"tri"}),
            &["editing", "polygon tri"],
        ),
        (
            "/recipe/primitive",
            json!({"size": 1.0}),
            &["recipe", "kind"],
        ),
        (
            "/diagnostics",
            json!(["two words"]),
            &["diagnostics", "two words"],
        ),
    ];
    for (path, value, expected) in cases {
        let mut raw = full();
        let (parent, key) = path.rsplit_once('/').unwrap();
        let target = raw.pointer_mut(&format!("{shape}{parent}")).unwrap();
        match target {
            Value::Array(items) => items[key.parse::<usize>().unwrap()] = value,
            target => target[key] = value,
        }
        let scene: Scene =
            serde_json::from_value(raw).unwrap_or_else(|e| panic!("{path} must parse: {e}"));
        let error = scene
            .validate()
            .expect_err(&format!("{path} must be rejected"))
            .0;
        for part in expected.iter().chain(&["mesh asset shape"]) {
            assert!(error.contains(part), "{path}: {part:?} is not in {error:?}");
        }
    }
}

#[test]
fn unknown_fields_and_repeated_ids_do_not_load() {
    for (path, key) in [
        ("", "surprise"),
        ("/mesh_assets/shape", "surprise"),
        ("/mesh_assets/shape/polygons/quad", "surprise"),
        ("/mesh_assets/shape/recipe", "surprise"),
        ("/entities/root/transform", "surprise"),
    ] {
        let mut raw = full();
        raw.pointer_mut(path).unwrap()[key] = json!(1);
        let error = serde_json::from_value::<Scene>(raw).unwrap_err();
        assert!(error.to_string().contains("surprise"), "{path}: {error}");
    }
    let text = serde_json::to_string(&full()).unwrap();
    for (from, to) in [
        ("\"quad\":{", "\"notch\":{"),
        ("\"loose\":[\"a\"", "\"ab\":[\"a\""),
        ("\"tip\":0.25", "\"body\":0.25"),
        ("\"edge_seams\":[\"bc\"", "\"edge_seams\":[\"bc\",\"bc\""),
        ("\"cursor_location\":", "\"view_rotation\":"),
        ("\"root\",\"arm\",\"model\"],", "\"root\"],\"order\":[],"),
    ] {
        assert!(text.contains(from), "{from}");
        let changed = text.replacen(from, to, 1);
        assert!(serde_json::from_str::<Scene>(&changed).is_err(), "{to}");
    }
}

/// Seams on triangle sides without a stored edge use generated names in saved scenes.
#[test]
fn generated_triangle_edge_names_are_kept() {
    let mut raw = full();
    let name = format!("edge_{}", "0f".repeat(32));
    raw["mesh_assets"]["shape"]["edge_seams"] = json!([name]);
    let scene: Scene = serde_json::from_value(raw.clone()).unwrap();
    scene.validate().unwrap();
    raw["mesh_assets"]["shape"]["triangles"] = json!({});
    raw["mesh_assets"]["shape"]["smooth_triangles"] = json!([]);
    raw["mesh_assets"]["shape"]["integer_attributes"] = Value::Null;
    raw["mesh_assets"]["shape"]["editing"] = Value::Null;
    let error = serde_json::from_value::<Scene>(raw)
        .unwrap()
        .validate()
        .unwrap_err();
    assert!(error.0.contains(&name), "{error}");
}

#[test]
fn an_agent_can_create_replace_move_undo_and_delete_polygon_assets() {
    let path = std::env::temp_dir().join(format!("formora-polygons-{}.json", std::process::id()));
    let mut session = Session::create(&path, Scene::default()).unwrap();
    let apply = |session: &mut Session, revision: u64, commands: Value| {
        let request: ApplyRequest =
            serde_json::from_value(json!({"expected_revision":revision,"commands":commands}))
                .unwrap();
        session.apply(request)
    };
    let original = serde_json::to_value(asset()).unwrap();
    apply(
        &mut session,
        0,
        json!([{"operation":"set_mesh_asset","id":"u","asset":original}]),
    )
    .unwrap();
    let mut replacement = original.clone();
    replacement["recipe"] =
        json!({"primitive":{"kind":"plane"},"max_components":100,"edited":false});
    apply(
        &mut session,
        1,
        json!([{"operation":"set_mesh_asset","id":"u","asset":replacement}]),
    )
    .unwrap();
    apply(
        &mut session,
        2,
        json!([{"operation":"set_mesh_vertices","id":"u","positions":{"v0":[-1,0,0]}}]),
    )
    .unwrap();
    let saved = Scene::load(&path).unwrap();
    assert_eq!(&saved, session.scene());
    let moved = saved.mesh_assets["u"].get().unwrap();
    assert_eq!(moved.vertices["v0"], [-1., 0., 0.]);
    assert_eq!(moved.polygons, asset().polygons);
    // The generated shape is no longer what the recipe would build.
    assert!(moved.recipe.as_ref().unwrap().edited);

    let mut broken = original;
    broken["edges"].as_object_mut().unwrap().remove("e3");
    let before = std::fs::read(&path).unwrap();
    let error = apply(
        &mut session,
        3,
        json!([{"operation":"set_mesh_asset","id":"u","asset":broken}]),
    )
    .unwrap_err();
    assert!(
        ["mesh asset u", "polygon u", "v3", "v4"]
            .iter()
            .all(|part| error.0.contains(part)),
        "{error}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);

    session
        .undo(UndoRequest {
            expected_revision: 3,
        })
        .unwrap();
    assert_eq!(
        session.scene().mesh_assets["u"].get().unwrap().vertices["v0"],
        [0.; 3]
    );
    apply(
        &mut session,
        4,
        json!([{"operation":"delete_mesh_asset","id":"u"}]),
    )
    .unwrap();
    assert!(session.scene().mesh_assets.is_empty());
    drop(session);
    std::fs::remove_file(&path).unwrap();
    let name = path.file_name().unwrap().to_string_lossy();
    let _ = std::fs::remove_file(path.with_file_name(format!(".{name}.formora.lock")));
}

#[test]
fn inspect_returns_tessellation_and_world_placement() {
    let scene: Scene = serde_json::from_str(SCENE).unwrap();
    let result = inspect(&scene, json!({"mesh_asset":"shape","tessellate":true})).unwrap();
    assert_eq!(result["revision"], 7);
    assert_eq!(result["mesh_asset"], full()["mesh_assets"]["shape"]);
    let triangles = result["tessellation"]["triangles"].as_array().unwrap();
    assert_eq!(triangles.len(), 5);
    assert_eq!(triangles[3], json!({"polygon":"quad","corners":[0,1,2]}));
    assert_eq!(result["tessellation"]["diagnostics"], json!([]));

    let result = inspect(&scene, json!({"entity":"model","world":true})).unwrap();
    let matrix: [[f64; 4]; 4] = serde_json::from_value(result["world_matrix"].clone()).unwrap();
    assert_eq!(matrix[3], [0., 0., 0., 1.]);
    let vertices: BTreeMap<String, [f64; 3]> =
        serde_json::from_value(result["world_vertices"].clone()).unwrap();
    let shape = scene.mesh_assets["shape"].get().unwrap();
    assert_eq!(vertices.len(), shape.vertices.len());
    for (id, p) in &shape.vertices {
        for (row, actual) in matrix.iter().zip(vertices[id]) {
            let expected = row[0] * p[0] + row[1] * p[1] + row[2] * p[2] + row[3];
            assert!((actual - expected).abs() <= 1e-12);
        }
    }

    let mut scene = Scene::default();
    for (id, content) in [
        (
            "cube",
            json!({"kind":"mesh","geometry":{"kind":"cube","size":[2,4,6]},"material":null}),
        ),
        (
            "plane",
            json!({"kind":"mesh","geometry":{"kind":"plane","size":[2,4]},"material":null}),
        ),
        ("empty", json!({"kind":"empty"})),
    ] {
        let mut entity = instance("none");
        entity.transform.translation = [10., 0., 0.];
        entity.content = serde_json::from_value(content).unwrap();
        scene.entities.insert(id.into(), entity);
    }
    let world = |id: &str| inspect(&scene, json!({"entity":id,"world":true})).unwrap();
    let cube = world("cube");
    let corners = cube["world_vertices"].as_object().unwrap();
    assert_eq!(corners.len(), 8);
    assert!(corners.values().any(|p| *p == json!([11., 2., 3.])));
    assert_eq!(
        world("plane")["world_vertices"].as_object().unwrap().len(),
        4
    );
    assert!(world("empty").get("world_vertices").is_none());
    assert_eq!(world("empty")["world_matrix"][0], json!([1., 0., 0., 10.]));

    for (request, part) in [
        (json!({"world":true}), "entity"),
        (json!({"world":true,"mesh_asset":"shape"}), "entity"),
        (json!({"world":true,"entity":"ghost"}), "ghost"),
        (json!({"tessellate":true}), "mesh_asset"),
        (json!({"tessellate":true,"entity":"cube"}), "mesh_asset"),
        (json!({"tessellate":true,"mesh_asset":"ghost"}), "ghost"),
    ] {
        let error = inspect(&scene, request.clone()).unwrap_err().0;
        assert!(error.contains(part), "{request}: {error}");
    }
}

#[test]
fn runtime_draws_and_hits_polygons_with_their_corner_data() {
    let mut mesh = asset();
    let red = [1., 0., 0., 1.];
    let r = std::f64::consts::FRAC_1_SQRT_2;
    let polygon = mesh.polygons.get_mut("u").unwrap();
    polygon.corner_colors = Some((0..8).map(|i| [i as f64 / 8., 0., 0., 1.]).collect());
    polygon.corner_normals.as_mut().unwrap()[1] = [r, 0., r];
    // A zero corner normal falls back to the polygon normal.
    polygon.corner_normals.as_mut().unwrap()[2] = [0.; 3];
    polygon.normal = Some([0., r, r]);
    mesh.material_slots[0] = Some("red".into());
    let tessellation = mesh.tessellate().unwrap();
    let source = mesh.polygons["u"].clone();
    let mut scene = scene_with(mesh);
    scene.materials.insert(
        "red".into(),
        Material {
            base_color: red,
            roughness: 0.5,
            metallic: 0.,
        },
    );
    let prepared = PreparedScene::new(&scene).unwrap();
    let triangles = &prepared.meshes()["surface"].triangles;
    assert_eq!(triangles.len(), 6);
    for (triangle, source_triangle) in triangles.iter().zip(&tessellation.triangles) {
        assert_eq!(triangle.material.id.as_deref(), Some("red"));
        for (k, corner) in source_triangle.corners.into_iter().enumerate() {
            let vertex = scene.mesh_assets["u"].get().unwrap().vertices[&source.vertices[corner]];
            assert_eq!(triangle.positions[k], vertex);
            assert_eq!(
                triangle.uv_layers["SeedUV"][k],
                source.uv_layers["SeedUV"][corner]
            );
            assert_eq!(
                triangle.uv_layers["OtherUV"][k],
                source.uv_layers["OtherUV"][corner]
            );
            assert_eq!(
                triangle.colors.unwrap()[k],
                [corner as f64 / 8., 0., 0., 1.]
            );
            let expected = match corner {
                1 => [r, 0., r],
                2 => [0., r, r],
                _ => [0., 0., 1.],
            };
            for (a, e) in triangle.normals[k].iter().zip(expected) {
                assert!((a - e).abs() < 1e-12);
            }
        }
    }
    let down = |x: f64, y: f64| prepared.raycast([x, y, 5.], [0., 0., -1.], 10.).unwrap();
    for [x, y] in [[0.5, 2.], [2.5, 2.], [1.5, 0.5]] {
        assert!((down(x, y).unwrap().distance - 5.).abs() <= 1e-12);
    }
    assert!(down(1.5, 2.).is_none(), "the notch must stay open");
}

#[test]
fn runtime_skips_faces_without_area_and_refuses_crossing_faces() {
    let square = |points: [[f64; 3]; 4]| {
        let mut asset = asset();
        asset.vertices = (0..4).map(|i| (format!("v{i}"), points[i])).collect();
        asset.edges = (0..4)
            .map(|i| {
                (
                    format!("e{i}"),
                    [format!("v{i}"), format!("v{}", (i + 1) % 4)],
                )
            })
            .collect();
        asset.uv_layout = None;
        asset.polygons = BTreeMap::from([(
            "side".into(),
            Polygon {
                vertices: (0..4).map(|i| format!("v{i}")).collect(),
                ..Polygon::default()
            },
        )]);
        asset
    };
    let line = scene_with(square([[0.; 3], [1., 0., 0.], [2., 0., 0.], [3., 0., 0.]]));
    let prepared = PreparedScene::new(&line).unwrap();
    assert!(prepared.meshes()["surface"].triangles.is_empty());

    let bow = scene_with(square([[0.; 3], [2., 2., 0.], [0., 2., 0.], [2., 0., 0.]]));
    bow.validate().unwrap();
    let result = inspect(&bow, json!({"mesh_asset":"u","tessellate":true})).unwrap();
    assert_eq!(
        result["tessellation"]["diagnostics"][0]["code"],
        json!(DiagnosticCode::SelfIntersectingPolygon)
    );
    let error = PreparedScene::new(&bow).unwrap_err().0;
    for part in ["mesh asset u", "polygon side", "crosses itself"] {
        assert!(error.contains(part), "{error}");
    }
}

#[test]
fn the_documented_example_runs() {
    let doc = include_str!("../../../docs/polygon-assets.md");
    let block = |name: &str| -> Value {
        let start = doc
            .split_once(&format!("<!-- example: {name} -->\n```json\n"))
            .unwrap_or_else(|| panic!("docs need the {name} example"))
            .1;
        serde_json::from_str(start.split_once("\n```").unwrap().0).unwrap()
    };
    let request: ApplyRequest = serde_json::from_value(block("apply")).unwrap();
    let mut editor = Editor::new(Scene::default()).unwrap();
    editor
        .apply(&request.commands, Some(request.expected_revision))
        .unwrap();
    for name in ["tessellate", "world"] {
        let result = inspect(editor.scene(), block(name)).unwrap();
        let expected = block(&format!("{name} result"));
        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(&result[key], value, "{name}: {key}");
        }
    }
}

#[cfg(feature = "preview")]
#[test]
fn preview_and_picking_use_the_same_polygon_surface() {
    use formora::preview::math;
    use glam::DVec3;
    let mut mesh = asset();
    mesh.polygons.get_mut("u").unwrap().corner_colors =
        Some((0..8).map(|i| [i as f64 / 8., 0., 0., 1.]).collect());
    let tessellation = mesh.tessellate().unwrap();
    let mut scene = scene_with(mesh);
    let vertices = math::vertices(&scene).unwrap();
    assert_eq!(vertices.len(), 18);
    let corners = tessellation.triangles.iter().flat_map(|t| t.corners);
    for (vertex, corner) in vertices.iter().zip(corners) {
        assert_eq!(vertex.normal, [0., 0., 1.]);
        assert_eq!(vertex.color, [corner as f32 / 8., 0., 0., 1.]);
    }
    scene
        .entities
        .get_mut("surface")
        .unwrap()
        .transform
        .rotation =
        serde_json::from_value(json!({"kind":"euler","angles":[0,0,std::f64::consts::FRAC_PI_2]}))
            .unwrap();
    let pick = |x: f64, y: f64| math::pick(&scene, DVec3::new(x, y, 5.), -DVec3::Z).unwrap();
    assert_eq!(pick(-2., 0.5).unwrap().entity, "surface");
    assert!(pick(-2., 1.5).is_none());
    assert_eq!(
        math::world_transforms(&scene).unwrap(),
        formora::transforms::world_matrices(&scene).unwrap()
    );
}
