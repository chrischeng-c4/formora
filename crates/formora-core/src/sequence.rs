//! Timeline sequences, camera cuts, action bindings, sub-sequence shots, and camera rigs.
//! See `docs/sequence.md`.
use crate::error::{Code, Error, quoted};
use crate::operation;
use crate::scene::{self, EntityKind, Scene, fail, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum frame count allowed in one sequence.
pub const MAX_SEQUENCE_FRAMES: u64 = 1_000_000;
/// Maximum frame rate allowed in frames per second (`fps_num / fps_den <= 1000`).
pub const MAX_SEQUENCE_FPS: u128 = 1000;
/// Maximum sub-sequence shot nesting depth.
pub const MAX_SHOT_DEPTH: usize = 1;

/// One camera cut switching the active camera starting at `frame`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CameraCut {
    /// Zero-based integer frame index where this camera becomes active.
    pub frame: u64,
    /// Camera entity ID.
    pub camera: String,
}

/// Binding of an existing `formora-anim` action onto a sequence starting at frame `at`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActionBinding {
    /// Existing action ID in `scene.actions`.
    pub action: String,
    /// Zero-based start frame on the sequence timeline.
    pub at: u64,
    /// Optional target entity ID to remap entity-targeted channels onto.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// A sub-sequence shot clip placed onto a parent sequence (at most 1 level deep).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SequenceShot {
    /// Child sequence ID in `scene.sequences`.
    pub source: String,
    /// Zero-based start frame on the parent sequence timeline.
    pub at: u64,
    /// Zero-based start frame within the child sequence.
    pub source_start: u64,
    /// Duration of the shot in frames (`>= 1`).
    pub frames: u64,
}

/// Deterministic camera shake parameters (pure function of `(seconds, seed)`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CameraShake {
    /// Maximum per-axis displacement in metres (finite, `>= 0.0`).
    pub amplitude_m: f64,
    /// Oscillation frequency in Hz (finite, `>= 0.0`).
    pub frequency_hz: f64,
    /// Explicit deterministic seed.
    pub seed: u64,
}

/// Camera rig configuration for one camera inside a sequence.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CameraRigDoc {
    /// Optional path identifier used together with `path_points`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_path: Option<String>,
    /// Optional inline polyline path control points `[x, y, z]` in metres.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_points: Vec<[f64; 3]>,
    /// Optional entity ID for the camera to look at (aligns local `-Z` toward target).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look_at: Option<String>,
    /// Optional deterministic procedural shake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shake: Option<CameraShake>,
}

/// One authored timeline sequence stored in `Scene::sequences`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SequenceDoc {
    /// Rational frame rate numerator (`>= 1`).
    pub fps_num: u64,
    /// Rational frame rate denominator (`>= 1`).
    pub fps_den: u64,
    /// Total frame count (`1..=1_000_000`).
    pub frames: u64,
    /// Camera cuts sorted strictly ascending by `frame`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cuts: Vec<CameraCut>,
    /// Action bindings evaluated relative to their `at` frame.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub action_bindings: Vec<ActionBinding>,
    /// Sub-sequence shot clips (maximum nesting depth 1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shots: Vec<SequenceShot>,
    /// Camera rig definitions keyed by camera entity ID.
    #[serde(
        default,
        deserialize_with = "crate::scene::unique_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub camera_rigs: BTreeMap<String, CameraRigDoc>,
}

fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// Exact rational conversion of `frame * fps_den / fps_num` to seconds.
/// Reduces numerator and denominator by GCD before `f64` division so NTSC rates like
/// `30000 / 1001` at frame `30000` return `1001.0` exactly.
pub fn rational_seconds(frame: u64, fps_num: u64, fps_den: u64) -> f64 {
    if fps_num == 0 || fps_den == 0 || frame == 0 {
        return 0.0;
    }
    let num = u128::from(frame) * u128::from(fps_den);
    let den = u128::from(fps_num);
    let g = gcd_u128(num, den);
    (num / g) as f64 / (den / g) as f64
}

