//! Acceptance tests for issue #146 (`io.import`, `io.export`, `io.inspect`).
use formora_core::error::Code;
use formora_core::mesh::topology::{Domain, Value as Attr};
use formora_core::operation::{Project, Registry};
use formora_core::scene::Scene;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-io-test-{tag}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn test_registry() -> Registry {
    let mut registry = Registry::new();
    formora_core::operations::register(&mut registry).unwrap();
    formora_mesh::operations::register(&mut registry).unwrap();
    formora_io::operations::register(&mut registry).unwrap();
    registry
}

fn run_edit(registry: &Registry, scene: &Scene, name: &str, input: Value) -> (Scene, Value) {
    let outcome = registry
        .run(name, input, Some(Project::of(scene)))
        .unwrap_or_else(|e| panic!("{name} failed: {e}"));
    (outcome.scene.unwrap(), outcome.result)
}

fn run_query(registry: &Registry, scene: Option<&Scene>, name: &str, input: Value) -> Value {
    let project = scene.map(Project::of);
    registry
        .run(name, input, project)
        .unwrap_or_else(|e| panic!("{name} failed: {e}"))
        .result
}

fn run_external(registry: &Registry, scene: &Scene, name: &str, input: Value) -> Value {
    registry
        .run(name, input, Some(Project::of(scene)))
        .unwrap_or_else(|e| panic!("{name} failed: {e}"))
        .result
}

fn make_unit_cube_scene(registry: &Registry) -> Scene {
    let scene = Scene::default();
    let (scene, _) = run_edit(
        registry,
        &scene,
        "scene.create",
        json!({"id": "cube", "kind": "cube", "size": [1.0, 1.0, 1.0]}),
    );
    scene
}

fn make_quad_cube_scene(registry: &Registry) -> Scene {
    let positions = json!([
        [-0.5, -0.5, -0.5],
        [0.5, -0.5, -0.5],
        [0.5, 0.5, -0.5],
        [-0.5, 0.5, -0.5],
        [-0.5, -0.5, 0.5],
        [0.5, -0.5, 0.5],
        [0.5, 0.5, 0.5],
        [-0.5, 0.5, 0.5]
    ]);
    // Outward CCW winding on all 6 faces.
    let faces = json!([
        [0, 3, 2, 1], // -Z
        [4, 5, 6, 7], // +Z
        [0, 1, 5, 4], // -Y
        [2, 3, 7, 6], // +Y
        [1, 2, 6, 5], // +X
        [3, 0, 4, 7]  // -X
    ]);
    let scene = Scene::default();
    let (scene, _) = run_edit(
        registry,
        &scene,
        "mesh.create",
        json!({"mesh": "qcube", "positions": positions, "faces": faces}),
    );
    let mut uv_values = serde_json::Map::new();
    for f in 0..6 {
        let uvs = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        for (k, uv) in uvs.iter().enumerate() {
            uv_values.insert(format!("c{}", f * 4 + k), json!(uv));
        }
    }
    let (scene, _) = run_edit(
        registry,
        &scene,
        "mesh.attribute_set",
        json!({
            "mesh": "qcube",
            "name": "uv:uv",
            "domain": "corner",
            "type": "vec2",
            "values": uv_values,
        }),
    );
    let (scene, _) = run_edit(
        registry,
        &scene,
        "scene.create",
        json!({"id": "qcube_obj", "kind": "mesh", "mesh": "qcube"}),
    );
    scene
}

fn read_glb_positions(bytes: &[u8]) -> Vec<[f32; 3]> {
    let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let root: Value = serde_json::from_slice(&bytes[20..20 + json_len]).unwrap();
    let bin_start = 20 + json_len + 8;
    let bin = &bytes[bin_start..];
    let pos_acc = root["meshes"][0]["primitives"][0]["attributes"]["POSITION"]
        .as_u64()
        .unwrap() as usize;
    let acc = &root["accessors"][pos_acc];
    let bv_idx = acc["bufferView"].as_u64().unwrap() as usize;
    let bv = &root["bufferViews"][bv_idx];
    let offset = bv["byteOffset"].as_u64().unwrap_or(0) as usize
        + acc["byteOffset"].as_u64().unwrap_or(0) as usize;
    let count = acc["count"].as_u64().unwrap() as usize;
    (0..count)
        .map(|i| {
            let base = offset + i * 12;
            [
                f32::from_le_bytes(bin[base..base + 4].try_into().unwrap()),
                f32::from_le_bytes(bin[base + 4..base + 8].try_into().unwrap()),
                f32::from_le_bytes(bin[base + 8..base + 12].try_into().unwrap()),
            ]
        })
        .collect()
}

