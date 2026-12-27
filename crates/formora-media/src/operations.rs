//! Operations registered by `formora-media`.
//! See `docs/sequence.md`.
use crate::drawing::{
    extend_bounds, interpolate_stroke, simplify_points, smooth_points, stroke_length,
};
use crate::raster::{encode_rgba_png, render_frame_rgba, sha256_hex};
use formora_core::drawing::{
    DrawingDoc, DrawingLayer, MAX_INTERPOLATE_FRAMES, MAX_ONION_FRAMES, MAX_POINTS_PER_DRAWING,
    MAX_RENDER_FRAMES, MAX_SMOOTH_ITERATIONS, Stroke, StrokePoint, validate_dimensions,
    validate_opacity, validate_stroke,
};
use formora_core::error::quoted;
use std::collections::BTreeSet;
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
//! Operations registered by `formora-media`.
//! See `docs/sequence.md`.
use crate::drawing::{
    extend_bounds, interpolate_stroke, simplify_points, smooth_points, stroke_length,
};
use crate::eval::{SequenceEvaluation, evaluate_sequence};
use crate::raster::{encode_rgba_png, render_frame_rgba, sha256_hex};
use formora_core::drawing::{
    DrawingDoc, DrawingLayer, MAX_INTERPOLATE_FRAMES, MAX_ONION_FRAMES, MAX_POINTS_PER_DRAWING,
    MAX_RENDER_FRAMES, MAX_SMOOTH_ITERATIONS, Stroke, StrokePoint, validate_dimensions,
    validate_opacity, validate_stroke,
};
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{
    EditContext, ExternalContext, Operation, QueryContext, RegistrationError, Registry, Result,
};
use formora_core::scene::{EntityKind, Scene, check_new_id};
use formora_core::sequence::{
    ActionBinding, CameraCut, CameraRigDoc, CameraShake, MAX_SEQUENCE_FRAMES, SequenceDoc,
    SequenceShot, validate_frames, validate_path_points, validate_rate, validate_shake,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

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
        Operation::edit(
            "drawing.create",
            "Create a 2D drawing canvas with dimensions and optional ordered layers",
            drawing_create,
        )
        .example(json!({"id": "sketch", "width": 640, "height": 360})),
        Operation::edit(
            "drawing.add_strokes",
            "Append vector strokes to a drawing layer keyframe (creating the layer if absent)",
            drawing_add_strokes,
        )
        .example_after(
            [("drawing.create", json!({"id": "sketch", "width": 640, "height": 360}))],
            json!({
                "drawing": "sketch",
                "layer": "ink",
                "frame": 0,
                "strokes": [{"points": [[100, 100], [300, 100]], "width": 8, "color": [0, 0, 0, 1], "closed": false}]
            }),
        ),
        Operation::edit(
            "drawing.edit_strokes",
            "Move, delete, simplify (RDP), or smooth existing strokes by ID",
            drawing_edit_strokes,
        )
        .example_after(
            [
                ("drawing.create", json!({"id": "sketch", "width": 640, "height": 360})),
                (
                    "drawing.add_strokes",
                    json!({
                        "drawing": "sketch",
                        "layer": "ink",
                        "frame": 0,
                        "strokes": [{"points": [[100, 100], [200, 100], [300, 100]], "width": 8, "color": [0, 0, 0, 1]}]
                    }),
                ),
            ],
            json!({"drawing": "sketch", "strokes": ["s1"], "action": "simplify", "tolerance": 0.5}),
        ),
        Operation::edit(
            "drawing.interpolate",
            "Generate intermediate keyframes between two keyframes on a layer",
            drawing_interpolate,
        )
        .example_after(
            [
                ("drawing.create", json!({"id": "sketch", "width": 640, "height": 360})),
                (
                    "drawing.add_strokes",
                    json!({
                        "drawing": "sketch",
                        "layer": "ink",
                        "frame": 0,
                        "strokes": [{"points": [[100, 100], [300, 100]], "width": 8, "color": [0, 0, 0, 1]}]
                    }),
                ),
                (
                    "drawing.add_strokes",
                    json!({
                        "drawing": "sketch",
                        "layer": "ink",
                        "frame": 4,
                        "strokes": [{"points": [[100, 140], [300, 140]], "width": 8, "color": [0, 0, 0, 1]}]
                    }),
                ),
            ],
            json!({"drawing": "sketch", "layer": "ink", "from": 0, "to": 4}),
        ),
        Operation::external(
            "drawing.render",
            "Render drawing frames to transparent RGBA8 PNGs with optional onion skinning",
            drawing_render,
        )
        .example_after(
            [
                ("drawing.create", json!({"id": "sketch", "width": 64, "height": 64})),
                (
                    "drawing.add_strokes",
                    json!({
                        "drawing": "sketch",
                        "layer": "ink",
                        "frame": 0,
                        "strokes": [{"points": [[8, 32], [56, 32]], "width": 4, "color": [1, 0, 0, 1]}]
                    }),
                ),
            ],
            json!({"drawing": "sketch", "start": 0, "end": 0, "output": "draw"}),
        ),
        Operation::query(
            "drawing.query",
            "Query stroke count, point count, total length, bounds, and active strokes at a frame",
            drawing_query,
        )
        .example_after(
            [
                ("drawing.create", json!({"id": "sketch", "width": 640, "height": 360})),
                (
                    "drawing.add_strokes",
                    json!({
                        "drawing": "sketch",
                        "layer": "ink",
                        "frame": 0,
                        "strokes": [{"points": [[100, 100], [300, 100]], "width": 8, "color": [0, 0, 0, 1]}]
                    }),
                ),
            ],
            json!({"drawing": "sketch", "frame": 0}),
        ),
    ] {
        registry.add(operation)?;
    }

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

