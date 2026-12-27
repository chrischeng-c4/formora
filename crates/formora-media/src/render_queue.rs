//! Offline frame render queue: project snapshotting, crash-safe resume, SHA-256 verification,
//! and linear-light multi-subframe motion blur.
use crate::eval::evaluate_sequence_at_offset;
use formora_core::color_mgmt::ColorViewSettings;
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{Registry, Result};
use formora_core::project;
use formora_core::scene::{EntityKind, Scene};
use formora_core::transforms::TransformRotation;
use formora_render::cpu_raster::{RenderEngine, RenderPass, ViewSpec, build_camera, prepare_scene};
use formora_render::exr_io::{ExrChannelData, ExrLayer, MultiLayerExr, encode_multilayer_exr};
use formora_render::passes::{
    color::linear_rgba_to_display_rgba8, rasterize_aovs_cpu, validate_passes_for_engine,
};
use png::{ColorType, Encoder};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const MIN_QUEUE_SIDE: u32 = 1;
pub const MAX_QUEUE_SIDE: u32 = 8192;
pub const MIN_SAMPLES_PER_FRAME: u32 = 1;
pub const MAX_SAMPLES_PER_FRAME: u32 = 64;
pub const MAX_SHUTTER_DEGREES: f64 = 360.0;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Frame image container format stored in `<job>/frames/`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FrameFormat {
    #[default]
    Exr,
    Png,
}

impl FrameFormat {
    pub const fn ext(self) -> &'static str {
        match self {
            Self::Exr => "exr",
            Self::Png => "png",
        }
    }
}

/// Immutable job specification stored in `<job>/job.json`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RenderJob {
    pub sequence: String,
    pub source_revision: u64,
    pub fps_num: u64,
    pub fps_den: u64,
    pub frame_start: u64,
    pub frame_end: u64,
    pub width: u32,
    pub height: u32,
    pub passes: Vec<RenderPass>,
    pub format: FrameFormat,
    pub samples_per_frame: u32,
    pub shutter_degrees: f64,
    pub engine: RenderEngine,
    #[serde(default)]
    pub color_view: ColorViewSettings,
}

impl RenderJob {
    pub fn frame_filename(&self, frame: u64) -> String {
        format!("{frame:06}.{}", self.format.ext())
    }

    pub fn total_frames(&self) -> u64 {
        self.frame_end.saturating_sub(self.frame_start)
    }
}

/// Mutable resume state stored atomically in `<job>/state.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JobState {
    pub frames: BTreeMap<String, String>,
    #[serde(default)]
    pub failed: BTreeMap<String, String>,
}

/// Status summary returned by `render_queue.status`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct JobStatus {
    pub job: PathBuf,
    pub sequence: String,
    pub total_frames: u64,
    pub done_count: usize,
    pub pending_count: usize,
    pub failed_count: usize,
    pub done_frames: Vec<u64>,
    pub pending_frames: Vec<u64>,
    pub failed_frames: Vec<u64>,
}

/// Verification report returned by `render_queue.verify`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct JobVerify {
    pub job: PathBuf,
    pub passed: bool,
    pub total_frames: u64,
    pub ok_count: usize,
    pub missing_frames: Vec<u64>,
    pub bad_frames: Vec<u64>,
}

/// Run result returned by `render_queue.run`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct JobRunResult {
    pub job: PathBuf,
    pub rendered_count: usize,
    pub skipped_count: usize,
    pub rendered_frames: Vec<u64>,
    pub done_count: usize,
    pub pending_count: usize,
    pub failed_count: usize,
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn sha256_file(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(sha256_hex(&bytes))
}

fn write_atomic(target: &Path, bytes: &[u8]) -> Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "",
            format!("cannot create directory {}: {e}", parent.display()),
        )
    })?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".tmp-{}-{seq}", std::process::id());
    let tmp_path = parent.join(tmp_name);
    let mut file = File::create(&tmp_path).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "",
            format!("cannot create temp file {}: {e}", tmp_path.display()),
        )
    })?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(Error::new(
            Code::RenderFailed,
            "",
            format!("cannot write temp file {}: {e}", tmp_path.display()),
        ));
    }
    drop(file);
    fs::rename(&tmp_path, target).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        Error::new(
            Code::RenderFailed,
            "",
            format!("cannot rename temp file to {}: {e}", target.display()),
        )
    })
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    if !src.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(dst).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "",
            format!("cannot create snapshot directory {}: {e}", dst.display()),
        )
    })?;
    let entries = fs::read_dir(src).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "",
            format!("cannot read directory {}: {e}", src.display()),
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "",
                format!("cannot read directory entry: {e}"),
            )
        })?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            fs::copy(&from, &to).map_err(|e| {
                Error::new(
                    Code::RenderFailed,
                    "",
                    format!("cannot copy asset {}: {e}", from.display()),
                )
            })?;
        }
    }
    Ok(())
}

