use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const SOURCE: &[u8] = include_bytes!("../../../../tests/fixtures/texture/uv_panel.scene.json");
const PNG: &[u8] = include_bytes!("../../../../tests/fixtures/texture/four-colors.png");
const PROJECT: &[u8] = include_bytes!("../../../../tests/fixtures/texture/project.json");

#[test]
fn original_ashfall_fixture_manifest_and_all_seven_resources_remain_fixed() {
    let manifest = include_bytes!("../../../../tests/fixtures/texture/manifest.json");
    assert_eq!(
        sha256(manifest),
        "5e61b47734aa27c01dd61bf93a8897746c4e9fc964d0b2ce42ed12b985d71f6a"
    );
    let parsed: Value = serde_json::from_slice(manifest).unwrap();
    for (name, bytes) in [
        ("uv_panel.scene.json", SOURCE),
        ("four-colors.png", PNG),
        (
            "uv-requirements.json",
            include_bytes!("../../../../tests/fixtures/texture/uv-requirements.json").as_slice(),
        ),
        (
            "rig-requirements.json",
            include_bytes!("../../../../tests/fixtures/texture/rig-requirements.json").as_slice(),
        ),
        (
            "two_bone_limb.scene.json",
            include_bytes!("../../../../tests/fixtures/texture/two_bone_limb.scene.json")
                .as_slice(),
        ),
        (
            ".uv_panel.scene.json.formora.lock",
            include_bytes!("../../../../tests/fixtures/texture/.uv_panel.scene.json.formora.lock")
                .as_slice(),
        ),
        (
            ".two_bone_limb.scene.json.formora.lock",
            include_bytes!(
                "../../../../tests/fixtures/texture/.two_bone_limb.scene.json.formora.lock"
            )
            .as_slice(),
        ),
    ] {
        assert_eq!(
            sha256(bytes),
            parsed["files"][name].as_str().unwrap(),
            "{name}"
        );
    }
}

fn files() -> BTreeMap<String, Vec<u8>> {
    BTreeMap::from([
        ("uv_panel.scene.json".into(), SOURCE.to_vec()),
        ("four-colors.png".into(), PNG.to_vec()),
    ])
}
fn query(uv: [f64; 2]) -> Query {
    Query {
        entity: "mesh".into(),
        face: Face::Polygon { id: "p0001".into() },
        uv,
    }
}
fn changed(
    source_change: impl FnOnce(&mut Value),
    project_change: impl FnOnce(&mut Value),
) -> Result<PreparedProject, Failure> {
    let mut source: Value = serde_json::from_slice(SOURCE).unwrap();
    source_change(&mut source);
    let bytes = serde_json::to_vec(&source).unwrap();
    let mut f = files();
    f.insert("uv_panel.scene.json".into(), bytes.clone());
    let mut project: Value = serde_json::from_slice(PROJECT).unwrap();
    project["scene"]["sha256"] = json!(sha256(&bytes));
    project_change(&mut project);
    let bytes = serde_json::to_vec(&project).unwrap();
    validate_bytes(&bytes, &sha256(&bytes), &f)
}
fn code(result: Result<PreparedProject, Failure>, expected: ErrorCode) {
    match result {
        Ok(_) => panic!("Unexpected success"),
        Err(e) => {
            assert_eq!(e.code, expected);
            let value = serde_json::to_value(Receipt::Failure(e)).unwrap();
            for k in [
                "project_profile",
                "scene_profile",
                "producer_commit",
                "roots",
                "images",
                "samples",
                "saved_location",
            ] {
                assert!(value.get(k).is_none());
            }
        }
    }
}

