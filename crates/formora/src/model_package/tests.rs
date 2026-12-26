use super::*;
use serde_json::{Value, json};

fn scene() -> Value {
    let transform =
        json!({"translation":[1.2345678901234567,-0.0,0.0],"rotation":[0,0,0,1],"scale":[1,1,1]});
    json!({"schema_version":1,"revision":0,"time_seconds":-0.0,
        "entities":{
            "root":{"name":"source root","parent":null,"transform":transform,"content":{"kind":"empty"}},
            "part":{"name":"source part","parent":"root","transform":{"translation":[0,0,0],"rotation":[0,0,0,1],"scale":[1,1,1]},"content":{"kind":"mesh","geometry":{"kind":"asset","id":"mesh"},"material":"mat"}}
        },
        "mesh_assets":{"mesh":{"vertices":{"a":[0,0,0],"b":[1,0,0],"c":[0,1,0],"unused":[-0.0,1.0000000000000002,0]},"triangles":{"face":{"vertices":["a","b","c"],"uv_layers":{},"corner_normals":null,"material_slot":0}},"material_slots":["mat","slot_only"]}},
        "materials":{"mat":{"base_color":[0.3,0.4,0.5,1],"roughness":0.7,"metallic":0},"slot_only":{"base_color":[0.1,0.2,0.3,1],"roughness":0.5,"metallic":0}},
        "doors":{},"active_camera":null,"annotations":[]})
}

fn manifest(scene_bytes: &[u8]) -> Value {
    json!({"manifest_schema_version":1,"scene_file":"model.scene.json","scene_sha256":sha256(scene_bytes),"scene_schema_version":1,
        "scene_profile":PROFILE,"producer_commit":PRODUCER,"roots":["root"],"meters_per_unit":1.0,"up_axis":"Z","coordinate_system":"right_handed",
        "capabilities":["triangle_meshes","hierarchy","solid_color_materials"],"display_exports":[]})
}

fn validate(scene: &Value, change: impl FnOnce(&mut Value)) -> Result<PreparedPackage, Failure> {
    let source = serde_json::to_vec(scene).unwrap();
    let mut m = manifest(&source);
    change(&mut m);
    let bytes = serde_json::to_vec(&m).unwrap();
    validate_bytes(&bytes, &sha256(&bytes), &source)
}

fn failure(error: Failure, code: ErrorCode) {
    assert_eq!(error.error.code, code);
    let result = serde_json::to_value(Receipt::Failed(error)).unwrap();
    assert_eq!(result["ok"], false);
    for key in [
        "scene_profile",
        "producer_commit",
        "roots",
        "scene_sha256",
        "saved_location",
        "counts",
    ] {
        assert!(
            result.get(key).is_none(),
            "Failure must not adopt or validate {key}"
        );
    }
}

/// The scene model reads polygon scenes, but consumers of this fixed profile do not.
#[test]
fn fields_outside_the_triangle_profile_stay_invalid() {
    let identity =
        json!({"translation":[0,0,0],"euler":[0,0,0],"quaternion_wxyz":[1,0,0,0],"scale":[1,1,1]});
    for (path, field, value) in [
        ("", "object_context", json!({})),
        ("", "authoring_context", Value::Null),
        ("/mesh_assets/mesh", "edges", json!({})),
        ("/mesh_assets/mesh", "smooth_triangles", json!(["face"])),
        (
            "/mesh_assets/mesh/triangles/face",
            "corner_colors",
            Value::Null,
        ),
        ("/entities/part/transform", "precision", json!("f64")),
        ("/entities/part/transform", "delta", identity),
        (
            "/entities/part/transform",
            "rotation",
            json!({"kind":"euler","angles":[0,0,0]}),
        ),
    ] {
        let mut source = scene();
        source.pointer_mut(path).unwrap()[field] = value;
        let error = validate(&source, |_| {}).unwrap_err();
        assert!(error.error.message.contains(field), "{:?}", error.error);
        failure(error, ErrorCode::InvalidScene);
    }
}