/// Validates render queue settings and snapshots the source project into `job_dir`.
#[allow(clippy::too_many_arguments)]
pub fn create_job(
    source_project: &Path,
    scene: &Scene,
    job_dir: &Path,
    sequence_id: &str,
    width: u32,
    height: u32,
    start: Option<u64>,
    end: Option<u64>,
    passes: Vec<RenderPass>,
    format: FrameFormat,
    samples_per_frame: u32,
    shutter_degrees: f64,
    engine: RenderEngine,
    overwrite: bool,
) -> Result<RenderJob> {
    if !(MIN_QUEUE_SIDE..=MAX_QUEUE_SIDE).contains(&width) {
        return Err(Error::new(
            Code::RenderQueueInvalidSetting,
            "/width",
            format!("width {width} must be in {MIN_QUEUE_SIDE}..={MAX_QUEUE_SIDE}"),
        ));
    }
    if !(MIN_QUEUE_SIDE..=MAX_QUEUE_SIDE).contains(&height) {
        return Err(Error::new(
            Code::RenderQueueInvalidSetting,
            "/height",
            format!("height {height} must be in {MIN_QUEUE_SIDE}..={MAX_QUEUE_SIDE}"),
        ));
    }
    if !(MIN_SAMPLES_PER_FRAME..=MAX_SAMPLES_PER_FRAME).contains(&samples_per_frame) {
        return Err(Error::new(
            Code::RenderQueueInvalidSetting,
            "/samples_per_frame",
            format!(
                "samples_per_frame {samples_per_frame} must be in {MIN_SAMPLES_PER_FRAME}..={MAX_SAMPLES_PER_FRAME}"
            ),
        ));
    }
    if !shutter_degrees.is_finite() || !(0.0..=MAX_SHUTTER_DEGREES).contains(&shutter_degrees) {
        return Err(Error::new(
            Code::RenderQueueInvalidSetting,
            "/shutter_degrees",
            format!(
                "shutter_degrees {shutter_degrees} must be finite and in 0.0..={MAX_SHUTTER_DEGREES}"
            ),
        ));
    }
    if passes.is_empty() {
        return Err(Error::new(
            Code::RenderQueueInvalidSetting,
            "/passes",
            "passes must contain at least one pass",
        ));
    }
    if format == FrameFormat::Png && passes.iter().any(|&p| p != RenderPass::Color) {
        return Err(Error::new(
            Code::RenderQueueUnsupportedPassFormat,
            "/format",
            "png format only supports the \"color\" pass; use exr for additional passes",
        )
        .hint("set --format exr or --passes color"));
    }
    validate_passes_for_engine(&passes, engine)?;

    let seq = scene.sequences.get(sequence_id).ok_or_else(|| {
        Error::new(
            Code::SequenceNotFound,
            "/sequence",
            format!("sequence {} does not exist", quoted(sequence_id)),
        )
        .hint("create it with sequence.create")
    })?;

    let frame_start = start.unwrap_or(0);
    let frame_end = end.unwrap_or(seq.frames);
    if frame_start >= frame_end || frame_end > seq.frames {
        return Err(Error::new(
            Code::RenderQueueInvalidSetting,
            "/start",
            format!(
                "frame range {frame_start}..{frame_end} is invalid for sequence {} (0..{})",
                quoted(sequence_id),
                seq.frames
            ),
        ));
    }

    if job_dir.exists() && !overwrite {
        return Err(Error::new(
            Code::RenderOutputExists,
            "/output",
            format!(
                "job directory {} already exists",
                quoted(&job_dir.to_string_lossy())
            ),
        )
        .hint("pass overwrite: true or choose a new output directory"));
    }
    if job_dir.exists() && overwrite {
        fs::remove_dir_all(job_dir).map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "/output",
                format!("cannot replace job directory {}: {e}", job_dir.display()),
            )
        })?;
    }

    let snapshot_dir = job_dir.join("snapshot");
    let frames_dir = job_dir.join("frames");
    fs::create_dir_all(&snapshot_dir).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("cannot create job snapshot directory: {e}"),
        )
    })?;
    fs::create_dir_all(&frames_dir).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("cannot create job frames directory: {e}"),
        )
    })?;

    // Copy project.json and immutable assets/.
    let src_doc = source_project.join("project.json");
    fs::copy(&src_doc, snapshot_dir.join("project.json")).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!(
                "cannot snapshot project.json from {}: {e}",
                src_doc.display()
            ),
        )
    })?;
    copy_dir_recursive(&source_project.join("assets"), &snapshot_dir.join("assets"))?;

    let job = RenderJob {
        sequence: sequence_id.to_owned(),
        source_revision: scene.revision,
        fps_num: seq.fps_num,
        fps_den: seq.fps_den,
        frame_start,
        frame_end,
        width,
        height,
        passes,
        format,
        samples_per_frame,
        shutter_degrees,
        engine,
        color_view: scene.color_view.clone().unwrap_or_default(),
    };

    let job_bytes = serde_json::to_vec_pretty(&job)
        .map_err(|e| Error::new(Code::RenderFailed, "", format!("cannot serialize job: {e}")))?;
    write_atomic(&job_dir.join("job.json"), &job_bytes)?;

    let state = JobState::default();
    let state_bytes = serde_json::to_vec_pretty(&state).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "",
            format!("cannot serialize state: {e}"),
        )
    })?;
    write_atomic(&job_dir.join("state.json"), &state_bytes)?;

    Ok(job)
}

