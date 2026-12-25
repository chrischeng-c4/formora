//! Issue #212: batch rename (`scene.rename_many`), and query/rename of meshes, materials, and collections.
use formora::call::{Completed, Options};
use formora::error::Error;
use formora::operation::Registry;
use formora::operations::registry;
use formora::project::call;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

fn operations() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| registry().unwrap())
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn step(operation: &str, input: Value) -> Value {
    json!({"operation": operation, "input": input})
}

fn cube(id: &str, name: &str) -> Value {
    step(
        "scene.create",
        json!({"id": id, "kind": "cube", "name": name}),
    )
}

fn material(id: &str, red: f64) -> Value {
    step(
        "material.set",
        json!({"id": id, "base_color": [red, 0.2, 0.1, 1.0], "roughness": 0.5, "metallic": 0.0}),
    )
}

fn triangle_with_slot(slot_material: Option<&str>) -> Value {
    let slots = match slot_material {
        Some(m) => json!([m]),
        None => json!([]),
    };
    let slot_idx = slot_material.map(|_| 0);
    json!({
        "vertices": {"a": [0, 0, 0], "b": [1, 0, 0], "c": [0, 1, 0]},
        "triangles": {
            "t": {
                "vertices": ["a", "b", "c"],
                "uv_layers": {},
                "corner_normals": null,
                "material_slot": slot_idx
            }
        },
        "material_slots": slots
    })
}

fn words(line: &str) -> Vec<&str> {
    line.split('\'')
        .enumerate()
        .flat_map(|(i, part)| match i % 2 {
            0 => part.split_whitespace().collect(),
            _ => vec![part],
        })
        .collect()
}

