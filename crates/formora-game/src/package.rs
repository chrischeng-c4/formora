//! Game packaging, manifest/hash verification, and standalone fixed-tick execution.
//! See `docs/packaging.md`.
use crate::cook::{
    COOK_SCHEMA_VERSION, MAX_MANIFEST_BYTES, Manifest, ManifestKind, check_output_dir,
    commit_staged_output, cook_scene, host_target, runner_filename, validate_target,
};
use crate::events::EventFsmScriptSystem;
use crate::replay::{InputEvent, load_input_log, load_replay, validate_input_order};
use crate::runtime::{GameOutcome, Runtime};
use crate::spatial::validate_input_events;
use formora_core::error::{Code, Error, quoted};
use formora_core::game::{CHECKPOINT_INTERVAL, DEFAULT_TICK_RATE, MAX_TICKS, normalize_f64};
use formora_core::operation::Result;
use formora_core::project::{AssetId, load_scene_from_folder, read_asset_bytes};
use formora_core::scene::{Scene, Transform};
use formora_core::transforms::{Delta, Precision, TransformRotation};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// Maximum runner executable size accepted by `package.build` (512 MiB).
pub const MAX_RUNNER_BYTES: u64 = 512 * 1024 * 1024;

/// Summary returned by `package.build`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PackageBuildSummary {
    /// Target triple this package was built for.
    pub target: String,
    /// Output package directory path.
    pub output: String,
    /// Packaged runner filename (`"formora"` or `"formora.exe"`).
    pub runner: String,
    /// Manifest filename (`"manifest.json"`).
    pub manifest: String,
    /// Runtime version recorded in `manifest.json`.
    pub runtime_version: String,
    /// Total files listed in `manifest.json` (including runner).
    pub files: usize,
    /// Total bytes across all files listed in `manifest.json`.
    pub bytes: u64,
    /// Number of unused mesh assets pruned.
    pub pruned_meshes: usize,
    /// Number of unused materials pruned.
    pub pruned_materials: usize,
    /// Number of unused textures pruned.
    pub pruned_textures: usize,
    /// Number of unused scripts pruned.
    pub pruned_scripts: usize,
    /// Lowercase hex SHA-256 of `manifest.json`.
    pub manifest_sha256: String,
}

/// One verification problem reported by `package.verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PackageIssue {
    /// Stable error code (`"package.corrupt"` or `"package.version_mismatch"`).
    pub code: String,
    /// Relative path inside the package (or `"manifest.json"`).
    pub path: String,
    /// Human-readable description of the problem.
    pub message: String,
}

/// Check result returned by `package.verify`.
/// When `passed` is `false`, `ok` stays `true` and the CLI exits with code 2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PackageVerifyResult {
    /// True when the manifest schema, runtime version, and all file hashes passed.
    pub passed: bool,
    /// Verified directory path.
    pub dir: String,
    /// Target triple from `manifest.json`, when readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Runtime version from `manifest.json`, when readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_version: Option<String>,
    /// Number of files verified successfully.
    pub files_checked: usize,
    /// Total files listed in `manifest.json`.
    pub files_total: usize,
    /// List of problems found (empty when `passed` is `true`).
    pub issues: Vec<PackageIssue>,
}

/// Options controlling headless packaged execution (`package.run`).
#[derive(Debug, Clone)]
pub struct PackageRunOptions {
    pub ticks: u64,
    pub tick_rate: u32,
    pub seed: u64,
    pub inputs: Option<PathBuf>,
    pub render_every: Option<u64>,
}

impl Default for PackageRunOptions {
    fn default() -> Self {
        Self {
            ticks: 0,
            tick_rate: DEFAULT_TICK_RATE,
            seed: 0,
            inputs: None,
            render_every: None,
        }
    }
}

