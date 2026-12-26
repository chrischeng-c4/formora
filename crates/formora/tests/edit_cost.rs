//! Tests for issue #211: edit cost proportional to change size, byte-identical output,
//! 200-seed differential oracle equivalence, and broken-reference error parity.
use formora::call::{Completed, Options};
use formora::changes;
use formora::error::Code;
use formora::mesh::{MeshHandle, from_bytes};
use formora::operation::{Project, Registry, Result};
use formora::operations::registry;
use formora::project::call;
#[cfg(unix)]
use formora::scene::Geometry;
use formora::scene::{Command as SceneCommand, Entity, EntityKind, Scene, Transform};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
#[cfg(unix)]
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const ROOM: &str = "bench.formora";

struct TempProject(PathBuf);

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl TempProject {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "formora-edit-cost-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> PathBuf {
        self.0.join(ROOM)
    }

    fn doc_path(&self) -> PathBuf {
        self.path().join("project.json")
    }

    fn doc_bytes(&self) -> Vec<u8> {
        fs::read(self.doc_path()).unwrap()
    }

    fn doc_value(&self) -> Value {
        serde_json::from_slice(&self.doc_bytes()).unwrap()
    }

    fn call(&self, name: &str, input: Value) -> Result<Completed> {
        call(
            operations(),
            name,
            input,
            Some(&self.path()),
            Options::default(),
        )
    }

    fn call_opts(&self, name: &str, input: Value, options: Options) -> Result<Completed> {
        call(operations(), name, input, Some(&self.path()), options)
    }
}

fn operations() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| registry().unwrap())
}

/// Independent full-document oracle: builds the exact canonical document bytes for `scene`.
fn oracle_document_value(scene: &Scene) -> Value {
    let without_meshes = Scene {
        mesh_assets: BTreeMap::new(),
        ..scene.clone()
    };
    let mut doc = serde_json::to_value(without_meshes).expect("scene serializes");
    doc["schema_version"] = json!(2);
    if !scene.mesh_assets.is_empty() {
        let names: Map<String, Value> = scene
            .mesh_assets
            .iter()
            .map(|(id, handle)| (id.clone(), json!({ "asset": handle.id().to_string() })))
            .collect();
        doc["mesh_assets"] = Value::Object(names);
    }
    doc.sort_all_objects();
    doc
}

fn oracle_document_bytes(doc: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(doc).expect("doc serializes");
    bytes.push(b'\n');
    bytes
}

/// Loads a Scene purely through public JSON APIs + `assets/<sha256>` files (independent oracle).
fn oracle_load_scene(bytes: &[u8], project_path: &Path) -> Scene {
    let mut dom: Value = serde_json::from_slice(bytes).unwrap();
    let fields = dom.as_object_mut().unwrap();
    let meshes = fields.remove("mesh_assets");
    fields.insert("schema_version".into(), json!(1));
    let mut scene: Scene = serde_json::from_value(dom).unwrap();
    if let Some(Value::Object(meshes)) = meshes {
        for (id, entry) in meshes {
            let asset_hash = entry["asset"].as_str().unwrap();
            let asset_bytes = fs::read(project_path.join("assets").join(asset_hash)).unwrap();
            let asset = from_bytes(&asset_bytes).unwrap();
            scene.mesh_assets.insert(id, MeshHandle::from(asset));
        }
    }
    scene
}

type OracleResult = (Option<Vec<u8>>, Option<Value>, Option<u64>);

/// Independent full-clone + full-validate + full-document oracle for a single call on `bytes`.
fn oracle_call(
    bytes: &[u8],
    project_path: &Path,
    name: &str,
    input: Value,
    options: Options,
) -> Result<OracleResult> {
    let before_scene = oracle_load_scene(bytes, project_path);
    before_scene.validate().unwrap();
    let before_doc = oracle_document_value(&before_scene);

    let completed = operations().call(name, input, Some(Project::of(&before_scene)), options)?;
    if let Some(after_scene) = completed.scene {
        after_scene.validate().unwrap();
        let after_doc = oracle_document_value(&after_scene);
        let expected_changes = changes::between(&before_doc, &after_doc);
        let expected_bytes = oracle_document_bytes(&after_doc);
        Ok((
            Some(expected_bytes),
            Some(expected_changes),
            completed.revision,
        ))
    } else {
        Ok((None, completed.changes, completed.revision))
    }
}

