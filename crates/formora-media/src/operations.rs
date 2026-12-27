//! Operations registered by `formora-media`.
//! See `docs/sequence.md`.
use crate::avi::{
    MAX_AVI_BYTES, VideoCodec, VideoProbe, decode_png_rgb8, decode_video_frame, demux_avi,
    encode_pcm_s16le_wav, encode_png_rgb8, encode_video_frame, mux_avi, probe_avi,
};
use crate::eval::{SequenceEvaluation, evaluate_sequence};
use crate::render_queue::{
    FrameFormat, JobRunResult, JobStatus, JobVerify, RenderJob, create_job, job_status, run_job,
    verify_job,
};
use formora_audio::wav::read_wav_file;
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::{EntityKind, Scene, check_new_id};
use formora_core::sequence::{
    ActionBinding, CameraCut, CameraRigDoc, CameraShake, MAX_SEQUENCE_FRAMES, SequenceDoc,
    SequenceShot, validate_frames, validate_path_points, validate_rate, validate_shake,
};
use formora_render::cpu_raster::{RenderEngine, RenderPass};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_ASPECT: f64 = 16.0 / 9.0;

/// Calls [`Registry::add`] for each media/sequence operation.
pub fn register(registry: &mut Registry) -> std::result::Result<(), RegistrationError> {
    let cam_a = || ("scene.create", json!({"id": "cam_a", "kind": "camera"}));
    let cam_b = || ("scene.create", json!({"id": "cam_b", "kind": "camera"}));
    let cube = || ("scene.create", json!({"id": "cube", "kind": "cube"}));
    let seq_main = || {
        (
            "sequence.create",
            json!({"id": "main", "fps_num": 24, "fps_den": 1, "frames": 96}),
        )
    };
    let seq_intro = || {
        (
            "sequence.create",
            json!({"id": "intro", "fps_num": 24, "fps_den": 1, "frames": 96}),
        )
    };
    let cuts = || {
        (
            "sequence.set_cuts",
            json!({"sequence": "main", "cuts": [{"frame": 0, "camera": "cam_a"}, {"frame": 48, "camera": "cam_b"}]}),
        )
    };
    let action = || {
        (
            "anim.action_create",
            json!({"action": "cam_move", "fps": 24, "start": 0, "end": 1, "loop": false}),
        )
    };

    for operation in [
        Operation::edit(
            "sequence.create",
            "Create a timeline sequence with rational frame rate and frame count",
            sequence_create,
        )
        .example(json!({"id": "main", "fps_num": 24, "fps_den": 1, "frames": 96})),
        Operation::edit(
            "sequence.set_cuts",
            "Replace all camera cuts on a sequence (sorted by frame)",
            sequence_set_cuts,
        )
        .example_after(
            [cam_a(), cam_b(), seq_main()],
            json!({"sequence": "main", "cuts": [{"frame": 0, "camera": "cam_a"}, {"frame": 48, "camera": "cam_b"}]}),
        ),
        Operation::edit(
            "sequence.bind_action",
            "Bind an animation action onto a sequence starting at a frame",
            sequence_bind_action,
        )
        .example_after(
            [cam_a(), action(), seq_main()],
            json!({"sequence": "main", "action": "cam_move", "at": 0}),
        ),
        Operation::edit(
            "sequence.add_shot",
            "Place a sub-sequence shot clip onto a parent sequence (1 level max)",
            sequence_add_shot,
        )
        .example_after(
            [seq_main(), seq_intro()],
            json!({"sequence": "main", "source": "intro", "at": 0, "source_start": 0, "frames": 48}),
        ),
        Operation::edit(
            "camera.set_rig",
            "Set path follow, look-at target, and deterministic shake for a camera in a sequence",
            camera_set_rig,
        )
        .example_after(
            [cube(), cam_b(), seq_main()],
            json!({
                "sequence": "main",
                "camera": "cam_b",
                "look_at": "cube",
                "shake": {"amplitude_m": 0.02, "frequency_hz": 2.0, "seed": 7}
            }),
        ),
        Operation::query(
            "sequence.evaluate",
            "Evaluate active camera, transform matrix, lens FOV, and bound actions at a frame",
            sequence_evaluate,
        )
        .example_after(
            [cam_a(), cam_b(), seq_main(), cuts()],
            json!({"sequence": "main", "frame": 0}),
        ),
        Operation::external(
            "render_queue.create",
            "Snapshot project revision and create an offline render queue job folder",
            render_queue_create,
        )
        .example_after(
            [cube(), cam_a(), seq_main(), ("sequence.set_cuts", json!({"sequence": "main", "cuts": [{"frame": 0, "camera": "cam_a"}]}))],
            json!({"sequence": "main", "output": "rq_job", "width": 32, "height": 18, "start": 0, "end": 2, "format": "exr"}),
        ),
        Operation::external(
            "render_queue.run",
            "Render pending or hash-mismatched frames of a render queue job",
            render_queue_run,
        )
        .without_project()
        .example(json!({"job": "video/job"})),
        Operation::query(
            "render_queue.status",
            "Report done, pending, and failed frames of a render queue job",
            render_queue_status,
        )
        .without_project()
        .example(json!({"job": "video/job"})),
        Operation::query(
            "render_queue.verify",
            "Verify every rendered frame matches its recorded SHA-256 (exit 2 on mismatch)",
            render_queue_verify,
        )
        .without_project()
        .example(json!({"job": "video/job"})),
        Operation::external(
            "video.encode",
            "Encode a frame sequence directory and optional WAV audio into an AVI video",
            video_encode,
        )
        .without_project()
        .example(json!({"dir": "video/frames", "fps_num": 24, "fps_den": 1, "codec": "png", "output": "sample_out.avi"})),
        Operation::query(
            "video.probe",
            "Probe container, codec, dimensions, frame count, FPS, duration, and audio metadata",
            video_probe,
        )
        .without_project()
        .example(json!({"file": "video/sample.avi"})),
        Operation::external(
            "video.extract_frames",
            "Extract PNG frames and optional audio.wav from an AVI video file",
            video_extract_frames,
        )
        .without_project()
        .example(json!({"file": "video/sample.avi", "output": "video_frames_out"})),
    ] {
        registry.add(operation)?;
    }
    crate::composite::operations::register(registry)?;
    crate::tracking::operations::register(registry)?;
    crate::mask::operations::register(registry)?;
    crate::edit::operations::register(registry)?;
    Ok(())
}