pub fn load_job(job_dir: &Path) -> Result<(RenderJob, JobState)> {
    let job_path = job_dir.join("job.json");
    if !job_path.is_file() {
        return Err(Error::new(
            Code::RenderQueueNotFound,
            "/job",
            format!(
                "no render queue job found at {}",
                quoted(&job_dir.to_string_lossy())
            ),
        )
        .hint("create a job with render_queue.create"));
    }
    let job_bytes = fs::read(&job_path).map_err(|e| {
        Error::new(
            Code::RenderQueueNotFound,
            "/job",
            format!("cannot read {}: {e}", job_path.display()),
        )
    })?;
    let job: RenderJob = serde_json::from_slice(&job_bytes)
        .map_err(|e| Error::new(Code::RenderFailed, "/job", format!("corrupt job.json: {e}")))?;

    if !(MIN_QUEUE_SIDE..=MAX_QUEUE_SIDE).contains(&job.width)
        || !(MIN_QUEUE_SIDE..=MAX_QUEUE_SIDE).contains(&job.height)
    {
        return Err(Error::new(
            Code::RenderQueueInvalidSetting,
            "/job",
            format!(
                "job.json dimensions {}x{} must be in {MIN_QUEUE_SIDE}..={MAX_QUEUE_SIDE}",
                job.width, job.height
            ),
        ));
    }
    if !(MIN_SAMPLES_PER_FRAME..=MAX_SAMPLES_PER_FRAME).contains(&job.samples_per_frame) {
        return Err(Error::new(
            Code::RenderQueueInvalidSetting,
            "/job",
            format!(
                "job.json samples_per_frame {} must be in {MIN_SAMPLES_PER_FRAME}..={MAX_SAMPLES_PER_FRAME}",
                job.samples_per_frame
            ),
        ));
    }
    if !job.shutter_degrees.is_finite()
        || !(0.0..=MAX_SHUTTER_DEGREES).contains(&job.shutter_degrees)
    {
        return Err(Error::new(
            Code::RenderQueueInvalidSetting,
            "/job",
            format!(
                "job.json shutter_degrees {} must be finite and in 0.0..={MAX_SHUTTER_DEGREES}",
                job.shutter_degrees
            ),
        ));
    }
    if job.passes.is_empty() {
        return Err(Error::new(
            Code::RenderQueueInvalidSetting,
            "/job",
            "job.json passes must contain at least one pass",
        ));
    }
    if job.frame_start >= job.frame_end
        || job.total_frames() > formora_core::sequence::MAX_SEQUENCE_FRAMES
    {
        return Err(Error::new(
            Code::RenderQueueInvalidSetting,
            "/job",
            format!(
                "job.json frame range {}..{} is invalid or exceeds {} frames",
                job.frame_start,
                job.frame_end,
                formora_core::sequence::MAX_SEQUENCE_FRAMES
            ),
        ));
    }
    formora_core::sequence::validate_rate(job.fps_num, job.fps_den, "/job")
        .map_err(|e| Error::new(Code::RenderQueueInvalidSetting, "/job", e.message))?;

    let state_path = job_dir.join("state.json");
    let state: JobState = if state_path.is_file() {
        let state_bytes = fs::read(&state_path).map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "/job",
                format!("cannot read state.json: {e}"),
            )
        })?;
        serde_json::from_slice(&state_bytes).map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "/job",
                format!("corrupt state.json: {e}"),
            )
        })?
    } else {
        JobState::default()
    };

    Ok((job, state))
}

fn save_state(job_dir: &Path, state: &JobState) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(state).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "",
            format!("cannot serialize state: {e}"),
        )
    })?;
    write_atomic(&job_dir.join("state.json"), &bytes)
}

