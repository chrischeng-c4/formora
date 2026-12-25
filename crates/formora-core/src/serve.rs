//! Long-running JSON-lines server (`serve.run`). See `docs/serve.md`.
use crate::call::{Completed, Options};
use crate::error::{Code, Error, did_you_mean, quoted};
use crate::json::value_from_slice;
use crate::operation::{
    Effect, ExternalContext, MAX_INPUT_BYTES, Operation, ProjectUse, Registry, Result,
};
use crate::project::{Folder, HistoryLimits};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::SystemTime;

/// Default worker threads for parallel queries.
pub const DEFAULT_THREADS: usize = 4;
/// Maximum worker threads for parallel queries.
pub const MAX_THREADS: usize = 32;
/// Maximum concurrent client connections on a Unix socket.
pub const MAX_CONNECTIONS: usize = 16;
/// Maximum in-flight requests per connection.
pub const MAX_IN_FLIGHT: usize = 64;
/// Maximum bytes in one JSON request line.
pub const MAX_LINE_BYTES: usize = MAX_INPUT_BYTES;

const MAX_READ_RETRIES: usize = 100;

fn default_threads() -> usize {
    DEFAULT_THREADS
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ServeInput {
    /// Path of a Unix domain socket to listen on, created with permissions 0600. Without it, uses stdio.
    #[schemars(length(min = 1))]
    socket: Option<PathBuf>,
    /// Number of worker threads for parallel queries, from 1 to 32. The default is 4.
    #[serde(default = "default_threads")]
    #[schemars(range(min = 1, max = 32))]
    threads: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Served {
    /// Total requests handled before shutdown.
    pub requests: u64,
}

pub(crate) fn operation() -> Operation {
    Operation::external(
        "serve.run",
        "Serve JSON-line requests for a project over stdio or a Unix socket",
        run_operation,
    )
    .example(json!({}))
}

fn run_operation(cx: &mut ExternalContext, input: ServeInput) -> Result<Served> {
    let project_path = cx
        .project_path()
        .ok_or_else(|| Error::new(Code::ProjectRequired, "", "serve.run needs a project"))?;
    let stop = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    let _signals = SignalGuard::install(Arc::clone(&stop))?;
    match input.socket {
        Some(socket) => {
            #[cfg(unix)]
            {
                serve_unix_with_stop(cx.registry(), project_path, &socket, input.threads, stop)
            }
            #[cfg(not(unix))]
            {
                let _ = socket;
                Err(Error::new(
                    Code::InputUnsupported,
                    "/socket",
                    "Unix sockets are only supported on Unix platforms",
                )
                .hint("omit --socket to use standard input and output"))
            }
        }
        None => {
            let stdin = io::stdin();
            let stdout = io::stdout();
            serve_io(
                cx.registry(),
                project_path,
                input.threads,
                stdin.lock(),
                stdout,
                stop,
            )
        }
    }
}

#[cfg(unix)]
struct SignalGuard {
    ids: Vec<signal_hook::SigId>,
}

#[cfg(unix)]
impl SignalGuard {
    fn install(stop: Arc<AtomicBool>) -> Result<Self> {
        let mut ids = Vec::with_capacity(2);
        for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            let id = signal_hook::flag::register(sig, Arc::clone(&stop)).map_err(|error| {
                Error::new(
                    Code::ProjectIo,
                    "",
                    format!("cannot install signal handler: {error}"),
                )
            })?;
            ids.push(id);
        }
        Ok(Self { ids })
    }
}

#[cfg(unix)]
impl Drop for SignalGuard {
    fn drop(&mut self) {
        for id in self.ids.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

// ---- snapshot & disk freshness ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

impl FileFingerprint {
    fn of(path: &Path) -> io::Result<Self> {
        let meta = path.metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok(Self {
                len: meta.len(),
                modified: meta.modified().ok(),
                dev: meta.dev(),
                ino: meta.ino(),
                ctime: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
            })
        }
        #[cfg(not(unix))]
        {
            Ok(Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            })
        }
    }
}

struct CachedSnapshot {
    folder: Arc<Folder>,
    fingerprint: Option<FileFingerprint>,
}

struct ServerState {
    project_path: PathBuf,
    document_path: PathBuf,
    cached: Mutex<CachedSnapshot>,
    total_requests: AtomicU64,
    stop: Arc<AtomicBool>,
}

impl ServerState {
    fn open(project_path: &Path, stop: Arc<AtomicBool>) -> Result<Self> {
        let folder = Folder::open_unlocked(project_path)?;
        let document_path = folder.document_path();
        let fingerprint = FileFingerprint::of(&document_path).ok();
        let resolved = folder.path().to_path_buf();
        Ok(Self {
            project_path: resolved,
            document_path,
            cached: Mutex::new(CachedSnapshot {
                folder: Arc::new(folder),
                fingerprint,
            }),
            total_requests: AtomicU64::new(0),
            stop,
        })
    }

    fn snapshot(&self) -> Result<Arc<Folder>> {
        let disk_fp = FileFingerprint::of(&self.document_path).ok();
        let mut guard = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if disk_fp.is_some() && disk_fp == guard.fingerprint {
            return Ok(Arc::clone(&guard.folder));
        }
        let folder = Arc::new(Folder::open_unlocked(&self.project_path)?);
        guard.fingerprint = FileFingerprint::of(&self.document_path).ok();
        guard.folder = Arc::clone(&folder);
        Ok(folder)
    }

    fn reload(&self) -> Result<Arc<Folder>> {
        let mut guard = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        let folder = Arc::new(Folder::open_unlocked(&self.project_path)?);
        guard.fingerprint = FileFingerprint::of(&self.document_path).ok();
        guard.folder = Arc::clone(&folder);
        Ok(folder)
    }

    fn update_snapshot(&self, folder: Folder) {
        let fp = FileFingerprint::of(&self.document_path).ok();
        let mut guard = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        guard.folder = Arc::new(folder);
        guard.fingerprint = fp;
    }
}

// ---- connection & protocol ----

struct ConnSink {
    writer: Mutex<Box<dyn Write + Send>>,
    in_flight: (Mutex<usize>, Condvar),
    completed_edit_seq: (Mutex<u64>, Condvar),
}

impl ConnSink {
    fn new(writer: Box<dyn Write + Send>) -> Self {
        Self {
            writer: Mutex::new(writer),
            in_flight: (Mutex::new(0), Condvar::new()),
            completed_edit_seq: (Mutex::new(0), Condvar::new()),
        }
    }

    /// Waits until this connection's edit `seq` has completed.
    /// Because each connection assigns its own monotonic sequence numbers and all edits
    /// run FIFO on a single writer thread, edits on one connection finish in exact order.
    fn wait_for_edit(&self, seq: u64) {
        if seq == 0 {
            return;
        }
        let (lock, cvar) = &self.completed_edit_seq;
        let mut completed = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *completed < seq {
            completed = cvar.wait(completed).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn mark_edit_done(&self, seq: u64) {
        let (lock, cvar) = &self.completed_edit_seq;
        let mut completed = lock.lock().unwrap_or_else(|e| e.into_inner());
        if seq > *completed {
            *completed = seq;
        }
        cvar.notify_all();
    }

    fn try_acquire(&self) -> bool {
        let (lock, _) = &self.in_flight;
        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
        if *count >= MAX_IN_FLIGHT {
            return false;
        }
        *count += 1;
        true
    }

    fn release(&self) {
        let (lock, cvar) = &self.in_flight;
        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
        *count = count.saturating_sub(1);
        if *count == 0 {
            cvar.notify_all();
        }
    }

    fn wait_drained(&self) {
        let (lock, cvar) = &self.in_flight;
        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *count > 0 {
            count = cvar.wait(count).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn write_response(&self, value: &Value) {
        let mut line = serde_json::to_string(value).expect("response is JSON");
        line.push('\n');
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writer.write_all(line.as_bytes());
        let _ = writer.flush();
    }
}

struct ParsedRequest {
    id: Value,
    operation: String,
    input: Value,
    options: Options,
}

const REQUEST_FIELDS: [&str; 5] = ["dry_run", "expect_revision", "id", "input", "operation"];

fn error_envelope(id: Value, operation: Option<&str>, error: Error) -> Value {
    json!({
        "id": id,
        "ok": false,
        "operation": operation,
        "error": error
    })
}

fn ok_envelope(id: Value, operation: &str, dry_run: bool, completed: Completed) -> Value {
    let mut doc = json!({
        "id": id,
        "ok": true,
        "operation": operation,
        "result": completed.result,
        "warnings": completed.warnings
    });
    if let Some(revision) = completed.revision {
        doc["revision"] = json!(revision);
    }
    if let Some(changes) = completed.changes {
        doc["changes"] = changes;
    }
    if dry_run {
        doc["dry_run"] = json!(true);
    }
    doc
}

fn parse_request(bytes: &[u8]) -> std::result::Result<ParsedRequest, Value> {
    let value = value_from_slice(bytes).map_err(|error| {
        error_envelope(
            Value::Null,
            None,
            Error::new(Code::InputInvalid, "", format!("not valid JSON: {error}")),
        )
    })?;
    let Value::Object(mut fields) = value else {
        return Err(error_envelope(
            Value::Null,
            None,
            Error::new(Code::InputInvalid, "", "request must be a JSON object"),
        ));
    };
    let id = fields.remove("id").unwrap_or(Value::Null);
    let op_val = fields.remove("operation");
    let operation = match op_val {
        Some(Value::String(name)) if !name.is_empty() => name,
        _ => {
            return Err(error_envelope(
                id,
                None,
                Error::new(
                    Code::InputInvalid,
                    "/operation",
                    "operation must be a non-empty string",
                ),
            ));
        }
    };
    let input = fields.remove("input").unwrap_or_else(|| json!({}));
    let expect_revision = match fields.remove("expect_revision") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) if n.as_u64().is_some() => n.as_u64(),
        Some(_) => {
            return Err(error_envelope(
                id,
                Some(&operation),
                Error::new(
                    Code::InputInvalid,
                    "/expect_revision",
                    "expect_revision must be a whole number from 0",
                ),
            ));
        }
    };
    let dry_run = match fields.remove("dry_run") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => b,
        Some(_) => {
            return Err(error_envelope(
                id,
                Some(&operation),
                Error::new(Code::InputInvalid, "/dry_run", "dry_run must be a boolean"),
            ));
        }
    };
    if let Some((unknown, _)) = fields.into_iter().next() {
        let hint = did_you_mean(&unknown, REQUEST_FIELDS);
        let msg = format!("unknown request field {}", quoted(&unknown));
        return Err(error_envelope(
            id,
            Some(&operation),
            Error::new(Code::InputUnknownField, format!("/{unknown}"), msg).hint(hint),
        ));
    }
    Ok(ParsedRequest {
        id,
        operation,
        input,
        options: Options {
            dry_run,
            expect_revision,
        },
    })
}

enum LineRead {
    Eof,
    Line,
    TooLong,
}

fn read_bounded_line(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    limit: usize,
) -> io::Result<LineRead> {
    buf.clear();
    let mut oversized = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if oversized {
                buf.clear();
                LineRead::TooLong
            } else if buf.is_empty() {
                LineRead::Eof
            } else {
                LineRead::Line
            });
        }
        let nl = available.iter().position(|&b| b == b'\n');
        let take = nl.map_or(available.len(), |pos| pos + 1);
        if !oversized {
            let chunk = &available[..nl.unwrap_or(take)];
            if buf.len() + chunk.len() > limit {
                oversized = true;
                buf.clear();
            } else {
                buf.extend_from_slice(chunk);
            }
        }
        reader.consume(take);
        if nl.is_some() {
            if oversized {
                return Ok(LineRead::TooLong);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(LineRead::Line);
        }
    }
}