fn require_camera(scene: &Scene, path: &str, id: &str) -> Result<()> {
    match scene.entities.get(id).map(|e| &e.content) {
        Some(EntityKind::Camera { .. }) => Ok(()),
        Some(_) => Err(Error::new(
            Code::CameraNotFound,
            path,
            format!("entity {} is not a camera", quoted(id)),
        )
        .hint("create a camera entity with scene.create --kind camera")),
        None => Err(Error::new(
            Code::CameraNotFound,
            path,
            format!("camera entity {} does not exist", quoted(id)),
        )
        .hint("create a camera entity with scene.create --kind camera")),
    }
}

fn require_sequence<'a>(scene: &'a Scene, path: &str, id: &str) -> Result<&'a SequenceDoc> {
    scene.sequences.get(id).ok_or_else(|| {
        Error::new(
            Code::SequenceNotFound,
            path,
            format!("sequence {} does not exist", quoted(id)),
        )
        .hint("create it with sequence.create")
    })
}

// ---- sequence.create ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SequenceCreateInput {
    /// New sequence ID: 1 to 128 of A-Z a-z 0-9 _ -.
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Rational frame rate numerator (>= 1, e.g. 24 or 30000).
    fps_num: u64,
    /// Rational frame rate denominator (>= 1, e.g. 1 or 1001).
    fps_den: u64,
    /// Total number of frames in the sequence (1..=1000000).
    frames: u64,
}

#[derive(Serialize, JsonSchema)]
struct SequenceIdResult {
    /// The sequence ID.
    id: String,
}