/// Creates a valid project with `entity_count` entities and `mesh_count` stored mesh assets.
#[cfg(unix)]
fn make_large_project(entity_count: usize, mesh_count: usize) -> TempProject {
    let temp = TempProject::new();
    temp.call("project.init", json!({})).unwrap();
    let mut mesh_ops = Vec::with_capacity(mesh_count);
    for m in 0..mesh_count {
        let s = 1.0 + (m as f64) * 0.01;
        mesh_ops.push(json!({
            "operation": "mesh.set_asset",
            "input": {
                "mesh": format!("m{m:03}"),
                "asset": {
                    "vertices": {"a": [0.0, 0.0, 0.0], "b": [s, 0.0, 0.0], "c": [0.0, s, 0.0]},
                    "triangles": {"t": {
                        "vertices": ["a", "b", "c"],
                        "uv_layers": {},
                        "corner_normals": null,
                        "material_slot": null
                    }},
                    "material_slots": []
                }
            }
        }));
    }
    temp.call("batch.run", json!({"operations": mesh_ops}))
        .unwrap();

    // Populate entities directly via canonical Scene bytes so fixture creation is fast.
    let mut scene = oracle_load_scene(&temp.doc_bytes(), &temp.path());
    scene.materials.insert(
        "mat0".into(),
        formora::scene::Material {
            base_color: [0.5, 0.6, 0.7, 1.0],
            roughness: 0.4,
            metallic: 0.1,
        },
    );
    for i in 0..entity_count {
        let mesh_id = format!("m{:03}", i % mesh_count);
        let id = format!("e{i:05}");
        let t = Transform {
            translation: [i as f64 * 0.25, (i % 100) as f64, (i % 10) as f64 * 0.5],
            ..Transform::default()
        };
        scene.entities.insert(
            id.clone(),
            Entity {
                name: id,
                parent: None,
                transform: t,
                content: EntityKind::Mesh {
                    geometry: Geometry::Asset { id: mesh_id },
                    material: Some("mat0".into()),
                },
            },
        );
    }
    scene.revision += 1;
    let doc = oracle_document_value(&scene);
    let bytes = oracle_document_bytes(&doc);
    fs::write(temp.doc_path(), bytes).unwrap();
    temp
}

#[cfg(unix)]
fn run_cli_measured(args: &[&str], stdin_bytes: Option<&[u8]>) -> (f64, f64, Value) {
    // Use Python's resource.getrusage(RUSAGE_CHILDREN) to capture exact child CPU (user + sys) ms.
    let bin = env!("CARGO_BIN_EXE_formora");
    let script = r#"
import json, resource, subprocess, sys, time
bin_path = sys.argv[1]
args = sys.argv[2:]
data = sys.stdin.buffer.read() if args and args[0] == "--__stdin__" else None
if data is not None:
    args = args[1:]
before = resource.getrusage(resource.RUSAGE_CHILDREN)
t0 = time.perf_counter()
proc = subprocess.run([bin_path] + args, input=data, capture_output=True)
wall_ms = (time.perf_counter() - t0) * 1000.0
after = resource.getrusage(resource.RUSAGE_CHILDREN)
cpu_ms = ((after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime)) * 1000.0
if proc.returncode != 0:
    sys.stderr.write(f"exit {proc.returncode}: {proc.stdout.decode(errors='replace')} {proc.stderr.decode(errors='replace')}\n")
    sys.exit(proc.returncode)
out = {"cpu_ms": cpu_ms, "wall_ms": wall_ms, "answer": json.loads(proc.stdout.decode())}
sys.stdout.write(json.dumps(out))
"#;
    let mut cmd = Command::new("python3");
    cmd.arg("-c").arg(script).arg(bin);
    if stdin_bytes.is_some() {
        cmd.arg("--__stdin__");
    }
    cmd.args(args)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn python3 timing wrapper");
    if let Some(bytes) = stdin_bytes {
        child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "measured CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    (
        parsed["cpu_ms"].as_f64().unwrap(),
        parsed["wall_ms"].as_f64().unwrap(),
        parsed["answer"].clone(),
    )
}