/// Validates rational frame rate `fps_num / fps_den` (`num >= 1`, `den >= 1`, `num / den <= 1000`).
pub fn validate_rate(fps_num: u64, fps_den: u64, path: &str) -> operation::Result<()> {
    if fps_num == 0 {
        return Err(Error::new(
            Code::SequenceInvalidRange,
            path,
            "fps_num must be at least 1",
        )
        .hint("pass a positive integer frame rate numerator, e.g. 24 or 30000"));
    }
    if fps_den == 0 {
        return Err(Error::new(
            Code::SequenceInvalidRange,
            path,
            "fps_den must be at least 1",
        )
        .hint("pass a positive integer frame rate denominator, e.g. 1 or 1001"));
    }
    if u128::from(fps_num) > MAX_SEQUENCE_FPS * u128::from(fps_den) {
        return Err(Error::new(
            Code::SequenceInvalidRange,
            path,
            format!("frame rate {fps_num}/{fps_den} exceeds maximum {MAX_SEQUENCE_FPS} fps"),
        )
        .hint("choose fps_num / fps_den <= 1000"));
    }
    Ok(())
}

/// Validates sequence frame count (`1..=1_000_000`).
pub fn validate_frames(frames: u64, path: &str) -> operation::Result<()> {
    if frames == 0 || frames > MAX_SEQUENCE_FRAMES {
        return Err(Error::new(
            Code::SequenceInvalidRange,
            path,
            format!("frames must be between 1 and {MAX_SEQUENCE_FRAMES}, got {frames}"),
        )
        .hint("choose a frame count in 1..=1000000"));
    }
    Ok(())
}

/// Validates shake parameters.
pub fn validate_shake(shake: &CameraShake, path: &str) -> operation::Result<()> {
    if !shake.amplitude_m.is_finite() || shake.amplitude_m < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{path}/amplitude_m"),
            "shake.amplitude_m must be finite and >= 0.0",
        ));
    }
    if !shake.frequency_hz.is_finite() || shake.frequency_hz < 0.0 {
        return Err(Error::new(
            Code::InputInvalid,
            format!("{path}/frequency_hz"),
            "shake.frequency_hz must be finite and >= 0.0",
        ));
    }
    Ok(())
}

/// Validates inline path points (`len == 0` or `len >= 2`, all finite).
pub fn validate_path_points(points: &[[f64; 3]], path: &str) -> operation::Result<()> {
    if points.len() == 1 {
        return Err(Error::new(
            Code::InputInvalid,
            path,
            "path_points must contain either 0 or at least 2 points",
        ));
    }
    for (i, pt) in points.iter().enumerate() {
        if !pt.iter().all(|v| v.is_finite()) {
            return Err(Error::new(
                Code::InputInvalid,
                format!("{path}/{i}"),
                "path_points entries must be finite coordinates",
            ));
        }
    }
    Ok(())
}

fn is_camera(scene: &Scene, id: &str) -> bool {
    matches!(
        scene.entities.get(id).map(|e| &e.content),
        Some(EntityKind::Camera { .. })
    )
}