#[test]
fn original_polygon_panel_and_png_are_preserved_exactly() {
    let p = validate_bytes(PROJECT, &sha256(PROJECT), &files()).unwrap();
    assert_eq!(p.project_bytes(), PROJECT);
    assert_eq!(p.resource_bytes("uv_panel.scene.json"), Some(SOURCE));
    assert_eq!(p.resource_bytes("four-colors.png"), Some(PNG));
    assert_eq!(
        p.scene.mesh_assets["mesh_mesh"]
            .get()
            .unwrap()
            .polygons
            .len(),
        6
    );
    assert!(
        p.scene.mesh_assets["mesh_mesh"]
            .get()
            .unwrap()
            .triangles
            .is_empty()
    );
    assert!(
        p.scene.mesh_assets["mesh_mesh"]
            .get()
            .unwrap()
            .uv_layout
            .is_some()
    );
    assert!(
        p.scene.mesh_assets["mesh_mesh"]
            .get()
            .unwrap()
            .recipe
            .is_none()
    );
    assert_eq!(p.inspect().polygons, 6);
    assert_eq!(p.inspect().images["four"].width, 4);
}

#[test]
fn quadrants_origin_endpoints_and_clamp_have_exact_rgb8_results() {
    let p = validate_bytes(PROJECT, &sha256(PROJECT), &files()).unwrap();
    let uv = [
        [0.25, 0.25],
        [0.75, 0.25],
        [0.25, 0.75],
        [0.75, 0.75],
        [0.0, 0.0],
        [1.0, 1.0],
        [-2.0, 2.0],
    ];
    let result = p.samples(&uv.map(query)).unwrap();
    let actual: Vec<_> = result.samples.iter().map(|s| s.rgba8).collect();
    assert_eq!(
        actual,
        [
            [0, 0, 255, 255],
            [255, 255, 0, 255],
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [0, 255, 0, 255],
            [255, 0, 0, 255]
        ]
    );
    assert_eq!(result.samples[0].texel, [1, 3]);
    assert_eq!(result.samples[2].texel, [1, 1]);
}

#[test]
fn middle_gray_proves_srgb_transfer_not_only_saturated_endpoints() {
    let image = image::Image {
        width: 1,
        height: 1,
        pixels: vec![128, 128, 128],
    };
    let texel = image.sample([0.5, 0.5]).unwrap();
    assert_eq!(texel.rgba8, [128, 128, 128, 255]);
    for x in &texel.linear_rgba[..3] {
        assert!((x - 0.21586050011389926).abs() <= 1e-12);
    }
    assert_eq!(texel.linear_rgba[3], 1.0);
}

#[test]
fn descriptor_hash_binds_path_profile_and_bindings_before_resources() {
    let mut p: Value = serde_json::from_slice(PROJECT).unwrap();
    p["bindings"]["fixture_white"]["uv_layer"] = json!("other");
    let bytes = serde_json::to_vec(&p).unwrap();
    let error = match validate_bytes(&bytes, &sha256(PROJECT), &BTreeMap::new()) {
        Err(e) => e,
        Ok(_) => panic!(),
    };
    assert_eq!(error.code, ErrorCode::HashMismatch);
    assert_eq!(error.stage, "project_hash");
}

#[test]
fn missing_images_and_hash_changes_are_explicit_failures() {
    let mut f = files();
    f.remove("four-colors.png");
    code(
        validate_bytes(PROJECT, &sha256(PROJECT), &f),
        ErrorCode::ImageMissing,
    );
    let mut f = files();
    f.insert("four-colors.png".into(), b"changed".to_vec());
    code(
        validate_bytes(PROJECT, &sha256(PROJECT), &f),
        ErrorCode::HashMismatch,
    );
    let mut f = files();
    f.insert("uv_panel.scene.json".into(), b"changed".to_vec());
    code(
        validate_bytes(PROJECT, &sha256(PROJECT), &f),
        ErrorCode::HashMismatch,
    );
}

#[test]
fn missing_named_uv_does_not_generate_or_fallback() {
    code(
        changed(
            |s| {
                s["mesh_assets"]["mesh_mesh"]["polygons"]["p0001"]["uv_layers"] = json!({});
            },
            |_| {},
        ),
        ErrorCode::MissingUv,
    );
    code(
        changed(
            |_| {},
            |p| p["bindings"]["fixture_white"]["uv_layer"] = json!("missing"),
        ),
        ErrorCode::MissingUv,
    );
}