#[test]
fn preserves_source_bytes_signed_zero_unused_vertices_and_all_slots() {
    let mut source = scene();
    source["revision"] = json!(u64::MAX);
    let bytes = serde_json::to_vec(&source).unwrap();
    let manifest = serde_json::to_vec(&manifest(&bytes)).unwrap();
    let package = validate_bytes(&manifest, &sha256(&manifest), &bytes).unwrap();
    assert_eq!(package.scene_bytes, bytes);
    assert_eq!(package.manifest_bytes, manifest);
    assert_eq!(
        package.counts,
        Counts {
            entities: 2,
            mesh_assets: 1,
            vertices: 4,
            triangles: 1,
            polygons: 0,
            edges: 0,
            materials: 2
        }
    );
    let decoded: crate::scene::Scene = serde_json::from_slice(&package.scene_bytes).unwrap();
    assert_eq!(decoded.revision, u64::MAX);
    assert_eq!(
        decoded.entities["root"].transform.translation[1].to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(
        decoded.mesh_assets["mesh"].get().unwrap().vertices["unused"][0].to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(
        decoded.mesh_assets["mesh"].get().unwrap().vertices["unused"][1].to_bits(),
        1.0000000000000002f64.to_bits()
    );
    assert_eq!(
        decoded.mesh_assets["mesh"].get().unwrap().triangles["face"].corner_normals,
        None
    );
}

#[test]
fn multiple_roots_share_resources_and_keep_manifest_order() {
    let mut source = scene();
    let mut extra = source["entities"]["part"].clone();
    extra["parent"] = Value::Null;
    source["entities"]["other"] = extra;
    let package = validate(&source, |m| m["roots"] = json!(["other", "root"])).unwrap();
    assert_eq!(package.manifest.roots, ["other", "root"]);
    assert_eq!(package.counts.entities, 3);
    assert_eq!(package.counts.mesh_assets, 1);
}

#[test]
fn manifest_hash_binds_units_and_roots_before_source_validation() {
    let source = serde_json::to_vec(&scene()).unwrap();
    let original = manifest(&source);
    let original_bytes = serde_json::to_vec(&original).unwrap();
    for (key, value) in [("meters_per_unit", json!(2)), ("roots", json!(["other"]))] {
        let mut changed = original.clone();
        changed[key] = value;
        let bytes = serde_json::to_vec(&changed).unwrap();
        let error = validate_bytes(
            &bytes,
            &sha256(&original_bytes),
            b"source must not be parsed",
        )
        .unwrap_err();
        assert_eq!(error.error.stage, Stage::ManifestHash);
        assert!(error.observed_scene_sha256.is_none());
        failure(error, ErrorCode::HashMismatch);
    }
}

#[test]
fn manifest_parse_and_duplicate_keys_never_claim_validated_data() {
    for bytes in [
        b"not json".as_slice(),
        br#"{"manifest_schema_version":1,"manifest_schema_version":1}"#.as_slice(),
    ] {
        let error = validate_bytes(bytes, &sha256(bytes), b"unread").unwrap_err();
        assert!(error.observed_scene_sha256.is_none());
        failure(error, ErrorCode::InvalidManifest);
    }
}

#[test]
fn rejects_version_profile_producer_units_and_path_substitution() {
    for (key, value, code) in [
        (
            "manifest_schema_version",
            json!(2),
            ErrorCode::UnsupportedSchema,
        ),
        (
            "scene_schema_version",
            json!(2),
            ErrorCode::UnsupportedSchema,
        ),
        (
            "scene_profile",
            json!("formora-d25"),
            ErrorCode::UnsupportedProfile,
        ),
        (
            "producer_commit",
            json!("d25a2a7ed7c16fa8d61f70e9c2f65926e962303d"),
            ErrorCode::UnsupportedProducer,
        ),
        (
            "producer_commit",
            json!("bb025ce17432ba0419008d0cd794222127e7ff92"),
            ErrorCode::UnsupportedProducer,
        ),
        ("meters_per_unit", json!(0.5), ErrorCode::UnsupportedUnits),
        ("up_axis", json!("Y"), ErrorCode::UnsupportedUnits),
        (
            "coordinate_system",
            json!("left_handed"),
            ErrorCode::UnsupportedUnits,
        ),
        (
            "scene_file",
            json!("../outside.json"),
            ErrorCode::InvalidManifest,
        ),
        (
            "scene_file",
            json!("/absolute.json"),
            ErrorCode::InvalidManifest,
        ),
        ("unknown_field", json!(true), ErrorCode::InvalidManifest),
    ] {
        failure(validate(&scene(), |m| m[key] = value).unwrap_err(), code);
    }
}

#[test]
fn rejects_scene_hash_change_without_trusting_scene_values() {
    let source = serde_json::to_vec(&scene()).unwrap();
    let bytes = serde_json::to_vec(&manifest(&source)).unwrap();
    failure(
        validate_bytes(&bytes, &sha256(&bytes), b"different bytes").unwrap_err(),
        ErrorCode::HashMismatch,
    );
}

#[test]
fn rejects_invalid_roots_extra_entities_and_unused_resources() {
    for roots in [
        json!([]),
        json!(["root", "root"]),
        json!(["missing"]),
        json!(["part"]),
    ] {
        failure(
            validate(&scene(), |m| m["roots"] = roots).unwrap_err(),
            ErrorCode::InvalidRoots,
        );
    }
    let mut source = scene();
    source["entities"]["unselected"] = source["entities"]["root"].clone();
    failure(
        validate(&source, |_| {}).unwrap_err(),
        ErrorCode::ClosureMismatch,
    );
    let mut source = scene();
    source["mesh_assets"]["unused"] = source["mesh_assets"]["mesh"].clone();
    failure(
        validate(&source, |_| {}).unwrap_err(),
        ErrorCode::ClosureMismatch,
    );
    let mut source = scene();
    source["materials"]["unused"] = source["materials"]["mat"].clone();
    failure(
        validate(&source, |_| {}).unwrap_err(),
        ErrorCode::ClosureMismatch,
    );
}

#[test]
fn rejects_missing_references_and_cyclic_hierarchy() {
    for source in [
        {
            let mut s = scene();
            s["entities"]["part"]["content"]["geometry"]["id"] = json!("missing");
            s
        },
        {
            let mut s = scene();
            s["entities"]["part"]["content"]["material"] = json!("missing");
            s
        },
        {
            let mut s = scene();
            s["entities"]["root"]["parent"] = json!("part");
            s
        },
        {
            let mut s = scene();
            s["mesh_assets"]["mesh"]["triangles"]["face"]["vertices"] =
                json!(["a", "b", "missing"]);
            s
        },
    ] {
        failure(
            validate(&source, |_| {}).unwrap_err(),
            ErrorCode::InvalidScene,
        );
    }
}

#[test]
fn rejects_d25_attributes_instead_of_dropping_them() {
    for source in [
        {
            let mut s = scene();
            s["mesh_assets"]["mesh"]["triangles"]["face"]["corner_colors"] =
                json!([[1, 0, 0, 1], [1, 0, 0, 1], [1, 0, 0, 1]]);
            s
        },
        {
            let mut s = scene();
            s["mesh_assets"]["mesh"]["polygons"] = json!({});
            s
        },
        {
            let mut s = scene();
            s["authoring_context"] = Value::Null;
            s
        },
    ] {
        failure(
            validate(&source, |_| {}).unwrap_err(),
            ErrorCode::InvalidScene,
        );
    }
}

#[test]
fn rejects_scene_state_and_non_asset_geometry() {
    let mut source = scene();
    source["annotations"] =
        json!([{"entity":"root","position":[0,0,0],"text":"keep this, never drop it"}]);
    failure(
        validate(&source, |_| {}).unwrap_err(),
        ErrorCode::UnsupportedSceneState,
    );
    let mut source = scene();
    source["time_seconds"] = json!(1);
    failure(
        validate(&source, |_| {}).unwrap_err(),
        ErrorCode::UnsupportedSceneState,
    );
    let mut source = scene();
    source["entities"]["part"]["content"]["geometry"] = json!({"kind":"cube","size":[1,1,1]});
    failure(
        validate(&source, |_| {}).unwrap_err(),
        ErrorCode::UnsupportedFeature,
    );
}

#[test]
fn checks_capabilities_against_actual_corner_data() {
    let mut source = scene();
    source["mesh_assets"]["mesh"]["triangles"]["face"]["uv_layers"] =
        json!({"uv":[[0,0],[1,0],[0,1]]});
    source["mesh_assets"]["mesh"]["triangles"]["face"]["corner_normals"] =
        json!([[0, 0, 1], [0, 0, 1], [0, 0, 1]]);
    failure(
        validate(&source, |_| {}).unwrap_err(),
        ErrorCode::UnsupportedFeature,
    );
    let good = validate(&source, |m| {
        m["capabilities"] = json!([
            "triangle_meshes",
            "hierarchy",
            "corner_uvs",
            "corner_normals",
            "solid_color_materials"
        ])
    })
    .unwrap();
    assert_eq!(good.scene_bytes, serde_json::to_vec(&source).unwrap());
    failure(
        validate(&scene(), |m| {
            m["capabilities"] = json!([
                "triangle_meshes",
                "hierarchy",
                "hierarchy",
                "solid_color_materials"
            ])
        })
        .unwrap_err(),
        ErrorCode::InvalidManifest,
    );
    failure(
        validate(&scene(), |m| {
            m["capabilities"] = json!(["triangle_meshes", "textures"])
        })
        .unwrap_err(),
        ErrorCode::InvalidManifest,
    );
}

#[test]
fn optional_display_export_is_explicitly_unimplemented() {
    failure(validate(&scene(),|m|m["display_exports"]=json!([{"format":"usda","relative_path":"model.usda","sha256":"0".repeat(64),"scope":"static"}])).unwrap_err(),ErrorCode::UnsupportedFeature);
}

#[test]
fn failure_receipt_type_cannot_contain_validated_success_fields() {
    let error = Failure::new(ErrorCode::ManifestMissing, Stage::ReadManifest, "missing");
    let mut value = serde_json::to_value(Receipt::Failed(error)).unwrap();
    value["scene_profile"] = json!(PROFILE);
    assert!(serde_json::from_value::<Receipt>(value).is_err());
    assert!(serde_json::from_str::<Flag<true>>("false").is_err());
    assert!(serde_json::from_str::<Flag<false>>("true").is_err());
}

#[test]
fn contract_schema_export() {
    let schemas = schemas();
    assert_eq!(
        schemas["manifest"]["properties"]["scene_file"]["const"],
        "model.scene.json"
    );
    println!("SCHEMAS_BEGIN{}SCHEMAS_END", schemas);
}

#[test]
fn schema_snapshots_match_the_public_contract() {
    let schemas = schemas();
    for (key, bytes) in [
        (
            "manifest",
            include_str!("../../../../schemas/model-package/manifest.schema.json"),
        ),
        (
            "import_request",
            include_str!("../../../../schemas/model-package/import-request.schema.json"),
        ),
        (
            "receipt",
            include_str!("../../../../schemas/model-package/receipt.schema.json"),
        ),
    ] {
        assert_eq!(
            schemas[key],
            serde_json::from_str::<Value>(bytes).unwrap(),
            "Schema changes need an explicit contract update: {key}"
        );
    }
}

#[test]
fn receipt_is_ok_reports_both_variants_and_storage_rejects_bad_inputs() {
    let failed = Receipt::Failed(Failure::new(
        ErrorCode::InvalidRequest,
        Stage::Request,
        "bad",
    ));
    assert!(!failed.is_ok());

    let dir = std::env::temp_dir().join(format!("formora-mp-storage-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Empty paths
    let empty = import(ImportRequest {
        manifest: std::path::PathBuf::new(),
        expected_manifest_sha256: "0".repeat(64),
        output: dir.join("out"),
    });
    assert!(!empty.is_ok());
    match empty {
        Receipt::Failed(f) => assert_eq!(f.error.code, ErrorCode::InvalidRequest),
        _ => panic!(),
    }

    // Manifest is a directory (not a regular file)
    let bad_manifest = dir.join("dir_manifest");
    std::fs::create_dir(&bad_manifest).unwrap();
    match import(ImportRequest {
        manifest: bad_manifest,
        expected_manifest_sha256: "0".repeat(64),
        output: dir.join("out2"),
    }) {
        Receipt::Failed(f) => {
            assert_eq!(f.error.code, ErrorCode::IoError);
            assert_eq!(f.error.stage, Stage::ReadManifest);
        }
        _ => panic!(),
    }

    // Valid manifest, but model.scene.json is a directory
    let source = serde_json::to_vec(&scene()).unwrap();
    let mbytes = serde_json::to_vec(&manifest(&source)).unwrap();
    let mhash = sha256(&mbytes);
    let mpath = dir.join("manifest.json");
    std::fs::write(&mpath, &mbytes).unwrap();
    std::fs::create_dir(dir.join("model.scene.json")).unwrap();
    match import(ImportRequest {
        manifest: mpath.clone(),
        expected_manifest_sha256: mhash.clone(),
        output: dir.join("out3"),
    }) {
        Receipt::Failed(f) => {
            assert_eq!(f.error.code, ErrorCode::IoError);
            assert_eq!(f.error.stage, Stage::ReadScene);
            assert_eq!(f.observed_manifest_sha256.as_deref(), Some(mhash.as_str()));
        }
        _ => panic!(),
    }

    // Valid import returns is_ok() == true
    std::fs::remove_dir(dir.join("model.scene.json")).unwrap();
    std::fs::write(dir.join("model.scene.json"), &source).unwrap();
    let ok = import(ImportRequest {
        manifest: mpath,
        expected_manifest_sha256: mhash,
        output: dir.join("out4"),
    });
    assert!(ok.is_ok());

    let _ = std::fs::remove_dir_all(&dir);
}

fn d25_scene() -> Value {
    json!({
        "schema_version": 1,
        "revision": 7,
        "time_seconds": -0.0,
        "entities": {
            "root": {
                "name": "d25 root",
                "parent": null,
                "transform": {
                    "translation": [-0.0, 1.0000000000000002, 0.0],
                    "rotation": {"kind": "euler", "angles": [0.0, 0.0, 0.5]},
                    "scale": [1.0, 1.0, 1.0]
                },
                "content": {"kind": "empty"}
            },
            "part": {
                "name": "d25 mesh part",
                "parent": "root",
                "transform": {
                    "translation": [0.0, 0.0, 0.0],
                    "rotation": [0.0, 0.0, 0.0, 1.0],
                    "scale": [1.0, 1.0, 1.0]
                },
                "content": {"kind": "mesh", "geometry": {"kind": "asset", "id": "mesh"}, "material": "mat_primary"}
            }
        },
        "mesh_assets": {
            "mesh": {
                "vertices": {
                    "v0": [0.0, 0.0, 0.0],
                    "v1": [1.0, 0.0, 0.0],
                    "v2": [1.0, 1.0, 0.0],
                    "v3": [0.0, 1.0, 0.0],
                    "v4": [-0.0, 2.0, 0.0],
                    "isolated": [3.0, 4.0, 5.0]
                },
                "triangles": {},
                "edges": {
                    "e0": ["v0", "v1"],
                    "e1": ["v1", "v2"],
                    "e2": ["v2", "v3"],
                    "e3": ["v3", "v0"],
                    "loose": ["v3", "v4"]
                },
                "polygons": {
                    "quad": {
                        "vertices": ["v0", "v1", "v2", "v3"],
                        "uv_layers": {
                            "uv0": [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]
                        },
                        "corner_normals": [
                            [0.0, 0.0, 1.0],
                            [0.0, 0.0, 1.0],
                            [0.0, 0.0, 1.0],
                            [0.0, 0.0, 1.0]
                        ],
                        "corner_colors": [
                            [1.0, 0.0, 0.0, 1.0],
                            [0.0, 1.0, 0.0, 1.0],
                            [0.0, 0.0, 1.0, 1.0],
                            [1.0, 1.0, 1.0, 0.5]
                        ],
                        "normal": [0.0, 0.0, 1.0],
                        "smooth": true,
                        "material_slot": 0
                    }
                },
                "uv_layout": {"layers": ["uv0"], "active": "uv0"},
                "material_slots": ["mat_primary", "mat_unused_slot", null]
            }
        },
        "materials": {
            "mat_primary": {"base_color": [0.2, 0.4, 0.6, 1.0], "roughness": 0.5, "metallic": 0.0},
            "mat_unused_slot": {"base_color": [0.8, 0.2, 0.1, 1.0], "roughness": 0.3, "metallic": 0.2}
        },
        "doors": {},
        "active_camera": null,
        "annotations": []
    })
}

fn d25_manifest(scene_bytes: &[u8]) -> Value {
    json!({
        "manifest_schema_version": 1,
        "scene_file": "model.scene.json",
        "scene_sha256": sha256(scene_bytes),
        "scene_schema_version": 1,
        "scene_profile": "formora-static-d25-v1",
        "producer_commit": "d25a2a7ed7c16fa8d61f70e9c2f65926e962303d",
        "roots": ["root"],
        "meters_per_unit": 1.0,
        "up_axis": "Z",
        "coordinate_system": "right_handed",
        "capabilities": [
            "polygon_meshes",
            "loose_edges",
            "hierarchy",
            "corner_uvs",
            "corner_normals",
            "corner_colors",
            "smooth_shading",
            "solid_color_materials"
        ],
        "display_exports": []
    })
}

fn validate_d25(
    scene: &Value,
    change: impl FnOnce(&mut Value),
) -> Result<PreparedPackage, Failure> {
    let source = serde_json::to_vec(scene).unwrap();
    let mut m = d25_manifest(&source);
    change(&mut m);
    let bytes = serde_json::to_vec(&m).unwrap();
    validate_bytes(&bytes, &sha256(&bytes), &source)
}

#[test]
fn d25_preserves_polygons_edges_corner_colors_isolated_vertices_and_unused_slots() {
    let source = d25_scene();
    let package = validate_d25(&source, |_| {}).unwrap();
    let source_bytes = serde_json::to_vec(&source).unwrap();
    assert_eq!(package.scene_bytes, source_bytes);
    assert_eq!(package.manifest.scene_profile, "formora-static-d25-v1");
    assert_eq!(
        package.manifest.producer_commit,
        "d25a2a7ed7c16fa8d61f70e9c2f65926e962303d"
    );
    assert_eq!(package.counts.entities, 2);
    assert_eq!(package.counts.mesh_assets, 1);
    assert_eq!(package.counts.vertices, 6);
    assert_eq!(package.counts.triangles, 0);
    let counts_json = serde_json::to_value(&package.counts).unwrap();
    assert_eq!(counts_json["polygons"], 1);
    assert_eq!(counts_json["edges"], 5);
    assert_eq!(package.counts.materials, 2);

    let decoded: crate::scene::Scene = serde_json::from_slice(&package.scene_bytes).unwrap();
    let mesh = decoded.mesh_assets["mesh"].get().unwrap();
    assert!(mesh.vertices.contains_key("isolated"));
    assert_eq!(mesh.material_slots.len(), 3);
    assert_eq!(mesh.material_slots[1].as_deref(), Some("mat_unused_slot"));
    assert_eq!(mesh.edges.len(), 5);
    assert_eq!(mesh.polygons["quad"].vertices.len(), 4);
    assert!(mesh.polygons["quad"].corner_colors.is_some());
}

#[test]
fn d25_rejects_wrong_producer_units_and_scene_hash() {
    failure(
        validate_d25(&d25_scene(), |m| {
            m["producer_commit"] = json!("5761e683b01bb82e5efc3cfc931e40a3cc55a8c2");
        })
        .unwrap_err(),
        ErrorCode::UnsupportedProducer,
    );
    failure(
        validate_d25(&d25_scene(), |m| {
            m["meters_per_unit"] = json!(0.01);
        })
        .unwrap_err(),
        ErrorCode::UnsupportedUnits,
    );
    failure(
        validate_d25(&d25_scene(), |m| {
            m["up_axis"] = json!("Y");
        })
        .unwrap_err(),
        ErrorCode::UnsupportedUnits,
    );
    let source = serde_json::to_vec(&d25_scene()).unwrap();
    let mbytes = serde_json::to_vec(&d25_manifest(&source)).unwrap();
    failure(
        validate_bytes(&mbytes, &sha256(&mbytes), b"tampered").unwrap_err(),
        ErrorCode::HashMismatch,
    );
}

#[test]
fn d25_rejects_closure_mismatch_invalid_corner_data_and_scene_state() {
    let mut extra_entity = d25_scene();
    extra_entity["entities"]["orphan"] = extra_entity["entities"]["root"].clone();
    failure(
        validate_d25(&extra_entity, |_| {}).unwrap_err(),
        ErrorCode::ClosureMismatch,
    );

    let mut bad_corner_color = d25_scene();
    bad_corner_color["mesh_assets"]["mesh"]["polygons"]["quad"]["corner_colors"][0][0] = json!(1.5);
    failure(
        validate_d25(&bad_corner_color, |_| {}).unwrap_err(),
        ErrorCode::InvalidScene,
    );

    let mut bad_normal = d25_scene();
    bad_normal["mesh_assets"]["mesh"]["polygons"]["quad"]["corner_normals"][0] =
        json!([2.0, 0.0, 0.0]);
    failure(
        validate_d25(&bad_normal, |_| {}).unwrap_err(),
        ErrorCode::InvalidScene,
    );

    let mut with_context = d25_scene();
    with_context["authoring_context"] = json!({"mode": "edit"});
    failure(
        validate_d25(&with_context, |_| {}).unwrap_err(),
        ErrorCode::InvalidScene,
    );

    let mut with_time = d25_scene();
    with_time["time_seconds"] = json!(1.0);
    failure(
        validate_d25(&with_time, |_| {}).unwrap_err(),
        ErrorCode::UnsupportedSceneState,
    );
}

#[test]
fn d25_triangle_sides_in_edges_are_not_classified_as_loose_edges() {
    let source = json!({
        "schema_version": 1,
        "revision": 1,
        "time_seconds": 0.0,
        "entities": {
            "root": {
                "name": "tri root",
                "parent": null,
                "transform": {
                    "translation": [0.0, 0.0, 0.0],
                    "rotation": [0.0, 0.0, 0.0, 1.0],
                    "scale": [1.0, 1.0, 1.0]
                },
                "content": {"kind": "mesh", "geometry": {"kind": "asset", "id": "mesh"}, "material": null}
            }
        },
        "mesh_assets": {
            "mesh": {
                "vertices": {
                    "a": [0.0, 0.0, 0.0],
                    "b": [1.0, 0.0, 0.0],
                    "c": [0.0, 1.0, 0.0]
                },
                "triangles": {
                    "t0": {
                        "vertices": ["a", "b", "c"],
                        "uv_layers": {},
                        "corner_normals": null,
                        "corner_colors": [[1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]],
                        "material_slot": null
                    }
                },
                "edges": {
                    "e0": ["a", "b"],
                    "e1": ["b", "c"],
                    "e2": ["c", "a"]
                },
                "material_slots": []
            }
        },
        "materials": {},
        "doors": {},
        "active_camera": null,
        "annotations": []
    });
    let package = validate_d25(&source, |m| {
        m["capabilities"] = json!(["triangle_meshes", "corner_colors"]);
    })
    .unwrap();
    assert_eq!(package.counts.triangles, 1);
    assert_eq!(package.counts.edges, 3);
}