fn sequence_create(cx: &mut EditContext, input: SequenceCreateInput) -> Result<SequenceIdResult> {
    check_new_id("/id", &input.id)?;
    validate_rate(input.fps_num, input.fps_den, "/fps_num")?;
    validate_frames(input.frames, "/frames")?;
    let scene = cx.scene_mut();
    if scene.sequences.contains_key(&input.id) {
        return Err(Error::new(
            Code::SequenceAlreadyExists,
            "/id",
            format!("sequence {} already exists", quoted(&input.id)),
        )
        .hint("choose a different sequence ID"));
    }
    scene.sequences.insert(
        input.id.clone(),
        SequenceDoc {
            fps_num: input.fps_num,
            fps_den: input.fps_den,
            frames: input.frames,
            cuts: Vec::new(),
            action_bindings: Vec::new(),
            shots: Vec::new(),
            camera_rigs: BTreeMap::new(),
        },
    );
    Ok(SequenceIdResult { id: input.id })
}

// ---- sequence.set_cuts ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetCutsInput {
    /// Existing sequence ID.
    sequence: String,
    /// Complete list of camera cuts; sorted ascending by frame.
    cuts: Vec<CameraCut>,
}

#[derive(Serialize, JsonSchema)]
struct SetCutsResult {
    /// The sequence ID.
    sequence: String,
    /// Cuts stored on the sequence in ascending frame order.
    cuts: Vec<CameraCut>,
}

fn sequence_set_cuts(cx: &mut EditContext, input: SetCutsInput) -> Result<SetCutsResult> {
    let scene = cx.scene();
    let seq = require_sequence(scene, "/sequence", &input.sequence)?;
    let mut sorted = input.cuts;
    sorted.sort_by_key(|c| c.frame);

    for pair in sorted.windows(2) {
        if pair[0].frame == pair[1].frame {
            return Err(Error::new(
                Code::SequenceDuplicateCut,
                "/cuts",
                format!("duplicate camera cut at frame {}", pair[0].frame),
            )
            .hint("keep at most one camera cut per frame"));
        }
    }
    for (i, cut) in sorted.iter().enumerate() {
        if cut.frame >= seq.frames {
            return Err(Error::new(
                Code::SequenceInvalidRange,
                format!("/cuts/{i}/frame"),
                format!(
                    "cut frame {} is outside sequence {} range 0..{}",
                    cut.frame,
                    quoted(&input.sequence),
                    seq.frames
                ),
            )
            .hint("use a frame strictly less than the sequence length"));
        }
        require_camera(scene, &format!("/cuts/{i}/camera"), &cut.camera)?;
    }

    let scene_mut = cx.scene_mut();
    if let Some(target_seq) = scene_mut.sequences.get_mut(&input.sequence) {
        target_seq.cuts = sorted.clone();
    }
    Ok(SetCutsResult {
        sequence: input.sequence,
        cuts: sorted,
    })
}

// ---- sequence.bind_action ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BindActionInput {
    /// Existing sequence ID.
    sequence: String,
    /// Existing animation action ID.
    action: String,
    /// Zero-based start frame on the sequence timeline.
    at: u64,
    /// Optional entity ID to remap entity-targeted channels onto.
    #[serde(default)]
    target: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct BindActionResult {
    /// The sequence ID.
    sequence: String,
    /// Bound action ID.
    action: String,
    /// Start frame.
    at: u64,
    /// Optional remapped target entity ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
}

fn sequence_bind_action(cx: &mut EditContext, input: BindActionInput) -> Result<BindActionResult> {
    let scene = cx.scene();
    let seq = require_sequence(scene, "/sequence", &input.sequence)?;
    if input.at >= seq.frames {
        return Err(Error::new(
            Code::SequenceInvalidRange,
            "/at",
            format!(
                "action start frame {} is outside sequence {} range 0..{}",
                input.at,
                quoted(&input.sequence),
                seq.frames
            ),
        )
        .hint("use a start frame strictly less than the sequence length"));
    }
    if !scene.actions.contains_key(&input.action) {
        return Err(Error::new(
            Code::AnimActionNotFound,
            "/action",
            format!("action {} does not exist", quoted(&input.action)),
        )
        .hint("create it with anim.action_create"));
    }
    if let Some(target) = &input.target {
        if !scene.entities.contains_key(target) {
            return Err(Error::new(
                Code::EntityNotFound,
                "/target",
                format!("entity {} does not exist", quoted(target)),
            )
            .hint("create the target entity before binding"));
        }
    }

    let binding = ActionBinding {
        action: input.action.clone(),
        at: input.at,
        target: input.target.clone(),
    };
    let scene_mut = cx.scene_mut();
    if let Some(target_seq) = scene_mut.sequences.get_mut(&input.sequence) {
        target_seq.action_bindings.retain(|b| {
            !(b.action == binding.action && b.at == binding.at && b.target == binding.target)
        });
        target_seq.action_bindings.push(binding);
        target_seq.action_bindings.sort_by(|a, b| {
            a.at.cmp(&b.at)
                .then_with(|| a.action.cmp(&b.action))
                .then_with(|| a.target.cmp(&b.target))
        });
    }
    Ok(BindActionResult {
        sequence: input.sequence,
        action: input.action,
        at: input.at,
        target: input.target,
    })
}

