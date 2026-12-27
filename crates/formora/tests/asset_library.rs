//! End-to-end acceptance tests for issue #195 (`0.9-01`: asset libraries, dependencies, checks).
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-asset-lib-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn init_project(&self, name: &str) -> String {
        self.ok(&["project", "init", "--project", name]);
        name.to_owned()
    }

    fn run_cli(&self, args: &[&str], stdin_bytes: &[u8]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_formora"));
        cmd.args(args)
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        std::thread::scope(|scope| {
            scope.spawn(move || stdin.write_all(stdin_bytes));
            child.wait_with_output().unwrap()
        })
    }

    #[track_caller]
    fn answer(&self, args: &[&str], stdin_bytes: &[u8], exit: i32) -> Value {
        let output = self.run_cli(args, stdin_bytes);
        assert_eq!(
            output.status.code(),
            Some(exit),
            "{args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("stdout must be one JSON document")
    }

    #[track_caller]
    fn ok(&self, args: &[&str]) -> Value {
        let doc = self.answer(args, b"", 0);
        assert_eq!(doc["ok"], true, "{doc}");
        doc
    }

    #[track_caller]
    fn op_ok(&self, project: &str, op: &str, input: &Value) -> Value {
        let text = input.to_string();
        let doc = self.answer(
            &["ops", "run", op, "--project", project, "--input", &text],
            b"",
            0,
        );
        assert_eq!(doc["ok"], true, "{op}: {doc}");
        doc
    }

    #[track_caller]
    fn op_exit(&self, project: &str, op: &str, input: &Value, exit: i32) -> Value {
        let text = input.to_string();
        self.answer(
            &["ops", "run", op, "--project", project, "--input", &text],
            b"",
            exit,
        )
    }

    #[track_caller]
    fn op_err(&self, project: &str, op: &str, input: &Value, expected_code: &str) -> Value {
        let doc = self.op_exit(project, op, input, 1);
        assert_eq!(doc["ok"], false, "{op}: {doc}");
        assert_eq!(doc["error"]["code"], expected_code, "{op}: {doc}");
        doc
    }

    fn read_doc(&self, project: &str) -> Value {
        let bytes = fs::read(self.path(project).join("project.json")).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn write_doc(&self, project: &str, doc: &Value) {
        let mut bytes = serde_json::to_vec_pretty(doc).unwrap();
        bytes.push(b'\n');
        fs::write(self.path(project).join("project.json"), bytes).unwrap();
    }

    fn revision(&self, project: &str) -> u64 {
        self.read_doc(project)["revision"].as_u64().unwrap()
    }

    fn dir_hashes(&self, project: &str) -> BTreeMap<PathBuf, String> {
        fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    let bytes = fs::read(&path).unwrap();
                    let rel = path.strip_prefix(root).unwrap().to_path_buf();
                    out.insert(rel, format!("{:x}", Sha256::digest(&bytes)));
                }
            }
        }
        let root = self.path(project);
        let mut out = BTreeMap::new();
        walk(&root, &root, &mut out);
        out
    }

    fn assets_file_count(&self, project: &str) -> usize {
        let dir = self.path(project).join("assets");
        if !dir.is_dir() {
            return 0;
        }
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_file())
            .count()
    }

    fn create_mesh_chair(&self, project: &str, entity_id: &str) -> String {
        self.op_ok(
            project,
            "mesh.primitive_cube",
            &json!({"mesh": entity_id, "size": [0.5, 0.5, 0.9]}),
        );
        let doc = self.read_doc(project);
        doc["mesh_assets"][entity_id]["asset"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn ac1_three_project_chain_deps_forward_and_reverse() {
    let ws = Workspace::new();
    let proj_c = ws.init_project("C.formora");
    ws.create_mesh_chair(&proj_c, "chair_c");

    let proj_b = ws.init_project("B.formora");
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &proj_b,
        "--name",
        "lib_c",
        "--path",
        "../C.formora",
    ]);
    ws.ok(&[
        "asset",
        "link",
        "--project",
        &proj_b,
        "--library",
        "lib_c",
        "--id",
        "chair_c",
        "--as",
        "chair_b",
    ]);

    let proj_a = ws.init_project("A.formora");
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &proj_a,
        "--name",
        "lib_b",
        "--path",
        "../B.formora",
    ]);
    ws.ok(&[
        "asset",
        "link",
        "--project",
        &proj_a,
        "--library",
        "lib_b",
        "--id",
        "chair_b",
        "--as",
        "chair_a",
    ]);

    // Forward from A -> B -> C returns exactly 2 layers.
    let fwd = ws.ok(&[
        "asset",
        "deps",
        "--project",
        &proj_a,
        "--id",
        "chair_a",
        "--direction",
        "forward",
        "--depth",
        "8",
    ]);
    let fwd_layers = fwd["result"]["layers"].as_array().unwrap();
    assert_eq!(fwd_layers.len(), 2, "{fwd}");
    assert!(
        fwd_layers[0]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "chair_b"),
        "{fwd}"
    );
    assert!(
        fwd_layers[1]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "chair_c"),
        "{fwd}"
    );

    // Reverse from C returns B (layer 1) and A (layer 2) without writing to C.
    let c_before = ws.dir_hashes(&proj_c);
    let rev = ws.ok(&[
        "asset",
        "deps",
        "--project",
        &proj_c,
        "--id",
        "chair_c",
        "--direction",
        "reverse",
        "--depth",
        "8",
    ]);
    let rev_layers = rev["result"]["layers"].as_array().unwrap();
    assert_eq!(rev_layers.len(), 2, "{rev}");
    assert!(
        rev_layers[0]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "chair_b"),
        "{rev}"
    );
    assert!(
        rev_layers[1]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["id"] == "chair_a"),
        "{rev}"
    );
    assert_eq!(ws.dir_hashes(&proj_c), c_before);
}

