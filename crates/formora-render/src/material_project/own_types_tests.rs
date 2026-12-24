//! The profiles on Formora's own scene and mesh types. Expected numbers in
//! material-expected.json were recorded from the implementation that they replace.
use super::render_data::{RenderScene, Vertex};
use super::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const SOURCE: &[u8] = include_bytes!("../../../../tests/fixtures/texture/uv_panel.scene.json");
const PNG: &[u8] = include_bytes!("../../../../tests/fixtures/texture/four-colors.png");
const PROJECT: &[u8] = include_bytes!("../../../../tests/fixtures/texture/project.json");
const EXPECTED: &str = include_str!("../../../../tests/fixtures/material-expected.json");

fn load_source(source: &Value, roots: &[&str]) -> Result<PreparedProject, Failure> {
    let raw = serde_json::to_vec(source).unwrap();
    let mut project: Value = serde_json::from_slice(PROJECT).unwrap();
    project["scene"]["sha256"] = json!(sha256(&raw));
    project["roots"] = json!(roots);
    let project = serde_json::to_vec(&project).unwrap();
    validate_bytes(
        &project,
        &sha256(&project),
        &BTreeMap::from([
            ("uv_panel.scene.json".into(), raw),
            ("four-colors.png".into(), PNG.to_vec()),
        ]),
    )
}

fn panel() -> Value {
    serde_json::from_slice(SOURCE).unwrap()
}

fn changed(change: impl FnOnce(&mut Value)) -> Result<PreparedProject, Failure> {
    let mut source = panel();
    change(&mut source);
    load_source(&source, &["uv_panel"])
}

fn accepted(change: impl FnOnce(&mut Value)) -> PreparedProject {
    changed(change).unwrap_or_else(|e| panic!("{:?}: {}", e.code, e.message))
}

#[track_caller]
fn invalid_scene(change: impl FnOnce(&mut Value), names: &str) {
    let error = changed(change).err().expect("the source must fail");
    assert_eq!(error.code, ErrorCode::InvalidScene, "{}", error.message);
    assert!(error.message.contains(names), "{}", error.message);
}

fn vertices(project: &PreparedProject) -> Vec<Vertex> {
    let scene = RenderScene::from_project(project).unwrap();
    scene
        .batches()
        .iter()
        .flat_map(|b| b.vertices().iter().copied())
        .collect()
}

fn bits(vertices: &[Vertex]) -> Vec<[u32; 5]> {
    vertices
        .iter()
        .map(|v| {
            let [x, y, z] = v.position.map(f32::to_bits);
            let [u, w] = v.uv.map(f32::to_bits);
            [x, y, z, u, w]
        })
        .collect()
}

fn area(vertices: &[Vertex]) -> f64 {
    vertices
        .chunks_exact(3)
        .map(|t| {
            let side = |i: usize| -> [f64; 3] {
                std::array::from_fn(|k| f64::from(t[i].position[k]) - f64::from(t[0].position[k]))
            };
            let (a, b) = (side(1), side(2));
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ]
            .iter()
            .map(|n| n * n)
            .sum::<f64>()
            .sqrt()
                / 2.0
        })
        .sum()
}

