//! End-to-end acceptance tests for #198 (`0.9-04`): WASM plugins, CLI aliases, sandbox limits,
//! SHA-256 locking, atomic batch execution, and MCP integration.
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static NEXT: AtomicU64 = AtomicU64::new(0);

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const STAIRS_WAT: &str = "tests/fixtures/plugins/stairs.wat";
const STAIRS_JSON: &str = "tests/fixtures/plugins/stairs.json";
const STAIRS_WASM: &str = "tests/fixtures/plugins/stairs.wasm";

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "formora-plugins-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }

    fn write(&self, rel: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let p = self.path(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
        p
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap()
    }

    fn run_json(&self, args: &[&str], expected_exit: i32) -> Value {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "args={args:?}\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "non-JSON stdout ({e}): args={args:?}\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        })
    }

    fn init_project(&self, name: &str) -> PathBuf {
        let answer = self.run_json(&["project", "init", "--project", name], 0);
        assert_eq!(answer["ok"], true);
        self.path(name)
    }

    fn compile_wat(&self, name: &str, wat_src: &str) -> PathBuf {
        let wasm = wat::parse_str(wat_src).expect("valid WAT test module");
        self.write(name, wasm)
    }

    fn stairs_wasm_path(&self) -> PathBuf {
        let fixture = Path::new(ROOT).join(STAIRS_WASM);
        if fixture.exists() {
            return fixture;
        }
        let wat_src = fs::read_to_string(Path::new(ROOT).join(STAIRS_WAT)).unwrap();
        self.compile_wat("stairs.wasm", &wat_src)
    }

    fn stairs_manifest_path(&self) -> PathBuf {
        Path::new(ROOT).join(STAIRS_JSON)
    }

    fn install_stairs(&self, project: &str) -> Value {
        let wasm = self.stairs_wasm_path();
        let manifest = self.stairs_manifest_path();
        self.run_json(
            &[
                "plugin",
                "install",
                "--project",
                project,
                "--file",
                wasm.to_str().unwrap(),
                "--manifest",
                manifest.to_str().unwrap(),
            ],
            0,
        )
    }

    fn project_bytes(&self, project: &str) -> Vec<u8> {
        fs::read(self.path(project).join("project.json")).unwrap()
    }

    fn revision(&self, project: &str) -> u64 {
        let doc: Value = serde_json::from_slice(&self.project_bytes(project)).unwrap();
        doc["revision"].as_u64().unwrap()
    }

    fn mcp_exchange(&self, project: &str, messages: &[Value]) -> Vec<Value> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(["mcp", "--project", project])
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let init = json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "plugin-test", "version": "0.1"}
            }
        });
        let initialized = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        writeln!(stdin, "{init}").unwrap();
        writeln!(stdin, "{initialized}").unwrap();
        for msg in messages {
            writeln!(stdin, "{msg}").unwrap();
        }
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "mcp stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn minimal_manifest(id: &str, verb: &str, effect: &str) -> Value {
    json!({
        "id": id,
        "version": "0.1.0",
        "abi": 1,
        "operations": [{
            "verb": verb,
            "summary": "Test plugin operation",
            "effect": effect,
            "input_schema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "seed": {
                        "type": "integer",
                        "minimum": 0,
                        "default": 0,
                        "description": "Deterministic seed."
                    }
                }
            },
            "output_schema": { "type": "object" },
            "examples": [{}]
        }]
    })
}

/// Helper WAT module that ignores its input and returns the given static JSON response.
fn static_response_wat(response_json: &str) -> String {
    let escaped = response_json.bytes().fold(String::new(), |mut acc, b| {
        use std::fmt::Write as _;
        let _ = write!(&mut acc, "\\{b:02x}");
        acc
    });
    let len = response_json.len();
    format!(
        r#"(module
          (memory (export "memory") 1 4)
          (global $heap (mut i32) (i32.const 4096))
          (data (i32.const 1024) "{escaped}")
          (func (export "alloc") (param $n i32) (result i32)
            (local $p i32)
            (local.set $p (global.get $heap))
            (global.set $heap (i32.add (local.get $p) (local.get $n)))
            (local.get $p)
          )
          (func (export "run") (param i32 i32) (result i64)
            (i64.or
              (i64.shl (i64.const {len}) (i64.const 32))
              (i64.const 1024))
          )
        )"#
    )
}