fn is_frame_valid(job_dir: &Path, job: &RenderJob, state: &JobState, frame: u64) -> bool {
    let key = format!("{frame:06}");
    let Some(expected) = state.frames.get(&key) else {
        return false;
    };
    let path = job_dir.join("frames").join(job.frame_filename(frame));
    sha256_file(&path).is_some_and(|actual| actual == *expected)
}

/// Computes current `done`, `pending`, and `failed` frame status for `job_dir`.
pub fn job_status(job_dir: &Path) -> Result<JobStatus> {
    let (job, state) = load_job(job_dir)?;
    let mut done_frames = Vec::new();
    let mut pending_frames = Vec::new();
    let mut failed_frames = Vec::new();
    for frame in job.frame_start..job.frame_end {
        let key = format!("{frame:06}");
        if state.failed.contains_key(&key) {
            failed_frames.push(frame);
        } else if is_frame_valid(job_dir, &job, &state, frame) {
            done_frames.push(frame);
        } else {
            pending_frames.push(frame);
        }
    }
    Ok(JobStatus {
        job: job_dir.to_path_buf(),
        sequence: job.sequence.clone(),
        total_frames: job.total_frames(),
        done_count: done_frames.len(),
        pending_count: pending_frames.len(),
        failed_count: failed_frames.len(),
        done_frames,
        pending_frames,
        failed_frames,
    })
}

/// Verifies every frame exists and matches its recorded SHA-256 checksum.
pub fn verify_job(job_dir: &Path) -> Result<JobVerify> {
    let (job, state) = load_job(job_dir)?;
    let mut ok_count = 0usize;
    let mut missing_frames = Vec::new();
    let mut bad_frames = Vec::new();
    for frame in job.frame_start..job.frame_end {
        let key = format!("{frame:06}");
        let path = job_dir.join("frames").join(job.frame_filename(frame));
        if !path.is_file() {
            missing_frames.push(frame);
            continue;
        }
        match state.frames.get(&key) {
            Some(expected) => match sha256_file(&path) {
                Some(actual) if actual == *expected => ok_count += 1,
                _ => bad_frames.push(frame),
            },
            None => bad_frames.push(frame),
        }
    }
    let passed = missing_frames.is_empty() && bad_frames.is_empty();
    Ok(JobVerify {
        job: job_dir.to_path_buf(),
        passed,
        total_frames: job.total_frames(),
        ok_count,
        missing_frames,
        bad_frames,
    })
}

