//! End-to-end tests for issue #199: `diff.projects`, `merge.run`, and `merge.resolve`.
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-diff-merge-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap()
    }

    #[track_caller]
    fn json(&self, args: &[&str], expected_exit: i32) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "args: {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("stdout must be a single JSON document")
    }

    fn init(&self, name: &str) -> PathBuf {
        let dir = self.path(name);
        let ans = self.json(&["project", "init", "--project", name], 0);
        assert_eq!(ans["ok"], true);
        dir
    }

    fn copy_project(&self, from: &str, to: &str) {
        copy_dir(&self.path(from), &self.path(to));
    }

    fn doc(&self, name: &str) -> Value {
        let bytes = fs::read(self.path(name).join("project.json")).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn raw_doc(&self, name: &str) -> String {
        fs::read_to_string(self.path(name).join("project.json")).unwrap()
    }

    fn batch(&self, project: &str, ops: Value) {
        let payload = json!({ "operations": ops }).to_string();
        let ans = self.json(
            &[
                "ops",
                "run",
                "batch.run",
                "--project",
                project,
                "--input",
                &payload,
            ],
            0,
        );
        assert_eq!(ans["ok"], true);
    }

    fn setup_base_scene(&self, name: &str) {
        self.init(name);
        self.batch(
            name,
            json!([
                {"operation": "material.set", "input": {"id": "wood", "base_color": [0.6, 0.4, 0.2, 1.0], "roughness": 0.7, "metallic": 0.0}},
                {"operation": "material.set", "input": {"id": "stone", "base_color": [0.5, 0.5, 0.5, 1.0], "roughness": 0.9, "metallic": 0.0}},
                {"operation": "scene.create", "input": {"id": "table", "kind": "cube", "size": [2.0, 1.0, 0.8], "material": "wood", "translation": [0.0, 0.0, 0.4]}},
                {"operation": "scene.create", "input": {"id": "chair", "kind": "cube", "size": [0.5, 0.5, 0.9], "material": "wood", "translation": [1.5, 0.0, 0.45]}},
                {"operation": "scene.create", "input": {"id": "cam", "kind": "camera", "translation": [0.0, -5.0, 2.0]}},
                {"operation": "scene.set_active_camera", "input": {"id": "cam"}}
            ]),
        );
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&src, &dst);
        } else {
            fs::copy(&src, &dst).unwrap();
        }
    }
}

fn doc_without_revision(mut doc: Value) -> Value {
    if let Some(obj) = doc.as_object_mut() {
        obj.remove("revision");
    }
    doc
}

fn list_assets(project: &Path) -> BTreeSet<String> {
    let dir = project.join("assets");
    let Ok(entries) = fs::read_dir(dir) else {
        return BTreeSet::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect()
}

fn conflict_paths(result: &Value) -> BTreeSet<String> {
    result["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["path"].as_str().unwrap().to_owned())
        .collect()
}

fn sample_mesh(offset: f64) -> Value {
    json!({
        "vertices": {
            "a": [0.0 + offset, 0.0, 0.0],
            "b": [1.0 + offset, 0.0, 0.0],
            "c": [0.0 + offset, 1.0, 0.0]
        },
        "triangles": {
            "t": {
                "vertices": ["a", "b", "c"],
                "uv_layers": {},
                "corner_normals": null,
                "material_slot": null
            }
        },
        "material_slots": []
    })
}

/// Simple deterministic xorshift64 PRNG for AC 3.
struct Rng(u64);
impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn range(&mut self, n: usize) -> usize {
        (self.next_u64() as usize) % n
    }
    fn f64_coord(&mut self) -> f64 {
        let v = (self.next_u64() % 2001) as i64 - 1000;
        v as f64 / 100.0
    }
}

// AC 1: ours moves A, theirs changes B's material -> 0 conflicts, both edits present, exit 0.
#[test]
fn ac1_disjoint_edits_merge_cleanly() {
    let ws = Workspace::new();
    ws.setup_base_scene("base.formora");
    ws.copy_project("base.formora", "ours.formora");
    ws.copy_project("base.formora", "theirs.formora");

    ws.json(
        &[
            "scene",
            "set-transform",
            "--project",
            "ours.formora",
            "--id",
            "table",
            "--translation",
            "3,0,0.4",
        ],
        0,
    );
    ws.batch(
        "theirs.formora",
        json!([
            {"operation": "scene.delete", "input": {"id": "chair"}},
            {"operation": "scene.create", "input": {"id": "chair", "kind": "cube", "size": [0.5, 0.5, 0.9], "material": "stone", "translation": [1.5, 0.0, 0.45]}}
        ]),
    );

    // diff.projects detects differences (exit 2) and reports identical project as exit 0.
    let same = ws.json(
        &[
            "diff",
            "projects",
            "--left",
            "base.formora",
            "--right",
            "base.formora",
        ],
        0,
    );
    assert_eq!(same["result"]["passed"], true);
    assert_eq!(same["result"]["total"], 0);

    let diff = ws.json(
        &[
            "diff",
            "projects",
            "--left",
            "base.formora",
            "--right",
            "ours.formora",
        ],
        2,
    );
    assert_eq!(diff["ok"], true);
    assert_eq!(diff["result"]["passed"], false);
    let paths: BTreeSet<&str> = diff["result"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert!(
        paths.contains("/entities/table/transform/translation"),
        "{paths:?}"
    );

    let merged = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "base.formora",
            "--ours",
            "ours.formora",
            "--theirs",
            "theirs.formora",
            "--output",
            "merged.formora",
        ],
        0,
    );
    assert_eq!(merged["ok"], true);
    assert_eq!(merged["result"]["passed"], true);
    assert_eq!(merged["result"]["conflict_count"], 0);

    let doc = ws.doc("merged.formora");
    assert_eq!(
        doc["entities"]["table"]["transform"]["translation"],
        json!([3.0, 0.0, 0.4])
    );
    assert_eq!(doc["entities"]["chair"]["content"]["material"], "stone");
    assert!(doc.get("conflicts").is_none());

    let val = ws.json(&["validate", "--project", "merged.formora"], 0);
    assert_eq!(val["result"]["passed"], true);
}