/// Summary returned by `package.run`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PackageRunSummary {
    /// Fixed tick rate in Hz.
    pub tick_rate: u32,
    /// Requested maximum ticks.
    pub ticks: u64,
    /// Completed tick count.
    pub completed_ticks: u64,
    /// Simulated time in seconds (`completed_ticks / tick_rate`).
    pub time_seconds: f64,
    /// Explicit seed used for the run.
    pub seed: u64,
    /// Number of entities simulated.
    pub entity_count: usize,
    /// Number of input events applied.
    pub input_count: u64,
    /// Number of 60-tick checkpoints computed.
    pub checkpoints: usize,
    /// Lowercase hex SHA-256 of the canonical final runtime state (matches `play.run`).
    pub state_sha256: String,
    /// End condition outcome if the run ended early.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<GameOutcome>,
    /// Paths of PNG frames written when `--render-every` was specified.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rendered: Vec<String>,
}

fn read_bounded(path: &Path, max_bytes: u64, err_path: &str, code: Code) -> Result<Vec<u8>> {
    let meta = path.symlink_metadata().map_err(|err| {
        Error::new(
            code,
            err_path,
            format!("cannot access {}: {err}", path.display()),
        )
    })?;
    if !meta.is_file() {
        return Err(Error::new(
            code,
            err_path,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.len() > max_bytes {
        return Err(Error::new(
            Code::LimitExceeded,
            err_path,
            format!(
                "{} is {} bytes, exceeding limit of {max_bytes}",
                path.display(),
                meta.len()
            ),
        ));
    }
    let file = File::open(path).map_err(|err| {
        Error::new(
            code,
            err_path,
            format!("cannot open {}: {err}", path.display()),
        )
    })?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            Error::new(
                code,
                err_path,
                format!("cannot read {}: {err}", path.display()),
            )
        })?;
    if bytes.len() as u64 > max_bytes {
        return Err(Error::new(
            Code::LimitExceeded,
            err_path,
            format!("{} exceeded limit of {max_bytes} bytes", path.display()),
        ));
    }
    Ok(bytes)
}

/// Resolves the runner executable bytes for `package.build`.
fn resolve_runner(target: &str, runner: Option<&Path>) -> Result<Vec<u8>> {
    let path = match runner {
        Some(p) => p.to_path_buf(),
        None => {
            if host_target() != Some(target) {
                return Err(Error::new(
                    Code::PackageRunnerRequired,
                    "/runner",
                    format!(
                        "target {} does not match host target {:?}; pass --runner",
                        quoted(target),
                        host_target()
                    ),
                )
                .hint("supply a prebuilt formora runner executable for the target with --runner"));
            }
            std::env::current_exe().map_err(|err| {
                Error::new(
                    Code::PackageRunnerRequired,
                    "/runner",
                    format!("cannot locate current executable: {err}"),
                )
                .hint("pass --runner explicitly")
            })?
        }
    };
    read_bounded(
        &path,
        MAX_RUNNER_BYTES,
        "/runner",
        Code::PackageRunnerRequired,
    )
}

/// Cooks `scene` and packages it with the target runner executable into `output`.
pub fn build_package(
    scene: &Scene,
    load_asset: impl Fn(&AssetId) -> Result<Arc<[u8]>>,
    target: &str,
    runner: Option<&Path>,
    output: &Path,
    overwrite: bool,
    in_project: bool,
) -> Result<PackageBuildSummary> {
    let target = validate_target(target)?;
    check_output_dir(output, overwrite, in_project)?;
    let runner_bytes = resolve_runner(target, runner)?;
    let rname = runner_filename(target);
    let cooked = cook_scene(scene, load_asset)?;
    let (manifest, manifest_sha256) = commit_staged_output(
        output,
        overwrite,
        ManifestKind::Package,
        target,
        Some((rname, &runner_bytes)),
        &cooked,
    )?;
    let total_bytes: u64 = manifest.files.iter().map(|f| f.bytes).sum();
    Ok(PackageBuildSummary {
        target: target.to_owned(),
        output: output.to_string_lossy().into_owned(),
        runner: rname.to_owned(),
        manifest: "manifest.json".to_owned(),
        runtime_version: manifest.runtime_version,
        files: manifest.files.len(),
        bytes: total_bytes,
        pruned_meshes: cooked.pruned_meshes,
        pruned_materials: cooked.pruned_materials,
        pruned_textures: cooked.pruned_textures,
        pruned_scripts: cooked.pruned_scripts,
        manifest_sha256,
    })
}

fn is_safe_relative_path(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\\') {
        return false;
    }
    let path = Path::new(rel);
    if path.is_absolute() {
        return false;
    }
    path.components().all(|c| matches!(c, Component::Normal(_)))
}