// ---- sequence.add_shot ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AddShotInput {
    /// Parent sequence ID.
    sequence: String,
    /// Child source sequence ID (must contain no shots of its own).
    source: String,
    /// Zero-based start frame on the parent sequence.
    at: u64,
    /// Zero-based start frame inside the source sequence.
    source_start: u64,
    /// Number of frames in the shot clip (>= 1).
    frames: u64,
}

#[derive(Serialize, JsonSchema)]
struct AddShotResult {
    /// Parent sequence ID.
    sequence: String,
    /// Added shot clip.
    shot: SequenceShot,
}

fn sequence_add_shot(cx: &mut EditContext, input: AddShotInput) -> Result<AddShotResult> {
    let scene = cx.scene();
    let parent_seq = require_sequence(scene, "/sequence", &input.sequence)?;
    let source_seq = require_sequence(scene, "/source", &input.source)?;

    if input.sequence == input.source {
        return Err(Error::new(
            Code::SequenceNestingTooDeep,
            "/source",
            format!(
                "sequence {} cannot reference itself as a shot",
                quoted(&input.sequence)
            ),
        )
        .hint("reference a different flat sequence with no shots"));
    }
    if !source_seq.shots.is_empty() {
        return Err(Error::new(
            Code::SequenceNestingTooDeep,
            "/source",
            format!(
                "source sequence {} already contains shots; maximum nesting depth is 1",
                quoted(&input.source)
            ),
        )
        .hint("flatten sub-sequence shots so nesting depth stays at most 1"));
    }
    let already_child = scene
        .sequences
        .values()
        .any(|seq| seq.shots.iter().any(|s| s.source == input.sequence));
    if already_child {
        return Err(Error::new(
            Code::SequenceNestingTooDeep,
            "/sequence",
            format!(
                "sequence {} is already used as a child shot; maximum nesting depth is 1",
                quoted(&input.sequence)
            ),
        )
        .hint("add shots only to top-level sequences"));
    }

    if input.frames == 0 || input.frames > MAX_SEQUENCE_FRAMES {
        return Err(Error::new(
            Code::SequenceInvalidRange,
            "/frames",
            format!(
                "shot frames must be between 1 and {MAX_SEQUENCE_FRAMES}, got {}",
                input.frames
            ),
        ));
    }
    let end = input.at.checked_add(input.frames).ok_or_else(|| {
        Error::new(
            Code::SequenceInvalidRange,
            "/frames",
            "shot range overflowed u64",
        )
    })?;
    if end > parent_seq.frames {
        return Err(Error::new(
            Code::SequenceInvalidRange,
            "/frames",
            format!(
                "shot range {}..{end} exceeds parent sequence {} length {}",
                input.at,
                quoted(&input.sequence),
                parent_seq.frames
            ),
        ));
    }
    let src_end = input
        .source_start
        .checked_add(input.frames)
        .ok_or_else(|| {
            Error::new(
                Code::SequenceInvalidRange,
                "/source_start",
                "shot source range overflowed u64",
            )
        })?;
    if src_end > source_seq.frames {
        return Err(Error::new(
            Code::SequenceInvalidRange,
            "/source_start",
            format!(
                "shot source range {}..{src_end} exceeds source sequence {} length {}",
                input.source_start,
                quoted(&input.source),
                source_seq.frames
            ),
        ));
    }

    let shot = SequenceShot {
        source: input.source,
        at: input.at,
        source_start: input.source_start,
        frames: input.frames,
    };
    let scene_mut = cx.scene_mut();
    if let Some(target_seq) = scene_mut.sequences.get_mut(&input.sequence) {
        target_seq.shots.push(shot.clone());
        target_seq.shots.sort_by(|a, b| {
            a.at.cmp(&b.at)
                .then_with(|| a.source.cmp(&b.source))
                .then_with(|| a.source_start.cmp(&b.source_start))
        });
    }
    Ok(AddShotResult {
        sequence: input.sequence,
        shot,
    })
}