// AC 2: both sides move same entity to different translations -> exact 1 conflict at translation, exit 2.
#[test]
fn ac2_modify_modify_same_translation_reports_one_conflict_exit_2() {
    let ws = Workspace::new();
    ws.setup_base_scene("base.formora");
    ws.copy_project("base.formora", "ours.formora");
    ws.copy_project("base.formora", "theirs.formora");

    ws.json(
        &[
            "scene",
            "set-transform",
            "--project",
            "ours.formora",
            "--id",
            "table",
            "--translation",
            "1,0,0.4",
        ],
        0,
    );
    ws.json(
        &[
            "scene",
            "set-transform",
            "--project",
            "theirs.formora",
            "--id",
            "table",
            "--translation",
            "2,0,0.4",
        ],
        0,
    );

    let merged = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "base.formora",
            "--ours",
            "ours.formora",
            "--theirs",
            "theirs.formora",
            "--output",
            "merged.formora",
        ],
        2,
    );
    assert_eq!(merged["ok"], true);
    assert_eq!(merged["result"]["passed"], false);
    assert_eq!(merged["result"]["conflict_count"], 1);
    let conflict = &merged["result"]["conflicts"][0];
    assert_eq!(conflict["path"], "/entities/table/transform/translation");
    assert_eq!(conflict["kind"], "modify_modify");
    assert_eq!(conflict["base"], json!([0.0, 0.0, 0.4]));
    assert_eq!(conflict["ours"], json!([1.0, 0.0, 0.4]));
    assert_eq!(conflict["theirs"], json!([2.0, 0.0, 0.4]));

    let doc = ws.doc("merged.formora");
    // Conflict field keeps base value in output project.
    assert_eq!(
        doc["entities"]["table"]["transform"]["translation"],
        json!([0.0, 0.0, 0.4])
    );
    assert!(doc["conflicts"]["/entities/table/transform/translation"].is_object());
}

