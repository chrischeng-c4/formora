use formora::scene::{Command, Scene, room_demo};
use formora::session::{ApplyRequest, Session, UndoRequest};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Project(PathBuf);
impl Project {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "formora-agent-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    fn scene(&self) -> PathBuf {
        self.0.join("scene.json")
    }
    fn folder(&self) -> PathBuf {
        self.0.join("room.formora")
    }
    fn create(&self) {
        drop(Session::create(&self.scene(), room_demo().unwrap()).unwrap());
    }
    fn init_project(&self) {
        let output = Process::new(env!("CARGO_BIN_EXE_formora"))
            .args(["project", "init", "--project"])
            .arg(self.folder())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "init failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fn process(&self, action: &[&str], input: &str) -> Output {
        let mut process = Process::new(env!("CARGO_BIN_EXE_formora"));
        process.args(action).arg("--scene").arg(self.scene());
        run_with_stdin(&mut process, input)
    }
    fn mcp_project(&self, input: &str) -> Output {
        let mut process = Process::new(env!("CARGO_BIN_EXE_formora"));
        process.args(["mcp", "--project"]).arg(self.folder());
        run_with_stdin(&mut process, input)
    }
    fn cli_project(&self, args: &[&str]) -> Output {
        Process::new(env!("CARGO_BIN_EXE_formora"))
            .args(args)
            .output()
            .unwrap()
    }
    fn project_json(&self) -> Vec<u8> {
        fs::read(self.folder().join("project.json")).unwrap()
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_with_stdin(process: &mut Process, input: &str) -> Output {
    let mut child = process
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let _ = stdin.write_all(input.as_bytes());
    drop(stdin);
    child.wait_with_output().unwrap()
}

fn requests(values: &[Value]) -> String {
    values.iter().map(|v| v.to_string() + "\n").collect()
}
fn lines(output: &Output) -> Vec<Value> {
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}
fn initialize() -> Value {
    initialize_version("2025-11-25")
}
fn initialize_version(version: &str) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":version,"capabilities":{},"clientInfo":{"name":"external-test-client","version":"1"}}})
}
fn initialized() -> Value {
    json!({"jsonrpc":"2.0","method":"notifications/initialized"})
}
fn call(id: u64, name: &str, arguments: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}})
}

fn decode_base64(input: &str) -> Vec<u8> {
    fn val(b: u8) -> u8 {
        match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("invalid base64 byte: {b}"),
        }
    }
    let bytes = input.as_bytes();
    assert!(bytes.len() % 4 == 0, "base64 length must be multiple of 4");
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks_exact(4) {
        let a = val(chunk[0]) as u32;
        let b = val(chunk[1]) as u32;
        let c = if chunk[2] == b'=' {
            0
        } else {
            val(chunk[2]) as u32
        };
        let d = if chunk[3] == b'=' {
            0
        } else {
            val(chunk[3]) as u32
        };
        let triple = (a << 18) | (b << 12) | (c << 6) | d;
        out.push((triple >> 16) as u8);
        if chunk[2] != b'=' {
            out.push((triple >> 8) as u8);
        }
        if chunk[3] != b'=' {
            out.push(triple as u8);
        }
    }
    out
}

fn decode_png_pixels(bytes: &[u8]) -> (u32, u32, png::ColorType, png::BitDepth, Vec<u8>) {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    (
        info.width,
        info.height,
        info.color_type,
        info.bit_depth,
        buf,
    )
}

fn read_png_pixels(path: &Path) -> (u32, u32, png::ColorType, png::BitDepth, Vec<u8>) {
    decode_png_pixels(&fs::read(path).unwrap())
}

// ---- Legacy Session & scene serve tests ----

#[test]
fn one_writer_owns_the_scene_until_its_session_exits() {
    let project = Project::new();
    project.create();
    let owner = Session::open(&project.scene()).unwrap();
    assert!(Session::open(&project.scene()).is_err());
    let inspected = project.process(&["scene", "inspect"], "");
    assert!(inspected.status.success());
    let input = json!({"expected_revision":1,"commands":[{"operation":"advance","seconds":0.1}]})
        .to_string();
    let blocked = project.process(&["scene", "apply", "--request", "-"], &input);
    assert_eq!(blocked.status.code(), Some(1));
    assert_eq!(Scene::load(&project.scene()).unwrap(), *owner.scene());
    drop(owner);
    assert!(Session::open(&project.scene()).is_ok());
}

#[test]
fn initialization_never_overwrites_an_existing_scene() {
    let project = Project::new();
    project.create();
    let before = fs::read(project.scene()).unwrap();
    assert_eq!(
        project
            .process(&["scene", "init", "--demo-room"], "")
            .status
            .code(),
        Some(1)
    );
    assert_eq!(fs::read(project.scene()).unwrap(), before);
}

#[test]
fn failed_disk_commit_rolls_back_in_memory_and_undo_history() {
    let project = Project::new();
    project.create();
    let mut session = Session::open(&project.scene()).unwrap();
    let before = session.scene().clone();
    let backup = project.0.join("scene.backup.json");
    fs::rename(project.scene(), &backup).unwrap();
    fs::create_dir(project.scene()).unwrap();
    let result = session.apply(ApplyRequest {
        expected_revision: before.revision,
        commands: vec![Command::Advance { seconds: 1.0 }],
    });
    assert!(result.is_err());
    assert_eq!(session.scene(), &before);
    assert!(fs::read_dir(&project.0).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")
    }));
    fs::remove_dir(project.scene()).unwrap();
    fs::rename(&backup, project.scene()).unwrap();
    assert!(
        session
            .undo(UndoRequest {
                expected_revision: before.revision
            })
            .is_err()
    );
    assert_eq!(Scene::load(&project.scene()).unwrap(), before);
}