#[test]
fn ac2_append_survives_deleted_library_with_identical_volume() {
    let ws = Workspace::new();
    let props = ws.init_project("props.formora");
    ws.create_mesh_chair(&props, "chair");
    ws.op_ok(
        &props,
        "uv.pack",
        &json!({"mesh": "chair", "margin": 0.005}),
    );
    let src_vol = ws.op_ok(&props, "measure.mesh", &json!({"ids": ["chair"]}))["result"]["volume"]
        .as_f64()
        .unwrap();

    let game = ws.init_project("game.formora");
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &game,
        "--name",
        "props",
        "--path",
        "../props.formora",
    ]);
    ws.ok(&[
        "asset",
        "append",
        "--project",
        &game,
        "--library",
        "props",
        "--id",
        "chair",
        "--as",
        "chair_local",
    ]);

    // Delete the entire source library folder.
    fs::remove_dir_all(ws.path(&props)).unwrap();
    assert!(!ws.path(&props).exists());

    // validate.run passes with 0 issues.
    let val = ws.op_ok(&game, "validate.run", &json!({}));
    assert_eq!(val["result"]["passed"], true, "{val}");
    assert_eq!(
        val["result"]["problems"].as_array().unwrap().len(),
        0,
        "{val}"
    );

    // measure.mesh volume matches source within 1e-9.
    let dst_vol =
        ws.op_ok(&game, "measure.mesh", &json!({"ids": ["chair_local"]}))["result"]["volume"]
            .as_f64()
            .unwrap();
    assert!(
        (dst_vol - src_vol).abs() <= 1e-9,
        "src={src_vol} dst={dst_vol}"
    );
}

#[test]
fn ac3_tampered_source_asset_reports_single_hash_mismatch_and_exits_2() {
    let ws = Workspace::new();
    let props = ws.init_project("props.formora");
    let mesh_sha = ws.create_mesh_chair(&props, "chair");

    let game = ws.init_project("game.formora");
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &game,
        "--name",
        "props",
        "--path",
        "../props.formora",
    ]);
    ws.ok(&[
        "asset",
        "link",
        "--project",
        &game,
        "--library",
        "props",
        "--id",
        "chair",
        "--as",
        "chair1",
    ]);

    // Tamper 1 byte in the source library's mesh asset file.
    let asset_path = ws.path(&props).join("assets").join(&mesh_sha);
    let mut bytes = fs::read(&asset_path).unwrap();
    if let Some(last) = bytes.last_mut() {
        *last ^= 0x01;
    }
    fs::write(&asset_path, bytes).unwrap();

    // asset.check returns exit 2, ok=true, passed=false, hash_mismatch count = 1.
    let check = ws.op_exit(&game, "asset.check", &json!({}), 2);
    assert_eq!(check["ok"], true, "{check}");
    assert_eq!(check["result"]["passed"], false, "{check}");
    assert_eq!(check["result"]["counts"]["hash_mismatch"], 1, "{check}");
}