fn check_no_symlink_components(base: &Path, rel: &str) -> std::result::Result<PathBuf, String> {
    let mut cur = base.to_path_buf();
    let mut iter = Path::new(rel).components().peekable();
    while let Some(comp) = iter.next() {
        let Component::Normal(part) = comp else {
            return Err("manifest entry path is not a safe relative path".to_owned());
        };
        cur.push(part);
        let meta = cur
            .symlink_metadata()
            .map_err(|err| format!("missing or unreadable file: {err}"))?;
        if meta.file_type().is_symlink() {
            return Err("symlinks are not permitted inside a package".to_owned());
        }
        if iter.peek().is_some() && !meta.is_dir() {
            return Err("intermediate path component is not a directory".to_owned());
        }
    }
    Ok(cur)
}

fn sha256_file(
    base: &Path,
    rel: &str,
    expected_bytes: u64,
) -> std::result::Result<(u64, String), String> {
    let path = check_no_symlink_components(base, rel)?;
    let meta = path
        .symlink_metadata()
        .map_err(|err| format!("missing or unreadable file: {err}"))?;
    if !meta.is_file() {
        return Err("entry is not a regular file".to_owned());
    }
    let actual_len = meta.len();
    if actual_len != expected_bytes {
        return Err(format!(
            "byte size mismatch: expected {expected_bytes}, found {actual_len}"
        ));
    }
    let mut file = File::open(path).map_err(|err| format!("cannot open file: {err}"))?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    let mut read_total: u64 = 0;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|err| format!("read error: {err}"))?;
        if n == 0 {
            break;
        }
        read_total = read_total.saturating_add(n as u64);
        if read_total > expected_bytes {
            return Err("file grew during verification".to_owned());
        }
        hasher.update(&buf[..n]);
    }
    if read_total != expected_bytes {
        return Err(format!(
            "short read: expected {expected_bytes}, read {read_total}"
        ));
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push(hex_digit(b >> 4));
        hex.push(hex_digit(b & 0x0f));
    }
    Ok((read_total, hex))
}

fn hex_digit(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        _ => (b'a' + (n - 10)) as char,
    }
}