#[test]
fn existing_projects_inspect_and_render_as_recorded() {
    let expected: Value = serde_json::from_str(EXPECTED).unwrap();
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/texture");
    assert_eq!(expected["projects"].as_array().unwrap().len(), 3);
    for case in expected["projects"].as_array().unwrap() {
        let name = case["project"].as_str().unwrap();
        let path = directory.join(name);
        let project = load(&InspectRequest {
            expected_project_sha256: sha256(&std::fs::read(&path).unwrap()),
            project: path,
        })
        .unwrap_or_else(|e| panic!("{name}: {}", e.message));
        let inspected = project.inspect();
        for (key, value) in [
            ("entities", inspected.entities),
            ("mesh_assets", inspected.mesh_assets),
            ("polygons", inspected.polygons),
            ("triangles", inspected.triangles),
        ] {
            assert_eq!(json!(value), case[key], "{name} {key}");
        }
        let scene = RenderScene::from_project(&project).unwrap();
        let batches = case["batches"].as_array().unwrap();
        assert_eq!(scene.batches().len(), batches.len(), "{name}");
        for (batch, want) in scene.batches().iter().zip(batches) {
            let label = format!("{name} {}", want["material"]);
            assert_eq!(json!(batch.material()), want["material"], "{label}");
            assert_eq!(json!(batch.image()), want["image"], "{label}");
            assert_eq!(json!(batch.factor()), want["factor"], "{label}");
            assert_eq!(json!(batch.sources().len()), want["triangles"], "{label}");
            // A set of corners does not depend on the diagonals or the triangle order.
            let mut corners = BTreeSet::new();
            for (triangle, source) in batch.vertices().chunks_exact(3).zip(batch.sources()) {
                let (Face::Polygon { id } | Face::Triangle { id }) = &source.face;
                for (i, vertex) in triangle.iter().enumerate() {
                    corners.insert(format!(
                        "{}|{id}|{}|{}|{:08x?}|{:08x?}\n",
                        source.entity,
                        source.corners[i],
                        source.vertex_ids[i],
                        vertex.position.map(f32::to_bits),
                        vertex.uv.map(f32::to_bits)
                    ));
                }
            }
            assert_eq!(json!(corners.len()), want["corners"], "{label}");
            let joined: String = corners.into_iter().collect();
            assert_eq!(
                json!(sha256(joined.as_bytes())),
                want["corner_sha256"],
                "{label}"
            );
            let want_area = want["area"].as_f64().unwrap();
            assert!(
                (area(batch.vertices()) - want_area).abs() <= 1e-6,
                "{label}"
            );
        }
    }
}

#[test]
fn every_rotation_form_delta_and_parent_places_vertices_as_recorded() {
    let expected: Value = serde_json::from_str(EXPECTED).unwrap();
    let cases = expected["transforms"].as_array().unwrap();
    assert_eq!(cases.len(), 16);
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let mut source = panel();
        let mut roots = ["uv_panel"];
        if case["root"].is_object() {
            source["entities"]["top"] = case["root"].clone();
            source["entities"]["uv_panel"]["parent"] = json!("top");
            if !case["state"].is_null() {
                source["object_context"] = json!({"states":{"uv_panel": case["state"]}});
            }
            roots = ["top"];
        } else {
            source["entities"]["uv_panel"]["transform"] = case["transform"].clone();
        }
        let project =
            load_source(&source, &roots).unwrap_or_else(|e| panic!("{name}: {}", e.message));
        let scene = RenderScene::from_project(&project).unwrap();
        for batch in scene.batches() {
            for (triangle, source) in batch.vertices().chunks_exact(3).zip(batch.sources()) {
                for (vertex, id) in triangle.iter().zip(&source.vertex_ids) {
                    for axis in 0..3 {
                        let want = case["positions"][id][axis].as_f64().unwrap();
                        let got = f64::from(vertex.position[axis]);
                        assert!((got - want).abs() <= 1e-6, "{name} {id}: {got} {want}");
                    }
                }
            }
        }
    }
}

#[test]
fn f32_precision_tag_is_kept_and_does_not_change_the_calculation() {
    let place = |precision: &str| {
        accepted(|s| {
            s["entities"]["uv_panel"]["transform"] = json!({
                "translation":[0.1, 100000.3, 0.7],
                "rotation":{"kind":"euler","angles":[0.1, 0.2, 0.3]},
                "scale":[1.1, 1.3, 1.7],
                "precision":precision
            });
        })
    };
    assert_eq!(
        bits(&vertices(&place("f32"))),
        bits(&vertices(&place("f64")))
    );
}

#[test]
fn a_quaternion_channel_of_four_zeros_is_no_rotation() {
    let unchanged = bits(&vertices(&accepted(|_| {})));
    let rotation = accepted(|s| {
        s["entities"]["uv_panel"]["transform"]["rotation"] = json!({"kind":"channels","channels":{
            "mode":"quaternion","euler":[0,0,0],"quaternion_wxyz":[0,0,0,0],"axis_angle":[0,0,0,1]}});
    });
    assert_eq!(bits(&vertices(&rotation)), unchanged);
    let delta = accepted(|s| {
        s["entities"]["uv_panel"]["transform"]["delta"] = json!({"translation":[0,0,0],
            "euler":[0,0,0],"quaternion_wxyz":[0,0,0,0],"scale":[1,1,1]});
    });
    assert_eq!(bits(&vertices(&delta)), unchanged);
}