// ---- drawing helpers ----

const fn default_one() -> f64 {
    1.0
}

const fn default_true() -> bool {
    true
}

fn default_ink() -> String {
    "ink".into()
}

const fn default_black() -> [f64; 4] {
    [0.0, 0.0, 0.0, 1.0]
}

const fn default_tolerance() -> f64 {
    0.5
}

const fn default_iterations() -> u32 {
    1
}

fn require_drawing<'a>(scene: &'a Scene, path: &str, id: &str) -> Result<&'a DrawingDoc> {
    scene.drawings.get(id).ok_or_else(|| {
        Error::new(
            Code::DrawingNotFound,
            path,
            format!("drawing {} does not exist", quoted(id)),
        )
        .hint("create it with drawing.create")
    })
}

fn check_drawing_total_points(doc_points: usize, added_points: usize, id: &str) -> Result<()> {
    let total = doc_points.checked_add(added_points).ok_or_else(|| {
        Error::new(
            Code::DrawingLimitExceeded,
            "/strokes",
            format!("drawing {} total point count overflowed", quoted(id)),
        )
    })?;
    if total > MAX_POINTS_PER_DRAWING {
        return Err(Error::new(
            Code::DrawingLimitExceeded,
            "/strokes",
            format!(
                "drawing {} would have {total} points, exceeding limit of {MAX_POINTS_PER_DRAWING}",
                quoted(id)
            ),
        )
        .hint("simplify strokes or split across multiple drawings"));
    }
    Ok(())
}

// ---- drawing.create ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LayerSpec {
    /// Layer name: 1 to 128 of A-Z a-z 0-9 _ -.
    #[schemars(length(min = 1, max = 128))]
    name: String,
    /// Layer opacity in `0.0..=1.0` (defaults to `1.0`).
    #[serde(default = "default_one")]
    opacity: f64,
    /// Layer visibility (defaults to `true`).
    #[serde(default = "default_true")]
    visible: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DrawingCreateInput {
    /// New drawing ID: 1 to 128 of A-Z a-z 0-9 _ -.
    #[schemars(length(min = 1, max = 128))]
    id: String,
    /// Canvas width in pixels (`1..=8192`).
    width: u32,
    /// Canvas height in pixels (`1..=8192`).
    height: u32,
    /// Optional ordered layer definitions. Defaults to a single opaque visible `"ink"` layer.
    #[serde(default)]
    layers: Option<Vec<LayerSpec>>,
}

#[derive(Serialize, JsonSchema)]
struct DrawingCreateResult {
    /// The drawing ID.
    id: String,
    /// Canvas width in pixels.
    width: u32,
    /// Canvas height in pixels.
    height: u32,
    /// Created layer names in bottom-to-top render order.
    layers: Vec<String>,
}