#[test]
fn invalid_cli_request_and_stale_revision_do_not_change_the_file() {
    let project = Project::new();
    project.create();
    let before = fs::read(project.scene()).unwrap();
    for input in [
        "not json",
        r#"{"expected_revision":0,"commands":[{"operation":"advance","seconds":1}]}"#,
    ] {
        let output = project.process(&["scene", "apply", "--request", "-"], input);
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(fs::read(project.scene()).unwrap(), before);
    }
}

#[test]
fn duplicate_mesh_ids_in_raw_native_and_mcp_messages_cannot_mutate_the_scene() {
    let arguments = r#"{"expected_revision":1,"commands":[{"operation":"set_mesh_asset","id":"duplicate","asset":{"vertices":{"a":[0,0,0],"a":[9,0,0]},"triangles":{},"material_slots":[]}}]}"#;
    for mcp in [false, true] {
        let project = Project::new();
        project.create();
        let before = fs::read(project.scene()).unwrap();
        let input = if mcp {
            requests(&[initialize(), initialized()])
                + r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ops_run","arguments":{"operation":"mesh.set_asset","input":{"id":"duplicate","asset":{"vertices":{"a":[0,0,0],"a":[9,0,0]},"triangles":{},"material_slots":[]}}}}}"#
                + "\n"
        } else {
            format!(r#"{{"id":1,"name":"scene_apply","arguments":{arguments}}}"#) + "\n"
        };
        let output = project.process(if mcp { &["mcp"] } else { &["scene", "serve"] }, &input);
        assert!(output.status.success());
        let replies = lines(&output);
        let reply = replies.last().unwrap();
        if mcp {
            assert_eq!(reply["error"]["code"], -32700);
        } else {
            assert_eq!(reply["ok"], false);
        }
        assert_eq!(fs::read(project.scene()).unwrap(), before);
    }
}

#[test]
fn apply_replies_report_diagnostics_of_the_changed_mesh_assets() {
    let asset = |corners: [[f64; 2]; 4]| {
        let ids = ["a", "b", "c", "d"];
        let vertices: serde_json::Map<_, _> = ids
            .iter()
            .zip(corners)
            .map(|(id, [x, y])| ((*id).to_owned(), json!([x, y, 0])))
            .collect();
        json!({
            "vertices": vertices,
            "edges": {"ab":["a","b"],"bc":["b","c"],"cd":["c","d"],"da":["d","a"]},
            "polygons": {"face":{"vertices":ids,"uv_layers":{},"corner_normals":null,
                "normal":null,"smooth":false,"material_slot":null}},
            "triangles": {},
            "material_slots": []
        })
    };
    let set = |revision: u64, id: &str, corners| {
        json!({"expected_revision":revision,"commands":[
            {"operation":"set_mesh_asset","id":id,"asset":asset(corners)}]})
    };
    let bow = [[0., 0.], [1., 1.], [1., 0.], [0., 1.]];
    let square = [[0., 0.], [1., 0.], [1., 1.], [0., 1.]];
    let diagnostics = json!([{"mesh_asset":"bow","polygon":"face",
        "code":"self_intersecting_polygon","corners":[0,1,2,3]}]);

    let project = Project::new();
    project.create();
    let apply = |request: Value| {
        let output = project.process(&["scene", "apply", "--request", "-"], &request.to_string());
        assert!(output.status.success());
        lines(&output).remove(0)
    };
    assert_eq!(
        apply(set(1, "bow", bow)),
        json!({"revision":2,"diagnostics":diagnostics})
    );
    assert_eq!(apply(set(2, "square", square)), json!({"revision":3}));
    assert_eq!(apply(set(3, "bow", square)), json!({"revision":4}));

    let request = json!({"id":1,"name":"scene_apply","arguments":set(4, "bow", bow)});
    let output = project.process(&["scene", "serve"], &requests(&[request]));
    assert_eq!(
        lines(&output)[0]["result"],
        json!({"revision":5,"diagnostics":diagnostics})
    );
}

// ---- #130 Fixed 6-tool MCP Server tests ----

#[test]
fn mcp_handshake_lists_six_registry_tools_under_16kib() {
    let project = Project::new();
    project.init_project();

    for version in ["2025-03-26", "2025-06-18", "2025-11-25"] {
        let messages = requests(&[
            initialize_version(version),
            initialized(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        ]);
        let output = project.mcp_project(&messages);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
        let responses = lines(&output);
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["result"]["protocolVersion"], version);
        let list_line = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .nth(1)
            .unwrap()
            .to_owned();
        assert!(
            list_line.len() < 16 * 1024,
            "tools/list response was {} bytes (>= 16 KiB)",
            list_line.len()
        );
        let tools = responses[1]["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 6, "expected exactly 6 tools, got: {tools:?}");
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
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
        for old in [
            "scene_apply",
            "scene_inspect",
            "scene_undo",
            "scene_diagnose",
            "usd_export",
            "model_package_schema",
            "model_import",
            "material_project_schema",
            "material_inspect",
            "material_sample",
            "material_import",
        ] {
            assert!(!names.contains(&old), "old tool {old} must be removed");
        }
        for tool in tools {
            assert!(tool["description"].as_str().is_some_and(|s| !s.is_empty()));
            assert_eq!(tool["inputSchema"]["type"], "object");
        }
        // Check render schema has no required output path and caps sides at 2048.
        let render = tools.iter().find(|t| t["name"] == "render").unwrap();
        let props = render["inputSchema"]["properties"].as_object().unwrap();
        assert!(!props.contains_key("output"));
        assert!(!props.contains_key("overwrite"));
        for key in [
            "views",
            "view",
            "passes",
            "engine",
            "cell_size",
            "width",
            "height",
        ] {
            assert!(props.contains_key(key), "render schema missing {key}");
        }
        assert_eq!(props["width"]["maximum"], 2048);
        assert_eq!(props["height"]["maximum"], 2048);
        assert_eq!(props["cell_size"]["maximum"], 2048);
    }

    // Legacy --scene flag also exposes the exact same 6 tools.
    let legacy = Project::new();
    legacy.create();
    let output = legacy.process(
        &["mcp"],
        &requests(&[
            initialize(),
            initialized(),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        ]),
    );
    assert!(output.status.success());
    let tools = lines(&output)[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(tools.len(), 6);
}

#[test]
fn mcp_ops_search_finds_scene_reparent() {
    let project = Project::new();
    project.init_project();
    let messages = requests(&[
        initialize(),
        initialized(),
        call(2, "ops_search", json!({"search": "parent"})),
        call(3, "ops_describe", json!({"name": "scene.reparent"})),
    ]);
    let output = project.mcp_project(&messages);
    assert!(output.status.success());
    let responses = lines(&output);
    let search = &responses[1]["result"];
    assert_eq!(search["isError"], false);
    assert_eq!(search["structuredContent"]["ok"], true);
    let ops = search["structuredContent"]["result"]["operations"]
        .as_array()
        .unwrap();
    assert!(
        ops.iter().any(|o| o["name"] == "scene.reparent"),
        "ops_search(\"parent\") missing scene.reparent: {ops:?}"
    );
    let described = &responses[2]["result"];
    assert_eq!(described["isError"], false);
    assert_eq!(
        described["structuredContent"]["result"]["name"],
        "scene.reparent"
    );
    assert!(described["structuredContent"]["result"]["input"]["properties"]["parent"].is_object());
}

#[test]
fn mcp_and_cli_apply_ten_edits_with_identical_project_json() {
    let cli = Project::new();
    cli.init_project();
    let mcp = Project::new();
    mcp.init_project();

    let edits: Vec<(&str, Value)> = vec![
        (
            "scene.create",
            json!({"id":"floor","kind":"cube","size":[4,3,0.1],"translation":[0,0,-0.05]}),
        ),
        (
            "scene.create",
            json!({"id":"wall_n","kind":"cube","size":[4,0.1,2.7],"translation":[0,1.45,1.35]}),
        ),
        (
            "scene.create",
            json!({"id":"wall_s","kind":"cube","size":[4,0.1,2.7],"translation":[0,-1.45,1.35]}),
        ),
        (
            "scene.create",
            json!({"id":"wall_e","kind":"cube","size":[0.1,2.8,2.7],"translation":[1.95,0,1.35]}),
        ),
        (
            "scene.create",
            json!({"id":"wall_w","kind":"cube","size":[0.1,2.8,2.7],"translation":[-1.95,0,1.35]}),
        ),
        ("collection.create", json!({"id":"walls"})),
        (
            "collection.link",
            json!({"id":"walls","add":["wall_n","wall_s","wall_e","wall_w"]}),
        ),
        (
            "material.set",
            json!({"id":"plaster","base_color":[0.8,0.8,0.75,1],"roughness":0.9,"metallic":0}),
        ),
        (
            "scene.set_transform",
            json!({"id":"wall_n","translation":[0,1.95,1.35]}),
        ),
        (
            "annotation.add",
            json!({"text":"north wall moved","entity":"wall_n"}),
        ),
    ];
    assert_eq!(edits.len(), 10);

    for (op, input) in &edits {
        let out = cli.cli_project(&[
            "ops",
            "run",
            op,
            "--project",
            cli.folder().to_str().unwrap(),
            "--input",
            &input.to_string(),
        ]);
        assert!(
            out.status.success(),
            "CLI {op} failed: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    let mut msgs = vec![initialize(), initialized()];
    for (i, (op, input)) in edits.iter().enumerate() {
        msgs.push(call(
            (i + 2) as u64,
            "ops_run",
            json!({"operation": op, "input": input}),
        ));
    }
    let mcp_out = mcp.mcp_project(&requests(&msgs));
    assert!(
        mcp_out.status.success(),
        "{}",
        String::from_utf8_lossy(&mcp_out.stderr)
    );
    let replies = lines(&mcp_out);
    assert_eq!(replies.len(), 11);
    for (i, reply) in replies[1..].iter().enumerate() {
        assert_eq!(reply["result"]["isError"], false, "step {i}: {reply}");
        assert_eq!(
            reply["result"]["structuredContent"]["revision"],
            (i + 1) as u64
        );
    }
    assert_eq!(
        mcp.project_json(),
        cli.project_json(),
        "project.json must be byte-identical between CLI and MCP ops_run"
    );

    // Also test ops_batch, dry_run, expect_revision, and history.undo.
    let batch = Project::new();
    batch.init_project();
    let batch_out = batch.mcp_project(&requests(&[
        initialize(),
        initialized(),
        call(
            2,
            "ops_batch",
            json!({
                "operations": [
                    {"operation":"scene.create","input":{"id":"cube_a","kind":"cube"}},
                    {"operation":"annotation.add","input":{"text":"hi","entity":{"$ref":"/results/0/id"}}}
                ]
            }),
        ),
        call(
            3,
            "ops_run",
            json!({"operation":"scene.set_transform","input":{"id":"cube_a","translation":[1,2,3]},"dry_run":true,"expect_revision":1}),
        ),
        call(
            4,
            "ops_run",
            json!({"operation":"scene.set_transform","input":{"id":"cube_a","translation":[1,2,3]},"expect_revision":99}),
        ),
        call(
            5,
            "ops_run",
            json!({"operation":"history.undo","input":{}}),
        ),
    ]));
    assert!(batch_out.status.success());
    let br = lines(&batch_out);
    assert_eq!(br[1]["result"]["isError"], false);
    assert_eq!(br[1]["result"]["structuredContent"]["revision"], 1);
    assert_eq!(br[2]["result"]["isError"], false);
    assert_eq!(br[2]["result"]["structuredContent"]["dry_run"], true);
    assert_eq!(br[2]["result"]["structuredContent"]["revision"], 1);
    assert_eq!(br[3]["result"]["isError"], true);
    assert_eq!(
        br[3]["result"]["structuredContent"]["error"]["code"],
        "revision.conflict"
    );
    assert_eq!(br[4]["result"]["isError"], false);
    assert_eq!(br[4]["result"]["structuredContent"]["revision"], 2);
}

#[test]
fn mcp_render_returns_png_matching_cli_contact_sheet_pixels() {
    let project = Project::new();
    project.init_project();
    let batch_doc = json!({
        "operations": [
            {"operation":"scene.create","input":{"id":"floor","kind":"cube","size":[4,3,0.1],"translation":[0,0,-0.05]}},
            {"operation":"scene.create","input":{"id":"wall_n","kind":"cube","size":[4,0.1,2.7],"translation":[0,1.45,1.35]}},
            {"operation":"scene.create","input":{"id":"wall_s","kind":"cube","size":[4,0.1,2.7],"translation":[0,-1.45,1.35]}},
            {"operation":"scene.create","input":{"id":"wall_e","kind":"cube","size":[0.1,2.8,2.7],"translation":[1.95,0,1.35]}},
            {"operation":"scene.create","input":{"id":"wall_w","kind":"cube","size":[0.1,2.8,2.7],"translation":[-1.95,0,1.35]}}
        ]
    });
    let batch_out = project.cli_project(&[
        "batch",
        "--project",
        project.folder().to_str().unwrap(),
        "--input",
        &batch_doc.to_string(),
    ]);
    assert!(batch_out.status.success());

    let cli_png = project.0.join("cli.png");
    let render_cli = project.cli_project(&[
        "render",
        "contact-sheet",
        "--project",
        project.folder().to_str().unwrap(),
        "--views",
        "front,right,top,iso",
        "--cell-size",
        "512",
        "--engine",
        "cpu",
        "--output",
        cli_png.to_str().unwrap(),
    ]);
    assert!(
        render_cli.status.success(),
        "cli render failed: {}",
        String::from_utf8_lossy(&render_cli.stdout)
    );

    let mcp_out = project.mcp_project(&requests(&[
        initialize(),
        initialized(),
        // 4-view contact sheet at cell_size 512 -> 1024x1024 matching CLI.
        call(
            2,
            "render",
            json!({"views":["front","right","top","iso"],"cell_size":512,"engine":"cpu"}),
        ),
        // Default render (no size args) -> 768x768 total.
        call(3, "render", json!({"view":"iso","engine":"cpu"})),
        // Default 4-view contact sheet (no size args) -> 768x768 total (cell_size 384).
        call(4, "render", json!({"engine":"cpu"})),
        // Single view object_id pass.
        call(
            5,
            "render",
            json!({"view":"top","passes":["object_id"],"width":128,"height":128,"engine":"cpu"}),
        ),
        // Limit errors.
        call(
            6,
            "render",
            json!({"view":"front","width":2049,"height":2048,"engine":"cpu"}),
        ),
        call(
            7,
            "render",
            json!({"view":"front","views":["front"],"engine":"cpu"}),
        ),
    ]));
    assert!(mcp_out.status.success());
    let replies = lines(&mcp_out);

    let sheet_result = &replies[1]["result"];
    assert_eq!(sheet_result["isError"], false, "{sheet_result}");
    let content = sheet_result["content"].as_array().unwrap();
    let img = content.iter().find(|c| c["type"] == "image").unwrap();
    assert_eq!(img["mimeType"], "image/png");
    let png_bytes = decode_base64(img["data"].as_str().unwrap());
    let cli_bytes = fs::read(&cli_png).unwrap();
    assert_eq!(decode_png_pixels(&png_bytes), read_png_pixels(&cli_png));
    assert_eq!(png_bytes, cli_bytes, "CPU PNG bytes must be bit-identical");
    assert_eq!(sheet_result["structuredContent"]["result"]["width"], 1024);
    assert_eq!(sheet_result["structuredContent"]["result"]["height"], 1024);
    assert_eq!(sheet_result["structuredContent"]["result"]["engine"], "cpu");
    assert_eq!(
        sheet_result["structuredContent"]["result"]["png_bytes"],
        png_bytes.len()
    );
    assert!(content.iter().any(|c| c["type"] == "text"));

    // Default single view is 768x768.
    let single = &replies[2]["result"];
    assert_eq!(single["isError"], false, "{single}");
    assert_eq!(single["structuredContent"]["result"]["width"], 768);
    assert_eq!(single["structuredContent"]["result"]["height"], 768);

    // Default contact sheet is 768x768 (2x2 of 384).
    let default_sheet = &replies[3]["result"];
    assert_eq!(default_sheet["isError"], false, "{default_sheet}");
    assert_eq!(default_sheet["structuredContent"]["result"]["width"], 768);
    assert_eq!(default_sheet["structuredContent"]["result"]["height"], 768);
    assert_eq!(
        default_sheet["structuredContent"]["result"]["cell_size"],
        384
    );

    // object_id pass carries object_ids map of 5 entities.
    let obj_id = &replies[4]["result"];
    assert_eq!(obj_id["isError"], false, "{obj_id}");
    assert_eq!(
        obj_id["structuredContent"]["result"]["object_ids"]
            .as_object()
            .unwrap()
            .len(),
        5
    );

    // Over 2048 returns render.size_limit with isError=true.
    let too_big = &replies[5]["result"];
    assert_eq!(too_big["isError"], true);
    assert_eq!(
        too_big["structuredContent"]["error"]["code"],
        "render.size_limit"
    );

    // view + views together returns input.invalid with isError=true.
    let conflict = &replies[6]["result"];
    assert_eq!(conflict["isError"], true);
    assert_eq!(
        conflict["structuredContent"]["error"]["code"],
        "input.invalid"
    );
}

#[test]
fn mcp_errors_and_check_results_follow_is_error_rules() {
    let project = Project::new();
    project.init_project();

    let messages = requests(&[
        initialize(),
        initialized(),
        // Unknown operation -> isError=true, op.not_found.
        call(
            2,
            "ops_run",
            json!({"operation": "no.such_op", "input": {}}),
        ),
        // Unknown tool -> JSON-RPC -32602.
        call(3, "scene_apply", json!({})),
        // Unknown field on ops_run -> isError=true.
        call(
            4,
            "ops_run",
            json!({"operation": "ops.list", "bogus": true}),
        ),
        // Missing operation field on ops_run -> isError=true.
        call(5, "ops_run", json!({})),
        // Check operation returning passed=false on empty scene (wait: write broken ref below).
    ]);
    let output = project.mcp_project(&messages);
    assert!(output.status.success());
    let replies = lines(&output);
    assert_eq!(replies[1]["result"]["isError"], true);
    assert_eq!(replies[1]["result"]["structuredContent"]["ok"], false);
    assert_eq!(
        replies[1]["result"]["structuredContent"]["error"]["code"],
        "op.not_found"
    );
    assert_eq!(replies[2]["error"]["code"], -32602);
    assert_eq!(replies[3]["result"]["isError"], true);
    assert_eq!(replies[4]["result"]["isError"], true);

    // Create a broken scene so scene.diagnose returns ok:true, result.passed:false -> isError:false!
    let broken = Project::new();
    broken.init_project();
    let project_file = broken.folder().join("project.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&project_file).unwrap()).unwrap();
    doc["active_camera"] = json!("missing_cam");
    fs::write(&project_file, serde_json::to_vec(&doc).unwrap()).unwrap();

    let out = broken.mcp_project(&requests(&[
        initialize(),
        initialized(),
        call(
            2,
            "ops_run",
            json!({"operation": "scene.diagnose", "input": {}}),
        ),
    ]));
    assert!(out.status.success());
    let diag = &lines(&out)[1]["result"];
    assert_eq!(
        diag["structuredContent"]["ok"], true,
        "diagnose should succeed with ok=true: {diag}"
    );
    assert_eq!(diag["structuredContent"]["result"]["passed"], false);
    assert_eq!(
        diag["isError"], false,
        "check op with passed=false MUST have isError=false: {diag}"
    );
}

#[test]
fn mcp_reads_latest_revision_after_concurrent_cli_edit() {
    let project = Project::new();
    project.init_project();

    let mut child = Process::new(env!("CARGO_BIN_EXE_formora"))
        .args(["mcp", "--project"])
        .arg(project.folder())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let mut send_recv = |msg: Value, notify: Option<Value>| -> Value {
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        if let Some(note) = notify {
            writeln!(stdin, "{note}").unwrap();
            stdin.flush().unwrap();
        }
        serde_json::from_str(&line).unwrap()
    };

    let init_reply = send_recv(initialize(), Some(initialized()));
    assert_eq!(init_reply["result"]["protocolVersion"], "2025-11-25");

    let q1 = send_recv(call(2, "project_query", json!({})), None);
    assert_eq!(q1["result"]["isError"], false);
    assert_eq!(q1["result"]["structuredContent"]["revision"], 0);
    assert_eq!(q1["result"]["structuredContent"]["result"]["total"], 0);

    // While MCP is alive and connected, edit the project via CLI.
    let cli_out = project.cli_project(&[
        "scene",
        "create",
        "--project",
        project.folder().to_str().unwrap(),
        "--id",
        "added_by_cli",
        "--kind",
        "cube",
    ]);
    assert!(
        cli_out.status.success(),
        "CLI edit failed while MCP was open: {}",
        String::from_utf8_lossy(&cli_out.stdout)
    );

    // Next project_query in the SAME MCP connection sees revision 1 and the new entity.
    let q2 = send_recv(call(3, "project_query", json!({})), None);
    assert_eq!(q2["result"]["isError"], false);
    assert_eq!(q2["result"]["structuredContent"]["revision"], 1);
    assert_eq!(q2["result"]["structuredContent"]["result"]["total"], 1);
    assert_eq!(
        q2["result"]["structuredContent"]["result"]["items"][0]["id"],
        "added_by_cli"
    );

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
}

#[test]
fn mcp_rejects_message_over_16_mib_with_exit_1() {
    let project = Project::new();
    project.init_project();
    let before = project.project_json();

    let mut payload = String::with_capacity(16 * 1024 * 1024 + 64);
    payload.push_str(r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{"pad":""#);
    payload.extend(std::iter::repeat_n('x', 16 * 1024 * 1024));
    payload.push_str("\"}}\n");

    let output = project.mcp_project(&payload);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("16 MiB"),
        "stderr was: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(project.project_json(), before);
}

#[test]
fn mcp_requires_initialization_and_notifications_cannot_mutate_the_scene() {
    let project = Project::new();
    project.init_project();
    let before = project.project_json();
    let output = project.mcp_project(&requests(&[
        json!({"jsonrpc":"2.0","id":0,"method":"tools/list"}),
        initialize(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        initialized(),
        json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"ops_run","arguments":{"operation":"scene.create","input":{"id":"x","kind":"cube"}}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"unknown","arguments":{}}}),
    ]));
    let replies = lines(&output);
    assert_eq!(replies.len(), 4);
    assert_eq!(replies[0]["error"]["code"], -32600);
    assert_eq!(replies[2]["error"]["code"], -32600);
    assert_eq!(replies[3]["error"]["code"], -32602);
    assert_eq!(project.project_json(), before);
}

#[test]
fn malformed_mcp_requests_do_not_end_the_session_or_write_nonprotocol_output() {
    let project = Project::new();
    project.init_project();
    let mut input = "not json\n[]\n".to_owned();
    input += &requests(&[
        initialize(),
        initialized(),
        json!({"jsonrpc":"2.0","id":9,"method":"ping"}),
    ]);
    let output = project.mcp_project(&input);
    assert!(output.status.success());
    let replies = lines(&output);
    assert_eq!(replies.len(), 4);
    assert_eq!(replies[0]["error"]["code"], -32700);
    assert_eq!(replies[1]["error"]["code"], -32600);
    assert_eq!(replies[3]["id"], 9);
    assert!(replies.iter().all(|r| r["jsonrpc"] == "2.0"));
}

#[test]
fn mcp_startup_errors_only_write_to_stderr() {
    let project = Project::new();
    let output = project.process(&["mcp"], "");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());

    let missing = project.mcp_project("");
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());
    assert!(!missing.stderr.is_empty());

    // Conflicting --project and --scene exits with 64.
    let both = project.cli_project(&[
        "mcp",
        "--project",
        project.folder().to_str().unwrap(),
        "--scene",
        project.scene().to_str().unwrap(),
    ]);
    assert_eq!(both.status.code(), Some(64));
}

#[test]
fn mcp_unit_render_png_size_limit_returns_limit_exceeded() {
    let project = Project::new();
    project.init_project();
    let out = project.cli_project(&[
        "scene",
        "create",
        "--project",
        project.folder().to_str().unwrap(),
        "--id",
        "box",
        "--kind",
        "cube",
    ]);
    assert!(out.status.success());
    let reply = formora::agent::render_mcp_with_limit(
        &formora::operations::registry().unwrap(),
        &project.folder(),
        json!({"view": "front", "width": 64, "height": 64, "engine": "cpu"}),
        16,
    );
    assert_eq!(reply["isError"], true);
    assert_eq!(
        reply["structuredContent"]["error"]["code"],
        "limit.exceeded"
    );
}

#[test]
fn mcp_unit_protocol_edge_cases_are_handled_cleanly() {
    let project = Project::new();
    project.init_project();
    let mut server = formora::agent::McpServer::default();
    let mut handle = |req: Value| server.handle_project(&project.folder(), req);

    // Invalid id type.
    let bad_id = handle(json!({"jsonrpc":"2.0","id":{},"method":"ping"})).unwrap();
    assert_eq!(bad_id["error"]["code"], -32600);
    // Non-object params.
    let bad_params = handle(json!({"jsonrpc":"2.0","id":1,"method":"ping","params":[]})).unwrap();
    assert_eq!(bad_params["error"]["code"], -32602);
    // Missing protocolVersion / capabilities / clientInfo.
    assert_eq!(
        handle(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})).unwrap()["error"]
            ["code"],
        -32602
    );
    assert_eq!(
        handle(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}})).unwrap()["error"]["code"],
        -32602
    );
    // Unknown version negotiates to 2025-11-25.
    let init = handle(initialize_version("2099-01-01")).unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    // Double initialize fails.
    assert_eq!(handle(initialize()).unwrap()["error"]["code"], -32600);
    // Complete handshake.
    assert!(handle(initialized()).is_none());
    // Unknown pagination cursor on tools/list.
    assert_eq!(
        handle(json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"cursor":"abc"}}))
            .unwrap()["error"]["code"],
        -32602
    );
    // Missing tool name on tools/call.
    assert_eq!(
        handle(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{}})).unwrap()["error"]
            ["code"],
        -32602
    );
    // Unknown method.
    assert_eq!(
        handle(json!({"jsonrpc":"2.0","id":4,"method":"resources/list"})).unwrap()["error"]["code"],
        -32601
    );

    // Invalid wrapper arguments on ops_run, ops_batch, project_query, and render.
    let err_cases = [
        ("ops_run", json!([]), "input.invalid"),
        (
            "ops_run",
            json!({"operation":"ops.list","dry_run":"yes"}),
            "input.invalid",
        ),
        (
            "ops_run",
            json!({"operation":"ops.list","expect_revision":-1}),
            "input.invalid",
        ),
        (
            "ops_run",
            json!({"operation":"ops.list","expect_revision":"x"}),
            "input.invalid",
        ),
        ("ops_batch", json!([]), "input.invalid"),
        ("project_query", json!([]), "input.invalid"),
        ("render", json!([]), "input.invalid"),
        ("render", json!({"bogus":1}), "input.unknown_field"),
        (
            "render",
            json!({"cell_size":64,"width":64}),
            "input.invalid",
        ),
        ("render", json!({"width":"bad"}), "input.invalid"),
        ("render", json!({"width":64,"height":128}), "input.invalid"),
        ("render", json!({"width":65,"height":65}), "input.invalid"),
        ("render", json!({"views":[]}), "input.invalid"),
        (
            "render",
            json!({"view":"front","width":"bad"}),
            "input.invalid",
        ),
        (
            "render",
            json!({"views":["iso"],"width":64,"passes":"bad"}),
            "input.invalid",
        ),
        (
            "render",
            json!({"views":["front","right"],"passes":"bad"}),
            "input.invalid",
        ),
    ];
    for (i, (tool, args, code)) in err_cases.iter().enumerate() {
        let reply = handle(call(10 + i as u64, tool, args.clone())).unwrap();
        assert_eq!(reply["result"]["isError"], true, "{tool} {args}");
        assert_eq!(
            reply["result"]["structuredContent"]["error"]["code"], *code,
            "{tool} {args}: {reply}"
        );
    }

    // Create a cube so render width/height variants succeed.
    let created = handle(call(
        30,
        "ops_run",
        json!({"operation":"scene.create","input":{"id":"cube","kind":"cube"}}),
    ))
    .unwrap();
    assert_eq!(created["result"]["isError"], false);

    // Single-view via views:[iso] + width/height, and 4-view via width/height variants.
    for args in [
        json!({"views":["iso"],"width":64,"height":64,"engine":"cpu"}),
        json!({"views":["front","right","top","iso"],"width":128,"height":128,"engine":"cpu"}),
        json!({"width":128,"engine":"cpu"}),
        json!({"height":128,"engine":"cpu"}),
    ] {
        let reply = handle(call(40, "render", args.clone())).unwrap();
        assert_eq!(reply["result"]["isError"], false, "{args}: {reply}");
        assert!(
            reply["result"]["content"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["type"] == "image")
        );
    }

    // --project + --preview exits with 64.
    let both = project.cli_project(&[
        "mcp",
        "--project",
        project.folder().to_str().unwrap(),
        "--preview",
    ]);
    assert_eq!(both.status.code(), Some(64));

    // Cover depth (near/far) and object_id passes for both single-view and contact-sheet summaries.
    let depth = handle(call(
        41,
        "render",
        json!({"view":"front","passes":["depth"],"width":64,"height":64,"engine":"cpu"}),
    ))
    .unwrap();
    assert_eq!(depth["result"]["isError"], false, "{depth}");
    assert!(depth["result"]["structuredContent"]["result"]["near"].is_number());
    assert!(depth["result"]["structuredContent"]["result"]["far"].is_number());

    let sheet_id = handle(call(
        42,
        "render",
        json!({"views":["front","right"],"passes":["object_id"],"cell_size":64,"engine":"cpu"}),
    ))
    .unwrap();
    assert_eq!(sheet_id["result"]["isError"], false, "{sheet_id}");
    assert!(
        sheet_id["result"]["structuredContent"]["result"]["object_ids"]
            .as_object()
            .is_some_and(|m| m.len() == 1)
    );
}