#[cfg(unix)]
fn make_batch_payload(steps: usize, entity_count: usize) -> Vec<u8> {
    let ops: Vec<Value> = (0..steps)
        .map(|i| {
            let id = format!("e{:05}", i % entity_count);
            json!({
                "operation": "scene.set_transform",
                "input": {
                    "id": id,
                    "translation": [i as f64 * 0.1, (i % 50) as f64 * 0.2, 1.25]
                }
            })
        })
        .collect();
    serde_json::to_vec(&json!({ "operations": ops })).unwrap()
}

/// AC 1: single `scene set-transform` subprocess on 10k entities / 100 meshes uses < 60 ms CPU.
#[test]
#[cfg(unix)]
fn ac1_single_set_transform_cpu_under_60ms() {
    let temp = make_large_project(10_000, 100);
    let doc_bytes = temp.doc_bytes().len();
    assert!(
        doc_bytes > 3_000_000,
        "expected ~5 MB project.json, got {doc_bytes} bytes"
    );
    let project = temp.path().to_str().unwrap().to_owned();
    let mut cpu_samples = Vec::new();
    let mut wall_samples = Vec::new();
    // Warm up OS page cache, then measure 5 edits.
    for run in 0..6 {
        let tx = format!("{:.3},2.0,3.0", run as f64 + 1.5);
        let (cpu_ms, wall_ms, answer) = run_cli_measured(
            &[
                "scene",
                "set-transform",
                "--project",
                &project,
                "--id",
                "e05000",
                "--translation",
                &tx,
            ],
            None,
        );
        assert_eq!(answer["ok"], true);
        assert_eq!(
            answer["changes"],
            json!({"entities": {"changed": ["e05000"]}})
        );
        if run > 0 {
            cpu_samples.push(cpu_ms);
            wall_samples.push(wall_ms);
        }
    }
    cpu_samples.sort_by(f64::total_cmp);
    wall_samples.sort_by(f64::total_cmp);
    let median_cpu = cpu_samples[cpu_samples.len() / 2];
    let median_wall = wall_samples[wall_samples.len() / 2];
    eprintln!(
        "AC1 (10k entities, {doc_bytes} B): median CPU = {median_cpu:.2} ms (samples {cpu_samples:.2?}), median wall = {median_wall:.2} ms (samples {wall_samples:.2?})"
    );
    if !cfg!(debug_assertions) {
        assert!(
            median_cpu < 60.0,
            "AC1 FAILED: median CPU {median_cpu:.2} ms >= 60.0 ms"
        );
    }
}

/// AC 2 & AC 3: 1,000-step batch < 1 s on 10k entities, and 10k -> 20k growth <= open + save diff.
#[test]
#[cfg(unix)]
fn ac2_ac3_batch_1000_steps_and_scaling() {
    let p10 = make_large_project(10_000, 100);
    let p20 = make_large_project(20_000, 100);
    let payload_1000 = make_batch_payload(1_000, 10_000);
    let p10_path = p10.path().to_str().unwrap().to_owned();
    let p20_path = p20.path().to_str().unwrap().to_owned();

    // Verify AC 2 using the real binary with --input - (never >32 KiB inline argv).
    let (batch10_cpu, batch10_wall, answer10) = run_cli_measured(
        &["batch", "--project", &p10_path, "--input", "-"],
        Some(&payload_1000),
    );
    assert_eq!(answer10["ok"], true);
    assert_eq!(
        answer10["result"]["results"].as_array().unwrap().len(),
        1_000
    );
    assert_eq!(answer10["revision"], 3);
    assert_eq!(
        answer10["changes"]["entities"]["changed"]
            .as_array()
            .unwrap()
            .len(),
        1_000
    );

    // Measure 20k 1,000-step batch.
    let (batch20_cpu, batch20_wall, answer20) = run_cli_measured(
        &["batch", "--project", &p20_path, "--input", "-"],
        Some(&payload_1000),
    );
    assert_eq!(answer20["ok"], true);
    assert_eq!(
        answer20["result"]["results"].as_array().unwrap().len(),
        1_000
    );

    // Measure open + save cost on 10k vs 20k via a single no-op transform edit (identical value).
    let single_10 = |p: &str| {
        let (cpu, wall, _) = run_cli_measured(
            &[
                "scene",
                "set-transform",
                "--project",
                p,
                "--id",
                "e00001",
                "--translation",
                "0.1,0.2,1.25",
            ],
            None,
        );
        (cpu, wall)
    };
    let (single10_cpu, single10_wall) = single_10(&p10_path);
    let (single20_cpu, single20_wall) = single_10(&p20_path);

    let batch_growth_cpu = batch20_cpu - batch10_cpu;
    let open_save_growth_cpu = single20_cpu - single10_cpu;
    let batch_growth_wall = batch20_wall - batch10_wall;
    let open_save_growth_wall = single20_wall - single10_wall;

    eprintln!(
        "AC2 (10k, 1000-step batch): CPU={batch10_cpu:.2} ms, wall={batch10_wall:.2} ms\n\
         AC3 (20k, 1000-step batch): CPU={batch20_cpu:.2} ms, wall={batch20_wall:.2} ms\n\
         AC3 single 10k: CPU={single10_cpu:.2} ms wall={single10_wall:.2} ms | single 20k: CPU={single20_cpu:.2} ms wall={single20_wall:.2} ms\n\
         AC3 CPU growth: batch={batch_growth_cpu:.2} ms vs open+save={open_save_growth_cpu:.2} ms\n\
         AC3 wall growth: batch={batch_growth_wall:.2} ms vs open+save={open_save_growth_wall:.2} ms"
    );

    if !cfg!(debug_assertions) {
        assert!(
            batch10_wall < 1000.0,
            "AC2 FAILED: 1000-step batch wall {batch10_wall:.2} ms >= 1000.0 ms"
        );
        assert!(
            batch_growth_cpu <= open_save_growth_cpu + 50.0,
            "AC3 FAILED: batch CPU growth {batch_growth_cpu:.2} ms exceeded open+save growth {open_save_growth_cpu:.2} ms + 50 ms"
        );
    }
}