// ---- camera.set_rig ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetCameraRigInput {
    /// Existing sequence ID.
    sequence: String,
    /// Camera entity ID to rig.
    camera: String,
    /// Optional path identifier paired with `path_points`.
    #[serde(default)]
    follow_path: Option<String>,
    /// Optional inline polyline path control points `[x, y, z]` in metres (0 or >= 2 points).
    #[serde(default)]
    path_points: Option<Vec<[f64; 3]>>,
    /// Optional entity ID for the camera to look at (aligns local `-Z` toward target).
    #[serde(default)]
    look_at: Option<String>,
    /// Optional deterministic procedural shake.
    #[serde(default)]
    shake: Option<CameraShake>,
}

#[derive(Serialize, JsonSchema)]
struct SetCameraRigResult {
    /// Sequence ID.
    sequence: String,
    /// Camera entity ID.
    camera: String,
    /// Stored rig configuration.
    rig: CameraRigDoc,
}

fn camera_set_rig(cx: &mut EditContext, input: SetCameraRigInput) -> Result<SetCameraRigResult> {
    let scene = cx.scene();
    require_sequence(scene, "/sequence", &input.sequence)?;
    require_camera(scene, "/camera", &input.camera)?;
    if let Some(look_at) = &input.look_at {
        if !scene.entities.contains_key(look_at) {
            return Err(Error::new(
                Code::EntityNotFound,
                "/look_at",
                format!("look_at entity {} does not exist", quoted(look_at)),
            )
            .hint("create the look_at entity before setting the rig"));
        }
    }
    let path_points = input.path_points.unwrap_or_default();
    validate_path_points(&path_points, "/path_points")?;
    if input.follow_path.is_some() && path_points.is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "/path_points",
            "follow_path requires at least 2 finite coordinates in path_points",
        )
        .hint("pass path_points with at least two [x, y, z] positions"));
    }
    if let Some(shake) = &input.shake {
        validate_shake(shake, "/shake")?;
    }

    let rig = CameraRigDoc {
        follow_path: input.follow_path,
        path_points,
        look_at: input.look_at,
        shake: input.shake,
    };
    let scene_mut = cx.scene_mut();
    if let Some(target_seq) = scene_mut.sequences.get_mut(&input.sequence) {
        target_seq
            .camera_rigs
            .insert(input.camera.clone(), rig.clone());
    }
    Ok(SetCameraRigResult {
        sequence: input.sequence,
        camera: input.camera,
        rig,
    })
}

// ---- sequence.evaluate ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EvaluateInput {
    /// Existing sequence ID.
    sequence: String,
    /// Zero-based integer frame index.
    frame: u64,
    /// Optional explicit aspect ratio (`width / height`, finite, `> 0.0`). Defaults to `16 / 9`.
    #[serde(default)]
    aspect: Option<f64>,
    /// Optional frame width in pixels (must be passed together with `height`).
    #[serde(default)]
    width: Option<u32>,
    /// Optional frame height in pixels (must be passed together with `width`).
    #[serde(default)]
    height: Option<u32>,
}