fn mat4_to_trs(m: [[f64; 4]; 4]) -> ([f64; 3], [f64; 4], [f64; 3]) {
    let t = [m[0][3], m[1][3], m[2][3]];
    let c0 = [m[0][0], m[1][0], m[2][0]];
    let c1 = [m[0][1], m[1][1], m[2][1]];
    let c2 = [m[0][2], m[1][2], m[2][2]];
    let sx = libm::sqrt(c0[0] * c0[0] + c0[1] * c0[1] + c0[2] * c0[2]).max(1e-12);
    let sy = libm::sqrt(c1[0] * c1[0] + c1[1] * c1[1] + c1[2] * c1[2]).max(1e-12);
    let sz = libm::sqrt(c2[0] * c2[0] + c2[1] * c2[1] + c2[2] * c2[2]).max(1e-12);
    // Row-major orthonormal 3x3 rotation matrix R[r][c].
    let m00 = c0[0] / sx;
    let m10 = c0[1] / sx;
    let m20 = c0[2] / sx;
    let m01 = c1[0] / sy;
    let m11 = c1[1] / sy;
    let m21 = c1[2] / sy;
    let m02 = c2[0] / sz;
    let m12 = c2[1] / sz;
    let m22 = c2[2] / sz;

    let trace = m00 + m11 + m22;
    let (qx, qy, qz, qw) = if trace > 0.0 {
        let s = libm::sqrt(trace + 1.0) * 2.0;
        ((m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s)
    } else if m00 > m11 && m00 > m22 {
        let s = libm::sqrt(1.0 + m00 - m11 - m22) * 2.0;
        (0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s)
    } else if m11 > m22 {
        let s = libm::sqrt(1.0 + m11 - m00 - m22) * 2.0;
        ((m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s)
    } else {
        let s = libm::sqrt(1.0 + m22 - m00 - m11) * 2.0;
        ((m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s)
    };
    let len = libm::sqrt(qx * qx + qy * qy + qz * qz + qw * qw).max(1e-12);
    (t, [qx / len, qy / len, qz / len, qw / len], [sx, sy, sz])
}

fn apply_sequence_to_scene(
    base: &Scene,
    sequence_id: &str,
    frame: u64,
    sub_offset: f64,
    aspect: f64,
) -> Result<(Scene, Option<String>)> {
    let eval = evaluate_sequence_at_offset(base, sequence_id, frame, sub_offset, aspect)?;
    let mut sub = base.clone();

    // Apply evaluated action values onto entities.
    let mut touched_quat: BTreeMap<String, [Option<f64>; 4]> = BTreeMap::new();
    let mut touched_euler: BTreeMap<String, [Option<f64>; 3]> = BTreeMap::new();
    for (ptr, &val) in &eval.action_values {
        let Some(rest) = ptr.strip_prefix("/entities/") else {
            continue;
        };
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() != 3 {
            continue;
        }
        let eid = parts[0];
        let Some(entity) = sub.entities.get_mut(eid) else {
            continue;
        };
        match (parts[1], parts[2].parse::<usize>()) {
            ("translation", Ok(axis @ 0..=2)) => entity.transform.translation[axis] = val,
            ("scale", Ok(axis @ 0..=2)) => entity.transform.scale[axis] = val,
            ("rotation", Ok(comp @ 0..=3)) => {
                touched_quat.entry(eid.to_owned()).or_insert([None; 4])[comp] = Some(val);
            }
            ("rotation_euler_degrees", Ok(axis @ 0..=2)) => {
                touched_euler.entry(eid.to_owned()).or_insert([None; 3])[axis] = Some(val);
            }
            _ => {}
        }
    }
    for (eid, degs) in touched_euler {
        if let Some(entity) = sub.entities.get_mut(&eid) {
            let mut euler = [0.0_f64; 3];
            for (axis, slot) in degs.into_iter().enumerate() {
                if let Some(val) = slot {
                    euler[axis] = val;
                }
            }
            let h = std::f64::consts::PI / 360.0;
            let (sx, cx) = libm::sincos(euler[0] * h);
            let (sy, cy) = libm::sincos(euler[1] * h);
            let (sz, cz) = libm::sincos(euler[2] * h);
            let mul = |a: [f64; 4], b: [f64; 4]| -> [f64; 4] {
                [
                    a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
                    a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
                    a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
                    a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
                ]
            };
            let q = mul(
                mul([0.0, 0.0, sz, cz], [0.0, sy, 0.0, cy]),
                [sx, 0.0, 0.0, cx],
            );
            let len = libm::sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).max(1e-12);
            entity.transform.rotation =
                TransformRotation::Quaternion([q[0] / len, q[1] / len, q[2] / len, q[3] / len]);
        }
    }
    for (eid, comps) in touched_quat {
        if let Some(entity) = sub.entities.get_mut(&eid) {
            let mut q = entity.transform.rotation.quaternion().to_array();
            for (c, v) in comps.into_iter().enumerate() {
                if let Some(val) = v {
                    q[c] = val;
                }
            }
            let q_len = libm::sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]);
            if q_len.is_finite() && q_len > 1e-12 {
                entity.transform.rotation = TransformRotation::Quaternion([
                    q[0] / q_len,
                    q[1] / q_len,
                    q[2] / q_len,
                    q[3] / q_len,
                ]);
            }
        }
    }

    // Apply active camera world matrix & evaluated FOV directly so `build_camera` matches `sequence.evaluate`.
    if let (Some(cam_id), Some(world)) = (&eval.camera, eval.world_matrix) {
        if let Some(cam) = sub.entities.get_mut(cam_id) {
            let (t, q, s) = mat4_to_trs(world);
            cam.parent = None;
            cam.transform.translation = t;
            cam.transform.rotation = TransformRotation::Quaternion(q);
            cam.transform.scale = s;
            if let (
                Some(fov_deg),
                EntityKind::Camera {
                    vertical_fov_degrees,
                    ..
                },
            ) = (eval.vertical_fov_degrees, &mut cam.content)
            {
                *vertical_fov_degrees = fov_deg;
            }
        }
        sub.active_camera = Some(cam_id.clone());
    }

    Ok((sub, eval.camera))
}

fn encode_png_rgba8(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = Encoder::new(&mut out, width, height);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "",
                format!("PNG encode header failed: {e}"),
            )
        })?;
        writer.write_image_data(rgba).map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "",
                format!("PNG encode data failed: {e}"),
            )
        })?;
    }
    Ok(out)
}

