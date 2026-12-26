//! Product subprocess and filesystem tests. Run in CI, not as local pure units.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture {
    root: PathBuf,
    manifest: PathBuf,
    manifest_hash: String,
    source: Vec<u8>,
    manifest_bytes: Vec<u8>,
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-model-package-it-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let source=br#"{
          "schema_version":1,"revision":18446744073709551615,"time_seconds":-0.0,
          "entities":{"root":{"name":"External measured model","parent":null,"transform":{"translation":[-0.0,1.0000000000000002,0],"rotation":[0,0,0,1],"scale":[1,1,1]},"content":{"kind":"mesh","geometry":{"kind":"asset","id":"mesh"},"material":null}}},
          "mesh_assets":{"mesh":{"vertices":{"a":[-0.0,0,0],"b":[1,0,0],"c":[0,1,0],"unused":[2,2,2]},"triangles":{"face":{"vertices":["a","b","c"],"uv_layers":{},"corner_normals":null,"material_slot":null}},"material_slots":[]}},
          "materials":{},"doors":{},"active_camera":null,"annotations":[]
        }
        "#.to_vec();
        let manifest_value = json!({"manifest_schema_version":1,"scene_file":"model.scene.json","scene_sha256":hash(&source),"scene_schema_version":1,
            "scene_profile":"formora-static-triangles-main-v1","producer_commit":"5761e683b01bb82e5efc3cfc931e40a3cc55a8c2","roots":["root"],"meters_per_unit":1.0,"up_axis":"Z","coordinate_system":"right_handed","capabilities":["triangle_meshes"],"display_exports":[]});
        let manifest_bytes = serde_json::to_vec_pretty(&manifest_value).unwrap();
        let manifest = root.join("manifest.json");
        fs::write(&manifest, &manifest_bytes).unwrap();
        fs::write(root.join("model.scene.json"), &source).unwrap();
        fs::write(
            root.join("existing-game-save.json"),
            b"existing game data must remain unchanged",
        )
        .unwrap();
        Self {
            root,
            manifest,
            manifest_hash: hash(&manifest_bytes),
            source,
            manifest_bytes,
        }
    }
    fn import(&self, output: &Path, expected: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(["model", "import", "--manifest"])
            .arg(&self.manifest)
            .args(["--expected-manifest-sha256", expected, "--output"])
            .arg(output)
            .output()
            .unwrap()
    }
    fn unchanged(&self) {
        assert_eq!(
            fs::read(self.root.join("model.scene.json")).unwrap(),
            self.source
        );
        assert_eq!(
            fs::read(self.root.join("existing-game-save.json")).unwrap(),
            b"existing game data must remain unchanged"
        );
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

/// The receipt of a success, or the answer with the error.
fn receipt(output: &Output, ok: bool) -> Value {
    assert_eq!(
        output.status.success(),
        ok,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(answer["ok"], ok);
    assert_eq!(answer["operation"], "model.import");
    if ok {
        assert_eq!(answer["result"]["ok"], true);
        answer["result"].clone()
    } else {
        assert!(answer.get("result").is_none());
        answer
    }
}

#[test]
fn cli_import_reopens_exact_source_and_rejects_existing_output() {
    let f = Fixture::new();
    let output = f.root.join("owned");
    let first = receipt(&f.import(&output, &f.manifest_hash), true);
    assert_eq!(first["manifest_sha256"], f.manifest_hash);
    assert_eq!(first["scene_sha256"], hash(&f.source));
    assert_eq!(first["roots"], json!(["root"]));
    assert_eq!(fs::read(output.join("model.scene.json")).unwrap(), f.source);
    assert_eq!(
        fs::read(output.join("manifest.json")).unwrap(),
        f.manifest_bytes
    );
    let reopened = formora::scene::Scene::load(&output.join("model.scene.json")).unwrap();
    assert_eq!(reopened.revision, u64::MAX);
    assert_eq!(
        reopened.entities["root"].transform.translation[0].to_bits(),
        (-0.0f64).to_bits()
    );
    assert_eq!(
        reopened.entities["root"].transform.translation[1].to_bits(),
        1.0000000000000002f64.to_bits()
    );
    assert_eq!(
        reopened.mesh_assets["mesh"].get().unwrap().triangles["face"].corner_normals,
        None
    );
    assert_eq!(first["counts"]["vertices"], 4);
    let second = receipt(&f.import(&output, &f.manifest_hash), false);
    assert_eq!(second["error"]["code"], "model.output_exists");
    assert!(second.get("saved_location").is_none());
    assert_eq!(fs::read(output.join("model.scene.json")).unwrap(), f.source);
    f.unchanged();
}

#[test]
fn changed_manifest_cannot_reuse_scene_hash_to_adopt_new_units_or_roots() {
    let f = Fixture::new();
    for (i, key, value) in [
        (0, "meters_per_unit", json!(2)),
        (1, "roots", json!(["other"])),
    ] {
        let mut changed: Value = serde_json::from_slice(&f.manifest_bytes).unwrap();
        changed[key] = value;
        fs::write(&f.manifest, serde_json::to_vec(&changed).unwrap()).unwrap();
        let output = f.root.join(format!("rejected-{i}"));
        let result = receipt(&f.import(&output, &f.manifest_hash), false);
        assert_eq!(result["error"]["code"], "model.hash_mismatch");
        let message = result["error"]["message"].as_str().unwrap();
        assert!(message.contains("manifest_hash"), "{message}");
        for key in [
            "scene_profile",
            "roots",
            "scene_sha256",
            "saved_location",
            "producer_commit",
        ] {
            assert!(result.get(key).is_none());
            assert!(result["error"].get(key).is_none());
        }
        assert!(!output.exists());
        f.unchanged();
    }
}

#[test]
fn missing_or_invalid_manifest_failure_never_claims_validated_values() {
    let f = Fixture::new();
    fs::remove_file(&f.manifest).unwrap();
    let output = f.root.join("missing");
    let result = receipt(&f.import(&output, &f.manifest_hash), false);
    assert_eq!(result["error"]["code"], "model.manifest_missing");
    assert!(result.get("observed_manifest_sha256").is_none());
    assert!(!output.exists());
    fs::write(&f.manifest, b"not JSON").unwrap();
    let result = receipt(&f.import(&output, &hash(b"not JSON")), false);
    assert_eq!(result["error"]["code"], "model.invalid_manifest");
    assert!(result.get("scene_profile").is_none());
    assert!(!output.exists());
    f.unchanged();
}

#[test]
fn schema_cli_returns_the_frozen_public_contracts() {
    let output = Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(["model", "schema"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(answer["operation"], "model.schema");
    let actual = &answer["result"];
    for (key, expected) in [
        (
            "manifest",
            include_str!("../../../schemas/model-package/manifest.schema.json"),
        ),
        (
            "receipt",
            include_str!("../../../schemas/model-package/receipt.schema.json"),
        ),
        (
            "import_request",
            include_str!("../../../schemas/model-package/import-request.schema.json"),
        ),
    ] {
        assert_eq!(
            actual[key],
            serde_json::from_str::<Value>(expected).unwrap()
        );
    }
}

#[test]
fn mcp_uses_the_same_import_receipts_and_preserves_the_open_scene() {
    let f = Fixture::new();
    let game = f.root.join("game.scene.json");
    formora::scene::Scene::default().save(&game).unwrap();
    let before = fs::read(&game).unwrap();
    let output = f.root.join("mcp-owned");
    let params = |expected: &str| json!({"manifest":f.manifest,"expected_manifest_sha256":expected,"output":output});
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"model-import-test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_run","arguments":{"operation":"model.import","input":params(&"0".repeat(64))}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ops_run","arguments":{"operation":"model.import","input":params(&f.manifest_hash)}}}),
    ];
    let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(["mcp", "--scene"])
        .arg(&game)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for request in requests {
            writeln!(stdin, "{request}").unwrap();
        }
    }
    let response = child.wait_with_output().unwrap();
    assert!(response.status.success());
    assert!(response.stderr.is_empty());
    let values: Vec<Value> = String::from_utf8(response.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(values.len(), 3);
    assert_eq!(values[1]["result"]["isError"], true);
    assert_eq!(values[1]["result"]["structuredContent"]["ok"], false);
    assert_eq!(values[2]["result"]["isError"], false);
    assert_eq!(values[2]["result"]["structuredContent"]["ok"], true);
    assert_eq!(fs::read(&game).unwrap(), before);
    assert_eq!(fs::read(output.join("model.scene.json")).unwrap(), f.source);
    f.unchanged();
}

struct D25Fixture {
    root: PathBuf,
    manifest: PathBuf,
    manifest_hash: String,
    source: Vec<u8>,
    manifest_bytes: Vec<u8>,
}

impl D25Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-d25-package-it-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let source = serde_json::to_vec_pretty(&json!({
            "schema_version": 1,
            "revision": 3,
            "time_seconds": -0.0,
            "entities": {
                "chair": {
                    "name": "D25 chair",
                    "parent": null,
                    "transform": {
                        "translation": [-0.0, 0.25, 0.0],
                        "rotation": {"kind": "euler", "angles": [0.0, 0.0, 0.0]},
                        "scale": [1.0, 1.0, 1.0]
                    },
                    "content": {
                        "kind": "mesh",
                        "geometry": {"kind": "asset", "id": "seat"},
                        "material": "wood"
                    }
                }
            },
            "mesh_assets": {
                "seat": {
                    "vertices": {
                        "v0": [0.0, 0.0, 0.0],
                        "v1": [0.5, 0.0, 0.0],
                        "v2": [0.5, 0.5, 0.0],
                        "v3": [0.0, 0.5, 0.0],
                        "v4": [0.0, 0.5, 0.4],
                        "isolated": [9.0, 9.0, 9.0]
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
                        "top": {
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
                                [1.0, 1.0, 0.0, 1.0]
                            ],
                            "normal": [0.0, 0.0, 1.0],
                            "smooth": true,
                            "material_slot": 0
                        }
                    },
                    "uv_layout": {"layers": ["uv0"], "active": "uv0"},
                    "material_slots": ["wood", "unused_trim"]
                }
            },
            "materials": {
                "wood": {"base_color": [0.5, 0.3, 0.1, 1.0], "roughness": 0.6, "metallic": 0.0},
                "unused_trim": {"base_color": [0.9, 0.8, 0.2, 1.0], "roughness": 0.2, "metallic": 1.0}
            },
            "doors": {},
            "active_camera": null,
            "annotations": []
        }))
        .unwrap();
        let manifest_value = json!({
            "manifest_schema_version": 1,
            "scene_file": "model.scene.json",
            "scene_sha256": hash(&source),
            "scene_schema_version": 1,
            "scene_profile": "formora-static-d25-v1",
            "producer_commit": "d25a2a7ed7c16fa8d61f70e9c2f65926e962303d",
            "roots": ["chair"],
            "meters_per_unit": 1.0,
            "up_axis": "Z",
            "coordinate_system": "right_handed",
            "capabilities": [
                "polygon_meshes",
                "loose_edges",
                "corner_uvs",
                "corner_normals",
                "corner_colors",
                "smooth_shading",
                "solid_color_materials"
            ],
            "display_exports": []
        });
        let manifest_bytes = serde_json::to_vec_pretty(&manifest_value).unwrap();
        let manifest = root.join("manifest.json");
        fs::write(&manifest, &manifest_bytes).unwrap();
        fs::write(root.join("model.scene.json"), &source).unwrap();
        Self {
            root,
            manifest,
            manifest_hash: hash(&manifest_bytes),
            source,
            manifest_bytes,
        }
    }

    fn import(&self, output: &Path, expected: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(["model", "import", "--manifest"])
            .arg(&self.manifest)
            .args(["--expected-manifest-sha256", expected, "--output"])
            .arg(output)
            .output()
            .unwrap()
    }
}