fn drawing_create(cx: &mut EditContext, input: DrawingCreateInput) -> Result<DrawingCreateResult> {
    check_new_id("/id", &input.id)?;
    validate_dimensions(input.width, input.height)?;

    let mut seen = BTreeSet::new();
    let layers: Vec<DrawingLayer> = match input.layers {
        Some(specs) => {
            let mut out = Vec::with_capacity(specs.len());
            for (i, spec) in specs.into_iter().enumerate() {
                check_new_id(&format!("/layers/{i}/name"), &spec.name)?;
                validate_opacity(spec.opacity, &format!("/layers/{i}/opacity"))?;
                if !seen.insert(spec.name.clone()) {
                    return Err(Error::new(
                        Code::InputInvalid,
                        format!("/layers/{i}/name"),
                        format!("duplicate layer name {}", quoted(&spec.name)),
                    ));
                }
                out.push(DrawingLayer {
                    name: spec.name,
                    opacity: spec.opacity,
                    visible: spec.visible,
                    keyframes: BTreeMap::new(),
                });
            }
            out
        }
        None => vec![DrawingLayer {
            name: "ink".into(),
            opacity: 1.0,
            visible: true,
            keyframes: BTreeMap::new(),
        }],
    };
    let layer_names: Vec<String> = layers.iter().map(|l| l.name.clone()).collect();

    let scene = cx.scene_mut();
    if scene.drawings.contains_key(&input.id) {
        return Err(Error::new(
            Code::DrawingAlreadyExists,
            "/id",
            format!("drawing {} already exists", quoted(&input.id)),
        )
        .hint("choose a different drawing ID"));
    }
    scene.drawings.insert(
        input.id.clone(),
        DrawingDoc {
            width: input.width,
            height: input.height,
            layers,
            next_stroke_id: 1,
        },
    );
    Ok(DrawingCreateResult {
        id: input.id,
        width: input.width,
        height: input.height,
        layers: layer_names,
    })
}

// ---- drawing.add_strokes ----

#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
enum StrokePointInput {
    Pair([f64; 2]),
    Triple([f64; 3]),
    Object(StrokePoint),
}