// AC 3: merge(base, x, base) matches x (except revision) and assets across 30 seeded edits.
#[test]
fn ac3_merge_base_x_base_matches_x_for_30_seeds() {
    for seed in 1..=30_u64 {
        let ws = Workspace::new();
        ws.setup_base_scene("base.formora");
        ws.copy_project("base.formora", "x.formora");

        let mut rng = Rng(seed.wrapping_mul(0x9e3779b97f4a7c15) ^ 0xbf58476d1ce4e5b9);
        let mut ops = Vec::new();
        // Random translation edits.
        let tx = rng.f64_coord();
        let ty = rng.f64_coord();
        let tz = rng.f64_coord();
        ops.push(json!({
            "operation": "scene.set_transform",
            "input": {"id": "table", "translation": [tx, ty, tz]}
        }));
        // Random material addition or edit.
        let r = (rng.range(101) as f64) / 100.0;
        let g = (rng.range(101) as f64) / 100.0;
        let mat_name = format!("mat_{seed}");
        ops.push(json!({
            "operation": "material.set",
            "input": {"id": mat_name, "base_color": [r, g, 0.3, 1.0], "roughness": 0.4, "metallic": 0.1}
        }));
        // Random entity add / delete / parent / annotation / mesh asset.
        let ent_id = format!("prop_{seed}");
        ops.push(json!({
            "operation": "scene.create",
            "input": {"id": ent_id, "kind": "cube", "size": [1.0, 1.0, 1.0], "material": mat_name, "translation": [rng.f64_coord(), rng.f64_coord(), 0.5]}
        }));
        if seed % 3 == 0 {
            ops.push(json!({"operation": "scene.delete", "input": {"id": "chair"}}));
        }
        if seed % 2 == 0 {
            ops.push(json!({
                "operation": "scene.reparent",
                "input": {"id": ent_id, "parent": "table"}
            }));
        }
        if seed % 5 == 0 {
            let mesh_id = format!("mesh_{seed}");
            ops.push(json!({
                "operation": "mesh.set_asset",
                "input": {"mesh": mesh_id, "asset": sample_mesh(seed as f64 * 0.1)}
            }));
            ops.push(json!({
                "operation": "scene.create",
                "input": {"id": format!("m_ent_{seed}"), "kind": "mesh", "mesh": mesh_id}
            }));
        }
        if seed % 4 == 0 {
            ops.push(json!({
                "operation": "annotation.add",
                "input": {"text": format!("note {seed}"), "position": [rng.f64_coord(), 0.0, 1.0]}
            }));
        }
        ws.batch("x.formora", Value::Array(ops));

        let merged = ws.json(
            &[
                "merge",
                "run",
                "--base",
                "base.formora",
                "--ours",
                "x.formora",
                "--theirs",
                "base.formora",
                "--output",
                "merged.formora",
            ],
            0,
        );
        assert_eq!(merged["result"]["conflict_count"], 0, "seed={seed}");
        assert_eq!(
            doc_without_revision(ws.doc("merged.formora")),
            doc_without_revision(ws.doc("x.formora")),
            "seed={seed}"
        );
        assert_eq!(
            list_assets(&ws.path("merged.formora")),
            list_assets(&ws.path("x.formora")),
            "assets mismatch for seed={seed}"
        );
    }
}