#[test]
fn ac4_mutual_library_link_returns_asset_cycle_without_changing_revision() {
    let ws = Workspace::new();
    let proj_a = ws.init_project("A.formora");
    let proj_b = ws.init_project("B.formora");

    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &proj_a,
        "--name",
        "b",
        "--path",
        "../B.formora",
    ]);
    let rev_b_before = ws.revision(&proj_b);

    ws.op_err(
        &proj_b,
        "asset.add_library",
        &json!({"name": "a", "path": "../A.formora"}),
        "asset.cycle",
    );
    assert_eq!(ws.revision(&proj_b), rev_b_before);

    // Self-reference is also rejected with asset.cycle.
    ws.op_err(
        &proj_b,
        "asset.add_library",
        &json!({"name": "self_ref", "path": "."}),
        "asset.cycle",
    );
    assert_eq!(ws.revision(&proj_b), rev_b_before);
}

#[test]
fn ac5_transform_override_shifts_bounds_center_and_leaves_source_untouched() {
    let ws = Workspace::new();
    let props = ws.init_project("props.formora");
    ws.create_mesh_chair(&props, "table");
    let src_hashes = ws.dir_hashes(&props);
    let src_center =
        ws.op_ok(&props, "measure.bounds", &json!({"ids": ["table"]}))["result"]["center"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect::<Vec<_>>();

    let game = ws.init_project("game.formora");
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &game,
        "--name",
        "props",
        "--path",
        "../props.formora",
    ]);
    ws.ok(&[
        "asset",
        "link",
        "--project",
        &game,
        "--library",
        "props",
        "--id",
        "table",
        "--as",
        "table_moved",
        "--transform",
        r#"{"translation":[2.0,0.0,0.0]}"#,
    ]);

    let dst_center = ws.op_ok(&game, "measure.bounds", &json!({"ids": ["table_moved"]}))["result"]
        ["center"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect::<Vec<_>>();

    assert!((dst_center[0] - src_center[0] - 2.0).abs() <= 1e-9);
    assert!((dst_center[1] - src_center[1]).abs() <= 1e-9);
    assert!((dst_center[2] - src_center[2]).abs() <= 1e-9);

    // Source project SHA-256 of every file is completely unchanged.
    assert_eq!(ws.dir_hashes(&props), src_hashes);
}

#[test]
fn ac6_append_same_asset_twice_deduplicates_assets_store() {
    let ws = Workspace::new();
    let props = ws.init_project("props.formora");
    ws.create_mesh_chair(&props, "chair");

    let game = ws.init_project("game.formora");
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &game,
        "--name",
        "props",
        "--path",
        "../props.formora",
    ]);
    let count0 = ws.assets_file_count(&game);
    assert_eq!(count0, 0);

    ws.ok(&[
        "asset",
        "append",
        "--project",
        &game,
        "--library",
        "props",
        "--id",
        "chair",
        "--as",
        "c1",
    ]);
    let count1 = ws.assets_file_count(&game);
    assert_eq!(count1, 1, "first append should add 1 binary mesh blob");

    ws.ok(&[
        "asset",
        "append",
        "--project",
        &game,
        "--library",
        "props",
        "--id",
        "chair",
        "--as",
        "c2",
    ]);
    let count2 = ws.assets_file_count(&game);
    assert_eq!(count2, count1, "second append must deduplicate assets/");
}