impl StrokePointInput {
    fn into_point(self) -> StrokePoint {
        match self {
            Self::Pair([x, y]) => StrokePoint {
                x,
                y,
                pressure: 1.0,
            },
            Self::Triple([x, y, pressure]) => StrokePoint { x, y, pressure },
            Self::Object(pt) => pt,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StrokeInput {
    /// Optional explicit stroke ID; deterministic IDs (`s1`, `s2`, ...) are assigned when omitted.
    #[serde(default)]
    id: Option<String>,
    /// Ordered stroke vertices as `[x, y]`, `[x, y, pressure]`, or `{x, y, pressure?}`.
    points: Vec<StrokePointInput>,
    /// Base stroke width in pixels (`>= 0.0`).
    #[serde(default = "default_one")]
    width: f64,
    /// Straight RGBA color in `0.0..=1.0` (defaults to opaque black).
    #[serde(default = "default_black")]
    color: [f64; 4],
    /// Optional straight RGBA fill color in `0.0..=1.0` (used when `closed` is `true`).
    #[serde(default)]
    fill: Option<[f64; 4]>,
    /// Whether the stroke forms a closed polygon.
    #[serde(default)]
    closed: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DrawingAddStrokesInput {
    /// Existing drawing ID.
    drawing: String,
    /// Target layer name (created automatically if absent; defaults to `"ink"`).
    #[serde(default = "default_ink")]
    layer: String,
    /// Zero-based keyframe number.
    frame: u64,
    /// Strokes to append to the layer keyframe.
    strokes: Vec<StrokeInput>,
}

#[derive(Serialize, JsonSchema)]
struct DrawingAddStrokesResult {
    /// Drawing ID.
    drawing: String,
    /// Layer name.
    layer: String,
    /// Keyframe number.
    frame: u64,
    /// IDs of added strokes in order.
    stroke_ids: Vec<String>,
    /// Total stroke count on this layer keyframe after the edit.
    keyframe_stroke_count: usize,
}

fn drawing_add_strokes(
    cx: &mut EditContext,
    input: DrawingAddStrokesInput,
) -> Result<DrawingAddStrokesResult> {
    check_new_id("/layer", &input.layer)?;

    let scene = cx.scene();
    let existing = require_drawing(scene, "/drawing", &input.drawing)?;
    let existing_total = existing.total_points();
    let mut used_ids = existing.stroke_ids();
    let mut next_id = existing.next_stroke_id.max(1);

    let mut new_strokes = Vec::with_capacity(input.strokes.len());
    let mut added_points = 0usize;

    for (i, si) in input.strokes.into_iter().enumerate() {
        let id = match si.id {
            Some(explicit) => {
                check_new_id(&format!("/strokes/{i}/id"), &explicit)?;
                if !used_ids.insert(explicit.clone()) {
                    return Err(Error::new(
                        Code::InputInvalid,
                        format!("/strokes/{i}/id"),
                        format!(
                            "stroke ID {} already exists in drawing {}",
                            quoted(&explicit),
                            quoted(&input.drawing)
                        ),
                    ));
                }
                explicit
            }
            None => DrawingDoc::allocate_stroke_id(&mut next_id, &mut used_ids)?,
        };
        let points: Vec<StrokePoint> = si
            .points
            .into_iter()
            .map(StrokePointInput::into_point)
            .collect();
        let stroke = Stroke {
            id,
            points,
            width: si.width,
            color: si.color,
            fill: si.fill,
            closed: si.closed,
        };
        validate_stroke(&stroke, &format!("/strokes/{i}"))?;
        added_points = added_points
            .checked_add(stroke.points.len())
            .ok_or_else(|| {
                Error::new(
                    Code::DrawingLimitExceeded,
                    "/strokes",
                    "stroke point count overflowed",
                )
            })?;
        new_strokes.push(stroke);
    }

    check_drawing_total_points(existing_total, added_points, &input.drawing)?;
    let stroke_ids: Vec<String> = new_strokes.iter().map(|s| s.id.clone()).collect();

    let scene_mut = cx.scene_mut();
    let doc = scene_mut.drawings.get_mut(&input.drawing).ok_or_else(|| {
        Error::new(
            Code::DrawingNotFound,
            "/drawing",
            format!("drawing {} does not exist", quoted(&input.drawing)),
        )
    })?;
    doc.next_stroke_id = next_id;
    let layer_pos = doc.layers.iter().position(|l| l.name == input.layer);
    let layer = match layer_pos {
        Some(idx) => &mut doc.layers[idx],
        None => {
            doc.layers.push(DrawingLayer {
                name: input.layer.clone(),
                opacity: 1.0,
                visible: true,
                keyframes: BTreeMap::new(),
            });
            let idx = doc.layers.len() - 1;
            &mut doc.layers[idx]
        }
    };
    let entry = layer.keyframes.entry(input.frame).or_default();
    entry.extend(new_strokes);
    let keyframe_stroke_count = entry.len();

    Ok(DrawingAddStrokesResult {
        drawing: input.drawing,
        layer: input.layer,
        frame: input.frame,
        stroke_ids,
        keyframe_stroke_count,
    })
}

// ---- drawing.edit_strokes ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum StrokeEditAction {
    Move,
    Delete,
    Simplify,
    Smooth,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DrawingEditStrokesInput {
    /// Existing drawing ID.
    drawing: String,
    /// Stroke ID or list of stroke IDs to edit.
    strokes: Vec<String>,
    /// Edit action to perform: `move`, `delete`, `simplify`, or `smooth`.
    action: StrokeEditAction,
    /// Translation `[dx, dy]` in pixels (required for `move`).
    #[serde(default)]
    offset: Option<[f64; 2]>,
    /// Perpendicular distance threshold in pixels for Ramer-Douglas-Peucker simplification (default `0.5`).
    #[serde(default = "default_tolerance")]
    tolerance: f64,
    /// Laplacian smoothing iteration count (`1..=100`, default `1`).
    #[serde(default = "default_iterations")]
    iterations: u32,
}

#[derive(Serialize, JsonSchema)]
struct DrawingEditStrokesResult {
    /// Drawing ID.
    drawing: String,
    /// Number of strokes modified or deleted.
    affected: usize,
    /// Total points remaining on affected strokes (`0` for `delete`).
    point_count: usize,
}

fn drawing_edit_strokes(
    cx: &mut EditContext,
    input: DrawingEditStrokesInput,
) -> Result<DrawingEditStrokesResult> {
    if input.strokes.is_empty() {
        return Err(Error::new(
            Code::DrawingStrokeNotFound,
            "/strokes",
            "at least one stroke ID is required",
        )
        .hint("pass one or more existing stroke IDs"));
    }

    match input.action {
        StrokeEditAction::Move => {
            let Some([dx, dy]) = input.offset else {
                return Err(Error::new(
                    Code::DrawingInvalidPoint,
                    "/offset",
                    "move action requires offset [dx, dy]",
                )
                .hint("pass --offset '[dx, dy]'"));
            };
            if !dx.is_finite() || !dy.is_finite() {
                return Err(Error::new(
                    Code::DrawingInvalidPoint,
                    "/offset",
                    "move offset must contain finite pixel coordinates",
                ));
            }
        }
        StrokeEditAction::Simplify => {
            if !input.tolerance.is_finite() || input.tolerance < 0.0 {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/tolerance",
                    format!(
                        "simplify tolerance must be finite and >= 0.0, got {}",
                        input.tolerance
                    ),
                ));
            }
        }
        StrokeEditAction::Smooth => {
            if input.iterations == 0 || input.iterations > MAX_SMOOTH_ITERATIONS {
                return Err(Error::new(
                    Code::InputInvalid,
                    "/iterations",
                    format!(
                        "smooth iterations must be between 1 and {MAX_SMOOTH_ITERATIONS}, got {}",
                        input.iterations
                    ),
                ));
            }
        }
        StrokeEditAction::Delete => {}
    }

    let scene = cx.scene();
    let doc = require_drawing(scene, "/drawing", &input.drawing)?;
    let existing_ids = doc.stroke_ids();
    let mut target_ids = BTreeSet::new();
    for (i, id) in input.strokes.iter().enumerate() {
        if !existing_ids.contains(id) {
            return Err(Error::new(
                Code::DrawingStrokeNotFound,
                format!("/strokes/{i}"),
                format!(
                    "stroke {} does not exist in drawing {}",
                    quoted(id),
                    quoted(&input.drawing)
                ),
            )
            .hint("query active stroke IDs with drawing.query"));
        }
        target_ids.insert(id.clone());
    }

    if let StrokeEditAction::Move = input.action {
        let [dx, dy] = input.offset.unwrap_or([0.0, 0.0]);
        for layer in &doc.layers {
            for strokes in layer.keyframes.values() {
                for stroke in strokes {
                    if target_ids.contains(&stroke.id) {
                        for (pi, pt) in stroke.points.iter().enumerate() {
                            if !(pt.x + dx).is_finite() || !(pt.y + dy).is_finite() {
                                return Err(Error::new(
                                    Code::DrawingInvalidPoint,
                                    "/offset",
                                    format!(
                                        "moving stroke {} point {pi} by [{dx}, {dy}] overflows to non-finite coordinates",
                                        quoted(&stroke.id)
                                    ),
                                )
                                .hint("use a smaller finite offset"));
                            }
                        }
                    }
                }
            }
        }
    }

    let scene_mut = cx.scene_mut();
    let doc_mut = scene_mut.drawings.get_mut(&input.drawing).ok_or_else(|| {
        Error::new(
            Code::DrawingNotFound,
            "/drawing",
            format!("drawing {} does not exist", quoted(&input.drawing)),
        )
    })?;

    let mut affected = 0usize;
    let mut point_count = 0usize;
    for layer in &mut doc_mut.layers {
        for strokes in layer.keyframes.values_mut() {
            match input.action {
                StrokeEditAction::Delete => {
                    let before = strokes.len();
                    strokes.retain(|s| !target_ids.contains(&s.id));
                    affected += before - strokes.len();
                }
                StrokeEditAction::Move => {
                    let [dx, dy] = input.offset.unwrap_or([0.0, 0.0]);
                    for stroke in strokes.iter_mut() {
                        if target_ids.contains(&stroke.id) {
                            for pt in &mut stroke.points {
                                pt.x += dx;
                                pt.y += dy;
                            }
                            affected += 1;
                            point_count += stroke.points.len();
                        }
                    }
                }
                StrokeEditAction::Simplify => {
                    for stroke in strokes.iter_mut() {
                        if target_ids.contains(&stroke.id) {
                            stroke.points = simplify_points(&stroke.points, input.tolerance);
                            affected += 1;
                            point_count += stroke.points.len();
                        }
                    }
                }
                StrokeEditAction::Smooth => {
                    for stroke in strokes.iter_mut() {
                        if target_ids.contains(&stroke.id) {
                            stroke.points =
                                smooth_points(&stroke.points, stroke.closed, input.iterations);
                            affected += 1;
                            point_count += stroke.points.len();
                        }
                    }
                }
            }
        }
    }

    Ok(DrawingEditStrokesResult {
        drawing: input.drawing,
        affected,
        point_count,
    })
}

// ---- drawing.interpolate ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DrawingInterpolateInput {
    /// Existing drawing ID.
    drawing: String,
    /// Existing layer name.
    layer: String,
    /// Starting keyframe number (`< to`).
    from: u64,
    /// Ending keyframe number (`> from`).
    to: u64,
}

#[derive(Serialize, JsonSchema)]
struct DrawingInterpolateResult {
    /// Drawing ID.
    drawing: String,
    /// Layer name.
    layer: String,
    /// Start frame.
    from: u64,
    /// End frame.
    to: u64,
    /// Number of intermediate keyframes generated (`to - from - 1`).
    frames_generated: u64,
}

fn drawing_interpolate(
    cx: &mut EditContext,
    input: DrawingInterpolateInput,
) -> Result<DrawingInterpolateResult> {
    if input.from >= input.to {
        return Err(Error::new(
            Code::InputInvalid,
            "/to",
            format!(
                "interpolation end frame {} must be > start frame {}",
                input.to, input.from
            ),
        )
        .hint("choose from < to"));
    }

    let scene = cx.scene();
    let doc = require_drawing(scene, "/drawing", &input.drawing)?;
    let layer = doc
        .layers
        .iter()
        .find(|l| l.name == input.layer)
        .ok_or_else(|| {
            Error::new(
                Code::DrawingLayerNotFound,
                "/layer",
                format!(
                    "layer {} does not exist in drawing {}",
                    quoted(&input.layer),
                    quoted(&input.drawing)
                ),
            )
            .hint("add strokes to the layer first with drawing.add_strokes")
        })?;

    let kf0 = layer.keyframes.get(&input.from).ok_or_else(|| {
        Error::new(
            Code::InputInvalid,
            "/from",
            format!(
                "no keyframe exists at frame {} on layer {}",
                input.from,
                quoted(&input.layer)
            ),
        )
        .hint("add strokes at the start frame first")
    })?;
    let kf1 = layer.keyframes.get(&input.to).ok_or_else(|| {
        Error::new(
            Code::InputInvalid,
            "/to",
            format!(
                "no keyframe exists at frame {} on layer {}",
                input.to,
                quoted(&input.layer)
            ),
        )
        .hint("add strokes at the end frame first")
    })?;

    if kf0.len() != kf1.len() {
        return Err(Error::new(
            Code::DrawingStrokeMismatch,
            "/layer",
            format!(
                "keyframe {} has {} strokes, keyframe {} has {} strokes",
                input.from,
                kf0.len(),
                input.to,
                kf1.len()
            ),
        )
        .hint("ensure both keyframes have the same number of strokes in matching order"));
    }

    let span = input.to - input.from;
    let intermediate_count = span - 1;
    if intermediate_count == 0 {
        return Ok(DrawingInterpolateResult {
            drawing: input.drawing,
            layer: input.layer,
            from: input.from,
            to: input.to,
            frames_generated: 0,
        });
    }
    if intermediate_count > MAX_INTERPOLATE_FRAMES {
        return Err(Error::new(
            Code::DrawingLimitExceeded,
            "/to",
            format!(
                "interpolation span generates {intermediate_count} intermediate frames, exceeding limit of {MAX_INTERPOLATE_FRAMES}"
            ),
        )
        .hint("interpolate in spans of at most 10000 intermediate frames"));
    }
    let intermediate_usize = usize::try_from(intermediate_count).map_err(|_| {
        Error::new(
            Code::DrawingLimitExceeded,
            "/to",
            "interpolation frame span does not fit in memory",
        )
    })?;

    let points_per_frame: usize = kf0
        .iter()
        .zip(kf1.iter())
        .map(|(a, b)| a.points.len().max(b.points.len()))
        .try_fold(0usize, usize::checked_add)
        .ok_or_else(|| {
            Error::new(
                Code::DrawingLimitExceeded,
                "/strokes",
                "interpolated point count overflowed",
            )
        })?;
    let added_points = intermediate_usize
        .checked_mul(points_per_frame)
        .ok_or_else(|| {
            Error::new(
                Code::DrawingLimitExceeded,
                "/strokes",
                "interpolated point count overflowed",
            )
        })?;
    let replaced_points: usize = layer
        .keyframes
        .range((input.from + 1)..input.to)
        .flat_map(|(_, strokes)| strokes.iter())
        .fold(0usize, |acc, s| acc.saturating_add(s.points.len()));
    let existing_without_replaced = doc.total_points().saturating_sub(replaced_points);
    check_drawing_total_points(existing_without_replaced, added_points, &input.drawing)?;

    // Build all interpolated keyframes before mutating the scene.
    let mut used_ids = doc.stroke_ids();
    let mut next_id = doc.next_stroke_id.max(1);
    let kf0_clone = kf0.clone();
    let kf1_clone = kf1.clone();
    let mut generated: Vec<(u64, Vec<Stroke>)> = Vec::with_capacity(intermediate_usize);

    for step in 1..span {
        let frame = input.from + step;
        let t = (step as f64) / (span as f64);
        let mut strokes = Vec::with_capacity(kf0_clone.len());
        for (sa, sb) in kf0_clone.iter().zip(kf1_clone.iter()) {
            let sid = DrawingDoc::allocate_stroke_id(&mut next_id, &mut used_ids)?;
            strokes.push(interpolate_stroke(sa, sb, t, sid));
        }
        generated.push((frame, strokes));
    }

    let scene_mut = cx.scene_mut();
    let doc_mut = scene_mut.drawings.get_mut(&input.drawing).ok_or_else(|| {
        Error::new(
            Code::DrawingNotFound,
            "/drawing",
            format!("drawing {} does not exist", quoted(&input.drawing)),
        )
    })?;
    doc_mut.next_stroke_id = next_id;
    if let Some(target_layer) = doc_mut.layers.iter_mut().find(|l| l.name == input.layer) {
        for (frame, strokes) in generated {
            target_layer.keyframes.insert(frame, strokes);
        }
    }

    Ok(DrawingInterpolateResult {
        drawing: input.drawing,
        layer: input.layer,
        from: input.from,
        to: input.to,
        frames_generated: intermediate_count,
    })
}

// ---- drawing.render ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DrawingRenderInput {
    /// Existing drawing ID.
    drawing: String,
    /// First frame to render (inclusive).
    start: u64,
    /// Last frame to render (inclusive).
    end: u64,
    /// Output directory outside the project folder where `000000.png`.. frames are written.
    output: String,
    /// Optional preview-only onion skin frames before each rendered frame (`0..=32`).
    #[serde(default)]
    onion_before: u64,
    /// Optional preview-only onion skin frames after each rendered frame (`0..=32`).
    #[serde(default)]
    onion_after: u64,
}