/// SplitMix64 deterministic PRNG for AC 4.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn f64_val(&mut self) -> f64 {
        match self.next() % 16 {
            0 => -0.0,
            1 => 0.0,
            _ => (self.next() % 200_001) as f64 / 100.0 - 1000.0,
        }
    }

    fn op(&mut self) -> (&'static str, Value) {
        let e = format!("e{}", self.next() % 6);
        let e2 = format!("e{}", self.next() % 6);
        let m = format!("m{}", self.next() % 3);
        let mat = format!("mat{}", self.next() % 2);
        let col = format!("col{}", self.next() % 2);
        let door = format!("d{}", self.next() % 2);
        let pos = [self.f64_val(), self.f64_val(), self.f64_val()];
        match self.next() % 22 {
            0 | 1 => (
                "scene.create",
                json!({"id": e, "kind": "cube", "translation": pos}),
            ),
            2 => ("scene.create", json!({"id": e, "kind": "camera"})),
            3 => ("scene.create", json!({"id": e, "kind": "mesh", "mesh": m})),
            4..=6 => ("scene.set_transform", json!({"id": e, "translation": pos})),
            7 => (
                "scene.set_transform",
                json!({"id": e, "translation": [1.0, 2.0, 3.0], "relative": true}),
            ),
            8 => ("scene.reparent", json!({"id": e, "parent": e2})),
            9 => (
                "scene.delete",
                json!({"id": e, "recursive": self.next() % 2 == 0}),
            ),
            10 => (
                "material.set",
                json!({"id": mat, "base_color": [0.2, 0.4, 0.6, 1.0], "roughness": 0.5, "metallic": 0.1}),
            ),
            11 => (
                "mesh.set_asset",
                json!({
                    "mesh": m,
                    "asset": {
                        "vertices": {"a": [0.0, 0.0, 0.0], "b": [1.0 + (self.next() % 3) as f64, 0.0, 0.0], "c": [0.0, 1.0, 0.0]},
                        "triangles": {"t": {
                            "vertices": ["a", "b", "c"],
                            "uv_layers": {},
                            "corner_normals": null,
                            "material_slot": null
                        }},
                        "material_slots": []
                    }
                }),
            ),
            12 => ("collection.create", json!({"id": col})),
            13 => ("collection.link", json!({"id": col, "add": [e]})),
            14 => (
                "collection.set_visible",
                json!({"id": col, "visible": self.next() % 2 == 0}),
            ),
            15 => ("collection.delete", json!({"id": col})),
            16 => (
                "door.create",
                json!({"id": door, "entity": e, "closed_rotation": [0, 0, 0, 1], "open_rotation": [0.0, 0.0, std::f64::consts::FRAC_1_SQRT_2, std::f64::consts::FRAC_1_SQRT_2], "duration_seconds": 2.0}),
            ),
            17 => (
                "door.trigger",
                json!({"id": door, "open": self.next() % 2 == 0}),
            ),
            18 => (
                "scene.advance",
                json!({"seconds": (self.next() % 5) as f64 * 0.25}),
            ),
            19 => (
                "scene.set_active_camera",
                json!({"id": if self.next() % 2 == 0 { Value::String(e) } else { Value::Null }}),
            ),
            20 => (
                "annotation.add",
                json!({"text": format!("note {}", self.next() % 100), "position": pos}),
            ),
            _ => (
                "scene.set_transform",
                json!({"id": e, "scale": [1.0, 1.0, 1.0]}),
            ),
        }
    }
}