/// The panel mesh reduced to one polygon in the X/Z plane, with the position as UV.
fn one_polygon(outline: &[[f64; 2]]) -> PreparedProject {
    accepted(|s| {
        let mesh = &mut s["mesh_assets"]["mesh_mesh"];
        let ids: Vec<_> = (0..outline.len()).map(|i| format!("n{i}")).collect();
        let mut points = json!({});
        let mut edges = json!({});
        for (i, [x, z]) in outline.iter().enumerate() {
            points[&ids[i]] = json!([x, 0, z]);
            edges[format!("e{i}")] = json!([ids[i], ids[(i + 1) % ids.len()]]);
        }
        mesh["vertices"] = points;
        mesh["edges"] = edges;
        mesh["polygons"] = json!({"face":{"vertices":ids,"uv_layers":{"uv0":outline},
            "corner_normals":null,"normal":null,"smooth":false,"material_slot":null}});
    })
}

#[test]
fn other_diagonals_cover_the_same_planar_surface_with_the_same_corner_attributes() {
    // Shoelace areas: an L of three 1 m squares, and a 2 m square with a corner on one side.
    for (outline, square_metres) in [
        (
            vec![[0., 0.], [2., 0.], [2., 1.], [1., 1.], [1., 2.], [0., 2.]],
            3.0,
        ),
        (vec![[0., 0.], [1., 0.], [2., 0.], [2., 2.], [0., 2.]], 4.0),
    ] {
        let project = one_polygon(&outline);
        let all = vertices(&project);
        assert_eq!(all.len(), 3 * (outline.len() - 2));
        assert!((area(&all) - square_metres).abs() <= 1e-9);
        let scene = RenderScene::from_project(&project).unwrap();
        let mut used = BTreeSet::new();
        for (triangle, source) in all.chunks_exact(3).zip(scene.batches()[0].sources()) {
            for (vertex, corner) in triangle.iter().zip(source.corners) {
                let [u, v] = outline[corner].map(|n| n as f32);
                assert_eq!(vertex.position, [u, 0.0, v]);
                assert_eq!(vertex.uv, [u, v]);
                used.insert(corner);
            }
        }
        assert_eq!(used.len(), outline.len());
    }
}

#[test]
fn a_non_planar_polygon_can_be_split_differently_than_before() {
    // A concave outline with two corners raised by half a metre.
    let outline: [[f64; 3]; 6] = [
        [0., 0., 0.],
        [2., 0., 0.],
        [2., 1., 0.5],
        [1., 1., 0.],
        [1., 2., 0.5],
        [0., 2., 0.],
    ];
    let project = accepted(|s| {
        let mesh = &mut s["mesh_assets"]["mesh_mesh"];
        let ids: Vec<_> = (0..outline.len()).map(|i| format!("n{i}")).collect();
        let mut points = json!({});
        let mut edges = json!({});
        for (i, point) in outline.iter().enumerate() {
            points[&ids[i]] = json!(point);
            edges[format!("e{i}")] = json!([ids[i], ids[(i + 1) % ids.len()]]);
        }
        mesh["vertices"] = points;
        mesh["edges"] = edges;
        mesh["polygons"] = json!({"face":{"vertices":ids,
            "uv_layers":{"uv0":outline.map(|[x, y, _]| [x, y])},
            "corner_normals":null,"normal":null,"smooth":false,"material_slot":null}});
    });
    let all = vertices(&project);
    let scene = RenderScene::from_project(&project).unwrap();
    for (triangle, source) in all.chunks_exact(3).zip(scene.batches()[0].sources()) {
        for (vertex, corner) in triangle.iter().zip(source.corners) {
            let [x, y, z] = outline[corner].map(|n| n as f32);
            assert_eq!(vertex.position, [x, y, z]);
            assert_eq!(vertex.uv, [x, y]);
        }
    }
    // The first implementation, run as a black box, covered 3.3427788601 square metres
    // here. The difference is documented; a change of this number changes rendered images.
    assert!(
        (area(&all) - 3.460_812_848_9).abs() <= 1e-9,
        "{}",
        area(&all)
    );
}

#[test]
fn polygons_without_a_complete_triangulation_load_but_do_not_render() {
    // A bow tie, three corners on one line, and a corner that repeats a position.
    for outline in [
        vec![[0., 0.], [1., 1.], [1., 0.], [0., 1.]],
        vec![[0., 0.], [1., 0.], [2., 0.]],
        vec![[0., 0.], [1., 0.], [1., 0.], [1., 1.], [0., 1.]],
    ] {
        let project = one_polygon(&outline);
        let error = RenderScene::from_project(&project).err().unwrap();
        assert_eq!(error.code, "tessellation_diagnostic", "{outline:?}");
        assert!(error.message.contains("face"), "{}", error.message);
    }
}