#[derive(Serialize, JsonSchema)]
struct RenderedFrameInfo {
    /// Frame index.
    frame: u64,
    /// Written PNG path.
    path: String,
    /// Lowercase hex SHA-256 hash of the written PNG file.
    sha256: String,
}

#[derive(Serialize, JsonSchema)]
struct DrawingRenderResult {
    /// Drawing ID.
    drawing: String,
    /// First rendered frame (inclusive).
    start: u64,
    /// Last rendered frame (inclusive).
    end: u64,
    /// Output directory path.
    output: String,
    /// Rendered frame metadata in ascending frame order.
    frames: Vec<RenderedFrameInfo>,
}

fn drawing_render(
    cx: &mut ExternalContext,
    input: DrawingRenderInput,
) -> Result<DrawingRenderResult> {
    if input.start > input.end {
        return Err(Error::new(
            Code::InputInvalid,
            "/end",
            format!(
                "render end frame {} must be >= start frame {}",
                input.end, input.start
            ),
        ));
    }
    let count = (input.end - input.start).saturating_add(1);
    if count > MAX_RENDER_FRAMES {
        return Err(Error::new(
            Code::DrawingLimitExceeded,
            "/end",
            format!("render span of {count} frames exceeds limit of {MAX_RENDER_FRAMES}"),
        ));
    }
    if input.onion_before > MAX_ONION_FRAMES {
        return Err(Error::new(
            Code::InputInvalid,
            "/onion_before",
            format!(
                "onion_before must be <= {MAX_ONION_FRAMES}, got {}",
                input.onion_before
            ),
        ));
    }
    if input.onion_after > MAX_ONION_FRAMES {
        return Err(Error::new(
            Code::InputInvalid,
            "/onion_after",
            format!(
                "onion_after must be <= {MAX_ONION_FRAMES}, got {}",
                input.onion_after
            ),
        ));
    }
    let out_dir = Path::new(&input.output);
    if input.output.trim().is_empty() || cx.is_in_project(out_dir) {
        return Err(Error::new(
            Code::InputInvalid,
            "/output",
            format!(
                "output directory {} must be outside the project folder",
                quoted(&input.output)
            ),
        )
        .hint("choose an output path outside the .formora project directory"));
    }

    let doc = require_drawing(cx.scene()?, "/drawing", &input.drawing)?;
    fs::create_dir_all(out_dir).map_err(|e| {
        Error::new(
            Code::RenderFailed,
            "/output",
            format!(
                "cannot create output directory {}: {e}",
                quoted(&input.output)
            ),
        )
    })?;

    let mut frames = Vec::with_capacity(count as usize);
    for frame in input.start..=input.end {
        let rgba = render_frame_rgba(doc, frame, input.onion_before, input.onion_after)?;
        let png_bytes = encode_rgba_png(doc.width, doc.height, &rgba)?;
        let sha256 = sha256_hex(&png_bytes);
        let file_path = out_dir.join(format!("{frame:06}.png"));
        fs::write(&file_path, &png_bytes).map_err(|e| {
            Error::new(
                Code::RenderFailed,
                "/output",
                format!(
                    "cannot write frame {}: {e}",
                    quoted(&file_path.display().to_string())
                ),
            )
        })?;
        frames.push(RenderedFrameInfo {
            frame,
            path: file_path.display().to_string(),
            sha256,
        });
    }

    Ok(DrawingRenderResult {
        drawing: input.drawing,
        start: input.start,
        end: input.end,
        output: input.output,
        frames,
    })
}