// AC 4: swapping ours and theirs gives identical conflict path sets; byte-identical project.json when clean.
#[test]
fn ac4_symmetry_under_swapping_ours_and_theirs() {
    // Clean merge symmetry: byte-identical project.json.
    {
        let ws = Workspace::new();
        ws.setup_base_scene("base.formora");
        ws.copy_project("base.formora", "a.formora");
        ws.copy_project("base.formora", "b.formora");
        ws.json(
            &[
                "scene",
                "set-transform",
                "--project",
                "a.formora",
                "--id",
                "table",
                "--translation",
                "1,2,3",
            ],
            0,
        );
        ws.json(
            &[
                "scene",
                "set-transform",
                "--project",
                "b.formora",
                "--id",
                "chair",
                "--translation",
                "4,5,6",
            ],
            0,
        );
        ws.json(
            &[
                "merge",
                "run",
                "--base",
                "base.formora",
                "--ours",
                "a.formora",
                "--theirs",
                "b.formora",
                "--output",
                "ab.formora",
            ],
            0,
        );
        ws.json(
            &[
                "merge",
                "run",
                "--base",
                "base.formora",
                "--ours",
                "b.formora",
                "--theirs",
                "a.formora",
                "--output",
                "ba.formora",
            ],
            0,
        );
        assert_eq!(ws.raw_doc("ab.formora"), ws.raw_doc("ba.formora"));
    }

    // Conflict merge symmetry: identical conflict path set (modify_modify + delete_modify + add_add).
    {
        let ws = Workspace::new();
        ws.setup_base_scene("base.formora");
        ws.copy_project("base.formora", "a.formora");
        ws.copy_project("base.formora", "b.formora");

        ws.batch(
            "a.formora",
            json!([
                {"operation": "scene.set_transform", "input": {"id": "table", "translation": [1.0, 0.0, 0.4]}},
                {"operation": "scene.delete", "input": {"id": "chair"}},
                {"operation": "scene.create", "input": {"id": "lamp", "kind": "light", "intensity": 50.0}}
            ]),
        );
        ws.batch(
            "b.formora",
            json!([
                {"operation": "scene.set_transform", "input": {"id": "table", "translation": [2.0, 0.0, 0.4]}},
                {"operation": "scene.set_transform", "input": {"id": "chair", "translation": [3.0, 0.0, 0.45]}},
                {"operation": "scene.create", "input": {"id": "lamp", "kind": "light", "intensity": 90.0}}
            ]),
        );

        let ab = ws.json(
            &[
                "merge",
                "run",
                "--base",
                "base.formora",
                "--ours",
                "a.formora",
                "--theirs",
                "b.formora",
                "--output",
                "ab.formora",
            ],
            2,
        );
        let ba = ws.json(
            &[
                "merge",
                "run",
                "--base",
                "base.formora",
                "--ours",
                "b.formora",
                "--theirs",
                "a.formora",
                "--output",
                "ba.formora",
            ],
            2,
        );
        assert_eq!(conflict_paths(&ab["result"]), conflict_paths(&ba["result"]));
        let expected: BTreeSet<String> = [
            "/entities/table/transform/translation",
            "/entities/chair",
            "/entities/lamp",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        assert_eq!(conflict_paths(&ab["result"]), expected);
    }
}

// AC 5: one side deletes an entity while the other modifies it -> 1 delete_modify conflict.
#[test]
fn ac5_delete_modify_reports_single_conflict() {
    let ws = Workspace::new();
    ws.setup_base_scene("base.formora");
    ws.copy_project("base.formora", "ours.formora");
    ws.copy_project("base.formora", "theirs.formora");

    ws.json(
        &[
            "scene",
            "delete",
            "--project",
            "ours.formora",
            "--id",
            "chair",
        ],
        0,
    );
    ws.json(
        &[
            "scene",
            "set-transform",
            "--project",
            "theirs.formora",
            "--id",
            "chair",
            "--translation",
            "9,0,0.45",
        ],
        0,
    );

    let merged = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "base.formora",
            "--ours",
            "ours.formora",
            "--theirs",
            "theirs.formora",
            "--output",
            "merged.formora",
        ],
        2,
    );
    assert_eq!(merged["result"]["conflict_count"], 1);
    assert_eq!(merged["result"]["conflicts"][0]["kind"], "delete_modify");
    assert_eq!(merged["result"]["conflicts"][0]["path"], "/entities/chair");
    assert!(ws.doc("merged.formora")["entities"]["chair"].is_object());

    // Resolving toward deleting side deletes chair.
    let res = ws.json(
        &[
            "merge",
            "resolve",
            "--project",
            "merged.formora",
            "--conflict",
            "/entities/chair",
            "--take",
            "ours",
        ],
        0,
    );
    assert_eq!(res["result"]["remaining_conflicts"], 0);
    assert!(ws.doc("merged.formora")["entities"].get("chair").is_none());
    let val = ws.json(&["validate", "--project", "merged.formora"], 0);
    assert_eq!(val["result"]["passed"], true);
}

