//! Exhaustive CLI E2E scenario matrix executed through the compiled `formora` binary.
use serde_json::{Map, Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-cli-e2e-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn fixtures() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
    }
    fn run(&self, args: &[String]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .output()
            .unwrap()
    }
    fn run_str(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .output()
            .unwrap()
    }
    fn run_stdin(&self, args: &[&str], input: &[u8]) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(input);
        drop(stdin);
        child.wait_with_output().unwrap()
    }
    fn init_project(&self, name: &str) -> PathBuf {
        let project = self.path(name);
        let out = self.run_str(&["project", "init", "--project", project.to_str().unwrap()]);
        assert!(
            out.status.success(),
            "project init failed: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        project
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn json_out(output: &Output) -> Value {
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    let trimmed = text.trim();
    serde_json::from_str(trimmed).unwrap_or_else(|e| {
        panic!(
            "stdout was not JSON ({e}):\nstdout: {text}\nstderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn rewrite_paths(op: &str, input: &Value, ws: &Workspace, tag: &str) -> Value {
    let fixtures = Workspace::fixtures();
    let mut out = input.clone();
    let Some(obj) = out.as_object_mut() else {
        return out;
    };
    for key in [
        "file",
        "font",
        "manifest",
        "a",
        "b",
        "replay",
        "input_log",
        "left",
        "right",
        "base",
        "ours",
        "theirs",
        "path",
        "job",
        "dir",
    ] {
        if let Some(Value::String(rel)) = obj.get(key) {
            if !Path::new(rel).is_absolute() {
                let candidate = fixtures.join(rel);
                if candidate.exists() {
                    obj.insert(key.into(), json!(candidate.to_str().unwrap()));
                }
            }
        }
    }
    if op == "asset.add_library" {
        if let Some(Value::String(rel)) = obj.get("path") {
            let stripped = rel.strip_prefix("../").unwrap_or(rel);
            let candidate = fixtures.join(stripped);
            if candidate.exists() {
                obj.insert("path".into(), json!(candidate.to_str().unwrap()));
            }
        }
    }
    if op == "project.migrate" && obj.get("file").is_some() {
        let legacy = ws.path(&format!("{tag}-legacy.scene.json"));
        if !legacy.exists() {
            let out = ws.run_str(&[
                "scene",
                "init",
                "--scene",
                legacy.to_str().unwrap(),
                "--demo-room",
            ]);
            assert!(out.status.success());
        }
        obj.insert("file".into(), json!(legacy.to_str().unwrap()));
    }
    if op == "package.build" {
        let target = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            "macos-aarch64"
        } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            "macos-x86_64"
        } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            "windows-x86_64"
        } else {
            "linux-x86_64"
        };
        obj.insert("target".into(), json!(target));
    }
    if matches!(op, "package.verify" | "package.run") {
        let src = ws.path("fixture-pkg-src.formora");
        let pkg = ws.path("fixture-pkg-out");
        if !pkg.exists() {
            let init = ws.run_str(&["project", "init", "--project", src.to_str().unwrap()]);
            assert!(init.status.success());
            let target = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
                "macos-aarch64"
            } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
                "macos-x86_64"
            } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
                "windows-x86_64"
            } else {
                "linux-x86_64"
            };
            let build = ws.run_str(&[
                "package",
                "build",
                "--project",
                src.to_str().unwrap(),
                "--target",
                target,
                "--output",
                pkg.to_str().unwrap(),
            ]);
            assert!(
                build.status.success(),
                "fixture package.build failed: {}",
                String::from_utf8_lossy(&build.stdout)
            );
        }
        obj.insert("dir".into(), json!(pkg.to_str().unwrap()));
    }
    if op == "profile.compare" {
        let src = ws.path("fixture-profile-src.formora");
        let rep_a = ws.path("fixture-profile-a.json");
        let rep_b = ws.path("fixture-profile-b.json");
        if !rep_a.exists() || !rep_b.exists() {
            let init = ws.run_str(&["project", "init", "--project", src.to_str().unwrap()]);
            assert!(init.status.success());
            let run = ws.run_str(&[
                "profile",
                "run",
                "--project",
                src.to_str().unwrap(),
                "--ticks",
                "0",
                "--frames",
                "0",
                "--output",
                rep_a.to_str().unwrap(),
                "--overwrite",
                "true",
            ]);
            assert!(
                run.status.success(),
                "fixture profile.run failed: {}",
                String::from_utf8_lossy(&run.stdout)
            );
            std::fs::copy(&rep_a, &rep_b).unwrap();
        }
        obj.insert("left".into(), json!(rep_a.to_str().unwrap()));
        obj.insert("right".into(), json!(rep_b.to_str().unwrap()));
    }
    if op == "bench.compare" {
        let rep_a = ws.path("fixture-bench-old.json");
        let rep_b = ws.path("fixture-bench-new.json");
        if !rep_a.exists() || !rep_b.exists() {
            let run = ws.run_str(&[
                "bench",
                "run",
                "--suite",
                "quick",
                "--samples",
                "1",
                "--output",
                rep_a.to_str().unwrap(),
                "--overwrite",
                "true",
            ]);
            assert!(
                run.status.success(),
                "fixture bench.run failed: {}",
                String::from_utf8_lossy(&run.stdout)
            );
            std::fs::copy(&rep_a, &rep_b).unwrap();
        }
        obj.insert("left".into(), json!(rep_a.to_str().unwrap()));
        obj.insert("right".into(), json!(rep_b.to_str().unwrap()));
    }
    if let Some(Value::String(rel)) = obj.get("output") {
        let unique = ws.path(&format!("{tag}-{rel}"));
        obj.insert("output".into(), json!(unique.to_str().unwrap()));
    }
    out
}

