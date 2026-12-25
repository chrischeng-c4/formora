//! End-to-end tests for `formora serve` (`serve.run`). See `docs/serve.md`.
use serde_json::{Value, json};
use std::io::Write;
#[cfg(unix)]
use std::io::{BufRead, BufReader};
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Child;
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU32, Ordering};
#[cfg(unix)]
use std::time::{Duration, Instant};

struct TempProject {
    dir: PathBuf,
    project: PathBuf,
}

impl TempProject {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        // Keep path short so Unix socket paths stay well under macOS's 104-byte sun_path limit.
        let base = if cfg!(unix) {
            PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        };
        let dir = base.join(format!(
            "fm-srv-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let project = dir.join("room.formora");
        let output = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(["project", "init", "--project"])
            .arg(&project)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "project init failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Self { dir, project }
    }

    #[cfg(unix)]
    fn socket_path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn project_str(&self) -> &str {
        self.project.to_str().unwrap()
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
struct RunningServer {
    child: Option<Child>,
    socket: PathBuf,
}

#[cfg(unix)]
impl RunningServer {
    fn start(project: &Path, socket: PathBuf, extra: &[&str]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_formora"));
        cmd.args(["serve", "--project"])
            .arg(project)
            .arg("--socket")
            .arg(&socket)
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                let output = child.wait_with_output().unwrap();
                panic!(
                    "formora serve exited early ({status}):\nstdout: {}\nstderr: {}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            if std::os::unix::net::UnixStream::connect(&socket).is_ok() {
                return Self {
                    child: Some(child),
                    socket,
                };
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let output = child.wait_with_output().unwrap();
        panic!(
            "timed out waiting for socket {}:\nstdout: {}\nstderr: {}",
            socket.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn connect(&self) -> UnixClient {
        let stream = std::os::unix::net::UnixStream::connect(&self.socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        UnixClient { stream, reader }
    }

    fn stop_with_signal(mut self, signal: &str) -> std::process::Output {
        let child = self.child.take().unwrap();
        let pid = child.id().to_string();
        let status = Command::new("kill").args([signal, &pid]).status().unwrap();
        assert!(status.success(), "kill {signal} {pid} failed");
        child.wait_with_output().unwrap()
    }
}

#[cfg(unix)]
impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let pid = child.id().to_string();
            let _ = Command::new("kill").args(["-TERM", &pid]).status();
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if child.try_wait().ok().flatten().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(unix)]
struct UnixClient {
    stream: std::os::unix::net::UnixStream,
    reader: BufReader<std::os::unix::net::UnixStream>,
}

#[cfg(unix)]
impl UnixClient {
    fn send_raw(&mut self, line: &str) {
        self.stream.write_all(line.as_bytes()).unwrap();
        self.stream.write_all(b"\n").unwrap();
        self.stream.flush().unwrap();
    }

    fn send(&mut self, request: &Value) {
        self.send_raw(&request.to_string());
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).unwrap();
        assert!(n > 0, "unexpected EOF from server");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid JSON line {line:?}: {e}"))
    }

    fn call(&mut self, request: &Value) -> Value {
        self.send(request);
        self.recv()
    }
}

#[test]
fn serve_stdio_handles_queries_edits_batch_and_eof_shutdown() {
    let temp = TempProject::new();
    let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(["serve", "--project", temp.project_str()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let requests = [
        json!({"id": 1, "operation": "project.info"}),
        json!({"id": "c1", "operation": "scene.create", "input": {"id": "floor", "kind": "cube", "size": [4, 3, 0.1]}, "expect_revision": 0}),
        json!({"id": 3, "operation": "batch.run", "input": {"operations": [
            {"operation": "scene.create", "input": {"id": "wall", "kind": "cube"}},
            {"operation": "scene.set_transform", "input": {"id": "wall", "translation": [0, 1, 0]}}
        ]}, "expect_revision": 1}),
        json!({"id": 4, "operation": "scene.inspect", "input": {"id": "wall"}}),
        json!({"id": 5, "operation": "history.undo", "expect_revision": 2}),
        json!({"id": 6, "operation": "project.info"}),
    ];

    {
        let mut stdin = child.stdin.take().unwrap();
        for req in &requests {
            writeln!(stdin, "{req}").unwrap();
        }
        // Drop stdin -> EOF triggers graceful shutdown.
    }

    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), requests.len(), "stdout:\n{stdout}");

    let by_id = |id: Value| -> &Value {
        lines
            .iter()
            .find(|v| v["id"] == id)
            .unwrap_or_else(|| panic!("missing response for id {id}: {lines:?}"))
    };
    assert_eq!(by_id(json!(1))["ok"], true);
    assert_eq!(by_id(json!(1))["revision"], 0);
    assert_eq!(by_id(json!("c1"))["ok"], true);
    assert_eq!(by_id(json!("c1"))["revision"], 1);
    assert_eq!(by_id(json!(3))["ok"], true);
    assert_eq!(by_id(json!(3))["revision"], 2);
    assert_eq!(by_id(json!(4))["ok"], true);
    assert_eq!(by_id(json!(4))["revision"], 2);
    assert_eq!(by_id(json!(5))["ok"], true);
    assert_eq!(by_id(json!(5))["revision"], 3);
    assert_eq!(by_id(json!(6))["ok"], true);
    assert_eq!(by_id(json!(6))["revision"], 3);
}

#[test]
fn serve_stdio_malformed_oversized_unknown_and_untrusted_requests() {
    let temp = TempProject::new();
    let mut child = Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(["serve", "--project", temp.project_str()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let oversized = format!(
        "{{\"id\":99,\"operation\":\"project.info\",\"pad\":\"{}\"}}",
        "a".repeat(16 * 1024 * 1024 + 128)
    );
    let raw_lines = vec![
        String::new(),      // blank line ignored
        "{not json".into(), // malformed JSON
        r#"{"id":1,"operation":"project.info","operation":"project.info"}"#.into(), // duplicate key
        "[]".into(),        // not an object
        r#"{"id":2}"#.into(), // missing operation
        r#"{"id":3,"operation":"project.info","unknown_field":1}"#.into(), // unknown field
        r#"{"id":4,"operation":"scene.creat"}"#.into(), // unknown op
        r#"{"id":5,"operation":"serve.run"}"#.into(), // recursive serve
        r#"{"id":6,"operation":"project.init"}"#.into(), // ProjectUse::New
        r#"{"id":7,"operation":"project.info","expect_revision":"bad"}"#.into(), // invalid expect_revision
        r#"{"id":8,"operation":"project.info","dry_run":"yes"}"#.into(),         // invalid dry_run
        oversized,                                                               // > 16 MiB
        r#"{"id":100,"operation":"project.info"}"#.into(),                       // still alive!
    ];

    {
        let mut stdin = child.stdin.take().unwrap();
        for line in &raw_lines {
            writeln!(stdin, "{line}").unwrap();
        }
    }

    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let responses: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // 13 lines minus 1 blank line = 12 responses
    assert_eq!(responses.len(), 12, "responses: {responses:#?}");

    assert_eq!(responses[0]["error"]["code"], "input.invalid");
    assert_eq!(responses[1]["error"]["code"], "input.invalid");
    assert_eq!(responses[2]["error"]["code"], "input.invalid");
    assert_eq!(responses[3]["id"], 2);
    assert_eq!(responses[3]["error"]["code"], "input.invalid");
    assert_eq!(responses[4]["id"], 3);
    assert_eq!(responses[4]["error"]["code"], "input.unknown_field");
    assert_eq!(responses[5]["id"], 4);
    assert_eq!(responses[5]["error"]["code"], "op.not_found");
    assert_eq!(responses[6]["id"], 5);
    assert_eq!(responses[6]["error"]["code"], "input.unsupported");
    assert_eq!(responses[7]["id"], 6);
    assert_eq!(responses[7]["error"]["code"], "input.unsupported");
    assert_eq!(responses[8]["id"], 7);
    assert_eq!(responses[8]["error"]["code"], "input.invalid");
    assert_eq!(responses[9]["id"], 8);
    assert_eq!(responses[9]["error"]["code"], "input.invalid");
    assert_eq!(responses[10]["error"]["code"], "limit.exceeded");
    assert_eq!(responses[11]["id"], 100);
    assert_eq!(responses[11]["ok"], true);
}

#[test]
fn dry_run_invalid_threads_and_startup_expect_revision_rejected() {
    let temp = TempProject::new();
    for (args, expected_code) in [
        (
            vec!["serve", "--project", temp.project_str(), "--dry-run"],
            "input.unsupported",
        ),
        (
            vec!["serve", "--project", temp.project_str(), "--threads", "0"],
            "input.invalid",
        ),
        (
            vec!["serve", "--project", temp.project_str(), "--threads", "33"],
            "input.invalid",
        ),
        (
            vec![
                "serve",
                "--project",
                temp.project_str(),
                "--expect-revision",
                "5",
            ],
            "revision.conflict",
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_formora"))
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let body: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(body["ok"], false, "{body}");
        assert_eq!(body["error"]["code"], expected_code, "{args:?}: {body}");
    }
}

#[cfg(unix)]
#[test]
fn serve_unix_socket_permissions_0600_and_graceful_shutdown() {
    use std::os::unix::fs::PermissionsExt;
    for signal in ["-INT", "-TERM"] {
        let temp = TempProject::new();
        let sock = temp.socket_path("room.sock");
        let server = RunningServer::start(&temp.project, sock.clone(), &[]);

        let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected 0600 socket mode, got {mode:o}");

        let mut client = server.connect();
        let resp = client.call(&json!({"id": 1, "operation": "project.info"}));
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["revision"], 0);
        drop(client);

        let output = server.stop_with_signal(signal);
        assert_eq!(
            output.status.code(),
            Some(0),
            "signal {signal} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let body: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(body["ok"], true, "{body}");
        assert_eq!(body["operation"], "serve.run");
        assert!(body["result"]["requests"].as_u64().unwrap() >= 1);
        assert!(
            !sock.exists(),
            "socket file should be removed on clean shutdown"
        );
    }
}

#[cfg(unix)]
#[test]
fn serve_unix_socket_address_in_use_and_stale_socket_cleanup() {
    let temp = TempProject::new();
    let sock = temp.socket_path("active.sock");
    let _server = RunningServer::start(&temp.project, sock.clone(), &[]);

    // Second server on the same active socket fails with serve.address_in_use.
    let second = Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(["serve", "--project", temp.project_str(), "--socket"])
        .arg(&sock)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(second.status.code(), Some(1));
    let body: Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(body["error"]["code"], "serve.address_in_use", "{body}");

    // Regular file at socket path is refused and NOT deleted.
    let regular = temp.socket_path("not-a-socket.txt");
    std::fs::write(&regular, b"keep me").unwrap();
    let conflict = Command::new(env!("CARGO_BIN_EXE_formora"))
        .args(["serve", "--project", temp.project_str(), "--socket"])
        .arg(&regular)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(conflict.status.code(), Some(1));
    let body: Value = serde_json::from_slice(&conflict.stdout).unwrap();
    assert_eq!(body["error"]["code"], "serve.address_in_use", "{body}");
    assert_eq!(std::fs::read(&regular).unwrap(), b"keep me");

    // Stale Unix socket (bound and dropped without unlink) is cleaned up and bound.
    let stale = temp.socket_path("stale.sock");
    {
        let _listener = std::os::unix::net::UnixListener::bind(&stale).unwrap();
    }
    assert!(stale.exists());
    let server2 = RunningServer::start(&temp.project, stale.clone(), &[]);
    let mut client = server2.connect();
    assert_eq!(
        client.call(&json!({"id": 1, "operation": "project.info"}))["ok"],
        true
    );
}

#[cfg(unix)]
#[test]
fn two_clients_same_expect_revision_one_succeeds_one_conflicts() {
    let temp = TempProject::new();
    let sock = temp.socket_path("conflict.sock");
    let server = RunningServer::start(&temp.project, sock, &[]);

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let results: Vec<Value> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for i in 0..2 {
            let mut client = server.connect();
            let b = Arc::clone(&barrier);
            handles.push(scope.spawn(move || {
                b.wait();
                client.call(&json!({
                    "id": i,
                    "operation": "scene.create",
                    "input": {"id": format!("box_{i}"), "kind": "cube"},
                    "expect_revision": 0
                }))
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    let ok_count = results.iter().filter(|r| r["ok"] == true).count();
    let conflict_count = results
        .iter()
        .filter(|r| r["ok"] == false && r["error"]["code"] == "revision.conflict")
        .count();
    assert_eq!(ok_count, 1, "results: {results:?}");
    assert_eq!(conflict_count, 1, "results: {results:?}");

    let mut client = server.connect();
    let info = client.call(&json!({"id": 99, "operation": "project.info"}));
    assert_eq!(info["revision"], 1);
}

#[cfg(unix)]
#[test]
fn eight_clients_hundred_edits_each_with_retry_lose_nothing() {
    let temp = TempProject::new();
    let sock = temp.socket_path("eight.sock");
    let server = RunningServer::start(&temp.project, sock, &["--threads", "8"]);

    std::thread::scope(|scope| {
        for client_id in 0..8 {
            let mut client = server.connect();
            scope.spawn(move || {
                for item in 0..100 {
                    let entity_id = format!("c{client_id}_e{item}");
                    loop {
                        let info = client.call(&json!({"id": "info", "operation": "project.info"}));
                        assert_eq!(info["ok"], true, "{info}");
                        let rev = info["revision"].as_u64().unwrap();
                        let resp = client.call(&json!({
                            "id": entity_id,
                            "operation": "scene.create",
                            "input": {"id": entity_id, "kind": "cube"},
                            "expect_revision": rev
                        }));
                        if resp["ok"] == true {
                            break;
                        }
                        assert_eq!(
                            resp["error"]["code"], "revision.conflict",
                            "unexpected error: {resp}"
                        );
                    }
                }
            });
        }
    });

    let mut client = server.connect();
    let inspect = client.call(&json!({"id": "final", "operation": "scene.inspect"}));
    assert_eq!(inspect["ok"], true);
    assert_eq!(inspect["revision"], 800);
    let entities = inspect["result"]["scene"]["entities"].as_object().unwrap();
    assert_eq!(entities.len(), 800);
}

#[cfg(unix)]
#[test]
fn thousand_queries_during_continuous_writes_see_consistent_revisions() {
    let temp = TempProject::new();
    let sock = temp.socket_path("consistent.sock");
    let server = RunningServer::start(&temp.project, sock, &["--threads", "4"]);

    let done = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let mut writer = server.connect();
        let done_writer = Arc::clone(&done);
        let writer_handle = scope.spawn(move || {
            let mut i = 0u64;
            while !done_writer.load(Ordering::Acquire) {
                let resp = writer.call(&json!({
                    "id": i,
                    "operation": "scene.create",
                    "input": {"id": format!("e{i}"), "kind": "cube"}
                }));
                assert_eq!(resp["ok"], true, "{resp}");
                i += 1;
            }
            i
        });

        // 4 reader clients, 250 queries each = 1000 queries total.
        let mut readers = Vec::new();
        for r in 0..4 {
            let mut reader = server.connect();
            readers.push(scope.spawn(move || {
                for q in 0..250 {
                    let resp = reader.call(&json!({
                        "id": format!("r{r}_q{q}"),
                        "operation": "scene.inspect"
                    }));
                    assert_eq!(resp["ok"], true, "{resp}");
                    let rev = resp["revision"].as_u64().unwrap() as usize;
                    let count = resp["result"]["scene"]["entities"]
                        .as_object()
                        .unwrap()
                        .len();
                    assert_eq!(
                        count, rev,
                        "inconsistent snapshot: revision={rev} but entities={count}"
                    );
                }
            }));
        }
        for h in readers {
            h.join().unwrap();
        }
        done.store(true, Ordering::Release);
        let written = writer_handle.join().unwrap();
        assert!(
            written > 0,
            "writer should have committed at least one edit"
        );
    });
}

#[cfg(unix)]
#[test]
fn external_cli_edit_while_serving_is_reloaded_on_next_request() {
    let temp = TempProject::new();
    let sock = temp.socket_path("reload.sock");
    let server = RunningServer::start(&temp.project, sock, &[]);

    let mut client = server.connect();
    assert_eq!(
        client.call(&json!({"id": 1, "operation": "project.info"}))["revision"],
        0
    );

    // Run an external CLI edit while serve is alive (proves serve does not hold .lock when idle).
    let cli = Command::new(env!("CARGO_BIN_EXE_formora"))
        .args([
            "scene",
            "create",
            "--project",
            temp.project_str(),
            "--id",
            "from_cli",
            "--kind",
            "cube",
        ])
        .output()
        .unwrap();
    assert_eq!(
        cli.status.code(),
        Some(0),
        "external CLI edit failed: {}",
        String::from_utf8_lossy(&cli.stdout)
    );

    let info = client.call(&json!({"id": 2, "operation": "project.info"}));
    assert_eq!(info["ok"], true);
    assert_eq!(info["revision"], 1);

    let inspect = client.call(&json!({
        "id": 3,
        "operation": "scene.inspect",
        "input": {"id": "from_cli"}
    }));
    assert_eq!(inspect["ok"], true);
    assert_eq!(inspect["revision"], 1);
}

#[cfg(unix)]
#[test]
fn same_connection_query_after_edit_sees_edit_result() {
    let temp = TempProject::new();
    let sock = temp.socket_path("causal.sock");
    let server = RunningServer::start(&temp.project, sock, &["--threads", "4"]);

    let mut client = server.connect();
    // Pipeline an edit immediately followed by a query without waiting in between.
    client.send(&json!({
        "id": "edit",
        "operation": "scene.create",
        "input": {"id": "causal_box", "kind": "cube"}
    }));
    client.send(&json!({
        "id": "query",
        "operation": "scene.inspect",
        "input": {"id": "causal_box"}
    }));

    let r1 = client.recv();
    let r2 = client.recv();
    let responses = [r1, r2];
    let edit_resp = responses.iter().find(|r| r["id"] == "edit").unwrap();
    let query_resp = responses.iter().find(|r| r["id"] == "query").unwrap();
    assert_eq!(edit_resp["ok"], true, "{edit_resp}");
    assert_eq!(edit_resp["revision"], 1);
    assert_eq!(
        query_resp["ok"], true,
        "query after edit failed: {query_resp}"
    );
    assert_eq!(query_resp["revision"], 1);
}

#[cfg(unix)]
#[test]
fn seventeenth_connection_gets_serve_busy_without_stopping_server() {
    let temp = TempProject::new();
    let sock = temp.socket_path("busy-conn.sock");
    let server = RunningServer::start(&temp.project, sock, &[]);

    // Let the readiness probe connection finish closing before filling all 16 slots.
    std::thread::sleep(Duration::from_millis(50));
    let mut clients = Vec::with_capacity(16);
    for i in 0..16 {
        let mut c = server.connect();
        let resp = c.call(&json!({"id": i, "operation": "project.info"}));
        assert_eq!(resp["ok"], true, "{resp}");
        clients.push(c);
    }

    // 17th connection receives serve.busy.
    let mut extra = server.connect();
    let busy = extra.recv();
    assert_eq!(busy["ok"], false, "{busy}");
    assert_eq!(busy["error"]["code"], "serve.busy", "{busy}");

    // Existing connections still work.
    assert_eq!(
        clients[0].call(&json!({"id": 999, "operation": "project.info"}))["ok"],
        true
    );
}
