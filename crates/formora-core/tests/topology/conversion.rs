use crate::support::*;
use formora_core::mesh::topology::*;
use formora_core::mesh::{MeshAsset, Polygon};
use formora_core::scene::Scene;
use serde_json::json;

const TRIANGLES: &str = include_str!("../../../../tests/fixtures/triangle-asset.json");
const POLYGON: &str = include_str!("../../../../tests/fixtures/polygon-asset.json");
const SCENE: &str = include_str!("../../../../tests/fixtures/polygon-scene.json");

fn asset(text: &str) -> MeshAsset {
    let asset: MeshAsset = serde_json::from_str(text).unwrap();
    asset.validate().unwrap();
    asset
}

/// There and back, also through the bytes.
fn round_trip(asset: &MeshAsset) -> Mesh {
    let (mesh, rest) = Mesh::from_asset(asset).unwrap();
    assert_eq!(&mesh.to_asset(&rest).unwrap(), asset);
    let loaded = Mesh::decode(&mesh.encode()).unwrap();
    assert_eq!(&loaded.to_asset(&rest).unwrap(), asset);
    assert!(Mesh::from_asset(asset).unwrap().0.encode() == mesh.encode());
    mesh
}

fn names(mesh: &Mesh) -> Vec<String> {
    mesh.layers().into_iter().map(|l| l.name).collect()
}

/// A mixture of everything that the old format permits.
fn everything() -> MeshAsset {
    let digest = format!("edge_{}", "0f".repeat(32));
    asset(
        &json!({
            "vertices": {
                "a": [0, 0, 0], "b": [1, 0, 0], "v7": [1, 1, 0], "v007": [0, 1, 0],
                "v9007199254740992": [2, 0, 0], "f3": [2, 1, 0], "loose": [5, 5, 5]
            },
            "edges": {
                "ab": ["a", "b"], "e41": ["v7", "b"], "top": ["v7", "v007"],
                "left": ["v007", "a"], "wire": ["loose", "f3"]
            },
            "polygons": {
                "quad": {
                    "vertices": ["a", "b", "v7", "v007"],
                    "uv_layers": {},
                    "corner_normals": [[0, 0, 1], [0, 0, 0], [0, 0, 1], [0, 1, 0]],
                    "normal": [0, 0, 1],
                    "smooth": true,
                    "material_slot": 1
                }
            },
            "triangles": {
                "quad": {
                    "vertices": ["b", "v9007199254740992", "v7"],
                    "uv_layers": {},
                    "corner_normals": null,
                    "corner_colors": [[1, 0, 0, 1], [0, 1, 0, 1], [0, 0, 1, 0.5]],
                    "material_slot": null
                },
                "f12": {
                    "vertices": ["f3", "v7", "v9007199254740992"],
                    "uv_layers": {},
                    "corner_normals": [[0, 0, 1], [0, 0, 1], [0, 0, 1]],
                    "material_slot": 0
                }
            },
            "material_slots": ["red", null],
            "active_material_index": 1,
            "recipe": {"primitive": {"kind": "grid"}, "max_components": 9, "edited": true},
            "diagnostics": ["note"],
            "editing": {
                "selected": {"vertices": ["a"], "faces": [{"kind": "triangle", "id": "quad"}]},
                "active_face": {"kind": "polygon", "id": "quad"}
            },
            "vertex_groups": ["bone", "unused"],
            "vertex_weights": {"a": {"bone": 0.25}, "b": {}},
            "edge_seams": ["ab", digest],
            "smooth_triangles": ["f12"],
            "integer_attributes": {
                "vertices": {"x": {
                    "a": 1, "b": 2, "v7": 3, "v007": 4, "v9007199254740992": 5, "f3": 6, "loose": -7
                }},
                "edges": {"x": {"ab": 1, "e41": 2, "top": 3, "left": 4, "wire": 5}},
                "polygons": {"x": {"quad": -2147483648}},
                "triangles": {"x": {"quad": 8, "f12": 2147483647}}
            }
        })
        .to_string(),
    )
}