fn encode_flag_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(items)
            if !items.is_empty()
                && items.iter().all(|i| i.is_string() || i.is_number())
                && !items.iter().any(|i| i.to_string().contains(',')) =>
        {
            items
                .iter()
                .map(|i| match i {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect::<Vec<_>>()
                .join(",")
        }
        other => other.to_string(),
    }
}

fn can_pass_as_flags(obj: &Map<String, Value>) -> bool {
    obj.values().all(|v| {
        if v.is_null() {
            return false;
        }
        let encoded = encode_flag_value(v);
        !encoded.starts_with("--")
    })
}

fn normalize_output_paths(v: &mut Value, tag_a: &str, tag_b: &str) {
    match v {
        Value::String(s) => {
            *s = s.replace(tag_a, "TAG").replace(tag_b, "TAG");
        }
        Value::Array(items) => {
            for item in items {
                normalize_output_paths(item, tag_a, tag_b);
            }
        }
        Value::Object(map) => {
            for val in map.values_mut() {
                normalize_output_paths(val, tag_a, tag_b);
            }
        }
        _ => {}
    }
}

#[test]
fn matrix_every_registered_operation_describe_help_ops_run_and_cli_flags() {
    let ws = Workspace::new();
    let list_out = ws.run_str(&["ops", "list"]);
    assert_eq!(list_out.status.code(), Some(0));
    let list = json_out(&list_out);
    assert_eq!(list["ok"], true);
    let operations = list["result"]["operations"].as_array().unwrap();
    assert!(!operations.is_empty());

    let mut seen_domains = std::collections::BTreeSet::new();
    let mut ran_examples = 0usize;
    let mut compared_flag_pairs = 0usize;

    for (op_idx, entry) in operations.iter().enumerate() {
        let name = entry["name"].as_str().unwrap();
        let (domain, verb) = name.split_once('.').unwrap();
        let cli_domain = domain.replace('_', "-");
        let cli_verb = verb.replace('_', "-");

        // Domain --help (once per domain).
        if seen_domains.insert(cli_domain.clone()) {
            let dh = ws.run_str(&[&cli_domain, "--help"]);
            assert_eq!(
                dh.status.code(),
                Some(0),
                "help failed for domain {cli_domain}"
            );
            assert!(String::from_utf8_lossy(&dh.stdout).contains(&format!("formora {cli_domain}")));
        }

        // Verb --help.
        let vh = ws.run_str(&[&cli_domain, &cli_verb, "--help"]);
        assert_eq!(
            vh.status.code(),
            Some(0),
            "help failed for {cli_domain} {cli_verb}"
        );
        assert!(String::from_utf8_lossy(&vh.stdout).contains(name));

        // ops describe schema validity.
        let desc_out = ws.run_str(&["ops", "describe", name]);
        assert_eq!(
            desc_out.status.code(),
            Some(0),
            "ops describe failed for {name}"
        );
        let desc = json_out(&desc_out);
        assert_eq!(desc["ok"], true);
        let spec = &desc["result"];
        assert_eq!(spec["name"], name);
        assert_eq!(spec["input"]["type"], "object");
        assert!(spec["output"].is_object());
        let project_mode = spec["project"].as_str().unwrap();
        let examples = spec["examples"].as_array().unwrap();
        assert!(!examples.is_empty(), "{name} has no examples");

        for (ex_idx, example) in examples.iter().enumerate() {
            let after = example["after"].as_array().unwrap();
            let raw_input = &example["input"];

            let run_once = |mode: &str, use_flags: bool| -> (Output, Option<PathBuf>) {
                let tag = format!("op{op_idx}-ex{ex_idx}-{mode}");
                let project = match project_mode {
                    "none" => None,
                    "new" => Some(ws.path(&format!("{tag}.formora"))),
                    _ => {
                        let p = ws.init_project(&format!("{tag}.formora"));
                        for step in after {
                            let step_op = step["operation"].as_str().unwrap();
                            let step_in = rewrite_paths(step_op, &step["input"], &ws, &tag);
                            let out = ws.run_str(&[
                                "ops",
                                "run",
                                step_op,
                                "--project",
                                p.to_str().unwrap(),
                                "--input",
                                &step_in.to_string(),
                            ]);
                            assert!(
                                out.status.success(),
                                "setup {step_op} failed for {name}: {}",
                                String::from_utf8_lossy(&out.stdout)
                            );
                        }
                        if name == "merge.resolve" {
                            let out = ws.run_str(&[
                                "scene",
                                "create",
                                "--project",
                                p.to_str().unwrap(),
                                "--id",
                                "box",
                                "--kind",
                                "cube",
                            ]);
                            assert!(out.status.success());
                            let pj = p.join("project.json");
                            let mut doc: Value =
                                serde_json::from_slice(&fs::read(&pj).unwrap()).unwrap();
                            doc["conflicts"] = json!({
                                "/entities/box/transform/translation": {
                                    "path": "/entities/box/transform/translation",
                                    "kind": "modify_modify",
                                    "base": [0.0, 0.0, 0.0],
                                    "ours": [1.0, 0.0, 0.0],
                                    "theirs": [2.0, 0.0, 0.0]
                                }
                            });
                            fs::write(&pj, serde_json::to_vec_pretty(&doc).unwrap()).unwrap();
                        }
                        Some(p)
                    }
                };
                let input = rewrite_paths(name, raw_input, &ws, &tag);
                let mut args = if use_flags {
                    vec![cli_domain.clone(), cli_verb.clone()]
                } else {
                    vec!["ops".into(), "run".into(), name.into()]
                };
                if let Some(p) = &project {
                    args.push("--project".into());
                    args.push(p.to_str().unwrap().into());
                }
                if use_flags {
                    for (k, v) in input.as_object().unwrap() {
                        args.push(format!("--{}", k.replace('_', "-")));
                        args.push(encode_flag_value(v));
                    }
                } else {
                    args.push("--input".into());
                    args.push(input.to_string());
                }
                (ws.run(&args), project)
            };

            // Never open an OS window in automated tests (AGENTS.md Rule 6).
            // Exercise view.open headlessly via FORMORA_NO_DISPLAY=1, invalid state, and --dry-run.
            if name == "view.open" {
                let p_dir = ws.init_project(&format!("op{op_idx}-ex{ex_idx}-view.formora"));
                let p_str = p_dir.to_str().unwrap();

                let no_disp = Command::new(env!("CARGO_BIN_EXE_formora"))
                    .args(["view", "open", "--project", p_str])
                    .env("FORMORA_NO_DISPLAY", "1")
                    .output()
                    .unwrap();
                assert_eq!(no_disp.status.code(), Some(1));
                let no_disp_json = json_out(&no_disp);
                assert_eq!(no_disp_json["operation"], "view.open");
                assert_eq!(no_disp_json["error"]["code"], "view.no_display");

                let missing = ws.run_str(&[
                    "view",
                    "open",
                    "--project",
                    p_str,
                    "--state",
                    r#"{"selected":"missing_ent"}"#,
                ]);
                assert_eq!(missing.status.code(), Some(1));
                assert_eq!(json_out(&missing)["error"]["code"], "entity.not_found");

                let dry = ws.run_str(&["view", "open", "--project", p_str, "--dry-run"]);
                assert_eq!(dry.status.code(), Some(1));
                assert_eq!(json_out(&dry)["error"]["code"], "input.unsupported");

                ran_examples += 1;
                continue;
            }

            // Never open an OS window in automated tests (AGENTS.md Rule 6).
            // Exercise play.window's CLI discovery, alias, flag validation, and dry-run headlessly.
            if name == "play.window" {
                let p_dir = ws.init_project(&format!("op{op_idx}-ex{ex_idx}-play.formora"));
                let p_str = p_dir.to_str().unwrap();

                let alias_help = ws.run_str(&["play", "--help"]);
                assert_eq!(alias_help.status.code(), Some(0));
                let help_text = String::from_utf8_lossy(&alias_help.stdout);
                assert!(help_text.contains("--window"), "{help_text}");
                assert!(help_text.contains("--record"), "{help_text}");

                let missing = ws.run_str(&["play", "--project", p_str]);
                assert_eq!(missing.status.code(), Some(1));
                let missing_json = json_out(&missing);
                assert_eq!(missing_json["operation"], "play.window");
                assert_eq!(missing_json["error"]["code"], "input.invalid");

                let dry = ws.run_str(&["play", "--project", p_str, "--window", "--dry-run"]);
                assert_eq!(dry.status.code(), Some(1));
                let dry_json = json_out(&dry);
                assert_eq!(dry_json["operation"], "play.window");
                assert_eq!(dry_json["error"]["code"], "input.unsupported");

                ran_examples += 1;
                continue;
            }

            let (ops_out, ops_proj) = run_once("ops", false);
            if name == "serve.run" {
                assert_eq!(
                    ops_out.status.code(),
                    Some(0),
                    "serve.run should exit 0 on EOF"
                );
                ran_examples += 1;
                continue;
            }
            let ops_json = json_out(&ops_out);
            ran_examples += 1;

            // Handle render.glb when built without `preview` or without a GPU adapter,
            // and lone-peer net.serve/net.join examples which legitimately time out.
            let allowed_unavailable = (name == "render.glb"
                && ops_out.status.code() == Some(1)
                && matches!(
                    ops_json["error"]["code"].as_str(),
                    Some("render.unavailable" | "render.no_adapter")
                ))
                || (matches!(name, "net.serve" | "net.join")
                    && ops_out.status.code() == Some(1)
                    && ops_json["error"]["code"].as_str() == Some("net.timeout"));
            if !allowed_unavailable {
                assert_eq!(
                    ops_out.status.code(),
                    Some(0),
                    "ops run {name} ex {ex_idx} failed: {ops_json}"
                );
                assert_eq!(ops_json["ok"], true, "{name}: {ops_json}");
                assert_eq!(ops_json["operation"], name);
            } else {
                eprintln!(
                    "skipping {name} example {ex_idx}: {}",
                    ops_json["error"]["code"]
                );
            }

            if raw_input.as_object().is_some_and(can_pass_as_flags) {
                let (flag_out, flag_proj) = run_once("cli", true);
                let mut flag_json = json_out(&flag_out);
                let mut cmp_ops = ops_json.clone();
                assert_eq!(
                    flag_out.status.code(),
                    ops_out.status.code(),
                    "exit code mismatch for {name} ex {ex_idx}"
                );
                let tag_ops = format!("op{op_idx}-ex{ex_idx}-ops");
                let tag_cli = format!("op{op_idx}-ex{ex_idx}-cli");
                normalize_output_paths(&mut cmp_ops, &tag_ops, &tag_cli);
                normalize_output_paths(&mut flag_json, &tag_ops, &tag_cli);
                // Ignore temp path prefix inside model.import / material.import output fields.
                if name == "model.import" || name == "material.import" {
                    if let Some(m) = cmp_ops["result"].as_object_mut() {
                        m.remove("saved_location");
                    }
                    if let Some(m) = flag_json["result"].as_object_mut() {
                        m.remove("saved_location");
                    }
                }
                // Strip wall-clock timing fields for bench.run while strictly checking
                // hardware, suite, sample counts, memory_bytes, and result_sha256.
                if name == "bench.run" {
                    for env in [&mut cmp_ops, &mut flag_json] {
                        if let Some(res) = env["result"].as_object_mut() {
                            res.remove("total_elapsed_ms");
                            if let Some(items) =
                                res.get_mut("benchmarks").and_then(Value::as_array_mut)
                            {
                                for item in items {
                                    if let Some(obj) = item.as_object_mut() {
                                        for k in [
                                            "samples_ms",
                                            "median_ms",
                                            "iqr_ms",
                                            "mad_ms",
                                            "min_ms",
                                            "max_ms",
                                        ] {
                                            obj.remove(k);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                assert_eq!(
                    flag_json, cmp_ops,
                    "envelope mismatch between ops run and CLI flags for {name} ex {ex_idx}"
                );
                if let (Some(p1), Some(p2)) = (ops_proj, flag_proj) {
                    if p1.join("project.json").exists() && p2.join("project.json").exists() {
                        assert_eq!(
                            fs::read(p1.join("project.json")).unwrap(),
                            fs::read(p2.join("project.json")).unwrap(),
                            "project.json mismatch for {name} ex {ex_idx}"
                        );
                    }
                }
                compared_flag_pairs += 1;
            }
        }
    }

    assert!(ran_examples >= operations.len());
    assert!(compared_flag_pairs >= 1);
}

#[test]
fn matrix_dry_run_expect_revision_batch_and_history_across_processes() {
    let ws = Workspace::new();
    let project = ws.init_project("room.formora");
    let p = project.to_str().unwrap();

    // --dry-run on edit leaves project.json byte-identical.
    let before = fs::read(project.join("project.json")).unwrap();
    let dry = ws.run_str(&[
        "scene",
        "create",
        "--project",
        p,
        "--id",
        "ghost",
        "--kind",
        "cube",
        "--dry-run",
    ]);
    assert_eq!(dry.status.code(), Some(0));
    let dry_json = json_out(&dry);
    assert_eq!(dry_json["ok"], true);
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["revision"], 0);
    assert_eq!(dry_json["changes"]["entities"]["added"], json!(["ghost"]));
    assert_eq!(fs::read(project.join("project.json")).unwrap(), before);

    // --dry-run on external op fails with input.unsupported (exit 1).
    let ext_dry = ws.run_str(&[
        "render",
        "image",
        "--project",
        p,
        "--output",
        ws.path("nope.png").to_str().unwrap(),
        "--dry-run",
    ]);
    assert_eq!(ext_dry.status.code(), Some(1));
    assert_eq!(json_out(&ext_dry)["error"]["code"], "input.unsupported");

    // Batch with $ref succeeds and advances revision by 1.
    let batch = json!({
        "operations": [
            {"operation":"scene.create","input":{"id":"floor","kind":"cube","size":[4,3,0.1],"translation":[0,0,-0.05]}},
            {"operation":"scene.create","input":{"id":"wall","kind":"cube","size":[4,0.1,2.7],"translation":[0,1.45,1.35]}},
            {"operation":"annotation.add","input":{"text":"check floor","entity":{"$ref":"/results/0/id"}}}
        ]
    });
    let batch_out = ws.run_str(&["batch", "--project", p, "--input", &batch.to_string()]);
    assert_eq!(batch_out.status.code(), Some(0));
    let batch_json = json_out(&batch_out);
    assert_eq!(batch_json["revision"], 1);
    assert_eq!(batch_json["result"]["results"].as_array().unwrap().len(), 3);

    // Mid-batch failure rolls back completely.
    let rev1_bytes = fs::read(project.join("project.json")).unwrap();
    let bad_batch = json!({
        "operations": [
            {"operation":"scene.create","input":{"id":"temp","kind":"cube"}},
            {"operation":"scene.delete","input":{"id":"does_not_exist"}}
        ]
    });
    let bad_out = ws.run_str(&["batch", "--project", p, "--input", &bad_batch.to_string()]);
    assert_eq!(bad_out.status.code(), Some(1));
    assert_eq!(json_out(&bad_out)["ok"], false);
    assert_eq!(fs::read(project.join("project.json")).unwrap(), rev1_bytes);

    // --expect-revision match succeeds, mismatch fails with revision.conflict (exit 1).
    let ok_rev = ws.run_str(&[
        "scene",
        "set-transform",
        "--project",
        p,
        "--id",
        "wall",
        "--translation",
        "0,2.0,1.35",
        "--expect-revision",
        "1",
    ]);
    assert_eq!(ok_rev.status.code(), Some(0));
    assert_eq!(json_out(&ok_rev)["revision"], 2);

    let rev2_bytes = fs::read(project.join("project.json")).unwrap();
    let conflict = ws.run_str(&[
        "scene",
        "set-transform",
        "--project",
        p,
        "--id",
        "wall",
        "--translation",
        "0,3.0,1.35",
        "--expect-revision",
        "1",
    ]);
    assert_eq!(conflict.status.code(), Some(1));
    assert_eq!(json_out(&conflict)["error"]["code"], "revision.conflict");
    assert_eq!(fs::read(project.join("project.json")).unwrap(), rev2_bytes);

    // History undo, redo, list across separate OS processes (including aliases).
    let hist = ws.run_str(&["history", "list", "--project", p]);
    assert_eq!(hist.status.code(), Some(0));
    let hist_json = json_out(&hist);
    assert!(hist_json["result"]["undo_steps"].as_u64().unwrap() >= 2);
    assert!(hist_json["result"]["steps"].as_array().unwrap().len() >= 2);

    let undo = ws.run_str(&["undo", "--project", p]);
    assert_eq!(undo.status.code(), Some(0));
    assert_eq!(json_out(&undo)["revision"], 3);

    let redo = ws.run_str(&["redo", "--project", p]);
    assert_eq!(redo.status.code(), Some(0));
    assert_eq!(json_out(&redo)["revision"], 4);
}

#[test]
fn matrix_exit_codes_legacy_commands_and_untrusted_inputs() {
    let ws = Workspace::new();

    // Exit code 64 (cli.usage).
    for args in [
        vec!["--no-such-flag"],
        vec!["ops", "run"],
        vec!["scene", "create"],
        vec![
            "scene",
            "create",
            "--project",
            "p",
            "--expect-revision",
            "nope",
        ],
        vec!["ops", "list", "--expect-revision", "1"],
    ] {
        let out = ws.run_str(&args);
        assert_eq!(out.status.code(), Some(64), "expected 64 for {args:?}");
        assert_eq!(json_out(&out)["error"]["code"], "cli.usage");
    }

    // Exit code 1 (operation error).
    let missing = ws.run_str(&["ops", "run", "no.such_op"]);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(json_out(&missing)["error"]["code"], "op.not_found");

    // Exit code 2 (check ran and found problems: ok=true, result.passed=false).
    let broken = ws.init_project("broken.formora");
    let pf = broken.join("project.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&pf).unwrap()).unwrap();
    doc["active_camera"] = json!("missing");
    fs::write(&pf, serde_json::to_vec(&doc).unwrap()).unwrap();
    let diag = ws.run_str(&["scene", "diagnose", "--project", broken.to_str().unwrap()]);
    assert_eq!(diag.status.code(), Some(2));
    let diag_json = json_out(&diag);
    assert_eq!(diag_json["ok"], true);
    assert_eq!(diag_json["result"]["passed"], false);

    // Duplicate JSON keys rejected cleanly (exit 1).
    let dup = ws.run_str(&[
        "ops",
        "run",
        "ops.list",
        "--input",
        r#"{"domain":"scene","domain":"mesh"}"#,
    ]);
    assert_eq!(dup.status.code(), Some(1));
    assert_eq!(json_out(&dup)["error"]["code"], "input.invalid");

    // Oversized input (> 16 MiB) rejected cleanly (exit 1, limit.exceeded).
    let mut big = Vec::with_capacity(16 * 1024 * 1024 + 32);
    big.extend_from_slice(br#"{"domain":""#);
    big.resize(big.len() + 16 * 1024 * 1024, b'a');
    big.extend_from_slice(br#""}"#);
    let over = ws.run_stdin(&["ops", "run", "ops.list", "--input", "-"], &big);
    assert_eq!(over.status.code(), Some(1));
    assert_eq!(json_out(&over)["error"]["code"], "limit.exceeded");

    // Legacy top-level commands.
    let legacy_scene = ws.path("legacy.scene.json");
    assert!(
        ws.run_str(&[
            "scene",
            "init",
            "--scene",
            legacy_scene.to_str().unwrap(),
            "--demo-room"
        ])
        .status
        .success()
    );
    assert!(
        ws.run_str(&[
            "scene",
            "inspect",
            "--scene",
            legacy_scene.to_str().unwrap()
        ])
        .status
        .success()
    );
    let apply_out = ws.run_stdin(
        &[
            "scene",
            "apply",
            "--scene",
            legacy_scene.to_str().unwrap(),
            "--request",
            "-",
        ],
        br#"{"expected_revision":1,"commands":[{"operation":"advance","seconds":0.5}]}"#,
    );
    assert!(apply_out.status.success());
    let serve_out = ws.run_stdin(
        &["scene", "serve", "--scene", legacy_scene.to_str().unwrap()],
        br#"{"id":1,"name":"scene_inspect","arguments":{}}
"#,
    );
    assert!(serve_out.status.success());
    assert!(ws.run_str(&["scene", "schema"]).status.success());

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = repo_root.to_str().unwrap();
    let baseline = ws.run_str(&["baseline", "check", "--root", root]);
    assert!(matches!(baseline.status.code(), Some(0 | 2)));
    let parity = ws.run_str(&["parity", "check", "--root", root]);
    assert_eq!(parity.status.code(), Some(0));
    let plist = ws.run_str(&["parity", "list", "--root", root, "--version", "0.1"]);
    assert_eq!(plist.status.code(), Some(0));
    assert!(ws.run_str(&["render-glb", "--help"]).status.code() == Some(64));
    assert_eq!(ws.run_str(&["model", "schema"]).status.code(), Some(0));
    assert_eq!(ws.run_str(&["material", "schema"]).status.code(), Some(0));
}

#[test]
fn matrix_mcp_pipe_matches_cli_project_and_cpu_render() {
    let ws = Workspace::new();
    let cli_proj = ws.init_project("cli.formora");
    let mcp_proj = ws.init_project("mcp.formora");
    let batch = json!({
        "operations": [
            {"operation":"scene.create","input":{"id":"floor","kind":"cube","size":[4,3,0.1],"translation":[0,0,-0.05]}},
            {"operation":"scene.create","input":{"id":"box","kind":"cube","size":[1,1,1],"translation":[0,0,0.5]}}
        ]
    });
    assert!(
        ws.run_str(&[
            "batch",
            "--project",
            cli_proj.to_str().unwrap(),
            "--input",
            &batch.to_string(),
        ])
        .status
        .success()
    );
    let cli_png = ws.path("cli_sheet.png");
    assert!(
        ws.run_str(&[
            "render",
            "contact-sheet",
            "--project",
            cli_proj.to_str().unwrap(),
            "--views",
            "front,right,top,iso",
            "--cell-size",
            "128",
            "--engine",
            "cpu",
            "--output",
            cli_png.to_str().unwrap(),
        ])
        .status
        .success()
    );

    let mcp_input = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"matrix","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_batch","arguments":batch}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"render","arguments":{"views":["front","right","top","iso"],"cell_size":128,"engine":"cpu"}}}),
    ]
    .iter()
    .map(|v| v.to_string() + "\n")
    .collect::<String>();

    let mcp_out = ws.run_stdin(
        &["mcp", "--project", mcp_proj.to_str().unwrap()],
        mcp_input.as_bytes(),
    );
    assert!(mcp_out.status.success());
    assert_eq!(
        fs::read(mcp_proj.join("project.json")).unwrap(),
        fs::read(cli_proj.join("project.json")).unwrap()
    );
    let replies: Vec<Value> = String::from_utf8(mcp_out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(replies[2]["result"]["isError"], false);
    assert_eq!(
        replies[2]["result"]["structuredContent"]["result"]["png_bytes"],
        fs::read(&cli_png).unwrap().len()
    );
}

#[test]
fn matrix_shapekey_cli_lifecycle() {
    let ws = Workspace::new();
    let project = ws.init_project("shapekey.formora");
    let mesh = json!({
        "mesh": "body",
        "asset": {
            "vertices": {
                "v0": [0.0, 0.0, 0.0],
                "v1": [1.0, 0.0, 0.0],
                "v2": [0.0, 1.0, 0.0]
            },
            "triangles": {
                "t0": {
                    "vertices": ["v0", "v1", "v2"],
                    "uv_layers": {},
                    "corner_normals": null,
                    "material_slot": null
                }
            },
            "material_slots": []
        }
    });
    let out = ws.run_str(&[
        "ops",
        "run",
        "mesh.set_asset",
        "--project",
        project.to_str().unwrap(),
        "--input",
        &mesh.to_string(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    let out = ws.run_str(&[
        "ops",
        "run",
        "shapekey.create",
        "--project",
        project.to_str().unwrap(),
        "--input",
        r#"{"mesh":"body","key":"smile","offsets":[{"vertex":2,"delta":[0,0,0.01]}]}"#,
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    let out = ws.run_str(&[
        "shapekey",
        "set",
        "--project",
        project.to_str().unwrap(),
        "--mesh",
        "body",
        "--key",
        "smile",
        "--value",
        "0.5",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    let out = ws.run_str(&[
        "shapekey",
        "query",
        "--project",
        project.to_str().unwrap(),
        "--mesh",
        "body",
        "--vertex",
        "2",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let q = json_out(&out);
    let z = q["result"]["vertices"][0]["position"][2].as_f64().unwrap();
    assert!((z - 0.005).abs() <= 1e-9, "expected z=0.005, got {z}");

    let out = ws.run_str(&[
        "shapekey",
        "remove",
        "--project",
        project.to_str().unwrap(),
        "--mesh",
        "body",
        "--key",
        "smile",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn matrix_uv_cli_lifecycle() {
    let ws = Workspace::new();
    let project = ws.init_project("uv-e2e.formora");
    let p = project.to_str().unwrap();

    // Create a unit cube and run mark-seam -> unwrap -> pack -> check (exit 0).
    let out = ws.run_str(&[
        "ops",
        "run",
        "mesh.primitive_cube",
        "--project",
        p,
        "--input",
        r#"{"mesh":"cube","size":[1.0,1.0,1.0]}"#,
    ]);
    assert_eq!(out.status.code(), Some(0));

    let out = ws.run_str(&[
        "uv",
        "mark-seam",
        "--project",
        p,
        "--mesh",
        "cube",
        "--select",
        "hard_edges",
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(json_out(&out)["result"]["total_seams"], 12);

    let out = ws.run_str(&[
        "uv",
        "unwrap",
        "--project",
        p,
        "--mesh",
        "cube",
        "--method",
        "lscm",
        "--layer",
        "uv",
    ]);
    assert_eq!(out.status.code(), Some(0));

    let out = ws.run_str(&[
        "uv",
        "pack",
        "--project",
        p,
        "--mesh",
        "cube",
        "--margin",
        "0.01",
        "--rotate",
    ]);
    assert_eq!(out.status.code(), Some(0));

    let out = ws.run_str(&["uv", "check", "--project", p, "--mesh", "cube"]);
    assert_eq!(out.status.code(), Some(0));
    let check = json_out(&out);
    assert_eq!(check["ok"], true);
    assert_eq!(check["result"]["passed"], true);
    assert_eq!(check["result"]["overlap_pairs"], 0);

    // Overlapping fixture triggers CLI exit code 2 (ok: true, result.passed: false).
    let out = ws.run_str(&[
        "ops",
        "run",
        "mesh.create",
        "--project",
        p,
        "--input",
        r#"{"mesh":"ov","positions":[[0,0,0],[1,0,0],[0,1,0],[2,0,0],[3,0,0],[2,1,0]],"faces":[[0,1,2],[3,4,5]]}"#,
    ]);
    assert_eq!(out.status.code(), Some(0));
    let out = ws.run_str(&[
        "ops",
        "run",
        "mesh.attribute_set",
        "--project",
        p,
        "--input",
        r#"{"mesh":"ov","name":"uv","domain":"corner","type":"vec2","values":{"c0":[0.1,0.1],"c1":[0.6,0.1],"c2":[0.1,0.6],"c3":[0.2,0.2],"c4":[0.7,0.2],"c5":[0.2,0.7]}}"#,
    ]);
    assert_eq!(out.status.code(), Some(0));
    let out = ws.run_str(&["uv", "check", "--project", p, "--mesh", "ov"]);
    assert_eq!(out.status.code(), Some(2));
    let ov = json_out(&out);
    assert_eq!(ov["ok"], true);
    assert_eq!(ov["result"]["passed"], false);
    assert_eq!(ov["result"]["overlap_pairs"], 1);
}

#[test]
fn matrix_paint_cli_lifecycle() {
    let ws = Workspace::new();
    let project = ws.init_project("paint-e2e.formora");
    let p = project.to_str().unwrap();

    // Create unit plane and UV map.
    let out = ws.run_str(&[
        "ops",
        "run",
        "mesh.primitive_plane",
        "--project",
        p,
        "--input",
        r#"{"mesh":"seat","size":[1.0,1.0]}"#,
    ]);
    assert_eq!(out.status.code(), Some(0));
    let out = ws.run_str(&[
        "uv",
        "project",
        "--project",
        p,
        "--mesh",
        "seat",
        "--method",
        "planar",
        "--axis",
        "z",
    ]);
    assert_eq!(out.status.code(), Some(0));

    // 1. paint vertex-color
    let out = ws.run_str(&[
        "paint",
        "vertex-color",
        "--project",
        p,
        "--mesh",
        "seat",
        "--layer",
        "color",
        "--color",
        "0.4,0.2,0.1,1",
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(json_out(&out)["result"]["corners_modified"], 4);

    // 2. paint weight (using --input JSON file + CLI flag overrides)
    let weights_file = ws.path("weights.json");
    fs::write(&weights_file, r#"{"weights":{"v0":0.8,"v1":0.4}}"#).unwrap();
    let out = ws.run_str(&[
        "paint",
        "weight",
        "--project",
        p,
        "--mesh",
        "seat",
        "--group",
        "bend",
        "--input",
        weights_file.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(json_out(&out)["result"]["layer"], "weight:bend");

    // 3. paint weight-normalize
    let out = ws.run_str(&[
        "paint",
        "weight-normalize",
        "--project",
        p,
        "--mesh",
        "seat",
        "--max-influences",
        "4",
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(json_out(&out)["result"]["vertices_normalized"], 2);

    // 4. paint image-create
    let out = ws.run_str(&[
        "paint",
        "image-create",
        "--project",
        p,
        "--image",
        "wood",
        "--width",
        "64",
        "--height",
        "64",
        "--color",
        "1,1,1,1",
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(json_out(&out)["result"]["width"], 64);

    // Limit check without allocating.
    let out = ws.run_str(&[
        "paint",
        "image-create",
        "--project",
        p,
        "--image",
        "too_big",
        "--width",
        "100000",
        "--height",
        "16",
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(json_out(&out)["error"]["code"], "paint.limit_exceeded");

    // 5. paint texture (using --input strokes JSON file + CLI flag overrides)
    let strokes_file = ws.path("strokes.json");
    fs::write(&strokes_file, r#"{"color":[1.0,0.0,0.0,1.0]}"#).unwrap();
    let out = ws.run_str(&[
        "paint",
        "texture",
        "--project",
        p,
        "--mesh",
        "seat",
        "--image",
        "wood",
        "--layer",
        "uv",
        "--input",
        strokes_file.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(json_out(&out)["result"]["pixels_modified"], 4096);

    // 6. paint image-export
    let exported = ws.path("wood.png");
    let out = ws.run_str(&[
        "paint",
        "image-export",
        "--project",
        p,
        "--image",
        "wood",
        "--output",
        exported.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(0));
    assert!(exported.exists());

    // Undo and redo texture paint.
    let out = ws.run_str(&["undo", "--project", p]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(json_out(&out)["result"]["operations"][0], "paint.texture");

    let out = ws.run_str(&["redo", "--project", p]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(json_out(&out)["result"]["operations"][0], "paint.texture");
}

#[test]
fn matrix_rig_cli_lifecycle() {
    let ws = Workspace::new();
    let project = ws.init_project("rig.formora");
    let p = project.to_str().unwrap();

    // 1. rig template --kind biped
    let out = ws.run_str(&[
        "rig",
        "template",
        "--project",
        p,
        "--kind",
        "biped",
        "--rig",
        "hero",
        "--mesh",
        "body",
        "--height",
        "1.8",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // 2. rig bind
    let out = ws.run_str(&[
        "rig",
        "bind",
        "--project",
        p,
        "--rig",
        "hero",
        "--mesh",
        "body",
        "--method",
        "dual_quaternion",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // 3. rig weights-auto
    let out = ws.run_str(&[
        "rig",
        "weights-auto",
        "--project",
        p,
        "--mesh",
        "body",
        "--max-influences",
        "4",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // 4. rig weights-edit mirror
    let out = ws.run_str(&[
        "rig",
        "weights-edit",
        "--project",
        p,
        "--mesh",
        "body",
        "--mode",
        "mirror",
        "--from",
        ".L",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // 5. rig pose-set via ops run
    let out = ws.run_str(&[
        "ops",
        "run",
        "rig.pose_set",
        "--project",
        p,
        "--input",
        r#"{"rig":"hero","bones":{"shin.L":{"rotation_euler_degrees":[30,0,0]}}}"#,
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // 6. rig query bounds
    let out = ws.run_str(&[
        "rig",
        "query",
        "--project",
        p,
        "--rig",
        "hero",
        "--mesh",
        "body",
        "--select",
        "bounds",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(json_out(&out)["result"]["bounds"].is_array());

    // 7. rig validate exits 0 with 0 unbound vertices
    let out = ws.run_str(&[
        "rig",
        "validate",
        "--project",
        p,
        "--rig",
        "hero",
        "--mesh",
        "body",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(json_out(&out)["result"]["passed"], true);
    assert_eq!(json_out(&out)["result"]["unbound_vertices"], 0);

    // 8. rig bone-remove reparents children cleanly
    let out = ws.run_str(&[
        "rig",
        "bone-remove",
        "--project",
        p,
        "--rig",
        "hero",
        "--bone",
        "neck",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // Undo and redo bone removal.
    let out = ws.run_str(&["undo", "--project", p]);
    assert_eq!(out.status.code(), Some(0));
    let out = ws.run_str(&["redo", "--project", p]);
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn matrix_character_ragdoll_cli_lifecycle() {
    let ws = Workspace::new();
    let project = ws.init_project("char_ragdoll.formora");
    let p = project.to_str().unwrap();

    // Floor collider
    let out = ws.run_str(&[
        "scene",
        "create",
        "--project",
        p,
        "--id",
        "floor",
        "--kind",
        "cube",
        "--translation",
        "0,0,-0.5",
        "--size",
        "40,40,1",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = ws.run_str(&[
        "physics",
        "body-set",
        "--project",
        p,
        "--entity",
        "floor",
        "--kind",
        "static",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = ws.run_str(&[
        "ops",
        "run",
        "physics.collider_set",
        "--project",
        p,
        "--input",
        r#"{"entity":"floor","shape":{"type":"box","half_extents":[20,20,0.5]}}"#,
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // Character lifecycle
    let out = ws.run_str(&[
        "scene",
        "create",
        "--project",
        p,
        "--id",
        "hero",
        "--kind",
        "empty",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = ws.run_str(&[
        "ops",
        "run",
        "character.set",
        "--project",
        p,
        "--input",
        r#"{"entity":"hero","radius":0.35,"height":1.8,"max_slope_degrees":45,"step_height":0.35}"#,
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = ws.run_str(&[
        "ops",
        "run",
        "character.simulate",
        "--project",
        p,
        "--input",
        r#"{"entity":"hero","frames":30,"inputs":[{"frame":0,"move":[1,0],"speed":4}]}"#,
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let sim = json_out(&out);
    assert_eq!(sim["result"]["frames"].as_array().unwrap().len(), 30);

    // Invalid capsule rejected
    let out = ws.run_str(&[
        "ops",
        "run",
        "character.set",
        "--project",
        p,
        "--input",
        r#"{"entity":"hero","radius":0.35,"height":0.5}"#,
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(json_out(&out)["error"]["code"], "character.invalid_capsule");

    // Ragdoll lifecycle
    let out = ws.run_str(&["rig", "create", "--project", p, "--rig", "hero_rig"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = ws.run_str(&[
        "ops",
        "run",
        "rig.bone_set",
        "--project",
        p,
        "--input",
        r#"{"rig":"hero_rig","bone":"hips","head":[0,0,1.0],"tail":[0,0,1.2]}"#,
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = ws.run_str(&[
        "ops",
        "run",
        "rig.bone_set",
        "--project",
        p,
        "--input",
        r#"{"rig":"hero_rig","bone":"chest","parent":"hips","head":[0,0,1.2],"tail":[0,0,1.6]}"#,
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = ws.run_str(&[
        "ragdoll",
        "create",
        "--project",
        p,
        "--rig",
        "hero_rig",
        "--total-mass",
        "70",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = ws.run_str(&[
        "ops",
        "run",
        "ragdoll.configure",
        "--project",
        p,
        "--input",
        r#"{"ragdoll":"hero_rig","bone":"chest","swing_degrees":30,"twist_degrees":20}"#,
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = ws.run_str(&[
        "ops",
        "run",
        "ragdoll.simulate",
        "--project",
        p,
        "--input",
        r#"{"ragdoll":"hero_rig","frames":60,"impulses":[{"bone":"chest","impulse":[10,0,0]}]}"#,
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(
        json_out(&out)["result"]["frames"].as_array().unwrap().len(),
        60
    );

    // Undo and redo ragdoll configure.
    let out = ws.run_str(&["undo", "--project", p]);
    assert_eq!(out.status.code(), Some(0));
    let out = ws.run_str(&["redo", "--project", p]);
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn matrix_constraint_cli_lifecycle() {
    let ws = Workspace::new();
    let project = ws.init_project("constraints.formora");
    let p = project.to_str().unwrap();

    // 1. Create a 2-bone rig + target + pole.
    for args in [
        &["rig", "create", "--project", p, "--rig", "hero"][..],
        &[
            "ops",
            "run",
            "rig.bone_set",
            "--project",
            p,
            "--input",
            r#"{"rig":"hero","bone":"thigh.L","head":[0,0,0],"tail":[0,0,1]}"#,
        ],
        &[
            "ops",
            "run",
            "rig.bone_set",
            "--project",
            p,
            "--input",
            r#"{"rig":"hero","bone":"shin.L","parent":"thigh.L","head":[0,0,1],"tail":[0,0,2]}"#,
        ],
        &[
            "ops",
            "run",
            "scene.create",
            "--project",
            p,
            "--input",
            r#"{"id":"foot_target","kind":"empty","translation":[0,0,1.4]}"#,
        ],
        &[
            "ops",
            "run",
            "scene.create",
            "--project",
            p,
            "--input",
            r#"{"id":"knee_pole","kind":"empty","translation":[0,1,1]}"#,
        ],
    ] {
        let out = ws.run_str(args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    // 2. constraint add
    let out = ws.run_str(&[
        "ops",
        "run",
        "constraint.add",
        "--project",
        p,
        "--input",
        r#"{"id":"ik_leg_l","rig":"hero","bone":"shin.L","type":"ik","chain_length":2,"target":"foot_target","pole":"knee_pole","influence":1.0}"#,
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // 3. constraint set
    let out = ws.run_str(&[
        "constraint",
        "set",
        "--project",
        p,
        "--constraint",
        "ik_leg_l",
        "--influence",
        "0.5",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // 4. constraint query
    let out = ws.run_str(&["constraint", "query", "--project", p, "--rig", "hero"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(json_out(&out)["result"]["constraints"][0]["id"], "ik_leg_l");

    // 5. rig match-pose --to fk
    let out = ws.run_str(&[
        "rig",
        "match-pose",
        "--project",
        p,
        "--rig",
        "hero",
        "--constraint",
        "ik_leg_l",
        "--to",
        "fk",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    // 6. constraint remove + undo/redo
    let out = ws.run_str(&[
        "constraint",
        "remove",
        "--project",
        p,
        "--constraint",
        "ik_leg_l",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = ws.run_str(&["undo", "--project", p]);
    assert_eq!(out.status.code(), Some(0));
    let out = ws.run_str(&["redo", "--project", p]);
    assert_eq!(out.status.code(), Some(0));
}