// AC #1: cube GLB round-trip has 12 triangles, volume 1.0 (+- 1e-6), matching bounds.
#[test]
fn ac1_cube_glb_round_trip_preserves_triangles_volume_and_bounds() {
    let dir = TempDir::new("ac1");
    let registry = test_registry();
    let src_scene = make_unit_cube_scene(&registry);
    let src_bounds = run_query(&registry, Some(&src_scene), "measure.bounds", json!({}));

    let glb = dir.path("cube.glb");
    run_external(
        &registry,
        &src_scene,
        "io.export",
        json!({"output": glb.to_str().unwrap(), "format": "glb"}),
    );

    let dst_scene = Scene::default();
    let (dst_scene, _) = run_edit(
        &registry,
        &dst_scene,
        "io.import",
        json!({"file": glb.to_str().unwrap()}),
    );

    let stats = run_query(&registry, Some(&dst_scene), "measure.mesh", json!({}));
    assert_eq!(stats["triangles"], 12, "{stats}");
    assert_eq!(stats["closed"], true, "{stats}");
    let vol = stats["volume"].as_f64().unwrap();
    assert!((vol - 1.0).abs() <= 1e-6, "volume was {vol}");

    let dst_bounds = run_query(&registry, Some(&dst_scene), "measure.bounds", json!({}));
    for k in 0..3 {
        let smin = src_bounds["min"][k].as_f64().unwrap();
        let dmin = dst_bounds["min"][k].as_f64().unwrap();
        let smax = src_bounds["max"][k].as_f64().unwrap();
        let dmax = dst_bounds["max"][k].as_f64().unwrap();
        assert!((smin - dmin).abs() <= 1e-6, "min[{k}]: {smin} vs {dmin}");
        assert!((smax - dmax).abs() <= 1e-6, "max[{k}]: {smax} vs {dmax}");
    }
}

// AC #2: OBJ round-trip preserves quads: V=8, F=6, UV differs by < 1e-6.
#[test]
fn ac2_obj_round_trip_preserves_quads_and_uvs() {
    let dir = TempDir::new("ac2");
    let registry = test_registry();
    let src_scene = make_quad_cube_scene(&registry);
    let obj = dir.path("quad_cube.obj");

    run_external(
        &registry,
        &src_scene,
        "io.export",
        json!({"output": obj.to_str().unwrap(), "format": "obj"}),
    );

    let dst_scene = Scene::default();
    let (dst_scene, imported) = run_edit(
        &registry,
        &dst_scene,
        "io.import",
        json!({"file": obj.to_str().unwrap()}),
    );
    let mesh_id = imported["meshes"][0].as_str().unwrap();
    let (src_mesh, _) = src_scene.mesh_assets["qcube"].topology().unwrap();
    let (dst_mesh, _) = dst_scene.mesh_assets[mesh_id].topology().unwrap();
    assert_eq!(dst_mesh.count(Domain::Vertex), 8);
    assert_eq!(dst_mesh.count(Domain::Face), 6);

    let src_uvs: Vec<[f64; 2]> = src_mesh
        .faces()
        .flat_map(|f| src_mesh.face_corners(f))
        .map(|c| match src_mesh.value("uv:uv", c).unwrap() {
            Attr::Vec2(uv) => uv,
            other => panic!("unexpected uv attr: {other:?}"),
        })
        .collect();
    let dst_uvs: Vec<[f64; 2]> = dst_mesh
        .faces()
        .flat_map(|f| dst_mesh.face_corners(f))
        .map(|c| match dst_mesh.value("uv:uv", c).unwrap() {
            Attr::Vec2(uv) => uv,
            other => panic!("unexpected uv attr: {other:?}"),
        })
        .collect();
    assert_eq!(src_uvs.len(), dst_uvs.len());
    for (i, (s, d)) in src_uvs.iter().zip(dst_uvs.iter()).enumerate() {
        assert!((s[0] - d[0]).abs() < 1e-6, "u[{i}]: {} vs {}", s[0], d[0]);
        assert!((s[1] - d[1]).abs() < 1e-6, "v[{i}]: {} vs {}", s[1], d[1]);
    }
}

// AC #3: Binary STL export of 12-triangle cube is exact 684 bytes (84 + 12 * 50).
#[test]
fn ac3_binary_stl_cube_is_exact_684_bytes_and_reimports() {
    let dir = TempDir::new("ac3");
    let registry = test_registry();
    let src_scene = make_unit_cube_scene(&registry);
    let stl = dir.path("cube.stl");

    let exported = run_external(
        &registry,
        &src_scene,
        "io.export",
        json!({"output": stl.to_str().unwrap(), "format": "stl"}),
    );
    assert_eq!(exported["triangles"], 12);
    let bytes = fs::read(&stl).unwrap();
    assert_eq!(bytes.len(), 684);
    assert_eq!(u32::from_le_bytes(bytes[80..84].try_into().unwrap()), 12);

    let (dst_scene, _) = run_edit(
        &registry,
        &Scene::default(),
        "io.import",
        json!({"file": stl.to_str().unwrap()}),
    );
    let stats = run_query(&registry, Some(&dst_scene), "measure.mesh", json!({}));
    assert_eq!(stats["triangles"], 12);
    assert_eq!(stats["closed"], true);
    assert!((stats["volume"].as_f64().unwrap() - 1.0).abs() <= 1e-6);
}