#[test]
fn a_triangle_asset_keeps_positions_uvs_normals_and_ids() {
    let old = asset(TRIANGLES);
    let mesh = round_trip(&old);
    assert_eq!(mesh.count(Domain::Vertex), old.vertices.len());
    for (id, position) in &old.vertices {
        assert_eq!(mesh.position(mesh.vertex(id).unwrap()), *position);
    }
    assert_eq!(ids(&mesh, mesh.faces()), ["lower", "upper", "zero_area"]);
    for (id, triangle) in &old.triangles {
        assert_eq!(loop_of(&mesh, id), triangle.vertices);
        let normals = triangle.corner_normals.unwrap();
        for (i, c) in mesh.face_corners(mesh.face(id).unwrap()).enumerate() {
            for (name, uvs) in &triangle.uv_layers {
                let uv = mesh.value(&format!("uv:{name}"), c);
                assert_eq!(uv, Ok(Value::Vec2(uvs[i])));
            }
            assert_eq!(mesh.value("normal", c), Ok(Value::Vec3(normals[i])));
        }
        let slot = triangle.material_slot.map_or(-1, |n| n as i64);
        let face = mesh.face(id).unwrap();
        assert_eq!(mesh.value("material_slot", face), Ok(Value::I64(slot)));
    }
    // lower and upper share a-c. zero_area shares a-b and has two more sides.
    assert_eq!(mesh.count(Domain::Edge), 7);
    assert_eq!(
        names(&mesh),
        [
            "implied",
            "material_slot",
            "normal",
            "triangle",
            "uv:Detail",
            "uv:UVMap"
        ]
    );
}

#[test]
fn a_polygon_asset_keeps_its_edges() {
    let old = asset(POLYGON);
    let mesh = round_trip(&old);
    assert_eq!(mesh.count(Domain::Edge), old.edges.len());
    for (id, ends) in &old.edges {
        let edge = mesh.edge(id).unwrap();
        assert_eq!(ids(&mesh, mesh.edge_vertices(edge)), *ends);
    }
    assert!(mesh.edge_corners(mesh.edge("loose").unwrap()).is_empty());
    assert_eq!(
        names(&mesh),
        [
            "face_normal",
            "material_slot",
            "normal",
            "uv:OtherUV",
            "uv:SeedUV"
        ]
    );
}

#[test]
fn the_meshes_of_a_scene_file_convert() {
    let scene: Scene = serde_json::from_str(SCENE).unwrap();
    assert_eq!(scene.schema_version, 1);
    assert!(!scene.mesh_assets.is_empty());
    for asset in scene.mesh_assets.values() {
        round_trip(asset.get().unwrap());
    }
    round_trip(&MeshAsset::default());
}

#[test]
fn a_mixture_of_everything_comes_back() {
    let old = everything();
    let mesh = round_trip(&old);
    // The faces are polygons first. A triangle with the ID of a polygon gets a new one.
    assert_eq!(ids(&mesh, mesh.faces()), ["quad", "f12", "f13"]);
    let renamed = mesh.face("f13").unwrap();
    assert_eq!(
        mesh.value("triangle_id", renamed),
        Ok(Value::String("quad".into()))
    );
    let has = |layer: &str, face: &str| mesh.value(layer, mesh.face(face).unwrap());
    assert_eq!(has("has:normal", "quad"), Ok(Value::Bool(true)));
    assert_eq!(has("has:normal", "f13"), Ok(Value::Bool(false)));
    assert_eq!(has("has:color", "f12"), Ok(Value::Bool(false)));
    let x = mesh.value("vertex:x", mesh.vertex("loose").unwrap());
    assert_eq!(x, Ok(Value::I64(-7)));
    // New sides: b-v9007199254740992, v9007199254740992-v7, f3-v7 and v9007199254740992-f3.
    assert_eq!(mesh.count(Domain::Edge), 9);
    assert_eq!(ids(&mesh, mesh.edges())[5..], ["e42", "e43", "e44", "e45"]);
}

#[test]
fn triangles_can_have_different_uv_layers() {
    let mut old = asset(TRIANGLES);
    old.triangles.get_mut("upper").unwrap().uv_layers.clear();
    let mesh = round_trip(&old);
    let has = |face: &str| mesh.value("has:uv:UVMap", mesh.face(face).unwrap());
    assert_eq!(has("lower"), Ok(Value::Bool(true)));
    assert_eq!(has("upper"), Ok(Value::Bool(false)));
}

#[test]
fn the_counter_passes_ids_that_are_numbers() {
    let (mut mesh, _) = Mesh::from_asset(&everything()).unwrap();
    // v007 and v9007199254740992 are names, not numbers.
    let new = mesh.add_vertex([0.; 3]).unwrap();
    assert_eq!(mesh.id(new), "v8");
    assert!(mesh.vertex("v7").unwrap() != mesh.vertex("v007").unwrap());

    let last = json!({
        "vertices": {"v9007199254740991": [0, 0, 0]}, "triangles": {}, "material_slots": []
    });
    let (mut mesh, _) = Mesh::from_asset(&asset(&last.to_string())).unwrap();
    refused(&mut mesh, ErrorCode::LimitExceeded, |m| {
        m.add_vertex([0.; 3])
    });
}