#[test]
fn ac7_search_paginates_1000_assets_into_10_unique_pages() {
    let ws = Workspace::new();
    let lib = ws.init_project("biglib.formora");
    let ops: Vec<Value> = (0..1000)
        .map(|i| {
            json!({
                "operation": "scene.create",
                "input": {"id": format!("item_{i:04}"), "kind": "empty"}
            })
        })
        .collect();
    ws.op_ok(&lib, "batch.run", &json!({"operations": ops}));

    let game = ws.init_project("game.formora");
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &game,
        "--name",
        "big",
        "--path",
        "../biglib.formora",
    ]);

    let mut seen = std::collections::BTreeSet::new();
    for page in 0..10 {
        let offset = page * 100;
        let res = ws.op_ok(
            &game,
            "asset.search",
            &json!({"library": "big", "kind": "entity", "offset": offset, "limit": 100}),
        );
        assert_eq!(res["result"]["total"], 1000, "{res}");
        let items = res["result"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 100, "page {page}");
        for item in items {
            let id = item["id"].as_str().unwrap().to_owned();
            assert!(seen.insert(id), "duplicate id on page {page}");
        }
        if page < 9 {
            assert_eq!(res["result"]["has_more"], true);
            assert_eq!(res["result"]["next_offset"], (page + 1) * 100);
        } else {
            assert_eq!(res["result"]["has_more"], false);
            assert!(res["result"]["next_offset"].is_null());
        }
    }
    assert_eq!(seen.len(), 1000);
}