fn sequence_evaluate(cx: &mut QueryContext, input: EvaluateInput) -> Result<SequenceEvaluation> {
    let aspect = match (input.aspect, input.width, input.height) {
        (Some(_), Some(_), _) | (Some(_), _, Some(_)) => {
            return Err(Error::new(
                Code::InputInvalid,
                "/aspect",
                "specify either aspect or width/height, not both",
            ));
        }
        (Some(a), None, None) => a,
        (None, Some(w), Some(h)) => {
            if w == 0 || h == 0 {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/width",
                    "width and height must both be > 0",
                ));
            }
            w as f64 / h as f64
        }
        (None, Some(_), None) | (None, None, Some(_)) => {
            return Err(Error::new(
                Code::InputInvalid,
                "/height",
                "width and height must be provided together",
            ));
        }
        (None, None, None) => DEFAULT_ASPECT,
    };
    evaluate_sequence(cx.scene()?, &input.sequence, input.frame, aspect)
}

// ---- render_queue.* ----

fn default_rq_passes() -> Vec<RenderPass> {
    vec![RenderPass::Color]
}

fn default_samples_per_frame() -> u32 {
    1
}

fn default_shutter_degrees() -> f64 {
    180.0
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderQueueCreateInput {
    /// Existing sequence ID to render.
    sequence: String,
    /// New job folder path.
    #[serde(alias = "out")]
    output: PathBuf,
    /// Frame width in pixels (`1..=8192`).
    width: u32,
    /// Frame height in pixels (`1..=8192`).
    height: u32,
    /// Inclusive zero-based start frame (default `0`).
    #[serde(default)]
    start: Option<u64>,
    /// Exclusive end frame (default `sequence.frames`).
    #[serde(default)]
    end: Option<u64>,
    /// Render passes to output (default `["color"]`).
    #[serde(default = "default_rq_passes")]
    passes: Vec<RenderPass>,
    /// Frame container format (`exr` or `png`, default `exr`).
    #[serde(default)]
    format: FrameFormat,
    /// Sub-frame samples per frame for linear-light motion blur (`1..=64`, default `1`).
    #[serde(default = "default_samples_per_frame")]
    samples_per_frame: u32,
    /// Shutter angle in degrees (`0.0..=360.0`, default `180.0`).
    #[serde(default = "default_shutter_degrees")]
    shutter_degrees: f64,
    /// Rendering backend (`cpu`, `gpu`, `auto`, or `path`).
    #[serde(default)]
    engine: RenderEngine,
    /// Replace an existing job folder.
    #[serde(default)]
    overwrite: bool,
}

fn render_queue_create(
    cx: &mut ExternalContext,
    input: RenderQueueCreateInput,
) -> Result<RenderJob> {
    let scene = cx.scene()?;
    let project_path = cx.project_path().ok_or_else(|| {
        Error::new(
            Code::ProjectRequired,
            "",
            "render_queue.create requires a saved project folder",
        )
    })?;
    if cx.is_in_project(&input.output) {
        return Err(Error::new(
            Code::RenderQueueInvalidSetting,
            "/output",
            "render queue job directory must be outside the source project folder",
        ));
    }
    create_job(
        project_path,
        scene,
        &input.output,
        &input.sequence,
        input.width,
        input.height,
        input.start,
        input.end,
        input.passes,
        input.format,
        input.samples_per_frame,
        input.shutter_degrees,
        input.engine,
        input.overwrite,
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderQueueRunInput {
    /// Existing render queue job folder.
    job: PathBuf,
    /// Optional upper bound on frames rendered during this call.
    #[serde(default)]
    max_frames: Option<usize>,
}

fn render_queue_run(cx: &mut ExternalContext, input: RenderQueueRunInput) -> Result<JobRunResult> {
    run_job(cx.registry(), &input.job, input.max_frames)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RenderQueueJobInput {
    /// Existing render queue job folder.
    job: PathBuf,
}

fn render_queue_status(_cx: &mut QueryContext, input: RenderQueueJobInput) -> Result<JobStatus> {
    job_status(&input.job)
}

fn render_queue_verify(_cx: &mut QueryContext, input: RenderQueueJobInput) -> Result<JobVerify> {
    verify_job(&input.job)
}

// ---- video.* ----

fn default_jpeg_quality() -> u8 {
    90
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct VideoEncodeInput {
    /// Directory containing sorted PNG frames (`000000.png`, ...).
    dir: PathBuf,
    /// Rational frame rate numerator (`>= 1`).
    fps_num: u64,
    /// Rational frame rate denominator (`>= 1`).
    fps_den: u64,
    /// Optional WAV audio file to mux as PCM `s16le`.
    #[serde(default)]
    audio: Option<PathBuf>,
    /// Video codec (`mjpeg` or `png`, default `mjpeg`).
    #[serde(default = "default_codec_name")]
    codec: String,
    /// JPEG quality (`1..=100`, default `90`, used for `mjpeg`).
    #[serde(default = "default_jpeg_quality")]
    quality: u8,
    /// Output `.avi` file path.
    output: PathBuf,
    /// Replace an existing output file.
    #[serde(default)]
    overwrite: bool,
}

fn default_codec_name() -> String {
    "mjpeg".into()
}

#[derive(Serialize, JsonSchema)]
struct VideoEncodeResult {
    output: PathBuf,
    bytes: u64,
    codec: String,
    width: u32,
    height: u32,
    frames: u64,
    fps_num: u64,
    fps_den: u64,
    has_audio: bool,
}

fn parse_codec(name: &str) -> Result<VideoCodec> {
    match name {
        "mjpeg" => Ok(VideoCodec::Mjpeg),
        "png" => Ok(VideoCodec::Png),
        other => Err(Error::new(
            Code::VideoUnsupportedCodec,
            "/codec",
            format!("unsupported video codec {}", quoted(other)),
        )
        .hint("use \"mjpeg\" or \"png\"")),
    }
}

fn collect_png_frames(dir: &Path) -> Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Err(Error::new(
            Code::InputInvalid,
            "/dir",
            format!(
                "frame directory {} does not exist",
                quoted(&dir.to_string_lossy())
            ),
        ));
    }
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| {
            Error::new(
                Code::InputInvalid,
                "/dir",
                format!("cannot read directory: {e}"),
            )
        })?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        })
        .collect();
    paths.sort();
    if paths.is_empty() {
        return Err(Error::new(
            Code::InputInvalid,
            "/dir",
            format!("no PNG frames found in {}", quoted(&dir.to_string_lossy())),
        ));
    }
    Ok(paths)
}