#[test]
fn mcp_legacy_session_and_shared_server_cover_all_tools_and_dispatch() {
    let project = Project::new();
    project.create();
    let mut session = Session::open(&project.scene()).unwrap();
    let mut server = formora::agent::McpServer::default();
    let _ = server.handle(&mut session, initialize());
    let _ = server.handle(&mut session, initialized());

    // All 6 tools on legacy Session.
    assert_eq!(
        server
            .handle(
                &mut session,
                call(2, "ops_search", json!({"search":"parent"}))
            )
            .unwrap()["result"]["isError"],
        false
    );
    assert_eq!(
        server
            .handle(
                &mut session,
                call(3, "ops_describe", json!({"name":"scene.create"}))
            )
            .unwrap()["result"]["isError"],
        false
    );
    assert_eq!(
        server
            .handle(&mut session, call(4, "project_query", json!({})))
            .unwrap()["result"]["isError"],
        false
    );
    let edit_rejected = server
        .handle(
            &mut session,
            call(
                5,
                "ops_run",
                json!({"operation":"scene.create","input":{"id":"x","kind":"cube"}}),
            ),
        )
        .unwrap();
    assert_eq!(edit_rejected["result"]["isError"], true);
    assert_eq!(
        edit_rejected["result"]["structuredContent"]["error"]["code"],
        "input.unsupported"
    );
    let batch_query = server
        .handle(
            &mut session,
            call(
                6,
                "ops_batch",
                json!({"operations":[{"operation":"scene.query","input":{}}]}),
            ),
        )
        .unwrap();
    assert_eq!(batch_query["result"]["isError"], true);
    assert_eq!(
        batch_query["result"]["structuredContent"]["error"]["code"],
        "input.unsupported"
    );
    let rendered = server
        .handle(
            &mut session,
            call(
                7,
                "render",
                json!({"view":"front","width":64,"height":64,"engine":"cpu"}),
            ),
        )
        .unwrap();
    assert_eq!(rendered["result"]["isError"], false);
    assert_eq!(
        server
            .handle(&mut session, call(8, "render", json!({"bogus":true})))
            .unwrap()["result"]["isError"],
        true
    );
    assert_eq!(
        server
            .handle(
                &mut session,
                call(
                    9,
                    "render",
                    json!({"view":"front","width":2049,"engine":"cpu"})
                )
            )
            .unwrap()["result"]["isError"],
        true
    );

    // mcp_serve_shared handles stdio round-trip.
    let shared = std::sync::Arc::new(std::sync::Mutex::new(session));
    let wire = requests(&[
        initialize(),
        initialized(),
        json!({"jsonrpc":"2.0","id":2,"method":"ping"}),
    ]);
    let mut out = Vec::new();
    formora::agent::mcp_serve_shared(
        shared.clone(),
        std::io::Cursor::new(wire.as_bytes()),
        &mut out,
    )
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.lines().count(), 2);

    // mcp_serve and mcp_serve_project handle stdio round-trips directly.
    let mut guard = shared.lock().unwrap();
    let mut legacy_out = Vec::new();
    formora::agent::mcp_serve(
        &mut guard,
        std::io::Cursor::new(wire.as_bytes()),
        &mut legacy_out,
    )
    .unwrap();
    assert_eq!(String::from_utf8(legacy_out).unwrap().lines().count(), 2);

    let proj = Project::new();
    proj.init_project();
    let mut proj_out = Vec::new();
    formora::agent::mcp_serve_project(
        &proj.folder(),
        std::io::Cursor::new(wire.as_bytes()),
        &mut proj_out,
    )
    .unwrap();
    assert_eq!(String::from_utf8(proj_out).unwrap().lines().count(), 2);

    // Legacy dispatch() arms for `scene serve` compatibility.
    assert!(formora::agent::dispatch(&mut guard, "material_project_schema", json!({})).is_ok());
    assert!(formora::agent::dispatch(&mut guard, "model_package_schema", json!({})).is_ok());
    assert!(formora::agent::dispatch(&mut guard, "material_inspect", json!({})).is_err());
    assert!(formora::agent::dispatch(&mut guard, "material_sample", json!({})).is_err());
    assert!(formora::agent::dispatch(&mut guard, "material_import", json!({})).is_err());
    assert!(formora::agent::dispatch(&mut guard, "model_import", json!({})).is_err());
    assert!(formora::agent::dispatch(&mut guard, "usd_export", json!({})).is_err());
    assert!(formora::agent::dispatch(&mut guard, "scene_diagnose", json!({})).is_ok());
    assert!(formora::agent::dispatch(&mut guard, "scene_inspect", json!({})).is_ok());
    assert!(
        formora::agent::dispatch(&mut guard, "scene_undo", json!({"expected_revision":1})).is_err()
    );
    assert!(formora::agent::dispatch(&mut guard, "no_such_legacy", json!({})).is_err());

    // native_serve handles malformed JSON and missing name/arguments.
    let mut native_out = Vec::new();
    let native_in = "not json\n{\"id\":1}\n";
    formora::agent::native_serve(
        &mut guard,
        std::io::Cursor::new(native_in.as_bytes()),
        &mut native_out,
    )
    .unwrap();
    let native_lines: Vec<Value> = String::from_utf8(native_out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(native_lines[0]["ok"], false);
    assert_eq!(native_lines[1]["ok"], false);

    // Material & model dispatch with valid shape returns structured receipt.
    let missing_manifest = project.0.join("missing.json");
    let imported = formora::agent::dispatch(
        &mut guard,
        "model_import",
        json!({"manifest":missing_manifest,"expected_manifest_sha256":"0".repeat(64),"output":project.0.join("unused")}),
    )
    .unwrap();
    assert_eq!(imported["ok"], false);
    let mat_req = json!({"project":missing_manifest,"expected_project_sha256":"0".repeat(64)});
    assert_eq!(
        formora::agent::dispatch(&mut guard, "material_inspect", mat_req.clone()).unwrap()["ok"],
        false
    );
    assert_eq!(formora::agent::dispatch(&mut guard, "material_sample", json!({"project":missing_manifest,"expected_project_sha256":"0".repeat(64),"samples":[{"entity":"m","face":{"kind":"polygon","id":"p0"},"uv":[0,0]}]})).unwrap()["ok"], false);
    assert_eq!(formora::agent::dispatch(&mut guard, "material_import", json!({"project":missing_manifest,"expected_project_sha256":"0".repeat(64),"output":project.0.join("unused_mat")})).unwrap()["ok"], false);
    assert_eq!(
        formora::agent::dispatch(
            &mut guard,
            "usd_export",
            json!({"output":project.0.join("out.usda")})
        )
        .unwrap()["ok"],
        true
    );
}