#[test]
fn native_validation_rejects_bad_corner_count_and_references() {
    code(
        changed(
            |s| {
                s["mesh_assets"]["mesh_mesh"]["polygons"]["p0001"]["uv_layers"]["uv0"] =
                    json!([[0, 0]])
            },
            |_| {},
        ),
        ErrorCode::InvalidScene,
    );
    code(
        changed(
            |s| {
                s["mesh_assets"]["mesh_mesh"]["polygons"]["p0001"]["vertices"][0] = json!("missing")
            },
            |_| {},
        ),
        ErrorCode::InvalidScene,
    );
    code(
        changed(|s| s["unknown_field"] = json!(true), |_| {}),
        ErrorCode::InvalidScene,
    );
}

#[test]
fn complete_closure_rejects_extra_entity_asset_or_material() {
    for which in ["entity", "mesh", "material"] {
        code(
            changed(
                |s| match which {
                    "entity" => s["entities"]["extra"] = s["entities"]["uv_panel"].clone(),
                    "mesh" => s["mesh_assets"]["extra"] = s["mesh_assets"]["mesh_mesh"].clone(),
                    _ => s["materials"]["extra"] = s["materials"]["fixture_white"].clone(),
                },
                |_| {},
            ),
            ErrorCode::ClosureMismatch,
        );
    }
}

#[test]
fn v2_preserves_valid_unused_native_materials_without_changing_v1() {
    let add_palette =
        |s: &mut Value| s["materials"]["palette_only"] = s["materials"]["fixture_white"].clone();
    code(changed(add_palette, |_| {}), ErrorCode::ClosureMismatch);
    let p = changed(add_palette, |p| {
        p["scene_profile"] = json!(SOURCE_PROFILE_V2)
    })
    .unwrap();
    assert_eq!(p.scene.materials.len(), 2);
    assert!(p.scene.materials.contains_key("palette_only"));
    assert_eq!(p.inspect().scene_profile, SOURCE_PROFILE_V2);
    assert_eq!(
        p.samples(&[query([0.25, 0.25])]).unwrap().samples[0].rgba8,
        [0, 0, 255, 255]
    );
    let raw: Value =
        serde_json::from_slice(p.resource_bytes("uv_panel.scene.json").unwrap()).unwrap();
    assert_eq!(
        raw["materials"]["palette_only"],
        raw["materials"]["fixture_white"]
    );
}

#[test]
fn v2_still_checks_unused_native_values_and_all_material_references() {
    code(
        changed(
            |s| {
                s["materials"]["unused_bad"] = s["materials"]["fixture_white"].clone();
                s["materials"]["unused_bad"]["roughness"] = json!(2);
            },
            |p| p["scene_profile"] = json!(SOURCE_PROFILE_V2),
        ),
        ErrorCode::InvalidScene,
    );
    code(
        changed(
            |s| s["mesh_assets"]["mesh_mesh"]["material_slots"] = json!(["missing_material"]),
            |p| p["scene_profile"] = json!(SOURCE_PROFILE_V2),
        ),
        ErrorCode::InvalidScene,
    );
}

#[test]
fn v2_native_palette_does_not_allow_unused_images_or_unused_texture_bindings() {
    code(
        changed(
            |_| {},
            |p| {
                p["scene_profile"] = json!(SOURCE_PROFILE_V2);
                p["images"]["unused_image"] = p["images"]["four"].clone();
                p["images"]["unused_image"]["path"] = json!("unused.png");
            },
        ),
        ErrorCode::ClosureMismatch,
    );
    code(
        changed(
            |s| s["materials"]["unused_material"] = s["materials"]["fixture_white"].clone(),
            |p| {
                p["scene_profile"] = json!(SOURCE_PROFILE_V2);
                p["bindings"]["unused_material"] = p["bindings"]["fixture_white"].clone();
            },
        ),
        ErrorCode::InvalidBinding,
    );
}