fn render_frame_bytes(
    registry: &Registry,
    base_scene: &Scene,
    job: &RenderJob,
    frame: u64,
) -> Result<Vec<u8>> {
    let aspect = (job.width as f64) / (job.height as f64);
    let samples = job.samples_per_frame.max(1);
    let shutter_frac = job.shutter_degrees / 360.0;
    let pixels = (job.width as usize) * (job.height as usize);

    let mut accum: Option<MultiLayerExr> = None;

    for s in 0..samples {
        let offset = if samples == 1 || shutter_frac <= 0.0 {
            0.0
        } else {
            ((s as f64 + 0.5) / (samples as f64)) * shutter_frac
        };

        let (sub_scene, active_cam) =
            apply_sequence_to_scene(base_scene, &job.sequence, frame, offset, aspect)?;
        let evaluated = registry.evaluate(&sub_scene)?;
        let render_scene = prepare_scene(&evaluated)?;
        let view_spec = match active_cam {
            Some(id) => ViewSpec::Camera(id),
            None => match &evaluated.active_camera {
                Some(id) => ViewSpec::Camera(id.clone()),
                None => ViewSpec::Front,
            },
        };
        let camera = build_camera(
            &evaluated,
            render_scene.bounds,
            &view_spec,
            job.width,
            job.height,
            "/view",
        )?;

        // Disable real-time motion-vector blur during subframe accumulation.
        let sub_exr = if job.engine == RenderEngine::Path {
            let pt_scene = formora_render::pathtracer::PathTracerScene::from_evaluated(&evaluated)?;
            let pt_settings = formora_render::pathtracer::PathRenderSettings {
                spp: 16,
                max_bounces: 4,
                seed: frame.wrapping_mul(1_000_003).wrapping_add(u64::from(s)),
                threads: 1,
                clamp_indirect: Some(10.0),
                time_limit: None,
            };
            let pt_out = formora_render::pathtracer::render_path(
                &pt_scene,
                &camera,
                job.width,
                job.height,
                &pt_settings,
            )?;
            let mut layers = Vec::with_capacity(job.passes.len());
            for &pass in &job.passes {
                let layer = match pass {
                    RenderPass::Color => {
                        let mut r = Vec::with_capacity(pixels);
                        let mut g = Vec::with_capacity(pixels);
                        let mut b = Vec::with_capacity(pixels);
                        let mut a = Vec::with_capacity(pixels);
                        for i in 0..pixels {
                            r.push(pt_out.image.data[i * 4]);
                            g.push(pt_out.image.data[i * 4 + 1]);
                            b.push(pt_out.image.data[i * 4 + 2]);
                            a.push(pt_out.image.data[i * 4 + 3]);
                        }
                        ExrLayer {
                            name: "color".into(),
                            channels: vec![
                                ExrChannelData {
                                    name: "R".into(),
                                    data: r,
                                },
                                ExrChannelData {
                                    name: "G".into(),
                                    data: g,
                                },
                                ExrChannelData {
                                    name: "B".into(),
                                    data: b,
                                },
                                ExrChannelData {
                                    name: "A".into(),
                                    data: a,
                                },
                            ],
                        }
                    }
                    RenderPass::Depth => ExrLayer {
                        name: "depth".into(),
                        channels: vec![ExrChannelData {
                            name: "Z".into(),
                            data: pt_out.depth.clone(),
                        }],
                    },
                    RenderPass::Albedo => {
                        let alb = pt_out.aovs.albedo.as_deref().unwrap_or(&[]);
                        ExrLayer {
                            name: "albedo".into(),
                            channels: vec![
                                ExrChannelData {
                                    name: "R".into(),
                                    data: (0..pixels)
                                        .map(|i| alb.get(i).map_or(0.0, |p| p[0]))
                                        .collect(),
                                },
                                ExrChannelData {
                                    name: "G".into(),
                                    data: (0..pixels)
                                        .map(|i| alb.get(i).map_or(0.0, |p| p[1]))
                                        .collect(),
                                },
                                ExrChannelData {
                                    name: "B".into(),
                                    data: (0..pixels)
                                        .map(|i| alb.get(i).map_or(0.0, |p| p[2]))
                                        .collect(),
                                },
                            ],
                        }
                    }
                    RenderPass::Normal => {
                        let nrm = pt_out.aovs.normal.as_deref().unwrap_or(&[]);
                        ExrLayer {
                            name: "normal".into(),
                            channels: vec![
                                ExrChannelData {
                                    name: "X".into(),
                                    data: (0..pixels)
                                        .map(|i| nrm.get(i).map_or(0.0, |p| p[0]))
                                        .collect(),
                                },
                                ExrChannelData {
                                    name: "Y".into(),
                                    data: (0..pixels)
                                        .map(|i| nrm.get(i).map_or(0.0, |p| p[1]))
                                        .collect(),
                                },
                                ExrChannelData {
                                    name: "Z".into(),
                                    data: (0..pixels)
                                        .map(|i| nrm.get(i).map_or(0.0, |p| p[2]))
                                        .collect(),
                                },
                            ],
                        }
                    }
                    RenderPass::Position => ExrLayer {
                        name: "position".into(),
                        channels: vec![
                            ExrChannelData {
                                name: "X".into(),
                                data: pt_out.position.iter().map(|p| p[0]).collect(),
                            },
                            ExrChannelData {
                                name: "Y".into(),
                                data: pt_out.position.iter().map(|p| p[1]).collect(),
                            },
                            ExrChannelData {
                                name: "Z".into(),
                                data: pt_out.position.iter().map(|p| p[2]).collect(),
                            },
                        ],
                    },
                    RenderPass::Direct => ExrLayer {
                        name: "direct".into(),
                        channels: vec![
                            ExrChannelData {
                                name: "R".into(),
                                data: pt_out.direct.iter().map(|p| p[0]).collect(),
                            },
                            ExrChannelData {
                                name: "G".into(),
                                data: pt_out.direct.iter().map(|p| p[1]).collect(),
                            },
                            ExrChannelData {
                                name: "B".into(),
                                data: pt_out.direct.iter().map(|p| p[2]).collect(),
                            },
                        ],
                    },
                    RenderPass::Indirect => ExrLayer {
                        name: "indirect".into(),
                        channels: vec![
                            ExrChannelData {
                                name: "R".into(),
                                data: pt_out.indirect.iter().map(|p| p[0]).collect(),
                            },
                            ExrChannelData {
                                name: "G".into(),
                                data: pt_out.indirect.iter().map(|p| p[1]).collect(),
                            },
                            ExrChannelData {
                                name: "B".into(),
                                data: pt_out.indirect.iter().map(|p| p[2]).collect(),
                            },
                        ],
                    },
                    RenderPass::Emission => ExrLayer {
                        name: "emission".into(),
                        channels: vec![
                            ExrChannelData {
                                name: "R".into(),
                                data: pt_out.emission.iter().map(|p| p[0]).collect(),
                            },
                            ExrChannelData {
                                name: "G".into(),
                                data: pt_out.emission.iter().map(|p| p[1]).collect(),
                            },
                            ExrChannelData {
                                name: "B".into(),
                                data: pt_out.emission.iter().map(|p| p[2]).collect(),
                            },
                        ],
                    },
                    RenderPass::ObjectId => ExrLayer {
                        name: "object_id".into(),
                        channels: vec![ExrChannelData {
                            name: "ID".into(),
                            data: pt_out.object_id.iter().map(|&id| id as f32).collect(),
                        }],
                    },
                    RenderPass::Unlit | RenderPass::Wireframe => {
                        return Err(Error::new(
                            Code::RenderPassUnsupported,
                            "/passes",
                            format!("pass \"{}\" is not supported by path engine", pass.as_str()),
                        ));
                    }
                };
                layers.push(layer);
            }
            MultiLayerExr {
                width: job.width,
                height: job.height,
                layers,
            }
        } else {
            rasterize_aovs_cpu(&render_scene, &camera, job.width, job.height, &job.passes).0
        };

        match &mut accum {
            None => accum = Some(sub_exr),
            Some(acc) => {
                for (acc_layer, sub_layer) in acc.layers.iter_mut().zip(sub_exr.layers.iter()) {
                    // Keep discrete object IDs from first sample without averaging.
                    if acc_layer.name == "object_id" {
                        continue;
                    }
                    for (acc_ch, sub_ch) in
                        acc_layer.channels.iter_mut().zip(sub_layer.channels.iter())
                    {
                        for (dst, &src) in acc_ch.data.iter_mut().zip(sub_ch.data.iter()) {
                            *dst += src;
                        }
                    }
                }
            }
        }
    }

    let mut exr =
        accum.ok_or_else(|| Error::new(Code::RenderFailed, "", "no subframes rendered"))?;
    if samples > 1 {
        let inv = 1.0 / (samples as f32);
        for layer in &mut exr.layers {
            if layer.name == "object_id" {
                continue;
            }
            for ch in &mut layer.channels {
                for v in &mut ch.data {
                    *v *= inv;
                }
            }
        }
    }

    match job.format {
        FrameFormat::Exr => encode_multilayer_exr(&exr),
        FrameFormat::Png => {
            let color_layer: &ExrLayer =
                exr.layers
                    .iter()
                    .find(|l| l.name == "color")
                    .ok_or_else(|| {
                        Error::new(Code::RenderFailed, "", "missing color layer for PNG output")
                    })?;
            let get_ch = |name: &str| -> Option<&ExrChannelData> {
                color_layer.channels.iter().find(|c| c.name == name)
            };
            let (Some(r), Some(g), Some(b), Some(a)) =
                (get_ch("R"), get_ch("G"), get_ch("B"), get_ch("A"))
            else {
                return Err(Error::new(
                    Code::RenderFailed,
                    "",
                    "color layer missing R/G/B/A channels",
                ));
            };
            let mut rgba_lin = vec![0.0_f32; pixels * 4];
            for i in 0..pixels {
                rgba_lin[i * 4] = r.data[i];
                rgba_lin[i * 4 + 1] = g.data[i];
                rgba_lin[i * 4 + 2] = b.data[i];
                rgba_lin[i * 4 + 3] = a.data[i];
            }
            let rgba8 = linear_rgba_to_display_rgba8(&rgba_lin, &job.color_view);
            encode_png_rgba8(job.width, job.height, &rgba8)
        }
    }
}

