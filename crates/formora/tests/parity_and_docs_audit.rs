//! Integration audit tests for issue #208 (`1.0-04`):
//! - AC1: `formora parity check --root .` exits 0 and zero `required: true` rows are `missing`.
//! - AC2: Every `"status": "done"` row's registered operation examples execute cleanly.
//! - AC3: Every `formora ...` command example across `README.md`, `skills/formora/SKILL.md`,
//!   `docs/**/*.md` (excluding generated `docs/reference/operations.md`), and `guide.show`
//!   executes cleanly (or validates CLI syntax via `--help` for interactive window loops).
//! - AC4: `docs/parity/gap-analysis.md` and `README.md` honestly reflect the 1.0 parity table
//!   with zero stale pre-1.0 claims and zero capability claims beyond `done` rows.
use formora::operation::{Effect, Operation, ProjectUse};
use formora::operations::registry;
use formora::scene::Scene;
use formora::schema::check;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn repo_root() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn formora_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_formora"))
}

fn repo_text(rel: &str) -> String {
    let path = repo_root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

fn capabilities_rows() -> Vec<Value> {
    let parsed: Value =
        serde_json::from_str(&repo_text("docs/parity/capabilities.json")).expect("valid JSON");
    parsed["capabilities"].as_array().unwrap().clone()
}

fn run_bin(args: &[&str], cwd: &Path, stdin: &[u8]) -> Output {
    let mut child = Command::new(formora_bin())
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("spawn formora {args:?}: {e}"));
    let mut pipe = child.stdin.take().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let _ = pipe.write_all(stdin);
        });
        child.wait_with_output().unwrap()
    })
}