#[test]
fn unchanged_original_crate_and_survivor_load_with_their_complete_palettes() {
    for (descriptor, source, name, hash, material_count, entity, face) in [
        (
            include_bytes!("../../../../tests/fixtures/texture/crate.project.json").as_slice(),
            include_bytes!("../../../../tests/fixtures/texture/palette/crate.scene.json")
                .as_slice(),
            "palette/crate.scene.json",
            "1d486c74d3587046232183476c78248294cdc14343997e9f3e0f144cccccb428",
            20,
            "crate_coarse_grain_0",
            "p000000",
        ),
        (
            include_bytes!("../../../../tests/fixtures/texture/survivor.project.json").as_slice(),
            include_bytes!("../../../../tests/fixtures/texture/palette/survivor.scene.json")
                .as_slice(),
            "palette/survivor.scene.json",
            "27be95cda012822751a43a1410dc52431be2919494a755beab3c26d593c3a0a2",
            26,
            "s4_ear_-1",
            "p0000",
        ),
    ] {
        assert_eq!(sha256(source), hash);
        let f = BTreeMap::from([
            (name.into(), source.to_vec()),
            ("four-colors.png".into(), PNG.to_vec()),
        ]);
        let p = validate_bytes(descriptor, &sha256(descriptor), &f).unwrap();
        assert_eq!(p.resource_bytes(name), Some(source));
        assert_eq!(p.scene.materials.len(), material_count);
        assert!(p.scene.materials.contains_key("stone_ochre"));
        let q = Query {
            entity: entity.into(),
            face: Face::Polygon { id: face.into() },
            uv: [0.25, 0.25],
        };
        assert_eq!(p.samples(&[q]).unwrap().samples[0].rgba8, [0, 0, 255, 255]);
    }
}

#[test]
fn palette_profile_does_not_accept_unknown_d25_native_fields() {
    code(
        changed(
            |s| s["mesh_assets"]["mesh_mesh"]["polygons"]["p0001"]["corner_colors"] = json!([]),
            |p| p["scene_profile"] = json!(SOURCE_PROFILE_V2),
        ),
        ErrorCode::InvalidScene,
    );
}

#[test]
fn producer_profile_and_sampling_declarations_are_not_guessed() {
    // The producer and the profile of model packages are valid, but not here.
    code(
        changed(
            |_| {},
            |p| p["producer_commit"] = json!("5761e683b01bb82e5efc3cfc931e40a3cc55a8c2"),
        ),
        ErrorCode::UnsupportedProducer,
    );
    code(
        changed(
            |_| {},
            |p| p["scene_profile"] = json!("formora-static-triangles-main-v1"),
        ),
        ErrorCode::UnsupportedProfile,
    );
    for (map, key, value) in [
        ("images", "color_space", "linear"),
        ("bindings", "filter", "bilinear"),
        ("bindings", "address_mode", "repeat"),
    ] {
        let id = if map == "images" {
            "four"
        } else {
            "fixture_white"
        };
        let expected = if map == "images" {
            ErrorCode::InvalidProject
        } else {
            ErrorCode::InvalidBinding
        };
        code(
            changed(|_| {}, |p| p[map][id][key] = json!(value)),
            expected,
        );
    }
}

#[test]
fn portable_paths_reject_absolute_traversal_windows_forms_and_reserved_descriptor() {
    for name in [
        "",
        "/tmp/x",
        "../x",
        "x/../y",
        "x/./y",
        "x//y",
        "C:/x",
        "C:\\x",
        "\\\\server\\x",
        "project.json",
        "x\0y",
    ] {
        assert!(resource_path(name).is_err(), "{name:?}");
    }
    assert!(resource_path("images/base-color.png").is_ok());
}

#[test]
fn bad_sample_or_unbound_face_never_returns_partial_success() {
    let p = validate_bytes(PROJECT, &sha256(PROJECT), &files()).unwrap();
    assert!(p.samples(&[]).is_err());
    assert_eq!(
        p.samples(&[query([f64::NAN, 0.0])]).unwrap_err().code,
        ErrorCode::InvalidSample
    );
    let mut q = query([0.0, 0.0]);
    q.face = Face::Polygon {
        id: "missing".into(),
    };
    assert_eq!(
        p.samples(&[query([0.25, 0.25]), q]).unwrap_err().code,
        ErrorCode::InvalidSample
    );
}