impl Drop for D25Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn d25_cli_and_mcp_import_reopen_match_receipt_and_preserve_all_data() {
    let f = D25Fixture::new();
    let cli_out = f.root.join("cli-owned");
    let mcp_out = f.root.join("mcp-owned");
    let cli_receipt = receipt(&f.import(&cli_out, &f.manifest_hash), true);

    assert_eq!(cli_receipt["scene_profile"], "formora-static-d25-v1");
    assert_eq!(
        cli_receipt["producer_commit"],
        "d25a2a7ed7c16fa8d61f70e9c2f65926e962303d"
    );
    assert_eq!(cli_receipt["manifest_sha256"], f.manifest_hash);
    assert_eq!(cli_receipt["scene_sha256"], hash(&f.source));
    assert_eq!(cli_receipt["counts"]["entities"], 1);
    assert_eq!(cli_receipt["counts"]["mesh_assets"], 1);
    assert_eq!(cli_receipt["counts"]["vertices"], 6);
    assert_eq!(cli_receipt["counts"]["triangles"], 0);
    assert_eq!(cli_receipt["counts"]["polygons"], 1);
    assert_eq!(cli_receipt["counts"]["edges"], 5);
    assert_eq!(cli_receipt["counts"]["materials"], 2);

    // Raw source bytes preserved verbatim and reopenable
    let saved_scene = fs::read(cli_out.join("model.scene.json")).unwrap();
    assert_eq!(saved_scene, f.source);
    assert_eq!(hash(&saved_scene), hash(&f.source));
    assert_eq!(
        fs::read(cli_out.join("manifest.json")).unwrap(),
        f.manifest_bytes
    );
    let reopened = formora::scene::Scene::load(&cli_out.join("model.scene.json")).unwrap();
    let seat = reopened.mesh_assets["seat"].get().unwrap();
    assert_eq!(seat.vertices.len(), 6);
    assert!(seat.vertices.contains_key("isolated"));
    assert_eq!(seat.material_slots.len(), 2);
    assert_eq!(seat.material_slots[1].as_deref(), Some("unused_trim"));
    assert_eq!(seat.edges.len(), 5);
    assert_eq!(seat.polygons.len(), 1);
    assert!(seat.polygons["top"].corner_colors.is_some());