// ---- job execution ----

struct QueryJob {
    id: Value,
    operation: String,
    input: Value,
    options: Options,
    without_project: bool,
    after_edit_seq: u64,
    sink: Arc<ConnSink>,
}

struct EditJob {
    id: Value,
    operation: String,
    input: Value,
    options: Options,
    edit_seq: u64,
    sink: Arc<ConnSink>,
}

fn run_query_job(registry: &Registry, state: &ServerState, job: QueryJob) {
    job.sink.wait_for_edit(job.after_edit_seq);
    let outcome = if job.without_project {
        registry.call(&job.operation, job.input, None, job.options)
    } else {
        run_project_query(registry, state, &job.operation, &job.input, job.options)
    };
    let response = match outcome {
        Ok(completed) => ok_envelope(job.id, &job.operation, job.options.dry_run, completed),
        Err(error) => error_envelope(job.id, Some(&job.operation), error),
    };
    job.sink.write_response(&response);
    job.sink.release();
}

fn run_project_query(
    registry: &Registry,
    state: &ServerState,
    operation: &str,
    input: &Value,
    options: Options,
) -> Result<Completed> {
    let mut folder = state.snapshot()?;
    for _ in 0..MAX_READ_RETRIES {
        let res = registry.call(operation, input.clone(), Some(folder.project()), options);
        if !folder.is_replaced() {
            return res;
        }
        folder = state.reload()?;
    }
    Err(Error::new(
        Code::ProjectLocked,
        "",
        "other processes change the project all the time",
    )
    .hint("repeat the call later"))
}