/// AC 1 & Epic #10 Step 7:
/// Install stairs plugin, discover via `ops list --project` (absent without `--project`),
/// run `formora stairs build --project ... --steps 10 --step-height 0.18`,
/// verify 10 steps, each height 0.18 m, total Z bounds height 1.8 m (±1e-9),
/// and 1 `history.undo` returns to 0 entities.
#[test]
fn ac1_stairs_build_bounds_and_single_undo() {
    let ws = Workspace::new();
    ws.init_project("room.formora");

    // Without --project, ops list only has built-ins.
    let before_list = ws.run_json(&["ops", "list"], 0);
    let before_ops = before_list["result"]["operations"].as_array().unwrap();
    assert!(!before_ops.iter().any(|o| o["name"] == "stairs.build"));

    let install = ws.install_stairs("room.formora");
    assert_eq!(install["ok"], true);
    assert_eq!(install["result"]["id"], "stairs");
    assert_eq!(install["result"]["abi"], 1);
    let sha = install["result"]["sha256"].as_str().unwrap();
    assert_eq!(sha.len(), 64);

    // Without --project, ops list STILL excludes project plugins.
    let no_proj_list = ws.run_json(&["ops", "list"], 0);
    assert!(
        !no_proj_list["result"]["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["name"] == "stairs.build")
    );

    // With --project, ops list & ops describe discover stairs.build.
    let with_proj_list = ws.run_json(&["ops", "list", "--project", "room.formora"], 0);
    assert!(
        with_proj_list["result"]["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["name"] == "stairs.build")
    );
    let desc = ws.run_json(
        &[
            "ops",
            "describe",
            "stairs.build",
            "--project",
            "room.formora",
        ],
        0,
    );
    assert_eq!(desc["result"]["name"], "stairs.build");
    assert_eq!(desc["result"]["effect"], "edit");

    let rev_before = ws.revision("room.formora");

    // Direct CLI alias generated from manifest input_schema (Epic #10 Step 7).
    let built = ws.run_json(
        &[
            "stairs",
            "build",
            "--project",
            "room.formora",
            "--steps",
            "10",
            "--step-height",
            "0.18",
        ],
        0,
    );
    assert_eq!(built["ok"], true);
    assert_eq!(built["operation"], "stairs.build");
    assert_eq!(built["revision"], rev_before + 1);
    assert_eq!(built["result"]["steps"], 10);

    // Check 10 steps and total Z bounds height = 1.8 m ± 1e-9.
    let query = ws.run_json(
        &[
            "scene",
            "query",
            "--project",
            "room.formora",
            "--fields",
            "id,world_bounds",
        ],
        0,
    );
    let items = query["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 10, "expected 10 steps, got {items:?}");
    let mut min_z = f64::INFINITY;
    let mut max_z = f64::NEG_INFINITY;
    for item in items {
        let lo = item["world_bounds"]["min"][2].as_f64().unwrap();
        let hi = item["world_bounds"]["max"][2].as_f64().unwrap();
        assert!(
            ((hi - lo) - 0.18).abs() < 1e-9,
            "step {} height {} != 0.18",
            item["id"],
            hi - lo
        );
        min_z = min_z.min(lo);
        max_z = max_z.max(hi);
    }
    let total_height = max_z - min_z;
    assert!(
        (total_height - 1.8).abs() < 1e-9,
        "total height {total_height} != 1.8"
    );

    // One single undo reverts all 10 steps back to 0 objects.
    let undo = ws.run_json(&["undo", "--project", "room.formora"], 0);
    assert_eq!(undo["ok"], true);
    let after_undo = ws.run_json(&["scene", "query", "--project", "room.formora"], 0);
    assert_eq!(after_undo["result"]["total"], 0);
}

/// AC 2: Same input and seed on 2 new projects produce byte-identical `project.json`.
#[test]
fn ac2_deterministic_byte_identical_projects() {
    let ws = Workspace::new();
    ws.init_project("a.formora");
    ws.init_project("b.formora");
    ws.install_stairs("a.formora");
    ws.install_stairs("b.formora");

    let input = r#"{"steps":10,"step_height":0.18,"step_depth":0.28,"width":1.2,"seed":42}"#;
    for p in ["a.formora", "b.formora"] {
        ws.run_json(
            &[
                "ops",
                "run",
                "stairs.build",
                "--project",
                p,
                "--input",
                input,
            ],
            0,
        );
    }
    assert_eq!(
        ws.project_bytes("a.formora"),
        ws.project_bytes("b.formora"),
        "project.json must be byte-identical"
    );
}

/// AC 3: Infinite loop plugin returns `plugin.fuel_exhausted` in under 10 seconds,
/// leaving `revision` unchanged.
#[test]
fn ac3_infinite_loop_fuel_exhausted() {
    let ws = Workspace::new();
    ws.init_project("room.formora");
    let wat_src = r#"(module
      (memory (export "memory") 1 4)
      (func (export "alloc") (param i32) (result i32) (i32.const 1024))
      (func (export "run") (param i32 i32) (result i64)
        (loop $spin (br $spin))
        (i64.const 0)
      )
    )"#;
    let wasm = ws.compile_wat("spin.wasm", wat_src);
    let manifest = ws.write(
        "spin.json",
        serde_json::to_vec(&minimal_manifest("spin", "hang", "edit")).unwrap(),
    );
    ws.run_json(
        &[
            "plugin",
            "install",
            "--project",
            "room.formora",
            "--file",
            wasm.to_str().unwrap(),
            "--manifest",
            manifest.to_str().unwrap(),
        ],
        0,
    );
    let rev_before = ws.revision("room.formora");
    let start = Instant::now();
    let err = ws.run_json(&["spin", "hang", "--project", "room.formora"], 1);
    let elapsed = start.elapsed();
    assert_eq!(err["ok"], false);
    assert_eq!(err["error"]["code"], "plugin.fuel_exhausted");
    assert!(
        elapsed.as_secs_f64() < 10.0,
        "fuel exhaustion took {elapsed:?}, expected < 10s"
    );
    assert_eq!(ws.revision("room.formora"), rev_before);
}

/// AC 4: Module importing a file function fails `plugin.install` with `plugin.forbidden_import`,
/// and `plugin.list` still has 0 entries.
#[test]
fn ac4_forbidden_import_rejected_and_not_installed() {
    let ws = Workspace::new();
    ws.init_project("room.formora");
    let wat_src = r#"(module
      (import "wasi_snapshot_preview1" "path_open" (func $open (param i32) (result i32)))
      (memory (export "memory") 1 4)
      (func (export "alloc") (param i32) (result i32) (i32.const 1024))
      (func (export "run") (param i32 i32) (result i64)
        (drop (call $open (i32.const 0)))
        (i64.const 0)
      )
    )"#;
    let wasm = ws.compile_wat("evil.wasm", wat_src);
    let manifest = ws.write(
        "evil.json",
        serde_json::to_vec(&minimal_manifest("evil", "read", "query")).unwrap(),
    );
    let err = ws.run_json(
        &[
            "plugin",
            "install",
            "--project",
            "room.formora",
            "--file",
            wasm.to_str().unwrap(),
            "--manifest",
            manifest.to_str().unwrap(),
        ],
        1,
    );
    assert_eq!(err["ok"], false);
    assert_eq!(err["error"]["code"], "plugin.forbidden_import");

    let list = ws.run_json(&["plugin", "list", "--project", "room.formora"], 0);
    assert_eq!(list["result"]["plugins"].as_array().unwrap().len(), 0);
}

/// AC 5: Plugin returning 3 operations where the 3rd fails -> first 2 do not take effect,
/// and `revision` is unchanged.
#[test]
fn ac5_third_operation_failure_rolls_back_atomically() {
    let ws = Workspace::new();
    ws.init_project("room.formora");
    let resp = json!({
        "operations": [
            {"operation": "scene.create", "input": {"id": "first", "kind": "cube"}},
            {"operation": "scene.create", "input": {"id": "second", "kind": "cube"}},
            {"operation": "scene.delete", "input": {"id": "does_not_exist"}}
        ],
        "result": {}
    })
    .to_string();
    let wasm = ws.compile_wat("partial.wasm", &static_response_wat(&resp));
    let manifest = ws.write(
        "partial.json",
        serde_json::to_vec(&minimal_manifest("partial", "fail", "edit")).unwrap(),
    );
    ws.run_json(
        &[
            "plugin",
            "install",
            "--project",
            "room.formora",
            "--file",
            wasm.to_str().unwrap(),
            "--manifest",
            manifest.to_str().unwrap(),
        ],
        0,
    );
    let rev_before = ws.revision("room.formora");
    let err = ws.run_json(&["partial", "fail", "--project", "room.formora"], 1);
    assert_eq!(err["ok"], false);
    assert_eq!(err["error"]["code"], "entity.not_found");
    assert_eq!(ws.revision("room.formora"), rev_before);

    let query = ws.run_json(&["scene", "query", "--project", "room.formora"], 0);
    assert_eq!(query["result"]["total"], 0);
}

/// AC 6: Mutating 1 byte of the installed `.wasm` file on disk returns `plugin.corrupt`.
#[test]
fn ac6_corrupted_wasm_returns_plugin_corrupt() {
    let ws = Workspace::new();
    ws.init_project("room.formora");
    let install = ws.install_stairs("room.formora");
    let sha = install["result"]["sha256"].as_str().unwrap();
    let asset_path = ws.path("room.formora").join("assets").join(sha);
    let mut bytes = fs::read(&asset_path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    fs::write(&asset_path, bytes).unwrap();

    let rev_before = ws.revision("room.formora");
    let err = ws.run_json(&["stairs", "build", "--project", "room.formora"], 1);
    assert_eq!(err["ok"], false);
    assert_eq!(err["error"]["code"], "plugin.corrupt");
    assert_eq!(ws.revision("room.formora"), rev_before);
}

/// AC 7: MCP keeps its exact 6 fixed tools; `ops_search`, `ops_describe`, and `ops_run`
/// discover and invoke installed plugin operations, producing byte-identical `project.json`
/// to the CLI.
#[test]
fn ac7_mcp_matches_cli_byte_for_byte() {
    let ws = Workspace::new();
    ws.init_project("cli.formora");
    ws.init_project("mcp.formora");
    ws.install_stairs("cli.formora");
    ws.install_stairs("mcp.formora");

    ws.run_json(
        &[
            "stairs",
            "build",
            "--project",
            "cli.formora",
            "--steps",
            "10",
            "--step-height",
            "0.18",
            "--seed",
            "7",
        ],
        0,
    );

    let replies = ws.mcp_exchange(
        "mcp.formora",
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "ops_search", "arguments": {"domain": "stairs"}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "ops_describe", "arguments": {"name": "stairs.build"}}
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "ops_run",
                    "arguments": {
                        "operation": "stairs.build",
                        "input": {"steps": 10, "step_height": 0.18, "seed": 7}
                    }
                }
            }),
        ],
    );
    // replies[0] is the response to `initialize` (id: 0).
    assert_eq!(replies.len(), 5);
    let replies = &replies[1..];
    let tools = replies[0]["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        vec![
            "ops_search",
            "ops_describe",
            "ops_run",
            "ops_batch",
            "project_query",
            "render"
        ]
    );
    assert_eq!(
        replies[1]["result"]["structuredContent"]["result"]["operations"][0]["name"],
        "stairs.build"
    );
    assert_eq!(
        replies[2]["result"]["structuredContent"]["result"]["name"],
        "stairs.build"
    );
    assert_eq!(replies[3]["result"]["isError"], false);
    assert_eq!(
        ws.project_bytes("cli.formora"),
        ws.project_bytes("mcp.formora"),
        "MCP and CLI must produce byte-identical project.json"
    );
}