#[test]
fn corner_colors_are_not_part_of_the_profiles() {
    let white = [1.0; 4];
    invalid_scene(
        |s| {
            s["mesh_assets"]["mesh_mesh"]["polygons"]["p0001"]["corner_colors"] =
                json!([white, white, white, white]);
        },
        "corner_colors",
    );
    invalid_scene(
        |s| {
            s["mesh_assets"]["mesh_mesh"]["triangles"] = json!({"t":{
                "vertices":["v0000","v0001","v0005"],
                "uv_layers":{"uv0":[[0,0],[1,0],[1,1]]},"corner_normals":null,
                "corner_colors":[white, white, white],"material_slot":null}});
        },
        "corner_colors",
    );
}

#[test]
fn null_corner_colors_are_the_same_as_none() {
    let unchanged = bits(&vertices(&accepted(|_| {})));
    let project = accepted(|s| {
        s["mesh_assets"]["mesh_mesh"]["polygons"]["p0001"]["corner_colors"] = json!(null);
    });
    assert_eq!(bits(&vertices(&project)), unchanged);
}

#[test]
fn context_that_is_not_an_object_or_has_a_malformed_state_fails_and_names_the_field() {
    for field in ["authoring_context", "object_context"] {
        for value in [json!([]), json!([1]), json!("x"), json!(3), json!(true)] {
            invalid_scene(|s| s[field] = value, field);
        }
        for value in [json!(null), json!({})] {
            accepted(|s| s[field] = value);
        }
    }
    for states in [json!(null), json!([]), json!(1), json!("x")] {
        invalid_scene(
            |s| s["object_context"] = json!({"states": states}),
            "states",
        );
    }
    for state in [json!([]), json!(1), json!(null)] {
        invalid_scene(
            |s| s["object_context"] = json!({"states":{"uv_panel": state}}),
            "uv_panel",
        );
    }
    let mut projective = json!([[1, 0, 0, 0], [0, 1, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]]);
    projective[3] = json!([0, 0, 1, 1]);
    for matrix in [json!([[1, 0, 0, 0]]), json!("x"), projective] {
        invalid_scene(
            |s| s["object_context"] = json!({"states":{"uv_panel":{"parent_inverse": matrix}}}),
            "parent_inverse",
        );
    }
}

#[test]
fn each_context_is_limited_to_one_mebibyte_of_compact_json() {
    for field in ["authoring_context", "object_context"] {
        // {"x":""} has 8 bytes, so this object has exactly 1048576.
        let largest = json!({"x": "a".repeat(1_048_576 - 8)});
        assert_eq!(serde_json::to_vec(&largest).unwrap().len(), 1_048_576);
        accepted(|s| s[field] = largest);
        invalid_scene(
            |s| s[field] = json!({"x": "a".repeat(1_048_576 - 7)}),
            field,
        );
    }
}

#[test]
fn data_without_an_effect_on_the_result_is_no_longer_checked() {
    let project = accepted(|s| {
        s["authoring_context"] = json!({"future_setting": [1, 2]});
        s["object_context"] = json!({"selected":["ghost"],"states":{"ghost":{"other":1}}});
        s["mesh_assets"]["mesh_mesh"]["recipe"] =
            json!({"primitive":{"kind":"unknown_shape"},"max_components":0,"edited":false});
        s["mesh_assets"]["mesh_mesh"]["editing"] = json!({"history":[
            {"domain":"vertex","id":"v0000"},{"domain":"vertex","id":"v0000"}]});
    });
    assert_eq!(
        bits(&vertices(&project)),
        bits(&vertices(&accepted(|_| {})))
    );
}