fn run_edit_job(registry: &Registry, state: &ServerState, job: EditJob) {
    let outcome = execute_edit(registry, state, &job.operation, job.input, job.options);
    // Mark edit done BEFORE writing response so subsequent queries on this connection wake immediately.
    job.sink.mark_edit_done(job.edit_seq);
    let response = match outcome {
        Ok(completed) => ok_envelope(job.id, &job.operation, false, completed),
        Err(error) => error_envelope(job.id, Some(&job.operation), error),
    };
    job.sink.write_response(&response);
    job.sink.release();
}

fn execute_edit(
    registry: &Registry,
    state: &ServerState,
    operation: &str,
    input: Value,
    options: Options,
) -> Result<Completed> {
    let _lock = Folder::take_lock(&state.project_path)?;
    let folder = state.snapshot()?;
    let completed = registry.complete(operation, input, Some(folder.project()), options)?;
    let (completed, next) =
        folder.save_and_advance(operation, completed, options, HistoryLimits::default())?;
    if let Some(next_folder) = next {
        state.update_snapshot(next_folder);
    }
    Ok(completed)
}

fn dispatch_line(
    registry: &Registry,
    state: &ServerState,
    sink: &Arc<ConnSink>,
    line: &[u8],
    last_edit_seq: &mut u64,
    edit_tx: &mpsc::Sender<EditJob>,
    query_tx: &mpsc::Sender<QueryJob>,
) {
    let req = match parse_request(line) {
        Ok(req) => req,
        Err(err_doc) => {
            state.total_requests.fetch_add(1, Ordering::Relaxed);
            sink.write_response(&err_doc);
            return;
        }
    };
    state.total_requests.fetch_add(1, Ordering::Relaxed);
    if !sink.try_acquire() {
        let err = Error::new(
            Code::ServeBusy,
            "",
            format!("the connection already has {MAX_IN_FLIGHT} requests in flight"),
        )
        .hint("wait for earlier responses before sending more");
        sink.write_response(&error_envelope(req.id, Some(&req.operation), err));
        return;
    }
    let op = match registry.find(&req.operation) {
        Ok(op) => op,
        Err(err) => {
            sink.write_response(&error_envelope(req.id, Some(&req.operation), err));
            sink.release();
            return;
        }
    };
    if req.operation == "serve.run" || op.project() == ProjectUse::New {
        let err = Error::new(
            Code::InputUnsupported,
            "/operation",
            format!("{} cannot run inside serve.run", req.operation),
        );
        sink.write_response(&error_envelope(req.id, Some(&req.operation), err));
        sink.release();
        return;
    }
    let is_write = op.effect() == Effect::Edit && !req.options.dry_run;
    if is_write {
        *last_edit_seq += 1;
        let edit_seq = *last_edit_seq;
        let _ = edit_tx.send(EditJob {
            id: req.id,
            operation: req.operation,
            input: req.input,
            options: req.options,
            edit_seq,
            sink: Arc::clone(sink),
        });
    } else {
        let _ = query_tx.send(QueryJob {
            id: req.id,
            operation: req.operation,
            input: req.input,
            options: req.options,
            without_project: op.project() == ProjectUse::None,
            after_edit_seq: *last_edit_seq,
            sink: Arc::clone(sink),
        });
    }
}