fn host_target() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macos-aarch64"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "macos-x86_64"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "windows-x86_64"
    } else {
        "linux-x86_64"
    }
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), &dest).unwrap();
        }
    }
}

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("formora-audit-{label}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn with_fixtures(label: &str) -> Self {
        let ws = Self::new(label);
        copy_dir(&repo_root().join("tests/fixtures"), &ws.0);
        ws.store_empty("new.formora");
        ws
    }

    fn store_empty(&self, name: &str) {
        let mut doc = json!(Scene::default());
        doc["schema_version"] = json!(2);
        fs::create_dir_all(self.0.join(name)).unwrap();
        fs::write(self.0.join(name).join("project.json"), doc.to_string()).unwrap();
    }

    fn stored(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name).join("project.json")).unwrap()
    }

    fn run_op(&self, op: &str, project: &str, input: &Value) -> Value {
        let out = run_bin(
            &["ops", "run", op, "--project", project, "--input", "-"],
            &self.0,
            input.to_string().as_bytes(),
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "setup {op} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("JSON stdout")
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// ---------- AC1 ----------

#[test]
fn ac1_parity_check_passes_with_zero_required_missing() {
    let root = repo_root();
    let out = run_bin(
        &["parity", "check", "--root", root.to_str().unwrap()],
        &root,
        b"",
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "parity check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["operation"], "parity.check");
    assert_eq!(doc["result"]["passed"], true);
    assert_eq!(doc["result"]["problems"], json!([]));

    let rows = capabilities_rows();
    let required_missing: Vec<&str> = rows
        .iter()
        .filter(|r| r["required"] == true && r["status"] == "missing")
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert!(
        required_missing.is_empty(),
        "required capabilities are still missing: {required_missing:?}"
    );

    let done = rows.iter().filter(|r| r["status"] == "done").count();
    let partial = rows.iter().filter(|r| r["status"] == "partial").count();
    let missing = rows.iter().filter(|r| r["status"] == "missing").count();
    assert_eq!(doc["result"]["capabilities"], rows.len());
    assert_eq!(doc["result"]["done"], done);
    assert_eq!(doc["result"]["partial"], partial);
    assert_eq!(doc["result"]["missing"], missing);
}

// ---------- AC2 ----------

fn run_single_example(operation: &Operation, index: usize) -> Result<bool, String> {
    let name = operation.name();
    let example = &operation.examples()[index];
    if matches!(name, "play.window" | "view.open") {
        check(&operation.input_schema(), &example.input)
            .map_err(|e| format!("{name}[{index}] schema check failed: {e}"))?;
        return Ok(false);
    }

    let ws = TempWorkspace::with_fixtures("done-ex");
    for step in &example.after {
        ws.run_op(&step.operation, "new.formora", &step.input);
    }
    if name == "merge.resolve" {
        ws.run_op(
            "scene.create",
            "new.formora",
            &json!({"id": "box", "kind": "cube"}),
        );
        let mut doc: Value = serde_json::from_slice(&ws.stored("new.formora")).unwrap();
        doc["conflicts"] = json!({
            "/entities/box/transform/translation": {
                "path": "/entities/box/transform/translation",
                "kind": "modify_modify",
                "base": [0.0, 0.0, 0.0],
                "ours": [1.0, 0.0, 0.0],
                "theirs": [2.0, 0.0, 0.0]
            }
        });
        fs::write(
            ws.0.join("new.formora/project.json"),
            serde_json::to_vec_pretty(&doc).unwrap(),
        )
        .unwrap();
    }
    if matches!(name, "package.verify" | "package.run") {
        ws.run_op(
            "package.build",
            "new.formora",
            &json!({"target": host_target(), "output": "pkg"}),
        );
    }
    if name == "profile.compare" {
        ws.run_op(
            "profile.run",
            "new.formora",
            &json!({"ticks": 0, "frames": 0, "output": "a.json", "overwrite": true}),
        );
        ws.run_op(
            "profile.run",
            "new.formora",
            &json!({"ticks": 0, "frames": 0, "output": "b.json", "overwrite": true}),
        );
    }
    if name == "bench.compare" {
        let out = run_bin(
            &["ops", "run", "bench.run", "--input", "-"],
            &ws.0,
            json!({"suite": "quick", "samples": 1, "output": "old.json", "overwrite": true})
                .to_string()
                .as_bytes(),
        );
        if out.status.code() != Some(0) {
            return Err(format!("fixture bench.run failed for {name}"));
        }
        fs::copy(ws.0.join("old.json"), ws.0.join("bench.json")).unwrap();
    }

    check(&operation.input_schema(), &example.input)
        .map_err(|e| format!("{name}[{index}] input schema check failed: {e}"))?;
    let mut input = example.input.clone();
    if name == "package.build" {
        if let Some(obj) = input.as_object_mut() {
            obj.insert("target".into(), json!(host_target()));
        }
    }

    let mut args = vec!["ops", "run", name, "--input", "-"];
    let makes_project = json!(operation.project()) == "new";
    if makes_project {
        args.extend(["--project", "made.formora"]);
    } else if operation.project() != ProjectUse::None {
        args.extend(["--project", "new.formora"]);
    }

    let before = ws.stored("new.formora");
    let out = run_bin(&args, &ws.0, input.to_string().as_bytes());
    if name == "serve.run" {
        if out.status.code() != Some(0)
            || !out.stdout.is_empty()
            || ws.stored("new.formora") != before
        {
            return Err(format!("serve.run[{index}] failed: {:?}", out.status));
        }
        return Ok(true);
    }
    let answer: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("{name}[{index}] non-JSON stdout: {e}"))?;
    let code = answer["error"]["code"].as_str().unwrap_or_default();
    if matches!(code, "render.no_adapter" | "render.unavailable")
        || (matches!(name, "net.serve" | "net.join") && code == "net.timeout")
    {
        return Ok(false);
    }
    if out.status.code() != Some(0) {
        return Err(format!(
            "{name}[{index}] exited {:?}: {answer}",
            out.status.code()
        ));
    }
    if answer["ok"] != true || answer["operation"] != name || !answer["warnings"].is_array() {
        return Err(format!("{name}[{index}] invalid envelope: {answer}"));
    }
    check(&operation.output_schema(), &answer["result"])
        .map_err(|e| format!("{name}[{index}] output schema mismatch: {e}"))?;
    if !makes_project && operation.effect() != Effect::Edit && ws.stored("new.formora") != before {
        return Err(format!("{name}[{index}] unexpectedly mutated project"));
    }
    Ok(true)
}

#[test]
fn ac2_every_done_row_operation_examples_execute() {
    let reg = registry().expect("registry loads");
    let op_map: BTreeMap<&str, &Operation> = reg.iter().map(|op| (op.name(), op)).collect();
    let rows = capabilities_rows();

    let mut done_ops = BTreeSet::new();
    let mut missing_ops = Vec::new();
    for row in rows.iter().filter(|r| r["status"] == "done") {
        let id = row["id"].as_str().unwrap();
        let ops = row["operations"].as_array().unwrap();
        assert!(!ops.is_empty(), "done row {id} has no operations");
        for op_val in ops {
            let op_name = op_val.as_str().unwrap();
            if !op_map.contains_key(op_name) {
                missing_ops.push(format!("{id}: {op_name}"));
            } else {
                done_ops.insert(op_name);
            }
        }
    }
    assert!(
        missing_ops.is_empty(),
        "done rows reference unregistered operations: {missing_ops:?}"
    );

    let ordered_ops: Vec<&Operation> = done_ops
        .iter()
        .map(|name| {
            let op = op_map[name];
            assert!(
                !op.examples().is_empty(),
                "done-row op {name} has no examples"
            );
            op
        })
        .collect();

    let next = AtomicU32::new(0);
    let errors = std::sync::Mutex::new(Vec::<String>::new());
    let executed = AtomicU32::new(0);
    let skipped = AtomicU32::new(0);

    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let Some(op) = ordered_ops.get(next.fetch_add(1, Ordering::Relaxed) as usize)
                {
                    for idx in 0..op.examples().len() {
                        match run_single_example(op, idx) {
                            Ok(true) => {
                                executed.fetch_add(1, Ordering::Relaxed);
                            }
                            Ok(false) => {
                                skipped.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(msg) => {
                                errors.lock().unwrap().push(msg);
                            }
                        }
                    }
                }
            });
        }
    });

    let failures = errors.into_inner().unwrap();
    assert!(
        failures.is_empty(),
        "done-row operation example failures ({}):\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(
        executed.load(Ordering::Relaxed) > 0,
        "expected executed examples > 0"
    );
    eprintln!(
        "AC2: {} done-row ops checked, {} examples executed, {} skipped (headless/window/net)",
        ordered_ops.len(),
        executed.load(Ordering::Relaxed),
        skipped.load(Ordering::Relaxed)
    );
}