// AC #4: PLY vertex colors round-trip within 1/255.
#[test]
fn ac4_ply_vertex_colors_round_trip_within_one_byte_step() {
    let dir = TempDir::new("ac4");
    let registry = test_registry();
    let src_colors: [[f64; 4]; 3] = [
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 0.5, 0.25, 1.0],
        [0.2, 0.4, 0.8, 1.0],
    ];
    let scene = Scene::default();
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "mesh.create",
        json!({
            "mesh": "tri",
            "positions": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            "faces": [[0, 1, 2]]
        }),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "mesh.attribute_set",
        json!({
            "mesh": "tri",
            "name": "color",
            "domain": "corner",
            "type": "vec4",
            "values": {
                "c0": src_colors[0],
                "c1": src_colors[1],
                "c2": src_colors[2],
            }
        }),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "scene.create",
        json!({"id": "tri_obj", "kind": "mesh", "mesh": "tri"}),
    );

    for (tag, ascii) in [("bin", false), ("ascii", true)] {
        let ply = dir.path(&format!("tri-{tag}.ply"));
        run_external(
            &registry,
            &scene,
            "io.export",
            json!({"output": ply.to_str().unwrap(), "format": "ply", "ascii": ascii}),
        );
        let (dst, imported) = run_edit(
            &registry,
            &Scene::default(),
            "io.import",
            json!({"file": ply.to_str().unwrap()}),
        );
        let mesh_id = imported["meshes"][0].as_str().unwrap();
        let (mesh, _) = dst.mesh_assets[mesh_id].topology().unwrap();
        let face = mesh.faces().next().unwrap();
        let corners: Vec<_> = mesh.face_corners(face).collect();
        for (i, c) in corners.iter().enumerate() {
            let Attr::Vec4(got) = mesh.value("color", *c).unwrap() else {
                panic!("missing color layer");
            };
            for (ch, &got_ch) in got.iter().enumerate() {
                assert!(
                    (got_ch - src_colors[i][ch]).abs() <= 1.0 / 255.0 + 1e-9,
                    "{tag} corner {i} ch {ch}: {} vs {}",
                    got_ch,
                    src_colors[i][ch]
                );
            }
        }
    }
}

// AC #5: Vertex (0, 0, 1) in Formora is written as (0, 1, 0) in GLB binary buffer.
#[test]
fn ac5_z_up_point_001_written_as_010_in_glb() {
    let dir = TempDir::new("ac5");
    let registry = test_registry();
    let scene = Scene::default();
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "mesh.create",
        json!({
            "mesh": "up_tri",
            "positions": [[0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            "faces": [[0, 1, 2]]
        }),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "scene.create",
        json!({"id": "up_obj", "kind": "mesh", "mesh": "up_tri"}),
    );
    let glb = dir.path("up.glb");
    run_external(
        &registry,
        &scene,
        "io.export",
        json!({"output": glb.to_str().unwrap(), "format": "glb"}),
    );
    let bytes = fs::read(&glb).unwrap();
    let positions = read_glb_positions(&bytes);
    assert!(
        positions.iter().any(|p| (p[0] - 0.0).abs() < 1e-6
            && (p[1] - 1.0).abs() < 1e-6
            && (p[2] - 0.0).abs() < 1e-6),
        "expected (0, 1, 0) in GLB buffer, got {positions:?}"
    );
}

// AC #6: Truncated GLB and hostile binary STL return io.invalid_file without allocating or changing project.
#[test]
fn ac6_truncated_glb_and_hostile_stl_return_io_invalid_file() {
    let dir = TempDir::new("ac6");
    let registry = test_registry();
    let src_scene = make_unit_cube_scene(&registry);
    let glb = dir.path("valid.glb");
    run_external(
        &registry,
        &src_scene,
        "io.export",
        json!({"output": glb.to_str().unwrap(), "format": "glb"}),
    );
    let valid_bytes = fs::read(&glb).unwrap();
    let truncated = dir.path("truncated.glb");
    fs::write(&truncated, &valid_bytes[..valid_bytes.len() / 2]).unwrap();

    let err = registry
        .run(
            "io.import",
            json!({"file": truncated.to_str().unwrap()}),
            Some(Project::of(&src_scene)),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile, "{err}");

    // Binary STL claiming 4 billion triangles in 84 bytes must fail without allocating.
    let hostile_stl = dir.path("hostile.stl");
    let mut header = [0u8; 84];
    header[80..84].copy_from_slice(&u32::MAX.to_le_bytes());
    fs::write(&hostile_stl, header).unwrap();
    let err = registry
        .run(
            "io.import",
            json!({"file": hostile_stl.to_str().unwrap()}),
            Some(Project::of(&src_scene)),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile, "{err}");
}

// AC #7: .gltf with "../" external URI returns io.path_escape.
#[test]
fn ac7_gltf_with_parent_traversal_uri_returns_io_path_escape() {
    let dir = TempDir::new("ac7");
    let registry = test_registry();
    let gltf = dir.path("escape.gltf");
    fs::write(
        &gltf,
        json!({
            "asset": {"version": "2.0"},
            "buffers": [{"uri": "../secret.bin", "byteLength": 12}],
            "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 12}],
            "accessors": [{"bufferView": 0, "componentType": 5126, "count": 1, "type": "VEC3"}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}],
            "nodes": [{"mesh": 0}],
            "scene": 0,
            "scenes": [{"nodes": [0]}]
        })
        .to_string(),
    )
    .unwrap();

    let err = registry
        .run(
            "io.import",
            json!({"file": gltf.to_str().unwrap()}),
            Some(Project::of(&Scene::default())),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoPathEscape, "{err}");
}