// ---- drawing.query ----

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DrawingQueryInput {
    /// Existing drawing ID.
    drawing: String,
    /// Zero-based frame number to evaluate (respects keyframe hold rules).
    frame: u64,
}

#[derive(Serialize, JsonSchema)]
struct QueriedStroke {
    /// Stroke ID.
    id: String,
    /// Layer name owning this stroke.
    layer: String,
    /// Base stroke width in pixels.
    width: f64,
    /// Straight RGBA stroke color.
    color: [f64; 4],
    /// Optional straight RGBA fill color.
    #[serde(skip_serializing_if = "Option::is_none")]
    fill: Option<[f64; 4]>,
    /// Whether the stroke is closed.
    closed: bool,
    /// Stroke points in canvas pixel coordinates.
    points: Vec<StrokePoint>,
}

#[derive(Serialize, JsonSchema)]
struct DrawingQueryResult {
    /// Drawing ID.
    drawing: String,
    /// Queried frame number.
    frame: u64,
    /// Canvas width in pixels.
    width: u32,
    /// Canvas height in pixels.
    height: u32,
    /// Active stroke count across visible layers.
    stroke_count: usize,
    /// Total point count across active strokes.
    point_count: usize,
    /// Sum of arc lengths of active strokes in pixels.
    total_length: f64,
    /// Tight axis-aligned point bounding box `[min_x, min_y, max_x, max_y]`, or `null` if empty.
    bounds: Option<[f64; 4]>,
    /// Active strokes in bottom-to-top layer render order.
    strokes: Vec<QueriedStroke>,
}

fn drawing_query(cx: &mut QueryContext, input: DrawingQueryInput) -> Result<DrawingQueryResult> {
    let doc = require_drawing(cx.scene()?, "/drawing", &input.drawing)?;
    let mut strokes = Vec::new();
    let mut point_count = 0usize;
    let mut total_length = 0.0;
    let mut bounds: Option<[f64; 4]> = None;

    for layer in &doc.layers {
        if !layer.visible {
            continue;
        }
        for s in DrawingDoc::active_layer_strokes(layer, input.frame) {
            point_count += s.points.len();
            total_length += stroke_length(s);
            extend_bounds(&mut bounds, &s.points);
            strokes.push(QueriedStroke {
                id: s.id.clone(),
                layer: layer.name.clone(),
                width: s.width,
                color: s.color,
                fill: s.fill,
                closed: s.closed,
                points: s.points.clone(),
            });
        }
    }

    Ok(DrawingQueryResult {
        drawing: input.drawing,
        frame: input.frame,
        width: doc.width,
        height: doc.height,
        stroke_count: strokes.len(),
        point_count,
        total_length,
        bounds,
        strokes,
    })
}