#[test]
fn epic10_step3_and_error_paths_and_relink_and_naming_and_tags() {
    let ws = Workspace::new();
    let props = ws.init_project("props.formora");
    ws.op_ok(
        &props,
        "batch.run",
        &json!({
            "operations": [
                {"operation": "mesh.primitive_cube", "input": {"mesh": "table", "size": [1.2, 0.8, 0.75]}},
                {"operation": "mesh.primitive_cube", "input": {"mesh": "chair", "size": [0.45, 0.45, 0.85]}}
            ]
        }),
    );

    // Add tags in props.formora for asset.search --tag
    let mut props_doc = ws.read_doc(&props);
    props_doc["asset_tags"] = json!({
        "entity/table": ["furniture"],
        "entity/chair": ["furniture", "seating"]
    });
    ws.write_doc(&props, &props_doc);

    let game = ws.init_project("game.formora");
    let added = ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &game,
        "--name",
        "props",
        "--path",
        "../props.formora",
    ]);
    assert_eq!(added["result"]["path"], "../props.formora");

    // Duplicate library name
    ws.op_err(
        &game,
        "asset.add_library",
        &json!({"name": "props", "path": "../props.formora"}),
        "asset.library_exists",
    );

    // Nonexistent library path
    ws.op_err(
        &game,
        "asset.add_library",
        &json!({"name": "missing", "path": "../nope.formora"}),
        "asset.library_not_found",
    );

    // Search by tag
    let tagged = ws.op_ok(
        &game,
        "asset.search",
        &json!({"library": "props", "tag": "seating"}),
    );
    assert_eq!(tagged["result"]["total"], 1, "{tagged}");
    assert_eq!(tagged["result"]["items"][0]["id"], "chair");

    // Unsupported override
    ws.op_err(
        &game,
        "asset.link",
        &json!({"library": "props", "id": "table", "overrides": {"name": "hack"}}),
        "asset.override_unsupported",
    );

    // Missing asset ID
    ws.op_err(
        &game,
        "asset.link",
        &json!({"library": "props", "id": "nonexistent"}),
        "asset.not_found",
    );

    // Epic #10 Step 3: link table, append chair, check passes with 0 issues
    ws.ok(&[
        "asset",
        "link",
        "--project",
        &game,
        "--library",
        "props",
        "--id",
        "table",
        "--as",
        "table1",
    ]);
    ws.ok(&[
        "asset",
        "append",
        "--project",
        &game,
        "--library",
        "props",
        "--id",
        "chair",
        "--as",
        "chair1",
    ]);

    let check_ok = ws.ok(&["asset", "check", "--project", &game]);
    assert_eq!(check_ok["result"]["passed"], true, "{check_ok}");
    assert_eq!(check_ok["result"]["total_issues"], 0, "{check_ok}");

    // Naming check valid & failing & invalid regex
    let naming_ok = ws.op_ok(
        &game,
        "asset.check",
        &json!({"naming": "^[a-z][a-z0-9_]*$"}),
    );
    assert_eq!(naming_ok["result"]["passed"], true, "{naming_ok}");

    let naming_fail = ws.op_exit(&game, "asset.check", &json!({"naming": "^chair.*$"}), 2);
    assert_eq!(naming_fail["ok"], true);
    assert_eq!(naming_fail["result"]["passed"], false);
    assert!(
        naming_fail["result"]["counts"]["naming"].as_u64().unwrap() >= 1,
        "{naming_fail}"
    );

    ws.op_err(
        &game,
        "asset.check",
        &json!({"naming": "[unclosed"}),
        "asset.invalid_pattern",
    );

    // Modify source entity in props.formora -> asset.check warns asset.source_changed & exits 2
    ws.op_ok(
        &props,
        "scene.set_transform",
        &json!({"id": "table", "translation": [0, 0, 1]}),
    );
    let changed_check = ws.op_exit(&game, "asset.check", &json!({}), 2);
    assert_eq!(
        changed_check["result"]["counts"]["hash_mismatch"], 1,
        "{changed_check}"
    );
    assert!(
        changed_check["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "asset.source_changed"),
        "{changed_check}"
    );

    // Accept changes with relink -> check passes again!
    ws.ok(&[
        "asset",
        "relink",
        "--project",
        &game,
        "--library",
        "props",
        "--accept-changes",
        "true",
    ]);
    let after_relink = ws.ok(&["asset", "check", "--project", &game]);
    assert_eq!(after_relink["result"]["passed"], true, "{after_relink}");

    // Relink to a new library path props2.formora
    let props2 = ws.init_project("props2.formora");
    ws.op_ok(
        &props2,
        "batch.run",
        &json!({
            "operations": [
                {"operation": "mesh.primitive_cube", "input": {"mesh": "table", "size": [1.2, 0.8, 0.75]}}
            ]
        }),
    );
    let relinked = ws.ok(&[
        "asset",
        "relink",
        "--project",
        &game,
        "--library",
        "props",
        "--path",
        "../props2.formora",
    ]);
    assert_eq!(relinked["result"]["path"], "../props2.formora");

    // Visibility override hides linked element in evaluated scene (measure.bounds returns null min/max when omitted)
    let game_vis = ws.init_project("game_vis.formora");
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &game_vis,
        "--name",
        "props",
        "--path",
        "../props.formora",
    ]);
    ws.ok(&[
        "asset",
        "link",
        "--project",
        &game_vis,
        "--library",
        "props",
        "--id",
        "table",
        "--as",
        "hidden_table",
        "--visible",
        "false",
    ]);
    let bounds_vis = ws.op_ok(&game_vis, "measure.bounds", &json!({}));
    assert!(bounds_vis["result"]["min"].is_null(), "{bounds_vis}");

    // Material override applies local material to linked entity
    let game_mat = ws.init_project("game_mat.formora");
    ws.op_ok(
        &game_mat,
        "material.set",
        &json!({"id": "red", "base_color": [1.0, 0.0, 0.0, 1.0], "roughness": 0.4, "metallic": 0.0}),
    );
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &game_mat,
        "--name",
        "props",
        "--path",
        "../props.formora",
    ]);
    ws.ok(&[
        "asset",
        "link",
        "--project",
        &game_mat,
        "--library",
        "props",
        "--id",
        "table",
        "--as",
        "red_table",
        "--material",
        "red",
    ]);
    let mat_doc = ws.read_doc(&game_mat);
    assert_eq!(
        mat_doc["entities"]["red_table"]["content"]["material"],
        "red"
    );

    // Retarget single link with --id and --source-id
    ws.ok(&[
        "asset",
        "relink",
        "--project",
        &game_mat,
        "--library",
        "props",
        "--id",
        "red_table",
        "--source-id",
        "chair",
    ]);
    let relink_doc = ws.read_doc(&game_mat);
    assert_eq!(relink_doc["asset_links"]["red_table"]["source_id"], "chair");

    // Unused material is reported by asset.check
    ws.op_ok(
        &game_mat,
        "material.set",
        &json!({"id": "orphan_mat", "base_color": [0.2, 0.2, 0.2, 1.0], "roughness": 0.5, "metallic": 0.0}),
    );
    let unused_check = ws.op_exit(&game_mat, "asset.check", &json!({}), 2);
    assert_eq!(
        unused_check["result"]["counts"]["unused"], 1,
        "{unused_check}"
    );

    // Offline opening: deleting source library after link still allows measure.bounds,
    // while asset.check reports missing_file with exit 2.
    fs::remove_dir_all(ws.path(&props)).unwrap();
    let offline_bounds = ws.op_ok(&game_mat, "measure.bounds", &json!({"ids": ["red_table"]}));
    assert!(
        offline_bounds["result"]["min"].is_array(),
        "{offline_bounds}"
    );
    let offline_check = ws.op_exit(&game_mat, "asset.check", &json!({}), 2);
    assert!(
        offline_check["result"]["counts"]["missing_file"]
            .as_u64()
            .unwrap()
            >= 1,
        "{offline_check}"
    );
}