// AC 6: ours parents A -> B, theirs parents B -> A -> reports cycle, validate has 0 cycles.
#[test]
fn ac6_parent_cycle_and_broken_reference_checks() {
    let ws = Workspace::new();
    ws.setup_base_scene("base.formora");
    ws.copy_project("base.formora", "ours.formora");
    ws.copy_project("base.formora", "theirs.formora");

    ws.json(
        &[
            "scene",
            "reparent",
            "--project",
            "ours.formora",
            "--id",
            "table",
            "--parent",
            "chair",
        ],
        0,
    );
    ws.json(
        &[
            "scene",
            "reparent",
            "--project",
            "theirs.formora",
            "--id",
            "chair",
            "--parent",
            "table",
        ],
        0,
    );

    let merged = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "base.formora",
            "--ours",
            "ours.formora",
            "--theirs",
            "theirs.formora",
            "--output",
            "merged.formora",
        ],
        2,
    );
    assert_eq!(merged["result"]["passed"], false);
    assert!(
        merged["result"]["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["kind"] == "cycle"),
        "{}",
        merged["result"]
    );
    // Swapping ours/theirs yields identical cycle conflict paths.
    let swapped = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "base.formora",
            "--ours",
            "theirs.formora",
            "--theirs",
            "ours.formora",
            "--output",
            "swapped.formora",
        ],
        2,
    );
    assert_eq!(
        conflict_paths(&merged["result"]),
        conflict_paths(&swapped["result"])
    );
    // Merged output has 0 cycles and passes validate!
    let val = ws.json(&["validate", "--project", "merged.formora"], 0);
    assert_eq!(val["result"]["passed"], true);

    // Broken reference: ours deletes stone (unused in base), theirs adds entity using stone.
    ws.init("ref_base.formora");
    ws.batch(
        "ref_base.formora",
        json!([
            {"operation": "material.set", "input": {"id": "stone", "base_color": [0.5, 0.5, 0.5, 1.0], "roughness": 0.9, "metallic": 0.0}},
            {"operation": "scene.create", "input": {"id": "anchor", "kind": "empty"}}
        ]),
    );
    ws.copy_project("ref_base.formora", "ref_ours.formora");
    ws.copy_project("ref_base.formora", "ref_theirs.formora");
    // Delete anchor on ours while theirs creates a child referencing anchor.
    ws.json(
        &[
            "scene",
            "delete",
            "--project",
            "ref_ours.formora",
            "--id",
            "anchor",
        ],
        0,
    );
    ws.json(
        &[
            "scene",
            "create",
            "--project",
            "ref_theirs.formora",
            "--id",
            "child",
            "--kind",
            "cube",
            "--parent",
            "anchor",
        ],
        0,
    );
    let ref_merged = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "ref_base.formora",
            "--ours",
            "ref_ours.formora",
            "--theirs",
            "ref_theirs.formora",
            "--output",
            "ref_merged.formora",
        ],
        2,
    );
    assert!(
        ref_merged["result"]["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["kind"] == "reference"),
        "{}",
        ref_merged["result"]
    );
    // Restored base target keeps merged project valid and loadable.
    let val_ref = ws.json(&["validate", "--project", "ref_merged.formora"], 0);
    assert_eq!(val_ref["result"]["passed"], true);
}

// AC 7: after resolving all conflicts, conflicts is empty and validate reports 0 issues.
#[test]
fn ac7_resolve_all_conflicts_leaves_empty_conflicts_and_valid_project() {
    let ws = Workspace::new();
    ws.setup_base_scene("base.formora");
    ws.copy_project("base.formora", "ours.formora");
    ws.copy_project("base.formora", "theirs.formora");

    ws.batch(
        "ours.formora",
        json!([
            {"operation": "scene.set_transform", "input": {"id": "table", "translation": [1.0, 0.0, 0.4]}},
            {"operation": "scene.reparent", "input": {"id": "table", "parent": "chair"}}
        ]),
    );
    ws.batch(
        "theirs.formora",
        json!([
            {"operation": "scene.set_transform", "input": {"id": "table", "translation": [2.0, 0.0, 0.4]}},
            {"operation": "scene.reparent", "input": {"id": "chair", "parent": "table"}}
        ]),
    );

    let merged = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "base.formora",
            "--ours",
            "ours.formora",
            "--theirs",
            "theirs.formora",
            "--output",
            "merged.formora",
        ],
        2,
    );
    assert_eq!(merged["result"]["conflict_count"], 3);

    // Resolve translation with explicit --value.
    ws.json(
        &[
            "merge",
            "resolve",
            "--project",
            "merged.formora",
            "--conflict",
            "/entities/table/transform/translation",
            "--value",
            "[5,0,0.4]",
        ],
        0,
    );
    // Resolve table parent to ours ("chair").
    ws.json(
        &[
            "merge",
            "resolve",
            "--project",
            "merged.formora",
            "--conflict",
            "/entities/table/parent",
            "--take",
            "ours",
        ],
        0,
    );
    // Attempting to resolve chair parent to theirs ("table") would create a cycle -> rejected.
    let bad = ws.json(
        &[
            "merge",
            "resolve",
            "--project",
            "merged.formora",
            "--conflict",
            "/entities/chair/parent",
            "--take",
            "theirs",
        ],
        1,
    );
    assert_eq!(bad["error"]["code"], "scene.invalid");
    // Resolving chair parent to base (null) succeeds and clears conflicts.
    let done = ws.json(
        &[
            "merge",
            "resolve",
            "--project",
            "merged.formora",
            "--conflict",
            "/entities/chair/parent",
            "--take",
            "base",
        ],
        0,
    );
    assert_eq!(done["result"]["remaining_conflicts"], 0);
    let doc = ws.doc("merged.formora");
    assert!(doc.get("conflicts").is_none());
    assert_eq!(
        doc["entities"]["table"]["transform"]["translation"],
        json!([5.0, 0.0, 0.4])
    );
    assert_eq!(doc["entities"]["table"]["parent"], "chair");
    assert_eq!(doc["entities"]["chair"]["parent"], Value::Null);

    let val = ws.json(&["validate", "--project", "merged.formora"], 0);
    assert_eq!(val["result"]["passed"], true);
    assert_eq!(val["result"]["total"], 0);
}