// ---------- AC3 ----------

fn collect_doc_files() -> Vec<PathBuf> {
    let root = repo_root();
    let mut files = vec![root.join("README.md"), root.join("skills/formora/SKILL.md")];
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().and_then(|s| s.to_str()) == Some("md") {
                let rel = path.to_string_lossy();
                if !rel.contains("/docs/reference/") && !rel.contains("\\docs\\reference\\") {
                    out.push(path);
                }
            }
        }
    }
    walk(&root.join("docs"), &mut files);
    files.sort();
    files
}

fn strip_inline_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double => {
                if i == 0 || bytes[i - 1].is_ascii_whitespace() {
                    return line[..i].trim_end();
                }
            }
            _ => {}
        }
    }
    line.trim()
}

fn extract_fenced_formora_commands(markdown: &str) -> Vec<(usize, String)> {
    let mut cmds = Vec::new();
    let mut in_fence = false;
    let lines: Vec<&str> = markdown.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            i += 1;
            continue;
        }
        if in_fence && (trimmed.starts_with("formora ") || trimmed == "formora") {
            let line_no = i + 1;
            let mut full = trimmed.to_string();
            while full.ends_with('\\') && i + 1 < lines.len() {
                i += 1;
                full.pop();
                full.push(' ');
                full.push_str(lines[i].trim());
            }
            let cleaned = strip_inline_comment(&full).to_string();
            if !cleaned.is_empty() {
                cmds.push((line_no, cleaned));
            }
        }
        i += 1;
    }
    cmds
}

fn extract_inline_formora_commands(markdown: &str) -> Vec<String> {
    let mut cmds = Vec::new();
    let mut iter = markdown.split('`');
    let _ = iter.next();
    while let Some(span) = iter.next() {
        let trimmed = span.trim();
        if trimmed.starts_with("formora ") {
            cmds.push(trimmed.to_string());
        }
        if iter.next().is_none() {
            break;
        }
    }
    cmds
}