// AC #8: Exporting twice in every format produces byte-for-byte identical output.
#[test]
fn ac8_every_format_export_is_byte_identical_across_runs() {
    let dir = TempDir::new("ac8");
    let dir_a = dir.path("a");
    let dir_b = dir.path("b");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();
    let registry = test_registry();
    let scene = make_quad_cube_scene(&registry);

    for (format, ext) in [
        ("gltf", "gltf"),
        ("glb", "glb"),
        ("obj", "obj"),
        ("stl", "stl"),
        ("ply", "ply"),
    ] {
        let a = dir_a.join(format!("scene.{ext}"));
        let b = dir_b.join(format!("scene.{ext}"));
        run_external(
            &registry,
            &scene,
            "io.export",
            json!({"output": a.to_str().unwrap(), "format": format}),
        );
        run_external(
            &registry,
            &scene,
            "io.export",
            json!({"output": b.to_str().unwrap(), "format": format}),
        );
        assert_eq!(
            fs::read(&a).unwrap(),
            fs::read(&b).unwrap(),
            "non-deterministic output for {format}"
        );
        if format == "gltf" {
            assert_eq!(
                fs::read(dir_a.join("scene.bin")).unwrap(),
                fs::read(dir_b.join("scene.bin")).unwrap(),
                "non-deterministic .bin for gltf"
            );
        }
        if format == "obj" {
            let mtl_a = dir_a.join("scene.mtl");
            let mtl_b = dir_b.join("scene.mtl");
            if mtl_a.exists() || mtl_b.exists() {
                assert_eq!(fs::read(mtl_a).unwrap(), fs::read(mtl_b).unwrap());
            }
        }
    }
}

#[test]
fn inspect_export_overwrite_ids_scale_prefix_and_materials() {
    let dir = TempDir::new("full_flow");
    let registry = test_registry();
    let scene = Scene::default();
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "material.set",
        json!({"id": "red", "base_color": [0.8, 0.1, 0.2, 1.0], "roughness": 0.4, "metallic": 0.7}),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "scene.create",
        json!({"id": "parent", "kind": "empty", "translation": [1.0, 2.0, 3.0]}),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "scene.create",
        json!({
            "id": "child",
            "kind": "cube",
            "parent": "parent",
            "material": "red",
            "size": [1.0, 1.0, 1.0],
            "rotation_euler_degrees": [0.0, 0.0, 90.0],
            "scale": [1.0, 2.0, 3.0]
        }),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "scene.create",
        json!({"id": "floor", "kind": "plane", "size": [4.0, 4.0]}),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "scene.create",
        json!({"id": "cam", "kind": "camera"}),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "scene.create",
        json!({"id": "sun", "kind": "light"}),
    );

    // Subset export with --ids includes descendant `child` and skips `floor`.
    let gltf_path = dir.path("subset.gltf");
    let exported = run_external(
        &registry,
        &scene,
        "io.export",
        json!({"output": gltf_path.to_str().unwrap(), "ids": ["parent"], "scale": 2.0}),
    );
    assert_eq!(exported["entities"], 2);
    assert_eq!(exported["triangles"], 12);

    // Overwrite protection on both primary and companion files.
    let err = registry
        .run(
            "io.export",
            json!({"output": gltf_path.to_str().unwrap()}),
            Some(Project::of(&scene)),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoOutputExists);

    // Overwrite true succeeds.
    run_external(
        &registry,
        &scene,
        "io.export",
        json!({"output": gltf_path.to_str().unwrap(), "overwrite": true}),
    );

    // io.inspect runs without any project!
    let info = run_query(
        &registry,
        None,
        "io.inspect",
        json!({"file": gltf_path.to_str().unwrap()}),
    );
    assert_eq!(info["format"], "gltf");
    assert_eq!(info["entities"], 5);
    assert_eq!(info["materials"], 1);
    assert!(info["faces"].as_u64().unwrap() >= 14);

    // Import with prefix and verify colliding IDs are disambiguated cleanly.
    let (dst, imported) = run_edit(
        &registry,
        &scene,
        "io.import",
        json!({"file": gltf_path.to_str().unwrap(), "prefix": "imp_"}),
    );
    assert!(imported["entities"].as_array().unwrap().len() == 5);
    assert!(
        imported["materials"][0]
            .as_str()
            .unwrap()
            .starts_with("imp_")
    );
    assert!(dst.entities.contains_key("imp_parent"));
    assert_eq!(
        dst.entities["imp_child"].parent.as_deref(),
        Some("imp_parent")
    );
    let mat_id = imported["materials"][0].as_str().unwrap();
    assert!((dst.materials[mat_id].base_color[0] - 0.8).abs() < 1e-6);
    assert!((dst.materials[mat_id].metallic - 0.7).abs() < 1e-6);
    assert!((dst.materials[mat_id].roughness - 0.4).abs() < 1e-6);

    // OBJ + MTL export and import round-trip.
    let obj_path = dir.path("scene.obj");
    run_external(
        &registry,
        &scene,
        "io.export",
        json!({"output": obj_path.to_str().unwrap(), "format": "obj", "up_axis": "y"}),
    );
    assert!(dir.path("scene.mtl").exists());
    let obj_info = run_query(
        &registry,
        None,
        "io.inspect",
        json!({"file": obj_path.to_str().unwrap(), "up_axis": "y"}),
    );
    assert_eq!(obj_info["format"], "obj");
    assert_eq!(obj_info["materials"], 1);
    let (_dst_obj, _) = run_edit(
        &registry,
        &Scene::default(),
        "io.import",
        json!({"file": obj_path.to_str().unwrap(), "up_axis": "y"}),
    );

    // ASCII STL export & import.
    let stl_ascii = dir.path("cube_ascii.stl");
    run_external(
        &registry,
        &make_unit_cube_scene(&registry),
        "io.export",
        json!({"output": stl_ascii.to_str().unwrap(), "format": "stl", "ascii": true}),
    );
    let (dst_stl, _) = run_edit(
        &registry,
        &Scene::default(),
        "io.import",
        json!({"file": stl_ascii.to_str().unwrap()}),
    );
    let stats = run_query(&registry, Some(&dst_stl), "measure.mesh", json!({}));
    assert_eq!(stats["triangles"], 12);
    assert!((stats["volume"].as_f64().unwrap() - 1.0).abs() <= 1e-6);
}