#[test]
fn asset_check_detects_missing_id_and_cycle_in_tampered_project() {
    let ws = Workspace::new();
    let lib = ws.init_project("lib.formora");
    ws.create_mesh_chair(&lib, "chair");

    let game = ws.init_project("game.formora");
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &game,
        "--name",
        "lib",
        "--path",
        "../lib.formora",
    ]);
    ws.ok(&[
        "asset",
        "link",
        "--project",
        &game,
        "--library",
        "lib",
        "--id",
        "chair",
        "--as",
        "chair_link",
    ]);

    // Delete chair from lib.formora -> game.formora check flags missing_id.
    ws.op_ok(&lib, "scene.delete", &json!({"id": "chair"}));
    let missing_check = ws.op_exit(&game, "asset.check", &json!({}), 2);
    assert_eq!(
        missing_check["result"]["counts"]["missing_id"], 1,
        "{missing_check}"
    );

    // Manually inject a mutual library edge lib -> game -> lib -> cycle detected by check & link.
    let mut lib_doc = ws.read_doc(&lib);
    lib_doc["asset_libraries"] = json!({"game": {"path": "../game.formora"}});
    ws.write_doc(&lib, &lib_doc);
    let cycle_check = ws.op_exit(&game, "asset.check", &json!({}), 2);
    assert!(
        cycle_check["result"]["counts"]["cycle"].as_u64().unwrap() >= 1,
        "{cycle_check}"
    );
}

#[test]
fn regression_325_unchecked_check_handles_short_and_utf8_sha256() {
    let ws = Workspace::new();
    let lib = ws.init_project("lib.formora");
    ws.create_mesh_chair(&lib, "chair");

    let game = ws.init_project("game.formora");
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &game,
        "--name",
        "lib",
        "--path",
        "../lib.formora",
    ]);
    ws.ok(&[
        "asset",
        "link",
        "--project",
        &game,
        "--library",
        "lib",
        "--id",
        "chair",
        "--as",
        "chair_link",
    ]);

    // Short SHA-256 and multi-byte UTF-8 SHA-256 must not panic asset.check.
    for bad_sha in ["abc", "éééééééé"] {
        let mut doc = ws.read_doc(&game);
        doc["asset_links"]["chair_link"]["sha256"] = json!(bad_sha);
        ws.write_doc(&game, &doc);
        let check = ws.op_exit(&game, "asset.check", &json!({}), 2);
        assert_eq!(check["ok"], true, "sha={bad_sha}: {check}");
        assert_eq!(check["result"]["passed"], false, "sha={bad_sha}: {check}");
        assert!(
            check["result"]["counts"]["hash_mismatch"].as_u64().unwrap() >= 1,
            "sha={bad_sha}: {check}"
        );
    }
}