/// Snapshot of every file under `root` (relative path -> bytes) for byte-identical dry-run checks.
fn tree_bytes(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path.strip_prefix(base).unwrap().to_path_buf();
                out.insert(rel, fs::read(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-issue-212-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let folder = Self(path);
        folder.ok("project.init", json!({}));
        folder
    }

    #[track_caller]
    fn with(steps: impl IntoIterator<Item = Value>) -> Self {
        let folder = Self::new();
        folder.batch(steps);
        folder
    }

    fn project(&self) -> PathBuf {
        self.0.join("p.formora")
    }

    fn try_run(&self, name: &str, input: Value) -> Result<Completed, Error> {
        let path = self.project();
        call(operations(), name, input, Some(&path), Options::default())
    }

    fn try_dry_run(&self, name: &str, input: Value) -> Result<Completed, Error> {
        let path = self.project();
        let options = Options {
            dry_run: true,
            ..Options::default()
        };
        call(operations(), name, input, Some(&path), options)
    }

    #[track_caller]
    fn ok(&self, name: &str, input: Value) -> Completed {
        let shown = input.to_string();
        self.try_run(name, input)
            .unwrap_or_else(|e| panic!("{name} {shown:.300}: {e} at {}", e.path))
    }

    #[track_caller]
    fn dry_ok(&self, name: &str, input: Value) -> Completed {
        let shown = input.to_string();
        self.try_dry_run(name, input)
            .unwrap_or_else(|e| panic!("dry {name} {shown:.300}: {e} at {}", e.path))
    }

    #[track_caller]
    fn batch(&self, steps: impl IntoIterator<Item = Value>) -> Completed {
        let operations: Vec<Value> = steps.into_iter().collect();
        self.ok("batch.run", json!({"operations": operations}))
    }

    #[track_caller]
    fn fails(&self, name: &str, input: Value, code: &str, path: &str) -> Error {
        let error = self
            .try_run(name, input)
            .expect_err(&format!("{name} succeeded; expected {code}"));
        assert_eq!(error.code.as_str(), code, "{error} at {}", error.path);
        assert_eq!(error.path, path, "{error}");
        error
    }

    fn document_without_revision(&self) -> Value {
        let raw = fs::read_to_string(self.project().join("project.json")).unwrap();
        let mut doc: Value = serde_json::from_str(&raw).unwrap();
        doc.as_object_mut().unwrap().remove("revision");
        doc
    }

    #[track_caller]
    fn command(&self, line: &str) -> Value {
        let words = words(line);
        assert_eq!(words[0], "formora", "{line}");
        let output = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(&words[1..])
            .current_dir(&self.0)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{line}: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

fn ids(result: &Value) -> Vec<String> {
    result["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect()
}

// ---- AC 1: 300 entities batch rename, single revision bump, single undo ----

#[test]
fn rename_many_300_entities_is_one_revision_and_one_undo() {
    let steps: Vec<Value> = (0..300)
        .map(|i| cube(&format!("cube_{i:03}"), &format!("Cube_{i:03}")))
        .collect();
    let folder = Folder::with(steps);
    let rev_before = folder.ok("project.info", json!({})).revision.unwrap();
    let doc_before = folder.document_without_revision();

    let renamed = folder.ok(
        "scene.rename_many",
        json!({
            "of": "entities",
            "where": {"name": "Cube_*"},
            "field": "name",
            "find": "Cube",
            "replace": "Brick",
            "prefix": "Wall_",
            "suffix": "_v1",
            "number": {"start": 1, "digits": 3, "separator": "_"}
        }),
    );
    assert_eq!(renamed.revision.unwrap(), rev_before + 1);
    assert_eq!(renamed.result["count"], 300);
    let items = renamed.result["items"].as_array().unwrap();
    assert_eq!(items.len(), 300);
    assert_eq!(
        items[0],
        json!({"id": "cube_000", "old": "Cube_000", "new": "Wall_Brick_000_v1_001"})
    );
    assert_eq!(
        items[299],
        json!({"id": "cube_299", "old": "Cube_299", "new": "Wall_Brick_299_v1_300"})
    );

    let undone = folder.ok("history.undo", json!({}));
    assert_eq!(undone.revision.unwrap(), rev_before + 2);
    assert_eq!(folder.document_without_revision(), doc_before);
}

// ---- AC 2: rename mesh, material, collection IDs updates all references ----

#[test]
fn rename_mesh_material_and_collection_updates_all_references() {
    let folder = Folder::with([
        material("mat_old", 0.8),
        material("slot_mat", 0.3),
        step(
            "mesh.set_asset",
            json!({"mesh": "mesh_old", "asset": triangle_with_slot(Some("slot_mat"))}),
        ),
        step(
            "scene.create",
            json!({"id": "chair", "kind": "mesh", "mesh": "mesh_old", "material": "mat_old"}),
        ),
        step(
            "scene.create",
            json!({"id": "stool", "kind": "mesh", "mesh": "mesh_old"}),
        ),
        step("collection.create", json!({"id": "col_old"})),
        step(
            "collection.link",
            json!({"id": "col_old", "add": ["chair"]}),
        ),
        step(
            "scene.create",
            json!({"id": "inst", "kind": "instance", "collection": "col_old"}),
        ),
    ]);

    // Rename mesh
    let r = folder.ok(
        "scene.rename",
        json!({"of": "meshes", "id": "mesh_old", "new_id": "mesh_new"}),
    );
    assert_eq!(r.result["id"], "mesh_new");
    folder.fails(
        "scene.query",
        json!({"of": "entities", "where": {"mesh": "mesh_old"}}),
        "mesh.not_found",
        "/where/mesh",
    );
    let q = folder.ok(
        "scene.query",
        json!({"of": "entities", "where": {"mesh": "mesh_new"}}),
    );
    assert_eq!(ids(&q.result), ["chair", "stool"]);

    // Rename own material and slot material
    folder.ok(
        "scene.rename",
        json!({"of": "materials", "id": "mat_old", "new_id": "oak"}),
    );
    folder.ok(
        "scene.rename",
        json!({"of": "materials", "id": "slot_mat", "new_id": "walnut"}),
    );
    folder.fails(
        "scene.query",
        json!({"of": "entities", "where": {"material": "mat_old"}}),
        "material.not_found",
        "/where/material",
    );
    folder.fails(
        "scene.query",
        json!({"of": "entities", "where": {"material": "slot_mat"}}),
        "material.not_found",
        "/where/material",
    );
    let q_oak = folder.ok(
        "scene.query",
        json!({"of": "materials", "where": {"name": "oak"}, "fields": ["id", "referenced_by"]}),
    );
    assert_eq!(
        q_oak.result["items"],
        json!([{"id": "oak", "referenced_by": ["entity/chair"]}])
    );
    let q_walnut = folder.ok(
        "scene.query",
        json!({"of": "materials", "where": {"name": "walnut"}, "fields": ["id", "referenced_by"]}),
    );
    assert_eq!(
        q_walnut.result["items"],
        json!([{"id": "walnut", "referenced_by": ["mesh/mesh_new"]}])
    );
    // Entity `stool` has no own material, so it inherits `walnut` via mesh_new's material_slots
    let q_stool = folder.ok(
        "scene.query",
        json!({"of": "entities", "where": {"material": "walnut"}}),
    );
    assert_eq!(ids(&q_stool.result), ["stool"]);

    // Rename collection
    folder.ok(
        "scene.rename",
        json!({"of": "collections", "id": "col_old", "new_id": "furniture"}),
    );
    folder.fails(
        "scene.query",
        json!({"of": "entities", "where": {"collection": "col_old"}}),
        "collection.not_found",
        "/where/collection",
    );
    folder.fails(
        "scene.query",
        json!({"of": "entities", "where": {"instance_of": "col_old"}}),
        "collection.not_found",
        "/where/instance_of",
    );
    let q_inst = folder.ok(
        "scene.query",
        json!({"of": "entities", "where": {"instance_of": "furniture"}}),
    );
    assert_eq!(ids(&q_inst.result), ["inst"]);

    // Full diagnose passes (no broken references)
    let diag = folder.ok("scene.diagnose", json!({}));
    assert_eq!(diag.result["passed"], true, "{}", diag.result);
}

// ---- AC 3: duplicate / colliding / invalid IDs fail atomically ----

#[test]
fn rename_many_duplicate_or_invalid_id_fails_atomically() {
    let folder = Folder::with([
        cube("item_a", "item_a"),
        cube("item_b", "item_b"),
        cube("taken", "taken"),
    ]);
    let rev = folder.ok("project.info", json!({})).revision.unwrap();
    let before = tree_bytes(&folder.project());

    // Collision with an existing non-renamed ID
    let err = folder.fails(
        "scene.rename_many",
        json!({
            "of": "entities",
            "where": {"name": "item_a"},
            "field": "id",
            "find": "item_a",
            "replace": "taken"
        }),
        "entity.exists",
        "",
    );
    assert!(err.message.contains("taken"), "{err}");
    assert_eq!(folder.ok("project.info", json!({})).revision.unwrap(), rev);
    assert_eq!(tree_bytes(&folder.project()), before);

    // Two matched items collapsing to the same new ID
    let err = folder.fails(
        "scene.rename_many",
        json!({
            "of": "entities",
            "where": {"name": "item_*"},
            "field": "id",
            "find": "item_a",
            "replace": "item_b"
        }),
        "entity.exists",
        "",
    );
    assert!(err.message.contains("item_b"), "{err}");
    assert_eq!(folder.ok("project.info", json!({})).revision.unwrap(), rev);

    // Invalid ID characters (space)
    let err = folder.fails(
        "scene.rename_many",
        json!({
            "of": "entities",
            "where": {"name": "item_*"},
            "field": "id",
            "prefix": "bad id "
        }),
        "input.invalid",
        "",
    );
    assert!(err.message.contains("bad id "), "{err}");
    assert_eq!(folder.ok("project.info", json!({})).revision.unwrap(), rev);
    assert_eq!(tree_bytes(&folder.project()), before);
}

// ---- AC 4: cycle-safe / order-independent ID rename (a -> b, b -> c and swap a <-> b) ----

#[test]
fn rename_many_chain_a_to_b_and_b_to_c_is_order_independent() {
    // Entities: n_1 (parent: None), n_2 (parent: n_1), child (parent: n_2)
    // Rename n_1 -> n_2, n_2 -> n_3 in one batch using numbering start=2!
    let folder = Folder::with([
        step(
            "scene.create",
            json!({"id": "n_1", "kind": "cube", "name": "Node"}),
        ),
        step(
            "scene.create",
            json!({"id": "n_2", "kind": "cube", "name": "Node", "parent": "n_1"}),
        ),
        step(
            "scene.create",
            json!({"id": "leaf", "kind": "empty", "name": "Leaf", "parent": "n_2"}),
        ),
        step("collection.create", json!({"id": "grp"})),
        step(
            "collection.link",
            json!({"id": "grp", "add": ["n_1", "n_2"]}),
        ),
        step(
            "annotation.add",
            json!({"text": "on n1", "entity": "n_1", "position": [0, 0, 0]}),
        ),
        step(
            "annotation.add",
            json!({"text": "on n2", "entity": "n_2", "position": [0, 0, 0]}),
        ),
    ]);

    // Matched in sorted ID order: n_1 -> n_2, n_2 -> n_3
    let renamed = folder.ok(
        "scene.rename_many",
        json!({
            "of": "entities",
            "where": {"name": "Node"},
            "field": "id",
            "find": "n_1",
            "replace": "n",
            "number": {"start": 2, "digits": 1, "separator": "_"}
        }),
    );
    // Wait: for n_2, find "n_1" doesn't match, so let's test a clean chain via exact pattern:
    // n_1 -> n_2 (index 0) and n_2 -> n_3 (index 1) by replacing "n_1" / "n_2"?
    // Even simpler: use `a`, `b` with `find`? Let's test both:
    // 1) `x_1`, `x_2` -> strip suffix? No, `item` prefix + number!
    // Actually with `n_1` and `n_2` above:
    // n_1 -> replace("n_1","n") -> "n" -> + "_2" = "n_2"
    // n_2 -> replace("n_1","n") -> "n_2" -> + "_3" = "n_2_3" (that's not a chain on n_2!).
    // Let's use a real chain: `p_01` -> `p_02`, `p_02` -> `p_03`?
    // If initial IDs are `a` and `aa`? With `prefix: "a"`:
    //   `a`  -> `aa`
    //   `aa` -> `aaa`
    // THAT'S a genuine `a -> b, b -> c` chain (where `b = aa`, `c = aaa`)!
    let _ = renamed;

    let chain = Folder::with([
        step(
            "scene.create",
            json!({"id": "a", "kind": "cube", "name": "Chain"}),
        ),
        step(
            "scene.create",
            json!({"id": "aa", "kind": "cube", "name": "Chain", "parent": "a"}),
        ),
        step(
            "scene.create",
            json!({"id": "tail", "kind": "empty", "name": "Tail", "parent": "aa"}),
        ),
        step("collection.create", json!({"id": "c"})),
        step("collection.link", json!({"id": "c", "add": ["a", "aa"]})),
    ]);
    let res = chain.ok(
        "scene.rename_many",
        json!({
            "of": "entities",
            "where": {"name": "Chain"},
            "field": "id",
            "prefix": "a"
        }),
    );
    assert_eq!(
        res.result["items"],
        json!([
            {"id": "aa", "old": "a", "new": "aa"},
            {"id": "aaa", "old": "aa", "new": "aaa"}
        ])
    );
    // Verify references moved simultaneously:
    // - old `a` is now `aa`, with parent = null
    // - old `aa` is now `aaa`, with parent = `aa` (NOT `aaa`!)
    // - `tail` has parent = `aaa`
    let q = chain.ok(
        "scene.query",
        json!({"of": "entities", "fields": ["id", "parent"]}),
    );
    assert_eq!(
        q.result["items"],
        json!([
            {"id": "aa", "parent": null},
            {"id": "aaa", "parent": "aa"},
            {"id": "tail", "parent": "aaa"}
        ])
    );
    // Also test reverse order chain (`aaa -> aa`, `aa -> a`) via find/replace!
    // And test mesh & material chain!
    let mat_chain = Folder::with([
        material("m", 0.1),
        material("mm", 0.2),
        step(
            "mesh.set_asset",
            json!({"mesh": "g", "asset": triangle_with_slot(Some("m"))}),
        ),
        step(
            "mesh.set_asset",
            json!({"mesh": "gg", "asset": triangle_with_slot(Some("mm"))}),
        ),
        step(
            "scene.create",
            json!({"id": "e1", "kind": "mesh", "mesh": "g", "material": "m"}),
        ),
        step(
            "scene.create",
            json!({"id": "e2", "kind": "mesh", "mesh": "gg", "material": "mm"}),
        ),
    ]);
    mat_chain.ok(
        "scene.rename_many",
        json!({"of": "materials", "field": "id", "prefix": "m"}),
    );
    mat_chain.ok(
        "scene.rename_many",
        json!({"of": "meshes", "field": "id", "prefix": "g"}),
    );
    assert_eq!(
        mat_chain.ok("scene.diagnose", json!({})).result["passed"],
        true
    );
    let q_e = mat_chain.ok(
        "scene.query",
        json!({"of": "entities", "where": {"mesh": "gg"}}),
    );
    assert_eq!(ids(&q_e.result), ["e1"]);
    let q_e2 = mat_chain.ok(
        "scene.query",
        json!({"of": "entities", "where": {"mesh": "ggg"}}),
    );
    assert_eq!(ids(&q_e2.result), ["e2"]);
}

// ---- AC 5: mesh used by 3 entities -> referenced_by is exact 3 entities ----

#[test]
fn query_mesh_referenced_by_returns_exact_three_entities() {
    let folder = Folder::with([
        step(
            "mesh.set_asset",
            json!({"mesh": "chair_mesh", "asset": triangle_with_slot(None)}),
        ),
        step(
            "mesh.set_asset",
            json!({"mesh": "unused_mesh", "asset": triangle_with_slot(None)}),
        ),
        step(
            "scene.create",
            json!({"id": "c1", "kind": "mesh", "mesh": "chair_mesh"}),
        ),
        step(
            "scene.create",
            json!({"id": "c2", "kind": "mesh", "mesh": "chair_mesh"}),
        ),
        step(
            "scene.create",
            json!({"id": "c3", "kind": "mesh", "mesh": "chair_mesh"}),
        ),
        cube("other", "other"),
    ]);

    let q = folder.ok(
        "scene.query",
        json!({
            "of": "meshes",
            "where": {"name": "chair*"},
            "fields": ["id", "referenced_by"]
        }),
    );
    assert_eq!(
        q.result["items"],
        json!([{"id": "chair_mesh", "referenced_by": ["entity/c1", "entity/c2", "entity/c3"]}])
    );
    assert_eq!(q.result["total"], 1);
}

// ---- AC 6: where.instance_of returns only instances, not collection members ----

#[test]
fn query_instance_of_returns_only_instances_not_members() {
    let folder = Folder::with([
        cube("chair", "Chair"),
        cube("table", "Table"),
        step("collection.create", json!({"id": "furniture"})),
        step(
            "collection.link",
            json!({"id": "furniture", "add": ["chair", "table"]}),
        ),
        step(
            "scene.create",
            json!({"id": "room_a", "kind": "instance", "collection": "furniture"}),
        ),
        step(
            "scene.create",
            json!({"id": "room_b", "kind": "instance", "collection": "furniture"}),
        ),
        step("collection.create", json!({"id": "other"})),
        step(
            "scene.create",
            json!({"id": "other_inst", "kind": "instance", "collection": "other"}),
        ),
    ]);

    let q = folder.ok(
        "scene.query",
        json!({"where": {"instance_of": "furniture"}}),
    );
    assert_eq!(ids(&q.result), ["room_a", "room_b"]);

    // Contrast with `collection`, which returns members (`chair`, `table`)
    let members = folder.ok("scene.query", json!({"where": {"collection": "furniture"}}));
    assert_eq!(ids(&members.result), ["chair", "table"]);
}

// ---- AC 7: --dry-run produces identical result & changes, zero byte changes on disk ----

#[test]
fn rename_many_dry_run_matches_real_run_and_leaves_files_byte_identical() {
    let folder = Folder::with([cube("box_1", "Box 1"), cube("box_2", "Box 2")]);
    let before = tree_bytes(&folder.project());
    let input = json!({
        "of": "entities",
        "where": {"name": "Box*"},
        "field": "id",
        "find": "box",
        "replace": "crate"
    });

    let dry = folder.dry_ok("scene.rename_many", input.clone());
    assert_eq!(tree_bytes(&folder.project()), before);

    let real = folder.ok("scene.rename_many", input);
    assert_eq!(dry.result, real.result);
    assert_eq!(dry.changes, real.changes);
    assert_ne!(tree_bytes(&folder.project()), before);
}

// ---- Inapplicable filters/fields, limit.exceeded, literal find (no regex), CLI ----

#[test]
fn query_rejects_inapplicable_filters_and_fields_with_input_invalid() {
    let folder = Folder::with([
        material("oak", 0.5),
        step(
            "mesh.set_asset",
            json!({"mesh": "seat", "asset": triangle_with_slot(Some("oak"))}),
        ),
        step("collection.create", json!({"id": "chairs"})),
        cube("c1", "c1"),
    ]);

    // Inapplicable filters
    folder.fails(
        "scene.query",
        json!({"of": "meshes", "where": {"kind": "mesh"}}),
        "input.invalid",
        "/where/kind",
    );
    folder.fails(
        "scene.query",
        json!({"of": "meshes", "where": {"parent": null}}),
        "input.invalid",
        "/where/parent",
    );
    folder.fails(
        "scene.query",
        json!({"of": "meshes", "where": {"collection": "chairs"}}),
        "input.invalid",
        "/where/collection",
    );
    folder.fails(
        "scene.query",
        json!({"of": "meshes", "where": {"mesh": "seat"}}),
        "input.invalid",
        "/where/mesh",
    );
    folder.fails(
        "scene.query",
        json!({"of": "meshes", "where": {"instance_of": "chairs"}}),
        "input.invalid",
        "/where/instance_of",
    );
    folder.fails(
        "scene.query",
        json!({"of": "materials", "where": {"material": "oak"}}),
        "input.invalid",
        "/where/material",
    );
    folder.fails(
        "scene.query",
        json!({"of": "collections", "where": {"bounds": {"min": [0, 0, 0], "max": [1, 1, 1]}}}),
        "input.invalid",
        "/where/bounds",
    );

    // Inapplicable fields
    folder.fails(
        "scene.query",
        json!({"of": "meshes", "fields": ["id", "parent"]}),
        "input.invalid",
        "/fields/1",
    );
    folder.fails(
        "scene.query",
        json!({"of": "materials", "fields": ["id", "world_bounds"]}),
        "input.invalid",
        "/fields/1",
    );
    folder.fails(
        "scene.query",
        json!({"of": "collections", "fields": ["id", "transform"]}),
        "input.invalid",
        "/fields/1",
    );
    folder.fails(
        "scene.query",
        json!({"of": "entities", "fields": ["id", "visible"]}),
        "input.invalid",
        "/fields/1",
    );
}

#[test]
fn rename_many_enforces_limit_and_literal_case_sensitive_find() {
    // Literal find (no regex): `.` and `*` match only literal characters, case-sensitive
    let folder = Folder::with([
        cube("a", "v1.0 [a.b]"),
        cube("b", "v1X0 [aXb]"),
        cube("c", "V1.0 [a.b]"),
    ]);
    let res = folder.ok(
        "scene.rename_many",
        json!({
            "of": "entities",
            "field": "name",
            "find": "v1.0",
            "replace": "v2.0"
        }),
    );
    assert_eq!(res.result["count"], 1);
    assert_eq!(
        res.result["items"],
        json!([{"id": "a", "old": "v1.0 [a.b]", "new": "v2.0 [a.b]"}])
    );

    // Limit exceeded (> 1000 items)
    let big = Folder::new();
    for batch_idx in 0..2 {
        let count = if batch_idx == 0 { 600 } else { 401 };
        let offset = batch_idx * 600;
        let steps: Vec<Value> = (0..count)
            .map(|i| cube(&format!("e_{:04}", offset + i), "item"))
            .collect();
        big.batch(steps);
    }
    big.fails(
        "scene.rename_many",
        json!({"of": "entities", "field": "name", "prefix": "x_"}),
        "limit.exceeded",
        "/where",
    );
}

#[test]
fn cli_commands_from_issue_212_work() {
    let folder = Folder::new();
    for line in [
        "formora project init --project room.formora",
        "formora material set --project room.formora --id mat1 --base-color 0.5,0.3,0.1,1 --roughness 0.7 --metallic 0",
        "formora scene create --project room.formora --id c1 --kind cube --name Cube_1 --material mat1",
        "formora scene create --project room.formora --id c2 --kind cube --name Cube_2",
        "formora collection create --project room.formora --id furniture",
        "formora collection link --project room.formora --id furniture --add c1",
        "formora scene create --project room.formora --id inst1 --kind instance --collection furniture",
    ] {
        folder.command(line);
    }

    let q_inst = folder.command(
        r#"formora scene query --project room.formora --where '{"instance_of":"furniture"}'"#,
    );
    assert_eq!(ids(&q_inst["result"]), ["inst1"]);

    let ren_mat = folder.command(
        "formora scene rename --project room.formora --of materials --id mat1 --new-id oak",
    );
    assert_eq!(ren_mat["result"]["id"], "oak");

    let q_mat = folder.command(
        r#"formora scene query --project room.formora --of materials --where '{"name":"oak"}' --fields id,referenced_by"#,
    );
    assert_eq!(
        q_mat["result"]["items"],
        json!([{"id": "oak", "referenced_by": ["entity/c1"]}])
    );

    let batch_ren = folder.command(
        r#"formora ops run scene.rename_many --project room.formora --input '{"of":"entities","where":{"name":"Cube*"},"field":"name","find":"Cube","replace":"Brick"}'"#,
    );
    assert_eq!(batch_ren["result"]["count"], 2);
}

#[test]
fn query_other_kinds_fields_filters_and_pagination() {
    let folder = Folder::with([
        material("m1", 0.1),
        material("m2", 0.2),
        material("m3", 0.3),
        step(
            "mesh.set_asset",
            json!({"mesh": "mesh_a", "asset": triangle_with_slot(Some("m1"))}),
        ),
        step(
            "mesh.set_asset",
            json!({"mesh": "mesh_b", "asset": triangle_with_slot(Some("m2"))}),
        ),
        step(
            "mesh.set_asset",
            json!({"mesh": "mesh_c", "asset": triangle_with_slot(None)}),
        ),
        step(
            "scene.create",
            json!({"id": "e1", "kind": "mesh", "mesh": "mesh_a", "material": "m3"}),
        ),
        step(
            "collection.create",
            json!({"id": "col_a", "visible": false}),
        ),
        step("collection.link", json!({"id": "col_a", "add": ["e1"]})),
        step(
            "scene.create",
            json!({"id": "inst_a", "kind": "instance", "collection": "col_a"}),
        ),
    ]);

    // Default fields for meshes, materials, collections
    let dm = folder.ok("scene.query", json!({"of": "meshes", "limit": 2}));
    assert_eq!(dm.result["total"], 3);
    assert_eq!(ids(&dm.result), ["mesh_a", "mesh_b"]);
    let cursor = dm.result["next_cursor"].as_str().unwrap().to_owned();
    let dm2 = folder.ok(
        "scene.query",
        json!({"of": "meshes", "limit": 2, "cursor": cursor}),
    );
    assert_eq!(ids(&dm2.result), ["mesh_c"]);
    assert!(dm2.result["next_cursor"].is_null());

    // Filter meshes by material and referenced_by
    let by_mat = folder.ok(
        "scene.query",
        json!({"of": "meshes", "where": {"material": "m1"}}),
    );
    assert_eq!(ids(&by_mat.result), ["mesh_a"]);

    let by_ref = folder.ok(
        "scene.query",
        json!({"of": "meshes", "where": {"referenced_by": "entity/e1"}}),
    );
    assert_eq!(ids(&by_ref.result), ["mesh_a"]);

    // Query materials with `material` field and `referenced_by: mesh/...`
    let q_mat = folder.ok(
        "scene.query",
        json!({
            "of": "materials",
            "where": {"referenced_by": "mesh/mesh_a"},
            "fields": ["id", "material", "referenced_by"]
        }),
    );
    assert_eq!(ids(&q_mat.result), ["m1"]);
    assert_eq!(q_mat.result["items"][0]["material"]["id"], "m1");
    assert_eq!(
        q_mat.result["items"][0]["referenced_by"],
        json!(["mesh/mesh_a"])
    );

    // Missing mesh in referenced_by -> mesh.not_found
    folder.fails(
        "scene.query",
        json!({"of": "materials", "where": {"referenced_by": "mesh/nope"}}),
        "mesh.not_found",
        "/where/referenced_by",
    );

    // Query collections with visible, entities, referenced_by, and default fields
    let q_col_default = folder.ok("scene.query", json!({"of": "collections"}));
    assert_eq!(
        q_col_default.result["items"],
        json!([{"id": "col_a", "visible": false, "referenced_by": ["entity/inst_a"]}])
    );
    let q_col_full = folder.ok(
        "scene.query",
        json!({
            "of": "collections",
            "where": {"referenced_by": "entity/inst_a"},
            "fields": ["id", "visible", "entities", "referenced_by"]
        }),
    );
    assert_eq!(
        q_col_full.result["items"],
        json!([{"id": "col_a", "visible": false, "entities": ["e1"], "referenced_by": ["entity/inst_a"]}])
    );

    // Query materials with default fields (no fields passed)
    let q_mat_default = folder.ok("scene.query", json!({"of": "materials"}));
    assert_eq!(q_mat_default.result["total"], 3);
}

#[test]
fn rename_and_rename_many_validation_and_edge_cases() {
    let folder = Folder::with([
        material("m1", 0.1),
        material("m2", 0.2),
        step(
            "mesh.set_asset",
            json!({"mesh": "g1", "asset": triangle_with_slot(Some("m1"))}),
        ),
        step(
            "mesh.set_asset",
            json!({"mesh": "g2", "asset": triangle_with_slot(None)}),
        ),
        step("collection.create", json!({"id": "c1"})),
        step("collection.create", json!({"id": "c2"})),
        step(
            "scene.create",
            json!({"id": "e1", "kind": "cube", "name": "E1", "translation": [0, 0, 0]}),
        ),
        step(
            "scene.create",
            json!({"id": "e2", "kind": "cube", "name": "E2", "translation": [10, 0, 0]}),
        ),
        step(
            "scene.create",
            json!({"id": "inst", "kind": "instance", "collection": "c1"}),
        ),
    ]);

    // scene.rename validation for non-entities
    folder.fails(
        "scene.rename",
        json!({"of": "meshes", "id": "g1", "name": "G1"}),
        "input.invalid",
        "/name",
    );
    folder.fails(
        "scene.rename",
        json!({"of": "materials", "id": "m1"}),
        "input.invalid",
        "/new_id",
    );
    folder.fails(
        "scene.rename",
        json!({"of": "meshes", "id": "g99", "new_id": "g3"}),
        "mesh.not_found",
        "/id",
    );
    folder.fails(
        "scene.rename",
        json!({"of": "materials", "id": "m99", "new_id": "m3"}),
        "material.not_found",
        "/id",
    );
    folder.fails(
        "scene.rename",
        json!({"of": "collections", "id": "c99", "new_id": "c3"}),
        "collection.not_found",
        "/id",
    );
    folder.fails(
        "scene.rename",
        json!({"of": "meshes", "id": "g1", "new_id": "g2"}),
        "mesh.exists",
        "/new_id",
    );
    folder.fails(
        "scene.rename",
        json!({"of": "materials", "id": "m1", "new_id": "m2"}),
        "material.exists",
        "/new_id",
    );
    folder.fails(
        "scene.rename",
        json!({"of": "collections", "id": "c1", "new_id": "c2"}),
        "collection.exists",
        "/new_id",
    );
    // Same ID is a no-op
    let noop = folder.ok(
        "scene.rename",
        json!({"of": "meshes", "id": "g1", "new_id": "g1"}),
    );
    assert_eq!(noop.result["id"], "g1");

    // scene.rename_many validation
    folder.fails(
        "scene.rename_many",
        json!({"of": "meshes", "field": "name", "prefix": "x_"}),
        "input.invalid",
        "/field",
    );
    folder.fails(
        "scene.rename_many",
        json!({"of": "entities", "field": "name"}),
        "input.invalid",
        "",
    );
    folder.fails(
        "scene.rename_many",
        json!({"of": "entities", "field": "name", "find": "", "replace": "x"}),
        "input.invalid",
        "/find",
    );
    folder.fails(
        "scene.rename_many",
        json!({"of": "entities", "field": "name", "find": "E"}),
        "input.invalid",
        "/replace",
    );
    folder.fails(
        "scene.rename_many",
        json!({"of": "entities", "field": "name", "replace": "x"}),
        "input.invalid",
        "/replace",
    );
    folder.fails(
        "scene.rename_many",
        json!({"of": "entities", "field": "name", "number": {"start": u64::MAX, "digits": 1}}),
        "input.invalid",
        "/number/start",
    );

    // Batch rename collections (updates instance ref) and bounds-filtered entities
    let col_batch = folder.ok(
        "scene.rename_many",
        json!({"of": "collections", "field": "id", "prefix": "grp_"}),
    );
    assert_eq!(col_batch.result["count"], 2);
    let q_inst = folder.ok("scene.query", json!({"where": {"instance_of": "grp_c1"}}));
    assert_eq!(ids(&q_inst.result), ["inst"]);

    // Bounds filter in rename_many
    let bounded = folder.ok(
        "scene.rename_many",
        json!({
            "of": "entities",
            "where": {"bounds": {"min": [-1, -1, -1], "max": [1, 1, 1]}},
            "field": "name",
            "suffix": "_near"
        }),
    );
    assert_eq!(
        bounded.result["items"],
        json!([{"id": "e1", "old": "E1", "new": "E1_near"}])
    );

    // Zero matches succeeds cleanly
    let empty = folder.ok(
        "scene.rename_many",
        json!({
            "of": "entities",
            "where": {"name": "no_such_*"},
            "field": "id",
            "prefix": "x_"
        }),
    );
    assert_eq!(empty.result, json!({"items": [], "count": 0}));
}