#[test]
fn gltf_extensions_loss_report_data_uri_and_matrix_nodes() {
    let dir = TempDir::new("gltf_ext");
    let registry = test_registry();

    // Unsupported required extension -> io.unsupported_feature.
    let draco = dir.path("draco.gltf");
    fs::write(
        &draco,
        json!({
            "asset": {"version": "2.0"},
            "extensionsRequired": ["KHR_draco_mesh_compression"],
            "extensionsUsed": ["KHR_draco_mesh_compression"]
        })
        .to_string(),
    )
    .unwrap();
    let err = registry
        .run("io.inspect", json!({"file": draco.to_str().unwrap()}), None)
        .unwrap_err();
    assert_eq!(err.code, Code::IoUnsupportedFeature);

    // Data URI base64 buffer + matrix node + skins/animations/cameras/targets/images -> loss_report.
    // 3 VEC3 float vertices: (0,0,0), (1,0,0), (0,1,0) = 36 bytes.
    let mut raw = Vec::new();
    for v in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
        raw.extend_from_slice(&v.to_le_bytes());
    }
    let b64 = "AAAAAAAAAAAAAAAAAACAPwAAAAAAAAAAAAAAAAAAgD8AAAAA";
    assert_eq!(raw.len(), 36);
    let rich = dir.path("rich.gltf");
    fs::write(
        &rich,
        json!({
            "asset": {"version": "2.0"},
            "extensionsUsed": ["EXT_custom_test"],
            "skins": [{}],
            "animations": [{}],
            "cameras": [{}],
            "images": [{"name": "tex0", "uri": "data:image/png;base64,iVBORw0KGgo="}],
            "buffers": [{"uri": format!("data:application/octet-stream;base64,{b64}"), "byteLength": 36}],
            "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 36}],
            "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"}],
            "meshes": [{"name": "tri", "primitives": [{"attributes": {"POSITION": 0}, "targets": [{}]}]}],
            "nodes": [{"name": "mat_node", "mesh": 0, "matrix": [1,0,0,0, 0,1,0,0, 0,0,1,0, 2,3,4,1]}]
        })
        .to_string(),
    )
    .unwrap();
    let info = run_query(
        &registry,
        None,
        "io.inspect",
        json!({"file": rich.to_str().unwrap()}),
    );
    assert_eq!(info["vertices"], 3);
    assert_eq!(info["faces"], 1);
    let kinds: Vec<&str> = info["loss_report"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"extension_used"), "{kinds:?}");
    assert!(kinds.contains(&"skin_omitted"), "{kinds:?}");
    assert!(kinds.contains(&"animation_omitted"), "{kinds:?}");
    assert!(kinds.contains(&"camera_omitted"), "{kinds:?}");
    assert!(kinds.contains(&"texture_metadata_only"), "{kinds:?}");
    assert!(kinds.contains(&"morph_targets_omitted"), "{kinds:?}");
    let (dst, _) = run_edit(
        &registry,
        &Scene::default(),
        "io.import",
        json!({"file": rich.to_str().unwrap()}),
    );
    // (2, 3, 4) Y-up -> (2, -4, 3) Z-up.
    let t = dst.entities["mat_node"].transform.translation;
    assert_eq!(t, [2.0, -4.0, 3.0]);
}