fn serve_connection<R: BufRead>(
    registry: &Registry,
    state: &ServerState,
    mut reader: R,
    sink: Arc<ConnSink>,
    edit_tx: &mpsc::Sender<EditJob>,
    query_tx: &mpsc::Sender<QueryJob>,
) {
    let mut buf = Vec::new();
    let mut last_edit_seq = 0u64;
    loop {
        if state.stop.load(Ordering::Acquire) {
            break;
        }
        match read_bounded_line(&mut reader, &mut buf, MAX_LINE_BYTES) {
            Ok(LineRead::Eof) => break,
            Ok(LineRead::TooLong) => {
                state.total_requests.fetch_add(1, Ordering::Relaxed);
                let err = Error::new(
                    Code::LimitExceeded,
                    "",
                    format!("request line exceeds {MAX_LINE_BYTES} bytes"),
                );
                sink.write_response(&error_envelope(Value::Null, None, err));
            }
            Ok(LineRead::Line) => {
                if buf.iter().all(|b| b.is_ascii_whitespace()) {
                    continue;
                }
                dispatch_line(
                    registry,
                    state,
                    &sink,
                    &buf,
                    &mut last_edit_seq,
                    edit_tx,
                    query_tx,
                );
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => break,
        }
    }
    sink.wait_drained();
}

// ---- public entry points ----

/// Serves JSON-line requests from `reader` and writes responses to `writer` until EOF or `stop`.
pub fn serve_io<R: Read, W: Write + Send + 'static>(
    registry: &Registry,
    project_path: &Path,
    threads: usize,
    reader: R,
    writer: W,
    stop: Arc<AtomicBool>,
) -> Result<Served> {
    let threads = threads.clamp(1, MAX_THREADS);
    let state = ServerState::open(project_path, stop)?;
    let (edit_tx, edit_rx) = mpsc::channel::<EditJob>();
    let (query_tx, query_rx) = mpsc::channel::<QueryJob>();
    let query_rx = Arc::new(Mutex::new(query_rx));

    std::thread::scope(|scope| {
        let state_ref = &state;
        scope.spawn(move || {
            while let Ok(job) = edit_rx.recv() {
                run_edit_job(registry, state_ref, job);
            }
        });
        for _ in 0..threads {
            let rx = Arc::clone(&query_rx);
            scope.spawn(move || {
                loop {
                    let job = {
                        let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
                        guard.recv()
                    };
                    match job {
                        Ok(job) => run_query_job(registry, state_ref, job),
                        Err(_) => break,
                    }
                }
            });
        }
        let sink = Arc::new(ConnSink::new(Box::new(writer)));
        serve_connection(
            registry,
            state_ref,
            BufReader::new(reader),
            sink,
            &edit_tx,
            &query_tx,
        );
        drop(edit_tx);
        drop(query_tx);
    });

    Ok(Served {
        requests: state.total_requests.load(Ordering::Relaxed),
    })
}