// Single-file git merge driver mode (--file true) updates ours in place when --output omitted.
#[test]
fn file_mode_updates_ours_in_place_for_git_merge_driver() {
    let ws = Workspace::new();
    ws.setup_base_scene("base.formora");
    ws.copy_project("base.formora", "ours.formora");
    ws.copy_project("base.formora", "theirs.formora");
    ws.json(
        &[
            "scene",
            "set-transform",
            "--project",
            "ours.formora",
            "--id",
            "table",
            "--translation",
            "1,0,0.4",
        ],
        0,
    );
    ws.json(
        &[
            "scene",
            "set-transform",
            "--project",
            "theirs.formora",
            "--id",
            "chair",
            "--translation",
            "2,0,0.45",
        ],
        0,
    );
    fs::copy(ws.path("base.formora/project.json"), ws.path("base.json")).unwrap();
    fs::copy(ws.path("ours.formora/project.json"), ws.path("ours.json")).unwrap();
    fs::copy(
        ws.path("theirs.formora/project.json"),
        ws.path("theirs.json"),
    )
    .unwrap();

    let res = ws.json(
        &[
            "merge",
            "run",
            "--file",
            "--base",
            "base.json",
            "--ours",
            "ours.json",
            "--theirs",
            "theirs.json",
        ],
        0,
    );
    assert_eq!(res["result"]["passed"], true);
    let updated: Value = serde_json::from_slice(&fs::read(ws.path("ours.json")).unwrap()).unwrap();
    assert_eq!(
        updated["entities"]["table"]["transform"]["translation"],
        json!([1.0, 0.0, 0.4])
    );
    assert_eq!(
        updated["entities"]["chair"]["transform"]["translation"],
        json!([2.0, 0.0, 0.45])
    );
}

// Mesh buffer hashing & asset copying (including conflicted mesh blobs for merge.resolve).
#[test]
fn mesh_diff_by_hash_and_assets_copied_including_conflicted_blobs() {
    let ws = Workspace::new();
    ws.init("base.formora");
    ws.batch(
        "base.formora",
        json!([
            {"operation": "mesh.set_asset", "input": {"mesh": "hero", "asset": sample_mesh(0.0)}},
            {"operation": "scene.create", "input": {"id": "hero_ent", "kind": "mesh", "mesh": "hero"}}
        ]),
    );
    ws.copy_project("base.formora", "ours.formora");
    ws.copy_project("base.formora", "theirs.formora");
    ws.batch(
        "ours.formora",
        json!([
            {"operation": "mesh.set_asset", "input": {"mesh": "hero", "asset": sample_mesh(1.0)}}
        ]),
    );
    ws.batch(
        "theirs.formora",
        json!([
            {"operation": "mesh.set_asset", "input": {"mesh": "hero", "asset": sample_mesh(2.0)}}
        ]),
    );

    let diff = ws.json(
        &[
            "diff",
            "projects",
            "--left",
            "base.formora",
            "--right",
            "ours.formora",
        ],
        2,
    );
    let entries = diff["result"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["path"], "/mesh_assets/hero");

    let merged = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "base.formora",
            "--ours",
            "ours.formora",
            "--theirs",
            "theirs.formora",
            "--output",
            "merged.formora",
        ],
        2,
    );
    assert_eq!(merged["result"]["conflict_count"], 1);
    assert_eq!(
        merged["result"]["conflicts"][0]["path"],
        "/mesh_assets/hero"
    );

    // Resolving to theirs succeeds and the theirs asset blob is already present in merged.formora/assets/.
    ws.json(
        &[
            "merge",
            "resolve",
            "--project",
            "merged.formora",
            "--conflict",
            "/mesh_assets/hero",
            "--take",
            "theirs",
        ],
        0,
    );
    let inspect = ws.json(&["scene", "inspect", "--project", "merged.formora"], 0);
    assert_eq!(
        inspect["result"]["scene"]["mesh_assets"]["hero"]["vertices"]["a"],
        json!([2.0, 0.0, 0.0])
    );
}