#[test]
fn plugin_inspect_list_remove_and_error_cases() {
    let ws = Workspace::new();
    ws.init_project("room.formora");
    let wasm = ws.stairs_wasm_path();
    let manifest = ws.stairs_manifest_path();

    // inspect without a project
    let inspected = ws.run_json(
        &[
            "plugin",
            "inspect",
            "--file",
            wasm.to_str().unwrap(),
            "--manifest",
            manifest.to_str().unwrap(),
        ],
        0,
    );
    assert_eq!(inspected["ok"], true);
    assert_eq!(inspected["result"]["id"], "stairs");
    assert_eq!(inspected["result"]["imports"], json!([]));

    // Built-in domain collision rejected
    let colliding = ws.write(
        "scene.json",
        serde_json::to_vec(&minimal_manifest("scene", "custom", "query")).unwrap(),
    );
    let err = ws.run_json(
        &[
            "plugin",
            "install",
            "--project",
            "room.formora",
            "--file",
            wasm.to_str().unwrap(),
            "--manifest",
            colliding.to_str().unwrap(),
        ],
        1,
    );
    assert_eq!(err["error"]["code"], "plugin.invalid_manifest");

    // Install, duplicate install, list, remove, remove missing
    ws.install_stairs("room.formora");
    let dup = ws.run_json(
        &[
            "plugin",
            "install",
            "--project",
            "room.formora",
            "--file",
            wasm.to_str().unwrap(),
            "--manifest",
            manifest.to_str().unwrap(),
        ],
        1,
    );
    assert_eq!(dup["error"]["code"], "plugin.already_exists");

    let list = ws.run_json(&["plugin", "list", "--project", "room.formora"], 0);
    assert_eq!(list["result"]["plugins"].as_array().unwrap().len(), 1);
    assert_eq!(list["result"]["plugins"][0]["id"], "stairs");

    let removed = ws.run_json(
        &[
            "plugin",
            "remove",
            "--project",
            "room.formora",
            "--id",
            "stairs",
        ],
        0,
    );
    assert_eq!(removed["ok"], true);

    let missing = ws.run_json(
        &[
            "plugin",
            "remove",
            "--project",
            "room.formora",
            "--id",
            "stairs",
        ],
        1,
    );
    assert_eq!(missing["error"]["code"], "plugin.not_found");
}

