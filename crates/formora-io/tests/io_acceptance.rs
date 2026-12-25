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
        let uvs = [
            [0.0, 0.0],
            [1.0, 0.0],
            [1.0, 1.0],
            [0.0, 1.0],
        ];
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
            for ch in 0..4 {
                assert!(
                    (got[ch] - src_colors[i][ch]).abs() <= 1.0 / 255.0 + 1e-9,
                    "{tag} corner {i} ch {ch}: {} vs {}",
                    got[ch],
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
        positions
            .iter()
            .any(|p| (p[0] - 0.0).abs() < 1e-6 && (p[1] - 1.0).abs() < 1e-6 && (p[2] - 0.0).abs() < 1e-6),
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
    let registry = test_registry();
    let scene = make_quad_cube_scene(&registry);

    for (format, ext) in [
        ("gltf", "gltf"),
        ("glb", "glb"),
        ("obj", "obj"),
        ("stl", "stl"),
        ("ply", "ply"),
    ] {
        let a = dir.path(&format!("run_a.{ext}"));
        let b = dir.path(&format!("run_b.{ext}"));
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
                fs::read(dir.path("run_a.bin")).unwrap(),
                fs::read(dir.path("run_b.bin")).unwrap(),
                "non-deterministic .bin for gltf"
            );
        }
        if format == "obj" {
            let mtl_a = dir.path("run_a.mtl");
            let mtl_b = dir.path("run_b.mtl");
            if mtl_a.exists() || mtl_b.exists() {
                assert_eq!(fs::read(mtl_a).unwrap(), fs::read(mtl_b).unwrap());
            }
        }
    }
}