fn without_revision(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter(|line| !line.starts_with("  \"revision\": "))
        .fold(String::new(), |mut acc, line| {
            acc.push_str(line);
            acc.push('\n');
            acc
        })
}

/// AC 4: 200 fixed seeds of random multi-op edits, batches, undo & redo match the full oracle.
#[test]
fn ac4_200_seeds_match_full_oracle() {
    let start = Instant::now();
    for seed in 0_u64..200 {
        let mut rng = Rng(seed.wrapping_add(1).wrapping_mul(0x517c_c1b7_2722_0a95));
        let temp = TempProject::new();
        temp.call("project.init", json!({})).unwrap();
        let mut snapshots = vec![temp.doc_bytes()];

        for step in 0..10 {
            let before_bytes = temp.doc_bytes();
            let (name, input) = if step == 5 {
                let batch_ops: Vec<Value> = (0..3)
                    .map(|_| {
                        let (op, inp) = rng.op();
                        json!({"operation": op, "input": inp})
                    })
                    .collect();
                ("batch.run", json!({"operations": batch_ops}))
            } else {
                rng.op()
            };

            let oracle = oracle_call(
                &before_bytes,
                &temp.path(),
                name,
                input.clone(),
                Options::default(),
            );
            let actual = temp.call(name, input.clone());

            match (oracle, actual) {
                (Ok((exp_bytes, exp_changes, exp_rev)), Ok(done)) => {
                    assert_eq!(
                        done.revision, exp_rev,
                        "seed {seed} step {step} {name}: revision"
                    );
                    assert_eq!(
                        done.changes, exp_changes,
                        "seed {seed} step {step} {name}: changes"
                    );
                    if let Some(exp_bytes) = exp_bytes {
                        let got_bytes = temp.doc_bytes();
                        assert!(
                            got_bytes == exp_bytes,
                            "seed {seed} step {step} {name}: project.json mismatch\nexpected:\n{}\ngot:\n{}",
                            String::from_utf8_lossy(&exp_bytes),
                            String::from_utf8_lossy(&got_bytes)
                        );
                        snapshots.push(got_bytes);
                    }
                }
                (Err(exp_err), Err(got_err)) => {
                    assert_eq!(
                        got_err.code, exp_err.code,
                        "seed {seed} step {step} {name}: error code mismatch (expected {exp_err}, got {got_err})"
                    );
                    assert!(
                        temp.doc_bytes() == before_bytes,
                        "seed {seed} step {step} {name}: failed call mutated project.json"
                    );
                }
                (exp, got) => {
                    panic!(
                        "seed {seed} step {step} {name}: outcome mismatch\noracle={exp:?}\nactual={got:?}"
                    );
                }
            }
        }

        // Verify undo and redo restore the exact saved bytes (aside from monotonically growing revision).
        if snapshots.len() > 1 {
            let latest = snapshots.last().unwrap().clone();
            let prev = snapshots[snapshots.len() - 2].clone();
            temp.call("history.undo", json!({"steps": 1})).unwrap();
            assert_eq!(
                without_revision(&temp.doc_bytes()),
                without_revision(&prev),
                "seed {seed}: undo mismatch"
            );
            temp.call("history.redo", json!({"steps": 1})).unwrap();
            assert_eq!(
                without_revision(&temp.doc_bytes()),
                without_revision(&latest),
                "seed {seed}: redo mismatch"
            );
        }
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(120),
        "AC4 took too long: {elapsed:?}"
    );
}