#[test]
fn regression_325_path_traversal_asset_hash_rejected_without_reading_outside() {
    let ws = Workspace::new();
    let secret_path = ws.path("secret.txt");
    fs::write(&secret_path, b"TOP_SECRET_OUTSIDE_PROJECT").unwrap();

    let lib = ws.init_project("lib.formora");
    let mut lib_doc = ws.read_doc(&lib);
    lib_doc["mesh_assets"] = json!({"evil": {"asset": "../../secret.txt"}});
    ws.write_doc(&lib, &lib_doc);

    let game = ws.init_project("game.formora");
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &game,
        "--name",
        "lib",
        "--path",
        "../lib.formora",
    ]);

    // asset.link on a library mesh with a traversal asset path must fail cleanly without reading secret.txt.
    let link_err = ws.op_err(
        &game,
        "asset.link",
        &json!({"library": "lib", "id": "evil"}),
        "project.corrupt",
    );
    assert!(!link_err.to_string().contains("TOP_SECRET_OUTSIDE_PROJECT"));

    // asset.check on an unchecked tampered cache_asset must flag hash_mismatch without reading outside assets/.
    let mut game_doc = ws.read_doc(&game);
    game_doc["asset_links"] = json!({
        "evil_link": {
            "library": "lib",
            "source_id": "evil",
            "kind": "mesh",
            "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
            "cache_asset": "../secret.txt"
        }
    });
    ws.write_doc(&game, &game_doc);
    let check = ws.op_exit(&game, "asset.check", &json!({}), 2);
    assert_eq!(check["ok"], true, "{check}");
    assert!(!check.to_string().contains("TOP_SECRET_OUTSIDE_PROJECT"));
    assert!(
        check["result"]["counts"]["hash_mismatch"].as_u64().unwrap() >= 1,
        "{check}"
    );
}

#[test]
fn regression_325_override_kind_checks_and_evaluated_visibility_scope() {
    let ws = Workspace::new();
    let lib = ws.init_project("lib.formora");
    ws.op_ok(
        &lib,
        "material.set",
        &json!({"id": "wood", "base_color": [0.5, 0.3, 0.1, 1.0], "roughness": 0.6, "metallic": 0.0}),
    );
    ws.op_ok(
        &lib,
        "scene.create",
        &json!({"id": "pivot", "kind": "empty"}),
    );

    let game = ws.init_project("game.formora");
    ws.op_ok(
        &game,
        "material.set",
        &json!({"id": "red", "base_color": [1.0, 0.0, 0.0, 1.0], "roughness": 0.4, "metallic": 0.0}),
    );
    ws.ok(&[
        "asset",
        "add-library",
        "--project",
        &game,
        "--name",
        "lib",
        "--path",
        "../lib.formora",
    ]);

    // Material link rejects visible and material overrides.
    ws.op_err(
        &game,
        "asset.link",
        &json!({"library": "lib", "id": "wood", "kind": "material", "visible": false}),
        "asset.override_unsupported",
    );
    ws.op_err(
        &game,
        "asset.link",
        &json!({"library": "lib", "id": "wood", "kind": "material", "material": "red"}),
        "asset.override_unsupported",
    );
    // Empty entity link rejects material override.
    ws.op_err(
        &game,
        "asset.link",
        &json!({"library": "lib", "id": "pivot", "kind": "entity", "material": "red"}),
        "asset.override_unsupported",
    );

    // Manually craft a material AssetLink sharing the same ID as a visible cube entity:
    // its overrides must NOT bleed onto the entity during evaluation.
    ws.op_ok(
        &game,
        "scene.create",
        &json!({"id": "shared_id", "kind": "cube", "size": [1.0, 1.0, 1.0]}),
    );
    let mut doc = ws.read_doc(&game);
    let fake_sha = "0".repeat(64);
    doc["asset_links"] = json!({
        "shared_id": {
            "library": "lib",
            "source_id": "wood",
            "kind": "material",
            "sha256": fake_sha,
            "cache_asset": fake_sha,
            "overrides": { "visible": false }
        }
    });
    ws.write_doc(&game, &doc);
    let bounds = ws.op_ok(&game, "measure.bounds", &json!({}));
    assert!(
        bounds["result"]["min"].is_array(),
        "material asset link override must not hide entity with same ID: {bounds}"
    );
}