/// Verifies `manifest.json`, schema/runtime version compatibility, and every listed file's
/// existence, byte size, and SHA-256 digest.
pub fn verify_package(dir: &Path) -> PackageVerifyResult {
    let dir_str = dir.to_string_lossy().into_owned();
    let manifest_path = dir.join("manifest.json");
    let manifest_bytes = match read_bounded(
        &manifest_path,
        MAX_MANIFEST_BYTES,
        "/dir",
        Code::PackageCorrupt,
    ) {
        Ok(b) => b,
        Err(err) => {
            return PackageVerifyResult {
                passed: false,
                dir: dir_str,
                target: None,
                runtime_version: None,
                files_checked: 0,
                files_total: 0,
                issues: vec![PackageIssue {
                    code: Code::PackageCorrupt.as_str().to_owned(),
                    path: "manifest.json".to_owned(),
                    message: err.message,
                }],
            };
        }
    };
    let manifest: Manifest = match serde_json::from_slice(&manifest_bytes) {
        Ok(m) => m,
        Err(err) => {
            return PackageVerifyResult {
                passed: false,
                dir: dir_str,
                target: None,
                runtime_version: None,
                files_checked: 0,
                files_total: 0,
                issues: vec![PackageIssue {
                    code: Code::PackageCorrupt.as_str().to_owned(),
                    path: "manifest.json".to_owned(),
                    message: format!("invalid manifest JSON: {err}"),
                }],
            };
        }
    };

    let mut issues = Vec::new();
    let current_ver = env!("CARGO_PKG_VERSION");
    if manifest.schema_version != COOK_SCHEMA_VERSION {
        issues.push(PackageIssue {
            code: Code::PackageVersionMismatch.as_str().to_owned(),
            path: "manifest.json".to_owned(),
            message: format!(
                "manifest schema_version is {}, expected {COOK_SCHEMA_VERSION}",
                manifest.schema_version
            ),
        });
    }
    if manifest.runtime_version != current_ver {
        issues.push(PackageIssue {
            code: Code::PackageVersionMismatch.as_str().to_owned(),
            path: "manifest.json".to_owned(),
            message: format!(
                "package runtime_version is {}, running executable is {current_ver}",
                manifest.runtime_version
            ),
        });
    }

    let mut seen_paths = BTreeSet::new();
    let mut files_checked = 0usize;
    let files_total = manifest.files.len();
    for entry in &manifest.files {
        if !is_safe_relative_path(&entry.path) {
            issues.push(PackageIssue {
                code: Code::PackageCorrupt.as_str().to_owned(),
                path: entry.path.clone(),
                message: "manifest entry path is not a safe relative path".to_owned(),
            });
            continue;
        }
        if !seen_paths.insert(entry.path.clone()) {
            issues.push(PackageIssue {
                code: Code::PackageCorrupt.as_str().to_owned(),
                path: entry.path.clone(),
                message: "duplicate file entry in manifest".to_owned(),
            });
            continue;
        }
        match sha256_file(dir, &entry.path, entry.bytes) {
            Ok((_len, actual_sha)) => {
                if actual_sha != entry.sha256 {
                    issues.push(PackageIssue {
                        code: Code::PackageCorrupt.as_str().to_owned(),
                        path: entry.path.clone(),
                        message: format!(
                            "SHA-256 mismatch: expected {}, found {actual_sha}",
                            entry.sha256
                        ),
                    });
                } else {
                    files_checked += 1;
                }
            }
            Err(msg) => {
                issues.push(PackageIssue {
                    code: Code::PackageCorrupt.as_str().to_owned(),
                    path: entry.path.clone(),
                    message: msg,
                });
            }
        }
    }

    PackageVerifyResult {
        passed: issues.is_empty(),
        dir: dir_str,
        target: Some(manifest.target),
        runtime_version: Some(manifest.runtime_version),
        files_checked,
        files_total,
        issues,
    }
}

/// Resolves the package directory when `--dir` is omitted:
/// prefers `./manifest.json`, then `<exe_dir>/manifest.json`, otherwise `"."`.
pub fn resolve_package_dir(dir: Option<&str>) -> PathBuf {
    if let Some(d) = dir {
        return PathBuf::from(d);
    }
    if Path::new("manifest.json").is_file() {
        return PathBuf::from(".");
    }
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        if exe_dir.join("manifest.json").is_file() {
            return exe_dir;
        }
    }
    PathBuf::from(".")
}

fn require_valid_package(dir: &Path) -> Result<()> {
    let report = verify_package(dir);
    if report.passed {
        return Ok(());
    }
    let has_corrupt = report
        .issues
        .iter()
        .any(|i| i.code == Code::PackageCorrupt.as_str());
    let code = if has_corrupt {
        Code::PackageCorrupt
    } else {
        Code::PackageVersionMismatch
    };
    let first = &report.issues[0];
    let mut details = Map::new();
    details.insert("issues".into(), json!(report.issues));
    Err(
        Error::new(code, "/dir", format!("{}: {}", first.path, first.message))
            .hint("rebuild the package with package.build or restore the damaged files")
            .details(details),
    )
}

fn load_inputs(path: &Path) -> Result<Vec<InputEvent>> {
    match load_input_log(path) {
        Ok(events) => Ok(events),
        Err(first_err) => load_replay(path)
            .map(|replay| replay.inputs)
            .map_err(|_| first_err),
    }
}

