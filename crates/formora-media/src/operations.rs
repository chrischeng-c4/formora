//! Operations registered by `formora-media`.
//! See `docs/sequence.md`.
use crate::eval::{SequenceEvaluation, evaluate_sequence};
use formora_core::error::{Code, Error, quoted};
use formora_core::operation::{
    EditContext, Operation, QueryContext, RegistrationError, Registry, Result,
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