#[test]
fn path_escape_variants_and_malformed_inputs_fail_cleanly() {
    let dir = TempDir::new("security");
    let registry = test_registry();

    for uri in [
        "../secret.bin",
        "%2e%2e/secret.bin",
        "/etc/passwd",
        "file:///etc/passwd",
        "C:\\windows\\system.bin",
        "sub/../../secret.bin",
        "",
    ] {
        let p = dir.path("bad_uri.gltf");
        fs::write(
            &p,
            json!({
                "asset": {"version": "2.0"},
                "buffers": [{"uri": uri, "byteLength": 4}]
            })
            .to_string(),
        )
        .unwrap();
        let err = registry
            .run("io.inspect", json!({"file": p.to_str().unwrap()}), None)
            .unwrap_err();
        assert_eq!(err.code, Code::IoPathEscape, "uri={uri:?} got {err}");
    }

    // OBJ mtllib path escape.
    let bad_obj = dir.path("bad.obj");
    fs::write(
        &bad_obj,
        "mtllib ../secret.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
    )
    .unwrap();
    let err = registry
        .run(
            "io.inspect",
            json!({"file": bad_obj.to_str().unwrap()}),
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoPathEscape);

    // Unsupported PLY format (binary_big_endian) and truncated binary PLY.
    let be_ply = dir.path("be.ply");
    fs::write(
        &be_ply,
        "ply\nformat binary_big_endian 1.0\nelement vertex 1\nproperty float x\nend_header\n",
    )
    .unwrap();
    let err = registry
        .run(
            "io.inspect",
            json!({"file": be_ply.to_str().unwrap()}),
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoUnsupportedFeature);

    let trunc_ply = dir.path("trunc.ply");
    fs::write(
        &trunc_ply,
        "ply\nformat binary_little_endian 1.0\nelement vertex 1000\nproperty float x\nproperty float y\nproperty float z\nend_header\nabcd",
    )
    .unwrap();
    let err = registry
        .run(
            "io.inspect",
            json!({"file": trunc_ply.to_str().unwrap()}),
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile);

    // Missing file and invalid scale / extension.
    let err = registry
        .run(
            "io.inspect",
            json!({"file": dir.path("missing.glb").to_str().unwrap()}),
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile);

    let err = registry
        .run(
            "io.inspect",
            json!({"file": dir.path("bad.fbx").to_str().unwrap()}),
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoUnsupportedFeature);

    let err = registry
        .run(
            "io.inspect",
            json!({"file": dir.path("missing.obj").to_str().unwrap(), "scale": -1.0}),
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::InputInvalid);

    // Symlink escaping parent directory -> io.path_escape.
    #[cfg(unix)]
    {
        let outside = TempDir::new("outside");
        let secret = outside.path("secret.bin");
        fs::write(&secret, [0u8; 16]).unwrap();
        let link = dir.path("link.bin");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        let p = dir.path("sym.gltf");
        fs::write(
            &p,
            json!({
                "asset": {"version": "2.0"},
                "buffers": [{"uri": "link.bin", "byteLength": 16}]
            })
            .to_string(),
        )
        .unwrap();
        let err = registry
            .run("io.inspect", json!({"file": p.to_str().unwrap()}), None)
            .unwrap_err();
        assert_eq!(err.code, Code::IoPathEscape, "{err}");
    }
}

#[test]
fn axis_conversion_helpers_are_exact_inverses() {
    let p = [1.25, -2.5, 3.75];
    assert_eq!(
        formora_io::y_up_to_z_up_vec3(formora_io::z_up_to_y_up_vec3(p)),
        p
    );
    assert_eq!(
        formora_io::z_up_to_y_up_vec3([0.0, 0.0, 1.0]),
        [0.0, 1.0, 0.0]
    );
    let q = [0.1, 0.2, 0.3, 0.9];
    assert_eq!(
        formora_io::y_up_to_z_up_quat(formora_io::z_up_to_y_up_quat(q)),
        q
    );
    let s = [1.0, 2.0, 3.0];
    assert_eq!(formora_io::swap_yz_scale(formora_io::swap_yz_scale(s)), s);
}

#[test]
fn obj_edge_cases_and_ply_uv_normals_round_trip() {
    let dir = TempDir::new("obj_ply_edges");
    let registry = test_registry();

    // OBJ with negative indices, v//vn, v/vt, v, and mtl map_Kd escape check.
    let obj = dir.path("neg.obj");
    let mtl = dir.path("neg.mtl");
    fs::write(&mtl, "newmtl m\nKd 0.1 0.2 0.3\nd 0.9\n").unwrap();
    fs::write(
        &obj,
        "mtllib neg.mtl\nusemtl m\nv 0 0 0\nv 1 0 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 0 1\nvn 0 0 1\nf -3/-3/-1 -2/-2/-1 -1/-1/-1\nf 1//1 2//1 3//1\nf 1/1 2/2 3/3\nf 1 2 3\n",
    )
    .unwrap();
    let info = run_query(
        &registry,
        None,
        "io.inspect",
        json!({"file": obj.to_str().unwrap()}),
    );
    assert_eq!(info["faces"], 4);
    assert_eq!(info["materials"], 1);

    let mtl_esc = dir.path("esc.mtl");
    fs::write(&mtl_esc, "newmtl m\nmap_Kd ../secret.png\n").unwrap();
    let obj_esc = dir.path("esc.obj");
    fs::write(
        &obj_esc,
        "mtllib esc.mtl\nv 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
    )
    .unwrap();
    let err = registry
        .run(
            "io.inspect",
            json!({"file": obj_esc.to_str().unwrap()}),
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoPathEscape);

    // Quad cube with UVs, normals, and colors round-trips through PLY binary & ASCII.
    let scene = make_quad_cube_scene(&registry);
    for (tag, ascii) in [("bin", false), ("asc", true)] {
        let p = dir.path(&format!("q-{tag}.ply"));
        run_external(
            &registry,
            &scene,
            "io.export",
            json!({"output": p.to_str().unwrap(), "format": "ply", "ascii": ascii}),
        );
        let (dst, imported) = run_edit(
            &registry,
            &Scene::default(),
            "io.import",
            json!({"file": p.to_str().unwrap()}),
        );
        let mid = imported["meshes"][0].as_str().unwrap();
        let (mesh, _) = dst.mesh_assets[mid].topology().unwrap();
        assert_eq!(mesh.count(Domain::Vertex), 8);
        assert_eq!(mesh.count(Domain::Face), 6);
    }
}