fn read_avi_bounded(path: &Path, json_path: &str) -> Result<Vec<u8>> {
    let meta = fs::metadata(path).map_err(|e| {
        Error::new(
            Code::VideoCorrupt,
            json_path,
            format!(
                "cannot read video file {}: {e}",
                quoted(&path.to_string_lossy())
            ),
        )
    })?;
    if meta.len() >= MAX_AVI_BYTES {
        return Err(Error::new(
            Code::VideoTooLarge,
            json_path,
            format!("AVI file exceeds 2 GiB limit ({MAX_AVI_BYTES} bytes)"),
        ));
    }
    fs::read(path).map_err(|e| {
        Error::new(
            Code::VideoCorrupt,
            json_path,
            format!(
                "cannot read video file {}: {e}",
                quoted(&path.to_string_lossy())
            ),
        )
    })
}

fn video_encode(_cx: &mut ExternalContext, input: VideoEncodeInput) -> Result<VideoEncodeResult> {
    let codec = parse_codec(&input.codec)?;
    validate_rate(input.fps_num, input.fps_den, "/fps_num")?;
    if !(1..=100).contains(&input.quality) {
        return Err(Error::new(
            Code::InputInvalid,
            "/quality",
            format!("quality {} must be in 1..=100", input.quality),
        ));
    }
    if input.output.exists() && !input.overwrite {
        return Err(Error::new(
            Code::IoOutputExists,
            "/output",
            format!(
                "output file {} already exists",
                quoted(&input.output.to_string_lossy())
            ),
        )
        .hint("pass overwrite: true to replace it"));
    }

    let frame_paths = collect_png_frames(&input.dir)?;
    let audio_buf = match &input.audio {
        Some(path) => Some(read_wav_file(path, "/audio")?),
        None => None,
    };

    let mut width = 0u32;
    let mut height = 0u32;
    let mut chunks = Vec::with_capacity(frame_paths.len());
    let mut total_chunk_bytes = audio_buf
        .as_ref()
        .map_or(0u64, |b| (b.samples.len() as u64).saturating_mul(2));

    for path in &frame_paths {
        let raw = fs::read(path).map_err(|e| {
            Error::new(
                Code::VideoCorrupt,
                "/dir",
                format!("cannot read frame {}: {e}", path.display()),
            )
        })?;
        let (fw, fh, rgb) = decode_png_rgb8(&raw)?;
        if width == 0 {
            width = fw;
            height = fh;
        } else if (fw, fh) != (width, height) {
            return Err(Error::new(
                Code::ImageSizeMismatch,
                "/dir",
                format!(
                    "frame {} dimensions {fw}x{fh} do not match first frame {width}x{height}",
                    path.display()
                ),
            ));
        }
        let encoded = encode_video_frame(codec, fw, fh, &rgb, input.quality)?;
        total_chunk_bytes = total_chunk_bytes.saturating_add(encoded.len() as u64 + 24);
        if total_chunk_bytes >= MAX_AVI_BYTES {
            return Err(Error::new(
                Code::VideoTooLarge,
                "/output",
                format!("AVI output would exceed 2 GiB limit ({MAX_AVI_BYTES} bytes)"),
            ));
        }
        chunks.push(encoded);
    }

    let avi = mux_avi(
        width,
        height,
        input.fps_num,
        input.fps_den,
        codec,
        input.quality,
        &chunks,
        audio_buf.as_ref(),
    )?;
    if let Some(parent) = input.output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "/output",
                format!("cannot create output directory {}: {e}", parent.display()),
            )
        })?;
    }
    fs::write(&input.output, &avi).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!("cannot write AVI file {}: {e}", input.output.display()),
        )
    })?;

    Ok(VideoEncodeResult {
        output: input.output,
        bytes: avi.len() as u64,
        codec: codec.as_str().into(),
        width,
        height,
        frames: chunks.len() as u64,
        fps_num: input.fps_num,
        fps_den: input.fps_den,
        has_audio: audio_buf.is_some(),
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct VideoProbeInput {
    /// Path to the `.avi` video file.
    file: PathBuf,
}

fn video_probe(_cx: &mut QueryContext, input: VideoProbeInput) -> Result<VideoProbe> {
    let bytes = read_avi_bounded(&input.file, "/file")?;
    probe_avi(&bytes)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct VideoExtractInput {
    /// Path to the `.avi` video file.
    file: PathBuf,
    /// Output directory for `000000.png`.. frames and optional `audio.wav`.
    output: PathBuf,
}

#[derive(Serialize, JsonSchema)]
struct VideoExtractResult {
    output: PathBuf,
    frames: u64,
    has_audio: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_file: Option<PathBuf>,
}

fn video_extract_frames(
    _cx: &mut ExternalContext,
    input: VideoExtractInput,
) -> Result<VideoExtractResult> {
    let bytes = read_avi_bounded(&input.file, "/file")?;
    let demux = demux_avi(&bytes)?;
    let codec = parse_codec(&demux.probe.codec)?;

    fs::create_dir_all(&input.output).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!(
                "cannot create output directory {}: {e}",
                input.output.display()
            ),
        )
    })?;

    for (i, payload) in demux.video_chunks.iter().enumerate() {
        let (w, h, rgb) = decode_video_frame(codec, payload)?;
        let png = encode_png_rgb8(w, h, &rgb)?;
        let out_path = input.output.join(format!("{i:06}.png"));
        fs::write(&out_path, &png).map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "/output",
                format!("cannot write extracted frame {}: {e}", out_path.display()),
            )
        })?;
    }

    let audio_file = match demux.audio {
        Some(audio) => {
            let wav = encode_pcm_s16le_wav(audio.sample_rate, audio.channels, &audio.pcm_s16le)?;
            let wav_path = input.output.join("audio.wav");
            fs::write(&wav_path, &wav).map_err(|e| {
                Error::new(
                    Code::RenderFailed,
                    "/output",
                    format!("cannot write extracted audio.wav: {e}"),
                )
            })?;
            Some(wav_path)
        }
        None => None,
    };

    Ok(VideoExtractResult {
        output: input.output,
        frames: demux.video_chunks.len() as u64,
        has_audio: audio_file.is_some(),
        audio_file,
    })
}