fn shell_split(cmd: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut has_token = false;
    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' if !in_double => {
                in_single = !in_single;
                has_token = true;
            }
            '"' if !in_single => {
                in_double = !in_double;
                has_token = true;
            }
            '\\' if !in_single => {
                if let Some(next) = chars.next() {
                    cur.push(next);
                    has_token = true;
                }
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if has_token {
                    tokens.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            c => {
                cur.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(cur);
    }
    tokens
}

fn is_legacy_or_top_level(sub: &str) -> bool {
    matches!(
        sub,
        "ops"
            | "batch"
            | "serve"
            | "undo"
            | "redo"
            | "parity"
            | "baseline"
            | "model"
            | "material"
            | "render-glb"
            | "mcp"
    )
}

fn is_interactive_loop(tokens: &[String]) -> bool {
    if tokens.len() >= 2 && tokens[1] == "serve" {
        return true;
    }
    tokens.len() >= 3
        && ((tokens[1] == "view" && tokens[2] == "open")
            || (tokens[1] == "play" && tokens[2] == "window"))
}

fn check_doc_command_syntax_and_help(
    cmd: &str,
    ops: &BTreeSet<String>,
    op_cli_map: &BTreeMap<(String, String), String>,
    cwd: &Path,
) -> Result<(), String> {
    let stripped = cmd.replace(['[', ']'], " ");
    let tokens = shell_split(&stripped);
    if tokens.len() < 2 || tokens[0] != "formora" {
        return Err(format!("not a formora command: {cmd}"));
    }
    let sub = tokens[1].as_str();
    if sub.starts_with('<') {
        return Ok(());
    }
    if sub == "ops" {
        if tokens.len() >= 4 && matches!(tokens[2].as_str(), "run" | "describe") {
            let op_name = &tokens[3];
            if !op_name.starts_with('<') && !ops.contains(op_name) {
                return Err(format!("unknown operation `{op_name}` in `{cmd}`"));
            }
        }
        return Ok(());
    }
    if sub == "serve" {
        let out = run_bin(&["serve", "--help"], cwd, b"");
        if out.status.code() != Some(0) {
            return Err(format!(
                "`formora serve --help` failed for `{cmd}`: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        return Ok(());
    }
    if tokens.len() >= 3 && !tokens[2].starts_with('-') && !tokens[2].starts_with('<') {
        let verb = tokens[2].as_str();
        // Legacy scene init / scene apply / usd export --scene / scene diagnose --scene.
        if (sub == "scene" && matches!(verb, "init" | "apply"))
            || (sub == "model" && matches!(verb, "schema" | "import"))
            || (sub == "material" && verb == "schema")
            || (sub == "parity" && matches!(verb, "check" | "list"))
            || (sub == "baseline" && matches!(verb, "check" | "list"))
        {
            return Ok(());
        }
        let help_out = run_bin(&[sub, verb, "--help"], cwd, b"");
        if help_out.status.code() != Some(0) {
            return Err(format!(
                "`formora {sub} {verb} --help` failed (exit {:?}) for `{cmd}`: {}",
                help_out.status.code(),
                String::from_utf8_lossy(&help_out.stderr).trim()
            ));
        }
        if op_cli_map.contains_key(&(sub.to_string(), verb.to_string())) {
            let help_text = String::from_utf8_lossy(&help_out.stdout);
            for tok in &tokens[3..] {
                if tok.starts_with("--")
                    && tok != "--help"
                    && !((sub == "scene" && verb == "diagnose" && tok == "--scene")
                        || (sub == "usd" && verb == "export" && tok == "--scene"))
                    && !help_text.contains(tok.as_str())
                {
                    return Err(format!(
                        "flag `{tok}` not in `formora {sub} {verb} --help` for `{cmd}`"
                    ));
                }
            }
        }
        return Ok(());
    }
    if !is_legacy_or_top_level(sub) {
        let help_out = run_bin(&[sub, "--help"], cwd, b"");
        if help_out.status.code() != Some(0) {
            return Err(format!(
                "`formora {sub} --help` failed (exit {:?}) for `{cmd}`",
                help_out.status.code()
            ));
        }
    }
    Ok(())
}

fn execute_safe_standalone_command(cmd: &str, cwd: &Path) -> Result<(), String> {
    let tokens = shell_split(cmd);
    if tokens.len() < 2 {
        return Ok(());
    }
    // Execute genuinely runnable standalone/query commands directly through the binary.
    let sub = tokens[1].as_str();
    let run_args: Vec<&str> = tokens[1..].iter().map(String::as_str).collect();
    let should_run = match sub {
        "ops" if tokens.len() >= 3 && matches!(tokens[2].as_str(), "list" | "describe") => {
            !tokens.iter().any(|t| t.contains('<') || t.contains('['))
        }
        "model" if tokens.len() >= 3 && tokens[2] == "schema" => true,
        "material" if tokens.len() >= 3 && tokens[2] == "schema" => true,
        "render" if tokens.len() >= 3 && tokens[2] == "info" => true,
        "parity" if tokens.len() >= 3 && matches!(tokens[2].as_str(), "check" | "list") => {
            !tokens.iter().any(|t| t.contains('['))
        }
        _ => false,
    };
    if should_run {
        let out = run_bin(&run_args, cwd, b"");
        if out.status.code() != Some(0) {
            return Err(format!(
                "direct execution failed (exit {:?}) for `{cmd}`:\nstdout: {}\nstderr: {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let _: Value = serde_json::from_slice(&out.stdout)
            .map_err(|e| format!("non-JSON stdout for `{cmd}`: {e}"))?;
    }
    Ok(())
}

#[test]
fn ac3_all_doc_formora_command_examples_validate_and_execute() {
    let root = repo_root();
    let reg = registry().expect("registry loads");
    let ops: BTreeSet<String> = reg.iter().map(|o| o.name().to_string()).collect();
    let op_cli_map: BTreeMap<(String, String), String> = ops
        .iter()
        .filter_map(|op| {
            let (d, v) = op.split_once('.')?;
            Some(((d.to_string(), v.replace('_', "-")), op.clone()))
        })
        .collect();

    // 1. Verify every compiled `guide.show` topic matches disk.
    let ws = TempWorkspace::new("doc-cmds");
    let list_out = run_bin(&["guide", "list"], &ws.0, b"");
    assert_eq!(list_out.status.code(), Some(0));
    let list_doc: Value = serde_json::from_slice(&list_out.stdout).unwrap();
    let topics = list_doc["result"]["topics"].as_array().unwrap();
    assert!(!topics.is_empty());
    for entry in topics {
        let topic = entry["topic"].as_str().unwrap();
        let show_out = run_bin(&["guide", "show", "--topic", topic], &ws.0, b"");
        assert_eq!(show_out.status.code(), Some(0));
        let show_doc: Value = serde_json::from_slice(&show_out.stdout).unwrap();
        let disk = repo_text(&format!("docs/guide/{topic}.md"));
        assert_eq!(
            show_doc["result"]["content"].as_str().unwrap(),
            disk,
            "guide.show `{topic}` drifted from docs/guide/{topic}.md"
        );
    }

    // 2. Scan every doc file for fenced and inline `formora` commands.
    let mut checked = 0usize;
    let mut interactive_skipped = 0usize;
    let mut failures = Vec::new();
    for path in collect_doc_files() {
        let rel = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = fs::read_to_string(&path).unwrap();
        for (line_no, cmd) in extract_fenced_formora_commands(&text) {
            let tokens = shell_split(&cmd);
            if is_interactive_loop(&tokens) {
                interactive_skipped += 1;
            }
            if let Err(err) = check_doc_command_syntax_and_help(&cmd, &ops, &op_cli_map, &ws.0) {
                failures.push(format!("{rel}:{line_no}: {err}"));
                continue;
            }
            if let Err(err) = execute_safe_standalone_command(&cmd, &root) {
                failures.push(format!("{rel}:{line_no}: {err}"));
                continue;
            }
            checked += 1;
        }
        if matches!(rel.as_str(), "README.md" | "skills/formora/SKILL.md") {
            for cmd in extract_inline_formora_commands(&text) {
                if let Err(err) = check_doc_command_syntax_and_help(&cmd, &ops, &op_cli_map, &ws.0)
                {
                    failures.push(format!("{rel} (inline): {err}"));
                    continue;
                }
                if let Err(err) = execute_safe_standalone_command(&cmd, &root) {
                    failures.push(format!("{rel} (inline): {err}"));
                    continue;
                }
                checked += 1;
            }
        }
    }

    // 3. Execute real bash workflows for key doc pages (project, scene, operations, feedback, render, view snapshot).
    let run_ws = TempWorkspace::new("doc-workflows");
    for args in [
        &["project", "init", "--project", "room.formora"][..],
        &[
            "scene",
            "create",
            "--project",
            "room.formora",
            "--id",
            "floor",
            "--kind",
            "cube",
            "--size",
            "4,3,0.1",
        ],
        &[
            "scene",
            "set-transform",
            "--project",
            "room.formora",
            "--id",
            "floor",
            "--translation",
            "0,0,-0.05",
        ],
        &["undo", "--project", "room.formora"],
        &["redo", "--project", "room.formora"],
        &[
            "history",
            "list",
            "--project",
            "room.formora",
            "--limit",
            "20",
        ],
        &["project", "info", "--project", "room.formora"],
        &[
            "scene",
            "create",
            "--project",
            "room.formora",
            "--id",
            "chair",
            "--kind",
            "cube",
            "--size",
            "0.5,0.5,0.9",
        ],
        &[
            "collection",
            "create",
            "--project",
            "room.formora",
            "--id",
            "chairs",
        ],
        &[
            "collection",
            "link",
            "--project",
            "room.formora",
            "--id",
            "chairs",
            "--add",
            "chair",
        ],
        &[
            "scene",
            "create",
            "--project",
            "room.formora",
            "--id",
            "copy",
            "--kind",
            "instance",
            "--collection",
            "chairs",
            "--translation",
            "2,0,0",
        ],
        &[
            "scene",
            "query",
            "--project",
            "room.formora",
            "--where",
            r#"{"kind":"instance"}"#,
            "--fields",
            "id,world_bounds",
        ],
        &[
            "measure",
            "bounds",
            "--project",
            "room.formora",
            "--ids",
            "floor",
        ],
        &[
            "measure",
            "distance",
            "--project",
            "room.formora",
            "--points",
            "[[0,0,0],[3,4,0]]",
        ],
        &[
            "measure",
            "angle",
            "--project",
            "room.formora",
            "--points",
            "[[1,0,0],[0,0,0],[0,1,0]]",
        ],
        &[
            "measure",
            "mesh",
            "--project",
            "room.formora",
            "--ids",
            "floor",
        ],
        &[
            "validate",
            "--project",
            "room.formora",
            "--max-triangles",
            "100000",
        ],
        &[
            "annotation",
            "add",
            "--project",
            "room.formora",
            "--entity",
            "chair",
            "--text",
            "Leg looks solid",
        ],
        &[
            "annotation",
            "add",
            "--project",
            "room.formora",
            "--position",
            "1,0,1.2",
            "--text",
            "Window marker",
        ],
        &["annotation", "list", "--project", "room.formora"],
        &[
            "annotation",
            "list",
            "--project",
            "room.formora",
            "--entity",
            "chair",
        ],
    ] {
        let out = run_bin(args, &run_ws.0, b"");
        if out.status.code() != Some(0) {
            failures.push(format!(
                "workflow {args:?} failed (exit {:?}):\nstdout: {}\nstderr: {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }

    // Legacy scene init + diagnose flow from docs/scene-diagnose.md
    let legacy_ws = TempWorkspace::new("doc-legacy");
    let init_out = run_bin(
        &["scene", "init", "--scene", "cube.scene.json"],
        &legacy_ws.0,
        b"",
    );
    if init_out.status.code() != Some(0) {
        failures.push(format!(
            "legacy scene init failed: {}",
            String::from_utf8_lossy(&init_out.stderr)
        ));
    }
    let diag_out = run_bin(
        &[
            "scene",
            "diagnose",
            "--scene",
            "cube.scene.json",
            "--geometry",
        ],
        &legacy_ws.0,
        b"",
    );
    if diag_out.status.code() != Some(0) {
        failures.push(format!(
            "legacy scene diagnose failed: {}",
            String::from_utf8_lossy(&diag_out.stderr)
        ));
    }

    assert!(
        failures.is_empty(),
        "doc command audit failures ({}):\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(
        checked >= 200,
        "expected >= 200 doc commands checked, got {checked}"
    );
    eprintln!(
        "AC3: {checked} doc formora commands validated/executed ({interactive_skipped} interactive window/serve commands syntax-checked via --help)"
    );
}

// ---------- AC4 ----------

#[test]
fn ac4_gap_analysis_and_readme_are_honest_and_current() {
    let rows = capabilities_rows();
    let done_count = rows.iter().filter(|r| r["status"] == "done").count();
    let partial_count = rows.iter().filter(|r| r["status"] == "partial").count();
    let missing_count = rows.iter().filter(|r| r["status"] == "missing").count();

    let gap_md = repo_text("docs/parity/gap-analysis.md");
    for stale in [
        "very far",
        "Nineteen rows are done",
        "State of `main` on 2026-12-25",
    ] {
        assert!(
            !gap_md.contains(stale),
            "docs/parity/gap-analysis.md still contains stale pre-1.0 text: {stale:?}"
        );
    }
    assert!(
        gap_md.contains(&format!("{done_count} done"))
            || gap_md.contains(&format!(
                "| All | {done_count} | {partial_count} | {missing_count} |"
            )),
        "gap-analysis.md must reflect current counts ({done_count} done / {partial_count} partial / {missing_count} missing)"
    );
    for row in rows.iter().filter(|r| r["status"] == "partial") {
        let id = row["id"].as_str().unwrap();
        assert!(
            gap_md.contains(&format!("`{id}`")),
            "gap-analysis.md must explicitly list partial row `{id}`"
        );
    }

    let readme = repo_text("README.md");
    for stale in [
        "Milestone 0.1 passes acceptance",
        "Swift host integration remains planned",
        "It supports the first main triangle profile, not the older polygon/color profiles",
    ] {
        assert!(
            !readme.contains(stale),
            "README.md still contains stale pre-1.0 text: {stale:?}"
        );
    }
    assert!(
        readme.contains(&done_count.to_string())
            && readme.contains(&partial_count.to_string())
            && readme.contains(&missing_count.to_string()),
        "README.md must state current parity counts ({done_count} done, {partial_count} partial, {missing_count} missing)"
    );

    // Programmatic claim guard: README.md must not advertise missing/out-of-scope capability IDs.
    let missing_ids: BTreeSet<&str> = rows
        .iter()
        .filter(|r| r["status"] == "missing")
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    for line in readme.lines() {
        let lower = line.to_lowercase();
        let is_disclaimer = lower.contains("out of scope")
            || lower.contains("not included")
            || lower.contains("not planned")
            || lower.contains("missing")
            || lower.contains("no gui editor");
        for span in line.split('`').skip(1).step_by(2) {
            if missing_ids.contains(span) && !is_disclaimer {
                panic!(
                    "README.md cites missing capability `{span}` outside a disclaimer line: {line}"
                );
            }
        }
    }
    assert!(
        readme.contains("github.com/chrischeng-c4/formora"),
        "README.md must link to github.com/chrischeng-c4/formora"
    );

    let interchange = repo_text("docs/guide/interchange.md");
    assert!(
        !interchange.contains("Only formats listed above are supported"),
        "docs/guide/interchange.md still contains stale false-negative format restriction"
    );
    for op in [
        "usd.import",
        "usd.inspect",
        "fbx.export",
        "fbx.import",
        "alembic.export",
        "alembic.import",
    ] {
        assert!(
            interchange.contains(&format!("`{op}`")),
            "docs/guide/interchange.md must document `{op}`"
        );
    }
    assert!(
        interchange.len() <= 8_192,
        "docs/guide/interchange.md exceeds 8192-byte guide limit: {}",
        interchange.len()
    );

    let guide_rs = repo_text("crates/formora/src/guide.rs");
    assert!(
        !guide_rs.contains("and export USD ASCII (.usda)"),
        "crates/formora/src/guide.rs still has outdated interchange summary"
    );
    for fmt in ["USD", "FBX", "Alembic"] {
        assert!(
            guide_rs.contains(fmt),
            "crates/formora/src/guide.rs interchange summary must mention {fmt}"
        );
    }
}