#[test]
fn sizes_above_the_limits_of_the_scene_types_fail_to_load() {
    invalid_scene(
        |s| {
            let ids: Vec<_> = (0..1025).map(|i| format!("n{i}")).collect();
            let mesh = &mut s["mesh_assets"]["mesh_mesh"];
            for id in &ids {
                mesh["vertices"][id] = json!([0, 0, 0]);
            }
            mesh["polygons"]["p0000"]["vertices"] = json!(ids);
        },
        "1024",
    );
    invalid_scene(
        |s| {
            let transform = s["entities"]["uv_panel"]["transform"].clone();
            let mut parent = "uv_panel".to_owned();
            for i in 0..1025 {
                let id = format!("c{i}");
                s["entities"][&id] = json!({"name":"c","parent":parent,
                    "transform":transform,"content":{"kind":"empty"}});
                parent = id;
            }
        },
        "parent depth",
    );
}

#[test]
fn positions_out_of_range_do_not_render() {
    let at = |translation: f64, scale: f64| {
        json!({"translation":[translation, 0, 0],"rotation":[0, 0, 0, 1],
            "scale":[scale, scale, scale]})
    };
    let render = |project: PreparedProject| RenderScene::from_project(&project).err().unwrap().code;
    let placed =
        |transform: Value| accepted(|s| s["entities"]["uv_panel"]["transform"] = transform);
    assert_eq!(render(placed(at(1e39, 1.0))), "gpu_range");
    let vertices_and_scale = accepted(|s| {
        s["entities"]["uv_panel"]["transform"] = at(0.0, 1e200);
        let vertices = &mut s["mesh_assets"]["mesh_mesh"]["vertices"];
        for position in vertices.as_object_mut().unwrap().values_mut() {
            for axis in position.as_array_mut().unwrap() {
                *axis = json!(axis.as_f64().unwrap() * 1e200);
            }
        }
    });
    assert_eq!(render(vertices_and_scale), "invalid_transform");
    // The overflow is in the placement of an empty child, not of the mesh.
    let child = accepted(|s| {
        s["entities"]["uv_panel"]["transform"] = at(0.0, 10.0);
        s["entities"]["far"] = json!({"name":"far","parent":"uv_panel",
            "transform":at(1e308, 1.0),"content":{"kind":"empty"}});
    });
    assert_eq!(render(child), "invalid_transform");
}

#[test]
fn source_schema_describes_the_own_types() {
    let source = &schemas()["source"];
    for face in ["Polygon", "Triangle"] {
        let properties = &source["$defs"][face]["properties"];
        assert!(properties["vertices"].is_object(), "{face}");
        assert!(properties.get("corner_colors").is_none(), "{face}");
    }
    for field in ["authoring_context", "object_context"] {
        assert_eq!(
            source["properties"][field]["type"],
            json!(["object", "null"]),
            "{field}"
        );
    }
}

#[test]
fn validator_revision_hashes_the_own_files_that_decide_a_result() {
    let names: BTreeSet<_> = VALIDATOR_INPUTS.iter().map(|(name, _)| *name).collect();
    for name in [
        "Cargo.lock",
        "Cargo.toml",
        "crates/formora-core/Cargo.toml",
        "crates/formora-core/src/json.rs",
        "crates/formora-core/src/lib.rs",
        "crates/formora-core/src/mesh.rs",
        "crates/formora-core/src/mesh/editing.rs",
        "crates/formora-core/src/mesh/validate.rs",
        "crates/formora-core/src/scene.rs",
        "crates/formora-core/src/transforms.rs",
        "crates/formora-mesh/Cargo.toml",
        "crates/formora-mesh/src/lib.rs",
        "crates/formora-mesh/src/tessellation.rs",
        "crates/formora-render/Cargo.toml",
        "crates/formora-render/src/lib.rs",
        "crates/formora-render/src/material_project/image.rs",
        "crates/formora-render/src/material_project/mod.rs",
        "crates/formora-render/src/material_project/schema.rs",
        "crates/formora-render/src/material_project/storage.rs",
        "crates/formora-render/src/material_project/types.rs",
        "crates/formora-render/src/material_project/validate.rs",
    ] {
        assert!(names.contains(name), "{name} is not hashed");
    }
    assert_eq!(
        names.len(),
        VALIDATOR_INPUTS.len(),
        "a file is listed twice"
    );
    let mut digest = Sha256::new();
    for (name, bytes) in VALIDATOR_INPUTS {
        let file = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(name);
        assert_eq!(&std::fs::read(file).unwrap(), bytes, "{name}");
        digest.update(name.as_bytes());
        digest.update([0]);
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    }
    assert_eq!(
        validator_revision(),
        format!("sha256:{:x}", digest.finalize())
    );
}