/// Validates a single sequence entry against `scene`.
pub(crate) fn validate_entry(scene: &Scene, id: &str, seq: &SequenceDoc) -> scene::Result<()> {
    if !valid_id(id) {
        return fail(format!("invalid sequence ID: {id}"));
    }
    validate_rate(seq.fps_num, seq.fps_den, "")?;
    validate_frames(seq.frames, "")?;

    let mut prev_frame: Option<u64> = None;
    for cut in &seq.cuts {
        if cut.frame >= seq.frames {
            return fail(format!(
                "sequence {id}: cut frame {} exceeds sequence frames {}",
                cut.frame, seq.frames
            ));
        }
        if let Some(prev) = prev_frame {
            if cut.frame <= prev {
                return fail(format!(
                    "sequence {id}: cuts must be strictly ascending without duplicate frame {}",
                    cut.frame
                ));
            }
        }
        prev_frame = Some(cut.frame);
        if !is_camera(scene, &cut.camera) {
            return fail(format!(
                "sequence {id}: cut camera {} does not exist or is not a camera",
                quoted(&cut.camera)
            ));
        }
    }

    for binding in &seq.action_bindings {
        if binding.at >= seq.frames {
            return fail(format!(
                "sequence {id}: action binding start frame {} exceeds sequence frames {}",
                binding.at, seq.frames
            ));
        }
        if !scene.actions.contains_key(&binding.action) {
            return fail(format!(
                "sequence {id}: bound action {} does not exist",
                quoted(&binding.action)
            ));
        }
        if let Some(target) = &binding.target {
            if !scene.entities.contains_key(target) {
                return fail(format!(
                    "sequence {id}: action binding target {} does not exist",
                    quoted(target)
                ));
            }
        }
    }

    for shot in &seq.shots {
        if shot.source == id {
            return fail(format!(
                "sequence {id}: shot cannot reference itself (nesting depth > {MAX_SHOT_DEPTH})"
            ));
        }
        let Some(child) = scene.sequences.get(&shot.source) else {
            return fail(format!(
                "sequence {id}: shot source sequence {} does not exist",
                quoted(&shot.source)
            ));
        };
        if !child.shots.is_empty() {
            return fail(format!(
                "sequence {id}: shot source {} itself contains shots (nesting depth > {MAX_SHOT_DEPTH})",
                quoted(&shot.source)
            ));
        }
        if shot.frames == 0 || shot.frames > MAX_SEQUENCE_FRAMES {
            return fail(format!(
                "sequence {id}: shot frames {} must be in 1..={MAX_SEQUENCE_FRAMES}",
                shot.frames
            ));
        }
        let end = shot.at.checked_add(shot.frames).ok_or_else(|| {
            scene::SceneError(format!("sequence {id}: shot frame range overflow"))
        })?;
        if end > seq.frames {
            return fail(format!(
                "sequence {id}: shot range {}..{end} exceeds sequence frames {}",
                shot.at, seq.frames
            ));
        }
        let src_end = shot.source_start.checked_add(shot.frames).ok_or_else(|| {
            scene::SceneError(format!("sequence {id}: shot source frame range overflow"))
        })?;
        if src_end > child.frames {
            return fail(format!(
                "sequence {id}: shot source range {}..{src_end} exceeds child {} frames {}",
                shot.source_start, shot.source, child.frames
            ));
        }
    }

    for (cam_id, rig) in &seq.camera_rigs {
        if !is_camera(scene, cam_id) {
            return fail(format!(
                "sequence {id}: camera rig target {} does not exist or is not a camera",
                quoted(cam_id)
            ));
        }
        if let Some(target) = &rig.look_at {
            if !scene.entities.contains_key(target) {
                return fail(format!(
                    "sequence {id}: camera rig look_at {} does not exist",
                    quoted(target)
                ));
            }
        }
        validate_path_points(&rig.path_points, "")?;
        if let Some(shake) = &rig.shake {
            validate_shake(shake, "")?;
        }
    }

    Ok(())
}

/// Validates all sequences on `scene`.
pub(crate) fn validate(scene: &Scene) -> scene::Result<()> {
    for (id, seq) in &scene.sequences {
        validate_entry(scene, id, seq)?;
    }
    Ok(())
}

/// Visits every entity referenced by sequences (cut cameras, rig cameras, look_at targets,
/// and action binding target overrides).
pub(crate) fn visit_references<'a>(
    scene: &'a Scene,
    mut visit: impl FnMut(crate::references::Referrer<'a>, crate::references::Named, &'a str),
) {
    use crate::references::{Named, Referrer};
    for (id, seq) in &scene.sequences {
        let mut seen = BTreeSet::new();
        let mut emit = |entity: &'a str| {
            if seen.insert(entity) {
                visit(Referrer::Sequence(id), Named::Entity, entity);
            }
        };
        for cut in &seq.cuts {
            emit(&cut.camera);
        }
        for binding in &seq.action_bindings {
            if let Some(target) = &binding.target {
                emit(target);
            }
        }
        for (cam_id, rig) in &seq.camera_rigs {
            emit(cam_id);
            if let Some(target) = &rig.look_at {
                emit(target);
            }
        }
    }
}

/// Updates all entity references inside sequences after entity ID renames.
pub(crate) fn rename_entity_targets(scene: &mut Scene, renames: &BTreeMap<String, String>) {
    for seq in scene.sequences.values_mut() {
        for cut in &mut seq.cuts {
            if let Some(new_id) = renames.get(&cut.camera) {
                cut.camera.clone_from(new_id);
            }
        }
        for binding in &mut seq.action_bindings {
            if let Some(target) = &mut binding.target {
                if let Some(new_id) = renames.get(target.as_str()) {
                    target.clone_from(new_id);
                }
            }
        }
        let old_rigs = std::mem::take(&mut seq.camera_rigs);
        for (cam_id, mut rig) in old_rigs {
            let new_cam = renames.get(cam_id.as_str()).cloned().unwrap_or(cam_id);
            if let Some(look_at) = &mut rig.look_at {
                if let Some(new_id) = renames.get(look_at.as_str()) {
                    look_at.clone_from(new_id);
                }
            }
            seq.camera_rigs.insert(new_cam, rig);
        }
    }
}