#[test]
fn native_source_values_context_and_unused_vertices_stay_in_raw_bytes() {
    let p = changed(
        |s| {
            s["revision"] = json!(u64::MAX);
            s["mesh_assets"]["mesh_mesh"]["recipe"] =
                json!({"primitive":{"kind":"cube","size":1.0},"max_components":1000,"edited":true});
            s["mesh_assets"]["mesh_mesh"]["vertices"]["unused"] =
                json!([-0.0, 1.0000000000000002, 0.0]);
        },
        |_| {},
    )
    .unwrap();
    assert_eq!(p.scene.revision, u64::MAX);
    assert!(
        p.scene.mesh_assets["mesh_mesh"]
            .get()
            .unwrap()
            .recipe
            .is_some()
    );
    assert_eq!(
        p.scene.mesh_assets["mesh_mesh"].get().unwrap().vertices["unused"][0].to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(
        p.scene.mesh_assets["mesh_mesh"].get().unwrap().vertices["unused"][1].to_bits(),
        1.0000000000000002f64.to_bits()
    );
    assert!(
        p.scene.mesh_assets["mesh_mesh"].get().unwrap().polygons["p0001"]
            .corner_normals
            .is_none()
    );
}

#[test]
fn malformed_duplicate_and_unknown_project_fields_are_rejected() {
    for bytes in [
        b"not JSON".as_slice(),
        br#"{"project_schema_version":1,"project_schema_version":1}"#,
    ] {
        code(
            validate_bytes(bytes, &sha256(bytes), &files()),
            ErrorCode::InvalidProject,
        );
    }
    code(
        changed(|_| {}, |p| p["new_field"] = json!(true)),
        ErrorCode::InvalidProject,
    );
}

#[test]
fn malformed_png_and_transparency_formats_do_not_return_fallback_pixels() {
    assert_eq!(
        image::Image::decode(b"not PNG").err().unwrap().code,
        ErrorCode::InvalidImage
    );
    assert!(image::Image::decode(&PNG[..PNG.len() - 8]).is_err());
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[128, 128, 128, 128]).unwrap();
    }
    assert_eq!(
        image::Image::decode(&bytes).err().unwrap().code,
        ErrorCode::UnsupportedImage
    );
}

#[test]
fn entity_material_overrides_slots_and_all_unused_slots_are_kept() {
    let p = changed(
        |s| {
            s["materials"]["slot_mat"] = s["materials"]["fixture_white"].clone();
            s["mesh_assets"]["mesh_mesh"]["material_slots"] = json!(["fixture_white", "slot_mat"]);
            for f in s["mesh_assets"]["mesh_mesh"]["polygons"]
                .as_object_mut()
                .unwrap()
                .values_mut()
            {
                f["material_slot"] = json!(1);
            }
        },
        |_| {},
    )
    .unwrap();
    assert_eq!(
        p.samples(&[query([0.25, 0.25])]).unwrap().samples[0].material,
        "fixture_white"
    );
    assert_eq!(
        p.scene.mesh_assets["mesh_mesh"]
            .get()
            .unwrap()
            .material_slots
            .len(),
        2
    );
}

#[test]
fn duplicate_request_keys_fail_before_any_operation() {
    let receipt = request_json(
        "inspect",
        br#"{"project":"x","project":"y","expected_project_sha256":"bad"}"#,
    );
    match receipt {
        Receipt::Failure(e) => assert_eq!(e.code, ErrorCode::InvalidRequest),
        _ => panic!(),
    }
}

#[test]
fn failure_receipts_exclude_all_success_fields_even_when_null() {
    let mut value =
        serde_json::to_value(Failure::new(ErrorCode::ImageMissing, "image", "missing")).unwrap();
    value["saved_location"] = Value::Null;
    assert!(serde_json::from_value::<Receipt>(value).is_err());
}

#[test]
fn export_schemas() {
    println!("MATERIAL_SCHEMAS_BEGIN{}MATERIAL_SCHEMAS_END", schemas());
}

#[test]
fn frozen_schema_bundle_matches_the_implemented_contract() {
    let frozen: Value = serde_json::from_str(include_str!(
        "../../../../schemas/material-project/contracts.json"
    ))
    .unwrap();
    assert_eq!(schemas(), frozen);
}