#[cfg(unix)]
#[derive(Debug)]
struct SocketGuard(PathBuf);

#[cfg(unix)]
impl Drop for SocketGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
fn bind_unix_socket(socket_path: &Path) -> Result<(std::os::unix::net::UnixListener, SocketGuard)> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};

    if let Ok(meta) = std::fs::symlink_metadata(socket_path) {
        if meta.file_type().is_socket() {
            match UnixStream::connect(socket_path) {
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                    let _ = std::fs::remove_file(socket_path);
                }
                _ => {
                    return Err(Error::new(
                        Code::ServeAddressInUse,
                        "/socket",
                        format!("socket {} is already in use", socket_path.display()),
                    ));
                }
            }
        } else {
            return Err(Error::new(
                Code::ServeAddressInUse,
                "/socket",
                format!("{} already exists", socket_path.display()),
            ));
        }
    }

    let io_err = |error: io::Error| {
        let code = if error.kind() == io::ErrorKind::AddrInUse {
            Code::ServeAddressInUse
        } else {
            Code::ProjectIo
        };
        Error::new(
            code,
            "/socket",
            format!("socket {}: {error}", socket_path.display()),
        )
    };
    let listener = UnixListener::bind(socket_path).map_err(io_err)?;
    let guard = SocketGuard(socket_path.to_path_buf());
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))
        .map_err(io_err)?;
    listener.set_nonblocking(true).map_err(io_err)?;
    Ok((listener, guard))
}