/// Produces a world-space snapshot of `base` updated with entity transforms from `runtime`.
fn snapshot_scene(base: &Scene, runtime: &Runtime) -> Scene {
    let mut snap = base.clone();
    snap.object_context = None;
    for (id, state) in runtime.entities() {
        if let Some(entity) = snap.entities.get_mut(id) {
            let eff_scale = [
                entity.transform.scale[0] * entity.transform.delta.scale[0],
                entity.transform.scale[1] * entity.transform.delta.scale[1],
                entity.transform.scale[2] * entity.transform.delta.scale[2],
            ];
            entity.parent = None;
            entity.transform = Transform {
                translation: state.position,
                rotation: TransformRotation::Quaternion(state.rotation),
                scale: eff_scale,
                precision: Precision::default(),
                delta: Delta::default(),
            };
        }
    }
    snap
}

/// Verifies the package at `dir`, loads its cooked `project.json` and assets, runs fixed ticks,
/// and invokes `on_render_tick(snapshot_scene, completed_tick)` whenever `render_every` triggers.
pub fn run_package(
    dir: &Path,
    options: &PackageRunOptions,
    mut on_render_tick: impl FnMut(&Scene, u64) -> Result<Option<String>>,
) -> Result<PackageRunSummary> {
    if let Some(every) = options.render_every {
        if every == 0 {
            return Err(Error::new(
                Code::InputInvalid,
                "/render_every",
                "render_every must be at least 1",
            ));
        }
    }
    if options.ticks > MAX_TICKS {
        return Err(Error::new(
            Code::PlayTickLimit,
            "/ticks",
            format!("ticks {} exceeds limit of {MAX_TICKS}", options.ticks),
        ));
    }
    require_valid_package(dir)?;

    let scene = load_scene_from_folder(dir)?;
    let mut runtime = Runtime::from_scene(&scene, options.tick_rate, options.seed, options.ticks)?;
    let events = match &options.inputs {
        Some(p) => load_inputs(p)?,
        None => Vec::new(),
    };
    validate_input_order(&events, "/inputs")?;
    validate_input_events(runtime.input_map(), &events, "/inputs")?;

    let mut script_assets = BTreeMap::new();
    for (id, meta) in &scene.game.scripts {
        let asset_id: AssetId = meta
            .asset
            .parse()
            .map_err(|err: Error| Error::new(Code::PackageCorrupt, "", err.message))?;
        let bytes = read_asset_bytes(dir, &asset_id)
            .map_err(|err| Error::new(Code::PackageCorrupt, "", err.message))?;
        script_assets.insert(id.clone(), bytes);
    }

    let mut sys = EventFsmScriptSystem::from_scene(&scene, &script_assets)?;
    let use_sys = sys.has_active_components()
        || runtime.has_spatial()
        || events.iter().any(|e| e.action == "emit_event");

    let mut cursor = 0_usize;
    let mut checkpoints = 0_usize;
    let mut rendered = Vec::new();
    for _ in 0..options.ticks {
        if runtime.ended().is_some() {
            break;
        }
        let current_tick = runtime.completed_ticks();
        while cursor < events.len() && events[cursor].tick < current_tick {
            cursor += 1;
        }
        let start = cursor;
        while cursor < events.len() && events[cursor].tick == current_tick {
            cursor += 1;
        }
        let slice = &events[start..cursor];
        if use_sys {
            runtime.step_tick_with(slice, &mut sys);
        } else {
            runtime.step_tick(slice);
        }
        let completed = runtime.completed_ticks();
        if completed % CHECKPOINT_INTERVAL == 0 {
            checkpoints += 1;
        }
        if let Some(every) = options.render_every {
            if completed % every == 0 {
                let snap = snapshot_scene(&scene, &runtime);
                if let Some(path) = on_render_tick(&snap, completed)? {
                    rendered.push(path);
                }
            }
        }
    }

    let summary = runtime.summary(options.ticks, checkpoints, None);
    Ok(PackageRunSummary {
        tick_rate: summary.tick_rate,
        ticks: summary.ticks,
        completed_ticks: summary.completed_ticks,
        time_seconds: normalize_f64(summary.time_seconds),
        seed: summary.seed,
        entity_count: summary.entity_count,
        input_count: summary.input_count,
        checkpoints: summary.checkpoints,
        state_sha256: summary.final_state_sha256,
        ended: summary.ended,
        rendered,
    })
}