#[test]
fn validate_and_storage_cover_remaining_rejection_paths() {
    // Invalid expected project hash
    code(
        validate_bytes(PROJECT, "not-a-hash", &files()),
        ErrorCode::InvalidRequest,
    );
    // Empty/duplicate roots
    code(
        changed(|_| {}, |p| p["roots"] = json!([])),
        ErrorCode::InvalidProject,
    );
    code(
        changed(|_| {}, |p| p["roots"] = json!(["uv_panel", "uv_panel"])),
        ErrorCode::InvalidProject,
    );
    // Empty images / bindings
    code(
        changed(|_| {}, |p| p["images"] = json!({})),
        ErrorCode::InvalidBinding,
    );
    code(
        changed(|_| {}, |p| p["bindings"] = json!({})),
        ErrorCode::InvalidBinding,
    );
    // Resource path acting as both file and directory prefix
    code(
        changed(
            |_| {},
            |p| {
                p["scene"]["path"] = json!("asset");
                p["images"]["four"]["path"] = json!("asset/four.png");
            },
        ),
        ErrorCode::InvalidPath,
    );
    // Missing scene resource
    let mut no_scene = files();
    no_scene.remove("uv_panel.scene.json");
    code(
        validate_bytes(PROJECT, &sha256(PROJECT), &no_scene),
        ErrorCode::SceneMissing,
    );
    // Unexpected extra resource
    let mut extra_file = files();
    extra_file.insert("stray.bin".into(), b"extra".to_vec());
    code(
        validate_bytes(PROJECT, &sha256(PROJECT), &extra_file),
        ErrorCode::ClosureMismatch,
    );
    // Binding references unknown material
    code(
        changed(
            |_| {},
            |p| p["bindings"]["ghost"] = p["bindings"]["fixture_white"].clone(),
        ),
        ErrorCode::InvalidBinding,
    );
    // Missing mesh asset in check_bindings (before scene.validate())
    code(
        changed(|s| s["mesh_assets"] = json!({}), |_| {}),
        ErrorCode::InvalidBinding,
    );
    // Entity material = None uses polygon material_slot fallback
    let with_slot = changed(
        |s| {
            s["entities"]["mesh"]["content"]["material"] = Value::Null;
            s["mesh_assets"]["mesh_mesh"]["material_slots"] = json!(["fixture_white"]);
            for f in s["mesh_assets"]["mesh_mesh"]["polygons"]
                .as_object_mut()
                .unwrap()
                .values_mut()
            {
                f["material_slot"] = json!(0);
            }
        },
        |_| {},
    )
    .unwrap();
    assert!(with_slot.samples(&[query([0.25, 0.25])]).is_ok());

    // Unsupported entity kind (cube primitive instead of asset mesh)
    code(
        changed(
            |s| {
                s["entities"]["cube"] = json!({
                    "name": "cube",
                    "parent": null,
                    "transform": {"translation":[0,0,0],"rotation":[0,0,0,1],"scale":[1,1,1]},
                    "content": {"kind":"mesh","geometry":{"kind":"cube","size":[1,1,1]},"material":null}
                });
            },
            |p| p["roots"] = json!(["uv_panel", "cube"]),
        ),
        ErrorCode::UnsupportedSceneState,
    );
    // Parent/child hierarchy traversal in check_closure
    let with_child = changed(
        |s| {
            s["entities"]["root"] = json!({
                "name": "root",
                "parent": null,
                "transform": {"translation":[0,0,0],"rotation":[0,0,0,1],"scale":[1,1,1]},
                "content": {"kind":"empty"}
            });
            s["entities"]["uv_panel"]["parent"] = json!("root");
        },
        |p| p["roots"] = json!(["root"]),
    )
    .unwrap();
    assert_eq!(with_child.inspect().entities, 3);
    // Sample on empty entity fails cleanly
    let err = with_child
        .samples(&[Query {
            entity: "root".into(),
            face: Face::Polygon { id: "p0001".into() },
            uv: [0.5, 0.5],
        }])
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidSample);
    // Sample on missing triangle fails cleanly
    let err = with_child
        .samples(&[Query {
            entity: "mesh".into(),
            face: Face::Triangle { id: "t0".into() },
            uv: [0.5, 0.5],
        }])
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::InvalidSample);

    // Storage edge cases: empty output, directory project, non-dir parent component
    let dir = std::env::temp_dir().join(format!(
        "formora-matproj-storage-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    match import(ImportRequest {
        project: dir.join("project.json"),
        expected_project_sha256: "0".repeat(64),
        output: std::path::PathBuf::new(),
    }) {
        Receipt::Failure(e) => assert_eq!(e.code, ErrorCode::InvalidRequest),
        _ => panic!(),
    }
    let dir_project = dir.join("dir_project");
    std::fs::create_dir(&dir_project).unwrap();
    match load(&InspectRequest {
        project: dir_project,
        expected_project_sha256: "0".repeat(64),
    }) {
        Err(e) => assert_eq!(e.code, ErrorCode::InvalidPath),
        Ok(_) => panic!(),
    }
    // Non-directory component in resource path -> NotADirectory (IoError) or InvalidPath
    let mut p_nested: Value = serde_json::from_slice(PROJECT).unwrap();
    p_nested["images"]["four"]["path"] = json!("file_not_dir/four.png");
    let p_nested_bytes = serde_json::to_vec(&p_nested).unwrap();
    std::fs::write(dir.join("project.json"), &p_nested_bytes).unwrap();
    std::fs::write(dir.join("uv_panel.scene.json"), SOURCE).unwrap();
    std::fs::write(dir.join("file_not_dir"), b"regular file").unwrap();
    match load(&InspectRequest {
        project: dir.join("project.json"),
        expected_project_sha256: sha256(&p_nested_bytes),
    }) {
        Err(e) => assert_eq!(e.code, ErrorCode::InvalidPath),
        Ok(_) => panic!(),
    }
    // Parent component missing vs regular file on second segment triggers IoError (ENOTDIR)
    p_nested["images"]["four"]["path"] = json!("file_not_dir/sub/four.png");
    let p_nested_bytes = serde_json::to_vec(&p_nested).unwrap();
    std::fs::write(dir.join("project.json"), &p_nested_bytes).unwrap();
    match load(&InspectRequest {
        project: dir.join("project.json"),
        expected_project_sha256: sha256(&p_nested_bytes),
    }) {
        Err(e) => assert!(matches!(
            e.code,
            ErrorCode::InvalidPath | ErrorCode::IoError
        )),
        Ok(_) => panic!(),
    }
    // Non-directory project parent triggers ENOTDIR (IoError) on Unix and
    // ERROR_PATH_NOT_FOUND (ProjectMissing) on Windows.
    match load(&InspectRequest {
        project: dir.join("file_not_dir/project.json"),
        expected_project_sha256: "0".repeat(64),
    }) {
        Err(e) => {
            #[cfg(unix)]
            assert_eq!(e.code, ErrorCode::IoError);
            #[cfg(not(unix))]
            assert_eq!(e.code, ErrorCode::ProjectMissing);
        }
        Ok(_) => panic!(),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = dir.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("four.png"), PNG).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let mut p_locked: Value = serde_json::from_slice(PROJECT).unwrap();
        p_locked["images"]["four"]["path"] = json!("locked/four.png");
        let p_locked_bytes = serde_json::to_vec(&p_locked).unwrap();
        std::fs::write(dir.join("project.json"), &p_locked_bytes).unwrap();
        let res = load(&InspectRequest {
            project: dir.join("project.json"),
            expected_project_sha256: sha256(&p_locked_bytes),
        });
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(res.is_err());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn png_header_size_overflow_is_rejected_without_allocation() {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = u32::MAX;
        for byte in data {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
            }
        }
        !crc
    }
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&u32::MAX.to_be_bytes());
    ihdr.extend_from_slice(&u32::MAX.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(b"IHDR", ihdr.as_slice()), (b"IEND", &[])] {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend_from_slice(&crc32(&body).to_be_bytes());
    }
    assert!(image::Image::decode(&out).is_err());
}