#[test]
fn numbers_come_before_names_in_the_attribute_rule() {
    let (mut mesh, _) = Mesh::from_asset(&everything()).unwrap();
    let [a, v7, b] = ["a", "v7", "b"].map(|id| mesh.vertex(id).unwrap());
    let edge = mesh.edge_between(v7, b).unwrap();
    let (middle, _) = mesh.split_edge(edge, 0.5).unwrap();
    assert_eq!(mesh.value("vertex:x", middle), Ok(Value::I64(3)));
    let edge = mesh.edge_between(b, a).unwrap();
    let (middle, _) = mesh.split_edge(edge, 0.5).unwrap();
    assert_eq!(mesh.value("vertex:x", middle), Ok(Value::I64(1)));
}

#[test]
fn a_new_mesh_becomes_polygons() {
    let old = cube().to_asset(&AssetRest::default()).unwrap();
    old.validate().unwrap();
    assert_eq!(old.vertices.len(), 8);
    assert_eq!(old.edges.len(), 12);
    assert_eq!(old.polygons.len(), 6);
    assert!(old.triangles.is_empty());
    assert_eq!(old.polygons["f1"].vertices, ["v4", "v5", "v6", "v7"]);
    round_trip(&old);
}

#[test]
fn an_edited_triangle_becomes_a_polygon() {
    let (mut mesh, rest) = Mesh::from_asset(&asset(TRIANGLES)).unwrap();
    let [b, c] = ["b", "c"].map(|id| mesh.vertex(id).unwrap());
    let edge = mesh.edge_between(b, c).unwrap();
    mesh.split_edge(edge, 0.5).unwrap();
    let new = mesh.to_asset(&rest).unwrap();
    new.validate().unwrap();
    assert_eq!(new.triangles.len(), 2);
    let polygon: &Polygon = &new.polygons["lower"];
    assert_eq!(polygon.vertices, ["a", "b", "v0", "c"]);
    // (1, 0) and (1, 1) are the UVs of b and c.
    assert_eq!(polygon.uv_layers["UVMap"][2], [1., 0.5]);
    // Only the sides of the polygon need an edge.
    assert_eq!(new.edges.len(), 4);
}

#[test]
fn what_the_old_format_cannot_hold_is_refused() {
    let fails = |mesh: &Mesh, rest: &AssetRest, word: &str| {
        let error = mesh.to_asset(rest).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotRepresentable);
        assert!(error.message.contains(word), "{error}");
    };
    let none = AssetRest::default();
    let mut mesh = cube();
    mesh.add_layer("weight", Domain::Vertex, AttributeType::F64)
        .unwrap();
    fails(&mesh, &none, "weight");

    let mut mesh = cube();
    mesh.add_layer("vertex:n", Domain::Vertex, AttributeType::I64)
        .unwrap();
    let v = mesh.vertex("v3").unwrap();
    mesh.set_value("vertex:n", v, Value::I64(1 << 31)).unwrap();
    fails(&mesh, &none, "v3");

    let mesh = Mesh::from_faces(&CUBE, &[[0u32, 1, 2, 0, 3, 4]]).unwrap();
    fails(&mesh, &none, "f0");

    // The selection names a vertex that is gone.
    let (mut mesh, rest) = Mesh::from_asset(&everything()).unwrap();
    let [a, b] = ["a", "b"].map(|id| mesh.vertex(id).unwrap());
    mesh.join_vertices(b, a).unwrap();
    fails(&mesh, &rest, "vertex a");
}

#[test]
fn a_broken_or_too_rich_asset_is_refused() {
    let mut broken = asset(TRIANGLES);
    broken.vertices.remove("d");
    let error = Mesh::from_asset(&broken).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidAsset);
    assert!(error.message.contains("upper"), "{error}");

    let layers: serde_json::Map<_, _> = (0..65).map(|i| (format!("n{i}"), json!({}))).collect();
    let rich = json!({
        "vertices": {}, "triangles": {}, "material_slots": [],
        "integer_attributes": {"vertices": layers}
    });
    let result = Mesh::from_asset(&asset(&rich.to_string()));
    assert_eq!(code(result), ErrorCode::LimitExceeded);
}