/// AC 5: edits and batches that break references or expectations fail identically with revision unchanged.
#[test]
fn ac5_broken_references_and_bad_revision_match_oracle() {
    let temp = TempProject::new();
    temp.call("project.init", json!({})).unwrap();
    temp.call("scene.create", json!({"id": "parent", "kind": "empty"}))
        .unwrap();
    temp.call(
        "scene.create",
        json!({"id": "child", "kind": "cube", "parent": "parent"}),
    )
    .unwrap();
    temp.call("scene.create", json!({"id": "cam", "kind": "camera"}))
        .unwrap();
    temp.call("scene.set_active_camera", json!({"id": "cam"}))
        .unwrap();
    temp.call(
        "door.create",
        json!({
            "id": "d1",
            "entity": "child",
            "closed_rotation": [0, 0, 0, 1],
            "open_rotation": [0.0, 0.0, std::f64::consts::FRAC_1_SQRT_2, std::f64::consts::FRAC_1_SQRT_2],
            "duration_seconds": 1.0
        }),
    )
    .unwrap();
    temp.call(
        "material.set",
        json!({"id": "m1", "base_color": [1, 0, 0, 1], "roughness": 0.5, "metallic": 0.0}),
    )
    .unwrap();
    temp.call(
        "scene.create",
        json!({"id": "box", "kind": "cube", "material": "m1"}),
    )
    .unwrap();
    temp.call("collection.create", json!({"id": "col1"}))
        .unwrap();
    temp.call(
        "scene.create",
        json!({"id": "inst", "kind": "instance", "collection": "col1"}),
    )
    .unwrap();
    temp.call(
        "mesh.set_asset",
        json!({
            "mesh": "mesh1",
            "asset": {
                "vertices": {"a": [0, 0, 0], "b": [1, 0, 0], "c": [0, 1, 0]},
                "triangles": {"t": {
                    "vertices": ["a", "b", "c"],
                    "uv_layers": {},
                    "corner_normals": null,
                    "material_slot": null
                }},
                "material_slots": []
            }
        }),
    )
    .unwrap();
    temp.call(
        "scene.create",
        json!({"id": "mesh_ent", "kind": "mesh", "mesh": "mesh1"}),
    )
    .unwrap();

    let before_bytes = temp.doc_bytes();
    let before_rev = temp.doc_value()["revision"].as_u64().unwrap();

    let cases = [
        // Delete entity with children.
        ("scene.delete", json!({"id": "parent"})),
        // Delete entity referenced by door.
        ("scene.delete", json!({"id": "child"})),
        // Delete active camera.
        ("scene.delete", json!({"id": "cam"})),
        // Delete collection referenced by instance.
        ("collection.delete", json!({"id": "col1"})),
        // Delete mesh referenced by entity.
        ("mesh.delete_asset", json!({"mesh": "mesh1"})),
        // Parent cycle.
        ("scene.reparent", json!({"id": "parent", "parent": "child"})),
        // Rotating a door-controlled entity directly breaks door rotation agreement.
        (
            "scene.set_transform",
            json!({"id": "child", "rotation_euler_degrees": [0, 0, 45]}),
        ),
        // Batch where step 1 succeeds and step 2 breaks a reference -> whole batch rolls back.
        (
            "batch.run",
            json!({
                "operations": [
                    {"operation": "scene.set_transform", "input": {"id": "box", "translation": [9, 9, 9]}},
                    {"operation": "scene.delete", "input": {"id": "cam"}}
                ]
            }),
        ),
        // Batch where step 1 mutates transform and step 2 creates a parent cycle -> rollback.
        (
            "batch.run",
            json!({
                "operations": [
                    {"operation": "scene.set_transform", "input": {"id": "box", "translation": [5, 5, 5]}},
                    {"operation": "scene.reparent", "input": {"id": "parent", "parent": "child"}}
                ]
            }),
        ),
        // Batch where step 1 sets transform on door entity to disagree -> rollback.
        (
            "batch.run",
            json!({
                "operations": [
                    {"operation": "scene.set_transform", "input": {"id": "box", "translation": [3, 3, 3]}},
                    {"operation": "scene.set_transform", "input": {"id": "child", "rotation_euler_degrees": [0, 0, 45]}}
                ]
            }),
        ),
    ];

    for (name, input) in cases {
        let exp_err = oracle_call(
            &before_bytes,
            &temp.path(),
            name,
            input.clone(),
            Options::default(),
        )
        .expect_err("oracle must fail");
        let got_err = temp.call(name, input.clone()).expect_err("call must fail");
        assert_eq!(got_err.code, exp_err.code, "{name} {input}");
        assert_eq!(
            temp.doc_bytes(),
            before_bytes,
            "{name} mutated project.json"
        );
        assert_eq!(
            temp.doc_value()["revision"].as_u64().unwrap(),
            before_rev,
            "{name} changed revision"
        );
    }

    // Bad --expect-revision leaves project.json and revision untouched.
    let bad_rev = Options {
        expect_revision: Some(before_rev + 99),
        ..Options::default()
    };
    let err = temp
        .call_opts(
            "scene.set_transform",
            json!({"id": "box", "translation": [1, 2, 3]}),
            bad_rev,
        )
        .unwrap_err();
    assert_eq!(err.code, Code::RevisionConflict);
    assert_eq!(temp.doc_bytes(), before_bytes);

    // Direct Command::DeleteEntity leaving dangling door/camera still returns SceneInvalid.
    let mut scene = Scene::default();
    SceneCommand::CreateEntity {
        id: "cam".into(),
        entity: Entity {
            name: "cam".into(),
            parent: None,
            transform: Transform::default(),
            content: EntityKind::Camera {
                vertical_fov_degrees: 60.0,
                near: 0.1,
                far: 100.0,
            },
        },
    }
    .apply(&mut scene)
    .unwrap();
    scene.active_camera = Some("cam".into());
    scene.validate().unwrap();
    SceneCommand::DeleteEntity { id: "cam".into() }
        .apply(&mut scene)
        .unwrap();
    assert!(scene.validate().is_err());
}