    // MCP ops_run produces identical receipt JSON modulo saved_location
    let game = f.root.join("project.scene.json");
    formora::scene::Scene::default().save(&game).unwrap();
    let before_game = fs::read(&game).unwrap();
    let params = json!({
        "manifest": f.manifest,
        "expected_manifest_sha256": f.manifest_hash,
        "output": mcp_out,
    });
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"d25-test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_run","arguments":{"operation":"model.import","input":params}}}),
    ];
    let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(["mcp", "--scene"])
        .arg(&game)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for request in requests {
            writeln!(stdin, "{request}").unwrap();
        }
    }
    let response = child.wait_with_output().unwrap();
    assert!(response.status.success());
    let values: Vec<Value> = String::from_utf8(response.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(values[1]["result"]["isError"], false);
    let mut mcp_receipt = values[1]["result"]["structuredContent"]["result"].clone();
    let mut cli_cmp = cli_receipt.clone();
    mcp_receipt
        .as_object_mut()
        .unwrap()
        .remove("saved_location");
    cli_cmp.as_object_mut().unwrap().remove("saved_location");
    assert_eq!(mcp_receipt, cli_cmp);
    assert_eq!(fs::read(&game).unwrap(), before_game);
}

#[test]
fn d25_cli_rejects_hash_mismatch_without_creating_output() {
    let f = D25Fixture::new();
    let out = f.root.join("should-not-exist");
    let err = receipt(&f.import(&out, &"0".repeat(64)), false);
    assert_eq!(err["error"]["code"], "model.hash_mismatch");
    assert!(!out.exists());
}