/// Regression test for #307: once a plugin is installed, MCP `ops_run` loads dynamic plugin
/// operations into its registry. `plugin.inspect` must still succeed and `plugin.install`
/// must return `plugin.already_exists` rather than `plugin.invalid_manifest`.
#[test]
fn regression_307_mcp_inspect_and_duplicate_install_after_install() {
    let ws = Workspace::new();
    ws.init_project("room.formora");
    ws.install_stairs("room.formora");

    let wasm = ws.stairs_wasm_path();
    let manifest = ws.stairs_manifest_path();

    let replies = ws.mcp_exchange(
        "room.formora",
        &[
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "ops_run",
                    "arguments": {
                        "operation": "plugin.inspect",
                        "input": {
                            "file": wasm.to_str().unwrap(),
                            "manifest": manifest.to_str().unwrap()
                        }
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "ops_run",
                    "arguments": {
                        "operation": "plugin.install",
                        "input": {
                            "file": wasm.to_str().unwrap(),
                            "manifest": manifest.to_str().unwrap()
                        }
                    }
                }
            }),
        ],
    );
    assert_eq!(replies.len(), 3);
    let inspect_reply = &replies[1]["result"];
    assert_eq!(
        inspect_reply["isError"], false,
        "plugin.inspect via MCP should succeed when plugin is already installed: {inspect_reply}"
    );
    assert_eq!(inspect_reply["structuredContent"]["result"]["id"], "stairs");

    let dup_reply = &replies[2]["result"];
    assert_eq!(dup_reply["isError"], true);
    assert_eq!(
        dup_reply["structuredContent"]["error"]["code"],
        "plugin.already_exists",
        "duplicate plugin.install via MCP should return plugin.already_exists: {dup_reply}"
    );
}

/// Defense-in-depth for #307: hand-edited `project.json` with a reserved plugin ID is rejected.
#[test]
fn regression_307_reserved_plugin_id_in_project_json_is_invalid() {
    let ws = Workspace::new();
    ws.init_project("room.formora");
    let proj_path = ws.path("room.formora").join("project.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&proj_path).unwrap()).unwrap();
    doc["plugins"] = json!({
        "ops": {
            "id": "ops",
            "version": "0.1.0",
            "abi": 1,
            "sha256": "0".repeat(64),
            "permissions": ["scene_read"],
            "effects": ["query"],
            "operations": [{
                "verb": "list",
                "summary": "Shadow ops",
                "effect": "query",
                "input_schema": { "type": "object", "properties": {} },
                "output_schema": { "type": "object" },
                "examples": [{}]
            }]
        }
    });
    fs::write(&proj_path, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
    let err = ws.run_json(&["validate", "--project", "room.formora"], 1);
    assert_eq!(err["error"]["code"], "scene.invalid");
}