/// Vertex groups are not layers, so a character with many bones converts.
#[test]
fn many_vertex_groups_convert() {
    let mut old = asset(TRIANGLES);
    old.vertex_groups = (0..200).map(|i| format!("bone{i}")).collect();
    round_trip(&old);
}

#[test]
fn integer_attributes_without_any_attribute_become_absent() {
    let mut old = asset(TRIANGLES);
    old.integer_attributes = Some(Default::default());
    let (mesh, rest) = Mesh::from_asset(&old).unwrap();
    old.integer_attributes = None;
    assert_eq!(mesh.to_asset(&rest).unwrap(), old);
}

#[test]
fn a_triangle_that_was_cut_keeps_its_old_id_on_one_part() {
    let (mut mesh, _) = Mesh::from_asset(&everything()).unwrap();
    let rest = AssetRest {
        material_slots: vec![None; 2],
        ..Default::default()
    };
    mesh.remove_layer("triangle:x").unwrap();
    let [b, v7] = ["b", "v7"].map(|id| mesh.vertex(id).unwrap());
    let quad = mesh.face("quad").unwrap();
    mesh.remove_face(quad).unwrap();
    let (middle, _) = mesh
        .split_edge(mesh.edge_between(b, v7).unwrap(), 0.5)
        .unwrap();
    let far = corner_at(&mesh, "f13", "v9007199254740992");
    let near = corner_at(&mesh, "f13", &mesh.id(middle));
    mesh.split_face(far, near).unwrap();
    let asset = mesh.to_asset(&rest).unwrap();
    let names: Vec<_> = asset.triangles.keys().map(String::as_str).collect();
    assert_eq!(names, ["f12", "f14", "quad"]);
}

#[test]
fn an_implied_edge_with_a_value_is_written() {
    let (mut mesh, rest) = Mesh::from_asset(&asset(TRIANGLES)).unwrap();
    assert!(mesh.to_asset(&rest).unwrap().edges.is_empty());
    mesh.add_layer("seam", Domain::Edge, AttributeType::Bool)
        .unwrap();
    let edge = mesh.edge("e1").unwrap();
    mesh.set_value("seam", edge, Value::Bool(true)).unwrap();
    let new = mesh.to_asset(&rest).unwrap();
    assert_eq!(new.edges.keys().collect::<Vec<_>>(), ["e1"]);
    assert!(new.edge_seams.contains("e1"));
}

#[test]
fn a_value_without_a_place_in_the_old_format_is_named() {
    let fails = |mesh: &Mesh, rest: &AssetRest, words: [&str; 2]| {
        let error = mesh.to_asset(rest).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotRepresentable);
        for word in words {
            assert!(error.message.contains(word), "{error}");
        }
    };
    let (mesh, rest) = Mesh::from_asset(&everything()).unwrap();
    let change = |layer: &str, face: &str, value: Value| {
        let mut mesh = mesh.clone();
        let face = mesh.face(face).unwrap();
        mesh.set_value(layer, face, value).unwrap();
        mesh
    };
    let lost = change("polygon:x", "f12", Value::I64(1));
    fails(&lost, &rest, ["triangle f12", "polygon:x"]);
    let lost = change("triangle:x", "quad", Value::I64(1));
    fails(&lost, &rest, ["polygon quad", "triangle:x"]);
    let slot = change("material_slot", "f12", Value::I64(-2));
    fails(&slot, &rest, ["face f12", "-2"]);
    let slot = change("material_slot", "f12", Value::I64(2));
    fails(&slot, &rest, ["triangle f12", "slot 2"]);
    let normal = change("has:face_normal", "f12", Value::Bool(true));
    fails(&normal, &rest, ["triangle f12", "normal"]);
    let twice = change("triangle_id", "f12", Value::String("f13".into()));
    let twice = {
        let mut mesh = twice;
        let face = mesh.face("f13").unwrap();
        mesh.set_value("triangle_id", face, Value::String("".into()))
            .unwrap();
        mesh
    };
    fails(&twice, &rest, ["two triangles", "f13"]);

    // Known names with another type or domain, or without the layer that they describe.
    for (name, domain, kind) in [
        ("normal", Domain::Vertex, AttributeType::Vec3),
        ("smooth", Domain::Face, AttributeType::I64),
        ("uv:a", Domain::Vertex, AttributeType::Vec2),
        ("has:uv:a", Domain::Face, AttributeType::Bool),
        ("normal:", Domain::Corner, AttributeType::Vec3),
    ] {
        let mut mesh = cube();
        mesh.add_layer(name, domain, kind).unwrap();
        fails(&mesh, &AssetRest::default(), ["layer", name]);
    }
}