#[test]
fn rich_multi_attribute_mesh_round_trips_through_all_formats() {
    let dir = TempDir::new("rich_attrs");
    let registry = test_registry();
    let scene = Scene::default();
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "material.set",
        json!({"id": "mat_a", "base_color": [0.9, 0.2, 0.1, 1.0], "roughness": 0.3, "metallic": 0.8}),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "material.set",
        json!({"id": "mat_b", "base_color": [0.1, 0.3, 0.9, 1.0], "roughness": 0.7, "metallic": 0.0}),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "mesh.create",
        json!({
            "mesh": "rich",
            "positions": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0], [0.0, 1.0, 0.0]],
            "faces": [[0, 1, 2], [0, 2, 3]]
        }),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "mesh.attribute_set",
        json!({
            "mesh": "rich",
            "name": "uv:uv",
            "domain": "corner",
            "type": "vec2",
            "values": {
                "c0": [0.0, 0.0], "c1": [1.0, 0.0], "c2": [1.0, 1.0],
                "c3": [0.0, 0.0], "c4": [1.0, 1.0], "c5": [0.0, 1.0]
            }
        }),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "mesh.attribute_set",
        json!({
            "mesh": "rich",
            "name": "normal",
            "domain": "corner",
            "type": "vec3",
            "values": {
                "c0": [0.0, 0.0, 1.0], "c1": [0.0, 0.0, 1.0], "c2": [0.0, 0.0, 1.0],
                "c3": [0.0, 0.0, 1.0], "c4": [0.0, 0.0, 1.0], "c5": [0.0, 0.0, 1.0]
            }
        }),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "mesh.attribute_set",
        json!({
            "mesh": "rich",
            "name": "color",
            "domain": "corner",
            "type": "vec4",
            "values": {
                "c0": [1.0, 0.0, 0.0, 1.0], "c1": [0.0, 1.0, 0.0, 1.0], "c2": [0.0, 0.0, 1.0, 1.0],
                "c3": [1.0, 0.0, 0.0, 1.0], "c4": [0.0, 0.0, 1.0, 1.0], "c5": [1.0, 1.0, 0.0, 1.0]
            }
        }),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "scene.create",
        json!({"id": "rich_a", "kind": "mesh", "mesh": "rich", "material": "mat_a"}),
    );
    // Second entity sharing the same mesh asset with a different material.
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "scene.create",
        json!({"id": "rich_b", "kind": "mesh", "mesh": "rich", "material": "mat_b", "translation": [2.0, 0.0, 0.0]}),
    );
    // Same entity sharing exact same mesh+material exercises mesh dedup cache on export.
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "scene.create",
        json!({"id": "rich_c", "kind": "mesh", "mesh": "rich", "material": "mat_a", "translation": [4.0, 0.0, 0.0]}),
    );

    // Export GLB (exercises COLOR_0, NORMAL, TEXCOORD_0, material_slot, mesh dedup).
    let glb = dir.path("rich.glb");
    run_external(
        &registry,
        &scene,
        "io.export",
        json!({"output": glb.to_str().unwrap(), "format": "glb", "scale": 2.0}),
    );
    let (dst, imported) = run_edit(
        &registry,
        &Scene::default(),
        "io.import",
        json!({"file": glb.to_str().unwrap(), "scale": 0.5}),
    );
    assert_eq!(imported["materials"].as_array().unwrap().len(), 2);
    assert_eq!(imported["entities"].as_array().unwrap().len(), 3);
    assert!(dst.entities.contains_key("rich_a"));

    // Export OBJ with default Z-up and scale != 1.0 (exercises identity axis scale branch).
    let obj = dir.path("rich.obj");
    run_external(
        &registry,
        &scene,
        "io.export",
        json!({"output": obj.to_str().unwrap(), "format": "obj", "scale": 2.0}),
    );
    run_edit(
        &registry,
        &Scene::default(),
        "io.import",
        json!({"file": obj.to_str().unwrap(), "scale": 0.5}),
    );

    // Export PLY binary and ASCII with normals + UVs + colors.
    for (tag, ascii) in [("bin", false), ("asc", true)] {
        let ply = dir.path(&format!("rich-{tag}.ply"));
        run_external(
            &registry,
            &scene,
            "io.export",
            json!({"output": ply.to_str().unwrap(), "format": "ply", "ascii": ascii, "scale": 2.0}),
        );
        run_edit(
            &registry,
            &Scene::default(),
            "io.import",
            json!({"file": ply.to_str().unwrap(), "scale": 0.5}),
        );
    }

    // Export GLB with a collection instance to cover instance_omitted loss item.
    let (scene, _) = run_edit(&registry, &scene, "collection.create", json!({"id": "col"}));
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "collection.link",
        json!({"id": "col", "add": ["rich_a"]}),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "scene.create",
        json!({"id": "inst", "kind": "instance", "collection": "col"}),
    );
    let inst_glb = dir.path("inst.glb");
    let exp = run_external(
        &registry,
        &scene,
        "io.export",
        json!({"output": inst_glb.to_str().unwrap()}),
    );
    assert!(
        exp["loss_report"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["kind"] == "instance_omitted")
    );
}