/// Renders pending or hash-mismatched frames of `job_dir`, optionally bounded by `max_frames`.
pub fn run_job(
    registry: &Registry,
    job_dir: &Path,
    max_frames: Option<usize>,
) -> Result<JobRunResult> {
    let (job, mut state) = load_job(job_dir)?;

    if job.engine == RenderEngine::Gpu {
        return Err(Error::new(
            Code::RenderNoAdapter,
            "/engine",
            "no GPU adapter is available in this build for render_queue.run",
        )
        .hint("create the job with --engine cpu or --engine auto"));
    }

    let snapshot_dir = job_dir.join("snapshot");
    let (_, base_scene) = project::read(&snapshot_dir, |s| Ok(s.clone()))?;

    let frames_dir = job_dir.join("frames");
    fs::create_dir_all(&frames_dir).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/job",
            format!(
                "cannot create frames directory {}: {e}",
                frames_dir.display()
            ),
        )
    })?;

    let mut rendered_frames = Vec::new();
    let mut skipped_count = 0usize;
    let limit = max_frames.unwrap_or(usize::MAX);

    for frame in job.frame_start..job.frame_end {
        if is_frame_valid(job_dir, &job, &state, frame) {
            skipped_count += 1;
            continue;
        }
        if rendered_frames.len() >= limit {
            continue;
        }
        let key = format!("{frame:06}");
        match render_frame_bytes(registry, &base_scene, &job, frame) {
            Ok(bytes) => {
                let hash = sha256_hex(&bytes);
                let frame_path = frames_dir.join(job.frame_filename(frame));
                write_atomic(&frame_path, &bytes)?;
                state.frames.insert(key.clone(), hash);
                state.failed.remove(&key);
                save_state(job_dir, &state)?;
                rendered_frames.push(frame);
            }
            Err(err) => {
                state.failed.insert(key, err.message.clone());
                save_state(job_dir, &state)?;
                return Err(err);
            }
        }
    }

    let status = job_status(job_dir)?;
    Ok(JobRunResult {
        job: job_dir.to_path_buf(),
        rendered_count: rendered_frames.len(),
        skipped_count,
        rendered_frames,
        done_count: status.done_count,
        pending_count: status.pending_count,
        failed_count: status.failed_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regression_347_load_job_rejects_out_of_range_job_json() {
        let dir = std::env::temp_dir().join(format!(
            "formora-rq-reg347-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let bad_cases = [
            serde_json::json!({
                "sequence": "main", "source_revision": 1, "fps_num": 24, "fps_den": 1,
                "frame_start": 0, "frame_end": u64::MAX, "width": 32, "height": 32,
                "passes": ["color"], "format": "png", "samples_per_frame": 1,
                "shutter_degrees": 180.0, "engine": "cpu"
            }),
            serde_json::json!({
                "sequence": "main", "source_revision": 1, "fps_num": 24, "fps_den": 1,
                "frame_start": 0, "frame_end": 1, "width": 1_000_000, "height": 32,
                "passes": ["color"], "format": "png", "samples_per_frame": 1,
                "shutter_degrees": 180.0, "engine": "cpu"
            }),
            serde_json::json!({
                "sequence": "main", "source_revision": 1, "fps_num": 24, "fps_den": 1,
                "frame_start": 0, "frame_end": 1, "width": 32, "height": 32,
                "passes": ["color"], "format": "png", "samples_per_frame": 999,
                "shutter_degrees": 180.0, "engine": "cpu"
            }),
        ];
        for case in bad_cases {
            fs::write(dir.join("job.json"), serde_json::to_vec(&case).unwrap()).unwrap();
            let err = load_job(&dir).unwrap_err();
            assert_eq!(err.code, Code::RenderQueueInvalidSetting);
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