// Error codes: schema.version_mismatch, project.exists, merge.conflict_not_found, input.invalid.
#[test]
fn error_codes_for_version_mismatch_exists_and_bad_resolve() {
    let ws = Workspace::new();
    ws.setup_base_scene("base.formora");
    ws.copy_project("base.formora", "v3.formora");
    let mut v3_doc = ws.doc("v3.formora");
    v3_doc["schema_version"] = json!(3);
    fs::write(ws.path("v3.formora/project.json"), v3_doc.to_string()).unwrap();

    let diff_err = ws.json(
        &[
            "diff",
            "projects",
            "--left",
            "base.formora",
            "--right",
            "v3.formora",
        ],
        1,
    );
    assert_eq!(diff_err["error"]["code"], "schema.version_mismatch");

    let merge_err = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "base.formora",
            "--ours",
            "v3.formora",
            "--theirs",
            "base.formora",
            "--output",
            "out.formora",
        ],
        1,
    );
    assert_eq!(merge_err["error"]["code"], "schema.version_mismatch");

    // Existing output returns project.exists unless --overwrite is true.
    ws.copy_project("base.formora", "existing.formora");
    let exists_err = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "base.formora",
            "--ours",
            "base.formora",
            "--theirs",
            "base.formora",
            "--output",
            "existing.formora",
        ],
        1,
    );
    assert_eq!(exists_err["error"]["code"], "project.exists");

    let overwritten = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "base.formora",
            "--ours",
            "base.formora",
            "--theirs",
            "base.formora",
            "--output",
            "existing.formora",
            "--overwrite",
        ],
        0,
    );
    assert_eq!(overwritten["result"]["passed"], true);

    // merge.resolve missing conflict returns merge.conflict_not_found.
    let not_found = ws.json(
        &[
            "merge",
            "resolve",
            "--project",
            "base.formora",
            "--conflict",
            "/entities/nope/transform/translation",
            "--take",
            "ours",
        ],
        1,
    );
    assert_eq!(not_found["error"]["code"], "merge.conflict_not_found");
}

// Epic #10 Step 6: copy game.formora into a and b, modify different objects, merge cleanly.
#[test]
fn epic_09_step_6_merge_two_copies_of_game_project() {
    let ws = Workspace::new();
    ws.init("game.formora");
    ws.batch(
        "game.formora",
        json!([
            {"operation": "scene.create", "input": {"id": "floor", "kind": "cube", "size": [10.0, 10.0, 0.2]}},
            {"operation": "scene.create", "input": {"id": "table", "kind": "cube", "size": [1.5, 0.8, 0.75]}},
            {"operation": "scene.create", "input": {"id": "chair", "kind": "cube", "size": [0.5, 0.5, 0.9]}}
        ]),
    );
    ws.copy_project("game.formora", "a.formora");
    ws.copy_project("game.formora", "b.formora");
    ws.json(
        &[
            "scene",
            "set-transform",
            "--project",
            "a.formora",
            "--id",
            "table",
            "--translation",
            "2,0,0",
        ],
        0,
    );
    ws.json(
        &[
            "scene",
            "set-transform",
            "--project",
            "b.formora",
            "--id",
            "chair",
            "--translation",
            "0,2,0",
        ],
        0,
    );
    let merged = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "game.formora",
            "--ours",
            "a.formora",
            "--theirs",
            "b.formora",
            "--output",
            "merged.formora",
        ],
        0,
    );
    assert_eq!(merged["result"]["conflict_count"], 0);
    let doc = ws.doc("merged.formora");
    assert_eq!(
        doc["entities"]["table"]["transform"]["translation"],
        json!([2.0, 0.0, 0.0])
    );
    assert_eq!(
        doc["entities"]["chair"]["transform"]["translation"],
        json!([0.0, 2.0, 0.0])
    );
    let val = ws.json(&["validate", "--project", "merged.formora"], 0);
    assert_eq!(val["result"]["passed"], true);
}