// Regression #1 (review #268): PLY zero-byte rows, huge unknown element count, and negative/fractional list counts.
#[test]
fn review_268_ply_rejects_zero_byte_rows_huge_unknown_element_and_bad_list_lengths() {
    let dir = TempDir::new("rev268_ply");
    let registry = test_registry();

    let zero_row_verts = dir.path("zero_row.ply");
    fs::write(
        &zero_row_verts,
        "ply\nformat binary_little_endian 1.0\nelement vertex 8000000\nend_header\n",
    )
    .unwrap();
    let err = registry
        .run(
            "io.inspect",
            json!({"file": zero_row_verts.to_str().unwrap()}),
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile);

    let bogus_elem = dir.path("bogus.ply");
    fs::write(
        &bogus_elem,
        "ply\nformat binary_little_endian 1.0\nelement bogus 1000000000\nend_header\n",
    )
    .unwrap();
    let err = registry
        .run(
            "io.inspect",
            json!({"file": bogus_elem.to_str().unwrap()}),
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile);

    let neg_list = dir.path("neg_list.ply");
    let mut bytes = b"ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list float int vertex_indices\nend_header\n".to_vec();
    bytes.extend_from_slice(&[0u8; 36]);
    bytes.extend_from_slice(&(-1.0f32).to_le_bytes());
    fs::write(&neg_list, bytes).unwrap();
    let err = registry
        .run(
            "io.inspect",
            json!({"file": neg_list.to_str().unwrap()}),
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile);
}

// Regression #2 (review #268): Singular glTF node matrix must return io.invalid_file without panicking,
// and bufferView cannot read trailing bytes past buffer.byteLength.
#[test]
fn review_268_gltf_rejects_singular_matrix_and_truncates_buffer_to_declared_len() {
    let dir = TempDir::new("rev268_gltf");
    let registry = test_registry();

    let singular = dir.path("singular.gltf");
    fs::write(
        &singular,
        json!({
            "asset": {"version": "2.0"},
            "nodes": [{"name": "flat", "matrix": [0,0,0,0, 0,0,0,0, 0,0,0,0, 0,0,0,1]}]
        })
        .to_string(),
    )
    .unwrap();
    let err = registry
        .run(
            "io.inspect",
            json!({"file": singular.to_str().unwrap()}),
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile);

    let trailing = dir.path("trailing.glb");
    let doc = json!({
        "asset": {"version": "2.0"},
        "buffers": [{"byteLength": 12}],
        "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 36}],
        "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3"}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}]
    });
    let mut jb = serde_json::to_vec(&doc).unwrap();
    while jb.len() % 4 != 0 {
        jb.push(b' ');
    }
    let bin = [0u8; 36];
    let total = 12 + 8 + jb.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total);
    glb.extend_from_slice(&0x4654_6C67u32.to_le_bytes());
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total as u32).to_le_bytes());
    glb.extend_from_slice(&(jb.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    glb.extend_from_slice(&jb);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
    glb.extend_from_slice(&bin);
    fs::write(&trailing, glb).unwrap();
    let err = registry
        .run(
            "io.inspect",
            json!({"file": trailing.to_str().unwrap()}),
            None,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile);
}

// Regression #3 (review #268): Export must include bare "uv" corner layer and fold Transform.delta.
#[test]
fn review_268_export_preserves_bare_uv_layer_and_transform_delta() {
    let dir = TempDir::new("rev268_uv_delta");
    let registry = test_registry();
    let scene = Scene::default();
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "mesh.create",
        json!({
            "mesh": "tri",
            "positions": [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            "faces": [[0, 1, 2]]
        }),
    );
    let (scene, _) = run_edit(
        &registry,
        &scene,
        "mesh.attribute_set",
        json!({
            "mesh": "tri",
            "name": "uv",
            "domain": "corner",
            "type": "vec2",
            "values": {"c0": [0.1, 0.2], "c1": [0.8, 0.2], "c2": [0.1, 0.9]}
        }),
    );
    let (mut scene, _) = run_edit(
        &registry,
        &scene,
        "scene.create",
        json!({"id": "tri_obj", "kind": "mesh", "mesh": "tri", "translation": [1.0, 0.0, 0.0]}),
    );
    scene
        .entities
        .get_mut("tri_obj")
        .unwrap()
        .transform
        .delta
        .translation = [0.0, 5.0, 0.0];

    let obj = dir.path("bare_uv.obj");
    run_external(
        &registry,
        &scene,
        "io.export",
        json!({"output": obj.to_str().unwrap(), "format": "obj"}),
    );
    let text = fs::read_to_string(&obj).unwrap();
    assert!(
        text.contains("vt 0.1 0.2"),
        "expected bare uv exported: {text}"
    );
    assert!(
        text.contains("v 1 5 0"),
        "expected transform delta folded: {text}"
    );
}

// Regression #4 (review #268): ensure_writable must reject dangling symlinks and directories.
#[test]
fn review_268_export_rejects_dangling_symlink_and_directory() {
    let dir = TempDir::new("rev268_writable");
    let registry = test_registry();
    let scene = make_unit_cube_scene(&registry);

    let sub = dir.path("existing_dir.glb");
    fs::create_dir(&sub).unwrap();
    let err = registry
        .run(
            "io.export",
            json!({"output": sub.to_str().unwrap(), "overwrite": true}),
            Some(Project::of(&scene)),
        )
        .unwrap_err();
    assert_eq!(err.code, Code::IoInvalidFile);

    #[cfg(unix)]
    {
        let dangling = dir.path("dangling.glb");
        std::os::unix::fs::symlink(dir.path("does_not_exist.glb"), &dangling).unwrap();
        let err = registry
            .run(
                "io.export",
                json!({"output": dangling.to_str().unwrap(), "overwrite": false}),
                Some(Project::of(&scene)),
            )
            .unwrap_err();
        assert_eq!(err.code, Code::IoOutputExists);
    }
}