/// Serves JSON-line requests on a `0600` Unix domain socket until `stop` becomes true.
#[cfg(unix)]
pub fn serve_unix_with_stop(
    registry: &Registry,
    project_path: &Path,
    socket_path: &Path,
    threads: usize,
    stop: Arc<AtomicBool>,
) -> Result<Served> {
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    let threads = threads.clamp(1, MAX_THREADS);
    let state = ServerState::open(project_path, stop)?;
    let (listener, _socket_guard) = bind_unix_socket(socket_path)?;
    let (edit_tx, edit_rx) = mpsc::channel::<EditJob>();
    let (query_tx, query_rx) = mpsc::channel::<QueryJob>();
    let query_rx = Arc::new(Mutex::new(query_rx));
    let active_connections = Arc::new(AtomicUsize::new(0));

    std::thread::scope(|scope| {
        let state_ref = &state;
        scope.spawn(move || {
            while let Ok(job) = edit_rx.recv() {
                run_edit_job(registry, state_ref, job);
            }
        });
        for _ in 0..threads {
            let rx = Arc::clone(&query_rx);
            scope.spawn(move || {
                loop {
                    let job = {
                        let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
                        guard.recv()
                    };
                    match job {
                        Ok(job) => run_query_job(registry, state_ref, job),
                        Err(_) => break,
                    }
                }
            });
        }

        let mut conn_handles = Vec::new();
        while !state.stop.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let prev = active_connections.fetch_add(1, Ordering::AcqRel);
                    if prev >= MAX_CONNECTIONS {
                        active_connections.fetch_sub(1, Ordering::AcqRel);
                        let err = Error::new(
                            Code::ServeBusy,
                            "",
                            format!("the server already has {MAX_CONNECTIONS} connections"),
                        )
                        .hint("close another connection or retry later");
                        let mut line =
                            serde_json::to_string(&error_envelope(Value::Null, None, err))
                                .expect("error is JSON");
                        line.push('\n');
                        let _ = stream.write_all(line.as_bytes());
                        let _ = stream.flush();
                        continue;
                    }
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                    let Ok(writer_stream) = stream.try_clone() else {
                        active_connections.fetch_sub(1, Ordering::AcqRel);
                        continue;
                    };
                    let active = Arc::clone(&active_connections);
                    let edit_tx = edit_tx.clone();
                    let query_tx = query_tx.clone();
                    conn_handles.push(scope.spawn(move || {
                        let sink = Arc::new(ConnSink::new(Box::new(writer_stream)));
                        serve_connection(
                            registry,
                            state_ref,
                            BufReader::new(stream),
                            sink,
                            &edit_tx,
                            &query_tx,
                        );
                        active.fetch_sub(1, Ordering::AcqRel);
                    }));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        drop(listener);
        for handle in conn_handles {
            let _ = handle.join();
        }
        drop(edit_tx);
        drop(query_tx);
    });

    Ok(Served {
        requests: state.total_requests.load(Ordering::Relaxed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::FileLock;
    use crate::operation::QueryContext;
    use crate::project;
    use std::sync::Barrier;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "formora-core-serve-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn base_registry() -> Registry {
        let mut reg = Registry::new();
        crate::operations::register(&mut reg).unwrap();
        reg
    }

    fn init_project(reg: &Registry, dir: &Path) -> PathBuf {
        let proj = dir.join("room.formora");
        project::call(
            reg,
            "project.init",
            json!({}),
            Some(&proj),
            Options::default(),
        )
        .unwrap();
        proj
    }

    #[derive(Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    struct Empty {}

    #[derive(Serialize, JsonSchema)]
    struct Done {
        ok: bool,
    }

    /// Issue #131 AC 3: proves with a Barrier(2) that 2 queries execute simultaneously.
    #[test]
    fn two_queries_run_simultaneously_with_barrier() {
        static BARRIER: std::sync::OnceLock<Barrier> = std::sync::OnceLock::new();
        let _ = BARRIER.set(Barrier::new(2));

        fn wait_barrier(_cx: &mut QueryContext, _: Empty) -> Result<Done> {
            BARRIER.get().unwrap().wait();
            Ok(Done { ok: true })
        }

        let mut reg = base_registry();
        reg.add(
            Operation::query("test.barrier", "Wait on a two-party barrier", wait_barrier)
                .example(json!({})),
        )
        .unwrap();

        let dir = TempDir::new("barrier");
        let proj = init_project(&reg, &dir.0);
        let input = concat!(
            "{\"id\":1,\"operation\":\"test.barrier\"}\n",
            "{\"id\":2,\"operation\":\"test.barrier\"}\n",
        );
        let output = Arc::new(Mutex::new(Vec::<u8>::new()));
        struct SharedBuf(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let served = serve_io(
            &reg,
            &proj,
            4,
            input.as_bytes(),
            SharedBuf(Arc::clone(&output)),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert_eq!(served.requests, 2);
        let text = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|v| v["ok"] == true));
    }

    /// Issue #131 AC 6: 65th in-flight request returns `serve.busy` and server stays alive.
    #[cfg(unix)]
    #[test]
    fn sixty_fifth_in_flight_request_returns_serve_busy() {
        use std::os::unix::net::UnixStream;
        use std::time::Duration;

        static GATE: std::sync::OnceLock<(Mutex<bool>, Condvar)> = std::sync::OnceLock::new();
        let _ = GATE.set((Mutex::new(false), Condvar::new()));

        fn wait_gate(_cx: &mut QueryContext, _: Empty) -> Result<Done> {
            let (lock, cvar) = GATE.get().unwrap();
            let mut open = lock.lock().unwrap();
            while !*open {
                open = cvar.wait(open).unwrap();
            }
            Ok(Done { ok: true })
        }

        let mut reg = base_registry();
        reg.add(
            Operation::query("test.gate", "Wait until test gate opens", wait_gate)
                .example(json!({})),
        )
        .unwrap();

        let dir = TempDir::new("busy65");
        let proj = init_project(&reg, &dir.0);
        let (server_stream, mut client_stream) = UnixStream::pair().unwrap();
        let server_writer = server_stream.try_clone().unwrap();
        client_stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(client_stream.try_clone().unwrap());

        std::thread::scope(|scope| {
            let reg_ref = &reg;
            let proj_ref = &proj;
            let server_handle = scope.spawn(move || {
                serve_io(
                    reg_ref,
                    proj_ref,
                    4,
                    server_stream,
                    server_writer,
                    Arc::new(AtomicBool::new(false)),
                )
                .unwrap()
            });

            // Send 64 gated requests + 1 extra (65th) request.
            for i in 1..=64 {
                writeln!(client_stream, "{{\"id\":{i},\"operation\":\"test.gate\"}}").unwrap();
            }
            writeln!(
                client_stream,
                "{{\"id\":65,\"operation\":\"project.info\"}}"
            )
            .unwrap();
            client_stream.flush().unwrap();

            // The 65th request must fail immediately with serve.busy while the 64 are blocked.
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let busy: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(busy["id"], 65, "{busy}");
            assert_eq!(busy["ok"], false, "{busy}");
            assert_eq!(busy["error"]["code"], "serve.busy", "{busy}");

            // Release the gate so all 64 in-flight requests complete.
            let (lock, cvar) = GATE.get().unwrap();
            *lock.lock().unwrap() = true;
            cvar.notify_all();

            let mut ok_ids = Vec::new();
            for _ in 0..64 {
                line.clear();
                reader.read_line(&mut line).unwrap();
                let resp: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(resp["ok"], true, "{resp}");
                ok_ids.push(resp["id"].as_u64().unwrap());
            }
            ok_ids.sort_unstable();
            assert_eq!(ok_ids, (1..=64).collect::<Vec<_>>());

            // Server and connection are still alive: 66th request succeeds.
            writeln!(
                client_stream,
                "{{\"id\":66,\"operation\":\"project.info\"}}"
            )
            .unwrap();
            client_stream.flush().unwrap();
            line.clear();
            reader.read_line(&mut line).unwrap();
            let after: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(after["id"], 66);
            assert_eq!(after["ok"], true);

            drop(reader);
            drop(client_stream);
            let served = server_handle.join().unwrap();
            assert_eq!(served.requests, 66);
        });
    }

    #[test]
    fn serve_io_covers_dry_run_no_project_op_and_locked_edit() {
        let reg = base_registry();
        let dir = TempDir::new("misc");
        let proj = init_project(&reg, &dir.0);

        let _lock = FileLock::take(&proj.join(".lock")).unwrap();
        let input = concat!(
            "{\"id\":1,\"operation\":\"ops.list\",\"input\":{\"domain\":\"project\"}}\n",
            "{\"id\":2,\"operation\":\"scene.create\",\"input\":{\"id\":\"a\",\"kind\":\"cube\"},\"dry_run\":true}\n",
            "{\"id\":3,\"operation\":\"scene.create\",\"input\":{\"id\":\"a\",\"kind\":\"cube\"}}\n",
        );
        let output = Arc::new(Mutex::new(Vec::<u8>::new()));
        struct SharedBuf(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let served = serve_io(
            &reg,
            &proj,
            2,
            input.as_bytes(),
            SharedBuf(Arc::clone(&output)),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert_eq!(served.requests, 3);
        let text = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let by_id = |id: u64| lines.iter().find(|v| v["id"] == id).unwrap();
        assert_eq!(by_id(1)["ok"], true);
        assert!(by_id(1).get("revision").is_none());
        assert_eq!(by_id(2)["ok"], true);
        assert_eq!(by_id(2)["dry_run"], true);
        assert_eq!(by_id(2)["revision"], 0);
        assert_eq!(by_id(3)["ok"], false);
        assert_eq!(by_id(3)["error"]["code"], "project.locked");
    }

    #[test]
    fn serve_edge_cases_crlf_eof_reload_and_socket_io() {
        let reg = base_registry();
        let dir = TempDir::new("edges");
        let proj = init_project(&reg, &dir.0);

        // CRLF + final line without trailing newline + negative expect_revision.
        let input = "{\"id\":1,\"operation\":\"project.info\"}\r\n{\"id\":2,\"operation\":\"project.info\",\"expect_revision\":-1}";
        let output = Arc::new(Mutex::new(Vec::<u8>::new()));
        struct SharedBuf(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let served = serve_io(
            &reg,
            &proj,
            1,
            input.as_bytes(),
            SharedBuf(Arc::clone(&output)),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert_eq!(served.requests, 2);
        let text = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.iter().find(|v| v["id"] == 1).unwrap()["ok"], true);
        assert_eq!(
            lines.iter().find(|v| v["id"] == 2).unwrap()["error"]["code"],
            "input.invalid"
        );

        // Oversized line at EOF without trailing newline.
        let mut buf = Vec::new();
        let oversized = vec![b'x'; 32];
        let mut cursor = io::Cursor::new(oversized);
        assert!(matches!(
            read_bounded_line(&mut cursor, &mut buf, 16).unwrap(),
            LineRead::TooLong
        ));

        // Broken reader returns cleanly without panic.
        struct BrokenReader;
        impl Read for BrokenReader {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken"))
            }
        }
        let served = serve_io(
            &reg,
            &proj,
            1,
            BrokenReader,
            io::sink(),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert_eq!(served.requests, 0);

        // Pre-stopped server exits immediately.
        let served = serve_io(
            &reg,
            &proj,
            1,
            b"{\"id\":1,\"operation\":\"project.info\"}\n".as_slice(),
            io::sink(),
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
        assert_eq!(served.requests, 0);

        // ServerState::reload reloads cleanly.
        let state = ServerState::open(&proj, Arc::new(AtomicBool::new(false))).unwrap();
        let reloaded = state.reload().unwrap();
        assert_eq!(reloaded.scene().revision, 0);

        // Nonexistent parent directory for Unix socket -> project.io.
        #[cfg(unix)]
        {
            let err = bind_unix_socket(&dir.0.join("no-such-dir").join("s.sock")).unwrap_err();
            assert_eq!(err.code, Code::ProjectIo);
        }

        // Oversized line split across multiple small buffer fills (exercises draining path).
        let mut cursor =
            BufReader::with_capacity(4, io::Cursor::new(b"abcdefghijklmnopqrstuvwxyz\n"));
        assert!(matches!(
            read_bounded_line(&mut cursor, &mut buf, 8).unwrap(),
            LineRead::TooLong
        ));

        // Failing query returns error envelope without crashing worker.
        let bad_query = "{\"id\":9,\"operation\":\"project.info\",\"expect_revision\":99}\n";
        let out = Arc::new(Mutex::new(Vec::<u8>::new()));
        let served = serve_io(
            &reg,
            &proj,
            1,
            bad_query.as_bytes(),
            SharedBuf(Arc::clone(&out)),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert_eq!(served.requests, 1);
        let resp: Value = serde_json::from_str(
            String::from_utf8(out.lock().unwrap().clone())
                .unwrap()
                .trim(),
        )
        .unwrap();
        assert_eq!(resp["ok"], false);
        assert_eq!(resp["error"]["code"], "revision.conflict");

        // Per-connection edit sequence isolation: Conn B marking seq 1 done must NOT wake Conn A.
        let sink_a = Arc::new(ConnSink::new(Box::new(io::sink())));
        let sink_b = Arc::new(ConnSink::new(Box::new(io::sink())));
        sink_b.mark_edit_done(1);
        let (done_tx, done_rx) = mpsc::channel();
        let wait_a = Arc::clone(&sink_a);
        let waiter = std::thread::spawn(move || {
            wait_a.wait_for_edit(1);
            done_tx.send(()).unwrap();
        });
        assert!(
            done_rx
                .recv_timeout(std::time::Duration::from_millis(50))
                .is_err(),
            "Conn B edit completion must not wake Conn A query"
        );
        sink_a.mark_edit_done(1);
        done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("Conn A edit completion wakes Conn A query");
        waiter.join().unwrap();

        // run_project_query retries and returns ProjectLocked if snapshot stays replaced.
        let state = ServerState::open(&proj, Arc::new(AtomicBool::new(false))).unwrap();
        let mut reg_r = base_registry();
        reg_r
            .add(
                Operation::query(
                    "test.replaced",
                    "Mark snapshot as replaced",
                    |cx: &mut QueryContext, _: Empty| {
                        cx.folder()?.mark_replaced();
                        Ok(Done { ok: true })
                    },
                )
                .example(json!({})),
            )
            .unwrap();
        let err = run_project_query(
            &reg_r,
            &state,
            "test.replaced",
            &json!({}),
            Options::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, Code::ProjectLocked);
    }
}