// Regression #339 (1): disjoint additions inside an omittable top-level map (collections & mesh_assets)
// must merge cleanly with 0 conflicts and diff per-ID instead of as one whole-map blob.
#[test]
fn regression_339_omittable_maps_diff_and_merge_per_id() {
    let ws = Workspace::new();
    ws.setup_base_scene("base.formora");
    assert!(ws.doc("base.formora").get("collections").is_none());
    assert!(ws.doc("base.formora").get("mesh_assets").is_none());

    ws.copy_project("base.formora", "ours.formora");
    ws.copy_project("base.formora", "theirs.formora");

    ws.batch(
        "ours.formora",
        json!([
            {"operation": "collection.create", "input": {"id": "props_a"}},
            {"operation": "mesh.set_asset", "input": {"mesh": "mesh_a", "asset": sample_mesh(1.0)}}
        ]),
    );
    ws.batch(
        "theirs.formora",
        json!([
            {"operation": "collection.create", "input": {"id": "props_b"}},
            {"operation": "mesh.set_asset", "input": {"mesh": "mesh_b", "asset": sample_mesh(2.0)}}
        ]),
    );

    // diff.projects reports per-ID JSON Pointers, not whole `/collections` or `/mesh_assets`.
    let diff = ws.json(
        &[
            "diff",
            "projects",
            "--left",
            "base.formora",
            "--right",
            "ours.formora",
        ],
        2,
    );
    let paths: BTreeSet<&str> = diff["result"]["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        BTreeSet::from(["/collections/props_a", "/mesh_assets/mesh_a"]),
        "{paths:?}"
    );

    // merge.run merges both disjoint additions with 0 conflicts.
    let merged = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "base.formora",
            "--ours",
            "ours.formora",
            "--theirs",
            "theirs.formora",
            "--output",
            "merged.formora",
        ],
        0,
    );
    assert_eq!(merged["result"]["conflict_count"], 0);
    let doc = ws.doc("merged.formora");
    assert!(doc["collections"]["props_a"].is_object());
    assert!(doc["collections"]["props_b"].is_object());
    assert!(doc["mesh_assets"]["mesh_a"].is_object());
    assert!(doc["mesh_assets"]["mesh_b"].is_object());
    let val = ws.json(&["validate", "--project", "merged.formora"], 0);
    assert_eq!(val["result"]["passed"], true);
}

// Regression #339 (2): resolving an add_add conflict inside an omitted top-level map with
// `--take base` (null) succeeds cleanly and leaves the map omitted instead of writing `{id: null}`.
#[test]
fn regression_339_resolve_add_add_take_base_on_omitted_map() {
    let ws = Workspace::new();
    ws.setup_base_scene("base.formora");
    assert!(ws.doc("base.formora").get("collections").is_none());

    ws.copy_project("base.formora", "ours.formora");
    ws.copy_project("base.formora", "theirs.formora");

    ws.batch(
        "ours.formora",
        json!([
            {"operation": "collection.create", "input": {"id": "shared"}},
            {"operation": "collection.link", "input": {"id": "shared", "add": ["table"]}}
        ]),
    );
    ws.batch(
        "theirs.formora",
        json!([
            {"operation": "collection.create", "input": {"id": "shared"}},
            {"operation": "collection.link", "input": {"id": "shared", "add": ["chair"]}}
        ]),
    );

    let merged = ws.json(
        &[
            "merge",
            "run",
            "--base",
            "base.formora",
            "--ours",
            "ours.formora",
            "--theirs",
            "theirs.formora",
            "--output",
            "merged.formora",
        ],
        2,
    );
    assert_eq!(merged["result"]["conflict_count"], 1);
    assert_eq!(
        merged["result"]["conflicts"][0]["path"],
        "/collections/shared"
    );
    assert_eq!(merged["result"]["conflicts"][0]["kind"], "add_add");
    assert!(ws.doc("merged.formora").get("collections").is_none());

    let res = ws.json(
        &[
            "merge",
            "resolve",
            "--project",
            "merged.formora",
            "--conflict",
            "/collections/shared",
            "--take",
            "base",
        ],
        0,
    );
    assert_eq!(res["result"]["remaining_conflicts"], 0);
    let doc = ws.doc("merged.formora");
    assert!(doc.get("collections").is_none());
    assert!(doc.get("conflicts").is_none());
    let val = ws.json(&["validate", "--project", "merged.formora"], 0);
    assert_eq!(val["result"]["passed"], true);
}