#[test]
fn regression_review_310_diff_revisions_in_batch_and_non_canonical_fallback() {
    // Bug 1: `diff.revisions` inside `batch.run` must read the saved `Folder::scene`.
    let temp = TempProject::new();
    temp.call("project.init", json!({})).unwrap();
    temp.call("scene.create", json!({"id": "box", "kind": "cube"}))
        .unwrap();
    let standalone = temp
        .call("diff.revisions", json!({"from": 0, "to": 1}))
        .unwrap();
    let batched = temp
        .call(
            "batch.run",
            json!({
                "operations": [
                    {"operation": "diff.revisions", "input": {"from": 0, "to": 1}}
                ]
            }),
        )
        .unwrap();
    assert_eq!(batched.result["results"][0], standalone.result);

    // Bug 2: non-canonical untouched fields in `project.json` must fall back to full canonical output.
    temp.call("scene.create", json!({"id": "box2", "kind": "cube"}))
        .unwrap();
    let canonical_text = String::from_utf8(temp.doc_bytes()).unwrap();
    // Inject: (a) empty omittable `"collections": {}`, (b) `1.00`, (c) swapped `"parent"` before `"name"` in `box2`.
    let non_canonical = canonical_text
        .replace(
            "  \"doors\": {},\n",
            "  \"collections\": {},\n  \"doors\": {},\n",
        )
        .replace("1.0", "1.00")
        .replace(
            "      \"name\": \"box2\",\n      \"parent\": null,",
            "      \"parent\": null,\n      \"name\": \"box2\",",
        );
    assert_ne!(non_canonical, canonical_text);
    fs::write(temp.doc_path(), non_canonical.as_bytes()).unwrap();

    let done = temp
        .call(
            "scene.set_transform",
            json!({"id": "box", "translation": [1.0, 2.0, 3.0]}),
        )
        .unwrap();
    let got_bytes = temp.doc_bytes();
    let expected_scene = oracle_load_scene(&got_bytes, &temp.path());
    let expected_bytes = oracle_document_bytes(&oracle_document_value(&expected_scene));
    assert_eq!(
        String::from_utf8(got_bytes).unwrap(),
        String::from_utf8(expected_bytes).unwrap(),
        "non-canonical untouched bytes were preserved instead of canonicalized (rev {:?})",
        done.revision
    );
}
